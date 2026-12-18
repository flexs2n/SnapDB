pub mod pg_wire;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use snapdb_core::ActivePointer;
use thiserror::Error;
use tokio::io::{AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, watch};

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("proxy refuses to bind to non-loopback address: {0}")]
    NonLoopbackRefused(SocketAddr),
    #[error("proxy currently supports postgres repositories only (found '{0}')")]
    UnsupportedEngine(String),
    #[error("invalid active pointer at {path}: {detail}")]
    InvalidPointer { path: PathBuf, detail: String },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTarget {
    pub db_branch: String,
    pub engine: String,
    pub storage_ref: String,
    pub upstream_addr: SocketAddr,
}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub listen_port: u16,
    pub upstream_addr: SocketAddr,
    pub active_pointer_path: PathBuf,
    pub poll_interval: Duration,
}

pub async fn start_router(
    config: ProxyConfig,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), ProxyError> {
    let listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.listen_port);
    if !listen_addr.ip().is_loopback() {
        return Err(ProxyError::NonLoopbackRefused(listen_addr));
    }
    if !config.upstream_addr.ip().is_loopback() {
        return Err(ProxyError::NonLoopbackRefused(config.upstream_addr));
    }

    let listener = TcpListener::bind(listen_addr).await?;
    serve_listener(listener, config, &mut shutdown).await
}

pub async fn serve_listener(
    listener: TcpListener,
    config: ProxyConfig,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(), ProxyError> {
    let initial = read_target(&config.active_pointer_path, config.upstream_addr)?;
    if initial.engine != "postgres" {
        return Err(ProxyError::UnsupportedEngine(initial.engine));
    }
    let state = Arc::new(RwLock::new(initial));
    let (gen_tx, gen_rx) = watch::channel(0u64);

    let watcher_state = Arc::clone(&state);
    let watcher_path = config.active_pointer_path.clone();
    let watcher_upstream = config.upstream_addr;
    let watcher_interval = config.poll_interval;
    let mut watcher_shutdown = shutdown.clone();

    let watcher = tokio::spawn(async move {
        let mut generation = 0u64;
        loop {
            tokio::select! {
                _ = watcher_shutdown.changed() => {
                    if *watcher_shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(watcher_interval) => {
                    if let Ok(next_target) = read_target(&watcher_path, watcher_upstream) {
                        let mut guard = watcher_state.write().await;
                        if guard.db_branch != next_target.db_branch
                            || guard.storage_ref != next_target.storage_ref
                        {
                            *guard = next_target;
                            generation = generation.wrapping_add(1);
                            let _ = gen_tx.send(generation);
                        }
                    }
                }
            }
        }
    });

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (client_stream, _) = accepted?;
                let target = state.read().await.clone();
                let mut client_gen = gen_rx.clone();
                let start_gen = *client_gen.borrow();

                tokio::spawn(async move {
                    let _ = proxy_connection(
                        client_stream,
                        &target,
                        &mut client_gen,
                        start_gen,
                    )
                    .await;
                });
            }
        }
    }

    watcher.abort();
    Ok(())
}

async fn proxy_connection(
    mut client: TcpStream,
    target: &ActiveTarget,
    gen_rx: &mut watch::Receiver<u64>,
    start_gen: u64,
) -> Result<(), std::io::Error> {
    let initial_bytes = if target.engine == "postgres" {
        pg_wire::rewrite_postgres_startup(&mut client, &target.storage_ref).await?
    } else {
        Vec::new()
    };

    let mut upstream = TcpStream::connect(target.upstream_addr).await?;
    if !initial_bytes.is_empty() {
        upstream.write_all(&initial_bytes).await?;
    }

    tokio::select! {
        res = copy_bidirectional(&mut client, &mut upstream) => {
            res.map(|_| ())
        }
        _ = wait_for_branch_switch(gen_rx, start_gen) => {
            Ok(())
        }
    }
}

async fn wait_for_branch_switch(gen_rx: &mut watch::Receiver<u64>, start_gen: u64) {
    while *gen_rx.borrow() == start_gen {
        if gen_rx.changed().await.is_err() {
            break;
        }
    }
}

fn read_target(path: &Path, upstream_addr: SocketAddr) -> Result<ActiveTarget, ProxyError> {
    let raw = std::fs::read_to_string(path).map_err(|e| ProxyError::InvalidPointer {
        path: path.to_path_buf(),
        detail: e.to_string(),
    })?;
    let ptr: ActivePointer =
        serde_json::from_str(&raw).map_err(|e| ProxyError::InvalidPointer {
            path: path.to_path_buf(),
            detail: e.to_string(),
        })?;
    Ok(ActiveTarget {
        db_branch: ptr.db_branch,
        engine: ptr.engine,
        storage_ref: ptr.storage_ref,
        upstream_addr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn write_pointer(path: &Path, branch: &str) {
        let ptr = ActivePointer {
            worktree_id: "wt_test".to_string(),
            db_branch: branch.to_string(),
            branch_id: format!("br_{branch}"),
            engine: "postgres".to_string(),
            storage_ref: format!("snapdb_{branch}"),
            updated_at: 1,
        };
        std::fs::write(path, serde_json::to_string(&ptr).unwrap()).expect("write ptr");
    }

    #[tokio::test]
    async fn proxy_rewrites_postgres_startup_database_and_drains_on_switch() {
        let dir = tempdir().expect("tempdir");
        let ptr_path = dir.path().join("active.json");
        write_pointer(&ptr_path, "main");

        let backend = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind backend");
        let backend_addr = backend.local_addr().expect("backend addr");
        let (captured_tx, captured_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();

        tokio::spawn(async move {
            if let Ok((mut sock, _)) = backend.accept().await {
                let mut hdr = [0u8; 8];
                sock.read_exact(&mut hdr).await.expect("read hdr");
                let total = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
                let mut body = vec![0u8; total - 8];
                sock.read_exact(&mut body).await.expect("read body");
                let _ = captured_tx.send(body);
                let _ = sock.write_all(b"OK").await;

                let mut sink = [0u8; 64];
                while let Ok(n) = sock.read(&mut sink).await {
                    if n == 0 {
                        break;
                    }
                }
            }
        });

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let cfg = ProxyConfig {
            listen_port: proxy_addr.port(),
            upstream_addr: backend_addr,
            active_pointer_path: ptr_path.clone(),
            poll_interval: Duration::from_millis(25),
        };
        let server = tokio::spawn(async move {
            let _ = serve_listener(proxy_listener, cfg, &mut shutdown_rx).await;
        });

        let mut client = TcpStream::connect(proxy_addr).await.expect("connect proxy");
        client
            .write_all(&pg_wire::encode_ssl_request())
            .await
            .expect("send ssl req");
        let mut ssl_reply = [0u8; 1];
        client.read_exact(&mut ssl_reply).await.expect("ssl reply");
        assert_eq!(&ssl_reply, b"N");

        let startup = pg_wire::encode_startup_packet(&[
            ("user".to_string(), "postgres".to_string()),
            ("database".to_string(), "app_dev".to_string()),
        ]);
        client.write_all(&startup).await.expect("send startup");

        let mut ok_reply = [0u8; 2];
        client.read_exact(&mut ok_reply).await.expect("ok reply");
        assert_eq!(&ok_reply, b"OK");

        let received_body = captured_rx.await.expect("captured");
        let pairs = pg_wire::parse_kv_pairs(&received_body);
        assert!(pairs.contains(&("user".to_string(), "postgres".to_string())));
        assert!(pairs.contains(&("database".to_string(), "snapdb_main".to_string())));

        write_pointer(&ptr_path, "feat-billing");
        tokio::time::sleep(Duration::from_millis(80)).await;

        let mut drained = [0u8; 4];
        let n = client.read(&mut drained).await.unwrap_or(0);
        assert_eq!(n, 0);

        let _ = shutdown_tx.send(true);
        let _ = server.await;
    }
}

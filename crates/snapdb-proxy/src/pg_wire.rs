use std::io;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PG_SSL_REQUEST_CODE: u32 = 80_877_103;
const PG_GSSENC_REQUEST_CODE: u32 = 80_877_104;
const PG_CANCEL_REQUEST_CODE: u32 = 80_877_102;
const PG_PROTOCOL_V3: u32 = 196_608;
const MAX_STARTUP_PACKET_BYTES: usize = 64 * 1024;
const STARTUP_IO_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn rewrite_postgres_startup(
    client: &mut TcpStream,
    target_database: &str,
) -> io::Result<Vec<u8>> {
    tokio::time::timeout(
        STARTUP_IO_TIMEOUT,
        rewrite_postgres_startup_inner(client, target_database),
    )
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "postgres startup handshake timed out",
        )
    })?
}

async fn rewrite_postgres_startup_inner(
    client: &mut TcpStream,
    target_database: &str,
) -> io::Result<Vec<u8>> {
    loop {
        let mut header = [0u8; 8];
        if client.read_exact(&mut header).await.is_err() {
            return Ok(Vec::new());
        }

        let total_len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let code = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);

        if (code == PG_SSL_REQUEST_CODE || code == PG_GSSENC_REQUEST_CODE) && total_len == 8 {
            client.write_all(b"N").await?;
            continue;
        }

        if code == PG_CANCEL_REQUEST_CODE && (8..=MAX_STARTUP_PACKET_BYTES).contains(&total_len) {
            let mut full = Vec::with_capacity(total_len);
            full.extend_from_slice(&header);
            let mut rest = vec![0u8; total_len - 8];
            client.read_exact(&mut rest).await?;
            full.extend_from_slice(&rest);
            return Ok(full);
        }

        if code != PG_PROTOCOL_V3 || !(8..=MAX_STARTUP_PACKET_BYTES).contains(&total_len) {
            return Ok(header.to_vec());
        }

        let body_len = total_len - 8;
        let mut body = vec![0u8; body_len];
        client.read_exact(&mut body).await?;

        return Ok(rebuild_startup_packet(&body, target_database));
    }
}

pub fn rebuild_startup_packet(body: &[u8], target_database: &str) -> Vec<u8> {
    let mut pairs = parse_kv_pairs(body);
    let mut replaced = false;
    for (k, v) in &mut pairs {
        if k == "database" {
            if !is_passthrough_database(v) {
                *v = target_database.to_string();
            }
            replaced = true;
        }
    }
    if !replaced {
        pairs.push(("database".to_string(), target_database.to_string()));
    }

    encode_startup_packet(&pairs)
}

pub fn is_passthrough_database(db_name: &str) -> bool {
    matches!(db_name, "postgres" | "template0" | "template1")
        || db_name.starts_with("prisma_migrate_shadow_db")
        || db_name.starts_with("snapdb_")
}

pub fn encode_startup_packet(pairs: &[(String, String)]) -> Vec<u8> {
    let mut payload = Vec::new();
    for (k, v) in pairs {
        payload.extend_from_slice(k.as_bytes());
        payload.push(0);
        payload.extend_from_slice(v.as_bytes());
        payload.push(0);
    }
    payload.push(0);

    let total_len = (8 + payload.len()) as u32;
    let mut packet = Vec::with_capacity(total_len as usize);
    packet.extend_from_slice(&total_len.to_be_bytes());
    packet.extend_from_slice(&PG_PROTOCOL_V3.to_be_bytes());
    packet.extend_from_slice(&payload);
    packet
}

pub fn parse_kv_pairs(body: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut parts = body.split(|&b| b == 0);
    while let Some(key_bytes) = parts.next() {
        if key_bytes.is_empty() {
            break;
        }
        let Some(val_bytes) = parts.next() else {
            break;
        };
        let key = String::from_utf8_lossy(key_bytes).into_owned();
        let val = String::from_utf8_lossy(val_bytes).into_owned();
        pairs.push((key, val));
    }
    pairs
}

pub fn encode_ssl_request() -> [u8; 8] {
    let mut buf = [0u8; 8];
    buf[0..4].copy_from_slice(&8u32.to_be_bytes());
    buf[4..8].copy_from_slice(&PG_SSL_REQUEST_CODE.to_be_bytes());
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_app_database_but_passes_through_shadow_and_system_dbs() {
        let app_pkt = encode_startup_packet(&[
            ("user".to_string(), "postgres".to_string()),
            ("database".to_string(), "app_dev".to_string()),
        ]);
        let rewritten = rebuild_startup_packet(&app_pkt[8..], "snapdb_br_feat");
        let kv = parse_kv_pairs(&rewritten[8..]);
        assert!(kv.contains(&("database".to_string(), "snapdb_br_feat".to_string())));

        for passthrough in [
            "postgres",
            "template1",
            "prisma_migrate_shadow_db_9c12ab",
            "snapdb_repo_eph_01abc",
        ] {
            let pkt = encode_startup_packet(&[
                ("user".to_string(), "postgres".to_string()),
                ("database".to_string(), passthrough.to_string()),
            ]);
            let rebuilt = rebuild_startup_packet(&pkt[8..], "snapdb_br_feat");
            let pairs = parse_kv_pairs(&rebuilt[8..]);
            assert!(
                pairs.contains(&("database".to_string(), passthrough.to_string())),
                "expected {passthrough} to pass through untouched"
            );
        }
    }
}

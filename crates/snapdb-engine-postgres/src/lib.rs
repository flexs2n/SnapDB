mod introspect;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use native_tls::TlsConnector;
use postgres_native_tls::MakeTlsConnector;
use snapdb_cow::{CopyOnWriteBackend, FsCapability, OsCowBackend};
use snapdb_engine::{
    BranchReceipt, CanonicalRow, ConnectionBlocker, DatabaseEngine, EngineError, ReadSession,
    SchemaIr, SnapshotReceipt, TableIr, validate_local_dsn,
};
use tokio::process::Command;
use tokio_postgres::{Client, NoTls};
use url::Url;
use zeroize::Zeroizing;

use crate::introspect::quote_ident;

#[derive(Clone)]
pub struct PostgresEngine {
    base_dsn: Zeroizing<String>,
    probe_dir: PathBuf,
    file_copy_override: Option<String>,
    docker_detected: bool,
}

impl std::fmt::Debug for PostgresEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresEngine")
            .field("base_dsn", &"<redacted>")
            .field("probe_dir", &self.probe_dir)
            .field("file_copy_override", &self.file_copy_override)
            .field("docker_detected", &self.docker_detected)
            .finish()
    }
}

impl PostgresEngine {
    pub fn new(
        base_dsn: Zeroizing<String>,
        probe_dir: PathBuf,
        file_copy_override: Option<String>,
        docker_detected: bool,
    ) -> Result<Self, EngineError> {
        validate_local_dsn(&base_dsn)?;
        Ok(Self {
            base_dsn,
            probe_dir,
            file_copy_override,
            docker_detected,
        })
    }

    pub fn dsn_for_database(&self, db_name: &str) -> Result<Zeroizing<String>, EngineError> {
        Ok(Zeroizing::new(rewrite_dsn_database(
            &self.base_dsn,
            db_name,
        )?))
    }

    async fn connect_database(&self, db_name: &str) -> Result<Client, EngineError> {
        let dsn = self.dsn_for_database(db_name)?;
        connect_raw(&dsn).await
    }

    async fn connect_admin(&self) -> Result<Client, EngineError> {
        match self.connect_database("postgres").await {
            Ok(client) => Ok(client),
            Err(_) => self.connect_database("template1").await,
        }
    }

    async fn select_copy_mode(
        &self,
        admin: &Client,
        fs_cap: &FsCapability,
    ) -> Result<(Option<&'static str>, &'static str), EngineError> {
        let version_num = query_server_version(admin).await?;
        if version_num < 180_000 {
            let label = if self.docker_detected {
                "pg_copy_docker"
            } else {
                "pg_copy"
            };
            return Ok((None, label));
        }

        if let Some(override_mode) = &self.file_copy_override {
            if override_mode.eq_ignore_ascii_case("clone") {
                return Ok((Some("clone"), "pg_clone"));
            }
            return Ok((Some("copy"), "pg_copy"));
        }

        if self.docker_detected {
            return Ok((Some("copy"), "pg_copy_docker"));
        }

        let data_dir = query_data_directory(admin).await;
        match data_dir {
            Some(pg_data) if Path::new(&pg_data).exists() => {
                let same_fs =
                    OsCowBackend::same_mount(Path::new(&pg_data), &self.probe_dir).unwrap_or(false);
                if same_fs && fs_cap.supports_cow {
                    Ok((Some("clone"), "pg_clone"))
                } else {
                    Ok((Some("copy"), "pg_copy"))
                }
            }
            Some(_) => Ok((Some("copy"), "pg_copy_docker")),
            None => Ok((Some("copy"), "pg_copy")),
        }
    }

    async fn clone_database(
        &self,
        admin: &Client,
        template_db: &str,
        target_db: &str,
        fs_cap: &FsCapability,
        quiesce: bool,
    ) -> Result<&'static str, EngineError> {
        let blockers = query_active_connections(admin, template_db).await?;
        if !blockers.is_empty() {
            if quiesce {
                terminate_connections(admin, template_db).await?;
            } else {
                return Err(EngineError::ActiveConnections(blockers));
            }
        }

        let (copy_setting, cow_label) = self.select_copy_mode(admin, fs_cap).await?;
        if let Some(mode) = copy_setting {
            let set_sql = format!("SET file_copy_method = '{mode}'");
            admin
                .batch_execute(&set_sql)
                .await
                .map_err(|e| EngineError::Backend(e.to_string()))?;
        }

        let create_sql = format!(
            "CREATE DATABASE {} TEMPLATE {} STRATEGY = FILE_COPY",
            quote_ident(target_db),
            quote_ident(template_db)
        );
        match admin.batch_execute(&create_sql).await {
            Ok(()) => Ok(cow_label),
            Err(err) if quiesce && is_template_busy_error(&err.to_string()) => {
                self.logical_clone_database(admin, template_db, target_db)
                    .await?;
                Ok("pg_logical")
            }
            Err(err) => Err(EngineError::Backend(err.to_string())),
        }
    }

    async fn logical_clone_database(
        &self,
        admin: &Client,
        source_db: &str,
        target_db: &str,
    ) -> Result<(), EngineError> {
        let create_sql = format!("CREATE DATABASE {}", quote_ident(target_db));
        admin
            .batch_execute(&create_sql)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?;

        let src_dsn = self.dsn_for_database(source_db)?;
        let dst_dsn = self.dsn_for_database(target_db)?;

        let result = stream_pg_dump_to_psql(&src_dsn, &dst_dsn).await;
        if result.is_err() {
            let drop_sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(target_db));
            let _ = admin.batch_execute(&drop_sql).await;
        }
        result
    }
}

#[async_trait]
impl DatabaseEngine for PostgresEngine {
    fn engine_name(&self) -> &'static str {
        "postgres"
    }

    fn validate_local_only(&self) -> Result<(), EngineError> {
        validate_local_dsn(&self.base_dsn)
    }

    async fn create_snapshot(
        &self,
        source_ref: &str,
        dest_ref: &str,
    ) -> Result<SnapshotReceipt, EngineError> {
        self.create_snapshot_quiesced(source_ref, dest_ref, false)
            .await
    }

    async fn create_snapshot_quiesced(
        &self,
        source_ref: &str,
        dest_ref: &str,
        quiesce: bool,
    ) -> Result<SnapshotReceipt, EngineError> {
        let admin = self.connect_admin().await?;
        let fs_cap = OsCowBackend
            .probe(&self.probe_dir)
            .unwrap_or_else(|_| FsCapability {
                mount_point: self.probe_dir.clone(),
                supports_cow: false,
                method: snapdb_cow::CloneMethod::FallbackCopy,
            });
        let _ = self
            .clone_database(&admin, source_ref, dest_ref, &fs_cap, quiesce)
            .await?;
        let size_bytes = query_database_size(&admin, dest_ref).await.unwrap_or(0);
        self.health_check(dest_ref).await?;

        Ok(SnapshotReceipt {
            storage_ref: dest_ref.to_string(),
            blake3_digest: None,
            size_bytes,
            verified: true,
        })
    }

    async fn create_branch(
        &self,
        from_ref: &str,
        branch_ref: &str,
        fs_cap: &FsCapability,
    ) -> Result<BranchReceipt, EngineError> {
        self.create_branch_quiesced(from_ref, branch_ref, fs_cap, false)
            .await
    }

    async fn create_branch_quiesced(
        &self,
        from_ref: &str,
        branch_ref: &str,
        fs_cap: &FsCapability,
        quiesce: bool,
    ) -> Result<BranchReceipt, EngineError> {
        let admin = self.connect_admin().await?;
        let cow_method = self
            .clone_database(&admin, from_ref, branch_ref, fs_cap, quiesce)
            .await?;

        Ok(BranchReceipt {
            storage_ref: branch_ref.to_string(),
            cow_method: cow_method.to_string(),
        })
    }

    async fn active_connections(
        &self,
        target_ref: &str,
    ) -> Result<Vec<ConnectionBlocker>, EngineError> {
        let admin = self.connect_admin().await?;
        query_active_connections(&admin, target_ref).await
    }

    async fn preserve_target(
        &self,
        target_ref: &str,
        recovery_ref: &str,
        force: bool,
    ) -> Result<(), EngineError> {
        let admin = self.connect_admin().await?;
        if force {
            terminate_connections(&admin, target_ref).await?;
        }
        let sql = format!(
            "ALTER DATABASE {} RENAME TO {}",
            quote_ident(target_ref),
            quote_ident(recovery_ref)
        );
        admin
            .batch_execute(&sql)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))
    }

    async fn swap_from_snapshot(
        &self,
        target_ref: &str,
        snapshot_ref: &str,
        fs_cap: &FsCapability,
        force: bool,
    ) -> Result<(), EngineError> {
        let admin = self.connect_admin().await?;
        let blockers = query_active_connections(&admin, target_ref).await?;
        if !blockers.is_empty() {
            if force {
                terminate_connections(&admin, target_ref).await?;
            } else {
                return Err(EngineError::ActiveConnections(blockers));
            }
        }
        let _ = self
            .clone_database(&admin, snapshot_ref, target_ref, fs_cap, force)
            .await?;
        Ok(())
    }

    async fn restore_recovery(
        &self,
        target_ref: &str,
        recovery_ref: &str,
    ) -> Result<(), EngineError> {
        let admin = self.connect_admin().await?;
        let _ = terminate_connections(&admin, target_ref).await;
        let drop_sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(target_ref));
        admin
            .batch_execute(&drop_sql)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        let rename_sql = format!(
            "ALTER DATABASE {} RENAME TO {}",
            quote_ident(recovery_ref),
            quote_ident(target_ref)
        );
        admin
            .batch_execute(&rename_sql)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))
    }

    async fn health_check(&self, target_ref: &str) -> Result<(), EngineError> {
        let client = self.connect_database(target_ref).await?;
        client
            .query_one("SELECT 1", &[])
            .await
            .map_err(|e| EngineError::IntegrityFailed(e.to_string()))?;
        Ok(())
    }

    async fn drop_storage(&self, storage_ref: &str) -> Result<(), EngineError> {
        let admin = self.connect_admin().await?;
        let sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(storage_ref));
        admin
            .batch_execute(&sql)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))
    }

    async fn storage_size_bytes(&self, target_ref: &str) -> u64 {
        let Ok(admin) = self.connect_admin().await else {
            return 0;
        };
        query_database_size(&admin, target_ref).await.unwrap_or(0)
    }

    async fn sweep_orphaned_ephemeral(&self, repo_prefix: &str) -> Result<usize, EngineError> {
        let admin = self.connect_admin().await?;
        let p_eph = format!("{repo_prefix}_eph_%");
        let p_ci = format!("{repo_prefix}_ci_w%");
        let p_guard = format!("{repo_prefix}_guard_%");
        let rows = admin
            .query(
                "SELECT datname FROM pg_database
                 WHERE (datname LIKE $1 OR datname LIKE $2 OR datname LIKE $3)
                   AND NOT datistemplate",
                &[&p_eph, &p_ci, &p_guard],
            )
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        let mut dropped = 0usize;
        for row in rows {
            let db_name: String = row.get(0);
            if query_active_connections(&admin, &db_name)
                .await
                .unwrap_or_default()
                .is_empty()
            {
                let sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(&db_name));
                if admin.batch_execute(&sql).await.is_ok() {
                    dropped += 1;
                }
            }
        }
        Ok(dropped)
    }

    async fn introspect_schema(&self, target_ref: &str) -> Result<SchemaIr, EngineError> {
        let client = self.connect_database(target_ref).await?;
        introspect::introspect_schema(&client).await
    }

    async fn estimate_row_count(
        &self,
        target_ref: &str,
        table: &str,
    ) -> Result<usize, EngineError> {
        let client = self.connect_database(target_ref).await?;
        introspect::estimate_row_count(&client, table).await
    }

    async fn open_read_session<'a>(
        &'a self,
        target_ref: &str,
    ) -> Result<Box<dyn ReadSession + 'a>, EngineError> {
        let client = self.connect_database(target_ref).await?;
        Ok(Box::new(PostgresReadSession { client }))
    }

    async fn fetch_pk_chunk(
        &self,
        target_ref: &str,
        table: &TableIr,
        after_pk: Option<&[snapdb_engine::CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        let client = self.connect_database(target_ref).await?;
        introspect::fetch_pk_chunk(&client, table, after_pk, limit).await
    }
}

struct PostgresReadSession {
    client: Client,
}

#[async_trait]
impl ReadSession for PostgresReadSession {
    async fn introspect_schema(&self) -> Result<SchemaIr, EngineError> {
        introspect::introspect_schema(&self.client).await
    }

    async fn estimate_row_count(&self, table: &str) -> Result<usize, EngineError> {
        introspect::estimate_row_count(&self.client, table).await
    }

    async fn fetch_pk_chunk(
        &self,
        table: &TableIr,
        after_pk: Option<&[snapdb_engine::CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        introspect::fetch_pk_chunk(&self.client, table, after_pk, limit).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostgresSslMode {
    Disable,
    Allow,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

pub fn parse_ssl_mode(dsn: &str) -> PostgresSslMode {
    if let Ok(parsed) = Url::parse(dsn) {
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("sslmode") {
                return ssl_mode_from_str(&v);
            }
        }
    }
    if let Ok(env_val) = std::env::var("PGSSLMODE") {
        return ssl_mode_from_str(&env_val);
    }
    PostgresSslMode::Prefer
}

fn ssl_mode_from_str(raw: &str) -> PostgresSslMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "disable" => PostgresSslMode::Disable,
        "allow" => PostgresSslMode::Allow,
        "require" => PostgresSslMode::Require,
        "verify-ca" => PostgresSslMode::VerifyCa,
        "verify-full" => PostgresSslMode::VerifyFull,
        _ => PostgresSslMode::Prefer,
    }
}

fn build_tls_connector(mode: PostgresSslMode) -> Result<MakeTlsConnector, EngineError> {
    let mut builder = TlsConnector::builder();
    match mode {
        PostgresSslMode::VerifyFull => {}
        PostgresSslMode::VerifyCa => {
            builder.danger_accept_invalid_hostnames(true);
        }
        PostgresSslMode::Allow | PostgresSslMode::Prefer | PostgresSslMode::Require => {
            builder.danger_accept_invalid_certs(true);
            builder.danger_accept_invalid_hostnames(true);
        }
        PostgresSslMode::Disable => {}
    }
    let connector = builder
        .build()
        .map_err(|e| EngineError::Backend(format!("tls connector error: {e}")))?;
    Ok(MakeTlsConnector::new(connector))
}

pub async fn connect_dsn(dsn: &str) -> Result<Client, EngineError> {
    validate_local_dsn(dsn)?;
    connect_raw(dsn).await
}

async fn connect_raw(dsn: &str) -> Result<Client, EngineError> {
    let mode = parse_ssl_mode(dsn);
    if mode == PostgresSslMode::Disable {
        let (client, connection) = tokio_postgres::connect(dsn, NoTls)
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        return Ok(client);
    }

    let tls = build_tls_connector(mode)?;
    match tokio_postgres::connect(dsn, tls).await {
        Ok((client, connection)) => {
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
        Err(tls_err) if matches!(mode, PostgresSslMode::Allow | PostgresSslMode::Prefer) => {
            let (client, connection) = tokio_postgres::connect(dsn, NoTls)
                .await
                .map_err(|_| EngineError::Backend(tls_err.to_string()))?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
        Err(err) => Err(EngineError::Backend(err.to_string())),
    }
}

fn is_template_busy_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("is being accessed by other users")
        || lower.contains("source database")
        || lower.contains("object_in_use")
}

async fn stream_pg_dump_to_psql(src_dsn: &str, dst_dsn: &str) -> Result<(), EngineError> {
    let mut dump_child = Command::new("pg_dump")
        .args(["--no-owner", "--no-privileges", "--dbname", src_dsn])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| EngineError::Backend(format!("failed to invoke pg_dump: {e}")))?;

    let dump_stdout = dump_child
        .stdout
        .take()
        .ok_or_else(|| EngineError::Backend("pg_dump stdout pipe unavailable".to_string()))?;
    let dump_stderr_pipe = dump_child.stderr.take();

    let mut psql_child = Command::new("psql")
        .args(["-v", "ON_ERROR_STOP=1", "--dbname", dst_dsn])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| EngineError::Backend(format!("failed to invoke psql: {e}")))?;

    let mut psql_stdin = psql_child
        .stdin
        .take()
        .ok_or_else(|| EngineError::Backend("psql stdin pipe unavailable".to_string()))?;

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = dump_stderr_pipe {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut buf).await;
        }
        buf
    });

    let mut reader = dump_stdout;
    let copy_res = tokio::io::copy(&mut reader, &mut psql_stdin).await;
    drop(psql_stdin);

    let psql_out = psql_child
        .wait_with_output()
        .await
        .map_err(|e| EngineError::Backend(format!("psql wait failed: {e}")))?;
    let dump_status = dump_child
        .wait()
        .await
        .map_err(|e| EngineError::Backend(format!("pg_dump wait failed: {e}")))?;
    let dump_stderr = stderr_task.await.unwrap_or_default();

    if let Err(e) = copy_res {
        return Err(EngineError::Backend(format!(
            "pg_dump to psql pipe error: {e}"
        )));
    }
    if !dump_status.success() {
        return Err(EngineError::Backend(format!(
            "pg_dump failed: {}",
            String::from_utf8_lossy(&dump_stderr).trim()
        )));
    }
    if !psql_out.status.success() {
        return Err(EngineError::Backend(format!(
            "psql restore failed: {}",
            String::from_utf8_lossy(&psql_out.stderr).trim()
        )));
    }
    Ok(())
}

async fn query_server_version(client: &Client) -> Result<u32, EngineError> {
    let row = client
        .query_one("SHOW server_version_num", &[])
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let raw: String = row.get(0);
    raw.parse::<u32>()
        .map_err(|e| EngineError::Backend(e.to_string()))
}

async fn query_data_directory(client: &Client) -> Option<String> {
    let row = client.query_one("SHOW data_directory", &[]).await.ok()?;
    Some(row.get(0))
}

async fn query_database_size(client: &Client, db_name: &str) -> Result<u64, EngineError> {
    let row = client
        .query_one("SELECT pg_database_size($1)", &[&db_name])
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let size: i64 = row.get(0);
    Ok(size.max(0) as u64)
}

async fn query_active_connections(
    client: &Client,
    db_name: &str,
) -> Result<Vec<ConnectionBlocker>, EngineError> {
    let rows = client
        .query(
            "SELECT pid, application_name, state
             FROM pg_stat_activity
             WHERE datname = $1 AND pid <> pg_backend_pid()",
            &[&db_name],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let pid: i32 = row.get(0);
            let app: Option<String> = row.get(1);
            let state: Option<String> = row.get(2);
            ConnectionBlocker {
                pid: pid.max(0) as u64,
                application_name: app.filter(|s| !s.is_empty()),
                state,
            }
        })
        .collect())
}

async fn terminate_connections(client: &Client, db_name: &str) -> Result<(), EngineError> {
    client
        .execute(
            "SELECT pg_terminate_backend(pid)
             FROM pg_stat_activity
             WHERE datname = $1 AND pid <> pg_backend_pid()",
            &[&db_name],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    Ok(())
}

pub fn rewrite_dsn_database(base_dsn: &str, db_name: &str) -> Result<String, EngineError> {
    let mut parsed = Url::parse(base_dsn)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid postgres url: {e}")))?;
    parsed.set_path(db_name);
    Ok(parsed.to_string())
}

pub fn rewrite_dsn_host_port(base_dsn: &str, host: &str, port: u16) -> Result<String, EngineError> {
    let mut parsed = Url::parse(base_dsn)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid postgres url: {e}")))?;
    parsed
        .set_host(Some(host))
        .map_err(|_| EngineError::InvalidConfig(format!("invalid host: {host}")))?;
    parsed
        .set_port(Some(port))
        .map_err(|_| EngineError::InvalidConfig(format!("invalid port: {port}")))?;
    Ok(parsed.to_string())
}

pub fn extract_database_name(dsn: &str) -> Result<String, EngineError> {
    let parsed = Url::parse(dsn)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid postgres url: {e}")))?;
    let name = parsed.path().trim_start_matches('/');
    if name.is_empty() {
        return Err(EngineError::InvalidConfig(
            "postgres url must include a database name".to_string(),
        ));
    }
    Ok(name.to_string())
}

pub fn detect_docker_compose_postgres(repo_root: &Path) -> bool {
    for candidate in [
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ] {
        let path = repo_root.join(candidate);
        if let Ok(content) = std::fs::read_to_string(&path) {
            let lower = content.to_ascii_lowercase();
            if lower.contains("image: postgres") || lower.contains("image: \"postgres") {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_and_extracts_database_name() {
        let dsn = "postgres://postgres:secret@127.0.0.1:5432/app_dev?sslmode=disable";
        assert_eq!(extract_database_name(dsn).expect("extract"), "app_dev");
        let rewritten = rewrite_dsn_database(dsn, "snapdb_br_123").expect("rewrite");
        assert_eq!(
            rewritten,
            "postgres://postgres:secret@127.0.0.1:5432/snapdb_br_123?sslmode=disable"
        );
        let proxied = rewrite_dsn_host_port(&rewritten, "127.0.0.1", 54320).expect("proxy dsn");
        assert_eq!(
            proxied,
            "postgres://postgres:secret@127.0.0.1:54320/snapdb_br_123?sslmode=disable"
        );
    }

    #[test]
    fn parses_ssl_mode_variants() {
        assert_eq!(
            parse_ssl_mode("postgres://127.0.0.1:5432/app?sslmode=disable"),
            PostgresSslMode::Disable
        );
        assert_eq!(
            parse_ssl_mode("postgres://127.0.0.1:5432/app?sslmode=require"),
            PostgresSslMode::Require
        );
        assert_eq!(
            parse_ssl_mode("postgres://127.0.0.1:5432/app?sslmode=verify-ca"),
            PostgresSslMode::VerifyCa
        );
        assert_eq!(
            parse_ssl_mode("postgres://127.0.0.1:5432/app?sslmode=verify-full"),
            PostgresSslMode::VerifyFull
        );
        assert_eq!(
            parse_ssl_mode("postgres://127.0.0.1:5432/app"),
            PostgresSslMode::Prefer
        );
    }

    #[test]
    fn rejects_remote_postgres_dsn_on_construction() {
        let err = PostgresEngine::new(
            Zeroizing::new("postgres://u:p@db.prod.example.com:5432/app".to_string()),
            PathBuf::from("."),
            None,
            false,
        )
        .expect_err("must reject remote host");
        assert!(matches!(err, EngineError::RemoteHostRefused(_)));
    }
}

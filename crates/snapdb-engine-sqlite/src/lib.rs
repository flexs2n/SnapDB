mod handles;
mod introspect;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use snapdb_cow::{CopyOnWriteBackend, FsCapability, OsCowBackend};
use snapdb_engine::{
    BranchReceipt, CanonicalRow, ConnectionBlocker, DatabaseEngine, EngineError, ReadSession,
    SchemaIr, SnapshotReceipt, TableIr,
};

#[derive(Debug, Default, Clone)]
pub struct SqliteEngine;

impl SqliteEngine {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DatabaseEngine for SqliteEngine {
    fn engine_name(&self) -> &'static str {
        "sqlite"
    }

    fn validate_local_only(&self) -> Result<(), EngineError> {
        Ok(())
    }

    async fn create_snapshot(
        &self,
        source_ref: &str,
        dest_ref: &str,
    ) -> Result<SnapshotReceipt, EngineError> {
        let src = PathBuf::from(source_ref);
        let dst = PathBuf::from(dest_ref);
        tokio::task::spawn_blocking(move || create_snapshot_blocking(&src, &dst))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn create_branch(
        &self,
        from_ref: &str,
        branch_ref: &str,
        _fs_cap: &FsCapability,
    ) -> Result<BranchReceipt, EngineError> {
        let src = PathBuf::from(from_ref);
        let dst = PathBuf::from(branch_ref);
        tokio::task::spawn_blocking(move || create_branch_blocking(&src, &dst))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn active_connections(
        &self,
        target_ref: &str,
    ) -> Result<Vec<ConnectionBlocker>, EngineError> {
        let target = PathBuf::from(target_ref);
        tokio::task::spawn_blocking(move || handles::detect_blockers(&target))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn preserve_target(
        &self,
        target_ref: &str,
        recovery_ref: &str,
        _force: bool,
    ) -> Result<(), EngineError> {
        let target = PathBuf::from(target_ref);
        let recovery = PathBuf::from(recovery_ref);
        tokio::task::spawn_blocking(move || {
            create_snapshot_blocking(&target, &recovery)?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn swap_from_snapshot(
        &self,
        target_ref: &str,
        snapshot_ref: &str,
        _fs_cap: &FsCapability,
        force: bool,
    ) -> Result<(), EngineError> {
        let target = PathBuf::from(target_ref);
        let snapshot = PathBuf::from(snapshot_ref);
        tokio::task::spawn_blocking(move || {
            if !force {
                let blockers = handles::detect_blockers(&target)?;
                if !blockers.is_empty() {
                    return Err(EngineError::ActiveConnections(blockers));
                }
            }
            handles::remove_sidecars(&target)?;
            create_branch_blocking(&snapshot, &target)?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn restore_recovery(
        &self,
        target_ref: &str,
        recovery_ref: &str,
    ) -> Result<(), EngineError> {
        let target = PathBuf::from(target_ref);
        let recovery = PathBuf::from(recovery_ref);
        tokio::task::spawn_blocking(move || {
            handles::remove_sidecars(&target)?;
            create_branch_blocking(&recovery, &target)?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn health_check(&self, target_ref: &str) -> Result<(), EngineError> {
        let target = PathBuf::from(target_ref);
        tokio::task::spawn_blocking(move || verify_quick_check(&target))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn drop_storage(&self, storage_ref: &str) -> Result<(), EngineError> {
        let target = PathBuf::from(storage_ref);
        tokio::task::spawn_blocking(move || {
            set_writable(&target);
            let _ = handles::remove_sidecars(&target);
            if target.exists() {
                fs::remove_file(&target)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn introspect_schema(&self, target_ref: &str) -> Result<SchemaIr, EngineError> {
        let target = PathBuf::from(target_ref);
        tokio::task::spawn_blocking(move || {
            let conn = open_readonly(&target)?;
            introspect::introspect_schema(&conn)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn estimate_row_count(
        &self,
        target_ref: &str,
        table: &str,
    ) -> Result<usize, EngineError> {
        let target = PathBuf::from(target_ref);
        let table = table.to_string();
        tokio::task::spawn_blocking(move || {
            let conn = open_readonly(&target)?;
            introspect::estimate_row_count(&conn, &table)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn open_read_session<'a>(
        &'a self,
        target_ref: &str,
    ) -> Result<Box<dyn ReadSession + 'a>, EngineError> {
        let target = PathBuf::from(target_ref);
        let conn = tokio::task::spawn_blocking(move || open_readonly(&target))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))??;
        Ok(Box::new(SqliteReadSession {
            conn: Arc::new(Mutex::new(conn)),
        }))
    }

    async fn fetch_pk_chunk(
        &self,
        target_ref: &str,
        table: &TableIr,
        after_pk: Option<&[snapdb_engine::CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        let target = PathBuf::from(target_ref);
        let table = table.clone();
        let after_owned = after_pk.map(|s| s.to_vec());
        tokio::task::spawn_blocking(move || {
            let conn = open_readonly(&target)?;
            introspect::fetch_pk_chunk(&conn, &table, after_owned.as_deref(), limit)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }
}

struct SqliteReadSession {
    conn: Arc<Mutex<Connection>>,
}

#[async_trait]
impl ReadSession for SqliteReadSession {
    async fn introspect_schema(&self) -> Result<SchemaIr, EngineError> {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|e| EngineError::Backend(e.to_string()))?;
            introspect::introspect_schema(&guard)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn estimate_row_count(&self, table: &str) -> Result<usize, EngineError> {
        let conn = Arc::clone(&self.conn);
        let table = table.to_string();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|e| EngineError::Backend(e.to_string()))?;
            introspect::estimate_row_count(&guard, &table)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn fetch_pk_chunk(
        &self,
        table: &TableIr,
        after_pk: Option<&[snapdb_engine::CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        let conn = Arc::clone(&self.conn);
        let table = table.clone();
        let after_owned = after_pk.map(|s| s.to_vec());
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|e| EngineError::Backend(e.to_string()))?;
            introspect::fetch_pk_chunk(&guard, &table, after_owned.as_deref(), limit)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }
}

static SNAPSHOT_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn create_snapshot_blocking(src: &Path, dst: &Path) -> Result<SnapshotReceipt, EngineError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = SNAPSHOT_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_dst = dst.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let _ = fs::remove_file(&tmp_dst);
    let _ = handles::remove_sidecars(&tmp_dst);

    let backup_result = run_online_backup(src, &tmp_dst);
    if let Err(err) = backup_result {
        let _ = fs::remove_file(&tmp_dst);
        let _ = handles::remove_sidecars(&tmp_dst);
        return Err(err);
    }

    let _ = handles::remove_sidecars(&tmp_dst);
    verify_quick_check(&tmp_dst)?;
    let digest = hash_file_blake3(&tmp_dst)?;
    let size_bytes = fs::metadata(&tmp_dst)?.len();

    set_writable(dst);
    fs::rename(&tmp_dst, dst)?;
    set_readonly(dst)?;

    Ok(SnapshotReceipt {
        storage_ref: dst.to_string_lossy().into_owned(),
        blake3_digest: Some(digest),
        size_bytes,
        verified: true,
    })
}

fn create_branch_blocking(src: &Path, dst: &Path) -> Result<BranchReceipt, EngineError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    set_writable(dst);
    let _ = handles::remove_sidecars(dst);

    let backend = OsCowBackend;
    let method = backend.clone_file(src, dst)?;
    set_writable(dst);

    Ok(BranchReceipt {
        storage_ref: dst.to_string_lossy().into_owned(),
        cow_method: method.as_str().to_string(),
    })
}

fn run_online_backup(src: &Path, dst: &Path) -> Result<(), EngineError> {
    let src_conn = open_readonly(src)?;
    let mut dst_conn = Connection::open(dst).map_err(|e| EngineError::Backend(e.to_string()))?;
    {
        let backup = Backup::new(&src_conn, &mut dst_conn)
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        backup
            .run_to_completion(100, Duration::from_millis(5), None)
            .map_err(|e| EngineError::Backend(e.to_string()))?;
    }
    dst_conn
        .execute_batch("PRAGMA journal_mode = DELETE; PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    Ok(())
}

fn open_readonly(path: &Path) -> Result<Connection, EngineError> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| EngineError::Backend(format!("{}: {e}", path.display())))
}

fn verify_quick_check(path: &Path) -> Result<(), EngineError> {
    let conn = open_readonly(path)?;
    let status: String = conn
        .query_row("PRAGMA quick_check;", [], |row| row.get(0))
        .map_err(|e| EngineError::IntegrityFailed(e.to_string()))?;
    if status.eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(EngineError::IntegrityFailed(status))
    }
}

fn hash_file_blake3(path: &Path) -> Result<String, EngineError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn set_readonly(path: &Path) -> Result<(), EngineError> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)?;
    Ok(())
}

fn set_writable(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(0o644);
            }
            #[cfg(not(unix))]
            {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
            }
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snapdb_cow::CloneMethod;
    use tempfile::tempdir;

    fn seed_db(path: &Path) {
        let conn = Connection::open(path).expect("open");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, age INTEGER);
             CREATE INDEX idx_users_email ON users(email);
             INSERT INTO users (id, email, age) VALUES (1, 'a@example.com', 30), (2, 'b@example.com', 25);",
        )
        .expect("seed");
    }

    #[tokio::test]
    async fn snapshot_branch_introspect_and_rewind_work_end_to_end() {
        let dir = tempdir().expect("tempdir");
        let src = dir.path().join("app.db");
        let snap = dir.path().join("snap.db");
        let branch = dir.path().join("branch.db");
        let recovery = dir.path().join("recovery.db");
        seed_db(&src);

        let engine = SqliteEngine::new();
        let receipt = engine
            .create_snapshot(&src.to_string_lossy(), &snap.to_string_lossy())
            .await
            .expect("snapshot");
        assert!(receipt.verified);
        assert!(receipt.blake3_digest.is_some());
        assert!(fs::metadata(&snap).expect("meta").permissions().readonly());

        let fs_cap = FsCapability {
            mount_point: dir.path().to_path_buf(),
            supports_cow: false,
            method: CloneMethod::FallbackCopy,
        };
        engine
            .create_branch(&snap.to_string_lossy(), &branch.to_string_lossy(), &fs_cap)
            .await
            .expect("branch");

        let schema = engine
            .introspect_schema(&branch.to_string_lossy())
            .await
            .expect("schema");
        let users = schema.tables.get("users").expect("users table");
        assert_eq!(users.primary_key, vec!["id".to_string()]);
        assert!(users.indexes.contains_key("idx_users_email"));

        let rows = engine
            .fetch_pk_chunk(&branch.to_string_lossy(), users, None, 10)
            .await
            .expect("rows");
        assert_eq!(rows.len(), 2);

        {
            let conn = Connection::open(&branch).expect("open branch");
            conn.execute("DELETE FROM users WHERE id = 2", [])
                .expect("delete");
        }
        assert_eq!(
            engine
                .estimate_row_count(&branch.to_string_lossy(), "users")
                .await
                .expect("count"),
            1
        );

        engine
            .preserve_target(
                &branch.to_string_lossy(),
                &recovery.to_string_lossy(),
                false,
            )
            .await
            .expect("preserve");
        engine
            .swap_from_snapshot(
                &branch.to_string_lossy(),
                &snap.to_string_lossy(),
                &fs_cap,
                false,
            )
            .await
            .expect("swap");
        engine
            .health_check(&branch.to_string_lossy())
            .await
            .expect("health");

        assert_eq!(
            engine
                .estimate_row_count(&branch.to_string_lossy(), "users")
                .await
                .expect("restored count"),
            2
        );
    }
}

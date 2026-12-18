mod cli;
mod handles;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use snapdb_cow::{CopyOnWriteBackend, FsCapability, OsCowBackend};
use snapdb_engine::{
    BranchReceipt, CanonicalRow, ConnectionBlocker, DatabaseEngine, EngineError, SchemaIr,
    SnapshotReceipt, TableIr,
};

#[derive(Debug, Default, Clone)]
pub struct DuckDbEngine;

impl DuckDbEngine {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DatabaseEngine for DuckDbEngine {
    fn engine_name(&self) -> &'static str {
        "duckdb"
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
            handles::remove_wal_sidecar(&target)?;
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
            handles::remove_wal_sidecar(&target)?;
            create_branch_blocking(&recovery, &target)?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn health_check(&self, target_ref: &str) -> Result<(), EngineError> {
        let target = PathBuf::from(target_ref);
        tokio::task::spawn_blocking(move || {
            if !target.exists() {
                return Err(EngineError::IntegrityFailed(format!(
                    "duckdb file missing: {}",
                    target.display()
                )));
            }
            cli::health_check(&target)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn drop_storage(&self, storage_ref: &str) -> Result<(), EngineError> {
        let target = PathBuf::from(storage_ref);
        tokio::task::spawn_blocking(move || {
            set_writable(&target);
            let _ = handles::remove_wal_sidecar(&target);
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
        tokio::task::spawn_blocking(move || cli::introspect_schema(&target))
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
        tokio::task::spawn_blocking(move || cli::estimate_row_count(&target, &table))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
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
            cli::fetch_pk_chunk(&target, &table, after_owned.as_deref(), limit)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }
}

fn create_snapshot_blocking(src: &Path, dst: &Path) -> Result<SnapshotReceipt, EngineError> {
    let blockers = handles::detect_blockers(src)?;
    if !blockers.is_empty() {
        return Err(EngineError::ActiveConnections(blockers));
    }

    let wal = handles::wal_path(src);
    let checkpoint_res = cli::checkpoint(src);
    if let Err(err) = &checkpoint_res
        && wal.exists()
        && fs::metadata(&wal).map(|m| m.len() > 0).unwrap_or(true)
    {
        return Err(EngineError::IntegrityFailed(format!(
            "cannot snapshot duckdb database with uncheckpointed WAL ({}): {err}",
            wal.display()
        )));
    }

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    set_writable(dst);
    let backend = OsCowBackend;
    backend.clone_file(src, dst)?;

    let verified = cli::health_check(dst).is_ok();
    let digest = hash_file_blake3(dst)?;
    let size_bytes = fs::metadata(dst)?.len();
    set_readonly(dst)?;

    Ok(SnapshotReceipt {
        storage_ref: dst.to_string_lossy().into_owned(),
        blake3_digest: Some(digest),
        size_bytes,
        verified,
    })
}

fn create_branch_blocking(src: &Path, dst: &Path) -> Result<BranchReceipt, EngineError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    set_writable(dst);
    let _ = handles::remove_wal_sidecar(dst);

    let backend = OsCowBackend;
    let method = backend.clone_file(src, dst)?;
    set_writable(dst);

    Ok(BranchReceipt {
        storage_ref: dst.to_string_lossy().into_owned(),
        cow_method: method.as_str().to_string(),
    })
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
    use serde_json::json;
    use snapdb_cow::CloneMethod;
    use snapdb_engine::{CanonicalValue, ColumnIr};
    use std::collections::BTreeMap;
    use tempfile::tempdir;

    #[tokio::test]
    async fn snapshot_branch_and_rewind_quiesced_duckdb_file() {
        let dir = tempdir().expect("tempdir");
        let src = dir.path().join("analytics.duckdb");
        let snap = dir.path().join("snap.duckdb");
        let branch = dir.path().join("branch.duckdb");
        fs::write(&src, b"DUCKDB_SIMULATED_PAYLOAD_V1").expect("write");

        let engine = DuckDbEngine::new();
        let receipt = engine
            .create_snapshot(&src.to_string_lossy(), &snap.to_string_lossy())
            .await
            .expect("snapshot");
        assert!(!receipt.verified);
        assert!(fs::metadata(&snap).expect("meta").permissions().readonly());
        assert!(engine.health_check(&snap.to_string_lossy()).await.is_err());

        let wal = handles::wal_path(&src);
        fs::write(&wal, b"UNCHECKPOINTED_WAL_BYTES").expect("write wal");
        let wal_err = engine
            .create_snapshot(
                &src.to_string_lossy(),
                &dir.path().join("snap2.duckdb").to_string_lossy(),
            )
            .await
            .expect_err("must refuse snapshot when uncheckpointed WAL cannot be checkpointed");
        assert!(matches!(wal_err, EngineError::IntegrityFailed(_)));
        let _ = fs::remove_file(&wal);

        let fs_cap = FsCapability {
            mount_point: dir.path().to_path_buf(),
            supports_cow: false,
            method: CloneMethod::FallbackCopy,
        };
        engine
            .create_branch(&snap.to_string_lossy(), &branch.to_string_lossy(), &fs_cap)
            .await
            .expect("branch");

        fs::write(&branch, b"MUTATED_PAYLOAD").expect("mutate");
        engine
            .swap_from_snapshot(
                &branch.to_string_lossy(),
                &snap.to_string_lossy(),
                &fs_cap,
                false,
            )
            .await
            .expect("rewind");
        assert_eq!(
            fs::read(&branch).expect("read"),
            b"DUCKDB_SIMULATED_PAYLOAD_V1"
        );
    }

    #[test]
    fn decodes_duckdb_json_rows_deterministically() {
        let table = TableIr {
            name: "events".to_string(),
            columns: vec![
                ColumnIr {
                    name: "id".to_string(),
                    sql_type: "BIGINT".to_string(),
                    nullable: false,
                    default_expr: None,
                },
                ColumnIr {
                    name: "active".to_string(),
                    sql_type: "BOOLEAN".to_string(),
                    nullable: false,
                    default_expr: None,
                },
            ],
            primary_key: vec!["id".to_string()],
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        };
        let rows = cli::decode_json_rows(&[json!({"id": 7, "active": true})], &table);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pk, vec![CanonicalValue::Int(7)]);
        assert_eq!(
            rows[0].values.get("active"),
            Some(&CanonicalValue::Bool(true))
        );
    }
}

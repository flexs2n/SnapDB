pub mod guard;
pub mod schema;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use snapdb_cow::{CowError, FsCapability};
use thiserror::Error;

pub use guard::validate_local_dsn;
pub use schema::{
    CanonicalRow, CanonicalValue, ColumnIr, ForeignKeyIr, IndexIr, SchemaIr, TableIr, TriggerIr,
    ViewIr,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionBlocker {
    pub pid: u64,
    pub application_name: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotReceipt {
    pub storage_ref: String,
    pub blake3_digest: Option<String>,
    pub size_bytes: u64,
    pub verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchReceipt {
    pub storage_ref: String,
    pub cow_method: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowStreamOutcome {
    Rows(Vec<CanonicalRow>),
    Skipped(RowSkipReason),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowSkipReason {
    NoPrimaryKey,
    ExceedsRowLimit,
    UnsupportedType,
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("remote database host refused by localhost guardrail: {0}")]
    RemoteHostRefused(String),
    #[error("active connections blocking operation")]
    ActiveConnections(Vec<ConnectionBlocker>),
    #[error("invalid engine configuration: {0}")]
    InvalidConfig(String),
    #[error("integrity verification failed: {0}")]
    IntegrityFailed(String),
    #[error("copy-on-write error: {0}")]
    Cow(#[from] CowError),
    #[error("database engine error: {0}")]
    Backend(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[async_trait]
pub trait ReadSession: Send + Sync {
    async fn introspect_schema(&self) -> Result<SchemaIr, EngineError>;
    async fn estimate_row_count(&self, table: &str) -> Result<usize, EngineError>;
    async fn fetch_pk_chunk(
        &self,
        table: &TableIr,
        after_pk: Option<&[CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError>;
}

struct FallbackReadSession<'a, E: DatabaseEngine + ?Sized> {
    engine: &'a E,
    target_ref: String,
}

#[async_trait]
impl<E: DatabaseEngine + ?Sized> ReadSession for FallbackReadSession<'_, E> {
    async fn introspect_schema(&self) -> Result<SchemaIr, EngineError> {
        self.engine.introspect_schema(&self.target_ref).await
    }

    async fn estimate_row_count(&self, table: &str) -> Result<usize, EngineError> {
        self.engine
            .estimate_row_count(&self.target_ref, table)
            .await
    }

    async fn fetch_pk_chunk(
        &self,
        table: &TableIr,
        after_pk: Option<&[CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        self.engine
            .fetch_pk_chunk(&self.target_ref, table, after_pk, limit)
            .await
    }
}

#[async_trait]
pub trait DatabaseEngine: Send + Sync {
    fn engine_name(&self) -> &'static str;
    fn validate_local_only(&self) -> Result<(), EngineError>;
    async fn create_snapshot(
        &self,
        source_ref: &str,
        dest_ref: &str,
    ) -> Result<SnapshotReceipt, EngineError>;
    async fn create_snapshot_quiesced(
        &self,
        source_ref: &str,
        dest_ref: &str,
        _quiesce: bool,
    ) -> Result<SnapshotReceipt, EngineError> {
        self.create_snapshot(source_ref, dest_ref).await
    }
    async fn create_branch(
        &self,
        from_ref: &str,
        branch_ref: &str,
        fs_cap: &FsCapability,
    ) -> Result<BranchReceipt, EngineError>;
    async fn create_branch_quiesced(
        &self,
        from_ref: &str,
        branch_ref: &str,
        fs_cap: &FsCapability,
        _quiesce: bool,
    ) -> Result<BranchReceipt, EngineError> {
        self.create_branch(from_ref, branch_ref, fs_cap).await
    }
    async fn open_read_session<'a>(
        &'a self,
        target_ref: &str,
    ) -> Result<Box<dyn ReadSession + 'a>, EngineError> {
        Ok(Box::new(FallbackReadSession {
            engine: self,
            target_ref: target_ref.to_string(),
        }))
    }
    async fn active_connections(
        &self,
        target_ref: &str,
    ) -> Result<Vec<ConnectionBlocker>, EngineError>;
    async fn preserve_target(
        &self,
        target_ref: &str,
        recovery_ref: &str,
        force: bool,
    ) -> Result<(), EngineError>;
    async fn swap_from_snapshot(
        &self,
        target_ref: &str,
        snapshot_ref: &str,
        fs_cap: &FsCapability,
        force: bool,
    ) -> Result<(), EngineError>;
    async fn restore_recovery(
        &self,
        target_ref: &str,
        recovery_ref: &str,
    ) -> Result<(), EngineError>;
    async fn health_check(&self, target_ref: &str) -> Result<(), EngineError>;
    async fn drop_storage(&self, storage_ref: &str) -> Result<(), EngineError>;
    async fn storage_size_bytes(&self, target_ref: &str) -> u64 {
        std::fs::metadata(target_ref).map(|m| m.len()).unwrap_or(0)
    }
    async fn sweep_orphaned_ephemeral(&self, _repo_prefix: &str) -> Result<usize, EngineError> {
        Ok(0)
    }
    async fn introspect_schema(&self, target_ref: &str) -> Result<SchemaIr, EngineError>;
    async fn estimate_row_count(&self, target_ref: &str, table: &str)
    -> Result<usize, EngineError>;
    async fn fetch_pk_chunk(
        &self,
        target_ref: &str,
        table: &TableIr,
        after_pk: Option<&[CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError>;
}

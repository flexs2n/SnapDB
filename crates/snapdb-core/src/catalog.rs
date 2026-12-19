use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use snapdb_cow::{CloneMethod, FsCapability};

use crate::CoreError;

const SCHEMA_VERSION: i32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub worktree_id: String,
    pub canonical_path: String,
    pub git_branch: Option<String>,
    pub active_branch_id: Option<String>,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchRecord {
    pub branch_id: String,
    pub name: String,
    pub engine: String,
    pub parent_snapshot: Option<String>,
    pub storage_ref: String,
    pub cow_method: String,
    pub is_protected: bool,
    #[serde(default = "default_branch_origin")]
    pub origin: String,
    pub created_at: i64,
}

fn default_branch_origin() -> String {
    "git_auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub snapshot_id: String,
    pub label: Option<String>,
    pub kind: String,
    pub branch_id: Option<String>,
    pub engine: String,
    pub storage_ref: String,
    pub git_commit_sha: Option<String>,
    pub migration_hash: Option<String>,
    pub summary_json: Option<String>,
    pub blake3_digest: Option<String>,
    pub size_bytes: u64,
    pub verified: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpJournalRecord {
    pub op_id: String,
    pub op_type: String,
    pub target_id: String,
    pub status: String,
    pub recovery_ref: Option<String>,
    pub error_message: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
}

pub struct Catalog {
    conn: Connection,
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(|e| CoreError::Catalog(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| CoreError::Catalog(e.to_string()))?;

        let catalog = Self { conn };
        catalog.migrate()?;
        Ok(catalog)
    }

    fn migrate(&self) -> Result<(), CoreError> {
        let current: i32 = self
            .conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        if current >= SCHEMA_VERSION {
            return Ok(());
        }

        if current < 1 {
            self.conn
                .execute_batch(
                    "BEGIN IMMEDIATE;
                CREATE TABLE IF NOT EXISTS branches (
                    branch_id         TEXT PRIMARY KEY,
                    name              TEXT NOT NULL UNIQUE,
                    engine            TEXT NOT NULL,
                    parent_snapshot   TEXT,
                    storage_ref       TEXT NOT NULL,
                    cow_method        TEXT NOT NULL,
                    is_protected      INTEGER NOT NULL DEFAULT 0,
                    origin            TEXT NOT NULL DEFAULT 'git_auto',
                    created_at        INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS worktrees (
                    worktree_id       TEXT PRIMARY KEY,
                    canonical_path    TEXT NOT NULL UNIQUE,
                    git_branch        TEXT,
                    active_branch_id  TEXT REFERENCES branches(branch_id) ON DELETE SET NULL,
                    last_seen_at      INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS snapshots (
                    snapshot_id       TEXT PRIMARY KEY,
                    label             TEXT,
                    kind              TEXT NOT NULL,
                    branch_id         TEXT REFERENCES branches(branch_id) ON DELETE SET NULL,
                    engine            TEXT NOT NULL,
                    storage_ref       TEXT NOT NULL,
                    git_commit_sha    TEXT,
                    migration_hash    TEXT,
                    summary_json      TEXT,
                    blake3_digest     TEXT,
                    size_bytes        INTEGER NOT NULL,
                    verified          INTEGER NOT NULL DEFAULT 0,
                    created_at        INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS op_journal (
                    op_id             TEXT PRIMARY KEY,
                    op_type           TEXT NOT NULL,
                    target_id         TEXT NOT NULL,
                    status            TEXT NOT NULL,
                    recovery_ref      TEXT,
                    error_message     TEXT,
                    started_at        INTEGER NOT NULL,
                    updated_at        INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS fs_capabilities (
                    mount_point       TEXT PRIMARY KEY,
                    supports_cow      INTEGER NOT NULL,
                    clone_method      TEXT NOT NULL,
                    probed_at         INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS schema_cache (
                    branch_id         TEXT PRIMARY KEY REFERENCES branches(branch_id) ON DELETE CASCADE,
                    schema_blake3     TEXT NOT NULL,
                    schema_ir_json    TEXT NOT NULL,
                    captured_at       INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS snapshot_schema_cache (
                    snapshot_id       TEXT PRIMARY KEY REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
                    schema_blake3     TEXT NOT NULL,
                    schema_ir_json    TEXT NOT NULL,
                    captured_at       INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_snapshots_branch_time ON snapshots(branch_id, created_at DESC);
                CREATE INDEX IF NOT EXISTS idx_op_journal_active ON op_journal(status)
                    WHERE status IN ('STARTED', 'PRESERVING', 'SWAPPING', 'VERIFYING');
                PRAGMA user_version = 2;
                COMMIT;",
                )
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
        } else if current < 2 {
            self.conn
                .execute_batch(
                    "BEGIN IMMEDIATE;
                ALTER TABLE branches ADD COLUMN origin TEXT NOT NULL DEFAULT 'git_auto';
                CREATE TABLE IF NOT EXISTS snapshot_schema_cache (
                    snapshot_id       TEXT PRIMARY KEY REFERENCES snapshots(snapshot_id) ON DELETE CASCADE,
                    schema_blake3     TEXT NOT NULL,
                    schema_ir_json    TEXT NOT NULL,
                    captured_at       INTEGER NOT NULL
                );
                PRAGMA user_version = 2;
                COMMIT;",
                )
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
        }

        Ok(())
    }

    pub fn upsert_worktree(
        &self,
        worktree_id: &str,
        canonical_path: &str,
        git_branch: Option<&str>,
        active_branch_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "INSERT INTO worktrees (worktree_id, canonical_path, git_branch, active_branch_id, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(worktree_id) DO UPDATE SET
                   canonical_path = excluded.canonical_path,
                   git_branch = excluded.git_branch,
                   active_branch_id = COALESCE(excluded.active_branch_id, worktrees.active_branch_id),
                   last_seen_at = excluded.last_seen_at",
                params![worktree_id, canonical_path, git_branch, active_branch_id, now],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn get_worktree(&self, worktree_id: &str) -> Result<Option<WorktreeRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT worktree_id, canonical_path, git_branch, active_branch_id, last_seen_at
                 FROM worktrees WHERE worktree_id = ?1",
                params![worktree_id],
                |row| {
                    Ok(WorktreeRecord {
                        worktree_id: row.get(0)?,
                        canonical_path: row.get(1)?,
                        git_branch: row.get(2)?,
                        active_branch_id: row.get(3)?,
                        last_seen_at: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeRecord>, CoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT worktree_id, canonical_path, git_branch, active_branch_id, last_seen_at
                 FROM worktrees ORDER BY last_seen_at DESC",
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(WorktreeRecord {
                    worktree_id: row.get(0)?,
                    canonical_path: row.get(1)?,
                    git_branch: row.get(2)?,
                    active_branch_id: row.get(3)?,
                    last_seen_at: row.get(4)?,
                })
            })
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn delete_worktree(&self, worktree_id: &str) -> Result<(), CoreError> {
        self.conn
            .execute(
                "DELETE FROM worktrees WHERE worktree_id = ?1",
                params![worktree_id],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn insert_branch(&self, rec: &BranchRecord) -> Result<(), CoreError> {
        self.conn
            .execute(
                "INSERT INTO branches (branch_id, name, engine, parent_snapshot, storage_ref, cow_method, is_protected, origin, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    rec.branch_id,
                    rec.name,
                    rec.engine,
                    rec.parent_snapshot,
                    rec.storage_ref,
                    rec.cow_method,
                    i32::from(rec.is_protected),
                    rec.origin,
                    rec.created_at
                ],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn get_branch_by_name(&self, name: &str) -> Result<Option<BranchRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT branch_id, name, engine, parent_snapshot, storage_ref, cow_method, is_protected, origin, created_at
                 FROM branches WHERE name = ?1",
                params![name],
                map_branch_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn get_branch_by_id(&self, branch_id: &str) -> Result<Option<BranchRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT branch_id, name, engine, parent_snapshot, storage_ref, cow_method, is_protected, origin, created_at
                 FROM branches WHERE branch_id = ?1",
                params![branch_id],
                map_branch_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn list_branches(&self) -> Result<Vec<BranchRecord>, CoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT branch_id, name, engine, parent_snapshot, storage_ref, cow_method, is_protected, origin, created_at
                 FROM branches ORDER BY created_at ASC",
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        let rows = stmt
            .query_map([], map_branch_row)
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn delete_branch(&self, branch_id: &str) -> Result<(), CoreError> {
        self.conn
            .execute(
                "DELETE FROM branches WHERE branch_id = ?1",
                params![branch_id],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn insert_snapshot(&self, rec: &SnapshotRecord) -> Result<(), CoreError> {
        self.conn
            .execute(
                "INSERT INTO snapshots (
                    snapshot_id, label, kind, branch_id, engine, storage_ref,
                    git_commit_sha, migration_hash, summary_json, blake3_digest,
                    size_bytes, verified, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    rec.snapshot_id,
                    rec.label,
                    rec.kind,
                    rec.branch_id,
                    rec.engine,
                    rec.storage_ref,
                    rec.git_commit_sha,
                    rec.migration_hash,
                    rec.summary_json,
                    rec.blake3_digest,
                    rec.size_bytes as i64,
                    i32::from(rec.verified),
                    rec.created_at
                ],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn find_snapshot_by_id(
        &self,
        snapshot_id: &str,
    ) -> Result<Option<SnapshotRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots
                 WHERE snapshot_id = ?1
                 LIMIT 1",
                params![snapshot_id],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn find_snapshot_for_branch(
        &self,
        branch_id: &str,
        key: &str,
    ) -> Result<Option<SnapshotRecord>, CoreError> {
        if let Some((branch_name, label)) = key.split_once(':') {
            let Some(target_branch) = self.get_branch_by_name(branch_name)? else {
                return Ok(None);
            };
            return self.find_snapshot_label_in_branch(&target_branch.branch_id, label);
        }

        if let Some(by_id) = self.find_snapshot_by_id(key)? {
            return Ok(Some(by_id));
        }

        if let Some(in_branch) = self.find_snapshot_label_in_branch(branch_id, key)? {
            return Ok(Some(in_branch));
        }

        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots
                 WHERE label = ?1 AND kind = 'base'
                 ORDER BY created_at DESC LIMIT 1",
                params![key],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    fn find_snapshot_label_in_branch(
        &self,
        branch_id: &str,
        label: &str,
    ) -> Result<Option<SnapshotRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots
                 WHERE branch_id = ?1 AND label = ?2
                 ORDER BY created_at DESC LIMIT 1",
                params![branch_id, label],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn find_snapshot(&self, key: &str) -> Result<Option<SnapshotRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots
                 WHERE snapshot_id = ?1 OR (label = ?1 AND kind = 'base')
                 ORDER BY created_at DESC LIMIT 1",
                params![key],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn latest_base_snapshot(&self) -> Result<Option<SnapshotRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots WHERE kind = 'base' ORDER BY created_at DESC LIMIT 1",
                [],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn latest_snapshot_for_branch(
        &self,
        branch_id: &str,
    ) -> Result<Option<SnapshotRecord>, CoreError> {
        self.conn
            .query_row(
                "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                        git_commit_sha, migration_hash, summary_json, blake3_digest,
                        size_bytes, verified, created_at
                 FROM snapshots WHERE branch_id = ?1 ORDER BY created_at DESC LIMIT 1",
                params![branch_id],
                map_snapshot_row,
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn list_snapshots(
        &self,
        branch_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SnapshotRecord>, CoreError> {
        let mut results = Vec::new();
        if let Some(bid) = branch_id {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                            git_commit_sha, migration_hash, summary_json, blake3_digest,
                            size_bytes, verified, created_at
                     FROM snapshots
                     WHERE branch_id = ?1 OR kind = 'base'
                     ORDER BY created_at DESC LIMIT ?2",
                )
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
            let rows = stmt
                .query_map(params![bid, limit as i64], map_snapshot_row)
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
            for r in rows {
                results.push(r.map_err(|e| CoreError::Catalog(e.to_string()))?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT snapshot_id, label, kind, branch_id, engine, storage_ref,
                            git_commit_sha, migration_hash, summary_json, blake3_digest,
                            size_bytes, verified, created_at
                     FROM snapshots ORDER BY created_at DESC LIMIT ?1",
                )
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
            let rows = stmt
                .query_map(params![limit as i64], map_snapshot_row)
                .map_err(|e| CoreError::Catalog(e.to_string()))?;
            for r in rows {
                results.push(r.map_err(|e| CoreError::Catalog(e.to_string()))?);
            }
        }
        Ok(results)
    }

    pub fn delete_snapshot(&self, snapshot_id: &str) -> Result<(), CoreError> {
        self.conn
            .execute(
                "DELETE FROM snapshots WHERE snapshot_id = ?1",
                params![snapshot_id],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn begin_op(
        &self,
        op_id: &str,
        op_type: &str,
        target_id: &str,
        status: &str,
        recovery_ref: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "INSERT INTO op_journal (op_id, op_type, target_id, status, recovery_ref, error_message, started_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6)",
                params![op_id, op_type, target_id, status, recovery_ref, now],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn update_op_status(
        &self,
        op_id: &str,
        status: &str,
        recovery_ref: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "UPDATE op_journal
                 SET status = ?2,
                     recovery_ref = COALESCE(?3, recovery_ref),
                     error_message = COALESCE(?4, error_message),
                     updated_at = ?5
                 WHERE op_id = ?1",
                params![op_id, status, recovery_ref, error_message, now],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn incomplete_ops(&self) -> Result<Vec<OpJournalRecord>, CoreError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT op_id, op_type, target_id, status, recovery_ref, error_message, started_at, updated_at
                 FROM op_journal
                 WHERE status IN ('STARTED', 'PRESERVING', 'SWAPPING', 'VERIFYING')
                 ORDER BY started_at ASC",
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(OpJournalRecord {
                    op_id: row.get(0)?,
                    op_type: row.get(1)?,
                    target_id: row.get(2)?,
                    status: row.get(3)?,
                    recovery_ref: row.get(4)?,
                    error_message: row.get(5)?,
                    started_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        rows.collect::<Result<_, _>>()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn save_fs_capability(&self, cap: &FsCapability) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "INSERT INTO fs_capabilities (mount_point, supports_cow, clone_method, probed_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(mount_point) DO UPDATE SET
                   supports_cow = excluded.supports_cow,
                   clone_method = excluded.clone_method,
                   probed_at = excluded.probed_at",
                params![
                    cap.mount_point.to_string_lossy().as_ref(),
                    i32::from(cap.supports_cow),
                    cap.method.as_str(),
                    now
                ],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn get_fs_capability(&self, mount_point: &Path) -> Result<Option<FsCapability>, CoreError> {
        self.conn
            .query_row(
                "SELECT mount_point, supports_cow, clone_method FROM fs_capabilities WHERE mount_point = ?1",
                params![mount_point.to_string_lossy().as_ref()],
                |row| {
                    let mp: String = row.get(0)?;
                    let cow: i32 = row.get(1)?;
                    let method_str: String = row.get(2)?;
                    Ok(FsCapability {
                        mount_point: mp.into(),
                        supports_cow: cow != 0,
                        method: parse_clone_method(&method_str),
                    })
                },
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn save_schema_cache(
        &self,
        branch_id: &str,
        schema_blake3: &str,
        schema_ir_json: &str,
    ) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "INSERT INTO schema_cache (branch_id, schema_blake3, schema_ir_json, captured_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(branch_id) DO UPDATE SET
                   schema_blake3 = excluded.schema_blake3,
                   schema_ir_json = excluded.schema_ir_json,
                   captured_at = excluded.captured_at",
                params![branch_id, schema_blake3, schema_ir_json, now],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn get_schema_cache(&self, branch_id: &str) -> Result<Option<(String, String)>, CoreError> {
        self.conn
            .query_row(
                "SELECT schema_blake3, schema_ir_json FROM schema_cache WHERE branch_id = ?1",
                params![branch_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn save_snapshot_schema_cache(
        &self,
        snapshot_id: &str,
        schema_blake3: &str,
        schema_ir_json: &str,
    ) -> Result<(), CoreError> {
        let now = now_epoch_ms();
        self.conn
            .execute(
                "INSERT INTO snapshot_schema_cache (snapshot_id, schema_blake3, schema_ir_json, captured_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(snapshot_id) DO UPDATE SET
                   schema_blake3 = excluded.schema_blake3,
                   schema_ir_json = excluded.schema_ir_json,
                   captured_at = excluded.captured_at",
                params![snapshot_id, schema_blake3, schema_ir_json, now],
            )
            .map_err(|e| CoreError::Catalog(e.to_string()))?;
        Ok(())
    }

    pub fn get_snapshot_schema_cache(
        &self,
        snapshot_id: &str,
    ) -> Result<Option<(String, String)>, CoreError> {
        self.conn
            .query_row(
                "SELECT schema_blake3, schema_ir_json FROM snapshot_schema_cache WHERE snapshot_id = ?1",
                params![snapshot_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }

    pub fn vacuum(&self) -> Result<(), CoreError> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
            .map_err(|e| CoreError::Catalog(e.to_string()))
    }
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_clone_method(raw: &str) -> CloneMethod {
    match raw {
        "apfs_clonefile" => CloneMethod::ApfsClonefile,
        "linux_ficlone" => CloneMethod::LinuxFiclone,
        "refs_clone" => CloneMethod::WindowsRefsClone,
        _ => CloneMethod::FallbackCopy,
    }
}

fn map_branch_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BranchRecord> {
    Ok(BranchRecord {
        branch_id: row.get(0)?,
        name: row.get(1)?,
        engine: row.get(2)?,
        parent_snapshot: row.get(3)?,
        storage_ref: row.get(4)?,
        cow_method: row.get(5)?,
        is_protected: row.get::<_, i32>(6)? != 0,
        origin: row.get(7)?,
        created_at: row.get(8)?,
    })
}

fn map_snapshot_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    Ok(SnapshotRecord {
        snapshot_id: row.get(0)?,
        label: row.get(1)?,
        kind: row.get(2)?,
        branch_id: row.get(3)?,
        engine: row.get(4)?,
        storage_ref: row.get(5)?,
        git_commit_sha: row.get(6)?,
        migration_hash: row.get(7)?,
        summary_json: row.get(8)?,
        blake3_digest: row.get(9)?,
        size_bytes: row.get::<_, i64>(10)?.max(0) as u64,
        verified: row.get::<_, i32>(11)? != 0,
        created_at: row.get(12)?,
    })
}

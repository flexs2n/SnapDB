pub mod bundle;
pub mod policy;
pub mod scanner;

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use tempfile::tempdir;
use thiserror::Error;

pub use bundle::{BundleManifest, pack_snap_archive, unpack_and_verify_snap};
pub use policy::{AnonymizePolicy, ColumnRule, TablePolicy, load_policy};
pub use scanner::{PiiFinding, scan_sqlite_for_pii};

#[derive(Debug, Error)]
pub enum AnonymizeError {
    #[error(
        "export requires either '--policy <snapdb.anonymize.yaml>' or explicit '--no-anonymize'"
    )]
    PolicyRequired,
    #[error("invalid anonymization policy: {0}")]
    Policy(String),
    #[error("unredacted PII detected in {0} column(s); update policy or pass --allow-pii-warnings")]
    UnredactedPii(usize),
    #[error("checksum mismatch on .snap import (expected {expected}, got {actual})")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("archive error: {0}")]
    Archive(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReport {
    pub output_path: String,
    pub manifest: BundleManifest,
    pub pii_findings: Vec<PiiFinding>,
}

pub fn export_sqlite_bundle(
    source_db: &Path,
    out_path: &Path,
    policy_path: Option<&Path>,
    no_anonymize: bool,
    allow_pii_warnings: bool,
) -> Result<ExportReport, AnonymizeError> {
    if policy_path.is_none() && !no_anonymize {
        return Err(AnonymizeError::PolicyRequired);
    }

    let scratch = tempdir()?;
    let staged_db = scratch.path().join("staged.sqlite");
    copy_sqlite_online(source_db, &staged_db)?;

    let mut pii_findings = Vec::new();
    let anonymized = if let Some(path) = policy_path {
        let policy = load_policy(path)?;
        let conn =
            Connection::open(&staged_db).map_err(|e| AnonymizeError::Database(e.to_string()))?;
        apply_policy(&conn, &policy)?;
        pii_findings = scan_sqlite_for_pii(&conn)?;
        if !pii_findings.is_empty() && !allow_pii_warnings {
            return Err(AnonymizeError::UnredactedPii(pii_findings.len()));
        }
        conn.execute_batch("VACUUM;")
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        true
    } else {
        false
    };

    let digest = bundle::hash_file_blake3(&staged_db)?;
    let size_bytes = fs::metadata(&staged_db)?.len();
    let manifest = BundleManifest {
        schema_version: "1.0".to_string(),
        engine: "sqlite".to_string(),
        blake3_digest: digest,
        anonymized,
        size_bytes,
        created_at: now_epoch_ms(),
    };

    pack_snap_archive(&staged_db, &manifest, out_path)?;

    Ok(ExportReport {
        output_path: out_path.to_string_lossy().into_owned(),
        manifest,
        pii_findings,
    })
}

pub fn import_sqlite_bundle(
    in_path: &Path,
    dest_db_path: &Path,
) -> Result<BundleManifest, AnonymizeError> {
    unpack_and_verify_snap(in_path, dest_db_path)
}

fn copy_sqlite_online(src: &Path, dst: &Path) -> Result<(), AnonymizeError> {
    let src_conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let mut dst_conn =
        Connection::open(dst).map_err(|e| AnonymizeError::Database(e.to_string()))?;
    {
        let backup = Backup::new(&src_conn, &mut dst_conn)
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        backup
            .run_to_completion(100, Duration::from_millis(5), None)
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    }
    dst_conn
        .execute_batch("PRAGMA journal_mode = DELETE; PRAGMA wal_checkpoint(TRUNCATE);")
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    Ok(())
}

fn apply_policy(conn: &Connection, policy: &AnonymizePolicy) -> Result<(), AnonymizeError> {
    let salt = policy.salt.as_deref().unwrap_or("snapdb-default-salt");

    for (table, table_policy) in &policy.tables {
        if table_policy.drop {
            let sql = format!("DROP TABLE IF EXISTS {}", scanner::quote_ident(table));
            conn.execute_batch(&sql)
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
            continue;
        }

        for (col, rule) in &table_policy.columns {
            apply_column_rule(conn, table, col, *rule, salt)?;
        }
    }

    Ok(())
}

fn apply_column_rule(
    conn: &Connection,
    table: &str,
    column: &str,
    rule: ColumnRule,
    salt: &str,
) -> Result<(), AnonymizeError> {
    let q_table = scanner::quote_ident(table);
    let q_col = scanner::quote_ident(column);

    if matches!(rule, ColumnRule::Nullify) {
        let sql = format!("UPDATE {q_table} SET {q_col} = NULL");
        conn.execute(&sql, [])
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        return Ok(());
    }

    if matches!(rule, ColumnRule::Redact) {
        let sql = format!("UPDATE {q_table} SET {q_col} = '[REDACTED]' WHERE {q_col} IS NOT NULL");
        conn.execute(&sql, [])
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        return Ok(());
    }

    let select_sql = format!("SELECT rowid, CAST({q_col} AS TEXT) FROM {q_table}");
    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let rows: Vec<(i64, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    drop(stmt);

    let update_sql = format!("UPDATE {q_table} SET {q_col} = ?1 WHERE rowid = ?2");
    for (rowid, val) in rows {
        let Some(raw) = val else {
            continue;
        };
        let transformed = match rule {
            ColumnRule::HashBlake3Salted => hash_salted(salt, &raw),
            ColumnRule::FakerEmail => {
                let short = &hash_salted(salt, &raw)[..10];
                format!("user_{short}@example.invalid")
            }
            ColumnRule::Nullify | ColumnRule::Redact => unreachable!(),
        };
        conn.execute(&update_sql, params![transformed, rowid])
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    }

    Ok(())
}

fn hash_salted(salt: &str, value: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(salt.as_bytes());
    hasher.update(&[0u8]);
    hasher.update(value.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

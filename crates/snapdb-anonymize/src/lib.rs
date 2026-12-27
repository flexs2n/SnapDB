pub mod bundle;
pub mod crypto;
pub mod policy;
pub mod postgres;
pub mod scanner;

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, params, params_from_iter};
use serde::{Deserialize, Serialize};
use tempfile::tempdir;
use thiserror::Error;

pub use bundle::{
    BundleManifest, pack_snap_archive, pack_snap_archive_with_options, unpack_and_verify_snap,
    unpack_and_verify_snap_with_options,
};
pub use policy::{AnonymizePolicy, ColumnRule, TablePolicy, load_policy};
pub use postgres::{
    drop_temp_postgres_db, export_postgres_bundle, import_postgres_bundle,
    restore_postgres_bundle_to_temp_db,
};
pub use scanner::{PiiFinding, scan_sqlite_for_pii};

#[derive(Debug, Error)]
pub enum AnonymizeError {
    #[error(
        "export requires either '--policy <snapdb.anonymize.yaml>' or explicit '--no-anonymize'"
    )]
    PolicyRequired,
    #[error("invalid anonymization policy: {0}")]
    Policy(String),
    #[error(
        "unredacted PII detected in {count} column(s) [{details}]; update policy or pass --allow-pii-warnings"
    )]
    UnredactedPii { count: usize, details: String },
    #[error("checksum mismatch on .snap import (expected {expected}, got {actual})")]
    ChecksumMismatch { expected: String, actual: String },
    #[error(
        "bundle is encrypted; set passphrase environment variable (e.g. --passphrase-env SNAPDB_BUNDLE_PASSPHRASE)"
    )]
    PassphraseRequired,
    #[error("failed to decrypt .snap bundle (wrong passphrase or corrupted archive)")]
    DecryptionFailed,
    #[error("encryption error: {0}")]
    Crypto(String),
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
    export_sqlite_bundle_with_passphrase(
        source_db,
        out_path,
        policy_path,
        no_anonymize,
        allow_pii_warnings,
        None,
    )
}

pub fn export_sqlite_bundle_with_passphrase(
    source_db: &Path,
    out_path: &Path,
    policy_path: Option<&Path>,
    no_anonymize: bool,
    allow_pii_warnings: bool,
    passphrase: Option<&str>,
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
            let details = pii_findings
                .iter()
                .map(|f| format!("{}.{} ({}: {})", f.table, f.column, f.kind, f.match_count))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(AnonymizeError::UnredactedPii {
                count: pii_findings.len(),
                details,
            });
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
        encrypted: passphrase.is_some(),
        payload_file: Some("db.sqlite".to_string()),
        size_bytes,
        created_at: now_epoch_ms(),
    };

    pack_snap_archive_with_options(&staged_db, "db.sqlite", &manifest, out_path, passphrase)?;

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
    import_sqlite_bundle_with_passphrase(in_path, dest_db_path, None)
}

pub fn import_sqlite_bundle_with_passphrase(
    in_path: &Path,
    dest_db_path: &Path,
    passphrase: Option<&str>,
) -> Result<BundleManifest, AnonymizeError> {
    unpack_and_verify_snap_with_options(in_path, dest_db_path, Some("db.sqlite"), passphrase)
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
    let generated_salt = generate_random_salt();
    let salt = policy.salt.as_deref().unwrap_or(&generated_salt);

    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let result: Result<(), AnonymizeError> = (|| {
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
    })();

    match result {
        Ok(()) => {
            conn.execute_batch("COMMIT;")
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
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

    let has_rowid = conn
        .prepare(&format!("SELECT rowid FROM {q_table} LIMIT 0"))
        .is_ok();

    if has_rowid {
        apply_column_rule_by_rowid(conn, &q_table, &q_col, rule, salt)
    } else {
        apply_column_rule_by_pk(conn, table, &q_table, &q_col, rule, salt)
    }
}

fn apply_column_rule_by_rowid(
    conn: &Connection,
    q_table: &str,
    q_col: &str,
    rule: ColumnRule,
    salt: &str,
) -> Result<(), AnonymizeError> {
    let select_sql = format!("SELECT rowid, CAST({q_col} AS TEXT) FROM {q_table}");
    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let rows: Vec<(i64, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    drop(stmt);

    let update_sql = format!("UPDATE {q_table} SET {q_col} = ?1 WHERE rowid = ?2");
    for (rowid, val) in rows {
        let Some(raw) = val else {
            continue;
        };
        let transformed = transform_value(rule, salt, &raw);
        conn.execute(&update_sql, params![transformed, rowid])
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    }

    Ok(())
}

fn apply_column_rule_by_pk(
    conn: &Connection,
    table: &str,
    q_table: &str,
    q_col: &str,
    rule: ColumnRule,
    salt: &str,
) -> Result<(), AnonymizeError> {
    let pk_cols = list_primary_key_columns(conn, table)?;
    if pk_cols.is_empty() {
        return Err(AnonymizeError::Database(format!(
            "table '{table}' has neither rowid nor primary key"
        )));
    }

    let pk_select = pk_cols
        .iter()
        .map(|c| scanner::quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let select_sql = format!("SELECT {pk_select}, CAST({q_col} AS TEXT) FROM {q_table}");
    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let pk_len = pk_cols.len();
    let rows: Vec<(Vec<SqlValue>, Option<String>)> = stmt
        .query_map([], |r| {
            let mut pk_vals = Vec::with_capacity(pk_len);
            for i in 0..pk_len {
                pk_vals.push(r.get::<_, SqlValue>(i)?);
            }
            let raw: Option<String> = r.get(pk_len)?;
            Ok((pk_vals, raw))
        })
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    drop(stmt);

    let where_clause = pk_cols
        .iter()
        .enumerate()
        .map(|(idx, c)| format!("{} = ?{}", scanner::quote_ident(c), idx + 2))
        .collect::<Vec<_>>()
        .join(" AND ");
    let update_sql = format!("UPDATE {q_table} SET {q_col} = ?1 WHERE {where_clause}");

    for (pk_vals, val) in rows {
        let Some(raw) = val else {
            continue;
        };
        let transformed = transform_value(rule, salt, &raw);
        let mut bound = Vec::with_capacity(pk_len + 1);
        bound.push(SqlValue::Text(transformed));
        bound.extend(pk_vals);
        conn.execute(&update_sql, params_from_iter(bound))
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    }

    Ok(())
}

fn list_primary_key_columns(conn: &Connection, table: &str) -> Result<Vec<String>, AnonymizeError> {
    let sql = format!("PRAGMA table_info({})", scanner::quote_ident(table));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let mut pk_entries: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)))
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
        .into_iter()
        .filter(|(pk_pos, _)| *pk_pos > 0)
        .collect();
    pk_entries.sort_by_key(|(pk_pos, _)| *pk_pos);
    Ok(pk_entries.into_iter().map(|(_, name)| name).collect())
}

pub(crate) fn transform_value(rule: ColumnRule, salt: &str, raw: &str) -> String {
    match rule {
        ColumnRule::HashBlake3Salted => hash_salted(salt, raw),
        ColumnRule::FakerEmail => {
            let short = &hash_salted(salt, raw)[..10];
            format!("user_{short}@example.invalid")
        }
        ColumnRule::Nullify | ColumnRule::Redact => unreachable!(),
    }
}

pub(crate) fn generate_random_salt() -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&ulid::Ulid::new().to_bytes());
    hasher.update(&ulid::Ulid::new().to_bytes());
    hasher.finalize().to_hex().to_string()
}

fn hash_salted(salt: &str, value: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(salt.as_bytes());
    hasher.update(&[0u8]);
    hasher.update(value.as_bytes());
    hasher.finalize().to_hex().to_string()
}

pub(crate) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymizes_without_rowid_table_and_uses_random_salt() {
        let dir = tempdir().expect("tempdir");
        let db = dir.path().join("src.sqlite");
        {
            let conn = Connection::open(&db).expect("open");
            conn.execute_batch(
                "CREATE TABLE accounts (id TEXT PRIMARY KEY, email TEXT) WITHOUT ROWID;
                 INSERT INTO accounts VALUES ('acc_1', 'alice@real.example');",
            )
            .expect("seed");
        }
        let policy = dir.path().join("policy.yaml");
        fs::write(
            &policy,
            "tables:\n  accounts:\n    columns:\n      email: faker_email\n",
        )
        .expect("policy");

        let out1 = dir.path().join("b1.snap");
        let out2 = dir.path().join("b2.snap");
        let r1 = export_sqlite_bundle(&db, &out1, Some(&policy), false, false).expect("export 1");
        let r2 = export_sqlite_bundle(&db, &out2, Some(&policy), false, false).expect("export 2");
        assert!(r1.manifest.anonymized);
        assert!(r2.manifest.anonymized);

        let imp1 = dir.path().join("imp1.sqlite");
        let imp2 = dir.path().join("imp2.sqlite");
        import_sqlite_bundle(&out1, &imp1).expect("import 1");
        import_sqlite_bundle(&out2, &imp2).expect("import 2");

        let e1: String = Connection::open(&imp1)
            .expect("open 1")
            .query_row("SELECT email FROM accounts WHERE id = 'acc_1'", [], |r| {
                r.get(0)
            })
            .expect("email 1");
        let e2: String = Connection::open(&imp2)
            .expect("open 2")
            .query_row("SELECT email FROM accounts WHERE id = 'acc_1'", [], |r| {
                r.get(0)
            })
            .expect("email 2");
        assert!(e1.ends_with("@example.invalid"));
        assert!(e2.ends_with("@example.invalid"));
        assert_ne!(e1, e2);
    }

    #[test]
    fn detects_ssn_even_when_cell_ends_with_example_invalid() {
        let dir = tempdir().expect("tempdir");
        let db = dir.path().join("src.sqlite");
        {
            let conn = Connection::open(&db).expect("open");
            conn.execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO notes VALUES (1, 'SSN 123-45-6789 user@example.invalid');",
            )
            .expect("seed");
        }
        let policy = dir.path().join("policy.yaml");
        fs::write(&policy, "tables: {}\n").expect("policy");

        let out = dir.path().join("leak.snap");
        let err = export_sqlite_bundle(&db, &out, Some(&policy), false, false)
            .expect_err("must detect SSN and non-synthetic email");
        let msg = err.to_string();
        assert!(msg.contains("notes.body"), "missing column detail: {msg}");
        assert!(msg.contains("ssn"), "missing ssn detail: {msg}");
    }

    #[test]
    fn encrypts_and_decrypts_snap_bundle_and_rejects_wrong_passphrase() {
        let dir = tempdir().expect("tempdir");
        let db = dir.path().join("src.sqlite");
        {
            let conn = Connection::open(&db).expect("open");
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT);
                 INSERT INTO items VALUES (1, 'hello');",
            )
            .expect("seed");
        }

        let out = dir.path().join("enc.snap");
        let report = export_sqlite_bundle_with_passphrase(
            &db,
            &out,
            None,
            true,
            false,
            Some("correct-horse-battery-staple"),
        )
        .expect("encrypted export");
        assert!(report.manifest.encrypted);

        let raw = fs::read(&out).expect("read");
        assert!(crypto::is_encrypted(&raw));

        let imp_missing = dir.path().join("missing.sqlite");
        let err = import_sqlite_bundle_with_passphrase(&out, &imp_missing, None)
            .expect_err("must require passphrase");
        assert!(matches!(err, AnonymizeError::PassphraseRequired));

        let imp_wrong = dir.path().join("wrong.sqlite");
        let err = import_sqlite_bundle_with_passphrase(&out, &imp_wrong, Some("wrong-pass"))
            .expect_err("must reject wrong passphrase");
        assert!(matches!(err, AnonymizeError::DecryptionFailed));

        let imp_ok = dir.path().join("ok.sqlite");
        let manifest = import_sqlite_bundle_with_passphrase(
            &out,
            &imp_ok,
            Some("correct-horse-battery-staple"),
        )
        .expect("decrypt and import");
        assert!(manifest.encrypted);
        let label: String = Connection::open(&imp_ok)
            .expect("open imp")
            .query_row("SELECT label FROM items WHERE id = 1", [], |r| r.get(0))
            .expect("row");
        assert_eq!(label, "hello");

        let mut tampered = raw;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        let bad_file = dir.path().join("tampered.snap");
        fs::write(&bad_file, tampered).expect("write tampered");
        let imp_tampered = dir.path().join("tampered.sqlite");
        let err = import_sqlite_bundle_with_passphrase(
            &bad_file,
            &imp_tampered,
            Some("correct-horse-battery-staple"),
        )
        .expect_err("must reject tampered ciphertext");
        assert!(matches!(err, AnonymizeError::DecryptionFailed));
    }
}

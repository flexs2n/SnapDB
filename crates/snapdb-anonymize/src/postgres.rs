use std::fs;
use std::path::Path;
use std::process::Stdio;

use snapdb_engine_postgres::tools::build_pg_command;
use snapdb_engine_postgres::{connect_dsn, rewrite_dsn_database};
use tempfile::tempdir;
use tokio::io::AsyncWriteExt;
use tokio_postgres::Client;
use ulid::Ulid;

use crate::bundle::{
    BundleManifest, hash_file_blake3, pack_snap_archive_with_options,
    unpack_and_verify_snap_with_options,
};
use crate::policy::{AnonymizePolicy, ColumnRule, load_policy};
use crate::scanner::{PiiFinding, compile_patterns, compile_synthetic_email, quote_ident};
use crate::{AnonymizeError, ExportReport, generate_random_salt, now_epoch_ms, transform_value};

const PG_PAYLOAD_ENTRY: &str = "db.pgdump";

pub async fn export_postgres_bundle(
    base_dsn: &str,
    source_db: &str,
    out_path: &Path,
    policy_path: Option<&Path>,
    no_anonymize: bool,
    allow_pii_warnings: bool,
    passphrase: Option<&str>,
) -> Result<ExportReport, AnonymizeError> {
    if policy_path.is_none() && !no_anonymize {
        return Err(AnonymizeError::PolicyRequired);
    }

    let admin_dsn = resolve_admin_dsn(base_dsn).await?;
    let admin = connect_dsn(&admin_dsn)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let staging_db = format!("snapdb_exp_{}", Ulid::new().to_string().to_lowercase());
    let create_sql = format!("CREATE DATABASE {}", quote_ident(&staging_db));
    admin
        .batch_execute(&create_sql)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let result = export_postgres_inner(
        base_dsn,
        source_db,
        &staging_db,
        out_path,
        policy_path,
        allow_pii_warnings,
        passphrase,
    )
    .await;

    let _ = terminate_and_drop_db(&admin, &staging_db).await;
    result
}

pub async fn import_postgres_bundle(
    in_path: &Path,
    target_dsn: &str,
    passphrase: Option<&str>,
) -> Result<BundleManifest, AnonymizeError> {
    let scratch = tempdir()?;
    let staged_dump = scratch.path().join(PG_PAYLOAD_ENTRY);
    let manifest = unpack_and_verify_snap_with_options(
        in_path,
        &staged_dump,
        Some(PG_PAYLOAD_ENTRY),
        passphrase,
    )?;
    if manifest.engine != "postgres" {
        return Err(AnonymizeError::Archive(format!(
            "expected postgres bundle, found engine '{}'",
            manifest.engine
        )));
    }

    let dump_bytes = fs::read(&staged_dump)?;
    let mut restore_child = build_pg_command(
        "pg_restore",
        target_dsn,
        &["--no-owner", "--no-privileges", "--exit-on-error"],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|e| AnonymizeError::Database(format!("failed to invoke pg_restore: {e}")))?;

    if let Some(mut stdin) = restore_child.stdin.take() {
        stdin
            .write_all(&dump_bytes)
            .await
            .map_err(|e| AnonymizeError::Database(format!("pg_restore stdin error: {e}")))?;
    }
    let out = restore_child
        .wait_with_output()
        .await
        .map_err(|e| AnonymizeError::Database(format!("pg_restore wait failed: {e}")))?;
    if !out.status.success() {
        return Err(AnonymizeError::Database(format!(
            "pg_restore failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }

    Ok(manifest)
}

pub async fn restore_postgres_bundle_to_temp_db(
    in_path: &Path,
    base_dsn: &str,
    passphrase: Option<&str>,
) -> Result<(BundleManifest, String), AnonymizeError> {
    let admin_dsn = resolve_admin_dsn(base_dsn).await?;
    let admin = connect_dsn(&admin_dsn)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let staging_db = format!("snapdb_imp_{}", Ulid::new().to_string().to_lowercase());
    let create_sql = format!("CREATE DATABASE {}", quote_ident(&staging_db));
    admin
        .batch_execute(&create_sql)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let target_dsn = rewrite_dsn_database(base_dsn, &staging_db)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    match import_postgres_bundle(in_path, &target_dsn, passphrase).await {
        Ok(manifest) => Ok((manifest, staging_db)),
        Err(err) => {
            let _ = terminate_and_drop_db(&admin, &staging_db).await;
            Err(err)
        }
    }
}

pub async fn drop_temp_postgres_db(base_dsn: &str, db_name: &str) -> Result<(), AnonymizeError> {
    let admin_dsn = resolve_admin_dsn(base_dsn).await?;
    let admin = connect_dsn(&admin_dsn)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    terminate_and_drop_db(&admin, db_name).await
}

async fn export_postgres_inner(
    base_dsn: &str,
    source_db: &str,
    staging_db: &str,
    out_path: &Path,
    policy_path: Option<&Path>,
    allow_pii_warnings: bool,
    passphrase: Option<&str>,
) -> Result<ExportReport, AnonymizeError> {
    let src_dsn = rewrite_dsn_database(base_dsn, source_db)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let staging_dsn = rewrite_dsn_database(base_dsn, staging_db)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    stream_pg_clone(&src_dsn, &staging_dsn).await?;

    let mut pii_findings = Vec::new();
    let anonymized = if let Some(path) = policy_path {
        let policy = load_policy(path)?;
        let client = connect_dsn(&staging_dsn)
            .await
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        apply_postgres_policy(&client, &policy).await?;
        pii_findings = scan_postgres_for_pii(&client).await?;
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
        true
    } else {
        false
    };

    let scratch = tempdir()?;
    let dump_path = scratch.path().join(PG_PAYLOAD_ENTRY);
    let dump_out = build_pg_command(
        "pg_dump",
        &staging_dsn,
        &["--format=custom", "--no-owner", "--no-privileges"],
    )
    .output()
    .await
    .map_err(|e| AnonymizeError::Database(format!("failed to invoke pg_dump: {e}")))?;
    if !dump_out.status.success() {
        return Err(AnonymizeError::Database(format!(
            "pg_dump failed: {}",
            String::from_utf8_lossy(&dump_out.stderr).trim()
        )));
    }
    fs::write(&dump_path, &dump_out.stdout)?;

    let digest = hash_file_blake3(&dump_path)?;
    let size_bytes = fs::metadata(&dump_path)?.len();
    let manifest = BundleManifest {
        schema_version: "1.0".to_string(),
        engine: "postgres".to_string(),
        blake3_digest: digest,
        anonymized,
        encrypted: passphrase.is_some(),
        payload_file: Some(PG_PAYLOAD_ENTRY.to_string()),
        size_bytes,
        created_at: now_epoch_ms(),
    };

    pack_snap_archive_with_options(
        &dump_path,
        PG_PAYLOAD_ENTRY,
        &manifest,
        out_path,
        passphrase,
    )?;

    Ok(ExportReport {
        output_path: out_path.to_string_lossy().into_owned(),
        manifest,
        pii_findings,
    })
}

async fn apply_postgres_policy(
    client: &Client,
    policy: &AnonymizePolicy,
) -> Result<(), AnonymizeError> {
    let generated_salt = generate_random_salt();
    let salt = policy.salt.as_deref().unwrap_or(&generated_salt);

    client
        .batch_execute("BEGIN")
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let outcome: Result<(), AnonymizeError> = async {
        for (table, table_policy) in &policy.tables {
            let q_table = quote_qualified(table);
            if table_policy.drop {
                let sql = format!("DROP TABLE IF EXISTS {q_table} CASCADE");
                client
                    .batch_execute(&sql)
                    .await
                    .map_err(|e| AnonymizeError::Database(e.to_string()))?;
                continue;
            }
            for (col, rule) in &table_policy.columns {
                apply_pg_column_rule(client, &q_table, col, *rule, salt).await?;
            }
        }
        Ok(())
    }
    .await;

    match outcome {
        Ok(()) => {
            client
                .batch_execute("COMMIT")
                .await
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
            Ok(())
        }
        Err(err) => {
            let _ = client.batch_execute("ROLLBACK").await;
            Err(err)
        }
    }
}

async fn apply_pg_column_rule(
    client: &Client,
    q_table: &str,
    column: &str,
    rule: ColumnRule,
    salt: &str,
) -> Result<(), AnonymizeError> {
    let q_col = quote_ident(column);
    match rule {
        ColumnRule::Nullify => {
            let sql = format!("UPDATE {q_table} SET {q_col} = NULL");
            client
                .execute(&sql, &[])
                .await
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        }
        ColumnRule::Redact => {
            let sql =
                format!("UPDATE {q_table} SET {q_col} = '[REDACTED]' WHERE {q_col} IS NOT NULL");
            client
                .execute(&sql, &[])
                .await
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        }
        ColumnRule::HashBlake3Salted | ColumnRule::FakerEmail => {
            let select_sql = format!(
                "SELECT ctid::text, {q_col}::text FROM {q_table} WHERE {q_col} IS NOT NULL"
            );
            let rows = client
                .query(&select_sql, &[])
                .await
                .map_err(|e| AnonymizeError::Database(e.to_string()))?;
            let update_sql = format!("UPDATE {q_table} SET {q_col} = $1 WHERE ctid = $2::tid");
            for row in rows {
                let ctid: String = row.get(0);
                let raw: String = row.get(1);
                let transformed = transform_value(rule, salt, &raw);
                client
                    .execute(&update_sql, &[&transformed, &ctid])
                    .await
                    .map_err(|e| AnonymizeError::Database(e.to_string()))?;
            }
        }
    }
    Ok(())
}

async fn scan_postgres_for_pii(client: &Client) -> Result<Vec<PiiFinding>, AnonymizeError> {
    let patterns = compile_patterns();
    let synthetic_email = compile_synthetic_email();
    let table_rows = client
        .query(
            "SELECT table_schema, table_name, column_name
             FROM information_schema.columns
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema')
             ORDER BY table_schema, table_name, ordinal_position",
            &[],
        )
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let mut findings = Vec::new();
    for row in table_rows {
        let schema: String = row.get(0);
        let table: String = row.get(1);
        let col: String = row.get(2);
        let display_table = if schema == "public" {
            table.clone()
        } else {
            format!("{schema}.{table}")
        };
        let q_table = format!("{}.{}", quote_ident(&schema), quote_ident(&table));
        let q_col = quote_ident(&col);
        let sql = format!("SELECT {q_col}::text FROM {q_table} WHERE {q_col} IS NOT NULL");
        let cell_rows = client
            .query(&sql, &[])
            .await
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;

        let mut counts = vec![0usize; patterns.len()];
        for cell in cell_rows {
            let text: String = cell.get(0);
            for (idx, (kind, regex)) in patterns.iter().enumerate() {
                if *kind == "email" {
                    if regex
                        .find_iter(&text)
                        .any(|m| !synthetic_email.is_match(m.as_str()))
                    {
                        counts[idx] += 1;
                    }
                } else if regex.is_match(&text) {
                    counts[idx] += 1;
                }
            }
        }

        for (idx, (kind, _)) in patterns.iter().enumerate() {
            if counts[idx] > 0 {
                findings.push(PiiFinding {
                    table: display_table.clone(),
                    column: col.clone(),
                    kind: (*kind).to_string(),
                    match_count: counts[idx],
                });
            }
        }
    }

    Ok(findings)
}

async fn stream_pg_clone(src_dsn: &str, dst_dsn: &str) -> Result<(), AnonymizeError> {
    let mut dump_child = build_pg_command("pg_dump", src_dsn, &["--no-owner", "--no-privileges"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AnonymizeError::Database(format!("failed to invoke pg_dump: {e}")))?;

    let dump_stdout = dump_child
        .stdout
        .take()
        .ok_or_else(|| AnonymizeError::Database("pg_dump stdout unavailable".to_string()))?;
    let dump_stderr_pipe = dump_child.stderr.take();

    let mut psql_child = build_pg_command("psql", dst_dsn, &["-v", "ON_ERROR_STOP=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AnonymizeError::Database(format!("failed to invoke psql: {e}")))?;

    let mut psql_stdin = psql_child
        .stdin
        .take()
        .ok_or_else(|| AnonymizeError::Database("psql stdin unavailable".to_string()))?;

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
        .map_err(|e| AnonymizeError::Database(format!("psql wait failed: {e}")))?;
    let dump_status = dump_child
        .wait()
        .await
        .map_err(|e| AnonymizeError::Database(format!("pg_dump wait failed: {e}")))?;
    let dump_stderr = stderr_task.await.unwrap_or_default();

    if let Err(e) = copy_res {
        return Err(AnonymizeError::Database(format!("pg_dump pipe error: {e}")));
    }
    if !dump_status.success() {
        return Err(AnonymizeError::Database(format!(
            "pg_dump failed: {}",
            String::from_utf8_lossy(&dump_stderr).trim()
        )));
    }
    if !psql_out.status.success() {
        return Err(AnonymizeError::Database(format!(
            "psql restore failed: {}",
            String::from_utf8_lossy(&psql_out.stderr).trim()
        )));
    }
    Ok(())
}

async fn resolve_admin_dsn(base_dsn: &str) -> Result<String, AnonymizeError> {
    let pg_dsn = rewrite_dsn_database(base_dsn, "postgres")
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    if connect_dsn(&pg_dsn).await.is_ok() {
        return Ok(pg_dsn);
    }
    rewrite_dsn_database(base_dsn, "template1").map_err(|e| AnonymizeError::Database(e.to_string()))
}

async fn terminate_and_drop_db(admin: &Client, db_name: &str) -> Result<(), AnonymizeError> {
    let _ = admin
        .execute(
            "SELECT pg_terminate_backend(pid)
             FROM pg_stat_activity
             WHERE datname = $1 AND pid <> pg_backend_pid()",
            &[&db_name],
        )
        .await;
    let sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(db_name));
    admin
        .batch_execute(&sql)
        .await
        .map_err(|e| AnonymizeError::Database(e.to_string()))
}

fn quote_qualified(name: &str) -> String {
    name.split('.')
        .map(quote_ident)
        .collect::<Vec<_>>()
        .join(".")
}

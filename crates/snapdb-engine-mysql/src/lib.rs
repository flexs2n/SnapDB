use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use async_trait::async_trait;
use snapdb_cow::FsCapability;
use snapdb_engine::{
    BranchReceipt, CanonicalRow, CanonicalValue, ColumnIr, ConnectionBlocker, DatabaseEngine,
    EngineError, SchemaIr, SnapshotReceipt, TableIr, validate_local_dsn,
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct MysqlEngine {
    base_dsn: Zeroizing<String>,
    host: String,
    port: u16,
    user: Option<String>,
    password: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for MysqlEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MysqlEngine")
            .field("base_dsn", &"<redacted>")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl MysqlEngine {
    pub fn new(base_dsn: Zeroizing<String>) -> Result<Self, EngineError> {
        validate_local_dsn(&base_dsn)?;
        let parsed = Url::parse(&base_dsn)
            .map_err(|e| EngineError::InvalidConfig(format!("invalid mysql url: {e}")))?;
        let host = parsed.host_str().unwrap_or("127.0.0.1").to_string();
        let port = parsed.port().unwrap_or(3306);
        let user = if parsed.username().is_empty() {
            None
        } else {
            Some(parsed.username().to_string())
        };
        let password = parsed.password().map(|p| Zeroizing::new(p.to_string()));

        Ok(Self {
            base_dsn,
            host,
            port,
            user,
            password,
        })
    }

    fn mysql_cmd(&self, db: Option<&str>) -> Command {
        let mut cmd = Command::new("mysql");
        cmd.args([
            "-h",
            &self.host,
            "-P",
            &self.port.to_string(),
            "--batch",
            "--raw",
            "--skip-column-names",
        ]);
        if let Some(u) = &self.user {
            cmd.args(["-u", u]);
        }
        if let Some(p) = &self.password {
            cmd.env("MYSQL_PWD", p.as_str());
        }
        if let Some(database) = db {
            cmd.arg(database);
        }
        cmd
    }

    fn run_sql(&self, db: Option<&str>, sql: &str) -> Result<String, EngineError> {
        let output = self
            .mysql_cmd(db)
            .args(["-e", sql])
            .output()
            .map_err(|e| EngineError::Backend(format!("failed to invoke mysql CLI: {e}")))?;
        if !output.status.success() {
            return Err(EngineError::Backend(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn clone_logical(&self, source_db: &str, target_db: &str) -> Result<(), EngineError> {
        let create_sql = format!("CREATE DATABASE IF NOT EXISTS {}", quote_ident(target_db));
        self.run_sql(None, &create_sql)?;

        let mut dump = Command::new("mysqldump");
        dump.args([
            "-h",
            &self.host,
            "-P",
            &self.port.to_string(),
            "--single-transaction",
            "--routines",
            "--triggers",
            source_db,
        ]);
        if let Some(u) = &self.user {
            dump.args(["-u", u]);
        }
        if let Some(p) = &self.password {
            dump.env("MYSQL_PWD", p.as_str());
        }
        dump.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut dump_child = dump
            .spawn()
            .map_err(|e| EngineError::Backend(format!("failed to invoke mysqldump: {e}")))?;
        let dump_stdout = dump_child.stdout.take().ok_or_else(|| {
            EngineError::Backend("failed to capture mysqldump stdout".to_string())
        })?;
        let dump_stderr = dump_child.stderr.take();
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = dump_stderr {
                let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            }
            buf
        });

        let mut restore = self.mysql_cmd(Some(target_db));
        restore
            .stdin(Stdio::from(dump_stdout))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let restore_child = restore
            .spawn()
            .map_err(|e| EngineError::Backend(format!("failed to spawn mysql restore: {e}")))?;

        let restore_out = restore_child.wait_with_output()?;
        let dump_status = dump_child.wait()?;
        let dump_stderr_bytes = stderr_thread.join().unwrap_or_default();
        if !dump_status.success() {
            return Err(EngineError::Backend(
                String::from_utf8_lossy(&dump_stderr_bytes)
                    .trim()
                    .to_string(),
            ));
        }
        if !restore_out.status.success() {
            return Err(EngineError::Backend(
                String::from_utf8_lossy(&restore_out.stderr)
                    .trim()
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn kill_connections_blocking(&self, db: &str) -> Result<(), EngineError> {
        let escaped = db.replace('\'', "''");
        let sql = format!(
            "SELECT ID FROM information_schema.processlist WHERE DB = '{escaped}' AND ID <> CONNECTION_ID()"
        );
        let out = self.run_sql(None, &sql)?;
        for line in out.lines() {
            if let Ok(pid) = line.trim().parse::<u64>() {
                let _ = self.run_sql(None, &format!("KILL {pid}"));
            }
        }
        Ok(())
    }

    fn database_size_blocking(&self, db: &str) -> u64 {
        let escaped = db.replace('\'', "''");
        let sql = format!(
            "SELECT COALESCE(SUM(DATA_LENGTH + INDEX_LENGTH), 0) FROM information_schema.TABLES WHERE TABLE_SCHEMA = '{escaped}'"
        );
        self.run_sql(None, &sql)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    }
}

#[async_trait]
impl DatabaseEngine for MysqlEngine {
    fn engine_name(&self) -> &'static str {
        "mysql"
    }

    fn validate_local_only(&self) -> Result<(), EngineError> {
        validate_local_dsn(&self.base_dsn)
    }

    async fn create_snapshot(
        &self,
        source_ref: &str,
        dest_ref: &str,
    ) -> Result<SnapshotReceipt, EngineError> {
        let this = self.clone();
        let src = source_ref.to_string();
        let dst = dest_ref.to_string();
        tokio::task::spawn_blocking(move || {
            this.clone_logical(&src, &dst)?;
            this.run_sql(Some(&dst), "SELECT 1")?;
            let size_bytes = this.database_size_blocking(&dst);
            Ok(SnapshotReceipt {
                storage_ref: dst,
                blake3_digest: None,
                size_bytes,
                verified: true,
            })
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn create_branch(
        &self,
        from_ref: &str,
        branch_ref: &str,
        _fs_cap: &FsCapability,
    ) -> Result<BranchReceipt, EngineError> {
        let this = self.clone();
        let src = from_ref.to_string();
        let dst = branch_ref.to_string();
        tokio::task::spawn_blocking(move || {
            this.clone_logical(&src, &dst)?;
            Ok(BranchReceipt {
                storage_ref: dst,
                cow_method: "mysql_logical_clone".to_string(),
            })
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn active_connections(
        &self,
        target_ref: &str,
    ) -> Result<Vec<ConnectionBlocker>, EngineError> {
        let this = self.clone();
        let db = target_ref.to_string();
        tokio::task::spawn_blocking(move || {
            let escaped = db.replace('\'', "''");
            let sql = format!(
                "SELECT ID, USER, COMMAND FROM information_schema.processlist WHERE DB = '{escaped}' AND ID <> CONNECTION_ID()"
            );
            let out = this.run_sql(None, &sql)?;
            let blockers = out
                .lines()
                .filter_map(|line| {
                    let parts: Vec<&str> = line.split('\t').collect();
                    let pid = parts.first()?.parse::<u64>().ok()?;
                    Some(ConnectionBlocker {
                        pid,
                        application_name: parts.get(1).map(|s| (*s).to_string()),
                        state: parts.get(2).map(|s| (*s).to_string()),
                    })
                })
                .collect();
            Ok(blockers)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn preserve_target(
        &self,
        target_ref: &str,
        recovery_ref: &str,
        force: bool,
    ) -> Result<(), EngineError> {
        let this = self.clone();
        let target = target_ref.to_string();
        let recovery = recovery_ref.to_string();
        tokio::task::spawn_blocking(move || {
            if force {
                this.kill_connections_blocking(&target)?;
            }
            this.clone_logical(&target, &recovery)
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
        let blockers = self.active_connections(target_ref).await?;
        if !blockers.is_empty() && !force {
            return Err(EngineError::ActiveConnections(blockers));
        }
        let this = self.clone();
        let target = target_ref.to_string();
        let snap = snapshot_ref.to_string();
        tokio::task::spawn_blocking(move || {
            if force {
                this.kill_connections_blocking(&target)?;
            }
            this.run_sql(
                None,
                &format!("DROP DATABASE IF EXISTS {}", quote_ident(&target)),
            )?;
            this.clone_logical(&snap, &target)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn restore_recovery(
        &self,
        target_ref: &str,
        recovery_ref: &str,
    ) -> Result<(), EngineError> {
        let this = self.clone();
        let target = target_ref.to_string();
        let recovery = recovery_ref.to_string();
        tokio::task::spawn_blocking(move || {
            this.run_sql(
                None,
                &format!("DROP DATABASE IF EXISTS {}", quote_ident(&target)),
            )?;
            this.clone_logical(&recovery, &target)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn health_check(&self, target_ref: &str) -> Result<(), EngineError> {
        let this = self.clone();
        let target = target_ref.to_string();
        tokio::task::spawn_blocking(move || {
            this.run_sql(Some(&target), "SELECT 1")?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn drop_storage(&self, storage_ref: &str) -> Result<(), EngineError> {
        let this = self.clone();
        let target = storage_ref.to_string();
        tokio::task::spawn_blocking(move || {
            this.run_sql(
                None,
                &format!("DROP DATABASE IF EXISTS {}", quote_ident(&target)),
            )?;
            Ok(())
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn storage_size_bytes(&self, target_ref: &str) -> u64 {
        let this = self.clone();
        let target = target_ref.to_string();
        tokio::task::spawn_blocking(move || this.database_size_blocking(&target))
            .await
            .unwrap_or(0)
    }

    async fn sweep_orphaned_ephemeral(&self, repo_prefix: &str) -> Result<usize, EngineError> {
        let this = self.clone();
        let prefix = repo_prefix.replace('\'', "''");
        tokio::task::spawn_blocking(move || {
            let sql = format!(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA
                 WHERE SCHEMA_NAME LIKE '{prefix}_eph_%'
                    OR SCHEMA_NAME LIKE '{prefix}_ci_w%'
                    OR SCHEMA_NAME LIKE '{prefix}_guard_%'"
            );
            let out = this.run_sql(None, &sql)?;
            let mut dropped = 0usize;
            for line in out.lines() {
                let db_name = line.trim();
                if db_name.is_empty() {
                    continue;
                }
                let drop_sql = format!("DROP DATABASE IF EXISTS {}", quote_ident(db_name));
                if this.run_sql(None, &drop_sql).is_ok() {
                    dropped += 1;
                }
            }
            Ok(dropped)
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn introspect_schema(&self, target_ref: &str) -> Result<SchemaIr, EngineError> {
        let this = self.clone();
        let db = target_ref.to_string();
        tokio::task::spawn_blocking(move || introspect_mysql(&this, &db))
            .await
            .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn estimate_row_count(
        &self,
        target_ref: &str,
        table: &str,
    ) -> Result<usize, EngineError> {
        let this = self.clone();
        let db = target_ref.to_string();
        let tbl = table.to_string();
        tokio::task::spawn_blocking(move || {
            let out = this.run_sql(
                Some(&db),
                &format!("SELECT COUNT(*) FROM {}", quote_ident(&tbl)),
            )?;
            Ok(out.trim().parse::<usize>().unwrap_or(0))
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }

    async fn fetch_pk_chunk(
        &self,
        target_ref: &str,
        table: &TableIr,
        after_pk: Option<&[CanonicalValue]>,
        limit: usize,
    ) -> Result<Vec<CanonicalRow>, EngineError> {
        let this = self.clone();
        let db = target_ref.to_string();
        let tbl = table.clone();
        let after_owned = after_pk.map(|s| s.to_vec());
        tokio::task::spawn_blocking(move || {
            if tbl.primary_key.is_empty() {
                return Ok(Vec::new());
            }
            let cols = tbl
                .columns
                .iter()
                .map(|c| quote_ident(&c.name))
                .collect::<Vec<_>>()
                .join(", ");
            let pk_exprs: Vec<String> = tbl
                .primary_key
                .iter()
                .map(|pk| mysql_pk_order_expr(&tbl, pk))
                .collect();
            let order = pk_exprs
                .iter()
                .map(|expr| format!("{expr} ASC"))
                .collect::<Vec<_>>()
                .join(", ");
            let where_clause = if let Some(cursor) = after_owned.as_deref()
                && cursor.len() == tbl.primary_key.len()
            {
                let mut disjuncts = Vec::with_capacity(cursor.len());
                for i in 0..cursor.len() {
                    let mut conjuncts = Vec::with_capacity(i + 1);
                    for j in 0..i {
                        conjuncts.push(format!("{} = {}", pk_exprs[j], mysql_literal(&cursor[j])));
                    }
                    conjuncts.push(format!("{} > {}", pk_exprs[i], mysql_literal(&cursor[i])));
                    disjuncts.push(format!("({})", conjuncts.join(" AND ")));
                }
                format!(" WHERE {}", disjuncts.join(" OR "))
            } else {
                String::new()
            };
            let sql = format!(
                "SELECT JSON_ARRAY({cols}) FROM {}{where_clause} ORDER BY {order} LIMIT {limit}",
                quote_ident(&tbl.name)
            );
            let out = this.run_sql(Some(&db), &sql)?;
            Ok(parse_json_rows(&out, &tbl))
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }
}

fn introspect_mysql(engine: &MysqlEngine, db: &str) -> Result<SchemaIr, EngineError> {
    let escaped = db.replace('\'', "''");
    let sql = format!(
        "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT
         FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = '{escaped}'
         ORDER BY TABLE_NAME, ORDINAL_POSITION"
    );
    let out = engine.run_sql(None, &sql)?;
    let mut tables: BTreeMap<String, TableIr> = BTreeMap::new();

    for line in out.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 4 {
            continue;
        }
        let table_name = parts[0].to_string();
        let col_name = parts[1].to_string();
        let data_type = parts[2].to_ascii_uppercase();
        let nullable = parts[3].eq_ignore_ascii_case("YES");
        let default_expr = parts
            .get(4)
            .copied()
            .filter(|v| !v.is_empty() && *v != "NULL")
            .map(ToString::to_string);

        let entry = tables.entry(table_name.clone()).or_insert_with(|| TableIr {
            name: table_name,
            columns: Vec::new(),
            primary_key: Vec::new(),
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        });
        entry.columns.push(ColumnIr {
            name: col_name,
            sql_type: data_type,
            nullable,
            default_expr,
        });
    }

    let pk_sql = format!(
        "SELECT TABLE_NAME, COLUMN_NAME
         FROM information_schema.STATISTICS
         WHERE TABLE_SCHEMA = '{escaped}' AND INDEX_NAME = 'PRIMARY'
         ORDER BY TABLE_NAME, SEQ_IN_INDEX"
    );
    if let Ok(pk_out) = engine.run_sql(None, &pk_sql) {
        for line in pk_out.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 2
                && let Some(tbl) = tables.get_mut(parts[0])
            {
                tbl.primary_key.push(parts[1].to_string());
            }
        }
    }

    Ok(SchemaIr {
        tables,
        views: BTreeMap::new(),
        triggers: BTreeMap::new(),
        enums: BTreeMap::new(),
    })
}

fn mysql_pk_order_expr(table: &TableIr, pk_col: &str) -> String {
    let is_text = table
        .columns
        .iter()
        .find(|c| c.name == pk_col)
        .is_some_and(|c| {
            let u = c.sql_type.to_ascii_uppercase();
            u.contains("CHAR") || u.contains("TEXT")
        });
    if is_text {
        format!("CAST({} AS BINARY)", quote_ident(pk_col))
    } else {
        quote_ident(pk_col)
    }
}

fn mysql_literal(val: &CanonicalValue) -> String {
    match val {
        CanonicalValue::Null => "NULL".to_string(),
        CanonicalValue::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        CanonicalValue::Int(i) => i.to_string(),
        CanonicalValue::Text(s) => {
            let escaped = s.replace('\\', "\\\\").replace('\'', "\\'");
            format!("CAST('{escaped}' AS BINARY)")
        }
        CanonicalValue::Bytes(b) => {
            let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("X'{hex}'")
        }
    }
}

pub fn parse_json_rows(raw: &str, table: &TableIr) -> Vec<CanonicalRow> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let arr: Vec<serde_json::Value> = serde_json::from_str(line).ok()?;
            let mut values = BTreeMap::new();
            for (idx, col) in table.columns.iter().enumerate() {
                let val = match arr.get(idx) {
                    None | Some(serde_json::Value::Null) => CanonicalValue::Null,
                    Some(serde_json::Value::Bool(b)) => CanonicalValue::Bool(*b),
                    Some(serde_json::Value::Number(n)) => {
                        if let Some(i) = n.as_i64() {
                            CanonicalValue::Int(i)
                        } else {
                            CanonicalValue::Text(n.to_string())
                        }
                    }
                    Some(serde_json::Value::String(s)) => CanonicalValue::Text(s.clone()),
                    Some(other) => CanonicalValue::Text(other.to_string()),
                };
                values.insert(col.name.clone(), val);
            }
            let pk = table
                .primary_key
                .iter()
                .map(|pk_col| values.get(pk_col).cloned().unwrap_or(CanonicalValue::Null))
                .collect();
            Some(CanonicalRow { pk, values })
        })
        .collect()
}

pub fn rewrite_mysql_dsn_database(base_dsn: &str, db_name: &str) -> Result<String, EngineError> {
    let mut parsed = Url::parse(base_dsn)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid mysql url: {e}")))?;
    parsed.set_path(db_name);
    Ok(parsed.to_string())
}

pub fn extract_mysql_database_name(dsn: &str) -> Result<String, EngineError> {
    let parsed = Url::parse(dsn)
        .map_err(|e| EngineError::InvalidConfig(format!("invalid mysql url: {e}")))?;
    let name = parsed.path().trim_start_matches('/');
    if name.is_empty() {
        return Err(EngineError::InvalidConfig(
            "mysql url must include a database name".to_string(),
        ));
    }
    Ok(name.to_string())
}

fn quote_ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_remote_mysql_dsn_and_accepts_loopback() {
        assert!(
            MysqlEngine::new(Zeroizing::new(
                "mysql://root:pass@127.0.0.1:3306/app".to_string()
            ))
            .is_ok()
        );
        let err = MysqlEngine::new(Zeroizing::new(
            "mysql://root:pass@prod.mysql.internal:3306/app".to_string(),
        ))
        .expect_err("must reject remote mysql");
        assert!(matches!(err, EngineError::RemoteHostRefused(_)));
    }

    #[test]
    fn parses_mysql_json_rows_preserving_zip_codes_and_special_chars() {
        let table = TableIr {
            name: "users".to_string(),
            columns: vec![
                ColumnIr {
                    name: "id".to_string(),
                    sql_type: "INT".to_string(),
                    nullable: false,
                    default_expr: None,
                },
                ColumnIr {
                    name: "zip".to_string(),
                    sql_type: "VARCHAR(10)".to_string(),
                    nullable: true,
                    default_expr: None,
                },
                ColumnIr {
                    name: "note".to_string(),
                    sql_type: "TEXT".to_string(),
                    nullable: true,
                    default_expr: None,
                },
            ],
            primary_key: vec!["id".to_string()],
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        };
        let rows = parse_json_rows(
            "[1, \"02138\", \"line1\\n\\tNULL\"]\n[2, null, \"ok\"]\n",
            &table,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].pk, vec![CanonicalValue::Int(1)]);
        assert_eq!(
            rows[0].values.get("zip"),
            Some(&CanonicalValue::Text("02138".to_string()))
        );
        assert_eq!(
            rows[0].values.get("note"),
            Some(&CanonicalValue::Text("line1\n\tNULL".to_string()))
        );
        assert_eq!(rows[1].values.get("zip"), Some(&CanonicalValue::Null));
    }
}

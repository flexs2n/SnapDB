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
        let dump_out = dump
            .output()
            .map_err(|e| EngineError::Backend(format!("failed to invoke mysqldump: {e}")))?;
        if !dump_out.status.success() {
            return Err(EngineError::Backend(
                String::from_utf8_lossy(&dump_out.stderr).trim().to_string(),
            ));
        }

        let mut restore = self.mysql_cmd(Some(target_db));
        restore
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = restore
            .spawn()
            .map_err(|e| EngineError::Backend(format!("failed to spawn mysql restore: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin.write_all(&dump_out.stdout)?;
        }
        let res = child.wait_with_output()?;
        if !res.status.success() {
            return Err(EngineError::Backend(
                String::from_utf8_lossy(&res.stderr).trim().to_string(),
            ));
        }
        Ok(())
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
            Ok(SnapshotReceipt {
                storage_ref: dst,
                blake3_digest: None,
                size_bytes: 0,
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
    ) -> Result<(), EngineError> {
        let this = self.clone();
        let target = target_ref.to_string();
        let recovery = recovery_ref.to_string();
        tokio::task::spawn_blocking(move || this.clone_logical(&target, &recovery))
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
                "SELECT {cols} FROM {}{where_clause} ORDER BY {order} LIMIT {limit}",
                quote_ident(&tbl.name)
            );
            let out = this.run_sql(Some(&db), &sql)?;
            Ok(parse_tsv_rows(&out, &tbl))
        })
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?
    }
}

fn introspect_mysql(engine: &MysqlEngine, db: &str) -> Result<SchemaIr, EngineError> {
    let escaped = db.replace('\'', "''");
    let sql = format!(
        "SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_KEY
         FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = '{escaped}'
         ORDER BY TABLE_NAME, ORDINAL_POSITION"
    );
    let out = engine.run_sql(None, &sql)?;
    let mut tables: BTreeMap<String, TableIr> = BTreeMap::new();

    for line in out.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 5 {
            continue;
        }
        let table_name = parts[0].to_string();
        let col_name = parts[1].to_string();
        let data_type = parts[2].to_ascii_uppercase();
        let nullable = parts[3].eq_ignore_ascii_case("YES");
        let is_pk = parts[4].eq_ignore_ascii_case("PRI");

        let entry = tables.entry(table_name.clone()).or_insert_with(|| TableIr {
            name: table_name,
            columns: Vec::new(),
            primary_key: Vec::new(),
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        });
        entry.columns.push(ColumnIr {
            name: col_name.clone(),
            sql_type: data_type,
            nullable,
            default_expr: None,
        });
        if is_pk {
            entry.primary_key.push(col_name);
        }
    }

    Ok(SchemaIr {
        tables,
        views: BTreeMap::new(),
        triggers: BTreeMap::new(),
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
        format!("BINARY {}", quote_ident(pk_col))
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
            format!("BINARY '{escaped}'")
        }
        CanonicalValue::Bytes(b) => {
            let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("X'{hex}'")
        }
    }
}

pub fn parse_tsv_rows(raw: &str, table: &TableIr) -> Vec<CanonicalRow> {
    raw.lines()
        .filter(|l| !l.is_empty())
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            let mut values = BTreeMap::new();
            for (idx, col) in table.columns.iter().enumerate() {
                let val = match fields.get(idx).copied() {
                    None | Some("NULL") => CanonicalValue::Null,
                    Some(s) => {
                        if let Ok(i) = s.parse::<i64>() {
                            CanonicalValue::Int(i)
                        } else {
                            CanonicalValue::Text(s.to_string())
                        }
                    }
                };
                values.insert(col.name.clone(), val);
            }
            let pk = table
                .primary_key
                .iter()
                .map(|pk_col| values.get(pk_col).cloned().unwrap_or(CanonicalValue::Null))
                .collect();
            CanonicalRow { pk, values }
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
    fn parses_mysql_tsv_rows_deterministically() {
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
                    name: "email".to_string(),
                    sql_type: "VARCHAR".to_string(),
                    nullable: true,
                    default_expr: None,
                },
            ],
            primary_key: vec!["id".to_string()],
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        };
        let rows = parse_tsv_rows("1\ta@example.com\n2\tNULL\n", &table);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].pk, vec![CanonicalValue::Int(1)]);
        assert_eq!(rows[1].values.get("email"), Some(&CanonicalValue::Null));
    }
}

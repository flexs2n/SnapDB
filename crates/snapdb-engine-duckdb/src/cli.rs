use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use snapdb_engine::{CanonicalRow, CanonicalValue, ColumnIr, EngineError, SchemaIr, TableIr};

pub fn checkpoint(db_path: &Path) -> Result<(), EngineError> {
    let _ = run_duckdb_query(db_path, false, "CHECKPOINT;")?;
    Ok(())
}

pub fn health_check(db_path: &Path) -> Result<(), EngineError> {
    let rows = run_duckdb_query(db_path, true, "SELECT 1 AS ok;")?;
    if rows.is_empty() {
        return Err(EngineError::IntegrityFailed(
            "duckdb health query returned no rows".to_string(),
        ));
    }
    Ok(())
}

pub fn introspect_schema(db_path: &Path) -> Result<SchemaIr, EngineError> {
    let table_rows = run_duckdb_query(
        db_path,
        true,
        "SELECT table_name FROM information_schema.tables WHERE table_schema = 'main' AND table_type = 'BASE TABLE' ORDER BY table_name;",
    )?;

    let mut tables = BTreeMap::new();
    for row in table_rows {
        let Some(name) = row.get("table_name").and_then(Value::as_str) else {
            continue;
        };
        let columns = load_columns(db_path, name)?;
        let primary_key = load_primary_key(db_path, name)?;
        tables.insert(
            name.to_string(),
            TableIr {
                name: name.to_string(),
                columns,
                primary_key,
                indexes: BTreeMap::new(),
                foreign_keys: Vec::new(),
                check_constraints: Vec::new(),
            },
        );
    }

    Ok(SchemaIr {
        tables,
        views: BTreeMap::new(),
        triggers: BTreeMap::new(),
    })
}

pub fn estimate_row_count(db_path: &Path, table: &str) -> Result<usize, EngineError> {
    let sql = format!("SELECT COUNT(*) AS cnt FROM {};", quote_ident(table));
    let rows = run_duckdb_query(db_path, true, &sql)?;
    let count = rows
        .first()
        .and_then(|r| r.get("cnt"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(count as usize)
}

pub fn fetch_pk_chunk(
    db_path: &Path,
    table: &TableIr,
    after_pk: Option<&[CanonicalValue]>,
    limit: usize,
) -> Result<Vec<CanonicalRow>, EngineError> {
    if table.primary_key.is_empty() {
        return Ok(Vec::new());
    }

    let col_list = table
        .columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let pk_exprs: Vec<String> = table
        .primary_key
        .iter()
        .map(|pk| duck_pk_order_expr(table, pk))
        .collect();
    let order_by = pk_exprs
        .iter()
        .map(|expr| format!("{expr} ASC"))
        .collect::<Vec<_>>()
        .join(", ");
    let where_clause = if let Some(cursor) = after_pk
        && cursor.len() == table.primary_key.len()
    {
        let mut disjuncts = Vec::with_capacity(cursor.len());
        for i in 0..cursor.len() {
            let mut conjuncts = Vec::with_capacity(i + 1);
            for j in 0..i {
                conjuncts.push(format!("{} = {}", pk_exprs[j], duck_literal(&cursor[j])));
            }
            conjuncts.push(format!("{} > {}", pk_exprs[i], duck_literal(&cursor[i])));
            disjuncts.push(format!("({})", conjuncts.join(" AND ")));
        }
        format!(" WHERE {}", disjuncts.join(" OR "))
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT {col_list} FROM {}{where_clause} ORDER BY {order_by} LIMIT {limit};",
        quote_ident(&table.name)
    );

    let json_rows = run_duckdb_query(db_path, true, &sql)?;
    Ok(decode_json_rows(&json_rows, table))
}

fn duck_pk_order_expr(table: &TableIr, pk_col: &str) -> String {
    let is_text = table
        .columns
        .iter()
        .find(|c| c.name == pk_col)
        .is_some_and(|c| {
            let u = c.sql_type.to_ascii_uppercase();
            u.contains("CHAR") || u.contains("TEXT") || u.contains("STRING")
        });
    if is_text {
        format!("{} COLLATE POSIX", quote_ident(pk_col))
    } else {
        quote_ident(pk_col)
    }
}

fn duck_literal(val: &CanonicalValue) -> String {
    match val {
        CanonicalValue::Null => "NULL".to_string(),
        CanonicalValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        CanonicalValue::Int(i) => i.to_string(),
        CanonicalValue::Text(s) => format!("'{}'", s.replace('\'', "''")),
        CanonicalValue::Bytes(b) => {
            let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("from_hex('{hex}')")
        }
    }
}

pub fn decode_json_rows(json_rows: &[Value], table: &TableIr) -> Vec<CanonicalRow> {
    json_rows
        .iter()
        .map(|obj| {
            let mut values = BTreeMap::new();
            for col in &table.columns {
                let raw = obj.get(&col.name).unwrap_or(&Value::Null);
                values.insert(col.name.clone(), json_to_canonical(raw));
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

fn load_columns(db_path: &Path, table: &str) -> Result<Vec<ColumnIr>, EngineError> {
    let escaped = table.replace('\'', "''");
    let sql = format!(
        "SELECT column_name, data_type, is_nullable, column_default
         FROM information_schema.columns
         WHERE table_schema = 'main' AND table_name = '{escaped}'
         ORDER BY ordinal_position;"
    );
    let rows = run_duckdb_query(db_path, true, &sql)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let name = row.get("column_name")?.as_str()?.to_string();
            let data_type = row
                .get("data_type")
                .and_then(Value::as_str)
                .unwrap_or("VARCHAR")
                .to_ascii_uppercase();
            let nullable = row
                .get("is_nullable")
                .and_then(Value::as_str)
                .map(|v| v.eq_ignore_ascii_case("YES"))
                .unwrap_or(true);
            let default_expr = row
                .get("column_default")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(ColumnIr {
                name,
                sql_type: data_type,
                nullable,
                default_expr,
            })
        })
        .collect())
}

fn load_primary_key(db_path: &Path, table: &str) -> Result<Vec<String>, EngineError> {
    let escaped = table.replace('\'', "''");
    let sql = format!(
        "SELECT column_name
         FROM duckdb_constraints()
         WHERE schema_name = 'main' AND table_name = '{escaped}' AND constraint_type = 'PRIMARY KEY';"
    );
    let Ok(rows) = run_duckdb_query(db_path, true, &sql) else {
        return Ok(Vec::new());
    };
    let mut pk = Vec::new();
    for row in rows {
        if let Some(arr) = row.get("constraint_column_names").and_then(Value::as_array) {
            for item in arr {
                if let Some(col) = item.as_str() {
                    pk.push(col.to_string());
                }
            }
        } else if let Some(col) = row.get("column_name").and_then(Value::as_str) {
            pk.push(col.to_string());
        }
    }
    Ok(pk)
}

fn run_duckdb_query(db_path: &Path, readonly: bool, sql: &str) -> Result<Vec<Value>, EngineError> {
    let mut cmd = Command::new("duckdb");
    if readonly {
        cmd.arg("-readonly");
    }
    cmd.arg("-json").arg(db_path).arg("-c").arg(sql);

    let output = cmd.output().map_err(|e| {
        EngineError::Backend(format!(
            "failed to invoke duckdb CLI (install duckdb on PATH): {e}"
        ))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(EngineError::Backend(stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<Value>>(trimmed)
        .map_err(|e| EngineError::Backend(format!("invalid duckdb json output: {e}")))
}

fn json_to_canonical(val: &Value) -> CanonicalValue {
    match val {
        Value::Null => CanonicalValue::Null,
        Value::Bool(b) => CanonicalValue::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                CanonicalValue::Int(i)
            } else {
                CanonicalValue::Text(n.to_string())
            }
        }
        Value::String(s) => CanonicalValue::Text(s.clone()),
        other => CanonicalValue::Text(other.to_string()),
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

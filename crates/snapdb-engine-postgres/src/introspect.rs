use std::collections::BTreeMap;

use snapdb_engine::{
    CanonicalRow, CanonicalValue, ColumnIr, EngineError, ForeignKeyIr, IndexIr, SchemaIr, TableIr,
};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Row};

pub async fn introspect_schema(client: &Client) -> Result<SchemaIr, EngineError> {
    let table_rows = client
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = 'public' AND table_type = 'BASE TABLE'
             ORDER BY table_name",
            &[],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut tables = BTreeMap::new();
    for row in table_rows {
        let name: String = row.get(0);
        let columns = load_columns(client, &name).await?;
        let primary_key = load_primary_key(client, &name).await?;
        let indexes = load_indexes(client, &name).await?;
        let foreign_keys = load_foreign_keys(client, &name).await?;
        tables.insert(
            name.clone(),
            TableIr {
                name,
                columns,
                primary_key,
                indexes,
                foreign_keys,
            },
        );
    }

    Ok(SchemaIr { tables })
}

pub async fn estimate_row_count(client: &Client, table: &str) -> Result<usize, EngineError> {
    let sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table));
    let row = client
        .query_one(&sql, &[])
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let count: i64 = row.get(0);
    Ok(count.max(0) as usize)
}

pub async fn fetch_pk_chunk(
    client: &Client,
    table: &TableIr,
    offset: usize,
    limit: usize,
) -> Result<Vec<CanonicalRow>, EngineError> {
    if table.primary_key.is_empty() {
        return Ok(Vec::new());
    }

    let col_list = table
        .columns
        .iter()
        .map(|c| format!("{}::text", quote_ident(&c.name)))
        .collect::<Vec<_>>()
        .join(", ");
    let order_by = table
        .primary_key
        .iter()
        .map(|pk| format!("{} ASC", quote_ident(pk)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {col_list} FROM {} ORDER BY {order_by} LIMIT $1 OFFSET $2",
        quote_ident(&table.name)
    );

    let limit_i64 = limit as i64;
    let offset_i64 = offset as i64;
    let pg_rows = client
        .query(&sql, &[&limit_i64, &offset_i64])
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut rows = Vec::with_capacity(pg_rows.len());
    for pg_row in pg_rows {
        rows.push(decode_row(&pg_row, table));
    }

    Ok(rows)
}

fn decode_row(pg_row: &Row, table: &TableIr) -> CanonicalRow {
    let mut values = BTreeMap::new();
    for (idx, col) in table.columns.iter().enumerate() {
        let val = decode_column(pg_row, idx, &col.sql_type);
        values.insert(col.name.clone(), val);
    }
    let pk = table
        .primary_key
        .iter()
        .map(|pk_col| values.get(pk_col).cloned().unwrap_or(CanonicalValue::Null))
        .collect();
    CanonicalRow { pk, values }
}

fn decode_column(pg_row: &Row, idx: usize, sql_type: &str) -> CanonicalValue {
    let col_type = pg_row.columns()[idx].type_();
    if *col_type == Type::BOOL {
        return match pg_row.try_get::<_, Option<bool>>(idx) {
            Ok(Some(v)) => CanonicalValue::Bool(v),
            _ => CanonicalValue::Null,
        };
    }

    let text: Option<String> = pg_row.try_get(idx).ok().flatten();
    match text {
        None => CanonicalValue::Null,
        Some(raw) => {
            if is_integer_type(sql_type) {
                if let Ok(parsed) = raw.parse::<i64>() {
                    return CanonicalValue::Int(parsed);
                }
            } else if sql_type.eq_ignore_ascii_case("BOOLEAN") {
                if raw == "t" || raw == "true" {
                    return CanonicalValue::Bool(true);
                }
                if raw == "f" || raw == "false" {
                    return CanonicalValue::Bool(false);
                }
            }
            CanonicalValue::Text(raw)
        }
    }
}

fn is_integer_type(sql_type: &str) -> bool {
    matches!(
        sql_type.to_ascii_uppercase().as_str(),
        "SMALLINT" | "INTEGER" | "BIGINT" | "INT2" | "INT4" | "INT8"
    )
}

async fn load_columns(client: &Client, table: &str) -> Result<Vec<ColumnIr>, EngineError> {
    let rows = client
        .query(
            "SELECT column_name, data_type, is_nullable, column_default
             FROM information_schema.columns
             WHERE table_schema = 'public' AND table_name = $1
             ORDER BY ordinal_position",
            &[&table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let name: String = row.get(0);
            let data_type: String = row.get(1);
            let nullable: String = row.get(2);
            let default_expr: Option<String> = row.get(3);
            ColumnIr {
                name,
                sql_type: data_type.to_ascii_uppercase(),
                nullable: nullable.eq_ignore_ascii_case("YES"),
                default_expr,
            }
        })
        .collect())
}

async fn load_primary_key(client: &Client, table: &str) -> Result<Vec<String>, EngineError> {
    let rows = client
        .query(
            "SELECT a.attname
             FROM pg_index i
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey)
             JOIN pg_class c ON c.oid = i.indrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relname = $1 AND i.indisprimary
             ORDER BY array_position(i.indkey, a.attnum)",
            &[&table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

async fn load_indexes(
    client: &Client,
    table: &str,
) -> Result<BTreeMap<String, IndexIr>, EngineError> {
    let rows = client
        .query(
            "SELECT ic.relname, i.indisunique, a.attname
             FROM pg_index i
             JOIN pg_class tc ON tc.oid = i.indrelid
             JOIN pg_namespace n ON n.oid = tc.relnamespace
             JOIN pg_class ic ON ic.oid = i.indexrelid
             JOIN pg_attribute a ON a.attrelid = tc.oid AND a.attnum = ANY(i.indkey)
             WHERE n.nspname = 'public' AND tc.relname = $1 AND NOT i.indisprimary
             ORDER BY ic.relname, array_position(i.indkey, a.attnum)",
            &[&table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut indexes: BTreeMap<String, IndexIr> = BTreeMap::new();
    for row in rows {
        let name: String = row.get(0);
        let unique: bool = row.get(1);
        let col: String = row.get(2);
        indexes
            .entry(name.clone())
            .or_insert_with(|| IndexIr {
                name,
                unique,
                columns: Vec::new(),
            })
            .columns
            .push(col);
    }

    Ok(indexes)
}

async fn load_foreign_keys(client: &Client, table: &str) -> Result<Vec<ForeignKeyIr>, EngineError> {
    let rows = client
        .query(
            "SELECT
                tc.constraint_name,
                kcu.column_name,
                ccu.table_name,
                ccu.column_name,
                rc.delete_rule,
                rc.update_rule
             FROM information_schema.table_constraints tc
             JOIN information_schema.key_column_usage kcu
               ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema
             JOIN information_schema.constraint_column_usage ccu
               ON ccu.constraint_name = tc.constraint_name AND ccu.table_schema = tc.table_schema
             JOIN information_schema.referential_constraints rc
               ON rc.constraint_name = tc.constraint_name AND rc.constraint_schema = tc.table_schema
             WHERE tc.constraint_type = 'FOREIGN KEY'
               AND tc.table_schema = 'public'
               AND tc.table_name = $1
             ORDER BY tc.constraint_name, kcu.ordinal_position",
            &[&table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut grouped: BTreeMap<String, ForeignKeyIr> = BTreeMap::new();
    for row in rows {
        let cname: String = row.get(0);
        let col: String = row.get(1);
        let ref_table: String = row.get(2);
        let ref_col: String = row.get(3);
        let del_rule: String = row.get(4);
        let upd_rule: String = row.get(5);
        let entry = grouped.entry(cname).or_insert_with(|| ForeignKeyIr {
            columns: Vec::new(),
            ref_table,
            ref_columns: Vec::new(),
            on_delete: normalize_rule(&del_rule),
            on_update: normalize_rule(&upd_rule),
        });
        entry.columns.push(col);
        entry.ref_columns.push(ref_col);
    }

    Ok(grouped.into_values().collect())
}

fn normalize_rule(rule: &str) -> Option<String> {
    let upper = rule.trim().to_ascii_uppercase();
    if upper.is_empty() || upper == "NO ACTION" {
        None
    } else {
        Some(upper)
    }
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

use std::collections::BTreeMap;

use snapdb_engine::{
    CanonicalRow, CanonicalValue, ColumnIr, EngineError, ForeignKeyIr, IndexIr, SchemaIr, TableIr,
    TriggerIr, ViewIr,
};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Row};

pub async fn introspect_schema(client: &Client) -> Result<SchemaIr, EngineError> {
    let table_rows = client
        .query(
            "SELECT table_schema, table_name FROM information_schema.tables
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema')
               AND table_schema NOT LIKE 'pg_temp_%'
               AND table_type = 'BASE TABLE'
             ORDER BY table_schema, table_name",
            &[],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut tables = BTreeMap::new();
    for row in table_rows {
        let schema: String = row.get(0);
        let raw_name: String = row.get(1);
        let key = if schema == "public" {
            raw_name.clone()
        } else {
            format!("{schema}.{raw_name}")
        };
        let columns = load_columns(client, &schema, &raw_name).await?;
        let primary_key = load_primary_key(client, &schema, &raw_name).await?;
        let indexes = load_indexes(client, &schema, &raw_name).await?;
        let foreign_keys = load_foreign_keys(client, &schema, &raw_name).await?;
        let check_constraints = load_check_constraints(client, &schema, &raw_name).await?;
        tables.insert(
            key.clone(),
            TableIr {
                name: key,
                columns,
                primary_key,
                indexes,
                foreign_keys,
                check_constraints,
            },
        );
    }

    let views = load_views(client).await?;
    let triggers = load_triggers(client).await?;
    let enums = load_enums(client).await?;

    Ok(SchemaIr {
        tables,
        views,
        triggers,
        enums,
    })
}

pub async fn estimate_row_count(client: &Client, table: &str) -> Result<usize, EngineError> {
    let sql = format!("SELECT COUNT(*) FROM {}", quote_qualified_ident(table));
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
    after_pk: Option<&[CanonicalValue]>,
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
    let pk_exprs: Vec<String> = table
        .primary_key
        .iter()
        .map(|pk| pg_pk_order_expr(table, pk))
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
                conjuncts.push(format!(
                    "{} = {}",
                    pk_exprs[j],
                    pg_literal(&cursor[j], table, &table.primary_key[j])
                ));
            }
            conjuncts.push(format!(
                "{} > {}",
                pk_exprs[i],
                pg_literal(&cursor[i], table, &table.primary_key[i])
            ));
            disjuncts.push(format!("({})", conjuncts.join(" AND ")));
        }
        format!(" WHERE {}", disjuncts.join(" OR "))
    } else {
        String::new()
    };

    let sql = format!(
        "SELECT {col_list} FROM {}{where_clause} ORDER BY {order_by} LIMIT $1",
        quote_qualified_ident(&table.name)
    );

    let limit_i64 = limit as i64;
    let pg_rows = client
        .query(&sql, &[&limit_i64])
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

fn pg_pk_order_expr(table: &TableIr, pk_col: &str) -> String {
    let is_text = table
        .columns
        .iter()
        .find(|c| c.name == pk_col)
        .is_some_and(|c| {
            let u = c.sql_type.to_ascii_uppercase();
            u.contains("CHAR") || u.contains("TEXT")
        });
    if is_text {
        format!("{} COLLATE \"C\"", quote_ident(pk_col))
    } else {
        quote_ident(pk_col)
    }
}

fn pg_literal(val: &CanonicalValue, table: &TableIr, pk_col: &str) -> String {
    match val {
        CanonicalValue::Null => "NULL".to_string(),
        CanonicalValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        CanonicalValue::Int(i) => i.to_string(),
        CanonicalValue::Text(s) => {
            let escaped = s.replace('\'', "''");
            let is_text = table
                .columns
                .iter()
                .find(|c| c.name == pk_col)
                .is_some_and(|c| {
                    let u = c.sql_type.to_ascii_uppercase();
                    u.contains("CHAR") || u.contains("TEXT")
                });
            if is_text {
                format!("'{escaped}' COLLATE \"C\"")
            } else {
                format!("'{escaped}'")
            }
        }
        CanonicalValue::Bytes(b) => {
            let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("'\\x{hex}'::bytea")
        }
    }
}

async fn load_views(client: &Client) -> Result<BTreeMap<String, ViewIr>, EngineError> {
    let rows = client
        .query(
            "SELECT schemaname, viewname, COALESCE(definition, '')
             FROM pg_views
             WHERE schemaname NOT IN ('pg_catalog', 'information_schema')
               AND schemaname NOT LIKE 'pg_temp_%'
             ORDER BY schemaname, viewname",
            &[],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let mut views = BTreeMap::new();
    for row in rows {
        let schema: String = row.get(0);
        let raw_name: String = row.get(1);
        let definition: String = row.get(2);
        let name = if schema == "public" {
            raw_name
        } else {
            format!("{schema}.{raw_name}")
        };
        views.insert(name.clone(), ViewIr { name, definition });
    }
    Ok(views)
}

async fn load_triggers(client: &Client) -> Result<BTreeMap<String, TriggerIr>, EngineError> {
    let rows = client
        .query(
            "SELECT n.nspname, t.tgname, c.relname, pg_get_triggerdef(t.oid)
             FROM pg_trigger t
             JOIN pg_class c ON c.oid = t.tgrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND n.nspname NOT LIKE 'pg_temp_%'
               AND NOT t.tgisinternal
             ORDER BY n.nspname, t.tgname",
            &[],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let mut triggers = BTreeMap::new();
    for row in rows {
        let schema: String = row.get(0);
        let raw_name: String = row.get(1);
        let raw_table: String = row.get(2);
        let definition: String = row.get(3);
        let (name, table) = if schema == "public" {
            (raw_name, raw_table)
        } else {
            (
                format!("{schema}.{raw_name}"),
                format!("{schema}.{raw_table}"),
            )
        };
        triggers.insert(
            name.clone(),
            TriggerIr {
                name,
                table,
                definition,
            },
        );
    }
    Ok(triggers)
}

async fn load_enums(client: &Client) -> Result<BTreeMap<String, Vec<String>>, EngineError> {
    let rows = client
        .query(
            "SELECT n.nspname, t.typname, e.enumlabel
             FROM pg_type t
             JOIN pg_enum e ON e.enumtypid = t.oid
             JOIN pg_namespace n ON n.oid = t.typnamespace
             WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND n.nspname NOT LIKE 'pg_temp_%'
             ORDER BY n.nspname, t.typname, e.enumsortorder",
            &[],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut enums: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        let schema: String = row.get(0);
        let raw_name: String = row.get(1);
        let label: String = row.get(2);
        let name = if schema == "public" {
            raw_name
        } else {
            format!("{schema}.{raw_name}")
        };
        enums.entry(name).or_default().push(label);
    }
    Ok(enums)
}

async fn load_columns(
    client: &Client,
    schema: &str,
    table: &str,
) -> Result<Vec<ColumnIr>, EngineError> {
    let rows = client
        .query(
            "SELECT
                a.attname,
                pg_catalog.format_type(a.atttypid, a.atttypmod),
                NOT a.attnotnull,
                pg_catalog.pg_get_expr(ad.adbin, ad.adrelid)
             FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum
             WHERE n.nspname = $1
               AND c.relname = $2
               AND a.attnum > 0
               AND NOT a.attisdropped
             ORDER BY a.attnum",
            &[&schema, &table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let name: String = row.get(0);
            let data_type: String = row.get(1);
            let nullable: bool = row.get(2);
            let default_expr: Option<String> = row.get(3);
            ColumnIr {
                name,
                sql_type: data_type.to_ascii_uppercase(),
                nullable,
                default_expr,
            }
        })
        .collect())
}

async fn load_primary_key(
    client: &Client,
    schema: &str,
    table: &str,
) -> Result<Vec<String>, EngineError> {
    let rows = client
        .query(
            "SELECT a.attname
             FROM pg_index i
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey)
             JOIN pg_class c ON c.oid = i.indrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relname = $2 AND i.indisprimary
             ORDER BY array_position(i.indkey, a.attnum)",
            &[&schema, &table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

async fn load_indexes(
    client: &Client,
    schema: &str,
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
             WHERE n.nspname = $1 AND tc.relname = $2 AND NOT i.indisprimary
             ORDER BY ic.relname, array_position(i.indkey, a.attnum)",
            &[&schema, &table],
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

async fn load_foreign_keys(
    client: &Client,
    schema: &str,
    table: &str,
) -> Result<Vec<ForeignKeyIr>, EngineError> {
    let rows = client
        .query(
            "SELECT
                con.conname,
                la.attname,
                ref_tbl.relname,
                ra.attname,
                con.confdeltype::text,
                con.confupdtype::text
             FROM pg_constraint con
             JOIN pg_class tbl ON tbl.oid = con.conrelid
             JOIN pg_namespace n ON n.oid = tbl.relnamespace
             JOIN pg_class ref_tbl ON ref_tbl.oid = con.confrelid
             JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS lk(attnum, ord) ON true
             JOIN LATERAL unnest(con.confkey) WITH ORDINALITY AS rk(attnum, ord) ON lk.ord = rk.ord
             JOIN pg_attribute la ON la.attrelid = con.conrelid AND la.attnum = lk.attnum
             JOIN pg_attribute ra ON ra.attrelid = con.confrelid AND ra.attnum = rk.attnum
             WHERE con.contype = 'f'
               AND n.nspname = $1
               AND tbl.relname = $2
             ORDER BY con.conname, lk.ord",
            &[&schema, &table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut grouped: BTreeMap<String, ForeignKeyIr> = BTreeMap::new();
    for row in rows {
        let cname: String = row.get(0);
        let col: String = row.get(1);
        let ref_table: String = row.get(2);
        let ref_col: String = row.get(3);
        let del_code: String = row.get(4);
        let upd_code: String = row.get(5);
        let entry = grouped.entry(cname).or_insert_with(|| ForeignKeyIr {
            columns: Vec::new(),
            ref_table,
            ref_columns: Vec::new(),
            on_delete: decode_pg_fk_action(&del_code),
            on_update: decode_pg_fk_action(&upd_code),
        });
        entry.columns.push(col);
        entry.ref_columns.push(ref_col);
    }

    Ok(grouped.into_values().collect())
}

async fn load_check_constraints(
    client: &Client,
    schema: &str,
    table: &str,
) -> Result<Vec<String>, EngineError> {
    let rows = client
        .query(
            "SELECT pg_get_constraintdef(con.oid)
             FROM pg_constraint con
             JOIN pg_class tbl ON tbl.oid = con.conrelid
             JOIN pg_namespace n ON n.oid = tbl.relnamespace
             WHERE con.contype = 'c'
               AND n.nspname = $1
               AND tbl.relname = $2
             ORDER BY con.conname",
            &[&schema, &table],
        )
        .await
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

fn quote_qualified_ident(name: &str) -> String {
    if let Some((schema, table)) = name.split_once('.') {
        format!("{}.{}", quote_ident(schema), quote_ident(table))
    } else {
        quote_ident(name)
    }
}

fn decode_pg_fk_action(code: &str) -> Option<String> {
    match code.trim() {
        "c" => Some("CASCADE".to_string()),
        "r" => Some("RESTRICT".to_string()),
        "n" => Some("SET NULL".to_string()),
        "d" => Some("SET DEFAULT".to_string()),
        _ => None,
    }
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

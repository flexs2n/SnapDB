use std::collections::BTreeMap;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};
use snapdb_engine::{
    CanonicalRow, CanonicalValue, ColumnIr, EngineError, ForeignKeyIr, IndexIr, SchemaIr, TableIr,
    TriggerIr, ViewIr,
};

pub fn introspect_schema(conn: &Connection) -> Result<SchemaIr, EngineError> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let table_names: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .map_err(|e| EngineError::Backend(e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut tables = BTreeMap::new();
    for table_name in table_names {
        let table = introspect_table(conn, &table_name)?;
        tables.insert(table_name, table);
    }

    let views = load_views(conn)?;
    let triggers = load_triggers(conn)?;

    Ok(SchemaIr {
        tables,
        views,
        triggers,
        enums: BTreeMap::new(),
    })
}

pub fn estimate_row_count(conn: &Connection, table: &str) -> Result<usize, EngineError> {
    let sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table));
    let count: i64 = conn
        .query_row(&sql, [], |row| row.get(0))
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    Ok(count.max(0) as usize)
}

pub fn fetch_pk_chunk(
    conn: &Connection,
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
        .map(|pk| pk_order_expr(table, pk))
        .collect();
    let order_by = pk_exprs
        .iter()
        .map(|expr| format!("{expr} ASC"))
        .collect::<Vec<_>>()
        .join(", ");

    let mut params: Vec<SqlValue> = Vec::new();
    let where_clause = if let Some(cursor) = after_pk
        && cursor.len() == table.primary_key.len()
    {
        let mut disjuncts = Vec::with_capacity(cursor.len());
        for i in 0..cursor.len() {
            let mut conjuncts = Vec::with_capacity(i + 1);
            for j in 0..i {
                params.push(canonical_to_sql(&cursor[j]));
                conjuncts.push(format!("{} = ?{}", pk_exprs[j], params.len()));
            }
            params.push(canonical_to_sql(&cursor[i]));
            conjuncts.push(format!("{} > ?{}", pk_exprs[i], params.len()));
            disjuncts.push(format!("({})", conjuncts.join(" AND ")));
        }
        format!(" WHERE {}", disjuncts.join(" OR "))
    } else {
        String::new()
    };

    params.push(SqlValue::Integer(limit as i64));
    let sql = format!(
        "SELECT {col_list} FROM {}{where_clause} ORDER BY {order_by} LIMIT ?{}",
        quote_ident(&table.name),
        params.len()
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let mut rows_iter = stmt
        .query(params_from_iter(params))
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut rows = Vec::new();
    while let Some(row) = rows_iter
        .next()
        .map_err(|e| EngineError::Backend(e.to_string()))?
    {
        let mut values = BTreeMap::new();
        for (idx, col) in table.columns.iter().enumerate() {
            let val_ref = row
                .get_ref(idx)
                .map_err(|e| EngineError::Backend(e.to_string()))?;
            values.insert(col.name.clone(), convert_value(val_ref));
        }

        let pk = table
            .primary_key
            .iter()
            .map(|pk_col| values.get(pk_col).cloned().unwrap_or(CanonicalValue::Null))
            .collect();

        rows.push(CanonicalRow { pk, values });
    }

    Ok(rows)
}

fn introspect_table(conn: &Connection, table_name: &str) -> Result<TableIr, EngineError> {
    let (columns, primary_key) = load_columns_and_pk(conn, table_name)?;
    let indexes = load_indexes(conn, table_name)?;
    let foreign_keys = load_foreign_keys(conn, table_name)?;
    let check_constraints = load_check_constraints(conn, table_name)?;

    Ok(TableIr {
        name: table_name.to_string(),
        columns,
        primary_key,
        indexes,
        foreign_keys,
        check_constraints,
    })
}

fn load_views(conn: &Connection) -> Result<BTreeMap<String, ViewIr>, EngineError> {
    let mut stmt = conn
        .prepare(
            "SELECT name, COALESCE(sql, '') FROM sqlite_master WHERE type = 'view' ORDER BY name",
        )
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let mut views = BTreeMap::new();
    for item in rows {
        let (name, definition) = item.map_err(|e| EngineError::Backend(e.to_string()))?;
        views.insert(name.clone(), ViewIr { name, definition });
    }
    Ok(views)
}

fn load_triggers(conn: &Connection) -> Result<BTreeMap<String, TriggerIr>, EngineError> {
    let mut stmt = conn
        .prepare(
            "SELECT name, COALESCE(tbl_name, ''), COALESCE(sql, '') FROM sqlite_master WHERE type = 'trigger' ORDER BY name",
        )
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| EngineError::Backend(e.to_string()))?;
    let mut triggers = BTreeMap::new();
    for item in rows {
        let (name, table, definition) = item.map_err(|e| EngineError::Backend(e.to_string()))?;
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

fn load_check_constraints(conn: &Connection, table_name: &str) -> Result<Vec<String>, EngineError> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            rusqlite::params![table_name],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    let Some(ddl) = sql else {
        return Ok(Vec::new());
    };
    let mut checks = Vec::new();
    let upper = ddl.to_ascii_uppercase();
    let mut search_from = 0usize;
    while let Some(pos) = upper[search_from..].find("CHECK") {
        let abs = search_from + pos + 5;
        let rest = &ddl[abs..];
        let trimmed = rest.trim_start();
        if let Some(after_open) = trimmed.strip_prefix('(') {
            let mut depth = 1usize;
            let mut end_idx = None;
            for (i, ch) in after_open.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end_idx = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(end) = end_idx {
                checks.push(after_open[..end].trim().to_string());
                search_from = abs + (rest.len() - after_open.len()) + end + 1;
                continue;
            }
        }
        search_from = abs;
    }
    checks.sort();
    Ok(checks)
}

fn pk_order_expr(table: &TableIr, pk_col: &str) -> String {
    let is_text = table
        .columns
        .iter()
        .find(|c| c.name == pk_col)
        .is_some_and(|c| is_text_sql_type(&c.sql_type));
    if is_text {
        format!("{} COLLATE BINARY", quote_ident(pk_col))
    } else {
        quote_ident(pk_col)
    }
}

fn is_text_sql_type(sql_type: &str) -> bool {
    let upper = sql_type.to_ascii_uppercase();
    upper.is_empty()
        || upper.contains("CHAR")
        || upper.contains("TEXT")
        || upper.contains("CLOB")
        || upper.contains("VARCHAR")
}

fn canonical_to_sql(val: &CanonicalValue) -> SqlValue {
    match val {
        CanonicalValue::Null => SqlValue::Null,
        CanonicalValue::Bool(b) => SqlValue::Integer(i64::from(*b)),
        CanonicalValue::Int(i) => SqlValue::Integer(*i),
        CanonicalValue::Text(s) => SqlValue::Text(s.clone()),
        CanonicalValue::Bytes(b) => SqlValue::Blob(b.clone()),
    }
}

fn load_columns_and_pk(
    conn: &Connection,
    table_name: &str,
) -> Result<(Vec<ColumnIr>, Vec<String>), EngineError> {
    let sql = format!("PRAGMA table_xinfo({})", quote_ident(table_name));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut columns = Vec::new();
    let mut pk_cols: Vec<(i64, String)> = Vec::new();

    let rows = stmt
        .query_map([], |row| {
            let name: String = row.get(1)?;
            let sql_type: String = row.get(2)?;
            let notnull: i64 = row.get(3)?;
            let default_expr: Option<String> = row.get(4)?;
            let pk_pos: i64 = row.get(5)?;
            let hidden: i64 = row.get(6)?;
            Ok((name, sql_type, notnull, default_expr, pk_pos, hidden))
        })
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    for item in rows {
        let (name, sql_type, notnull, default_expr, pk_pos, hidden) =
            item.map_err(|e| EngineError::Backend(e.to_string()))?;
        if hidden != 0 {
            continue;
        }
        if pk_pos > 0 {
            pk_cols.push((pk_pos, name.clone()));
        }
        columns.push(ColumnIr {
            name,
            sql_type: sql_type.trim().to_ascii_uppercase(),
            nullable: notnull == 0 && pk_pos == 0,
            default_expr,
        });
    }

    pk_cols.sort_by_key(|(pos, _)| *pos);
    let primary_key = pk_cols.into_iter().map(|(_, col)| col).collect();
    Ok((columns, primary_key))
}

fn load_indexes(
    conn: &Connection,
    table_name: &str,
) -> Result<BTreeMap<String, IndexIr>, EngineError> {
    let sql = format!("PRAGMA index_list({})", quote_ident(table_name));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let index_rows: Vec<(String, bool)> = stmt
        .query_map([], |row| {
            let name: String = row.get(1)?;
            let unique: i64 = row.get(2)?;
            let origin: String = row.get(3)?;
            Ok((name, unique != 0, origin))
        })
        .map_err(|e| EngineError::Backend(e.to_string()))?
        .filter_map(|res| match res {
            Ok((name, unique, origin)) if origin != "pk" => Some(Ok((name, unique))),
            Ok(_) => None,
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<_, _>>()
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut indexes = BTreeMap::new();
    for (idx_name, unique) in index_rows {
        let info_sql = format!("PRAGMA index_info({})", quote_ident(&idx_name));
        let mut info_stmt = conn
            .prepare(&info_sql)
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        let cols: Vec<String> = info_stmt
            .query_map([], |row| row.get::<_, Option<String>>(2))
            .map_err(|e| EngineError::Backend(e.to_string()))?
            .filter_map(|res| match res {
                Ok(Some(col)) => Some(Ok(col)),
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<Result<_, _>>()
            .map_err(|e| EngineError::Backend(e.to_string()))?;

        indexes.insert(
            idx_name.clone(),
            IndexIr {
                name: idx_name,
                unique,
                columns: cols,
            },
        );
    }

    Ok(indexes)
}

fn load_foreign_keys(
    conn: &Connection,
    table_name: &str,
) -> Result<Vec<ForeignKeyIr>, EngineError> {
    let sql = format!("PRAGMA foreign_key_list({})", quote_ident(table_name));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    type FkRow = (i64, i64, String, String, String, String, String);
    let rows: Vec<FkRow> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .map_err(|e| EngineError::Backend(e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| EngineError::Backend(e.to_string()))?;

    let mut grouped: BTreeMap<i64, Vec<FkRow>> = BTreeMap::new();
    for row in rows {
        grouped.entry(row.0).or_default().push(row);
    }

    let mut fks = Vec::new();
    for mut group in grouped.into_values() {
        group.sort_by_key(|item| item.1);
        let ref_table = group[0].2.clone();
        let on_update = normalize_fk_action(&group[0].5);
        let on_delete = normalize_fk_action(&group[0].6);
        let columns = group.iter().map(|g| g.3.clone()).collect();
        let ref_columns = group.iter().map(|g| g.4.clone()).collect();
        fks.push(ForeignKeyIr {
            columns,
            ref_table,
            ref_columns,
            on_delete,
            on_update,
        });
    }

    Ok(fks)
}

fn normalize_fk_action(action: &str) -> Option<String> {
    let upper = action.trim().to_ascii_uppercase();
    if upper.is_empty() || upper == "NO ACTION" {
        None
    } else {
        Some(upper)
    }
}

fn convert_value(value: ValueRef<'_>) -> CanonicalValue {
    match value {
        ValueRef::Null => CanonicalValue::Null,
        ValueRef::Integer(i) => CanonicalValue::Int(i),
        ValueRef::Real(f) => CanonicalValue::Text(format!("{f}")),
        ValueRef::Text(bytes) => CanonicalValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => CanonicalValue::Bytes(bytes.to_vec()),
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

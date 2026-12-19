pub mod format;
pub mod guardrail;
pub mod row_diff;
pub mod schema_diff;

use serde::{Deserialize, Serialize};
use snapdb_engine::{DatabaseEngine, EngineError};

pub use format::{
    SqlDialect, compact_one_line_summary, format_markdown, format_sql_patch,
    format_sql_patch_for_dialect, format_terminal,
};
pub use guardrail::{GuardrailPolicy, GuardrailViolation, evaluate_guardrails};
pub use row_diff::{
    ColumnDelta, RowChange, RowDiffOptions, TableRowDiff, diff_table_rows, merge_join_sorted_slices,
};
pub use schema_diff::{SchemaChange, diff_schema};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffReport {
    pub base: String,
    pub target: String,
    pub schema_changes: Vec<SchemaChange>,
    pub row_summary: Vec<TableRowDiff>,
}

#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    pub schema_only: bool,
    pub table_filter: Option<String>,
    pub row_opts: RowDiffOptions,
}

pub async fn compute_diff(
    engine: &dyn DatabaseEngine,
    base_label: &str,
    target_label: &str,
    base_ref: &str,
    target_ref: &str,
    opts: &DiffOptions,
) -> Result<DiffReport, EngineError> {
    let base_schema = engine.introspect_schema(base_ref).await?;
    let target_schema = engine.introspect_schema(target_ref).await?;
    compute_diff_with_schemas(
        engine,
        base_label,
        target_label,
        base_ref,
        target_ref,
        &base_schema,
        &target_schema,
        opts,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn compute_diff_with_schemas(
    engine: &dyn DatabaseEngine,
    base_label: &str,
    target_label: &str,
    base_ref: &str,
    target_ref: &str,
    base_schema: &snapdb_engine::SchemaIr,
    target_schema: &snapdb_engine::SchemaIr,
    opts: &DiffOptions,
) -> Result<DiffReport, EngineError> {
    let mut schema_changes = diff_schema(base_schema, target_schema);

    if let Some(filter) = &opts.table_filter {
        schema_changes.retain(|c| change_table_name(c) == filter.as_str());
    }

    let mut row_summary = Vec::new();
    if !opts.schema_only {
        for (name, base_table) in &base_schema.tables {
            if let Some(filter) = &opts.table_filter
                && name != filter
            {
                continue;
            }
            if let Some(target_table) = target_schema.tables.get(name) {
                let table_diff = diff_table_rows(
                    engine,
                    base_ref,
                    target_ref,
                    base_table,
                    target_table,
                    opts.row_opts,
                )
                .await?;
                row_summary.push(table_diff);
            } else {
                let deleted = engine.estimate_row_count(base_ref, name).await?;
                row_summary.push(TableRowDiff::Diffed {
                    table: name.clone(),
                    inserted: 0,
                    modified: 0,
                    deleted,
                    truncated: false,
                    sample_changes: Vec::new(),
                });
            }
        }

        for name in target_schema.tables.keys() {
            if base_schema.tables.contains_key(name) {
                continue;
            }
            if let Some(filter) = &opts.table_filter
                && name != filter
            {
                continue;
            }
            let inserted = engine.estimate_row_count(target_ref, name).await?;
            row_summary.push(TableRowDiff::Diffed {
                table: name.clone(),
                inserted,
                modified: 0,
                deleted: 0,
                truncated: false,
                sample_changes: Vec::new(),
            });
        }
    }

    Ok(DiffReport {
        base: base_label.to_string(),
        target: target_label.to_string(),
        schema_changes,
        row_summary,
    })
}

fn change_table_name(change: &SchemaChange) -> &str {
    match change {
        SchemaChange::TableAdded { table, .. }
        | SchemaChange::TableDropped { table }
        | SchemaChange::ColumnAdded { table, .. }
        | SchemaChange::ColumnDropped { table, .. }
        | SchemaChange::ColumnModified { table, .. }
        | SchemaChange::IndexAdded { table, .. }
        | SchemaChange::IndexDropped { table, .. }
        | SchemaChange::IndexModified { table, .. }
        | SchemaChange::ForeignKeyAdded { table, .. }
        | SchemaChange::ForeignKeyDropped { table, .. }
        | SchemaChange::CheckConstraintAdded { table, .. }
        | SchemaChange::CheckConstraintDropped { table, .. }
        | SchemaChange::TriggerAdded { table, .. }
        | SchemaChange::TriggerDropped { table, .. }
        | SchemaChange::TriggerModified { table, .. } => table.as_str(),
        SchemaChange::ViewAdded { view, .. }
        | SchemaChange::ViewDropped { view }
        | SchemaChange::ViewModified { view, .. } => view.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use snapdb_engine::{ColumnIr, SchemaIr, TableIr, TriggerIr, ViewIr};

    use super::*;

    #[test]
    fn detects_defaults_views_triggers_and_safe_widenings() {
        let mut base = SchemaIr::empty();
        base.tables.insert(
            "users".to_string(),
            TableIr {
                name: "users".to_string(),
                columns: vec![
                    ColumnIr {
                        name: "id".to_string(),
                        sql_type: "INTEGER".to_string(),
                        nullable: false,
                        default_expr: None,
                    },
                    ColumnIr {
                        name: "bio".to_string(),
                        sql_type: "VARCHAR(50)".to_string(),
                        nullable: true,
                        default_expr: Some("''".to_string()),
                    },
                ],
                primary_key: vec!["id".to_string()],
                indexes: BTreeMap::new(),
                foreign_keys: Vec::new(),
                check_constraints: Vec::new(),
            },
        );
        base.views.insert(
            "v_users".to_string(),
            ViewIr {
                name: "v_users".to_string(),
                definition: "SELECT id FROM users".to_string(),
            },
        );
        base.triggers.insert(
            "trg_u".to_string(),
            TriggerIr {
                name: "trg_u".to_string(),
                table: "users".to_string(),
                definition: "CREATE TRIGGER trg_u AFTER INSERT ON users BEGIN SELECT 1; END"
                    .to_string(),
            },
        );

        let mut target = base.clone();
        target.tables.get_mut("users").expect("t").columns[0].sql_type = "BIGINT".to_string();
        target.tables.get_mut("users").expect("t").columns[1].sql_type = "VARCHAR(100)".to_string();
        target.tables.get_mut("users").expect("t").columns[1].default_expr =
            Some("'none'".to_string());

        let changes = diff_schema(&base, &target);
        assert_eq!(changes.len(), 2);

        let report = DiffReport {
            base: "base".to_string(),
            target: "target".to_string(),
            schema_changes: changes,
            row_summary: Vec::new(),
        };
        let violations = evaluate_guardrails(
            &report,
            &GuardrailPolicy {
                fail_on_destructive: true,
                max_deletes: None,
                fail_on_schema_drift: false,
            },
        );
        assert!(
            violations.is_empty(),
            "safe widenings must not fail: {violations:?}"
        );
    }

    #[test]
    fn quotes_multi_schema_table_names_per_dialect() {
        let report = DiffReport {
            base: "base".to_string(),
            target: "target".to_string(),
            schema_changes: vec![SchemaChange::TableAdded {
                table: "auth.users".to_string(),
                columns: vec![ColumnIr {
                    name: "id".to_string(),
                    sql_type: "INTEGER".to_string(),
                    nullable: false,
                    default_expr: None,
                }],
                primary_key: vec!["id".to_string()],
            }],
            row_summary: Vec::new(),
        };
        let pg = format_sql_patch_for_dialect(&report, SqlDialect::Postgres);
        assert!(pg.contains("CREATE TABLE \"auth\".\"users\""), "got: {pg}");
        let my = format_sql_patch_for_dialect(&report, SqlDialect::Mysql);
        assert!(my.contains("CREATE TABLE `auth`.`users`"), "got: {my}");
    }
}

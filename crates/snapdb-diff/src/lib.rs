pub mod format;
pub mod guardrail;
pub mod row_diff;
pub mod schema_diff;

use serde::{Deserialize, Serialize};
use snapdb_engine::{DatabaseEngine, EngineError};

pub use format::{compact_one_line_summary, format_markdown, format_sql_patch, format_terminal};
pub use guardrail::{evaluate_guardrails, GuardrailPolicy, GuardrailViolation};
pub use row_diff::{
    diff_table_rows, merge_join_sorted_slices, ColumnDelta, RowChange, RowDiffOptions, TableRowDiff,
};
pub use schema_diff::{diff_schema, SchemaChange};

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
    let mut schema_changes = diff_schema(&base_schema, &target_schema);

    if let Some(filter) = &opts.table_filter {
        schema_changes.retain(|c| change_table_name(c) == filter.as_str());
    }

    let mut row_summary = Vec::new();
    if !opts.schema_only {
        for (name, base_table) in &base_schema.tables {
            if let Some(filter) = &opts.table_filter {
                if name != filter {
                    continue;
                }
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
            }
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
        SchemaChange::TableAdded { table }
        | SchemaChange::TableDropped { table }
        | SchemaChange::ColumnAdded { table, .. }
        | SchemaChange::ColumnDropped { table, .. }
        | SchemaChange::ColumnModified { table, .. }
        | SchemaChange::IndexAdded { table, .. }
        | SchemaChange::IndexDropped { table, .. }
        | SchemaChange::IndexModified { table, .. }
        | SchemaChange::ForeignKeyAdded { table, .. }
        | SchemaChange::ForeignKeyDropped { table, .. } => table.as_str(),
    }
}

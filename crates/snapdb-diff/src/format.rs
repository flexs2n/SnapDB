use snapdb_engine::CanonicalValue;

use crate::{DiffReport, RowChange, SchemaChange, TableRowDiff};

pub fn format_terminal(report: &DiffReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Diff: {} -> {}\n", report.base, report.target));

    if report.schema_changes.is_empty() {
        out.push_str("Schema: no changes\n");
    } else {
        out.push_str("Schema changes:\n");
        for change in &report.schema_changes {
            out.push_str(&format!("  {}\n", describe_schema_change(change)));
        }
    }

    if !report.row_summary.is_empty() {
        out.push_str("Row summary:\n");
        for row in &report.row_summary {
            match row {
                TableRowDiff::Diffed {
                    table,
                    inserted,
                    modified,
                    deleted,
                    sample_changes,
                    ..
                } => {
                    out.push_str(&format!("  {table}: +{inserted} ~{modified} -{deleted}\n"));
                    for sample in sample_changes {
                        out.push_str(&format!("    {}\n", describe_row_change(sample)));
                    }
                }
                TableRowDiff::Skipped { table, reason } => {
                    out.push_str(&format!("  {table}: skipped ({reason:?})\n"));
                }
            }
        }
    }

    out
}

pub fn format_markdown(report: &DiffReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "### SnapDB Diff: `{}` -> `{}`\n\n",
        report.base, report.target
    ));

    if report.schema_changes.is_empty() {
        out.push_str("**Schema:** No changes.\n\n");
    } else {
        out.push_str("**Schema Changes:**\n");
        for change in &report.schema_changes {
            out.push_str(&format!("- {}\n", describe_schema_change(change)));
        }
        out.push('\n');
    }

    if !report.row_summary.is_empty() {
        out.push_str("| Table | Status | +Inserted | ~Modified | -Deleted |\n");
        out.push_str("| :--- | :--- | ---: | ---: | ---: |\n");
        for row in &report.row_summary {
            match row {
                TableRowDiff::Diffed {
                    table,
                    inserted,
                    modified,
                    deleted,
                    ..
                } => {
                    out.push_str(&format!(
                        "| `{table}` | diffed | {inserted} | {modified} | {deleted} |\n"
                    ));
                }
                TableRowDiff::Skipped { table, reason } => {
                    out.push_str(&format!(
                        "| `{table}` | skipped (`{reason:?}`) | - | - | - |\n"
                    ));
                }
            }
        }
        for row in &report.row_summary {
            if let TableRowDiff::Diffed {
                table,
                sample_changes,
                ..
            } = row
                && !sample_changes.is_empty()
            {
                out.push_str(&format!("\n**Sample Row Changes (`{table}`):**\n"));
                for sample in sample_changes {
                    out.push_str(&format!("- `{}`\n", describe_row_change(sample)));
                }
            }
        }
    }

    out
}

pub fn format_sql_patch(report: &DiffReport) -> String {
    let mut lines = Vec::new();
    for change in &report.schema_changes {
        match change {
            SchemaChange::TableAdded {
                table,
                columns,
                primary_key,
            } => {
                let mut defs: Vec<String> = columns
                    .iter()
                    .map(|c| {
                        let null_clause = if c.nullable { "" } else { " NOT NULL" };
                        let def_clause = c
                            .default_expr
                            .as_deref()
                            .map(|d| format!(" DEFAULT {d}"))
                            .unwrap_or_default();
                        format!("\"{}\" {}{null_clause}{def_clause}", c.name, c.sql_type)
                    })
                    .collect();
                if !primary_key.is_empty() {
                    let pk_cols = primary_key
                        .iter()
                        .map(|c| format!("\"{c}\""))
                        .collect::<Vec<_>>()
                        .join(", ");
                    defs.push(format!("PRIMARY KEY ({pk_cols})"));
                }
                lines.push(format!("CREATE TABLE \"{table}\" ({});", defs.join(", ")));
            }
            SchemaChange::TableDropped { table } => {
                lines.push(format!("DROP TABLE \"{table}\";"));
            }
            SchemaChange::ColumnAdded {
                table,
                column,
                sql_type,
                nullable,
                default_expr,
            } => {
                let null_clause = if *nullable { "" } else { " NOT NULL" };
                let def_clause = default_expr
                    .as_deref()
                    .map(|d| format!(" DEFAULT {d}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {sql_type}{null_clause}{def_clause};"
                ));
            }
            SchemaChange::ColumnDropped { table, column } => {
                lines.push(format!("ALTER TABLE \"{table}\" DROP COLUMN \"{column}\";"));
            }
            SchemaChange::ColumnModified {
                table,
                column,
                to_type,
                to_nullable,
                to_default,
                ..
            } => {
                lines.push(format!(
                    "ALTER TABLE \"{table}\" ALTER COLUMN \"{column}\" TYPE {to_type};"
                ));
                if *to_nullable {
                    lines.push(format!(
                        "ALTER TABLE \"{table}\" ALTER COLUMN \"{column}\" DROP NOT NULL;"
                    ));
                } else {
                    lines.push(format!(
                        "ALTER TABLE \"{table}\" ALTER COLUMN \"{column}\" SET NOT NULL;"
                    ));
                }
                if let Some(def) = to_default {
                    lines.push(format!(
                        "ALTER TABLE \"{table}\" ALTER COLUMN \"{column}\" SET DEFAULT {def};"
                    ));
                }
            }
            SchemaChange::IndexAdded {
                table,
                index,
                unique,
                columns,
            } => {
                let uniq = if *unique { "UNIQUE " } else { "" };
                let cols = columns
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "CREATE {uniq}INDEX \"{index}\" ON \"{table}\" ({cols});"
                ));
            }
            SchemaChange::IndexDropped { index, .. } => {
                lines.push(format!("DROP INDEX \"{index}\";"));
            }
            SchemaChange::IndexModified {
                table,
                index,
                unique,
                columns,
            } => {
                lines.push(format!("DROP INDEX \"{index}\";"));
                let uniq = if *unique { "UNIQUE " } else { "" };
                let cols = columns
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "CREATE {uniq}INDEX \"{index}\" ON \"{table}\" ({cols});"
                ));
            }
            SchemaChange::ForeignKeyAdded {
                table,
                columns,
                ref_table,
                ref_columns,
            } => {
                let cols = columns
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                let refs = ref_columns
                    .iter()
                    .map(|c| format!("\"{c}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "ALTER TABLE \"{table}\" ADD FOREIGN KEY ({cols}) REFERENCES \"{ref_table}\" ({refs});"
                ));
            }
            SchemaChange::ViewAdded { view, definition }
            | SchemaChange::ViewModified { view, definition } => {
                let trimmed = definition.trim().trim_end_matches(';');
                if trimmed.to_ascii_uppercase().starts_with("CREATE") {
                    lines.push(format!("{trimmed};"));
                } else {
                    lines.push(format!("CREATE OR REPLACE VIEW \"{view}\" AS {trimmed};"));
                }
            }
            SchemaChange::ViewDropped { view } => {
                lines.push(format!("DROP VIEW \"{view}\";"));
            }
            SchemaChange::TriggerAdded { definition, .. }
            | SchemaChange::TriggerModified { definition, .. } => {
                let trimmed = definition.trim().trim_end_matches(';');
                if !trimmed.is_empty() {
                    lines.push(format!("{trimmed};"));
                }
            }
            SchemaChange::TriggerDropped { trigger, .. } => {
                lines.push(format!("DROP TRIGGER \"{trigger}\";"));
            }
            SchemaChange::ForeignKeyDropped { .. }
            | SchemaChange::CheckConstraintAdded { .. }
            | SchemaChange::CheckConstraintDropped { .. } => {}
        }
    }
    lines.join("\n")
}

pub fn compact_one_line_summary(report: &DiffReport) -> String {
    let schema_n = report.schema_changes.len();
    let mut ins = 0usize;
    let mut upd = 0usize;
    let mut del = 0usize;
    for row in &report.row_summary {
        if let TableRowDiff::Diffed {
            inserted,
            modified,
            deleted,
            ..
        } = row
        {
            ins += inserted;
            upd += modified;
            del += deleted;
        }
    }
    format!("{schema_n} ddl, +{ins} ~{upd} -{del} rows")
}

fn describe_schema_change(change: &SchemaChange) -> String {
    match change {
        SchemaChange::TableAdded { table, .. } => format!("+ table {table}"),
        SchemaChange::TableDropped { table } => format!("- table {table}"),
        SchemaChange::ColumnAdded {
            table,
            column,
            sql_type,
            nullable,
            ..
        } => {
            let null_str = if *nullable { "NULL" } else { "NOT NULL" };
            format!("+ column {table}.{column} ({sql_type} {null_str})")
        }
        SchemaChange::ColumnDropped { table, column } => format!("- column {table}.{column}"),
        SchemaChange::ColumnModified {
            table,
            column,
            from_type,
            to_type,
            ..
        } => format!("~ column {table}.{column} ({from_type} -> {to_type})"),
        SchemaChange::IndexAdded { table, index, .. } => format!("+ index {index} on {table}"),
        SchemaChange::IndexDropped { table, index } => format!("- index {index} on {table}"),
        SchemaChange::IndexModified { table, index, .. } => format!("~ index {index} on {table}"),
        SchemaChange::ForeignKeyAdded {
            table, ref_table, ..
        } => format!("+ fk {table} -> {ref_table}"),
        SchemaChange::ForeignKeyDropped {
            table, ref_table, ..
        } => format!("- fk {table} -> {ref_table}"),
        SchemaChange::CheckConstraintAdded { table, expr } => {
            format!("+ check {table} ({expr})")
        }
        SchemaChange::CheckConstraintDropped { table, expr } => {
            format!("- check {table} ({expr})")
        }
        SchemaChange::ViewAdded { view, .. } => format!("+ view {view}"),
        SchemaChange::ViewDropped { view } => format!("- view {view}"),
        SchemaChange::ViewModified { view, .. } => format!("~ view {view}"),
        SchemaChange::TriggerAdded { trigger, table, .. } => {
            format!("+ trigger {trigger} on {table}")
        }
        SchemaChange::TriggerDropped { trigger, table } => {
            format!("- trigger {trigger} on {table}")
        }
        SchemaChange::TriggerModified { trigger, table, .. } => {
            format!("~ trigger {trigger} on {table}")
        }
    }
}

fn describe_row_change(change: &RowChange) -> String {
    match change {
        RowChange::Inserted { pk, values } => {
            let cols = values
                .iter()
                .map(|(k, v)| format!("{k}={}", format_val(v)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("+ pk={} {{{cols}}}", format_pk(pk))
        }
        RowChange::Deleted { pk, values } => {
            let cols = values
                .iter()
                .map(|(k, v)| format!("{k}={}", format_val(v)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("- pk={} {{{cols}}}", format_pk(pk))
        }
        RowChange::Modified { pk, deltas } => {
            let cols = deltas
                .iter()
                .map(|d| {
                    format!(
                        "{}: {} -> {}",
                        d.column,
                        format_val(&d.from),
                        format_val(&d.to)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("~ pk={} {cols}", format_pk(pk))
        }
    }
}

fn format_pk(pk: &[CanonicalValue]) -> String {
    let parts = pk.iter().map(format_val).collect::<Vec<_>>().join(",");
    format!("[{parts}]")
}

fn format_val(val: &CanonicalValue) -> String {
    match val {
        CanonicalValue::Null => "NULL".to_string(),
        CanonicalValue::Bool(b) => b.to_string(),
        CanonicalValue::Int(i) => i.to_string(),
        CanonicalValue::Text(s) => format!("\"{s}\""),
        CanonicalValue::Bytes(b) => format!("0x{}b", b.len()),
    }
}

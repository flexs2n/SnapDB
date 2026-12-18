use crate::{DiffReport, SchemaChange, TableRowDiff};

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
                    ..
                } => {
                    out.push_str(&format!(
                        "  {table}: +{inserted} ~{modified} -{deleted}\n"
                    ));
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
    out.push_str(&format!("### SnapDB Diff: `{}` -> `{}`\n\n", report.base, report.target));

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
    }

    out
}

pub fn format_sql_patch(report: &DiffReport) -> String {
    let mut lines = Vec::new();
    for change in &report.schema_changes {
        match change {
            SchemaChange::TableDropped { table } => {
                lines.push(format!("DROP TABLE \"{table}\";"));
            }
            SchemaChange::ColumnAdded {
                table,
                column,
                sql_type,
                nullable,
            } => {
                let null_clause = if *nullable { "" } else { " NOT NULL" };
                lines.push(format!(
                    "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {sql_type}{null_clause};"
                ));
            }
            SchemaChange::ColumnDropped { table, column } => {
                lines.push(format!(
                    "ALTER TABLE \"{table}\" DROP COLUMN \"{column}\";"
                ));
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
            _ => {}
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
        SchemaChange::TableAdded { table } => format!("+ table {table}"),
        SchemaChange::TableDropped { table } => format!("- table {table}"),
        SchemaChange::ColumnAdded {
            table,
            column,
            sql_type,
            nullable,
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
        SchemaChange::IndexModified { table, index } => format!("~ index {index} on {table}"),
        SchemaChange::ForeignKeyAdded {
            table, ref_table, ..
        } => format!("+ fk {table} -> {ref_table}"),
        SchemaChange::ForeignKeyDropped {
            table, ref_table, ..
        } => format!("- fk {table} -> {ref_table}"),
    }
}

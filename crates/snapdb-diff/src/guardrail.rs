use serde::{Deserialize, Serialize};

use crate::{DiffReport, SchemaChange, TableRowDiff};

#[derive(Debug, Clone, Default)]
pub struct GuardrailPolicy {
    pub fail_on_destructive: bool,
    pub max_deletes: Option<usize>,
    pub fail_on_schema_drift: bool,
}

impl GuardrailPolicy {
    pub fn is_active(&self) -> bool {
        self.fail_on_destructive || self.max_deletes.is_some() || self.fail_on_schema_drift
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardrailViolation {
    pub rule: String,
    pub message: String,
}

pub fn evaluate_guardrails(
    report: &DiffReport,
    policy: &GuardrailPolicy,
) -> Vec<GuardrailViolation> {
    let mut violations = Vec::new();

    if policy.fail_on_schema_drift && !report.schema_changes.is_empty() {
        violations.push(GuardrailViolation {
            rule: "fail_on_schema_drift".to_string(),
            message: format!("detected {} schema change(s)", report.schema_changes.len()),
        });
    }

    if policy.fail_on_destructive {
        for change in &report.schema_changes {
            match change {
                SchemaChange::TableDropped { table } => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!("table '{table}' was dropped"),
                    });
                }
                SchemaChange::ColumnDropped { table, column } => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!("column '{table}.{column}' was dropped"),
                    });
                }
                SchemaChange::ViewDropped { view } => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!("view '{view}' was dropped"),
                    });
                }
                SchemaChange::TriggerDropped { trigger, table } => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!("trigger '{trigger}' on '{table}' was dropped"),
                    });
                }
                SchemaChange::EnumDropped { name } => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!("enum type '{name}' was dropped"),
                    });
                }
                SchemaChange::EnumModified {
                    name,
                    removed_values,
                    ..
                } if !removed_values.is_empty() => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!(
                            "enum type '{name}' removed value(s): {}",
                            removed_values.join(", ")
                        ),
                    });
                }
                SchemaChange::ColumnModified {
                    table,
                    column,
                    from_type,
                    to_type,
                    from_nullable,
                    to_nullable,
                    to_default,
                    ..
                } => {
                    let narrowed_type =
                        from_type != to_type && !is_safe_type_widening(from_type, to_type);
                    let tightened_null = *from_nullable && !*to_nullable && to_default.is_none();
                    if narrowed_type || tightened_null {
                        violations.push(GuardrailViolation {
                            rule: "fail_on_destructive".to_string(),
                            message: format!(
                                "column '{table}.{column}' destructively altered ({from_type} -> {to_type})"
                            ),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(limit) = policy.max_deletes {
        for row_diff in &report.row_summary {
            if let TableRowDiff::Diffed { table, deleted, .. } = row_diff
                && *deleted > limit
            {
                violations.push(GuardrailViolation {
                    rule: "max_deletes".to_string(),
                    message: format!(
                        "table '{table}' deleted {deleted} row(s), exceeding limit {limit}"
                    ),
                });
            }
        }
    }

    violations
}

fn is_safe_type_widening(from: &str, to: &str) -> bool {
    let f = from.trim().to_ascii_uppercase();
    let t = to.trim().to_ascii_uppercase();
    if f == t {
        return true;
    }
    if matches!(
        (f.as_str(), t.as_str()),
        (
            "SMALLINT" | "INT2",
            "INTEGER" | "INT" | "INT4" | "BIGINT" | "INT8"
        ) | ("INTEGER" | "INT" | "INT4", "BIGINT" | "INT8")
            | ("REAL" | "FLOAT4", "DOUBLE PRECISION" | "FLOAT8")
    ) {
        return true;
    }
    if t == "TEXT"
        && (f.starts_with("VARCHAR") || f.starts_with("CHARACTER VARYING") || f.starts_with("CHAR"))
    {
        return true;
    }
    if let (Some(fn_len), Some(tn_len)) = (extract_type_length(&f), extract_type_length(&t))
        && type_base_name(&f) == type_base_name(&t)
        && tn_len >= fn_len
    {
        return true;
    }
    false
}

fn type_base_name(sql_type: &str) -> &str {
    sql_type.split('(').next().unwrap_or(sql_type).trim()
}

fn extract_type_length(sql_type: &str) -> Option<usize> {
    let inner = sql_type.split('(').nth(1)?.split(')').next()?;
    inner.trim().parse::<usize>().ok()
}

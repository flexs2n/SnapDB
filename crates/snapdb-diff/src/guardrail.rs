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
                SchemaChange::ColumnModified {
                    table,
                    column,
                    from_type,
                    to_type,
                    from_nullable,
                    to_nullable,
                } if (from_type != to_type || (*from_nullable && !*to_nullable)) => {
                    violations.push(GuardrailViolation {
                        rule: "fail_on_destructive".to_string(),
                        message: format!(
                            "column '{table}.{column}' altered ({from_type} -> {to_type})"
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    let max_deletes = policy
        .max_deletes
        .or_else(|| policy.fail_on_destructive.then_some(0));

    if let Some(limit) = max_deletes {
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

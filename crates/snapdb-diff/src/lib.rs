pub mod format;
pub mod guardrail;
pub mod row_diff;
pub mod schema_diff;

use serde::{Deserialize, Serialize};
use snapdb_engine::{DatabaseEngine, EngineError, ReadSession};

pub use format::{
    SqlDialect, compact_one_line_summary, format_markdown, format_sql_patch,
    format_sql_patch_for_dialect, format_terminal,
};
pub use guardrail::{GuardrailPolicy, GuardrailViolation, evaluate_guardrails};
pub use row_diff::{
    ColumnDelta, RowChange, RowDiffOptions, TableRowDiff, diff_table_rows,
    diff_table_rows_with_sessions, merge_join_sorted_slices,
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
    let base_session = engine.open_read_session(base_ref).await?;
    let target_session = engine.open_read_session(target_ref).await?;
    let base_schema = base_session.introspect_schema().await?;
    let target_schema = target_session.introspect_schema().await?;
    compute_diff_with_sessions(
        base_session.as_ref(),
        target_session.as_ref(),
        base_label,
        target_label,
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
    if opts.schema_only {
        let mut schema_changes = diff_schema(base_schema, target_schema);
        if let Some(filter) = &opts.table_filter {
            schema_changes.retain(|c| change_table_name(c) == filter.as_str());
        }
        return Ok(DiffReport {
            base: base_label.to_string(),
            target: target_label.to_string(),
            schema_changes,
            row_summary: Vec::new(),
        });
    }

    let base_session = engine.open_read_session(base_ref).await?;
    let target_session = engine.open_read_session(target_ref).await?;
    compute_diff_with_sessions(
        base_session.as_ref(),
        target_session.as_ref(),
        base_label,
        target_label,
        base_schema,
        target_schema,
        opts,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn compute_diff_with_sessions(
    base_session: &dyn ReadSession,
    target_session: &dyn ReadSession,
    base_label: &str,
    target_label: &str,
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
                let table_diff = diff_table_rows_with_sessions(
                    base_session,
                    target_session,
                    base_table,
                    target_table,
                    opts.row_opts,
                )
                .await?;
                row_summary.push(table_diff);
            } else {
                let deleted = base_session.estimate_row_count(name).await?;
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
            let inserted = target_session.estimate_row_count(name).await?;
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
        SchemaChange::EnumAdded { name, .. }
        | SchemaChange::EnumDropped { name }
        | SchemaChange::EnumModified { name, .. } => name.as_str(),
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

    #[test]
    fn diffs_postgres_enums_with_safe_append_and_destructive_removal() {
        let mut base = SchemaIr::empty();
        base.enums.insert(
            "billing_plan".to_string(),
            vec!["free".to_string(), "pro".to_string()],
        );

        let mut appended = base.clone();
        appended.enums.insert(
            "billing_plan".to_string(),
            vec![
                "free".to_string(),
                "pro".to_string(),
                "enterprise".to_string(),
            ],
        );
        let safe_changes = diff_schema(&base, &appended);
        let safe_report = DiffReport {
            base: "base".to_string(),
            target: "target".to_string(),
            schema_changes: safe_changes,
            row_summary: Vec::new(),
        };
        let safe_violations = evaluate_guardrails(
            &safe_report,
            &GuardrailPolicy {
                fail_on_destructive: true,
                max_deletes: None,
                fail_on_schema_drift: false,
            },
        );
        assert!(safe_violations.is_empty());
        let sql = format_sql_patch_for_dialect(&safe_report, SqlDialect::Postgres);
        assert!(sql.contains("ALTER TYPE \"billing_plan\" ADD VALUE 'enterprise';"));

        let mut narrowed = base.clone();
        narrowed
            .enums
            .insert("billing_plan".to_string(), vec!["free".to_string()]);
        let bad_changes = diff_schema(&base, &narrowed);
        let bad_report = DiffReport {
            base: "base".to_string(),
            target: "target".to_string(),
            schema_changes: bad_changes,
            row_summary: Vec::new(),
        };
        let bad_violations = evaluate_guardrails(
            &bad_report,
            &GuardrailPolicy {
                fail_on_destructive: true,
                max_deletes: None,
                fail_on_schema_drift: false,
            },
        );
        assert_eq!(bad_violations.len(), 1);
        assert!(bad_violations[0].message.contains("removed value"));
    }

    #[tokio::test]
    async fn reuses_single_read_session_across_paginated_chunks() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use async_trait::async_trait;
        use snapdb_engine::{
            BranchReceipt, CanonicalRow, CanonicalValue, ConnectionBlocker, SnapshotReceipt,
        };

        struct CountingSession {
            rows: Arc<Vec<CanonicalRow>>,
            schema: SchemaIr,
            chunk_calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl ReadSession for CountingSession {
            async fn introspect_schema(&self) -> Result<SchemaIr, EngineError> {
                Ok(self.schema.clone())
            }

            async fn estimate_row_count(&self, _table: &str) -> Result<usize, EngineError> {
                Ok(self.rows.len())
            }

            async fn fetch_pk_chunk(
                &self,
                _table: &TableIr,
                after_pk: Option<&[CanonicalValue]>,
                limit: usize,
            ) -> Result<Vec<CanonicalRow>, EngineError> {
                self.chunk_calls.fetch_add(1, Ordering::SeqCst);
                let out: Vec<CanonicalRow> = self
                    .rows
                    .iter()
                    .filter(|r| match after_pk {
                        Some(bound) => r.pk.as_slice() > bound,
                        None => true,
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                Ok(out)
            }
        }

        struct CountingEngine {
            base_rows: Arc<Vec<CanonicalRow>>,
            target_rows: Arc<Vec<CanonicalRow>>,
            schema: SchemaIr,
            session_opens: Arc<AtomicUsize>,
            chunk_calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl DatabaseEngine for CountingEngine {
            fn engine_name(&self) -> &'static str {
                "mock"
            }
            fn validate_local_only(&self) -> Result<(), EngineError> {
                Ok(())
            }
            async fn create_snapshot(
                &self,
                _: &str,
                _: &str,
            ) -> Result<SnapshotReceipt, EngineError> {
                unreachable!()
            }
            async fn create_branch(
                &self,
                _: &str,
                _: &str,
                _: &snapdb_cow::FsCapability,
            ) -> Result<BranchReceipt, EngineError> {
                unreachable!()
            }
            async fn active_connections(
                &self,
                _: &str,
            ) -> Result<Vec<ConnectionBlocker>, EngineError> {
                Ok(Vec::new())
            }
            async fn preserve_target(&self, _: &str, _: &str, _: bool) -> Result<(), EngineError> {
                unreachable!()
            }
            async fn swap_from_snapshot(
                &self,
                _: &str,
                _: &str,
                _: &snapdb_cow::FsCapability,
                _: bool,
            ) -> Result<(), EngineError> {
                unreachable!()
            }
            async fn restore_recovery(&self, _: &str, _: &str) -> Result<(), EngineError> {
                unreachable!()
            }
            async fn health_check(&self, _: &str) -> Result<(), EngineError> {
                Ok(())
            }
            async fn drop_storage(&self, _: &str) -> Result<(), EngineError> {
                Ok(())
            }
            async fn introspect_schema(&self, _: &str) -> Result<SchemaIr, EngineError> {
                unreachable!("compute_diff must use ReadSession")
            }
            async fn estimate_row_count(&self, _: &str, _: &str) -> Result<usize, EngineError> {
                unreachable!("compute_diff must use ReadSession")
            }
            async fn fetch_pk_chunk(
                &self,
                _: &str,
                _: &TableIr,
                _: Option<&[CanonicalValue]>,
                _: usize,
            ) -> Result<Vec<CanonicalRow>, EngineError> {
                unreachable!("compute_diff must use ReadSession")
            }
            async fn open_read_session<'a>(
                &'a self,
                target_ref: &str,
            ) -> Result<Box<dyn ReadSession + 'a>, EngineError> {
                self.session_opens.fetch_add(1, Ordering::SeqCst);
                let rows = if target_ref == "base" {
                    Arc::clone(&self.base_rows)
                } else {
                    Arc::clone(&self.target_rows)
                };
                Ok(Box::new(CountingSession {
                    rows,
                    schema: self.schema.clone(),
                    chunk_calls: Arc::clone(&self.chunk_calls),
                }))
            }
        }

        let mut schema = SchemaIr::empty();
        schema.tables.insert(
            "items".to_string(),
            TableIr {
                name: "items".to_string(),
                columns: vec![
                    ColumnIr {
                        name: "id".to_string(),
                        sql_type: "INTEGER".to_string(),
                        nullable: false,
                        default_expr: None,
                    },
                    ColumnIr {
                        name: "val".to_string(),
                        sql_type: "INTEGER".to_string(),
                        nullable: false,
                        default_expr: None,
                    },
                ],
                primary_key: vec!["id".to_string()],
                indexes: BTreeMap::new(),
                foreign_keys: Vec::new(),
                check_constraints: Vec::new(),
            },
        );

        let make_row = |id: i64, val: i64| CanonicalRow {
            pk: vec![CanonicalValue::Int(id)],
            values: BTreeMap::from([
                ("id".to_string(), CanonicalValue::Int(id)),
                ("val".to_string(), CanonicalValue::Int(val)),
            ]),
        };

        let base_rows: Vec<CanonicalRow> = (1..=2_500).map(|i| make_row(i, i)).collect();
        let mut target_rows = base_rows.clone();
        target_rows[1_500] = make_row(1_501, 999_999);
        target_rows.push(make_row(2_501, 2_501));

        let opens = Arc::new(AtomicUsize::new(0));
        let chunks = Arc::new(AtomicUsize::new(0));
        let engine = CountingEngine {
            base_rows: Arc::new(base_rows),
            target_rows: Arc::new(target_rows),
            schema,
            session_opens: Arc::clone(&opens),
            chunk_calls: Arc::clone(&chunks),
        };

        let report = compute_diff(
            &engine,
            "base",
            "target",
            "base",
            "target",
            &DiffOptions::default(),
        )
        .await
        .expect("diff");

        assert_eq!(opens.load(Ordering::SeqCst), 2);
        assert!(chunks.load(Ordering::SeqCst) >= 6);
        assert_eq!(report.row_summary.len(), 1);
        match &report.row_summary[0] {
            TableRowDiff::Diffed {
                inserted,
                modified,
                deleted,
                ..
            } => {
                assert_eq!((*inserted, *modified, *deleted), (1, 1, 0));
            }
            other => panic!("unexpected row diff: {other:?}"),
        }
    }
}

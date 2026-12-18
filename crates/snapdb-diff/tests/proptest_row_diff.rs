use std::collections::BTreeMap;

use proptest::prelude::*;
use snapdb_diff::{
    DiffReport, GuardrailPolicy, SchemaChange, TableRowDiff, diff_schema, evaluate_guardrails,
    merge_join_sorted_slices,
};
use snapdb_engine::{CanonicalRow, CanonicalValue, ColumnIr, SchemaIr, TableIr};

fn build_rows(entries: &BTreeMap<(i64, i64), i64>) -> Vec<CanonicalRow> {
    entries
        .iter()
        .map(|(&(k1, k2), &val)| {
            let mut values = BTreeMap::new();
            values.insert("k1".to_string(), CanonicalValue::Int(k1));
            values.insert("k2".to_string(), CanonicalValue::Int(k2));
            values.insert("v".to_string(), CanonicalValue::Int(val));
            CanonicalRow {
                pk: vec![CanonicalValue::Int(k1), CanonicalValue::Int(k2)],
                values,
            }
        })
        .collect()
}

proptest! {
    #[test]
    fn merge_join_matches_reference_map_diff(
        base_map in prop::collection::btree_map((0i64..40, 0i64..10), -100i64..100, 0..60),
        target_map in prop::collection::btree_map((0i64..40, 0i64..10), -100i64..100, 0..60),
    ) {
        let base_rows = build_rows(&base_map);
        let target_rows = build_rows(&target_map);
        let (ins, upd, del, _) = merge_join_sorted_slices(&base_rows, &target_rows, 0);

        let expected_ins = target_map.keys().filter(|k| !base_map.contains_key(k)).count();
        let expected_del = base_map.keys().filter(|k| !target_map.contains_key(k)).count();
        let expected_upd = base_map
            .iter()
            .filter(|(k, v)| target_map.get(k).is_some_and(|tv| tv != *v))
            .count();

        prop_assert_eq!(ins, expected_ins);
        prop_assert_eq!(upd, expected_upd);
        prop_assert_eq!(del, expected_del);
    }
}

#[test]
fn guardrails_flag_dropped_tables_and_excess_deletes() {
    let mut base = SchemaIr::empty();
    base.tables.insert(
        "users".to_string(),
        TableIr {
            name: "users".to_string(),
            columns: vec![ColumnIr {
                name: "id".to_string(),
                sql_type: "INTEGER".to_string(),
                nullable: false,
                default_expr: None,
            }],
            primary_key: vec!["id".to_string()],
            indexes: BTreeMap::new(),
            foreign_keys: Vec::new(),
            check_constraints: Vec::new(),
        },
    );
    let target = SchemaIr::empty();
    let schema_changes = diff_schema(&base, &target);
    assert!(matches!(
        schema_changes.as_slice(),
        [SchemaChange::TableDropped { table }] if table == "users"
    ));

    let report = DiffReport {
        base: "main".to_string(),
        target: "feat".to_string(),
        schema_changes,
        row_summary: vec![TableRowDiff::Diffed {
            table: "orders".to_string(),
            inserted: 0,
            modified: 0,
            deleted: 5,
            truncated: false,
            sample_changes: Vec::new(),
        }],
    };
    let violations = evaluate_guardrails(
        &report,
        &GuardrailPolicy {
            fail_on_destructive: true,
            max_deletes: Some(2),
            fail_on_schema_drift: false,
        },
    );
    assert_eq!(violations.len(), 2);
}

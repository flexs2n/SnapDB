use proptest::prelude::*;
use rusqlite::Connection;
use snapdb_core::catalog::{BranchRecord, Catalog, now_epoch_ms};
use snapdb_core::rewind::{ensure_no_incomplete_ops, recover_incomplete_ops};
use snapdb_engine_sqlite::SqliteEngine;
use tempfile::tempdir;

fn create_sqlite_file(path: &std::path::Path, val: i64) {
    let conn = Connection::open(path).expect("open");
    conn.execute_batch(&format!(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER); INSERT INTO t VALUES (1, {val});"
    ))
    .expect("seed");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]
    #[test]
    fn every_non_terminal_journal_state_recovers_cleanly(
        status in prop_oneof![
            Just("STARTED"),
            Just("PRESERVING"),
            Just("SWAPPING"),
            Just("VERIFYING"),
        ]
    ) {
        let rt = tokio::runtime::Runtime::new().expect("rt");
        rt.block_on(async {
            let dir = tempdir().expect("tempdir");
            let catalog = Catalog::open(&dir.path().join("meta.db")).expect("catalog");
            let branch_path = dir.path().join("branch.sqlite");
            let recovery_path = dir.path().join("recovery.sqlite");

            create_sqlite_file(&branch_path, 999);
            create_sqlite_file(&recovery_path, 42);

            catalog
                .insert_branch(&BranchRecord {
                    branch_id: "br_test".to_string(),
                    name: "main".to_string(),
                    engine: "sqlite".to_string(),
                    parent_snapshot: None,
                    storage_ref: branch_path.to_string_lossy().into_owned(),
                    cow_method: "fallback_copy".to_string(),
                    is_protected: true,
                    origin: "git_auto".to_string(),
                    created_at: now_epoch_ms(),
                })
                .expect("insert branch");

            catalog
                .begin_op(
                    "op_test",
                    "rewind",
                    "br_test",
                    status,
                    Some(&recovery_path.to_string_lossy()),
                )
                .expect("begin op");

            assert!(ensure_no_incomplete_ops(&catalog).is_err());

            let engine = SqliteEngine::new();
            let recovered = recover_incomplete_ops(&catalog, &engine)
                .await
                .expect("recover");
            assert_eq!(recovered, vec!["op_test".to_string()]);
            assert!(ensure_no_incomplete_ops(&catalog).is_ok());

            let conn = Connection::open(&branch_path).expect("reopen");
            let val: i64 = conn
                .query_row("SELECT v FROM t WHERE id = 1", [], |r| r.get(0))
                .expect("query");
            if matches!(status, "SWAPPING" | "VERIFYING") {
                assert_eq!(val, 42);
            } else {
                assert_eq!(val, 999);
            }
        });
    }
}

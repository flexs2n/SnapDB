use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use serde_json::Value;
use tempfile::tempdir;

fn snapdb_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_snapdb"))
}

fn run_git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git");
    assert!(output.status.success());
}

fn run_snapdb(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(snapdb_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("snapdb")
}

fn setup_repo(seed_sql: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "phase4\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(seed_sql).expect("seed");
    }

    let init = run_snapdb(
        &repo,
        &[
            "init",
            "--source",
            &src_db.to_string_lossy(),
            "--no-hook",
            "--json",
        ],
    );
    assert!(init.status.success());

    let status_out = run_snapdb(&repo, &["status", "--json"]);
    let status_json: Value = serde_json::from_slice(&status_out.stdout).expect("json");
    let branch_db = PathBuf::from(status_json["data"]["storage_ref"].as_str().expect("ref"));
    (dir, repo, branch_db)
}

#[test]
fn collate_nocase_text_pk_diff_has_no_phantom_deletes_and_detects_dropped_trigger() {
    let (_dir, repo, branch_db) = setup_repo(
        "CREATE TABLE tags (id TEXT PRIMARY KEY COLLATE NOCASE, label TEXT);
         INSERT INTO tags VALUES ('a', '1'), ('B', '2'), ('c', '3'), ('D', '4'), ('e', '5');
         CREATE TABLE audit (msg TEXT);
         CREATE TRIGGER trg_tags AFTER INSERT ON tags BEGIN INSERT INTO audit VALUES (NEW.id); END;",
    );

    {
        let conn = Connection::open(&branch_db).expect("open");
        conn.execute_batch(
            "INSERT INTO tags VALUES ('aa', '6');
             DROP TRIGGER trg_tags;",
        )
        .expect("mutate");
    }

    let diff_out = run_snapdb(&repo, &["diff", "--json"]);
    assert!(diff_out.status.success());

    let meta_conn =
        Connection::open(repo.join(".git").join("snapdb").join("meta.db")).expect("meta");
    let cached_count: i64 = meta_conn
        .query_row("SELECT COUNT(*) FROM snapshot_schema_cache", [], |r| {
            r.get(0)
        })
        .expect("count cache");
    assert!(
        cached_count > 0,
        "snapshot_schema_cache must be populated after diff"
    );

    let parsed: Value = serde_json::from_slice(&diff_out.stdout).expect("json");

    let row_summary = parsed["data"]["row_summary"].as_array().expect("rows");
    let tags_row = row_summary
        .iter()
        .find(|r| r["table"].as_str() == Some("tags"))
        .expect("tags row diff");
    assert_eq!(tags_row["inserted"], Value::from(1));
    assert_eq!(tags_row["modified"], Value::from(0));
    assert_eq!(tags_row["deleted"], Value::from(0));

    let schema_changes = parsed["data"]["schema_changes"].as_array().expect("schema");
    assert!(
        schema_changes
            .iter()
            .any(|c| c["kind"].as_str() == Some("trigger_dropped")
                && c["trigger"].as_str() == Some("trg_tags")),
        "expected trigger_dropped in {schema_changes:?}"
    );
}

#[test]
fn diff_sql_emits_create_table_and_row_summary_includes_added_table_rows() {
    let (_dir, repo, branch_db) =
        setup_repo("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);");

    {
        let conn = Connection::open(&branch_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE invoices (id INTEGER PRIMARY KEY, total INTEGER NOT NULL DEFAULT 0);
             INSERT INTO invoices VALUES (1, 100), (2, 250);",
        )
        .expect("mutate");
    }

    let sql_out = run_snapdb(&repo, &["diff", "--sql"]);
    assert!(sql_out.status.success());
    let sql_text = String::from_utf8_lossy(&sql_out.stdout);
    assert!(
        sql_text.contains("CREATE TABLE \"invoices\""),
        "expected CREATE TABLE in --sql output, got: {sql_text}"
    );

    let json_out = run_snapdb(&repo, &["diff", "--json"]);
    assert!(json_out.status.success());
    let parsed: Value = serde_json::from_slice(&json_out.stdout).expect("json");
    let inv_row = parsed["data"]["row_summary"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["table"].as_str() == Some("invoices"))
        .expect("invoices row summary");
    assert_eq!(inv_row["inserted"], Value::from(2));
}

#[test]
fn diff_fail_on_destructive_returns_full_diff_and_exits_6() {
    let (_dir, repo, branch_db) = setup_repo(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO users VALUES (1, 'a');",
    );

    {
        let conn = Connection::open(&branch_db).expect("open");
        conn.execute("DROP TABLE users", []).expect("drop");
    }

    let out = run_snapdb(&repo, &["diff", "--fail-on-destructive", "--json"]);
    assert_eq!(out.status.code(), Some(6));
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(parsed["status"], Value::String("error".to_string()));
    assert!(
        !parsed["data"]["schema_changes"]
            .as_array()
            .expect("schema")
            .is_empty()
    );
    assert!(
        !parsed["error"]["violations"]
            .as_array()
            .expect("violations")
            .is_empty()
    );
}

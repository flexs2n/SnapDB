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

fn run_snapdb_json(cwd: &Path, args: &[&str]) -> Value {
    let output = Command::new(snapdb_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("snapdb");
    assert!(
        output.status.success(),
        "snapdb {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid json")
}

#[test]
fn refresh_base_clears_staleness_and_promote_updates_main_with_backup() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("migrations")).expect("mkdir migrations");
    std::fs::create_dir_all(repo.join("prisma")).expect("mkdir prisma");
    std::fs::write(
        repo.join("migrations/001_init.sql"),
        "CREATE TABLE t(id INT);\n",
    )
    .expect("mig");
    std::fs::write(
        repo.join("prisma/schema.prisma"),
        "datasource db { provider = \"sqlite\" }\n",
    )
    .expect("prisma");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("dev.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO users VALUES (1, 'alice');",
        )
        .expect("seed");
    }

    run_snapdb_json(
        &repo,
        &[
            "init",
            "--no-hook",
            "--source",
            &src_db.to_string_lossy(),
            "--json",
        ],
    );

    let status_initial = run_snapdb_json(&repo, &["status", "--json"]);
    assert_eq!(status_initial["data"]["base_stale"], Value::Bool(false));
    let orms = status_initial["data"]["detected_orms"]
        .as_array()
        .expect("orms");
    assert!(orms.iter().any(|o| o["name"] == "prisma"));
    let main_db = PathBuf::from(status_initial["data"]["storage_ref"].as_str().unwrap());

    std::fs::write(
        repo.join("migrations/002_add_col.sql"),
        "ALTER TABLE users ADD COLUMN role TEXT;\n",
    )
    .expect("mig2");
    let status_stale = run_snapdb_json(&repo, &["status", "--json"]);
    assert_eq!(status_stale["data"]["base_stale"], Value::Bool(true));

    run_snapdb_json(&repo, &["refresh-base", "--from-active", "--json"]);
    let status_fresh = run_snapdb_json(&repo, &["status", "--json"]);
    assert_eq!(status_fresh["data"]["base_stale"], Value::Bool(false));

    let feat = run_snapdb_json(&repo, &["branch", "feat-promote", "--json"]);
    let feat_db = PathBuf::from(feat["data"]["storage_ref"].as_str().unwrap());
    {
        let conn = Connection::open(&feat_db).expect("open feat");
        conn.execute("INSERT INTO users VALUES (2, 'bob')", [])
            .expect("insert bob");
    }

    let promoted = run_snapdb_json(&repo, &["promote", "feat-promote", "--json"]);
    assert_eq!(
        promoted["data"]["target_branch"],
        Value::String("main".to_string())
    );
    assert!(
        promoted["data"]["pre_promote_snapshot_id"]
            .as_str()
            .is_some()
    );

    let main_count: i64 = Connection::open(&main_db)
        .expect("reopen main")
        .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
        .expect("count");
    assert_eq!(main_count, 2);
}

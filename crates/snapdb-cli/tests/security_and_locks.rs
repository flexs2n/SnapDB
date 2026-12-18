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

fn setup_repo(root: &Path) {
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.email", "dev@snapdb.local"]);
    run_git(root, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(root.join("README.md"), "sec test\n").expect("write");
    run_git(root, &["add", "README.md"]);
    run_git(root, &["commit", "-m", "init"]);
}

#[test]
fn refuses_remote_host_with_exit_code_4() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    setup_repo(&repo);

    let out = Command::new(snapdb_bin())
        .args([
            "init",
            "--no-hook",
            "--source",
            "postgres://admin:secret@prod.rds.amazonaws.com:5432/prod_db",
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("init remote");

    assert_eq!(out.status.code(), Some(4));
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        parsed["error"]["code"],
        Value::String("REMOTE_HOST_REFUSED".to_string())
    );
}

#[test]
fn refuses_rewind_on_locked_sqlite_and_non_tty_ui() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    setup_repo(&repo);

    let src_db = repo.join("dev.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t VALUES (1, 'v1');",
        )
        .expect("seed");
    }

    let init = Command::new(snapdb_bin())
        .args([
            "init",
            "--no-hook",
            "--source",
            &src_db.to_string_lossy(),
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success());

    let ui_out = Command::new(snapdb_bin())
        .args(["ui", "--json"])
        .current_dir(&repo)
        .output()
        .expect("ui non-tty");
    assert_eq!(ui_out.status.code(), Some(2));

    let status_out = Command::new(snapdb_bin())
        .args(["status", "--json"])
        .current_dir(&repo)
        .output()
        .expect("status");
    let status_json: Value = serde_json::from_slice(&status_out.stdout).expect("json");
    let branch_db = PathBuf::from(status_json["data"]["storage_ref"].as_str().unwrap());

    let locker = Connection::open(&branch_db).expect("open locker");
    locker
        .execute_batch("BEGIN EXCLUSIVE; UPDATE t SET v = 'locked' WHERE id = 1;")
        .expect("lock");

    let blocked = Command::new(snapdb_bin())
        .args(["rewind", "base", "--json"])
        .current_dir(&repo)
        .output()
        .expect("blocked rewind");
    assert_eq!(blocked.status.code(), Some(3));
    let blocked_json: Value = serde_json::from_slice(&blocked.stdout).expect("json");
    assert_eq!(
        blocked_json["error"]["code"],
        Value::String("ACTIVE_CONNECTIONS_BLOCKING".to_string())
    );
    assert!(
        !blocked_json["error"]["blockers"]
            .as_array()
            .expect("blockers")
            .is_empty()
    );

    locker.execute_batch("ROLLBACK;").expect("unlock");
    drop(locker);

    let ok_rewind = Command::new(snapdb_bin())
        .args(["rewind", "base", "--json"])
        .current_dir(&repo)
        .output()
        .expect("ok rewind");
    assert!(ok_rewind.status.success());

    let proxy_remote = Command::new(snapdb_bin())
        .args(["proxy", "--upstream", "10.0.0.1:5432", "--json"])
        .current_dir(&repo)
        .output()
        .expect("proxy remote");
    assert_eq!(proxy_remote.status.code(), Some(4));
    let proxy_json: Value = serde_json::from_slice(&proxy_remote.stdout).expect("json");
    assert_eq!(
        proxy_json["error"]["code"],
        Value::String("REMOTE_HOST_REFUSED".to_string())
    );
}

#[test]
fn refuses_localhost_guardrail_bypasses_with_exit_code_4() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    setup_repo(&repo);

    let bypass_dsns = [
        "postgres://127.0.0.1:5432/app?host=prod.rds.amazonaws.com",
        "postgres:///app?host=/tmp,prod.rds.amazonaws.com",
        "host=prod.db dbname=app",
    ];

    for dsn in bypass_dsns {
        let out = Command::new(snapdb_bin())
            .args(["init", "--no-hook", "--source", dsn, "--json"])
            .current_dir(&repo)
            .output()
            .expect("init bypass");
        assert_eq!(
            out.status.code(),
            Some(4),
            "expected exit 4 for {dsn}, got {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

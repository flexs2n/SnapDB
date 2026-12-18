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

#[cfg(feature = "failpoints")]
#[test]
fn crash_mid_rewind_blocks_commands_and_recovers_pre_rewind_state() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "crash test\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items VALUES (1, 'original');",
        )
        .expect("seed");
    }

    let init = Command::new(snapdb_bin())
        .args(["init", "--source", &src_db.to_string_lossy(), "--json"])
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success());

    let status_out = Command::new(snapdb_bin())
        .args(["status", "--json"])
        .current_dir(&repo)
        .output()
        .expect("status");
    let parsed: Value = serde_json::from_slice(&status_out.stdout).expect("json");
    let branch_db = PathBuf::from(parsed["data"]["storage_ref"].as_str().expect("ref"));

    {
        let conn = Connection::open(&branch_db).expect("open branch");
        conn.execute("UPDATE items SET name = 'pre-crash' WHERE id = 1", [])
            .expect("update");
    }

    let crashed = Command::new(snapdb_bin())
        .args(["rewind", "base", "--json"])
        .env("SNAPDB_TEST_FAILPOINT", "before_swap_commit")
        .current_dir(&repo)
        .output()
        .expect("crash rewind");
    assert_eq!(crashed.status.code(), Some(99));

    let blocked = Command::new(snapdb_bin())
        .args(["status", "--json"])
        .current_dir(&repo)
        .output()
        .expect("blocked status");
    assert_eq!(blocked.status.code(), Some(5));

    let recovered = Command::new(snapdb_bin())
        .args(["recover", "--json"])
        .current_dir(&repo)
        .output()
        .expect("recover");
    assert!(
        recovered.status.success(),
        "recover failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );

    let after_status = Command::new(snapdb_bin())
        .args(["status", "--verify", "--json"])
        .current_dir(&repo)
        .output()
        .expect("status after recover");
    assert!(after_status.status.success());

    let conn = Connection::open(&branch_db).expect("reopen");
    let name: String = conn
        .query_row("SELECT name FROM items WHERE id = 1", [], |r| r.get(0))
        .expect("query");
    assert_eq!(name, "pre-crash");
}

#[test]
fn recover_preserving_restores_moved_target_without_dropping_it() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "preserving recovery\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items VALUES (1, 'must-survive');",
        )
        .expect("seed");
    }

    let init = Command::new(snapdb_bin())
        .args([
            "init",
            "--source",
            &src_db.to_string_lossy(),
            "--no-hook",
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success());

    let status_out = Command::new(snapdb_bin())
        .args(["status", "--json"])
        .current_dir(&repo)
        .output()
        .expect("status");
    let parsed: Value = serde_json::from_slice(&status_out.stdout).expect("json");
    let branch_id = parsed["data"]["branch_id"].as_str().expect("branch_id");
    let branch_db = PathBuf::from(parsed["data"]["storage_ref"].as_str().expect("ref"));

    let recovery_dir = repo
        .join(".git")
        .join("snapdb")
        .join("recovery")
        .join("pre_rewind_op_test");
    std::fs::create_dir_all(&recovery_dir).expect("mkdir recovery");
    let recovery_db = recovery_dir.join("db.sqlite");
    std::fs::rename(&branch_db, &recovery_db).expect("simulate move-based preserve");

    let meta_db = repo.join(".git").join("snapdb").join("meta.db");
    {
        let conn = Connection::open(&meta_db).expect("open meta");
        conn.execute(
            "INSERT INTO op_journal (op_id, op_type, target_id, status, recovery_ref, error_message, started_at, updated_at)
             VALUES ('op_test', 'rewind', ?1, 'PRESERVING', ?2, NULL, 1, 1)",
            rusqlite::params![branch_id, recovery_db.to_string_lossy().as_ref()],
        )
        .expect("insert op");
    }

    let recovered = Command::new(snapdb_bin())
        .args(["recover", "--json"])
        .current_dir(&repo)
        .output()
        .expect("recover");
    assert!(
        recovered.status.success(),
        "recover failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );

    assert!(
        branch_db.exists(),
        "target db must be restored from recovery_ref"
    );
    let conn = Connection::open(&branch_db).expect("reopen");
    let name: String = conn
        .query_row("SELECT name FROM items WHERE id = 1", [], |r| r.get(0))
        .expect("query");
    assert_eq!(name, "must-survive");
}

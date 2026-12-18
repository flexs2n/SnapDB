use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
        .expect("git exec");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_snapdb(cwd: &Path, args: &[&str]) -> Output {
    Command::new(snapdb_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("snapdb exec")
}

fn setup_git_repo_with_sqlite(root: &Path) -> PathBuf {
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.email", "dev@snapdb.local"]);
    run_git(root, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(root.join("README.md"), "test repo\n").expect("write readme");
    run_git(root, &["add", "README.md"]);
    run_git(root, &["commit", "-m", "initial"]);

    let db_path = root.join("dev.sqlite");
    let conn = Connection::open(&db_path).expect("open sqlite");
    conn.execute_batch(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);
         INSERT INTO users VALUES (1, 'alice@example.com'), (2, 'bob@example.com');",
    )
    .expect("seed sqlite");
    db_path
}

fn active_db_path(wt: &Path) -> PathBuf {
    let out = run_snapdb(wt, &["status", "--json"]);
    assert!(
        out.status.success(),
        "status failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    PathBuf::from(parsed["data"]["storage_ref"].as_str().expect("storage_ref"))
}

#[test]
fn three_worktree_isolation_diff_guardrails_and_rewind() {
    let workspace = tempdir().expect("tempdir");
    let main_repo = workspace.path().join("repo");
    std::fs::create_dir_all(&main_repo).expect("mkdir");
    let src_db = setup_git_repo_with_sqlite(&main_repo);

    let init_out = run_snapdb(
        &main_repo,
        &[
            "init",
            "--source",
            &src_db.to_string_lossy(),
            "--env-file",
            ".env.local",
            "--agent",
            "--json",
        ],
    );
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(main_repo.join("AGENTS.md").exists());
    assert!(main_repo.join(".env.local").exists());
    assert!(main_repo.join(".env.snapdb").exists());

    let wt_a = workspace.path().join("wt-a");
    let wt_b = workspace.path().join("wt-b");
    let wt_c = workspace.path().join("wt-c");
    run_git(
        &main_repo,
        &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
    );
    run_git(
        &main_repo,
        &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
    );
    run_git(
        &main_repo,
        &["worktree", "add", "-b", "feat/c", wt_c.to_str().unwrap()],
    );

    let db_a = active_db_path(&wt_a);
    let db_b = active_db_path(&wt_b);
    let db_c = active_db_path(&wt_c);
    assert_ne!(db_a, db_b);
    assert_ne!(db_b, db_c);
    assert_ne!(db_a, db_c);

    let snap_out = run_snapdb(&wt_a, &["snapshot", "pre-migration", "--json"]);
    assert!(snap_out.status.success());

    {
        let conn_a = Connection::open(&db_a).expect("open a");
        conn_a
            .execute_batch("DROP TABLE users;")
            .expect("drop users");
    }

    let diff_fail = run_snapdb(&wt_a, &["diff", "--fail-on-destructive", "--json"]);
    assert_eq!(diff_fail.status.code(), Some(6));

    for other_db in [&db_b, &db_c] {
        let conn = Connection::open(other_db).expect("open other");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
            .expect("users intact");
        assert_eq!(count, 2);
    }

    let rewind_out = run_snapdb(&wt_a, &["rewind", "pre-migration", "--json"]);
    assert!(
        rewind_out.status.success(),
        "rewind failed: {}",
        String::from_utf8_lossy(&rewind_out.stderr)
    );

    let restored_count: i64 = Connection::open(&db_a)
        .expect("reopen a")
        .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
        .expect("restored");
    assert_eq!(restored_count, 2);

    let log_out = run_snapdb(&wt_a, &["log", "--json"]);
    assert!(log_out.status.success());

    let doc_out = run_snapdb(&wt_a, &["doctor", "--fix", "--json"]);
    assert!(doc_out.status.success());
}

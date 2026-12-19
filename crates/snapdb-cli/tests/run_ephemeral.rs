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

#[test]
fn ephemeral_run_and_auto_rewind_protect_active_branch() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "run test\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("dev.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER);
             INSERT INTO accounts VALUES (1, 100);",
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

    #[cfg(windows)]
    let (ok_cmd, fail_cmd) = (["cmd", "/c", "exit 0"], ["cmd", "/c", "exit 1"]);
    #[cfg(not(windows))]
    let (ok_cmd, fail_cmd) = (["sh", "-c", "exit 0"], ["sh", "-c", "exit 1"]);

    let mut eph_args = vec!["run", "--ephemeral", "--json", "--"];
    eph_args.extend_from_slice(&ok_cmd);
    let eph = Command::new(snapdb_bin())
        .args(&eph_args)
        .current_dir(&repo)
        .output()
        .expect("ephemeral run");
    assert!(
        eph.status.success(),
        "ephemeral failed: {}",
        String::from_utf8_lossy(&eph.stderr)
    );
    let parsed: Value = serde_json::from_slice(&eph.stdout).expect("json");
    assert_eq!(parsed["data"]["ephemeral"], Value::Bool(true));

    let mut rw_args = vec!["run", "--auto-rewind", "--json", "--"];
    rw_args.extend_from_slice(&fail_cmd);
    let auto_rw = Command::new(snapdb_bin())
        .args(&rw_args)
        .current_dir(&repo)
        .output()
        .expect("auto rewind run");
    assert_eq!(auto_rw.status.code(), Some(1));
    let rw_parsed: Value = serde_json::from_slice(&auto_rw.stdout).expect("json");
    assert_eq!(rw_parsed["data"]["rewound"], Value::Bool(true));
}

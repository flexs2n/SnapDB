use std::collections::HashSet;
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
fn ci_run_mints_isolated_worker_branches_and_cleans_up() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "ci test\n").expect("write");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("ci.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY);
             INSERT INTO jobs VALUES (1);",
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
    let shell_args = ["cmd", "/c", "exit 0"];
    #[cfg(not(windows))]
    let shell_args = ["sh", "-c", "exit 0"];

    let mut args = vec!["ci", "run", "--workers", "4", "--json", "--"];
    args.extend_from_slice(&shell_args);

    let ci_out = Command::new(snapdb_bin())
        .args(&args)
        .current_dir(&repo)
        .output()
        .expect("ci run");
    assert!(
        ci_out.status.success(),
        "ci run failed: {}",
        String::from_utf8_lossy(&ci_out.stderr)
    );

    let parsed: Value = serde_json::from_slice(&ci_out.stdout).expect("json");
    assert_eq!(parsed["data"]["workers"], Value::from(4));
    assert_eq!(parsed["data"]["all_passed"], Value::Bool(true));

    let outcomes = parsed["data"]["outcomes"].as_array().expect("outcomes");
    assert_eq!(outcomes.len(), 4);

    let mut refs = HashSet::new();
    for outcome in outcomes {
        let storage_ref = outcome["storage_ref"].as_str().expect("storage_ref");
        refs.insert(storage_ref.to_string());
        assert!(!Path::new(storage_ref).exists());
    }
    assert_eq!(refs.len(), 4);
}

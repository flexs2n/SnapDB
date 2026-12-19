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
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_snapdb(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(snapdb_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("snapdb")
}

fn setup_repo_with_sqlite() -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "phase1\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e');",
        )
        .expect("seed");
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
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    (dir, repo)
}

fn active_db_path(repo: &Path) -> PathBuf {
    let out = run_snapdb(repo, &["status", "--json"]);
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    PathBuf::from(parsed["data"]["storage_ref"].as_str().expect("storage_ref"))
}

fn count_items(db: &Path) -> i64 {
    let conn = Connection::open(db).expect("open");
    conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .expect("count")
}

#[test]
fn cross_branch_snapshot_labels_are_isolated() {
    let (_dir, repo) = setup_repo_with_sqlite();

    assert!(
        run_snapdb(&repo, &["branch", "feat-a", "--json"])
            .status
            .success()
    );
    assert!(
        run_snapdb(&repo, &["snapshot", "checkpoint", "--json"])
            .status
            .success()
    );

    assert!(
        run_snapdb(&repo, &["branch", "feat-b", "--json"])
            .status
            .success()
    );
    let db_b = active_db_path(&repo);
    {
        let conn = Connection::open(&db_b).expect("open b");
        conn.execute("DELETE FROM items", []).expect("delete all");
    }
    assert_eq!(count_items(&db_b), 0);
    assert!(
        run_snapdb(&repo, &["snapshot", "checkpoint", "--json"])
            .status
            .success()
    );

    assert!(
        run_snapdb(&repo, &["switch", "feat-a", "--json"])
            .status
            .success()
    );
    let db_a = active_db_path(&repo);
    {
        let conn = Connection::open(&db_a).expect("open a");
        conn.execute("DELETE FROM items WHERE id = 1", [])
            .expect("delete one");
    }
    assert_eq!(count_items(&db_a), 4);

    let rewind = run_snapdb(&repo, &["rewind", "checkpoint", "--json"]);
    assert!(
        rewind.status.success(),
        "rewind failed: {}",
        String::from_utf8_lossy(&rewind.stderr)
    );
    assert_eq!(count_items(&db_a), 5);
}

#[test]
fn gc_and_prune_preserve_live_git_branches_and_explicit_deletes_work() {
    let (_dir, repo) = setup_repo_with_sqlite();

    run_git(&repo, &["checkout", "-b", "feat/billing"]);
    assert!(
        run_snapdb(&repo, &["branch", "feat/billing", "--json"])
            .status
            .success()
    );
    let billing_db = active_db_path(&repo);
    {
        let conn = Connection::open(&billing_db).expect("open");
        conn.execute("INSERT INTO items VALUES (99, 'billing')", [])
            .expect("insert");
    }
    let snap_out = run_snapdb(&repo, &["snapshot", "billing-snap", "--json"]);
    assert!(snap_out.status.success());
    let snap_json: Value = serde_json::from_slice(&snap_out.stdout).expect("json");
    let snap_id = snap_json["data"]["snapshot_id"]
        .as_str()
        .expect("id")
        .to_string();

    run_git(&repo, &["checkout", "main"]);
    assert!(
        run_snapdb(&repo, &["switch", "main", "--json"])
            .status
            .success()
    );

    let gc_out = run_snapdb(&repo, &["gc", "--json"]);
    assert!(gc_out.status.success());
    let gc_json: Value = serde_json::from_slice(&gc_out.stdout).expect("json");
    assert_eq!(
        gc_json["data"]["removed_branches"]
            .as_array()
            .expect("arr")
            .len(),
        0
    );

    let prune_out = run_snapdb(&repo, &["prune", "--json"]);
    assert!(prune_out.status.success());
    let prune_json: Value = serde_json::from_slice(&prune_out.stdout).expect("json");
    assert_eq!(
        prune_json["data"]["removed_branches"]
            .as_array()
            .expect("arr")
            .len(),
        0
    );

    assert!(
        run_snapdb(&repo, &["switch", "feat/billing", "--json"])
            .status
            .success()
    );
    assert_eq!(count_items(&billing_db), 6);

    assert!(
        run_snapdb(&repo, &["snapshot", "delete", &snap_id, "--json"])
            .status
            .success()
    );
    assert!(
        run_snapdb(&repo, &["switch", "main", "--json"])
            .status
            .success()
    );
    assert!(
        run_snapdb(&repo, &["branch", "delete", "feat/billing", "--json"])
            .status
            .success()
    );
}

#[test]
fn slash_and_dash_branch_names_do_not_collide_and_duplicates_error() {
    let (_dir, repo) = setup_repo_with_sqlite();

    assert!(
        run_snapdb(&repo, &["branch", "feat/billing", "--json"])
            .status
            .success()
    );
    assert!(
        run_snapdb(&repo, &["branch", "feat-billing", "--json"])
            .status
            .success()
    );

    let dup = run_snapdb(&repo, &["branch", "feat/billing", "--json"]);
    assert_eq!(dup.status.code(), Some(2));

    assert!(
        run_snapdb(&repo, &["switch", "main", "--json"])
            .status
            .success()
    );
    let prune_default = run_snapdb(&repo, &["prune", "--json"]);
    assert!(prune_default.status.success());
    let pd_json: Value = serde_json::from_slice(&prune_default.stdout).expect("json");
    assert_eq!(
        pd_json["data"]["removed_branches"]
            .as_array()
            .expect("arr")
            .len(),
        0
    );

    let prune_all = run_snapdb(&repo, &["prune", "--all", "--json"]);
    assert!(prune_all.status.success());
    let pa_json: Value = serde_json::from_slice(&prune_all.stdout).expect("json");
    assert_eq!(
        pa_json["data"]["removed_branches"]
            .as_array()
            .expect("arr")
            .len(),
        2
    );

    let env_ps = run_snapdb(&repo, &["env", "--format", "powershell"]);
    assert!(env_ps.status.success());
    assert!(String::from_utf8_lossy(&env_ps.stdout).starts_with("$env:"));
}

#[test]
fn double_init_fails_cleanly_without_corrupting_catalog() {
    let (_dir, repo) = setup_repo_with_sqlite();
    let src_db = repo.join("app.sqlite");

    let second = run_snapdb(
        &repo,
        &[
            "init",
            "--source",
            &src_db.to_string_lossy(),
            "--no-hook",
            "--json",
        ],
    );
    assert_eq!(second.status.code(), Some(2));

    let status = run_snapdb(&repo, &["status", "--verify", "--json"]);
    assert!(status.status.success());
}

#[test]
fn failed_init_rolls_back_cleanly_and_gc_sweeps_orphaned_ephemeral_dirs() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "rollback test\n").expect("write");
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "init"]);

    let failed = run_snapdb(
        &repo,
        &["init", "--source", "missing.sqlite", "--no-hook", "--json"],
    );
    assert!(!failed.status.success());
    assert!(
        !repo.join(".git").join("snapdb").exists(),
        "failed init must clean up .git/snapdb"
    );

    let src_db = repo.join("valid.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .expect("seed");
    }

    let retry = run_snapdb(
        &repo,
        &[
            "init",
            "--source",
            &src_db.to_string_lossy(),
            "--no-hook",
            "--json",
        ],
    );
    assert!(
        retry.status.success(),
        "retry init failed: {}",
        String::from_utf8_lossy(&retry.stdout)
    );

    let orphan = repo
        .join(".git")
        .join("snapdb")
        .join("branches")
        .join("eph_br_leaked");
    std::fs::create_dir_all(&orphan).expect("mkdir orphan");
    std::fs::write(orphan.join("db.sqlite"), b"orphan").expect("write orphan");

    let ro_snap_dir = repo
        .join(".git")
        .join("snapdb")
        .join("snapshots")
        .join("eph_snap_readonly");
    std::fs::create_dir_all(&ro_snap_dir).expect("mkdir ro snap");
    let ro_file = ro_snap_dir.join("db.sqlite");
    std::fs::write(&ro_file, b"readonly orphan").expect("write ro");
    let mut perms = std::fs::metadata(&ro_file).expect("meta").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&ro_file, perms).expect("set readonly");

    assert!(run_snapdb(&repo, &["gc", "--json"]).status.success());
    assert!(!orphan.exists(), "gc must sweep orphaned eph_* branch dirs");
    assert!(
        !ro_snap_dir.exists(),
        "gc must sweep read-only orphaned eph_* snapshot dirs"
    );
}

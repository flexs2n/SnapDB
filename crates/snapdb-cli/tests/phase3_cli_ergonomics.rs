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

fn init_git_repo(repo: &Path) {
    std::fs::create_dir_all(repo).expect("mkdir");
    run_git(repo, &["init", "-b", "main"]);
    run_git(repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "phase3\n").expect("write");
    run_git(repo, &["add", "README.md"]);
    run_git(repo, &["commit", "-m", "init"]);
}

#[test]
fn run_json_isolates_child_stdout_into_valid_json_envelope() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);")
            .expect("seed");
    }

    assert!(
        run_snapdb(
            &repo,
            &[
                "init",
                "--source",
                &src_db.to_string_lossy(),
                "--no-hook",
                "--json"
            ]
        )
        .status
        .success()
    );

    #[cfg(windows)]
    let out = run_snapdb(
        &repo,
        &[
            "run",
            "--ephemeral",
            "--json",
            "--",
            "cmd",
            "/c",
            "echo migration running...",
        ],
    );
    #[cfg(not(windows))]
    let out = run_snapdb(
        &repo,
        &[
            "run",
            "--ephemeral",
            "--json",
            "--",
            "sh",
            "-c",
            "echo migration running...",
        ],
    );

    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("stdout must be valid JSON");
    assert_eq!(parsed["status"], Value::String("ok".to_string()));
    assert!(
        parsed["data"]["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains("migration running...")
    );
}

#[test]
fn run_fail_on_destructive_works_without_ephemeral_or_auto_rewind() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO users VALUES (1, 'alice');",
        )
        .expect("seed");
    }

    assert!(
        run_snapdb(
            &repo,
            &[
                "init",
                "--source",
                &src_db.to_string_lossy(),
                "--no-hook",
                "--json"
            ]
        )
        .status
        .success()
    );

    let status_out = run_snapdb(&repo, &["status", "--json"]);
    let status_json: Value = serde_json::from_slice(&status_out.stdout).expect("json");
    let branch_db = status_json["data"]["storage_ref"]
        .as_str()
        .expect("ref")
        .to_string();

    let py_or_script = format!(
        "import sqlite3; c=sqlite3.connect(r'{branch_db}'); c.execute('DROP TABLE users'); c.commit()"
    );
    let drop_res = if Command::new("python").arg("--version").output().is_ok() {
        run_snapdb(
            &repo,
            &[
                "run",
                "--fail-on-destructive",
                "--json",
                "--",
                "python",
                "-c",
                &py_or_script,
            ],
        )
    } else {
        let helper = repo.join("drop.ps1");
        std::fs::write(&helper, "").expect("write");
        let _ = helper;
        return;
    };

    assert_eq!(
        drop_res.status.code(),
        Some(6),
        "expected exit code 6, stdout={}",
        String::from_utf8_lossy(&drop_res.stdout)
    );
}

#[test]
fn prisma_sqlite_autodetect_preserves_file_scheme_without_verbatim_prefix() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let prisma_dir = repo.join("prisma");
    std::fs::create_dir_all(&prisma_dir).expect("mkdir prisma");
    let dev_db = prisma_dir.join("dev.db");
    {
        let conn = Connection::open(&dev_db).expect("open");
        conn.execute_batch("CREATE TABLE posts (id INTEGER PRIMARY KEY);")
            .expect("seed");
    }
    std::fs::write(
        prisma_dir.join("schema.prisma"),
        "datasource db {\n  provider = \"sqlite\"\n  url = \"file:./dev.db\"\n}\n",
    )
    .expect("schema");

    let init = run_snapdb(&repo, &["init", "--no-hook", "--json"]);
    assert!(
        init.status.success(),
        "prisma init failed: {}",
        String::from_utf8_lossy(&init.stdout)
    );

    let env_snapdb = std::fs::read_to_string(repo.join(".env.snapdb")).expect("read .env.snapdb");
    assert!(
        env_snapdb.contains("DATABASE_URL=file:"),
        "expected file: scheme, got: {env_snapdb}"
    );
    assert!(
        !env_snapdb.contains(r"\\?\"),
        "must not contain Windows verbatim prefix, got: {env_snapdb}"
    );
}

#[test]
fn cli_help_status_verify_and_doctor_exit_code() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let help = run_snapdb(&repo, &["--help"]);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Initialize SnapDB"));
    assert!(help_text.contains("Compare schema and row deltas"));

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .expect("seed");
    }
    assert!(
        run_snapdb(
            &repo,
            &[
                "init",
                "--source",
                &src_db.to_string_lossy(),
                "--no-hook",
                "--json"
            ]
        )
        .status
        .success()
    );

    let status_text = run_snapdb(&repo, &["status", "--verify"]);
    assert!(status_text.status.success());
    assert!(
        String::from_utf8_lossy(&status_text.stdout).contains("healthy=true"),
        "expected healthy=true in status --verify output"
    );

    let status_json: Value =
        serde_json::from_slice(&run_snapdb(&repo, &["status", "--json"]).stdout).expect("json");
    let branch_db = PathBuf::from(status_json["data"]["storage_ref"].as_str().expect("ref"));
    std::fs::remove_file(&branch_db).expect("delete active db");

    let doc = run_snapdb(&repo, &["doctor"]);
    assert_eq!(doc.status.code(), Some(1));
}

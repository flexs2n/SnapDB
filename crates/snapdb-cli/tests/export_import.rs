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
fn export_anonymizes_and_import_verifies_checksum() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "export test\n").expect("write");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("app.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, api_token TEXT);
             CREATE TABLE secrets (id INTEGER PRIMARY KEY, val TEXT);
             INSERT INTO users VALUES (1, 'real.person@company.com', 'sk-secretkey1234567890123456');
             INSERT INTO secrets VALUES (1, 'top-secret');",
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

    let bundle_path = dir.path().join("bug.snap");
    let refused = Command::new(snapdb_bin())
        .args([
            "export",
            "--output",
            &bundle_path.to_string_lossy(),
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("refused export");
    assert_eq!(refused.status.code(), Some(2));

    let policy_path = repo.join("snapdb.anonymize.yaml");
    std::fs::write(
        &policy_path,
        "salt: test-salt\ntables:\n  users:\n    columns:\n      email: faker_email\n      api_token: hash_blake3_salted\n  secrets:\n    drop: true\n",
    )
    .expect("write policy");

    let exported = Command::new(snapdb_bin())
        .args([
            "export",
            "--output",
            &bundle_path.to_string_lossy(),
            "--policy",
            &policy_path.to_string_lossy(),
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("export");
    assert!(
        exported.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    assert!(bundle_path.exists());

    let imported = Command::new(snapdb_bin())
        .args([
            "import",
            &bundle_path.to_string_lossy(),
            "--branch",
            "repro-bug",
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("import");
    assert!(
        imported.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&imported.stderr)
    );

    let parsed: Value = serde_json::from_slice(&imported.stdout).expect("json");
    let repro_db = PathBuf::from(
        parsed["data"]["branch"]["storage_ref"]
            .as_str()
            .expect("storage_ref"),
    );

    let conn = Connection::open(&repro_db).expect("open repro");
    let (email, token): (String, String) = conn
        .query_row("SELECT email, api_token FROM users WHERE id = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("query users");
    assert!(email.ends_with("@example.invalid"));
    assert_ne!(email, "real.person@company.com");
    assert!(!token.starts_with("sk-"));

    let secrets_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'secrets'",
            [],
            |r| r.get(0),
        )
        .expect("check secrets");
    assert_eq!(secrets_exists, 0);

    let mut tampered = std::fs::read(&bundle_path).expect("read bundle");
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    let tampered_path = dir.path().join("tampered.snap");
    std::fs::write(&tampered_path, tampered).expect("write tampered");

    let bad_import = Command::new(snapdb_bin())
        .args([
            "import",
            &tampered_path.to_string_lossy(),
            "--branch",
            "should-fail",
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("tampered import");
    assert!(!bad_import.status.success());

    let switch_main = Command::new(snapdb_bin())
        .args(["switch", "main", "--json"])
        .current_dir(&repo)
        .output()
        .expect("switch main");
    assert!(switch_main.status.success());

    let incomplete_policy = repo.join("incomplete.yaml");
    std::fs::write(
        &incomplete_policy,
        "salt: s\ntables:\n  secrets:\n    drop: true\n",
    )
    .expect("write incomplete policy");

    let leaked_export = Command::new(snapdb_bin())
        .args([
            "export",
            "--output",
            &dir.path().join("leak.snap").to_string_lossy(),
            "--policy",
            &incomplete_policy.to_string_lossy(),
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("leaked export");
    assert!(!leaked_export.status.success());
}

use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use tempfile::tempdir;

fn snapdb_bin() -> &'static str {
    env!("CARGO_BIN_EXE_snapdb")
}

fn init_git_repo(dir: &Path) {
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@local"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(out.status.success(), "{:?}", out);
    }
}

fn seed_sqlite(path: &Path) {
    let conn = Connection::open(path).expect("open");
    conn.execute_batch(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL);
         INSERT INTO users VALUES (1, 'alice@example.com');",
    )
    .expect("seed");
}

#[test]
fn team_manifest_and_encrypted_bundle_round_trip() {
    let dir = tempdir().expect("tempdir");
    init_git_repo(dir.path());
    let db_path = dir.path().join("dev.sqlite");
    seed_sqlite(&db_path);

    let seed_script = if cfg!(windows) {
        r#"seed_cmd = ["cmd", "/c", "echo seeded"]"#
    } else {
        r#"seed_cmd = ["sh", "-c", "echo seeded"]"#
    };
    fs::write(
        dir.path().join(".snapdb.toml"),
        format!(
            "engine = \"sqlite\"\nenv_file = \".env.team\"\nmax_diff_rows = 25000\n{seed_script}\n"
        ),
    )
    .expect("write manifest");
    fs::write(dir.path().join("README.md"), "# test\n").expect("readme");
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status()
        .expect("add");
    Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir.path())
        .status()
        .expect("commit");

    let init_out = Command::new(snapdb_bin())
        .args(["init", "--source", "dev.sqlite", "--no-hook"])
        .current_dir(dir.path())
        .output()
        .expect("init");
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(
        dir.path().join(".env.team").exists(),
        "expected .env.team synced from .snapdb.toml"
    );

    let reseed_out = Command::new(snapdb_bin())
        .args(["refresh-base", "--reseed", "--json"])
        .current_dir(dir.path())
        .output()
        .expect("refresh-base --reseed");
    assert!(
        reseed_out.status.success(),
        "reseed failed: {}",
        String::from_utf8_lossy(&reseed_out.stderr)
    );

    let policy_path = dir.path().join("policy.yaml");
    fs::write(
        &policy_path,
        "tables:\n  users:\n    columns:\n      email: faker_email\n",
    )
    .expect("policy");
    let bundle_path = dir.path().join("repro.snap");

    let exp_out = Command::new(snapdb_bin())
        .args([
            "export",
            "--output",
            &bundle_path.to_string_lossy(),
            "--policy",
            &policy_path.to_string_lossy(),
            "--encrypt",
            "--passphrase-env",
            "TEST_SNAP_KEY",
            "--json",
        ])
        .env("TEST_SNAP_KEY", "s3cr3t-team-passphrase")
        .current_dir(dir.path())
        .output()
        .expect("export");
    assert!(
        exp_out.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let exp_json: serde_json::Value = serde_json::from_slice(&exp_out.stdout).expect("export json");
    assert_eq!(exp_json["data"]["manifest"]["encrypted"], true);
    assert_eq!(exp_json["data"]["manifest"]["anonymized"], true);

    let imp_fail = Command::new(snapdb_bin())
        .args([
            "import",
            &bundle_path.to_string_lossy(),
            "--branch",
            "bug-no-pass",
        ])
        .env_remove("SNAPDB_BUNDLE_PASSPHRASE")
        .current_dir(dir.path())
        .output()
        .expect("import fail");
    assert!(!imp_fail.status.success());

    let imp_ok = Command::new(snapdb_bin())
        .args([
            "import",
            &bundle_path.to_string_lossy(),
            "--branch",
            "bug-123",
            "--passphrase-env",
            "TEST_SNAP_KEY",
            "--json",
        ])
        .env("TEST_SNAP_KEY", "s3cr3t-team-passphrase")
        .current_dir(dir.path())
        .output()
        .expect("import ok");
    assert!(
        imp_ok.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&imp_ok.stderr)
    );
}

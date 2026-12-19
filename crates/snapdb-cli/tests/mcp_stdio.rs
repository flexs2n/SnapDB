use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rusqlite::Connection;
use serde_json::{Value, json};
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

fn send_mcp_requests(repo: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(snapdb_bin())
        .args(["mcp", "--repo", &repo.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn snapdb mcp");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for req in requests {
            writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).expect("write req");
        }
    }

    let output = child.wait_with_output().expect("wait mcp");
    assert!(
        output.status.success(),
        "mcp stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid json-rpc response"))
        .collect()
}

#[test]
fn mcp_stdio_server_handles_tools_and_resources_end_to_end() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "dev@snapdb.local"]);
    run_git(&repo, &["config", "user.name", "SnapDB Test"]);
    std::fs::write(repo.join("README.md"), "mcp test\n").expect("write");
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "init"]);

    let src_db = repo.join("dev.sqlite");
    {
        let conn = Connection::open(&src_db).expect("open");
        conn.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO notes VALUES (1, 'hello');",
        )
        .expect("seed");
    }

    let init = Command::new(snapdb_bin())
        .args([
            "init",
            "--no-hook",
            "--agent",
            "--source",
            &src_db.to_string_lossy(),
            "--json",
        ])
        .current_dir(&repo)
        .output()
        .expect("init");
    assert!(init.status.success());
    assert!(repo.join(".mcp.json").exists());

    let responses = send_mcp_requests(
        &repo,
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "snapdb_status", "arguments": { "verify": true } } }),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "snapdb_snapshot_create", "arguments": { "label": "pre-agent-edit" } } }),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "resources/list" }),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "resources/read", "params": { "uri": "snapdb://schema/current" } }),
        ],
    );

    assert_eq!(responses.len(), 6);
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(
        responses[0]["result"]["serverInfo"]["name"],
        json!("snapdb")
    );

    let tools = responses[1]["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 10);

    let status_text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .expect("status text");
    let status_val: Value = serde_json::from_str(status_text).expect("status json");
    assert_eq!(status_val["healthy"], Value::Bool(true));

    let snap_text = responses[3]["result"]["content"][0]["text"]
        .as_str()
        .expect("snap text");
    let snap_val: Value = serde_json::from_str(snap_text).expect("snap json");
    assert_eq!(snap_val["kind"], json!("auto_agent"));

    let resources = responses[4]["result"]["resources"]
        .as_array()
        .expect("resources");
    assert_eq!(resources.len(), 3);

    let schema_text = responses[5]["result"]["contents"][0]["text"]
        .as_str()
        .expect("schema text");
    let schema_val: Value = serde_json::from_str(schema_text).expect("schema json");
    assert!(schema_val["tables"]["notes"].is_object());
}

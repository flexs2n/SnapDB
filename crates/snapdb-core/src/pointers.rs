use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;

use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::git::strip_fenced_block;

const ENV_START: &str = "# >>> snapdb >>>";
const ENV_END: &str = "# <<< snapdb <<<";
const AGENT_START: &str = "<!-- >>> snapdb-agent >>> -->";
const AGENT_END: &str = "<!-- <<< snapdb-agent <<< -->";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivePointer {
    pub worktree_id: String,
    pub db_branch: String,
    pub branch_id: String,
    pub engine: String,
    pub storage_ref: String,
    pub updated_at: i64,
}

pub fn active_pointer_path(snapdb_dir: &Path, worktree_id: &str) -> PathBuf {
    snapdb_dir
        .join("worktrees")
        .join(worktree_id)
        .join("active.json")
}

pub fn write_active_pointer(
    snapdb_dir: &Path,
    pointer: &ActivePointer,
) -> Result<PathBuf, CoreError> {
    let path = active_pointer_path(snapdb_dir, &pointer.worktree_id);
    let json = serde_json::to_string_pretty(pointer)
        .map_err(|e| CoreError::Usage(format!("failed to serialize active.json: {e}")))?;
    atomic_write(&path, json.as_bytes())?;
    Ok(path)
}

pub fn write_worktree_env_files(
    worktree_root: &Path,
    env_var_name: &str,
    env_value: &str,
    managed_env_file: Option<&str>,
) -> Result<(), CoreError> {
    let dotenv_path = worktree_root.join(".env.snapdb");
    let content = format!("{env_var_name}={env_value}\n");
    atomic_write(&dotenv_path, content.as_bytes())?;

    if let Some(rel_env) = managed_env_file {
        let managed_path = worktree_root.join(rel_env);
        let existing = if managed_path.exists() {
            fs::read_to_string(&managed_path)?
        } else {
            String::new()
        };
        let mut cleaned = strip_fenced_block(&existing, ENV_START, ENV_END);
        if !cleaned.is_empty() && !cleaned.ends_with('\n') {
            cleaned.push('\n');
        }
        cleaned.push_str(&format!(
            "{ENV_START}\n{env_var_name}={env_value}\n{ENV_END}\n"
        ));
        atomic_write(&managed_path, cleaned.as_bytes())?;
    }

    Ok(())
}

pub fn scaffold_agent_instructions(worktree_root: &Path) -> Result<PathBuf, CoreError> {
    let target = worktree_root.join("AGENTS.md");
    let existing = if target.exists() {
        fs::read_to_string(&target)?
    } else {
        String::new()
    };
    let mut cleaned = strip_fenced_block(&existing, AGENT_START, AGENT_END);
    if !cleaned.is_empty() && !cleaned.ends_with('\n') {
        cleaned.push('\n');
    }
    let snippet = format!(
        "{AGENT_START}\n## Local Database Isolation (SnapDB)\n- This repository uses SnapDB for per-worktree isolated databases.\n- Always run migrations, seeds, and database tests via `snapdb run -- <cmd>` (or `snapdb run --auto-rewind -- <cmd>`).\n- Dry-run risky migrations in a disposable branch via `snapdb run --ephemeral --fail-on-destructive --json -- <cmd>`.\n- Inspect schema/row changes with `snapdb diff --json` and rollback with `snapdb rewind <label>`.\n{AGENT_END}\n"
    );
    cleaned.push_str(&snippet);
    atomic_write(&target, cleaned.as_bytes())?;

    let mcp_path = worktree_root.join(".mcp.json");
    if !mcp_path.exists() {
        let mcp_json = serde_json::json!({
            "mcpServers": {
                "snapdb": {
                    "command": "snapdb",
                    "args": ["mcp", "--repo", "."]
                }
            }
        });
        if let Ok(encoded) = serde_json::to_string_pretty(&mcp_json) {
            atomic_write(&mcp_path, encoded.as_bytes())?;
        }
    }

    Ok(target)
}

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapdb".to_string());
    let nonce = ulid::Ulid::new().to_string().to_lowercase();
    let tmp = path.with_file_name(format!("{file_name}.tmp.{}.{nonce}", process::id()));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

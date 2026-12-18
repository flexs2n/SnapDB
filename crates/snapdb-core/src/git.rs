use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::CoreError;

const HOOK_START: &str = "# >>> snapdb-hook-v1 >>>";
const HOOK_END: &str = "# <<< snapdb-hook-v1 <<<";

#[derive(Debug, Clone)]
pub struct GitContext {
    pub common_dir: PathBuf,
    pub snapdb_dir: PathBuf,
    pub worktree_root: PathBuf,
    pub worktree_id: String,
    pub git_branch: Option<String>,
    pub head_sha: Option<String>,
}

pub fn resolve_git_context(cwd: &Path) -> Result<GitContext, CoreError> {
    let top = run_git(cwd, &["rev-parse", "--show-toplevel"])?;
    let common_raw = run_git(cwd, &["rev-parse", "--git-common-dir"])?;

    let worktree_root = strip_windows_verbatim(fs::canonicalize(Path::new(top.trim()))?);
    let common_candidate = Path::new(common_raw.trim());
    let common_abs = if common_candidate.is_absolute() {
        common_candidate.to_path_buf()
    } else {
        cwd.join(common_candidate)
    };
    let common_dir = strip_windows_verbatim(fs::canonicalize(&common_abs)?);
    let snapdb_dir = common_dir.join("snapdb");

    let worktree_id = compute_worktree_id(&worktree_root);
    let git_branch = resolve_branch_name(&worktree_root);
    let head_sha = run_git(&worktree_root, &["rev-parse", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(GitContext {
        common_dir,
        snapdb_dir,
        worktree_root,
        worktree_id,
        git_branch,
        head_sha,
    })
}

pub fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

pub fn compute_worktree_id(canonical_path: &Path) -> String {
    let normalized = canonical_path.to_string_lossy();
    let hex = blake3::hash(normalized.as_bytes()).to_hex();
    format!("wt_{}", &hex[..12])
}

pub fn compute_repo_short_id(common_dir: &Path) -> String {
    let hex = blake3::hash(common_dir.to_string_lossy().as_bytes()).to_hex();
    hex[..8].to_string()
}

pub fn list_active_worktrees(cwd: &Path) -> Result<Vec<PathBuf>, CoreError> {
    let raw = run_git(cwd, &["worktree", "list", "--porcelain"])?;
    let mut paths = Vec::new();
    for line in raw.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ")
            && let Ok(canon) = fs::canonicalize(path_str.trim())
        {
            paths.push(strip_windows_verbatim(canon));
        }
    }
    Ok(paths)
}

pub fn list_local_git_branches(cwd: &Path) -> Result<std::collections::HashSet<String>, CoreError> {
    let raw = run_git(
        cwd,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect())
}

pub fn hooks_dir(common_dir: &Path, worktree_root: &Path) -> PathBuf {
    if let Ok(custom) = run_git(worktree_root, &["config", "--get", "core.hooksPath"]) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return if p.is_absolute() {
                p
            } else {
                worktree_root.join(p)
            };
        }
    }
    common_dir.join("hooks")
}

pub fn install_post_checkout_hook(
    common_dir: &Path,
    worktree_root: &Path,
    snapdb_bin: &str,
) -> Result<PathBuf, CoreError> {
    let dir = hooks_dir(common_dir, worktree_root);
    fs::create_dir_all(&dir)?;
    let hook_path = dir.join("post-checkout");

    let existing = if hook_path.exists() {
        fs::read_to_string(&hook_path)?
    } else {
        "#!/bin/sh\n".to_string()
    };

    let cleaned = strip_fenced_block(&existing, HOOK_START, HOOK_END);
    let escaped_bin = snapdb_bin.replace('\\', "/");
    let block = format!(
        "{HOOK_START}\nSNAPDB_BIN=$(command -v snapdb 2>/dev/null || printf '%s' \"{escaped_bin}\")\n\"$SNAPDB_BIN\" _hook post-checkout \"$1\" \"$2\" \"$3\" || echo \"[snapdb] WARNING: database branch switch failed; run 'snapdb doctor'\" >&2\n{HOOK_END}\n"
    );

    let mut updated = cleaned;
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&block);

    fs::write(&hook_path, updated)?;
    make_executable(&hook_path)?;
    Ok(hook_path)
}

pub fn uninstall_post_checkout_hook(
    common_dir: &Path,
    worktree_root: &Path,
) -> Result<bool, CoreError> {
    let hook_path = hooks_dir(common_dir, worktree_root).join("post-checkout");
    if !hook_path.exists() {
        return Ok(false);
    }
    let existing = fs::read_to_string(&hook_path)?;
    if !existing.contains(HOOK_START) {
        return Ok(false);
    }
    let cleaned = strip_fenced_block(&existing, HOOK_START, HOOK_END);
    fs::write(&hook_path, cleaned)?;
    Ok(true)
}

pub fn is_post_checkout_hook_installed(common_dir: &Path, worktree_root: &Path) -> bool {
    let hook_path = hooks_dir(common_dir, worktree_root).join("post-checkout");
    fs::read_to_string(&hook_path)
        .map(|s| s.contains(HOOK_START))
        .unwrap_or(false)
}

pub fn ensure_gitignore_entry(worktree_root: &Path, entry: &str) -> Result<bool, CoreError> {
    let path = worktree_root.join(".gitignore");
    let existing = if path.exists() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    if existing.lines().any(|line| line.trim() == entry) {
        return Ok(false);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    fs::write(&path, updated)?;
    Ok(true)
}

pub fn compute_migration_hash(worktree_root: &Path, paths: &[String]) -> Option<String> {
    let mut files = Vec::new();
    for rel in paths {
        let candidate = worktree_root.join(rel);
        if candidate.is_file() {
            files.push(candidate);
        } else if candidate.is_dir() {
            collect_files_recursive(&candidate, &mut files);
        }
    }
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut hasher = blake3::Hasher::new();
    for file in files {
        if let Ok(rel) = file.strip_prefix(worktree_root) {
            hasher.update(rel.to_string_lossy().as_bytes());
            hasher.update(&[0u8]);
        }
        if let Ok(bytes) = fs::read(&file) {
            hasher.update(&bytes);
            hasher.update(&[1u8]);
        }
    }
    Some(hasher.finalize().to_hex().to_string())
}

pub fn strip_fenced_block(content: &str, start_marker: &str, end_marker: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in content.lines() {
        if line.trim() == start_marker {
            inside = true;
            continue;
        }
        if line.trim() == end_marker {
            inside = false;
            continue;
        }
        if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn resolve_branch_name(worktree_root: &Path) -> Option<String> {
    let raw = run_git(worktree_root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, CoreError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| CoreError::Git(e.to_string()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(CoreError::Git(stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), CoreError> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), CoreError> {
    Ok(())
}

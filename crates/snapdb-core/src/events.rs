use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::CoreError;
use crate::catalog::now_epoch_ms;

#[derive(Debug, Clone)]
pub struct EventSink {
    path: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct LifecycleEvent<'a> {
    timestamp_ms: i64,
    event: &'a str,
    worktree_id: &'a str,
    payload: Value,
}

impl EventSink {
    pub fn none() -> Self {
        Self { path: None }
    }

    pub fn to_file(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub fn emit(&self, event: &str, worktree_id: &str, payload: Value) -> Result<(), CoreError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        emit_to_path(path, event, worktree_id, payload)
    }
}

pub fn emit_to_path(
    path: &Path,
    event: &str,
    worktree_id: &str,
    payload: Value,
) -> Result<(), CoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let record = LifecycleEvent {
        timestamp_ms: now_epoch_ms(),
        event,
        worktree_id,
        payload,
    };
    let line = serde_json::to_string(&record)
        .map_err(|e| CoreError::Usage(format!("failed to serialize event: {e}")))?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn emits_valid_ndjson_lifecycle_events() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("events.ndjson");
        let sink = EventSink::to_file(log_path.clone());

        sink.emit(
            "worktree.bound",
            "wt_1234567890ab",
            json!({ "branch": "main" }),
        )
        .expect("emit 1");
        sink.emit(
            "snapshot.created",
            "wt_1234567890ab",
            json!({ "snapshot_id": "snap_1" }),
        )
        .expect("emit 2");

        let content = fs::read_to_string(&log_path).expect("read");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).expect("parse 1");
        let second: Value = serde_json::from_str(lines[1]).expect("parse 2");
        assert_eq!(first["event"], json!("worktree.bound"));
        assert_eq!(second["event"], json!("snapshot.created"));
    }
}

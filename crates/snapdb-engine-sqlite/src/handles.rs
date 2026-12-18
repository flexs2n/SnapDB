use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use snapdb_engine::{ConnectionBlocker, EngineError};

pub fn detect_blockers(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let mut blockers = detect_os_open_handles(db_path)?;
    if blockers.is_empty() && has_active_write_lock(db_path) {
        blockers.push(ConnectionBlocker {
            pid: 0,
            application_name: Some("sqlite-writer".to_string()),
            state: Some("active_write_lock".to_string()),
        });
    }

    Ok(blockers)
}

pub fn remove_sidecars(db_path: &Path) -> Result<(), EngineError> {
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(db_path, suffix);
        if sidecar.exists() {
            fs::remove_file(&sidecar)?;
        }
    }
    Ok(())
}

pub fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn has_active_write_lock(db_path: &Path) -> bool {
    let conn = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(_) => return true,
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(0));
    match conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;") {
        Ok(()) => false,
        Err(_) => true,
    }
}

#[cfg(windows)]
fn detect_os_open_handles(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    let mut blockers = Vec::new();
    let targets = [db_path.to_path_buf(), sidecar_path(db_path, "-wal")];

    for path in targets {
        if !path.exists() {
            continue;
        }
        let open_res = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path);
        if let Err(err) = open_res {
            if err.raw_os_error() == Some(32) {
                blockers.push(ConnectionBlocker {
                    pid: 0,
                    application_name: Some(path.display().to_string()),
                    state: Some("open_file_handle".to_string()),
                });
            }
        }
    }

    Ok(blockers)
}

#[cfg(target_os = "linux")]
fn detect_os_open_handles(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    use std::os::unix::fs::MetadataExt;

    let target_meta = fs::metadata(db_path)?;
    let target_dev = target_meta.dev();
    let target_ino = target_meta.ino();
    let self_pid = std::process::id();
    let mut blockers = Vec::new();

    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return Ok(blockers);
    };

    for entry in proc_entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(meta) = fs::metadata(fd.path()) else {
                continue;
            };
            if meta.dev() == target_dev && meta.ino() == target_ino {
                let comm = fs::read_to_string(entry.path().join("comm"))
                    .ok()
                    .map(|s| s.trim().to_string());
                blockers.push(ConnectionBlocker {
                    pid: u64::from(pid),
                    application_name: comm,
                    state: Some("open_file_handle".to_string()),
                });
                break;
            }
        }
    }

    Ok(blockers)
}

#[cfg(target_os = "macos")]
fn detect_os_open_handles(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    use std::process::Command;

    let Ok(output) = Command::new("lsof")
        .args(["-F", "pc", "--"])
        .arg(db_path)
        .output()
    else {
        return Ok(Vec::new());
    };

    let self_pid = u64::from(std::process::id());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut blockers = Vec::new();
    let mut current_pid: Option<u64> = None;

    for line in stdout.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.parse::<u64>().ok();
        } else if let Some(cmd) = line.strip_prefix('c') {
            if let Some(pid) = current_pid {
                if pid != self_pid {
                    blockers.push(ConnectionBlocker {
                        pid,
                        application_name: Some(cmd.to_string()),
                        state: Some("open_file_handle".to_string()),
                    });
                }
            }
        }
    }

    Ok(blockers)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn detect_os_open_handles(_db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    Ok(Vec::new())
}

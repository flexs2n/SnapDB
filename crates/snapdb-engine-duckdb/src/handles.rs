use std::fs;
use std::path::{Path, PathBuf};

use snapdb_engine::{ConnectionBlocker, EngineError};

pub fn detect_blockers(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    detect_os_open_handles(db_path)
}

pub fn remove_wal_sidecar(db_path: &Path) -> Result<(), EngineError> {
    let wal = wal_path(db_path);
    if wal.exists() {
        fs::remove_file(&wal)?;
    }
    Ok(())
}

pub fn wal_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".wal");
    PathBuf::from(os)
}

#[cfg(windows)]
fn detect_os_open_handles(db_path: &Path) -> Result<Vec<ConnectionBlocker>, EngineError> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    let mut blockers = Vec::new();
    for path in [db_path.to_path_buf(), wal_path(db_path)] {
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

    let Ok(entries) = fs::read_dir("/proc") else {
        return Ok(blockers);
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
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

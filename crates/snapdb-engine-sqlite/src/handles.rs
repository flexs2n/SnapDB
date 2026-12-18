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
        if let Err(err) = open_res
            && err.raw_os_error() == Some(32)
        {
            let rm_blockers = query_restart_manager_holders(&path);
            if rm_blockers.is_empty() {
                blockers.push(ConnectionBlocker {
                    pid: 0,
                    application_name: Some(path.display().to_string()),
                    state: Some("open_file_handle".to_string()),
                });
            } else {
                blockers.extend(rm_blockers);
            }
        }
    }

    Ok(blockers)
}

#[cfg(windows)]
fn query_restart_manager_holders(path: &Path) -> Vec<ConnectionBlocker> {
    use std::os::windows::ffi::OsStrExt;

    const ERROR_MORE_DATA: u32 = 234;
    const CCH_RM_SESSION_KEY: usize = 33;
    const CCH_RM_MAX_APP_NAME: usize = 256;
    const CCH_RM_MAX_SVC_NAME: usize = 64;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RmUniqueProcess {
        dw_process_id: u32,
        process_start_time: FileTime,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RmProcessInfo {
        process: RmUniqueProcess,
        str_app_name: [u16; CCH_RM_MAX_APP_NAME],
        str_service_short_name: [u16; CCH_RM_MAX_SVC_NAME],
        application_type: u32,
        app_status: u32,
        ts_session_id: u32,
        b_restartable: i32,
    }

    #[link(name = "rstrtmgr")]
    unsafe extern "system" {
        fn RmStartSession(
            p_session_handle: *mut u32,
            dw_session_flags: u32,
            str_session_key: *mut u16,
        ) -> u32;
        fn RmRegisterResources(
            dw_session_handle: u32,
            n_files: u32,
            rgs_file_names: *const *const u16,
            n_applications: u32,
            rg_applications: *const RmUniqueProcess,
            n_services: u32,
            rgs_service_names: *const *const u16,
        ) -> u32;
        fn RmGetList(
            dw_session_handle: u32,
            pn_proc_info_needed: *mut u32,
            pn_proc_info: *mut u32,
            rg_affected_apps: *mut RmProcessInfo,
            lpdw_reboot_reasons: *mut u32,
        ) -> u32;
        fn RmEndSession(dw_session_handle: u32) -> u32;
    }

    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY];
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
        return Vec::new();
    }

    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ptr = wide_path.as_ptr();
    let mut blockers = Vec::new();

    if unsafe { RmRegisterResources(session, 1, &ptr, 0, std::ptr::null(), 0, std::ptr::null()) }
        == 0
    {
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut reasons = 0u32;
        let status = unsafe {
            RmGetList(
                session,
                &mut needed,
                &mut count,
                std::ptr::null_mut(),
                &mut reasons,
            )
        };
        if status == ERROR_MORE_DATA && needed > 0 {
            let mut infos: Vec<RmProcessInfo> =
                vec![unsafe { std::mem::zeroed() }; needed as usize];
            count = needed;
            if unsafe {
                RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    infos.as_mut_ptr(),
                    &mut reasons,
                )
            } == 0
            {
                let self_pid = std::process::id();
                for info in infos.into_iter().take(count as usize) {
                    if info.process.dw_process_id == self_pid {
                        continue;
                    }
                    let end = info
                        .str_app_name
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(info.str_app_name.len());
                    let app = String::from_utf16_lossy(&info.str_app_name[..end]);
                    blockers.push(ConnectionBlocker {
                        pid: u64::from(info.process.dw_process_id),
                        application_name: if app.is_empty() { None } else { Some(app) },
                        state: Some("open_file_handle".to_string()),
                    });
                }
            }
        }
    }

    unsafe {
        RmEndSession(session);
    }
    blockers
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

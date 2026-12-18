use std::fs;
use std::io;
use std::path::Path;

use crate::{CloneMethod, CowError};

pub fn try_native_clone(src: &Path, dst: &Path) -> Result<Option<CloneMethod>, CowError> {
    native_clone_impl(src, dst)
}

pub fn same_mount(a: &Path, b: &Path) -> io::Result<bool> {
    same_mount_impl(a, b)
}

pub fn sync_parent_dir(path: &Path) -> io::Result<()> {
    sync_parent_dir_impl(path)
}

#[cfg(target_os = "macos")]
fn native_clone_impl(src: &Path, dst: &Path) -> Result<Option<CloneMethod>, CowError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32) -> libc::c_int;
    }

    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| CowError::InvalidPath(src.to_path_buf()))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| CowError::InvalidPath(dst.to_path_buf()))?;

    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if rc == 0 {
        return Ok(Some(CloneMethod::ApfsClonefile));
    }

    let err = io::Error::last_os_error();
    if is_unsupported_clone_errno(err.raw_os_error()) {
        return Ok(None);
    }
    Err(CowError::Io {
        path: dst.to_path_buf(),
        source: err,
    })
}

#[cfg(target_os = "linux")]
fn native_clone_impl(src: &Path, dst: &Path) -> Result<Option<CloneMethod>, CowError> {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;

    const FICLONE: libc::c_ulong = 0x4004_9409;

    let src_file = fs::File::open(src).map_err(|source| CowError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let dst_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|source| CowError::Io {
            path: dst.to_path_buf(),
            source,
        })?;

    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE as _, src_file.as_raw_fd()) };
    if rc == 0 {
        return Ok(Some(CloneMethod::LinuxFiclone));
    }

    let err = io::Error::last_os_error();
    drop(dst_file);
    let _ = fs::remove_file(dst);
    if is_unsupported_clone_errno(err.raw_os_error()) {
        return Ok(None);
    }
    Err(CowError::Io {
        path: dst.to_path_buf(),
        source: err,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn native_clone_impl(_src: &Path, _dst: &Path) -> Result<Option<CloneMethod>, CowError> {
    Ok(None)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn is_unsupported_clone_errno(code: Option<i32>) -> bool {
    matches!(
        code,
        Some(libc::EOPNOTSUPP | libc::EXDEV | libc::ENOTTY | libc::EINVAL | libc::ENOSYS)
    )
}

#[cfg(unix)]
fn same_mount_impl(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}

#[cfg(windows)]
fn same_mount_impl(a: &Path, b: &Path) -> io::Result<bool> {
    let ca = fs::canonicalize(a)?;
    let cb = fs::canonicalize(b)?;
    Ok(ca.components().next() == cb.components().next())
}

#[cfg(unix)]
fn sync_parent_dir_impl(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        let dir = fs::File::open(parent)?;
        dir.sync_all()?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_dir_impl(_path: &Path) -> io::Result<()> {
    Ok(())
}

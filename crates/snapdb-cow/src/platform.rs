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
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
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

#[cfg(target_os = "windows")]
fn native_clone_impl(src: &Path, dst: &Path) -> Result<Option<CloneMethod>, CowError> {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x0009_8344;
    const MAX_EXTENT_CHUNK: u64 = 2 * 1024 * 1024 * 1024;

    #[repr(C)]
    struct DuplicateExtentsData {
        file_handle: HANDLE,
        source_file_offset: i64,
        target_file_offset: i64,
        byte_count: i64,
    }

    let src_file = fs::File::open(src).map_err(|source| CowError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let file_len = src_file
        .metadata()
        .map_err(|source| CowError::Io {
            path: src.to_path_buf(),
            source,
        })?
        .len();
    if file_len == 0 {
        return Ok(None);
    }

    let dst_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|source| CowError::Io {
            path: dst.to_path_buf(),
            source,
        })?;
    dst_file.set_len(file_len).map_err(|source| CowError::Io {
        path: dst.to_path_buf(),
        source,
    })?;

    let cluster_size = query_windows_cluster_size(dst).unwrap_or(65_536);
    let aligned_total = (file_len + (cluster_size - 1)) & !(cluster_size - 1);
    let mut offset = 0u64;

    while offset < aligned_total {
        let remaining = aligned_total - offset;
        let chunk = remaining.min(MAX_EXTENT_CHUNK);
        let data = DuplicateExtentsData {
            file_handle: src_file.as_raw_handle() as HANDLE,
            source_file_offset: offset as i64,
            target_file_offset: offset as i64,
            byte_count: chunk as i64,
        };

        let mut bytes_returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                dst_file.as_raw_handle() as HANDLE,
                FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                (&data as *const DuplicateExtentsData).cast::<c_void>(),
                std::mem::size_of::<DuplicateExtentsData>() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };

        if ok == 0 {
            let err = io::Error::last_os_error();
            drop(dst_file);
            let _ = fs::remove_file(dst);
            if matches!(err.raw_os_error(), Some(1 | 17 | 50 | 87 | 1175)) {
                return Ok(None);
            }
            return Err(CowError::Io {
                path: dst.to_path_buf(),
                source: err,
            });
        }
        offset += chunk;
    }

    Ok(Some(CloneMethod::WindowsRefsClone))
}

#[cfg(target_os = "windows")]
fn query_windows_cluster_size(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceW, GetVolumePathNameW};

    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut vol_buf = vec![0u16; 260];
    let got_vol = unsafe {
        GetVolumePathNameW(
            wide_path.as_ptr(),
            vol_buf.as_mut_ptr(),
            vol_buf.len() as u32,
        )
    };
    if got_vol == 0 {
        return None;
    }

    let mut sectors_per_cluster = 0u32;
    let mut bytes_per_sector = 0u32;
    let mut free_clusters = 0u32;
    let mut total_clusters = 0u32;
    let ok = unsafe {
        GetDiskFreeSpaceW(
            vol_buf.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut free_clusters,
            &mut total_clusters,
        )
    };
    if ok == 0 {
        return None;
    }
    let cluster = u64::from(sectors_per_cluster) * u64::from(bytes_per_sector);
    if cluster > 0 { Some(cluster) } else { None }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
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

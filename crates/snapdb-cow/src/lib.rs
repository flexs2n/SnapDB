mod platform;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloneMethod {
    ApfsClonefile,
    LinuxFiclone,
    WindowsRefsClone,
    FallbackCopy,
}

impl CloneMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ApfsClonefile => "apfs_clonefile",
            Self::LinuxFiclone => "linux_ficlone",
            Self::WindowsRefsClone => "refs_clone",
            Self::FallbackCopy => "fallback_copy",
        }
    }

    pub fn is_cow(&self) -> bool {
        !matches!(self, Self::FallbackCopy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsCapability {
    pub mount_point: PathBuf,
    pub supports_cow: bool,
    pub method: CloneMethod,
}

#[derive(Debug, Error)]
pub enum CowError {
    #[error("invalid path for clone operation: {0}")]
    InvalidPath(PathBuf),
    #[error("filesystem error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

pub trait CopyOnWriteBackend: Send + Sync {
    fn probe(&self, dir: &Path) -> Result<FsCapability, CowError>;
    fn clone_file(&self, src: &Path, dst: &Path) -> Result<CloneMethod, CowError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct OsCowBackend;

impl OsCowBackend {
    pub fn same_mount(a: &Path, b: &Path) -> std::io::Result<bool> {
        platform::same_mount(a, b)
    }
}

impl CopyOnWriteBackend for OsCowBackend {
    fn probe(&self, dir: &Path) -> Result<FsCapability, CowError> {
        let canonical_dir = fs::canonicalize(dir).map_err(|source| CowError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = process::id();
        let src_path = canonical_dir.join(format!(".snapdb_probe_src_{pid}_{seq}.tmp"));
        let dst_path = canonical_dir.join(format!(".snapdb_probe_dst_{pid}_{seq}.tmp"));

        write_probe_file(&src_path)?;
        let clone_result = platform::try_native_clone(&src_path, &dst_path);
        let _ = fs::remove_file(&dst_path);
        let _ = fs::remove_file(&src_path);

        let method = match clone_result? {
            Some(native_method) => native_method,
            None => CloneMethod::FallbackCopy,
        };

        Ok(FsCapability {
            mount_point: canonical_dir,
            supports_cow: method.is_cow(),
            method,
        })
    }

    fn clone_file(&self, src: &Path, dst: &Path) -> Result<CloneMethod, CowError> {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|source| CowError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let tmp_dst = temp_sibling_path(dst);
        let _ = fs::remove_file(&tmp_dst);

        let method = match platform::try_native_clone(src, &tmp_dst)? {
            Some(native_method) => native_method,
            None => {
                fs::copy(src, &tmp_dst).map_err(|source| CowError::Io {
                    path: tmp_dst.clone(),
                    source,
                })?;
                CloneMethod::FallbackCopy
            }
        };

        if let Err(err) = sync_and_commit(&tmp_dst, dst) {
            let _ = fs::remove_file(&tmp_dst);
            return Err(err);
        }

        Ok(method)
    }
}

fn write_probe_file(path: &Path) -> Result<(), CowError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| CowError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let payload = [0xA5u8; 4096];
    file.write_all(&payload).map_err(|source| CowError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| CowError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

fn temp_sibling_path(dst: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = process::id();
    let file_name = dst
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("snapdb");
    dst.with_file_name(format!(".{file_name}.tmp.{pid}.{seq}"))
}

fn make_owner_writable(path: &Path) -> Result<(), CowError> {
    let meta = fs::metadata(path).map_err(|source| CowError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut perms = meta.permissions();
    if perms.readonly() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o644);
        }
        #[cfg(not(unix))]
        {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
        }
        fs::set_permissions(path, perms).map_err(|source| CowError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

fn sync_and_commit(tmp_dst: &Path, dst: &Path) -> Result<(), CowError> {
    make_owner_writable(tmp_dst)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(tmp_dst)
        .map_err(|source| CowError::Io {
            path: tmp_dst.to_path_buf(),
            source,
        })?;
    file.sync_all().map_err(|source| CowError::Io {
        path: tmp_dst.to_path_buf(),
        source,
    })?;
    drop(file);

    fs::rename(tmp_dst, dst).map_err(|source| CowError::Io {
        path: dst.to_path_buf(),
        source,
    })?;
    platform::sync_parent_dir(dst).map_err(|source| CowError::Io {
        path: dst.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn probe_succeeds_and_cleans_up_temp_files() {
        let dir = tempdir().expect("tempdir");
        let backend = OsCowBackend;
        let cap = backend.probe(dir.path()).expect("probe");

        assert_eq!(cap.supports_cow, cap.method.is_cow());
        let remaining: Vec<_> = fs::read_dir(dir.path()).expect("read_dir").collect();
        assert!(remaining.is_empty());
    }

    #[test]
    fn clone_file_preserves_exact_bytes_atomically() {
        let dir = tempdir().expect("tempdir");
        let src = dir.path().join("source.bin");
        let dst = dir.path().join("nested").join("cloned.bin");
        let payload = b"snapdb-cow-payload-0123456789";
        fs::write(&src, payload).expect("write src");

        let backend = OsCowBackend;
        let _method = backend.clone_file(&src, &dst).expect("clone");

        assert_eq!(fs::read(&dst).expect("read dst"), payload);
    }

    #[test]
    fn same_mount_matches_sibling_paths() {
        let dir = tempdir().expect("tempdir");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, b"a").expect("write a");
        fs::write(&b, b"b").expect("write b");

        assert!(OsCowBackend::same_mount(&a, &b).expect("same_mount"));
    }
}

use std::fs::{self, File, OpenOptions};
use std::path::Path;

use crate::CoreError;

pub struct RepoLock {
    _file: File,
}

impl RepoLock {
    pub fn acquire(snapdb_dir: &Path) -> Result<Self, CoreError> {
        fs::create_dir_all(snapdb_dir)?;
        let lock_path = snapdb_dir.join("snapdb.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

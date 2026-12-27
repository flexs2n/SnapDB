use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::CoreError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    pub engine: String,
    pub source_ref: String,
    pub env_var_name: String,
    #[serde(default)]
    pub env_url_scheme: Option<String>,
    pub managed_env_file: Option<String>,
    pub max_diff_rows: usize,
    pub retention_auto_snapshots: usize,
    pub pg_file_copy_method: Option<String>,
    #[serde(default)]
    pub proxy_port: Option<u16>,
    pub docker_postgres: bool,
    pub migration_paths: Vec<String>,
}

impl RepoConfig {
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let raw = fs::read_to_string(path).map_err(|_| CoreError::NotInitialized)?;
        toml::from_str(&raw).map_err(|e| CoreError::Usage(format!("malformed config.toml: {e}")))
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| CoreError::Usage(format!("failed to serialize config: {e}")))?;
        fs::write(path, body)?;
        Ok(())
    }
}

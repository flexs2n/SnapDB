use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::CoreError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamManifest {
    pub engine: Option<String>,
    pub env_file: Option<String>,
    pub proxy_port: Option<u16>,
    pub max_diff_rows: Option<usize>,
    pub retention_auto_snapshots: Option<usize>,
    pub migration_paths: Option<Vec<String>>,
    pub seed_cmd: Option<Vec<String>>,
    pub default_fail_on_destructive: Option<bool>,
    pub default_max_deletes: Option<usize>,
}

impl TeamManifest {
    pub fn load_optional(repo_root: &Path) -> Result<Option<Self>, CoreError> {
        let path = repo_root.join(".snapdb.toml");
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        reject_manifest_secrets(&raw)?;
        let parsed: Self = toml::from_str(&raw)
            .map_err(|e| CoreError::Usage(format!("malformed .snapdb.toml: {e}")))?;
        Ok(Some(parsed))
    }
}

fn reject_manifest_secrets(raw: &str) -> Result<(), CoreError> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("password")
        || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("://")
    {
        return Err(CoreError::Usage(
            ".snapdb.toml must not contain credentials, secrets, or database URLs".to_string(),
        ));
    }
    Ok(())
}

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
    #[serde(default)]
    pub seed_cmd: Option<Vec<String>>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_valid_team_manifest_and_rejects_secrets() {
        let dir = tempdir().expect("tempdir");
        fs::write(
            dir.path().join(".snapdb.toml"),
            "engine = \"sqlite\"\nenv_file = \".env.local\"\nmax_diff_rows = 50000\nseed_cmd = [\"python\", \"seed.py\"]\n",
        )
        .expect("write");
        let manifest = TeamManifest::load_optional(dir.path())
            .expect("load")
            .expect("present");
        assert_eq!(manifest.engine.as_deref(), Some("sqlite"));
        assert_eq!(manifest.env_file.as_deref(), Some(".env.local"));
        assert_eq!(manifest.max_diff_rows, Some(50_000));
        assert_eq!(
            manifest.seed_cmd,
            Some(vec!["python".to_string(), "seed.py".to_string()])
        );

        fs::write(
            dir.path().join(".snapdb.toml"),
            "env_file = \"postgres://user:password@127.0.0.1/app\"\n",
        )
        .expect("write bad");
        let err = TeamManifest::load_optional(dir.path()).expect_err("must reject secrets");
        assert!(err.to_string().contains("must not contain credentials"));
    }
}

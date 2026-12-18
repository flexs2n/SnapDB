use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::AnonymizeError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnonymizePolicy {
    pub salt: Option<String>,
    #[serde(default)]
    pub tables: BTreeMap<String, TablePolicy>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TablePolicy {
    #[serde(default)]
    pub drop: bool,
    #[serde(default)]
    pub columns: BTreeMap<String, ColumnRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnRule {
    HashBlake3Salted,
    FakerEmail,
    Nullify,
    Redact,
}

pub fn load_policy(path: &Path) -> Result<AnonymizePolicy, AnonymizeError> {
    let raw = fs::read_to_string(path)?;
    serde_yaml::from_str(&raw).map_err(|e| AnonymizeError::Policy(e.to_string()))
}

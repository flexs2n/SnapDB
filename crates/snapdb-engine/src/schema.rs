use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaIr {
    pub tables: BTreeMap<String, TableIr>,
    #[serde(default)]
    pub views: BTreeMap<String, ViewIr>,
    #[serde(default)]
    pub triggers: BTreeMap<String, TriggerIr>,
    #[serde(default)]
    pub enums: BTreeMap<String, Vec<String>>,
}

impl SchemaIr {
    pub fn empty() -> Self {
        Self {
            tables: BTreeMap::new(),
            views: BTreeMap::new(),
            triggers: BTreeMap::new(),
            enums: BTreeMap::new(),
        }
    }

    pub fn blake3_hex(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        blake3::hash(&bytes).to_hex().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewIr {
    pub name: String,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerIr {
    pub name: String,
    pub table: String,
    pub definition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableIr {
    pub name: String,
    pub columns: Vec<ColumnIr>,
    pub primary_key: Vec<String>,
    pub indexes: BTreeMap<String, IndexIr>,
    pub foreign_keys: Vec<ForeignKeyIr>,
    #[serde(default)]
    pub check_constraints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnIr {
    pub name: String,
    pub sql_type: String,
    pub nullable: bool,
    pub default_expr: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexIr {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyIr {
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum CanonicalValue {
    Null,
    Bool(bool),
    Int(i64),
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalRow {
    pub pk: Vec<CanonicalValue>,
    pub values: BTreeMap<String, CanonicalValue>,
}

impl CanonicalRow {
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        for (col, val) in &self.values {
            hasher.update(col.as_bytes());
            hasher.update(&[0u8]);
            hash_value(&mut hasher, val);
            hasher.update(&[1u8]);
        }
        *hasher.finalize().as_bytes()
    }
}

fn hash_value(hasher: &mut blake3::Hasher, val: &CanonicalValue) {
    match val {
        CanonicalValue::Null => {
            hasher.update(&[0u8]);
        }
        CanonicalValue::Bool(b) => {
            hasher.update(&[1u8, u8::from(*b)]);
        }
        CanonicalValue::Int(i) => {
            hasher.update(&[2u8]);
            hasher.update(&i.to_le_bytes());
        }
        CanonicalValue::Text(s) => {
            hasher.update(&[3u8]);
            hasher.update(&(s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
        }
        CanonicalValue::Bytes(b) => {
            hasher.update(&[4u8]);
            hasher.update(&(b.len() as u64).to_le_bytes());
            hasher.update(b);
        }
    }
}

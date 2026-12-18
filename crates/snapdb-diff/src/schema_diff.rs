use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use snapdb_engine::{ColumnIr, ForeignKeyIr, IndexIr, SchemaIr, TableIr};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchemaChange {
    TableAdded {
        table: String,
    },
    TableDropped {
        table: String,
    },
    ColumnAdded {
        table: String,
        column: String,
        sql_type: String,
        nullable: bool,
    },
    ColumnDropped {
        table: String,
        column: String,
    },
    ColumnModified {
        table: String,
        column: String,
        from_type: String,
        to_type: String,
        from_nullable: bool,
        to_nullable: bool,
    },
    IndexAdded {
        table: String,
        index: String,
        unique: bool,
        columns: Vec<String>,
    },
    IndexDropped {
        table: String,
        index: String,
    },
    IndexModified {
        table: String,
        index: String,
    },
    ForeignKeyAdded {
        table: String,
        columns: Vec<String>,
        ref_table: String,
    },
    ForeignKeyDropped {
        table: String,
        columns: Vec<String>,
        ref_table: String,
    },
}

pub fn diff_schema(base: &SchemaIr, target: &SchemaIr) -> Vec<SchemaChange> {
    let mut changes = Vec::new();

    for table_name in base.tables.keys() {
        if !target.tables.contains_key(table_name) {
            changes.push(SchemaChange::TableDropped {
                table: table_name.clone(),
            });
        }
    }

    for (table_name, target_table) in &target.tables {
        match base.tables.get(table_name) {
            None => {
                changes.push(SchemaChange::TableAdded {
                    table: table_name.clone(),
                });
            }
            Some(base_table) => {
                diff_table(base_table, target_table, &mut changes);
            }
        }
    }

    changes
}

fn diff_table(base: &TableIr, target: &TableIr, changes: &mut Vec<SchemaChange>) {
    diff_columns(&base.name, &base.columns, &target.columns, changes);
    diff_indexes(&base.name, &base.indexes, &target.indexes, changes);
    diff_foreign_keys(
        &base.name,
        &base.foreign_keys,
        &target.foreign_keys,
        changes,
    );
}

fn diff_columns(
    table: &str,
    base_cols: &[ColumnIr],
    target_cols: &[ColumnIr],
    changes: &mut Vec<SchemaChange>,
) {
    let base_map: BTreeMap<&str, &ColumnIr> =
        base_cols.iter().map(|c| (c.name.as_str(), c)).collect();
    let target_map: BTreeMap<&str, &ColumnIr> =
        target_cols.iter().map(|c| (c.name.as_str(), c)).collect();

    for col in base_cols {
        if !target_map.contains_key(col.name.as_str()) {
            changes.push(SchemaChange::ColumnDropped {
                table: table.to_string(),
                column: col.name.clone(),
            });
        }
    }

    for col in target_cols {
        match base_map.get(col.name.as_str()) {
            None => {
                changes.push(SchemaChange::ColumnAdded {
                    table: table.to_string(),
                    column: col.name.clone(),
                    sql_type: col.sql_type.clone(),
                    nullable: col.nullable,
                });
            }
            Some(prev) => {
                if prev.sql_type != col.sql_type || prev.nullable != col.nullable {
                    changes.push(SchemaChange::ColumnModified {
                        table: table.to_string(),
                        column: col.name.clone(),
                        from_type: prev.sql_type.clone(),
                        to_type: col.sql_type.clone(),
                        from_nullable: prev.nullable,
                        to_nullable: col.nullable,
                    });
                }
            }
        }
    }
}

fn diff_indexes(
    table: &str,
    base_idx: &BTreeMap<String, IndexIr>,
    target_idx: &BTreeMap<String, IndexIr>,
    changes: &mut Vec<SchemaChange>,
) {
    for name in base_idx.keys() {
        if !target_idx.contains_key(name) {
            changes.push(SchemaChange::IndexDropped {
                table: table.to_string(),
                index: name.clone(),
            });
        }
    }

    for (name, idx) in target_idx {
        match base_idx.get(name) {
            None => {
                changes.push(SchemaChange::IndexAdded {
                    table: table.to_string(),
                    index: name.clone(),
                    unique: idx.unique,
                    columns: idx.columns.clone(),
                });
            }
            Some(prev) if prev != idx => {
                changes.push(SchemaChange::IndexModified {
                    table: table.to_string(),
                    index: name.clone(),
                });
            }
            _ => {}
        }
    }
}

fn diff_foreign_keys(
    table: &str,
    base_fks: &[ForeignKeyIr],
    target_fks: &[ForeignKeyIr],
    changes: &mut Vec<SchemaChange>,
) {
    for fk in base_fks {
        if !target_fks.contains(fk) {
            changes.push(SchemaChange::ForeignKeyDropped {
                table: table.to_string(),
                columns: fk.columns.clone(),
                ref_table: fk.ref_table.clone(),
            });
        }
    }

    for fk in target_fks {
        if !base_fks.contains(fk) {
            changes.push(SchemaChange::ForeignKeyAdded {
                table: table.to_string(),
                columns: fk.columns.clone(),
                ref_table: fk.ref_table.clone(),
            });
        }
    }
}

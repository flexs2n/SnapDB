use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use snapdb_engine::{ColumnIr, ForeignKeyIr, IndexIr, SchemaIr, TableIr, TriggerIr, ViewIr};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchemaChange {
    TableAdded {
        table: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        columns: Vec<ColumnIr>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        primary_key: Vec<String>,
    },
    TableDropped {
        table: String,
    },
    ColumnAdded {
        table: String,
        column: String,
        sql_type: String,
        nullable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_expr: Option<String>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_default: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_default: Option<String>,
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
        #[serde(default)]
        unique: bool,
        #[serde(default)]
        columns: Vec<String>,
    },
    ForeignKeyAdded {
        table: String,
        columns: Vec<String>,
        ref_table: String,
        #[serde(default)]
        ref_columns: Vec<String>,
    },
    ForeignKeyDropped {
        table: String,
        columns: Vec<String>,
        ref_table: String,
    },
    CheckConstraintAdded {
        table: String,
        expr: String,
    },
    CheckConstraintDropped {
        table: String,
        expr: String,
    },
    ViewAdded {
        view: String,
        definition: String,
    },
    ViewDropped {
        view: String,
    },
    ViewModified {
        view: String,
        definition: String,
    },
    TriggerAdded {
        trigger: String,
        table: String,
        definition: String,
    },
    TriggerDropped {
        trigger: String,
        table: String,
    },
    TriggerModified {
        trigger: String,
        table: String,
        definition: String,
    },
    EnumAdded {
        name: String,
        values: Vec<String>,
    },
    EnumDropped {
        name: String,
    },
    EnumModified {
        name: String,
        added_values: Vec<String>,
        removed_values: Vec<String>,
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
                    columns: target_table.columns.clone(),
                    primary_key: target_table.primary_key.clone(),
                });
            }
            Some(base_table) => {
                diff_table(base_table, target_table, &mut changes);
            }
        }
    }

    diff_views(&base.views, &target.views, &mut changes);
    diff_triggers(&base.triggers, &target.triggers, &mut changes);
    diff_enums(&base.enums, &target.enums, &mut changes);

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
    diff_check_constraints(
        &base.name,
        &base.check_constraints,
        &target.check_constraints,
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
                    default_expr: col.default_expr.clone(),
                });
            }
            Some(prev) => {
                if prev.sql_type != col.sql_type
                    || prev.nullable != col.nullable
                    || prev.default_expr != col.default_expr
                {
                    changes.push(SchemaChange::ColumnModified {
                        table: table.to_string(),
                        column: col.name.clone(),
                        from_type: prev.sql_type.clone(),
                        to_type: col.sql_type.clone(),
                        from_nullable: prev.nullable,
                        to_nullable: col.nullable,
                        from_default: prev.default_expr.clone(),
                        to_default: col.default_expr.clone(),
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
                    unique: idx.unique,
                    columns: idx.columns.clone(),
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
                ref_columns: fk.ref_columns.clone(),
            });
        }
    }
}

fn diff_check_constraints(
    table: &str,
    base_checks: &[String],
    target_checks: &[String],
    changes: &mut Vec<SchemaChange>,
) {
    for expr in base_checks {
        if !target_checks.contains(expr) {
            changes.push(SchemaChange::CheckConstraintDropped {
                table: table.to_string(),
                expr: expr.clone(),
            });
        }
    }
    for expr in target_checks {
        if !base_checks.contains(expr) {
            changes.push(SchemaChange::CheckConstraintAdded {
                table: table.to_string(),
                expr: expr.clone(),
            });
        }
    }
}

fn diff_views(
    base_views: &BTreeMap<String, ViewIr>,
    target_views: &BTreeMap<String, ViewIr>,
    changes: &mut Vec<SchemaChange>,
) {
    for name in base_views.keys() {
        if !target_views.contains_key(name) {
            changes.push(SchemaChange::ViewDropped { view: name.clone() });
        }
    }
    for (name, view) in target_views {
        match base_views.get(name) {
            None => changes.push(SchemaChange::ViewAdded {
                view: name.clone(),
                definition: view.definition.clone(),
            }),
            Some(prev) if prev.definition != view.definition => {
                changes.push(SchemaChange::ViewModified {
                    view: name.clone(),
                    definition: view.definition.clone(),
                });
            }
            _ => {}
        }
    }
}

fn diff_triggers(
    base_triggers: &BTreeMap<String, TriggerIr>,
    target_triggers: &BTreeMap<String, TriggerIr>,
    changes: &mut Vec<SchemaChange>,
) {
    for (name, trig) in base_triggers {
        if !target_triggers.contains_key(name) {
            changes.push(SchemaChange::TriggerDropped {
                trigger: name.clone(),
                table: trig.table.clone(),
            });
        }
    }
    for (name, trig) in target_triggers {
        match base_triggers.get(name) {
            None => changes.push(SchemaChange::TriggerAdded {
                trigger: name.clone(),
                table: trig.table.clone(),
                definition: trig.definition.clone(),
            }),
            Some(prev) if prev != trig => changes.push(SchemaChange::TriggerModified {
                trigger: name.clone(),
                table: trig.table.clone(),
                definition: trig.definition.clone(),
            }),
            _ => {}
        }
    }
}

fn diff_enums(
    base_enums: &BTreeMap<String, Vec<String>>,
    target_enums: &BTreeMap<String, Vec<String>>,
    changes: &mut Vec<SchemaChange>,
) {
    for name in base_enums.keys() {
        if !target_enums.contains_key(name) {
            changes.push(SchemaChange::EnumDropped { name: name.clone() });
        }
    }
    for (name, values) in target_enums {
        match base_enums.get(name) {
            None => changes.push(SchemaChange::EnumAdded {
                name: name.clone(),
                values: values.clone(),
            }),
            Some(prev) if prev != values => {
                let added_values: Vec<String> = values
                    .iter()
                    .filter(|v| !prev.contains(v))
                    .cloned()
                    .collect();
                let removed_values: Vec<String> = prev
                    .iter()
                    .filter(|v| !values.contains(v))
                    .cloned()
                    .collect();
                if !added_values.is_empty() || !removed_values.is_empty() {
                    changes.push(SchemaChange::EnumModified {
                        name: name.clone(),
                        added_values,
                        removed_values,
                    });
                }
            }
            _ => {}
        }
    }
}

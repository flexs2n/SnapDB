use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use snapdb_engine::{
    CanonicalRow, CanonicalValue, DatabaseEngine, EngineError, ReadSession, RowSkipReason, TableIr,
};

const CHUNK_SIZE: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDelta {
    pub column: String,
    pub from: CanonicalValue,
    pub to: CanonicalValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RowChange {
    Inserted {
        pk: Vec<CanonicalValue>,
        values: BTreeMap<String, CanonicalValue>,
    },
    Deleted {
        pk: Vec<CanonicalValue>,
        values: BTreeMap<String, CanonicalValue>,
    },
    Modified {
        pk: Vec<CanonicalValue>,
        deltas: Vec<ColumnDelta>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TableRowDiff {
    Diffed {
        table: String,
        inserted: usize,
        modified: usize,
        deleted: usize,
        truncated: bool,
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        sample_changes: Vec<RowChange>,
    },
    Skipped {
        table: String,
        reason: RowSkipReason,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct RowDiffOptions {
    pub max_diff_rows: usize,
    pub sample_limit: usize,
}

impl Default for RowDiffOptions {
    fn default() -> Self {
        Self {
            max_diff_rows: 100_000,
            sample_limit: 0,
        }
    }
}

pub async fn diff_table_rows(
    engine: &dyn DatabaseEngine,
    base_ref: &str,
    target_ref: &str,
    base_table: &TableIr,
    target_table: &TableIr,
    opts: RowDiffOptions,
) -> Result<TableRowDiff, EngineError> {
    let base_session = engine.open_read_session(base_ref).await?;
    let target_session = engine.open_read_session(target_ref).await?;
    diff_table_rows_with_sessions(
        base_session.as_ref(),
        target_session.as_ref(),
        base_table,
        target_table,
        opts,
    )
    .await
}

pub async fn diff_table_rows_with_sessions(
    base_session: &dyn ReadSession,
    target_session: &dyn ReadSession,
    base_table: &TableIr,
    target_table: &TableIr,
    opts: RowDiffOptions,
) -> Result<TableRowDiff, EngineError> {
    if base_table.primary_key.is_empty() || base_table.primary_key != target_table.primary_key {
        return Ok(TableRowDiff::Skipped {
            table: base_table.name.clone(),
            reason: RowSkipReason::NoPrimaryKey,
        });
    }

    let base_count = base_session.estimate_row_count(&base_table.name).await?;
    let target_count = target_session
        .estimate_row_count(&target_table.name)
        .await?;
    if base_count > opts.max_diff_rows || target_count > opts.max_diff_rows {
        return Ok(TableRowDiff::Skipped {
            table: base_table.name.clone(),
            reason: RowSkipReason::ExceedsRowLimit,
        });
    }

    let mut base_cursor = ChunkCursor::new(base_session, base_table);
    let mut target_cursor = ChunkCursor::new(target_session, target_table);
    let mut acc = DiffAccumulator::new(opts.sample_limit);

    loop {
        let b_row = base_cursor.peek().await?;
        let t_row = target_cursor.peek().await?;

        match (b_row, t_row) {
            (None, None) => break,
            (Some(_), None) => {
                let row = base_cursor.take().await?.expect("checked");
                acc.record_deleted(row);
            }
            (None, Some(_)) => {
                let row = target_cursor.take().await?.expect("checked");
                acc.record_inserted(row);
            }
            (Some(b), Some(t)) => match b.pk.cmp(&t.pk) {
                Ordering::Less => {
                    let row = base_cursor.take().await?.expect("checked");
                    acc.record_deleted(row);
                }
                Ordering::Greater => {
                    let row = target_cursor.take().await?.expect("checked");
                    acc.record_inserted(row);
                }
                Ordering::Equal => {
                    let b_owned = base_cursor.take().await?.expect("checked");
                    let t_owned = target_cursor.take().await?.expect("checked");
                    acc.compare_equal_pk(b_owned, t_owned);
                }
            },
        }
    }

    Ok(TableRowDiff::Diffed {
        table: base_table.name.clone(),
        inserted: acc.inserted,
        modified: acc.modified,
        deleted: acc.deleted,
        truncated: acc.truncated,
        sample_changes: acc.samples,
    })
}

pub fn merge_join_sorted_slices(
    base: &[CanonicalRow],
    target: &[CanonicalRow],
    sample_limit: usize,
) -> (usize, usize, usize, Vec<RowChange>) {
    let mut acc = DiffAccumulator::new(sample_limit);
    let mut i = 0;
    let mut j = 0;

    while i < base.len() && j < target.len() {
        match base[i].pk.cmp(&target[j].pk) {
            Ordering::Less => {
                acc.record_deleted(base[i].clone());
                i += 1;
            }
            Ordering::Greater => {
                acc.record_inserted(target[j].clone());
                j += 1;
            }
            Ordering::Equal => {
                acc.compare_equal_pk(base[i].clone(), target[j].clone());
                i += 1;
                j += 1;
            }
        }
    }

    while i < base.len() {
        acc.record_deleted(base[i].clone());
        i += 1;
    }
    while j < target.len() {
        acc.record_inserted(target[j].clone());
        j += 1;
    }

    (acc.inserted, acc.modified, acc.deleted, acc.samples)
}

struct ChunkCursor<'a> {
    session: &'a dyn ReadSession,
    table: &'a TableIr,
    last_pk: Option<Vec<CanonicalValue>>,
    buffer: Vec<CanonicalRow>,
    index: usize,
    exhausted: bool,
}

impl<'a> ChunkCursor<'a> {
    fn new(session: &'a dyn ReadSession, table: &'a TableIr) -> Self {
        Self {
            session,
            table,
            last_pk: None,
            buffer: Vec::new(),
            index: 0,
            exhausted: false,
        }
    }

    async fn ensure_loaded(&mut self) -> Result<(), EngineError> {
        if self.index < self.buffer.len() || self.exhausted {
            return Ok(());
        }
        let chunk = self
            .session
            .fetch_pk_chunk(self.table, self.last_pk.as_deref(), CHUNK_SIZE)
            .await?;
        if chunk.len() < CHUNK_SIZE {
            self.exhausted = true;
        }
        if let Some(last) = chunk.last() {
            self.last_pk = Some(last.pk.clone());
        }
        self.buffer = chunk;
        self.index = 0;
        Ok(())
    }

    async fn peek(&mut self) -> Result<Option<&CanonicalRow>, EngineError> {
        self.ensure_loaded().await?;
        Ok(self.buffer.get(self.index))
    }

    async fn take(&mut self) -> Result<Option<CanonicalRow>, EngineError> {
        self.ensure_loaded().await?;
        if self.index >= self.buffer.len() {
            return Ok(None);
        }
        let row = self.buffer[self.index].clone();
        self.index += 1;
        Ok(Some(row))
    }
}

struct DiffAccumulator {
    inserted: usize,
    modified: usize,
    deleted: usize,
    sample_limit: usize,
    truncated: bool,
    samples: Vec<RowChange>,
}

impl DiffAccumulator {
    fn new(sample_limit: usize) -> Self {
        Self {
            inserted: 0,
            modified: 0,
            deleted: 0,
            sample_limit,
            truncated: false,
            samples: Vec::new(),
        }
    }

    fn record_inserted(&mut self, row: CanonicalRow) {
        self.inserted += 1;
        self.push_sample(RowChange::Inserted {
            pk: row.pk,
            values: row.values,
        });
    }

    fn record_deleted(&mut self, row: CanonicalRow) {
        self.deleted += 1;
        self.push_sample(RowChange::Deleted {
            pk: row.pk,
            values: row.values,
        });
    }

    fn compare_equal_pk(&mut self, base: CanonicalRow, target: CanonicalRow) {
        if base.content_hash() == target.content_hash() {
            return;
        }
        let deltas = compute_column_deltas(&base.values, &target.values);
        if deltas.is_empty() {
            return;
        }
        self.modified += 1;
        self.push_sample(RowChange::Modified {
            pk: target.pk,
            deltas,
        });
    }

    fn push_sample(&mut self, change: RowChange) {
        if self.sample_limit == 0 {
            return;
        }
        if self.samples.len() < self.sample_limit {
            self.samples.push(change);
        } else {
            self.truncated = true;
        }
    }
}

fn compute_column_deltas(
    base: &BTreeMap<String, CanonicalValue>,
    target: &BTreeMap<String, CanonicalValue>,
) -> Vec<ColumnDelta> {
    let mut deltas = Vec::new();
    for (col, t_val) in target {
        let b_val = base.get(col).unwrap_or(&CanonicalValue::Null);
        if b_val != t_val {
            deltas.push(ColumnDelta {
                column: col.clone(),
                from: b_val.clone(),
                to: t_val.clone(),
            });
        }
    }
    for (col, b_val) in base {
        if !target.contains_key(col) && *b_val != CanonicalValue::Null {
            deltas.push(ColumnDelta {
                column: col.clone(),
                from: b_val.clone(),
                to: CanonicalValue::Null,
            });
        }
    }
    deltas
}

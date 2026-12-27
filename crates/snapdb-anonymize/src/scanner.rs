use regex::Regex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::AnonymizeError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiiFinding {
    pub table: String,
    pub column: String,
    pub kind: String,
    pub match_count: usize,
}

pub fn scan_sqlite_for_pii(conn: &Connection) -> Result<Vec<PiiFinding>, AnonymizeError> {
    let patterns = compile_patterns();
    let tables = list_user_tables(conn)?;
    let mut findings = Vec::new();

    for table in tables {
        let cols = list_columns(conn, &table)?;
        for col in cols {
            scan_column(conn, &table, &col, &patterns, &mut findings)?;
        }
    }

    Ok(findings)
}

pub(crate) fn compile_patterns() -> Vec<(&'static str, Regex)> {
    vec![
        (
            "email",
            Regex::new(r"(?i)\b[a-z0-9._%+-]+@(?:[a-z0-9-]+\.)+[a-z]{2,}\b").expect("email regex"),
        ),
        (
            "ssn",
            Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").expect("ssn regex"),
        ),
        (
            "credit_card",
            Regex::new(r"\b(?:\d{4}[- ]?){3}\d{4}\b").expect("cc regex"),
        ),
        (
            "secret_token",
            Regex::new(
                r"\b(?:sk-[A-Za-z0-9]{16,}|ghp_[A-Za-z0-9]{20,}|Bearer [A-Za-z0-9._-]{20,})\b",
            )
            .expect("token regex"),
        ),
    ]
}

pub(crate) fn compile_synthetic_email() -> Regex {
    Regex::new(r"(?i)^user_[0-9a-f]{10}@example\.invalid$").expect("synthetic email regex")
}

fn scan_column(
    conn: &Connection,
    table: &str,
    column: &str,
    patterns: &[(&'static str, Regex)],
    findings: &mut Vec<PiiFinding>,
) -> Result<(), AnonymizeError> {
    let sql = format!(
        "SELECT CAST({} AS TEXT) FROM {} WHERE {} IS NOT NULL",
        quote_ident(column),
        quote_ident(table),
        quote_ident(column)
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;

    let synthetic_email = compile_synthetic_email();
    let mut counts = vec![0usize; patterns.len()];
    while let Some(row) = rows
        .next()
        .map_err(|e| AnonymizeError::Database(e.to_string()))?
    {
        let text: String = row
            .get(0)
            .map_err(|e| AnonymizeError::Database(e.to_string()))?;
        for (idx, (kind, regex)) in patterns.iter().enumerate() {
            if *kind == "email" {
                if regex
                    .find_iter(&text)
                    .any(|m| !synthetic_email.is_match(m.as_str()))
                {
                    counts[idx] += 1;
                }
            } else if regex.is_match(&text) {
                counts[idx] += 1;
            }
        }
    }

    for (idx, (kind, _)) in patterns.iter().enumerate() {
        if counts[idx] > 0 {
            findings.push(PiiFinding {
                table: table.to_string(),
                column: column.to_string(),
                kind: (*kind).to_string(),
                match_count: counts[idx],
            });
        }
    }

    Ok(())
}

fn list_user_tables(conn: &Connection) -> Result<Vec<String>, AnonymizeError> {
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    rows.collect::<Result<_, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))
}

fn list_columns(conn: &Connection, table: &str) -> Result<Vec<String>, AnonymizeError> {
    let sql = format!("PRAGMA table_info({})", quote_ident(table));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| r.get(1))
        .map_err(|e| AnonymizeError::Database(e.to_string()))?;
    rows.collect::<Result<_, _>>()
        .map_err(|e| AnonymizeError::Database(e.to_string()))
}

pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

use std::fs;
use std::path::Path;
use std::time::Instant;

use rusqlite::Connection;
use snapdb_cow::{CopyOnWriteBackend, OsCowBackend};
use snapdb_diff::{DiffOptions, RowDiffOptions, compute_diff};
use snapdb_engine::DatabaseEngine;
use snapdb_engine_sqlite::SqliteEngine;
use tempfile::tempdir;

fn seed_dataset(path: &Path, rows: usize, payload_bytes: usize) {
    let mut conn = Connection::open(path).expect("open db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE records (
             id INTEGER PRIMARY KEY,
             email TEXT NOT NULL,
             plan TEXT NOT NULL,
             payload TEXT NOT NULL
         );",
    )
    .expect("schema");

    let payload = "x".repeat(payload_bytes);
    let tx = conn.transaction().expect("tx");
    {
        let mut stmt = tx
            .prepare("INSERT INTO records (id, email, plan, payload) VALUES (?1, ?2, ?3, ?4)")
            .expect("prepare");
        for i in 1..=rows {
            let email = format!("user{i}@bench.example");
            let plan = if i % 5 == 0 { "pro" } else { "free" };
            stmt.execute(rusqlite::params![i as i64, email, plan, payload])
                .expect("insert");
        }
    }
    tx.commit().expect("commit");
}

fn mutate_rows(path: &Path, count: usize) {
    let mut conn = Connection::open(path).expect("open mutate");
    let tx = conn.transaction().expect("tx");
    {
        let mut stmt = tx
            .prepare("UPDATE records SET plan = 'enterprise' WHERE id = ?1")
            .expect("prepare");
        for i in 1..=count {
            stmt.execute([i as i64]).expect("update");
        }
    }
    tx.commit().expect("commit");
}

#[tokio::main]
async fn main() {
    let cases = [
        ("1k rows (~0.3 MB)", 1_000usize, 200usize),
        ("10k rows (~3 MB)", 10_000usize, 250usize),
        ("50k rows (~15 MB)", 50_000usize, 250usize),
    ];

    let engine = SqliteEngine::new();
    let dir = tempdir().expect("tempdir");
    let fs_cap = OsCowBackend.probe(dir.path()).expect("cow probe");

    println!(
        "CoW capability: {} (supports_cow={})",
        fs_cap.method.as_str(),
        fs_cap.supports_cow
    );
    println!();
    println!("| Dataset | DB Size | Snapshot | Branch | Diff (50 mutated) | Rewind |");
    println!("| :--- | ---: | ---: | ---: | ---: | ---: |");

    for (idx, (label, rows, payload_bytes)) in cases.iter().enumerate() {
        let src = dir.path().join(format!("src_{idx}.sqlite"));
        let snap = dir.path().join(format!("snap_{idx}.sqlite"));
        let branch = dir.path().join(format!("branch_{idx}.sqlite"));
        let rec = dir.path().join(format!("rec_{idx}.sqlite"));

        seed_dataset(&src, *rows, *payload_bytes);
        let db_mb = fs::metadata(&src).map(|m| m.len()).unwrap_or(0) as f64 / (1024.0 * 1024.0);

        let t0 = Instant::now();
        engine
            .create_snapshot(&src.to_string_lossy(), &snap.to_string_lossy())
            .await
            .expect("snapshot");
        let snap_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        engine
            .create_branch(&snap.to_string_lossy(), &branch.to_string_lossy(), &fs_cap)
            .await
            .expect("branch");
        let branch_ms = t1.elapsed().as_secs_f64() * 1000.0;

        mutate_rows(&branch, 50);

        let t2 = Instant::now();
        let report = compute_diff(
            &engine,
            "snap",
            "branch",
            &snap.to_string_lossy(),
            &branch.to_string_lossy(),
            &DiffOptions {
                schema_only: false,
                table_filter: None,
                row_opts: RowDiffOptions {
                    max_diff_rows: 100_000,
                    sample_limit: 10,
                },
            },
        )
        .await
        .expect("diff");
        let diff_ms = t2.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(report.row_summary.len(), 1);

        let t3 = Instant::now();
        engine
            .preserve_target(&branch.to_string_lossy(), &rec.to_string_lossy(), false)
            .await
            .expect("preserve");
        engine
            .swap_from_snapshot(
                &branch.to_string_lossy(),
                &snap.to_string_lossy(),
                &fs_cap,
                false,
            )
            .await
            .expect("swap");
        let rewind_ms = t3.elapsed().as_secs_f64() * 1000.0;

        println!(
            "| {label} | {db_mb:.2} MB | {snap_ms:.1} ms | {branch_ms:.1} ms | {diff_ms:.1} ms | {rewind_ms:.1} ms |"
        );
    }
}

//! Reproducible `--release` micro-benchmark for `oc-store` consumption polling.
//! Run with: `cargo test --release -p oc-store bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use rusqlite::Connection;

use crate::db::{open_ro, open_rw};

fn emit_json(name: &str, iters: u64, total_ns: u128) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.3}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

#[test]
#[ignore]
fn bench_oc_store_wait_consumed_poll() {
    let dir = std::env::temp_dir().join(format!("oc-store-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let db = dir.join("opencoder.db");

    {
        let conn = Connection::open(&db).expect("open");
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, workdir_hash TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE session_inputs (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, session_id TEXT NOT NULL, delivery TEXT NOT NULL, prompt TEXT NOT NULL, images_json TEXT NOT NULL DEFAULT '[]', display_text TEXT, admitted_seq INTEGER NOT NULL, promoted_seq INTEGER, recorded INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE session_events (seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, type TEXT NOT NULL, payload_json TEXT NOT NULL, ts INTEGER NOT NULL);
             PRAGMA user_version=18;
             PRAGMA journal_mode=WAL;
             INSERT INTO sessions (id, title, workdir_hash, created_at, updated_at) VALUES ('s1', 'bench', 'h1', 1000, 2000);",
        )
        .expect("ddl");
        conn.execute_batch("BEGIN").expect("begin");
        {
            let mut stmt = conn
                .prepare("INSERT INTO session_events (session_id, type, payload_json, ts) VALUES ('s1', ?1, ?2, ?3)")
                .expect("prep");
            for i in 0..10_000i64 {
                let kind = if i % 200 == 0 {
                    "steer_consumed"
                } else {
                    "assistant_delta"
                };
                let payload = if kind == "steer_consumed" {
                    format!("{{\"seq\":{i},\"text\":\"previous prompt {i}\"}}")
                } else {
                    format!("{{\"delta\":\"chunk payload text number {i}\"}}")
                };
                stmt.execute(rusqlite::params![kind, payload, 1_780_000_000 + i])
                    .expect("ins");
            }
        }
        conn.execute_batch("COMMIT").expect("commit");
    }

    let rw = open_rw(&db).expect("open_rw");
    let seq = rw
        .insert_input("s1", "steer", "benchmark steer")
        .expect("ins");
    let ro = open_ro(&db).expect("open_ro");

    // Poll consumption status via O(log N) PK lookup on `session_inputs` (seq).
    let iters = 200u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        let status = ro.input_status(seq).expect("input_status");
        black_box(status);
    }
    emit_json(
        "oc_store_wait_consumed_poll",
        iters,
        t0.elapsed().as_nanos(),
    );

    drop(ro);
    drop(rw);
    let _ = std::fs::remove_dir_all(&dir);
}

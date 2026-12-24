//! Reproducible `--release` micro-benchmarks for `terminator-session` backlog & history hot paths.
//! Run with: `cargo test --release -p terminator-session bench_hotpaths -- --ignored --nocapture`

use std::collections::VecDeque;
use std::hint::black_box;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use super::{broadcast, Attached, MAX_CLIENT_OUTPUT};
use crate::protocol::{self, HISTORY_LIMIT};
use crate::ring::ChunkRing;

fn emit_json(name: &str, iters: u64, total_ns: u128, extra: &str) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.6}{extra}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

#[test]
#[ignore]
fn bench_session_backlog_4mib_throughput() {
    let (stream, _peer) = UnixStream::pair().expect("pair");
    stream.set_nonblocking(true).expect("nonblocking");
    let mut ring = ChunkRing::new();
    let init_chunk = vec![b'B'; 64 * 1024];
    for _ in 0..(HISTORY_LIMIT / init_chunk.len()) {
        ring.push(&init_chunk, Some(0), HISTORY_LIMIT, MAX_CLIENT_OUTPUT);
    }

    let mut conn = Attached {
        stream,
        input: Vec::new(),
        cursor: 0,
    };
    let chunk = vec![b'X'; 8192];
    let iters = 2000u64; // 16 MiB through a 4 MiB backpressured queue
    let mut gone = Vec::new();

    let t0 = Instant::now();
    for _ in 0..iters {
        // Simulate partial 8 KiB write leaving ~4 MiB queued
        conn.cursor += chunk.len() as u64;
        gone.clear();
        broadcast(&mut ring, std::slice::from_ref(&conn), &chunk, &mut gone);
        assert!(gone.is_empty());
    }
    let ns = t0.elapsed().as_nanos();
    black_box((&ring, conn.cursor));
    let mb_per_s = ((iters * 8192) as f64 / (1024.0 * 1024.0)) / (ns as f64 / 1e9);
    emit_json(
        "session_backlog_4mib_throughput",
        iters,
        ns,
        &format!(",\"mb_per_s\":{mb_per_s:.2}"),
    );

    // Also benchmark push_history alone on full 4 MiB ring
    let mut history: VecDeque<u8> = VecDeque::with_capacity(HISTORY_LIMIT);
    history.resize(HISTORY_LIMIT, b'A');
    let h_iters = 5000u64;
    let t1 = Instant::now();
    for _ in 0..h_iters {
        protocol::push_history(&mut history, &chunk);
    }
    let h_ns = t1.elapsed().as_nanos();
    black_box(&history);
    emit_json("session_push_history_8k", h_iters, h_ns, "");

    // 3. ATTACH 4 MiB history replay setup cost (now O(1) cursor!)
    let attach_iters = 10_000u64;
    let t2 = Instant::now();
    for _ in 0..attach_iters {
        let cursor = black_box(&ring).attach_cursor(HISTORY_LIMIT);
        black_box(cursor);
    }
    emit_json(
        "session_attach_4mib_replay",
        attach_iters,
        t2.elapsed().as_nanos(),
        "",
    );

    // 4. Multi-client broadcast fanout (4 attached clients, 8 KiB chunk)
    let mut clients: Vec<Attached> = (0..4)
        .map(|_| {
            let (s, _p) = UnixStream::pair().expect("pair");
            s.set_nonblocking(true).expect("nb");
            Attached {
                stream: s,
                input: Vec::new(),
                cursor: ring.end(),
            }
        })
        .collect();
    let fan_iters = 2000u64;
    let t3 = Instant::now();
    for _ in 0..fan_iters {
        for c in &mut clients {
            if ring.end().saturating_sub(c.cursor) >= 32 * 1024 {
                c.cursor += chunk.len() as u64;
            }
        }
        gone.clear();
        broadcast(&mut ring, &clients, &chunk, &mut gone);
        assert!(gone.is_empty());
    }
    let fan_ns = t3.elapsed().as_nanos();
    black_box(&clients);
    emit_json("session_fanout_4_clients_8k", fan_iters, fan_ns, "");
}

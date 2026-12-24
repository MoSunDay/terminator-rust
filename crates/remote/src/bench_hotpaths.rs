//! Reproducible `--release` micro-benchmark for `remote::escape`.
//! Run with: `cargo test --release -p remote bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use crate::escape::{contains_shell_metachar, sh_quote_join, sh_single_quote};

fn emit_json(name: &str, iters: u64, total_ns: u128) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.4}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

#[test]
#[ignore]
fn bench_remote_escape_quote_and_scan() {
    let sample = "terminator-session attach production-build-worker-01 --title 'release build / workspace / long-description-payload'";
    let parts: Vec<String> = [
        "terminator-session",
        "attach",
        "production-build-worker-01",
        "--title",
        "it's a release build",
        "--cwd",
        "/home/dev/projects/terminator-rust/crates/remote",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    let iters = 20_000u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(contains_shell_metachar(black_box(sample)));
        black_box(sh_single_quote(black_box(sample)));
        black_box(sh_quote_join(black_box(&parts)));
    }
    emit_json(
        "remote_escape_quote_and_scan",
        iters,
        t0.elapsed().as_nanos(),
    );
}

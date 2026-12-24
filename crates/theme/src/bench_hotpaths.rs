//! Reproducible `--release` micro-benchmark for `theme` palette lookup.
//! Run with: `cargo test --release -p theme bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use crate::builtin::builtin_ref;

fn emit_json(name: &str, iters: u64, total_ns: u128) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.6}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

#[test]
#[ignore]
fn bench_theme_palette_lookup() {
    let names = [
        "dracula",
        "catppuccin-mocha",
        "tokyo-night",
        "gruvbox-dark",
        "one-dark",
        "solarized-light",
    ];
    let iters = 100_000u64;
    let t0 = Instant::now();
    for i in 0..iters {
        let name = black_box(names[(i as usize) % names.len()]);
        let pal = builtin_ref(name);
        black_box(pal);
    }
    emit_json("theme_palette_lookup", iters, t0.elapsed().as_nanos());
}

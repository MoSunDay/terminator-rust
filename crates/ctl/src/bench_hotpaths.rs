//! Reproducible `--release` micro-benchmarks for `ctl` procfs discovery.
//! Run with: `cargo test --release -p terminator-ctl bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use crate::procfs;

fn emit_json(name: &str, iters: u64, total_ns: u128) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.3}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

#[test]
#[ignore]
fn bench_ctl_procfs_find_opencoder() {
    let me = std::process::id() as i32;
    // Warmup
    let _ = procfs::find_opencoder(me);

    let iters = 100u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        let res = procfs::find_opencoder(me);
        black_box(res).ok();
    }
    emit_json("ctl_procfs_find_opencoder", iters, t0.elapsed().as_nanos());
}

#[test]
#[ignore]
fn bench_ctl_format_table_200() {
    let panes: Vec<ipc_proto::PaneInfo> = (1..=200u64)
        .map(|id| ipc_proto::PaneInfo {
            id,
            name: Some(format!("agent-{id:03}")),
            kind: "local".into(),
            osc_title: format!("cargo test workspace {id}"),
            cols: 120,
            rows: 40,
            pid: 10000 + id as i32,
            alive: true,
            exit: None,
            window: (id % 4) + 1,
        })
        .collect();
    let iters = 500u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        let tbl = crate::format::pane_table(black_box(&panes));
        black_box(tbl);
    }
    emit_json("ctl_format_table_200", iters, t0.elapsed().as_nanos());
}

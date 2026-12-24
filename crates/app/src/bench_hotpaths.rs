//! Reproducible `--release` micro-benchmarks for `terminator-rust` app hot paths.
//! Run with: `cargo test --release -p terminator-rust bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use egui::{Color32, Context, Pos2, Rect, Vec2};
use ipc_proto::{PaneSelector, Request};
use remote::PaneKind;
use vt_pane::task::{self as vtask, SessionOpts};
use vt_pane::term::{CellData, Color, Frame, FrameCursor};

use crate::ipc::handle as ipc_handle;
use crate::persist;
use crate::render::bg_runs;
use crate::render::colors::palette_of;
use crate::render::grid::{self, DrawArgs};
use crate::render::row_cache::{BakeKey, Cache, StyleKey};
use crate::state::{data, fresh_state, PaneMeta};

fn emit_json(name: &str, iters: u64, total_ns: u128) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.3}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

fn make_colorful_frame(cols: u16, rows: u16) -> Frame {
    let mut cells = Vec::with_capacity(rows as usize);
    for y in 0..rows {
        let mut row = Vec::with_capacity(cols as usize);
        for x in 0..cols {
            let band = (x / 5) as u8;
            let bg = Color {
                r: (band.wrapping_mul(29) ^ (y as u8).wrapping_mul(3)) % 240,
                g: (band.wrapping_mul(53)) % 240,
                b: (band.wrapping_mul(97)) % 240,
            };
            let ch = (b'A' + ((x + y) % 26) as u8) as char;
            row.push(CellData {
                text: ch.into(),
                fg: Some(Color {
                    r: 230,
                    g: 230,
                    b: 240,
                }),
                bg: Some(bg),
                bold: (x % 7) == 0,
                underline: (x % 19) == 0,
                ..CellData::default()
            });
        }
        cells.push(row);
    }
    let mut fr = Frame {
        cols,
        rows,
        cursor: FrameCursor {
            x: 0,
            y: 0,
            visible: true,
            pending_wrap: false,
            autowrap: true,
        },
        default_fg: Color {
            r: 220,
            g: 220,
            b: 220,
        },
        default_bg: Color {
            r: 24,
            g: 24,
            b: 32,
        },
        cursor_color: None,
        cells: cells.into(),
        has_blink: false,
        row_gens: vec![1; rows as usize],
        ..Frame::default()
    };
    vt_pane::term::refresh_hashes(&mut fr);
    fr
}

#[test]
#[ignore]
fn bench_ipc_list_and_capture() {
    let mut d = data(fresh_state(), Vec::new());
    let pane_count = 20usize;
    while d.st.panes.len() < pane_count {
        let cur = d.st.windows[0].tree.tabs[0].focused;
        let new_id = layout_tree::split_pane(
            &mut d.st.windows[0].tree,
            0,
            cur,
            layout_tree::Axis::Horizontal,
        )
        .expect("split");
        d.st.panes.insert(
            new_id,
            PaneMeta {
                kind: PaneKind::Local,
                manual_title: Some(format!("pane-{new_id}")),
                degraded: false,
            },
        );
    }
    let ids: Vec<u64> = d.st.panes.keys().copied().collect();
    for id in ids {
        let opts = SessionOpts::command(200, 60, vec!["true".into()]);
        let mut s = vtask::spawn_session(&opts).expect("session");
        for r in 0..60 {
            let line = format!(
                "\x1b[{};1H\x1b[32mline {r:02} pane {id}: benchmarking ipc list and capture throughput\x1b[0m",
                r + 1
            );
            s.term.vt_write(line.as_bytes());
        }
        let _ = vtask::frame_cached(&mut s);
        d.sess.map.insert(id, s);
    }

    // Sanity-check all 20 panes are listed
    match ipc_handle::execute(Request::List, Vec::new(), Vec::new(), &mut d) {
        ipc_proto::Response::List { panes } => assert_eq!(panes.len(), pane_count),
        other => panic!("unexpected list response: {other:?}"),
    }

    // 1. ipc::list over 20 panes (200x60)
    let list_iters = 50u64;
    let t0 = Instant::now();
    for _ in 0..list_iters {
        let resp = ipc_handle::execute(Request::List, Vec::new(), Vec::new(), &mut d);
        black_box(resp);
    }
    emit_json("ipc_list_20_panes", list_iters, t0.elapsed().as_nanos());

    // 2. ipc::capture over 1 pane (200x60, last 40 lines)
    let cap_iters = 200u64;
    let t1 = Instant::now();
    for _ in 0..cap_iters {
        let resp = ipc_handle::execute(
            Request::Capture {
                pane: PaneSelector::Id(1),
                lines: 40,
            },
            Vec::new(),
            Vec::new(),
            &mut d,
        );
        black_box(resp);
    }
    emit_json("ipc_capture_200x60", cap_iters, t1.elapsed().as_nanos());

    for s in d.sess.map.values_mut() {
        vtask::terminate(s);
    }
}

#[test]
#[ignore]
fn bench_bg_runs_colorful_200x60() {
    let fr = make_colorful_frame(200, 60);
    let default_fg = Color32::from_rgb(220, 220, 220);
    let sel_opaque = Color32::from_rgb(60, 90, 140);

    // Warmup
    let warm = bg_runs::bg_runs(&fr, default_fg, sel_opaque, 1.0);
    assert!(!warm.is_empty());

    let iters = 200u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        let runs = bg_runs::bg_runs(&fr, default_fg, sel_opaque, 1.0);
        black_box(runs);
    }
    emit_json("bg_runs_colorful_200x60", iters, t0.elapsed().as_nanos());
}

#[test]
#[ignore]
fn bench_render_scroll_200x60() {
    let ctx = Context::default();
    crate::ui::fonts::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let cell = grid::measure_cells(&ctx, 15.0);
    let pal = palette_of("dracula");
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0 * cell.w, 60.0 * cell.h));
    let mut fr = make_colorful_frame(200, 60);
    let mut cache = Cache::default();
    let painter = ctx.layer_painter(egui::LayerId::background());
    let style = StyleKey {
        rect,
        cell,
        font_size: 15.0,
        fill_alpha: 1.0,
        blink_on: true,
        pixels_per_point: 1.0,
        bake: BakeKey::for_context(&ctx),
        default_fg: fr.default_fg,
        default_bg: fr.default_bg,
        selection_bg: pal.selection_background,
    };

    // Warmup initial build + glyph atlas population
    let args = DrawArgs {
        fr: &fr,
        pal,
        cell,
        font_size: 15.0,
        cursor_alpha: 1.0,
        blink_on: true,
        fill_alpha: 1.0,
    };
    cache.paint(&ctx, &painter, 1, style, 1, &args);
    let _ = ctx.end_pass();

    let iters = 60u64;
    let mut total_ns = 0u128;
    for i in 0..iters {
        ctx.begin_pass(egui::RawInput::default());
        // Simulate 1-line terminal scroll: rows 1..60 shift to 0..59, bottom row new.
        fr.cells.rotate_left(1);
        fr.row_hashes.rotate_left(1);
        fr.bg_hashes.rotate_left(1);
        for (x, c) in fr.cells[59].iter_mut().enumerate() {
            c.text = ((b'a' + ((x + i as usize) % 26) as u8) as char).into();
        }
        let (rh, bh) = vt_pane::term::hash_row(&fr.cells[59]);
        fr.row_hashes[59] = rh;
        fr.bg_hashes[59] = bh;
        vt_pane::term::fold_frame_bg_hash(&mut fr);
        for g in fr.row_gens.iter_mut() {
            *g += 1;
        }
        let painter = ctx.layer_painter(egui::LayerId::background());
        let style = StyleKey {
            rect,
            cell,
            font_size: 15.0,
            fill_alpha: 1.0,
            blink_on: true,
            pixels_per_point: 1.0,
            bake: BakeKey::for_context(&ctx),
            default_fg: fr.default_fg,
            default_bg: fr.default_bg,
            selection_bg: pal.selection_background,
        };
        let args = DrawArgs {
            fr: &fr,
            pal,
            cell,
            font_size: 15.0,
            cursor_alpha: 1.0,
            blink_on: true,
            fill_alpha: 1.0,
        };
        let t0 = Instant::now();
        cache.paint(&ctx, &painter, 1, style, i + 2, &args);
        total_ns += t0.elapsed().as_nanos();
        cache.end_frame(&ctx);
        let _ = ctx.end_pass();
    }
    emit_json("render_scroll_200x60", iters, total_ns);
}

#[test]
#[ignore]
fn bench_persist_save_60hz_ui() {
    let st = fresh_state();
    let dir = std::env::temp_dir().join(format!("term-bench-persist-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.json");
    let writer = persist::writer::new_writer();

    let iters = 60u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        persist::writer::schedule(&writer, &path, &st);
    }
    let ns = t0.elapsed().as_nanos();
    persist::writer::flush(&writer);
    assert!(path.exists());
    let _ = std::fs::remove_dir_all(&dir);
    emit_json("persist_save_60hz_ui", iters, ns);
}

#[test]
#[ignore]
fn bench_render_chrome_galley_20_labels() {
    let ctx = egui::Context::default();
    crate::ui::fonts::install(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let labels: Vec<String> = (0..20)
        .map(|i| format!("workspace-tab-{i:02}: terminator-rust"))
        .collect();
    let font = egui::FontId::proportional(13.0);

    // Warmup
    let ep = crate::ui::galley_cache::epoch(&ctx);
    for l in &labels {
        let g = crate::ui::galley_cache::layout_no_wrap_with_epoch(&ctx, ep, l, font.clone());
        black_box(g);
    }

    let iters = 300u64;
    let ep = crate::ui::galley_cache::epoch(&ctx);
    let _warm =
        crate::ui::galley_cache::layout_batch_arc_with_epoch(&ctx, ep, font.clone(), &labels);
    let t0 = Instant::now();
    for _ in 0..iters {
        let out =
            crate::ui::galley_cache::layout_batch_arc_with_epoch(&ctx, ep, font.clone(), &labels);
        black_box(out);
    }
    let ns = t0.elapsed().as_nanos();
    let _ = ctx.end_pass();
    emit_json("render_chrome_galley_20_labels", iters, ns);
}

//! Reproducible `--release` micro-benchmarks for `vt-pane` hot paths.
//! Run with: `cargo test --release -p vt-pane bench_hotpaths -- --ignored --nocapture`

use std::hint::black_box;
use std::time::Instant;

use libghostty_vt::render::{CellIterator, RenderState, RowIterator};
use libghostty_vt::Terminal;

use crate::links;
use crate::term::{snapshot_frame_into, Frame};

fn emit_json(name: &str, iters: u64, total_ns: u128, extra: &str) {
    let us_per_iter = (total_ns as f64) / (iters as f64) / 1_000.0;
    println!(
        "BENCH_JSON:{{\"name\":\"{name}\",\"iters\":{iters},\"total_ms\":{:.3},\"us_per_iter\":{us_per_iter:.3}{extra}}}",
        (total_ns as f64) / 1_000_000.0
    );
}

fn fill_colorful_200x60(term: &mut Terminal<'static, 'static>) {
    for row in 0..60 {
        let line = format!(
            "\x1b[{};1H\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}mfn process_row_{row:02}(input: &str) -> Result<usize, Error> {{ /* \u{6C49}\u{5B57}\u{6D4B}\u{8BD5} */ let acc = input.len() * 42; Ok(acc + {row}) }}\x1b[0m",
            row + 1,
            (row * 7) % 255,
            (row * 13 + 80) % 255,
            200,
            (row * 3) % 40,
            (row * 5) % 40,
            24,
        );
        term.vt_write(line.as_bytes());
    }
}

#[test]
#[ignore]
fn bench_vt_snapshot_and_clone_200x60() {
    let mut term = Terminal::new(200, 60).expect("term");
    fill_colorful_200x60(&mut term);
    let mut rs = RenderState::new().expect("rs");
    let mut ri = RowIterator::new().expect("ri");
    let mut ci = CellIterator::new().expect("ci");
    let mut frame = Frame::default();

    // Warmup
    snapshot_frame_into(&mut term, &mut rs, &mut ri, &mut ci, &mut frame, true, None).unwrap();

    // 1. Full 200x60 snapshot (in-place reuse)
    let iters = 100u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        snapshot_frame_into(&mut term, &mut rs, &mut ri, &mut ci, &mut frame, true, None).unwrap();
        black_box(&frame);
    }
    emit_json(
        "vt_snapshot_full_200x60",
        iters,
        t0.elapsed().as_nanos(),
        "",
    );

    // 2. Frame clone (200x60)
    let clone_iters = 500u64;
    let t1 = Instant::now();
    for _ in 0..clone_iters {
        let cloned = black_box(&frame).clone();
        black_box(cloned);
    }
    emit_json(
        "vt_frame_clone_200x60",
        clone_iters,
        t1.elapsed().as_nanos(),
        "",
    );
}

#[test]
#[ignore]
fn bench_vt_links_long_wrapped_url() {
    let mut term = Terminal::new(120, 40).expect("term");
    let mut url = String::from("https://example.com/path/with/(nested)/");
    for i in 0..180 {
        url.push_str(&format!("seg{i:03}/"));
    }
    url.push_str("end))))))))))))))))))))))))))))))))))))))))");
    term.vt_write(url.as_bytes());
    let mut rs = RenderState::new().expect("rs");
    let mut ri = RowIterator::new().expect("ri");
    let mut ci = CellIterator::new().expect("ci");
    let mut frame = Frame::default();
    snapshot_frame_into(&mut term, &mut rs, &mut ri, &mut ci, &mut frame, true, None).unwrap();

    // Warmup & parity check against fallback Formatter path.
    let got_frame = links::at_frame(&term, &frame, 10, 0);
    let got_term = links::at(&term, 10, 0);
    assert!(got_frame.is_some());
    assert_eq!(got_frame, got_term);

    let iters = 2000u64;
    let t0 = Instant::now();
    for _ in 0..iters {
        let res = links::at_frame(&term, &frame, 10, 0);
        black_box(res);
    }
    emit_json(
        "vt_links_long_wrapped_url",
        iters,
        t0.elapsed().as_nanos(),
        "",
    );
}

#[test]
#[ignore]
fn bench_vt_scroll_and_click_200x60() {
    use crate::{mouse, task, viewport, SessionOpts};

    let opts = SessionOpts {
        cols: 200,
        rows: 60,
        argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
        env: Vec::new(),
        scrollback_lines: 2000,
        dark: true,
        wake: None,
    };
    let mut sess = task::spawn_session(&opts).expect("spawn");
    task::resize(&mut sess, 200, 60, 9, 18).expect("resize");
    // Feed 240 colorful lines directly into the terminal to populate scrollback.
    for row in 0..240 {
        let line = format!(
            "\x1b[38;2;{};{};200m\x1b[48;2;{};{};24mscroll_line_{row:03}: fn work(x: usize) -> usize {{ x * 31 + {row} }} // payload padding 0123456789abcdef\x1b[0m\r\n",
            (row * 7) % 255,
            (row * 13 + 80) % 255,
            (row * 3) % 40,
            (row * 5) % 40,
        );
        sess.term.vt_write(line.as_bytes());
    }
    task::invalidate_frame(&mut sess);
    let _ = task::frame_cached(&mut sess);

    // 1. 3-line viewport scrollback up/down + frame_cached
    let scroll_iters = 60u64;
    let t0 = Instant::now();
    for i in 0..scroll_iters {
        let delta = if i % 2 == 0 { -3 } else { 3 };
        viewport::scroll_by(&mut sess, delta);
        let fr = task::frame_cached(&mut sess);
        black_box(fr);
    }
    emit_json(
        "vt_scroll_3lines_200x60",
        scroll_iters,
        t0.elapsed().as_nanos(),
        "",
    );
    viewport::scroll_bottom(&mut sess);
    let _ = task::frame_cached(&mut sess);

    // 2. Plain left-click press + release on unselected pane + frame_cached
    // Alternate click position past repeat_distance so each iteration is a
    // single-click (not a multi-click burst).
    let click_iters = 50u64;
    let t1 = Instant::now();
    for i in 0..click_iters {
        let x = if i % 2 == 0 { 45.0 } else { 225.0 };
        mouse::select_press(&mut sess, x, 90.0).expect("press");
        mouse::select_release(&mut sess, x, 90.0).expect("release");
        let fr = task::frame_cached(&mut sess);
        black_box(fr);
    }
    emit_json(
        "vt_select_click_release_200x60",
        click_iters,
        t1.elapsed().as_nanos(),
        "",
    );

    // 3. 1000Hz intra-cell mouse motion under SGR any-motion tracking
    sess.term.vt_write(b"\x1b[?1003;1006h");
    let _ = mouse::encode_mouse(
        &mut sess,
        libghostty_vt::mouse::Action::Motion,
        None,
        libghostty_vt::key::Mods::empty(),
        45.0,
        90.0,
        false,
    );
    let mouse_iters = 5000u64;
    let t2 = Instant::now();
    for i in 0..mouse_iters {
        let px = 45.0 + (i % 7) as f32;
        let out = mouse::encode_mouse(
            &mut sess,
            libghostty_vt::mouse::Action::Motion,
            None,
            libghostty_vt::key::Mods::empty(),
            px,
            90.0,
            false,
        )
        .expect("mouse");
        black_box(out);
    }
    emit_json(
        "vt_mouse_move_1000hz",
        mouse_iters,
        t2.elapsed().as_nanos(),
        "",
    );
    task::terminate(&mut sess);
}

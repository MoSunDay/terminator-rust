//! Request handling: translate wire requests into actions on live state.
//!
//! Everything here runs on the UI thread (called from
//! [`super::server::drain`]) and therefore touches sessions directly.

use std::borrow::Cow;
use std::os::fd::OwnedFd;

use ipc_proto::{CaptureOut, PaneInfo, PaneSelector, Request, Response};
use layout_tree::PaneId;
use log::warn;
use remote::PaneKind;
use vt_pane::task as vtask;

use crate::session_map::SessionMap;
use crate::state::{AppState, Data};

/// Dispatch one request against the live app state. `fds`/`payload` are
/// the migration attachments (SCM_RIGHTS descriptors and per-leaf
/// snapshot blocks) and are empty for every ordinary request.
pub fn execute(req: Request, fds: Vec<OwnedFd>, payload: Vec<u8>, data: &mut Data) -> Response {
    match req {
        Request::List => list(&data.st, &mut data.sess),
        Request::Notice { pane } => match resolve(&data.st, &pane) {
            Ok(id) => {
                data.ui.notices.insert(id);
                Response::Noticed
            }
            Err(resp) => resp,
        },
        Request::Capture { pane, lines } => match resolve(&data.st, &pane) {
            Ok(id) => match data.sess.map.get_mut(&id) {
                Some(sess) => capture(sess, lines),
                None => Response::err(format!("pane {id} has no live session")),
            },
            Err(resp) => resp,
        },
        Request::Write {
            pane,
            text,
            bracketed,
        } => match resolve(&data.st, &pane) {
            Ok(id) => match data.sess.map.get_mut(&id) {
                Some(sess) => write(sess, &text, bracketed),
                None => Response::err(format!("pane {id} has no live session")),
            },
            Err(resp) => resp,
        },
        Request::MigrateOut { pane, target } => {
            crate::ipc::handle_migrate::migrate_out(data, pane, target)
        }
        Request::TabOffer { tab } => {
            crate::ipc::handle_migrate::tab_offer(data, tab, &payload, fds)
        }
    }
}

/// All panes in display order with live-session facts folded in; panes
/// without a session are still listed (zeros / empty fields).
fn list(st: &AppState, sess: &mut SessionMap) -> Response {
    let mut ordered: Vec<(PaneId, u64)> = Vec::with_capacity(st.panes.len());
    let mut tab_ids: Vec<PaneId> = Vec::with_capacity(8);
    for w in &st.windows {
        for tab in &w.tree.tabs {
            tab_ids.clear();
            layout_tree::pane_ids(&tab.root, &mut tab_ids);
            for &id in &tab_ids {
                ordered.push((id, w.id));
            }
        }
    }
    ordered.dedup_by_key(|(id, _)| *id);
    let mut panes = Vec::with_capacity(ordered.len());
    for (id, win_id) in ordered {
        let Some(meta) = st.panes.get(&id) else {
            continue;
        };
        let kind: Cow<'static, str> = match &meta.kind {
            PaneKind::Local => Cow::Borrowed("local"),
            PaneKind::Remote(t) => Cow::Owned(format!("remote:{}", t.host)),
        };
        let mut info = PaneInfo {
            id,
            name: meta.manual_title.clone(),
            kind,
            osc_title: String::new(),
            cols: 0,
            rows: 0,
            pid: 0,
            alive: false,
            exit: None,
            window: win_id,
        };
        if let Some(s) = sess.map.get(&id) {
            info.osc_title = vtask::title(s);
            info.pid = vtask::child_pid(s);
            info.exit = s.exit;
            info.alive = s.exit.is_none();
            let (cols, rows) = vtask::grid_size(s);
            info.cols = cols;
            info.rows = rows;
        }
        panes.push(info);
    }
    Response::List { panes }
}

/// Pump the session, read the cached frame (incremental, zero cache destruction)
/// and flatten the last `lines` rows to text.
fn capture(sess: &mut vt_pane::Session, lines: u32) -> Response {
    if let Err(e) = vtask::pump(sess) {
        warn!("ipc pump: {e}");
    }
    let exit = sess.exit;
    let frame = vtask::frame_cached(sess);
    Response::Capture(CaptureOut {
        text: frame_text(frame, lines),
        cols: frame.cols,
        rows: frame.rows,
        cursor_x: frame.cursor.x,
        cursor_y: frame.cursor.y,
        cursor_visible: frame.cursor.visible,
        exit,
    })
}

/// Raw or bracketed-paste-aware input injection.
fn write(sess: &mut vt_pane::Session, text: &str, bracketed: bool) -> Response {
    let result = if bracketed {
        vtask::paste(sess, text)
    } else {
        vtask::write(sess, text.as_bytes())
    };
    match result {
        Ok(()) => Response::Written { bytes: text.len() },
        Err(e) => Response::err(format!("write: {e}")),
    }
}

/// Visible screen as text: every row in order, each right-trimmed, keeping
/// only the last `lines` rows (0 -> empty string). Right-trims trailing empty/
/// blank cells BEFORE copying into a pre-sized byte buffer with single-byte
/// ASCII fast path.
pub fn frame_text(frame: &vt_pane::Frame, lines: u32) -> String {
    if lines == 0 || frame.cells.is_empty() {
        return String::new();
    }
    let keep = (lines as usize).min(frame.cells.len());
    let start = frame.cells.len() - keep;
    let mut out: Vec<u8> = Vec::with_capacity(keep * (usize::from(frame.cols) + 1));
    for (idx, row) in frame.cells[start..].iter().enumerate() {
        if idx > 0 {
            out.push(b'\n');
        }
        // Skip trailing empty or whitespace-only cells before copying.
        let mut end = row.len();
        while end > 0 {
            let b = row[end - 1].text.as_bytes();
            if b.is_empty() || (b.len() == 1 && b[0].is_ascii_whitespace()) {
                end -= 1;
            } else {
                break;
            }
        }
        let row_start = out.len();
        let mut has_non_ascii = false;
        for c in &row[..end] {
            let b = c.text.as_bytes();
            if b.len() == 1 {
                out.push(b[0]);
            } else if !b.is_empty() {
                has_non_ascii = true;
                out.extend_from_slice(b);
            }
        }
        // Handle rare trailing Unicode whitespace or multi-space grapheme cells.
        if has_non_ascii || end > 0 && row[end - 1].text.as_bytes().len() > 1 {
            // SAFETY: only valid UTF-8 slices & ASCII bytes were written.
            let s = unsafe { std::str::from_utf8_unchecked(&out[row_start..]) };
            let trimmed_len = s.trim_end().len();
            out.truncate(row_start + trimmed_len);
        }
    }
    // SAFETY: only valid UTF-8 `CellText` slices and ASCII bytes were written.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Map a selector to a pane id. Ids must exist in `st.panes` (membership in
/// a tab is not required); names must match exactly one pane.
pub(crate) fn resolve(st: &AppState, sel: &PaneSelector) -> Result<PaneId, Response> {
    match sel {
        PaneSelector::Id(id) => {
            if st.panes.contains_key(id) {
                Ok(*id)
            } else {
                Err(Response::err(format!("no pane with id {id}")))
            }
        }
        PaneSelector::Name(name) => {
            let hits: Vec<PaneId> = st
                .panes
                .iter()
                .filter(|(_, m)| m.manual_title.as_deref() == Some(name.as_str()))
                .map(|(id, _)| *id)
                .collect();
            match hits.as_slice() {
                [only] => Ok(*only),
                [] => Err(Response::err(format!(
                    "no pane named \"{name}\" (set one by double-clicking a pane title)"
                ))),
                many => Err(Response::err(format!(
                    "name \"{name}\" is ambiguous: panes {many:?}"
                ))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{data, fresh_state};
    use std::thread::sleep;
    use std::time::Duration;
    use vt_pane::{CellData, SessionOpts};

    /// `execute` with no migration attachments (fds/payload empty), the
    /// shape every ordinary request arrives in.
    fn exec(req: Request, d: &mut Data) -> Response {
        execute(req, Vec::new(), Vec::new(), d)
    }

    fn cell(t: &str) -> CellData {
        CellData {
            text: t.into(),
            ..Default::default()
        }
    }

    fn frame(rows: &[&str]) -> vt_pane::Frame {
        let mut f = vt_pane::Frame::default();
        for row in rows {
            f.cells
                .push(row.chars().map(|c| cell(&c.to_string())).collect());
        }
        f
    }

    #[test]
    fn frame_text_trims_tails_and_keeps_blanks() {
        let f = frame(&["  hi  ", "", "yo"]);
        assert_eq!(frame_text(&f, 10), "  hi\n\nyo");
        assert_eq!(frame_text(&f, 3), "  hi\n\nyo");
        assert_eq!(frame_text(&f, 2), "\nyo");
        assert_eq!(frame_text(&f, 1), "yo");
        assert_eq!(frame_text(&f, 0), "");
        // All-blank screen: rows survive as empty lines, not dropped.
        let blank = frame(&["", "  ", ""]);
        assert_eq!(frame_text(&blank, 10), "\n\n");
        assert_eq!(frame_text(&blank, 1), "");
    }

    #[test]
    fn notice_marks_existing_pane_once_and_rejects_unknown_pane() {
        let mut d = data(fresh_state(), vec![]);
        for _ in 0..2 {
            assert_eq!(
                exec(
                    Request::Notice {
                        pane: PaneSelector::Id(1)
                    },
                    &mut d
                ),
                Response::Noticed
            );
        }
        assert_eq!(d.ui.notices.len(), 1);
        assert!(d.ui.notices.contains(&1));
        assert!(matches!(
            exec(
                Request::Notice {
                    pane: PaneSelector::Id(999)
                },
                &mut d
            ),
            Response::Error { .. }
        ));
    }

    #[test]
    fn frame_text_joins_wide_char_spacers_invisibly() {
        // A CJK glyph spans two cells: the leading cell carries the char,
        // the trailing half is an EMPTY spacer (term.rs cell_data emits no
        // grapheme there). Flattening must not grow a phantom space
        // (interior spacer) nor drop the glyph (line-end spacer).
        let row = |cells: &[&str]| -> vt_pane::term::RowCells {
            cells.iter().map(|t| cell(t)).collect::<Vec<_>>().into()
        };
        let mut f = vt_pane::Frame::default();
        f.cells.push(row(&["a", "\u{6c49}", "", "b"])); // a 汉 b
        assert_eq!(frame_text(&f, 5), "a\u{6c49}b");
        f.cells[0] = row(&["\u{6c49}", ""]); // wide glyph at line end
        assert_eq!(frame_text(&f, 5), "\u{6c49}");
        f.cells[0] = row(&["x", "\u{5b57}", "", "  "]);
        assert_eq!(frame_text(&f, 5), "x\u{5b57}", "EOL spacers/spaces trim");
        // two wide glyphs back to back: 4 cells -> 2 chars
        f.cells[0] = row(&["\u{6c49}", "", "\u{5b57}", ""]);
        assert_eq!(frame_text(&f, 5), "\u{6c49}\u{5b57}");
    }

    #[test]
    fn capture_roundtrips_cjk_over_a_real_pty() {
        let opts = SessionOpts {
            cols: 80,
            rows: 6,
            argv: vec!["cat".into()],
            env: vec![],
            scrollback_lines: 100,
            dark: true,
            wake: None,
        };
        let sess = match vtask::spawn_session(&opts) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skip: {e}");
                return;
            }
        };
        let mut d = data(fresh_state(), vec![]);
        d.sess.map.insert(1, sess);
        let _ = exec(
            Request::Write {
                pane: PaneSelector::Id(1),
                text: "\u{6c49}\u{5b57}\n".into(),
                bracketed: false,
            },
            &mut d,
        );
        // cat echoes the bytes; poll until the frame shows them, then pin
        // the exact line: one leading cell + one empty spacer per glyph.
        let mut text = String::new();
        for _ in 0..200 {
            match exec(
                Request::Capture {
                    pane: PaneSelector::Id(1),
                    lines: 6,
                },
                &mut d,
            ) {
                Response::Capture(out) => {
                    text = out.text;
                    if text.contains("\u{6c49}") {
                        break;
                    }
                }
                other => panic!("capture: {other:?}"),
            }
            sleep(Duration::from_millis(10));
        }
        assert!(
            text.lines().any(|l| l.trim_end() == "\u{6c49}\u{5b57}"),
            "exact CJK line missing: {text:?}"
        );
        let mut s = d.sess.map.remove(&1).unwrap();
        vtask::terminate(&mut s);
    }

    #[test]
    fn write_capture_list_roundtrip() {
        let opts = SessionOpts {
            cols: 80,
            rows: 10,
            argv: vec!["cat".into()],
            env: vec![],
            scrollback_lines: 100,
            dark: true,
            wake: None,
        };
        let sess = match vtask::spawn_session(&opts) {
            Ok(s) => s,
            Err(e) => {
                // CI without a usable pty: skip rather than fail.
                eprintln!("skip: {e}");
                return;
            }
        };
        let mut d = data(fresh_state(), vec![]);
        d.st.panes.get_mut(&1).unwrap().manual_title = Some("t1".into());
        d.sess.map.insert(1, sess);

        let w = exec(
            Request::Write {
                pane: PaneSelector::Name("t1".into()),
                text: "hello\n".into(),
                bracketed: false,
            },
            &mut d,
        );
        assert_eq!(w, Response::Written { bytes: 6 });

        // cat echoes the input back; poll until the frame shows it.
        let mut text = String::new();
        for _ in 0..200 {
            match exec(
                Request::Capture {
                    pane: PaneSelector::Id(1),
                    lines: 10,
                },
                &mut d,
            ) {
                Response::Capture(out) => {
                    assert_eq!((out.cols, out.rows), (80, 10));
                    text = out.text;
                    if text.contains("hello") {
                        break;
                    }
                }
                other => panic!("capture: {other:?}"),
            }
            sleep(Duration::from_millis(10));
        }
        assert!(text.contains("hello"), "capture text: {text:?}");

        match exec(Request::List, &mut d) {
            Response::List { panes } => {
                let p = panes.iter().find(|p| p.id == 1).unwrap();
                assert_eq!(p.name.as_deref(), Some("t1"));
                assert_eq!(p.kind, "local");
                assert_ne!(p.pid, 0);
                assert!(p.alive);
                assert_eq!(p.exit, None);
            }
            other => panic!("list: {other:?}"),
        }

        let bad = exec(
            Request::Write {
                pane: PaneSelector::Name("nope".into()),
                text: "x".into(),
                bracketed: false,
            },
            &mut d,
        );
        assert!(
            matches!(bad, Response::Error { .. }),
            "unknown name must error: {bad:?}"
        );

        let mut s = d.sess.map.remove(&1).unwrap();
        vtask::terminate(&mut s);
    }

    #[test]
    fn list_tags_each_pane_with_its_owning_window() {
        // Two windows, one pane each (ids from the global budget); `list`
        // must report the owning window id per pane, never a mixed bag.
        let mut st = fresh_state();
        st.panes.get_mut(&1).unwrap().manual_title = Some("root".into());
        let mut aux = layout_tree::new_tree("aux");
        layout_tree::close_tab(&mut aux, 0);
        st.windows.push(crate::state::WindowState {
            id: 2,
            tree: aux,
            ui: crate::state::window_ui(),
        });
        let wi = st.windows.len() - 1;
        st.seed_alloc(wi);
        let tab = layout_tree::new_tab(&mut st.windows[wi].tree, "aux");
        let pane = st.windows[wi].tree.tabs[tab].focused;
        st.panes
            .insert(pane, crate::state::new_pane_meta(PaneKind::Local));
        st.collect_alloc();
        let mut d = data(st, vec![]);
        match exec(Request::List, &mut d) {
            Response::List { panes } => {
                assert_eq!(panes.len(), 2);
                let by_window: Vec<(u64, u64)> = panes
                    .iter()
                    .map(|p| (p.id, p.window))
                    .collect::<std::collections::BTreeMap<_, _>>()
                    .into_iter()
                    .collect();
                assert_eq!(by_window, vec![(1, 1), (2, 2)], "pane -> owning window id");
            }
            other => panic!("list: {other:?}"),
        }
    }
}

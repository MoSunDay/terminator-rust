use super::*;
use crate::state::{fresh_state, split_tree_pane, ui_state};
use std::time::Duration;
use vt_pane::{task as vtask, SessionOpts};

/// A real short-lived session that has already exited.
fn dead_session(status: i32) -> vt_pane::Session {
    let code = status.to_string();
    let opts = SessionOpts {
        cols: 10,
        rows: 5,
        argv: vec!["/bin/sh".into(), "-c".into(), format!("exit {code}")],
        env: Vec::new(),
        scrollback_lines: 100,
        dark: true,
        wake: None,
    };
    let mut s = vtask::spawn_session(&opts).expect("spawn sh");
    for _ in 0..250 {
        let _ = vtask::pump(&mut s);
        if s.exit.is_some() {
            assert_eq!(s.exit, Some(status));
            return s;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("test session never exited");
}

/// One window, one tab, panes 1|2 split, both with live meta.
fn split_state() -> (AppState, SessionMap, UiState) {
    let mut st = fresh_state();
    let _ = split_tree_pane(&mut st, 0, 1, Axis::Vertical);
    (st, session_map::session_map(), ui_state())
}

/// Mark a pane's session as exited past the grace window.
fn ripen(sess: &mut SessionMap, pane: PaneId, status: i32) {
    sess.map.insert(pane, dead_session(status));
    sess.exited_seen.insert(
        pane,
        Instant::now() - session_map::EXIT_GRACE - Duration::from_millis(50),
    );
}

#[test]
fn exited_pane_closes_after_grace_and_keeps_sibling() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    ripen(&mut sess, 1, 0);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(dirty, "state change must be persisted");
    assert!(!st.panes.contains_key(&1), "corpse pane removed");
    assert!(!sess.map.contains_key(&1), "corpse session removed");
    assert!(!sess.exited_seen.contains_key(&1));
    assert!(st.panes.contains_key(&2), "sibling untouched");
    assert_eq!(st.windows[0].tree.tabs.len(), 1);
    assert!(!ui.quitting);
    assert_eq!(st.active, 0, "active pointer restored");
}

#[test]
fn exit_within_grace_lingers_one_cycle() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    sess.map.insert(1, dead_session(0)); // first sight: no seen-marker yet
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(
        st.panes.contains_key(&1),
        "pane must survive the first frame after the exit"
    );
    assert!(sess.exited_seen.contains_key(&1), "exit was timestamped");
    // Instantly die + instantly close would fork-loop the respawn.
}

#[test]
fn last_pane_exit_quits_the_app() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    // remove pane 2's tab membership by closing via the tree directly
    let _ = layout_tree::close_pane(&mut st.windows[0].tree, 0, 2);
    st.panes.remove(&2);
    ripen(&mut sess, 1, 0);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(st.windows[0].tree.tabs.is_empty());
    assert!(ui.quitting, "only window + last pane => quit");
}

/// A non-degraded remote pane kind (the only one auto_degrade owns).
fn remote_kind() -> PaneKind {
    PaneKind::Remote(remote::RemoteTarget {
        label: "lab".to_string(),
        host: "localhost".to_string(),
        user: None,
        port: None,
        session_name: "e2e".to_string(),
    })
}

#[test]
fn exit42_marker_is_left_for_auto_degrade() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    if let Some(m) = st.panes.get_mut(&1) {
        m.kind = remote_kind();
    }
    ripen(&mut sess, 1, EXIT_NO_KEEPER);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(st.panes.contains_key(&1), "degrade path owns exit 42");
    assert!(sess.map.contains_key(&1));
    assert!(
        !sess.exited_seen.contains_key(&1),
        "keep-alive pane holds no grace deadline (zero-delay wake spin)"
    );
}

/// Keep-alive panes (remote connection drop waiting for `reconnect`)
/// are kept AND must not hold an `exited_seen` entry.
#[test]
fn disconnect_pane_is_kept_without_a_grace_deadline() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    if let Some(m) = st.panes.get_mut(&1) {
        m.kind = remote_kind();
    }
    ripen(&mut sess, 1, remote::EXIT_SSH_FAIL);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(
        st.panes.contains_key(&1),
        "disconnect pane is kept for reattachment"
    );
    assert!(sess.map.contains_key(&1));
    assert!(
        !sess.exited_seen.contains_key(&1),
        "no overdue grace -> no Duration::ZERO cadence wake"
    );
}

/// Exit 42 from anything auto_degrade can NOT act on (local shell,
/// already-degraded remote) is just a dead shell: auto-close it.
#[test]
fn local_exit42_closes_like_any_dead_shell() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    ripen(&mut sess, 1, EXIT_NO_KEEPER);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(
        !st.panes.contains_key(&1),
        "local exit 42 is no degrade marker"
    );
    assert!(!sess.map.contains_key(&1));
    assert!(st.panes.contains_key(&2), "sibling untouched");
}

#[test]
fn degraded_remote_exit42_closes() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    if let Some(m) = st.panes.get_mut(&1) {
        m.kind = remote_kind();
        m.degraded = true;
    }
    ripen(&mut sess, 1, EXIT_NO_KEEPER);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert!(!st.panes.contains_key(&1), "already degraded, no hand-off");
    assert!(!sess.map.contains_key(&1));
}

#[test]
fn secondary_last_exit_removes_only_that_window() {
    let (mut st, mut sess, mut ui) = split_state();
    let mut dirty = false;
    crate::windows::spawn(&mut st, &mut sess, &mut dirty);
    assert_eq!(st.windows.len(), 2);
    let gone = layout_tree::sorted_pane_ids(&st.windows[1].tree.tabs[0].root)[0];
    ripen(&mut sess, gone, 0);
    close_exited(&mut st, &mut sess, &mut ui, &mut dirty);
    assert_eq!(st.windows.len(), 1, "secondary removed itself");
    assert!(!ui.quitting, "root keeps the app alive");
    assert!(st.panes.contains_key(&1) && st.panes.contains_key(&2));
    assert_eq!(st.focus, 0, "focus retargeted to root");
}

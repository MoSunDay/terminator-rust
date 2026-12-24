//! Secondary OS windows: egui immediate viewports driven from the root
//! window's render pass (eframe native registers the immediate-viewport
//! renderer, so these are real OS windows). Each window owns a
//! [`WindowState`] (its own tab tree + scoped UI state); pane ids stay
//! unique across windows via the global `next_pane_id` budget.

use egui::{ViewportBuilder, ViewportId};

use crate::app_icon;
use crate::input;
use crate::render;
use crate::session_map::SessionMap;
use crate::state::{new_pane_meta, window_ui, AppState, Data, WindowState};
use crate::ui;
use layout_tree::PaneId;
use remote::PaneKind;

/// Initial geometry for a spawned window: a cascade offset from the root so
/// both windows stay visible even without a window manager. The shell's OSC
/// title sequence re-titles it as soon as its pane emits one.
pub fn builder_for(w: &WindowState) -> ViewportBuilder {
    // Icon is per-viewport: winit/eframe do NOT inherit the root window's
    // icon to immediate (secondary) viewports, so attach it here too.
    app_icon::with_icon(
        ViewportBuilder::default()
            .with_title(format!("terminator-rust #{}", w.id))
            .with_inner_size([900.0, 600.0])
            // Same GPU-surface-size cap as the root window (see
            // render::surface_guard): oversized windows abort in wgpu.
            .with_max_inner_size(render::surface_guard::safe_cap_points(
                render::surface_guard::FALLBACK_MAX_TEXTURE_SIDE,
                1.0,
            ))
            .with_position([(60 + w.id * 40) as f32, (40 + w.id * 30) as f32])
            // Match the root shell: borderless + transparent surface (the
            // tab strip is the drag surface; the pane/chrome fills still
            // apply `settings.opacity`).
            .with_decorations(false)
            .with_transparent(true),
    )
}

/// Ctrl+Shift+N: append a new OS window with one fresh shell tab. Pane ids
/// come from the global budget - the `new_tree` seed tab is dropped first
/// because its pane id 1 would collide with window 1's pane.
pub fn spawn(st: &mut AppState, sess: &mut SessionMap, dirty: &mut bool) {
    let id = st.next_window_id;
    st.next_window_id += 1;
    let mut tree = layout_tree::new_tree("");
    layout_tree::close_tab(&mut tree, 0);
    layout_tree::ensure_next_pane_id(&mut tree, st.next_pane_id);
    let tab = layout_tree::new_tab(&mut tree, "shell");
    st.windows.push(WindowState {
        id,
        tree,
        ui: window_ui(),
    });
    st.collect_alloc();
    let wi = st.windows.len() - 1;
    let Some(pane) = st
        .windows
        .get(wi)
        .and_then(|w| w.tree.tabs.get(tab).map(|t| t.focused))
    else {
        return;
    };
    st.panes.insert(pane, new_pane_meta(PaneKind::Local));
    crate::actions::spawn_pane(st, sess, pane);
    st.focus = wi;
    *dirty = true;
}

/// Drop secondary window `idx` entirely: terminate its panes and fix up
/// focus/active. The root window (0) is only removed by app shutdown.
pub fn remove_window(d: &mut Data, idx: usize) {
    if idx == 0 {
        return;
    }
    let Some(w) = d.st.windows.get(idx) else {
        return;
    };
    let gone_id = w.id;
    let panes: Vec<PaneId> = w
        .tree
        .tabs
        .iter()
        .flat_map(|t| layout_tree::sorted_pane_ids(&t.root))
        .collect();
    for pane in panes {
        d.st.panes.remove(&pane);
        crate::session_map::forget_pane(&mut d.sess, pane);
    }
    d.ui.screens.outer.remove(&gone_id);
    d.ui.screens.strip.remove(&gone_id);
    if d.ui
        .xdrag
        .as_ref()
        .is_some_and(|x| x.source == gone_id || x.over == Some(gone_id))
    {
        d.ui.xdrag = None;
        d.ui.pointer_screen = None;
    }
    d.st.windows.remove(idx);
    d.st.retarget_after_remove(idx);
    d.dirty = true;
}

/// Render the body of window `idx` into `ui` (root or a secondary
/// viewport): keyboard handling for THIS viewport's input, the tab bar,
/// and the pane area. `st.active` points at `idx` for the duration so
/// every `st.win*()` helper resolves into this window's tree.
pub fn render(ui: &mut egui::Ui, d: &mut Data, idx: usize) {
    let Some(id) = d.st.windows.get(idx).map(|w| w.id) else {
        return;
    };
    // Pacing aggregation: every viewport pass (root AND secondaries all
    // land here) folds its focus/minimized state so a FOCUSED secondary
    // keeps the focus floor even while the root is unfocused, and only
    // ALL-minimized trips the hidden heartbeat. Missing observations
    // bias toward latency (focused + visible).
    let (v_focused, v_minimized, v_occluded) = ui.ctx().input(|i| {
        (
            i.viewport().focused,
            i.viewport().minimized,
            i.viewport().occluded,
        )
    });
    render::cadence::report_viewport(
        v_focused,
        render::cadence::viewport_hidden(v_minimized, v_occluded),
    );
    // Window outline target: capture the full rect BEFORE the panels
    // below partition it (the border is painted at the end of the pass).
    let win_rect = ui.max_rect();
    d.st.active = idx;
    // Input in a SECONDARY viewport never passes through the root pass,
    // so the root's interaction mark cannot see it. Without this the CPU
    // governor paces the secondary's output wakes to the ~1fps budget
    // floor while the user is typing there.
    if ui
        .ctx()
        .input(|i| !i.events.is_empty() || i.pointer.any_down())
    {
        render::frame_cpu::mark_interaction();
    }
    // Which window does the user consider "the" terminal? The IPC drain and
    // inspector between render passes act on the focused window.
    let focused_now = ui.ctx().input(|i| i.viewport().focused == Some(true));
    if focused_now && d.st.focus != idx {
        // Focus gain is human intent: open the latency window before the
        // first output frame of a return to this window.
        render::frame_cpu::mark_interaction();
    }
    if focused_now {
        d.st.focus = idx;
        crate::attention::acknowledge_active(&d.st, &mut d.ui, idx);
    }
    crate::attention::discard_closed(&d.st, &mut d.ui);
    // A press inside a window the WM hasn't focused (yet) activates it
    // explicitly: chrome/title-bar clicks can be eaten by WM focus
    // policy or a pending move-grab, but a programmatic activation
    // request (winit _NET_ACTIVE_WINDOW) always lands. Any click
    // anywhere in the window - pane, chips, bare chrome - must bring
    // it to the foreground.
    if ui
        .ctx()
        .input(|i| i.viewport().focused == Some(false) && i.pointer.any_pressed())
    {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
    }
    input::keyboard::handle(ui.ctx(), &mut d.st, &mut d.sess, &mut d.ui, &mut d.dirty);
    // Closing this window's last pane removes the window mid-pass: stop
    // instead of rendering the next window's tree into this viewport.
    if d.st.windows.get(idx).map(|w| w.id) != Some(id) {
        return;
    }
    let pal = render::colors::palette_of(&d.st.theme_name);
    let opacity = d.st.settings.opacity;
    let chrome = render::colors::with_opacity(
        render::colors::to_c32(render::colors::chrome_bg(pal)),
        opacity,
    );
    let page_bg = render::colors::with_opacity(render::colors::to_c32(pal.background), opacity);
    // The tab bar is always on (Chrome-style): chips + "+" + the edge
    // cells show even with a single tab.
    egui::Panel::top("tab_bar")
        .frame(egui::Frame::NONE.fill(chrome))
        .show(ui, |ui| ui::tabs::bar(ui, d));
    // The bar stage can also remove this window mid-pass: releasing a
    // cross-window chip drag on another window's strip drops the SOURCE
    // window when that tab was its last. Without this guard screen()
    // would lay out whichever window now sits at this index into the
    // dying viewport - resizing its panes to the dying geometry.
    if d.st.windows.get(idx).map(|w| w.id) != Some(id) {
        return;
    }
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(page_bg))
        .show(ui, |panel| render::screen::screen(panel, d, win_rect));
    // screen() can also remove this window mid-pass (pane header X, context
    // menu Close pane, or dead-pane click on the last pane): never run IME or
    // resize strips against whichever sibling shifted into slot `idx`.
    if d.st.windows.get(idx).map(|w| w.id) != Some(id) {
        return;
    }
    // IME anchor sync last: screen() just refreshed the focused pane's
    // cursor rect. A no-op while a rename editor owns the keyboard.
    input::ime::sync(ui.ctx(), d, idx);
    // Window-definition hairline: a faint 1px inner edge so the window's
    // extent still reads against a same-colored desktop. Painted last so
    // it sits above every panel fill.
    ui.painter().rect_stroke(
        win_rect,
        0.0,
        egui::Stroke::new(
            1.0,
            render::colors::with_opacity(
                render::colors::to_c32(render::colors::hairline(pal)),
                opacity,
            ),
        ),
        egui::StrokeKind::Inside,
    );
    // Borderless resize handles: registered last so they sit above every
    // widget and steal edge presses from the chrome/panes below.
    if let Some(w) = d.st.windows.get_mut(idx) {
        input::resize::strips(ui, w.id, win_rect, &mut w.ui.edge);
    }
}

/// Drive every secondary window as an immediate viewport. Removal (WM close
/// or last-pane close) shrinks the list; re-check the slot instead of
/// advancing so no window is skipped.
pub fn render_secondaries(ctx: &egui::Context, d: &mut Data) {
    let mut i = 1;
    while i < d.st.windows.len() {
        let id = d.st.windows[i].id;
        let builder = builder_for(&d.st.windows[i]);
        let mut wm_close = false;
        ctx.show_viewport_immediate(ViewportId(egui::Id::new(id)), builder, |ui, _class| {
            render::surface_guard::apply(ui.ctx());
            if ui.ctx().input(|inp| inp.viewport().close_requested()) {
                wm_close = true;
            }
            render(ui, d, i);
            // Re-locate `id` by identity: an earlier window could have been
            // dropped mid-pass, shifting `id` down in `d.st.windows`.
            if let Some(cur) = d.st.windows.iter().position(|w| w.id == id) {
                d.st.active = cur;
                ui::inspector::show(ui.ctx(), d, cur);
                // Registered AFTER the inspector so the modal sits on top.
                ui::close_dialog::show(ui.ctx(), d, cur);
            }
        });
        match d.st.windows.iter().position(|w| w.id == id) {
            Some(cur) if wm_close => {
                remove_window(d, cur);
                i = cur.min(i);
            }
            Some(cur) => {
                i = cur + 1;
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::fresh_state;

    #[test]
    fn spawn_pushes_window_with_global_pane_ids() {
        let mut st = fresh_state();
        let mut sess = crate::session_map::session_map();
        let mut dirty = false;
        spawn(&mut st, &mut sess, &mut dirty);
        assert_eq!(st.windows.len(), 2);
        assert!(st.windows[1].id >= 2);
        let ids: Vec<PaneId> = st
            .windows
            .iter()
            .flat_map(|w| w.tree.tabs.iter())
            .flat_map(|t| layout_tree::sorted_pane_ids(&t.root))
            .collect();
        assert_eq!(ids.len(), 2, "one pane per window");
        assert_ne!(ids[0], ids[1], "pane ids must be globally unique");
        assert_eq!(st.focus, 1);
        assert!(dirty);
    }

    #[test]
    fn remove_window_terminates_panes_and_retargets() {
        let mut st = fresh_state();
        let mut sess = crate::session_map::session_map();
        let mut dirty = false;
        spawn(&mut st, &mut sess, &mut dirty);
        let gone: Vec<PaneId> = layout_tree::sorted_pane_ids(&st.windows[1].tree.tabs[0].root);
        let mut d = crate::state::data(st, Vec::new());
        remove_window(&mut d, 1);
        assert_eq!(d.st.windows.len(), 1);
        assert_eq!(d.st.focus, 0);
        for p in gone {
            assert!(!d.st.panes.contains_key(&p));
        }
    }
}

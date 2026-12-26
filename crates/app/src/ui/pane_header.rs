//! Per-pane header strip: title, rename, badges, close button and the
//! pane context menu.

use std::borrow::Cow;
use std::collections::BTreeMap;

use egui::{FontId, Id, Key, Rect, Sense, TextEdit, Ui, Vec2};
use layout_tree::PaneId;
use theme::Palette;

use crate::actions;
use crate::render::colors::{self, to_c32};
use crate::session_map::SessionMap;
use crate::state::{
    effective_title, AppState, PaneAction, PaneDrag, PaneMeta, UiState, WindowState,
};
use crate::ui::{chrome, galley_cache};

/// None when the candidate manual title is acceptable: names must be
/// unique (control-socket addressing), not digits-only (reserved for
/// pane ids in ctl's untagged PaneSelector) and not `--`-prefixed
/// (ctl parses those as unknown flags, so the pane becomes
/// unaddressable).
fn reject_reason(
    panes: &BTreeMap<PaneId, PaneMeta>,
    value: &str,
    pane: PaneId,
) -> Option<&'static str> {
    if value.is_empty() {
        return None;
    }
    if value.chars().all(|c| c.is_ascii_digit()) {
        return Some("digits-only names are reserved for pane ids");
    }
    if value.starts_with("--") {
        return Some("names starting with -- parse as ctl flags");
    }
    if crate::state::manual_title_taken(panes, value, pane) {
        return Some("another pane already uses this name");
    }
    None
}

/// Draw the header for `pane` in `rect` (full width, header_h tall - the
/// chrome metrics scale that height with the terminal font size).
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    pane: PaneId,
    tab: usize,
    st: &mut AppState,
    sess: &mut SessionMap,
    uist: &mut UiState,
    pal: &Palette,
    m: &chrome::Metrics,
    galley_ep: galley_cache::ChromeEpoch,
    dirty: &mut bool,
) {
    let focused = st
        .win()
        .and_then(|w| w.tree.tabs.get(tab))
        .is_some_and(|t| t.focused == pane);
    let meta = st.panes.get(&pane);
    let exit = crate::session_map::exit_code(sess, pane);
    let reconnecting = crate::actions::reconnect::pending(sess, pane);
    let degraded = meta.is_some_and(|m| m.degraded);

    // Borderless window: the header strip doubles as a drag handle.
    // Registered first so the title/buttons on top keep their clicks
    // (egui hit-test prefers the topmost widget; drags fall through to
    // this background).
    let drag = ui.interact(rect, Id::new("pane_header_drag").with(pane), Sense::DRAG);
    // A primary press on the header becomes a pane MOVE (drop target
    // tracked per frame in screen() and tabs.rs) whenever the tab has
    // another pane to rearrange against, the window has another tab to
    // migrate this lone pane into, or Ctrl forces it; only a lone pane
    // in the window's sole tab keeps the OS-window drag. Never while a
    // pane or tab drag already owns the pointer.
    let pane_dragging = st
        .win()
        .is_some_and(|w| w.ui.pane_drag.is_some_and(|pd| pd.pane == pane));
    let (tab_panes, tab_count) = st
        .win()
        .map(|w| {
            let panes = w
                .tree
                .tabs
                .get(tab)
                .map(|t| layout_tree::pane_count(&t.root))
                .unwrap_or(1);
            (panes, w.tree.tabs.len())
        })
        .unwrap_or((1, 1));
    let rearranges = header_starts_pane_move(ui.input(|i| i.modifiers.ctrl), tab_panes, tab_count);
    if rearranges {
        if drag.drag_started_by(egui::PointerButton::Primary)
            && st
                .win()
                .is_none_or(|w| w.ui.pane_drag.is_none() && w.ui.tab_drag.is_none())
        {
            if let Some(w) = st.win_mut() {
                w.ui.pane_drag = Some(PaneDrag {
                    pane,
                    target: None,
                    dwell: None,
                });
                w.ui.zoom = false;
            }
        }
    } else {
        // Lone-pane header = window title bar: window move only after a
        // REAL drag (ui::arm_window_drag) so clicks keep activating.
        let dragging = drag.dragged_by(egui::PointerButton::Primary);
        let delta = drag.drag_delta().length();
        let down = ui.input(|i| i.pointer.any_down());
        let fresh = ui.input(|i| i.pointer.any_pressed());
        if let Some(w) = st.win_mut() {
            crate::ui::arm_window_drag(
                ui.ctx(),
                &mut w.ui.window_move_armed,
                &mut w.ui.window_move_travel,
                dragging,
                delta,
                down,
                fresh,
            );
        }
    }
    if pane_dragging {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if drag.hovered() && rearranges {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    // Quiet chrome: the header is a flat chrome strip (the focused pane is
    // already framed by its accent stroke) with a hairline over the
    // content; focus reads through the title color AND a faint accent
    // tint on the fill. Top corners round to meet the pane card stroke.
    let header_fill = if focused {
        colors::focus_header(pal)
    } else {
        colors::chrome_bg(pal)
    };
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius {
            nw: crate::render::tokens::R_MD,
            ne: crate::render::tokens::R_MD,
            sw: 0,
            se: 0,
        },
        colors::with_opacity(to_c32(header_fill), st.settings.opacity),
    );
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(
            1.0,
            colors::with_opacity(to_c32(colors::hairline(pal)), st.settings.opacity),
        ),
    );

    // Badges (right of the title area, before the buttons).
    let mut badges: [Option<Cow<'static, str>>; 2] = [None, None];
    let mut badge_n = 0usize;
    if degraded {
        badges[badge_n] = Some(Cow::Borrowed("ssh"));
        badge_n += 1;
    }
    if reconnecting {
        badges[badge_n] = Some(Cow::Borrowed("reconnecting"));
        badge_n += 1;
    } else if let Some(code) = exit {
        badges[badge_n] = Some(Cow::Owned(format!("exit {code}")));
        badge_n += 1;
    }

    let btn_w = m.header_btn + 8.0 * m.s;
    let badge_w: f32 = badges[..badge_n]
        .iter()
        .flatten()
        .map(|b| (26.0 + b.len() as f32 * 6.5) * m.s)
        .sum();
    // Narrow panes (vertical split + wide badges at a big font size)
    // would push the title's right edge past its left: clamp so the
    // rect stays well-formed and centering holds.
    let title_right = (rect.right() - btn_w - badge_w - 8.0 * m.s).max(rect.left() + 8.0 * m.s);
    let title_rect = Rect::from_min_max(
        rect.min + Vec2::new(8.0 * m.s, 2.0 * m.s),
        egui::pos2(title_right, rect.bottom() - 2.0),
    );

    let editing = st
        .win()
        .is_some_and(|w| w.ui.pane_edit.as_ref().is_some_and(|(p, _)| *p == pane));
    if editing {
        // The editor buffer lives in the window ui while validation needs
        // the pane map: field-split AppState for disjoint borrows.
        let wi = st.active_idx();
        let AppState { panes, windows, .. } = st;
        let Some(WindowState { ui: wui, .. }) = windows.get_mut(wi) else {
            return;
        };
        let buf = match wui.pane_edit.as_mut() {
            Some((_, b)) => b,
            None => return,
        };
        let edit_id = Id::new("pane_rename_edit").with(pane);
        crate::ui::focus_rename_editor(ui.ctx(), edit_id);
        ui.put(
            title_rect,
            TextEdit::singleline(buf)
                .id(edit_id)
                .desired_width(title_rect.width()),
        );
        // egui TextEdit keeps focus on Escape, so react to the keys
        // directly instead of waiting for lost_focus.
        let confirm = ui.input(|i| i.key_pressed(Key::Enter));
        // A rejected editor keeps focus (and with it the whole keyboard):
        // any click outside the field closes it, or the app is stuck.
        let outside = ui.input(|i| {
            i.pointer.any_click()
                && i.pointer
                    .interact_pos()
                    .is_none_or(|p| !title_rect.contains(p))
        });
        let cancel = ui.input(|i| i.key_pressed(Key::Escape)) || outside;
        if confirm || cancel {
            // Manual titles are the control-socket addressing key: reject
            // duplicates; pure digits would parse as a pane Id in ctl's
            // untagged PaneSelector. Keep the editor open and say why.
            let reason = if confirm {
                reject_reason(panes, buf.trim(), pane)
            } else {
                None
            };
            if reason.is_none() {
                if confirm {
                    let value = buf.trim().to_string();
                    if let Some(m) = panes.get_mut(&pane) {
                        m.manual_title = if value.is_empty() { None } else { Some(value) };
                    }
                    *dirty = true;
                }
                wui.pane_edit = None;
            }
            wui.pane_edit_note = reason;
        }
        if let Some(note) = wui.pane_edit_note {
            galley_cache::paint_text_with_epoch(
                ui.painter(),
                galley_ep,
                rect.left_bottom() + Vec2::new(8.0, 2.0),
                egui::Align2::LEFT_TOP,
                note,
                egui::FontId::proportional(m.note_font),
                to_c32(pal.bright[1]),
            );
        }
    } else {
        // Focused pane's title is full foreground; the rest dim to the
        // chrome text step.
        let fg = if focused {
            to_c32(pal.foreground)
        } else {
            to_c32(colors::title_text(pal))
        };
        let title_painter = ui.painter().with_clip_rect(title_rect);
        let mut edit_seed: Option<String> = None;
        let hit = ui.interact(
            title_rect,
            Id::new("pane_title").with(pane),
            egui::Sense::CLICK,
        );
        let want_edit = hit.double_clicked();
        crate::session_map::with_osc_title(sess, pane, |osc| {
            let title: Cow<'_, str> = match st.panes.get(&pane) {
                Some(pm) => effective_title(pm.manual_title.as_deref(), osc, &pm.kind),
                None => Cow::Borrowed("?"),
            };
            galley_cache::paint_text_with_epoch(
                &title_painter,
                galley_ep,
                title_rect.center(),
                egui::Align2::CENTER_CENTER,
                title.as_ref(),
                egui::FontId::monospace(m.title_font),
                fg,
            );
            if want_edit {
                edit_seed = Some(title.into_owned());
            }
        });
        let mut x = title_rect.right() + 6.0;
        for b in badges[..badge_n].iter().flatten() {
            galley_cache::paint_text_with_epoch(
                ui.painter(),
                galley_ep,
                egui::pos2(x, title_rect.center().y),
                egui::Align2::LEFT_CENTER,
                b.as_ref(),
                egui::FontId::monospace(m.badge_font),
                to_c32(pal.bright[3]),
            );
            x += (26.0 + b.len() as f32 * 6.5) * m.s;
        }
        if let Some(seed) = edit_seed {
            if let Some(w) = st.win_mut() {
                w.ui.pane_edit = Some((pane, seed));
                w.ui.pane_edit_note = None;
            }
        }
    }

    // X close button (appearance lives in the global Settings panel).
    // Sense::CLICK (not the default focusable click): a focusable button
    // would take keyboard focus on a bare Tab and then fire on the next
    // Space, closing the pane out from under the typist. Painted by hand
    // (interact + painter) instead of an egui::Button: the widget built a
    // whole frame/atom layout plus a text galley per pane per frame just
    // to draw one letter.
    let r = rect.right_top() + Vec2::new(-m.header_btn - 4.0, (rect.height() - m.header_btn) / 2.0);
    let close_rect = Rect::from_min_size(r, Vec2::splat(m.header_btn));
    let close = ui.interact(close_rect, Id::new("pane_close").with(pane), Sense::CLICK);
    // The visuals an egui Button would pick: active while pressed,
    // hovered under the pointer, inactive otherwise. `weak_bg_fill` is
    // the fill channel Button painted with (style::sync pins the inactive
    // bg_fill AND weak_bg_fill to the chrome hover step, so the square
    // stays dark at rest; hover/press step up to the divider/accent).
    let vis = *ui.style().interact(&close);
    ui.painter().rect(
        close_rect,
        vis.corner_radius,
        vis.weak_bg_fill,
        vis.bg_stroke,
        egui::StrokeKind::Inside,
    );
    galley_cache::paint_text_with_epoch(
        ui.painter(),
        galley_ep,
        close_rect.center(),
        egui::Align2::CENTER_CENTER,
        "X",
        // egui's Small text style is 10.0pt; keep that size at scale 1.
        FontId::proportional(10.0 * m.s),
        vis.fg_stroke.color,
    );

    if close.clicked() {
        actions::do_close_pane(st, sess, uist, tab, pane, dirty);
    }
}

/// Header primary-drag intent: rearrange or migrate panes when Ctrl is held,
/// the tab holds more than one pane, or the window has another tab to drop
/// the lone pane into; only a lone pane in the sole tab keeps OS-window drag.
pub fn header_starts_pane_move(ctrl: bool, tab_panes: usize, tab_count: usize) -> bool {
    ctrl || tab_panes >= 2 || tab_count >= 2
}

/// Pane context menu (attached to the pane body by the renderer).
pub fn menu(
    ui: &mut Ui,
    pane: PaneId,
    tab: usize,
    st: &mut AppState,
    sess: &mut SessionMap,
    uist: &mut UiState,
    dirty: &mut bool,
) {
    let title = st
        .panes
        .get(&pane)
        .and_then(|m| m.manual_title.clone())
        .unwrap_or_default();
    if ui.button("Rename pane").clicked() {
        if let Some(w) = st.win_mut() {
            w.ui.pane_edit = Some((pane, title));
            w.ui.pane_edit_note = None;
        }
    }
    if ui.button("Split horizontally").clicked() {
        actions::apply_pane_action(
            st,
            sess,
            uist,
            tab,
            pane,
            PaneAction::SplitHorizontal,
            dirty,
        );
    }
    if ui.button("Split vertically").clicked() {
        actions::apply_pane_action(st, sess, uist, tab, pane, PaneAction::SplitVertical, dirty);
    }
    if ui.button("Zoom pane").clicked() {
        if let Some(w) = st.win_mut() {
            w.ui.zoom = !w.ui.zoom;
        }
    }
    // The tab bar's settings cell is the primary entry point; the pane
    // menu keeps a redundant one for quick access. The flag is
    // per-window: the panel opens in THIS window.
    if ui.button("Settings").clicked() {
        if let Some(w) = st.win_mut() {
            w.ui.inspector = !w.ui.inspector;
        }
    }
    if ui.button("Respawn pane").clicked() {
        actions::apply_pane_action(st, sess, uist, tab, pane, PaneAction::Respawn, dirty);
    }
    ui.separator();
    if ui.button("Close pane").clicked() {
        actions::apply_pane_action(st, sess, uist, tab, pane, PaneAction::Close, dirty);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{fresh_state, split_tree_pane};
    use layout_tree::Axis;

    #[test]
    fn header_drag_rearranges_with_a_sibling_other_tab_or_ctrl() {
        assert!(header_starts_pane_move(false, 2, 1), "sibling pane -> move");
        assert!(
            header_starts_pane_move(false, 1, 2),
            "lone pane with another tab -> move"
        );
        assert!(header_starts_pane_move(true, 1, 1), "ctrl forces the move");
        assert!(
            !header_starts_pane_move(false, 1, 1),
            "lone pane in sole tab keeps the window drag"
        );
    }

    #[test]
    fn reject_reason_blocks_digits_duplicates_and_flag_names() {
        let mut st = fresh_state();
        st.panes.get_mut(&1).unwrap().manual_title = Some("agent".into());
        assert_eq!(
            reject_reason(&st.panes, "", 1),
            None,
            "empty clears the title"
        );
        assert_eq!(
            reject_reason(&st.panes, "agent", 1),
            None,
            "own title is fine"
        );
        assert!(
            reject_reason(&st.panes, "7", 1).is_some(),
            "digits-only -> id"
        );
        assert!(
            reject_reason(&st.panes, "--urgent", 1).is_some(),
            "-- prefix parses as a ctl flag"
        );
        assert_eq!(
            reject_reason(&st.panes, "-urgent", 1),
            None,
            "single dash is still addressable"
        );
        assert_eq!(
            reject_reason(&st.panes, "42x", 1),
            None,
            "digits plus text is fine"
        );
        assert_eq!(split_tree_pane(&mut st, 0, 1, Axis::Vertical), Some(2));
        // from the new pane's side, pane 1's claim is a conflict
        assert_eq!(
            reject_reason(&st.panes, "agent", 2),
            Some("another pane already uses this name")
        );
    }
}

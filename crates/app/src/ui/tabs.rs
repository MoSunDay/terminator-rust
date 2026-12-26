//! Chrome top bar: custom-drawn tab chip row + anchored edge cells.

mod chips;

use egui::{pos2, vec2, Align2, Id, Key, Rect, Sense, TextEdit, Ui};
use theme::Palette;

use crate::actions::{self, winops};
use crate::render::colors::{self, to_c32};
use crate::render::tokens;
use crate::state::{self, AppState, CloseDialog, Data, WindowState};
use crate::ui::chrome::{self, Metrics};
use crate::ui::{tabs_widgets, xdrag};

use self::chips::{
    chip_label, clamp_scroll, dwell_step, ensure_visible, ghost_chip, hit_chip, measure,
    new_tab_drop_rect, wheel_px, CHIP_RADIUS,
};

/// Render the single-row chrome bar: tab chips + trailing buttons, with
/// zoom + inspector cells anchored at the right edge. Mutates state via
/// user interactions only.
pub fn bar(ui: &mut Ui, d: &mut Data) {
    let pal = colors::palette_of(&d.st.theme_name);
    let m = chrome::metrics(d.st.settings.font_size);
    tab_row(ui, d, pal, &m);
}

fn tab_row(ui: &mut Ui, d: &mut Data, pal: &Palette, m: &Metrics) {
    let row = ui.max_rect();
    let window_focused = ui
        .ctx()
        .input(|input| input.viewport().focused == Some(true));
    // Borderless window: dragging the bare chrome (not a chip or button)
    // moves the window - this IS the title-bar replacement. Registered
    // first so widgets added later (and thus on top) keep their clicks;
    // drags fall through to this background.
    // A chip reorder or pane move owns the pointer: no window move then.
    let drag_owns_pointer =
        d.st.win()
            .is_some_and(|w| w.ui.tab_drag.is_some() || w.ui.pane_drag.is_some());
    // click_and_drag: double-click-to-maximize needs the click half of
    // the sense; the drag half keeps the window-move gesture.
    // Sense::CLICK | DRAG (not Sense::click_and_drag): the FOCUSABLE bit
    // would let a bare Tab hand keyboard focus to the chrome and swallow
    // all pane keys (egui 0.36 Sense::click* constructors are focusable).
    let win_id = d.st.win().map(|w| w.id).unwrap_or(0);
    let drag = ui.interact(
        row,
        Id::new("chrome_drag").with(win_id),
        Sense::CLICK | Sense::DRAG,
    );
    if drag.double_clicked() {
        tabs_widgets::send_toggle_enlarge(ui.ctx());
    } else if !drag_owns_pointer {
        // Window move only after a REAL drag (see ui::arm_window_drag):
        // micro-drift clicks must stay plain clicks so the WM keeps
        // activating the window on click.
        let dragging = drag.dragged_by(egui::PointerButton::Primary);
        let delta = drag.drag_delta().length();
        let down = ui.input(|i| i.pointer.any_down());
        let fresh = ui.input(|i| i.pointer.any_pressed());
        if let Some(w) = d.st.win_mut() {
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
    ui.add_space(m.row_inset);
    // Chip slot centers (center_x, tab index) plus the first chip's top:
    // consumed by the ghost/reorder pass after the row is allocated.
    let mut centers: Vec<(f32, usize)> = Vec::new();
    let mut chip_top: Option<f32> = None;
    // Chip rects (rect, tab index) for the pane-drag dwell pass: hover
    // hit-testing on the allocated row after the chip loop. Values are
    // the SCROLLED (visible) rects.
    let mut chip_rects: Vec<(Rect, usize)> = Vec::new();

    // --- Chip-strip overflow scrolling -----------------------------------
    // ONE metadata pass per frame (chips::measure): the label galley,
    // badge, anchor and width of every chip are shared by the span math
    // below and the paint loop further down - no chip is laid out twice.
    let infos = measure(ui, &d.st, &d.ui.notices, window_focused, m);
    let mut spans: Vec<(f32, f32)> = Vec::with_capacity(infos.len()); // (left, right) rel
    let mut flow = 0.0f32;
    for info in &infos {
        spans.push((flow, flow + info.width));
        flow += info.width + m.chip_gap;
    }
    let total_w = flow - if spans.is_empty() { 0.0 } else { m.chip_gap };
    let strip = Rect::from_min_max(
        pos2(row.left(), row.top() + m.row_inset),
        pos2((row.right() - m.reserve).max(row.left()), row.bottom()),
    );
    // Cross-window tab drags: publish this window's strip in SCREEN
    // points every pass (strip_hit consumes it while a chip drag is
    // live), and tint this strip when ANOTHER window's drag hovers it.
    xdrag::publish(ui, d, strip);
    if d.ui.xdrag.as_ref().and_then(|x| x.over) == Some(win_id) {
        xdrag::paint_strip_tint(ui, pal, strip);
    }
    let strip_w = (strip.right() - row.left()).max(0.0);
    let overflow = (total_w - strip_w).max(0.0);
    let mut scroll = d.st.win().map(|w| w.ui.tab_scroll).unwrap_or(0.0);
    // Wheel over the strip scrolls the chips (horizontal tracks px.x,
    // the usual vertical wheel drives the same axis).
    if ui
        .input(|i| i.pointer.interact_pos())
        .is_some_and(|p| strip.contains(p))
    {
        let px = ui.input(|i| {
            i.events.iter().fold(egui::Vec2::ZERO, |acc, e| match e {
                egui::Event::MouseWheel { unit, delta, .. } => {
                    acc + wheel_px(*unit, *delta, m.wheel_step)
                }
                _ => acc,
            })
        });
        scroll = clamp_scroll(scroll + (px.x - px.y), overflow);
    }
    // Auto-follow: switching tabs snaps the strip just enough to reveal
    // the active chip - once per switch, so manual scrolling wins between
    // them.
    let active_tab = d.st.win().map(|w| w.tree.active_tab).unwrap_or(0);
    if let Some(w) = d.st.win_mut() {
        if w.ui.tab_scroll_tab != active_tab {
            w.ui.tab_scroll_tab = active_tab;
            if let Some(&(l, r)) = spans.get(active_tab) {
                scroll = ensure_visible(scroll, l, r, strip_w).clamp(0.0, overflow);
            }
        }
        w.ui.tab_scroll = scroll;
    }
    // Chip flow clip: off-view chips neither paint nor receive clicks
    // (egui hit-tests rect ∩ clip), and their ink never bleeds under the
    // pinned right-side chrome.
    let strip_span = Rect::from_min_max(
        pos2(row.left(), row.top()),
        pos2(row.right() - m.reserve, row.bottom()),
    );
    ui.horizontal(|ui| {
        let saved_clip = ui.clip_rect();
        ui.set_clip_rect(saved_clip.intersect(strip_span));
        ui.spacing_mut().item_spacing.x = m.chip_gap;
        let Data {
            st, sess, dirty, ..
        } = d;
        let mut close_tab: Option<layout_tree::PaneId> = None;
        let chrome_base = to_c32(colors::chrome_bg(pal));
        let chrome_hover = to_c32(colors::chrome_hover(pal));
        // Paint in flow order from the frame's metadata pass: every chip's
        // anchor, title, galley, badge and width is already computed.
        for (i, info) in infos.iter().enumerate() {
            let selected = st.win().is_some_and(|w| w.tree.active_tab == i);
            if info.editing {
                // Rename buffer lives in the window ui, the title it edits
                // in the window tree: split WindowState for both.
                let wi = st.active_idx();
                let AppState { windows, .. } = st;
                let Some(WindowState { tree, ui: wui, .. }) = windows.get_mut(wi) else {
                    continue;
                };
                let Some((anchor, buf)) = wui.tab_edit.as_mut() else {
                    continue;
                };
                let edit_id = Id::new("tab_rename_edit").with(*anchor);
                super::focus_rename_editor(ui.ctx(), edit_id);
                let resp = ui.add(
                    TextEdit::singleline(buf)
                        .id(edit_id)
                        .desired_width(110.0 * m.s)
                        .hint_text("tab title"),
                );
                let confirm = ui.input(|inp| inp.key_pressed(Key::Enter));
                // Same trap as the pane rename editor: a click anywhere
                // outside the field must close it.
                let outside = ui.input(|inp| {
                    inp.pointer.any_click()
                        && inp
                            .pointer
                            .interact_pos()
                            .is_none_or(|p| !resp.rect.contains(p))
                });
                let cancel = ui.input(|inp| inp.key_pressed(Key::Escape)) || outside;
                // egui TextEdit keeps focus on Escape, so react to the keys
                // directly instead of waiting for lost_focus.
                if confirm || cancel {
                    if confirm {
                        if let Some(t) = tree
                            .tabs
                            .iter_mut()
                            .find(|t| state::tab_anchor(t) == *anchor)
                        {
                            t.title = buf.clone();
                        }
                        *dirty = true;
                    }
                    wui.tab_edit = None;
                }
                continue;
            }

            // The cached label galley: one layout per chip per frame, shared
            // by every consumer below (the Arc clone at paint time is free).
            let Some(galley) = info.galley.as_ref() else {
                continue;
            };
            let tab_drag = st.win().and_then(|w| w.ui.tab_drag);
            let painter = ui.painter().clone();
            let anchor = info.anchor;
            // Galley, badge and width come from chips::measure: nothing is
            // re-laid-out or re-scanned per chip here.
            let badged = info.badged;
            let badge_w = info.badge_w;
            let w = info.width;
            if tab_drag.is_some_and(|td| td.anchor == anchor) {
                // The dragged chip's slot stays an empty gap: the other
                // chips shift around it live while the ghost follows the
                // pointer (painted after the row, above the edge cells).
                let (rect, _) = ui.allocate_exact_size(vec2(w, m.chip_h), Sense::hover());
                let vrect = rect.translate(vec2(-scroll, 0.0));
                centers.push((vrect.center().x, i));
                chip_top = chip_top.or(Some(vrect.top()));
                chip_rects.push((vrect, i));
                continue;
            }
            // Flow slot (unscrolled cursor advance) + the visible rect the
            // chip is actually painted/hit-tested at. Fully off-view chips
            // keep their bookkeeping entries (reorder centers, dwell
            // hit-rects) but skip interaction and painting.
            let (rect, _) = ui.allocate_exact_size(vec2(w, m.chip_h), Sense::hover());
            let vrect = rect.translate(vec2(-scroll, 0.0));
            centers.push((vrect.center().x, i));
            chip_top = chip_top.or(Some(vrect.top()));
            chip_rects.push((vrect, i));
            if vrect.right() <= strip.left() || vrect.left() >= strip.right() {
                continue;
            }
            // click_and_drag: egui disambiguates by pointer movement, so
            // click-to-switch / double-click rename / middle-click close
            // all keep working next to the reorder drag.
            let resp = ui.interact(
                vrect,
                Id::new("tab_chip").with(win_id).with(i),
                Sense::CLICK | Sense::DRAG,
            );
            let pane_dragging = st.win().is_some_and(|w| w.ui.pane_drag.is_some());
            // Chrome behavior: a drag also selects the tab. The latch is
            // keyed by the tab anchor, immune to the index shifts the
            // reorder itself causes.
            if tab_drag.is_none()
                && !pane_dragging
                && resp.drag_started_by(egui::PointerButton::Primary)
            {
                if let Some(px) = ui.input(|i| i.pointer.interact_pos()).map(|p| p.x) {
                    if let Some(w) = st.win_mut() {
                        w.ui.tab_drag = Some(state::TabDrag {
                            anchor,
                            grab_dx: px - vrect.left(),
                            w: vrect.width(),
                        });
                        w.tree.active_tab = i;
                        w.ui.zoom = false;
                    }
                    *dirty = true;
                }
            }
            if selected {
                painter.rect_filled(vrect, CHIP_RADIUS, to_c32(colors::tab_active(pal)));
                // Rounded-cap accent underline flush at the chip bottom:
                // this tab owns the content below. Inset clear of the pill
                // corners so the caps stay on the straight edge.
                let underline = Rect::from_min_max(
                    pos2(
                        vrect.left() + f32::from(tokens::R_MD) + 2.0,
                        vrect.bottom() - m.accent_h,
                    ),
                    pos2(
                        vrect.right() - f32::from(tokens::R_MD) - 2.0,
                        vrect.bottom(),
                    ),
                );
                painter.rect_filled(underline, 1.0, to_c32(pal.block_highlight));
            } else {
                let t = tokens::hover_t(
                    ui.ctx(),
                    Id::new("chip_fade").with(win_id).with(i),
                    resp.hovered(),
                );
                if t > 0.0 {
                    painter.rect_filled(
                        vrect,
                        CHIP_RADIUS,
                        tokens::lerp_color(chrome_base, chrome_hover, t),
                    );
                }
            }
            let text_col = if selected {
                to_c32(pal.foreground)
            } else {
                tabs_widgets::dim_text(pal)
            };
            let galley_rect = Align2::LEFT_CENTER.align_size_within_rect(
                galley.size(),
                Rect::from_min_max(
                    pos2(vrect.left() + m.chip_pad_x, vrect.top()),
                    pos2(vrect.right() - m.close_w - badge_w, vrect.bottom()),
                ),
            );
            painter.galley(galley_rect.min, galley.clone(), text_col);
            if badged {
                painter.circle_filled(
                    pos2(vrect.right() - m.close_w - badge_w * 0.5, vrect.center().y),
                    5.0 * m.s,
                    egui::Color32::from_rgb(70, 150, 255),
                );
            }

            // Close affordance: right-hand strip, revealed on hover/active.
            let close_rect = Rect::from_center_size(
                pos2(vrect.right() - m.close_w * 0.5, vrect.center().y),
                vec2(m.close_btn, m.close_btn),
            );
            let close_resp = ui.interact(
                close_rect,
                Id::new("tab_close").with(win_id).with(i),
                Sense::CLICK,
            );
            if selected || resp.hovered() || close_resp.hovered() {
                let xcol = if selected {
                    to_c32(pal.foreground)
                } else {
                    tabs_widgets::dim_text(pal)
                };
                tabs_widgets::close_glyph(&painter, close_rect, close_resp.hovered(), pal, xcol);
            }
            if close_resp.clicked() {
                close_tab = Some(anchor);
            } else if !pane_dragging && resp.clicked() && !selected {
                if let Some(w) = st.win_mut() {
                    w.tree.active_tab = i;
                    w.ui.zoom = false;
                    *dirty = true; // active_tab is persisted
                }
            }
            close_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.double_clicked() {
                if let Some(w) = st.win_mut() {
                    w.ui.tab_edit = Some((anchor, info.title.clone()));
                }
            }
            if resp.middle_clicked() {
                close_tab = Some(anchor);
            }
        }
        if let Some(anchor) = close_tab {
            if let Some(w) = st.win_mut() {
                w.ui.close_dialog = Some(CloseDialog::Tab(anchor));
            }
        }

        // Restore the clip before the pinned chrome widgets: they live
        // right of the strip and must not be clipped away.
        ui.set_clip_rect(saved_clip);
        ui.add_space(m.group_pad);
        // The trailing +/split group FOLLOWS the strip: 8px right of the
        // last chip (in scrolled coordinates), vertically centered on the
        // row. When the chips overflow, it parks flush left of the edge
        // cells so it never leaves the window.
        let group_left = (row.left() + total_w + m.group_pad - scroll)
            .clamp(row.left(), (row.right() - m.reserve).max(row.left()));
        let group_top = row.center().y - m.icon * 0.5;
        let new_tab_rect = Rect::from_min_size(pos2(group_left, group_top), vec2(m.icon, m.icon));
        let new_tab_drop = new_tab_drop_rect(new_tab_rect, row, m.row_inset, m.s, overflow);

        // Pre-compute pane-drag hover over chips / '+' so trailing_buttons
        // paints the '+' drop highlight underneath the '+' glyph.
        let pd = st.win().and_then(|w| w.ui.pane_drag);
        let pos = ui.input(|i| i.pointer.interact_pos());
        let primary_down = ui.input(|i| i.pointer.primary_down());
        let drag_src = pd.and_then(|pd| {
            st.win().and_then(|w| {
                w.tree
                    .tabs
                    .iter()
                    .enumerate()
                    .find(|(_, t)| layout_tree::contains_pane(&t.root, pd.pane))
                    .map(|(i, t)| (i, layout_tree::pane_count(&t.root), w.tree.tabs.len()))
            })
        });
        let hover_hit = pd
            .is_some()
            .then(|| hit_chip(pos, strip_span, &chip_rects))
            .flatten();
        let can_drop_new_tab =
            drag_src.is_some_and(|(_, src_panes, tab_count)| src_panes >= 2 || tab_count >= 2);
        let over_new_tab = pd.is_some()
            && can_drop_new_tab
            && hover_hit.is_none()
            && pos.is_some_and(|p| new_tab_drop.contains(p));

        tabs_widgets::trailing_buttons(
            ui,
            pos2(group_left, group_top),
            st,
            sess,
            dirty,
            m,
            over_new_tab,
        );
        tabs_widgets::edge_cells(ui, row.right(), st, m);
        // Pane-move tab-bar targeting:
        // - Releasing on another tab's chip drops the pane directly into
        //   that tab (closing the source tab if it became empty).
        // - Dwelling on another tab's chip switches the active tab mid-drag
        //   so the user can drop into a specific split zone below.
        // - Releasing on '+' opens a new tab holding the dragged pane
        //   (closing the source tab if it became empty).
        // Keep the chip ring clipped to `strip_span` so scrolled chips
        // never paint over pinned chrome.
        ui.set_clip_rect(saved_clip.intersect(strip_span));
        if let Some(pd) = pd {
            let now = ui.input(|i| i.time);
            let src_tab = drag_src.map(|(i, _, _)| i);
            let active = st.win().map(|w| w.tree.active_tab).unwrap_or(0);
            if let Some((rect, hover_tab)) = hover_hit {
                let is_other_tab = Some(hover_tab) != src_tab;
                if is_other_tab || hover_tab != active {
                    ui.painter().rect_stroke(
                        rect,
                        CHIP_RADIUS,
                        egui::Stroke::new(1.5 * m.s, to_c32(pal.block_highlight)),
                        egui::StrokeKind::Inside,
                    );
                }
                if !primary_down {
                    if is_other_tab {
                        actions::do_move_pane_to_tab(st, pd.pane, hover_tab, dirty);
                    }
                    if let Some(w) = st.win_mut() {
                        w.ui.pane_drag = None;
                    }
                } else {
                    let (dwell, switch) = dwell_step(Some(hover_tab), pd.dwell, active, now);
                    if let Some(w) = st.win_mut() {
                        if switch {
                            w.tree.active_tab = hover_tab;
                            w.ui.zoom = false;
                            w.ui.pane_drag = Some(state::PaneDrag { dwell: None, ..pd });
                            *dirty = true; // active_tab is persisted
                        } else {
                            w.ui.pane_drag = Some(state::PaneDrag { dwell, ..pd });
                        }
                    }
                }
            } else if over_new_tab {
                if !primary_down {
                    actions::do_move_pane_to_new_tab(st, pd.pane, dirty);
                    if let Some(w) = st.win_mut() {
                        w.ui.pane_drag = None;
                    }
                } else if let Some(w) = st.win_mut() {
                    w.ui.pane_drag = Some(state::PaneDrag { dwell: None, ..pd });
                }
            } else if let Some(w) = st.win_mut() {
                w.ui.pane_drag = Some(state::PaneDrag { dwell: None, ..pd });
            }
            if primary_down {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        }
        ui.set_clip_rect(saved_clip);
    });
    // In-flight chip drag: live reorder + ghost chip. Runs after the row
    // closure so the ghost paints above the trailing buttons/edge cells;
    // the anchor pane closing mid-drag (impossible from the bar itself,
    // reachable via ctl) drops the drag. Cross-window: the pointer is
    // hit-tested against every OTHER window's published strip, a hovered
    // foreign strip suppresses the local live reorder, and the release
    // hands the tab to that window (sessions follow the pane ids).
    if let Some(td) = d.st.win().and_then(|w| w.ui.tab_drag) {
        let win_id = d.st.win().map(|w| w.id).unwrap_or(0);
        let cur = d.st.win().and_then(|w| {
            w.tree
                .tabs
                .iter()
                .position(|t| state::tab_anchor(t) == td.anchor)
        });
        let pos = ui.input(|i| i.pointer.interact_pos());
        let (over, polled_down) = xdrag::step(ui, d, td.anchor, win_id);
        // Release truth while the pointer is in ANOTHER window: this
        // window then receives no pointer events at all, so
        // i.pointer.primary_down() would never clear - the X11 poll
        // (position + button mask) answers. Event path = Wayland/tests.
        let held = match polled_down {
            Some(down) => down,
            None => pos.is_some() && ui.input(|i| i.pointer.primary_down()),
        };
        match cur {
            None => {
                if let Some(w) = d.st.win_mut() {
                    w.ui.tab_drag = None;
                }
                d.ui.xdrag = None;
                d.ui.pointer_screen = None;
            }
            Some(cur) => {
                if let Some(pos) = pos {
                    let ghost_left = (pos.x - td.grab_dx)
                        .clamp(row.left(), (row.right() - td.w).max(row.left()));
                    // Slots to the left of the ghost center, excluding the
                    // dragged one, give the insertion index.
                    let target = centers
                        .iter()
                        .filter(|(cx, i)| *i != cur && *cx < ghost_left + td.w * 0.5)
                        .count();
                    if target != cur && over.is_none() {
                        if let Some(w) = d.st.win_mut() {
                            if layout_tree::move_tab(&mut w.tree, cur, target) {
                                d.dirty = true;
                            }
                        }
                    }
                    if held && over.is_none() {
                        let label =
                            d.st.win()
                                .and_then(|w| {
                                    w.tree
                                        .tabs
                                        .iter()
                                        .find(|t| state::tab_anchor(t) == td.anchor)
                                })
                                .map(chip_label);
                        if let (Some(label), Some(top)) = (label, chip_top) {
                            ghost_chip(ui, pal, &label, ghost_left, top, td.w, m);
                        }
                    }
                }
                if !held {
                    if let Some(w) = d.st.win_mut() {
                        w.ui.tab_drag = None;
                    }
                    // Released over another window's strip: pure state
                    // surgery (the panes keep their live sessions), then
                    // raise the receiving window.
                    if let Some(dst) = over {
                        let vp = winops::viewport_of(&d.st, dst);
                        ui.ctx()
                            .send_viewport_cmd_to(vp, egui::ViewportCommand::Focus);
                        winops::do_move_tab_to_window(&mut d.st, &mut d.dirty, td.anchor, dst);
                    }
                    d.ui.xdrag = None;
                    d.ui.pointer_screen = None;
                }
            }
        }
    }
    // Cross-window drop affordance on the RECEIVING side: 2px accent
    // caret in the gap beside the chip nearest the incoming pointer.
    if d.ui.xdrag.as_ref().and_then(|x| x.over) == Some(win_id) {
        let ptr = xdrag::local_pointer(ui, d.ui.pointer_screen);
        xdrag::paint_caret(ui, pal, strip, &chip_rects, ptr, m.chip_gap);
    }
    ui.add_space(m.row_inset);
    // Hairline under the merged chrome row (was under the removed title
    // row): a quiet seam above the pane area.
    ui.painter().hline(
        row.x_range(),
        ui.min_rect().bottom() - 0.5,
        egui::Stroke::new(1.0, to_c32(colors::hairline(pal))),
    );
}

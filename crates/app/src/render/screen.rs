//! Per-frame rendering: pane layout, headers, terminal grids, chrome.

use std::time::Instant;

use egui::{Color32, CornerRadius, Rect, Stroke, StrokeKind, Ui};
use layout_tree::{content_rect, layout_tab, PaneId};
use remote::PaneKind;

use crate::actions;
use crate::input::{ime, mouse, pointer, resize};
use crate::render::{cadence, colors, dropzone, grid, preedit, row_cache, tokens};
use crate::session_map;
use crate::state::{AppState, Data, DIVIDER_W};
use crate::ui::chrome;

/// Pane card silhouette: rounded where the header meets the chrome, square
/// at the window bottom.
const CARD_RADIUS: CornerRadius = CornerRadius {
    nw: tokens::R_MD,
    ne: tokens::R_MD,
    sw: 0,
    se: 0,
};
use crate::ui::pane_header;

/// Pane rects (screen-space layout_tree rects) for the active tab. The
/// header height comes from the chrome metrics (it scales with the
/// terminal font size).
fn pane_rects(st: &AppState, area: Rect, header_h: f32) -> Vec<(PaneId, layout_tree::Rect)> {
    let Some(w) = st.win() else {
        return Vec::new();
    };
    let Some(tab) = w.tree.tabs.get(w.tree.active_tab) else {
        return Vec::new();
    };
    let lt_area = grid::lt_rect(area);
    if w.ui.zoom {
        return vec![(tab.focused, lt_area)];
    }
    layout_tab(tab, lt_area, header_h, DIVIDER_W)
}

/// Slim scrollbar on the right edge of a pane's content, shown only while
/// the user reviews scrollback (viewport detached from the live area).
/// `geo` is `(offset, total, len)` in rows from `viewport::geometry`.
fn draw_viewport_bar(
    painter: &egui::Painter,
    content: Rect,
    geo: (u64, u64, u64),
    thumb: Color32,
    track: Color32,
) {
    let (offset, total, len) = geo;
    if total == 0 || total <= len {
        return; // no history to review
    }
    let h = content.height();
    let track_rect = Rect::from_min_max(
        egui::pos2(content.right() - 4.0, content.top()),
        egui::pos2(content.right() - 1.0, content.bottom()),
    );
    painter.rect_filled(track_rect, 1.0, track);
    let ratio = |v: u64| v as f32 / total as f32;
    // h < 12 in tiny panes: clamp(12.0, h) would invert min>max and
    // panic, so the minimum degrades to h (thumb fills the track).
    let thumb_h = (h * ratio(len)).clamp(h.min(12.0), h);
    let top = (h * ratio(offset)).min(h - thumb_h);
    let bar = Rect::from_min_max(
        egui::pos2(track_rect.left(), content.top() + top),
        egui::pos2(track_rect.right(), content.top() + top + thumb_h),
    );
    painter.rect_filled(bar, 2.0, thumb);
}

/// Fold one pane's cursor-blink demand into the window-wide flag.
///
/// The scan visits EVERY pane of the window: a later, unfocused pane must
/// not be able to clear a blink decision already made for the focused one
/// (the old assignment did exactly that, so an idle window with a sibling
/// pane kept repainting at the blink rate forever).
fn fold_cursor_blink(
    acc: bool,
    motion: bool,
    user_focused: bool,
    focused_here: bool,
    cursor_visible: bool,
    composing: bool,
) -> bool {
    acc || (motion && user_focused && focused_here && cursor_visible && !composing)
}

/// Render the whole terminal area into the central panel ui.
/// `win_rect` is the full window rect (including the top tab bar) so
/// edge-resize probes align with `resize::handle` and never suppress clicks
/// along the top of the central panel.
pub fn screen(ui: &mut Ui, d: &mut Data, win_rect: Rect) {
    let ctx = ui.ctx().clone();
    let pal = colors::palette_of(&d.st.theme_name);
    let font_size = d.st.settings.font_size;
    let m = chrome::metrics(font_size);
    let cell = grid::measure_cells(&ctx, font_size);

    // Per-frame session bookkeeping: (a) the tmux copy-transport state
    // machine and (b) OSC 52 clipboard drains into `ctx.copy_text`.
    //
    // Both are GLOBAL, so the ROOT pass alone owns them: every window
    // renders (root + one immediate viewport per secondary) but this loop
    // walks EVERY session - not just the root window's - so one pass
    // covers all windows, while running it per window cost
    // windows x sessions. `ctx.copy_text` addresses the CURRENT viewport's
    // platform output, which eframe applies for the root and for every
    // immediate viewport alike, so the root pass reaches the same OS
    // clipboard. Nothing after the root pass can create a pending copy:
    // pty bytes enter a terminal in `pump_all` and in the ipc drain
    // (main.rs), both of which run before the root pass, and the later
    // passes only render.
    let root = ui.ctx().viewport_id() == egui::ViewportId::ROOT;
    if root {
        for session in d.sess.map.values_mut() {
            use std::sync::atomic::Ordering;
            // Announced -> active while tmux owns the mouse; leaving that
            // mode invalidates the negotiated private copy key for
            // subsequent programs. Read the atomic FIRST: `is_mouse_tracking`
            // is an FFI query into the terminal, and from the idle state
            // (every pane that is not a managed tmux) no transition can be
            // taken, so the answer would be discarded anyway.
            let transport = session.copy_transport.load(Ordering::Acquire);
            let next = match transport {
                1 if vt_pane::mouse::is_mouse_tracking(session) => 2,
                2 if !vt_pane::mouse::is_mouse_tracking(session) => 0,
                other => other,
            };
            if next != transport {
                session.copy_transport.store(next, Ordering::Release);
            }

            if let Some(text) = vt_pane::clipboard::take_pending(&session.clipboard) {
                ctx.copy_text(text);
            }
        }
    }
    // auto_degrade / reconnect::pump / ensure_sessions / close_exited
    // are GLOBAL state walkers (all windows, all sessions) - root pass
    // only, like the loop above; per-window passes used to pay them all
    // again for identical results.
    if root {
        actions::auto_degrade(&mut d.st, &mut d.sess, &mut d.dirty);
        // Remote panes whose connection dropped are kept and reattached
        // (before ensure_sessions, so a fired retry respawns this frame).
        actions::reconnect::pump(&d.st, &mut d.sess);
    }
    // Empty-window rescue stays per pass: each window's pass sees (and
    // seeds) its own tree, and do_new_tab spawns its session directly.
    if d.st.win().is_some_and(|w| w.tree.tabs.is_empty()) && !d.ui.quitting {
        actions::do_new_tab(&mut d.st, &mut d.sess, PaneKind::Local, &mut d.dirty);
    }
    // Guard identity for BOTH removal checks below: the frame-start
    // close_exited (root only) and the per-pane dead-pane-close recheck
    // in the pane loop (every pass - pointer routing is per-window).
    let win_id = d.st.win().map(|w| w.id);
    if root {
        actions::ensure_sessions(&d.st, &mut d.sess);
        // A gone shell closes its own pane (after EXIT_GRACE); closing the
        // last pane of THIS window removes it mid-pass - stop rendering
        // then rather than drawing the next window's tree into this
        // viewport. Secondary passes skip close_exited entirely: the
        // root pass already ran it this frame.
        actions::close_exited(&mut d.st, &mut d.sess, &mut d.ui, &mut d.dirty);
        if d.st.win().map(|w| w.id) != win_id {
            return;
        }
    }

    let area = ui.available_rect_before_wrap();
    let Data {
        st,
        sess,
        ui: uist,
        dirty,
        shapes,
        ..
    } = d;
    // The window-close dialog is open: its backdrop blocks egui WIDGET
    // interaction (top modal layer) but NOT the raw event routing and the
    // pure-rect divider/edge probes below, so those are gated explicitly.
    let modal = st.win().is_some_and(|w| w.ui.close_dialog.is_some());
    // A Ctrl+drag pane move owns the pointer: dividers and raw pointer
    // routing stand down while the drop target is being picked.
    let pane_drag = st.win().and_then(|w| w.ui.pane_drag);
    // A border resize owns the pointer too: no divider/raw routing/pane
    // clicks while the pointer is on a window edge strip. A live pane
    // grab outranks the strips: the press already chose a pane, so a
    // selection drag that runs into the border must keep extending to
    // the border cell (text there is otherwise unselectable) and its
    // release must be seen - a release swallowed by the strip would
    // strand the grab and drag the selection with no button held.
    let grab = st.win().is_some_and(|w| w.ui.pointer_pane.is_some());
    let edge = if grab {
        None
    } else {
        ui.input(|i| i.pointer.interact_pos())
            .and_then(|p| resize::dir_at(win_rect, p))
    };
    // The active tab's divider list is computed ONCE per pass and shared
    // by interaction and paint (previously the layout tree was re-walked
    // for the hover probe, the drag re-find and the strip painter).
    let divs: Vec<mouse::DividerHit> = st
        .win()
        .and_then(|w| w.tree.tabs.get(w.tree.active_tab))
        .map(|tab| mouse::dividers(tab, grid::lt_rect(area), DIVIDER_W))
        .unwrap_or_default();
    let dragging = if pane_drag.is_some() || edge.is_some() || modal {
        false
    } else {
        mouse::divider_interaction(ui, st, area, dirty, &divs)
    };
    if let Some(w) = st.win_mut() {
        w.tree.active_tab = w.tree.active_tab.min(w.tree.tabs.len().saturating_sub(1));
    }
    let tab = st.win().map(|w| w.tree.active_tab).unwrap_or(0);
    let focused = st
        .win()
        .and_then(|w| w.tree.tabs.get(tab))
        .map(|t| t.focused);
    // IME anchor defaults to none each frame: the focused pane's live
    // session (loop below) refreshes it, so a dead pane or an empty tree
    // leaves IME unanchored.
    if let Some(w) = st.win_mut() {
        w.ui.ime_cursor = None;
        w.ui.ime_pane = None;
    }
    let frame_time = ctx.input(|i| i.time) as f32;
    // Blink scheduling only pays for the user-focused window; every other
    // window draws a steady cursor (mainstream terminal behavior).
    let user_focused = st.focus == st.active;
    let cursor_a = if user_focused {
        tokens::cursor_alpha(frame_time)
    } else {
        1.0
    };
    // NO_MOTION pins the blink phase too (see the `needs` comment at the
    // end of this function).
    let blink_on = !tokens::motion_enabled() || frame_time.rem_euclid(1.0) < 0.5;
    // Collected during the pane loop to schedule the next wakeup (see
    // cadence): which frames need blink edges at all.
    let mut blink_text = false;
    let mut cursor_blink = false;
    let painter = ui.painter().clone();
    let rects = pane_rects(st, area, m.header_h);
    // Uniform pane appearance: one opaque bg + one fill alpha for every
    // pane (theme or global override, times the glass/opacity ladders).
    let pane_bg = colors::effective_bg(pal, st.settings.bg_color);
    let fill_alpha = colors::pane_bg_alpha(st.settings.transparency, st.settings.opacity);

    // Raw pointer routing (reporting / selection / wheel) over pane content
    // rects; suppressed while a divider drag, a pane drag, a border
    // resize or the close dialog owns the pointer. Skip allocating
    // `content_rects` and entering `pointer::handle` on frames with no pointer
    // or wheel events (steady-state typing / output frames).
    let has_pointer_ev = ctx.input(|i| {
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::PointerButton { .. }
                    | egui::Event::PointerMoved(_)
                    | egui::Event::PointerGone
                    | egui::Event::MouseWheel { .. }
            )
        })
    });
    if has_pointer_ev && !dragging && pane_drag.is_none() && edge.is_none() && !modal {
        let content_rects: Vec<(PaneId, Rect)> = rects
            .iter()
            .map(|(p, lt)| (*p, grid::egui_rect(content_rect(*lt, m.header_h))))
            .collect();
        pointer::handle(&ctx, &content_rects, st, sess, cell.h, dirty);
    }
    // Belt-and-braces release truth: any gated frame that dropped a
    // release event must not leave a phantom grab behind (no button
    // down anywhere = no drag in progress).
    let any_down = ui.input(|i| i.pointer.any_down());
    if let Some(w) = st.win_mut() {
        pointer::clear_phantom_grab(&mut w.ui, any_down);
    }

    let ppp = ctx.pixels_per_point();
    let galley_ep = crate::ui::galley_cache::epoch(&ctx);
    let mut bake = row_cache::BakeKey::for_context(&ctx);

    for &(pane, lt) in &rects {
        // A dead-pane click or the pane-header X can close the LAST pane
        // and remove this window mid-loop (handle_empty_window); the
        // next st.win() lookup would clamp to another window and render
        // its tree into this dying viewport - same guard as the
        // frame-start one, re-checked per pane.
        if st.win().map(|w| w.id) != win_id {
            break;
        }
        let full = grid::egui_rect(lt);
        if full.width() < 4.0 || full.height() < 4.0 {
            continue;
        }
        let header = Rect::from_min_size(full.min, egui::vec2(full.width(), m.header_h));
        let content = grid::egui_rect(content_rect(lt, m.header_h));

        pane_header::show(
            ui, header, pane, tab, st, sess, uist, pal, &m, galley_ep, dirty,
        );
        // Header X can close this pane (or its window) mid-loop: never render
        // a dead-pane placeholder or attach context menus to a vanished pane.
        if st.win().map(|w| w.id) != win_id || !st.panes.contains_key(&pane) {
            continue;
        }

        // No session at all (spawn backoff) or the child exited.
        let dead = sess.map.get(&pane).is_none_or(|s| s.exit.is_some());
        match sess.map.get_mut(&pane) {
            Some(s) if s.exit.is_none() => {
                // Read-only viewport queries first: `fr` keeps the session
                // borrow until the end of this arm. Only compute scrollback
                // geometry when the scrollbar will actually paint (focused +
                // detached viewport) — avoids an FFI call on every live pane.
                let is_focused = Some(pane) == focused;
                let vp_pinned = vt_pane::viewport::pinned(s);
                let vp_geo = if is_focused && !vp_pinned {
                    vt_pane::viewport::geometry(s)
                } else {
                    None
                };
                // One call, one borrow: `sync_frame` resizes if the pane's
                // grid moved and hands back the snapshot TOGETHER with the
                // generation it was built at. Reading the generation before
                // it (or pumping inside it) keyed the shape cache one
                // invalidation behind the painted frame, so every output
                // burst tessellated twice. Bytes racing this pass bump the
                // gen in `pump_all` next frame, and the reader wake
                // schedules that frame, so a hit replays at most one frame
                // of stale content.
                let sync = session_map::sync_frame(s, content.width(), content.height(), cell);
                let fgen = sync.gen;
                let fr = sync.frame;
                if Some(pane) == focused {
                    if let Some(w) = st.win_mut() {
                        crate::input::ime::drop_moved_preedit(
                            &mut w.ui.ime,
                            &mut w.ui.ime_pos,
                            (fr.cursor.x, fr.cursor.y),
                        );
                    }
                }
                // Read AFTER the stale-preedit clear, and only for the focused
                // pane (avoid cloning `Option<String>` on every unfocused pane).
                let text = if is_focused {
                    st.win().and_then(|w| w.ui.ime.clone())
                } else {
                    None
                };
                let composing = is_focused && text.as_deref().is_some_and(|t| !t.is_empty());
                let span = preedit::first_span(ui.ctx(), text.as_deref(), cell, font_size);
                blink_text |= fr.has_blink;
                // NO_MOTION pins the blink (tokens::cursor_alpha), so no
                // future edge is ever needed - scheduling one kept an
                // otherwise idle window repainting at 2fps.
                cursor_blink = fold_cursor_blink(
                    cursor_blink,
                    tokens::motion_enabled(),
                    user_focused,
                    Some(pane) == focused,
                    fr.cursor.visible,
                    composing,
                );
                let shown = preedit::placement::preview(fr, composing, span);
                let args = grid::DrawArgs {
                    fr: &shown,
                    pal,
                    cell,
                    font_size,
                    cursor_alpha: if Some(pane) == focused && !composing {
                        cursor_a
                    } else {
                        0.0
                    },
                    blink_on,
                    fill_alpha,
                };
                if composing {
                    // The preedit overlay varies with composition text, which the VT
                    // frame generation does not track: paint uncached.
                    grid::draw_frame(&painter, content, &args);
                } else {
                    let key = row_cache::StyleKey {
                        rect: content,
                        cell,
                        font_size,
                        fill_alpha,
                        // Blink flips only matter to frames that carry
                        // blink-attribute text; a pane without any must
                        // not rebuild on every 0.5s text-blink edge
                        // (output is blink_on-independent there).
                        // cursor_alpha is deliberately absent: the
                        // cursor cell is an uncached overlay, so a
                        // blink edge repaints no row at all.
                        blink_on: blink_on && fr.has_blink,
                        pixels_per_point: ppp,
                        // Atlas growth (new glyphs elsewhere on the
                        // desktop) changes text UV normalization; the
                        // tessellation options are baked into the mesh
                        // too, so both invalidate every cached layer.
                        bake,
                        default_fg: shown.default_fg,
                        default_bg: shown.default_bg,
                        selection_bg: pal.selection_background,
                    };
                    shapes.paint(&ctx, &painter, pane, key, fgen, &args);
                    bake.atlas_size = ctx.fonts(|f| f.font_image_size());
                }
                // Scrollback review indicator over the grid, right edge.
                if Some(pane) == focused && !vp_pinned {
                    if let Some(geo) = vp_geo {
                        draw_viewport_bar(
                            &painter,
                            content,
                            geo,
                            // Quiet scrollbar: thumb/track derived from the
                            // pane background, no accent.
                            colors::with_opacity(
                                colors::to_c32(colors::mix(pal.background, pal.foreground, 0.22)),
                                st.settings.opacity,
                            ),
                            colors::with_opacity(
                                colors::to_c32(colors::mix(pal.background, pal.foreground, 0.06)),
                                st.settings.opacity,
                            ),
                        );
                    }
                }
                // Report and paint at the same live cursor, preserving the
                // last position only across transient hidden-cursor frames.
                // Late commit echoes and resize updates must move both the
                // preedit and native candidates to the actual insertion point.
                if Some(pane) == focused {
                    let live = preedit::placement::cursor_rect(content, fr, cell, span);
                    let (anchor, latch) =
                        ime::pane_anchor(composing, live, st.win().and_then(|w| w.ui.ime_anchor));
                    if let Some(w) = st.win_mut() {
                        w.ui.ime_cursor = anchor;
                        w.ui.ime_pane = Some(pane);
                        w.ui.ime_anchor = latch;
                    }
                    if let (Some(anchor), Some(text)) = (anchor, text.filter(|t| !t.is_empty())) {
                        preedit::paint(
                            &painter.with_clip_rect(content),
                            anchor,
                            &text,
                            cell,
                            font_size,
                            preedit::PaintStyle {
                                fg: colors::to_c32(colors::vt_rgb(fr.default_fg)),
                                bg: colors::to_c32(colors::vt_rgb(fr.default_bg)),
                                underline: ui.visuals().ime_composition.active_underline_stroke,
                            },
                        );
                    }
                }
            }
            _ => {
                // A corpse without an exit code yet is a spawn in backoff,
                // not a click-to-close candidate.
                let msg = match session_map::exit_code(sess, pane) {
                    Some(code) => format!("process exited (code {code}) - click to close"),
                    None => "no session - respawn from the context menu".to_string(),
                };
                grid::draw_dead(
                    &painter,
                    content,
                    colors::with_opacity(pane_bg, fill_alpha),
                    colors::to_c32(colors::title_text(pal)),
                    &msg,
                    m.dead_font,
                );
            }
        }

        // A dead pane still carries its child's DEC mouse modes; they must
        // not suppress interaction with the corpse. Live mouse-grabbing
        // apps own right-clicks; only then is the context menu hidden.
        let tracking = !dead
            && sess
                .map
                .get(&pane)
                .map(vt_pane::mouse::is_mouse_tracking)
                .unwrap_or(false);
        // `pane_interact` / context menu are pure rect widgets, not gated
        // by the modal layer - suppress them by hand while it is up.
        if !dragging && !modal {
            let resp = mouse::pane_interact(ui, content, pane, st, dirty);
            if dead && resp.clicked() {
                actions::do_close_pane(st, sess, uist, tab, pane, dirty);
                continue;
            }
            if !tracking {
                resp.context_menu(|menu| {
                    pane_header::menu(menu, pane, tab, st, sess, uist, dirty);
                });
            }
        }

        let zoomed = st.win().is_some_and(|w| w.ui.zoom);
        if Some(pane) == focused && !zoomed {
            // Card focus: a 1.5px accent stroke plus a 2px accent bar on
            // the header's left edge (Warp/Ghostty convention) - quieter
            // than the old full-ring hard stroke.
            painter.rect_stroke(
                full,
                CARD_RADIUS,
                Stroke::new(1.5, colors::to_c32(pal.block_highlight)),
                StrokeKind::Inside,
            );
            painter.rect_filled(
                Rect::from_min_size(full.min, egui::vec2(2.0 * m.s, m.header_h)),
                1.0,
                colors::to_c32(pal.block_highlight),
            );
        } else if !zoomed {
            // Unfocused panes read as quiet cards separated from their
            // neighbours by a hairline seam.
            painter.rect_stroke(
                full,
                CARD_RADIUS,
                Stroke::new(1.0, colors::to_c32(colors::hairline(pal))),
                StrokeKind::Inside,
            );
        }
    }

    // Divider strips over the background (non-zoom only): a quiet chrome
    // field with a 2px rounded-cap grab handle in the middle. Geometry
    // and hit-testing live in mouse.rs; this is paint only.
    if !st.win().is_some_and(|w| w.ui.zoom) && !divs.is_empty() {
        let hover_key = ui
            .input(|i| i.pointer.hover_pos())
            .and_then(|p| mouse::find_divider_in(&divs, p, 2.0))
            .map(|h| (h.pane, h.level));
        for h in &divs {
            let s = h.strip;
            painter.rect_filled(
                s,
                0.0,
                colors::with_opacity(colors::to_c32(colors::chrome_bg(pal)), st.settings.opacity),
            );
            // Handle brightens from the resting divider step to a
            // clear hover step while the pointer is on the strip.
            let resting = hover_key != Some((h.pane, h.level));
            let handle_col = colors::mix(
                pal.background,
                pal.foreground,
                if resting { 0.13 } else { 0.22 },
            );
            let handle_col = colors::with_opacity(colors::to_c32(handle_col), st.settings.opacity);
            // Tall strip = vertical split: the handle runs along y;
            // otherwise it is a horizontal strip: along x.
            let along = |len: f32| {
                if s.height() >= s.width() {
                    Rect::from_center_size(s.center(), egui::vec2(2.0, len))
                } else {
                    Rect::from_center_size(s.center(), egui::vec2(len, 2.0))
                }
            };
            let span = if s.height() >= s.width() {
                s.height()
            } else {
                s.width()
            };
            let handle = along((span * 0.35).clamp(8.0, 64.0));
            painter.rect_filled(handle, 1.0, handle_col);
        }
    }

    // Ctrl+drag pane move: refresh the drop target from the hovered pane
    // every frame (full pane rects - a drop may hover a header too) and
    // execute on release. Painted last so the overlay sits above panes
    // and dividers.
    if let Some(pd) = pane_drag {
        let pos = ui.input(|i| i.pointer.interact_pos());
        let new_target = pos.and_then(|p| {
            rects
                .iter()
                .rev()
                .find(|(id, r)| *id != pd.pane && grid::egui_rect(*r).contains(p))
                .map(|(id, r)| (*id, layout_tree::zone_for(r, p.x, p.y)))
        });
        if let Some(w) = st.win_mut() {
            w.ui.pane_drag = Some(crate::state::PaneDrag {
                pane: pd.pane,
                target: new_target,
                dwell: pd.dwell,
            });
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            if let Some((target, zone)) = new_target {
                actions::do_move_pane(st, tab, pd.pane, target, zone, dirty);
            }
            if let Some(w) = st.win_mut() {
                w.ui.pane_drag = None;
            }
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some((target, zone)) = new_target {
                let full = rects
                    .iter()
                    .find(|(id, _)| *id == target)
                    .map(|(_, r)| grid::egui_rect(*r));
                let src = rects
                    .iter()
                    .find(|(id, _)| *id == pd.pane)
                    .map(|(_, r)| grid::egui_rect(*r));
                if let Some(full) = full {
                    let preview =
                        grid::egui_rect(layout_tree::zone_rect(&grid::lt_rect(full), zone, 0.5));
                    // src stays None on a cross-tab drag (the pane is not in
                    // this tab's rects): only the target ring + preview paint.
                    dropzone::paint(&painter, pal, src, full, preview);
                }
            }
        }
    }

    // Reactive cadence: request exactly the next frame the UI needs
    // (blink edges, backoff/grace deadlines, live gestures). No deadline
    // = no repaint request: an idle terminal costs zero CPU, with pty
    // output and IPC requests waking the loop on demand. Secondary
    // viewports render inside the root pass, so waking ROOT refreshes
    // every window.
    // A live gesture needs time-driven slices (pane-move dwell, tab
    // reorder follow, divider and border-resize polls). A border HOVER
    // does not: egui changes the cursor through its own wake, and
    // treating a parked pointer as interaction burned 20fps forever.
    let interacting = dragging
        || pane_drag.is_some()
        || st
            .win()
            .is_some_and(|w| w.ui.edge.is_some() || w.ui.tab_drag.is_some() || w.ui.drag.is_some());
    let needs = cadence::Needs {
        cursor_blink,
        // Same pin: blink-attribute text renders pinned-on under NO_MOTION.
        blink_text: blink_text && tokens::motion_enabled(),
        interacting,
    };
    if cadence::hidden() {
        // Minimized: individual deadlines stop mattering, but the loop
        // must keep living at the heartbeat - drain ptys, fire
        // reconnect/backoff, notice the restore (viewport state only
        // refreshes inside a pass). request_root_after also clamps the
        // pty/IPC wake paths while hidden.
        cadence::request_root_after(&ctx, cadence::HIDDEN_HEARTBEAT);
    } else {
        let visual_floor = cadence::visual_deadline_floor(
            crate::render::stats::governor_enabled(),
            crate::render::frame_cpu::ema_us(),
            crate::render::stats::cpu_target_pct(),
            crate::render::frame_cpu::interaction_age(),
        );
        if let Some(wait) =
            cadence::next_deadline_paced(Instant::now(), frame_time, sess, needs, visual_floor)
        {
            let predicted = std::time::Duration::from_micros(
                crate::render::stats::predicted_dt_us(ctx.input(|i| i.predicted_dt)),
            );
            cadence::request_root_after(&ctx, cadence::deadline_wake(wait, predicted));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fold_cursor_blink;

    #[test]
    fn focused_pane_demands_blink() {
        assert!(fold_cursor_blink(false, true, true, true, true, false));
    }

    #[test]
    fn later_unfocused_pane_cannot_clear_the_blink() {
        // Regression: the per-pane assignment let a sibling pane reset the
        // flag, scheduling no next cursor edge at all.
        assert!(fold_cursor_blink(true, true, true, false, true, false));
        assert!(fold_cursor_blink(true, false, false, false, false, false));
    }

    #[test]
    fn suppression_inputs_hold_the_fold_at_false() {
        assert!(!fold_cursor_blink(false, true, true, true, true, true));
        assert!(!fold_cursor_blink(false, true, false, true, true, false));
        assert!(!fold_cursor_blink(false, true, true, false, true, false));
        assert!(!fold_cursor_blink(false, true, true, true, false, false));
        assert!(!fold_cursor_blink(false, false, true, true, true, false));
    }
}

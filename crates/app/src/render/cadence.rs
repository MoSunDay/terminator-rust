//! Repaint scheduling for the reactive render loop.
//!
//! The app used to request a repaint every 16/50 ms unconditionally,
//! keeping every window rendering at 20-60 fps even when nothing changed
//! (an idle terminal burned CPU forever). This module replaces that tick
//! with the EARLIEST deadline that actually needs a frame; when nothing
//! needs one, no repaint is requested at all and eframe sleeps until
//! input, a pty-reader wake (`SessionOpts::wake`) or an IPC request
//! arrives.
//!
//! Two throughput brakes sit on top of those deadlines. While EVERY
//! viewport (root + secondaries) is MINIMIZED, the surfaces are
//! unmapped and `present` no longer blocks on vblank - the only real
//! brake the 1ms [`SOON_SINGLE_PASS`] chain ever had - so every root
//! repaint request collapses to a slow heartbeat
//! ([`HIDDEN_HEARTBEAT`]) instead of spinning the loop flat out. And
//! when NO window is focused, pty output paces at a higher floor
//! ([`UNFOCUSED_FLOOR`]): nobody reads a background tail at 60fps, and
//! at 2x scale every frame is a full 5760x3840 raster. Both aggregates
//! are folded per viewport (`report_viewport`) and committed after all
//! viewport passes (`finish_viewports`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use layout_tree::PaneId;

use crate::render::tokens::{CURSOR_ON_S, CURSOR_PERIOD_S};
use crate::session_map::{SessionMap, EXIT_GRACE};

/// Text-blink duty cycle; mirrors the `blink_on` phase in screen.rs.
pub const TEXT_BLINK_PERIOD_S: f32 = 1.0;
pub const TEXT_BLINK_ON_S: f32 = 0.5;

/// While a drag/gesture is mid-flight (pane-move dwell, tab drag, edge
/// resize), keep frames coming so purely time-driven steps (dwell
/// switching) advance even with a still pointer.
const INTERACT_SLICE: Duration = Duration::from_millis(50);

/// Root repaint heartbeat while the root viewport is minimized: too
/// slow to burn CPU (2 passes/s vs the ~70%-of-a-core unmapped spin it
/// fixes), fast enough to keep the multiplexer alive - pty channels
/// drain (they are unbounded mpsc, but memory is not), reconnect and
/// backoff deadlines still fire, and the loop notices the restore,
/// because viewport state only refreshes inside a pass. ROOT pacing
/// governs secondary windows too (they render in the root pass): a
/// minimized root with a visible secondary streams at the heartbeat -
/// rare, and the alternative burned a full core.
pub const HIDDEN_HEARTBEAT: Duration = Duration::from_millis(500);

/// Output pacing floor for an unfocused root window (20fps): raised
/// only, never lowered - an explicit `TERMINATOR_FRAME_FLOOR_MS`
/// (including `0` = OFF) always wins over focus.
const UNFOCUSED_FLOOR: Duration = Duration::from_millis(50);

/// Adaptive CPU budget (render/frame_cpu.rs): the output pacing floor is
/// never allowed below the rate that keeps one frame's EMA cost inside
/// `TERMINATOR_CPU_TARGET_PCT` (default 0.6% hardware / 0.3% software) of
/// one core. Bounds keep the
/// schedule sane: at least 1fps (a visible tail) and at most 1s/frame.
/// The floor is deliberately lower than the old 4fps/250ms pair: a host
/// whose per-frame cost is several ms (software rasterizer, huge font,
/// 4K glass) cannot meet a 1% budget at 4fps. A slow host therefore
/// downsamples an unattended stream to 1fps (still progress); human
/// input opens a 900ms interaction window. Its first
/// [`INTERACTIVE_FULL_MS`] keeps 60fps for key-echo latency; after that
/// the governed floor is capped at [`INTERACTIVE_RELAXED_FLOOR`]
/// (~30fps), so a frame whose budget floor is smaller keeps its faster
/// pace instead of being slowed to 33ms.
pub const CPU_BUDGET_MIN_FPS: f32 = 1.0;
pub const CPU_BUDGET_MAX_FPS: f32 = 60.0;
pub const CPU_BUDGET_MIN_FLOOR: Duration = Duration::from_millis(16);
pub const CPU_BUDGET_MAX_FLOOR: Duration = Duration::from_millis(1_000);
/// Full-latency head of the interaction latch (60fps).
pub const INTERACTIVE_FULL_MS: u64 = 150;
/// Relaxed interaction floor (~30fps) once the full-latency head has
/// passed AND one frame no longer fits the CPU budget at 60fps.
pub const INTERACTIVE_RELAXED_FLOOR: Duration = Duration::from_millis(33);
/// The 60fps end of the budget curve (1/60s), distinct from the 16ms
/// minimum floor: a frame fitting 60fps must not be treated as over
/// budget just because 1/60s rounds above 16ms.
const FULL_RATE_FLOOR: Duration = Duration::from_micros(16_667);

/// What the current pass still needs a future frame for.
#[derive(Debug, Default, Clone, Copy)]
pub struct Needs {
    /// The user-focused window's focused pane draws a visible, blinking
    /// cursor (not hidden by IME composition).
    pub cursor_blink: bool,
    /// Some visible pane carries blink-attribute text.
    pub blink_text: bool,
    /// A drag/gesture is mid-flight.
    pub interacting: bool,
}

/// Pseudo-immediate single-pass wake: NON-ZERO at the
/// `request_repaint_after_for` call site, so egui 0.36 does NOT arm the
/// zero-delay double pass - context.rs only arms `outstanding = 1` for
/// `delay == Duration::ZERO` ("Each request results in two repaints,
/// just to give some things time to settle"); for non-zero delays "we
/// only repaint once". egui then subtracts the viewport's `predicted_dt`
/// (~16.7ms) AFTER that decision, so this saturates to an immediate
/// single pass: one frame, right away, no wasted second pass.
pub const SOON_SINGLE_PASS: Duration = Duration::from_millis(1);

/// Wake delay for pty output: pace frames to at most one per `floor`
/// (`elapsed` = time since the last frame started, `predicted_dt` =
/// egui's estimate of one frame).
///
/// - `elapsed >= floor`: the floor already passed, so wake with
///   [`SOON_SINGLE_PASS`] - one immediate pass, no double pass.
/// - otherwise: wait the REMAINDER of the floor plus `predicted_dt`,
///   because egui subtracts `predicted_dt` from the requested delay
///   before scheduling (context.rs `request_repaint_after`: "Make it
///   less likely we over-shoot the target"). The subtraction lands the
///   real wake ~`floor - elapsed` from now, and the sum is never zero,
///   so this stays a single-pass REAL wait - capping the loop at
///   ~1/floor (60fps at the 16ms default) instead of one frame per
///   output chunk.
pub fn output_wake_paced(elapsed: Duration, predicted_dt: Duration, floor: Duration) -> Duration {
    if elapsed >= floor {
        SOON_SINGLE_PASS
    } else {
        floor - elapsed + predicted_dt
    }
}

/// Every window minimized (root + secondaries), aggregated once per root
/// frame (`begin_viewports`/`report_viewport`/`finish_viewports` in
/// `main.rs` + `windows::render`). Defaults false: until the first pass
/// runs, requests pace as visible.
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// ANY window focused (OR across viewports), aggregated per root frame.
/// Defaults true: bias toward latency while the state is unknown.
static FOCUSED: AtomicBool = AtomicBool::new(true);
/// Accumulator for [`FOCUSED`] across one frame's viewport passes (OR).
static ANY_FOCUSED: AtomicBool = AtomicBool::new(false);
/// Accumulator for [`HIDDEN`] across one frame's viewport passes (AND).
static ALL_HIDDEN: AtomicBool = AtomicBool::new(true);

/// Start aggregating viewport state for a new root frame: resets the
/// per-frame accumulators. Call once per root pass, before any
/// `windows::render` pass runs.
pub fn begin_viewports() {
    ANY_FOCUSED.store(false, Ordering::Relaxed);
    ALL_HIDDEN.store(true, Ordering::Relaxed);
}

/// Combine a viewport's `minimized` and `occluded` flags into a single
/// hidden observation for [`report_viewport`]: either being `Some(true)`
/// means the surface is not visible; both `None` stays `None` (latency bias).
pub fn viewport_hidden(minimized: Option<bool>, occluded: Option<bool>) -> Option<bool> {
    match (minimized, occluded) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, None) => None,
        _ => Some(false),
    }
}

/// Fold ONE viewport's state (root or secondary; called from
/// `windows::render`). Takes the raw `Option<bool>` viewport fields; a
/// missing observation keeps the latency-biased default - missing focus
/// counts as focused, missing hidden counts as visible.
pub fn report_viewport(focused: Option<bool>, minimized: Option<bool>) {
    if focused.unwrap_or(true) {
        ANY_FOCUSED.store(true, Ordering::Relaxed);
    }
    if !minimized.unwrap_or(false) {
        ALL_HIDDEN.store(false, Ordering::Relaxed);
    }
}

/// Commit the frame's aggregated viewport state after every viewport
/// pass has reported: FOCUSED means ANY window is focused (focus floor),
/// HIDDEN means EVERY window is minimized (hidden heartbeat). Pacing
/// queries between frames (`pacing_floor`, `hidden_clamp`) read the
/// committed values.
pub fn observe(focused: Option<bool>, minimized: Option<bool>) {
    let was_focused = FOCUSED.swap(focused.unwrap_or(true), Ordering::Relaxed);
    HIDDEN.store(minimized.unwrap_or(false), Ordering::Relaxed);
    // Focusing a window is human intent: open the latency window so the
    // CPU governor cannot delay the first frames of a return to the app.
    if !was_focused && FOCUSED.load(Ordering::Relaxed) {
        crate::render::frame_cpu::mark_interaction();
    }
}

/// Finish the frame's viewport aggregation: commit the OR-ed focus and
/// AND-ed hidden state into the pacing statics.
pub fn finish_viewports() {
    observe(
        Some(ANY_FOCUSED.load(Ordering::Relaxed)),
        Some(ALL_HIDDEN.load(Ordering::Relaxed)),
    );
}

/// Whether every viewport is currently minimized/hidden.
pub fn hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

/// Output pacing floor for the current focus state (any window focused
/// passes the base floor through). A zero floor (explicit OFF) passes
/// through untouched.
pub fn pacing_floor(base: Duration) -> Duration {
    floor_for(FOCUSED.load(Ordering::Relaxed), base)
}

/// Pure core of [`pacing_floor`]: focused passes every floor through;
/// unfocused raises the floor to [`UNFOCUSED_FLOOR`], never lowers it.
fn floor_for(focused: bool, base: Duration) -> Duration {
    if focused || base.is_zero() {
        base
    } else {
        base.max(UNFOCUSED_FLOOR)
    }
}

/// Frame floor that keeps one frame's measured CPU inside `target_pct`
/// of one core (pure): `fps = clamp(10 * target_pct / cpu_ms, 1, 60)`,
/// then `floor = clamp(1000 / fps, 16ms, 1s)`. `target_pct <= 0`
/// (governor off) and a zero/unknown EMA both yield the 16ms floor.
pub fn budget_floor(ema_us: u64, target_pct: f32) -> Duration {
    if !target_pct.is_finite() || target_pct <= 0.0 || ema_us == 0 {
        return CPU_BUDGET_MIN_FLOOR;
    }
    let cpu_ms = ema_us as f32 / 1_000.0;
    let fps = (10.0 * target_pct / cpu_ms).clamp(CPU_BUDGET_MIN_FPS, CPU_BUDGET_MAX_FPS);
    let floor = Duration::from_secs_f32(1.0 / fps);
    floor.max(CPU_BUDGET_MIN_FLOOR).min(CPU_BUDGET_MAX_FLOOR)
}

/// Floor while a human is interacting: the first 150ms stay at 60fps
/// (latency), then an over-budget frame is capped at ~30fps. The cap is
/// a MIN with the measured budget floor, never a replacement: a budget
/// floor between 16.7ms and 33ms must keep its faster pace, and a very
/// slow host still gets the 33ms interaction tail rather than its much
/// slower unattended rate.
pub fn interactive_floor(ema_us: u64, target_pct: f32, age: Duration) -> Duration {
    let budget = budget_floor(ema_us, target_pct);
    if age.as_millis() < INTERACTIVE_FULL_MS as u128 || budget <= FULL_RATE_FLOOR {
        CPU_BUDGET_MIN_FLOOR
    } else {
        budget.min(INTERACTIVE_RELAXED_FLOOR)
    }
}

/// The full output-wake floor: focus pacing (unfocused raise) and the
/// adaptive CPU budget, combined with max. During interaction the
/// budget is replaced by [`interactive_floor`], which itself never paces
/// slower than the unattended budget (the 33ms tail is a cap, not a
/// floor). `interaction_age == None` applies the unattended budget.
pub fn budgeted_floor(
    base: Duration,
    ema_us: u64,
    target_pct: f32,
    interaction_age: Option<Duration>,
) -> Duration {
    budgeted_floor_for(
        FOCUSED.load(Ordering::Relaxed),
        base,
        ema_us,
        target_pct,
        interaction_age,
    )
}

/// Pure core of [`budgeted_floor`] with focus supplied by the caller:
/// tests must not read the process-global `FOCUSED` while other tests
/// mutate it.
fn budgeted_floor_for(
    focused: bool,
    base: Duration,
    ema_us: u64,
    target_pct: f32,
    interaction_age: Option<Duration>,
) -> Duration {
    let pacing = floor_for(focused, base);
    let budget = match interaction_age {
        Some(age) => interactive_floor(ema_us, target_pct, age),
        None => budget_floor(ema_us, target_pct),
    };
    pacing.max(budget)
}

/// Clamp a root repaint delay by the hidden heartbeat (pure core of
/// [`request_root_after`]): hidden requests shorter than the heartbeat
/// collapse onto it; longer waits (blink edges, backoff) pass through.
fn hidden_clamp(delay: Duration, hidden: bool) -> Duration {
    if hidden {
        delay.max(HIDDEN_HEARTBEAT)
    } else {
        delay
    }
}

/// Effective root repaint delay after single-pass and hidden clamping.
pub fn effective_root_delay(delay: Duration) -> Duration {
    hidden_clamp(wake_delay(delay), HIDDEN.load(Ordering::Relaxed))
}

/// Request a ROOT repaint after `delay`, hidden-aware: the delay first
/// keeps single-pass semantics ([`wake_delay`]), then - while
/// minimized or occluded - collapses to the [`HIDDEN_HEARTBEAT`] cadence
/// so an unmapped surface cannot spin the loop without its vblank brake.
pub fn request_root_after(ctx: &egui::Context, delay: Duration) {
    let delay = effective_root_delay(delay);
    ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
}

/// Wake ROOT immediately (single-pass) for an IPC request without the
/// hidden heartbeat clamp: when all viewports are hidden/occluded eframe
/// runs a zero-GPU logic-only pass (`App::logic`), so `terminator-ctl`
/// stays responsive while hidden at negligible CPU cost.
pub fn request_ipc_wake(ctx: &egui::Context) {
    ctx.request_repaint_after_for(SOON_SINGLE_PASS, egui::ViewportId::ROOT);
}

/// Arm an earlier output-wake target timestamp (ms since process start).
/// Returns `true` only when `target_ms` strictly improves on the currently
/// armed deadline, suppressing redundant cross-thread repaint calls during
/// high-rate PTY output bursts inside a pacing floor.
pub fn wake_dedup_arm(armed_ms: &AtomicU64, target_ms: u64) -> bool {
    let prev = armed_ms.fetch_min(target_ms, Ordering::Relaxed);
    target_ms < prev
}

/// Ask for a ROOT repaint "as soon as possible, but single-pass": a
/// [`SOON_SINGLE_PASS`] delay instead of a zero-delay
/// `request_repaint()` (which egui turns into TWO passes). Secondary
/// viewports render inside the root pass, so waking ROOT refreshes every
/// window.
pub fn request_soon_single_pass(ctx: &egui::Context) {
    request_root_after(ctx, SOON_SINGLE_PASS);
}

/// Margin added when compensating for egui's `predicted_dt` subtraction on
/// wall-clock/square-wave deadlines (blink edges, backoff/grace): absorbs f32
/// phase rounding and timer jitter so a single wakeup lands strictly past the
/// deadline instead of waking ~16.7ms early and double-/triple-firing.
pub const DEADLINE_SLACK: Duration = Duration::from_millis(2);

/// Clamp a wake delay so a due (ZERO) deadline still yields a
/// SINGLE-pass wake: egui 0.36 arms the double pass only for exactly
/// ZERO, while `predicted_dt` is subtracted from any non-zero delay, so
/// mapping a same-frame deadline to [`SOON_SINGLE_PASS`] keeps the
/// latency without the extra pass. A safety net, not a substitute for
/// consuming deadlines.
pub fn wake_delay(wait: Duration) -> Duration {
    wait.max(SOON_SINGLE_PASS)
}

/// Compensate a deadline wait for egui's `predicted_dt` subtraction
/// (`context.rs` `request_repaint_after`). A due (`ZERO`) deadline stays
/// [`SOON_SINGLE_PASS`]; a future deadline adds `predicted_dt + DEADLINE_SLACK`
/// so the real wakeup lands just past the edge on the very first pass.
pub fn deadline_wake(wait: Duration, predicted_dt: Duration) -> Duration {
    if wait.is_zero() {
        SOON_SINGLE_PASS
    } else {
        wait.saturating_add(predicted_dt)
            .saturating_add(DEADLINE_SLACK)
    }
}

/// Minimum wait imposed on visual-only animation deadlines (cursor blink,
/// blink-attribute text) while the CPU governor is actively budgeting
/// unattended output: prevents a blink edge from cutting in ahead of the
/// governor's frame floor and injecting unbudgeted frames. Idle blink edges
/// (800-1200ms) already exceed typical hardware budget floors so they pass
/// through untouched; human interaction and disabled-governor modes return
/// `Duration::ZERO`.
pub fn visual_deadline_floor(
    governor_enabled: bool,
    ema_us: u64,
    target_pct: f32,
    interaction_age: Option<Duration>,
) -> Duration {
    if !governor_enabled || ema_us == 0 || interaction_age.is_some() {
        return Duration::ZERO;
    }
    budget_floor(ema_us, target_pct)
}

/// Seconds until the next on/off edge of a duty-cycle square wave whose
/// clock reads `t` (seconds since process start).
fn next_edge(t: f32, period: f32, on: f32) -> Duration {
    let phase = t.rem_euclid(period);
    let until = if phase < on {
        on - phase
    } else {
        period - phase
    };
    Duration::from_secs_f32(until.max(0.0))
}

/// Earliest of a per-pane instant map (offset added to each entry) as a
/// delay from `now`; `Duration::ZERO` when already overdue.
fn min_map(m: &HashMap<PaneId, Instant>, offset: Duration, now: Instant) -> Option<Duration> {
    m.values()
        .map(|t| (*t + offset).saturating_duration_since(now))
        .min()
}

/// The next wakeup the UI needs, or `None` when truly idle. Deadlines
/// collected: cursor-blink and blink-text edges, spawn backoff
/// (`retry_at`), reconnect backoff (`reconnect_at`) and the exited-pane
/// auto-close grace (`exited_seen` + [`EXIT_GRACE`]).
pub fn next_deadline(
    now: Instant,
    now_s: f32,
    sess: &SessionMap,
    needs: Needs,
) -> Option<Duration> {
    next_deadline_paced(now, now_s, sess, needs, Duration::ZERO)
}

/// Like [`next_deadline`], but clamps visual-only animation deadlines
/// (`cursor_blink` and `blink_text`) to at least `visual_floor` so they cannot
/// fire unbudgeted extra frames ahead of the active CPU governor floor.
/// Live gestures and operational deadlines (`retry_at`, `reconnect_at`,
/// `exited_seen`) are never delayed by `visual_floor`.
pub fn next_deadline_paced(
    now: Instant,
    now_s: f32,
    sess: &SessionMap,
    needs: Needs,
    visual_floor: Duration,
) -> Option<Duration> {
    let mut out: Option<Duration> = None;
    let keep_min = |a: Option<Duration>, b: Option<Duration>| match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    };
    if needs.interacting {
        out = Some(INTERACT_SLICE);
    }
    if needs.cursor_blink {
        let edge = next_edge(now_s, CURSOR_PERIOD_S, CURSOR_ON_S).max(visual_floor);
        out = keep_min(out, Some(edge));
    }
    if needs.blink_text {
        let edge = next_edge(now_s, TEXT_BLINK_PERIOD_S, TEXT_BLINK_ON_S).max(visual_floor);
        out = keep_min(out, Some(edge));
    }
    out = keep_min(out, min_map(&sess.retry_at, Duration::ZERO, now));
    out = keep_min(out, min_map(&sess.reconnect_at, Duration::ZERO, now));
    out = keep_min(out, min_map(&sess.exited_seen, EXIT_GRACE, now));
    out
}

#[cfg(test)]
#[path = "cadence/tests.rs"]
mod tests;

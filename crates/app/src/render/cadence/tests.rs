//! Repaint cadence and adaptive CPU budget tests.

use super::*;

fn empty() -> SessionMap {
    crate::session_map::session_map()
}

#[test]
fn idle_without_needs_or_deadlines_is_none() {
    assert!(next_deadline(Instant::now(), 0.0, &empty(), Needs::default()).is_none());
}

/// Milliseconds, rounded: f32 duty math drifts a few 100ns, so edge
/// asserts compare at ~1ms resolution instead of exact equality.
fn close(actual: Duration, want_ms: i64) {
    let got = actual.as_millis() as i64;
    assert!(
        (got - want_ms).abs() <= 2,
        "edge {actual:?} ~= {want_ms}ms (got {got}ms)"
    );
}

#[test]
fn blink_edges_land_on_duty_boundaries() {
    close(next_edge(0.0, 2.0, 1.2), 1200);
    close(next_edge(1.2, 2.0, 1.2), 800);
    close(next_edge(1.9, 2.0, 1.2), 100);
    close(next_edge(0.2, 1.0, 0.5), 300);
    close(next_edge(0.6, 1.0, 0.5), 400);
    close(next_edge(-1.3, 2.0, 1.2), 500);
}

#[test]
fn picks_the_earliest_need() {
    let now = Instant::now();
    let needs = Needs {
        cursor_blink: true,
        blink_text: true,
        interacting: false,
    };
    let d = next_deadline(now, 0.25, &empty(), needs).expect("some deadline");
    assert_eq!(d, Duration::from_millis(250));

    let live = Needs {
        interacting: true,
        ..needs
    };
    assert_eq!(
        next_deadline(now, 0.25, &empty(), live),
        Some(INTERACT_SLICE)
    );
}

#[test]
fn backoff_and_grace_maps_contribute_deadlines() {
    let mut sess = empty();
    let now = Instant::now();
    sess.retry_at.insert(1, now + Duration::from_millis(150));
    sess.reconnect_at
        .insert(2, now + Duration::from_millis(300));
    sess.exited_seen.insert(3, now - Duration::from_millis(200));
    let d = next_deadline(now, 0.0, &sess, Needs::default()).expect("some deadline");
    assert_eq!(d, Duration::from_millis(50));
}

#[test]
fn overdue_instant_clamps_to_immediate() {
    let mut sess = empty();
    let now = Instant::now();
    sess.retry_at.insert(7, now - Duration::from_secs(1));
    let d = next_deadline(now, 0.0, &sess, Needs::default()).expect("some deadline");
    assert_eq!(d, Duration::ZERO);
}

#[test]
fn output_wake_waits_out_the_floor() {
    let floor = Duration::from_millis(16);
    let pred = Duration::from_micros(16_670);
    assert_eq!(
        output_wake_paced(Duration::ZERO, pred, floor),
        Duration::from_micros(32_670)
    );
    let pred60 = Duration::from_secs_f64(1.0 / 60.0);
    let d = output_wake_paced(Duration::from_millis(4), pred60, floor);
    let ms = d.as_secs_f64() * 1e3;
    assert!(
        (ms - 28.67).abs() < 0.01,
        "mid-floor delay {ms}ms ~= 28.67ms"
    );
    assert!(!d.is_zero());
}

#[test]
fn output_wake_is_immediate_once_the_floor_elapsed() {
    let floor = Duration::from_millis(16);
    let pred = Duration::from_millis(17);
    assert_eq!(output_wake_paced(floor, pred, floor), SOON_SINGLE_PASS);
    assert_eq!(
        output_wake_paced(Duration::from_millis(20), pred, floor),
        Duration::from_millis(1)
    );
    assert_eq!(
        output_wake_paced(Duration::from_secs(5), pred, floor),
        Duration::from_millis(1)
    );
    assert!(!SOON_SINGLE_PASS.is_zero());
}

#[test]
fn output_wake_with_floor_off_is_a_single_immediate_pass() {
    assert_eq!(
        output_wake_paced(Duration::ZERO, Duration::from_millis(16), Duration::ZERO),
        SOON_SINGLE_PASS
    );
}

#[test]
fn hidden_clamp_collapses_short_requests_onto_the_heartbeat() {
    let beat = HIDDEN_HEARTBEAT;
    assert_eq!(hidden_clamp(Duration::ZERO, true), beat);
    assert_eq!(hidden_clamp(SOON_SINGLE_PASS, true), beat);
    assert_eq!(hidden_clamp(Duration::from_millis(50), true), beat);
    assert_eq!(
        hidden_clamp(Duration::from_secs(2), true),
        Duration::from_secs(2)
    );
    assert_eq!(hidden_clamp(Duration::ZERO, false), Duration::ZERO);
    assert_eq!(hidden_clamp(SOON_SINGLE_PASS, false), SOON_SINGLE_PASS);
}

#[test]
fn cpu_budget_decision_table() {
    let ms = |d: Duration| d.as_millis() as i64;
    assert_eq!(ms(budget_floor(500, 1.0)), 50);
    assert_eq!(ms(budget_floor(1_000, 1.0)), 100);
    assert_eq!(ms(budget_floor(2_000, 1.0)), 200);
    assert_eq!(ms(budget_floor(3_300, 1.0)), 330);
    assert_eq!(ms(budget_floor(10_000, 1.0)), 1_000);
    assert_eq!(ms(budget_floor(20_000, 1.0)), 1_000);
    assert_eq!(ms(budget_floor(500, 2.0)), 25);
    assert_eq!(ms(budget_floor(1_000, 2.0)), 50);
    assert_eq!(ms(budget_floor(2_000, 2.0)), 100);
    assert_eq!(ms(budget_floor(2_000, 0.0)), 16);
    assert_eq!(ms(budget_floor(0, 1.0)), 16);
    assert_eq!(ms(budget_floor(100, 1.0)), 16, "fast frames keep 60fps");
}

#[test]
fn budgeted_floor_stacks_interactive_focus_and_budget() {
    let ms = |d: Duration| d.as_millis() as i64;
    assert_eq!(
        ms(budgeted_floor_for(
            true,
            Duration::from_millis(16),
            2_000,
            1.0,
            Some(Duration::ZERO)
        )),
        16
    );
    assert_eq!(
        ms(budgeted_floor_for(
            false,
            Duration::from_millis(16),
            500,
            1.0,
            None
        )),
        50
    );
    assert_eq!(
        ms(budgeted_floor_for(
            true,
            Duration::from_millis(16),
            2_000,
            1.0,
            None
        )),
        200
    );
    assert_eq!(
        ms(budgeted_floor_for(
            true,
            Duration::from_millis(16),
            2_600,
            1.0,
            None
        )),
        259
    );
}

#[test]
fn interaction_relaxes_only_after_the_full_latency_head() {
    let ms = |d: Duration| d.as_millis() as i64;
    assert_eq!(
        ms(interactive_floor(2_600, 1.0, Duration::from_millis(149))),
        16
    );
    assert_eq!(
        ms(interactive_floor(2_600, 1.0, Duration::from_millis(150))),
        33
    );
    assert_eq!(
        ms(interactive_floor(200, 1.0, Duration::from_millis(150))),
        20
    );
    assert_eq!(ms(interactive_floor(100, 1.0, Duration::from_secs(1))), 16);
    assert_eq!(
        ms(interactive_floor(10_000, 0.0, Duration::from_secs(1))),
        16
    );
}

#[test]
fn unfocused_floor_is_raised_never_lowered() {
    assert_eq!(floor_for(true, Duration::ZERO), Duration::ZERO);
    assert_eq!(
        floor_for(true, Duration::from_millis(16)),
        Duration::from_millis(16)
    );
    assert_eq!(floor_for(false, Duration::from_millis(16)), UNFOCUSED_FLOOR);
    assert_eq!(floor_for(false, Duration::ZERO), Duration::ZERO);
    assert_eq!(
        floor_for(false, Duration::from_millis(80)),
        Duration::from_millis(80)
    );
}

#[test]
fn viewport_aggregation_is_or_focus_and_hidden() {
    observe(Some(false), Some(false));
    begin_viewports();
    report_viewport(Some(false), Some(true));
    report_viewport(Some(true), Some(false));
    finish_viewports();
    assert!(!hidden());
    assert_eq!(
        pacing_floor(Duration::from_millis(16)),
        Duration::from_millis(16)
    );
    begin_viewports();
    report_viewport(Some(false), Some(true));
    report_viewport(Some(false), Some(true));
    finish_viewports();
    assert!(hidden());
    assert_eq!(pacing_floor(Duration::from_millis(16)), UNFOCUSED_FLOOR);
    begin_viewports();
    report_viewport(None, None);
    finish_viewports();
    assert!(!hidden());
    assert_eq!(
        pacing_floor(Duration::from_millis(16)),
        Duration::from_millis(16)
    );
    begin_viewports();
    report_viewport(Some(false), None);
    report_viewport(Some(false), Some(true));
    finish_viewports();
    assert!(!hidden());
    observe(Some(true), Some(false));
}

#[test]
fn wake_delay_clamps_only_due_deadlines() {
    assert_eq!(wake_delay(Duration::ZERO), SOON_SINGLE_PASS);
    assert_eq!(
        wake_delay(Duration::from_millis(50)),
        Duration::from_millis(50)
    );
}

#[test]
fn deadline_wake_compensates_predicted_dt_and_lands_past_edge() {
    let pred = Duration::from_micros(16_670);
    assert_eq!(deadline_wake(Duration::ZERO, pred), SOON_SINGLE_PASS);
    let req = deadline_wake(Duration::from_millis(800), pred);
    // After egui subtracts predicted_dt, the real timer lands strictly past
    // the 800ms edge so a single wakeup flips the blink phase.
    let effective = req.saturating_sub(pred);
    assert_eq!(effective, Duration::from_millis(800) + DEADLINE_SLACK);
    assert!(effective > Duration::from_millis(800));
}

#[test]
fn visual_floor_clamps_blink_edges_without_delaying_operational_deadlines() {
    let now = Instant::now();
    let needs = Needs {
        cursor_blink: true,
        blink_text: false,
        interacting: false,
    };
    // Cursor blink edge is 50ms away (1.15 -> 1.20), but governor floor is 300ms:
    // visual blink yields to the floor instead of firing an unbudgeted frame.
    let d = next_deadline_paced(now, 1.15, &empty(), needs, Duration::from_millis(300))
        .expect("clamped blink deadline");
    assert_eq!(d, Duration::from_millis(300));
    // Longer idle blink edge (800ms) is never shortened by a 300ms floor.
    let d = next_deadline_paced(now, 1.2, &empty(), needs, Duration::from_millis(300))
        .expect("idle blink deadline");
    close(d, 800);
    // Operational deadline (exit grace due in 50ms) bypasses the visual floor.
    let mut sess = empty();
    sess.exited_seen.insert(3, now - Duration::from_millis(200));
    let d = next_deadline_paced(now, 1.15, &sess, needs, Duration::from_millis(300))
        .expect("exit grace deadline");
    assert_eq!(d, Duration::from_millis(50));
    // Live interaction bypasses the visual floor too.
    let live = Needs {
        interacting: true,
        ..needs
    };
    let d = next_deadline_paced(now, 1.15, &empty(), live, Duration::from_millis(300))
        .expect("interact slice");
    assert_eq!(d, INTERACT_SLICE);
}

#[test]
fn visual_deadline_floor_only_applies_to_unattended_governed_frames() {
    assert_eq!(
        visual_deadline_floor(false, 2_000, 1.0, None),
        Duration::ZERO
    );
    assert_eq!(
        visual_deadline_floor(true, 2_000, 1.0, Some(Duration::from_millis(50))),
        Duration::ZERO
    );
    assert_eq!(visual_deadline_floor(true, 0, 1.0, None), Duration::ZERO);
    assert_eq!(
        visual_deadline_floor(true, 2_000, 1.0, None).as_millis(),
        200
    );
}

#[test]
fn viewport_hidden_combines_minimized_and_occluded() {
    assert_eq!(viewport_hidden(Some(true), None), Some(true));
    assert_eq!(viewport_hidden(None, Some(true)), Some(true));
    assert_eq!(viewport_hidden(Some(false), Some(true)), Some(true));
    assert_eq!(viewport_hidden(Some(false), None), Some(false));
    assert_eq!(viewport_hidden(None, Some(false)), Some(false));
    assert_eq!(viewport_hidden(Some(false), Some(false)), Some(false));
    assert_eq!(viewport_hidden(None, None), None);
}

#[test]
fn wake_dedup_arms_only_strictly_earlier_deadlines() {
    let armed = AtomicU64::new(u64::MAX);
    assert!(wake_dedup_arm(&armed, 1500));
    assert!(!wake_dedup_arm(&armed, 1500));
    assert!(!wake_dedup_arm(&armed, 1600));
    assert!(wake_dedup_arm(&armed, 1200));
    assert!(!wake_dedup_arm(&armed, 1200));
    armed.store(u64::MAX, Ordering::Release);
    assert!(wake_dedup_arm(&armed, 2000));
}

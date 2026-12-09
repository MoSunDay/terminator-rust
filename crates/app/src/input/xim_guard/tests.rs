use super::*;

#[test]
fn dead_xim_peer_error_matches_only_expected_opcodes() {
    let our_win = 0x0600_0005;
    let owner = 0x0040_0001;
    let prev = 0x0040_0002;
    let dead_ims = 0x0040_0007;

    assert!(is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_SEND_EVENT,
        dead_ims,
        our_win,
        owner,
        prev
    ));
    assert!(is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_CHANGE_PROPERTY,
        dead_ims,
        our_win,
        owner,
        prev
    ));
    assert!(is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_CHANGE_WINDOW_ATTRIBUTES,
        owner,
        our_win,
        owner,
        prev
    ));
    assert!(is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_CHANGE_WINDOW_ATTRIBUTES,
        prev,
        our_win,
        owner,
        prev
    ));

    // Never swallow BadWindow targeting our own window or unrelated requests.
    assert!(!is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_SEND_EVENT,
        our_win,
        our_win,
        owner,
        prev
    ));
    assert!(!is_dead_xim_peer_error(
        X_BAD_WINDOW,
        X_REQ_CHANGE_WINDOW_ATTRIBUTES,
        0x0999_0001,
        our_win,
        owner,
        prev
    ));
    assert!(!is_dead_xim_peer_error(
        9, // BadDrawable
        X_REQ_SEND_EVENT,
        dead_ims,
        our_win,
        owner,
        prev
    ));
    assert!(!is_dead_xim_peer_error(
        X_BAD_WINDOW,
        14, // X_GetGeometry
        dead_ims,
        our_win,
        owner,
        prev
    ));
}

#[test]
fn parses_xmodifiers_into_server_atom_name() {
    assert_eq!(
        server_atom_name(Some("@im=fcitx")).as_deref(),
        Some("@server=fcitx")
    );
    assert_eq!(
        server_atom_name(Some("@im=ibus")).as_deref(),
        Some("@server=ibus")
    );
    assert_eq!(
        server_atom_name(Some("@foo=bar@im=fcitx5")).as_deref(),
        Some("@server=fcitx5")
    );
    assert_eq!(server_atom_name(Some("@im=none")), None);
    assert_eq!(server_atom_name(Some("@im=local")), None);
    assert_eq!(server_atom_name(Some("@im=")), None);
    assert_eq!(server_atom_name(Some("")), None);
    assert_eq!(server_atom_name(None), None);
}

#[test]
fn detects_blocking_x11_poll_and_ignores_epoll_or_timed_poll() {
    // Real `/proc/993741/task/993741/syscall` captured during the XIfEvent freeze.
    let stuck_x86 =
        "7 0x7ffc4248cee8 0x1 0xffffffff 0x604308ed2590 0x0 0x1 0x7ffc4248cea0 0x76840951b75d\n";
    assert!(is_blocking_poll_syscall(stuck_x86, Some(7), 271));

    // 64-bit sign-extended -1 timeout.
    let stuck_64 = "7 0x1000 0x1 0xffffffffffffffff 0x0 0x0 0x0 0x0 0x0\n";
    assert!(is_blocking_poll_syscall(stuck_64, Some(7), 271));

    // aarch64 / ppoll with NULL timespec (infinite timeout).
    let stuck_ppoll = "73 0x1000 0x1 0x0 0x0 0x0 0x0 0x0 0x0\n";
    assert!(is_blocking_poll_syscall(stuck_ppoll, None, 73));

    // Timed poll (e.g. 200ms = 0xc8) is NOT an infinite XIfEvent wait.
    let timed_poll = "7 0x1000 0x1 0xc8 0x0 0x0 0x0 0x0 0x0\n";
    assert!(!is_blocking_poll_syscall(timed_poll, Some(7), 271));

    // Multi-fd poll is NOT xcb_wait_for_event's 1-fd poll.
    let multi_fd = "7 0x1000 0x2 0xffffffff 0x0 0x0 0x0 0x0 0x0\n";
    assert!(!is_blocking_poll_syscall(multi_fd, Some(7), 271));

    // Normal idle winit calloop (`epoll_pwait` = 281).
    let epoll = "281 0x1b 0x7683bc0088e0 0x400 0xffffffffffffffff 0x0 0x0 0x0 0x0\n";
    assert!(!is_blocking_poll_syscall(epoll, Some(7), 271));

    assert!(!is_blocking_poll_syscall("running\n", Some(7), 271));
}

#[test]
fn stuck_dwell_is_fast_for_dead_peer_and_patient_for_live_replacement() {
    assert_eq!(stuck_dwell_ms(true, true), 50);
    assert_eq!(stuck_dwell_ms(true, false), 50);
    assert_eq!(stuck_dwell_ms(false, false), 50);
    assert_eq!(stuck_dwell_ms(false, true), 500);
}

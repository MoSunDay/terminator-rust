//! PTY integration and environment plumbing tests.

use super::row_text;
use crate::task::{self, SessionOpts};

fn wait_output(sess: &mut crate::task::Session, millis: u64) {
    for _ in 0..(millis / 10) {
        task::pump(sess).expect("pump");
        if sess.exit.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn pty_roundtrip_printf() {
    let opts = SessionOpts::command(
        30,
        5,
        vec![
            "printf".to_string(),
            "\x1b[31mRED\x1b[0m ok\\nsecond-line".to_string(),
        ],
    );
    let mut sess = task::spawn_session(&opts).expect("session");
    for _ in 0..50 {
        wait_output(&mut sess, 100);
        if sess.exit.is_some() {
            break;
        }
    }
    task::pump(&mut sess).expect("pump");
    let frame = task::frame(&mut sess).expect("frame");
    let text: Vec<String> = (0..frame.rows as usize)
        .map(|y| row_text(&frame, y))
        .collect();
    let joined = text.join("|");
    assert!(joined.contains("RED"), "grid was: {joined:?}");
    assert!(joined.contains("second-line"), "grid was: {joined:?}");
    let red = frame.cells[0][0].fg.expect("palette red");
    assert!(
        red.r > red.g && red.r > red.b,
        "expected reddish, got {red:?}"
    );
}

#[test]
fn pty_echo_and_resize() {
    let opts = SessionOpts::command(20, 4, vec!["cat".to_string()]);
    let mut sess = task::spawn_session(&opts).expect("session");
    task::write(&sess, b"ping\n").expect("write");
    let mut found = false;
    for _ in 0..30 {
        wait_output(&mut sess, 100);
        let frame = task::frame(&mut sess).expect("frame");
        if row_text(&frame, 0).starts_with("ping") {
            found = true;
            break;
        }
    }
    assert!(found, "echo did not come back");
    task::resize(&mut sess, 40, 10, 8, 16).expect("resize");
    task::write(&sess, b"\x1b[6n").expect("cursor query");
    // After resize the terminal reports 40 columns (CPR comes back too).
    let mut resized = false;
    for _ in 0..30 {
        wait_output(&mut sess, 100);
        let frame = task::frame(&mut sess).expect("frame");
        if frame.cols == 40 {
            resized = true;
            break;
        }
    }
    assert!(resized, "resize did not apply");
}

#[test]
fn pty_exit_status_propagates() {
    let opts = SessionOpts::command(
        20,
        4,
        vec!["sh".to_string(), "-c".to_string(), "exit 7".to_string()],
    );
    let mut sess = task::spawn_session(&opts).expect("session");
    for _ in 0..100 {
        wait_output(&mut sess, 100);
        if sess.exit.is_some() {
            break;
        }
    }
    assert_eq!(sess.exit, Some(7));
}

#[test]
fn terminate_is_safe_on_dead_session() {
    let opts = SessionOpts::command(20, 4, vec!["true".to_string()]);
    let mut sess = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            println!("skip: cannot spawn pty session: {e}");
            return;
        }
    };
    for _ in 0..50 {
        wait_output(&mut sess, 100);
        if sess.exit.is_some() {
            break;
        }
    }
    task::terminate(&mut sess);
    for _ in 0..10 {
        wait_output(&mut sess, 50);
        if sess.exit.is_some() {
            break;
        }
    }
    assert!(sess.exit.is_some(), "exit status should still be visible");
}

#[test]
fn terminate_kills_live_child_and_cleans_up() {
    let opts = SessionOpts::command(20, 4, vec!["sleep".to_string(), "300".to_string()]);
    let mut sess = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    let pid = task::child_pid(&sess);
    assert!(pid > 0);
    task::terminate(&mut sess);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut dead = false;
    while std::time::Instant::now() < deadline {
        if matches!(crate::pty::pty_wait(pid, true), Ok(Some(_))) {
            dead = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(dead, "child {pid} survived terminate()");
}

#[test]
fn write_after_reader_closed_fd_is_ok() {
    let opts = SessionOpts::command(20, 4, vec!["sleep".to_string(), "300".to_string()]);
    let mut sess = match task::spawn_session(&opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    task::terminate(&mut sess);
    std::thread::sleep(std::time::Duration::from_millis(400));
    match task::write(&sess, b"x") {
        Ok(()) => {}
        Err(e) => panic!("write after fd close must be Ok, got {e}"),
    }
}

#[test]
fn pty_spawn_resolves_the_slave_device() {
    let h = crate::pty::open_pty(80, 24, &["/bin/sh", "-c", "printf pty-ok; exit 7"], &[])
        .expect("open_pty must resolve the pty slave device");

    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        // SAFETY: plain read into a valid buffer.
        let n = unsafe { libc::read(h.master_fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("pty-ok"), "pty output was {text:?}");
    assert_eq!(crate::pty::pty_wait(h.child_pid, false).unwrap(), Some(7));
}

#[test]
fn pty_declares_truecolor_and_honors_explicit_override() {
    for override_value in [None, Some("24bit")] {
        let mut opts = SessionOpts::command(
            40,
            4,
            vec![
                "sh".into(),
                "-c".into(),
                "printf '%s' \"$COLORTERM\"".into(),
            ],
        );
        if let Some(value) = override_value {
            opts.env.push(format!("COLORTERM={value}"));
        }
        let mut sess = task::spawn_session(&opts).expect("session");
        wait_output(&mut sess, 2000);
        task::pump(&mut sess).expect("pump");
        let frame = task::frame(&mut sess).expect("frame");
        assert_eq!(row_text(&frame, 0), override_value.unwrap_or("truecolor"));
    }
}

#[test]
fn pty_does_not_inherit_parent_no_color() {
    for override_value in [None, Some("1")] {
        let mut opts = SessionOpts::command(
            40,
            4,
            vec![
                "sh".into(),
                "-c".into(),
                "printf '%s' \"${NO_COLOR-unset}\"".into(),
            ],
        );
        if let Some(value) = override_value {
            opts.env.push(format!("NO_COLOR={value}"));
        }
        let mut sess = task::spawn_session(&opts).expect("session");
        wait_output(&mut sess, 2000);
        task::pump(&mut sess).expect("pump");
        let frame = task::frame(&mut sess).expect("frame");
        assert_eq!(row_text(&frame, 0), override_value.unwrap_or("unset"));
    }
}

#[test]
fn resize_after_reader_closed_fd_is_ok() {
    let opts = SessionOpts::command(20, 4, vec!["true".to_string()]);
    let mut sess = task::spawn_session(&opts).expect("session");
    for _ in 0..100 {
        if task::reader_done(&sess) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(task::reader_done(&sess), "reader should close master fd");
    // Even if another descriptor reuses the old raw fd number, resize must
    // not issue TIOCSWINSZ against it.
    let _other = std::fs::File::open("/dev/null").expect("/dev/null");
    task::resize(&mut sess, 60, 20, 9, 18).expect("resize after close must be Ok");
    assert!(task::dup_master(&sess).is_err());
}

#[test]
fn terminate_clears_pid_and_skips_reaped_child() {
    let opts = SessionOpts::command(20, 4, vec!["true".to_string()]);
    let mut sess = task::spawn_session(&opts).expect("session");
    for _ in 0..100 {
        wait_output(&mut sess, 50);
        if sess.exit.is_some() && task::reader_done(&sess) {
            break;
        }
    }
    assert!(sess.exit.is_some());
    task::terminate(&mut sess);
    assert_eq!(task::child_pid(&sess), 0);
}

#[test]
fn extra_env_overrides_term_and_lang_without_shadowing() {
    let mut opts = SessionOpts::command(
        60,
        4,
        vec![
            "sh".into(),
            "-c".into(),
            "printf '%s|%s|%s' \"$TERM\" \"$TERM_PROGRAM\" \"$LANG\"".into(),
        ],
    );
    opts.env = vec![
        "TERM=vt100".into(),
        "TERM_PROGRAM=custom-term".into(),
        "LANG=POSIX".into(),
    ];
    let mut sess = task::spawn_session(&opts).expect("session");
    for _ in 0..50 {
        wait_output(&mut sess, 100);
        if sess.exit.is_some() {
            break;
        }
    }
    task::pump(&mut sess).expect("pump");
    let frame = task::frame(&mut sess).expect("frame");
    assert_eq!(row_text(&frame, 0), "vt100|custom-term|POSIX");
}

#[test]
fn adopt_session_closes_master_fd_on_terminal_error() {
    let mut fds = [0 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // Keep write end open; hand read end to adopt_session with invalid 0x0 size.
    let raw = fds[0];
    let handle = crate::pty::PtyHandle {
        master_fd: raw,
        child_pid: 0,
    };
    let opts = SessionOpts::command(0, 0, vec!["true".into()]);
    let res = task::adopt_session(handle, None, &opts);
    assert!(res.is_err(), "0x0 terminal must fail");
    let rc = unsafe { libc::fcntl(raw, libc::F_GETFD) };
    assert_eq!(rc, -1, "adopt_session must close master_fd on early error");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EBADF)
    );
    unsafe { libc::close(fds[1]) };
}

#[test]
fn nonblocking_write_never_stalls_on_unreading_child() {
    // `sleep 30` does not read stdin: writing 32 KiB exceeds the Linux PTY
    // input buffer (~4 KiB) and used to block the UI thread indefinitely.
    let opts = SessionOpts::command(40, 8, vec!["sleep".into(), "30".into()]);
    let mut sess = task::spawn_session(&opts).expect("session");
    let big = vec![b'x'; 32 * 1024];
    let t0 = std::time::Instant::now();
    task::write(&sess, &big).expect("nonblocking enqueue");
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(200),
        "write stalled for {:?}",
        t0.elapsed()
    );
    // Over-cap write (> 4 MiB) must fail atomically instead of silently
    // truncating a bracketed-paste tail.
    let huge = vec![b'y'; 4 * 1024 * 1024 + 64];
    assert!(task::write(&sess, &huge).is_err());
    task::terminate(&mut sess);
}

#[test]
fn edge_triggered_wake_coalesces_pty_flood() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let mut opts = SessionOpts::command(
        80,
        24,
        vec![
            "sh".into(),
            "-c".into(),
            "head -c 262144 /dev/zero | tr '\\0' 'A'".into(),
        ],
    );
    opts.wake = Some(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));
    let mut sess = task::spawn_session(&opts).expect("session");
    // Let the child finish writing 256 KiB before the UI calls pump():
    // edge-triggered wakeup fires only on empty->non-empty + exit (~2 wakes),
    // instead of once per 8 KiB chunk (32+ wakes).
    std::thread::sleep(std::time::Duration::from_millis(200));
    let wake_count = wakes.load(Ordering::Relaxed);
    assert!(
        wake_count <= 4,
        "expected coalesced edge wakes <= 4, got {wake_count}"
    );
    for _ in 0..50 {
        task::pump(&mut sess).expect("pump");
        if sess.exit.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(sess.exit, Some(0));
}

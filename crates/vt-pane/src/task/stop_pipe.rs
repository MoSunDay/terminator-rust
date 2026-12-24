//! Self-pipe shutdown wakeup for `pty-reader`.
//!
//! Replaces the 200ms `poll(2)` timeout with an indefinite wait (`timeout = -1`)
//! on `[master_fd, stop_rx]`: idle panes cause zero periodic kernel wakeups
//! regardless of pane count, while `stop_reader`/`terminate` (or dropping the
//! `Session`) wakes the reader thread in microseconds.
//!
//! Pure free functions over `OwnedFd`.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Outcome of waiting for PTY readability or a stop signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum PollStatus {
    /// Master fd has data or hangup ready to read.
    Ready,
    /// Stop pipe signaled or closed (or poll timed out on fallback).
    StopOrTimeout,
    /// `EINTR` — caller should retry.
    Interrupted,
    /// Fatal poll error.
    Error,
}

/// Detailed readiness events from [`poll_io`], supporting both read/write
/// readiness on the master PTY fd and non-destructive wakeups on `stop_rx`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PollIo {
    pub readable: bool,
    pub writable: bool,
    pub wake_signaled: bool,
    pub wake_hup: bool,
    pub interrupted: bool,
    pub error: bool,
}

/// Drain all pending wake bytes from `stop_rx` (non-blocking) so a write-queue
/// wakeup does not immediately re-trigger `poll`.
pub(crate) fn drain_pipe(rx: Option<&OwnedFd>) {
    let Some(fd) = rx else {
        return;
    };
    let mut scratch = [0u8; 64];
    loop {
        // SAFETY: non-blocking read into a valid stack buffer.
        let n = unsafe { libc::read(fd.as_raw_fd(), scratch.as_mut_ptr().cast(), scratch.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Wait until `master_fd` is readable/writable/hung-up or `stop_rx` signals.
/// `want_read` may be false when the coalescing read buffer is full so
/// outbound `POLLOUT` writes and `stop_rx` wakeups still make progress.
/// When `stop_rx` is `None`, falls back to a 200ms timed poll.
pub(crate) fn poll_io(
    master_fd: RawFd,
    stop_rx: Option<&OwnedFd>,
    want_read: bool,
    want_write: bool,
) -> PollIo {
    let mut events = 0;
    if want_read {
        events |= libc::POLLIN;
    }
    if want_write {
        events |= libc::POLLOUT;
    }
    // POSIX poll(2) still reports POLLHUP/POLLERR even when events == 0.
    // Ignore master_fd (fd = -1) whenever neither read nor write is wanted so
    // a hung-up child under read backpressure cannot spin at 100% CPU.
    let poll_master_fd = if want_read || want_write {
        master_fd
    } else {
        -1
    };
    let mut pfds = [
        libc::pollfd {
            fd: poll_master_fd,
            events,
            revents: 0,
        },
        libc::pollfd {
            fd: stop_rx.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let (nfds, timeout) = if stop_rx.is_some() { (2, -1) } else { (1, 200) };
    // SAFETY: `pfds` has at least `nfds` valid entries.
    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::EINTR) {
            PollIo {
                interrupted: true,
                ..PollIo::default()
            }
        } else {
            PollIo {
                error: true,
                ..PollIo::default()
            }
        };
    }
    if rc == 0 {
        return PollIo::default();
    }
    let mrev = pfds[0].revents;
    let wrev = if stop_rx.is_some() {
        pfds[1].revents
    } else {
        0
    };
    PollIo {
        readable: (mrev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0,
        writable: (mrev & libc::POLLOUT) != 0,
        wake_signaled: wrev != 0,
        wake_hup: (wrev & (libc::POLLHUP | libc::POLLNVAL)) != 0,
        interrupted: false,
        error: (mrev & libc::POLLNVAL) != 0,
    }
}

fn configure_fd(fd: RawFd) -> bool {
    // SAFETY: plain POSIX fcntl on a freshly created pipe descriptor.
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
            return false;
        }
        let fl_flags = libc::fcntl(fd, libc::F_GETFL);
        if fl_flags < 0 || libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK) < 0 {
            return false;
        }
    }
    true
}

/// Create a non-blocking `O_CLOEXEC` pipe `(read_end, write_end)`.
/// Returns `None` on fd exhaustion so the caller can fall back to timed poll.
pub(crate) fn open() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: valid 2-element array for POSIX pipe(2).
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: pipe(2) succeeded and returned two freshly owned fds.
    let rx = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let tx = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    if !configure_fd(rx.as_raw_fd()) || !configure_fd(tx.as_raw_fd()) {
        return None;
    }
    Some((rx, tx))
}

/// Wake a reader parked in [`poll_master`]. Non-blocking, idempotent, safe to
/// call multiple times or after the reader already exited.
pub(crate) fn signal(tx: Option<&OwnedFd>) {
    let Some(fd) = tx else {
        return;
    };
    let byte = [1u8; 1];
    // SAFETY: 1-byte non-blocking write to a valid owned pipe fd.
    let _ = unsafe { libc::write(fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
}

/// Park until `master_fd` is readable/hung-up or `stop_rx` signals/closes.
/// When `stop_rx` is `None`, falls back to a 200ms timed poll.
#[allow(dead_code)]
pub(crate) fn poll_master(master_fd: RawFd, stop_rx: Option<&OwnedFd>) -> PollStatus {
    let mut pfds = [
        libc::pollfd {
            fd: master_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stop_rx.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let (nfds, timeout) = if stop_rx.is_some() { (2, -1) } else { (1, 200) };
    // SAFETY: `pfds` has at least `nfds` valid entries.
    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::EINTR) {
            PollStatus::Interrupted
        } else {
            PollStatus::Error
        };
    }
    if rc == 0 {
        return PollStatus::StopOrTimeout;
    }
    if stop_rx.is_some() && pfds[1].revents != 0 {
        return PollStatus::StopOrTimeout;
    }
    PollStatus::Ready
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn signal_wakes_poll_immediately() {
        let (dummy_rx, _dummy_tx) = open().expect("dummy pipe");
        let (stop_rx, stop_tx) = open().expect("stop pipe");
        let h = thread::spawn(move || poll_master(dummy_rx.as_raw_fd(), Some(&stop_rx)));
        thread::sleep(Duration::from_millis(15));
        let t0 = Instant::now();
        signal(Some(&stop_tx));
        assert_eq!(h.join().expect("join"), PollStatus::StopOrTimeout);
        assert!(t0.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn drop_write_end_wakes_poll_via_pollhup() {
        let (dummy_rx, _dummy_tx) = open().expect("dummy pipe");
        let (stop_rx, stop_tx) = open().expect("stop pipe");
        let h = thread::spawn(move || poll_master(dummy_rx.as_raw_fd(), Some(&stop_rx)));
        thread::sleep(Duration::from_millis(15));
        let t0 = Instant::now();
        drop(stop_tx);
        assert_eq!(h.join().expect("join"), PollStatus::StopOrTimeout);
        assert!(t0.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn data_on_master_reports_ready() {
        let (master_rx, master_tx) = open().expect("master pipe");
        let (stop_rx, _stop_tx) = open().expect("stop pipe");
        signal(Some(&master_tx));
        assert_eq!(
            poll_master(master_rx.as_raw_fd(), Some(&stop_rx)),
            PollStatus::Ready
        );
    }

    #[test]
    fn poll_io_reports_error_on_pollnval() {
        let (stop_rx, _stop_tx) = open().expect("stop pipe");
        // Use a high, never-opened fd rather than a closed fd number that a
        // parallel test thread could immediately recycle.
        let ev = poll_io(999_999, Some(&stop_rx), true, false);
        assert!(ev.error, "expected POLLNVAL -> error: {ev:?}");
    }

    #[test]
    fn poll_io_ignores_pollhup_when_backpressured() {
        let (master_rx, master_tx) = open().expect("master pipe");
        drop(master_tx); // master_rx now permanently has POLLHUP
        let (stop_rx, stop_tx) = open().expect("stop pipe");
        let h = thread::spawn(move || poll_io(master_rx.as_raw_fd(), Some(&stop_rx), false, false));
        thread::sleep(Duration::from_millis(25));
        let t0 = Instant::now();
        signal(Some(&stop_tx));
        let ev = h.join().expect("join");
        assert!(ev.wake_signaled, "expected wake signal: {ev:?}");
        assert!(!ev.readable, "must not report POLLHUP while paused: {ev:?}");
        assert!(t0.elapsed() < Duration::from_millis(100));
    }
}

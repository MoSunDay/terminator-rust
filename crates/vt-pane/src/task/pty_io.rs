//! Non-blocking bidirectional PTY I/O: bounded coalescing read buffer,
//! edge-triggered wakeup, and async `POLLOUT` outbound write queue.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::stop_pipe;
use super::Wake;
use crate::pty;

#[path = "pty_write.rs"]
mod pty_write;
pub(crate) use pty_write::{
    enqueue_write, flush_queue, has_pending_write, new_write_queue, OutQueue, MAX_WRITE_QUEUE,
};

/// Maximum unread PTY bytes buffered before applying kernel PTY backpressure.
pub(crate) const MAX_READ_BUF: usize = 2 * 1024 * 1024;
/// Maximum PTY bytes fed to `vt_write` in one UI `pump()` call.
pub(crate) const PUMP_BUDGET: usize = 1024 * 1024;
/// Greedy non-blocking read chunk size per syscall.
const READ_CHUNK: usize = 64 * 1024;

pub(crate) type MasterSlot = Arc<Mutex<Option<Arc<OwnedFd>>>>;

pub(crate) struct PtyPipe {
    pub buf: VecDeque<u8>,
    pub exit: Option<i32>,
    pub reader_closed: bool,
    pub dropped: bool,
}

pub(crate) type ReadPipe = Arc<Mutex<PtyPipe>>;

pub(crate) type ClosedSignal = Arc<(Mutex<bool>, Condvar)>;

pub(crate) fn new_read_pipe() -> ReadPipe {
    Arc::new(Mutex::new(PtyPipe {
        buf: VecDeque::new(),
        exit: None,
        reader_closed: false,
        dropped: false,
    }))
}

pub(crate) fn new_closed_signal() -> ClosedSignal {
    Arc::new((Mutex::new(false), Condvar::new()))
}

pub(crate) fn clone_master(slot: &MasterSlot) -> Option<Arc<OwnedFd>> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Enable `O_NONBLOCK` on a PTY master descriptor.
pub(crate) fn set_nonblocking(fd: RawFd) {
    // SAFETY: plain POSIX fcntl on an open descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn drain_pipe_inner(
    pipe: &ReadPipe,
    out: &mut Vec<u8>,
    wake_tx: Option<&OwnedFd>,
    limit: Option<usize>,
    synthesize_on_close: bool,
) -> (Option<i32>, bool) {
    out.clear();
    let mut guard = pipe.lock().unwrap_or_else(|e| e.into_inner());
    let was_full = guard.buf.len() >= MAX_READ_BUF;
    let take = match limit {
        Some(cap) => guard.buf.len().min(cap),
        None => guard.buf.len(),
    };
    if take > 0 {
        let (a, b) = guard.buf.as_slices();
        if take <= a.len() {
            out.extend_from_slice(&a[..take]);
        } else {
            out.extend_from_slice(a);
            out.extend_from_slice(&b[..(take - a.len())]);
        }
        guard.buf.drain(..take);
        if guard.buf.is_empty() && guard.buf.capacity() > READ_CHUNK {
            guard.buf.shrink_to(READ_CHUNK);
        }
    }
    let has_more = !guard.buf.is_empty();
    let exit = if has_more {
        None
    } else if guard.exit.is_some() {
        guard.exit
    } else if synthesize_on_close && guard.reader_closed {
        Some(0)
    } else {
        None
    };
    let now_has_room = was_full && guard.buf.len() < MAX_READ_BUF;
    drop(guard);
    if now_has_room {
        stop_pipe::signal(wake_tx);
    }
    (exit, has_more)
}

/// Drain up to `PUMP_BUDGET` buffered bytes; withholds `exit` while bytes remain.
pub(crate) fn drain_pipe(
    pipe: &ReadPipe,
    out: &mut Vec<u8>,
    wake_tx: Option<&OwnedFd>,
) -> (Option<i32>, bool) {
    drain_pipe_inner(pipe, out, wake_tx, Some(PUMP_BUDGET), true)
}

/// Drain all buffered bytes unconditionally (used before migration snapshots).
pub(crate) fn drain_pipe_all(
    pipe: &ReadPipe,
    out: &mut Vec<u8>,
    wake_tx: Option<&OwnedFd>,
) -> Option<i32> {
    drain_pipe_inner(pipe, out, wake_tx, None, false).0
}

/// Wait up to `timeout` for the reader thread to finish closing the master fd.
pub(crate) fn wait_closed(sig: &ClosedSignal, timeout: Duration) -> bool {
    let (lock, cvar) = &**sig;
    let deadline = Instant::now() + timeout;
    let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !*done {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return false;
        }
        let (g, res) = cvar
            .wait_timeout(done, rem)
            .unwrap_or_else(|e| e.into_inner());
        done = g;
        if res.timed_out() && !*done {
            return false;
        }
    }
    true
}

fn reap_exit_status(pid: i32, on_error: i32, reaped: &AtomicBool) -> i32 {
    if pid <= 0 {
        return -1;
    }
    match pty::pty_wait(pid, false) {
        Ok(Some(code)) => {
            reaped.store(true, Ordering::Release);
            code
        }
        _ => on_error,
    }
}

fn fire_wake(wake: &Option<Wake>) {
    if let Some(w) = wake.as_ref() {
        w();
    }
}

fn read_state(pipe: &ReadPipe) -> (bool, bool) {
    let guard = pipe.lock().unwrap_or_else(|e| e.into_inner());
    (guard.buf.len() < MAX_READ_BUF, guard.dropped)
}

fn publish_bytes(pipe: &ReadPipe, bytes: &[u8], wake: &Option<Wake>) -> bool {
    let mut guard = pipe.lock().unwrap_or_else(|e| e.into_inner());
    if guard.dropped {
        return false;
    }
    let was_empty = guard.buf.is_empty();
    guard.buf.extend(bytes);
    drop(guard);
    if was_empty {
        fire_wake(wake);
    }
    true
}

fn publish_exit(pipe: &ReadPipe, status: i32, wake: &Option<Wake>) {
    let mut guard = pipe.lock().unwrap_or_else(|e| e.into_inner());
    if guard.exit.is_none() {
        guard.exit = Some(status);
    }
    drop(guard);
    fire_wake(wake);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn reader_loop(
    fd_arc: Arc<OwnedFd>,
    master_slot: MasterSlot,
    pid: i32,
    stop: Arc<AtomicBool>,
    stop_rx: Option<OwnedFd>,
    closed: Arc<AtomicBool>,
    closed_sig: ClosedSignal,
    reaped: Arc<AtomicBool>,
    pipe: ReadPipe,
    out_queue: OutQueue,
    wake: Option<Wake>,
) {
    let fd = fd_arc.as_raw_fd();
    set_nonblocking(fd);
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (want_read, dropped) = read_state(&pipe);
        if dropped {
            break;
        }
        let want_write = has_pending_write(&out_queue);
        let ev = stop_pipe::poll_io(fd, stop_rx.as_ref(), want_read, want_write);
        if ev.interrupted {
            continue;
        }
        if ev.error {
            publish_exit(&pipe, -1, &wake);
            break;
        }
        if ev.wake_signaled {
            stop_pipe::drain_pipe(stop_rx.as_ref());
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if ev.wake_hup {
                // Write end dropped (Session dropped).
                break;
            }
            // Otherwise it was a write-queue or read-room wakeup: continue loop.
        }
        if ev.writable || want_write {
            let _ = flush_queue(fd, &out_queue);
        }
        if !ev.readable || !want_read {
            continue;
        }
        // Greedy non-blocking drain up to MAX_READ_BUF; pauses without blocking
        // so POLLOUT and stop_rx remain responsive under backpressure.
        let mut exited = false;
        loop {
            let (has_room, dropped) = read_state(&pipe);
            if stop.load(Ordering::Relaxed) || dropped {
                exited = true;
                break;
            }
            if !has_room {
                break;
            }
            // SAFETY: `fd_arc` keeps `fd` open for the entire read.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                if !publish_bytes(&pipe, &buf[..n as usize], &wake) {
                    exited = true;
                    break;
                }
                continue;
            }
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if n < 0 && (err == libc::EAGAIN || err == libc::EWOULDBLOCK) {
                break;
            }
            if n < 0 && err == libc::EINTR {
                continue;
            }
            let on_err = if n == 0 || err == libc::EIO { 0 } else { -1 };
            publish_exit(&pipe, reap_exit_status(pid, on_err, &reaped), &wake);
            exited = true;
            break;
        }
        if exited {
            break;
        }
    }
    pipe.lock().unwrap_or_else(|e| e.into_inner()).reader_closed = true;
    out_queue.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    // Clear master_slot and close the kernel fd BEFORE publishing `closed = true`
    // so `reader_done()` strictly guarantees the master fd is already closed.
    master_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(fd_arc);
    closed.store(true, Ordering::Release);
    let (lock, cvar) = &*closed_sig;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cvar.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_pipe_preserves_exit_code_and_tail_bytes_atomically() {
        let pipe = new_read_pipe();
        publish_bytes(&pipe, b"tail-output", &None);
        publish_exit(&pipe, 42, &None);
        pipe.lock().unwrap().reader_closed = true;

        let mut out = Vec::new();
        let (exit, has_more) = drain_pipe(&pipe, &mut out, None);
        assert_eq!(out, b"tail-output");
        assert_eq!(exit, Some(42));
        assert!(!has_more);
    }

    #[test]
    fn drain_pipe_synthesizes_zero_only_when_reader_closed_empty_without_exit() {
        let pipe = new_read_pipe();
        let mut out = Vec::new();
        assert_eq!(drain_pipe(&pipe, &mut out, None), (None, false));

        pipe.lock().unwrap().reader_closed = true;
        assert_eq!(drain_pipe(&pipe, &mut out, None), (Some(0), false));
        assert_eq!(drain_pipe_all(&pipe, &mut out, None), None);
    }
}

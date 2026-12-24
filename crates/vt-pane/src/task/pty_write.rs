//! Async non-blocking outbound PTY write queue drained on `POLLOUT`.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};

use super::super::stop_pipe;
use super::{clone_master, MasterSlot};

/// Maximum queued outbound bytes waiting for `POLLOUT`.
pub(crate) const MAX_WRITE_QUEUE: usize = 4 * 1024 * 1024;

pub(crate) struct WriteQueue {
    pub pending: VecDeque<u8>,
    pub closed: bool,
}

pub(crate) type OutQueue = Arc<Mutex<WriteQueue>>;

pub(crate) fn new_write_queue() -> OutQueue {
    Arc::new(Mutex::new(WriteQueue {
        pending: VecDeque::new(),
        closed: false,
    }))
}

/// Non-blocking write into the PTY master; `EAGAIN` remainder queues for
/// `POLLOUT` drain. Refuses over-cap writes atomically before writing any
/// prefix so bracketed paste (`\x1b[200~...\x1b[201~`) is never truncated.
pub(crate) fn enqueue_write(
    master: &MasterSlot,
    queue: &OutQueue,
    wake_tx: Option<&OwnedFd>,
    data: &[u8],
) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let Some(fd) = clone_master(master) else {
        return Ok(());
    };
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    if q.closed {
        return Ok(());
    }
    if q.pending.len().saturating_add(data.len()) > MAX_WRITE_QUEUE {
        bail!(
            "pty write queue full ({} queued + {} bytes > {} limit)",
            q.pending.len(),
            data.len(),
            MAX_WRITE_QUEUE
        );
    }
    let mut rest = data;
    if q.pending.is_empty() {
        let written = write_nonblocking(fd.as_raw_fd(), rest)?;
        rest = &rest[written..];
        if rest.is_empty() {
            return Ok(());
        }
    }
    q.pending.extend(rest);
    drop(q);
    stop_pipe::signal(wake_tx);
    Ok(())
}

/// Write as many bytes as possible without blocking; stops on `WouldBlock` or
/// `EIO` (treating `EIO` as EOF).
fn write_nonblocking(fd: RawFd, mut data: &[u8]) -> Result<usize> {
    let mut total = 0usize;
    while !data.is_empty() {
        // SAFETY: valid slice pointer on an open descriptor.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                break;
            }
            if matches!(err.raw_os_error(), Some(libc::EIO) | Some(libc::EPIPE)) {
                return Ok(total + data.len());
            }
            return Err(err).context("pty write");
        }
        if n == 0 {
            break;
        }
        let n = n as usize;
        total += n;
        data = &data[n..];
    }
    Ok(total)
}

/// Flush queued outbound bytes on `POLLOUT`. Returns `true` if bytes remain.
pub(crate) fn flush_queue(fd: RawFd, queue: &OutQueue) -> bool {
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    while !q.pending.is_empty() {
        let slice = q.pending.as_slices().0;
        // SAFETY: valid slice pointer on an open descriptor.
        let n = unsafe { libc::write(fd, slice.as_ptr().cast(), slice.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == io::ErrorKind::WouldBlock {
                break;
            }
            // Child side closed or fatal error: discard pending bytes.
            q.pending.clear();
            break;
        }
        if n == 0 {
            break;
        }
        q.pending.drain(..n as usize);
    }
    !q.pending.is_empty()
}

pub(crate) fn has_pending_write(queue: &OutQueue) -> bool {
    !queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending
        .is_empty()
}

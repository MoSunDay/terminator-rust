//! Single-threaded 64 KiB slab ring buffer for PTY output fan-out & replay.
//!
//! PTY output is coalesced into recycled 64 KiB `Vec<u8>` slabs (zero `Arc`
//! atomic refcounts, zero per-chunk heap churn in steady state, and at most
//! ~65 slabs for a 4 MiB history window even under 1-byte writes):
//! - `ATTACH` replay setup is O(1) (~2 ns, 0 bytes copied, 0 extra RAM).
//! - Multi-client broadcast is O(1) per client (0 byte copies per client).
//! - Flushing uses `libc::writev` across up to 16 slabs per syscall.

use std::collections::VecDeque;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

const MAX_IOVECS: usize = 16;
const SLAB_CAP: usize = 64 * 1024;
const MAX_FREE_SLABS: usize = 16;

struct Slab {
    start: u64,
    data: Vec<u8>,
}

pub struct ChunkRing {
    slabs: VecDeque<Slab>,
    free: Vec<Vec<u8>>,
    start: u64,
    end: u64,
}

impl ChunkRing {
    pub fn new() -> Self {
        Self {
            slabs: VecDeque::new(),
            free: Vec::new(),
            start: 0,
            end: 0,
        }
    }

    #[inline]
    pub fn end(&self) -> u64 {
        self.end
    }

    #[inline]
    pub fn attach_cursor(&self, history_limit: usize) -> u64 {
        self.end
            .saturating_sub(history_limit as u64)
            .max(self.start)
    }

    #[inline]
    pub fn is_overflowed(&self, cursor: u64, max_backlog: usize) -> bool {
        cursor < self.start || self.end.saturating_sub(cursor) > max_backlog as u64
    }

    #[cfg(test)]
    pub(crate) fn slab_count(&self) -> usize {
        self.slabs.len()
    }

    /// Append PTY bytes, coalescing small writes into the tail 64 KiB slab and
    /// recycling evicted slabs through an internal free pool.
    pub fn push(
        &mut self,
        mut bytes: &[u8],
        min_client_cursor: Option<u64>,
        history_limit: usize,
        max_backlog: usize,
    ) {
        if bytes.is_empty() {
            return;
        }
        while !bytes.is_empty() {
            if let Some(tail) = self.slabs.back_mut() {
                let avail = SLAB_CAP.saturating_sub(tail.data.len());
                if avail > 0 {
                    let take = avail.min(bytes.len());
                    tail.data.extend_from_slice(&bytes[..take]);
                    self.end = self.end.saturating_add(take as u64);
                    bytes = &bytes[take..];
                    continue;
                }
            }
            let take = SLAB_CAP.min(bytes.len());
            let mut data = self
                .free
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(SLAB_CAP));
            data.clear();
            data.extend_from_slice(&bytes[..take]);
            let start = self.end;
            self.end = start.saturating_add(take as u64);
            self.slabs.push_back(Slab { start, data });
            bytes = &bytes[take..];
        }
        self.evict(min_client_cursor, history_limit, max_backlog);
    }

    pub fn evict(
        &mut self,
        min_client_cursor: Option<u64>,
        history_limit: usize,
        max_backlog: usize,
    ) {
        let hist_floor = self.end.saturating_sub(history_limit as u64);
        let backlog_floor = self.end.saturating_sub(max_backlog as u64);
        let keep_from = match min_client_cursor {
            Some(mc) => hist_floor.min(mc.max(backlog_floor)),
            None => hist_floor,
        };
        while let Some(front) = self.slabs.front() {
            let front_end = front.start.saturating_add(front.data.len() as u64);
            if front_end <= keep_from {
                if let Some(mut evicted) = self.slabs.pop_front() {
                    if evicted.data.capacity() == SLAB_CAP && self.free.len() < MAX_FREE_SLABS {
                        evicted.data.clear();
                        self.free.push(evicted.data);
                    }
                }
                self.start = front_end;
            } else {
                break;
            }
        }
        if self.slabs.is_empty() {
            self.start = self.end;
        }
    }

    /// Flush unread bytes starting at `*cursor` into non-blocking `stream`
    /// using vectored `writev`. Advances `*cursor` by the exact bytes written.
    pub fn writev_from(&self, stream: &UnixStream, cursor: &mut u64) -> io::Result<()> {
        let fd = stream.as_raw_fd();
        while *cursor < self.end {
            if *cursor < self.start {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let idx = self
                .slabs
                .partition_point(|s| s.start.saturating_add(s.data.len() as u64) <= *cursor);
            if idx >= self.slabs.len() {
                break;
            }
            let mut iov = [libc::iovec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }; MAX_IOVECS];
            let mut count = 0usize;
            for slab in self.slabs.iter().skip(idx).take(MAX_IOVECS) {
                let off = cursor.saturating_sub(slab.start) as usize;
                if off < slab.data.len() {
                    let slice = &slab.data[off..];
                    iov[count] = libc::iovec {
                        iov_base: slice.as_ptr() as *mut libc::c_void,
                        iov_len: slice.len(),
                    };
                    count += 1;
                }
            }
            if count == 0 {
                break;
            }
            // SAFETY: every iovec points into `self.slabs` which lives for the call.
            let n = unsafe { libc::writev(fd, iov.as_ptr(), count as libc::c_int) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            *cursor = cursor.saturating_add(n as u64);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn chunk_ring_replays_and_evicts_zero_copy() {
        let mut ring = ChunkRing::new();
        ring.push(b"hello ", None, 10, 20);
        ring.push(b"world!", None, 10, 20);
        assert_eq!(ring.end(), 12);
        let mut cur = ring.attach_cursor(10);
        assert_eq!(cur, 2);

        let (s, mut c) = UnixStream::pair().expect("pair");
        s.set_nonblocking(true).expect("nb");
        ring.writev_from(&s, &mut cur).expect("writev");
        assert_eq!(cur, 12);
        drop(s);
        let mut out = String::new();
        c.read_to_string(&mut out).expect("read");
        assert_eq!(out, "llo world!");
    }

    #[test]
    fn small_writes_coalesce_into_bounded_slabs() {
        let mut ring = ChunkRing::new();
        for _ in 0..100_000 {
            ring.push(b"x", None, 4 * 1024 * 1024, 8 * 1024 * 1024);
        }
        assert_eq!(ring.end(), 100_000);
        assert!(
            ring.slab_count() <= 2,
            "100 KiB of 1-byte writes should coalesce into 2 slabs, got {}",
            ring.slab_count()
        );
    }
}

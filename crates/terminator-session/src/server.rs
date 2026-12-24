use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::protocol::{self, Summary, HISTORY_LIMIT};
use crate::ring::ChunkRing;

#[cfg(test)]
#[path = "bench_hotpaths.rs"]
mod bench_hotpaths;

const MAX_CLIENT_OUTPUT: usize = 8 * 1024 * 1024;
const MAX_PENDING_INPUT: usize = 1024 * 1024;
const MAX_PENDING_PEERS: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(250);
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const PTY_READ_CHUNK: usize = 64 * 1024;
const PTY_READ_BURST_LIMIT: usize = 1024 * 1024;

struct SocketGuard(PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Attached {
    stream: UnixStream,
    input: Vec<u8>,
    cursor: u64,
}

/// Newly accepted peer completing its 1-byte command handshake or draining a
/// `QUERY` JSON response without ever blocking the server loop (fixes both
/// macOS `O_NONBLOCK` inheritance on `accept()` and Linux slow-client stalls).
struct PendingPeer {
    stream: UnixStream,
    deadline: Instant,
    reply: Option<VecDeque<u8>>,
}

fn flush_deque(stream: &mut UnixStream, buf: &mut VecDeque<u8>) -> io::Result<()> {
    while !buf.is_empty() {
        let (front, _) = buf.as_slices();
        match stream.write(front) {
            Ok(0) => return Err(io::ErrorKind::BrokenPipe.into()),
            Ok(n) => {
                buf.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Zero-copy PTY-output fan-out: append `bytes` ONCE into `ring`, then check
/// every attached client's monotonic cursor in O(1) without copying a byte.
fn broadcast(ring: &mut ChunkRing, active: &[Attached], bytes: &[u8], gone: &mut Vec<usize>) {
    let min_cur = active.iter().map(|c| c.cursor).min();
    ring.push(bytes, min_cur, HISTORY_LIMIT, MAX_CLIENT_OUTPUT);
    for (i, conn) in active.iter().enumerate() {
        if ring.is_overflowed(conn.cursor, MAX_CLIENT_OUTPUT) {
            gone.push(i);
        }
    }
}

fn take_commands(
    input: &mut Vec<u8>,
    master: &std::fs::File,
    pending: &mut VecDeque<u8>,
) -> io::Result<()> {
    let mut at = 0;
    while at < input.len() {
        match input[at] {
            protocol::RESIZE if input.len() - at >= 5 => {
                let cols = u16::from_be_bytes([input[at + 1], input[at + 2]]);
                let rows = u16::from_be_bytes([input[at + 3], input[at + 4]]);
                if let Err(e) = crate::pty::resize(master, cols, rows) {
                    // Benign when shell is exiting; do not drop client before final output drains.
                    if !matches!(e.raw_os_error(), Some(libc::EIO) | Some(libc::ENXIO)) {
                        return Err(e);
                    }
                }
                at += 5;
            }
            protocol::INPUT if input.len() - at >= 5 => {
                let n =
                    u32::from_be_bytes(input[at + 1..at + 5].try_into().unwrap_or([0; 4])) as usize;
                if n > protocol::MAX_INPUT {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if input.len() - at < 5 + n {
                    break;
                }
                if pending.len().saturating_add(n) > MAX_PENDING_INPUT {
                    // Backpressure: pause consuming client input until PTY drains.
                    break;
                }
                pending.extend(&input[at + 5..at + 5 + n]);
                at += 5 + n;
            }
            protocol::INPUT | protocol::RESIZE => break,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    input.drain(..at);
    Ok(())
}

fn accept_pending(listener: &UnixListener, pending_peers: &mut Vec<PendingPeer>) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if pending_peers.len() >= MAX_PENDING_PEERS {
                    drop(stream);
                    continue;
                }
                if stream.set_nonblocking(true).is_ok() {
                    pending_peers.push(PendingPeer {
                        stream,
                        deadline: Instant::now() + HANDSHAKE_TIMEOUT,
                        reply: None,
                    });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

enum PeerOutcome {
    Keep(PendingPeer),
    Drop,
    Attach(Attached),
}

fn build_query_reply(summary: &Summary, has_active: bool) -> VecDeque<u8> {
    let info = Summary {
        name: summary.name.clone(),
        title: summary.title.replace(['\n', '\r'], " "),
        cwd: summary.cwd.clone(),
        attached: has_active,
    };
    let mut raw = serde_json::to_vec(&info).unwrap_or_default();
    raw.push(b'\n');
    VecDeque::from(raw)
}

fn step_pending_peer(
    mut peer: PendingPeer,
    revents: libc::c_short,
    now: Instant,
    summary: &Summary,
    ring: &ChunkRing,
    has_active: bool,
    allow_attach: bool,
) -> PeerOutcome {
    if revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        return PeerOutcome::Drop;
    }
    if peer.reply.is_none() {
        if revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let mut cmd = [0u8; 1];
            loop {
                match peer.stream.read(&mut cmd) {
                    Ok(0) => return PeerOutcome::Drop,
                    Ok(_) => match cmd[0] {
                        protocol::QUERY => {
                            let mut reply = build_query_reply(summary, has_active);
                            if flush_deque(&mut peer.stream, &mut reply).is_err()
                                || reply.is_empty()
                            {
                                return PeerOutcome::Drop;
                            }
                            peer.reply = Some(reply);
                            break;
                        }
                        protocol::ATTACH if allow_attach => {
                            return PeerOutcome::Attach(Attached {
                                stream: peer.stream,
                                input: Vec::new(),
                                cursor: ring.attach_cursor(HISTORY_LIMIT),
                            });
                        }
                        _ => return PeerOutcome::Drop,
                    },
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return PeerOutcome::Drop,
                }
            }
        }
    } else if revents & libc::POLLHUP != 0 {
        // Peer closed while draining QUERY reply: drop immediately (avoid 250ms spin).
        return PeerOutcome::Drop;
    } else if revents & libc::POLLOUT != 0 {
        if let Some(reply) = peer.reply.as_mut() {
            if flush_deque(&mut peer.stream, reply).is_err() || reply.is_empty() {
                return PeerOutcome::Drop;
            }
        }
    }
    if now >= peer.deadline {
        PeerOutcome::Drop
    } else {
        PeerOutcome::Keep(peer)
    }
}

fn poll_timeout_ms(
    pending_peers: &[PendingPeer],
    drain_deadline: Option<Instant>,
    now: Instant,
) -> libc::c_int {
    let earliest = pending_peers
        .iter()
        .map(|p| p.deadline)
        .chain(drain_deadline)
        .min();
    let Some(earliest) = earliest else {
        return -1;
    };
    let rem = earliest.saturating_duration_since(now).as_millis();
    rem.clamp(1, EXIT_DRAIN_TIMEOUT.as_millis()) as libc::c_int
}

fn client_can_accept_read(conn: &Attached, pending: &VecDeque<u8>) -> bool {
    pending.len().saturating_add(protocol::MAX_INPUT) <= MAX_PENDING_INPUT
        && conn.input.len() < protocol::MAX_INPUT + 5
}

fn peer_is_eof(stream: &UnixStream) -> bool {
    let mut b = 0u8;
    // SAFETY: valid 1-byte buffer on an open Unix stream fd.
    let n = unsafe { libc::recv(stream.as_raw_fd(), (&raw mut b).cast(), 1, libc::MSG_PEEK) };
    if n == 0 {
        return true;
    }
    if n < 0 {
        let e = io::Error::last_os_error();
        return !matches!(
            e.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        );
    }
    false
}

fn drain_client(
    conn: &mut Attached,
    master: &mut std::fs::File,
    pending: &mut VecDeque<u8>,
) -> bool {
    let mut buf = [0u8; 8192];
    loop {
        if !conn.input.is_empty() {
            if take_commands(&mut conn.input, master, pending).is_err() {
                return false;
            }
            if !pending.is_empty() {
                let _ = flush_input(master, pending);
            }
        }
        if !client_can_accept_read(conn, pending) {
            // Do not read more frames when near the backpressure cap (prevents
            // large pastes from overflowing `conn.input` and falsely dropping a
            // healthy client), but still detect immediate EOF on peer disconnect.
            return !peer_is_eof(&conn.stream);
        }
        match conn.stream.read(&mut buf) {
            Ok(0) => return false,
            Ok(n) => {
                conn.input.extend_from_slice(&buf[..n]);
                if conn.input.len() > 2 * protocol::MAX_INPUT + 5
                    || take_commands(&mut conn.input, master, pending).is_err()
                {
                    return false;
                }
                if !pending.is_empty() {
                    let _ = flush_input(master, pending);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

fn flush_input(master: &mut std::fs::File, pending: &mut VecDeque<u8>) -> io::Result<()> {
    while !pending.is_empty() {
        let (front, _) = pending.as_slices();
        match master.write(front) {
            Ok(0) => return Err(io::ErrorKind::BrokenPipe.into()),
            Ok(n) => {
                pending.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            // Child already exited: drop unsent input so final PTY output can
            // still be drained and flushed to attached clients cleanly.
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EIO) | Some(libc::ENXIO) | Some(libc::EPIPE)
                ) =>
            {
                pending.clear();
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn serve(name: &str, title: &str, cwd: &str) -> Result<()> {
    // A disconnected SSH client must never take down the PTY owner.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let socket = crate::path::socket_path(name)?;
    let listener =
        UnixListener::bind(&socket).with_context(|| format!("bind {}", socket.display()))?;
    let _guard = SocketGuard(socket);
    listener.set_nonblocking(true)?;
    let mut shell = crate::pty::spawn(cwd, name)?;
    let summary = Summary {
        name: name.into(),
        title: title.into(),
        cwd: cwd.into(),
        attached: false,
    };
    let mut ring = ChunkRing::new();
    let mut active: Vec<Attached> = Vec::new();
    let mut pending_peers: Vec<PendingPeer> = Vec::new();
    let mut pending: VecDeque<u8> = VecDeque::new();
    let mut fds: Vec<libc::pollfd> = Vec::with_capacity(16);
    let mut gone: Vec<usize> = Vec::new();
    let mut pty_buf = vec![0u8; PTY_READ_CHUNK];
    let mut drain_deadline: Option<Instant> = None;

    loop {
        let now = Instant::now();
        if let Some(dl) = drain_deadline {
            let any_pending = active.iter().any(|c| c.cursor < ring.end());
            if !any_pending || now >= dl {
                break;
            }
        }
        let draining = drain_deadline.is_some();
        fds.clear();
        fds.push(libc::pollfd {
            fd: if draining { -1 } else { listener.as_raw_fd() },
            events: libc::POLLIN,
            revents: 0,
        });
        fds.push(libc::pollfd {
            fd: if draining {
                -1
            } else {
                shell.master.as_raw_fd()
            },
            events: libc::POLLIN | if pending.is_empty() { 0 } else { libc::POLLOUT },
            revents: 0,
        });
        let active_start = fds.len();
        fds.extend(active.iter().map(|c| {
            let want_in = !draining && client_can_accept_read(c, &pending);
            let want_out = c.cursor < ring.end();
            // Mask fd = -1 whenever neither read nor write is wanted so a
            // backpressured socket with POLLHUP cannot spin poll(2) at 100% CPU.
            libc::pollfd {
                fd: if want_in || want_out {
                    c.stream.as_raw_fd()
                } else {
                    -1
                },
                events: if want_in { libc::POLLIN } else { 0 }
                    | if want_out { libc::POLLOUT } else { 0 },
                revents: 0,
            }
        }));
        let peers_start = fds.len();
        fds.extend(pending_peers.iter().map(|p| libc::pollfd {
            fd: p.stream.as_raw_fd(),
            events: if p.reply.is_none() {
                libc::POLLIN
            } else {
                libc::POLLOUT
            },
            revents: 0,
        }));

        let timeout = poll_timeout_ms(&pending_peers, drain_deadline, now);
        let polled = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
        if polled < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e.into());
            }
            continue;
        }

        if !draining && fds[0].revents & libc::POLLIN != 0 {
            accept_pending(&listener, &mut pending_peers);
        }
        gone.clear();
        if !draining && fds[1].revents & libc::POLLOUT != 0 {
            flush_input(&mut shell.master, &mut pending)?;
            for (i, conn) in active.iter_mut().enumerate() {
                if !conn.input.is_empty() && !drain_client(conn, &mut shell.master, &mut pending) {
                    gone.push(i);
                }
            }
        }

        if !draining && fds[1].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let mut total = 0usize;
            loop {
                match shell.master.read(&mut pty_buf) {
                    Ok(0) => {
                        drain_deadline = Some(Instant::now() + EXIT_DRAIN_TIMEOUT);
                        break;
                    }
                    Ok(n) => {
                        broadcast(&mut ring, &active, &pty_buf[..n], &mut gone);
                        total += n;
                        if total >= PTY_READ_BURST_LIMIT {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => {
                        drain_deadline = Some(Instant::now() + EXIT_DRAIN_TIMEOUT);
                        break;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }

        for (i, event) in fds[active_start..peers_start].iter().enumerate() {
            let dead = event.revents & (libc::POLLERR | libc::POLLNVAL) != 0
                || (draining && event.revents & libc::POLLHUP != 0)
                || (!draining
                    && event.revents & (libc::POLLIN | libc::POLLHUP) != 0
                    && !drain_client(&mut active[i], &mut shell.master, &mut pending));
            if dead {
                gone.push(i);
            }
        }
        if !gone.is_empty() {
            gone.sort_unstable();
            gone.dedup();
            for index in gone.iter().rev().copied() {
                active.remove(index);
            }
        }

        let now = Instant::now();
        let old_peers = std::mem::take(&mut pending_peers);
        for (i, peer) in old_peers.into_iter().enumerate() {
            let revents = fds
                .get(peers_start + i)
                .map(|p| p.revents)
                .unwrap_or(libc::POLLIN);
            match step_pending_peer(
                peer,
                revents,
                now,
                &summary,
                &ring,
                !active.is_empty(),
                drain_deadline.is_none(),
            ) {
                PeerOutcome::Keep(p) => pending_peers.push(p),
                PeerOutcome::Drop => {}
                PeerOutcome::Attach(mut conn) => {
                    if drain_client(&mut conn, &mut shell.master, &mut pending) {
                        active.push(conn);
                    }
                }
            }
        }

        active.retain_mut(|c| ring.writev_from(&c.stream, &mut c.cursor).is_ok());
        ring.evict(
            active.iter().map(|c| c.cursor).min(),
            HISTORY_LIMIT,
            MAX_CLIENT_OUTPUT,
        );
    }
    let _ = shell.child.try_wait();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonblocking_peer_timeout_and_query_do_not_block() {
        let (server_end, client_end) = UnixStream::pair().expect("pair");
        server_end.set_nonblocking(true).expect("nb");
        let summary = Summary {
            name: "s1".into(),
            title: "t\n1".into(),
            cwd: "/tmp".into(),
            attached: false,
        };
        let mut ring = ChunkRing::new();
        ring.push(b"hi", None, HISTORY_LIMIT, MAX_CLIENT_OUTPUT);

        // Silent peer expires at deadline without blocking.
        let now = Instant::now();
        let peer = PendingPeer {
            stream: server_end,
            deadline: now,
            reply: None,
        };
        let out = step_pending_peer(peer, libc::POLLIN, now, &summary, &ring, false, true);
        assert!(matches!(out, PeerOutcome::Drop));
        drop(client_end);

        // QUERY peer with partial reply + POLLHUP drops immediately (no 250ms spin).
        let (s_hup, _c_hup) = UnixStream::pair().expect("pair");
        let hup_peer = PendingPeer {
            stream: s_hup,
            deadline: Instant::now() + HANDSHAKE_TIMEOUT,
            reply: Some(VecDeque::from(b"partial".to_vec())),
        };
        let out = step_pending_peer(
            hup_peer,
            libc::POLLHUP,
            Instant::now(),
            &summary,
            &ring,
            false,
            true,
        );
        assert!(matches!(out, PeerOutcome::Drop));

        // Non-blocking QUERY returns valid JSON line immediately.
        let (s2, mut c2) = UnixStream::pair().expect("pair");
        s2.set_nonblocking(true).expect("nb");
        c2.write_all(&[protocol::QUERY]).expect("write Q");
        let peer = PendingPeer {
            stream: s2,
            deadline: Instant::now() + HANDSHAKE_TIMEOUT,
            reply: None,
        };
        let out = step_pending_peer(
            peer,
            libc::POLLIN,
            Instant::now(),
            &summary,
            &ring,
            true,
            true,
        );
        assert!(matches!(out, PeerOutcome::Drop));
        let mut line = String::new();
        c2.read_to_string(&mut line).expect("read reply");
        let parsed: Summary = serde_json::from_str(&line).expect("json");
        assert_eq!(parsed.name, "s1");
        assert_eq!(parsed.title, "t 1");
        assert!(parsed.attached);
    }

    #[test]
    fn backpressured_ring_overflow_reports_gone_index() {
        let (s, _c) = UnixStream::pair().expect("pair");
        let mut ring = ChunkRing::new();
        ring.push(
            &vec![b'a'; MAX_CLIENT_OUTPUT],
            Some(0),
            HISTORY_LIMIT,
            MAX_CLIENT_OUTPUT,
        );
        let active = vec![Attached {
            stream: s,
            input: Vec::new(),
            cursor: 0,
        }];
        let mut gone = Vec::new();
        broadcast(&mut ring, &active, b"x", &mut gone);
        assert_eq!(gone, vec![0]);
    }

    #[test]
    fn backpressured_disconnect_detected_and_large_paste_does_not_drop_client() {
        let (server_end, client_end) = UnixStream::pair().expect("pair");
        server_end.set_nonblocking(true).expect("nb");
        let mut conn = Attached {
            stream: server_end,
            input: Vec::new(),
            cursor: 0,
        };
        let mut pending: VecDeque<u8> = VecDeque::from(vec![b'a'; MAX_PENDING_INPUT]);
        let mut devnull = fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .expect("devnull");
        // While peer is alive and backpressured, client_can_accept_read is false
        // and drain_client keeps the client alive without overflowing conn.input.
        assert!(!client_can_accept_read(&conn, &pending));
        assert!(drain_client(&mut conn, &mut devnull, &mut pending));

        // Once peer disconnects under backpressure, drain_client reports dead
        // immediately so poll(2) never spins on POLLHUP.
        drop(client_end);
        assert!(!drain_client(&mut conn, &mut devnull, &mut pending));
    }
}

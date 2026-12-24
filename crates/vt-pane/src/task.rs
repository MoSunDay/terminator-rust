//! Session wiring: pty reader thread, terminal state, key encoding.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

mod pty_io;
pub(crate) mod scroll_cache;
mod stop_pipe;

use anyhow::{bail, Context, Result};
use libghostty_vt::key::{Action, Encoder as KeyEncoder, Event as KeyEvent, Mods};
use libghostty_vt::render::{CellIterator, Dirty, RenderState, RowIterator};
use libghostty_vt::terminal::Mode;
use libghostty_vt::Terminal;

use crate::effects::{self, CellPx, NoticeFlag};
use crate::pty::{self, PtyHandle};
use crate::term::{snapshot_frame, Frame};

/// Events delivered by the pty reader thread.
#[derive(Debug)]
pub enum PtyEvent {
    /// Bytes read from the pty master.
    Output(Vec<u8>),
    /// Child exited with this status (also set when the master hits EIO/EOF).
    Exit(i32),
}

/// Fired by the pty reader thread the moment output or an exit crosses
/// to the UI side, so a reactive render loop can wake up instead of
/// polling. Injected by the app as an egui `request_repaint` closure;
/// vt-pane itself stays egui-free.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// How to spawn a pane's process.
#[derive(Clone)]
pub struct SessionOpts {
    pub cols: u16,
    pub rows: u16,
    pub argv: Vec<String>,
    /// Extra `KEY=VALUE` env entries layered over the inherited environment.
    pub env: Vec<String>,
    /// Scrollback size in lines.
    pub scrollback_lines: usize,
    /// Answers light/dark for terminal color-scheme queries
    /// (CSI ? 996 n); linked to the active theme.
    pub dark: bool,
    /// Reader-thread wakeup; `None` in tests and library use.
    pub wake: Option<Wake>,
}

impl std::fmt::Debug for SessionOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionOpts")
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("argv", &self.argv)
            .field("env", &self.env)
            .field("scrollback_lines", &self.scrollback_lines)
            .field("dark", &self.dark)
            .field("wake", &self.wake.as_ref().map(|_| "Some(..)"))
            .finish()
    }
}

impl SessionOpts {
    /// Account shell on macOS; elsewhere `$SHELL`, falling back to `sh -i`.
    pub fn local_shell(cols: u16, rows: u16) -> Self {
        let shell = crate::shell::default_shell();
        SessionOpts {
            cols,
            rows,
            argv: vec![shell.clone(), "-i".to_string()],
            env: vec![format!("SHELL={shell}")],
            scrollback_lines: 10_000,
            dark: true,
            wake: None,
        }
    }

    /// Options for a raw command (used by the remote/zellij integration).
    pub fn command(cols: u16, rows: u16, argv: Vec<String>) -> Self {
        SessionOpts {
            cols,
            rows,
            argv,
            env: Vec::new(),
            scrollback_lines: 10_000,
            dark: true,
            wake: None,
        }
    }
}

/// One terminal pane: pty + terminal + render helpers.
pub struct Session {
    handle: PtyHandle,
    /// Shared PTY master ownership: cleared by the reader thread on exit so
    /// the fd closes promptly without ever racing an in-flight writer/ioctl.
    master: pty_io::MasterSlot,
    pipe: pty_io::ReadPipe,
    out_queue: pty_io::OutQueue,
    pump_buf: Vec<u8>,
    key_buf: Vec<u8>,
    wake: Option<Wake>,
    stop: Arc<AtomicBool>,
    stop_wake: Option<Arc<OwnedFd>>,
    closed: Arc<AtomicBool>,
    closed_sig: pty_io::ClosedSignal,
    /// True once `reader_loop` has already reaped `handle.child_pid`, preventing
    /// `terminate()` from signalling a recycled PID.
    reaped: Arc<AtomicBool>,
    /// True when the child was adopted from another process (`waitpid` returns
    /// `ECHILD`, so the watchdog probes liveness via `kill(pid, 0)`).
    adopted: bool,
    pub term: Terminal<'static, 'static>,
    render_state: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    key_encoder: KeyEncoder<'static>,
    key_event: KeyEvent<'static>,
    /// Non-empty once the child has exited / the master closed.
    pub exit: Option<i32>,
    /// Cached render snapshot (see [`frame_cached`]): rebuilt lazily after
    /// pty bytes, a resize, selection/viewport edits or a theme sync, so
    /// an idle frame costs no ghostty traversal + allocation churn.
    pub(crate) cache: Frame,
    pub(crate) cache_valid: bool,
    /// The pending rebuild must re-read EVERY grid row: set by
    /// [`invalidate_frame`] (selection / viewport / theme / resize edits
    /// are invisible to the engine's per-row dirty flags) and cleared once
    /// consumed. [`invalidate_frame_rows`] leaves it alone so an
    /// output-driven rebuild patches only the rows the engine reports.
    pub(crate) cache_full: bool,
    /// Bumped on every frame-cache invalidation so render-side shape
    /// caches can key on it.
    frame_gen: u64,
    /// Viewport rows a pending selection edit may have changed
    /// (inclusive span + the `content_epoch` it was recorded at).
    /// Valid only while no content arrived after the recording; the
    /// rebuild then patches exactly the span and IGNORES the engine's
    /// dirty state - `set_selection` flips it to FULL on every change,
    /// which would defeat the row scoping. A stale span (content since)
    /// falls back to the engine's word; a pending FULL rebuild
    /// dominates anyway.
    pub(crate) pending_rows: Option<((u32, u32), u64)>,
    /// Bumped by every content-affecting invalidation (PTY output,
    /// resize, theme sync, press/release): the freshness clock for
    /// `pending_rows`.
    pub(crate) content_epoch: u64,
    /// True right after a banked rebuild: the engine's dirty layers were
    /// consumed and cleared, so a selection edit entering now faces a
    /// clean engine and may scope its invalidation (see
    /// `mouse::may_scope_rows`).
    pub(crate) engine_clean: bool,
    /// True while the engine's ONLY unconsumed dirt is a phantom
    /// selection flag (`set_selection` flips the layers to FULL): set by
    /// the selection paths after their own write, cleared by any
    /// content-affecting invalidation and by the next banked rebuild.
    pub(crate) sel_dirt: bool,
    /// Estimated viewport-row span of the CURRENT selection (inclusive,
    /// one row of slack at each end for snap adjustments): the union
    /// base for the next selection edit's row-scoped invalidation.
    pub(crate) sel_span: Option<(u32, u32)>,
    /// Viewport row of the active selection gesture's anchor (the press
    /// cell). Kept after release (harmless); the next press overwrites.
    pub(crate) sel_anchor: Option<u32>,
    /// Current cell pixel size, shared with the size-query effect.
    cell_px: CellPx,
    /// Set by the desktop-notification effect (OSC 9/777); drained once
    /// per frame by [`take_notice`] for the pane's attention badge.
    notice: NoticeFlag,
    pub clipboard: crate::clipboard::PendingCopy,
    pub copy_transport: Arc<std::sync::atomic::AtomicU8>,
    /// Bounded direct-mapped scrollback row cache (see `scroll_cache`).
    pub(crate) scroll_cache: scroll_cache::ScrollCache,
    /// Mouse encoder + selection gesture objects (see `mouse`).
    pub(crate) pointer: crate::mouse::PointerState,
}

/// Spawn a session for the given options.
pub fn spawn_session(opts: &SessionOpts) -> Result<Session> {
    if opts.argv.is_empty() {
        bail!("session argv is empty");
    }
    let argv: Vec<&str> = opts.argv.iter().map(String::as_str).collect();
    let handle = pty::open_pty(opts.cols, opts.rows, &argv, &opts.env).context("spawning pty")?;
    // SAFETY: `open_pty` just returned a fresh, unowned master descriptor.
    let master_fd = unsafe { OwnedFd::from_raw_fd(handle.master_fd) };
    let child_pid = handle.child_pid;
    match build_session(opts, handle, master_fd, false) {
        Ok(sess) => Ok(sess),
        Err(e) => {
            kill_pty_child(child_pid);
            Err(e)
        }
    }
}

fn build_session(
    opts: &SessionOpts,
    handle: PtyHandle,
    master_fd: OwnedFd,
    adopted: bool,
) -> Result<Session> {
    let term = fresh_terminal(opts)?;
    assemble(term, opts, handle, master_fd, adopted)
}

/// Cap on retained VT continuation bytes: the replay-safe suffix of an
/// unfinished escape sequence / UTF-8 rune left over by the last
/// `vt_write`. Tracking is DISABLED by default, and snapshot encoding
/// only works on a mid-sequence parser when tracking was enabled BEFORE
/// the bytes that produced that state arrived - so every session turns
/// it on up front (1 MiB is far beyond any real sequence) and stays
/// snapshot-encodable for its whole life (see `snapshot`).
const SNAPSHOT_CONTINUATION_MAX: usize = 1 << 20;

/// A fresh terminal with this session's engine limits applied.
fn fresh_terminal(opts: &SessionOpts) -> Result<Terminal<'static, 'static>> {
    let mut term = Terminal::new(opts.cols, opts.rows)?;
    configure_terminal(&mut term, opts)?;
    Ok(term)
}

/// Engine-level limits every session terminal gets: the scrollback
/// ceiling and the continuation tracking snapshots depend on.
fn configure_terminal(term: &mut Terminal<'static, 'static>, opts: &SessionOpts) -> Result<()> {
    term.set_scrollback_max_lines(Some(opts.scrollback_lines))?;
    term.set_continuation_max_bytes(SNAPSHOT_CONTINUATION_MAX)?;
    Ok(())
}

fn assemble(
    term: Terminal<'static, 'static>,
    opts: &SessionOpts,
    handle: PtyHandle,
    master_fd: OwnedFd,
    adopted: bool,
) -> Result<Session> {
    let mut term = term;
    pty_io::set_nonblocking(master_fd.as_raw_fd());
    let closed = Arc::new(AtomicBool::new(false));
    let closed_sig = pty_io::new_closed_signal();
    let reaped = Arc::new(AtomicBool::new(false));
    let master_arc = Arc::new(master_fd);
    let master: pty_io::MasterSlot = Arc::new(Mutex::new(Some(Arc::clone(&master_arc))));
    let pipe = pty_io::new_read_pipe();
    let out_queue = pty_io::new_write_queue();
    let (stop_rx, stop_wake) = match stop_pipe::open() {
        Some((rx, tx)) => (Some(rx), Some(Arc::new(tx))),
        None => (None, None),
    };
    let write_master = Arc::clone(&master);
    let write_queue = Arc::clone(&out_queue);
    let write_wake = stop_wake.clone();
    term.on_pty_write(move |_t, data| {
        let _ = pty_io::enqueue_write(&write_master, &write_queue, write_wake.as_deref(), data);
    })?;
    let cell_px = effects::new_cell_px();
    let notice = effects::new_notice();
    let clipboard = crate::clipboard::install(&mut term)?;
    let copy_transport = Arc::new(std::sync::atomic::AtomicU8::new(0));
    effects::install(
        &mut term,
        Arc::clone(&cell_px),
        opts.dark,
        Arc::clone(&notice),
        Arc::clone(&copy_transport),
    )?;
    let render_state = RenderState::new()?;
    let row_it = RowIterator::new()?;
    let cell_it = CellIterator::new()?;
    let key_encoder = KeyEncoder::new()?;
    let key_event = KeyEvent::new()?;
    let pointer = crate::mouse::new_pointer_state().context("pointer state")?;

    let pid = handle.child_pid;
    let wake = opts.wake.clone();
    let reader_wake = wake.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_reader = Arc::clone(&stop);
    let closed_reader = Arc::clone(&closed);
    let closed_sig_reader = Arc::clone(&closed_sig);
    let reaped_reader = Arc::clone(&reaped);
    let reader_master = Arc::clone(&master);
    let reader_pipe = Arc::clone(&pipe);
    let reader_queue = Arc::clone(&out_queue);
    thread::Builder::new()
        .name("pty-reader".to_string())
        .spawn(move || {
            pty_io::reader_loop(
                master_arc,
                reader_master,
                pid,
                stop_reader,
                stop_rx,
                closed_reader,
                closed_sig_reader,
                reaped_reader,
                reader_pipe,
                reader_queue,
                reader_wake,
            )
        })
        .context("spawning reader thread")?;

    Ok(Session {
        handle,
        master,
        pipe,
        out_queue,
        pump_buf: Vec::new(),
        key_buf: Vec::with_capacity(32),
        wake,
        stop,
        stop_wake,
        closed,
        closed_sig,
        reaped,
        adopted,
        term,
        render_state,
        row_it,
        cell_it,
        key_encoder,
        key_event,
        exit: None,
        cache: Frame::default(),
        cache_valid: false,
        cache_full: false,
        pending_rows: None,
        content_epoch: 0,
        engine_clean: true,
        sel_dirt: false,
        sel_span: None,
        sel_anchor: None,
        frame_gen: 0,
        cell_px,
        notice,
        clipboard,
        copy_transport,
        scroll_cache: scroll_cache::ScrollCache::default(),
        pointer,
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.pipe.lock().unwrap_or_else(|e| e.into_inner()).dropped = true;
        stop_pipe::signal(self.stop_wake.as_deref());
    }
}

fn wake_reader_stop(_pipe: &pty_io::ReadPipe, stop: &AtomicBool, wake: Option<&OwnedFd>) {
    stop.store(true, Ordering::Relaxed);
    stop_pipe::signal(wake);
}

fn kill_pty_child(pid: i32) {
    signal_group(pid, libc::SIGKILL);
    let _ = pty::pty_wait(pid, false);
}

pub fn terminate(sess: &mut Session) {
    wake_reader_stop(&sess.pipe, &sess.stop, sess.stop_wake.as_deref());
    let pid = std::mem::replace(&mut sess.handle.child_pid, 0);
    if pid <= 0 || sess.reaped.load(Ordering::Acquire) {
        return;
    }
    let adopted = sess.adopted;
    let reaped = Arc::clone(&sess.reaped);
    signal_group(pid, libc::SIGHUP);
    let spawned = thread::Builder::new()
        .name("pty-kill".to_string())
        .spawn(move || {
            for _ in 0..50 {
                thread::sleep(Duration::from_millis(20));
                if reaped.load(Ordering::Acquire) {
                    return;
                }
                if adopted {
                    if !pty::pid_alive(pid) {
                        return;
                    }
                } else if matches!(pty::pty_wait(pid, true), Ok(Some(_))) {
                    reaped.store(true, Ordering::Release);
                    return;
                }
            }
            if reaped.load(Ordering::Acquire) {
                return;
            }
            signal_group(pid, libc::SIGKILL);
            if !adopted {
                let _ = pty::pty_wait(pid, false);
                reaped.store(true, Ordering::Release);
            }
        })
        .is_ok();
    if !spawned {
        signal_group(pid, libc::SIGKILL);
    }
}

/// Signal the child's process group, falling back to the bare pid.
fn signal_group(pid: i32, sig: i32) {
    // SAFETY: plain C calls; errors (e.g. ESRCH) are ignored on purpose.
    unsafe {
        if libc::kill(-pid, sig) < 0 {
            let _ = libc::kill(pid, sig);
        }
    }
}

/// Signal the reader thread to exit at its next poll boundary (<= ~200ms).
/// Does NOT signal or close the child; the master fd stays open until the
/// reader thread closes it (it remains the sole closer).
pub fn stop_reader(sess: &Session) {
    wake_reader_stop(&sess.pipe, &sess.stop, sess.stop_wake.as_deref());
}

/// True once the reader thread has closed the master fd (its `closed` flag).
pub fn reader_done(sess: &Session) -> bool {
    sess.closed.load(Ordering::Acquire)
}

/// Block up to `timeout` on a Condvar until the reader thread has closed the
/// master fd (microsecond wakeup instead of sleep polling).
pub fn wait_reader_done(sess: &Session, timeout: Duration) -> bool {
    pty_io::wait_closed(&sess.closed_sig, timeout)
}

/// Duplicate the pty master fd (F_DUPFD_CLOEXEC). The dup is independent of
/// the reader thread's close.
pub fn dup_master(sess: &Session) -> io::Result<std::os::fd::OwnedFd> {
    let Some(fd) = pty_io::clone_master(&sess.master) else {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "master fd already closed by the reader thread",
        ));
    };
    pty::dup_fd(fd.as_raw_fd())
}

/// Encode the full terminal state (screen + scrollback + VT parser state).
/// Call AFTER stop_reader + a final pump. Returns Ok(None) when the engine
/// cannot encode (caller falls back to a fresh terminal).
pub fn snapshot(sess: &mut Session) -> Result<Option<Vec<u8>>> {
    // Drain any buffered PTY output exceeding one frame's PUMP_BUDGET before
    // encoding so migration snapshots never truncate >1 MiB bursts.
    let exit = pty_io::drain_pipe_all(&sess.pipe, &mut sess.pump_buf, sess.stop_wake.as_deref());
    if !sess.pump_buf.is_empty() {
        sess.term.vt_write(&sess.pump_buf);
        sess.pump_buf.clear();
        invalidate_frame_rows(sess);
    }
    if let Some(status) = exit {
        if sess.exit.is_none() {
            sess.exit = Some(status);
        }
    }
    // Input must already be quiesced (the caller's stop_reader + pump
    // contract): encoding walks the whole scrollback and reads the
    // continuation tracked since `configure_terminal` enabled it.
    match sess.term.encode_snapshot_alloc(None) {
        Ok(bytes) => Ok(bytes.map(|b| b.to_vec())),
        Err(e) => {
            log::warn!("terminal snapshot encode failed: {e}");
            Ok(None)
        }
    }
}

/// Build a Session around an ALREADY-OPEN master fd (e.g. received via
/// SCM_RIGHTS from another process). `handle.child_pid` must be the real
/// child pid (may be a foreign process; kill(-pid) still works, waitpid will
/// just return ECHILD which pty_wait maps to Some(0)). `snap` restores full
/// state when Some and decodable; otherwise a fresh Terminal at opts size.
/// Starts a new reader thread on the fd. Takes ownership of the fd.
pub fn adopt_session(
    handle: PtyHandle,
    snap: Option<&[u8]>,
    opts: &SessionOpts,
) -> Result<Session> {
    // Take ownership immediately so any early error (incl. restore_terminal)
    // closes the descriptor cleanly without leaking it.
    // SAFETY: caller transfers ownership of an open master descriptor.
    let master_fd = unsafe { OwnedFd::from_raw_fd(handle.master_fd) };
    let term = restore_terminal(snap, opts)?;
    assemble(term, opts, handle, master_fd, true)
}

/// The terminal an adopted session starts from: the decoded snapshot when
/// one was supplied and decodes, else a fresh one at the requested size.
fn restore_terminal(snap: Option<&[u8]>, opts: &SessionOpts) -> Result<Terminal<'static, 'static>> {
    let bytes = match snap {
        Some(b) if !b.is_empty() => b,
        _ => return fresh_terminal(opts),
    };
    let decoded = libghostty_vt::snapshot::Decoder::new_buf(bytes).and_then(|dec| dec.decode());
    match decoded {
        Ok(mut term) => {
            // Decoded terminals come back with continuation tracking OFF
            // (the decoder's limit is an input check, not runtime policy)
            // and the snapshot's own scrollback ceiling: re-apply ours so
            // the adopted session behaves like a spawned one and stays
            // re-snapshot-able itself.
            configure_terminal(&mut term, opts)?;
            Ok(term)
        }
        Err(e) => {
            log::warn!("snapshot undecodable, adopting a fresh terminal: {e}");
            fresh_terminal(opts)
        }
    }
}

/// Drain pty events into the terminal. Call once per UI frame.
pub fn pump(sess: &mut Session) -> Result<()> {
    // Once exit was already observed (only returned after the read pipe
    // drained empty) AND the reader thread has closed, no further bytes can
    // ever arrive — skip locking `sess.pipe`.
    if sess.exit.is_some() && sess.closed.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut touched = false;
    let (exit, has_more) =
        pty_io::drain_pipe(&sess.pipe, &mut sess.pump_buf, sess.stop_wake.as_deref());
    if !sess.pump_buf.is_empty() {
        sess.term.vt_write(&sess.pump_buf);
        sess.pump_buf.clear();
        touched = true;
    }
    if let Some(status) = exit {
        if sess.exit.is_none() {
            log::debug!("pty exit: {status}");
            sess.exit = Some(status);
            touched = true;
        }
    }
    if has_more {
        if let Some(w) = sess.wake.as_ref() {
            w();
        }
    }
    if touched {
        invalidate_frame_rows(sess);
    }
    Ok(())
}

/// Take the pane's pending desktop-notification mark (any OSC 9/777
/// notification parsed from its PTY stream): returns true exactly once
/// per notification, so the caller raises the attention badge only for
/// freshly noticed panes.
pub fn take_notice(sess: &mut Session) -> bool {
    sess.notice.swap(false, Ordering::AcqRel)
}

/// Snapshot the current terminal state into plain render data.
///
/// UNCACHED: always re-reads the whole grid. The pass also CONSUMES the
/// engine's dirty layers, so whatever they still held when it started can
/// never be reported again - a cached frame that predates those changes
/// would silently stay stale (rendering would never redraw that row
/// again). Drop the cache in that case; when the layers were already
/// clean the cached grid is still in sync and survives untouched (the
/// common `ctl` probe on an idle pane).
pub fn frame(sess: &mut Session) -> Result<Frame> {
    let pending = !matches!(sess.render_state.update(&sess.term)?.dirty()?, Dirty::Clean);
    if pending {
        // Invalidate BEFORE rebuilding so an error during snapshot_frame can
        // never leave sess.cache marked valid after dirty layers were consumed.
        invalidate_frame(sess);
    } else if sess.cache_valid {
        return Ok(sess.cache.clone());
    }
    snapshot_frame(
        &mut sess.term,
        &mut sess.render_state,
        &mut sess.row_it,
        &mut sess.cell_it,
    )
}

mod cache_policy;

// Test-only re-export (tests/snapshot_policy banks failures directly).
#[allow(unused_imports)]
pub(crate) use cache_policy::bank_snapshot;
pub(crate) use cache_policy::invalidate_frame_scroll_at;
pub use cache_policy::{
    frame_cached, frame_gen, invalidate_frame, invalidate_frame_rows, invalidate_frame_rows_span,
    invalidate_frame_scroll,
};

/// Live grid dimensions `(cols, rows)` directly from the terminal without
/// triggering a snapshot or invalidating any caches.
pub fn grid_size(sess: &Session) -> (u16, u16) {
    (sess.term.cols().unwrap_or(0), sess.term.rows().unwrap_or(0))
}

/// Resize terminal + pty window. `cell_{w,h}_px` are font cell metrics.
pub fn resize(
    sess: &mut Session,
    cols: u16,
    rows: u16,
    cell_w_px: u32,
    cell_h_px: u32,
) -> Result<()> {
    if cols == 0 || rows == 0 {
        return Ok(());
    }
    sess.term.resize(cols, rows, cell_w_px, cell_h_px)?;
    invalidate_frame(sess);
    effects::store_cell_px(&sess.cell_px, cell_w_px, cell_h_px);
    let Some(fd) = pty_io::clone_master(&sess.master) else {
        return Ok(());
    };
    pty::pty_resize(fd.as_raw_fd(), cols, rows)
}

/// Current cell pixel metrics (mouse/selection geometry).
pub fn cell_px(sess: &Session) -> (u32, u32) {
    effects::load_cell_px(&sess.cell_px)
}

/// Pid of the session's child (0 when unknown).
pub fn child_pid(sess: &Session) -> i32 {
    sess.handle.child_pid
}

/// Write raw bytes to the pty without blocking the UI thread.
pub fn write(sess: &Session, data: &[u8]) -> Result<()> {
    pty_io::enqueue_write(
        &sess.master,
        &sess.out_queue,
        sess.stop_wake.as_deref(),
        data,
    )
}

/// Current OSC 0/2 title ("" when unset).
pub fn title(sess: &Session) -> String {
    sess.term.title().map(str::to_string).unwrap_or_default()
}

/// Plain A..Z ghostty keys (the ones that form C0 control bytes with Ctrl).
fn is_letter_key(k: libghostty_vt::key::Key) -> bool {
    use libghostty_vt::key::Key as K;
    matches!(
        k,
        K::A | K::B
            | K::C
            | K::D
            | K::E
            | K::F
            | K::G
            | K::H
            | K::I
            | K::J
            | K::K
            | K::L
            | K::M
            | K::N
            | K::O
            | K::P
            | K::Q
            | K::R
            | K::S
            | K::T
            | K::U
            | K::V
            | K::W
            | K::X
            | K::Y
            | K::Z
    )
}

/// Send one key event through the ghostty encoder into the pty.
///
/// `configure` fills in action/key/mods/text on the reusable event object.
pub fn send_key<F>(sess: &mut Session, configure: F) -> Result<()>
where
    F: FnOnce(&mut KeyEvent),
{
    // Start from a neutral event each time.
    sess.key_event.set_action(Action::Press);
    sess.key_event
        .set_key(libghostty_vt::key::Key::Unidentified);
    sess.key_event.set_mods(Mods::empty());
    sess.key_event.set_utf8::<&str>(None);
    configure(&mut sess.key_event);

    sess.key_encoder.set_options_from_terminal(&sess.term);
    // Vendored-encoder workaround: with ANY kitty keyboard flags pushed
    // (crossterm apps like opencoder push them at startup), the pinned
    // encoder silently drops plain Ctrl+letter presses (its kitty path
    // bails when the event carries no text), killing ^C/^D/^Z delivery.
    // Route exactly those C0 combos through the legacy encoder instead:
    // clear the flag on the ENCODER OPTIONS only - the terminal's real
    // flag state (what the child pushed and can query or pop) is never
    // touched, and the per-key refresh above restores the child's flags
    // on the very next key.
    let primary_mods = sess.key_event.mods() & (Mods::SHIFT | Mods::CTRL | Mods::ALT | Mods::SUPER);
    if sess.key_event.action() != Action::Release
        && primary_mods == Mods::CTRL
        && is_letter_key(sess.key_event.key())
        && sess
            .term
            .kitty_keyboard_flags()
            .is_ok_and(|f| !f.is_empty())
    {
        sess.key_encoder
            .set_kitty_flags(libghostty_vt::key::KittyKeyFlags::empty());
    }
    sess.key_buf.clear();
    sess.key_encoder
        .encode_to_vec(&sess.key_event, &mut sess.key_buf)?;
    if !sess.key_buf.is_empty() {
        pty_io::enqueue_write(
            &sess.master,
            &sess.out_queue,
            sess.stop_wake.as_deref(),
            &sess.key_buf,
        )?;
    }
    Ok(())
}

/// Encode one key event into `out` (reusable helper for batched writes like
/// wheel arrows).
pub(crate) fn encode_key_into<F>(sess: &mut Session, configure: F, out: &mut Vec<u8>) -> Result<()>
where
    F: FnOnce(&mut KeyEvent),
{
    sess.key_event.set_action(Action::Press);
    sess.key_event
        .set_key(libghostty_vt::key::Key::Unidentified);
    sess.key_event.set_mods(Mods::empty());
    sess.key_event.set_utf8::<&str>(None);
    configure(&mut sess.key_event);
    sess.key_encoder.set_options_from_terminal(&sess.term);
    out.clear();
    sess.key_encoder.encode_to_vec(&sess.key_event, out)?;
    Ok(())
}

/// Paste text safely (bracketed paste when the terminal asked for it).
pub fn paste(sess: &mut Session, text: &str) -> Result<()> {
    if text.len() > pty_io::MAX_WRITE_QUEUE {
        bail!(
            "paste payload too large ({} bytes > {} limit)",
            text.len(),
            pty_io::MAX_WRITE_QUEUE
        );
    }
    let bracketed = sess.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
    // paste::encode consumes `data` in place, so each attempt starts fresh.
    let mut capacity = text.len().saturating_add(32);
    for _ in 0..2 {
        let mut data = text.as_bytes().to_vec();
        let mut buf = vec![0u8; capacity];
        match libghostty_vt::paste::encode(&mut data, bracketed, &mut buf) {
            Ok(len) => {
                buf.truncate(len);
                return write(sess, &buf);
            }
            Err(libghostty_vt::Error::OutOfSpace { required }) => {
                if required > pty_io::MAX_WRITE_QUEUE {
                    bail!(
                        "encoded paste too large ({required} bytes > {} limit)",
                        pty_io::MAX_WRITE_QUEUE
                    );
                }
                capacity = required.saturating_add(32);
            }
            Err(e) => return Err(e).context("paste encode"),
        }
    }
    bail!("paste encode exceeded retry budget")
}

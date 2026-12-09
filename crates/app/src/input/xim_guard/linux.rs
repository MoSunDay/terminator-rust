//! Linux X11 implementation of the XIM deadlock guard: Xlib error hook plus
//! zero-idle-CPU `x11rb` monitor thread.

use std::collections::HashSet;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt, EventMask, Window,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::{is_blocking_poll_syscall, is_dead_xim_peer_error, server_atom_name, stuck_dwell_ms};

const ABORT_COOLDOWN: Duration = Duration::from_millis(40);
const WATCH_WINDOW: Duration = Duration::from_millis(1200);
const WATCH_TICK_MS: i32 = 10;

static INSTALL_ONCE: Once = Once::new();
static SPAWN_ONCE: Once = Once::new();
static MAIN_TID: AtomicI32 = AtomicI32::new(0);
static WAKE_WR_FD: AtomicI32 = AtomicI32::new(-1);
static WAKE_RD_FD: Mutex<Option<i32>> = Mutex::new(None);
static TARGET_WINDOW: AtomicU32 = AtomicU32::new(0);
static TRACKED_OWNER: AtomicU32 = AtomicU32::new(0);
static PREV_OWNER: AtomicU32 = AtomicU32::new(0);

fn is_x11_env() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
}

pub(super) fn install() {
    if !is_x11_env() {
        return;
    }
    INSTALL_ONCE.call_once(|| {
        // SAFETY: `SYS_gettid` is a read-only Linux syscall returning this thread's TID.
        MAIN_TID.store(
            unsafe { libc::syscall(libc::SYS_gettid) as i32 },
            Ordering::Release,
        );

        let mut fds = [-1i32; 2];
        // SAFETY: valid 2-element array for `pipe2`.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } == 0 {
            if let Ok(mut rd) = WAKE_RD_FD.lock() {
                *rd = Some(fds[0]);
            }
            WAKE_WR_FD.store(fds[1], Ordering::Release);
        }

        winit::platform::x11::register_xlib_error_hook(Box::new(|_dpy, err| {
            if err.is_null() {
                return false;
            }
            // SAFETY: winit passes Xlib's `*mut XErrorEvent`, valid for this call.
            let ev = unsafe { &*(err as *const x11_dl::xlib::XErrorEvent) };
            let handled = is_dead_xim_peer_error(
                ev.error_code,
                ev.request_code,
                ev.resourceid as u32,
                TARGET_WINDOW.load(Ordering::Relaxed),
                TRACKED_OWNER.load(Ordering::Relaxed),
                PREV_OWNER.load(Ordering::Relaxed),
            );
            if handled {
                signal_wake();
            }
            handled
        }));
    });
}

/// Lock-free wake from the Xlib error handler (cannot touch Xlib or locks).
fn signal_wake() {
    let fd = WAKE_WR_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let byte = [1u8; 1];
        // SAFETY: non-blocking 1-byte write to our own pipe; EAGAIN is fine.
        let _ = unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
    }
}

fn drain_wake(fd: i32) {
    let mut buf = [0u8; 64];
    // SAFETY: `fd` is our non-blocking pipe read end.
    while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
}

pub(super) fn attach_window(cc: &eframe::CreationContext<'_>) {
    if !is_x11_env() {
        return;
    }
    let xid = cc.window_handle().ok().and_then(|h| match h.as_raw() {
        RawWindowHandle::Xlib(w) => u32::try_from(w.window).ok(),
        RawWindowHandle::Xcb(w) => Some(w.window.get()),
        _ => None,
    });
    let Some(xid) = xid.filter(|&w| w != 0) else {
        return;
    };
    TARGET_WINDOW.store(xid, Ordering::Release);
    SPAWN_ONCE.call_once(|| {
        let wake_rd = WAKE_RD_FD
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or(-1);
        let main_tid = MAIN_TID.load(Ordering::Acquire);
        let _ = std::thread::Builder::new()
            .name("xim-guard".into())
            .spawn(move || monitor_loop(main_tid, wake_rd));
    });
}

#[allow(clippy::useless_conversion)] // `c_long` is i64 on 64-bit, i32 on 32-bit
fn main_in_blocking_poll(main_tid: i32) -> Option<bool> {
    if main_tid <= 0 {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/self/task/{main_tid}/syscall")).ok()?;
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    let poll_nr = Some(i64::from(libc::SYS_poll));
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    let poll_nr = None;
    Some(is_blocking_poll_syscall(
        &text,
        poll_nr,
        i64::from(libc::SYS_ppoll),
    ))
}

fn abort_xim_read(conn: &RustConnection, target: Window, xim_protocol: Atom) -> bool {
    if target == 0 {
        return false;
    }
    let msg = ClientMessageEvent::new(32, target, xim_protocol, [0, xim_protocol, 0, 0, 0]);
    conn.send_event(false, target, EventMask::NO_EVENT, msg)
        .is_ok()
        && conn.flush().is_ok()
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Option<Atom> {
    conn.intern_atom(false, name)
        .ok()?
        .reply()
        .ok()
        .map(|r| r.atom)
}

struct XimConn {
    conn: RustConnection,
    root: Window,
    xim_protocol: Atom,
    xim_servers: Atom,
    preferred: Option<Atom>,
    tracked: HashSet<Window>,
}

fn publish_tracked(tracked: &HashSet<Window>) {
    TRACKED_OWNER.store(
        tracked.iter().copied().next().unwrap_or(0),
        Ordering::Relaxed,
    );
}

/// Query active `@server=*` selection owners (`XMODIFIERS` + root `XIM_SERVERS`),
/// subscribe to `STRUCTURE_NOTIFY` on new owners, and report whether a tracked
/// owner disappeared or died.
fn refresh_owners(x: &mut XimConn) -> bool {
    let mut atoms: Vec<Atom> = x.preferred.into_iter().collect();
    if let Some(vals) = x
        .conn
        .get_property(false, x.root, x.xim_servers, AtomEnum::ATOM, 0, 64)
        .ok()
        .and_then(|c| c.reply().ok())
    {
        for a in vals.value32().into_iter().flatten() {
            if a != 0 && !atoms.contains(&a) {
                atoms.push(a);
            }
        }
    }

    let mut live = HashSet::new();
    let mut died = false;
    let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
    for atom in atoms {
        let Some(owner) = x
            .conn
            .get_selection_owner(atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.owner)
            .filter(|&w| w != 0)
        else {
            continue;
        };
        let ok = x.tracked.contains(&owner)
            || x.conn
                .change_window_attributes(owner, &mask)
                .ok()
                .and_then(|c| c.check().ok())
                .is_some();
        if ok {
            live.insert(owner);
        } else {
            PREV_OWNER.store(owner, Ordering::Relaxed);
            died = true;
        }
    }

    for &old in &x.tracked {
        if !live.contains(&old) {
            PREV_OWNER.store(old, Ordering::Relaxed);
            died = true;
        }
    }
    x.tracked = live;
    publish_tracked(&x.tracked);
    let _ = x.conn.flush();
    died
}

fn drain_x11_events(x: &mut XimConn) -> Option<bool> {
    let mut triggered = false;
    let mut need_refresh = false;
    loop {
        match x.conn.poll_for_event() {
            Ok(Some(Event::DestroyNotify(ev))) if x.tracked.remove(&ev.window) => {
                log::warn!("xim-guard: XIM server window 0x{:x} destroyed", ev.window);
                PREV_OWNER.store(ev.window, Ordering::Relaxed);
                publish_tracked(&x.tracked);
                triggered = true;
                need_refresh = true;
            }
            Ok(Some(Event::PropertyNotify(ev)))
                if ev.window == x.root && ev.atom == x.xim_servers =>
            {
                need_refresh = true;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    if need_refresh && refresh_owners(x) {
        triggered = true;
    }
    Some(triggered)
}

#[derive(Default)]
struct WatchState {
    until: Option<Instant>,
    dwell_since: Option<Instant>,
    last_abort: Option<Instant>,
    bad_window: bool,
}

fn step_watch(watch: &mut WatchState, x: &XimConn, main_tid: i32, triggered: bool) {
    let now = Instant::now();
    if triggered {
        watch.until = Some(now + WATCH_WINDOW);
    }
    let Some(deadline) = watch.until else {
        return;
    };
    let cooldown_ok = watch
        .last_abort
        .is_none_or(|t| now.duration_since(t) >= ABORT_COOLDOWN);
    let dwell_need = Duration::from_millis(stuck_dwell_ms(watch.bad_window, !x.tracked.is_empty()));
    match main_in_blocking_poll(main_tid) {
        Some(true) => {
            let since = *watch.dwell_since.get_or_insert(now);
            if now.duration_since(since) >= dwell_need && cooldown_ok {
                let target = TARGET_WINDOW.load(Ordering::Acquire);
                if abort_xim_read(&x.conn, target, x.xim_protocol) {
                    log::warn!(
                        "xim-guard: main thread wedged in XIfEvent poll ({}ms); sent _XIM_PROTOCOL abort to 0x{:x}",
                        now.duration_since(since).as_millis(),
                        target
                    );
                    watch.last_abort = Some(now);
                    watch.dwell_since = None;
                    watch.bad_window = false;
                    watch.until = Some(now + WATCH_WINDOW);
                }
            }
        }
        Some(false) => {
            watch.dwell_since = None;
            if !triggered {
                watch.bad_window = false;
            }
        }
        None if triggered && cooldown_ok => {
            let target = TARGET_WINDOW.load(Ordering::Acquire);
            if abort_xim_read(&x.conn, target, x.xim_protocol) {
                log::warn!(
                    "xim-guard: sent fallback _XIM_PROTOCOL abort to 0x{:x}",
                    target
                );
                watch.last_abort = Some(now);
                watch.bad_window = false;
            }
        }
        None => {}
    }
    if now >= deadline {
        watch.until = None;
        watch.dwell_since = None;
        watch.bad_window = false;
    }
}

fn connect_monitor() -> Option<XimConn> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let xim_protocol = intern_atom(&conn, b"_XIM_PROTOCOL")?;
    let xim_servers = intern_atom(&conn, b"XIM_SERVERS")?;
    let preferred = server_atom_name(std::env::var("XMODIFIERS").ok().as_deref())
        .and_then(|name| intern_atom(&conn, name.as_bytes()));
    let _ = conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    );
    let _ = conn.flush();
    let mut x = XimConn {
        conn,
        root,
        xim_protocol,
        xim_servers,
        preferred,
        tracked: HashSet::new(),
    };
    let _ = refresh_owners(&mut x);
    Some(x)
}

fn monitor_loop(main_tid: i32, wake_rd: i32) {
    let Some(mut x) = connect_monitor() else {
        return;
    };
    let x11_fd = x.conn.stream().as_raw_fd();
    let mut watch = WatchState::default();

    while let Some(mut triggered) = drain_x11_events(&mut x) {
        if !triggered {
            let timeout = if watch.until.is_some() {
                WATCH_TICK_MS
            } else {
                -1
            };
            let pfd = |fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let mut pfds = [pfd(x11_fd), pfd(wake_rd)];
            let nfds = if wake_rd >= 0 { 2 } else { 1 };
            // SAFETY: `pfds` has `nfds` initialized entries.
            if unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout) } < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if wake_rd >= 0 && (pfds[1].revents & libc::POLLIN) != 0 {
                drain_wake(wake_rd);
                if !watch.bad_window {
                    log::warn!("xim-guard: dead XIM peer XError detected");
                }
                watch.bad_window = true;
                triggered = true;
                let _ = refresh_owners(&mut x);
            }
            if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                break;
            }
            if (pfds[0].revents & libc::POLLIN) != 0 {
                let Some(x_trig) = drain_x11_events(&mut x) else {
                    break;
                };
                triggered |= x_trig;
            }
        }
        step_watch(&mut watch, &x, main_tid, triggered);
    }
}

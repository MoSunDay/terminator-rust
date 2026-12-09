//! Linux X11 XIM deadlock guard: prevents permanent main-thread freeze when the
//! XIM server (fcitx5 / ibus) dies or restarts while a synchronous XIM call is
//! in flight.
//!
//! Root cause (libX11 `imTrX.c` + `winit` 0.30):
//! - `XSetICFocus` / `XUnsetICFocus` / `XSetICValues` / `XGetICValues` call
//!   `_XimRead` -> `_XimXRead` -> `XIfEvent(dpy, &ev, _XimXCheckIfEvent, im)`.
//! - `_XimXCheckIfEvent` matches ONLY `ClientMessage(_XIM_PROTOCOL | _XIM_MOREDATA)`
//!   (never `DestroyNotify`, never `BadWindow`, no timeout) while holding
//!   `LockDisplay(dpy)`. If the XIM server died just before or during the call
//!   (ahead of `DestroyNotify` reaching `XFilterEvent`), Thread 1 blocks forever
//!   in `poll(fd, 1, -1)` and Vulkan WSI also deadlocks on `LockDisplay`.
//! - Even if `_XimRead` unwinds, `winit`'s `xinput2_focused`/`xinput2_unfocused`
//!   call `xconn.check_errors().expect(...)`, which panics if the dead-peer
//!   `XSendEvent`/`XChangeProperty` `BadWindow` reached `xconn.latest_error`.
//!
//! Guard design (zero idle CPU, no private libX11 struct access):
//! 1. [`install`] registers a `winit` Xlib error hook before `EventLoop::new`.
//!    Dead-peer `BadWindow` errors wake the monitor thread via a non-blocking
//!    pipe and return `true` so `winit` does not poison `latest_error` and panic.
//! 2. [`attach_window`] starts the `xim-guard` thread on its own `x11rb`
//!    connection, watching `DestroyNotify` on XIM server selection owners and
//!    `PropertyNotify(XIM_SERVERS)` on root, sleeping in `poll(..., -1)` at idle.
//! 3. After a dead-peer trigger, if the main thread stays in a blocking 1-fd
//!    infinite `poll`/`ppoll` (`/proc/self/task/<main_tid>/syscall`), the monitor
//!    sends a single `ClientMessage(_XIM_PROTOCOL, format=32, [0, _XIM_PROTOCOL, ...])`
//!    to our own app window. `_XimXCheckIfEvent` ignores `event.window` and
//!    accepts it; `_XimXRead` queries the non-existent property on
//!    `lib_connect_wid`, sees `actual_format == 0`, and returns `False`, cleanly
//!    unwinding `XIfEvent`. Outside `XIfEvent`, `XFilterEvent` filters by
//!    `lib_connect_wid != app_window` and `winit::client_message` ignores
//!    `_XIM_PROTOCOL`, so a stray message is a harmless no-op.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
mod tests;

/// Register the Xlib error hook before `eframe::run_native` creates the X11
/// event loop. Must be called from the main thread. No-op outside Linux X11.
pub fn install() {
    #[cfg(target_os = "linux")]
    linux::install();
}

/// Record the root X11 window and start the background XIM monitor thread.
/// No-op outside Linux X11.
pub fn attach_window(cc: &eframe::CreationContext<'_>) {
    #[cfg(target_os = "linux")]
    linux::attach_window(cc);
    #[cfg(not(target_os = "linux"))]
    let _ = cc;
}

/// X11 `BadWindow` error code and the request opcodes libX11's XIM X-transport
/// sends to the server's windows (`ims_connect_wid` / selection owner).
pub(super) const X_BAD_WINDOW: u8 = 3;
pub(super) const X_REQ_CHANGE_WINDOW_ATTRIBUTES: u8 = 2;
pub(super) const X_REQ_CHANGE_PROPERTY: u8 = 18;
pub(super) const X_REQ_SEND_EVENT: u8 = 25;

/// Should the Xlib error hook treat this X11 error as a dead XIM peer window
/// (suppressing `winit`'s `latest_error` poison and waking the deadlock guard)?
pub(super) fn is_dead_xim_peer_error(
    error_code: u8,
    request_code: u8,
    resource_id: u32,
    target_window: u32,
    tracked_owner: u32,
    prev_owner: u32,
) -> bool {
    if error_code != X_BAD_WINDOW {
        return false;
    }
    if resource_id != 0 && resource_id == target_window {
        return false;
    }
    match request_code {
        X_REQ_SEND_EVENT | X_REQ_CHANGE_PROPERTY => true,
        X_REQ_CHANGE_WINDOW_ATTRIBUTES => {
            resource_id != 0 && (resource_id == tracked_owner || resource_id == prev_owner)
        }
        _ => false,
    }
}

/// Parse `XMODIFIERS` (e.g. `"@im=fcitx"` -> `Some("@server=fcitx")`).
/// Returns `None` for empty/built-in local modifiers (`""`, `"none"`, `"local"`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn server_atom_name(xmodifiers: Option<&str>) -> Option<String> {
    let raw = xmodifiers?;
    for token in raw.split('@').skip(1) {
        let Some(name) = token.strip_prefix("im=") else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() && name != "none" && name != "local" {
            return Some(format!("@server={name}"));
        }
    }
    None
}

/// Parse `/proc/self/task/<tid>/syscall` to check if the main thread is blocked
/// in a single-fd infinite `poll` or `ppoll` (libxcb's `xcb_wait_for_event`
/// inside `XIfEvent`). Healthy idle `winit` sleeps in `epoll_pwait`/`epoll_wait`.
#[cfg(any(target_os = "linux", test))]
pub(super) fn is_blocking_poll_syscall(line: &str, poll_nr: Option<i64>, ppoll_nr: i64) -> bool {
    let mut parts = line.split_whitespace();
    let Some(nr) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
        return false;
    };
    let Some(_arg0) = parts.next() else {
        return false;
    };
    let Some(nfds) = parts.next().and_then(parse_hex_u64) else {
        return false;
    };
    let Some(arg2) = parts.next().and_then(parse_hex_u64) else {
        return false;
    };
    if nfds != 1 {
        return false;
    }
    if poll_nr == Some(nr) {
        // `poll(fds, 1, -1)`: timeout is a 32-bit signed int; the kernel prints
        // `-1` as either `0xffffffff` or `0xffffffffffffffff`.
        return (arg2 as i32) < 0;
    }
    if nr == ppoll_nr {
        // `ppoll(fds, 1, NULL, ...)`: NULL timespec = infinite wait.
        return arg2 == 0;
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn parse_hex_u64(s: &str) -> Option<u64> {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    u64::from_str_radix(hex, 16).ok()
}

/// Dwell threshold before aborting a blocking 1-fd `poll`: short when we have
/// direct proof the XIM peer is gone (`bad_window` or no live server owner),
/// longer when a replacement server is already up so we never abort a slow
/// cold-start `XOpenIM` handshake on the new daemon.
#[cfg(any(target_os = "linux", test))]
pub(super) fn stuck_dwell_ms(bad_window_seen: bool, has_live_owner: bool) -> u64 {
    if bad_window_seen || !has_live_owner {
        50
    } else {
        500
    }
}

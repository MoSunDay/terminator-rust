//! UDS client half of the control protocol: resolve the socket, write one
//! newline-terminated JSON request, read exactly one line back.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use ipc_proto::{Request, Response, ENV_SOCKET};

/// Response line cap. An 80-row capture is ~16 KiB, so this only trips on a
/// misbehaving server; it bounds memory before we parse.
const MAX_LINE: usize = 4 * 1024 * 1024;

/// Socket path in priority order: `$TERMINATOR_SOCK` wins even before the
/// file exists, then the first existing default location.
pub fn socket_path() -> Option<PathBuf> {
    if let Some(p) = env_nonempty(ENV_SOCKET) {
        return Some(PathBuf::from(p));
    }
    default_paths().into_iter().find(|p| p.exists())
}

pub fn request(req: &Request, timeout: Duration) -> Result<Response> {
    request_via(socket_path(), req, timeout)
}

/// [`request`] with a `--socket <path>` override: a non-empty flag wins
/// over `$TERMINATOR_SOCK` and the default locations and talks straight to
/// that path; `None`/empty falls back to the default resolution.
pub fn request_flagged(flag: Option<&str>, req: &Request, timeout: Duration) -> Result<Response> {
    match flag.filter(|f| !f.is_empty()) {
        Some(f) => request_at(Path::new(f), req, timeout),
        None => request(req, timeout),
    }
}

/// Connect to a Unix domain socket with a bounded timeout so a wedged server
/// with a full listen backlog never hangs `terminator-ctl` indefinitely.
fn connect_timeout(path: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid unix socket path",
        ));
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
        *dst = src as libc::c_char;
    }
    let addr_len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        addr.sun_len = addr_len as u8;
    }
    #[cfg(target_os = "linux")]
    let sock_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let sock_type = libc::SOCK_STREAM;
    let fd = unsafe { libc::socket(libc::AF_UNIX, sock_type, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // Wrap immediately in OwnedFd so every early return closes cleanly.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(not(target_os = "linux"))]
    {
        let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if fd_flags >= 0 {
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) };
        }
    }
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let rc = unsafe {
        libc::connect(
            fd,
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            addr_len,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        let in_progress = matches!(err.raw_os_error(), Some(libc::EINPROGRESS | libc::EINTR))
            || err.kind() == std::io::ErrorKind::WouldBlock;
        if !in_progress {
            return Err(err);
        }
        let deadline = std::time::Instant::now() + timeout;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "connect timed out",
                ));
            }
            let ms = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
            pfd.revents = 0;
            let prc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if prc == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "connect timed out",
                ));
            }
            if prc < 0 {
                let perr = std::io::Error::last_os_error();
                if perr.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(perr);
            }
            break;
        }
        let mut so_err: libc::c_int = 0;
        let mut opt_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut so_err as *mut libc::c_int).cast::<libc::c_void>(),
                &mut opt_len,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if so_err != 0 {
            return Err(std::io::Error::from_raw_os_error(so_err));
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "unix socket connect failed",
            ));
        }
    }
    // Restore blocking mode so standard read/write timeouts apply cleanly.
    let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    Ok(UnixStream::from(owned))
}

/// [`request`] against an explicit socket path (`--socket`, `migrate`
/// targets, `instances` probes): same wire behavior, caller-chosen endpoint.
pub fn request_at(path: &Path, req: &Request, timeout: Duration) -> Result<Response> {
    let mut stream = connect_timeout(path, timeout).with_context(|| {
        format!(
            "cannot connect to terminator-rust (app running?) at {}",
            path.display()
        )
    })?;
    // Timeouts are best-effort: a socket that refuses them still works.
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut line = serde_json::to_string(req).context("encode request")?;
    line.push('\n');
    stream.write_all(line.as_bytes()).context("write request")?;
    let mut raw = Vec::new();
    // Byte-based cap BEFORE UTF-8 decoding so a multi-byte char crossing
    // MAX_LINE is reported as oversized rather than invalid UTF-8.
    let n = BufReader::new(stream)
        .take(MAX_LINE.saturating_add(1) as u64)
        .read_until(b'\n', &mut raw)
        .context("read response")?;
    if n == 0 {
        anyhow::bail!("app closed the connection");
    }
    if raw.len() > MAX_LINE {
        anyhow::bail!(
            "oversized response line ({} bytes > {})",
            raw.len(),
            MAX_LINE
        );
    }
    let buf = std::str::from_utf8(&raw).context("response is not valid UTF-8")?;
    decode_response(buf)
}

/// Shared tail of [`request`]/[`request_flagged`]: a resolved-but-missing
/// path becomes the familiar "not found" error.
fn request_via(path: Option<PathBuf>, req: &Request, timeout: Duration) -> Result<Response> {
    let path = path.ok_or_else(|| {
        anyhow!(
            "terminator-rust control socket not found (is the app running? expected ${} or {})",
            ENV_SOCKET,
            hint_path().display()
        )
    })?;
    request_at(&path, req, timeout)
}

/// Sibling instance sockets (`ipc*.sock`) in the runtime dir, sorted, no
/// liveness probing (see [`probe`]). Read-only: never creates the runtime dir.
pub fn discover() -> Vec<PathBuf> {
    let dir = paths::runtime_dir_from(std::env::var_os("XDG_RUNTIME_DIR"));
    ipc_proto::migrate::discover_sockets(&dir, None)
}

/// Liveness probe budget per discovered socket: short enough that a dir of
/// dead sockets does not make `instances` feel slow.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Probe one discovered socket: a live terminator-rust instance answers
/// `List`, which comes back as `Some`; every failure (missing file, refused
/// connect, dead peer, malformed reply) folds into `None`.
pub fn probe(path: &Path, timeout: Duration) -> Option<Response> {
    match request_at(path, &Request::List, timeout) {
        Ok(resp @ Response::List { .. }) => Some(resp),
        _ => None,
    }
}

/// One response line -> `Ok(Response)`; app-reported errors become `Err` so
/// `main` prints them like any other failure.
fn decode_response(line: &str) -> Result<Response> {
    let resp: Response = serde_json::from_str(line.trim_end())
        .with_context(|| format!("malformed response: {}", line.trim_end()))?;
    match resp {
        Response::Error { message } => Err(anyhow!(message)),
        resp => Ok(resp),
    }
}

fn default_paths() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(dir) = env_nonempty("XDG_RUNTIME_DIR") {
        v.push(PathBuf::from(dir).join("terminator-rust").join("ipc.sock"));
    }
    // Keep in sync with the server's fallback (app/src/ipc/server.rs).
    v.push(paths::config_dir().join("ipc.sock"));
    v
}

/// Where we would have expected the socket, for the "not found" message.
fn hint_path() -> PathBuf {
    env_nonempty(ENV_SOCKET)
        .map(PathBuf::from)
        .or_else(|| default_paths().into_iter().next())
        .unwrap_or_else(|| PathBuf::from("$XDG_RUNTIME_DIR/terminator-rust/ipc.sock"))
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc_proto::CaptureOut;

    #[test]
    fn response_line_roundtrip() {
        let cap = CaptureOut {
            text: "hello\nworld".into(),
            cols: 80,
            rows: 24,
            cursor_x: 1,
            cursor_y: 2,
            cursor_visible: true,
            exit: None,
        };
        let mut line = serde_json::to_string(&Response::Capture(cap.clone())).unwrap();
        line.push('\n');
        assert_eq!(decode_response(&line).unwrap(), Response::Capture(cap));
    }

    #[test]
    fn error_line_becomes_err() {
        let line = serde_json::to_string(&Response::err("no such pane")).unwrap();
        let err = decode_response(&line).unwrap_err().to_string();
        assert_eq!(err, "no such pane");
        assert!(decode_response("not json").is_err());
    }

    #[test]
    fn request_at_and_probe_on_dead_paths() {
        // No server needed: connect failure is the whole behavior under test.
        let dead = Path::new("/nonexistent/terminator-ctl-probe.sock");
        let err = request_at(dead, &Request::List, Duration::from_millis(50)).unwrap_err();
        assert!(err.to_string().contains("cannot connect"), "{err}");
        assert!(probe(dead, Duration::from_millis(50)).is_none());
    }
}

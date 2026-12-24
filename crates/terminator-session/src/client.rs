use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::protocol::{self, Summary};

static RESIZED: AtomicBool = AtomicBool::new(true);
static WINCH_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

extern "C" fn winch(_: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
    let fd = WINCH_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 1u8;
        // Async-signal-safe non-blocking write to wake poll(-1) immediately.
        let _ = unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
    }
}

struct WinchPipe {
    rd: OwnedFd,
    _wr: OwnedFd,
}

fn set_nonblock_cloexec(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_winch_pipe() -> io::Result<WinchPipe> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    set_nonblock_cloexec(rd.as_raw_fd())?;
    set_nonblock_cloexec(wr.as_raw_fd())?;
    WINCH_PIPE_WR.store(wr.as_raw_fd(), Ordering::Release);
    Ok(WinchPipe { rd, _wr: wr })
}

impl Drop for WinchPipe {
    fn drop(&mut self) {
        // Restore default SIGWINCH handler BEFORE clearing the wake fd and
        // closing `_wr`, preventing a signal from racing a recycled fd.
        unsafe {
            libc::signal(libc::SIGWINCH, libc::SIG_DFL);
        }
        WINCH_PIPE_WR.store(-1, Ordering::Release);
    }
}

fn drain_pipe(fd: RawFd) {
    let mut buf = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

struct RawTerminal(Option<(RawFd, libc::termios)>);
impl RawTerminal {
    fn enter(fd: RawFd) -> io::Result<Self> {
        if unsafe { libc::isatty(fd) } != 1 {
            return Ok(Self(None));
        }
        let mut old = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut old) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = old;
        unsafe {
            libc::cfmakeraw(&mut raw);
        }
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Some((fd, old))))
    }
}
impl Drop for RawTerminal {
    fn drop(&mut self) {
        if let Some((fd, old)) = &self.0 {
            unsafe {
                libc::tcsetattr(*fd, libc::TCSANOW, old);
            }
        }
    }
}

fn terminal_size(fd: RawFd) -> (u16, u16) {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut size) } < 0 {
        return (80, 24);
    }
    (size.ws_col.max(1), size.ws_row.max(1))
}

fn connect_or_start(name: &str, title: &str) -> Result<UnixStream> {
    let path = crate::path::socket_path(name)?;
    let lock_path = crate::path::session_dir()?.join(".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } < 0 {
        return Err(io::Error::last_os_error()).context("lock session");
    }
    match UnixStream::connect(&path) {
        Ok(stream) => return Ok(stream),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(e).with_context(|| format!("connect {}", path.display())),
    }
    if fs::symlink_metadata(&path).is_ok() {
        let kind = fs::symlink_metadata(&path)?.file_type();
        if !kind.is_socket() {
            bail!("session path is not a socket: {}", path.display());
        }
        fs::remove_file(&path)?;
    }
    let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(["__serve", name, title, &cwd])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = cmd.spawn().context("start session keeper")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(stream) = UnixStream::connect(&path) {
            return Ok(stream);
        }
        if let Some(status) = child.try_wait()? {
            bail!("session keeper exited early ({status}): {}", path.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    bail!("session keeper did not start: {}", path.display())
}

fn flush_fd_deque(fd: RawFd, out: &mut std::collections::VecDeque<u8>) -> io::Result<()> {
    while !out.is_empty() {
        let (front, _) = out.as_slices();
        let n = unsafe { libc::write(fd, front.as_ptr().cast(), front.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if e.kind() == io::ErrorKind::WouldBlock {
                break;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        out.drain(..n as usize);
    }
    Ok(())
}

fn flush_to_server(
    stream: &mut UnixStream,
    out: &mut std::collections::VecDeque<u8>,
) -> io::Result<()> {
    while !out.is_empty() {
        let (front, _) = out.as_slices();
        match stream.write(front) {
            Ok(0) => return Err(io::ErrorKind::BrokenPipe.into()),
            Ok(n) => {
                out.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn attach(name: &str, title: &str) -> Result<()> {
    let mut stream = connect_or_start(name, title)?;
    stream.set_nonblocking(true)?;
    let mut to_server = std::collections::VecDeque::with_capacity(16 * 1024);
    let mut to_stdout = std::collections::VecDeque::with_capacity(64 * 1024);
    to_server.push_back(protocol::ATTACH);
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let _raw = RawTerminal::enter(input.as_raw_fd())?;
    let winch_pipe = open_winch_pipe().context("open SIGWINCH wake pipe")?;
    unsafe {
        libc::signal(libc::SIGWINCH, winch as *const () as libc::sighandler_t);
    }
    let mut in_pkt = [0u8; 5 + protocol::MAX_INPUT];
    let mut out_buf = vec![0u8; 64 * 1024];
    let mut stdin_eof = false;
    let mut server_eof = false;
    loop {
        if RESIZED.swap(false, Ordering::Relaxed) {
            let (cols, rows) = terminal_size(input.as_raw_fd());
            to_server.extend(protocol::resize_packet(cols, rows));
        }
        if !to_server.is_empty() {
            flush_to_server(&mut stream, &mut to_server)?;
        }
        if !to_stdout.is_empty() {
            flush_fd_deque(libc::STDOUT_FILENO, &mut to_stdout)?;
        }
        if (server_eof || (stdin_eof && to_server.is_empty())) && to_stdout.is_empty() {
            return Ok(());
        }
        // Apply backpressure to stdin while server socket write queue is full,
        // and to server reads while non-blocking stdout write queue is full.
        let read_stdin = !stdin_eof && to_server.len() < 1024 * 1024;
        let read_server = !server_eof && to_stdout.len() < 1024 * 1024;
        let mut fds = [
            libc::pollfd {
                fd: if read_stdin { input.as_raw_fd() } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if read_server || !to_server.is_empty() {
                    stream.as_raw_fd()
                } else {
                    -1
                },
                events: if read_server { libc::POLLIN } else { 0 }
                    | if to_server.is_empty() {
                        0
                    } else {
                        libc::POLLOUT
                    },
                revents: 0,
            },
            libc::pollfd {
                fd: winch_pipe.rd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if to_stdout.is_empty() {
                    -1
                } else {
                    libc::STDOUT_FILENO
                },
                events: libc::POLLOUT,
                revents: 0,
            },
        ];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        if fds[2].revents & libc::POLLIN != 0 {
            drain_pipe(winch_pipe.rd.as_raw_fd());
        }
        if fds[3].revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            flush_fd_deque(libc::STDOUT_FILENO, &mut to_stdout)?;
        }
        if fds[1].revents & libc::POLLOUT != 0 {
            flush_to_server(&mut stream, &mut to_server)?;
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            if fds[0].revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                stdin_eof = true;
            } else {
                match input.read(&mut in_pkt[5..]) {
                    Ok(0) => stdin_eof = true,
                    Ok(n) => {
                        in_pkt[0] = protocol::INPUT;
                        in_pkt[1..5].copy_from_slice(&(n as u32).to_be_bytes());
                        to_server.extend(&in_pkt[..5 + n]);
                        flush_to_server(&mut stream, &mut to_server)?;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        if read_server
            && fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        {
            loop {
                match stream.read(&mut out_buf) {
                    Ok(0) => {
                        server_eof = true;
                        break;
                    }
                    Ok(n) => {
                        to_stdout.extend(&out_buf[..n]);
                        flush_fd_deque(libc::STDOUT_FILENO, &mut to_stdout)?;
                        if to_stdout.len() >= 1024 * 1024 {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
}

/// Probe all session sockets concurrently in a single non-blocking `poll()`
/// loop under one shared 500 ms deadline (O(1 * RTT) instead of O(N * 500ms)).
pub fn list() -> Result<()> {
    let dir = crate::path::session_dir()?;
    let mut peers: Vec<(UnixStream, bool, Vec<u8>)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().extension().is_none_or(|e| e != "sock") {
            continue;
        }
        if let Ok(mut stream) = UnixStream::connect(entry.path()) {
            if stream.set_nonblocking(true).is_ok() {
                let sent = matches!(stream.write(&[protocol::QUERY]), Ok(1));
                peers.push((stream, sent, Vec::new()));
            }
        }
    }

    let deadline = Instant::now() + Duration::from_millis(500);
    let mut found = Vec::new();
    let mut pfds = Vec::with_capacity(peers.len());
    let mut buf = [0u8; 4096];
    while !peers.is_empty() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        pfds.clear();
        for (stream, sent, _) in &peers {
            pfds.push(libc::pollfd {
                fd: stream.as_raw_fd(),
                events: if *sent { libc::POLLIN } else { libc::POLLOUT },
                revents: 0,
            });
        }
        let rem = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, 500) as libc::c_int;
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, rem) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            break;
        }
        let mut idx = 0usize;
        peers.retain_mut(|(stream, sent, acc)| {
            let rev = pfds[idx].revents;
            idx += 1;
            if rev & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return false;
            }
            if !*sent {
                if rev & libc::POLLHUP != 0 {
                    return false;
                }
                if rev & libc::POLLOUT != 0 {
                    match stream.write(&[protocol::QUERY]) {
                        Ok(1) => *sent = true,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        _ => return false,
                    }
                }
            }
            if *sent && rev & (libc::POLLIN | libc::POLLHUP) != 0 {
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => {
                            let line = acc
                                .iter()
                                .position(|&b| b == b'\n')
                                .map_or(acc.as_slice(), |nl| &acc[..nl]);
                            if let Ok(info) = serde_json::from_slice::<Summary>(line) {
                                found.push(info);
                            }
                            return false;
                        }
                        Ok(n) => {
                            acc.extend_from_slice(&buf[..n]);
                            if acc.len() > 64 * 1024 {
                                return false;
                            }
                            if let Some(nl) = acc.iter().position(|&b| b == b'\n') {
                                if let Ok(info) = serde_json::from_slice::<Summary>(&acc[..nl]) {
                                    found.push(info);
                                }
                                return false;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return false,
                    }
                }
            }
            true
        });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    println!("{:<24} {:<10} {:<36} TITLE", "SESSION", "STATE", "CWD");
    for item in &found {
        println!("{}", protocol::list_line(item));
    }
    Ok(())
}

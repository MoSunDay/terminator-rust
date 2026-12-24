//! Linux backend for [`crate::procfs`]: the /proc filesystem.
//! Fast path walks `/proc/{pid}/task/*/children` directly (touching only the
//! pane's own process subtree — ~2–5 processes instead of the whole host).
//! Fallback scans `/proc` in a single pass parsing `(comm, ppid)` from each
//! `/proc/{pid}/stat`. Std-only and forgiving: processes exiting mid-scan or
//! hiding fds are skipped silently.

use std::collections::{HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::PathBuf;

use crate::procfs::{pick_db, OcProc, ProcRow};

/// Retry `libc::read` across `EINTR`. Returns bytes read (`0` on EOF/error).
#[inline]
fn read_fd_retry(fd: libc::c_int, buf: &mut [u8]) -> isize {
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if n < 0 && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
            continue;
        }
        return n;
    }
}

/// Parse `(is_opencoder, num_threads)` from `/proc/{pid}/stat` bytes.
/// `num_threads` is field #20 in `man 5 proc`, i.e., 0-indexed field #17
/// after the closing `)` of `comm`.
fn parse_stat_summary(bytes: &[u8]) -> Option<(bool, u32)> {
    let lparen = bytes.iter().position(|&b| b == b'(')?;
    let rparen = bytes.iter().rposition(|&b| b == b')')?;
    if rparen <= lparen + 1 {
        return None;
    }
    let comm = &bytes[lparen + 1..rparen];
    let is_opencoder = comm.starts_with(b"opencoder");
    let tail = &bytes[rparen + 1..];
    let mut field_idx = 0usize;
    let mut i = 0usize;
    while i < tail.len() {
        while i < tail.len() && tail[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= tail.len() {
            break;
        }
        let start = i;
        while i < tail.len() && !tail[i].is_ascii_whitespace() {
            i += 1;
        }
        if field_idx == 17 {
            let mut threads: u32 = 0;
            for &b in &tail[start..i] {
                if !b.is_ascii_digit() {
                    return Some((is_opencoder, 0));
                }
                threads = threads
                    .saturating_mul(10)
                    .saturating_add(u32::from(b - b'0'));
            }
            return Some((is_opencoder, threads));
        }
        field_idx += 1;
    }
    Some((is_opencoder, 0))
}

/// Single stack-buffered read of `/proc/{pid}/stat` returning `(is_opencoder, num_threads)`.
/// Avoids a separate `/proc/{pid}/comm` open and lets single-threaded shells skip
/// `opendir("/proc/{pid}/task")` altogether.
fn read_stat_summary(pid: i32) -> Option<(bool, u32)> {
    let mut path = [0u8; 48];
    let mut pos = 0;
    path[..6].copy_from_slice(b"/proc/");
    pos += 6;
    write_dec(&mut path, &mut pos, pid as u32);
    path[pos..pos + 6].copy_from_slice(b"/stat\0");
    let fd = unsafe {
        libc::open(
            path.as_ptr().cast::<libc::c_char>(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut buf = [0u8; 512];
    let n = read_fd_retry(fd, &mut buf);
    unsafe {
        libc::close(fd);
    }
    if n <= 0 {
        return None;
    }
    parse_stat_summary(&buf[..(n as usize)])
}

#[inline]
fn write_dec(buf: &mut [u8], pos: &mut usize, mut val: u32) {
    let mut digits = [0u8; 10];
    let mut d = 0usize;
    if val == 0 {
        digits[0] = b'0';
        d = 1;
    } else {
        while val > 0 {
            digits[d] = b'0' + (val % 10) as u8;
            val /= 10;
            d += 1;
        }
    }
    while d > 0 {
        d -= 1;
        buf[*pos] = digits[d];
        *pos += 1;
    }
}

/// Parse space-separated child PIDs from an open `children` fd into `out`.
fn read_children_fd(fd: libc::c_int, out: &mut Vec<i32>) {
    let mut read_buf = [0u8; 1024];
    let mut cur: i32 = 0;
    let mut in_num = false;
    loop {
        let n = read_fd_retry(fd, &mut read_buf);
        if n <= 0 {
            break;
        }
        for &b in &read_buf[..(n as usize)] {
            if b.is_ascii_digit() {
                cur = cur.saturating_mul(10).saturating_add(i32::from(b - b'0'));
                in_num = true;
            } else if in_num {
                if cur > 0 {
                    out.push(cur);
                }
                cur = 0;
                in_num = false;
            }
        }
    }
    if in_num && cur > 0 {
        out.push(cur);
    }
}

/// Read child pids of `pid` from `/proc/{pid}/task/*/children` into `out`.
/// When `num_threads == 1`, opens `/proc/{pid}/task/{pid}/children` directly on
/// the stack, skipping the 32 KiB `opendir`/`readdir` overhead.
/// Returns `None` if the kernel lacks `CONFIG_PROC_CHILDREN` on `root_pid`.
fn push_children(
    pid: i32,
    num_threads: u32,
    is_root: bool,
    saw_children_file: &mut bool,
    out: &mut Vec<i32>,
) -> Option<()> {
    out.clear();
    let mut task_path = [0u8; 48];
    let mut tpos = 0;
    task_path[..6].copy_from_slice(b"/proc/");
    tpos += 6;
    write_dec(&mut task_path, &mut tpos, pid as u32);
    let pid_end = tpos;
    task_path[tpos..tpos + 6].copy_from_slice(b"/task\0");

    // Fast path for single-threaded processes (bash/zsh/sh/sleep): open
    // `/proc/{pid}/task/{pid}/children` directly without `opendir`.
    if num_threads == 1 {
        let mut cpath = [0u8; 96];
        let mut p = 0;
        cpath[..pid_end + 5].copy_from_slice(&task_path[..pid_end + 5]);
        p += pid_end + 5;
        cpath[p] = b'/';
        p += 1;
        let pid_len = pid_end - 6;
        cpath[p..p + pid_len].copy_from_slice(&task_path[6..pid_end]);
        p += pid_len;
        let tid_end = p;
        cpath[p..p + 10].copy_from_slice(b"/children\0");
        let fd = unsafe {
            libc::open(
                cpath.as_ptr().cast::<libc::c_char>(),
                libc::O_RDONLY | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            *saw_children_file = true;
            read_children_fd(fd, out);
            unsafe {
                libc::close(fd);
            }
            if out.len() > 1 {
                out.sort_unstable();
            }
            return Some(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::NotFound && is_root && !*saw_children_file {
            // Confirm `/proc/{pid}/task/{pid}` still exists before concluding
            // the kernel lacks `CONFIG_PROC_CHILDREN`.
            cpath[tid_end] = 0;
            let tid_exists =
                unsafe { libc::access(cpath.as_ptr().cast::<libc::c_char>(), libc::F_OK) == 0 };
            if tid_exists {
                return None;
            }
        }
        // Main thread may have exited while a worker thread survives: fall through to opendir.
    }

    let dirp = unsafe { libc::opendir(task_path.as_ptr().cast::<libc::c_char>()) };
    if dirp.is_null() {
        return Some(());
    }
    let mut cpath = [0u8; 96];
    loop {
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            break;
        }
        let name_ptr = unsafe { (*ent).d_name.as_ptr() };
        let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) }.to_bytes();
        if name.is_empty() || !name[0].is_ascii_digit() {
            continue;
        }
        // Build "/proc/{pid}/task/{tid}/children\0" on stack.
        let need = pid_end + 5 + 1 + name.len() + 10;
        if need > cpath.len() {
            continue;
        }
        let mut p = 0;
        cpath[..pid_end + 5].copy_from_slice(&task_path[..pid_end + 5]);
        p += pid_end + 5;
        cpath[p] = b'/';
        p += 1;
        cpath[p..p + name.len()].copy_from_slice(name);
        p += name.len();
        let tid_end = p;
        cpath[p..p + 10].copy_from_slice(b"/children\0");
        let fd = unsafe {
            libc::open(
                cpath.as_ptr().cast::<libc::c_char>(),
                libc::O_RDONLY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::NotFound && is_root && !*saw_children_file {
                // Verify tid dir still exists (a short-lived thread exiting
                // between readdir and open must not trigger full /proc fallback).
                cpath[tid_end] = 0;
                let tid_exists =
                    unsafe { libc::access(cpath.as_ptr().cast::<libc::c_char>(), libc::F_OK) == 0 };
                if tid_exists {
                    unsafe {
                        libc::closedir(dirp);
                    }
                    return None;
                }
            }
            continue;
        }
        *saw_children_file = true;
        read_children_fd(fd, out);
        unsafe {
            libc::close(fd);
        }
    }
    unsafe {
        libc::closedir(dirp);
    }
    if out.len() > 1 {
        out.sort_unstable();
    }
    Some(())
}

/// Streaming/lazy BFS for `find_opencoder`: checks `(comm, num_threads)` via a
/// single `/proc/{pid}/stat` read BEFORE expanding children, short-circuiting
/// immediately on the first matching opencoder process. Returns `Ok(None)` when
/// the kernel lacks `CONFIG_PROC_CHILDREN` so the caller falls back to `proc_table()`.
pub fn find_opencoder_fast(root_pid: i32) -> Result<Option<Option<OcProc>>, String> {
    if root_pid <= 0 {
        return Ok(Some(None));
    }
    let mut queue = Vec::with_capacity(8);
    queue.push(root_pid);
    let mut visited: Option<HashSet<i32>> = None;
    let mut head = 0usize;
    let mut saw_children_file = false;
    let mut level_children = Vec::new();

    while head < queue.len() {
        let pid = queue[head];
        head += 1;
        let Some((is_oc, num_threads)) = read_stat_summary(pid) else {
            continue;
        };
        if is_oc {
            if let Some(db) = find_db(pid)? {
                let cwd = cwd_of(pid);
                return Ok(Some(Some(OcProc { pid, db, cwd })));
            }
        }
        if push_children(
            pid,
            num_threads,
            pid == root_pid,
            &mut saw_children_file,
            &mut level_children,
        )
        .is_none()
        {
            return Ok(None);
        }
        for &child in &level_children {
            let is_new = if let Some(set) = visited.as_mut() {
                set.insert(child)
            } else if queue.len() >= 32 {
                let mut set: HashSet<i32> = queue.iter().copied().collect();
                let inserted = set.insert(child);
                visited = Some(set);
                inserted
            } else {
                !queue.contains(&child)
            };
            if is_new {
                queue.push(child);
            }
        }
    }
    Ok(Some(None))
}

/// Direct subtree BFS via `/proc/{pid}/task/*/children` (Linux 3.5+ with
/// `CONFIG_PROC_CHILDREN`). Returns `None` if the kernel does not expose
/// `children` files so the caller can fall back to `proc_table()`.
pub fn fast_descendants(root_pid: i32) -> Option<Vec<i32>> {
    if root_pid <= 0 {
        return Some(Vec::new());
    }
    let mut visited = HashSet::from([root_pid]);
    let mut out = vec![root_pid];
    let mut queue = VecDeque::from([root_pid]);
    let mut saw_children_file = false;
    let mut level_children = Vec::new();

    while let Some(pid) = queue.pop_front() {
        let task_dir = match std::fs::read_dir(format!("/proc/{pid}/task")) {
            Ok(d) => d,
            Err(_) => {
                // If the root itself has no /proc/<pid>/task, treat as dead/missing
                // rather than falling back to a full /proc scan.
                if pid == root_pid {
                    return Some(out);
                }
                continue;
            }
        };
        level_children.clear();
        for entry in task_dir.flatten() {
            let children_path = entry.path().join("children");
            match std::fs::read_to_string(&children_path) {
                Ok(text) => {
                    saw_children_file = true;
                    for tok in text.split_whitespace() {
                        if let Ok(child) = tok.parse::<i32>() {
                            if child > 0 {
                                level_children.push(child);
                            }
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    // Kernel lacks CONFIG_PROC_CHILDREN if even root's own task
                    // exists while `children` is missing.
                    if pid == root_pid && entry.path().exists() && !saw_children_file {
                        return None;
                    }
                }
                Err(_) => {}
            }
        }
        level_children.sort_unstable();
        for &child in &level_children {
            if visited.insert(child) {
                out.push(child);
                queue.push_back(child);
            }
        }
    }
    Some(out)
}

/// Every live process as one row, sorted by pid for deterministic BFS
/// order. Reads only `/proc/{pid}/stat` (single syscall pair per pid) to
/// extract both `(comm, ppid)`.
pub fn proc_table() -> Vec<ProcRow> {
    numeric_pids()
        .into_iter()
        .filter_map(|pid| {
            let line = stat_of(pid)?;
            let (comm, ppid) = parse_stat(&line)?;
            Some(ProcRow { pid, ppid, comm })
        })
        .collect()
}

/// Vnode paths of every live (non-deleted) fd whose filename is `opencoder.db`,
/// handed to the shared `pick_db` for the single-store rule.
pub fn find_db(pid: i32) -> Result<Option<PathBuf>, String> {
    let links: Vec<PathBuf> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter(|p| is_db_link(p))
        .collect();
    pick_db(links)
}

/// True when an fd link points to a live on-disk `opencoder.db`. Unlinked
/// files readlink with Linux's `" (deleted)"` suffix and cannot be opened by
/// path, so they are rejected here instead of failing `open_ro` or triggering
/// false multi-store conflicts.
fn is_db_link(target: &std::path::Path) -> bool {
    let s = target.to_string_lossy();
    if s.ends_with(" (deleted)") {
        return false;
    }
    target.file_name().and_then(|n| n.to_str()) == Some("opencoder.db")
}

/// Working directory of `pid` (empty PathBuf when unreadable).
pub fn cwd_of(pid: i32) -> PathBuf {
    std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default()
}

fn numeric_pids() -> Vec<i32> {
    let mut pids: Vec<i32> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|name| name.parse().ok())
        .collect();
    pids.sort_unstable();
    pids
}

fn stat_of(pid: i32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
}

/// Parse `(comm, ppid)` out of one `/proc/{pid}/stat` line in a single pass.
/// `comm` is enclosed by the FIRST `(` and LAST `)` (comm itself may contain
/// spaces and `)`), followed by `state ppid ...`.
fn parse_stat(stat_line: &str) -> Option<(String, i32)> {
    let lparen = stat_line.find('(')?;
    let rparen = stat_line.rfind(')')?;
    if rparen <= lparen + 1 {
        return None;
    }
    let comm = stat_line[lparen + 1..rparen].to_string();
    let tail = &stat_line[rparen + 1..];
    let mut fields = tail.split_whitespace();
    fields.next()?; // state
    let ppid = fields.next()?.parse().ok()?;
    Some((comm, ppid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_db_link_rejects_deleted_and_requires_exact_filename() {
        assert!(is_db_link(std::path::Path::new(
            "/home/u/.cache/opencoder/wd/opencoder.db"
        )));
        assert!(!is_db_link(std::path::Path::new(
            "/home/u/.cache/opencoder/wd/opencoder.db (deleted)"
        )));
        assert!(!is_db_link(std::path::Path::new(
            "/home/u/.cache/opencoder/wd/fake-opencoder.db"
        )));
        assert!(!is_db_link(std::path::Path::new("/x/opencoder.db-journal")));
        assert!(!is_db_link(std::path::Path::new("/x/other.db")));
    }

    #[test]
    fn parse_stat_handles_parens_in_comm() {
        // comm "some (name)" — only the last ')' closes the field
        let line = "12345 (some (name)) S 999 12345 12345 0 -1 4194560";
        assert_eq!(parse_stat(line), Some(("some (name)".into(), 999)));
    }

    #[test]
    fn parse_stat_normal_line() {
        let line = "42 (sleep) S 1 42 42 0 -1 11520";
        assert_eq!(parse_stat(line), Some(("sleep".into(), 1)));
    }

    #[test]
    fn parse_stat_summary_extracts_comm_and_num_threads() {
        let line = b"42 (opencoder-tui) S 1 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 6 0 12345\n";
        assert_eq!(parse_stat_summary(line), Some((true, 6)));
        let single = b"7 (bash) S 1 7 7 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 99\n";
        assert_eq!(parse_stat_summary(single), Some((false, 1)));
        let parens = b"9 (a (b) c) S 1 9 9 0 -1 0 0 0 0 0 0 0 0 0 20 0 3 0 1\n";
        assert_eq!(parse_stat_summary(parens), Some((false, 3)));
        let self_summary = read_stat_summary(std::process::id() as i32).expect("self stat");
        assert!(self_summary.1 >= 1, "num_threads >= 1: {self_summary:?}");
    }

    #[test]
    fn parse_stat_garbage() {
        assert_eq!(parse_stat(""), None);
        assert_eq!(parse_stat("no parens here"), None);
        assert_eq!(parse_stat(") S notanumber 1"), None);
        assert_eq!(parse_stat(") "), None);
        assert_eq!(parse_stat("42 () S 1"), None);
    }

    #[test]
    fn live_process_tree_walk() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        assert!(pid > 0);
        let tree = crate::procfs::descendants(pid);
        assert_eq!(tree.first(), Some(&pid), "root included: {tree:?}");
        // Verify our own process sees the spawned child in descendants.
        let me = std::process::id() as i32;
        let my_tree = crate::procfs::descendants(me);
        assert!(
            my_tree.contains(&pid),
            "spawned child {pid} must appear in descendants({me}): {my_tree:?}"
        );
        // sleep has no children and no opencoder.db fd
        assert_eq!(crate::procfs::find_opencoder(pid), Ok(None));
        let row = proc_table()
            .into_iter()
            .find(|row| row.pid == pid)
            .expect("own child in proc_table");
        assert_eq!(row.comm, "sleep");
        assert!(row.ppid > 0);
        let mut info = ipc_proto::PaneInfo {
            id: 1,
            name: None,
            kind: "local".into(),
            osc_title: String::new(),
            cols: 80,
            rows: 24,
            pid,
            alive: true,
            exit: None,
            window: 1,
        };
        assert_eq!(crate::procfs::pane_pid(&info), pid);
        info.pid = 0;
        assert_eq!(crate::procfs::pane_pid(&info), 0);
        let _ = child.kill();
        let _ = child.wait();
    }
}

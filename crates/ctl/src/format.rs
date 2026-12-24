//! Output shaping: wire structs -> exact bytes printed. Pure, so the CLI's
//! look is unit-testable without a socket.
//!
//! Uses a two-pass zero-intermediate-allocation formatter that computes column
//! widths directly from the input slice and writes into a single pre-sized
//! `String` while sanitizing terminal control characters (`\n`, `\r`, `\t`,
//! ESC, C0/C1 controls) in untrusted names/paths.

use std::collections::HashSet;
use std::path::Path;

use ipc_proto::{CaptureOut, PaneInfo, Response};
use serde::Serialize;

const HEADER: [&str; 8] = [
    "ID",
    "WIN",
    "NAME",
    "KIND",
    "COLSxROWS",
    "PID",
    "ALIVE",
    "EXIT",
];

const SPACES: &str = "                                                                ";

#[inline]
fn dec_len_u64(v: u64) -> usize {
    if v < 10 {
        1
    } else if v < 100 {
        2
    } else if v < 1_000 {
        3
    } else if v < 10_000 {
        4
    } else if v < 100_000 {
        5
    } else if v < 1_000_000 {
        6
    } else if v < 10_000_000 {
        7
    } else if v < 100_000_000 {
        8
    } else if v < 1_000_000_000 {
        9
    } else if v < 10_000_000_000 {
        10
    } else {
        let mut n = 11;
        let mut x = v / 10_000_000_000;
        while x >= 10 {
            x /= 10;
            n += 1;
        }
        n
    }
}

#[inline]
fn dec_len_i32(v: i32) -> usize {
    if v < 0 {
        1 + dec_len_u64(v.unsigned_abs() as u64)
    } else {
        dec_len_u64(v as u64)
    }
}

const DEC_DIGITS: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

#[inline]
fn push_spaces_bytes(out: &mut Vec<u8>, mut n: usize) {
    while n > 0 {
        let chunk = n.min(SPACES.len());
        out.extend_from_slice(&SPACES.as_bytes()[..chunk]);
        n -= chunk;
    }
}

#[inline]
fn write_u64_bytes(out: &mut Vec<u8>, mut v: u64) -> usize {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while v >= 100 {
        let rem = (v % 100) as usize * 2;
        v /= 100;
        i -= 2;
        buf[i] = DEC_DIGITS[rem];
        buf[i + 1] = DEC_DIGITS[rem + 1];
    }
    if v >= 10 {
        let rem = (v as usize) * 2;
        i -= 2;
        buf[i] = DEC_DIGITS[rem];
        buf[i + 1] = DEC_DIGITS[rem + 1];
    } else {
        i -= 1;
        buf[i] = b'0' + (v as u8);
    }
    let slice = &buf[i..];
    out.extend_from_slice(slice);
    slice.len()
}

#[inline]
fn write_i32_bytes(out: &mut Vec<u8>, v: i32) -> usize {
    if v < 0 {
        out.push(b'-');
        1 + write_u64_bytes(out, v.unsigned_abs() as u64)
    } else {
        write_u64_bytes(out, v as u64)
    }
}

#[inline]
fn is_clean_ascii(s: &str) -> bool {
    s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

#[inline]
fn scan_cell_width(s: &str, all_clean_ascii: &mut bool) -> usize {
    if is_clean_ascii(s) {
        s.len()
    } else {
        *all_clean_ascii = false;
        s.chars().count()
    }
}

#[inline]
fn push_sanitized_bytes(out: &mut Vec<u8>, s: &str) -> usize {
    if is_clean_ascii(s) {
        out.extend_from_slice(s.as_bytes());
        return s.len();
    }
    let mut count = 0usize;
    let mut utf8 = [0u8; 4];
    for ch in s.chars() {
        if ch.is_control() {
            out.push(b' ');
        } else {
            out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
        }
        count += 1;
    }
    count
}

#[inline]
fn write_padded_clean_ascii(out: &mut Vec<u8>, s: &str, width: usize, last: bool) {
    out.extend_from_slice(s.as_bytes());
    if !last {
        push_spaces_bytes(out, width.saturating_sub(s.len()) + 1);
    }
}

#[inline]
fn write_padded_str(out: &mut Vec<u8>, s: &str, width: usize, last: bool, clean_ascii: bool) {
    if clean_ascii {
        write_padded_clean_ascii(out, s, width, last);
    } else {
        let len = push_sanitized_bytes(out, s);
        if !last {
            push_spaces_bytes(out, width.saturating_sub(len) + 1);
        }
    }
}

#[inline]
fn write_padded_u64(out: &mut Vec<u8>, v: u64, width: usize, last: bool) {
    let len = write_u64_bytes(out, v);
    if !last {
        push_spaces_bytes(out, width.saturating_sub(len) + 1);
    }
}

#[inline]
fn write_padded_i32(out: &mut Vec<u8>, v: i32, width: usize, last: bool) {
    let len = write_i32_bytes(out, v);
    if !last {
        push_spaces_bytes(out, width.saturating_sub(len) + 1);
    }
}

pub fn pane_table(panes: &[PaneInfo]) -> String {
    let mut widths: [usize; 8] = std::array::from_fn(|i| HEADER[i].len());
    let mut all_clean_ascii = true;
    for p in panes {
        widths[0] = widths[0].max(dec_len_u64(p.id));
        widths[1] = widths[1].max(dec_len_u64(p.window));
        widths[2] = widths[2].max(
            p.name
                .as_deref()
                .map_or(1, |s| scan_cell_width(s, &mut all_clean_ascii)),
        );
        widths[3] = widths[3].max(scan_cell_width(&p.kind, &mut all_clean_ascii));
        widths[4] = widths[4].max(dec_len_u64(p.cols as u64) + 1 + dec_len_u64(p.rows as u64));
        widths[5] = widths[5].max(dec_len_i32(p.pid));
        widths[6] = widths[6].max(if p.alive { 3 } else { 2 });
        widths[7] = widths[7].max(p.exit.map_or(1, dec_len_i32));
    }

    let row_cap: usize = widths.iter().sum::<usize>() + widths.len() + 8;
    let mut out = Vec::with_capacity(row_cap.saturating_mul(panes.len() + 1));

    for (c, &h) in HEADER.iter().enumerate() {
        write_padded_clean_ascii(&mut out, h, widths[c], c + 1 == HEADER.len());
    }
    out.push(b'\n');

    for p in panes {
        write_padded_u64(&mut out, p.id, widths[0], false);
        write_padded_u64(&mut out, p.window, widths[1], false);
        write_padded_str(
            &mut out,
            p.name.as_deref().unwrap_or("-"),
            widths[2],
            false,
            all_clean_ascii,
        );
        write_padded_str(&mut out, &p.kind, widths[3], false, all_clean_ascii);
        let cw = write_u64_bytes(&mut out, p.cols as u64);
        out.push(b'x');
        let rw = write_u64_bytes(&mut out, p.rows as u64);
        push_spaces_bytes(&mut out, widths[4].saturating_sub(cw + 1 + rw) + 1);
        write_padded_i32(&mut out, p.pid, widths[5], false);
        write_padded_clean_ascii(
            &mut out,
            if p.alive { "yes" } else { "no" },
            widths[6],
            false,
        );
        match p.exit {
            Some(code) => {
                let _ = write_i32_bytes(&mut out, code);
            }
            None => out.push(b'-'),
        }
        out.push(b'\n');
    }
    // SAFETY: every byte appended came from valid UTF-8 strings or ASCII bytes.
    unsafe { String::from_utf8_unchecked(out) }
}

pub fn pane_json(panes: &[PaneInfo]) -> String {
    serde_json::to_string_pretty(panes).unwrap_or_else(|_| "[]".into())
}

/// One `instances` row: a discovered control socket plus what a live
/// `List` probe reported. Field order fixes the `--json` object order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceRow {
    pub socket: String,
    pub panes: usize,
    /// Distinct pane window ids (0 = unknown, excluded).
    pub windows: usize,
    /// Pid from an `ipc-<pid>.sock` name; None for the primary socket.
    pub pid: Option<u32>,
    pub alive: bool,
}

/// `ipc-<pid>.sock` -> `Some(pid)`; the primary `ipc.sock` and anything
/// unparseable -> `None` (rendered `-` / JSON null).
pub fn pid_from_socket(path: &Path) -> Option<u32> {
    let mid = path
        .file_name()?
        .to_str()?
        .strip_prefix("ipc-")?
        .strip_suffix(".sock")?;
    if !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_digit()) {
        mid.parse().ok()
    } else {
        None
    }
}

/// Build one row from a discovered path and its probe answer (`None` =
/// dead socket: panes/windows read as 0).
pub fn instance_row(path: &Path, answer: Option<&Response>) -> InstanceRow {
    let (panes, windows) = match answer {
        Some(Response::List { panes }) => (
            panes.len(),
            panes
                .iter()
                .map(|p| p.window)
                .filter(|w| *w != 0)
                .collect::<HashSet<_>>()
                .len(),
        ),
        _ => (0, 0),
    };
    InstanceRow {
        socket: path.display().to_string(),
        panes,
        windows,
        pid: pid_from_socket(path),
        alive: answer.is_some(),
    }
}

const INSTANCE_HEADER: [&str; 5] = ["SOCKET", "PANES", "WINDOWS", "PID", "ALIVE"];

pub fn instances_table(rows: &[InstanceRow]) -> String {
    let mut widths: [usize; 5] = std::array::from_fn(|i| INSTANCE_HEADER[i].len());
    let mut all_clean_ascii = true;
    for r in rows {
        widths[0] = widths[0].max(scan_cell_width(&r.socket, &mut all_clean_ascii));
        widths[1] = widths[1].max(dec_len_u64(r.panes as u64));
        widths[2] = widths[2].max(dec_len_u64(r.windows as u64));
        widths[3] = widths[3].max(r.pid.map_or(1, |p| dec_len_u64(p as u64)));
        widths[4] = widths[4].max(if r.alive { 3 } else { 2 });
    }

    let row_cap: usize = widths.iter().sum::<usize>() + widths.len() + 8;
    let mut out = Vec::with_capacity(row_cap.saturating_mul(rows.len() + 1));

    for (c, &h) in INSTANCE_HEADER.iter().enumerate() {
        write_padded_clean_ascii(&mut out, h, widths[c], c + 1 == INSTANCE_HEADER.len());
    }
    out.push(b'\n');

    for r in rows {
        write_padded_str(&mut out, &r.socket, widths[0], false, all_clean_ascii);
        write_padded_u64(&mut out, r.panes as u64, widths[1], false);
        write_padded_u64(&mut out, r.windows as u64, widths[2], false);
        match r.pid {
            Some(pid) => write_padded_u64(&mut out, pid as u64, widths[3], false),
            None => write_padded_clean_ascii(&mut out, "-", widths[3], false),
        }
        out.extend_from_slice(if r.alive { b"yes\n" } else { b"no\n" });
    }
    // SAFETY: every byte appended came from valid UTF-8 strings or ASCII bytes.
    unsafe { String::from_utf8_unchecked(out) }
}

pub fn instances_json(rows: &[InstanceRow]) -> String {
    serde_json::to_string_pretty(rows).unwrap_or_else(|_| "[]".into())
}

/// Screen text exactly as captured, guaranteed newline-terminated so shell
/// prompts start on a fresh line.
pub fn capture_text(out: &CaptureOut) -> String {
    let mut t = out.text.clone();
    if !t.ends_with('\n') {
        t.push('\n');
    }
    t
}

pub fn capture_json(out: &CaptureOut) -> String {
    serde_json::to_string_pretty(out).unwrap_or_else(|_| "{}".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> PaneInfo {
        PaneInfo {
            id: 7,
            name: Some("agent-one".into()),
            kind: "local".into(),
            osc_title: "zsh".into(),
            cols: 120,
            rows: 40,
            pid: 4242,
            alive: true,
            exit: None,
            window: 2,
        }
    }

    #[test]
    fn table_header_and_columns() {
        let table = pane_table(&[pane()]);
        let mut lines = table.lines();
        let header = lines.next().unwrap();
        assert_eq!(header, "ID WIN NAME      KIND  COLSxROWS PID  ALIVE EXIT");
        let row = lines.next().unwrap();
        assert_eq!(row, "7  2   agent-one local 120x40    4242 yes   -");
        assert!(lines.next().is_none());
    }

    #[test]
    fn table_defaults_for_missing_fields() {
        let mut p = pane();
        p.name = None;
        p.alive = false;
        p.exit = Some(127);
        let out = pane_table(&[p]);
        assert!(out.contains(" - "), "name dash: {out}");
        assert!(out.contains("no    127"), "alive/exit: {out}");
    }

    #[test]
    fn table_sanitizes_control_characters() {
        let mut p = pane();
        p.name = Some("a\nb\x1bc".into());
        let out = pane_table(&[p]);
        assert_eq!(
            out.lines().count(),
            2,
            "newlines must not forge rows: {out:?}"
        );
        assert!(!out.contains('\x1b'), "ESC must be sanitized: {out:?}");
    }

    #[test]
    fn table_widths_count_chars_not_bytes() {
        let mut cjk = pane();
        cjk.name = Some("汉字测试".into());
        let table = pane_table(&[pane(), cjk]);
        let mut lines = table.lines();
        let _header = lines.next().unwrap();
        let ascii_row = lines.next().unwrap();
        let cjk_row = lines.next().unwrap();
        let kind_at = |s: &str| {
            s.match_indices("local")
                .next()
                .map(|(i, _)| s[..i].chars().count())
        };
        assert_eq!(kind_at(ascii_row), kind_at(cjk_row));
        assert!(cjk_row.contains("汉字测试      local"), "{cjk_row}");
    }

    #[test]
    fn json_and_capture() {
        let j = pane_json(&[pane()]);
        assert!(j.contains("\"name\": \"agent-one\""), "{j}");
        let mut cap = CaptureOut {
            text: "screen".into(),
            cols: 10,
            rows: 2,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: true,
            exit: None,
        };
        assert_eq!(capture_text(&cap), "screen\n");
        cap.text = "already\n".into();
        assert_eq!(capture_text(&cap), "already\n");
        let cj = capture_json(&cap);
        assert!(cj.contains("\"cols\": 10"), "{cj}");
    }

    #[test]
    fn pid_from_socket_names() {
        let p = |n: &str| pid_from_socket(Path::new("/run/x").join(n).as_path());
        assert_eq!(p("ipc-4242.sock"), Some(4242));
        assert_eq!(p("ipc.sock"), None, "primary has no pid");
        assert_eq!(p("ipcfoo.sock"), None, "not ipc-<pid> shaped");
        assert_eq!(p("ipc-abc.sock"), None, "non-numeric middle");
        assert_eq!(p("ipc-.sock"), None, "empty middle");
    }

    #[test]
    fn instance_row_counts_panes_and_windows() {
        let live = Response::List {
            panes: vec![pane(), pane(), {
                let mut other = pane();
                other.id = 9;
                other.window = 3;
                other
            }],
        };
        let row = instance_row(
            Path::new("/run/user/1000/terminator-rust/ipc-4242.sock"),
            Some(&live),
        );
        assert_eq!(row.pid, Some(4242));
        assert_eq!(row.panes, 3);
        assert_eq!(row.windows, 2, "windows 2 and 3, distinct");
        assert!(row.alive);

        let mut stale = pane();
        stale.window = 0;
        let zero = Response::List { panes: vec![stale] };
        let row = instance_row(Path::new("/run/x/ipc.sock"), Some(&zero));
        assert_eq!(row.windows, 0);
        let dead = instance_row(Path::new("/run/x/ipc-7.sock"), None);
        assert_eq!(
            dead,
            InstanceRow {
                socket: "/run/x/ipc-7.sock".into(),
                panes: 0,
                windows: 0,
                pid: Some(7),
                alive: false,
            }
        );
    }

    #[test]
    fn instances_table_and_json_shapes() {
        let rows = [
            InstanceRow {
                socket: "/run/user/1000/terminator-rust/ipc-4242.sock".into(),
                panes: 3,
                windows: 2,
                pid: Some(4242),
                alive: true,
            },
            InstanceRow {
                socket: "/run/user/1000/terminator-rust/ipc.sock".into(),
                panes: 0,
                windows: 0,
                pid: None,
                alive: false,
            },
        ];
        let table = instances_table(&rows);
        let mut lines = table.lines();
        let header = lines.next().unwrap();
        assert_eq!(
            header,
            "SOCKET                                       PANES WINDOWS PID  ALIVE"
        );
        let live = lines.next().unwrap();
        assert_eq!(
            live,
            "/run/user/1000/terminator-rust/ipc-4242.sock 3     2       4242 yes"
        );
        let dead = lines.next().unwrap();
        assert_eq!(
            dead,
            "/run/user/1000/terminator-rust/ipc.sock      0     0       -    no"
        );
        assert!(lines.next().is_none());

        let j = instances_json(&rows);
        assert!(j.contains("\"socket\""), "{j}");
        assert!(j.contains("\"pid\": 4242"), "{j}");
        assert!(j.contains("\"pid\": null"), "{j}");
        assert!(j.contains("\"windows\": 2"), "{j}");
        assert_eq!(instances_json(&[]), "[]");
    }
}

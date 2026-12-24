use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::collections::VecDeque;

/// Socket commands: A attaches, Q queries, I carries input, R resizes.
pub const ATTACH: u8 = b'A';
pub const QUERY: u8 = b'Q';
pub const INPUT: u8 = b'I';
pub const RESIZE: u8 = b'R';
pub const MAX_INPUT: usize = 8192;
pub const HISTORY_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct Summary {
    pub name: String,
    pub title: String,
    pub cwd: String,
    pub attached: bool,
}

pub fn resize_packet(cols: u16, rows: u16) -> [u8; 5] {
    let [ch, cl] = cols.to_be_bytes();
    let [rh, rl] = rows.to_be_bytes();
    [RESIZE, ch, cl, rh, rl]
}

#[cfg(test)]
pub fn push_history(history: &mut VecDeque<u8>, bytes: &[u8]) {
    if bytes.len() >= HISTORY_LIMIT {
        history.clear();
        history.extend(&bytes[bytes.len() - HISTORY_LIMIT..]);
        return;
    }
    if let Some(excess) = (history.len() + bytes.len()).checked_sub(HISTORY_LIMIT) {
        if excess > 0 {
            history.drain(..excess);
        }
    }
    history.extend(bytes);
}

pub fn list_line(s: &Summary) -> String {
    let state = if s.attached { "attached" } else { "detached" };
    let title = s.title.replace(['\n', '\r', '\t'], " ");
    let cwd = s.cwd.replace(['\n', '\r', '\t'], " ");
    let cwd = if cwd.chars().count() > 36 {
        format!(
            "…{}",
            cwd.chars()
                .rev()
                .take(35)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )
    } else {
        cwd
    };
    format!("{:<24} {:<10} {:<36} {}", s.name, state, cwd, title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_exposes_purpose_and_state() {
        let s = Summary {
            name: "build".into(),
            title: "release build".into(),
            cwd: "/work/app".into(),
            attached: false,
        };
        let line = list_line(&s);
        assert!(line.contains("build") && line.contains("detached"));
        assert!(line.contains("/work/app") && line.contains("release build"));
    }

    #[test]
    fn push_history_evicts_oldest_in_bulk() {
        let mut h = VecDeque::new();
        push_history(&mut h, b"hello");
        assert_eq!(h.iter().copied().collect::<Vec<_>>(), b"hello");

        let big = vec![b'a'; HISTORY_LIMIT];
        push_history(&mut h, &big);
        assert_eq!(h.len(), HISTORY_LIMIT);
        push_history(&mut h, b"TAIL");
        assert_eq!(h.len(), HISTORY_LIMIT);
        let tail: Vec<u8> = h.iter().skip(HISTORY_LIMIT - 5).copied().collect();
        assert_eq!(tail, b"aTAIL");

        let mut oversize = vec![b'x'; HISTORY_LIMIT + 10];
        oversize[HISTORY_LIMIT + 6..].copy_from_slice(b"END!");
        push_history(&mut h, &oversize);
        assert_eq!(h.len(), HISTORY_LIMIT);
        let tail2: Vec<u8> = h.iter().skip(HISTORY_LIMIT - 4).copied().collect();
        assert_eq!(tail2, b"END!");
    }
}

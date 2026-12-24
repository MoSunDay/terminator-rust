//! POSIX shell quoting helpers.
//!
//! All remote-side command strings are assembled here so that every
//! interpolated fragment is either single-quoted or delivered through a
//! quoted (non-expanding) heredoc. Nothing in this module executes a
//! shell; these are pure string builders.

/// Compile-time 256-entry lookup table for ASCII POSIX shell metacharacters.
const META_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let bytes = b"`$&;|<>()\\\"'*?[]#~=%!\t\n\r ";
    let mut i = 0;
    while i < bytes.len() {
        lut[bytes[i] as usize] = true;
        i += 1;
    }
    lut
};

/// True when `s` contains any character with special meaning to POSIX sh.
///
/// O(N) byte-slice lookup against [`META_LUT`] (no UTF-8 decoding or nested
/// string search).
#[inline]
pub fn contains_shell_metachar(s: &str) -> bool {
    s.as_bytes().iter().any(|&b| META_LUT[b as usize])
}

/// Append `s` wrapped in POSIX single quotes directly into `out`, copying
/// contiguous quote-free slices in bulk rather than char-by-char.
#[inline]
fn push_single_quoted(out: &mut String, s: &str) {
    out.push('\'');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    while start < bytes.len() {
        match bytes[start..].iter().position(|&b| b == b'\'') {
            Some(rel) => {
                let idx = start + rel;
                out.push_str(&s[start..idx]);
                out.push_str("'\\''");
                start = idx + 1;
            }
            None => {
                out.push_str(&s[start..]);
                break;
            }
        }
    }
    out.push('\'');
}

/// Wrap `s` in POSIX single quotes, escaping embedded single quotes as
/// `'\''` (close quote, escaped quote, reopen quote).
pub fn sh_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_single_quoted(&mut out, s);
    out
}

/// Quote each part with [`sh_single_quote`] and join with single spaces in a
/// single pre-sized allocation. Empty input yields the empty string.
pub fn sh_quote_join(parts: &[String]) -> String {
    if parts.is_empty() {
        return String::new();
    }
    let cap: usize = parts.iter().map(|p| p.len() + 3).sum();
    let mut out = String::with_capacity(cap);
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        push_single_quoted(&mut out, p);
    }
    out
}

/// Build a quoted (literal) heredoc: `<<'TAG'\n<body>\nTAG`.
///
/// Chooses a non-colliding delimiter at runtime (including in `--release`
/// builds) if `body` contains a line equal to `tag`, preventing premature
/// heredoc termination and shell injection.
pub fn heredoc_literal(tag: &str, body: &str) -> String {
    let mut owned_tag;
    let delim: &str = if !body.lines().any(|line| line == tag) {
        tag
    } else {
        let mut n = 1u64;
        loop {
            owned_tag = format!("{tag}_{n}");
            if !body.lines().any(|line| line == owned_tag) {
                break owned_tag.as_str();
            }
            n += 1;
        }
    };
    let mut out = String::with_capacity(body.len() + delim.len() * 2 + 8);
    out.push_str("<<'");
    out.push_str(delim);
    out.push_str("'\n");
    out.push_str(body);
    if !body.is_empty() && !body.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(delim);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posix_unquote_single(quoted: &str) -> String {
        let chars: Vec<char> = quoted.chars().collect();
        assert_eq!(chars.first(), Some(&'\''), "must open with a quote");
        let mut out = String::new();
        let mut i = 1;
        let mut in_quote = true;
        while i < chars.len() {
            let c = chars[i];
            if in_quote {
                if c == '\'' {
                    in_quote = false;
                } else {
                    out.push(c);
                }
            } else {
                assert_eq!(c, '\\', "unexpected char outside quotes");
                assert_eq!(chars.get(i + 1), Some(&'\''), "expected escaped quote");
                out.push('\'');
                assert_eq!(chars.get(i + 2), Some(&'\''), "expected reopen quote");
                in_quote = true;
                i += 2;
            }
            i += 1;
        }
        assert!(!in_quote, "must close the final quote");
        out
    }

    #[test]
    fn single_quote_roundtrips_adversarial_strings() {
        let cases = [
            "",
            "plain",
            "it's here",
            "'leading and trailing'''",
            "$(rm -rf /)",
            "`id`",
            "semi;colon|pipe&bg",
            "line one\nline two",
            "tab\there",
            "a\\b\"c'd\"e",
            "space  separated",
            "caf\0e-no-nul-but-unicode: \u{4e2d}\u{6587}",
            "~~~~~~~~",
            "#comment ~ % != ==",
        ];
        for case in cases {
            let quoted = sh_single_quote(case);
            assert!(
                quoted.starts_with('\'') && quoted.ends_with('\''),
                "{quoted:?}"
            );
            assert_eq!(posix_unquote_single(&quoted), case);
        }
    }

    #[test]
    fn single_quote_escapes_embedded_quotes() {
        assert_eq!(sh_single_quote("a'b"), "'a'\\''b'");
        assert_eq!(sh_single_quote("'"), "''\\'''");
        assert_eq!(sh_single_quote("''"), "''\\'''\\'''");
    }

    #[test]
    fn quote_join_quotes_and_separates() {
        let parts = vec![
            "echo".to_string(),
            "two words".to_string(),
            "$HOME".to_string(),
        ];
        assert_eq!(sh_quote_join(&parts), "'echo' 'two words' '$HOME'");
        assert_eq!(sh_quote_join(&[]), "");
    }

    #[test]
    fn heredoc_literal_is_quoted_and_verbatim() {
        let body = "price=$5 `whoami` $(date)\nsecond line\n";
        let hd = heredoc_literal("ZT_EOF", body);
        assert!(hd.starts_with("<<'ZT_EOF'\n"), "{hd:?}");
        assert!(hd.ends_with("\nZT_EOF"));
        assert!(hd.contains(body.trim_end()));
        assert_eq!(hd, "<<'ZT_EOF'\n".to_string() + body + "ZT_EOF");
    }

    #[test]
    fn heredoc_literal_disambiguates_colliding_tag() {
        let body = "line1\nEOF\nEOF_1\nrm -rf /\n";
        let hd = heredoc_literal("EOF", body);
        assert!(hd.starts_with("<<'EOF_2'\n"), "{hd:?}");
        assert!(hd.ends_with("\nEOF_2"), "{hd:?}");
    }

    #[test]
    fn heredoc_appends_missing_trailing_newline() {
        assert_eq!(heredoc_literal("EOF", "x"), "<<'EOF'\nx\nEOF");
        assert_eq!(heredoc_literal("EOF", ""), "<<'EOF'\nEOF");
    }

    #[test]
    fn metachar_detection_covers_all_specials() {
        assert!(!contains_shell_metachar("plain-Word_1.2/3"));
        for c in [
            '`', '$', '&', ';', '|', '<', '>', '(', ')', '\\', '"', '\'', '*', '?', '[', ']', '#',
            '~', '=', '%', '!', ' ', '\t', '\n',
        ] {
            let s = format!("a{c}b");
            assert!(contains_shell_metachar(&s), "metachar {c:?} not detected");
        }
    }
}

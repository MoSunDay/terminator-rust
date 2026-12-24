//! `oc-links.json`: pane-name -> pinned (db, session) sidecar persisted next
//! to the app's state.json. Keyed by pane manual title because pane ids are
//! re-allocated per app run; names are the stable addressing key.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

const MAX_SIDECAR_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Absolute path of the opencoder per-workdir store.
    pub db: String,
    /// Pinned session id; None = resolve to the store's latest at use time.
    pub session: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Links {
    pub links: BTreeMap<String, Link>,
}

/// Sidecar path: `~/.terminator-rust/oc-links.json` (same base the app
/// uses for state.json). A legacy
/// `$XDG_CONFIG_HOME|$HOME/.config`/terminator-rust/oc-links.json is
/// migrated forward (best-effort) on first use.
pub fn sidecar_path() -> PathBuf {
    paths::migrate_legacy("oc-links.json")
}

/// Load the sidecar; a missing file is an empty map, a corrupt one is an
/// error (names are addressing keys -- silently wiping them is worse).
/// Enforces a hard 1 MiB read cap via `Read::take` (safe even for FIFOs/pipes
/// where `metadata().len()` reports 0).
pub fn load(path: &std::path::Path) -> Result<Links> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Links::default()),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let mut raw = Vec::new();
    file.take(MAX_SIDECAR_BYTES + 1)
        .read_to_end(&mut raw)
        .with_context(|| format!("read {}", path.display()))?;
    if raw.len() as u64 > MAX_SIDECAR_BYTES {
        return Err(anyhow!(
            "{} exceeds 1 MiB limit ({} bytes read)",
            path.display(),
            raw.len()
        ));
    }
    let text = String::from_utf8(raw).with_context(|| format!("utf8 {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

/// Load, set one pane's link and save atomically (tmp + rename).
pub fn set(path: &std::path::Path, pane: &str, link: Link) -> Result<()> {
    let mut all = load(path)?;
    all.links.insert(pane.to_string(), link);
    save(path, &all)
}

/// Load and drop one pane's link (no error when absent).
#[cfg(test)]
pub fn remove(path: &std::path::Path, pane: &str) -> Result<()> {
    remove_keys(path, &[pane])
}

/// Load and drop all matching keys in a single atomic save (no-op when none exist).
pub fn remove_keys(path: &std::path::Path, keys: &[&str]) -> Result<()> {
    let mut all = load(path)?;
    let mut removed = false;
    for &key in keys {
        if all.links.remove(key).is_some() {
            removed = true;
        }
    }
    if removed {
        save(path, &all)?;
    }
    Ok(())
}

fn save(path: &std::path::Path, links: &Links) -> Result<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).with_context(|| format!("mkdir {}", dir.display()))?;
        }
    }
    // Unique tmp suffix: the pid separates concurrent `oc link` PROCESSES,
    // the in-process counter separates writers within one process -- a
    // shared tmp path interleaves writes into a torn json, and every later
    // oc command then errors until the file is deleted by hand.
    let tmp = path.with_extension(format!("json.{}.tmp", tmp_suffix()));
    let text = serde_json::to_string_pretty(links).context("serialize links")?;
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("write {}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("install {}", path.display()));
    }
    Ok(())
}

/// pid + per-call counter: unique across processes and threads alike.
fn tmp_suffix() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}.{seq}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("oc-links-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn missing_file_is_empty_and_roundtrip_works() {
        let p = tmp("roundtrip");
        assert_eq!(load(&p).unwrap(), Links::default());
        set(
            &p,
            "agent1",
            Link {
                db: "/x/opencoder.db".into(),
                session: Some("01M".into()),
            },
        )
        .unwrap();
        set(
            &p,
            "agent2",
            Link {
                db: "/y/opencoder.db".into(),
                session: None,
            },
        )
        .unwrap();
        let all = load(&p).unwrap();
        assert_eq!(all.links.len(), 2);
        assert_eq!(all.links["agent1"].session.as_deref(), Some("01M"));
        remove(&p, "agent1").unwrap();
        assert!(!load(&p).unwrap().links.contains_key("agent1"));
        remove(&p, "ghost").unwrap(); // absent is fine
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn corrupt_file_is_an_error() {
        let p = tmp("corrupt");
        std::fs::write(&p, "{not json").unwrap();
        assert!(load(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn oversized_file_is_rejected() {
        let p = tmp("oversize");
        std::fs::write(&p, "x".repeat(1024 * 1024 + 1)).unwrap();
        assert!(load(&p).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn concurrent_writes_never_leave_a_torn_file() {
        // Per-pid tmp names: two writers race read-modify-write (last
        // rename wins) but the installed file is always a whole json doc.
        let p = tmp("concurrent");
        let handles: Vec<_> = (0..2)
            .map(|t| {
                let path = p.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        set(
                            &path,
                            &format!("p{t}-{i}"),
                            Link {
                                db: "/x/opencoder.db".into(),
                                session: None,
                            },
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let all = load(&p).unwrap(); // parse succeeds = never torn
        assert!(!all.links.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn rename_failure_cleans_up_tmp_file() {
        let dir = std::env::temp_dir().join(format!("oc-links-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("target.json")).unwrap();
        let res = save(&dir.join("target.json"), &Links::default());
        assert!(res.is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

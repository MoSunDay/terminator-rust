//! `terminator-ctl oc ...`: submit prompts straight into an OpenCoder
//! per-workdir store so the OpenCoder TUI (the sole runner) claims them at
//! its turn (steer) / idle (queue) boundaries. Discovery: pane pid ->
//! /proc descendants -> opencoder process -> fd table -> opencoder.db.
//! Pane-name -> (db, session) pins live in `sidecar`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use ipc_proto::{PaneInfo, PaneSelector, Request, Response};

use crate::sidecar::{self, Link};
use crate::{procfs, uds};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Oc {
    Link {
        pane: String,
        session: Option<String>,
    },
    Submit {
        pane: String,
        text: String,
        delivery: String,
        wait: u64,
    },
    Status {
        pane: String,
    },
    Sessions {
        pane: String,
    },
    Unlink {
        pane: String,
    },
}

pub fn usage() -> &'static str {
    "oc link <pane> [--session ID]        pin pane -> opencoder db (+session)
oc unlink <pane>                       forget a pin
oc submit <pane> <text> [--delivery steer|queue] [--wait SECS]
oc status <pane>                       pending inputs + consumption receipts
oc sessions <pane>                     sessions in the pane's store"
}

/// Pure argv parsing for `oc` (everything after the `oc` token).
pub fn parse_oc(rest: &[String]) -> Result<Oc, String> {
    let sub = rest.first().ok_or_else(|| usage().to_string())?.as_str();
    let rest = &rest[1..];
    let mut positional: Vec<&String> = Vec::new();
    let mut session: Option<String> = None;
    let mut delivery: Option<String> = None;
    let mut wait: Option<u64> = None;
    let mut i = 0;
    let mut end_of_flags = false;
    while i < rest.len() {
        let a = rest[i].as_str();
        if end_of_flags {
            positional.push(&rest[i]);
            i += 1;
            continue;
        }
        match a {
            "--" => end_of_flags = true,
            "--session" => session = Some(flag_value(rest, &mut i, a)?.to_string()),
            "--delivery" => {
                let d = flag_value(rest, &mut i, a)?.to_string();
                if d != "steer" && d != "queue" {
                    return Err(format!("--delivery must be steer or queue, got '{d}'"));
                }
                delivery = Some(d);
            }
            "--wait" => {
                let w = flag_value(rest, &mut i, a)?
                    .parse()
                    .map_err(|_| "--wait must be seconds".to_string())?;
                wait = Some(w);
            }
            _ if a.starts_with("--") => return Err(format!("unknown flag '{a}'")),
            _ => positional.push(&rest[i]),
        }
        i += 1;
    }
    let reject_extra = |max: usize| -> Result<(), String> {
        if let Some(extra) = positional.get(max) {
            return Err(format!(
                "unexpected extra argument '{extra}' for 'oc {sub}' (quote multi-word text)"
            ));
        }
        Ok(())
    };
    let pane = positional.first().map(|s| s.to_string());
    let need = |name: &str| -> Result<String, String> {
        pane.clone()
            .ok_or_else(|| format!("missing <pane> for 'oc {name}'"))
    };
    match sub {
        "link" => {
            if delivery.is_some() || wait.is_some() {
                return Err("--delivery/--wait are only valid for 'oc submit'".to_string());
            }
            reject_extra(1)?;
            Ok(Oc::Link {
                pane: need("link")?,
                session,
            })
        }
        "unlink" => {
            if session.is_some() || delivery.is_some() || wait.is_some() {
                return Err("'oc unlink' does not accept flags".to_string());
            }
            reject_extra(1)?;
            Ok(Oc::Unlink {
                pane: need("unlink")?,
            })
        }
        "submit" => {
            if session.is_some() {
                return Err("--session is only valid for 'oc link'".to_string());
            }
            reject_extra(2)?;
            let text = positional
                .get(1)
                .map(|s| s.to_string())
                .ok_or_else(|| "missing <text> for 'oc submit'".to_string())?;
            Ok(Oc::Submit {
                pane: need("submit")?,
                text,
                delivery: delivery.unwrap_or_else(|| "steer".to_string()),
                wait: wait.unwrap_or(0),
            })
        }
        "status" => {
            if session.is_some() || delivery.is_some() || wait.is_some() {
                return Err("'oc status' does not accept flags".to_string());
            }
            reject_extra(1)?;
            Ok(Oc::Status {
                pane: need("status")?,
            })
        }
        "sessions" => {
            if session.is_some() || delivery.is_some() || wait.is_some() {
                return Err("'oc sessions' does not accept flags".to_string());
            }
            reject_extra(1)?;
            Ok(Oc::Sessions {
                pane: need("sessions")?,
            })
        }
        "-h" | "--help" => Err(usage().to_string()),
        other => Err(format!("unknown oc subcommand '{other}'")),
    }
}

/// Value of `rest[*i + 1]`, advancing `*i` past it (the loop's own `i += 1`
/// then lands on the next flag/positional).
fn flag_value<'a>(rest: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    let v = rest
        .get(*i + 1)
        .map(|v| v.as_str())
        .ok_or_else(|| format!("{flag} needs a value"))?;
    *i += 1;
    Ok(v)
}

pub fn dispatch_oc(rest: &[String], socket: Option<&str>) -> Result<()> {
    match parse_oc(rest).map_err(|e| anyhow!("{e}"))? {
        Oc::Link { pane, session } => cmd_link(&pane, session.as_deref(), socket),
        Oc::Unlink { pane } => cmd_unlink(&pane, socket),
        Oc::Submit {
            pane,
            text,
            delivery,
            wait,
        } => cmd_submit(&pane, &text, &delivery, wait, socket),
        Oc::Status { pane } => cmd_status(&pane, socket),
        Oc::Sessions { pane } => cmd_sessions(&pane, socket),
    }
}

/// Pane address from the CLI -> live PaneInfo via the app.
fn pane_info(selector: &PaneSelector, socket: Option<&str>) -> Result<PaneInfo> {
    let panes = match uds::request_flagged(socket, &Request::List, TIMEOUT)? {
        Response::List { panes } => panes,
        other => return Err(anyhow!("unexpected response: {other:?}")),
    };
    panes
        .into_iter()
        .find(|p| match selector {
            PaneSelector::Name(n) => p.name.as_deref() == Some(n.as_str()),
            PaneSelector::Id(id) => p.id == *id,
        })
        .ok_or_else(|| anyhow!("no pane matching {selector:?} (named panes: double-click a title)"))
}

/// Canonical sidecar key for a pane: its stable manual name when present,
/// else its canonical decimal pane id (so `"03"` and `"3"` share one key).
fn canonical_pane_key(info: &PaneInfo) -> String {
    info.name.clone().unwrap_or_else(|| info.id.to_string())
}

/// Resolve only the db path (plus optional pinned session id) without requiring
/// any session row to exist — lets `oc sessions` inspect empty stores or stores
/// whose previously pinned session was deleted.
fn resolve_db(pane: &str, info: &PaneInfo) -> Result<(PathBuf, Option<String>)> {
    let side = sidecar::load(&sidecar::sidecar_path())?;
    let id_key = info.id.to_string();
    let link = side
        .links
        .get(pane)
        .or_else(|| info.name.as_deref().and_then(|n| side.links.get(n)))
        .or_else(|| side.links.get(&id_key));
    if let Some(link) = link {
        return Ok((PathBuf::from(&link.db), link.session.clone()));
    }
    let found = procfs::find_opencoder(info.pid)
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow!("no opencoder process found under pane '{pane}' (pid {}); run `oc link` while its TUI is alive or after spawning it", info.pid))?;
    Ok((found.db, None))
}

/// Resolve (db, session) for a pane: sidecar pin first, then /proc discovery.
fn resolve(pane: &str, info: &PaneInfo) -> Result<(PathBuf, String)> {
    let (db, pinned) = resolve_db(pane, info)?;
    let store = oc_store::db::open_ro(&db)?;
    let session = match pinned {
        Some(s) => {
            if !store.session_exists(&s)? {
                bail!("pinned session {s} no longer exists in {}", db.display());
            }
            s
        }
        None => store
            .latest_session()?
            .map(|s| s.id)
            .ok_or_else(|| anyhow!("store {} has no sessions", db.display()))?,
    };
    Ok((db, session))
}

fn cmd_link(pane: &str, session: Option<&str>, socket: Option<&str>) -> Result<()> {
    let selector = crate::args::parse_pane(pane);
    let info = pane_info(&selector, socket)?;
    let found = procfs::find_opencoder(info.pid)
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow!("no opencoder process found under pane '{pane}'"))?;
    let pinned = match session {
        Some(id) => {
            let store = oc_store::db::open_ro(&found.db)?;
            if !store.session_exists(id)? {
                bail!("session {id} not found in {}", found.db.display());
            }
            Some(id.to_string())
        }
        None => None,
    };
    let key = canonical_pane_key(&info);
    let link = Link {
        db: found.db.display().to_string(),
        session: pinned.clone(),
    };
    // Persist BEFORE printing success so a write error never lies to the caller.
    sidecar::set(&sidecar::sidecar_path(), &key, link)?;
    println!("linked pane '{key}' -> {}", found.db.display());
    match pinned {
        Some(id) => println!("session pinned: {id}"),
        None => println!("session: latest at submit time"),
    }
    Ok(())
}

fn cmd_unlink(pane: &str, socket: Option<&str>) -> Result<()> {
    let mut keys: Vec<String> = vec![pane.to_string()];
    if let Ok(id) = pane.trim().parse::<u64>() {
        let canonical = id.to_string();
        if !keys.contains(&canonical) {
            keys.push(canonical);
        }
    }
    // Best-effort live lookup so unlinking by numeric ID also removes a
    // name-keyed pin (and vice versa), while still working offline.
    let selector = crate::args::parse_pane(pane);
    if let Ok(info) = pane_info(&selector, socket) {
        for k in [canonical_pane_key(&info), info.id.to_string()] {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    sidecar::remove_keys(&sidecar::sidecar_path(), &refs)?;
    println!("unlinked pane '{pane}'");
    Ok(())
}

fn cmd_submit(
    pane: &str,
    text: &str,
    delivery: &str,
    wait: u64,
    socket: Option<&str>,
) -> Result<()> {
    let selector = crate::args::parse_pane(pane);
    let info = pane_info(&selector, socket)?;
    let (db, session) = resolve(pane, &info)?;
    let store = oc_store::db::open_rw(&db)?;
    let seq = store.insert_input(&session, delivery, text)?;
    println!("submitted #{seq} ({delivery}) to session {session}");
    println!("  db: {}", db.display());
    if wait == 0 {
        return Ok(());
    }
    wait_consumed(&store, seq, wait)
}

/// Poll `session_inputs` by primary key (`seq`) until promoted/recorded or
/// the deadline; reuses the caller's open SQLite connection and never misses
/// receipts even if >50 other events landed first.
fn wait_consumed(store: &oc_store::db::Store, seq: i64, wait: u64) -> Result<()> {
    let started = Instant::now();
    let deadline = Duration::from_secs(wait);
    loop {
        if let Some(st) = store.input_status(seq)? {
            if st.is_consumed() {
                println!(
                    "consumed after {:.1}s ({}_consumed)",
                    started.elapsed().as_secs_f32(),
                    st.delivery
                );
                return Ok(());
            }
        }
        if started.elapsed() >= deadline {
            bail!("still pending after {wait}s (steers land at turn boundaries; the TUI must be running)");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn cmd_status(pane: &str, socket: Option<&str>) -> Result<()> {
    let selector = crate::args::parse_pane(pane);
    let info = pane_info(&selector, socket)?;
    let (db, session) = resolve(pane, &info)?;
    let store = oc_store::db::open_ro(&db)?;
    println!("session {session}");
    println!("  db: {}", db.display());
    let pending = store.pending(&session)?;
    if pending.is_empty() {
        println!("pending: none");
    } else {
        println!("pending:");
        for p in &pending {
            println!(
                "  #{} {} adm={} \"{}\"",
                p.seq,
                p.delivery,
                p.admitted_seq,
                truncate(&p.prompt, 72)
            );
        }
    }
    let receipts = store.receipts(&session, 20)?;
    if receipts.is_empty() {
        println!("receipts: none yet");
    } else {
        println!("receipts (latest {}):", receipts.len());
        for r in receipts.iter().rev() {
            println!("  #{} {} \"{}\"", r.seq, r.kind, truncate(&r.text, 72));
        }
    }
    Ok(())
}

fn cmd_sessions(pane: &str, socket: Option<&str>) -> Result<()> {
    let selector = crate::args::parse_pane(pane);
    let info = pane_info(&selector, socket)?;
    let (db, _) = resolve_db(pane, &info)?;
    let store = oc_store::db::open_ro(&db)?;
    let rows = store.sessions(20)?;
    if rows.is_empty() {
        println!("no sessions in {}", db.display());
        return Ok(());
    }
    for r in rows {
        println!(
            "{}  updated={}  {}",
            r.id,
            r.updated_at,
            r.title.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn parses_all_subcommands() {
        let p = |v: &[&str]| parse_oc(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(
            p(&["link", "a1"]).unwrap(),
            Oc::Link {
                pane: s("a1"),
                session: None
            }
        );
        assert_eq!(
            p(&["link", "a1", "--session", "01M"]).unwrap(),
            Oc::Link {
                pane: s("a1"),
                session: Some(s("01M"))
            }
        );
        assert_eq!(
            p(&[
                "submit",
                "a1",
                "fix it",
                "--delivery",
                "queue",
                "--wait",
                "30"
            ])
            .unwrap(),
            Oc::Submit {
                pane: s("a1"),
                text: s("fix it"),
                delivery: s("queue"),
                wait: 30
            }
        );
        assert_eq!(
            p(&["submit", "--delivery", "steer", "a1", "hi"]).unwrap(),
            Oc::Submit {
                pane: s("a1"),
                text: s("hi"),
                delivery: s("steer"),
                wait: 0
            }
        );
        assert_eq!(p(&["status", "a1"]).unwrap(), Oc::Status { pane: s("a1") });
        assert_eq!(
            p(&["sessions", "a1"]).unwrap(),
            Oc::Sessions { pane: s("a1") }
        );
        assert_eq!(p(&["unlink", "a1"]).unwrap(), Oc::Unlink { pane: s("a1") });
        assert!(p(&["submit", "a1"]).is_err()); // no text
        assert!(p(&["submit", "a1", "t", "--delivery", "urgent"]).is_err());
        assert!(p(&["submit", "a1", "t", "--wait", "x"]).is_err());
        assert!(p(&[]).is_err());
        // Extra unquoted positionals and cross-subcommand flags must error.
        assert!(p(&["submit", "a1", "hello", "world"]).is_err());
        assert!(p(&["status", "a1", "extra"]).is_err());
        assert!(p(&["link", "a1", "extra"]).is_err());
        assert!(p(&["submit", "a1", "hi", "--session", "01M"]).is_err());
        assert!(p(&["link", "a1", "--wait", "5"]).is_err());
        assert!(p(&["sessions", "a1", "--delivery", "queue"]).is_err());
        // `--` terminates option parsing so prompt text starting with `--` works.
        assert_eq!(
            p(&["submit", "a1", "--", "--help"]).unwrap(),
            Oc::Submit {
                pane: s("a1"),
                text: s("--help"),
                delivery: s("steer"),
                wait: 0,
            }
        );
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate("abcdef", 6), "abcdef");
        assert_eq!(truncate("abcdefg", 6), "abcde...");
    }
}

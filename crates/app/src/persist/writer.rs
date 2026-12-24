//! Coalescing single-slot background persistence writer.
//!
//! Moving JSON serialization, file creation, `fsync(2)`, and atomic `rename(2)`
//! off the UI thread eliminates 60Hz `fsync` stalls during divider drags and
//! slider adjustments while still flushing single edits immediately (no
//! artificial debounce delay that could race external readers) and guaranteeing
//! durability via [`flush`] on window close / exit.
//!
//! Pure functions over plain state structs (`WriteSlot`, `AsyncWriter`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use log::warn;

use super::{save_persisted, Persisted};
use crate::state::AppState;

struct WriteSlot {
    pending: Option<(PathBuf, Persisted)>,
    in_flight: bool,
    shutdown: bool,
}

/// Handle to the coalescing background writer thread.
pub struct AsyncWriter {
    shared: Arc<(Mutex<WriteSlot>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

/// Spawn a fresh background writer handle.
pub fn new_writer() -> AsyncWriter {
    let shared = Arc::new((
        Mutex::new(WriteSlot {
            pending: None,
            in_flight: false,
            shutdown: false,
        }),
        Condvar::new(),
    ));
    let worker_shared = Arc::clone(&shared);
    let thread = thread::Builder::new()
        .name("state-writer".to_string())
        .spawn(move || writer_loop(worker_shared))
        .ok();
    AsyncWriter { shared, thread }
}

/// Enqueue the latest `AppState` snapshot without blocking the UI thread.
/// Any earlier unstarted snapshot in the slot is overwritten (coalesced).
pub fn schedule(writer: &AsyncWriter, path: &Path, st: &AppState) {
    let persisted = super::to_persisted(st);
    if writer.thread.is_none() {
        // Fallback if thread creation failed: synchronous atomic write.
        if let Err(e) = save_persisted(path, &persisted) {
            warn!("save state: {e}");
        }
        return;
    }
    let (lock, cvar) = &*writer.shared;
    let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
    slot.pending = Some((path.to_path_buf(), persisted));
    drop(slot);
    cvar.notify_one();
}

/// Block until all scheduled snapshots have been atomically `fsync`ed and
/// renamed onto disk. Call on `close_requested` / `quitting` / shutdown.
pub fn flush(writer: &AsyncWriter) {
    if writer.thread.is_none() {
        return;
    }
    let (lock, cvar) = &*writer.shared;
    let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
    while slot.pending.is_some() || slot.in_flight {
        slot = cvar.wait(slot).unwrap_or_else(|e| e.into_inner());
    }
}

impl Drop for AsyncWriter {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            slot.shutdown = true;
            cvar.notify_all();
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn writer_loop(shared: Arc<(Mutex<WriteSlot>, Condvar)>) {
    let (lock, cvar) = &*shared;
    loop {
        let job = {
            let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
            while slot.pending.is_none() && !slot.shutdown {
                slot = cvar.wait(slot).unwrap_or_else(|e| e.into_inner());
            }
            match slot.pending.take() {
                Some(item) => {
                    slot.in_flight = true;
                    Some(item)
                }
                None => None,
            }
        };
        let Some((path, persisted)) = job else {
            break;
        };
        if let Err(e) = save_persisted(&path, &persisted) {
            warn!("save state: {e}");
        }
        let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
        slot.in_flight = false;
        if slot.pending.is_none() {
            cvar.notify_all();
        }
    }
}

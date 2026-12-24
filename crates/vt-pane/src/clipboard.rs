//! Receive terminal clipboard writes (OSC 52) without reading the host clipboard.
use libghostty_vt::terminal::{ClipboardLocation, ClipboardWriteError};
use libghostty_vt::Terminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Lock-free flag paired with the last pending plain-text write; bounded and
/// drained by the UI thread. Steady-state frames check `has` with a single
/// acquire load instead of locking every pane's mutex.
pub struct PendingCopySlot {
    has: AtomicBool,
    text: Mutex<Option<String>>,
}

/// Last pending plain-text write; bounded and drained by the UI thread.
pub type PendingCopy = Arc<PendingCopySlot>;
const MAX_BYTES: usize = 100_000;

/// Drain the pending clipboard write if one arrived; lock-free when empty.
pub fn take_pending(pending: &PendingCopy) -> Option<String> {
    if !pending.has.load(Ordering::Acquire) {
        return None;
    }
    let mut guard = pending.text.lock().unwrap_or_else(|e| e.into_inner());
    let taken = guard.take();
    pending.has.store(false, Ordering::Release);
    taken
}

pub fn install(term: &mut Terminal<'static, 'static>) -> anyhow::Result<PendingCopy> {
    let pending = Arc::new(PendingCopySlot {
        has: AtomicBool::new(false),
        text: Mutex::new(None),
    });
    let target = Arc::clone(&pending);
    term.on_clipboard_write(move |_, write| {
        if write.location() != ClipboardLocation::Standard {
            return Err(ClipboardWriteError::Unsupported);
        }
        let text = write
            .contents()
            .find(|c| c.mime == "text/plain")
            .ok_or(ClipboardWriteError::Unsupported)?
            .data;
        if text.len() > MAX_BYTES {
            return Err(ClipboardWriteError::InvalidData);
        }
        if !text.is_empty() {
            let mut guard = target.text.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(text.to_owned());
            target.has.store(true, Ordering::Release);
        }
        Ok(())
    })?;
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tmux_empty_selector_and_direct_copy_are_received() {
        let mut term = Terminal::new(20, 4).unwrap();
        let pending = install(&mut term).unwrap();
        assert_eq!(take_pending(&pending), None);
        // Actual load-buffer -w output from the deployed tmux configuration.
        term.vt_write(b"\x1b]52;;dGVybWluYXRvci1jbGlwYm9hcmQtcHJvYmU=\x07");
        assert_eq!(
            take_pending(&pending).as_deref(),
            Some("terminator-clipboard-probe")
        );
        assert_eq!(take_pending(&pending), None);
        // Chunked SSH reads and the alternate ST terminator.
        term.vt_write(b"\x1b]52;c;aGVs");
        assert!(take_pending(&pending).is_none());
        term.vt_write(b"bG8=\x1b\\");
        assert_eq!(take_pending(&pending).as_deref(), Some("hello"));
    }
    #[test]
    fn query_and_primary_selection_do_not_overwrite_clipboard() {
        let mut term = Terminal::new(20, 4).unwrap();
        let pending = install(&mut term).unwrap();
        term.vt_write(b"\x1b]52;c;?\x07\x1b]52;p;aGVsbG8=\x07");
        assert!(take_pending(&pending).is_none());
    }
}

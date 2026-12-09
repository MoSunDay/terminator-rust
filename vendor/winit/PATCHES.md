# Local patches over upstream `winit 0.30.13`

Patched via `[patch.crates-io]` in workspace `Cargo.toml` to fix Linux X11 XIM
server-restart lifecycle bugs (paired with `crates/app/src/input/xim_guard/`):

1. `src/platform_impl/linux/x11/ime/callbacks.rs`:
   - `xim_destroy_callback`: run `replace_im` BEFORE registering the instantiate
     callback, stop guarding on `!is_fallback`, stop unconditionally overwriting
     `is_fallback = true`, and register `set_instantiate_callback` only when
     `is_fallback` or on error. Fixes the fast-restart (`fcitx5 --replace` /
     `systemctl restart fcitx5`) bug where synchronous instantiation followed by
     `is_fallback = true` permanently dropped XIM on the next server restart.
   - `xim_instantiate_callback`: unregister the instantiate callback only when
     `!is_fallback`, so a premature wake while the XIM server is still booting
     does not trap the process on `@im=local` forever; log instead of panicking.
   - `replace_im`: drain stale async X11 errors before `set_destroy_callback`,
     and re-focus `focused_window`'s recreated XIC after swapping contexts.
2. `src/platform_impl/linux/x11/ime/inner.rs` & `ime/mod.rs`:
   - Track `ImeInner.focused_window` across `focus`, `unfocus`, and
     `remove_context` so `replace_im` restores XIM focus (`focus:1`) without
     requiring the user to alt-tab away and back.
   - Add `Ime::drain_server_destroy_events` before synchronous XIM calls
     (`focus`, `unfocus`, `send_xim_spot`, `remove_context`, `set_ime_allowed`)
     so any already-queued `DestroyNotify` for a dead XIM server window runs
     through `XFilterEvent` immediately instead of letting a burst of queued
     focus events stall repeatedly on the dead peer.
3. `src/platform_impl/linux/x11/event_processor.rs`:
   - Log warnings instead of `.expect(...)` panicking when `Ime::focus`,
     `Ime::unfocus`, or `Ime::remove_context` observe an `XError` (such as
     `BadWindow` while the XIM server is dying).

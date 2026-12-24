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
   - Track `ImeInner.focused_window` across `focus`, `unfocus`, `remove_context`,
     and `set_ime_allowed` (re-focusing recreated contexts when previously
     focused) so `replace_im` restores XIM focus (`focus:1`) without requiring
     the user to alt-tab away and back.
   - Store `Ime.inner` as `NonNull<ImeInner>` instead of `Box<ImeInner>` so
     re-entrant XIM callbacks invoked by `XFilterEvent` inside
     `drain_server_destroy_events` do not violate Rust's `Box` `noalias`
     aliasing rules.
   - Add `Ime::drain_server_destroy_events` before synchronous XIM calls
     (`focus`, `unfocus`, `send_xim_spot`, `remove_context`, `set_ime_allowed`)
     so any already-queued `DestroyNotify` for a dead XIM server window runs
     through `XFilterEvent` immediately instead of letting a burst of queued
     focus events stall repeatedly on the dead peer.
3. `src/platform_impl/linux/x11/event_processor.rs`:
   - Log warnings instead of `.expect(...)` panicking when `Ime::focus`,
     `Ime::unfocus`, or `Ime::remove_context` observe an `XError` (such as
     `BadWindow` while the XIM server is dying).
4. `src/platform_impl/linux/wayland/{window/state.rs,state.rs,event_loop/mod.rs}`:
   - Fix 100% single-core CPU spin under Wayland when `eframe` arms
     `ControlFlow::Poll` + `window.request_redraw()` while `winit` throttles
     `WindowEvent::RedrawRequested` on an unanswered `wl_surface.frame`
     callback (`FrameCallbackState::Requested`) — both during visible vblank
     waits and indefinitely when a window is minimized, occluded, or on an
     inactive workspace (Wayfire / Sway / Hyprland / GNOME).
   - `EventLoop::blocked_frame_callback_deadline`: when `ControlFlow::Poll` is
     active solely because pending redraws are blocked on in-flight frame
     callbacks (and no other events are queued), sleep in `calloop` until
     `wl_callback::done` arrives or `FRAME_CALLBACK_OCCLUDED_TIMEOUT` (250ms)
     elapses instead of looping with `timeout = Some(Duration::ZERO)`.
   - After 250ms unanswered, emit `WindowEvent::Occluded(true)` before
     delivering `WindowEvent::RedrawRequested` (while keeping
     `FrameCallbackState::Requested`), allowing `eframe` to run zero-GPU
     logic-only passes (`App::logic`: IPC + PTY drain) and reset
     `ControlFlow::Wait`. When `wl_callback::done` arrives on restore, emit
     `WindowEvent::Occluded(false)` and schedule a fresh redraw.
   - Track `last_occluded_redraw` so an occluded window staying in
     `ControlFlow::Poll` paces at `FRAME_CALLBACK_OCCLUDED_TIMEOUT` instead of
     falling back to `Duration::ZERO`, and allow `request_frame_callback` to
     re-arm `wl_surface.frame` if a prior `pre_present_notify` was not followed
     by a `wl_surface.commit()`.
5. `src/platform_impl/linux/x11/ime/{inner.rs,callbacks.rs,context.rs,mod.rs}`:
   - Fix P0 use-after-free: track `instantiate_callback_registered` on
     `ImeInner`, deduplicate `XRegisterIMInstantiateCallback`, and always call
     `unregister_instantiate_callback` in `Ime::drop` and on `Ime::new` error
     paths before freeing `ImeInner`.
   - Track `desired_allowed: HashMap<Window, bool>` across `create_context`,
     `set_ime_allowed`, and `remove_context` so windows created or toggled while
     `is_destroyed == true` preserve their IME-allowed state in `replace_im`.
   - Fix `drain_server_destroy_events` to collect unrelated non-filtered
     external `DestroyNotify` events and put them back in reverse order after
     scanning rather than stopping at the first unrelated event.
   - Fix `ImeContext::new` `ImeContextClientData`/`XIC` leak on error and
     `destroy_all_contexts_if_necessary` aborting on the first `XError`.
6. Round 3 `vendor/winit` X11 XIM & Wayland hardening:
   - `x11/ime/{input_method.rs,callbacks.rs}`: wrap `XRegisterIMInstantiateCallback`
     and `XUnregisterIMInstantiateCallback` with saved/restored `XMODIFIERS`
     locale modifiers (keeping `GLOBAL_LOCK` released across synchronous
     instantiate callbacks to avoid deadlock, and setting
     `instantiate_callback_registered = true` before registration so synchronous
     reconnects are not clobbered). Fixes both fallback-modifier reconnect
     failure and `Ime::drop` UAF when unregistration ran under `@im=local`.
   - `x11/ime/mod.rs`: keep `contexts.insert(window, None)` on `ImeContext::new`
     failure so `replace_im` rebuilds the XIC on reconnect; preserve
     `desired_allowed` across `set_ime_allowed` context recreation; remove
     `.expect(...)` on `event_sender.send`.
   - `x11/ime/context.rs`: eliminate all `.expect(...)` panics across `extern "C"`
     preedit callbacks (`preedit_{start,done,draw,caret}_callback`), replace
     lossless UTF-8 `.expect` with `String::from_utf8_lossy`, validate signed
     `chg_first`/`chg_length`/`caret`/`position` with `usize::try_from` +
     `checked_add`, and remove `XVaCreateNestedList` `.expect` panics.
   - `wayland/{window/state.rs,event_loop/mod.rs}`: store `pending_frame_callback:
     Option<WlCallback>` so repeated `request_frame_callback` calls while occluded
     do not accumulate duplicate live `wl_callback` objects; clamp
     `ControlFlow::Wait`/`WaitUntil` by `pending_frame_callback_occlude_deadline()`
     so unanswered frame callbacks cannot starve `Occluded(true)` indefinitely.

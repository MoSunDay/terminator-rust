// Important: all XIM calls need to happen from the same thread!

mod callbacks;
mod context;
mod inner;
mod input_method;

use std::ptr::NonNull;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use self::callbacks::*;
use self::context::ImeContext;
pub use self::context::ImeContextCreationError;
use self::inner::{close_im, ImeInner};
use self::input_method::PotentialInputMethods;
use super::{ffi, util, XConnection, XError};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ImeEvent {
    Enabled,
    Start,
    Update(String, usize),
    End,
    Disabled,
}

pub type ImeReceiver = Receiver<ImeRequest>;
pub type ImeSender = Sender<ImeRequest>;
pub type ImeEventReceiver = Receiver<(ffi::Window, ImeEvent)>;
pub type ImeEventSender = Sender<(ffi::Window, ImeEvent)>;

/// Request to control XIM handler from the window.
pub enum ImeRequest {
    /// Set IME spot position for given `window_id`.
    Position(ffi::Window, i16, i16),

    /// Allow IME input for the given `window_id`.
    Allow(ffi::Window, bool),
}

#[derive(Debug)]
pub(crate) enum ImeCreationError {
    // Boxed to prevent large error type
    OpenFailure(Box<PotentialInputMethods>),
    SetDestroyCallbackFailed(#[allow(dead_code)] XError),
}

pub(crate) struct Ime {
    xconn: Arc<XConnection>,
    // Heap-allocated `ImeInner` owned through a raw `NonNull` rather than `Box` so
    // XIM callbacks (`xim_destroy_callback` / `xim_instantiate_callback`) triggered
    // re-entrantly from `XFilterEvent` can mutate `*mut ImeInner` without violating
    // Rust's `noalias` uniqueness requirement on `Box<T>`.
    inner: NonNull<ImeInner>,
}

impl Ime {
    #[inline]
    fn inner(&self) -> &ImeInner {
        // SAFETY: `self.inner` is uniquely owned by `Ime` and valid until `Drop`;
        // callers never hold this reference across an X11 FFI call that may invoke
        // XIM callbacks.
        unsafe { self.inner.as_ref() }
    }

    #[inline]
    fn inner_mut(&mut self) -> &mut ImeInner {
        // SAFETY: same as `inner()`; never held across re-entrant XIM FFI calls.
        unsafe { self.inner.as_mut() }
    }

    pub fn new(
        xconn: Arc<XConnection>,
        event_sender: ImeEventSender,
    ) -> Result<Self, ImeCreationError> {
        let potential_input_methods = PotentialInputMethods::new(&xconn);

        let inner_ptr = Box::into_raw(Box::new(ImeInner::new(
            xconn,
            potential_input_methods,
            event_sender,
        )));
        let client_data = inner_ptr as ffi::XPointer;
        let destroy_callback =
            ffi::XIMCallback { client_data, callback: Some(xim_destroy_callback) };
        unsafe {
            (*inner_ptr).destroy_callback = destroy_callback;
        }

        let xconn = unsafe { Arc::clone(&(*inner_ptr).xconn) };

        let input_method = unsafe {
            (*inner_ptr).potential_input_methods.open_im(
                &xconn,
                Some(&|| {
                    let _ = register_instantiate_callback(inner_ptr);
                }),
            )
        };

        let is_fallback = input_method.is_fallback();
        if let Some(input_method) = input_method.ok() {
            unsafe {
                (*inner_ptr).is_fallback = is_fallback;
                let result = set_destroy_callback(&xconn, input_method.im, &*inner_ptr)
                    .map_err(ImeCreationError::SetDestroyCallbackFailed);
                if result.is_err() {
                    let _ = unregister_instantiate_callback(inner_ptr);
                    let _ = close_im(&xconn, input_method.im);
                    drop(Box::from_raw(inner_ptr));
                }
                result?;
                (*inner_ptr).im = Some(input_method);
            }
            Ok(Ime {
                xconn,
                inner: NonNull::new(inner_ptr).expect("Box::into_raw is non-null"),
            })
        } else {
            unsafe {
                let _ = unregister_instantiate_callback(inner_ptr);
                let owned = Box::from_raw(inner_ptr);
                Err(ImeCreationError::OpenFailure(Box::new(owned.potential_input_methods)))
            }
        }
    }

    pub fn is_destroyed(&self) -> bool {
        self.inner().is_destroyed
    }

    // This pattern is used for various methods here:
    // Ok(_) indicates that nothing went wrong internally
    // Ok(true) indicates that the action was actually performed
    // Ok(false) indicates that the action is not presently applicable
    pub fn create_context(
        &mut self,
        window: ffi::Window,
        with_ime: bool,
    ) -> Result<bool, ImeContextCreationError> {
        self.inner_mut().desired_allowed.insert(window, with_ime);
        let context = if self.is_destroyed() {
            // Create empty entry in map, so that when IME is rebuilt, this window has a context.
            None
        } else {
            let inner = self.inner();
            if let Some(im) = inner.im.as_ref() {
                let res = unsafe {
                    ImeContext::new(
                        &inner.xconn,
                        im,
                        window,
                        None,
                        inner.event_sender.clone(),
                        with_ime,
                    )
                };
                match res {
                    Ok(context) => {
                        let event =
                            if context.is_allowed() { ImeEvent::Enabled } else { ImeEvent::Disabled };
                        let _ = inner.event_sender.send((window, event));
                        Some(context)
                    },
                    Err(err) => {
                        // Still track the window with a `None` context so `replace_im`
                        // creates an XIC for it when the XIM server comes back.
                        self.inner_mut().contexts.insert(window, None);
                        return Err(err);
                    },
                }
            } else {
                None
            }
        };

        self.inner_mut().contexts.insert(window, context);
        Ok(!self.is_destroyed())
    }

    pub fn get_context(&self, window: ffi::Window) -> Option<ffi::XIC> {
        if self.is_destroyed() {
            return None;
        }
        if let Some(Some(context)) = self.inner().contexts.get(&window) {
            Some(context.ic)
        } else {
            None
        }
    }

    /// Drain any queued `DestroyNotify` events for external windows (such as a
    /// dead XIM server selection owner) and feed them to `XFilterEvent` before
    /// issuing a synchronous XIM request (`XSetICFocus`/`XUnsetICFocus`/
    /// `XSetICValues`/`XDestroyIC`). Prevents a burst of queued focus/input
    /// events from repeatedly hitting a dead XIM peer ahead of `DestroyNotify`.
    fn drain_server_destroy_events(&mut self) {
        let inner_ptr = self.inner.as_ptr();
        if unsafe { (*inner_ptr).is_destroyed || (*inner_ptr).is_fallback } {
            return;
        }
        unsafe extern "C" fn is_external_destroy(
            _dpy: *mut ffi::Display,
            ev: *mut ffi::XEvent,
            arg: *mut std::os::raw::c_char,
        ) -> std::os::raw::c_int {
            let ev = unsafe { &*ev };
            if ev.get_type() != ffi::DestroyNotify {
                return 0;
            }
            let contexts = unsafe {
                &*(arg as *const std::collections::HashMap<ffi::Window, Option<ImeContext>>)
            };
            let xev: &ffi::XDestroyWindowEvent = ev.as_ref();
            i32::from(!contexts.contains_key(&xev.window) && !contexts.contains_key(&xev.event))
        }

        const MAX_SCAN: usize = 64;
        let mut put_back: Vec<ffi::XEvent> = Vec::new();
        let mut ev: ffi::XEvent = unsafe { std::mem::zeroed() };
        for _ in 0..MAX_SCAN {
            let contexts_ptr =
                unsafe { std::ptr::addr_of!((*inner_ptr).contexts) } as *mut std::os::raw::c_char;
            let found = unsafe {
                (self.xconn.xlib.XCheckIfEvent)(
                    self.xconn.display,
                    &mut ev,
                    Some(is_external_destroy),
                    contexts_ptr,
                )
            };
            if found == 0 {
                break;
            }
            let win = {
                let any: &ffi::XAnyEvent = ev.as_ref();
                any.window
            };
            // No `&ImeInner` / `&mut ImeInner` reference is live here, so XIM
            // callbacks invoked inside `XFilterEvent` may safely mutate `*inner_ptr`.
            let filtered = unsafe { (self.xconn.xlib.XFilterEvent)(&mut ev, win) == ffi::True };
            if !filtered {
                put_back.push(ev);
                continue;
            }
            if unsafe { (*inner_ptr).is_destroyed || (*inner_ptr).is_fallback } {
                break;
            }
        }
        // Restore unrelated non-filtered DestroyNotify events in reverse order
        // so Xlib's event queue preserves their original FIFO sequence.
        for mut saved in put_back.into_iter().rev() {
            unsafe { (self.xconn.xlib.XPutBackEvent)(self.xconn.display, &mut saved) };
        }
    }

    fn remove_context_inner(
        &mut self,
        window: ffi::Window,
        clear_desired: bool,
    ) -> Result<bool, XError> {
        if clear_desired {
            self.inner_mut().desired_allowed.remove(&window);
        }
        if self.inner().focused_window == Some(window) {
            self.inner_mut().focused_window = None;
        }
        self.drain_server_destroy_events();
        if let Some(Some(context)) = self.inner_mut().contexts.remove(&window) {
            unsafe {
                self.inner_mut().destroy_ic_if_necessary(context.ic)?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn remove_context(&mut self, window: ffi::Window) -> Result<bool, XError> {
        self.remove_context_inner(window, true)
    }

    pub fn focus(&mut self, window: ffi::Window) -> Result<bool, XError> {
        self.inner_mut().focused_window = Some(window);
        self.drain_server_destroy_events();
        if self.is_destroyed() {
            return Ok(false);
        }
        let xconn = Arc::clone(&self.xconn);
        if let Some(&mut Some(ref mut context)) = self.inner_mut().contexts.get_mut(&window) {
            context.focus(&xconn).map(|_| true)
        } else {
            Ok(false)
        }
    }

    pub fn unfocus(&mut self, window: ffi::Window) -> Result<bool, XError> {
        if self.inner().focused_window == Some(window) {
            self.inner_mut().focused_window = None;
        }
        self.drain_server_destroy_events();
        if self.is_destroyed() {
            return Ok(false);
        }
        let xconn = Arc::clone(&self.xconn);
        if let Some(&mut Some(ref mut context)) = self.inner_mut().contexts.get_mut(&window) {
            context.unfocus(&xconn).map(|_| true)
        } else {
            Ok(false)
        }
    }

    pub fn send_xim_spot(&mut self, window: ffi::Window, x: i16, y: i16) {
        self.drain_server_destroy_events();
        if self.is_destroyed() {
            return;
        }
        let xconn = Arc::clone(&self.xconn);
        if let Some(&mut Some(ref mut context)) = self.inner_mut().contexts.get_mut(&window) {
            context.set_spot(&xconn, x as _, y as _);
        }
    }

    pub fn set_ime_allowed(&mut self, window: ffi::Window, allowed: bool) {
        self.inner_mut().desired_allowed.insert(window, allowed);
        self.drain_server_destroy_events();
        if self.is_destroyed() {
            return;
        }

        if let Some(&mut Some(ref mut context)) = self.inner_mut().contexts.get_mut(&window) {
            if allowed == context.is_allowed() {
                return;
            }
        }

        let was_focused = self.inner().focused_window == Some(window);

        // Remove context for that window while preserving `desired_allowed`
        // in case `drain_server_destroy_events` or `create_context` observes a
        // server restart mid-recreation.
        let _ = self.remove_context_inner(window, false);

        // Create new context supporting IME input.
        let _ = self.create_context(window, allowed);

        // Preserve focus across context recreation so both live input and future
        // XIM server restarts (`replace_im`) keep this window focused.
        if was_focused {
            let _ = self.focus(window);
        }
    }

    pub fn is_ime_allowed(&self, window: ffi::Window) -> bool {
        if self.is_destroyed() {
            false
        } else if let Some(Some(context)) = self.inner().contexts.get(&window) {
            context.is_allowed()
        } else {
            false
        }
    }
}

impl Drop for Ime {
    fn drop(&mut self) {
        unsafe {
            // Unregister any live instantiate callback BEFORE freeing `ImeInner`
            // so Xlib never invokes `xim_instantiate_callback` with a dangling
            // `client_data` pointer.
            let _ = unregister_instantiate_callback(self.inner.as_ptr());
            let inner = Box::from_raw(self.inner.as_ptr());
            let _ = inner.destroy_all_contexts_if_necessary();
            let _ = inner.close_im_if_necessary();
        }
    }
}

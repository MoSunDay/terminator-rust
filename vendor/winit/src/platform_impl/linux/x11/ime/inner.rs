use std::collections::HashMap;
use std::mem;
use std::sync::Arc;

use super::{ffi, XConnection, XError};

use super::context::ImeContext;
use super::input_method::{InputMethod, PotentialInputMethods};
use crate::platform_impl::platform::x11::ime::ImeEventSender;

pub(crate) unsafe fn close_im(xconn: &Arc<XConnection>, im: ffi::XIM) -> Result<(), XError> {
    unsafe { (xconn.xlib.XCloseIM)(im) };
    xconn.check_errors()
}

pub(crate) unsafe fn destroy_ic(xconn: &Arc<XConnection>, ic: ffi::XIC) -> Result<(), XError> {
    unsafe { (xconn.xlib.XDestroyIC)(ic) };
    xconn.check_errors()
}

pub(crate) struct ImeInner {
    pub xconn: Arc<XConnection>,
    pub im: Option<InputMethod>,
    pub potential_input_methods: PotentialInputMethods,
    pub contexts: HashMap<ffi::Window, Option<ImeContext>>,
    /// Desired IME-allowed flag per window, preserved across XIM server
    /// destruction/recreation (`is_destroyed == true`) so `replace_im` never
    /// silently resets windows to `allowed = false`.
    pub desired_allowed: HashMap<ffi::Window, bool>,
    // WARNING: this is initially zeroed!
    pub destroy_callback: ffi::XIMCallback,
    pub event_sender: ImeEventSender,
    // Indicates whether or not the input method was destroyed on the server end
    // (i.e. if ibus/fcitx/etc. was terminated/restarted)
    pub is_destroyed: bool,
    pub is_fallback: bool,
    /// Whether `XRegisterIMInstantiateCallback` is currently registered with
    /// `self` as `client_data`; tracked to deduplicate registrations and ensure
    /// `XUnregisterIMInstantiateCallback` runs before `ImeInner` is freed.
    pub instantiate_callback_registered: bool,
    // Window that currently holds XIM focus so `replace_im` can re-focus the
    // recreated XIC after an XIM server restart without an alt-tab round-trip.
    pub focused_window: Option<ffi::Window>,
}

impl ImeInner {
    pub(crate) fn new(
        xconn: Arc<XConnection>,
        potential_input_methods: PotentialInputMethods,
        event_sender: ImeEventSender,
    ) -> Self {
        ImeInner {
            xconn,
            im: None,
            potential_input_methods,
            contexts: HashMap::new(),
            desired_allowed: HashMap::new(),
            destroy_callback: unsafe { mem::zeroed() },
            event_sender,
            is_destroyed: false,
            is_fallback: false,
            instantiate_callback_registered: false,
            focused_window: None,
        }
    }

    pub unsafe fn close_im_if_necessary(&self) -> Result<bool, XError> {
        match self.im.as_ref() {
            Some(im) if !self.is_destroyed => unsafe { close_im(&self.xconn, im.im).map(|_| true) },
            _ => Ok(false),
        }
    }

    pub unsafe fn destroy_ic_if_necessary(&self, ic: ffi::XIC) -> Result<bool, XError> {
        if !self.is_destroyed {
            unsafe { destroy_ic(&self.xconn, ic) }.map(|_| true)
        } else {
            Ok(false)
        }
    }

    pub unsafe fn destroy_all_contexts_if_necessary(&self) -> Result<bool, XError> {
        let mut first_err: Option<XError> = None;
        for context in self.contexts.values().flatten() {
            if let Err(err) = unsafe { self.destroy_ic_if_necessary(context.ic) } {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(!self.is_destroyed),
        }
    }
}

//! (review) The errors PipeWire sends a connection, listened to through
//! its C interface: pipewire-rs's own listener unwraps their text as UTF-8
//! in a function that may not unwind, and any client the session lets
//! manage others writes that text (`pw_client_error`), so one byte ended
//! the shell.

use std::ffi::{CStr, c_char, c_void};
use std::mem::MaybeUninit;
use std::pin::Pin;

use pipewire::core::CoreRc;
use pipewire::spa::sys::spa_hook;
use pipewire::sys::{PW_VERSION_CORE_EVENTS, pw_core_events, pw_core_methods};

/// Called with the object's id, the error code and its text.
type Heard = Box<dyn Fn(u32, i32, String)>;

/// A connection's errors heard, until it is dropped.
pub(super) struct Errors {
    hook: Pin<Box<spa_hook>>,
    // What the hook points at, for as long as it is linked.
    _events: Box<pw_core_events>,
    _heard: Box<Heard>,
    // The connection the hook is linked into.
    _core: CoreRc,
}

unsafe extern "C" fn error(data: *mut c_void, id: u32, _seq: i32, res: i32, text: *const c_char) {
    // SAFETY: `data` is the `Heard` that `Errors` keeps while the hook is
    // linked, and PipeWire gives a string that ends, or none.
    let (heard, text) = unsafe {
        let text = (!text.is_null()).then(|| CStr::from_ptr(text));
        (&*data.cast::<Heard>(), text)
    };
    let text = text.map_or_else(String::new, |t| t.to_string_lossy().into_owned());
    heard(id, res, text);
}

impl Errors {
    pub(super) fn listen(core: &CoreRc, heard: impl Fn(u32, i32, String) + 'static) -> Errors {
        let heard: Box<Heard> = Box::new(Box::new(heard));
        // SAFETY: both are plain C structs whose zero is "nothing set".
        let mut events: Box<pw_core_events> =
            Box::new(unsafe { MaybeUninit::zeroed().assume_init() });
        events.version = PW_VERSION_CORE_EVENTS;
        events.error = Some(error);
        // SAFETY: as above.
        let mut hook: Pin<Box<spa_hook>> = Box::pin(unsafe { MaybeUninit::zeroed().assume_init() });
        // SAFETY: the hook, the events and the data stay where they are
        // until `drop` unlinks the hook, and `_core` keeps the connection.
        unsafe {
            pipewire::spa::spa_interface_call_method!(
                core.as_raw_ptr(),
                pw_core_methods,
                add_listener,
                std::ptr::from_mut(hook.as_mut().get_unchecked_mut()).cast(),
                &raw const *events,
                std::ptr::from_ref(&*heard).cast_mut().cast()
            );
        }
        Errors {
            hook,
            _events: events,
            _heard: heard,
            _core: core.clone(),
        }
    }
}

impl Drop for Errors {
    fn drop(&mut self) {
        pipewire::spa::utils::hook::remove(*self.hook);
    }
}

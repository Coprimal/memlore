//! The quits that macOS itself asks for: the Dock's Quit, `quit` from another
//! app, logout, restart and shutdown.
//!
//! They end in `-[NSApplication terminate:]`. tao's app delegate does not answer
//! `applicationShouldTerminate:`, so AppKit would end the process at once and
//! the page could not store unsaved text. This adds the answer "later", runs the
//! same quit as Cmd+Q ([`request_quit`]), and lets AppKit go on once that asks
//! the app to exit. `AppHandle::exit` never comes through here.

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use tauri::AppHandle;

use crate::commands::quit::request_quit;

static APP: OnceLock<AppHandle> = OnceLock::new();

/// AppKit waits in `terminate:` for [`allow`].
static WAITING: AtomicBool = AtomicBool::new(false);

/// `NSApplicationTerminateReply (id self, SEL _cmd, NSApplication *sender)`.
const SHOULD_TERMINATE_TYPES: &CStr = c"Q@:@";

extern "C-unwind" fn should_terminate(
    _this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> NSApplicationTerminateReply {
    let Some(app) = APP.get() else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    WAITING.store(true, Ordering::SeqCst);
    // Asks the app to exit after a few seconds even when the page is dead, so
    // a logout is never held for longer (macOS gives up on it after 45 s).
    request_quit(app);
    NSApplicationTerminateReply::TerminateLater
}

/// Teach the app delegate to wait. Without it (no delegate, or a tao that
/// answers by itself) those quits stay as they were.
pub fn install(mtm: MainThreadMarker, app: &AppHandle) {
    // SAFETY: a plain getter; the delegate is any object or nil.
    let delegate: Option<Retained<AnyObject>> =
        unsafe { msg_send![&NSApplication::sharedApplication(mtm), delegate] };
    let Some(delegate) = delegate else {
        log::warn!("quit: no app delegate, the Dock's Quit will not store unsaved text");
        return;
    };
    let _ = APP.set(app.clone());
    let class: *const AnyClass = delegate.class();
    // SAFETY: `should_terminate` has the signature that `SHOULD_TERMINATE_TYPES`
    // describes. `class_addMethod` never replaces a method of the class.
    let added = unsafe {
        let imp: Imp = std::mem::transmute::<
            extern "C-unwind" fn(
                *mut AnyObject,
                Sel,
                *mut AnyObject,
            ) -> NSApplicationTerminateReply,
            Imp,
        >(should_terminate);
        class_addMethod(
            class.cast_mut(),
            sel!(applicationShouldTerminate:),
            imp,
            SHOULD_TERMINATE_TYPES.as_ptr(),
        )
    };
    if !added.as_bool() {
        log::warn!("quit: the app delegate already answers applicationShouldTerminate:");
    }
}

/// The app is about to exit: let a waiting `terminate:` go on. AppKit does not
/// end the process before this answer, not even after `AppHandle::exit`.
pub fn allow() {
    if !WAITING.swap(false, Ordering::SeqCst) {
        return;
    }
    // Later, not here: the caller runs inside tao's event handler, which the
    // end of `terminate:` enters again.
    dispatch2::DispatchQueue::main().exec_async(|| {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
        }
    });
}

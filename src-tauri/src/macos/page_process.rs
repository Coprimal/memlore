//! The end of the page's process (WebKit's WebContent): a crash, or macOS ended it
//! for its memory. WebKit tells the navigation delegate, which is wry's, and wry does
//! nothing with it as Tauri sets no handler (2.10): the window stayed blank, with the
//! vault open behind it. This puts our answer in the place of wry's.

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use tauri::{AppHandle, Manager};

use crate::commands::audio::Recorder;
use crate::commands::crypto::lock_vault;
use crate::commands::quit::is_crash_loop;
use crate::EncryptionKeyState;

static APP: OnceLock<AppHandle> = OnceLock::new();

static LAST_END: Mutex<Option<Instant>> = Mutex::new(None);

/// Call it once at setup, when the windows exist. It changes wry's class, so it
/// counts for every webview, also for one made later.
pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
    for window in app.webview_windows().values() {
        let hooked = window.with_webview(|webview| {
            // SAFETY: Tauri runs this on the main thread with a live WKWebView.
            if !unsafe { answer_for_wry(&*webview.inner().cast::<AnyObject>()) } {
                log::warn!("no hook for the end of the page's process: wry does not answer it");
            }
        });
        if let Err(e) = hooked {
            log::warn!("no hook for the end of the page's process: {e}");
        }
    }
}

/// Only replaces a method that is there: a WKWebView asks its delegate just once,
/// when it is set, what it answers.
///
/// # Safety
/// `webview` is a WKWebView, and this is the main thread.
unsafe fn answer_for_wry(webview: &AnyObject) -> bool {
    let delegate: Option<Retained<AnyObject>> = msg_send![webview, navigationDelegate];
    let method = delegate.and_then(|delegate| {
        let class = delegate.class();
        class.instance_method(sel!(webViewWebContentProcessDidTerminate:))
    });
    let Some(method) = method else { return false };
    method.set_implementation(std::mem::transmute::<
        unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
        Imp,
    >(page_process_ended));
    true
}

/// `- (void)webViewWebContentProcessDidTerminate:(WKWebView *)webView`, which WebKit
/// calls on the main thread. Never when the app itself quits: its own process ends
/// first, and a webview that is destroyed has no delegate any more.
///
/// Locks the vault first: the key is in this process, a page locks when it goes away,
/// and a crashed one cannot. The new page would find the vault open.
unsafe extern "C-unwind" fn page_process_ended(
    _this: *mut AnyObject,
    _cmd: Sel,
    webview: *mut AnyObject,
) {
    let Some(app) = APP.get() else { return };
    if let Err(e) = lock_vault(app, &app.state::<EncryptionKeyState>()) {
        log::error!("no lock after the end of the page's process, quitting: {e}");
        app.exit(0);
        return;
    }
    // Its session id is lost: nothing else could end it, and the microphone would
    // stay taken.
    app.state::<Recorder>().discard();
    let now = Instant::now();
    let last = LAST_END
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(now);
    if is_crash_loop(last.map(|at| now.duration_since(at))) {
        log::error!("the page's process ended again, quitting");
        app.exit(0);
        return;
    }
    log::error!("the page's process ended, loading the page again");
    let (Some(webview), Some(mtm)) = (Retained::retain(webview), MainThreadMarker::new()) else {
        return;
    };
    let webview = MainThreadBound::new(webview, mtm);
    // Once WebKit is done with the end of the old process.
    DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: a live WKWebView on the main thread.
        unsafe { reload(webview.get(mtm), app) }
    });
}

/// # Safety
/// `webview` is a WKWebView, and this is the main thread.
unsafe fn reload(webview: &AnyObject, app: &AppHandle) {
    let parent: Option<Retained<AnyObject>> = msg_send![webview, superview];
    if parent.is_none() {
        return; // Its window is gone.
    }
    let navigation: Option<Retained<AnyObject>> = msg_send![webview, reload];
    if navigation.is_none() {
        log::error!("no page to load again, quitting");
        app.exit(0);
    }
}

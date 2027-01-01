//! Quit from the macOS app menu (Cmd+Q), the Dock or a logout
//! (`macos::terminate`). The page stores unsaved text first, then calls
//! [`quit_app`].

use std::time::Duration;
use tauri::{AppHandle, Emitter, Runtime};

/// How long the page may take to answer `menu:quit`. Longer than the page's own
/// limit for the last save (`CLOSE_FLUSH_TIMEOUT_MS` in
/// `src/hooks/useTabSessionRestore.ts`), so it normally counts only when the
/// page is dead or still loading.
const QUIT_FALLBACK: Duration = Duration::from_secs(6);

/// Ask the page to store unsaved text and quit; quit anyway when it does not.
///
/// A second Quit is harmless: its timer ends later than the first one, and
/// the process is gone by then.
pub fn request_quit<R: Runtime>(app: &AppHandle<R>) {
    if let Err(e) = app.emit("menu:quit", ()) {
        log::warn!("Failed to emit menu:quit: {e}");
    }
    let app = app.clone();
    // A thread of its own, so a busy async runtime cannot delay it.
    std::thread::spawn(move || {
        std::thread::sleep(QUIT_FALLBACK);
        log::warn!("quit: no answer from the page, quitting anyway");
        app.exit(0);
    });
}

/// Whether the page's process ended so soon after the last time that loading the page
/// again would most likely end the same way: the app quits then. `None`: the first
/// time.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) fn is_crash_loop(since_last: Option<Duration>) -> bool {
    since_last.is_some_and(|time| time < Duration::from_secs(15))
}

/// Quit now. Called by the page once unsaved text is stored.
#[tauri::command]
pub fn quit_app<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_second_end_of_the_page_within_15_s_is_a_crash_loop() {
        for (since_last_ms, expected) in [
            (None, false),
            (Some(0), true),
            (Some(14_999), true),
            (Some(15_000), false),
            (Some(3_600_000), false),
        ] {
            let since_last = since_last_ms.map(Duration::from_millis);
            assert_eq!(is_crash_loop(since_last), expected, "{since_last:?}");
        }
    }
}

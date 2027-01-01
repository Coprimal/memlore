//! In-app updater: ask the updater plugin whether a newer build exists on
//! `/releases/latest`, and install it on demand.
//!
//! There is one channel. Every desktop release is a stable `v*` release;
//! prereleases and the beta channel are gone (builds up to v0.2.5 still carry
//! a beta setting, which resolves through the GitHub API instead).
//!
//! Installing and relaunching are **two** commands. `install_update` swaps the
//! bundle on disk and returns, so the download runs in the background while the
//! user keeps working; the relaunch happens only when the user asks for it via
//! `restart_app`. An update that quits the app out from under an open editor is
//! worse than an update applied on the next ordinary launch.
//!
//! On Windows installing *is* exiting: the plugin starts the NSIS installer and
//! calls `std::process::exit(0)`. There `install_update` only downloads and
//! keeps the bytes in memory, and `restart_app` runs the installer. Quitting
//! without a restart drops them; the next launch offers the update again.

use serde::Serialize;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_updater::{Update, UpdaterExt};

/// The plugin's `.check()` has no timeout of its own, and it runs on the
/// startup path: a hung endpoint would strand the user in a "checking…" modal.
/// It does not reach the download — `Update` is built with `timeout: None`
/// regardless of the builder — and a whole-request cap would be wrong there
/// anyway: it would abort a large install on a slow link. The download gets
/// [`DOWNLOAD_STALL_TIMEOUT`] instead.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the download may go without a single chunk before `install_update`
/// gives up. Measured between chunks, not over the whole request, so a slow
/// but moving download is never cut off — only a hung one.
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// GitHub's `/releases/latest` redirect never serves a prerelease, and never a
/// `web-v*` release: those are always created with `make_latest: false`, so it
/// stays on the desktop release. macOS only: Linux and Windows read their own
/// feed (see [`update_endpoint`]).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // seam: macOS feed only
const UPDATE_ENDPOINT: &str =
    "https://github.com/Coprimal/memlore/releases/latest/download/latest.json";

/// The update feed of this OS. macOS keeps the GitHub `/releases/latest` feed
/// every installed build already reads; Linux and Windows read
/// `https://memlore.app/updates/<os>/latest.json`.
///
/// Off macOS, a non-empty `MEMLORE_UPDATE_ENDPOINT_TEST` baked in at compile
/// time wins, for an OS plan's update test. **Never set it for a build that a
/// release script signs or publishes**: each OS release script refuses to
/// build when it is set. It only matters in a release-profile build:
/// `check_for_update` returns `Ok(None)` under `debug_assertions` before any
/// network call.
fn update_endpoint() -> &'static str {
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(url) = option_env!("MEMLORE_UPDATE_ENDPOINT_TEST") {
            if !url.is_empty() {
                return url;
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        UPDATE_ENDPOINT
    }
    #[cfg(target_os = "linux")]
    {
        "https://memlore.app/updates/linux/latest.json"
    }
    #[cfg(target_os = "windows")]
    {
        "https://memlore.app/updates/windows/latest.json"
    }
}

/// What the frontend gets back. A plain serde struct so `src/` never imports
/// the updater plugin's JS API (the Vite `tauriAliasGuard` would reject it).
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
}

/// The `Update` handle returned by the last successful `check_for_update`.
///
/// `install_update` cannot re-run the check itself without a second network
/// round-trip; stashing the handle also guarantees the user installs exactly
/// the build they were shown.
///
/// On Windows the second slot holds the update `install_update` downloaded and
/// verified, for `restart_app` to install.
#[derive(Default)]
pub struct PendingUpdate(
    pub Mutex<Option<Update>>,
    #[cfg(windows)] pub Mutex<Option<(Update, Vec<u8>)>>,
);

/// What the app shuts down before the Windows installer ends the process.
/// Managed in `lib.rs`: the commands here are generic over the runtime, the
/// shutdown is not.
#[cfg(windows)]
pub struct BeforeUpdateExit(pub Box<dyn Fn() + Send + Sync>);

/// Take the stashed `Update` handle out of managed state, or replace it.
/// Both commands go through here so poisoning is handled the same way.
fn pending<R: Runtime>(app: &AppHandle<R>) -> State<'_, PendingUpdate> {
    app.state::<PendingUpdate>()
}

/// Forget the stashed handle. Called before anything fallible in a check so a
/// failed check can never leave an older build installable.
fn clear_pending<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    *pending(app).0.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

/// `time::OffsetDateTime`'s `Display` is not `Date`-parseable in JS; hand the
/// frontend RFC 3339 instead, via the `chrono` already in the tree.
fn rfc3339_from_unix(secs: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(secs, 0).map(|dt| dt.to_rfc3339())
}

/// Dev builds never reach the network: `pnpm tauri dev` runs against a version
/// that is not on GitHub, and the check would be noise at best. The packaged
/// build gets its updates from the Microsoft Store.
fn may_check(debug_build: bool, packaged: bool) -> bool {
    !debug_build && !packaged
}

#[tauri::command]
pub async fn check_for_update<R: Runtime>(app: AppHandle<R>) -> Result<Option<UpdateInfo>, String> {
    // First thing, before any `?`: the handle we may be about to replace must
    // not outlive this call if it fails half way.
    clear_pending(&app)?;

    if !may_check(cfg!(debug_assertions), super::packaging::is_packaged()) {
        return Ok(None);
    }

    let url = url::Url::parse(update_endpoint()).map_err(|e| e.to_string())?;

    let builder = app
        .updater_builder()
        .endpoints(vec![url])
        .map_err(|e| e.to_string())?
        .timeout(CHECK_TIMEOUT);

    // Set here because `Update` copies it at check time; it runs in
    // `Update::install`, just before the installer starts. A custom hook
    // replaces the plugin's own, whose whole body is `cleanup_before_exit`.
    #[cfg(windows)]
    let builder = {
        let app = app.clone();
        builder.on_before_exit(move || {
            app.cleanup_before_exit();
            if let Some(shutdown) = app.try_state::<BeforeUpdateExit>() {
                (shutdown.0)();
            }
        })
    };

    let update = builder
        .build()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;

    let Some(update) = update else {
        return Ok(None);
    };

    let info = UpdateInfo {
        version: update.version.clone(),
        notes: update.body.clone(),
        pub_date: update
            .date
            .and_then(|d| rfc3339_from_unix(d.unix_timestamp())),
    };
    *pending(&app).0.lock().map_err(|e| e.to_string())? = Some(update);
    Ok(Some(info))
}

/// Download and install the build the last `check_for_update` found, then
/// return. **It does not relaunch** — on macOS `download_and_install` swaps the
/// bundle without touching the running process, so the user stays in their
/// session and the new version takes effect on the next launch (either
/// `restart_app`, or an ordinary quit-and-reopen).
///
/// On Windows it only downloads and verifies; see the module docs.
#[tauri::command]
pub async fn install_update<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    // Take the handle out and drop the guard before awaiting — a std
    // `MutexGuard` is not `Send` and cannot be held across `.await`.
    let update = {
        let state = pending(&app);
        let mut slot = state.0.lock().map_err(|e| e.to_string())?;
        slot.take()
            .ok_or_else(|| "no pending update — run check_for_update first".to_string())?
    };

    let progress = Arc::new(DownloadProgress::new());
    let download = {
        let on_chunk = progress.clone();
        let on_finish = progress.clone();
        let chunk_app = app.clone();
        let finish_app = app.clone();
        let update = &update;
        let mut downloaded: u64 = 0;
        let mut last_emitted: Option<u64> = None;
        async move {
            let chunk = move |chunk_len: usize, total: Option<u64>| {
                on_chunk.touch();
                downloaded += chunk_len as u64;
                // Throttled: a chunk is a few KB, so one event each
                // would flood the webview with thousands of IPC calls.
                if last_emitted.is_none_or(|prev| downloaded - prev >= PROGRESS_EMIT_STEP_BYTES) {
                    last_emitted = Some(downloaded);
                    emit_progress(&chunk_app, downloaded, total, false);
                }
            };
            let finish = move || {
                on_finish.finish();
                emit_progress(&finish_app, 0, None, true);
            };
            #[cfg(not(windows))]
            let result = update.download_and_install(chunk, finish);
            #[cfg(windows)]
            let result = update.download(chunk, finish);
            result.await.map_err(|e| e.to_string())
        }
    };
    let result = with_stall_watchdog(&progress, DOWNLOAD_STALL_TIMEOUT, download).await;

    #[cfg(windows)]
    let result = {
        let bytes = result?;
        *pending(&app).1.lock().map_err(|e| e.to_string())? = Some((update, bytes));
        Ok(())
    };
    result
}

/// Emit at most once per this many downloaded bytes.
const PROGRESS_EMIT_STEP_BYTES: u64 = 256 * 1024;

/// `updater:download-progress` payload, read by `installUpdate` in
/// `src/hooks/useUpdater.ts` for the footer. `total` is `None` when the server
/// sent no Content-Length; `done` marks the switch to verify-and-install.
#[derive(Clone, Serialize)]
struct DownloadProgressPayload {
    downloaded: u64,
    total: Option<u64>,
    done: bool,
}

fn emit_progress<R: Runtime>(app: &AppHandle<R>, downloaded: u64, total: Option<u64>, done: bool) {
    // Cosmetic: a failed emit must never fail the install.
    let _ = app.emit(
        "updater:download-progress",
        DownloadProgressPayload {
            downloaded,
            total,
            done,
        },
    );
}

/// When the download last moved, or `None` once it has finished. Written by the
/// updater's progress callbacks, read by [`stall_watchdog`]. A `tokio` clock so
/// tests can drive it with paused time.
struct DownloadProgress(Mutex<Option<tokio::time::Instant>>);

impl DownloadProgress {
    /// Starts the clock now, so a request that never yields its first chunk
    /// counts as stalled too.
    fn new() -> Self {
        Self(Mutex::new(Some(tokio::time::Instant::now())))
    }

    fn touch(&self) {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some() {
            *last = Some(tokio::time::Instant::now());
        }
    }

    fn finish(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn last(&self) -> Option<tokio::time::Instant> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Resolves with an error once `stall` passes without progress. Once the
/// download has finished it never resolves: from then on the bundle is being
/// verified and swapped, and cancelling that is worse than any hang.
async fn stall_watchdog(progress: &DownloadProgress, stall: Duration) -> String {
    loop {
        let Some(last) = progress.last() else {
            return std::future::pending().await;
        };
        let deadline = last + stall;
        if tokio::time::Instant::now() >= deadline {
            return format!("update download stalled: no data for {}s", stall.as_secs());
        }
        tokio::time::sleep_until(deadline).await;
    }
}

/// Run `download` unless it stalls. `biased` polls the download first, so when
/// both are ready the download wins; after `finish()` the watchdog cannot win
/// at all.
async fn with_stall_watchdog<T>(
    progress: &DownloadProgress,
    stall: Duration,
    download: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {
        biased;
        result = download => result,
        err = stall_watchdog(progress, stall) => Err(err),
    }
}

/// Relaunch into the freshly installed build. The only exit point of an
/// update, and always user-initiated (the "Restart" button on the
/// update-ready card) — never called by `install_update`.
///
/// `AppHandle::restart` is `-> !`: it does not return, so the `Ok` is
/// unreachable and exists only to keep the command's signature uniform with
/// every other one.
///
/// On Windows the downloaded update is installed here: `Update::install` starts
/// the installer, which reopens the app, and exits the process. The frontend
/// has stored every unsaved edit before it calls this (`restartApp` in
/// `src/hooks/useUpdater.ts`). When the installer cannot start this returns the
/// error and keeps the download for another try.
#[tauri::command]
pub fn restart_app<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    // This command runs on the main thread, where `restart` skips
    // `RunEvent::Exit`: without this, a video being compressed would look like
    // the cause of a crash to the relaunched app.
    if let Some(queue) = app.try_state::<Arc<crate::commands::compression::CompressionQueue>>() {
        queue.stop();
    }
    #[cfg(windows)]
    {
        let state = pending(&app);
        let slot = state.1.lock().map_err(|e| e.to_string())?;
        if let Some((update, bytes)) = slot.as_ref() {
            // Returns only on failure. The exit hook may have run by then, and
            // `cleanup_before_exit` hides the windows: never leave the app
            // running without one. TODO(later): the background services stay
            // stopped until the user reopens the app, see docs/LATER.md.
            let result = update.install(bytes);
            crate::commands::export::allow_after_failed_quit();
            for window in app.webview_windows().values() {
                let _ = window.show();
            }
            return result.map_err(|e| e.to_string());
        }
    }
    crate::video_backend::stop_for_quit();
    crate::commands::export::stop_for_quit();
    crate::commands::linux_desktop::kill_web_process_for_quit(&app);
    // `restart` skips `RunEvent::Exit`, where the plugin does this: the new
    // process would find this one still there, hand over to it and exit.
    #[cfg(any(windows, target_os = "linux"))]
    tauri_plugin_single_instance::destroy(&app);
    #[cfg(target_os = "linux")]
    crate::child_env::restart_appimage(&app);
    app.restart()
}

/// The running build's version, straight from `tauri.conf.json` via the
/// embedded package info. Shown on the About page so a bug report can name
/// the exact build. `Result` for consistency with every other command.
#[tauri::command]
pub fn app_version<R: Runtime>(app: AppHandle<R>) -> Result<String, String> {
    Ok(app.package_info().version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_timeout_is_bounded() {
        // The plugin's `.check()` has no timeout of its own; without this the
        // user sits in an undismissable "checking…" modal forever.
        assert!(
            CHECK_TIMEOUT.as_secs() > 0 && CHECK_TIMEOUT.as_secs() <= 60,
            "got {CHECK_TIMEOUT:?}"
        );
    }

    /// The install command refuses to run without a handle from a successful
    /// check — this is what makes a double-install an error instead of
    /// installing the wrong build.
    #[tokio::test]
    async fn install_update_without_a_pending_handle_errors() {
        let app = crate::test_support::mock_app::mock_app();
        let err = install_update(app.handle().clone())
            .await
            .expect_err("empty slot must error");
        assert!(err.contains("no pending update"), "got {err}");
    }

    /// `check_for_update` runs this before its first `?`, so a failed check can
    /// never leave an older build installable.
    /// (A stale `Some(Update)` cannot be seeded here: the plugin's `Update` has
    /// private fields, so the ordering itself is enforced by construction.)
    #[tokio::test]
    async fn clearing_the_pending_slot_leaves_nothing_installable() {
        let app = crate::test_support::mock_app::mock_app();
        clear_pending(app.handle()).expect("clear_pending");
        assert!(pending(app.handle()).0.lock().unwrap().is_none());

        check_for_update(app.handle().clone())
            .await
            .expect("dev-build check is a no-op");
        let err = install_update(app.handle().clone())
            .await
            .expect_err("nothing to install");
        assert!(err.contains("no pending update"), "got {err}");
    }

    /// The packaged build must never offer the NSIS installer. Tested apart
    /// from the command, which always stops at `debug_assertions` here.
    #[test]
    fn only_an_unpackaged_release_build_checks_for_updates() {
        assert!(may_check(false, false), "NSIS, macOS and Linux releases");
        assert!(!may_check(false, true), "Microsoft Store release");
        assert!(!may_check(true, false), "dev build");
    }

    /// A hung download must surface as `install-failed` instead of a silent
    /// forever-pending install, but a slow-and-steady one must never be cut
    /// off, and nothing may fire once the bundle is downloaded (a cancelled
    /// swap is worse than a hang).
    #[tokio::test(start_paused = true)]
    async fn stall_watchdog_errors_without_progress_and_not_with_progress() {
        use tokio::time::{sleep, timeout, Instant};

        // No chunk at all → errors once the stall window has passed.
        let idle = DownloadProgress::new();
        let started = Instant::now();
        let err = stall_watchdog(&idle, DOWNLOAD_STALL_TIMEOUT).await;
        assert!(started.elapsed() >= DOWNLOAD_STALL_TIMEOUT);
        assert!(started.elapsed() < DOWNLOAD_STALL_TIMEOUT * 2);
        assert!(err.contains("stalled"), "got {err}");

        // A chunk every 10 s for 5 minutes → never errors.
        let steady = Arc::new(DownloadProgress::new());
        let ticker = tokio::spawn({
            let steady = steady.clone();
            async move {
                loop {
                    sleep(Duration::from_secs(10)).await;
                    steady.touch();
                }
            }
        });
        let res = timeout(
            Duration::from_secs(300),
            stall_watchdog(&steady, DOWNLOAD_STALL_TIMEOUT),
        )
        .await;
        ticker.abort();
        assert!(res.is_err(), "steady progress must not trip the watchdog");

        // Finished, then a long silent install → never errors, and the race
        // lets the download future run to completion.
        let done = DownloadProgress::new();
        done.finish();
        let res = timeout(
            Duration::from_secs(3600),
            stall_watchdog(&done, DOWNLOAD_STALL_TIMEOUT),
        )
        .await;
        assert!(res.is_err(), "a finished download must never trip it");

        let raced = DownloadProgress::new();
        let out = with_stall_watchdog(&raced, DOWNLOAD_STALL_TIMEOUT, async {
            raced.finish();
            sleep(Duration::from_secs(600)).await;
            Ok::<_, String>(42)
        })
        .await;
        assert_eq!(out, Ok(42));
    }

    // `restart_app` has no test: `AppHandle::restart` terminates the process,
    // so calling it here would kill the test runner. Its whole body is that one
    // call, and it is registered in `generate_handler!` next to the others.
}

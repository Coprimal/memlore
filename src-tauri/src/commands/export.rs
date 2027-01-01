//! Tauri commands of the export. The work is in [`crate::ops::export`]; this
//! file keeps what is the desktop's: the `export:progress` event, the app
//! version and the store of the cloud credentials.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::commands::sync::DesktopCredentialStore;
use crate::ops::export::{ExportFormat, MarkdownExportEntry, TransferProgress};
use crate::{AppState, EncryptionKeyState};

pub use crate::ops::backup::ExportSummary;
pub use crate::ops::export::ExportScope;

const EXPORT_PROGRESS_EVENT: &str = "export:progress";

#[derive(Debug, Clone, Serialize)]
struct ExportProgress {
    percent: u8,
    phase: &'static str,
}

/// Reports as `export:progress` events.
struct ExportEvents<'a, R: Runtime>(&'a AppHandle<R>);

impl<R: Runtime> TransferProgress for ExportEvents<'_, R> {
    fn report(&self, percent: u8, phase: &'static str) {
        if let Err(e) = self
            .0
            .emit(EXPORT_PROGRESS_EVENT, ExportProgress { percent, phase })
        {
            log::warn!("emit export:progress failed: {e}");
        }
    }
}

/// Held by the running export. Two Markdown exports on one day share the `.tmp`
/// file.
static RUNNING: Mutex<()> = Mutex::new(());
/// Set once the app quits; stops a running export like a lock does.
static QUITTING: AtomicBool = AtomicBool::new(false);

fn begin_export() -> Result<MutexGuard<'static, ()>, String> {
    match RUNNING.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => Err("An export is already running".to_string()),
    }
}

/// Stops a running export and waits, 2 seconds at most, until it has removed
/// its unfinished file: that is plain text. A Markdown export is only waited for.
pub fn stop_for_quit() {
    QUITTING.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while begin_export().is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Allows exports again: the installer of an update did not start, so the app
/// goes on after [`stop_for_quit`].
#[cfg(windows)]
pub fn allow_after_failed_quit() {
    QUITTING.store(false, Ordering::SeqCst);
}

/// Where `export_data` or `write_markdown_zip` wrote its last file in this run;
/// `None` before the first.
#[derive(Default)]
pub struct LastExportPath(Mutex<Option<PathBuf>>);

fn last_export_path(last: &LastExportPath) -> Result<PathBuf, String> {
    last.0
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or_else(|| "nothing was exported in this run".to_string())
}

/// Export journal data to a file at `dest`.
///
/// - `format`: `"memlore_json"` (default), `"plain_text"`.
/// - `scope`: `{"kind":"all"}`, `{"kind":"journal","journal_id":"…"}`,
///   `{"kind":"date_range","start":…,"end":…}`.
///
/// Returns an error if the encryption key is not set (app is locked), also when
/// the app is locked while the export runs; no file is left behind then.
#[tauri::command(async)]
pub fn export_data<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    last_export: State<'_, LastExportPath>,
    dest: String,
    format: Option<ExportFormat>,
    scope: Option<ExportScope>,
) -> Result<ExportSummary, String> {
    let _running = begin_export()?;
    let dest_path = PathBuf::from(&dest);
    let summary = crate::ops::export::export_data_after_catchup_guard(
        Some(&ExportEvents(&app)),
        &state,
        &key_state,
        dest,
        format.unwrap_or_default(),
        scope.unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
        &DesktopCredentialStore,
        Some(&QUITTING),
    )?;
    if let Ok(mut last) = last_export.0.lock() {
        *last = Some(dest_path);
    }
    Ok(summary)
}

/// Show the last exported file in the OS file manager.
///
/// Takes no path on purpose: a webview that could name one could make Windows
/// open a network share and send the user's credentials to it, even while the
/// app is locked. For the same reason no capability grants the opener plugin's
/// own reveal command.
#[tauri::command]
pub async fn reveal_last_export(last_export: State<'_, LastExportPath>) -> Result<(), String> {
    let path = last_export_path(&last_export)?;
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string())
}

/// List the entries of a Markdown export: the same set as the other formats,
/// behind the same catch-up guard and unlock gate as `export_data`. The
/// frontend renders each one and passes the files to `write_markdown_zip`.
#[tauri::command(async)]
pub fn list_markdown_export_entries(
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<Vec<MarkdownExportEntry>, String> {
    crate::ops::export::list_markdown_export_entries_inner(
        &state,
        &key_state,
        &DesktopCredentialStore,
    )
}

/// Package frontend-rendered Markdown into a zip at `dest`; see
/// [`crate::ops::export::write_markdown_zip`]. Behind the same unlock gate as
/// `export_data`.
#[tauri::command(async)]
pub fn write_markdown_zip<R: Runtime>(
    app: AppHandle<R>,
    key_state: State<'_, EncryptionKeyState>,
    last_export: State<'_, LastExportPath>,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let _running = begin_export()?;
    let dest_path = PathBuf::from(&dest);
    let count = write_markdown_zip_unlocked(&key_state, &ExportEvents(&app), dest, entries)?;
    if let Ok(mut last) = last_export.0.lock() {
        *last = Some(dest_path);
    }
    Ok(count)
}

/// Refuses while the app is locked or quits, before anything touches the path
/// the page named.
fn write_markdown_zip_unlocked(
    key_state: &EncryptionKeyState,
    progress: &dyn TransferProgress,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    if QUITTING.load(Ordering::SeqCst) {
        return Err("The app is quitting".to_string());
    }
    key_state.with_key(|_key| Ok(()))?;
    crate::ops::export::write_markdown_zip(progress, dest, entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Unwatched;

    impl TransferProgress for Unwatched {
        fn report(&self, _percent: u8, _phase: &'static str) {}
    }

    #[test]
    fn reveal_has_no_path_before_an_export() {
        assert!(last_export_path(&LastExportPath::default()).is_err());
    }

    // The page names the path, and on Windows a path on a network share makes
    // the system sign in to it: a locked app must not touch it.
    #[test]
    fn markdown_zip_writes_nothing_while_the_app_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("export.zip");
        let write = |key_state: &EncryptionKeyState| {
            write_markdown_zip_unlocked(
                key_state,
                &Unwatched,
                dest.to_string_lossy().into_owned(),
                vec![("a.md".to_string(), "# a".to_string())],
            )
        };

        let err = write(&EncryptionKeyState::new()).unwrap_err();
        assert!(err.to_lowercase().contains("locked"), "got: {err}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let unlocked = EncryptionKeyState::new();
        unlocked
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        assert_eq!(write(&unlocked).unwrap(), 1);
        assert!(dest.is_file());
    }
}

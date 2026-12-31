//! Tauri commands of the export. The work is in [`crate::ops::export`]; this
//! file keeps what is the desktop's: the `export:progress` event, the app
//! version and the store of the cloud credentials.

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
    dest: String,
    format: Option<ExportFormat>,
    scope: Option<ExportScope>,
) -> Result<ExportSummary, String> {
    let _running = begin_export()?;
    crate::ops::export::export_data_after_catchup_guard(
        Some(&ExportEvents(&app)),
        &state,
        &key_state,
        dest,
        format.unwrap_or_default(),
        scope.unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
        &DesktopCredentialStore,
        Some(&QUITTING),
    )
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
/// [`crate::ops::export::write_markdown_zip`].
#[tauri::command(async)]
pub fn write_markdown_zip<R: Runtime>(
    app: AppHandle<R>,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let _running = begin_export()?;
    crate::ops::export::write_markdown_zip(&ExportEvents(&app), dest, entries)
}

//! Tauri commands of the export. The work is in [`crate::ops::export`]; this
//! file keeps what is the desktop's: the `export:progress` event, the app
//! version and the store of the cloud credentials.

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

/// Export journal data to a file at `dest`.
///
/// - `format`: `"memlore_json"` (default), `"plain_text"`.
/// - `scope`: `{"kind":"all"}`, `{"kind":"journal","journal_id":"…"}`,
///   `{"kind":"date_range","start":…,"end":…}`.
///
/// Returns an error if the encryption key is not set (app is locked).
#[tauri::command]
pub fn export_data<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    dest: String,
    format: Option<ExportFormat>,
    scope: Option<ExportScope>,
) -> Result<ExportSummary, String> {
    crate::ops::export::export_data_after_catchup_guard(
        Some(&ExportEvents(&app)),
        &state,
        &key_state,
        dest,
        format.unwrap_or_default(),
        scope.unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
        &DesktopCredentialStore,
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
    crate::ops::export::write_markdown_zip(&ExportEvents(&app), dest, entries)
}

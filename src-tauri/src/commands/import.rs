//! Tauri commands of the import. The work is in [`crate::ops::import`]; this
//! file keeps what is the desktop's: the `import:progress` event, the app's
//! media folder and the queue that compresses imported videos.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::save_dialog::ask_save_path;
use crate::commands::compression::{CompressionJob, CompressionQueue};
use crate::commands::import_media_rescue::old_import_dir;
use crate::commands::sync::SyncInProgressGuard;
use crate::ops::export::TransferProgress;
use crate::ops::import::{AppleJournalImportPreview, ImportEnv, VideoToCompress};
use crate::ops::transfer::TransferControl;
use crate::video_backend::{transcode_availability, TranscodeAvailability};
use crate::{AppState, EncryptionKeyState, GDriveSessionState};

pub use crate::ops::import::{AppleJournalImportOptions, ImportFormat, ImportMode, ImportSummary};

/// Progress event emitted on the Tauri event bus while `import_data` runs.
const IMPORT_PROGRESS_EVENT: &str = "import:progress";

#[derive(Debug, Clone, Serialize)]
struct ImportProgress {
    percent: u8,
    phase: &'static str,
}

/// Reports as `import:progress` events.
struct ImportEvents<'a, R: Runtime>(&'a AppHandle<R>);

impl<R: Runtime> TransferProgress for ImportEvents<'_, R> {
    fn report(&self, percent: u8, phase: &'static str) {
        if let Err(e) = self
            .0
            .emit(IMPORT_PROGRESS_EVENT, ImportProgress { percent, phase })
        {
            log::warn!("emit import:progress failed: {e}");
        }
    }
}

/// Holds back the last report, "done", so that the imported videos are queued
/// before the frontend hears that the import is over.
struct UntilDone<'a> {
    events: &'a dyn TransferProgress,
    done: Cell<Option<u8>>,
}

impl TransferProgress for UntilDone<'_> {
    fn report(&self, percent: u8, phase: &'static str) {
        if phase == "done" {
            self.done.set(Some(percent));
        } else {
            self.events.report(percent, phase);
        }
    }
}

impl UntilDone<'_> {
    /// Send what was held back. Some imports end without a "done".
    fn finish(self) {
        if let Some(percent) = self.done.get() {
            self.events.report(percent, "done");
        }
    }
}

/// `<app data>/media`, where every other attachment lives. Deliberately not a
/// setting: the webview can write any setting and must not be able to choose
/// where an import writes.
fn app_media_root<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let media_root = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?
        .join("media");
    std::fs::create_dir_all(&media_root).map_err(|e| format!("create media folder: {e}"))?;
    Ok(media_root)
}

/// Hand the imported videos to the background worker. Their rows were already
/// flagged `awaiting_compression` in the import transaction; if the queue is
/// unavailable (tests) the resume sweep after the next unlock picks them up
/// instead, so the hold is never permanent.
fn enqueue_import_video_compression<R: Runtime>(app: &AppHandle<R>, videos: Vec<VideoToCompress>) {
    if videos.is_empty() {
        return;
    }
    let Some(queue) = app.try_state::<Arc<CompressionQueue>>() else {
        return;
    };
    for video in videos {
        queue.enqueue(CompressionJob {
            media_id: video.media_id,
            src_path: video.src_path,
            mode: video.mode,
        });
    }
}

/// **Why `async fn` + `spawn_blocking`?** Tauri 2 runs non-async commands on
/// the main thread. Folder/ZIP import (and Apple Journal staging) can take
/// seconds and would freeze the WebView IPC loop — progress events never
/// paint and the window stops responding. Same pattern as `sync_now` /
/// `uninstall_preview`.
///
/// "Replace all" with a full backup disconnects sync. It waits for a running
/// cycle, which would go on writing into the folder it began with, and then
/// drops what lives outside the database: the Drive session and the AI providers.
#[tauri::command]
pub async fn import_data<R: Runtime>(
    app: AppHandle<R>,
    src: String,
    format: ImportFormat,
    mode: ImportMode,
    journal_id: Option<String>,
    options: Option<AppleJournalImportOptions>,
) -> Result<ImportSummary, String> {
    let _sync_guard = match mode {
        ImportMode::MergeNewer => None,
        ImportMode::ReplaceAll => Some(
            SyncInProgressGuard::acquire_waiting(Duration::from_secs(600))
                .await
                .ok_or("Sync kept running for over 10 minutes, so nothing was imported.")?,
        ),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let key_state = app.state::<EncryptionKeyState>();
        let media_root = app_media_root(&app)?;
        let events = ImportEvents(&app);
        let progress = UntilDone {
            events: &events,
            done: Cell::new(None),
        };
        let (summary, videos) = crate::ops::import::import_data_inner_with_options(
            ImportEnv {
                media_root: &media_root,
                // In one transaction and without a stop: all or nothing.
                control: TransferControl {
                    progress: Some(&progress),
                    cancel: None,
                    ..Default::default()
                },
                lost_import_dir: Some(&old_import_dir()),
                // Only the Apple Journal import compresses videos, and the first
                // check can take seconds on Linux.
                transcode_videos: format == ImportFormat::AppleJournalFolder
                    && transcode_availability() == TranscodeAvailability::Available,
            },
            &state,
            &key_state,
            src,
            format,
            mode,
            journal_id,
            options,
        )?;
        if summary.sync_off {
            if let Some(session) = app.try_state::<GDriveSessionState>() {
                session.clear();
            }
            super::crypto::reload_ai_slots(&app);
        }
        enqueue_import_video_compression(&app, videos);
        progress.finish();
        Ok(summary)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// **Why `async fn` + `spawn_blocking`?** Preview walks the export and builds
/// Yjs on the same sync path as import. A sync command freezes the window
/// for the whole scan.
#[tauri::command]
pub async fn preview_apple_journal_import<R: Runtime>(
    app: AppHandle<R>,
    src: String,
    options: Option<AppleJournalImportOptions>,
) -> Result<AppleJournalImportPreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let key_state = app.state::<EncryptionKeyState>();
        crate::ops::import::preview_apple_journal_import_inner(
            Some(&ImportEvents(&app)),
            &state,
            &key_state,
            src,
            options,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Ask the user where to save an Apple Journal import report and write it there;
/// see [`crate::ops::import::write_apple_journal_import_report_inner`]. Returns
/// `false` on a cancel.
/// Refuses while the app is locked, before the dialog opens and again after it.
#[tauri::command]
pub async fn write_apple_journal_import_report(
    window: tauri::Window,
    app: AppHandle,
    key_state: tauri::State<'_, EncryptionKeyState>,
    source: String,
    text: String,
) -> Result<bool, String> {
    key_state.with_key(|_key| Ok(()))?;
    let Some(dest) = ask_save_path(
        window,
        None,
        "memlore-apple-journal-import-report.txt",
        Some(("Text", "txt")),
    )
    .await?
    else {
        return Ok(false);
    };
    write_report_to_chosen_path(&app, &key_state, &source, &dest, &text)?;
    Ok(true)
}

/// The part after the dialog. Checks the lock again: the app can lock while the
/// dialog is open.
fn write_report_to_chosen_path<R: Runtime>(
    app: &AppHandle<R>,
    key_state: &EncryptionKeyState,
    source: &str,
    dest: &str,
    text: &str,
) -> Result<(), String> {
    key_state.with_key(|_key| Ok(()))?;
    // The writer trims the path. Without the space it could be another file,
    // which the OS never asked about.
    if dest != dest.trim() {
        return Err("The file name must not end with a space".to_string());
    }
    #[cfg(windows)]
    super::media::check_windows_page_export(dest, &["txt"])?;
    let media_root = app_media_root(app)?;
    crate::ops::import::write_apple_journal_import_report_inner(
        source,
        dest,
        text.as_bytes(),
        Some(&media_root),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::test_support::mock_app::{guard_app_data_dir, mock_app};

    fn write_minimal_apple_export(root: &Path) {
        fs::create_dir_all(root.join("Entries")).unwrap();
        fs::create_dir_all(root.join("Resources")).unwrap();
        fs::write(
            root.join("index.html"),
            r#"<!DOCTYPE html><html><body><p><a href="Entries/2024-03-01.html">2024-03-01.html</a></p></body></html>"#,
        )
        .unwrap();
        image::RgbImage::new(16, 12)
            .save(root.join("Resources/photo.png"))
            .unwrap();
        fs::write(
            root.join("Resources/photo.json"),
            r#"{"date":1,"placeName":"Park","visits":[{"placeName":"Park","latitude":10.5,"longitude":106.7,"city":"Saigon"}]}"#,
        )
        .unwrap();
        fs::write(
            root.join("Entries/2024-03-01.html"),
            r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title></head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="assetGrid"><div class="gridItem assetType_photo "><img class="asset_image" src="../Resources/photo.png"></div><div class="gridItem assetType_map "><img class="asset_image" src="../Resources/photo.png"></div></div>
<div class="title">Worker</div>
<div class="bodyText">synthetic body</div>
</body></html>
"#,
        )
        .unwrap();
    }

    #[test]
    fn apple_import_runs_on_blocking_worker_without_deadlock() {
        let app = mock_app();
        // The guard deletes this folder: never let it be a real vault's.
        let data_dir = app.path().app_data_dir().unwrap();
        assert!(
            data_dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("app.memlore.mock-app-")),
            "not a mock app data dir: {data_dir:?}"
        );
        let _data_dir = guard_app_data_dir(&app);
        app.state::<EncryptionKeyState>()
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path());
        let journal = {
            let state = app.state::<AppState>();
            let conn = state.lock().unwrap();
            crate::db::list_journals(&conn, None).unwrap()[0].id.clone()
        };

        let summary = tauri::async_runtime::block_on(import_data(
            app.handle().clone(),
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            Some(journal),
            None,
        ))
        .expect("worker import");
        assert_eq!(summary.imported, 1);
    }

    // The OS asked about the name the user typed, so no other file may change.
    #[test]
    fn a_report_leaves_the_file_when_locked_or_named_with_a_space_at_the_end() {
        let app = mock_app();
        let _data_dir = guard_app_data_dir(&app);
        // Not the system's temp folder: on Windows it is inside AppData.
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("memlore_test_")
            .tempdir_in(home)
            .unwrap();
        let source = dir.path().join("export");
        fs::create_dir(&source).unwrap();
        let report = dir.path().join("report.txt");
        fs::write(&report, "old").unwrap();
        let report_path = report.to_str().unwrap();
        let key_state = app.state::<EncryptionKeyState>();
        let save = |dest: &str| {
            let source = source.to_str().unwrap();
            write_report_to_chosen_path(app.handle(), &key_state, source, dest, "new")
        };

        let err = save(report_path).unwrap_err();
        assert!(err.to_lowercase().contains("locked"), "got: {err}");
        assert_eq!(fs::read_to_string(&report).unwrap(), "old");

        key_state
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        let err = save(&format!("{report_path} ")).unwrap_err();
        assert!(err.contains("space"), "got: {err}");
        assert_eq!(fs::read_to_string(&report).unwrap(), "old");

        save(report_path).unwrap();
        assert_eq!(fs::read_to_string(&report).unwrap(), "new");
    }
}

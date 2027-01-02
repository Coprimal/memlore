//! Tauri commands of the export. The work is in [`crate::ops::export`]; this
//! file keeps what is the desktop's: the `export:progress` event, the app
//! version and the store of the cloud credentials.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use crate::commands::save_dialog::ask_folder;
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

/// Held by the running export. Two at the same time would pick the same free
/// file name.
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

/// The folder the user chose for exports in this run; `None` before the first
/// choice. Only [`pick_export_folder`] sets it: the page never names a folder.
#[derive(Default)]
pub struct ExportFolder(pub(crate) Mutex<Option<PathBuf>>);

/// The chosen folder, else Downloads, else none.
fn current_folder<R: Runtime>(
    app: &AppHandle<R>,
    folder: &ExportFolder,
) -> Result<Option<PathBuf>, String> {
    let chosen = folder.0.lock().map_err(|e| e.to_string())?.clone();
    Ok(chosen.or_else(|| app.path().download_dir().ok()))
}

/// The folder the next export goes to, for display.
#[tauri::command]
pub fn get_export_folder<R: Runtime>(
    app: AppHandle<R>,
    folder: State<'_, ExportFolder>,
) -> Result<Option<String>, String> {
    let folder = current_folder(&app, &folder)?;
    Ok(folder.map(|folder| folder.to_string_lossy().into_owned()))
}

/// Ask the user for the folder of the next exports. Returns it for display;
/// `None` is a cancel and keeps the folder. Refuses while the app is locked,
/// before the dialog opens and again after it.
#[tauri::command]
pub async fn pick_export_folder(
    window: tauri::Window,
    app: AppHandle,
    key_state: State<'_, EncryptionKeyState>,
    folder: State<'_, ExportFolder>,
) -> Result<Option<String>, String> {
    key_state.with_key(|_key| Ok(()))?;
    let chosen = ask_folder(window, current_folder(&app, &folder)?).await?;
    if let Some(chosen) = &chosen {
        keep_export_folder(&key_state, &folder, chosen)?;
    }
    Ok(chosen)
}

/// The part after the dialog. Checks the lock again: the app can lock while the
/// dialog is open.
fn keep_export_folder(
    key_state: &EncryptionKeyState,
    folder: &ExportFolder,
    chosen: &str,
) -> Result<(), String> {
    key_state.with_key(|_key| Ok(()))?;
    *folder.0.lock().map_err(|e| e.to_string())? = Some(PathBuf::from(chosen));
    Ok(())
}

/// The file of an export on `date` (`YYYY-MM-DD`): the first free name, because
/// no dialog asks about replacing a file here.
fn export_file_path(
    folder: Option<&Path>,
    format: &ExportFormat,
    date: &str,
) -> Result<String, String> {
    let folder = folder.ok_or("Choose a folder for the export first")?;
    let ending = match format {
        ExportFormat::MemloreJson => "memlore.zip",
        ExportFormat::Markdown | ExportFormat::PlainText => "zip",
    };
    let mut number = 1;
    loop {
        let suffix = match number {
            1 => String::new(),
            _ => format!("-{number}"),
        };
        let name = format!("memlore-export-{date}{suffix}.{ending}");
        let path = folder.join(&name);
        // The Markdown export writes the `.tmp` file first and overwrites it.
        if is_free(&path)? && is_free(&folder.join(name + ".tmp"))? {
            return path
                .into_os_string()
                .into_string()
                .map_err(|_| "The name of the export folder is not valid Unicode".to_string());
        }
        number += 1;
    }
}

/// A broken link counts as taken. An error other than "not found" stops the
/// export: nobody knows then whether a file is there.
fn is_free(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("Cannot read the export folder: {e}")),
    }
}

/// What the page gets when the system does not let Memlore write to the export
/// folder; it has a text for it (`ExportModal.tsx`).
const FOLDER_REFUSED: &str = "EXPORT_FOLDER_REFUSED";

/// The system's own words only go to the log. Matched by number, because the
/// text is in the system's language: access denied or a read-only disk, while
/// the engine makes the new file.
fn page_error(error: String) -> String {
    let codes: &[u8] = if cfg!(windows) {
        &[5, 19, 65]
    } else {
        &[1, 13, 30]
    };
    let refused = error.starts_with("Failed to create ")
        && codes
            .iter()
            .any(|code| error.ends_with(&format!("(os error {code})")));
    if !refused {
        return error;
    }
    log::warn!("export: {error}");
    FOLDER_REFUSED.to_string()
}

/// Where the next export goes. Looks into the folder, which can be on a network
/// share: refuses while the app is locked, before that.
fn next_export_path<R: Runtime>(
    app: &AppHandle<R>,
    key_state: &EncryptionKeyState,
    folder: &ExportFolder,
    format: &ExportFormat,
) -> Result<String, String> {
    key_state.with_key(|_key| Ok(()))?;
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    export_file_path(current_folder(app, folder)?.as_deref(), format, &date)
}

/// Export journal data to a new file in the export folder
/// ([`get_export_folder`]).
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
    folder: State<'_, ExportFolder>,
    last_export: State<'_, LastExportPath>,
    format: Option<ExportFormat>,
    scope: Option<ExportScope>,
) -> Result<ExportSummary, String> {
    let _running = begin_export()?;
    let format = format.unwrap_or_default();
    let dest = next_export_path(&app, &key_state, &folder, &format)?;
    let scope = scope.unwrap_or_default();
    export_data_to(&app, &state, &key_state, &last_export, dest, format, scope)
}

/// [`export_data`] to the file `dest`. The caller holds [`begin_export`].
pub(crate) fn export_data_to<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    last_export: &LastExportPath,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
) -> Result<ExportSummary, String> {
    let dest_path = PathBuf::from(&dest);
    let summary = crate::ops::export::export_data_after_catchup_guard(
        Some(&ExportEvents(app)),
        state,
        key_state,
        dest,
        format,
        scope,
        env!("CARGO_PKG_VERSION"),
        &DesktopCredentialStore,
        Some(&QUITTING),
    )
    .map_err(page_error)?;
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

/// Package frontend-rendered Markdown into a new zip in the export folder; see
/// [`crate::ops::export::write_markdown_zip`]. Behind the same unlock gate as
/// `export_data`.
#[tauri::command(async)]
pub fn write_markdown_zip<R: Runtime>(
    app: AppHandle<R>,
    key_state: State<'_, EncryptionKeyState>,
    folder: State<'_, ExportFolder>,
    last_export: State<'_, LastExportPath>,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let _running = begin_export()?;
    let dest = next_export_path(&app, &key_state, &folder, &ExportFormat::Markdown)?;
    write_markdown_zip_to(&app, &key_state, &last_export, dest, entries)
}

/// [`write_markdown_zip`] to the file `dest`. The caller holds [`begin_export`].
pub(crate) fn write_markdown_zip_to<R: Runtime>(
    app: &AppHandle<R>,
    key_state: &EncryptionKeyState,
    last_export: &LastExportPath,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let dest_path = PathBuf::from(&dest);
    let count = write_markdown_zip_unlocked(key_state, &ExportEvents(app), dest, entries)
        .map_err(page_error)?;
    if let Ok(mut last) = last_export.0.lock() {
        *last = Some(dest_path);
    }
    Ok(count)
}

/// Refuses while the app is locked or quits, before anything is written.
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

    /// The start of the text and the number are the engine's and the system's.
    #[cfg(unix)]
    #[test]
    fn a_folder_the_system_refuses_has_its_own_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let mode = |mode| {
            std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode)).unwrap();
        };
        let dest = dir.path().join("x.zip").to_string_lossy().into_owned();
        let write = || crate::ops::export::write_markdown_zip(&Unwatched, dest.clone(), vec![]);
        mode(0o555);
        let error = write().unwrap_err();
        mode(0o755);
        assert_eq!(page_error(error), FOLDER_REFUSED);
        let other = "Failed to create export file: No space left on device (os error 28)";
        assert_eq!(page_error(other.to_string()), other);
    }

    #[test]
    fn reveal_has_no_path_before_an_export() {
        assert!(last_export_path(&LastExportPath::default()).is_err());
    }

    #[test]
    fn the_export_folder_stays_when_the_app_locked_behind_the_dialog() {
        let folder = ExportFolder::default();
        let kept = || folder.0.lock().unwrap().clone();

        let err = keep_export_folder(&EncryptionKeyState::new(), &folder, "/new").unwrap_err();
        assert!(err.to_lowercase().contains("locked"), "got: {err}");
        assert_eq!(kept(), None);

        let unlocked = EncryptionKeyState::new();
        unlocked
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        keep_export_folder(&unlocked, &folder, "/new").unwrap();
        assert_eq!(kept(), Some(PathBuf::from("/new")));
    }

    // No dialog asks here, so an export never replaces a file, nor the `.tmp`
    // file the Markdown export writes first.
    #[test]
    fn an_export_takes_the_first_free_name() {
        use ExportFormat::{Markdown, MemloreJson, PlainText};

        let dir = tempfile::tempdir().unwrap();
        let next = |format| {
            let path = export_file_path(Some(dir.path()), &format, "2027-01-02").unwrap();
            let path = PathBuf::from(path);
            assert_eq!(path.parent(), Some(dir.path()));
            path.file_name().unwrap().to_str().unwrap().to_owned()
        };
        let take = |name: &str| std::fs::write(dir.path().join(name), b"x").unwrap();

        assert_eq!(next(MemloreJson), "memlore-export-2027-01-02.memlore.zip");
        assert_eq!(next(PlainText), "memlore-export-2027-01-02.zip");

        take("memlore-export-2027-01-02.zip");
        assert_eq!(next(Markdown), "memlore-export-2027-01-02-2.zip");
        take("memlore-export-2027-01-02-2.zip.tmp");
        assert_eq!(next(Markdown), "memlore-export-2027-01-02-3.zip");
        // The other ending has its own names.
        assert_eq!(next(MemloreJson), "memlore-export-2027-01-02.memlore.zip");

        assert!(export_file_path(None, &MemloreJson, "2027-01-02").is_err());
    }

    // An export folder can be on a network share, which Windows signs in to: a
    // locked app must not touch it.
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

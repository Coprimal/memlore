//! Statistics export — universal byte sink for files the frontend builds: the
//! statistics, the recovery sheet and one entry as Markdown.
//!
//! The frontend hands over the finished bytes and a suggested file name. Rust
//! opens the save dialog and writes only to the path the user picked there, so
//! the page never names one. Keeping the writer here also means we don't need
//! to ship `tauri-plugin-fs` or widen frontend filesystem permissions.

use std::fs;

use tauri::State;
use zeroize::Zeroizing;

use super::save_dialog::ask_save_path;
use crate::{AppState, EncryptionKeyState};

/// The file types the callers save.
const EXPORT_EXTENSIONS: [&str; 7] = ["csv", "json", "html", "png", "pdf", "zip", "md"];

/// The ending of a suggested `file_name`, if it is one the callers use.
fn export_extension(file_name: &str) -> Result<&'static str, String> {
    let ending = file_name.rsplit_once('.').map_or("", |(_, ending)| ending);
    EXPORT_EXTENSIONS
        .into_iter()
        .find(|allowed| *allowed == ending)
        .ok_or_else(|| {
            format!(
                "The file name must end in {}: {file_name}",
                EXPORT_EXTENSIONS.join(", ")
            )
        })
}

/// Ask the user where to save `bytes`, with `file_name` as the suggestion, and
/// write them there. Returns the path for display, `None` on a cancel.
///
/// Errors are surfaced as plain `String`s so the frontend can render
/// them inline in the export modal.
///
/// Refuses while the app is locked, before the dialog opens and again after it.
/// The recovery sheet of a first setup passes: its key is already set.
#[tauri::command]
pub async fn export_stats_file(
    window: tauri::Window,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    file_name: String,
    bytes: Vec<u8>,
) -> Result<Option<String>, String> {
    // The recovery sheet holds the 24 words: wiped when this command ends, also
    // on a cancel or an error. Only partly: the page and the IPC layer that
    // decoded the call have copies of their own.
    let bytes = Zeroizing::new(bytes);
    super::media::require_media_unlocked(&*state.lock()?, &key_state)?;
    let extension = export_extension(&file_name)?;
    let label = match extension {
        "md" => "Markdown".to_string(),
        other => other.to_uppercase(),
    };
    let chosen = ask_save_path(window, None, &file_name, Some((&label, extension))).await?;
    if let Some(path) = &chosen {
        export_stats_file_inner(&state, &key_state, path, &bytes)?;
    }
    Ok(chosen)
}

/// Writes to `path` exactly as the dialog returned it: a trimmed name could be
/// another file, which the OS never asked about. The command refuses an empty
/// path (defensive — a programmer mistake should not silently produce a file at
/// `cwd`).
fn export_stats_file_inner(
    state: &AppState,
    key_state: &EncryptionKeyState,
    path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    super::media::require_media_unlocked(&*state.lock()?, key_state)?;
    if path.trim().is_empty() {
        return Err("Export path is empty".to_string());
    }
    #[cfg(windows)]
    super::media::check_windows_page_export(path, &EXPORT_EXTENSIONS)?;

    fs::write(path, bytes).map_err(|e| format!("Failed to write {path}: {e}"))
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn state(mode: crate::db::EncryptionMode) -> AppState {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        crate::db::set_encryption_mode(&conn, mode).unwrap();
        AppState::new(conn)
    }

    #[test]
    fn rejects_an_empty_path() {
        let state = state(crate::db::EncryptionMode::Unset);
        for path in ["", "   "] {
            let err = export_stats_file_inner(&state, &EncryptionKeyState::new(), path, b"x")
                .unwrap_err();
            assert!(err.to_lowercase().contains("empty"));
        }
    }

    // The page supplies the name and the bytes: no program, script or profile.
    #[test]
    fn refuses_a_name_that_is_not_an_export() {
        for name in ["x.cmd", "x", ".zshrc", "x.pdf.exe", ""] {
            assert!(export_extension(name).is_err(), "{name:?}");
        }
        assert_eq!(export_extension("2024-01-15-a.b.md"), Ok("md"));
    }

    /// The app can lock while the dialog is open: a locked app must not touch
    /// the chosen path.
    #[test]
    fn writes_nothing_while_the_app_is_locked() {
        let state = state(crate::db::EncryptionMode::Password);
        // Not the system's temp folder: on Windows it is inside AppData.
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("memlore_test_")
            .tempdir_in(home)
            .unwrap();
        let dest = dir.path().join("sheet.pdf");
        let path = dest.to_str().unwrap();

        let locked = EncryptionKeyState::new();
        let err = export_stats_file_inner(&state, &locked, path, b"x").unwrap_err();
        assert!(err.to_lowercase().contains("locked"), "got: {err}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let unlocked = EncryptionKeyState::new();
        unlocked
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        export_stats_file_inner(&state, &unlocked, path, b"x").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"x");
    }
}

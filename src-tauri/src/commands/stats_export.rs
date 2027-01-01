//! Statistics export — universal byte sink for files chosen via the
//! native save dialog on the frontend.
//!
//! The frontend builds the entire payload (CSV / JSON / HTML / PNG zip
//! / PDF) and hands the resulting bytes plus the user-selected path to
//! this command. Keeping the writer here means we don't need to ship
//! `tauri-plugin-fs` or widen frontend filesystem permissions just to
//! drop a file the user explicitly picked.

use std::fs;
use std::path::Path;

use tauri::State;

use crate::{AppState, EncryptionKeyState};

/// Write the supplied bytes to `path`, creating parent directories
/// as needed.
///
/// Errors are surfaced as plain `String`s so the frontend can render
/// them inline in the export modal. The command refuses an empty path
/// (defensive — the Tauri dialog should never return one, but a
/// programmer mistake should not silently produce a file at `cwd`).
///
/// Refuses while the app is locked, before anything touches the path the page
/// named. The recovery sheet of a first setup passes: its key is already set.
#[tauri::command]
pub fn export_stats_file(
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    path: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    export_stats_file_inner(&state, &key_state, &path, &bytes)
}

fn export_stats_file_inner(
    state: &AppState,
    key_state: &EncryptionKeyState,
    path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    super::media::require_media_unlocked(&*state.lock()?, key_state)?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Export path is empty".to_string());
    }
    // Every format the callers offer in their save dialog.
    #[cfg(windows)]
    super::media::check_windows_page_export(
        trimmed,
        &["csv", "json", "html", "png", "pdf", "zip", "md"],
    )?;

    let p = Path::new(trimmed);

    // Create parent directories if missing. The Tauri save dialog
    // always returns a full path inside an existing directory, but a
    // user pasting a custom path through future UI affordances might
    // not — and `fs::write` would fail with a confusing "No such file
    // or directory" otherwise.
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
        }
    }

    fs::write(p, bytes).map_err(|e| format!("Failed to write {}: {e}", p.display()))?;
    Ok(())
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

    /// The page names the path and supplies the bytes: a locked app must not
    /// touch it.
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

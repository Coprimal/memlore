//! The way on from the "Unlock file needs repair" page.

use tauri::{AppHandle, Manager, Runtime, State};

use crate::EncryptionKeyState;

/// Set the journal with the damaged boot file aside; see
/// `memlore_engine::vault::set_aside::set_journal_aside`, which asks the boot
/// file itself. The page restarts the app afterwards: this process still holds
/// the start-up state of the old journal.
#[tauri::command]
pub fn set_journal_aside<R: Runtime>(
    app: AppHandle<R>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<(), String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    memlore_engine::vault::set_aside::set_journal_aside(&data_dir.join("memlore.db"), &key_state)
        .map(|_| ())
}

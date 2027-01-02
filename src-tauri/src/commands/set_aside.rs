//! The way on from the "Unlock file needs repair" page.

use std::sync::Mutex;

use tauri::{AppHandle, Manager, Runtime, State};

use crate::{EncryptionKeyState, StartupMode};

/// Set the journal with the damaged boot file aside; see
/// `memlore_engine::vault::set_aside::set_journal_aside`, which asks the boot
/// file itself. The page restarts the app afterwards: this process still holds
/// the start-up state of the old journal.
///
/// Refused unless this process started into that page: a lock leaves the real
/// database open, and its files must not move then, whatever the boot file says.
#[tauri::command]
pub fn set_journal_aside<R: Runtime>(
    app: AppHandle<R>,
    key_state: State<'_, EncryptionKeyState>,
    startup_mode: State<'_, Mutex<StartupMode>>,
) -> Result<(), String> {
    // Held to the end: a recovery with the words changes it when it is done.
    let startup_mode = startup_mode.lock().map_err(|e| e.to_string())?;
    if *startup_mode != StartupMode::BootFileCorrupt {
        return Err("Memlore did not start with a damaged boot file".to_string());
    }
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    memlore_engine::vault::set_aside::set_journal_aside(&data_dir.join("memlore.db"), &key_state)
        .map(|_| ())
}

/// Whether that page shows because the unlock file is missing, not damaged: then
/// the 24 words have nothing to open.
#[tauri::command]
pub fn is_boot_file_missing<R: Runtime>(
    app: AppHandle<R>,
    startup_mode: State<'_, Mutex<StartupMode>>,
) -> Result<bool, String> {
    if *startup_mode.lock().map_err(|e| e.to_string())? != StartupMode::BootFileCorrupt {
        return Ok(false);
    }
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    let boot_path = memlore_engine::utils::boot_file::boot_path(&data_dir.join("memlore.db"));
    Ok(matches!(
        std::fs::symlink_metadata(boot_path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mock_app::{guard_app_data_dir, mock_app};

    #[test]
    fn only_an_app_that_started_with_a_damaged_boot_file_sets_aside() {
        // As after a lock: no key, and the start was a normal one.
        let app = mock_app();
        let data_dir = guard_app_data_dir(&app);
        let boot_path = data_dir.0.join("memlore.db.boot");
        std::fs::write(data_dir.0.join("memlore.db"), "a journal").unwrap();
        std::fs::write(&boot_path, "mode=password\n").unwrap();
        let set_aside = || set_journal_aside(app.handle().clone(), app.state(), app.state());

        assert!(set_aside().is_err());
        assert!(boot_path.exists() && data_dir.0.join("memlore.db").exists());

        let is_missing = || is_boot_file_missing(app.handle().clone(), app.state()).unwrap();
        *app.state::<Mutex<StartupMode>>().lock().unwrap() = StartupMode::BootFileCorrupt;
        assert!(!is_missing());
        set_aside().unwrap();
        assert!(is_missing());
        assert!(!boot_path.exists() && !data_dir.0.join("memlore.db").exists());
    }
}

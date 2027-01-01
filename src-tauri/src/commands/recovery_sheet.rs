//! Tauri commands of the recovery sheet. The work is in
//! [`crate::ops::recovery_sheet`]; its module docs say why no command here may
//! ever read a mnemonic from the DB or the boot file.

use tauri::State;

use crate::{AppState, EncryptionKeyState};

/// Render a printable recovery sheet (PDF bytes) for `mnemonic`; see
/// [`crate::ops::recovery_sheet::render_recovery_sheet`].
#[tauri::command]
pub fn render_recovery_sheet(mnemonic: String) -> Result<Vec<u8>, String> {
    crate::ops::recovery_sheet::render_recovery_sheet(mnemonic)
}

/// Decode a recovery phrase from an image of its QR code; see
/// [`crate::ops::recovery_sheet::decode_recovery_qr_image`].
#[tauri::command]
pub fn decode_recovery_qr_image(image_bytes: Vec<u8>) -> Result<String, String> {
    crate::ops::recovery_sheet::decode_recovery_qr_image(image_bytes)
}

/// Decode a recovery phrase from a picked recovery-sheet PDF or QR image. Only
/// the phrase crosses the IPC boundary, never the file's bytes; see
/// [`crate::ops::recovery_sheet::decode_recovery_qr_file`].
///
/// Refuses while the app is locked, before anything touches the path. A new
/// device has no password and no key yet when it joins a vault, and passes.
// TODO(later): the page still names the path, see docs/LATER.md ("BEFORE OR
// SOON AFTER THE FIRST WINDOWS RELEASE").
#[tauri::command]
pub fn decode_recovery_qr_file(
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    path: String,
) -> Result<String, String> {
    super::media::require_media_unlocked(&*state.lock()?, &key_state)?;
    crate::ops::recovery_sheet::decode_recovery_qr_file(path)
}

#[cfg(test)]
mod tests {
    use tauri::Manager;

    use super::*;
    use crate::db::EncryptionMode;
    use crate::test_support::mock_app::mock_app;

    #[test]
    fn a_locked_app_reads_no_qr_file_but_a_new_device_does() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("sheet.pdf").to_string_lossy().into_owned();
        let app = mock_app();
        let decode = |mode| {
            crate::db::set_encryption_mode(&app.state::<AppState>().lock().unwrap(), mode).unwrap();
            decode_recovery_qr_file(app.state(), app.state(), missing.clone()).unwrap_err()
        };

        let err = decode(EncryptionMode::Password);
        assert!(err.contains("locked"), "got: {err}");
        let err = decode(EncryptionMode::Unset);
        assert!(err.contains("Could not open image"), "got: {err}");
    }
}

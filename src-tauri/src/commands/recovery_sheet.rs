//! Tauri commands of the recovery sheet. The work is in
//! [`crate::ops::recovery_sheet`]; its module docs say why no command here may
//! ever read a mnemonic from the DB or the boot file.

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
#[tauri::command]
pub fn decode_recovery_qr_file(path: String) -> Result<String, String> {
    crate::ops::recovery_sheet::decode_recovery_qr_file(path)
}

//! Files of iCloud Drive that are not on this Mac.

use std::path::Path;

use objc2_foundation::{NSFileManager, NSURL};

/// Ask iCloud to download `file` and return at once. On macOS 13 a stub
/// (`.<name>.icloud`) is in its place until it has come; `file` is the real name.
pub fn start_download(file: &Path) -> Result<(), String> {
    let url = NSURL::from_file_path(file).ok_or("not a path")?;
    NSFileManager::defaultManager()
        .startDownloadingUbiquitousItemAtURL_error(&url)
        .map_err(|e| e.localizedDescription().to_string())
}

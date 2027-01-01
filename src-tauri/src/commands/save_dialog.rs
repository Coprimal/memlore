//! The OS dialogs of the exports, opened in Rust: the page sends a name or an
//! id, never a path, so it cannot choose where a file is written.
//!
//! What `tauri-plugin-dialog` 2.7.0 does (its `desktop.rs` and `commands.rs`):
//! - The callback form sends the dialog to the main thread by itself and calls
//!   back from a thread of its own. If the event loop is gone, the callback is
//!   dropped, and the closed channel becomes an error here.
//! - The page's `save()` sets the parent window on every desktop OS and passes a
//!   bare name on as the file name, without a folder. So does this file.
//! - It returns the path the dialog gave and adds no ending to it.

use std::path::PathBuf;

use tauri::utils::config::BundleType;
use tauri::{Manager, Runtime, Window};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::oneshot;

use crate::ops::media::windows_cache_filename;

/// The name the page or the database gives, as one file name of this OS.
pub(super) fn suggested_name(name: &str) -> String {
    let name = if cfg!(windows) {
        windows_cache_filename(name)
    } else {
        name.replace(['/', '\0'], "_")
    };
    match name.as_str() {
        "" | "." | ".." => "_".to_owned(),
        _ => name,
    }
}

/// Where a save dialog starts; `None` leaves it to the OS.
///
/// Without a folder the dialog of the Linux AppImage starts in its working
/// directory. That is the read-only mount of the app itself, where nothing can
/// be saved.
fn start_folder(
    package: Option<BundleType>,
    downloads: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    (package == Some(BundleType::AppImage))
        .then(|| downloads.or(home))
        .flatten()
}

/// Ask the user where to save a file called `name`. `None` is a cancel.
///
/// `filter` is a label and a file ending. Callers check the app lock before and
/// again after this: the app can lock while the dialog is open. They hold no
/// database guard meanwhile.
pub(super) async fn ask_save_path<R: Runtime>(
    window: Window<R>,
    title: Option<&str>,
    name: &str,
    filter: Option<(&str, &str)>,
) -> Result<Option<String>, String> {
    let mut dialog = window
        .dialog()
        .file()
        .set_parent(&window)
        .set_file_name(suggested_name(name));
    let folders = window.path();
    if let Some(folder) = start_folder(
        tauri::utils::platform::bundle_type(),
        folders.download_dir().ok(),
        folders.home_dir().ok(),
    ) {
        dialog = dialog.set_directory(folder);
    }
    if let Some(title) = title {
        dialog = dialog.set_title(title);
    }
    if let Some((label, extension)) = filter {
        dialog = dialog.add_filter(label, &[extension]);
    }
    let (answer, answered) = oneshot::channel();
    dialog.save_file(move |path| {
        let _ = answer.send(path);
    });
    chosen_path(answered.await)
}

/// Ask the user for a folder, starting in `start`. `None` is a cancel.
pub(super) async fn ask_folder<R: Runtime>(
    window: Window<R>,
    start: Option<PathBuf>,
) -> Result<Option<String>, String> {
    let mut dialog = window.dialog().file().set_parent(&window);
    if let Some(start) = start.filter(|start| start.is_dir()) {
        dialog = dialog.set_directory(start);
    }
    let (answer, answered) = oneshot::channel();
    dialog.pick_folder(move |path| {
        let _ = answer.send(path);
    });
    chosen_path(answered.await)
}

/// The path of a dialog's answer, exactly as the user chose it.
fn chosen_path(
    answer: Result<Option<FilePath>, oneshot::error::RecvError>,
) -> Result<Option<String>, String> {
    let Some(path) = answer.map_err(|_| "The dialog closed without an answer".to_string())? else {
        return Ok(None);
    };
    let path = path.simplified().into_path().map_err(|e| e.to_string())?;
    path.into_os_string()
        .into_string()
        .map(Some)
        .map_err(|_| "The name of the chosen file or folder is not valid Unicode".to_string())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn a_suggested_name_never_names_a_folder() {
        for name in ["../../.zshrc", "/etc/x.pdf", "a/b.pdf", "..", ""] {
            let suggested = suggested_name(name);
            assert!(!suggested.contains('/'), "{name:?} gave {suggested:?}");
            assert_eq!(
                Path::new(&suggested).file_name(),
                Some(suggested.as_ref()),
                "{name:?}"
            );
        }
        assert_eq!(suggested_name("a/b.pdf"), "a_b.pdf");
    }

    // The sheet with the 24 recovery words could not be saved in the AppImage:
    // the dialog opened in the app's read-only mount.
    #[test]
    fn only_the_appimage_gets_a_start_folder() {
        let downloads = || Some(PathBuf::from("/home/me/Downloads"));
        let home = || Some(PathBuf::from("/home/me"));
        let appimage = || Some(BundleType::AppImage);

        assert_eq!(start_folder(appimage(), downloads(), home()), downloads());
        assert_eq!(start_folder(appimage(), None, home()), home());
        assert_eq!(
            start_folder(Some(BundleType::Deb), downloads(), home()),
            None
        );
        assert_eq!(start_folder(None, downloads(), home()), None);
    }

    // Every save dialog is opened in Rust, so that the page never chooses where a
    // file is written. `dialog:default` would bring its own one back: that set
    // holds `allow-message`, `allow-save` and `allow-open`.
    #[test]
    fn the_page_may_not_open_a_save_dialog() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/default.json")).unwrap();
        let granted: Vec<&str> = capability["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry.as_str().or(entry["identifier"].as_str()).unwrap())
            .filter(|name| name.starts_with("dialog:"))
            .collect();
        assert_eq!(granted, ["dialog:allow-open"]);
    }
}

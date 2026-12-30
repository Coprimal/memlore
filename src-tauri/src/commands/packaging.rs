//! Whether this is the packaged (MSIX, Microsoft Store) Windows build. Its
//! updates, start at login and removal belong to Windows, so the updater, the
//! MCP snippet, the uninstaller and the UI all ask here.

/// Always `false` off Windows and in the NSIS install.
pub(crate) fn is_packaged() -> bool {
    #[cfg(windows)]
    {
        crate::windows::package::is_packaged()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// [`is_packaged`] for the frontend (`usePackagedApp`).
#[tauri::command]
pub fn is_packaged_app() -> bool {
    is_packaged()
}

/// Tell the NSIS uninstaller, at every launch of the packaged build, that this
/// build shares the vault in `app_data`. Without a family name an older marker
/// stays as it is.
#[cfg(windows)]
pub(crate) fn leave_store_marker(app_data: &std::path::Path) {
    if !is_packaged() {
        return;
    }
    let Some(family) = crate::windows::package::package_family_name() else {
        log::warn!("packaging: no package family name, Store marker not written");
        return;
    };
    if let Err(e) = super::uninstall::write_store_marker(app_data, &family) {
        log::warn!("packaging: failed to write the Store marker: {e}");
    }
}

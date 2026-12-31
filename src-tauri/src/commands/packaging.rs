//! Whether this is the packaged (MSIX, Microsoft Store) Windows build. Its
//! updates, start at login and removal belong to Windows, so the updater, the
//! MCP snippet, the uninstaller and the UI all ask here.

/// Whose package this process runs in.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageContext {
    /// No package, or somebody else's: an NSIS install or a portable copy.
    Unpackaged,
    /// Memlore's own.
    Own,
    /// There is a package, but Windows did not say whose. Counts as packaged,
    /// so nothing is updated or erased, but its name never goes in the marker.
    Unknown,
}

/// `holds_exe`: does the package hold the running executable? `None` when that
/// cannot be read.
#[cfg(any(windows, test))]
pub(crate) fn classify(
    in_package: bool,
    holds_exe: impl FnOnce() -> Option<bool>,
) -> PackageContext {
    if !in_package {
        return PackageContext::Unpackaged;
    }
    match holds_exe() {
        Some(true) => PackageContext::Own,
        Some(false) => PackageContext::Unpackaged,
        None => PackageContext::Unknown,
    }
}

/// Always `false` off Windows and in the NSIS install.
pub(crate) fn is_packaged() -> bool {
    #[cfg(windows)]
    {
        crate::windows::package::context() != PackageContext::Unpackaged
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
/// build shares the vault in `app_data`.
#[cfg(windows)]
pub(crate) fn leave_store_marker(app_data: &std::path::Path) {
    if !is_packaged() {
        return;
    }
    let written = match crate::windows::package::package_family_name() {
        Some(family) => super::uninstall::write_store_marker(app_data, &family),
        None => {
            log::warn!("packaging: no package family name");
            super::uninstall::write_unnamed_store_marker(app_data)
        }
    };
    if let Err(e) = written {
        log::warn!("packaging: failed to write the Store marker: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security: a portable copy that took another package's identity for the
    /// Store build's could erase a vault the Store build still uses.
    #[test]
    fn only_the_package_that_holds_the_executable_is_ours() {
        for (in_package, holds_exe, expected) in [
            (false, Some(true), PackageContext::Unpackaged),
            (true, Some(true), PackageContext::Own),
            (true, Some(false), PackageContext::Unpackaged),
            (true, None, PackageContext::Unknown),
        ] {
            assert_eq!(classify(in_package, || holds_exe), expected);
        }
    }
}

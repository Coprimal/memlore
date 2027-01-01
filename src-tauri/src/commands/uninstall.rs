//! Complete local uninstall — erase every on-disk trace of Memlore from the
//! current machine and remove the application itself: the `.app` bundle on
//! macOS, the NSIS install on Windows.
//!
//! # Why a reaper process
//!
//! The command cannot finish the job in-process: on Windows the open SQLCipher
//! handle pins `memlore.db`, and on macOS deleting the still-running `.app`
//! risks a lazy dyld load from a bundle that no longer exists. So
//! [`uninstall_app`] does the bookkeeping in-process (schedulers, Keychain,
//! login item), spawns a detached **reaper** that waits for this PID to exit,
//! and then quits.
//!
//! # Why the reaper takes no files
//!
//! The script is passed on `sh -c` and the targets arrive as `argv`, so nothing
//! this module produces ever lands on disk. An earlier design staged a script
//! and a NUL-separated target list in `std::env::temp_dir()`; on Linux that is
//! `/tmp`, and a local attacker who guessed the PID-derived filename could
//! either plant a symlink before the write or swap the file in the window
//! before `sh` opened it — yielding code execution as the user, and (worse)
//! letting them substitute the target list, which would have voided every
//! guarantee below. `argv` has no such window.
//!
//! # Safety
//!
//! The reaper runs `rm -rf` (or `Directory.Delete`) over whatever we hand it,
//! so the load-bearing code here is [`is_safe_data_path`],
//! [`is_safe_temp_path`] and [`is_safe_bundle_path`]. All three are positive
//! allow-lists: a data target must live under `$HOME`, be at least two
//! components deep below it, and its leaf must be exactly one of the three
//! names the app owns. A temp target must sit directly in the system temp dir
//! and match one of the app's own file-name shapes. A bundle target must be a
//! `*.app` named after the product and must not be an App Translocation mount.
//! On Linux the bundle is the AppImage file, behind [`is_safe_appimage_path`].
//!
//! # Reporting
//!
//! Deletion is retried, then verified. Anything still present is written to
//! `$HOME/memlore-uninstall-failed.log` — the app is gone by then, so a file
//! the user can find is the only channel left. Silence means success.
//!
//! # Out of scope
//!
//! Cloud data (Google Drive appdata, the iCloud/local sync folder) is shared
//! with the user's other devices and is never touched here — Settings → Sync
//! owns that. On Linux a `.deb` install's binary is left in place: removing it
//! correctly means the package manager.
//!
//! # Windows
//!
//! After the data, the reaper runs the installer's own `uninstall.exe /S`, which
//! removes the app, its shortcuts and its Apps & features entry. A copy that was
//! not installed (no matching uninstall entry) stays, and a note says so.
//!
//! The Microsoft Store build shares this vault. While it is installed, the data
//! is kept and only the NSIS install goes: see [`store_build_uses_vault`].
//!
//! The Store build itself is removed by Windows, not from here: its uninstall
//! erases the data and opens Installed apps, and only when no NSIS install is
//! there to use the vault: see [`data_kept`].

use serde::Serialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use tauri::utils::config::BundleType;
use tauri::utils::platform::bundle_type;
use tauri::{AppHandle, Manager};

/// Bundle directory name on macOS. Matches `productName` in `tauri.conf.json`.
const MAC_BUNDLE_NAME: &str = "Memlore.app";

/// Seconds the reaper waits for this process to exit. On timeout it deletes
/// **nothing** and reports — pulling files out from under a live app is worse
/// than an uninstall that visibly did not happen.
const REAPER_WAIT_SECS: u32 = 60;

/// Delete passes. Repeats catch files that `cfprefsd` or the WebKit networking
/// process flush back moments after the app exits.
const REAPER_PASSES: u32 = 3;

/// Written under `$HOME` when the reaper cannot finish. Not localized: nothing
/// is left running to translate it.
const FAILURE_LOG_NAME: &str = "memlore-uninstall-failed.log";

/// Says where a portable copy was left. Not a failure, so not in that log.
const PORTABLE_NOTE_NAME: &str = "memlore-uninstall-note.txt";

/// Minimum number of path components a data target must have *below* `$HOME`.
/// `~/.config/app.memlore` is the shallowest real case (2).
const MIN_DEPTH_BELOW_HOME: usize = 2;

/// What [`uninstall_app`] will erase, for the confirmation dialog.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UninstallPreview {
    /// Absolute data paths that will be deleted, in deletion order.
    pub paths: Vec<String>,
    /// Paths that exist and belong to the app but fail the safety rules, so
    /// they will survive. Non-empty means the wipe is knowingly incomplete —
    /// the UI must say so rather than promise total erasure.
    pub skipped: Vec<String>,
    /// Why the data stays; then `paths` is empty and `skipped` lists it.
    pub data_kept: Option<DataKept>,
    /// Total on-disk size of `paths`.
    pub total_bytes: u64,
    /// The application itself (`.app` bundle, AppImage file or Windows install
    /// folder), when this platform + install can remove it.
    pub app_path: Option<String>,
    /// `true` only when `app_path` is present and can be removed: a writable
    /// parent on macOS, an uninstaller on Windows.
    pub app_removable: bool,
    /// `"macos"` | `"windows"` | `"linux"` | `"other"`.
    pub platform: &'static str,
    /// The command that removes the application itself, when a package manager
    /// owns it (a `.deb` install).
    pub package_manager_hint: Option<String>,
}

/// Why an uninstall on Windows keeps the data.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum DataKept {
    /// The installed Microsoft Store build uses the same vault.
    StoreVersion,
    /// This is the Store build, and the NSIS install uses the same vault.
    InstallerVersion,
    /// This is the Store build, and nothing proves that no NSIS install is
    /// there.
    Unknown,
}

/// Accepted and rejected candidates from one filtering pass.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TargetPlan {
    pub accepted: Vec<PathBuf>,
    /// Existing candidates the allow-list refused. Surfaced, never deleted.
    pub skipped: Vec<PathBuf>,
    /// Set when nothing is accepted because another install needs the data.
    pub kept: Option<DataKept>,
}

/// Refusal when the dialog no longer describes what would happen.
const PLAN_CHANGED: &str = "uninstall: nothing was deleted, because the Memlore versions on this \
     computer changed. Close this dialog and open it again.";

impl TargetPlan {
    /// The data to erase, given what the user was told in the dialog.
    ///
    /// `erase_data` only restricts. `false` means "your journal stays", so a plan
    /// that would erase it now is refused; `true` never overrides a plan that
    /// keeps the data.
    fn agreed_targets(&self, erase_data: bool) -> Result<Vec<PathBuf>, String> {
        match (self.kept, erase_data) {
            (Some(_), _) => Ok(Vec::new()),
            (None, true) => Ok(self.accepted.clone()),
            (None, false) => Err(PLAN_CHANGED.to_string()),
        }
    }
}

/// The user's answer to the native dialog holds only for the plan it described:
/// the dialog can stay open while the other install comes or goes.
fn check_still_as_confirmed(
    confirmed: Option<DataKept>,
    now: Option<DataKept>,
) -> Result<(), String> {
    if now == confirmed {
        Ok(())
    } else {
        Err(PLAN_CHANGED.to_string())
    }
}

pub(crate) fn platform_id() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    }
}

/// Reject any path that is not already normalized. `..` in a target would let a
/// symlinked or relative segment escape the `$HOME` prefix check below.
///
/// `Path::is_absolute` encodes the platform rule — on Windows it requires a
/// prefix *and* a root, so the drive-relative `C:foo\bar` is correctly refused.
fn is_normalized_absolute(p: &Path) -> bool {
    p.is_absolute()
        && p.components()
            .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
}

/// The three leaf names the app owns under `$HOME`.
fn owned_leaf_names(identifier: &str) -> [String; 3] {
    [
        identifier.to_owned(),
        format!("{identifier}.plist"),
        format!("{identifier}.savedState"),
    ]
}

/// Positive allow-list for a deletable **data** path.
///
/// Requires: absolute + normalized, strictly below `home`, at least
/// [`MIN_DEPTH_BELOW_HOME`] components below it, and a leaf that is *exactly*
/// one of [`owned_leaf_names`]. Exact rather than prefix matching, so a user's
/// own `app.memlore.backup` can never qualify.
pub(crate) fn is_safe_data_path(p: &Path, home: &Path, identifier: &str) -> bool {
    if identifier.is_empty() || !is_normalized_absolute(p) || !is_normalized_absolute(home) {
        return false;
    }
    let Ok(rel) = p.strip_prefix(home) else {
        return false;
    };
    if rel.components().count() < MIN_DEPTH_BELOW_HOME {
        return false;
    }
    let Some(leaf) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    owned_leaf_names(identifier).iter().any(|n| n == leaf)
}

/// Positive allow-list for the app's own scratch files in the system temp dir.
///
/// These hold **decrypted** user content — `audio.rs` writes raw voice memos,
/// `import.rs` stages imported media, `media.rs` writes transcodes — so leaving
/// them behind would falsify the "no copy is kept" promise the dialog makes.
/// They live outside `$HOME`, so [`is_safe_data_path`] can never admit them;
/// this is the narrow second door. The leaf must match a shape the app itself
/// produces and the parent must be exactly `temp`.
///
/// The import folder only qualifies for the release app: every identity shares
/// it, and it can hold the only copy of the release vault's attachments (see
/// `import_media_rescue`).
pub(crate) fn is_safe_temp_path(p: &Path, temp: &Path, identifier: &str) -> bool {
    if !is_normalized_absolute(p) || p.parent() != Some(temp) {
        return false;
    }
    let Some(leaf) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    (leaf == "memlore-import-media" && identifier == crate::app_identity::PROD_IDENTIFIER)
        || (leaf.starts_with("memlore_memo_") && leaf.ends_with(".wav"))
        || (leaf.starts_with("xj-transcode-") && leaf.ends_with(".mp4"))
}

/// Positive allow-list for the application bundle.
///
/// Rejects App Translocation mounts: a bundle launched straight from a DMG or
/// quarantined download runs from a read-only `/private/var/.../
/// AppTranslocation/<uuid>/d/` copy, and deleting that erases a shadow, not the
/// install.
pub(crate) fn is_safe_bundle_path(p: &Path) -> bool {
    if !is_normalized_absolute(p) {
        return false;
    }
    if p.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return false;
    }
    // Must have a real parent — never a bundle sitting at a filesystem root.
    match p.parent() {
        None => return false,
        Some(parent) if parent.parent().is_none() => return false,
        Some(_) => {}
    }
    p.file_name().is_some_and(|n| n == MAC_BUNDLE_NAME)
}

/// Walk up from the running executable to the enclosing `.app` bundle.
///
/// Returns `None` outside a bundle — which is exactly the `pnpm tauri dev` case
/// (`target/debug/memlore`), so a dev run can never offer to delete itself.
///
/// `find(is .app).filter(is_safe)` and NOT `filter(...).find(...)`: the first
/// `.app` ancestor is the only candidate, and if it fails the safety rules the
/// answer is `None`, never "keep walking up to some outer bundle".
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn bundle_root_from_exe(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"))
        .filter(|a| is_safe_bundle_path(a))
        .map(Path::to_path_buf)
}

/// Positive allow-list for an AppImage file: absolute, inside `home`, named
/// `*.AppImage`, and never inside an AppImage mount (`/tmp/.mount_*`). Both
/// sides are resolved first, so a symlink that leaves `home` is refused, and so
/// is anything that does not resolve.
pub(crate) fn is_safe_appimage_path(p: &Path, home: &Path) -> bool {
    if !is_normalized_absolute(p) || !is_normalized_absolute(home) {
        return false;
    }
    let (Ok(real), Ok(real_home)) = (p.canonicalize(), home.canonicalize()) else {
        return false;
    };
    // `home` at the filesystem root would make every path "inside" it.
    if real_home.parent().is_none() || !real.starts_with(&real_home) {
        return false;
    }
    [p, real.as_path()].iter().all(|q| {
        q.extension().is_some_and(|e| e == "AppImage")
            && !q
                .components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with(".mount_"))
    })
}

/// The AppImage file this process runs from, given `$APPIMAGE` and `$APPDIR`.
///
/// A child of any AppImage inherits both variables, so `exe` must really live
/// in `$APPDIR`: a terminal that is itself an AppImage must never get its own
/// file deleted by a Memlore started from it. `$APPDIR` must also be a
/// `.mount_*` dir, as the AppImage runtime names it, not just any ancestor of
/// `exe`; an extracted AppImage (`--appimage-extract-and-run`) is refused.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn appimage_from_vars(
    appimage: Option<OsString>,
    appdir: Option<OsString>,
    exe: &Path,
    home: &Path,
) -> Option<PathBuf> {
    let file = PathBuf::from(appimage?);
    let mount = PathBuf::from(appdir?).canonicalize().ok()?;
    let is_mount = mount
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(".mount_"));
    if !is_mount || !exe.starts_with(&mount) {
        return None;
    }
    // Not a symlink: `rm` would take the link and leave the application.
    let is_file = file.symlink_metadata().is_ok_and(|m| m.is_file());
    (is_file && is_safe_appimage_path(&file, home)).then_some(file)
}

/// The application itself, when this install can delete it: the `.app` bundle,
/// or on Linux the AppImage file. `None` for a `.deb` (the package manager owns
/// it) and for a dev run.
fn removable_app(home: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "linux")]
    {
        if bundle_type() != Some(BundleType::AppImage) {
            return None;
        }
        let var = |name| std::env::var_os(name);
        appimage_from_vars(var("APPIMAGE"), var("APPDIR"), &exe, home)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = home;
        bundle_root_from_exe(&exe)
    }
}

/// `sudo apt remove <package>` for a `.deb` install. The package name is the
/// bundler's: `productName` in kebab case (`memlore`, `memlore-dev`).
fn package_manager_hint(app: &AppHandle) -> Option<String> {
    if bundle_type() != Some(BundleType::Deb) {
        return None;
    }
    let product = app.config().product_name.as_deref()?;
    let package = product.to_lowercase().replace(' ', "-");
    Some(format!("sudo apt remove {package}"))
}

/// Split `candidates` into safe-and-present versus present-but-refused.
///
/// Order is preserved (the caller lists the vault directory first) and
/// duplicates are dropped — several Tauri path-resolver getters collapse to the
/// same directory on Linux.
pub(crate) fn plan_targets(
    candidates: &[PathBuf],
    home: &Path,
    temp: &Path,
    identifier: &str,
) -> TargetPlan {
    let mut seen = BTreeSet::new();
    let mut plan = TargetPlan::default();
    for p in candidates {
        if p.symlink_metadata().is_err() || !seen.insert(p.clone()) {
            continue;
        }
        if is_safe_data_path(p, home, identifier) || is_safe_temp_path(p, temp, identifier) {
            plan.accepted.push(p.clone());
        } else if cfg!(target_os = "linux")
            && plan
                .accepted
                .iter()
                .any(|a| !a.is_symlink() && p.starts_with(a))
        {
            // Goes with its parent: on Linux the log dir is `<data dir>/logs`,
            // and the dialog must not list it as kept. A linked parent takes
            // nothing with it: the reaper removes only the link.
            continue;
        } else {
            // Exists, came from our own candidate list, but the allow-list said
            // no — e.g. an XDG dir pointed outside $HOME. The user must be told.
            // TODO(later): delete `<XDG dir>/<identifier>` too (docs/LATER.md,
            // "Linux plan — Phase 2 notes").
            plan.skipped.push(p.clone());
        }
    }
    plan
}

/// Every location the app may have written to, before safety filtering.
///
/// The Tauri resolver covers data/config/cache/log; the macOS extras are
/// WebKit's website data, the window-restore blob, and the preferences plist.
/// The temp entries are enumerated because their names carry a UUID.
fn candidate_paths(app: &AppHandle, home: &Path, temp: &Path, identifier: &str) -> Vec<PathBuf> {
    let resolver = app.path();
    let mut out: Vec<PathBuf> = [
        resolver.app_data_dir(),
        resolver.app_local_data_dir(),
        resolver.app_config_dir(),
        resolver.app_cache_dir(),
        resolver.app_log_dir(),
    ]
    .into_iter()
    .flatten()
    .collect();

    if cfg!(target_os = "macos") {
        let library = home.join("Library");
        out.push(library.join("WebKit").join(identifier));
        out.push(library.join("HTTPStorages").join(identifier));
        out.push(
            library
                .join("Saved Application State")
                .join(format!("{identifier}.savedState")),
        );
        out.push(
            library
                .join("Preferences")
                .join(format!("{identifier}.plist")),
        );
    }

    // Decrypted scratch content. `is_safe_temp_path` re-checks every entry, so
    // a hostile name in the temp dir cannot ride along.
    if let Ok(entries) = std::fs::read_dir(temp) {
        for entry in entries.flatten() {
            let p = entry.path();
            if is_safe_temp_path(&p, temp, identifier) {
                out.push(p);
            }
        }
    }
    out
}

/// Recursive on-disk size, iteratively — a hostile or merely deep tree must not
/// overflow the stack. Symlinks are counted as their own (tiny) entry and never
/// followed, so a link into the user's photo library cannot inflate the number
/// the confirmation dialog shows.
fn path_size(p: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(meta) = cur.symlink_metadata() else {
            continue;
        };
        total = total.saturating_add(meta.len());
        if !meta.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&cur) {
            stack.extend(entries.flatten().map(|e| e.path()));
        }
    }
    total
}

/// Can this user actually unlink entries from `dir`?
///
/// NOT `Permissions::readonly()`, which on Unix means "nobody has any write
/// bit" — `/Applications` is typically `drwxrwxr-x root:admin`, so `readonly()`
/// reports `false` even for a standard user who is not in `admin` and cannot
/// unlink there at all. `access(2)` answers the question actually being asked.
fn dir_is_writable(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `c` is a valid NUL-terminated C string that outlives the call.
        unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        dir.metadata().is_ok_and(|m| !m.permissions().readonly())
    }
}

fn resolve_home(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .home_dir()
        .map_err(|e| format!("uninstall: failed to resolve home dir: {e}"))
}

/// The data an uninstall erases. Empty when another install may still use the
/// vault ([`data_kept`]): everything found is then reported as skipped.
fn plan_data(app: &AppHandle, home: &Path) -> TargetPlan {
    let temp = std::env::temp_dir();
    let identifier = &app.config().identifier;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut plan = plan_targets(
        &candidate_paths(app, home, &temp, identifier),
        home,
        &temp,
        identifier,
    );
    #[cfg(windows)]
    {
        // The logs live inside the local data dir here and go with it, so the
        // dialog must not list them as kept.
        plan.skipped
            .retain(|s| !plan.accepted.iter().any(|a| s.starts_with(a)));
        plan.kept = data_kept(
            super::packaging::is_packaged(),
            || nsis_key_state(app),
            || {
                app.path().app_data_dir().map_or(true, |dir| {
                    store_build_uses_vault(&dir, is_package_installed)
                })
            },
        );
        if let Some(reason) = plan.kept {
            log::info!(
                "uninstall: another install may use this vault ({reason:?}), keeping the data"
            );
            plan.skipped.append(&mut plan.accepted);
        }
    }
    plan
}

/// What the registry says about an NSIS install of this product.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NsisKey {
    Absent,
    Present,
    ReadFailed,
}

#[cfg(any(windows, test))]
impl NsisKey {
    /// From the result code of opening the install's uninstall key.
    fn from_open_result(code: u32) -> Self {
        match code {
            0 => Self::Present,
            // ERROR_FILE_NOT_FOUND, the only proof that the key is not there.
            2 => Self::Absent,
            _ => Self::ReadFailed,
        }
    }
}

/// Must the data stay for another install? `None` lets it go.
///
/// The two Windows installs share one vault, so each asks about the other one.
/// Fails closed: this deletes a journal, so only a confirmed "not there" erases.
#[cfg(any(windows, test))]
fn data_kept(
    packaged: bool,
    nsis_key: impl FnOnce() -> NsisKey,
    store_build_uses_vault: impl FnOnce() -> bool,
) -> Option<DataKept> {
    if !packaged {
        return store_build_uses_vault().then_some(DataKept::StoreVersion);
    }
    match nsis_key() {
        NsisKey::Absent => None,
        NsisKey::Present => Some(DataKept::InstallerVersion),
        NsisKey::ReadFailed => Some(DataKept::Unknown),
    }
}

/// File the Microsoft Store build leaves in the vault folder. It holds that
/// build's package family name.
#[cfg(any(windows, test))]
const STORE_MARKER: &str = ".store-install";

/// Write the marker, for [`store_build_uses_vault`] in the NSIS install and for
/// its uninstaller (`windows/installer-hooks.nsh`).
#[cfg(any(windows, test))]
pub(crate) fn write_store_marker(app_data: &Path, family: &str) -> std::io::Result<()> {
    std::fs::write(app_data.join(STORE_MARKER), family)
}

/// For a packaged build that cannot read its family name: a marker without one
/// keeps the data too. An older marker stays as it is.
#[cfg(any(windows, test))]
pub(crate) fn write_unnamed_store_marker(app_data: &Path) -> std::io::Result<()> {
    match std::fs::File::create_new(app_data.join(STORE_MARKER)) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Does an installed Microsoft Store build share the vault in `app_data`?
///
/// Fails closed: with a marker present, only a confirmed "not installed" answer
/// lets the data go. An unreadable or malformed marker, or a failed lookup,
/// keeps it. A stale marker goes away with the folder it is in.
#[cfg(any(windows, test))]
fn store_build_uses_vault(
    app_data: &Path,
    is_installed: impl FnOnce(&str) -> Result<bool, String>,
) -> bool {
    let marker = app_data.join(STORE_MARKER);
    match marker.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(_) => {}
    }
    let Ok(text) = std::fs::read_to_string(&marker) else {
        return true;
    };
    let family = text.trim();
    if !is_package_family_name(family) {
        return true;
    }
    is_installed(family).unwrap_or_else(|e| {
        log::warn!("uninstall: {e}");
        true
    })
}

/// `<package name>_<13-character publisher id>`.
#[cfg(any(windows, test))]
fn is_package_family_name(s: &str) -> bool {
    s.rsplit_once('_').is_some_and(|(name, publisher)| {
        (3..=50).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            && publisher.len() == 13
            && publisher.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Is a package of this family installed for the current user?
#[cfg(windows)]
fn is_package_installed(family: &str) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;

    let family_w: Vec<u16> = family.encode_utf16().chain([0]).collect();
    let (mut count, mut buffer_len) = (0u32, 0u32);
    // SAFETY: `family_w` is NUL-terminated. Null buffers with zero lengths ask
    // for the sizes only.
    let rc = unsafe {
        GetPackagesByPackageFamily(
            family_w.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut buffer_len,
            std::ptr::null_mut(),
        )
    };
    match rc {
        ERROR_SUCCESS => Ok(count > 0),
        ERROR_INSUFFICIENT_BUFFER => Ok(true),
        code => Err(format!("package lookup for {family} failed: error {code}")),
    }
}

/// The NSIS install this process runs from. Always `None` off Windows.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct NsisInstall {
    uninstaller: PathBuf,
    /// Its Apps & features key, below `HKEY_CURRENT_USER`. The uninstaller
    /// deletes it after the files and shortcuts.
    registry_key: String,
}

#[cfg(not(windows))]
fn nsis_install(_app: &AppHandle) -> Option<NsisInstall> {
    None
}

/// `None` for a portable copy, also when another copy is installed: only the
/// install that holds the running executable may be removed.
#[cfg(windows)]
fn nsis_install(app: &AppHandle) -> Option<NsisInstall> {
    let registry_key = nsis_registry_key(app)?;
    let command = read_user_registry_string(&registry_key, "UninstallString")?;
    let uninstaller = uninstaller_beside(&std::env::current_exe().ok()?, &command)?;
    uninstaller.is_file().then_some(NsisInstall {
        uninstaller,
        registry_key,
    })
}

/// Tauri's NSIS template names the key after `productName`.
#[cfg(windows)]
fn nsis_registry_key(app: &AppHandle) -> Option<String> {
    let product = app.config().product_name.as_deref()?;
    Some(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{product}"
    ))
}

/// Is there an NSIS install of this product, for the packaged build? Any copy
/// counts, wherever it is. A package without a family name is no clear answer
/// about who is asking, so it counts as a failed read.
#[cfg(windows)]
fn nsis_key_state(app: &AppHandle) -> NsisKey {
    match nsis_registry_key(app) {
        Some(key) if crate::windows::package::package_family_name().is_some() => {
            user_registry_key_state(&key)
        }
        _ => NsisKey::ReadFailed,
    }
}

#[cfg(windows)]
fn user_registry_key_state(key: &str) -> NsisKey {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    };

    let key_w: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let mut handle = std::ptr::null_mut();
    // SAFETY: `key_w` is NUL-terminated and `handle` outlives the call.
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_w.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut handle,
        )
    };
    if rc == ERROR_SUCCESS {
        // SAFETY: the call above opened `handle`.
        unsafe { RegCloseKey(handle) };
    }
    let state = NsisKey::from_open_result(rc);
    if state == NsisKey::ReadFailed {
        log::warn!("uninstall: registry lookup of {key} failed: error {rc}");
    }
    state
}

/// `uninstall.exe` next to `exe`, when `UninstallString` names that very file.
/// The registry value is only compared, never run: any program of this user can
/// write it.
#[cfg(any(windows, test))]
fn uninstaller_beside(exe: &Path, uninstall_string: &str) -> Option<PathBuf> {
    let expected = exe.parent()?.join("uninstall.exe");
    let named = uninstall_string.trim().trim_matches('"');
    named
        .eq_ignore_ascii_case(expected.to_str()?)
        .then_some(expected)
}

#[cfg(windows)]
fn read_user_registry_string(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut buffer = [0u16; 1024];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: both names are NUL-terminated, and `bytes` is the size of
    // `buffer`. RegGetValueW NUL-terminates what it writes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0)?;
    String::from_utf16(&buffer[..len]).ok()
}

fn build_preview(app: &AppHandle) -> Result<UninstallPreview, String> {
    let home = resolve_home(app)?;
    let plan = plan_data(app, &home);
    let total_bytes = plan.accepted.iter().map(|p| path_size(p)).sum();

    let bundle = removable_app(&home);
    let app_removable = bundle
        .as_ref()
        .and_then(|b| b.parent())
        .is_some_and(dir_is_writable);
    let nsis_dir = nsis_install(app).and_then(|n| n.uninstaller.parent().map(Path::to_path_buf));
    let app_removable = app_removable || nsis_dir.is_some();

    Ok(UninstallPreview {
        paths: plan
            .accepted
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        skipped: plan
            .skipped
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        data_kept: plan.kept,
        total_bytes,
        app_path: bundle
            .or(nsis_dir)
            .map(|b| b.to_string_lossy().into_owned()),
        app_removable,
        platform: platform_id(),
        package_manager_hint: package_manager_hint(app),
    })
}

/// Report exactly what an uninstall would erase. Read-only.
///
/// `async` + `spawn_blocking`: the size walk `stat`s the whole media tree
/// (gigabytes in practice) and a sync `#[tauri::command]` runs inline on the
/// main thread, freezing the window. Matches `sync.rs` / `crypto.rs`.
#[tauri::command]
pub async fn uninstall_preview(app: AppHandle) -> Result<UninstallPreview, String> {
    tauri::async_runtime::spawn_blocking(move || build_preview(&app))
        .await
        .map_err(|e| format!("uninstall: preview task failed: {e}"))?
}

/// A system program, without the library path an AppImage sets for itself: with
/// it, host tools such as `sleep` can fail to start, and the reaper would give
/// up or misread whether the app has exited.
#[cfg(unix)]
fn system_command(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(target_os = "linux")]
    cmd.env_remove("LD_LIBRARY_PATH");
    cmd
}

/// `ps -o lstart=` for `pid`, used to defeat PID reuse in the reaper loop.
/// Empty string when unavailable — the loop then falls back to liveness only.
#[cfg(unix)]
fn process_start_stamp(pid: u32) -> String {
    // Absolute path: a planted `ps` earlier on PATH could otherwise spoof the
    // liveness check the reaper depends on.
    system_command("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// Single-quote a value for POSIX `sh`. Applied only to values interpolated
/// into script source — never to target paths, which travel as `argv`.
#[cfg(unix)]
pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// POSIX reaper source, for `sh -c`.
///
/// Targets are **not** in this string: the caller appends them as `argv`, so
/// `"$@"` is the only way a path enters. `$1` is the failure-log path.
///
/// `PATH` is pinned before anything runs — `/usr/local/bin` is admin-writable
/// on macOS and normally precedes `/usr/bin`, so a planted `rm` would otherwise
/// execute here, at the exact moment the user authorised destruction.
///
/// The poll is `sleep 1`, never fractional: POSIX defines `sleep` with an
/// integer operand only, and on a busybox `sh` a rejected `sleep 0.2` would
/// burn all iterations in microseconds and start deleting under a live app.
#[cfg(unix)]
pub(crate) fn render_reaper_unix(pid: u32, start_stamp: &str) -> String {
    format!(
        r#"PATH=/usr/bin:/bin
export PATH
PID={pid}
START={start}
LOG=$1
shift
EXITED=0
i=0
while [ "$i" -lt {wait_secs} ]; do
  if ! kill -0 "$PID" 2>/dev/null; then EXITED=1; break; fi
  if [ -n "$START" ]; then
    CUR=$(ps -o lstart= -p "$PID" 2>/dev/null | sed 's/^ *//;s/ *$//')
    if [ "$CUR" != "$START" ]; then EXITED=1; break; fi
  fi
  sleep 1
  i=$((i+1))
done
if [ "$EXITED" -ne 1 ]; then
  printf 'Memlore uninstall aborted: the app was still running after {wait_secs}s. Nothing was deleted.\n' > "$LOG"
  exit 1
fi
n=0
while [ "$n" -lt {passes} ]; do
  for t in "$@"; do rm -rf -- "$t"; done
  n=$((n+1))
  [ "$n" -lt {passes} ] && sleep 1
done
FAILED=
for t in "$@"; do
  if [ -e "$t" ]; then FAILED="$FAILED$t
"; fi
done
if [ -n "$FAILED" ]; then
  printf 'Memlore uninstall could not remove:\n%s' "$FAILED" > "$LOG"
  exit 1
fi
exit 0
"#,
        pid = pid,
        start = sh_quote(start_stamp),
        wait_secs = REAPER_WAIT_SECS,
        passes = REAPER_PASSES,
    )
}

/// Single-quote a value for PowerShell (doubling is the only escape needed
/// inside a single-quoted string; newlines are literal and harmless).
///
/// PowerShell also ends such a string at the typographic quotes U+2018 to
/// U+201B, and a profile folder can hold one ("O\u{2019}Brien").
#[cfg(any(windows, test))]
pub(crate) fn ps_quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// PowerShell reaper source, for `-Command`.
///
/// Targets are embedded as a quoted array literal rather than read from a file:
/// the previous `Get-Content` design split on newlines, so a path containing
/// one became two bogus paths.
///
/// Deletion uses `[System.IO.Directory]::Delete($p, $true)`, not
/// `Remove-Item -Recurse`, because Windows PowerShell 5.1's `Remove-Item`
/// traverses junctions and reparse points and deletes their *contents* —
/// a media directory relocated to a second drive would take out data outside
/// the target set. `Directory.Delete` removes the junction itself.
///
/// The NSIS uninstaller runs last. It copies itself to the temp folder and
/// returns at once, so the script waits for its registry key to go. For the
/// packaged build the script opens Installed apps instead: removing the app
/// there ends this script too, so the data must be gone by then.
// TODO(later): `/S` leaves the key `HKCU\Software\memlore\<product>`; delete it
// here too. See docs/LATER.md, "Windows plan — Phase 4 notes".
#[cfg(windows)]
pub(crate) fn render_reaper_windows(
    pid: u32,
    start_ticks: Option<i64>,
    log_path: &Path,
    targets: &[PathBuf],
    nsis: Option<&NsisInstall>,
    packaged: bool,
) -> String {
    let uninstall = match nsis {
        Some(nsis) => format!(
            r#"$uninstaller = {uninstaller}
$key = {key}
Start-Process -FilePath $uninstaller -ArgumentList '/S'
for ($i = 0; $i -lt {wait} -and (Test-Path -LiteralPath $key); $i++) {{ Start-Sleep -Seconds 1 }}
if ((Test-Path -LiteralPath $key) -or (Test-Path -LiteralPath $uninstaller)) {{ $failed += $uninstaller }}
"#,
            uninstaller = ps_quote(&nsis.uninstaller.to_string_lossy()),
            key = ps_quote(&format!(r"HKCU:\{}", nsis.registry_key)),
            wait = REAPER_WAIT_SECS,
        ),
        None if packaged => "Start-Process 'ms-settings:appsfeatures'\n".to_owned(),
        None => String::new(),
    };
    let list = targets
        .iter()
        .map(|t| ps_quote(&t.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(",");
    // PID-reuse guard, mirroring the Unix `ps -o lstart=` comparison.
    let guard = match start_ticks {
        Some(ticks) => format!(
            "$p = Get-Process -Id {pid}; \
             if ($p -and $p.StartTime.Ticks -eq {ticks}) {{ Wait-Process -Id {pid} -Timeout {wait} }}\n\
             $alive = $false; $q = Get-Process -Id {pid}; \
             if ($q -and $q.StartTime.Ticks -eq {ticks}) {{ $alive = $true }}",
            pid = pid,
            ticks = ticks,
            wait = REAPER_WAIT_SECS,
        ),
        None => format!(
            "Wait-Process -Id {pid} -Timeout {wait}\n$alive = [bool](Get-Process -Id {pid})",
            pid = pid,
            wait = REAPER_WAIT_SECS,
        ),
    };
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$log = {log}
$targets = @({list})
{guard}
if ($alive) {{
  Set-Content -LiteralPath $log -Value 'Memlore uninstall aborted: the app was still running after {wait}s. Nothing was deleted.'
  exit 1
}}
for ($n = 0; $n -lt {passes}; $n++) {{
  foreach ($t in $targets) {{
    if (Test-Path -LiteralPath $t) {{
      $item = Get-Item -LiteralPath $t -Force
      if ($item.PSIsContainer) {{ [System.IO.Directory]::Delete($t, $true) }}
      else {{ [System.IO.File]::Delete($t) }}
    }}
  }}
  if ($n -lt {passes} - 1) {{ Start-Sleep -Seconds 1 }}
}}
$failed = @($targets | Where-Object {{ Test-Path -LiteralPath $_ }})
{uninstall}if ($failed.Count -gt 0) {{
  Add-Content -LiteralPath $log -Value (@('Memlore uninstall could not remove:') + $failed)
  exit 1
}}
exit 0
"#,
        log = ps_quote(&log_path.to_string_lossy()),
        list = list,
        uninstall = uninstall,
        guard = guard,
        passes = REAPER_PASSES,
        wait = REAPER_WAIT_SECS,
    )
}

#[cfg(windows)]
fn process_start_ticks(pid: u32) -> Option<i64> {
    use std::os::windows::process::CommandExt as _;
    let out = std::process::Command::new(powershell_path())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-Process -Id {pid}).StartTime.Ticks"),
        ])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

/// Absolute interpreter path — `CreateProcess`'s search order includes the
/// application directory, so a bare `powershell.exe` is hijackable.
#[cfg(windows)]
fn powershell_path() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// Start the detached reaper. Returns once the child is spawned; it outlives us.
fn spawn_reaper(
    targets: &[PathBuf],
    log_path: &Path,
    nsis: Option<&NsisInstall>,
    packaged: bool,
) -> Result<(), String> {
    let pid = std::process::id();

    #[cfg(unix)]
    {
        let _ = (nsis, packaged);
        let script = render_reaper_unix(pid, &process_start_stamp(pid));
        // `sh -c SCRIPT sh LOG TARGET...` — the second `sh` becomes `$0`, the
        // log becomes `$1`, and every target lands in `"$@"` after the shift.
        // No target is ever interpolated into shell source.
        let mut cmd = system_command("/bin/sh");
        cmd.arg("-c").arg(script).arg("sh").arg(log_path);
        for t in targets {
            cmd.arg(t);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("uninstall: failed to spawn reaper: {e}"))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        let script = render_reaper_windows(
            pid,
            process_start_ticks(pid),
            log_path,
            targets,
            nsis,
            packaged,
        );
        // The app's current folder is the install folder when it was started
        // from its shortcut, and a process's current folder cannot be removed.
        let outside = log_path.parent().unwrap_or(log_path);
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new(powershell_path())
            // `-WindowStyle Hidden` comes too late: the console flashes.
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .current_dir(outside)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ])
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("uninstall: failed to spawn reaper: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (targets, log_path, nsis, packaged, pid);
        Err("uninstall: unsupported platform".to_string())
    }
}

/// Stop every background worker that could write to the DB or the media dir
/// after the reaper starts. All are best-effort: a missing state just means
/// that subsystem never started.
fn stop_background_workers(app: &AppHandle) {
    // TODO(later): the next three are managed as `Arc<_>`, so these lookups find
    // nothing; see docs/LATER.md "Quit and uninstall cleanup".
    if let Some(s) = app.try_state::<crate::sync::scheduler::SyncScheduler>() {
        s.stop();
    }
    if let Some(s) = app.try_state::<crate::reminders::scheduler::ReminderScheduler>() {
        s.stop();
    }
    if let Some(q) = app.try_state::<crate::commands::compression::CompressionQueue>() {
        q.stop();
    }
    if let Some(mgr) =
        app.try_state::<std::sync::Arc<crate::ai::on_device::server::LlamaServerManager>>()
    {
        mgr.kill_sync();
    }
}

/// Clear the login item so a deleted app cannot be relaunched at next boot.
fn disable_autostart(app: &AppHandle) {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    {
        use tauri_plugin_autostart::ManagerExt;
        if let Err(e) = app.autolaunch().disable() {
            log::warn!("uninstall: failed to disable autostart: {e}");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let _ = app;
}

/// Native OS confirmation. This is the real authority check.
///
/// `uninstall_app` is reachable by name from any JavaScript in the webview, and
/// the typed-`Memlore` gate lives entirely in React state — an injected script
/// (a compromised dependency, an `'unsafe-eval'` gadget) could invoke the
/// command directly and destroy the vault with no prompt. Renderer code cannot
/// click an OS-owned dialog, so this closes that hole; the in-app ceremony
/// stays as the considered, informative gate.
fn confirm_natively(app: &AppHandle, paths: usize, kept: Option<DataKept>) -> bool {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let (title, message, confirm) = if paths == 0 {
        let why = if kept.is_some() {
            "Your journal stays for the Microsoft Store version."
        } else {
            "No journal data that can be erased was found."
        };
        (
            "Uninstall Memlore?",
            format!("This removes Memlore from this computer. {why}"),
            "Uninstall",
        )
    } else {
        (
            "Erase all Memlore data?",
            format!(
                "This permanently erases {paths} location(s) of Memlore data on this computer, \
                 including your encrypted journal. It cannot be undone."
            ),
            "Erase everything",
        )
    };
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            confirm.to_string(),
            "Cancel".to_string(),
        ))
        .blocking_show()
}

fn run_uninstall(app: &AppHandle, remove_app_bundle: bool, erase_data: bool) -> Result<(), String> {
    let home = resolve_home(app)?;
    let packaged = super::packaging::is_packaged();
    let plan = plan_data(app, &home);
    if packaged && plan.kept.is_some() {
        // Windows removes the package itself, so nothing is left to do here.
        return Err(
            "uninstall: nothing was deleted, another Memlore on this computer may use this journal"
                .to_string(),
        );
    }
    let mut targets = plan.agreed_targets(erase_data)?;
    let installed = nsis_install(app);
    let portable = cfg!(windows) && !packaged && installed.is_none();
    let nsis = installed.filter(|_| remove_app_bundle);

    if remove_app_bundle {
        if let Some(bundle) = removable_app(&home) {
            // Last, so a failed bundle delete cannot strand the data.
            targets.push(bundle);
        }
    }

    if targets.is_empty() && nsis.is_none() {
        return Err("uninstall: nothing to remove".to_string());
    }

    if !confirm_natively(app, targets.len(), plan.kept) {
        return Err("uninstall: cancelled".to_string());
    }
    check_still_as_confirmed(plan.kept, plan_data(app, &home).kept)?;

    // Spawn FIRST. Everything below is irreversible, and `spawn_reaper` is the
    // only fallible step — doing it first means a spawn failure is a clean
    // no-op instead of leaving a live app with biometric unlock destroyed and
    // its schedulers dead.
    let log_path = home.join(FAILURE_LOG_NAME);
    spawn_reaper(&targets, &log_path, nsis.as_ref(), packaged)?;
    log::info!("uninstall: reaper spawned for {} target(s)", targets.len());

    if portable {
        let exe = std::env::current_exe().unwrap_or_default();
        let note = format!(
            "Memlore was not installed by its installer, so the application itself was left at:\r\n{}\r\n",
            exe.display()
        );
        if let Err(e) = std::fs::write(home.join(PORTABLE_NOTE_NAME), note) {
            log::warn!("uninstall: failed to write the note about the portable copy: {e}");
        }
    }

    // It goes with its folder, but a folder that cannot be deleted must not
    // keep telling a later NSIS install that this build uses the vault.
    #[cfg(windows)]
    if packaged {
        if let Ok(dir) = app.path().app_data_dir() {
            if let Err(e) = std::fs::remove_file(dir.join(STORE_MARKER)) {
                log::warn!("uninstall: failed to delete the Store marker: {e}");
            }
        }
    }

    stop_background_workers(app);
    disable_autostart(app);
    // Not paired with `clear_biometric_setting` (keychain.rs's documented
    // contract) on purpose: the reaper is already committed, so the DB holding
    // that setting is about to be deleted along with the boot file. There is no
    // surviving-DB path from here.
    // On Windows the Hello credential stays while the Microsoft Store build has
    // a blob that needs it (`os_key_store::hello`).
    if let Err(e) = crate::commands::keychain::wipe_biometric_keychain() {
        log::warn!("uninstall: failed to wipe biometric Keychain entry: {e}");
    }

    app.exit(0);
    Ok(())
}

/// Erase Memlore from this machine and quit.
///
/// `remove_app_bundle` is honoured only when the running executable resolves to
/// a genuine `.app` bundle or AppImage file — see [`removable_app`] — or, on
/// Windows, to its NSIS install ([`nsis_install`]). A native
/// OS confirmation is required regardless of what the caller passes; there is
/// no undo.
///
/// `erase_data` is what the preview told the user. It can only make this command
/// refuse, never erase more: see [`TargetPlan::agreed_targets`].
///
/// `async`: `blocking_show` must not run on the main thread.
#[tauri::command]
pub async fn uninstall_app(
    app: AppHandle,
    remove_app_bundle: bool,
    erase_data: bool,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || run_uninstall(&app, remove_app_bundle, erase_data))
        .await
        .map_err(|e| format!("uninstall: task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "app.memlore";

    /// `p` as an absolute path on this OS. Without a drive, Windows treats
    /// `/Users/…` as relative and every reject test would pass vacuously.
    fn abs(p: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            format!("C:{p}")
        } else {
            p.to_owned()
        })
    }

    fn home() -> PathBuf {
        abs("/Users/tester")
    }

    fn temp() -> PathBuf {
        abs("/var/folders/ab/T")
    }

    // ── is_safe_data_path ────────────────────────────────────────────────────

    #[test]
    fn accepts_the_real_data_directories() {
        for p in [
            "/Users/tester/Library/Application Support/app.memlore",
            "/Users/tester/Library/Caches/app.memlore",
            "/Users/tester/Library/Logs/app.memlore",
            "/Users/tester/Library/WebKit/app.memlore",
            "/Users/tester/Library/HTTPStorages/app.memlore",
            "/Users/tester/Library/Saved Application State/app.memlore.savedState",
            "/Users/tester/Library/Preferences/app.memlore.plist",
            "/Users/tester/.config/app.memlore",
            "/Users/tester/.cache/app.memlore",
            "/Users/tester/.local/share/app.memlore",
        ] {
            assert!(
                is_safe_data_path(&abs(p), &home(), ID),
                "must accept real data path {p}"
            );
        }
    }

    #[test]
    fn rejects_every_catastrophic_path() {
        for p in [
            "/",
            "/Users",
            "/Users/tester",
            "/Users/tester/Library",
            "/Users/tester/Library/Application Support",
            "/Users/tester/Documents",
            "/System",
            "/Applications",
            "/tmp/app.memlore",
            "/Users/other/Library/Caches/app.memlore",
        ] {
            assert!(!is_safe_data_path(&abs(p), &home(), ID), "must reject {p}");
        }
    }

    #[test]
    fn rejects_paths_whose_leaf_is_not_exactly_an_owned_name() {
        // A sibling directory in the very same parent must not qualify.
        assert!(!is_safe_data_path(
            &abs("/Users/tester/Library/Caches/com.apple.Safari"),
            &home(),
            ID
        ));
        // Nor may a *child* of a real target sneak past on its parent's name.
        assert!(!is_safe_data_path(
            &abs("/Users/tester/Library/Application Support/app.memlore/media"),
            &home(),
            ID
        ));
        // Exact-match rule: the user's own lookalike directories are safe.
        for leaf in [
            "app.memlore.evil",
            "app.memlore-backup",
            "app.memlore.old",
            "app.memloreXYZ",
        ] {
            let p = home().join("Library").join("Caches").join(leaf);
            assert!(
                !is_safe_data_path(&p, &home(), ID),
                "prefix-only leaf {leaf} must NOT qualify"
            );
        }
    }

    #[test]
    fn rejects_relative_and_dotdot_paths() {
        assert!(!is_safe_data_path(
            Path::new("Library/app.memlore"),
            &home(),
            ID
        ));
        assert!(!is_safe_data_path(
            &abs("/Users/tester/Library/../../../etc/app.memlore"),
            &home(),
            ID
        ));
    }

    #[test]
    fn rejects_empty_identifier() {
        assert!(!is_safe_data_path(
            &abs("/Users/tester/Library/Caches/anything"),
            &home(),
            ""
        ));
    }

    #[test]
    fn a_sibling_home_with_a_shared_prefix_is_not_inside_home() {
        // `strip_prefix` is component-wise, so /Users/tester2 must not match
        // home=/Users/tester. Guards the classic textual-prefix trap.
        assert!(!is_safe_data_path(
            &abs("/Users/tester2/Library/Caches/app.memlore"),
            &home(),
            ID
        ));
    }

    // ── is_safe_temp_path ────────────────────────────────────────────────────

    #[test]
    fn accepts_only_the_apps_own_temp_artifacts() {
        for leaf in [
            "memlore-import-media",
            "memlore_memo_5f9c1c2e-0000-4000-8000-000000000000.wav",
            "xj-transcode-5f9c1c2e-0000-4000-8000-000000000000.mp4",
        ] {
            assert!(
                is_safe_temp_path(&temp().join(leaf), &temp(), ID),
                "must accept own temp artifact {leaf}"
            );
        }
    }

    /// The dev app shares the import folder with the release app, whose only
    /// copies may be in it.
    #[test]
    fn dev_uninstall_spares_the_shared_import_folder() {
        assert!(!is_safe_temp_path(
            &temp().join("memlore-import-media"),
            &temp(),
            "app.memlore.dev"
        ));
    }

    #[test]
    fn rejects_foreign_or_misplaced_temp_entries() {
        // Someone else's file in the same directory.
        assert!(!is_safe_temp_path(
            &temp().join("com.apple.stuff"),
            &temp(),
            ID
        ));
        // Right prefix, wrong extension — not a shape we produce.
        assert!(!is_safe_temp_path(
            &temp().join("memlore_memo_abc.mp3"),
            &temp(),
            ID
        ));
        // The temp dir itself must never be a target.
        assert!(!is_safe_temp_path(&temp(), &temp(), ID));
        // Nested one level deeper than we ever write.
        assert!(!is_safe_temp_path(
            &temp().join("sub").join("memlore-import-media"),
            &temp(),
            ID
        ));
        // Same leaf, different directory.
        assert!(!is_safe_temp_path(
            &abs("/Users/tester/memlore-import-media"),
            &temp(),
            ID
        ));
    }

    // ── is_safe_bundle_path / bundle_root_from_exe ───────────────────────────

    #[test]
    fn rejects_translocated_and_misnamed_bundles() {
        assert!(!is_safe_bundle_path(&abs(
            "/private/var/folders/ab/AppTranslocation/1234/d/Memlore.app"
        )));
        assert!(!is_safe_bundle_path(&abs("/Applications/Safari.app")));
        assert!(!is_safe_bundle_path(&abs("/Memlore.app")));
        assert!(!is_safe_bundle_path(Path::new("relative/Memlore.app")));
    }

    #[test]
    fn bundle_root_walks_up_from_the_executable() {
        assert_eq!(
            bundle_root_from_exe(&abs("/Applications/Memlore.app/Contents/MacOS/Memlore")),
            Some(abs("/Applications/Memlore.app"))
        );
    }

    #[test]
    fn bundle_root_is_none_for_a_dev_build() {
        // `pnpm tauri dev` — the UI must never offer to delete this.
        assert_eq!(
            bundle_root_from_exe(&abs(
                "/Users/tester/git/Memlore/src-tauri/target/debug/memlore"
            )),
            None
        );
    }

    #[test]
    fn bundle_root_is_none_when_translocated() {
        assert_eq!(
            bundle_root_from_exe(&abs(
                "/private/var/folders/ab/AppTranslocation/1234/d/Memlore.app/Contents/MacOS/Memlore"
            )),
            None
        );
    }

    // ── is_safe_appimage_path / appimage_from_vars ───────────────────────────

    /// A temp tree with `home/Apps/Memlore….AppImage` and a mount dir holding the
    /// running binary; returns (tree, root, home, AppImage, mount, binary).
    #[cfg(unix)]
    fn appimage_tree() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let file = home.join("Apps").join("Memlore_1.0.0_amd64.AppImage");
        let mount = root.join(".mount_MemlorAbC123");
        let exe = mount.join("usr").join("bin").join("memlore");
        write_file(&file);
        write_file(&exe);
        (tmp, root, home, file, mount, exe)
    }

    #[cfg(unix)]
    fn write_file(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn accepts_an_appimage_in_home_and_nothing_else() {
        let (_tmp, root, home, file, _mount, _exe) = appimage_tree();
        assert!(is_safe_appimage_path(&file, &home));

        for (what, p) in [
            ("outside home", root.join("opt/Memlore.AppImage")),
            ("a sibling home", root.join("home2/Memlore.AppImage")),
            ("a mount", root.join(".mount_abc/Memlore.AppImage")),
            (
                "a mount below home",
                home.join(".mount_abc/Memlore.AppImage"),
            ),
            ("another name", home.join("Apps/notes.txt")),
            ("a bare suffix", home.join("Apps/.AppImage")),
        ] {
            write_file(&p);
            assert!(!is_safe_appimage_path(&p, &home), "must reject {what}");
        }
        for (what, p) in [
            (
                "a real mount path",
                PathBuf::from("/tmp/.mount_x/a.AppImage"),
            ),
            ("a missing file", home.join("Apps/Gone.AppImage")),
            ("a relative path", PathBuf::from("Apps/Memlore.AppImage")),
            (
                "a dotdot path",
                home.join("Apps/../../opt/Memlore.AppImage"),
            ),
            ("home itself", home.clone()),
        ] {
            assert!(!is_safe_appimage_path(&p, &home), "must reject {what}");
        }
        assert!(
            !is_safe_appimage_path(&file, Path::new("/")),
            "a home at the filesystem root admits nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_an_appimage_reached_through_a_symlink_out_of_home() {
        use std::os::unix::fs::symlink;
        let (_tmp, root, home, file, _mount, _exe) = appimage_tree();
        let outside = root.join("opt");
        write_file(&outside.join("Memlore.AppImage"));
        write_file(&home.join("Apps/notes.txt"));

        symlink(outside.join("Memlore.AppImage"), home.join("a.AppImage")).unwrap();
        symlink(&outside, home.join("linked")).unwrap();
        symlink(home.join("Apps/notes.txt"), home.join("b.AppImage")).unwrap();
        for p in ["a.AppImage", "linked/Memlore.AppImage", "b.AppImage"] {
            assert!(
                !is_safe_appimage_path(&home.join(p), &home),
                "must reject {p}"
            );
        }

        // A home that is itself a link still admits its own files.
        let home_link = root.join("home-link");
        symlink(&home, &home_link).unwrap();
        assert!(is_safe_appimage_path(&file, &home_link));
    }

    #[cfg(unix)]
    #[test]
    fn appimage_is_taken_only_from_the_process_own_mount() {
        let (_tmp, root, home, file, mount, exe) = appimage_tree();
        let os = |p: &Path| Some(p.as_os_str().to_owned());

        assert_eq!(
            appimage_from_vars(os(&file), os(&mount), &exe, &home),
            Some(file.clone())
        );

        // Started from a terminal that is itself an AppImage: both variables
        // are that terminal's, and its file must survive.
        let other = home.join("Terminal.AppImage");
        let other_mount = root.join(".mount_Termin");
        write_file(&other);
        std::fs::create_dir_all(&other_mount).unwrap();
        assert_eq!(
            appimage_from_vars(os(&other), os(&other_mount), &exe, &home),
            None
        );

        // `root` stands for `APPDIR=/tmp`: it holds the binary, but it is not
        // an AppImage mount.
        for appdir in [
            None,
            Some(OsString::new()),
            os(Path::new("/")),
            os(&root),
            os(&mount.join("usr")),
        ] {
            for f in [&file, &other] {
                assert_eq!(
                    appimage_from_vars(os(f), appdir.clone(), &exe, &home),
                    None,
                    "must reject APPDIR={appdir:?}"
                );
            }
        }
        assert_eq!(appimage_from_vars(None, os(&mount), &exe, &home), None);

        // A link is refused even inside home: only the link would be deleted.
        let link = home.join("link.AppImage");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(appimage_from_vars(os(&link), os(&mount), &exe, &home), None);
    }

    // ── plan_targets ─────────────────────────────────────────────────────────

    #[test]
    fn plan_keeps_safe_present_targets_deduped_and_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("home");
        let a = fake_home.join("Library").join(ID);
        let b = fake_home.join("Library").join("Caches").join(ID);
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let missing = fake_home.join("Library").join("Logs").join(ID);

        let plan = plan_targets(
            &[a.clone(), b.clone(), a.clone(), missing],
            &fake_home,
            &temp(),
            ID,
        );

        assert_eq!(plan.accepted, vec![a, b]);
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn plan_reports_existing_candidates_the_allow_list_refused() {
        // The XDG case: a real data dir that lives outside $HOME. It must never
        // be deleted, but the user has to be told it survives — otherwise the
        // dialog's "no copy is kept" promise is a lie.
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("home");
        let outside = tmp.path().join("data-volume").join(ID);
        std::fs::create_dir_all(&fake_home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let plan = plan_targets(&[outside.clone()], &fake_home, &temp(), ID);

        assert!(plan.accepted.is_empty(), "must never delete outside $HOME");
        assert_eq!(plan.skipped, vec![outside], "but must surface it");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plan_does_not_report_the_log_dir_inside_the_data_dir_as_surviving() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("home");
        let data = fake_home.join(".local").join("share").join(ID);
        let logs = data.join("logs");
        std::fs::create_dir_all(&logs).unwrap();

        let plan = plan_targets(&[data.clone(), logs], &fake_home, &temp(), ID);

        assert_eq!(plan.accepted, vec![data]);
        assert!(plan.skipped.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plan_reports_the_log_dir_when_the_data_dir_is_a_symlink() {
        // `rm -rf` on the link leaves the vault it points to.
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("home");
        let share = fake_home.join(".local").join("share");
        let real = tmp.path().join("big-disk").join("memlore");
        std::fs::create_dir_all(real.join("logs")).unwrap();
        std::fs::create_dir_all(&share).unwrap();
        let data = share.join(ID);
        std::os::unix::fs::symlink(&real, &data).unwrap();
        let logs = data.join("logs");

        let plan = plan_targets(&[data.clone(), logs.clone()], &fake_home, &temp(), ID);

        assert_eq!(plan.accepted, vec![data]);
        assert_eq!(plan.skipped, vec![logs]);
    }

    // ── reaper rendering ─────────────────────────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn unix_reaper_takes_targets_from_argv_not_from_source() {
        let script = render_reaper_unix(4242, "Fri Aug 29 10:00:00 2026");
        assert!(script.contains("PID=4242"));
        assert!(
            script.contains(r#"for t in "$@"; do rm -rf -- "$t"; done"#),
            "targets must arrive as argv and be quoted at use"
        );
        assert!(
            !script.contains("xargs"),
            "no temp list file, so no xargs handoff"
        );
        assert!(
            script.contains("LOG=$1") && script.contains("shift"),
            "log path is $1, targets follow"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_reaper_pins_path_before_running_anything() {
        let script = render_reaper_unix(1, "");
        let first = script.lines().next().unwrap();
        assert_eq!(
            first, "PATH=/usr/bin:/bin",
            "PATH must be pinned on the very first line, before any command runs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_reaper_polls_with_an_integer_sleep() {
        let script = render_reaper_unix(1, "");
        assert!(
            script.contains("\n  sleep 1\n"),
            "fractional sleep is not POSIX; busybox would burn the whole wait instantly"
        );
        assert!(!script.contains("sleep 0."), "no fractional sleep anywhere");
    }

    #[cfg(unix)]
    #[test]
    fn unix_reaper_refuses_to_delete_when_the_app_never_exited() {
        let script = render_reaper_unix(1, "");
        assert!(
            script.contains(r#"if [ "$EXITED" -ne 1 ]; then"#),
            "timeout must be distinguished from a real exit"
        );
        let timeout_branch = script
            .split(r#"if [ "$EXITED" -ne 1 ]; then"#)
            .nth(1)
            .unwrap();
        let guard_body = timeout_branch.split("fi").next().unwrap();
        assert!(
            guard_body.contains("Nothing was deleted") && guard_body.contains("exit 1"),
            "on timeout the reaper must report and bail, never delete under a live app"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_reaper_reports_survivors_to_the_failure_log() {
        let script = render_reaper_unix(1, "");
        assert!(
            script.contains("could not remove"),
            "a partial wipe must leave a findable record — the app is gone by then"
        );
        assert!(
            !script.contains("rm -rf -- \"$t\" 2>/dev/null"),
            "deletion errors must not be blanket-silenced"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_reaper_quotes_a_hostile_start_stamp() {
        let script = render_reaper_unix(7, "x'; rm -rf /; echo '");
        assert!(
            !script.contains("START='x'; rm"),
            "single quotes in the ps output must not break out of the assignment"
        );
        assert!(
            script.contains(r"'\''"),
            "quote must be escaped POSIX-style"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sh_quote_escapes_quotes_and_spaces() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[cfg(windows)]
    #[test]
    fn windows_reaper_embeds_targets_and_avoids_reparse_traversal() {
        let script = render_reaper_windows(
            99,
            Some(12345),
            Path::new(r"C:\Users\t\memlore-uninstall-failed.log"),
            &[PathBuf::from(r"C:\Users\t\AppData\Roaming\app.memlore")],
            None,
            false,
        );
        assert!(script.contains(r"$targets = @('C:\Users\t\AppData\Roaming\app.memlore')"));
        assert!(
            !script.contains("Get-Content"),
            "newline-splitting list file is gone"
        );
        assert!(
            script.contains("[System.IO.Directory]::Delete($t, $true)"),
            "Remove-Item -Recurse follows junctions on PS 5.1"
        );
        assert!(
            script.contains("StartTime.Ticks -eq 12345"),
            "pid-reuse guard"
        );
        assert!(script.contains("could not remove"));
    }

    /// Security: no character of a path can end the quoted string.
    #[test]
    fn ps_quote_doubles_every_quote_powershell_knows() {
        assert_eq!(ps_quote(r"C:\a b"), r"'C:\a b'");
        for q in ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
            assert_eq!(ps_quote(&format!("O{q}Brien")), format!("'O{q}{q}Brien'"));
        }
        assert_eq!(
            ps_quote("a'\u{2019}; calc #\u{201B}\u{201C}b"),
            "'a''\u{2019}\u{2019}; calc #\u{201B}\u{201B}\u{201C}b'"
        );
    }

    // ── Microsoft Store guard and NSIS install ───────────────────────────────

    /// Security: the vault of an installed Store build is never erased, and any
    /// doubt keeps it.
    #[test]
    fn store_marker_keeps_the_vault_unless_the_package_is_confirmed_absent() {
        const FAMILY: &str = "Coprimal.Memlore_8wekyb3d8bbwe";
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join(STORE_MARKER);
        let absent = |_: &str| Ok(false);

        assert!(!store_build_uses_vault(tmp.path(), |_| panic!("no marker")));

        std::fs::write(&marker, format!("{FAMILY}\r\n")).unwrap();
        assert!(store_build_uses_vault(tmp.path(), |family| {
            assert_eq!(family, FAMILY);
            Ok(true)
        }));
        assert!(store_build_uses_vault(tmp.path(), |_| Err("lookup".into())));
        // As the Store build writes it: understood, so a stale one lets go.
        write_store_marker(tmp.path(), FAMILY).unwrap();
        assert!(!store_build_uses_vault(tmp.path(), absent));
        // A Store build that cannot read its name: keeps an older marker, and
        // without one leaves a marker that keeps the data.
        write_unnamed_store_marker(tmp.path()).unwrap();
        assert!(!store_build_uses_vault(tmp.path(), absent));
        std::fs::remove_file(&marker).unwrap();
        write_unnamed_store_marker(tmp.path()).unwrap();
        assert!(store_build_uses_vault(tmp.path(), absent));

        for malformed in ["", "Memlore", "Memlore_short", "a b_8wekyb3d8bbwe", "\0"] {
            std::fs::write(&marker, malformed).unwrap();
            assert!(
                store_build_uses_vault(tmp.path(), absent),
                "{malformed:?} must keep the data"
            );
        }
        std::fs::write(&marker, [0xff, 0xfe]).unwrap();
        assert!(store_build_uses_vault(tmp.path(), absent), "not UTF-8");
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        assert!(store_build_uses_vault(tmp.path(), absent), "not a file");
    }

    /// Security: this decides whether a journal is erased. Each Windows install
    /// asks about the other one, and any doubt keeps the data.
    #[test]
    fn data_goes_only_when_the_other_windows_install_is_confirmed_absent() {
        const ACCESS_DENIED: u32 = 5;
        const PATH_NOT_FOUND: u32 = 3;
        const KEY_DELETED: u32 = 1018;
        let kept_when_packaged = |open_result: u32| {
            data_kept(
                true,
                || NsisKey::from_open_result(open_result),
                || panic!("the Store build must not ask about itself"),
            )
        };
        assert_eq!(kept_when_packaged(2), None, "ERROR_FILE_NOT_FOUND");
        assert_eq!(kept_when_packaged(0), Some(DataKept::InstallerVersion));
        for code in [ACCESS_DENIED, PATH_NOT_FOUND, KEY_DELETED, u32::MAX] {
            assert_eq!(
                kept_when_packaged(code),
                Some(DataKept::Unknown),
                "error {code} proves nothing"
            );
        }

        let kept_when_unpackaged = |store_uses_vault: bool| {
            data_kept(
                false,
                || panic!("the NSIS install must not ask about itself"),
                || store_uses_vault,
            )
        };
        assert_eq!(kept_when_unpackaged(false), None);
        assert_eq!(kept_when_unpackaged(true), Some(DataKept::StoreVersion));
    }

    /// Security: a user who read "your journal stays" never loses it, whatever
    /// happened to the other install since, and the webview cannot ask for more
    /// than the backend's own plan erases.
    #[test]
    fn the_webview_flag_only_restricts_what_is_erased() {
        let vault = abs("/Users/tester/AppData/Roaming/app.memlore");
        let plan = |kept| TargetPlan {
            accepted: vec![vault.clone()],
            skipped: vec![],
            kept,
        };
        let kept = Some(DataKept::StoreVersion);

        assert_eq!(plan(None).agreed_targets(true), Ok(vec![vault.clone()]));
        assert!(plan(None).agreed_targets(false).is_err(), "told it stays");
        assert_eq!(plan(kept).agreed_targets(true), Ok(vec![]));
        assert_eq!(plan(kept).agreed_targets(false), Ok(vec![]));
    }

    /// Security: the other install came or went while the native dialog was open.
    #[test]
    fn a_plan_that_changed_since_the_confirmation_is_refused() {
        let kept = Some(DataKept::StoreVersion);
        assert!(check_still_as_confirmed(kept, None).is_err());
        assert!(check_still_as_confirmed(None, kept).is_err());
        assert_eq!(check_still_as_confirmed(None, None), Ok(()));
        assert_eq!(check_still_as_confirmed(kept, kept), Ok(()));
    }

    /// The real registry, with a key every user has and one nobody has.
    #[cfg(windows)]
    #[test]
    fn registry_lookup_tells_present_from_absent() {
        assert_eq!(user_registry_key_state("Software"), NsisKey::Present);
        assert_eq!(
            user_registry_key_state(
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Memlore No Such Product"
            ),
            NsisKey::Absent
        );
    }

    /// The real lookup, with a package every Windows has (Settings) and one
    /// that does not exist.
    #[cfg(windows)]
    #[test]
    fn package_lookup_tells_installed_from_absent() {
        let settings = "windows.immersivecontrolpanel_cw5n1h2txyewy";
        assert_eq!(is_package_installed(settings), Ok(true));
        assert_eq!(
            is_package_installed("Coprimal.NoSuchApp_8wekyb3d8bbwe"),
            Ok(false)
        );

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(STORE_MARKER), settings).unwrap();
        assert!(store_build_uses_vault(tmp.path(), is_package_installed));
    }

    /// Security: the registry never chooses what runs.
    #[test]
    fn only_the_uninstaller_beside_the_running_app_is_used() {
        let exe = abs("/Users/tester/AppData/Local/Memlore/memlore.exe");
        let own = exe.with_file_name("uninstall.exe");
        let quoted = format!("\"{}\"", own.display());
        assert_eq!(uninstaller_beside(&exe, &quoted), Some(own.clone()));
        assert_eq!(
            uninstaller_beside(&exe, &quoted.to_uppercase()),
            Some(own.clone())
        );
        for other in [
            String::new(),
            format!("{quoted} /S"),
            format!("\"{}\"", abs("/Temp/uninstall.exe").display()),
            format!("\"{}\"", exe.with_file_name("evil.exe").display()),
            format!("cmd /c {}", own.display()),
        ] {
            assert_eq!(uninstaller_beside(&exe, &other), None, "{other}");
        }
    }

    // ── dir_is_writable ──────────────────────────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn dir_is_writable_is_false_without_the_write_bit() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root ignores permission bits entirely; the assertion is meaningless there.
        if unsafe { libc::geteuid() } != 0 {
            assert!(
                !dir_is_writable(&locked),
                "r-xr-xr-x must not report as writable"
            );
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

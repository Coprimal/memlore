//! Folder-backed cloud connect commands (iCloud Drive and a local directory).
//!
//! Google Drive keeps its OAuth two-phase flow in [`crate::commands::gdrive`].
//! This module owns the filesystem-provider entry points: a TCC-safe
//! availability probe and `cloud_folder_connect`, which then joins the
//! shared [`memlore_engine::sync::connect::complete_cloud_connect`] pipeline.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
#[cfg(windows)]
use tauri::Manager;
use tauri::{AppHandle, Runtime, State};

use crate::commands::gdrive::GdriveConnectOutcome;
use crate::db;
use crate::sync::local_provider::LocalSyncProvider;
use crate::sync::CloudProvider;
use crate::{AppState, EncryptionKeyState, GDriveSessionState};

/// TCC-safe iCloud Drive probe. `path` is the CloudDocs root (not the
/// `Memlore` sync folder, `Memlore Dev` in dev builds).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IcloudAvailability {
    pub available: bool,
    pub path: String,
}

#[cfg(not(windows))]
const ICLOUD_GRANT_ACCESS: &str = "Grant Memlore access to iCloud Drive in System Settings › Privacy & Security › Files and Folders, then retry.";
#[cfg(not(windows))]
const ICLOUD_DRIVE_UNAVAILABLE: &str =
    "iCloud Drive is not available. Enable iCloud Drive in System Settings, then retry.";
/// The frontend matches "Grant Memlore access" (`gdriveConnectStore.ts`).
#[cfg(windows)]
const ICLOUD_GRANT_ACCESS: &str =
    "Grant Memlore access to the iCloud Drive folder in Windows, then retry.";
#[cfg(windows)]
const ICLOUD_DRIVE_UNAVAILABLE: &str = "iCloud Drive is not available. Install iCloud for Windows or choose your iCloud Drive folder, then retry.";
/// The user's iCloud Drive folder on Windows, in the app data dir: one absolute
/// path as plain text. Per device, never synced; older builds ignore it.
#[cfg(any(windows, test))]
const ICLOUD_ROOT_FILE: &str = "icloud_root";
const ALREADY_CONNECTED: &str = "Disconnect the current provider first";

/// `$HOME/Library/Mobile Documents/com~apple~CloudDocs` on macOS,
/// [`windows_icloud_root`] on Windows, `None` elsewhere.
///
/// Uses `metadata` only — never `read_dir` — so the Files-and-Folders TCC
/// prompt fires on Connect, not when the picker renders.
#[cfg_attr(not(windows), allow(unused_variables))]
fn icloud_cloud_docs_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Mobile Documents")
                .join("com~apple~CloudDocs")
        })
    }
    #[cfg(windows)]
    {
        let app_data = app.path().app_data_dir().ok()?;
        let user_profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
        windows_icloud_root(&app_data, user_profile.as_deref())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

/// The iCloud Drive folder on Windows: the user's choice in
/// [`ICLOUD_ROOT_FILE`], else `<user_profile>\iCloudDrive`.
///
/// An override that cannot be read or is no absolute path gives `None`, not the
/// default folder: syncing to a folder the user moved away from would split the
/// vault. Whether the folder exists is the caller's check.
#[cfg(any(windows, test))]
fn windows_icloud_root(app_data: &Path, user_profile: Option<&Path>) -> Option<PathBuf> {
    match std::fs::read_to_string(app_data.join(ICLOUD_ROOT_FILE)) {
        Ok(text) => {
            // A file written by hand usually ends with a line break.
            let root = PathBuf::from(text.trim_end_matches(['\r', '\n']));
            root.is_absolute().then_some(root)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            user_profile.map(|home| home.join("iCloudDrive"))
        }
        Err(e) => {
            log::warn!("icloud: cannot read {ICLOUD_ROOT_FILE}: {e}");
            None
        }
    }
}

/// Validates `path` as the iCloud Drive folder and stores it in
/// [`ICLOUD_ROOT_FILE`]. A refused path leaves the stored one as it was.
#[cfg(any(windows, test))]
fn store_icloud_root(app_data: &Path, path: &str) -> Result<(), String> {
    use std::io::Write;

    let root = Path::new(path);
    if !root.is_absolute() {
        return Err(format!("Sync folder path is not absolute: {path}"));
    }
    // Resolved on both sides, so `..`, a link or another case cannot hide that
    // the folder is Memlore's own.
    let resolve = |dir: &Path| {
        dir.canonicalize()
            .map_err(|e| map_folder_access_error(dir, e, false))
    };
    let resolved = resolve(root)?;
    if resolved.starts_with(resolve(app_data)?) {
        return Err("The iCloud Drive folder must not be inside Memlore's data folder".to_string());
    }
    // Connect adds this folder name itself: a second one inside the vault folder
    // would look like an empty cloud and split the vault.
    let vault = crate::app_identity::ICLOUD_FOLDER_NAME;
    if resolved
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(vault))
    {
        return Err(format!(
            "Choose the iCloud Drive folder, not the {vault} folder inside it"
        ));
    }
    validate_sync_folder(root)?;

    // Replaced in one step: a half-written path could name another folder.
    let mut file = tempfile::NamedTempFile::new_in(app_data).map_err(|e| e.to_string())?;
    file.write_all(path.as_bytes()).map_err(|e| e.to_string())?;
    file.persist(app_data.join(ICLOUD_ROOT_FILE))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Stores the user's iCloud Drive folder for this device. The next iCloud
/// connect uses it; a connection made earlier keeps its folder.
#[cfg(windows)]
#[tauri::command(async)]
pub fn set_icloud_root<R: Runtime>(app: AppHandle<R>, path: String) -> Result<(), String> {
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    store_icloud_root(&app_data, &path)
}

fn map_icloud_io(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        ICLOUD_GRANT_ACCESS.to_string()
    } else {
        error.to_string()
    }
}

fn resolve_folder_root<R: Runtime>(
    app: &AppHandle<R>,
    kind: &str,
    root_path: Option<String>,
) -> Result<PathBuf, String> {
    match kind {
        "icloud" => {
            let cloud_docs = icloud_cloud_docs_path(app)
                .ok_or_else(|| "iCloud Drive is not available on this platform".to_string())?;
            Ok(cloud_docs.join(crate::app_identity::ICLOUD_FOLDER_NAME))
        }
        "local" => {
            let raw = root_path
                .ok_or_else(|| "root_path is required for the local provider".to_string())?;
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err("Sync folder path must not be empty".to_string());
            }
            Ok(PathBuf::from(trimmed))
        }
        _ => Err(format!("Unsupported folder provider: {kind}")),
    }
}

/// Off the main thread: on Windows the folder can be an offline network path,
/// and `metadata` then blocks until the network times out.
#[tauri::command(async)]
pub fn icloud_availability<R: Runtime>(app: AppHandle<R>) -> IcloudAvailability {
    let Some(path) = icloud_cloud_docs_path(&app) else {
        return IcloudAvailability {
            available: false,
            path: String::new(),
        };
    };
    let available = std::fs::metadata(&path)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    IcloudAvailability {
        available,
        path: path.to_string_lossy().into_owned(),
    }
}

/// Writability probe. A temp file is used because
/// `metadata().permissions().readonly()` only checks the owner bit on Unix
/// and lies for group-writable dirs.
fn probe_folder_writable(path: &Path) -> std::io::Result<()> {
    let probe = path.join(".memlore-sync-writable-probe");
    match std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn map_folder_access_error(path: &Path, error: std::io::Error, icloud: bool) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => {
            format!("Sync folder does not exist: {}", path.display())
        }
        std::io::ErrorKind::PermissionDenied if icloud => ICLOUD_GRANT_ACCESS.to_string(),
        std::io::ErrorKind::PermissionDenied => {
            format!(
                "Permission denied accessing sync folder: {}",
                path.display()
            )
        }
        _ => format!("Failed to access sync folder: {error}"),
    }
}

/// Exists / is-dir / writability probe for a folder sync root.
///
/// Uses `std::fs::metadata` so PermissionDenied and other IO errors are not
/// collapsed into "does not exist" the way `Path::exists` / `Path::is_dir` do.
pub(crate) fn validate_sync_folder(path: &Path) -> Result<(), String> {
    validate_sync_folder_kind(path, false)
}

fn validate_sync_folder_kind(path: &Path, icloud: bool) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(format!("Sync path is not a directory: {}", path.display()));
            }
        }
        Err(e) => return Err(map_folder_access_error(path, e, icloud)),
    }
    probe_folder_writable(path).map_err(|e| {
        if icloud && e.kind() == std::io::ErrorKind::PermissionDenied {
            ICLOUD_GRANT_ACCESS.to_string()
        } else {
            format!("Sync folder is not writable: {e}")
        }
    })
}

fn require_icloud_cloud_docs(cloud_docs: &Path) -> Result<(), String> {
    match std::fs::metadata(cloud_docs) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "iCloud Drive path is not a directory: {}",
            cloud_docs.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ICLOUD_DRIVE_UNAVAILABLE.to_string())
        }
        Err(e) => Err(map_icloud_io(e)),
    }
}

fn prepare_sync_folder(kind: &str, path: &Path) -> Result<(), String> {
    if kind == "icloud" {
        let cloud_docs = path
            .parent()
            .ok_or_else(|| "Invalid iCloud sync path".to_string())?;
        require_icloud_cloud_docs(cloud_docs)?;
        std::fs::create_dir_all(path).map_err(map_icloud_io)?;
        return validate_sync_folder_kind(path, true);
    }
    validate_sync_folder(path)
}

#[tauri::command]
pub async fn cloud_folder_connect<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    session_state: State<'_, GDriveSessionState>,
    session_id: String,
    provider: String,
    root_path: Option<String>,
    password: String,
) -> Result<GdriveConnectOutcome, String> {
    let password = zeroize::Zeroizing::new(password);

    let kind = match provider.as_str() {
        "icloud" | "local" => provider,
        other => return Err(format!("Unsupported folder provider: {other}")),
    };

    let root = resolve_folder_root(&app, &kind, root_path)?;

    {
        let conn = state.lock()?;
        if db::get_setting(&conn, "sync_connected")
            .map_err(|e| e.to_string())?
            .as_deref()
            == Some("true")
        {
            return Err(ALREADY_CONNECTED.to_string());
        }
    }

    prepare_sync_folder(&kind, &root)?;

    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    let vault_unlocked = key_state.is_initialized()?;
    let local_mode = {
        let conn = state.lock()?;
        let mode = db::get_encryption_mode(&conn).map_err(|e| e.to_string())?;
        if crate::commands::gdrive::password_check_required(
            &mode,
            password.is_empty(),
            vault_unlocked,
        ) && !db::verify_password_hash(&conn, &password).map_err(|e| e.to_string())?
        {
            return Err("Invalid password".to_string());
        }
        mode
    };

    let local_generation = {
        let conn = state.lock()?;
        db::get_sync_recovery_generation(&conn).map_err(|e| e.to_string())?
    };

    crate::commands::gdrive::refuse_other_vault(
        &CloudProvider::Folder(LocalSyncProvider::new(root.clone())),
        &state,
        &key_state,
    )
    .await?;

    let pending = crate::commands::pending_drive_session::PendingCloudSession::Folder {
        kind,
        root_path: root.to_string_lossy().into_owned(),
    };

    memlore_engine::sync::connect::complete_cloud_connect(
        &crate::commands::gdrive::DesktopConnectHooks {
            app: Some(&app),
            session_state: &session_state,
        },
        &*state,
        &*key_state,
        &session_id,
        CloudProvider::Folder(
            LocalSyncProvider::new(root).with_recovery_fence(local_generation, None),
        ),
        pending,
        local_mode,
        vault_unlocked,
        password.as_str(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::keychain::DesktopVaultHooks;
    use crate::commands::pending_drive_session::{self, PendingCloudSession};
    use crate::commands::sync::SYNC_GUARD_TEST_LOCK;
    use crate::db::schema::migrate;
    use crate::sync::rotation::{publish_keyring, rotate::rotate_keys, RecoverySource};
    use crate::test_support::mock_app::{guard_app_data_dir, mock_app, mock_app_with_state};
    use crate::utils::encryption::KdfParams;
    use crate::{AppState, EncryptionKeyState, StartupMode};
    use memlore_engine::vault::onboard::onboard_complete_inner;
    use memlore_engine::vault::setup::{
        begin_first_time_setup_inner, confirm_first_time_setup_inner,
    };
    use rusqlite::Connection;
    use serial_test::serial;
    use tauri::Manager;
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    fn password_app() -> tauri::App<tauri::test::MockRuntime> {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        migrate(&conn).expect("migrate");
        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        db::set_password_hash(&conn, "12345678").unwrap();
        let key_state = EncryptionKeyState::new();
        key_state
            .set_key(Zeroizing::new([7u8; 32]))
            .expect("unlock key_state");
        mock_app_with_state(AppState::new(conn), key_state, StartupMode::PasswordLocked)
    }

    fn unset_app() -> tauri::App<tauri::test::MockRuntime> {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        migrate(&conn).expect("migrate");
        db::set_encryption_mode(&conn, db::EncryptionMode::Unset).unwrap();
        mock_app_with_state(
            AppState::new(conn),
            EncryptionKeyState::new(),
            StartupMode::FirstLaunch,
        )
    }

    fn write_published_keyring(root: &Path) {
        let meta_dir = root.join(".meta");
        let keyring_dir = meta_dir.join("keyring");
        std::fs::create_dir_all(&keyring_dir).unwrap();
        std::fs::write(
            meta_dir.join("control.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "recovery_generation": 0,
                "recovery_lease": null,
                "updated_at": 1
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            keyring_dir.join("_meta.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 2,
                "epoch": 1,
                "master_fingerprint": "a1".repeat(32),
                "content_epoch": 1,
                "recovery_generation": 0,
                "created_at": 1,
                "updated_at": 1
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            keyring_dir.join("_recovery.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 2,
                "wrapped_master": "ab".repeat(60),
                "created_at": 1
            }))
            .unwrap(),
        )
        .unwrap();
    }

    async fn connect_local(
        app: &tauri::App<tauri::test::MockRuntime>,
        session_id: &str,
        root: &Path,
        password: &str,
    ) -> Result<GdriveConnectOutcome, String> {
        cloud_folder_connect(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            session_id.to_string(),
            "local".to_string(),
            Some(root.to_string_lossy().into_owned()),
            password.to_string(),
        )
        .await
    }

    #[tokio::test]
    #[serial]
    async fn empty_dir_password_mode_returns_ready() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = password_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();

        let outcome = connect_local(&app, "sess-ready", dir.path(), "12345678")
            .await
            .expect("connect must succeed");
        assert!(
            matches!(outcome, GdriveConnectOutcome::Ready),
            "expected Ready, got {outcome:?}"
        );
    }

    /// An app with a real vault of its own; also the vault's recovery phrase.
    fn vault_app() -> (tauri::App<tauri::test::MockRuntime>, String) {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let handle =
            begin_first_time_setup_inner(&conn, "12345678", "Desktop", KdfParams::FAST).unwrap();
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();
        let key_state = EncryptionKeyState::new();
        let (conn, _) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            "12345678",
            Path::new("unused.db"),
            None,
            None,
            None,
            &DesktopVaultHooks,
        )
        .unwrap();
        let app = mock_app_with_state(AppState::new(conn), key_state, StartupMode::PasswordLocked);
        (app, handle.mnemonic.join(" "))
    }

    /// Every settings row, to compare a vault's local state.
    fn settings_of(app: &tauri::App<tauri::test::MockRuntime>) -> Vec<(String, String)> {
        let state = app.state::<AppState>();
        let conn = state.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings ORDER BY key")
            .unwrap();
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Every folder (no bytes) and file below `root`, sorted.
    fn tree_of(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.push((path.clone(), None));
                    dirs.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    out.push((path, Some(bytes)));
                }
            }
        }
        out.sort();
        out
    }

    fn disconnect(app: &tauri::App<tauri::test::MockRuntime>) {
        let state = app.state::<AppState>();
        let conn = state.lock().unwrap();
        crate::commands::gdrive::clear_gdrive_settings(&conn).unwrap();
    }

    fn device_id_of(app: &tauri::App<tauri::test::MockRuntime>) -> String {
        let state = app.state::<AppState>();
        let conn = state.lock().unwrap();
        db::get_or_create_device_id(&conn).unwrap()
    }

    #[tokio::test]
    #[serial]
    async fn connect_to_another_vault_is_refused_and_changes_nothing() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let dir = TempDir::new().unwrap();
        let (other, _) = vault_app();
        let _other_guard = guard_app_data_dir(&other);
        connect_local(&other, "sess-other", dir.path(), "12345678")
            .await
            .expect("the other vault claims the empty folder");

        let (app, _) = vault_app();
        let _guard = guard_app_data_dir(&app);
        let settings = settings_of(&app);
        let tree = tree_of(dir.path());

        let result = connect_local(&app, "sess-refused", dir.path(), "12345678").await;

        assert_eq!(tree_of(dir.path()), tree, "the other vault's folder");
        assert_eq!(settings_of(&app), settings, "the own vault's settings");
        assert_eq!(
            result.expect_err("another vault must be refused"),
            crate::commands::gdrive::CLOUD_HOLDS_OTHER_VAULT
        );

        // The own journal still connects somewhere else.
        let empty = TempDir::new().unwrap();
        let outcome = connect_local(&app, "sess-empty", empty.path(), "12345678")
            .await
            .expect("an empty folder must connect");
        assert!(
            matches!(outcome, GdriveConnectOutcome::Ready),
            "{outcome:?}"
        );
    }

    /// Only a cloud that surely holds another vault is refused. In doubt the
    /// connect goes on, as it did before the check.
    #[tokio::test]
    #[serial]
    async fn a_doubtful_other_vault_is_not_refused() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        type Doubt = fn(&Path, &str);
        let doubts: [(&str, Doubt); 4] = [
            ("no content list", |root, _| {
                std::fs::remove_file(root.join(".meta/keyring/_content.json")).unwrap()
            }),
            ("a content list that cannot be parsed", |root, _| {
                std::fs::write(root.join(".meta/keyring/_content.json"), b"{not json").unwrap()
            }),
            ("an empty content list", |root, _| {
                let path = root.join(".meta/keyring/_content.json");
                let mut list: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                list["entries"] = serde_json::json!([]);
                list["latest_epoch"] = serde_json::json!(0);
                std::fs::write(&path, serde_json::to_vec(&list).unwrap()).unwrap()
            }),
            ("a folder of this device", |root, device_id| {
                std::fs::create_dir_all(root.join("generations/g-0").join(device_id)).unwrap()
            }),
        ];
        for (name, doubt) in doubts {
            pending_drive_session::reset();
            let dir = TempDir::new().unwrap();
            let (other, _) = vault_app();
            let _other_guard = guard_app_data_dir(&other);
            connect_local(&other, "sess-other", dir.path(), "12345678")
                .await
                .expect("the other vault claims the empty folder");
            let (app, _) = vault_app();
            let _guard = guard_app_data_dir(&app);
            doubt(dir.path(), &device_id_of(&app));

            let outcome = connect_local(&app, "sess-doubt", dir.path(), "12345678")
                .await
                .unwrap_or_else(|e| panic!("{name}: {e}"));

            assert!(
                matches!(
                    &outcome,
                    GdriveConnectOutcome::NeedsForceRePair { reason, .. } if reason == "vault_rotated"
                ),
                "{name}: {outcome:?}"
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn own_vault_reconnects_and_reports_a_peer_rotation() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let dir = TempDir::new().unwrap();
        let (app, phrase) = vault_app();
        let _guard = guard_app_data_dir(&app);
        connect_local(&app, "sess-first", dir.path(), "12345678")
            .await
            .expect("first connect");

        disconnect(&app);
        let outcome = connect_local(&app, "sess-again", dir.path(), "12345678")
            .await
            .expect("reconnect to the own vault");
        assert!(
            matches!(outcome, GdriveConnectOutcome::Ready),
            "{outcome:?}"
        );
        disconnect(&app);

        // A peer joins with the words and rotates the keys.
        let provider = LocalSyncProvider::new(dir.path().to_path_buf());
        let peer_keys = EncryptionKeyState::new();
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let conn = onboard_complete_inner(
            conn,
            &peer_keys,
            &provider,
            &phrase,
            "peer-password",
            "Peer",
            None,
            None,
            None,
            &DesktopVaultHooks,
        )
        .await
        .map_err(|(_, e)| e)
        .expect("the peer joins");
        let peer = AppState::new(conn);
        let (job, ctx, epoch) = rotate_keys(
            &provider,
            &peer,
            &peer_keys,
            "peer-password",
            None,
            Some(&phrase),
            None,
        )
        .await
        .expect("the peer rotates");
        publish_keyring(
            &provider,
            &peer,
            job,
            &ctx,
            RecoverySource::Stashed,
            None,
            epoch,
        )
        .await
        .expect("the peer publishes");

        // The keys alone must prove the vault is this device's own.
        let devices = dir.path().join("generations/g-0");
        std::fs::remove_dir_all(devices.join(device_id_of(&app))).unwrap();
        let outcome = connect_local(&app, "sess-rotated", dir.path(), "12345678")
            .await
            .expect("a rotated vault is an outcome, not an error");
        assert!(
            matches!(
                &outcome,
                GdriveConnectOutcome::NeedsForceRePair { reason, .. } if reason == "vault_rotated"
            ),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn empty_dir_unset_mode_stashes_folder_session() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = unset_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();
        let session_id = "sess-first-time";

        let outcome = connect_local(&app, session_id, dir.path(), "")
            .await
            .expect("unset empty connect must succeed");
        assert!(
            matches!(outcome, GdriveConnectOutcome::NeedsFirstTimeSetup),
            "expected NeedsFirstTimeSetup, got {outcome:?}"
        );

        match pending_drive_session::peek(session_id) {
            Some(PendingCloudSession::Folder { kind, root_path }) => {
                assert_eq!(kind, "local");
                assert_eq!(root_path, dir.path().to_string_lossy());
            }
            other => panic!("expected Folder pending session, got {other:?}"),
        }
    }

    #[tokio::test]
    #[serial]
    async fn published_keyring_unset_mode_needs_onboarding() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = unset_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();
        write_published_keyring(dir.path());

        let outcome = connect_local(&app, "sess-onboard", dir.path(), "")
            .await
            .expect("unset keyring connect must succeed");
        assert!(
            matches!(outcome, GdriveConnectOutcome::NeedsOnboarding),
            "expected NeedsOnboarding, got {outcome:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial]
    async fn unwritable_dir_errors_with_writable() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = password_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();
        let path = dir.path().to_path_buf();
        let _restore = ModeRestore::chmod(&path, 0o555);

        let err = connect_local(&app, "sess-unwritable", &path, "12345678")
            .await
            .expect_err("unwritable dir must fail");
        assert!(
            err.to_lowercase().contains("writable"),
            "error must mention writable, got {err}"
        );
    }

    #[tokio::test]
    #[serial]
    async fn unknown_provider_is_rejected() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = mock_app();
        let err = cloud_folder_connect(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            "sess-dropbox".to_string(),
            "dropbox".to_string(),
            None,
            String::new(),
        )
        .await
        .expect_err("dropbox must be rejected");
        assert!(
            !err.is_empty(),
            "unknown provider must return a non-empty error"
        );
    }

    #[tokio::test]
    #[serial]
    async fn already_connected_refuses_and_changes_nothing() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let (app, _) = vault_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();
        connect_local(&app, "sess-first", dir.path(), "12345678")
            .await
            .expect("first connect");
        let settings = settings_of(&app);
        let other = TempDir::new().unwrap();

        // The welcome page asks without a password.
        for password in ["12345678", ""] {
            let err = connect_local(&app, "sess-already", other.path(), password)
                .await
                .expect_err("already connected must fail");
            assert_eq!(err, ALREADY_CONNECTED);
        }

        assert_eq!(settings_of(&app), settings);
        assert!(tree_of(other.path()).is_empty());
    }

    /// The welcome page came up over a journal once, and its clean-up cleared
    /// that journal's sync settings.
    #[tokio::test]
    #[serial]
    async fn the_clean_up_of_an_abandoned_join_spares_a_journal() {
        use crate::commands::gdrive::gdrive_disconnect_abandoned_join;
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let (app, _) = vault_app();
        let _guard = guard_app_data_dir(&app);
        let dir = TempDir::new().unwrap();
        connect_local(&app, "sess-journal", dir.path(), "12345678")
            .await
            .expect("connect");
        let settings = settings_of(&app);

        gdrive_disconnect_abandoned_join(app.state(), app.state())
            .await
            .unwrap();
        assert_eq!(settings_of(&app), settings);

        let empty = unset_app();
        let _empty_guard = guard_app_data_dir(&empty);
        {
            let state = empty.state::<AppState>();
            let conn = state.lock().unwrap();
            db::set_setting(&conn, "sync_connected", "true").unwrap();
        }
        gdrive_disconnect_abandoned_join(empty.state(), empty.state())
            .await
            .unwrap();
        assert!(!settings_of(&empty)
            .iter()
            .any(|(key, _)| key == "sync_connected"));
    }

    /// The variable the iCloud Drive folder is looked up from.
    const HOME_VAR: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

    struct HomeGuard(Option<std::ffi::OsString>);
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(home) => std::env::set_var(HOME_VAR, home),
                None => std::env::remove_var(HOME_VAR),
            }
        }
    }

    #[cfg(unix)]
    struct ModeRestore {
        path: PathBuf,
        mode: u32,
    }
    #[cfg(unix)]
    impl ModeRestore {
        fn chmod(path: impl AsRef<Path>, mode: u32) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let path = path.as_ref().to_path_buf();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            Self { path, mode: 0o755 }
        }
    }
    #[cfg(unix)]
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
        }
    }

    #[test]
    #[serial]
    fn icloud_availability_false_when_home_lacks_clouddocs() {
        let tmp = TempDir::new().unwrap();
        let _restore = HomeGuard(std::env::var_os(HOME_VAR));
        std::env::set_var(HOME_VAR, tmp.path());

        let result = icloud_availability(mock_app().handle().clone());
        assert!(
            !result.available,
            "TempDir without CloudDocs must report available=false, got {result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_metadata_permission_denied_is_not_absence() {
        let tmp = TempDir::new().unwrap();
        let parent = tmp.path().join("parent");
        let target = parent.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let _restore = ModeRestore::chmod(&parent, 0o000);

        let err =
            validate_sync_folder(&target).expect_err("metadata PermissionDenied must fail closed");
        assert!(
            !err.to_lowercase().contains("does not exist"),
            "PermissionDenied must not be reported as absence, got {err}"
        );
    }

    #[test]
    fn prepare_icloud_without_clouddocs_does_not_create_parents() {
        let tmp = TempDir::new().unwrap();
        let cloud_docs = tmp.path().join("com~apple~CloudDocs");
        let memlore = cloud_docs.join("Memlore");

        let err =
            prepare_sync_folder("icloud", &memlore).expect_err("missing CloudDocs must refuse");
        assert!(
            !cloud_docs.exists(),
            "must not create a fake CloudDocs tree (err was {err})"
        );
    }

    #[test]
    fn windows_icloud_root_never_falls_back_from_an_override() {
        let app_data = TempDir::new().unwrap();
        let profile = TempDir::new().unwrap();
        let default = profile.path().join("iCloudDrive");
        std::fs::create_dir(&default).unwrap();
        let root = || windows_icloud_root(app_data.path(), Some(profile.path()));
        let file = app_data.path().join(ICLOUD_ROOT_FILE);

        assert_eq!(root(), Some(default));

        // A missing override stays the root, and connecting to it creates nothing.
        let missing = profile.path().join("moved").join("iCloudDrive");
        std::fs::write(&file, missing.to_str().unwrap()).unwrap();
        assert_eq!(root(), Some(missing.clone()));
        prepare_sync_folder("icloud", &missing.join("Memlore"))
            .expect_err("an override without its folder must refuse");
        assert!(!profile.path().join("moved").exists());

        for broken in ["", "iCloudDrive"] {
            std::fs::write(&file, broken).unwrap();
            assert_eq!(root(), None, "override {broken:?} must turn iCloud off");
        }
    }

    #[test]
    fn store_icloud_root_keeps_only_a_usable_folder() {
        let tmp = TempDir::new().unwrap();
        let dir = |name: &str| {
            let path = tmp.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let app_data = dir("app-data");
        let good = dir("My iCloud Drive");
        let stored = || std::fs::read_to_string(app_data.join(ICLOUD_ROOT_FILE)).unwrap();

        store_icloud_root(&app_data, good.to_str().unwrap()).expect("a good folder");
        assert_eq!(stored(), good.to_str().unwrap());

        let file = tmp.path().join("file.txt");
        std::fs::write(&file, "x").unwrap();
        // The vault folder itself: connect would create a second one inside it.
        let vault = crate::app_identity::ICLOUD_FOLDER_NAME.to_uppercase();
        let vault = dir(&format!("My iCloud Drive/{vault}"));
        let unwritable = dir("unwritable");
        let _restore = deny_new_files(&unwritable);
        #[allow(unused_mut)]
        let mut refused = vec![
            file,
            tmp.path().join("missing"),
            PathBuf::from("relative"),
            app_data.clone(),
            dir("app-data/media"),
            tmp.path().join("My iCloud Drive/../app-data"),
            vault,
            unwritable,
        ];
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&app_data, &link).unwrap();
            refused.push(link);
        }
        for path in refused {
            let result = store_icloud_root(&app_data, path.to_str().unwrap());
            assert!(result.is_err(), "{} must be refused", path.display());
            assert_eq!(stored(), good.to_str().unwrap(), "after {}", path.display());
        }
    }

    #[cfg(unix)]
    fn deny_new_files(dir: &Path) -> ModeRestore {
        ModeRestore::chmod(dir, 0o555)
    }

    /// Denies Everyone "add file". Deleting the folder still works.
    #[cfg(windows)]
    fn deny_new_files(dir: &Path) {
        let status = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/deny", "*S-1-1-0:(WD)"])
            .status()
            .expect("icacls");
        assert!(status.success(), "icacls failed: {status}");
    }

    #[cfg(any(target_os = "macos", windows))]
    #[tokio::test]
    #[serial]
    async fn icloud_connect_without_clouddocs_refuses_and_does_not_create_tree() {
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending_drive_session::reset();
        let app = password_app();
        let _guard = guard_app_data_dir(&app);

        let tmp = TempDir::new().unwrap();
        let _restore = HomeGuard(std::env::var_os(HOME_VAR));
        std::env::set_var(HOME_VAR, tmp.path());

        let connect = || {
            cloud_folder_connect(
                app.handle().clone(),
                app.state(),
                app.state(),
                app.state(),
                "sess-no-clouddocs".to_string(),
                "icloud".to_string(),
                None,
                "12345678".to_string(),
            )
        };
        let cloud_docs = tmp.path().join(if cfg!(windows) {
            "iCloudDrive"
        } else {
            "Library/Mobile Documents/com~apple~CloudDocs"
        });

        let err = connect()
            .await
            .expect_err("icloud connect without CloudDocs must refuse");
        assert!(
            !cloud_docs.exists(),
            "must not create a fake CloudDocs tree (err was {err})"
        );

        // An override without its folder refuses too, even though the default
        // folder is there.
        #[cfg(windows)]
        {
            std::fs::create_dir(&cloud_docs).unwrap();
            let app_data = app.path().app_data_dir().unwrap();
            let moved = tmp.path().join("moved");
            let missing = moved.join("iCloudDrive");
            std::fs::write(app_data.join(ICLOUD_ROOT_FILE), missing.to_str().unwrap()).unwrap();

            assert!(!icloud_availability(app.handle().clone()).available);
            let err = connect()
                .await
                .expect_err("an override without its folder must refuse");
            assert!(
                !moved.exists(),
                "must not create the override tree (err was {err})"
            );
            assert_eq!(std::fs::read_dir(&cloud_docs).unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn icloud_create_permission_denied_is_grant_access() {
        let tmp = TempDir::new().unwrap();
        let cloud_docs = tmp.path().join("com~apple~CloudDocs");
        std::fs::create_dir(&cloud_docs).unwrap();
        let _restore = ModeRestore::chmod(&cloud_docs, 0o555);

        let err = prepare_sync_folder("icloud", &cloud_docs.join("Memlore"))
            .expect_err("unwritable CloudDocs must fail");
        assert_eq!(err, ICLOUD_GRANT_ACCESS);
    }
}

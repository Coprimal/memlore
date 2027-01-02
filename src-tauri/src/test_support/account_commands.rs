//! Characterisation tests of the desktop account commands in
//! `commands::crypto`: whole commands on a real vault on disk, connected to a
//! folder cloud. They pin what the commands do today, before their bodies move
//! into `memlore-engine` (mobile plan M2d, Phase 1), so the move may not edit
//! them.
//!
//! Compare key material with `assert!(a == b)`, never `assert_eq!`: a failure
//! must not print it.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use memlore_engine::ops::entries::{create_entry_impl, save_entry_content_impl};
use memlore_engine::vault::biometric::{read_biometric_enabled, write_biometric_enabled};
use memlore_engine::vault::onboard::{
    onboard_complete_inner, onboard_validate_passphrase_inner, WRONG_RECOVERY_PHRASE_ERROR,
};
use memlore_engine::vault::setup::{begin_first_time_setup_inner, confirm_first_time_setup};
use memlore_engine::vault::startup::startup_init;
use memlore_engine::vault::unlock::unlock_with_password;
use memlore_engine::yjs_doc::build_entry_yjs;
use rusqlite::Connection;
use tauri::test::MockRuntime;
use tauri::Manager;
use zeroize::Zeroizing;

use super::mock_app::{guard_app_data_dir, mock_app, AppDataDirGuard};
use crate::commands::cloud::cloud_folder_connect;
use crate::commands::crypto::{
    change_password, recover_with_passphrase, refresh_devices_from_cloud, remove_device,
    rename_device, reset_recovery_phrase, resume_rotation, revoke_device, rotate_master_key,
};
use crate::commands::gdrive::GdriveConnectOutcome;
use crate::commands::keychain::{DesktopVaultHooks, OS_KEK_WIPES};
use crate::commands::sync::{
    configured_cloud_provider, ensure_safe_to_push, make_configured_provider, SyncInProgressGuard,
    SYNC_GUARD_TEST_LOCK, SYNC_IN_PROGRESS_ERR,
};
use crate::db;
use crate::sync::engine::{SyncEngine, SyncTrigger};
use crate::sync::keyring_v2::io::{
    device_slot_path, list_device_slots, read_meta, write_device_slot, write_meta, CONTENT_PATH,
    META_PATH, RECOVERY_PATH,
};
use crate::sync::keyring_v2::types::{DeviceSlotV2, KeyringMetaV2, KEYRING_V2_VERSION};
use crate::sync::rotation::{state as job_state, ROTATION_ALREADY_ACTIVE_ERROR};
use crate::sync::CloudProvider;
use crate::utils::boot_file::{self, BootFile, UnlockMethod};
use crate::utils::encryption::{
    derive_sqlcipher_key, key_fingerprint, wrap_content_key, KdfParams,
};
use crate::utils::recovery::generate_recovery_mnemonic;
use crate::{AppState, EncryptionKeyState, StartupMode};

const PASSWORD: &str = "old-password-12";
const NEW_PASSWORD: &str = "new-password-34";
/// Device ids are hex and dashes; anything else is skipped when listed.
const PEER_ID: &str = "0b5e55ed-0000-4000-8000-000000000001";
const ENTRY_TITLE: &str = "Before";
const ENTRY_TEXT: &str = "Written before the account command";
/// Marks the in-memory connection of a locked app, to tell it from the vault.
const PLACEHOLDER_MARKER: &str = "test_locked_placeholder";

/// An unlocked desktop vault of the current shape, holding one entry and
/// connected to a folder cloud with its published keyring and one peer device.
///
/// It holds [`SYNC_GUARD_TEST_LOCK`] for its whole life, because the connect
/// and the rotation commands take the process-wide sync guard: a test must not
/// lock it again.
struct Vault {
    // Before the data dir guard: the DB closes before its folder goes.
    app: tauri::App<MockRuntime>,
    _data_dir: AppDataDirGuard,
    _cloud: tempfile::TempDir,
    db_path: PathBuf,
    phrase: String,
    entry_id: String,
    _sync_lock: MutexGuard<'static, ()>,
}

impl Vault {
    async fn create() -> Self {
        let sync_lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let app = mock_app();
        // The commands and the cleanup both use this folder: never let it be
        // the real `app.memlore` or `app.memlore.dev` one.
        let resolved = app.path().app_data_dir().unwrap();
        assert!(
            resolved
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("app.memlore.mock-app-")),
            "not a mock app data dir: {resolved:?}"
        );
        let data_dir = guard_app_data_dir(&app);
        let db_path = data_dir.0.join("memlore.db");

        let phrase = {
            let state = app.state::<AppState>();
            let key_state = app.state::<EncryptionKeyState>();
            let (conn, mode) = startup_init(&db_path, &key_state, &DesktopVaultHooks).unwrap();
            assert_eq!(mode, StartupMode::FirstLaunch);
            state.set_connection(conn).unwrap();
            let handle = {
                let conn = state.lock().unwrap();
                begin_first_time_setup_inner(&conn, PASSWORD, "Desktop", KdfParams::FAST).unwrap()
            };
            let answers: Vec<String> = handle
                .challenge_indices
                .iter()
                .map(|&i| handle.mnemonic[i].clone())
                .collect();
            confirm_first_time_setup(
                &db_path,
                &state,
                &key_state,
                &handle.setup_id,
                &answers,
                PASSWORD,
                None,
                None,
                &DesktopVaultHooks,
            )
            .unwrap();
            handle.mnemonic.join(" ")
        };

        let entry_id = {
            let state = app.state::<AppState>();
            let conn = state.lock().unwrap();
            let journal = db::list_journals(&conn, None).unwrap()[0].id.clone();
            let entry = create_entry_impl(
                &conn,
                &journal,
                Some(ENTRY_TITLE),
                None,
                None,
                1_700_000_000,
            )
            .unwrap();
            let (yjs, text, preview) = build_entry_yjs(&[ENTRY_TEXT], &[]);
            save_entry_content_impl(&conn, &entry.id, &yjs, &text, &preview).unwrap();
            entry.id
        };

        let cloud = tempfile::tempdir().unwrap();
        let outcome = cloud_folder_connect(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            "account-commands".to_string(),
            "local".to_string(),
            Some(cloud.path().to_string_lossy().into_owned()),
            PASSWORD.to_string(),
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, GdriveConnectOutcome::Ready),
            "{outcome:?}"
        );

        let vault = Self {
            app,
            _data_dir: data_dir,
            _cloud: cloud,
            db_path,
            phrase,
            entry_id,
            _sync_lock: sync_lock,
        };
        vault.add_peer().await;

        // The connect publishes the keyring best-effort, and a boot file
        // without these fields sends the commands down their legacy paths.
        vault.assert_cloud_keyring_opens_with_the_phrase().await;
        let boot = vault.boot();
        assert!(
            boot.wrapped_content_list.is_some()
                && boot.wrapped_db_key.is_some()
                && boot.master_wrapped_db_key.is_some()
                && boot.recovery_wrapped.is_some(),
            "the fixture must have the current boot file shape"
        );
        vault
    }

    /// A second device: its slot in the cloud, pulled into the local table.
    async fn add_peer(&self) {
        let slot = DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: PEER_ID.to_string(),
            name: "Peer".to_string(),
            created_at: 1_700_000_000,
            last_seen_at: 1_700_000_000,
        };
        write_device_slot(&self.provider(), &slot).await.unwrap();
        let devices = refresh_devices_from_cloud(self.app.handle().clone(), self.app.state())
            .await
            .unwrap();
        assert_eq!(devices.len(), 2);
        assert!(devices
            .iter()
            .any(|d| d.device_id == PEER_ID && !d.is_current));
    }

    fn state(&self) -> tauri::State<'_, AppState> {
        self.app.state()
    }

    fn key_state(&self) -> tauri::State<'_, EncryptionKeyState> {
        self.app.state()
    }

    fn provider(&self) -> CloudProvider {
        configured_cloud_provider(&self.state().lock().unwrap())
            .unwrap()
            .expect("the vault is connected")
    }

    fn setting(&self, key: &str) -> Option<String> {
        db::get_setting(&self.state().lock().unwrap(), key).unwrap()
    }

    fn settings(&self) -> Vec<(String, String)> {
        let state = self.state();
        let conn = state.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings ORDER BY key")
            .unwrap();
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn boot_path(&self) -> PathBuf {
        boot_file::boot_path(&self.db_path)
    }

    fn boot(&self) -> BootFile {
        boot_file::load(&self.boot_path()).unwrap()
    }

    fn boot_bytes(&self) -> Vec<u8> {
        std::fs::read(self.boot_path()).unwrap()
    }

    /// Touch ID on, as the boot file and the DB record it. Written directly:
    /// test builds have no OS key store to hold the os_kek.
    fn turn_biometrics_on(&self) {
        let wrap = self
            .key_state()
            .with_master(|master| wrap_content_key(&[7u8; 32], master).map(hex::encode))
            .unwrap();
        let boot = BootFile {
            unlock_method: UnlockMethod::Both,
            os_kek_wrapped_master: Some(wrap),
            ..self.boot()
        };
        boot_file::save(&boot, &self.boot_path()).unwrap();
        write_biometric_enabled(&self.state().lock().unwrap(), true).unwrap();
        assert!(self.boot().os_kek_wrapped_master.is_some() && self.biometrics_enabled());
    }

    fn biometrics_enabled(&self) -> bool {
        read_biometric_enabled(&self.state().lock().unwrap()).unwrap()
    }

    fn assert_biometrics_are_off(&self) {
        let boot = self.boot();
        assert!(boot.os_kek_wrapped_master.is_none(), "os_kek wrap kept");
        assert_eq!(boot.unlock_method, UnlockMethod::Password);
        assert!(!self.biometrics_enabled());
    }

    /// The app as it is after a restart: no keys, and the in-memory
    /// placeholder instead of the vault's connection.
    fn lock(&self) {
        let placeholder = Connection::open_in_memory().unwrap();
        db::schema::migrate(&placeholder).unwrap();
        db::set_setting(&placeholder, PLACEHOLDER_MARKER, "1").unwrap();
        self.key_state().clear_key().unwrap();
        self.state().set_connection(placeholder).unwrap();
    }

    fn is_locked(&self) -> bool {
        !self.key_state().is_initialized().unwrap() && self.setting(PLACEHOLDER_MARKER).is_some()
    }

    /// The body of the `initialize_encryption` command.
    fn unlock(&self, password: &str) -> Result<(), String> {
        unlock_with_password(
            &self.db_path,
            &self.state(),
            &self.key_state(),
            &Zeroizing::new(password.to_string()),
            &DesktopVaultHooks,
        )
    }

    async fn recover(&self, phrase: &str) -> Result<(), String> {
        recover_with_passphrase(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            phrase.to_string(),
            NEW_PASSWORD.to_string(),
        )
        .await
    }

    fn assert_entry_reads(&self) {
        let state = self.state();
        let conn = state.lock().unwrap();
        let entry = db::get_entry(&conn, &self.entry_id).unwrap().unwrap();
        assert_eq!(entry.title.as_deref(), Some(ENTRY_TITLE));
        assert_eq!(entry.content_text.as_deref(), Some(ENTRY_TEXT));
    }

    /// After a restart only [`NEW_PASSWORD`] opens the vault.
    fn assert_only_the_new_password_unlocks(&self) {
        self.lock();
        assert_eq!(self.unlock(PASSWORD).unwrap_err(), "Invalid password");
        assert!(self.is_locked());
        self.unlock(NEW_PASSWORD).unwrap();
        self.assert_entry_reads();
        // The unlock reads the boot file only. Rotate, reset, revoke and the
        // next password change check the hash kept in the database instead.
        let state = self.state();
        let conn = state.lock().unwrap();
        assert!(db::verify_password_hash(&conn, NEW_PASSWORD).unwrap());
        assert!(!db::verify_password_hash(&conn, PASSWORD).unwrap());
    }

    async fn assert_cloud_keyring_opens_with_the_phrase(&self) {
        onboard_validate_passphrase_inner(&self.provider(), &self.phrase)
            .await
            .unwrap();
        assert!(self.setting(db::KEYRING_DIRTY_KEY).is_none());
    }

    async fn meta(&self) -> KeyringMetaV2 {
        read_meta(&self.provider()).await.unwrap().unwrap()
    }

    async fn cloud_slots(&self) -> Vec<DeviceSlotV2> {
        list_device_slots(&self.provider()).await.unwrap()
    }

    fn devices(&self) -> Vec<db::DeviceRow> {
        db::list_devices(&self.state().lock().unwrap()).unwrap()
    }

    fn own_device_id(&self) -> String {
        db::get_or_create_device_id(&self.state().lock().unwrap()).unwrap()
    }

    fn latest_job(&self) -> Option<db::RotationJobRow> {
        db::find_latest_rotation_job(&self.state().lock().unwrap()).unwrap()
    }

    fn cloud_file(&self, path: &str) -> PathBuf {
        let CloudProvider::Folder(folder) = self.provider() else {
            panic!("the vault is connected to a folder");
        };
        folder.root().join(path)
    }

    /// Puts a directory where a cloud file goes, so writing or deleting that
    /// file fails on every OS.
    fn block_cloud_file(&self, path: &str) {
        let file = self.cloud_file(path);
        std::fs::rename(&file, file.with_extension("saved")).unwrap();
        std::fs::create_dir(&file).unwrap();
    }

    fn unblock_cloud_file(&self, path: &str) {
        let file = self.cloud_file(path);
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(file.with_extension("saved"), &file).unwrap();
    }

    /// Runs a rotation command. Returns the phrase that must open the cloud
    /// keyring afterwards.
    async fn run(
        &self,
        rotation: Rotation,
        password: &str,
        phrase: &str,
    ) -> Result<String, String> {
        let app = self.app.handle().clone();
        let (state, key_state) = (self.app.state(), self.app.state());
        let password = password.to_string();
        match rotation {
            Rotation::Rotate => {
                rotate_master_key(app, state, key_state, password, phrase.to_string()).await?;
            }
            Rotation::Revoke => {
                let peer = PEER_ID.to_string();
                revoke_device(app, state, key_state, peer, password, phrase.to_string()).await?;
            }
            Rotation::Reset => return reset_recovery_phrase(app, state, key_state, password).await,
        }
        Ok(phrase.to_string())
    }

    async fn resume(&self, phrase: Option<&str>) -> Result<bool, String> {
        resume_rotation(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            PASSWORD.to_string(),
            phrase.map(str::to_string),
        )
        .await
    }

    /// One engine sync of a device of this vault with the folder cloud.
    async fn sync_device(&self, state: &AppState, keys: &EncryptionKeyState) {
        let provider = make_configured_provider(&self.state().lock().unwrap())
            .unwrap()
            .unwrap();
        let device_id = db::get_or_create_device_id(&state.lock().unwrap()).unwrap();
        let key = keys.with_sync_key(|key| Ok(Zeroizing::new(*key))).unwrap();
        let snapshot = keys.snapshot_for_engine().unwrap();
        let summary = SyncEngine::new(provider, device_id)
            .sync_now(state, &key, &snapshot, SyncTrigger::Manual)
            .await
            .unwrap();
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    }

    async fn before_rotation(&self) -> BeforeRotation {
        let meta = self.meta().await;
        let old_content_key = self
            .key_state()
            .with_sync_key_for_epoch(meta.content_epoch, |key| Ok(*key))
            .unwrap();
        BeforeRotation {
            meta,
            old_content_key,
        }
    }

    /// A finished rotation, in the cloud and on this device, now and after a
    /// restart. The recovery slot in the boot file is not checked here: the
    /// engine's `the_phrase_recovers_offline_right_after_a_rotation` does.
    async fn assert_rotated(&self, rotation: Rotation, before: &BeforeRotation, phrase: &str) {
        let job = self.latest_job().unwrap();
        assert_eq!(job.state, job_state::DONE, "{rotation:?}");
        for stash in [
            db::ROTATION_MASTER_OLD_WRAPPED_LOCAL,
            db::ROTATION_MASTER_NEW_WRAPPED_LOCAL,
        ] {
            assert!(self.setting(stash).is_none(), "{rotation:?} kept {stash}");
        }
        // A reset's new words stay until the user confirms them. No other
        // rotation keeps a phrase.
        let kept = matches!(rotation, Rotation::Reset).then(|| phrase.to_string());
        assert_eq!(
            self.setting(db::ROTATION_NEW_RECOVERY_MNEMONIC_STASH),
            kept,
            "{rotation:?}"
        );

        let meta = self.meta().await;
        assert_eq!(meta.epoch, before.meta.epoch + 1);
        assert_eq!(meta.content_epoch, before.meta.content_epoch + 1);
        assert_ne!(meta.master_fingerprint, before.meta.master_fingerprint);
        onboard_validate_passphrase_inner(&self.provider(), phrase)
            .await
            .unwrap();

        let own_id = self.own_device_id();
        let slots = self.cloud_slots().await;
        assert!(
            slots.len() == 1 && slots[0].device_id == own_id,
            "{rotation:?}: only this device keeps its slot"
        );
        let peers: Vec<_> = self
            .devices()
            .into_iter()
            .filter(|device| device.device_id != own_id)
            .map(|device| (device.device_id, device.is_revoked))
            .collect();
        match rotation {
            Rotation::Revoke => assert_eq!(peers, [(PEER_ID.to_string(), true)]),
            Rotation::Rotate | Rotation::Reset => assert_eq!(peers, []),
        }

        self.assert_holds_the_keys_of(&meta, before);
        self.lock();
        self.unlock(PASSWORD).unwrap();
        self.assert_holds_the_keys_of(&meta, before);
    }

    /// The master the cloud names, a new content key to write with, and the
    /// old one, which entries synced before the rotation still need.
    fn assert_holds_the_keys_of(&self, meta: &KeyringMetaV2, before: &BeforeRotation) {
        let key_state = self.key_state();
        let master_fingerprint = key_state
            .with_master(|master| Ok(hex::encode(key_fingerprint(master))))
            .unwrap();
        assert_eq!(master_fingerprint, meta.master_fingerprint);
        let latest = key_state
            .with_latest_sync_key(|epoch, _| Ok(epoch))
            .unwrap();
        assert_eq!(latest, meta.content_epoch);
        let old_content_key = key_state
            .with_sync_key_for_epoch(before.meta.content_epoch, |key| Ok(*key))
            .unwrap();
        assert!(
            old_content_key == before.old_content_key,
            "the old content key changed"
        );
        self.assert_entry_reads();
    }
}

/// The commands that rotate the master key.
#[derive(Clone, Copy, Debug)]
enum Rotation {
    Rotate,
    Reset,
    Revoke,
}

struct BeforeRotation {
    meta: KeyringMetaV2,
    old_content_key: [u8; 32],
}

#[tokio::test]
async fn change_password_swaps_the_password_and_keeps_the_recovery_slot() {
    let vault = Vault::create().await;
    vault.turn_biometrics_on();
    // Only a re-upload of the keyring clears this.
    db::set_setting(&vault.state().lock().unwrap(), db::KEYRING_DIRTY_KEY, "1").unwrap();
    let before = vault.boot();

    change_password(
        vault.app.handle().clone(),
        PASSWORD.to_string(),
        NEW_PASSWORD.to_string(),
    )
    .await
    .unwrap();

    vault.assert_entry_reads();
    assert!(
        vault.boot().recovery_wrapped == before.recovery_wrapped,
        "the recovery slot must not change"
    );
    vault.assert_biometrics_are_off();
    vault.assert_cloud_keyring_opens_with_the_phrase().await;
    vault.assert_only_the_new_password_unlocks();
}

#[tokio::test]
async fn change_password_refuses_a_wrong_old_password_and_changes_nothing() {
    let vault = Vault::create().await;
    let before = vault.boot_bytes();

    let err = change_password(
        vault.app.handle().clone(),
        "not-the-password".to_string(),
        NEW_PASSWORD.to_string(),
    )
    .await
    .unwrap_err();

    assert_eq!(err, "Old password is incorrect");
    assert!(vault.boot_bytes() == before, "the boot file changed");
    vault.lock();
    vault.unlock(PASSWORD).unwrap();
}

/// Only the password a rotation was started with can finish it.
#[tokio::test]
async fn change_password_is_refused_while_a_rotation_is_unfinished() {
    let vault = Vault::create().await;
    vault.block_cloud_file(CONTENT_PATH);
    let stopped = vault.run(Rotation::Rotate, PASSWORD, &vault.phrase).await;
    vault.unblock_cloud_file(CONTENT_PATH);
    assert!(stopped.is_err());
    assert_ne!(vault.latest_job().unwrap().state, job_state::DONE);
    let before = (vault.boot_bytes(), vault.settings());
    let change = || {
        change_password(
            vault.app.handle().clone(),
            PASSWORD.to_string(),
            NEW_PASSWORD.to_string(),
        )
    };

    let refused = change().await;

    assert_eq!(refused, Err(ROTATION_ALREADY_ACTIVE_ERROR.to_string()));
    assert!((vault.boot_bytes(), vault.settings()) == before);

    assert!(vault.resume(None).await.unwrap());
    change().await.unwrap();
    vault.assert_only_the_new_password_unlocks();
}

#[tokio::test]
async fn recovery_sets_a_new_password_and_keeps_the_recovery_slot() {
    let vault = Vault::create().await;
    vault.turn_biometrics_on();
    let before = vault.boot();
    vault.lock();
    let wipes_before = OS_KEK_WIPES.get();

    vault.recover(&vault.phrase).await.unwrap();

    assert_eq!(OS_KEK_WIPES.get(), wipes_before + 1, "os_kek not wiped");
    vault.assert_entry_reads();
    assert!(
        vault.boot().recovery_wrapped == before.recovery_wrapped,
        "the recovery slot must not change"
    );
    vault.assert_biometrics_are_off();
    vault.assert_only_the_new_password_unlocks();
}

#[tokio::test]
async fn recovery_refusals_leave_the_boot_file_and_the_connection_alone() {
    let vault = Vault::create().await;
    vault.lock();
    let other_phrase = generate_recovery_mnemonic().unwrap();
    let before = vault.boot_bytes();

    let err = vault.recover(&other_phrase).await.unwrap_err();
    assert_eq!(err, "Recovery phrase does not match this vault");
    assert!(vault.boot_bytes() == before, "the boot file changed");
    assert!(vault.is_locked());

    let no_slot = BootFile {
        recovery_wrapped: None,
        ..vault.boot()
    };
    boot_file::save(&no_slot, &vault.boot_path()).unwrap();
    let before = vault.boot_bytes();

    let err = vault.recover(&vault.phrase).await.unwrap_err();
    assert_eq!(
        err,
        "No recovery slot stored on this device — password recovery is unavailable \
         (this vault was set up before offline recovery existed)"
    );
    assert!(vault.boot_bytes() == before, "the boot file changed");
    assert!(vault.is_locked());

    vault.unlock(PASSWORD).unwrap();
    vault.assert_entry_reads();
}

/// The boot file the "boot file corrupt" screen offers recovery for: no unlock
/// method left, the recovery slot intact.
#[tokio::test]
async fn recovery_repairs_a_boot_file_without_any_unlock_method() {
    let vault = Vault::create().await;
    vault.lock();
    // `boot_file::save` refuses this shape, so edit the text.
    let text = std::fs::read_to_string(vault.boot_path()).unwrap();
    let bricked: String = text
        .lines()
        .filter(|line| {
            !["wrapped_key=", "kek_salt=", "unlock_method="]
                .iter()
                .any(|key| line.starts_with(key))
        })
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(vault.boot_path(), bricked).unwrap();
    assert!(boot_file::load(&vault.boot_path()).is_err());
    let startup = vault.app.state::<Mutex<StartupMode>>();
    *startup.lock().unwrap() = StartupMode::BootFileCorrupt;

    vault.recover(&vault.phrase).await.unwrap();

    assert_eq!(*startup.lock().unwrap(), StartupMode::PasswordLocked);
    vault.assert_entry_reads();
    assert!(vault.boot().recovery_wrapped.is_some());
    vault.assert_only_the_new_password_unlocks();
}

/// A one-time DB rekey killed after the boot file was written: the marker is
/// set and the DB still opens with the master-derived key only.
#[tokio::test]
async fn recovery_of_an_interrupted_migration_keeps_the_marker() {
    let vault = Vault::create().await;
    let db_path = vault.db_path.to_string_lossy().into_owned();
    let master_key = vault
        .key_state()
        .with_master(|master| Ok(derive_sqlcipher_key(master)))
        .unwrap();
    let db_key = vault
        .key_state()
        .with_db_key(|key| Ok(derive_sqlcipher_key(key)))
        .unwrap();
    {
        let state = vault.state();
        let conn = state.lock().unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
        conn.pragma_update(None, "rekey", format!("x'{}'", hex::encode(*master_key)))
            .unwrap();
    }
    let interrupted = BootFile {
        migration_in_progress: Some(true),
        ..vault.boot()
    };
    boot_file::save(&interrupted, &vault.boot_path()).unwrap();
    vault.lock();
    assert!(db::open_with_key(&db_path, &db_key).is_err());

    vault.recover(&vault.phrase).await.unwrap();

    vault.assert_entry_reads();
    let boot = vault.boot();
    assert_eq!(boot.migration_in_progress, Some(true));
    assert!(boot.recovery_wrapped == interrupted.recovery_wrapped);

    // The next unlock finishes the rekey.
    vault.assert_only_the_new_password_unlocks();
    assert_eq!(vault.boot().migration_in_progress, None);
    vault.lock();
    assert!(db::open_with_key(&db_path, &db_key).is_ok());
}

#[tokio::test]
async fn a_rotation_publishes_a_new_keyring_and_drops_the_peers() {
    for rotation in [Rotation::Rotate, Rotation::Reset, Rotation::Revoke] {
        let vault = Vault::create().await;
        let before = vault.before_rotation().await;

        let phrase = vault.run(rotation, PASSWORD, &vault.phrase).await.unwrap();

        vault.assert_rotated(rotation, &before, &phrase).await;
        if matches!(rotation, Rotation::Reset) {
            assert_eq!(
                onboard_validate_passphrase_inner(&vault.provider(), &vault.phrase)
                    .await
                    .unwrap_err(),
                WRONG_RECOVERY_PHRASE_ERROR,
                "the old phrase must stop working"
            );
        }
    }
}

/// A lock while the keys change stays a lock, and an unlock waits until they have
/// changed: in between it could load the old ones.
#[tokio::test]
async fn a_lock_during_a_rotation_holds_and_an_unlock_waits_for_its_end() {
    use crate::commands::crypto::{lock_vault, vault_keys_turn};

    for rotation in [
        Some(Rotation::Rotate),
        Some(Rotation::Reset),
        Some(Rotation::Revoke),
        None, // the resume of an interrupted rotation
    ] {
        let vault = Vault::create().await;
        if rotation.is_none() {
            vault.block_cloud_file(CONTENT_PATH);
            let stopped = vault.run(Rotation::Rotate, PASSWORD, &vault.phrase).await;
            vault.unblock_cloud_file(CONTENT_PATH);
            assert!(stopped.is_err() && vault.latest_job().is_some());
        }
        let command = async {
            match rotation {
                Some(rotation) => vault
                    .run(rotation, PASSWORD, &vault.phrase)
                    .await
                    .map(|_| ()),
                None => vault.resume(None).await.map(|_| ()),
            }
        };
        let lock_then_unlock = async {
            // The command is past its checks once it holds the sync guard and has a job.
            while vault.latest_job().is_none() || SyncInProgressGuard::try_acquire().is_some() {
                tokio::task::yield_now().await;
            }
            lock_vault(vault.app.handle(), &vault.key_state()).unwrap();
            let _turn = vault_keys_turn().await;
            let job = vault.latest_job().unwrap().state;
            (job, vault.key_state().is_initialized().unwrap())
        };

        let (result, (job, unlocked)) = tokio::join!(command, lock_then_unlock);

        result.unwrap_or_else(|e| panic!("{rotation:?}: {e}"));
        assert_eq!(
            job,
            job_state::DONE,
            "{rotation:?}: the unlock did not wait"
        );
        assert!(!unlocked, "{rotation:?}: the lock was undone");
        vault.lock();
        vault.unlock(PASSWORD).unwrap();
        vault.assert_entry_reads();
    }
}

/// A rotation that waited for a password change must not put the old one back.
#[tokio::test]
async fn a_rotation_refuses_a_password_that_changed_while_it_waited() {
    for rotation in [Rotation::Rotate, Rotation::Reset, Rotation::Revoke] {
        let vault = Vault::create().await;
        let turn = crate::commands::crypto::vault_keys_turn().await;
        let change = async {
            // The command has checked the password and waits once it holds this guard.
            while SyncInProgressGuard::try_acquire().is_some() {
                tokio::task::yield_now().await;
            }
            memlore_engine::vault::password::change_password(
                &vault.db_path,
                &vault.state(),
                &vault.key_state(),
                &Zeroizing::new(PASSWORD.to_string()),
                &Zeroizing::new(NEW_PASSWORD.to_string()),
                &DesktopVaultHooks,
            )
            .unwrap();
            drop(turn);
        };

        let (result, ()) = tokio::join!(vault.run(rotation, PASSWORD, &vault.phrase), change);

        assert_eq!(result.unwrap_err(), "Invalid password", "{rotation:?}");
        assert!(vault.latest_job().is_none(), "{rotation:?}");
        vault.assert_only_the_new_password_unlocks();
    }
}

/// A join is for a device without a journal. It used to take the connection out
/// before it found out.
#[tokio::test]
async fn a_join_on_a_device_with_a_journal_changes_nothing() {
    let vault = Vault::create().await;
    let devices = || format!("{:?}", vault.devices());
    let before = (vault.boot_bytes(), vault.settings(), devices());

    let result = crate::commands::crypto::onboard_complete(
        vault.app.handle().clone(),
        vault.app.state(),
        vault.app.state(),
        vault.phrase.clone(),
        NEW_PASSWORD.to_string(),
        "Joined".to_string(),
        None,
        None,
    )
    .await;

    assert_eq!(
        result,
        Err(memlore_engine::vault::setup::ALREADY_SET_UP_ERROR.to_string())
    );
    assert!((vault.boot_bytes(), vault.settings(), devices()) == before);
    vault.assert_entry_reads();
}

/// A join that fails in the cloud after it saved the keys here is tried again with
/// the same button. Refused, it would leave an empty journal without a cloud.
#[tokio::test]
async fn a_join_that_failed_in_the_cloud_can_be_finished() {
    use std::ffi::{c_char, c_int, c_void, CStr};
    thread_local! {
        static META: std::cell::RefCell<PathBuf> = Default::default();
    }
    // The device rows are written after the last read of the cloud and before the
    // check that precedes its first write: from then on `_meta.json` is unreadable.
    unsafe extern "C" fn block_meta(
        _: *mut c_void,
        _: c_int,
        _: *const c_char,
        table: *const c_char,
        _: i64,
    ) {
        if CStr::from_ptr(table).to_bytes() == b"devices" {
            META.with_borrow(|meta| {
                if meta.is_file() {
                    std::fs::rename(meta, meta.with_extension("saved")).unwrap();
                    std::fs::create_dir(meta).unwrap();
                }
            });
        }
    }

    let vault = Vault::create().await;
    META.replace(vault.cloud_file(META_PATH));
    let app = mock_app();
    let data_dir = guard_app_data_dir(&app);
    let db_path = data_dir.0.join("memlore.db");
    let state = app.state::<AppState>();
    let key_state = app.state::<EncryptionKeyState>();
    let (conn, mode) = startup_init(&db_path, &key_state, &DesktopVaultHooks).unwrap();
    assert_eq!(mode, StartupMode::FirstLaunch);
    *app.state::<Mutex<StartupMode>>().lock().unwrap() = mode;
    state.set_connection(conn).unwrap();
    let outcome = cloud_folder_connect(
        app.handle().clone(),
        app.state(),
        app.state(),
        app.state(),
        "join".to_string(),
        "local".to_string(),
        Some(vault._cloud.path().to_string_lossy().into_owned()),
        String::new(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, GdriveConnectOutcome::NeedsOnboarding),
        "{outcome:?}"
    );
    let finish = || {
        crate::commands::crypto::onboard_complete(
            app.handle().clone(),
            app.state(),
            app.state(),
            vault.phrase.clone(),
            NEW_PASSWORD.to_string(),
            "Joined".to_string(),
            Some("join".to_string()),
            None,
        )
    };
    let hook = |hook| {
        let conn = state.lock().unwrap();
        // SAFETY: a live connection, and a callback without captures.
        unsafe { rusqlite::ffi::sqlite3_update_hook(conn.handle(), hook, std::ptr::null_mut()) };
    };

    hook(Some(block_meta));
    let error = finish().await.unwrap_err();
    assert!(
        error.contains("Could not re-verify the cloud vault"),
        "{error}"
    );
    hook(None);
    vault.unblock_cloud_file(META_PATH);

    finish().await.unwrap();

    assert!(key_state.is_initialized().unwrap());
    let conn = state.lock().unwrap();
    let get = |key| db::get_setting(&conn, key).unwrap();
    assert_eq!(get("sync_connected").as_deref(), Some("true"));
    assert_eq!(get("sync_provider").as_deref(), Some("local"));
    let own_id = db::get_or_create_device_id(&conn).unwrap();
    drop(conn);
    let slots = vault.cloud_slots().await;
    assert!(slots.iter().any(|slot| slot.device_id == own_id));
}

#[tokio::test]
async fn refused_rotations_leave_no_job_and_change_nothing() {
    let vault = Vault::create().await;
    let boot = vault.boot_bytes();
    let cloud_keyring =
        || [META_PATH, RECOVERY_PATH].map(|path| std::fs::read(vault.cloud_file(path)).unwrap());
    let assert_untouched = |case: &str| {
        assert!(vault.latest_job().is_none(), "{case}: a job was created");
        assert!(vault.boot_bytes() == boot, "{case}: the boot file changed");
    };
    let cloud_before = cloud_keyring();
    let other_phrase = generate_recovery_mnemonic().unwrap();
    // Without the value: a reset that goes through returns the new phrase.
    let refusal = |result: Result<String, String>| result.map(|_| ()).unwrap_err();

    for rotation in [Rotation::Rotate, Rotation::Reset, Rotation::Revoke] {
        let sync = SyncInProgressGuard::try_acquire().unwrap();
        let err = refusal(vault.run(rotation, PASSWORD, &vault.phrase).await);
        drop(sync);
        assert_eq!(err, SYNC_IN_PROGRESS_ERR, "{rotation:?}");
        assert_untouched("sync guard held");

        let err = refusal(vault.run(rotation, NEW_PASSWORD, &vault.phrase).await);
        assert_eq!(err, "Invalid password", "{rotation:?}");
        assert_untouched("wrong password");
    }
    for rotation in [Rotation::Rotate, Rotation::Revoke] {
        let err = refusal(vault.run(rotation, PASSWORD, &other_phrase).await);
        assert_eq!(err, WRONG_RECOVERY_PHRASE_ERROR, "{rotation:?}");
        assert_untouched("wrong phrase");
    }
    let err = revoke_device(
        vault.app.handle().clone(),
        vault.app.state(),
        vault.app.state(),
        vault.own_device_id(),
        PASSWORD.to_string(),
        vault.phrase.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "Cannot revoke the current device — use Sign Out instead."
    );
    assert_untouched("revoke of this device");
    assert_eq!(vault.resume(None).await, Ok(false), "nothing to resume");
    assert!(cloud_keyring() == cloud_before, "the cloud keyring changed");

    // The folder now holds another vault: only its fingerprint tells.
    let other_vault = KeyringMetaV2 {
        master_fingerprint: hex::encode(key_fingerprint(&[9u8; 32])),
        ..vault.meta().await
    };
    write_meta(&vault.provider(), &other_vault).await.unwrap();
    let cloud_before = cloud_keyring();
    let err = refusal(vault.run(Rotation::Reset, PASSWORD, "").await);
    assert!(
        err.starts_with("reset_recovery_phrase: the connected cloud vault does not match"),
        "{err}"
    );
    assert_untouched("reset on another vault");
    assert!(cloud_keyring() == cloud_before, "the cloud keyring changed");
}

/// The publish stops after `_recovery.json` and the device slots went out, the
/// app restarts, and the user finishes the rotation.
#[tokio::test]
async fn a_rotation_whose_publish_failed_can_be_resumed() {
    for rotation in [Rotation::Rotate, Rotation::Revoke, Rotation::Reset] {
        let vault = Vault::create().await;
        let before = vault.before_rotation().await;
        vault.block_cloud_file(CONTENT_PATH);

        let err = vault
            .run(rotation, PASSWORD, &vault.phrase)
            .await
            .map(|_| ())
            .unwrap_err();

        assert!(err.contains("write _content.json"), "{rotation:?}: {err}");
        assert_eq!(
            vault.latest_job().unwrap().state,
            job_state::PUBLISH_KEYRING
        );
        assert_eq!(vault.meta().await.epoch, before.meta.epoch);
        vault.unblock_cloud_file(CONTENT_PATH);
        vault.lock();
        vault.unlock(PASSWORD).unwrap();

        let phrase = match rotation {
            Rotation::Revoke => {
                assert_eq!(
                    vault.resume(None).await.unwrap_err(),
                    "24-word recovery phrase required to publish revocation keyring"
                );
                assert_eq!(
                    vault.latest_job().unwrap().state,
                    job_state::PUBLISH_KEYRING
                );
                Some(vault.phrase.as_str())
            }
            Rotation::Rotate | Rotation::Reset => None,
        };
        assert_eq!(vault.resume(phrase).await, Ok(true), "{rotation:?}");

        // A reset that failed never returned its new words: after the resume
        // they are the only way into the vault, so they must be shown.
        let phrase_now = match rotation {
            Rotation::Reset => {
                crate::commands::crypto::get_pending_rotation_recovery(vault.app.state())
                    .unwrap()
                    .expect("the new words of a resumed reset")
            }
            Rotation::Rotate | Rotation::Revoke => vault.phrase.to_string(),
        };
        vault.assert_rotated(rotation, &before, &phrase_now).await;
        assert_eq!(vault.resume(phrase).await, Ok(false), "nothing left");
    }
}

/// A rotation killed right after its job row, then a forgotten password: the
/// stashes open with the old password only, so recovery ends the job.
#[tokio::test]
async fn recovery_ends_a_rotation_that_can_never_resume() {
    let vault = Vault::create().await;
    let before = vault.before_rotation().await;
    let boot = vault.boot_bytes();
    // A directory in place of its temporary file fails the boot file's save,
    // the first write after the job row.
    let blocker = vault.boot_path().with_extension("boot.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let err = vault
        .run(Rotation::Rotate, PASSWORD, &vault.phrase)
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(err.contains("boot file write failed"), "{err}");
    std::fs::remove_dir(&blocker).unwrap();
    assert_eq!(vault.latest_job().unwrap().state, job_state::COMMIT_LOCAL);
    assert!(vault.boot_bytes() == boot, "the boot file changed");
    assert!(ensure_safe_to_push(&vault.state()).is_err());
    vault.lock();

    vault.recover(&vault.phrase).await.unwrap();

    assert_eq!(vault.latest_job().unwrap().state, job_state::ABORTED);
    for stash in [
        db::ROTATION_MASTER_OLD_WRAPPED_LOCAL,
        db::ROTATION_MASTER_NEW_WRAPPED_LOCAL,
        db::ROTATION_NEW_RECOVERY_MNEMONIC_STASH,
    ] {
        assert!(vault.setting(stash).is_none(), "kept {stash}");
    }
    ensure_safe_to_push(&vault.state()).unwrap();
    vault.assert_holds_the_keys_of(&before.meta, &before);

    // A device that joins with the phrase reads what is written from here on.
    let (title, text) = ("After", "Written after the recovery");
    let entry_id = {
        let state = vault.state();
        let conn = state.lock().unwrap();
        let journal = db::list_journals(&conn, None).unwrap()[0].id.clone();
        let entry =
            create_entry_impl(&conn, &journal, Some(title), None, None, 1_700_000_100).unwrap();
        let (yjs, text, preview) = build_entry_yjs(&[text], &[]);
        save_entry_content_impl(&conn, &entry.id, &yjs, &text, &preview).unwrap();
        entry.id
    };
    vault.sync_device(&vault.state(), &vault.key_state()).await;
    let peer_conn = Connection::open_in_memory().unwrap();
    db::schema::migrate(&peer_conn).unwrap();
    let peer_keys = EncryptionKeyState::new();
    let peer_conn = onboard_complete_inner(
        peer_conn,
        &peer_keys,
        &vault.provider(),
        &vault.phrase,
        PASSWORD,
        "Joined peer",
        None,
        None,
        None,
        &DesktopVaultHooks,
    )
    .await
    .map_err(|(_, e)| e)
    .unwrap();
    let peer = AppState::new(peer_conn);
    vault.sync_device(&peer, &peer_keys).await;
    let read = db::get_entry(&peer.lock().unwrap(), &entry_id)
        .unwrap()
        .expect("the peer has the entry");
    assert_eq!(read.title.as_deref(), Some(title));
    assert_eq!(read.content_text.as_deref(), Some(text));

    vault
        .run(Rotation::Rotate, NEW_PASSWORD, &vault.phrase)
        .await
        .unwrap();

    assert_eq!(vault.latest_job().unwrap().state, job_state::DONE);
    let meta = vault.meta().await;
    assert_eq!(meta.epoch, before.meta.epoch + 1);
    // One more, not two: the key of the dead rotation is gone.
    assert_eq!(meta.content_epoch, before.meta.content_epoch + 1);
    vault.assert_holds_the_keys_of(&meta, &before);
    vault.lock();
    vault.unlock(NEW_PASSWORD).unwrap();
    vault.assert_holds_the_keys_of(&meta, &before);
}

#[tokio::test]
async fn remove_device_keeps_the_row_until_the_cloud_slot_is_gone() {
    let vault = Vault::create().await;
    let meta = std::fs::read(vault.cloud_file(META_PATH)).unwrap();
    let remove = || {
        remove_device(
            vault.app.handle().clone(),
            vault.app.state(),
            PEER_ID.to_string(),
        )
    };
    let slot = device_slot_path(PEER_ID);

    vault.block_cloud_file(&slot);
    let err = remove().await.unwrap_err();
    assert!(
        err.starts_with("remove_device: delete cloud slot: "),
        "{err}"
    );
    assert_eq!(vault.devices().len(), 2, "the row must stay for a retry");
    vault.unblock_cloud_file(&slot);
    assert_eq!(vault.cloud_slots().await.len(), 2);

    remove().await.unwrap();

    let own_id = vault.own_device_id();
    let slots = vault.cloud_slots().await;
    assert!(slots.len() == 1 && slots[0].device_id == own_id);
    let devices = vault.devices();
    assert!(devices.len() == 1 && devices[0].is_current);
    assert!(
        std::fs::read(vault.cloud_file(META_PATH)).unwrap() == meta,
        "removing a device must not rotate the keys"
    );
}

#[tokio::test]
async fn renaming_this_device_rewrites_its_slot_or_marks_it_dirty_during_a_sync() {
    let vault = Vault::create().await;
    let own_id = vault.own_device_id();
    let rename = |name: &str| {
        rename_device(
            vault.app.handle().clone(),
            vault.app.state(),
            own_id.clone(),
            name.to_string(),
        )
    };
    let local_name = || {
        let current = vault.devices().into_iter().find(|d| d.is_current);
        current.unwrap().name
    };
    let own_slot = || async {
        let mut slots = vault.cloud_slots().await;
        slots.retain(|slot| slot.device_id == own_id);
        slots.pop().unwrap()
    };
    let before = own_slot().await;

    let sync = SyncInProgressGuard::try_acquire().unwrap();
    rename("During a sync").await.unwrap();
    drop(sync);
    assert_eq!(local_name(), "During a sync");
    assert_eq!(own_slot().await.name, before.name);
    assert_eq!(
        vault.setting(db::DEVICE_SLOT_DIRTY_KEY).as_deref(),
        Some("1")
    );

    rename("Work Mac").await.unwrap();
    assert_eq!(local_name(), "Work Mac");
    let after = own_slot().await;
    assert_eq!(after.name, "Work Mac");
    assert_eq!(after.created_at, before.created_at);
    assert!(vault.setting(db::DEVICE_SLOT_DIRTY_KEY).is_none());
}

mod account_commands;
pub mod mock_app;
mod recovery_commands;
mod transfer_commands;

use std::path::PathBuf;
use std::sync::MutexGuard;

use memlore_engine::ops::entries::{create_entry_impl, save_entry_content_impl};
use memlore_engine::vault::setup::{begin_first_time_setup_inner, confirm_first_time_setup};
use memlore_engine::vault::startup::startup_init;
use memlore_engine::yjs_doc::build_entry_yjs;
use tauri::test::MockRuntime;
use tauri::Manager;
use zeroize::Zeroizing;

use self::mock_app::{guard_app_data_dir, mock_app, AppDataDirGuard};
use crate::commands::cloud::cloud_folder_connect;
use crate::commands::gdrive::GdriveConnectOutcome;
use crate::commands::keychain::DesktopVaultHooks;
use crate::commands::sync::{
    configured_cloud_provider, make_configured_provider, SYNC_GUARD_TEST_LOCK,
};
use crate::db;
use crate::sync::engine::{SyncEngine, SyncTrigger};
use crate::sync::CloudProvider;
use crate::utils::encryption::KdfParams;
use crate::{AppState, EncryptionKeyState, StartupMode};

const PASSWORD: &str = "old-password-12";
const ENTRY_TITLE: &str = "Before";
const ENTRY_TEXT: &str = "Written before the account command";

/// An unlocked desktop vault of the current shape, holding one entry and
/// connected to a folder cloud with its published keyring. The tests of the
/// account and of the recovery commands add what they need.
///
/// It holds [`SYNC_GUARD_TEST_LOCK`] for its whole life, because the connect,
/// the rotation and the recovery commands take the process-wide sync guard: a test must not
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
    async fn connected() -> Self {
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

        Self {
            app,
            _data_dir: data_dir,
            _cloud: cloud,
            db_path,
            phrase,
            entry_id,
            _sync_lock: sync_lock,
        }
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

    fn own_device_id(&self) -> String {
        db::get_or_create_device_id(&self.state().lock().unwrap()).unwrap()
    }

    fn cloud_file(&self, path: &str) -> PathBuf {
        let CloudProvider::Folder(folder) = self.provider() else {
            panic!("the vault is connected to a folder");
        };
        folder.root().join(path)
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
}

/// Compile-probe for the `rmcp` crate (Task 1.1). Server, tools, and
/// transports land in later tasks — this only asserts the crate links.
#[test]
fn rmcp_crate_is_linked() {
    let _ = std::any::type_name::<rmcp::RoleServer>();
}

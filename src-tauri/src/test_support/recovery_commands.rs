//! The two cloud recoveries, end to end: the desktop's own commands on a vault
//! on disk with a folder cloud, and a second device that reads the result as a
//! normal sync and `resolve_media` do.
//!
//! Master, database key and the two content keys all differ here. With one key
//! for everything, a recovery that uses the wrong one looks right.
//!
//! [`Vault::open_strictly`] opens a cloud file with the key of a normal sync
//! only. The readers of the engine also open what older builds wrote, so that
//! they can read a file proves nothing about its key.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use memlore_engine::ops::entries::{create_entry_impl, save_entry_content_impl};
use memlore_engine::ops::media::validate_cloud_path;
use memlore_engine::vault::password::change_password;
use memlore_engine::yjs_doc::build_entry_yjs;
use rusqlite::Connection;
use tauri::Manager;
use zeroize::Zeroizing;

use super::{Vault, ENTRY_TITLE, PASSWORD};
use crate::commands::crypto::rotate_master_key;
use crate::commands::gdrive::{
    gdrive_begin_cloud_authoritative_staging, gdrive_cancel_sync_recovery,
    gdrive_commit_cloud_authoritative_restore, gdrive_finalize_local_authoritative_recovery,
    gdrive_materialize_cloud_authoritative_staging, gdrive_preflight_local_authoritative_recovery,
    gdrive_rebuild_cloud_from_local, gdrive_resume_sync_recovery, get_sync_recovery_status,
    load_rebuild_keyring_material, SyncRecoveryStatus, SESSION_STAND_IN,
};
use crate::commands::keychain::DesktopVaultHooks;
use crate::commands::sync::make_configured_provider;
use crate::db;
use crate::sync::engine::SyncEngine;
use crate::sync::gdrive_provider::GDriveSession;
use crate::sync::media_cache::clear_all_cache;
use crate::sync::media_sync::{fetch_media, fetch_media_thumbnail};
use crate::sync::provider::{SyncError, SyncProvider};
use crate::sync::recovery::{
    local_authoritative_rebuild, open_cloud_authoritative_staging_db,
    LocalAuthoritativePreflightResult, LocalAuthoritativeRebuildOpts,
};
use crate::sync::CloudProvider;
use crate::utils::encryption::decrypt_data;
use crate::{AppState, EncryptionKeyState, GDriveSessionState};

const PHOTO: &[u8] = b"the original of a photo, long enough to be cut in half";
const THUMBNAIL: &[u8] = b"its thumbnail";

/// An entry with one attached photo and its thumbnail, as an attach leaves it.
fn add_photo(conn: &Connection, media_dir: &Path, photo: &[u8]) -> (String, String) {
    let journal = match db::list_journals(conn, None).unwrap().first() {
        Some(journal) => journal.id.clone(),
        None => db::create_journal(conn, "Journal", None).unwrap().id,
    };
    let entry =
        create_entry_impl(conn, &journal, Some("Photo"), None, None, 1_700_000_000).unwrap();
    let (yjs, text, preview) = build_entry_yjs(&["A day with a photo"], &[]);
    save_entry_content_impl(conn, &entry.id, &yjs, &text, &preview).unwrap();

    std::fs::create_dir_all(media_dir).unwrap();
    let original = media_dir.join(format!("{}.jpg", entry.id));
    std::fs::write(&original, photo).unwrap();
    let media = db::create_media(
        conn,
        db::CreateMediaParams {
            entry_id: &entry.id,
            file_name: "holiday.jpg",
            file_type: "image/jpeg",
            storage_path: original.to_str().unwrap(),
            file_size: Some(photo.len() as i64),
            sort_order: 0,
            insertion_mode: "attached",
            exif_date: None,
            exif_latitude: None,
            exif_longitude: None,
            width: None,
            height: None,
        },
    )
    .unwrap();
    let thumbnail = media_dir.join(format!("{}.thumb.jpg", media.id));
    std::fs::write(&thumbnail, THUMBNAIL).unwrap();
    db::update_media_thumbnail_path(conn, &media.id, thumbnail.to_str()).unwrap();
    (entry.id, media.id)
}

fn media_row(conn: &Connection, media_id: &str) -> db::Media {
    db::get_media(conn, media_id).unwrap().expect("a media row")
}

impl Vault {
    /// A vault with two content-key epochs.
    async fn with_two_epochs() -> Self {
        let vault = Self::connected().await;
        vault.rotate().await;
        vault
    }

    /// A second content key, and every key of the vault another one.
    async fn rotate(&self) {
        rotate_master_key(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            PASSWORD.to_string(),
            self.phrase.clone(),
        )
        .await
        .unwrap();
        let list = self.key_state().content_key_list().unwrap();
        let mut keys: Vec<[u8; 32]> = list.keys.values().map(|key| **key).collect();
        keys.extend([*list.db_key, *list.master]);
        keys.sort();
        keys.dedup();
        assert!(list.keys.len() == 2 && keys.len() == 4, "keys must differ");
    }

    fn add_photo(&self, photo: &[u8]) -> (String, String) {
        let media_dir = self._data_dir.0.join("media");
        add_photo(&self.state().lock().unwrap(), &media_dir, photo)
    }

    async fn sync(&self) {
        self.sync_device(&self.state(), &self.key_state()).await;
    }

    fn media(&self, media_id: &str) -> db::Media {
        media_row(&self.state().lock().unwrap(), media_id)
    }

    fn original(&self, media_id: &str) -> Option<Vec<u8>> {
        std::fs::read(self.media(media_id).storage_path).ok()
    }

    /// "Clear cache" took the originals: they are only in the cloud now.
    fn evict(&self, media_ids: &[&str]) {
        clear_all_cache(&self.state().lock().unwrap()).unwrap();
        for media_id in media_ids {
            assert_eq!(self.media(media_id).storage_path, "");
        }
    }

    async fn preflight(&self) -> Result<LocalAuthoritativePreflightResult, String> {
        gdrive_preflight_local_authoritative_recovery(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
    }

    async fn rebuild(&self) -> Result<(), String> {
        gdrive_rebuild_cloud_from_local(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
        .map(|_| ())
    }

    async fn finalize(&self) -> Result<(), String> {
        gdrive_finalize_local_authoritative_recovery(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
        .map(|_| ())
    }

    /// What the dialog does when it is closed.
    fn cancel(&self) -> Result<SyncRecoveryStatus, String> {
        gdrive_cancel_sync_recovery(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
        )
    }

    /// One click on "Resume".
    async fn resume_recovery(&self) -> Result<SyncRecoveryStatus, String> {
        gdrive_resume_sync_recovery(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
    }

    /// "Resume", until the recovery is done.
    async fn resume_to_the_end(&self) {
        while self.resume_recovery().await.unwrap().is_active {}
    }

    fn active_job(&self) -> Option<db::SyncRecoveryJobRow> {
        db::find_active_sync_recovery_job(&self.state().lock().unwrap()).unwrap()
    }

    /// What another device does to the control file of the cloud.
    fn edit_control(&self, edit: impl FnOnce(&mut serde_json::Value)) {
        let file = self.cloud_file(".meta/control.json");
        let mut control = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        edit(&mut control);
        std::fs::write(&file, serde_json::to_vec(&control).unwrap()).unwrap();
    }

    /// A restore that replaced this device and then could not sync: for that
    /// moment the cloud is at a generation this device does not know.
    async fn restore_without_the_last_sync(&self) {
        self.stage_the_restore().await.unwrap();
        self.edit_control(|control| control["recovery_generation"] = 2.into());
        self.commit_the_restore().await.unwrap_err();
        self.edit_control(|control| control["recovery_generation"] = 1.into());
        let job = self.active_job().unwrap();
        assert_eq!((&*job.phase, &*job.status), ("finalize", "failed"));
    }

    /// The app is closed, `change` happens to its files, and it opens the vault
    /// again.
    fn restart_after(&self, change: impl FnOnce(&Path)) {
        let closed = Connection::open_in_memory().unwrap();
        self.state().set_connection(closed).unwrap();
        change(&self.db_path);
        let conn = self
            .key_state()
            .with_db_key(|key| open_cloud_authoritative_staging_db(&self.db_path, key))
            .unwrap();
        self.state().set_connection(conn).unwrap();
    }

    /// The counts of the active job, as a build up to v0.3.0 wrote them after it
    /// had looked in the wrong folder of the cloud.
    fn say_the_restore_found_nothing(&self) {
        let job = self.active_job().unwrap();
        let mut counts: serde_json::Value = serde_json::from_str(&job.verified_counts).unwrap();
        counts.as_object_mut().unwrap().remove("cloud_devices");
        for channel in counts["channels"].as_array_mut().unwrap() {
            channel["records"] = 0.into();
        }
        self.state()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_recovery_jobs SET verified_counts = ?1 WHERE id = ?2",
                rusqlite::params![counts.to_string(), job.id],
            )
            .unwrap();
    }

    fn media_dir(&self) -> PathBuf {
        self._data_dir.0.join("media")
    }

    /// This device never had the thumbnail of a photo from elsewhere.
    fn forget_thumbnail(&self, media_id: &str) {
        std::fs::remove_file(self.media(media_id).thumbnail_path.unwrap()).unwrap();
        db::update_media_thumbnail_path(&self.state().lock().unwrap(), media_id, None).unwrap();
    }

    /// Where the folder cloud keeps the files of all generations.
    fn cloud_generations(&self) -> PathBuf {
        self.cloud_file("generations")
    }

    /// "Replace the cloud from this device", without an interruption.
    async fn replace_the_cloud(&self) {
        self.preflight().await.unwrap();
        self.rebuild().await.unwrap();
        self.finalize().await.unwrap();
    }

    /// "Replace this device from the cloud", without an interruption.
    async fn replace_this_device(&self) -> Result<(), String> {
        self.stage_the_restore().await?;
        self.commit_the_restore().await
    }

    async fn stage_the_restore(&self) -> Result<(), String> {
        gdrive_begin_cloud_authoritative_staging(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await?;
        gdrive_materialize_cloud_authoritative_staging(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
        .map(|_| ())
    }

    async fn commit_the_restore(&self) -> Result<(), String> {
        gdrive_commit_cloud_authoritative_restore(
            self.app.handle().clone(),
            self.app.state(),
            self.app.state(),
            self.app.state(),
        )
        .await
        .map(|_| ())
    }

    /// The commands reach the cloud through a Drive session in memory from now
    /// on, as they do after a sign-in to Google. The folder stands in for Drive.
    fn use_a_drive_session(&self) {
        SESSION_STAND_IN.set(Some(self.cloud_file("")));
        self.app.state::<GDriveSessionState>().set(GDriveSession {
            access_token: String::new(),
            expires_at: std::time::Instant::now(),
            refresh_token: Zeroizing::new(String::new()),
            client_id: String::new(),
            client_secret: None,
        });
    }

    /// This device has not seen the last rebuild of the cloud yet.
    fn fall_one_generation_behind(&self) {
        let state = self.state();
        let conn = state.lock().unwrap();
        assert_eq!(db::get_sync_recovery_generation(&conn).unwrap(), 1);
        conn.execute(
            "DELETE FROM settings WHERE key = ?1",
            [db::SYNC_RECOVERY_GENERATION_KEY],
        )
        .unwrap();
        assert_eq!(db::get_sync_recovery_generation(&conn).unwrap(), 0);
    }

    /// This device joined after an earlier rebuild of the cloud, and has not seen
    /// the last one.
    fn remember_generation(&self, generation: u64) {
        let state = self.state();
        let conn = state.lock().unwrap();
        assert!(db::get_sync_recovery_generation(&conn).unwrap() > generation);
        db::set_setting(
            &conn,
            db::SYNC_RECOVERY_GENERATION_KEY,
            &generation.to_string(),
        )
        .unwrap();
    }

    fn generation(&self) -> u64 {
        db::get_sync_recovery_generation(&self.state().lock().unwrap()).unwrap()
    }

    /// The staging folder of the active job.
    fn staging(&self) -> PathBuf {
        PathBuf::from(self.active_job().unwrap().staging_path.unwrap())
    }

    /// Change the staged database by hand.
    fn edit_staged(&self, sql: &str) {
        let staged = self
            .key_state()
            .with_db_key(|key| {
                open_cloud_authoritative_staging_db(&self.staging().join("staging.db"), key)
            })
            .unwrap();
        staged.execute_batch(sql).unwrap();
    }

    /// The active job says `phase`, as after a stop there.
    fn stop_at_phase(&self, phase: &str) {
        let sql = "UPDATE sync_recovery_jobs SET phase = ?1 WHERE status != 'completed'";
        let changed = self.state().lock().unwrap().execute(sql, [phase]);
        assert_eq!(changed.unwrap(), 1);
    }

    /// The name of the old database during a swap.
    fn rollback_db(&self) -> PathBuf {
        self.db_path.with_extension("db.cloud-restore-rollback")
    }

    /// What lies beside the database under a name that starts with `prefix`.
    fn beside_the_vault(&self, prefix: &str) -> Vec<PathBuf> {
        let files = std::fs::read_dir(&self._data_dir.0).unwrap();
        let mut found: Vec<PathBuf> = files
            .map(|file| file.unwrap().path())
            .filter(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with(prefix)
            })
            .collect();
        found.sort();
        found
    }

    /// A restore that stopped after so many steps of its swap. A folder in the
    /// way of the second name of the old database stops it at the first; the
    /// steps after that one are made by hand, with the vault closed.
    async fn stop_in_the_swap(&self, steps: usize) {
        self.stage_the_restore().await.unwrap();
        let previous = self.rollback_db();
        std::fs::create_dir_all(previous.join("in the way")).unwrap();

        self.commit_the_restore().await.unwrap_err();

        let job = self.active_job().unwrap();
        assert_eq!((&*job.operation, &*job.phase), ("cloud_to_local", "commit"));
        let staged = self.staging().join("staging.db");
        std::fs::remove_dir_all(&previous).unwrap();
        self.restart_after(|db_path| {
            if steps > 0 {
                std::fs::hard_link(db_path, &previous).unwrap();
            }
            if steps > 1 {
                std::fs::rename(staged, db_path).unwrap();
            }
        });
    }

    /// Of the photo only `staged` is left, in the staging folder and under the
    /// name that a build up to v0.3.0 gave also to half a download.
    fn lose_the_original(&self, media_id: &str, staged: &[u8], cloud_path: Option<&str>) {
        let folder = self.staging().join("media");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(media_id), staged).unwrap();
        std::fs::remove_file(self.media(media_id).storage_path).unwrap();
        let sql = "UPDATE media SET storage_path = '', file_size = NULL, cloud_path = ?1";
        let changed = self.state().lock().unwrap().execute(sql, [cloud_path]);
        assert_eq!(changed.unwrap(), 1);
    }

    fn change_password(&self, new_password: &str) {
        change_password(
            &self.db_path,
            &self.state(),
            &self.key_state(),
            &PASSWORD.to_string().into(),
            &new_password.to_string().into(),
            &DesktopVaultHooks,
        )
        .unwrap();
    }

    fn password_fits(&self, password: &str) -> bool {
        db::verify_password_hash(&self.state().lock().unwrap(), password).unwrap()
    }

    fn titles(&self) -> Vec<String> {
        let state = self.state();
        let conn = state.lock().unwrap();
        let mut statement = conn
            .prepare("SELECT title FROM entries WHERE is_deleted = 0 ORDER BY title")
            .unwrap();
        let titles = statement.query_map([], |row| row.get(0)).unwrap();
        titles.map(Result::unwrap).collect()
    }

    /// A photo that another device of the vault wrote and synced.
    async fn photo_of_a_peer(&self) -> (String, String) {
        let peer = SecondDevice::of(self);
        let photo = {
            let conn = peer.state.lock().unwrap();
            add_photo(&conn, peer.dir.path(), PHOTO)
        };
        self.sync_device(&peer.state, &peer.keys).await;
        photo
    }

    fn assert_restored(&self, media_id: &str) {
        assert_eq!(self.titles(), [ENTRY_TITLE, "Photo"]);
        assert!(self.original(media_id).as_deref() == Some(PHOTO));
        let thumbnail = self.media(media_id).thumbnail_path.expect("a thumbnail");
        assert!(std::fs::read(thumbnail).unwrap() == THUMBNAIL);
    }

    /// The engine's rebuild of the active job, with a state of the caller's
    /// choice for the media and its own way to wipe the cloud.
    async fn rebuild_with<F, Fut>(
        &self,
        media_keys: &EncryptionKeyState,
        wipe: F,
    ) -> Result<(), String>
    where
        F: FnOnce(Arc<CloudProvider>) -> Fut,
        Fut: std::future::Future<Output = Result<(), SyncError>>,
    {
        let provider = Arc::new(self.provider());
        let wiped = provider.clone();
        let keys = self.key_state().content_key_list()?;
        let sync_key = self.key_state().with_sync_key(|key| Ok(*key))?;
        let (job_id, device_id, keyring) = {
            let state = self.state();
            let conn = state.lock()?;
            let job = db::find_active_sync_recovery_job(&conn).unwrap().unwrap();
            let device_id = db::get_or_create_device_id(&conn).unwrap();
            let keyring = load_rebuild_keyring_material(&conn, &device_id, &keys)?;
            (job.id, device_id, keyring)
        };
        local_authoritative_rebuild(
            &*self.state(),
            provider.clone(),
            provider.as_ref(),
            &device_id,
            &sync_key,
            media_keys,
            LocalAuthoritativeRebuildOpts {
                job_id,
                keyring: Some(keyring),
                media_dir: self._data_dir.0.join("media"),
            },
            move || wipe(wiped),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// A media file of the cloud, opened with the key every sync uses and
    /// without a second try.
    async fn open_strictly(&self, cloud_path: &str) -> Result<Vec<u8>, String> {
        let sealed = self.provider().read_file(cloud_path).await.unwrap();
        let keys = self.key_state().content_key_list().unwrap();
        memlore_core::envelope::open_media(&keys, &sealed).map_err(|e| e.to_string())
    }

    /// The photo and its thumbnail are in this device's cloud folder, under the
    /// right key.
    async fn assert_cloud_has_the_photo(&self, media_id: &str, photo: &[u8]) {
        let path = format!("{}/media/{media_id}", self.own_device_id());
        let original = self.open_strictly(&path).await;
        assert!(original.as_deref() == Ok(photo), "{original:?}");
        let thumbnail = self.open_strictly(&format!("{path}.thumb")).await;
        assert!(thumbnail.as_deref() == Ok(THUMBNAIL), "{thumbnail:?}");
    }
}

/// A second device of the vault: the same content keys, a database of its own.
struct SecondDevice {
    state: AppState,
    keys: EncryptionKeyState,
    dir: tempfile::TempDir,
}

impl SecondDevice {
    fn of(vault: &Vault) -> Self {
        let conn = Connection::open_in_memory().unwrap();
        db::schema::migrate(&conn).unwrap();
        // What a device takes over from the cloud before it pulls.
        let generation = db::get_sync_recovery_generation(&vault.state().lock().unwrap()).unwrap();
        if generation > 0 {
            db::set_sync_recovery_generation(&conn, generation).unwrap();
        }
        let list = vault.key_state().content_key_list().unwrap();
        let keys = EncryptionKeyState::new();
        keys.set_content_state(
            list.keys.clone(),
            list.latest,
            Zeroizing::new([0xD2; 32]),
            list.master.clone(),
        )
        .unwrap();
        Self {
            state: AppState::new(conn),
            keys,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// The entry, the photo and the thumbnail, as a pull and then a look at
    /// the photo bring them.
    async fn assert_opens(&self, vault: &Vault, entry_id: &str, media_id: &str, photo: &[u8]) {
        let provider = make_configured_provider(&vault.state().lock().unwrap())
            .unwrap()
            .unwrap();
        let device_id = db::get_or_create_device_id(&self.state.lock().unwrap()).unwrap();
        let key = self.keys.with_sync_key(|key| Ok(*key)).unwrap();
        let snapshot = self.keys.snapshot_for_engine().unwrap();
        let stats = SyncEngine::new(provider.clone(), device_id)
            .pull_remote(&self.state, &key, &snapshot)
            .await
            .unwrap();
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);

        let media = {
            let conn = self.state.lock().unwrap();
            let entry = db::get_entry(&conn, entry_id).unwrap();
            assert!(entry.is_some(), "the second device has no entry");
            media_row(&conn, media_id)
        };
        let owner = validate_cloud_path(media.cloud_path.as_deref().unwrap(), media_id).unwrap();
        let file = self.dir.path().join(media_id);
        let provider = provider.as_ref();
        fetch_media(provider, &snapshot, media_id, owner, &file)
            .await
            .expect("the second device opens the photo");
        assert!(std::fs::read(&file).unwrap() == photo);
        fetch_media_thumbnail(provider, &snapshot, media_id, owner, &file)
            .await
            .expect("the second device opens the thumbnail");
        assert!(std::fs::read(&file).unwrap() == THUMBNAIL);
    }
}

fn zip_member(zip: &Path, name: &str) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
    let mut bytes = Vec::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

#[tokio::test]
async fn replace_the_cloud_lets_another_device_open_the_photo() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);

    vault.replace_the_cloud().await;

    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
    vault.assert_cloud_has_the_photo(&photo, PHOTO).await;
}

/// The materialize step blocks in place, which needs more than one thread.
#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_restores_entries_and_photos() {
    let vault = Vault::with_two_epochs().await;
    vault.sync().await;
    let (_, photo) = vault.photo_of_a_peer().await;

    vault.replace_this_device().await.unwrap();

    vault.assert_restored(&photo);
}

/// The files of the cloud are in the folder of its own generation, not in the
/// one of this device.
#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_reads_a_cloud_that_is_one_rebuild_ahead() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.fall_one_generation_behind();

    let restored = vault.replace_this_device().await;

    vault.assert_restored(&photo);
    restored.unwrap();
}

/// The generation is a setting of this device, and those come along. Its old one
/// must not: the restored vault is at the generation of the cloud.
#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_works_on_a_device_that_knows_an_older_rebuild() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    vault.replace_the_cloud().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.remember_generation(1);

    vault.replace_this_device().await.unwrap();

    vault.assert_restored(&photo);
    assert_eq!(vault.generation(), 2);
    assert!(vault.active_job().is_none());
    vault.sync().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_reads_a_rebuilt_cloud_through_a_drive_session() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.use_a_drive_session();

    let restored = vault.replace_this_device().await;

    vault.assert_restored(&photo);
    restored.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_refuses_a_cloud_without_any_device() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    std::fs::remove_dir_all(vault.cloud_generations()).unwrap();
    let (_, photo) = vault.add_photo(PHOTO);

    let restored = vault.replace_this_device().await;

    vault.assert_restored(&photo);
    let refused = restored.unwrap_err();
    assert!(refused.contains("no data of any device"), "{refused}");
    vault.cancel().unwrap();
}

#[tokio::test]
async fn replace_the_cloud_accepts_photos_that_are_only_in_the_cloud() {
    let vault = Vault::connected().await;
    let (_, older) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.rotate().await;
    let (_, newer) = vault.add_photo(b"sealed under the second content key");
    vault.sync().await;
    vault.evict(&[&older, &newer]);

    let backup = vault.preflight().await.unwrap().backup_path;

    assert!(zip_member(&backup, &format!("media/{older}.jpg")) == PHOTO);
    zip_member(&backup, &format!("media/{newer}.jpg"));
    // The backup holds the whole journal: a key of zeros would leave it open.
    let snapshot = zip_member(&backup, "full_snapshot.json.enc");
    assert!(decrypt_data(&[0; 32], &snapshot).is_err(), "a key of zeros");
    let opened = vault
        .key_state()
        .with_db_key(|key| decrypt_data(key, &snapshot));
    assert!(opened.is_ok(), "not the key of this device's database");
}

/// A file that a build up to v0.3.0 left in the staging folder is whole or not,
/// and only the recorded size can tell. It can be the last copy.
#[tokio::test]
async fn cancel_puts_aside_a_photo_whose_size_is_not_on_record() {
    for (size, kept) in [(None, true), (Some(0), true), (Some(1_000), false)] {
        let vault = Vault::with_two_epochs().await;
        let (_, photo) = vault.add_photo(PHOTO);
        vault.sync().await;
        vault.evict(&[&photo]);
        vault.preflight().await.unwrap();
        let staging = PathBuf::from(vault.active_job().unwrap().staging_path.unwrap());
        std::fs::remove_dir_all(&staging).unwrap();
        std::fs::create_dir_all(staging.join("media")).unwrap();
        std::fs::write(staging.join("media").join(&photo), PHOTO).unwrap();
        vault
            .state()
            .lock()
            .unwrap()
            .execute("UPDATE media SET file_size = ?1", [size])
            .unwrap();

        let cancelled = vault.cancel().unwrap();

        assert!(!staging.exists());
        let folder = vault._data_dir.0.join("media.recovered");
        let named = cancelled.kept_media_path.map(PathBuf::from);
        assert_eq!(named, kept.then(|| folder.clone()), "size {size:?}");
        let file = std::fs::read(folder.join(format!("{photo}.jpg"))).ok();
        assert!(file.as_deref() == kept.then_some(PHOTO), "size {size:?}");
    }
}

/// Older builds uploaded media under the wrong key, and their preflight could
/// read exactly those files.
#[tokio::test]
async fn replace_the_cloud_works_again_after_an_older_build_did_it() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    vault.preflight().await.unwrap();
    vault
        .rebuild_with(&vault.key_state(), |cloud| async move {
            cloud.clear_cloud_preserving_control().await
        })
        .await
        .unwrap();
    vault.finalize().await.unwrap();
    vault.evict(&[&photo]);

    let backup = vault.preflight().await.unwrap().backup_path;

    assert!(zip_member(&backup, &format!("media/{photo}.jpg")) == PHOTO);
}

#[tokio::test]
async fn a_wipe_that_stops_halfway_keeps_photos_that_were_only_in_the_cloud() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.evict(&[&photo]);
    vault.forget_thumbnail(&photo);
    vault.preflight().await.unwrap();
    let engine_keys = vault.key_state().snapshot_for_engine().unwrap();

    let stopped = vault
        .rebuild_with(&engine_keys, |_| async {
            std::fs::remove_dir_all(vault.cloud_generations()).unwrap();
            Err(SyncError::Io("the disk went away".to_string()))
        })
        .await;
    assert!(stopped.unwrap_err().contains("the disk went away"));
    let cancelled = vault.cancel();

    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "lost");
    assert!(cancelled.is_err(), "half of the cloud is gone");
    vault.resume_to_the_end().await;
    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

/// After a rebuild by a build up to v0.3.0 the rows point into its staging
/// folder.
#[tokio::test]
async fn opening_and_closing_the_dialog_keeps_originals_of_an_earlier_rebuild() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    let staging = vault
        ._data_dir
        .0
        .join("sync_recovery/local_to_cloud/staging/media");
    std::fs::create_dir_all(&staging).unwrap();
    let staged = staging.join(&photo);
    std::fs::rename(vault.media(&photo).storage_path, &staged).unwrap();
    db::update_media_storage_path(
        &vault.state().lock().unwrap(),
        &photo,
        staged.to_str().unwrap(),
    )
    .unwrap();

    let opened = vault.preflight().await;
    let closed = vault.cancel();

    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "lost");
    opened.unwrap();
    closed.unwrap();
}

/// A download that broke off in the media folder has the name of the original.
#[tokio::test]
async fn half_a_file_in_the_media_folder_is_not_taken_for_the_original() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.evict(&[&photo]);
    let half = vault._data_dir.0.join("media").join(format!("{photo}.jpg"));
    std::fs::write(&half, &PHOTO[..PHOTO.len() / 2]).unwrap();

    vault.replace_the_cloud().await;

    assert!(vault.original(&photo).as_deref() == Some(PHOTO));
    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

/// A rebuild that wiped the cloud, uploaded the photo `first` and stopped at
/// `second`.
async fn stop_after_the_first_photo(vault: &Vault, first: &str, second: &str) {
    vault.preflight().await.unwrap();
    let engine_keys = vault.key_state().snapshot_for_engine().unwrap();
    let stopped = vault
        .rebuild_with(&engine_keys, |cloud| async move {
            cloud.clear_cloud_preserving_control().await?;
            // A folder in the place of the second photo: its upload fails.
            let generation =
                db::get_sync_recovery_generation(&vault.state().lock().unwrap()).unwrap();
            let blocked = vault
                .cloud_generations()
                .join(format!("g-{generation}"))
                .join(format!("{}/media/{second}", vault.own_device_id()));
            std::fs::create_dir_all(blocked).unwrap();
            Ok(())
        })
        .await;
    assert!(stopped.unwrap_err().contains("upload"));
    assert_eq!(vault.media(first).upload_status, "uploaded");
}

#[tokio::test]
async fn clear_cache_during_an_unfinished_rebuild_keeps_everything() {
    let vault = Vault::with_two_epochs().await;
    let first = vault.add_photo(PHOTO);
    let second = vault.add_photo(b"another photo");
    stop_after_the_first_photo(&vault, &first.1, &second.1).await;

    clear_all_cache(&vault.state().lock().unwrap()).unwrap();

    assert!(vault.original(&first.1).as_deref() == Some(PHOTO), "lost");
    vault.resume_to_the_end().await;
    let other = SecondDevice::of(&vault);
    other.assert_opens(&vault, &first.0, &first.1, PHOTO).await;
    other
        .assert_opens(&vault, &second.0, &second.1, b"another photo")
        .await;
}

// ── The ways out of a restore that stopped after it replaced the vault ───────

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_could_not_sync_at_its_end_can_be_finished() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.restore_without_the_last_sync().await;

    vault.resume_to_the_end().await;

    vault.assert_restored(&photo);
    assert!(!vault.rollback_db().exists());
    vault.sync().await;
}

/// The app dies at each step of the swap.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_can_stop_at_every_step_of_the_swap() {
    for steps in 0..=2 {
        let vault = Vault::with_two_epochs().await;
        vault.replace_the_cloud().await;
        let (_, photo) = vault.photo_of_a_peer().await;
        let (_, replaced) = vault.add_photo(b"only in the journal that goes");
        let replaced = PathBuf::from(vault.media(&replaced).storage_path);

        vault.stop_in_the_swap(steps).await;
        assert!(replaced.is_file(), "the old journal lost its photo");
        vault.resume_to_the_end().await;

        vault.assert_restored(&photo);
        let left = vault.beside_the_vault("memlore.db.cloud-restore");
        assert!(left.is_empty(), "{left:?}");
        assert!(!replaced.exists(), "left behind by the old journal");
        vault.sync().await;
    }
}

/// Before the old database has its second name, cancel leaves the old journal as
/// it was. From then on it is refused, and "Resume" goes on.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_after_a_stop_never_leaves_half_a_journal() {
    for steps in [None, Some(0), Some(1), Some(2)] {
        let vault = Vault::with_two_epochs().await;
        vault.replace_the_cloud().await;
        let (_, photo) = vault.photo_of_a_peer().await;
        let (_, old) = vault.add_photo(b"only in the old journal");
        match steps {
            None => vault.stage_the_restore().await.unwrap(),
            Some(steps) => vault.stop_in_the_swap(steps).await,
        }

        let cancelled = vault.cancel();

        if steps.is_none_or(|steps| steps == 0) {
            cancelled.unwrap();
            assert!(vault.active_job().is_none());
            assert!(vault.media(&old).storage_path.ends_with(".jpg"));
            let kept = vault.original(&old);
            assert!(kept.as_deref() == Some(b"only in the old journal"), "lost");
            vault.sync().await;
        } else {
            let refused = cancelled.map(|_| ()).unwrap_err();
            assert!(refused.contains("cancel is not safe"), "{refused}");
            vault.resume_to_the_end().await;
            vault.assert_restored(&photo);
        }
    }
}

/// Once without a database that opens, once without a setting of this device.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_journal_that_cannot_be_used_gives_the_old_one_back() {
    for broken in [
        "CREATE TRIGGER broken BEFORE INSERT ON user_persona
         WHEN EXISTS (SELECT 1 FROM sync_recovery_jobs)
         BEGIN SELECT RAISE(ABORT, 'it does not open'); END;",
        "CREATE TRIGGER broken AFTER INSERT ON sync_recovery_jobs
         BEGIN DELETE FROM settings WHERE key = 'device_id'; END;",
    ] {
        let vault = Vault::with_two_epochs().await;
        vault.replace_the_cloud().await;
        let (_, photo) = vault.photo_of_a_peer().await;
        vault.stage_the_restore().await.unwrap();
        vault.edit_staged(broken);

        let failed = vault.commit_the_restore().await.unwrap_err();

        assert!(failed.contains("rolled back"), "{failed}");
        assert_eq!(vault.titles(), [ENTRY_TITLE]);
        assert!(vault.active_job().is_none(), "no way out: {failed}");
        vault.sync().await;
        vault.replace_this_device().await.unwrap();
        vault.assert_restored(&photo);
    }
}

/// Builds up to v0.3.0 went back to the old journal and left the job open, with
/// nothing that it could go on with.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_an_older_build_took_back_can_be_cancelled() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    vault.stage_the_restore().await.unwrap();
    vault.stop_at_phase("commit");
    std::fs::remove_file(vault.staging().join("staging.db")).unwrap();

    let shown = get_sync_recovery_status(vault.state()).unwrap().unwrap();
    let cancelled = vault.cancel();

    assert!(shown.can_cancel_safely && !shown.can_resume);
    assert!(!cancelled.unwrap().undoes_restore);
    assert!(vault.active_job().is_none());
    assert_eq!(vault.titles(), [ENTRY_TITLE]);
    vault.sync().await;
}

/// A build up to v0.3.0 died in its swap and then made a blank vault: the journal
/// is only in the file for the way back, and its photos may be in the media
/// folder, where no row names them.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_keeps_the_journal_that_an_earlier_one_left_aside() {
    let vault = Vault::with_two_epochs().await;
    vault.sync().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    let media_of_the_old_one = vault._data_dir.0.join("media.cloud-restore-rollback");
    std::fs::create_dir_all(&media_of_the_old_one).unwrap();
    std::fs::create_dir_all(vault.media_dir()).unwrap();
    std::fs::write(vault.rollback_db(), b"the journal").unwrap();
    std::fs::write(media_of_the_old_one.join("old.jpg"), b"its photo").unwrap();
    std::fs::write(vault.media_dir().join("old-2.jpg"), b"another one").unwrap();

    vault.replace_this_device().await.unwrap();

    vault.assert_restored(&photo);
    let databases = vault.beside_the_vault("memlore.db.cloud-restore-rollback");
    let media = vault.beside_the_vault("media.cloud-restore-rollback");
    assert_eq!((databases.len(), media.len()), (1, 1), "{databases:?}");
    for kept in databases.iter().chain(&media) {
        let name = kept.to_str().unwrap();
        assert!(name.contains("cloud-restore-rollback.kept-"), "{name}");
    }
    assert!(std::fs::read(&databases[0]).unwrap() == b"the journal");
    assert!(std::fs::read(media[0].join("old.jpg")).unwrap() == b"its photo");
    assert!(std::fs::read(vault.media_dir().join("old-2.jpg")).is_ok());
}

/// The staged journal is the only thing such a job can go on with.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_is_ready_is_never_begun_again() {
    for phase in ["verify", "commit"] {
        let vault = Vault::with_two_epochs().await;
        vault.sync().await;
        let (_, photo) = vault.photo_of_a_peer().await;
        vault.stage_the_restore().await.unwrap();
        vault.stop_at_phase(phase);
        let staged = vault.staging().join("staging.db");
        let before = std::fs::read(&staged).unwrap();

        let begun = gdrive_begin_cloud_authoritative_staging(
            vault.app.handle().clone(),
            vault.app.state(),
            vault.app.state(),
            vault.app.state(),
        )
        .await;

        let refused = begun.map(|_| ()).unwrap_err();
        assert!(
            refused.contains(&format!("from phase {phase}")),
            "{refused}"
        );
        let after = std::fs::read(&staged).unwrap();
        assert!(after == before, "the staged journal changed at {phase}");
        vault.resume_to_the_end().await;
        vault.assert_restored(&photo);
    }
}

/// The password is a setting of this device. The copy made when the restore began
/// has the old one.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_keeps_a_password_that_was_changed_before_its_resume() {
    let vault = Vault::with_two_epochs().await;
    vault.sync().await;
    vault.stage_the_restore().await.unwrap();
    vault.change_password("new-password-34");

    vault.resume_to_the_end().await;

    assert!(vault.password_fits("new-password-34"));
    assert!(!vault.password_fits(PASSWORD));
}

/// A download that fails takes the staging folder with it, and the copy of the
/// settings in there. "Resume" begins the download again.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_whose_download_failed_can_be_resumed_to_its_end() {
    let vault = Vault::with_two_epochs().await;
    vault.sync().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.stage_the_restore().await.unwrap();
    vault.stop_at_phase("fenced");
    std::fs::remove_dir_all(vault.staging()).unwrap();

    vault.resume_to_the_end().await;

    vault.assert_restored(&photo);
    vault.sync().await;
}

/// Builds up to v0.3.0 moved the media after the database. One of them died in
/// between: the restored rows name files that are still in the staging folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_of_an_older_build_finds_its_media_at_the_end() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    let (_, photo) = vault.photo_of_a_peer().await;
    vault.stop_in_the_swap(2).await;
    std::fs::remove_dir_all(vault.media_dir()).unwrap();

    vault.resume_to_the_end().await;

    vault.assert_restored(&photo);
}

/// Until the last sync is done, the new journal is in use already.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_keeps_a_photo_that_was_added_before_its_end() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    vault.restore_without_the_last_sync().await;
    let (_, since) = vault.add_photo(PHOTO);

    vault.resume_to_the_end().await;

    assert!(vault.original(&since).as_deref() == Some(PHOTO), "lost");
}

/// Builds up to v0.3.0 could swap in an empty vault and stop there, with the
/// journal in the files for the way back and no button that used them.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_brings_the_journal_back_that_was_replaced_with_nothing() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    vault.replace_the_cloud().await;
    vault.restore_without_the_last_sync().await;
    vault
        .state()
        .lock()
        .unwrap()
        .execute_batch("DELETE FROM media; DELETE FROM entries; DELETE FROM journals;")
        .unwrap();
    vault.say_the_restore_found_nothing();
    let (_, since) = vault.add_photo(b"written in the empty vault");
    vault.change_password("new-password-34");

    let resumed = vault.resume_recovery().await;
    let cancelled = vault.cancel();

    assert_eq!(vault.titles(), [ENTRY_TITLE, "Photo"]);
    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "lost");
    assert!(resumed.is_err(), "the empty vault would go to the cloud");
    let backup = cancelled.unwrap().backup_path.expect("a backup");
    let kept = zip_member(Path::new(&backup), &format!("media/{since}.jpg"));
    assert!(kept == b"written in the empty vault");
    assert!(vault.active_job().is_none());
    let fits = vault.password_fits("new-password-34");
    assert!(fits, "the next unlock would fail");
    vault.sync().await;
}

/// The same job one step earlier: the app was updated before the swap.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_found_nothing_is_never_swapped_in() {
    let vault = Vault::with_two_epochs().await;
    vault.sync().await;
    vault.stage_the_restore().await.unwrap();
    vault.say_the_restore_found_nothing();

    let committed = vault.commit_the_restore().await;

    committed.unwrap_err();
    assert!(vault.resume_recovery().await.is_err());
    vault.cancel().unwrap();
    assert_eq!(vault.titles(), [ENTRY_TITLE]);
}

/// A job that was begun again after the swap has a new staging database: whether
/// the vault in use is the empty one cannot be told from the files.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_keeps_a_job_that_may_have_replaced_the_journal_with_nothing() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    vault.restore_without_the_last_sync().await;
    vault.say_the_restore_found_nothing();
    let job = vault.active_job().unwrap();
    let staging = PathBuf::from(job.staging_path.unwrap());
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("staging.db"), b"begun again").unwrap();
    vault
        .state()
        .lock()
        .unwrap()
        .execute_batch("UPDATE sync_recovery_jobs SET phase = 'commit' WHERE status = 'failed'")
        .unwrap();

    let cancelled = vault.cancel();

    let refused = cancelled.map(|_| ()).unwrap_err();
    assert!(refused.contains("recovery not cancelled"), "{refused}");
    assert!(vault.active_job().is_some(), "the empty vault would sync");
}

// ── A Drive session in memory, and a cloud that was rebuilt before ───────────

#[tokio::test]
async fn replace_the_cloud_finds_evicted_photos_through_a_drive_session() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    vault.replace_the_cloud().await;
    vault.evict(&[&photo]);
    vault.forget_thumbnail(&photo);
    vault.use_a_drive_session();

    vault.replace_the_cloud().await;

    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

/// Builds up to v0.3.0 let "Clear cache" take the originals that an unfinished
/// rebuild had uploaded.
#[tokio::test]
async fn an_unfinished_rebuild_fetches_evicted_photos_through_a_drive_session() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    let (_, other) = vault.add_photo(b"another photo");
    stop_after_the_first_photo(&vault, &photo, &other).await;
    std::fs::remove_file(vault.media(&photo).storage_path).unwrap();
    db::update_media_storage_path(&vault.state().lock().unwrap(), &photo, "").unwrap();
    vault.use_a_drive_session();

    vault.resume_to_the_end().await;

    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

// ── Cancel, and what is only in the staging folder ───────────────────────────

/// A build up to v0.3.0 could wipe half of the cloud in the phase `backup`. Its
/// error hides "Resume" there, so cancel is the only button.
#[tokio::test]
async fn cancel_keeps_the_last_copy_of_a_photo() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.evict(&[&photo]);
    let backup = vault.preflight().await.unwrap().backup_path;
    std::fs::remove_dir_all(vault.cloud_generations()).unwrap();
    let job = vault.active_job().unwrap();
    db::fail_sync_recovery_job(
        &vault.state().lock().unwrap(),
        job.id,
        "recovery generation mismatch: cloud=1, local=0",
    )
    .unwrap();

    let cancelled = vault.cancel().unwrap();

    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "lost");
    assert_eq!(cancelled.backup_path.as_deref(), backup.to_str());
}

#[tokio::test]
async fn cancel_deletes_nothing_when_a_photo_cannot_be_kept() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.evict(&[&photo]);
    vault.preflight().await.unwrap();
    std::fs::remove_dir_all(vault.cloud_generations()).unwrap();
    // A file in the place of the media folder: nothing can be written there.
    std::fs::remove_dir_all(vault.media_dir()).unwrap();
    std::fs::write(vault.media_dir(), b"").unwrap();

    let refused = vault.cancel();
    std::fs::remove_file(vault.media_dir()).unwrap();
    let cancelled = vault.cancel();

    let refused = refused.unwrap_err();
    assert!(refused.contains("nothing was deleted"), "{refused}");
    cancelled.unwrap();
    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "lost");
}

// ── The backup of a restore ──────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn replace_this_device_works_with_a_photo_that_is_only_in_the_cloud() {
    let vault = Vault::with_two_epochs().await;
    let (_, photo) = vault.add_photo(PHOTO);
    let (_, here) = vault.add_photo(b"still on this device");
    vault.sync().await;
    vault.evict(&[&photo]);
    std::fs::write(vault.media_dir().join("here.jpg"), b"still on this device").unwrap();
    db::update_media_storage_path(
        &vault.state().lock().unwrap(),
        &here,
        vault.media_dir().join("here.jpg").to_str().unwrap(),
    )
    .unwrap();

    vault.replace_this_device().await.unwrap();

    assert!(vault.original(&photo).as_deref() == Some(PHOTO));
    let job = db::find_latest_sync_recovery_job(&vault.state().lock().unwrap());
    let backup = PathBuf::from(job.unwrap().unwrap().backup_path.unwrap());
    zip_member(&backup, &format!("media/{here}.jpg"));
    let manifest: serde_json::Value =
        serde_json::from_slice(&zip_member(&backup, "manifest.json")).unwrap();
    assert_eq!(manifest["media_count"], 1);
    assert_eq!(manifest["media_only_in_cloud"], serde_json::json!([photo]));
}

// ── Leftovers of other recoveries ────────────────────────────────────────────

/// Builds up to v0.3.0 downloaded to the final name: a crash left half a file
/// that looks whole.
#[tokio::test]
async fn half_a_download_of_an_older_build_is_never_uploaded() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.evict(&[&photo]);
    vault.preflight().await.unwrap();
    let staging = PathBuf::from(vault.active_job().unwrap().staging_path.unwrap()).join("media");
    std::fs::remove_dir_all(&staging).unwrap();
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join(&photo), &PHOTO[..PHOTO.len() / 2]).unwrap();

    vault.rebuild().await.unwrap();
    vault.finalize().await.unwrap();

    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

/// A rebuild that wiped the cloud has no cancel, and here the only copy of a photo
/// is a file that may be half of one. It is taken only when the cloud says that it
/// has none: after another error the good one may still be there.
#[tokio::test]
async fn a_rebuild_takes_a_photo_of_unknown_size_when_the_cloud_has_none() {
    for (asks_the_cloud, lost) in [(true, true), (false, true), (true, false)] {
        let vault = Vault::with_two_epochs().await;
        let (entry, photo) = vault.add_photo(PHOTO);
        vault.preflight().await.unwrap();
        let engine_keys = vault.key_state().snapshot_for_engine().unwrap();
        vault
            .rebuild_with(&engine_keys, |cloud| async move {
                cloud.clear_cloud_preserving_control().await?;
                Err(SyncError::Io("the disk went away".to_string()))
            })
            .await
            .unwrap_err();
        let cloud_path = format!("{}/media/{photo}", vault.own_device_id());
        if !lost {
            // A folder in its place: the cloud gives an error, not "not found".
            let generation = format!("g-{}", vault.generation());
            let folder = vault.cloud_generations().join(generation).join(&cloud_path);
            std::fs::create_dir_all(folder).unwrap();
        }
        vault.lose_the_original(&photo, PHOTO, asks_the_cloud.then_some(&cloud_path));

        let rebuilt = gdrive_rebuild_cloud_from_local(
            vault.app.handle().clone(),
            vault.app.state(),
            vault.app.state(),
            vault.app.state(),
        )
        .await;

        let kept = vault._data_dir.0.join("media.recovered");
        let kept = std::fs::read(kept.join(format!("{photo}.jpg")));
        assert!(kept.unwrap() == PHOTO, "not in the folder any more");
        if !lost {
            let refused = rebuilt.map(|_| ()).unwrap_err();
            assert!(refused.contains("media original unreadable"), "{refused}");
            assert_eq!(vault.media(&photo).storage_path, "");
            continue;
        }
        assert_eq!(rebuilt.unwrap().media_of_unknown_size, [photo.clone()]);
        vault.finalize().await.unwrap();
        assert!(vault.original(&photo).as_deref() == Some(PHOTO));
        SecondDevice::of(&vault)
            .assert_opens(&vault, &entry, &photo, PHOTO)
            .await;
    }
}

/// The wipe had not begun when the app stopped, so the whole photo is still in the
/// cloud, in the folder of the generation before.
#[tokio::test]
async fn a_rebuild_finds_a_photo_that_its_wipe_did_not_reach() {
    let vault = Vault::with_two_epochs().await;
    let (entry, photo) = vault.add_photo(PHOTO);
    vault.sync().await;
    vault.preflight().await.unwrap();
    let engine_keys = vault.key_state().snapshot_for_engine().unwrap();
    vault
        .rebuild_with(&engine_keys, |_| async {
            Err(SyncError::Io("the disk went away".to_string()))
        })
        .await
        .unwrap_err();
    vault.lose_the_original(&photo, &PHOTO[..PHOTO.len() / 2], None);

    vault.resume_to_the_end().await;

    assert!(vault.original(&photo).as_deref() == Some(PHOTO), "half");
    SecondDevice::of(&vault)
        .assert_opens(&vault, &entry, &photo, PHOTO)
        .await;
}

/// It can never go on, and after the fence there is no cancel.
#[tokio::test]
async fn an_unfinished_rebuild_ends_when_another_device_finished_its_own() {
    let vault = Vault::with_two_epochs().await;
    vault.preflight().await.unwrap();
    let engine_keys = vault.key_state().snapshot_for_engine().unwrap();
    vault
        .rebuild_with(&engine_keys, |_| async {
            Err(SyncError::Io("the disk went away".to_string()))
        })
        .await
        .unwrap_err();
    vault.edit_control(|control| {
        control["recovery_lease"] = serde_json::Value::Null;
        control["recovery_generation"] = 2.into();
    });

    let resumed = vault.resume_recovery().await;

    let superseded = resumed.unwrap_err();
    assert!(superseded.contains("does not match job"), "{superseded}");
    assert!(vault.active_job().is_none());
}

/// The control file of the cloud went away and was made again: that is no other
/// recovery, and the job stays.
#[tokio::test]
async fn an_unfinished_rebuild_stays_when_the_cloud_lost_its_generation() {
    let vault = Vault::with_two_epochs().await;
    vault.replace_the_cloud().await;
    vault.preflight().await.unwrap();
    let engine_keys = vault.key_state().snapshot_for_engine().unwrap();
    vault
        .rebuild_with(&engine_keys, |_| async {
            Err(SyncError::Io("the disk went away".to_string()))
        })
        .await
        .unwrap_err();
    vault.edit_control(|control| {
        control["recovery_lease"] = serde_json::Value::Null;
        control["recovery_generation"] = 0.into();
    });

    let resumed = vault.resume_recovery().await;

    let failed = resumed.unwrap_err();
    assert!(failed.contains("job=2, cloud=0"), "{failed}");
    assert!(!failed.contains("does not match job"), "{failed}");
    assert!(vault.active_job().is_some());
}

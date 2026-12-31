//! iCloud Drive on mobile (M2b): the folder the user picked, behind the
//! [`FolderAccess`] Swift implements. Swift owns the picker, the
//! security-scoped bookmark, the scope and the placeholder prefetch; Rust
//! runs the engine's plain-I/O `LocalSyncProvider` (kind `icloud`) on the
//! path `prepare` hands out, exactly what the desktop does in the same
//! folder.
//!
//! Before every use of an iCloud folder (connect, each sync, the joins with
//! the phrase) `prepare` runs first (`prepare_connect` for the connect),
//! never under the DB lock and never on an async runtime thread. The folder is never created here: a root that
//! is gone fails with `FolderUnavailable` instead of being recreated
//! empty by the engine's `create_dir_all`. Every path that drops the
//! connection calls `forget`, so no bookmark (a standing grant) outlives
//! it. Nothing here logs more of a path than its last component.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use memlore_engine::db;
use memlore_engine::sync::cloud_config::LocalConfig;
use memlore_engine::sync::guard::{SyncInProgressGuard, SYNC_IN_PROGRESS_ERR};
use memlore_engine::sync::pending_session::PendingCloudSession;
use memlore_engine::sync::{CloudProvider, LocalSyncProvider};
use memlore_engine::vault::startup::StartupMode;

use crate::drive::{random_hex, ConnectOutcomeFfi};
use crate::{io, MemloreEngine, MemloreError};

/// The `sync_provider` of an iCloud Drive folder. The folder checks apply
/// to it only: kind `local` (test-only on mobile) runs without a
/// [`FolderAccess`].
pub(crate) const ICLOUD: &str = "icloud";

/// The engine's refusal of a non-empty folder without a recovery control
/// (`complete_cloud_connect`): a folder that holds something else.
const NOT_A_SYNC_FOLDER: &str = "RECOVERY_CONTROL_MISSING_ON_NONEMPTY_CLOUD";

/// What [`FolderAccess::prepare`] (or `prepare_connect`) found.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FolderPrepareFfi {
    /// The folder resolved and its scope is open: use `root_path` (it may
    /// differ from the stored one after a move).
    Ready { root_path: String },
    /// No folder: never picked, forgotten, deleted, in the Trash, iCloud
    /// signed out, or any other failure on the Swift side.
    Gone,
    /// The folder is there but could not be read now (iCloud did not list
    /// it). A sync fails and tries again later; the folder is not asked for.
    Unreadable,
}

/// What [`FolderAccess::prepare_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileReadyFfi {
    /// The whole file is at `dest_path`.
    Ready,
    /// The file does not exist in the folder.
    Missing,
    /// Anything else: the deadline passed, a `forget`, no open scope, an
    /// I/O error. It may work later.
    NotReady,
}

/// The picked iCloud Drive folder, implemented in Swift. Called on an FFI
/// caller's thread or a blocking runtime thread, never under the DB lock;
/// an implementation must not call back into the engine. Infallible: a
/// Swift failure is `Gone`, except a folder iCloud could not list
/// (`Unreadable`). `forget` wins: `prepare`, `prepare_connect`
/// and `forget` are serialized, and a `prepare` that finishes after a
/// `forget` keeps no bookmark and no open scope. `prepare_file` is not
/// serialized with them; a `forget` cancels it.
///
/// A pick only stages a folder (in memory, never the live bookmark nor
/// the open scope). `prepare_connect` promotes a staged pick; only
/// `icloud_connect` calls it, under the sync guard, so the scope swap and
/// the bookmark switch never happen under a running sync, and a sync never
/// reaches a folder connect has not checked.
#[uniffi::export(with_foreign)]
pub trait FolderAccess: Send + Sync {
    /// Resolve the bookmark, keep its security scope open, refuse a folder
    /// that is gone, fill every directory iCloud has not downloaded yet and
    /// download the placeholder files outside `media/`. Blocks: up to a
    /// minute for the downloads it started, and for as long as iCloud takes
    /// to list a directory (a `forget` ends that wait).
    fn prepare(&self) -> FolderPrepareFfi;
    /// Promote the staged pick, if one is current, to the bookmark, then the
    /// same as [`Self::prepare`]. Without one it is [`Self::prepare`].
    fn prepare_connect(&self) -> FolderPrepareFfi;
    /// Drop the bookmark and close its scope.
    fn forget(&self);
    /// Copy the file at the absolute `path` in the folder to `dest_path`
    /// (local, its directory must exist), downloading it first when iCloud
    /// has not. `Ready` only when the whole file is at `dest_path`; `Missing`
    /// when it does not exist in the folder; `NotReady` for everything else.
    /// A file already at `dest_path` is removed first, and nothing is there
    /// unless the answer is `Ready`. Blocks, but returns by `timeout_ms`.
    /// Needs the scope a `prepare` opened, and never waits for a running
    /// `prepare` (Swift reads outside `ICloudFolder.queue`). The engine never
    /// reads `path` itself: a plain read of a file iOS evicted can block for
    /// good.
    fn prepare_file(&self, path: String, dest_path: String, timeout_ms: u32) -> FileReadyFfi;
}

#[uniffi::export]
impl MemloreEngine {
    /// Where the iCloud folder comes from. Replaces the previous one. At a
    /// first launch it forgets at once: a bookmark restored from a backup
    /// belongs to no vault on this phone.
    pub fn set_folder_access(&self, access: Arc<dyn FolderAccess>) {
        *self.folder_access.lock().unwrap_or_else(|p| p.into_inner()) = Some(access.clone());
        let first_launch = *self.startup_mode.lock().unwrap_or_else(|p| p.into_inner())
            == StartupMode::FirstLaunch;
        // Once per process: a second registration (a JS reload creates a new
        // engine) must not drop a folder picked during this first launch.
        static FIRST_LAUNCH_FORGET: std::sync::Once = std::sync::Once::new();
        if first_launch {
            FIRST_LAUNCH_FORGET.call_once(|| access.forget());
        }
    }

    /// Connect the folder [`FolderAccess`] holds, with the same outcomes
    /// as a Drive connect. The folder must exist (it is never created): a
    /// missing one is `FolderUnavailable`, one holding something other
    /// than a sync folder is `NotASyncFolder`. Once the folder is prepared,
    /// the bookmark is forgotten whenever the connect does not leave a
    /// connection or an onboarding behind (`NoCloudVault`, any error). A
    /// refusal before that (a running sync, `Locked`, `SyncBusy` while an
    /// account action runs) keeps it, and keeps a
    /// staged pick unpromoted, so a retry can still connect. The staged
    /// pick is promoted here ([`FolderAccess::prepare_connect`]), under the
    /// sync guard. A connection (or a join with the phrase) clears
    /// `NeedsFolder`. Needs first launch or an unlocked vault.
    pub fn icloud_connect(&self) -> Result<ConnectOutcomeFfi, MemloreError> {
        let _call = self.begin_account_call()?;
        let guard = SyncInProgressGuard::try_acquire()
            .ok_or_else(|| io(SYNC_IN_PROGRESS_ERR.to_string()))?;
        let local_mode = self.connect_mode()?;
        let result = self.icloud_connect_inner(guard, local_mode);
        match &result {
            // The folder is chosen again: "Choose the folder again" goes at
            // once, not at the next sync.
            Ok(ConnectOutcomeFfi::Connected | ConnectOutcomeFfi::JoinWithPhrase) => {
                self.sync_report.set_needs_folder(false);
            }
            Ok(ConnectOutcomeFfi::NoCloudVault) | Err(_) => self.forget_folder(),
            Ok(ConnectOutcomeFfi::NeedsOnboarding { .. }) => {}
        }
        result
    }
}

impl MemloreEngine {
    fn icloud_connect_inner(
        &self,
        guard: SyncInProgressGuard,
        local_mode: db::EncryptionMode,
    ) -> Result<ConnectOutcomeFfi, MemloreError> {
        let root = checked_root(self.folder_access().map(|access| access.prepare_connect()))?;
        self.connect_folder_kind(guard, &random_hex(), local_mode, ICLOUD, root)
            .map_err(|e| match e {
                MemloreError::Io { msg } if msg == NOT_A_SYNC_FOLDER => {
                    MemloreError::NotASyncFolder
                }
                other => other,
            })
    }

    /// The folder connect shared by iCloud and the `local` test kind: the
    /// provider-agnostic tail with a folder cloud at `root`. The engine
    /// stamps the recovery fence on the connect's provider itself; the
    /// cleanup handle is stamped by the probe, as for Drive.
    pub(crate) fn connect_folder_kind(
        &self,
        guard: SyncInProgressGuard,
        session_id: &str,
        local_mode: db::EncryptionMode,
        kind: &str,
        root: PathBuf,
    ) -> Result<ConnectOutcomeFfi, MemloreError> {
        let folder = || CloudProvider::Folder(LocalSyncProvider::new(&root));
        let pending = PendingCloudSession::Folder {
            kind: kind.to_string(),
            root_path: root.to_string_lossy().into_owned(),
        };
        self.finish_connect(guard, session_id, local_mode, folder(), folder(), pending)
    }

    /// The registered [`FolderAccess`], taken out of its mutex so no lock
    /// is held while Swift runs.
    pub(crate) fn folder_access(&self) -> Option<Arc<dyn FolderAccess>> {
        self.folder_access
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Drop the bookmark, if a [`FolderAccess`] is registered.
    pub(crate) fn forget_folder(&self) {
        if let Some(access) = self.folder_access() {
            access.forget();
        }
    }

    /// The root of a pending iCloud session (an onboarding), prepared now.
    pub(crate) fn prepare_pending_root(&self) -> Result<PathBuf, MemloreError> {
        checked_root(self.folder_access().map(|access| access.prepare()))
    }

    /// Before a configured iCloud folder is used by a blocking FFI call
    /// (re-pair, recheck): [`FolderAccess::prepare`] on this thread, then
    /// [`Self::adopt_folder_root`]. Nothing for any other provider.
    pub(crate) fn prepare_folder_root(&self) -> Result<(), MemloreError> {
        if !self.icloud_configured()? {
            return Ok(());
        }
        let answer = self.folder_access().map(|access| access.prepare());
        self.adopt_folder_root(answer)
    }

    /// [`Self::prepare_folder_root`] for the sync task: the foreign call on
    /// a blocking thread, so a `lock()` or a cancel lands at this await.
    pub(crate) async fn prepare_folder_root_async(&self) -> Result<(), MemloreError> {
        if !self.icloud_configured()? {
            return Ok(());
        }
        let answer = match self.folder_access() {
            // A panicked prepare reads as `Gone` (fail closed).
            Some(access) => tokio::task::spawn_blocking(move || access.prepare())
                .await
                .ok(),
            None => None,
        };
        self.adopt_folder_root(answer)
    }

    fn icloud_configured(&self) -> Result<bool, MemloreError> {
        let conn = self.state.lock().map_err(io)?;
        let provider = db::get_sync_provider(&conn).map_err(|e| io(e.to_string()))?;
        Ok(provider.as_deref() == Some(ICLOUD))
    }

    /// Take `prepare`'s answer for the configured folder: a usable root
    /// clears `NeedsFolder` and, when the folder moved, replaces the stored
    /// `root_path` (device-local, never synced); `Unreadable` is an I/O
    /// error that leaves `NeedsFolder` as it was; anything else is
    /// `FolderUnavailable` and `NeedsFolder` until a later `Ready` or a
    /// disconnect.
    fn adopt_folder_root(&self, answer: Option<FolderPrepareFfi>) -> Result<(), MemloreError> {
        let root = checked_root(answer);
        match &root {
            Ok(_) => self.sync_report.set_needs_folder(false),
            Err(MemloreError::FolderUnavailable) => self.sync_report.set_needs_folder(true),
            Err(_) => {}
        }
        let root = root?;
        let root_path = root.to_string_lossy().into_owned();
        let conn = self.state.lock().map_err(io)?;
        // Read again under this lock: a disconnect since the check leaves
        // nothing to rewrite.
        if db::get_sync_provider(&conn)
            .map_err(|e| io(e.to_string()))?
            .as_deref()
            != Some(ICLOUD)
        {
            return Ok(());
        }
        if stored_root_path(&conn)?.as_deref() == Some(root_path.as_str()) {
            return Ok(());
        }
        let json =
            serde_json::to_string(&LocalConfig { root_path }).map_err(|e| io(e.to_string()))?;
        db::set_sync_config_json(&conn, &json).map_err(|e| io(e.to_string()))?;
        log::info!(
            "icloud: the sync folder moved to …/{}",
            folder_name(&root).unwrap_or_default()
        );
        Ok(())
    }
}

/// The root in `prepare`'s answer, if it is an existing directory at an
/// absolute path. Never creates it. No answer (no [`FolderAccess`], or a
/// failed call) is `Gone`.
fn checked_root(answer: Option<FolderPrepareFfi>) -> Result<PathBuf, MemloreError> {
    match answer {
        Some(FolderPrepareFfi::Ready { root_path }) => {
            let root = PathBuf::from(root_path);
            if root.is_absolute() && root.is_dir() {
                Ok(root)
            } else {
                Err(MemloreError::FolderUnavailable)
            }
        }
        Some(FolderPrepareFfi::Unreadable) => Err(io(
            "the iCloud folder could not be read; try again later".into(),
        )),
        Some(FolderPrepareFfi::Gone) | None => Err(MemloreError::FolderUnavailable),
    }
}

/// The `root_path` of the stored folder sync config, if any.
pub(crate) fn stored_root_path(
    conn: &rusqlite::Connection,
) -> Result<Option<String>, MemloreError> {
    let Some(json) = db::get_sync_config_json(conn).map_err(|e| io(e.to_string()))? else {
        return Ok(None);
    };
    let config: LocalConfig = serde_json::from_str(&json).map_err(|e| io(e.to_string()))?;
    Ok(Some(config.root_path))
}

/// The last component of a folder path: all a status or a log shows.
pub(crate) fn folder_name(root: &Path) -> Option<String> {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    use memlore_engine::db;

    use super::*;
    use crate::drive::ConnectOutcomeFfi;
    use crate::sync::test_support::{cloud_tree, engine_at, serial, sync_and_wait, DesktopRole};
    use crate::sync::{SyncBlockedFfi, SyncPhaseFfi};
    use crate::{MemloreEngine, MemloreError};

    /// A [`FolderAccess`] that answers what the test set and counts calls.
    pub(crate) struct FolderStub {
        prepares: AtomicUsize,
        prepare_connects: AtomicUsize,
        forgets: AtomicUsize,
        next: Mutex<FolderPrepareFfi>,
        /// A staged pick: `prepare_connect` promotes it into `next`.
        connect_next: Mutex<Option<FolderPrepareFfi>>,
        prepare_files: AtomicUsize,
        /// The answers of the next `prepare_file` calls, in order; without
        /// one (or with `Ready`) the file is copied.
        file_answers: Mutex<VecDeque<FileReadyFfi>>,
        /// Set by [`Self::hold_next_copy`].
        copy_hold: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl FolderStub {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                prepares: AtomicUsize::new(0),
                prepare_connects: AtomicUsize::new(0),
                forgets: AtomicUsize::new(0),
                next: Mutex::new(FolderPrepareFfi::Gone),
                connect_next: Mutex::new(None),
                prepare_files: AtomicUsize::new(0),
                file_answers: Mutex::default(),
                copy_hold: Mutex::default(),
            })
        }

        pub(crate) fn answer(&self, answer: FolderPrepareFfi) {
            *self.next.lock().unwrap() = answer;
        }

        fn stage(&self, answer: FolderPrepareFfi) {
            *self.connect_next.lock().unwrap() = Some(answer);
        }

        fn forgets(&self) -> usize {
            self.forgets.load(Ordering::SeqCst)
        }

        pub(crate) fn prepares(&self) -> usize {
            self.prepares.load(Ordering::SeqCst)
        }

        fn prepare_connects(&self) -> usize {
            self.prepare_connects.load(Ordering::SeqCst)
        }

        /// Stage the answers of the next `prepare_file` calls.
        pub(crate) fn answer_files(&self, answers: &[FileReadyFfi]) {
            self.file_answers.lock().unwrap().extend(answers);
        }

        pub(crate) fn prepare_files(&self) -> usize {
            self.prepare_files.load(Ordering::SeqCst)
        }

        /// The next copy of a `prepare_file` waits until the sender is used
        /// or dropped, as a slow iCloud download would.
        pub(crate) fn hold_next_copy(&self) -> mpsc::Sender<()> {
            let (release, held) = mpsc::channel();
            *self.copy_hold.lock().unwrap() = Some(held);
            release
        }
    }

    impl FolderAccess for FolderStub {
        fn prepare(&self) -> FolderPrepareFfi {
            self.prepares.fetch_add(1, Ordering::SeqCst);
            self.next.lock().unwrap().clone()
        }

        fn prepare_connect(&self) -> FolderPrepareFfi {
            self.prepare_connects.fetch_add(1, Ordering::SeqCst);
            // Like Swift: a staged pick becomes the folder `prepare` answers.
            let mut next = self.next.lock().unwrap();
            if let Some(staged) = self.connect_next.lock().unwrap().take() {
                *next = staged;
            }
            next.clone()
        }

        fn forget(&self) {
            self.forgets.fetch_add(1, Ordering::SeqCst);
        }

        fn prepare_file(&self, path: String, dest_path: String, _timeout_ms: u32) -> FileReadyFfi {
            self.prepare_files.fetch_add(1, Ordering::SeqCst);
            let _ = std::fs::remove_file(&dest_path);
            match self.file_answers.lock().unwrap().pop_front() {
                Some(FileReadyFfi::Ready) | None => {}
                Some(staged) => return staged,
            }
            let hold = self.copy_hold.lock().unwrap().take();
            if let Some(held) = hold {
                let _ = held.recv();
            }
            if !Path::new(&path).exists() {
                return FileReadyFfi::Missing;
            }
            match std::fs::copy(path, dest_path) {
                Ok(_) => FileReadyFfi::Ready,
                Err(_) => FileReadyFfi::NotReady,
            }
        }
    }

    pub(crate) fn ready(path: &Path) -> FolderPrepareFfi {
        FolderPrepareFfi::Ready {
            root_path: path.to_string_lossy().into_owned(),
        }
    }

    /// A created (unlocked) phone vault in `dir` with a [`FolderStub`]
    /// registered after the setup, so the registration forgets nothing.
    pub(crate) fn phone_at(dir: &Path) -> (Arc<MemloreEngine>, Arc<FolderStub>) {
        let phone = engine_at(dir, Arc::default());
        phone.create_vault("password12".to_string()).unwrap();
        let access = FolderStub::new();
        phone.set_folder_access(access.clone());
        (phone, access)
    }

    fn setting(engine: &MemloreEngine, key: &str) -> Option<String> {
        db::get_setting(&engine.state.lock().unwrap(), key).unwrap()
    }

    fn stored_root(engine: &MemloreEngine) -> Option<String> {
        let json = setting(engine, "sync_config_json")?;
        let config: serde_json::Value = serde_json::from_str(&json).unwrap();
        config["root_path"].as_str().map(str::to_string)
    }

    /// Risk 4: a missing folder is never created (by the FFI or by the
    /// engine's `create_dir_all`), with or without a `FolderAccess`; a
    /// folder holding something else is refused as no sync folder and
    /// nothing is written into it; an empty folder connects a phone vault
    /// as kind `icloud` at that path.
    #[test]
    fn icloud_connect_never_creates_a_missing_root_and_refuses_a_non_vault_folder() {
        let _serial = serial();
        let cloud = tempfile::TempDir::new().unwrap();
        let phone_dir = tempfile::TempDir::new().unwrap();
        let phone = engine_at(phone_dir.path(), Arc::default());
        phone.create_vault("password12".to_string()).unwrap();
        match phone.icloud_connect() {
            Err(MemloreError::FolderUnavailable) => {}
            other => panic!("no FolderAccess: expected FolderUnavailable, got {other:?}"),
        }
        let access = FolderStub::new();
        phone.set_folder_access(access.clone());

        let missing = cloud.path().join("Memlore");
        for answer in [ready(&missing), FolderPrepareFfi::Gone] {
            access.answer(answer.clone());
            match phone.icloud_connect() {
                Err(MemloreError::FolderUnavailable) => {}
                other => panic!("{answer:?}: expected FolderUnavailable, got {other:?}"),
            }
            assert!(
                !missing.exists(),
                "{answer:?}: the missing folder was created"
            );
        }

        let notes = cloud.path().join("Notes");
        std::fs::create_dir(&notes).unwrap();
        std::fs::write(notes.join("notes.txt"), b"not a vault").unwrap();
        let before = cloud_tree(&notes);
        access.answer(ready(&notes));
        match phone.icloud_connect() {
            Err(MemloreError::NotASyncFolder) => {}
            other => panic!("a non-vault folder: expected NotASyncFolder, got {other:?}"),
        }
        assert_eq!(
            cloud_tree(&notes),
            before,
            "the refusal wrote into the folder"
        );
        assert_eq!(setting(&phone, "sync_provider"), None);

        let empty = cloud.path().join("Empty");
        std::fs::create_dir(&empty).unwrap();
        access.answer(ready(&empty));
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        assert_eq!(setting(&phone, "sync_provider").as_deref(), Some("icloud"));
        assert_eq!(
            stored_root(&phone).as_deref(),
            Some(empty.to_string_lossy().as_ref())
        );
    }

    /// Risk 3: a bookmark is a standing grant, so every path that drops the
    /// iCloud connection forgets it, once: the first-launch registration
    /// (a bookmark restored from a backup), disconnect, vault deletion, a
    /// refusal of another vault (a phone holding an entry), a first-launch
    /// connect to a folder without a vault, and a cancelled onboarding.
    #[test]
    fn forget_runs_when_the_icloud_connection_is_dropped() {
        let _serial = serial();
        let fresh_dir = tempfile::TempDir::new().unwrap();
        let fresh = engine_at(fresh_dir.path(), Arc::default());
        let fresh_access = FolderStub::new();
        fresh.set_folder_access(fresh_access.clone());
        assert_eq!(fresh_access.forgets(), 1, "first launch kept the bookmark");

        let cloud = tempfile::TempDir::new().unwrap();
        let phone_dir = tempfile::TempDir::new().unwrap();
        let (phone, access) = phone_at(phone_dir.path());
        access.answer(ready(cloud.path()));
        // Refusals before the folder is touched keep the bookmark, so the
        // retry after a running sync or an unlock can still connect.
        {
            let _sync = SyncInProgressGuard::try_acquire().expect("a sync holds the guard");
            match phone.icloud_connect() {
                Err(MemloreError::Io { msg }) if msg == SYNC_IN_PROGRESS_ERR => {}
                other => panic!("a running sync: expected {SYNC_IN_PROGRESS_ERR}, got {other:?}"),
            }
        }
        assert_eq!(access.forgets(), 0, "a busy refusal forgot the bookmark");
        phone.lock().unwrap();
        match phone.icloud_connect() {
            Err(MemloreError::Locked) => {}
            other => panic!("a locked vault: expected Locked, got {other:?}"),
        }
        assert_eq!(access.forgets(), 0, "a locked refusal forgot the bookmark");
        phone.unlock("password12".to_string()).unwrap();
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        assert_eq!(access.forgets(), 0, "a connect forgot the bookmark");
        phone.drive_disconnect().unwrap();
        assert_eq!(access.forgets(), 1, "disconnect kept the bookmark");
        phone.delete_vault("password12".to_string()).unwrap();
        assert_eq!(access.forgets(), 2, "deleting the vault kept the bookmark");

        let foreign = tempfile::TempDir::new().unwrap();
        let desktop = DesktopRole::first_launch();
        desktop.create_vault("password34");
        desktop.connect(foreign.path(), "forget-desktop");
        let holder_dir = tempfile::TempDir::new().unwrap();
        let (holder, holder_access) = phone_at(holder_dir.path());
        holder.create_entry("Mine".to_string(), None).unwrap();
        holder_access.answer(ready(foreign.path()));
        match holder.icloud_connect() {
            Err(MemloreError::VaultNotEmpty) => {}
            other => panic!("expected VaultNotEmpty, got {other:?}"),
        }
        assert_eq!(holder_access.forgets(), 1, "the refusal kept the bookmark");

        let empty = tempfile::TempDir::new().unwrap();
        fresh_access.answer(ready(empty.path()));
        assert_eq!(
            fresh.icloud_connect().unwrap(),
            ConnectOutcomeFfi::NoCloudVault
        );
        assert_eq!(fresh_access.forgets(), 2, "NoCloudVault kept the bookmark");
        fresh_access.answer(ready(foreign.path()));
        let ConnectOutcomeFfi::NeedsOnboarding { session_id } = fresh.icloud_connect().unwrap()
        else {
            panic!("a first launch did not offer the onboarding");
        };
        assert_eq!(fresh_access.forgets(), 2);
        fresh.drive_connect_cancel(session_id);
        assert_eq!(fresh_access.forgets(), 3, "the cancel kept the bookmark");
    }

    /// Risk 4 at sync time: a folder that moved is followed (the stored
    /// path is rewritten and the cycle pushes there); a folder that is gone
    /// ends the sync in `NeedsFolder` without recreating it, whether Swift
    /// says `Gone` or still hands out the old path. Choosing a folder again
    /// (a successful connect) clears it at once, and so does disconnect.
    #[test]
    fn a_sync_whose_folder_is_gone_fails_with_needs_folder_and_recreates_nothing() {
        let _serial = serial();
        let cloud = tempfile::TempDir::new().unwrap();
        let first = cloud.path().join("Memlore");
        let moved = cloud.path().join("Moved");
        std::fs::create_dir(&first).unwrap();
        let phone_dir = tempfile::TempDir::new().unwrap();
        let (phone, access) = phone_at(phone_dir.path());
        phone.create_entry("Before".to_string(), None).unwrap();
        access.answer(ready(&first));
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        assert_eq!(sync_and_wait(&phone).phase, SyncPhaseFfi::Synced);

        std::fs::rename(&first, &moved).unwrap();
        access.answer(ready(&moved));
        phone
            .create_entry("After the move".to_string(), None)
            .unwrap();
        let status = sync_and_wait(&phone);
        assert_eq!(status.phase, SyncPhaseFfi::Synced, "{status:?}");
        assert_eq!(status.blocked, None);
        assert_eq!(
            status.pending_count, 0,
            "nothing was pushed to the moved folder"
        );
        assert_eq!(
            stored_root(&phone).as_deref(),
            Some(moved.to_string_lossy().as_ref())
        );

        std::fs::remove_dir_all(&moved).unwrap();
        for answer in [FolderPrepareFfi::Gone, ready(&moved)] {
            access.answer(answer.clone());
            let status = sync_and_wait(&phone);
            assert_eq!(status.phase, SyncPhaseFfi::Error, "{answer:?}: {status:?}");
            assert_eq!(
                status.blocked,
                Some(SyncBlockedFfi::NeedsFolder),
                "{answer:?}"
            );
            assert!(
                !moved.exists() && !first.exists(),
                "{answer:?}: the sync recreated the folder"
            );
        }

        // Choosing the folder again clears "Choose the folder again" at
        // once, before any sync runs.
        let repicked = cloud.path().join("Repicked");
        std::fs::create_dir(&repicked).unwrap();
        access.answer(ready(&repicked));
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        assert_eq!(
            phone.sync_status().unwrap().blocked,
            None,
            "the re-pick kept NeedsFolder"
        );

        std::fs::remove_dir_all(&repicked).unwrap();
        access.answer(FolderPrepareFfi::Gone);
        assert_eq!(
            sync_and_wait(&phone).blocked,
            Some(SyncBlockedFfi::NeedsFolder)
        );
        phone.drive_disconnect().unwrap();
        assert_eq!(phone.sync_status().unwrap().blocked, None);
    }

    /// A folder iCloud could not list right now (STOP 2: offline, or a
    /// provider error) fails the sync as a plain error, never as "Choose the
    /// folder again", and the next sync that can read it succeeds.
    #[test]
    fn an_unreadable_folder_fails_the_sync_without_asking_for_the_folder() {
        let _serial = serial();
        let cloud = tempfile::TempDir::new().unwrap();
        let folder = cloud.path().join("Memlore");
        std::fs::create_dir(&folder).unwrap();
        let phone_dir = tempfile::TempDir::new().unwrap();
        let (phone, access) = phone_at(phone_dir.path());
        access.answer(ready(&folder));
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );

        let forgets = access.forgets();
        access.answer(FolderPrepareFfi::Unreadable);
        let status = sync_and_wait(&phone);
        assert_eq!(status.phase, SyncPhaseFfi::Error, "{status:?}");
        assert_eq!(
            status.blocked, None,
            "an unreadable folder asked for a re-pick"
        );
        assert_eq!(
            access.forgets(),
            forgets,
            "an unreadable folder dropped the bookmark"
        );

        access.answer(ready(&folder));
        assert_eq!(sync_and_wait(&phone).phase, SyncPhaseFfi::Synced);
    }

    /// A pick only stages a folder: a sync keeps the connected one (it
    /// never promotes the pick, so it cannot retarget the vault past
    /// connect's checks or swap the scope under a running cycle); only
    /// `icloud_connect` promotes it, under the sync guard.
    #[test]
    fn a_staged_pick_is_promoted_only_by_icloud_connect_never_by_a_sync() {
        let _serial = serial();
        let cloud = tempfile::TempDir::new().unwrap();
        let connected = cloud.path().join("Memlore");
        let picked = cloud.path().join("Picked");
        std::fs::create_dir(&connected).unwrap();
        std::fs::create_dir(&picked).unwrap();
        let phone_dir = tempfile::TempDir::new().unwrap();
        let (phone, access) = phone_at(phone_dir.path());
        phone.create_entry("Before".to_string(), None).unwrap();
        access.answer(ready(&connected));
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        let connects = access.prepare_connects();

        access.stage(ready(&picked));
        assert_eq!(sync_and_wait(&phone).phase, SyncPhaseFfi::Synced);
        assert_eq!(
            access.prepare_connects(),
            connects,
            "a sync promoted the staged pick"
        );
        assert_eq!(
            stored_root(&phone).as_deref(),
            Some(connected.to_string_lossy().as_ref()),
            "a sync retargeted the vault to an unconnected pick"
        );
        assert!(
            std::fs::read_dir(&picked).unwrap().next().is_none(),
            "a sync wrote into the unconnected pick"
        );

        let prepares = access.prepares();
        assert_eq!(
            phone.icloud_connect().unwrap(),
            ConnectOutcomeFfi::Connected
        );
        assert_eq!(access.prepare_connects(), connects + 1);
        assert_eq!(access.prepares(), prepares, "the connect used prepare");
        assert_eq!(
            stored_root(&phone).as_deref(),
            Some(picked.to_string_lossy().as_ref())
        );
    }
}

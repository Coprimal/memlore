//! Account management on the phone: change the vault password, recover with
//! the 24 words, rotate the keys, reset the recovery phrase, revoke a device,
//! finish an interrupted rotation, the device list, and the one account task:
//! the account actions that need the cloud run as a task on the FFI runtime,
//! so `lock()` can always end them. Passwords and phrases are zeroized on drop
//! and never logged, and neither is a device's name.
//!
//! An abort equals a crash: it leaves a job that `resume_rotation` finishes.
//! For a new rotation the keys in memory fit it, because the engine has no
//! await between the job row and the new keys in memory. A resume has: it
//! commits the new master locally, awaits the whole publish, and only then
//! loads it. Ended in there, it leaves the old master in memory, so a resume
//! after which no job is left compares the two and locks the vault.
//!
//! Lock order: the account slot, the `sync_task` slot (with the single-sync
//! guard taken under it), `data_calls`, then the connection and the key state,
//! whose order differs per call (see `MemloreEngine::data_calls`).

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use memlore_engine::db;
use memlore_engine::sync::devices::{
    merge_device_slots_into_local, remove_device_inner, rename_device_inner,
};
use memlore_engine::sync::guard::{SyncInProgressGuard, SYNC_IN_PROGRESS_ERR};
use memlore_engine::sync::keyring_v2::io::list_device_slots;
use memlore_engine::sync::rotation::account::{
    refuse_current_device_revoke, reset_recovery_phrase_inner, revoke_device_inner,
    rotate_master_key_inner, verify_rotation_password, INVALID_PASSWORD_ERROR,
};
use memlore_engine::sync::rotation::publish::REVOKE_PHRASE_REQUIRED_ERROR;
use memlore_engine::sync::rotation::resume::resume_rotation_inner;
use memlore_engine::sync::rotation::{
    discard_orphaned_rotation_job_if_any, ROTATION_ALREADY_ACTIVE_ERROR,
};
use memlore_engine::utils::boot_file;
use memlore_engine::utils::encryption::key_fingerprint;
use memlore_engine::utils::recovery::{generate_recovery_mnemonic, validate_recovery_mnemonic};
use memlore_engine::vault::biometric::restore_biometric_after_rotation;
use memlore_engine::vault::onboard::WRONG_RECOVERY_PHRASE_ERROR;
use memlore_engine::vault::password::{self, OLD_PASSWORD_INCORRECT_ERROR};
use memlore_engine::vault::recover::{
    self, BOOT_FILE_UNREPAIRABLE_ERROR, NO_RECOVERY_SLOT_ERROR,
    RECOVERY_PHRASE_DB_KEY_MISMATCH_ERROR, RECOVERY_PHRASE_MISMATCH_ERROR,
};
use memlore_engine::vault::startup::StartupMode;
use memlore_engine::vault::validate_password_length;
use tokio::runtime::Runtime;
use tokio::task::AbortHandle;
use zeroize::Zeroizing;

use crate::transfer::Transfer;
use crate::{format_err, io, runtime, MemloreEngine, MemloreError};

/// How long `lock()` waits for an aborted account task to end before it
/// clears the keys anyway. Between two awaits the task does only Argon2 and
/// local writes, far less than this.
const ACCOUNT_CANCEL_WAIT: Duration = Duration::from_secs(10);

/// How long a timed-out account call waits for its aborted task, so that the
/// single-sync guard is free again when it returns.
const TIMEOUT_END_WAIT: Duration = Duration::from_secs(2);

/// Between the two tries for a single-sync guard that is taken.
const GUARD_RETRY_WAIT: Duration = Duration::from_millis(500);

/// The longest a rotation, reset, revoke or resume may take. Ending one is
/// safe: it is then pending.
const ROTATION_TIMEOUT: Duration = Duration::from_secs(180);

/// The longest a refresh of the device list or a removal may take.
const DEVICES_TIMEOUT: Duration = Duration::from_secs(30);

/// The engine's texts for a device name it refuses: blank, over 80 characters,
/// over 128 bytes. It has no constants for them; a test drives it to each.
// TODO(later): engine constants for these, see docs/LATER.md ("Mobile M2d notes").
const DEVICE_NAME_ERRORS: [&str; 3] = [
    "device name cannot be empty",
    "device name must be 80 characters or fewer",
    "device name is too long (byte limit exceeded)",
];

/// The engine's text for a phrase that opens the cloud's recovery slot to a
/// master `_meta.json` does not name. The engine has no constant for it; a
/// test drives the engine to it.
// TODO(later): engine constants for these, see docs/LATER.md ("Mobile M2d notes").
const FOREIGN_CLOUD_VAULT_ERROR: &str =
    "Could not verify the cloud vault — the recovery phrase may not match this vault.";

/// How the engine's refusals of a rotation begin when a recovery on another
/// device owns the cloud vault, or has moved it ahead of this phone. The
/// engine has no constants for them; a test drives the engine to each. Never
/// match `publish_keyring:` alone: failed cloud reads and writes start with
/// it too.
// TODO(later): engine constants for these, see docs/LATER.md ("Mobile M2d notes").
const CLOUD_AUTHORITY_ERRORS: [&str; 3] = [
    "publish_keyring: cloud recovery control is missing",
    "publish_keyring: recovery authority mismatch",
    "publish_keyring: keyring generation mismatch",
];

/// Who rewrites the keys, the boot file or the cloud connection now, or needs
/// them to stay as they are.
#[derive(Default)]
pub(crate) struct AccountSlot {
    /// The last account task. Never cleared: one that outlives its abort
    /// keeps the slot taken until it really ends.
    task: Option<AbortHandle>,
    /// The last import or export (`transfer.rs`). Never cleared, like `task`.
    pub(crate) transfer: Option<Arc<Transfer>>,
    /// The running calls of [`MemloreEngine::begin_account_call`].
    calls: usize,
}

impl AccountSlot {
    fn task_running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }

    pub(crate) fn transfer_running(&self) -> bool {
        self.transfer.as_ref().is_some_and(|t| t.running())
    }

    fn taken(&self) -> bool {
        self.task_running() || self.transfer_running() || self.calls > 0
    }
}

/// Keeps account tasks, transfers and the password change out until it is
/// dropped.
pub(crate) struct AccountCall<'a>(&'a MemloreEngine);

impl Drop for AccountCall<'_> {
    fn drop(&mut self) {
        self.0.account_slot().calls -= 1;
    }
}

/// Lives inside an account task that works on this phone's rotation: while it
/// does, that rotation is not one to resume.
struct RotationMark(Arc<MemloreEngine>);

impl RotationMark {
    fn new(engine: &Arc<MemloreEngine>) -> Self {
        let engine = Arc::clone(engine);
        engine
            .sync_report
            .rotation_running
            .store(true, Ordering::SeqCst);
        Self(engine)
    }
}

impl Drop for RotationMark {
    fn drop(&mut self) {
        let running = &self.0.sync_report.rotation_running;
        running.store(false, Ordering::SeqCst);
    }
}

/// An unfinished key rotation of this phone.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PendingRotationFfi {
    /// It revokes a device: finishing it needs the recovery phrase too.
    pub is_revoke: bool,
}

/// A device of this vault, as this phone last saw it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeviceFfi {
    pub id: String,
    /// The device's own text, as [`shown_device_name`] lets it through.
    pub name: String,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    /// This phone.
    pub is_current: bool,
    /// Cut off by this phone. The next refresh drops it from the list, once
    /// its cloud slot is gone.
    pub is_revoked: bool,
}

/// A device's name for the screen. A peer writes its own name, and the user
/// picks a device to revoke by it: without control characters, Unicode's
/// bidi controls and zero-width characters, which could make it read as
/// another device's or as nothing. The start of
/// the id when nothing is left.
fn shown_device_name(name: &str, id: &str) -> String {
    let shown: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}' | '\u{2800}' | '\u{3164}' | '\u{feff}')
        })
        .collect();
    match shown.trim() {
        "" => id.chars().take(8).collect(),
        shown => shown.to_string(),
    }
}

/// The local device list, oldest first. The engine counts in seconds; here is
/// the one conversion.
fn read_devices(conn: &rusqlite::Connection) -> Result<Vec<DeviceFfi>, MemloreError> {
    let rows = db::list_devices(conn).map_err(|e| io(e.to_string()))?;
    Ok(rows
        .into_iter()
        .map(|row| DeviceFfi {
            name: shown_device_name(&row.name, &row.device_id),
            id: row.device_id,
            created_at_ms: row.created_at.saturating_mul(1000),
            last_seen_ms: row.last_seen_at.saturating_mul(1000),
            is_current: row.is_current,
            is_revoked: row.is_revoked,
        })
        .collect())
}

/// The engine's contract texts as codes; any other text stays an `Io` error.
/// The one place that maps them, for the onboarding and the re-pair too.
pub(crate) fn account_err(e: String) -> MemloreError {
    match e.as_str() {
        INVALID_PASSWORD_ERROR | OLD_PASSWORD_INCORRECT_ERROR => MemloreError::WrongPassword,
        WRONG_RECOVERY_PHRASE_ERROR
        | FOREIGN_CLOUD_VAULT_ERROR
        | RECOVERY_PHRASE_MISMATCH_ERROR
        | RECOVERY_PHRASE_DB_KEY_MISMATCH_ERROR => MemloreError::WrongPhrase,
        REVOKE_PHRASE_REQUIRED_ERROR => {
            format_err("Finishing this needs the 24 words of the recovery phrase")
        }
        NO_RECOVERY_SLOT_ERROR => MemloreError::NoRecoverySlot,
        ROTATION_ALREADY_ACTIVE_ERROR => MemloreError::RotationPending,
        SYNC_IN_PROGRESS_ERR => MemloreError::SyncBusy,
        text if DEVICE_NAME_ERRORS.contains(&text) => {
            format_err("A device name needs 1 to 80 characters and at most 128 bytes")
        }
        // The cause follows the constant.
        _ if e.starts_with(BOOT_FILE_UNREPAIRABLE_ERROR) => MemloreError::BootFileUnrepairable,
        _ if CLOUD_AUTHORITY_ERRORS.iter().any(|t| e.starts_with(t)) => MemloreError::SyncBusy,
        _ => io(e),
    }
}

/// `Format` unless `phrase` is 24 valid words.
pub(crate) fn require_phrase_words(phrase: &str) -> Result<(), MemloreError> {
    validate_recovery_mnemonic(phrase)
        .map(drop)
        .map_err(|_| format_err("These are not the 24 words of a recovery phrase"))
}

/// The active rotation job in `conn`, if any.
pub(crate) fn read_pending_rotation(
    conn: &rusqlite::Connection,
) -> Result<Option<PendingRotationFfi>, String> {
    Ok(db::find_active_rotation_job(conn)
        .map_err(|e| e.to_string())?
        .map(|job| PendingRotationFfi {
            is_revoke: job.revoked_device_id.is_some(),
        }))
}

#[uniffi::export]
impl MemloreEngine {
    /// Change the vault password. Needs an unlocked vault, which stays
    /// unlocked. A short new password is `Format`, a wrong current one
    /// `WrongPassword`; `RotationPending` while a rotation is unfinished,
    /// which only the current password can resume. Face ID goes off. No
    /// network: a connected vault uploads its keyring with the next sync. A
    /// running sync is ended first and none starts meanwhile; `SyncBusy` when
    /// another holder of the single-sync guard or an account action runs.
    // The account slot is held to the end, so a `lock()` waits for this local
    // work instead of taking the keys away in the middle of it.
    pub fn change_password(
        &self,
        current_password: String,
        new_password: String,
    ) -> Result<(), MemloreError> {
        let current_password = Zeroizing::new(current_password);
        let new_password = Zeroizing::new(new_password);
        if !self.key_state.is_initialized().map_err(io)? {
            return Err(MemloreError::Locked);
        }
        validate_password_length(&new_password).map_err(format_err)?;
        let slot = self.account_slot();
        // A sync's cloud content migration locks the key state, then the
        // connection: beside the engine's change it would deadlock.
        let _no_sync = self.begin_exclusive(&slot)?;
        let _no_data_calls = self
            .data_calls
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if read_pending_rotation(&*self.state.lock().map_err(io)?)
            .map_err(io)?
            .is_some()
        {
            return Err(MemloreError::RotationPending);
        }
        password::change_password(
            &self.db_path,
            &self.state,
            &self.key_state,
            &current_password,
            &new_password,
            &self.hooks,
        )
        .map_err(account_err)?;
        // The password is changed: nothing after this may report a failure.
        if let Err(e) = self.mark_keyring_dirty_if_connected() {
            log::warn!("change_password: the keyring was not marked for upload ({e})");
        }
        Ok(())
    }

    /// Forgot password: set `new_password` with the 24-word recovery phrase,
    /// offline, and unlock. Only while locked, also when `startup_mode` is
    /// `BootFileCorrupt`; it is `PasswordLocked` afterwards. Words that are
    /// no recovery phrase (count, checksum, an unknown word) and a short
    /// password are `Format`, the phrase of another vault is `WrongPhrase`,
    /// and `NoRecoverySlot` or `BootFileUnrepairable` mean that no phrase can
    /// work on this phone now. Face ID goes off. After a failure the vault
    /// is locked as before and its database closed again. `SyncBusy` while
    /// any account action still runs: one that a `lock()` could not end in
    /// time, or a Face ID prompt after a rotation.
    pub fn recover_with_phrase(
        &self,
        phrase: String,
        new_password: String,
    ) -> Result<(), MemloreError> {
        let phrase = Zeroizing::new(phrase);
        let new_password = Zeroizing::new(new_password);
        let _call = self.begin_sole_account_call()?;
        if self.key_state.is_initialized().map_err(io)? {
            return Err(io("The vault is already unlocked".to_string()));
        }
        self.end_lock_session();
        require_phrase_words(&phrase)?;
        validate_password_length(&new_password).map_err(format_err)?;
        let recovered = recover::recover_with_passphrase(
            &self.db_path,
            &self.state,
            &self.key_state,
            &phrase,
            &new_password,
            &self.hooks,
        );
        if let Err(e) = recovered {
            // The engine opens the database before its last writes: a failure
            // there must not leave it open behind the lock screen.
            if !self.key_state.is_initialized().unwrap_or(false) {
                if let Err(e) = self.close_connection() {
                    log::error!(
                        "recovery: the connection was not replaced, data calls stay locked ({e})"
                    );
                }
            }
            return Err(account_err(e));
        }
        *self.startup_mode.lock().unwrap_or_else(|p| p.into_inner()) = StartupMode::PasswordLocked;
        self.finish_unlock();
        Ok(())
    }

    /// The key rotation this phone started and has not finished, if any: sync
    /// stays blocked until it is resumed. Ask after every unlock. `None`
    /// while an account action works on it.
    pub fn pending_rotation(&self) -> Result<Option<PendingRotationFfi>, MemloreError> {
        if !self.key_state.is_initialized().map_err(io)? {
            return Err(MemloreError::Locked);
        }
        let conn = self.state.lock().map_err(io)?;
        let rotation = read_pending_rotation(&conn).map_err(io)?;
        // Read after the job, under the same lock: a job only a running task
        // could have written is never taken for one that was left behind.
        Ok(rotation.filter(|_| !self.sync_report.rotation_running()))
    }

    /// Give the vault new keys; the recovery phrase stays the same and is
    /// proven against the cloud before anything changes. Every other device
    /// must re-pair afterwards. `Locked` while locked, `Format` for words
    /// that are no phrase, `SyncBusy` while another account action or a
    /// recovery on another device runs, `WrongPassword`, `WrongPhrase`,
    /// `RotationPending` while an earlier rotation is unfinished. Any error
    /// after the first write leaves the rotation pending: ask
    /// [`Self::pending_rotation`]. Blocks, for at most three minutes: call it
    /// off the queue that `lock()` runs on, which ends it with `Locked`. With
    /// Face ID on, one Face ID prompt follows; a cancel turns Face ID off.
    pub fn rotate_keys(
        self: Arc<Self>,
        password: String,
        phrase: String,
    ) -> Result<(), MemloreError> {
        let password = Zeroizing::new(password);
        let phrase = Zeroizing::new(phrase);
        self.require_keys()?;
        require_phrase_words(&phrase)?;
        let engine = Arc::clone(&self);
        self.run_account_task(true, ROTATION_TIMEOUT, async move {
            engine.verify_current_password(&password)?;
            let provider = engine.account_provider().await?;
            rotate_master_key_inner(
                &provider,
                &engine.state,
                &engine.key_state,
                Some(&engine.boot_path()),
                &password,
                &phrase,
            )
            .await
            .map_err(account_err)
        })?;
        self.restore_face_id();
        Ok(())
    }

    /// The new 24 words of a recovery phrase reset, for the user to write
    /// down before [`Self::reset_recovery_phrase`] makes them the vault's.
    /// Needs the vault password: whoever has these words before the reset has
    /// the vault's phrase after it, and an unlocked phone in the wrong hands
    /// must not give them out. Nothing changes yet. The same words until that
    /// reset or [`Self::cancel_phrase_reset`], also after a lock. `SyncBusy`
    /// while an account action runs, `Locked` while locked, `RotationPending`
    /// while a rotation is unfinished (it may be a reset to other words),
    /// `WrongPassword`, which makes and returns no words.
    pub fn begin_phrase_reset(&self, password: String) -> Result<String, MemloreError> {
        let password = Zeroizing::new(password);
        let _call = self.begin_account_call()?;
        self.require_keys()?;
        if read_pending_rotation(&*self.state.lock().map_err(io)?)
            .map_err(io)?
            .is_some()
        {
            return Err(MemloreError::RotationPending);
        }
        self.verify_current_password(&password)?;
        let mut held = self.reset_phrase();
        let phrase = match held.take() {
            Some(phrase) => phrase,
            None => generate_recovery_mnemonic().map_err(io)?,
        };
        let words = phrase.to_string();
        *held = Some(phrase);
        Ok(words)
    }

    /// Forget the words of [`Self::begin_phrase_reset`]: the recovery phrase
    /// stays as it is. Works while locked. `SyncBusy` while an account action
    /// runs: it may be making them the vault's.
    pub fn cancel_phrase_reset(&self) -> Result<(), MemloreError> {
        let _call = self.begin_account_call()?;
        *self.reset_phrase() = None;
        Ok(())
    }

    /// Give the vault new keys and the words of [`Self::begin_phrase_reset`]
    /// as its recovery phrase; the old phrase opens nothing any more. `Format`
    /// when no words are held. The words are forgotten once the vault or an
    /// unfinished rotation has them, and kept after any other failure.
    /// Otherwise as [`Self::rotate_keys`].
    pub fn reset_recovery_phrase(self: Arc<Self>, password: String) -> Result<(), MemloreError> {
        let password = Zeroizing::new(password);
        self.require_keys()?;
        let engine = Arc::clone(&self);
        let reset = self.run_account_task(true, ROTATION_TIMEOUT, async move {
            // Read in here: a cancel is refused from now on.
            let phrase = engine
                .reset_phrase()
                .clone()
                .ok_or_else(|| format_err("There is no new recovery phrase to change to"))?;
            engine.verify_current_password(&password)?;
            let provider = engine.account_provider().await?;
            reset_recovery_phrase_inner(
                &provider,
                &engine.state,
                &engine.key_state,
                Some(&engine.boot_path()),
                &password,
                &phrase,
                false, // the words were shown and confirmed before this call
            )
            .await
            .map_err(account_err)?;
            *engine.reset_phrase() = None;
            Ok(())
        });
        if let Err(e) = reset {
            // After a lock this finds nothing: the lock has asked already.
            self.forget_reset_phrase_of_a_job();
            return Err(e);
        }
        self.restore_face_id();
        Ok(())
    }

    /// Cut the device `device_id` off: give the vault new keys, which only
    /// the unchanged recovery phrase opens. Every other device must re-pair
    /// too. This phone cannot revoke itself (`Io`); `NotFound` for a device
    /// that is not in [`Self::list_devices`]. Otherwise as
    /// [`Self::rotate_keys`].
    pub fn revoke_device(
        self: Arc<Self>,
        device_id: String,
        password: String,
        phrase: String,
    ) -> Result<(), MemloreError> {
        let password = Zeroizing::new(password);
        let phrase = Zeroizing::new(phrase);
        self.require_keys()?;
        require_phrase_words(&phrase)?;
        let engine = Arc::clone(&self);
        self.run_account_task(true, ROTATION_TIMEOUT, async move {
            engine.verify_current_password(&password)?;
            refuse_current_device_revoke(&engine.state, &device_id).map_err(account_err)?;
            engine.listed_device(&device_id)?;
            let provider = engine.account_provider().await?;
            revoke_device_inner(
                &provider,
                &engine.state,
                &engine.key_state,
                Some(&engine.boot_path()),
                &device_id,
                &password,
                &phrase,
            )
            .await
            .map_err(account_err)
        })?;
        self.restore_face_id();
        Ok(())
    }

    /// Finish the rotation of [`Self::pending_rotation`]; `false` when there
    /// is none. A revoke needs the recovery phrase too (`Format` without it).
    /// Clears a re-pair block that this phone's own rotation raised. Errors,
    /// time limit and Face ID as in [`Self::rotate_keys`]; after any error
    /// ask [`Self::pending_rotation`] again.
    ///
    /// `Locked` also when the rotation is over but the keys in memory are
    /// those from before it (an earlier resume stopped half way). The vault
    /// is locked then: ask for the password again. That unlock loads the
    /// right keys, and nothing is pending after it. Face ID is off.
    pub fn resume_rotation(
        self: Arc<Self>,
        password: String,
        phrase: Option<String>,
    ) -> Result<bool, MemloreError> {
        let password = Zeroizing::new(password);
        let phrase = phrase.map(Zeroizing::new);
        self.require_keys()?;
        if let Some(phrase) = &phrase {
            require_phrase_words(phrase)?;
        }
        let engine = Arc::clone(&self);
        // Set once the task has dropped the keys of before the rotation. Not
        // in the task's result: a time-out must not lose it.
        let stale = Arc::new(AtomicBool::new(false));
        let task_stale = Arc::clone(&stale);
        let resumed = self.run_account_task(true, ROTATION_TIMEOUT, async move {
            engine.verify_current_password(&password)?;
            // Read only now, with the single-sync guard held.
            let job = {
                let conn = engine.state.lock().map_err(io)?;
                db::find_active_rotation_job(&conn).map_err(|e| io(e.to_string()))?
            };
            let Some(job) = job else {
                return Ok(false);
            };
            engine.forget_reset_phrase_of_a_job();
            let provider = engine.account_provider().await?;
            let result = resume_rotation_inner(
                &provider,
                &engine.state,
                &engine.key_state,
                Some(&engine.boot_path()),
                &password,
                phrase.as_ref(),
                &job,
            )
            .await;
            // Also after an error: another device's rotation ends the job.
            // Here, with the account slot and the single-sync guard held: a
            // password change or Face ID would wrap the old master from now
            // on, which opens nothing, and neither starts before the keys
            // are gone. The next unlock reads the new ones.
            if !matches!(engine.has_rotation_job(), Ok(true))
                && engine.holds_other_master(&job.new_fingerprint)
            {
                log::warn!("resume_rotation: locking, the keys in memory are the old ones");
                engine.key_state.clear_key().map_err(io)?;
                task_stale.store(true, Ordering::SeqCst);
                if let Err(e) = engine.close_connection() {
                    log::error!("resume_rotation: the connection was not replaced ({e})");
                }
                return Err(MemloreError::Locked);
            }
            result.map_err(account_err)?;
            // The rotation is finished: this may not report a failure.
            if let Err(e) = engine.recheck_with(&provider).await {
                log::warn!("resume_rotation: the re-pair recheck failed ({e})");
            }
            Ok(true)
        });
        // The task took the keys and the connection; the rest of a lock
        // (session, media) waits on the task, so it runs here.
        if stale.load(Ordering::SeqCst) {
            self.lock()?;
            return Err(MemloreError::Locked);
        }
        let resumed = resumed?;
        if resumed {
            self.restore_face_id();
        }
        Ok(resumed)
    }

    /// The devices of this vault as this phone last saw them, this phone
    /// included. No network: ask [`Self::refresh_devices`] for the cloud's
    /// list. `Locked` while locked.
    pub fn list_devices(&self) -> Result<Vec<DeviceFfi>, MemloreError> {
        self.require_keys()?;
        read_devices(&*self.state.lock().map_err(io)?)
    }

    /// Read the cloud's device list into the local one and return that: new
    /// peers appear, removed and revoked ones go. Ends a running sync first.
    /// `Locked` while locked, `SyncBusy` while another account action runs,
    /// `Io` without a connected cloud or after 30 seconds. Blocks: call it off
    /// the queue that `lock()` runs on, which ends it with `Locked`.
    pub fn refresh_devices(self: Arc<Self>) -> Result<Vec<DeviceFfi>, MemloreError> {
        let engine = Arc::clone(&self);
        self.run_account_task(false, DEVICES_TIMEOUT, async move {
            let provider = engine.account_provider().await?;
            let mut slots = list_device_slots(&provider)
                .await
                .map_err(|e| io(e.to_string()))?;
            let conn = engine.state.lock().map_err(io)?;
            let current_id = db::get_or_create_device_id(&conn).map_err(|e| io(e.to_string()))?;
            // Not the engine's `refresh_devices_inner`: it takes this phone's
            // name from the cloud, which undoes a rename that no sync has
            // uploaded yet. This phone's own row is the newer one.
            // TODO(later): fix the engine's, see docs/LATER.md ("Mobile M2d notes").
            let known = read_devices(&conn)?;
            if known.iter().any(|device| device.is_current) {
                slots.retain(|slot| slot.device_id != current_id);
            }
            merge_device_slots_into_local(&conn, &slots, &current_id);
            read_devices(&conn)
        })
    }

    /// Name this phone. Stored trimmed; the other devices see it after the
    /// next sync (no network here). `Locked` while locked, `Format` for a
    /// name that is blank, over 80 characters or over 128 bytes.
    pub fn rename_this_device(&self, name: String) -> Result<(), MemloreError> {
        self.require_keys()?;
        let conn = self.state.lock().map_err(io)?;
        let devices = db::list_devices(&conn).map_err(|e| io(e.to_string()))?;
        let this_phone = devices
            .iter()
            .find(|device| device.is_current)
            .ok_or(MemloreError::NotFound)?;
        rename_device_inner(&conn, &this_phone.device_id, &name).map_err(account_err)?;
        // The engine marks it only while a sync or a rotation is on.
        db::set_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY, "1").map_err(|e| io(e.to_string()))
    }

    /// Take the peer `device_id` off the device list, here and in the cloud.
    /// Nothing else changes: it keeps its keys, and comes back with its next
    /// sync; [`Self::revoke_device`] cuts it off. `NotFound` for a device
    /// that is not in [`Self::list_devices`], `Io` for this phone. Otherwise
    /// as [`Self::refresh_devices`].
    pub fn remove_device(self: Arc<Self>, device_id: String) -> Result<(), MemloreError> {
        let engine = Arc::clone(&self);
        self.run_account_task(false, DEVICES_TIMEOUT, async move {
            if engine.listed_device(&device_id)?.is_current {
                return Err(io("This phone cannot be removed".to_string()));
            }
            let provider = engine.account_provider().await?;
            // As the engine's slot upload does: a live Drive session's
            // provider starts at generation 0, and the fence of a vault past
            // it would refuse the delete.
            let generation = {
                let conn = engine.state.lock().map_err(io)?;
                db::get_sync_recovery_generation(&conn).map_err(|e| io(e.to_string()))?
            };
            provider.configure_recovery_fence_authority(generation, None);
            remove_device_inner(&provider, &engine.state, &device_id)
                .await
                .map_err(account_err)
        })
    }
}

impl MemloreEngine {
    pub(crate) fn account_slot(&self) -> MutexGuard<'_, AccountSlot> {
        self.account_task.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn require_keys(&self) -> Result<(), MemloreError> {
        if self.key_state.is_initialized().map_err(io)? {
            Ok(())
        } else {
            Err(MemloreError::Locked)
        }
    }

    /// The device `id` of the local list, else `NotFound`. The engine makes a
    /// cloud path of the id without a check: only one of the list may get
    /// there.
    fn listed_device(&self, id: &str) -> Result<DeviceFfi, MemloreError> {
        read_devices(&*self.state.lock().map_err(io)?)?
            .into_iter()
            .find(|device| device.id == id)
            .ok_or(MemloreError::NotFound)
    }

    fn boot_path(&self) -> PathBuf {
        boot_file::boot_path(&self.db_path)
    }

    /// The words of an unfinished phrase reset. Take no other lock while it
    /// is held.
    pub(crate) fn reset_phrase(&self) -> MutexGuard<'_, Option<Zeroizing<String>>> {
        self.reset_phrase.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Forget the words of a phrase reset once a rotation job holds them: they
    /// are, or will be, the vault's phrase, and must never be handed out again
    /// as new ones. Asked after a failed reset, by `lock()` while the database
    /// is still open, at an unlock and when a resume starts. Takes the
    /// connection, then the words, never both.
    pub(crate) fn forget_reset_phrase_of_a_job(&self) {
        let stashed = {
            let Ok(conn) = self.state.lock() else {
                return;
            };
            db::get_rotation_recovery_stash(&conn)
        };
        match stashed {
            Ok(stashed) => {
                let stashed = stashed.map(Zeroizing::new);
                let mut held = self.reset_phrase();
                if stashed.is_some() && *held == stashed {
                    *held = None;
                }
            }
            Err(e) => log::warn!("phrase reset: the rotation job was not read ({e})"),
        }
    }

    /// The check every rotation needs first: the engine wraps the new keys
    /// under this password and makes it the vault's. Only inside the account
    /// task or under an [`AccountCall`], where no password change can come
    /// between.
    fn verify_current_password(&self, password: &Zeroizing<String>) -> Result<(), MemloreError> {
        // Too short to be the vault's.
        validate_password_length(password).map_err(|_| MemloreError::WrongPassword)?;
        verify_rotation_password(&self.state, password).map_err(account_err)
    }

    /// Wrap the rotated keys for Face ID again, if it was on: one prompt. On
    /// the calling thread, not in the account task: a prompt nobody answers
    /// must not hold up `lock()`.
    fn restore_face_id(&self) {
        // Keeps the others off the boot file. When one of them was faster,
        // Face ID stays off: the rotation dropped its wrap.
        let Ok(_call) = self.begin_account_call() else {
            log::warn!("rotation: Face ID was not restored, another account action runs");
            return;
        };
        if self.require_keys().is_ok() {
            restore_biometric_after_rotation(
                &self.db_path,
                &self.state,
                &self.key_state,
                &self.hooks,
            );
        }
    }

    fn has_rotation_job(&self) -> Result<bool, String> {
        db::has_active_rotation_job(&*self.state.lock()?).map_err(|e| e.to_string())
    }

    /// Whether the keys are loaded and their master is not the one of
    /// `fingerprint` (as in a rotation job).
    fn holds_other_master(&self, fingerprint: &str) -> bool {
        self.key_state
            .with_master(|master| Ok(hex::encode(key_fingerprint(master)) != fingerprint))
            // The only error: no keys are loaded.
            .unwrap_or(false)
    }

    /// Start a call that rewrites the boot file, the keys or the cloud
    /// connection on its caller's thread: `SyncBusy` while an account task or a
    /// transfer runs, and none starts until the returned claim is dropped. Such
    /// calls do not exclude each other, and `lock()` does not wait for them.
    pub(crate) fn begin_account_call(&self) -> Result<AccountCall<'_>, MemloreError> {
        let mut slot = self.account_slot();
        if slot.task_running() || slot.transfer_running() {
            return Err(MemloreError::SyncBusy);
        }
        slot.calls += 1;
        Ok(AccountCall(self))
    }

    /// [`Self::begin_account_call`] that is refused beside another such call
    /// too. An aborted task cannot hold it for good: the abort lands at the
    /// task's next await, and between two awaits it does local work only.
    // One exception, a folder provider read that blocks on a file iCloud has
    // not downloaded: see docs/LATER.md (`awaitDownloads`).
    fn begin_sole_account_call(&self) -> Result<AccountCall<'_>, MemloreError> {
        let mut slot = self.account_slot();
        if slot.taken() {
            return Err(MemloreError::SyncBusy);
        }
        slot.calls += 1;
        Ok(AccountCall(self))
    }

    /// Under the held account `slot`: refuse when it is taken (`SyncBusy`) or
    /// the vault is locked, end the phone's own sync, and take the
    /// single-sync guard, with one retry for another holder.
    pub(crate) fn begin_exclusive(
        &self,
        slot: &AccountSlot,
    ) -> Result<SyncInProgressGuard, MemloreError> {
        if slot.taken() {
            return Err(MemloreError::SyncBusy);
        }
        if !self.key_state.is_initialized().map_err(io)? {
            return Err(MemloreError::Locked);
        }
        // Held until the guard is taken: no new sync gets in between.
        let _sync_slot = self.cancel_sync_and_wait();
        SyncInProgressGuard::try_acquire()
            .or_else(|| {
                std::thread::sleep(GUARD_RETRY_WAIT);
                SyncInProgressGuard::try_acquire()
            })
            .ok_or(MemloreError::SyncBusy)
    }

    /// Run `fut` as the one account task on the FFI runtime, holding the
    /// single-sync guard, and block the calling thread until it ends. The
    /// phone's own sync is ended first. `SyncBusy` when the account slot or
    /// the guard is taken, `Locked` when the vault is locked or a `lock()`
    /// ends the task, `Io` after `timeout` (which aborts it). Nothing in
    /// `fut` may call `block_on`. `rotation`: the task works on this phone's
    /// key rotation, which is then not reported as pending while it runs.
    ///
    /// As in `spawn_sync_task`, the key check, the spawn and the stored
    /// handle happen under the slot's mutex, which `lock()` holds from the
    /// abort to the key clear: a task either starts before the lock and is
    /// aborted, or finds the keys gone. The wait holds no mutex, so `lock()`
    /// can reach the handle. `sync_cancel` leaves the task alone.
    ///
    /// The sync observer gets a status once the task has ended, unless the
    /// vault is locked now: an unlock reads it again anyway.
    pub(crate) fn run_account_task<T: Send + 'static>(
        self: &Arc<Self>,
        rotation: bool,
        timeout: Duration,
        fut: impl Future<Output = Result<T, MemloreError>> + Send + 'static,
    ) -> Result<T, MemloreError> {
        let runtime = runtime()?;
        let mut task = {
            let mut slot = self.account_slot();
            let guard = self.begin_exclusive(&slot)?;
            let mark = rotation.then(|| RotationMark::new(self));
            let task = runtime.spawn(async move {
                let _held = (guard, mark);
                fut.await
            });
            slot.task = Some(task.abort_handle());
            task
        };
        // `None`: timed out.
        let ended = runtime.block_on(async {
            if let Ok(ended) = tokio::time::timeout(timeout, &mut task).await {
                return Some(ended);
            }
            task.abort();
            // A result that made it just before the abort still counts.
            match tokio::time::timeout(TIMEOUT_END_WAIT, &mut task).await {
                Ok(Ok(result)) => Some(Ok(result)),
                _ => None,
            }
        });
        // A `lock()` that ended the task holds the slot to the key clear:
        // `Locked` is only answered once the keys are gone.
        drop(self.account_slot());
        let locked = !self.key_state.is_initialized().map_err(io)?;
        self.send_sync_status(runtime);
        match ended {
            Some(Ok(Ok(value))) => Ok(value),
            _ if locked => Err(MemloreError::Locked),
            Some(Ok(Err(e))) => Err(e),
            Some(Err(e)) if e.is_cancelled() => Err(MemloreError::Locked),
            Some(Err(_)) => Err(io("The account action failed".to_string())),
            None => Err(io("The account action took too long".to_string())),
        }
    }

    /// Tell the sync observer the status as of now, on a runtime thread and
    /// never on this one (the caller's queue). Nothing while locked. Hold no
    /// slot.
    fn send_sync_status(&self, runtime: &Runtime) {
        let Some(observer) = self.sync_report.observer() else {
            return;
        };
        match self.sync_status() {
            Ok(status) => drop(runtime.spawn_blocking(move || observer.on_status(status))),
            Err(MemloreError::Locked) => {}
            Err(e) => log::warn!("account task: the sync status was not read ({e})"),
        }
    }

    /// Abort the running account task, if any, and wait up to
    /// [`ACCOUNT_CANCEL_WAIT`] for it to end. Returns the held slot: no
    /// account task and no password change starts until the caller drops it
    /// (`lock()` keeps it to the key clear). A password change holds the slot
    /// itself, so this first waits for its local work.
    pub(crate) fn end_account_task(&self) -> MutexGuard<'_, AccountSlot> {
        let slot = self.account_slot();
        if let Some(task) = &slot.task {
            task.abort();
            let deadline = Instant::now() + ACCOUNT_CANCEL_WAIT;
            while !task.is_finished() {
                if Instant::now() >= deadline {
                    log::error!(
                        "the account task did not end within {ACCOUNT_CANCEL_WAIT:?} of its abort"
                    );
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        slot
    }

    /// What every unlock (password, Face ID, recovery) runs once the keys are
    /// loaded. Never fails it.
    pub(crate) fn finish_unlock(&self) {
        if let Err(e) = discard_orphaned_rotation_job_if_any(&self.state) {
            log::warn!("unlock: the check for a dead rotation job failed ({e})");
        }
        self.forget_reset_phrase_of_a_job();
        self.prepare_media_dir();
        self.rearm_sync_on_launch();
    }

    fn mark_keyring_dirty_if_connected(&self) -> Result<(), String> {
        let conn = self.state.lock()?;
        let connected = db::get_setting(&conn, "sync_connected").map_err(|e| e.to_string())?;
        if connected.as_deref() == Some("true") {
            db::set_setting(&conn, db::KEYRING_DIRTY_KEY, "1").map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    use memlore_engine::sync::cloud_config::configured_cloud_provider;
    use memlore_engine::sync::force_re_pair::{
        detect_force_re_pair, get_force_re_pair_status_inner, ForceRePairCheck,
    };
    use memlore_engine::sync::guard::{is_sync_in_progress, SyncInProgressGuard};
    use memlore_engine::sync::rotation::rotate::rotate_keys;
    use memlore_engine::sync::rotation::{publish_keyring, RecoverySource};
    use memlore_engine::AppState;

    use super::*;
    use crate::drive::ConnectOutcomeFfi;
    use crate::sync::test_support::{
        cloud_tree, connect_folder, device_id, engine_at, serial, sync_and_wait, DesktopRole,
    };
    use crate::sync::{SyncBlockedFfi, SyncObserver, SyncPhaseFfi, SyncStatusFfi};
    use crate::tests::write_text;
    use crate::StartupModeFfi;

    const OLD: &str = "password12";
    const NEW: &str = "password34";

    fn boot_path(dir: &Path) -> std::path::PathBuf {
        boot_file::boot_path(&dir.join("memlore.db"))
    }

    /// Keep only the boot file's lines for which `keep` holds.
    fn filter_boot_file(dir: &Path, keep: impl Fn(&str) -> bool) {
        let path = boot_path(dir);
        let text = std::fs::read_to_string(&path).unwrap();
        let kept: Vec<&str> = text.lines().filter(|line| keep(line)).collect();
        assert_ne!(kept.len(), text.lines().count(), "no line was removed");
        std::fs::write(&path, kept.join("\n") + "\n").unwrap();
    }

    /// Make every write of the boot file fail until the returned directory is
    /// removed: `boot_file::save` writes a file of that name first.
    fn block_boot_file(dir: &Path) -> PathBuf {
        let blocker = boot_path(dir).with_extension("boot.tmp");
        std::fs::create_dir(&blocker).unwrap();
        blocker
    }

    fn body(engine: &MemloreEngine, id: &str) -> Option<String> {
        engine.get_entry(id.to_string()).unwrap().content_text
    }

    fn keyring_dirty(engine: &MemloreEngine) -> bool {
        db::get_setting(&engine.state.lock().unwrap(), db::KEYRING_DIRTY_KEY)
            .unwrap()
            .is_some()
    }

    /// Change the password while another thread keeps reading entries, as
    /// the media queues do. Fails, rather than hangs, on a deadlock.
    fn change_while_reading(engine: &Arc<MemloreEngine>) -> Result<(), MemloreError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (reading, first_read) = mpsc::channel();
        let (reader, stopped) = (Arc::clone(engine), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                reader.entry_count().unwrap();
                let _ = reading.send(());
            }
        });
        first_read.recv().unwrap();
        let (done, changed) = mpsc::channel();
        let writer = Arc::clone(engine);
        std::thread::spawn(move || done.send(writer.change_password(OLD.into(), NEW.into())));
        let result = changed
            .recv_timeout(Duration::from_secs(60))
            .expect("the password change and a data call deadlocked");
        stop.store(true, Ordering::SeqCst);
        result
    }

    /// A password change replaces the old password for good, keeps the
    /// entries and turns Face ID off. On a connected vault it only marks the
    /// keyring, and the next sync uploads it. A refused change changes
    /// nothing.
    #[test]
    fn a_changed_password_replaces_the_old_one_and_the_next_sync_uploads_the_keyring() {
        let _serial = serial();
        let cloud = tempfile::TempDir::new().unwrap();
        let dir = tempfile::TempDir::new().unwrap();
        let engine = engine_at(dir.path(), Arc::default());
        engine.create_vault(OLD.to_string()).unwrap();
        let id = engine.create_entry("Kept".to_string(), None).unwrap();
        write_text(&engine, &id, "kept body");
        engine.enable_biometric().unwrap();
        connect_folder(&engine, cloud.path(), "change-password").unwrap();
        assert_eq!(sync_and_wait(&engine).phase, SyncPhaseFfi::Synced);
        assert!(!keyring_dirty(&engine));

        let boot = std::fs::read(boot_path(dir.path())).unwrap();
        assert!(matches!(
            engine.change_password("wrong-password".into(), NEW.into()),
            Err(MemloreError::WrongPassword)
        ));
        assert!(matches!(
            engine.change_password(OLD.into(), "short".into()),
            Err(MemloreError::Format { .. })
        ));
        {
            let _sync = SyncInProgressGuard::try_acquire().expect("a sync holds the guard");
            assert!(matches!(
                engine.change_password(OLD.into(), NEW.into()),
                Err(MemloreError::SyncBusy)
            ));
        }
        assert!(std::fs::read(boot_path(dir.path())).unwrap() == boot);
        assert!(engine.is_biometric_unlock_enabled() && !keyring_dirty(&engine));

        let cloud_before = cloud_tree(cloud.path());
        change_while_reading(&engine).unwrap();
        assert!(!engine.is_biometric_unlock_enabled(), "Face ID stayed on");
        assert!(keyring_dirty(&engine), "the keyring is not marked");
        assert!(
            cloud_tree(cloud.path()) == cloud_before,
            "the change itself wrote to the cloud"
        );
        let status = sync_and_wait(&engine);
        assert_eq!(status.phase, SyncPhaseFfi::Synced, "{status:?}");
        assert!(!keyring_dirty(&engine), "the sync left the flag");

        engine.lock().unwrap();
        assert!(matches!(
            engine.change_password(NEW.into(), OLD.into()),
            Err(MemloreError::Locked)
        ));
        assert!(matches!(
            engine.unlock(OLD.to_string()),
            Err(MemloreError::WrongPassword)
        ));
        engine.unlock(NEW.to_string()).unwrap();
        assert_eq!(body(&engine, &id).as_deref(), Some("kept body"));
    }

    /// The phrase opens a locked vault, and one whose boot file lost every
    /// other way in, with no cloud configured. It ends like an unlock: the
    /// next launch asks for the new password, sync is re-armed, the media
    /// folder is there, and neither Face ID nor a second-lock reveal is left.
    #[test]
    fn the_phrase_recovers_a_locked_vault_and_a_corrupt_boot_file() {
        for corrupt in [false, true] {
            let dir = tempfile::TempDir::new().unwrap();
            let mut engine = engine_at(dir.path(), Arc::default());
            let phrase = engine.create_vault(OLD.to_string()).unwrap();
            let id = engine.create_entry("Kept".to_string(), None).unwrap();
            write_text(&engine, &id, "kept body");
            engine
                .set_second_lock_password("second-lock-pw".to_string())
                .unwrap();
            engine.enable_biometric().unwrap();
            engine.lock().unwrap();
            let mode = if corrupt {
                filter_boot_file(dir.path(), |line| {
                    !line.starts_with("wrapped_key=") && !line.starts_with("os_kek_wrapped_master=")
                });
                engine = engine_at(dir.path(), Arc::default());
                StartupModeFfi::BootFileCorrupt
            } else {
                StartupModeFfi::PasswordLocked
            };
            assert_eq!(engine.startup_mode(), mode);
            // What a lock clears anyway: only the recovery can clear these.
            engine.update_lock_session(|s| s.revealed = true);
            {
                let mut scheduler = engine.scheduler.lock().unwrap();
                scheduler.on_launch_done = true;
                scheduler.reconcile_pending = false;
            }
            assert!(!engine.media_dir().exists());

            engine
                .recover_with_phrase(phrase.clone(), NEW.to_string())
                .unwrap();
            assert_eq!(engine.startup_mode(), StartupModeFfi::PasswordLocked);
            assert_eq!(body(&engine, &id).as_deref(), Some("kept body"));
            let lock_state = engine.lock_state().unwrap();
            assert!(
                lock_state.enabled && !lock_state.revealed,
                "corrupt {corrupt}: {lock_state:?}"
            );
            assert!(!engine.is_biometric_unlock_enabled());
            assert!(engine.media_dir().is_dir(), "corrupt {corrupt}");
            {
                let scheduler = engine.scheduler.lock().unwrap();
                assert!(!scheduler.on_launch_done && scheduler.reconcile_pending);
            }

            let boot = std::fs::read(boot_path(dir.path())).unwrap();
            assert!(matches!(
                engine.recover_with_phrase(phrase, OLD.to_string()),
                Err(MemloreError::Io { .. })
            ));
            assert!(
                std::fs::read(boot_path(dir.path())).unwrap() == boot,
                "a recovery ran on an unlocked vault"
            );

            drop(engine);
            let engine = engine_at(dir.path(), Arc::default());
            assert_eq!(engine.startup_mode(), StartupModeFfi::PasswordLocked);
            assert!(matches!(
                engine.unlock(OLD.to_string()),
                Err(MemloreError::WrongPassword)
            ));
            engine.unlock(NEW.to_string()).unwrap();
            assert_eq!(body(&engine, &id).as_deref(), Some("kept body"));
        }
    }

    /// A refused recovery says why with its own code and changes no file: the
    /// vault stays locked and its password still opens it.
    #[test]
    fn a_refused_recovery_changes_no_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let engine = engine_at(dir.path(), Arc::default());
        let phrase = engine.create_vault(OLD.to_string()).unwrap();
        engine.lock().unwrap();
        let boot = std::fs::read(boot_path(dir.path())).unwrap();
        // Compares the files too, without printing them.
        let refusal = |phrase: &str, password: &str| {
            let before = cloud_tree(dir.path());
            let error = engine
                .recover_with_phrase(phrase.to_string(), password.to_string())
                .expect_err("the recovery was not refused");
            assert!(cloud_tree(dir.path()) == before, "{error:?} changed a file");
            assert!(!engine.key_state.is_initialized().unwrap());
            error
        };

        let words = |first: &str| format!("{first} {}", phrase.split_once(' ').unwrap().1);
        for (case, bad_words) in [
            ("23 words", phrase.split_once(' ').unwrap().1.to_string()),
            ("an unknown word", words("notaword")),
            ("a wrong checksum", ["abandon"; 24].join(" ")),
        ] {
            let error = refusal(&bad_words, NEW);
            assert!(
                matches!(error, MemloreError::Format { .. }),
                "{case}: {error:?}"
            );
        }
        assert!(matches!(
            refusal(&phrase, "short"),
            MemloreError::Format { .. }
        ));
        let foreign = generate_recovery_mnemonic().unwrap();
        assert!(matches!(refusal(&foreign, NEW), MemloreError::WrongPhrase));

        filter_boot_file(dir.path(), |line| !line.starts_with("recovery_wrapped="));
        assert!(matches!(
            refusal(&phrase, NEW),
            MemloreError::NoRecoverySlot
        ));
        std::fs::write(boot_path(dir.path()), "mode=unknown\n").unwrap();
        assert!(matches!(
            refusal(&phrase, NEW),
            MemloreError::BootFileUnrepairable
        ));

        std::fs::write(boot_path(dir.path()), boot).unwrap();
        engine.unlock(OLD.to_string()).unwrap();
    }

    /// A recovery that fails after the engine opened the database (here: the
    /// boot file cannot be written) closes it again, and can be repeated. Also
    /// for a boot file that has lost every other way in, which only the
    /// recovery can load.
    #[test]
    fn a_recovery_that_fails_halfway_leaves_no_open_database() {
        for corrupt in [false, true] {
            a_failed_recovery_closes_the_database(corrupt);
        }
    }

    fn database_open(engine: &MemloreEngine) -> bool {
        let conn = engine.state.lock().unwrap();
        conn.path().is_some_and(|path| !path.is_empty())
    }

    /// A lock closes the database also when the boot file is broken or gone.
    #[test]
    fn a_lock_without_a_usable_boot_file_closes_the_database() {
        for broken in [Some("mode=unknown\n"), None] {
            let dir = tempfile::TempDir::new().unwrap();
            let engine = engine_at(dir.path(), Arc::default());
            engine.create_vault(OLD.to_string()).unwrap();
            assert!(database_open(&engine));
            match broken {
                Some(text) => std::fs::write(boot_path(dir.path()), text).unwrap(),
                None => std::fs::remove_file(boot_path(dir.path())).unwrap(),
            }
            engine.lock().unwrap();
            assert!(!database_open(&engine), "{broken:?}: still open");
        }
    }

    fn a_failed_recovery_closes_the_database(corrupt: bool) {
        let dir = tempfile::TempDir::new().unwrap();
        let mut engine = engine_at(dir.path(), Arc::default());
        let phrase = engine.create_vault(OLD.to_string()).unwrap();
        let id = engine.create_entry("Kept".to_string(), None).unwrap();
        write_text(&engine, &id, "kept body");
        assert!(database_open(&engine));
        engine.lock().unwrap();
        if corrupt {
            filter_boot_file(dir.path(), |line| !line.starts_with("wrapped_key="));
            engine = engine_at(dir.path(), Arc::default());
            assert_eq!(engine.startup_mode(), StartupModeFfi::BootFileCorrupt);
        }
        assert!(!database_open(&engine));

        let blocker = block_boot_file(dir.path());
        assert!(matches!(
            engine.recover_with_phrase(phrase.clone(), NEW.to_string()),
            Err(MemloreError::Io { .. })
        ));
        assert!(!engine.key_state.is_initialized().unwrap());
        assert!(
            !database_open(&engine),
            "corrupt {corrupt}: the database stayed open while locked"
        );

        std::fs::remove_dir(&blocker).unwrap();
        engine.recover_with_phrase(phrase, NEW.to_string()).unwrap();
        assert_eq!(body(&engine, &id).as_deref(), Some("kept body"));
    }

    /// A connected phone whose account task hangs in the read of the cloud's
    /// `_meta.json`, as on a file iCloud has not downloaded: the file is a
    /// FIFO, and no byte comes until `meta` is written or dropped.
    struct HangingCall {
        engine: Arc<MemloreEngine>,
        /// The FIFO's writing end.
        meta: std::fs::File,
        /// What the file held.
        meta_bytes: Vec<u8>,
        /// The call's result: whether the cloud's keys are this phone's.
        ended: mpsc::Receiver<Result<bool, MemloreError>>,
        _dirs: [tempfile::TempDir; 2],
    }

    /// Bounds every wait of the tests below: a hang fails, never blocks.
    const TEST_WAIT: Duration = Duration::from_secs(60);

    impl HangingCall {
        /// Returns once the task is in that read.
        fn start() -> Self {
            let cloud = tempfile::TempDir::new().unwrap();
            let dir = tempfile::TempDir::new().unwrap();
            let engine = engine_at(dir.path(), Arc::default());
            engine.create_vault(OLD.to_string()).unwrap();
            connect_folder(&engine, cloud.path(), "hanging-call").unwrap();

            let mut metas = cloud_tree(cloud.path())
                .into_iter()
                .filter(|(name, _)| name.ends_with("/_meta.json"));
            let (name, meta_bytes) = metas.next().expect("no _meta.json");
            assert!(metas.next().is_none(), "more than one _meta.json");
            let path = cloud.path().join(name);
            std::fs::remove_file(&path).unwrap();
            let made = std::process::Command::new("mkfifo").arg(&path).status();
            assert!(made.unwrap().success(), "mkfifo");

            let provider = configured_cloud_provider(
                &engine.state.lock().unwrap(),
                engine.credentials.as_ref(),
            )
            .unwrap()
            .expect("no cloud provider");
            let (done, ended) = mpsc::channel();
            let (caller, task_engine) = (Arc::clone(&engine), Arc::clone(&engine));
            std::thread::spawn(move || {
                done.send(caller.run_account_task(false, 2 * TEST_WAIT, async move {
                    let check = detect_force_re_pair(&provider, &task_engine.state).await;
                    check
                        .map(|check| matches!(check, ForceRePairCheck::Verified))
                        .map_err(|_| io("the check failed".to_string()))
                }))
            });
            // Opening the writing end returns when a reader opens the FIFO.
            let (opened, writer) = mpsc::channel();
            std::thread::spawn(move || {
                opened.send(std::fs::File::options().write(true).open(path))
            });
            let meta = writer
                .recv_timeout(TEST_WAIT)
                .expect("the task did not read _meta.json")
                .unwrap();
            Self {
                engine,
                meta,
                meta_bytes,
                ended,
                _dirs: [cloud, dir],
            }
        }
    }

    /// `lock()` always wins: it ends an account task that hangs in the cloud,
    /// the call returns `Locked`, the keys are gone and the single-sync guard
    /// is free. No account task starts on the locked vault.
    #[cfg(unix)]
    #[test]
    fn lock_ends_a_hanging_account_task() {
        let _serial = serial();
        let call = HangingCall::start();
        assert!(is_sync_in_progress(), "the task does not hold the guard");

        let (done, locked) = mpsc::channel();
        let locker = Arc::clone(&call.engine);
        let started = Instant::now();
        std::thread::spawn(move || done.send(locker.lock()));
        locked
            .recv_timeout(TEST_WAIT)
            .expect("the lock hangs")
            .unwrap();
        assert!(
            started.elapsed() < ACCOUNT_CANCEL_WAIT,
            "the abort did not land"
        );
        let ended = call.ended.recv_timeout(TEST_WAIT).expect("the call hangs");
        assert!(matches!(ended, Err(MemloreError::Locked)), "{ended:?}");
        assert!(!call.engine.key_state.is_initialized().unwrap());
        assert!(!is_sync_in_progress(), "the guard is still taken");
        assert!(matches!(
            call.engine
                .run_account_task(false, TEST_WAIT, async { Ok(()) }),
            Err(MemloreError::Locked)
        ));
        // Frees the thread that reads the FIFO.
        drop(call.meta);
    }

    /// `sync_cancel`, which runs whenever the app leaves the foreground, does
    /// not end an account task. While one runs, everything else that rewrites
    /// the boot file, the keys or the connection is refused.
    #[cfg(unix)]
    #[test]
    fn sync_cancel_leaves_an_account_task_running_and_it_excludes_the_others() {
        use std::io::Write;

        let _serial = serial();
        let mut call = HangingCall::start();
        let engine = &call.engine;
        let text = String::new;
        for (name, refused) in [
            (
                "another task",
                engine.run_account_task(false, TEST_WAIT, async { Ok(()) }),
            ),
            (
                "change_password",
                engine.change_password(OLD.into(), NEW.into()),
            ),
            ("re_pair", engine.re_pair(text(), NEW.into())),
            ("recheck_re_pair", engine.recheck_re_pair().map(drop)),
            ("enable_biometric", engine.enable_biometric()),
            ("disable_biometric", engine.disable_biometric()),
            (
                "drive_connect_complete",
                engine.drive_connect_complete(text(), text()).map(drop),
            ),
            ("icloud_connect", engine.icloud_connect().map(drop)),
            ("drive_disconnect", engine.drive_disconnect()),
            (
                "recover_with_phrase",
                engine.recover_with_phrase(text(), NEW.into()),
            ),
        ] {
            assert!(
                matches!(refused, Err(MemloreError::SyncBusy)),
                "{name}: {refused:?}"
            );
        }

        engine.sync_cancel();
        call.meta.write_all(&call.meta_bytes).unwrap();
        drop(call.meta);
        let ended = call.ended.recv_timeout(TEST_WAIT).expect("the call hangs");
        assert!(matches!(ended, Ok(true)), "{ended:?}");
        // The other way round: neither a task nor a recovery starts beside one
        // of those calls (a Face ID prompt after a rotation is one).
        let held = call.engine.begin_account_call().unwrap();
        let refused = call
            .engine
            .run_account_task(false, TEST_WAIT, async { Ok(()) });
        assert!(
            matches!(refused, Err(MemloreError::SyncBusy)),
            "{refused:?}"
        );
        let refused = call.engine.recover_with_phrase(text(), NEW.into());
        assert!(
            matches!(refused, Err(MemloreError::SyncBusy)),
            "{refused:?}"
        );
        drop(held);
        call.engine
            .change_password(OLD.into(), NEW.into())
            .expect("the slot stayed taken");
    }

    /// Make the first local write after a cloud publish fail. Temporary: it
    /// goes with the connection, at the lock, or with `DROP TRIGGER killed`.
    fn fail_the_local_finalize(engine: &MemloreEngine) {
        let conn = engine.state.lock().unwrap();
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER killed BEFORE INSERT ON main.settings
             WHEN NEW.key = '{}' BEGIN SELECT RAISE(ABORT, 'killed here'); END;",
            db::CLOUD_MASTER_FINGERPRINT
        ))
        .unwrap();
    }

    /// Rotate the phone's keys up to and including the cloud publish, then
    /// die: the first local write after it fails, so the job stays active
    /// and the settings keep the old fingerprint and epoch.
    fn rotate_killed_after_the_cloud_publish(
        engine: &MemloreEngine,
        phrase: &str,
        revoked: Option<&str>,
    ) {
        let _guard = SyncInProgressGuard::try_acquire().expect("a sync holds the guard");
        let provider =
            configured_cloud_provider(&engine.state.lock().unwrap(), engine.credentials.as_ref())
                .unwrap()
                .expect("no cloud provider");
        let boot_path = boot_file::boot_path(&engine.db_path);
        let mnemonic = validate_recovery_mnemonic(phrase).unwrap();
        let published = crate::runtime().unwrap().block_on(async {
            let stash = revoked.is_none().then_some(phrase);
            let (rotation_id, ctx, epoch) = rotate_keys(
                &provider,
                &engine.state,
                &engine.key_state,
                OLD,
                revoked,
                stash,
                Some(&boot_path),
            )
            .await
            .unwrap();
            fail_the_local_finalize(engine);
            let source = match revoked {
                Some(_) => RecoverySource::Supplied(&mnemonic),
                None => RecoverySource::Stashed,
            };
            publish_keyring(
                &provider,
                &engine.state,
                rotation_id,
                &ctx,
                source,
                revoked,
                epoch,
            )
            .await
        });
        assert!(
            published.is_err_and(|e| e.contains("killed here")),
            "the rotation did not stop at the local finalize"
        );
    }

    /// Killed between the cloud publish and the local finalize, this phone's
    /// own rotation looks like a peer's: the reconcile after the unlock
    /// raises the re-pair flag. The status still says that a rotation is to
    /// be resumed, and a password change, which would make that impossible,
    /// is refused.
    #[test]
    fn an_own_rotation_killed_after_the_cloud_publish_is_pending_not_a_re_pair() {
        let _serial = serial();
        for revoked in [None, Some("revoked-peer")] {
            let is_revoke = revoked.is_some();
            let cloud = tempfile::TempDir::new().unwrap();
            let dir = tempfile::TempDir::new().unwrap();
            let engine = engine_at(dir.path(), Arc::default());
            let phrase = engine.create_vault(OLD.to_string()).unwrap();
            connect_folder(&engine, cloud.path(), "killed-rotation").unwrap();
            assert_eq!(sync_and_wait(&engine).phase, SyncPhaseFfi::Synced);
            assert_eq!(engine.pending_rotation().unwrap(), None);

            rotate_killed_after_the_cloud_publish(&engine, &phrase, revoked);
            engine.lock().unwrap();
            assert!(matches!(
                engine.pending_rotation(),
                Err(MemloreError::Locked)
            ));
            engine.unlock(OLD.to_string()).unwrap();
            assert_eq!(
                engine.pending_rotation().unwrap(),
                Some(PendingRotationFfi { is_revoke })
            );

            let status = sync_and_wait(&engine);
            assert!(
                get_force_re_pair_status_inner(&engine.state.lock().unwrap())
                    .unwrap()
                    .is_some(),
                "this state no longer looks like a peer's rotation"
            );
            assert_eq!(engine.drive_status().unwrap().blocked, None);
            assert_eq!(
                status.blocked,
                Some(SyncBlockedFfi::RotationPending { is_revoke }),
                "{status:?}"
            );
            // Not while an account task works on it; another one hides nothing.
            let seen_by_a_task = |rotation| {
                let task_engine = Arc::clone(&engine);
                engine
                    .run_account_task(rotation, TEST_WAIT, async move {
                        let status = task_engine.sync_status()?;
                        Ok((task_engine.pending_rotation()?, status.blocked))
                    })
                    .unwrap()
            };
            assert_eq!(seen_by_a_task(true), (None, None));
            assert_eq!(
                seen_by_a_task(false),
                (
                    Some(PendingRotationFfi { is_revoke }),
                    Some(SyncBlockedFfi::RotationPending { is_revoke })
                )
            );
            assert!(matches!(
                engine.change_password(OLD.into(), NEW.into()),
                Err(MemloreError::RotationPending)
            ));
            engine.lock().unwrap();
            engine.unlock(OLD.to_string()).unwrap();
        }
    }

    /// A synced phone and a desktop that joined its vault.
    struct Peers {
        phone: Arc<MemloreEngine>,
        desktop: DesktopRole,
        phrase: String,
        /// An entry both have.
        shared: String,
        cloud: tempfile::TempDir,
        dir: tempfile::TempDir,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Flow {
        Rotate,
        Reset,
        Revoke,
    }

    const FLOWS: [Flow; 3] = [Flow::Rotate, Flow::Reset, Flow::Revoke];

    impl Peers {
        fn new(session_id: &str) -> Self {
            let cloud = tempfile::TempDir::new().unwrap();
            let dir = tempfile::TempDir::new().unwrap();
            let phone = engine_at(dir.path(), Arc::default());
            let phrase = phone.create_vault(OLD.to_string()).unwrap();
            let shared = phone.create_entry("Before".to_string(), None).unwrap();
            write_text(&phone, &shared, "body before");
            connect_folder(&phone, cloud.path(), session_id).unwrap();
            assert_eq!(sync_and_wait(&phone).phase, SyncPhaseFfi::Synced);
            let desktop = DesktopRole::join(cloud.path(), &phrase, "password56");
            assert!(desktop.sync().errors.is_empty());
            Self {
                phone,
                desktop,
                phrase,
                shared,
                cloud,
                dir,
            }
        }

        /// Run `flow`. A reset changes to the words of `begin_phrase_reset`,
        /// which are asked for here.
        fn run(&self, flow: Flow, password: &str, phrase: &str) -> Result<(), MemloreError> {
            let phone = Arc::clone(&self.phone);
            let (password, phrase) = (password.to_string(), phrase.to_string());
            match flow {
                Flow::Rotate => phone.rotate_keys(password, phrase),
                Flow::Reset => {
                    // The right password: a wrong one is for the reset itself.
                    phone.begin_phrase_reset(OLD.into())?;
                    phone.reset_recovery_phrase(password)
                }
                Flow::Revoke => {
                    phone.revoke_device(device_id(&self.desktop.state), password, phrase)
                }
            }
        }

        /// The phrase that opens the vault once `flow` is through.
        fn phrase_after(&self, flow: Flow) -> String {
            match flow {
                Flow::Reset => self.phone.begin_phrase_reset(OLD.into()).unwrap(),
                Flow::Rotate | Flow::Revoke => self.phrase.clone(),
            }
        }

        fn resume(&self, password: &str, phrase: Option<&str>) -> Result<bool, MemloreError> {
            Arc::clone(&self.phone).resume_rotation(password.into(), phrase.map(str::to_string))
        }

        /// The desktop in the phone's device list.
        fn desktop_row(&self) -> Option<DeviceFfi> {
            let id = device_id(&self.desktop.state);
            let mut devices = self.phone.list_devices().unwrap().into_iter();
            devices.find(|device| device.id == id)
        }

        /// The cloud slot of the device behind `state`.
        fn slot(&self, state: &AppState) -> serde_json::Value {
            let path = self.cloud_path(&format!("devices/{}.json", device_id(state)));
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        }

        /// The one cloud file whose path ends with `suffix`.
        fn cloud_path(&self, suffix: &str) -> PathBuf {
            let mut hits = cloud_tree(self.cloud.path())
                .into_keys()
                .filter(|name| name.ends_with(suffix));
            let name = hits.next().expect("no such cloud file");
            assert!(hits.next().is_none(), "two cloud files end with {suffix}");
            self.cloud.path().join(name)
        }

        /// Everything a refused call must leave as it was. Compare it with
        /// `==` only: a failed `assert_eq!` would print it.
        #[allow(clippy::type_complexity)]
        fn everything(&self) -> (BTreeMap<String, Vec<u8>>, Vec<u8>, Vec<(String, String)>) {
            let conn = self.phone.state.lock().unwrap();
            let mut settings = conn
                .prepare("SELECT key, value FROM settings ORDER BY key")
                .unwrap();
            let settings = settings
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let boot = std::fs::read(boot_path(self.dir.path())).unwrap();
            (cloud_tree(self.cloud.path()), boot, settings)
        }

        /// The end of every rotation: nothing is pending, the phone syncs an
        /// entry it writes now, and the desktop, shut out until then, re-pairs
        /// with `phrase` (after a reset not with the old one) and reads it.
        fn assert_a_peer_reads_on(&self, phrase: &str, case: &str) {
            assert_eq!(self.phone.pending_rotation().unwrap(), None, "{case}");
            let after = self.phone.create_entry("After".to_string(), None).unwrap();
            write_text(&self.phone, &after, "body after");
            let status = sync_and_wait(&self.phone);
            assert_eq!(status.phase, SyncPhaseFfi::Synced, "{case}: {status:?}");
            assert_eq!(status.blocked, None, "{case}");

            assert!(self.desktop.try_sync().is_err(), "{case}: no re-pair");
            if phrase != self.phrase {
                assert!(
                    self.desktop.re_pair(&self.phrase, "password56").is_err(),
                    "{case}: the old phrase still joins"
                );
            }
            self.desktop.re_pair(phrase, "password56").unwrap();
            assert!(self.desktop.sync().errors.is_empty(), "{case}");
            let conn = self.desktop.state.lock().unwrap();
            for (id, text) in [(&self.shared, "body before"), (&after, "body after")] {
                let entry = db::get_entry(&conn, id).unwrap().expect("entry missing");
                assert_eq!(entry.content_text.as_deref(), Some(text), "{case}");
            }
        }
    }

    /// Rotate, reset and revoke give the vault new keys. The phone keeps its
    /// entries, its password and Face ID.
    #[test]
    fn rotate_reset_and_revoke_end_with_new_keys_a_peer_re_pairs_to() {
        let _serial = serial();
        for flow in FLOWS {
            let case = format!("{flow:?}");
            let peers = Peers::new("rotation-flows");
            peers.phone.enable_biometric().unwrap();
            let phrase = peers.phrase_after(flow);
            Arc::clone(&peers.phone).refresh_devices().unwrap();
            assert!(!peers.desktop_row().expect("no peer").is_revoked);
            peers.run(flow, OLD, &peers.phrase).unwrap();
            if flow == Flow::Reset {
                assert!(
                    peers.phone.begin_phrase_reset(OLD.into()).unwrap() != phrase,
                    "the vault's own phrase was offered as a new one"
                );
            }
            if flow == Flow::Revoke {
                let revoked = peers.desktop_row().is_some_and(|peer| peer.is_revoked);
                assert!(revoked, "not shown as revoked");
            }

            peers.phone.lock().unwrap();
            peers.phone.unlock_with_biometric().expect(&case);
            peers.phone.lock().unwrap();
            peers.phone.unlock(OLD.to_string()).unwrap();
            peers.assert_a_peer_reads_on(&phrase, &case);
        }
    }

    /// A refused action has its own code, never the engine's text, and
    /// changes nothing: not the cloud, the boot file or a setting. In
    /// particular a wrong password does not become the vault's.
    #[test]
    fn a_refused_rotation_changes_nothing() {
        let _serial = serial();
        let peers = Peers::new("refused-rotations");
        peers.phone.begin_phrase_reset(OLD.into()).unwrap();
        // A revoke takes only a device of the list.
        Arc::clone(&peers.phone).refresh_devices().unwrap();
        let refused = |case: &str, flow: Flow, password: &str, phrase: &str| {
            let before = peers.everything();
            let error = peers.run(flow, password, phrase).expect_err(case);
            assert!(
                peers.everything() == before,
                "{case}, {flow:?}: {error:?} changed something"
            );
            assert_eq!(peers.phone.pending_rotation().unwrap(), None);
            error
        };
        let foreign = generate_recovery_mnemonic().unwrap();
        for flow in FLOWS {
            for wrong in ["wrong-password", "short"] {
                let error = refused("wrong password", flow, wrong, &peers.phrase);
                assert!(
                    matches!(error, MemloreError::WrongPassword),
                    "{flow:?}: {error:?}"
                );
            }
        }
        let before = peers.everything();
        assert!(matches!(
            peers.resume("wrong-password", None),
            Err(MemloreError::WrongPassword)
        ));
        assert!(!peers.resume(OLD, None).unwrap(), "there is no rotation");
        assert!(peers.everything() == before);

        // The engine has no constant for the texts behind these cloud states.
        let edit = |file: &str, key: &str, value: serde_json::Value| {
            let path = peers.cloud_path(file);
            let original = std::fs::read(&path).unwrap();
            let mut json: serde_json::Value = serde_json::from_slice(&original).unwrap();
            json[key] = value;
            std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
            (path, original)
        };
        for flow in [Flow::Rotate, Flow::Revoke] {
            let error = refused("another vault's phrase", flow, OLD, &foreign);
            assert!(matches!(error, MemloreError::WrongPhrase), "{error:?}");
            let (path, original) =
                edit("/_meta.json", "master_fingerprint", "ab".repeat(32).into());
            let error = refused("another vault's keyring", flow, OLD, &peers.phrase);
            assert!(matches!(error, MemloreError::WrongPhrase), "{error:?}");
            std::fs::write(path, original).unwrap();
            let error = refused("no phrase", flow, OLD, "not a phrase");
            assert!(matches!(error, MemloreError::Format { .. }), "{error:?}");
        }
        for (file, key) in [
            ("control.json", Some("recovery_generation")),
            ("/_meta.json", Some("recovery_generation")),
            ("control.json", None),
        ] {
            let (path, original) = match key {
                Some(key) => edit(file, key, 7.into()),
                None => {
                    let path = peers.cloud_path(file);
                    let original = std::fs::read(&path).unwrap();
                    std::fs::remove_file(&path).unwrap();
                    (path, original)
                }
            };
            for flow in FLOWS {
                let error = refused(file, flow, OLD, &peers.phrase);
                assert!(
                    matches!(error, MemloreError::SyncBusy),
                    "{file} {key:?}, {flow:?}: {error:?}"
                );
            }
            std::fs::write(path, original).unwrap();
        }

        peers.phone.lock().unwrap();
        peers.phone.unlock(OLD.to_string()).unwrap();
        peers.run(Flow::Rotate, OLD, &peers.phrase).unwrap();
        peers.assert_a_peer_reads_on(&peers.phrase, "after the refusals");
    }

    /// Sends every status it is told.
    struct StatusChannel(mpsc::Sender<SyncStatusFfi>);

    impl SyncObserver for StatusChannel {
        fn on_progress(&self, _step: String, _done: u64, _total: u64) {}

        fn on_status(&self, status: SyncStatusFfi) {
            let _ = self.0.send(status);
        }

        fn on_entries_changed(&self) {}
    }

    /// A publish that fails in the middle leaves the rotation pending, and the
    /// observer is told. It survives a lock, blocks the sync and a password
    /// change, and is finished by a resume, which needs the same proofs.
    #[test]
    fn an_interrupted_publish_stays_pending_until_it_is_resumed() {
        let _serial = serial();
        for flow in FLOWS {
            let case = format!("{flow:?}");
            let is_revoke = flow == Flow::Revoke;
            let pending = Some(PendingRotationFfi { is_revoke });
            let peers = Peers::new("interrupted-publish");
            let phone = &peers.phone;
            Arc::clone(phone).refresh_devices().unwrap();
            phone.enable_biometric().unwrap();
            let phrase = peers.phrase_after(flow);

            let content = peers.cloud_path("/_content.json");
            let content_bytes = std::fs::read(&content).unwrap();
            std::fs::remove_file(&content).unwrap();
            std::fs::create_dir(&content).unwrap();
            let (sender, statuses) = mpsc::channel();
            phone.set_sync_observer(Arc::new(StatusChannel(sender)));
            let error = peers.run(flow, OLD, &peers.phrase).expect_err(&case);
            assert!(matches!(error, MemloreError::Io { .. }), "{error:?}");
            // The end of the phone's own sync is told first.
            let blocked = Some(SyncBlockedFfi::RotationPending { is_revoke });
            while statuses.recv_timeout(TEST_WAIT).expect("no status").blocked != blocked {}
            assert_eq!(phone.pending_rotation().unwrap(), pending);

            assert!(phone.reset_phrase().is_none(), "{case}: words still held");
            if flow == Flow::Reset {
                // As when the lock itself ends the reset, after its job row.
                *phone.reset_phrase() = Some(Zeroizing::new(phrase.clone()));
            }
            phone.lock().unwrap();
            // Asked before the unlock, which would forget them too.
            assert!(phone.reset_phrase().is_none(), "{case}: the lock kept them");
            assert!(!phone.is_biometric_unlock_enabled(), "{case}");
            phone.unlock(OLD.to_string()).unwrap();
            assert_eq!(phone.pending_rotation().unwrap(), pending);
            assert!(matches!(
                phone.change_password(OLD.into(), NEW.into()),
                Err(MemloreError::RotationPending)
            ));
            // Face ID would wrap whatever keys this unlock loaded.
            assert!(matches!(
                phone.enable_biometric(),
                Err(MemloreError::RotationPending)
            ));
            // The held words are the job's now: no new ones are handed out.
            assert!(phone.reset_phrase().is_none(), "{case}: words back");
            assert!(matches!(
                phone.begin_phrase_reset(OLD.into()),
                Err(MemloreError::RotationPending)
            ));
            assert!(matches!(
                Arc::clone(phone).rotate_keys(OLD.into(), peers.phrase.clone()),
                Err(MemloreError::RotationPending)
            ));

            std::fs::remove_dir(&content).unwrap();
            std::fs::write(&content, content_bytes).unwrap();
            let before = peers.everything();
            assert!(matches!(
                peers.resume("wrong-password", Some(&peers.phrase)),
                Err(MemloreError::WrongPassword)
            ));
            if is_revoke {
                assert!(matches!(
                    peers.resume(OLD, None),
                    Err(MemloreError::Format { .. })
                ));
                let foreign = generate_recovery_mnemonic().unwrap();
                assert!(matches!(
                    peers.resume(OLD, Some(&foreign)),
                    Err(MemloreError::WrongPhrase)
                ));
            }
            assert!(peers.everything() == before, "{case}: a refusal wrote");
            let words = is_revoke.then_some(peers.phrase.as_str());
            assert!(peers.resume(OLD, words).unwrap(), "{case}");
            peers.assert_a_peer_reads_on(&phrase, &case);
        }
    }

    /// Killed between the cloud publish and the local finalize, a rotation is
    /// finished with the password alone, and the re-pair flag it raised on
    /// this phone goes. The engine asks for no password there: the wrong one
    /// must be refused before it.
    #[test]
    fn a_rotation_killed_after_the_cloud_publish_resumes_without_a_re_pair() {
        let _serial = serial();
        let peers = Peers::new("killed-after-publish");
        let phone = &peers.phone;
        rotate_killed_after_the_cloud_publish(phone, &peers.phrase, None);
        phone.lock().unwrap();
        phone.unlock(OLD.to_string()).unwrap();
        sync_and_wait(phone);
        let flag = || get_force_re_pair_status_inner(&phone.state.lock().unwrap()).unwrap();
        assert!(flag().is_some(), "this state raises no re-pair flag");

        let before = peers.everything();
        assert!(matches!(
            peers.resume("wrong-password", None),
            Err(MemloreError::WrongPassword)
        ));
        assert!(peers.everything() == before, "a refusal wrote");
        assert!(peers.resume(OLD, None).unwrap());
        assert_eq!(flag(), None, "the resume left the re-pair flag");
        peers.assert_a_peer_reads_on(&peers.phrase, "killed after the publish");
    }

    /// Stopped after its job row and before the boot file, a rotation leaves
    /// Face ID working: that unlock reports it too.
    #[test]
    fn a_face_id_unlock_reports_a_rotation_stopped_before_the_boot_file() {
        let _serial = serial();
        let peers = Peers::new("stopped-before-boot-file");
        let phone = &peers.phone;
        phone.enable_biometric().unwrap();
        let blocker = block_boot_file(peers.dir.path());
        let stopped = peers.run(Flow::Rotate, OLD, &peers.phrase);
        assert!(matches!(stopped, Err(MemloreError::Io { .. })));
        std::fs::remove_dir(blocker).unwrap();

        phone.lock().unwrap();
        phone.unlock_with_biometric().unwrap();
        assert_eq!(
            phone.pending_rotation().unwrap(),
            Some(PendingRotationFfi { is_revoke: false })
        );
        assert!(peers.resume(OLD, None).unwrap());
        peers.assert_a_peer_reads_on(&peers.phrase, "stopped before the boot file");
    }

    /// A resume that made the local commit and failed later leaves the old
    /// keys in memory. When a resume then ends the rotation without loading
    /// the new ones, the vault must end locked: unlocked, the next password
    /// change wraps the old master, and no password opens the vault again.
    /// Two ways to end it: the first resume got through the cloud publish, so
    /// the second only has the local finalize left; or another device rotated
    /// the vault, which ends the job with an error.
    #[test]
    fn a_rotation_that_ends_on_the_old_keys_locks_the_vault() {
        let _serial = serial();
        for conflict in [false, true] {
            let peers = Peers::new("ends-on-old-keys");
            let phone = &peers.phone;
            phone.enable_biometric().unwrap();
            let blocker = block_boot_file(peers.dir.path());
            let stopped = peers.run(Flow::Rotate, OLD, &peers.phrase);
            assert!(matches!(stopped, Err(MemloreError::Io { .. })));
            std::fs::remove_dir(blocker).unwrap();
            phone.lock().unwrap();
            phone.unlock(OLD.to_string()).unwrap();
            let job = || db::find_active_rotation_job(&phone.state.lock().unwrap()).unwrap();
            let new_master = job().expect("no job").new_fingerprint;

            if conflict {
                peers.desktop.rotate("password56", &peers.phrase);
            } else {
                fail_the_local_finalize(phone);
                let failed = peers.resume(OLD, None);
                assert!(
                    matches!(&failed, Err(MemloreError::Io { msg }) if msg.contains("killed here")),
                    "{failed:?}"
                );
                let conn = phone.state.lock().unwrap();
                conn.execute_batch("DROP TRIGGER killed").unwrap();
                drop(conn);
                let meta = std::fs::read(peers.cloud_path("/_meta.json")).unwrap();
                let meta: serde_json::Value = serde_json::from_slice(&meta).unwrap();
                assert!(
                    job().is_some_and(|job| job.state == "publish_keyring")
                        && meta["master_fingerprint"] == *new_master,
                    "the first resume did not get to the cloud publish"
                );
            }
            assert!(phone.key_state.is_initialized().unwrap());

            let resumed = peers.resume(OLD, None);
            assert!(
                !phone.holds_other_master(&new_master),
                "conflict {conflict}, {resumed:?}: unlocked with the old keys"
            );
            assert!(matches!(resumed, Err(MemloreError::Locked)), "{resumed:?}");
            assert!(!phone.key_state.is_initialized().unwrap());
            assert!(!phone.is_biometric_unlock_enabled());

            phone.unlock(OLD.to_string()).unwrap();
            assert_eq!(phone.pending_rotation().unwrap(), None);
            assert!(!phone.is_biometric_unlock_enabled());
            phone.change_password(OLD.into(), NEW.into()).unwrap();
            phone.lock().unwrap();
            phone.unlock(NEW.to_string()).unwrap();
            assert_eq!(body(phone, &peers.shared).as_deref(), Some("body before"));
            if !conflict {
                peers.assert_a_peer_reads_on(&peers.phrase, "ended on the old keys");
            }
        }
    }

    /// The words of a reset stay the same until they are used or cancelled:
    /// across a lock and a failure that started nothing, so nobody confirms
    /// other words than the ones they wrote down.
    #[test]
    fn the_words_of_a_reset_survive_a_lock_but_not_a_cancel() {
        let _serial = serial();
        let peers = Peers::new("reset-words");
        let phone = &peers.phone;
        for wrong in ["wrong-password", "short"] {
            assert!(matches!(
                phone.begin_phrase_reset(wrong.into()),
                Err(MemloreError::WrongPassword)
            ));
            assert!(phone.reset_phrase().is_none(), "words without the password");
        }
        let words = phone.begin_phrase_reset(OLD.into()).unwrap();
        assert!(matches!(
            phone.begin_phrase_reset("wrong-password".into()),
            Err(MemloreError::WrongPassword)
        ));
        phone.lock().unwrap();
        assert!(matches!(
            phone.begin_phrase_reset(OLD.into()),
            Err(MemloreError::Locked)
        ));
        phone.unlock(OLD.to_string()).unwrap();
        assert!(matches!(
            Arc::clone(phone).reset_recovery_phrase("wrong-password".into()),
            Err(MemloreError::WrongPassword)
        ));
        assert!(
            phone.begin_phrase_reset(OLD.into()).unwrap() == words,
            "other words"
        );

        phone.cancel_phrase_reset().unwrap();
        let before = peers.everything();
        assert!(matches!(
            Arc::clone(phone).reset_recovery_phrase(OLD.into()),
            Err(MemloreError::Format { .. })
        ));
        assert!(peers.everything() == before, "a cancelled reset wrote");
        let new_words = phone.begin_phrase_reset(OLD.into()).unwrap();
        assert!(new_words != words, "the cancelled words came back");

        Arc::clone(phone).reset_recovery_phrase(OLD.into()).unwrap();
        peers.assert_a_peer_reads_on(&new_words, "reset after a cancel");
        phone.begin_phrase_reset(OLD.into()).unwrap();
        phone.delete_vault(OLD.to_string()).unwrap();
        assert!(
            phone.reset_phrase().is_none(),
            "the words outlived the vault"
        );
    }

    /// A peer's name cannot reorder or blank out its line in the list.
    #[test]
    fn a_hostile_device_name_is_shown_without_its_controls() {
        let bidi = "\u{61c}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\
                    \u{2066}\u{2067}\u{2068}\u{2069}";
        for (name, shown) in [
            (format!("Mac{bidi}Book\n\u{7f}\u{9b} Pro\0"), "MacBook Pro"),
            (format!(" {bidi}\r\n\t "), "\u{e9}1234567"),
            (
                "\u{200b}\u{200c}\u{200d}\u{2060}\u{feff}".to_string(),
                "\u{e9}1234567",
            ),
            (
                "\u{ad}\u{2028}\u{2029}\u{2061}\u{2064}\u{2800}\u{3164}".to_string(),
                "\u{e9}1234567",
            ),
            (
                "M\u{e1}y c\u{1ee7}a Thi".to_string(),
                "M\u{e1}y c\u{1ee7}a Thi",
            ),
        ] {
            assert_eq!(shown_device_name(&name, "\u{e9}123456789"), shown);
        }
    }

    /// A refresh finds the desktop that joined, with its slot's times in
    /// milliseconds, and drops it again once its slot is gone.
    #[test]
    fn a_refresh_of_the_device_list_finds_a_joined_peer() {
        let _serial = serial();
        let peers = Peers::new("refresh-devices");
        let alone = peers.phone.list_devices().unwrap();
        assert!(alone.len() == 1 && alone[0].is_current, "{alone:?}");

        let slot = peers.slot(&peers.desktop.state);
        let ms = |key: &str| slot[key].as_i64().unwrap() * 1000;
        let devices = Arc::clone(&peers.phone).refresh_devices().unwrap();
        assert_eq!(devices, peers.phone.list_devices().unwrap());
        assert_eq!(devices.len(), 2, "{devices:?}");
        assert!(devices.contains(&alone[0]), "{devices:?}");
        assert_eq!(
            peers.desktop_row(),
            Some(DeviceFfi {
                id: device_id(&peers.desktop.state),
                name: "Desktop".to_string(),
                created_at_ms: ms("created_at"),
                last_seen_ms: ms("last_seen_at"),
                is_current: false,
                is_revoked: false,
            })
        );

        let slot = format!("devices/{}.json", device_id(&peers.desktop.state));
        std::fs::remove_file(peers.cloud_path(&slot)).unwrap();
        let devices = Arc::clone(&peers.phone).refresh_devices().unwrap();
        assert_eq!(devices, alone);

        peers.phone.lock().unwrap();
        assert!(matches!(
            peers.phone.list_devices(),
            Err(MemloreError::Locked)
        ));
    }

    /// A rename writes nothing to the cloud, survives a refresh of the list,
    /// which still finds the old name there, and is uploaded by the next sync.
    /// A name the engine refuses is `Format` and changes nothing.
    #[test]
    fn a_rename_of_this_phone_reaches_the_cloud_with_the_next_sync() {
        let _serial = serial();
        let peers = Peers::new("rename-device");
        let phone = &peers.phone;
        let name = || {
            let mut devices = phone.list_devices().unwrap().into_iter();
            devices.find(|device| device.is_current).unwrap().name
        };
        let dirty = || {
            db::get_setting(&phone.state.lock().unwrap(), db::DEVICE_SLOT_DIRTY_KEY)
                .unwrap()
                .is_some()
        };
        let old_name = name();
        assert!(!dirty());
        for refused in ["x".repeat(81), "\u{20ac}".repeat(43), " \t ".to_string()] {
            let bytes = refused.len();
            let result = phone.rename_this_device(refused);
            assert!(
                matches!(result, Err(MemloreError::Format { .. })),
                "{bytes} bytes: {result:?}"
            );
        }
        assert!(name() == old_name && !dirty(), "a refused name was stored");

        let cloud_before = cloud_tree(peers.cloud.path());
        phone.rename_this_device("  Pocket  ".to_string()).unwrap();
        assert_eq!(name(), "Pocket");
        assert!(dirty(), "the slot is not marked for upload");
        Arc::clone(phone).refresh_devices().unwrap();
        assert_eq!(name(), "Pocket", "the refresh undid the rename");
        assert!(
            cloud_tree(peers.cloud.path()) == cloud_before,
            "the rename or the refresh wrote to the cloud"
        );

        assert_eq!(sync_and_wait(phone).phase, SyncPhaseFfi::Synced);
        assert_eq!(peers.slot(&phone.state)["name"], "Pocket");
        assert!(!dirty(), "the sync left the mark");
    }

    /// A removed peer is off the list and its slot gone, and that is all: no
    /// key changes, so it still syncs without a re-pair. While a recovery on
    /// another device has moved the cloud ahead, nothing is removed.
    #[test]
    fn a_removed_peer_loses_its_slot_and_keeps_the_keys() {
        let _serial = serial();
        let peers = Peers::new("remove-device");
        let phone = &peers.phone;
        Arc::clone(phone).refresh_devices().unwrap();
        let slot = peers.cloud_path(&format!("devices/{}.json", device_id(&peers.desktop.state)));
        let control = peers.cloud_path("control.json");
        let control_bytes = std::fs::read(&control).unwrap();
        let mut ahead: serde_json::Value = serde_json::from_slice(&control_bytes).unwrap();
        ahead["recovery_generation"] = (ahead["recovery_generation"].as_u64().unwrap() + 1).into();
        std::fs::write(&control, serde_json::to_vec(&ahead).unwrap()).unwrap();
        let before = peers.everything();
        let refused = Arc::clone(phone).remove_device(device_id(&peers.desktop.state));
        assert!(
            matches!(refused, Err(MemloreError::Io { .. })),
            "{refused:?}"
        );
        assert!(peers.everything() == before && slot.exists());
        assert!(peers.desktop_row().is_some(), "off the list, not removed");
        std::fs::write(&control, control_bytes).unwrap();

        let mut cloud = cloud_tree(peers.cloud.path());
        Arc::clone(phone)
            .remove_device(device_id(&peers.desktop.state))
            .unwrap();
        assert!(!slot.exists(), "the slot is still there");
        assert_eq!(peers.desktop_row(), None);
        cloud.retain(|name, _| !slot.ends_with(name));
        assert!(
            cloud_tree(peers.cloud.path()) == cloud,
            "more than the slot changed in the cloud"
        );
        assert_eq!(phone.pending_rotation().unwrap(), None);

        let after = phone.create_entry("After".to_string(), None).unwrap();
        write_text(phone, &after, "body after");
        assert_eq!(sync_and_wait(phone).phase, SyncPhaseFfi::Synced);
        assert!(peers.desktop.sync().errors.is_empty());
        let conn = peers.desktop.state.lock().unwrap();
        let entry = db::get_entry(&conn, &after).unwrap().expect("not pulled");
        assert_eq!(entry.content_text.as_deref(), Some("body after"));
    }

    /// This phone can neither remove nor revoke itself, and an id that is not
    /// on the list (one that is a path included) reaches no cloud file.
    #[test]
    fn this_phone_and_unknown_devices_cannot_be_removed() {
        let _serial = serial();
        let peers = Peers::new("refused-removals");
        let phone = &peers.phone;
        let this_phone = device_id(&phone.state);
        let before = peers.everything();
        let remove = |id: &str| Arc::clone(phone).remove_device(id.to_string());
        assert!(matches!(remove(&this_phone), Err(MemloreError::Io { .. })));
        let revoke = |id: &str| {
            Arc::clone(phone).revoke_device(id.to_string(), OLD.into(), peers.phrase.clone())
        };
        assert!(matches!(revoke(&this_phone), Err(MemloreError::Io { .. })));
        for unknown in ["../_meta", "00000000-0000-4000-8000-000000000000", ""] {
            for refused in [remove(unknown), revoke(unknown)] {
                assert!(
                    matches!(refused, Err(MemloreError::NotFound)),
                    "{unknown:?}: {refused:?}"
                );
            }
        }
        assert!(peers.everything() == before, "a refusal changed something");
        assert_eq!(phone.pending_rotation().unwrap(), None);
        assert_eq!(phone.list_devices().unwrap().len(), 1);
    }

    const LIVE_PASSWORD: &str = "12345678";

    /// The one line format of [`live_peer`]. Never pass it a secret.
    fn say(line: &str) {
        println!("live_peer: {line}");
    }

    /// The epoch the shared folder's keyring is at, for the status lines.
    fn live_epoch(sync_dir: &Path) -> String {
        cloud_tree(sync_dir)
            .into_iter()
            .find(|(name, _)| name.ends_with("/_meta.json"))
            .and_then(|(_, bytes)| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .map_or("unknown".to_string(), |meta| meta["epoch"].to_string())
    }

    /// One sync, whose outcome is said; whether it was clean.
    fn live_sync(engine: &Arc<MemloreEngine>, sync_dir: &Path) -> bool {
        let status = sync_and_wait(engine);
        say(&format!(
            "sync: {:?}, blocked: {:?}, error: {:?}, waiting to be pushed: {}, epoch {}",
            status.phase,
            status.blocked,
            status.error,
            status.pending_count,
            live_epoch(sync_dir)
        ));
        status.phase == SyncPhaseFfi::Synced && status.blocked.is_none()
    }

    /// Write an entry and sync it to the shared folder.
    fn live_entry(engine: &Arc<MemloreEngine>, sync_dir: &Path, title: &str) {
        let id = engine.create_entry(title.to_string(), None).unwrap();
        write_text(engine, &id, &format!("Body of: {title}"));
        say(&format!("wrote \"{title}\""));
        assert!(live_sync(engine, sync_dir), "the entry was not synced");
    }

    /// The words in `path`. The error never shows them.
    fn live_phrase(path: &Path) -> String {
        let words = std::fs::read_to_string(path);
        let words = words.unwrap_or_else(|e| panic!("{} was not read: {e}", path.display()));
        words.trim().to_string()
    }

    fn live_device(device: &DeviceFfi) -> String {
        let id: String = device.id.chars().take(8).collect();
        let this_phone = if device.is_current {
            ", this phone"
        } else {
            ""
        };
        let state = if device.is_revoked {
            "revoked"
        } else {
            "not revoked"
        };
        format!("device \"{}\" {id}, {state}{this_phone}", device.name)
    }

    /// Not a test of its own: the phone's side of a manual run against a real
    /// desktop app. Each call does the step `MEMLORE_LIVE_PEER_STEP` (`create`,
    /// `sync`, `rotate`, `reset`, `revoke`) in `MEMLORE_LIVE_PEER_DIR`, an
    /// existing scratch folder: `sync/` is the shared sync folder, `phone/`
    /// this phone's vault, and `phrase.txt` and `phrase-new.txt` hold the
    /// words to type on the desktop. Delete the folder afterwards.
    #[test]
    #[ignore = "one step of a manual run against a desktop app; see the doc comment"]
    fn live_peer() {
        let _serial = serial();
        let var =
            |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name} to run this"));
        let step = var("MEMLORE_LIVE_PEER_STEP");
        assert!(
            ["create", "sync", "rotate", "reset", "revoke"].contains(&step.as_str()),
            "MEMLORE_LIVE_PEER_STEP is not a step: {step}"
        );
        // Absolute: the vault keeps the path of `sync/`.
        let dir = std::fs::canonicalize(var("MEMLORE_LIVE_PEER_DIR"))
            .expect("MEMLORE_LIVE_PEER_DIR is not an existing directory");
        let (sync_dir, phone_dir) = (dir.join("sync"), dir.join("phone"));
        let (phrase_file, new_phrase_file) = (dir.join("phrase.txt"), dir.join("phrase-new.txt"));

        if step == "create" {
            assert!(!phone_dir.exists(), "phone/ exists: use an empty folder");
            std::fs::create_dir_all(&sync_dir).unwrap();
            let used = std::fs::read_dir(&sync_dir).unwrap().next().is_some();
            assert!(!used, "sync/ is not empty: use an empty folder");
            let phone = engine_at(&phone_dir, Arc::default());
            let phrase = phone.create_vault(LIVE_PASSWORD.to_string()).unwrap();
            std::fs::write(&phrase_file, phrase).unwrap();
            let connected = connect_folder(&phone, &sync_dir, "live-peer").unwrap();
            assert_eq!(connected, ConnectOutcomeFfi::Connected);
            say("created and connected the vault, wrote phrase.txt");
            live_entry(&phone, &sync_dir, "From the phone 1");
            return;
        }

        assert!(phone_dir.is_dir(), "no phone/ yet: run the step create");
        let phone = engine_at(&phone_dir, Arc::default());
        phone.unlock(LIVE_PASSWORD.to_string()).unwrap();
        say(&format!("unlocked, epoch {}", live_epoch(&sync_dir)));
        match step.as_str() {
            "sync" => {
                let clean = live_sync(&phone, &sync_dir);
                let page = phone.list_entries(None, 1).unwrap();
                say(&format!("{} entries", page.total));
                for entry in page.items {
                    say(&format!("entry {:?}", entry.title.unwrap_or_default()));
                }
                for device in Arc::clone(&phone).refresh_devices().unwrap() {
                    say(&live_device(&device));
                }
                say(&format!(
                    "pending rotation: {:?}",
                    phone.pending_rotation().unwrap()
                ));
                assert!(clean, "the sync did not end clean");
            }
            "rotate" => {
                Arc::clone(&phone)
                    .rotate_keys(LIVE_PASSWORD.into(), live_phrase(&phrase_file))
                    .unwrap();
                say("rotated the keys");
                assert!(live_sync(&phone, &sync_dir), "no sync after the rotation");
                live_entry(&phone, &sync_dir, "From the phone 2 (after rotate)");
            }
            "reset" => {
                let words = phone.begin_phrase_reset(LIVE_PASSWORD.into()).unwrap();
                std::fs::write(&new_phrase_file, words).unwrap();
                if let Err(e) = Arc::clone(&phone).reset_recovery_phrase(LIVE_PASSWORD.into()) {
                    let pending = phone.pending_rotation().unwrap();
                    if pending.is_none() {
                        // The vault never took them.
                        std::fs::remove_file(&new_phrase_file).unwrap();
                    }
                    panic!("the reset failed: {e:?}, pending rotation: {pending:?}");
                }
                say("reset the recovery phrase, wrote phrase-new.txt");
                assert!(live_sync(&phone, &sync_dir), "no sync after the reset");
                live_entry(&phone, &sync_dir, "From the phone 3 (after reset)");
            }
            "revoke" => {
                let devices = Arc::clone(&phone).refresh_devices().unwrap();
                let others: Vec<&DeviceFfi> = devices
                    .iter()
                    .filter(|device| !device.is_current && !device.is_revoked)
                    .collect();
                let [peer] = others[..] else {
                    panic!(
                        "revoke needs exactly one other device that is not revoked, there are {}",
                        others.len()
                    );
                };
                let words = if new_phrase_file.exists() {
                    live_phrase(&new_phrase_file)
                } else {
                    live_phrase(&phrase_file)
                };
                Arc::clone(&phone)
                    .revoke_device(peer.id.clone(), LIVE_PASSWORD.into(), words)
                    .unwrap();
                say(&format!("revoked the device \"{}\"", peer.name));
                assert!(live_sync(&phone, &sync_dir), "no sync after the revoke");
                live_entry(&phone, &sync_dir, "From the phone 4 (after revoke)");
            }
            _ => unreachable!("checked above"),
        }
    }
}

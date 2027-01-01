//! The one transfer: an import or an export. It runs on the thread of its
//! caller (its work is blocking file I/O, which an abort of a task does not
//! end), in the slot of the account actions (`account.rs`), and holds the
//! single-sync guard to its end: no sync, no key rotation and no other
//! transfer runs beside it.
//!
//! It takes the vault per step ([`TransferVault`]), so a `lock()` waits for one
//! step, not for the job. A stopped job cannot go on after a quick unlock: its
//! cancel flag is its own and is never reset.
//!
//! Nothing the engine says of an import or export reaches Swift: its texts hold
//! paths, titles and ids. [`transfer_err`] makes codes of them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use memlore_engine::db::{self, LockedView};
use memlore_engine::ops::backup::{format_iso8601_utc, ExportSummary};
use memlore_engine::ops::export::{
    export_preview, export_selection_after_catchup_guard, ExportJob, ExportSelection,
    TransferProgress, SYNC_CATCHUP_INCOMPLETE_ERROR,
};
use memlore_engine::ops::import::{
    import_data_in_steps, ImportEnv, ImportFormat, ImportSteps, ImportSummary,
};
use memlore_engine::ops::transfer::{
    TransferControl, TransferLimits, VaultAccess, TRANSFER_CANCELLED,
};
use memlore_engine::sync::guard::SyncInProgressGuard;
use memlore_engine::sync::schedule::unix_now_s;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::account::AccountSlot;
use crate::media::ExportMedia;
use crate::{format_err, io, require_listed_journal, MemloreEngine, MemloreError, Scope};

/// How long `lock()` waits for a stopped transfer before it clears the keys
/// anyway. A step takes far less; one read of a file can take longer.
pub(crate) const TRANSFER_CANCEL_WAIT: Duration = Duration::from_secs(10);

/// How many entries an import writes while it holds the vault.
const ENTRIES_PER_STEP: usize = 25;

/// The shortest time between two calls of a [`TransferObserver`].
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// How the engine's error of a call without keys ends.
const LOCKED_ERROR: &str = "app is locked";

/// How the engine's error of a transfer without room begins.
const NO_SPACE_ERROR: &str = "Not enough free disk space";

/// How the engine's errors of an export begin that met a change of the
/// journal.
const CHANGED_ERRORS: [&str; 4] = [
    "An attachment changed during the export",
    "The journal changed during the export",
    "The journal kept changing during the export",
    "Failed to read media ",
];

/// How the engine's error of an import begins whose journal was deleted or
/// hidden after it was chosen.
const NO_JOURNAL_ERROR: &str = "Journal not found: ";

/// What the engine says of a Journey archive without an entry.
const NO_JOURNEY_FILES: &str = "No JSON entry files found in Journey ZIP";

/// How the engine's errors of an import begin that cannot use its source,
/// whatever the disk does. Of an Apple Journal folder only those that cannot
/// also mean a failed read.
const FORMAT_ERRORS: [&str; 12] = [
    "Invalid zip: invalid Zip archive: ",
    "Archive is missing ",
    "Unsupported schema_version ",
    "Unsupported Day One export version",
    "The archive holds more than ",
    NO_JOURNEY_FILES,
    "Apple Journal preflight: missing Entries directory: ",
    "Apple Journal preflight: HTML exceeds ",
    "Apple Journal preflight: JSON exceeds ",
    "Apple Journal preflight: ambiguous ",
    "Apple Journal preflight: rejected media src ",
    "Apple Journal preflight: path escapes the export root: ",
];

/// The members of an archive that an import cannot do without.
const MEMBERS: [&str; 5] = [
    "manifest.json",
    "journals.json",
    "tags.json",
    "entries.jsonl",
    "Journal.json",
];

/// How the engine's error of a damaged one goes on after "Failed to read " and
/// its name. Anything else there can be the disk.
const DAMAGED_MEMBER: [&str; 3] = [
    ": Invalid checksum",
    ": corrupt deflate stream",
    ": it holds more than it declares",
];

/// Progress of the running transfer, implemented in Swift. Called on the
/// thread of the transfer, at most ten times a second (what comes sooner is
/// left out); an implementation must not call back into the engine
/// synchronously.
#[uniffi::export(with_foreign)]
pub trait TransferObserver: Send + Sync {
    /// `phase` is the desktop's progress key (`reading`, `collecting`,
    /// `writing`, `done`).
    fn on_progress(&self, phase: String, done: u64, total: u64);
}

/// What an export would hold now, for the user to decide on.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportPreviewFfi {
    pub entries: u64,
    /// Those of these entries, `missing` included.
    pub attachments: u64,
    /// The size of all `attachments`, as recorded for the missing ones.
    pub bytes: u64,
    /// How many of `attachments` have no file on this phone.
    pub missing: u64,
    /// A cloud is connected, so the missing ones can be asked for.
    pub can_fetch_missing: bool,
    /// The locked entries left out. Only while they are listed as covered:
    /// `None` when they are readable, and when nothing may tell of them.
    pub locked_left_out: Option<u64>,
    /// An invisible vault is open: what it holds is in the export too.
    pub open_vault_included: bool,
}

/// A finished export.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportResultFfi {
    /// In the folder the caller named.
    pub file_name: String,
    /// The size of the file.
    pub bytes: u64,
    pub entries: u64,
    /// Those of these entries, `missing` included.
    pub attachments: u64,
    /// How many of `attachments` are named in the file but are not in it.
    pub missing: u64,
}

/// What an import reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ImportSourceFfi {
    /// A `.memlore.zip`, of the phone or a desktop.
    MemloreZip,
    /// Day One's JSON export.
    DayOneZip,
    JourneyZip,
    /// The unpacked export, not its zip.
    AppleJournalFolder,
    /// The `.md` files of a folder, not of the folders in it.
    MarkdownFolder,
    /// The `.txt` files of a folder, likewise.
    PlainTextFolder,
}

impl From<ImportSourceFfi> for ImportFormat {
    fn from(source: ImportSourceFfi) -> Self {
        match source {
            ImportSourceFfi::MemloreZip => Self::MemloreZip,
            ImportSourceFfi::DayOneZip => Self::DayOneZip,
            ImportSourceFfi::JourneyZip => Self::JourneyZip,
            ImportSourceFfi::AppleJournalFolder => Self::AppleJournalFolder,
            ImportSourceFfi::MarkdownFolder => Self::MarkdownFolder,
            ImportSourceFfi::PlainTextFolder => Self::PlainTextFolder,
        }
    }
}

/// What an import did.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportResultFfi {
    /// Entries added or updated.
    pub imported: u64,
    /// Entries left as they are here: the same or newer, or not for the import
    /// to change. Never say which, or why: it can be an entry that is hidden.
    pub skipped: u64,
    /// Entries and attachments that could not be read or stored, and an error
    /// that ended the import after it had added something.
    pub problems: u64,
    /// The user stopped it: the same source can be imported again for the rest.
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferKind {
    /// Ends when what the lists show changes: a re-lock, an opened or closed
    /// invisible vault.
    Export,
    Import,
}

/// The state of one transfer, shared with whoever stops it.
#[derive(Default)]
pub(crate) struct Transfer {
    /// Never reset.
    cancel: AtomicBool,
    /// It was a `lock()` that stopped it.
    by_lock: AtomicBool,
    /// It has ended, and the single-sync guard is free.
    ended: AtomicBool,
    /// Its vault was deleted. Set and read under `interrupted_import`.
    vault_deleted: AtomicBool,
}

impl Transfer {
    pub(crate) fn running(&self) -> bool {
        !self.ended.load(Ordering::SeqCst)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Stop it for a `lock()`: it ends with `Locked`.
    pub(crate) fn stop_for_lock(&self) {
        self.by_lock.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// The folder an import unpacks attachments into. Only the one transfer has it.
struct StagingDir(PathBuf);

impl StagingDir {
    /// Creates the media folder too when it is missing.
    fn new(path: PathBuf) -> Result<Self, String> {
        // One that a killed import left.
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!("the folder of an import stays ({})", e.kind());
        }
    }
}

/// Gives the slot back, also after a panic. Takes no mutex: `lock()` holds the
/// slot's while it waits for this.
struct EndMark(Arc<Transfer>);

impl Drop for EndMark {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::SeqCst);
    }
}

/// The slot and the guard of a running transfer. The guard goes first (the
/// order of the fields): who finds the slot free finds the guard free too.
struct TransferClaim {
    _guard: SyncInProgressGuard,
    _ended: EndMark,
}

/// The vault for a transfer: each call is one step behind the lock gate, and
/// between two steps every lock is free.
///
/// Lock order of a step, that of every data call (`with_scope`): `data_calls`
/// (read), the key, the connection, then the lock session for a moment. The
/// connection is waited for while the key is held. That cannot deadlock here:
/// the only code that waits for the key while it holds the connection is the
/// engine's password change, and it is kept out twice, by the account slot and
/// by `data_calls`. So a step needs no try-and-release like the desktop's.
pub(crate) struct TransferVault<'a> {
    engine: &'a MemloreEngine,
    transfer: &'a Transfer,
    /// What an export started with: the view of locked entries and the open
    /// invisible vault. `None` for an import.
    pub(crate) scope: Option<(LockedView, Option<String>)>,
}

impl VaultAccess for TransferVault<'_> {
    /// Also refuses a stopped transfer: one that outlived a `lock()` must not
    /// write into a vault that is open again.
    fn with_conn(
        &self,
        f: &mut dyn FnMut(&rusqlite::Connection) -> Result<(), String>,
    ) -> Result<(), String> {
        let answer = self.engine.with_scope(|conn, now: &Scope| {
            if self.transfer.cancelled() {
                return Ok(Err(TRANSFER_CANCELLED.to_string()));
            }
            match &self.scope {
                Some((view, vault)) if (*view, vault) != (now.view, &now.vault) => {
                    Err(MemloreError::Locked)
                }
                _ => Ok(f(conn)),
            }
        });
        match answer {
            Ok(answer) => answer,
            Err(MemloreError::Locked) => Err(LOCKED_ERROR.to_string()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The engine's percent to the observer, not too often.
struct ThrottledProgress {
    observer: Arc<dyn TransferObserver>,
    last: Mutex<Option<Instant>>,
}

impl TransferProgress for ThrottledProgress {
    fn report(&self, percent: u8, phase: &'static str) {
        {
            let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
            if last.is_some_and(|last| last.elapsed() < PROGRESS_INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
        }
        self.observer
            .on_progress(phase.to_string(), percent.into(), 100);
    }
}

/// The source of an import is damaged, or not what it was said to be.
fn is_format_error(e: &str) -> bool {
    let after = |verb: &str, member: &str| e.strip_prefix(verb)?.strip_prefix(member);
    FORMAT_ERRORS.iter().any(|text| e.starts_with(text))
        || MEMBERS.iter().any(|member| {
            after("", member).is_some_and(|rest| {
                rest.starts_with(" is not valid JSON") || rest.starts_with(" is larger than ")
            }) || after("Failed to open ", member)
                .is_some_and(|rest| rest.starts_with(": unsupported Zip archive: "))
                || after("Failed to read ", member)
                    .is_some_and(|rest| DAMAGED_MEMBER.contains(&rest))
        })
}

/// The engine's texts of an import or export as codes. None is passed on or
/// logged, whatever it is.
// TODO(later): engine constants for these, see docs/LATER.md ("Mobile M2d notes").
fn transfer_err(e: &str) -> MemloreError {
    if e == TRANSFER_CANCELLED {
        MemloreError::TransferCancelled
    } else if e == SYNC_CATCHUP_INCOMPLETE_ERROR {
        MemloreError::SyncIncomplete
    } else if e.starts_with(NO_SPACE_ERROR) {
        MemloreError::NotEnoughSpace
    } else if e.ends_with(LOCKED_ERROR) {
        MemloreError::Locked
    } else if CHANGED_ERRORS.iter().any(|text| e.starts_with(text)) {
        MemloreError::TransferChanged
    } else if is_format_error(e) {
        format_err("The file or folder cannot be imported")
    } else if e.starts_with(NO_JOURNAL_ERROR) {
        MemloreError::NotFound
    } else {
        io("The import or export failed".to_string())
    }
}

#[uniffi::export]
impl MemloreEngine {
    /// Stop the running import or export, if any, and return without waiting
    /// for its end: its own call returns `TransferCancelled`, or what an import
    /// had finished. Beside a running `lock()`, which stops it anyway, this
    /// returns once that is over.
    pub fn cancel_transfer(&self) {
        if let Some(transfer) = &self.account_slot().transfer {
            transfer.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// What [`Self::export_vault`] would hold now.
    pub fn export_preview(&self) -> Result<ExportPreviewFfi, MemloreError> {
        self.with_scope(|conn, scope| {
            let selection = readable(&(scope.view, scope.vault.clone()));
            let preview = export_preview(conn, &selection).map_err(|e| transfer_err(&e))?;
            let db_err = |e: rusqlite::Error| io(e.to_string());
            Ok(ExportPreviewFfi {
                entries: preview.entries,
                attachments: preview.attachments,
                bytes: preview.attachment_bytes,
                missing: preview.missing_attachments,
                can_fetch_missing: db::get_sync_enabled(conn).map_err(db_err)?
                    && db::get_sync_provider(conn).map_err(db_err)?.is_some(),
                locked_left_out: preview.locked_left_out,
                open_vault_included: scope.vault.is_some(),
            })
        })
    }

    /// Write what the lists show readably now to a `.memlore.zip`, unencrypted,
    /// in the folder `dest_dir`, which must exist; one of the same day there is
    /// replaced. `password` is the vault's: a wrong one is `WrongPassword` and
    /// writes nothing. With `fetch_missing` an attachment without a file here
    /// is brought from the cloud at its turn; one that cannot be is counted in
    /// `missing`.
    ///
    /// Ends with `Locked` when the vault locks, locked entries are covered
    /// again or the invisible vault closes, `TransferCancelled` after
    /// [`Self::cancel_transfer`], `TransferChanged` when something changed that
    /// the file would miss, `SyncIncomplete`, `NotEnoughSpace` or `SyncBusy`.
    /// Nothing of it is left after any error.
    ///
    /// Blocks to its end: never call it on the queue the other engine calls run
    /// on. A cancel waits for the running fetch of an attachment.
    pub fn export_vault(
        self: Arc<Self>,
        dest_dir: String,
        password: String,
        fetch_missing: bool,
        observer: Arc<dyn TransferObserver>,
    ) -> Result<ExportResultFfi, MemloreError> {
        let password = Zeroizing::new(password);
        self.verify_password(&password).map_err(|e| match e {
            MemloreError::WrongPassword => e,
            // It can hold the path of the boot file.
            _ => io("The password could not be checked".to_string()),
        })?;
        drop(password);
        let now = u64::try_from(unix_now_s()).unwrap_or_default();
        // In UTC, like the desktop's.
        let file_name = format!(
            "memlore-export-{}.memlore.zip",
            &format_iso8601_utc(now)[..10]
        );
        let dest = Path::new(&dest_dir).join(&file_name);
        let mut in_place = false;
        let result = self.run_transfer(TransferKind::Export, observer, |vault, control| {
            let scope = vault.scope.as_ref().ok_or("an export without a scope")?;
            let summary = self.write_export(vault, scope, control, &dest, fetch_missing)?;
            // Stopped since the last step, which put it there: deleted in here,
            // because a `lock()` waits for the end of this.
            let file = std::fs::metadata(&dest)
                .map_err(|e| e.to_string())
                .and_then(|file| control.check().map(|()| file))
                .inspect_err(|_| delete_stopped_export(&dest))?;
            in_place = true;
            Ok(ExportResultFfi {
                file_name,
                bytes: file.len(),
                entries: summary.entry_count,
                attachments: summary.media_count,
                missing: summary.media_skipped,
            })
        });
        // Stopped later still. The engine deletes what it has not finished.
        if result.is_err() && in_place {
            delete_stopped_export(&dest);
        }
        result
    }
}

#[uniffi::export]
impl MemloreEngine {
    /// Add what is at `path` to the vault. Nothing here is deleted; an older
    /// entry is replaced by its newer copy in a Memlore, Day One or Journey
    /// archive. `journal_id` is where new entries go: a journal that the lists
    /// show readably, else `NotFound`; `None` is the first of them. A
    /// `MemloreZip` names its own journals, and `journal_id` is ignored.
    ///
    /// `Format` when the source is damaged or not what `source` says, `Locked`
    /// when the vault locks ([`Self::last_interrupted_import`] then has what was
    /// added), `NotEnoughSpace` or `SyncBusy`. A failure can come after entries
    /// were added: they stay. [`Self::cancel_transfer`] ends it with an `Ok` that
    /// says `cancelled`. What it added goes to the cloud with the next syncs, and
    /// the [`crate::SyncObserver`] is told that entries changed, on this thread,
    /// after every end but a lock.
    ///
    /// Blocks to its end: never call it on the queue the other engine calls run
    /// on.
    pub fn import_archive(
        &self,
        path: String,
        source: ImportSourceFfi,
        journal_id: Option<String>,
        observer: Arc<dyn TransferObserver>,
    ) -> Result<ImportResultFfi, MemloreError> {
        let journal_id = match source {
            ImportSourceFfi::MemloreZip => None,
            _ => Some(self.import_target(journal_id)?),
        };
        let limits = TransferLimits::phone();
        let outcome = self.run_transfer(TransferKind::Import, observer, |vault, control| {
            let journal = journal_id.as_deref();
            let summary = self.read_source(vault, control, &limits, &path, source, journal)?;
            let by_lock = summary.cancelled && vault.transfer.by_lock.load(Ordering::SeqCst);
            if by_lock {
                // Here, because the `lock()` waits for the end of this: the
                // next unlock finds it.
                self.keep_interrupted_import(vault.transfer, summary.imported);
            }
            Ok((import_result(&summary), by_lock))
        });
        // Also after a failure: what was read before it is in the vault.
        // A kick alone only ends the pause after a failed sync.
        self.last_edit.mark_now();
        self.sync_kick();
        let (result, by_lock) = match outcome {
            Ok(done) => done,
            Err(MemloreError::Locked) => return Err(MemloreError::Locked),
            Err(failed) => {
                self.tell_entries_changed();
                return Err(failed);
            }
        };
        if by_lock {
            return Err(MemloreError::Locked);
        }
        self.tell_entries_changed();
        Ok(result)
    }

    fn tell_entries_changed(&self) {
        if let Some(observer) = self.sync_report.observer() {
            observer.on_entries_changed();
        }
    }

    /// How many entries the last import had added when a lock ended it. Told
    /// once, and only while the vault is unlocked.
    pub fn last_interrupted_import(&self) -> Option<u64> {
        let mut added = self.interrupted_import();
        match self.key_state.is_initialized() {
            Ok(true) => added.take(),
            _ => None,
        }
    }
}

/// The counts of a summary, whose texts hold paths, titles and ids.
fn import_result(summary: &ImportSummary) -> ImportResultFfi {
    // An Apple Journal import has no errors: what it missed is counted here, and
    // its warnings are mostly about the look of a text.
    let missing = summary.apple.as_ref().map_or(0, |a| a.resources_missing);
    ImportResultFfi {
        imported: summary.imported,
        skipped: summary.skipped_duplicates,
        problems: summary.errors.len() as u64 + missing,
        cancelled: summary.cancelled,
    }
}

fn delete_stopped_export(dest: &Path) {
    if let Err(e) = std::fs::remove_file(dest) {
        log::error!("a stopped export stays ({})", e.kind());
    }
}

/// What the lists show readably with this view and open vault.
fn readable((view, vault): &(LockedView, Option<String>)) -> ExportSelection {
    ExportSelection::Readable {
        view: *view,
        vault: vault.clone(),
    }
}

impl MemloreEngine {
    /// The export of [`Self::export_vault`] inside its transfer. `vault` must
    /// refuse once `scope` is not that of the session any more.
    fn write_export(
        self: &Arc<Self>,
        vault: &dyn VaultAccess,
        scope: &(LockedView, Option<String>),
        control: TransferControl<'_>,
        dest: &Path,
        fetch_missing: bool,
    ) -> Result<ExportSummary, String> {
        // Also without `fetch_missing`: a photo opened meanwhile is fetched too.
        let attachments = ExportMedia::new(Arc::clone(self));
        let fetch = |media: &db::Media| attachments.fetch(&media.id, control);
        let job = ExportJob {
            vault,
            control,
            media_file: fetch_missing.then_some(&fetch as _),
            app_version: memlore_engine::ops::app_info::app_version(),
        };
        export_selection_after_catchup_guard(
            job,
            dest,
            &readable(scope),
            false,
            self.credentials.as_ref(),
        )
    }

    fn interrupted_import(&self) -> MutexGuard<'_, Option<u64>> {
        self.interrupted_import
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Keep what `transfer` had added for [`Self::last_interrupted_import`].
    fn keep_interrupted_import(&self, transfer: &Transfer, added: u64) {
        let mut kept = self.interrupted_import();
        if !transfer.vault_deleted.load(Ordering::SeqCst) {
            *kept = Some(added);
        }
    }

    /// The count goes with its vault, also that of an import which outlived
    /// the wait of the lock and has yet to end.
    pub(crate) fn forget_interrupted_import(&self) {
        let transfer = self.account_slot().transfer.clone();
        let mut kept = self.interrupted_import();
        if let Some(transfer) = transfer {
            transfer.vault_deleted.store(true, Ordering::SeqCst);
        }
        *kept = None;
    }

    /// The journal for the new entries of an import: `journal_id`, or the first
    /// one there is. `NotFound` for one that the lists do not show readably, in
    /// every view, and for one of the open invisible vault, which no import of
    /// the engine takes. Chosen here also for `None`: the engine's own choice for
    /// an Apple Journal folder can be a locked journal.
    fn import_target(&self, journal_id: Option<String>) -> Result<String, MemloreError> {
        self.with_scope(|conn, scope| {
            let readable = |id: &str| match require_listed_journal(conn, scope, id) {
                Ok(journal) => Ok(!journal.is_invisible),
                Err(MemloreError::NotFound | MemloreError::SecondLockRequired) => Ok(false),
                Err(e) => Err(e),
            };
            let candidates = match journal_id {
                Some(id) => vec![id],
                None => {
                    let journals = db::list_journals(conn, None).map_err(|e| io(e.to_string()))?;
                    journals.into_iter().map(|journal| journal.id).collect()
                }
            };
            for id in candidates {
                if readable(&id)? {
                    return Ok(id);
                }
            }
            Err(MemloreError::NotFound)
        })
    }

    /// The import of [`Self::import_archive`] inside its transfer, with `limits`
    /// and the room there is.
    fn read_source(
        &self,
        vault: &TransferVault<'_>,
        control: TransferControl<'_>,
        limits: &TransferLimits,
        path: &str,
        source: ImportSourceFfi,
        journal_id: Option<&str>,
    ) -> Result<ImportSummary, String> {
        let media_dir = self.media_dir();
        let staging = StagingDir::new(self.import_staging_dir())?;
        let limits = limits.with_free_space_of(&media_dir);
        let env = ImportEnv {
            media_root: &media_dir,
            control,
            lost_import_dir: None,
            transcode_videos: false,
        };
        let steps = ImportSteps {
            entries_per_step: ENTRIES_PER_STEP,
            staging_dir: &staging.0,
        };
        let (summary, _) =
            import_data_in_steps(env, &limits, vault, steps, path, source.into(), journal_id)?;
        // The engine's `Ok` for an archive of something else.
        if summary.errors == [NO_JOURNEY_FILES] {
            return Err(NO_JOURNEY_FILES.to_string());
        }
        Ok(summary)
    }

    /// Run `f` as the one transfer, on this thread. The phone's own sync is
    /// ended first. `SyncBusy` when the account slot or the single-sync guard
    /// is taken, `Locked` when the vault is locked, when a `lock()` ends the
    /// job, or when an export's view changes, `TransferCancelled` after
    /// [`Self::cancel_transfer`]; any other error of `f` as [`transfer_err`]
    /// has it. `sync_cancel` leaves the job alone.
    ///
    /// An `Ok` of `f` is returned also when an import was stopped meanwhile:
    /// what it has written stays. A stopped export has the stop's error.
    ///
    /// `f` takes the vault only through the [`TransferVault`], and nothing else
    /// of the engine inside a step: the key mutex is not reentrant.
    pub(crate) fn run_transfer<T>(
        &self,
        kind: TransferKind,
        observer: Arc<dyn TransferObserver>,
        f: impl FnOnce(&TransferVault<'_>, TransferControl<'_>) -> Result<T, String>,
    ) -> Result<T, MemloreError> {
        let transfer = Arc::new(Transfer::default());
        let claim = {
            let mut slot = self.account_slot();
            let guard = self.begin_exclusive(&slot)?;
            slot.transfer = Some(Arc::clone(&transfer));
            TransferClaim {
                _guard: guard,
                _ended: EndMark(Arc::clone(&transfer)),
            }
        };
        let result = self.transfer_body(kind, &transfer, observer, f);
        drop(claim);
        // A `lock()` that ended the job holds the slot to the key clear:
        // `Locked` is only answered once the keys are gone.
        drop(self.account_slot());
        // What fails after a stop fails because of it. Not asked of the key
        // state: the vault can be open again by now.
        match result {
            Ok(done) if kind == TransferKind::Import => Ok(done),
            _ if transfer.by_lock.load(Ordering::SeqCst) => Err(MemloreError::Locked),
            _ if transfer.cancelled() => Err(MemloreError::TransferCancelled),
            result => result,
        }
    }

    fn transfer_body<T>(
        &self,
        kind: TransferKind,
        transfer: &Transfer,
        observer: Arc<dyn TransferObserver>,
        f: impl FnOnce(&TransferVault<'_>, TransferControl<'_>) -> Result<T, String>,
    ) -> Result<T, MemloreError> {
        let scope = match kind {
            TransferKind::Export => {
                Some(self.with_scope(|_, scope| Ok((scope.view, scope.vault.clone())))?)
            }
            TransferKind::Import => None,
        };
        let vault = TransferVault {
            engine: self,
            transfer,
            scope,
        };
        let progress = ThrottledProgress {
            observer,
            last: Mutex::new(None),
        };
        // So that a change of view ends an export in the middle of a file too.
        // Never for an import, which looks at its control inside its steps.
        let refuse = || vault.with_conn(&mut |_| Ok(()));
        let control = TransferControl {
            progress: Some(&progress),
            cancel: Some(&transfer.cancel),
            refuse: (kind == TransferKind::Export).then_some(&refuse as _),
        };
        f(&vault, control).map_err(|e| transfer_err(&e))
    }

    /// Wait up to [`TRANSFER_CANCEL_WAIT`] for the stopped transfer of the held
    /// account `slot`, if any, to end. `sync_slot` is what
    /// [`Self::cancel_sync_and_wait`] returned, and so is the answer. In
    /// between it is let go and taken again: a job that is about to fetch an
    /// attachment waits for that slot, and would never end while it is held. A
    /// fetch started like that is aborted the next time round.
    pub(crate) fn wait_for_transfer<'a>(
        &'a self,
        slot: &AccountSlot,
        mut sync_slot: MutexGuard<'a, Option<JoinHandle<()>>>,
    ) -> MutexGuard<'a, Option<JoinHandle<()>>> {
        let deadline = Instant::now() + TRANSFER_CANCEL_WAIT;
        while slot.transfer_running() {
            if Instant::now() >= deadline {
                log::error!("the transfer did not end within {TRANSFER_CANCEL_WAIT:?} of its stop");
                break;
            }
            drop(sync_slot);
            std::thread::sleep(Duration::from_millis(5));
            sync_slot = self.cancel_sync_and_wait();
        }
        sync_slot
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Read as _;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::mpsc::{self, Receiver};

    use memlore_engine::ops::export::write_markdown_zip;
    use memlore_engine::sync::guard::is_sync_in_progress;
    use memlore_engine::yjs_doc::build_entry_yjs;

    use super::*;
    use crate::media::tests::attach_photo;
    use crate::sync::test_support::{connect_folder, serial, DesktopRole, Recorder};
    use crate::tests::{locked_fixture, unlocked_engine, write_text, SECOND_LOCK_PASSWORD};

    pub(crate) const PASSWORD: &str = "password12";

    /// Bounds every wait of the tests below: a hang fails, never blocks.
    const TEST_WAIT: Duration = Duration::from_secs(60);

    pub(crate) struct Unwatched;

    impl TransferObserver for Unwatched {
        fn on_progress(&self, _phase: String, _done: u64, _total: u64) {}
    }

    type Ended<T> = Receiver<Result<T, MemloreError>>;

    /// `f` as an import on its own thread.
    fn start_import<T: Send + 'static>(
        engine: &Arc<MemloreEngine>,
        f: impl FnOnce(&TransferVault<'_>, TransferControl<'_>) -> Result<T, String> + Send + 'static,
    ) -> Ended<T> {
        let (done, ended) = mpsc::channel();
        let engine = Arc::clone(engine);
        std::thread::spawn(move || {
            done.send(engine.run_transfer(TransferKind::Import, Arc::new(Unwatched), f))
        });
        ended
    }

    /// An import that is in its job when this returns. It ends when it is
    /// stopped or when the sender is used or dropped.
    fn start_waiting(engine: &Arc<MemloreEngine>) -> (mpsc::Sender<()>, Ended<()>) {
        let (release, released) = mpsc::channel();
        let (entered, started) = mpsc::channel();
        let ended = start_import(engine, move |_, control| {
            entered.send(()).unwrap();
            while released.recv_timeout(Duration::from_millis(5))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                control.check()?;
            }
            Ok(())
        });
        started.recv_timeout(TEST_WAIT).expect("no transfer");
        (release, ended)
    }

    fn assert_busy<T: std::fmt::Debug>(what: &str, result: Result<T, MemloreError>) {
        assert!(
            matches!(result, Err(MemloreError::SyncBusy)),
            "{what}: {result:?}"
        );
    }

    fn run_empty(engine: &MemloreEngine) -> Result<(), MemloreError> {
        engine.run_transfer(TransferKind::Export, Arc::new(Unwatched), |_, _| Ok(()))
    }

    fn lock_within(engine: &Arc<MemloreEngine>, bound: Duration) {
        let (done, locked) = mpsc::channel();
        let locker = Arc::clone(engine);
        std::thread::spawn(move || done.send(locker.lock()));
        locked
            .recv_timeout(bound)
            .expect("the lock takes too long")
            .unwrap();
        assert!(!engine.key_state.is_initialized().unwrap());
    }

    /// `lock()` wins over a transfer that hangs in a file: the keys go once its
    /// wait is over. The job cannot write into the vault that is unlocked
    /// again, and keeps everything else out until it really ends.
    #[cfg(unix)]
    #[test]
    fn a_transfer_that_hangs_through_a_lock_writes_nothing_afterwards() {
        use std::io::Write as _;

        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        let archive = dir.path().join("archive");
        let made = std::process::Command::new("mkfifo").arg(&archive).status();
        assert!(made.unwrap().success(), "mkfifo");
        let journals = engine.list_journals().unwrap().len();

        let (reading, reads) = mpsc::channel();
        let source = archive.clone();
        let ended = start_import(&engine, move |vault, control| {
            reading.send(()).unwrap();
            // Waits for a writer.
            let mut file = std::fs::File::open(source).map_err(|e| e.to_string())?;
            file.read_exact(&mut [0]).map_err(|e| e.to_string())?;
            assert_eq!(control.check(), Err(TRANSFER_CANCELLED.to_string()));
            // Without a look at the control: the vault itself refuses.
            vault.with_conn(&mut |conn| {
                db::create_journal(conn, "Late", None)
                    .map(drop)
                    .map_err(|e| e.to_string())
            })
        });
        reads.recv_timeout(TEST_WAIT).expect("no transfer");

        lock_within(&engine, TRANSFER_CANCEL_WAIT + Duration::from_secs(5));
        engine.unlock(PASSWORD.to_string()).unwrap();
        assert!(ended.try_recv().is_err(), "the transfer did not hang");
        assert!(is_sync_in_progress(), "the guard is free");
        assert_busy("another transfer", run_empty(&engine));

        // Opening the writing end returns when a reader opens the FIFO.
        let (opened, writer) = mpsc::channel();
        std::thread::spawn(move || opened.send(std::fs::File::options().write(true).open(archive)));
        let mut writer = writer
            .recv_timeout(TEST_WAIT)
            .expect("the archive is not read")
            .unwrap();
        writer.write_all(b"x").unwrap();
        let result = ended.recv_timeout(TEST_WAIT).expect("the transfer hangs");
        assert!(matches!(result, Err(MemloreError::Locked)), "{result:?}");
        assert_eq!(engine.list_journals().unwrap().len(), journals);
        assert!(!is_sync_in_progress(), "the guard is still taken");
        run_empty(&engine).expect("the slot is still taken");
    }

    /// A transfer that only makes steps ends at the first one after a `lock()`
    /// began, and the lock does not wait longer than for that.
    #[test]
    fn a_lock_ends_a_transfer_within_one_step() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let (stepped, steps) = mpsc::channel();
        let ended = start_import(&engine, move |vault, _| -> Result<(), String> {
            let deadline = Instant::now() + TEST_WAIT;
            while Instant::now() < deadline {
                let stopped = vault.transfer.cancelled();
                vault.with_conn(&mut |conn| {
                    assert!(!stopped, "a step began after the stop");
                    std::thread::sleep(Duration::from_millis(20));
                    db::set_setting(conn, "step", "done").map_err(|e| e.to_string())
                })?;
                let _ = stepped.send(());
            }
            Ok(())
        });
        for _ in 0..2 {
            steps.recv_timeout(TEST_WAIT).expect("no step");
        }

        lock_within(&engine, TRANSFER_CANCEL_WAIT / 2);
        let result = ended.recv_timeout(TEST_WAIT).expect("the transfer hangs");
        assert!(matches!(result, Err(MemloreError::Locked)), "{result:?}");
    }

    /// A transfer and what rewrites the keys, the boot file or the connection
    /// keep each other out. The slot is free again after a panic too.
    #[test]
    fn a_transfer_and_an_account_action_exclude_each_other() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let phrase = ["abandon"; 23].join(" ") + " art";
        let rotate = || Arc::clone(&engine).rotate_keys(PASSWORD.into(), phrase.clone());

        let (release, ended) = start_waiting(&engine);
        assert_busy("rotate_keys", rotate());
        assert_busy("another transfer", run_empty(&engine));
        assert_busy(
            "change_password",
            engine.change_password(PASSWORD.into(), "password34".into()),
        );
        assert_busy("re_pair", engine.re_pair(phrase.clone(), PASSWORD.into()));
        drop(release);
        ended.recv_timeout(TEST_WAIT).expect("a hang").unwrap();

        let (entered, started) = mpsc::channel();
        let (finish, finished) = mpsc::channel::<()>();
        let (done, ended) = mpsc::channel();
        let caller = Arc::clone(&engine);
        std::thread::spawn(move || {
            done.send(caller.run_account_task(true, TEST_WAIT, async move {
                entered.send(()).unwrap();
                let _ = finished.recv_timeout(TEST_WAIT);
                Ok(())
            }))
        });
        started.recv_timeout(TEST_WAIT).expect("no account task");
        assert_busy("a transfer beside a rotation", run_empty(&engine));
        drop(finish);
        ended.recv_timeout(TEST_WAIT).expect("a hang").unwrap();

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            engine.run_transfer(
                TransferKind::Import,
                Arc::new(Unwatched),
                |_, _| -> Result<(), String> { panic!("a panic of this test") },
            )
        }));
        assert!(panicked.is_err());
        run_empty(&engine).expect("the slot stayed taken");
    }

    /// `sync_cancel`, which runs whenever the app leaves the foreground, does
    /// not end a transfer. `cancel_transfer` does, and the vault stays open.
    #[test]
    fn only_cancel_transfer_ends_a_transfer_of_an_open_vault() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let (release, ended) = start_waiting(&engine);
        engine.sync_cancel();
        assert!(ended.recv_timeout(Duration::from_millis(200)).is_err());
        engine.cancel_transfer();
        let result = ended.recv_timeout(TEST_WAIT).expect("the transfer hangs");
        assert!(
            matches!(result, Err(MemloreError::TransferCancelled)),
            "{result:?}"
        );
        drop(release);
        run_empty(&engine).expect("the cancel reached the next transfer");
    }

    pub(crate) fn export_to(
        engine: &Arc<MemloreEngine>,
        dir: &Path,
        fetch_missing: bool,
        observer: Arc<dyn TransferObserver>,
    ) -> Result<ExportResultFfi, MemloreError> {
        Arc::clone(engine).export_vault(
            dir.to_string_lossy().into_owned(),
            PASSWORD.to_string(),
            fetch_missing,
            observer,
        )
    }

    pub(crate) fn files_in(dir: &Path) -> Vec<String> {
        let files = std::fs::read_dir(dir).unwrap();
        files
            .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    /// Whatever the lists show readably is in the file, and nothing else: not a
    /// covered entry, and no count tells of a hidden one. A desktop reads it.
    #[test]
    fn an_export_holds_the_entries_that_the_lists_show_readably() {
        const VAULT_A: &str = "vault-a-pw";
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let locked = locked_fixture(&engine);
        let add = |text: &str, journal: Option<&String>| {
            let id = engine
                .create_entry(text.to_string(), journal.cloned())
                .unwrap();
            write_text(&engine, &id, text);
            id
        };
        for (vault, name) in [("vault-b-pw", "b"), (VAULT_A, "a")] {
            engine.open_invisible_vault(vault.to_string()).unwrap();
            let secret = add(&format!("secret of {name}"), None);
            engine.set_entry_invisible(secret, true).unwrap();
            let journal = engine.create_journal(format!("Journal {name}")).unwrap().id;
            add(&format!("in the journal of {name}"), Some(&journal));
            engine.set_journal_invisible(journal, true).unwrap();
        }
        // An attachment without a file here for a shown and for a locked entry.
        for (id, entry) in [("m-1", &locked.ordinary), ("m-2", &locked.locked)] {
            let conn = engine.state.lock().unwrap();
            db::insert_synced_media(
                &conn,
                id,
                entry,
                "photo.png",
                "image/png",
                &format!("peer/media/{id}"),
                Some(5),
                0,
                1,
                "attached",
                None,
                None,
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
        }

        let out = tempfile::TempDir::new().unwrap();
        for vault_open in [false, true] {
            if vault_open {
                engine.open_invisible_vault(VAULT_A.to_string()).unwrap();
            } else {
                engine.close_invisible_vault();
            }
            for (view, locked_left_out, count) in [
                (LockedView::Hidden, None, 1),
                (LockedView::Covered, Some(2), 1),
                (LockedView::Revealed, None, 3),
            ] {
                let case = format!("{view:?}, vault open: {vault_open}");
                engine.lock_second_lock();
                if view == LockedView::Revealed {
                    let password = SECOND_LOCK_PASSWORD.to_string();
                    assert!(engine.unlock_second_lock(password).unwrap());
                }
                db::set_setting(
                    &engine.state.lock().unwrap(),
                    crate::SHOW_EXISTENCE_SETTING,
                    if view == LockedView::Covered {
                        "true"
                    } else {
                        "false"
                    },
                )
                .unwrap();
                let page = engine.list_entries(None, 0).unwrap();
                assert!(!page.has_more);
                let readable =
                    |row: &crate::EntryRowFfi| view == LockedView::Revealed || !row.is_locked;
                let listed = page.items.into_iter().filter(readable);
                let listed = sorted(listed.map(|row| row.id).collect());
                assert_eq!(listed.len(), count + 2 * usize::from(vault_open), "{case}");

                let result = export_to(&engine, out.path(), false, Arc::new(Unwatched)).unwrap();
                let file = out.path().join(&result.file_name);
                let missing = if view == LockedView::Revealed { 2 } else { 1 };
                assert_eq!(
                    result,
                    ExportResultFfi {
                        file_name: result.file_name.clone(),
                        bytes: std::fs::metadata(&file).unwrap().len(),
                        entries: listed.len() as u64,
                        attachments: missing,
                        missing,
                    },
                    "{case}"
                );
                assert_eq!(
                    engine.export_preview().unwrap(),
                    ExportPreviewFfi {
                        entries: listed.len() as u64,
                        attachments: missing,
                        bytes: 5 * missing,
                        missing,
                        can_fetch_missing: false,
                        locked_left_out,
                        open_vault_included: vault_open,
                    },
                    "{case}"
                );

                let desktop = DesktopRole::first_launch();
                desktop.create_vault("password34");
                desktop.import(&file);
                let rows = db::list_all_entries(&desktop.state.lock().unwrap()).unwrap();
                let imported = sorted(rows.into_iter().map(|row| row.id).collect());
                assert_eq!(imported, listed, "{case}");
            }
        }
    }

    #[test]
    fn a_wrong_password_exports_nothing() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let out = tempfile::TempDir::new().unwrap();
        let dir = out.path().to_string_lossy().into_owned();
        let refused = Arc::clone(&engine).export_vault(
            dir,
            "password13".to_string(),
            false,
            Arc::new(Unwatched),
        );
        assert!(
            matches!(refused, Err(MemloreError::WrongPassword)),
            "{refused:?}"
        );
        assert_eq!(files_in(out.path()), Vec::<String>::new());
    }

    type Stop = fn(&MemloreEngine);

    /// Calls `stop` once the file is in its place.
    struct StopsWhenDone {
        engine: Arc<MemloreEngine>,
        stop: Stop,
    }

    impl TransferObserver for StopsWhenDone {
        fn on_progress(&self, phase: String, _done: u64, _total: u64) {
            // Or the next report is left out.
            std::thread::sleep(PROGRESS_INTERVAL + Duration::from_millis(10));
            if phase == "done" {
                (self.stop)(&self.engine);
            }
        }
    }

    /// The engine has already answered `Ok` for these.
    #[test]
    fn an_export_stopped_as_it_ends_leaves_no_file() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let stops: [(Stop, &str); 2] = [
            (MemloreEngine::cancel_transfer, "TransferCancelled"),
            (MemloreEngine::lock_second_lock, "Locked"),
        ];
        for (stop, error) in stops {
            let observer = StopsWhenDone {
                engine: Arc::clone(&engine),
                stop,
            };
            let stopped = export_to(&engine, out.path(), false, Arc::new(observer));
            assert_eq!(format!("{stopped:?}"), format!("Err({error})"));
            assert_eq!(files_in(out.path()), Vec::<String>::new(), "{error}");
        }

        // Stopped later still: `f` has looked at its control. What an import
        // has written stays, and so does its answer.
        for kind in [TransferKind::Export, TransferKind::Import] {
            for by_lock in [false, true] {
                let ended = engine.run_transfer(kind, Arc::new(Unwatched), |vault, _| {
                    if by_lock {
                        vault.transfer.stop_for_lock();
                    } else {
                        vault.transfer.cancel.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                });
                let expected = match (kind, by_lock) {
                    (TransferKind::Import, _) => "Ok(())",
                    (TransferKind::Export, false) => "Err(TransferCancelled)",
                    (TransferKind::Export, true) => "Err(Locked)",
                };
                assert_eq!(format!("{ended:?}"), expected, "{kind:?}");
            }
        }
    }

    /// Locks the vault once the file is in its place.
    struct LocksWhenDone {
        engine: Arc<MemloreEngine>,
        locking: mpsc::Sender<(Arc<Transfer>, std::thread::JoinHandle<()>)>,
    }

    impl TransferObserver for LocksWhenDone {
        fn on_progress(&self, phase: String, _done: u64, _total: u64) {
            // Or the next report is left out.
            std::thread::sleep(PROGRESS_INTERVAL + Duration::from_millis(10));
            if phase != "done" {
                return;
            }
            let transfer = self.engine.account_slot().transfer.clone().unwrap();
            let engine = Arc::clone(&self.engine);
            let lock = std::thread::spawn(move || engine.lock().unwrap());
            wait_for("the stop", || transfer.cancelled());
            self.locking.send((transfer, lock)).unwrap();
        }
    }

    fn wait_for(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TEST_WAIT;
        while !done() {
            assert!(Instant::now() < deadline, "{what} did not come");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Security: the archive is not encrypted, so a `lock()` returns only once a
    /// finished one is deleted.
    #[test]
    fn a_lock_waits_for_the_delete_of_a_finished_archive() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let out = tempfile::TempDir::new().unwrap();
        // Holds the lock after its wait for the export, before the key clear.
        let session_media = engine.session_media.lock().unwrap();
        let (locking, locks) = mpsc::channel();
        let observer = Arc::new(LocksWhenDone {
            engine: Arc::clone(&engine),
            locking,
        });
        let export = {
            let (engine, out) = (Arc::clone(&engine), out.path().to_path_buf());
            std::thread::spawn(move || export_to(&engine, &out, false, observer))
        };
        let (transfer, lock) = locks.recv_timeout(TEST_WAIT).expect("no lock");
        wait_for("the end of the export", || !transfer.running());
        let left = files_in(out.path());
        drop(session_media);
        lock.join().unwrap();
        assert_eq!(left, Vec::<String>::new(), "the lock did not wait");
        assert_eq!(files_in(out.path()), Vec::<String>::new());
        let ended = export.join().unwrap();
        assert!(matches!(ended, Err(MemloreError::Locked)), "{ended:?}");
    }

    #[test]
    fn an_export_waits_for_the_first_sync() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let cloud = tempfile::TempDir::new().unwrap();
        connect_folder(&engine, cloud.path(), "export-phone").unwrap();
        db::set_sync_catchup_complete(&engine.state.lock().unwrap(), false).unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let refused = export_to(&engine, out.path(), true, Arc::new(Unwatched));
        assert!(
            matches!(refused, Err(MemloreError::SyncIncomplete)),
            "{refused:?}"
        );
        assert_eq!(files_in(out.path()), Vec::<String>::new());
    }

    /// Every text by which the engine says that the journal changed during an
    /// export is `TransferChanged`. `before` runs before each step: the 1st is
    /// the guard, the 2nd the first look, the 3rd is for the attachment, the 4th
    /// for the entries, the 5th is the last look, the 6th puts the archive in its
    /// place, and each rewrite adds two more.
    #[test]
    fn a_change_during_an_export_has_its_own_error() {
        struct Watched<'a> {
            vault: &'a TransferVault<'a>,
            steps: std::cell::Cell<usize>,
            before: &'a dyn Fn(usize, &rusqlite::Connection),
        }
        impl VaultAccess for Watched<'_> {
            fn with_conn(
                &self,
                f: &mut dyn FnMut(&rusqlite::Connection) -> Result<(), String>,
            ) -> Result<(), String> {
                self.steps.set(self.steps.get() + 1);
                self.vault.with_conn(&mut |conn| {
                    (self.before)(self.steps.get(), conn);
                    f(conn)
                })
            }
        }

        let _serial = serial();
        for text in CHANGED_ERRORS {
            let (dir, engine) = unlocked_engine();
            let file = dir.path().join("photo.png");
            std::fs::write(&file, "photo").unwrap();
            let entry = engine.create_entry("Entry".to_string(), None).unwrap();
            let add_media = |conn: &rusqlite::Connection| {
                let media = db::CreateMediaParams {
                    entry_id: &entry,
                    file_name: "photo.png",
                    file_type: "image/png",
                    storage_path: &file.to_string_lossy(),
                    file_size: Some(5),
                    sort_order: 0,
                    insertion_mode: "attached",
                    exif_date: None,
                    exif_latitude: None,
                    exif_longitude: None,
                    width: None,
                    height: None,
                };
                db::create_media(conn, media).unwrap();
            };
            add_media(&engine.state.lock().unwrap());
            let before = |step: usize, conn: &rusqlite::Connection| match (text, step) {
                ("Failed to read media ", 3) => std::fs::remove_file(&file).unwrap(),
                ("An attachment changed during the export", 4) => add_media(conn),
                ("The journal changed during the export", 4) => {
                    db::trash_entry(conn, &entry, 1).unwrap()
                }
                ("The journal changed during the export", 5) => {
                    db::restore_entry(conn, &entry, 1).unwrap()
                }
                ("The journal kept changing during the export", 1) => {
                    for n in 0..20 {
                        db::create_tag(conn, &format!("unused {n}"), None).unwrap();
                    }
                }
                ("The journal kept changing during the export", 6..) => {
                    let sql = "UPDATE tags SET is_deleted = 1 WHERE id = \
                               (SELECT id FROM tags WHERE is_deleted = 0 LIMIT 1)";
                    assert_eq!(conn.execute(sql, []).unwrap(), 1);
                }
                _ => {}
            };

            let out = tempfile::TempDir::new().unwrap();
            let mut said = String::new();
            let observer = Arc::new(Unwatched);
            let changed = engine.run_transfer(TransferKind::Export, observer, |vault, control| {
                let scope = vault.scope.as_ref().unwrap();
                let vault = Watched {
                    vault,
                    steps: Default::default(),
                    before: &before,
                };
                let dest = out.path().join("export.memlore.zip");
                let written = engine.write_export(&vault, scope, control, &dest, false);
                said = written.as_ref().err().cloned().unwrap_or_default();
                written.map(drop)
            });
            assert!(said.starts_with(text), "{text}: {said}");
            assert!(
                matches!(changed, Err(MemloreError::TransferChanged)),
                "{text}: {changed:?}"
            );
            assert_eq!(files_in(out.path()), Vec::<String>::new(), "{text}");
        }
    }

    // ─── Import ──────────────────────────────────────────────────────────

    /// `archive.zip` in `dir`, with these text files.
    pub(crate) fn zip_of(dir: &Path, files: &[(&str, String)]) -> PathBuf {
        struct Quiet;
        impl TransferProgress for Quiet {
            fn report(&self, _percent: u8, _phase: &'static str) {}
        }
        let path = dir.join("archive.zip");
        let files: Vec<_> = files
            .iter()
            .map(|(name, text)| (name.to_string(), text.clone()))
            .collect();
        let count = files.len() as u64;
        let dest = path.to_string_lossy().into_owned();
        assert_eq!(write_markdown_zip(&Quiet, dest, files).unwrap(), count);
        path
    }

    fn import(
        engine: &MemloreEngine,
        path: &Path,
        source: ImportSourceFfi,
        journal: Option<&str>,
    ) -> Result<ImportResultFfi, MemloreError> {
        let path = path.to_string_lossy().into_owned();
        engine.import_archive(
            path,
            source,
            journal.map(str::to_string),
            Arc::new(Unwatched),
        )
    }

    fn counts(imported: u64, skipped: u64) -> ImportResultFfi {
        ImportResultFfi {
            imported,
            skipped,
            problems: 0,
            cancelled: false,
        }
    }

    /// A small folder or archive of each source that names no journal, with two
    /// entries. The Apple Journal folder lacks a photo.
    fn small_sources(dir: &Path) -> Vec<(ImportSourceFfi, PathBuf)> {
        let day_one = |id: &str, text: &str| {
            format!(r#"{{"uuid":"{id}","text":"{text}","creationDate":"2024-01-15T10:30:00Z"}}"#)
        };
        let journey = |id: &str, text: &str| {
            format!(r#"{{"id":"{id}","date_journal":1705320000000,"text":"{text}"}}"#)
        };
        let html = |date: &str, text: &str| {
            format!(
                r#"<html><body><div class="pageHeader">{date}</div>
                   <div class="title">Title</div><div class="bodyText">{text}</div></body></html>"#
            )
        };
        let folder = |name: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let day_one = [
            day_one("0123456789ABCDEF0123456789ABCDEF", "Day One, first"),
            day_one("1123456789ABCDEF0123456789ABCDEF", "Day One, second"),
        ];
        let day_one = format!(r#"{{"entries":[{}]}}"#, day_one.join(","));
        let day_one = zip_of(&folder("dayone"), &[("Journal.json", day_one)]);
        let journey = [
            ("1.json", journey("journey-0001", "Journey, first")),
            ("2.json", journey("journey-0002", "Journey, second")),
        ];
        let journey = zip_of(&folder("journey"), &journey);
        let apple = folder("apple");
        let apple_entries = folder("apple/Entries");
        for (name, date, text) in [
            (
                "2024-03-01.html",
                "Friday, March 1, 2024",
                r#"Apple, first<img src="../Resources/gone.png">"#,
            ),
            (
                "2024-03-02.html",
                "Saturday, March 2, 2024",
                "Apple, second",
            ),
        ] {
            std::fs::write(apple_entries.join(name), html(date, text)).unwrap();
        }
        let texts = folder("texts");
        for (name, text) in [
            ("2024-01-01.md", "Markdown, first"),
            ("2024-01-02.md", "Markdown, second"),
            ("2024-01-01.txt", "Text, first"),
            ("2024-01-02.txt", "Text, second"),
        ] {
            std::fs::write(texts.join(name), text).unwrap();
        }
        vec![
            (ImportSourceFfi::DayOneZip, day_one),
            (ImportSourceFfi::JourneyZip, journey),
            (ImportSourceFfi::AppleJournalFolder, apple),
            (ImportSourceFfi::MarkdownFolder, texts.clone()),
            (ImportSourceFfi::PlainTextFolder, texts),
        ]
    }

    #[test]
    fn each_source_is_imported_once_into_the_picked_journal() {
        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        for (source, path) in small_sources(dir.path()) {
            let journal = engine.create_journal(format!("{source:?}")).unwrap().id;
            for mut expected in [counts(2, 0), counts(0, 2)] {
                // The photo that the folder does not have.
                expected.problems = u64::from(source == ImportSourceFfi::AppleJournalFolder);
                let result = import(&engine, &path, source, Some(&journal)).unwrap();
                assert_eq!(result, expected, "{source:?}");
                let listed = engine.list_entries(Some(journal.clone()), 0).unwrap();
                assert_eq!(listed.total, 2, "{source:?}");
            }
        }
        assert_eq!(engine.entry_count().unwrap(), 10);
    }

    /// A journal that the lists do not show readably is refused like one that
    /// does not exist, whatever the source, and none is chosen for the user.
    #[test]
    fn an_import_takes_only_a_journal_that_the_lists_show_readably() {
        const VAULT: &str = "vault-a-pw";
        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        let first = engine.list_journals().unwrap()[0].id.clone();
        let open = engine.create_journal("Open".to_string()).unwrap().id;
        let hidden = engine.create_journal("Hidden".to_string()).unwrap().id;
        engine.set_journal_locked(first.clone(), true).unwrap();
        engine.open_invisible_vault(VAULT.to_string()).unwrap();
        engine.set_journal_invisible(hidden.clone(), true).unwrap();

        let sources = small_sources(dir.path());
        for covered in [false, true] {
            let password = SECOND_LOCK_PASSWORD.to_string();
            assert!(engine.unlock_second_lock(password).unwrap());
            engine.set_second_lock_show_existence(covered).unwrap();
            engine.lock_second_lock();
            for vault_open in [false, true] {
                engine.close_invisible_vault();
                if vault_open {
                    engine.open_invisible_vault(VAULT.to_string()).unwrap();
                }
                for (source, path) in &sources {
                    // The engine takes no invisible journal, also of the open vault.
                    for journal in ["no-such-journal", &first, &hidden] {
                        let refused = import(&engine, path, *source, Some(journal));
                        assert!(
                            matches!(refused, Err(MemloreError::NotFound)),
                            "{source:?}, covered: {covered}: {refused:?}"
                        );
                    }
                }
            }
        }
        assert_eq!(engine.entry_count().unwrap(), 0);
        engine.close_invisible_vault();
        for (source, path) in &sources {
            let result = import(&engine, path, *source, None).unwrap();
            assert_eq!((result.imported, result.skipped), (2, 0));
        }
        let listed = engine.list_entries(Some(open), 0).unwrap();
        assert_eq!(listed.total, 10, "an entry is in another journal");

        let password = SECOND_LOCK_PASSWORD.to_string();
        assert!(engine.unlock_second_lock(password).unwrap());
        // Not known in this journal yet.
        let (source, path) = &sources[2];
        assert_eq!(*source, ImportSourceFfi::AppleJournalFolder);
        import(&engine, path, *source, Some(&first)).expect("a revealed journal");
        assert_eq!(engine.list_entries(Some(first), 0).unwrap().total, 2);
    }

    /// An archive of 60 entries with a text of their own, three with a photo; the
    /// ids of both.
    fn archive_of_60(out: &Path) -> (PathBuf, Vec<String>) {
        let (dir, source) = unlocked_engine();
        let mut ids = Vec::new();
        for n in 0..60 {
            let id = source.create_entry(format!("Entry {n}"), None).unwrap();
            let photo = (n % 20 == 0).then(|| attach_photo(&source, dir.path(), &id));
            let media: Vec<_> = photo.iter().map(|id| (id.as_str(), "image")).collect();
            let (yjs, text, preview) = build_entry_yjs(&[&format!("Text {n}")], &media);
            source
                .save_entry_yjs(id.clone(), yjs, text, preview)
                .unwrap();
            ids.push(id);
            ids.extend(photo);
        }
        let export = export_to(&source, out, false, Arc::new(Unwatched)).unwrap();
        assert_eq!((export.entries, export.attachments), (60, 3));
        (out.join(export.file_name), sorted(ids))
    }

    /// Runs `stop` once, after the first step.
    struct StopsInTheMiddle {
        engine: Arc<MemloreEngine>,
        stop: Mutex<Option<Stop>>,
        stopping: Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    impl TransferObserver for StopsInTheMiddle {
        fn on_progress(&self, phase: String, done: u64, _total: u64) {
            // Or the next report is left out.
            std::thread::sleep(PROGRESS_INTERVAL + Duration::from_millis(10));
            // 20 is the start of the first step.
            if phase != "writing" || done <= 20 {
                return;
            }
            let Some(stop) = self.stop.lock().unwrap().take() else {
                return;
            };
            let transfer = self.engine.account_slot().transfer.clone().unwrap();
            let engine = Arc::clone(&self.engine);
            // A lock waits for the end of the import.
            *self.stopping.lock().unwrap() = Some(std::thread::spawn(move || stop(&engine)));
            let deadline = Instant::now() + TEST_WAIT;
            while !transfer.cancelled() {
                assert!(Instant::now() < deadline, "not stopped");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// A failure can come after entries were added: the lists are told, as
    /// after a finished import.
    #[test]
    fn a_failed_import_still_tells_the_lists() {
        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        let lists = Arc::new(Recorder::default());
        engine.set_sync_observer(lists.clone());
        let missing = dir.path().join("missing.memlore.zip");
        let failed = import(&engine, &missing, ImportSourceFfi::MemloreZip, None);
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(lists.entries_changed.load(Ordering::SeqCst), 1);
    }

    /// What was added before the stop stays, and the same file brings the rest,
    /// nothing twice. After a lock the count waits for the next unlock.
    #[test]
    fn a_stopped_import_keeps_its_steps_and_the_same_file_adds_the_rest() {
        let _serial = serial();
        let out = tempfile::TempDir::new().unwrap();
        let (archive, ids) = archive_of_60(out.path());
        for by_lock in [false, true] {
            let (_dir, engine) = unlocked_engine();
            let lists = Arc::new(Recorder::default());
            engine.set_sync_observer(lists.clone());
            let told = || lists.entries_changed.load(Ordering::SeqCst);
            let stop: Stop = if by_lock {
                |engine| engine.lock().unwrap()
            } else {
                MemloreEngine::cancel_transfer
            };
            let observer = Arc::new(StopsInTheMiddle {
                engine: Arc::clone(&engine),
                stop: Mutex::new(Some(stop)),
                stopping: Mutex::default(),
            });
            let path = archive.to_string_lossy().into_owned();
            let source = ImportSourceFfi::MemloreZip;
            let stopped = engine.import_archive(path, source, None, observer.clone());
            let stopping = observer.stopping.lock().unwrap().take();
            stopping.expect("not in the middle").join().unwrap();
            if by_lock {
                assert!(matches!(stopped, Err(MemloreError::Locked)), "{stopped:?}");
                assert_eq!(told(), 0);
                assert_eq!(engine.last_interrupted_import(), None, "told while locked");
                engine.unlock(PASSWORD.to_string()).unwrap();
                assert_eq!(engine.last_interrupted_import(), Some(25));
            } else {
                let expected = ImportResultFfi {
                    cancelled: true,
                    ..counts(25, 0)
                };
                assert_eq!(stopped.unwrap(), expected);
                assert_eq!(told(), 1);
            }
            assert_eq!(engine.last_interrupted_import(), None);
            assert_eq!(engine.entry_count().unwrap(), 25);
            assert!(!engine.import_staging_dir().exists());

            let rest = import(&engine, &archive, source, None).unwrap();
            assert_eq!(rest, counts(35, 25), "by a lock: {by_lock}");
            {
                let conn = engine.state.lock().unwrap();
                let mut here = Vec::new();
                for row in db::list_all_entries(&conn).unwrap() {
                    for media in db::get_media_for_entry(&conn, &row.id).unwrap() {
                        assert!(Path::new(&media.storage_path).is_file());
                        here.push(media.id);
                    }
                    here.push(row.id);
                }
                assert_eq!(sorted(here), ids);
            }
            assert_eq!(files_in(&engine.media_dir()).len(), 3);

            // The count goes with its vault.
            *engine.interrupted_import() = Some(1);
            engine.delete_vault(PASSWORD.to_string()).unwrap();
            engine.create_vault(PASSWORD.to_string()).unwrap();
            assert_eq!(engine.last_interrupted_import(), None);
        }
    }

    /// The import hangs through the lock of `delete_vault`: a new vault is not
    /// told of what it had added to the old one.
    #[test]
    fn an_import_that_outlives_its_vault_leaves_no_count() {
        let _serial = serial();
        let (_dir, engine) = unlocked_engine();
        let import = |deleted: bool| {
            let watch = Arc::new(Unwatched);
            let ended = engine.run_transfer(TransferKind::Import, watch, |vault, _| {
                if deleted {
                    engine.forget_interrupted_import();
                }
                engine.keep_interrupted_import(vault.transfer, 3);
                Ok(())
            });
            ended.unwrap();
            engine.last_interrupted_import()
        };
        assert_eq!(import(true), None);
        assert_eq!(import(false), Some(3), "the next import");
    }

    /// The archive has a newer copy of an entry that is locked and of one that
    /// is invisible, neither listed: both stay as they are, and all that is told
    /// is that two entries were skipped.
    #[test]
    fn an_import_leaves_a_hidden_twin_alone_and_only_counts_it() {
        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        let [listed, locked, invisible] = ["Listed", "Locked", "Invisible"].map(|title| {
            let id = engine.create_entry(title.to_string(), None).unwrap();
            write_text(&engine, &id, title);
            id
        });
        let export = export_to(&engine, dir.path(), false, Arc::new(Unwatched)).unwrap();
        let archive = dir.path().join(export.file_name);
        engine.set_entry_locked(locked.clone(), true).unwrap();
        engine
            .open_invisible_vault("vault-a-pw".to_string())
            .unwrap();
        engine.set_entry_invisible(invisible.clone(), true).unwrap();
        engine.close_invisible_vault();
        engine.lock_second_lock();
        let sql = "UPDATE entries SET title = 'Here', updated_at = 1000";
        assert_eq!(engine.state.lock().unwrap().execute(sql, []).unwrap(), 3);
        let stored = |id: &String| {
            let conn = engine.state.lock().unwrap();
            let row = db::get_entry(&conn, id).unwrap().unwrap();
            let body = db::get_entry_content(&conn, id).unwrap();
            (serde_json::to_value(row).unwrap(), body)
        };
        let before = [stored(&locked), stored(&invisible)];

        let result = import(&engine, &archive, ImportSourceFfi::MemloreZip, None).unwrap();
        assert_eq!(result, counts(1, 2));
        assert_eq!([stored(&locked), stored(&invisible)], before);
        let page = engine.list_entries(None, 0).unwrap();
        let shown: Vec<_> = page
            .items
            .into_iter()
            .map(|row| (row.id, row.title))
            .collect();
        assert_eq!(shown, [(listed, Some("Listed".to_string()))]);
    }

    /// Overwrites `bytes` in the header of the last member of the zip at `path`,
    /// at `offset` of its record in the central directory.
    fn patch_header(path: &Path, offset: usize, bytes: &[u8]) {
        let mut zip = std::fs::read(path).unwrap();
        let record = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        zip[record + offset..][..bytes.len()].copy_from_slice(bytes);
        std::fs::write(path, zip).unwrap();
    }

    type Case<'a> = (&'a str, ImportSourceFfi, PathBuf, TransferLimits);

    /// Every text by which the engine says that it cannot use an archive or
    /// folder is `Format`, and nothing is added.
    #[test]
    fn a_damaged_or_unsupported_source_is_a_format_error() {
        use ImportSourceFfi::*;
        const MANIFEST: (&str, &str) = ("manifest.json", r#"{"schema_version":2}"#);
        const JOURNALS: (&str, &str) = ("journals.json", "[]");
        const ENTRIES: (&str, &str) = ("entries.jsonl", "{}");

        let _serial = serial();
        let (dir, engine) = unlocked_engine();
        let phone = TransferLimits::phone();
        let folders = std::cell::Cell::new(0);
        let folder = || {
            folders.set(folders.get() + 1);
            let path = dir.path().join(format!("source-{}", folders.get()));
            std::fs::create_dir(&path).unwrap();
            path
        };
        let zip = |files: &[(&str, &str)]| {
            let files: Vec<_> = files
                .iter()
                .map(|(name, s)| (*name, s.to_string()))
                .collect();
            zip_of(&folder(), &files)
        };
        let patched = |files: &[(&str, &str)], offset: usize, bytes: &[u8]| {
            let path = zip(files);
            patch_header(&path, offset, bytes);
            path
        };
        // Those of an Apple Journal export: a name and the content, or none for
        // 64 MB and one byte.
        let apple = |files: &[(&str, Option<&str>)]| {
            let root = folder();
            for name in ["Entries", "Resources"] {
                std::fs::create_dir(root.join(name)).unwrap();
            }
            for (name, content) in files {
                let file = std::fs::File::create(root.join(name)).unwrap();
                match content {
                    Some(content) => std::fs::write(root.join(name), content).unwrap(),
                    None => file.set_len(64 * 1024 * 1024 + 1).unwrap(),
                }
            }
            root
        };
        let garbage = folder().join("garbage.zip");
        std::fs::write(&garbage, "not a zip").unwrap();
        let undeflatable = zip(&[("Journal.json", "{}")]);
        let mut bytes = std::fs::read(&undeflatable).unwrap();
        bytes[30 + "Journal.json".len()] = 0xFF;
        std::fs::write(&undeflatable, bytes).unwrap();

        let no_text = TransferLimits { text: 1, ..phone };
        let no_entry = TransferLimits {
            entries: 0,
            ..phone
        };
        let whole = [MANIFEST, JOURNALS, ENTRIES];
        let img = |src: &str| format!(r#"<div class="bodyText">x</div><img src="{src}">"#);
        let cases: Vec<Case> = vec![
            (
                "Invalid zip: invalid Zip archive: ",
                MemloreZip,
                garbage.clone(),
                phone,
            ),
            (
                "Invalid zip: invalid Zip archive: ",
                DayOneZip,
                garbage.clone(),
                phone,
            ),
            (
                "Invalid zip: invalid Zip archive: ",
                JourneyZip,
                garbage,
                phone,
            ),
            (
                "Archive is missing manifest.json",
                MemloreZip,
                zip(&[JOURNALS]),
                phone,
            ),
            (
                "Archive is missing journals.json",
                MemloreZip,
                zip(&[MANIFEST]),
                phone,
            ),
            (
                "Archive is missing entries.jsonl",
                MemloreZip,
                zip(&[MANIFEST, JOURNALS]),
                phone,
            ),
            (
                "Unsupported schema_version 3",
                MemloreZip,
                zip(&[("manifest.json", r#"{"schema_version":3}"#)]),
                phone,
            ),
            (
                "Unsupported Day One export version",
                DayOneZip,
                zip(&whole),
                phone,
            ),
            (
                "No JSON entry files found in Journey ZIP",
                JourneyZip,
                zip(&[]),
                phone,
            ),
            (
                "The archive holds more than 2 files",
                MemloreZip,
                zip(&whole),
                TransferLimits {
                    members: 2,
                    ..phone
                },
            ),
            (
                "The archive holds more than 0 entries",
                MemloreZip,
                zip(&whole),
                no_entry,
            ),
            (
                "The archive holds more than 0 entries",
                DayOneZip,
                zip(&[("Journal.json", r#"{"entries":[{}]}"#)]),
                no_entry,
            ),
            (
                "manifest.json is not valid JSON",
                MemloreZip,
                zip(&[("manifest.json", "[")]),
                phone,
            ),
            (
                "journals.json is not valid JSON",
                MemloreZip,
                zip(&[MANIFEST, ("journals.json", "[")]),
                phone,
            ),
            (
                "Journal.json is not valid JSON",
                DayOneZip,
                zip(&[("Journal.json", "[")]),
                phone,
            ),
            (
                "manifest.json is larger than ",
                MemloreZip,
                zip(&whole),
                TransferLimits {
                    manifest: 1,
                    ..phone
                },
            ),
            (
                "journals.json is larger than ",
                MemloreZip,
                zip(&whole),
                no_text,
            ),
            (
                "tags.json is larger than ",
                MemloreZip,
                zip(&[MANIFEST, JOURNALS, ("tags.json", "[    ]"), ENTRIES]),
                TransferLimits { text: 4, ..phone },
            ),
            (
                "entries.jsonl is larger than ",
                MemloreZip,
                zip(&whole),
                TransferLimits { member: 1, ..phone },
            ),
            (
                "Journal.json is larger than ",
                DayOneZip,
                zip(&[("Journal.json", "{}")]),
                no_text,
            ),
            // The flag of a member with a password.
            (
                "Failed to open manifest.json: unsupported Zip archive: ",
                MemloreZip,
                patched(&[MANIFEST], 8, &[1]),
                phone,
            ),
            (
                "Failed to read entries.jsonl: Invalid checksum",
                MemloreZip,
                patched(&whole, 16, &[0; 4]),
                phone,
            ),
            (
                "Failed to read journals.json: it holds more than it declares",
                MemloreZip,
                patched(&[MANIFEST, JOURNALS], 24, &[1, 0, 0, 0]),
                phone,
            ),
            (
                "Failed to read Journal.json: corrupt deflate stream",
                DayOneZip,
                undeflatable,
                phone,
            ),
            (
                "Apple Journal preflight: missing Entries directory: ",
                AppleJournalFolder,
                folder(),
                phone,
            ),
            (
                "Apple Journal preflight: HTML exceeds ",
                AppleJournalFolder,
                apple(&[("Entries/1.html", None)]),
                phone,
            ),
            (
                "Apple Journal preflight: JSON exceeds ",
                AppleJournalFolder,
                apple(&[("Resources/1.json", None)]),
                phone,
            ),
            (
                "Apple Journal preflight: ambiguous ",
                AppleJournalFolder,
                apple(&[
                    ("Resources/1.png", Some("a")),
                    ("Resources/1.jpg", Some("b")),
                ]),
                phone,
            ),
            (
                "Apple Journal preflight: rejected media src ",
                AppleJournalFolder,
                apple(&[("Entries/1.html", Some(&img("https://example.com/1.png")))]),
                phone,
            ),
            (
                "Apple Journal preflight: path escapes the export root: ",
                AppleJournalFolder,
                apple(&[("Entries/1.html", Some(&img("../../1.png")))]),
                phone,
            ),
        ];
        let journals = engine.list_journals().unwrap();
        for (text, source, path, limits) in cases {
            let mut said = String::new();
            let watch = Arc::new(Unwatched);
            let refused = engine.run_transfer(TransferKind::Import, watch, |vault, control| {
                let path = path.to_string_lossy();
                let read = engine.read_source(vault, control, &limits, &path, source, None);
                said = read.as_ref().err().cloned().unwrap_or_default();
                read.map(drop)
            });
            assert!(said.starts_with(text), "{text}: {said}");
            assert!(
                matches!(refused, Err(MemloreError::Format { .. })),
                "{text}: {refused:?}"
            );
            assert!(!format!("{refused:?}").contains("source-"), "{refused:?}");
        }
        assert_eq!(engine.list_journals().unwrap(), journals);
        assert_eq!(engine.entry_count().unwrap(), 0);

        // It could not be read, which says nothing about its content.
        let nothing = dir.path().join("nothing");
        let file = zip(&whole);
        for (source, path) in [
            (MemloreZip, &nothing),
            (AppleJournalFolder, &nothing),
            (MarkdownFolder, &file),
        ] {
            let failed = import(&engine, path, source, None);
            assert!(matches!(failed, Err(MemloreError::Io { .. })), "{failed:?}");
            assert!(!format!("{failed:?}").contains("source-"), "{failed:?}");
        }
    }
}

//! E1/E2 Export Backend
//!
//! The bodies of the desktop's export commands:
//!
//! - `export_data_after_catchup_guard` — writes a `.memlore.zip` archive (JSON
//!   format) or plain-text zip to a caller-supplied path.
//! - `export_selection_after_catchup_guard` — the same archive for an
//!   [`ExportSelection`], which takes the vault in short steps; the phone's
//!   export, without the snapshot.
//! - `list_markdown_export_entries_inner` — lists what the frontend renders for
//!   the Markdown export; carries the sync catch-up guard for that path.
//! - `write_markdown_zip` — receives frontend-rendered Markdown strings and
//!   writes them into a zip at `dest`.
//!
//! The archive contains, in this order (readers go by name):
//!
//! - `media/<id>.<ext>` — binary media blobs (missing files are skipped)
//! - `entries.jsonl`  — one `ExportedEntry` JSON object per line (plaintext fields)
//! - `journals.json`  — array of all journals
//! - `tags.json`      — array of all tags
//! - `full_snapshot.json` — complete SQLite-backed app state for full restore
//! - `manifest.json`  — counts and metadata
//!
//! An entry can be locked, hidden or deleted between two steps. The journals and
//! tags are therefore read last, in one step with a look at which entries still
//! belong: what an entry that no longer does has left in the archive is taken
//! out again. The step that puts the archive in its place looks once more.
//!
//! `ops::backup::write_complete_memlore_backup` (used only by the automatic
//! pre-recovery backup in `sync::recovery`, never by
//! `export_data_after_catchup_guard` below) writes the same archive shape but,
//! when a db_key is available, encrypts `full_snapshot.json` into
//! `full_snapshot.json.enc` — see its doc comment for details. The
//! user-facing manual export below is unaffected and always writes plaintext
//! `full_snapshot.json`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::TryLockError;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter, ZIP64_BYTES_THR};

use crate::db;
use crate::ops::backup::{
    format_iso8601_utc, is_safe_zip_component, ExportManifest, ExportSummary, SCHEMA_VERSION,
};
use crate::ops::transfer::{
    check_room, with_vault, Stoppable, TransferControl, TransferLimits, VaultAccess, MAX_STEP_BYTES,
};
use crate::sync::cloud_config::{make_configured_provider, CloudCredentialStore};
use crate::{AppState, EncryptionKeyState};

// ─── Export enums ─────────────────────────────────────────────────────────────

/// Which file format to produce.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// `.memlore.zip` — JSON + media (default, E1 behavior).
    MemloreJson,
    /// One `.md` file per entry inside a zip.  Markdown is rendered by the
    /// frontend and passed via `write_markdown_zip`.
    Markdown,
    /// Plain-text extraction — `content_text` only, no rich structure.
    PlainText,
}

impl Default for ExportFormat {
    fn default() -> Self {
        Self::MemloreJson
    }
}

/// Which entries to include in the export.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExportScope {
    /// All entries across all journals.
    All,
    /// Entries belonging to a specific journal.
    Journal { journal_id: String },
    /// Entries whose `entry_date` falls within `[start, end]` (Unix seconds).
    DateRange { start: i64, end: i64 },
}

impl Default for ExportScope {
    fn default() -> Self {
        Self::All
    }
}

impl ExportScope {
    fn holds(&self, entry: &db::ExportableEntry) -> bool {
        match self {
            Self::All => true,
            Self::Journal { journal_id } => entry.journal_id == *journal_id,
            Self::DateRange { start, end } => (*start..=*end).contains(&entry.entry_date),
        }
    }
}

/// Whose view of the vault an export writes down.
#[derive(Debug, Clone)]
pub enum ExportSelection {
    /// The desktop's backup: locked entries are in, every invisible one is out,
    /// also while its vault is open.
    Desktop,
    /// What the lists show readably: nothing invisible but the content of the
    /// open `vault`, and nothing locked unless `view` is `Revealed`.
    ///
    /// Both are those of the moment the export started, and it does not learn
    /// when they change: see [`ExportJob::vault`].
    Readable {
        view: db::LockedView,
        vault: Option<String>,
    },
}

// ─── Progress event ───────────────────────────────────────────────────────────

pub const SYNC_CATCHUP_INCOMPLETE_ERROR: &str = "SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0";

/// Where an export or import reports how far it is. The commands pass their
/// app handle wrapped in the event they emit; tests pass `None`.
pub trait TransferProgress {
    fn report(&self, percent: u8, phase: &'static str);
}

fn emit_progress(app: &dyn TransferProgress, percent: u8, phase: &'static str) {
    app.report(percent, phase);
}

/// Refuse a user-initiated export until an active sync has finished pulling
/// every peer. Catch-up counts are event-only today, so the stable error shape
/// carries zeroes for callers that need to identify this condition.
fn ensure_export_sync_catchup_complete(
    conn: &rusqlite::Connection,
    credentials: &dyn CloudCredentialStore,
) -> Result<(), String> {
    let sync_is_configured = make_configured_provider(conn, credentials)?.is_some();
    let catchup_complete = db::get_sync_catchup_complete(conn).map_err(|e| e.to_string())?;

    if sync_is_configured && !catchup_complete {
        return Err(SYNC_CATCHUP_INCOMPLETE_ERROR.to_string());
    }

    Ok(())
}

/// The desktop's export. `cancel` stops it, and so does a lock of the app; no
/// file is left then.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn export_data_after_catchup_guard(
    app: Option<&dyn TransferProgress>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
    app_version: &str,
    credentials: &dyn CloudCredentialStore,
    cancel: Option<&AtomicBool>,
) -> Result<ExportSummary, String> {
    {
        let conn = state.lock()?;
        ensure_export_sync_catchup_complete(&conn, credentials)?;
    }

    let control = TransferControl {
        progress: app,
        cancel,
        ..Default::default()
    };
    export_while_unlocked(control, state, key_state, dest, format, scope, app_version)
}

/// What an export works with.
#[derive(Clone, Copy)]
pub struct ExportJob<'a> {
    /// Asked once per step: for the text of at most 25 entries, or for one
    /// attachment. The first step and the last looks at what is selected go over
    /// all entries, but read only their ids and small rows. No file is read or
    /// written meanwhile. The last step puts the finished archive in its place,
    /// so none appears once the vault refuses.
    ///
    /// It has to refuse, or to stop `control`, as soon as the app locks, and for
    /// an [`ExportSelection::Readable`] also when locked entries are covered
    /// again or the open vault closes: the selection stays what it was.
    pub vault: &'a dyn VaultAccess,
    pub control: TransferControl<'a>,
    /// Asked for an attachment that had no file here when the export started,
    /// once its turn has come. It may take long, and the file it names stays the
    /// caller's. `None` exports without them.
    pub media_file: Option<&'a dyn Fn(&db::Media) -> Option<PathBuf>>,
    pub app_version: &'a str,
}

/// Writes the `.memlore.zip` of a selection, behind the same guard as
/// [`export_data_after_catchup_guard`]. `full_snapshot` adds
/// `full_snapshot.json` and every media file of the vault, so a
/// [`ExportSelection::Readable`] export with it is refused.
///
/// The error is `transfer::TRANSFER_CANCELLED` when the `cancel` of `job` was
/// set, and that of its `refuse` when this stopped it. No file is left after any
/// error.
pub fn export_selection_after_catchup_guard(
    job: ExportJob<'_>,
    dest: &Path,
    selection: &ExportSelection,
    full_snapshot: bool,
    credentials: &dyn CloudCredentialStore,
) -> Result<ExportSummary, String> {
    if full_snapshot && !matches!(selection, ExportSelection::Desktop) {
        return Err("A readable export never holds the full snapshot".to_string());
    }
    with_vault(job.vault, |conn| {
        ensure_export_sync_catchup_complete(conn, credentials)
    })?;
    export_to_dest(
        job,
        &TransferLimits::desktop().with_free_space_of(folder_of(dest)),
        dest,
        ExportFormat::MemloreJson,
        &ExportScope::All,
        selection,
        full_snapshot,
    )
}

// ─── Output structs ───────────────────────────────────────────────────────────

/// Per-entry record written to `entries.jsonl`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportedEntry {
    pub id: String,
    pub journal_id: String,
    pub entry_date: i64,
    pub title: Option<String>,
    pub content_text: Option<String>,
    pub yjs_doc_b64: Option<String>,
    pub preview_text: Option<String>,
    pub emotion: Option<String>,
    pub location_label: Option<String>,
    pub location_address: Option<String>,
    pub weather_summary: Option<String>,
    pub weather_icon: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub is_favorite: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub tags: Vec<String>,
    pub media: Vec<ExportedMedia>,
}

/// Media attachment metadata embedded inside each `ExportedEntry`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportedMedia {
    pub id: String,
    pub file_name: String,
    pub mime_type: String,
    pub size_bytes: Option<i64>,
    pub sha256: Option<String>,
    // Not in archives of v0.3.0 and older; those builds ignore them.
    pub insertion_mode: Option<String>,
    pub sort_order: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_seconds: Option<f64>,
}

// ─── Core export logic ────────────────────────────────────────────────────────

/// How many entries are read in one step.
const ENTRIES_PER_STEP: usize = 25;
/// How much of an attachment is copied between two looks at a cancel.
const COPY_BUFFER: usize = 1024 * 1024;
const ENTRIES_MEMBER: &str = "entries.jsonl";
/// How often a finished archive is written again because something in it left the
/// selection meanwhile.
const MAX_REWRITES: usize = 3;
/// How long a step waits before it asks for the connection again.
const CONNECTION_RETRY: Duration = Duration::from_millis(5);
const JOURNAL_CHANGED: &str = "The journal changed during the export. Export again.";
const ATTACHMENT_CHANGED: &str = "An attachment changed during the export. Export again.";

/// The desktop's vault, which refuses while the app is locked. A step holds the
/// key and the connection; between two steps both are free, also to lock the app.
///
/// A step never waits for the connection while it holds the key: other commands
/// ask for the key while they hold the connection.
struct UnlockedVault<'a> {
    state: &'a AppState,
    key_state: &'a EncryptionKeyState,
    control: TransferControl<'a>,
}

impl VaultAccess for UnlockedVault<'_> {
    fn with_conn(
        &self,
        f: &mut dyn FnMut(&rusqlite::Connection) -> Result<(), String>,
    ) -> Result<(), String> {
        let connection = self.state.db_handle();
        loop {
            let has_run = self.key_state.with_key(|_key| {
                let conn = match connection.try_lock() {
                    Ok(conn) => conn,
                    // As `AppState::lock` does.
                    Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(TryLockError::WouldBlock) => return Ok(false),
                };
                f(&conn)?;
                Ok(true)
            })?;
            if has_run {
                return Ok(());
            }
            self.control.check_cancel()?;
            std::thread::sleep(CONNECTION_RETRY);
        }
    }
}

/// The desktop's export for tests only (this crate's, or a `test-support`
/// build), without the sync catch-up guard: every other caller takes [`export_data_after_catchup_guard`] or
/// [`export_selection_after_catchup_guard`].
#[cfg(any(test, feature = "test-support"))]
pub fn export_data_inner(
    app: Option<&dyn TransferProgress>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
    app_version: &str,
) -> Result<ExportSummary, String> {
    let control = TransferControl {
        progress: app,
        ..Default::default()
    };
    export_while_unlocked(control, state, key_state, dest, format, scope, app_version)
}

/// The app stays usable meanwhile: the entries are read in steps, the snapshot in
/// one, and the last look at the vault decides which entries stay in the archive.
/// Every step and every write to the archive asks for the key: once the app is
/// locked, nothing more of the journal gets on the disk.
fn export_while_unlocked(
    control: TransferControl<'_>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
    app_version: &str,
) -> Result<ExportSummary, String> {
    let dest = PathBuf::from(dest);
    let ensure_unlocked = || key_state.with_key(|_key| Ok(()));
    // Before the destination is looked at: asking a folder for its free space
    // already reaches out to a network path.
    ensure_unlocked()?;
    let job = ExportJob {
        vault: &UnlockedVault {
            state,
            key_state,
            control,
        },
        control: TransferControl {
            refuse: Some(&ensure_unlocked),
            ..control
        },
        media_file: None,
        app_version,
    };
    export_to_dest(
        job,
        &TransferLimits::desktop().with_free_space_of(folder_of(&dest)),
        &dest,
        format,
        &scope,
        &ExportSelection::Desktop,
        matches!(scope, ExportScope::All),
    )
}

fn export_to_dest(
    job: ExportJob<'_>,
    limits: &TransferLimits,
    dest: &Path,
    format: ExportFormat,
    scope: &ExportScope,
    selection: &ExportSelection,
    full_snapshot: bool,
) -> Result<ExportSummary, String> {
    let result = match format {
        ExportFormat::MemloreJson => {
            write_memlore_zip(job, limits, dest, scope, selection, full_snapshot)
        }
        ExportFormat::PlainText => write_text_zip(job, dest, scope, selection),
        // Markdown export is a two-step frontend-driven flow: the frontend
        // renders Markdown and calls write_markdown_zip directly.
        ExportFormat::Markdown => Err(
            "Markdown export requires write_markdown_zip — call that command instead".to_string(),
        ),
    };
    match result {
        Ok(summary) => {
            job.control.report(100, "done");
            Ok(summary)
        }
        // What fails after a cancel or a lock fails because of it.
        Err(e) => Err(job.control.check().err().unwrap_or(e)),
    }
}

/// The folder that `dest` is in.
fn folder_of(dest: &Path) -> &Path {
    dest.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// The archive until it is complete: a new file beside its destination, deleted
/// when this is dropped.
struct PartialFile {
    path: PathBuf,
}

impl PartialFile {
    fn create(folder: &Path) -> Result<(Self, File), String> {
        // No name of the user's, and never a file that is there already.
        let path = folder.join(format!("memlore-export-{}.tmp", uuid::Uuid::new_v4()));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("Failed to create export file: {e}"))?;
        Ok((Self { path }, file))
    }

    /// Puts the finished archive at `dest`, in one hold of the vault with the
    /// look at whether all of it `still_belongs` there. If not, returns it.
    fn move_to(
        self,
        dest: &Path,
        job: ExportJob<'_>,
        still_belongs: impl FnOnce(&rusqlite::Connection) -> Result<bool, String>,
    ) -> Result<Option<Self>, String> {
        job.control.check()?;
        with_vault(job.vault, |conn| {
            if !still_belongs(conn)? {
                return Ok(Some(self));
            }
            // It can have been stopped while it waited for the vault.
            job.control.check_cancel()?;
            std::fs::rename(&self.path, dest)
                .map_err(|e| format!("Failed to finalize export file: {e}"))?;
            Ok(None)
        })
    }
}

impl Drop for PartialFile {
    /// Finds nothing after a rename.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct ArchiveWriter<'a> {
    // The first field is dropped first: Windows deletes no open file.
    zip: ZipWriter<Stoppable<'a, File>>,
    partial: PartialFile,
    control: TransferControl<'a>,
}

impl<'a> ArchiveWriter<'a> {
    fn create(folder: &Path, control: TransferControl<'a>) -> Result<Self, String> {
        let (partial, file) = PartialFile::create(folder)?;
        Ok(Self {
            zip: ZipWriter::new(control.stoppable(file)),
            partial,
            control,
        })
    }

    /// Opens a finished archive again.
    fn reopen(partial: PartialFile, control: TransferControl<'a>) -> Result<Self, String> {
        let file = File::options()
            .read(true)
            .write(true)
            .open(&partial.path)
            .map_err(|e| format!("Failed to open export file: {e}"))?;
        Ok(Self {
            zip: ZipWriter::new_append(control.stoppable(file))
                .map_err(|e| format!("zip reopen: {e}"))?,
            partial,
            control,
        })
    }

    fn start(&mut self, member: &str, method: CompressionMethod) -> Result<(), String> {
        let options = SimpleFileOptions::default().compression_method(method);
        self.zip
            .start_file(member, options)
            .map_err(|e| format!("zip start: {e}"))
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.zip
            .write_all(bytes)
            .map_err(|e| format!("zip write: {e}"))
    }

    fn add(&mut self, member: &str, bytes: &[u8]) -> Result<(), String> {
        self.start(member, CompressionMethod::Deflated)
            .and_then(|()| self.write(bytes))
            .map_err(|e| format!("{member}: {e}"))
    }

    /// Copies an attachment and returns its sha256, or `None` when it cannot be
    /// read to its end. The archive is then as it was before.
    fn add_media(
        &mut self,
        member: &str,
        mut file: File,
        buffer: &mut [u8],
        progress: &mut Progress<'_>,
    ) -> Result<Option<String>, String> {
        let method = if is_compressed_already(member) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        self.start(member, method)?;
        let mut hasher = Sha256::new();
        loop {
            match file.read(buffer) {
                Ok(0) => return Ok(Some(hex::encode(hasher.finalize()))),
                Ok(n) => {
                    hasher.update(&buffer[..n]);
                    self.write(&buffer[..n])?;
                    progress.add(n as u64);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    log::warn!("export: skipping media that cannot be read: {e}");
                    self.zip
                        .abort_file()
                        .map_err(|e| format!("zip abort: {e}"))?;
                    return Ok(None);
                }
            }
        }
    }

    /// The same archive, in a new file, with only these `members` and, of the
    /// entries, only those whose place in `entries` is true.
    fn keep_only(self, members: &HashSet<String>, entries: &[bool]) -> Result<Self, String> {
        let failed = |e: zip::result::ZipError| format!("zip rewrite: {e}");
        // Deleted last, once `archive` has closed it.
        let old_file = self.partial;
        let file = self.zip.finish().map_err(failed)?.into_inner();
        let mut archive = ZipArchive::new(file).map_err(failed)?;
        let mut kept = Self::create(folder_of(&old_file.path), self.control)?;
        for i in 0..archive.len() {
            let member = archive.by_index(i).map_err(failed)?;
            if member.name() == ENTRIES_MEMBER {
                kept.start(ENTRIES_MEMBER, CompressionMethod::Deflated)?;
                let mut lines = BufReader::new(member);
                let mut line = Vec::new();
                for keep in entries {
                    line.clear();
                    lines
                        .read_until(b'\n', &mut line)
                        .map_err(|e| format!("zip rewrite: {e}"))?;
                    if *keep {
                        kept.write(&line)?;
                    }
                }
            } else if members.contains(member.name()) {
                kept.zip.raw_copy_file(member).map_err(failed)?;
            }
        }
        Ok(kept)
    }

    fn finish(self) -> Result<PartialFile, String> {
        self.zip.finish().map_err(|e| format!("zip finish: {e}"))?;
        Ok(self.partial)
    }
}

/// Deflate makes nothing of these smaller, and takes long to find out.
fn is_compressed_already(member: &str) -> bool {
    let extension = member
        .rsplit_once('.')
        .map_or("", |(_, extension)| extension);
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "heic" | "webp" | "mp4" | "mov" | "m4a" | "mp3" | "pdf"
    )
}

/// `media/<id>.<ext>`, or `None` when the id or the extension would make a path
/// of its own (zip slip).
fn media_member(id: &str, file_name: &str) -> Option<String> {
    let extension = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    (is_safe_zip_component(id) && is_safe_zip_component(extension))
        .then(|| format!("media/{id}.{extension}"))
}

/// The size of a file that is here.
fn file_size(path: &str) -> Option<u64> {
    let file = std::fs::metadata(path).ok()?;
    file.is_file().then(|| file.len())
}

fn recorded_size(media: &db::Media) -> u64 {
    media.file_size.map_or(0, |size| size.max(0) as u64)
}

/// Reports a part of an export between two percentages, each number once.
struct Progress<'a> {
    control: TransferControl<'a>,
    from: u8,
    to: u8,
    total: u64,
    done: u64,
    reported: u8,
}

impl<'a> Progress<'a> {
    fn new(control: TransferControl<'a>, from: u8, to: u8, total: u64) -> Self {
        Self {
            control,
            from,
            to,
            total,
            done: 0,
            reported: from,
        }
    }

    fn add(&mut self, done: u64) {
        self.done = self.done.saturating_add(done).min(self.total);
        let part = u128::from(self.to - self.from) * u128::from(self.done);
        let percent = self.from + (part / u128::from(self.total.max(1))) as u8;
        if percent != self.reported {
            self.reported = percent;
            self.control.report(percent, "writing");
        }
    }
}

/// An attachment to write.
struct PlannedMedia {
    id: String,
    /// The entry that must still be selected when its turn comes. `None` for a
    /// snapshot, which takes the attachments of every entry.
    entry_id: Option<String>,
    storage_path: String,
    recorded_size: u64,
    /// Its file was here when the export started.
    was_here: bool,
}

/// An entry as one step reads it.
struct EntryRow {
    entry: db::Entry,
    yjs_doc: Option<Vec<u8>>,
    tags: Vec<String>,
    media: Vec<db::Media>,
}

/// An entry whose line is in the archive.
struct WrittenEntry {
    id: String,
    /// Media id, and the member for its file, which the archive may not have.
    /// `None` when its name is unsafe.
    media: Vec<(String, Option<String>)>,
}

fn write_memlore_zip(
    job: ExportJob<'_>,
    limits: &TransferLimits,
    dest: &Path,
    scope: &ExportScope,
    selection: &ExportSelection,
    full_snapshot: bool,
) -> Result<ExportSummary, String> {
    let control = job.control;
    let is_selected = |conn: &rusqlite::Connection, id: &str| -> Result<bool, String> {
        Ok(selected_entries(conn, selection, Some(id))?
            .iter()
            .any(|entry| scope.holds(entry)))
    };

    // ── What there is to write ──────────────────────────────────────────────
    control.check()?;
    control.report(5, "collecting");
    let (entry_ids, planned) = with_vault(job.vault, |conn| {
        let mut entry_ids = Vec::new();
        for entry in selected_entries(conn, selection, None)? {
            if scope.holds(&entry) {
                entry_ids.push(entry.id);
            }
        }
        let mut planned = Vec::new();
        if full_snapshot {
            let media =
                db::list_backup_media_files(conn).map_err(|e| format!("list media: {e}"))?;
            planned.extend(media.into_iter().map(|m| PlannedMedia {
                was_here: Path::new(&m.storage_path).exists(),
                id: m.id,
                entry_id: None,
                storage_path: m.storage_path,
                recorded_size: 0,
            }));
        } else {
            for id in &entry_ids {
                let media = db::get_media_for_entry(conn, id)
                    .map_err(|e| format!("get_media_for_entry {id}: {e}"))?;
                planned.extend(media.into_iter().map(|m| PlannedMedia {
                    was_here: Path::new(&m.storage_path).exists(),
                    recorded_size: recorded_size(&m),
                    id: m.id,
                    entry_id: Some(m.entry_id),
                    storage_path: m.storage_path,
                }));
            }
        }
        Ok((entry_ids, planned))
    })?;

    // The zip writer makes no larger member (its options would need zip64).
    let largest = limits.member.min(ZIP64_BYTES_THR);
    let media_bytes = planned
        .iter()
        .map(|m| match file_size(&m.storage_path) {
            Some(size) => size,
            // Written only if somebody can fetch it.
            None if job.media_file.is_some() => m.recorded_size,
            None => 0,
        })
        .filter(|size| *size <= largest)
        .fold(0, u64::saturating_add);
    // A rewrite needs room for a second copy for a while, which is not counted:
    // without it the export fails then, and leaves nothing.
    check_room(limits, media_bytes.saturating_add(media_bytes / 10))?;

    control.report(15, "writing");
    let mut archive = ArchiveWriter::create(folder_of(dest), control)?;

    // ── media/ ──────────────────────────────────────────────────────────────
    // The sha256 of each file in the archive, by member.
    let mut stored: HashMap<String, String> = HashMap::new();
    // The members whose file is not here or cannot be exported.
    let mut left_out: HashSet<String> = HashSet::new();
    let mut progress = Progress::new(control, 15, 75, media_bytes);
    let mut buffer = vec![0; COPY_BUFFER];
    for PlannedMedia {
        id,
        entry_id,
        was_here,
        ..
    } in &planned
    {
        control.check()?;
        let media = with_vault(job.vault, |conn| {
            if let Some(entry_id) = entry_id {
                if !is_selected(conn, entry_id)? {
                    return Ok(None);
                }
            }
            let media = db::get_media(conn, id).map_err(|e| format!("get_media {id}: {e}"))?;
            Ok(media.filter(|m| {
                entry_id
                    .as_ref()
                    .is_none_or(|entry_id| m.entry_id == *entry_id)
            }))
        })?;
        let Some(media) = media else {
            continue;
        };
        let Some(member) = media_member(&media.id, &media.file_name) else {
            log::warn!("export: skipping media {id} — unsafe id or extension");
            continue;
        };
        let file = match File::open(&media.storage_path) {
            Ok(file) => Some(file),
            // Deleted or replaced (video compression) since the export started: a
            // backup must not leave it out silently.
            Err(e) if *was_here && e.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("Failed to read media {}: {e}", media.storage_path));
            }
            Err(_) if *was_here => None,
            Err(_) => job
                .media_file
                .and_then(|fetch| File::open(fetch(&media)?).ok()),
        };
        let Some(file) = file.filter(|f| f.metadata().is_ok_and(|m| m.len() <= largest)) else {
            log::warn!("export: skipping media {id} — no file, or too large");
            left_out.insert(member);
            continue;
        };
        match archive.add_media(&member, file, &mut buffer, &mut progress)? {
            Some(sha256) => {
                stored.insert(member, sha256);
            }
            None => {
                left_out.insert(member);
            }
        }
    }

    // ── entries.jsonl ───────────────────────────────────────────────────────
    archive.start(ENTRIES_MEMBER, CompressionMethod::Deflated)?;
    let mut written: Vec<WrittenEntry> = Vec::new();
    let mut progress = Progress::new(control, 75, 95, entry_ids.len() as u64);
    let mut left = &entry_ids[..];
    while !left.is_empty() {
        control.check()?;
        let (rows, taken) = with_vault(job.vault, |conn| {
            let (mut rows, mut taken, mut bytes) = (Vec::new(), 0, 0);
            for id in left.iter().take(ENTRIES_PER_STEP) {
                if bytes >= MAX_STEP_BYTES {
                    break;
                }
                taken += 1;
                if !is_selected(conn, id)? {
                    continue;
                }
                if let Some(row) = read_entry(conn, id)? {
                    bytes += row.yjs_doc.as_ref().map_or(0, Vec::len)
                        + row.entry.content_text.as_ref().map_or(0, String::len);
                    rows.push(row);
                }
            }
            Ok((rows, taken))
        })?;
        left = &left[taken..];
        for row in rows {
            control.check()?;
            let (line, entry) = entry_line(row, &stored)?;
            archive.write(&line)?;
            written.push(entry);
        }
        progress.add(taken as u64);
    }

    // ── What still belongs, and the members that depend on it ───────────────
    let look = |conn: &rusqlite::Connection, written: &[WrittenEntry]| -> Result<_, String> {
        let selected = selected_ids(conn, selection, scope)?;
        let belongs: Vec<bool> = written.iter().map(|e| selected.contains(&e.id)).collect();
        // An entry that was away at its turn has no line. It must not be left out
        // silently when it is back.
        let has_line: HashSet<&str> = written.iter().map(|e| e.id.as_str()).collect();
        let is_back = |id: &String| selected.contains(id) && !has_line.contains(id.as_str());
        if entry_ids.iter().any(is_back) {
            return Err(JOURNAL_CHANGED.to_string());
        }
        let journals = selected_journals(conn, selection)?;
        let ids = still_there(written, &belongs).map(|entry| entry.id.as_str());
        let tags = selected_tags(conn, selection, ids)?;
        Ok((belongs, journals, tags))
    };
    // An unreadable file of an entry that went before its line was due can have
    // left bytes in the archive without being a member.
    let mut must_rewrite = written.len() != entry_ids.len();
    for _ in 0..=MAX_REWRITES {
        control.check()?;
        let ((belongs, journals, tags), snapshot) = with_vault(job.vault, |conn| {
            let selected = look(conn, &written)?;
            let snapshot = if full_snapshot {
                let snapshot =
                    db::export_full_snapshot(conn).map_err(|e| format!("snapshot export: {e}"))?;
                let media =
                    db::list_backup_media_files(conn).map_err(|e| format!("list media: {e}"))?;
                Some((snapshot, media))
            } else {
                None
            };
            // An attachment that came or was replaced (video compression) after
            // the attachments were written: the archive would name it, and a
            // backup must not leave its file out silently.
            let ensure_known = |id: &str, member: Option<&String>| {
                let known = |m: &String| stored.contains_key(m) || left_out.contains(m);
                if member.is_none_or(known) {
                    return Ok(());
                }
                let media = db::get_media(conn, id).map_err(|e| format!("get_media: {e}"))?;
                if media.is_some_and(|m| file_size(&m.storage_path).is_some()) {
                    return Err(ATTACHMENT_CHANGED.to_string());
                }
                Ok(())
            };
            for (id, member) in still_there(&written, &selected.0).flat_map(|e| &e.media) {
                ensure_known(id, member.as_ref())?;
            }
            for m in snapshot.iter().flat_map(|(_, media)| media) {
                ensure_known(&m.id, media_member(&m.id, &m.file_name).as_ref())?;
            }
            Ok((selected, snapshot))
        })?;

        let mut media_count = 0;
        let mut members: HashSet<String> = HashSet::new();
        let mut skipped: HashSet<&str> = HashSet::new();
        let mut count = |id, member: Option<String>| {
            match member.filter(|member| stored.contains_key(member)) {
                Some(member) => members.insert(member),
                None => skipped.insert(id),
            };
        };
        for entry in still_there(&written, &belongs) {
            media_count += entry.media.len() as u64;
            for (id, member) in &entry.media {
                count(id, member.clone());
            }
        }
        for media in snapshot.iter().flat_map(|(_, media)| media) {
            count(&media.id, media_member(&media.id, &media.file_name));
        }
        let media_skipped = skipped.len() as u64;
        if must_rewrite || belongs.contains(&false) || members.len() != stored.len() {
            archive = archive.keep_only(&members, &belongs)?;
            stored.retain(|member, _| members.contains(member));
        }
        // The lines that the archive has now.
        let mut belongs = belongs.into_iter();
        written.retain(|_| belongs.next() == Some(true));

        let journals_json =
            serde_json::to_vec(&journals).map_err(|e| format!("journals serialize: {e}"))?;
        archive.add("journals.json", &journals_json)?;
        let tags_json = serde_json::to_vec(&tags).map_err(|e| format!("tags serialize: {e}"))?;
        archive.add("tags.json", &tags_json)?;
        if let Some((snapshot, _)) = &snapshot {
            let snapshot_json = serde_json::to_vec(snapshot)
                .map_err(|e| format!("full_snapshot serialize: {e}"))?;
            archive.add("full_snapshot.json", &snapshot_json)?;
        }

        // ── manifest.json ───────────────────────────────────────────────────
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| format!("System clock error: {e}"))?
            .as_secs();
        let summary = ExportSummary {
            entry_count: written.len() as u64,
            journal_count: journals.len() as u64,
            tag_count: tags.len() as u64,
            media_count,
            media_skipped,
        };
        let manifest = ExportManifest {
            schema_version: SCHEMA_VERSION,
            exported_at: format_iso8601_utc(now_secs),
            app_version: job.app_version.to_string(),
            entry_count: summary.entry_count,
            journal_count: summary.journal_count,
            tag_count: summary.tag_count,
            media_count: summary.media_count,
            media_only_in_cloud: Vec::new(),
        };
        let manifest_json =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("manifest serialize: {e}"))?;
        archive.add("manifest.json", &manifest_json)?;

        // ── Into its place ──────────────────────────────────────────────────
        let partial = archive.finish()?;
        let unplaced = partial.move_to(dest, job, |conn| {
            let (belongs, journals_now, tags_now) = look(conn, &written)?;
            let journals_now: HashSet<&str> = journals_now.iter().map(|j| j.id.as_str()).collect();
            let tags_now: HashSet<&str> = tags_now.iter().map(|t| t.id.as_str()).collect();
            Ok(!belongs.contains(&false)
                && journals
                    .iter()
                    .all(|j| journals_now.contains(j.id.as_str()))
                && tags.iter().all(|t| tags_now.contains(t.id.as_str())))
        })?;
        let Some(partial) = unplaced else {
            return Ok(summary);
        };
        // Also when only a journal or a tag went: the members that are written
        // last have to be taken out.
        must_rewrite = true;
        archive = ArchiveWriter::reopen(partial, control)?;
    }
    Err("The journal kept changing during the export".to_string())
}

/// The `entries` whose place in `belongs` is true.
fn still_there<'a>(
    entries: &'a [WrittenEntry],
    belongs: &'a [bool],
) -> impl Iterator<Item = &'a WrittenEntry> {
    let pairs = entries.iter().zip(belongs);
    pairs.filter_map(|(entry, belongs)| belongs.then_some(entry))
}

fn read_entry(conn: &rusqlite::Connection, id: &str) -> Result<Option<EntryRow>, String> {
    let entry = db::get_entry_raw(conn, id).map_err(|e| format!("get_entry {id}: {e}"))?;
    let Some(entry) = entry else {
        return Ok(None);
    };
    let yjs_doc =
        db::get_entry_content(conn, id).map_err(|e| format!("get_entry_content {id}: {e}"))?;
    let tags =
        db::get_tags_for_entry(conn, id).map_err(|e| format!("get_tags_for_entry {id}: {e}"))?;
    let media =
        db::get_media_for_entry(conn, id).map_err(|e| format!("get_media_for_entry {id}: {e}"))?;
    Ok(Some(EntryRow {
        entry,
        yjs_doc,
        tags: tags.into_iter().map(|tag| tag.name).collect(),
        media,
    }))
}

/// The line of an entry, with the sha256 of those of its files that are `stored`.
fn entry_line(
    row: EntryRow,
    stored: &HashMap<String, String>,
) -> Result<(Vec<u8>, WrittenEntry), String> {
    let EntryRow {
        entry,
        yjs_doc,
        tags,
        media,
    } = row;
    let mut written = WrittenEntry {
        id: entry.id.clone(),
        media: Vec::with_capacity(media.len()),
    };
    let mut exported_media = Vec::with_capacity(media.len());
    for m in media {
        // A file that was renamed since is not found under its new name.
        let member = media_member(&m.id, &m.file_name);
        let sha256 = member.as_ref().and_then(|m| stored.get(m)).cloned();
        written.media.push((m.id.clone(), member));
        exported_media.push(ExportedMedia {
            id: m.id,
            file_name: m.file_name,
            mime_type: m.file_type,
            size_bytes: m.file_size,
            sha256,
            insertion_mode: Some(m.insertion_mode),
            sort_order: Some(m.sort_order),
            width: m.width,
            height: m.height,
            duration_seconds: m.duration_seconds,
        });
    }
    let exported = ExportedEntry {
        id: entry.id,
        journal_id: entry.journal_id,
        entry_date: entry.entry_date,
        title: entry.title,
        content_text: entry.content_text,
        yjs_doc_b64: yjs_doc.map(|bytes| B64.encode(bytes)),
        preview_text: entry.preview_text,
        emotion: entry.emotion,
        location_label: entry.location_label,
        location_address: entry.location_address,
        weather_summary: entry.weather_summary,
        weather_icon: entry.weather_icon,
        latitude: entry.latitude,
        longitude: entry.longitude,
        is_favorite: entry.is_favorite,
        created_at: entry.created_at,
        updated_at: entry.updated_at,
        tags,
        media: exported_media,
    };
    let mut line = serde_json::to_vec(&exported).map_err(|e| format!("entry serialize: {e}"))?;
    line.push(b'\n');
    Ok((line, written))
}

/// Plain-text format: one .txt file per entry, no media.
fn write_text_zip(
    job: ExportJob<'_>,
    dest: &Path,
    scope: &ExportScope,
    selection: &ExportSelection,
) -> Result<ExportSummary, String> {
    let control = job.control;
    control.check()?;
    control.report(5, "collecting");
    let (entries, journal_count, tag_count) = with_vault(job.vault, |conn| {
        let entries = selected_entry_rows(conn, selection, scope)?;
        let journals = selected_journals(conn, selection)?;
        let tags = selected_tags(conn, selection, entries.iter().map(|e| e.id.as_str()))?;
        Ok((entries, journals.len() as u64, tags.len() as u64))
    })?;

    control.report(15, "writing");
    let mut archive = ArchiveWriter::create(folder_of(dest), control)?;
    let mut progress = Progress::new(control, 15, 95, entries.len() as u64);
    for (idx, entry) in entries.iter().enumerate() {
        control.check()?;
        let file_name = if is_safe_zip_component(&entry.id) {
            format!("{}.txt", entry.id)
        } else {
            format!("entry-{idx}.txt")
        };
        let content = format!(
            "{}\n\n{}",
            entry.title.as_deref().unwrap_or_default(),
            entry.content_text.as_deref().unwrap_or_default()
        );
        archive.add(&file_name, content.as_bytes())?;
        progress.add(1);
    }
    let summary = ExportSummary {
        entry_count: entries.len() as u64,
        journal_count,
        tag_count,
        media_count: 0,
        media_skipped: 0,
    };
    // The files were written while the vault was free. The other format takes out
    // what left the selection since; this one fails.
    archive.finish()?.move_to(dest, job, |conn| {
        let selected = selected_ids(conn, selection, scope)?;
        if entries.iter().all(|entry| selected.contains(&entry.id)) {
            Ok(true)
        } else {
            Err(JOURNAL_CHANGED.to_string())
        }
    })?;
    Ok(summary)
}

// ─── Which entries an export contains ────────────────────────────────────────

/// The entries that every user-facing export format may contain, or `only` that
/// one, if it is one of them.
fn selected_entries(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
    only: Option<&str>,
) -> Result<Vec<db::ExportableEntry>, String> {
    match selection {
        ExportSelection::Desktop => db::list_backup_entries(conn, only),
        ExportSelection::Readable { view, vault } => {
            db::list_readable_entries(conn, *view, vault.as_deref(), only)
        }
    }
    .map_err(|e| e.to_string())
}

fn selected_ids(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
    scope: &ExportScope,
) -> Result<HashSet<String>, String> {
    let mut entries = selected_entries(conn, selection, None)?;
    entries.retain(|entry| scope.holds(entry));
    Ok(entries.into_iter().map(|entry| entry.id).collect())
}

fn selected_entry_rows(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
    scope: &ExportScope,
) -> Result<Vec<db::Entry>, String> {
    selected_entries(conn, selection, None)?
        .iter()
        .filter(|entry| scope.holds(entry))
        .filter_map(|entry| db::get_entry_raw(conn, &entry.id).transpose())
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())
}

fn selected_journals(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
) -> Result<Vec<db::Journal>, String> {
    let ExportSelection::Readable { view, vault } = selection else {
        // No invisible one, also while its vault is open (decision 10).
        return db::list_journals(conn, None).map_err(|e| e.to_string());
    };
    let mut journals = db::list_journals(conn, vault.as_deref()).map_err(|e| e.to_string())?;
    journals.retain(|journal| !journal.is_locked || *view == db::LockedView::Revealed);
    for journal in &mut journals {
        // An exported entry does not say that it was protected, so its journal
        // does not either, nor which vault it is from. No importer reads these.
        journal.is_locked = false;
        journal.is_invisible = false;
        journal.vault_id = None;
    }
    Ok(journals)
}

/// The tags of an export: every one the desktop lists, or for a reader those
/// that `entry_ids` use and those that no live entry uses.
fn selected_tags<'a>(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
    entry_ids: impl Iterator<Item = &'a str>,
) -> Result<Vec<db::Tag>, String> {
    let ExportSelection::Readable { view, vault } = selection else {
        return db::list_tags(conn, None).map_err(|e| e.to_string());
    };
    // `Covered` would list the tags of locked entries.
    let view = match view {
        db::LockedView::Hidden | db::LockedView::Covered => db::LockedView::Hidden,
        db::LockedView::Revealed => db::LockedView::Revealed,
    };
    let mut tags =
        db::list_tags_with_locked_view(conn, view, vault.as_deref()).map_err(|e| e.to_string())?;
    let mut used_elsewhere = db::list_tag_ids_in_use(conn).map_err(|e| e.to_string())?;
    for entry_id in entry_ids {
        for id in db::get_tag_ids_for_entry(conn, entry_id).map_err(|e| e.to_string())? {
            used_elsewhere.remove(&id);
        }
    }
    tags.retain(|tag| !used_elsewhere.contains(&tag.id));
    Ok(tags)
}

/// What an export of a selection will hold, for the user to decide on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPreview {
    pub entries: u64,
    pub attachments: u64,
    /// The size of all `attachments`: of the file, or as recorded when it is
    /// not here.
    pub attachment_bytes: u64,
    /// How many of `attachments` have no file on this device.
    pub missing_attachments: u64,
    /// The locked entries left out. Only for the `Covered` view: in `Hidden`
    /// nothing may tell that there are any.
    pub locked_left_out: Option<u64>,
}

pub fn export_preview(
    conn: &rusqlite::Connection,
    selection: &ExportSelection,
) -> Result<ExportPreview, String> {
    let entries = selected_entries(conn, selection, None)?;
    let mut preview = ExportPreview {
        entries: entries.len() as u64,
        attachments: 0,
        attachment_bytes: 0,
        missing_attachments: 0,
        locked_left_out: None,
    };
    for entry in &entries {
        for media in db::get_media_for_entry(conn, &entry.id).map_err(|e| e.to_string())? {
            preview.attachments += 1;
            let file = file_size(&media.storage_path);
            if file.is_none() {
                preview.missing_attachments += 1;
            }
            let size = file.unwrap_or_else(|| recorded_size(&media));
            preview.attachment_bytes = preview.attachment_bytes.saturating_add(size);
        }
    }
    if let ExportSelection::Readable {
        view: db::LockedView::Covered,
        vault,
    } = selection
    {
        preview.locked_left_out = Some(
            db::count_unreadable_locked_entries(conn, vault.as_deref())
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(preview)
}

/// What the frontend needs, besides the Yjs document, to render one entry as
/// Markdown.
#[derive(Debug, Serialize)]
pub struct MarkdownExportEntry {
    /// `content_text` is always `None` here: the frontend renders the Yjs
    /// document, so sending the text too would double the IPC payload.
    pub entry: db::Entry,
    pub journal: Option<String>,
    pub tags: Vec<String>,
    /// `[media id, original file name]` pairs.
    pub media: Vec<(String, String)>,
}

fn collect_markdown_export_entries(
    conn: &rusqlite::Connection,
) -> Result<Vec<MarkdownExportEntry>, String> {
    let journals = selected_journals(conn, &ExportSelection::Desktop)?;
    let journal_names: HashMap<String, String> =
        journals.into_iter().map(|j| (j.id, j.name)).collect();
    selected_entry_rows(conn, &ExportSelection::Desktop, &ExportScope::All)?
        .into_iter()
        .map(|mut entry| {
            entry.content_text = None;
            let tags = db::get_tags_for_entry(conn, &entry.id)
                .map_err(|e| format!("get_tags_for_entry {}: {e}", entry.id))?;
            let media = db::get_media_for_entry(conn, &entry.id)
                .map_err(|e| format!("get_media_for_entry {}: {e}", entry.id))?;
            Ok(MarkdownExportEntry {
                journal: journal_names.get(&entry.journal_id).cloned(),
                tags: tags.into_iter().map(|t| t.name).collect(),
                media: media.into_iter().map(|m| (m.id, m.file_name)).collect(),
                entry,
            })
        })
        .collect()
}

/// List the entries of a Markdown export: the same set as the other formats,
/// behind the same catch-up guard and unlock gate as `export_data`. The
/// frontend renders each one and passes the files to `write_markdown_zip`.
#[doc(hidden)]
pub fn list_markdown_export_entries_inner(
    state: &AppState,
    key_state: &EncryptionKeyState,
    credentials: &dyn CloudCredentialStore,
) -> Result<Vec<MarkdownExportEntry>, String> {
    key_state.with_key(|_key| {
        let conn = state.lock()?;
        ensure_export_sync_catchup_complete(&conn, credentials)?;
        collect_markdown_export_entries(&conn)
    })
}

/// Receives frontend-rendered Markdown content and packages it into a zip.
///
/// `entries` is an array of `[filename, markdown_content]` pairs.
/// Progress events (`export:progress`) are emitted as files are written.
///
/// # Known limitation
/// The entire rendered Markdown payload is serialised through Tauri IPC in a
/// single call.  For very large journals (1000+ entries, ~10 MB+) this can
/// cause a visible UI freeze during `JSON.stringify` on the frontend.
/// TODO: stream entries in batches or move Markdown rendering to Rust to
/// eliminate the IPC bottleneck (follow-up, post-Phase 5 MVP).
pub fn write_markdown_zip(
    app: &dyn TransferProgress,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let dest_path = PathBuf::from(&dest);
    let tmp_path = {
        let mut p = dest_path.clone();
        let mut name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("export")
            .to_string();
        name.push_str(".tmp");
        p.set_file_name(name);
        p
    };

    emit_progress(app, 5, "writing");
    match write_markdown_zip_inner(&tmp_path, &entries) {
        Ok(count) => {
            std::fs::rename(&tmp_path, &dest_path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                format!("Failed to finalize markdown zip: {e}")
            })?;
            emit_progress(app, 100, "done");
            Ok(count)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

/// Core zip writer — no AppHandle dependency, safe to call from tests.
fn write_markdown_zip_inner(
    dest_path: &PathBuf,
    entries: &[(String, String)],
) -> Result<u64, String> {
    let file = std::fs::File::create(dest_path)
        .map_err(|e| format!("Failed to create markdown zip: {e}"))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let mut written = 0u64;
    for (filename, content) in entries.iter() {
        // Sanitize the filename — replace any path separators.
        let safe_name = filename.replace(['/', '\\'], "-");
        if safe_name.is_empty() || safe_name.contains('\0') {
            log::warn!("write_markdown_zip: skipping unsafe filename: {filename}");
            continue;
        }
        zip.start_file(&safe_name, opts)
            .map_err(|e| format!("zip start {safe_name}: {e}"))?;
        zip.write_all(content.as_bytes())
            .map_err(|e| format!("zip write {safe_name}: {e}"))?;
        written += 1;
    }

    zip.finish().map_err(|e| format!("zip finish: {e}"))?;

    Ok(written)
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use crate::db::schema::migrate;
    use crate::sync::cloud_config::{CloudCredentialStore, GDriveClientConfig};
    use crate::utils::encryption::{derive_encryption_key, SALT_SIZE};
    use crate::{AppState, EncryptionKeyState};
    use rusqlite::Connection;
    use zeroize::Zeroizing;

    const TEST_APP_VERSION: &str = "1.2.3-test";

    /// Mirrors the desktop store: the refresh token lives in the
    /// `gdrive_refresh_token` setting, the client comes from a fixed
    /// placeholder.
    struct DbSettingCredentialStore;

    impl CloudCredentialStore for DbSettingCredentialStore {
        fn client_config(&self, _conn: &Connection) -> Result<GDriveClientConfig, String> {
            Ok(GDriveClientConfig {
                client_id: "test-client-id".to_string(),
                client_secret: Some("test-client-secret".to_string()),
            })
        }

        fn load_refresh_token(
            &self,
            conn: &Connection,
        ) -> Result<Option<Zeroizing<String>>, String> {
            Ok(crate::db::get_setting(conn, "gdrive_refresh_token")
                .map_err(|e| e.to_string())?
                .filter(|t| !t.is_empty())
                .map(Zeroizing::new))
        }

        fn store_refresh_token(&self, conn: &Connection, token: &str) -> Result<(), String> {
            crate::db::set_setting(conn, "gdrive_refresh_token", token).map_err(|e| e.to_string())
        }

        fn clear_refresh_token(&self, conn: &Connection) -> Result<(), String> {
            crate::db::delete_setting(conn, "gdrive_refresh_token").map_err(|e| e.to_string())
        }
    }

    fn make_state() -> AppState {
        let conn = Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrate");
        AppState::new(conn)
    }

    fn make_key_state() -> EncryptionKeyState {
        let ks = EncryptionKeyState::new();
        let key = derive_encryption_key("test-password-1234", &[9u8; SALT_SIZE]).unwrap();
        ks.set_key(key).unwrap();
        ks
    }

    fn journal_id(state: &AppState) -> String {
        let conn = state.lock().unwrap();
        crate::db::list_journals(&conn, None).unwrap()[0].id.clone()
    }

    #[test]
    fn configured_sync_with_incomplete_catchup_refuses_export_before_writing() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("blocked.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_sync_provider(&conn, "local").unwrap();
        crate::db::set_sync_config_json(&conn, "{\"root_path\":\"/tmp/memlore-sync\"}").unwrap();
        crate::db::set_sync_enabled(&conn, true).unwrap();
        crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        drop(conn);

        let error = super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap_err();

        assert_eq!(error, "SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0");
        assert!(
            !output.exists(),
            "the entry guard must refuse before an export path is written"
        );
    }

    #[test]
    fn configured_sync_with_complete_catchup_allows_export() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("complete.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_sync_provider(&conn, "local").unwrap();
        crate::db::set_sync_config_json(&conn, "{\"root_path\":\"/tmp/memlore-sync\"}").unwrap();
        crate::db::set_sync_enabled(&conn, true).unwrap();
        crate::db::set_sync_catchup_complete(&conn, true).unwrap();
        drop(conn);

        super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap();

        assert!(output.exists());
    }

    #[test]
    fn local_only_export_is_allowed_when_catchup_is_incomplete() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("local-only.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        drop(conn);

        super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap();

        assert!(output.exists());
    }

    #[test]
    fn partial_local_sync_config_does_not_block_export_while_catchup_is_incomplete() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("partial-local.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_sync_provider(&conn, "local").unwrap();
        crate::db::set_sync_enabled(&conn, true).unwrap();
        crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        drop(conn);

        super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap();

        assert!(output.exists());
    }

    #[test]
    fn partial_gdrive_sync_config_does_not_block_export_while_catchup_is_incomplete() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("partial-gdrive.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_sync_provider(&conn, "gdrive").unwrap();
        crate::db::set_sync_enabled(&conn, true).unwrap();
        crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        drop(conn);

        super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap();

        assert!(output.exists());
    }

    #[test]
    fn configured_gdrive_sync_with_refresh_token_refuses_export_while_catchup_is_incomplete() {
        let state = make_state();
        let key_state = make_key_state();
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("configured-gdrive.memlore.zip");
        let conn = state.lock().unwrap();
        crate::db::set_setting(&conn, "gdrive_refresh_token", "1//test-refresh-token").unwrap();
        crate::db::set_sync_provider(&conn, "gdrive").unwrap();
        crate::db::set_sync_enabled(&conn, true).unwrap();
        crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        drop(conn);

        let error = super::export_data_after_catchup_guard(
            None,
            &state,
            &key_state,
            output.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
            &DbSettingCredentialStore,
            None,
        )
        .unwrap_err();

        assert_eq!(error, "SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0");
    }

    // ── Test 1: export writes a valid zip with manifest + entries ────────────
    #[test]
    fn export_data_round_trips_one_entry() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();
        let jid = journal_id(&state);

        // Insert one entry (Phase 3: plaintext directly — no encryption fixture).
        {
            let conn = state.lock().unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Test Entry"),
                    content_text: Some("body text"),
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap();
        }

        // Insert a tag.
        {
            let conn = state.lock().unwrap();
            crate::db::create_tag(&conn, "work", None).unwrap();
        }

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let dest_str = dest.to_string_lossy().to_string();

        let summary = super::export_data_inner(
            None,
            &state,
            &ks,
            dest_str,
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
        )
        .expect("export should succeed");

        assert_eq!(summary.entry_count, 1, "one entry exported");
        assert_eq!(summary.journal_count, 1, "one journal exported");
        assert_eq!(summary.tag_count, 1, "one tag exported");
        assert_eq!(summary.media_count, 0, "no media");
        assert_eq!(summary.media_skipped, 0, "nothing skipped");

        // Open the zip and verify contents.
        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");

        // manifest.json must exist and parse.
        let mut manifest_bytes = Vec::new();
        archive
            .by_name("manifest.json")
            .expect("manifest.json in zip")
            .read_to_end(&mut manifest_bytes)
            .expect("read manifest");
        let manifest: serde_json::Value =
            serde_json::from_slice(&manifest_bytes).expect("parse manifest json");
        assert_eq!(manifest["schema_version"], 2u64);
        assert_eq!(manifest["entry_count"], 1u64);
        assert_eq!(manifest["journal_count"], 1u64);
        assert_eq!(manifest["tag_count"], 1u64);
        assert_eq!(manifest["app_version"], TEST_APP_VERSION);

        // entries.jsonl must exist and contain one JSON line.
        let mut entries_bytes = Vec::new();
        archive
            .by_name("entries.jsonl")
            .expect("entries.jsonl in zip")
            .read_to_end(&mut entries_bytes)
            .expect("read entries");
        let entries_text = String::from_utf8(entries_bytes).expect("utf8");
        let lines: Vec<&str> = entries_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        assert_eq!(lines.len(), 1, "one JSONL line");
        let entry_obj: serde_json::Value = serde_json::from_str(lines[0]).expect("valid json line");
        assert_eq!(entry_obj["title"], "Test Entry");
    }

    #[test]
    fn export_data_excludes_invisible_entries() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();
        let jid = journal_id(&state);
        let invisible_jid = {
            let conn = state.lock().unwrap();
            crate::db::create_journal(&conn, "Invisible Journal", None)
                .unwrap()
                .id
        };

        {
            let conn = state.lock().unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Visible Entry"),
                    content_text: Some("visible body"),
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap();
            let direct_invisible = crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Direct Invisible Entry"),
                    content_text: Some("hidden body"),
                    preview_text: None,
                    entry_date: 1_700_000_001,
                },
            )
            .unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &invisible_jid,
                    title: Some("Journal Invisible Entry"),
                    content_text: Some("journal hidden body"),
                    preview_text: None,
                    entry_date: 1_700_000_002,
                },
            )
            .unwrap();
            crate::db::set_entry_invisible(&conn, &direct_invisible.id, true, Some("test-vault"))
                .unwrap();
            crate::db::set_journal_invisible(&conn, &invisible_jid, true, Some("test-vault"))
                .unwrap();
        }

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let summary = super::export_data_inner(
            None,
            &state,
            &ks,
            dest.to_string_lossy().to_string(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
        )
        .expect("export should succeed");

        assert_eq!(
            summary.entry_count, 1,
            "manifest/summary entry_count matches visible entries.jsonl lines"
        );
        assert_eq!(
            summary.journal_count, 1,
            "manifest/summary journal_count must exclude invisible journals"
        );

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");
        let mut entries_bytes = Vec::new();
        archive
            .by_name("entries.jsonl")
            .expect("entries.jsonl in zip")
            .read_to_end(&mut entries_bytes)
            .expect("read entries");
        let entries_text = String::from_utf8(entries_bytes).expect("utf8");
        assert!(entries_text.contains("Visible Entry"));
        assert!(!entries_text.contains("Direct Invisible Entry"));
        assert!(!entries_text.contains("Journal Invisible Entry"));

        let mut journals_bytes = Vec::new();
        archive
            .by_name("journals.json")
            .expect("journals.json in zip")
            .read_to_end(&mut journals_bytes)
            .expect("read journals");
        let journals_text = String::from_utf8(journals_bytes).expect("utf8");
        assert!(
            !journals_text.contains("Invisible Journal"),
            "journals.json must not leak invisible journals"
        );
        assert!(
            !journals_text.contains(&invisible_jid),
            "journals.json must not include invisible journal id"
        );
    }

    /// What an export for a reader may hold, and what it may not give away.
    /// Every journal, entry, tag and attachment carries its own words.
    #[test]
    fn readable_export_holds_only_what_the_view_shows() {
        use crate::db::LockedView::{Covered, Hidden, Revealed};
        use std::collections::BTreeSet;
        use std::io::Read as _;

        const VAULT_A: &str = "vault-id-a$";
        const VAULT_B: &str = "vault-id-b$";
        const MISSING_SIZE: i64 = 1_000;

        /// The strings that give one entry, journal or tag away.
        struct Traces {
            name: &'static str,
            texts: Vec<String>,
        }

        let state = make_state();
        let dir = tempfile::tempdir().unwrap();
        let (mut journals, mut entries, mut tags) = (Vec::new(), Vec::new(), Vec::new());
        let file_size = |name: &str| format!("$media-bytes-{name}$").len() as i64;
        {
            let conn = state.lock().unwrap();
            let default_id = crate::db::list_journals(&conn, None).unwrap()[0].id.clone();
            crate::db::update_journal(&conn, &default_id, "$journal-open$", None).unwrap();
            let mut add_journal = |name: &'static str, id: Option<String>| {
                let text = format!("$journal-{name}$");
                let id =
                    id.unwrap_or_else(|| crate::db::create_journal(&conn, &text, None).unwrap().id);
                journals.push(Traces {
                    name,
                    texts: vec![text, id.clone()],
                });
                id
            };
            let open = add_journal("open", Some(default_id));
            let locked = add_journal("locked", None);
            let of_a = add_journal("a", None);
            let of_b = add_journal("b", None);
            let mut add_entry = |name: &'static str, journal_id: &str| {
                let text = format!("$entry-text-{name}$");
                let id = crate::db::create_entry(
                    &conn,
                    crate::db::CreateEntryParams {
                        journal_id,
                        title: Some(&text),
                        content_text: Some(&text),
                        preview_text: Some(&text),
                        entry_date: 1_700_000_000,
                    },
                )
                .unwrap()
                .id;
                let tag_name = format!("$tag-{name}$");
                let tag = crate::db::create_tag(&conn, &tag_name, None).unwrap();
                crate::db::add_tag_to_entry(&conn, &id, &tag.id).unwrap();
                tags.push(Traces {
                    name,
                    texts: vec![tag_name, tag.id],
                });

                let bytes = format!("$media-bytes-{name}$");
                let path = dir.path().join(format!("{name}.txt"));
                std::fs::write(&path, &bytes).unwrap();
                let path = path.to_string_lossy();
                let mut texts = vec![text, id.clone(), bytes];
                for (storage_path, size) in [(&*path, file_size(name)), ("", MISSING_SIZE)] {
                    let file_name = format!("$file-name-{name}$.txt");
                    let media = crate::db::create_media(
                        &conn,
                        crate::db::CreateMediaParams {
                            entry_id: &id,
                            file_name: &file_name,
                            file_type: "text/plain",
                            storage_path,
                            file_size: Some(size),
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
                    texts.extend([media.id, file_name]);
                }
                entries.push(Traces { name, texts });
                id
            };
            add_entry("plain", &open);
            let second_lock = add_entry("second-lock", &open);
            add_entry("locked-journal", &locked);
            let in_a = add_entry("in-a", &open);
            let in_b = add_entry("in-b", &open);
            add_entry("journal-a", &of_a);
            let locked_in_a = add_entry("locked-in-journal-a", &of_a);
            add_entry("journal-b", &of_b);
            // Of vault A, in a journal that vault A does not show.
            let a_in_journal_b = add_entry("a-in-journal-b", &of_b);
            let trashed = add_entry("trashed", &open);
            let trashed_locked = add_entry("trashed-locked", &open);
            let unused = crate::db::create_tag(&conn, "$tag-unused$", None).unwrap();
            tags.push(Traces {
                name: "unused",
                texts: vec![unused.name, unused.id],
            });

            crate::db::set_journal_locked(&conn, &locked, true).unwrap();
            crate::db::set_journal_invisible(&conn, &of_a, true, Some(VAULT_A)).unwrap();
            crate::db::set_journal_invisible(&conn, &of_b, true, Some(VAULT_B)).unwrap();
            crate::db::set_entry_locked(&conn, &second_lock, true).unwrap();
            crate::db::set_entry_locked(&conn, &locked_in_a, true).unwrap();
            for (id, vault) in [
                (&in_a, VAULT_A),
                (&in_b, VAULT_B),
                (&a_in_journal_b, VAULT_A),
            ] {
                crate::db::set_entry_invisible(&conn, id, true, Some(vault)).unwrap();
            }
            crate::db::set_entry_locked(&conn, &trashed_locked, true).unwrap();
            for id in [&trashed, &trashed_locked] {
                crate::db::trash_entry(&conn, id, 1_700_000_100).unwrap();
            }
        }

        let of_open_vault = ["in-a", "journal-a"];
        let behind_a_lock = ["second-lock", "locked-journal"];
        for (view, vault, shown, shown_journals, locked_left_out) in [
            (Hidden, None, vec![], vec![], None),
            (Covered, None, vec![], vec![], Some(2)),
            (Revealed, None, behind_a_lock.to_vec(), vec!["locked"], None),
            (
                Hidden,
                Some(VAULT_A),
                of_open_vault.to_vec(),
                vec!["a"],
                None,
            ),
            (
                Covered,
                Some(VAULT_A),
                of_open_vault.to_vec(),
                vec!["a"],
                Some(3),
            ),
            (
                Revealed,
                Some(VAULT_A),
                [&of_open_vault[..], &behind_a_lock, &["locked-in-journal-a"]].concat(),
                vec!["a", "locked"],
                None,
            ),
        ] {
            let case = format!("{view:?}, vault {vault:?}");
            let shown_entries: BTreeSet<&str> = shown.into_iter().chain(["plain"]).collect();
            let shown_journals: BTreeSet<&str> =
                shown_journals.into_iter().chain(["open"]).collect();
            // A trashed entry does not use its tag, but a locked one hides it.
            let shown_tags: BTreeSet<&str> = shown_entries
                .iter()
                .copied()
                .chain(["unused", "trashed"])
                .chain((view == Revealed).then_some("trashed-locked"))
                .collect();
            let selection = super::ExportSelection::Readable {
                view,
                vault: vault.map(str::to_string),
            };
            let export = |full_snapshot: bool| {
                let dest = dir.path().join("readable.memlore.zip");
                let _ = std::fs::remove_file(&dest);
                let result = super::export_selection_after_catchup_guard(
                    job_of(&state),
                    &dest,
                    &selection,
                    full_snapshot,
                    &DbSettingCredentialStore,
                );
                (result, dest)
            };

            let (summary, dest) = export(false);
            let summary = summary.unwrap();
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
            let mut content = String::new();
            let mut manifest = serde_json::Value::Null;
            for i in 0..zip.len() {
                let mut member = zip.by_index(i).unwrap();
                let mut text = String::new();
                member.read_to_string(&mut text).unwrap();
                assert_ne!(member.name(), "full_snapshot.json", "{case}");
                if member.name() == "manifest.json" {
                    manifest = serde_json::from_str(&text).unwrap();
                }
                content += &format!("{}\n{text}\n", member.name());
            }

            for (kind, all, shown) in [
                ("journal", &journals, &shown_journals),
                ("entry", &entries, &shown_entries),
                ("tag", &tags, &shown_tags),
            ] {
                for Traces { name, texts } in all {
                    for text in texts {
                        assert_eq!(
                            content.contains(text),
                            shown.contains(name),
                            "{case}: {text} of {kind} {name}"
                        );
                    }
                }
            }
            for text in [VAULT_A, VAULT_B] {
                assert!(!content.contains(text), "{case}: names a vault");
            }

            let entry_count = shown_entries.len() as u64;
            for (key, count) in [
                ("entry_count", entry_count),
                ("journal_count", shown_journals.len() as u64),
                ("tag_count", shown_tags.len() as u64),
                ("media_count", 2 * entry_count),
            ] {
                assert_eq!(manifest[key], count, "{case}: {key}");
            }
            assert_eq!(summary.media_skipped, entry_count, "{case}");

            let preview =
                super::export_preview(&state.lock().unwrap(), &selection).expect("preview");
            let attachment_bytes: i64 = shown_entries
                .iter()
                .map(|name| file_size(name) + MISSING_SIZE)
                .sum();
            assert_eq!(
                preview,
                super::ExportPreview {
                    entries: entry_count,
                    attachments: 2 * entry_count,
                    attachment_bytes: attachment_bytes as u64,
                    missing_attachments: entry_count,
                    locked_left_out,
                },
                "{case}"
            );

            // The snapshot is the whole vault, whatever the view.
            let (refused, dest) = export(true);
            assert!(refused.is_err() && !dest.exists(), "{case}: full snapshot");
        }
    }

    /// An entry can arrive by sync after its journal was deleted here.
    #[test]
    fn desktop_export_leaves_out_a_live_entry_of_a_deleted_invisible_journal() {
        let state = make_state();
        let id = {
            let conn = state.lock().unwrap();
            let journal = crate::db::create_journal(&conn, "$journal$", None).unwrap();
            let id = add_entry(&conn, &journal.id, "$hidden$", 1_700_000_000);
            crate::db::set_journal_invisible(&conn, &journal.id, true, Some("vault")).unwrap();
            conn.execute(
                "UPDATE journals SET is_deleted = 1 WHERE id = ?1",
                [&journal.id],
            )
            .unwrap();
            id
        };
        let out = tempfile::tempdir().unwrap();
        let export = |format, scope| {
            let dest = out.path().join("export.zip");
            super::export_data_inner(
                None,
                &state,
                &make_key_state(),
                dest.to_string_lossy().into_owned(),
                format,
                scope,
                TEST_APP_VERSION,
            )
            .unwrap();
            archive_text(&dest)
        };
        // Without a scope there is the snapshot too, which holds everything.
        let scope = super::ExportScope::DateRange {
            start: 0,
            end: i64::MAX,
        };
        for format in [
            super::ExportFormat::MemloreJson,
            super::ExportFormat::PlainText,
        ] {
            let text = export(format.clone(), scope.clone());
            for trace in [&id, "$hidden$", "$journal$"] {
                assert!(!text.contains(trace), "{format:?}: {trace}");
            }
        }
    }

    /// A job that takes the connection for each step.
    fn job_of(vault: &dyn super::VaultAccess) -> super::ExportJob<'_> {
        super::ExportJob {
            vault,
            control: super::TransferControl::default(),
            media_file: None,
            app_version: TEST_APP_VERSION,
        }
    }

    /// Creates an entry whose title and text are `text`.
    fn add_entry(conn: &Connection, journal_id: &str, text: &str, entry_date: i64) -> String {
        crate::db::create_entry(
            conn,
            crate::db::CreateEntryParams {
                journal_id,
                title: Some(text),
                content_text: Some(text),
                preview_text: Some(text),
                entry_date,
            },
        )
        .unwrap()
        .id
    }

    /// The names and the text of all members.
    fn archive_text(path: &std::path::Path) -> String {
        use std::io::Read as _;
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let mut text = String::new();
        for i in 0..zip.len() {
            let mut member = zip.by_index(i).unwrap();
            text += member.name();
            member.read_to_string(&mut text).unwrap();
        }
        text
    }

    /// The archive cannot take the place of a folder, so the last step fails.
    #[test]
    fn a_failed_export_leaves_no_file_and_touches_none_of_the_users() {
        let state = make_state();
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("mine.zip");
        std::fs::create_dir_all(dest.join("folder")).unwrap();
        let mine = out.path().join("mine.zip.tmp");
        std::fs::write(&mine, "mine").unwrap();

        let result = super::export_data_inner(
            None,
            &state,
            &make_key_state(),
            dest.to_string_lossy().into_owned(),
            super::ExportFormat::MemloreJson,
            super::ExportScope::All,
            TEST_APP_VERSION,
        );

        assert!(result.is_err());
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 2);
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
    }

    /// Adds an attachment to an entry. An empty `path`: its file is not here.
    fn add_file(conn: &Connection, entry_id: &str, name: &str, path: &str, size: usize) -> String {
        crate::db::create_media(
            conn,
            crate::db::CreateMediaParams {
                entry_id,
                file_name: name,
                file_type: "application/octet-stream",
                storage_path: path,
                file_size: Some(size as i64),
                sort_order: 0,
                insertion_mode: "attached",
                exif_date: None,
                exif_latitude: None,
                exif_longitude: None,
                width: None,
                height: None,
            },
        )
        .unwrap()
        .id
    }

    const HIDDEN: super::ExportSelection = super::ExportSelection::Readable {
        view: crate::db::LockedView::Hidden,
        vault: None,
    };

    fn export_hidden(
        job: super::ExportJob<'_>,
        limits: &super::TransferLimits,
        dest: &std::path::Path,
    ) -> Result<super::ExportSummary, String> {
        super::export_to_dest(
            job,
            limits,
            dest,
            super::ExportFormat::MemloreJson,
            &super::ExportScope::All,
            &HIDDEN,
            false,
        )
    }

    /// Security: a journal is locked before each step in turn, the photo or the
    /// text of its entry already being in the archive or not.
    #[test]
    fn what_is_locked_while_an_export_runs_is_not_in_the_finished_archive() {
        use std::cell::Cell;

        struct LocksBefore<'a> {
            state: &'a AppState,
            journal: &'a str,
            step: usize,
            steps: Cell<usize>,
        }
        impl super::VaultAccess for LocksBefore<'_> {
            fn with_conn(
                &self,
                f: &mut dyn FnMut(&Connection) -> Result<(), String>,
            ) -> Result<(), String> {
                let conn = self.state.lock()?;
                self.steps.set(self.steps.get() + 1);
                if self.steps.get() == self.step {
                    crate::db::set_journal_locked(&conn, self.journal, true).unwrap();
                }
                f(&conn)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut step = 1;
        loop {
            let state = make_state();
            let journal = {
                let conn = state.lock().unwrap();
                let open = crate::db::list_journals(&conn, None).unwrap()[0].id.clone();
                let locked = crate::db::create_journal(&conn, "$leaves-journal$", None).unwrap();
                for (name, journal, date) in [("leaves", &locked.id, 2), ("stays", &open, 1)] {
                    let id = add_entry(&conn, journal, &format!("${name}-text$"), date);
                    let tag = crate::db::create_tag(&conn, &format!("${name}-tag$"), None).unwrap();
                    crate::db::add_tag_to_entry(&conn, &id, &tag.id).unwrap();
                    let path = dir.path().join(name);
                    std::fs::write(&path, format!("${name}-photo$")).unwrap();
                    let path = path.to_string_lossy();
                    add_file(&conn, &id, &format!("${name}-name$.jpg"), &path, 14);
                }
                locked.id
            };
            let vault = LocksBefore {
                state: &state,
                journal: &journal,
                step,
                steps: Cell::new(0),
            };
            let dest = dir.path().join("export.zip");
            let summary =
                export_hidden(job_of(&vault), &super::TransferLimits::desktop(), &dest).unwrap();
            let steps = vault.steps.get();
            if step > steps {
                assert!(steps > 4, "only {steps} steps");
                break;
            }

            // The two photos and the archive: a first version of it is gone.
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
            let text = archive_text(&dest);
            // Also not when it is locked as the finished archive is about to be
            // put in its place.
            assert!(!text.contains("$leaves-"), "step {step} of {steps}");
            // Not cut out of the list of members only.
            let bytes = std::fs::read(&dest).unwrap();
            let photo = b"$leaves-photo$";
            assert!(!bytes.windows(photo.len()).any(|b| b == photo));
            for part in ["text", "tag", "photo", "name"] {
                assert!(text.contains(&format!("$stays-{part}$")), "step {step}");
            }
            assert_eq!(
                (
                    summary.entry_count,
                    summary.media_count,
                    summary.media_skipped
                ),
                (1, 1, 0),
                "step {step}"
            );
            step += 1;
        }
    }

    /// Security: what leaves while the archive is written again, or as it is
    /// about to be put in its place, is not in it either. An export that finds
    /// something gone every time ends without a file.
    #[test]
    fn what_leaves_during_a_rewrite_is_not_in_the_finished_archive() {
        use std::cell::{Cell, RefCell};
        use std::collections::VecDeque;

        /// A text that only what leaves has in the archive, and how it leaves.
        type Change = (String, Box<dyn Fn(&Connection)>);

        /// Makes one change before each step from `from` on.
        struct Changes<'a> {
            state: &'a AppState,
            from: usize,
            steps: Cell<usize>,
            left: RefCell<VecDeque<Change>>,
            made: RefCell<Vec<String>>,
        }
        impl super::VaultAccess for Changes<'_> {
            fn with_conn(
                &self,
                f: &mut dyn FnMut(&Connection) -> Result<(), String>,
            ) -> Result<(), String> {
                let conn = self.state.lock()?;
                self.steps.set(self.steps.get() + 1);
                if self.steps.get() >= self.from {
                    if let Some((marker, change)) = self.left.borrow_mut().pop_front() {
                        change(&conn);
                        self.made.borrow_mut().push(marker);
                    }
                }
                f(&conn)
            }
        }

        const ENTRIES: usize = 10;
        let sql = |sql: &'static str, id: String| -> Box<dyn Fn(&Connection)> {
            Box::new(move |conn| assert_eq!(conn.execute(sql, [&id]).unwrap(), 1))
        };
        // Runs an export with the changes that `pick` takes from: one for each
        // entry, one for a journal without entries, one for a tag without any.
        // The last step of an export in which nothing changes is `last`.
        let run = |from: usize, pick: &dyn Fn(Vec<Change>) -> Vec<Change>| {
            let dir = tempfile::tempdir().unwrap();
            let out = tempfile::tempdir().unwrap();
            let state = make_state();
            let mut changes: Vec<Change> = Vec::new();
            {
                let conn = state.lock().unwrap();
                for i in 0..ENTRIES {
                    let name = format!("$item-{i}-");
                    let journal =
                        crate::db::create_journal(&conn, &format!("{name}journal$"), None).unwrap();
                    let id = add_entry(&conn, &journal.id, &format!("{name}text$"), i as i64);
                    let tag = crate::db::create_tag(&conn, &format!("{name}tag$"), None).unwrap();
                    crate::db::add_tag_to_entry(&conn, &id, &tag.id).unwrap();
                    let path = dir.path().join(i.to_string());
                    std::fs::write(&path, format!("{name}photo$")).unwrap();
                    let path = path.to_string_lossy();
                    add_file(&conn, &id, &format!("{name}name$.jpg"), &path, 14);
                    let change = match i % 3 {
                        0 => sql("UPDATE entries SET is_locked = 1 WHERE id = ?1", id),
                        1 => sql(
                            "UPDATE journals SET is_invisible = 1 WHERE id = ?1",
                            journal.id,
                        ),
                        _ => sql("UPDATE entries SET is_invisible = 1 WHERE id = ?1", id),
                    };
                    changes.push((format!("{name}text"), change));
                }
                let empty = crate::db::create_journal(&conn, "$empty-journal$", None).unwrap();
                let lock = sql("UPDATE journals SET is_locked = 1 WHERE id = ?1", empty.id);
                changes.push(("$empty-journal".into(), lock));
                let unused = crate::db::create_tag(&conn, "$unused-tag$", None).unwrap();
                let delete = sql("UPDATE tags SET is_deleted = 1 WHERE id = ?1", unused.id);
                changes.push(("$unused-tag".into(), delete));
            }
            let vault = Changes {
                state: &state,
                from,
                steps: Cell::new(0),
                left: RefCell::new(pick(changes).into()),
                made: RefCell::default(),
            };
            let dest = out.path().join("export.zip");
            let result = export_hidden(job_of(&vault), &super::TransferLimits::desktop(), &dest);
            let files = std::fs::read_dir(out.path()).unwrap().count();
            let archive = (files > 0).then(|| (archive_text(&dest), std::fs::read(&dest).unwrap()));
            (result, files, archive, vault.made.take(), vault.steps.get())
        };
        let (_, _, _, _, last) = run(usize::MAX, &|_| Vec::new());

        type Pick = fn(Vec<Change>) -> Vec<Change>;
        let cases: [(&str, usize, Pick, usize); 6] = [
            ("entry locked", last, |c| c.into_iter().take(1).collect(), 1),
            (
                "journal hidden",
                last,
                |c| c.into_iter().skip(1).take(1).collect(),
                1,
            ),
            (
                "empty journal locked",
                last,
                |c| c.into_iter().skip(ENTRIES).take(1).collect(),
                0,
            ),
            (
                "unused tag deleted",
                last,
                |c| c.into_iter().skip(ENTRIES + 1).collect(),
                0,
            ),
            // The first one starts the rewrite, the others come after it.
            (
                "during the rewrite",
                last - 1,
                |c| c.into_iter().take(2).collect(),
                2,
            ),
            (
                "during three rewrites",
                last - 1,
                |c| c.into_iter().take(6).collect(),
                6,
            ),
        ];
        for (case, from, pick, gone) in cases {
            let (result, files, archive, made, _) = run(from, &pick);

            let summary = result.expect(case);
            assert_eq!(files, 1, "{case}");
            let (text, bytes) = archive.unwrap();
            assert!(!made.is_empty(), "{case}");
            for marker in &made {
                assert!(!text.contains(marker.as_str()), "{case}: {marker}");
                let photo = marker.replace("text", "photo");
                let photo = photo.as_bytes();
                let is_in = bytes.windows(photo.len()).any(|b| b == photo);
                assert!(!is_in, "{case}: {marker}");
            }
            for i in 0..ENTRIES {
                let is_in = !made.contains(&format!("$item-{i}-text"));
                for part in ["text", "tag", "photo", "name"] {
                    let marker = format!("$item-{i}-{part}$");
                    assert_eq!(text.contains(&marker), is_in, "{case}: {marker}");
                }
                // An open journal stays when its entry leaves.
                let marker = format!("$item-{i}-journal$");
                let is_in = is_in || i % 3 != 1;
                assert_eq!(text.contains(&marker), is_in, "{case}: {marker}");
            }
            let count = (ENTRIES - gone) as u64;
            assert_eq!((summary.entry_count, summary.media_count), (count, count));
            for (name, count) in [
                ("entry_count", summary.entry_count),
                ("journal_count", summary.journal_count),
                ("tag_count", summary.tag_count),
                ("media_count", summary.media_count),
            ] {
                let line = format!("\"{name}\": {count}");
                assert!(text.contains(&line), "{case}: no {line}");
            }
        }

        let (result, files, ..) = run(last - 1, &|changes| changes);
        let error = result.expect_err("something is gone every time");
        assert!(!error.contains('$'), "{error}");
        assert_eq!(files, 0);
    }

    #[test]
    fn an_export_stopped_in_a_media_file_leaves_no_file() {
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

        /// Stops the export once a part of the file is written.
        struct StopsInFile<'a> {
            folder: &'a std::path::Path,
            cancel: &'a AtomicBool,
            percent: AtomicU8,
        }
        impl super::TransferProgress for StopsInFile<'_> {
            fn report(&self, percent: u8, _phase: &'static str) {
                self.percent.store(percent, Ordering::Relaxed);
                if percent > 15 {
                    let files = std::fs::read_dir(self.folder).unwrap();
                    assert_eq!(files.count(), 1, "the archive is being written");
                    self.cancel.store(true, Ordering::Relaxed);
                }
            }
        }

        let state = make_state();
        let media = tempfile::tempdir().unwrap();
        let video = media.path().join("video.mp4");
        std::fs::write(&video, vec![7; 3 * super::COPY_BUFFER]).unwrap();
        {
            let journal = journal_id(&state);
            let conn = state.lock().unwrap();
            let id = add_entry(&conn, &journal, "text", 1);
            add_file(&conn, &id, "video.mp4", &video.to_string_lossy(), 0);
        }
        let out = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let progress = StopsInFile {
            folder: out.path(),
            cancel: &cancel,
            percent: AtomicU8::new(0),
        };
        let job = super::ExportJob {
            control: super::TransferControl {
                progress: Some(&progress),
                cancel: Some(&cancel),
                ..Default::default()
            },
            ..job_of(&state)
        };

        let result = export_hidden(
            job,
            &super::TransferLimits::desktop(),
            &out.path().join("export.zip"),
        );

        assert_eq!(
            result.unwrap_err(),
            crate::ops::transfer::TRANSFER_CANCELLED
        );
        // A third of the media.
        assert_eq!(progress.percent.load(Ordering::Relaxed), 35);
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
    }

    /// An attachment that cannot be exported is counted and does not damage the
    /// ones around it.
    #[test]
    fn an_export_counts_the_attachments_it_cannot_write_and_stores_the_others() {
        use sha2::{Digest as _, Sha256};
        use std::io::Read as _;
        use zip::CompressionMethod::{Deflated, Stored};

        const SIZE: usize = 5_000;
        let state = make_state();
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().into_owned()
        };
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        let on_peer = file("on-peer", &[4; SIZE]);
        // Name, path here, and the bytes and method in the archive.
        let attachments = [
            ("a.JPG", file("a", &[1; SIZE]), Some(([1; SIZE], Stored))),
            // Opens (but not on Windows) and cannot be read.
            (
                "b.jpg",
                dir.path().join("folder").to_string_lossy().into_owned(),
                None,
            ),
            ("c.wav", file("c", &[2; SIZE]), Some(([2; SIZE], Deflated))),
            ("d.wav", file("d", &[3; SIZE + 1]), None),
            ("e.txt", String::new(), Some(([4; SIZE], Deflated))),
            ("f.txt", String::new(), None),
        ];
        let ids: Vec<String> = {
            let journal = journal_id(&state);
            let conn = state.lock().unwrap();
            let id = add_entry(&conn, &journal, "text", 1);
            let add = |(name, path, _): &(&str, String, _)| add_file(&conn, &id, name, path, SIZE);
            attachments.iter().map(add).collect()
        };
        let fetch = |media: &crate::db::Media| {
            // The vault is free: a fetch writes to it.
            drop(state.lock().unwrap());
            (media.file_name == "e.txt").then(|| on_peer.clone().into())
        };
        let job = super::ExportJob {
            media_file: Some(&fetch),
            ..job_of(&state)
        };
        let limits = super::TransferLimits {
            member: SIZE as u64,
            ..super::TransferLimits::desktop()
        };
        let dest = dir.path().join("export.zip");

        // Five of 5 kB may come, all but the one over the limit, and a tenth.
        let too_small = super::TransferLimits {
            room: Some(27_499),
            ..limits
        };
        let refused = export_hidden(job, &too_small, &dest).unwrap_err();
        assert!(refused.contains("disk space"), "{refused}");
        assert!(!dest.exists());

        let enough = super::TransferLimits {
            room: Some(27_500),
            ..limits
        };
        let summary = export_hidden(job, &enough, &dest).unwrap();

        assert_eq!((summary.media_count, summary.media_skipped), (6, 3));
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let entry: super::ExportedEntry =
            serde_json::from_reader(zip.by_name("entries.jsonl").unwrap()).unwrap();
        assert_eq!(entry.media.len(), attachments.len());
        for ((name, _, expected), id) in attachments.iter().zip(&ids) {
            let exported = entry.media.iter().find(|m| m.id == *id).unwrap();
            let extension = name.rsplit_once('.').unwrap().1;
            let Ok(mut member) = zip.by_name(&format!("media/{id}.{extension}")) else {
                assert_eq!((expected, &exported.sha256), (&None, &None), "{name}");
                continue;
            };
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            let (expected, method) = expected.expect(name);
            assert!(bytes == expected, "{name}");
            assert_eq!(member.compression(), method, "{name}");
            let sha256 = hex::encode(Sha256::digest(&bytes));
            assert_eq!(exported.sha256.as_ref(), Some(&sha256), "{name}");
        }
    }

    /// Exports an entry with two attachments, runs `meanwhile` (it gets the
    /// second file) while the export reads the first, a named pipe, and returns
    /// the export's result and how many files it left.
    #[cfg(unix)]
    fn export_interrupted_by(
        scope_of: impl FnOnce(String) -> super::ExportScope,
        meanwhile: impl FnOnce(&AppState, &std::sync::Arc<EncryptionKeyState>, &std::path::Path),
    ) -> (Result<super::ExportSummary, String>, usize) {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
        use std::time::Duration;

        struct Percents(Sender<u8>);
        impl super::TransferProgress for Percents {
            fn report(&self, percent: u8, _phase: &'static str) {
                let _ = self.0.send(percent);
            }
        }

        let state = make_state();
        let ks = std::sync::Arc::new(make_key_state());
        let journal = journal_id(&state);
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("first.jpg");
        let second = dir.path().join("second.jpg");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        std::fs::write(&second, b"jpeg").unwrap();
        {
            let conn = state.lock().unwrap();
            let entry = add_entry(&conn, &journal, "Secret", 1);
            for (place, path) in [&pipe, &second].into_iter().enumerate() {
                let name = path.file_name().unwrap().to_str().unwrap();
                let id = add_file(&conn, &entry, name, path.to_str().unwrap(), 4);
                // An export goes by the id or by the place in the entry.
                conn.execute(
                    "UPDATE media SET id = ?1, sort_order = ?1 WHERE id = ?2",
                    rusqlite::params![place.to_string(), id],
                )
                .unwrap();
            }
        }
        let scope_to_export = scope_of(journal);
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("export.memlore.zip");

        let (tx, percents) = channel();
        let result = std::thread::scope(|scope| {
            let (state, ks, dest) = (&state, &ks, &dest);
            let export = scope.spawn(move || {
                super::export_data_inner(
                    Some(&Percents(tx)),
                    state,
                    ks,
                    dest.to_string_lossy().into_owned(),
                    super::ExportFormat::MemloreJson,
                    scope_to_export,
                    TEST_APP_VERSION,
                )
            });
            // Without blocking, a pipe opens for writing only while it is read.
            let mut writer = loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&pipe)
                {
                    Ok(writer) => break Some(writer),
                    Err(_) if export.is_finished() => break None,
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            };
            // On macOS a reader that is still opening the pipe can miss that the
            // writer is gone, and waits for ever. So not before it has read.
            while let Some(writer) = &mut writer {
                let _ = writer.write(b"x");
                match percents.recv_timeout(Duration::from_millis(50)) {
                    Ok(percent) if percent > 15 => break,
                    Err(RecvTimeoutError::Disconnected) => break,
                    _ => {}
                }
            }
            // So that no later read of it can block, whatever fails below.
            std::fs::remove_file(&pipe).unwrap();
            meanwhile(state, ks, &second);
            drop(writer);
            export.join().unwrap()
        });
        let left = std::fs::read_dir(out.path()).unwrap().count();
        (result, left)
    }

    /// Regression: the export held the key and the connection for its whole
    /// run, so a lock waited for it with the journal still on screen.
    #[cfg(unix)]
    #[test]
    fn a_lock_during_an_export_takes_effect_at_once_and_stops_the_export() {
        let (result, left) = export_interrupted_by(
            |_| super::ExportScope::All,
            |state, ks, _| {
                assert!(
                    state.db_handle().try_lock().is_ok(),
                    "the export must not hold the connection while it reads media"
                );
                let (tx, rx) = std::sync::mpsc::channel();
                let ks = ks.clone();
                std::thread::spawn(move || tx.send(ks.clear_key()));
                rx.recv_timeout(std::time::Duration::from_secs(5))
                    .expect("the export must not hold the key while it reads media")
                    .unwrap();
            },
        );

        let err = result.unwrap_err();
        assert!(err.contains("app is locked"), "got: {err}");
        assert_eq!(left, 0, "a stopped export must leave no file");
    }

    /// The app stays usable during an export: an attachment that goes away
    /// meanwhile must not be left out of the archive silently, with the
    /// snapshot or without.
    #[cfg(unix)]
    #[test]
    fn export_fails_when_a_media_file_vanishes_while_it_runs() {
        type ScopeOf = fn(String) -> super::ExportScope;
        let scopes: [ScopeOf; 2] = [
            |_| super::ExportScope::All,
            |journal_id| super::ExportScope::Journal { journal_id },
        ];
        for scope_of in scopes {
            let (result, left) = export_interrupted_by(scope_of, |_, _, second| {
                std::fs::remove_file(second).unwrap()
            });

            let err = result.unwrap_err();
            assert!(
                err.contains("Failed to read media") && err.contains("second.jpg"),
                "got: {err}"
            );
            assert_eq!(left, 0);
        }
    }

    const CHANGED: &str = "An attachment changed during the export. Export again.";
    const JOURNAL_CHANGED: &str = "The journal changed during the export. Export again.";

    /// The desktop's export of an entry with the attachment `old.mov` and of an
    /// unused tag. `before` runs before each step, with its number and the path
    /// of a file that no row names: the 1st step is the first look, the 2nd is for
    /// the attachment, the 3rd for the entry, the 4th is the last look and the 5th
    /// puts the archive in its place. Returns how many files are left too.
    fn export_with_changes(
        format: super::ExportFormat,
        full_snapshot: bool,
        before: &dyn Fn(usize, &Connection, &str),
    ) -> (Result<super::ExportSummary, String>, usize) {
        struct Watched<'a> {
            state: &'a AppState,
            steps: std::cell::Cell<usize>,
            before: &'a dyn Fn(usize, &Connection),
        }
        impl super::VaultAccess for Watched<'_> {
            fn with_conn(
                &self,
                f: &mut dyn FnMut(&Connection) -> Result<(), String>,
            ) -> Result<(), String> {
                let conn = self.state.lock()?;
                self.steps.set(self.steps.get() + 1);
                (self.before)(self.steps.get(), &conn);
                f(&conn)
            }
        }

        let state = make_state();
        let journal_id = journal_id(&state);
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.mov");
        let new = dir.path().join("new.mp4");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&new, "new").unwrap();
        {
            let conn = state.lock().unwrap();
            let entry = add_entry(&conn, &journal_id, "text", 1);
            add_file(&conn, &entry, "old.mov", old.to_str().unwrap(), 3);
            crate::db::create_tag(&conn, "unused", None).unwrap();
        }
        let vault = Watched {
            state: &state,
            steps: Default::default(),
            before: &|step, conn| before(step, conn, new.to_str().unwrap()),
        };
        let scope = if full_snapshot {
            super::ExportScope::All
        } else {
            super::ExportScope::Journal { journal_id }
        };
        let out = tempfile::tempdir().unwrap();
        let result = super::export_to_dest(
            job_of(&vault),
            &super::TransferLimits::desktop(),
            &out.path().join("export.zip"),
            format,
            &scope,
            &super::ExportSelection::Desktop,
            full_snapshot,
        );
        (result, std::fs::read_dir(out.path()).unwrap().count())
    }

    /// What video compression does to a row.
    fn compress(conn: &Connection, name: &str, path: &str) {
        let sql = "UPDATE media SET file_name = ?1, storage_path = ?2";
        assert_eq!(conn.execute(sql, [name, path]).unwrap(), 1);
    }

    /// Regression: a video that was compressed after it was in the archive was
    /// taken out again, and only counted as skipped.
    #[test]
    fn an_attachment_replaced_during_an_export_is_in_the_archive_or_fails_it() {
        // Later the archive has the old file, and names it.
        for (full_snapshot, failing) in [(true, vec![3, 4]), (false, vec![3])] {
            for step in 2..=5 {
                let (result, files) = export_with_changes(
                    super::ExportFormat::MemloreJson,
                    full_snapshot,
                    &|now, conn, new| {
                        if now == step {
                            compress(conn, "new.mp4", new);
                        }
                    },
                );

                let case = format!("snapshot {full_snapshot}, step {step}: {result:?}");
                if failing.contains(&step) {
                    assert_eq!(
                        (result.err().as_deref(), files),
                        (Some(CHANGED), 0),
                        "{case}"
                    );
                } else {
                    let summary = result.expect(&case);
                    assert_eq!((summary.media_count, summary.media_skipped), (1, 0));
                    assert_eq!(files, 1);
                }
            }
        }
    }

    #[test]
    fn an_attachment_added_during_an_export_fails_it_unless_its_file_is_not_here() {
        for full_snapshot in [true, false] {
            for is_here in [true, false] {
                let (result, files) = export_with_changes(
                    super::ExportFormat::MemloreJson,
                    full_snapshot,
                    &|step, conn, new| {
                        if step == 3 {
                            let entry = crate::db::list_all_entries(conn).unwrap().remove(0).id;
                            add_file(conn, &entry, "new.mp4", if is_here { new } else { "" }, 3);
                        }
                    },
                );

                if is_here {
                    assert_eq!((result.unwrap_err().as_str(), files), (CHANGED, 0));
                } else {
                    let summary = result.unwrap();
                    assert_eq!((summary.media_count, summary.media_skipped), (2, 1));
                    assert_eq!(files, 1);
                }
            }
        }
    }

    /// Only the snapshot names the attachment of an invisible entry. The first
    /// last look finds its row under another name and without a file, the second
    /// one, after a rewrite, as it was. No entry is read: the 3rd step is the last
    /// look.
    #[test]
    fn an_attachment_that_a_rewrite_took_out_fails_the_export_when_it_is_back() {
        let (result, files) = export_with_changes(
            super::ExportFormat::MemloreJson,
            true,
            &|step, conn, new| match step {
                1 => {
                    let sql = "UPDATE entries SET is_invisible = 1";
                    assert_eq!(conn.execute(sql, []).unwrap(), 1);
                }
                3 => compress(conn, "new.mp4", ""),
                4 => {
                    let sql = "UPDATE tags SET is_deleted = 1";
                    assert_eq!(conn.execute(sql, []).unwrap(), 1);
                }
                5 => compress(conn, "old.mov", new),
                _ => {}
            },
        );

        assert_eq!((result.unwrap_err().as_str(), files), (CHANGED, 0));
    }

    /// Privacy: the plain-text files are written while the vault is free. Its
    /// 2nd step puts the archive in its place.
    #[test]
    fn a_plain_text_export_fails_when_an_entry_leaves_while_it_runs() {
        for leaves in [
            "UPDATE journals SET is_invisible = 1",
            "UPDATE entries SET is_invisible = 1",
            "UPDATE entries SET is_deleted = 1",
        ] {
            let (result, files) =
                export_with_changes(super::ExportFormat::PlainText, true, &|step, conn, _| {
                    if step == 2 {
                        assert!(conn.execute(leaves, []).unwrap() > 0);
                    }
                });
            assert_eq!(
                (result.err().as_deref(), files),
                (Some(JOURNAL_CHANGED), 0),
                "{leaves}"
            );
        }

        let (result, files) =
            export_with_changes(super::ExportFormat::PlainText, true, &|_, _, _| {});
        assert_eq!((result.unwrap().entry_count, files), (1, 1));
    }

    /// The archive has no line of an entry that was away at its turn.
    #[test]
    fn an_export_fails_when_an_entry_it_passed_over_is_back() {
        let run = |away: usize, back: usize| {
            export_with_changes(super::ExportFormat::MemloreJson, true, &|step, conn, _| {
                if step == away || step == back {
                    let sql = "UPDATE entries SET is_deleted = ?1";
                    assert_eq!(conn.execute(sql, [step == away]).unwrap(), 1);
                }
            })
        };
        // Back at the last look, or as the archive is put in its place.
        for back in [4, 5] {
            let (result, files) = run(3, back);
            assert_eq!(
                (result.err().as_deref(), files),
                (Some(JOURNAL_CHANGED), 0),
                "back at step {back}"
            );
        }

        let (result, files) = run(3, usize::MAX);
        assert_eq!((result.unwrap().entry_count, files), (0, 1));
    }

    /// Regression: other commands ask for the key while they hold the
    /// connection, so an export that waits for it must not hold the key.
    #[test]
    fn an_export_that_waits_for_the_connection_leaves_the_key_free() {
        use std::sync::mpsc::{channel, Sender};
        use std::time::Duration;

        struct Started(Sender<()>);
        impl super::TransferProgress for Started {
            fn report(&self, _percent: u8, _phase: &'static str) {
                let _ = self.0.send(());
            }
        }

        for locks_the_app in [true, false] {
            let state = make_state();
            let ks = std::sync::Arc::new(make_key_state());
            let out = tempfile::tempdir().unwrap();
            let dest = out.path().join("export.zip").to_string_lossy().into_owned();
            let (started, is_started) = channel();
            let (answer, answered) = channel();

            let (key_was_free, result) = std::thread::scope(|scope| {
                let conn = state.lock().unwrap();
                let (state, export_ks) = (&state, &ks);
                let export = scope.spawn(move || {
                    super::export_data_inner(
                        Some(&Started(started)),
                        state,
                        export_ks,
                        dest,
                        super::ExportFormat::MemloreJson,
                        super::ExportScope::All,
                        TEST_APP_VERSION,
                    )
                });
                // Reported just before the export asks for the vault.
                let _ = is_started.recv_timeout(Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(100));
                let ks = ks.clone();
                scope.spawn(move || {
                    let _ = ks.is_initialized();
                    if locks_the_app {
                        ks.clear_key().unwrap();
                    }
                    let _ = answer.send(());
                });
                let key_was_free = answered.recv_timeout(Duration::from_secs(2)).is_ok();
                // Whatever came of it: every thread can end now.
                drop(conn);
                (key_was_free, export.join().unwrap())
            });

            assert!(key_was_free, "the export held the key while it waited");
            let files = std::fs::read_dir(out.path()).unwrap().count();
            if locks_the_app {
                let error = result.unwrap_err();
                assert!(error.contains("app is locked"), "got: {error}");
                assert_eq!(files, 0);
            } else {
                result.unwrap();
                assert_eq!(files, 1);
            }
        }
    }

    /// One media file can take long to write: the lock counts inside it too.
    #[test]
    fn export_file_refuses_writes_once_the_app_is_locked() {
        use std::io::Write as _;

        let ks = make_key_state();
        let ensure_unlocked = || ks.with_key(|_key| Ok(()));
        let control = super::TransferControl {
            refuse: Some(&ensure_unlocked),
            ..Default::default()
        };
        let mut file = control.stoppable(tempfile::tempfile().unwrap());
        file.write_all(b"before").unwrap();
        ks.clear_key().unwrap();
        assert!(file.write_all(b"after").is_err());
        assert_eq!(file.into_inner().metadata().unwrap().len(), 6);
    }

    /// How the desktop stops an export when the app quits.
    #[test]
    fn a_cancelled_desktop_export_ends_without_a_file() {
        let state = make_state();
        let out = tempfile::tempdir().unwrap();
        for format in [
            super::ExportFormat::MemloreJson,
            super::ExportFormat::PlainText,
        ] {
            let result = super::export_data_after_catchup_guard(
                None,
                &state,
                &make_key_state(),
                out.path().join("export.zip").to_string_lossy().into_owned(),
                format,
                super::ExportScope::All,
                TEST_APP_VERSION,
                &DbSettingCredentialStore,
                Some(&std::sync::atomic::AtomicBool::new(true)),
            );

            assert_eq!(
                result.unwrap_err(),
                crate::ops::transfer::TRANSFER_CANCELLED
            );
            assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
        }
    }

    // ── Test 2: export returns Err when app is locked ────────────────────────
    #[test]
    fn export_data_errors_when_app_locked() {
        let state = make_state();
        let ks = EncryptionKeyState::new(); // key NOT set → locked

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let dest_str = dest.to_string_lossy().to_string();

        let result = super::export_data_inner(
            None,
            &state,
            &ks,
            dest_str,
            super::ExportFormat::default(),
            super::ExportScope::default(),
            TEST_APP_VERSION,
        );
        assert!(result.is_err(), "should return Err when locked");
        let msg = result.unwrap_err();
        assert!(
            msg.to_lowercase().contains("locked"),
            "error message should mention 'locked', got: {msg}"
        );
    }

    // ── Test 3: export handles empty journal ─────────────────────────────────
    #[test]
    fn export_data_handles_empty_journal() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let dest_str = dest.to_string_lossy().to_string();

        let summary = super::export_data_inner(
            None,
            &state,
            &ks,
            dest_str,
            super::ExportFormat::default(),
            super::ExportScope::default(),
            TEST_APP_VERSION,
        )
        .expect("export should succeed");
        assert_eq!(summary.entry_count, 0);

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");

        let mut manifest_bytes = Vec::new();
        archive
            .by_name("manifest.json")
            .expect("manifest.json")
            .read_to_end(&mut manifest_bytes)
            .unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();
        assert_eq!(manifest["entry_count"], 0u64);

        let mut entries_bytes = Vec::new();
        archive
            .by_name("entries.jsonl")
            .expect("entries.jsonl")
            .read_to_end(&mut entries_bytes)
            .unwrap();
        let text = String::from_utf8(entries_bytes).unwrap();
        let non_empty_lines = text.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(non_empty_lines, 0, "no entry lines");
    }

    // ── Test 4: schema_version is always 2 (Phase 3 plaintext schema) ─────────
    #[test]
    fn export_writes_stable_schema_version() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let dest_str = dest.to_string_lossy().to_string();

        super::export_data_inner(
            None,
            &state,
            &ks,
            dest_str,
            super::ExportFormat::default(),
            super::ExportScope::default(),
            TEST_APP_VERSION,
        )
        .expect("export should succeed");

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");
        let mut bytes = Vec::new();
        archive
            .by_name("manifest.json")
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            manifest["schema_version"], 2u64,
            "schema_version must be 2 (Phase 3 plaintext fields)"
        );
    }

    // ── Test 5: scope filtering — journal scope ───────────────────────────────
    #[test]
    fn export_data_scope_filters_by_journal() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();
        let jid = journal_id(&state);

        // Create a second journal and add an entry to it.
        let second_jid = {
            let conn = state.lock().unwrap();
            crate::db::create_journal(&conn, "Second Journal", None)
                .map_err(|e| e.to_string())
                .unwrap()
                .id
        };

        // Insert entry in first journal (Phase 3: plaintext).
        {
            let conn = state.lock().unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("J1 Entry"),
                    content_text: None,
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap();
        }

        // Insert entry in second journal (Phase 3: plaintext).
        {
            let conn = state.lock().unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &second_jid,
                    title: Some("J2 Entry"),
                    content_text: None,
                    preview_text: None,
                    entry_date: 1_700_000_001,
                },
            )
            .unwrap();
        }

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.memlore.zip");
        let dest_str = dest.to_string_lossy().to_string();

        // Export only second journal.
        let summary = super::export_data_inner(
            None,
            &state,
            &ks,
            dest_str,
            super::ExportFormat::MemloreJson,
            super::ExportScope::Journal {
                journal_id: second_jid.clone(),
            },
            TEST_APP_VERSION,
        )
        .expect("export should succeed");

        assert_eq!(summary.entry_count, 1, "only second journal entry exported");

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");
        let mut entries_bytes = Vec::new();
        archive
            .by_name("entries.jsonl")
            .unwrap()
            .read_to_end(&mut entries_bytes)
            .unwrap();
        let text = String::from_utf8(entries_bytes).unwrap();
        assert!(text.contains("J2 Entry"), "J2 entry in output");
        assert!(!text.contains("J1 Entry"), "J1 entry not in output");
    }

    // ── Test 6: plain text export ────────────────────────────────────────────
    #[test]
    fn export_plain_text_creates_txt_files() {
        use std::io::Read as _;

        let state = make_state();
        let ks = make_key_state();
        let jid = journal_id(&state);

        // Phase 3: plaintext directly — no encryption fixture.
        {
            let conn = state.lock().unwrap();
            crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Plain Title"),
                    content_text: Some("body"),
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap();
        }

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.zip");
        let dest_path = dest.to_string_lossy().to_string();

        let summary = super::export_data_inner(
            None,
            &state,
            &ks,
            dest_path,
            super::ExportFormat::PlainText,
            super::ExportScope::All,
            TEST_APP_VERSION,
        )
        .expect("export should succeed");
        assert_eq!(summary.entry_count, 1);

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");
        assert_eq!(archive.len(), 1, "one .txt file in zip");
        let mut buf = Vec::new();
        archive.by_index(0).unwrap().read_to_end(&mut buf).unwrap();
        let content = String::from_utf8(buf).unwrap();
        assert!(content.contains("Plain Title"), "title in txt");
    }

    // ── Markdown export lists exactly the plain-text entry set ───────────────
    #[test]
    fn markdown_export_lists_exactly_the_plain_text_entries() {
        let state = make_state();
        let ks = make_key_state();
        let jid = journal_id(&state);
        let (locked_id, locked_journal_entry_id, plain_id) = {
            let conn = state.lock().unwrap();
            let locked_jid = crate::db::create_journal(&conn, "Locked", None).unwrap().id;
            let invisible_jid = crate::db::create_journal(&conn, "Invisible", None)
                .unwrap()
                .id;
            let add = |journal_id: &str, title: &str| {
                crate::db::create_entry(
                    &conn,
                    crate::db::CreateEntryParams {
                        journal_id,
                        title: Some(title),
                        content_text: Some("body"),
                        preview_text: None,
                        entry_date: 1_700_000_000,
                    },
                )
                .unwrap()
                .id
            };
            let plain = add(&jid, "Plain");
            let locked = add(&jid, "Locked entry");
            let in_locked_journal = add(&locked_jid, "In locked journal");
            let invisible = add(&jid, "Invisible entry");
            add(&invisible_jid, "In invisible journal");
            let trashed = add(&jid, "Trashed");
            crate::db::set_entry_locked(&conn, &locked, true).unwrap();
            crate::db::set_journal_locked(&conn, &locked_jid, true).unwrap();
            crate::db::set_entry_invisible(&conn, &invisible, true, Some("test-vault")).unwrap();
            crate::db::set_journal_invisible(&conn, &invisible_jid, true, Some("test-vault"))
                .unwrap();
            crate::db::trash_entry(&conn, &trashed, 1_700_000_100).unwrap();
            (locked, in_locked_journal, plain)
        };

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("export.zip");
        super::export_data_inner(
            None,
            &state,
            &ks,
            dest.to_string_lossy().to_string(),
            super::ExportFormat::PlainText,
            super::ExportScope::All,
            TEST_APP_VERSION,
        )
        .expect("plain-text export should succeed");
        let archive = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let mut plain_text_ids: Vec<String> = archive
            .file_names()
            .map(|name| name.trim_end_matches(".txt").to_string())
            .collect();
        plain_text_ids.sort();

        let mut markdown_ids: Vec<String> =
            super::list_markdown_export_entries_inner(&state, &ks, &DbSettingCredentialStore)
                .expect("markdown list should succeed")
                .into_iter()
                .map(|row| row.entry.id)
                .collect();
        markdown_ids.sort();

        let mut expected = vec![plain_id, locked_id, locked_journal_entry_id];
        expected.sort();
        assert_eq!(markdown_ids, plain_text_ids);
        assert_eq!(markdown_ids, expected);
    }

    #[test]
    fn markdown_export_is_refused_while_catchup_is_incomplete_or_app_is_locked() {
        let state = make_state();
        let locked = EncryptionKeyState::new();
        assert!(super::list_markdown_export_entries_inner(
            &state,
            &locked,
            &DbSettingCredentialStore
        )
        .unwrap_err()
        .to_lowercase()
        .contains("locked"));

        {
            let conn = state.lock().unwrap();
            crate::db::set_sync_provider(&conn, "local").unwrap();
            crate::db::set_sync_config_json(&conn, "{\"root_path\":\"/tmp/memlore-sync\"}")
                .unwrap();
            crate::db::set_sync_enabled(&conn, true).unwrap();
            crate::db::set_sync_catchup_complete(&conn, false).unwrap();
        }
        let error = super::list_markdown_export_entries_inner(
            &state,
            &make_key_state(),
            &DbSettingCredentialStore,
        )
        .unwrap_err();
        assert_eq!(error, "SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0");
    }

    // ── Test 7: write_markdown_zip creates zip from entries ──────────────────
    #[test]
    fn write_markdown_zip_creates_valid_zip() {
        use std::io::Read as _;

        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("md-export.zip");

        let entries = vec![
            (
                "2024-01-01-entry.md".to_string(),
                "# Hello\n\nWorld".to_string(),
            ),
            (
                "2024-01-02-entry.md".to_string(),
                "# Second\n\nEntry".to_string(),
            ),
        ];

        let count = super::write_markdown_zip_inner(&dest, &entries).expect("write should succeed");
        assert_eq!(count, 2, "two files written");

        let file = std::fs::File::open(&dest).expect("open zip");
        let mut archive = zip::ZipArchive::new(file).expect("parse zip");
        assert_eq!(archive.len(), 2, "two files in zip");

        let mut buf = Vec::new();
        archive
            .by_name("2024-01-01-entry.md")
            .expect("first md file")
            .read_to_end(&mut buf)
            .unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "# Hello\n\nWorld");
    }

    // ── Test 8: write_markdown_zip skips unsafe names, returns written count ─
    #[test]
    fn write_markdown_zip_skips_unsafe_filenames() {
        let dest_dir = tempfile::tempdir().expect("tempdir");
        let dest = dest_dir.path().join("md-safe.zip");

        let entries = vec![
            ("good.md".to_string(), "content".to_string()),
            ("".to_string(), "empty-name-skipped".to_string()),
            ("also-good.md".to_string(), "more".to_string()),
        ];

        let written =
            super::write_markdown_zip_inner(&dest, &entries).expect("write should succeed");
        assert_eq!(written, 2, "only two valid filenames written");

        let file = std::fs::File::open(&dest).expect("open zip");
        let archive = zip::ZipArchive::new(file).expect("parse zip");
        assert_eq!(archive.len(), 2, "zip contains exactly two files");
    }

    // ── format_iso8601_utc spot checks ───────────────────────────────────────
    #[test]
    fn format_iso8601_epoch_is_correct() {
        assert_eq!(super::format_iso8601_utc(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn format_iso8601_known_timestamp() {
        // 2024-01-15T11:50:45Z = 1705319445 (verified with Python datetime.utcfromtimestamp)
        assert_eq!(
            super::format_iso8601_utc(1_705_319_445),
            "2024-01-15T11:50:45Z"
        );
    }
}

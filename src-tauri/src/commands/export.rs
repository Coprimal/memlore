//! E1/E2 Export Backend
//!
//! Implements export Tauri commands:
//!
//! - `export_data` — writes a `.memlore.zip` archive (JSON format) or
//!   plain-text zip to a caller-supplied path.
//! - `list_markdown_export_entries` — lists what the frontend renders for the
//!   Markdown export; carries the sync catch-up guard for that path.
//! - `write_markdown_zip` — receives frontend-rendered Markdown strings and
//!   writes them into a zip at `dest`.
//!
//! The archive contains:
//!
//! - `manifest.json`  — counts and metadata
//! - `full_snapshot.json` — complete SQLite-backed app state for full restore
//! - `entries.jsonl`  — one `ExportedEntry` JSON object per line (plaintext fields)
//! - `journals.json`  — array of all journals
//! - `tags.json`      — array of all tags
//! - `media/<id>.<ext>` — binary media blobs (missing files are skipped)
//!
//! `ops::backup::write_complete_memlore_backup` (used only by the automatic
//! pre-recovery backup in `sync::recovery`, never by
//! `export_data`/`export_data_inner` above) writes the same archive shape but,
//! when a db_key is available, encrypts `full_snapshot.json` into
//! `full_snapshot.json.enc` — see its doc comment for details. The
//! user-facing manual export below is unaffected and always writes plaintext
//! `full_snapshot.json`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::db;
use crate::{AppState, EncryptionKeyState};

pub(crate) use crate::ops::backup::{format_iso8601_utc, is_safe_zip_component, SCHEMA_VERSION};
pub use crate::ops::backup::{ExportManifest, ExportSummary};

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

// ─── Progress event ───────────────────────────────────────────────────────────

const EXPORT_PROGRESS_EVENT: &str = "export:progress";
const SYNC_CATCHUP_INCOMPLETE_ERROR: &str = "SYNC_CATCHUP_INCOMPLETE: pulled=0 total=0";

#[derive(Debug, Clone, Serialize)]
struct ExportProgress {
    percent: u8,
    phase: &'static str,
}

fn emit_progress(app: &AppHandle, percent: u8, phase: &'static str) {
    if let Err(e) = app.emit(EXPORT_PROGRESS_EVENT, ExportProgress { percent, phase }) {
        log::warn!("emit export:progress failed: {e}");
    }
}

/// Refuse a user-initiated export until an active sync has finished pulling
/// every peer. Catch-up counts are event-only today, so the stable error shape
/// carries zeroes for callers that need to identify this condition.
fn ensure_export_sync_catchup_complete(conn: &rusqlite::Connection) -> Result<(), String> {
    let sync_is_configured = crate::commands::sync::make_configured_provider(conn)?.is_some();
    let catchup_complete = db::get_sync_catchup_complete(conn).map_err(|e| e.to_string())?;

    if sync_is_configured && !catchup_complete {
        return Err(SYNC_CATCHUP_INCOMPLETE_ERROR.to_string());
    }

    Ok(())
}

fn export_data_after_catchup_guard(
    app: Option<&AppHandle>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
) -> Result<ExportSummary, String> {
    {
        let conn = state.lock()?;
        ensure_export_sync_catchup_complete(&conn)?;
    }

    export_data_inner(app, state, key_state, dest, format, scope)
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

impl ExportedMedia {
    fn new(m: &db::Media, sha256: Option<String>) -> Self {
        Self {
            id: m.id.clone(),
            file_name: m.file_name.clone(),
            mime_type: m.file_type.clone(),
            size_bytes: m.file_size,
            sha256,
            insertion_mode: Some(m.insertion_mode.clone()),
            sort_order: Some(m.sort_order),
            width: m.width,
            height: m.height,
            duration_seconds: m.duration_seconds,
        }
    }
}

// ─── Core export logic ────────────────────────────────────────────────────────

/// Desktop entry point for [`crate::ops::backup::write_complete_memlore_backup`]
/// with the old signature: writes this build's package version into
/// `manifest.json`. See the ops function for the archive contract.
pub fn write_complete_memlore_backup(
    conn: &rusqlite::Connection,
    dest: &std::path::Path,
    path_overrides: &std::collections::HashMap<String, PathBuf>,
    db_key: Option<&[u8; 32]>,
) -> Result<ExportSummary, String> {
    crate::ops::backup::write_complete_memlore_backup(
        conn,
        dest,
        path_overrides,
        db_key,
        env!("CARGO_PKG_VERSION"),
    )
}

pub fn export_data_inner(
    app: Option<&AppHandle>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest: String,
    format: ExportFormat,
    scope: ExportScope,
) -> Result<ExportSummary, String> {
    let dest_path = PathBuf::from(&dest);

    // Write to a sibling `.tmp` file; rename atomically on success so a
    // mid-export failure never leaves a corrupt archive at the user's path.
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

    let result =
        export_data_to_path(app, state, key_state, &tmp_path, format, scope).and_then(|summary| {
            // Under the key, so that no archive can appear after a lock.
            key_state.with_key(|_key| {
                std::fs::rename(&tmp_path, &dest_path)
                    .map_err(|e| format!("Failed to finalize export file: {e}"))
            })?;
            Ok(summary)
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

/// Held by the running export. Two exports on one day share the `.tmp` file.
static RUNNING: Mutex<()> = Mutex::new(());
/// Set once the app quits; stops a running export like a lock does.
static QUITTING: AtomicBool = AtomicBool::new(false);

fn begin_export() -> Result<MutexGuard<'static, ()>, String> {
    match RUNNING.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => Err("An export is already running".to_string()),
    }
}

/// Stops a running export and waits, 2 seconds at most, until it has removed
/// its unfinished file: that is plain text. A Markdown export is only waited for.
pub fn stop_for_quit() {
    QUITTING.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while begin_export().is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Allows exports again: the installer of an update did not start, so the app
/// goes on after [`stop_for_quit`].
#[cfg(windows)]
pub fn allow_after_failed_quit() {
    QUITTING.store(false, Ordering::SeqCst);
}

/// The export's output file. Refuses every write that starts once the app is
/// locked.
struct UnlockedFile<'a> {
    file: std::fs::File,
    key_state: &'a EncryptionKeyState,
}

impl std::io::Write for UnlockedFile<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        ensure_unlocked(self.key_state).map_err(std::io::Error::other)?;
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl std::io::Seek for UnlockedFile<'_> {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        std::io::Seek::seek(&mut self.file, pos)
    }
}

fn ensure_unlocked(key_state: &EncryptionKeyState) -> Result<(), String> {
    if QUITTING.load(Ordering::SeqCst) {
        return Err("The app is quitting".to_string());
    }
    key_state.with_key(|_key| Ok(()))
}

fn export_data_to_path(
    app: Option<&AppHandle>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    dest_path: &PathBuf,
    format: ExportFormat,
    scope: ExportScope,
) -> Result<ExportSummary, String> {
    // Gate on unlock (key_state keeps the lock/unlock contract even though
    // Phase 3 removed per-field encryption — the key must be loaded to export).
    // Neither the key nor the connection is held while media is read and the
    // archive is written: the UI thread waits for both, also to lock the app.
    ensure_unlocked(key_state)?;
    {
        let conn = state.lock()?;

        if let Some(app) = app {
            emit_progress(app, 5, "collecting");
        }

        // ── Collect all data ────────────────────────────────────────────────

        let ExportSet {
            journals,
            entries: visible_entries,
        } = collect_export_set(&conn)?;
        let all_tags = db::list_tags(&conn, None).map_err(|e| e.to_string())?;

        // Filter entries by scope.
        // TODO(perf): Journal and DateRange variants fetch all entries then filter in Rust.
        // Add db::list_entries_by_journal() and db::list_entries_by_date_range() queries to
        // push filtering down to SQLite for large journals (follow-up, post-Phase 5 MVP).
        let raw_entries = match &scope {
            ExportScope::All => visible_entries,
            ExportScope::Journal { journal_id } => visible_entries
                .into_iter()
                .filter(|e| &e.journal_id == journal_id)
                .collect(),
            ExportScope::DateRange { start, end } => visible_entries
                .into_iter()
                .filter(|e| e.entry_date >= *start && e.entry_date <= *end)
                .collect(),
        };

        let journal_count = journals.len() as u64;
        let tag_count = all_tags.len() as u64;
        let entry_count = raw_entries.len() as u64;

        // The rest of what the JSON format reads, under the same lock so that
        // the archive is one consistent state.
        let mut entry_rows = Vec::new();
        let mut full_snapshot = None;
        // Media files that exist now. One that is gone later was deleted or
        // replaced (video compression) meanwhile: the export fails then, a
        // backup must not leave it out silently.
        let mut on_disk = std::collections::HashSet::new();
        let mut note_on_disk = |path: &str| {
            if std::path::Path::new(path).exists() {
                on_disk.insert(path.to_string());
            }
        };
        if format == ExportFormat::MemloreJson {
            for entry in &raw_entries {
                // The Yjs document blob (plaintext bytes).
                let yjs_raw = db::get_entry_content(&conn, &entry.id)
                    .map_err(|e| format!("get_entry_content {}: {e}", entry.id))?;
                let entry_tags = db::get_tags_for_entry(&conn, &entry.id)
                    .map_err(|e| format!("get_tags_for_entry {}: {e}", entry.id))?;
                let media_rows = db::get_media_for_entry(&conn, &entry.id)
                    .map_err(|e| format!("get_media_for_entry {}: {e}", entry.id))?;
                media_rows
                    .iter()
                    .for_each(|m| note_on_disk(&m.storage_path));
                entry_rows.push((yjs_raw, entry_tags, media_rows));
            }
            if matches!(scope, ExportScope::All) {
                let snapshot =
                    db::export_full_snapshot(&conn).map_err(|e| format!("snapshot export: {e}"))?;
                let snapshot_media =
                    db::list_backup_media_files(&conn).map_err(|e| format!("list media: {e}"))?;
                snapshot_media
                    .iter()
                    .for_each(|m| note_on_disk(&m.storage_path));
                full_snapshot = Some((snapshot, snapshot_media));
            }
        }
        drop(conn);

        if let Some(app) = app {
            emit_progress(app, 15, "writing");
        }

        // ── Build the ZIP ───────────────────────────────────────────────────

        let file = std::fs::File::create(dest_path)
            .map_err(|e| format!("Failed to create export file: {e}"))?;
        let mut zip = ZipWriter::new(UnlockedFile { file, key_state });

        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Markdown export is a two-step frontend-driven flow: the frontend renders
        // Markdown and calls write_markdown_zip directly. Calling export_data with
        // Markdown format is a caller error — return early before writing any file.
        if format == ExportFormat::Markdown {
            return Err(
                "Markdown export requires write_markdown_zip — call that command instead"
                    .to_string(),
            );
        }

        // Plain-text format: one .txt file per entry, no media.
        if format == ExportFormat::PlainText {
            for (idx, entry) in raw_entries.iter().enumerate() {
                let title = entry.title.clone();
                let safe_id = if is_safe_zip_component(&entry.id) {
                    entry.id.clone()
                } else {
                    format!("entry-{idx}")
                };
                let filename = format!("{safe_id}.txt");
                let content = title.unwrap_or_default()
                    + "\n\n"
                    + entry.content_text.as_deref().unwrap_or("");
                zip.start_file(&filename, opts)
                    .map_err(|e| format!("zip start {filename}: {e}"))?;
                zip.write_all(content.as_bytes())
                    .map_err(|e| format!("zip write {filename}: {e}"))?;

                if let Some(app) = app {
                    let pct = 15 + (80 * (idx + 1) / entry_count.max(1) as usize) as u8;
                    emit_progress(app, pct, "writing");
                }
            }
            zip.finish().map_err(|e| format!("zip finish: {e}"))?;
            if let Some(app) = app {
                emit_progress(app, 100, "done");
            }
            return Ok(ExportSummary {
                entry_count,
                journal_count,
                tag_count,
                media_count: 0,
                media_skipped: 0,
            });
        }

        // ── JSON format (MemloreJson) ───────────────────────────────────────

        // journals.json
        let journals_json =
            serde_json::to_vec(&journals).map_err(|e| format!("journals serialize: {e}"))?;
        zip.start_file("journals.json", opts)
            .map_err(|e| format!("zip start journals.json: {e}"))?;
        zip.write_all(&journals_json)
            .map_err(|e| format!("zip write journals.json: {e}"))?;

        // tags.json
        let tags_json =
            serde_json::to_vec(&all_tags).map_err(|e| format!("tags serialize: {e}"))?;
        zip.start_file("tags.json", opts)
            .map_err(|e| format!("zip start tags.json: {e}"))?;
        zip.write_all(&tags_json)
            .map_err(|e| format!("zip write tags.json: {e}"))?;

        // entries.jsonl + media files
        zip.start_file("entries.jsonl", opts)
            .map_err(|e| format!("zip start entries.jsonl: {e}"))?;

        let mut total_media_count = 0u64;
        let mut media_skipped = 0u64;

        // Collect media to write after entries.jsonl closes.
        // Tuple: (storage_path, zip_path) — bytes are read lazily in the copy pass
        // to avoid holding all media in RAM simultaneously.
        let mut media_to_copy: Vec<(String, String)> = Vec::new();
        let mut media_zip_paths: std::collections::HashSet<String> =
            std::collections::HashSet::new();

        for (idx, (entry, (yjs_raw, entry_tags, media_rows))) in
            raw_entries.iter().zip(entry_rows).enumerate()
        {
            ensure_unlocked(key_state)?;

            // Phase 3: all fields are plaintext — no decryption needed.
            let title = entry.title.clone();
            let preview_text = entry.preview_text.clone();
            let location_label = entry.location_label.clone();
            let location_address = entry.location_address.clone();
            let weather_summary = entry.weather_summary.clone();

            let yjs_doc_b64 = yjs_raw.map(|bytes| B64.encode(&bytes));

            let tag_names: Vec<String> = entry_tags.into_iter().map(|t| t.name).collect();

            let mut exported_media: Vec<ExportedMedia> = Vec::new();

            for m in &media_rows {
                ensure_unlocked(key_state)?;
                total_media_count += 1;

                let ext = std::path::Path::new(&m.file_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("bin")
                    .to_string();

                // Guard against zip-slip: both the media ID and extension must
                // be safe path components (no '/', '..', null bytes, etc.).
                if !is_safe_zip_component(&m.id) || !is_safe_zip_component(&ext) {
                    log::warn!("export: skipping media {} — unsafe id or extension", m.id);
                    media_skipped += 1;
                    exported_media.push(ExportedMedia::new(m, None));
                    continue;
                }

                let zip_path = format!("media/{}.{}", m.id, ext);

                // Read the file once to compute sha256 for the entry metadata.
                let file_bytes = match std::fs::read(&m.storage_path) {
                    Ok(b) => b,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::NotFound
                            && on_disk.contains(&m.storage_path) =>
                    {
                        return Err(format!("Failed to read media {}: {e}", m.storage_path));
                    }
                    Err(e) => {
                        log::warn!(
                            "export: skipping missing media {} at {}: {e}",
                            m.id,
                            m.storage_path
                        );
                        media_skipped += 1;
                        exported_media.push(ExportedMedia::new(m, None));
                        continue;
                    }
                };

                let mut hasher = Sha256::new();
                hasher.update(&file_bytes);
                let sha256 = hex::encode(hasher.finalize());

                exported_media.push(ExportedMedia::new(m, Some(sha256)));

                // Store only the paths — bytes are re-read during the zip-copy
                // pass to avoid holding all media in RAM simultaneously.
                media_zip_paths.insert(zip_path.clone());
                media_to_copy.push((m.storage_path.clone(), zip_path));
            }

            let exported_entry = ExportedEntry {
                id: entry.id.clone(),
                journal_id: entry.journal_id.clone(),
                entry_date: entry.entry_date,
                title,
                content_text: entry.content_text.clone(),
                yjs_doc_b64,
                preview_text,
                emotion: entry.emotion.clone(),
                location_label,
                location_address,
                weather_summary,
                weather_icon: entry.weather_icon.clone(),
                latitude: entry.latitude,
                longitude: entry.longitude,
                is_favorite: entry.is_favorite,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
                tags: tag_names,
                media: exported_media,
            };

            let mut line = serde_json::to_string(&exported_entry)
                .map_err(|e| format!("entry serialize: {e}"))?;
            line.push('\n');
            zip.write_all(line.as_bytes())
                .map_err(|e| format!("zip write entry line: {e}"))?;

            if let Some(app) = app {
                let pct = 15 + (60 * (idx + 1) / entry_count.max(1) as usize) as u8;
                emit_progress(app, pct, "writing");
            }
        }

        if let Some((snapshot, snapshot_media)) = full_snapshot {
            let snapshot_json = serde_json::to_vec(&snapshot)
                .map_err(|e| format!("full_snapshot serialize: {e}"))?;
            zip.start_file("full_snapshot.json", opts)
                .map_err(|e| format!("zip start full_snapshot.json: {e}"))?;
            zip.write_all(&snapshot_json)
                .map_err(|e| format!("zip write full_snapshot.json: {e}"))?;

            for m in snapshot_media {
                let ext = std::path::Path::new(&m.file_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("bin")
                    .to_string();
                if !is_safe_zip_component(&m.id) || !is_safe_zip_component(&ext) {
                    log::warn!(
                        "export: skipping snapshot media {} — unsafe id or extension",
                        m.id
                    );
                    media_skipped += 1;
                    continue;
                }
                if let Err(e) = std::fs::metadata(&m.storage_path) {
                    if on_disk.contains(&m.storage_path) {
                        return Err(format!("Failed to read media {}: {e}", m.storage_path));
                    }
                    log::warn!(
                        "export: skipping snapshot media {} at {} — file missing",
                        m.id,
                        m.storage_path
                    );
                    media_skipped += 1;
                    continue;
                }
                let zip_path = format!("media/{}.{}", m.id, ext);
                if media_zip_paths.insert(zip_path.clone()) {
                    media_to_copy.push((m.storage_path, zip_path));
                }
            }
        }

        // ── media files ─────────────────────────────────────────────────────
        for (storage_path, zip_path) in &media_to_copy {
            ensure_unlocked(key_state)?;
            let file_bytes = std::fs::read(storage_path)
                .map_err(|e| format!("Failed to read media {storage_path}: {e}"))?;
            zip.start_file(zip_path.as_str(), opts)
                .map_err(|e| format!("zip start {zip_path}: {e}"))?;
            zip.write_all(&file_bytes)
                .map_err(|e| format!("zip write {zip_path}: {e}"))?;
        }

        // ── manifest.json ───────────────────────────────────────────────────
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| format!("System clock error: {e}"))?
            .as_secs();

        let manifest = ExportManifest {
            schema_version: SCHEMA_VERSION,
            exported_at: format_iso8601_utc(now_secs),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            entry_count,
            journal_count,
            tag_count,
            media_count: total_media_count,
        };
        let manifest_json =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("manifest serialize: {e}"))?;
        zip.start_file("manifest.json", opts)
            .map_err(|e| format!("zip start manifest.json: {e}"))?;
        zip.write_all(&manifest_json)
            .map_err(|e| format!("zip write manifest.json: {e}"))?;

        zip.finish().map_err(|e| format!("zip finish: {e}"))?;

        if let Some(app) = app {
            emit_progress(app, 100, "done");
        }

        Ok(ExportSummary {
            entry_count,
            journal_count,
            tag_count,
            media_count: total_media_count,
            media_skipped,
        })
    }
}

// ─── Tauri commands ───────────────────────────────────────────────────────────

/// Where `export_data` or `write_markdown_zip` wrote its last file in this run;
/// `None` before the first.
#[derive(Default)]
pub struct LastExportPath(Mutex<Option<PathBuf>>);

fn last_export_path(last: &LastExportPath) -> Result<PathBuf, String> {
    last.0
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or_else(|| "nothing was exported in this run".to_string())
}

/// Export journal data to a file at `dest`.
///
/// - `format`: `"memlore_json"` (default), `"plain_text"`.
/// - `scope`: `{"kind":"all"}`, `{"kind":"journal","journal_id":"…"}`,
///   `{"kind":"date_range","start":…,"end":…}`.
///
/// Returns an error if the encryption key is not set (app is locked), also when
/// the app is locked while the export runs; no file is left behind then.
#[tauri::command(async)]
pub fn export_data(
    app: AppHandle,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    last_export: State<'_, LastExportPath>,
    dest: String,
    format: Option<ExportFormat>,
    scope: Option<ExportScope>,
) -> Result<ExportSummary, String> {
    let _running = begin_export()?;
    let dest_path = PathBuf::from(&dest);
    let summary = export_data_after_catchup_guard(
        Some(&app),
        &state,
        &key_state,
        dest,
        format.unwrap_or_default(),
        scope.unwrap_or_default(),
    )?;
    if let Ok(mut last) = last_export.0.lock() {
        *last = Some(dest_path);
    }
    Ok(summary)
}

/// Show the last exported file in the OS file manager.
///
/// Takes no path on purpose: a webview that could name one could make Windows
/// open a network share and send the user's credentials to it, even while the
/// app is locked. For the same reason no capability grants the opener plugin's
/// own reveal command.
#[tauri::command]
pub async fn reveal_last_export(last_export: State<'_, LastExportPath>) -> Result<(), String> {
    let path = last_export_path(&last_export)?;
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string())
}

// ─── Which entries an export contains ────────────────────────────────────────
/// The journals and entries every user-facing export format may contain.
struct ExportSet {
    journals: Vec<db::Journal>,
    entries: Vec<db::Entry>,
}

/// The entry list of every export format: every live entry, locked ones
/// included, except invisible entries and entries of invisible journals (all
/// vaults, whether or not one is open). Trashed entries are left out.
fn collect_export_set(conn: &rusqlite::Connection) -> Result<ExportSet, String> {
    // Unfiltered list so we can drop invisible journals (and their entries)
    // from the export — always-exclude all vaults (decision 10).
    let all_journals = db::list_journals_unfiltered(conn).map_err(|e| e.to_string())?;
    let invisible_journal_ids: std::collections::HashSet<String> = all_journals
        .iter()
        .filter(|journal| journal.is_invisible)
        .map(|journal| journal.id.clone())
        .collect();
    // journals.json / journal_count must not leak invisible journals.
    let journals = all_journals
        .into_iter()
        .filter(|journal| !journal.is_invisible)
        .collect();
    let entries = db::list_all_entries(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|entry| !entry.is_invisible && !invisible_journal_ids.contains(&entry.journal_id))
        .collect();
    Ok(ExportSet { journals, entries })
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
    let ExportSet { journals, entries } = collect_export_set(conn)?;
    let journal_names: std::collections::HashMap<String, String> =
        journals.into_iter().map(|j| (j.id, j.name)).collect();
    entries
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
#[tauri::command(async)]
pub fn list_markdown_export_entries(
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<Vec<MarkdownExportEntry>, String> {
    list_markdown_export_entries_inner(&state, &key_state)
}

fn list_markdown_export_entries_inner(
    state: &AppState,
    key_state: &EncryptionKeyState,
) -> Result<Vec<MarkdownExportEntry>, String> {
    key_state.with_key(|_key| {
        let conn = state.lock()?;
        ensure_export_sync_catchup_complete(&conn)?;
        collect_markdown_export_entries(&conn)
    })
}

/// Receives frontend-rendered Markdown content and packages it into a zip.
///
/// `entries` is an array of `[filename, markdown_content]` pairs.
/// Progress events (`export:progress`) are emitted as files are written.
/// Behind the same unlock gate as `export_data`.
///
/// # Known limitation
/// The entire rendered Markdown payload is serialised through Tauri IPC in a
/// single call.  For very large journals (1000+ entries, ~10 MB+) this can
/// cause a visible UI freeze during `JSON.stringify` on the frontend.
/// TODO: stream entries in batches or move Markdown rendering to Rust to
/// eliminate the IPC bottleneck (follow-up, post-Phase 5 MVP).
#[tauri::command(async)]
pub fn write_markdown_zip(
    app: AppHandle,
    key_state: State<'_, EncryptionKeyState>,
    last_export: State<'_, LastExportPath>,
    dest: String,
    entries: Vec<(String, String)>,
) -> Result<u64, String> {
    let _running = begin_export()?;
    let dest_path = PathBuf::from(&dest);
    let count = write_markdown_zip_unlocked(&key_state, &dest_path, &entries, |percent, phase| {
        emit_progress(&app, percent, phase)
    })?;
    if let Ok(mut last) = last_export.0.lock() {
        *last = Some(dest_path);
    }
    Ok(count)
}

/// Writes the zip at `dest_path` through a `.tmp` sibling. Refuses while the
/// app is locked, before anything touches the path the page named.
fn write_markdown_zip_unlocked(
    key_state: &EncryptionKeyState,
    dest_path: &Path,
    entries: &[(String, String)],
    progress: impl Fn(u8, &'static str),
) -> Result<u64, String> {
    ensure_unlocked(key_state)?;
    let tmp_path = {
        let mut p = dest_path.to_path_buf();
        let mut name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("export")
            .to_string();
        name.push_str(".tmp");
        p.set_file_name(name);
        p
    };

    progress(5, "writing");
    match write_markdown_zip_inner(&tmp_path, entries) {
        Ok(count) => {
            std::fs::rename(&tmp_path, dest_path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp_path);
                format!("Failed to finalize markdown zip: {e}")
            })?;
            progress(100, "done");
            Ok(count)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

/// Core zip writer — no AppHandle dependency, safe to call from tests.
pub(crate) fn write_markdown_zip_inner(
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
    use crate::utils::encryption::{derive_encryption_key, SALT_SIZE};
    use crate::{AppState, EncryptionKeyState};
    use rusqlite::Connection;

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
    fn reveal_has_no_path_before_an_export() {
        assert!(super::last_export_path(&super::LastExportPath::default()).is_err());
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
        assert_eq!(manifest["app_version"], env!("CARGO_PKG_VERSION"));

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
        );
        assert!(result.is_err(), "should return Err when locked");
        let msg = result.unwrap_err();
        assert!(
            msg.to_lowercase().contains("locked"),
            "error message should mention 'locked', got: {msg}"
        );
    }

    /// Exports an entry with two media files, runs `meanwhile` (it gets the
    /// second file) while the export reads the first, a named pipe, and
    /// returns the export's result and how many files it left.
    #[cfg(unix)]
    fn export_interrupted_by(
        meanwhile: impl FnOnce(&AppState, &std::sync::Arc<EncryptionKeyState>, &std::path::Path),
    ) -> (Result<super::ExportSummary, String>, usize) {
        use std::os::unix::fs::OpenOptionsExt as _;

        let state = make_state();
        let ks = std::sync::Arc::new(make_key_state());
        let jid = journal_id(&state);
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("first.jpg");
        let second = dir.path().join("second.jpg");
        assert!(std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success());
        std::fs::write(&second, b"jpeg").unwrap();
        {
            let conn = state.lock().unwrap();
            let entry = crate::db::create_entry(
                &conn,
                crate::db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Secret"),
                    content_text: Some("body text"),
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap();
            for (sort_order, path) in [&pipe, &second].into_iter().enumerate() {
                crate::db::create_media(
                    &conn,
                    crate::db::CreateMediaParams {
                        entry_id: &entry.id,
                        file_name: path.file_name().unwrap().to_str().unwrap(),
                        file_type: "image/jpeg",
                        storage_path: path.to_str().unwrap(),
                        file_size: None,
                        sort_order: sort_order as i64,
                        insertion_mode: "inline",
                        exif_date: None,
                        exif_latitude: None,
                        exif_longitude: None,
                        width: None,
                        height: None,
                    },
                )
                .unwrap();
            }
        }
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("export.memlore.zip");

        let result = std::thread::scope(|scope| {
            let export = scope.spawn(|| {
                super::export_data_inner(
                    None,
                    &state,
                    &ks,
                    dest.to_string_lossy().into_owned(),
                    super::ExportFormat::MemloreJson,
                    super::ExportScope::All,
                )
            });
            // Without blocking, a pipe opens for writing only while it is read.
            let writer = loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&pipe)
                {
                    Ok(writer) => break Some(writer),
                    Err(_) if export.is_finished() => break None,
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            };
            // So that no later read of it can block, whatever fails below.
            std::fs::remove_file(&pipe).unwrap();
            meanwhile(&state, &ks, &second);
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
        let (result, left) = export_interrupted_by(|state, ks, _| {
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
        });

        let err = result.unwrap_err();
        assert!(err.contains("app is locked"), "got: {err}");
        assert_eq!(left, 0, "a stopped export must leave no file");
    }

    /// The app stays usable during an export: a media file that goes away
    /// meanwhile must not be left out of the archive silently.
    #[cfg(unix)]
    #[test]
    fn export_fails_when_a_media_file_vanishes_while_it_runs() {
        let (result, left) =
            export_interrupted_by(|_, _, second| std::fs::remove_file(second).unwrap());

        let err = result.unwrap_err();
        assert!(
            err.contains("Failed to read media") && err.contains("second.jpg"),
            "got: {err}"
        );
        assert_eq!(left, 0);
    }

    /// One media file can take long to write: the lock counts inside it too.
    #[test]
    fn export_file_refuses_writes_once_the_app_is_locked() {
        use std::io::Write as _;

        let ks = make_key_state();
        let mut file = super::UnlockedFile {
            file: tempfile::tempfile().unwrap(),
            key_state: &ks,
        };
        file.write_all(b"before").unwrap();
        ks.clear_key().unwrap();
        assert!(file.write_all(b"after").is_err());
        assert_eq!(file.file.metadata().unwrap().len(), 6);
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
        )
        .expect("plain-text export should succeed");
        let archive = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let mut plain_text_ids: Vec<String> = archive
            .file_names()
            .map(|name| name.trim_end_matches(".txt").to_string())
            .collect();
        plain_text_ids.sort();

        let mut markdown_ids: Vec<String> = super::list_markdown_export_entries_inner(&state, &ks)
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

    // The page names the path, and on Windows a path on a network share makes
    // the system sign in to it: a locked app must not touch it.
    #[test]
    fn markdown_zip_writes_nothing_while_the_app_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("export.zip");
        let entries = vec![("a.md".to_string(), "# a".to_string())];

        let locked = EncryptionKeyState::new();
        let err =
            super::write_markdown_zip_unlocked(&locked, &dest, &entries, |_, _| {}).unwrap_err();
        assert!(err.to_lowercase().contains("locked"), "got: {err}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let count =
            super::write_markdown_zip_unlocked(&make_key_state(), &dest, &entries, |_, _| {})
                .unwrap();
        assert_eq!(count, 1);
        assert!(dest.is_file());
    }

    #[test]
    fn markdown_export_is_refused_while_catchup_is_incomplete_or_app_is_locked() {
        let state = make_state();
        let locked = EncryptionKeyState::new();
        assert!(super::list_markdown_export_entries_inner(&state, &locked)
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
        let error =
            super::list_markdown_export_entries_inner(&state, &make_key_state()).unwrap_err();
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

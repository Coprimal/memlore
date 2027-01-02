//! E3 Import Backend
//!
//! Ingests a `.memlore.zip` archive (produced by [`ops::export`]) or a
//! folder of Markdown / plain-text files into the local SQLite database.
//!
//! Two modes are supported:
//!
//! - **MergeNewer** — an imported entry matches the local row with its id,
//!   else, when it has text, one with its date and text. The higher
//!   `updated_at` wins (last-writer-wins), a trashed or deleted row comes back,
//!   and a locked or invisible one is left alone (see [`entry_action`]).
//!   Every changed row is queued for sync (see [`write_entry_row`]).
//!   Entries with no local match are inserted as new rows. Apple Journal has
//!   rules of its own.
//! - **ReplaceAll** — all existing entries, tags, media, and entry-tag rows
//!   are deleted before the import runs. Journals are preserved and will be
//!   upserted from the archive's `journals.json` if present. A full backup
//!   replaces the whole journal and disconnects sync; the device keeps its own
//!   id and keys (see `db::restore_full_snapshot`).
//!
//! Both modes remove the empty journal a new vault starts with, when nobody used
//! it and the archive brings another one (`db::untouched_starter_journal`).
//!
//! The frontend wraps Replace-all in a "type DELETE to confirm" modal
//! (see `src/components/settings/data/ImportModal.tsx`); the backend does
//! not re-verify that gate — it trusts the caller.

use std::io::{BufRead as _, Read};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::db;
use crate::ops::export::TransferProgress;
use crate::ops::transfer::{
    check_room, megabytes, member_size, open_archive, open_member, open_member_as,
    read_text_member, with_vault, Capped, TransferControl, TransferLimits, VaultAccess,
    MAX_STEP_BYTES, TRANSFER_CANCELLED,
};
use crate::sync::entry_sync::{merge_yjs_full_state_updates, yjs_lineages_disjoint};
use crate::utils::time::now_unix;
use crate::yjs_doc::{
    check_entry_body, extract_entry_text, extract_inline_media_ids, extract_structure_dump,
    replace_entry_body,
};
use crate::{AppState, EncryptionKeyState};

/// Schema version we accept. Must match `export::SCHEMA_VERSION`.
/// v1 archives (pre-Phase-3) may contain per-field AES-GCM ciphertext in
/// title/preview_text/etc. — importing them into a Phase-3 DB would store
/// ciphertext as plaintext text, corrupting the journal. Reject v1 cleanly.
const SUPPORTED_SCHEMA_VERSION: u32 = 2;

// ─── Public enums ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    /// Lossless `.memlore.zip` produced by the Export backend.
    MemloreZip,
    /// A folder of `.md` files, each with optional `---` YAML frontmatter.
    MarkdownFolder,
    /// A folder of `.txt` files — body-only, no frontmatter.
    PlainTextFolder,
    /// Day One 2023+ JSON ZIP export.
    #[serde(rename = "dayone_zip")]
    DayOneZip,
    /// Journey v2 ZIP export (one JSON file per entry).
    JourneyZip,
    /// Local Apple Journal HTML folder export (`index.html` + `Entries/` + `Resources/`).
    AppleJournalFolder,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// Keep existing entries; skip duplicates; last-writer-wins on overlap.
    MergeNewer,
    /// Wipe entries/tags/media first, then import fresh.
    ReplaceAll,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub imported: u64,
    pub skipped_duplicates: u64,
    pub errors: Vec<String>,
    /// Additive structured warnings. Empty for existing formats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ImportWarning>,
    /// Apple Journal accounting. Absent for Day One / Journey / markdown / zip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apple: Option<AppleImportReport>,
    /// The user stopped the import: the counts are what it had finished.
    #[serde(default)]
    pub cancelled: bool,
    /// "Replace all" restored a full backup: this device is connected to no sync
    /// folder now.
    #[serde(default)]
    pub sync_off: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportWarning {
    pub kind: String,
    pub message: String,
    /// Structured conversion feature when known (e.g. `font-color`, `asset-type:livephoto`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<String>,
}

impl ImportWarning {
    fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            feature: None,
        }
    }

    fn with_feature(
        kind: impl Into<String>,
        message: impl Into<String>,
        feature: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            feature: Some(feature.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppleImportReport {
    pub entries_imported: u64,
    pub entries_failed: u64,
    pub resources_referenced: u64,
    pub resources_imported: u64,
    pub resources_missing: u64,
    pub resources_unsupported: u64,
    pub resources_unreferenced: u64,
    /// Exact fingerprint matches skipped in this destination journal.
    #[serde(default)]
    pub entries_skipped_exact: u64,
    /// Same source identity, different fingerprint — new entry created.
    #[serde(default)]
    pub entries_source_changed: u64,
}

/// Additive Apple Journal options. Absent for existing import formats.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppleJournalImportOptions {
    #[serde(default)]
    pub conversion_timezone: Option<String>,
    #[serde(default)]
    pub expected_source_hash: Option<String>,
}

/// Reviewable Apple Journal preflight. Does not mutate the DB or live media dir.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppleJournalImportPreview {
    pub source_hash: String,
    pub conversion_timezone: String,
    pub date_policy: String,
    pub date_precision: String,
    pub clock_is_synthetic: bool,
    pub entries: u64,
    pub resources_referenced: u64,
    pub resources_would_import: u64,
    pub resources_missing: u64,
    pub resources_unsupported: u64,
    pub resources_unreferenced: u64,
    pub warnings: Vec<ImportWarning>,
}

// ─── What the app gives and gets ─────────────────────────────────────────────

/// What an import needs from the app that runs it.
#[derive(Clone, Copy)]
pub struct ImportEnv<'a> {
    /// The folder the imported attachments are stored in for good:
    /// `<app data>/media` in the app, a temp folder in tests. The app's native
    /// code makes it, never an argument of a command or a setting: whoever
    /// chooses it chooses where an archive writes.
    pub media_root: &'a Path,
    pub control: TransferControl<'a>,
    /// Where an earlier version of the app stored imported attachments, in a
    /// temp folder the OS empties. `None` when no version did. From the app's
    /// native code only, like [`Self::media_root`].
    pub lost_import_dir: Option<&'a Path>,
    /// Whether the app can compress videos. Only then does an Apple Journal
    /// import (no other one does it) hold its videos out of the upload and
    /// return them as [`VideoToCompress`].
    pub transcode_videos: bool,
}

/// An imported video whose row is held (`awaiting_compression`) until the app
/// has compressed it.
#[derive(Debug, Clone)]
pub struct VideoToCompress {
    pub media_id: String,
    pub src_path: PathBuf,
    pub mode: crate::utils::video_compression::VideoCompressionMode,
}

// ─── Wire structs (must round-trip with `export::ExportedEntry`) ─────────────

#[derive(Debug, Deserialize)]
struct ImportedManifest {
    schema_version: u32,
    #[allow(dead_code)]
    #[serde(default)]
    exported_at: String,
    #[allow(dead_code)]
    #[serde(default)]
    app_version: String,
}

#[derive(Debug, Deserialize)]
struct ImportedJournal {
    id: String,
    name: String,
    #[serde(default)]
    color: Option<String>,
    created_at: i64,
    updated_at: i64,
    #[serde(default)]
    sort_order: i64,
}

#[derive(Debug, Deserialize)]
struct ImportedTag {
    #[allow(dead_code)]
    #[serde(default)]
    id: String,
    name: String,
    #[serde(default)]
    color: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ImportedEntry {
    id: String,
    journal_id: String,
    entry_date: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content_text: Option<String>,
    #[serde(default)]
    yjs_doc_b64: Option<String>,
    #[serde(default)]
    preview_text: Option<String>,
    #[serde(default)]
    emotion: Option<String>,
    #[serde(default)]
    location_label: Option<String>,
    #[serde(default)]
    location_address: Option<String>,
    #[serde(default)]
    weather_summary: Option<String>,
    #[serde(default)]
    weather_icon: Option<String>,
    #[serde(default)]
    latitude: Option<f64>,
    #[serde(default)]
    longitude: Option<f64>,
    #[serde(default)]
    is_favorite: Option<bool>,
    created_at: i64,
    updated_at: i64,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    media: Vec<ImportedMedia>,
    /// Made from another app's export or a text file, which cannot say all that
    /// a row holds: a detail missing here is not one the user removed.
    #[serde(skip)]
    partial: bool,
}

impl ImportedEntry {
    fn text_size(&self) -> usize {
        self.content_text.as_ref().map_or(0, String::len)
            + self.yjs_doc_b64.as_ref().map_or(0, String::len)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ImportedMedia {
    id: String,
    file_name: String,
    mime_type: String,
    #[serde(default)]
    size_bytes: Option<i64>,
    #[serde(default)]
    sha256: Option<String>,
    // Absent from archives of v0.3.0 and older.
    #[serde(default)]
    insertion_mode: Option<String>,
    #[serde(default)]
    sort_order: Option<i64>,
    #[serde(default)]
    width: Option<i64>,
    #[serde(default)]
    height: Option<i64>,
    #[serde(default)]
    duration_seconds: Option<f64>,
}

impl ImportedMedia {
    fn valid_insertion_mode(&self) -> Option<&str> {
        self.insertion_mode
            .as_deref()
            .filter(|mode| matches!(*mode, "inline" | "attached"))
    }

    fn valid_duration(&self) -> Option<f64> {
        self.duration_seconds.filter(is_usable_duration)
    }
}

fn is_usable_duration(seconds: &f64) -> bool {
    seconds.is_finite() && *seconds > 0.0
}

// ─── Day One 2023+ format structs ─────────────────────────────────────────────

/// The `entries` of a `Journal.json`. Stops reading at one more than `limit`,
/// and says so in `is_over`: a small file can hold millions of empty ones.
struct DayOneExport<'a> {
    limit: usize,
    is_over: &'a std::cell::Cell<bool>,
}

impl<'de> serde::de::DeserializeSeed<'de> for DayOneExport<'_> {
    type Value = Vec<DayOneEntry>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DayOneExport<'_> {
    type Value = Vec<DayOneEntry>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a Day One export")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = None;
        while let Some(key) = map.next_key::<String>()? {
            if key != "entries" {
                map.next_value::<serde::de::IgnoredAny>()?;
            } else if entries.is_some() {
                return Err(serde::de::Error::duplicate_field("entries"));
            } else {
                entries = Some(map.next_value_seed(DayOneList(&self))?);
            }
        }
        Ok(entries.unwrap_or_default())
    }
}

struct DayOneList<'a>(&'a DayOneExport<'a>);

impl<'de> serde::de::DeserializeSeed<'de> for DayOneList<'_> {
    type Value = Vec<DayOneEntry>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DayOneList<'_> {
    type Value = Vec<DayOneEntry>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a list of entries")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = seq.next_element()? {
            if entries.len() == self.0.limit {
                self.0.is_over.set(true);
                return Err(serde::de::Error::custom("too many entries"));
            }
            entries.push(entry);
        }
        Ok(entries)
    }
}

fn parse_dayone(text: &str, limit: usize) -> Result<Vec<DayOneEntry>, String> {
    use serde::de::DeserializeSeed as _;
    let is_over = std::cell::Cell::new(false);
    let export = DayOneExport {
        limit,
        is_over: &is_over,
    };
    let mut json = serde_json::Deserializer::from_str(text);
    export
        .deserialize(&mut json)
        .and_then(|entries| json.end().map(|()| entries))
        .map_err(|e| match is_over.get() {
            true => too_many_entries(limit),
            false => invalid_json("Journal.json", &e),
        })
}

#[derive(Debug, Deserialize)]
struct DayOneEntry {
    #[serde(default)]
    uuid: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(rename = "creationDate", default)]
    creation_date: Option<String>,
    #[serde(rename = "modifiedDate", default)]
    modified_date: Option<String>,
    #[serde(rename = "isStarred", default)]
    is_starred: Option<bool>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    location: Option<DayOneLocation>,
    #[serde(default)]
    weather: Option<DayOneWeather>,
    #[serde(default)]
    photos: Vec<DayOnePhoto>,
}

impl DayOneEntry {
    /// What it takes in memory: its texts, and the fixed size of the entry and of
    /// each tag and photo. No less than its share of the JSON but for the names,
    /// the punctuation and the escapes there.
    fn size(&self) -> usize {
        let len = |text: &Option<String>| text.as_ref().map_or(0, String::len);
        let tags = self.tags.iter().map(|tag| size_of::<String>() + tag.len());
        let photos = self.photos.iter().map(|p| {
            size_of::<DayOnePhoto>() + len(&p.identifier) + len(&p.md5) + len(&p.photo_type)
        });
        let place = self.location.as_ref();
        let weather = self.weather.as_ref();
        size_of::<Self>()
            + len(&self.uuid)
            + len(&self.text)
            + len(&self.creation_date)
            + len(&self.modified_date)
            + place.map_or(0, |l| len(&l.place_name) + len(&l.user_label))
            + weather.map_or(0, |w| len(&w.conditions_description) + len(&w.weather_code))
            + tags.sum::<usize>()
            + photos.sum::<usize>()
    }
}

#[derive(Debug, Deserialize)]
struct DayOneLocation {
    #[serde(default)]
    latitude: Option<f64>,
    #[serde(default)]
    longitude: Option<f64>,
    #[serde(rename = "placeName", default)]
    place_name: Option<String>,
    #[serde(rename = "userLabel", default)]
    user_label: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DayOneWeather {
    #[serde(rename = "conditionsDescription", default)]
    conditions_description: Option<String>,
    #[serde(rename = "weatherCode", default)]
    weather_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DayOnePhoto {
    /// Moment id referenced from the entry body as `![](dayone-moment://ID)`.
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    md5: Option<String>,
    #[serde(rename = "type", default)]
    photo_type: Option<String>,
}

// ─── Journey v2 format structs ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct JourneyEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    date_journal: Option<i64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    lat: f64,
    #[serde(default)]
    lon: f64,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    photos: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
}

struct JourneyPlannedPhoto {
    member: String,
    media_id: String,
    ext: String,
    mime: &'static str,
    mode: &'static str,
}

fn journey_photo_insertion_mode(
    photo_filename: &str,
    inline_names: &[String],
    distinguish_inline: bool,
) -> &'static str {
    if !distinguish_inline {
        return "attached";
    }
    let name = Path::new(photo_filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(photo_filename);
    if inline_names.iter().any(|inline| inline == name) {
        "inline"
    } else {
        "attached"
    }
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// The `updated_at` of an archive, which nothing vouches for. One far ahead of
/// the clock would win over every later edit on every device, so it is capped
/// as that of a peer is.
fn archived_stamp(updated_at: i64) -> i64 {
    updated_at.clamp(0, now_unix() + crate::sync::engine::MAX_CLOCK_SKEW_SECS)
}

/// The text half of an entry's dedup key.
fn content_hash(content_text: Option<&str>) -> String {
    let mut h = Sha256::new();
    h.update(content_text.unwrap_or("").as_bytes());
    hex::encode(h.finalize())
}

/// Returns `true` if `s` is safe to use as a zip entry path component and as a
/// file name in the media folder. Stricter than the export side
/// (`ops::backup::is_safe_zip_component`): no hidden file, because the
/// app keeps its own there (the Apple import manifest), and no `:`, which
/// names a stream of another file on Windows.
fn is_safe_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('.')
        && !s.contains(':')
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('\0')
        && !s.contains("..")
}

/// The extension of a file name from an archive, the same on every OS. `Path`
/// takes a `\` for a folder separator on Windows, so it finds none in `x.a\b`
/// there, and [`is_safe_component`] would not get to see it.
fn archived_extension(file_name: &str) -> Option<&str> {
    let name = file_name.rsplit('/').find(|part| !part.is_empty())?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && name != "..").then_some(ext)
}

/// The ids of the rows that have text, by date and text. Several rows can share
/// a key. Rows change while an import runs, so whoever matches one reads it
/// again.
type DedupMap = std::collections::HashMap<(i64, String), Vec<String>>;

const MAX_ROWS_PER_DEDUP_KEY: usize = 64;

fn has_text(content_text: Option<&str>) -> bool {
    content_text.is_some_and(|text| !text.trim().is_empty())
}

fn build_dedup_map(conn: &rusqlite::Connection) -> Result<DedupMap, String> {
    // Include soft-deleted entries so a re-imported previously-deleted entry
    // resurrects the existing row (via LWW upsert) rather than creating a
    // ghost twin and leaving the soft-deleted original forever.
    // Trashed entries are `is_deleted = 1` too, so they resurrect the same
    // way; `write_entry_row` clears their `trashed_at`.
    let rows = db::list_all_entries_including_deleted(conn).map_err(|e| e.to_string())?;
    let mut map = DedupMap::new();
    for e in rows {
        if has_text(e.content_text.as_deref()) {
            let key = (e.entry_date, content_hash(e.content_text.as_deref()));
            let ids: &mut Vec<String> = map.entry(key).or_default();
            // Every entry with this key reads each of them again: thousands of
            // equal ones, from a crafted archive, would hold the import up.
            if ids.len() < MAX_ROWS_PER_DEDUP_KEY {
                ids.push(e.id);
            }
        }
    }
    Ok(map)
}

/// What an import does with one entry of its source.
enum EntryAction {
    Insert,
    Skip,
    /// The live row takes the newer copy.
    Overwrite(MatchedRow),
    /// The trashed or deleted row comes back with the imported copy.
    Revive(MatchedRow),
}

struct MatchedRow {
    id: String,
    journal_id: String,
    updated_at: i64,
    cover_media_id: Option<String>,
}

/// Decides for `.memlore.zip`, Day One, Journey and text folders which row
/// `imported` matches and what happens to it.
///
/// The row with the entry's id comes first: an entry edited since its export
/// no longer has the date and text of that export. Else an entry with text
/// matches a row by date and text, on its own date or, when no row has that,
/// on `older_date`. An entry without text (photo-only) matches by id alone.
/// Older builds stored an id that sync refuses as it was, so such a row comes
/// before the one with the id of [`synced_id`].
///
/// `heal_missing_doc` lets the row with the entry's id take the copy whatever
/// the stamps when it has no Yjs document: older builds stored Day One and
/// Journey entries so.
fn entry_action(
    conn: &rusqlite::Connection,
    dedup: &DedupMap,
    imported: &ImportedEntry,
    older_date: Option<i64>,
    mode: ImportMode,
    heal_missing_doc: bool,
) -> Result<EntryAction, String> {
    let mut same_id = db::get_entry(conn, &imported.id).map_err(|e| e.to_string())?;
    if same_id.is_none() {
        same_id = db::get_entry(conn, &synced_id(&imported.id)).map_err(|e| e.to_string())?;
    }
    let heal = heal_missing_doc && same_id.is_some();
    let matched = match same_id {
        Some(row) => Some(row),
        None => match row_of_date_and_text(conn, dedup, imported, imported.entry_date)? {
            Some(row) => Some(row),
            None => match older_date {
                Some(date) => row_of_date_and_text(conn, dedup, imported, date)?,
                None => None,
            },
        },
    };
    let Some(row) = matched else {
        return Ok(EntryAction::Insert);
    };
    if is_protected(&row) {
        return Ok(EntryAction::Skip);
    }
    let matched = MatchedRow {
        id: row.id,
        journal_id: row.journal_id,
        updated_at: row.updated_at,
        cover_media_id: row.cover_media_id,
    };
    // Before the stamps: a delete sets `updated_at` to now, which would
    // otherwise make every re-import report "skipped duplicates".
    if row.is_deleted {
        return Ok(EntryAction::Revive(matched));
    }
    let doc_missing = heal
        && db::get_entry_content(conn, &matched.id)
            .map_err(|e| e.to_string())?
            .is_none_or(|doc| doc.is_empty());
    if !doc_missing && mode == ImportMode::MergeNewer && matched.updated_at >= imported.updated_at {
        return Ok(EntryAction::Skip);
    }
    Ok(EntryAction::Overwrite(matched))
}

/// Locked or invisible, itself or through its journal: [`db::get_entry`] merges
/// the journal's flags into the row's. No import may change such a row.
fn is_protected(row: &db::Entry) -> bool {
    row.is_locked || row.is_invisible
}

/// The row that holds the text of `imported` on `entry_date`: a live one that
/// is not protected, else a trashed or deleted one that is not, else a
/// protected one. Of several equal ones, the last changed.
fn row_of_date_and_text(
    conn: &rusqlite::Connection,
    dedup: &DedupMap,
    imported: &ImportedEntry,
    entry_date: i64,
) -> Result<Option<db::Entry>, String> {
    let text = imported.content_text.as_deref();
    if !has_text(text) {
        return Ok(None);
    }
    let mut best: Option<db::Entry> = None;
    for id in dedup
        .get(&(entry_date, content_hash(text)))
        .into_iter()
        .flatten()
    {
        // An earlier entry of this import may have replaced the row's text.
        let Some(row) = db::get_entry(conn, id)
            .map_err(|e| e.to_string())?
            .filter(|row| row.entry_date == entry_date && row.content_text.as_deref() == text)
        else {
            continue;
        };
        let rank = |r: &db::Entry| (!is_protected(r), !r.is_deleted, r.updated_at, r.id.clone());
        if best.as_ref().is_none_or(|b| rank(&row) > rank(b)) {
            best = Some(row);
        }
    }
    Ok(best)
}

// ─── Public entry point ──────────────────────────────────────────────────────

/// [`import_data_with_limits`] with the limits of a desktop.
pub fn import_data_inner(
    env: ImportEnv<'_>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    src: String,
    format: ImportFormat,
    mode: ImportMode,
    journal_id: Option<String>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    let limits = TransferLimits::desktop().with_free_space_of(env.media_root);
    import_data_with_limits(
        env, &limits, state, key_state, src, format, mode, journal_id,
    )
}

/// The caller compresses the returned videos: their rows are committed and held.
///
/// `limits` are for the archives and text files. An Apple Journal folder has its
/// own ([`AppleStagingLimits`]).
#[allow(clippy::too_many_arguments)]
pub fn import_data_with_limits(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    state: &AppState,
    key_state: &EncryptionKeyState,
    src: String,
    format: ImportFormat,
    mode: ImportMode,
    journal_id: Option<String>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    // Resolve db_key up front — needed to decrypt an automatic recovery
    // backup's full_snapshot.json.enc member (Fix 4). Must happen BEFORE the
    // with_key gate below: EncryptionKeyState's inner mutex is not
    // reentrant, so calling with_db_key from inside the with_key closure
    // (e.g. deep inside import_memlore_zip) would self-deadlock. `.ok()`
    // collapses "locked" / no-such-member into None, which
    // read_optional_encrypted_snapshot only needs when the encrypted member
    // is actually present.
    let backup_db_key = key_state.with_db_key(|k| Ok(*k)).ok();
    let job = ImportJob {
        control: env.control,
        vault: state,
        mode,
        steps: None,
    };

    // Gate on unlock (key_state keeps the lock/unlock contract even though
    // Phase 3 removed per-field encryption — the key must be loaded to import).
    key_state.with_key(|_key| {
        run_import(
            env,
            limits,
            job,
            backup_db_key.as_ref(),
            &src,
            format,
            journal_id.as_deref(),
            None,
        )
    })
}

/// A merge import that holds the vault only for one step at a time, for an app
/// that must be able to lock meanwhile. `vault` checks the key itself, at every
/// call.
///
/// Every step is committed on its own. An error before the first commit is
/// returned as one; a later one is the last of the summary's `errors`. A stopped
/// import returns a summary that says `cancelled`, whatever it had finished. The
/// same source can be imported again to add the rest.
///
/// An Apple Journal folder keeps its one transaction and does not use
/// `steps`: it does no file I/O in there, and its files have a manifest of their
/// own.
pub fn import_data_in_steps<'a>(
    env: ImportEnv<'a>,
    limits: &TransferLimits,
    vault: &'a dyn VaultAccess,
    steps: ImportSteps<'a>,
    src: &str,
    format: ImportFormat,
    journal_id: Option<&str>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    if !steps.staging_dir.is_dir() {
        return Err("The staging folder is missing".to_string());
    }
    let job = ImportJob {
        control: env.control,
        vault,
        mode: ImportMode::MergeNewer,
        steps: Some(steps),
    };
    run_import(env, limits, job, None, src, format, journal_id, None)
}

/// `options` are for an Apple Journal folder.
#[allow(clippy::too_many_arguments)]
fn run_import<'a>(
    env: ImportEnv<'a>,
    limits: &TransferLimits,
    job: ImportJob<'a>,
    backup_db_key: Option<&[u8; 32]>,
    src: &str,
    format: ImportFormat,
    journal_id: Option<&str>,
    options: Option<&AppleJournalImportOptions>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    env.control.report(5, "reading");
    let summary = match format {
        ImportFormat::MemloreZip => import_memlore_zip(env, limits, job, backup_db_key, src),
        ImportFormat::MarkdownFolder => {
            import_text_folder(env, limits, job, src, /* markdown */ true, journal_id)
        }
        ImportFormat::PlainTextFolder => {
            import_text_folder(env, limits, job, src, /* markdown */ false, journal_id)
        }
        ImportFormat::DayOneZip => import_dayone_zip(env, limits, job, src, journal_id),
        ImportFormat::JourneyZip => import_journey_zip(env, limits, job, src, journal_id),
        ImportFormat::AppleJournalFolder => {
            // TODO(later): accept AppleJournalEntries.zip without a prior
            // extract. See docs/LATER.md.
            let imported = import_apple_journal_folder(env, job, src, journal_id, options);
            return or_cancelled(env.control, imported);
        }
    };
    or_cancelled(env.control, summary.map(|summary| (summary, Vec::new())))
}

/// An import that was stopped before it committed anything did not fail.
/// Whatever its error is: the lock that stops an import also takes its vault.
fn or_cancelled(
    control: TransferControl<'_>,
    imported: Result<(ImportSummary, Vec<VideoToCompress>), String>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    match imported {
        Err(_) if control.check().is_err() => {
            let summary = ImportSummary {
                cancelled: true,
                ..ImportSummary::default()
            };
            Ok((summary, Vec::new()))
        }
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn import_data_inner_with_options(
    env: ImportEnv<'_>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    src: String,
    format: ImportFormat,
    mode: ImportMode,
    journal_id: Option<String>,
    options: Option<AppleJournalImportOptions>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    if format != ImportFormat::AppleJournalFolder {
        return import_data_inner(env, state, key_state, src, format, mode, journal_id);
    }
    let job = ImportJob {
        control: env.control,
        vault: state,
        mode,
        steps: None,
    };
    key_state.with_key(|_key| {
        run_import(
            env,
            &TransferLimits::desktop(),
            job,
            None,
            &src,
            format,
            journal_id.as_deref(),
            options.as_ref(),
        )
    })
}

// ─── One transaction, or steps ───────────────────────────────────────────────

/// Splits an import into transactions, so that the vault is free between them
/// and a stopped import keeps what it finished. The attachments of a step are
/// unpacked before its transaction, into a folder where they do no harm when the
/// app is killed meanwhile.
#[derive(Clone, Copy)]
pub struct ImportSteps<'a> {
    pub entries_per_step: usize,
    /// A folder that is this import's own, on the volume of the media folder.
    pub staging_dir: &'a Path,
}

/// The entries of an archive or folder, one after the other.
trait EntrySource {
    type Item;

    fn total(&self) -> usize;

    /// The next entry, converted as far as that is possible without the vault,
    /// and how many bytes it was read from.
    fn next(&mut self) -> Result<Option<(Self::Item, usize)>, String>;

    /// Before the import changes anything, also before a "replace all" wipes the
    /// vault. Called again when that first transaction was rolled back.
    fn before_import(&mut self, _conn: &rusqlite::Connection) -> Result<(), String> {
        Ok(())
    }

    /// Before the entries of every transaction: what the last one learned of the
    /// vault may be out of date, or was rolled back. `is_first` until one has
    /// been committed.
    fn begin(
        &mut self,
        conn: &rusqlite::Connection,
        mode: ImportMode,
        is_first: bool,
    ) -> Result<(), String>;

    /// Decides what happens to `item` and writes it. Called again for the same
    /// `item` when [`Step::unpack`] had to ask for a file.
    fn write(&mut self, step: &mut Step<'_, '_>, item: &Self::Item) -> Result<(), String>;

    /// After the last entry of the import.
    fn finish(&mut self, _conn: &rusqlite::Connection) -> Result<(), String> {
        Ok(())
    }
}

/// An attachment by its entry's place in the step and its own in the entry.
type AttachmentKey = (usize, usize);

/// What the entries of one transaction came to.
#[derive(Default)]
struct StepResult {
    imported: u64,
    skipped: u64,
    errors: Vec<String>,
    tag_ids: std::collections::HashMap<String, String>,
    /// Not unpacked yet. The transaction must not be committed.
    wanted: Vec<(AttachmentKey, WantedFile)>,
}

/// What is committed so far.
#[derive(Default)]
struct Committed {
    transactions: usize,
    result: StepResult,
}

impl Committed {
    fn add(&mut self, step: StepResult) {
        self.transactions += 1;
        self.result.imported += step.imported;
        self.result.skipped += step.skipped;
        self.result.errors.extend(step.errors);
    }

    fn into_summary(self) -> ImportSummary {
        ImportSummary {
            imported: self.result.imported,
            skipped_duplicates: self.result.skipped,
            errors: self.result.errors,
            ..ImportSummary::default()
        }
    }
}

/// What an entry is written with.
struct Step<'s, 'a> {
    conn: &'s rusqlite::Connection,
    mode: ImportMode,
    dedup: &'s DedupMap,
    attachments: &'s mut Attachments<'a>,
    /// The entry's place in the step.
    place: usize,
    result: &'s mut StepResult,
}

impl Step<'_, '_> {
    fn action(
        &self,
        imported: &ImportedEntry,
        older_date: Option<i64>,
        heal_missing_doc: bool,
    ) -> Result<EntryAction, String> {
        entry_action(
            self.conn,
            self.dedup,
            imported,
            older_date,
            self.mode,
            heal_missing_doc,
        )
    }

    /// The file of the entry's attachment `number`, where its row has to point.
    /// `None` when the archive has no such file, or when it must be unpacked
    /// first: then the entry is written again.
    fn unpack(
        &mut self,
        number: usize,
        wanted: WantedFile,
    ) -> Result<Option<UnpackedFile>, String> {
        let Attachments {
            archive,
            files,
            unpacked,
        } = &mut *self.attachments;
        let Some(archive) = archive else {
            return Ok(None);
        };
        if files.staging_dir.is_none() {
            return unpack_file(archive, files, &wanted);
        }
        let key = (self.place, number);
        match unpacked.get(&key) {
            None => {
                self.result.wanted.push((key, wanted));
                Ok(None)
            }
            Some(Ok(Some(staged))) => {
                let name = wanted.name(&staged.ext);
                let path = files.adopt(self.conn, &name, staged)?;
                Ok(Some(UnpackedFile {
                    path,
                    ..staged.clone()
                }))
            }
            Some(Ok(None)) => Ok(None),
            Some(Err(e)) => Err(e.clone()),
        }
    }
}

/// The files of an archive on their way into the media folder.
struct Attachments<'a> {
    /// `None` for a folder of text files.
    archive: Option<ZipArchive<std::fs::File>>,
    files: ImportedFiles<'a>,
    /// Those of the current step.
    unpacked: std::collections::HashMap<AttachmentKey, Result<Option<UnpackedFile>, String>>,
}

impl<'a> Attachments<'a> {
    fn new(
        env: ImportEnv<'a>,
        limits: &TransferLimits,
        steps: Option<ImportSteps<'a>>,
        archive: Option<ZipArchive<std::fs::File>>,
    ) -> Self {
        let mut files = ImportedFiles::new(env.media_root, limits);
        files.control = env.control;
        files.staging_dir = steps.map(|steps| steps.staging_dir);
        Self {
            archive,
            files,
            unpacked: std::collections::HashMap::new(),
        }
    }

    /// Unpacks `wanted` into the staging folder, one file for each media id: once
    /// the first one that has the id is written, the others find its row and ask
    /// for none.
    fn unpack_all(
        &mut self,
        wanted: Vec<(AttachmentKey, WantedFile)>,
        control: TransferControl<'_>,
    ) -> Result<(), String> {
        let Some(archive) = &mut self.archive else {
            return Ok(());
        };
        let mut done = std::collections::HashSet::new();
        for (key, wanted) in wanted {
            if done.contains(&wanted.media_id) {
                continue;
            }
            let file = unpack_file(archive, &mut self.files, &wanted);
            // A stop shows as a file that could not be read.
            control.check()?;
            if matches!(file, Ok(Some(_))) {
                done.insert(wanted.media_id);
            }
            self.unpacked.insert(key, file);
        }
        Ok(())
    }
}

/// How an import runs.
#[derive(Clone, Copy)]
struct ImportJob<'a> {
    control: TransferControl<'a>,
    vault: &'a dyn VaultAccess,
    mode: ImportMode,
    steps: Option<ImportSteps<'a>>,
}

impl ImportJob<'_> {
    /// Imports `source`. Once something is committed, an error or a stop returns
    /// what that is, with the error in it: the user has to learn that entries
    /// were added.
    fn run<S: EntrySource>(
        self,
        mut attachments: Attachments<'_>,
        mut source: S,
    ) -> Result<ImportSummary, String> {
        self.control.report(20, "writing");
        let mut done = Committed::default();
        let result = match self.steps {
            None => self.run_at_once(&mut attachments, &mut source, &mut done),
            Some(steps) => self.run_in_steps(steps, &mut attachments, &mut source, &mut done),
        };
        if let Err(e) = result {
            if done.transactions == 0 {
                return Err(e);
            }
            let cancelled = self.control.check().is_err();
            if !cancelled {
                done.result.errors.push(e);
            }
            return Ok(ImportSummary {
                cancelled,
                ..done.into_summary()
            });
        }
        self.control.report(100, "done");
        Ok(done.into_summary())
    }

    fn run_at_once<S: EntrySource>(
        &self,
        attachments: &mut Attachments<'_>,
        source: &mut S,
        done: &mut Committed,
    ) -> Result<(), String> {
        with_vault(self.vault, |conn| {
            let tx = begin(conn)?;
            source.before_import(&tx)?;
            if self.mode == ImportMode::ReplaceAll {
                db::hard_wipe_user_data(&tx).map_err(|e| format!("wipe user data: {e}"))?;
            }
            source.begin(&tx, self.mode, true)?;
            let dedup = self.look_around(&tx, attachments)?;

            let mut result = StepResult::default();
            let mut place = 0;
            while let Some((item, _)) = source.next()? {
                self.control.check()?;
                let mut step = Step {
                    conn: &tx,
                    mode: self.mode,
                    dedup: &dedup,
                    attachments,
                    place,
                    result: &mut result,
                };
                source.write(&mut step, &item)?;
                if place % 10 == 0 {
                    self.report(place + 1, source.total());
                }
                place += 1;
            }
            source.finish(&tx)?;
            self.control.check()?;
            commit(tx)?;
            attachments.files.keep();
            done.add(result);
            Ok(())
        })
    }

    fn run_in_steps<S: EntrySource>(
        &self,
        steps: ImportSteps<'_>,
        attachments: &mut Attachments<'_>,
        source: &mut S,
        done: &mut Committed,
    ) -> Result<(), String> {
        let mut dedup = None;
        let mut entries = 0;
        loop {
            let mut items = Vec::new();
            let mut bytes = 0;
            while items.len() < steps.entries_per_step.max(1) && bytes < MAX_STEP_BYTES {
                self.control.check()?;
                let Some((item, size)) = source.next()? else {
                    break;
                };
                items.push(item);
                bytes += size;
            }
            // The first step also has what is not an entry: it runs in any case.
            if items.is_empty() && done.transactions > 0 {
                break;
            }
            let result = self.run_step(attachments, source, &items, &mut dedup, done)?;
            done.add(result);
            entries += items.len();
            self.report(entries, source.total());
        }
        self.control.check()?;
        with_vault(self.vault, |conn| {
            let tx = begin(conn)?;
            source.finish(&tx)?;
            commit(tx)
        })
    }

    /// Writes and commits `items`. An attachment that is not unpacked yet stops
    /// that: the transaction is rolled back, the files are unpacked while the
    /// vault is free, and the step runs again. So what the vault says of an entry
    /// is asked in the transaction that writes it, and nowhere else.
    ///
    /// It ends, because every round unpacks files that the last one did not have,
    /// and a file that cannot be unpacked is not asked for again.
    fn run_step<S: EntrySource>(
        &self,
        attachments: &mut Attachments<'_>,
        source: &mut S,
        items: &[S::Item],
        dedup: &mut Option<DedupMap>,
        done: &Committed,
    ) -> Result<StepResult, String> {
        let is_first = done.transactions == 0;
        attachments.unpacked.clear();
        loop {
            self.control.check()?;
            attachments.files.undo();
            let result = with_vault(self.vault, |conn| {
                let tx = begin(conn)?;
                if is_first {
                    source.before_import(&tx)?;
                }
                source.begin(&tx, self.mode, is_first)?;
                let dedup = match dedup {
                    Some(dedup) => dedup,
                    None => dedup.insert(self.look_around(&tx, attachments)?),
                };
                let mut result = StepResult::default();
                for (place, item) in items.iter().enumerate() {
                    let mut step = Step {
                        conn: &tx,
                        mode: self.mode,
                        dedup,
                        attachments,
                        place,
                        result: &mut result,
                    };
                    source.write(&mut step, item)?;
                }
                if result.wanted.is_empty() {
                    attachments.files.publish()?;
                    commit(tx)?;
                    attachments.files.keep();
                }
                Ok(result)
            })?;
            if result.wanted.is_empty() {
                return Ok(result);
            }
            attachments.unpack_all(result.wanted, self.control)?;
        }
    }

    /// What is asked of the vault once, before the first entry. An import must
    /// not match an entry with the text of one that it added itself, so the map
    /// is not made again.
    fn look_around(
        &self,
        conn: &rusqlite::Connection,
        attachments: &mut Attachments<'_>,
    ) -> Result<DedupMap, String> {
        if attachments.archive.is_some() {
            attachments.files.find_live(conn)?;
        }
        match self.mode {
            ImportMode::MergeNewer => build_dedup_map(conn),
            ImportMode::ReplaceAll => Ok(DedupMap::new()),
        }
    }

    fn report(&self, entries: usize, total: usize) {
        let percent = 20 + (70 * entries / total.max(1)) as u8;
        self.control.report(percent.min(95), "writing");
    }
}

fn begin(conn: &rusqlite::Connection) -> Result<rusqlite::Transaction<'_>, String> {
    conn.unchecked_transaction()
        .map_err(|e| format!("begin transaction: {e}"))
}

fn commit(tx: rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.commit().map_err(|e| format!("commit: {e}"))
}

// ─── Memlore ZIP importer ───────────────────────────────────────────────────

fn import_memlore_zip(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    job: ImportJob<'_>,
    backup_db_key: Option<&[u8; 32]>,
    src: &str,
) -> Result<ImportSummary, String> {
    let mode = job.mode;
    let mut archive = open_archive(src, limits)?;

    // ── Parse manifest first so we can fail fast on schema mismatch ──────
    let manifest: ImportedManifest = read_json(&mut archive, "manifest.json", limits.manifest)?
        .ok_or("Archive is missing manifest.json")?;
    if manifest.schema_version != SUPPORTED_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported schema_version {}: this build supports version {}",
            manifest.schema_version, SUPPORTED_SCHEMA_VERSION
        ));
    }

    if mode == ImportMode::ReplaceAll {
        if let Some(snapshot) =
            read_json::<db::FullBackupSnapshot>(&mut archive, "full_snapshot.json", limits.member)?
        {
            return import_full_snapshot_zip(env, limits, job.vault, &mut archive, &snapshot);
        }
        // `full_snapshot.json.enc` — the automatic pre-recovery backup format
        // (`write_complete_memlore_backup` with a db_key; see
        // `sync::recovery`). AES-256-GCM encrypted with this device's
        // db_key; a manual export never writes this member. This is a
        // manual escape hatch — the user points Import at their retained
        // recovery backup after a botched recovery — so it must decrypt
        // with the currently unlocked vault's db_key.
        if let Some(snapshot) = read_optional_encrypted_snapshot(
            &mut archive,
            backup_db_key,
            "full_snapshot.json.enc",
            limits.member,
        )? {
            return import_full_snapshot_zip(env, limits, job.vault, &mut archive, &snapshot);
        }
    }

    // ── Parse journals.json + entries.jsonl (both required) ──────────────
    let journals: Vec<ImportedJournal> = read_json(&mut archive, "journals.json", limits.text)?
        .ok_or("Archive is missing journals.json")?;
    // One that is missing or damaged costs only the colours: the entries name
    // their tags.
    open_member(&mut archive, "tags.json", limits.text)?;
    let tags: Vec<ImportedTag> = read_json(&mut archive, "tags.json", limits.text)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut tag_colors = std::collections::HashMap::new();
    for tag in tags {
        tag_colors.entry(tag.name).or_insert(tag.color);
    }
    // A second handle on the archive, so that attachments can be read from the
    // first one while the list of entries is.
    let mut list = open_archive(src, limits)?;
    let mut unnamed_tags = tag_colors.keys().cloned().collect();
    let scan = scan_entries(
        &mut list,
        &mut archive,
        limits,
        mode,
        env.control,
        &mut unnamed_tags,
    )?;
    // Only what is not there yet counts: a backup must come back into the vault
    // that wrote it on a disk that has no room for a second copy.
    let needed = with_vault(job.vault, |conn| {
        let absent = scan.media.iter().filter(|m| {
            // A "replace all" removes the rows.
            let has_row =
                mode == ImportMode::MergeNewer && db::media_exists(conn, &m.id).unwrap_or(false);
            !has_row && !is_file_of_size(&env.media_root.join(stored_name(&m.name)), m.size)
        });
        Ok(absent.map(|m| m.size).fold(0, u64::saturating_add))
    })?;
    check_room(limits, needed)?;

    let source = MemloreEntries {
        lines: EntryLines::open(&mut list, limits)?,
        total: scan.entries,
        journals_by_id: (0..)
            .zip(&journals)
            .map(|(i, j)| (j.id.clone(), i))
            .collect(),
        journals,
        tag_colors,
        unnamed_tags,
        lost_import_dir: env.lost_import_dir,
        journal_ids: std::collections::HashMap::new(),
        default_journal_id: String::new(),
        starter_journal: None,
    };
    job.run(
        Attachments::new(env, limits, job.steps, Some(archive)),
        source,
    )
}

/// The entries of a `.memlore.zip`.
struct MemloreEntries<'z> {
    lines: EntryLines<Capped<zip::read::ZipFile<'z>>>,
    total: usize,
    journals: Vec<ImportedJournal>,
    journals_by_id: std::collections::HashMap<String, usize>,
    tag_colors: std::collections::HashMap<String, Option<String>>,
    /// Those of [`Self::tag_colors`] that no entry of the whole archive names,
    /// from [`scan_entries`]. The others come with an entry that is written, or
    /// not at all: a tag of one that is skipped or refused can be that of an
    /// entry which is locked or invisible here.
    unnamed_tags: std::collections::HashSet<String>,
    lost_import_dir: Option<&'z Path>,
    /// The journal each one of the archive is here, and which entries it takes.
    /// One that is locked or invisible takes new ones only, and none when it is
    /// deleted: those are skipped. No error names such a journal.
    journal_ids: std::collections::HashMap<String, (String, db::JournalTakes)>,
    default_journal_id: String,
    /// The untouched journal of a new vault, from before the import.
    starter_journal: Option<String>,
}

impl MemloreEntries<'_> {
    /// What the archive's journal `archive_id` is here, or `None` when the
    /// archive has no such journal. It is merged at its first use in a
    /// transaction, so that one which was locked, hidden or deleted since the
    /// last step is treated as that.
    fn journal(
        &mut self,
        conn: &rusqlite::Connection,
        mode: ImportMode,
        archive_id: &str,
    ) -> Result<Option<(String, db::JournalTakes)>, String> {
        if let Some(known) = self.journal_ids.get(archive_id) {
            return Ok(Some(known.clone()));
        }
        let Some(index) = self.journals_by_id.get(archive_id) else {
            return Ok(None);
        };
        let merged = merge_journal(conn, mode, &self.journals[*index])?;
        self.journal_ids
            .insert(archive_id.to_string(), merged.clone());
        Ok(Some(merged))
    }
}

fn merge_journal(
    conn: &rusqlite::Connection,
    mode: ImportMode,
    j: &ImportedJournal,
) -> Result<(String, db::JournalTakes), String> {
    let known = db::get_journal(conn, &j.id)
        .map_err(|e| format!("lookup journal {}: {e}", j.id))?
        .is_some();
    // Older builds stored an id that sync refuses as it was.
    let id = if known {
        j.id.clone()
    } else {
        synced_id(&j.id)
    };
    let fields = db::ImportedJournalRow {
        id: &id,
        name: &j.name,
        color: j.color.as_deref(),
        created_at: j.created_at,
        updated_at: archived_stamp(j.updated_at),
        sort_order: j.sort_order,
    };
    let takes = if mode == ImportMode::MergeNewer {
        db::merge_imported_journal(conn, fields)
            .map_err(|e| format!("merge journal {}: {e}", j.id))?
    } else {
        replace_journal(conn, fields)?;
        db::JournalTakes::AllEntries
    };
    Ok((id, takes))
}

impl EntrySource for MemloreEntries<'_> {
    /// The error is that of one line.
    type Item = Result<ImportedEntry, String>;

    fn total(&self) -> usize {
        self.total
    }

    fn next(&mut self) -> Result<Option<(Self::Item, usize)>, String> {
        let line = self.lines.next()?;
        Ok(line.map(|entry| (entry, self.lines.line.len())))
    }

    /// Before the wipe: a journal that had entries was used.
    fn before_import(&mut self, conn: &rusqlite::Connection) -> Result<(), String> {
        self.starter_journal = db::untouched_starter_journal(conn)
            .map_err(|e| format!("find starter journal: {e}"))?;
        Ok(())
    }

    fn begin(
        &mut self,
        conn: &rusqlite::Connection,
        mode: ImportMode,
        is_first: bool,
    ) -> Result<(), String> {
        self.journal_ids.clear();
        if is_first {
            for j in &self.journals {
                let merged = merge_journal(conn, mode, j)?;
                self.journal_ids.insert(j.id.clone(), merged);
            }
        }
        self.default_journal_id = unlocked_journal_id(conn)?;
        Ok(())
    }

    fn write(&mut self, step: &mut Step<'_, '_>, item: &Self::Item) -> Result<(), String> {
        let conn = step.conn;
        let imported_entry = match item {
            Ok(entry) => entry,
            Err(e) => {
                step.result.errors.push(e.clone());
                return Ok(());
            }
        };
        let action = if step.mode == ImportMode::MergeNewer {
            step.action(imported_entry, None, false)?
        } else {
            EntryAction::Insert
        };
        let journal = match action {
            // It must not bring back a journal that was deleted since the last step.
            EntryAction::Skip => None,
            _ => self.journal(conn, step.mode, &imported_entry.journal_id)?,
        };
        let (chosen_id, verb, cover, own_journal_id) = match action {
            EntryAction::Skip => {
                step.result.skipped += 1;
                return Ok(());
            }
            EntryAction::Insert if matches!(journal, Some((_, db::JournalTakes::Nothing))) => {
                step.result.skipped += 1;
                return Ok(());
            }
            EntryAction::Insert => {
                let id = pick_insert_id(conn, &imported_entry.id)?;
                (id, "insert", None, None)
            }
            EntryAction::Overwrite(row) | EntryAction::Revive(row) => {
                (row.id, "update", row.cover_media_id, Some(row.journal_id))
            }
        };

        // Choose an existing journal id — prefer the imported one if we
        // upserted it, otherwise fall back to the default AND record a
        // warning so the user can see the reassignment in the summary. A
        // protected one takes no row that is here already.
        let journal_id = match (&journal, &own_journal_id) {
            (Some((id, db::JournalTakes::AllEntries)), _) | (Some((id, _)), None) => id,
            (Some(_), Some(own)) => {
                let is_live = db::get_journal(conn, own)
                    .map_err(|e| format!("lookup journal: {e}"))?
                    .is_some_and(|journal| !journal.is_deleted);
                if is_live {
                    own
                } else {
                    &self.default_journal_id
                }
            }
            (None, _) => {
                step.result.errors.push(format!(
                    "entry {}: journal {} not in archive — placed in default journal",
                    imported_entry.id, imported_entry.journal_id
                ));
                &self.default_journal_id
            }
        };

        if let Err(e) = write_entry_row(conn, &chosen_id, journal_id, imported_entry) {
            step.result
                .errors
                .push(format!("{verb} entry {}: {e}", imported_entry.id));
            return Ok(());
        }
        step.result.imported += 1;

        // Upsert tags by name so that the id we pick collides with any existing
        // local tag of the same name. (Tag ids are not referenced across the
        // archive — the entry carries tag *names* — so id drift is safe here.)
        for tag_name in &imported_entry.tags {
            let tag_id = match step.result.tag_ids.get(tag_name) {
                Some(id) => id.clone(),
                None => {
                    let color = self.tag_colors.get(tag_name).and_then(Option::as_deref);
                    let id = upsert_tag_by_name(conn, tag_name, color)?;
                    step.result.tag_ids.insert(tag_name.clone(), id.clone());
                    id
                }
            };
            let _ = db::add_tag_to_entry(conn, &chosen_id, &tag_id);
        }

        // Copy media blobs out of the archive. Blobs are plaintext inside
        // the export zip, so we do not re-encrypt — the app's media
        // pipeline stores plaintext media on disk already.
        let mode_missing = |m: &ImportedMedia| m.valid_insertion_mode().is_none();
        let inline_ids = if imported_entry.media.iter().any(mode_missing) {
            inline_media_ids(imported_entry)
        } else {
            None
        };
        for (number, m) in imported_entry.media.iter().enumerate() {
            let is_inline = inline_ids.as_ref().is_none_or(|ids| ids.contains(&m.id));
            if let Err(e) =
                import_archived_media(step, number, &chosen_id, m, is_inline, self.lost_import_dir)
            {
                step.result.errors.push(format!(
                    "media {} for entry {}: {e}",
                    m.id, imported_entry.id
                ));
            }
        }
        keep_cover(conn, &chosen_id, cover)
    }

    fn finish(&mut self, conn: &rusqlite::Connection) -> Result<(), String> {
        for name in &self.unnamed_tags {
            let color = self.tag_colors.get(name).and_then(Option::as_deref);
            upsert_tag_by_name(conn, name, color)?;
        }
        // The archive's journals take the place of the empty one a new vault
        // starts with. Not when the archive holds that same journal, or an entry
        // fell back to it.
        if let Some(starter) = &self.starter_journal {
            let replaced =
                !self.journals.is_empty() && self.journals.iter().all(|j| &j.id != starter);
            if replaced
                && db::starter_journal_is_replaceable(conn, starter)
                    .map_err(|e| format!("check starter journal: {e}"))?
            {
                // No entries, so no media files to unlink.
                db::delete_journal_in_tx(conn, starter)
                    .map_err(|e| format!("remove starter journal: {e}"))?;
            }
        }
        Ok(())
    }
}

fn too_many_entries(limit: usize) -> String {
    format!("The archive holds more than {limit} entries")
}

/// The attachments that a list of entries names and its archive has.
struct EntriesScan {
    entries: usize,
    media: Vec<ArchivedMedia>,
}

struct ArchivedMedia {
    id: String,
    /// In the archive's `media/` folder, and in the media folder.
    name: String,
    size: u64,
}

/// Reads the whole list once before anything is written: a damaged one is
/// refused, too many entries are, and before a "replace all" also one with an
/// entry that cannot be read. Takes the tags that an entry names out of
/// `unnamed_tags`.
fn scan_entries(
    list: &mut ZipArchive<std::fs::File>,
    archive: &mut ZipArchive<std::fs::File>,
    limits: &TransferLimits,
    mode: ImportMode,
    control: TransferControl<'_>,
    unnamed_tags: &mut std::collections::HashSet<String>,
) -> Result<EntriesScan, String> {
    let mut scan = EntriesScan {
        entries: 0,
        media: Vec::new(),
    };
    // Each member once, so that `media` is no longer than the archive.
    let mut seen = std::collections::HashSet::new();
    let mut lines = EntryLines::open(list, limits)?;
    while let Some(line) = lines.next()? {
        control.check()?;
        scan.entries += 1;
        if scan.entries > limits.entries {
            return Err(too_many_entries(limits.entries));
        }
        let entry = match line {
            Ok(entry) => entry,
            Err(e) if mode == ImportMode::ReplaceAll => return Err(e),
            Err(_) => continue,
        };
        for tag in &entry.tags {
            unnamed_tags.remove(tag);
        }
        for m in entry.media {
            let Ok(name) = archived_media_name(&m) else {
                continue;
            };
            let member = format!("media/{name}");
            let is_new = archive
                .index_for_name(&member)
                .is_some_and(|index| seen.insert(index));
            if is_new {
                scan.media.push(ArchivedMedia {
                    size: member_size(archive, &member, limits.member),
                    id: m.id,
                    name,
                });
            }
        }
    }
    Ok(scan)
}

/// The entries of `entries.jsonl`, one line in memory at a time.
struct EntryLines<R> {
    src: std::io::BufReader<R>,
    line: Vec<u8>,
    number: usize,
    cap: u64,
}

impl<'a> EntryLines<Capped<zip::read::ZipFile<'a>>> {
    fn open(
        archive: &'a mut ZipArchive<std::fs::File>,
        limits: &TransferLimits,
    ) -> Result<Self, String> {
        let list = open_member(archive, "entries.jsonl", limits.member)?
            .ok_or("Archive is missing entries.jsonl")?;
        Ok(Self {
            src: std::io::BufReader::new(list),
            line: Vec::new(),
            number: 0,
            cap: limits.text,
        })
    }
}

impl<R: Read> EntryLines<R> {
    /// `None` at the end. The outer error is the list's, the inner one only that
    /// of this line, which it names by its number.
    fn next(&mut self) -> Result<Option<Result<ImportedEntry, String>>, String> {
        let damaged = |e: std::io::Error| format!("Failed to read entries.jsonl: {e}");
        loop {
            self.line.clear();
            let read = (&mut self.src)
                .take(self.cap.saturating_add(1))
                .read_until(b'\n', &mut self.line)
                .map_err(damaged)?;
            if read == 0 {
                return Ok(None);
            }
            self.number += 1;
            if read as u64 > self.cap && !self.line.ends_with(b"\n") {
                self.src.skip_until(b'\n').map_err(damaged)?;
                return Ok(Some(Err(format!(
                    "entries.jsonl line {} is larger than {}",
                    self.number,
                    megabytes(self.cap)
                ))));
            }
            let line = self.line.trim_ascii();
            if line.is_empty() {
                continue;
            }
            let entry = serde_json::from_slice::<ImportedEntry>(line)
                .map(|mut entry| {
                    entry.updated_at = archived_stamp(entry.updated_at);
                    entry
                })
                // Not serde's own text, which quotes the entry.
                .map_err(|e| {
                    format!(
                        "entries.jsonl line {} is not a valid entry (column {})",
                        self.number,
                        e.column()
                    )
                });
            return Ok(Some(entry));
        }
    }
}

/// The import dialog has its own text for it (`ImportModal.tsx`).
const IMPORT_RECOVERY_OPEN: &str = "IMPORT_RECOVERY_OPEN";

fn import_full_snapshot_zip(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    vault: &dyn VaultAccess,
    archive: &mut ZipArchive<std::fs::File>,
    snapshot: &db::FullBackupSnapshot,
) -> Result<ImportSummary, String> {
    env.control.report(20, "writing");
    let summary = with_vault(vault, |conn| {
        // Resumed afterwards, it would push the restored vault to the cloud, or
        // put another one in its place.
        if db::has_active_sync_recovery_job(conn).map_err(|e| e.to_string())? {
            return Err(IMPORT_RECOVERY_OPEN.to_string());
        }
        restore_snapshot(env, limits, conn, archive, snapshot)
    })?;
    env.control.report(100, "done");
    Ok(summary)
}

fn restore_snapshot(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    conn: &rusqlite::Connection,
    archive: &mut ZipArchive<std::fs::File>,
    snapshot: &db::FullBackupSnapshot,
) -> Result<ImportSummary, String> {
    let media_root = env.media_root;
    // Before the transaction, so that a failed one is rolled back first.
    let mut files = ImportedFiles::new(media_root, limits);
    let tx = begin(conn)?;

    db::restore_full_snapshot(&tx, snapshot).map_err(|e| format!("restore snapshot: {e}"))?;

    let media_refs = db::list_backup_media_files(&tx).map_err(|e| format!("list media: {e}"))?;
    // The rows still have the paths of the machine that wrote the backup, or
    // any path at all in a crafted one: none is kept unless it is ours. Done for
    // every row before the first copy, which must not take such a file.
    let mut kept_files = Vec::with_capacity(media_refs.len());
    for m in &media_refs {
        // The file from before the restore: at the path in the backup, or named
        // after the row when the temp-folder rescue moved it since.
        let named_after_row = media_root.join(stored_name(&restored_media_name(m)));
        kept_files.push(
            [PathBuf::from(&m.storage_path), named_after_row]
                .into_iter()
                .find(|path| files.claim_existing(path)),
        );
        db::set_restored_media_storage_path(&tx, &m.id, "")
            .map_err(|e| format!("reset media storage path: {e}"))?;
        let thumbnail = db::get_media(&tx, &m.id)
            .map_err(|e| format!("lookup media: {e}"))?
            .and_then(|row| row.thumbnail_path);
        if let Some(thumbnail) = thumbnail.as_deref().map(Path::new) {
            // A video without one gets a new one; with a dead path it does not.
            if !files.claim_existing(thumbnail) {
                db::update_media_thumbnail_path(&tx, &m.id, None)
                    .map_err(|e| format!("reset media thumbnail path: {e}"))?;
            }
        }
    }
    // Nothing but the uncommitted transaction has changed so far.
    let mut sizes = Vec::with_capacity(media_refs.len());
    for (m, kept) in media_refs.iter().zip(&kept_files) {
        let member = format!("media/{}", restored_media_name(m));
        let size = member_size(archive, &member, limits.member);
        let is_here = kept
            .as_ref()
            .is_some_and(|kept| is_file_of_size(kept, size));
        sizes.push(if is_here { 0 } else { size });
    }
    check_room(limits, sizes.into_iter().fold(0, u64::saturating_add))?;
    let mut errors = Vec::new();
    for (m, kept) in media_refs.iter().zip(&kept_files) {
        if let Err(e) = copy_restored_media_from_zip(archive, &mut files, &tx, m, kept.as_deref()) {
            errors.push(format!("media {}: {e}", m.id));
        }
    }
    db::requeue_restored_media(&tx).map_err(|e| format!("reset media upload state: {e}"))?;

    let imported = db::list_all_entries(&tx)
        .map_err(|e| format!("count restored entries: {e}"))?
        .len() as u64;
    commit(tx)?;
    files.keep();

    Ok(ImportSummary {
        imported,
        skipped_duplicates: 0,
        errors,
        sync_off: true,
        ..ImportSummary::default()
    })
}

/// The JSON member `name`, or `None` when there is none.
fn read_json<T: serde::de::DeserializeOwned>(
    archive: &mut ZipArchive<std::fs::File>,
    name: &str,
    cap: u64,
) -> Result<Option<T>, String> {
    let Some(text) = read_text_member(archive, name, name, cap)? else {
        return Ok(None);
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| invalid_json(name, &e))
}

/// Without serde's own text, which quotes what it could not read: a piece of
/// someone's journal.
fn invalid_json(name: &str, e: &serde_json::Error) -> String {
    format!(
        "{name} is not valid JSON (line {}, column {})",
        e.line(),
        e.column()
    )
}

/// Like [`read_json`], but for a member written by
/// `write_complete_memlore_backup` with a db_key — raw AES-256-GCM
/// ciphertext (`utils::encryption::encrypt_data`'s output), not UTF-8 JSON.
/// Decryption happens entirely before any DB write is attempted by the
/// caller, so a wrong-key failure here never leaves a partial restore.
///
/// Takes an already-resolved `db_key` rather than `&EncryptionKeyState`: the
/// caller (`import_memlore_zip`, called from inside `EncryptionKeyState::
/// with_key`'s closure) cannot call `with_db_key` itself here — that mutex
/// is not reentrant and doing so would self-deadlock.
fn read_optional_encrypted_snapshot(
    archive: &mut ZipArchive<std::fs::File>,
    db_key: Option<&[u8; 32]>,
    name: &str,
    cap: u64,
) -> Result<Option<db::FullBackupSnapshot>, String> {
    let mut ciphertext = Vec::new();
    match open_member(archive, name, cap)? {
        Some(mut member) => member
            .read_to_end(&mut ciphertext)
            .map_err(|e| format!("Failed to read {name}: {e}"))?,
        None => return Ok(None),
    };

    let db_key = db_key.ok_or_else(|| format!("db_key unavailable to decrypt {name}"))?;
    let plaintext = crate::utils::encryption::decrypt_data(db_key, &ciphertext).map_err(|_| {
        format!("{name} could not be decrypted — this backup was encrypted with a different key")
    })?;
    let value = serde_json::from_slice(&plaintext).map_err(|e| invalid_json(name, &e))?;
    Ok(Some(value))
}

fn fallback_journal_id(conn: &rusqlite::Connection) -> Result<String, String> {
    let js = db::list_journals(conn, None).map_err(|e| e.to_string())?;
    js.into_iter()
        .next()
        .map(|j| j.id)
        .ok_or_else(|| "No journals exist — import has nowhere to write".to_string())
}

/// The default journal of every import but Apple Journal's: the first visible,
/// unlocked one. When every visible journal is locked, the first of those, as
/// before: the entry has to go somewhere, and there it is at least not shown.
fn unlocked_journal_id(conn: &rusqlite::Connection) -> Result<String, String> {
    let unlocked = db::list_journals(conn, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|j| !j.is_locked);
    match unlocked {
        Some(journal) => Ok(journal.id),
        None => fallback_journal_id(conn),
    }
}

/// The journal for the entries of a Day One, Journey or text import: the one the
/// user picked, else [`unlocked_journal_id`]. Apple Journal keeps the choice of
/// [`resolve_import_journal_id`].
fn picked_or_unlocked_journal_id(
    conn: &rusqlite::Connection,
    requested: Option<&str>,
) -> Result<String, String> {
    match requested {
        None => unlocked_journal_id(conn),
        Some(_) => resolve_import_journal_id(conn, requested),
    }
}

/// "Replace all" takes the archive's journal as it is. Only one this import
/// created is published.
fn replace_journal(
    conn: &rusqlite::Connection,
    j: db::ImportedJournalRow<'_>,
) -> Result<(), String> {
    let is_new = db::get_journal(conn, j.id)
        .map_err(|e| format!("lookup journal {}: {e}", j.id))?
        .is_none();
    db::upsert_journal(
        conn,
        j.id,
        j.name,
        j.color,
        j.created_at,
        j.updated_at,
        j.sort_order,
    )
    .map_err(|e| format!("upsert journal {}: {e}", j.id))?;
    if is_new {
        db::mark_journal_pending(conn, j.id)
            .map_err(|e| format!("queue journal {} for sync: {e}", j.id))?;
    }
    Ok(())
}

/// When `requested` is `Some`, the journal must exist and be a visible import
/// target (not soft-deleted, not invisible). `None` uses the first journal by
/// sort order (existing fallback — already filtered the same way).
fn resolve_import_journal_id(
    conn: &rusqlite::Connection,
    requested: Option<&str>,
) -> Result<String, String> {
    match requested {
        None => fallback_journal_id(conn),
        Some(id) => {
            let journal = db::get_journal(conn, id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Journal not found: {id}"))?;
            if journal.is_deleted || journal.is_invisible {
                return Err(format!("Journal not found: {id}"));
            }
            Ok(journal.id)
        }
    }
}

/// Encode paragraphs as a TipTap `XmlFragment("default")` Yjs blob (STANDARD b64).
fn encode_import_yjs(
    paragraphs: &[String],
    inline_media: &[(&str, &str)],
) -> Result<(Option<String>, String, String), String> {
    let refs: Vec<&str> = paragraphs.iter().map(String::as_str).collect();
    let (bytes, content_text, preview_text) = crate::yjs_doc::build_entry_yjs(&refs, inline_media);
    if bytes.len() > memlore_core::outbox::MAX_YJS_DOC_BYTES {
        return Err(format!(
            "Yjs document exceeds {} bytes",
            memlore_core::outbox::MAX_YJS_DOC_BYTES
        ));
    }
    Ok((Some(B64.encode(bytes)), content_text, preview_text))
}

/// Markdown body → Yjs blob. Day One and `.md` files store Markdown, so the
/// syntax must become real nodes instead of literal text.
fn encode_import_markdown(
    markdown: &str,
    media_by_moment: &std::collections::HashMap<String, String>,
) -> Result<(Option<String>, String, String), String> {
    let (bytes, content_text, preview_text) =
        crate::import_markdown::build_entry_yjs_from_markdown(markdown, |dest| {
            resolve_import_image(dest, media_by_moment)
        });
    if bytes.len() > memlore_core::outbox::MAX_YJS_DOC_BYTES {
        return Err(format!(
            "Yjs document exceeds {} bytes",
            memlore_core::outbox::MAX_YJS_DOC_BYTES
        ));
    }
    Ok((Some(B64.encode(bytes)), content_text, preview_text))
}

/// Map a Markdown image destination onto imported media.
///
/// `dayone-moment://ID` resolves through the entry's own photos. Everything
/// else is dropped on purpose: a remote URL kept as an `<img src>` would make
/// the editor fetch a third party the moment the entry opens — an
/// import-authored tracking pixel in an app that must work fully offline.
///
/// TODO(later): the `/video/`, `/audio/` and `/pdfAttachment/` moment variants
/// resolve to nothing and are dropped — see `docs/LATER.md`.
fn resolve_import_image(
    dest: &str,
    media_by_moment: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let rest = dest.strip_prefix("dayone-moment:")?;
    let identifier = rest.trim_start_matches('/').rsplit('/').next()?;
    media_by_moment
        .get(&identifier.to_ascii_uppercase())
        .cloned()
}

/// Stable media id for a Day One photo so a re-import keeps the inline
/// `data-media-id` references pointing at the rows the first import created.
///
/// Scoped to the entry: media is read by id alone, so an id derived only from
/// the import file's own fields would let a crafted export attach itself to an
/// existing media row.
fn dayone_media_id(entry_uuid: &str, photo: &DayOnePhoto) -> String {
    let key = format!(
        "dayone:{}:{}:{}",
        entry_uuid,
        photo.identifier.as_deref().unwrap_or(""),
        photo.md5.as_deref().unwrap_or("")
    );
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, key.as_bytes()).to_string()
}

/// Where a Day One zip has the file of `photo`.
fn dayone_member(photo: &DayOnePhoto) -> Option<String> {
    let ext = photo.photo_type.as_deref().unwrap_or("jpeg");
    Some(format!("photos/{}.{ext}", photo.md5.as_deref()?))
}

/// Stable media id for a Journey photo, scoped to the id the entry is
/// actually stored under, so the same export imported on
/// two devices yields the same inline `data-media-id`s while a copy inserted
/// under a fresh id never reuses the original's media rows.
fn journey_media_id(chosen_entry_id: &str, photo_filename: &str) -> String {
    let key = format!("journey:{chosen_entry_id}:{photo_filename}");
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, key.as_bytes()).to_string()
}

/// Where a Journey zip has the file `photo_filename`: in `photos/`, else at its
/// root.
fn journey_member(archive: &ZipArchive<std::fs::File>, photo_filename: &str) -> String {
    let in_photos = format!("photos/{photo_filename}");
    match archive.index_for_name(&in_photos) {
        Some(_) => in_photos,
        None => photo_filename.to_string(),
    }
}

/// The JSON member `name` of a Journey zip, which holds one entry. An error calls
/// it `shown`.
fn read_journey_entry(
    archive: &mut ZipArchive<std::fs::File>,
    name: &str,
    shown: &str,
    limits: &TransferLimits,
) -> Result<JourneyEntry, String> {
    let text = read_text_member(archive, name, shown, limits.text)?
        .ok_or_else(|| format!("{shown} is missing"))?;
    serde_json::from_str(&text).map_err(|e| invalid_json(shown, &e))
}

/// Namespace of the ids that [`synced_id`] makes. Frozen: another value would
/// add every such entry a second time when its archive is imported again.
const IMPORT_ID_NAMESPACE: uuid::Uuid = uuid::uuid!("6f1b1c0e-5d0a-4c43-9a5e-2b7d3f8e9a41");

/// The id under which a row or journal with the archive's id `archive_id` is
/// stored. Peers refuse one that fails [`db::is_safe_id`], so it gets another,
/// the same at every import of the archive. An empty id identifies nothing.
fn synced_id(archive_id: &str) -> String {
    if archive_id.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else if db::is_safe_id(archive_id) {
        archive_id.to_string()
    } else {
        uuid::Uuid::new_v5(&IMPORT_ID_NAMESPACE, archive_id.as_bytes()).to_string()
    }
}

/// The id of a new row for the archive's entry `preferred`: its [`synced_id`],
/// or a random one when another entry of the archive already took that.
fn pick_insert_id(conn: &rusqlite::Connection, preferred: &str) -> Result<String, String> {
    let id = synced_id(preferred);
    if db::entry_exists(conn, &id).map_err(|e| e.to_string())? {
        return Ok(uuid::Uuid::new_v4().to_string());
    }
    Ok(id)
}

/// Gives a row that took a copy its own `cover` back: a photo added to an entry
/// replaces a video as its cover.
fn keep_cover(
    conn: &rusqlite::Connection,
    entry_id: &str,
    cover: Option<String>,
) -> Result<(), String> {
    match cover {
        Some(cover) => db::set_entry_cover(conn, entry_id, &cover)
            .map_err(|e| format!("keep the cover of entry {entry_id}: {e}")),
        None => Ok(()),
    }
}

fn upsert_tag_by_name(
    conn: &rusqlite::Connection,
    name: &str,
    color: Option<&str>,
) -> Result<String, String> {
    db::upsert_tag_by_name(conn, name, color).map_err(|e| format!("upsert tag: {e}"))
}

/// Whether `path` is spelled exactly as `<dir>/<name>`. `Path` compares
/// `<dir>/./<name>` as equal; the database compares text.
fn is_plain_child(dir: &Path, path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| dir.join(name).as_os_str() == path.as_os_str())
}

/// The key two paths share when a disk that ignores case (macOS, Windows)
/// treats them as one file.
fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Every local file a media row points at, original or thumbnail, as
/// [`path_key`]s.
pub fn live_media_files(conn: &rusqlite::Connection) -> Result<LiveMediaFiles, rusqlite::Error> {
    let mut live = std::collections::HashSet::new();
    for row in db::list_media_local_paths(conn)? {
        let thumbnail = db::get_media(conn, &row.id)?.and_then(|m| m.thumbnail_path);
        for path in std::iter::once(row.storage_path).chain(thumbnail) {
            live.insert(path_key(Path::new(&path)));
        }
    }
    Ok(LiveMediaFiles(live))
}

pub struct LiveMediaFiles(std::collections::HashSet<String>);

impl LiveMediaFiles {
    pub fn contains(&self, path: &Path) -> bool {
        self.0.contains(&path_key(path))
    }
}

/// Whether `conn` is a vault, not the empty in-memory placeholder that
/// `AppState` holds before the first unlock and during onboarding, for which
/// "no row needs this file" is true of every file.
///
/// A vault that was locked meanwhile still counts: locking only drops the key.
/// Asking `EncryptionKeyState` here would deadlock, since its lock comes before
/// the DB lock (`with_key`).
pub fn is_vault_on_disk(conn: &rusqlite::Connection) -> bool {
    conn.path().is_some_and(|path| !path.is_empty())
}

/// The name of `name` in the media folder. On Windows a name from another OS can
/// be one Windows forbids (`<id>.pdf?`): the file gets the name a downloaded one
/// would get.
fn stored_name(name: &str) -> String {
    if cfg!(windows) {
        crate::ops::media::windows_cache_filename(name)
    } else {
        name.to_owned()
    }
}

/// Stores imported attachments in the media folder, next to live ones and
/// under names that come from the archive. Two rules hold for any archive: a
/// file that is already there is never written to or replaced, not even when
/// the import then fails, and no two rows get the same file.
///
/// The files it created are deleted again unless [`Self::keep`] is called, once
/// the rows are committed.
struct ImportedFiles<'a> {
    media_root: &'a Path,
    live: LiveMediaFiles,
    /// Its `room` goes down with each file.
    limits: TransferLimits,
    control: TransferControl<'a>,
    /// Where files are unpacked first when the import runs in steps.
    staging_dir: Option<&'a Path>,
    /// What [`Self::staging_dir`] got, with its size.
    staged: Vec<(PathBuf, u64)>,
    /// From where to where [`Self::publish`] moves a file.
    moves: Vec<(PathBuf, PathBuf)>,
    /// Reserved since the last [`Self::keep`].
    claims: Vec<String>,
    /// Created in the media folder since the last [`Self::keep`].
    created: Vec<PathBuf>,
}

impl<'a> ImportedFiles<'a> {
    /// Knows of no live file yet: see [`Self::find_live`].
    fn new(media_root: &'a Path, limits: &TransferLimits) -> Self {
        Self {
            media_root,
            live: LiveMediaFiles(Default::default()),
            limits: *limits,
            control: TransferControl::default(),
            staging_dir: None,
            staged: Vec::new(),
            moves: Vec::new(),
            claims: Vec::new(),
            created: Vec::new(),
        }
    }

    /// `conn` is the import's transaction, after a "replace all" wipe.
    fn find_live(&mut self, conn: &rusqlite::Connection) -> Result<(), String> {
        self.live = live_media_files(conn).map_err(|e| format!("list media files: {e}"))?;
        Ok(())
    }

    /// Reserve `path` for one row. `false` when another row has it, or when its
    /// name could be another spelling of a file name we would not recognise
    /// (Unicode forms, Windows short names and trailing dots) or is hidden (the
    /// app's own files).
    fn claim(&mut self, path: &Path) -> bool {
        let plain_name = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            !n.starts_with('.')
                && !n.ends_with('.')
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        });
        if !plain_name || !is_plain_child(self.media_root, path) {
            return false;
        }
        let key = path_key(path);
        let is_new = self.live.0.insert(key.clone());
        if is_new {
            self.claims.push(key);
        }
        is_new
    }

    /// [`Self::claim`] a file that is already there. A link does not count.
    fn claim_existing(&mut self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) && self.claim(path)
    }

    /// A name for a file whose own is taken.
    fn fresh_path(&self, name: &str) -> PathBuf {
        self.media_root
            .join(format!("{}-{name}", uuid::Uuid::new_v4()))
    }

    /// Write `src` to `<media_root>/<name>` (see [`stored_name`]) and return where
    /// it went: a fresh `<uuid>-<name>` when that name is taken. `create_new` lets the file
    /// system decide what is taken, in one step, so nothing can appear in
    /// between. A failed write leaves no file.
    ///
    /// When the taken name is a file with the same bytes and no row, that file is
    /// used instead of a second copy: a repeated "replace all" with the same
    /// archive finds the files of the last one. A full restore looks for the
    /// vault's own files before it gets here (`copy_restored_media_from_zip`).
    ///
    /// The sizes that [`check_room`] is asked about are those the archive
    /// declares, so what is written is counted here too.
    ///
    /// With a staging folder the file goes there, under a name of its own, and
    /// [`Self::adopt`] makes these choices later.
    fn store(&mut self, name: &str, src: &mut impl std::io::Read) -> std::io::Result<PathBuf> {
        if let Some(staging_dir) = self.staging_dir {
            let dest = staging_dir.join(uuid::Uuid::new_v4().to_string());
            let out = std::fs::File::create_new(&dest)?;
            let written = self.fill(&dest, out, src)?;
            self.staged.push((dest.clone(), written));
            self.take_room(written);
            return Ok(dest);
        }
        let name = stored_name(name);
        let wanted = self.media_root.join(&name);
        let fresh = self.fresh_path(&name);
        let claimed = self.claim(&wanted);
        let created = if claimed {
            std::fs::File::create_new(&wanted)
        } else {
            Err(std::io::ErrorKind::AlreadyExists.into())
        };
        let (dest, out) = match created {
            Ok(out) => (wanted.clone(), out),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                (fresh.clone(), std::fs::File::create_new(&fresh)?)
            }
            Err(e) => return Err(e),
        };
        let written = self.fill(&dest, out, src)?;
        if claimed && dest == fresh && same_content(&wanted, &fresh).unwrap_or(false) {
            let _ = std::fs::remove_file(&fresh);
            return Ok(wanted);
        }
        self.created.push(dest.clone());
        self.take_room(written);
        Ok(dest)
    }

    /// Writes `src` into the new file `dest`, or deletes it.
    fn fill(
        &self,
        dest: &Path,
        mut out: std::fs::File,
        src: &mut impl std::io::Read,
    ) -> std::io::Result<u64> {
        let room = self.limits.room.unwrap_or(u64::MAX);
        let src = Capped::new(src, room, "not enough free disk space");
        let written = std::io::copy(&mut self.control.stoppable(src), &mut out);
        drop(out);
        if written.is_err() {
            let _ = std::fs::remove_file(dest);
        }
        written
    }

    fn take_room(&mut self, bytes: u64) {
        self.limits.room = self.limits.room.map(|room| room.saturating_sub(bytes));
    }

    /// Where the file `staged` belongs in the media folder, by the rules of
    /// [`Self::store`]. [`Self::publish`] moves it there.
    fn adopt(
        &mut self,
        conn: &rusqlite::Connection,
        name: &str,
        staged: &UnpackedFile,
    ) -> Result<PathBuf, String> {
        let name = stored_name(name);
        let wanted = self.media_root.join(&name);
        if staged.twin.as_deref() == Some(wanted.as_path()) {
            // A row can have got it since the live files were listed.
            let is_live = db::media_path_is_referenced(conn, &wanted.to_string_lossy())
                .map_err(|e| format!("lookup file: {e}"))?;
            if !is_live && self.claim_existing(&wanted) {
                return Ok(wanted);
            }
        }
        let is_free = self.claim(&wanted) && std::fs::symlink_metadata(&wanted).is_err();
        let dest = if is_free {
            wanted
        } else {
            self.fresh_path(&name)
        };
        self.moves.push((staged.path.clone(), dest.clone()));
        Ok(dest)
    }

    /// Moves the adopted files into the media folder: the last thing before the
    /// commit, because an app that is killed in between leaves them there.
    fn publish(&mut self) -> Result<(), String> {
        for (staged, dest) in std::mem::take(&mut self.moves) {
            // A move replaces what is there, so the name is taken first: then
            // that is this empty file.
            std::fs::File::create_new(&dest).map_err(|e| format!("store a file: {e}"))?;
            self.created.push(dest.clone());
            std::fs::rename(&staged, &dest).map_err(|e| format!("store a file: {e}"))?;
        }
        Ok(())
    }

    /// The rows are committed: their files stay.
    fn keep(&mut self) {
        self.moves.clear();
        self.claims.clear();
        self.created.clear();
        self.clear_staging();
    }

    /// The rows are not committed: deletes what was created for them.
    fn undo(&mut self) {
        self.moves.clear();
        for key in self.claims.drain(..) {
            self.live.0.remove(&key);
        }
        for path in self.created.drain(..) {
            if let Err(e) = std::fs::remove_file(path) {
                log::warn!("import: a file of a failed import was not deleted: {e}");
            }
        }
    }

    fn clear_staging(&mut self) {
        for (path, size) in std::mem::take(&mut self.staged) {
            // One that was moved is gone.
            if std::fs::remove_file(path).is_ok() {
                self.limits.room = self.limits.room.map(|room| room.saturating_add(size));
            }
        }
    }
}

impl Drop for ImportedFiles<'_> {
    fn drop(&mut self) {
        self.undo();
        self.clear_staging();
    }
}

/// A file of an archive that a media row is to get.
struct WantedFile {
    member: String,
    media_id: String,
    ext: String,
    /// The MIME type of a photo that goes through the user's compression.
    photo: Option<(String, crate::utils::image_compression::CompressionMode)>,
    sha256: Option<String>,
    /// Whether a file that does not match `sha256` is refused.
    must_match: bool,
    /// Whether to look for the length of a voice memo.
    read_duration: bool,
}

impl WantedFile {
    fn name(&self, ext: &str) -> String {
        format!("{}.{ext}", self.media_id)
    }
}

/// A file as [`unpack_file`] wrote it.
#[derive(Clone)]
struct UnpackedFile {
    path: PathBuf,
    /// Compression can change both.
    ext: String,
    mime: Option<String>,
    size: Option<i64>,
    duration_seconds: Option<f64>,
    /// For a staged one: the file of the media folder that has its name and its
    /// bytes. An import that was killed before its commit left it there.
    twin: Option<PathBuf>,
}

/// Writes the file `wanted` with [`ImportedFiles::store`]. `None` when the
/// archive does not have it (the blob was missing from the export: we skip
/// rather than abort).
///
/// Compression is opportunistic (`compress_image`, never the aborting
/// `compress_to_fit`): imports keep the original when it cannot be shrunk
/// rather than dropping the file. It needs the whole file in memory, so one over
/// [`TransferLimits::photo_in_memory`] is stored as it is. A PNG re-encoded to
/// JPEG changes both the stored extension and MIME, so both are re-derived from
/// the outcome — inline references use `media_id`, which never changes.
fn unpack_file(
    archive: &mut ZipArchive<std::fs::File>,
    files: &mut ImportedFiles<'_>,
    wanted: &WantedFile,
) -> Result<Option<UnpackedFile>, String> {
    let cap = files.limits.member;
    let mut ext = wanted.ext.clone();
    let mut mime = None;
    let path = if let Some((photo_mime, compression)) = &wanted.photo {
        let Some(mut blob) = open_member_as(archive, &wanted.member, "the photo", cap)? else {
            return Ok(absent_from_archive(wanted));
        };
        let store = if blob.left() > files.limits.photo_in_memory {
            files.store(&wanted.name(&ext), &mut blob)
        } else {
            let mut bytes = Vec::new();
            files
                .control
                .stoppable(blob)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("read the photo: {e}"))?;
            let (bytes, new_mime, new_ext) = crate::utils::image_compression::compress_image(
                &bytes,
                photo_mime,
                &ext,
                *compression,
            );
            // Re-encoding can change the extension (PNG → JPEG); re-validate the
            // name we are actually about to write.
            if !is_safe_component(&new_ext) || !is_safe_component(&wanted.name(&new_ext)) {
                return Err("unsafe media id or file name".to_string());
            }
            ext = new_ext;
            mime = Some(new_mime);
            files.store(&wanted.name(&ext), &mut bytes.as_slice())
        };
        store.map_err(|e| format!("write the photo: {e}"))?
    } else {
        if archive.index_for_name(&wanted.member).is_none() {
            return Ok(absent_from_archive(wanted));
        }
        if let Some(expected) = &wanted.sha256 {
            check_sha256(archive, files, wanted, expected)?;
        }
        let here = files.media_root.join(stored_name(&wanted.name(&ext)));
        if files.staging_dir.is_none()
            && files.claim_existing(&here)
            && is_copy_of_member(archive, &wanted.member, cap, &here)?
        {
            here
        } else {
            let mut blob = open_member_as(archive, &wanted.member, "the file", cap)?
                .ok_or("the file is absent from the archive")?;
            files
                .store(&wanted.name(&ext), &mut blob)
                .map_err(|e| format!("copy the file: {e}"))?
        }
    };
    let twin = files
        .staging_dir
        .map(|_| files.media_root.join(stored_name(&wanted.name(&ext))))
        .filter(|here| same_content(here, &path).unwrap_or(false));
    Ok(Some(UnpackedFile {
        size: std::fs::metadata(&path).map(|meta| meta.len() as i64).ok(),
        duration_seconds: wanted
            .read_duration
            .then(|| wav_duration_seconds(&path))
            .flatten(),
        path,
        ext,
        mime,
        twin,
    }))
}

fn absent_from_archive(wanted: &WantedFile) -> Option<UnpackedFile> {
    log::warn!(
        "import: the file of media {} is absent from the archive",
        wanted.media_id
    );
    None
}

fn check_sha256(
    archive: &mut ZipArchive<std::fs::File>,
    files: &ImportedFiles<'_>,
    wanted: &WantedFile,
    expected: &str,
) -> Result<(), String> {
    let mut hasher = Sha256::new();
    let blob = open_member_as(archive, &wanted.member, "the file", files.limits.member)?
        .ok_or("the file is absent from the archive")?;
    std::io::copy(&mut files.control.stoppable(blob), &mut hasher)
        .map_err(|e| format!("read the file: {e}"))?;
    let actual = hex::encode(hasher.finalize());
    if actual == expected {
        return Ok(());
    }
    if wanted.must_match {
        return Err(format!(
            "media {} is damaged in the archive",
            wanted.media_id
        ));
    }
    log::warn!(
        "import: media {} sha256 mismatch (expected {}, got {}) — keeping file anyway",
        wanted.media_id,
        expected,
        actual
    );
    Ok(())
}

/// Whether `path` is a regular file of `size` bytes.
fn is_file_of_size(path: &Path, size: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == size)
}

/// Whether the file `path` has the bytes of the member `name`. Asked before
/// anything is written: the disk may have no room for a second copy.
fn is_copy_of_member(
    archive: &mut ZipArchive<std::fs::File>,
    name: &str,
    cap: u64,
    path: &Path,
) -> Result<bool, String> {
    let Some(mut member) = open_member_as(archive, name, "the file", cap)? else {
        return Ok(false);
    };
    Ok(is_file_of_size(path, member.left())
        && std::fs::File::open(path)
            .and_then(|file| same_bytes(file, &mut member))
            .unwrap_or(false))
}

/// Whether two regular files have the same bytes.
fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (meta_a, meta_b) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
    if !meta_a.is_file() || !meta_b.is_file() || meta_a.len() != meta_b.len() {
        return Ok(false);
    }
    same_bytes(std::fs::File::open(a)?, std::fs::File::open(b)?)
}

fn same_bytes(a: impl std::io::Read, b: impl std::io::Read) -> std::io::Result<bool> {
    use std::io::BufRead as _;
    let mut a = std::io::BufReader::with_capacity(64 * 1024, a);
    let mut b = std::io::BufReader::with_capacity(64 * 1024, b);
    loop {
        let (left, right) = (a.fill_buf()?, b.fill_buf()?);
        let n = left.len().min(right.len());
        if n == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..n] != right[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

/// Write an imported entry to the row `id` and queue it for sync. What is there
/// decides the stamp:
///
/// - nothing: the archive's;
/// - a live row: above the row's, so that peers which hold it take the copy;
/// - a trashed or deleted row: as [`db::restore_entry`] does, to beat the
///   tombstone peers may hold.
///
/// What an archive does not carry (creation date, cover, language, whether the
/// user set the date) stays as the row has it, and so do the details that a
/// [`partial`](ImportedEntry::partial) entry lacks. A trashed or deleted row
/// comes back as it is when [`keeps_own_body`] says so. On `Err` nothing was
/// written.
///
/// Phase 3: all fields are stored as plaintext — no encryption applied.
fn write_entry_row(
    conn: &rusqlite::Connection,
    id: &str,
    journal_id: &str,
    e: &ImportedEntry,
) -> Result<(), String> {
    let row = db::get_entry(conn, id).map_err(|e| format!("lookup entry: {e}"))?;
    let updated_at = match &row {
        None => e.updated_at,
        Some(row) if row.is_deleted => now_unix().max(row.updated_at.saturating_add(2)),
        Some(row) => e.updated_at.max(row.updated_at.saturating_add(1)),
    };

    let yjs_doc = match e.yjs_doc_b64.as_deref() {
        None => None,
        Some(s) => Some(
            B64.decode(s)
                .map_err(|e| format!("decode yjs_doc_b64: {e}"))?,
        ),
    };
    // Before any write: a body that cannot be written leaves the row as it is.
    if let Some(doc) = yjs_doc.as_deref().filter(|doc| !doc.is_empty()) {
        within_doc_cap(doc)?;
        check_entry_body(doc)?;
    }
    let stored = db::get_entry_content(conn, id)
        .map_err(|e| format!("lookup document: {e}"))?
        .filter(|doc| !doc.is_empty());
    if let Some(row) = row.as_ref().filter(|row| row.is_deleted) {
        if keeps_own_body(row, stored.as_deref(), yjs_doc.as_deref(), e)? {
            let own_journal = db::get_journal(conn, &row.journal_id)
                .map_err(|e| format!("lookup journal: {e}"))?
                .filter(|journal| !journal.is_deleted);
            let journal_id = own_journal.as_ref().map_or(journal_id, |j| &j.id);
            db::revive_entry(conn, id, journal_id, updated_at)
                .map_err(|e| format!("revive entry: {e}"))?;
            return queue_entry(conn, id);
        }
    }
    let yjs_doc = match stored {
        Some(stored) => Some(body_on_stored_lineage(&stored, yjs_doc.as_deref(), e)?),
        None => yjs_doc,
    };

    // The row whose details fill in for those `e` lacks. A place or a weather is
    // taken as a whole when the two differ: an address of the old place says
    // nothing about the new one.
    let kept = row.as_ref().filter(|_| e.partial);
    let kept_place = kept.filter(|row| {
        !differs(&e.latitude, &row.latitude)
            && !differs(&e.longitude, &row.longitude)
            && !differs(&e.location_label, &row.location_label)
            && !differs(&e.location_address, &row.location_address)
    });
    let kept_weather = kept.filter(|row| {
        !differs(&e.weather_summary, &row.weather_summary)
            && !differs(&e.weather_icon, &row.weather_icon)
    });

    db::upsert_entry_from_sync(
        conn,
        db::SyncEntryRow {
            id,
            journal_id,
            title: text_or(&e.title, kept.map(|r| &r.title)),
            preview_text: e.preview_text.as_deref(),
            content_text: e.content_text.as_deref(),
            entry_date: e.entry_date,
            created_at: e.created_at,
            updated_at,
            latitude: e.latitude.or(kept_place.and_then(|r| r.latitude)),
            longitude: e.longitude.or(kept_place.and_then(|r| r.longitude)),
            location_label: text_or(&e.location_label, kept_place.map(|r| &r.location_label)),
            location_address: text_or(&e.location_address, kept_place.map(|r| &r.location_address)),
            weather_summary: text_or(&e.weather_summary, kept_weather.map(|r| &r.weather_summary)),
            weather_icon: text_or(&e.weather_icon, kept_weather.map(|r| &r.weather_icon)),
            emotion: text_or(&e.emotion, kept.map(|r| &r.emotion)),
            is_favorite: e.is_favorite.unwrap_or(kept.is_some_and(|r| r.is_favorite)),
            is_deleted: false,
            is_locked: false,
            is_invisible: false,
            vault_id: None,
            yjs_doc: yjs_doc.as_deref(),
            // The import format predates these fields.
            cover_media_id: row.as_ref().and_then(|r| r.cover_media_id.as_deref()),
            entry_date_user_edited: row.as_ref().is_some_and(|r| r.entry_date_user_edited),
            content_language: row.as_ref().and_then(|r| r.content_language.as_deref()),
            // Live on the wire → `upsert_entry_from_sync` writes
            // `is_deleted = 0, trashed_at = NULL`, so resurrecting a trashed
            // row through the dedup path also takes it out of Trash.
            trashed_at: None,
        },
    )
    .map_err(|e| format!("upsert entry: {e}"))?;
    // The pull-path upsert never queues a push.
    queue_entry(conn, id)
}

/// Queues a row for sync. One that an older build stored under an id peers
/// refuse stays local.
fn queue_entry(conn: &rusqlite::Connection, id: &str) -> Result<(), String> {
    if db::is_safe_id(id) {
        db::mark_entry_pending(conn, id).map_err(|e| format!("queue entry for sync: {e}"))?;
    }
    Ok(())
}

/// Both say something, and not the same.
fn differs<T: PartialEq>(imported: &Option<T>, stored: &Option<T>) -> bool {
    matches!((imported, stored), (Some(a), Some(b)) if a != b)
}

fn text_or<'a>(imported: &'a Option<String>, kept: Option<&'a Option<String>>) -> Option<&'a str> {
    imported
        .as_deref()
        .or(kept.and_then(|text| text.as_deref()))
}

fn within_doc_cap(doc: &[u8]) -> Result<(), String> {
    use memlore_core::outbox::MAX_YJS_DOC_BYTES;
    if doc.len() > MAX_YJS_DOC_BYTES {
        return Err(format!("Yjs document exceeds {MAX_YJS_DOC_BYTES} bytes"));
    }
    Ok(())
}

/// Whether the trashed or deleted `row` comes back as it is: `imported` shows
/// nothing, or nothing that the row's own document `stored` does not hold
/// already. The trash stamped the row, so the stamps cannot tell which of the
/// two bodies is newer.
fn keeps_own_body(
    row: &db::Entry,
    stored: Option<&[u8]>,
    imported: Option<&[u8]>,
    e: &ImportedEntry,
) -> Result<bool, String> {
    if stored.is_none() && !has_text(row.content_text.as_deref()) {
        return Ok(false);
    }
    let Some(imported) = imported.filter(|doc| !doc.is_empty()) else {
        return Ok(true);
    };
    let is_blank = !has_text(e.content_text.as_deref())
        && extract_entry_text(imported).is_none_or(|(text, _)| text.is_empty())
        && extract_inline_media_ids(imported).is_some_and(|ids| ids.is_empty());
    if is_blank {
        return Ok(true);
    }
    // One that does not load takes the archive's, as in `body_on_stored_lineage`.
    let Some(stored) = stored.filter(|doc| check_entry_body(doc).is_ok()) else {
        return Ok(false);
    };
    let Some(merged) = merge_checked(stored, imported)? else {
        return Ok(false);
    };
    // No dump says nothing about being equal.
    let shown = extract_structure_dump(stored);
    Ok(shown.is_some() && extract_structure_dump(&merged) == shown)
}

/// `stored` with `imported` merged in, or `None` when the result fails
/// [`check_entry_body`]. Both must have passed it.
///
/// That check sees `imported` as it loads on its own, without the blocks whose
/// parent it has only as a removed one. `stored` may hold a node under the same
/// id, so what is merged is `imported` as loaded, not its bytes: those blocks
/// would come back in that node, nested as deep as the archive likes.
fn merge_checked(stored: &[u8], imported: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let merge = |a: &[u8], b: &[u8]| merge_yjs_full_state_updates(a, b).map_err(|e| e.to_string());
    let loaded = merge(yrs::Update::EMPTY_V1, imported)?;
    let merged = merge(stored, &loaded)?;
    Ok(check_entry_body(&merged).is_ok().then_some(merged))
}

/// The document that gives a row the body of `e` and still descends from the
/// one the row has, `stored`. `imported` itself under the row's id would double
/// the text on every peer that holds `stored`.
///
/// History that `imported` shares with `stored` (an archive of this vault) is
/// merged in. When the document then shows anything else than `imported`, its
/// body is replaced, on the merged document so that a peer with the edits of
/// the archive ends with this body too.
///
/// A `stored` that fails [`check_entry_body`] has no body to descend from, and
/// removing it could overflow the stack: `imported`, which passed the check,
/// repairs the entry.
fn body_on_stored_lineage(
    stored: &[u8],
    imported: Option<&[u8]>,
    e: &ImportedEntry,
) -> Result<Vec<u8>, String> {
    let imported = match imported.filter(|doc| !doc.is_empty()) {
        Some(doc) => doc,
        None if has_text(e.content_text.as_deref()) => {
            return Err("the entry has text but no document".into())
        }
        // A Yjs update without content.
        None => &[0, 0],
    };
    if check_entry_body(stored).is_err() {
        return Ok(imported.to_vec());
    }
    let base = if yjs_lineages_disjoint(stored, imported).map_err(|e| e.to_string())? {
        stored.to_vec()
    } else {
        match merge_checked(stored, imported)? {
            Some(merged) => merged,
            None => return Ok(imported.to_vec()),
        }
    };
    // No dump (too large, or no body at all) says nothing about being equal.
    let wanted = extract_structure_dump(imported);
    let doc = if wanted.is_some() && extract_structure_dump(&base) == wanted {
        base
    } else {
        replace_entry_body(&base, imported)?
    };
    within_doc_cap(&doc)?;
    Ok(doc)
}

/// The media the entry's document shows; every other one is an attachment, also in
/// an archive that does not say so. `None` when the document cannot be read.
fn inline_media_ids(e: &ImportedEntry) -> Option<std::collections::BTreeSet<String>> {
    match e.yjs_doc_b64.as_deref() {
        None => Some(Default::default()),
        Some(doc) => extract_inline_media_ids(&B64.decode(doc).ok()?),
    }
}

/// The length of a voice memo, for an archive that does not carry it.
fn wav_duration_seconds(path: &Path) -> Option<f64> {
    let reader = hound::WavReader::open(path).ok()?;
    Some(f64::from(reader.duration()) / f64::from(reader.spec().sample_rate))
        .filter(is_usable_duration)
}

/// `<id>.<ext>`: the name of an attachment in the archive's `media/` folder, and
/// the one it gets in the media folder.
fn archived_media_name(m: &ImportedMedia) -> Result<String, String> {
    let ext = archived_extension(&m.file_name).unwrap_or("bin");
    if !is_safe_component(&m.id) || !is_safe_component(ext) {
        return Err("unsafe media id or extension".to_string());
    }
    Ok(format!("{}.{ext}", m.id))
}

/// Gives the entry its attachment `number` of a `.memlore.zip`, unless the vault
/// has it. `is_inline`: whether the entry's document shows `m`, used when the
/// archive does not say how it is attached.
fn import_archived_media(
    step: &mut Step<'_, '_>,
    number: usize,
    entry_id: &str,
    m: &ImportedMedia,
    is_inline: bool,
    lost_import_dir: Option<&Path>,
) -> Result<(), String> {
    let conn = step.conn;
    let name = archived_media_name(m)?;
    // TODO(later): an entry skipped as a duplicate never gets here, so its lost
    // files stay lost (docs/LATER.md, "Imported media was stored in the system's
    // temp folder").
    let existing = db::get_media(conn, &m.id).map_err(|e| format!("lookup media: {e}"))?;
    if existing
        .as_ref()
        .is_some_and(|row| !is_lost_import(row, lost_import_dir))
    {
        return Ok(());
    }
    let ext = name.rsplit('.').next().unwrap_or_default().to_string();
    let wanted = WantedFile {
        member: format!("media/{name}"),
        media_id: m.id.clone(),
        ext,
        photo: None,
        sha256: m.sha256.clone(),
        must_match: existing.is_some(),
        read_duration: m.mime_type == "audio/wav" && m.valid_duration().is_none(),
    };
    let Some(file) = step.unpack(number, wanted)? else {
        return Ok(());
    };
    if existing.is_some() {
        return db::update_media_storage_path(conn, &m.id, &file.path.to_string_lossy())
            .map_err(|e| format!("update media row: {e}"));
    }
    let guessed_mode = if is_inline { "inline" } else { "attached" };
    db::insert_apple_imported_media(
        conn,
        db::AppleImportedMediaParams {
            id: &m.id,
            entry_id,
            file_name: &m.file_name,
            file_type: &m.mime_type,
            storage_path: &file.path.to_string_lossy(),
            thumbnail_path: None,
            file_size: m.size_bytes,
            sort_order: m.sort_order.unwrap_or(0),
            insertion_mode: m.valid_insertion_mode().unwrap_or(guessed_mode),
            width: m.width,
            height: m.height,
            duration_seconds: m.valid_duration().or(file.duration_seconds),
            // TODO(later): not in the archive, see docs/LATER.md.
            exif_date: None,
            exif_latitude: None,
            exif_longitude: None,
        },
    )
    .map_err(|e| format!("insert media row: {e}"))
}

/// Whether the OS deleted the only copy of this attachment: an earlier import
/// stored it in the temp folder, and it was never uploaded. Only then may an
/// archive bring it back. Any other row without a file (a peer's attachment, an
/// evicted one) is not lost, and an archive could plant content in it.
fn is_lost_import(row: &db::Media, lost_import_dir: Option<&Path>) -> bool {
    let path = Path::new(&row.storage_path);
    row.cloud_path.is_none()
        && lost_import_dir.is_some_and(|dir| path.parent() == Some(dir))
        && !path.exists()
}

/// `<id>.<ext>`: the name of a restored attachment in the archive's `media/`
/// folder, and the one it gets in the media folder.
fn restored_media_name(m: &db::BackupMediaFile) -> String {
    let ext = archived_extension(&m.file_name).unwrap_or("bin");
    format!("{}.{ext}", m.id)
}

/// Give the restored row its file. `kept` is the one this vault already has for
/// it, reserved for this row: it is used as it is when the archive has the same
/// bytes, and also when the archive cannot supply the file. Losing sight of a
/// file that is still there would be worse than a backup that is not complete.
fn copy_restored_media_from_zip(
    archive: &mut ZipArchive<std::fs::File>,
    files: &mut ImportedFiles,
    conn: &rusqlite::Connection,
    m: &db::BackupMediaFile,
    kept: Option<&Path>,
) -> Result<(), String> {
    let set_path = |path: &Path| {
        db::set_restored_media_storage_path(conn, &m.id, &path.to_string_lossy())
            .map_err(|e| format!("update media storage path: {e}"))
    };
    match (store_restored_media(archive, files, m, kept), kept) {
        (Ok(path), _) => set_path(&path),
        (Err(e), Some(kept)) => {
            log::warn!("import: media {}: {e}; kept the file that is here", m.id);
            set_path(kept)
        }
        (Err(e), None) => Err(e),
    }
}

fn store_restored_media(
    archive: &mut ZipArchive<std::fs::File>,
    files: &mut ImportedFiles,
    m: &db::BackupMediaFile,
    kept: Option<&Path>,
) -> Result<PathBuf, String> {
    let name = restored_media_name(m);
    if !is_safe_component(&m.id) || !is_safe_component(&name) {
        return Err("unsafe media id or extension".to_string());
    }
    let zip_path = format!("media/{name}");
    let cap = files.limits.member;

    if let Some(kept) = kept {
        if is_copy_of_member(archive, &zip_path, cap, kept)? {
            return Ok(kept.to_path_buf());
        }
    }
    let mut blob = open_member_as(archive, &zip_path, "the file", cap)?
        .ok_or("the file is absent from the archive")?;
    files
        .store(&name, &mut blob)
        .map_err(|e| format!("copy the file: {e}"))
}

/// A photo of a Day One or Journey entry.
struct ImportedPhoto<'p> {
    /// Where the zip has it.
    member: String,
    media_id: &'p str,
    ext: &'p str,
    mime: &'p str,
    insertion_mode: &'p str,
}

/// Gives the entry its photo `number`: runs the bytes through the user's
/// configured image compression (same settings as a normal editor insert),
/// stores them as `{media_id}.{ext}` ([`ImportedFiles`]), and inserts a media
/// row.
///
/// Ids are deterministic: a row that already exists is left alone, and so is its
/// file.
fn import_photo(
    step: &mut Step<'_, '_>,
    number: usize,
    entry_id: &str,
    photo: ImportedPhoto<'_>,
) -> Result<(), String> {
    let conn = step.conn;
    let ImportedPhoto { media_id, ext, .. } = photo;
    if db::media_exists(conn, media_id).unwrap_or(false) {
        return Ok(());
    }
    if !is_safe_component(media_id)
        || !is_safe_component(ext)
        || !is_safe_component(&format!("{media_id}.{ext}"))
    {
        return Err("unsafe media id or file name".to_string());
    }
    let compression = crate::ops::media::resolve_compression_mode(conn);
    let wanted = WantedFile {
        member: photo.member,
        media_id: media_id.to_string(),
        ext: ext.to_string(),
        photo: Some((photo.mime.to_string(), compression)),
        sha256: None,
        must_match: false,
        read_duration: false,
    };
    let Some(file) = step.unpack(number, wanted)? else {
        return Ok(());
    };
    db::insert_imported_media(
        conn,
        media_id,
        entry_id,
        &format!("{media_id}.{}", file.ext),
        file.mime.as_deref().unwrap_or(photo.mime),
        &file.path.to_string_lossy(),
        file.size,
        photo.insertion_mode,
    )
    .map_err(|e| format!("insert media row: {e}"))
}

// ─── Markdown / Plain-text folder importer ───────────────────────────────────

fn import_text_folder(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    job: ImportJob<'_>,
    src: &str,
    is_markdown: bool,
    journal_id: Option<&str>,
) -> Result<ImportSummary, String> {
    let dir = PathBuf::from(src);
    if !dir.is_dir() {
        return Err("The import source is not a folder".to_string());
    }
    let ext_filter: &[&str] = if is_markdown {
        &["md", "markdown"]
    } else {
        &["txt"]
    };

    // Collect candidate files.
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("read folder: {e}"))? {
        let entry = entry.map_err(|e| format!("read_dir entry: {e}"))?;
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ok = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| ext_filter.iter().any(|want| want.eq_ignore_ascii_case(e)))
            .unwrap_or(false);
        if ok {
            paths.push(p);
        }
    }
    paths.sort();

    let source = TextFiles {
        total: paths.len(),
        paths: paths.into_iter().enumerate(),
        max_bytes: limits.text,
        is_markdown,
        journal_id,
        default_journal: String::new(),
    };
    job.run(Attachments::new(env, limits, job.steps, None), source)
}

/// The files of a Markdown or plain-text folder.
struct TextFiles<'j> {
    paths: std::iter::Enumerate<std::vec::IntoIter<PathBuf>>,
    total: usize,
    max_bytes: u64,
    is_markdown: bool,
    /// The one the user picked.
    journal_id: Option<&'j str>,
    default_journal: String,
}

struct TextEntry {
    /// What an error calls the file: not its name, which is the user's.
    shown: String,
    entry: ImportedEntry,
    /// Builds up to v0.3.0 stored a date-only file at UTC midnight.
    utc_midnight: Option<i64>,
}

impl TextFiles<'_> {
    fn read(&self, path: &Path, shown: String) -> Result<TextEntry, String> {
        let mut raw = String::new();
        std::fs::File::open(path)
            .and_then(|file| {
                Capped::new(file, self.max_bytes, "the file is too large").read_to_string(&mut raw)
            })
            .map_err(|e| format!("{shown}: {e}"))?;

        let (front, body) = if self.is_markdown {
            split_frontmatter(&raw)
        } else {
            (None, raw.as_str())
        };

        let filename = path.file_stem().and_then(|s| s.to_str()).unwrap_or("entry");
        let stated_date = front
            .as_ref()
            .and_then(|f| f.date)
            .or_else(|| parse_date_from_filename(filename));
        let entry_date = stated_date
            .map(|d| d.to_unix(&chrono::Local))
            .or_else(|| file_mtime_seconds(path))
            .unwrap_or_else(now_unix);
        let tags: Vec<String> = front.as_ref().map(|f| f.tags.clone()).unwrap_or_default();
        // Frontmatter title wins; otherwise a leading `# heading` becomes the
        // title (and leaves the body). Plain-text files are never Markdown.
        let front_title = front.as_ref().and_then(|f| f.title.clone());
        let (title, body_md) = match front_title {
            Some(t) => (Some(t), body.trim()),
            None if self.is_markdown => crate::import_markdown::split_leading_heading(body.trim()),
            None => (None, body.trim()),
        };
        let encoded = if self.is_markdown {
            encode_import_markdown(body_md, &std::collections::HashMap::new())
        } else {
            encode_import_yjs(&crate::import_html::paragraphs_from_plain(body_md), &[])
        };
        let (yjs_doc_b64, content, preview_text) = encoded.map_err(|e| format!("{shown}: {e}"))?;

        // Stamp from the file, not the wall clock, so re-importing an
        // unchanged folder compares equal and MergeNewer skips it. Capped at
        // now: a future mtime must not win LWW against later edits. On an
        // existing row the upsert keeps its own `created_at`.
        let file_stamp = file_mtime_seconds(path)
            .map(|m| m.min(now_unix()))
            .unwrap_or_else(now_unix);
        let entry = ImportedEntry {
            id: uuid::Uuid::new_v4().to_string(),
            journal_id: String::new(),
            entry_date,
            title,
            content_text: Some(content),
            yjs_doc_b64,
            preview_text: Some(preview_text),
            emotion: None,
            location_label: None,
            location_address: None,
            weather_summary: None,
            weather_icon: None,
            latitude: None,
            longitude: None,
            is_favorite: None,
            created_at: file_stamp,
            updated_at: archived_stamp(file_stamp),
            tags,
            media: Vec::new(),
            partial: true,
        };
        Ok(TextEntry {
            shown,
            entry,
            utc_midnight: stated_date.map(ImportedDate::to_unix_utc),
        })
    }
}

impl EntrySource for TextFiles<'_> {
    type Item = Result<TextEntry, String>;

    fn total(&self) -> usize {
        self.total
    }

    fn next(&mut self) -> Result<Option<(Self::Item, usize)>, String> {
        let Some((index, path)) = self.paths.next() else {
            return Ok(None);
        };
        let shown = format!("file {} of {} (in name order)", index + 1, self.total);
        let item = self.read(&path, shown);
        let size = item.as_ref().map_or(0, |item| item.entry.text_size());
        Ok(Some((item, size)))
    }

    fn begin(
        &mut self,
        conn: &rusqlite::Connection,
        _mode: ImportMode,
        _is_first: bool,
    ) -> Result<(), String> {
        self.default_journal = picked_or_unlocked_journal_id(conn, self.journal_id)?;
        Ok(())
    }

    fn write(&mut self, step: &mut Step<'_, '_>, item: &Self::Item) -> Result<(), String> {
        let conn = step.conn;
        let TextEntry {
            shown,
            entry,
            utc_midnight,
        } = match item {
            Ok(item) => item,
            Err(e) => {
                step.result.errors.push(e.clone());
                return Ok(());
            }
        };
        // A file has no id, so only its date and text can match. A note without
        // body text matches nothing: adding a twin on a re-import is better
        // than emptying an entry.
        let action = if step.mode == ImportMode::MergeNewer {
            step.action(entry, *utc_midnight, false)?
        } else {
            EntryAction::Insert
        };
        let (chosen_id, verb) = match action {
            EntryAction::Skip => {
                step.result.skipped += 1;
                return Ok(());
            }
            EntryAction::Insert => (entry.id.clone(), "insert"),
            EntryAction::Overwrite(row) | EntryAction::Revive(row) => (row.id, "update"),
        };
        if let Err(e) = write_entry_row(conn, &chosen_id, &self.default_journal, entry) {
            step.result.errors.push(format!("{shown}: {verb}: {e}"));
            return Ok(());
        }
        step.result.imported += 1;

        for tag_name in &entry.tags {
            let tag_id = upsert_tag_by_name(conn, tag_name, None)?;
            let _ = db::add_tag_to_entry(conn, &chosen_id, &tag_id);
        }
        Ok(())
    }
}

// ─── Day One importer ─────────────────────────────────────────────────────────

fn import_dayone_zip(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    job: ImportJob<'_>,
    src: &str,
    journal_id: Option<&str>,
) -> Result<ImportSummary, String> {
    let mut archive = open_archive(src, limits)?;

    // Version detection: Journal.json must exist. Day One v1 used plist format.
    let entries = {
        let text = read_text_member(&mut archive, "Journal.json", "Journal.json", limits.text)?
            .ok_or(
                "Unsupported Day One export version: only JSON exports (2020+) are supported. \
             Please re-export from Day One using JSON format.",
            )?;
        parse_dayone(&text, limits.entries)?
    };

    let mut photos: Vec<(String, u64)> = Vec::new();
    for entry in &entries {
        let entry_uuid = entry.uuid.as_deref().unwrap_or_default();
        for photo in &entry.photos {
            if let Some(member) = dayone_member(photo) {
                let size = member_size(&mut archive, &member, limits.member);
                photos.push((dayone_media_id(entry_uuid, photo), size));
            }
        }
    }
    let needed = with_vault(job.vault, |conn| {
        let absent = photos.iter().filter(|(media_id, _)| {
            // A "replace all" removes the rows.
            job.mode == ImportMode::ReplaceAll || !db::media_exists(conn, media_id).unwrap_or(false)
        });
        Ok(absent.map(|(_, size)| *size).fold(0, u64::saturating_add))
    })?;
    check_room(limits, needed)?;

    let source = DayOneEntries {
        total: entries.len(),
        entries: entries.into_iter(),
        now: now_unix(),
        journal_id,
        default_journal: String::new(),
    };
    job.run(
        Attachments::new(env, limits, job.steps, Some(archive)),
        source,
    )
}

struct DayOneEntries<'j> {
    entries: std::vec::IntoIter<DayOneEntry>,
    total: usize,
    /// The date of an entry that has none.
    now: i64,
    /// The one the user picked.
    journal_id: Option<&'j str>,
    default_journal: String,
}

struct DayOneItem {
    entry: ImportedEntry,
    photos: Vec<(DayOnePhoto, String)>,
}

impl DayOneEntries<'_> {
    fn convert(&self, entry: DayOneEntry) -> Result<DayOneItem, String> {
        let entry_date = entry
            .creation_date
            .as_deref()
            .and_then(parse_iso_date)
            .map(ImportedDate::to_unix_utc)
            .unwrap_or(self.now);
        let updated_at = entry
            .modified_date
            .as_deref()
            .and_then(parse_iso_date)
            .map(ImportedDate::to_unix_utc)
            .unwrap_or(entry_date);
        // Photo ids are needed before the body is built: `![](dayone-moment://ID)`
        // becomes an inline media node pointing at the row that the photo gets.
        let entry_uuid = entry.uuid.clone().unwrap_or_default();
        let photos: Vec<(DayOnePhoto, String)> = entry
            .photos
            .into_iter()
            .map(|photo| {
                let media_id = dayone_media_id(&entry_uuid, &photo);
                (photo, media_id)
            })
            .collect();
        let media_by_moment: std::collections::HashMap<String, String> = photos
            .iter()
            .filter(|(photo, _)| photo.md5.is_some())
            .filter_map(|(photo, media_id)| {
                photo
                    .identifier
                    .as_ref()
                    .map(|id| (id.to_ascii_uppercase(), media_id.clone()))
            })
            .collect();

        // Day One has no title field — a leading `# heading` is the title.
        let (title, body_md) =
            crate::import_markdown::split_leading_heading(entry.text.as_deref().unwrap_or(""));
        let (yjs_doc_b64, content, preview_text) =
            encode_import_markdown(body_md, &media_by_moment)
                .map_err(|e| format!("yjs {}: {e}", entry.uuid.as_deref().unwrap_or("entry")))?;

        let imported_entry = ImportedEntry {
            id: entry
                .uuid
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            journal_id: String::new(),
            entry_date,
            title,
            content_text: Some(content),
            yjs_doc_b64,
            preview_text: Some(preview_text),
            emotion: None,
            location_label: entry
                .location
                .as_ref()
                .and_then(|l| l.place_name.clone().or_else(|| l.user_label.clone())),
            location_address: None,
            weather_summary: entry
                .weather
                .as_ref()
                .and_then(|w| w.conditions_description.clone()),
            weather_icon: entry.weather.as_ref().and_then(|w| w.weather_code.clone()),
            latitude: entry.location.as_ref().and_then(|l| l.latitude),
            longitude: entry.location.as_ref().and_then(|l| l.longitude),
            is_favorite: entry.is_starred,
            created_at: entry_date,
            updated_at: archived_stamp(updated_at),
            tags: entry.tags,
            media: Vec::new(),
            partial: true,
        };
        Ok(DayOneItem {
            entry: imported_entry,
            photos,
        })
    }
}

impl EntrySource for DayOneEntries<'_> {
    type Item = Result<DayOneItem, String>;

    fn total(&self) -> usize {
        self.total
    }

    fn next(&mut self) -> Result<Option<(Self::Item, usize)>, String> {
        let Some(entry) = self.entries.next() else {
            return Ok(None);
        };
        let size = entry.size();
        let item = self.convert(entry);
        let size = size + item.as_ref().map_or(0, |item| item.entry.text_size());
        Ok(Some((item, size)))
    }

    fn begin(
        &mut self,
        conn: &rusqlite::Connection,
        _mode: ImportMode,
        _is_first: bool,
    ) -> Result<(), String> {
        self.default_journal = picked_or_unlocked_journal_id(conn, self.journal_id)?;
        Ok(())
    }

    fn write(&mut self, step: &mut Step<'_, '_>, item: &Self::Item) -> Result<(), String> {
        let conn = step.conn;
        let DayOneItem { entry, photos } = match item {
            Ok(item) => item,
            Err(e) => {
                step.result.errors.push(e.clone());
                return Ok(());
            }
        };
        let (chosen_id, verb, cover) = match step.action(entry, None, true)? {
            EntryAction::Skip => {
                step.result.skipped += 1;
                return Ok(());
            }
            EntryAction::Insert => (pick_insert_id(conn, &entry.id)?, "insert", None),
            EntryAction::Overwrite(row) | EntryAction::Revive(row) => {
                (row.id, "update", row.cover_media_id)
            }
        };
        if let Err(e) = write_entry_row(conn, &chosen_id, &self.default_journal, entry) {
            step.result
                .errors
                .push(format!("{verb} entry {}: {e}", entry.id));
            return Ok(());
        }
        step.result.imported += 1;

        add_uncoloured_tags(step, &chosen_id, entry);

        for (number, (photo, media_id)) in photos.iter().enumerate() {
            let (Some(md5), Some(member)) = (photo.md5.as_deref(), dayone_member(photo)) else {
                continue;
            };
            let ext = photo.photo_type.as_deref().unwrap_or("jpeg");
            let photo = ImportedPhoto {
                member,
                media_id,
                ext,
                mime: match ext {
                    "png" => "image/png",
                    "heic" | "heif" => "image/heic",
                    "gif" => "image/gif",
                    _ => "image/jpeg",
                },
                insertion_mode: "inline",
            };
            if let Err(e) = import_photo(step, number, &chosen_id, photo) {
                step.result
                    .errors
                    .push(format!("photo {md5} for entry {chosen_id}: {e}"));
            }
        }
        keep_cover(conn, &chosen_id, cover)
    }
}

/// The tags of a Day One or Journey entry. One that cannot be made is reported.
fn add_uncoloured_tags(step: &mut Step<'_, '_>, entry_id: &str, entry: &ImportedEntry) {
    for tag_name in &entry.tags {
        let tag_id = match step.result.tag_ids.get(tag_name) {
            Some(id) => id.clone(),
            None => match upsert_tag_by_name(step.conn, tag_name, None) {
                Ok(id) => {
                    step.result.tag_ids.insert(tag_name.clone(), id.clone());
                    id
                }
                Err(e) => {
                    step.result
                        .errors
                        .push(format!("a tag of entry {}: {e}", entry.id));
                    continue;
                }
            },
        };
        let _ = db::add_tag_to_entry(step.conn, entry_id, &tag_id);
    }
}

// ─── Journey importer ─────────────────────────────────────────────────────────

fn import_journey_zip(
    env: ImportEnv<'_>,
    limits: &TransferLimits,
    job: ImportJob<'_>,
    src: &str,
    journal_id: Option<&str>,
) -> Result<ImportSummary, String> {
    let mut archive = open_archive(src, limits)?;

    // Collect all JSON entry file names (one per entry in Journey v2 format).
    let json_names: Vec<String> = {
        let mut names = Vec::new();
        for i in 0..archive.len() {
            if let Ok(f) = archive.by_index(i) {
                let name = f.name().to_string();
                if name.ends_with(".json") && !name.starts_with("__") && !name.contains("/.") {
                    names.push(name);
                }
            }
        }
        names
    };

    if json_names.is_empty() {
        return Ok(ImportSummary {
            imported: 0,
            skipped_duplicates: 0,
            errors: vec!["No JSON entry files found in Journey ZIP".to_string()],
            ..ImportSummary::default()
        });
    }

    let mut needed = 0u64;
    for json_name in &json_names {
        env.control.check()?;
        // One that cannot be read is reported below.
        let Ok(entry) = read_journey_entry(&mut archive, json_name, "", limits) else {
            continue;
        };
        let photos: Vec<(&String, u64)> = entry
            .photos
            .iter()
            .map(|photo| {
                let member = journey_member(&archive, photo);
                (photo, member_size(&mut archive, &member, limits.member))
            })
            .filter(|(_, size)| *size > 0)
            .collect();
        if photos.is_empty() {
            continue;
        }
        let id = entry.id.as_deref().unwrap_or_default();
        let ids = [id.to_string(), synced_id(id)];
        let absent = with_vault(job.vault, |conn| {
            let absent = photos.iter().filter(|(photo, _)| {
                // A "replace all" removes the rows.
                job.mode == ImportMode::ReplaceAll
                    || !ids.iter().any(|id| {
                        db::media_exists(conn, &journey_media_id(id, photo)).unwrap_or(false)
                    })
            });
            Ok(absent.map(|(_, size)| *size).fold(0, u64::saturating_add))
        })?;
        needed = needed.saturating_add(absent);
    }
    check_room(limits, needed)?;

    let source = JourneyEntries {
        // Another handle: the photos are read from the first one meanwhile.
        archive: open_archive(src, limits)?,
        limits,
        total: json_names.len(),
        json_names: json_names.into_iter().enumerate(),
        now: now_unix(),
        journal_id,
        default_journal: String::new(),
    };
    job.run(
        Attachments::new(env, limits, job.steps, Some(archive)),
        source,
    )
}

struct JourneyEntries<'j> {
    archive: ZipArchive<std::fs::File>,
    limits: &'j TransferLimits,
    json_names: std::iter::Enumerate<std::vec::IntoIter<String>>,
    total: usize,
    /// The date of an entry that has none.
    now: i64,
    /// The one the user picked.
    journal_id: Option<&'j str>,
    default_journal: String,
}

struct JourneyItem {
    /// What an error calls the JSON file: not its name, which is the user's.
    shown: String,
    entry: ImportedEntry,
    /// Those of [`Self::entry`]'s document, which gets the inline photos once the
    /// entry's row is known.
    paragraphs: Vec<String>,
    photos: Vec<String>,
    inline_names: Vec<String>,
}

impl JourneyEntries<'_> {
    /// `None` for auxiliary JSON files (e.g. metadata.json) that parse
    /// successfully but contain no recognisable entry data. All three sentinel
    /// fields being absent means this is not a Journey journal entry.
    fn read(&mut self, json_name: &str, shown: String) -> Result<Option<JourneyItem>, String> {
        let entry = read_journey_entry(&mut self.archive, json_name, &shown, self.limits)?;
        if entry.date_journal.is_none() && entry.text.is_none() && entry.id.is_none() {
            return Ok(None);
        }

        let entry_date = entry.date_journal.map(|ms| ms / 1000).unwrap_or(self.now);
        let text = entry.text.as_deref().unwrap_or("");
        let parsed = crate::import_html::parse_journey_text(text, entry.title.as_deref());
        let inline_names = crate::import_html::journey_inline_media_filenames(text);
        let (yjs_doc_b64, content, preview_text) =
            encode_import_yjs(&parsed.paragraphs, &[]).map_err(|e| format!("{shown}: {e}"))?;

        // Journey uses lat=0.0, lon=0.0 as sentinel for "no location".
        let (lat, lon) = if entry.lat == 0.0 && entry.lon == 0.0 {
            (None, None)
        } else {
            (Some(entry.lat), Some(entry.lon))
        };

        let imported_entry = ImportedEntry {
            id: entry.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            journal_id: String::new(),
            entry_date,
            title: parsed.title,
            content_text: Some(content),
            yjs_doc_b64,
            // Journey's `mood` field is a 1-5 numeric scale we no longer
            // model — drop it. The user can re-tag in the new 3-state UI.
            preview_text: Some(preview_text),
            emotion: None,
            location_label: None,
            location_address: entry.address,
            weather_summary: None,
            weather_icon: None,
            latitude: lat,
            longitude: lon,
            is_favorite: None,
            created_at: entry_date,
            updated_at: archived_stamp(entry_date),
            tags: entry.tags,
            media: Vec::new(),
            partial: true,
        };
        Ok(Some(JourneyItem {
            shown,
            entry: imported_entry,
            paragraphs: parsed.paragraphs,
            photos: entry.photos,
            inline_names,
        }))
    }
}

impl EntrySource for JourneyEntries<'_> {
    type Item = Result<JourneyItem, String>;

    fn total(&self) -> usize {
        self.total
    }

    fn next(&mut self) -> Result<Option<(Self::Item, usize)>, String> {
        while let Some((index, json_name)) = self.json_names.next() {
            let total = self.total;
            let shown = format!(
                "JSON file {} of {total} (in the archive's order)",
                index + 1
            );
            // With the fields that the text below does not include.
            let json_size = member_size(&mut self.archive, &json_name, self.limits.text) as usize;
            match self.read(&json_name, shown) {
                Ok(None) => {}
                Ok(Some(item)) => {
                    let size = json_size + item.entry.text_size();
                    return Ok(Some((Ok(item), size)));
                }
                Err(e) => return Ok(Some((Err(e), 0))),
            }
        }
        Ok(None)
    }

    fn begin(
        &mut self,
        conn: &rusqlite::Connection,
        _mode: ImportMode,
        _is_first: bool,
    ) -> Result<(), String> {
        self.default_journal = picked_or_unlocked_journal_id(conn, self.journal_id)?;
        Ok(())
    }

    fn write(&mut self, step: &mut Step<'_, '_>, item: &Self::Item) -> Result<(), String> {
        let conn = step.conn;
        let JourneyItem {
            shown,
            entry,
            paragraphs,
            photos,
            inline_names,
        } = match item {
            Ok(item) => item,
            Err(e) => {
                step.result.errors.push(e.clone());
                return Ok(());
            }
        };
        let (chosen_id, verb, cover) = match step.action(entry, None, true)? {
            EntryAction::Skip => {
                step.result.skipped += 1;
                return Ok(());
            }
            EntryAction::Insert => (pick_insert_id(conn, &entry.id)?, "insert", None),
            EntryAction::Overwrite(row) | EntryAction::Revive(row) => {
                (row.id, "update", row.cover_media_id)
            }
        };

        // Photo ids are derived from the id the entry is stored under, so the
        // body can only be built now that its row is known.
        let distinguish_inline = !inline_names.is_empty();
        let planned_photos: Vec<JourneyPlannedPhoto> = photos
            .iter()
            .map(|photo_filename| {
                let ext = archived_extension(photo_filename)
                    .unwrap_or("jpg")
                    .to_string();
                JourneyPlannedPhoto {
                    member: journey_member(&self.archive, photo_filename),
                    media_id: journey_media_id(&chosen_id, photo_filename),
                    mime: match ext.to_lowercase().as_str() {
                        "png" => "image/png",
                        "gif" => "image/gif",
                        "heic" | "heif" => "image/heic",
                        _ => "image/jpeg",
                    },
                    ext,
                    mode: journey_photo_insertion_mode(
                        photo_filename,
                        inline_names,
                        distinguish_inline,
                    ),
                }
            })
            .collect();
        let inline_media: Vec<(&str, &str)> = planned_photos
            .iter()
            .filter(|photo| photo.mode == "inline")
            .map(|photo| (photo.media_id.as_str(), "image"))
            .collect();
        let with_photos = if inline_media.is_empty() {
            None
        } else {
            match encode_import_yjs(paragraphs, &inline_media) {
                Ok((yjs_doc_b64, ..)) => Some(ImportedEntry {
                    yjs_doc_b64,
                    ..entry.clone()
                }),
                Err(e) => {
                    step.result.errors.push(format!("{shown}: {e}"));
                    return Ok(());
                }
            }
        };
        let entry = with_photos.as_ref().unwrap_or(entry);

        if let Err(e) = write_entry_row(conn, &chosen_id, &self.default_journal, entry) {
            step.result
                .errors
                .push(format!("{verb} entry {}: {e}", entry.id));
            return Ok(());
        }
        step.result.imported += 1;

        add_uncoloured_tags(step, &chosen_id, entry);

        for (index, photo) in planned_photos.iter().enumerate() {
            let imported = import_photo(
                step,
                index,
                &chosen_id,
                ImportedPhoto {
                    member: photo.member.clone(),
                    media_id: &photo.media_id,
                    ext: &photo.ext,
                    mime: photo.mime,
                    insertion_mode: photo.mode,
                },
            );
            if let Err(e) = imported {
                step.result.errors.push(format!(
                    "photo {} of {} for entry {}: {e}",
                    index + 1,
                    planned_photos.len(),
                    entry.id
                ));
            }
        }
        keep_cover(conn, &chosen_id, cover)
    }
}

// ─── Frontmatter + filename date parsers ─────────────────────────────────────

#[derive(Debug, Default)]
struct Frontmatter {
    title: Option<String>,
    date: Option<ImportedDate>,
    tags: Vec<String>,
}

/// A date read from a text file. A value without a time names a calendar day,
/// not an instant, so the time zone is applied by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportedDate {
    /// Date and time, Unix seconds.
    Instant(i64),
    /// Date only, held as that day's midnight in UTC.
    Day { utc_midnight: i64 },
}

impl ImportedDate {
    /// A date-only value becomes noon of that day in `tz`, as in the Apple
    /// Journal importer and wherever the app turns a day into an `entry_date`.
    fn to_unix<Tz: chrono::TimeZone>(self, tz: &Tz) -> i64 {
        let Self::Day { utc_midnight } = self else {
            return self.to_unix_utc();
        };
        let noon_utc = utc_midnight + 12 * 3600;
        chrono::DateTime::from_timestamp(noon_utc, 0)
            .and_then(|noon| tz.from_local_datetime(&noon.naive_utc()).earliest())
            // The zone skipped that noon (Samoa, 2011-12-30).
            .map_or(noon_utc, |local| local.timestamp())
    }

    /// For formats whose dates are UTC (Day One).
    fn to_unix_utc(self) -> i64 {
        match self {
            Self::Instant(ts) => ts,
            Self::Day { utc_midnight } => utc_midnight,
        }
    }
}

/// Parse a leading `---\n<body>\n---\n` YAML frontmatter block. The parser
/// only understands the three fields we care about (`title`, `date`, `tags`)
/// and ignores everything else, which is enough for hand-authored journals
/// and exports from tools like Bear / Obsidian.
fn split_frontmatter(src: &str) -> (Option<Frontmatter>, &str) {
    // Must start with `---` on its own line.
    let rest = match src
        .strip_prefix("---\n")
        .or_else(|| src.strip_prefix("---\r\n"))
    {
        Some(r) => r,
        None => return (None, src),
    };
    // Find the closing `---`.
    let end_marker = rest.find("\n---").map(|i| i + 1);
    let end = match end_marker {
        Some(e) => e,
        None => return (None, src),
    };
    let yaml = &rest[..end - 1]; // up to the '\n' before the closing ---
                                 // Body starts after the closing `---` line.
    let after_end = &rest[end + 3..]; // skip "---"
    let body = after_end
        .strip_prefix("\n")
        .or_else(|| after_end.strip_prefix("\r\n"))
        .unwrap_or(after_end);

    let mut fm = Frontmatter::default();
    for line in yaml.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = match line.split_once(':') {
            Some(p) => p,
            None => continue,
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let value = raw_value.trim().trim_matches(|c| c == '"' || c == '\'');
        match key.as_str() {
            "title" => fm.title = Some(value.to_string()),
            "date" => fm.date = parse_iso_date(value),
            "tags" => fm.tags = parse_tag_list(value),
            _ => {}
        }
    }
    (Some(fm), body)
}

/// Parse a YAML inline list `[a, b, c]` or `a, b, c` into a Vec of tag names.
fn parse_tag_list(s: &str) -> Vec<String> {
    let inner = s.trim_start_matches('[').trim_end_matches(']');
    inner
        .split(',')
        .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Accepts `YYYY-MM-DD` (a calendar day) or `YYYY-MM-DDTHH:MM:SSZ` (an instant).
///
/// Takes a `&str` from attacker-controlled YAML frontmatter, so the parser
/// bails on any non-ASCII input before byte-indexing — a raw `s[0..4]` on a
/// multi-byte codepoint at one of the fixed offsets would panic with
/// "byte index N is not a char boundary" and abort the whole import.
fn parse_iso_date(s: &str) -> Option<ImportedDate> {
    let s = s.trim();
    if s.len() < 10 || !s.is_ascii() {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    if s.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let m: u32 = s[5..7].parse().ok()?;
    if s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let d: u32 = s[8..10].parse().ok()?;

    // Optional `THH:MM:SS`.
    if s.len() >= 19 && s.as_bytes().get(10) == Some(&b'T') {
        let hh = s[11..13].parse::<u32>().ok()?;
        let mm = s[14..16].parse::<u32>().ok()?;
        let ss = s[17..19].parse::<u32>().ok()?;
        ymd_hms_to_unix_utc(y, m, d, hh, mm, ss).map(ImportedDate::Instant)
    } else {
        ymd_hms_to_unix_utc(y, m, d, 0, 0, 0).map(|utc_midnight| ImportedDate::Day { utc_midnight })
    }
}

fn parse_date_from_filename(name: &str) -> Option<ImportedDate> {
    // Match a leading YYYY-MM-DD anywhere in the name.
    if name.len() < 10 {
        return None;
    }
    let head = name.get(..10)?;
    parse_iso_date(head)
}

fn file_mtime_seconds(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    let secs = mtime.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(secs)
}

/// Gregorian → Unix seconds. UTC, proleptic. Mirrors the algorithm used by
/// `ops::backup::format_iso8601_utc` so round-trips are consistent.
fn ymd_hms_to_unix_utc(y: i64, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // howardhinnant.github.io/date_algorithms.html#days_from_civil
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as i64;
    let d = d as i64;
    let doy: i64 = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = (yoe as i64) * 365 + (yoe as i64) / 4 - (yoe as i64) / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + (hh as i64) * 3600 + (mm as i64) * 60 + ss as i64)
}

// ─── Apple Journal preview and report ────────────────────────────────────────

pub fn preview_apple_journal_import_inner(
    app: Option<&dyn TransferProgress>,
    state: &AppState,
    key_state: &EncryptionKeyState,
    src: String,
    options: Option<AppleJournalImportOptions>,
) -> Result<AppleJournalImportPreview, String> {
    let control = TransferControl {
        progress: app,
        cancel: None,
        ..Default::default()
    };
    key_state.with_key(|_key| preview_apple_journal_folder(control, state, &src, options.as_ref()))
}

/// Write a user-chosen Apple Journal import report.
///
/// Security boundary: canonicalize dest and refuse when it is inside the
/// export source folder or the live media root. JS prefix checks are UX only.
pub fn write_apple_journal_import_report_inner(
    source: &str,
    dest: &str,
    text: &[u8],
    media_root: Option<&Path>,
) -> Result<(), String> {
    let dest_trimmed = dest.trim();
    if dest_trimmed.is_empty() {
        return Err("Report path is empty".to_string());
    }
    let source_trimmed = source.trim();
    if source_trimmed.is_empty() {
        return Err("Source path is empty".to_string());
    }

    let dest_path = Path::new(dest_trimmed);
    let source_path = Path::new(source_trimmed);
    if dest_is_inside_dir(dest_path, source_path)? {
        return Err("Report destination is inside the source folder".to_string());
    }
    if let Some(media) = media_root {
        if dest_is_inside_dir(dest_path, media)? {
            return Err("Report destination is inside the media root".to_string());
        }
    }

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
        }
    }
    if dest_is_inside_dir(dest_path, source_path)? {
        return Err("Report destination is inside the source folder".to_string());
    }
    if let Some(media) = media_root {
        if dest_is_inside_dir(dest_path, media)? {
            return Err("Report destination is inside the media root".to_string());
        }
    }
    let dest_c = canonicalize_report_dest(dest_path)?;
    std::fs::write(&dest_c, text)
        .map_err(|e| format!("Failed to write {}: {e}", dest_c.display()))?;
    Ok(())
}

fn dest_is_inside_dir(dest: &Path, dir: &Path) -> Result<bool, String> {
    let dir_c = dir
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize {}: {e}", dir.display()))?;
    let dest_c = canonicalize_report_dest(dest)?;
    Ok(dest_c == dir_c || dest_c.starts_with(&dir_c))
}

fn canonicalize_report_dest(dest: &Path) -> Result<PathBuf, String> {
    if dest.exists() {
        return dest
            .canonicalize()
            .map_err(|e| format!("cannot canonicalize {}: {e}", dest.display()));
    }
    let abs = if dest.is_absolute() {
        dest.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot resolve current directory: {e}"))?
            .join(dest)
    };
    let mut rest = Vec::new();
    let mut cursor = abs.clone();
    while !cursor.as_os_str().is_empty() && !cursor.exists() {
        match cursor.file_name() {
            Some(name) => {
                rest.push(name.to_os_string());
                cursor.pop();
            }
            None => break,
        }
    }
    if cursor.exists() {
        let mut canon = cursor
            .canonicalize()
            .map_err(|e| format!("cannot canonicalize {}: {e}", cursor.display()))?;
        for name in rest.into_iter().rev() {
            canon.push(name);
        }
        return Ok(canon);
    }
    Ok(normalize_lexical_path(&abs))
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

// ─── Apple Journal original staging (Phase 2 Task 1) ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppleStagingWarningKind {
    NoThumbnail,
    UnsupportedDecode,
    UnknownReferencedAttachment,
    CaptureDateDisagreement,
    ExceedsPhotoUploadLimit,
    ExceedsVideoUploadLimit,
}

impl AppleStagingWarningKind {
    pub(crate) fn as_import_kind(self) -> &'static str {
        match self {
            Self::NoThumbnail => "no_thumbnail",
            Self::UnsupportedDecode => "unsupported_decode",
            Self::UnknownReferencedAttachment => "unknown_referenced_attachment",
            Self::CaptureDateDisagreement => "capture_date_disagreement",
            Self::ExceedsPhotoUploadLimit => "exceeds_photo_upload_limit",
            Self::ExceedsVideoUploadLimit => "exceeds_video_upload_limit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppleStagingWarning {
    pub kind: AppleStagingWarningKind,
    pub media_id: Option<String>,
    pub source_stem: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppleCaptureDateProvenance {
    Sidecar,
    Exif,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppleStagedInsertionMode {
    Attached,
}

impl AppleStagedInsertionMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Attached => "attached",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AppleStagedMedia {
    pub media_id: String,
    pub entry_relative_path: PathBuf,
    /// Original export stem. Persist uses `source_file_name`; tests assert this.
    #[allow(dead_code)]
    pub source_stem: String,
    pub source_file_name: String,
    pub mime: String,
    pub sha256: String,
    pub byte_len: u64,
    pub sort_order: i64,
    pub insertion_mode: AppleStagedInsertionMode,
    pub storage_path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_seconds: Option<f64>,
    pub capture_unix: Option<i64>,
    /// How `capture_unix` was chosen. Persist stores the timestamp only.
    #[allow(dead_code)]
    pub capture_provenance: AppleCaptureDateProvenance,
    pub exif_latitude: Option<f64>,
    pub exif_longitude: Option<f64>,
    /// Over-cap files are still imported; these flags are asserted in tests.
    #[allow(dead_code)]
    pub exceeds_photo_upload_limit: bool,
    #[allow(dead_code)]
    pub exceeds_video_upload_limit: bool,
    pub warnings: Vec<AppleStagingWarning>,
}

#[derive(Debug, Clone)]
pub(crate) struct AppleStagedResources {
    pub media: Vec<AppleStagedMedia>,
    pub warnings: Vec<AppleStagingWarning>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AppleStagingLimits {
    pub photo_upload_bytes: Option<i64>,
    pub video_upload_bytes: Option<i64>,
    /// The user's configured image-compression preset, applied to staged
    /// photos exactly as a normal editor insert applies it.
    pub compression: crate::utils::image_compression::CompressionMode,
}

impl Default for AppleStagingLimits {
    /// No caps, no compression — the shape unit tests want when they assert
    /// on original bytes.
    fn default() -> Self {
        Self {
            photo_upload_bytes: None,
            video_upload_bytes: None,
            compression: crate::utils::image_compression::CompressionMode::Off,
        }
    }
}

#[derive(Debug, Clone)]
pub enum AppleStagingError {
    Io { message: String },
    Cancelled,
}

impl std::fmt::Display for AppleStagingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { message } => write!(f, "{message}"),
            Self::Cancelled => f.write_str(TRANSFER_CANCELLED),
        }
    }
}

/// Stream original Apple Journal resource bytes into `media_root`, then apply
/// the user's configured image compression to photos (after the source hash is
/// verified, so integrity is still checked against the original bytes). Never
/// truncates to the upload cap — an over-cap file is imported locally and
/// warned about. Unreferenced non-system files
/// are counted and retained in the source archive; they are not staged or
/// assigned to an entry. On any write/hash failure, only this attempt's
/// files are removed.
pub(crate) fn stage_apple_resources(
    scan: &crate::import_apple_journal::AppleJournalFolder,
    media_root: &Path,
    limits: AppleStagingLimits,
    control: TransferControl<'_>,
) -> Result<AppleStagedResources, AppleStagingError> {
    std::fs::create_dir_all(media_root).map_err(|e| AppleStagingError::Io {
        message: format!("create media root {}: {e}", media_root.display()),
    })?;

    let mut owned = Vec::new();
    let mut media = Vec::new();
    match stage_apple_resources_inner(scan, media_root, limits, control, &mut owned, &mut media) {
        Ok(warnings) => Ok(AppleStagedResources { media, warnings }),
        Err(err) => {
            cleanup_owned_staged_files(&owned);
            Err(err)
        }
    }
}

fn stage_apple_resources_inner(
    scan: &crate::import_apple_journal::AppleJournalFolder,
    media_root: &Path,
    limits: AppleStagingLimits,
    control: TransferControl<'_>,
    owned: &mut Vec<PathBuf>,
    media: &mut Vec<AppleStagedMedia>,
) -> Result<Vec<AppleStagingWarning>, AppleStagingError> {
    let mut warnings = Vec::new();
    for entry in &scan.entries {
        let mut sort_order = 0i64;
        for media_ref in &entry.media_refs {
            let Some(source_path) = media_ref.media_path.as_ref() else {
                continue;
            };
            control.check().map_err(|_| AppleStagingError::Cancelled)?;
            let resource = scan
                .resources
                .iter()
                .find(|resource| resource.media_path == *source_path);
            let item = stage_one_apple_resource(
                entry.relative_path.clone(),
                media_ref.stem.clone(),
                source_path,
                media_ref.sidecar_path.as_deref(),
                resource,
                sort_order,
                &scan.root,
                media_root,
                limits,
                owned,
            )?;
            warnings.extend(item.warnings.iter().cloned());
            media.push(item);
            sort_order += 1;
        }
    }
    Ok(warnings)
}

#[allow(clippy::too_many_arguments)]
fn stage_one_apple_resource(
    entry_relative_path: PathBuf,
    source_stem: String,
    source_path: &Path,
    sidecar_path: Option<&Path>,
    resource: Option<&crate::import_apple_journal::AppleJournalResource>,
    sort_order: i64,
    export_root: &Path,
    media_root: &Path,
    limits: AppleStagingLimits,
    owned: &mut Vec<PathBuf>,
) -> Result<AppleStagedMedia, AppleStagingError> {
    crate::import_apple_journal::assert_regular_file_for_read(source_path).map_err(|e| {
        AppleStagingError::Io {
            message: format!("source {}: {e}", source_path.display()),
        }
    })?;
    reject_post_scan_source_swap(export_root, source_path)?;

    let source_file_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unnamed")
        .to_string();
    let ext = apple_media_extension(&source_file_name);
    let mime = crate::ops::media::mime_from_ext(&ext).to_string();
    let media_id = uuid::Uuid::new_v4().to_string();
    if !is_safe_component(&media_id) || !is_safe_component(&ext) {
        return Err(AppleStagingError::Io {
            message: format!("unsafe staged media id or extension: {media_id}/{ext}"),
        });
    }

    let dest = media_root.join(format!("{media_id}.{ext}"));
    if !dest.starts_with(media_root) {
        return Err(AppleStagingError::Io {
            message: format!(
                "media path {} would escape media root {}",
                dest.display(),
                media_root.display()
            ),
        });
    }

    let (byte_len, sha256) = stream_copy_original(export_root, source_path, &dest)?;
    owned.push(dest.clone());
    if let Some(resource) = resource {
        if sha256 != resource.sha256 || byte_len != resource.byte_len {
            return Err(AppleStagingError::Io {
                message: format!(
                    "hash mismatch for {}: expected {} ({} bytes), got {sha256} ({byte_len} bytes)",
                    source_path.display(),
                    resource.sha256,
                    resource.byte_len
                ),
            });
        }
    }

    // Apply the user's configured image compression — the same preset a normal
    // editor insert uses. Deliberately AFTER the source-hash verification
    // above, so integrity is still checked against the original bytes:
    // `sha256` stays the source-provenance hash, while `mime` / `dest` /
    // `byte_len` describe what actually landed on disk. Videos are handled
    // separately by the background compression queue after the import commits.
    let mut mime = mime;
    let mut dest = dest;
    let mut byte_len = byte_len;
    if let Some(recompressed) = recompress_staged_image(&dest, &mime, &ext, limits.compression) {
        // The rewrite may have changed the extension (PNG → JPEG), so the path
        // recorded as owned must follow it or cleanup would miss the new file
        // and warn about the deleted one.
        if let Some(slot) = owned.iter_mut().find(|path| **path == dest) {
            *slot = recompressed.path.clone();
        }
        dest = recompressed.path;
        mime = recompressed.mime;
        byte_len = recompressed.byte_len;
    }

    let mut item_warnings = Vec::new();
    let insertion_mode = AppleStagedInsertionMode::Attached;
    if !(mime.starts_with("image/") || mime.starts_with("video/") || mime.starts_with("audio/")) {
        item_warnings.push(apple_staging_warning(
            AppleStagingWarningKind::UnknownReferencedAttachment,
            &media_id,
            &source_stem,
            format!(
                "referenced file '{source_file_name}' has no native editor type; kept as an attachment"
            ),
        ));
    }

    let exif = if mime.starts_with("image/") {
        crate::utils::exif::extract_exif(&dest).ok()
    } else {
        None
    };

    let sidecar_meta = sidecar_path.and_then(|path| {
        read_apple_sidecar_json(export_root, path)
            .ok()
            .and_then(|json| {
                let embedded = exif.as_ref().and_then(|data| {
                    data.date
                        .map(|unix| crate::import_apple_journal::AppleEmbeddedCapture {
                            unix_seconds: unix as f64,
                        })
                });
                crate::import_apple_journal::parse_apple_resource_metadata(&json, embedded).ok()
            })
    });

    if let Some(meta) = sidecar_meta.as_ref() {
        for warning in &meta.warnings {
            if warning.kind
                == crate::import_apple_journal::AppleResourceWarningKind::CaptureDateDisagreement
            {
                item_warnings.push(apple_staging_warning(
                    AppleStagingWarningKind::CaptureDateDisagreement,
                    &media_id,
                    &source_stem,
                    warning.message.clone(),
                ));
            }
        }
    }

    let (capture_unix, capture_provenance) =
        if let Some(unix) = sidecar_meta.as_ref().and_then(|meta| meta.date_unix) {
            (
                Some(unix.round() as i64),
                AppleCaptureDateProvenance::Sidecar,
            )
        } else if let Some(date) = exif.as_ref().and_then(|data| data.date) {
            (Some(date), AppleCaptureDateProvenance::Exif)
        } else {
            (None, AppleCaptureDateProvenance::None)
        };

    let (width, height) = apple_image_dimensions(&dest, &mime, exif.as_ref());
    let (thumbnail_path, thumb_warning) =
        apple_maybe_thumbnail(media_root, &media_id, &mime, &dest, owned);
    if let Some(warning) = thumb_warning {
        item_warnings.push(apple_staging_warning(
            warning,
            &media_id,
            &source_stem,
            match warning {
                AppleStagingWarningKind::NoThumbnail => {
                    format!("no thumbnail generated for {mime}; original bytes were kept")
                }
                AppleStagingWarningKind::UnsupportedDecode => {
                    format!("could not decode {mime} for a thumbnail; original bytes were kept")
                }
                _ => String::from("thumbnail warning"),
            },
        ));
    }

    let exceeds_photo_upload_limit = mime.starts_with("image/")
        && limits
            .photo_upload_bytes
            .is_some_and(|cap| cap >= 0 && byte_len > cap as u64);
    let exceeds_video_upload_limit = mime.starts_with("video/")
        && limits
            .video_upload_bytes
            .is_some_and(|cap| cap >= 0 && byte_len > cap as u64);
    if exceeds_photo_upload_limit {
        item_warnings.push(apple_staging_warning(
            AppleStagingWarningKind::ExceedsPhotoUploadLimit,
            &media_id,
            &source_stem,
            format!(
                "stored file is {byte_len} bytes after compression, above the configured photo upload cap; imported locally with upload still pending"
            ),
        ));
    }
    if exceeds_video_upload_limit {
        item_warnings.push(apple_staging_warning(
            AppleStagingWarningKind::ExceedsVideoUploadLimit,
            &media_id,
            &source_stem,
            format!(
                "stored file is {byte_len} bytes, above the configured video upload cap; imported locally with upload still pending"
            ),
        ));
    }

    Ok(AppleStagedMedia {
        media_id,
        entry_relative_path,
        source_stem,
        source_file_name,
        mime,
        sha256,
        byte_len,
        sort_order,
        insertion_mode,
        storage_path: dest,
        thumbnail_path,
        width,
        height,
        duration_seconds: None,
        capture_unix,
        capture_provenance,
        exif_latitude: exif.as_ref().and_then(|data| data.latitude),
        exif_longitude: exif.as_ref().and_then(|data| data.longitude),
        exceeds_photo_upload_limit,
        exceeds_video_upload_limit,
        warnings: item_warnings,
    })
}

fn apple_staging_warning(
    kind: AppleStagingWarningKind,
    media_id: &str,
    source_stem: &str,
    message: impl Into<String>,
) -> AppleStagingWarning {
    AppleStagingWarning {
        kind,
        media_id: Some(media_id.to_string()),
        source_stem: Some(source_stem.to_string()),
        message: message.into(),
    }
}

fn apple_media_extension(file_name: &str) -> String {
    Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 16 && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| String::from("bin"))
}

fn reject_post_scan_source_swap(export_root: &Path, src: &Path) -> Result<(), AppleStagingError> {
    if crate::import_apple_journal::is_leaf_symlink(src) {
        return Err(AppleStagingError::Io {
            message: format!("leaf symlink rejected at stage time: {}", src.display()),
        });
    }
    if crate::import_apple_journal::path_escapes_export_root(export_root, src) {
        return Err(AppleStagingError::Io {
            message: format!(
                "source escapes the export root at stage time: {}",
                src.display()
            ),
        });
    }
    Ok(())
}

fn open_export_source_for_copy(
    export_root: &Path,
    src: &Path,
) -> Result<std::fs::File, AppleStagingError> {
    reject_post_scan_source_swap(export_root, src)?;
    let file = open_source_nofollow(src)?;
    let fd_meta = file.metadata().map_err(|e| AppleStagingError::Io {
        message: format!("fstat {}: {e}", src.display()),
    })?;
    if !fd_meta.is_file() {
        return Err(AppleStagingError::Io {
            message: format!("opened fd is not a regular file: {}", src.display()),
        });
    }
    Ok(file)
}

pub fn open_source_nofollow(src: &Path) -> Result<std::fs::File, AppleStagingError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(src)
            .map_err(|e| AppleStagingError::Io {
                message: format!("open {}: {e}", src.display()),
            })
    }
    #[cfg(not(unix))]
    {
        if crate::import_apple_journal::is_leaf_symlink(src) {
            return Err(AppleStagingError::Io {
                message: format!("leaf symlink rejected at stage time: {}", src.display()),
            });
        }
        std::fs::File::open(src).map_err(|e| AppleStagingError::Io {
            message: format!("open {}: {e}", src.display()),
        })
    }
}

fn stream_copy_original(
    export_root: &Path,
    src: &Path,
    dest: &Path,
) -> Result<(u64, String), AppleStagingError> {
    use std::io::{Read, Write};

    let mut input = open_export_source_for_copy(export_root, src)?;
    let mut output = std::fs::File::create(dest).map_err(|e| AppleStagingError::Io {
        message: format!("create {}: {e}", dest.display()),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = input.read(&mut buf).map_err(|e| AppleStagingError::Io {
            message: format!("read {}: {e}", src.display()),
        })?;
        if n == 0 {
            break;
        }
        output
            .write_all(&buf[..n])
            .map_err(|e| AppleStagingError::Io {
                message: format!("write {}: {e}", dest.display()),
            })?;
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    output.sync_all().map_err(|e| AppleStagingError::Io {
        message: format!("sync {}: {e}", dest.display()),
    })?;
    Ok((total, hex::encode(hasher.finalize())))
}

fn read_apple_sidecar_json(export_root: &Path, path: &Path) -> Result<String, AppleStagingError> {
    use std::io::Read;

    reject_post_scan_source_swap(export_root, path)?;
    let file = open_source_nofollow(path)?;
    let fd_meta = file.metadata().map_err(|e| AppleStagingError::Io {
        message: format!("fstat {}: {e}", path.display()),
    })?;
    if !fd_meta.is_file() {
        return Err(AppleStagingError::Io {
            message: format!(
                "opened sidecar fd is not a regular file: {}",
                path.display()
            ),
        });
    }
    let mut limited =
        file.take(crate::import_apple_journal::MAX_APPLE_JOURNAL_JSON_BYTES.saturating_add(1));
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|e| AppleStagingError::Io {
            message: format!("read {}: {e}", path.display()),
        })?;
    if buf.len() as u64 > crate::import_apple_journal::MAX_APPLE_JOURNAL_JSON_BYTES {
        return Err(AppleStagingError::Io {
            message: format!(
                "sidecar exceeds {} bytes: {}",
                crate::import_apple_journal::MAX_APPLE_JOURNAL_JSON_BYTES,
                path.display()
            ),
        });
    }
    String::from_utf8(buf).map_err(|e| AppleStagingError::Io {
        message: format!("read {}: {e}", path.display()),
    })
}

/// What a staged image looked like after recompression.
struct RecompressedStagedImage {
    path: PathBuf,
    mime: String,
    byte_len: u64,
}

/// Recompress an already-staged image file in place per `mode`, returning the
/// new path / MIME / size when the bytes actually changed.
///
/// Opportunistic like the editor insert path: any read/write failure, a
/// pass-through format (HEIC, SVG), or an already-in-bounds image leaves the
/// staged original untouched and returns `None`. A PNG re-encoded as JPEG gets
/// a new `{media_id}.jpg` path and the old file is removed.
///
/// The rewrite always goes to a sibling `.recompress.tmp` and is `rename`d over
/// the final path. The common case is a JPEG resized to JPEG, i.e. `new_path ==
/// dest`: a plain `fs::write` there would truncate the only copy of the
/// original before the new bytes land, so a mid-write failure (disk full, IO
/// error, kill) would leave a corrupt file behind a `None` return. `rename` on
/// the same directory is atomic, so a failure leaves the original intact and
/// the temp file is removed.
fn recompress_staged_image(
    dest: &Path,
    mime: &str,
    ext: &str,
    mode: crate::utils::image_compression::CompressionMode,
) -> Option<RecompressedStagedImage> {
    if !mime.starts_with("image/") {
        return None;
    }
    let original = match std::fs::read(dest) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!(
                "apple staging: recompress read {} failed: {err}",
                dest.display()
            );
            return None;
        }
    };
    let (bytes, new_mime, new_ext) =
        crate::utils::image_compression::compress_image(&original, mime, ext, mode);
    if bytes == original {
        return None;
    }
    let new_path = if new_ext == ext {
        dest.to_path_buf()
    } else {
        if !is_safe_component(&new_ext) {
            return None;
        }
        dest.with_extension(&new_ext)
    };

    let tmp_path = dest.with_extension(format!("{ext}.recompress.tmp"));
    if let Err(err) = std::fs::write(&tmp_path, &bytes) {
        log::warn!(
            "apple staging: recompress write {} failed: {err}",
            tmp_path.display()
        );
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }
    if let Err(err) = std::fs::rename(&tmp_path, &new_path) {
        log::warn!(
            "apple staging: recompress rename to {} failed: {err}",
            new_path.display()
        );
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }
    if new_path != dest {
        if let Err(err) = std::fs::remove_file(dest) {
            log::warn!(
                "apple staging: remove pre-compression original {} failed: {err}",
                dest.display()
            );
        }
    }
    Some(RecompressedStagedImage {
        path: new_path,
        mime: new_mime,
        byte_len: bytes.len() as u64,
    })
}

fn apple_image_dimensions(
    dest: &Path,
    mime: &str,
    exif: Option<&crate::utils::exif::ExifData>,
) -> (Option<i64>, Option<i64>) {
    if !mime.starts_with("image/") {
        return (None, None);
    }
    let from_exif = exif.and_then(|data| match (data.width, data.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as i64, h as i64)),
        _ => None,
    });
    if let Some(dims) = from_exif {
        return (Some(dims.0), Some(dims.1));
    }
    if !crate::utils::thumbnail::supports_thumbnail(mime) {
        return (None, None);
    }
    match image::ImageReader::open(dest)
        .ok()
        .and_then(|reader| reader.with_guessed_format().ok())
        .and_then(|reader| reader.into_dimensions().ok())
    {
        Some((w, h)) => (Some(w as i64), Some(h as i64)),
        None => (None, None),
    }
}

fn apple_maybe_thumbnail(
    media_root: &Path,
    media_id: &str,
    mime: &str,
    dest: &Path,
    owned: &mut Vec<PathBuf>,
) -> (Option<PathBuf>, Option<AppleStagingWarningKind>) {
    if !mime.starts_with("image/") {
        return (None, None);
    }
    if !crate::utils::thumbnail::supports_thumbnail(mime) {
        return (None, Some(AppleStagingWarningKind::NoThumbnail));
    }
    let bytes = match std::fs::read(dest) {
        Ok(bytes) => bytes,
        Err(_) => return (None, Some(AppleStagingWarningKind::UnsupportedDecode)),
    };
    match crate::utils::thumbnail::generate_thumbnail(
        &bytes,
        crate::utils::thumbnail::DEFAULT_MAX_EDGE,
        crate::utils::thumbnail::DEFAULT_JPEG_QUALITY,
    ) {
        Ok(thumb) => {
            let thumb_path = media_root.join(format!("{media_id}.thumb.jpg"));
            if std::fs::write(&thumb_path, thumb).is_err() {
                return (None, Some(AppleStagingWarningKind::UnsupportedDecode));
            }
            owned.push(thumb_path.clone());
            (Some(thumb_path), None)
        }
        Err(_) => (None, Some(AppleStagingWarningKind::UnsupportedDecode)),
    }
}

fn cleanup_owned_staged_files(paths: &[PathBuf]) {
    for path in paths.iter().rev() {
        if let Err(err) = std::fs::remove_file(path) {
            log::warn!(
                "failed to remove staged Apple media {}: {err}",
                path.display()
            );
        }
    }
}

// ─── Apple Journal folder import (Phase 2 Task 2a) ───────────────────────────

const APPLE_IMPORT_MANIFEST_PREFIX: &str = ".apple-import-";
const APPLE_IMPORT_MANIFEST_SUFFIX: &str = ".manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppleImportManifestFile {
    operation_id: String,
    files: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ApplePreparedEntry {
    pub id: String,
    pub title: Option<String>,
    pub preview_text: String,
    pub content_text: String,
    pub yjs_doc: Vec<u8>,
    pub entry_date: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub location_label: Option<String>,
    pub location_address: Option<String>,
    pub media: Vec<AppleStagedMedia>,
    pub source_identity: String,
    pub source_fingerprint: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ApplePreparedImport {
    pub owned_files: Vec<PathBuf>,
    pub manifest_path: PathBuf,
    pub entries: Vec<ApplePreparedEntry>,
    pub warnings: Vec<ImportWarning>,
    pub resources_referenced: u64,
    pub resources_missing: u64,
    pub resources_unsupported: u64,
    pub resources_unreferenced: u64,
}

const APPLE_SOURCE_CHANGED_ERR: &str = "Apple Journal source changed since preview";
const APPLE_DATE_POLICY: &str = "html_visible";
const APPLE_DATE_PRECISION: &str = "date_only";

fn apple_conversion_timezone(options: Option<&AppleJournalImportOptions>) -> String {
    options
        .and_then(|opts| opts.conversion_timezone.as_deref())
        .map(str::trim)
        .filter(|tz| !tz.is_empty())
        .unwrap_or("system-local")
        .to_string()
}

fn reject_fatal_apple_scan(
    scan: &crate::import_apple_journal::AppleJournalFolder,
) -> Result<(), String> {
    let fatal = scan.errors.iter().any(|err| {
        !matches!(
            err.kind,
            crate::import_apple_journal::AppleJournalErrorKind::CorruptSidecar
        )
    });
    if !fatal {
        return Ok(());
    }
    let first = scan
        .errors
        .iter()
        .find(|err| {
            !matches!(
                err.kind,
                crate::import_apple_journal::AppleJournalErrorKind::CorruptSidecar
            )
        })
        .map(|err| err.message.clone())
        .unwrap_or_else(|| "invalid Apple Journal export".to_string());
    Err(format!("Apple Journal preflight: {first}"))
}

fn apple_export_source_hash(
    scan: &crate::import_apple_journal::AppleJournalFolder,
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hasher.update(b"apple-journal-preview-v1\0");
    let mut fingerprints = Vec::with_capacity(scan.entries.len());
    for entry in &scan.entries {
        fingerprints.push(
            crate::import_apple_journal::fingerprint_apple_journal_entry(
                entry,
                &scan.resources,
                &scan.root,
            )?,
        );
    }
    fingerprints.sort();
    for fingerprint in fingerprints {
        hasher.update(fingerprint.as_bytes());
        hasher.update(b"\0");
    }
    let mut resource_hashes: Vec<&str> = scan
        .resources
        .iter()
        .map(|resource| resource.sha256.as_str())
        .collect();
    resource_hashes.sort_unstable();
    for digest in resource_hashes {
        hasher.update(digest.as_bytes());
        hasher.update(b"\0");
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn preview_apple_journal_folder(
    control: TransferControl<'_>,
    state: &AppState,
    src: &str,
    options: Option<&AppleJournalImportOptions>,
) -> Result<AppleJournalImportPreview, String> {
    control.report(8, "reading");
    let scan = crate::import_apple_journal::scan_apple_journal_folder(src)
        .map_err(|e| format!("Apple Journal preflight: {e}"))?;
    reject_fatal_apple_scan(&scan)?;

    control.report(45, "reading");
    let limits = apple_staging_limits_from_settings(state);
    let conversion_timezone = apple_conversion_timezone(options);
    let (warnings, counts) = account_apple_preview(&scan, limits, &conversion_timezone)?;
    let source_hash = apple_export_source_hash(&scan)?;

    control.report(100, "done");
    Ok(AppleJournalImportPreview {
        source_hash,
        conversion_timezone,
        date_policy: APPLE_DATE_POLICY.to_string(),
        date_precision: APPLE_DATE_PRECISION.to_string(),
        clock_is_synthetic: true,
        entries: counts.entries,
        resources_referenced: counts.resources_referenced,
        resources_would_import: counts.resources_would_import,
        resources_missing: counts.resources_missing,
        resources_unsupported: counts.resources_unsupported,
        resources_unreferenced: counts.resources_unreferenced,
        warnings,
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct ApplePreviewCounts {
    entries: u64,
    resources_referenced: u64,
    resources_would_import: u64,
    resources_missing: u64,
    resources_unsupported: u64,
    resources_unreferenced: u64,
}

// TODO(later): the exceeds-upload-limit warnings below are computed from the
// ORIGINAL resource bytes, but the import now compresses photos first, so the
// review modal can warn about a photo that ends up under the cap. Estimating
// the post-compression size here would mean decoding every image twice. See
// docs/LATER.md.
fn account_apple_preview(
    scan: &crate::import_apple_journal::AppleJournalFolder,
    limits: AppleStagingLimits,
    conversion_timezone: &str,
) -> Result<(Vec<ImportWarning>, ApplePreviewCounts), String> {
    let imported_at = now_unix();
    let mut warnings = Vec::new();
    let mut missing = 0u64;
    let mut would_import = 0u64;
    let mut unsupported = 0u64;

    for entry in &scan.entries {
        let source_name = entry
            .relative_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("entry.html");
        let resolved = crate::import_apple_journal::resolve_apple_entry_date(
            &entry.raw_html,
            source_name,
            &chrono::Local,
            conversion_timezone,
            imported_at,
        );
        for warning in &resolved.warnings {
            warnings.push(ImportWarning::new(
                warning.kind.as_import_kind(),
                warning.message.clone(),
            ));
        }

        for media_ref in &entry.media_refs {
            if media_ref.media_path.is_none() {
                missing += 1;
                warnings.push(ImportWarning::new(
                    "missing_resource",
                    "a referenced resource is missing from the export",
                ));
                continue;
            }
            let Some(source_path) = media_ref.media_path.as_ref() else {
                continue;
            };
            let resource = scan
                .resources
                .iter()
                .find(|item| item.media_path == *source_path);
            let file_name = source_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("unnamed");
            let ext = apple_media_extension(file_name);
            let mime = crate::ops::media::mime_from_ext(&ext);
            let byte_len = resource.map(|item| item.byte_len).unwrap_or(0);

            if mime.starts_with("image/")
                || mime.starts_with("video/")
                || mime.starts_with("audio/")
            {
                would_import += 1;
            } else {
                would_import += 1;
                unsupported += 1;
                warnings.push(ImportWarning::new(
                    "unknown_referenced_attachment",
                    "a referenced file has no native editor type; it will be kept as an attachment",
                ));
            }

            if mime == "image/heic" || mime == "image/heif" {
                // TODO(later): non-macOS HEIC decode/thumbnail. macOS WKWebView
                // can display original bytes; other platforms need a decode
                // path. See docs/LATER.md.
                warnings.push(ImportWarning::new(
                    "unsupported_decode",
                    "HEIC/HEIF may not display on every platform; original bytes are kept",
                ));
            }
            if mime.starts_with("image/") && !crate::utils::thumbnail::supports_thumbnail(mime) {
                warnings.push(ImportWarning::new(
                    "no_thumbnail",
                    "no thumbnail can be generated for this image type; original bytes are kept",
                ));
            }

            if mime.starts_with("image/")
                && limits
                    .photo_upload_bytes
                    .is_some_and(|cap| cap >= 0 && byte_len > cap as u64)
            {
                warnings.push(ImportWarning::new(
                    "exceeds_photo_upload_limit",
                    "an original image exceeds the configured photo upload cap; it will import locally",
                ));
            }
            if mime.starts_with("video/")
                && limits
                    .video_upload_bytes
                    .is_some_and(|cap| cap >= 0 && byte_len > cap as u64)
            {
                warnings.push(ImportWarning::new(
                    "exceeds_video_upload_limit",
                    "an original video exceeds the configured video upload cap; it will import locally",
                ));
            }
        }

        let built = crate::import_apple_journal_yjs::build_apple_entry_yjs(
            &entry.raw_html,
            |_, _| None,
        )
        .map_err(|e| match e {
            crate::import_apple_journal_yjs::AppleYjsError::DocumentTooLarge { bytes, max_bytes } => {
                format!(
                    "Apple Journal preflight: Yjs document exceeds maximum allowed size ({max_bytes} bytes), got {bytes}"
                )
            }
        })?;
        for warning in &built.warnings {
            warnings.push(ImportWarning::with_feature(
                warning.kind.as_import_kind(),
                warning.message.clone(),
                warning.feature.clone(),
            ));
        }
    }

    if !scan.unreferenced_resources.is_empty() {
        warnings.push(ImportWarning::new(
            "unreferenced_resource",
            format!(
                "{} unreferenced resource(s) are present and must be reviewed",
                scan.unreferenced_resources.len()
            ),
        ));
    }

    Ok((
        warnings,
        ApplePreviewCounts {
            entries: scan.entries.len() as u64,
            resources_referenced: scan.entries.iter().map(|e| e.media_refs.len() as u64).sum(),
            resources_would_import: would_import,
            resources_missing: missing,
            resources_unsupported: unsupported,
            resources_unreferenced: scan.unreferenced_resources.len() as u64,
        },
    ))
}

fn import_apple_journal_folder(
    env: ImportEnv<'_>,
    job: ImportJob<'_>,
    src: &str,
    journal_id: Option<&str>,
    options: Option<&AppleJournalImportOptions>,
) -> Result<(ImportSummary, Vec<VideoToCompress>), String> {
    let ImportEnv {
        media_root,
        control,
        transcode_videos,
        ..
    } = env;
    let vault = job.vault;
    if job.mode == ImportMode::ReplaceAll {
        return Err("Apple Journal import is merge-only; ReplaceAll is not supported".to_string());
    }

    control.report(8, "reading");

    with_vault(vault, |conn| resolve_import_journal_id(conn, journal_id))?;

    // Held for the whole import so the unlock-time reaper never deletes this
    // operation's manifest or staged files while they are still in use.
    let _gate = APPLE_IMPORT_GATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // No vault check: the import below writes into this same connection.
    reap_stale_apple_import_manifests(vault, media_root, |_| true);
    let limits = apple_staging_limits_from_settings(vault);
    let prepared = prepare_apple_journal_import_checked(
        Path::new(src),
        media_root,
        limits,
        options.and_then(|opts| opts.expected_source_hash.as_deref()),
        &apple_conversion_timezone(options),
        control,
    )?;

    control.report(55, "writing");
    let mut videos = Vec::new();
    let persist_result = control.check().and_then(|()| {
        with_vault(vault, |conn| {
            let journal = resolve_import_journal_id(conn, journal_id)?;
            persist_apple_journal_import(conn, &journal, &prepared, transcode_videos, &mut videos)
        })
    });
    match persist_result {
        Ok(summary) => {
            control.report(100, "done");
            Ok((summary, videos))
        }
        Err(err) => {
            cleanup_apple_import_operation(&prepared);
            Err(err)
        }
    }
}

fn apple_staging_limits_from_settings(vault: &dyn VaultAccess) -> AppleStagingLimits {
    with_vault(vault, |conn| {
        Ok(AppleStagingLimits {
            photo_upload_bytes: db::get_media_max_photo_upload_bytes(conn).ok(),
            video_upload_bytes: db::get_media_max_video_upload_bytes(conn).ok(),
            compression: crate::ops::media::resolve_compression_mode(conn),
        })
    })
    .unwrap_or_default()
}

pub(crate) fn is_apple_import_manifest(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.starts_with(APPLE_IMPORT_MANIFEST_PREFIX)
                && name.ends_with(APPLE_IMPORT_MANIFEST_SUFFIX)
        })
}

pub(crate) fn cleanup_apple_import_operation(prepared: &ApplePreparedImport) {
    cleanup_owned_staged_files(&prepared.owned_files);
}

fn is_safe_apple_reap_target(media_root: &Path, path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    !crate::import_apple_journal::path_escapes_export_root(media_root, path)
}

/// Serialises Apple Journal imports against the unlock-time reaper. The
/// reaper has no notion of age: it reaps every manifest it finds (sparing only
/// files a committed `media` row references), so it must never run while an
/// import owns one. Lock order: this gate, then the `AppState` DB lock.
static APPLE_IMPORT_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Best-effort post-unlock sweep of crash leftovers from an interrupted Apple
/// Journal import. Skips when an import is in progress and only logs errors,
/// so it can never fail or block an unlock. Must not be called while holding
/// the `AppState` DB lock (the reaper takes it). `is_vault` is
/// [`is_vault_on_disk`]; tests run on in-memory vaults.
pub fn reap_stale_apple_import_manifests_on_unlock(
    state: &AppState,
    media_root: &Path,
    is_vault: impl Fn(&rusqlite::Connection) -> bool,
) {
    let _gate = match APPLE_IMPORT_GATE.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            log::info!("apple import: unlock reaper skipped, an import is in progress");
            return;
        }
    };
    reap_stale_apple_import_manifests(state, media_root, is_vault);
}

/// Delete leftover `.apple-import-*.manifest.json` files and the staged
/// regular files they list, but only after verifying each path is a regular
/// file directly in `media_root`, spelled as the import wrote it. Never follows
/// or deletes escaping paths.
///
/// A manifest can outlive a committed import (crash between commit and its
/// removal), so a listed file that a `media` row references is a live
/// original and is kept. If that DB check fails or `is_vault` says no, the file
/// is kept and so is the manifest, for a later retry. Takes the DB lock briefly per manifest
/// and never across the unlinks; callers hold `APPLE_IMPORT_GATE`, not the
/// DB lock.
pub(crate) fn reap_stale_apple_import_manifests(
    vault: &dyn VaultAccess,
    media_root: &Path,
    is_vault: impl Fn(&rusqlite::Connection) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(media_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_apple_import_manifest(&path) {
            continue;
        }
        if !is_safe_apple_reap_target(media_root, &path) {
            continue;
        }
        let mut resolved = true;
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(manifest) = serde_json::from_slice::<AppleImportManifestFile>(&bytes) {
                resolved = reap_apple_manifest_files(vault, media_root, &manifest.files, &is_vault);
            }
        }
        if !resolved {
            log::warn!(
                "apple import: kept manifest {} for a later retry",
                path.display()
            );
            continue;
        }
        if let Err(err) = std::fs::remove_file(&path) {
            log::warn!(
                "failed to reap Apple import manifest {}: {err}",
                path.display()
            );
        }
    }
}

/// Delete the unreferenced safe files of one manifest. Returns `true` when
/// every listed file is resolved: deleted, referenced by `media`, or not a
/// safe target (missing, symlink, escaping, another spelling of a path) and so
/// never ours to delete.
fn reap_apple_manifest_files(
    vault: &dyn VaultAccess,
    media_root: &Path,
    files: &[String],
    is_vault: impl Fn(&rusqlite::Connection) -> bool,
) -> bool {
    let candidates: Vec<&Path> = files
        .iter()
        .map(Path::new)
        .filter(|file| is_plain_child(media_root, file))
        .filter(|file| is_safe_apple_reap_target(media_root, file))
        .collect();
    if candidates.is_empty() {
        return true;
    }
    let live = with_vault(vault, |conn| {
        if !is_vault(conn) {
            return Ok(None);
        }
        live_media_files(conn)
            .map(Some)
            .map_err(|e| format!("media check failed: {e}"))
    });
    let live = match live {
        Ok(Some(live)) => live,
        Ok(None) => return false,
        Err(err) => {
            log::warn!("apple import: reaper kept its files: {err}");
            return false;
        }
    };
    let deletable = candidates.into_iter().filter(|file| !live.contains(file));
    let mut resolved = true;
    for file in deletable {
        if let Err(err) = std::fs::remove_file(file) {
            log::warn!(
                "failed to reap leftover Apple media {}: {err}",
                file.display()
            );
            resolved = false;
        }
    }
    resolved
}

fn write_apple_import_manifest(
    media_root: &Path,
    owned_files: &[PathBuf],
) -> Result<PathBuf, String> {
    let operation_id = uuid::Uuid::new_v4().to_string();
    let manifest_path = media_root.join(format!(
        "{APPLE_IMPORT_MANIFEST_PREFIX}{operation_id}{APPLE_IMPORT_MANIFEST_SUFFIX}"
    ));
    let payload = AppleImportManifestFile {
        operation_id,
        files: owned_files
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    };
    let json = serde_json::to_vec(&payload).map_err(|e| format!("encode apple manifest: {e}"))?;
    std::fs::write(&manifest_path, json)
        .map_err(|e| format!("write apple manifest {}: {e}", manifest_path.display()))?;
    Ok(manifest_path)
}

fn prepare_apple_journal_import_checked(
    src: &Path,
    media_root: &Path,
    limits: AppleStagingLimits,
    expected_source_hash: Option<&str>,
    conversion_timezone: &str,
    control: TransferControl<'_>,
) -> Result<ApplePreparedImport, String> {
    let scan = crate::import_apple_journal::scan_apple_journal_folder(src)
        .map_err(|e| format!("Apple Journal preflight: {e}"))?;
    reject_fatal_apple_scan(&scan)?;

    if let Some(expected) = expected_source_hash {
        let actual = apple_export_source_hash(&scan)?;
        if actual != expected {
            return Err(APPLE_SOURCE_CHANGED_ERR.to_string());
        }
    }

    let staged =
        stage_apple_resources(&scan, media_root, limits, control).map_err(|e| match e {
            AppleStagingError::Cancelled => e.to_string(),
            AppleStagingError::Io { .. } => format!("Apple Journal staging: {e}"),
        })?;

    let mut owned_files: Vec<PathBuf> = Vec::new();
    for item in &staged.media {
        owned_files.push(item.storage_path.clone());
        if let Some(thumb) = &item.thumbnail_path {
            owned_files.push(thumb.clone());
        }
    }
    let manifest_path = match write_apple_import_manifest(media_root, &owned_files) {
        Ok(path) => path,
        Err(err) => {
            cleanup_owned_staged_files(&owned_files);
            return Err(err);
        }
    };

    match prepare_apple_entries(&scan, &staged, conversion_timezone, control) {
        Ok((entries, mut warnings, missing)) => {
            if !scan.unreferenced_resources.is_empty() {
                warnings.push(ImportWarning::new(
                    "unreferenced_resource",
                    format!(
                        "{} unreferenced resource(s) are retained in the source archive and were not assigned to an entry",
                        scan.unreferenced_resources.len()
                    ),
                ));
            }
            let unsupported = staged
                .media
                .iter()
                .filter(|m| {
                    !m.mime.starts_with("image/")
                        && !m.mime.starts_with("video/")
                        && !m.mime.starts_with("audio/")
                })
                .count() as u64;
            Ok(ApplePreparedImport {
                owned_files,
                manifest_path,
                entries,
                warnings,
                resources_referenced: scan.entries.iter().map(|e| e.media_refs.len() as u64).sum(),
                resources_missing: missing,
                resources_unsupported: unsupported,
                resources_unreferenced: scan.unreferenced_resources.len() as u64,
            })
        }
        Err(err) => {
            cleanup_owned_staged_files(&owned_files);
            Err(err)
        }
    }
}

fn prepare_apple_entries(
    scan: &crate::import_apple_journal::AppleJournalFolder,
    staged: &AppleStagedResources,
    conversion_timezone: &str,
    control: TransferControl<'_>,
) -> Result<(Vec<ApplePreparedEntry>, Vec<ImportWarning>, u64), String> {
    use crate::import_apple_journal_yjs::{
        build_apple_entry_yjs_with_provenance, AppleJournalProvenance, AppleJournalResourceRecord,
        AppleMediaResolve, AppleYjsError,
    };

    let imported_at = now_unix();
    let mut warnings = Vec::new();
    let mut missing = 0u64;
    let mut prepared = Vec::with_capacity(scan.entries.len());

    for staging_warning in &staged.warnings {
        warnings.push(ImportWarning::new(
            staging_warning.kind.as_import_kind(),
            staging_warning.message.clone(),
        ));
    }

    for entry in &scan.entries {
        control.check()?;
        let source_name = entry
            .relative_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("entry.html");
        let resolved = crate::import_apple_journal::resolve_apple_entry_date(
            &entry.raw_html,
            source_name,
            &chrono::Local,
            conversion_timezone,
            imported_at,
        );
        for warning in &resolved.warnings {
            warnings.push(ImportWarning::new(
                warning.kind.as_import_kind(),
                warning.message.clone(),
            ));
        }

        let entry_media: Vec<AppleStagedMedia> = staged
            .media
            .iter()
            .filter(|item| item.entry_relative_path == entry.relative_path)
            .cloned()
            .collect();

        let mut ids_by_src: std::collections::HashMap<String, std::collections::VecDeque<String>> =
            std::collections::HashMap::new();
        let mut staged_iter = entry_media.iter();
        for media_ref in &entry.media_refs {
            if media_ref.media_path.is_none() {
                missing += 1;
                warnings.push(ImportWarning::new(
                    "missing_resource",
                    format!("referenced resource is missing: {}", media_ref.src),
                ));
                continue;
            }
            if let Some(item) = staged_iter.next() {
                ids_by_src
                    .entry(media_ref.src.clone())
                    .or_default()
                    .push_back(item.media_id.clone());
            }
        }

        let (visits, native_location, sidecar_records, source_dates, unknown_fields) =
            collect_apple_entry_provenance(entry, &resolved, scan)?;

        let provenance = AppleJournalProvenance {
            raw_html: entry.raw_html.clone(),
            sidecars: sidecar_records,
            original_relative_names: entry.media_refs.iter().map(|r| r.src.clone()).collect(),
            unknown_fields,
            source_dates,
            resources: entry_media
                .iter()
                .map(|item| AppleJournalResourceRecord {
                    relative_name: item.source_file_name.clone(),
                    sha256: item.sha256.clone(),
                    media_id: Some(item.media_id.clone()),
                })
                .collect(),
            visits,
            native_location: native_location.clone(),
        };

        let built = build_apple_entry_yjs_with_provenance(&entry.raw_html, |_, src| {
            if ids_by_src
                .get_mut(src)
                .and_then(|queue| queue.pop_front())
                .is_some()
            {
                AppleMediaResolve::Attached
            } else {
                AppleMediaResolve::Missing
            }
        }, &provenance)
        .map_err(|e| match e {
            AppleYjsError::DocumentTooLarge { bytes, max_bytes } => {
                format!("Apple Journal preflight: Yjs document exceeds maximum allowed size ({max_bytes} bytes), got {bytes}")
            }
        })?;

        for warning in &built.warnings {
            warnings.push(ImportWarning::with_feature(
                warning.kind.as_import_kind(),
                warning.message.clone(),
                warning.feature.clone(),
            ));
        }

        let entry_date = resolved.entry_date_unix.unwrap_or(resolved.imported_at);
        prepared.push(ApplePreparedEntry {
            id: uuid::Uuid::new_v4().to_string(),
            title: entry.title.clone(),
            preview_text: built.preview_text,
            content_text: built.content_text,
            yjs_doc: built.update,
            entry_date,
            created_at: resolved.created_at,
            updated_at: resolved.updated_at,
            latitude: native_location.as_ref().map(|loc| loc.latitude),
            longitude: native_location.as_ref().map(|loc| loc.longitude),
            location_label: native_location.as_ref().and_then(|loc| loc.label.clone()),
            location_address: native_location.as_ref().and_then(|loc| loc.address.clone()),
            media: entry_media,
            source_identity: crate::import_apple_journal::apple_source_identity(
                &entry.relative_path,
            ),
            source_fingerprint: crate::import_apple_journal::fingerprint_apple_journal_entry(
                entry,
                &scan.resources,
                &scan.root,
            )?,
        });
    }

    Ok((prepared, warnings, missing))
}

fn collect_apple_entry_provenance(
    entry: &crate::import_apple_journal::AppleJournalEntry,
    resolved: &crate::import_apple_journal::AppleResolvedEntryDate,
    scan: &crate::import_apple_journal::AppleJournalFolder,
) -> Result<
    (
        Vec<crate::import_apple_journal_yjs::AppleJournalVisitRecord>,
        Option<crate::import_apple_journal::AppleNativeLocation>,
        Vec<crate::import_apple_journal_yjs::AppleJournalSidecarRecord>,
        Vec<crate::import_apple_journal_yjs::AppleJournalSourceDateRecord>,
        Vec<crate::import_apple_journal_yjs::AppleJournalUnknownFieldRecord>,
    ),
    String,
> {
    use crate::import_apple_journal_yjs::{
        AppleJournalSidecarRecord, AppleJournalSourceDateRecord, AppleJournalUnknownFieldRecord,
        AppleJournalVisitRecord,
    };
    let export_root = &scan.root;

    let mut visits = Vec::new();
    let mut sidecars = Vec::new();
    let mut source_dates = Vec::new();
    let mut map_visits = Vec::new();

    if let Some(raw) = &resolved.header_date_raw {
        source_dates.push(AppleJournalSourceDateRecord {
            kind: "html_header".to_string(),
            relative_name: entry.relative_path.to_string_lossy().into_owned(),
            value: raw.clone(),
        });
    }
    if let Some(raw) = &resolved.filename_date_raw {
        source_dates.push(AppleJournalSourceDateRecord {
            kind: "filename".to_string(),
            relative_name: entry.relative_path.to_string_lossy().into_owned(),
            value: raw.clone(),
        });
    }

    for media_ref in &entry.media_refs {
        let Some(sidecar_path) = media_ref.sidecar_path.as_ref() else {
            continue;
        };
        let json = read_apple_sidecar_json(export_root, sidecar_path).map_err(|e| {
            format!(
                "Apple Journal preflight: sidecar {}: {e}",
                sidecar_path.display()
            )
        })?;
        let relative_name = sidecar_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sidecar.json")
            .to_string();
        if let Ok(meta) = crate::import_apple_journal::parse_apple_resource_metadata(&json, None) {
            if let Some(raw) = &meta.date_raw {
                source_dates.push(AppleJournalSourceDateRecord {
                    kind: "sidecar".to_string(),
                    relative_name: relative_name.clone(),
                    value: raw.clone(),
                });
            }
            for visit in &meta.visits {
                map_visits.push(visit.clone());
                visits.push(AppleJournalVisitRecord {
                    media_src: media_ref.src.clone(),
                    relative_name: relative_name.clone(),
                    place_name: visit.place_name.clone(),
                    latitude: visit.latitude,
                    longitude: visit.longitude,
                    city: visit.city.clone(),
                    type_of_place: visit.type_of_place.clone(),
                });
            }
        }
        sidecars.push(AppleJournalSidecarRecord {
            relative_name,
            json,
        });
    }

    let native_location =
        crate::import_apple_journal::first_valid_apple_native_location(&map_visits);

    let mut unknown_fields = Vec::new();
    for key in &scan.unknown_sidecar_keys {
        let belongs = entry.media_refs.iter().any(|media| {
            media.sidecar_path.as_ref().is_some_and(|path| {
                path.ends_with(&key.relative_path)
                    || path.file_name() == key.relative_path.file_name()
            })
        });
        if belongs {
            unknown_fields.push(AppleJournalUnknownFieldRecord {
                relative_name: key.relative_path.to_string_lossy().into_owned(),
                key: key.key.clone(),
            });
        }
    }
    for card in &scan.unknown_cards {
        if card.relative_path == entry.relative_path {
            unknown_fields.push(AppleJournalUnknownFieldRecord {
                relative_name: card.relative_path.to_string_lossy().into_owned(),
                key: card.asset_type.clone(),
            });
        }
    }

    Ok((
        visits,
        native_location,
        sidecars,
        source_dates,
        unknown_fields,
    ))
}

/// Commit a prepared Apple Journal import.
///
/// With `transcode_videos`, `videos` collects every staged video that actually
/// landed. The rows are flagged `awaiting_compression` inside the transaction
/// (holding the original out of cloud upload) exactly as `pick_video` does, and
/// the app compresses them after the commit.
pub(crate) fn persist_apple_journal_import(
    conn: &rusqlite::Connection,
    journal_id: &str,
    prepared: &ApplePreparedImport,
    transcode_videos: bool,
    videos: &mut Vec<VideoToCompress>,
) -> Result<ImportSummary, String> {
    let video_mode = crate::ops::media::resolve_video_compression_mode(conn);
    let compress_videos = transcode_videos && video_mode.preset_name().is_some();
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("begin apple import transaction: {e}"))?;

    let mut imported = 0u64;
    let mut skipped_exact = 0u64;
    let mut source_changed = 0u64;
    let mut resources_imported = 0u64;
    let mut warnings = prepared.warnings.clone();
    let mut leftover_files: Vec<PathBuf> = Vec::new();

    for entry in &prepared.entries {
        if db::find_apple_import_by_fingerprint(&tx, journal_id, &entry.source_fingerprint)
            .map_err(|e| format!("lookup apple fingerprint: {e}"))?
            .is_some()
        {
            // Exact retry: skip. Never replace the committed row (edited or locked).
            skipped_exact += 1;
            leftover_files.extend(apple_entry_owned_files(entry));
            continue;
        }

        let priors =
            db::find_apple_import_by_source_identity(&tx, journal_id, &entry.source_identity)
                .map_err(|e| format!("lookup apple source identity: {e}"))?;
        if !priors.is_empty() {
            // Changed source: always insert a distinct entry. Never merge into
            // or replace the prior row, even when that row is unlocked.
            // TODO(later): reconcile a changed source with the existing local
            // entry instead of always inserting a distinct row. See docs/LATER.md.
            source_changed += 1;
            warnings.push(ImportWarning::new(
                "source_changed",
                format!(
                    "source entry changed; created a distinct entry instead of replacing ({})",
                    entry.source_identity
                ),
            ));
        }

        db::insert_apple_imported_entry(
            &tx,
            db::AppleImportedEntryParams {
                id: &entry.id,
                journal_id,
                title: entry.title.as_deref(),
                preview_text: Some(entry.preview_text.as_str()).filter(|s| !s.is_empty()),
                content_text: Some(entry.content_text.as_str()).filter(|s| !s.is_empty()),
                entry_date: entry.entry_date,
                created_at: entry.created_at,
                updated_at: entry.updated_at,
                latitude: entry.latitude,
                longitude: entry.longitude,
                location_label: entry.location_label.as_deref(),
                location_address: entry.location_address.as_deref(),
                yjs_doc: Some(entry.yjs_doc.as_slice()),
            },
        )
        .map_err(|e| format!("insert apple entry: {e}"))?;
        db::mark_entry_pending(&tx, &entry.id)
            .map_err(|e| format!("queue apple entry for sync: {e}"))?;

        for media in &entry.media {
            db::insert_apple_imported_media(
                &tx,
                db::AppleImportedMediaParams {
                    id: &media.media_id,
                    entry_id: &entry.id,
                    file_name: &apple_stored_file_name(media),
                    file_type: &media.mime,
                    storage_path: &media.storage_path.to_string_lossy(),
                    thumbnail_path: media.thumbnail_path.as_ref().and_then(|p| p.to_str()),
                    file_size: Some(media.byte_len as i64),
                    sort_order: media.sort_order,
                    insertion_mode: media.insertion_mode.as_str(),
                    width: media.width,
                    height: media.height,
                    duration_seconds: media.duration_seconds,
                    exif_date: media.capture_unix,
                    exif_latitude: media.exif_latitude,
                    exif_longitude: media.exif_longitude,
                },
            )
            .map_err(|e| format!("insert apple media {}: {e}", media.media_id))?;

            if compress_videos && media.mime.starts_with("video/") {
                db::queries::set_media_awaiting_compression(&tx, &media.media_id, true)
                    .map_err(|e| format!("hold apple video {}: {e}", media.media_id))?;
                videos.push(VideoToCompress {
                    media_id: media.media_id.clone(),
                    src_path: media.storage_path.clone(),
                    mode: video_mode,
                });
            }
        }

        db::record_apple_import_fingerprint(
            &tx,
            journal_id,
            &entry.source_identity,
            &entry.source_fingerprint,
            &entry.id,
        )
        .map_err(|e| format!("record apple fingerprint: {e}"))?;

        imported += 1;
        resources_imported += entry.media.len() as u64;
    }

    tx.commit()
        .map_err(|e| format!("commit apple import: {e}"))?;

    cleanup_owned_staged_files(&leftover_files);
    if let Err(err) = std::fs::remove_file(&prepared.manifest_path) {
        log::warn!(
            "failed to remove apple import manifest {}: {err}",
            prepared.manifest_path.display()
        );
    }

    Ok(ImportSummary {
        imported,
        skipped_duplicates: skipped_exact,
        errors: Vec::new(),
        warnings,
        apple: Some(AppleImportReport {
            entries_imported: imported,
            entries_failed: 0,
            resources_referenced: prepared.resources_referenced,
            resources_imported,
            resources_missing: prepared.resources_missing,
            resources_unsupported: prepared.resources_unsupported,
            resources_unreferenced: prepared.resources_unreferenced,
            entries_skipped_exact: skipped_exact,
            entries_source_changed: source_changed,
        }),
        cancelled: false,
        sync_off: false,
    })
}

/// Display name for a staged Apple resource, with its extension realigned to
/// the file that actually landed on disk (image compression can re-encode a
/// PNG as JPEG). Export/restore derive the zip member extension from
/// `media.file_name`, so a stale `.png` here would round-trip JPEG bytes under
/// a PNG name. `source_stem` / `source_file_name` keep the original name for
/// provenance.
fn apple_stored_file_name(media: &AppleStagedMedia) -> String {
    let Some(stored_ext) = media.storage_path.extension().and_then(|e| e.to_str()) else {
        return media.source_file_name.clone();
    };
    let source = Path::new(&media.source_file_name);
    if source.extension().and_then(|e| e.to_str()) == Some(stored_ext) {
        return media.source_file_name.clone();
    }
    source
        .with_extension(stored_ext)
        .to_string_lossy()
        .into_owned()
}

fn apple_entry_owned_files(entry: &ApplePreparedEntry) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for media in &entry.media {
        files.push(media.storage_path.clone());
        if let Some(thumb) = &media.thumbnail_path {
            files.push(thumb.clone());
        }
    }
    files
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use crate::ops::backup::write_complete_memlore_backup;
    use crate::ops::export::{export_data_inner, ExportFormat, ExportScope};
    use crate::utils::encryption::{derive_encryption_key, SALT_SIZE};
    use rusqlite::Connection;
    use std::fs;
    use std::sync::LazyLock;

    const TEST_APP_VERSION: &str = "1.2.3-test";

    fn make_state() -> AppState {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        AppState::new(conn)
    }

    /// Fixture only: the folder the import wrappers below pass to the importers
    /// for this vault. Kept in its database so that `state` alone finds it.
    const TEST_MEDIA_ROOT: &str = "test_media_root";

    fn set_media_root(state: &AppState, path: &Path) {
        let conn = state.lock().unwrap();
        db::set_setting(&conn, TEST_MEDIA_ROOT, path.to_str().unwrap()).unwrap();
    }

    /// The folder set by [`set_media_root`], or one that is deleted right after
    /// the import, for tests that do not look at the files.
    fn with_media_root<T>(state: &AppState, import: impl FnOnce(&Path) -> T) -> T {
        let set = db::get_setting(&state.lock().unwrap(), TEST_MEDIA_ROOT).unwrap();
        match set {
            Some(path) => import(Path::new(&path)),
            None => import(tempfile::tempdir().unwrap().path()),
        }
    }

    /// The folder that imports of the desktop wrote into up to v0.3.0.
    static OLD_IMPORT_DIR: LazyLock<PathBuf> =
        LazyLock::new(|| std::env::temp_dir().join("memlore-import-media"));

    fn test_env(media_root: &Path) -> ImportEnv<'_> {
        ImportEnv {
            media_root,
            control: TransferControl::default(),
            lost_import_dir: Some(&OLD_IMPORT_DIR),
            transcode_videos: true,
        }
    }

    fn import_data_inner(
        app: Option<&dyn TransferProgress>,
        state: &AppState,
        key_state: &EncryptionKeyState,
        src: String,
        format: ImportFormat,
        mode: ImportMode,
        journal_id: Option<String>,
    ) -> Result<ImportSummary, String> {
        with_media_root(state, |root| {
            let env = ImportEnv {
                control: TransferControl {
                    progress: app,
                    cancel: None,
                    ..Default::default()
                },
                ..test_env(root)
            };
            super::import_data_inner(env, state, key_state, src, format, mode, journal_id)
        })
        .map(|(summary, _videos)| summary)
    }

    #[allow(clippy::too_many_arguments)]
    fn import_data_inner_with_options(
        app: Option<&dyn TransferProgress>,
        state: &AppState,
        key_state: &EncryptionKeyState,
        src: String,
        format: ImportFormat,
        mode: ImportMode,
        journal_id: Option<String>,
        options: Option<AppleJournalImportOptions>,
    ) -> Result<ImportSummary, String> {
        with_media_root(state, |root| {
            let env = ImportEnv {
                control: TransferControl {
                    progress: app,
                    cancel: None,
                    ..Default::default()
                },
                ..test_env(root)
            };
            super::import_data_inner_with_options(
                env, state, key_state, src, format, mode, journal_id, options,
            )
        })
        .map(|(summary, _videos)| summary)
    }

    fn prepare_apple_journal_import(
        src: &Path,
        media_root: &Path,
        limits: AppleStagingLimits,
    ) -> Result<ApplePreparedImport, String> {
        let control = TransferControl::default();
        prepare_apple_journal_import_checked(src, media_root, limits, None, "system-local", control)
    }

    fn stage_apple_resources(
        scan: &crate::import_apple_journal::AppleJournalFolder,
        media_root: &Path,
        limits: AppleStagingLimits,
    ) -> Result<AppleStagedResources, AppleStagingError> {
        super::stage_apple_resources(scan, media_root, limits, TransferControl::default())
    }

    fn make_key_state() -> EncryptionKeyState {
        let ks = EncryptionKeyState::new();
        ks.set_key(derive_encryption_key("pw", &[7u8; SALT_SIZE]).unwrap())
            .unwrap();
        ks
    }

    fn seed_entry(state: &AppState, ks: &EncryptionKeyState, title: &str, body: &str, date: i64) {
        // Phase 3: plaintext directly — no encryption fixture.
        let conn = state.lock().unwrap();
        let jid = db::list_journals(&conn, None).unwrap()[0].id.clone();
        ks.with_key(|_key| {
            db::create_entry(
                &conn,
                db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some(title),
                    content_text: Some(body),
                    preview_text: None,
                    entry_date: date,
                },
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn round_trip_export_then_import_preserves_entry_counts() {
        let src_state = make_state();
        let ks = make_key_state();
        seed_entry(&src_state, &ks, "hello", "first body", 1_700_000_000);
        seed_entry(&src_state, &ks, "second", "second body", 1_700_000_100);

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("out.memlore.zip");
        export_data_inner(
            None,
            &src_state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        // Import into a fresh DB.
        let dst_state = make_state();
        let dst_ks = make_key_state();
        let summary = import_data_inner(
            None,
            &dst_state,
            &dst_ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 2, "both entries imported");
        assert_eq!(summary.skipped_duplicates, 0);

        let conn = dst_state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn merge_skips_duplicates_by_entry_date_and_content() {
        let src_state = make_state();
        let ks = make_key_state();
        seed_entry(&src_state, &ks, "same", "identical body", 1_700_000_000);

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("out.memlore.zip");
        export_data_inner(
            None,
            &src_state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        // Pre-populate the destination with the same body + date.
        let dst_state = make_state();
        let dst_ks = make_key_state();
        seed_entry(
            &dst_state,
            &dst_ks,
            "local copy",
            "identical body",
            1_700_000_000,
        );

        let summary = import_data_inner(
            None,
            &dst_state,
            &dst_ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(
            summary.skipped_duplicates, 1,
            "duplicate (date, content) should be skipped"
        );

        let conn = dst_state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "no new row inserted");
    }

    #[test]
    fn import_format_wire_names_match_frontend_union() {
        // Keep in sync with `ImportFormat` in src/lib/tauri.ts.
        for (wire, expected) in [
            ("memlore_zip", ImportFormat::MemloreZip),
            ("markdown_folder", ImportFormat::MarkdownFolder),
            ("plain_text_folder", ImportFormat::PlainTextFolder),
            ("dayone_zip", ImportFormat::DayOneZip),
            ("journey_zip", ImportFormat::JourneyZip),
            ("apple_journal_folder", ImportFormat::AppleJournalFolder),
        ] {
            let parsed: ImportFormat =
                serde_json::from_value(serde_json::Value::String(wire.to_string()))
                    .unwrap_or_else(|e| panic!("format `{wire}` must deserialize: {e}"));
            assert_eq!(parsed, expected);
        }
    }

    #[test]
    fn rejects_unsupported_schema_version() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("bad.memlore.zip");
        let f = std::fs::File::create(&bad).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("manifest.json", opts).unwrap();
        zw.write_all(br#"{"schema_version": 999, "exported_at": "", "app_version": "", "entry_count": 0, "journal_count": 0, "tag_count": 0, "media_count": 0}"#).unwrap();
        zw.start_file("journals.json", opts).unwrap();
        zw.write_all(b"[]").unwrap();
        zw.start_file("entries.jsonl", opts).unwrap();
        zw.write_all(b"").unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let err = import_data_inner(
            None,
            &state,
            &ks,
            bad.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(err.contains("schema_version"), "err: {err}");
    }

    #[test]
    fn markdown_folder_converts_syntax_while_plain_text_keeps_it_literal() {
        use std::io::Write as _;

        let body = "# My day\n\nSome **bold** text.";

        let md_dir = tempfile::tempdir().unwrap();
        writeln!(
            std::fs::File::create(md_dir.path().join("2024-05-15-note.md")).unwrap(),
            "{body}"
        )
        .unwrap();

        let txt_dir = tempfile::tempdir().unwrap();
        writeln!(
            std::fs::File::create(txt_dir.path().join("2024-05-15-note.txt")).unwrap(),
            "{body}"
        )
        .unwrap();

        let state = make_state();
        let ks = make_key_state();
        for (dir, format) in [
            (&md_dir, ImportFormat::MarkdownFolder),
            (&txt_dir, ImportFormat::PlainTextFolder),
        ] {
            let summary = import_data_inner(
                None,
                &state,
                &ks,
                dir.path().to_string_lossy().to_string(),
                format,
                ImportMode::MergeNewer,
                None,
            )
            .unwrap();
            assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);
        }

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 2);

        let md = rows
            .iter()
            .find(|r| r.title.as_deref() == Some("My day"))
            .expect("markdown heading becomes the title");
        assert_eq!(md.content_text.as_deref(), Some("Some bold text."));
        let md_yjs = db::get_entry_content(&conn, &md.id).unwrap().unwrap();
        assert_eq!(yjs_node_tags(&md_yjs), vec!["paragraph"]);

        let txt = rows
            .iter()
            .find(|r| r.title.is_none())
            .expect("plain text keeps no title");
        assert_eq!(
            txt.content_text.as_deref(),
            Some("# My day\nSome **bold** text."),
            "plain text is never parsed as markdown"
        );
    }

    #[test]
    fn resolve_import_image_only_accepts_known_moment_ids() {
        let mut media = std::collections::HashMap::new();
        media.insert("ABC123".to_string(), "media-1".to_string());

        assert_eq!(
            resolve_import_image("dayone-moment://abc123", &media).as_deref(),
            Some("media-1"),
            "moment ids are matched case-insensitively"
        );
        assert_eq!(resolve_import_image("dayone-moment://NOPE", &media), None);
        // A video/audio moment has no photo row — dropped, see docs/LATER.md.
        assert_eq!(
            resolve_import_image("dayone-moment:/video/ABC123", &media).as_deref(),
            Some("media-1"),
            "path form resolves through the same id"
        );
        // Anything the editor would fetch from the network is dropped.
        assert_eq!(
            resolve_import_image("https://tracker.example/pixel.gif", &media),
            None
        );
        assert_eq!(resolve_import_image("javascript:alert(1)", &media), None);
        assert_eq!(resolve_import_image("../../etc/passwd", &media), None);
    }

    #[test]
    fn dedupes_markdown_folder_on_second_run() {
        use std::io::Write as _;

        let tmp = tempfile::tempdir().unwrap();
        let md_path = tmp.path().join("2024-05-15-hello.md");
        let mut f = std::fs::File::create(&md_path).unwrap();
        writeln!(
            f,
            "---\ntitle: Hello\ndate: 2024-05-15\n---\nFirst body paragraph."
        )
        .unwrap();

        let state = make_state();
        let ks = make_key_state();
        let first = import_data_inner(
            None,
            &state,
            &ks,
            tmp.path().to_string_lossy().to_string(),
            ImportFormat::MarkdownFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(first.imported, 1);

        let second = import_data_inner(
            None,
            &state,
            &ks,
            tmp.path().to_string_lossy().to_string(),
            ImportFormat::MarkdownFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(second.skipped_duplicates, 1, "second import sees dup");
        assert_eq!(second.imported, 0);

        let conn = state.lock().unwrap();
        assert_eq!(db::list_all_entries(&conn).unwrap().len(), 1);
    }

    /// Regression: text-folder imports stamped `updated_at` with the wall
    /// clock, so a re-import of an unchanged folder in a later second
    /// overwrote every matched entry instead of skipping it. The file stamp
    /// is capped at now, and an overwrite of a trashed row still beats the
    /// trash under LWW.
    #[test]
    fn markdown_folder_reimport_skips_unchanged_with_pinned_clock() {
        const FIRST: i64 = 1_700_000_000;
        const TRASH: i64 = 1_700_000_050;
        const SECOND: i64 = 1_700_000_100;
        // (label, file mtime, trash between imports, second import skips)
        let cases = [
            ("unchanged", 1_600_000_000, false, true),
            ("future mtime", 4_000_000_000, false, false),
            ("trashed", 1_600_000_000, true, false),
        ];
        for (label, mtime, trash, expect_skip) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let md_path = tmp.path().join("2024-05-15-hello.md");
            std::fs::write(&md_path, "---\ndate: 2024-05-15\n---\nSame body.\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&md_path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime))
                .unwrap();

            let state = make_state();
            let ks = make_key_state();
            let run = |now: i64| {
                let _clock = crate::utils::time::pin_now_unix(now);
                import_data_inner(
                    None,
                    &state,
                    &ks,
                    tmp.path().to_string_lossy().to_string(),
                    ImportFormat::MarkdownFolder,
                    ImportMode::MergeNewer,
                    None,
                )
                .unwrap()
            };
            let stored = || {
                let conn = state.lock().unwrap();
                let rows = db::list_all_entries_including_deleted(&conn).unwrap();
                assert_eq!(rows.len(), 1, "{label}: one row");
                (rows[0].id.clone(), rows[0].updated_at, rows[0].is_deleted)
            };

            assert_eq!(run(FIRST).imported, 1, "{label}");
            let (id, first_stamp, _) = stored();
            assert_eq!(
                first_stamp,
                (mtime as i64).min(FIRST),
                "{label}: file stamp"
            );

            if trash {
                let conn = state.lock().unwrap();
                db::trash_entry(&conn, &id, TRASH).unwrap();
            }
            let (_, before, _) = stored();

            let second = run(SECOND);
            let (_, after, is_deleted) = stored();
            assert!(after <= SECOND, "{label}: never stamped in the future");
            assert!(!is_deleted, "{label}: row is live");
            if expect_skip {
                assert_eq!(second.skipped_duplicates, 1, "{label}: skipped");
                assert_eq!(second.imported, 0, "{label}");
                assert_eq!(after, before, "{label}: untouched");
            } else {
                assert_eq!(second.imported, 1, "{label}: overwritten");
                assert!(after > before, "{label}: overwrite wins LWW");
            }
        }
    }

    /// Regression: imports wrote through the pull-path upsert, which never
    /// creates a `sync_state` row, so imported entries (and memlore_zip
    /// journals) were never pushed and other devices never saw them.
    #[test]
    fn imported_entries_and_journals_are_queued_for_sync() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let src = make_state();
        let sks = make_key_state();
        seed_entry(&src, &sks, "from backup", "body", 1_700_000_000);
        let tmp = tempfile::tempdir().unwrap();
        let backup = tmp.path().join("out.memlore.zip");
        export_data_inner(
            None,
            &src,
            &sks,
            backup.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        let dayone = tmp.path().join("dayone.zip");
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&dayone).unwrap());
        zw.start_file("Journal.json", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(
            br#"{"entries":[{"uuid":"DAYONE0001","text":"Day One","creationDate":"2024-01-15T10:30:00Z"},{"uuid":"x","text":"Odd id","creationDate":"2024-01-16T10:30:00Z"}]}"#,
        )
        .unwrap();
        zw.finish().unwrap();

        let dst = make_state();
        let dks = make_key_state();
        for (path, format, count) in [
            (&backup, ImportFormat::MemloreZip, 1),
            (&dayone, ImportFormat::DayOneZip, 2),
        ] {
            let summary = import_data_inner(
                None,
                &dst,
                &dks,
                path.to_string_lossy().to_string(),
                format,
                ImportMode::MergeNewer,
                None,
            )
            .unwrap();
            assert_eq!(summary.imported, count, "errors: {:?}", summary.errors);
        }

        let conn = dst.lock().unwrap();
        let pending: std::collections::HashSet<String> = db::list_pending_entry_ids(&conn)
            .unwrap()
            .into_iter()
            .collect();
        let entries = db::list_all_entries(&conn).unwrap();
        assert_eq!(entries.len(), 3);
        for e in &entries {
            assert!(pending.contains(&e.id), "entry {} not queued", e.id);
        }
        let src_journals = db::list_journals(&src.lock().unwrap(), None).unwrap();
        let pending_journals = db::list_pending_journal_ids(&conn).unwrap();
        for j in &src_journals {
            assert!(
                pending_journals.contains(&j.id),
                "imported journal {} not queued",
                j.id
            );
        }

        // A newer re-import overwrites the row and is published again.
        db::mark_entry_synced(&conn, "DAYONE0001", 1).unwrap();
        drop(conn);
        let newer = tmp.path().join("dayone-newer.zip");
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&newer).unwrap());
        zw.start_file("Journal.json", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(
            br#"{"entries":[{"uuid":"DAYONE0001","text":"Day One edited","creationDate":"2024-01-15T10:30:00Z","modifiedDate":"2024-02-01T00:00:00Z"}]}"#,
        )
        .unwrap();
        zw.finish().unwrap();
        import_data_inner(
            None,
            &dst,
            &dks,
            newer.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        let conn = dst.lock().unwrap();
        assert_eq!(
            db::get_entry(&conn, "DAYONE0001")
                .unwrap()
                .unwrap()
                .content_text
                .as_deref(),
            Some("Day One edited")
        );
        assert!(db::list_pending_entry_ids(&conn)
            .unwrap()
            .contains(&"DAYONE0001".to_string()));
    }

    #[test]
    fn replace_all_wipes_existing_entries() {
        let src = make_state();
        let sks = make_key_state();
        seed_entry(&src, &sks, "kept", "kept body", 1_700_000_000);

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("out.memlore.zip");
        export_data_inner(
            None,
            &src,
            &sks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        let dst = make_state();
        let dks = make_key_state();
        seed_entry(&dst, &dks, "will be wiped", "ancient body", 1_600_000_000);
        seed_entry(&dst, &dks, "also wiped", "other", 1_600_000_500);

        let summary = import_data_inner(
            None,
            &dst,
            &dks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1);

        let conn = dst.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "only imported entry remains");
    }

    /// A recovery that goes on later would push what was just restored, or take
    /// it away again.
    #[test]
    fn replace_all_with_a_full_backup_waits_for_the_end_of_a_recovery() {
        let (src, keys) = (make_state(), make_key_state());
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("full.memlore.zip");
        export_data_inner(
            None,
            &src,
            &keys,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();
        for operation in ["local_to_cloud", "cloud_to_local"] {
            let state = make_state();
            let job = {
                let conn = state.lock().unwrap();
                db::set_setting(&conn, "theme", "ours").unwrap();
                db::create_sync_recovery_job(&conn, operation, 1, None, None).unwrap()
            };
            let import = || {
                import_data_inner(
                    None,
                    &state,
                    &keys,
                    zip_path.to_string_lossy().to_string(),
                    ImportFormat::MemloreZip,
                    ImportMode::ReplaceAll,
                    None,
                )
            };
            assert_eq!(import().unwrap_err(), "IMPORT_RECOVERY_OPEN", "{operation}");
            {
                let conn = state.lock().unwrap();
                let theme = db::get_setting(&conn, "theme").unwrap();
                assert_eq!(theme.as_deref(), Some("ours"), "{operation}");
                assert!(!db::reads_own_folder_first(&conn).unwrap(), "{operation}");
                db::cancel_sync_recovery_job(&conn, job).unwrap();
            }
            import().unwrap();
        }
    }

    /// An archive as v0.1.0 wrote it: its members, and the columns its tables
    /// had then in the order they stood in a new vault. Written out here, so that
    /// it stays what it was when the schema grows. Left out are the tables without
    /// a row in a simple vault: `journal_sync_state`, `entry_embedding_chunks`,
    /// `location_aliases`, `templates`, `streak_cache`, `reminders`, the chats,
    /// `ai_audit_log`, the fonts, `devices`, the key rotation's and
    /// `pending_first_time_setup`. v0.1.0 wrote them too, mostly empty.
    #[test]
    fn replace_all_takes_an_archive_of_v0_1_0() {
        use serde_json::{json, Value};
        use std::io::Write as _;
        let cell = |value: &Value| match value {
            Value::Null => json!({ "type": "null" }),
            Value::String(text) => match text.strip_prefix("blob:") {
                Some(base64) => json!({ "type": "blob", "value": base64 }),
                None => json!({ "type": "text", "value": text }),
            },
            number => json!({ "type": "integer", "value": number }),
        };
        let table = |name: &str, columns: &str, rows: Value| {
            let columns: Vec<&str> = columns.split_whitespace().collect();
            let rows: Vec<Vec<Value>> = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row.as_array().unwrap().iter().map(cell).collect())
                .collect();
            assert!(rows.iter().all(|row| row.len() == columns.len()), "{name}");
            json!({ "name": name, "columns": columns, "rows": rows })
        };
        let snapshot = json!({ "snapshot_version": 1, "tables": [
            table("settings", "key value updated_at deleted_at", json!([
                ["device_id", "device-of-the-archive", 5, null],
                ["kek_salt", "salt-of-the-archive", 5, null],
                ["sync_provider", "gdrive", 5, null],
                ["theme", "dark", 5, null],
                ["font_size", "20", 5, 6],
            ])),
            table(
                "journals",
                "id name color created_at updated_at sort_order is_locked is_invisible
                 vault_id is_initial_placeholder is_deleted",
                json!([["j1", "Travel", "#aabbcc", 10, 20, 0, 0, 0, null, 0, 0]]),
            ),
            table(
                "tags",
                "id name color updated_at is_deleted",
                json!([["t1", "sea", null, 20, 0]]),
            ),
            table(
                "entries",
                "id journal_id title preview_text content_text entry_date created_at updated_at
                 latitude longitude location_label location_address weather_summary weather_icon
                 emotion is_favorite is_deleted is_locked is_invisible vault_id yjs_doc
                 cover_media_id entry_date_user_edited media_count from_chat content_language
                 ai_highlights ai_highlights_generated_at ai_highlights_model_id",
                json!([
                    ["e1", "j1", "Đà Nẵng", "By the sea", "By the sea", 1000, 10, 20, null, null,
                     "Beach", null, null, null, "good", 1, 0, 0, 0, null, "blob:AAA=", "m1", 1, 1,
                     0, "vi", null, null, null],
                    ["e2", "j1", "Deleted", null, null, 1000, 10, 20, null, null, null, null,
                     null, null, null, 0, 1, 0, 0, null, null, null, 0, 0, 0, null, null, null,
                     null],
                ]),
            ),
            table("entry_tags", "entry_id tag_id", json!([["e1", "t1"]])),
            table(
                "media",
                "id entry_id file_name file_type storage_provider storage_path thumbnail_path
                 width height duration_seconds exif_date exif_latitude exif_longitude sort_order
                 created_at insertion_mode upload_status uploaded_at file_size cloud_path
                 awaiting_compression compressed last_accessed_at",
                json!([["m1", "e1", "beach.jpg", "image/jpeg", "local",
                    "/Users/somebody/media/m1.jpg", null, 4, 3, null, null, null, null, 0, 10,
                    "attached", "uploaded", 15, 5, "device-of-the-archive/media/m1", 0, 1, null]]),
            ),
            table("journal_auto_tags", "journal_id tag_id", json!([["j1", "t1"]])),
            table(
                "sync_state",
                "entry_id local_version synced_version last_synced_at sync_status",
                json!([["e1", 3, 3, 30, "synced"], ["e2", 2, 2, 30, "synced"]]),
            ),
            table(
                "entry_versions",
                "id entry_id yjs_doc preview_text created_at device_id upload_status cloud_path",
                json!([["v1", "e1", "blob:AAA=", "By the", 12, "device-of-the-archive",
                    "uploaded", "device-of-the-archive/versions/v1.bin"]]),
            ),
        ]});
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("v0.1.0.memlore.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        for (name, bytes) in [
            ("journals.json", b"[]".to_vec()),
            ("tags.json", b"[]".to_vec()),
            ("entries.jsonl", Vec::new()),
            ("full_snapshot.json", serde_json::to_vec(&snapshot).unwrap()),
            ("media/m1.jpg", b"photo".to_vec()),
            (
                "manifest.json",
                br#"{"schema_version":2,"exported_at":"2026-08-30T00:00:00Z",
                    "app_version":"0.1.0","entry_count":1,"journal_count":1,"tag_count":1,
                    "media_count":1}"#
                    .to_vec(),
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap();

        let (state, keys) = (make_state(), make_key_state());
        set_media_root(&state, tmp.path());
        let own_id = {
            let conn = state.lock().unwrap();
            db::get_or_create_device_id(&conn).unwrap()
        };
        let summary = import_data_inner(
            None,
            &state,
            &keys,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        )
        .unwrap();
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);

        let conn = state.lock().unwrap();
        let journals = db::list_journals(&conn, None).unwrap();
        let names: Vec<_> = journals.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["Travel"]);
        let entries = db::list_all_entries(&conn).unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.title.as_deref(), Some("Đà Nẵng"));
        assert_eq!(entry.content_text.as_deref(), Some("By the sea"));
        assert_eq!(entry.emotion.as_deref(), Some("good"));
        assert_eq!(entry.cover_media_id.as_deref(), Some("m1"));
        assert!(entry.is_favorite);
        let body = db::get_entry_content(&conn, "e1").unwrap();
        assert_eq!(body.as_deref(), Some(&[0u8, 0][..]));
        assert_eq!(db::get_tag_ids_for_entry(&conn, "e1").unwrap(), ["t1"]);
        assert!(db::entry_exists(&conn, "e2").unwrap());
        assert!(db::version_exists(&conn, "v1").unwrap());
        let media = db::get_media(&conn, "m1").unwrap().unwrap();
        assert_eq!(media.entry_id, "e1");
        assert_eq!(std::fs::read(&media.storage_path).unwrap(), b"photo");
        let setting = |key: &str| db::get_setting(&conn, key).unwrap();
        assert_eq!(setting("theme").as_deref(), Some("dark"));
        assert_eq!(setting("font_size"), None, "deleted there");
        assert_eq!(setting("sync_provider"), None);
        assert_ne!(setting("kek_salt").as_deref(), Some("salt-of-the-archive"));
        assert_eq!(db::get_or_create_device_id(&conn).unwrap(), own_id);
    }

    #[test]
    fn memlore_zip_replace_all_restores_complete_app_snapshot() {
        let src = make_state();
        let sks = make_key_state();
        let visible_id;
        let hidden_id;
        {
            let conn = src.lock().unwrap();
            let jid = db::list_journals(&conn, None).unwrap()[0].id.clone();
            db::set_setting(&conn, "ui_language", "vi").unwrap();
            db::set_setting(&conn, "default_search_mode", "semantic").unwrap();
            db::create_template(
                &conn,
                "Evening Review",
                Some("User template"),
                Some(b"template body"),
            )
            .unwrap();
            db::create_location_alias(&conn, "Home", "1 Backup Street", 10.25, 20.5, Some(42.0))
                .unwrap();
            db::create_reminder(&conn, "Write", "21:30", 127).unwrap();
            db::create_chat_session(&conn, "chat-1", "coach", "Be concise", "vi", 1_700_000_010)
                .unwrap();
            db::append_chat_message(
                &conn,
                "msg-1",
                "chat-1",
                "user",
                "Remember this thought",
                1_700_000_011,
            )
            .unwrap();

            visible_id = db::create_entry(
                &conn,
                db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Visible"),
                    content_text: Some("visible body"),
                    preview_text: Some("visible body"),
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap()
            .id;
            hidden_id = db::create_entry(
                &conn,
                db::CreateEntryParams {
                    journal_id: &jid,
                    title: Some("Hidden"),
                    content_text: Some("hidden body"),
                    preview_text: Some("hidden body"),
                    entry_date: 1_700_000_100,
                },
            )
            .unwrap()
            .id;
            db::set_entry_locked(&conn, &visible_id, true).unwrap();
            db::set_entry_invisible(&conn, &hidden_id, true, Some("test-vault")).unwrap();
            db::set_entry_language(&conn, &visible_id, Some("vi")).unwrap();
            db::mark_entry_date_user_edited(&conn, &visible_id).unwrap();
        }

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("complete.memlore.zip");
        export_data_inner(
            None,
            &src,
            &sks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        let dst = make_state();
        let dks = make_key_state();
        let summary = import_data_inner(
            None,
            &dst,
            &dks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 2, "visible and invisible entries restore");

        let conn = dst.lock().unwrap();
        assert_eq!(
            db::get_setting(&conn, "ui_language").unwrap().as_deref(),
            Some("vi")
        );
        assert_eq!(
            db::get_setting(&conn, "default_search_mode")
                .unwrap()
                .as_deref(),
            Some("semantic")
        );

        let entries = db::list_all_entries(&conn).unwrap();
        assert_eq!(entries.len(), 2, "all non-deleted entries restored");
        let visible = entries.iter().find(|e| e.id == visible_id).unwrap();
        let hidden = entries.iter().find(|e| e.id == hidden_id).unwrap();
        assert!(visible.is_locked, "locked entry flag restored");
        assert_eq!(visible.content_language.as_deref(), Some("vi"));
        assert!(visible.entry_date_user_edited);
        assert!(hidden.is_invisible, "invisible entry flag restored");

        assert!(
            db::list_templates(&conn)
                .unwrap()
                .iter()
                .any(|t| t.name == "Evening Review"),
            "user templates restored"
        );
        assert_eq!(db::list_location_aliases(&conn).unwrap().len(), 1);
        assert_eq!(db::list_reminders(&conn).unwrap().len(), 1);
        let chat = db::load_chat_session(&conn, "chat-1").unwrap().unwrap();
        assert_eq!(chat.messages.len(), 1, "daily chat transcript restored");
    }

    /// The automatic pre-recovery backup (`write_complete_memlore_backup`
    /// with a db_key — Fix 4) is a manual escape hatch: if a recovery goes
    /// wrong, the user points Import → Replace All at the retained backup
    /// file. This proves that archive actually imports when the currently
    /// unlocked vault's db_key matches the one that encrypted it.
    #[test]
    fn memlore_zip_replace_all_restores_from_encrypted_recovery_backup() {
        let src = make_state();
        let sks = make_key_state();
        seed_entry(&src, &sks, "Recovered", "recovered body", 1_700_000_000);

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("memlore-recovery-123.memlore.zip");
        let db_key = sks.with_db_key(|k| Ok(*k)).unwrap();
        {
            let conn = src.lock().unwrap();
            write_complete_memlore_backup(
                &conn,
                &zip_path,
                &std::collections::HashMap::new(),
                Some(&db_key),
                TEST_APP_VERSION,
            )
            .unwrap();
        }

        // Sanity: the archive really is the encrypted variant.
        let file = std::fs::File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert!(archive.by_name("full_snapshot.json").is_err());
        assert!(archive.by_name("full_snapshot.json.enc").is_ok());
        drop(archive);

        let dst = make_state();
        let dks = make_key_state(); // same fixture → same derived db_key as `sks`
        seed_entry(&dst, &dks, "will be wiped", "ancient body", 1_600_000_000);

        let summary = import_data_inner(
            None,
            &dst,
            &dks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        )
        .expect("encrypted recovery backup must import with the matching db_key");
        assert_eq!(summary.imported, 1);

        let conn = dst.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("Recovered"));
    }

    /// Wrong db_key must fail cleanly — no panic, and no partial restore
    /// (decryption happens before `import_full_snapshot_zip` opens its DB
    /// transaction, so a decrypt failure can't have mutated anything yet).
    #[test]
    fn memlore_zip_replace_all_wrong_key_fails_without_partial_restore() {
        let src = make_state();
        let sks = make_key_state();
        seed_entry(&src, &sks, "Recovered", "recovered body", 1_700_000_000);

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("memlore-recovery-456.memlore.zip");
        let db_key = sks.with_db_key(|k| Ok(*k)).unwrap();
        {
            let conn = src.lock().unwrap();
            write_complete_memlore_backup(
                &conn,
                &zip_path,
                &std::collections::HashMap::new(),
                Some(&db_key),
                TEST_APP_VERSION,
            )
            .unwrap();
        }

        let dst = make_state();
        let wrong_ks = EncryptionKeyState::new();
        wrong_ks
            .set_key(
                crate::utils::encryption::derive_encryption_key("different-pw", &[9u8; SALT_SIZE])
                    .unwrap(),
            )
            .unwrap();
        seed_entry(&dst, &wrong_ks, "kept", "must survive", 1_600_000_000);

        let result = import_data_inner(
            None,
            &dst,
            &wrong_ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        );
        assert!(result.is_err(), "wrong db_key must not decrypt");

        // No partial restore: the pre-existing local entry is untouched.
        let conn = dst.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("kept"));
    }

    #[test]
    fn split_frontmatter_parses_title_date_tags() {
        let src = "---\ntitle: My Day\ndate: 2024-01-02\ntags: [work, coffee]\n---\nHello body";
        let (fm, body) = split_frontmatter(src);
        let fm = fm.expect("frontmatter parsed");
        assert_eq!(fm.title.as_deref(), Some("My Day"));
        assert_eq!(
            fm.date,
            Some(ImportedDate::Day {
                utc_midnight: 1_704_153_600
            })
        );
        assert_eq!(fm.tags, vec!["work".to_string(), "coffee".to_string()]);
        assert_eq!(body.trim(), "Hello body");
    }

    #[test]
    fn parse_iso_date_tells_a_day_from_an_instant() {
        assert_eq!(
            parse_iso_date("1970-01-01"),
            Some(ImportedDate::Day { utc_midnight: 0 })
        );
        assert_eq!(
            parse_iso_date("2024-01-15T11:50:45Z"),
            Some(ImportedDate::Instant(1_705_319_445))
        );
    }

    /// Regression: a date without a time was read as UTC midnight, so west of
    /// UTC the entry showed on the day before.
    #[test]
    fn date_only_import_lands_on_that_local_day() {
        const HOUR: i32 = 3600;
        for offset_hours in [-11, -6, 0, 7, 14] {
            let tz = chrono::FixedOffset::east_opt(offset_hours * HOUR).unwrap();
            for date in [
                parse_iso_date("2026-12-01"),
                parse_date_from_filename("2026-12-01-round"),
            ] {
                let ts = date.unwrap().to_unix(&tz);
                let local = chrono::DateTime::from_timestamp(ts, 0)
                    .unwrap()
                    .with_timezone(&tz);
                assert_eq!(
                    local.format("%Y-%m-%d %H:%M:%S").to_string(),
                    "2026-12-01 12:00:00",
                    "UTC{offset_hours:+}"
                );
            }
            // What the Markdown export writes is an exact instant in any zone.
            assert_eq!(
                parse_iso_date("2026-12-01T09:30:00Z").unwrap().to_unix(&tz),
                1_796_117_400,
                "UTC{offset_hours:+}"
            );
        }
    }

    /// A zone that skipped the whole day (Samoa, 2011-12-30) has no local
    /// noon to pick; the import must still get a date.
    #[test]
    fn date_only_import_survives_a_day_missing_from_the_zone() {
        #[derive(Clone)]
        struct NoLocalTime;
        impl chrono::TimeZone for NoLocalTime {
            type Offset = chrono::FixedOffset;
            fn from_offset(_: &Self::Offset) -> Self {
                Self
            }
            fn offset_from_local_date(
                &self,
                _: &chrono::NaiveDate,
            ) -> chrono::MappedLocalTime<Self::Offset> {
                chrono::MappedLocalTime::None
            }
            fn offset_from_local_datetime(
                &self,
                _: &chrono::NaiveDateTime,
            ) -> chrono::MappedLocalTime<Self::Offset> {
                chrono::MappedLocalTime::None
            }
            fn offset_from_utc_date(&self, _: &chrono::NaiveDate) -> Self::Offset {
                chrono::FixedOffset::east_opt(0).unwrap()
            }
            fn offset_from_utc_datetime(&self, _: &chrono::NaiveDateTime) -> Self::Offset {
                chrono::FixedOffset::east_opt(0).unwrap()
            }
        }
        // Noon UTC of 2011-12-30.
        assert_eq!(
            parse_iso_date("2011-12-30").unwrap().to_unix(&NoLocalTime),
            1_325_246_400
        );
    }

    /// Builds before the local-day fix stored date-only files at UTC midnight.
    /// Importing the same folder again must match those entries, not add a
    /// second copy of each.
    #[test]
    fn reimport_matches_date_only_entries_from_before_the_local_day_fix() {
        const UTC_MIDNIGHT: i64 = 1_796_083_200; // 2026-12-01
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("2026-12-01-round.md"), "Body").unwrap();
        let state = make_state();
        let ks = make_key_state();
        let import = || {
            import_data_inner(
                None,
                &state,
                &ks,
                tmp.path().to_string_lossy().to_string(),
                ImportFormat::MarkdownFolder,
                ImportMode::MergeNewer,
                None,
            )
            .unwrap()
        };

        assert_eq!(import().imported, 1);
        {
            let conn = state.lock().unwrap();
            let stored = db::list_all_entries(&conn).unwrap()[0].entry_date;
            let local_noon = parse_iso_date("2026-12-01")
                .unwrap()
                .to_unix(&chrono::Local);
            assert_eq!(stored, local_noon, "a date-only file is local noon");
            conn.execute("UPDATE entries SET entry_date = ?1", [UTC_MIDNIGHT])
                .unwrap();
        }

        let second = import();
        assert_eq!((second.imported, second.skipped_duplicates), (0, 1));
        let conn = state.lock().unwrap();
        assert_eq!(db::list_all_entries(&conn).unwrap().len(), 1);
    }

    /// A note without body text has the same duplicate key as every other
    /// text-less entry of that day (a photo-only Apple Journal entry sits at the
    /// same local noon). It must be added, never merged into that entry.
    #[test]
    fn a_note_without_body_text_never_replaces_another_entry_of_that_day() {
        let state = make_state();
        let ks = make_key_state();
        let local_noon = parse_iso_date("2026-12-01")
            .unwrap()
            .to_unix(&chrono::Local);
        seed_entry(&state, &ks, "Photos", "", local_noon);
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("2026-12-01.md"), "# Meeting").unwrap();

        let summary = import_data_inner(
            None,
            &state,
            &ks,
            tmp.path().to_string_lossy().to_string(),
            ImportFormat::MarkdownFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        assert_eq!((summary.imported, summary.skipped_duplicates), (1, 0));
        let conn = state.lock().unwrap();
        let mut titles: Vec<_> = db::list_all_entries(&conn)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.title)
            .collect();
        titles.sort();
        assert_eq!(titles, ["Meeting", "Photos"]);
    }

    #[test]
    fn parse_date_from_filename_extracts_leading_date() {
        assert_eq!(
            parse_date_from_filename("2024-05-15-title.md"),
            Some(ImportedDate::Day {
                utc_midnight: 1_715_731_200
            })
        );
        assert_eq!(parse_date_from_filename("no-date.md"), None);
        // Byte 10 is inside the "đ": slicing there used to panic.
        assert_eq!(parse_date_from_filename("Hôm nay đi chơi"), None);
    }

    /// Regression guard — non-ASCII input to `parse_iso_date` used to panic
    /// with "byte index N is not a char boundary" because the parser
    /// indexed a `&str` by raw bytes. The fix is an `is_ascii()` prefilter.
    #[test]
    fn parse_iso_date_rejects_non_ascii_without_panicking() {
        assert_eq!(parse_iso_date("\u{feff}2024-01-02"), None);
        assert_eq!(parse_iso_date("2024-01-02\u{feff}"), None);
        assert_eq!(parse_iso_date("héllo-01-02"), None);
    }

    #[test]
    fn merge_updates_existing_row_when_imported_updated_at_is_newer() {
        // Plan E3.7 calls for an explicit LWW update-path test: overlapping
        // (entry_date, content_text) where the imported row has a newer
        // `updated_at` must WIN (update the existing row in place).
        let src = make_state();
        let sks = make_key_state();
        // Seed source with one entry.
        seed_entry(&src, &sks, "import-title", "shared body", 1_700_000_000);
        // Bump its updated_at to a known-new value via raw SQL. Not further ahead
        // than a peer's clock may be: that would be capped.
        let newer = now_unix() + 3_600;
        {
            let conn = src.lock().unwrap();
            conn.execute("UPDATE entries SET updated_at = ?1", [newer])
                .unwrap();
        }

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("newer.memlore.zip");
        export_data_inner(
            None,
            &src,
            &sks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        // Pre-populate dst with an older-updated entry sharing the dedup key.
        let dst = make_state();
        let dks = make_key_state();
        seed_entry(&dst, &dks, "local-title", "shared body", 1_700_000_000);
        // Record the existing row's id so we can assert the *same* row was
        // updated (LWW wins in place — no new row inserted).
        let (existing_id_before, existing_updated_before) = {
            let conn = dst.lock().unwrap();
            let rows = db::list_all_entries(&conn).unwrap();
            assert_eq!(rows.len(), 1);
            (rows[0].id.clone(), rows[0].updated_at)
        };
        assert!(existing_updated_before < newer);

        let summary = import_data_inner(
            None,
            &dst,
            &dks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "LWW wins counts as imported");
        assert_eq!(summary.skipped_duplicates, 0);

        let conn = dst.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "no ghost row created");
        assert_eq!(rows[0].id, existing_id_before, "same row id updated");
        assert_eq!(
            rows[0].updated_at, newer,
            "updated_at bumped to imported value"
        );
    }

    #[test]
    fn merge_resurrects_soft_deleted_row_rather_than_creating_ghost() {
        // A legacy tombstone and a trashed entry (`is_deleted = 1` +
        // `trashed_at`) both resurrect; the trashed one must leave Trash.
        for trashed in [false, true] {
            let src = make_state();
            let sks = make_key_state();
            seed_entry(&src, &sks, "resurrect", "body", 1_700_000_000);
            {
                let conn = src.lock().unwrap();
                conn.execute("UPDATE entries SET updated_at = 9_000_000_000", [])
                    .unwrap();
            }

            let tmp = tempfile::tempdir().unwrap();
            let zip_path = tmp.path().join("resurrect.memlore.zip");
            export_data_inner(
                None,
                &src,
                &sks,
                zip_path.to_string_lossy().to_string(),
                ExportFormat::MemloreJson,
                ExportScope::All,
                TEST_APP_VERSION,
            )
            .unwrap();

            // Dst: seed the same (date, body), then soft-delete or trash it.
            let dst = make_state();
            let dks = make_key_state();
            seed_entry(&dst, &dks, "kept-locally", "body", 1_700_000_000);
            let deleted_id = {
                let conn = dst.lock().unwrap();
                let id = db::list_all_entries(&conn).unwrap()[0].id.clone();
                if trashed {
                    db::trash_entry(&conn, &id, 1_800_000_000).unwrap();
                } else {
                    db::soft_delete_entry(&conn, &id).unwrap();
                }
                id
            };
            // Now `list_all_entries` should return nothing.
            {
                let conn = dst.lock().unwrap();
                assert_eq!(db::list_all_entries(&conn).unwrap().len(), 0);
            }

            let summary = import_data_inner(
                None,
                &dst,
                &dks,
                zip_path.to_string_lossy().to_string(),
                ImportFormat::MemloreZip,
                ImportMode::MergeNewer,
                None,
            )
            .unwrap();
            assert_eq!(summary.imported, 1, "trashed={trashed}");

            // The deleted row was resurrected — same id, is_deleted=0, and
            // never live with a leftover trash stamp.
            let conn = dst.lock().unwrap();
            let rows = db::list_all_entries(&conn).unwrap();
            assert_eq!(rows.len(), 1, "only the resurrected row exists");
            assert_eq!(rows[0].id, deleted_id, "same row id, not a ghost twin");
            assert_eq!(rows[0].trashed_at, None, "trashed={trashed}");
        }
    }

    // ─── Which row an imported entry matches ─────────────────────────────

    /// 2024-01-15T10:30:00Z: the date and the stamp of every [`SourceEntry`].
    const SOURCE_DATE: i64 = 1_705_314_600;
    const SOURCE_TITLE: &str = "From the archive";
    /// The formats whose entries carry an id. A text file has none.
    const FORMATS_WITH_IDS: [ImportFormat; 3] = [
        ImportFormat::MemloreZip,
        ImportFormat::DayOneZip,
        ImportFormat::JourneyZip,
    ];

    struct SourceEntry<'a> {
        id: &'a str,
        text: &'a str,
        photo: bool,
        tag: Option<&'a str>,
        /// The document in a Memlore archive, instead of one made from `text`.
        doc: Option<Vec<u8>>,
        /// The stamp, instead of [`SOURCE_DATE`]. Journey takes it as its date
        /// too; a text file has the one of the file.
        updated_at: Option<i64>,
    }

    fn source_entry<'a>(id: &'a str, text: &'a str) -> SourceEntry<'a> {
        SourceEntry {
            id,
            text,
            photo: false,
            tag: None,
            doc: None,
            updated_at: None,
        }
    }

    /// Writes `entries` as `format` holds them. Returns what to import.
    fn write_source(format: &ImportFormat, dir: &Path, entries: &[SourceEntry<'_>]) -> PathBuf {
        use std::io::Write as _;
        const ISO: &str = "2024-01-15T10:30:00Z";
        if matches!(
            format,
            ImportFormat::MarkdownFolder | ImportFormat::PlainTextFolder
        ) {
            for e in entries {
                let tag = e.tag.unwrap_or_default();
                let (extension, text) = if *format == ImportFormat::PlainTextFolder {
                    ("txt", e.text.to_string())
                } else {
                    let front = format!("title: {SOURCE_TITLE}\ndate: {ISO}\ntags: [{tag}]");
                    ("md", format!("---\n{front}\n---\n{}\n", e.text))
                };
                let path = dir.join(format!("{}.{extension}", e.id));
                fs::write(&path, text).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(SOURCE_DATE as u64),
                    )
                    .unwrap();
            }
            return dir.to_path_buf();
        }
        let mut members: Vec<(String, Vec<u8>)> = Vec::new();
        let mut photos: Vec<(String, Vec<u8>)> = Vec::new();
        let mut photo = |e: &SourceEntry<'_>, name: String| {
            if e.photo {
                photos.push((name, test_png_bytes(8, 6)));
            }
        };
        match format {
            ImportFormat::MemloreZip => {
                let mut lines = String::new();
                for e in entries {
                    photo(e, format!("media/photo-{}.png", e.id));
                    let media = serde_json::json!([{
                        "id": format!("photo-{}", e.id), "file_name": "p.png",
                        "mime_type": "image/png",
                    }]);
                    let doc = e
                        .doc
                        .clone()
                        .unwrap_or_else(|| crate::yjs_doc::build_entry_yjs(&[e.text], &[]).0);
                    let line = serde_json::json!({
                        "id": e.id, "journal_id": "not-in-the-archive", "title": SOURCE_TITLE,
                        "entry_date": SOURCE_DATE, "created_at": SOURCE_DATE,
                        "updated_at": e.updated_at.unwrap_or(SOURCE_DATE), "content_text": e.text,
                        "yjs_doc_b64": B64.encode(doc), "tags": Vec::from_iter(e.tag),
                        "media": if e.photo { media } else { serde_json::json!([]) },
                    });
                    lines.push_str(&format!("{line}\n"));
                }
                for (name, text) in [
                    ("manifest.json", r#"{"schema_version":2}"#),
                    ("journals.json", "[]"),
                    ("tags.json", "[]"),
                    ("entries.jsonl", lines.as_str()),
                ] {
                    members.push((name.into(), text.into()));
                }
            }
            ImportFormat::DayOneZip => {
                let mut list = Vec::new();
                for e in entries {
                    photo(e, format!("photos/md5{}.png", e.id));
                    let listed = serde_json::json!([{
                        "identifier": e.id, "md5": format!("md5{}", e.id), "type": "png",
                    }]);
                    let modified = e.updated_at.unwrap_or(SOURCE_DATE);
                    let modified = chrono::DateTime::from_timestamp(modified, 0).unwrap();
                    let modified = modified.format("%Y-%m-%dT%H:%M:%SZ").to_string();
                    list.push(serde_json::json!({
                        "uuid": e.id, "text": format!("# {SOURCE_TITLE}\n\n{}", e.text),
                        "creationDate": ISO, "modifiedDate": modified, "tags": Vec::from_iter(e.tag),
                        "photos": if e.photo { listed } else { serde_json::json!([]) },
                    }));
                }
                let json = serde_json::json!({ "entries": list }).to_string();
                members.push(("Journal.json".into(), json.into()));
            }
            ImportFormat::JourneyZip => {
                for e in entries {
                    photo(e, format!("photos/{}.png", e.id));
                    let listed = vec![format!("{}.png", e.id)];
                    let json = serde_json::json!({
                        "id": e.id, "date_journal": e.updated_at.unwrap_or(SOURCE_DATE) * 1000,
                        "title": SOURCE_TITLE,
                        "text": e.text, "photos": if e.photo { listed } else { Vec::new() },
                        "tags": Vec::from_iter(e.tag),
                    });
                    members.push((format!("{}.json", e.id), json.to_string().into()));
                }
            }
            other => panic!("no fixture for {other:?}"),
        }
        let path = dir.join("source.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for (name, bytes) in members.into_iter().chain(photos) {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn merge_source(
        state: &AppState,
        format: &ImportFormat,
        entries: &[SourceEntry<'_>],
    ) -> ImportSummary {
        import_source(state, format, entries, ImportMode::MergeNewer)
    }

    fn import_source(
        state: &AppState,
        format: &ImportFormat,
        entries: &[SourceEntry<'_>],
        mode: ImportMode,
    ) -> ImportSummary {
        let dir = tempfile::tempdir().unwrap();
        let src = write_source(format, dir.path(), entries);
        import_data_inner(
            None,
            state,
            &make_key_state(),
            src.to_string_lossy().to_string(),
            format.clone(),
            mode,
            None,
        )
        .unwrap()
    }

    /// Stores a row of [`SOURCE_DATE`] in the first journal, `age` seconds
    /// older than the archive's copies.
    fn store_row(state: &AppState, id: &str, text: &str, age: i64, with_doc: bool) {
        let conn = state.lock().unwrap();
        let journal_id = db::list_journals(&conn, None).unwrap()[0].id.clone();
        let doc = with_doc.then(|| crate::yjs_doc::build_entry_yjs(&[text], &[]).0);
        let row = ImportedEntry {
            id: id.into(),
            journal_id: journal_id.clone(),
            entry_date: SOURCE_DATE,
            title: Some("Kept".into()),
            content_text: Some(text.into()),
            yjs_doc_b64: doc.map(|d| B64.encode(d)),
            preview_text: Some(text.into()),
            emotion: None,
            location_label: None,
            location_address: None,
            weather_summary: None,
            weather_icon: None,
            latitude: None,
            longitude: None,
            is_favorite: None,
            created_at: SOURCE_DATE - age,
            updated_at: SOURCE_DATE - age,
            tags: Vec::new(),
            media: Vec::new(),
            partial: false,
        };
        write_entry_row(&conn, id, &journal_id, &row).unwrap();
    }

    /// Everything the vault stores of its entries, trash included.
    fn stored_rows(state: &AppState) -> Vec<(serde_json::Value, Option<Vec<u8>>)> {
        let conn = state.lock().unwrap();
        let mut rows = db::list_all_entries_including_deleted(&conn).unwrap();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows.into_iter()
            .map(|row| {
                let doc = db::get_entry_content(&conn, &row.id).unwrap();
                (serde_json::to_value(row).unwrap(), doc)
            })
            .collect()
    }

    /// A row that is locked or invisible, or sits in a journal that is, keeps
    /// its flags, its text and its stamp when a newer copy is imported.
    #[test]
    fn a_newer_copy_of_a_protected_entry_changes_nothing() {
        fn move_to_journal(conn: &Connection, protect: impl FnOnce(&str)) {
            let journal = db::create_journal(conn, "Protected", None).unwrap().id;
            conn.execute("UPDATE entries SET journal_id = ?1", [&journal])
                .unwrap();
            protect(&journal);
        }
        type Protect = fn(&Connection);
        let protections: [(&str, Protect); 4] = [
            ("locked entry", |conn| {
                conn.execute("UPDATE entries SET is_locked = 1", [])
                    .unwrap();
            }),
            ("invisible entry", |conn| {
                conn.execute("UPDATE entries SET is_invisible = 1", [])
                    .unwrap();
            }),
            ("locked journal", |conn| {
                move_to_journal(conn, |id| db::set_journal_locked(conn, id, true).unwrap())
            }),
            ("invisible journal", |conn| {
                let vault = db::insert_invisible_vault(conn, "verifier").unwrap().id;
                move_to_journal(conn, |id| {
                    db::set_journal_invisible(conn, id, true, Some(&vault)).unwrap()
                })
            }),
        ];
        let tagged = |id, text| SourceEntry {
            photo: true,
            tag: Some("Added"),
            ..source_entry(id, text)
        };
        let same_text = tagged("ARCHIVE-ID", "Same text.");
        let same_id = tagged("STORED-ID", "A newer text.");
        // What hangs on the row, and what is queued.
        let around = |state: &AppState| {
            let conn = state.lock().unwrap();
            let tags = db::get_tags_for_entry(&conn, "STORED-ID").unwrap();
            let media = db::get_media_for_entry(&conn, "STORED-ID").unwrap();
            let pending = db::list_pending_entry_ids(&conn).unwrap();
            serde_json::to_value((tags, media, pending)).unwrap()
        };
        let mut cases = vec![(ImportFormat::MarkdownFolder, &same_text)];
        for format in FORMATS_WITH_IDS {
            cases.push((format.clone(), &same_text));
            cases.push((format, &same_id));
        }

        let mut failed = Vec::new();
        for (format, entry) in &cases {
            for (protection, protect) in &protections {
                let state = make_state();
                store_row(&state, "STORED-ID", "Same text.", 100, true);
                {
                    let conn = state.lock().unwrap();
                    let tag = db::upsert_tag_by_name(&conn, "Kept", None).unwrap();
                    db::add_tag_to_entry(&conn, "STORED-ID", &tag).unwrap();
                    protect(&conn);
                    db::mark_entry_synced(&conn, "STORED-ID", 1).unwrap();
                }
                let before = (stored_rows(&state), around(&state));

                let summary = merge_source(&state, format, std::slice::from_ref(*entry));

                let counts = (summary.imported, summary.skipped_duplicates);
                if (stored_rows(&state), around(&state)) != before
                    || counts != (0, 1)
                    || !summary.errors.is_empty()
                    || !summary.warnings.is_empty()
                {
                    failed.push(format!(
                        "{format:?}, {protection}, {}: {summary:?}",
                        entry.id
                    ));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// An entry without text says nothing about being the same as another one
    /// of its date: only its id does.
    #[test]
    fn photo_only_entries_of_one_date_all_arrive() {
        let photo_only = |id| SourceEntry {
            photo: true,
            ..source_entry(id, "")
        };
        let mut failed = Vec::new();
        for format in FORMATS_WITH_IDS {
            let state = make_state();
            merge_source(&state, &format, &[photo_only("PHOTO-01")]);

            let second = merge_source(
                &state,
                &format,
                &[photo_only("PHOTO-01"), photo_only("PHOTO-02")],
            );

            let conn = state.lock().unwrap();
            let mut held: Vec<_> = db::list_all_entries(&conn)
                .unwrap()
                .into_iter()
                .map(|e| (e.id, e.media_count))
                .collect();
            held.sort();
            let expected = [("PHOTO-01".to_string(), 1), ("PHOTO-02".to_string(), 1)];
            if held != expected || (second.imported, second.skipped_duplicates) != (1, 1) {
                failed.push(format!("{format:?}: {held:?}, {second:?}"));
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// The export holds the text from before the edit, so only the id tells
    /// that it is the same entry. A Memlore row may have no document yet: its
    /// newer text stays too.
    #[test]
    fn an_entry_edited_since_its_export_is_not_duplicated_by_that_export() {
        let mut cases = FORMATS_WITH_IDS.map(|format| (format, true)).to_vec();
        cases.push((ImportFormat::MemloreZip, false));
        let mut failed = Vec::new();
        for (format, with_doc) in cases {
            let state = make_state();
            store_row(&state, "EDITED-ID", "The edited text.", -100, with_doc);
            let before = stored_rows(&state);

            let exported = source_entry("EDITED-ID", "The text of the export.");
            let summary = merge_source(&state, &format, &[exported]);

            let counts = (summary.imported, summary.skipped_duplicates);
            if stored_rows(&state) != before || counts != (0, 1) {
                failed.push(format!("{format:?}, document {with_doc}: {summary:?}"));
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Of several rows with the archive entry's date and text, the live one
    /// that nothing protects takes the newer copy, else the trashed one.
    #[test]
    fn a_newer_copy_goes_to_the_live_unprotected_row_of_its_date_and_text() {
        for format in [
            ImportFormat::MemloreZip,
            ImportFormat::DayOneZip,
            ImportFormat::JourneyZip,
            ImportFormat::MarkdownFolder,
        ] {
            for expected in ["LIVE-ROW", "TRASHED-ROW"] {
                let state = make_state();
                for (id, age) in [("LIVE-ROW", 300), ("LOCKED-ROW", 100), ("TRASHED-ROW", 200)] {
                    store_row(&state, id, "Same text.", age, true);
                }
                {
                    let conn = state.lock().unwrap();
                    db::set_entry_locked(&conn, "LOCKED-ROW", true).unwrap();
                    db::trash_entry(&conn, "TRASHED-ROW", SOURCE_DATE).unwrap();
                    if expected != "LIVE-ROW" {
                        db::set_entry_locked(&conn, "LIVE-ROW", true).unwrap();
                    }
                }

                let summary =
                    merge_source(&state, &format, &[source_entry("ARCHIVE-ID", "Same text.")]);

                assert_eq!(summary.imported, 1, "{format:?}: {summary:?}");
                let conn = state.lock().unwrap();
                let rows = db::list_all_entries_including_deleted(&conn).unwrap();
                assert_eq!(rows.len(), 3, "{format:?}");
                let changed: Vec<_> = rows
                    .iter()
                    .filter(|e| e.title.as_deref() == Some(SOURCE_TITLE))
                    .map(|e| (e.id.as_str(), e.is_deleted))
                    .collect();
                assert_eq!(changed, [(expected, false)], "{format:?}");
            }
        }
    }

    /// The first entry replaces a row's text by its id; the second one has the
    /// text that row had before, and must not replace what was just imported.
    #[test]
    fn an_entry_does_not_match_a_text_that_this_import_replaced() {
        for format in FORMATS_WITH_IDS {
            let state = make_state();
            store_row(&state, "FIRST-ID", "The old text.", 100, true);

            let summary = merge_source(
                &state,
                &format,
                &[
                    source_entry("FIRST-ID", "The new text."),
                    source_entry("SECOND-ID", "The old text."),
                ],
            );

            assert_eq!(summary.imported, 2, "{format:?}: {summary:?}");
            let conn = state.lock().unwrap();
            let text = |id: &str| db::get_entry(&conn, id).unwrap()?.content_text;
            assert_eq!(text("FIRST-ID").as_deref(), Some("The new text."));
            assert_eq!(text("SECOND-ID").as_deref(), Some("The old text."));
        }
    }

    // ─── The body of a row that takes a newer copy ───────────────────────

    /// The row's new document replaces the old one where a peer still holds
    /// that. A document of its own under the old id would show both texts there.
    #[test]
    fn a_newer_copy_shows_its_text_once_on_a_peer_that_holds_the_old_one() {
        // A text file only matches a row that has its text.
        let mut cases = vec![(ImportFormat::MarkdownFolder, "The old text.")];
        cases.extend(FORMATS_WITH_IDS.map(|format| (format, "The new text.")));
        let mut failed = Vec::new();
        for (format, new_text) in &cases {
            for trashed in [false, true] {
                let state = make_state();
                store_row(&state, "STORED-ID", "The old text.", 100, true);
                if trashed {
                    db::trash_entry(&state.lock().unwrap(), "STORED-ID", SOURCE_DATE).unwrap();
                }
                let (_, before) = stored_rows(&state).remove(0);

                let summary = merge_source(&state, format, &[source_entry("STORED-ID", new_text)]);

                let (_, after) = stored_rows(&state).remove(0);
                let peer = crate::sync::entry_sync::merge_yjs_full_state_updates(
                    &before.unwrap(),
                    after.as_deref().unwrap(),
                )
                .unwrap();
                let shown = [after.unwrap(), peer]
                    .map(|doc| crate::yjs_doc::extract_entry_text(&doc).unwrap().0);
                if summary.imported != 1 || shown != [*new_text, *new_text] {
                    failed.push(format!(
                        "{format:?}, trashed {trashed}: {shown:?}, {summary:?}"
                    ));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// An archive of this vault shares history with the row. Its document wins
    /// whether it descends from the stored one or both changed since, and a
    /// peer that holds either of them ends with it.
    #[test]
    fn a_newer_copy_with_shared_history_wins_on_every_peer() {
        use crate::sync::entry_sync::merge_yjs_full_state_updates;
        use crate::yjs_doc::extract_structure_dump;
        use yrs::updates::decoder::Decode;
        use yrs::{
            Doc, ReadTxn, StateVector, Transact, Update, XmlElementPrelim, XmlFragment,
            XmlTextPrelim,
        };

        fn edited(
            doc: &[u8],
            edit: impl FnOnce(&yrs::XmlFragmentRef, &mut yrs::TransactionMut<'_>),
        ) -> Vec<u8> {
            let update = Update::decode_v1(doc).unwrap();
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment("default");
            doc.transact_mut().apply_update(update).unwrap();
            edit(&fragment, &mut doc.transact_mut());
            let update = doc
                .transact()
                .encode_state_as_update_v1(&StateVector::default());
            update
        }
        let add = |doc: &[u8], text: &str| {
            edited(doc, |fragment, txn| {
                let block = fragment.push_back(txn, XmlElementPrelim::empty("paragraph"));
                block.push_back(txn, XmlTextPrelim::new(text));
            })
        };
        let (base, ..) = crate::yjs_doc::build_entry_yjs(&["Shared."], &[("photo-1", "image")]);
        let without_photo = edited(&base, |fragment, txn| fragment.remove(txn, 1));

        for (case, stored, archived) in [
            ("descends", base.clone(), add(&base, "Added.")),
            ("both edited", add(&base, "Here."), add(&base, "There.")),
            ("same text, photo removed here", without_photo, base.clone()),
        ] {
            let state = make_state();
            store_row(&state, "STORED-ID", "Shared.", 100, true);
            state
                .lock()
                .unwrap()
                .execute("UPDATE entries SET yjs_doc = ?1", [&stored])
                .unwrap();
            let (text, _) = crate::yjs_doc::extract_entry_text(&archived).unwrap();
            let copy = SourceEntry {
                doc: Some(archived.clone()),
                ..source_entry("STORED-ID", &text)
            };

            let summary = merge_source(&state, &ImportFormat::MemloreZip, &[copy]);

            assert_eq!(summary.imported, 1, "{case}: {summary:?}");
            let doc = stored_rows(&state).remove(0).1.unwrap();
            let wanted = extract_structure_dump(&archived);
            for (holder, doc) in [
                ("here", doc.clone()),
                (
                    "peer with the stored one",
                    merge_yjs_full_state_updates(&stored, &doc).unwrap(),
                ),
                (
                    "peer with the archived one",
                    merge_yjs_full_state_updates(&archived, &doc).unwrap(),
                ),
            ] {
                assert_eq!(extract_structure_dump(&doc), wanted, "{case}, {holder}");
            }
        }
    }

    /// A body that cannot be written whole costs the archive's entry, not the
    /// stored one, and the import goes on.
    #[test]
    fn a_copy_whose_body_cannot_be_written_leaves_the_row_and_is_reported() {
        use yrs::{
            Doc, MapPrelim, ReadTxn, StateVector, Transact, Xml, XmlElementPrelim, XmlFragment,
        };

        let uncopyable = {
            let doc = Doc::new();
            let fragment = doc.get_or_insert_xml_fragment("default");
            let mut txn = doc.transact_mut();
            let block = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            block.insert_attribute(&mut txn, "data", MapPrelim::default());
            txn.encode_state_as_update_v1(&StateVector::default())
        };
        let huge = "x".repeat(memlore_core::outbox::MAX_YJS_DOC_BYTES + 1);
        let (oversized, ..) = crate::yjs_doc::build_entry_yjs(&[huge.as_str()], &[]);
        for (case, doc) in [
            ("uncopyable node", uncopyable),
            ("oversized", oversized),
            ("text without a document", Vec::new()),
        ] {
            let state = make_state();
            store_row(&state, "STORED-ID", "The old text.", 100, true);
            let before = stored_rows(&state);
            let copy = SourceEntry {
                doc: Some(doc),
                ..source_entry("STORED-ID", "The new text.")
            };

            let summary = merge_source(
                &state,
                &ImportFormat::MemloreZip,
                &[copy, source_entry("THE-NEXT-ONE", "Another text.")],
            );

            assert_eq!(summary.imported, 1, "{case}: {summary:?}");
            let reported = |e: &String| e.starts_with("update entry STORED-ID: ");
            assert_eq!(
                summary.errors.iter().filter(|e| reported(e)).count(),
                1,
                "{case}: {summary:?}"
            );
            let after = stored_rows(&state);
            assert_eq!(after.len(), 2, "{case}");
            assert!(after.contains(&before[0]), "{case}: the row changed");
        }
    }

    /// A document of `levels` nested quotes in `root`. yrs removes one with a call per
    /// level, so keep it to a few thousand: far more overflow the stack.
    fn nested_doc(root: &str, levels: usize) -> Vec<u8> {
        use yrs::{Transact, XmlElementPrelim, XmlFragment};
        let doc = yrs::Doc::with_client_id(1);
        let fragment = doc.get_or_insert_xml_fragment(root);
        {
            let mut txn = doc.transact_mut();
            let mut block = fragment.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            for _ in 1..levels {
                block = block.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            }
        }
        encode_yjs(&doc)
    }

    /// A stored document that does not load, or that nests so deep that removing
    /// its body could overflow the stack, is no body to descend from: the
    /// archive's replaces it, which is how a broken entry is repaired. Such a
    /// one in the archive replaces nothing.
    #[test]
    fn a_stored_document_that_does_not_load_is_replaced_by_the_archives() {
        let broken = vec![0xff, 0x00, 0x13];
        for (bad, archive_is_broken) in [
            (broken.clone(), false),
            (broken, true),
            (nested_doc("default", 3_000), false),
            (nested_doc("default", 3_000), true),
        ] {
            let state = make_state();
            store_row(&state, "STORED-ID", "The old text.", 100, true);
            state
                .lock()
                .unwrap()
                .execute("UPDATE entries SET yjs_doc = ?1", [&bad])
                .unwrap();
            let before = stored_rows(&state);
            let (doc, ..) = crate::yjs_doc::build_entry_yjs(&["The new text."], &[]);
            let copy = SourceEntry {
                doc: Some(if archive_is_broken {
                    bad.clone()
                } else {
                    doc.clone()
                }),
                ..source_entry("STORED-ID", "The new text.")
            };

            let summary = merge_source(&state, &ImportFormat::MemloreZip, &[copy]);

            let after = stored_rows(&state);
            if archive_is_broken {
                assert_eq!(summary.imported, 0, "{summary:?}");
                let reported = |e: &&String| e.starts_with("update entry STORED-ID: ");
                assert_eq!(summary.errors.iter().filter(reported).count(), 1);
                assert!(after == before, "the row changed");
            } else {
                assert_eq!(summary.imported, 1, "{summary:?}");
                assert!(after[0].1.as_ref() == Some(&doc), "not the archive's");
            }
        }
    }

    /// `doc`, which has no deletions, with one of client 1's block at `clock`.
    fn deleting(mut doc: Vec<u8>, clock: u8) -> Vec<u8> {
        assert_eq!(doc.pop(), Some(0), "no delete set");
        // One client, 1, with one range: `clock`, length 1.
        doc.extend([1, 1, 1, clock, 1]);
        doc
    }

    /// What client 2 adds inside the one node of `parent`, which client 1 made,
    /// without that node: `levels` nested quotes.
    fn nested_in_a_missing_node(parent: &[u8], levels: usize) -> Vec<u8> {
        use yrs::updates::decoder::Decode;
        use yrs::{ReadTxn, StateVector, Transact, XmlElementPrelim, XmlFragment};
        let doc = yrs::Doc::with_client_id(2);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        txn.apply_update(yrs::Update::decode_v1(parent).unwrap())
            .unwrap();
        let mut block = fragment.get(&txn, 0).unwrap().into_xml_element().unwrap();
        for _ in 0..levels {
            block = block.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
        }
        txn.encode_state_as_update_v1(&StateVector::from_iter([(1, 1)]))
    }

    /// A text that turns on another mark before each of its characters. Written
    /// block by block, for yrs would take a time that grows with the square.
    fn many_marks_doc(marks: u32) -> Vec<u8> {
        use yrs::encoding::write::Write;
        // One client with this many blocks, 1, from clock 0 on.
        let mut doc = vec![1];
        doc.write_var(1 + 2 * marks);
        doc.extend([1, 0]);
        // An XML text in the root.
        doc.extend([7, 1]);
        doc.write_string("default");
        doc.write_u8(6);
        for n in 0..marks {
            match n {
                // A mark as the first child of block 0.
                0 => doc.extend([6, 0, 1, 0]),
                // A mark after the last character.
                _ => {
                    doc.extend([6 | 0x80, 1]);
                    doc.write_var(2 * n);
                }
            }
            doc.write_string(&format!("m{n}"));
            doc.write_string("true");
            // A character after the mark.
            doc.extend([4 | 0x80, 1]);
            doc.write_var(2 * n + 1);
            doc.write_string("a");
        }
        doc.push(0);
        doc
    }

    /// `levels` elements inside each other, and the outermost one deleted, in
    /// blocks of client 1 that come in three sections. The second one repeats
    /// what the first one starts with, so yrs skips it. In a copy that yrs
    /// encodes, all of them follow each other in one section: its ids shift, and
    /// the elements lose their parents.
    fn nested_across_sections(levels: u32) -> Vec<u8> {
        use yrs::encoding::write::Write;
        let removed = |doc: &mut Vec<u8>| {
            doc.write_u8(0);
            doc.write_var(levels);
        };
        let mut doc = vec![3];
        // Two blocks of client 1 from clock 0 on: removed ones, and an element
        // in the root `x`.
        doc.extend([2, 1, 0]);
        removed(&mut doc);
        doc.extend([7, 1]);
        doc.write_string("x");
        doc.write_u8(3);
        doc.write_string("a");
        // The removed ones again.
        doc.extend([1, 1, 0]);
        removed(&mut doc);
        // Elements, each in the block before it.
        doc.write_var(levels);
        doc.write_u8(1);
        doc.write_var(levels + 1);
        for n in 0..levels {
            doc.extend([7, 0, 1]);
            doc.write_var(levels + n);
            doc.write_u8(3);
            doc.write_string("a");
        }
        // One client, 1, with one deleted range: the first element.
        doc.extend([1, 1, 1]);
        doc.write_var(levels);
        doc.write_u8(1);
        doc
    }

    /// No path stores a document that the app could not handle later: an insert
    /// refuses it as an overwrite does, and the rest of the import is done.
    #[test]
    fn an_insert_refuses_a_document_that_an_overwrite_would_refuse() {
        use yrs::{Array, ArrayPrelim, Map, MapPrelim, Transact};

        let huge = "x".repeat(memlore_core::outbox::MAX_YJS_DOC_BYTES + 1);
        let nested_values = {
            let doc = yrs::Doc::with_client_id(1);
            let mut map = doc.get_or_insert_map("x");
            for _ in 0..1_500 {
                let mut txn = doc.transact_mut();
                let array = map.insert(&mut txn, "k", ArrayPrelim::default());
                map = array.push_back(&mut txn, MapPrelim::default());
            }
            encode_yjs(&doc)
        };
        let subdocument = {
            let doc = yrs::Doc::with_client_id(1);
            let map = doc.get_or_insert_map("x");
            map.insert(&mut doc.transact_mut(), "k", yrs::Doc::new());
            encode_yjs(&doc)
        };
        // One block of client 1 in the root `x`: content of kind 2, length 1. yrs
        // reads one string more than that, and encodes the number it read.
        let old_json = vec![1, 1, 1, 0, 2, 1, 1, b'x', 1, 1, b'1', 1, b'1', 0];
        for (case, doc, reason) in [
            ("nested too deep", nested_doc("default", 3_000), "nested"),
            (
                "nested too deep and deleted",
                // yrs deletes with a call per level too, as soon as it loads this one.
                deleting(nested_doc("default", 3_000), 0),
                "nested",
            ),
            (
                "nested too deep in another root",
                deleting(nested_doc("x", 3_000), 0),
                "nested",
            ),
            (
                "nested too deep under a key of a root",
                deleting(nested_values, 0),
                "nested",
            ),
            (
                "nested in a node it lacks",
                nested_in_a_missing_node(&nested_doc("default", 1), 1),
                "lacks",
            ),
            (
                "deletes what it lacks",
                deleting(nested_doc("default", 1), 99),
                "lacks",
            ),
            (
                "nested too deep across sections",
                nested_across_sections(3_000),
                "sections",
            ),
            ("a subdocument", subdocument, "kind of content"),
            ("old JSON content", old_json, "kind of content"),
            ("too many marks", many_marks_doc(3_000), "marks"),
            ("not a document", vec![0xff, 0x00, 0x13], "decode"),
            (
                "oversized",
                crate::yjs_doc::build_entry_yjs(&[huge.as_str()], &[]).0,
                "exceeds",
            ),
        ] {
            for mode in [ImportMode::MergeNewer, ImportMode::ReplaceAll] {
                let state = make_state();
                let refused = SourceEntry {
                    doc: Some(doc.clone()),
                    ..source_entry("THE-REFUSED-ONE", "Its text.")
                };
                let started = std::time::Instant::now();

                let summary = import_source(
                    &state,
                    &ImportFormat::MemloreZip,
                    &[refused, source_entry("THE-NEXT-ONE", "Another text.")],
                    mode,
                );

                let took = started.elapsed();
                assert!(took.as_secs() < 20, "{case}: took {took:?}");
                assert_eq!(summary.imported, 1, "{case}: {summary:?}");
                let reported = |e: &&String| {
                    e.starts_with("insert entry THE-REFUSED-ONE: ") && e.contains(reason)
                };
                assert_eq!(
                    summary.errors.iter().filter(reported).count(),
                    1,
                    "{case}: {summary:?}"
                );
                let conn = state.lock().unwrap();
                assert_eq!(db::list_pending_entry_ids(&conn).unwrap(), ["THE-NEXT-ONE"]);
                assert_eq!(db::list_all_entries(&conn).unwrap().len(), 1, "{case}");
            }
        }
    }

    /// On its own an archive's document drops the blocks whose parent it has
    /// only as a removed one, so the check does not see them. The stored document
    /// has a node under that id: they must not come back in it.
    #[test]
    fn a_merge_brings_back_nothing_that_the_check_did_not_see() {
        let stored = nested_doc("default", 1);
        let mut orphans = nested_in_a_missing_node(&stored, 3_000);
        assert_eq!((orphans[0], orphans.pop()), (1, Some(0)));
        orphans[0] = 2;
        // One block of client 1, from clock 0 on: removed, length 1. No deletions.
        orphans.extend([1, 1, 0, 0, 1, 0]);
        check_entry_body(&orphans).unwrap();
        let state = make_state();
        store_row(&state, "STORED-ID", "The old text.", 100, true);
        state
            .lock()
            .unwrap()
            .execute("UPDATE entries SET yjs_doc = ?1", [&stored])
            .unwrap();
        let copy = SourceEntry {
            doc: Some(orphans),
            ..source_entry("STORED-ID", "The new text.")
        };

        let summary = merge_source(&state, &ImportFormat::MemloreZip, &[copy]);

        assert_eq!(summary.imported, 1, "{summary:?}");
        let written = stored_rows(&state).remove(0).1.unwrap();
        let peer = merge_yjs_full_state_updates(&stored, &written).unwrap();
        assert_eq!(check_entry_body(&peer), Ok(()));
    }

    // ─── What sync publishes of an import ────────────────────────────────

    fn is_pending(conn: &Connection, id: &str) -> bool {
        let pending = db::list_pending_entry_ids(conn).unwrap();
        pending.iter().any(|p| p == id)
    }

    /// A row that takes the archive's copy or comes back with it beats what
    /// peers hold of it, a tombstone too, and is pushed. What an archive does
    /// not know of the row stays.
    #[test]
    fn an_overwrite_and_a_revival_are_stamped_above_the_row_and_queued() {
        // A text file only matches a row that has its text.
        let mut formats = vec![(ImportFormat::MarkdownFolder, "The old text.")];
        formats.extend(FORMATS_WITH_IDS.map(|format| (format, "The new text.")));
        let started = now_unix();
        let mut failed = Vec::new();
        for (format, new_text) in &formats {
            let mut cases = vec!["older", "trashed", "purged"];
            if matches!(format, ImportFormat::DayOneZip | ImportFormat::JourneyZip) {
                cases.push("newer without a document");
            }
            for case in cases {
                let state = make_state();
                let healed = case == "newer without a document";
                let age = if healed { -100 } else { 100 };
                store_row(&state, "STORED-ID", "The old text.", age, !healed);
                let before = {
                    let conn = state.lock().unwrap();
                    conn.execute(
                        "UPDATE entries SET cover_media_id = 'the-cover', \
                             content_language = 'vi', entry_date_user_edited = 1",
                        [],
                    )
                    .unwrap();
                    match case {
                        // By a device whose clock is ahead.
                        "trashed" => db::trash_entry(&conn, "STORED-ID", started + 9_000).unwrap(),
                        "purged" => {
                            db::trash_entry(&conn, "STORED-ID", SOURCE_DATE).unwrap();
                            db::purge_entry_mark(&conn, "STORED-ID").unwrap();
                        }
                        _ => {}
                    }
                    db::mark_entry_synced(&conn, "STORED-ID", 1).unwrap();
                    db::get_entry(&conn, "STORED-ID").unwrap().unwrap()
                };

                let summary = merge_source(&state, format, &[source_entry("STORED-ID", new_text)]);

                let conn = state.lock().unwrap();
                let after = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
                let stamped = if before.is_deleted {
                    after.updated_at >= started.max(before.updated_at + 2)
                } else {
                    after.updated_at == SOURCE_DATE.max(before.updated_at + 1)
                };
                let kept = |e: &db::Entry| {
                    (
                        e.created_at,
                        e.cover_media_id.clone(),
                        e.content_language.clone(),
                        e.entry_date_user_edited,
                    )
                };
                if summary.imported != 1
                    || after.is_deleted
                    || !stamped
                    || kept(&after) != kept(&before)
                    || !is_pending(&conn, "STORED-ID")
                {
                    failed.push(format!("{format:?}, {case}: {before:?} -> {after:?}"));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Mood, favourite, place, weather and title of a row.
    fn details(e: &db::Entry) -> serde_json::Value {
        serde_json::json!([
            [e.title, e.emotion, e.is_favorite],
            [
                e.latitude,
                e.longitude,
                e.location_label,
                e.location_address
            ],
            [e.weather_summary, e.weather_icon],
        ])
    }

    const SET_DETAILS: &str = "UPDATE entries SET emotion = 'good', is_favorite = 1, \
         latitude = 1.5, longitude = 2.5, location_label = 'Home', location_address = '1 Street', \
         weather_summary = 'Sunny', weather_icon = 'sun'";

    /// What another app's export does not say is not a change: the row keeps it.
    /// A Memlore archive says everything.
    #[test]
    fn a_copy_that_lacks_a_field_does_not_erase_the_rows() {
        let place = serde_json::json!([1.5, 2.5, "Home", "1 Street"]);
        let weather = serde_json::json!(["Sunny", "sun"]);
        let mut failed = Vec::new();
        for (format, title) in [
            (ImportFormat::DayOneZip, SOURCE_TITLE),
            (ImportFormat::JourneyZip, SOURCE_TITLE),
            (ImportFormat::MarkdownFolder, SOURCE_TITLE),
            (ImportFormat::PlainTextFolder, "Kept"),
            (ImportFormat::MemloreZip, SOURCE_TITLE),
        ] {
            for trashed in [false, true] {
                let state = make_state();
                store_row(&state, "STORED-ID", "The text.", 100, true);
                {
                    let conn = state.lock().unwrap();
                    conn.execute(SET_DETAILS, []).unwrap();
                    if trashed {
                        db::trash_entry(&conn, "STORED-ID", SOURCE_DATE).unwrap();
                    }
                }

                let summary =
                    merge_source(&state, &format, &[source_entry("STORED-ID", "The text.")]);

                let conn = state.lock().unwrap();
                let row = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
                let wanted = if format == ImportFormat::MemloreZip {
                    serde_json::json!([
                        [title, null, false],
                        [null, null, null, null],
                        [null, null]
                    ])
                } else {
                    serde_json::json!([[title, "good", true], place, weather])
                };
                if summary.imported != 1 || row.is_deleted || details(&row) != wanted {
                    failed.push(format!("{format:?}, trashed {trashed}: {}", details(&row)));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// What Day One does say wins, and a place or a weather is never put
    /// together from two different ones.
    #[test]
    fn a_day_one_copy_replaces_what_it_states() {
        use std::io::Write as _;
        for (stated, wanted) in [
            (
                serde_json::json!({
                    "isStarred": false,
                    "location": { "latitude": 9.0, "longitude": 8.0, "placeName": "Office" },
                    "weather": { "conditionsDescription": "Rain" },
                }),
                serde_json::json!([
                    ["Kept", "good", false],
                    [9.0, 8.0, "Office", null],
                    ["Rain", null]
                ]),
            ),
            // The row's own place: its address is still that place's.
            (
                serde_json::json!({ "location": { "latitude": 1.5, "longitude": 2.5 } }),
                serde_json::json!([
                    ["Kept", "good", true],
                    [1.5, 2.5, "Home", "1 Street"],
                    ["Sunny", "sun"]
                ]),
            ),
        ] {
            let state = make_state();
            store_row(&state, "STORED-ID", "The text.", 100, true);
            state.lock().unwrap().execute(SET_DETAILS, []).unwrap();
            let mut entry = serde_json::json!({
                "uuid": "STORED-ID", "text": "The text.", "creationDate": "2024-01-15T10:30:00Z",
            });
            let fields = entry.as_object_mut().unwrap();
            fields.extend(stated.as_object().unwrap().clone());
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("dayone.zip");
            let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            zip.start_file("Journal.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(
                serde_json::json!({ "entries": [entry] })
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
            zip.finish().unwrap();

            import_data_inner(
                None,
                &state,
                &make_key_state(),
                path.to_string_lossy().to_string(),
                ImportFormat::DayOneZip,
                ImportMode::MergeNewer,
                None,
            )
            .unwrap();

            let conn = state.lock().unwrap();
            let row = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
            assert_eq!(details(&row), wanted);
        }
    }

    /// A trash stamp says nothing about which text is newer, so an entry comes
    /// back with its own body unless the archive's has something it lacks. It
    /// still gains the archive's tags and media.
    #[test]
    fn a_trashed_entry_comes_back_with_its_own_newer_body() {
        let with_paragraph = |doc: &[u8], text: &str| {
            let doc = decode_yjs(doc);
            append_paragraph(&doc, text);
            encode_yjs(&doc)
        };
        let (exported, ..) = crate::yjs_doc::build_entry_yjs(&["Exported."], &[]);
        let (blank, ..) = crate::yjs_doc::build_entry_yjs(&[""], &[]);
        let edited = with_paragraph(&exported, "Edited.");
        let newer = with_paragraph(&edited, "More.");
        let own = "Exported.\nEdited.";
        for (case, archived, archived_text, wanted) in [
            ("edited since", exported, "Exported.", own),
            ("no document", Vec::new(), "", own),
            ("text without a document", Vec::new(), "Exported.", own),
            ("blank", blank, "", own),
            ("empty update", vec![0, 0], "", own),
            (
                "newer archive",
                newer,
                "Exported.\nEdited.\nMore.",
                "Exported.\nEdited.\nMore.",
            ),
        ] {
            let state = make_state();
            store_row(&state, "STORED-ID", own, 100, true);
            let started = now_unix();
            let before = {
                let conn = state.lock().unwrap();
                conn.execute("UPDATE entries SET yjs_doc = ?1", [&edited])
                    .unwrap();
                conn.execute(SET_DETAILS, []).unwrap();
                db::trash_entry(&conn, "STORED-ID", started + 9_000).unwrap();
                db::mark_entry_synced(&conn, "STORED-ID", 1).unwrap();
                db::get_entry(&conn, "STORED-ID").unwrap().unwrap()
            };
            let copy = SourceEntry {
                photo: true,
                tag: Some("Added"),
                doc: Some(archived),
                ..source_entry("STORED-ID", archived_text)
            };

            let summary = merge_source(&state, &ImportFormat::MemloreZip, &[copy]);

            assert_eq!(summary.imported, 1, "{case}: {summary:?}");
            let conn = state.lock().unwrap();
            let row = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
            assert_eq!(
                (row.is_deleted, row.trashed_at, row.updated_at),
                (false, None, before.updated_at + 2),
                "{case}"
            );
            assert!(is_pending(&conn, "STORED-ID"), "{case}");
            let doc = db::get_entry_content(&conn, "STORED-ID").unwrap().unwrap();
            let shown = crate::yjs_doc::extract_entry_text(&doc).unwrap().0;
            assert_eq!(shown, wanted, "{case}");
            assert_eq!(row.content_text.as_deref(), Some(wanted), "{case}");
            assert_eq!(details(&row) == details(&before), wanted == own, "{case}");
            assert_eq!(row.media_count, 1, "{case}");
            let tags = db::get_tags_for_entry(&conn, "STORED-ID").unwrap();
            assert_eq!(tags.len(), 1, "{case}");
        }
    }

    /// A stamp far ahead would win over every edit on every device for ever.
    #[test]
    fn a_stamp_ahead_of_the_clock_is_capped_and_loses_to_a_later_edit() {
        // 9999-01-01: the last year Day One's dates can say.
        const FAR: i64 = 253_370_764_800;
        let ceiling = || now_unix() + crate::sync::engine::MAX_CLOCK_SKEW_SECS;
        let mut cases = FORMATS_WITH_IDS.map(|format| (format, FAR)).to_vec();
        cases.push((ImportFormat::MemloreZip, i64::MAX));
        cases.push((ImportFormat::MemloreZip, i64::MIN));
        for (format, stamp) in cases {
            for case in ["new", "live", "trashed", "replace all"] {
                let state = make_state();
                if case != "new" {
                    store_row(&state, "STORED-ID", "The old text.", 100, true);
                }
                if case == "trashed" {
                    db::trash_entry(&state.lock().unwrap(), "STORED-ID", SOURCE_DATE).unwrap();
                }
                let mode = match case {
                    "replace all" => ImportMode::ReplaceAll,
                    _ => ImportMode::MergeNewer,
                };
                let copy = SourceEntry {
                    updated_at: Some(stamp),
                    ..source_entry("STORED-ID", "The new text.")
                };

                import_source(&state, &format, &[copy], mode);

                let conn = state.lock().unwrap();
                let imported = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
                let at = imported.updated_at;
                assert!(
                    (0..=ceiling()).contains(&at),
                    "{format:?}, {stamp}, {case}: {at}"
                );
                let edited = db::update_entry(&conn, "STORED-ID", Some("Mine"), None, None);
                assert!(edited.unwrap().updated_at > at, "{format:?}, {case}");
            }
        }

        for known in [false, true] {
            let state = make_state();
            if known {
                let conn = state.lock().unwrap();
                db::upsert_journal(&conn, "THE-JOURNAL", "Here", None, 1, 1, 0).unwrap();
            }
            merge_journal(&state, "THE-JOURNAL", i64::MAX);
            let conn = state.lock().unwrap();
            let journal = db::get_journal(&conn, "THE-JOURNAL").unwrap().unwrap();
            assert_eq!(journal.name, "Archived");
            assert!(journal.updated_at <= ceiling(), "{}", journal.updated_at);
            let renamed = db::update_journal(&conn, "THE-JOURNAL", "Mine", None).unwrap();
            assert!(renamed.updated_at > journal.updated_at);
        }
    }

    /// The archive's tags and media join the row's own, once, however often the
    /// row takes a copy. The cover stays, even when it is a video, which a new
    /// photo otherwise replaces.
    #[test]
    fn a_row_that_takes_a_copy_gains_its_tags_and_media_and_loses_none() {
        let mut formats = vec![(ImportFormat::MarkdownFolder, "The old text.", false)];
        formats.extend(FORMATS_WITH_IDS.map(|format| (format, "The new text.", true)));
        for (format, text, photo) in formats {
            let state = make_state();
            let root = tempfile::tempdir().unwrap();
            set_media_root(&state, root.path());
            store_row(&state, "STORED-ID", "The old text.", 100, true);
            {
                let conn = state.lock().unwrap();
                let tag = db::upsert_tag_by_name(&conn, "Kept", None).unwrap();
                db::add_tag_to_entry(&conn, "STORED-ID", &tag).unwrap();
                db::insert_imported_media(
                    &conn,
                    "kept-video",
                    "STORED-ID",
                    "v.mp4",
                    "video/mp4",
                    "/nowhere/v.mp4",
                    None,
                    "attached",
                )
                .unwrap();
            }

            for round in ["overwrite", "revival"] {
                let copy = SourceEntry {
                    photo,
                    tag: Some("Added"),
                    ..source_entry("STORED-ID", text)
                };
                let summary = merge_source(&state, &format, &[copy]);
                assert_eq!(summary.imported, 1, "{format:?}, {round}: {summary:?}");

                let conn = state.lock().unwrap();
                let entry = db::get_entry(&conn, "STORED-ID").unwrap().unwrap();
                assert_eq!(entry.cover_media_id.as_deref(), Some("kept-video"));
                assert_eq!(
                    entry.media_count,
                    1 + i64::from(photo),
                    "{format:?}, {round}"
                );
                let mut tags: Vec<_> = db::get_tags_for_entry(&conn, "STORED-ID")
                    .unwrap()
                    .into_iter()
                    .map(|t| t.name)
                    .collect();
                tags.sort();
                assert_eq!(tags, ["Added", "Kept"], "{format:?}, {round}");
                db::trash_entry(&conn, "STORED-ID", now_unix()).unwrap();
            }
        }
    }

    /// Peers refuse such an id on every pull. The entry gets one of its own,
    /// the same at every import, so that an entry which only its id identifies
    /// is found again.
    #[test]
    fn an_entry_with_an_id_that_sync_refuses_is_queued_and_found_again() {
        let long = "a".repeat(db::MAX_SAFE_ID_BYTES + 1);
        for format in FORMATS_WITH_IDS {
            for id in ["x", "an id", &long] {
                for photo in [false, true] {
                    let case = format!("{format:?}, {id:?}, photo-only {photo}");
                    let state = make_state();
                    let text = if photo { "" } else { "The text." };
                    let import = || {
                        let entry = SourceEntry {
                            photo,
                            ..source_entry(id, text)
                        };
                        let summary = merge_source(&state, &format, &[entry]);
                        let rows = db::list_all_entries(&state.lock().unwrap()).unwrap();
                        let ids: Vec<_> = rows.into_iter().map(|e| e.id).collect();
                        ((summary.imported, summary.skipped_duplicates), ids)
                    };

                    let (counts, ids) = import();
                    assert_eq!((counts, ids.len()), ((1, 0), 1), "{case}");
                    {
                        let conn = state.lock().unwrap();
                        assert!(db::is_safe_id(&ids[0]), "{case}: {ids:?}");
                        assert!(is_pending(&conn, &ids[0]), "{case}");
                        // Only the id tells that it is the same entry.
                        conn.execute("UPDATE entries SET content_text = 'Edited.'", [])
                            .unwrap();
                    }
                    assert_eq!(import(), ((0, 1), ids), "{case}");
                }
            }

            // An older build stored the archive's id as it was.
            let state = make_state();
            store_row(&state, "x", "The old text.", 100, true);
            merge_source(&state, &format, &[source_entry("x", "The new text.")]);
            let rows = stored_rows(&state);
            assert_eq!(rows.len(), 1, "{format:?}");
            assert_eq!(rows[0].0["content_text"], "The new text.", "{format:?}");
        }

        // No id at all is not an id that two entries share.
        for format in [ImportFormat::MemloreZip, ImportFormat::DayOneZip] {
            let nameless = [source_entry("", "One."), source_entry("", "Two.")];
            let summary = merge_source(&make_state(), &format, &nameless);
            assert_eq!(summary.imported, 2, "{format:?}: {summary:?}");
        }
    }

    const ARCHIVED_ENTRY: &str = "ENTRY-IN-THE-JOURNAL";

    /// Merges an archive that holds the journal `id`, stamped `updated_at`, and
    /// one entry in it, with a photo and a tag. Returns the journal that entry is
    /// in afterwards, or `None` when it was skipped: then nothing of it is here.
    fn merge_journal(state: &AppState, id: &str, updated_at: i64) -> Option<String> {
        use std::io::Write as _;
        let journals = serde_json::json!([{
            "id": id, "name": "Archived", "color": "#222222",
            "created_at": SOURCE_DATE, "updated_at": updated_at,
        }]);
        let entry = serde_json::json!({
            "id": ARCHIVED_ENTRY, "journal_id": id, "content_text": "In it.",
            "entry_date": SOURCE_DATE, "created_at": SOURCE_DATE, "updated_at": SOURCE_DATE,
            "yjs_doc_b64": B64.encode(crate::yjs_doc::build_entry_yjs(&["In it."], &[]).0),
            "tags": ["Its tag"],
            "media": [{"id": "ITS-PHOTO", "file_name": "p.png", "mime_type": "image/png"}],
        });
        let tags =
            serde_json::json!([{"id": "t1", "name": "Its tag"}, {"id": "t2", "name": "Unused"}]);
        let dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for (name, text) in [
            ("manifest.json", r#"{"schema_version":2}"#.to_string()),
            ("journals.json", journals.to_string()),
            ("tags.json", tags.to_string()),
            ("entries.jsonl", entry.to_string()),
            ("media/ITS-PHOTO.png", "photo".to_string()),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let summary = import_zip(state, root.path(), &path, ImportMode::MergeNewer);

        assert_eq!(summary.errors, Vec::<String>::new());
        let conn = state.lock().unwrap();
        let has_tag = |name: &str| {
            let sql = "SELECT EXISTS (SELECT 1 FROM tags WHERE name = ?1)";
            conn.query_row(sql, [name], |row| row.get::<_, bool>(0))
                .unwrap()
        };
        assert!(has_tag("Unused"));
        let entry = db::get_entry(&conn, ARCHIVED_ENTRY).unwrap();
        let counts = (summary.imported, summary.skipped_duplicates);
        if entry.is_none() {
            assert_eq!(counts, (0, 1), "{summary:?}");
            assert_eq!(file_names(root.path()), Vec::<String>::new());
            assert!(!db::media_exists(&conn, "ITS-PHOTO").unwrap());
            assert!(!has_tag("Its tag"));
        }
        entry.map(|entry| entry.journal_id)
    }

    /// The last writer names a journal, a deleted one comes back, and every
    /// change is pushed. Nothing touches a locked or invisible one: it takes its
    /// new entry, which is then protected too, or, when it is deleted, the entry
    /// is skipped.
    #[test]
    fn a_merged_journal_follows_the_last_writer_and_is_queued_when_it_changed() {
        const JOURNAL: &str = "THE-JOURNAL";
        const STAMP: i64 = SOURCE_DATE;
        type Change = fn(&Connection);
        fn delete(conn: &Connection, updated_at: i64) {
            conn.execute(
                "UPDATE journals SET is_deleted = 1, updated_at = ?1 WHERE id = ?2",
                rusqlite::params![updated_at, JOURNAL],
            )
            .unwrap();
        }
        fn hide(conn: &Connection) {
            let vault = db::insert_invisible_vault(conn, "verifier").unwrap().id;
            db::set_journal_invisible(conn, JOURNAL, true, Some(&vault)).unwrap();
        }
        // The name a changed one ends with (`None`: nothing changes), and whether
        // the archive's entry goes into it, else it is skipped.
        let kept: Change = |_| {};
        let cases: [(&str, Change, i64, Option<&str>, bool); 9] = [
            ("older archive", kept, STAMP - 10, None, true),
            ("same stamp", kept, STAMP, None, true),
            ("newer archive", kept, STAMP + 10, Some("Archived"), true),
            (
                "deleted, older archive",
                |conn| delete(conn, now_unix() + 9_000),
                STAMP + 10,
                Some("Here"),
                true,
            ),
            (
                "deleted, newer archive",
                |conn| delete(conn, STAMP),
                STAMP + 10,
                Some("Archived"),
                true,
            ),
            (
                "locked",
                |conn| db::set_journal_locked(conn, JOURNAL, true).unwrap(),
                i64::from(u32::MAX),
                None,
                true,
            ),
            ("invisible", hide, i64::from(u32::MAX), None, true),
            (
                "invisible and deleted",
                |conn| {
                    hide(conn);
                    delete(conn, STAMP);
                },
                i64::from(u32::MAX),
                None,
                false,
            ),
            (
                "locked and deleted",
                |conn| {
                    db::set_journal_locked(conn, JOURNAL, true).unwrap();
                    delete(conn, STAMP);
                },
                i64::from(u32::MAX),
                None,
                false,
            ),
        ];
        for (case, change, archived_at, changed_to, holds_its_entry) in cases {
            let state = make_state();
            let journal = || {
                let conn = state.lock().unwrap();
                db::get_journal(&conn, JOURNAL).unwrap().unwrap()
            };
            let started = now_unix();
            {
                let conn = state.lock().unwrap();
                // Before the journal of a new vault, so it is the default one.
                db::upsert_journal(&conn, JOURNAL, "Here", None, STAMP, STAMP, -1).unwrap();
                change(&conn);
                db::mark_journal_synced(&conn, JOURNAL, 1).unwrap();
            }
            let before = journal();

            let entry_is_in = merge_journal(&state, JOURNAL, archived_at);

            let after = journal();
            match changed_to {
                None => assert_eq!(
                    serde_json::to_value(&after).unwrap(),
                    serde_json::to_value(&before).unwrap(),
                    "{case}"
                ),
                Some(name) => {
                    assert_eq!((after.name.as_str(), after.is_deleted), (name, false));
                    if before.is_deleted {
                        assert!(after.updated_at >= started, "{case}: {after:?}");
                        assert!(after.updated_at > before.updated_at, "{case}: {after:?}");
                    } else {
                        assert_eq!(after.updated_at, archived_at, "{case}");
                    }
                }
            }
            let conn = state.lock().unwrap();
            let pending = db::list_pending_journal_ids(&conn).unwrap();
            assert_eq!(
                pending.iter().any(|id| id == JOURNAL),
                changed_to.is_some(),
                "{case}: queued"
            );
            let expected = holds_its_entry.then_some(JOURNAL);
            assert_eq!(entry_is_in.as_deref(), expected, "{case}");
            let Some(entry) = db::get_entry(&conn, ARCHIVED_ENTRY).unwrap() else {
                continue;
            };
            assert_eq!(
                (entry.is_locked, entry.is_invisible),
                (before.is_locked, before.is_invisible),
                "{case}"
            );
            assert!(is_pending(&conn, ARCHIVED_ENTRY), "{case}: entry queued");
        }
    }

    /// Such a journal takes no row that is here and was in sight.
    #[test]
    fn a_newer_copy_under_a_protected_journal_leaves_the_row_in_its_own() {
        const PROTECTED: &str = "THE-PROTECTED-ONE";
        type Change = fn(&Connection);
        let lock: Change = |conn| db::set_journal_locked(conn, PROTECTED, true).unwrap();
        let hide: Change = |conn| {
            let vault = db::insert_invisible_vault(conn, "verifier").unwrap().id;
            db::set_journal_invisible(conn, PROTECTED, true, Some(&vault)).unwrap();
        };
        let lock_and_delete: Change = |conn| {
            db::set_journal_locked(conn, PROTECTED, true).unwrap();
            conn.execute(
                "UPDATE journals SET is_deleted = 1 WHERE id = ?1",
                [PROTECTED],
            )
            .unwrap();
        };
        for (case, protect) in [
            ("locked", lock),
            ("invisible", hide),
            ("locked and deleted", lock_and_delete),
        ] {
            for trashed in [false, true] {
                let case = format!("{case}, trashed: {trashed}");
                let state = make_state();
                store_row(&state, ARCHIVED_ENTRY, "The old text.", 100, true);
                let own = {
                    let conn = state.lock().unwrap();
                    let own = db::list_journals(&conn, None).unwrap()[0].id.clone();
                    // Another one is the default.
                    db::upsert_journal(&conn, "THE-DEFAULT", "First", None, 1, 1, -2).unwrap();
                    db::upsert_journal(&conn, PROTECTED, "Protected", None, 1, 1, -1).unwrap();
                    protect(&conn);
                    if trashed {
                        db::trash_entry(&conn, ARCHIVED_ENTRY, now_unix()).unwrap();
                    }
                    own
                };

                let is_in = merge_journal(&state, PROTECTED, SOURCE_DATE);

                assert_eq!(is_in, Some(own), "{case}");
                let conn = state.lock().unwrap();
                let row = db::get_entry(&conn, ARCHIVED_ENTRY).unwrap().unwrap();
                assert_eq!(row.content_text.as_deref(), Some("In it."), "{case}");
                assert!(!row.is_deleted, "{case}");
            }
        }
    }

    /// With no journal picked, the entries of another app or of text files go to
    /// the first journal that is not locked, not to the first one.
    #[test]
    fn an_import_without_a_picked_journal_leaves_a_locked_first_one_alone() {
        const LOCKED: &str = "THE-LOCKED-ONE";
        for format in [
            ImportFormat::DayOneZip,
            ImportFormat::JourneyZip,
            ImportFormat::MarkdownFolder,
        ] {
            let state = make_state();
            let unlocked = {
                let conn = state.lock().unwrap();
                let unlocked = db::list_journals(&conn, None).unwrap()[0].id.clone();
                db::upsert_journal(&conn, LOCKED, "Locked", None, 1, 1, -1).unwrap();
                unlocked
            };
            store_row(&state, "LOCKED-ENTRY", "Behind the lock.", 100, true);
            let locked_side = || {
                let conn = state.lock().unwrap();
                let journal = db::get_journal(&conn, LOCKED).unwrap().unwrap();
                let mut rows = db::list_all_entries(&conn).unwrap();
                rows.retain(|e| e.journal_id == LOCKED);
                serde_json::to_value((journal, rows)).unwrap()
            };
            db::set_journal_locked(&state.lock().unwrap(), LOCKED, true).unwrap();
            let before = locked_side();
            assert_eq!(before[1].as_array().unwrap().len(), 1, "{format:?}");

            let summary = merge_source(&state, &format, &[source_entry("NEW-ENTRY", "New text.")]);

            assert_eq!(summary.imported, 1, "{format:?}: {summary:?}");
            assert_eq!(locked_side(), before, "{format:?}");
            let rows = db::list_all_entries(&state.lock().unwrap()).unwrap();
            let new = rows.iter().find(|e| e.id != "LOCKED-ENTRY").unwrap();
            assert_eq!(new.journal_id, unlocked, "{format:?}");
        }
    }

    /// Peers refuse an entry whose journal has such an id, too.
    #[test]
    fn a_journal_with_an_id_that_sync_refuses_is_queued_and_found_again() {
        let state = make_state();
        let count = || {
            let conn = state.lock().unwrap();
            db::list_journals(&conn, None).unwrap().len()
        };
        let journal = merge_journal(&state, "j 1", SOURCE_DATE).unwrap();
        assert!(db::is_safe_id(&journal), "{journal:?}");
        assert!(db::list_pending_journal_ids(&state.lock().unwrap())
            .unwrap()
            .contains(&journal));
        let before = count();

        assert_eq!(merge_journal(&state, "j 1", SOURCE_DATE), Some(journal));
        assert_eq!(count(), before);
    }

    #[test]
    fn zip_slip_attempt_via_unsafe_media_id_is_rejected() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join("slip.memlore.zip");
        let f = std::fs::File::create(&bad).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();

        zw.start_file("manifest.json", opts).unwrap();
        zw.write_all(br#"{"schema_version":2,"exported_at":"","app_version":"","entry_count":1,"journal_count":0,"tag_count":0,"media_count":1}"#).unwrap();
        zw.start_file("journals.json", opts).unwrap();
        zw.write_all(b"[]").unwrap();
        zw.start_file("tags.json", opts).unwrap();
        zw.write_all(b"[]").unwrap();

        // Entry references a media id containing a traversal fragment.
        zw.start_file("entries.jsonl", opts).unwrap();
        let line = r#"{"id":"e1","journal_id":"any","entry_date":1700000000,"created_at":1700000000,"updated_at":1700000000,"content_text":"slip","media":[{"id":"../etc/passwd","file_name":"x.png","mime_type":"image/png"}]}"#;
        zw.write_all(line.as_bytes()).unwrap();
        zw.write_all(b"\n").unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            bad.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        // Entry itself imports; the media row surfaces an error.
        assert_eq!(summary.imported, 1);
        assert!(
            summary.errors.iter().any(|e| e.contains("unsafe media id")),
            "errors: {:?}",
            summary.errors
        );
    }

    /// Regression: every importer stored its attachments in the system temp
    /// folder, which the OS empties, and left the media rows pointing there.
    #[test]
    fn every_import_stores_its_media_in_the_media_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let png = test_png_bytes(8, 6);

        // A vault with one attachment, exported for the two Memlore ZIP modes.
        let src = make_state();
        let ks = make_key_state();
        seed_entry(&src, &ks, "host", "host body", 1_700_000_000);
        {
            let conn = src.lock().unwrap();
            let entry_id = db::list_all_entries(&conn).unwrap()[0].id.clone();
            crate::ops::media::save_media_to_media_dir(
                &conn,
                &tmp.path().join("source-media"),
                &entry_id,
                &png,
                "png",
                "inline",
            )
            .unwrap();
        }
        let memlore_zip = tmp.path().join("vault.memlore.zip");
        export_data_inner(
            None,
            &src,
            &ks,
            memlore_zip.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .unwrap();

        let journey_zip = tmp.path().join("journey.zip");
        write_journey_zip_with_photos(
            &journey_zip,
            &[
                r#"{"id":"JE1","date_journal":1705320000000,"text":"Body","lat":0.0,"lon":0.0,"photos":["shot.png"],"tags":[]}"#,
            ],
            &[("photos/shot.png", &png)],
        );
        let dayone_zip = tmp.path().join("dayone.zip");
        {
            use std::io::Write as _;
            let mut zw = zip::ZipWriter::new(std::fs::File::create(&dayone_zip).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("Journal.json", opts).unwrap();
            zw.write_all(br#"{"entries":[{"uuid":"D1","text":"Body","creationDate":"2024-01-15T10:30:00Z","isStarred":false,"tags":[],"photos":[{"identifier":"P1","md5":"abc","type":"png"}]}]}"#)
                .unwrap();
            zw.start_file("photos/abc.png", opts).unwrap();
            zw.write_all(&png).unwrap();
            zw.finish().unwrap();
        }
        let apple_dir = tmp.path().join("apple");
        write_minimal_apple_export(&apple_dir, "Apple");

        let media_root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut strays = Vec::new();
        for (src, format, mode) in [
            (
                &memlore_zip,
                ImportFormat::MemloreZip,
                ImportMode::MergeNewer,
            ),
            (
                &memlore_zip,
                ImportFormat::MemloreZip,
                ImportMode::ReplaceAll,
            ),
            (&dayone_zip, ImportFormat::DayOneZip, ImportMode::MergeNewer),
            (
                &journey_zip,
                ImportFormat::JourneyZip,
                ImportMode::MergeNewer,
            ),
            (
                &apple_dir,
                ImportFormat::AppleJournalFolder,
                ImportMode::MergeNewer,
            ),
        ] {
            let case = format!("{format:?} {mode:?}");
            let state = make_state();
            // The webview can write this setting: it must not redirect imports.
            db::set_setting(
                &state.lock().unwrap(),
                "media_root_path",
                elsewhere.path().to_str().unwrap(),
            )
            .unwrap();
            let (summary, _videos) = super::import_data_inner(
                test_env(media_root.path()),
                &state,
                &ks,
                src.to_string_lossy().to_string(),
                format,
                mode,
                None,
            )
            .unwrap();
            assert!(summary.errors.is_empty(), "{case}: {:?}", summary.errors);

            let conn = state.lock().unwrap();
            let rows = db::list_media_local_paths(&conn).unwrap();
            assert!(!rows.is_empty(), "{case}: no media imported");
            for row in rows {
                let media = db::get_media(&conn, &row.id).unwrap().unwrap();
                for path in std::iter::once(media.storage_path).chain(media.thumbnail_path) {
                    let path = PathBuf::from(path);
                    assert!(path.is_file(), "{case}: {path:?}");
                    if path.parent() != Some(media_root.path()) {
                        strays.push(format!("{case}: {}", path.display()));
                    }
                }
            }
        }
        assert!(strays.is_empty(), "{strays:#?}");
    }

    /// A Memlore ZIP with one entry and one attachment, as a hostile archive
    /// would carry it.
    fn write_crafted_zip(zip: &Path, id: &str, file_name: &str, sha256: Option<&str>, blob: &[u8]) {
        write_crafted_zip_with_journals(zip, "[]", id, file_name, sha256, blob);
    }

    /// `journals` is the text of `journals.json`; the entry names none of them.
    fn write_crafted_zip_with_journals(
        zip: &Path,
        journals: &str,
        id: &str,
        file_name: &str,
        sha256: Option<&str>,
        blob: &[u8],
    ) {
        use std::io::Write as _;
        let entry = serde_json::json!({
            "id": "crafted-entry", "journal_id": "any", "entry_date": 1_700_000_500,
            "created_at": 1_700_000_500, "updated_at": 1_700_000_500, "content_text": "crafted",
            "media": [{
                "id": id, "file_name": file_name, "mime_type": "image/jpeg", "sha256": sha256,
            }],
        })
        .to_string();
        let manifest = br#"{"schema_version":2,"exported_at":"","app_version":"","entry_count":1,"journal_count":0,"tag_count":0,"media_count":1}"#;
        let ext = file_name.rsplit('.').next().unwrap();
        let mut zw = zip::ZipWriter::new(fs::File::create(zip).unwrap());
        for (name, bytes) in [
            ("manifest.json", manifest as &[u8]),
            ("journals.json", journals.as_bytes()),
            ("tags.json", b"[]"),
            ("entries.jsonl", entry.as_bytes()),
            (&format!("media/{id}.{ext}"), blob),
        ] {
            zw.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    /// A document that shows one picture.
    fn yjs_with_media(media_id: &str) -> Vec<u8> {
        use yrs::{ReadTxn, StateVector, Transact, WriteTxn, Xml, XmlElementPrelim, XmlFragment};
        let doc = yrs::Doc::new();
        let mut txn = doc.transact_mut();
        let fragment = txn.get_or_insert_xml_fragment("default");
        let image = fragment.push_back(&mut txn, XmlElementPrelim::empty("image"));
        image.insert_attribute(&mut txn, "data-media-id", media_id);
        txn.encode_state_as_update_v1(&StateVector::default())
    }

    /// Two seconds of silence.
    fn wav_bytes() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut bytes, spec).unwrap();
        (0..16_000).for_each(|_| writer.write_sample(0i16).unwrap());
        writer.finalize().unwrap();
        bytes.into_inner()
    }

    // A backup import turned every attached file into an inline one ("not visible in
    // the editor") and lost the length of voice memos.
    #[test]
    fn memlore_zip_merge_keeps_how_media_is_attached() {
        let dir = tempfile::tempdir().unwrap();
        let state = make_state();
        seed_entry(
            &state,
            &make_key_state(),
            "host",
            "host body",
            1_700_000_000,
        );
        let rows = |state: &AppState| -> Vec<_> {
            let conn = state.lock().unwrap();
            let entry_id = db::list_all_entries(&conn).unwrap()[0].id.clone();
            let media = db::get_media_for_entry(&conn, &entry_id).unwrap();
            let row = |m: db::Media| {
                let size = (m.width, m.height);
                (
                    m.id,
                    m.insertion_mode,
                    m.sort_order,
                    size,
                    m.duration_seconds,
                )
            };
            media.into_iter().map(row).collect()
        };
        {
            let conn = state.lock().unwrap();
            let entry_id = db::list_all_entries(&conn).unwrap()[0].id.clone();
            // The entry has no document, so "inline" and 83.5 cannot be a guess.
            for (index, (mode, ext)) in
                [("attached", "wav"), ("inline", "png"), ("attached", "wav")]
                    .into_iter()
                    .enumerate()
            {
                let path = dir.path().join(format!("m{index}.{ext}"));
                fs::write(&path, wav_bytes()).unwrap();
                db::insert_apple_imported_media(
                    &conn,
                    db::AppleImportedMediaParams {
                        id: &format!("m{index}"),
                        entry_id: &entry_id,
                        file_name: &format!("m{index}.{ext}"),
                        file_type: if ext == "wav" {
                            "audio/wav"
                        } else {
                            "image/png"
                        },
                        storage_path: &path.to_string_lossy(),
                        thumbnail_path: None,
                        file_size: Some(1),
                        sort_order: 5 - index as i64,
                        insertion_mode: mode,
                        width: (ext == "png").then_some(40),
                        height: (ext == "png").then_some(30),
                        // Not the length of the file: it must come from the archive.
                        duration_seconds: (ext == "wav").then_some(83.5),
                        exif_date: None,
                        exif_latitude: None,
                        exif_longitude: None,
                    },
                )
                .unwrap();
            }
        }
        let zip = dir.path().join("backup.zip");
        export_zip(&state, &zip, ExportScope::All);

        let fresh = make_state();
        let root = tempfile::tempdir().unwrap();
        let summary = import_zip(&fresh, root.path(), &zip, ImportMode::MergeNewer);
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);
        assert_eq!(rows(&fresh), rows(&state));
        assert_eq!(rows(&fresh).len(), 3);
    }

    // Archives of v0.1.0 to v0.3.0 do not say how a file is attached.
    #[test]
    fn memlore_zip_of_an_old_version_infers_how_media_is_attached() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("old.zip");
        let wav = wav_bytes();
        let sha256 = hex::encode(Sha256::digest(&wav));
        let entry = |id: &str, yjs: Option<Vec<u8>>, media: &[(&str, &str, &str)]| {
            let media: Vec<_> = media
                .iter()
                .map(|(id, file_name, mime_type)| {
                    serde_json::json!({
                        "id": id, "file_name": file_name, "mime_type": mime_type,
                        "size_bytes": wav.len(), "sha256": sha256,
                    })
                })
                .collect();
            serde_json::json!({
                "id": id, "journal_id": "old-journal", "entry_date": 1_700_000_500,
                "title": null, "content_text": id, "yjs_doc_b64": yjs.map(|doc| B64.encode(doc)),
                "preview_text": null, "emotion": null, "location_label": null,
                "location_address": null, "weather_summary": null, "weather_icon": null,
                "latitude": null, "longitude": null, "is_favorite": false,
                "created_at": 1_700_000_500, "updated_at": 1_700_000_500, "tags": [],
                "media": media,
            })
            .to_string()
        };
        let entries = [
            entry(
                "entry-doc",
                Some(yjs_with_media("shown")),
                &[
                    ("shown", "a.png", "image/png"),
                    ("memo", "b.wav", "audio/wav"),
                    ("file", "c.pdf", "application/pdf"),
                ],
            ),
            entry(
                "entry-no-doc",
                None,
                &[("alone", "d.pdf", "application/pdf")],
            ),
            entry(
                "entry-empty-doc",
                Some(Vec::new()),
                &[("lonely", "f.pdf", "application/pdf")],
            ),
            // Refused as a whole, so there is nothing to infer for its file.
            entry(
                "entry-bad-doc",
                Some(b"not a document".to_vec()),
                &[("unknown", "e.pdf", "application/pdf")],
            ),
        ]
        .join("\n");
        let journals = r##"[{"id":"old-journal","name":"Old","color":"#4F46E5","created_at":1,"updated_at":1,"sort_order":0,"is_deleted":false}]"##;
        let manifest = r#"{"schema_version":2,"exported_at":"","app_version":"0.3.0","entry_count":4,"journal_count":1,"tag_count":0,"media_count":6}"#;
        {
            use std::io::Write as _;
            let mut zw = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            for (name, bytes) in [
                ("journals.json", journals.as_bytes()),
                ("tags.json", b"[]"),
                ("entries.jsonl", entries.as_bytes()),
                ("media/shown.png", &wav),
                ("media/memo.wav", &wav),
                ("media/file.pdf", &wav),
                ("media/alone.pdf", &wav),
                ("media/lonely.pdf", &wav),
                ("media/unknown.pdf", &wav),
                ("manifest.json", manifest.as_bytes()),
            ] {
                zw.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }

        // In steps, the file is not in the media folder yet when its row is written.
        for entries_per_step in [None, Some(1), Some(4)] {
            let root = tempfile::tempdir().unwrap();
            let state = make_state();
            let summary = match entries_per_step {
                None => import_zip(&state, root.path(), &zip, ImportMode::MergeNewer),
                Some(n) => {
                    let format = ImportFormat::MemloreZip;
                    let control = TransferControl::default();
                    import_stepped(&state, control, root.path(), &zip, &format, n).unwrap()
                }
            };
            let case = format!("{entries_per_step:?}: {summary:?}");
            assert_eq!(summary.imported, 3, "{case}");
            assert_eq!(summary.errors.len(), 1, "{case}");
            assert!(
                summary.errors[0].starts_with("insert entry entry-bad-doc: "),
                "{case}"
            );
            let conn = state.lock().unwrap();
            for (id, mode, duration) in [
                ("shown", "inline", None),
                ("memo", "attached", Some(2.0)),
                ("file", "attached", None),
                ("alone", "attached", None),
                // Nothing to infer from: as before.
                ("lonely", "inline", None),
            ] {
                let row = db::get_media(&conn, id).unwrap().unwrap();
                assert_eq!(row.insertion_mode, mode, "{id}, {case}");
                assert_eq!(row.duration_seconds, duration, "{id}, {case}");
                assert!(Path::new(&row.storage_path).exists(), "{id}, {case}");
            }
            assert!(!db::media_exists(&conn, "unknown").unwrap(), "{case}");
        }
    }

    fn import_zip(state: &AppState, root: &Path, zip: &Path, mode: ImportMode) -> ImportSummary {
        super::import_data_inner(
            test_env(root),
            state,
            &make_key_state(),
            zip.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            mode,
            None,
        )
        .unwrap()
        .0
    }

    /// A vault with one attachment in `root`. Returns the media id and its file,
    /// which is not named after the id.
    fn vault_with_attachment(root: &Path) -> (AppState, String, PathBuf) {
        let state = make_state();
        seed_entry(
            &state,
            &make_key_state(),
            "host",
            "host body",
            1_700_000_000,
        );
        let attachment = {
            let conn = state.lock().unwrap();
            let entry_id = db::list_all_entries(&conn).unwrap()[0].id.clone();
            crate::ops::media::save_media_to_media_dir(
                &conn,
                root,
                &entry_id,
                b"live bytes",
                "mov",
                "inline",
            )
            .unwrap()
        };
        (
            state,
            attachment.media_id,
            PathBuf::from(attachment.local_path),
        )
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The cleanup after a crashed Apple import trusts its manifest, so an
    /// archive must not be able to bring one, or any other hidden file. On
    /// Windows, a name with a colon writes into another file.
    #[test]
    fn archive_cannot_plant_an_apple_import_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        for (id, file_name) in [
            (".apple-import-x.manifest", "x.json"),
            ("live.mov:hidden", "x.jpg"),
            ("../outside", "x.jpg"),
            ("/outside", "x.jpg"),
            ("..\\outside", "x.jpg"),
            ("inside", "x.a:b"),
            ("inside", "x.a\\b"),
        ] {
            // The media folder is in a folder of its own, so that what lands
            // beside it shows too.
            let outer = tempfile::tempdir().unwrap();
            let root = outer.path().join("media");
            fs::create_dir(&root).unwrap();
            let (state, _, live) = vault_with_attachment(&root);
            let before = file_names(&root);
            let zip = tmp.path().join("crafted.zip");
            write_crafted_zip(&zip, id, file_name, None, b"{}");

            let summary = import_zip(&state, &root, &zip, ImportMode::MergeNewer);

            assert!(summary.errors.iter().any(|e| e.contains("unsafe media id")));
            assert_eq!(file_names(&root), before, "{id} {file_name}");
            assert_eq!(file_names(outer.path()), ["media"], "{id} {file_name}");
            assert_eq!(fs::read(live).unwrap(), b"live bytes");
        }
    }

    /// The cleanup asks the database whether a file is live: it must not believe
    /// the placeholder, nor miss a live file because the manifest spells it
    /// differently.
    #[test]
    fn apple_reaper_spares_live_files_it_could_miss() {
        let root = tempfile::tempdir().unwrap();
        let (state, _, live) = vault_with_attachment(root.path());
        let name = live.file_name().unwrap().to_str().unwrap();

        // The placeholder database has no rows, so every file looks unused.
        let manifest =
            write_apple_import_manifest(root.path(), std::slice::from_ref(&live)).unwrap();
        reap_stale_apple_import_manifests(&make_state(), root.path(), is_vault_on_disk);
        assert!(live.exists() && manifest.exists());

        for spelling in [
            format!("{}/./{name}", root.path().display()),
            format!("{}//{name}", root.path().display()),
            format!("{}/{}", root.path().display(), name.to_uppercase()),
        ] {
            write_apple_import_manifest(root.path(), &[PathBuf::from(&spelling)]).unwrap();
            reap_stale_apple_import_manifests(&state, root.path(), |_| true);
            assert!(live.exists(), "deleted through {spelling}");
        }
    }

    /// A peer's attachment that was never downloaded, or one evicted from the
    /// cache, is not lost: an archive must not supply its content.
    #[test]
    fn archive_does_not_fill_an_attachment_that_is_not_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let old_import_file = std::env::temp_dir()
            .join("memlore-import-media")
            .join(format!("{}.mov", uuid::Uuid::new_v4()));
        let old_import_file = old_import_file.to_str().unwrap();
        for (case, storage_path, cloud_path, sha256) in [
            ("cloud only", "", Some("dev-b/media/x"), None),
            ("evicted, no cloud path", "", None, None),
            (
                "lost, but in the cloud",
                old_import_file,
                Some("dev-b/media/x"),
                None,
            ),
            ("missing elsewhere", "/elsewhere/clip.mov", None, None),
            ("damaged archive", old_import_file, None, Some("00")),
        ] {
            let root = tempfile::tempdir().unwrap();
            let (state, id, live) = vault_with_attachment(root.path());
            fs::remove_file(live).unwrap();
            let before = {
                let conn = state.lock().unwrap();
                db::update_media_storage_path(&conn, &id, storage_path).unwrap();
                if let Some(cloud_path) = cloud_path {
                    db::mark_media_uploaded(&conn, &id, cloud_path, 1_000).unwrap();
                }
                format!("{:?}", db::get_media(&conn, &id).unwrap())
            };
            let zip = tmp.path().join("crafted.zip");
            write_crafted_zip(&zip, &id, "clip.mov", sha256, b"planted");

            import_zip(&state, root.path(), &zip, ImportMode::MergeNewer);

            let conn = state.lock().unwrap();
            let after = format!("{:?}", db::get_media(&conn, &id).unwrap());
            assert_eq!(after, before, "{case}");
            assert_eq!(file_names(root.path()), Vec::<String>::new(), "{case}");
        }
    }

    /// The rows roll back when the transaction fails; the files must not have
    /// changed under them.
    #[test]
    fn replace_all_that_fails_at_commit_changes_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        for full_snapshot in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let (state, id, saved) = vault_with_attachment(root.path());
            // The name an earlier import or a download gave it, and the one the
            // restore wants.
            let live = root.path().join(format!("{id}.mov"));
            fs::rename(saved, &live).unwrap();
            db::update_media_storage_path(&state.lock().unwrap(), &id, live.to_str().unwrap())
                .unwrap();
            let scope = if full_snapshot {
                ExportScope::All
            } else {
                let conn = state.lock().unwrap();
                ExportScope::Journal {
                    journal_id: db::list_journals(&conn, None).unwrap()[0].id.clone(),
                }
            };
            let zip = tmp.path().join("backup.zip");
            export_data_inner(
                None,
                &state,
                &make_key_state(),
                zip.to_string_lossy().to_string(),
                ExportFormat::MemloreJson,
                scope,
                TEST_APP_VERSION,
            )
            .unwrap();
            // Changed since the backup.
            fs::write(&live, b"newer bytes").unwrap();
            state
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE TABLE fails_at_commit (
                         entry_id TEXT REFERENCES entries(id) DEFERRABLE INITIALLY DEFERRED);
                     CREATE TRIGGER fail_at_commit AFTER INSERT ON entries BEGIN
                         INSERT INTO fails_at_commit VALUES ('no such entry');
                     END;",
                )
                .unwrap();

            let result = super::import_data_inner(
                test_env(root.path()),
                &state,
                &make_key_state(),
                zip.to_string_lossy().to_string(),
                ImportFormat::MemloreZip,
                ImportMode::ReplaceAll,
                None,
            );

            assert!(result.unwrap_err().starts_with("commit:"));
            assert_eq!(
                fs::read(&live).unwrap(),
                b"newer bytes",
                "full_snapshot={full_snapshot}"
            );
        }
    }

    /// An archive id that names the file of a live attachment, also in another
    /// case: macOS and Windows disks treat both names as one file.
    #[test]
    fn archive_name_of_a_live_file_neither_replaces_nor_shares_it() {
        let tmp = tempfile::tempdir().unwrap();
        for upper in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let (state, _, live) = vault_with_attachment(root.path());
            let mut id = live.file_stem().unwrap().to_str().unwrap().to_string();
            if upper {
                id = id.to_uppercase();
            }
            for blob in [b"from the archive" as &[u8], b"live bytes"] {
                let zip = tmp.path().join("crafted.zip");
                write_crafted_zip(&zip, &id, "clip.mov", None, blob);

                import_zip(&state, root.path(), &zip, ImportMode::MergeNewer);

                assert_eq!(fs::read(&live).unwrap(), b"live bytes", "upper={upper}");
                let conn = state.lock().unwrap();
                let imported = PathBuf::from(
                    db::get_media(&conn, &id)
                        .unwrap()
                        .expect("imported")
                        .storage_path,
                );
                assert_eq!(fs::read(&imported).unwrap(), blob, "upper={upper}");
                // Deleting one attachment must not take the other's file.
                fs::remove_file(&imported).unwrap();
                assert!(live.exists(), "one file for two rows, upper={upper}");
                db::delete_media(&conn, &id).unwrap();
                conn.execute("DELETE FROM entries WHERE id = 'crafted-entry'", [])
                    .unwrap();
            }
        }
    }

    #[test]
    fn archive_brings_back_only_a_file_the_os_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let old_import_file = std::env::temp_dir()
            .join("memlore-import-media")
            .join(format!("{}.mov", uuid::Uuid::new_v4()));
        for (lost, expected) in [(true, b"from the archive" as &[u8]), (false, b"live bytes")] {
            let root = tempfile::tempdir().unwrap();
            let (state, id, live) = vault_with_attachment(root.path());
            if lost {
                fs::remove_file(live).unwrap();
                db::update_media_storage_path(
                    &state.lock().unwrap(),
                    &id,
                    old_import_file.to_str().unwrap(),
                )
                .unwrap();
            }
            let zip = tmp.path().join("backup.zip");
            write_crafted_zip(&zip, &id, "clip.mov", None, b"from the archive");

            import_zip(&state, root.path(), &zip, ImportMode::MergeNewer);

            let conn = state.lock().unwrap();
            let row = db::get_media(&conn, &id).unwrap().unwrap();
            assert_eq!(fs::read(&row.storage_path).unwrap(), expected);
            assert_eq!(file_names(root.path()).len(), 1);
            assert_eq!(db::count_media(&conn).unwrap(), 1);
        }
    }

    /// A backup of a vault with one entry. Returns the id of its journal.
    fn write_backup_zip(zip: &Path, whole_vault: bool) -> String {
        let source = make_state();
        seed_entry(&source, &make_key_state(), "old", "old body", 1_700_000_000);
        let journal_id = default_journal_id(&source);
        let scope = if whole_vault {
            ExportScope::All
        } else {
            ExportScope::Journal {
                journal_id: journal_id.clone(),
            }
        };
        export_zip(&source, zip, scope);
        journal_id
    }

    fn live_journal_ids(state: &AppState) -> Vec<String> {
        // Every live one, also one that `list_journals` hides.
        let conn = state.lock().unwrap();
        let mut ids = conn
            .prepare("SELECT id FROM journals WHERE is_deleted = 0")
            .unwrap();
        let ids = ids.query_map([], |row| row.get(0)).unwrap();
        ids.collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn backup_import_removes_the_untouched_starter_journal() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [ImportMode::MergeNewer, ImportMode::ReplaceAll] {
            // With and without the full snapshot that only "replace all" reads.
            for whole_vault in [true, false] {
                for onboarded in [true, false] {
                    let case = format!("{mode:?}, {whole_vault}, {onboarded}");
                    let zip = dir.path().join("backup.zip");
                    let imported = write_backup_zip(&zip, whole_vault);
                    let state = make_state();
                    if onboarded {
                        // The onboarding step saves the journal, also unchanged.
                        let starter = default_journal_id(&state);
                        let conn = state.lock().unwrap();
                        db::update_journal(&conn, &starter, "My Journal", Some("#10B981")).unwrap();
                    }

                    let summary = import_zip(&state, dir.path(), &zip, mode);

                    assert!(summary.errors.is_empty(), "{case}: {:?}", summary.errors);
                    assert_eq!(summary.imported, 1, "{case}");
                    assert_eq!(live_journal_ids(&state), [imported], "{case}");
                }
            }
        }
    }

    /// The removal is a normal journal delete: a tombstone that waits for sync.
    #[test]
    fn removed_starter_journal_leaves_a_pending_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("backup.zip");
        let imported = write_backup_zip(&zip, true);
        let state = make_state();
        let starter = default_journal_id(&state);
        let before = db::get_journal(&state.lock().unwrap(), &starter)
            .unwrap()
            .unwrap();

        import_zip(&state, dir.path(), &zip, ImportMode::MergeNewer);

        let conn = state.lock().unwrap();
        let row = db::get_journal(&conn, &starter).unwrap().unwrap();
        assert!(row.is_deleted);
        assert!(row.updated_at > before.updated_at);
        let mut pending = db::list_pending_journal_ids(&conn).unwrap();
        pending.sort();
        let mut expected = vec![starter.clone(), imported];
        expected.sort();
        assert_eq!(pending, expected);
        let published = db::list_local_journal_summaries_for_push(&conn).unwrap();
        assert!(published
            .iter()
            .any(|j| j.journal_id == starter && j.is_deleted));
    }

    #[test]
    fn backup_import_keeps_a_starter_journal_that_was_used() {
        type Use = fn(&Connection, &str);
        fn add_entry(conn: &Connection, journal_id: &str) -> String {
            let params = db::CreateEntryParams {
                journal_id,
                title: None,
                content_text: Some("mine"),
                preview_text: None,
                entry_date: 1_700_000_900,
            };
            db::create_entry(conn, params).unwrap().id
        }
        let uses: [(&str, Use); 12] = [
            ("entry", |conn, id| {
                add_entry(conn, id);
            }),
            ("trashed entry", |conn, id| {
                let entry = add_entry(conn, id);
                db::trash_entry(conn, &entry, now_unix()).unwrap();
            }),
            ("purged entry", |conn, id| {
                let entry = add_entry(conn, id);
                db::soft_delete_entry(conn, &entry).unwrap();
            }),
            ("renamed", |conn, id| {
                db::update_journal(conn, id, "Diary", None).unwrap();
            }),
            ("changed after onboarding", |conn, id| {
                db::update_journal(conn, id, "My Journal", Some("#10B981")).unwrap();
                db::update_journal(conn, id, "My Journal", Some("#4F46E5")).unwrap();
            }),
            ("locked", |conn, id| {
                db::set_journal_locked(conn, id, true).unwrap();
            }),
            ("auto tag", |conn, id| {
                let tag = db::upsert_tag_by_name(conn, "daily", None).unwrap();
                db::set_journal_auto_tags(conn, id, &[tag]).unwrap();
            }),
            ("named in a setting", |conn, id| {
                let key = crate::ai::provider::settings_keys::MCP_DEFAULT_JOURNAL_ID;
                db::set_setting(conn, key, id).unwrap();
            }),
            ("second journal", |conn, _| {
                db::create_journal(conn, "Work", None).unwrap();
            }),
            // Its tombstone would delete what another device wrote in it.
            ("synced", |conn, id| {
                db::mark_journal_synced(conn, id, 1).unwrap();
            }),
            ("synced, then pending again", |conn, id| {
                db::mark_journal_synced(conn, id, 1).unwrap();
                db::reset_all_journal_sync_state_to_pending(conn).unwrap();
            }),
            // Other devices may know the journal although its own push never
            // got an answer.
            ("only the metadata was pushed", |conn, _| {
                db::set_surface_push_hash(conn, "metadata", "hash").unwrap();
            }),
        ];
        let dir = tempfile::tempdir().unwrap();
        // An archive without a full snapshot, so both modes keep the journals.
        let zip = dir.path().join("backup.zip");
        let imported = write_backup_zip(&zip, false);
        for (case, use_it) in uses {
            for mode in [ImportMode::MergeNewer, ImportMode::ReplaceAll] {
                let state = make_state();
                let starter = default_journal_id(&state);
                use_it(&state.lock().unwrap(), &starter);

                import_zip(&state, dir.path(), &zip, mode);

                let live = live_journal_ids(&state);
                assert!(live.contains(&starter), "{case}, {mode:?}");
                assert!(live.contains(&imported), "{case}, {mode:?}");
            }
        }
    }

    /// The archive brings a journal, but its entry names one that is missing
    /// there and lands in the starter: removing that would delete the entry.
    #[test]
    fn backup_import_keeps_a_starter_journal_that_received_an_entry() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("backup.zip");
        // Sorted after the starter, which is therefore the fallback journal.
        let journals = r##"[{"id":"other-journal","name":"Other","color":"#4F46E5","created_at":1,"updated_at":1,"sort_order":1,"is_deleted":false}]"##;
        write_crafted_zip_with_journals(&zip, journals, "media-1", "a.jpg", None, b"blob");
        for mode in [ImportMode::MergeNewer, ImportMode::ReplaceAll] {
            let state = make_state();
            let starter = default_journal_id(&state);

            import_zip(&state, dir.path(), &zip, mode);

            let live = live_journal_ids(&state);
            assert!(live.contains(&starter), "{mode:?}: {live:?}");
            assert!(
                live.contains(&"other-journal".to_string()),
                "{mode:?}: {live:?}"
            );
            let conn = state.lock().unwrap();
            let entry = db::get_entry(&conn, "crafted-entry").unwrap().unwrap();
            assert_eq!(entry.journal_id, starter, "{mode:?}");
            assert!(!entry.is_deleted, "{mode:?}");
        }
    }

    #[test]
    fn backup_import_keeps_the_starter_journal_when_none_replaces_it() {
        let dir = tempfile::tempdir().unwrap();

        // No journal in the archive: its entry falls back to the starter.
        let zip = dir.path().join("no-journal.zip");
        write_crafted_zip(&zip, "media-1", "a.jpg", None, b"blob");
        let state = make_state();
        let starter = default_journal_id(&state);
        import_zip(&state, dir.path(), &zip, ImportMode::MergeNewer);
        assert_eq!(live_journal_ids(&state), [starter]);

        // The archive is a backup of this same empty vault.
        let state = make_state();
        let starter = default_journal_id(&state);
        let zip = dir.path().join("same-vault.zip");
        export_zip(&state, &zip, ExportScope::All);
        import_zip(&state, dir.path(), &zip, ImportMode::MergeNewer);
        assert_eq!(live_journal_ids(&state), [starter]);
    }

    fn export_zip(state: &AppState, zip: &Path, scope: ExportScope) {
        export_data_inner(
            None,
            state,
            &make_key_state(),
            zip.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            scope,
            TEST_APP_VERSION,
        )
        .unwrap();
    }

    /// Copies the backup `src` to `dst` without its media files, or with
    /// `b"live bytes"` damaged in a way that only the checksum tells.
    fn spoil_media(src: &Path, dst: &Path, keep_damaged: bool) {
        use std::io::Write as _;
        let mut backup = ZipArchive::new(fs::File::open(src).unwrap()).unwrap();
        let mut zw = zip::ZipWriter::new(fs::File::create(dst).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for i in 0..backup.len() {
            let mut file = backup.by_index(i).unwrap();
            if file.name().starts_with("media/") && !keep_damaged {
                continue;
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut bytes).unwrap();
            zw.start_file(file.name(), stored).unwrap();
            zw.write_all(&bytes).unwrap();
        }
        zw.finish().unwrap();
        if keep_damaged {
            let mut raw = fs::read(dst).unwrap();
            let at = raw.windows(10).position(|w| w == b"live bytes").unwrap();
            raw[at] = b'L';
            fs::write(dst, raw).unwrap();
        }
    }

    /// The user's file is still there: a backup that cannot supply it again must
    /// not take it out of the vault.
    #[test]
    fn full_restore_keeps_the_file_the_backup_cannot_supply() {
        let tmp = tempfile::tempdir().unwrap();
        for damaged in [true, false] {
            // The file as the editor names it, or named after the row (an
            // import, a download, the temp-folder rescue) while the backup still
            // has the path from before.
            for renamed_since in [false, true] {
                let case = format!("damaged={damaged} renamed_since={renamed_since}");
                let root = tempfile::tempdir().unwrap();
                let (state, id, mut live) = vault_with_attachment(root.path());
                let backup = tmp.path().join("backup.zip");
                export_zip(&state, &backup, ExportScope::All);
                let spoiled = tmp.path().join("spoiled.zip");
                spoil_media(&backup, &spoiled, damaged);
                if renamed_since {
                    let new = root.path().join(format!("{id}.mov"));
                    fs::rename(&live, &new).unwrap();
                    live = new;
                }

                let summary = import_zip(&state, root.path(), &spoiled, ImportMode::ReplaceAll);

                assert!(summary.errors.is_empty(), "{case}: {:?}", summary.errors);
                let row = db::get_media(&state.lock().unwrap(), &id).unwrap().unwrap();
                assert_eq!(Path::new(&row.storage_path), live, "{case}");
                assert_eq!(fs::read(&live).unwrap(), b"live bytes", "{case}");
                assert_eq!(file_names(root.path()).len(), 1, "{case}");
            }
        }
    }

    /// A crafted backup chooses the paths of its rows.
    #[test]
    fn full_restore_takes_over_only_an_unused_file_of_the_media_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("private.mov");
        fs::write(&outside, b"private").unwrap();
        for case in ["outside", "other spelling", "folder", "link", "shared"] {
            let root = tempfile::tempdir().unwrap();
            let (state, id, live) = vault_with_attachment(root.path());
            let name = live.file_name().unwrap().to_str().unwrap();
            let path = match case {
                "outside" => outside.clone(),
                "other spelling" => PathBuf::from(format!("{}/./{name}", root.path().display())),
                "shared" => live.clone(),
                _ => root.path().join("other.mov"),
            };
            {
                let conn = state.lock().unwrap();
                let entry_id = db::list_all_entries(&conn).unwrap()[0].id.clone();
                db::insert_imported_media(
                    &conn,
                    "second",
                    &entry_id,
                    "clip.mov",
                    "video/quicktime",
                    path.to_str().unwrap(),
                    None,
                    "inline",
                )
                .unwrap();
            }
            let backup = tmp.path().join("backup.zip");
            export_zip(&state, &backup, ExportScope::All);
            let spoiled = tmp.path().join("spoiled.zip");
            spoil_media(&backup, &spoiled, false);
            if case == "folder" {
                fs::create_dir(&path).unwrap();
            }
            #[cfg(unix)]
            if case == "link" {
                std::os::unix::fs::symlink(&outside, &path).unwrap();
            }

            import_zip(&state, root.path(), &spoiled, ImportMode::ReplaceAll);

            let conn = state.lock().unwrap();
            let rows = [id.as_str(), "second"]
                .map(|id| PathBuf::from(db::get_media(&conn, id).unwrap().unwrap().storage_path));
            let with_file: Vec<&PathBuf> = rows.iter().filter(|p| p.exists()).collect();
            assert_eq!(with_file, [&live], "{case}");
        }
    }

    /// A "replace all" with the vault's own backup must not add a copy of every
    /// file each time, and must not take a file that has changed since.
    #[test]
    fn replace_all_reuses_a_file_only_when_it_is_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        for full_snapshot in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let (state, id, mut live) = vault_with_attachment(root.path());
            let thumbnail = root.path().join(format!("{id}.thumb.jpg"));
            fs::write(&thumbnail, b"thumb").unwrap();
            let scope = {
                let conn = state.lock().unwrap();
                db::update_media_thumbnail_path(&conn, &id, thumbnail.to_str()).unwrap();
                if full_snapshot {
                    ExportScope::All
                } else {
                    // Without the row's path in it, only the name after the id
                    // can be recognised.
                    let named_after_id = root.path().join(format!("{id}.mov"));
                    fs::rename(&live, &named_after_id).unwrap();
                    live = named_after_id;
                    db::update_media_storage_path(&conn, &id, live.to_str().unwrap()).unwrap();
                    ExportScope::Journal {
                        journal_id: db::list_journals(&conn, None).unwrap()[0].id.clone(),
                    }
                }
            };
            let zip = tmp.path().join("backup.zip");
            export_zip(&state, &zip, scope);
            let restore = || {
                import_zip(&state, root.path(), &zip, ImportMode::ReplaceAll);
                db::get_media(&state.lock().unwrap(), &id).unwrap().unwrap()
            };
            let case = format!("full_snapshot={full_snapshot}");

            let row = restore();
            assert_eq!(Path::new(&row.storage_path), live, "{case}");
            assert_eq!(file_names(root.path()).len(), 2, "{case}");
            if full_snapshot {
                assert_eq!(row.thumbnail_path.as_deref(), thumbnail.to_str());
            }

            // Same length, so only the content tells them apart.
            fs::write(&live, b"LIVE BYTES").unwrap();
            fs::remove_file(&thumbnail).unwrap();
            let row = restore();
            assert_eq!(
                fs::read(&row.storage_path).unwrap(),
                b"live bytes",
                "{case}"
            );
            assert_eq!(fs::read(&live).unwrap(), b"LIVE BYTES", "{case}");
            assert_eq!(row.thumbnail_path, None, "so that a video gets a new one");
        }
    }

    #[test]
    fn failed_import_copy_leaves_no_file() {
        struct CutOff;
        impl std::io::Read for CutOff {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("damaged archive"))
            }
        }
        let root = tempfile::tempdir().unwrap();
        let mut files = ImportedFiles::new(root.path(), &TransferLimits::desktop());

        let mut src = std::io::Read::chain(&b"half"[..], CutOff);
        assert!(files.store("photo.jpg", &mut src).is_err());
        files.limits.room = Some(3);
        assert!(files.store("photo.jpg", &mut &b"four"[..]).is_err());

        assert_eq!(file_names(root.path()), Vec::<String>::new());
    }

    /// An archive from macOS or Linux can hold such a name.
    #[cfg(windows)]
    #[test]
    fn a_file_name_windows_forbids_is_stored_under_a_clean_one() {
        let root = tempfile::tempdir().unwrap();
        let mut files = ImportedFiles::new(root.path(), &TransferLimits::desktop());

        let path = files.store("m1.pdf?", &mut &b"bytes"[..]).unwrap();

        assert_eq!(path, root.path().join("m1.pdf_"));
        assert_eq!(fs::read(path).unwrap(), b"bytes");
    }

    // ─── An import in steps ──────────────────────────────────────────────────

    /// A vault on which something else happens before each call.
    struct WatchedVault<'t> {
        state: &'t AppState,
        before: &'t dyn Fn(&Connection),
    }

    impl VaultAccess for WatchedVault<'_> {
        fn with_conn(
            &self,
            f: &mut dyn FnMut(&Connection) -> Result<(), String>,
        ) -> Result<(), String> {
            let conn = self.state.lock()?;
            (self.before)(&conn);
            f(&conn)
        }
    }

    /// Calls its function at every report of an import that is writing.
    struct WhileWriting<'t>(&'t dyn Fn());

    impl TransferProgress for WhileWriting<'_> {
        fn report(&self, _percent: u8, phase: &'static str) {
            if phase == "writing" {
                (self.0)();
            }
        }
    }

    fn import_stepped(
        vault: &dyn VaultAccess,
        control: TransferControl<'_>,
        root: &Path,
        src: &Path,
        format: &ImportFormat,
        entries_per_step: usize,
    ) -> Result<ImportSummary, String> {
        let staging = tempfile::tempdir().unwrap();
        let env = ImportEnv {
            control,
            ..test_env(root)
        };
        let steps = ImportSteps {
            entries_per_step,
            staging_dir: staging.path(),
        };
        let limits = TransferLimits::phone();
        let src = src.to_string_lossy();
        let result =
            super::import_data_in_steps(env, &limits, vault, steps, &src, format.clone(), None);
        assert_eq!(file_names(staging.path()), Vec::<String>::new());
        result.map(|(summary, _videos)| summary)
    }

    const SIX: [&str; 6] = [
        "ENTRY-1", "ENTRY-2", "ENTRY-3", "ENTRY-4", "ENTRY-5", "ENTRY-6",
    ];

    /// Six entries, each with a text of its own, a tag, and a photo where the
    /// format has photos.
    fn write_six(format: &ImportFormat, dir: &Path) -> PathBuf {
        let photo = FORMATS_WITH_IDS.contains(format);
        write_source(
            format,
            dir,
            &SIX.map(|id| SourceEntry {
                photo,
                tag: Some("trip"),
                ..source_entry(id, id)
            }),
        )
    }

    /// The texts of the live entries, after a check that the media folder holds
    /// the files of their rows and nothing else.
    fn texts_with_their_files(state: &AppState, root: &Path) -> Vec<String> {
        let conn = state.lock().unwrap();
        let mut files: Vec<String> = db::list_media_local_paths(&conn)
            .unwrap()
            .iter()
            .map(|m| Path::new(&m.storage_path).file_name().unwrap().to_owned())
            .map(|name| name.into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(file_names(root), files);
        for file in files {
            assert_eq!(fs::read(root.join(file)).unwrap(), test_png_bytes(8, 6));
        }
        let mut texts: Vec<String> = db::list_all_entries(&conn)
            .unwrap()
            .into_iter()
            .map(|e| e.content_text.unwrap())
            .collect();
        texts.sort();
        texts
    }

    const FORMATS_IN_STEPS: [ImportFormat; 4] = [
        ImportFormat::MemloreZip,
        ImportFormat::DayOneZip,
        ImportFormat::JourneyZip,
        ImportFormat::MarkdownFolder,
    ];

    /// A stop or an error after two of three steps: their entries are there and
    /// counted, no file is left of the third, and the same source adds the rest.
    /// The error is at the commit, when the step's files are in the media folder.
    #[test]
    fn an_import_in_steps_keeps_what_it_finished_and_can_go_on() {
        for format in &FORMATS_IN_STEPS {
            for cancelled in [true, false] {
                let case = format!("{format:?} cancelled={cancelled}");
                let dir = tempfile::tempdir().unwrap();
                let root = tempfile::tempdir().unwrap();
                let src = write_six(format, dir.path());
                let state = make_state();
                let imported_so_far = || {
                    // From another thread, as the app's own calls come.
                    let waited = std::thread::scope(|s| {
                        s.spawn(|| {
                            let db = state.db_handle();
                            let conn = db.try_lock().ok()?;
                            db::list_all_entries(&conn).ok().map(|rows| rows.len())
                        })
                        .join()
                        .unwrap()
                    });
                    waited.expect("the vault is free between two steps")
                };
                let stop = std::sync::atomic::AtomicBool::new(false);
                let watch = || {
                    if cancelled && imported_so_far() == 4 {
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                };
                if !cancelled {
                    let sql = "CREATE TABLE fails_at_commit (
                             entry_id TEXT REFERENCES entries(id) DEFERRABLE INITIALLY DEFERRED);
                         CREATE TRIGGER fail_at_commit AFTER INSERT ON entries
                         WHEN NEW.content_text = 'ENTRY-6' BEGIN
                             INSERT INTO fails_at_commit VALUES ('no such entry');
                         END;";
                    state.lock().unwrap().execute_batch(sql).unwrap();
                }
                let progress = WhileWriting(&watch);
                let control = TransferControl {
                    progress: Some(&progress),
                    cancel: Some(&stop),
                    ..Default::default()
                };

                let summary = import_stepped(&state, control, root.path(), &src, format, 2);

                let summary = summary.expect(&case);
                assert_eq!(summary.imported, 4, "{case}: {summary:?}");
                assert_eq!(summary.cancelled, cancelled, "{case}");
                let errors = summary.errors.iter().filter(|e| e.starts_with("commit:"));
                assert_eq!(
                    errors.count(),
                    usize::from(!cancelled),
                    "{case}: {summary:?}"
                );
                let texts = texts_with_their_files(&state, root.path());
                assert_eq!(texts, SIX[..4], "{case}");

                let sql = "DROP TRIGGER IF EXISTS fail_at_commit;";
                state.lock().unwrap().execute_batch(sql).unwrap();
                let control = TransferControl::default();
                let rest = import_stepped(&state, control, root.path(), &src, format, 2).unwrap();
                let counts = (rest.imported, rest.skipped_duplicates, rest.cancelled);
                assert_eq!(counts, (2, 4, false), "{case}: {rest:?}");
                assert_eq!(texts_with_their_files(&state, root.path()), SIX, "{case}");
            }
        }
    }

    /// The desktop's import, and a step that is the first: nothing is there.
    #[test]
    fn an_import_that_fails_before_its_first_commit_leaves_nothing() {
        for format in &FORMATS_IN_STEPS {
            for entries_per_step in [None, Some(6)] {
                let case = format!("{format:?} {entries_per_step:?}");
                let dir = tempfile::tempdir().unwrap();
                let root = tempfile::tempdir().unwrap();
                let src = write_six(format, dir.path());
                let state = make_state();
                let sql = "CREATE TABLE fails_at_commit (
                         entry_id TEXT REFERENCES entries(id) DEFERRABLE INITIALLY DEFERRED);
                     CREATE TRIGGER fail_at_commit AFTER INSERT ON entries
                     WHEN NEW.content_text = 'ENTRY-4' BEGIN
                         INSERT INTO fails_at_commit VALUES ('no such entry');
                     END;";
                state.lock().unwrap().execute_batch(sql).unwrap();

                let result = match entries_per_step {
                    None => import_limited(
                        &TransferLimits::desktop(),
                        &state,
                        root.path(),
                        &src,
                        format,
                        ImportMode::MergeNewer,
                    ),
                    Some(n) => {
                        let control = TransferControl::default();
                        import_stepped(&state, control, root.path(), &src, format, n)
                    }
                };

                assert!(result.expect_err(&case).starts_with("commit:"));
                let texts = texts_with_their_files(&state, root.path());
                assert_eq!(texts, Vec::<String>::new(), "{case}");
            }
        }
    }

    /// The same source gives the same rows, files, sync queue and counts in steps
    /// as in one transaction, also where an entry could match an earlier one of
    /// the same source.
    #[test]
    fn an_import_in_steps_equals_one_in_one_transaction() {
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/transfer/golden-v2.memlore.zip");
        let dirs = FORMATS_WITH_IDS.map(|_| tempfile::tempdir().unwrap());
        let mut sources = vec![(ImportFormat::MemloreZip, golden, 5)];
        for (format, dir) in FORMATS_WITH_IDS.into_iter().zip(&dirs) {
            let entry = |id, text| SourceEntry {
                photo: true,
                tag: Some("trip"),
                ..source_entry(id, text)
            };
            let entries = [
                entry("THE-TWIN-1", "The same words."),
                entry("THE-ROW-HERE", "Newer words."),
                entry("THE-TWIN-2", "The same words."),
                entry("not/safe", "An id that sync refuses."),
            ];
            let src = write_source(&format, dir.path(), &entries);
            sources.push((format, src, 4));
        }
        for (format, src, count) in &sources {
            let outcome = |entries_per_step: Option<usize>| {
                let root = tempfile::tempdir().unwrap();
                let state = make_state();
                store_row(&state, "THE-ROW-HERE", "Older words.", 100, true);
                let summary = match entries_per_step {
                    None => import_limited(
                        &TransferLimits::desktop(),
                        &state,
                        root.path(),
                        src,
                        format,
                        ImportMode::MergeNewer,
                    ),
                    Some(n) => {
                        let control = TransferControl::default();
                        import_stepped(&state, control, root.path(), src, format, n)
                    }
                }
                .unwrap();
                let conn = state.lock().unwrap();
                let mut lines: Vec<String> = db::list_all_entries_including_deleted(&conn)
                    .unwrap()
                    .into_iter()
                    .map(|mut e| {
                        // The first journal has another id in every vault.
                        let journal = db::get_journal(&conn, &e.journal_id).unwrap().unwrap();
                        e.journal_id = journal.name;
                        let doc = db::get_entry_content(&conn, &e.id).unwrap().unwrap();
                        let shown = crate::yjs_doc::extract_structure_dump(&doc);
                        let tags = db::get_tags_for_entry(&conn, &e.id).unwrap();
                        let mut tags = Vec::from_iter(tags.into_iter().map(|t| t.name));
                        tags.sort();
                        let pending = is_pending(&conn, &e.id);
                        format!("{e:?} {tags:?} pending={pending} {shown:?}")
                    })
                    .collect();
                for row in db::list_media_local_paths(&conn).unwrap() {
                    let mut media = db::get_media(&conn, &row.id).unwrap().unwrap();
                    let bytes = fs::read(&media.storage_path).unwrap();
                    media.storage_path = content_hash(Some(&hex::encode(bytes)));
                    media.created_at = 0;
                    lines.push(format!("{media:?}"));
                }
                lines.extend(
                    db::list_tags(&conn, None)
                        .unwrap()
                        .into_iter()
                        .map(|t| format!("{} {:?}", t.name, t.color)),
                );
                lines.sort();
                let counts = (summary.imported, summary.skipped_duplicates);
                (counts, summary.errors, lines, file_names(root.path()))
            };

            let at_once = outcome(None);
            assert_eq!(at_once.0, (*count, 0), "{format:?}: {:?}", at_once.1);
            assert!(!at_once.3.is_empty());
            assert_eq!(outcome(Some(1)), at_once, "{format:?}");
            assert_eq!(outcome(Some(3)), at_once, "{format:?}");
        }
    }

    /// What the user does while an import runs counts for the entries that are
    /// still to come, and also between the unpacking of a step's files and the
    /// write.
    #[test]
    fn a_step_sees_what_was_protected_since_the_last_one() {
        const LOCK_ROW: &str = "UPDATE entries SET is_locked = 1 WHERE id = 'THE-ROW-HERE'";
        const HIDE_JOURNAL: &str = "UPDATE journals SET is_invisible = 1 WHERE id = 'ARCHIVED'";
        for (case, change, is_changed) in [
            ("the row was locked", LOCK_ROW, false),
            // It would take the row along, out of the user's sight.
            ("the archive's journal was hidden", HIDE_JOURNAL, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let state = make_state();
            store_row(&state, "THE-ROW-HERE", "Older words.", 100, true);
            let own_journal = {
                let conn = state.lock().unwrap();
                db::get_entry(&conn, "THE-ROW-HERE")
                    .unwrap()
                    .unwrap()
                    .journal_id
            };
            let photo = |id| SourceEntry {
                photo: true,
                ..source_entry(id, id)
            };
            let format = ImportFormat::MemloreZip;
            let src = write_source(
                &format,
                dir.path(),
                &[photo("THE-FIRST-ONE"), photo("THE-ROW-HERE")],
            );
            replace_member(&src, "journals.json", |_| {
                r#"[{"id":"ARCHIVED","name":"A","created_at":1,"updated_at":1}]"#.to_string()
            });
            replace_member(&src, "entries.jsonl", |text| {
                text.replace("not-in-the-archive", "ARCHIVED")
            });
            // The second step has asked for its photo once `THE-FIRST-ONE` is there and
            // the vault is asked twice more.
            let calls_since = std::cell::Cell::new(0);
            let vault = WatchedVault {
                state: &state,
                before: &|conn| {
                    if db::entry_exists(conn, "THE-FIRST-ONE").unwrap() {
                        calls_since.set(calls_since.get() + 1);
                        if calls_since.get() == 2 {
                            conn.execute_batch(change).unwrap();
                        }
                    }
                },
            };

            let control = TransferControl::default();
            let summary = import_stepped(&vault, control, root.path(), &src, &format, 1).unwrap();

            assert!(
                calls_since.get() >= 2,
                "{case}: the change was not made: {summary:?}"
            );
            let row = db::get_entry(&state.lock().unwrap(), "THE-ROW-HERE")
                .unwrap()
                .unwrap();
            assert_eq!(row.journal_id, own_journal, "{case}");
            let text = if is_changed {
                "THE-ROW-HERE"
            } else {
                "Older words."
            };
            assert_eq!(row.content_text.as_deref(), Some(text), "{case}");
            assert_eq!(summary.imported, 1 + u64::from(is_changed), "{case}");
            assert_eq!(summary.errors, Vec::<String>::new(), "{case}");
            texts_with_their_files(&state, root.path());
        }
    }

    /// A journal that the user deletes while an import runs comes back only with an
    /// entry.
    #[test]
    fn a_step_that_skips_its_entries_brings_no_journal_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let state = make_state();
        store_row(&state, "THE-ROW-HERE", "Newer words.", -100, true);
        let format = ImportFormat::MemloreZip;
        let entries = ["THE-FIRST-ONE", "THE-ROW-HERE"].map(|id| source_entry(id, id));
        let src = write_source(&format, dir.path(), &entries);
        replace_member(&src, "journals.json", |_| {
            r#"[{"id":"ARCHIVED","name":"A","created_at":1,"updated_at":1}]"#.to_string()
        });
        replace_member(&src, "entries.jsonl", |text| {
            text.replace("not-in-the-archive", "ARCHIVED")
        });
        let is_deleted = std::cell::Cell::new(false);
        let vault = WatchedVault {
            state: &state,
            before: &|conn| {
                if !is_deleted.get() && db::entry_exists(conn, "THE-FIRST-ONE").unwrap() {
                    let sql = "UPDATE journals SET is_deleted = 1 WHERE id = 'ARCHIVED'";
                    is_deleted.set(conn.execute(sql, []).unwrap() == 1);
                }
            },
        };

        let control = TransferControl::default();
        let summary = import_stepped(&vault, control, root.path(), &src, &format, 1).unwrap();

        assert_eq!((summary.imported, summary.skipped_duplicates), (1, 1));
        assert!(is_deleted.get());
        let conn = state.lock().unwrap();
        let journal = db::get_journal(&conn, "ARCHIVED").unwrap().unwrap();
        assert!(journal.is_deleted);
    }

    /// The vault is free between two steps, so the starter journal goes at the end
    /// only when it is still the one nobody used, and another one is there. A
    /// stopped import keeps it.
    #[test]
    fn an_import_in_steps_removes_the_starter_journal_last_and_only_if_still_unused() {
        type Change = fn(&Connection, &str);
        const STOP: &str = "stopped";
        let changes: [(&str, Change, bool); 9] = [
            ("nothing", |_, _| {}, false),
            (STOP, |_, _| {}, true),
            (
                "an entry",
                |conn, id| {
                    let params = db::CreateEntryParams {
                        journal_id: id,
                        title: None,
                        content_text: Some("mine"),
                        preview_text: None,
                        entry_date: 1_700_000_900,
                    };
                    db::create_entry(conn, params).unwrap();
                },
                true,
            ),
            (
                "renamed",
                |conn, id| {
                    db::update_journal(conn, id, "Diary", None).unwrap();
                },
                true,
            ),
            (
                "locked",
                |conn, id| {
                    db::set_journal_locked(conn, id, true).unwrap();
                },
                true,
            ),
            (
                "hidden",
                |conn, id| {
                    db::set_journal_invisible(conn, id, true, Some("vault")).unwrap();
                },
                true,
            ),
            (
                "synced",
                |conn, id| {
                    db::mark_journal_synced(conn, id, 1).unwrap();
                },
                true,
            ),
            (
                "the metadata was pushed",
                |conn, _| {
                    db::set_surface_push_hash(conn, "metadata", "hash").unwrap();
                },
                true,
            ),
            (
                "the archive's journal was deleted",
                |conn, _| {
                    db::delete_journal(conn, "ARCHIVED").unwrap();
                },
                true,
            ),
        ];
        for (case, change, is_kept) in changes {
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let state = make_state();
            let starter = default_journal_id(&state);
            let format = ImportFormat::MemloreZip;
            let entries = ["THE-FIRST-ONE", "THE-LAST-ONE"].map(|id| SourceEntry {
                photo: true,
                ..source_entry(id, id)
            });
            let src = write_source(&format, dir.path(), &entries);
            replace_member(&src, "journals.json", |_| {
                r#"[{"id":"ARCHIVED","name":"A","created_at":1,"updated_at":1}]"#.to_string()
            });
            replace_member(&src, "entries.jsonl", |text| {
                text.replace("not-in-the-archive", "ARCHIVED")
            });
            let stop = std::sync::atomic::AtomicBool::new(false);
            let is_done = std::cell::Cell::new(false);
            let vault = WatchedVault {
                state: &state,
                before: &|conn| {
                    // Once every entry is there, only the end of the import is left.
                    if !is_done.get() && db::entry_exists(conn, "THE-LAST-ONE").unwrap() {
                        let row = db::get_journal(conn, &starter).unwrap().unwrap();
                        assert!(!row.is_deleted, "{case}: removed too early");
                        change(conn, &starter);
                        is_done.set(true);
                    }
                },
            };
            let stop_at_end = || {
                let conn = state.lock().unwrap();
                if case == STOP && db::entry_exists(&conn, "THE-LAST-ONE").unwrap() {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            };
            let progress = WhileWriting(&stop_at_end);
            let control = TransferControl {
                progress: Some(&progress),
                cancel: Some(&stop),
                ..Default::default()
            };

            let summary = import_stepped(&vault, control, root.path(), &src, &format, 1).unwrap();

            assert_eq!(summary.imported, 2, "{case}: {summary:?}");
            assert_eq!(summary.cancelled, case == STOP, "{case}: {summary:?}");
            assert_eq!(summary.errors, Vec::<String>::new(), "{case}");
            assert_eq!(is_done.get(), case != STOP, "{case}");
            let conn = state.lock().unwrap();
            let row = db::get_journal(&conn, &starter).unwrap().unwrap();
            assert_eq!(row.is_deleted, !is_kept, "{case}");
            if !is_kept {
                let pending = db::list_pending_journal_ids(&conn).unwrap();
                assert!(pending.contains(&starter), "{case}: {pending:?}");
            }
        }
    }

    /// Security: the archive's tags say what an entry is about that the user has
    /// hidden here, or that could not be written.
    #[test]
    fn a_tag_that_only_an_entry_left_out_has_is_not_created() {
        type Change = fn(&Connection);
        let lock_row: Change = |conn| {
            let sql = "UPDATE entries SET is_locked = 1";
            assert_eq!(conn.execute(sql, []).unwrap(), 1);
        };
        let hide_row: Change = |conn| {
            let sql = "UPDATE entries SET is_invisible = 1";
            assert_eq!(conn.execute(sql, []).unwrap(), 1);
        };
        let hide_journal: Change = |conn| {
            conn.execute("DELETE FROM entries", []).unwrap();
            db::upsert_journal(conn, "ARCHIVED", "Hidden", None, 1, 1, 9).unwrap();
            let vault = db::insert_invisible_vault(conn, "verifier").unwrap().id;
            db::set_journal_invisible(conn, "ARCHIVED", true, Some(&vault)).unwrap();
        };
        let cases: [(&str, Change, Option<Vec<u8>>, (u64, u64, usize)); 3] = [
            ("a locked row", lock_row, None, (1, 1, 0)),
            ("an invisible row", hide_row, None, (1, 1, 0)),
            (
                "a refused entry of an invisible journal",
                hide_journal,
                Some(vec![0xff, 0x00, 0x13]),
                (1, 0, 1),
            ),
        ];
        for (case, protect, doc, counts) in cases {
            for entries_per_step in [None, Some(1)] {
                let case = format!("{case}, {entries_per_step:?} per step");
                let dir = tempfile::tempdir().unwrap();
                let root = tempfile::tempdir().unwrap();
                let format = ImportFormat::MemloreZip;
                let left_out = SourceEntry {
                    tag: Some("Left out"),
                    doc: doc.clone(),
                    ..source_entry("THE-ROW-HERE", "Newer words.")
                };
                let written = SourceEntry {
                    tag: Some("Written"),
                    ..source_entry("THE-NEXT-ONE", "Another text.")
                };
                let src = write_source(&format, dir.path(), &[left_out, written]);
                replace_member(&src, "journals.json", |_| {
                    r#"[{"id":"ARCHIVED","name":"A","created_at":1,"updated_at":1}]"#.to_string()
                });
                replace_member(&src, "entries.jsonl", |text| {
                    text.replace("not-in-the-archive", "ARCHIVED")
                });
                replace_member(&src, "tags.json", |_| {
                    let tags = ["Left out", "Written", "Unused"];
                    let tag =
                        |name| serde_json::json!({"id": name, "name": name, "color": "#123456"});
                    serde_json::json!(tags.map(tag)).to_string()
                });
                let state = make_state();
                store_row(&state, "THE-ROW-HERE", "Older words.", 100, true);
                let tags = || {
                    let conn = state.lock().unwrap();
                    let mut stmt = conn
                        .prepare("SELECT name, color FROM tags WHERE is_deleted = 0 ORDER BY name")
                        .unwrap();
                    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
                    rows.unwrap()
                        .collect::<rusqlite::Result<Vec<(String, Option<String>)>>>()
                        .unwrap()
                };
                assert_eq!(tags(), []);
                protect(&state.lock().unwrap());

                let summary = match entries_per_step {
                    None => import_limited(
                        &TransferLimits::desktop(),
                        &state,
                        root.path(),
                        &src,
                        &format,
                        ImportMode::MergeNewer,
                    ),
                    Some(n) => {
                        let control = TransferControl::default();
                        import_stepped(&state, control, root.path(), &src, &format, n)
                    }
                }
                .unwrap();

                let errors = summary.errors.len();
                let came_to = (summary.imported, summary.skipped_duplicates, errors);
                assert_eq!(came_to, counts, "{case}: {summary:?}");
                let coloured = |name: &str| (name.to_string(), Some("#123456".to_string()));
                assert_eq!(tags(), ["Unused", "Written"].map(coloured), "{case}");
            }
        }
    }

    /// An attachment that a step names more than once is one member of the
    /// archive, and only that was checked against the free space.
    #[test]
    fn an_attachment_named_twice_is_unpacked_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let format = ImportFormat::MemloreZip;
        let photo = |id| SourceEntry {
            photo: true,
            ..source_entry(id, id)
        };
        let src = write_source(&format, dir.path(), &[photo("ONE"), photo("TWO")]);
        // Both entries name the first photo, one of them twice.
        replace_member(&src, "entries.jsonl", |text| {
            let text = text.replace("photo-TWO", "photo-ONE");
            let (first, second) = text.split_once('\n').unwrap();
            let mut first: serde_json::Value = serde_json::from_str(first).unwrap();
            let media = first["media"].as_array_mut().unwrap();
            media.push(media[0].clone());
            format!("{first}\n{second}")
        });
        let state = make_state();
        let most = std::cell::Cell::new(0);
        let vault = WatchedVault {
            state: &state,
            before: &|_| most.set(most.get().max(file_names(staging.path()).len())),
        };
        let steps = ImportSteps {
            entries_per_step: 25,
            staging_dir: staging.path(),
        };

        let (summary, _) = super::import_data_in_steps(
            test_env(root.path()),
            &TransferLimits::phone(),
            &vault,
            steps,
            &src.to_string_lossy(),
            format,
            None,
        )
        .unwrap();

        assert_eq!(most.get(), 1);
        assert_eq!(summary.imported, 2, "{summary:?}");
        // One line for each entry whose journal the archive does not have.
        assert_eq!(summary.errors.len(), 2, "{summary:?}");
        texts_with_their_files(&state, root.path());
        let conn = state.lock().unwrap();
        assert!(db::media_exists(&conn, "photo-ONE").unwrap());
    }

    /// What a step holds in memory is more than the text of its entries.
    #[test]
    fn a_step_ends_after_an_entry_with_a_large_field() {
        let large = "x".repeat(MAX_STEP_BYTES);
        for (format, member, field, value) in [
            (
                ImportFormat::JourneyZip,
                "ENTRY-1.json",
                "\"tags\":[]",
                format!("\"tags\":[],\"address\":\"{large}\""),
            ),
            (
                ImportFormat::DayOneZip,
                "Journal.json",
                "\"photos\":[]",
                format!("\"photos\":[{{\"identifier\":\"{large}\"}}]"),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let entries = ["ENTRY-1", "ENTRY-2"].map(|id| source_entry(id, id));
            let src = write_source(&format, dir.path(), &entries);
            replace_member(&src, member, |text| text.replacen(field, &value, 1));
            assert!(fs::metadata(&src).unwrap().len() > 10_000, "{format:?}");
            let state = make_state();
            let seen = std::cell::RefCell::new(Vec::new());
            let watch = || {
                let rows = db::list_all_entries(&state.lock().unwrap()).unwrap();
                seen.borrow_mut().push(rows.len());
            };
            let progress = WhileWriting(&watch);
            let control = TransferControl {
                progress: Some(&progress),
                cancel: None,
                ..Default::default()
            };

            import_stepped(&state, control, root.path(), &src, &format, 25).unwrap();

            assert_eq!(seen.take(), [0, 1, 2], "{format:?}");
        }
    }

    /// An app that was killed between the move of a step's files and its commit
    /// left them in the media folder. They are used, unless they are not the same.
    #[test]
    fn a_step_never_writes_over_a_file_of_the_media_folder() {
        for (case, there, files) in [
            ("left by a killed import", test_png_bytes(8, 6), 1),
            ("another file", b"not the photo".to_vec(), 2),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let format = ImportFormat::MemloreZip;
            let entry = SourceEntry {
                photo: true,
                ..source_entry("THE-ONLY-ONE", "Its text.")
            };
            let src = write_source(&format, dir.path(), &[entry]);
            let file = root.path().join("photo-THE-ONLY-ONE.png");
            fs::write(&file, &there).unwrap();
            let state = make_state();

            let control = TransferControl::default();
            import_stepped(&state, control, root.path(), &src, &format, 25).unwrap();

            assert_eq!(fs::read(&file).unwrap(), there, "{case}");
            assert_eq!(file_names(root.path()).len(), files, "{case}");
            let row = db::get_media(&state.lock().unwrap(), "photo-THE-ONLY-ONE")
                .unwrap()
                .unwrap();
            assert_eq!(
                fs::read(row.storage_path).unwrap(),
                test_png_bytes(8, 6),
                "{case}"
            );
        }
    }

    #[test]
    fn a_stopped_apple_import_leaves_no_entry_and_no_attachment() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Stopped");
        let root = tempfile::tempdir().unwrap();
        let state = make_state();
        let stop = std::sync::atomic::AtomicBool::new(false);
        // Reported once the attachments are staged.
        let watch = || stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let progress = WhileWriting(&watch);
        let format = ImportFormat::AppleJournalFolder;
        for stopped_at_once in [false, true] {
            stop.store(stopped_at_once, std::sync::atomic::Ordering::Relaxed);
            let control = TransferControl {
                progress: Some(&progress),
                cancel: Some(&stop),
                ..Default::default()
            };

            let summary = import_stepped(&state, control, root.path(), export.path(), &format, 25);

            let summary = summary.unwrap();
            assert_eq!((summary.imported, summary.cancelled), (0, true));
            let left = file_names(root.path());
            assert!(left.iter().all(|name| name.starts_with('.')), "{left:?}");
            assert!(db::list_all_entries(&state.lock().unwrap())
                .unwrap()
                .is_empty());
        }
    }

    // ─── Limits for archives from outside ─────────────────────────────────────

    /// Makes the member `name` declare `size` bytes, whatever it holds.
    fn declare_size(zip: &Path, name: &str, size: u32) {
        let mut bytes = fs::read(zip).unwrap();
        let mut patched = 0;
        // Signature of a header, and where it has the size and the name.
        for (signature, size_at, name_at) in [(b"PK\x03\x04", 22, 30), (b"PK\x01\x02", 24, 46)] {
            for at in 0..bytes.len() - name_at - name.len() {
                if bytes[at..].starts_with(signature)
                    && bytes[at + name_at..].starts_with(name.as_bytes())
                {
                    bytes[at + size_at..at + size_at + 4].copy_from_slice(&size.to_le_bytes());
                    patched += 1;
                }
            }
        }
        assert_eq!(patched, 2);
        fs::write(zip, bytes).unwrap();
    }

    /// Writes the zip again with other bytes in `name`.
    fn replace_member(zip: &Path, name: &str, change: impl Fn(String) -> String) {
        use std::io::Write as _;
        let mut old = ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
        let changed = zip.with_extension("changed");
        let mut new = zip::ZipWriter::new(fs::File::create(&changed).unwrap());
        for i in 0..old.len() {
            let mut member = old.by_index(i).unwrap();
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            if member.name() == name {
                bytes = change(String::from_utf8(bytes).unwrap()).into_bytes();
            }
            new.start_file(member.name(), zip::write::SimpleFileOptions::default())
                .unwrap();
            new.write_all(&bytes).unwrap();
        }
        new.finish().unwrap();
        fs::rename(changed, zip).unwrap();
    }

    fn import_limited(
        limits: &TransferLimits,
        state: &AppState,
        root: &Path,
        src: &Path,
        format: &ImportFormat,
        mode: ImportMode,
    ) -> Result<ImportSummary, String> {
        super::import_data_with_limits(
            test_env(root),
            limits,
            state,
            &make_key_state(),
            src.to_string_lossy().to_string(),
            format.clone(),
            mode,
            None,
        )
        .map(|(summary, _videos)| summary)
    }

    /// Two entries, the first one with a photo.
    fn write_limits_source(format: &ImportFormat, dir: &Path) -> PathBuf {
        let with_photo = SourceEntry {
            photo: true,
            ..source_entry("THE-FIRST-ONE", "Its text.")
        };
        write_source(
            format,
            dir,
            &[with_photo, source_entry("THE-NEXT-ONE", "Another text.")],
        )
    }

    #[test]
    fn an_archive_over_a_limit_is_refused_before_anything_is_written() {
        let usual = TransferLimits::desktop();
        let memlore = ImportFormat::MemloreZip;
        let no_change = |_: &Path| {};
        let photo_bytes = test_png_bytes(8, 6).len() as u64;
        let no_room = TransferLimits {
            room: Some(photo_bytes - 1),
            ..usual
        };
        type Craft<'a> = &'a dyn Fn(&Path);
        let cases: [(&str, &ImportFormat, TransferLimits, Craft, &str); 10] = [
            (
                "a manifest over 1 MB",
                &memlore,
                usual,
                &|zip| replace_member(zip, "manifest.json", |text| text + &" ".repeat(1024 * 1024)),
                "manifest.json is larger than 1 MB",
            ),
            (
                "a manifest that holds more than it declares",
                &memlore,
                usual,
                &|zip| declare_size(zip, "manifest.json", 5),
                "more than it declares",
            ),
            (
                "a list of entries that holds more than it declares",
                &memlore,
                usual,
                &|zip| {
                    // Up to the end of a line, where the list could end.
                    let mut archive = ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
                    let name = "entries.jsonl";
                    let list = read_text_member(&mut archive, name, name, 9_000);
                    let first_line = list.unwrap().unwrap().find('\n').unwrap() + 1;
                    declare_size(zip, "entries.jsonl", first_line as u32)
                },
                "more than it declares",
            ),
            (
                "too many members",
                &memlore,
                TransferLimits {
                    members: 4,
                    ..usual
                },
                &no_change,
                "more than 4 files",
            ),
            (
                "too many entries",
                &memlore,
                TransferLimits {
                    entries: 1,
                    ..usual
                },
                &no_change,
                "more than 1 entries",
            ),
            ("no room", &memlore, no_room, &no_change, "disk space"),
            (
                "no room",
                &ImportFormat::DayOneZip,
                no_room,
                &no_change,
                "disk space",
            ),
            (
                "no room",
                &ImportFormat::JourneyZip,
                no_room,
                &no_change,
                "disk space",
            ),
            (
                "a Day One list over the limit for one text",
                &ImportFormat::DayOneZip,
                TransferLimits { text: 100, ..usual },
                &no_change,
                "Journal.json is larger than",
            ),
            (
                // Not read any further: what follows is no JSON.
                "too many entries in a Day One list",
                &ImportFormat::DayOneZip,
                TransferLimits {
                    entries: 2,
                    ..usual
                },
                &|zip| {
                    replace_member(zip, "Journal.json", |_| {
                        r#"{"entries":[{},{},{},oops"#.to_string()
                    })
                },
                "more than 2 entries",
            ),
        ];
        for (case, format, limits, craft, reason) in cases {
            for mode in [ImportMode::MergeNewer, ImportMode::ReplaceAll] {
                let case = format!("{case}, {format:?} {mode:?}");
                let dir = tempfile::tempdir().unwrap();
                let root = tempfile::tempdir().unwrap();
                let (state, ..) = vault_with_attachment(root.path());
                let before = (file_names(root.path()), stored_rows(&state));
                let zip = write_limits_source(format, dir.path());
                craft(&zip);

                let refused = import_limited(&limits, &state, root.path(), &zip, format, mode);

                let error = refused.expect_err(&case);
                assert!(error.contains(reason), "{case}: {error}");
                assert_eq!(
                    (file_names(root.path()), stored_rows(&state)),
                    before,
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn an_attachment_over_a_limit_is_reported_and_leaves_no_file() {
        let usual = TransferLimits::desktop();
        for format in [
            ImportFormat::MemloreZip,
            ImportFormat::DayOneZip,
            ImportFormat::JourneyZip,
        ] {
            for (declared, limits, reason) in [
                (Some(5), usual, "more than it declares"),
                (
                    None,
                    TransferLimits {
                        member: 3_000,
                        ..usual
                    },
                    "larger than",
                ),
            ] {
                let case = format!("{format:?}: {reason}");
                let dir = tempfile::tempdir().unwrap();
                let root = tempfile::tempdir().unwrap();
                let zip = write_limits_source(&format, dir.path());
                let photo = {
                    let zip = ZipArchive::new(fs::File::open(&zip).unwrap()).unwrap();
                    let photo = zip.file_names().find(|name| name.ends_with(".png"));
                    photo.unwrap().to_string()
                };
                match declared {
                    Some(size) => declare_size(&zip, &photo, size),
                    None => declare_size(&zip, &photo, 3_001),
                }
                let state = make_state();

                let summary = import_limited(
                    &limits,
                    &state,
                    root.path(),
                    &zip,
                    &format,
                    ImportMode::MergeNewer,
                )
                .unwrap();

                assert_eq!(summary.imported, 2, "{case}: {summary:?}");
                let reported = summary.errors.iter().filter(|e| e.contains(reason));
                assert_eq!(reported.count(), 1, "{case}: {summary:?}");
                assert_eq!(file_names(root.path()), Vec::<String>::new(), "{case}");
                let rows = db::list_media_local_paths(&state.lock().unwrap()).unwrap();
                assert!(rows.is_empty(), "{case}");
            }
        }
    }

    /// A backup comes back into the vault that wrote it, however full the disk is:
    /// its attachments are there already.
    #[test]
    fn attachments_that_are_here_already_need_no_room() {
        let full_disk = TransferLimits {
            room: Some(0),
            ..TransferLimits::desktop()
        };
        for (full_snapshot, mode) in [
            (true, ImportMode::MergeNewer),
            (true, ImportMode::ReplaceAll),
            (false, ImportMode::ReplaceAll),
        ] {
            let case = format!("full_snapshot={full_snapshot} {mode:?}");
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let (state, id, saved) = vault_with_attachment(root.path());
            // The name that an import or a download gives it.
            let live = root.path().join(format!("{id}.mov"));
            fs::rename(saved, &live).unwrap();
            let scope = {
                let conn = state.lock().unwrap();
                db::update_media_storage_path(&conn, &id, live.to_str().unwrap()).unwrap();
                match full_snapshot {
                    true => ExportScope::All,
                    false => ExportScope::Journal {
                        journal_id: db::list_journals(&conn, None).unwrap()[0].id.clone(),
                    },
                }
            };
            let zip = dir.path().join("backup.zip");
            export_zip(&state, &zip, scope);

            let summary = import_limited(
                &full_disk,
                &state,
                root.path(),
                &zip,
                &ImportFormat::MemloreZip,
                mode,
            )
            .expect(&case);

            assert!(summary.errors.is_empty(), "{case}: {summary:?}");
            let row = db::get_media(&state.lock().unwrap(), &id).unwrap().unwrap();
            assert_eq!(Path::new(&row.storage_path), live, "{case}");
            assert_eq!(file_names(root.path()).len(), 1, "{case}");
        }
    }

    /// Merged: skipped, and the others arrive. Before a "replace all" empties the
    /// vault it refuses the file, as it always did.
    #[test]
    fn an_entry_that_cannot_be_read_is_reported_by_its_line() {
        let limits = TransferLimits {
            text: 2_000,
            ..TransferLimits::desktop()
        };
        let long_line = format!(r#"{{"title":"{}"}}"#, "x".repeat(2_000));
        for (case, line, reason) in [
            (
                "not an entry",
                r#"{"id":"x","journal_id":"x","entry_date":"MY SECRET"}"#,
                "entries.jsonl line 1 is not a valid entry",
            ),
            (
                "too long",
                &long_line,
                "entries.jsonl line 1 is larger than",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let zip = write_limits_source(&ImportFormat::MemloreZip, dir.path());
            replace_member(&zip, "entries.jsonl", |lines| format!("{line}\n{lines}"));
            let import = |state: &AppState, mode| {
                import_limited(
                    &limits,
                    state,
                    root.path(),
                    &zip,
                    &ImportFormat::MemloreZip,
                    mode,
                )
            };

            let summary = import(&make_state(), ImportMode::MergeNewer).expect(case);
            assert_eq!(summary.imported, 2, "{case}: {summary:?}");
            let reported = summary.errors.iter().find(|e| e.starts_with(reason));
            let reported = reported.unwrap_or_else(|| panic!("{case}: {summary:?}"));
            assert!(!reported.contains("SECRET"), "{reported}");

            let state = make_state();
            seed_entry(&state, &make_key_state(), "mine", "my text", SOURCE_DATE);
            let before = stored_rows(&state);
            let error = import(&state, ImportMode::ReplaceAll).expect_err(case);
            assert!(error.starts_with(reason), "{case}: {error}");
            assert_eq!(stored_rows(&state), before, "{case}");
        }
    }

    #[test]
    fn a_text_file_over_the_limit_is_reported_and_the_others_arrive() {
        let limits = TransferLimits {
            text: 200,
            ..TransferLimits::desktop()
        };
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a-long.txt"), "x".repeat(201)).unwrap();
        fs::write(dir.path().join("b-short.txt"), "Its text.").unwrap();
        let state = make_state();

        let summary = import_limited(
            &limits,
            &state,
            dir.path(),
            dir.path(),
            &ImportFormat::PlainTextFolder,
            ImportMode::MergeNewer,
        )
        .unwrap();

        assert_eq!(summary.imported, 1, "{summary:?}");
        assert_eq!(
            summary.errors,
            ["file 1 of 2 (in name order): the file is too large"]
        );
    }

    /// The names in a Journey zip are the user's.
    #[test]
    fn a_journey_error_names_a_file_by_its_position() {
        let dir = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let zip = dir.path().join("journey.zip");
        let entry = r#"{"id":"J","date_journal":1705320000000,"text":"Body","photos":["none.png","MY SECRET.png"]}"#;
        let photo = "photos/MY SECRET.png";
        write_journey_zip_with_photos(
            &zip,
            &[entry, "not JSON"],
            &[(photo, &test_png_bytes(8, 6))],
        );
        declare_size(&zip, photo, 5);

        let summary = import_limited(
            &TransferLimits::desktop(),
            &make_state(),
            root.path(),
            &zip,
            &ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
        )
        .unwrap();

        assert_eq!(summary.imported, 1, "{summary:?}");
        assert_eq!(
            summary.errors,
            [
                "photo 2 of 2 for entry J: read the photo: it holds more than it declares",
                "JSON file 2 of 2 (in the archive's order) is not valid JSON (line 1, column 2)",
            ]
        );
    }

    /// Compressing it would need all of it in memory.
    #[test]
    fn a_photo_too_large_to_compress_is_stored_as_it_is() {
        let photo = test_png_bytes(3000, 1200);
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("journey.zip");
        write_journey_zip_with_photos(
            &zip,
            &[r#"{"id":"J","date_journal":1705320000000,"text":"Body","photos":["p.png"]}"#],
            &[("photos/p.png", &photo)],
        );
        for (photo_in_memory, kept) in [(photo.len() as u64, false), (1_000, true)] {
            let root = tempfile::tempdir().unwrap();
            let state = make_state();
            let limits = TransferLimits {
                photo_in_memory,
                ..TransferLimits::desktop()
            };

            let summary = import_limited(
                &limits,
                &state,
                root.path(),
                &zip,
                &ImportFormat::JourneyZip,
                ImportMode::MergeNewer,
            )
            .unwrap();

            assert!(summary.errors.is_empty(), "{summary:?}");
            let file = root.path().join(&file_names(root.path())[0]);
            assert_eq!(fs::read(file).unwrap() == photo, kept);
        }
    }

    // ─── Day One importer tests ───────────────────────────────────────────────

    #[test]
    fn dayone_import_parses_sample_fixture() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("dayone-sample.zip");

        let journal_json = r#"{
            "entries": [
                {
                    "uuid": "DAYONEENTRY001",
                    "text": "First Day One entry",
                    "creationDate": "2024-01-15T10:30:00Z",
                    "modifiedDate": "2024-01-15T11:00:00Z",
                    "isStarred": true,
                    "tags": ["work", "morning"],
                    "location": {
                        "latitude": 40.7128,
                        "longitude": -74.0060,
                        "placeName": "New York"
                    },
                    "weather": {
                        "conditionsDescription": "Sunny",
                        "weatherCode": "clear"
                    },
                    "photos": []
                },
                {
                    "uuid": "DAYONEENTRY002",
                    "text": "Second Day One entry",
                    "creationDate": "2024-01-16T09:00:00Z",
                    "isStarred": false,
                    "tags": [],
                    "photos": []
                },
                {
                    "uuid": "DAYONEENTRY003",
                    "text": "Third Day One entry",
                    "creationDate": "2024-01-17T08:00:00Z",
                    "isStarred": false,
                    "tags": [],
                    "photos": []
                }
            ]
        }"#;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("Journal.json", opts).unwrap();
        zw.write_all(journal_json.as_bytes()).unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        assert_eq!(
            summary.imported, 3,
            "all 3 entries should be imported; errors: {:?}",
            summary.errors
        );
        assert_eq!(summary.skipped_duplicates, 0);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 3);

        let first = rows
            .iter()
            .find(|r| r.content_text.as_deref() == Some("First Day One entry"))
            .expect("first entry imported");
        assert!(first.is_favorite, "isStarred → is_favorite");
        assert!(
            (first.latitude.unwrap_or(0.0) - 40.7128).abs() < 1e-4,
            "latitude mapped"
        );
        assert!(
            (first.longitude.unwrap_or(0.0) - (-74.0060)).abs() < 1e-4,
            "longitude mapped"
        );

        let tags = db::get_tags_for_entry(&conn, &first.id).unwrap();
        let tag_names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
        assert!(tag_names.contains(&"work"), "work tag imported");
        assert!(tag_names.contains(&"morning"), "morning tag imported");

        let yjs = db::get_entry_content(&conn, &first.id)
            .unwrap()
            .expect("Day One import must store a Yjs blob");
        assert!(!yjs.is_empty());
        assert_eq!(
            yjs_paragraph_texts(&yjs),
            vec!["First Day One entry".to_string()]
        );
    }

    #[test]
    fn dayone_import_converts_markdown_and_lifts_the_leading_heading() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("dayone-markdown.zip");

        // Shape of a real Day One export: title heading, escaped punctuation,
        // inline marks, a fenced block and a moment placeholder for the photo.
        let journal_json = r##"{
            "entries": [{
                "uuid": "DAYONEMD001",
                "text": "# Th\u1eed nghi\u1ec7m\n\n\u0110\u00e2y l\u00e0 n\u1ed9i **dung** xem `code` $1\\+1$\n\n![](dayone-moment://2916E16A)\n\n```\nThu nghiem code\n```",
                "creationDate": "2024-02-01T08:00:00Z",
                "isStarred": false,
                "tags": [],
                "photos": [{"identifier": "2916E16A", "md5": "abc123", "type": "jpeg"}]
            }]
        }"##;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("Journal.json", opts).unwrap();
        zw.write_all(journal_json.as_bytes()).unwrap();
        zw.start_file("photos/abc123.jpeg", opts).unwrap();
        zw.write_all(b"not-a-real-jpeg").unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::get_entry(&conn, "DAYONEMD001")
            .unwrap()
            .expect("entry imported");
        assert_eq!(
            row.title.as_deref(),
            Some("Thử nghiệm"),
            "leading heading becomes the title"
        );

        let content = row.content_text.unwrap_or_default();
        assert!(
            !content.contains('#') && !content.contains("**") && !content.contains("```"),
            "markdown syntax must not survive as text: {content}"
        );
        assert!(
            !content.contains("dayone-moment"),
            "moment placeholder must not survive as text: {content}"
        );
        assert!(content.contains("Đây là nội dung xem code"), "{content}");
        assert!(content.contains("$1+1$"), "escaped punctuation: {content}");
        assert!(content.contains("Thu nghiem code"), "{content}");

        let yjs = db::get_entry_content(&conn, "DAYONEMD001")
            .unwrap()
            .expect("Yjs blob stored");
        assert_eq!(
            yjs_node_tags(&yjs),
            vec!["paragraph", "image", "codeBlock"],
            "markdown blocks become editor nodes"
        );

        // The inline image must point at the media row the photo copy created.
        let media = db::get_media_for_entry(&conn, "DAYONEMD001").unwrap();
        assert_eq!(media.len(), 1, "photo copied");
        assert_eq!(
            media[0].id,
            dayone_media_id(
                "DAYONEMD001",
                &DayOnePhoto {
                    identifier: Some("2916E16A".to_string()),
                    md5: Some("abc123".to_string()),
                    photo_type: Some("jpeg".to_string()),
                }
            )
        );
    }

    #[test]
    fn dayone_import_rejects_unsupported_version() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        // Build a ZIP that mimics a Day One v1 plist export (no Journal.json).
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("dayone-v1.zip");
        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("Journal.plist", opts).unwrap();
        zw.write_all(b"<?xml version=\"1.0\"?><plist></plist>")
            .unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let err = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("Unsupported Day One export version"),
            "expected unsupported-version error, got: {err}"
        );
    }

    // ─── Journey importer tests ───────────────────────────────────────────────

    #[test]
    fn journey_import_parses_sample_fixture() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-sample.zip");

        // Journey v2: one JSON file per entry. date_journal is in milliseconds.
        let entry1 = r#"{"id":"JE001","date_journal":1705320000000,"text":"Journey entry one","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        let entry2 = r#"{"id":"JE002","date_journal":1705406400000,"text":"Journey entry two","lat":51.5074,"lon":-0.1278,"photos":[],"tags":["london"]}"#;
        let entry3 = r#"{"id":"JE003","date_journal":1705492800000,"text":"Journey entry three","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("entry1.json", opts).unwrap();
        zw.write_all(entry1.as_bytes()).unwrap();
        zw.start_file("entry2.json", opts).unwrap();
        zw.write_all(entry2.as_bytes()).unwrap();
        zw.start_file("entry3.json", opts).unwrap();
        zw.write_all(entry3.as_bytes()).unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        assert_eq!(
            summary.imported, 3,
            "all 3 entries should be imported; errors: {:?}",
            summary.errors
        );
        assert_eq!(summary.skipped_duplicates, 0);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 3);

        // Verify date_journal ms → entry_date seconds conversion.
        let e1 = rows
            .iter()
            .find(|r| r.content_text.as_deref() == Some("Journey entry one"))
            .expect("entry one imported");
        assert_eq!(e1.entry_date, 1_705_320_000, "ms/1000 date mapping");

        // Verify lat/lon mapped; (0,0) means no location.
        let e2 = rows
            .iter()
            .find(|r| r.content_text.as_deref() == Some("Journey entry two"))
            .expect("entry two imported");
        assert!(e2.latitude.is_some(), "non-zero lat should be set");
        assert!(
            (e2.latitude.unwrap() - 51.5074).abs() < 1e-4,
            "latitude mapped"
        );
        assert!(e1.latitude.is_none(), "0,0 lat should be None");
    }

    #[test]
    fn journey_import_handles_no_photos() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-no-photos.zip");

        let entry = r#"{"id":"JEA","date_journal":1705320000000,"text":"Entry without photos","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("a.json", opts).unwrap();
        zw.write_all(entry.as_bytes()).unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        assert_eq!(summary.imported, 1);
        assert!(summary.errors.is_empty(), "no errors: {:?}", summary.errors);
    }

    #[test]
    fn journey_photos_without_img_tags_are_attached() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-attach.zip");
        let entry = r#"{"id":"JEATT","date_journal":1705320000000,"text":"Plain photo entry","lat":0.0,"lon":0.0,"photos":["shot.jpg"],"tags":[]}"#;
        write_journey_zip_with_photos(&zip_path, &[entry], &[("photos/shot.jpg", b"jpeg-bytes")]);

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1);
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::list_all_entries(&conn).unwrap().pop().expect("entry");
        let media = db::get_media_for_entry(&conn, &row.id).unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].insertion_mode, "attached");
        let yjs = db::get_entry_content(&conn, &row.id).unwrap().expect("yjs");
        let tags = yjs_node_tags(&yjs);
        assert!(
            !tags.iter().any(|tag| tag == "image"),
            "photos with no <img> must not become inline nodes: {tags:?}"
        );
    }

    #[test]
    fn journey_img_photo_is_inline_and_extra_photo_is_attached() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-mixed.zip");
        let entry = r#"{"id":"JEMIX","date_journal":1705320000000,"text":"<p>hello</p><img src=\"photos/in.jpg\"><p>after</p>","lat":0.0,"lon":0.0,"photos":["in.jpg","extra.jpg"],"tags":[]}"#;
        write_journey_zip_with_photos(
            &zip_path,
            &[entry],
            &[
                ("photos/in.jpg", b"inline-jpeg"),
                ("photos/extra.jpg", b"attach-jpeg"),
            ],
        );

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1);
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::list_all_entries(&conn).unwrap().pop().expect("entry");
        let media = db::get_media_for_entry(&conn, &row.id).unwrap();
        assert_eq!(media.len(), 2, "{media:?}");
        let modes: Vec<&str> = media.iter().map(|m| m.insertion_mode.as_str()).collect();
        assert!(
            modes.contains(&"inline") && modes.contains(&"attached"),
            "HTML <img> is inline; leftover photos array item is attached: {modes:?}"
        );
        let yjs = db::get_entry_content(&conn, &row.id).unwrap().expect("yjs");
        let tags = yjs_node_tags(&yjs);
        assert!(
            tags.iter().any(|tag| tag == "image"),
            "inline Journey photo must become an editor image node: {tags:?}"
        );
        let inline_id = media
            .iter()
            .find(|m| m.insertion_mode == "inline")
            .map(|m| m.id.as_str())
            .expect("inline row");
        assert!(
            tags.iter().any(|tag| tag == "image"),
            "inline id {inline_id} should be bound in yjs: {tags:?}"
        );
    }

    #[test]
    fn journey_photo_ids_are_deterministic_per_source_entry() {
        // (case, entry JSON, chosen entry id the v5 ids derive from; None = no
        // source id, so the entry id and with it theirs are random)
        let cases: [(&str, &str, Option<&str>); 2] = [
            (
                "source id",
                r#"{"id":"JEDET-01","date_journal":1705320000000,"text":"<p>hello</p><img src=\"photos/in.jpg\">","lat":0.0,"lon":0.0,"photos":["in.jpg","extra.jpg"],"tags":[]}"#,
                Some("JEDET-01"),
            ),
            (
                "no source id",
                r#"{"date_journal":1705320000000,"text":"<p>hello</p><img src=\"photos/in.jpg\">","lat":0.0,"lon":0.0,"photos":["in.jpg","extra.jpg"],"tags":[]}"#,
                None,
            ),
        ];
        let tmp = tempfile::tempdir().unwrap();
        for (case, entry, chosen) in cases {
            let zip_path = tmp
                .path()
                .join(format!("journey-det-{}.zip", chosen.is_some()));
            write_journey_zip_with_photos(
                &zip_path,
                &[entry],
                &[
                    ("photos/in.jpg", b"inline-jpeg"),
                    ("photos/extra.jpg", b"attach-jpeg"),
                ],
            );
            let import = |state: &AppState| {
                let summary = import_data_inner(
                    None,
                    state,
                    &make_key_state(),
                    zip_path.to_string_lossy().to_string(),
                    ImportFormat::JourneyZip,
                    ImportMode::MergeNewer,
                    None,
                )
                .unwrap();
                assert!(summary.errors.is_empty(), "{case}: {:?}", summary.errors);
                summary
            };
            let media_ids = |state: &AppState| {
                let conn = state.lock().unwrap();
                let rows = db::list_all_entries(&conn).unwrap();
                assert_eq!(rows.len(), 1, "{case}: one entry");
                let mut media: Vec<(String, String)> = db::get_media_for_entry(&conn, &rows[0].id)
                    .unwrap()
                    .into_iter()
                    .map(|m| (m.id, m.storage_path))
                    .collect();
                media.sort();
                (rows[0].id.clone(), media)
            };

            let roots = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
            let states = [make_state(), make_state()];
            for (state, root) in states.iter().zip(&roots) {
                set_media_root(state, root.path());
                assert_eq!(import(state).imported, 1, "{case}");
            }
            let (entry_a, media_a) = media_ids(&states[0]);
            let (_, media_b) = media_ids(&states[1]);
            assert_eq!(media_a.len(), 2, "{case}: {media_a:?}");
            let ids_a: Vec<&String> = media_a.iter().map(|(id, _)| id).collect();
            let ids_b: Vec<&String> = media_b.iter().map(|(id, _)| id).collect();
            match chosen {
                Some(chosen) => {
                    assert_eq!(entry_a, chosen, "{case}: source id kept");
                    let mut expected: Vec<String> = ["in.jpg", "extra.jpg"]
                        .iter()
                        .map(|name| {
                            let key = format!("journey:{chosen}:{name}");
                            uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, key.as_bytes())
                                .to_string()
                        })
                        .collect();
                    expected.sort();
                    assert_eq!(ids_a, expected.iter().collect::<Vec<_>>(), "{case}");
                    assert_eq!(ids_a, ids_b, "{case}: same ids on two databases");
                }
                None => assert_ne!(ids_a, ids_b, "{case}: no source id, no shared ids"),
            }

            // A second import of the same export into the same database is a
            // same-id skip: the original's media rows and files stay as they are.
            let again = import(&states[0]);
            assert_eq!((again.imported, again.skipped_duplicates), (0, 1), "{case}");
            assert_eq!(
                media_ids(&states[0]),
                (entry_a.clone(), media_a.clone()),
                "{case}"
            );

            // So are the ones of a row that comes back, and its new body shows
            // no photo that is not there.
            db::trash_entry(&states[0].lock().unwrap(), &entry_a, now_unix()).unwrap();
            assert_eq!(import(&states[0]).imported, 1, "{case}");
            let doc = stored_rows(&states[0]).remove(0).1.unwrap();
            let shown = crate::yjs_doc::extract_inline_media_ids(&doc).unwrap();
            assert_eq!(shown.len(), 1, "{case}");
            assert!(media_a.iter().any(|(id, _)| shown.contains(id)), "{case}");
            assert_eq!(media_ids(&states[0]), (entry_a, media_a), "{case}");
        }
    }

    #[test]
    fn journey_import_skips_auxiliary_json_without_entry_fields() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-aux.zip");

        // A real entry plus an auxiliary JSON file with no entry fields.
        let real_entry = r#"{"id":"JE001","date_journal":1705320000000,"text":"Real entry","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        let aux_json = r#"{"version":"2.0","app":"Journey","schema":"metadata"}"#;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("entry1.json", opts).unwrap();
        zw.write_all(real_entry.as_bytes()).unwrap();
        zw.start_file("metadata.json", opts).unwrap();
        zw.write_all(aux_json.as_bytes()).unwrap();
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        assert_eq!(
            summary.imported, 1,
            "auxiliary JSON must not produce phantom entry; errors: {:?}",
            summary.errors
        );
    }

    #[test]
    fn dayone_import_rejects_unsafe_photo_extension() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("dayone-unsafe-photo.zip");

        // Entry with a photo whose photo_type contains path traversal.
        let journal_json = r#"{
            "entries": [{
                "uuid": "UNSAFE001",
                "text": "Entry with unsafe photo",
                "creationDate": "2024-01-15T10:30:00Z",
                "isStarred": false,
                "tags": [],
                "photos": [{"md5": "abc123", "type": "../evil"}]
            }]
        }"#;

        let f = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("Journal.json", opts).unwrap();
        zw.write_all(journal_json.as_bytes()).unwrap();
        // No actual photo blob — copy_blob_from_zip silently skips absent blobs.
        zw.finish().unwrap();

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        // Entry itself should import; the photo should not produce a path-traversal file.
        assert_eq!(
            summary.imported, 1,
            "entry must import despite unsafe photo"
        );
        let conn = state.lock().unwrap();
        let media = db::get_media_for_entry(&conn, "UNSAFE001").unwrap();
        assert!(
            media.is_empty(),
            "no media row must be inserted for absent/unsafe photo blob"
        );
    }

    #[test]
    fn dayone_import_mergenewer_skips_duplicate_on_second_run() {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let journal_json = r#"{
            "entries": [{
                "uuid": "DEDUP001",
                "text": "Dedup test entry",
                "creationDate": "2024-01-15T10:30:00Z",
                "isStarred": false,
                "tags": [],
                "photos": []
            }]
        }"#;

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("dayone-dedup.zip");

        let make_zip = |path: &std::path::Path| {
            let f = std::fs::File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("Journal.json", opts).unwrap();
            zw.write_all(journal_json.as_bytes()).unwrap();
            zw.finish().unwrap();
        };
        make_zip(&zip_path);

        let state = make_state();
        let ks = make_key_state();

        // First import.
        let s1 = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(s1.imported, 1);
        assert_eq!(s1.skipped_duplicates, 0);

        // Second import of the same ZIP — must skip the duplicate.
        let s2 = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::DayOneZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(s2.imported, 0, "duplicate must be skipped on second run");
        assert_eq!(s2.skipped_duplicates, 1, "duplicate counter must increment");

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "exactly one entry in DB after two imports");
    }

    fn write_journey_zip(path: &std::path::Path, json_entries: &[&str]) {
        write_journey_zip_with_photos(path, json_entries, &[]);
    }

    fn write_journey_zip_with_photos(
        path: &std::path::Path,
        json_entries: &[&str],
        photos: &[(&str, &[u8])],
    ) {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;

        let f = std::fs::File::create(path).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        for (i, json) in json_entries.iter().enumerate() {
            zw.start_file(format!("entry{i}.json"), opts).unwrap();
            zw.write_all(json.as_bytes()).unwrap();
        }
        for (name, bytes) in photos {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(bytes).unwrap();
        }
        zw.finish().unwrap();
    }

    /// Top-level node tags of an imported Yjs blob, in document order.
    fn yjs_node_tags(bytes: &[u8]) -> Vec<String> {
        use yrs::types::xml::XmlOut;
        use yrs::updates::decoder::Decode;
        use yrs::{Doc, Transact, Update, XmlFragment};

        let update = Update::decode_v1(bytes).expect("decode yjs update v1");
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            txn.apply_update(update).expect("apply yjs update");
        }
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        fragment
            .children(&txn)
            .map(|child| match child {
                XmlOut::Element(el) => el.tag().to_string(),
                XmlOut::Text(_) => String::from("#text"),
                XmlOut::Fragment(_) => String::from("#fragment"),
            })
            .collect()
    }

    fn yjs_paragraph_texts(bytes: &[u8]) -> Vec<String> {
        use yrs::types::xml::XmlOut;
        use yrs::updates::decoder::Decode;
        use yrs::{Doc, GetString, Transact, Update, XmlFragment};

        let update = Update::decode_v1(bytes).expect("decode yjs update v1");
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            txn.apply_update(update).expect("apply yjs update");
        }
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        fragment
            .children(&txn)
            .filter_map(|child| match child {
                XmlOut::Element(el) if el.tag().as_ref() == "paragraph" => {
                    let mut text = String::new();
                    for node in el.children(&txn) {
                        if let XmlOut::Text(t) = node {
                            text.push_str(&t.get_string(&txn));
                        }
                    }
                    Some(text)
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn journey_import_html_extracts_title_strips_tags_and_builds_yjs() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-html.zip");
        let entry = r#"{"id":"JEHTML-0001","date_journal":1705320000000,"text":"<h1>Đám giỗ ngoại</h1><p dir=\"auto\">Hôm nay là tròn 3 năm.</p>","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::get_entry(&conn, "JEHTML-0001")
            .unwrap()
            .expect("HTML Journey entry imported");
        assert_eq!(row.title.as_deref(), Some("Đám giỗ ngoại"));
        assert_eq!(row.content_text.as_deref(), Some("Hôm nay là tròn 3 năm."));
        assert_eq!(row.preview_text.as_deref(), Some("Hôm nay là tròn 3 năm."));

        let yjs = db::get_entry_content(&conn, "JEHTML-0001")
            .unwrap()
            .expect("yjs_doc must be stored");
        assert!(!yjs.is_empty(), "yjs_doc must be non-empty");
        assert_eq!(
            yjs_paragraph_texts(&yjs),
            vec!["Hôm nay là tròn 3 năm.".to_string()]
        );
    }

    #[test]
    fn journey_import_plaintext_keeps_content_and_builds_yjs() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-plain.zip");
        let entry = r#"{"id":"JEPLAIN-0001","date_journal":1705320000000,"text":"Journey entry one","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::get_entry(&conn, "JEPLAIN-0001")
            .unwrap()
            .expect("plaintext Journey entry imported");
        assert_eq!(row.content_text.as_deref(), Some("Journey entry one"));
        let yjs = db::get_entry_content(&conn, "JEPLAIN-0001")
            .unwrap()
            .expect("yjs_doc must be stored for plaintext Journey entries");
        assert!(!yjs.is_empty());
        let paras = yjs_paragraph_texts(&yjs);
        assert_eq!(paras, vec!["Journey entry one".to_string()]);
    }

    #[test]
    fn journey_import_html_decodes_amp_and_nbsp() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-entities.zip");
        let entry = r#"{"id":"JEENT-0001","date_journal":1705320000000,"text":"<p>Tom &amp; Jerry&nbsp;ok</p>","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let ks = make_key_state();
        import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        let conn = state.lock().unwrap();
        let row = db::get_entry(&conn, "JEENT-0001")
            .unwrap()
            .expect("entity Journey entry imported");
        let content = row.content_text.as_deref().unwrap_or("");
        assert!(
            content.contains("Tom & Jerry"),
            "must decode &amp; to &, got {content:?}"
        );
        assert!(
            content.contains("Jerry ok") || content.contains("Jerry\u{00a0}ok"),
            "must decode &nbsp; to a space (or nbsp), got {content:?}"
        );
        assert!(
            !content.contains("&amp;") && !content.contains("&nbsp;"),
            "raw entities must not remain, got {content:?}"
        );
    }

    #[test]
    fn journey_import_uses_requested_journal_id() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-journal.zip");
        let entry = r#"{"id":"JEJID-0001","date_journal":1705320000000,"text":"Filed elsewhere","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let target_id = {
            let conn = state.lock().unwrap();
            db::create_journal(&conn, "Travel", None).unwrap().id
        };
        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            Some(target_id.clone()),
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);

        let conn = state.lock().unwrap();
        let row = db::get_entry(&conn, "JEJID-0001")
            .unwrap()
            .expect("entry imported into requested journal");
        assert_eq!(row.journal_id, target_id);
    }

    #[test]
    fn journey_import_unknown_journal_id_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-bad-journal.zip");
        let entry = r#"{"id":"JEBAD","date_journal":1705320000000,"text":"Should not import","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let ks = make_key_state();
        let err = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            Some("no-such-journal".to_string()),
        )
        .unwrap_err();
        assert!(
            err.contains("Journal not found"),
            "expected unknown-journal error, got: {err}"
        );
    }

    #[test]
    fn journey_import_rejects_deleted_journal_id() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-deleted-journal.zip");
        let entry = r#"{"id":"JEDEL","date_journal":1705320000000,"text":"Should not import","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let deleted_id = {
            let conn = state.lock().unwrap();
            let journal = db::create_journal(&conn, "Gone", None).unwrap();
            db::delete_journal(&conn, &journal.id).unwrap();
            journal.id
        };
        let ks = make_key_state();
        let err = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            Some(deleted_id),
        )
        .unwrap_err();
        assert!(
            err.contains("Journal not found"),
            "expected deleted-journal error, got: {err}"
        );
    }

    #[test]
    fn journey_import_heals_same_id_row_missing_yjs() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-heal.zip");
        let html = "<h1>Đám giỗ ngoại</h1><p dir=\"auto\">Hôm nay là tròn 3 năm.</p>";
        let entry = r#"{"id":"JEHEAL","date_journal":1705320000000,"text":"<h1>Đám giỗ ngoại</h1><p dir=\"auto\">Hôm nay là tròn 3 năm.</p>","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        {
            let conn = state.lock().unwrap();
            let jid = db::list_journals(&conn, None).unwrap()[0].id.clone();
            let broken = ImportedEntry {
                id: "JEHEAL".into(),
                journal_id: jid.clone(),
                entry_date: 1_705_320_000,
                title: None,
                content_text: Some(html.to_string()),
                yjs_doc_b64: None,
                preview_text: Some(html.chars().take(160).collect()),
                emotion: None,
                location_label: None,
                location_address: None,
                weather_summary: None,
                weather_icon: None,
                latitude: None,
                longitude: None,
                is_favorite: None,
                created_at: 1_705_320_000,
                updated_at: 1_705_320_000,
                tags: Vec::new(),
                media: Vec::new(),
                partial: false,
            };
            write_entry_row(&conn, "JEHEAL", &jid, &broken).unwrap();
        }

        let ks = make_key_state();
        let summary = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();
        assert_eq!(summary.imported, 1, "errors: {:?}", summary.errors);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "heal must overwrite, not twin");
        let row = db::get_entry(&conn, "JEHEAL")
            .unwrap()
            .expect("same Journey id reused");
        assert_eq!(row.title.as_deref(), Some("Đám giỗ ngoại"));
        assert_eq!(row.content_text.as_deref(), Some("Hôm nay là tròn 3 năm."));
        let yjs = db::get_entry_content(&conn, "JEHEAL")
            .unwrap()
            .expect("healed row must have yjs_doc");
        assert_eq!(
            yjs_paragraph_texts(&yjs),
            vec!["Hôm nay là tròn 3 năm.".to_string()]
        );
    }

    #[test]
    fn journey_reimport_resurrects_after_journal_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey-resurrect.zip");
        let entry = r#"{"id":"JERES-01","date_journal":1705320000000,"text":"Resurrect me","lat":0.0,"lon":0.0,"photos":[],"tags":[]}"#;
        write_journey_zip(&zip_path, &[entry]);

        let state = make_state();
        let dump_id = {
            let conn = state.lock().unwrap();
            db::create_journal(&conn, "Dump", None).unwrap().id
        };
        let ks = make_key_state();
        let first = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            Some(dump_id.clone()),
        )
        .unwrap();
        assert_eq!(first.imported, 1, "errors: {:?}", first.errors);

        let live_id = {
            let conn = state.lock().unwrap();
            db::delete_journal(&conn, &dump_id).unwrap();
            assert_eq!(
                db::list_all_entries(&conn).unwrap().len(),
                0,
                "deleted journal must hide its entries"
            );
            let tombstone = db::get_entry(&conn, "JERES-01")
                .unwrap()
                .expect("soft-deleted row must remain");
            assert!(tombstone.is_deleted);
            db::list_journals(&conn, None).unwrap()[0].id.clone()
        };

        let second = import_data_inner(
            None,
            &state,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            Some(live_id.clone()),
        )
        .unwrap();
        assert_eq!(
            second.imported, 1,
            "re-import after journal delete must resurrect, not skip; skipped={} errors={:?}",
            second.skipped_duplicates, second.errors
        );
        assert_eq!(second.skipped_duplicates, 0);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "no twin; the tombstone must come back");
        assert_eq!(rows[0].id, "JERES-01");
        assert!(!rows[0].is_deleted);
        assert_eq!(rows[0].journal_id, live_id);
        assert_eq!(rows[0].content_text.as_deref(), Some("Resurrect me"));
    }

    #[test]
    fn zip_import_compresses_oversized_photo_with_configured_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("journey.zip");
        write_journey_zip_with_photos(
            &zip_path,
            &[
                r#"{"id":"with-photo","date_journal":1700000000000,"text":"x","photos":["big.png"]}"#,
            ],
            &[("photos/big.png", &test_png_bytes(3000, 1200))],
        );
        let state = make_state();
        let media_root = tempfile::tempdir().unwrap();
        // Aggressive, NOT the Standard fallback — so this asserts the DB
        // setting is actually read, not just that some preset ran.
        db::set_setting(
            &state.lock().unwrap(),
            "media_compression_mode",
            "aggressive",
        )
        .unwrap();

        super::import_data_inner(
            test_env(media_root.path()),
            &state,
            &make_key_state(),
            zip_path.to_string_lossy().to_string(),
            ImportFormat::JourneyZip,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap();

        let conn = state.lock().unwrap();
        let media_id = journey_media_id("with-photo", "big.png");
        let row = db::get_media(&conn, &media_id).unwrap().unwrap();
        assert_eq!(
            row.file_type, "image/jpeg",
            "re-encode must update the mime"
        );
        assert_eq!(row.file_name, format!("{media_id}.jpg"));
        assert!(row.storage_path.ends_with(".jpg"));
        assert!(
            !media_root.path().join(format!("{media_id}.png")).exists(),
            "the uncompressed source must never be written"
        );
        let on_disk = std::fs::metadata(&row.storage_path).unwrap().len();
        assert_eq!(row.file_size, Some(on_disk as i64));
        // The stored file is resized to the CONFIGURED preset's long edge
        // (Aggressive = 1600, not the Standard fallback's 2400). Absolute byte
        // size is not asserted — a synthetic gradient PNG deflates better than
        // any JPEG re-encode of it.
        let stored = image::ImageReader::open(&row.storage_path)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(stored, (1600, 640));
    }

    #[test]
    fn stage_apple_resources_applies_configured_image_compression() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_big.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_big.html",
            "Big",
            &photo_card("Resources/big.png"),
        );
        fs::write(
            export.path().join("Resources/big.png"),
            test_png_bytes(3000, 1200),
        )
        .unwrap();

        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let expected_source_hash = scan.resources[0].sha256.clone();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(
            &scan,
            media_root.path(),
            AppleStagingLimits {
                compression: crate::utils::image_compression::CompressionMode::Aggressive,
                ..Default::default()
            },
        )
        .expect("staging must succeed");

        assert_eq!(staged.media.len(), 1);
        let item = &staged.media[0];
        assert_eq!(item.mime, "image/jpeg", "re-encode must update the mime");
        assert_eq!(item.storage_path.extension().unwrap(), "jpg");
        assert!(
            !media_root
                .path()
                .join(format!("{}.png", item.media_id))
                .exists(),
            "the pre-compression original must be removed"
        );
        assert_eq!(
            item.byte_len,
            fs::metadata(&item.storage_path).unwrap().len(),
            "byte_len feeds media.file_size — it must describe the stored file"
        );
        assert_eq!(
            item.sha256, expected_source_hash,
            "sha256 stays the source-provenance hash, not the stored bytes"
        );
        // Dimensions and thumbnail are read from the stored bytes, matching a
        // normal editor insert (Aggressive caps the long edge at 1600 px).
        assert_eq!(item.width, Some(1600));
        assert_eq!(item.height, Some(640));
        assert!(item.thumbnail_path.is_some());
    }

    /// A PNG whose pixels are pseudo-random, so deflate cannot shrink it and a
    /// JPEG re-encode genuinely wins. `test_png_bytes`' smooth gradient is the
    /// opposite case — it deflates smaller than any JPEG of it.
    fn noisy_png_bytes(width: u32, height: u32) -> Vec<u8> {
        use image::{ImageBuffer, ImageFormat, Rgb};
        use std::io::Cursor;
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |_, _| {
            // xorshift64 — deterministic, no rng dependency.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            Rgb([seed as u8, (seed >> 8) as u8, (seed >> 16) as u8])
        });
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn test_png_bytes(width: u32, height: u32) -> Vec<u8> {
        use image::{ImageBuffer, ImageFormat, Rgb};
        use std::io::Cursor;
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn jpeg_with_exif_datetime(datetime: &str) -> Vec<u8> {
        use image::{ImageBuffer, ImageFormat, Rgb};
        use std::io::Cursor;
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(8, 6, |_, _| Rgb([20, 40, 60]));
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
            .unwrap();

        let field = exif::Field {
            tag: exif::Tag::DateTimeOriginal,
            ifd_num: exif::In::PRIMARY,
            value: exif::Value::Ascii(vec![datetime.as_bytes().to_vec()]),
        };
        let mut writer = exif::experimental::Writer::new();
        writer.push_field(&field);
        let mut tiff = Cursor::new(Vec::new());
        writer.write(&mut tiff, false).expect("write EXIF TIFF");
        let tiff = tiff.into_inner();

        let mut app1 = Vec::new();
        app1.extend_from_slice(&[0xFF, 0xE1]);
        let payload_len = 2 + 6 + tiff.len();
        app1.extend_from_slice(&(payload_len as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&tiff);

        let mut out = Vec::with_capacity(2 + app1.len() + jpeg.len().saturating_sub(2));
        out.extend_from_slice(&[0xFF, 0xD8]);
        out.extend_from_slice(&app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    fn write_apple_index(root: &Path, entry_files: &[&str]) {
        fs::create_dir_all(root.join("Entries")).unwrap();
        fs::create_dir_all(root.join("Resources")).unwrap();
        let links: String = entry_files
            .iter()
            .map(|name| format!(r#"<p><a href="Entries/{name}">{name}</a></p>"#))
            .collect();
        fs::write(
            root.join("index.html"),
            format!("<!DOCTYPE html><html><body>{links}</body></html>"),
        )
        .unwrap();
    }

    fn write_apple_entry(root: &Path, file_name: &str, title: &str, grid: &str) {
        fs::write(
            root.join("Entries").join(file_name),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title></head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="assetGrid">{grid}</div>
<div class="title">{title}</div>
<div class="bodyText">synthetic body</div>
</body></html>
"#
            ),
        )
        .unwrap();
    }

    fn photo_card(src: &str) -> String {
        format!(
            r#"<div class="gridItem assetType_photo "><img class="asset_image" src="{src}"></div>"#
        )
    }

    fn video_card(src: &str) -> String {
        format!(
            r#"<div class="gridItem assetType_video "><video class="asset_video"><source src="{src}" type="video/mp4"></video></div>"#
        )
    }

    fn audio_card(src: &str) -> String {
        format!(
            r#"<div class="gridItem assetType_audio "><audio><source src="{src}" type="audio/wav"></audio></div>"#
        )
    }

    fn map_card(src: &str) -> String {
        format!(
            r#"<div class="gridItem assetType_map "><img class="asset_image" src="{src}"></div>"#
        )
    }

    fn live_card(src: &str) -> String {
        format!(
            r#"<div class="gridItem assetType_livephoto "><img class="asset_image" src="{src}"></div>"#
        )
    }

    fn sha256_file(path: &Path) -> String {
        let bytes = fs::read(path).unwrap();
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        hex::encode(hasher.finalize())
    }

    fn persist_staged(conn: &rusqlite::Connection, entry_id: &str, staged: &AppleStagedMedia) {
        db::insert_apple_imported_media(
            conn,
            db::AppleImportedMediaParams {
                id: &staged.media_id,
                entry_id,
                file_name: &staged.source_file_name,
                file_type: &staged.mime,
                storage_path: &staged.storage_path.to_string_lossy(),
                thumbnail_path: staged.thumbnail_path.as_ref().map(|p| p.to_str().unwrap()),
                file_size: Some(staged.byte_len as i64),
                sort_order: staged.sort_order,
                insertion_mode: staged.insertion_mode.as_str(),
                width: staged.width,
                height: staged.height,
                duration_seconds: staged.duration_seconds,
                exif_date: staged.capture_unix,
                exif_latitude: staged.exif_latitude,
                exif_longitude: staged.exif_longitude,
            },
        )
        .unwrap();
    }

    #[test]
    fn stage_apple_resources_image_video_audio_and_generic_attachment() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let png = test_png_bytes(32, 24);
        fs::write(export.path().join("Resources/photo.png"), &png).unwrap();
        fs::write(export.path().join("Resources/clip.mov"), b"synthetic-mov").unwrap();
        fs::write(export.path().join("Resources/voice.wav"), b"synthetic-wav").unwrap();
        fs::write(export.path().join("Resources/notes.pdf"), b"%PDF-synthetic").unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Mixed",
            &format!(
                "{}{}{}{}",
                photo_card("../Resources/photo.png"),
                video_card("../Resources/clip.mov"),
                audio_card("../Resources/voice.wav"),
                photo_card("../Resources/notes.pdf"),
            ),
        );

        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(staged.media.len(), 4);
        assert_eq!(staged.media[0].mime, "image/png");
        assert_eq!(
            staged.media[0].insertion_mode,
            AppleStagedInsertionMode::Attached
        );
        assert_eq!(staged.media[0].sort_order, 0);
        assert_eq!(staged.media[0].width, Some(32));
        assert_eq!(staged.media[0].height, Some(24));
        assert!(
            staged.media[0].thumbnail_path.is_some(),
            "PNG should get a thumbnail"
        );
        assert_eq!(staged.media[1].mime, "video/quicktime");
        assert_eq!(
            staged.media[1].insertion_mode,
            AppleStagedInsertionMode::Attached
        );
        assert_eq!(staged.media[1].sort_order, 1);
        assert_eq!(staged.media[2].mime, "audio/wav");
        assert_eq!(staged.media[2].sort_order, 2);
        assert_eq!(staged.media[3].mime, "application/octet-stream");
        assert_eq!(
            staged.media[3].insertion_mode,
            AppleStagedInsertionMode::Attached
        );
        assert!(
            staged.media[3]
                .warnings
                .iter()
                .any(|w| { w.kind == AppleStagingWarningKind::UnknownReferencedAttachment }),
            "unknown referenced file is an attachment warning: {:?}",
            staged.media[3].warnings
        );
        assert!(
            staged
                .warnings
                .iter()
                .any(|w| { w.kind == AppleStagingWarningKind::UnknownReferencedAttachment }),
            "top-level staging warnings include attachment accounting: {:?}",
            staged.warnings
        );

        let state = make_state();
        let locked = state.lock().unwrap();
        let jid = db::list_journals(&locked, None).unwrap()[0].id.clone();
        let eid = db::create_entry(
            &locked,
            db::CreateEntryParams {
                journal_id: &jid,
                title: Some("Mixed"),
                content_text: Some("body"),
                preview_text: None,
                entry_date: 1_700_000_000,
            },
        )
        .unwrap()
        .id;
        for item in &staged.media {
            persist_staged(&locked, &eid, item);
        }
        let rows = db::get_media_for_entry(&locked, &eid).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].file_type, "image/png");
        assert_eq!(rows[1].file_type, "video/quicktime");
        assert_eq!(rows[2].file_type, "audio/wav");
        assert!(
            rows.iter().all(|m| m.insertion_mode == "attached"),
            "Apple Journal media is always attached: {rows:?}"
        );
        assert!(rows.iter().all(|m| m.upload_status == "pending"));
    }

    #[test]
    fn stage_apple_resources_heic_keeps_original_without_thumbnail() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let heic = b"ftypheic-synthetic-original";
        fs::write(export.path().join("Resources/still.heic"), heic).unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "HEIC",
            &live_card("../Resources/still.heic"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(staged.media.len(), 1);
        assert_eq!(staged.media[0].mime, "image/heic");
        assert!(staged.media[0].thumbnail_path.is_none());
        assert!(
            staged.media[0]
                .warnings
                .iter()
                .any(|w| w.kind == AppleStagingWarningKind::NoThumbnail),
            "HEIC must take the no-thumbnail warning path: {:?}",
            staged.media[0].warnings
        );
        let dest = &staged.media[0].storage_path;
        assert_eq!(fs::read(dest).unwrap(), heic);
        assert_eq!(staged.media[0].sha256, scan.resources[0].sha256);
    }

    #[test]
    fn stage_apple_resources_video_over_upload_cap_still_imports_locally() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let video = vec![0xABu8; 4096];
        fs::write(export.path().join("Resources/clip.mov"), &video).unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Big video",
            &video_card("../Resources/clip.mov"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(
            &scan,
            media_root.path(),
            AppleStagingLimits {
                photo_upload_bytes: Some(1024),
                video_upload_bytes: Some(1024),
                ..Default::default()
            },
        )
        .expect("local import must succeed over the upload cap");
        assert_eq!(staged.media.len(), 1);
        assert!(staged.media[0].exceeds_video_upload_limit);
        assert!(!staged.media[0].exceeds_photo_upload_limit);
        assert_eq!(fs::read(&staged.media[0].storage_path).unwrap(), video);
        assert!(
            staged.media[0]
                .warnings
                .iter()
                .any(|w| { w.kind == AppleStagingWarningKind::ExceedsVideoUploadLimit }),
            "upload-size constraint is reported separately: {:?}",
            staged.media[0].warnings
        );
    }

    #[test]
    fn stage_apple_resources_byte_hash_matches_scan_and_source_order() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/a.png"),
            test_png_bytes(16, 16),
        )
        .unwrap();
        fs::write(export.path().join("Resources/b.mov"), b"second-bytes").unwrap();
        fs::write(export.path().join("Resources/c.wav"), b"third-bytes").unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Order",
            &format!(
                "{}{}{}",
                photo_card("../Resources/a.png"),
                video_card("../Resources/b.mov"),
                audio_card("../Resources/c.wav"),
            ),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(
            staged
                .media
                .iter()
                .map(|m| (m.source_stem.as_str(), m.sort_order))
                .collect::<Vec<_>>(),
            vec![("a", 0), ("b", 1), ("c", 2)]
        );
        for item in &staged.media {
            let expected = scan
                .resources
                .iter()
                .find(|r| r.stem == item.source_stem)
                .expect("resource")
                .sha256
                .clone();
            assert_eq!(item.sha256, expected);
            assert_eq!(sha256_file(&item.storage_path), expected);
        }
    }

    #[test]
    fn stage_apple_resources_sidecar_wins_over_exif_and_records_disagreement() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let jpeg = jpeg_with_exif_datetime("2023:06:15 14:30:00");
        fs::write(export.path().join("Resources/photo.jpg"), &jpeg).unwrap();
        // Sidecar Apple date far from EXIF: unix 1_700_000_000 → apple seconds.
        let apple_seconds =
            1_700_000_000.0 - crate::import_apple_journal::APPLE_REFERENCE_DATE_UNIX_SECONDS;
        fs::write(
            export.path().join("Resources/photo.json"),
            format!(r#"{{"date":{apple_seconds}}}"#),
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Dates",
            &photo_card("../Resources/photo.jpg"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(staged.media.len(), 1);
        assert_eq!(
            staged.media[0].capture_provenance,
            AppleCaptureDateProvenance::Sidecar
        );
        assert_eq!(staged.media[0].capture_unix, Some(1_700_000_000));
        assert!(
            staged.media[0]
                .warnings
                .iter()
                .any(|w| { w.kind == AppleStagingWarningKind::CaptureDateDisagreement }),
            "sidecar vs EXIF must be a warning: {:?}",
            staged.media[0].warnings
        );
    }

    #[test]
    fn stage_apple_resources_unsupported_decode_keeps_original() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let garbage = b"not-a-real-png-payload";
        fs::write(export.path().join("Resources/broken.png"), garbage).unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Broken",
            &photo_card("../Resources/broken.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(fs::read(&staged.media[0].storage_path).unwrap(), garbage);
        assert!(staged.media[0].thumbnail_path.is_none());
        assert!(
            staged.media[0]
                .warnings
                .iter()
                .any(|w| w.kind == AppleStagingWarningKind::UnsupportedDecode),
            "decode failure is a warning: {:?}",
            staged.media[0].warnings
        );
    }

    #[test]
    fn stage_apple_resources_shared_file_gets_entry_scoped_ids() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html", "2024-03-02.html"]);
        fs::write(
            export.path().join("Resources/shared.png"),
            test_png_bytes(12, 12),
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "First",
            &photo_card("../Resources/shared.png"),
        );
        write_apple_entry(
            export.path(),
            "2024-03-02.html",
            "Second",
            &photo_card("../Resources/shared.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(staged.media.len(), 2);
        assert_ne!(staged.media[0].media_id, staged.media[1].media_id);
        assert_ne!(staged.media[0].storage_path, staged.media[1].storage_path);
        assert_eq!(staged.media[0].sha256, staged.media[1].sha256);
        assert_ne!(
            staged.media[0].entry_relative_path,
            staged.media[1].entry_relative_path
        );
    }

    #[test]
    fn stage_apple_resources_orphans_are_retained_not_assigned() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/used.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        fs::write(export.path().join("Resources/orphan.bin"), b"left-behind").unwrap();
        fs::write(export.path().join("Resources/.DS_Store"), b"system").unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Used",
            &photo_card("../Resources/used.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        assert!(
            scan.unreferenced_resources
                .iter()
                .all(|r| r.stem != ".DS_Store"),
            "scanner must exclude filesystem metadata"
        );
        assert_eq!(scan.unreferenced_resources.len(), 1);
        assert_eq!(scan.unreferenced_resources[0].stem, "orphan");
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("unreferenced binaries must not block staging");
        assert_eq!(staged.media.len(), 1, "only referenced media is staged");
        assert_eq!(staged.media[0].source_stem, "used");
        assert!(
            export.path().join("Resources/orphan.bin").is_file(),
            "unreferenced binary stays in the source archive"
        );
        assert!(
            !staged.media.iter().any(|item| item.source_stem == "orphan"),
            "orphan must not be assigned to an entry"
        );
    }

    #[test]
    fn stage_apple_resources_disk_failure_cleans_owned_files() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/first.png"),
            test_png_bytes(10, 10),
        )
        .unwrap();
        fs::write(
            export.path().join("Resources/second.png"),
            test_png_bytes(11, 11),
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Two",
            &format!(
                "{}{}",
                photo_card("../Resources/first.png"),
                photo_card("../Resources/second.png"),
            ),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        fs::remove_file(export.path().join("Resources/second.png")).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let err = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect_err("missing source after scan must fail");
        assert!(
            matches!(err, AppleStagingError::Io { .. }),
            "disk/source failure: {err}"
        );
        let leftover: Vec<_> = walkdir_files(media_root.path());
        assert!(
            leftover.is_empty(),
            "owned staged files must be cleaned up: {leftover:?}"
        );
    }

    #[test]
    fn stage_apple_resources_originals_survive_source_folder_removal() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let png = test_png_bytes(20, 14);
        fs::write(export.path().join("Resources/keep.png"), &png).unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Keep",
            &photo_card("../Resources/keep.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let expected = scan.resources[0].sha256.clone();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        drop(export);
        assert_eq!(fs::read(&staged.media[0].storage_path).unwrap(), png);
        assert_eq!(sha256_file(&staged.media[0].storage_path), expected);
    }

    #[test]
    fn stage_apple_resources_keeps_map_snapshot_and_does_not_pair_a_movie() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/map.png"),
            test_png_bytes(18, 18),
        )
        .unwrap();
        fs::write(
            export.path().join("Resources/map.json"),
            r#"{"date":1,"placeName":"Park","visits":[{"placeName":"Park","latitude":10.0,"longitude":106.0,"city":"Saigon"}]}"#,
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Map",
            &map_card("../Resources/map.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect("stage");
        assert_eq!(staged.media.len(), 1);
        assert_eq!(staged.media[0].source_stem, "map");
        assert_eq!(staged.media[0].mime, "image/png");
        assert_eq!(
            staged.media[0].insertion_mode,
            AppleStagedInsertionMode::Attached
        );
        assert!(
            !media_root.path().read_dir().unwrap().any(|e| e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "mov" || ext == "mp4")),
            "must not invent a companion movie"
        );
    }

    fn walkdir_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    out.extend(walkdir_files(&path));
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    fn default_journal_id(state: &AppState) -> String {
        let conn = state.lock().unwrap();
        db::list_journals(&conn, None).unwrap()[0].id.clone()
    }

    fn write_minimal_apple_export(root: &Path, title: &str) {
        write_apple_index(root, &["2024-03-01.html"]);
        fs::write(root.join("Resources/photo.png"), test_png_bytes(16, 12)).unwrap();
        fs::write(
            root.join("Resources/photo.json"),
            r#"{"date":1,"placeName":"Park","visits":[{"placeName":"Park","latitude":10.5,"longitude":106.7,"city":"Saigon"}]}"#,
        )
        .unwrap();
        write_apple_entry(
            root,
            "2024-03-01.html",
            title,
            &format!(
                "{}{}",
                photo_card("../Resources/photo.png"),
                map_card("../Resources/photo.png"),
            ),
        );
    }

    #[test]
    fn apple_journal_import_requires_unlock() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Locked");
        let state = make_state();
        let ks = EncryptionKeyState::new();
        let err = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("locked") || err.contains("Encryption key"),
            "unlock gate must reject Apple import: {err}"
        );
    }

    #[test]
    fn apple_journal_import_rejects_replace_all() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Replace");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        seed_entry(&state, &ks, "keep me", "existing body", 1_700_000_000);

        let err = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::ReplaceAll,
            None,
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("replace"),
            "ReplaceAll must be rejected for Apple Journal: {err}"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "existing entry must survive rejected ReplaceAll"
        );
        assert_eq!(rows[0].title.as_deref(), Some("keep me"));
    }

    #[test]
    fn apple_journal_preflight_failure_leaves_existing_data() {
        let export = tempfile::tempdir().unwrap();
        fs::write(export.path().join("not-an-export.txt"), b"nope").unwrap();

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        seed_entry(&state, &ks, "keep me", "existing body", 1_700_000_000);
        let before = {
            let conn = state.lock().unwrap();
            (
                db::list_all_entries(&conn).unwrap().len(),
                db::count_media(&conn).unwrap(),
            )
        };

        let err = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("entries") || err.to_lowercase().contains("preflight"),
            "missing Entries must fail preflight: {err}"
        );

        let conn = state.lock().unwrap();
        assert_eq!(db::list_all_entries(&conn).unwrap().len(), before.0);
        assert_eq!(db::count_media(&conn).unwrap(), before.1);
        assert!(
            walkdir_files(media_root.path()).is_empty(),
            "failed preflight must not leave staged media"
        );
    }

    #[test]
    fn apple_journal_persist_failure_rolls_back_and_cleans_files() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Rollback");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        seed_entry(&state, &ks, "keep me", "existing body", 1_700_000_000);

        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("preflight/stage must succeed");
        assert!(
            prepared
                .owned_files
                .iter()
                .any(|p| p.exists() && !is_apple_import_manifest(p)),
            "staging must create media files before persist"
        );
        assert!(
            prepared.manifest_path.exists(),
            "staged manifest must be written for cleanup"
        );

        let persist_err = {
            let conn = state.lock().unwrap();
            persist_apple_journal_import(
                &conn,
                "missing-journal-id",
                &prepared,
                true,
                &mut Vec::new(),
            )
            .unwrap_err()
        };
        cleanup_apple_import_operation(&prepared);

        assert!(
            !persist_err.is_empty(),
            "persist into a missing journal must fail"
        );
        let remaining: Vec<_> = walkdir_files(media_root.path())
            .into_iter()
            .filter(|p| !is_apple_import_manifest(p))
            .collect();
        assert!(
            remaining.is_empty(),
            "this operation's staged files must be removed: {remaining:?}"
        );
        assert!(
            prepared.manifest_path.exists(),
            "manifest must be retained after interrupted/failed persist"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "rolled-back import must not add entries");
        assert_eq!(rows[0].title.as_deref(), Some("keep me"));
        assert_eq!(db::count_media(&conn).unwrap(), 0);
    }

    #[test]
    fn apple_journal_import_writes_entry_media_location_and_report() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Imported day");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        let summary = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            Some(journal_id),
        )
        .expect("apple import");
        assert_eq!(summary.imported, 1);
        assert_eq!(summary.skipped_duplicates, 0);
        let apple = summary.apple.expect("additive apple report");
        assert_eq!(apple.entries_imported, 1);
        assert!(apple.resources_imported >= 1);
        assert!(
            apple.resources_referenced >= apple.resources_imported,
            "referenced must cover imported"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("Imported day"));
        assert!(
            rows[0].entry_date_user_edited,
            "imported Apple date must be marked user-edited"
        );
        assert_eq!(rows[0].latitude, Some(10.5));
        assert_eq!(rows[0].longitude, Some(106.7));
        assert_eq!(rows[0].location_label.as_deref(), Some("Park"));
        assert_eq!(
            db::list_pending_entry_ids(&conn).unwrap(),
            vec![rows[0].id.clone()],
            "an Apple import must be queued for sync"
        );
        let media = db::get_media_for_entry(&conn, &rows[0].id).unwrap();
        assert!(!media.is_empty(), "staged originals must be persisted");
        assert!(media.iter().all(|m| m.upload_status == "pending"));
        assert!(
            media.iter().all(|m| m.insertion_mode == "attached"),
            "Apple Journal media must be attachments: {:?}",
            media.iter().map(|m| &m.insertion_mode).collect::<Vec<_>>()
        );
        let yjs = db::get_entry_content(&conn, &rows[0].id)
            .unwrap()
            .expect("imported entry must have a yjs_doc");
        let tags = yjs_node_tags(&yjs);
        assert!(
            !tags
                .iter()
                .any(|tag| matches!(tag.as_str(), "image" | "video" | "audio")),
            "found Apple Journal media must not become inline editor nodes: {tags:?}"
        );
    }

    #[test]
    fn apple_journal_second_identical_import_adds_zero_entries_and_zero_media() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Retry day");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        let first = import_apple(&state, &ks, export.path(), Some(journal_id.clone()));
        assert_eq!(first.imported, 1);
        assert_eq!(first.skipped_duplicates, 0);
        let first_media = {
            let conn = state.lock().unwrap();
            db::count_media(&conn).unwrap()
        };
        assert!(first_media >= 1, "first import must persist media");

        let second = import_apple(&state, &ks, export.path(), Some(journal_id));
        assert_eq!(second.imported, 0, "exact retry must not add entries");
        assert_eq!(
            second.skipped_duplicates, 1,
            "exact retry must count the committed entry as skipped"
        );
        let apple = second.apple.expect("apple report");
        assert_eq!(apple.entries_imported, 0);
        assert_eq!(apple.resources_imported, 0);

        let conn = state.lock().unwrap();
        assert_eq!(db::list_all_entries(&conn).unwrap().len(), 1);
        assert_eq!(
            db::count_media(&conn).unwrap(),
            first_media,
            "exact retry must not add extra media rows"
        );
    }

    #[test]
    fn apple_journal_distinct_photo_only_entries_stay_distinct() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01-a.html", "2024-03-01-b.html"]);
        fs::write(
            export.path().join("Resources/photo-a.png"),
            test_png_bytes(16, 12),
        )
        .unwrap();
        fs::write(
            export.path().join("Resources/photo-b.png"),
            test_png_bytes(20, 14),
        )
        .unwrap();
        write_apple_photo_only_entry(
            export.path(),
            "2024-03-01-a.html",
            "../Resources/photo-a.png",
        );
        write_apple_photo_only_entry(
            export.path(),
            "2024-03-01-b.html",
            "../Resources/photo-b.png",
        );

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());

        let summary = import_apple(&state, &ks, export.path(), None);
        assert_eq!(
            summary.imported, 2,
            "same-day empty-text photo entries must stay distinct"
        );
        assert_eq!(summary.skipped_duplicates, 0);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(db::count_media(&conn).unwrap(), 2);
        assert!(
            rows.iter().all(|row| {
                row.content_text.as_deref().unwrap_or("").trim().is_empty()
                    || db::get_media_for_entry(&conn, &row.id)
                        .unwrap()
                        .iter()
                        .any(|m| m.file_type.starts_with("image/"))
            }),
            "both rows must be photo-only (empty text and/or image media)"
        );
    }

    #[test]
    fn apple_journal_fingerprint_is_scoped_to_destination_journal() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Scoped");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_a = default_journal_id(&state);
        let journal_b = {
            let conn = state.lock().unwrap();
            db::create_journal(&conn, "Other journal", None).unwrap().id
        };

        let first = import_apple(&state, &ks, export.path(), Some(journal_a.clone()));
        assert_eq!(first.imported, 1);

        let second = import_apple(&state, &ks, export.path(), Some(journal_b.clone()));
        assert_eq!(
            second.imported, 1,
            "the same source must import into a different journal"
        );
        assert_eq!(second.skipped_duplicates, 0);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        let in_a = rows.iter().filter(|r| r.journal_id == journal_a).count();
        let in_b = rows.iter().filter(|r| r.journal_id == journal_b).count();
        assert_eq!(in_a, 1);
        assert_eq!(in_b, 1);
    }

    #[test]
    fn apple_journal_exact_retry_does_not_replace_edited_or_locked_entry() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Keep me");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        import_apple(&state, &ks, export.path(), Some(journal_id.clone()));
        let (entry_id, original_media) = {
            let conn = state.lock().unwrap();
            let row = db::list_all_entries(&conn).unwrap().remove(0);
            let media = db::count_media(&conn).unwrap();
            db::update_entry(
                &conn,
                &row.id,
                Some("Edited title"),
                Some("user edited body"),
                Some("user edited body"),
            )
            .unwrap();
            db::set_entry_locked(&conn, &row.id, true).unwrap();
            (row.id, media)
        };

        let retry = import_apple(&state, &ks, export.path(), Some(journal_id));
        assert_eq!(retry.imported, 0);
        assert_eq!(retry.skipped_duplicates, 1);

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "must not add a replacement row");
        assert_eq!(rows[0].id, entry_id);
        assert_eq!(rows[0].title.as_deref(), Some("Edited title"));
        assert_eq!(rows[0].content_text.as_deref(), Some("user edited body"));
        assert!(rows[0].is_locked, "lock must survive exact retry");
        assert_eq!(db::count_media(&conn).unwrap(), original_media);
    }

    #[test]
    fn apple_journal_changed_source_creates_reported_entry_without_replacing() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Original");

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        import_apple(&state, &ks, export.path(), Some(journal_id.clone()));
        let (original_id, original_title) = {
            let conn = state.lock().unwrap();
            let row = db::list_all_entries(&conn).unwrap().remove(0);
            db::update_entry(
                &conn,
                &row.id,
                Some("User rewrite"),
                Some("keep this local edit"),
                Some("keep this local edit"),
            )
            .unwrap();
            db::set_entry_locked(&conn, &row.id, true).unwrap();
            (row.id, row.title.clone())
        };
        assert_eq!(original_title.as_deref(), Some("Original"));

        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Changed source",
            &format!(
                "{}{}",
                photo_card("../Resources/photo.png"),
                map_card("../Resources/photo.png"),
            ),
        );

        let changed = import_apple(&state, &ks, export.path(), Some(journal_id));
        assert_eq!(
            changed.imported, 1,
            "changed source must create a new entry"
        );
        assert_eq!(changed.skipped_duplicates, 0);
        let apple = changed.apple.expect("apple report");
        assert_eq!(apple.entries_imported, 1);
        assert!(
            changed.warnings.iter().any(|w| w.kind == "source_changed"),
            "changed source must be reported: {:?}",
            changed.warnings
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        let original = rows.iter().find(|r| r.id == original_id).expect("original");
        assert_eq!(original.title.as_deref(), Some("User rewrite"));
        assert_eq!(
            original.content_text.as_deref(),
            Some("keep this local edit")
        );
        assert!(original.is_locked);
        assert!(
            rows.iter()
                .any(|r| r.id != original_id && r.title.as_deref() == Some("Changed source")),
            "new row must carry the changed source"
        );
    }

    #[test]
    fn apple_import_warning_kinds_serialize_as_snake_case() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-06-15.html"]);
        fs::write(
            export.path().join("Resources/still.heic"),
            b"ftypheic-synthetic-original",
        )
        .unwrap();
        fs::write(
            export.path().join("Entries/2024-06-15.html"),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title>
<style>
span.sPaint {{color: #c41e3a}}
</style>
</head>
<body>
<div class="pageHeader">Saturday, June 14, 2024</div>
<div class="assetGrid">{}</div>
<div class="title">Kinds</div>
<div class="bodyText"><span class="sPaint">painted</span></div>
</body></html>
"#,
                live_card("../Resources/still.heic")
            ),
        )
        .unwrap();

        let media_root = tempfile::tempdir().unwrap();
        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("prepare");
        let summary = ImportSummary {
            cancelled: false,
            sync_off: false,
            imported: 0,
            skipped_duplicates: 0,
            errors: Vec::new(),
            warnings: prepared.warnings.clone(),
            apple: Some(AppleImportReport {
                entries_imported: 0,
                entries_failed: 0,
                resources_referenced: prepared.resources_referenced,
                resources_imported: 0,
                resources_missing: prepared.resources_missing,
                resources_unsupported: prepared.resources_unsupported,
                resources_unreferenced: prepared.resources_unreferenced,
                entries_skipped_exact: 0,
                entries_source_changed: 0,
            }),
        };
        let json = serde_json::to_string(&summary).expect("serialize ImportSummary");
        for kind in ["no_thumbnail", "header_filename_conflict", "preserved_only"] {
            assert!(
                json.contains(&format!("\"kind\":\"{kind}\"")),
                "ImportSummary must emit snake_case {kind}: {json}"
            );
        }
        for forbidden in [
            "NoThumbnail",
            "HeaderFilenameConflict",
            "PreservedOnly",
            "UnsupportedDecode",
        ] {
            assert!(
                !json.contains(forbidden),
                "ImportSummary must not emit PascalCase {forbidden}: {json}"
            );
        }

        let mapped = [
            AppleStagingWarningKind::NoThumbnail.as_import_kind(),
            AppleStagingWarningKind::UnsupportedDecode.as_import_kind(),
            AppleStagingWarningKind::ExceedsVideoUploadLimit.as_import_kind(),
            crate::import_apple_journal::AppleDateWarningKind::HeaderFilenameConflict
                .as_import_kind(),
            crate::import_apple_journal::AppleConversionKind::PreservedOnly.as_import_kind(),
            "missing_resource",
            "source_changed",
        ];
        assert_eq!(
            mapped,
            [
                "no_thumbnail",
                "unsupported_decode",
                "exceeds_video_upload_limit",
                "header_filename_conflict",
                "preserved_only",
                "missing_resource",
                "source_changed",
            ]
        );
    }

    #[test]
    fn apple_import_reaper_deletes_safe_leftovers_and_skips_escapes() {
        let media_root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let safe = media_root.path().join("stale-owned.bin");
        fs::write(&safe, b"stale-inside").unwrap();
        let escaped = outside.path().join("secret.bin");
        fs::write(&escaped, b"must-survive").unwrap();
        let symlink_target = outside.path().join("target.bin");
        fs::write(&symlink_target, b"symlink-target").unwrap();
        let leaf_link = media_root.path().join("leaf-link.bin");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&symlink_target, &leaf_link).unwrap();

        let manifest = media_root
            .path()
            .join(".apple-import-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.manifest.json");
        let payload = AppleImportManifestFile {
            operation_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            files: vec![
                safe.to_string_lossy().into_owned(),
                escaped.to_string_lossy().into_owned(),
                leaf_link.to_string_lossy().into_owned(),
                media_root
                    .path()
                    .join("..")
                    .join(outside.path().file_name().unwrap())
                    .join("secret.bin")
                    .to_string_lossy()
                    .into_owned(),
            ],
        };
        fs::write(&manifest, serde_json::to_vec(&payload).unwrap()).unwrap();

        reap_stale_apple_import_manifests(&make_state(), media_root.path(), |_| true);

        assert!(
            !safe.exists(),
            "regular leftover inside media_root must be deleted"
        );
        assert!(
            escaped.exists(),
            "paths that escape media_root must not be deleted"
        );
        assert!(
            symlink_target.exists(),
            "symlink targets outside media_root must survive"
        );
        #[cfg(unix)]
        assert!(
            leaf_link.exists(),
            "leaf symlinks must not be followed or deleted"
        );
        assert!(!manifest.exists(), "stale manifest must be reaped");
    }

    #[test]
    fn apple_journal_successful_import_deletes_its_manifest() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Manifest cleanup");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        import_apple(&state, &ks, export.path(), Some(journal_id));

        let leftover_manifests: Vec<_> = walkdir_files(media_root.path())
            .into_iter()
            .filter(|p| is_apple_import_manifest(p))
            .collect();
        assert!(
            leftover_manifests.is_empty(),
            "successful import must delete its own manifest: {leftover_manifests:?}"
        );
    }

    #[test]
    fn apple_journal_import_reaps_prior_crash_leftovers() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "After crash");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        let stale = media_root.path().join("crash-leftover.bin");
        fs::write(&stale, b"from-crashed-import").unwrap();
        let stale_manifest = media_root
            .path()
            .join(".apple-import-11111111-1111-1111-1111-111111111111.manifest.json");
        fs::write(
            &stale_manifest,
            serde_json::to_vec(&AppleImportManifestFile {
                operation_id: "11111111-1111-1111-1111-111111111111".into(),
                files: vec![stale.to_string_lossy().into_owned()],
            })
            .unwrap(),
        )
        .unwrap();

        import_apple(&state, &ks, export.path(), Some(journal_id));

        assert!(
            !stale.exists(),
            "import-time reaper must delete leftover staged files listed in a stale manifest"
        );
        assert!(
            !stale_manifest.exists(),
            "import-time reaper must delete the stale manifest"
        );
    }

    /// Data-loss regression: a manifest left behind after a committed persist
    /// (crash between commit and manifest removal) lists files that are now
    /// live `media` originals. Neither reaper may delete them.
    #[test]
    fn apple_reaper_keeps_files_referenced_by_committed_media() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Committed");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("stage");
        {
            let conn = state.lock().unwrap();
            persist_apple_journal_import(&conn, &journal_id, &prepared, true, &mut Vec::new())
                .expect("persist");
        }
        let committed: Vec<PathBuf> = prepared.owned_files.clone();
        assert!(!committed.is_empty() && committed.iter().all(|p| p.exists()));

        // Simulate the crash window: the manifest comes back after commit,
        // alongside one genuinely unreferenced staged leftover.
        let leave_manifest = |name: &str| -> (PathBuf, PathBuf) {
            let leftover = media_root.path().join(name);
            fs::write(&leftover, b"unreferenced").unwrap();
            let mut files = committed.clone();
            files.push(leftover.clone());
            (
                write_apple_import_manifest(media_root.path(), &files).unwrap(),
                leftover,
            )
        };

        // Fail safe: the DB check cannot run (no `media` table) -> nothing is
        // deleted and the manifest is kept for a later retry.
        let (manifest, leftover) = leave_manifest("leftover-db-error.bin");
        reap_stale_apple_import_manifests(
            &AppState::new(Connection::open_in_memory().unwrap()),
            media_root.path(),
            |_| true,
        );
        assert!(committed.iter().all(|p| p.exists()));
        assert!(leftover.exists(), "a failed DB check must not delete files");
        assert!(
            manifest.exists(),
            "a failed DB check must keep the manifest"
        );
        fs::remove_file(&manifest).unwrap();
        fs::remove_file(&leftover).unwrap();

        // Unlock reaper. It skips while any import holds the process-wide
        // gate (parallel tests do), so retry until it actually ran.
        let (manifest, leftover) = leave_manifest("leftover-unlock.bin");
        for _ in 0..500 {
            reap_stale_apple_import_manifests_on_unlock(&state, media_root.path(), |_| true);
            if !manifest.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            committed.iter().all(|p| p.exists()),
            "unlock reaper must keep files referenced by committed media"
        );
        assert!(
            !leftover.exists(),
            "unlock reaper must delete unreferenced leftovers"
        );
        assert!(
            !manifest.exists(),
            "fully resolved manifest must be removed"
        );

        // Import-time reaper (a distinct export, so it is not an exact retry).
        let (manifest, leftover) = leave_manifest("leftover-import.bin");
        let second = tempfile::tempdir().unwrap();
        write_minimal_apple_export(second.path(), "Second import");
        import_apple(&state, &ks, second.path(), Some(journal_id));
        assert!(
            committed.iter().all(|p| p.exists()),
            "import-time reaper must keep files referenced by committed media"
        );
        assert!(
            !leftover.exists(),
            "import-time reaper must delete unreferenced leftovers"
        );
        assert!(
            !manifest.exists(),
            "fully resolved manifest must be removed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stage_apple_resources_rejects_post_scan_leaf_symlink_to_outside() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let photo = export.path().join("Resources/photo.png");
        fs::write(&photo, test_png_bytes(8, 8)).unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Swap",
            &photo_card("../Resources/photo.png"),
        );
        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();

        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.png");
        let secret_bytes = test_png_bytes(64, 64);
        fs::write(&secret, &secret_bytes).unwrap();
        fs::remove_file(&photo).unwrap();
        std::os::unix::fs::symlink(&secret, &photo).unwrap();

        let media_root = tempfile::tempdir().unwrap();
        let err = stage_apple_resources(&scan, media_root.path(), AppleStagingLimits::default())
            .expect_err("post-scan leaf symlink to an outside regular file must fail closed");
        let message = err.to_string();
        let lower = message.to_lowercase();
        assert!(
            lower.contains("symlink") || lower.contains("escape") || lower.contains("leaf"),
            "staging error must mention the symlink/escape: {message}"
        );
        let staged = walkdir_files(media_root.path());
        assert!(
            staged.is_empty(),
            "must not copy the outside target into media_root: {staged:?}"
        );
        assert_eq!(
            fs::read(&secret).unwrap(),
            secret_bytes,
            "outside target must be left untouched"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn persist_apple_journal_import_holds_and_queues_staged_videos() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_clip.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_clip.html",
            "Clip",
            &format!(
                "{}{}",
                photo_card("Resources/still.png"),
                video_card("Resources/clip.mov")
            ),
        );
        fs::write(
            export.path().join("Resources/still.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        fs::write(export.path().join("Resources/clip.mov"), b"synthetic-mov").unwrap();

        let state = make_state();
        let media_root = tempfile::tempdir().unwrap();
        let journal_id = default_journal_id(&state);
        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("staging");
        let video_media_id = prepared.entries[0]
            .media
            .iter()
            .find(|m| m.mime.starts_with("video/"))
            .expect("staged video")
            .media_id
            .clone();

        let mut jobs = Vec::new();
        let conn = state.lock().unwrap();
        persist_apple_journal_import(&conn, &journal_id, &prepared, true, &mut jobs)
            .expect("persist");

        // Default video-compression setting is unset → Standard preset, so the
        // clip is enqueued exactly as `pick_video` enqueues a normal insert.
        assert_eq!(jobs.len(), 1, "only the video gets a compression job");
        assert_eq!(jobs[0].media_id, video_media_id);
        assert_eq!(
            db::queries::list_media_ids_awaiting_compression(&conn).unwrap(),
            vec![video_media_id],
            "the original must be held out of cloud upload until the swap"
        );
    }

    #[test]
    fn apple_staging_limits_from_settings_reads_the_configured_compression_mode() {
        let state = make_state();
        {
            let conn = state.lock().unwrap();
            db::set_setting(&conn, "media_compression_mode", "aggressive").unwrap();
        }
        assert_eq!(
            apple_staging_limits_from_settings(&state).compression,
            crate::utils::image_compression::CompressionMode::Aggressive,
            "the only wiring between the settings table and the real Apple import flow"
        );
    }

    #[test]
    fn persist_apple_journal_import_names_the_row_after_the_recompressed_file() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_big.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_big.html",
            "Big",
            &photo_card("Resources/big.png"),
        );
        fs::write(
            export.path().join("Resources/big.png"),
            test_png_bytes(3000, 1200),
        )
        .unwrap();

        let state = make_state();
        let media_root = tempfile::tempdir().unwrap();
        let journal_id = default_journal_id(&state);
        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits {
                compression: crate::utils::image_compression::CompressionMode::Aggressive,
                ..Default::default()
            },
        )
        .expect("staging");
        let media_id = prepared.entries[0].media[0].media_id.clone();

        let conn = state.lock().unwrap();
        persist_apple_journal_import(&conn, &journal_id, &prepared, true, &mut Vec::new())
            .expect("persist");

        // Export derives the zip member extension from `file_name`, so a stale
        // `.png` here would round-trip JPEG bytes under a PNG name.
        let row = db::get_media(&conn, &media_id).unwrap().unwrap();
        assert_eq!(row.file_name, "big.jpg");
        assert_eq!(row.file_type, "image/jpeg");
        assert!(row.storage_path.ends_with(".jpg"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn persist_apple_journal_import_rolls_back_the_video_hold_on_failure() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_clip.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_clip.html",
            "Clip",
            &video_card("Resources/clip.mov"),
        );
        fs::write(export.path().join("Resources/clip.mov"), b"synthetic-mov").unwrap();

        let state = make_state();
        let media_root = tempfile::tempdir().unwrap();
        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("staging");

        let mut jobs = Vec::new();
        let conn = state.lock().unwrap();
        persist_apple_journal_import(&conn, "missing-journal-id", &prepared, true, &mut jobs)
            .expect_err("persist into a missing journal must fail");

        // `awaiting_compression` is set inside the transaction, so a rollback
        // must take the hold with it — otherwise nothing would ever upload.
        assert!(
            db::queries::list_media_ids_awaiting_compression(&conn)
                .unwrap()
                .is_empty(),
            "a rolled-back import must leave no upload hold behind"
        );
    }

    #[test]
    fn persist_apple_journal_import_leaves_videos_unheld_when_compression_is_off() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_clip.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_clip.html",
            "Clip",
            &video_card("Resources/clip.mov"),
        );
        fs::write(export.path().join("Resources/clip.mov"), b"synthetic-mov").unwrap();

        let state = make_state();
        let media_root = tempfile::tempdir().unwrap();
        let journal_id = default_journal_id(&state);
        {
            let conn = state.lock().unwrap();
            db::set_setting(&conn, "video_compression_mode", "off").unwrap();
        }
        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("staging");

        let mut jobs = Vec::new();
        let conn = state.lock().unwrap();
        persist_apple_journal_import(&conn, &journal_id, &prepared, true, &mut jobs)
            .expect("persist");

        assert!(jobs.is_empty(), "compression off must enqueue nothing");
        assert!(
            db::queries::list_media_ids_awaiting_compression(&conn)
                .unwrap()
                .is_empty(),
            "a video must never be held out of cloud upload with no worker coming for it"
        );
    }

    #[test]
    fn stage_apple_resources_cleans_recompressed_files_on_a_later_disk_failure() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_two.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_two.html",
            "Two",
            &format!(
                "{}{}",
                photo_card("Resources/big.png"),
                photo_card("Resources/second.png")
            ),
        );
        fs::write(
            export.path().join("Resources/big.png"),
            test_png_bytes(3000, 1200),
        )
        .unwrap();
        let second = export.path().join("Resources/second.png");
        fs::write(&second, test_png_bytes(16, 16)).unwrap();

        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        // Make the SECOND resource unreadable after the scan so staging fails
        // only once the first has already been recompressed to a new `.jpg`.
        fs::remove_file(&second).unwrap();

        let media_root = tempfile::tempdir().unwrap();
        stage_apple_resources(
            &scan,
            media_root.path(),
            AppleStagingLimits {
                compression: crate::utils::image_compression::CompressionMode::Aggressive,
                ..Default::default()
            },
        )
        .expect_err("a missing source must fail the staging attempt");

        let leftovers = walkdir_files(media_root.path());
        assert!(
            leftovers.is_empty(),
            "cleanup must follow the recompressed path, not the deleted pre-compression one: {leftovers:?}"
        );
    }

    #[test]
    fn stage_apple_resources_skips_the_upload_warning_when_compression_fits_the_cap() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01_big.html"]);
        write_apple_entry(
            export.path(),
            "2024-03-01_big.html",
            "Big",
            &photo_card("Resources/big.png"),
        );
        let source = noisy_png_bytes(3000, 1200);
        fs::write(export.path().join("Resources/big.png"), &source).unwrap();

        let scan = crate::import_apple_journal::scan_apple_journal_folder(export.path()).unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let probe = stage_apple_resources(
            &scan,
            media_root.path(),
            AppleStagingLimits {
                compression: crate::utils::image_compression::CompressionMode::Aggressive,
                ..Default::default()
            },
        )
        .expect("probe staging");
        let compressed_len = probe.media[0].byte_len;
        assert!(
            compressed_len < source.len() as u64,
            "this fixture must actually shrink for the cap to sit between the two sizes"
        );

        // Cap between the compressed and the original size: the check must read
        // the POST-compression `byte_len`, so no warning may fire.
        let cap = (compressed_len + source.len() as u64) / 2;
        let media_root = tempfile::tempdir().unwrap();
        let staged = stage_apple_resources(
            &scan,
            media_root.path(),
            AppleStagingLimits {
                photo_upload_bytes: Some(cap as i64),
                compression: crate::utils::image_compression::CompressionMode::Aggressive,
                ..Default::default()
            },
        )
        .expect("staging must succeed");
        assert!(!staged.media[0].exceeds_photo_upload_limit);
        assert!(
            staged
                .warnings
                .iter()
                .all(|w| w.kind != AppleStagingWarningKind::ExceedsPhotoUploadLimit),
            "the cap is checked after compression, so a fitting photo must not warn"
        );
    }

    #[test]
    fn apple_journal_exact_retry_removes_second_staging_keeps_first_originals() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Retry leftovers");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        import_apple(&state, &ks, export.path(), Some(journal_id.clone()));
        let first_files: Vec<_> = walkdir_files(media_root.path())
            .into_iter()
            .filter(|p| !is_apple_import_manifest(p))
            .collect();
        assert!(
            !first_files.is_empty(),
            "first import must persist original media"
        );
        for path in &first_files {
            assert!(
                path.exists(),
                "first-import original missing: {}",
                path.display()
            );
        }

        let prepared = prepare_apple_journal_import(
            export.path(),
            media_root.path(),
            AppleStagingLimits::default(),
        )
        .expect("second staging");
        let second_files = prepared.owned_files.clone();
        assert!(
            !second_files.is_empty(),
            "exact retry must stage files before persist skips them"
        );
        for path in &second_files {
            assert!(
                path.exists(),
                "second staging file missing before persist: {}",
                path.display()
            );
            assert!(
                !first_files.contains(path),
                "second staging must not reuse first-import paths: {}",
                path.display()
            );
        }

        {
            let conn = state.lock().unwrap();
            persist_apple_journal_import(&conn, &journal_id, &prepared, true, &mut Vec::new())
                .expect("persist retry");
        }

        for path in &second_files {
            assert!(
                !path.exists(),
                "second staging leftovers must be deleted after exact-retry commit: {}",
                path.display()
            );
        }
        for path in &first_files {
            assert!(
                path.exists(),
                "first import originals must survive exact retry: {}",
                path.display()
            );
        }
    }

    #[test]
    fn apple_journal_shared_file_persist_scopes_media_to_each_entry() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html", "2024-03-02.html"]);
        fs::write(
            export.path().join("Resources/shared.png"),
            test_png_bytes(12, 12),
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "First",
            &photo_card("../Resources/shared.png"),
        );
        write_apple_entry(
            export.path(),
            "2024-03-02.html",
            "Second",
            &photo_card("../Resources/shared.png"),
        );

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let journal_id = default_journal_id(&state);

        let summary = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            Some(journal_id),
        )
        .expect("shared-file persist");
        assert_eq!(summary.imported, 2);

        let conn = state.lock().unwrap();
        let mut rows = db::list_all_entries(&conn).unwrap();
        rows.sort_by(|a, b| a.title.cmp(&b.title));
        assert_eq!(rows.len(), 2);
        let first = rows
            .iter()
            .find(|r| r.title.as_deref() == Some("First"))
            .unwrap();
        let second = rows
            .iter()
            .find(|r| r.title.as_deref() == Some("Second"))
            .unwrap();

        let media_first = db::get_media_for_entry(&conn, &first.id).unwrap();
        let media_second = db::get_media_for_entry(&conn, &second.id).unwrap();
        assert_eq!(media_first.len(), 1);
        assert_eq!(media_second.len(), 1);
        assert_eq!(media_first[0].entry_id, first.id);
        assert_eq!(media_second[0].entry_id, second.id);
        assert_ne!(
            media_first[0].id, media_second[0].id,
            "shared source must still mint per-entry media ids"
        );

        let yjs_first = db::get_entry_content(&conn, &first.id)
            .unwrap()
            .expect("first yjs");
        let yjs_second = db::get_entry_content(&conn, &second.id)
            .unwrap()
            .expect("second yjs");
        let first_id = media_first[0].id.as_bytes();
        let second_id = media_second[0].id.as_bytes();
        assert!(
            yjs_contains_bytes(&yjs_first, first_id),
            "first Yjs id map must reference only that entry's media id"
        );
        assert!(
            !yjs_contains_bytes(&yjs_first, second_id),
            "first Yjs must not contain the other entry's media id"
        );
        assert!(
            yjs_contains_bytes(&yjs_second, second_id),
            "second Yjs id map must reference only that entry's media id"
        );
        assert!(
            !yjs_contains_bytes(&yjs_second, first_id),
            "second Yjs must not contain the other entry's media id"
        );
    }

    fn yjs_contains_bytes(doc: &[u8], needle: &[u8]) -> bool {
        doc.windows(needle.len()).any(|window| window == needle)
    }

    fn import_apple(
        state: &AppState,
        ks: &EncryptionKeyState,
        src: &Path,
        journal_id: Option<String>,
    ) -> ImportSummary {
        import_data_inner(
            None,
            state,
            ks,
            src.to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            journal_id,
        )
        .expect("apple import")
    }

    #[test]
    fn preview_apple_journal_import_requires_unlock() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Locked preview");
        let state = make_state();
        let ks = EncryptionKeyState::new();
        let err = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("locked") || err.contains("Encryption key"),
            "unlock gate must reject Apple preview: {err}"
        );
    }

    #[test]
    fn preview_apple_journal_import_does_not_write_media_or_entries() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Preview only");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());

        let preview = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            Some(AppleJournalImportOptions {
                conversion_timezone: Some("Europe/Berlin".into()),
                expected_source_hash: None,
            }),
        )
        .expect("preview");

        assert_eq!(preview.entries, 1);
        assert!(preview.resources_referenced >= 1);
        assert!(preview.clock_is_synthetic);
        assert_eq!(preview.date_policy, "html_visible");
        assert_eq!(preview.date_precision, "date_only");
        assert_eq!(preview.conversion_timezone, "Europe/Berlin");
        assert!(!preview.source_hash.is_empty());

        assert!(
            walkdir_files(media_root.path()).is_empty(),
            "preview must not stage into the live media dir: {:?}",
            walkdir_files(media_root.path())
        );
        let conn = state.lock().unwrap();
        assert!(
            db::list_all_entries(&conn).unwrap().is_empty(),
            "preview must not insert entries"
        );
    }

    #[test]
    fn preview_apple_journal_import_hash_changes_when_source_changes() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Hash");
        let state = make_state();
        let ks = make_key_state();

        let first = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("first preview");
        fs::write(
            export.path().join("Resources/photo.png"),
            test_png_bytes(20, 18),
        )
        .unwrap();
        let second = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("second preview");
        assert_ne!(
            first.source_hash, second.source_hash,
            "changed resource bytes must invalidate the preview hash"
        );
    }

    #[test]
    fn import_rejects_stale_preview_hash_without_mutation() {
        let export = tempfile::tempdir().unwrap();
        write_minimal_apple_export(export.path(), "Stale hash");
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());

        let preview = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("preview");
        fs::write(
            export.path().join("Resources/photo.png"),
            test_png_bytes(24, 20),
        )
        .unwrap();

        let err = import_data_inner_with_options(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            Some(default_journal_id(&state)),
            Some(AppleJournalImportOptions {
                conversion_timezone: None,
                expected_source_hash: Some(preview.source_hash),
            }),
        )
        .unwrap_err();
        assert!(
            err.contains("source changed"),
            "stale preview hash must reject import: {err}"
        );

        let conn = state.lock().unwrap();
        assert!(
            db::list_all_entries(&conn).unwrap().is_empty(),
            "stale-hash reject must not insert entries"
        );
        drop(conn);
        assert!(
            walkdir_files(media_root.path()).is_empty(),
            "stale-hash reject must not leave staged media: {:?}",
            walkdir_files(media_root.path())
        );
    }

    #[test]
    fn preview_apple_journal_import_reports_heic_and_missing() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-06-15.html"]);
        fs::write(
            export.path().join("Resources/still.heic"),
            b"ftypheic-synthetic-original",
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-06-15.html",
            "HEIC preview",
            &format!(
                "{}{}",
                live_card("../Resources/still.heic"),
                photo_card("../Resources/missing.png")
            ),
        );
        let state = make_state();
        let ks = make_key_state();
        let preview = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("preview");
        assert_eq!(preview.resources_missing, 1);
        let kinds: Vec<&str> = preview.warnings.iter().map(|w| w.kind.as_str()).collect();
        assert!(
            kinds.contains(&"unsupported_decode"),
            "HEIC must be flagged: {kinds:?}"
        );
        assert!(
            kinds.contains(&"missing_resource"),
            "missing ref must be flagged: {kinds:?}"
        );
    }

    #[test]
    fn preview_apple_journal_import_emits_yjs_conversion_kinds_without_writes() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-06-15.html"]);
        fs::write(
            export.path().join("Resources/still.heic"),
            b"ftypheic-synthetic-original",
        )
        .unwrap();
        fs::write(
            export.path().join("Resources/drawing.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        fs::write(
            export.path().join("Entries/2024-06-15.html"),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title>
<style>
span.sPaint {{color: #c41e3a}}
</style>
</head>
<body>
<div class="pageHeader">Saturday, June 14, 2024</div>
<div class="assetGrid">{}{}{}</div>
<div class="title">Kinds</div>
<div class="bodyText"><span class="sPaint">painted</span></div>
</body></html>
"#,
                live_card("../Resources/still.heic"),
                format!(
                    r#"<div class="gridItem assetType_drawing "><img class="asset_image" src="../Resources/drawing.png"></div>"#
                ),
                r#"<div class="gridItem assetType_reflection "><span>synthetic card</span></div>"#,
            ),
        )
        .unwrap();

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());

        let preview = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("preview");

        let kinds: Vec<&str> = preview.warnings.iter().map(|w| w.kind.as_str()).collect();
        let features: Vec<Option<&str>> = preview
            .warnings
            .iter()
            .map(|w| w.feature.as_deref())
            .collect();
        assert!(
            kinds.contains(&"preserved_only"),
            "preview must emit font-color preserved_only: {kinds:?}"
        );
        assert!(
            features.contains(&Some("font-color")),
            "preview must pass structured font-color feature: {features:?}"
        );
        assert!(
            features.contains(&Some("asset-type:livephoto")),
            "preview must pass structured Live Photo feature: {features:?}"
        );
        assert!(
            features.contains(&Some("asset-type:drawing")),
            "preview must pass structured drawing feature: {features:?}"
        );
        assert!(
            features
                .iter()
                .any(|f| f.is_some_and(|v| v.starts_with("unknown-card:"))),
            "preview must pass structured unknown-card feature: {features:?}"
        );
        assert!(
            walkdir_files(media_root.path()).is_empty(),
            "conversion preview must not stage media: {:?}",
            walkdir_files(media_root.path())
        );
        let conn = state.lock().unwrap();
        assert!(
            db::list_all_entries(&conn).unwrap().is_empty(),
            "conversion preview must not insert entries"
        );
    }

    #[test]
    fn write_apple_journal_import_report_refuses_dest_inside_source() {
        let source = tempfile::tempdir().unwrap();
        let dest = source.path().join("report.txt");
        let err = write_apple_journal_import_report_inner(
            &source.path().to_string_lossy(),
            &dest.to_string_lossy(),
            b"report",
            None,
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("source"),
            "dest inside source must be refused: {err}"
        );
        assert!(!dest.exists(), "refused dest must not be written");
    }

    #[test]
    fn write_apple_journal_import_report_refuses_dest_inside_media_root() {
        let source = tempfile::tempdir().unwrap();
        let media = tempfile::tempdir().unwrap();
        let dest = media.path().join("report.txt");
        let err = write_apple_journal_import_report_inner(
            &source.path().to_string_lossy(),
            &dest.to_string_lossy(),
            b"report",
            Some(media.path()),
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("media"),
            "dest inside media root must be refused: {err}"
        );
        assert!(!dest.exists(), "refused dest must not be written");
    }

    #[cfg(unix)]
    #[test]
    fn write_apple_journal_import_report_refuses_dest_under_source_symlink_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("export");
        fs::create_dir_all(&source).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&source, &alias).unwrap();
        let dest = alias.join("nested").join("report.txt");
        let err = write_apple_journal_import_report_inner(
            &source.to_string_lossy(),
            &dest.to_string_lossy(),
            b"report",
            None,
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("source"),
            "dest under a symlink into source must be refused: {err}"
        );
        assert!(!dest.exists(), "refused dest must not be written");
        assert!(
            !source.join("nested").join("report.txt").exists(),
            "write must not follow the alias into the source folder"
        );
    }

    #[test]
    fn write_apple_journal_import_report_writes_outside_forbidden_roots() {
        let source = tempfile::tempdir().unwrap();
        let media = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let dest = dest_dir.path().join("report.txt");
        write_apple_journal_import_report_inner(
            &source.path().to_string_lossy(),
            &dest.to_string_lossy(),
            b"honest report",
            Some(media.path()),
        )
        .expect("write outside source and media root");
        assert_eq!(fs::read(&dest).unwrap(), b"honest report");
    }

    fn write_apple_photo_only_entry(root: &Path, file_name: &str, photo_src: &str) {
        fs::write(
            root.join("Entries").join(file_name),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title></head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="assetGrid">{}</div>
<div class="title"></div>
<div class="bodyText"></div>
</body></html>
"#,
                photo_card(photo_src)
            ),
        )
        .unwrap();
    }

    const INTEROP_VISIBLE: &str = "visiblealpha";
    const INTEROP_HIDDEN: &str = "hiddenscript";

    fn write_interop_apple_export(root: &Path, title: &str) -> Vec<u8> {
        write_apple_index(root, &["2024-03-01.html"]);
        let png = test_png_bytes(16, 12);
        fs::write(root.join("Resources/photo.png"), &png).unwrap();
        fs::write(
            root.join("Resources/photo.json"),
            r#"{"date":1,"placeName":"Park","visits":[{"placeName":"Park","latitude":10.5,"longitude":106.7,"city":"Saigon"}]}"#,
        )
        .unwrap();
        fs::write(
            root.join("Entries/2024-03-01.html"),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title>
<script>{INTEROP_HIDDEN}()</script>
</head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="assetGrid">{}{}</div>
<div class="title">{title}</div>
<div class="bodyText"><p>{INTEROP_VISIBLE} body</p></div>
</body></html>
"#,
                photo_card("../Resources/photo.png"),
                map_card("../Resources/photo.png"),
            ),
        )
        .unwrap();
        png
    }

    fn decode_yjs(bytes: &[u8]) -> yrs::Doc {
        use yrs::updates::decoder::Decode;
        use yrs::{Doc, Transact, Update};
        let update = Update::decode_v1(bytes).expect("decode yjs");
        let doc = Doc::new();
        {
            let mut txn = doc.transact_mut();
            txn.apply_update(update).expect("apply yjs");
        }
        doc
    }

    fn encode_yjs(doc: &yrs::Doc) -> Vec<u8> {
        use yrs::{ReadTxn, StateVector, Transact};
        doc.transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    fn apple_map_json(bytes: &[u8]) -> yrs::Any {
        use yrs::types::ToJson;
        use yrs::Transact;
        let doc = decode_yjs(bytes);
        let map = doc.get_or_insert_map(crate::import_apple_journal_yjs::APPLE_JOURNAL_IMPORT_ROOT);
        let txn = doc.transact();
        map.to_json(&txn)
    }

    fn any_map(value: &yrs::Any) -> &std::collections::HashMap<String, yrs::Any> {
        match value {
            yrs::Any::Map(map) => map,
            other => panic!("expected map, got {other:?}"),
        }
    }

    fn any_str(value: &yrs::Any) -> &str {
        match value {
            yrs::Any::String(s) => s,
            other => panic!("expected string, got {other:?}"),
        }
    }

    fn any_array(value: &yrs::Any) -> &[yrs::Any] {
        match value {
            yrs::Any::Array(items) => items,
            other => panic!("expected array, got {other:?}"),
        }
    }

    fn default_fragment_text(bytes: &[u8]) -> String {
        use yrs::{GetString, Transact};
        let doc = decode_yjs(bytes);
        let fragment = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();
        fragment.get_string(&txn)
    }

    fn append_paragraph(doc: &yrs::Doc, text: &str) {
        use yrs::{Transact, XmlElementPrelim, XmlFragment, XmlTextPrelim};
        let fragment = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        let paragraph = fragment.push_back(&mut txn, XmlElementPrelim::new("paragraph", []));
        paragraph.push_back(&mut txn, XmlTextPrelim::new(text));
    }

    fn imported_apple_row(state: &AppState) -> db::Entry {
        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "expected one imported apple entry");
        rows.into_iter().next().unwrap()
    }

    fn import_interop_apple(
        title: &str,
    ) -> (
        AppState,
        EncryptionKeyState,
        tempfile::TempDir,
        Vec<u8>,
        db::Entry,
    ) {
        let export = tempfile::tempdir().unwrap();
        let png = write_interop_apple_export(export.path(), title);
        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let summary = import_apple(&state, &ks, export.path(), None);
        assert_eq!(summary.imported, 1, "interop apple import");
        let row = imported_apple_row(&state);
        (state, ks, media_root, png, row)
    }

    #[test]
    fn apple_journal_raw_html_is_not_searchable_and_location_feeds_map() {
        let (state, _ks, _media, _png, row) = import_interop_apple("Interop search");
        assert_eq!(row.latitude, Some(10.5));
        assert_eq!(row.longitude, Some(106.7));
        assert_eq!(row.location_label.as_deref(), Some("Park"));
        assert!(
            row.content_text
                .as_deref()
                .is_some_and(|text| text.contains(INTEROP_VISIBLE)),
            "visible body must feed content_text: {:?}",
            row.content_text
        );
        assert!(
            row.content_text
                .as_deref()
                .is_none_or(|text| !text.contains(INTEROP_HIDDEN) && !text.contains("<script")),
            "raw HTML must not become search content: {:?}",
            row.content_text
        );

        let conn = state.lock().unwrap();
        let hits = db::search_entries(&conn, INTEROP_VISIBLE, None).unwrap();
        assert_eq!(hits.len(), 1, "imported body must be searchable");
        assert_eq!(hits[0].id, row.id);
        let hidden = db::search_entries(&conn, INTEROP_HIDDEN, None).unwrap();
        assert!(
            hidden.is_empty(),
            "script provenance must not be visible to FTS: {hidden:?}"
        );
        let pins = db::list_entries_with_location(&conn).unwrap();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].id, row.id);
        assert_eq!(pins[0].latitude, 10.5);
        assert_eq!(pins[0].longitude, 106.7);
    }

    #[test]
    fn apple_journal_provenance_survives_editor_save_and_yjs_merge() {
        let (state, _ks, _media, _png, row) = import_interop_apple("Interop edit");
        let original = {
            let conn = state.lock().unwrap();
            db::get_entry_content(&conn, &row.id)
                .unwrap()
                .expect("imported yjs")
        };
        let original_html = any_str(
            any_map(&apple_map_json(&original))
                .get("rawHtml")
                .expect("rawHtml"),
        )
        .to_string();
        assert!(
            original_html.contains(INTEROP_HIDDEN),
            "imported provenance must keep raw script"
        );

        let edited_doc = decode_yjs(&original);
        append_paragraph(&edited_doc, "editor-save-token");
        let after_edit = encode_yjs(&edited_doc);
        {
            let conn = state.lock().unwrap();
            crate::ops::entries::save_entry_content_impl(
                &conn,
                &row.id,
                &after_edit,
                &format!("{} body\neditor-save-token", INTEROP_VISIBLE),
                "editor-save-token",
            )
            .expect("editor save");
        }
        let reopened = {
            let conn = state.lock().unwrap();
            db::get_entry_content(&conn, &row.id)
                .unwrap()
                .expect("reopened yjs")
        };
        assert_eq!(
            any_str(
                any_map(&apple_map_json(&reopened))
                    .get("rawHtml")
                    .expect("rawHtml after save")
            ),
            original_html,
            "save/reopen must keep appleJournalImport"
        );
        assert!(
            default_fragment_text(&reopened).contains("editor-save-token"),
            "editor save/reopen must keep the token in fragment default, not only rawHtml: {}",
            default_fragment_text(&reopened)
        );

        let merged = crate::sync::entry_sync::merge_yjs_full_state_updates(&original, &after_edit)
            .expect("yjs merge");
        let merged_root = apple_map_json(&merged);
        let merged_map = any_map(&merged_root);
        assert_eq!(
            any_str(merged_map.get("rawHtml").expect("merged rawHtml")),
            original_html
        );
        let resources = any_map(merged_map.get("resources").expect("resources"));
        assert!(
            resources.values().any(|value| match value {
                yrs::Any::Map(map) => map.get("mediaId").is_some(),
                _ => false,
            }),
            "merged resources must keep media links: {resources:?}"
        );
    }

    #[test]
    fn apple_journal_native_zip_roundtrip_preserves_yjs_and_media_bytes() {
        let (src, ks, src_media, png, row) = import_interop_apple("Interop backup");
        let original_yjs = {
            let conn = src.lock().unwrap();
            db::get_entry_content(&conn, &row.id)
                .unwrap()
                .expect("src yjs")
        };
        let original_html = any_str(
            any_map(&apple_map_json(&original_yjs))
                .get("rawHtml")
                .expect("rawHtml"),
        )
        .to_string();
        let original_media = {
            let conn = src.lock().unwrap();
            db::get_media_for_entry(&conn, &row.id).unwrap()
        };
        assert!(!original_media.is_empty(), "imported media");
        let source_hashes: Vec<String> = original_media
            .iter()
            .map(|m| sha256_file(Path::new(&m.storage_path)))
            .collect();
        assert!(
            source_hashes.iter().any(|hash| {
                let mut hasher = Sha256::new();
                hasher.update(&png);
                hex::encode(hasher.finalize()) == *hash
            }),
            "imported media must be the original PNG bytes"
        );

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("interop.memlore.zip");
        export_data_inner(
            None,
            &src,
            &ks,
            zip_path.to_string_lossy().to_string(),
            ExportFormat::MemloreJson,
            ExportScope::All,
            TEST_APP_VERSION,
        )
        .expect("native export");

        let dst = make_state();
        let dst_ks = make_key_state();
        let dst_media = tempfile::tempdir().unwrap();
        set_media_root(&dst, dst_media.path());
        let summary = import_data_inner(
            None,
            &dst,
            &dst_ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
        )
        .expect("native reimport");
        assert_eq!(summary.imported, 1);

        let restored = imported_apple_row(&dst);
        assert_eq!(restored.latitude, Some(10.5));
        assert_eq!(restored.longitude, Some(106.7));
        assert_eq!(restored.location_label.as_deref(), Some("Park"));
        let restored_yjs = {
            let conn = dst.lock().unwrap();
            db::get_entry_content(&conn, &restored.id)
                .unwrap()
                .expect("restored yjs")
        };
        assert_eq!(
            any_str(
                any_map(&apple_map_json(&restored_yjs))
                    .get("rawHtml")
                    .expect("restored rawHtml")
            ),
            original_html
        );
        assert!(
            default_fragment_text(&restored_yjs).contains(INTEROP_VISIBLE),
            "native zip must restore editor fragment default, not only the provenance map: {}",
            default_fragment_text(&restored_yjs)
        );
        let restored_media = {
            let conn = dst.lock().unwrap();
            db::get_media_for_entry(&conn, &restored.id).unwrap()
        };
        let restored_hashes: Vec<String> = restored_media
            .iter()
            .map(|m| sha256_file(Path::new(&m.storage_path)))
            .collect();
        assert_eq!(
            restored_hashes, source_hashes,
            "native zip must restore byte-identical media"
        );
        let _ = src_media;
    }

    #[test]
    fn apple_journal_recovery_backup_restores_provenance_and_media() {
        let (src, ks, _src_media, png, row) = import_interop_apple("Interop recovery");
        let original_yjs = {
            let conn = src.lock().unwrap();
            db::get_entry_content(&conn, &row.id)
                .unwrap()
                .expect("src yjs")
        };
        let original_html = any_str(
            any_map(&apple_map_json(&original_yjs))
                .get("rawHtml")
                .expect("rawHtml"),
        )
        .to_string();
        let source_hashes = {
            let conn = src.lock().unwrap();
            db::get_media_for_entry(&conn, &row.id)
                .unwrap()
                .into_iter()
                .map(|m| sha256_file(Path::new(&m.storage_path)))
                .collect::<Vec<_>>()
        };

        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("recovery.memlore.zip");
        let db_key = ks.with_db_key(|k| Ok(*k)).unwrap();
        {
            let conn = src.lock().unwrap();
            write_complete_memlore_backup(
                &conn,
                &zip_path,
                &std::collections::HashMap::new(),
                Some(&db_key),
                TEST_APP_VERSION,
            )
            .expect("recovery backup");
        }

        let dst = make_state();
        let dst_ks = make_key_state();
        let dst_media = tempfile::tempdir().unwrap();
        set_media_root(&dst, dst_media.path());
        seed_entry(&dst, &dst_ks, "wipe me", "ancient", 1_600_000_000);
        let summary = import_data_inner(
            None,
            &dst,
            &dst_ks,
            zip_path.to_string_lossy().to_string(),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
        )
        .expect("recovery restore");
        assert_eq!(summary.imported, 1);

        let restored = imported_apple_row(&dst);
        assert_eq!(restored.latitude, Some(10.5));
        assert_eq!(restored.longitude, Some(106.7));
        assert_eq!(restored.location_label.as_deref(), Some("Park"));
        let restored_yjs = {
            let conn = dst.lock().unwrap();
            db::get_entry_content(&conn, &restored.id)
                .unwrap()
                .expect("restored yjs")
        };
        assert_eq!(
            any_str(
                any_map(&apple_map_json(&restored_yjs))
                    .get("rawHtml")
                    .expect("restored rawHtml")
            ),
            original_html
        );
        assert!(
            default_fragment_text(&restored_yjs).contains(INTEROP_VISIBLE),
            "recovery must restore editor fragment default, not only the provenance map: {}",
            default_fragment_text(&restored_yjs)
        );
        let restored_hashes = {
            let conn = dst.lock().unwrap();
            db::get_media_for_entry(&conn, &restored.id)
                .unwrap()
                .into_iter()
                .map(|m| sha256_file(Path::new(&m.storage_path)))
                .collect::<Vec<_>>()
        };
        assert_eq!(restored_hashes, source_hashes);
        let mut hasher = Sha256::new();
        hasher.update(&png);
        let png_hash = hex::encode(hasher.finalize());
        assert!(
            restored_hashes.contains(&png_hash),
            "recovery backup must keep original PNG bytes"
        );
    }

    #[test]
    fn apple_journal_import_rejects_oversized_source_html_before_writes() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        let over = "x".repeat(memlore_core::outbox::MAX_YJS_DOC_BYTES + 1);
        fs::write(
            export.path().join("Entries/2024-03-01.html"),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title></head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="title">Too big</div>
<div class="bodyText"><p>{over}</p></div>
</body></html>
"#
            ),
        )
        .unwrap();

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        seed_entry(&state, &ks, "keep me", "existing body", 1_700_000_000);

        let err = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("exceeds maximum allowed size"),
            "oversized source metadata must fail before persist: {err}"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "existing data must survive size rejection");
        assert_eq!(rows[0].title.as_deref(), Some("keep me"));
        assert_eq!(db::count_media(&conn).unwrap(), 0);
    }

    #[test]
    fn apple_journal_import_rejects_oversized_encoded_yjs_with_provenance() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/photo.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        let padding = "x".repeat(memlore_core::outbox::MAX_YJS_DOC_BYTES + 1);
        fs::write(
            export.path().join("Resources/photo.json"),
            format!(r#"{{"date":1,"mysteryField":"{padding}"}}"#),
        )
        .unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Provenance too big",
            &photo_card("../Resources/photo.png"),
        );

        let html_len = fs::read(export.path().join("Entries/2024-03-01.html"))
            .unwrap()
            .len();
        assert!(
            html_len <= memlore_core::outbox::MAX_YJS_DOC_BYTES,
            "this case must pass the source-length gate and fail on encoded Yjs+provenance"
        );

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        seed_entry(&state, &ks, "keep me", "existing body", 1_700_000_000);

        let err = import_data_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            ImportFormat::AppleJournalFolder,
            ImportMode::MergeNewer,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("exceeds maximum allowed size"),
            "encoded Yjs+provenance over MAX_YJS_DOC_BYTES must fail persist: {err}"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1, "existing data must survive size rejection");
        assert_eq!(rows[0].title.as_deref(), Some("keep me"));
        assert_eq!(db::count_media(&conn).unwrap(), 0);
    }

    #[test]
    fn apple_journal_preview_and_persist_succeed_with_unreferenced_binary() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/used.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        fs::write(export.path().join("Resources/orphan.bin"), b"left-behind").unwrap();
        write_apple_entry(
            export.path(),
            "2024-03-01.html",
            "Used",
            &photo_card("../Resources/used.png"),
        );

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());

        let preview = preview_apple_journal_import_inner(
            None,
            &state,
            &ks,
            export.path().to_string_lossy().to_string(),
            None,
        )
        .expect("preview of a folder with an unreferenced binary must succeed");
        assert_eq!(preview.entries, 1);
        assert_eq!(preview.resources_unreferenced, 1);
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.kind == "unreferenced_resource"),
            "preview must count/warn unreferenced binaries: {:?}",
            preview.warnings
        );

        let summary = import_apple(&state, &ks, export.path(), None);
        assert_eq!(
            summary.imported, 1,
            "persist must import referenced entries"
        );
        let apple = summary.apple.as_ref().expect("apple report");
        assert_eq!(apple.resources_unreferenced, 1);
        assert_eq!(apple.resources_imported, 1);
        assert!(
            summary
                .warnings
                .iter()
                .any(|w| w.kind == "unreferenced_resource"),
            "persist must warn about unreferenced binaries: {:?}",
            summary.warnings
        );
        assert!(
            export.path().join("Resources/orphan.bin").is_file(),
            "unreferenced binary must stay in the source archive"
        );

        let conn = state.lock().unwrap();
        let rows = db::list_all_entries(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        let media = db::get_media_for_entry(&conn, &rows[0].id).unwrap();
        assert_eq!(media.len(), 1, "orphan must not be assigned to the entry");
        assert!(
            !media.iter().any(|item| {
                Path::new(&item.storage_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("orphan"))
            }),
            "unreferenced binary must not become entry media: {media:?}"
        );
    }

    #[test]
    fn apple_journal_persist_copies_scan_unknown_fields_into_yjs() {
        let export = tempfile::tempdir().unwrap();
        write_apple_index(export.path(), &["2024-03-01.html"]);
        fs::write(
            export.path().join("Resources/known-photo.png"),
            test_png_bytes(8, 8),
        )
        .unwrap();
        fs::write(
            export.path().join("Resources/known-photo.json"),
            r#"{"date":1,"mysteryField":true}"#,
        )
        .unwrap();
        fs::write(
            export.path().join("Entries/2024-03-01.html"),
            format!(
                r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title></title></head>
<body>
<div class="pageHeader">Monday, March 1, 2024</div>
<div class="assetGrid">{}
<div class="gridItem assetType_drawing "><span>drawing caption</span></div>
</div>
<div class="title">Unknown fields</div>
<div class="bodyText"><p>keep the card</p></div>
</body></html>
"#,
                photo_card("../Resources/known-photo.png")
            ),
        )
        .unwrap();

        let state = make_state();
        let ks = make_key_state();
        let media_root = tempfile::tempdir().unwrap();
        set_media_root(&state, media_root.path());
        let summary = import_apple(&state, &ks, export.path(), None);
        assert_eq!(summary.imported, 1);

        let row = imported_apple_row(&state);
        let yjs = {
            let conn = state.lock().unwrap();
            db::get_entry_content(&conn, &row.id)
                .unwrap()
                .expect("imported yjs")
        };
        let root = apple_map_json(&yjs);
        let unknown = any_array(
            any_map(&root)
                .get("unknownFields")
                .expect("unknownFields must be written"),
        );
        let keys: Vec<&str> = unknown
            .iter()
            .map(|value| any_str(any_map(value).get("key").expect("unknown key")))
            .collect();
        assert!(
            keys.iter().any(|key| *key == "mysteryField"),
            "persist must copy unknown sidecar keys into Yjs: {keys:?}"
        );
        assert!(
            keys.iter().any(|key| *key == "drawing"),
            "persist must copy unknown cards into Yjs: {keys:?}"
        );
    }
}

#[cfg(test)]
mod apple_journal_import_tests {
    use crate::import_apple_journal::{
        apple_source_identity, first_valid_apple_native_location, parse_apple_resource_metadata,
        resolve_apple_entry_date_local, scan_apple_journal_folder, stream_sha256,
        AppleDateWarningKind, AppleJournalFolder, FILESYSTEM_METADATA_NAMES,
    };
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Local-only acceptance against a real extracted Apple Journal folder.
    ///
    /// Set `APPLE_JOURNAL_EXPORT_DIR` to the export root (`index.html` +
    /// `Entries/` + `Resources/`). Default `cargo test` ignores this. Run:
    /// `APPLE_JOURNAL_EXPORT_DIR=/path cargo test --manifest-path src-tauri/Cargo.toml -p memlore-engine --lib ops::import::apple_journal_import_tests::local_export_acceptance_against_supplied_folder -- --ignored --nocapture`
    ///
    /// Assertions are aggregates only. Never print journal text, titles,
    /// original filenames, coordinates, or media paths.
    #[test]
    #[ignore = "set APPLE_JOURNAL_EXPORT_DIR to a local extracted Apple Journal folder"]
    fn local_export_acceptance_against_supplied_folder() {
        let export_dir = std::env::var("APPLE_JOURNAL_EXPORT_DIR")
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .expect(
                "APPLE_JOURNAL_EXPORT_DIR must point at a local extracted Apple Journal folder",
            );
        assert!(
            export_dir.is_dir(),
            "APPLE_JOURNAL_EXPORT_DIR is not a directory"
        );

        const EXPECTED_ENTRIES: usize = 45;
        const EXPECTED_MEDIA_REFS: usize = 267;
        const EXPECTED_JSON: usize = 267;
        const EXPECTED_MAP_VISITS: usize = 40;
        const EXPECTED_DATE_CONFLICTS: usize = 3;
        const EXPECTED_LIVE_PHOTO_STILLS: usize = 2;
        const AUDIT_LARGEST_BYTES: u64 = 182_144_379;
        const AUDIT_EXPORT_BYTES: u64 = 1_079_567_911;

        let rss_before = peak_rss_bytes();
        let scan = scan_apple_journal_folder(&export_dir).expect("scan supplied export");
        let disk = classify_export_disk(&export_dir).expect("export disk walk");

        assert_eq!(
            scan.entries.len(),
            EXPECTED_ENTRIES,
            "entry HTML documents (index excluded)"
        );
        let media_refs: usize = scan
            .entries
            .iter()
            .map(|entry| entry.media_refs.len())
            .sum();
        assert_eq!(media_refs, EXPECTED_MEDIA_REFS, "HTML media references");
        assert_eq!(
            disk.json_files, EXPECTED_JSON,
            "resource JSON files on disk"
        );

        let mut visit_count = 0usize;
        for sidecar in &disk.json_paths {
            let text = fs::read_to_string(sidecar).expect("read sidecar");
            let meta = parse_apple_resource_metadata(&text, None).expect("parse sidecar");
            visit_count += meta.visits.len();
        }
        assert_eq!(
            visit_count, EXPECTED_MAP_VISITS,
            "map visits across sidecars"
        );

        let mut date_conflicts = 0usize;
        let mut live_photo_cards = 0usize;
        let mut vietnamese_entries = 0usize;
        let mut converted_space_entries = 0usize;
        let mut empty_paragraphs = 0usize;
        let mut nonempty_titles = 0usize;
        for entry in &scan.entries {
            let source_name = entry.relative_path.to_string_lossy();
            let resolved = resolve_apple_entry_date_local(&entry.raw_html, &source_name, 0);
            if resolved
                .warnings
                .iter()
                .any(|w| w.kind == AppleDateWarningKind::HeaderFilenameConflict)
            {
                date_conflicts += 1;
            }
            live_photo_cards += count_ci(&entry.raw_html, "assetType_livephoto");
            if contains_vietnamese(&entry.body_text) || contains_vietnamese(&entry.raw_html) {
                vietnamese_entries += 1;
            }
            if entry.raw_html.contains("Apple-converted-space")
                || entry.body_text.contains('\u{00a0}')
            {
                converted_space_entries += 1;
            }
            empty_paragraphs += count_empty_paragraphs(&entry.raw_html);
            if entry.title.as_ref().is_some_and(|title| !title.is_empty()) {
                nonempty_titles += 1;
            }
        }
        assert_eq!(
            date_conflicts, EXPECTED_DATE_CONFLICTS,
            "HTML vs filename date discrepancies"
        );
        assert_eq!(
            live_photo_cards, EXPECTED_LIVE_PHOTO_STILLS,
            "Live Photo cards (still-only)"
        );
        assert!(
            vietnamese_entries > 0,
            "at least one entry must contain Vietnamese text"
        );
        assert!(
            converted_space_entries > 0 || empty_paragraphs > 0,
            "source uses Apple-converted spaces and/or empty paragraphs"
        );

        let missing_refs = scan
            .entries
            .iter()
            .flat_map(|entry| entry.media_refs.iter())
            .filter(|media| media.media_path.is_none())
            .count();
        let hashed_ok = scan
            .resources
            .iter()
            .filter(|resource| {
                stream_sha256(&resource.media_path)
                    .ok()
                    .is_some_and(|(len, digest)| {
                        len == resource.byte_len && digest == resource.sha256
                    })
            })
            .count();
        assert_eq!(
            hashed_ok,
            scan.resources.len(),
            "every on-disk inventoried resource must rehash to its scan digest"
        );

        let largest = scan
            .resources
            .iter()
            .max_by_key(|resource| resource.byte_len)
            .map(|resource| resource.byte_len)
            .unwrap_or(0);
        let has_audit_largest = scan
            .resources
            .iter()
            .any(|resource| resource.byte_len == AUDIT_LARGEST_BYTES);

        let accounted = disk.index_html
            + disk.entry_html
            + disk.json_files
            + disk.media_files
            + disk.filesystem_metadata
            + disk.other_non_system;
        assert_eq!(
            accounted, disk.total_files,
            "every non-directory file must be classified"
        );
        assert_eq!(
            disk.other_non_system, 0,
            "unexpected non-system files must be accounted, not ignored"
        );

        let state = crate::AppState::new({
            let conn = rusqlite::Connection::open_in_memory().unwrap();
            crate::db::schema::migrate(&conn).unwrap();
            conn
        });
        let key_state = crate::EncryptionKeyState::new();
        key_state
            .set_key(
                crate::utils::encryption::derive_encryption_key(
                    "pw",
                    &[7u8; crate::utils::encryption::SALT_SIZE],
                )
                .unwrap(),
            )
            .unwrap();
        let media_root = tempfile::tempdir().unwrap();
        let journal_id = {
            let conn = state.lock().unwrap();
            crate::db::list_journals(&conn, None).unwrap()[0].id.clone()
        };

        let env = crate::ops::import::ImportEnv {
            media_root: media_root.path(),
            control: Default::default(),
            lost_import_dir: None,
            transcode_videos: true,
        };
        let (first, _videos) = crate::ops::import::import_data_inner(
            env,
            &state,
            &key_state,
            export_dir.to_string_lossy().to_string(),
            crate::ops::import::ImportFormat::AppleJournalFolder,
            crate::ops::import::ImportMode::MergeNewer,
            Some(journal_id.clone()),
        )
        .expect(
            "import the original supplied folder (unreferenced binaries must not block persist)",
        );
        let apple = first.apple.as_ref().expect("apple report");
        assert_eq!(
            apple.entries_imported, EXPECTED_ENTRIES as u64,
            "first import writes every parsed entry"
        );
        assert_eq!(apple.resources_referenced, EXPECTED_MEDIA_REFS as u64);
        assert_eq!(
            apple.resources_missing, missing_refs as u64,
            "missing binaries must be counted, not dropped"
        );
        assert_eq!(
            apple.resources_unreferenced,
            scan.unreferenced_resources.len() as u64,
            "unreferenced binaries are counted and retained, not sanitized away"
        );
        if !scan.unreferenced_resources.is_empty() {
            assert!(
                first
                    .warnings
                    .iter()
                    .any(|w| w.kind == "unreferenced_resource"),
                "persist of the original folder must warn about unreferenced binaries: {:?}",
                first.warnings.iter().map(|w| &w.kind).collect::<Vec<_>>()
            );
        }
        let live_warnings = first
            .warnings
            .iter()
            .filter(|w| w.feature.as_deref() == Some("asset-type:livephoto"))
            .count();
        let live_cards_in_unknown = scan
            .unknown_cards
            .iter()
            .filter(|card| card.asset_type == "livephoto" || card.asset_type == "live_photo")
            .count();
        assert!(
            live_photo_cards == EXPECTED_LIVE_PHOTO_STILLS
                || live_cards_in_unknown >= EXPECTED_LIVE_PHOTO_STILLS
                || live_warnings >= EXPECTED_LIVE_PHOTO_STILLS,
            "two Live Photo still-only cards must be accounted (html={live_photo_cards} scan_cards={live_cards_in_unknown} import_warnings={live_warnings})"
        );

        {
            let conn = state.lock().unwrap();
            let rows = crate::db::list_all_entries(&conn).unwrap();
            assert_eq!(rows.len(), EXPECTED_ENTRIES);
            let mut compared = 0usize;
            let mut locations = 0usize;
            for entry in &scan.entries {
                let identity = apple_source_identity(&entry.relative_path);
                let hits =
                    crate::db::find_apple_import_by_source_identity(&conn, &journal_id, &identity)
                        .unwrap();
                assert_eq!(
                    hits.len(),
                    1,
                    "each source identity maps to one imported row"
                );
                let row = crate::db::get_entry(&conn, &hits[0].entry_id)
                    .unwrap()
                    .expect("imported row");
                assert_eq!(row.title, entry.title, "title must match parsed .title");
                let imported_text = row.content_text.as_deref().unwrap_or("");
                for line in entry.body_text.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    assert!(
                        imported_text.contains(trimmed),
                        "imported body is missing a source text line (index {compared})"
                    );
                }
                if row.latitude.is_some() && row.longitude.is_some() {
                    locations += 1;
                } else {
                    let mut visits = Vec::new();
                    for media in &entry.media_refs {
                        let Some(sidecar) = media.sidecar_path.as_ref() else {
                            continue;
                        };
                        let Ok(text) = fs::read_to_string(sidecar) else {
                            continue;
                        };
                        if let Ok(meta) = parse_apple_resource_metadata(&text, None) {
                            visits.extend(meta.visits);
                        }
                    }
                    assert!(
                        first_valid_apple_native_location(&visits).is_none(),
                        "imported row is missing native_location that the source sidecar still has"
                    );
                }
                let media = crate::db::get_media_for_entry(&conn, &row.id).unwrap();
                for item in &media {
                    let path = Path::new(&item.storage_path);
                    let (len, digest) = stream_sha256(path).expect("hash imported original");
                    let source = scan
                        .resources
                        .iter()
                        .find(|resource| resource.byte_len == len && resource.sha256 == digest);
                    assert!(
                        source.is_some(),
                        "imported media bytes must match an inventoried source hash"
                    );
                }
                compared += 1;
            }
            assert_eq!(compared, EXPECTED_ENTRIES);
            let mut expected_pins = 0usize;
            for entry in &scan.entries {
                let mut visits = Vec::new();
                for media in &entry.media_refs {
                    let Some(sidecar) = media.sidecar_path.as_ref() else {
                        continue;
                    };
                    let Ok(text) = fs::read_to_string(sidecar) else {
                        continue;
                    };
                    if let Ok(meta) = parse_apple_resource_metadata(&text, None) {
                        visits.extend(meta.visits);
                    }
                }
                if first_valid_apple_native_location(&visits).is_some() {
                    expected_pins += 1;
                }
            }
            assert_eq!(
                locations, expected_pins,
                "imported native_location pins must match source sidecars, not be discarded"
            );
        }

        let (repeat, _videos) = crate::ops::import::import_data_inner(
            env,
            &state,
            &key_state,
            export_dir.to_string_lossy().to_string(),
            crate::ops::import::ImportFormat::AppleJournalFolder,
            crate::ops::import::ImportMode::MergeNewer,
            Some(journal_id),
        )
        .expect("exact-repeat import");
        assert_eq!(repeat.imported, 0, "unchanged source must not create rows");
        let repeat_apple = repeat.apple.as_ref().expect("repeat apple report");
        assert_eq!(
            repeat_apple.entries_skipped_exact, EXPECTED_ENTRIES as u64,
            "exact-repeat import skips every unchanged source"
        );

        let rss_after = peak_rss_bytes();
        let heic_decode = macos_heic_decode_sample(&scan);
        let has_mov = scan.resources.iter().any(|resource| {
            resource
                .media_path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("mov") || ext.eq_ignore_ascii_case("mp4")
                })
        });

        eprintln!(
            "apple-journal-acceptance entries={} refs={} json={} visits={} date_conflicts={} live_photo_still_only={} live_photo_import_warnings={} hashed_resources={} missing_refs={} unreferenced={} disk_bytes={} largest_bytes={} audit_largest_present={} audit_export_bytes={} rss_before={:?} rss_after={:?} heic_sips_ok={:?} mov_present={} nonempty_titles={} vietnamese_entries={} empty_paragraphs={} converted_space_entries={}",
            scan.entries.len(),
            media_refs,
            disk.json_files,
            visit_count,
            date_conflicts,
            live_photo_cards,
            live_warnings,
            hashed_ok,
            missing_refs,
            scan.unreferenced_resources.len(),
            disk.total_bytes,
            largest,
            has_audit_largest,
            AUDIT_EXPORT_BYTES,
            rss_before,
            rss_after,
            heic_decode,
            has_mov,
            nonempty_titles,
            vietnamese_entries,
            empty_paragraphs,
            converted_space_entries
        );
        if !has_audit_largest {
            eprintln!(
                "apple-journal-acceptance: {AUDIT_LARGEST_BYTES}-byte resource is absent from this folder; large-file streaming was not exercised"
            );
        }
        if disk.total_bytes < AUDIT_EXPORT_BYTES {
            eprintln!(
                "apple-journal-acceptance: folder is {} bytes, not the audited {AUDIT_EXPORT_BYTES}; peak RSS is for this input only",
                disk.total_bytes
            );
        }
        if !has_mov {
            eprintln!(
                "apple-journal-acceptance: no MOV/MP4 present; video playback was not verified"
            );
        }
        eprintln!("apple-journal-acceptance: WKWebView HEIC/MOV visual playback was not exercised");
        if !scan.unreferenced_resources.is_empty() {
            eprintln!(
                "apple-journal-acceptance: original folder has {} unreferenced non-system resource(s); they were counted and retained, not assigned to an entry",
                scan.unreferenced_resources.len()
            );
        }
    }

    #[derive(Debug)]
    struct ExportDiskAccount {
        index_html: usize,
        entry_html: usize,
        json_files: usize,
        media_files: usize,
        filesystem_metadata: usize,
        other_non_system: usize,
        total_files: usize,
        total_bytes: u64,
        json_paths: Vec<PathBuf>,
    }

    fn classify_export_disk(root: &Path) -> Result<ExportDiskAccount, String> {
        let mut account = ExportDiskAccount {
            index_html: 0,
            entry_html: 0,
            json_files: 0,
            media_files: 0,
            filesystem_metadata: 0,
            other_non_system: 0,
            total_files: 0,
            total_bytes: 0,
            json_paths: Vec::new(),
        };
        walk_export_disk(root, root, &mut account)?;
        Ok(account)
    }

    fn walk_export_disk(
        dir: &Path,
        root: &Path,
        account: &mut ExportDiskAccount,
    ) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            if path.is_dir() {
                walk_export_disk(&path, root, account)?;
                continue;
            }
            if !path.is_file() {
                continue;
            }
            account.total_files += 1;
            account.total_bytes += fs::metadata(&path)
                .map_err(|e| format!("stat {}: {e}", path.display()))?
                .len();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if FILESYSTEM_METADATA_NAMES
                .iter()
                .any(|listed| name.eq_ignore_ascii_case(listed))
            {
                account.filesystem_metadata += 1;
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if rel == Path::new("index.html") {
                account.index_html += 1;
            } else if rel.starts_with("Entries") && ext == "html" {
                account.entry_html += 1;
            } else if rel.starts_with("Resources") && ext == "json" {
                account.json_files += 1;
                account.json_paths.push(path);
            } else if rel.starts_with("Resources") {
                account.media_files += 1;
            } else {
                account.other_non_system += 1;
            }
        }
        Ok(())
    }

    fn count_ci(haystack: &str, needle: &str) -> usize {
        haystack
            .to_ascii_lowercase()
            .matches(&needle.to_ascii_lowercase())
            .count()
    }

    fn contains_vietnamese(text: &str) -> bool {
        text.chars().any(|ch| {
            matches!(
                ch,
                '\u{0110}'
                    | '\u{0111}'
                    | '\u{0102}'
                    | '\u{0103}'
                    | '\u{01A0}'
                    | '\u{01A1}'
                    | '\u{01AF}'
                    | '\u{01B0}'
            ) || ('\u{1EA0}'..='\u{1EF9}').contains(&ch)
        })
    }

    fn count_empty_paragraphs(html: &str) -> usize {
        let mut count = 0usize;
        let lower = html;
        let mut rest = lower;
        while let Some(start) = rest.find("<p") {
            let after = &rest[start..];
            let Some(end) = after.find("</p>") else {
                break;
            };
            let inner = &after[..end + 4];
            let stripped: String = inner
                .replace("&nbsp;", " ")
                .replace('\u{00a0}', " ")
                .chars()
                .collect();
            let mut visible = String::new();
            let mut in_tag = false;
            for ch in stripped.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => visible.push(ch),
                    _ => {}
                }
            }
            if visible.trim().is_empty() {
                count += 1;
            }
            rest = &after[end + 4..];
        }
        count
    }

    #[cfg(unix)]
    fn peak_rss_bytes() -> Option<u64> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        let usage = unsafe { usage.assume_init() };
        #[cfg(target_os = "macos")]
        {
            Some(usage.ru_maxrss as u64)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Some((usage.ru_maxrss as u64).saturating_mul(1024))
        }
    }

    #[cfg(not(unix))]
    fn peak_rss_bytes() -> Option<u64> {
        None
    }

    fn macos_heic_decode_sample(scan: &AppleJournalFolder) -> Option<bool> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = scan;
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            let heic = scan.resources.iter().find(|resource| {
                resource
                    .media_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif")
                    })
            })?;
            let status = std::process::Command::new("sips")
                .args(["-g", "format"])
                .arg(&heic.media_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .ok()?;
            Some(status.success())
        }
    }

    #[cfg(unix)]
    #[test]
    fn classify_export_disk_fails_closed_on_unreadable_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("Entries")).unwrap();
        let locked = tmp.path().join("Resources/locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(tmp.path().join("index.html"), "<html></html>").unwrap();
        fs::write(locked.join("hidden.bin"), b"cannot-count-me").unwrap();

        let mut perms = fs::metadata(&locked).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o000);
        fs::set_permissions(&locked, perms).unwrap();

        let result = classify_export_disk(tmp.path());

        let mut restore = fs::metadata(&locked).unwrap().permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&locked, restore).unwrap();

        assert!(
            result.is_err(),
            "an unreadable subtree must fail the disk audit, not silently omit files: {result:?}"
        );
    }
}

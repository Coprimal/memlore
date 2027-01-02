//! Media calls of [`MemloreEngine`]. Every call is gated on the media's
//! entry with the per-entry gate of `lib.rs`, so a media id never says more
//! about an entry than the entry read does. A stored path whose file is gone
//! reads as "not cached" everywhere, never as an error.
//!
//! A fetch brings one cloud file (a full file or a thumbnail) to the media
//! folder. In an iCloud folder the engine never reads the cloud path (a
//! plain read of a file iOS evicted can block for good): `FolderAccess`
//! copies the sealed file next to its destination (`*.cloudcopy`). Once the
//! entry gate has passed again after that wait, the decrypted bytes go to a
//! `*.part` file, which gets its permanent name only when the gate passes
//! once more, just before the path is stored. No
//! lock and no key copy is held while a fetch waits for iCloud or the
//! network, `lock()` waits for one that is decrypting, and a [`FetchClaim`]
//! deletes both temporary files however the fetch ends. A fetch that fails after its wait reports
//! the gate's error when the gate refuses by then (the vault locked, the
//! entry went), else `MediaUnavailable`. Nothing here logs a path, a media
//! id or a file name.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use memlore_engine::db;
use memlore_engine::ops::import::{
    is_vault_on_disk, reap_stale_apple_import_manifests_on_unlock, wav_duration_seconds,
};
use memlore_engine::ops::media::{
    delete_media_inner, mime_from_ext, resolve_compression_mode, resolve_upload_limits,
    resolve_video_compression_mode, save_media_to_media_dir, validate_cloud_path,
    validate_insertion_mode,
};
use memlore_engine::ops::transfer::TransferControl;
use memlore_engine::sync::cloud_config::configured_cloud_provider;
use memlore_engine::sync::engine::reset_session_own_cloud_reconciled;
use memlore_engine::sync::media_cache::enforce_cache_limit;
use memlore_engine::sync::media_sync;
use memlore_engine::sync::provider::{SyncError, SyncProvider};
use memlore_engine::sync::safety::is_safe_device_id;
use memlore_engine::sync::schedule::unix_now_s;
use memlore_engine::sync::CloudProvider;
use memlore_engine::utils::video_compression::VideoCompressionMode;
use memlore_engine::yjs_doc::extract_inline_media_ids;

use tokio::task::{AbortHandle, JoinHandle};

use crate::icloud::{stored_root_path, FileReadyFfi, ICLOUD};
use crate::{format_err, io, require_listed_entry, runtime, MemloreEngine, MemloreError, Scope};

/// The insertion mode of every photo and video the phone attaches.
const ATTACH_MODE: &str = "inline";

/// The insertion mode of a voice memo, as on desktop.
const MEMO_MODE: &str = "attached";
/// The file type of a voice memo, the phone's and the desktop's.
const MEMO_TYPE: &str = "audio/wav";
const MEMO_SAMPLE_RATE: u32 = 24_000;
const MEMO_MAX_SECONDS: u32 = 30 * 60;
/// 16-bit mono, one second of overshoot, room for the header's chunks.
const MEMO_MAX_BYTES: u64 = MEMO_SAMPLE_RATE as u64 * 2 * (MEMO_MAX_SECONDS as u64 + 1) + 64 * 1024;

/// Suffix of the sealed copy `FolderAccess::prepare_file` makes.
const CLOUD_COPY: &str = ".cloudcopy";
/// Suffix of the decrypted file before its rename.
const PART: &str = ".part";

/// How long a fetch lets iCloud take for one file.
const THUMBNAIL_TIMEOUT_MS: u32 = 30_000;
const FILE_TIMEOUT_MS: u32 = 120_000;
/// How long a fetch waits for the folder's prepare: its walk's own 60 s
/// download wait plus a margin.
const FOLDER_PREPARE_TIMEOUT: Duration = Duration::from_secs(75);

/// How often a fetch waiting for another one of the same file checks that
/// the vault is still unlocked.
const CLAIM_RECHECK: Duration = Duration::from_millis(250);

/// How long one Drive provider is reused. It serves the thumbnails of an
/// entry with one token refresh; its cached Drive folder ids go with it.
const DRIVE_REUSE: Duration = Duration::from_secs(10 * 60);

/// One media item of an entry.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct EntryMediaFfi {
    pub id: String,
    pub file_name: String,
    /// MIME type.
    pub file_type: String,
    /// `inline` or `attached`.
    pub insertion_mode: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_seconds: Option<f64>,
    /// Bytes.
    pub file_size: Option<i64>,
    /// The full file is on this device.
    pub has_local_file: bool,
}

impl From<db::Media> for EntryMediaFfi {
    fn from(m: db::Media) -> Self {
        Self {
            has_local_file: Path::new(&m.storage_path).is_file(),
            id: m.id,
            file_name: m.file_name,
            file_type: m.file_type,
            insertion_mode: m.insertion_mode,
            width: m.width,
            height: m.height,
            duration_seconds: m.duration_seconds,
            file_size: m.file_size,
        }
    }
}

/// The most ids one [`MemloreEngine::entry_thumbs`] call takes.
const MAX_THUMB_ENTRIES: usize = 50;

/// The media item that pictures an entry in the list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EntryThumbFfi {
    pub entry_id: String,
    pub media_id: String,
}

/// The files of one media item that are on this device now.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaPreviewFfi {
    pub file_path: Option<String>,
    pub thumbnail_path: Option<String>,
    /// MIME type.
    pub file_type: String,
    /// The extension [`MemloreEngine::fetch_media_file`] gives the file when
    /// it fetches it.
    pub cache_extension: String,
}

/// The decrypted full file of one media item, on this device.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaFileFfi {
    /// Named by the media id, never by `file_name`.
    pub path: String,
    /// The name to show, as another device wrote it: never use it as a path.
    pub file_name: String,
    /// MIME type.
    pub file_type: String,
}

/// What a fetch brings of a media item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FetchKind {
    File,
    Thumbnail,
}

impl FetchKind {
    /// The file of this kind already on this device.
    fn local_path(self, media: &db::Media) -> Option<String> {
        let path = match self {
            Self::File => Some(&media.storage_path),
            Self::Thumbnail => media.thumbnail_path.as_ref(),
        };
        path.filter(|p| Path::new(p).is_file()).cloned()
    }
}

/// One fetch: a media id and what of it.
type FetchKey = (String, FetchKind);

/// The running fetches and the Drive provider they share.
#[derive(Default)]
pub(crate) struct MediaFetches {
    /// One entry per claimed file; the abort handle once its task runs.
    /// Take no other lock while holding this one.
    running: Mutex<HashMap<FetchKey, Option<AbortHandle>>>,
    /// Signalled when a claim ends.
    freed: Condvar,
    /// An export runs: see [`ExportMedia`].
    untrimmed: AtomicBool,
    drive: Mutex<Option<SharedDrive>>,
}

impl MediaFetches {
    fn running(&self) -> MutexGuard<'_, HashMap<FetchKey, Option<AbortHandle>>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn drive(&self) -> MutexGuard<'_, Option<SharedDrive>> {
        self.drive.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A Drive provider and what it was built from.
#[derive(Clone)]
struct SharedDrive {
    provider: Arc<CloudProvider>,
    generation: u64,
    /// `MobileCredentialStore::version`.
    credentials: u64,
    built: Instant,
}

/// The right to fetch one file, so two calls never share its temporary
/// files. It travels with the work: into the blocking `prepare_file` call,
/// back to the task, then to the caller. Wherever it is dropped (done,
/// failed, aborted, or an iCloud answer nobody waits for any more), the
/// temporary files go first and the next fetch of the file may start.
struct FetchClaim {
    engine: Arc<MemloreEngine>,
    key: FetchKey,
    temps: Vec<PathBuf>,
}

impl Drop for FetchClaim {
    fn drop(&mut self) {
        for temp in &self.temps {
            if let Err(e) = std::fs::remove_file(temp) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("media fetch: a temporary file stays ({})", e.kind());
                }
            }
        }
        let fetches = &self.engine.media_fetches;
        fetches.running().remove(&self.key);
        fetches.freed.notify_all();
    }
}

/// The attachments that an export finds without a file here, brought from the
/// cloud one after another.
///
/// While it lives no fetch applies the cache limit: that would delete the files
/// opened longest ago, also one the export has yet to write, which then fails.
/// Over the limit it deletes its own instead, each once the next one is asked
/// for: the export has written it by then.
pub(crate) struct ExportMedia {
    engine: Arc<MemloreEngine>,
    last_fetched: Cell<Option<String>>,
}

impl ExportMedia {
    /// For the one running transfer.
    pub(crate) fn new(engine: Arc<MemloreEngine>) -> Self {
        engine.media_fetches.untrimmed.store(true, Ordering::SeqCst);
        Self {
            engine,
            last_fetched: Cell::default(),
        }
    }

    /// The file of a media item as [`MemloreEngine::fetch_media_file`] brings
    /// it, with a second try. `None` when that fails too, or once `control`
    /// says to stop: a fetch can take minutes.
    pub(crate) fn fetch(&self, media_id: &str, control: TransferControl<'_>) -> Option<PathBuf> {
        if let Some(written) = self.last_fetched.take() {
            self.engine.uncache_over_limit(&written);
        }
        for _ in 0..2 {
            control.check().ok()?;
            let engine = Arc::clone(&self.engine);
            let fetched = engine.fetch_media(media_id.to_string(), FetchKind::File);
            if let Ok(Some((path, _))) = fetched {
                self.last_fetched.set(Some(media_id.to_string()));
                return Some(path.into());
            }
        }
        None
    }
}

impl Drop for ExportMedia {
    fn drop(&mut self) {
        let untrimmed = &self.engine.media_fetches.untrimmed;
        untrimmed.store(false, Ordering::SeqCst);
        // After a lock the next fetch does it.
        let _ = self.engine.with_unlocked(|conn| {
            trim_cache(conn);
            Ok(())
        });
    }
}

/// Where a fetch reads from.
enum FetchSource {
    /// The iCloud folder, through `FolderAccess` only.
    ICloud { root: PathBuf, generation: u64 },
    /// Google Drive (or the `local` test folder), through the engine.
    Provider(Arc<CloudProvider>),
}

/// The local files of one fetch, all named by the media id.
#[derive(Clone)]
struct FetchFiles {
    copy: PathBuf,
    part: PathBuf,
    dest: PathBuf,
}

/// One planned fetch. Both ids passed [`is_safe_device_id`]: each is a
/// single safe path component.
struct Download {
    kind: FetchKind,
    media_id: String,
    device_id: String,
    source: FetchSource,
    /// The Drive provider of `source`, to keep for the next fetches.
    drive: Option<SharedDrive>,
    files: FetchFiles,
}

/// What a fetch has to do, decided under the entry gate.
enum Plan {
    /// Nothing: the local path and the row, or `None` for no thumbnail.
    Done(Option<Box<(String, db::Media)>>),
    Fetch(Download),
}

/// How a download ended, when it did not fail.
enum Fetched {
    /// The sealed bytes are at `FetchFiles::copy`.
    Copied,
    /// The sealed bytes, from the provider.
    Read(Vec<u8>),
    /// The cloud has no such file.
    Missing,
}

/// How the phone prepares a photo or video before [`MemloreEngine::attach_media_file`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MediaIngestPolicyFfi {
    /// Longest edge in pixels; `None` when photo compression is off.
    pub photo_max_edge: Option<u32>,
    /// JPEG quality (0 to 100); `None` when photo compression is off.
    pub photo_quality: Option<u8>,
    /// False when video compression is off: only a clip over the cap is
    /// converted then.
    pub video_compress: bool,
    /// `AVAssetExportSession` preset name; Standard's when video compression
    /// is off, for a clip over the cap.
    pub video_preset: Option<String>,
    /// `i64::MAX` when there is no cap.
    pub max_video_bytes: i64,
}

/// How the phone records a voice memo (mono, 16-bit PCM) for
/// [`MemloreEngine::attach_audio_memo`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct VoiceMemoLimitsFfi {
    pub sample_rate: u32,
    pub max_seconds: u32,
}

/// The sample rate and the longest length of a voice memo. Needs no vault.
#[uniffi::export]
pub fn voice_memo_limits() -> VoiceMemoLimitsFfi {
    VoiceMemoLimitsFfi {
        sample_rate: MEMO_SAMPLE_RATE,
        max_seconds: MEMO_MAX_SECONDS,
    }
}

#[uniffi::export]
impl MemloreEngine {
    /// Every media item of a listed entry, inline and attached, in the
    /// desktop's order. Refused like [`Self::get_entry`].
    pub fn list_entry_media(&self, entry_id: String) -> Result<Vec<EntryMediaFfi>, MemloreError> {
        self.with_scope(|conn, scope| {
            require_listed_entry(conn, scope, &entry_id)?;
            let media = db::get_media_for_entry(conn, &entry_id).map_err(|e| io(e.to_string()))?;
            Ok(media.into_iter().map(EntryMediaFfi::from).collect())
        })
    }

    /// The first image or video of each entry in `entry_ids` (at most 50,
    /// else `Format`), for the list's thumbnails. An entry without one is
    /// left out, and so is every id [`Self::get_entry`] would refuse: no
    /// error says which. An SVG counts as a file, as in the preview: it is
    /// never drawn.
    pub fn entry_thumbs(&self, entry_ids: Vec<String>) -> Result<Vec<EntryThumbFfi>, MemloreError> {
        self.with_scope(|conn, scope| {
            if entry_ids.len() > MAX_THUMB_ENTRIES {
                return Err(format_err("too many entries in one thumbnail call"));
            }
            let mut thumbs = Vec::new();
            for entry_id in entry_ids {
                match require_listed_entry(conn, scope, &entry_id) {
                    Ok(_) => {}
                    Err(MemloreError::NotFound | MemloreError::SecondLockRequired) => continue,
                    Err(e) => return Err(e),
                }
                let media =
                    db::get_media_for_entry(conn, &entry_id).map_err(|e| io(e.to_string()))?;
                if let Some(first) = media.into_iter().find(|m| is_pictured(&m.file_type)) {
                    thumbs.push(EntryThumbFfi {
                        entry_id,
                        media_id: first.id,
                    });
                }
            }
            Ok(thumbs)
        })
    }

    /// The local files of one media item, without any network. Refused like
    /// [`Self::get_entry`] on its entry; an unknown id is `NotFound`.
    pub fn media_preview(&self, media_id: String) -> Result<MediaPreviewFfi, MemloreError> {
        self.with_scope(|conn, scope| {
            let media = require_listed_media(conn, scope, &media_id)?;
            Ok(MediaPreviewFfi {
                file_path: Some(media.storage_path).filter(|p| Path::new(p).is_file()),
                thumbnail_path: media.thumbnail_path.filter(|p| Path::new(p).is_file()),
                file_type: media.file_type,
                cache_extension: cache_extension(&media.file_name),
            })
        })
    }

    /// The path of a media item's thumbnail, fetched from the cloud when it
    /// is not on this device. `None`: the cloud has none. Refused like
    /// [`Self::get_entry`]; `MediaUnavailable` when it cannot be fetched now.
    /// Blocks for as long as iCloud or the network takes: never call it on
    /// the queue the other engine calls run on.
    pub fn fetch_media_thumbnail(
        self: Arc<Self>,
        media_id: String,
    ) -> Result<Option<String>, MemloreError> {
        let fetched = self.fetch_media(media_id, FetchKind::Thumbnail)?;
        Ok(fetched.map(|(path, _)| path))
    }

    /// A media item's full file, fetched from the cloud when it is not on
    /// this device, which may evict files not opened for longer (the
    /// desktop's cache limit). Refuses and blocks like
    /// [`Self::fetch_media_thumbnail`].
    pub fn fetch_media_file(
        self: Arc<Self>,
        media_id: String,
    ) -> Result<MediaFileFfi, MemloreError> {
        let (path, media) = self
            .fetch_media(media_id, FetchKind::File)?
            .ok_or(MemloreError::MediaUnavailable)?;
        Ok(MediaFileFfi {
            path,
            file_name: media.file_name,
            file_type: media.file_type,
        })
    }

    /// The synced compression settings and this device's video cap.
    pub fn media_ingest_policy(&self) -> Result<MediaIngestPolicyFfi, MemloreError> {
        self.with_unlocked(|conn| {
            let (photo_max_edge, photo_quality) = resolve_compression_mode(conn).params().unzip();
            let video_mode_preset = resolve_video_compression_mode(conn).preset_name();
            let video_preset =
                video_mode_preset.or_else(|| VideoCompressionMode::Standard.preset_name());
            Ok(MediaIngestPolicyFfi {
                photo_max_edge,
                photo_quality,
                video_compress: video_mode_preset.is_some(),
                video_preset: video_preset.map(str::to_string),
                max_video_bytes: resolve_upload_limits(conn).1,
            })
        })
    }

    /// Attach the photo or video at `source_path` inline to a listed entry
    /// (refused like [`Self::get_entry`]) and mark the entry pending, as the
    /// desktop attach does. `extension` is lowercase and must name an image
    /// or video type, else `Format`; a photo or video over its cap is
    /// `MediaTooLarge`. `poster_path` is a video's JPEG poster, kept as its
    /// thumbnail (the engine makes a photo's own). The source files are only
    /// read. Until the next lock, [`Self::remove_unreferenced_media`] may
    /// delete the new media, and the lock deletes it if no saved document
    /// shows it.
    pub fn attach_media_file(
        &self,
        entry_id: String,
        source_path: String,
        extension: String,
        poster_path: Option<String>,
        duration_seconds: Option<f64>,
    ) -> Result<EntryMediaFfi, MemloreError> {
        // The extension becomes part of a file name.
        let is_plain = extension
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let mime = mime_from_ext(&extension);
        let is_video = mime.starts_with("video/");
        if !is_plain || !(is_video || mime.starts_with("image/")) {
            return Err(format_err("only photos and videos can be attached"));
        }
        validate_insertion_mode(ATTACH_MODE).map_err(format_err)?;

        let gate = |conn: &rusqlite::Connection, scope: &Scope, len: u64| {
            require_listed_entry(conn, scope, &entry_id)?;
            let (_, limit_bytes) = resolve_upload_limits(conn);
            if is_video && i64::try_from(len).unwrap_or(i64::MAX) > limit_bytes {
                return Err(MemloreError::MediaTooLarge { limit_bytes });
            }
            Ok(())
        };
        // Refuse before the read too: a clip far over the cap may not fit in
        // memory.
        let source_len = std::fs::metadata(&source_path)
            .map_err(|e| source_err(&e))?
            .len();
        self.with_scope(|conn, scope| gate(conn, scope, source_len))?;
        let bytes = std::fs::read(&source_path).map_err(|e| source_err(&e))?;
        let poster = poster_path
            .filter(|_| is_video)
            .map(std::fs::read)
            .transpose()
            .map_err(|e| source_err(&e))?;

        let media_dir = self.media_dir();
        // Taken before the lock gate: `lock()` holds it from its sweep to
        // the key clear, so an attach lands before the sweep or is `Locked`.
        let mut session_media = self.session_media();
        self.with_scope(|conn, scope| {
            gate(conn, scope, bytes.len() as u64)?;
            let id = save_media_to_media_dir(
                conn,
                &media_dir,
                &entry_id,
                &bytes,
                &extension,
                ATTACH_MODE,
            )
            .map_err(|e| {
                if e.starts_with("IMAGE_TOO_LARGE:") {
                    let (limit_bytes, _) = resolve_upload_limits(conn);
                    MemloreError::MediaTooLarge { limit_bytes }
                } else {
                    io(e)
                }
            })?
            .media_id;
            // First of all, so the lock sweeps the row if a step below fails.
            session_media.insert(id.clone());
            db::mark_entry_media_attached(conn, &entry_id).map_err(|e| io(e.to_string()))?;
            if let Some(poster) = poster {
                save_poster(conn, &media_dir, &id, &poster);
            }
            if let Some(seconds) = duration_seconds {
                db::update_media_duration(conn, &id, seconds).map_err(|e| io(e.to_string()))?;
            }
            db::get_media(conn, &id)
                .map_err(|e| io(e.to_string()))?
                .map(EntryMediaFfi::from)
                .ok_or(MemloreError::NotFound)
        })
    }

    /// Attach the voice memo at `source_path` to a listed entry (refused like
    /// [`Self::get_entry`], before the file is looked at) and mark the entry
    /// pending, as the desktop does: a WAV of mode `attached`, which no lock
    /// sweeps. A file over the size of the longest memo is `MediaTooLarge`;
    /// `Format` when it is no WAV or its header gives no length, as in a
    /// recording that was never closed. The source file is only read. A failed
    /// call leaves no row, so a retry never attaches the memo twice.
    pub fn attach_audio_memo(
        &self,
        entry_id: String,
        source_path: String,
    ) -> Result<EntryMediaFfi, MemloreError> {
        self.with_scope(|conn, scope| require_listed_entry(conn, scope, &entry_id))?;
        let source = Path::new(&source_path);
        let source_len = std::fs::metadata(source).map_err(|e| source_err(&e))?.len();
        if source_len > MEMO_MAX_BYTES {
            return Err(MemloreError::MediaTooLarge {
                limit_bytes: MEMO_MAX_BYTES as i64,
            });
        }
        let seconds = wav_duration_seconds(source)
            .ok_or_else(|| format_err("the recording is not a finished WAV file"))?;
        let bytes = std::fs::read(source).map_err(|e| source_err(&e))?;

        let media_dir = self.media_dir();
        // Held as in `attach_media_file`, so an attach lands before the lock
        // clears the keys or is `Locked`. The memo's id stays out of the set:
        // that is for inline media, which a document must show.
        let _session_media = self.session_media();
        self.with_scope(|conn, scope| {
            require_listed_entry(conn, scope, &entry_id)?;
            // Dropped before its commit, it takes the row back.
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| io(e.to_string()))?;
            let saved =
                save_media_to_media_dir(&tx, &media_dir, &entry_id, &bytes, "wav", MEMO_MODE)
                    .map_err(io)?;
            let finish = || -> Result<EntryMediaFfi, MemloreError> {
                db::mark_entry_media_attached(&tx, &entry_id).map_err(|e| io(e.to_string()))?;
                if let Err(e) = db::update_media_duration(&tx, &saved.media_id, seconds) {
                    log::warn!("attach: the length of a voice memo was not stored ({e})");
                }
                let memo = db::get_media(&tx, &saved.media_id)
                    .map_err(|e| io(e.to_string()))?
                    .ok_or(MemloreError::NotFound)?;
                tx.commit().map_err(|e| io(e.to_string()))?;
                Ok(memo.into())
            };
            finish().inspect_err(|_| {
                if let Err(e) = std::fs::remove_file(&saved.local_path) {
                    log::warn!("attach: the file of a failed memo stays ({})", e.kind());
                }
            })
        })
    }

    /// Delete those of `media_ids` the user attached since the last unlock
    /// and then removed from the entry: inline media of this entry that its
    /// stored document does not show. Any other id is skipped, and so are
    /// all of them when that document does not decode. Save the entry first.
    /// Returns how many were deleted; refused like [`Self::get_entry`].
    pub fn remove_unreferenced_media(
        &self,
        entry_id: String,
        media_ids: Vec<String>,
    ) -> Result<u32, MemloreError> {
        let mut session_media = self.session_media();
        self.with_scope(|conn, scope| {
            require_listed_entry(conn, scope, &entry_id)?;
            delete_unreferenced(conn, &mut session_media, &entry_id, &media_ids)
        })
    }

    /// Delete a saved voice memo of a listed entry (refused like
    /// [`Self::get_entry`]), on every device that syncs: a tombstone goes out
    /// with the entry. `NotFound` unless `media_id` is an attached WAV of this
    /// very entry, so neither a photo nor an item of another entry can go this
    /// way, and the answer says nothing about that other entry.
    pub fn delete_audio_memo(
        &self,
        entry_id: String,
        media_id: String,
    ) -> Result<(), MemloreError> {
        self.with_scope(|conn, scope| {
            require_listed_entry(conn, scope, &entry_id)?;
            db::get_media(conn, &media_id)
                .map_err(|e| io(e.to_string()))?
                .filter(|m| {
                    m.entry_id == entry_id
                        && m.insertion_mode == MEMO_MODE
                        && m.file_type == MEMO_TYPE
                })
                .ok_or(MemloreError::NotFound)?;
            delete_media_inner(conn, &media_id).map_err(io)?;
            reset_session_own_cloud_reconciled();
            Ok(())
        })
    }
}

impl MemloreEngine {
    /// Create the media folder, delete what a killed fetch left in it, repair
    /// the stored media paths (iOS moves the app container between installs),
    /// then delete the files that the manifest of a killed Apple Journal import
    /// names. The manifest is written once all its files are copied: those of
    /// an import killed before that stay. Runs after every unlock and never
    /// fails it: an error is only logged, without a path.
    pub(crate) fn prepare_media_dir(&self) {
        let media_dir = self.media_dir();
        if let Err(e) = std::fs::create_dir_all(&media_dir) {
            log::warn!("unlock: the media folder was not created ({})", e.kind());
        }
        self.sweep_stale_media_files();
        let rebased = self.with_unlocked(|conn| {
            db::rebase_media_paths(conn, &media_dir).map_err(|e| io(e.to_string()))
        });
        match rebased {
            // Only on repaired paths: it keeps the files that a row names.
            Ok(_) => reap_stale_apple_import_manifests_on_unlock(
                &self.state,
                &media_dir,
                is_vault_on_disk,
            ),
            Err(e) => log::warn!("unlock: the stored media paths were not repaired ({e})"),
        }
    }

    /// Where an import unpacks attachments before they are moved into the media
    /// folder: in there, for the same volume and data protection, and under a
    /// name that the sweep below deletes when the app was killed.
    pub(crate) fn import_staging_dir(&self) -> PathBuf {
        self.media_dir().join(format!("import{PART}"))
    }

    /// Delete every temporary file of a fetch or an import in the media folder,
    /// and no attachment `<id>.part` or `<id>.cloudcopy`: the engine keeps the
    /// extension of an imported one. A copy is `<id>.file.cloudcopy` or
    /// `<id>.thumb.cloudcopy`, and Swift writes to `<UUID>.<copy name>` before
    /// its own rename.
    pub(crate) fn sweep_stale_media_files(&self) {
        let Ok(items) = std::fs::read_dir(self.media_dir()) else {
            return;
        };
        for item in items.flatten() {
            let name = item.file_name();
            let name = name.to_string_lossy();
            let is_staging = item.path() == self.import_staging_dir();
            if is_fetch_copy(&name) || is_fetch_part(&name) || is_staging {
                let removed = if item.file_type().is_ok_and(|t| t.is_dir()) {
                    std::fs::remove_dir_all(item.path())
                } else {
                    std::fs::remove_file(item.path())
                };
                if let Err(e) = removed {
                    log::warn!("a temporary media file stays ({})", e.kind());
                }
            }
        }
    }

    /// Abort every running fetch without waiting for it, and drop the shared
    /// Drive provider. The caller holds the `sync_task` slot.
    pub(crate) fn abort_media_fetches(&self) {
        let handles: Vec<AbortHandle> = self
            .media_fetches
            .running()
            .values()
            .flatten()
            .cloned()
            .collect();
        for handle in handles {
            handle.abort();
        }
        *self.media_fetches.drive() = None;
    }

    /// The body of both fetch calls: the local path and the row, `None` when
    /// the cloud has no thumbnail. See the module doc.
    fn fetch_media(
        self: Arc<Self>,
        media_id: String,
        kind: FetchKind,
    ) -> Result<Option<(String, db::Media)>, MemloreError> {
        let started = Instant::now();
        let runtime = runtime()?;
        // Before the claim too: a refused call never waits for another
        // fetch, which would tell a hidden media from an unknown one.
        self.with_scope(|conn, scope| require_listed_media(conn, scope, &media_id).map(drop))?;
        let mut claim = self.claim_fetch(&media_id, kind)?;
        let planned = self.with_scope(|conn, scope| {
            let media = require_listed_media(conn, scope, &media_id)?;
            if let Some(path) = kind.local_path(&media) {
                if kind == FetchKind::File {
                    let _ = db::bump_media_accessed(conn, &media.id, unix_now_s());
                }
                return Ok(Plan::Done(Some(Box::new((path, media)))));
            }
            // No cloud copy: with the original here, only a thumbnail lacks.
            if media.cloud_path.is_none() && FetchKind::File.local_path(&media).is_some() {
                return Ok(Plan::Done(None));
            }
            self.plan_download(conn, &media, kind).map(Plan::Fetch)
        })?;
        let mut download = match planned {
            Plan::Fetch(download) => download,
            Plan::Done(done) => return Ok(done.map(|local| *local)),
        };
        // The first session of a new vault has no media folder yet.
        std::fs::create_dir_all(self.media_dir())
            .map_err(|e| io(format!("the media folder was not created ({})", e.kind())))?;
        let files = download.files.clone();
        claim.temps = vec![files.copy.clone(), files.part.clone()];

        let drive = download.drive.take();
        let engine = Arc::clone(&self);
        let task = self.spawn_fetch(&claim.key.clone(), drive, async move {
            engine.download(download, claim).await
        })?;
        // The claim is held to the end: it deletes the temporary files.
        let Some((fetched, _claim)) = runtime.block_on(task).ok().flatten() else {
            return Err(self.fetch_failure(&media_id));
        };
        let sealed = match fetched {
            Fetched::Missing if kind == FetchKind::Thumbnail => {
                self.with_scope(|conn, scope| require_listed_media(conn, scope, &media_id))?;
                return Ok(None);
            }
            Fetched::Missing => Err("not in the cloud".to_string()),
            Fetched::Copied => std::fs::read(&files.copy).map_err(|e| e.kind().to_string()),
            Fetched::Read(sealed) => Ok(sealed),
        };
        // An entry hidden during the wait is never decrypted. The gate below
        // still decides: the entry can be hidden during the decrypt too.
        self.with_scope(|conn, scope| require_listed_media(conn, scope, &media_id).map(drop))?;
        let path = files.dest.to_string_lossy().into_owned();
        let saved = match sealed.and_then(|sealed| self.open_sealed(&sealed, &files.part)) {
            // The inner error is a failed rename: a lock swept the `.part`.
            Ok(bytes) => self.with_scope(|conn, scope| {
                let media = require_listed_media(conn, scope, &media_id)?;
                if let Err(e) = std::fs::rename(&files.part, &files.dest) {
                    return Ok(Err(e.kind().to_string()));
                }
                let trim = !self.media_fetches.untrimmed.load(Ordering::SeqCst);
                if let Err(e) = store_fetched(conn, &media.id, kind, &path, trim) {
                    if let Err(e) = std::fs::remove_file(&files.dest) {
                        log::warn!("media fetch: a file without a row stays ({})", e.kind());
                    }
                    return Err(io(e.to_string()));
                }
                Ok(Ok((bytes, media)))
            })?,
            Err(e) => Err(e),
        };
        match saved {
            Ok((bytes, media)) => {
                log::info!(
                    "media fetch: {kind:?}, {bytes} bytes in {} ms",
                    started.elapsed().as_millis()
                );
                Ok(Some((path, media)))
            }
            Err(e) => {
                log::warn!("media fetch: {kind:?} failed ({e})");
                Err(self.fetch_failure(&media_id))
            }
        }
    }

    /// Claim the fetch of one file, after any running fetch of the same file
    /// (which may well have stored it). `Locked` when the vault locks
    /// meanwhile.
    fn claim_fetch(
        self: &Arc<Self>,
        media_id: &str,
        kind: FetchKind,
    ) -> Result<FetchClaim, MemloreError> {
        let key = (media_id.to_string(), kind);
        loop {
            {
                let mut running = self.media_fetches.running();
                if !running.contains_key(&key) {
                    running.insert(key.clone(), None);
                    return Ok(FetchClaim {
                        engine: Arc::clone(self),
                        key,
                        temps: Vec::new(),
                    });
                }
                drop(
                    self.media_fetches
                        .freed
                        .wait_timeout(running, CLAIM_RECHECK),
                );
            }
            if !self.key_state.is_initialized().map_err(io)? {
                return Err(MemloreError::Locked);
            }
        }
    }

    /// Delete the local file of an uploaded media item if the cache is over its
    /// limit; the next read fetches it again. Best effort, like the limit.
    fn uncache_over_limit(&self, media_id: &str) {
        let uncached = self.with_unlocked(|conn| {
            let uncache = || {
                let max_bytes = db::get_media_cache_max_bytes(conn)?;
                if db::sum_evictable_cache_bytes(conn)? <= max_bytes {
                    return Ok(());
                }
                let in_cloud =
                    |m: &db::Media| m.upload_status == "uploaded" && m.cloud_path.is_some();
                let Some(media) = db::get_media(conn, media_id)?.filter(in_cloud) else {
                    return Ok(());
                };
                let _ = std::fs::remove_file(&media.storage_path);
                db::update_media_storage_path(conn, media_id, "")
            };
            uncache().map_err(|e: rusqlite::Error| io(e.to_string()))
        });
        if let Err(e) = uncached {
            log::warn!("export: a fetched file stays ({e})");
        }
    }

    /// Where `media` comes from and where it goes. Its ids are a peer's
    /// input: nothing is built from them before both are known to be single
    /// safe path components. `MediaUnavailable` when they are not, when the
    /// cloud has no copy, or when no cloud is connected.
    fn plan_download(
        &self,
        conn: &rusqlite::Connection,
        media: &db::Media,
        kind: FetchKind,
    ) -> Result<Download, MemloreError> {
        let device_id = media
            .cloud_path
            .as_deref()
            .filter(|_| is_safe_device_id(&media.id))
            .and_then(|path| validate_cloud_path(path, &media.id).ok())
            .ok_or(MemloreError::MediaUnavailable)?;
        let (source, drive) = match self.fetch_source(conn) {
            Ok(Some(source)) => source,
            Ok(None) => return Err(MemloreError::MediaUnavailable),
            Err(e) => {
                log::warn!("media fetch: no cloud provider ({e})");
                return Err(MemloreError::MediaUnavailable);
            }
        };
        let media_dir = self.media_dir();
        let (copy, dest) = match kind {
            // Two dots after the id: no stored attachment (`<id>.<extension>`)
            // has the copy's name, so the sweep never takes one for a copy.
            FetchKind::File => (
                format!("{}.file", media.id),
                format!("{}.{}", media.id, cache_extension(&media.file_name)),
            ),
            FetchKind::Thumbnail => {
                let name = format!("{}.thumb", media.id);
                (name.clone(), format!("{name}.jpg"))
            }
        };
        Ok(Download {
            kind,
            media_id: media.id.clone(),
            device_id: device_id.to_string(),
            source,
            drive,
            files: FetchFiles {
                copy: media_dir.join(format!("{copy}{CLOUD_COPY}")),
                part: media_dir.join(format!("{dest}{PART}")),
                dest: media_dir.join(dest),
            },
        })
    }

    /// The connected cloud, `None` without one. Drive comes with the shared
    /// provider: the last one while nothing it was built from has changed.
    fn fetch_source(
        &self,
        conn: &rusqlite::Connection,
    ) -> Result<Option<(FetchSource, Option<SharedDrive>)>, MemloreError> {
        let db_err = |e: rusqlite::Error| io(e.to_string());
        let enabled = db::get_sync_enabled(conn).map_err(db_err)?;
        let kind = db::get_sync_provider(conn)
            .map_err(db_err)?
            .filter(|_| enabled);
        if kind.as_deref() != Some("gdrive") {
            // Left by a fetch that raced a disconnect: it holds a token.
            *self.media_fetches.drive() = None;
        }
        if kind.is_none() {
            return Ok(None);
        }
        if kind.as_deref() == Some(ICLOUD) {
            let folder = icloud_folder(conn)?;
            return Ok(
                folder.map(|(root, generation)| (FetchSource::ICloud { root, generation }, None))
            );
        }
        let generation = db::get_sync_recovery_generation(conn).map_err(db_err)?;
        let credentials = self.credentials.version();
        let is_drive = kind.as_deref() == Some("gdrive");
        let shared = {
            let mut slot = self.media_fetches.drive();
            // A stale one (it holds a token) is dropped, not only skipped.
            *slot = slot.take().filter(|drive| {
                is_drive
                    && drive.generation == generation
                    && drive.credentials == credentials
                    && drive.built.elapsed() < DRIVE_REUSE
            });
            slot.clone()
        };
        if let Some(drive) = shared {
            return Ok(Some((
                FetchSource::Provider(drive.provider.clone()),
                Some(drive),
            )));
        }
        let provider = configured_cloud_provider(conn, self.credentials.as_ref()).map_err(io)?;
        Ok(provider.map(|provider| {
            let provider = Arc::new(provider);
            let drive = is_drive.then(|| SharedDrive {
                provider: provider.clone(),
                generation,
                credentials,
                built: Instant::now(),
            });
            (FetchSource::Provider(provider), drive)
        }))
    }

    /// Run `fut` on the FFI runtime as the task of the claimed fetch `key`.
    /// The key check, the spawn, the stored abort handle and the stored
    /// `drive` all happen under the `sync_task` slot, as in
    /// `spawn_sync_task`: `lock()` holds it from its aborts to the key
    /// clear, so a task either starts before the aborts or not at all. A
    /// `drive` built from credentials that changed since (a disconnect holds
    /// the slot while it clears them) serves this fetch only. The
    /// task holds no key; the abort may come after its end, and
    /// [`Self::open_sealed`] then stops the fetch.
    fn spawn_fetch<T: Send + 'static>(
        &self,
        key: &FetchKey,
        drive: Option<SharedDrive>,
        fut: impl Future<Output = T> + Send + 'static,
    ) -> Result<JoinHandle<T>, MemloreError> {
        let runtime = runtime()?;
        let _slot = self.sync_task.lock().unwrap_or_else(|p| p.into_inner());
        if !self.key_state.is_initialized().map_err(io)? {
            return Err(MemloreError::Locked);
        }
        let task = runtime.spawn(fut);
        if let Some(handle) = self.media_fetches.running().get_mut(key) {
            *handle = Some(task.abort_handle());
        }
        let credentials = self.credentials.version();
        if let Some(drive) = drive.filter(|drive| drive.credentials == credentials) {
            *self.media_fetches.drive() = Some(drive);
        }
        Ok(task)
    }

    /// The task of one fetch: everything that waits for iCloud or the
    /// network. It only brings sealed bytes and never holds a key. `None`
    /// when it failed (logged, and the claim is gone) or was aborted.
    async fn download(
        &self,
        download: Download,
        claim: FetchClaim,
    ) -> Option<(Fetched, FetchClaim)> {
        let Download {
            kind,
            media_id,
            device_id,
            source,
            files,
            ..
        } = download;
        let name = match kind {
            FetchKind::File => media_id,
            FetchKind::Thumbnail => format!("{media_id}.thumb"),
        };
        let relative = format!("{device_id}/media/{name}");
        let provider = match source {
            FetchSource::Provider(provider) => provider,
            FetchSource::ICloud { root, generation } => {
                return self
                    .copy_from_icloud((root, generation), &relative, &files.copy, kind, claim)
                    .await;
            }
        };
        match provider.read_file(&relative).await {
            Ok(sealed) => Some((Fetched::Read(sealed), claim)),
            Err(SyncError::NotFound(_)) => Some((Fetched::Missing, claim)),
            Err(e) => {
                log::warn!("media fetch: {kind:?} failed ({})", sync_error_kind(&e));
                None
            }
        }
    }

    /// Have `FolderAccess` copy the sealed file at `relative` (in the
    /// generation's folder) to `copy`. When it is not ready or the folder is
    /// gone, the folder is prepared once (its scope may not be open yet, and
    /// it may have moved) and the copy tried once more. The foreign call runs on a blocking
    /// thread, which an abort does not stop: it takes the claim along, so an
    /// answer that comes too late is cleaned up there.
    async fn copy_from_icloud(
        &self,
        mut folder: (PathBuf, u64),
        relative: &str,
        copy: &Path,
        kind: FetchKind,
        mut claim: FetchClaim,
    ) -> Option<(Fetched, FetchClaim)> {
        let timeout_ms = match kind {
            FetchKind::File => FILE_TIMEOUT_MS,
            FetchKind::Thumbnail => THUMBNAIL_TIMEOUT_MS,
        };
        for retry in [false, true] {
            if retry {
                let prepare = self.prepare_folder_root_async();
                match tokio::time::timeout(FOLDER_PREPARE_TIMEOUT, prepare).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        log::warn!("media fetch: the iCloud folder is not ready ({e})");
                        return None;
                    }
                    Err(_) => {
                        log::warn!("media fetch: the iCloud folder is not ready in time");
                        return None;
                    }
                }
                let conn = self.state.lock().ok()?;
                folder = icloud_folder(&conn).ok().flatten()?;
            }
            let access = self.folder_access()?;
            let root = folder.0.clone();
            let source = root
                .join(format!("generations/g-{}", folder.1))
                .join(relative)
                .to_string_lossy()
                .into_owned();
            let dest = copy.to_string_lossy().into_owned();
            let (answer, claim_back) = tokio::task::spawn_blocking(move || {
                let answer = match access.prepare_file(source, dest, timeout_ms) {
                    // A folder that moved misses every file.
                    FileReadyFfi::Missing if !root.is_dir() => FileReadyFfi::NotReady,
                    answer => answer,
                };
                (answer, claim)
            })
            .await
            .ok()?;
            claim = claim_back;
            match answer {
                FileReadyFfi::Ready => return Some((Fetched::Copied, claim)),
                FileReadyFfi::Missing => return Some((Fetched::Missing, claim)),
                FileReadyFfi::NotReady => {}
            }
        }
        log::warn!("media fetch: {kind:?} failed (not ready in iCloud)");
        None
    }

    /// Decrypt `sealed` into the file at `part`; the bytes written. The keys
    /// are only copied here, after the wait, and the `sync_task` slot is held
    /// from the copy to the end of the write. So `lock()`, which takes the
    /// slot before it sweeps and clears the keys, waits for this (local work
    /// only), and a call after it is refused for want of the keys. Lock
    /// order: the slot, then the key state, as in `lock()`.
    fn open_sealed(&self, sealed: &[u8], part: &Path) -> Result<usize, String> {
        let _slot = self.sync_task.lock().unwrap_or_else(|p| p.into_inner());
        if !self.key_state.is_initialized()? {
            return Err("locked".to_string());
        }
        let keys = self.key_state.snapshot_for_engine()?;
        let plain = media_sync::decrypt_media_bytes(&keys, sealed)
            .map_err(|e| sync_error_kind(&e).to_string())?;
        std::fs::write(part, &plain).map_err(|e| e.kind().to_string())?;
        Ok(plain.len())
    }

    /// The error of a fetch that failed after its wait: the gate's when it
    /// refuses now, else `MediaUnavailable`. A lock aborts the fetches
    /// before it clears the keys, so this first waits for the slot it holds
    /// in between.
    fn fetch_failure(&self, media_id: &str) -> MemloreError {
        drop(self.sync_task.lock().unwrap_or_else(|p| p.into_inner()));
        match self.with_scope(|conn, scope| require_listed_media(conn, scope, media_id)) {
            Ok(_) => MemloreError::MediaUnavailable,
            Err(refused) => refused,
        }
    }

    /// The media attached since the last unlock. Lock order: this set, then
    /// the key state, then the DB.
    fn session_media(&self) -> MutexGuard<'_, HashSet<String>> {
        self.session_media.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The lock's half of [`Self::remove_unreferenced_media`]: the same
    /// rules for every media attached since the last unlock, whatever the
    /// second lock or the invisible vault show, then an empty set. Never
    /// fails the lock, not even by a panic (it decodes documents a peer may
    /// have written): what cannot be deleted stays. Returns the held set,
    /// so no attach lands before the caller has cleared the keys.
    pub(crate) fn sweep_session_media(&self) -> MutexGuard<'_, HashSet<String>> {
        let mut session_media = self.session_media();
        if !session_media.is_empty() {
            let ids: Vec<String> = session_media.iter().cloned().collect();
            let sweep = || {
                self.with_unlocked(|conn| {
                    let mut entries = HashSet::new();
                    for id in &ids {
                        let media = db::get_media(conn, id).map_err(|e| io(e.to_string()))?;
                        entries.extend(media.map(|m| m.entry_id));
                    }
                    for entry in &entries {
                        if let Err(e) = delete_unreferenced(conn, &mut session_media, entry, &ids) {
                            log::warn!("lock: unreferenced media of an entry stay ({e})");
                        }
                    }
                    Ok(())
                })
            };
            // The set is held outside, so an unwind does not release it.
            match catch_unwind(AssertUnwindSafe(sweep)) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::warn!("lock: unreferenced media were not swept ({e})"),
                Err(_) => log::error!("lock: the sweep of unreferenced media panicked"),
            }
            session_media.clear();
        }
        session_media
    }
}

/// Delete each of `ids` that is in `session_media`, inline, on `entry_id`
/// and absent from that entry's stored document; how many were. An entry
/// with no body yet shows no media; a document that does not decode may show
/// any, so nothing is deleted. A delete re-arms the own-cloud prune, as on
/// desktop.
fn delete_unreferenced(
    conn: &rusqlite::Connection,
    session_media: &mut HashSet<String>,
    entry_id: &str,
    ids: &[String],
) -> Result<u32, MemloreError> {
    let document = db::get_entry_content(conn, entry_id)
        .map_err(|e| io(e.to_string()))?
        .unwrap_or_default();
    let shown = if document.is_empty() {
        BTreeSet::new()
    } else {
        match extract_inline_media_ids(&document) {
            Some(shown) => shown,
            None => return Ok(0),
        }
    };
    let mut deleted = 0;
    for id in ids {
        if !session_media.contains(id) || shown.contains(id) {
            continue;
        }
        let media = db::get_media(conn, id).map_err(|e| io(e.to_string()))?;
        if media.is_some_and(|m| m.insertion_mode == "inline" && m.entry_id == entry_id) {
            delete_media_inner(conn, id).map_err(io)?;
            reset_session_own_cloud_reconciled();
            session_media.remove(id);
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Store a fetched file's path. A full file also counts as opened now, and
/// with `trim` the cache limit then evicts the files opened longest ago, as on
/// desktop.
fn store_fetched(
    conn: &rusqlite::Connection,
    media_id: &str,
    kind: FetchKind,
    path: &str,
    trim: bool,
) -> rusqlite::Result<()> {
    if kind == FetchKind::Thumbnail {
        return db::update_media_thumbnail_path(conn, media_id, Some(path));
    }
    db::update_media_storage_path(conn, media_id, path)?;
    if let Err(e) = db::bump_media_accessed(conn, media_id, unix_now_s()) {
        log::warn!("media fetch: the time of a read was not stored ({e})");
    } else if trim {
        trim_cache(conn);
    }
    Ok(())
}

/// Apply the cache limit. Best effort.
fn trim_cache(conn: &rusqlite::Connection) {
    let trimmed = db::get_media_cache_max_bytes(conn)
        .and_then(|max_bytes| enforce_cache_limit(conn, max_bytes));
    if let Err(e) = trimmed {
        log::warn!("the media cache limit was not applied ({e})");
    }
}

/// The stored root of the connected iCloud folder and the recovery
/// generation its device folders are in.
fn icloud_folder(conn: &rusqlite::Connection) -> Result<Option<(PathBuf, u64)>, MemloreError> {
    let generation = db::get_sync_recovery_generation(conn).map_err(|e| io(e.to_string()))?;
    Ok(stored_root_path(conn)?.map(|root| (PathBuf::from(root), generation)))
}

/// The extension of a cache file, from the name another device gave the
/// media: lowercase ASCII letters and digits only, at most 10, and never one
/// of the temporary suffixes, which a sweep would delete.
fn cache_extension(file_name: &str) -> String {
    let extension: String = Path::new(file_name)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .take(10)
        .collect();
    let is_temp = [CLOUD_COPY, PART]
        .iter()
        .any(|suffix| suffix.trim_start_matches('.') == extension);
    if extension.is_empty() || is_temp {
        "bin".to_string()
    } else {
        extension
    }
}

/// Whether `name` is that of a decrypted file before its rename, as
/// `plan_download` makes it: `<id>.<cache extension>.part` or
/// `<id>.thumb.jpg.part`.
fn is_fetch_part(name: &str) -> bool {
    let Some(dest) = name.strip_suffix(PART) else {
        return false;
    };
    dest.split_once('.').is_some_and(|(id, extension)| {
        is_safe_device_id(id) && (extension == "thumb.jpg" || extension == cache_extension(dest))
    })
}

/// Whether `name` is that of a sealed copy a fetch waits for, with or without
/// the prefix Swift writes it under (see `plan_download`).
fn is_fetch_copy(name: &str) -> bool {
    name.strip_suffix(CLOUD_COPY)
        .is_some_and(|copy| copy.ends_with(".file") || copy.ends_with(".thumb"))
}

/// An image or a video the phone can draw a picture of (`MediaBridge.kind`).
fn is_pictured(file_type: &str) -> bool {
    let file_type = file_type.to_ascii_lowercase();
    file_type.starts_with("video/")
        || (file_type.starts_with("image/") && !file_type.starts_with("image/svg"))
}

/// What kind of error `e` is: its text can hold a path.
fn sync_error_kind(e: &SyncError) -> &'static str {
    match e {
        SyncError::NotFound(_) => "not found",
        SyncError::Network(_) => "network",
        SyncError::Auth(_) | SyncError::ScopeMismatch(_) => "sign-in",
        SyncError::Io(_) => "read, decrypt or write",
        _ => "other",
    }
}

/// Keep `poster` as the thumbnail of the video `id`. Best effort, like the
/// engine's photo thumbnails: a video without one shows a placeholder.
fn save_poster(conn: &rusqlite::Connection, media_dir: &Path, id: &str, poster: &[u8]) {
    let path = media_dir.join(format!("{id}.thumb.jpg"));
    let saved = std::fs::write(&path, poster)
        .map_err(|e| e.kind().to_string())
        .and_then(|()| {
            db::update_media_thumbnail_path(conn, id, Some(&path.to_string_lossy()))
                .map_err(|e| e.to_string())
        });
    if let Err(e) = saved {
        log::warn!("attach: the poster of a video was not saved ({e})");
    }
}

/// A source file that cannot be read; the message never holds its path.
fn source_err(e: &std::io::Error) -> MemloreError {
    io(format!("the file to attach cannot be read ({})", e.kind()))
}

/// The per-media gate: the row, only when its entry passes
/// [`require_listed_entry`], with that gate's error otherwise.
fn require_listed_media(
    conn: &rusqlite::Connection,
    scope: &Scope,
    media_id: &str,
) -> Result<db::Media, MemloreError> {
    let media = db::get_media(conn, media_id)
        .map_err(|e| io(e.to_string()))?
        .ok_or(MemloreError::NotFound)?;
    require_listed_entry(conn, scope, &media.entry_id)?;
    Ok(media)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use base64::Engine as _;

    use memlore_engine::db;
    use memlore_engine::sync::media_sync::encrypt_media_bytes;
    use memlore_engine::yjs_doc::build_entry_yjs;

    use crate::icloud::tests::{phone_at, ready, FolderStub};
    use crate::icloud::{FileReadyFfi, FolderPrepareFfi};
    use crate::sync::test_support::{cloud_tree, serial, DesktopRole};
    use crate::tests::unlocked_engine;
    use crate::transfer::tests::{export_to, files_in, Unwatched};
    use crate::transfer::{TransferKind, TRANSFER_CANCEL_WAIT};
    use crate::{MemloreEngine, MemloreError};

    const SECOND_LOCK_PASSWORD: &str = "second-lock-pw";

    /// An entry with one inline image whose file is at `file`.
    fn entry_with_media(engine: &MemloreEngine, title: &str, file: &Path) -> (String, String) {
        let entry = engine.create_entry(title.to_string(), None).unwrap();
        std::fs::write(file, b"image").unwrap();
        let media = db::create_media(
            &engine.state.lock().unwrap(),
            db::CreateMediaParams {
                entry_id: &entry,
                file_name: "photo.jpg",
                file_type: "image/jpeg",
                storage_path: &file.to_string_lossy(),
                file_size: Some(5),
                sort_order: 0,
                insertion_mode: "inline",
                exif_date: None,
                exif_latitude: None,
                exif_longitude: None,
                width: None,
                height: None,
            },
        )
        .unwrap();
        (entry, media.id)
    }

    /// Both media reads give the error `get_entry` gives, which is `expected`.
    fn assert_refused_like_the_entry(
        engine: &MemloreEngine,
        (entry, media): &(String, String),
        expected: MemloreError,
        case: &str,
    ) {
        let expected = format!("{expected:?}");
        let error = |e: MemloreError| format!("{e:?}");
        let entry_read = engine.get_entry(entry.clone()).map(drop).map_err(error);
        assert_eq!(entry_read, Err(expected), "{case}: get_entry");
        assert_eq!(
            engine
                .list_entry_media(entry.clone())
                .map(drop)
                .map_err(error),
            entry_read,
            "{case}: list_entry_media"
        );
        assert_eq!(
            engine.media_preview(media.clone()).map(drop).map_err(error),
            entry_read,
            "{case}: media_preview"
        );
    }

    /// The media of an entry the list does not show readably are refused with
    /// the entry read's own error, so a media id never reveals the entry. A
    /// listed entry's media are readable, and a stored path whose file is
    /// gone reads as "not cached".
    #[test]
    fn media_of_locked_invisible_and_trashed_entries_is_refused_like_the_entry() {
        let (dir, engine) = unlocked_engine();
        let add = |title: &str| entry_with_media(&engine, title, &dir.path().join(title));
        let listed = add("listed");
        let locked = add("locked");
        let invisible = add("invisible");
        let trashed = add("trashed");

        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(locked.0.clone(), true).unwrap();
        engine.lock_second_lock();
        engine
            .open_invisible_vault("vault-a-pw".to_string())
            .unwrap();
        engine
            .set_entry_invisible(invisible.0.clone(), true)
            .unwrap();
        engine.close_invisible_vault();
        engine.trash_entry(trashed.0.clone()).unwrap();

        for (show_existence, locked_error) in [
            ("false", MemloreError::NotFound),
            ("true", MemloreError::SecondLockRequired),
        ] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                crate::SHOW_EXISTENCE_SETTING,
                show_existence,
            )
            .unwrap();
            let case = |what: &str| format!("{what}, show existence {show_existence}");
            assert_refused_like_the_entry(&engine, &locked, locked_error, &case("locked"));
            for (target, what) in [(&invisible, "invisible"), (&trashed, "trashed")] {
                assert_refused_like_the_entry(&engine, target, MemloreError::NotFound, &case(what));
            }
        }
        assert!(matches!(
            engine.media_preview("no-such-media".to_string()),
            Err(MemloreError::NotFound)
        ));

        let (entry, media) = listed;
        let file = dir.path().join("listed");
        let read = || {
            let items = engine.list_entry_media(entry.clone()).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id, media);
            let preview = engine.media_preview(media.clone()).unwrap();
            (items[0].has_local_file, preview.file_path)
        };
        assert_eq!(read(), (true, Some(file.to_string_lossy().into_owned())));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(read(), (false, None));
    }

    /// The list asks for the thumbnails of many entries at once: an entry it
    /// does not show readably (locked itself or by its journal while hidden or
    /// covered, invisible with its vault closed, trashed) and an unknown id
    /// yield no row, never a media id and never an error for the others.
    #[test]
    fn entry_thumbs_leaves_out_every_entry_the_list_does_not_show_readably() {
        let (dir, engine) = unlocked_engine();
        let add = |title: &str| entry_with_media(&engine, title, &dir.path().join(title));
        let listed = add("listed");
        let locked = add("locked");
        let in_locked_journal = add("in locked journal");
        let invisible = add("invisible");
        let trashed = add("trashed");
        let locked_journal = engine.create_journal("Locked".to_string()).unwrap().id;
        engine
            .move_entry(in_locked_journal.0.clone(), locked_journal.clone())
            .unwrap();
        engine.trash_entry(trashed.0.clone()).unwrap();
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(locked.0.clone(), true).unwrap();
        engine.set_journal_locked(locked_journal, true).unwrap();
        engine
            .open_invisible_vault("vault-a-pw".to_string())
            .unwrap();
        engine
            .set_entry_invisible(invisible.0.clone(), true)
            .unwrap();

        let thumbs = || -> Vec<(String, String)> {
            let ids = [
                &locked.0,
                &in_locked_journal.0,
                &invisible.0,
                &trashed.0,
                "no-such-entry",
                &listed.0,
            ];
            engine
                .entry_thumbs(ids.map(str::to_string).to_vec())
                .unwrap()
                .into_iter()
                .map(|t| (t.entry_id, t.media_id))
                .collect()
        };
        assert_eq!(
            thumbs(),
            [
                locked.clone(),
                in_locked_journal.clone(),
                invisible.clone(),
                listed.clone()
            ],
            "revealed, vault open"
        );

        engine.lock_second_lock();
        engine.close_invisible_vault();
        for show_existence in ["false", "true"] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                crate::SHOW_EXISTENCE_SETTING,
                show_existence,
            )
            .unwrap();
            assert_eq!(
                thumbs(),
                std::slice::from_ref(&listed),
                "closed, show existence {show_existence}"
            );
        }

        assert!(matches!(
            engine.entry_thumbs(vec![listed.0.clone(); 51]),
            Err(MemloreError::Format { .. })
        ));
        engine.lock().unwrap();
        assert!(matches!(
            engine.entry_thumbs(vec![listed.0]),
            Err(MemloreError::Locked)
        ));
    }

    /// The media ids `get_entry` places for `entry` once its document shows `ids`.
    fn placed(engine: &MemloreEngine, entry: &str, ids: &[&str]) -> Vec<String> {
        let nodes: Vec<_> = ids.iter().map(|id| (*id, "image")).collect();
        save_body_with_media(engine, entry, &nodes);
        let read = engine.get_entry(entry.to_string()).unwrap();
        read.inline_media.into_iter().map(|m| m.media_id).collect()
    }

    /// A synced document can name any media id: `get_entry` gives the size and
    /// the thumbnail path of the entry's own media only, never those of another
    /// entry's, locked or not.
    #[test]
    fn inline_media_leaves_out_another_entrys_media() {
        let (dir, engine) = unlocked_engine();
        let add = |title: &str| entry_with_media(&engine, title, &dir.path().join(title));
        let (entry, own) = add("own");
        let (other, foreign) = add("other");
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(other, true).unwrap();
        for state in ["revealed", "locked"] {
            assert_eq!(
                placed(&engine, &entry, &[&foreign, &own, &foreign]),
                [own.as_str()],
                "{state}"
            );
            engine.lock_second_lock();
        }
    }

    /// A synced document can repeat one id any number of times: `get_entry`
    /// places the first 200.
    #[test]
    fn inline_media_are_capped() {
        let (dir, engine) = unlocked_engine();
        let (entry, own) = entry_with_media(&engine, "own", &dir.path().join("own"));
        assert_eq!(
            placed(&engine, &entry, &vec![own.as_str(); 5000]),
            vec![own.as_str(); 200]
        );
    }

    /// A 6 x 4 PNG.
    pub(crate) fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAYAAAAECAIAAAAiZtkUAAAAOUlEQVR42g3IQQEAMAwCMeRU\
                 BCIqBzkVgYiTteUZSYxYEXECIZkxa2LO4F9hwoaEC+RXmbIl5QrlAb4gJJGgq7SRAAAAAElF\
                 TkSuQmCC",
            )
            .unwrap()
    }

    /// Attach [`png`] to `entry` through the FFI; the media id.
    pub(crate) fn attach_photo(engine: &MemloreEngine, dir: &Path, entry: &str) -> String {
        let source = dir.join("source.png");
        std::fs::write(&source, png()).unwrap();
        engine
            .attach_media_file(
                entry.to_string(),
                source.to_string_lossy().into_owned(),
                "png".to_string(),
                None,
                None,
            )
            .unwrap()
            .id
    }

    /// Save a body that shows the media `ids`, as the editor does.
    pub(crate) fn save_body_with_media(engine: &MemloreEngine, entry: &str, ids: &[(&str, &str)]) {
        let (yjs, text, preview) = build_entry_yjs(&["body"], ids);
        engine
            .save_entry_yjs(entry.to_string(), yjs, text, preview)
            .unwrap();
    }

    /// The row's original and thumbnail paths, `None` once the row is gone.
    fn stored_files(engine: &MemloreEngine, id: &str) -> Option<[String; 2]> {
        let media = db::get_media(&engine.state.lock().unwrap(), id).unwrap()?;
        Some([
            media.storage_path,
            media.thumbnail_path.expect("no thumbnail"),
        ])
    }

    fn assert_files(files: &[String; 2], exist: bool, what: &str) {
        for file in files {
            assert_eq!(Path::new(file).is_file(), exist, "{what}: {file}");
        }
    }

    /// The caller-side checks of `attach_media_file`, which the engine's save
    /// does not make: the entry gate (with the entry read's own error), the
    /// video cap and the extension allowlist (the extension becomes part of
    /// a file name). A refused attach leaves no row and no file.
    #[test]
    fn attach_refuses_unlisted_entries_oversized_videos_and_unknown_extensions() {
        /// The engine's floor for a cap.
        const CAP: i64 = 1024 * 1024;
        let (dir, engine) = unlocked_engine();
        let entry = engine.create_entry("listed".to_string(), None).unwrap();
        let locked = engine.create_entry("locked".to_string(), None).unwrap();
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(locked.clone(), true).unwrap();
        engine.lock_second_lock();
        let source = dir.path().join("source");
        std::fs::write(&source, vec![0u8; CAP as usize + 1]).unwrap();
        db::set_media_max_video_upload_bytes(&engine.state.lock().unwrap(), CAP).unwrap();
        let attach = |entry: &str, extension: &str| {
            engine
                .attach_media_file(
                    entry.to_string(),
                    source.to_string_lossy().into_owned(),
                    extension.to_string(),
                    None,
                    None,
                )
                .map(drop)
        };

        for show_existence in ["false", "true"] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                crate::SHOW_EXISTENCE_SETTING,
                show_existence,
            )
            .unwrap();
            let entry_read = engine.get_entry(locked.clone()).map(drop);
            assert!(entry_read.is_err());
            assert_eq!(
                format!("{:?}", attach(&locked, "png")),
                format!("{entry_read:?}"),
                "show existence {show_existence}"
            );
        }
        let oversized = attach(&entry, "mp4");
        assert!(
            matches!(
                oversized,
                Err(MemloreError::MediaTooLarge { limit_bytes: CAP })
            ),
            "{oversized:?}"
        );
        for extension in ["", "pdf", "wav", "PNG", "png/../../x", "../png", "p\u{f1}g"] {
            let refused = attach(&entry, extension);
            assert!(
                matches!(refused, Err(MemloreError::Format { .. })),
                "{extension:?}: {refused:?}"
            );
        }

        assert_eq!(db::count_media(&engine.state.lock().unwrap()).unwrap(), 0);
        let files = std::fs::read_dir(dir.path().join("media")).map_or(0, Iterator::count);
        assert_eq!(files, 0, "a refused attach left a file");
    }

    /// Write a WAV laid out as iOS writes one: 24 kHz mono 16-bit, with a
    /// `JUNK` and a `FLLR` chunk, so that its silent samples start at 4096.
    /// The header says `data_size`, which iOS leaves at 0 until the recording
    /// is closed; the samples take `sample_bytes`.
    fn write_ios_wav(path: &Path, data_size: u32, sample_bytes: u64) {
        let chunk = |name: &[u8; 4], size: u32| [&name[..], &size.to_le_bytes()].concat();
        let format = [
            &1u16.to_le_bytes()[..], // PCM
            &1u16.to_le_bytes(),     // channels
            &24_000u32.to_le_bytes(),
            &48_000u32.to_le_bytes(), // bytes per second
            &2u16.to_le_bytes(),      // block align
            &16u16.to_le_bytes(),     // bits per sample
        ]
        .concat();
        let header = [
            chunk(b"RIFF", 4088 + data_size),
            b"WAVE".to_vec(),
            chunk(b"JUNK", 28),
            vec![0; 28],
            chunk(b"fmt ", 16),
            format,
            chunk(b"FLLR", 4008),
            vec![0; 4008],
            chunk(b"data", data_size),
        ]
        .concat();
        assert_eq!(header.len(), 4096);
        std::fs::write(path, header).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_len(4096 + sample_bytes).unwrap();
    }

    /// A memo recorded on the phone is the row the desktop's recorder makes
    /// (so every device lists, plays and syncs it), also with the chunks iOS
    /// puts before the samples. No document shows a memo, and still the lock,
    /// which deletes the inline photo here, keeps its row and its file.
    #[test]
    fn an_audio_memo_row_has_the_desktops_shape() {
        let (dir, engine) = unlocked_engine();
        let entry = engine.create_entry("one".to_string(), None).unwrap();
        let source = dir.path().join("recording");
        write_ios_wav(&source, 96_000, 96_000);
        let stamp = {
            // A new entry is pending already.
            let conn = engine.state.lock().unwrap();
            db::mark_entry_synced(&conn, &entry, 1).unwrap();
            assert_eq!(db::count_pending_entries(&conn).unwrap(), 0);
            db::get_entry(&conn, &entry).unwrap().unwrap().updated_at
        };

        let memo = engine
            .attach_audio_memo(entry.clone(), source.to_string_lossy().into_owned())
            .unwrap();
        assert_eq!(memo.file_type, "audio/wav");
        assert_eq!(memo.insertion_mode, "attached");
        assert!(memo.file_name.ends_with(".wav"), "{}", memo.file_name);
        assert_eq!(memo.duration_seconds, Some(2.0));
        {
            let conn = engine.state.lock().unwrap();
            assert_eq!(
                db::list_pending_entry_ids(&conn).unwrap(),
                std::slice::from_ref(&entry)
            );
            let marked = db::get_entry(&conn, &entry).unwrap().unwrap();
            assert!(marked.updated_at > stamp, "the entry's stamp did not move");
        }

        attach_photo(&engine, dir.path(), &entry);
        engine.lock().unwrap();
        engine.unlock("password12".to_string()).unwrap();
        assert_eq!(
            engine.list_entry_media(entry).unwrap(),
            std::slice::from_ref(&memo)
        );
        let stored = engine.media_preview(memo.id).unwrap().file_path.unwrap();
        assert!(
            std::fs::read(stored).unwrap() == std::fs::read(&source).unwrap(),
            "the stored memo is not the recording"
        );
    }

    /// An entry the list does not show readably refuses a memo with the entry
    /// read's own error, whatever the file is, so the answer never reveals the
    /// entry. A listed one refuses what is no finished memo. Nothing is left
    /// of a refused memo, nor of one that fails after its row was written: the
    /// phone tries again with the same file.
    #[test]
    fn attach_audio_memo_refuses_hidden_entries_and_what_is_no_memo() {
        let (dir, engine) = unlocked_engine();
        let add = |title: &str| engine.create_entry(title.to_string(), None).unwrap();
        let (listed, locked) = (add("listed"), add("locked"));
        let (invisible, trashed) = (add("invisible"), add("trashed"));
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(locked.clone(), true).unwrap();
        engine.lock_second_lock();
        engine
            .open_invisible_vault("vault-a-pw".to_string())
            .unwrap();
        engine.set_entry_invisible(invisible.clone(), true).unwrap();
        engine.close_invisible_vault();
        engine.trash_entry(trashed.clone()).unwrap();

        let limit = super::MEMO_MAX_BYTES;
        let source = |name: &str| dir.path().join(name);
        write_ios_wav(&source("memo"), 96_000, 96_000);
        write_ios_wav(&source("unclosed"), 0, 96_000);
        write_ios_wav(&source("oversized"), 96_000, limit + 1 - 4096);
        std::fs::write(source("photo"), png()).unwrap();
        let attach = |entry: &str, name: &str| {
            let path = source(name).to_string_lossy().into_owned();
            engine.attach_audio_memo(entry.to_string(), path).map(drop)
        };

        for show_existence in ["false", "true"] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                crate::SHOW_EXISTENCE_SETTING,
                show_existence,
            )
            .unwrap();
            for (entry, what) in [
                (&locked, "locked"),
                (&invisible, "invisible"),
                (&trashed, "trashed"),
            ] {
                let entry_read = engine.get_entry(entry.clone()).map(drop);
                assert!(entry_read.is_err(), "{what}");
                for name in ["memo", "oversized", "photo", "no such file"] {
                    assert_eq!(
                        format!("{:?}", attach(entry, name)),
                        format!("{entry_read:?}"),
                        "{what}, {name}, show existence {show_existence}"
                    );
                }
            }
        }
        let oversized = attach(&listed, "oversized");
        assert!(
            matches!(
                oversized,
                Err(MemloreError::MediaTooLarge { limit_bytes }) if limit_bytes == limit as i64
            ),
            "{oversized:?}"
        );
        for name in ["unclosed", "photo"] {
            let refused = attach(&listed, name);
            assert!(
                matches!(refused, Err(MemloreError::Format { .. })),
                "{name}: {refused:?}"
            );
        }
        // The entry cannot be marked pending, which comes after the row.
        let trigger = "CREATE TRIGGER refuse BEFORE INSERT ON sync_state
                       BEGIN SELECT RAISE(ABORT, 'refused'); END";
        let conn = engine.state.lock().unwrap();
        conn.execute_batch(trigger).unwrap();
        drop(conn);
        let failed = attach(&listed, "memo");
        assert!(matches!(failed, Err(MemloreError::Io { .. })), "{failed:?}");

        assert_eq!(db::count_media(&engine.state.lock().unwrap()).unwrap(), 0);
        let files = std::fs::read_dir(dir.path().join("media")).map_or(0, Iterator::count);
        assert_eq!(files, 0, "a refused memo left a file");
    }

    /// A deleted memo leaves a tombstone and a pending entry, so that it goes on
    /// every device. Nothing else can be deleted this way: not an attached photo,
    /// not another entry's memo, and not one of a locked entry, which is refused
    /// with the entry read's own error.
    #[test]
    fn delete_audio_memo_deletes_a_memo_of_this_entry_and_nothing_else() {
        let (dir, engine) = unlocked_engine();
        let new_entry = |title: &str| engine.create_entry(title.to_string(), None).unwrap();
        let (entry, other, locked) = (new_entry("one"), new_entry("two"), new_entry("three"));
        let source = dir.path().join("recording");
        write_ios_wav(&source, 96_000, 96_000);
        let record = |entry: &str| {
            let path = source.to_string_lossy().into_owned();
            engine
                .attach_audio_memo(entry.to_string(), path)
                .unwrap()
                .id
        };
        let (memo, others, lockeds) = (record(&entry), record(&other), record(&locked));
        let photo = attach_photo(&engine, dir.path(), &entry);
        engine
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        engine.set_entry_locked(locked.clone(), true).unwrap();
        engine.lock_second_lock();
        {
            let conn = engine.state.lock().unwrap();
            db::update_media_insertion_mode_db(&conn, &photo, "attached").unwrap();
            db::mark_entry_synced(&conn, &entry, 1).unwrap();
        }
        let delete = |entry: &str, media: &str| {
            let deleted = engine.delete_audio_memo(entry.to_string(), media.to_string());
            format!("{deleted:?}")
        };
        // The stored file, and whether the item left a tombstone.
        let stored = |id: &str| {
            let conn = engine.state.lock().unwrap();
            let file = db::get_media(&conn, id).unwrap().map(|m| m.storage_path);
            (file, db::media_tombstone_exists(&conn, id).unwrap())
        };
        let not_found = format!("{:?}", Err::<(), _>(MemloreError::NotFound));

        for (id, what) in [
            (&photo, "a photo"),
            (&others, "another entry's memo"),
            (&lockeds, "a locked entry's memo under this entry"),
        ] {
            assert_eq!(delete(&entry, id), not_found, "{what}");
        }
        for show_existence in ["false", "true"] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                crate::SHOW_EXISTENCE_SETTING,
                show_existence,
            )
            .unwrap();
            let entry_read = engine.get_entry(locked.clone()).map(drop);
            assert!(entry_read.is_err());
            assert_eq!(delete(&locked, &lockeds), format!("{entry_read:?}"));
        }
        for id in [&memo, &photo, &others, &lockeds] {
            let (file, tombstone) = stored(id);
            assert!(Path::new(&file.expect("the row is gone")).is_file());
            assert!(!tombstone, "a refused delete left a tombstone");
        }

        let file = stored(&memo).0.unwrap();
        assert_eq!(delete(&entry, &memo), "Ok(())");
        assert_eq!(stored(&memo), (None, true));
        assert!(!Path::new(&file).exists(), "the file stayed");
        let pending = db::list_pending_entry_ids(&engine.state.lock().unwrap()).unwrap();
        assert!(pending.contains(&entry), "no sync carries the tombstone");
        assert_eq!(delete(&entry, &memo), not_found, "deleted twice");
    }

    /// Video compression "off" must reach the phone, which still gets
    /// Standard's preset for a clip over the cap.
    #[test]
    fn ingest_policy_tells_video_compression_off_from_a_mode() {
        let (_dir, engine) = unlocked_engine();
        for (mode, compress, preset) in [
            ("off", false, "AVAssetExportPreset960x540"),
            ("aggressive", true, "AVAssetExportPreset640x480"),
        ] {
            db::set_setting(
                &engine.state.lock().unwrap(),
                "video_compression_mode",
                mode,
            )
            .unwrap();
            let policy = engine.media_ingest_policy().unwrap();
            assert_eq!(policy.video_compress, compress, "{mode}");
            assert_eq!(policy.video_preset.as_deref(), Some(preset), "{mode}");
        }
    }

    /// Only media attached this session, inline, on the given entry and
    /// absent from its stored document is deleted. Each survivor here fails
    /// exactly one of those conditions; an undecodable document keeps
    /// everything.
    #[test]
    fn remove_unreferenced_media_never_deletes_synced_attached_or_referenced_media() {
        let (dir, engine) = unlocked_engine();
        let new_entry = |title: &str| engine.create_entry(title.to_string(), None).unwrap();
        let attach = |entry: &str| attach_photo(&engine, dir.path(), entry);
        let (entry, other, broken) = (new_entry("one"), new_entry("two"), new_entry("three"));

        let unreferenced = attach(&entry);
        let referenced = attach(&entry);
        let attached = attach(&entry);
        let elsewhere = attach(&other);
        let in_broken = attach(&broken);
        let synced = "synced-media".to_string();
        {
            let conn = engine.state.lock().unwrap();
            db::update_media_insertion_mode_db(&conn, &attached, "attached").unwrap();
            db::insert_synced_media(
                &conn,
                &synced,
                &entry,
                "peer.png",
                "image/png",
                "peer-device/media/synced-media",
                Some(5),
                0,
                1,
                "inline",
                None,
                None,
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
            db::save_entry_content(&conn, &broken, b"not a yjs document", "", "").unwrap();
        }
        save_body_with_media(&engine, &entry, &[(&referenced, "image")]);
        let gone = stored_files(&engine, &unreferenced).unwrap();
        assert_files(&gone, true, "before the removal");

        let ids = [
            &unreferenced,
            &referenced,
            &attached,
            &elsewhere,
            &in_broken,
            &synced,
        ];
        let remove = |entry: &str| {
            engine
                .remove_unreferenced_media(entry.to_string(), ids.map(String::clone).to_vec())
                .unwrap()
        };
        assert_eq!(remove(&entry), 1);
        assert_eq!(remove(&broken), 0, "the document does not decode");

        assert_eq!(stored_files(&engine, &unreferenced), None);
        assert_files(&gone, false, "after the removal");
        for (id, what) in [
            (&referenced, "referenced"),
            (&attached, "attached"),
            (&elsewhere, "of another entry"),
            (&in_broken, "in an undecodable document"),
        ] {
            let files = stored_files(&engine, id).unwrap_or_else(|| panic!("{what}: row deleted"));
            assert_files(&files, true, what);
        }
        assert!(
            db::media_exists(&engine.state.lock().unwrap(), &synced).unwrap(),
            "the synced row was deleted"
        );
    }

    /// A photo attached just before a lock whose node was never saved does
    /// not outlive the session; one the saved document shows does, and is no
    /// longer this session's to remove.
    #[test]
    fn lock_sweeps_media_attached_this_session_that_no_saved_document_references() {
        let (dir, engine) = unlocked_engine();
        let entry = engine.create_entry("one".to_string(), None).unwrap();
        let relock = || {
            engine.lock().unwrap();
            engine.unlock("password12".to_string()).unwrap();
        };

        let unsaved = attach_photo(&engine, dir.path(), &entry);
        let files = stored_files(&engine, &unsaved).unwrap();
        assert_files(&files, true, "before the lock");
        relock();
        assert_eq!(stored_files(&engine, &unsaved), None, "the row stayed");
        assert_files(&files, false, "after the lock");

        let saved = attach_photo(&engine, dir.path(), &entry);
        save_body_with_media(&engine, &entry, &[(&saved, "image")]);
        relock();
        let files = stored_files(&engine, &saved).expect("the referenced row was swept");
        assert_files(&files, true, "referenced");

        // The editor merges its saves, so empty the stored body directly.
        db::save_entry_content(&engine.state.lock().unwrap(), &entry, &[], "", "").unwrap();
        let removed = engine.remove_unreferenced_media(entry, vec![saved.clone()]);
        assert_eq!(removed.unwrap(), 0, "media of an earlier session");
        assert!(stored_files(&engine, &saved).is_some());
    }

    /// The engine keeps the extension of an imported attachment, whatever it is.
    #[test]
    fn a_sweep_deletes_temporary_files_and_no_attachment_named_part() {
        let (_dir, engine) = unlocked_engine();
        let entry = engine.create_entry("one".to_string(), None).unwrap();
        let media_dir = engine.media_dir();
        std::fs::create_dir_all(&media_dir).unwrap();
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let stored = media_dir.join(format!("{id}.part"));
        std::fs::write(&stored, "clip").unwrap();
        db::insert_imported_media(
            &engine.state.lock().unwrap(),
            id,
            &entry,
            "clip.part",
            "application/octet-stream",
            &stored.to_string_lossy(),
            Some(4),
            "inline",
        )
        .unwrap();
        let leave_temporary_files = || {
            for name in [
                format!("{id}.png.part"),
                format!("{id}.thumb.jpg.part"),
                format!("{id}.file.cloudcopy"),
                format!("7C9E6679-7425-40DE-944B-E07FC1F90AE7.{id}.thumb.cloudcopy"),
            ] {
                std::fs::write(media_dir.join(name), "temporary").unwrap();
            }
            let staging = engine.import_staging_dir();
            std::fs::create_dir(&staging).unwrap();
            std::fs::write(staging.join("1.png"), "temporary").unwrap();
        };

        // An attachment named like the old copy of a fetch stays as well.
        let other = "1f8fad5b-d9cb-469f-a165-70867728950e.cloudcopy".to_string();
        std::fs::write(media_dir.join(&other), "clip").unwrap();
        let files_in = |dir: &Path| {
            let mut files = files_in(dir);
            files.sort();
            files
        };
        let kept = [format!("{id}.part"), other];

        leave_temporary_files();
        engine.lock().unwrap();
        assert_eq!(files_in(&media_dir), kept, "a lock");
        leave_temporary_files();
        engine.unlock("password12".to_string()).unwrap();
        assert_eq!(files_in(&media_dir), kept, "an unlock");
        let row = db::get_media(&engine.state.lock().unwrap(), id).unwrap();
        assert!(Path::new(&row.unwrap().storage_path).is_file());
    }

    /// The device folder the fixtures' media come from.
    const PEER: &str = "peer-device";

    /// A phone vault connected to an iCloud folder, and one entry in it.
    struct CloudFixture {
        phone: Arc<MemloreEngine>,
        access: Arc<FolderStub>,
        entry: String,
        cloud: tempfile::TempDir,
        dir: tempfile::TempDir,
    }

    impl CloudFixture {
        /// Take [`serial`] first.
        fn new() -> Self {
            let cloud = tempfile::TempDir::new().unwrap();
            let dir = tempfile::TempDir::new().unwrap();
            let (phone, access) = phone_at(dir.path());
            access.answer(ready(cloud.path()));
            phone.icloud_connect().unwrap();
            // As its first sync leaves it.
            db::set_sync_catchup_complete(&phone.state.lock().unwrap(), true).unwrap();
            let entry = phone.create_entry("Media".to_string(), None).unwrap();
            Self {
                phone,
                access,
                entry,
                cloud,
                dir,
            }
        }

        /// A row as a pull leaves it: in the cloud, nothing on the phone.
        fn pulled_row(&self, id: &str, file_name: &str, cloud_path: &str) {
            db::insert_synced_media(
                &self.phone.state.lock().unwrap(),
                id,
                &self.entry,
                file_name,
                "image/png",
                cloud_path,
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

        /// [`Self::pulled_row`] of [`PEER`]'s media `id`, whose sealed
        /// original and thumbnail are in the folder.
        fn cloud_media(&self, id: &str, file_name: &str, original: &[u8], thumbnail: &[u8]) {
            self.pulled_row(id, file_name, &format!("{PEER}/media/{id}"));
            let folder = self.sealed("");
            std::fs::create_dir_all(&folder).unwrap();
            let keys = self.phone.key_state.snapshot_for_engine().unwrap();
            for (name, bytes) in [
                (id.to_string(), original),
                (format!("{id}.thumb"), thumbnail),
            ] {
                let sealed = encrypt_media_bytes(&keys, bytes).unwrap();
                std::fs::write(folder.join(name), sealed).unwrap();
            }
        }

        /// The sealed original of [`PEER`]'s media `id`.
        fn sealed(&self, id: &str) -> std::path::PathBuf {
            let generation =
                db::get_sync_recovery_generation(&self.phone.state.lock().unwrap()).unwrap();
            self.cloud
                .path()
                .join(format!("generations/g-{generation}/{PEER}/media/{id}"))
        }

        fn fetch_file(&self, id: &str) -> Result<super::MediaFileFfi, MemloreError> {
            Arc::clone(&self.phone).fetch_media_file(id.to_string())
        }

        fn fetch_thumbnail(&self, id: &str) -> Result<Option<String>, MemloreError> {
            Arc::clone(&self.phone).fetch_media_thumbnail(id.to_string())
        }

        /// The names in the media folder, sorted.
        fn media_files(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.dir.path().join("media"))
                .map(|items| {
                    items
                        .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            names
        }
    }

    /// Two attached files of the same name (the desktop caches both at
    /// `media/<file_name>`, so the second overwrites the first) keep their
    /// own cache files, and so do their thumbnails. An extension a peer
    /// chose never makes the cache file one of the temporary names an
    /// unlock deletes. An id that is not one safe path component is refused
    /// before anything is asked for or written.
    #[test]
    fn two_cloud_media_with_the_same_file_name_keep_separate_cache_files() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        let media = [
            ("media-one", "Scan.PDF", "media-one.pdf"),
            ("media-two", "Scan.PDF", "media-two.pdf"),
            ("media-three", "Scan.part", "media-three.bin"),
        ];
        for (id, file_name, _) in media {
            let thumbnail = format!("{id} thumbnail");
            fixture.cloud_media(id, file_name, id.as_bytes(), thumbnail.as_bytes());
        }
        for (id, file_name, cache_name) in media {
            let file = fixture.fetch_file(id).unwrap();
            assert_eq!(file.file_name, file_name);
            assert!(Path::new(&file.path).ends_with(cache_name), "{file:?}");
            assert!(fixture.fetch_thumbnail(id).unwrap().is_some());
        }
        fixture.phone.lock().unwrap();
        fixture.phone.unlock("password12".to_string()).unwrap();
        let copies = fixture.access.prepare_files();
        for (id, _, _) in media {
            let file = fixture.fetch_file(id).unwrap();
            assert_eq!(std::fs::read(file.path).unwrap(), id.as_bytes());
            let thumbnail = fixture.fetch_thumbnail(id).unwrap().unwrap();
            assert_eq!(
                std::fs::read_to_string(thumbnail).unwrap(),
                format!("{id} thumbnail")
            );
        }
        assert_eq!(fixture.access.prepare_files(), copies, "fetched twice");

        // Every file of the phone, the media folder and its parents included.
        let files = || {
            cloud_tree(fixture.dir.path())
                .into_keys()
                .collect::<Vec<_>>()
        };
        let before = files();
        for (id, cloud_path) in [
            ("safe-media-id", "../media/safe-media-id"),
            ("safe-media-id-2", "/media/safe-media-id-2"),
            ("..evil", "peer-device/media/..evil"),
            ("../evil", "peer-device/media/../evil"),
        ] {
            fixture.pulled_row(id, "photo.png", cloud_path);
            let file = fixture.fetch_file(id).map(drop);
            let thumbnail = fixture.fetch_thumbnail(id).map(drop);
            for refused in [file, thumbnail] {
                assert!(
                    matches!(refused, Err(MemloreError::MediaUnavailable)),
                    "{cloud_path}: {refused:?}"
                );
            }
        }
        assert_eq!(fixture.access.prepare_files(), copies, "asked for a file");
        assert_eq!(files(), before, "a refused fetch wrote a file");
    }

    /// Security: a fetch that is still waiting for iCloud when the vault
    /// locks is refused with `Locked` at once, before iCloud answers. The
    /// answer that arrives after the lock leaves nothing behind. One whose
    /// entry is hidden meanwhile (the second lock) is refused by the gate
    /// after the download, before anything is decrypted: `witness` is a hard
    /// link to the `.part` file, so it keeps any plaintext written there.
    /// Neither leaves a file or a stored path.
    #[test]
    fn a_lock_during_a_fetch_leaves_no_file_and_no_path() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        let phone = &fixture.phone;
        phone
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        phone.set_entry_locked(fixture.entry.clone(), true).unwrap();
        fixture.cloud_media("held-media", "photo.png", b"original", b"thumbnail");
        let witness = fixture.dir.path().join("witness");
        let media_dir = fixture.dir.path().join("media");
        std::fs::create_dir_all(&media_dir).unwrap();

        for vault_lock in [true, false] {
            for thumbnail in [false, true] {
                let case = format!("vault lock {vault_lock}, thumbnail {thumbnail}");
                assert!(phone
                    .unlock_second_lock(SECOND_LOCK_PASSWORD.to_string())
                    .unwrap());
                std::fs::write(&witness, b"untouched").unwrap();
                let part = if thumbnail {
                    "held-media.thumb.jpg.part"
                } else {
                    "held-media.png.part"
                };
                std::fs::hard_link(&witness, media_dir.join(part)).unwrap();
                let (prepares, copies) =
                    (fixture.access.prepares(), fixture.access.prepare_files());
                // Not ready at first: the folder is prepared once, then the
                // retry is the copy that is held.
                fixture.access.answer_files(&[FileReadyFfi::NotReady]);
                std::thread::scope(|threads| {
                    // Dropped by a failed assert too, so the test never hangs.
                    let release = fixture.access.hold_next_copy();
                    let fetch = threads.spawn(|| {
                        if thumbnail {
                            fixture.fetch_thumbnail("held-media").map(drop)
                        } else {
                            fixture.fetch_file("held-media").map(drop)
                        }
                    });
                    wait_until(&case, || {
                        fetch.is_finished() || fixture.access.prepare_files() == copies + 2
                    });
                    if vault_lock {
                        phone.lock().unwrap();
                        // Before the held answer is released.
                        wait_until(&case, || fetch.is_finished());
                        let refused = fetch.join().unwrap();
                        assert!(
                            matches!(refused, Err(MemloreError::Locked)),
                            "{case}: {refused:?}"
                        );
                        release.send(()).unwrap();
                    } else {
                        phone.lock_second_lock();
                        release.send(()).unwrap();
                        let refused = fetch.join().unwrap();
                        assert!(
                            matches!(refused, Err(MemloreError::NotFound)),
                            "{case}: {refused:?}"
                        );
                    }
                });
                assert_eq!(fixture.access.prepares(), prepares + 1, "{case}");
                wait_until(&case, || phone.media_fetches.running().is_empty());
                assert_eq!(fixture.media_files(), Vec::<String>::new(), "{case}");
                assert_eq!(
                    std::fs::read(&witness).unwrap(),
                    b"untouched",
                    "{case}: plaintext was written"
                );
                if vault_lock {
                    phone.unlock("password12".to_string()).unwrap();
                }
                let row = db::get_media(&phone.state.lock().unwrap(), "held-media")
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (row.storage_path.as_str(), row.thumbnail_path),
                    ("", None),
                    "{case}"
                );
            }
        }
    }

    /// Security: `lock()` waits for a fetch that is decrypting when it lands
    /// after the copy is ready, too late for its abort. The `.part` file is
    /// a FIFO, so the write of the plaintext stays unfinished until the test
    /// reads it: the lock must not sweep (its step before the key clear)
    /// until then. The key is held until it has, so the fetch cannot finish
    /// first: it is refused, and no file and no path stay.
    #[cfg(unix)]
    #[test]
    fn a_lock_after_the_copy_is_ready_writes_no_plaintext() {
        use std::io::{Read, Write};

        let _serial = serial();
        let fixture = CloudFixture::new();
        let phone = &fixture.phone;
        // More than a pipe holds.
        let original = vec![b'p'; 1024 * 1024];
        fixture.cloud_media("ready-media", "photo.png", &original, b"thumbnail");
        let part = fixture.dir.path().join("media/ready-media.png.part");
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&part).status();
        assert!(made.unwrap().success(), "mkfifo");
        // Open for both, so no open of it waits for the other end.
        let pipe = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&part)
            .unwrap();

        let (swept_early, refused) = std::thread::scope(|threads| {
            let fetch = threads.spawn(|| {
                let fetched = fixture.fetch_file("ready-media").map(drop);
                // Ends the read below if the fetch never got to its write.
                (&pipe).write_all(b"!").unwrap();
                fetched
            });
            let mut first = [0];
            (&pipe).read_exact(&mut first).unwrap();
            assert_eq!(&first, b"p", "the fetch ended before its write");
            let swept_early = phone.key_state.with_key(|_| {
                threads.spawn(|| phone.lock().unwrap());
                std::thread::sleep(Duration::from_millis(200));
                let swept_early = !part.exists();
                (&pipe)
                    .read_exact(&mut vec![0; original.len() - 1])
                    .unwrap();
                wait_until("the lock's sweep", || !part.exists());
                Ok(swept_early)
            });
            (swept_early.unwrap(), fetch.join().unwrap())
        });
        assert!(!swept_early, "the lock went on during the plaintext write");
        assert!(matches!(refused, Err(MemloreError::Locked)), "{refused:?}");
        assert_eq!(fixture.media_files(), Vec::<String>::new());
        phone.unlock("password12".to_string()).unwrap();
        let row = db::get_media(&phone.state.lock().unwrap(), "ready-media")
            .unwrap()
            .unwrap();
        assert_eq!((row.storage_path.as_str(), row.thumbnail_path), ("", None));
    }

    /// `lock()` aborts the media fetches before it waits for a transfer: an
    /// export that waits for an attachment ends with that fetch, and not only
    /// at the end of the wait. So does one that starts the fetch of
    /// another attachment after that abort. (The same one again would wait for
    /// iCloud's answer to the first: look at the control before a retry.)
    #[test]
    fn a_lock_does_not_wait_for_the_media_fetch_of_a_transfer() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        let phone = &fixture.phone;
        for id in ["held-media", "next-media"] {
            fixture.cloud_media(id, "photo.png", b"original", b"thumbnail");
        }
        let copies = fixture.access.prepare_files();
        std::thread::scope(|threads| {
            // Dropped by a failed assert too, so the test never hangs.
            let release = fixture.access.hold_next_copy();
            let transfer = threads.spawn(|| {
                phone.run_transfer(TransferKind::Export, Arc::new(Unwatched), |_, _| {
                    let held = fixture.fetch_file("held-media");
                    assert!(held.is_err(), "the lock did not end the fetch");
                    let next = fixture.fetch_file("next-media");
                    next.map(drop).map_err(|e| e.to_string())
                })
            });
            wait_until("the fetch", || {
                transfer.is_finished() || fixture.access.prepare_files() > copies
            });
            let started = Instant::now();
            phone.lock().unwrap();
            let waited = started.elapsed();
            drop(release);
            let ended = transfer.join().unwrap();
            assert!(waited < TRANSFER_CANCEL_WAIT / 2, "waited {waited:?}");
            assert!(!phone.key_state.is_initialized().unwrap());
            // The second fetch may have been faster than its abort.
            assert!(
                matches!(ended, Ok(()) | Err(MemloreError::Locked)),
                "{ended:?}"
            );
        });
    }

    /// An attachment that only a peer has is in the export when it is fetched,
    /// also at the second try, and is counted when it is not wanted or the cloud
    /// folder is gone.
    #[test]
    fn an_export_fetches_or_counts_what_is_not_on_the_phone() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        fixture.cloud_media("peer-media", "photo.png", b"original", b"thumbnail");
        let out = tempfile::TempDir::new().unwrap();
        let export = |fetch_missing: bool| {
            let copies = fixture.access.prepare_files();
            let watch = Arc::new(Unwatched);
            let result = export_to(&fixture.phone, out.path(), fetch_missing, watch).unwrap();
            assert_eq!((result.entries, result.attachments), (1, 1));
            (result, fixture.access.prepare_files() - copies)
        };

        let preview = fixture.phone.export_preview().unwrap();
        assert_eq!((preview.missing, preview.can_fetch_missing), (1, true));
        let (result, copies) = export(false);
        assert_eq!((result.missing, copies), (1, 0), "not wanted");

        let away = fixture.cloud.path().with_extension("away");
        std::fs::rename(fixture.cloud.path(), &away).unwrap();
        fixture.access.answer(FolderPrepareFfi::Gone);
        let (result, copies) = export(true);
        std::fs::rename(&away, fixture.cloud.path()).unwrap();
        fixture.access.answer(ready(fixture.cloud.path()));
        assert_eq!((result.missing, copies), (1, 2), "no cloud folder");

        // The whole first try.
        fixture.access.answer_files(&[FileReadyFfi::NotReady; 2]);
        let (result, copies) = export(true);
        assert_eq!((result.missing, copies), (0, 3), "fetched");

        let desktop = DesktopRole::first_launch();
        desktop.create_vault("password34");
        desktop.import(&out.path().join(result.file_name));
        let media = db::get_media(&desktop.state.lock().unwrap(), "peer-media");
        let media = media.unwrap().expect("no attachment in the export");
        assert_eq!(media.entry_id, fixture.entry);
        assert_eq!(std::fs::read(media.storage_path).unwrap(), b"original");
    }

    /// Whatever stops an export while it waits for an attachment: it ends with
    /// that error, asks for nothing more, and leaves no part of the file.
    #[test]
    fn an_export_stopped_in_the_middle_leaves_no_file() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        let phone = &fixture.phone;
        fixture.cloud_media("held-media", "photo.png", b"original", b"thumbnail");
        fixture.cloud_media("next-media", "photo.png", b"original", b"thumbnail");
        phone
            .set_second_lock_password(SECOND_LOCK_PASSWORD.to_string())
            .unwrap();
        let sealed = fixture.sealed("held-media");
        let away = fixture.dir.path().join("away");
        let out = tempfile::TempDir::new().unwrap();
        let lock: fn(&MemloreEngine) = |phone| phone.lock().unwrap();
        for (stop, what, error) in [
            (
                MemloreEngine::cancel_transfer as fn(&MemloreEngine),
                "a cancel",
                "TransferCancelled",
            ),
            (MemloreEngine::lock_second_lock, "a re-lock", "Locked"),
            (
                MemloreEngine::close_invisible_vault,
                "a closed vault",
                "Locked",
            ),
            (lock, "a lock", "Locked"),
        ] {
            let password = SECOND_LOCK_PASSWORD.to_string();
            assert!(phone.unlock_second_lock(password).unwrap());
            phone
                .open_invisible_vault("vault-a-pw".to_string())
                .unwrap();
            let copies = fixture.access.prepare_files();
            let stopped = std::thread::scope(|threads| {
                let release = fixture.access.hold_next_copy();
                let export =
                    threads.spawn(|| export_to(phone, out.path(), true, Arc::new(Unwatched)));
                wait_until(what, || {
                    export.is_finished() || fixture.access.prepare_files() > copies
                });
                assert_eq!(files_in(out.path()).len(), 1, "{what}: not in the middle");
                // The fetch fails after the stop.
                std::fs::rename(&sealed, &away).unwrap();
                stop(phone);
                drop(release);
                export.join().unwrap()
            });
            assert_eq!(format!("{stopped:?}"), format!("Err({error})"), "{what}");
            assert_eq!(files_in(out.path()), Vec::<String>::new(), "{what}");
            assert_eq!(fixture.access.prepare_files(), copies + 1, "{what}");
            std::fs::rename(&away, &sealed).unwrap();
            if !phone.key_state.is_initialized().unwrap() {
                phone.unlock("password12".to_string()).unwrap();
            }
        }
    }

    /// The fetches of an export go over the cache limit: what makes room must not
    /// be an attachment whose turn has not come.
    #[test]
    fn an_export_over_the_cache_limit_keeps_what_it_has_not_written() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        let conn = || fixture.phone.state.lock().unwrap();
        // In the order of the export; the last one is here.
        for id in ["media-1", "media-2", "media-3", "media-4"] {
            fixture.cloud_media(id, "photo.png", id.as_bytes(), b"thumbnail");
        }
        fixture.fetch_file("media-4").unwrap();
        let limit = db::MIN_MEDIA_CACHE_MAX_BYTES;
        db::set_media_cache_max_bytes(&conn(), limit).unwrap();
        let sql = "UPDATE media SET file_size = ?1, sort_order = substr(id, 7), \
                   last_accessed_at = last_accessed_at - 60";
        conn().execute(sql, [limit / 2 + 1]).unwrap();

        let out = tempfile::TempDir::new().unwrap();
        let result = export_to(&fixture.phone, out.path(), true, Arc::new(Unwatched)).unwrap();
        assert_eq!((result.attachments, result.missing), (4, 0));
        assert!(db::sum_evictable_cache_bytes(&conn()).unwrap() <= limit);
        assert_eq!(fixture.media_files().len(), 1, "files over the limit stay");
    }

    /// Refused before anything is fetched or written.
    #[test]
    fn an_export_without_room_is_refused() {
        let _serial = serial();
        let fixture = CloudFixture::new();
        // 16 TB, in attachments that a zip can hold.
        for n in 0..4000 {
            let id = format!("media-{n}");
            fixture.pulled_row(&id, "clip.mp4", &format!("{PEER}/media/{id}"));
        }
        let sql = "UPDATE media SET file_size = 4000000000";
        fixture
            .phone
            .state
            .lock()
            .unwrap()
            .execute(sql, [])
            .unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let refused = export_to(&fixture.phone, out.path(), true, Arc::new(Unwatched));
        assert!(
            matches!(refused, Err(MemloreError::NotEnoughSpace)),
            "{refused:?}"
        );
        assert_eq!(files_in(out.path()), Vec::<String>::new());
        assert_eq!(fixture.access.prepare_files(), 0);
    }

    /// Wait up to 10 s for `done`.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}: timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

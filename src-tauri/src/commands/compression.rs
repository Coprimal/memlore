//! Background video-compression worker.
//!
//! Videos are inserted immediately (original copied in, `media` row created with
//! `awaiting_compression = 1` so the ORIGINAL is held out of cloud upload), then
//! this worker transcodes them off the UI path via `crate::video_backend`, swaps the
//! smaller `.mp4` in, clears the hold, and emits `media:compressed` so the editor
//! re-resolves the swapped file. Mirrors `SyncScheduler`'s worker shape (a
//! detached tokio task + a cancel flag); jobs arrive over an unbounded channel.
//!
//! A resume sweep after every unlock re-enqueues any row still
//! `awaiting_compression = 1` (interrupted by a crash / app close
//! mid-transcode), so the hold can never strand a video off both the local
//! player refresh and cloud sync. It cannot run at startup: the vault is still
//! locked then and `AppState` holds an empty placeholder database.
//!
//! The clip being transcoded is named in a crash marker file
//! ([`CRASH_MARKER_FILE`]). A marker left by an earlier process means the app
//! died during that transcode, so the sweep releases the original for upload
//! instead of retrying it: a clip that kills the app must not do so at every
//! unlock.

use crate::utils::video_compression::VideoCompressionMode;
use crate::{AppState, EncryptionKeyState};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Listener, Manager, Runtime};
use tokio::sync::mpsc;

/// Frontend event fired after a successful background compression swap.
pub const MEDIA_COMPRESSED_EVENT: &str = "media:compressed";

/// File in the app data dir that holds the media id of the clip being
/// transcoded, and nothing else. It exists only while a transcode runs, so one
/// found by a later process means the app died during it.
const CRASH_MARKER_FILE: &str = "compression-in-progress";

/// Payload for [`MEDIA_COMPRESSED_EVENT`]. `new_local_path` is the swapped-in
/// (smaller) file; the frontend invalidates its media-id cache and re-resolves.
#[derive(Debug, Clone, Serialize)]
pub struct MediaCompressed {
    pub media_id: String,
    pub new_local_path: String,
    /// Size of the compressed file that replaced the original.
    pub file_size: i64,
    /// Size of the original before compression (for a "saved X" toast).
    pub original_size: i64,
}

/// A unit of background video-compression work.
#[derive(Debug, Clone)]
pub struct CompressionJob {
    pub media_id: String,
    pub src_path: PathBuf,
    pub mode: VideoCompressionMode,
}

/// Managed handle for enqueuing background video-compression jobs. Held in
/// Tauri managed state; the ingest commands push jobs via [`enqueue`].
pub struct CompressionQueue {
    tx: mpsc::UnboundedSender<CompressionJob>,
    jobs: Arc<JobTracker>,
}

/// What this process is compressing, shared by the queue handle and the worker.
struct JobTracker {
    /// Media ids queued or running in this process. The guard also covers every
    /// access to the marker file. Lock order: the DB first, then this.
    active: Mutex<HashSet<String>>,
    cancel: AtomicBool,
    crash_marker: PathBuf,
}

impl JobTracker {
    fn lock_active(&self) -> MutexGuard<'_, HashSet<String>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write the crash marker for a job about to run. `false` once the app is
    /// quitting: the job must not start, and its row stays held for the next
    /// unlock.
    fn begin(&self, media_id: &str) -> bool {
        let _active = self.lock_active();
        if self.cancel.load(Ordering::Relaxed) {
            return false;
        }
        if let Err(e) = std::fs::write(&self.crash_marker, media_id) {
            log::warn!("compression: could not write the crash marker: {e}");
        }
        true
    }

    fn clear_marker(&self) {
        let _active = self.lock_active();
        remove_crash_marker(&self.crash_marker);
    }

    /// The job is over and its outcome committed. Must come after the commit:
    /// a sweep that still sees the row held must also see the job as active.
    fn finish(&self, media_id: &str) {
        self.lock_active().remove(media_id);
    }
}

fn remove_crash_marker(path: &Path) {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("compression: could not remove the crash marker: {e}");
        }
        _ => {}
    }
}

/// The media id in the crash marker. `None` when there is no marker, or when it
/// is unreadable or not a media id (a UUID).
fn read_crash_marker(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    uuid::Uuid::parse_str(&raw).ok().map(|id| id.to_string())
}

impl CompressionQueue {
    fn new(crash_marker: PathBuf) -> (Self, mpsc::UnboundedReceiver<CompressionJob>) {
        let (tx, rx) = mpsc::unbounded_channel::<CompressionJob>();
        let jobs = Arc::new(JobTracker {
            active: Mutex::new(HashSet::new()),
            cancel: AtomicBool::new(false),
            crash_marker,
        });
        (Self { tx, jobs }, rx)
    }

    /// Start the worker task and run the resume sweep on every `app:unlocked`,
    /// which each unlock command emits once the real database and the keys are
    /// in place. The sweep runs in the background, after the temp-folder rescue
    /// (`import_media_rescue`). Returns immediately; the loop runs until
    /// `stop()` or the channel closes.
    pub fn start<R: Runtime>(app: AppHandle<R>, data_dir: &Path) -> Arc<Self> {
        crate::video_backend::prepare_temp_dir(data_dir);
        let (queue, rx) = Self::new(data_dir.join(CRASH_MARKER_FILE));
        let app_for_task = app.clone();
        let jobs = Arc::clone(&queue.jobs);
        tauri::async_runtime::spawn(async move {
            run_loop(app_for_task, rx, jobs).await;
        });
        let queue = Arc::new(queue);
        let queue_for_unlock = Arc::clone(&queue);
        let app_for_unlock = app.clone();
        let media_dir = data_dir.join("media");
        app.listen("app:unlocked", move |_event| {
            let queue = Arc::clone(&queue_for_unlock);
            let app = app_for_unlock.clone();
            let media_dir = media_dir.clone();
            tauri::async_runtime::spawn_blocking(move || {
                use crate::commands::import_media_rescue as rescue;
                let state = app.state::<AppState>();
                // Before the sweep: a job keeps the source path it was queued
                // with, and writes its result beside that source.
                let moved = rescue::rescue_after_unlock(&state, &app.state(), &media_dir);
                queue.resume_pending(&app);
                rescue::delete_rescued_sources(
                    &state,
                    &moved,
                    crate::app_identity::APP_IDENTIFIER,
                    crate::commands::import::is_vault_on_disk,
                );
            });
        });
        queue
    }

    /// Enqueue a job. Non-blocking; only fails if the worker task has stopped.
    /// A clip already queued or running is not queued twice.
    pub fn enqueue(&self, job: CompressionJob) {
        if !self.jobs.lock_active().insert(job.media_id.clone()) {
            return;
        }
        if let Err(e) = self.tx.send(job) {
            log::warn!("compression queue: enqueue failed (worker stopped): {e}");
            self.jobs.finish(&e.0.media_id);
        }
    }

    /// Stop the worker because the app is quitting: no further job starts, and
    /// the crash marker goes, because a clean quit is not a crash. The row of a
    /// job cut off by the quit stays held, so the next unlock retries it.
    /// Idempotent.
    pub fn stop(&self) {
        self.jobs.cancel.store(true, Ordering::Relaxed);
        self.jobs.clear_marker();
    }

    /// Run the resume sweep on the unlocked vault. Best-effort: errors are
    /// logged, never fatal to the unlock.
    fn resume_pending<R: Runtime>(&self, app: &AppHandle<R>) {
        // While locked, `AppState` may hold the empty placeholder: sweeping it
        // would drop the crash marker without releasing its clip.
        if !app
            .state::<EncryptionKeyState>()
            .is_initialized()
            .unwrap_or(false)
        {
            return;
        }
        match app.state::<AppState>().lock() {
            Ok(conn) => self.resume(&conn),
            Err(e) => log::warn!("compression resume: lock failed: {e}"),
        }
    }

    /// Deal with every row still `awaiting_compression = 1` that this process
    /// is not already working on: the one named by the crash marker keeps its
    /// original, which becomes uploadable; the others are compressed again.
    fn resume(&self, conn: &Connection) {
        let held = match crate::db::queries::list_media_ids_awaiting_compression(conn) {
            Ok(ids) => ids,
            Err(e) => {
                log::warn!("compression resume: list failed: {e}");
                return;
            }
        };
        let retry = {
            let active = self.jobs.lock_active();
            let marker = read_crash_marker(&self.jobs.crash_marker);
            let marker_is_ours = marker.as_ref().is_some_and(|id| active.contains(id));
            // Rows this process is working on are not leftovers.
            let (crashed, retry): (Vec<String>, Vec<String>) = held
                .into_iter()
                .filter(|id| !active.contains(id))
                .partition(|id| Some(id) == marker.as_ref());
            let mut released = true;
            for id in &crashed {
                match crate::db::queries::set_media_awaiting_compression(conn, id, false) {
                    Ok(()) => log::warn!(
                        "compression resume: the app died while compressing {id}; \
                         keeping the original"
                    ),
                    Err(e) => {
                        log::warn!("compression resume: release failed for {id}: {e}");
                        released = false;
                    }
                }
            }
            // A failed release keeps the marker, so the next sweep tries again.
            // But the next job to run overwrites the marker: that clip is still
            // held, so a later sweep then retries it instead of releasing it.
            if released && !marker_is_ours {
                remove_crash_marker(&self.jobs.crash_marker);
            }
            retry
        };
        if retry.is_empty() {
            return;
        }
        log::info!(
            "compression resume: re-enqueuing {} interrupted job(s)",
            retry.len()
        );
        let mode = crate::commands::media::resolve_video_compression_mode(conn);
        for id in retry {
            if let Ok(Some(m)) = crate::db::get_media(conn, &id) {
                self.enqueue(CompressionJob {
                    media_id: m.id,
                    src_path: PathBuf::from(m.storage_path),
                    mode,
                });
            }
        }
    }
}

async fn run_loop<R: Runtime>(
    app: AppHandle<R>,
    mut rx: mpsc::UnboundedReceiver<CompressionJob>,
    jobs: Arc<JobTracker>,
) {
    while let Some(job) = rx.recv().await {
        if !jobs.begin(&job.media_id) {
            break;
        }
        let media_id = job.media_id.clone();
        process_job(&app, job, &jobs).await;
        jobs.finish(&media_id);
    }
}

async fn process_job<R: Runtime>(app: &AppHandle<R>, job: CompressionJob, jobs: &JobTracker) {
    let CompressionJob {
        media_id,
        src_path,
        mode,
    } = job;

    // Heavy transcode runs off the lock (its own spawn_blocking inside).
    let transcoded = crate::commands::media::transcode_video_to_temp(&src_path, mode).await;
    jobs.clear_marker();

    let state = app.state::<AppState>();
    let result = {
        let conn = match state.lock() {
            Ok(c) => c,
            Err(e) => {
                log::warn!("compression: lock failed for {media_id}: {e}");
                return;
            }
        };
        commit_compression_swap(&conn, &media_id, &src_path, transcoded)
    };

    match result {
        Ok(Some(payload)) => {
            log::info!(
                "compression: {media_id} compressed -> {} ({} bytes)",
                payload.new_local_path,
                payload.file_size
            );
            let _ = app.emit(MEDIA_COMPRESSED_EVENT, payload);
        }
        Ok(None) => {
            log::info!(
                "compression: {media_id} not swapped (no size win / off / unsupported / deleted)"
            );
        }
        Err(e) => log::warn!("compression: swap failed for {media_id}: {e}"),
    }
}

/// `<dest>.part`: a transcode on its way into the media dir. No media row ever
/// points at one.
fn part_path(dest: &Path) -> PathBuf {
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    PathBuf::from(part)
}

/// Put the transcode `tmp` at `dest` all or nothing: for an `.mp4` source,
/// `dest` is the only original, so it must survive a full disk, a quit or a
/// crash mid-copy. `copy` is a parameter so a test can make it fail.
fn install_transcode(
    tmp: &Path,
    dest: &Path,
    copy: impl FnOnce(&Path, &Path) -> std::io::Result<u64>,
) -> std::io::Result<()> {
    let part = part_path(dest);
    let installed = copy(tmp, &part)
        // Opened for writing: Windows cannot flush a read-only handle.
        .and_then(|_| std::fs::OpenOptions::new().write(true).open(&part))
        .and_then(|file| file.sync_all())
        .and_then(|()| std::fs::rename(&part, dest));
    if installed.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    installed
}

/// Commit the outcome of a transcode attempt (pure over conn + fs, testable):
///
/// * `Some(tmp)` — a strictly-smaller `.mp4` exists: copy it into the media dir
///   as `{media_id}.mp4`, repoint + resize the row and clear the hold, delete
///   the original, and return the swap payload.
/// * `None` — no size win / failure / pass-through: just clear the upload hold
///   so the ORIGINAL becomes uploadable; return `None` (no swap, no event).
///
/// A row that is gone, no longer held (deleted during the transcode, or already
/// compressed) or on another file than `src_path` gets nothing: the transcode is deleted, so no copy of a
/// deleted video stays behind.
pub(crate) fn commit_compression_swap(
    conn: &Connection,
    media_id: &str,
    src_path: &Path,
    transcoded: Option<PathBuf>,
) -> Result<Option<MediaCompressed>, String> {
    let new_name = format!("{media_id}.mp4");
    let new_path = src_path.with_file_name(&new_name);
    // Left by a crash mid-copy; this attempt may not write one of its own.
    let _ = std::fs::remove_file(part_path(&new_path));

    let still_held = crate::db::queries::list_media_ids_awaiting_compression(conn)
        .map(|ids| ids.iter().any(|id| id == media_id))
        .map_err(|e| e.to_string());
    if !matches!(still_held, Ok(true)) {
        if let Some(tmp) = transcoded {
            let _ = std::fs::remove_file(tmp);
        }
        return still_held.map(|_| None);
    }

    // The temp-folder rescue of a second unlock moved the original meanwhile.
    // The outcome is about the old path, so the row stays held and the next
    // sweep compresses the file it points at now.
    let row = crate::db::get_media(conn, media_id).map_err(|e| e.to_string());
    if !matches!(&row, Ok(Some(row)) if Path::new(&row.storage_path) == src_path) {
        if let Some(tmp) = transcoded {
            let _ = std::fs::remove_file(tmp);
        }
        return row.map(|_| None);
    }

    match transcoded {
        Some(tmp) => {
            // Original size for the "saved X" toast — read before we delete it.
            let original_size = std::fs::metadata(src_path)
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            let installed = install_transcode(&tmp, &new_path, |from, to| std::fs::copy(from, to));
            let _ = std::fs::remove_file(&tmp);
            installed.map_err(|e| e.to_string())?;
            let file_size = std::fs::metadata(&new_path)
                .map(|m| m.len() as i64)
                .map_err(|e| e.to_string())?;
            crate::db::queries::update_media_after_compression(
                conn,
                media_id,
                &new_path.to_string_lossy(),
                &new_name,
                "video/mp4",
                file_size,
            )
            .map_err(|e| e.to_string())?;
            // Remove the original now that the row points at the compressed file.
            if new_path != src_path {
                let _ = std::fs::remove_file(src_path);
            }
            Ok(Some(MediaCompressed {
                media_id: media_id.to_string(),
                new_local_path: new_path.to_string_lossy().into_owned(),
                file_size,
                original_size,
            }))
        }
        None => {
            crate::db::queries::set_media_awaiting_compression(conn, media_id, false)
                .map_err(|e| e.to_string())?;
            Ok(None)
        }
    }
}

/// Whether this machine can transcode videos: `"available"`,
/// `"needs_codec_download"` or `"unavailable"`. Global (no per-source check)
/// and cached. `(async)` keeps it off the main thread: the first call starts
/// Media Foundation on Windows, and on Linux it scans the GStreamer plugins,
/// which can take seconds.
#[tauri::command(async)]
pub fn get_video_transcode_availability() -> crate::video_backend::TranscodeAvailability {
    crate::video_backend::transcode_availability()
}

/// Frontend event with the progress of [`download_openh264`], a whole percent.
pub const OPENH264_PROGRESS_EVENT: &str = "openh264:download-progress";

/// Cisco's OpenH264 library on this computer, or `null` where Memlore does not
/// offer it (every OS but Linux).
#[tauri::command(async)]
pub fn get_openh264_status() -> Option<crate::video_backend::CodecDownload> {
    crate::video_backend::codec_download_status()
}

/// Downloads the library from Cisco. Only ever called from the button in
/// Settings, which is the user's consent. An error is a short code.
#[tauri::command]
pub async fn download_openh264<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    crate::video_backend::download_codec(|percent| {
        let _ = app.emit(OPENH264_PROGRESS_EVENT, percent);
    })
    .await
    .map_err(String::from)
}

#[tauri::command]
pub async fn remove_openh264() -> Result<(), String> {
    crate::video_backend::remove_codec()
        .await
        .map_err(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use tempfile::TempDir;

    fn setup() -> (Connection, String, TempDir) {
        let conn = Connection::open_in_memory().unwrap();
        db::schema::migrate(&conn).unwrap();
        let jid = db::create_journal(&conn, "J", None).unwrap().id;
        let eid = db::create_entry(
            &conn,
            db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;
        let dir = TempDir::new().unwrap();
        (conn, eid, dir)
    }

    /// A media row created via the shared ingest path, held awaiting compression.
    fn make_held_video(conn: &Connection, media_dir: &Path, eid: &str) -> (String, PathBuf) {
        let fake = b"original video bytes, larger than the transcode".to_vec();
        let res = crate::commands::media::save_media_to_media_dir(
            conn, media_dir, eid, &fake, "mov", "inline",
        )
        .unwrap();
        db::queries::set_media_awaiting_compression(conn, &res.media_id, true).unwrap();
        (res.media_id, PathBuf::from(res.local_path))
    }

    #[test]
    fn swap_with_smaller_output_repoints_row_and_clears_hold() {
        let (conn, eid, dir) = setup();
        let (media_id, src_path) = make_held_video(&conn, dir.path(), &eid);
        assert!(src_path.exists());

        // Fabricate a "transcoded" temp file that is smaller than the original.
        let tmp = dir.path().join("transcoded-tmp.mp4");
        std::fs::write(&tmp, b"tiny").unwrap();

        let payload = commit_compression_swap(&conn, &media_id, &src_path, Some(tmp.clone()))
            .unwrap()
            .expect("swap emits a payload");

        // Row now points at {media_id}.mp4 with the new size + type, hold cleared.
        let m = db::get_media(&conn, &media_id).unwrap().unwrap();
        assert_eq!(m.file_type, "video/mp4");
        assert_eq!(m.file_name, format!("{media_id}.mp4"));
        assert_eq!(m.file_size, Some(4));
        assert!(m.storage_path.ends_with(&format!("{media_id}.mp4")));
        assert_eq!(payload.media_id, media_id);
        assert_eq!(payload.file_size, 4);
        assert!(
            payload.original_size >= 47,
            "original_size captured before delete"
        );
        assert!(db::queries::is_media_compressed(&conn, &media_id).unwrap());

        // New file exists, temp consumed, original removed, hold cleared.
        assert!(Path::new(&m.storage_path).exists());
        assert!(!tmp.exists());
        assert!(!src_path.exists(), "original removed after swap");
        assert!(db::queries::list_pending_uploads(&conn)
            .unwrap()
            .iter()
            .any(|p| p.id == media_id));
    }

    /// A second unlock moved the clip out of the temp folder during the
    /// transcode. Neither outcome may touch the row, or the original at its new
    /// place would be orphaned or uploaded uncompressed.
    #[test]
    fn clip_moved_during_the_transcode_is_left_for_the_next_sweep() {
        for compressed in [true, false] {
            let (conn, eid, dir) = setup();
            let (id, moved) = make_held_video(&conn, dir.path(), &eid);
            let old = TempDir::new().unwrap();
            let src = old.path().join("clip.mov");
            let tmp = dir.path().join("transcode.tmp");
            std::fs::write(&tmp, b"small").unwrap();
            let before = format!("{:?}", db::get_media(&conn, &id).unwrap());

            let result =
                commit_compression_swap(&conn, &id, &src, compressed.then(|| tmp.clone())).unwrap();

            assert!(result.is_none());
            assert_eq!(
                format!("{:?}", db::get_media(&conn, &id).unwrap()),
                before,
                "compressed={compressed}"
            );
            assert!(moved.exists());
            assert_eq!(
                db::queries::list_media_ids_awaiting_compression(&conn).unwrap(),
                [id]
            );
            assert!(!compressed || !tmp.exists());
            assert_eq!(std::fs::read_dir(old.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn no_win_clears_hold_without_swapping() {
        let (conn, eid, dir) = setup();
        let (media_id, src_path) = make_held_video(&conn, dir.path(), &eid);
        let before = db::get_media(&conn, &media_id)
            .unwrap()
            .unwrap()
            .storage_path;

        let out = commit_compression_swap(&conn, &media_id, &src_path, None).unwrap();
        assert!(out.is_none(), "no swap → no payload");

        let m = db::get_media(&conn, &media_id).unwrap().unwrap();
        assert_eq!(m.storage_path, before, "original path unchanged");
        assert!(src_path.exists(), "original kept");
        // Hold cleared → uploadable again.
        assert!(db::queries::list_pending_uploads(&conn)
            .unwrap()
            .iter()
            .any(|p| p.id == media_id));
    }

    /// For an `.mp4` source the destination is the only original.
    #[test]
    fn failed_copy_leaves_the_mp4_original_untouched() {
        let dir = TempDir::new().unwrap();
        let tmp = dir.path().join("transcoded-tmp.mp4");
        std::fs::write(&tmp, b"tiny").unwrap();
        let original = dir.path().join("clip.mp4");
        std::fs::write(&original, b"the only original").unwrap();
        let part = dir.path().join("clip.mp4.part");

        let disk_full = |_: &Path, to: &Path| {
            std::fs::write(to, b"ti")?;
            Err(std::io::Error::other("disk full"))
        };
        assert!(install_transcode(&tmp, &original, disk_full).is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"the only original");
        assert!(!part.exists());

        // Left by a crash mid-copy: must not break or leak into the next swap.
        std::fs::write(&part, b"longer than the transcode").unwrap();
        install_transcode(&tmp, &original, |from, to| std::fs::copy(from, to)).unwrap();
        assert_eq!(std::fs::read(&original).unwrap(), b"tiny");
        assert!(!part.exists());
    }

    #[test]
    fn clip_deleted_during_the_transcode_leaves_no_file() {
        let (conn, eid, dir) = setup();
        let media_dir = dir.path().join("media");
        let (media_id, src_path) = make_held_video(&conn, &media_dir, &eid);
        let tmp = dir.path().join("transcoded-tmp.mp4");
        std::fs::write(&tmp, b"tiny").unwrap();
        db::delete_media(&conn, &media_id).unwrap();
        std::fs::remove_file(&src_path).unwrap();

        let out = commit_compression_swap(&conn, &media_id, &src_path, Some(tmp.clone()));

        assert_eq!(std::fs::read_dir(&media_dir).unwrap().count(), 0);
        assert!(!tmp.exists());
        assert!(out.unwrap().is_none());
    }

    fn is_uploadable(conn: &Connection, media_id: &str) -> bool {
        db::queries::list_pending_uploads(conn)
            .unwrap()
            .iter()
            .any(|m| m.id == media_id)
    }

    fn queued_ids(rx: &mut mpsc::UnboundedReceiver<CompressionJob>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|job| job.media_id)
            .collect()
    }

    /// A clip left held by a previous run. The vault is still locked when the
    /// queue starts, so only a sweep after unlock can see the row. The "off"
    /// mode makes the worker release the clip without a real transcode.
    #[test]
    fn clip_held_by_a_previous_run_is_processed_after_unlock() {
        use crate::test_support::mock_app::mock_app;

        let (vault, eid, dir) = setup();
        db::set_setting(&vault, "video_compression_mode", "off").unwrap();
        let (media_id, _) = make_held_video(&vault, dir.path(), &eid);

        let app = mock_app();
        let queue = CompressionQueue::start(app.handle().clone(), dir.path());
        let state = app.state::<AppState>();
        state.set_connection(vault).unwrap();
        app.state::<crate::EncryptionKeyState>()
            .set_key(zeroize::Zeroizing::new([7u8; 32]))
            .unwrap();
        assert!(
            !is_uploadable(&state.lock().unwrap(), &media_id),
            "the sweep at start only saw the locked placeholder"
        );

        app.emit("app:unlocked", ()).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !is_uploadable(&state.lock().unwrap(), &media_id) {
            assert!(
                std::time::Instant::now() < deadline,
                "the held clip was never picked up after unlock"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        queue.stop();
    }

    #[test]
    fn resume_releases_the_clip_that_was_running_when_the_app_died() {
        let (conn, eid, dir) = setup();
        let (crashed, src_path) = make_held_video(&conn, dir.path(), &eid);
        let (waiting, _) = make_held_video(&conn, dir.path(), &eid);
        let marker = dir.path().join(CRASH_MARKER_FILE);
        std::fs::write(&marker, &crashed).unwrap();
        let (queue, mut rx) = CompressionQueue::new(marker.clone());

        queue.resume(&conn);

        assert_eq!(queued_ids(&mut rx), [waiting.clone()], "not retried");
        assert!(is_uploadable(&conn, &crashed), "the original syncs");
        assert!(src_path.exists(), "the original is kept");
        assert!(!is_uploadable(&conn, &waiting));
        assert!(!marker.exists());
    }

    #[test]
    fn resume_ignores_and_removes_a_garbage_marker() {
        let garbage: [&[u8]; 3] = [b"", b"../../etc/passwd", &[0xff, 0xfe, 0x00]];
        for bytes in garbage {
            let (conn, eid, dir) = setup();
            let (media_id, _) = make_held_video(&conn, dir.path(), &eid);
            let marker = dir.path().join(CRASH_MARKER_FILE);
            std::fs::write(&marker, bytes).unwrap();
            let (queue, mut rx) = CompressionQueue::new(marker.clone());

            queue.resume(&conn);

            assert_eq!(queued_ids(&mut rx), [media_id.clone()], "{bytes:?}");
            assert!(!is_uploadable(&conn, &media_id), "{bytes:?}");
            assert!(!marker.exists(), "{bytes:?}");
        }
    }

    /// Lock and unlock while one clip is transcoding and one is queued: the
    /// marker is this process's own, not a crash, and nothing is queued twice.
    #[test]
    fn second_unlock_leaves_queued_and_running_clips_alone() {
        let (conn, eid, dir) = setup();
        let (running, _) = make_held_video(&conn, dir.path(), &eid);
        let (queued, _) = make_held_video(&conn, dir.path(), &eid);
        let (queue, mut rx) = CompressionQueue::new(dir.path().join(CRASH_MARKER_FILE));
        queue.resume(&conn);
        assert_eq!(queued_ids(&mut rx), [running.clone(), queued.clone()]);
        assert!(queue.jobs.begin(&running));

        queue.resume(&conn);

        assert!(queued_ids(&mut rx).is_empty(), "nothing is queued twice");
        assert!(!is_uploadable(&conn, &running), "still transcoding");
        assert!(queue.jobs.crash_marker.exists());
    }

    #[test]
    fn clean_quit_mid_transcode_is_retried_not_released() {
        let (conn, eid, dir) = setup();
        let (media_id, _) = make_held_video(&conn, dir.path(), &eid);
        let marker = dir.path().join(CRASH_MARKER_FILE);
        let (queue, _rx) = CompressionQueue::new(marker.clone());
        queue.resume(&conn);
        assert!(queue.jobs.begin(&media_id));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), media_id);

        queue.stop();

        assert!(!marker.exists(), "a clean quit is not a crash");
        assert!(!queue.jobs.begin(&media_id), "no new job while quitting");
        assert!(!marker.exists());

        let (next_run, mut rx) = CompressionQueue::new(marker);
        next_run.resume(&conn);
        assert_eq!(queued_ids(&mut rx), [media_id.clone()]);
        assert!(!is_uploadable(&conn, &media_id));
    }

    #[test]
    fn media_compressed_payload_serializes() {
        let json = serde_json::to_string(&MediaCompressed {
            media_id: "m1".into(),
            new_local_path: "/media/m1.mp4".into(),
            file_size: 42,
            original_size: 100,
        })
        .unwrap();
        assert!(json.contains("\"media_id\":\"m1\""));
        assert!(json.contains("\"file_size\":42"));
        assert!(json.contains("\"original_size\":100"));
    }
}

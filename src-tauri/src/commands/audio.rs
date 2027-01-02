//! The microphone and the voice memo commands.
//!
//! # Architecture
//!
//! - [`MicrophoneSlot`] - only one owner (a voice memo or a dictation) has the
//!   microphone at a time.
//! - [`Capture`] - one running recording: its own sample buffer, and the thread
//!   that owns the `cpal::Stream` for its entire lifetime.
//! - [`Recorder`] - the voice memo that is being recorded.
//!
//! # Commands
//!
//! | Command | Sync/Async | Description |
//! |---------|-----------|-------------|
//! | `start_recording` | async | Waits for the permission, opens mic, spawns recording thread, returns session ID |
//! | `stop_recording`  | sync | Signals thread to stop, joins it, writes WAV to temp file |
//! | `save_audio_memo` | async | Reads WAV bytes, calls `save_media_to_media_dir`, inserts DB row |

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use tauri::{Manager, State};

use crate::commands::media::{save_media_to_media_dir, PickImageResult};
use crate::AppState;

/// Maximum number of mono i16 samples retained in memory.
///
/// At 48 000 Hz this corresponds to ~30 minutes of audio (~174 MB).
/// Once the buffer hits this limit the data callback silently discards new
/// samples. `stop_recording` still writes the captured audio — the recording
/// just stops growing rather than crashing the process with an OOM.
const MAX_SAMPLES: usize = 48_000 * 60 * 30;

/// How long a device may take to open.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// The recorder dialog has a message of its own for it.
const NOT_ALLOWED: &str = "Microphone not allowed";

pub(super) type Samples = Arc<Mutex<Vec<i16>>>;

// ---------------------------------------------------------------------------
// The microphone
// ---------------------------------------------------------------------------

/// Tauri-managed state: whether somebody has the microphone.
#[derive(Default)]
pub struct MicrophoneSlot(Arc<AtomicBool>);

/// The right to use the microphone. Dropping it frees the slot.
pub struct MicrophoneGuard(Arc<AtomicBool>);

impl MicrophoneSlot {
    /// `None` when it is taken.
    pub fn reserve(&self) -> Option<MicrophoneGuard> {
        let taken = self.0.swap(true, Ordering::SeqCst);
        (!taken).then(|| MicrophoneGuard(Arc::clone(&self.0)))
    }
}

impl Drop for MicrophoneGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// A running recording of the default input device. Dropping it closes the
/// device.
///
/// `cpal::Stream` is not `Send` on macOS: Core Audio wants it created and
/// destroyed on one thread. So a thread of its own builds the stream, waits and
/// drops it.
pub struct Capture {
    samples: Samples,
    sample_rate: u32,
    /// The thread ends when the sender is dropped. `None` once it has ended.
    thread: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
    _slot: MicrophoneGuard,
}

impl Capture {
    /// At the first use this waits until the user has answered the system's
    /// question, so never call it on the main thread.
    pub fn start(slot: MicrophoneGuard) -> Result<Self, String> {
        Self::start_if_allowed(slot, is_microphone_allowed, open_default_input)
    }

    /// For a caller that has asked [`is_microphone_allowed`] itself.
    pub fn open(slot: MicrophoneGuard) -> Result<Self, String> {
        Self::start_with(slot, open_default_input)
    }

    /// `is_allowed` takes as long as the user does: only the device has a deadline.
    fn start_if_allowed<S>(
        slot: MicrophoneGuard,
        is_allowed: impl FnOnce() -> bool,
        open: impl FnOnce(Samples) -> Result<(S, u32), String> + Send + 'static,
    ) -> Result<Self, String> {
        if !is_allowed() {
            return Err(NOT_ALLOWED.to_string());
        }
        Self::start_with(slot, open)
    }

    /// `open` runs on the capture thread. It returns the sample rate and the
    /// stream, which writes to the buffer until it is dropped on that thread.
    pub(super) fn start_with<S>(
        slot: MicrophoneGuard,
        open: impl FnOnce(Samples) -> Result<(S, u32), String> + Send + 'static,
    ) -> Result<Self, String> {
        let samples = Samples::default();
        let buffer = Arc::clone(&samples);
        let (opened, result) = mpsc::sync_channel(1);
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || match open(buffer) {
            Ok((_stream, sample_rate)) => {
                let _ = opened.send(Ok(sample_rate));
                // Returns at once when the start was given up meanwhile.
                let _ = stopped.recv();
            }
            Err(e) => {
                let _ = opened.send(Err(e));
            }
        });
        let Ok(opened) = result.recv_timeout(START_TIMEOUT) else {
            // The device may still open: the slot stays taken until it is closed.
            drop(stop);
            std::thread::spawn(move || {
                let _ = thread.join();
                drop(slot);
            });
            return Err("Audio recording thread timed out during startup".to_string());
        };
        let sample_rate = opened?;
        Ok(Self {
            samples,
            sample_rate,
            thread: Some((stop, thread)),
            _slot: slot,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn samples(&self) -> MutexGuard<'_, Vec<i16>> {
        self.samples.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the mono samples that have arrived since the last call.
    pub fn drain(&self) -> Vec<i16> {
        std::mem::take(&mut *self.samples())
    }

    /// Closes the device and takes the remaining samples. The slot is free only
    /// after that.
    pub fn stop(mut self) -> Vec<i16> {
        self.close();
        self.drain()
    }

    fn close(&mut self) {
        if let Some((stop, thread)) = self.thread.take() {
            drop(stop);
            let _ = thread.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.close();
    }
}

/// macOS opens no device before its question is answered, and delivers only silence
/// after a refusal. The other systems ask nothing. Never call it on the main thread: it
/// waits for the user's answer.
pub fn is_microphone_allowed() -> bool {
    #[cfg(target_os = "macos")]
    return crate::macos::microphone::is_allowed();
    #[cfg(not(target_os = "macos"))]
    true
}

fn open_default_input(samples: Samples) -> Result<(cpal::Stream, u32), String> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or_else(|| "No audio input device available".to_string())?;
    let supported_config = device
        .default_input_config()
        .map_err(|e| format!("Could not get input config: {e}"))?;
    let config: cpal::StreamConfig = supported_config.clone().into();
    let channels = config.channels as usize;
    let stream = match supported_config.sample_format() {
        cpal::SampleFormat::I16 => build_input_stream_i16(&device, &config, samples, channels),
        cpal::SampleFormat::F32 => build_input_stream_f32(&device, &config, samples, channels),
        cpal::SampleFormat::U16 => build_input_stream_u16(&device, &config, samples, channels),
        other => Err(format!("Unsupported sample format: {other:?}")),
    }?;
    stream
        .play()
        .map_err(|e| format!("Stream play error: {e}"))?;
    Ok((stream, config.sample_rate.0))
}

/// Tauri-managed state: the voice memo being recorded.
#[derive(Default)]
pub struct Recorder(Mutex<Recording>);

#[derive(Default)]
struct Recording {
    /// With its session id.
    memo: Option<(String, Capture)>,
    /// How many pages are gone, see `discard`.
    lost_pages: u64,
}

impl Recorder {
    fn lock(&self) -> MutexGuard<'_, Recording> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lost_pages(&self) -> u64 {
        self.lock().lost_pages
    }

    /// Keeps the started memo and returns its session id. `lost_pages` is from
    /// before the start: when the page went away meanwhile, nobody could end the
    /// memo, so it is thrown away.
    fn keep(&self, capture: Capture, lost_pages: u64) -> Result<String, String> {
        let mut recording = self.lock();
        if recording.lost_pages != lost_pages {
            return Err("The page that started the recording is gone".to_string());
        }
        let session_id = uuid::Uuid::new_v4().to_string();
        recording.memo = Some((session_id.clone(), capture));
        Ok(session_id)
    }

    /// Ends the memo being recorded or started, if any, and throws it away: for a
    /// page that is gone, and the session id with it, and for a lock. Returns at
    /// once: it runs on the thread of the window, and a device can hang while it
    /// closes. The microphone is free when it is closed, or once the device of a
    /// memo being started has opened.
    pub(crate) fn discard(&self) {
        let memo = {
            let mut recording = self.lock();
            recording.lost_pages += 1;
            recording.memo.take()
        };
        if memo.is_some() {
            std::thread::spawn(move || drop(memo));
        }
    }
}

// ---------------------------------------------------------------------------
// Result type returned by stop_recording.
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StopRecordingResult {
    pub temp_path: String,
    pub duration_seconds: f64,
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Start recording from the default input device.
///
/// Returns the session UUID that must be passed to `stop_recording`.
#[tauri::command]
pub async fn start_recording(
    microphone: State<'_, MicrophoneSlot>,
    recorder: State<'_, Recorder>,
) -> Result<String, String> {
    let lost_pages = recorder.lost_pages();
    let slot = microphone
        .reserve()
        .ok_or_else(|| "Recording already in progress".to_string())?;
    // Now, not after the user has spoken.
    memo_dir()?;

    let capture = tauri::async_runtime::spawn_blocking(move || Capture::start(slot))
        .await
        .map_err(|e| e.to_string())??;
    recorder.keep(capture, lost_pages)
}

fn build_input_stream_i16(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buf: Arc<Mutex<Vec<i16>>>,
    channels: usize,
) -> Result<cpal::Stream, String> {
    device
        .build_input_stream(
            config,
            move |data: &[i16], _| {
                let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                if guard.len() >= MAX_SAMPLES {
                    return;
                }
                // Downmix to mono by averaging channels.
                for frame in data.chunks(channels) {
                    if guard.len() >= MAX_SAMPLES {
                        break;
                    }
                    let sum: i32 = frame.iter().map(|&s| s as i32).sum();
                    guard.push((sum / channels as i32) as i16);
                }
            },
            |err| log::error!("Audio stream error: {err}"),
            None,
        )
        .map_err(|e| format!("build_input_stream (i16): {e}"))
}

fn build_input_stream_u16(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buf: Arc<Mutex<Vec<i16>>>,
    channels: usize,
) -> Result<cpal::Stream, String> {
    device
        .build_input_stream(
            config,
            move |data: &[u16], _| {
                let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                if guard.len() >= MAX_SAMPLES {
                    return;
                }
                for frame in data.chunks(channels) {
                    if guard.len() >= MAX_SAMPLES {
                        break;
                    }
                    let sum: u32 = frame.iter().map(|&s| s as u32).sum();
                    // Convert u16 [0, 65535] average to i16 [-32768, 32767].
                    let mono_i16 = ((sum / channels as u32) as i32 - 32768) as i16;
                    guard.push(mono_i16);
                }
            },
            |err| log::error!("Audio stream error: {err}"),
            None,
        )
        .map_err(|e| format!("build_input_stream (u16): {e}"))
}

fn build_input_stream_f32(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    buf: Arc<Mutex<Vec<i16>>>,
    channels: usize,
) -> Result<cpal::Stream, String> {
    device
        .build_input_stream(
            config,
            move |data: &[f32], _| {
                let mut guard = buf.lock().unwrap_or_else(|p| p.into_inner());
                if guard.len() >= MAX_SAMPLES {
                    return;
                }
                for frame in data.chunks(channels) {
                    if guard.len() >= MAX_SAMPLES {
                        break;
                    }
                    let sum: f32 = frame.iter().sum();
                    let mono = sum / channels as f32;
                    // Clamp and convert f32 [-1, 1] to i16.
                    let sample =
                        (mono * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
                    guard.push(sample);
                }
            },
            |err| log::error!("Audio stream error: {err}"),
            None,
        )
        .map_err(|e| format!("build_input_stream (f32): {e}"))
}

/// Stop recording and write the captured audio to a temp WAV file.
///
/// `session_id` must match the UUID returned by `start_recording`.
/// Returns `{ temp_path, duration_seconds }`.
#[tauri::command]
pub fn stop_recording(
    session_id: String,
    recorder: State<'_, Recorder>,
) -> Result<StopRecordingResult, String> {
    let capture = {
        let mut recording = recorder.lock();
        match recording.memo.take() {
            None => return Err("No recording in progress".to_string()),
            Some((id, capture)) if id == session_id => capture,
            other => {
                recording.memo = other;
                return Err("Session ID mismatch".to_string());
            }
        }
    };
    let sample_rate = capture.sample_rate();
    let samples = capture.stop();

    let duration_seconds = samples.len() as f64 / sample_rate as f64;

    // Write WAV to a temp file.
    let temp_dir = memo_dir()?;
    let temp_name = format!("memlore_memo_{}.wav", uuid::Uuid::new_v4());
    let temp_path = temp_dir.join(&temp_name);

    crate::utils::audio::write_wav(&samples, sample_rate, 1, &temp_path)?;

    Ok(StopRecordingResult {
        temp_path: temp_path.to_string_lossy().into_owned(),
        duration_seconds,
    })
}

// ---------------------------------------------------------------------------
// Path-validation helpers for save_audio_memo
// ---------------------------------------------------------------------------

/// Where a recorded memo waits, unencrypted, until it is attached or discarded.
fn memo_dir() -> Result<PathBuf, String> {
    crate::video_backend::temp_dir()
        .ok_or_else(|| "No private folder for the recording".to_string())
}

/// Returns true only for filenames matching the exact pattern the app writes:
/// `memlore_memo_<UUID>.wav` where UUID is 8-4-4-4-12 lowercase hex.
///
/// This rejects path-traversal attempts, unexpected extensions, and any
/// file the app itself could not have created.
pub(crate) fn is_valid_audio_temp_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("memlore_memo_") else {
        return false;
    };
    let Some(uuid_part) = rest.strip_suffix(".wav") else {
        return false;
    };
    // Validate UUID format: 8-4-4-4-12 lowercase hex groups.
    let parts: Vec<&str> = uuid_part.split('-').collect();
    if parts.len() != 5 {
        return false;
    }
    let expected_lens: [usize; 5] = [8, 4, 4, 4, 12];
    parts.iter().zip(expected_lens.iter()).all(|(p, &len)| {
        p.len() == len && p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Checks that `bytes` starts with the RIFF/WAVE signature expected of a WAV file.
pub(crate) fn validate_wav_header(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 12 {
        return Err("File too small to be a valid WAV".to_string());
    }
    if &bytes[0..4] != b"RIFF" {
        return Err("Not a valid WAV file: missing RIFF header".to_string());
    }
    if &bytes[8..12] != b"WAVE" {
        return Err("Not a valid WAV file: missing WAVE marker".to_string());
    }
    Ok(())
}

/// Validates that `temp_path` is a safe, non-symlink WAV temp file inside `dir`
/// ([`memo_dir`]). Returns the canonicalized path on success.
fn validate_audio_temp_path(temp_path: &str, dir: &Path) -> Result<PathBuf, String> {
    let path = PathBuf::from(temp_path);

    // 1. Filename must match the app's own naming convention.
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid path: no filename".to_string())?;
    if !is_valid_audio_temp_filename(file_name) {
        return Err(
            "temp_path filename does not match expected memlore_memo_*.wav pattern".to_string(),
        );
    }

    // 2. Reject symlinks — a symlink inside the temp dir can point anywhere.
    let meta =
        std::fs::symlink_metadata(&path).map_err(|e| format!("Cannot stat temp_path: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("temp_path must not be a symlink".to_string());
    }

    // 3. Canonicalize and confirm the real path is still inside temp dir.
    //    On macOS /tmp is a symlink to /private/tmp — canonicalize both sides.
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve temp_path: {e}"))?;
    let temp_root = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    if !canonical.starts_with(&temp_root) {
        return Err("temp_path must be inside the folder for recordings".to_string());
    }

    Ok(canonical)
}

/// Persist a recorded WAV file as a media attachment on an entry.
///
/// Reads the WAV bytes from `temp_path`, passes them through
/// `save_media_to_media_dir` (which inserts the DB row and moves the file
/// into the app media directory), then deletes the temp file.
///
/// Returns the same `PickImageResult { media_id, local_path }` used by
/// image/video flows so the frontend can insert a uniform audio node.
#[tauri::command]
pub async fn save_audio_memo(
    entry_id: String,
    temp_path: String,
    duration_seconds: f64,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<PickImageResult, String> {
    // Validate filename pattern, reject symlinks, confirm path is inside temp dir.
    let path = validate_audio_temp_path(&temp_path, &memo_dir()?)?;

    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("read temp WAV: {e}"))?;

    // Validate WAV magic bytes before storing — prevents the temp-path from
    // being used as a local-file read primitive for non-audio data.
    validate_wav_header(&bytes)?;

    let media_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("media");

    // Acquire the DB lock, do all synchronous work, then *drop* the guard
    // before any subsequent `.await` — MutexGuard<Connection> is !Send and
    // Tauri requires the async command future to be Send.
    let result = {
        let conn = state.lock()?;
        save_audio_memo_impl(&conn, &media_dir, &entry_id, &bytes, duration_seconds)?
    };

    // Best-effort cleanup of the temp file — non-fatal if it fails.
    let _ = tokio::fs::remove_file(&path).await;

    Ok(result)
}

/// Synchronous (testable) DB + file half of `save_audio_memo`: stores the
/// WAV as an attached media row on `entry_id` and records its duration.
/// `save_media_to_media_dir` refuses an entry that is not live (Trash).
pub(crate) fn save_audio_memo_impl(
    conn: &rusqlite::Connection,
    media_dir: &Path,
    entry_id: &str,
    bytes: &[u8],
    duration_seconds: f64,
) -> Result<PickImageResult, String> {
    let media = save_media_to_media_dir(conn, media_dir, entry_id, bytes, "wav", "attached")?;
    crate::db::mark_entry_media_attached(conn, entry_id).map_err(|e| e.to_string())?;
    // Persist the recording duration so the UI can display "1:23 voice memo" labels.
    if duration_seconds > 0.0 {
        if let Err(e) = crate::db::update_media_duration(conn, &media.media_id, duration_seconds) {
            log::warn!("update_media_duration for {}: {e}", media.media_id);
        }
    }
    Ok(media)
}

/// Sample the most recent audio levels so the frontend can draw a live
/// waveform / VU-meter animation while recording. Returns `bucket_count`
/// floats in `[0.0, 1.0]`, where each float is the RMS amplitude of one
/// time bucket over the last ~100 ms of recording.
///
/// The buckets are ordered oldest → newest so the animation can grow from
/// left to right. Returns an empty vec when no samples have been captured
/// yet (idle or right after `start_recording`).
///
/// Polling cost is bounded: regardless of how long the user has been
/// recording, this command only reads the last 4800 samples (~100 ms @
/// 48 kHz) and returns `bucket_count` floats, so the IPC payload is tiny.
#[tauri::command]
pub fn get_recording_levels(
    recorder: State<'_, Recorder>,
    bucket_count: usize,
) -> Result<Vec<f32>, String> {
    if bucket_count == 0 || bucket_count > 256 {
        return Err("bucket_count must be in 1..=256".to_string());
    }
    // ~100 ms at 48 kHz — enough to capture syllable-level dynamics without
    // making the animation feel sluggish, and small enough that we don't
    // hold the samples lock for long.
    const WINDOW_SAMPLES: usize = 4_800;
    let recording = recorder.lock();
    let Some((_, capture)) = &recording.memo else {
        return Ok(Vec::new());
    };
    let samples = capture.samples();
    if samples.is_empty() {
        return Ok(Vec::new());
    }
    let len = samples.len();
    let start = len.saturating_sub(WINDOW_SAMPLES);
    let window = &samples[start..len];
    let bucket_size = window.len().div_ceil(bucket_count).max(1);

    let mut buckets = Vec::with_capacity(bucket_count);
    for chunk in window.chunks(bucket_size) {
        // RMS over the chunk, normalized to [0, 1] against i16 range.
        let sum_sq: f64 = chunk.iter().map(|&s| (s as f64).powi(2)).sum();
        let rms = (sum_sq / chunk.len() as f64).sqrt();
        buckets.push((rms / i16::MAX as f64) as f32);
    }
    // Right-pad with zeros if we have fewer chunks than buckets (very short
    // recording window). Keeps the frontend bar count stable.
    while buckets.len() < bucket_count {
        buckets.push(0.0);
    }
    Ok(buckets)
}

/// Read the bytes of a temp WAV file so the frontend can preview it via a Blob
/// URL. The temp dir is NOT in the Tauri asset protocol scope (only the app
/// data media dir is), so `convertFileSrc(tempPath)` cannot be used for the
/// preview <audio> element — we ship the bytes instead.
///
/// Validates path the same way `save_audio_memo` does to prevent arbitrary
/// file reads through this command.
#[tauri::command]
pub async fn read_audio_memo_bytes(temp_path: String) -> Result<Vec<u8>, String> {
    let path = validate_audio_temp_path(&temp_path, &memo_dir()?)?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("read temp WAV: {e}"))?;
    validate_wav_header(&bytes)?;
    Ok(bytes)
}

/// Delete a temp WAV file that the user chose to discard (Cancel in the
/// recorder modal). Best-effort — ignores "file not found" errors so calling
/// twice is safe.
#[tauri::command]
pub async fn discard_audio_memo(temp_path: String) -> Result<(), String> {
    let path = validate_audio_temp_path(&temp_path, &memo_dir()?)?;
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove temp WAV: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::db::schema::migrate;
    use tempfile::TempDir;

    fn setup_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrations");
        conn
    }

    /// Verify that `save_audio_memo` (the pure ingest path via
    /// `save_media_to_media_dir`) inserts a media row with file_type =
    /// "audio/wav".  We test the inner function directly to avoid Tauri state
    /// wiring in unit tests.
    #[test]
    fn save_audio_memo_inserts_media_row_with_audio_mime() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();

        let journal_id = db::create_journal(&conn, "Test Journal", None).unwrap().id;
        let entry_id = db::create_entry(
            &conn,
            db::CreateEntryParams {
                journal_id: &journal_id,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        // Build a minimal but valid WAV byte sequence using hound.
        let mut wav_bytes: Vec<u8> = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut wav_bytes);
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 22050,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(cursor, spec).expect("hound writer");
            writer.write_sample(0i16).unwrap();
            writer.finalize().unwrap();
        }

        let result =
            save_media_to_media_dir(&conn, dir.path(), &entry_id, &wav_bytes, "wav", "inline")
                .expect("save_media_to_media_dir failed");

        assert!(!result.media_id.is_empty(), "media_id must be non-empty");
        assert!(
            result.local_path.ends_with(".wav"),
            "local_path must end with .wav"
        );

        // Confirm the DB row has the correct file_type.
        let row: String = conn
            .query_row(
                "SELECT file_type FROM media WHERE id = ?1",
                rusqlite::params![result.media_id],
                |row| row.get(0),
            )
            .expect("media row not found");
        assert_eq!(row, "audio/wav");
    }

    // ── the microphone slot ─────────────────────────────────────────────────

    /// Stands in for a stream that delivers its last sample while it closes.
    struct FakeStream {
        samples: Samples,
        slot: Arc<MicrophoneSlot>,
        refused: Arc<AtomicBool>,
    }

    impl Drop for FakeStream {
        fn drop(&mut self) {
            let refused = self.slot.reserve().is_none();
            self.refused.store(refused, Ordering::SeqCst);
            self.samples.lock().unwrap().push(3);
        }
    }

    #[test]
    fn microphone_is_refused_until_the_samples_are_handed_over() {
        let slot = Arc::new(MicrophoneSlot::default());
        let refused = Arc::new(AtomicBool::new(false));
        let guard = slot.reserve().unwrap();
        assert!(slot.reserve().is_none(), "taken before the device opens");

        let (fake_slot, fake_refused) = (Arc::clone(&slot), Arc::clone(&refused));
        let capture = Capture::start_with(guard, move |samples| {
            samples.lock().unwrap().extend([1, 2]);
            let stream = FakeStream {
                samples,
                slot: fake_slot,
                refused: fake_refused,
            };
            Ok((stream, 48_000))
        })
        .unwrap();
        assert_eq!(capture.drain(), [1, 2]);
        assert!(slot.reserve().is_none());

        assert_eq!(capture.stop(), [3]);
        assert!(refused.load(Ordering::SeqCst), "free before the hand-over");
        assert!(slot.reserve().is_some());
    }

    #[test]
    fn failed_start_frees_the_microphone() {
        let slot = MicrophoneSlot::default();
        let start = Capture::start_with(slot.reserve().unwrap(), |_| {
            Err::<((), u32), _>("no device".to_string())
        });
        assert_eq!(start.err().as_deref(), Some("no device"));
        assert!(slot.reserve().is_some());
    }

    fn becomes_free(slot: &MicrophoneSlot) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if slot.reserve().is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    /// A lock discards the memo on the thread of the window.
    #[test]
    fn discard_does_not_wait_for_the_device_to_close() {
        struct SlowToClose(mpsc::Receiver<()>);
        impl Drop for SlowToClose {
            fn drop(&mut self) {
                let _ = self.0.recv_timeout(std::time::Duration::from_secs(10));
            }
        }
        let slot = MicrophoneSlot::default();
        let recorder = Recorder::default();
        let (close, closing) = mpsc::channel();
        let capture = Capture::start_with(slot.reserve().unwrap(), move |_| {
            Ok((SlowToClose(closing), 48_000))
        })
        .unwrap();
        recorder.keep(capture, recorder.lost_pages()).unwrap();

        recorder.discard();

        assert!(slot.reserve().is_none(), "discard waited for the device");
        close.send(()).unwrap();
        assert!(becomes_free(&slot));
    }

    #[test]
    fn discarded_memo_frees_the_microphone() {
        let slot = MicrophoneSlot::default();
        let recorder = Recorder::default();
        recorder.discard();
        let capture = Capture::start_with(slot.reserve().unwrap(), |_| Ok(((), 48_000))).unwrap();
        recorder.keep(capture, recorder.lost_pages()).unwrap();
        assert!(slot.reserve().is_none());

        recorder.discard();
        assert!(recorder.lock().memo.is_none());
        assert!(becomes_free(&slot));
    }

    #[test]
    fn memo_whose_page_is_lost_during_the_start_frees_the_microphone() {
        let slot = MicrophoneSlot::default();
        let recorder = Recorder::default();
        let start = |meanwhile: &dyn Fn()| {
            let lost_pages = recorder.lost_pages();
            let capture =
                Capture::start_with(slot.reserve().unwrap(), |_| Ok(((), 48_000))).unwrap();
            meanwhile();
            recorder.keep(capture, lost_pages)
        };

        assert!(start(&|| recorder.discard()).is_err());
        assert!(recorder.lock().memo.is_none());
        assert!(slot.reserve().is_some());

        // The next page records as usual.
        assert!(start(&|| {}).is_ok());
        assert!(slot.reserve().is_none());
    }

    /// The first voice memo failed when the user took a while to answer.
    #[test]
    fn answer_to_the_permission_question_may_take_longer_than_the_device() {
        let slot = MicrophoneSlot::default();
        let answer = || {
            std::thread::sleep(START_TIMEOUT + Duration::from_millis(200));
            true
        };
        let start =
            Capture::start_if_allowed(slot.reserve().unwrap(), answer, |_| Ok(((), 48_000)));
        assert_eq!(start.map(|capture| capture.sample_rate()), Ok(48_000));
    }

    #[test]
    fn refused_permission_opens_nothing_and_frees_the_microphone() {
        let slot = MicrophoneSlot::default();
        let open = |_| -> Result<((), u32), String> { panic!("opened") };
        let start = Capture::start_if_allowed(slot.reserve().unwrap(), || false, open);
        assert_eq!(start.err().as_deref(), Some(NOT_ALLOWED));
        assert!(slot.reserve().is_some());
    }

    // ── is_valid_audio_temp_filename ────────────────────────────────────────

    #[test]
    fn audio_filename_accepts_valid_uuid_wav() {
        assert!(is_valid_audio_temp_filename(
            "memlore_memo_550e8400-e29b-41d4-a716-446655440000.wav"
        ));
    }

    #[test]
    fn audio_filename_rejects_missing_prefix() {
        assert!(!is_valid_audio_temp_filename(
            "550e8400-e29b-41d4-a716-446655440000.wav"
        ));
        assert!(!is_valid_audio_temp_filename(
            "memo_550e8400-e29b-41d4-a716-446655440000.wav"
        ));
    }

    #[test]
    fn audio_filename_rejects_wrong_extension() {
        assert!(!is_valid_audio_temp_filename(
            "memlore_memo_550e8400-e29b-41d4-a716-446655440000.mp3"
        ));
        assert!(!is_valid_audio_temp_filename(
            "memlore_memo_550e8400-e29b-41d4-a716-446655440000"
        ));
    }

    #[test]
    fn audio_filename_rejects_path_traversal() {
        assert!(!is_valid_audio_temp_filename("../evil.wav"));
        assert!(!is_valid_audio_temp_filename(
            "../../memlore_memo_550e8400-e29b-41d4-a716-446655440000.wav"
        ));
    }

    #[test]
    fn audio_filename_rejects_short_uuid() {
        // UUID part too short — not a real v4 UUID.
        assert!(!is_valid_audio_temp_filename("memlore_memo_abc123.wav"));
    }

    #[test]
    fn audio_filename_rejects_uppercase_hex() {
        // UUID hex must be lowercase (as uuid::Uuid::new_v4() produces).
        assert!(!is_valid_audio_temp_filename(
            "memlore_memo_550E8400-E29B-41D4-A716-446655440000.wav"
        ));
    }

    // ── validate_wav_header ─────────────────────────────────────────────────

    #[test]
    fn wav_header_accepts_riff_wave() {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[8..12].copy_from_slice(b"WAVE");
        assert!(validate_wav_header(&bytes).is_ok());
    }

    #[test]
    fn wav_header_rejects_too_short() {
        assert!(validate_wav_header(&[0u8; 8]).is_err());
        assert!(validate_wav_header(&[]).is_err());
    }

    #[test]
    fn wav_header_rejects_missing_riff() {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"XXXX");
        bytes[8..12].copy_from_slice(b"WAVE");
        assert!(validate_wav_header(&bytes).is_err());
    }

    #[test]
    fn wav_header_rejects_missing_wave_marker() {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[8..12].copy_from_slice(b"AIFF");
        assert!(validate_wav_header(&bytes).is_err());
    }

    // ── validate_audio_temp_path ────────────────────────────────────────────

    #[test]
    fn audio_temp_path_must_be_inside_the_memo_folder() {
        let root = tempfile::TempDir::new().unwrap();
        let memo_dir = root.path().join("memos");
        std::fs::create_dir(&memo_dir).unwrap();
        let name = "memlore_memo_550e8400-e29b-41d4-a716-446655440000.wav";
        for path in [memo_dir.join(name), root.path().join(name)] {
            std::fs::write(path, b"dummy").unwrap();
        }
        let check = |path: PathBuf| validate_audio_temp_path(path.to_str().unwrap(), &memo_dir);
        assert!(check(memo_dir.join(name)).is_ok());
        assert!(check(root.path().join(name)).is_err());
        assert!(check(memo_dir.join("..").join(name)).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn audio_temp_path_rejects_symlink() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        let real_file = dir.path().join("real.wav");
        std::fs::write(&real_file, b"dummy").unwrap();
        // Place symlink inside temp_dir() so the starts_with check would pass
        // if we didn't detect the symlink first.
        let temp_root = std::env::temp_dir();
        let link_name = format!("memlore_memo_{}.wav", uuid::Uuid::new_v4());
        let link = temp_root.join(&link_name);
        // Clean up any previous stale link from a prior test run.
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real_file, &link).unwrap();
        let result = validate_audio_temp_path(link.to_str().unwrap(), &temp_root);
        let _ = std::fs::remove_file(&link);
        assert!(result.is_err(), "symlink inside temp dir must be rejected");
        assert!(result.unwrap_err().contains("symlink"));
    }

    // ── Phase 9: Trash guard ─────────────────────────────────────────────

    fn tiny_wav() -> Vec<u8> {
        let mut wav_bytes: Vec<u8> = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut wav_bytes);
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 22050,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(cursor, spec).expect("hound writer");
            writer.write_sample(0i16).unwrap();
            writer.finalize().unwrap();
        }
        wav_bytes
    }

    fn make_entry(conn: &rusqlite::Connection) -> String {
        let journal_id = db::create_journal(conn, "Audio", None).unwrap().id;
        db::create_entry(
            conn,
            db::CreateEntryParams {
                journal_id: &journal_id,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id
    }

    #[test]
    fn save_audio_memo_impl_saves_memo_with_duration_on_live_entry() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let entry_id = make_entry(&conn);

        let result = save_audio_memo_impl(&conn, dir.path(), &entry_id, &tiny_wav(), 83.0)
            .expect("live entry accepts an audio memo");

        let media = db::get_media(&conn, &result.media_id).unwrap().unwrap();
        assert_eq!(media.entry_id, entry_id);
        assert_eq!(media.duration_seconds, Some(83.0));
    }

    #[test]
    fn save_audio_memo_impl_refuses_trashed_entry_and_writes_nothing() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let entry_id = make_entry(&conn);
        db::trash_entry(&conn, &entry_id, 1_700_000_000).unwrap();

        let err = save_audio_memo_impl(&conn, dir.path(), &entry_id, &tiny_wav(), 5.0).unwrap_err();

        assert_eq!(err, db::LiveEntryError::Trashed.to_string());
        assert!(db::get_media_for_entry(&conn, &entry_id)
            .unwrap()
            .is_empty());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}

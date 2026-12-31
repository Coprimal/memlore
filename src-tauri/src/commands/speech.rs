//! On-device speech-to-text: language packs, and a stored voice memo to text.
//!
//! Every error is a stable short code. Paths and recognised text never go into
//! an error, an event or a log.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::Connection;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime, State};

use crate::ai::on_device::download::DownloadState;
use crate::ai::speech::catalog::catalog;
use crate::ai::speech::recognizer::{contain_panics, Recognizer};
use crate::ai::speech::SpeechError;
use crate::ai::speech_assets::{PackLease, SpeechAssetManager};
use crate::commands::media::require_media_unlocked;
use crate::{db, AppState, EncryptionKeyState};

pub(super) type Code = &'static str;

pub(super) const LOCKED: Code = "speech_locked";
const MEDIA_NOT_FOUND: Code = "speech_media_not_found";
const MEDIA_NOT_LOCAL: Code = "speech_media_not_local";
const JOB_EXISTS: Code = "speech_job_exists";
pub(super) const BUSY: Code = "speech_busy";
const CLIENT: Code = "speech_download_client";
const STORAGE: Code = "speech_storage";

const PACK_STATE_EVENT: &str = "speech:pack-state";
const PROGRESS_EVENT: &str = "speech:transcribe-progress";

/// Name of every thread that recognises speech, see [`silence_speech_panics`].
pub const SPEECH_THREAD: &str = "speech";
/// Name that the `tinyasr` crate gives its pool threads.
const POOL_THREAD: &str = "tinyasr";

/// Keeps the message of a panic in the recognizer off stderr: it can quote
/// recognised text. Other threads keep the hook that was there before.
pub fn silence_speech_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        match std::thread::current().name() {
            Some(SPEECH_THREAD | POOL_THREAD) => {
                // Not `eprintln!`: it panics when stderr is gone.
                let _ = writeln!(std::io::stderr(), "a speech recognition thread panicked");
            }
            _ => previous(info),
        }
    }));
}

// ─── Language packs ─────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackInfo {
    id: &'static str,
    languages: &'static [String],
    download_bytes: u64,
    installed_bytes: u64,
    state: DownloadState,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageInfo {
    code: &'static str,
    pack_id: &'static str,
}

#[derive(Serialize)]
pub struct PackList {
    packs: Vec<PackInfo>,
    languages: Vec<LanguageInfo>,
}

#[derive(Clone, Serialize)]
struct PackStateEvent<'a> {
    id: &'a str,
    state: DownloadState,
}

/// Tells every view the state the pack has now.
fn emit_pack_state<R: Runtime>(app: &AppHandle<R>, manager: &SpeechAssetManager, id: &str) {
    // Read and sent under one lock, so that the last event has the last state.
    static ORDER: Mutex<()> = Mutex::new(());
    let _order = ORDER.lock().unwrap_or_else(PoisonError::into_inner);
    let state = manager.state(id);
    let _ = app.emit(PACK_STATE_EVENT, PackStateEvent { id, state });
}

#[tauri::command]
pub async fn list_speech_packs(
    manager: State<'_, Arc<SpeechAssetManager>>,
) -> Result<PackList, String> {
    let packs: Vec<PackInfo> = catalog()
        .packs
        .iter()
        .map(|pack| PackInfo {
            id: &pack.id,
            languages: &pack.languages,
            download_bytes: manager.bytes_to_download(&pack.id),
            installed_bytes: pack.asset.unpacked_size,
            state: manager.state(&pack.id),
        })
        .collect();
    let installed: HashSet<&str> = packs
        .iter()
        .filter(|pack| pack.download_bytes == 0)
        .map(|pack| pack.id)
        .collect();
    let languages = catalog()
        .languages()
        .into_iter()
        .filter_map(|code| {
            let pack = catalog().pack_for(code, |p| installed.contains(p.id.as_str()))?;
            let pack_id = &pack.id;
            Some(LanguageInfo { code, pack_id })
        })
        .collect();
    Ok(PackList { packs, languages })
}

/// Returns once the download is registered; `speech:pack-state` tells the rest.
#[tauri::command]
pub async fn download_speech_pack<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, Arc<SpeechAssetManager>>,
    id: String,
) -> Result<(), String> {
    // Before `begin`, so that a failure leaves nothing registered. The read
    // timeout ends a stalled download, which would block all later ones.
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| CLIENT)?;
    let job = manager.begin(&id)?;
    emit_pack_state(&app, &manager, &id);
    let manager = Arc::clone(&manager);
    tauri::async_runtime::spawn(async move {
        // The manager keeps the error; the state below shows it.
        let _ = manager
            .run(job, &client, |_| emit_pack_state(&app, &manager, &id))
            .await;
        emit_pack_state(&app, &manager, &id);
    });
    Ok(())
}

#[tauri::command]
pub async fn cancel_speech_pack_download<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, Arc<SpeechAssetManager>>,
    id: String,
) -> Result<(), String> {
    manager.cancel(&id);
    emit_pack_state(&app, &manager, &id);
    Ok(())
}

#[tauri::command]
pub async fn delete_speech_pack<R: Runtime>(
    app: AppHandle<R>,
    manager: State<'_, Arc<SpeechAssetManager>>,
    id: String,
) -> Result<(), String> {
    let manager = Arc::clone(&manager);
    tauri::async_runtime::spawn_blocking(move || {
        manager.delete(&id)?;
        emit_pack_state(&app, &manager, &id);
        Ok(())
    })
    .await
    .unwrap_or(Err(STORAGE))
    .map_err(str::to_owned)
}

// ─── Transcription ──────────────────────────────────────────────────────────

/// Cancel flags of the running jobs, by job id.
#[derive(Default)]
pub struct SpeechJobs(Mutex<HashMap<String, Arc<AtomicBool>>>);

/// A registered job. Dropping it frees the slot.
struct JobSlot<'a> {
    jobs: &'a SpeechJobs,
    id: String,
    cancel: Arc<AtomicBool>,
}

impl SpeechJobs {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One job at a time: each one loads its models and uses several cores.
    fn register(&self, id: String) -> Result<JobSlot<'_>, Code> {
        let mut jobs = self.lock();
        if jobs.contains_key(&id) {
            return Err(JOB_EXISTS);
        }
        if !jobs.is_empty() {
            return Err(BUSY);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        jobs.insert(id.clone(), Arc::clone(&cancel));
        Ok(JobSlot {
            jobs: self,
            id,
            cancel,
        })
    }

    fn cancel(&self, id: &str) {
        if let Some(cancel) = self.lock().get(id) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// For the lock of the vault and the end of the app.
    pub fn cancel_all(&self) {
        for cancel in self.lock().values() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for JobSlot<'_> {
    fn drop(&mut self) {
        self.jobs.lock().remove(&self.id);
        // Without its slot nothing else could stop a thread that still runs.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressEvent<'a> {
    job_id: &'a str,
    progress: f32,
}

/// The local file of a voice memo.
fn memo_file(
    conn: &Connection,
    key_state: &EncryptionKeyState,
    media_id: &str,
) -> Result<PathBuf, Code> {
    require_media_unlocked(conn, key_state).map_err(|_| LOCKED)?;
    let media = db::get_media(conn, media_id)
        .map_err(|_| SpeechError::AudioRead.code())?
        .ok_or(MEDIA_NOT_FOUND)?;
    // First: downloading the file would not help.
    if media.file_type != "audio/wav" {
        return Err(SpeechError::AudioUnsupported.code());
    }
    // The path of a memo that is only in the cloud is empty.
    if !Path::new(&media.storage_path).is_file() {
        return Err(MEDIA_NOT_LOCAL);
    }
    Ok(media.storage_path.into())
}

/// The files of an installed pack that has the language.
pub(super) fn acquire_pack(
    manager: &SpeechAssetManager,
    language: &str,
) -> Result<PackLease, Code> {
    let pack = catalog()
        .pack_for(language, |pack| manager.is_ready(&pack.id))
        .ok_or(SpeechError::Language.code())?;
    manager.acquire(&pack.id)
}

/// Turns a stored voice memo into paragraphs of plain text.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn transcribe_media<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    manager: State<'_, Arc<SpeechAssetManager>>,
    jobs: State<'_, SpeechJobs>,
    job_id: String,
    media_id: String,
    language: String,
) -> Result<Vec<String>, String> {
    // Before the lock check: a vault that locks after the check finds the job.
    let slot = jobs.register(job_id.clone())?;
    let memo = {
        let conn = state.lock().map_err(|_| SpeechError::AudioRead.code())?;
        memo_file(&conn, &key_state, &media_id)?
    };
    let lease = acquire_pack(&manager, &language)?;

    let cancel = Arc::clone(&slot.cancel);
    let (done, result) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name(SPEECH_THREAD.into())
        .spawn(move || {
            let text = contain_panics(|| {
                let recognizer = Recognizer::load(
                    &lease.pack,
                    &lease.voice_activity,
                    Some(&lease.paragraphs),
                    &language,
                )?;
                let wav = File::open(&memo).map_err(|_| SpeechError::AudioRead)?;
                let on_progress = |progress| {
                    let job_id = &job_id;
                    let _ = app.emit(PROGRESS_EVENT, ProgressEvent { job_id, progress });
                };
                recognizer.transcribe(BufReader::new(wav), on_progress, &cancel)
            });
            // First, so that the caller can delete the pack once it has the text.
            drop(lease);
            let _ = done.send(text);
        })
        .map_err(|_| SpeechError::Panicked.code())?;
    let text = result.await.unwrap_or(Err(SpeechError::Panicked));

    // The vault may have locked after the last check of the recognizer. The key is
    // gone before `app:locked` sets the flag, so look at both.
    let locked = {
        let conn = state.lock().map_err(|_| SpeechError::AudioRead.code())?;
        require_media_unlocked(&conn, &key_state).is_err()
    };
    if locked || slot.cancel.load(Ordering::Relaxed) {
        return Err(SpeechError::Cancelled.code().into());
    }
    text.map_err(|error| error.code().into())
}

/// No-op when the job is not running.
#[tauri::command]
pub async fn cancel_transcription(
    jobs: State<'_, SpeechJobs>,
    job_id: String,
) -> Result<(), String> {
    jobs.cancel(&job_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_job_at_a_time_and_every_job_can_be_cancelled() {
        let jobs = SpeechJobs::default();
        let first = jobs.register("a".into()).unwrap();
        assert_eq!(jobs.register("a".into()).err(), Some(JOB_EXISTS));
        assert_eq!(jobs.register("b".into()).err(), Some(BUSY));

        jobs.cancel("b");
        assert!(!first.cancel.load(Ordering::Relaxed));
        jobs.cancel_all();
        assert!(first.cancel.load(Ordering::Relaxed));

        drop(first);
        let second = jobs.register("a".into()).unwrap();
        assert!(!second.cancel.load(Ordering::Relaxed));
        jobs.cancel("a");
        assert!(second.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn only_a_local_wav_of_an_unlocked_vault_is_read() {
        let conn = Connection::open_in_memory().unwrap();
        db::schema::migrate(&conn).unwrap();
        let journal_id = db::create_journal(&conn, "J", None).unwrap().id;
        let entry = db::CreateEntryParams {
            journal_id: &journal_id,
            title: None,
            content_text: None,
            preview_text: None,
            entry_date: 1_000_000,
        };
        let entry_id = db::create_entry(&conn, entry).unwrap().id;
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap();
        for (id, file_type, path) in [
            ("local", "audio/wav", path),
            ("cloud", "audio/wav", ""),
            ("gone", "audio/wav", "/nonexistent/memo.wav"),
            ("m4a", "audio/mp4", path),
        ] {
            db::insert_imported_media(
                &conn, id, &entry_id, "memo", file_type, path, None, "attached",
            )
            .unwrap();
        }
        let key_state = EncryptionKeyState::new();
        let read = |id| memo_file(&conn, &key_state, id);

        assert_eq!(read("local"), Ok(file.path().to_owned()));
        assert_eq!(read("cloud"), Err(MEDIA_NOT_LOCAL));
        assert_eq!(read("gone"), Err(MEDIA_NOT_LOCAL));
        assert_eq!(read("m4a"), Err("speech_audio_unsupported"));
        assert_eq!(read("unknown"), Err(MEDIA_NOT_FOUND));

        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        assert_eq!(read("local"), Err(LOCKED));
    }
}

//! Live dictation: the microphone to text events, on this device.
//!
//! The frontend makes the session id and listens to `speech:dictation` before it
//! calls `start_dictation`. Recognised text goes only into those events, never
//! into an error or a log, and no audio is written to disk.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime, State};
use tokio::sync::oneshot;

use crate::ai::speech::recognizer::{contain_panics, Dictation, LiveEvent, Recognizer};
use crate::ai::speech::SpeechError;
use crate::ai::speech_assets::{PackLease, SpeechAssetManager};
use crate::commands::audio::{is_microphone_allowed, Capture, MicrophoneSlot};
use crate::commands::media::require_media_unlocked;
use crate::commands::speech::{acquire_pack, Code, BUSY, LOCKED, SPEECH_THREAD};
use crate::{AppState, EncryptionKeyState};

const MICROPHONE_IN_USE: Code = "microphone_in_use";
const MICROPHONE_UNAVAILABLE: Code = "microphone_unavailable";

const EVENT: &str = "speech:dictation";

/// How often the audio that has arrived is recognised.
const TICK: Duration = Duration::from_millis(100);
/// How long a start waits for a dictation that is ending.
const ENDING_LIMIT: Duration = Duration::from_secs(2);

// ─── Events ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Payload<'a> {
    session_id: &'a str,
    #[serde(flatten)]
    event: Event,
}

/// See [`LiveEvent`] for the texts.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Event {
    Partial { text: String },
    Commit { text: String },
    NoSound { active: bool },
    Done { reason: Reason },
    Error { code: Code },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    /// The user stopped.
    Stopped,
    /// Nobody spoke for a long time.
    Silence,
    /// The microphone delivers nothing.
    NoSound,
}

type Sink<'a> = &'a dyn Fn(&Payload<'_>);

// ─── Sessions ───────────────────────────────────────────────────────────────

/// A session only moves forward through these.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Running,
    /// The rest of the audio is being recognised; its text still counts.
    Stopping,
    /// Cancelled, or its last event is out. Nothing is sent any more.
    Ended,
}

/// The one dictation that runs.
#[derive(Default)]
pub struct Dictations(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    /// Stays until its microphone and its models are free.
    session: Option<(String, Phase)>,
    /// The last session ended before it was registered: commands can overtake
    /// each other, and the microphone must not go on after a cancel.
    refused: Option<String>,
}

/// A registered dictation. Dropping it makes room for the next one.
struct Session {
    dictations: Arc<Dictations>,
    id: String,
}

impl Dictations {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` while the one before is ending.
    fn try_register(self: &Arc<Self>, id: &str) -> Result<Option<Session>, Code> {
        let mut registry = self.lock();
        if registry.refused.as_deref() == Some(id) {
            return Err(SpeechError::Cancelled.code());
        }
        match registry.session {
            Some((_, Phase::Running)) => Err(BUSY),
            Some(_) => Ok(None),
            None => {
                registry.session = Some((id.to_owned(), Phase::Running));
                Ok(Some(Session {
                    dictations: Arc::clone(self),
                    id: id.to_owned(),
                }))
            }
        }
    }

    async fn register(self: &Arc<Self>, id: &str) -> Result<Session, Code> {
        let deadline = tokio::time::Instant::now() + ENDING_LIMIT;
        loop {
            if let Some(session) = self.try_register(id)? {
                return Ok(session);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(BUSY);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn advance(&self, id: &str, to: Phase) {
        let registry = &mut *self.lock();
        match &mut registry.session {
            Some((current, phase)) if current == id => *phase = to.max(*phase),
            _ => registry.refused = Some(id.to_owned()),
        }
    }

    /// For the lock of the vault and the end of the app.
    pub fn cancel_all(&self) {
        if let Some((_, phase)) = &mut self.lock().session {
            *phase = Phase::Ended;
        }
    }
}

impl Session {
    fn phase(&self) -> Phase {
        let registry = self.dictations.lock();
        registry.session.as_ref().map_or(Phase::Ended, |s| s.1)
    }

    fn fail_if_ended(&self) -> Result<(), Code> {
        match self.phase() {
            Phase::Ended => Err(SpeechError::Cancelled.code()),
            _ => Ok(()),
        }
    }

    /// Sends under the lock that a cancel takes: nothing is sent once a cancel
    /// has returned.
    fn emit(&self, event: Event, sink: Sink) -> Result<(), Code> {
        let mut registry = self.dictations.lock();
        let phase = match &mut registry.session {
            Some((_, phase)) if *phase != Phase::Ended => phase,
            _ => return Err(SpeechError::Cancelled.code()),
        };
        if matches!(event, Event::Done { .. } | Event::Error { .. }) {
            *phase = Phase::Ended;
        }
        let session_id = &self.id;
        sink(&Payload { session_id, event });
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.dictations.lock().session = None;
    }
}

// ─── When a dictation ends by itself ────────────────────────────────────────

/// Digital silence before the user is warned, and before the end once the
/// microphone has worked.
const NO_SOUND: Duration = Duration::from_secs(5);
/// Before the end when nothing was ever heard. Chosen when a stream could be open
/// behind macOS's first permission prompt; now none opens before the answer.
const NO_SOUND_FROM_START: Duration = Duration::from_secs(30);
const NO_TEXT: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
struct Watch {
    without_text: Duration,
    without_sound: Duration,
    heard_sound: bool,
    warned: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    NoSound(bool),
    End(Reason),
}

impl Watch {
    /// `sound`: any sample that is not zero.
    fn tick(&mut self, elapsed: Duration, sound: bool, text: bool) -> Option<Verdict> {
        let count = |so_far: Duration, reset| {
            if reset {
                Duration::ZERO
            } else {
                so_far + elapsed
            }
        };
        self.without_text = count(self.without_text, text);
        self.without_sound = count(self.without_sound, sound);
        self.heard_sound |= sound;

        let limit = if self.heard_sound {
            NO_SOUND
        } else {
            NO_SOUND_FROM_START
        };
        if self.without_sound >= limit {
            return Some(Verdict::End(Reason::NoSound));
        }
        if self.without_text >= NO_TEXT {
            return Some(Verdict::End(Reason::Silence));
        }
        let warn = self.without_sound >= NO_SOUND;
        (std::mem::replace(&mut self.warned, warn) != warn).then_some(Verdict::NoSound(warn))
    }
}

// ─── The worker ─────────────────────────────────────────────────────────────

/// Runs a whole dictation. `is_allowed` waits for the user's answer, `start` opens
/// the microphone. `ready` gets the result of the start; events follow only after a
/// start that worked.
fn work(
    session: Session,
    lease: PackLease,
    language: &str,
    is_allowed: impl FnOnce() -> bool,
    start: impl FnOnce() -> Result<Capture, String>,
    ready: oneshot::Sender<Result<(), Code>>,
    sink: Sink,
) {
    let mut ready = Some(ready);
    let result = contain_panics(|| {
        let ready = &mut ready;
        Ok(dictate(
            &session, &lease, language, is_allowed, start, ready, sink,
        ))
    })
    .unwrap_or_else(|error| Err(error.code()));
    // Everything is free before the caller hears about the end, but for a device
    // that took too long to open.
    drop(lease);
    if let Some(ready) = ready {
        drop(session);
        let _ = ready.send(result.map(|_| ()));
        return;
    }
    let last = match result {
        Ok(reason) => Event::Done { reason },
        Err(code) => Event::Error { code },
    };
    let _ = session.emit(last, sink);
}

fn dictate(
    session: &Session,
    lease: &PackLease,
    language: &str,
    is_allowed: impl FnOnce() -> bool,
    start: impl FnOnce() -> Result<Capture, String>,
    ready: &mut Option<oneshot::Sender<Result<(), Code>>>,
    sink: Sink,
) -> Result<Reason, Code> {
    session.fail_if_ended()?;
    let is_allowed = is_allowed();
    // The answer can take long: a cancel meanwhile must not open the microphone.
    session.fail_if_ended()?;
    if !is_allowed {
        return Err(MICROPHONE_UNAVAILABLE);
    }
    // Before the models, so that words spoken while they load are kept.
    let capture = start().map_err(|e| {
        log::warn!("dictation: microphone not opened: {e}");
        MICROPHONE_UNAVAILABLE
    })?;
    session.fail_if_ended()?;
    let recognizer = Recognizer::load(&lease.pack, &lease.voice_activity, None, language)
        .map_err(SpeechError::code)?;
    let dictation = recognizer
        .dictate(capture.sample_rate())
        .map_err(|error| match error {
            // The rate of the device, not a file of the user.
            SpeechError::AudioUnsupported => MICROPHONE_UNAVAILABLE,
            error => error.code(),
        })?;
    session.fail_if_ended()?;
    if let Some(ready) = ready.take() {
        let _ = ready.send(Ok(()));
    }
    listen(session, capture, dictation, sink)
}

/// Recognises until the session stops, then the audio that is left.
fn listen(
    session: &Session,
    capture: Capture,
    mut dictation: Dictation<'_>,
    sink: Sink,
) -> Result<Reason, Code> {
    let mut watch = Watch::default();
    let mut last = Instant::now();
    let reason = loop {
        std::thread::sleep(TICK);
        let samples = capture.drain();
        let elapsed = last.elapsed();
        last += elapsed;
        let sound = samples.iter().any(|&sample| sample != 0);
        let mut text = false;
        // In steps of a second: after a slow load there is much to recognise, and a
        // cancel must close the microphone soon.
        for second in samples.chunks(capture.sample_rate() as usize) {
            session.fail_if_ended()?;
            text |= report(session, dictation.push(&to_f32(second)), sink)?;
        }
        match session.phase() {
            Phase::Running => {}
            Phase::Stopping => break Reason::Stopped,
            Phase::Ended => return Err(SpeechError::Cancelled.code()),
        }
        match watch.tick(elapsed, sound, text) {
            Some(Verdict::NoSound(active)) => session.emit(Event::NoSound { active }, sink)?,
            Some(Verdict::End(reason)) => {
                // So that a new start waits for this one.
                session.dictations.advance(&session.id, Phase::Stopping);
                break reason;
            }
            None => {}
        }
    };
    let rest = to_f32(&capture.stop());
    report(session, dictation.push(&rest), sink)?;
    report(session, dictation.finish(), sink)?;
    Ok(reason)
}

fn to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32_768.0).collect()
}

/// Whether there was any text.
fn report(
    session: &Session,
    events: Result<Vec<LiveEvent>, SpeechError>,
    sink: Sink,
) -> Result<bool, Code> {
    let mut any = false;
    for event in events.map_err(SpeechError::code)? {
        let event = match event {
            LiveEvent::Partial(text) => {
                any |= !text.is_empty();
                Event::Partial { text }
            }
            LiveEvent::Commit(text) => {
                any = true;
                Event::Commit { text }
            }
        };
        session.emit(event, sink)?;
    }
    Ok(any)
}

// ─── Commands ───────────────────────────────────────────────────────────────

/// Returns once the microphone is open and the models are loaded.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_dictation<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    manager: State<'_, Arc<SpeechAssetManager>>,
    microphone: State<'_, MicrophoneSlot>,
    dictations: State<'_, Arc<Dictations>>,
    session_id: String,
    language: String,
) -> Result<(), String> {
    // Before the lock check: a vault that locks after the check finds the session.
    let session = dictations.register(&session_id).await?;
    {
        let conn = state.lock().map_err(|_| LOCKED)?;
        require_media_unlocked(&conn, &key_state).map_err(|_| LOCKED)?;
    }
    let lease = acquire_pack(&manager, &language)?;
    let slot = microphone.reserve().ok_or(MICROPHONE_IN_USE)?;

    let (ready, started) = oneshot::channel();
    std::thread::Builder::new()
        .name(SPEECH_THREAD.into())
        .spawn(move || {
            let sink = |payload: &Payload<'_>| {
                let _ = app.emit(EVENT, payload);
            };
            let start = || Capture::open(slot);
            work(
                session,
                lease,
                &language,
                is_microphone_allowed,
                start,
                ready,
                &sink,
            );
        })
        .map_err(|_| SpeechError::Panicked.code())?;
    let started = started.await;
    started
        .unwrap_or(Err(SpeechError::Panicked.code()))
        .map_err(str::to_owned)
}

/// The text that is still open follows as events, then `done`.
#[tauri::command]
pub async fn stop_dictation(
    dictations: State<'_, Arc<Dictations>>,
    session_id: String,
) -> Result<(), String> {
    dictations.advance(&session_id, Phase::Stopping);
    Ok(())
}

/// No event of the session follows once this returns.
#[tauri::command]
pub async fn cancel_dictation(
    dictations: State<'_, Arc<Dictations>>,
    session_id: String,
) -> Result<(), String> {
    dictations.advance(&session_id, Phase::Ended);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;

    use serde_json::{json, Value};

    use super::*;
    use crate::ai::speech::catalog::catalog;

    const CANCELLED: Code = "speech_cancelled";

    fn partial() -> Event {
        Event::Partial { text: "x".into() }
    }

    /// Installs a language; `write` makes one file with its unpacked size.
    fn installed(
        language: &str,
        write: impl Fn(&str, u64, &Path),
    ) -> (tempfile::TempDir, SpeechAssetManager) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(&catalog().revision);
        std::fs::create_dir(&dir).unwrap();
        let pack = catalog().pack_for(language, |_| false).unwrap();
        for asset in [
            &catalog().voice_activity,
            &catalog().paragraphs,
            &pack.asset,
        ] {
            let name = asset.unpacked_name();
            write(name, asset.unpacked_size, &dir.join(name));
        }
        let manager = SpeechAssetManager::new(tmp.path().to_owned());
        (tmp, manager)
    }

    #[test]
    fn ends_after_silence_and_waits_longer_for_the_first_sound() {
        let second = Duration::from_secs(1);
        let verdicts = |watch: &mut Watch, secs: u64, sound, text| -> Vec<_> {
            (1..=secs)
                .filter_map(|at| Some((at, watch.tick(second, sound, text)?)))
                .collect()
        };
        let no_sound = Verdict::End(Reason::NoSound);

        let mut never_heard = Watch::default();
        assert_eq!(
            verdicts(&mut never_heard, 29, false, false),
            [(5, Verdict::NoSound(true))]
        );
        assert_eq!(never_heard.tick(second, false, false), Some(no_sound));

        let mut late_sound = Watch::default();
        verdicts(&mut late_sound, 20, false, false);
        let back = late_sound.tick(second, true, false);
        assert_eq!(back, Some(Verdict::NoSound(false)));
        assert_eq!(verdicts(&mut late_sound, 4, false, false), []);
        let end = late_sound.tick(second, false, false);
        assert_eq!(end, Some(Verdict::End(Reason::NoSound)));

        let mut nobody_speaks = Watch::default();
        verdicts(&mut nobody_speaks, 200, true, false);
        assert_eq!(nobody_speaks.tick(second, true, true), None);
        assert_eq!(verdicts(&mut nobody_speaks, 299, true, false), []);
        let end = nobody_speaks.tick(second, true, false);
        assert_eq!(end, Some(Verdict::End(Reason::Silence)));
    }

    #[tokio::test(start_paused = true)]
    async fn one_dictation_at_a_time_and_an_early_cancel_wins() {
        let dictations = Arc::new(Dictations::default());
        dictations.advance("early", Phase::Ended);
        assert_eq!(dictations.register("early").await.err(), Some(CANCELLED));

        let first = dictations.register("a").await.unwrap();
        assert_eq!(dictations.register("b").await.err(), Some(BUSY));

        // The first one is ending: the next start waits, but not forever.
        dictations.advance("a", Phase::Stopping);
        let start = tokio::time::Instant::now();
        assert_eq!(dictations.register("b").await.err(), Some(BUSY));
        assert!(start.elapsed() >= ENDING_LIMIT);

        let cancel = async { dictations.advance("b", Phase::Ended) };
        let (refused, ()) = tokio::join!(dictations.register("b"), cancel);
        assert_eq!(refused.err(), Some(CANCELLED));

        let end = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            drop(first);
        };
        let (second, ()) = tokio::join!(dictations.register("c"), end);
        assert!(second.unwrap().phase() == Phase::Running);
    }

    #[test]
    fn nothing_is_sent_after_the_end() {
        let dictations = Arc::new(Dictations::default());
        let sent = Mutex::new(Vec::new());
        let sink = |payload: &Payload<'_>| {
            let payload = serde_json::to_value(payload).unwrap();
            sent.lock().unwrap().push(payload);
        };
        let count = || sent.lock().unwrap().len();

        // The text after a stop still counts, `done` is the last event.
        let session = dictations.try_register("a").unwrap().unwrap();
        dictations.advance("a", Phase::Stopping);
        let reason = Reason::NoSound;
        session.emit(partial(), &sink).unwrap();
        session.emit(Event::Done { reason }, &sink).unwrap();
        assert_eq!(session.emit(partial(), &sink), Err(CANCELLED));
        let expected = [
            json!({ "sessionId": "a", "kind": "partial", "text": "x" }),
            json!({ "sessionId": "a", "kind": "done", "reason": "no_sound" }),
        ];
        assert_eq!(*sent.lock().unwrap(), expected);
        drop(session);

        // A cancel or a lock while the worker sends.
        let cancel = || dictations.advance("b", Phase::Ended);
        let lock = || dictations.cancel_all();
        for end in [&cancel as &dyn Fn(), &lock] {
            let session = dictations.try_register("b").unwrap().unwrap();
            let before = count();
            std::thread::scope(|scope| {
                let sending = scope.spawn(|| while session.emit(partial(), &sink).is_ok() {});
                while count() < before + 10 {
                    std::thread::yield_now();
                }
                end();
                let at_the_end = count();
                sending.join().unwrap();
                assert_eq!(count(), at_the_end);
            });
        }
    }

    #[test]
    fn a_failed_start_frees_everything() {
        // The right sizes, but not models.
        let (_tmp, manager) = installed("vi", |_, size, path| {
            std::fs::File::create(path).unwrap().set_len(size).unwrap();
        });
        let dictations = Arc::new(Dictations::default());
        let microphone = MicrophoneSlot::default();
        type Start = Box<dyn FnOnce() -> Result<Capture, String>>;
        let run = |is_allowed: &dyn Fn() -> bool, start: Start| {
            let session = dictations.try_register("a").unwrap().unwrap();
            let lease = acquire_pack(&manager, "vi").unwrap();
            let (ready, mut started) = oneshot::channel();
            let sink = |_: &Payload<'_>| panic!("an event of a failed start");
            work(session, lease, "vi", is_allowed, start, ready, &sink);
            started.try_recv().unwrap().unwrap_err()
        };

        let yes = &|| true;
        assert_eq!(
            run(yes, Box::new(|| Err("no device".into()))),
            "microphone_unavailable"
        );
        assert_eq!(run(yes, Box::new(|| panic!("a bug"))), "speech_panicked");
        // Neither opens the microphone.
        let opens = || -> Start { Box::new(|| panic!("opened")) };
        assert_eq!(run(&|| false, opens()), "microphone_unavailable");
        let cancel_then_allow = || {
            dictations.advance("a", Phase::Ended);
            true
        };
        assert_eq!(run(&cancel_then_allow, opens()), CANCELLED);
        let slot = microphone.reserve().unwrap();
        let open = move || Capture::start_with(slot, |_| Ok(((), 48_000)));
        assert_eq!(run(yes, Box::new(open)), "speech_model_load");

        assert!(microphone.reserve().is_some());
        assert!(dictations.try_register("b").unwrap().is_some());
        assert_eq!(manager.delete("vi"), Ok(()));
    }

    /// The whole worker on real models and a recording of your own, without a
    /// microphone. The variables are those of `recognizes_supplied_recording` in
    /// the engine. Run:
    /// `cargo test --lib dictates_supplied_recording -- --ignored`
    #[test]
    #[ignore = "set MEMLORE_SPEECH_MODELS_DIR and MEMLORE_SPEECH_WAV"]
    fn dictates_supplied_recording() {
        let env_path = |name: &str| {
            PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
        };
        let models = env_path("MEMLORE_SPEECH_MODELS_DIR");
        let wav = env_path("MEMLORE_SPEECH_WAV");
        let expected = std::fs::read_to_string(wav.with_extension("txt")).expect("read phrases");
        let phrases: Vec<_> = expected
            .lines()
            .map(|line| line.trim().to_lowercase())
            .filter(|line| !line.is_empty())
            .collect();
        assert!(!phrases.is_empty(), "no expected phrases");
        let language = wav.file_stem().and_then(|s| s.to_str()).expect("language");
        let mut reader = hound::WavReader::open(&wav).expect("read recording");
        let rate = reader.spec().sample_rate;
        let recording: Vec<i16> = reader
            .samples()
            .map(|sample| sample.expect("16-bit sample"))
            .collect();

        let (_tmp, manager) = installed(language, |name, _, path| {
            std::fs::copy(models.join(name), path).expect("copy model");
        });
        let dictations = Arc::new(Dictations::default());
        let microphone = MicrophoneSlot::default();
        let events = Mutex::new(Vec::<Value>::new());
        let sink = |payload: &Payload<'_>| {
            let payload = serde_json::to_value(payload).unwrap();
            events.lock().unwrap().push(payload);
        };
        let count = || events.lock().unwrap().len();
        let text_of = |event: &Value, kind: &str| {
            let text = event["text"].as_str().filter(|_| event["kind"] == kind);
            text.map(str::to_owned)
        };

        // Runs a dictation; `user` feeds the buffer that the microphone would fill.
        type Feed<'a> = &'a dyn Fn(&[i16]);
        let run = |id: &str, user: &dyn Fn(Feed)| {
            events.lock().unwrap().clear();
            let session = dictations.try_register(id).unwrap().unwrap();
            let lease = acquire_pack(&manager, language).expect("installed pack");
            let slot = microphone.reserve().expect("free microphone");
            let (opened, buffer) = mpsc::channel();
            let start = move || {
                Capture::start_with(slot, move |samples| {
                    opened.send(samples).map_err(|e| e.to_string())?;
                    Ok(((), rate))
                })
            };
            let (ready, started) = oneshot::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| work(session, lease, language, || true, start, ready, &sink));
                started.blocking_recv().unwrap().expect("start");
                let buffer = buffer.recv().unwrap();
                user(&|chunk| {
                    buffer.lock().unwrap().extend(chunk);
                    // Five times as fast as the microphone.
                    std::thread::sleep(Duration::from_millis(20));
                });
            });
            assert!(microphone.reserve().is_some());
        };
        let chunk = rate as usize / 10;

        run("stopped", &|feed| {
            recording.chunks(chunk).for_each(feed);
            dictations.advance("stopped", Phase::Stopping);
        });
        {
            let events = events.lock().unwrap();
            let commits: Vec<_> = events.iter().filter_map(|e| text_of(e, "commit")).collect();
            let text = commits.join(" ").to_lowercase();
            let missing = phrases.iter().filter(|p| !text.contains(*p)).count();
            assert_eq!(missing, 0, "phrases missing of {}", phrases.len());
            let done = json!({ "sessionId": "stopped", "kind": "done", "reason": "stopped" });
            let (last, texts) = events.split_last().unwrap();
            assert!(*last == done, "the last event is not `done`");
            let only_text = texts.iter().all(|e| e["text"].is_string());
            assert!(only_text, "an event that is not text before `done`");
            println!("{} commits, {} events", commits.len(), events.len());
        }

        run("cancelled", &|feed| {
            let mut at_the_end = None;
            for chunk in recording.chunks(chunk) {
                feed(chunk);
                if at_the_end.is_none() && count() > 0 {
                    dictations.advance("cancelled", Phase::Ended);
                    at_the_end = Some(count());
                }
            }
            assert_eq!(at_the_end, Some(count()), "events after a cancel");
        });

        // Also while the last sentence is being recognised.
        let at_the_end = Mutex::new(0);
        run("cancelled later", &|feed| {
            recording.chunks(chunk).for_each(feed);
            dictations.advance("cancelled later", Phase::Stopping);
            dictations.advance("cancelled later", Phase::Ended);
            *at_the_end.lock().unwrap() = count();
        });
        let at_the_end = *at_the_end.lock().unwrap();
        assert!(at_the_end > 0 && at_the_end == count());
    }
}

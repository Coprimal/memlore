//! Speech recognition: a recording to paragraphs ([`Recognizer::transcribe`]),
//! live audio to text events ([`Recognizer::dictate`]).
//!
//! One push of audio can take over 100 ms, so run both on a thread of their own,
//! never on an audio callback, and inside [`contain_panics`]. Recognised text
//! never goes into a log or an error.

use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::available_parallelism;

use hound::{SampleFormat, WavReader};
use tinyasr::{Event, Models, Options, Session, Transcription, Word};

use super::resample::Resampler;
use super::SpeechError;

/// Longest recording accepted.
pub const MAX_FILE_SECS: u64 = 4 * 60 * 60;

const SAMPLE_RATE: usize = tinyasr::SAMPLE_RATE as usize;

/// Audio a live session may take without committing text. A session keeps and
/// decodes again all audio since its last commit, and its memory grows with the
/// square of that; running out of memory cannot be caught.
const MAX_UNCOMMITTED: usize = 30 * SAMPLE_RATE;
/// The same while nothing was heard. Much shorter, so that speech after a long
/// pause still has most of the 30 s: the recognizer cuts long speech by itself at
/// a good place after about 20 s, while a cut at 30 s can lose a word.
const MAX_SILENT: usize = 5 * SAMPLE_RATE;
/// Audio given again to the next session when nothing was heard yet, so that a
/// word that has just begun is not cut.
const CARRY: usize = 2 * SAMPLE_RATE;

/// The loaded models and the language to recognise. Loading takes about 0.1 s:
/// load for one job and drop it after.
pub struct Recognizer {
    models: Models,
    language: String,
}

impl Recognizer {
    /// `pack` (`.tzf`) and `voice_activity` are always needed. `paragraphs` is
    /// for recordings: without it a transcript is one paragraph. Dictation does
    /// not use it. `language` is a code of the pack.
    pub fn load(
        pack: &Path,
        voice_activity: &Path,
        paragraphs: Option<&Path>,
        language: &str,
    ) -> Result<Self, SpeechError> {
        let mut models =
            Models::load_file(pack, voice_activity).map_err(|_| SpeechError::ModelLoad)?;
        models
            .set_para_file(paragraphs)
            .map_err(|_| SpeechError::ModelLoad)?;
        models.set_threads(available_parallelism().map_or(1, |n| n.get().min(4)));
        Ok(Self {
            models,
            language: language.to_owned(),
        })
    }

    /// Transcribe a WAV file into paragraphs of plain text; empty when nobody
    /// speaks. `progress` gets the part of the audio read so far (0 to 1), once
    /// per percent at most. `cancel` is checked at least once per second of audio.
    pub fn transcribe(
        &self,
        wav: impl Read,
        mut progress: impl FnMut(f32),
        cancel: &AtomicBool,
    ) -> Result<Vec<String>, SpeechError> {
        let mut wav = WavReader::new(wav).map_err(wav_error)?;
        let spec = wav.spec();
        let mut resampler = Resampler::new(spec.sample_rate)?;
        let rate = u64::from(spec.sample_rate);
        let total = u64::from(wav.duration());
        if total > MAX_FILE_SECS * rate {
            return Err(SpeechError::AudioTooLong);
        }
        let mut samples: Box<dyn Iterator<Item = hound::Result<f32>> + '_> =
            match spec.sample_format {
                SampleFormat::Float => Box::new(wav.samples::<f32>()),
                SampleFormat::Int => {
                    let full_scale = 2f32.powi(i32::from(spec.bits_per_sample) - 1);
                    Box::new(
                        wav.samples::<i32>()
                            .map(move |s| s.map(|s| s as f32 / full_scale)),
                    )
                }
            };

        let mut run = Transcription::new(&self.models, &self.language, tinyasr::DEFAULT_BEAM)
            .map_err(|_| SpeechError::Language)?;
        let mut text = Vec::new();
        let (mut read, mut percent) = (0, 0);
        while read < total {
            // One second at a time.
            let frames = rate.min(total - read);
            let mut mono = Vec::with_capacity(frames as usize);
            for _ in 0..frames {
                let mut sum = 0.0;
                for _ in 0..spec.channels {
                    let sample = samples.next().ok_or(SpeechError::AudioRead)?;
                    sum += sample.map_err(wav_error)?;
                }
                mono.push(sum / f32::from(spec.channels));
            }
            run.push(&resampler.process(&mono));
            pull(&mut run, cancel, &mut text)?;
            read += frames;
            if read * 100 / total > percent {
                percent = read * 100 / total;
                progress(percent as f32 / 100.0);
            }
        }
        run.push(&resampler.finish());
        run.finish();
        pull(&mut run, cancel, &mut text)?;
        Ok(text)
    }

    /// Start live recognition of mono audio at `rate` Hz.
    pub fn dictate(&self, rate: u32) -> Result<Dictation<'_>, SpeechError> {
        Ok(Dictation {
            recognizer: self,
            session: self.session()?,
            resampler: Resampler::new(rate)?,
            recent: Vec::new(),
            uncommitted: 0,
            partial_shown: false,
        })
    }

    fn session(&self) -> Result<Session<'_>, SpeechError> {
        // The default options have the default beam.
        Session::new(&self.models, &self.language, Options::default())
            .map_err(|_| SpeechError::Language)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// The text that is not final yet, for display only; it replaces the partial
    /// before it, and an empty one clears it. While the speaker pauses in the
    /// middle of a sentence it ends in "...", which nobody said: strip it before
    /// keeping a partial as text.
    Partial(String),
    /// Final text, to put after all earlier commits. It has no space at its ends.
    /// The last one can end in "..." when the speaker was cut off.
    Commit(String),
}

/// A running live recognition. Drop it to cancel.
pub struct Dictation<'r> {
    recognizer: &'r Recognizer,
    session: Session<'r>,
    resampler: Resampler,
    /// The last [`CARRY`] samples fed (16 kHz).
    recent: Vec<f32>,
    /// Samples fed since the last commit (16 kHz).
    uncommitted: usize,
    partial_shown: bool,
}

impl Dictation<'_> {
    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<LiveEvent>, SpeechError> {
        let audio = self.resampler.process(samples);
        let mut out = Vec::new();
        self.feed(&audio, &mut out)?;
        Ok(out)
    }

    /// End of the audio: commits the text that is still open. The recognizer reads
    /// that text once more here, so it can differ from the last partial, or be
    /// empty when the partial was not speech.
    pub fn finish(mut self) -> Result<Vec<LiveEvent>, SpeechError> {
        let audio = self.resampler.finish();
        let mut out = Vec::new();
        self.feed(&audio, &mut out)?;
        let events = self.session.finish();
        self.report(events, &mut out);
        self.clear_partial(&mut out);
        Ok(out)
    }

    fn feed(&mut self, audio: &[f32], out: &mut Vec<LiveEvent>) -> Result<(), SpeechError> {
        // In blocks, so that a caller that fell behind cannot jump over the limit.
        for block in audio.chunks(SAMPLE_RATE) {
            self.recent.extend_from_slice(block);
            let old = self.recent.len().saturating_sub(CARRY);
            self.recent.drain(..old);
            self.uncommitted += block.len();
            let events = self.session.push(block);
            self.report(events, out);
            let limit = if self.partial_shown {
                MAX_UNCOMMITTED
            } else {
                MAX_SILENT
            };
            if self.uncommitted >= limit {
                self.replace_session(out)?;
            }
        }
        Ok(())
    }

    fn replace_session(&mut self, out: &mut Vec<LiveEvent>) -> Result<(), SpeechError> {
        let mut old = std::mem::replace(&mut self.session, self.recognizer.session()?);
        if self.partial_shown {
            let mut events = old.finish();
            drop_cut_mark(&mut events);
            self.report(events, out);
            self.clear_partial(out);
            self.uncommitted = 0;
        } else {
            self.uncommitted = self.recent.len();
            let events = self.session.push(&self.recent);
            self.report(events, out);
        }
        Ok(())
    }

    fn report(&mut self, events: Vec<Event>, out: &mut Vec<LiveEvent>) {
        for event in events {
            match event {
                Event::Commit(words) => {
                    self.uncommitted = 0;
                    out.push(LiveEvent::Commit(join(&words)));
                }
                Event::Partial { mut open, tail } => {
                    open.extend(tail);
                    let text = join(&open);
                    if self.partial_shown || !text.is_empty() {
                        self.partial_shown = !text.is_empty();
                        out.push(LiveEvent::Partial(text));
                    }
                }
                // `Replace` would rewrite text that is already in the entry.
                Event::Replace(_) | Event::Eou { .. } => {}
            }
        }
    }

    fn clear_partial(&mut self, out: &mut Vec<LiveEvent>) {
        if std::mem::take(&mut self.partial_shown) {
            out.push(LiveEvent::Partial(String::new()));
        }
    }
}

/// Run a speech job and turn a panic into [`SpeechError::Panicked`]. Load, use
/// and drop the models inside `job`: after a panic they are not usable.
///
/// The payload is dropped unread, because it can hold recognised text. The
/// standard panic hook still prints its message to stderr.
pub fn contain_panics<T>(job: impl FnOnce() -> Result<T, SpeechError>) -> Result<T, SpeechError> {
    catch_unwind(AssertUnwindSafe(job)).unwrap_or(Err(SpeechError::Panicked))
}

/// The recognizer ends a sentence that was cut off in "...". Right when the
/// speaker stops there, but not when only the session was replaced and the
/// speaker goes on.
fn drop_cut_mark(events: &mut [Event]) {
    let last = events.iter().rposition(|e| matches!(e, Event::Commit(_)));
    let Some(at @ 1..) = last else { return };
    // Its verdict comes just before the commit. A "..." without it was spoken so.
    if let [Event::Eou { p, .. }, Event::Commit(words)] = &mut events[at - 1..=at] {
        if let (true, Some(word)) = (*p <= 0.5, words.last_mut()) {
            word.text.truncate(word.text.trim_end_matches('.').len());
        }
    }
}

fn wav_error(error: hound::Error) -> SpeechError {
    match error {
        hound::Error::IoError(_) => SpeechError::AudioRead,
        _ => SpeechError::AudioUnsupported,
    }
}

/// Take every piece that is ready. `None` only means "more audio needed" until
/// the run is finished.
fn pull(
    run: &mut Transcription<'_>,
    cancel: &AtomicBool,
    text: &mut Vec<String>,
) -> Result<(), SpeechError> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(SpeechError::Cancelled);
        }
        let Some(words) = run.next() else {
            return Ok(());
        };
        for word in &words {
            // The paragraph model marks a break with a word of its own: "\n" for a
            // new line, "\n\n" for a new paragraph. Both start a paragraph here.
            if text.is_empty() || matches!(word.text.as_str(), "\n" | "\n\n") {
                text.push(String::new());
            }
            if let Some(paragraph) = text.last_mut() {
                append(paragraph, word);
            }
        }
    }
}

fn join(words: &[Word]) -> String {
    let mut text = String::new();
    for word in words {
        append(&mut text, word);
    }
    text
}

fn append(text: &mut String, word: &Word) {
    if !word.join && !text.is_empty() {
        text.push(' ');
    }
    text.push_str(word.text.trim());
}

#[cfg(test)]
mod tests {
    use super::super::catalog::catalog;
    use super::*;
    use std::fs::File;
    use std::path::PathBuf;
    use std::time::Instant;

    fn env_path(name: &str) -> PathBuf {
        PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} must be set")))
    }

    #[test]
    fn replaced_session_does_not_commit_an_ellipsis_nobody_said() {
        let commit = |p, text: &str| {
            let word = Word {
                text: text.to_owned(),
                start: 0.0,
                end: 1.0,
                join: false,
            };
            let mut events = vec![Event::Eou { at: 30.0, p }, Event::Commit(vec![word])];
            drop_cut_mark(&mut events);
            match events.pop() {
                Some(Event::Commit(words)) => join(&words),
                _ => unreachable!(),
            }
        };
        assert_eq!(commit(0.2, "holiday..."), "holiday");
        assert_eq!(commit(0.9, "holiday."), "holiday.");
        assert_eq!(commit(0.9, "well..."), "well...");
    }

    /// Names the mode and a count only. The text is printed only when the
    /// developer asks for it with `MEMLORE_SPEECH_PRINT=1`.
    fn assert_phrases(mode: &str, text: &str, expected: &str) {
        if std::env::var_os("MEMLORE_SPEECH_PRINT").is_some() {
            println!("{mode}: {text}");
        }
        let text = text.to_lowercase();
        let phrases: Vec<_> = expected
            .lines()
            .map(|line| line.trim().to_lowercase())
            .filter(|line| !line.is_empty())
            .collect();
        assert!(!phrases.is_empty(), "no expected phrases");
        let missing = phrases.iter().filter(|p| !text.contains(*p)).count();
        assert_eq!(missing, 0, "{mode}: phrases missing of {}", phrases.len());
    }

    /// File and live mode on real models and a recording of your own.
    ///
    /// `MEMLORE_SPEECH_MODELS_DIR`: a folder with `silero_vad.onnx`,
    /// `tinypar.tpar` and the `<pack id>.tzf` files. `MEMLORE_SPEECH_WAV`: a
    /// 16-bit mono `<language code>.wav` with `<language code>.txt` next to it,
    /// one expected phrase per line. Run:
    /// `cargo test -p memlore-engine recognizes_supplied_recording -- --ignored --nocapture`
    #[test]
    #[ignore = "set MEMLORE_SPEECH_MODELS_DIR and MEMLORE_SPEECH_WAV"]
    fn recognizes_supplied_recording() {
        let models = env_path("MEMLORE_SPEECH_MODELS_DIR");
        let wav = env_path("MEMLORE_SPEECH_WAV");
        let expected = std::fs::read_to_string(wav.with_extension("txt")).expect("read phrases");
        let language = wav.file_stem().and_then(|s| s.to_str()).expect("language");
        let file = |name: &str| models.join(name);
        let pack = catalog()
            .pack_for(language, |p| file(p.asset.unpacked_name()).is_file())
            .expect("a language of the catalog");
        println!("pack: {}", pack.id);
        let load = |paragraphs: Option<&Path>| {
            let pack = file(pack.asset.unpacked_name());
            Recognizer::load(&pack, &file("silero_vad.onnx"), paragraphs, language).expect("load")
        };

        let recognizer = load(Some(&file("tinypar.tpar")));
        let open = || std::io::BufReader::new(File::open(&wav).expect("open recording"));
        let start = Instant::now();
        let mut last = 0.0;
        let paragraphs = recognizer
            .transcribe(open(), |p| last = p, &AtomicBool::new(false))
            .expect("transcribe");
        let took = start.elapsed().as_secs_f32();
        assert_eq!(last, 1.0);
        let mut reader = WavReader::new(open()).expect("read recording");
        let rate = reader.spec().sample_rate;
        let secs = reader.duration() as f32 / rate as f32;
        println!("file: {secs:.1} s of audio in {took:.2} s");
        assert_phrases("file", &paragraphs.join("\n\n"), &expected);
        let cancelled = recognizer.transcribe(open(), |_| (), &AtomicBool::new(true));
        assert!(cancelled == Err(SpeechError::Cancelled), "not cancelled");

        let samples: Vec<f32> = reader
            .samples::<i16>()
            .map(|s| f32::from(s.expect("16-bit sample")) / 32_768.0)
            .collect();
        let recognizer = load(None);
        // The session is replaced many times in 65 s of silence. After 27 s, a limit
        // that counts silence like speech would cut the first sentences.
        for silence in [0, 27, 65] {
            let mode = format!("live after {silence} s of silence");
            let mut audio = vec![0.0; silence * rate as usize];
            audio.extend(&samples);
            let mut dictation = recognizer.dictate(rate).expect("dictate");
            let mut events = Vec::new();
            for chunk in audio.chunks(rate as usize / 10) {
                events.extend(dictation.push(chunk).expect("push"));
                assert!(dictation.uncommitted < MAX_UNCOMMITTED, "{mode}");
            }
            events.extend(dictation.finish().expect("finish"));
            let commits: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    LiveEvent::Commit(text) => Some(text.as_str()),
                    LiveEvent::Partial(_) => None,
                })
                .collect();
            assert_phrases(&mode, &commits.join(" "), &expected);
            let last = events.iter().rfind(|e| matches!(e, LiveEvent::Partial(_)));
            let cleared = last == Some(&LiveEvent::Partial(String::new()));
            assert!(cleared, "{mode}: a partial is left");
        }
    }
}

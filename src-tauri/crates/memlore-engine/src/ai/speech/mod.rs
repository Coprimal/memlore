//! On-device speech-to-text through the vendored `tinyasr` crate.
//!
//! - [`catalog`] - language packs: files, hashes, and the pack of a language.
//! - [`resample`] - any device rate to the recognizer's 16 kHz.
//! - [`recognizer`] - a recording to paragraphs, live audio to text events.

use std::fmt;

pub mod catalog;
pub mod recognizer;
pub mod resample;

/// Error of a speech job. Only a code, on purpose: upstream messages, paths and
/// recognised text never go into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechError {
    /// A model file is missing, unreadable or not a model.
    ModelLoad,
    /// The loaded pack does not have the language.
    Language,
    /// The audio cannot be read to its end.
    AudioRead,
    /// Not a WAV file, or a sample format or rate that is not supported.
    AudioUnsupported,
    /// Longer than [`recognizer::MAX_FILE_SECS`].
    AudioTooLong,
    Cancelled,
    /// The job panicked, see [`recognizer::contain_panics`].
    Panicked,
}

impl SpeechError {
    /// Stable short code for the UI. Do not change these strings.
    pub fn code(self) -> &'static str {
        match self {
            SpeechError::ModelLoad => "speech_model_load",
            SpeechError::Language => "speech_language",
            SpeechError::AudioRead => "speech_audio_read",
            SpeechError::AudioUnsupported => "speech_audio_unsupported",
            SpeechError::AudioTooLong => "speech_audio_too_long",
            SpeechError::Cancelled => "speech_cancelled",
            SpeechError::Panicked => "speech_panicked",
        }
    }
}

impl fmt::Display for SpeechError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for SpeechError {}

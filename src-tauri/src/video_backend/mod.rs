//! The video backend seam: poster-frame extraction and transcoding of picked
//! or imported videos on each desktop OS.
//!
//! Every function dispatches to the backend of the build OS. macOS forwards to
//! AVFoundation (`crate::macos::photo_picker`); every other OS gets the
//! pass-through default (no poster, no transcode), so videos are stored
//! unchanged there.
//!
//! The Linux plan adds `linux.rs` (GStreamer + OpenH264); the Windows plan adds
//! `windows.rs` (Media Foundation). Contract: the "Seam contract" →
//! "VideoBackend" section of
//! `docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md`.

use serde::Serialize;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
mod macos;

/// Whether this machine can transcode videos. Serialised for the frontend as
/// `"available" | "needs_codec_download" | "unavailable"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeAvailability {
    Available,
    /// A codec must be downloaded first (Linux plan: OpenH264).
    #[allow(dead_code)] // seam for the Linux/Windows plans
    NeedsCodecDownload,
    Unavailable,
}

/// Whether this machine can transcode videos. Cheap: both backends return a
/// constant today; a backend that has to probe the OS caches its own answer.
pub(crate) fn transcode_availability() -> TranscodeAvailability {
    #[cfg(target_os = "macos")]
    {
        macos::transcode_availability()
    }
    #[cfg(not(target_os = "macos"))]
    {
        TranscodeAvailability::Unavailable
    }
}

/// A JPEG poster frame of `video`, its long edge at most `max_edge`, or `None`
/// when the backend cannot decode it.
pub(crate) async fn extract_poster_jpeg(video: PathBuf, max_edge: usize) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        macos::extract_poster_jpeg(video, max_edge).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (video, max_edge);
        None
    }
}

/// Transcode `src` to an H.264/AAC `.mp4` at `out` with the engine preset
/// `preset` (a `PRESET_LADDER` name). `true` only when `out` was written.
pub(crate) async fn transcode(src: PathBuf, out: PathBuf, preset: &'static str) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::transcode(src, out, preset).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        // TODO(later): no cross-platform transcode yet — Windows/Linux store
        // videos unchanged. See docs/LATER.md → "Cross-platform (Windows/Linux)
        // video transcode".
        let _ = (src, out, preset);
        false
    }
}

/// The pixel box (width, height) of an engine preset name, for backends that
/// scale themselves. Keys are the engine's full preset names
/// (`memlore-engine/src/utils/video_compression.rs` `PRESET_LADDER`, private
/// to the engine, so they are listed again here). Any other string → `None`.
#[allow(dead_code)] // seam for the Linux/Windows plans
pub(crate) fn preset_box(preset: &str) -> Option<(u32, u32)> {
    match preset {
        "AVAssetExportPreset640x480" => Some((640, 480)),
        "AVAssetExportPreset960x540" => Some((960, 540)),
        "AVAssetExportPreset1280x720" => Some((1280, 720)),
        "AVAssetExportPreset1920x1080" => Some((1920, 1080)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keep in step with `PRESET_LADDER` in
    /// `memlore-engine/src/utils/video_compression.rs`: a preset added there
    /// must be added to `preset_box` too, or the Linux and Windows backends
    /// get `None` for it (macOS never calls `preset_box`).
    #[test]
    fn preset_box_maps_every_preset_ladder_name() {
        let cases: [(&str, Option<(u32, u32)>); 5] = [
            ("AVAssetExportPreset640x480", Some((640, 480))),
            ("AVAssetExportPreset960x540", Some((960, 540))),
            ("AVAssetExportPreset1280x720", Some((1280, 720))),
            ("AVAssetExportPreset1920x1080", Some((1920, 1080))),
            ("640x480", None),
        ];
        for (preset, expected) in cases {
            assert_eq!(preset_box(preset), expected, "preset {preset}");
        }
    }
}

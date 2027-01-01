//! The video backend seam: poster-frame extraction and transcoding of picked
//! or imported videos on each desktop OS.
//!
//! Every function dispatches to the backend of the build OS. macOS forwards to
//! AVFoundation (`crate::macos::photo_picker`), Linux to the system's GStreamer
//! (`linux.rs`), Windows to Media Foundation (`windows.rs`); every other OS gets
//! the pass-through default (no poster, no transcode), so videos are stored
//! unchanged there.
//!
//! Contract: the "Seam contract" → "VideoBackend" section of
//! `docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md`.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod openh264;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod windows_rules;

/// Whether this machine can transcode videos. Serialised for the frontend as
/// `"available" | "needs_codec_download" | "unavailable"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeAvailability {
    Available,
    /// A codec must be downloaded first (Linux plan: OpenH264).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NeedsCodecDownload,
    Unavailable,
}

/// Whether this machine can transcode videos. macOS returns a constant; Linux
/// probes GStreamer once, which can take seconds, and Windows starts Media
/// Foundation once. Both cache the answer, so do not call this on the main
/// thread.
pub(crate) fn transcode_availability() -> TranscodeAvailability {
    #[cfg(target_os = "macos")]
    {
        macos::transcode_availability()
    }
    #[cfg(target_os = "linux")]
    {
        linux::transcode_availability()
    }
    #[cfg(windows)]
    {
        windows::transcode_availability()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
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
    #[cfg(target_os = "linux")]
    {
        linux::extract_poster_jpeg(video, max_edge).await
    }
    #[cfg(windows)]
    {
        windows::extract_poster_jpeg(video, max_edge).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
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
    #[cfg(target_os = "linux")]
    {
        linux::transcode(src, out, preset).await
    }
    #[cfg(windows)]
    {
        windows::transcode(src, out, preset).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (src, out, preset);
        false
    }
}

/// Whether this machine can decode HEVC videos. Only Windows can lack it: there
/// `NeedsCodecDownload` stands for an extension from the Microsoft Store. Asks
/// the OS each time, so do not call this on the main thread.
pub(crate) fn hevc_decode_availability() -> TranscodeAvailability {
    #[cfg(windows)]
    {
        windows::hevc_decode_availability()
    }
    #[cfg(not(windows))]
    {
        TranscodeAvailability::Available
    }
}

/// The codec that `NeedsCodecDownload` asks for: Cisco's OpenH264 on Linux.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodecDownload {
    #[serde(flatten)]
    pub state: CodecDownloadState,
    pub version: String,
    pub download_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum CodecDownloadState {
    NotInstalled,
    /// Also while a removal runs.
    Downloading,
    Installed,
    /// The last download failed, or the installed file is unusable.
    Failed {
        reason: &'static str,
    },
}

/// State of the codec download, or `None` where there is none to offer. Reads
/// files, so do not call this on the main thread.
pub(crate) fn codec_download_status() -> Option<CodecDownload> {
    #[cfg(target_os = "linux")]
    {
        openh264::status()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Downloads and installs the codec. Call it only when the user asked for it.
/// `progress` gets whole percents; an error is a short code for the frontend.
pub(crate) async fn download_codec(progress: impl Fn(u8)) -> Result<(), &'static str> {
    #[cfg(target_os = "linux")]
    {
        openh264::download(progress).await.map_err(|e| e.code())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = progress;
        Err("unsupported")
    }
}

/// Deletes the downloaded codec.
pub(crate) async fn remove_codec() -> Result<(), &'static str> {
    #[cfg(target_os = "linux")]
    {
        openh264::remove().await.map_err(|e| e.code())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("unsupported")
    }
}

/// Starts the video backend on a background thread and returns at once, so its
/// slow first use (Linux scans the GStreamer plugins) does not fall into an
/// import that holds the database lock. A downloaded codec is looked for in
/// `data_dir`, so call this before anything else here.
pub(crate) fn warm_up(data_dir: &Path) {
    #[cfg(target_os = "linux")]
    {
        openh264::set_data_dir(data_dir);
        linux::warm_up();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = data_dir;
}

/// Makes the folder of [`temp_dir`] ready, and deletes what an earlier run left
/// in it. Call it once at startup, before the first transcode or voice memo.
pub(crate) fn prepare_temp_dir(data_dir: &Path) {
    #[cfg(target_os = "linux")]
    linux::prepare_temp_dir(data_dir);
    #[cfg(not(target_os = "linux"))]
    let _ = data_dir;
}

/// Where to write transcode output and recorded voice memos (`audio.rs`), or
/// `None` when there is no safe place for them. The system's temp folder belongs
/// to the user alone on macOS and Windows; on Linux it is `/tmp`, so the app's
/// data folder has one.
pub(crate) fn temp_dir() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        linux::temp_dir()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Some(std::env::temp_dir())
    }
}

/// Cancels running poster and transcode jobs because the app is quitting. Call
/// it after `CompressionQueue::stop`: a cancelled transcode never returns, so
/// its clip stays held and is compressed after the next unlock. Only the Linux
/// backend decodes and encodes in this process and has to clean up.
pub(crate) fn stop_for_quit() {
    #[cfg(target_os = "linux")]
    linux::stop_for_quit();
}

/// The pixel box (width, height) of an engine preset name, for backends that
/// scale themselves. Keys are the engine's full preset names
/// (`memlore-engine/src/utils/video_compression.rs` `PRESET_LADDER`, private
/// to the engine, so they are listed again here). Any other string → `None`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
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

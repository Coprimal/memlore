//! macOS video backend: AVFoundation through the swift-rs bridge in
//! `crate::macos::photo_picker`. Forwards unchanged (Phase 5 of the desktop
//! cross-platform foundation plan), so thumbnails and transcodes behave as
//! before.

use std::path::PathBuf;

use super::TranscodeAvailability;

/// AVFoundation ships with every supported macOS.
pub(super) fn transcode_availability() -> TranscodeAvailability {
    TranscodeAvailability::Available
}

pub(super) async fn extract_poster_jpeg(video: PathBuf, max_edge: usize) -> Option<Vec<u8>> {
    crate::macos::photo_picker::extract_video_thumbnail(
        video.to_string_lossy().into_owned(),
        max_edge,
    )
    .await
}

pub(super) async fn transcode(src: PathBuf, out: PathBuf, preset: &'static str) -> bool {
    crate::macos::photo_picker::transcode_video(
        src.to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
        preset.to_string(),
    )
    .await
}

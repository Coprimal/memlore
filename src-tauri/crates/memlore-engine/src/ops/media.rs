use crate::db::CreateMediaParams;
use crate::utils::thumbnail::{
    generate_thumbnail, supports_thumbnail, DEFAULT_JPEG_QUALITY, DEFAULT_MAX_EDGE,
};
use rusqlite::Connection;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Result returned by the media-picker commands (`pick_image`, `pick_video`,
/// and `save_pasted_image`) after copying bytes into the media dir and
/// inserting a `media` row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickImageResult {
    pub media_id: String,
    pub local_path: String,
}

/// Infer a MIME type from a lowercased file extension.
///
/// Covers the image formats the picker accepts plus the three video
/// containers supported in phase B1 (`mp4`, `mov`, `webm`, `m4v`). Unknown
/// extensions fall through to `application/octet-stream` so the caller can
/// reject unsupported bytes before they land in the media directory.
#[doc(hidden)]
pub fn mime_from_ext(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        // HEIC / HEIF: iPhone Photos default since iOS 11. PHPicker on
        // macOS hands us these as `.heic` files; we must register them as
        // images so `save_media_to_media_dir` runs the EXIF extractor (the
        // kamadak-exif reader handles both JPEG and HEIF containers via
        // content-sniffing).
        "heic" | "heif" => "image/heic",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "m4v" => "video/x-m4v",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// Generate a JPEG thumbnail beside the original image and return its path.
///
/// Returns `Ok(None)` if the MIME type doesn't support thumbnails (e.g., SVG)
/// or if generation fails — the caller treats missing thumbnails as non-fatal
/// per the chunk-6b rollback spec ("thumbnail failure falls back to full media").
#[doc(hidden)]
pub fn generate_thumbnail_beside(
    media_dir: &Path,
    media_uuid: &str,
    mime_type: &str,
    source_bytes: &[u8],
) -> Option<PathBuf> {
    if !supports_thumbnail(mime_type) {
        return None;
    }
    let thumb_bytes = match generate_thumbnail(source_bytes, DEFAULT_MAX_EDGE, DEFAULT_JPEG_QUALITY)
    {
        Ok(b) => b,
        Err(e) => {
            log::warn!("thumbnail generation failed for {media_uuid}: {e}");
            return None;
        }
    };
    let thumb_path = media_dir.join(format!("{media_uuid}.thumb.jpg"));
    if let Err(e) = std::fs::write(&thumb_path, &thumb_bytes) {
        log::warn!("write thumbnail for {media_uuid}: {e}");
        return None;
    }
    Some(thumb_path)
}

/// Read the user's media-compression preference from the settings table
/// and decode it into a `CompressionMode`. Missing or malformed settings
/// fall back to `Standard` — that's the value the Settings UI ships with
/// by default, and it gives sensible savings for typical phone photos.
#[doc(hidden)]
pub fn resolve_compression_mode(
    conn: &Connection,
) -> crate::utils::image_compression::CompressionMode {
    let mode_str = crate::db::get_setting(conn, "media_compression_mode")
        .ok()
        .flatten()
        .unwrap_or_default();
    let edge = crate::db::get_setting(conn, "media_compression_max_edge")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<u32>().ok());
    let quality = crate::db::get_setting(conn, "media_compression_quality")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<u8>().ok());
    crate::utils::image_compression::CompressionMode::from_settings(&mode_str, edge, quality)
}

/// Read the configured per-file upload size limits (in bytes) from the
/// settings table. Mirrors how `resolve_compression_mode` reads the
/// compression settings. Both getters return `i64::MAX` for the `-1`
/// "unlimited" sentinel, so callers can treat `i64::MAX` as "no cap" and
/// compare byte lengths (`i64`) directly against the limit without special
/// cases.
///
/// Falls back to the queries-layer defaults on any read/parse error so a
/// broken settings row never blocks all imports.
#[doc(hidden)]
pub fn resolve_upload_limits(conn: &Connection) -> (i64, i64) {
    let photo = crate::db::queries::get_media_max_photo_upload_bytes(conn).unwrap_or_else(|e| {
        log::warn!("read media_max_photo_upload_bytes, using default: {e}");
        crate::db::queries::DEFAULT_MEDIA_MAX_PHOTO_UPLOAD_BYTES
    });
    let video = crate::db::queries::get_media_max_video_upload_bytes(conn).unwrap_or_else(|e| {
        log::warn!("read media_max_video_upload_bytes, using default: {e}");
        crate::db::queries::DEFAULT_MEDIA_MAX_VIDEO_UPLOAD_BYTES
    });
    (photo, video)
}

/// Validate that `mode` is either `"inline"` or `"attached"`.
/// Returns `Ok(())` or an `Err` string suitable for a Tauri command result.
#[doc(hidden)]
pub fn validate_insertion_mode(mode: &str) -> Result<(), String> {
    if mode == "inline" || mode == "attached" {
        Ok(())
    } else {
        Err(format!(
            "insertion_mode must be 'inline' or 'attached', got '{mode}'"
        ))
    }
}

/// Copy raw media bytes into the media directory, generate a thumbnail when
/// the MIME supports one, and insert a `media` row. Shared by `pick_image`,
/// `pick_video`, and the clipboard-paste command so every ingest path goes
/// through the same sync/encryption plumbing.
///
/// EXIF extraction and thumbnail generation are guarded by the MIME top-level
/// — video bytes skip both without incurring a spurious decode attempt.
///
/// Atomicity: if the `media` row insert fails after the file has been
/// written, the freshly-written file is removed (best-effort) so the media
/// directory never accumulates orphans with no referencing DB row.
///
/// Pure over (conn, fs) — no Tauri state; testable directly with an
/// in-memory DB and a temp dir.
#[doc(hidden)]
pub fn save_media_to_media_dir(
    conn: &Connection,
    media_dir: &Path,
    entry_id: &str,
    bytes: &[u8],
    extension: &str,
    insertion_mode: &str,
) -> Result<PickImageResult, String> {
    // Refuse before compressing or writing anything: a trashed entry is read-only.
    crate::db::require_live_entry(conn, entry_id).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(media_dir).map_err(|e| e.to_string())?;

    let ext_input = extension.to_lowercase();
    let mime_input = mime_from_ext(&ext_input);

    // Optional image compression — controlled by settings keys, defaults
    // to Standard preset. Pass-through unchanged for video, audio, SVG,
    // HEIC, or any non-image MIME; pass-through for already-small JPEGs.
    //
    // For images we run the escalation ladder via `compress_to_fit` so the
    // configured photo upload limit is enforced AFTER compression, not
    // before: a 12 MB phone JPEG recompressed to 1.5 MB must be accepted
    // even though the raw source is over the limit. Only when no ladder
    // rung fits (or the format is incompressible AND over the limit) do we
    // abort this file's import, surfacing the actual byte size + configured
    // limit so the frontend can show a meaningful message.
    let mode = resolve_compression_mode(conn);
    let (photo_limit, _video_limit) = resolve_upload_limits(conn);
    let (effective_bytes, effective_mime, ext) = if mime_input.starts_with("image/") {
        let outcome = crate::utils::image_compression::compress_to_fit(
            bytes,
            mime_input,
            &ext_input,
            mode,
            photo_limit,
        )
        .map_err(|e| match e {
            crate::utils::image_compression::CompressToFitError::StillTooLarge {
                final_bytes,
                limit_bytes,
            } => format!(
                "IMAGE_TOO_LARGE:{final_bytes}:{limit_bytes}:image could not be compressed under the configured limit ({} bytes final, {} bytes limit)",
                final_bytes, limit_bytes
            ),
            crate::utils::image_compression::CompressToFitError::Incompressible {
                bytes: b,
                limit_bytes,
            } => format!(
                "IMAGE_TOO_LARGE:{b}:{limit_bytes}:format cannot be compressed ({} bytes, {} bytes limit)",
                b, limit_bytes
            ),
        })?;
        (outcome.bytes, outcome.mime, outcome.ext)
    } else {
        (bytes.to_vec(), mime_input.to_string(), ext_input.clone())
    };
    let bytes: &[u8] = &effective_bytes;
    let mime_type: &str = &effective_mime;
    let is_image = mime_type.starts_with("image/");

    let media_uuid = uuid::Uuid::new_v4().to_string();
    let dest_name = format!("{media_uuid}.{ext}");
    let dest_path = media_dir.join(&dest_name);

    std::fs::write(&dest_path, bytes).map_err(|e| e.to_string())?;

    let file_size = dest_path.metadata().map(|m| m.len() as i64).unwrap_or(0);
    let local_path = dest_path.to_string_lossy().into_owned();

    // Only images carry meaningful EXIF — skip the decode attempt for video.
    let exif = if is_image {
        crate::utils::exif::extract_exif(&dest_path).ok()
    } else {
        None
    };

    // Read intrinsic pixel dimensions for the skeleton aspect-ratio. Two
    // sources, tried in order:
    //   1) EXIF `PixelXDimension`/`PixelYDimension` — works for HEIC (the
    //      iPhone Photo Library default), which `image` crate cannot decode
    //      without the `heif` feature flag. kamadak-exif sniffs HEIF
    //      containers so we already have a working reader.
    //   2) `image::ImageReader::into_dimensions()` — header-only parse, used
    //      as fallback for PNG/WebP/etc. that don't carry EXIF.
    // Best-effort: video/audio/SVG and any decode failure leave `None`.
    let (width, height): (Option<i64>, Option<i64>) = if is_image {
        let from_exif = exif.as_ref().and_then(|e| match (e.width, e.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as i64, h as i64)),
            _ => None,
        });
        let dims = from_exif.or_else(|| {
            image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()
                .and_then(|r| r.into_dimensions().ok())
                .map(|(w, h)| (w as i64, h as i64))
        });
        match dims {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        }
    } else {
        (None, None)
    };

    let media = match crate::db::create_media(
        conn,
        CreateMediaParams {
            entry_id,
            file_name: &dest_name,
            file_type: mime_type,
            storage_path: &local_path,
            file_size: Some(file_size),
            sort_order: 0,
            insertion_mode,
            exif_date: exif.as_ref().and_then(|e| e.date),
            exif_latitude: exif.as_ref().and_then(|e| e.latitude),
            exif_longitude: exif.as_ref().and_then(|e| e.longitude),
            width,
            height,
        },
    ) {
        Ok(m) => m,
        Err(e) => {
            // Best-effort cleanup: the file was written above but the DB row
            // failed, so nothing references it. Never leak orphans on insert
            // failure — a delete error here is logged but does not mask the
            // DB error we propagate to the caller. Mirrors the cleanup already
            // applied by `save_attached_file_to_media_dir`.
            if let Err(remove_err) = std::fs::remove_file(&dest_path) {
                log::warn!("failed to remove orphaned media file {dest_name}: {remove_err}");
            }
            return Err(e.to_string());
        }
    };

    // Thumbnail generation is best-effort and only runs for images (in-process
    // `image` crate). Videos do not get a thumbnail — the frontend renders
    // them via `<video preload="metadata">` (browser fetches frame 0) or a
    // placeholder icon for cloud-only items.
    if is_image {
        if let Some(thumb_path) =
            generate_thumbnail_beside(media_dir, &media_uuid, mime_type, bytes)
        {
            let thumb_str = thumb_path.to_string_lossy().into_owned();
            if let Err(e) =
                crate::db::update_media_thumbnail_path(conn, &media.id, Some(&thumb_str))
            {
                log::warn!("store thumbnail_path for {}: {e}", media.id);
            }
        }
    }

    Ok(PickImageResult {
        media_id: media.id,
        local_path,
    })
}

/// Read the user's video-compression preference from the settings table and
/// decode it into a `VideoCompressionMode`. Mirrors `resolve_compression_mode`
/// for the image path. Missing or malformed settings fall back to `Standard`.
#[doc(hidden)]
pub fn resolve_video_compression_mode(
    conn: &Connection,
) -> crate::utils::video_compression::VideoCompressionMode {
    let mode_str = crate::db::get_setting(conn, "video_compression_mode")
        .ok()
        .flatten()
        .unwrap_or_default();
    let edge = crate::db::get_setting(conn, "video_compression_max_edge")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<u32>().ok());
    crate::utils::video_compression::VideoCompressionMode::from_settings(&mode_str, edge)
}

/// Normalize a user-chosen filename for safe DB storage + later peer
/// fetches. We persist this string in `media.file_name` and `resolve_media`
/// later runs `is_safe_cache_filename` against it on remote devices;
/// names starting with `.`, containing `/` or `\`, or longer than the
/// validator allows would otherwise become unfetchable.
///
/// Rules:
///   * Replace any path separator (`/`, `\`) with `_`.
///   * Strip leading dots so a `.bashrc` upload doesn't trip the hidden-
///     file guard on macOS / Linux peers.
///   * Collapse to a `file.bin` fallback if the result is empty after
///     stripping (e.g. user picked a file literally named `...`).
/// Maximum byte length of a sanitized filename. Trimmed past this point
/// so the result fits inside common FS limits (most are 255 bytes per
/// component) with headroom for the UUID-prefixed copy on disk and for
/// the cloud-storage metadata key.
#[doc(hidden)]
pub const SANITIZED_FILENAME_MAX_BYTES: usize = 200;

#[doc(hidden)]
pub fn sanitize_attachment_filename(original: &str) -> String {
    // Replace path separators + ANY control character (NUL, \n, \r, \t,
    // and the rest of U+0000-U+001F + U+007F) with `_`. Control chars
    // would otherwise persist into `media.file_name`, break log lines,
    // and confuse downstream consumers expecting display-safe strings.
    let cleaned: String = original
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.').to_string();
    let bounded = if trimmed.len() > SANITIZED_FILENAME_MAX_BYTES {
        // Find a UTF-8 char boundary at or before the cap so we never
        // produce invalid UTF-8 by slicing through a multi-byte sequence.
        let mut cut = SANITIZED_FILENAME_MAX_BYTES;
        while cut > 0 && !trimmed.is_char_boundary(cut) {
            cut -= 1;
        }
        trimmed[..cut].to_string()
    } else {
        trimmed
    };
    if bounded.is_empty() {
        "file.bin".to_string()
    } else {
        bounded
    }
}

/// Pure helper: write `bytes` into `media_dir/{uuid}.{ext}` and insert a
/// `media` row with `insertion_mode = 'attached'`. Returns the new row id
/// and the on-disk path on success. On DB-insert failure, the freshly-
/// written file is removed so the media dir never accumulates orphans.
///
/// Unlike `save_media_to_media_dir`, this helper:
///   * Stores `sanitized_name` (not the UUID-based dest name) in the
///     `file_name` column so the UI can render a recognizable label.
///   * Skips EXIF + thumbnail generation entirely — generic files have
///     no intrinsic dimensions or thumbnails we can derive in-process.
///   * Always inserts with `insertion_mode = "attached"`.
#[doc(hidden)]
pub fn save_attached_file_to_media_dir(
    conn: &Connection,
    media_dir: &Path,
    entry_id: &str,
    sanitized_name: &str,
    bytes: &[u8],
) -> Result<PickImageResult, String> {
    std::fs::create_dir_all(media_dir).map_err(|e| e.to_string())?;

    let ext = std::path::Path::new(sanitized_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    // `mime_from_ext` only knows image/video/audio extensions — every other
    // extension falls back to `application/octet-stream`. Refuse anything
    // that resolves to a media MIME so a hand-crafted IPC call can't
    // smuggle a JPG through the file-attach path.
    let mime_type = mime_from_ext(&ext);
    if mime_type.starts_with("image/")
        || mime_type.starts_with("video/")
        || mime_type.starts_with("audio/")
    {
        return Err(format!(
            "extension '{ext}' is a media type; use the image/video/audio picker instead"
        ));
    }

    crate::db::require_live_entry(conn, entry_id).map_err(|e| e.to_string())?;

    let media_uuid = uuid::Uuid::new_v4().to_string();
    let dest_name = if ext.is_empty() {
        media_uuid.clone()
    } else {
        format!("{media_uuid}.{ext}")
    };
    let dest_path = media_dir.join(&dest_name);
    std::fs::write(&dest_path, bytes).map_err(|e| e.to_string())?;

    let file_size = dest_path.metadata().map(|m| m.len() as i64).unwrap_or(0);
    let local_path = dest_path.to_string_lossy().into_owned();

    match crate::db::create_media(
        conn,
        CreateMediaParams {
            entry_id,
            file_name: sanitized_name,
            file_type: mime_type,
            storage_path: &local_path,
            file_size: Some(file_size),
            sort_order: 0,
            insertion_mode: "attached",
            exif_date: None,
            exif_latitude: None,
            exif_longitude: None,
            width: None,
            height: None,
        },
    ) {
        Ok(media) => Ok(PickImageResult {
            media_id: media.id,
            local_path,
        }),
        Err(e) => {
            // DB insert failed → remove the orphan we just wrote so the
            // media dir doesn't accumulate untracked bytes. Best-effort:
            // a delete error is logged but does not mask the DB error.
            if let Err(remove_err) = std::fs::remove_file(&dest_path) {
                log::warn!("failed to remove orphaned attached-file {dest_name}: {remove_err}");
            }
            Err(e.to_string())
        }
    }
}

/// Returns `true` if `name` is a safe cache filename component.
///
/// Rejects:
/// - Strings containing `/` or `\` (path separator injection).
/// - Strings containing `..` (directory traversal).
/// - Strings starting with `.` (hidden files / relative path components).
/// - Empty strings.
#[doc(hidden)]
pub fn is_safe_cache_filename(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if name.starts_with('.') {
        return false;
    }
    if name.contains('/') || name.contains('\\') {
        return false;
    }
    if name.contains("..") {
        return false;
    }
    true
}

/// The name `name` gets as a file in the media folder of a Windows device.
/// macOS and Linux peers may send names Windows reads as something else: a
/// drive (`C:x.heic`), a data stream (`a.exe:b.heic`) or a device (`NUL.jpg`).
/// They are renamed, not refused, so the media still downloads.
#[doc(hidden)]
pub fn windows_cache_filename(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows drops trailing dots and spaces itself.
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || crate::import_apple_journal::is_windows_reserved_device_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Validate a cloud path of the form `"{device_id}/media/{media_id}"`.
///
/// Returns `device_id` on success, or a descriptive error string on failure.
/// Validates:
/// - Exactly 3 slash-separated parts.
/// - `parts[1]` == `"media"`.
/// - `parts[2]` == `media_id` argument.
/// - `device_id` passes the safe-component check (ASCII alphanumeric, `-`, `_`; length >= 4).
#[doc(hidden)]
pub fn validate_cloud_path<'a>(cloud_path: &'a str, media_id: &str) -> Result<&'a str, String> {
    let parts: Vec<&str> = cloud_path.split('/').collect();
    if parts.len() != 3 {
        return Err(format!(
            "Invalid cloud path (expected 3 parts, got {}): {cloud_path}",
            parts.len()
        ));
    }
    let device_id = parts[0];
    let segment = parts[1];
    let tail = parts[2];

    if segment != "media" {
        return Err(format!(
            "Invalid cloud path (expected 'media' segment, got '{segment}'): {cloud_path}"
        ));
    }
    if tail != media_id {
        return Err(format!(
            "Invalid cloud path (tail '{tail}' does not match media_id '{media_id}'): {cloud_path}"
        ));
    }
    if !is_safe_device_id(device_id) {
        return Err(format!(
            "Invalid cloud path (unsafe device_id '{device_id}'): {cloud_path}"
        ));
    }
    Ok(device_id)
}

// Device-id validator lives in `crate::sync::safety` so engine + media share
// one definition. See `sync::safety::is_safe_device_id` for the rules.
use crate::sync::safety::is_safe_device_id;

/// Inner (testable) implementation for `delete_media`.
///
/// Reads `storage_path` and `thumbnail_path` before deleting the DB row, then
/// removes the files from disk best-effort (logs warnings on failure). The
/// `clear_entry_cover_on_media_delete` trigger handles nullifying `cover_media_id`
/// automatically.
#[doc(hidden)]
pub fn delete_media_inner(conn: &Connection, media_id: &str) -> Result<(), String> {
    let media = crate::db::get_media(conn, media_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Media not found: {media_id}"))?;

    let storage_path = media.storage_path.clone();
    let thumbnail_path = media.thumbnail_path.clone();
    let entry_id = media.entry_id.clone();
    crate::db::require_live_entry(conn, &entry_id).map_err(|e| e.to_string())?;
    let deleted_at = crate::utils::time::now_unix();

    // POINT OF NO RETURN (T38): persist the tombstone before dropping the
    // row so the next entry push can carry `deleted_media`. Bump
    // `updated_at` + pending so peers re-pull; same-timestamp LWW would
    // otherwise skip the payload and leave the peer row alive.
    crate::db::upsert_media_tombstone(conn, media_id, &entry_id, deleted_at)
        .map_err(|e| e.to_string())?;
    crate::db::touch_entry_updated_at(conn, &entry_id).map_err(|e| e.to_string())?;
    crate::db::mark_entry_pending(conn, &entry_id).map_err(|e| e.to_string())?;

    // Delete the DB row first. The cover trigger fires here.
    crate::db::delete_media(conn, media_id).map_err(|e| e.to_string())?;

    // Best-effort filesystem cleanup. Safe here because this runs without a
    // surrounding transaction (the `delete_media` command owns its own lock),
    // so there is no rollback that could restore the row after the unlink.
    remove_media_files_best_effort(&storage_path, thumbnail_path.as_deref());

    Ok(())
}

/// Best-effort removal of a media's original + thumbnail files from disk.
/// Failures are logged, never propagated. Callers that delete media rows
/// inside a transaction MUST defer this until after the commit succeeds —
/// filesystem deletes are not transactional, so unlinking before a rollback
/// would leave a live row pointing at a missing file.
#[doc(hidden)]
pub fn remove_media_files_best_effort(storage_path: &str, thumbnail_path: Option<&str>) {
    if !storage_path.is_empty() {
        if let Err(e) = std::fs::remove_file(storage_path) {
            log::warn!("delete_media: remove file {storage_path}: {e}");
        }
    }
    if let Some(thumb) = thumbnail_path {
        if !thumb.is_empty() {
            if let Err(e) = std::fs::remove_file(thumb) {
                log::warn!("delete_media: remove thumbnail {thumb}: {e}");
            }
        }
    }
}

/// Inner (testable) implementation for `update_media_insertion_mode`.
#[doc(hidden)]
pub fn update_media_insertion_mode_impl(
    conn: &Connection,
    media_id: &str,
    mode: &str,
) -> Result<(), String> {
    let media = crate::db::get_media(conn, media_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Media not found: {media_id}"))?;
    crate::db::require_live_entry(conn, &media.entry_id).map_err(|e| e.to_string())?;
    crate::db::update_media_insertion_mode_db(conn, media_id, mode).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use tempfile::TempDir;

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrate");
        conn
    }

    // ── save_media_to_media_dir tests ────────────────────────────────────────

    /// Build an in-memory PNG for ingestion tests.
    fn test_png_bytes(w: u32, h: u32) -> Vec<u8> {
        use image::{ImageBuffer, ImageFormat, Rgb};
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 50]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn save_image_writes_file_inserts_media_and_generates_thumbnail() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        let png = test_png_bytes(800, 600);
        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &png, "png", "inline")
            .expect("save ok");

        // Media row exists.
        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert_eq!(media.file_type, "image/png");
        assert!(Path::new(&media.storage_path).exists(), "original written");
        assert!(media.thumbnail_path.is_some(), "thumbnail path recorded");

        // Thumbnail file exists and is a JPEG of reduced size.
        let thumb_path = media.thumbnail_path.unwrap();
        let thumb_bytes = std::fs::read(&thumb_path).unwrap();
        assert_eq!(&thumb_bytes[..3], &[0xFF, 0xD8, 0xFF], "JPEG magic bytes");
        let decoded = image::load_from_memory(&thumb_bytes).unwrap();
        assert!(
            decoded.width() <= 512 && decoded.height() <= 512,
            "thumbnail fits within max edge"
        );
    }

    #[test]
    fn save_image_does_not_fail_when_bytes_are_not_an_image() {
        // Thumbnail generation is best-effort — invalid image bytes should
        // still succeed the insert (just without a thumbnail).
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        let garbage = b"not an image".to_vec();
        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &garbage, "png", "inline");
        assert!(result.is_ok(), "insert must not block on thumb failure");
        let media = crate::db::get_media(&conn, &result.unwrap().media_id)
            .unwrap()
            .unwrap();
        assert!(media.thumbnail_path.is_none());
    }

    #[test]
    fn save_image_populates_exif_date_when_present() {
        // Uses tests/fixtures/with_exif_date.jpg — a minimal JPEG whose APP1
        // segment contains DateTimeOriginal = "2023:06:15 10:30:00" (UTC).
        // Expected timestamp: parse_exif_datetime("2023:06:15 10:30:00").
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        // Load the fixture JPEG that has EXIF DateTimeOriginal embedded.
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/with_exif_date.jpg");
        let jpeg_bytes = std::fs::read(&fixture_path)
            .unwrap_or_else(|e| panic!("fixture not found at {fixture_path:?}: {e}"));

        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &jpeg_bytes, "jpg", "inline")
            .expect("save ok");
        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");

        // The fixture encodes "2023:06:15 10:30:00" as DateTimeOriginal.
        // parse_exif_datetime treats it as UTC → should be a timestamp in 2023.
        assert!(
            media.exif_date.is_some(),
            "exif_date must be populated from fixture EXIF"
        );
        let ts = media.exif_date.unwrap();
        // 2023-06-15 00:00:00 UTC = 1_686_787_200; 10:30:00 UTC = 1_686_787_200 + 37_800
        assert!(ts > 1_686_000_000, "timestamp should be in 2023: {ts}");
        assert!(ts < 1_720_000_000, "timestamp should be before 2024: {ts}");
    }

    #[test]
    fn save_video_writes_file_and_inserts_media_row_with_video_mime() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        // Fake MP4 bytes — `save_media_to_media_dir` doesn't decode, it just
        // writes + inserts, so any byte payload exercises the video branch.
        let fake_mp4 = b"\x00\x00\x00\x18ftypmp42fake video bytes".to_vec();
        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &fake_mp4, "mp4", "inline")
            .expect("save ok");

        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert_eq!(media.file_type, "video/mp4");
        assert!(
            Path::new(&media.storage_path).exists(),
            "video file written"
        );
        assert_eq!(std::fs::read(&media.storage_path).unwrap(), fake_mp4);
    }

    /// Shared helper: create a journal+entry and return (conn, entry_id).
    fn setup_with_entry() -> (Connection, String) {
        let conn = setup_db();
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;
        (conn, eid)
    }

    #[test]
    fn pick_image_with_attached_mode() {
        // save_media_to_media_dir with insertion_mode = "attached" → row has attached.
        let (conn, eid) = setup_with_entry();
        let dir = TempDir::new().unwrap();
        let result =
            save_media_to_media_dir(&conn, dir.path(), &eid, b"fake bytes", "png", "attached")
                .expect("save ok");
        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert_eq!(media.insertion_mode, "attached");
    }

    #[test]
    fn save_pasted_image_defaults_to_inline() {
        // save_media_to_media_dir with insertion_mode = "inline" → row has inline.
        let (conn, eid) = setup_with_entry();
        let dir = TempDir::new().unwrap();
        let result =
            save_media_to_media_dir(&conn, dir.path(), &eid, b"fake bytes", "png", "inline")
                .expect("save ok");
        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert_eq!(media.insertion_mode, "inline");
    }

    #[test]
    fn insertion_mode_invalid_value_returns_error() {
        // validate_insertion_mode("invalid") → Err
        let result = validate_insertion_mode("invalid");
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .contains("insertion_mode must be 'inline' or 'attached'"));
    }

    fn make_entry(conn: &Connection) -> String {
        let jid = crate::db::create_journal(conn, "J", None).unwrap().id;
        crate::db::create_entry(
            conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id
    }

    /// Helper: count `media` rows for an entry. Media rows are hard-deleted
    /// (no `is_deleted` column on the `media` table), so a plain count is
    /// the truth: 0 means nothing was persisted for this entry.
    fn media_count(conn: &Connection, entry_id: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM media WHERE entry_id = ?1",
            rusqlite::params![entry_id],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    /// Helper: build a JPEG large enough to be a realistic "phone photo" —
    /// used by the recompress-and-accept test so the source is comfortably
    /// over a tight limit but the ladder can squeeze it under.
    fn test_large_jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        use image::{ImageBuffer, ImageFormat, Rgb};
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Jpeg)
            .unwrap();
        out
    }

    /// Scenario 2 (photo recompressed + accepted): a large JPEG that is over
    /// the configured photo limit in raw form but fits once the escalation
    /// ladder runs must be accepted, with a media row inserted and the file
    /// written to the media dir. This is the core value of running the ladder
    /// BEFORE the size check.
    #[test]
    fn over_limit_photo_recompressed_and_accepted() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let eid = make_entry(&conn);

        // Build a big JPEG and measure its raw size, then set the photo limit
        // just below the raw size so the source is "over the limit" before
        // compression. Standard compression (2400px, q85) on a 4000x3000
        // synthetic image yields a much smaller JPEG, so the ladder's first
        // attempt already fits.
        let big = test_large_jpeg_bytes(4000, 3000);
        let raw_len = big.len() as i64;
        // Limit = raw - 1 byte: raw source is strictly over.
        let limit = (raw_len - 1).max(1024 * 1024); // keep >= 1 MB floor
        crate::db::queries::set_media_max_photo_upload_bytes(&conn, limit).unwrap();

        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &big, "jpg", "inline")
            .expect("recompressed photo must be accepted");

        // Media row exists + file written.
        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert_eq!(media.file_type, "image/jpeg");
        assert!(Path::new(&media.storage_path).exists(), "file written");
        // The persisted bytes must be UNDER the configured limit.
        let persisted_len = std::fs::metadata(&media.storage_path).unwrap().len() as i64;
        assert!(
            persisted_len <= limit,
            "persisted photo ({persisted_len} bytes) must be under the limit ({limit} bytes)"
        );
    }

    /// Scenario 3 (incompressible + over-limit photo rejected): an HEIC byte
    /// stream (which `compress_to_fit` cannot shrink) larger than the limit
    /// must be rejected with an `IMAGE_TOO_LARGE:...:Incompressible`-style
    /// error, no media row, no file in the media dir.
    #[test]
    fn incompressible_over_limit_photo_rejected() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let eid = make_entry(&conn);

        // 1 MB floor means the smallest configurable limit is 1 MB. Make the
        // fake HEIC 2 MB so it is clearly over.
        crate::db::queries::set_media_max_photo_upload_bytes(&conn, 1024 * 1024).unwrap();
        let fake_heic = vec![0xAAu8; 2 * 1024 * 1024];

        let err = save_media_to_media_dir(&conn, dir.path(), &eid, &fake_heic, "heic", "inline")
            .expect_err("incompressible over-limit HEIC must be rejected");
        assert!(
            err.starts_with("IMAGE_TOO_LARGE:"),
            "expected IMAGE_TOO_LARGE error, got: {err}"
        );
        // No media row.
        assert_eq!(media_count(&conn, &eid), 0, "no media row on rejection");
        // No file written to the media dir (the dir only contains nothing
        // or files unrelated to this import).
        let heic_files = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("heic"))
            .count();
        assert_eq!(heic_files, 0, "no .heic file written on rejection");
    }

    /// Scenario 5 (unlimited): with the photo limit set to `-1`
    /// (`get_media_max_photo_upload_bytes` returns `i64::MAX`), a file of
    /// any size must be accepted — including a large JPEG that would
    /// otherwise exceed the default 5 MB limit.
    #[test]
    fn unlimited_setting_accepts_any_size_photo() {
        let conn = setup_db();
        let dir = TempDir::new().unwrap();
        let eid = make_entry(&conn);

        // Unlimited sentinel.
        crate::db::queries::set_media_max_photo_upload_bytes(&conn, -1).unwrap();
        let limit = crate::db::queries::get_media_max_photo_upload_bytes(&conn).unwrap();
        assert_eq!(
            limit,
            i64::MAX,
            "unlimited sentinel must read back as i64::MAX"
        );

        // A JPEG large enough to exceed the default 5 MB cap (if the limit
        // were the default). Synthetic 5000x4000 JPEGs land well above that.
        let big = test_large_jpeg_bytes(5000, 4000);
        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &big, "jpg", "inline")
            .expect("unlimited limit must accept any size");

        let media = crate::db::get_media(&conn, &result.media_id)
            .unwrap()
            .expect("media row");
        assert!(Path::new(&media.storage_path).exists(), "file written");
    }

    // ── C1: save_media_to_media_dir must not leak orphan files on DB failure ──

    #[test]
    fn save_media_dir_removes_file_when_db_insert_fails() {
        // Inject a guaranteed DB-insert failure by dropping the `media` table
        // AFTER the schema is set up. `save_media_to_media_dir` writes the
        // file, THEN calls `create_media`; that insert must fail and the
        // written file must be cleaned up (no orphan). This is the cheapest
        // reliable failure injection in this codebase — closing/locking an
        // in-memory SQLite connection mid-call is awkward in a single thread.
        let conn = setup_db();

        // We need a real entry_id so any earlier validation would pass; the
        // entry row itself is irrelevant once `media` is gone.
        let jid = crate::db::create_journal(&conn, "J", None).unwrap().id;
        let eid = crate::db::create_entry(
            &conn,
            crate::db::CreateEntryParams {
                journal_id: &jid,
                title: None,
                content_text: None,
                preview_text: None,
                entry_date: 1_000_000,
            },
        )
        .unwrap()
        .id;

        // Drop the table so `create_media` returns a SqliteFailure (no such
        // table). The file write happens before the insert, so this exercises
        // the cleanup branch.
        conn.execute_batch("DROP TABLE media;").unwrap();

        let dir = TempDir::new().unwrap();
        // A tiny valid PNG (1x1) so compression + thumbnail paths are happy.
        let png = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        ];

        let result = save_media_to_media_dir(&conn, dir.path(), &eid, &png, "png", "inline");
        assert!(result.is_err(), "expected DB-insert failure, got Ok");

        // The cleanup is the actual fix under test: assert NO file with a
        // `.png` extension remains in the media dir (the UUID-prefixed dest
        // name is random, so glob for the extension).
        let leftover: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("png"))
                    .unwrap_or(false)
            })
            .collect();
        assert!(
            leftover.is_empty(),
            "orphaned media file must be removed on DB-insert failure, but found: {:?}",
            leftover.iter().map(|e| e.path()).collect::<Vec<_>>()
        );
    }

    fn trashed_msg() -> String {
        crate::db::LiveEntryError::Trashed.to_string()
    }

    #[test]
    fn save_media_refuses_trashed_entry_and_writes_nothing() {
        let (conn, eid) = setup_with_entry();
        crate::db::trash_entry(&conn, &eid, 1_700_000_000).unwrap();
        let dir = TempDir::new().unwrap();

        let err = save_media_to_media_dir(&conn, dir.path(), &eid, b"bytes", "png", "inline")
            .unwrap_err();

        assert_eq!(err, trashed_msg());
        assert!(crate::db::get_media_for_entry(&conn, &eid)
            .unwrap()
            .is_empty());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}

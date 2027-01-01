//! HEIC previews on Linux, where the webview cannot show HEIC.
//!
//! The system's libheif, loaded at run time, decodes the photo, and a smaller
//! JPEG copy goes into `<app cache dir>/heic-previews/<media id>.jpg`. The copy
//! is never synced and the database knows nothing about it. It is a plaintext
//! copy of a private photo, so it goes when the photo goes: at once in
//! [`delete_preview`], or after the next unlock in [`sweep_after_unlock`].
//!
//! The decode runs in the process that holds the vault key, on files that may
//! come from anyone. What limits it: a size check before any pixel is decoded,
//! one decode at a time, a time limit, and a marker that stops a photo which
//! took the app down from being tried for ever.
//!
//! TODO(later): decode in a helper process without the key (docs/LATER.md →
//! "Linux plan — Phase 6 notes").

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use rusqlite::Connection;
use tauri::{AppHandle, Manager, Runtime};

use crate::commands::media::{media_bytes, media_thumbnail_bytes};
use crate::{db, AppState, EncryptionKeyState};

/// `<app cache dir>/heic-previews`. Set once at startup.
static HEIC_PREVIEW_DIR: OnceLock<PathBuf> = OnceLock::new();

/// A younger temporary file may belong to a decode that is still running.
const STALE_TEMP_FILE: Duration = Duration::from_secs(10 * 60);

/// How the names of our temporary files start.
const TEMP_PREFIX: &str = ".tmp";

pub(crate) fn set_preview_dir(app_cache_dir: &Path) {
    let _ = HEIC_PREVIEW_DIR.set(app_cache_dir.join("heic-previews"));
}

/// Whether `id` is a UUID in its usual form, and so safe as a file name.
fn is_media_id(id: &str) -> bool {
    // The parser also takes `urn:uuid:…`, braces and no hyphens.
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
}

/// Whether the photo of a HEIC row is really a picture that the webview shows as
/// it is. The stored type is only a guess from the file name: a JPEG can be
/// called `IMG_1234.HEIC`.
#[cfg(any(target_os = "linux", test))]
fn is_plain_picture(photo: &Path) -> bool {
    use image::ImageFormat::{Gif, Jpeg, Png, WebP};
    use std::io::Read;

    let mut head = Vec::new();
    std::fs::File::open(photo)
        .and_then(|file| file.take(12).read_to_end(&mut head))
        .is_ok()
        && matches!(image::guess_format(&head), Ok(Jpeg | Png | Gif | WebP))
}

/// The bytes to show for a media item. On Linux that is a JPEG preview for a
/// HEIC photo, the same one for both values of `thumbnail`, since HEIC has no
/// thumbnail file. Everything else is what `read_media_bytes` and
/// `read_media_thumbnail_bytes` return.
///
/// An error that starts with `heic_` means that there is no preview.
#[tauri::command]
pub async fn read_display_media_bytes<R: Runtime>(
    app: AppHandle<R>,
    media_id: String,
    thumbnail: bool,
) -> Result<tauri::ipc::Response, String> {
    display_media_bytes(app, media_id, thumbnail)
        .await
        .map(tauri::ipc::Response::new)
}

/// The bytes of [`read_display_media_bytes`].
async fn display_media_bytes<R: Runtime>(
    app: AppHandle<R>,
    media_id: String,
    thumbnail: bool,
) -> Result<Vec<u8>, String> {
    if !is_media_id(&media_id) {
        return Err("Invalid media id".to_string());
    }
    #[cfg(target_os = "linux")]
    if let Some(source) = linux::heic_source(&app, &media_id)? {
        return linux::preview(app, media_id, source)
            .await
            .map_err(String::from);
    }
    let (state, key_state) = (app.state::<AppState>(), app.state::<EncryptionKeyState>());
    if thumbnail {
        media_thumbnail_bytes(&state, &key_state, &media_id)
    } else {
        media_bytes(&state, &key_state, &media_id)
    }
}

/// Delete the preview of a media item whose row was just deleted. Call it with
/// the database still locked: a decode that is running stores its preview under
/// that lock, and only while the row exists.
pub(crate) fn delete_preview(media_id: &str) {
    let Some(dir) = HEIC_PREVIEW_DIR.get() else {
        return;
    };
    if !is_media_id(media_id) {
        return;
    }
    let markers = (1..=MAX_ATTEMPTS).map(|n| attempt_marker(dir, media_id, n));
    for file in markers.chain([preview_file(dir, media_id)]) {
        remove_if_present(&file);
    }
}

/// Delete the previews of media that disappeared without [`delete_preview`]: a
/// deleted journal, the emptied trash, a deletion that came by sync. (Until then
/// they stay: TODO(later), docs/LATER.md → "Linux plan — Phase 6 notes".) Blocking,
/// so off the unlock path. `is_vault` is `import::is_vault_on_disk`: the
/// placeholder database has no rows, so there every preview looks unused.
pub(crate) fn sweep_after_unlock(state: &AppState, is_vault: impl Fn(&Connection) -> bool) {
    let Some(dir) = HEIC_PREVIEW_DIR.get() else {
        return;
    };
    let Ok(conn) = state.lock() else { return };
    if !is_vault(&conn) {
        return;
    }
    if let Err(e) = sweep_orphan_previews(&conn, dir) {
        log::warn!("heic: the sweep of old previews stopped: {e}");
    }
}

fn sweep_orphan_previews(conn: &Connection, cache_dir: &Path) -> Result<(), String> {
    for file in own_files(cache_dir).map_err(|e| e.to_string())? {
        let is_needed = match &file.media_id {
            Some(id) => db::get_media(conn, id)
                .map_err(|e| e.to_string())?
                .is_some(),
            None => !is_stale(&file.path),
        };
        if !is_needed {
            remove_if_present(&file.path);
        }
    }
    Ok(())
}

/// Delete every preview, for "Clear cache". They can always be made again.
pub(crate) fn clear_previews() {
    let Some(dir) = HEIC_PREVIEW_DIR.get() else {
        return;
    };
    match own_files(dir) {
        Ok(files) => files
            .iter()
            .filter(|file| file.path.extension().is_some_and(|ext| ext == "jpg"))
            .for_each(|file| remove_if_present(&file.path)),
        Err(e) => log::warn!("heic: could not clear the previews: {e}"),
    }
}

/// A file of the preview folder that this module made.
struct OwnFile {
    path: PathBuf,
    /// `None` for a temporary file.
    media_id: Option<String>,
}

/// The files in `dir` that carry a name we give. None when `dir` is not a real
/// folder: a link may point anywhere. Skips links and folders inside too.
fn own_files(dir: &Path) -> std::io::Result<Vec<OwnFile>> {
    let mut files = Vec::new();
    if !is_real_dir(dir) {
        return Ok(files);
    }
    for file in std::fs::read_dir(dir)? {
        let file = file?;
        if !file.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = file.file_name().into_string() else {
            continue;
        };
        let media_id = match name.split_once('.') {
            Some((id, "jpg" | "attempt-1" | "attempt-2")) if is_media_id(id) => Some(id.to_owned()),
            _ if name.starts_with(TEMP_PREFIX) => None,
            _ => continue,
        };
        files.push(OwnFile {
            path: file.path(),
            media_id,
        });
    }
    Ok(files)
}

/// Whether `dir` is a folder itself, not a link to one.
fn is_real_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
}

fn is_stale(file: &Path) -> bool {
    std::fs::symlink_metadata(file)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STALE_TEMP_FILE))
}

/// Never follows a link: it is the link that goes.
fn remove_if_present(file: &Path) {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("heic: could not delete a file of the preview folder: {e}");
        }
        _ => {}
    }
}

fn preview_file(dir: &Path, media_id: &str) -> PathBuf {
    dir.join(format!("{media_id}.jpg"))
}

/// How many decodes of one photo may end without coming back. Not one: quitting
/// the app or a power cut in the middle of a decode looks like a crash.
const MAX_ATTEMPTS: u32 = 2;

fn attempt_marker(dir: &Path, media_id: &str, n: u32) -> PathBuf {
    dir.join(format!("{media_id}.attempt-{n}"))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{c_char, c_int, CString};
    use std::fs::{DirBuilder, File, Permissions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use image::codecs::jpeg::JpegEncoder;
    use image::{DynamicImage, RgbImage};
    use libloading::os::unix::{Library, RTLD_LOCAL, RTLD_NOW};
    use tauri::{AppHandle, Manager, Runtime};
    use tokio::sync::Semaphore;

    use super::{
        attempt_marker, is_plain_picture, is_real_dir, preview_file, remove_if_present,
        HEIC_PREVIEW_DIR, MAX_ATTEMPTS, TEMP_PREFIX,
    };
    use crate::commands::import::open_source_nofollow;
    use crate::commands::media::require_media_unlocked;
    use crate::{db, AppState, EncryptionKeyState};

    /// Longest edge of a preview.
    pub(super) const PREVIEW_MAX_EDGE: u32 = 2048;
    const PREVIEW_JPEG_QUALITY: u8 = 85;

    /// Limits on the size of a photo, checked before it is decoded: on the size
    /// it ends up with, and on the size it is coded in, which a crop hides.
    const MAX_EDGE: u32 = 16_384;
    /// 8192 × 8192; the largest iPhone photo has 48.8 million pixels. At this
    /// limit the decoded RGB pixels take 201 MB. A usual photo (4:2:0, 8 bits)
    /// then needs about 400 MB at its peak: the decoder's picture, libheif's copy
    /// of it and the RGB pixels, or later the RGB pixels and our copy.
    ///
    /// A crafted file can take more: about 1 GB as 4:4:4 with 16 bits, and that
    /// for each of the tiles that libheif decodes at once, as each may be as
    /// large as the limit. With an old libheif a tile may even have `MAX_EDGE`
    /// squared, four times the limit (`size_limit_argument`).
    ///
    /// TODO(later): the photo's video stream may hold a larger picture than the
    /// file declares, and larger photos get no preview at all (docs/LATER.md →
    /// "Linux plan — Phase 6 notes").
    pub(super) const MAX_PIXELS: u32 = 8192 * 8192;

    /// How long a decode may take before its caller gets an error.
    const DECODE_TIMEOUT: Duration = Duration::from_secs(30);
    static DECODE_SLOT: DecodeSlot = DecodeSlot::new(DECODE_TIMEOUT);

    /// The soname, so the dynamic linker searches: `LD_LIBRARY_PATH` (which the
    /// AppImage points at its own libraries; the bundle guards keep libheif out
    /// of them), then the system's library folders.
    pub(super) const LIBHEIF: &str = "libheif.so.1";

    /// Why there is no preview.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) enum HeicError {
        /// libheif is missing, or it is not one we can use.
        HeicUnavailable,
        TooLarge,
        /// A damaged file, or libheif has no HEVC decoder.
        Undecodable,
        /// This decode, or the one in front of it, is over its time limit.
        Timeout,
        /// Earlier decodes of this photo never came back.
        GaveUp,
        Storage,
        /// Not about HEIC: what `read_media_bytes` says too.
        Media(String),
    }

    /// What the frontend gets.
    impl From<HeicError> for String {
        fn from(error: HeicError) -> Self {
            match error {
                HeicError::HeicUnavailable => "heic_unavailable".into(),
                HeicError::TooLarge => "heic_too_large".into(),
                HeicError::Undecodable => "heic_undecodable".into(),
                HeicError::Timeout => "heic_timeout".into(),
                HeicError::GaveUp => "heic_gave_up".into(),
                HeicError::Storage => "heic_storage".into(),
                HeicError::Media(message) => message,
            }
        }
    }

    fn storage(error: std::io::Error) -> HeicError {
        log::warn!("heic: cannot store a preview: {error}");
        HeicError::Storage
    }

    /// The original of a HEIC photo, `None` for any other media, also for a JPEG
    /// with the name of a HEIC. The checks and errors of `read_media_bytes`. The
    /// database is free again on return.
    pub(super) fn heic_source<R: Runtime>(
        app: &AppHandle<R>,
        media_id: &str,
    ) -> Result<Option<PathBuf>, String> {
        let state = app.state::<AppState>();
        let conn = state.lock()?;
        require_media_unlocked(&conn, &app.state::<EncryptionKeyState>())?;
        let media = db::get_media(&conn, media_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Media not found: {media_id}"))?;
        if !matches!(media.file_type.as_str(), "image/heic" | "image/heif") {
            return Ok(None);
        }
        let source = PathBuf::from(media.storage_path);
        if !source.is_file() {
            return Err(format!("Media file not cached locally: {media_id}"));
        }
        if is_plain_picture(&source) {
            return Ok(None);
        }
        Ok(Some(source))
    }

    /// The preview from the cache, or a new one.
    pub(super) async fn preview<R: Runtime>(
        app: AppHandle<R>,
        media_id: String,
        source: PathBuf,
    ) -> Result<Vec<u8>, HeicError> {
        let dir = HEIC_PREVIEW_DIR.get().ok_or(HeicError::Storage)?;
        // First without the slot, so that a slow photo holds up no other one
        // that has its preview.
        let cached = preview_file(dir, &media_id);
        if let Ok(Some(jpeg)) = tokio::task::spawn_blocking(move || read_cached(&cached)).await {
            return Ok(jpeg);
        }
        DECODE_SLOT
            .run(move || make_preview(&app, &media_id, &source, dir, LIBHEIF))
            .await
    }

    fn read_cached(preview: &Path) -> Option<Vec<u8>> {
        let mut jpeg = Vec::new();
        open_source_nofollow(preview)
            .ok()?
            .read_to_end(&mut jpeg)
            .ok()?;
        Some(jpeg)
    }

    /// Runs one decode at a time, each with a time limit.
    ///
    /// libheif cannot be cancelled. After the limit the caller gets an error, but
    /// the thread keeps running, keeps its memory, and keeps the slot until it is
    /// done. So one stuck decode is all that can pile up: until it ends, or the
    /// app quits, every other photo without a preview fails instead of starting a
    /// second one.
    pub(super) struct DecodeSlot {
        free: Semaphore,
        /// When the latest decode started.
        started: Mutex<Option<Instant>>,
        limit: Duration,
    }

    impl DecodeSlot {
        pub(super) const fn new(limit: Duration) -> Self {
            Self {
                free: Semaphore::const_new(1),
                started: Mutex::new(None),
                limit,
            }
        }

        fn is_overdue(&self) -> bool {
            self.started
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some_and(|started| started.elapsed() > self.limit)
        }

        /// Waits as long as the photos in front make progress.
        pub(super) async fn run<T: Send + 'static>(
            &'static self,
            decode: impl FnOnce() -> Result<T, HeicError> + Send + 'static,
        ) -> Result<T, HeicError> {
            let turn = self.free.acquire();
            tokio::pin!(turn);
            let turn = loop {
                match tokio::time::timeout(Duration::from_secs(1), &mut turn).await {
                    Ok(turn) => break turn.map_err(|_| HeicError::Timeout)?,
                    Err(_) if self.is_overdue() => return Err(HeicError::Timeout),
                    Err(_) => {}
                }
            };
            *self.started.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            let decode = tokio::task::spawn_blocking(move || {
                // Lives as long as the thread, not as long as the caller waits.
                let _turn = turn;
                decode()
            });
            match tokio::time::timeout(self.limit, decode).await {
                Ok(result) => result.unwrap_or(Err(HeicError::Undecodable)),
                Err(_) => {
                    log::warn!(
                        "heic: a decode is over its time limit and goes on in the background"
                    );
                    Err(HeicError::Timeout)
                }
            }
        }
    }

    pub(super) fn make_preview<R: Runtime>(
        app: &AppHandle<R>,
        media_id: &str,
        source: &Path,
        dir: &Path,
        library: &str,
    ) -> Result<Vec<u8>, HeicError> {
        let preview = preview_file(dir, media_id);
        // The editor and a cover often ask for the same photo at once.
        if let Some(jpeg) = read_cached(&preview) {
            return Ok(jpeg);
        }
        let libheif = LibHeif::get(library)?;
        prepare_dir(dir).map_err(storage)?;
        begin_attempt(dir, media_id)?;
        let decoded = libheif.decode(source, MAX_PIXELS);
        end_attempt(dir, media_id);
        let jpeg = to_preview_jpeg(decoded?)?;

        // Mode 0600, under a name of its own: two writers never share a file.
        let mut file = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .tempfile_in(dir)
            .map_err(storage)?;
        file.write_all(&jpeg).map_err(storage)?;

        let state = app.state::<AppState>();
        let conn = state.lock().map_err(HeicError::Media)?;
        // The vault may be locked and the photo deleted by now.
        require_media_unlocked(&conn, &app.state::<EncryptionKeyState>())
            .map_err(HeicError::Media)?;
        if !matches!(db::get_media(&conn, media_id), Ok(Some(_))) {
            return Err(HeicError::Media(format!("Media not found: {media_id}")));
        }
        // A rename: it replaces a link at the destination, never follows it.
        file.persist(&preview).map_err(|e| storage(e.error))?;
        Ok(jpeg)
    }

    /// Creates the folder, or takes it back to this user alone.
    fn prepare_dir(dir: &Path) -> std::io::Result<()> {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match DirBuilder::new().mode(0o700).create(dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        if !is_real_dir(dir) {
            return Err(ErrorKind::NotADirectory.into());
        }
        std::fs::set_permissions(dir, Permissions::from_mode(0o700))
    }

    /// Leaves a marker that [`end_attempt`] removes, unless the app dies first.
    pub(super) fn begin_attempt(dir: &Path, media_id: &str) -> Result<(), HeicError> {
        for n in 1..=MAX_ATTEMPTS {
            // Create-new: never opens or follows what is already there.
            match File::create_new(attempt_marker(dir, media_id, n)) {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(storage(e)),
            }
        }
        log::warn!("heic: a photo is skipped, earlier decodes of it never came back");
        Err(HeicError::GaveUp)
    }

    pub(super) fn end_attempt(dir: &Path, media_id: &str) {
        for n in 1..=MAX_ATTEMPTS {
            remove_if_present(&attempt_marker(dir, media_id, n));
        }
    }

    /// Applies no EXIF orientation: libheif has already turned the picture.
    /// TODO(later): the colour profile is dropped (docs/LATER.md → "Linux plan —
    /// Phase 6 notes").
    fn to_preview_jpeg(picture: RgbImage) -> Result<Vec<u8>, HeicError> {
        let mut picture = DynamicImage::ImageRgb8(picture);
        // `thumbnail` would enlarge a small picture.
        if picture.width().max(picture.height()) > PREVIEW_MAX_EDGE {
            picture = picture.thumbnail(PREVIEW_MAX_EDGE, PREVIEW_MAX_EDGE);
        }
        let mut jpeg = Vec::new();
        picture
            .write_with_encoder(JpegEncoder::new_with_quality(
                &mut jpeg,
                PREVIEW_JPEG_QUALITY,
            ))
            .map_err(|_| HeicError::Undecodable)?;
        Ok(jpeg)
    }

    /// The size of a picture, if it is one we decode.
    pub(super) fn checked_size(
        width: c_int,
        height: c_int,
        max_pixels: u32,
    ) -> Result<(u32, u32), HeicError> {
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err(HeicError::Undecodable);
        };
        if width == 0 || height == 0 {
            return Err(HeicError::Undecodable);
        }
        let is_small_enough = width <= MAX_EDGE
            && height <= MAX_EDGE
            && width
                .checked_mul(height)
                .is_some_and(|pixels| pixels <= max_pixels);
        if is_small_enough {
            Ok((width, height))
        } else {
            Err(HeicError::TooLarge)
        }
    }

    // The part of libheif's C interface that a preview needs, the same in 1.12
    // (Ubuntu 22.04) and 1.21 (26.04): `heif_context.h`, `heif_image_handle.h`,
    // `heif_decoding.h`, `heif_image.h`, `heif_library.h`, `heif_security.h`. C
    // passes the enums as `int`.
    //
    // "C-unwind", because libheif is C++: with "C", an exception that escapes it
    // would be undefined behaviour. With "C-unwind" it unwinds to the edge of the
    // thread's work, where Rust, which cannot catch it, ends the process. The
    // attempt marker then keeps the photo from doing that at every start.

    /// `heif_context`, `heif_image_handle` and `heif_image`: only ever pointed at.
    enum Context {}
    enum Handle {}
    enum Image {}

    /// `heif_error`, returned by value.
    #[repr(C)]
    struct Status {
        code: c_int,
        subcode: c_int,
        message: *const c_char,
    }

    /// `heif_error_Memory_allocation_error` with
    /// `heif_suberror_Security_limit_exceeded`.
    const OVER_THE_LIMIT: (c_int, c_int) = (6, 1000);
    const COLORSPACE_RGB: c_int = 1;
    const CHROMA_INTERLEAVED_RGB: c_int = 10;
    const CHANNEL_INTERLEAVED: c_int = 10;
    const BYTES_PER_PIXEL: usize = 3;

    impl Status {
        fn ok(self) -> Result<(), HeicError> {
            if self.code == 0 {
                return Ok(());
            }
            // The numbers only: the message may quote the file.
            log::warn!("heic: libheif error {}/{}", self.code, self.subcode);
            Err(if (self.code, self.subcode) == OVER_THE_LIMIT {
                HeicError::TooLarge
            } else {
                HeicError::Undecodable
            })
        }
    }

    type InitFn = unsafe extern "C-unwind" fn(params: *const u8) -> Status;
    type SecurityLimitsFn = unsafe extern "C-unwind" fn(*const Context) -> *mut u8;

    /// The functions of a libheif that stays loaded until the app quits.
    #[derive(Clone, Copy)]
    pub(super) struct LibHeif {
        context_alloc: unsafe extern "C-unwind" fn() -> *mut Context,
        context_free: unsafe extern "C-unwind" fn(*mut Context),
        read_from_file:
            unsafe extern "C-unwind" fn(*mut Context, *const c_char, options: *const u8) -> Status,
        primary_handle: unsafe extern "C-unwind" fn(*mut Context, *mut *mut Handle) -> Status,
        handle_release: unsafe extern "C-unwind" fn(*mut Handle),
        handle_width: unsafe extern "C-unwind" fn(*const Handle) -> c_int,
        handle_height: unsafe extern "C-unwind" fn(*const Handle) -> c_int,
        decode_image: unsafe extern "C-unwind" fn(
            *const Handle,
            *mut *mut Image,
            colorspace: c_int,
            chroma: c_int,
            options: *const u8,
        ) -> Status,
        image_release: unsafe extern "C-unwind" fn(*mut Image),
        image_width: unsafe extern "C-unwind" fn(*const Image, channel: c_int) -> c_int,
        image_height: unsafe extern "C-unwind" fn(*const Image, channel: c_int) -> c_int,
        image_plane: unsafe extern "C-unwind" fn(
            *const Image,
            channel: c_int,
            stride: *mut c_int,
        ) -> *const u8,

        // Not in every version.
        set_size_limit: Option<unsafe extern "C-unwind" fn(*mut Context, c_int)>,
        /// The size before turning and cropping.
        coded_width: Option<unsafe extern "C-unwind" fn(*const Handle) -> c_int>,
        coded_height: Option<unsafe extern "C-unwind" fn(*const Handle) -> c_int>,
        /// `set_size_limit` limits the area, not each side.
        limits_area: bool,
    }

    /// The address of a function, `None` when it is missing or null.
    ///
    /// # Safety
    /// `F` must be the `unsafe extern "C-unwind" fn` type of the function `name`, and
    /// the library must stay loaded for as long as the result is used.
    unsafe fn function<F: Copy>(library: &Library, name: &str) -> Option<F> {
        // SAFETY: `Option<F>` is one pointer wide with null as `None`, because
        // the caller passes a function pointer type; `get` refuses any other
        // width. The type itself is the caller's promise.
        unsafe { library.get::<Option<F>>(name.as_bytes()) }
            .ok()
            .and_then(|symbol| *symbol)
    }

    /// An object of libheif, freed when this goes.
    struct Owned<T> {
        /// Not null.
        ptr: *mut T,
        free: unsafe extern "C-unwind" fn(*mut T),
    }

    impl<T> Owned<T> {
        fn new(ptr: *mut T, free: unsafe extern "C-unwind" fn(*mut T)) -> Result<Self, HeicError> {
            if ptr.is_null() {
                return Err(HeicError::Undecodable);
            }
            Ok(Self { ptr, free })
        }
    }

    impl<T> Drop for Owned<T> {
        fn drop(&mut self) {
            // SAFETY: `ptr` is not null (`new`), came from the libheif call that
            // `free` belongs to, and is freed only here. `free` stays valid: the
            // library is never unloaded (`LibHeif::load`).
            unsafe { (self.free)(self.ptr) }
        }
    }

    impl LibHeif {
        /// Loads the library on the first use. A failure is not remembered, so
        /// installing libheif helps without a restart.
        fn get(name: &str) -> Result<Self, HeicError> {
            static LOADED: OnceLock<LibHeif> = OnceLock::new();
            if name != LIBHEIF {
                return Self::load(name);
            }
            if let Some(libheif) = LOADED.get() {
                return Ok(*libheif);
            }
            let libheif = Self::load(name)?;
            Ok(*LOADED.get_or_init(|| libheif))
        }

        pub(super) fn load(name: &str) -> Result<Self, HeicError> {
            // All symbols now, not at the first call: a libheif that does not fit
            // the libraries around it fails here instead of ending the app later.
            // That does not cover the plugins, which libheif loads itself, its way.
            // SAFETY: loading runs the initialisers of the library and of what it
            // links. It is the system's libheif, found by its soname; the user
            // and the administrator choose it, as they do for GTK and GStreamer.
            let library =
                unsafe { Library::open(Some(name), RTLD_NOW | RTLD_LOCAL) }.map_err(|e| {
                    log::warn!("heic: cannot load libheif: {e}");
                    HeicError::HeicUnavailable
                })?;
            // SAFETY: each field has the C signature of the function it names,
            // from libheif's headers (see above). The library is leaked below
            // before any of them can be called.
            let functions = unsafe { Self::functions(&library) };
            // SAFETY: as above, for `heif_init`.
            let init = unsafe { function::<InitFn>(&library, "heif_init") };
            // Leaked: no pointer into the library can outlive it, and its plugins
            // are never closed under a running decode.
            std::mem::forget(library);
            let functions = functions.ok_or_else(|| {
                log::warn!("heic: libheif lacks a function that previews need");
                HeicError::HeicUnavailable
            })?;
            // Not in 1.12. Later versions load their HEVC decoder plugin here.
            // `heif_deinit` is never called: it would unload the plugins, and it
            // must not run while the app exits.
            if let Some(init) = init {
                // SAFETY: null asks for the defaults, as the header allows.
                unsafe { init(ptr::null()) }
                    .ok()
                    .map_err(|_| HeicError::HeicUnavailable)?;
            }
            Ok(functions)
        }

        /// # Safety
        /// The library must be libheif and stay loaded while the result is used.
        unsafe fn functions(library: &Library) -> Option<Self> {
            // SAFETY: the types are the fields' own, which match the C
            // signatures; the rest is the caller's promise.
            unsafe {
                Some(Self {
                    context_alloc: function(library, "heif_context_alloc")?,
                    context_free: function(library, "heif_context_free")?,
                    read_from_file: function(library, "heif_context_read_from_file")?,
                    primary_handle: function(library, "heif_context_get_primary_image_handle")?,
                    handle_release: function(library, "heif_image_handle_release")?,
                    handle_width: function(library, "heif_image_handle_get_width")?,
                    handle_height: function(library, "heif_image_handle_get_height")?,
                    decode_image: function(library, "heif_decode_image")?,
                    image_release: function(library, "heif_image_release")?,
                    image_width: function(library, "heif_image_get_width")?,
                    image_height: function(library, "heif_image_get_height")?,
                    image_plane: function(library, "heif_image_get_plane_readonly")?,
                    set_size_limit: function(library, "heif_context_set_maximum_image_size_limit"),
                    coded_width: function(library, "heif_image_handle_get_ispe_width"),
                    coded_height: function(library, "heif_image_handle_get_ispe_height"),
                    // In 1.21, not in 1.12.
                    limits_area: function::<SecurityLimitsFn>(
                        library,
                        "heif_context_get_security_limits",
                    )
                    .is_some(),
                })
            }
        }

        /// What to give `set_size_limit`, which holds for every picture in the
        /// file: the main one, its tiles, and what an overlay is made of.
        ///
        /// 1.21 limits the area to its square, 1.12 each side to it (both tried).
        /// The side of `max_pixels` as a square would refuse panoramas in 1.12, so
        /// a version that does not say it limits the area gets `MAX_EDGE`.
        fn size_limit_argument(&self, max_pixels: u32) -> c_int {
            let side = if self.limits_area {
                max_pixels.isqrt()
            } else {
                MAX_EDGE
            };
            c_int::try_from(side).unwrap_or(c_int::MAX)
        }

        /// Decodes the main picture of the file, turned and cropped as it says.
        ///
        /// `context`, `handle` and `image` are freed in the opposite order of
        /// their creation, also when a step fails.
        pub(super) fn decode(&self, source: &Path, max_pixels: u32) -> Result<RgbImage, HeicError> {
            let path =
                CString::new(source.as_os_str().as_bytes()).map_err(|_| HeicError::Undecodable)?;

            // SAFETY: takes nothing; `Owned::new` refuses null.
            let context = Owned::new(unsafe { (self.context_alloc)() }, self.context_free)?;
            if let Some(set_size_limit) = self.set_size_limit {
                // SAFETY: the context is alive; the call only stores the number.
                unsafe { set_size_limit(context.ptr, self.size_limit_argument(max_pixels)) };
            }
            // SAFETY: the context is alive, `path` ends with a zero byte and
            // outlives the call, null means default options.
            unsafe { (self.read_from_file)(context.ptr, path.as_ptr(), ptr::null()) }.ok()?;

            let mut handle = ptr::null_mut();
            // SAFETY: the context is alive, and `handle` is a valid place for the
            // one pointer that the call writes.
            unsafe { (self.primary_handle)(context.ptr, &mut handle) }.ok()?;
            let handle = Owned::new(handle, self.handle_release)?;
            // SAFETY: both only read the handle, which is alive.
            let declared = unsafe {
                (
                    (self.handle_width)(handle.ptr),
                    (self.handle_height)(handle.ptr),
                )
            };
            let (width, height) = checked_size(declared.0, declared.1, max_pixels)?;
            // The whole picture is decoded, and cropped afterwards.
            if let (Some(coded_width), Some(coded_height)) = (self.coded_width, self.coded_height) {
                // SAFETY: both only read the handle, which is alive.
                let coded = unsafe { (coded_width(handle.ptr), coded_height(handle.ptr)) };
                checked_size(coded.0, coded.1, max_pixels)?;
            }

            let mut image = ptr::null_mut();
            // SAFETY: the handle and its context are alive, `image` is a valid
            // place for the one pointer that the call writes, null means default
            // options. The sizes were checked just above.
            unsafe {
                (self.decode_image)(
                    handle.ptr,
                    &mut image,
                    COLORSPACE_RGB,
                    CHROMA_INTERLEAVED_RGB,
                    ptr::null(),
                )
            }
            .ok()?;
            let image = Owned::new(image, self.image_release)?;
            // SAFETY: both only read the image, which is alive. A channel it does
            // not have gives -1, which is no size.
            let decoded = unsafe {
                (
                    (self.image_width)(image.ptr, CHANNEL_INTERLEAVED),
                    (self.image_height)(image.ptr, CHANNEL_INTERLEAVED),
                )
            };
            if decoded != declared {
                log::warn!("heic: the decoded size is not the declared one");
                return Err(HeicError::Undecodable);
            }

            let mut stride: c_int = 0;
            // SAFETY: the image is alive, and `stride` is a valid place for the
            // one number that the call writes.
            let plane = unsafe { (self.image_plane)(image.ptr, CHANNEL_INTERLEAVED, &mut stride) };
            let row_len = width as usize * BYTES_PER_PIXEL;
            let stride = usize::try_from(stride).unwrap_or(0);
            if plane.is_null() || stride < row_len {
                return Err(HeicError::Undecodable);
            }
            let mut pixels = Vec::new();
            pixels
                .try_reserve_exact(row_len * height as usize)
                .map_err(|_| HeicError::TooLarge)?;
            for row in 0..height as usize {
                // SAFETY: `plane` is not null and holds `height` rows of `stride`
                // bytes, both as the library reports them for this very image,
                // and `row_len <= stride` (checked above), so the row lies inside
                // the plane. `row * stride` fits: at most 16384 × 2^31. Nothing
                // writes to the bytes, and the slice ends with this statement,
                // before `image` is freed. That the decoder filled every byte is
                // libheif's promise, nothing here checks it: if it breaks it, old
                // memory of this process shows as pixels, in a preview that only
                // this user can read.
                pixels.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(plane.add(row * stride), row_len)
                });
            }
            RgbImage::from_raw(width, height, pixels).ok_or(HeicError::Undecodable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::import::is_vault_on_disk;
    use crate::commands::media::delete_media;
    use crate::test_support::mock_app::mock_app_with_state;
    use crate::StartupMode;
    use std::time::SystemTime;
    use tauri::test::MockRuntime;
    use tauri::App;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.heic")
    }

    /// The preview folder of this test process. Every test uses its own ids.
    fn preview_dir() -> &'static Path {
        HEIC_PREVIEW_DIR.get_or_init(|| {
            let root = tempfile::tempdir().unwrap().keep();
            root.join("heic-previews")
        })
    }

    fn files_of(dir: &Path, media_id: &str) -> Vec<String> {
        let Ok(files) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        files
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(media_id))
            .collect()
    }

    /// An in-memory vault with one HEIC photo.
    fn vault_with(photo: &Path) -> (Connection, String) {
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
        let id = uuid::Uuid::new_v4().to_string();
        db::insert_imported_media(
            &conn,
            &id,
            &entry_id,
            "IMG_1.heic",
            "image/heic",
            photo.to_str().unwrap(),
            Some(5),
            "inline",
        )
        .unwrap();
        (conn, id)
    }

    fn app_with(conn: Connection) -> App<MockRuntime> {
        preview_dir();
        mock_app_with_state(
            AppState::new(conn),
            EncryptionKeyState::new(),
            StartupMode::PasswordLocked,
        )
    }

    #[tokio::test]
    async fn heic_id_that_is_no_uuid_is_refused() {
        let app = app_with(vault_with(&fixture()).0);
        for id in [
            "",
            "../../../../../../../../etc/passwd.jpg",
            "urn:uuid:67e55044-10b1-426f-9247-bb680e5fe0c8",
            "67e55044-10b1-426f-9247-bb680e5fe0/8",
        ] {
            let result = display_media_bytes(app.handle().clone(), id.into(), false).await;
            assert_eq!(result, Err("Invalid media id".to_string()), "{id}");
        }
    }

    /// On Linux libheif refused such a photo, and a placeholder hid it.
    #[tokio::test]
    async fn heic_name_on_a_jpeg_shows_the_jpeg_itself() {
        let jpeg = b"\xff\xd8\xff\xe0\0\x10JFIF\0\x01the rest of the picture";
        let photo = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(photo.path(), jpeg).unwrap();
        let (conn, id) = vault_with(photo.path());
        let app = app_with(conn);

        for thumbnail in [false, true] {
            let shown = display_media_bytes(app.handle().clone(), id.clone(), thumbnail).await;
            assert_eq!(shown.as_deref(), Ok(&jpeg[..]), "thumbnail: {thumbnail}");
        }
        assert!(files_of(preview_dir(), &id).is_empty());

        // What Linux decides by. A real HEIC and a damaged file still go to libheif.
        assert!(is_plain_picture(photo.path()));
        assert!(!is_plain_picture(&fixture()));
        std::fs::write(photo.path(), [0; 64]).unwrap();
        assert!(!is_plain_picture(photo.path()));
    }

    #[tokio::test]
    async fn heic_locked_vault_gives_the_error_of_the_original_and_no_preview() {
        let (conn, id) = vault_with(&fixture());
        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        let app = app_with(conn);

        let original = media_bytes(
            &app.state::<AppState>(),
            &app.state::<EncryptionKeyState>(),
            &id,
        )
        .unwrap_err();
        let display = display_media_bytes(app.handle().clone(), id.clone(), false).await;

        assert_eq!(display, Err(original));
        assert!(files_of(preview_dir(), &id).is_empty());
    }

    #[test]
    fn heic_deleted_photo_takes_its_preview_along() {
        let photo = tempfile::NamedTempFile::new().unwrap();
        let (conn, id) = vault_with(photo.path());
        let app = app_with(conn);
        std::fs::create_dir_all(preview_dir()).unwrap();
        for name in [format!("{id}.jpg"), format!("{id}.attempt-1")] {
            std::fs::write(preview_dir().join(name), b"private").unwrap();
        }

        delete_media(app.state(), app.state(), id.clone()).unwrap();

        assert!(files_of(preview_dir(), &id).is_empty());
    }

    #[test]
    fn heic_sweep_deletes_orphans_only() {
        let (conn, live) = vault_with(&fixture());
        let dir = tempfile::tempdir().unwrap();
        let orphan = uuid::Uuid::new_v4();
        let old = SystemTime::now() - STALE_TEMP_FILE - Duration::from_secs(1);
        let mut expected = Vec::new();
        for (name, modified, is_kept) in [
            (format!("{live}.jpg"), old, true),
            (format!("{live}.attempt-1"), old, true),
            (format!("{orphan}.jpg"), SystemTime::now(), false),
            (format!("{orphan}.attempt-1"), SystemTime::now(), false),
            // Not ours.
            ("holiday.jpg".to_string(), old, true),
            (format!("{orphan}.png"), old, true),
            (".tmpRunning".to_string(), SystemTime::now(), true),
            (".tmpCrashed".to_string(), old, false),
        ] {
            let file = std::fs::File::create(dir.path().join(&name)).unwrap();
            file.set_modified(modified).unwrap();
            if is_kept {
                expected.push(name);
            }
        }

        sweep_orphan_previews(&conn, dir.path()).unwrap();

        let mut left = files_of(dir.path(), "");
        left.sort();
        expected.sort();
        assert_eq!(left, expected);
    }

    #[cfg(unix)]
    #[test]
    fn heic_sweep_never_follows_a_link() {
        let (conn, _) = vault_with(&fixture());
        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let file = elsewhere.join(format!("{}.jpg", uuid::Uuid::new_v4()));
        std::fs::write(&file, b"not ours").unwrap();
        let link = root.path().join("heic-previews");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();

        sweep_orphan_previews(&conn, &link).unwrap();

        assert!(file.exists());
    }

    /// Onboarding and a cloud restore hold an empty placeholder database, for
    /// which every photo looks deleted.
    #[test]
    fn heic_sweep_leaves_the_placeholder_database_alone() {
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(preview_dir()).unwrap();
        std::fs::write(preview_dir().join(format!("{id}.jpg")), b"private").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        db::schema::migrate(&conn).unwrap();

        sweep_after_unlock(&AppState::new(conn), is_vault_on_disk);

        assert_eq!(files_of(preview_dir(), &id).len(), 1);
    }

    #[cfg(target_os = "linux")]
    mod on_linux {
        use super::super::linux::*;
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;

        /// Run by `linux.sh test-media`: needs libheif and its HEVC decoder.
        #[tokio::test]
        #[ignore = "needs libheif with an HEVC decoder"]
        async fn heic_fixture_decodes_to_capped_jpeg() {
            let (conn, id) = vault_with(&fixture());
            let app = app_with(conn);
            let read = |thumbnail| display_media_bytes(app.handle().clone(), id.clone(), thumbnail);

            // As the editor and a cover do it.
            let (full, thumbnail) = tokio::join!(read(false), read(true));
            let full = full.unwrap();
            assert_eq!(thumbnail.unwrap(), full);

            let jpeg = image::load_from_memory_with_format(&full, image::ImageFormat::Jpeg)
                .unwrap()
                .to_rgb8();
            // The fixture: 2560×1440, a red, a green, a blue and a white quarter.
            assert_eq!(jpeg.dimensions(), (PREVIEW_MAX_EDGE, 1152));
            for (x, y, expected) in [
                (100, 100, [255, 0, 0]),
                (1900, 100, [0, 255, 0]),
                (100, 1000, [0, 0, 255]),
                (1900, 1000, [255, 255, 255]),
            ] {
                let pixel = jpeg.get_pixel(x, y).0;
                let is_close = pixel
                    .iter()
                    .zip(expected)
                    .all(|(&is, should): (&u8, u8)| is.abs_diff(should) < 60);
                assert!(is_close, "{pixel:?} at {x},{y}, expected {expected:?}");
            }

            assert_eq!(files_of(preview_dir(), &id), [format!("{id}.jpg")]);
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(preview_dir()), 0o700);
            assert_eq!(mode(&preview_file(preview_dir(), &id)), 0o600);
        }

        /// The size is refused as declared, before anything is decoded.
        #[tokio::test]
        #[ignore = "needs libheif"]
        async fn heic_huge_declared_size_is_refused() {
            let mut bytes = std::fs::read(fixture()).unwrap();
            let sizes: Vec<usize> = (0..bytes.len() - 16)
                .filter(|&at| &bytes[at..at + 4] == b"ispe")
                .collect();
            assert!(!sizes.is_empty());
            for at in sizes {
                // Version and flags, then width and height.
                bytes[at + 8..at + 12].copy_from_slice(&20_000u32.to_be_bytes());
            }
            let photo = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(photo.path(), bytes).unwrap();
            let (conn, id) = vault_with(photo.path());
            let app = app_with(conn);

            let result = display_media_bytes(app.handle().clone(), id.clone(), false).await;

            assert_eq!(result, Err("heic_too_large".to_string()));
            assert!(files_of(preview_dir(), &id).is_empty());
        }

        /// Where the four letters of a box type are.
        fn box_type(heic: &[u8], name: &[u8; 4]) -> usize {
            heic.windows(4).position(|four| four == name).unwrap()
        }

        /// Adds `by` to a big-endian number.
        fn grow(heic: &mut [u8], at: usize, by: u32) {
            let bytes: [u8; 4] = heic[at..at + 4].try_into().unwrap();
            heic[at..at + 4].copy_from_slice(&(u32::from_be_bytes(bytes) + by).to_be_bytes());
        }

        fn decode(heic: &[u8], max_pixels: u32) -> Result<(u32, u32), HeicError> {
            let photo = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(photo.path(), heic).unwrap();
            let picture = LibHeif::load(LIBHEIF)?.decode(photo.path(), max_pixels)?;
            Ok(picture.dimensions())
        }

        /// The fixture, cropped to 100 × 100 by a `clap` box.
        fn cropped_fixture() -> Vec<u8> {
            let mut heic = std::fs::read(fixture()).unwrap();
            let [meta, iprp, ipco, ipma, iloc] =
                [b"meta", b"iprp", b"ipco", b"ipma", b"iloc"].map(|name| box_type(&heic, name));
            // From the back, so that the places in front stay right.
            // The items: 16 bytes each, 2 to 4 say where the data is counted from
            // (0: the file), 8 to 12 where it starts.
            for item in 0..16 {
                let item = iloc + 12 + item * 16;
                if heic[item + 2..item + 4] == [0, 0] {
                    grow(&mut heic, item + 8, 41);
                }
            }
            // The main picture comes last in `ipma`, with five properties. It gets
            // an eighth one, marked as essential.
            let ipma_end = box_type(&heic, b"idat") - 4;
            assert_eq!(heic[ipma_end - 6], 5);
            heic[ipma_end - 6] = 6;
            heic.insert(ipma_end, 0x80 | 8);
            let mut clap = b"\0\0\0\x28clap".to_vec();
            for number in [100u32, 1, 100, 1, 0, 1, 0, 1] {
                clap.extend(number.to_be_bytes());
            }
            let ipco_end = ipma - 4;
            heic.splice(ipco_end..ipco_end, clap);
            for (at, by) in [(ipma + 40, 1), (ipco, 40), (iprp, 41), (meta, 41)] {
                grow(&mut heic, at - 4, by);
            }
            heic
        }

        /// The crop hides the size that is decoded. With the photo's data gone, a
        /// decode would give another error than the size check.
        #[test]
        #[ignore = "needs libheif with an HEVC decoder"]
        fn heic_crop_does_not_hide_the_coded_size() {
            let mut heic = cropped_fixture();
            assert_eq!(decode(&heic, MAX_PIXELS), Ok((100, 100)));

            // The box starts with its type and eight bytes of size.
            let pixels = box_type(&heic, b"mdat") + 12;
            heic[pixels..].fill(0);
            assert_eq!(decode(&heic, MAX_PIXELS), Err(HeicError::Undecodable));
            assert_eq!(decode(&heic, 1_000_000), Err(HeicError::TooLarge));
        }

        /// The limit holds for the tiles too, and a panorama keeps to it.
        #[test]
        #[ignore = "needs libheif with an HEVC decoder"]
        fn heic_library_limit_covers_tiles_and_spares_panoramas() {
            let mut heic = std::fs::read(fixture()).unwrap();
            let tile_size = box_type(&heic, b"ispe") + 8;
            let main_size = tile_size + 20;
            let grid = box_type(&heic, b"idat") + 4;
            // 15 tiles of 512 × 512 in one row instead of three.
            heic[main_size..main_size + 8].copy_from_slice(&[0, 0, 0x1e, 0, 0, 0, 2, 0]);
            heic[grid + 2..grid + 8].copy_from_slice(&[0, 14, 0x1e, 0, 2, 0]);
            assert_eq!(decode(&heic, 2048 * 2048), Ok((7680, 512)));

            for side in [tile_size, tile_size + 4] {
                heic[side..side + 4].copy_from_slice(&20_000u32.to_be_bytes());
            }
            assert_eq!(decode(&heic, MAX_PIXELS), Err(HeicError::TooLarge));
        }

        /// The photo may go, or the vault lock, while the decode runs.
        #[test]
        #[ignore = "needs libheif with an HEVC decoder"]
        fn heic_preview_is_not_stored_after_delete_or_lock() {
            for is_deleted in [true, false] {
                let (conn, id) = vault_with(&fixture());
                if is_deleted {
                    db::delete_media(&conn, &id).unwrap();
                } else {
                    db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
                }
                let app = app_with(conn);

                let result = make_preview(app.handle(), &id, &fixture(), preview_dir(), LIBHEIF);

                assert!(matches!(result, Err(HeicError::Media(_))), "{result:?}");
                assert!(files_of(preview_dir(), &id).is_empty());
            }
        }

        #[tokio::test]
        async fn heic_truncated_file_leaves_no_preview() {
            let bytes = std::fs::read(fixture()).unwrap();
            let photo = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(photo.path(), &bytes[..bytes.len() / 2]).unwrap();
            let (conn, id) = vault_with(photo.path());
            let app = app_with(conn);

            // Without libheif the error is another one.
            display_media_bytes(app.handle().clone(), id.clone(), false)
                .await
                .unwrap_err();

            assert!(files_of(preview_dir(), &id).is_empty());
        }

        #[test]
        fn heic_missing_library_is_reported() {
            let (conn, id) = vault_with(&fixture());
            let app = app_with(conn);

            let result = make_preview(
                app.handle(),
                &id,
                &fixture(),
                preview_dir(),
                "libheif-that-is-not-there.so",
            );

            assert_eq!(result, Err(HeicError::HeicUnavailable));
            assert!(files_of(preview_dir(), &id).is_empty());
        }

        #[test]
        fn heic_size_limits() {
            for (width, height, expected) in [
                (8064, 6048, Ok((8064, 6048))),
                (8192, 8192, Ok((8192, 8192))),
                (8192, 8193, Err(HeicError::TooLarge)),
                (16_384, 4096, Ok((16_384, 4096))),
                (16_385, 1, Err(HeicError::TooLarge)),
                (i32::MAX, i32::MAX, Err(HeicError::TooLarge)),
                (0, 100, Err(HeicError::Undecodable)),
                (100, -1, Err(HeicError::Undecodable)),
            ] {
                let size = checked_size(width, height, MAX_PIXELS);
                assert_eq!(size, expected, "{width}x{height}");
            }
        }

        /// A photo that takes the app down must not do so at every start.
        #[test]
        fn heic_photo_that_never_comes_back_is_given_up() {
            let dir = tempfile::tempdir().unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            assert_eq!(begin_attempt(dir.path(), &id), Ok(()));
            assert_eq!(begin_attempt(dir.path(), &id), Ok(()));
            assert_eq!(begin_attempt(dir.path(), &id), Err(HeicError::GaveUp));

            end_attempt(dir.path(), &id);
            assert_eq!(begin_attempt(dir.path(), &id), Ok(()));
        }

        /// libheif cannot be cancelled, so stuck decodes must not pile up.
        #[tokio::test]
        async fn heic_stuck_decode_blocks_the_next_one_instead_of_joining_it() {
            let slot: &DecodeSlot = Box::leak(Box::new(DecodeSlot::new(Duration::from_millis(50))));
            let (release, stuck) = mpsc::channel::<()>();

            let first = slot.run(move || Ok(stuck.recv().is_ok())).await;
            assert_eq!(first, Err(HeicError::Timeout));
            let second = slot
                .run(|| -> Result<(), _> { panic!("ran beside the stuck decode") })
                .await;
            assert_eq!(second, Err(HeicError::Timeout));

            release.send(()).unwrap();
            assert_eq!(slot.run(|| Ok(3)).await, Ok(3));
        }
    }
}

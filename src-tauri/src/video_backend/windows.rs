//! Windows video backend: poster frames and transcodes through Media Foundation,
//! which Windows brings along (its "N" editions do not).
//!
//! `transcode` fails closed. The caller deletes the original once it says
//! `true`, so anything that cannot be carried over faithfully (a second track,
//! HDR, a missing decoder, a source that stops early) keeps the original.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use ::windows::core::{s, w, Error, Interface, Result, GUID, HRESULT, HSTRING, PCSTR, PCWSTR};
use ::windows::Win32::Foundation::{E_ABORT, E_POINTER, HMODULE};
// Types and constants only. The crate's `MF…` functions would link the app to
// DLLs that Windows N does not have, and it would not start there: see `Api`.
use ::windows::Win32::Media::MediaFoundation as mf;
use ::windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use ::windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use super::windows_rules::{
    bgrx_to_rgb, do_start_together, is_mp4_unedited, is_too_large, reorder_delay, Container, SECOND,
};
use super::TranscodeAvailability;

/// Video bitrate per engine preset, the same as on Linux.
const PRESET_VIDEO_KBPS: [(&str, u32); 4] = [
    ("AVAssetExportPreset640x480", 1200),
    ("AVAssetExportPreset960x540", 2000),
    ("AVAssetExportPreset1280x720", 4000),
    ("AVAssetExportPreset1920x1080", 8000),
];
/// 128 kbit/s, one of the four rates of the AAC encoder.
const AUDIO_BYTES_PER_SECOND: u32 = 16_000;

/// Same as the AVFoundation poster on macOS (0.8).
const POSTER_JPEG_QUALITY: u8 = 80;

const POSTER_TIMEOUT: Duration = Duration::from_secs(15);
const TRANSCODE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How far the encoded video may end before the source does (the audio track is
/// often a little longer than the video).
const MAX_MISSING_TAIL: i64 = SECOND;

const ALL_STREAMS: u32 = mf::MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const WHOLE_FILE: u32 = mf::MF_SOURCE_READER_MEDIASOURCE.0 as u32;

/// Whether Media Foundation is installed and starts. Cached: that does not
/// change while the app runs.
pub(super) fn transcode_availability() -> TranscodeAvailability {
    static ANSWER: OnceLock<TranscodeAvailability> = OnceLock::new();
    *ANSWER.get_or_init(|| match in_session(|_| Ok(())) {
        Ok(()) => TranscodeAvailability::Available,
        Err(e) => {
            log::info!("video: no posters and no compression: {e}");
            TranscodeAvailability::Unavailable
        }
    })
}

/// Whether HEVC videos can be decoded. `NeedsCodecDownload` stands for the "HEVC
/// Video Extensions" from the Microsoft Store. Not cached: the user can install
/// them while the app runs.
pub(super) fn hevc_decode_availability() -> TranscodeAvailability {
    match in_session(has_hevc_decoder) {
        Ok(true) => TranscodeAvailability::Available,
        Ok(false) => TranscodeAvailability::NeedsCodecDownload,
        // Without Media Foundation the extensions would not help either.
        Err(e) => {
            log::info!("video: no answer about HEVC: {e}");
            TranscodeAvailability::Unavailable
        }
    }
}

// TODO(later): a video that crashes a decoder does so again at every try. The
// Linux backend leaves a marker against that, see docs/LATER.md.
pub(super) async fn extract_poster_jpeg(video: PathBuf, max_edge: usize) -> Option<Vec<u8>> {
    // A list of entries can ask for many posters at once.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = ONE_AT_A_TIME.lock().await;
    on_own_thread(POSTER_TIMEOUT, move |is_abandoned| {
        poster_jpeg(&Session::start()?, &video, max_edge, is_abandoned)
    })
    .await
    .map_err(|e| log::info!("video: no poster frame: {e}"))
    .ok()
}

// TODO(later): quitting meanwhile leaves `out`, a part of a private video, in
// the temp folder, see docs/LATER.md.
pub(super) async fn transcode(src: PathBuf, out: PathBuf, preset: &'static str) -> bool {
    on_own_thread(TRANSCODE_TIMEOUT, move |is_abandoned| {
        let result = Session::start()
            .and_then(|session| transcode_to(&session, &src, &out, preset, is_abandoned));
        // Nobody else deletes the file when the caller is gone.
        if result.is_err() || is_abandoned() {
            let _ = std::fs::remove_file(&out);
        }
        result
    })
    .await
    .map_err(|e| log::warn!("video: original kept, not compressed: {e}"))
    .is_ok()
}

/// Runs `job` on a new thread, so COM on it is never in a state that other code
/// left behind. A thread cannot be killed: after `limit`, or when the caller
/// goes away, the function given to `job` returns `true` and `job` should stop.
async fn on_own_thread<T: Send + 'static>(
    limit: Duration,
    job: impl FnOnce(&dyn Fn() -> bool) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("video".into())
        .spawn(move || {
            let result = job(&|| sender.is_closed());
            let _ = sender.send(result);
        })
        .map_err(|e| refuse(&format!("no thread for it: {e}")))?;
    match tokio::time::timeout(limit, receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(refuse("the job panicked")),
        Err(_) => Err(refuse("it took too long")),
    }
}

/// Runs a short `job` on a new thread and waits for it.
fn in_session<T: Send + 'static>(job: fn(&Session) -> Result<T>) -> Result<T> {
    std::thread::spawn(move || job(&Session::start()?))
        .join()
        .unwrap_or_else(|_| Err(refuse("the job panicked")))
}

fn refuse(reason: &str) -> Error {
    Error::new(E_ABORT, reason)
}

fn abandoned() -> Error {
    refuse("nobody waits for it any more")
}

/// Names the step in an error of the system: most of them only say "invalid
/// parameter".
fn at(step: &'static str) -> impl Fn(Error) -> Error {
    move |e| Error::new(e.code(), format!("{step}: {}", e.message()))
}

/// The functions of Media Foundation, looked up at run time.
struct Api {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    create_attributes: unsafe extern "system" fn(*mut Option<mf::IMFAttributes>, u32) -> HRESULT,
    create_media_type: unsafe extern "system" fn(*mut Option<mf::IMFMediaType>) -> HRESULT,
    create_file: unsafe extern "system" fn(
        mf::MF_FILE_ACCESSMODE,
        mf::MF_FILE_OPENMODE,
        mf::MF_FILE_FLAGS,
        PCWSTR,
        *mut Option<mf::IMFByteStream>,
    ) -> HRESULT,
    enum_transforms: unsafe extern "system" fn(
        GUID,
        mf::MFT_ENUM_FLAG,
        *const mf::MFT_REGISTER_TYPE_INFO,
        *const mf::MFT_REGISTER_TYPE_INFO,
        *mut *mut Option<mf::IMFActivate>,
        *mut u32,
    ) -> HRESULT,
    create_reader: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut Option<mf::IMFSourceReader>,
    ) -> HRESULT,
    create_writer: unsafe extern "system" fn(
        PCWSTR,
        *mut c_void,
        *mut c_void,
        *mut Option<mf::IMFSinkWriter>,
    ) -> HRESULT,
}

impl Api {
    fn get() -> Result<&'static Self> {
        static API: OnceLock<Result<Api>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref().map_err(Clone::clone)
    }

    fn load() -> Result<Self> {
        // Only from System32, never from a folder where others can put a DLL.
        // SAFETY: a system DLL, which stays loaded for good.
        let open = |name| unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let mfplat = open(w!("mfplat.dll"))?;
        let mfreadwrite = open(w!("mfreadwrite.dll"))?;
        // SAFETY: every field has the type that `mfapi.h` and `mfreadwrite.h`
        // give the function of that name.
        unsafe {
            Ok(Self {
                startup: entry_point(mfplat, s!("MFStartup"))?,
                shutdown: entry_point(mfplat, s!("MFShutdown"))?,
                create_attributes: entry_point(mfplat, s!("MFCreateAttributes"))?,
                create_media_type: entry_point(mfplat, s!("MFCreateMediaType"))?,
                create_file: entry_point(mfplat, s!("MFCreateFile"))?,
                enum_transforms: entry_point(mfplat, s!("MFTEnumEx"))?,
                create_reader: entry_point(mfreadwrite, s!("MFCreateSourceReaderFromByteStream"))?,
                create_writer: entry_point(mfreadwrite, s!("MFCreateSinkWriterFromURL"))?,
            })
        }
    }
}

/// # Safety
/// `F` must be the function pointer type of the function `name`.
unsafe fn entry_point<F: Copy>(library: HMODULE, name: PCSTR) -> Result<F> {
    let function = GetProcAddress(library, name).ok_or_else(Error::from_win32)?;
    Ok(std::mem::transmute_copy(&function))
}

/// COM and Media Foundation on this thread, until dropped. Whatever is made with
/// it must be dropped first.
struct Session {
    api: &'static Api,
}

impl Session {
    fn start() -> Result<Self> {
        let api = Api::get()?;
        // SAFETY: undone by `drop`, or right below.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            // Without its network parts: only files are read here.
            if let Err(e) = (api.startup)(mf::MF_VERSION, mf::MFSTARTUP_NOSOCKET).ok() {
                CoUninitialize();
                return Err(e);
            }
        }
        Ok(Self { api })
    }

    fn attributes(&self, flags: &[(GUID, u32)]) -> Result<mf::IMFAttributes> {
        // SAFETY: `made` passes a valid place for the result.
        let attributes = made(|out| unsafe { (self.api.create_attributes)(out, 4) })?;
        set_numbers(&attributes, flags)?;
        Ok(attributes)
    }

    fn media_type(&self, major: GUID, sub: GUID) -> Result<mf::IMFMediaType> {
        // SAFETY: `made` passes a valid place for the result.
        let kind = made(|out| unsafe { (self.api.create_media_type)(out) })?;
        // SAFETY: plain calls on a live object.
        unsafe {
            kind.SetGUID(&mf::MF_MT_MAJOR_TYPE, &major)?;
            kind.SetGUID(&mf::MF_MT_SUBTYPE, &sub)?;
        }
        Ok(kind)
    }

    /// Whole frames with square pixels.
    fn video_type(&self, sub: GUID, (width, height): (u32, u32)) -> Result<mf::IMFMediaType> {
        let kind = self.media_type(mf::MFMediaType_Video, sub)?;
        let progressive = mf::MFVideoInterlace_Progressive.0 as u32;
        set_numbers(&kind, &[(mf::MF_MT_INTERLACE_MODE, progressive)])?;
        // SAFETY: plain calls on a live object.
        unsafe {
            kind.SetUINT64(&mf::MF_MT_FRAME_SIZE, pack(width, height))?;
            kind.SetUINT64(&mf::MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        }
        Ok(kind)
    }

    /// 16-bit sound, as PCM or AAC.
    fn audio_type(&self, sub: GUID, channels: u32, rate: u32) -> Result<mf::IMFMediaType> {
        let kind = self.media_type(mf::MFMediaType_Audio, sub)?;
        set_numbers(
            &kind,
            &[
                (mf::MF_MT_AUDIO_BITS_PER_SAMPLE, 16),
                (mf::MF_MT_AUDIO_NUM_CHANNELS, channels),
                (mf::MF_MT_AUDIO_SAMPLES_PER_SECOND, rate),
            ],
        )?;
        Ok(kind)
    }

    /// Opens a file by its path. The functions that take a URL instead would
    /// decode a `%` in a folder name.
    fn file(&self, path: &Path, is_output: bool) -> Result<OpenFile> {
        let path = HSTRING::from(std::path::absolute(path)?.as_os_str());
        let (access, open) = if is_output {
            (mf::MF_ACCESSMODE_READWRITE, mf::MF_OPENMODE_DELETE_IF_EXIST)
        } else {
            (mf::MF_ACCESSMODE_READ, mf::MF_OPENMODE_FAIL_IF_NOT_EXIST)
        };
        let (create, name) = (self.api.create_file, PCWSTR(path.as_ptr()));
        // SAFETY: `path` outlives the call, `made` passes a valid place.
        made(|out| unsafe { create(access, open, mf::MF_FILEFLAGS_NONE, name, out) }).map(OpenFile)
    }
}

/// Closed when dropped, not whenever its last user in Media Foundation lets go:
/// the caller deletes or replaces the file at once.
struct OpenFile(mf::IMFByteStream);

impl OpenFile {
    fn length(&self) -> Result<u64> {
        // SAFETY: a plain call on a live object.
        unsafe { self.0.GetLength() }
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        // Fails for a finished output, which the writer has already closed.
        // SAFETY: a plain call on a live object.
        let _ = unsafe { self.0.Close() };
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the other half of `start`, on the same thread.
        unsafe {
            if let Err(e) = (self.api.shutdown)().ok() {
                log::warn!("video: Media Foundation did not shut down: {e}");
            }
            CoUninitialize();
        }
    }
}

/// The object that `create` makes.
fn made<T>(create: impl FnOnce(*mut Option<T>) -> HRESULT) -> Result<T> {
    let mut object = None;
    create(&mut object).ok()?;
    object.ok_or_else(|| E_POINTER.into())
}

fn set_numbers(target: &mf::IMFAttributes, numbers: &[(GUID, u32)]) -> Result<()> {
    for (key, number) in numbers {
        // SAFETY: a plain call on a live object.
        unsafe { target.SetUINT32(key, *number)? };
    }
    Ok(())
}

/// Media Foundation keeps a size or a ratio in one 64-bit number.
fn pack(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn unpack(pair: u64) -> (u32, u32) {
    ((pair >> 32) as u32, pair as u32)
}

fn has_hevc_decoder(session: &Session) -> Result<bool> {
    let hevc = mf::MFT_REGISTER_TYPE_INFO {
        guidMajorType: mf::MFMediaType_Video,
        guidSubtype: mf::MFVideoFormat_HEVC,
    };
    let flags =
        mf::MFT_ENUM_FLAG_SYNCMFT | mf::MFT_ENUM_FLAG_ASYNCMFT | mf::MFT_ENUM_FLAG_SORTANDFILTER;
    let (mut found, mut count) = (std::ptr::null_mut(), 0);
    // SAFETY: valid pointers. The caller owns each entry of the list, which
    // reading it out drops, and the list.
    unsafe {
        (session.api.enum_transforms)(
            mf::MFT_CATEGORY_VIDEO_DECODER,
            flags,
            &hevc,
            std::ptr::null(),
            &mut found,
            &mut count,
        )
        .ok()?;
        for index in 0..count as usize {
            drop(found.add(index).read());
        }
        CoTaskMemFree(Some(found.cast()));
    }
    Ok(count > 0)
}

/// What the file is by its first bytes: `None` unless MP4, QuickTime or
/// Matroska/WebM. A file can hold anything, whatever its name says, and Media
/// Foundation would read a playlist or an old format just as well, in the process
/// with the vault's keys. This only keeps such files out: which of its parsers
/// reads the rest is still up to Media Foundation.
fn container_of(path: &Path) -> std::io::Result<Option<Container>> {
    use std::io::Read;
    let mut head = [0; 8];
    let mut file = std::fs::File::open(path)?;
    if let Err(e) = file.read_exact(&mut head) {
        return match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Ok(None),
            _ => Err(e),
        };
    }
    Ok(Container::of(&head))
}

/// An opened video file.
struct Source {
    // Before `file`: fields are dropped in this order.
    reader: mf::IMFSourceReader,
    file: OpenFile,
    container: Container,
    video: Vec<u32>,
    audio: Vec<u32>,
    duration: i64,
}

/// What one call of [`Source::read`] brought.
struct Reading {
    time: i64,
    sample: Option<mf::IMFSample>,
    is_end: bool,
    has_new_format: bool,
}

impl Reading {
    fn end(&self) -> i64 {
        // SAFETY: a plain call on a live object.
        let length = (self.sample.as_ref()).and_then(|s| unsafe { s.GetSampleDuration() }.ok());
        self.time.saturating_add(length.unwrap_or(0))
    }
}

impl Source {
    fn open(session: &Session, path: &Path) -> Result<Self> {
        let container = container_of(path)?.ok_or_else(|| refuse("not a video file"))?;
        let file = session.file(path, false)?;
        // Lets the reader scale frames and change their format by itself.
        let options =
            session.attributes(&[(mf::MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)])?;
        let create = session.api.create_reader;
        // SAFETY: live objects, and `made` passes a valid place for the result.
        let reader = made(|out| unsafe { create(file.0.as_raw(), options.as_raw(), out) })?;

        let (mut video, mut audio) = (Vec::new(), Vec::new());
        // SAFETY: plain calls on live objects.
        unsafe {
            for stream in 0.. {
                let major = match reader.GetNativeMediaType(stream, 0) {
                    Ok(kind) => kind.GetMajorType()?,
                    Err(e) if e.code() == mf::MF_E_INVALIDSTREAMNUMBER => break,
                    Err(e) => return Err(e),
                };
                if major == mf::MFMediaType_Video {
                    video.push(stream);
                } else if major == mf::MFMediaType_Audio {
                    audio.push(stream);
                }
            }
            reader.SetStreamSelection(ALL_STREAMS, false)?;
            let duration = reader.GetPresentationAttribute(WHOLE_FILE, &mf::MF_PD_DURATION)?;
            let duration = i64::try_from(u64::try_from(&duration)?).unwrap_or(i64::MAX);
            Ok(Self {
                reader,
                file,
                container,
                video,
                audio,
                duration,
            })
        }
    }

    fn first_video(&self) -> Result<u32> {
        (self.video.first().copied()).ok_or_else(|| refuse("a file without a video track"))
    }

    fn stored_type(&self, stream: u32) -> Result<mf::IMFMediaType> {
        // SAFETY: a plain call on a live object.
        unsafe { self.reader.GetNativeMediaType(stream, 0) }
    }

    /// Makes [`Source::read`] return `stream` in this format, and returns the
    /// full description of what will come.
    fn decode(&self, stream: u32, wanted: &mf::IMFMediaType) -> Result<mf::IMFMediaType> {
        // SAFETY: plain calls on live objects.
        unsafe {
            self.reader.SetStreamSelection(stream, true)?;
            self.reader.SetCurrentMediaType(stream, None, wanted)?;
            self.reader.GetCurrentMediaType(stream)
        }
    }

    fn read(&self, stream: u32) -> Result<Reading> {
        let (mut flags, mut time, mut sample) = (0, 0, None);
        // SAFETY: valid places for the results.
        unsafe {
            self.reader.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )?;
        }
        let has = |flag: mf::MF_SOURCE_READER_FLAG| flags & flag.0 as u32 != 0;
        if has(mf::MF_SOURCE_READERF_ERROR) {
            return Err(refuse("the file cannot be decoded"));
        }
        Ok(Reading {
            time,
            sample,
            is_end: has(mf::MF_SOURCE_READERF_ENDOFSTREAM),
            has_new_format: has(mf::MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED),
        })
    }
}

/// The size a player shows: square pixels, upright. The reader turns and
/// stretches the frames itself when it is asked for this shape.
fn display_size(stored: &mf::IMFMediaType) -> Result<(u32, u32)> {
    // SAFETY: plain calls on a live object.
    let ((width, height), (numer, denom), turned_by) = unsafe {
        (
            unpack(stored.GetUINT64(&mf::MF_MT_FRAME_SIZE)?),
            (stored.GetUINT64(&mf::MF_MT_PIXEL_ASPECT_RATIO)).map_or((1, 1), unpack),
            stored.GetUINT32(&mf::MF_MT_VIDEO_ROTATION).unwrap_or(0),
        )
    };
    if width == 0 || height == 0 || numer == 0 || denom == 0 {
        return Err(refuse("a video without a size"));
    }
    if is_too_large(width, height) {
        return Err(refuse("the frames are too large"));
    }
    let width = (u64::from(width) * u64::from(numer) / u64::from(denom)).clamp(1, 65_536) as u32;
    Ok(if turned_by % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    })
}

/// Whether the colours are HDR, or at least BT.2020: Windows does not pass on the
/// curve when the file states its colours outside the video stream, as phones do.
fn is_hdr(stored: &mf::IMFMediaType) -> bool {
    // SAFETY: a plain call on a live object.
    let number = |key| unsafe { stored.GetUINT32(key) }.map_or(0, |number| number as i32);
    let curves = [mf::MFVideoTransFunc_2084.0, mf::MFVideoTransFunc_HLG.0];
    let matrices = [
        mf::MFVideoTransferMatrix_BT2020_10.0,
        mf::MFVideoTransferMatrix_BT2020_12.0,
    ];
    curves.contains(&number(&mf::MF_MT_TRANSFER_FUNCTION))
        || matrices.contains(&number(&mf::MF_MT_YUV_MATRIX))
        || number(&mf::MF_MT_VIDEO_PRIMARIES) == mf::MFVideoPrimaries_BT2020.0
}

/// How the colours of a video are meant. The output must say so: a player that
/// has to guess goes by the size, which a transcode changes.
fn colours(stored: &mf::IMFMediaType) -> Result<[(GUID, u32); 4]> {
    // SAFETY: a plain call on a live object.
    let (_, height) = unpack(unsafe { stored.GetUINT64(&mf::MF_MT_FRAME_SIZE)? });
    let (primaries, matrix) = if height < 720 {
        (
            mf::MFVideoPrimaries_SMPTE170M,
            mf::MFVideoTransferMatrix_BT601,
        )
    } else {
        (mf::MFVideoPrimaries_BT709, mf::MFVideoTransferMatrix_BT709)
    };
    let stated = |key: GUID, guess: i32| {
        // SAFETY: a plain call on a live object. Zero means unknown.
        let number = unsafe { stored.GetUINT32(&key) }.unwrap_or(0);
        (key, if number == 0 { guess as u32 } else { number })
    };
    Ok([
        stated(mf::MF_MT_VIDEO_PRIMARIES, primaries.0),
        stated(mf::MF_MT_TRANSFER_FUNCTION, mf::MFVideoTransFunc_709.0),
        stated(mf::MF_MT_YUV_MATRIX, matrix.0),
        // Full range is converted: H.264 video is rarely marked as such, and
        // then some players ignore it.
        (
            mf::MF_MT_VIDEO_NOMINAL_RANGE,
            mf::MFNominalRange_16_235.0 as u32,
        ),
    ])
}

/// The largest size of the same shape inside `limit`, which turns with the
/// video: an upright clip gets 540x960 from the 960x540 preset, as on macOS.
/// Never enlarges. The sides are even, because H.264 needs that.
fn fit((width, height): (u32, u32), limit: (u32, u32)) -> (u32, u32) {
    let (long, short) = (limit.0.max(limit.1), limit.0.min(limit.1));
    let (max_width, max_height) = if height > width {
        (short, long)
    } else {
        (long, short)
    };
    let ratio = |max: u32, side: u32| f64::from(max) / f64::from(side);
    let scale = ratio(max_width, width)
        .min(ratio(max_height, height))
        .min(1.0);
    let even = |side: u32| ((f64::from(side) * scale / 2.0).round() as u32 * 2).max(2);
    (even(width), even(height))
}

fn poster_jpeg(
    session: &Session,
    video: &Path,
    max_edge: usize,
    is_abandoned: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    let source = Source::open(session, video)?;
    let stream = source.first_video()?;
    // Same bounds as the macOS backend.
    let edge = max_edge.clamp(64, 4096) as u32;
    let size = fit(display_size(&source.stored_type(stream)?)?, (edge, edge));
    let wanted = session.video_type(mf::MFVideoFormat_RGB32, size)?;
    source.decode(stream, &wanted)?;

    // The very first frame is often black.
    let position = (source.duration / 10).min(SECOND);
    // SAFETY: a plain call on a live object; the zero GUID means 100 ns units.
    let seek = unsafe { (source.reader).SetCurrentPosition(&GUID::zeroed(), &position.into()) };
    if let Err(e) = seek {
        log::debug!("video: decoding from the start, no seek: {e}");
    }
    // A seek ends at the key frame before the position.
    let mut frame = None;
    loop {
        if is_abandoned() {
            return Err(abandoned());
        }
        let reading = source.read(stream)?;
        let (is_enough, is_end) = (reading.end() > position, reading.is_end);
        let is_frame = reading.sample.is_some();
        frame = reading.sample.or(frame);
        if is_end || (is_frame && is_enough) {
            break;
        }
    }
    let frame = frame.ok_or_else(|| refuse("a video without frames"))?;
    // SAFETY: a plain call on a live object.
    let format = unsafe { source.reader.GetCurrentMediaType(stream)? };
    encode_jpeg(&frame, &format)
}

fn encode_jpeg(frame: &mf::IMFSample, format: &mf::IMFMediaType) -> Result<Vec<u8>> {
    // SAFETY: plain calls on live objects.
    let ((width, height), buffer) = unsafe {
        (
            unpack(format.GetUINT64(&mf::MF_MT_FRAME_SIZE)?),
            frame.ConvertToContiguousBuffer()?,
        )
    };
    let pixels = LockedFrame::lock(&buffer.cast()?)?
        .to_rgb(width, height)
        .and_then(|rgb| image::RgbImage::from_raw(width, height, rgb))
        .ok_or_else(|| refuse("a frame smaller than its format says"))?;
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, POSTER_JPEG_QUALITY)
        .encode_image(&pixels)
        .map_err(|e| refuse(&e.to_string()))?;
    Ok(jpeg)
}

/// The BGRX pixels of a frame, unlocked when dropped.
struct LockedFrame<'a> {
    buffer: &'a mf::IMF2DBuffer2,
    bytes: *const u8,
    length: usize,
    /// Where the top row starts in `bytes`.
    top: usize,
    /// From one row to the next. Negative when the bottom row comes first.
    pitch: isize,
}

impl<'a> LockedFrame<'a> {
    fn lock(buffer: &'a mf::IMF2DBuffer2) -> Result<Self> {
        let (mut top, mut pitch) = (std::ptr::null_mut(), 0);
        let (mut bytes, mut length) = (std::ptr::null_mut(), 0);
        // SAFETY: valid places for the results; undone by `drop`.
        unsafe {
            buffer.Lock2DSize(
                mf::MF2DBuffer_LockFlags_Read,
                &mut top,
                &mut pitch,
                &mut bytes,
                &mut length,
            )?;
        }
        Ok(Self {
            buffer,
            bytes,
            length: length as usize,
            top: (top as usize).wrapping_sub(bytes as usize),
            pitch: pitch as isize,
        })
    }

    /// `None` when a row is missing.
    fn to_rgb(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        if self.bytes.is_null() {
            return None;
        }
        // SAFETY: the lock gave this many bytes, and they stay until `drop`.
        let bytes = unsafe { std::slice::from_raw_parts(self.bytes, self.length) };
        bgrx_to_rgb(bytes, self.top, self.pitch, width, height)
    }
}

impl Drop for LockedFrame<'_> {
    fn drop(&mut self) {
        // SAFETY: the other half of `lock`.
        if let Err(e) = unsafe { self.buffer.Unlock2D() } {
            log::warn!("video: a frame stays locked: {e}");
        }
    }
}

/// What the encoder must know about decoded data: the frame size, or the number
/// of channels and the sample rate.
type Layout = (Option<u64>, Option<u32>, Option<u32>);

fn layout(decoded: &mf::IMFMediaType) -> Layout {
    // SAFETY: plain calls on a live object.
    unsafe {
        (
            decoded.GetUINT64(&mf::MF_MT_FRAME_SIZE).ok(),
            decoded.GetUINT32(&mf::MF_MT_AUDIO_NUM_CHANNELS).ok(),
            decoded.GetUINT32(&mf::MF_MT_AUDIO_SAMPLES_PER_SECOND).ok(),
        )
    }
}

/// One stream on its way from the source to the output.
struct Track {
    from: u32,
    to: u32,
    layout: Layout,
    /// What to take off every time, known from the first sample.
    delay: Option<i64>,
    /// The end of what has been read.
    reached: i64,
    is_done: bool,
}

fn transcode_to(
    session: &Session,
    src: &Path,
    out: &Path,
    preset: &str,
    is_abandoned: &dyn Fn() -> bool,
) -> Result<()> {
    let source = Source::open(session, src)?;
    if source.container == Container::Mp4 && !is_mp4_unedited(&mut std::fs::File::open(src)?)? {
        return Err(refuse("the file says to play its tracks in another way"));
    }
    let file = session.file(out, true)?;
    let result = write_tracks(session, &source, &file, preset, is_abandoned);
    drop(file);
    result?;

    // The original is deleted after this, and a writer that reports success is
    // no proof of a file that plays.
    let written = Source::open(session, out)?;
    let is_whole = written.duration.saturating_add(MAX_MISSING_TAIL) >= source.duration
        && written.audio.len() == source.audio.len();
    if !is_whole {
        return Err(refuse("the new file lacks a part"));
    }
    poster_jpeg(session, out, 64, is_abandoned).map(|_| ())
}

fn write_tracks(
    session: &Session,
    source: &Source,
    file: &OpenFile,
    preset: &str,
    is_abandoned: &dyn Fn() -> bool,
) -> Result<()> {
    let kbps = (PRESET_VIDEO_KBPS.iter())
        .find_map(|(name, kbps)| (*name == preset).then_some(*kbps))
        .ok_or_else(|| refuse("unknown preset"))?;
    let limit = super::preset_box(preset).ok_or_else(|| refuse("unknown preset"))?;
    if source.video.len() > 1 || source.audio.len() > 1 {
        return Err(refuse("a second video or audio track would be lost"));
    }
    // Without `MF_MPEG4SINK_MOOV_BEFORE_MDAT` (the index in front, for streaming):
    // on Windows 11 26H2 the writer then reported success for files that
    // could not be read back.
    let options = session.attributes(&[])?;
    // SAFETY: a plain call on a live object.
    unsafe {
        options.SetGUID(
            &mf::MF_TRANSCODE_CONTAINERTYPE,
            &mf::MFTranscodeContainerType_MPEG4,
        )?;
    }
    let create = session.api.create_writer;
    // SAFETY: live objects, and `made` passes a valid place for the result.
    let writer =
        made(|out| unsafe { create(PCWSTR::null(), file.0.as_raw(), options.as_raw(), out) })
            .map_err(at("create the writer"))?;

    let video = source.first_video()?;
    let mut tracks = vec![add_video(session, source, &writer, video, limit, kbps)?];
    if let Some(&audio) = source.audio.first() {
        tracks.push(add_audio(session, source, &writer, audio)?);
    }
    let source_length = source.file.length()?;
    let mut starts = Vec::new();
    // SAFETY: plain calls on live objects.
    unsafe {
        writer.BeginWriting().map_err(at("begin"))?;
        // Always the stream that is behind, so neither has to be buffered.
        while let Some(track) = (tracks.iter_mut())
            .filter(|track| !track.is_done)
            .min_by_key(|track| track.reached)
        {
            if is_abandoned() {
                return Err(abandoned());
            }
            // The caller only keeps a smaller file, so do not fill the disk with
            // a larger one.
            if file.length()? >= source_length {
                return Err(refuse("no smaller than the original"));
            }
            let reading = source.read(track.from)?;
            // Also set for the first frame, once the decoder has seen it.
            if reading.has_new_format
                && layout(&source.reader.GetCurrentMediaType(track.from)?) != track.layout
            {
                return Err(refuse("the format changes in the middle"));
            }
            track.reached = track.reached.max(reading.end());
            if let Some(sample) = &reading.sample {
                let delay = match track.delay {
                    Some(delay) => delay,
                    None => {
                        let is_video = track.from == video;
                        let delay = reorder_delay(reading.time, is_video, source.container);
                        starts.push(reading.time - delay);
                        if !do_start_together(&starts) {
                            return Err(refuse("the sound and the picture start apart"));
                        }
                        *track.delay.insert(delay)
                    }
                };
                sample.SetSampleTime(reading.time - delay)?;
                writer.WriteSample(track.to, sample).map_err(at("write"))?;
            }
            if reading.is_end {
                writer
                    .NotifyEndOfSegment(track.to)
                    .map_err(at("end a track"))?;
                track.is_done = true;
            }
        }
        // A damaged file can end early without an error.
        if tracks[0].reached.saturating_add(MAX_MISSING_TAIL) < source.duration {
            return Err(refuse("the video ended before its file did"));
        }
        writer.Finalize().map_err(at("finish"))
    }
}

fn add_video(
    session: &Session,
    source: &Source,
    writer: &mf::IMFSinkWriter,
    from: u32,
    limit: (u32, u32),
    kbps: u32,
) -> Result<Track> {
    let stored = source.stored_type(from)?;
    if is_hdr(&stored) {
        // Without tone mapping the result would look washed out, for good.
        return Err(refuse("HDR video"));
    }
    // SAFETY: a plain call on a live object.
    let rate = unsafe { stored.GetUINT64(&mf::MF_MT_FRAME_RATE) };
    let size = fit(display_size(&stored)?, limit);
    // Asked of both sides, so nothing is converted, and written into the file.
    let colours = colours(&stored)?;
    let wanted = session.video_type(mf::MFVideoFormat_NV12, size)?;
    set_numbers(&wanted, &colours)?;
    let frames = source.decode(from, &wanted)?;

    let encoded = session.video_type(mf::MFVideoFormat_H264, size)?;
    set_numbers(&encoded, &colours)?;
    set_numbers(
        &encoded,
        &[
            (mf::MF_MT_AVG_BITRATE, kbps * 1000),
            (
                mf::MF_MT_MPEG2_PROFILE,
                mf::eAVEncH264VProfile_High.0 as u32,
            ),
        ],
    )?;
    // SAFETY: plain calls on live objects.
    unsafe {
        // Only a hint for the encoder: every frame keeps its own time.
        encoded.SetUINT64(&mf::MF_MT_FRAME_RATE, rate.unwrap_or(pack(30, 1)))?;
        let to = writer.AddStream(&encoded).map_err(at("add the video"))?;
        writer
            .SetInputMediaType(to, &frames, None)
            .map_err(at("encode the video"))?;
        Ok(Track::new(from, to, layout(&frames)))
    }
}

fn add_audio(
    session: &Session,
    source: &Source,
    writer: &mf::IMFSinkWriter,
    from: u32,
) -> Result<Track> {
    let stored = source.stored_type(from)?;
    // SAFETY: plain calls on a live object.
    let (channels, rate) = unsafe {
        (
            stored.GetUINT32(&mf::MF_MT_AUDIO_NUM_CHANNELS)?,
            stored.GetUINT32(&mf::MF_MT_AUDIO_SAMPLES_PER_SECOND)?,
        )
    };
    // What the AAC encoder takes.
    let channels = channels.clamp(1, 2);
    let rate = if rate == 44_100 { rate } else { 48_000 };

    let wanted = session.audio_type(mf::MFAudioFormat_PCM, channels, rate)?;
    set_numbers(
        &wanted,
        &[
            (mf::MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 2),
            (mf::MF_MT_AUDIO_AVG_BYTES_PER_SECOND, channels * 2 * rate),
        ],
    )?;
    let sound = source.decode(from, &wanted)?;
    let encoded = session.audio_type(mf::MFAudioFormat_AAC, channels, rate)?;
    let bitrate = (mf::MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_BYTES_PER_SECOND);
    set_numbers(&encoded, &[bitrate])?;
    // SAFETY: plain calls on live objects.
    unsafe {
        let to = writer.AddStream(&encoded).map_err(at("add the sound"))?;
        writer
            .SetInputMediaType(to, &sound, None)
            .map_err(at("encode the sound"))?;
        Ok(Track::new(from, to, layout(&sound)))
    }
}

impl Track {
    fn new(from: u32, to: u32, layout: Layout) -> Self {
        Self {
            from,
            to,
            layout,
            delay: None,
            reached: 0,
            is_done: false,
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::video_backend::{extract_poster_jpeg, transcode};
    use image::RgbImage;

    const STANDARD: &str = "AVAssetExportPreset960x540";

    /// 1280x720, 2 s, H.264 and stereo AAC, with its index in front.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video_1280x720_2s.mp4")
    }

    /// The fixture with a megabyte of filler at its end. It is so small that its
    /// transcode is larger, which is given up.
    fn large_fixture_bytes() -> Vec<u8> {
        const FILLER: u32 = 1 << 20;
        let mut bytes = std::fs::read(fixture()).unwrap();
        bytes.extend(FILLER.to_be_bytes());
        bytes.extend(b"free");
        bytes.resize(bytes.len() - 8 + FILLER as usize, 0);
        bytes
    }

    fn large_fixture(dir: &Path) -> PathBuf {
        let path = dir.join("large.mp4");
        std::fs::write(&path, large_fixture_bytes()).unwrap();
        path
    }

    /// The same as a phone held upright stores it: the same frames, with a
    /// "show this turned 90 degrees clockwise" matrix in the video track.
    fn sideways_fixture(dir: &Path) -> PathBuf {
        let mut bytes = large_fixture_bytes();
        let track_header = bytes.windows(4).position(|w| w == b"tkhd").unwrap();
        let turned: [i32; 9] = [0, 1 << 16, 0, -(1 << 16), 0, 0, 720 << 16, 0, 1 << 30];
        let matrix: Vec<u8> = turned.iter().flat_map(|n| n.to_be_bytes()).collect();
        bytes[track_header + 44..][..36].copy_from_slice(&matrix);
        let path = dir.join("sideways.mp4");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    async fn poster(video: &Path, max_edge: usize) -> RgbImage {
        let jpeg = extract_poster_jpeg(video.to_path_buf(), max_edge)
            .await
            .expect("a poster frame");
        image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .expect("the poster is a JPEG")
            .into_rgb8()
    }

    /// The numbers of video and audio tracks, and the colours.
    fn tracks(video: &Path) -> (usize, usize, [(GUID, u32); 4]) {
        let session = Session::start().unwrap();
        let source = Source::open(&session, video).unwrap();
        let stored = source.stored_type(source.video[0]).unwrap();
        (
            source.video.len(),
            source.audio.len(),
            colours(&stored).unwrap(),
        )
    }

    /// When the first frame shows, in 100 ns.
    fn first_frame(video: &Path) -> i64 {
        let session = Session::start().unwrap();
        let source = Source::open(&session, video).unwrap();
        let wanted = session.video_type(mf::MFVideoFormat_NV12, (960, 540));
        source.decode(source.video[0], &wanted.unwrap()).unwrap();
        source.read(source.video[0]).unwrap().time
    }

    /// Fails for another picture, a turned or mirrored one, and wrong colours.
    fn assert_same_picture(actual: &RgbImage, expected: &RgbImage) {
        assert_eq!(actual.dimensions(), expected.dimensions());
        let sum: u64 = (actual.as_raw().iter().zip(expected.as_raw()))
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = sum as f64 / actual.as_raw().len() as f64;
        assert!(mean < 8.0, "mean difference per channel: {mean:.1}");
    }

    #[tokio::test]
    async fn media_foundation_poster_is_upright_and_fits() {
        let dir = tempfile::tempdir().unwrap();
        let level = poster(&fixture(), 480).await;
        assert_eq!(level.dimensions(), (480, 270));
        // The test pattern: a blue bar in the middle, and a rainbow that starts
        // with orange near the bottom left, where the top is black.
        let [r, g, b] = level.get_pixel(210, 60).0;
        assert!(r < 80 && g < 80 && b > 180, "blue bar: {r} {g} {b}");
        let [r, _, b] = level.get_pixel(20, 220).0;
        assert!(r > 180 && b < 80, "rainbow: {r} {b}");

        let turned = poster(&sideways_fixture(dir.path()), 480).await;
        assert_same_picture(&turned, &image::imageops::rotate90(&level));
    }

    #[tokio::test]
    async fn media_foundation_transcode_keeps_picture_and_sound() {
        let sources = tempfile::tempdir().unwrap();
        for (src, size) in [
            (large_fixture(sources.path()), (960, 540)),
            (sideways_fixture(sources.path()), (540, 960)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("out.mp4");
            assert!(transcode(src.clone(), out.clone(), STANDARD).await);
            // Nothing beside the result, such as a scratch file.
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

            // Its own size, because a poster is never enlarged.
            assert_eq!(poster(&out, 4096).await.dimensions(), size);
            assert_same_picture(&poster(&out, 480).await, &poster(&src, 480).await);
            assert_eq!(tracks(&out), tracks(&src));
            // The sound starts at 0. One frame late is the encoder's own order.
            assert!(first_frame(&src) > 600_000 && first_frame(&out) < 400_000);
        }
    }

    /// The caller puts the result in the place of an `.mp4` source at once, so
    /// nothing here may still have the source open. The steps are those of
    /// `install_transcode`.
    #[tokio::test]
    async fn media_foundation_lets_go_of_the_source_when_it_is_done() {
        let dir = tempfile::tempdir().unwrap();
        for has_poster in [false, true, false, true] {
            let src = large_fixture(dir.path());
            let (out, part) = (dir.path().join("out.mp4"), dir.path().join("part"));
            if has_poster {
                assert!(extract_poster_jpeg(src.clone(), 480).await.is_some());
            }
            assert!(transcode(src.clone(), out.clone(), STANDARD).await);
            std::fs::copy(&out, &part).unwrap();
            std::fs::rename(&part, &src).expect("the source can be replaced");
            std::fs::remove_file(&out).expect("the result can be deleted");

            assert!(extract_poster_jpeg(src.clone(), 480).await.is_some());
            std::fs::remove_file(&src).expect("the clip can be deleted after a poster");
        }
    }

    /// The app relies on this when a clip is deleted while it is compressed: if
    /// it ever fails, a video that the user deleted could stay on disk.
    #[test]
    fn a_clip_being_read_can_still_be_deleted_and_replaced() {
        let session = Session::start().unwrap();
        for is_replaced in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let clip = large_fixture(dir.path());
            let source = Source::open(&session, &clip).unwrap();
            let video = source.first_video().unwrap();
            let wanted = session.video_type(mf::MFVideoFormat_NV12, (960, 540));
            source.decode(video, &wanted.unwrap()).unwrap();
            assert!(source.read(video).unwrap().sample.is_some());

            if is_replaced {
                let other = dir.path().join("other.mp4");
                std::fs::write(&other, b"another file").unwrap();
                std::fs::rename(&other, &clip).expect("replaced while it is read");
                assert_eq!(std::fs::read(&clip).unwrap(), b"another file");
            } else {
                std::fs::remove_file(&clip).expect("deleted while it is read");
                assert!(!clip.exists());
            }

            // The reader goes on or gives up, but comes to an end: the clip has
            // 60 frames.
            let is_over = (0..1000).any(|_| source.read(video).map_or(true, |r| r.is_end));
            assert!(is_over, "replaced: {is_replaced}");
        }
    }

    /// The original is deleted after `true`, so half a video must never pass.
    #[tokio::test]
    async fn media_foundation_refuses_a_broken_source_and_leaves_no_file() {
        let sources = tempfile::tempdir().unwrap();
        let whole = large_fixture_bytes();
        let media = whole.windows(4).position(|w| w == b"mdat").unwrap();
        // Primaries, curve and matrix of the colour box: BT.2020 with HLG.
        let mut hdr = whole.clone();
        let colours = hdr.windows(8).position(|w| w == b"colrnclx").unwrap();
        hdr[colours + 8..][..6].copy_from_slice(&[0, 9, 0, 18, 0, 9]);
        // Windows reports a late picture when the frames themselves are late, and
        // says nothing when an edit list holds back a track or skips a part.
        let mut late = whole.clone();
        let offsets = late.windows(4).position(|w| w == b"ctts").unwrap() + 4;
        let count = u32::from_be_bytes(late[offsets + 4..][..4].try_into().unwrap());
        for index in 0..count as usize {
            let offset = &mut late[offsets + 12 + 8 * index..][..4];
            let half_a_second = 15_360 / 2 + u32::from_be_bytes((&*offset).try_into().unwrap());
            offset.copy_from_slice(&half_a_second.to_be_bytes());
        }
        let mut trimmed = whole.clone();
        let edits = trimmed.windows(4).position(|w| w == b"elst").unwrap() + 4;
        trimmed[edits + 12..][..4].copy_from_slice(&15_360u32.to_be_bytes());
        for (name, bytes) in [
            ("late.mp4", &late[..]),
            ("trimmed.mp4", &trimmed),
            ("cut.mp4", &whole[..media + 20_000]),
            ("hdr.mp4", &hdr),
            // The transcode would be larger than this one.
            ("small.mp4", &std::fs::read(fixture()).unwrap()),
            ("text.mp4", b"not a video, whatever its name says"),
            ("empty.mp4", b""),
        ] {
            let src = sources.path().join(name);
            std::fs::write(&src, bytes).unwrap();
            let dir = tempfile::tempdir().unwrap();
            assert!(
                !transcode(src.clone(), dir.path().join("out.mp4"), STANDARD).await,
                "{name}"
            );
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{name}");
            if name == "text.mp4" || name == "empty.mp4" {
                assert!(extract_poster_jpeg(src, 480).await.is_none(), "{name}");
            }
        }
    }
}

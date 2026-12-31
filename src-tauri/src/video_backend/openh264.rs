//! Cisco's OpenH264 library, for systems without an H.264 codec of their own:
//! its download, and two GStreamer elements that decode and encode with it.
//!
//! The library is never part of Memlore's own files. It is fetched only after
//! the user agrees in Settings, straight from Cisco, because Cisco's patent
//! licence covers nothing else. Every byte is pinned here: nothing reaches the
//! disk before both SHA-256 hashes match, and the hash of the installed file is
//! checked again before every load.
//!
//! The elements make the codec one more choice inside the pipelines of
//! `linux.rs`, so all the limits there (allowed formats, frame sizes, time and
//! output limits, crash markers) hold for it without a second code path.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::c_int;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use gst::glib;
use gst_video::prelude::*;
use gst_video::subclass::prelude::*;
use gst_video::video_codec_state::Readable;
use gst_video::{VideoCodecFrame, VideoCodecState, VideoFormat, VideoFrameRef, VideoInfo};
use gstreamer as gst;
use gstreamer_video as gst_video;
use openh264::encoder::{
    BitRate, ColorPrimaries, EncoderConfig, FrameRate, FrameType, IntraFramePeriod,
    MatrixCoefficients, RateControlMode, TransferCharacteristics, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;
use openh264_sys2::{dsErrorFree, SBufferInfo, SSysMEMBuffer};
use sha2::{Digest, Sha256};
use url::Url;

use super::linux::{fail, is_size_too_large, is_too_large, reset_availability};
use super::{CodecDownload, CodecDownloadState};

/// One downloadable build of the library.
#[derive(Clone)]
struct CatalogEntry {
    version: Cow<'static, str>,
    url: Cow<'static, str>,
    /// The only host the download may be redirected to.
    host: Cow<'static, str>,
    archive_sha256: Cow<'static, str>,
    archive_bytes: usize,
    library_sha256: Cow<'static, str>,
    library_bytes: usize,
}

const CISCO_HOST: Cow<'static, str> = Cow::Borrowed("ciscobinary.openh264.org");
const VERSION: Cow<'static, str> = Cow::Borrowed("2.7.0");

/// The build for this CPU, if Cisco has one. The library's hash must be in the
/// list of the pinned `openh264-sys2` crate too, or that refuses to load it.
#[cfg(target_arch = "x86_64")]
const CISCO_BUILD: Option<CatalogEntry> = Some(CatalogEntry {
    version: VERSION,
    url: Cow::Borrowed("https://ciscobinary.openh264.org/libopenh264-2.7.0-linux64.8.so.bz2"),
    host: CISCO_HOST,
    archive_sha256: Cow::Borrowed(
        "44ad0dd2c5af2bac84d26f89f2eb4e268708b8739323d15d33837f7221ce4980",
    ),
    archive_bytes: 628_667,
    library_sha256: Cow::Borrowed(
        "1522f873a482923c5ec018a4415e1866898197528828c50f90fd300c94620df3",
    ),
    library_bytes: 1_701_040,
});
#[cfg(target_arch = "aarch64")]
const CISCO_BUILD: Option<CatalogEntry> = Some(CatalogEntry {
    version: VERSION,
    url: Cow::Borrowed("https://ciscobinary.openh264.org/libopenh264-2.7.0-linux-arm64.8.so.bz2"),
    host: CISCO_HOST,
    archive_sha256: Cow::Borrowed(
        "74c7a1d02003d80daf2b4bc7bbb02f73e5548debd4c158b495e1f83d80ebd136",
    ),
    archive_bytes: 629_040,
    library_sha256: Cow::Borrowed(
        "9ac664b0154fd0868491c2a904397b8a05779874c0603b8b1f16ad15de1ffd82",
    ),
    library_bytes: 1_505_912,
});
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const CISCO_BUILD: Option<CatalogEntry> = None;

const MAX_REDIRECTS: usize = 3;
/// How long the server may stay silent.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// For the whole download, so that a trickle of bytes ends too.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Why the codec is not usable. `code` is what the frontend gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CodecError {
    /// Cisco has no build for this CPU.
    Unsupported,
    /// A download or a removal is already running.
    Busy,
    Network,
    RedirectRefused,
    Stalled,
    /// More bytes than pinned, on the wire or unpacked.
    TooLarge,
    HashMismatch,
    Storage,
    /// The installed file was changed, or cannot be loaded.
    Unusable,
}

impl CodecError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Busy => "busy",
            Self::Network | Self::Stalled => "network",
            Self::RedirectRefused | Self::TooLarge | Self::HashMismatch => "verification",
            Self::Storage => "storage",
            Self::Unusable => "unusable",
        }
    }
}

/// The app's data folder. Set once at startup, before anything probes.
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
/// Held by a running download or removal.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Why the last download failed, until the next one or a removal.
static LAST_FAILURE: Mutex<Option<CodecError>> = Mutex::new(None);

pub(super) fn set_data_dir(data_dir: &Path) {
    let _ = DATA_DIR.set(data_dir.to_path_buf());
}

fn last_failure() -> MutexGuard<'static, Option<CodecError>> {
    LAST_FAILURE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether this machine could use the codec after a download.
pub(super) fn is_offered() -> bool {
    CISCO_BUILD.is_some()
}

/// The catalog entry and where its library is installed.
fn installation() -> Result<(CatalogEntry, PathBuf), CodecError> {
    let entry = CISCO_BUILD.ok_or(CodecError::Unsupported)?;
    let data_dir = DATA_DIR.get().ok_or(CodecError::Storage)?;
    let path = library_path(data_dir, &entry.version).ok_or(CodecError::Storage)?;
    Ok((entry, path))
}

/// `None` where there is nothing to offer. Reads and loads the library, so keep
/// it off the main thread.
pub(super) fn status() -> Option<CodecDownload> {
    let entry = CISCO_BUILD?;
    let state = if CHANGING.try_lock().is_err() {
        CodecDownloadState::Downloading
    } else if let Some(error) = *last_failure() {
        CodecDownloadState::Failed {
            reason: error.code(),
        }
    } else {
        match installation() {
            Ok((_, path)) if !path.exists() => CodecDownloadState::NotInstalled,
            Ok((entry, path)) => match load_from(&entry, &path) {
                Ok(_) => CodecDownloadState::Installed,
                Err(error) => CodecDownloadState::Failed {
                    reason: error.code(),
                },
            },
            Err(error) => CodecDownloadState::Failed {
                reason: error.code(),
            },
        }
    };
    Some(CodecDownload {
        state,
        version: entry.version.into_owned(),
        download_bytes: entry.archive_bytes,
    })
}

/// Fetches and installs the library. `progress` gets whole percents.
///
/// Quitting needs no cleanup: the download is held in memory, and only the
/// verified library is written, into a temporary file next to its final place.
pub(super) async fn download(progress: impl Fn(u8)) -> Result<(), CodecError> {
    let _turn = CHANGING.try_lock().map_err(|_| CodecError::Busy)?;
    let (entry, _) = installation()?;
    let data_dir = DATA_DIR.get().ok_or(CodecError::Storage)?;
    let result = install(&entry, data_dir, STALL_TIMEOUT, &progress).await;
    if let Err(error) = result {
        log::warn!("video: the OpenH264 download failed: {error:?}");
    }
    *last_failure() = result.err();
    // Waits for a running probe, which can take seconds.
    let _ = tokio::task::spawn_blocking(reset_availability).await;
    result
}

/// Deletes the library. A job that has it loaded can still finish.
pub(super) async fn remove() -> Result<(), CodecError> {
    let _turn = CHANGING.try_lock().map_err(|_| CodecError::Busy)?;
    let data_dir = DATA_DIR.get().ok_or(CodecError::Storage)?;
    let removed = clear(data_dir);
    if removed.is_ok() {
        *last_failure() = None;
    }
    let _ = tokio::task::spawn_blocking(reset_availability).await;
    removed
}

fn codec_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("codecs").join("openh264")
}

/// `None` for a version that is not plain numbers and dots, which could lead
/// out of the codec folder.
fn library_path(data_dir: &Path, version: &str) -> Option<PathBuf> {
    let is_plain = version
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    is_plain.then(|| codec_dir(data_dir).join(version).join("libopenh264.so"))
}

fn clear(data_dir: &Path) -> Result<(), CodecError> {
    match std::fs::remove_dir_all(codec_dir(data_dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("video: cannot delete the OpenH264 folder: {e}");
            Err(CodecError::Storage)
        }
        _ => Ok(()),
    }
}

async fn install(
    entry: &CatalogEntry,
    data_dir: &Path,
    stall_timeout: Duration,
    progress: &impl Fn(u8),
) -> Result<(), CodecError> {
    let target = library_path(data_dir, &entry.version).ok_or(CodecError::Storage)?;
    let archive = fetch(entry, stall_timeout, progress).await?;
    let entry = entry.clone();
    let data_dir = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let library = unpack(&entry, &archive)?;
        // Only now: another version, a damaged file, or what a crash left.
        clear(&data_dir)?;
        store(&library, &target).map_err(|e| {
            log::warn!("video: cannot store the OpenH264 library: {e}");
            CodecError::Storage
        })
    })
    .await
    .map_err(|_| CodecError::Storage)?
}

/// Whether to follow a redirect. `hops` counts from 1.
fn redirect_allowed(prev: &Url, next: &Url, allowed_host: &str, hops: usize) -> bool {
    let keeps_https = next.scheme() == "https" || prev.scheme() == "http";
    hops <= MAX_REDIRECTS && keeps_https && next.host_str() == Some(allowed_host)
}

/// Downloads the archive into memory: it is small, and its size is pinned.
async fn fetch(
    entry: &CatalogEntry,
    stall_timeout: Duration,
    progress: &impl Fn(u8),
) -> Result<Vec<u8>, CodecError> {
    let host = entry.host.clone();
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        // `previous` starts with the first URL, so its length is the hop.
        let hops = attempt.previous().len();
        let allowed = attempt
            .previous()
            .last()
            .is_some_and(|prev| redirect_allowed(prev, attempt.url(), &host, hops));
        if allowed {
            attempt.follow()
        } else {
            attempt.error("redirect refused")
        }
    });
    let network = |e: reqwest::Error| {
        log::warn!("video: OpenH264 download: {e}");
        if e.is_redirect() {
            CodecError::RedirectRefused
        } else {
            CodecError::Network
        }
    };
    let client = reqwest::Client::builder()
        .redirect(policy)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(network)?;

    let request = client.get(entry.url.as_ref()).send();
    let mut response = tokio::time::timeout(stall_timeout, request)
        .await
        .map_err(|_| CodecError::Stalled)?
        .and_then(reqwest::Response::error_for_status)
        .map_err(network)?;

    let mut archive = Vec::with_capacity(entry.archive_bytes);
    let mut reported = 0;
    progress(0);
    while let Some(chunk) = tokio::time::timeout(stall_timeout, response.chunk())
        .await
        .map_err(|_| CodecError::Stalled)?
        .map_err(network)?
    {
        if archive.len() + chunk.len() > entry.archive_bytes {
            return Err(CodecError::TooLarge);
        }
        archive.extend_from_slice(&chunk);
        let percent = (archive.len() * 100 / entry.archive_bytes) as u8;
        if percent != reported {
            reported = percent;
            progress(percent);
        }
    }
    Ok(archive)
}

/// Checks the archive, unpacks at most the pinned size, and checks the result.
fn unpack(entry: &CatalogEntry, archive: &[u8]) -> Result<Vec<u8>, CodecError> {
    if !has_hash(archive, &entry.archive_sha256) {
        return Err(CodecError::HashMismatch);
    }
    let mut library = Vec::with_capacity(entry.library_bytes);
    bzip2::read::BzDecoder::new(archive)
        .take(entry.library_bytes as u64 + 1)
        .read_to_end(&mut library)
        .map_err(|_| CodecError::HashMismatch)?;
    if library.len() > entry.library_bytes {
        return Err(CodecError::TooLarge);
    }
    if !has_hash(&library, &entry.library_sha256) {
        return Err(CodecError::HashMismatch);
    }
    Ok(library)
}

fn has_hash(bytes: &[u8], expected: &str) -> bool {
    hex::encode(Sha256::digest(bytes)) == expected
}

/// Writes a temporary file beside `target` and renames it. The temporary file
/// deletes itself when anything fails.
fn store(library: &[u8], target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = target.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(library)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    file.persist(target)?;
    Ok(())
}

/// Loads the installed library, for one encoder or decoder.
fn load() -> Result<OpenH264API, CodecError> {
    let (entry, path) = installation()?;
    load_from(&entry, &path)
}

// TODO(later): the file is opened again between the check and the load, see
// docs/LATER.md → "Linux plan — Phase 5 notes".
fn load_from(entry: &CatalogEntry, path: &Path) -> Result<OpenH264API, CodecError> {
    let has_size = std::fs::metadata(path).is_ok_and(|m| m.len() == entry.library_bytes as u64);
    let is_intact =
        has_size && std::fs::read(path).is_ok_and(|bytes| has_hash(&bytes, &entry.library_sha256));
    if !is_intact {
        return Err(CodecError::Unusable);
    }
    OpenH264API::from_blob_path(path).map_err(|e| {
        log::warn!("video: cannot load the OpenH264 library: {e}");
        CodecError::Unusable
    })
}

/// Names of the two elements, in this process only.
const DECODER: &str = "memloreopenh264dec";
pub(super) const ENCODER: &str = "memloreopenh264enc";

/// Makes the elements known to GStreamer while the library is installed, and
/// hides them otherwise. `Marginal` is the lowest rank `decodebin` looks at, so
/// a better decoder of the system wins.
pub(super) fn offer_elements() {
    let is_usable = load().is_ok();
    let rank = if is_usable {
        gst::Rank::Marginal
    } else {
        gst::Rank::None
    };
    for (name, kind) in [
        (DECODER, CiscoDecoder::static_type()),
        (ENCODER, CiscoEncoder::static_type()),
    ] {
        if let Some(factory) = gst::ElementFactory::find(name) {
            factory.set_rank(rank);
        } else if is_usable {
            if let Err(e) = gst::Element::register(None, name, rank, kind) {
                log::warn!("video: cannot add {name}: {e}");
            }
        }
    }
}

fn h264_caps() -> gst::caps::Builder<gst::caps::NoFeature> {
    gst::Caps::builder("video/x-h264")
        .field("stream-format", "byte-stream")
        .field("alignment", "au")
}

fn raw_caps() -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .field("format", VideoFormat::I420.to_str())
        .field("width", gst::IntRange::new(2, i32::MAX))
        .field("height", gst::IntRange::new(2, i32::MAX))
        .field(
            "framerate",
            gst::FractionRange::new(gst::Fraction::new(0, 1), gst::Fraction::new(i32::MAX, 1)),
        )
        .build()
}

fn pad_templates(sink: &gst::Caps, src: &gst::Caps) -> Vec<gst::PadTemplate> {
    [
        ("sink", gst::PadDirection::Sink, sink),
        ("src", gst::PadDirection::Src, src),
    ]
    .into_iter()
    .map(|(name, direction, caps)| {
        gst::PadTemplate::new(name, direction, gst::PadPresence::Always, caps)
            .expect("valid pad template")
    })
    .collect()
}

glib::wrapper! {
    struct CiscoDecoder(ObjectSubclass<CiscoDecoderImp>)
        @extends gst_video::VideoDecoder, gst::Element, gst::Object;
}

/// Frames that went in and whose picture has not come out. Far more than the 16
/// that H.264 can reorder.
const MAX_PENDING_FRAMES: usize = 64;

#[derive(Default)]
struct CiscoDecoderImp {
    state: Mutex<DecoderState>,
}

#[derive(Default)]
struct DecoderState {
    decoder: Option<openh264::decoder::Decoder>,
    input: Option<VideoCodecState<'static, Readable>>,
    sps: Option<Sps>,
    output_size: Option<(u32, u32)>,
    /// Decoded pictures that wait for an earlier one, by time.
    held: BTreeMap<(gst::ClockTime, u32), Picture>,
    last_pts: Option<gst::ClockTime>,
}

/// The one sequence parameter set (SPS) a stream may have.
struct Sps {
    nal: Vec<u8>,
    /// What the library gets instead, see `in_decoding_order`.
    for_library: Vec<u8>,
    /// How many pictures can come out of the decoder before one that is shown
    /// earlier.
    max_held: usize,
    /// Of the pictures, after cropping.
    size: (u32, u32),
}

/// One decoded picture, and the number of the input frame it belongs to.
struct Picture {
    number: u32,
    width: u32,
    height: u32,
    buffer: gst::Buffer,
}

#[glib::object_subclass]
impl ObjectSubclass for CiscoDecoderImp {
    const NAME: &'static str = "MemloreOpenH264Dec";
    type Type = CiscoDecoder;
    type ParentType = gst_video::VideoDecoder;
}

impl ObjectImpl for CiscoDecoderImp {
    fn constructed(&self) {
        self.parent_constructed();
        // `h264parse` in front of it hands over one whole picture at a time.
        self.obj().set_packetized(true);
        self.obj().set_needs_format(true);
    }
}

impl GstObjectImpl for CiscoDecoderImp {}

impl ElementImpl for CiscoDecoderImp {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Cisco OpenH264 decoder",
                "Codec/Decoder/Video",
                "Decodes H.264 with the library downloaded from Cisco",
                "Memlore",
            )
        });
        Some(&*METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
            // 8-bit 4:2:0 only.
            let profiles = gst::List::new([
                "constrained-baseline",
                "baseline",
                "main",
                "high",
                "constrained-high",
                "progressive-high",
            ]);
            pad_templates(&h264_caps().field("profile", profiles).build(), &raw_caps())
        });
        TEMPLATES.as_ref()
    }
}

impl VideoDecoderImpl for CiscoDecoderImp {
    fn open(&self) -> Result<(), gst::ErrorMessage> {
        let decoder = new_decoder()
            .map_err(|reason| gst::error_msg!(gst::LibraryError::Init, ["{reason}"]))?;
        self.state().decoder = Some(decoder);
        Ok(())
    }

    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = DecoderState::default();
        Ok(())
    }

    fn set_format(
        &self,
        input: &VideoCodecState<'static, Readable>,
    ) -> Result<(), gst::LoggableError> {
        // The first of two checks before the library sees the stream: this is the
        // size `h264parse` read. The other one is in `check_sps`.
        if input.caps().is_some_and(is_too_large) {
            return Err(gst::loggable_error!(
                gst::CAT_RUST,
                "the frames are too large"
            ));
        }
        {
            let mut state = self.state();
            state.input = Some(input.clone());
            state.output_size = None;
        }
        self.parent_set_format(input)
    }

    fn handle_frame(&self, frame: VideoCodecFrame) -> Result<gst::FlowSuccess, gst::FlowError> {
        let number = frame.system_frame_number();
        let input = frame
            .input_buffer_owned()
            .ok_or_else(|| self.fail("a frame without data"))?;
        // The base class keeps the frame until its picture is finished.
        drop(frame);
        let input = input
            .map_readable()
            .map_err(|_| self.fail("a frame that cannot be read"))?;
        let (picture, max_held) = {
            let mut state = self.state();
            let (access_unit, size) =
                check_headers(&input, &mut state.sps).map_err(|reason| self.fail(&reason))?;
            if state.decoder.is_none() {
                state.decoder = Some(new_decoder().map_err(|reason| self.fail(&reason))?);
            }
            let decoder = state.decoder.as_mut().ok_or(gst::FlowError::Error)?;
            let picture = decode(decoder, &access_unit, number, size);
            if picture.is_err() {
                // Never used again once it has seen damaged data.
                state.decoder = None;
            }
            (picture, state.sps.as_ref().map_or(0, |sps| sps.max_held))
        };
        if let Some(picture) = picture.map_err(|reason| self.fail(&reason))? {
            let pts = self
                .obj()
                .frame(picture.number as i32)
                .ok_or_else(|| self.fail("a picture that belongs to no frame"))?
                .pts()
                .ok_or_else(|| self.fail("a picture without a time"))?;
            self.state().held.insert((pts, picture.number), picture);
        }
        // At most `max_held` wait for an earlier one. The rest would be frames
        // that gave no picture, and `finish` comes too late to stop their number.
        if self.obj().frames().len() > MAX_PENDING_FRAMES {
            return Err(self.fail("too many frames without a picture"));
        }
        self.emit_all_but(max_held)
    }

    /// The stream is over: hands out the pictures that still wait.
    fn finish(&self) -> Result<gst::FlowSuccess, gst::FlowError> {
        self.emit_all_but(0)?;
        // One picture out for each one in, or the copy has a hole.
        let obj = self.obj();
        let is_complete = obj.frames().is_empty();
        if is_complete {
            Ok(gst::FlowSuccess::Ok)
        } else {
            Err(self.fail("not every picture could be decoded"))
        }
    }

    /// After a seek. The next frame gets a new decoder.
    fn flush(&self) -> bool {
        let mut state = self.state();
        state.decoder = None;
        state.held.clear();
        state.last_pts = None;
        true
    }
}

impl CiscoDecoderImp {
    fn state(&self) -> MutexGuard<'_, DecoderState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, reason: &str) -> gst::FlowError {
        fail(self.obj().upcast_ref(), &format!("OpenH264: {reason}"));
        gst::FlowError::Error
    }

    /// Hands out the earliest pictures until only `count` are left.
    fn emit_all_but(&self, count: usize) -> Result<gst::FlowSuccess, gst::FlowError> {
        loop {
            let next = {
                let mut state = self.state();
                if state.held.len() <= count {
                    return Ok(gst::FlowSuccess::Ok);
                }
                state.held.pop_first()
            };
            if let Some(((pts, _), picture)) = next {
                self.emit(pts, picture)?;
            }
        }
    }

    fn emit(
        &self,
        pts: gst::ClockTime,
        picture: Picture,
    ) -> Result<gst::FlowSuccess, gst::FlowError> {
        let obj = self.obj();
        let size = (picture.width, picture.height);
        let input = {
            let state = self.state();
            (state.output_size != Some(size)).then(|| state.input.clone())
        };
        if let Some(input) = input {
            let output = obj.set_output_state(VideoFormat::I420, size.0, size.1, input.as_ref())?;
            obj.negotiate(output)?;
            self.state().output_size = Some(size);
        }

        let mut frame = obj
            .frame(picture.number as i32)
            .ok_or_else(|| self.fail("a picture that belongs to no frame"))?;
        // More reordering than H.264 allows. The copy would show the pictures in
        // the wrong order for good.
        if self
            .state()
            .last_pts
            .replace(pts)
            .is_some_and(|last| pts < last)
        {
            return Err(self.fail("pictures out of order"));
        }
        frame.set_output_buffer(picture.buffer);
        obj.finish_frame(frame)
    }
}

fn new_decoder() -> Result<openh264::decoder::Decoder, String> {
    let api = load().map_err(|e| e.code().to_string())?;
    openh264::decoder::Decoder::with_api_config(api, openh264::decoder::DecoderConfig::new())
        .map_err(|e| e.to_string())
}

/// Looks at the headers of an access unit before the library does. Returns the
/// access unit to give to the library, and the size of its pictures.
///
/// The library trusts a stream more than it should. It adds up the cropping
/// offsets in 32 bits, so two huge ones can cancel out and it returns a pointer
/// far outside the picture. And when the size changes halfway it frees and
/// allocates all its pictures. So: one SPS per stream, checked here. Only units
/// of the types a plain stream needs are passed on, so no scalable or multiview
/// layers, which bring an SPS of another kind. And only units that the library
/// reads as we do, see `is_read_alike`, or an SPS could hide in one of them. And
/// no SPS or PPS after a slice: it belongs to the next picture (H.264,
/// 7.4.1.2.3), but the library would decode this one with it.
// TODO(later): fuzz this against the library, see docs/LATER.md → "Linux plan —
// Phase 5 notes".
fn check_headers(
    access_unit: &[u8],
    sps: &mut Option<Sps>,
) -> Result<(Vec<u8>, (u32, u32)), String> {
    const SLICE: u8 = 1;
    const IDR_SLICE: u8 = 5;
    const SPS: u8 = 7;
    const PPS: u8 = 8;
    // Notes (SEI), delimiters, end marks and filler.
    const NOT_NEEDED: [u8; 5] = [6, 9, 10, 11, 12];
    let start_code = |bytes: &[u8]| bytes.windows(3).position(|w| w == [0, 0, 1]);

    let mut checked = Vec::with_capacity(access_unit.len() + 8);
    let mut has_slice = false;
    let mut rest = access_unit;
    while let Some(at) = start_code(rest) {
        rest = &rest[at + 3..];
        let nal = &rest[..start_code(rest).unwrap_or(rest.len())];
        // Zeros after a unit are padding, or the first of a longer start code.
        let end = nal.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
        let nal = &nal[..end];
        // The type, or more than 31 when the bit that must be 0 is not.
        let kind = nal.first().map_or(0, |header| header & 0x9f);
        if NOT_NEEDED.contains(&kind) {
            continue;
        }
        if !is_read_alike(nal) {
            return Err("a damaged unit".into());
        }
        checked.extend([0, 0, 1]);
        match kind {
            SPS | PPS if has_slice => return Err("a header after the picture".into()),
            SLICE | IDR_SLICE => {
                has_slice = true;
                checked.extend_from_slice(nal);
            }
            PPS => checked.extend_from_slice(nal),
            SPS => {
                let known = match sps {
                    Some(known) if known.nal == nal => known,
                    Some(_) => return Err("the format changes halfway".into()),
                    None => sps.insert(check_sps(nal).ok_or("an unsupported or damaged header")?),
                };
                checked.extend_from_slice(&known.for_library);
            }
            _ => return Err("a part that is not plain video".into()),
        }
    }
    if checked.is_empty() {
        return Err("a frame without a picture".into());
    }
    let size = sps.as_ref().ok_or("a frame before its header")?.size;
    Ok((checked, size))
}

/// Whether the library finds the same unit, with the same type, in these bytes as
/// we do. They follow a start code and do not end in zeros.
///
/// It looks for start codes and removes the escapes in one pass (`WelsDecodeBs`
/// in `decoder.cpp`, lines 813-833), and reads the type only after that. It drops
/// `00 00 03` completely when a byte over 3 follows, so `00 00 03 67` is an SPS to
/// it. H.264 (7.4.1) allows `00 00` only before a byte over 3, and `00 00 03`
/// only before one up to 3 or at the end. For such a unit there is one reading:
/// the first byte is copied as it is, and nothing is dropped but the 3 itself.
fn is_read_alike(nal: &[u8]) -> bool {
    nal.first().is_some_and(|header| *header != 0)
        && !nal.windows(3).enumerate().any(|(at, bytes)| match bytes {
            [0, 0, 3] => nal.get(at + 3).is_some_and(|next| *next > 3),
            [0, 0, last] => *last < 3,
            _ => false,
        })
}

/// Reads an SPS. `None` for anything the library cannot decode, a size over the
/// limits, or offsets that leave no picture.
///
/// Follows `ParseSps` of the library step by step (H.264, 7.3.2.1.1). Stricter
/// where the two could read the same bytes in different ways.
fn check_sps(nal: &[u8]) -> Option<Sps> {
    // No real one comes near.
    if nal.len() > 4096 {
        return None;
    }
    // Undo the escaping: `00 00 03` stands for `00 00`, and is only valid before
    // another byte up to 3. Without it, no byte up to 3 may follow `00 00`.
    let mut payload = Vec::with_capacity(nal.len());
    let mut at = 1;
    while let Some(byte) = nal.get(at) {
        if nal[at..].starts_with(&[0, 0]) && *nal.get(at + 2)? <= 3 {
            if nal[at + 2] != 3 || *nal.get(at + 3)? > 3 {
                return None;
            }
            payload.extend([0, 0]);
            at += 3;
        } else {
            payload.push(*byte);
            at += 1;
        }
    }

    let mut bits = Bits {
        bytes: &payload,
        at: 0,
    };
    let profile = bits.take(8)?;
    let _constraints_and_level = bits.take(16)?;
    let _id = bits.ue()?;
    let after_id = bits.at;
    match profile {
        66 | 77 => {}
        100 => {
            let is_8bit_420 = bits.ue()? == 1 && bits.ue()? == 0 && bits.ue()? == 0;
            if !is_8bit_420 {
                return None;
            }
            let _bypass = bits.take(1)?;
            if bits.take(1)? == 1 {
                for list in 0..8 {
                    if bits.take(1)? == 1 {
                        bits.skip_scaling_list(if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        _ => return None,
    }
    let _frame_num_bits = bits.ue()?;
    match bits.ue()? {
        0 => {
            let _order_bits = bits.ue()?;
        }
        1 => {
            let _always_zero = bits.take(1)?;
            let _offsets = (bits.ue()?, bits.ue()?);
            for _ in 0..bits.ue()? {
                bits.ue()?;
            }
        }
        2 => {}
        _ => return None,
    }
    let _reference_frames = bits.ue()?;
    // TODO(later): the library does not fill such gaps, see docs/LATER.md →
    // "Linux plan — Phase 5 notes".
    let _gaps_allowed = bits.take(1)?;
    let coded_width = (bits.ue()? + 1) * 16;
    let coded_height = (bits.ue()? + 1) * 16;
    if is_size_too_large(coded_width as i32, coded_height as i32) {
        return None;
    }
    let is_progressive = bits.take(1)? == 1;
    let _direct_inference = bits.take(1)?;
    if !is_progressive {
        return None;
    }
    let mut crop = [0; 4];
    if bits.take(1)? == 1 {
        for offset in &mut crop {
            *offset = bits.ue()?;
        }
    }
    let [left, right, top, bottom] = crop;
    let width = coded_width.checked_sub((left + right) * 2)?;
    let height = coded_height.checked_sub((top + bottom) * 2)?;
    if width == 0 || height == 0 {
        return None;
    }
    // The decoded picture buffer at level 5.2, the highest the library takes
    // (H.264, A.3.1). That is about 70 MB of pictures at most.
    let blocks = coded_width / 16 * (coded_height / 16);
    let max_held = (184_320 / blocks).min(16) as usize;
    let for_library = in_decoding_order(nal, &payload, profile, after_id);
    if !is_read_alike(&for_library) {
        return None;
    }
    Some(Sps {
        nal: nal.to_vec(),
        for_library,
        max_held,
        size: (width, height),
    })
}

/// The same SPS under a profile for which the library returns each picture right
/// after decoding it.
///
/// For the others it sorts the pictures itself, by the low bits of their order
/// number only. These start again from 0 every few dozen frames, and after that
/// pictures come out late, later each time. Scalable Baseline (83) has the same
/// fields as High and is decoded in the same way, see `ParseSps`,
/// `InitRefPicList` and `ReorderPicturesInDisplay` of the library.
fn in_decoding_order(nal: &[u8], payload: &[u8], profile: u32, after_id: usize) -> Vec<u8> {
    const SCALABLE_BASELINE: u8 = 83;
    // What High has after the id, for what Main always is: 4:2:0 (`010`), 8 bits
    // (`1`, `1`), no bypass and no scaling matrix.
    const HIGH_FIELDS: [u8; 7] = [0, 1, 0, 1, 1, 0, 0];
    let added: &[u8] = match profile {
        77 => &HIGH_FIELDS,
        100 => &[],
        // Baseline has no reordering.
        _ => return nal.to_vec(),
    };
    let mut bits: Vec<u8> = payload
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| (byte >> bit) & 1))
        .collect();
    bits.splice(after_id..after_id, added.iter().copied());

    let mut sps = vec![nal[0]];
    for (index, bits) in bits.chunks(8).enumerate() {
        let byte = if index == 0 {
            SCALABLE_BASELINE
        } else {
            bits.iter().fold(0, |byte, bit| (byte << 1) | bit) << (8 - bits.len())
        };
        if sps.ends_with(&[0, 0]) && byte <= 3 {
            sps.push(3);
        }
        sps.push(byte);
    }
    // The end mark may have moved into the byte before.
    while sps.last() == Some(&0) {
        sps.pop();
    }
    sps
}

/// Reads the bit fields of an SPS.
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// Up to 16 bits.
    fn take(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = *self.bytes.get(self.at / 8)?;
            value = (value << 1) | u32::from((byte >> (7 - self.at % 8)) & 1);
            self.at += 1;
        }
        Some(value)
    }

    /// An Exp-Golomb number. Refuses those over 17 bits: no real header has one,
    /// and sums and products of the others fit in 32 bits.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.take(1)? == 0 {
            zeros += 1;
            if zeros > 16 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }

    fn skip_scaling_list(&mut self, length: usize) -> Option<()> {
        let mut last = 8;
        for _ in 0..length {
            let code = self.ue()? as i32;
            let delta = if code % 2 == 1 {
                (code + 1) / 2
            } else {
                -(code / 2)
            };
            if !(-128..=127).contains(&delta) {
                return None;
            }
            // 0 ends the list early.
            match (last + delta + 256) % 256 {
                0 => break,
                next => last = next,
            }
        }
        Some(())
    }
}

/// Decodes one access unit. Both it and `size` come from `check_headers`.
///
/// Through the raw interface, because only that carries `number` along to the
/// right picture.
fn decode(
    decoder: &mut openh264::decoder::Decoder,
    access_unit: &[u8],
    number: u32,
    size: (u32, u32),
) -> Result<Option<Picture>, String> {
    let length = c_int::try_from(access_unit.len()).map_err(|e| e.to_string())?;
    let mut planes = [std::ptr::null_mut::<u8>(); 3];
    let mut info = SBufferInfo {
        // Comes back with the picture. From 1, so that 0 means "not set".
        uiInBsTimeStamp: u64::from(number) + 1,
        ..Default::default()
    };
    // SAFETY:
    // - `access_unit` is readable for `length` bytes. The library copies it
    //   before it returns.
    // - `planes` (three pointers) and `info` are writable, and only used during
    //   the call.
    // - `decoder` is initialised and borrowed mutably, and it lives behind the
    //   mutex of the element: no other thread is inside it. The library starts no
    //   threads of its own (`DecoderConfig::new`).
    // - Of the raw interface only this is used. No option is changed and nothing
    //   is freed: `Decoder` does that once, on drop.
    let result = unsafe {
        decoder.raw_api().decode_frame_no_delay(
            access_unit.as_ptr(),
            length,
            planes.as_mut_ptr(),
            &mut info,
        )
    };
    // Error concealment is off, so a damaged picture is never returned as a good
    // one. If one is missing without an error, `finish` notices.
    if result != dsErrorFree {
        return Err(format!("decoding failed (state {result:#x})"));
    }
    if info.iBufferStatus != 1 || planes.iter().any(|plane| plane.is_null()) {
        return Ok(None);
    }
    let number = info
        .uiOutYuvTimeStamp
        .checked_sub(1)
        .and_then(|number| u32::try_from(number).ok())
        .ok_or("a picture without its number")?;
    // SAFETY: a union with this one member, plain integers that are valid for
    // any bits. It was zeroed above, and the library fills it with each picture.
    let layout = unsafe { info.UsrData.sSystemBuffer };
    // SAFETY: the library has just returned `planes` and `layout` for one
    // picture. Its memory is reused or freed by the next call at the earliest,
    // and that needs `decoder`, which our caller has borrowed until the copy is
    // done. The cropping cannot have moved the pointers out of the picture: every
    // SPS the library has ever got is the one `size` comes from, whose offsets
    // `check_sps` added up without overflow. No other can have reached it, as
    // `check_headers` passes on only types 1, 5, 7 and 8, in units where the
    // library reads the same type (`is_read_alike`). That depends on three things:
    // - Cisco's binary reads a stream like the source in `openh264-sys2`, which is
    //   what we checked against.
    // - `set_format` and `flush` keep `state.sps`, so a decoder never gets a second
    //   SPS, and `stop` drops both.
    // - The SPS that `in_decoding_order` writes follows the same rules: `check_sps`
    //   runs `is_read_alike` on it too.
    let buffer = unsafe { copy_picture(planes, &layout, size) }?;
    Ok(Some(Picture {
        number,
        width: size.0,
        height: size.1,
        buffer,
    }))
}

/// # Safety
///
/// `planes` must point to the first visible pixel of the I420 planes that
/// `layout` describes. When `layout` has the size `size`, each plane must be
/// readable for that many rows, `iStride` bytes apart.
unsafe fn copy_picture(
    planes: [*mut u8; 3],
    layout: &SSysMEMBuffer,
    size: (u32, u32),
) -> Result<gst::Buffer, String> {
    let (width, height) = size;
    if (layout.iWidth, layout.iHeight) != (width as c_int, height as c_int) {
        return Err("a picture that does not have the size of the stream".into());
    }
    let info = VideoInfo::builder(VideoFormat::I420, width, height)
        .build()
        .map_err(|e| e.to_string())?;
    let mut buffer = gst::Buffer::with_size(info.size()).map_err(|e| e.to_string())?;
    let writable = buffer.get_mut().ok_or("a shared buffer")?;
    let mut frame =
        VideoFrameRef::from_buffer_ref_writable(writable, &info).map_err(|e| e.to_string())?;
    for (index, plane) in planes.into_iter().enumerate() {
        let divisor = if index == 0 { 1 } else { 2 };
        let row_bytes = width as usize / divisor;
        let rows = height as usize / divisor;
        let stride = usize::try_from(layout.iStride[index.min(1)]).unwrap_or(0);
        if stride < row_bytes {
            return Err("a picture with an unusable row size".into());
        }
        // SAFETY: from the first visible pixel to the last one of the last row,
        // not to the end of its padding, so it ends inside the plane (see
        // above). `rows` is at least 1: sizes are even and over 0. Nothing
        // writes to the plane while `source` lives, as no call is made.
        let source = unsafe { std::slice::from_raw_parts(plane, stride * (rows - 1) + row_bytes) };
        let target_stride = info.stride()[index] as usize;
        let target = frame
            .plane_data_mut(index as u32)
            .map_err(|e| e.to_string())?;
        for (from, to) in source.chunks(stride).zip(target.chunks_mut(target_stride)) {
            to[..row_bytes].copy_from_slice(&from[..row_bytes]);
        }
    }
    drop(frame);
    Ok(buffer)
}

glib::wrapper! {
    struct CiscoEncoder(ObjectSubclass<CiscoEncoderImp>)
        @extends gst_video::VideoEncoder, gst::Element, gst::Object;
}

#[derive(Default)]
struct CiscoEncoderImp {
    /// The `bitrate` property, in kbit/s as for `x264enc`.
    kbps: AtomicU32,
    state: Mutex<Option<EncoderState>>,
}

struct EncoderState {
    encoder: openh264::encoder::Encoder,
    info: VideoInfo,
}

#[glib::object_subclass]
impl ObjectSubclass for CiscoEncoderImp {
    const NAME: &'static str = "MemloreOpenH264Enc";
    type Type = CiscoEncoder;
    type ParentType = gst_video::VideoEncoder;
}

impl ObjectImpl for CiscoEncoderImp {
    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
            vec![glib::ParamSpecUInt::builder("bitrate")
                .nick("Bitrate")
                .blurb("Target bitrate in kbit/s")
                .maximum(100_000)
                .build()]
        });
        PROPERTIES.as_ref()
    }

    fn set_property(&self, _id: usize, value: &glib::Value, _pspec: &glib::ParamSpec) {
        if let Ok(kbps) = value.get() {
            self.kbps.store(kbps, Ordering::SeqCst);
        }
    }

    fn property(&self, _id: usize, _pspec: &glib::ParamSpec) -> glib::Value {
        self.kbps.load(Ordering::SeqCst).to_value()
    }
}

impl GstObjectImpl for CiscoEncoderImp {}

impl ElementImpl for CiscoEncoderImp {
    fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
        static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
            gst::subclass::ElementMetadata::new(
                "Cisco OpenH264 encoder",
                "Codec/Encoder/Video",
                "Encodes H.264 with the library downloaded from Cisco",
                "Memlore",
            )
        });
        Some(&*METADATA)
    }

    fn pad_templates() -> &'static [gst::PadTemplate] {
        static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> =
            LazyLock::new(|| pad_templates(&raw_caps(), &h264_caps().build()));
        TEMPLATES.as_ref()
    }
}

impl VideoEncoderImpl for CiscoEncoderImp {
    /// Only shows whether the library loads: `encoder_opens` in `linux.rs`.
    fn open(&self) -> Result<(), gst::ErrorMessage> {
        load()
            .map(drop)
            .map_err(|e| gst::error_msg!(gst::LibraryError::Init, ["{}", e.code()]))
    }

    fn stop(&self) -> Result<(), gst::ErrorMessage> {
        *self.state() = None;
        Ok(())
    }

    fn set_format(
        &self,
        input: &VideoCodecState<'static, Readable>,
    ) -> Result<(), gst::LoggableError> {
        let info = input.info();
        let encoder = new_encoder(&info, self.kbps.load(Ordering::SeqCst))
            .map_err(|reason| gst::loggable_error!(gst::CAT_RUST, "{}", reason))?;
        *self.state() = Some(EncoderState { encoder, info });

        let obj = self.obj();
        let output = obj
            .set_output_state(h264_caps().build(), Some(input))
            .map_err(|_| gst::loggable_error!(gst::CAT_RUST, "no output format"))?;
        obj.negotiate(output)
            .map_err(|_| gst::loggable_error!(gst::CAT_RUST, "the output format was refused"))
    }

    fn handle_frame(&self, mut frame: VideoCodecFrame) -> Result<gst::FlowSuccess, gst::FlowError> {
        let input = frame.input_buffer_owned().ok_or(gst::FlowError::Error)?;
        let pts = frame
            .pts()
            .ok_or_else(|| self.fail("a frame without a time"))?;
        let encoded = match self.state().as_mut() {
            Some(state) => encode(state, &input, pts),
            None => Err("a frame before its format".into()),
        };
        let (bytes, is_keyframe) = encoded.map_err(|reason| self.fail(&reason))?;
        if is_keyframe {
            frame.set_flags(gst_video::VideoCodecFrameFlags::SYNC_POINT);
        }
        frame.set_output_buffer(gst::Buffer::from_mut_slice(bytes));
        self.obj().finish_frame(frame)
    }
}

impl CiscoEncoderImp {
    fn state(&self) -> MutexGuard<'_, Option<EncoderState>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, reason: &str) -> gst::FlowError {
        fail(self.obj().upcast_ref(), &format!("OpenH264: {reason}"));
        gst::FlowError::Error
    }
}

fn new_encoder(info: &VideoInfo, kbps: u32) -> Result<openh264::encoder::Encoder, String> {
    // The library works with 1 to 60 frames per second. The bitrate of a faster
    // clip is lowered to match, or it would come out larger than asked for.
    let fps = info.fps();
    let fps = if fps.numer() > 0 && fps.denom() > 0 {
        fps.numer() as f32 / fps.denom() as f32
    } else {
        30.0
    };
    let counted_fps = fps.clamp(1.0, 60.0);
    let bits_per_second = (kbps * 1000) as f32 * (counted_fps / fps.max(counted_fps));

    let mut config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bits_per_second as u32))
        .rate_control_mode(RateControlMode::Bitrate)
        // The default drops frames to keep the bitrate.
        .skip_frames(false)
        .max_frame_rate(FrameRate::from_hz(counted_fps))
        // `CameraVideoNonRealTime` exists, but the library refuses it.
        .usage_type(UsageType::CameraVideoRealTime)
        // A keyframe every 5 seconds, for seeking. The default has only one.
        .intra_frame_period(IntraFramePeriod::from_num_frames(
            (counted_fps * 5.0) as u32,
        ));
    if let Some(vui) = colors(info) {
        config = config.vui(vui);
    }
    let api = load().map_err(|e| e.code().to_string())?;
    openh264::encoder::Encoder::with_api_config(api, config).map_err(|e| e.to_string())
}

/// Carries the colour space of SD and HD video over. `None` leaves it out, as
/// it is in a source that does not name one.
fn colors(info: &VideoInfo) -> Option<VuiConfig> {
    use gst_video::{
        VideoColorMatrix, VideoColorPrimaries, VideoColorRange, VideoTransferFunction,
    };
    let colorimetry = info.colorimetry();
    let matrix = match colorimetry.matrix() {
        VideoColorMatrix::Bt709 => MatrixCoefficients::Bt709,
        VideoColorMatrix::Bt601 => MatrixCoefficients::Smpte170M,
        _ => return None,
    };
    let primaries = match colorimetry.primaries() {
        VideoColorPrimaries::Bt709 => ColorPrimaries::Bt709,
        VideoColorPrimaries::Bt470bg => ColorPrimaries::Bt470BG,
        VideoColorPrimaries::Smpte170m => ColorPrimaries::Smpte170M,
        _ => ColorPrimaries::Unspecified,
    };
    let transfer = match colorimetry.transfer() {
        VideoTransferFunction::Bt709 => TransferCharacteristics::Bt709,
        VideoTransferFunction::Srgb => TransferCharacteristics::Srgb,
        _ => TransferCharacteristics::Unspecified,
    };
    Some(
        VuiConfig::new()
            .matrix_coefficients(matrix)
            .color_primaries(primaries)
            .transfer_characteristics(transfer)
            .full_range(colorimetry.range() == VideoColorRange::Range0_255),
    )
}

/// One frame in, one out: this encoder never reorders or holds back.
fn encode(
    state: &mut EncoderState,
    input: &gst::BufferRef,
    pts: gst::ClockTime,
) -> Result<(Vec<u8>, bool), String> {
    let frame =
        VideoFrameRef::from_buffer_ref_readable(input, &state.info).map_err(|e| e.to_string())?;
    let (width, height) = (state.info.width() as usize, state.info.height() as usize);
    if width % 2 != 0 || height % 2 != 0 {
        return Err("a frame with an odd side".into());
    }
    // `YUVSlices` panics on a plane whose length is not exactly that of its rows.
    let plane = |index: usize, rows: usize| -> Result<(&[u8], usize), String> {
        let stride = usize::try_from(state.info.stride()[index]).map_err(|e| e.to_string())?;
        let data = frame.plane_data(index as u32).map_err(|e| e.to_string())?;
        let data = data.get(..stride * rows).ok_or("a truncated frame")?;
        Ok((data, stride))
    };
    let (y, y_stride) = plane(0, height)?;
    let (u, u_stride) = plane(1, height / 2)?;
    let (v, v_stride) = plane(2, height / 2)?;
    let picture = YUVSlices::new((y, u, v), (width, height), (y_stride, u_stride, v_stride));

    let time = openh264::Timestamp::from_millis(pts.mseconds());
    let encoded = state
        .encoder
        .encode_at(&picture, time)
        .map_err(|e| e.to_string())?;
    let bytes = encoded.to_vec();
    let kind = encoded.frame_type();
    if bytes.is_empty() || matches!(kind, FrameType::Invalid | FrameType::Skip) {
        return Err("a frame was left out".into());
    }
    Ok((bytes, kind == FrameType::IDR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264_sys2::API;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn bz2(data: &[u8]) -> Vec<u8> {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn sha256(data: &[u8]) -> Cow<'static, str> {
        hex::encode(Sha256::digest(data)).into()
    }

    fn files_in(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for item in std::fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                found.extend(files_in(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    /// Each row spoils one thing. The file is a dummy and never loaded.
    #[tokio::test]
    async fn openh264_download_refuses_hostile_input() {
        const LIBRARY: &[u8] = b"not a library, only its bytes count";
        type Spoil = fn(&mut CatalogEntry, &mut ResponseTemplate);
        let rows: [(&str, Spoil, Result<(), CodecError>); 9] = [
            ("a matching file", |_, _| {}, Ok(())),
            (
                "wrong archive hash",
                |entry, _| entry.archive_sha256 = sha256(b"another archive"),
                Err(CodecError::HashMismatch),
            ),
            (
                "wrong library hash",
                |entry, _| entry.library_sha256 = sha256(b"another library"),
                Err(CodecError::HashMismatch),
            ),
            (
                "more bytes than pinned",
                |entry, _| entry.archive_bytes -= 1,
                Err(CodecError::TooLarge),
            ),
            (
                "a bz2 bomb",
                |entry, response| {
                    let bomb = bz2(&vec![0; 20_000_000]);
                    entry.archive_bytes = bomb.len();
                    entry.archive_sha256 = sha256(&bomb);
                    *response = ResponseTemplate::new(200).set_body_bytes(bomb);
                },
                Err(CodecError::TooLarge),
            ),
            (
                "a redirect to another host",
                |_, response| {
                    *response = ResponseTemplate::new(302)
                        .insert_header("location", "http://evil.example/libopenh264.so.bz2");
                },
                Err(CodecError::RedirectRefused),
            ),
            (
                "a server that stalls",
                |_, response| *response = response.clone().set_delay(Duration::from_secs(20)),
                Err(CodecError::Stalled),
            ),
            (
                "an error page",
                |_, response| *response = ResponseTemplate::new(404),
                Err(CodecError::Network),
            ),
            (
                "a version that leads out of the folder",
                |entry, _| entry.version = "../../../evil".into(),
                Err(CodecError::Storage),
            ),
        ];

        for (name, spoil, expected) in rows {
            let archive = bz2(LIBRARY);
            let server = MockServer::start().await;
            let mut entry = CatalogEntry {
                version: "1.2.3".into(),
                url: format!("{}/libopenh264.so.bz2", server.uri()).into(),
                host: "127.0.0.1".into(),
                archive_sha256: sha256(&archive),
                archive_bytes: archive.len(),
                library_sha256: sha256(LIBRARY),
                library_bytes: LIBRARY.len(),
            };
            let mut response = ResponseTemplate::new(200).set_body_bytes(archive);
            spoil(&mut entry, &mut response);
            Mock::given(any())
                .respond_with(response)
                .mount(&server)
                .await;

            let parent = tempfile::tempdir().unwrap();
            let data_dir = parent.path().join("app/data");
            std::fs::create_dir_all(&data_dir).unwrap();
            let result = install(&entry, &data_dir, Duration::from_secs(2), &|_| {}).await;

            assert_eq!(result, expected, "{name}");
            let files = files_in(parent.path());
            if expected.is_err() {
                assert!(files.is_empty(), "{name} left {files:?}");
                continue;
            }
            // Only the library, at its final place: no temporary file.
            let library = data_dir.join("codecs/openh264/1.2.3/libopenh264.so");
            assert_eq!(files, std::slice::from_ref(&library), "{name}");
            assert_eq!(std::fs::read(&library).unwrap(), LIBRARY);
            let mode = std::fs::metadata(&library).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644);
        }
    }

    #[test]
    fn openh264_redirect_allowed() {
        const HOST: &str = "ciscobinary.openh264.org";
        let rows = [
            ("https://ciscobinary.openh264.org/b", 1, true),
            ("https://ciscobinary.openh264.org/b", 3, true),
            ("https://ciscobinary.openh264.org/b", 4, false),
            ("http://ciscobinary.openh264.org/b", 1, false),
            ("https://evil.example/b", 1, false),
            ("https://ciscobinary.openh264.org.evil.example/b", 1, false),
        ];
        let prev = Url::parse("https://ciscobinary.openh264.org/a").unwrap();
        for (next, hops, expected) in rows {
            let next = Url::parse(next).unwrap();
            assert_eq!(
                redirect_allowed(&prev, &next, HOST, hops),
                expected,
                "{next}, hop {hops}"
            );
        }
    }

    /// Writes an SPS from pairs of a value and its bits, 0 for Exp-Golomb.
    fn sps(fields: &[(u32, usize)]) -> Vec<u8> {
        let mut bits = String::new();
        for (value, width) in fields {
            if *width == 0 {
                let code = format!("{:b}", u64::from(*value) + 1);
                bits += &"0".repeat(code.len() - 1);
                bits += &code;
            } else {
                bits += &format!("{value:0width$b}");
            }
        }
        bits += "1";
        let mut nal = vec![0x67];
        for byte in bits.as_bytes().chunks(8) {
            let byte = format!("{:0<8}", std::str::from_utf8(byte).unwrap());
            let byte = u8::from_str_radix(&byte, 2).unwrap();
            if nal.ends_with(&[0, 0]) && byte <= 3 {
                nal.push(3);
            }
            nal.push(byte);
        }
        nal
    }

    /// Main profile. The size is in blocks of 16 pixels, `crop` (left, right,
    /// top, bottom) in steps of 2. A frame rate at the end brings long zeros.
    fn main_sps(width: u32, height: u32, progressive: u32, crop: [u32; 4]) -> Vec<u8> {
        let mut fields = vec![(77, 8), (40, 16), (0, 0), (0, 0), (0, 0), (0, 0), (4, 0)];
        fields.extend([(0, 1), (width - 1, 0), (height - 1, 0), (progressive, 1)]);
        fields.extend([(1, 1), (1, 1)]);
        fields.extend(crop.map(|offset| (offset, 0)));
        fields.extend([(1, 1), (0, 4), (1, 1), (1, 32), (60, 32), (1, 1), (0, 4)]);
        sps(&fields)
    }

    /// High profile, 1280x720, with a scaling matrix whose first list ends early.
    fn high_sps(chroma: u32, extra_bits: u32) -> Vec<u8> {
        let mut fields = vec![(100, 8), (40, 16), (0, 0), (chroma, 0), (extra_bits, 0)];
        fields.extend([(0, 0), (0, 1), (1, 1), (1, 1), (16, 0), (0, 7)]);
        fields.extend([(0, 0), (2, 0), (4, 0), (0, 1), (79, 0), (44, 0)]);
        fields.extend([(1, 1), (1, 1), (0, 1), (0, 1)]);
        sps(&fields)
    }

    /// The start of a picture.
    const SLICE: &[u8] = &[0x65, 0x88, 0x84];

    fn unit(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|nal| [&[0, 0, 0, 1], *nal].concat())
            .collect()
    }

    /// What the library would trust or get wrong must not reach it.
    #[test]
    fn openh264_headers_are_checked_first() {
        let full_hd = main_sps(120, 68, 1, [0, 0, 0, 4]);
        let has_escape = |nal: &[u8]| nal.windows(3).any(|w| w == [0, 0, 3]);
        assert!(has_escape(&full_hd));
        let bad_escape: Vec<u8> = [&full_hd[..], &[0, 0, 3, 9]].concat();

        let wraps_around = [0x4000_0000, 0xc000_0000, 0, 0];
        #[rustfmt::skip]
        let rows = [
            ("1080p", full_hd.clone(), Some((1920, 1080))),
            ("High", high_sps(1, 0), Some((1280, 720))),
            ("4:4:4", high_sps(3, 0), None),
            ("10 bit", high_sps(1, 2), None),
            ("8K upright", main_sps(270, 512, 1, [0; 4]), Some((4320, 8192))),
            ("too many pixels", main_sps(512, 271, 1, [0; 4]), None),
            ("a side too long", main_sps(513, 1, 1, [0; 4]), None),
            ("too long, cropped small", main_sps(513, 68, 1, [0, 3000, 0, 0]), None),
            ("cropping over 32 bits", main_sps(120, 68, 1, wraps_around), None),
            ("cropped to nothing", main_sps(1, 1, 1, [4, 4, 0, 0]), None),
            ("cropped below nothing", main_sps(1, 1, 1, [9, 0, 0, 0]), None),
            ("interlaced", main_sps(120, 34, 0, [0; 4]), None),
            ("cut off", full_hd[..6].to_vec(), None),
            ("only its first byte", vec![0x67], None),
            ("a wrong escape", bad_escape, None),
        ];
        for (name, nal, expected) in &rows {
            let size = check_headers(&unit(&[nal, SLICE]), &mut None).map(|(_, size)| size);
            assert_eq!(size.ok(), *expected, "{name}");
        }

        // What the library gets says Scalable Baseline, and the same as before
        // when it is read as High.
        for nal in [&full_hd, &high_sps(1, 0)] {
            let mut known = None;
            let (checked, size) = check_headers(&unit(&[nal, SLICE]), &mut known).unwrap();
            let mut sps = known.unwrap().for_library;
            assert_eq!(checked, [&[0, 0, 1][..], &sps, &[0, 0, 1], SLICE].concat());
            assert_eq!(sps[1], 83);
            sps[1] = 100;
            assert_eq!(check_sps(&sps).unwrap().size, size);
        }
        // H.264, table A-1: 16 frames at most, 5 of 4096x2304.
        let max_held = |nal: &[u8]| check_sps(nal).unwrap().max_held;
        assert_eq!(max_held(&full_hd), 16);
        assert_eq!(max_held(&main_sps(256, 144, 1, [0; 4])), 5);

        let mut known = None;
        let mut passes = |nals: &[&[u8]]| check_headers(&unit(nals), &mut known).is_ok();
        assert!(!passes(&[SLICE]), "a frame before the SPS");
        assert!(passes(&[&full_hd, SLICE]));
        assert!(passes(&[SLICE]));
        assert!(passes(&[&full_hd, SLICE]), "the same SPS again");
        assert!(!passes(&[&high_sps(1, 0), SLICE]), "another SPS");
    }

    /// The library looks for the units and their types while it removes the
    /// escapes. One that looks like something else to us would reach it unchecked.
    #[test]
    fn openh264_library_sees_the_same_units() {
        const START: &[u8] = &[0, 0, 1];
        const ESCAPE: &[u8] = &[0, 0, 3];
        // Same id and size as the first, but its cropping, which cancels out in
        // 32 bits, moves the pointers far out of the picture.
        let first = main_sps(120, 68, 1, [0, 0, 0, 4]);
        let second = main_sps(120, 68, 1, [0, 0, 0x4000_0000, 0xc000_0004]);
        let passed_on =
            |nals: &[&[u8]]| check_headers(&unit(nals), &mut None).map(|(nals, _)| nals);

        // `00 00 03` before a byte over 3: the library drops all three.
        let hidden = [ESCAPE, &second].concat();
        let hidden_in_sei = [&[0x06, 5, 40], START, &hidden].concat();
        let second_in_sei = [&[0x06, 5, 40], START, &second].concat();
        let mut rows: Vec<(String, Vec<u8>)> = vec![
            ("an SPS behind an escape".into(), hidden),
            ("the same inside an SEI".into(), hidden_in_sei),
            ("another SPS inside an SEI".into(), second_in_sei),
            (
                "an escaped 4 in a slice".into(),
                vec![0x65, 0x88, 0, 0, 3, 4],
            ),
            (
                "an escaped 0x80 in a PPS".into(),
                vec![0x68, 0xce, 0, 0, 3, 0x80],
            ),
            ("three zeros".into(), vec![0x65, 0x88, 0, 0, 0, 0x80]),
            ("an unescaped 2".into(), vec![0x65, 0x88, 0, 0, 2]),
            ("a zero before the type".into(), vec![0, 0x67, 0x42]),
            ("nothing".into(), vec![]),
            ("only zeros".into(), vec![0, 0]),
            ("a slice with the forbidden bit".into(), vec![0xe5, 0x88]),
            ("an SEI with the forbidden bit".into(), vec![0x86, 5]),
        ];
        let types = (0..32).filter(|kind| !matches!(kind, 1 | 5..=12));
        rows.extend(types.map(|kind| (format!("type {kind}"), vec![0x60 | kind, 0x88])));
        rows.retain(|(_, nal)| passed_on(&[&first, nal, SLICE]).is_ok());
        let accepted: Vec<_> = rows.into_iter().map(|(name, _)| name).collect();
        assert_eq!(accepted, [""; 0]);
        assert!(passed_on(&[&[0x09, 0xf0]]).is_err(), "no picture");

        // Escapes that both read alike. Zeros after a unit and units without a
        // part in the picture are left out.
        let sps = check_sps(&first).unwrap().for_library;
        let pps: &[u8] = &[0x68, 0xce];
        let slice: &[u8] = &[
            0x41, 0x9a, 0, 0, 3, 0, 0, 3, 1, 0, 0, 3, 2, 0, 0, 3, 3, 0, 0, 3,
        ];
        let padded = [slice, &[0, 0, 0]].concat();
        assert_eq!(
            passed_on(&[&[0x09, 0xf0], &first, pps, &[0x06, 5], &padded, &[0x0b]]).unwrap(),
            [START, &sps, START, pps, START, slice].concat()
        );

        // Nothing changes for units that end in an escape or are only a header,
        // nor with short start codes.
        let ends_escaped: &[u8] = &[0x65, 0x88, 0, 0, 3];
        let pps_ends_escaped: &[u8] = &[0x68, 0xce, 0, 0, 3];
        for nals in [
            [&sps, ends_escaped, SLICE],
            [&sps, pps_ends_escaped, SLICE],
            [&sps, &[0x68], &[0x65]],
        ] {
            let expected = nals.map(|nal| [START, nal].concat()).concat();
            let input = [&first, nals[1], nals[2]];
            assert_eq!(passed_on(&input).unwrap(), expected);
            let short = input.map(|nal| [START, nal].concat()).concat();
            assert_eq!(check_headers(&short, &mut None).unwrap().0, expected);
        }

        // A parameter set after a slice belongs to the next picture. The library
        // would read the slice with one PPS and decode it with the other.
        assert!(passed_on(&[&first, pps, SLICE]).is_ok());
        assert!(passed_on(&[&first, pps, SLICE, pps]).is_err(), "a late PPS");
        assert!(passed_on(&[&first, SLICE, &first]).is_err(), "a late SPS");
        let mut known = check_sps(&first);
        assert!(check_headers(&unit(&[pps, SLICE]), &mut known).is_ok());
    }

    /// The rewritten SPS is escaped again, and has to follow the same rules.
    #[test]
    fn openh264_rewritten_header_reads_alike() {
        let escapes = |nal: &[u8]| nal.windows(3).filter(|w| *w == [0, 0, 3]).count();
        let (mut with_new_escape, mut with_end_mark_alone) = (0, 0);
        for (width, height) in (1..=120).flat_map(|w| (1..=68).map(move |h| (w, h))) {
            let nal = main_sps(width, height, 1, [0; 4]);
            let sps = check_sps(&nal).unwrap().for_library;
            assert!(is_read_alike(&sps), "{width}x{height}");
            with_new_escape += usize::from(escapes(&sps) > escapes(&nal));
            with_end_mark_alone += usize::from(nal.ends_with(&[0x80]));
        }
        assert!(with_new_escape > 0 && with_end_mark_alone > 0);

        let full_hd = main_sps(120, 68, 1, [0; 4]);
        let ends_escaped = [&full_hd[..], &[0, 0, 3]].concat();
        assert!(check_headers(&unit(&[&ends_escaped, SLICE]), &mut None).is_err());

        // Baseline is passed on as it is.
        let mut baseline = full_hd;
        baseline[1] = 66;
        let (checked, _) = check_headers(&unit(&[&baseline, SLICE]), &mut None).unwrap();
        assert_eq!(
            checked,
            [&[0, 0, 1], &baseline[..], &[0, 0, 1], SLICE].concat()
        );
    }

    /// A new decoder after a seek must not get another SPS.
    #[test]
    fn openh264_header_outlives_a_flush() {
        gst::init().unwrap();
        let element = glib::Object::new::<CiscoDecoder>();
        let decoder = element.imp();
        let passes =
            |nal: &[u8]| check_headers(&unit(&[nal, SLICE]), &mut decoder.state().sps).is_ok();
        let first = main_sps(120, 68, 1, [0; 4]);
        assert!(passes(&first));
        assert!(decoder.flush());
        assert!(!passes(&main_sps(80, 45, 1, [0; 4])), "another SPS");
        assert!(passes(&first));
    }

    /// The units the library finds, with their first byte and without escapes:
    /// the loop in `WelsDecodeBs` (`decoder.cpp`, lines 813-902) without the
    /// parsing. `None` where it gives up.
    fn library_units(stream: &[u8]) -> Option<Vec<Vec<u8>>> {
        let start = stream.windows(3).position(|w| w == [0, 0, 1])?;
        let mut rest = &stream[start + 3..];
        let (mut units, mut unit, mut in_zeros) = (vec![], vec![], false);
        while let Some(byte) = rest.first() {
            let used = match rest {
                [0, 0, 2, ..] => return None,
                [0, 0, 3, ..] if in_zeros => return None,
                [0, 0, 3, next, ..] if *next > 3 => 3,
                [0, 0, 3, ..] => {
                    unit.extend([0, 0]);
                    3
                }
                [0, 0, 1, ..] => {
                    in_zeros = false;
                    units.push(std::mem::take(&mut unit));
                    3
                }
                _ => {
                    in_zeros |= rest.starts_with(&[0, 0, 0]);
                    unit.push(*byte);
                    1
                }
            };
            rest = &rest[used..];
        }
        units.push(unit);
        Some(units)
    }

    /// Every short stream that passes the check: the library reads what we meant.
    #[test]
    fn openh264_library_model_agrees() {
        const BYTES: [u8; 8] = [0, 1, 2, 3, 4, 0x65, 0x67, 0x68];
        // Not a real one, only short enough to come up.
        let mut known = Some(Sps {
            nal: vec![0x67, 4],
            for_library: vec![0x67, 83, 0, 0, 3, 1],
            max_held: 0,
            size: (16, 16),
        });
        let mut passed = 0;
        for length in 1..=7 {
            for number in 0..8_usize.pow(length) {
                let bytes = (0..length).map(|at| BYTES[(number >> (3 * at)) % 8]);
                let stream: Vec<u8> = [0, 0, 1].into_iter().chain(bytes).collect();
                let Ok((checked, _)) = check_headers(&stream, &mut known) else {
                    continue;
                };
                passed += 1;
                // What we meant: split at the start codes, then drop each 3 after
                // two zeros.
                let starts = (0..checked.len()).filter(|at| checked[*at..].starts_with(&[0, 0, 1]));
                let starts: Vec<usize> = starts.chain([checked.len()]).collect();
                let meant = starts.windows(2).map(|range| {
                    let nal = &checked[range[0] + 3..range[1]];
                    let is_escape = |at: usize| at > 1 && nal[at - 2..=at] == [0, 0, 3];
                    let kept = (0..nal.len()).filter(|at| !is_escape(*at));
                    kept.map(|at| nal[at]).collect::<Vec<u8>>()
                });
                let meant: Vec<_> = meant.collect();
                assert_eq!(library_units(&checked), Some(meant.clone()), "{stream:x?}");
                for unit in meant {
                    let is_known =
                        matches!(unit[0], 1 | 0x65 | 0x68) || unit == [0x67, 83, 0, 0, 1];
                    assert!(is_known, "{stream:x?}");
                }
            }
        }
        assert!(passed > 100_000, "{passed}");
    }

    /// Needs the network: run by `linux.sh test-media`.
    #[tokio::test]
    #[ignore = "downloads Cisco's library"]
    async fn openh264_pinned_cisco_build_loads() {
        let entry = CISCO_BUILD.expect("a build for this CPU");
        let data_dir = tempfile::tempdir().unwrap();
        install(&entry, data_dir.path(), STALL_TIMEOUT, &|_| {})
            .await
            .unwrap();
        let path = library_path(data_dir.path(), &entry.version).unwrap();
        let api = load_from(&entry, &path).unwrap();
        // SAFETY: takes no arguments and only returns a constant.
        let version = unsafe { api.WelsGetCodecVersion() };
        let version = format!(
            "{}.{}.{}",
            version.uMajor, version.uMinor, version.uRevision
        );
        assert_eq!(version, entry.version);
    }
}

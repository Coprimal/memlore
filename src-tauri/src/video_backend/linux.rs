//! Linux video backend: poster frames and transcodes through the GStreamer
//! installed on the system (or carried by the AppImage).
//!
//! Every function here fails closed. The caller deletes the original once
//! `transcode` says `true`, so anything this pipeline cannot carry over
//! faithfully (another audio codec, a second track, HDR, a missing decoder, a
//! source that stops early) returns `false` and the original is kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

use super::{openh264, TranscodeAvailability};

/// Video bitrate per engine preset, close to what AVFoundation's presets of
/// the same name produce. Recorded in `docs/desktop-parity.md`, so the Windows
/// backend can use the same numbers.
const PRESET_VIDEO_KBPS: [(&str, u32); 4] = [
    ("AVAssetExportPreset640x480", 1200),
    ("AVAssetExportPreset960x540", 2000),
    ("AVAssetExportPreset1280x720", 4000),
    ("AVAssetExportPreset1920x1080", 8000),
];

/// H.264 encoders in order of preference. The first one that opens is used; if
/// it then fails on a file, the next one gets a try. Software only: a crash in
/// a GPU driver would take the whole app down. The last one is Cisco's library,
/// once the user has downloaded it.
// TODO(later): VA-API encoders need a test on a real GPU first, see
// docs/LATER.md → "Linux plan — Phase 4 notes".
const H264_ENCODERS: [&str; 3] = ["x264enc", "openh264enc", openh264::ENCODER];

/// Elements a transcode cannot do without and no codec download can replace.
const REQUIRED_ELEMENTS: [&str; 8] = [
    "h264parse",
    "mp4mux",
    "aacparse",
    "qtdemux",
    "decodebin",
    "videoconvert",
    "videoflip",
    "videoscale",
];

/// Larger frames are refused, before they are decoded where the container
/// already says so. The pixel count covers 8K video in either orientation.
const MAX_FRAME_EDGE: i32 = 8192;
const MAX_FRAME_PIXELS: i64 = 8192 * 4320;

/// The only stream types `decodebin` may go on with: a file can hold anything,
/// whatever its name says, and each further type is one more demuxer or decoder
/// that untrusted bytes reach in the process that holds the vault keys.
// TODO(later): decode in a helper process instead, see docs/LATER.md → "Linux
// plan — Phase 4 notes".
const ALLOWED_TYPES: [&str; 13] = [
    // Containers.
    "video/quicktime",
    "application/x-3gp",
    "video/x-matroska",
    "video/webm",
    // Codecs.
    "video/x-h264",
    "video/x-h265",
    "video/x-h263",
    "video/mpeg",
    "video/x-vp8",
    "video/x-vp9",
    "video/x-av1",
    "image/jpeg",
    "video/x-raw",
];

const POSTER_TIMEOUT: Duration = Duration::from_secs(10);
const POSTER_POSITION: gst::ClockTime = gst::ClockTime::from_mseconds(500);
/// Same as the AVFoundation poster on macOS (0.8).
const POSTER_JPEG_QUALITY: u8 = 80;

const TRANSCODE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often a waiting job looks at the quit flag and its deadline.
const POLL_INTERVAL: gst::ClockTime = gst::ClockTime::from_mseconds(100);
/// How far the encoded video may end before the source does (the audio track
/// is often a little longer than the video).
const MAX_MISSING_TAIL_NS: u64 = 1_000_000_000;

/// How long past its own time limit a job may run before it counts as stuck.
const STUCK_GRACE: Duration = Duration::from_secs(15);

/// How long quitting waits for running jobs to stop and delete their output.
const QUIT_GRACE: Duration = Duration::from_secs(2);

static QUITTING: AtomicBool = AtomicBool::new(false);
static ACTIVE_JOBS: AtomicUsize = AtomicUsize::new(0);

/// The answer of `transcode_availability`, until something changes it.
static AVAILABILITY: Mutex<Option<TranscodeAvailability>> = Mutex::new(None);

/// Set once by `prepare_temp_dir`; unset when the folder could not be made.
static TEMP_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Counts a running job, so quitting can wait until it has cleaned up.
struct ActiveJob;

impl ActiveJob {
    fn begin() -> Self {
        ACTIVE_JOBS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ActiveJob {
    fn drop(&mut self) {
        ACTIVE_JOBS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Cancels running jobs and waits briefly for them, so quitting leaves no
/// half-written (unencrypted) video behind.
pub(super) fn stop_for_quit() {
    QUITTING.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + QUIT_GRACE;
    while ACTIVE_JOBS.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The answer is cached: the first call scans the plugin registry, which takes
/// seconds on a cold start, so never make it on the main thread. Only the
/// OpenH264 download and its removal reset it, so codec packages installed
/// meanwhile count after a restart.
///
/// Also starts GStreamer and adds the OpenH264 elements to it, so `warm_up`
/// only has to call this once: a job that comes first or meanwhile waits for
/// the same start, it never does a second.
// TODO(later): an Apple Journal import right after launch waits for it with the
// database locked, see docs/LATER.md → "Linux plan — Phase 4 notes".
pub(super) fn transcode_availability() -> TranscodeAvailability {
    let mut cached = AVAILABILITY.lock().unwrap_or_else(PoisonError::into_inner);
    *cached.get_or_insert_with(probe_availability)
}

/// The next `transcode_availability` probes again.
pub(super) fn reset_availability() {
    *AVAILABILITY.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Does that slow first call in the background.
//
// TODO(later): in the AppImage this rewrites the user's shared GStreamer
// registry at every start, see docs/LATER.md → "Linux plan — Phase 4 notes".
pub(super) fn warm_up() {
    let started = std::thread::Builder::new()
        .name("video-warm-up".into())
        .spawn(|| {
            transcode_availability();
        });
    if let Err(e) = started {
        log::warn!("video: no warm-up, the first use will be slow: {e}");
    }
}

fn probe_availability() -> TranscodeAvailability {
    if let Err(e) = gst::init() {
        log::warn!("video: GStreamer is not usable: {e}");
        return TranscodeAvailability::Unavailable;
    }
    // Before the checks below: a poster needs the decoder alone.
    openh264::offer_elements();
    if let Some(element) = missing_required_element() {
        log::info!("video: no compression, GStreamer element {element} is missing");
        return TranscodeAvailability::Unavailable;
    }
    if has_h264_decoder() && usable_h264_encoders().next().is_some() {
        TranscodeAvailability::Available
    } else if openh264::is_offered() {
        TranscodeAvailability::NeedsCodecDownload
    } else {
        TranscodeAvailability::Unavailable
    }
}

fn missing_required_element() -> Option<&'static str> {
    REQUIRED_ELEMENTS
        .into_iter()
        .find(|name| gst::ElementFactory::find(name).is_none())
}

/// Counts only what `decodebin` picks with `force-sw-decoders`.
fn has_h264_decoder() -> bool {
    let h264 = gst::Caps::new_empty_simple("video/x-h264");
    gst::ElementFactory::factories_with_type(
        gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_VIDEO,
        gst::Rank::Marginal,
    )
    .iter()
    .any(|factory| {
        !factory.has_type(gst::ElementFactoryType::HARDWARE) && factory.can_sink_any_caps(&h264)
    })
}

fn usable_h264_encoders() -> impl Iterator<Item = &'static str> {
    H264_ENCODERS.into_iter().filter(|name| encoder_opens(name))
}

/// A registered encoder can still be unusable, which only shows when it opens.
fn encoder_opens(name: &str) -> bool {
    let Ok(encoder) = gst::ElementFactory::make(name).build() else {
        return false;
    };
    let opens = encoder.set_state(gst::State::Ready).is_ok();
    let _ = encoder.set_state(gst::State::Null);
    opens
}

/// Makes `<data_dir>/transcode-tmp`, empty and closed to other users. `/tmp` is
/// neither: transcodes are unencrypted copies of journal videos, and one cut off
/// by a crash would stay there.
pub(super) fn prepare_temp_dir(data_dir: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    let dir = data_dir.join("transcode-tmp");
    // A failure shows below: `create` refuses a folder that is still there.
    let _ = std::fs::remove_dir_all(&dir);
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {
            let _ = TEMP_DIR.set(dir);
        }
        Err(e) => log::warn!("video: no compression, cannot make its temp folder: {e}"),
    }
}

pub(super) fn temp_dir() -> Option<PathBuf> {
    TEMP_DIR.get().cloned()
}

/// Lies beside a video while its poster is being decoded.
// TODO(later): deleting a video leaves its marker behind, see docs/LATER.md →
// "Linux plan — Phase 4 notes".
fn poster_marker(video: &Path) -> PathBuf {
    let mut name = video.as_os_str().to_owned();
    name.push(".poster-running");
    PathBuf::from(name)
}

pub(super) async fn extract_poster_jpeg(video: PathBuf, max_edge: usize) -> Option<Vec<u8>> {
    // A list of entries asks for many posters at once, and each one decodes
    // full-size frames.
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = ONE_AT_A_TIME.lock().await;
    // The slow first start must not count against this file's time limit. Not
    // just `gst::init`: the OpenH264 decoder is added to GStreamer here.
    tokio::task::spawn_blocking(transcode_availability)
        .await
        .ok()?;

    let gave_up = Arc::new(AtomicBool::new(false));
    let is_late = gave_up.clone();
    let job = tokio::task::spawn_blocking(move || {
        let _job = ActiveJob::begin();
        if QUITTING.load(Ordering::SeqCst) {
            return Err("the app is quitting".to_string());
        }
        // A missing poster is asked for again whenever its entry shows. Should
        // this file crash a decoder, and with it the app, the marker stays and
        // stops the next attempt, or the app would die at every unlock.
        let marker = poster_marker(&video);
        std::fs::File::create_new(&marker)
            .map_err(|e| format!("cannot mark it as running, or an earlier try died: {e}"))?;
        let result = poster_jpeg(&video, max_edge);
        if !is_late.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&marker);
        }
        result
    });
    let result = match tokio::time::timeout(POSTER_TIMEOUT + STUCK_GRACE, job).await {
        Ok(joined) => joined.ok()?,
        Err(_) => {
            // A decoder that hangs also hangs the shutdown of its pipeline, and
            // a thread cannot be killed: it is leaked on purpose. The marker
            // stays, because each new try would leak one more.
            gave_up.store(true, Ordering::SeqCst);
            Err("the decoder is stuck".into())
        }
    };
    result
        .map_err(|reason| log::info!("video: no poster frame: {reason}"))
        .ok()
}

pub(super) async fn transcode(src: PathBuf, out: PathBuf, preset: &'static str) -> bool {
    let output = out.clone();
    let gave_up = Arc::new(AtomicBool::new(false));
    let is_late = gave_up.clone();
    let job = tokio::task::spawn_blocking(move || {
        let _job = ActiveJob::begin();
        // Checked after `begin`: either this sees the flag, or `stop_for_quit`
        // sees the job and waits for it.
        if QUITTING.load(Ordering::SeqCst) {
            return false;
        }
        let done = transcode_blocking(&src, &out, preset)
            .map_err(|reason| log::warn!("video: original kept, not compressed: {reason}"))
            .is_ok();
        if is_late.load(Ordering::SeqCst) {
            delete_output(&out);
        }
        done
    });
    let done = match tokio::time::timeout(TRANSCODE_TIMEOUT + STUCK_GRACE, job).await {
        Ok(joined) => joined.unwrap_or(false),
        Err(_) => {
            // The thread is leaked on purpose, as for a poster. Waiting for it
            // would hold every later clip out of the cloud until a restart.
            log::warn!("video: original kept, not compressed: the pipeline is stuck");
            gave_up.store(true, Ordering::SeqCst);
            false
        }
    };
    if !done {
        delete_output(&output);
    }
    if !done && QUITTING.load(Ordering::SeqCst) {
        // `false` would make the compression queue release the original
        // uncompressed. A clip cut off by quitting must stay held instead, so
        // the sweep after the next unlock retries it. Never returning is safe:
        // the quit paths stop the queue (which removes its crash marker) before
        // they set the flag, and the process is about to end.
        std::future::pending::<()>().await;
    }
    done
}

fn poster_jpeg(video: &Path, max_edge: usize) -> Result<Vec<u8>, String> {
    gst::init().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + POSTER_TIMEOUT;
    // Same bounds as the macOS backend.
    let edge = max_edge.clamp(64, 4096) as u32;

    let pipeline = Pipeline::new();
    let appsink = gst_app::AppSink::builder()
        .sync(false)
        .max_buffers(1)
        .build();
    let size_filter = make("capsfilter")?;
    add_video_chain(
        &pipeline.0,
        video,
        &size_filter,
        &[appsink.clone().upcast()],
        "RGB",
        (edge, edge),
        None,
    )?;

    pipeline.set_state(gst::State::Paused)?;
    pipeline.wait_for(gst::MessageType::AsyncDone, deadline, &|| Ok(()))?;
    let first = pull_preroll(&appsink, deadline).ok_or("no video frame")?;

    // The first frame is often black, so prefer a later one. A clip shorter
    // than that has none, which is no error.
    let later = pipeline
        .0
        .seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            POSTER_POSITION,
        )
        .map_err(|e| e.to_string())
        .and_then(|()| {
            pipeline
                .wait_for(gst::MessageType::AsyncDone, deadline, &|| Ok(()))
                .map_err(String::from)
        })
        .ok()
        .and_then(|()| pull_preroll(&appsink, deadline));
    encode_jpeg(&later.unwrap_or(first))
}

fn pull_preroll(appsink: &gst_app::AppSink, deadline: Instant) -> Option<gst::Sample> {
    let left = deadline.saturating_duration_since(Instant::now());
    appsink.try_pull_preroll(gst::ClockTime::from_mseconds(left.as_millis() as u64))
}

fn encode_jpeg(sample: &gst::Sample) -> Result<Vec<u8>, String> {
    let caps = sample.caps().ok_or("a frame without caps")?;
    let info = gst_video::VideoInfo::from_caps(caps).map_err(|e| e.to_string())?;
    let buffer = sample.buffer().ok_or("a sample without a frame")?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
        .map_err(|e| e.to_string())?;
    let data = frame.plane_data(0).map_err(|e| e.to_string())?;
    let stride = usize::try_from(info.stride()[0]).map_err(|e| e.to_string())?;
    let row_bytes = info.width() as usize * 3;
    if row_bytes == 0 || stride < row_bytes {
        return Err("a frame with an unusable row size".into());
    }
    // GStreamer pads each row to a multiple of 4 bytes; the encoder wants none.
    let mut rgb = Vec::with_capacity(row_bytes * info.height() as usize);
    for row in data.chunks(stride).take(info.height() as usize) {
        rgb.extend_from_slice(row.get(..row_bytes).ok_or("a truncated frame")?);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, POSTER_JPEG_QUALITY)
        .encode(
            &rgb,
            info.width(),
            info.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(jpeg)
}

fn transcode_blocking(src: &Path, out: &Path, preset: &str) -> Result<(), String> {
    let kbps = PRESET_VIDEO_KBPS
        .iter()
        .find_map(|(name, kbps)| (*name == preset).then_some(*kbps))
        .ok_or("unknown preset")?;
    let limit = super::preset_box(preset).ok_or("unknown preset")?;
    // Not just `gst::init`: a clip held since the last start can come before the
    // warm-up, and the OpenH264 elements are added to GStreamer here.
    transcode_availability();
    gst::init().map_err(|e| e.to_string())?;
    if let Some(element) = missing_required_element() {
        return Err(format!("GStreamer element {element} is missing"));
    }

    let deadline = Instant::now() + TRANSCODE_TIMEOUT;
    let mut failure = String::from("no usable H.264 encoder");
    for encoder in usable_h264_encoders() {
        let result = transcode_with(encoder, kbps, limit, src, out, deadline);
        let Err(attempt) = result else {
            // mp4mux deletes this file itself; make sure.
            let _ = std::fs::remove_file(faststart_file(out));
            return Ok(());
        };
        delete_output(out);
        failure = format!("{encoder}: {}", attempt.reason);
        if attempt.is_final || QUITTING.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break;
        }
    }
    Err(failure)
}

/// Why an attempt with one encoder ended. After a final one, the next encoder
/// would fail for the same reason.
struct Failure {
    reason: String,
    is_final: bool,
}

impl Failure {
    fn for_good(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            is_final: true,
        }
    }
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self {
            reason,
            is_final: false,
        }
    }
}

impl From<&str> for Failure {
    fn from(reason: &str) -> Self {
        reason.to_string().into()
    }
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        failure.reason
    }
}

fn delete_output(out: &Path) {
    let _ = std::fs::remove_file(faststart_file(out));
    let _ = std::fs::remove_file(out);
}

/// Where `mp4mux` keeps the media data until it can write the index before it.
/// Its own default is a guessable name in the shared temp folder.
fn faststart_file(out: &Path) -> PathBuf {
    out.with_extension("faststart")
}

fn transcode_with(
    encoder: &str,
    kbps: u32,
    limit: (u32, u32),
    src: &Path,
    out: &Path,
    deadline: Instant,
) -> Result<(), Failure> {
    let source_size = std::fs::metadata(src).map_err(|e| e.to_string())?.len();
    let pipeline = Pipeline::new();
    let size_filter = make("capsfilter")?;
    let encoder = make_encoder(encoder, kbps)?;
    // Statically linked before the start: mp4mux takes no new track later.
    let parser = make("h264parse")?;
    let mux = make("mp4mux")?;
    mux.set_property("faststart", true);
    mux.set_property("faststart-file", utf8(&faststart_file(out))?);
    let filesink = make("filesink")?;
    filesink.set_property("location", utf8(out)?);

    let progress = add_video_chain(
        &pipeline.0,
        src,
        &size_filter,
        &[make("queue")?, encoder, parser, mux.clone(), filesink],
        "{ I420, NV12 }",
        limit,
        Some(mux),
    )?;
    let filtered = size_filter
        .static_pad("src")
        .ok_or("a filter without a source pad")?;
    let reached = progress.clone();
    filtered.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if let Some(gst::PadProbeData::Buffer(frame)) = &info.data {
            if let Some(start) = frame.pts() {
                let length = frame.duration().map_or(0, |d| d.nseconds());
                let end = start.nseconds().saturating_add(length);
                reached.reached_ns.fetch_max(end, Ordering::SeqCst);
            }
        }
        gst::PadProbeReturn::Ok
    });

    pipeline.set_state(gst::State::Playing)?;
    // The caller only keeps a smaller file, so do not fill the disk with a
    // larger one. The media data is in the scratch file until the very end.
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    let scratch = faststart_file(out);
    pipeline.wait_for(gst::MessageType::Eos, deadline, &|| {
        if size(out).max(size(&scratch)) >= source_size {
            return Err(Failure::for_good("no smaller than the original"));
        }
        Ok(())
    })?;

    // A damaged source can end early without an error. The original goes away
    // after this, so the encoded video must reach its end (0: length unknown).
    let expected = progress.source_ns.load(Ordering::SeqCst);
    let reached = progress.reached_ns.load(Ordering::SeqCst);
    if reached.saturating_add(MAX_MISSING_TAIL_NS) < expected {
        return Err(Failure::for_good("the video ended before its source did"));
    }
    Ok(())
}

fn make_encoder(name: &str, kbps: u32) -> Result<gst::Element, String> {
    let encoder = make(name)?;
    if name == "openh264enc" {
        // Counts in bit/s, unlike x264enc, and ignores the bitrate in its
        // default (quality) mode.
        encoder.set_property("bitrate", kbps * 1000);
        encoder.set_property_from_str("rate-control", "bitrate");
    } else {
        encoder.set_property("bitrate", kbps);
    }
    Ok(encoder)
}

/// A pipeline that is always shut down, on every way out.
struct Pipeline(gst::Pipeline);

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

impl Pipeline {
    fn new() -> Self {
        Self(gst::Pipeline::new())
    }

    fn set_state(&self, state: gst::State) -> Result<(), String> {
        self.0
            .set_state(state)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Waits for `awaited`, but not past an error, `deadline`, quitting or a
    /// failed `check`, which runs at least once per `POLL_INTERVAL`.
    fn wait_for(
        &self,
        awaited: gst::MessageType,
        deadline: Instant,
        check: &dyn Fn() -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let bus = self.0.bus().ok_or("a pipeline without a bus")?;
        loop {
            if QUITTING.load(Ordering::SeqCst) {
                return Err("the app is quitting".into());
            }
            if Instant::now() >= deadline {
                return Err("timed out".into());
            }
            check()?;
            let Some(message) = bus.timed_pop(POLL_INTERVAL) else {
                continue;
            };
            if let gst::MessageView::Error(e) = message.view() {
                return Err(e.error().to_string().into());
            }
            if message.type_() == awaited {
                return Ok(());
            }
        }
    }
}

/// What the streaming threads report back about the video track.
#[derive(Default)]
struct Progress {
    /// A decoded video track was found.
    found: AtomicBool,
    /// Length of the source, 0 when the container does not say.
    source_ns: AtomicU64,
    /// End of the last frame handed to the encoder.
    reached_ns: AtomicU64,
}

/// The static half of the pipeline, which the decoded tracks are plugged into.
struct Target {
    head: gst::Element,
    size_filter: gst::Element,
    formats: &'static str,
    limit: (u32, u32),
    /// `Some` for a transcode: takes the audio, and every track must be kept.
    mux: Option<gst::Element>,
    progress: Arc<Progress>,
}

/// Builds `file → decode → convert → rotate → scale → size_filter → tail`.
///
/// Used for posters too, in place of `uridecodebin`: a `filesrc` can only ever
/// open a local file, so a crafted video cannot make the app use the network.
fn add_video_chain(
    pipeline: &gst::Pipeline,
    src: &Path,
    size_filter: &gst::Element,
    tail: &[gst::Element],
    formats: &'static str,
    limit: (u32, u32),
    mux: Option<gst::Element>,
) -> Result<Arc<Progress>, String> {
    let source = make("filesrc")?;
    source.set_property("location", utf8(src)?);
    let decoder = make("decodebin")?;
    // VA-API decoders crashed inside virtual machines (STOP L1), and a crash
    // here takes the whole app down.
    // TODO(later): hardware-only decoders are ignored, see docs/LATER.md →
    // "Linux plan — Phase 4 notes".
    decoder.set_property("force-sw-decoders", true);

    let head = make("videoconvert")?;
    let flip = make("videoflip")?;
    // Phones record sideways plus a rotation tag. Not every mp4mux version
    // writes that tag, so the frames themselves are turned upright.
    flip.set_property_from_str("video-direction", "auto");
    let scale = make("videoscale")?;
    scale.set_property_from_str("method", "bilinear2");
    // The size is computed from the frame, so there is nothing to letterbox.
    scale.set_property("add-borders", false);

    let mut chain = vec![head.clone(), flip, scale, size_filter.clone()];
    chain.extend_from_slice(tail);
    pipeline
        .add_many([&source, &decoder])
        .and_then(|()| pipeline.add_many(&chain))
        .and_then(|()| source.link(&decoder))
        .and_then(|()| gst::Element::link_many(&chain))
        .map_err(|e| e.to_string())?;

    let progress = Arc::new(Progress::default());
    let target = Arc::new(Target {
        head,
        size_filter: size_filter.clone(),
        formats,
        limit,
        mux,
        progress: progress.clone(),
    });
    connect_decoder(&decoder, target);
    Ok(progress)
}

/// These callbacks run on GStreamer's threads, called from C: a panic there
/// would abort the app, so they only ever report an error on the bus.
fn connect_decoder(decoder: &gst::Element, target: Arc<Target>) {
    decoder.connect("autoplug-continue", false, |args| {
        let decode = args
            .get(2)
            .and_then(|caps| caps.get::<gst::Caps>().ok())
            .is_some_and(|caps| may_decode(&caps));
        Some(decode.to_value())
    });
    decoder.connect("unknown-type", false, |args| {
        let decoder = args.first().and_then(|e| e.get::<gst::Element>().ok());
        if let Some(decoder) = decoder {
            let caps = args.get(2).and_then(|caps| caps.get::<gst::Caps>().ok());
            let format = caps.as_deref().map_or("unknown", format_name);
            fail(&decoder, &format!("no decoder for {format}"));
        }
        None
    });
    let progress = target.progress.clone();
    decoder.connect_no_more_pads(move |decoder| {
        // Without this a file with only an audio track would "succeed".
        if !progress.found.load(Ordering::SeqCst) {
            fail(decoder, "no video track");
        }
    });
    decoder.connect_pad_added(move |decoder, pad| {
        if let Err(reason) = plug_track(decoder, pad, &target) {
            fail(decoder, &reason);
        }
    });
}

pub(super) fn fail(element: &gst::Element, reason: &str) {
    gst::element_error!(element, gst::StreamError::Failed, ("{reason}"));
}

fn format_name(caps: &gst::CapsRef) -> &str {
    caps.structure(0).map_or("unknown", |s| s.name().as_str())
}

/// Whether `decodebin` may go on with a stream. Refused streams come out of it
/// as they are, such as audio, which is copied and never decoded. A playlist
/// (HLS, DASH), which would fetch URLs, is refused as well.
fn may_decode(caps: &gst::CapsRef) -> bool {
    let Some(structure) = caps.structure(0) else {
        return false;
    };
    let name = structure.name().as_str();
    // The same name also stands for a container (MPEG program stream).
    let is_program_stream = structure.get::<bool>("systemstream").unwrap_or(false);
    ALLOWED_TYPES.contains(&name) && !is_program_stream && !is_too_large(caps)
}

/// A side the caps do not name counts as fine: the decoded frames are checked
/// again.
pub(super) fn is_too_large(caps: &gst::CapsRef) -> bool {
    let side = |name| {
        caps.structure(0)
            .and_then(|s| s.get::<i32>(name).ok())
            .unwrap_or(0)
    };
    is_size_too_large(side("width"), side("height"))
}

pub(super) fn is_size_too_large(width: i32, height: i32) -> bool {
    width.max(height) > MAX_FRAME_EDGE || i64::from(width) * i64::from(height) > MAX_FRAME_PIXELS
}

fn plug_track(decoder: &gst::Element, pad: &gst::Pad, target: &Arc<Target>) -> Result<(), String> {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    let name = format_name(&caps);
    if name == "video/x-raw" {
        if target.progress.found.swap(true, Ordering::SeqCst) {
            return match target.mux {
                Some(_) => Err("more than one video track".into()),
                None => Ok(()),
            };
        }
        refuse_large_frames(decoder, pad);
        link_on_first_frame(decoder, pad, target.clone());
        Ok(())
    } else if name.starts_with("video/") || name.starts_with("image/") {
        Err(format!("a {name} track that cannot be used"))
    } else if name.starts_with("audio/") {
        match &target.mux {
            Some(mux) => plug_aac(decoder, pad, &caps, mux),
            None => Ok(()),
        }
    } else {
        // Subtitles, timed metadata: left out, as on macOS.
        Ok(())
    }
}

/// Copies an AAC track into the output, without decoding it.
fn plug_aac(
    decoder: &gst::Element,
    pad: &gst::Pad,
    caps: &gst::CapsRef,
    mux: &gst::Element,
) -> Result<(), String> {
    let is_aac = caps.structure(0).is_some_and(|s| {
        s.name().as_str() == "audio/mpeg" && s.get::<i32>("mpegversion").is_ok_and(|v| v == 4)
    });
    if !is_aac {
        // TODO(later): encode other audio codecs to AAC, see docs/LATER.md →
        // "Linux plan — Phase 4 notes".
        return Err(format!("{} audio cannot be copied", format_name(caps)));
    }
    let bin = decoder
        .parent()
        .and_downcast::<gst::Bin>()
        .ok_or("a decoder outside a pipeline")?;
    let queue = make("queue")?;
    // The encoder holds back many frames before its first output, and the
    // muxer waits for it. The audio of that time has to fit in here.
    queue.set_property("max-size-buffers", 0u32);
    queue.set_property("max-size-time", 0u64);
    queue.set_property("max-size-bytes", 64u32 * 1024 * 1024);
    let parser = make("aacparse")?;
    bin.add_many([&queue, &parser])
        .and_then(|()| queue.link(&parser))
        .and_then(|()| parser.link(mux))
        .and_then(|()| parser.sync_state_with_parent())
        .and_then(|()| queue.sync_state_with_parent())
        .map_err(|e| e.to_string())?;
    let sink = queue
        .static_pad("sink")
        .ok_or("a queue without a sink pad")?;
    pad.link(&sink).map(|_| ()).map_err(|e| e.to_string())
}

/// Catches a stream that switches to larger frames halfway. Its frames are
/// dropped from then on, as the elements after this never saw the new size.
fn refuse_large_frames(decoder: &gst::Element, pad: &gst::Pad) {
    let decoder = decoder.downgrade();
    let refused = AtomicBool::new(false);
    pad.add_probe(
        gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM,
        move |_, info| {
            if let Some(gst::PadProbeData::Event(event)) = &info.data {
                if let gst::EventView::Caps(event) = event.view() {
                    if is_too_large(event.caps()) && !refused.swap(true, Ordering::SeqCst) {
                        if let Some(decoder) = decoder.upgrade() {
                            fail(&decoder, "the frames are too large");
                        }
                    }
                }
            }
            if refused.load(Ordering::SeqCst) {
                gst::PadProbeReturn::Drop
            } else {
                gst::PadProbeReturn::Ok
            }
        },
    );
}

/// Links the decoded video when its first frame is about to flow. Only then
/// has the rotation tag surely passed the pad, and the output size needs it.
fn link_on_first_frame(decoder: &gst::Element, pad: &gst::Pad, target: Arc<Target>) {
    let decoder = decoder.downgrade();
    pad.add_probe(
        gst::PadProbeType::BLOCK | gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM,
        move |pad, info| {
            let result = match &info.data {
                Some(gst::PadProbeData::Buffer(_)) => link_video(pad, &target),
                Some(gst::PadProbeData::Event(event)) if event.type_() == gst::EventType::Eos => {
                    Err("a video track without frames".into())
                }
                // `Pass` lets it through; `Ok` would keep the pad blocked.
                _ => return gst::PadProbeReturn::Pass,
            };
            if let Err(reason) = result {
                if let Some(decoder) = decoder.upgrade() {
                    fail(&decoder, &reason);
                }
            }
            gst::PadProbeReturn::Remove
        },
    );
}

fn link_video(pad: &gst::Pad, target: &Target) -> Result<(), String> {
    let caps = pad.current_caps().ok_or("a frame without caps")?;
    let info = gst_video::VideoInfo::from_caps(&caps).map_err(|e| e.to_string())?;
    if is_too_large(&caps) {
        return Err("the frames are too large".into());
    }
    let is_hdr = matches!(
        info.colorimetry().transfer(),
        gst_video::VideoTransferFunction::Smpte2084 | gst_video::VideoTransferFunction::AribStdB67
    );
    if is_hdr && target.mux.is_some() {
        // Without tone mapping the result looks washed out, for good.
        // TODO(later): tone-map HDR, see docs/LATER.md → "Linux plan — Phase 4
        // notes".
        return Err("HDR video".into());
    }

    let (width, height) = fit(display_size(&info, is_sideways(pad)), target.limit);
    let size = format!(
        "video/x-raw,format={},width={width},height={height},pixel-aspect-ratio=1/1",
        target.formats
    )
    .parse::<gst::Caps>()
    .map_err(|e| e.to_string())?;
    target.size_filter.set_property("caps", &size);

    let length = pad.query_duration::<gst::ClockTime>();
    target
        .progress
        .source_ns
        .store(length.map_or(0, |l| l.nseconds()), Ordering::SeqCst);

    let sink = target
        .head
        .static_pad("sink")
        .ok_or("a converter without a sink pad")?;
    pad.link(&sink).map(|_| ()).map_err(|e| e.to_string())
}

/// Whether the rotation tag swaps width and height.
fn is_sideways(pad: &gst::Pad) -> bool {
    use gst_video::VideoOrientationMethod as Turn;
    (0..)
        .map_while(|index| pad.sticky_event::<gst::event::Tag>(index))
        .filter_map(|event| Turn::from_tag(event.tag()))
        .last()
        .is_some_and(|turn| matches!(turn, Turn::_90r | Turn::_90l | Turn::UlLr | Turn::UrLl))
}

/// The size a player shows: square pixels, upright.
fn display_size(info: &gst_video::VideoInfo, sideways: bool) -> (u32, u32) {
    let par = info.par();
    let (numer, denom) = (par.numer().max(1) as u64, par.denom().max(1) as u64);
    // A nonsense pixel shape must not overflow the arithmetic in `fit`.
    let width = (u64::from(info.width()) * numer / denom).clamp(1, 65_536) as u32;
    if sideways {
        (info.height(), width)
    } else {
        (width, info.height())
    }
}

/// Fits `size` into `limit`, turned to the same orientation: a portrait clip
/// gets 540x960 from the 960x540 preset, as on macOS. Never enlarges, and
/// rounds down to even sides, which H.264 (4:2:0) needs.
fn fit(size: (u32, u32), limit: (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(size.0), u64::from(size.1));
    let (long, short) = (limit.0.max(limit.1), limit.0.min(limit.1));
    let (max_width, max_height) = if height > width {
        (u64::from(short), u64::from(long))
    } else {
        (u64::from(long), u64::from(short))
    };
    let (numer, denom) = if width <= max_width && height <= max_height {
        (1, 1)
    } else if width * max_height >= height * max_width {
        (max_width, width)
    } else {
        (max_height, height)
    };
    let scaled = |side: u64| ((side * numer / denom) & !1).max(2) as u32;
    (scaled(width), scaled(height))
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|e| e.to_string())
}

/// GStreamer takes file names as UTF-8 strings.
fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "a file name that is not UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gst::glib;
    use gst_pbutils::prelude::*;
    use gstreamer_pbutils as gst_pbutils;
    use std::collections::BTreeMap;
    use std::io::Write;

    /// 1280x720, 2 s, H.264 High at about 6.5 Mbit/s plus AAC: a generated test
    /// pattern and a tone. The bitrate keeps "smaller than the input" certain.
    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video_1280x720_2s_hi.mp4")
    }

    /// Whether to skip because a codec is not installed. The plain test run
    /// may skip; `linux.sh test-media` sets the variable, so it never can.
    fn skip(needs_encoder: bool) -> bool {
        gst::init().unwrap();
        let missing = if let Some(element) = missing_required_element() {
            element
        } else if !has_h264_decoder() {
            "an H.264 decoder (avdec_h264 or openh264dec)"
        } else if needs_encoder && usable_h264_encoders().next().is_none() {
            "an H.264 encoder (x264enc or openh264enc)"
        } else {
            return false;
        };
        let required = std::env::var("MEMLORE_REQUIRE_MEDIA_TESTS").is_ok_and(|v| v == "1");
        assert!(!required, "missing GStreamer element: {missing}");
        // Not `println!`: the test harness hides that when a test passes.
        let _ = writeln!(
            std::io::stderr(),
            "skipped, missing GStreamer element: {missing}"
        );
        true
    }

    #[tokio::test]
    async fn gstreamer_poster_from_fixture() {
        if skip(false) {
            return;
        }
        let jpeg = extract_poster_jpeg(fixture(), 480)
            .await
            .expect("a poster frame");
        let poster = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((poster.width(), poster.height()), (480, 270));
    }

    /// A marker means an earlier attempt took the app down with it.
    #[tokio::test]
    async fn gstreamer_poster_marker_stops_a_retry() {
        if skip(false) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        std::fs::copy(fixture(), &video).unwrap();
        let marker = poster_marker(&video);

        std::fs::write(&marker, "").unwrap();
        assert!(extract_poster_jpeg(video.clone(), 480).await.is_none());
        assert!(marker.exists(), "a refused attempt must keep the marker");

        // The same file has a poster without it, so only the marker said no.
        std::fs::remove_file(&marker).unwrap();
        assert!(extract_poster_jpeg(video.clone(), 480).await.is_some());
        assert!(!marker.exists(), "left after a success");

        std::fs::write(&video, "not a video").unwrap();
        assert!(extract_poster_jpeg(video, 480).await.is_none());
        assert!(!marker.exists(), "left after an ordinary error");
    }

    /// The original is deleted after `true`, so half a video must never pass.
    #[tokio::test]
    async fn gstreamer_transcode_refuses_truncated_source() {
        if skip(true) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("cut.mp4");
        let whole = std::fs::read(fixture()).unwrap();
        std::fs::write(&src, &whole[..whole.len() / 2]).unwrap();

        let out_dir = tempfile::tempdir().unwrap();
        let out = out_dir.path().join("out.mp4");
        assert!(!transcode(src, out, "AVAssetExportPreset960x540").await);
        assert_eq!(std::fs::read_dir(out_dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn gstreamer_transcode_shrinks_fixture() {
        if skip(true) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.mp4");
        assert!(transcode(fixture(), out.clone(), "AVAssetExportPreset960x540").await);

        let uri = glib::filename_to_uri(&out, None).unwrap();
        let info = gst_pbutils::Discoverer::new(gst::ClockTime::from_seconds(30))
            .and_then(|discoverer| discoverer.discover_uri(&uri))
            .unwrap();
        let video = info.video_streams();
        let audio = info.audio_streams();
        assert_eq!((video.len(), audio.len()), (1, 1));
        assert_eq!(format_name(&video[0].caps().unwrap()), "video/x-h264");
        assert!(video[0].width() <= 960 && video[0].height() <= 540);
        let audio = audio[0].caps().unwrap();
        assert_eq!(format_name(&audio), "audio/mpeg");
        let version = audio.structure(0).unwrap().get::<i32>("mpegversion");
        assert_eq!(version.unwrap(), 4);

        let size = |path: &Path| std::fs::metadata(path).unwrap().len();
        assert!(size(&out) < size(&fixture()));
        // Only the result is left behind, no muxer scratch file.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Runs a pipeline to its end. Returns the times of what reaches the element
    /// called `out`.
    fn run(description: &str) -> Vec<gst::ClockTime> {
        let element = gst::parse_launch(description).unwrap();
        let pipeline = Pipeline(element.downcast().unwrap());
        let times = Arc::new(Mutex::new(Vec::new()));
        let seen = times.clone();
        let out = pipeline
            .0
            .by_name("out")
            .unwrap()
            .static_pad("sink")
            .unwrap();
        out.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if let Some(gst::PadProbeData::Buffer(buffer)) = &info.data {
                seen.lock().unwrap().push(buffer.pts().unwrap_or_default());
            }
            gst::PadProbeReturn::Ok
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        pipeline
            .wait_for(gst::MessageType::Eos, deadline, &|| Ok(()))
            .map_err(String::from)
            .unwrap();
        let times = times.lock().unwrap().clone();
        times
    }

    /// The frames of `video` (30 per second) by their place in it, decoded by
    /// libav and scaled to 160x90 I420.
    fn small_frames(video: &Path) -> BTreeMap<u64, Vec<u8>> {
        let raw = video.with_extension("raw");
        let times = run(&format!(
            "filesrc location={} ! qtdemux ! h264parse ! avdec_h264 ! videoconvert \
             ! videoscale ! video/x-raw,format=I420,width=160,height=90 \
             ! filesink name=out location={}",
            video.display(),
            raw.display(),
        ));
        let info = gst_video::VideoInfo::builder(gst_video::VideoFormat::I420, 160, 90)
            .build()
            .unwrap();
        let bytes = std::fs::read(raw).unwrap();
        assert_eq!(bytes.len(), times.len() * info.size());
        times
            .iter()
            .map(|time| ((*time - times[0]).mseconds() as f64 * 0.03).round() as u64)
            .zip(bytes.chunks(info.size()).map(<[u8]>::to_vec))
            .collect()
    }

    /// A machine without an H.264 codec, from the download to the removal, with
    /// clips that have B-frames. Runs itself again in a process of its own,
    /// because it takes the system's codecs away from GStreamer. Needs the
    /// network: run by `linux.sh test-media`.
    #[tokio::test]
    #[ignore = "downloads Cisco's library"]
    async fn openh264_codec_decodes_and_encodes() {
        if skip(true) {
            return;
        }
        if let Some(dir) = std::env::var_os(CHILD) {
            return with_cisco_only(Path::new(&dir)).await;
        }

        // The fixture has B-frames only at its start, where the library's own
        // order goes wrong later on. The others have them throughout, and a size
        // that needs cropping; the last one also has four slices per frame.
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(fixture(), dir.path().join("fixture.mp4")).unwrap();
        for (clip, profile, option) in [
            ("high", "high", ""),
            ("main", "main", ""),
            ("slices", "high", "option-string=slices=4"),
        ] {
            run(&format!(
                "filesrc location={} ! qtdemux ! h264parse ! avdec_h264 ! videoscale \
                 ! video/x-raw,width=1270,height=714,pixel-aspect-ratio=1/1 \
                 ! x264enc bitrate=8000 b-adapt=false bframes=3 b-pyramid=true {option} \
                 ! video/x-h264,profile={profile} ! h264parse ! mp4mux \
                 ! filesink name=out location={}/{clip}.mp4",
                fixture().display(),
                dir.path().display(),
            ));
        }
        // x264 writes its settings into the stream.
        let sliced = std::fs::read(dir.path().join("slices.mp4")).unwrap();
        assert!(sliced.windows(9).any(|bytes| bytes == b" slices=4"));

        run_again(dir.path());

        // Each frame of the source looks like the same one of the result, and
        // less like the ones next to that: none is lost, garbled or out of order.
        let difference = |a: &[u8], b: &[u8]| {
            let sum: u64 = a
                .iter()
                .zip(b)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            sum as f64 / a.len() as f64
        };
        for (clip, count) in CLIPS {
            let source = small_frames(&dir.path().join(format!("{clip}.mp4")));
            let result = small_frames(&dir.path().join(format!("{clip}-out.mp4")));
            assert_eq!(result.len(), count, "{clip}");
            assert!(source.len() >= 59, "{clip}");
            for (index, frame) in &source {
                let own = difference(frame, &result[index]);
                assert!(own < 5.0, "{clip}: frame {index} is off by {own}");
                for neighbour in [index.wrapping_sub(1), index + 1] {
                    if let Some(neighbour) = result.get(&neighbour) {
                        let other = difference(frame, neighbour);
                        assert!(own < other, "{clip}: frame {index}: {own}, next {other}");
                    }
                }
            }
        }
    }

    /// The folder for a process started by `run_again`.
    const CHILD: &str = "MEMLORE_TEST_OPENH264_DIR";

    fn run_again(dir: &Path) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--ignored", "--nocapture"])
            .arg("video_backend::linux::tests::openh264_codec_decodes_and_encodes")
            .env(CHILD, dir)
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// The clips and how many frames they have. libav drops one of the fixture's
    /// B-frames, as that does not say how far its frames are reordered, so the
    /// clips made from it have one less.
    const CLIPS: [(&str, usize); 4] = [("fixture", 60), ("high", 59), ("main", 59), ("slices", 59)];

    async fn with_cisco_only(dir: &Path) {
        let registry = gst::Registry::get();
        for name in ["avdec_h264", "openh264dec", "x264enc", "openh264enc"] {
            if let Some(feature) = registry.lookup_feature(name) {
                registry.remove_feature(&feature);
            }
        }
        openh264::set_data_dir(dir);
        let src = dir.join("high.mp4");
        let refused = dir.join("refused.mp4");
        let preset = "AVAssetExportPreset960x540";
        // The next start of the app, with the codec there: a clip still held is
        // compressed before anything has asked what is available.
        let restart = dir.join("restart");
        if restart.exists() {
            let result = dir.join("restart-out.mp4");
            return transcode_blocking(&src, &result, preset).unwrap();
        }
        // Fails here when the system has yet another codec.
        assert_eq!(
            transcode_availability(),
            TranscodeAvailability::NeedsCodecDownload
        );
        assert!(!transcode(src.clone(), refused.clone(), preset).await);

        openh264::download(|_| {}).await.unwrap();
        assert_eq!(transcode_availability(), TranscodeAvailability::Available);
        let jpeg = extract_poster_jpeg(src.clone(), 480)
            .await
            .expect("a poster frame");
        let poster = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((poster.width(), poster.height()), (480, 268));
        // Not `transcode`, which only logs why it failed.
        for (clip, _) in CLIPS {
            let source = dir.join(format!("{clip}.mp4"));
            let result = dir.join(format!("{clip}-out.mp4"));
            transcode_blocking(&source, &result, preset).expect(clip);
        }
        std::fs::write(&restart, []).unwrap();
        run_again(dir);

        // Damage in the middle: the original must stay.
        let mut bytes = std::fs::read(&src).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 64].fill(0x55);
        let damaged = dir.join("damaged.mp4");
        std::fs::write(&damaged, bytes).unwrap();
        assert!(!transcode(damaged, refused.clone(), preset).await);

        openh264::remove().await.unwrap();
        assert_eq!(
            transcode_availability(),
            TranscodeAvailability::NeedsCodecDownload
        );
        assert!(!transcode(src, refused.clone(), preset).await);
        assert!(!refused.exists());
    }
}

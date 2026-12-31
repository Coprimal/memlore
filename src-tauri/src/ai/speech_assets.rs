//! Download manager for the language packs of the speech recognizer.
//!
//! Files live unpacked in `{root}/{catalog revision}/`. A file counts only under
//! its final name and with its exact unpacked size, so "ready" is always read
//! from disk; memory holds only what runs now and the last error of a pack.
//! Errors are stable short codes: no paths, no upstream messages.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use flate2::read::GzDecoder;
use tokio_util::sync::CancellationToken;

use super::on_device::download::DownloadState;
use super::on_device::fetch::{download_verified_with_bytes, part_path, DownloadError};
use super::speech::catalog::{catalog, SpeechAsset, SpeechPack};

type Code = &'static str;

const PACK_UNKNOWN: Code = "speech_pack_unknown";
const PACK_DOWNLOADING: Code = "speech_pack_downloading";
const PACK_NOT_READY: Code = "speech_pack_not_ready";
const PACK_IN_USE: Code = "speech_pack_in_use";
const UNPACK: Code = "speech_unpack";
const STORAGE: Code = "speech_storage";

/// By pack id.
#[derive(Default)]
struct Registry {
    last_job: u64,
    jobs: HashMap<&'static str, Job>,
    errors: HashMap<&'static str, Code>,
    /// One entry per use.
    leases: Vec<&'static str>,
}

struct Job {
    number: u64,
    progress: u8,
    cancel: CancellationToken,
}

type SharedRegistry = Arc<Mutex<Registry>>;

fn lock(registry: &SharedRegistry) -> MutexGuard<'_, Registry> {
    registry.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registered download, for [`SpeechAssetManager::run`]. Dropping it without
/// running it ends the download.
pub struct DownloadJob {
    pack: &'static SpeechPack,
    number: u64,
    cancel: CancellationToken,
    registry: SharedRegistry,
}

impl DownloadJob {
    /// The job's own entry: `None` once it was cancelled, even when a newer job
    /// of the same pack is registered.
    fn entry<'a>(&self, registry: &'a mut Registry) -> Option<&'a mut Job> {
        let job = registry.jobs.get_mut(self.pack.id.as_str())?;
        (job.number == self.number).then_some(job)
    }

    /// Whether the percentage is new and still of interest.
    fn set_progress(&self, percent: u8) -> bool {
        let mut registry = lock(&self.registry);
        self.entry(&mut registry)
            .is_some_and(|job| std::mem::replace(&mut job.progress, percent) != percent)
    }

    /// Ends the job with an error, or with "cancelled" when it no longer counts.
    fn fail(&self, code: Code) -> Code {
        let mut registry = lock(&self.registry);
        if self.entry(&mut registry).is_none() {
            return DownloadError::Cancelled.code();
        }
        registry.jobs.remove(self.pack.id.as_str());
        registry.errors.insert(&self.pack.id, code);
        log::warn!("speech pack download failed: {code}");
        code
    }
}

impl Drop for DownloadJob {
    fn drop(&mut self) {
        let mut registry = lock(&self.registry);
        if self.entry(&mut registry).is_some() {
            registry.jobs.remove(self.pack.id.as_str());
        }
    }
}

/// The files of a ready pack. The pack cannot be deleted while this lives.
pub struct PackLease {
    pub pack: PathBuf,
    pub voice_activity: PathBuf,
    pub paragraphs: PathBuf,
    id: &'static str,
    registry: SharedRegistry,
}

impl Drop for PackLease {
    fn drop(&mut self) {
        let mut registry = lock(&self.registry);
        if let Some(at) = registry.leases.iter().position(|id| *id == self.id) {
            registry.leases.swap_remove(at);
        }
    }
}

pub struct SpeechAssetManager {
    root: PathBuf,
    registry: SharedRegistry,
    /// Held by the one download that runs: packs share files, and two downloads
    /// would write the same `.part`.
    turn: tokio::sync::Mutex<()>,
}

impl SpeechAssetManager {
    /// `root` is `{app_data}/speech`.
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            registry: SharedRegistry::default(),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    pub fn state(&self, pack_id: &str) -> DownloadState {
        let registry = lock(&self.registry);
        if let Some(job) = registry.jobs.get(pack_id) {
            let progress = job.progress;
            return DownloadState::Downloading { progress };
        }
        if self.is_ready(pack_id) {
            return DownloadState::Ready;
        }
        match registry.errors.get(pack_id) {
            Some(code) => DownloadState::Error {
                code: code.to_string(),
            },
            None => DownloadState::NotDownloaded,
        }
    }

    pub fn is_ready(&self, pack_id: &str) -> bool {
        catalog()
            .pack(pack_id)
            .is_some_and(|pack| self.missing(pack).is_empty())
    }

    /// Bytes to download before the pack is ready, shared files included.
    pub fn bytes_to_download(&self, pack_id: &str) -> u64 {
        catalog().pack(pack_id).map_or(0, |pack| {
            self.missing(pack).iter().map(|asset| asset.size).sum()
        })
    }

    /// Registers a download, so that it shows and can be cancelled before
    /// [`Self::run`] gets to work.
    pub fn begin(&self, pack_id: &str) -> Result<DownloadJob, Code> {
        let pack = catalog().pack(pack_id).ok_or(PACK_UNKNOWN)?;
        let mut registry = lock(&self.registry);
        if registry.jobs.contains_key(pack_id) {
            return Err(PACK_DOWNLOADING);
        }
        registry.errors.remove(pack_id);
        registry.last_job += 1;
        let number = registry.last_job;
        let cancel = CancellationToken::new();
        let job = Job {
            number,
            progress: 0,
            cancel: cancel.clone(),
        };
        registry.jobs.insert(&pack.id, job);
        Ok(DownloadJob {
            pack,
            number,
            cancel,
            registry: Arc::clone(&self.registry),
        })
    }

    /// Downloads what the pack still misses, after any download that runs now.
    /// `on_progress` gets whole percents of all missing bytes, never for a
    /// cancelled job. When this returns, [`Self::state`] shows the result.
    pub async fn run(
        &self,
        job: DownloadJob,
        client: &reqwest::Client,
        on_progress: impl Fn(u8) + Send + Sync,
    ) -> Result<(), Code> {
        self.install_missing(&job, client, &on_progress)
            .await
            .map_err(|code| job.fail(code))
    }

    /// No-op when the pack is not downloading.
    pub fn cancel(&self, pack_id: &str) {
        // Held while cancelling: `install` checks the token and renames under the
        // same lock, so no file of this job appears once this returns.
        let mut registry = lock(&self.registry);
        if let Some(job) = registry.jobs.remove(pack_id) {
            job.cancel.cancel();
        }
    }

    /// Keeps a ready pack on disk while it is used.
    pub fn acquire(&self, pack_id: &str) -> Result<PackLease, Code> {
        let pack = catalog().pack(pack_id).ok_or(PACK_UNKNOWN)?;
        let mut registry = lock(&self.registry);
        if !self.is_ready(pack_id) {
            return Err(PACK_NOT_READY);
        }
        registry.leases.push(&pack.id);
        Ok(PackLease {
            pack: self.path(&pack.asset),
            voice_activity: self.path(&catalog().voice_activity),
            paragraphs: self.path(&catalog().paragraphs),
            id: &pack.id,
            registry: Arc::clone(&self.registry),
        })
    }

    /// Deletes a pack, and the shared files with the last one.
    pub fn delete(&self, pack_id: &str) -> Result<(), Code> {
        let catalog = catalog();
        let pack = catalog.pack(pack_id).ok_or(PACK_UNKNOWN)?;
        // Held to the end, so that nothing is acquired or begun meanwhile.
        let mut registry = lock(&self.registry);
        if registry.leases.contains(&pack_id) {
            return Err(PACK_IN_USE);
        }
        if registry.jobs.contains_key(pack_id) {
            return Err(PACK_DOWNLOADING);
        }
        match fs::remove_file(self.path(&pack.asset)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(STORAGE),
            _ => {}
        }
        registry.errors.remove(pack_id);
        if registry.jobs.is_empty() && !catalog.packs.iter().any(|p| self.has(&p.asset)) {
            for asset in [&catalog.voice_activity, &catalog.paragraphs] {
                let _ = fs::remove_file(self.path(asset));
            }
        }
        Ok(())
    }

    /// Removes what killed downloads and older versions left behind. Blocking.
    pub fn clean_up_at_start(&self) {
        // Held to the end, so that no download starts meanwhile.
        let registry = lock(&self.registry);
        if !registry.jobs.is_empty() || !is_real_dir(&self.root) {
            return;
        }
        // Changing the pinned revision makes users download their packs again.
        for path in entries(&self.root).filter(|path| is_real_dir(path)) {
            if path == self.dir() {
                for file in entries(&path) {
                    let extension = file.extension().and_then(|e| e.to_str());
                    if matches!(extension, Some("part" | "gz" | "tmp")) {
                        let _ = fs::remove_file(file);
                    }
                }
            } else if let Err(e) = fs::remove_dir_all(&path) {
                log::warn!("speech: old revision not removed: {:?}", e.kind());
            }
        }
    }

    fn dir(&self) -> PathBuf {
        self.root.join(&catalog().revision)
    }

    fn path(&self, asset: &SpeechAsset) -> PathBuf {
        self.dir().join(asset.unpacked_name())
    }

    /// The size check catches a file that a power cut truncated.
    fn has(&self, asset: &SpeechAsset) -> bool {
        fs::metadata(self.path(asset)).is_ok_and(|m| m.is_file() && m.len() == asset.unpacked_size)
    }

    /// Shared files first.
    fn missing(&self, pack: &'static SpeechPack) -> Vec<&'static SpeechAsset> {
        let catalog = catalog();
        [&catalog.voice_activity, &catalog.paragraphs, &pack.asset]
            .into_iter()
            .filter(|asset| !self.has(asset))
            .collect()
    }

    async fn install_missing(
        &self,
        job: &DownloadJob,
        client: &reqwest::Client,
        on_progress: &(impl Fn(u8) + Send + Sync),
    ) -> Result<(), Code> {
        let _turn = tokio::select! {
            biased;
            _ = job.cancel.cancelled() => return Err(DownloadError::Cancelled.code()),
            turn = self.turn.lock() => turn,
        };
        // Only now: the download before this one may have brought the shared files.
        let missing = self.missing(job.pack);
        let total: u64 = missing.iter().map(|asset| asset.size).sum();
        let mut done = 0;
        for asset in missing {
            let on_bytes = |bytes: u64| {
                let percent = ((done + bytes) * 100 / total).min(100) as u8;
                if job.set_progress(percent) {
                    on_progress(percent);
                }
            };
            self.install(client, &asset.url(), asset, &job.cancel, &on_bytes)
                .await?;
            done += asset.size;
        }
        Ok(())
    }

    /// Downloads, checks and unpacks one file. Only a broken connection leaves
    /// something behind: the `.part`, for the next attempt to resume.
    async fn install(
        &self,
        client: &reqwest::Client,
        url: &str,
        asset: &SpeechAsset,
        cancel: &CancellationToken,
        on_bytes: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<(), Code> {
        let dest = self.path(asset);
        let gz = with_suffix(&dest, ".gz");
        let tmp = with_suffix(&dest, ".tmp");
        let result = async {
            download_verified_with_bytes(
                client,
                url,
                &gz,
                &asset.sha256,
                asset.size,
                &|_| {},
                &|bytes, _| on_bytes(bytes),
                cancel,
            )
            .await
            .map_err(|e| {
                // A `.part` that the server refuses to resume (HTTP 416) would
                // fail every later attempt too.
                if !matches!(e, DownloadError::Io(_)) {
                    let _ = fs::remove_file(part_path(&gz));
                }
                e.code()
            })?;

            let (from, to, size) = (gz.clone(), tmp.clone(), asset.unpacked_size);
            tokio::task::spawn_blocking(move || unpack(&from, &to, size))
                .await
                .unwrap_or(Err(UNPACK))?;

            let _registry = lock(&self.registry);
            if cancel.is_cancelled() {
                return Err(DownloadError::Cancelled.code());
            }
            fs::rename(&tmp, &dest).map_err(|_| STORAGE)
        }
        .await;
        let _ = fs::remove_file(&gz);
        let _ = fs::remove_file(&tmp);
        result
    }
}

/// Unpacks to exactly `size` bytes and never writes more than that.
fn unpack(gz: &Path, dest: &Path, size: u64) -> Result<(), Code> {
    let gz = File::open(gz).map_err(|_| STORAGE)?;
    let mut out = File::create(dest).map_err(|_| STORAGE)?;
    let mut unpacked = GzDecoder::new(BufReader::new(gz));
    let mut buf = vec![0; 64 * 1024];
    let mut left = size;
    loop {
        let n = unpacked.read(&mut buf).map_err(|_| UNPACK)?;
        if n == 0 {
            break;
        }
        left = left.checked_sub(n as u64).ok_or(UNPACK)?;
        out.write_all(&buf[..n]).map_err(|_| STORAGE)?;
    }
    if left > 0 {
        return Err(UNPACK);
    }
    out.sync_all().map_err(|_| STORAGE)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// A directory, not a symlink to one.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|entry| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

    const PACK: &str = "vi";

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(bytes).unwrap();
        gz.finish().unwrap()
    }

    fn asset(gz: &[u8], unpacked_size: usize) -> SpeechAsset {
        SpeechAsset {
            file: "models/test.tzf.gz".into(),
            size: gz.len() as u64,
            sha256: hex::encode(Sha256::digest(gz)),
            unpacked_size: unpacked_size as u64,
        }
    }

    /// Installs `asset` from a local server that sends `body`.
    async fn install(
        manager: &SpeechAssetManager,
        body: &[u8],
        asset: &SpeechAsset,
    ) -> Result<(), Code> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        let cancel = CancellationToken::new();
        manager
            .install(&client, &server.uri(), asset, &cancel, &|_| {})
            .await
    }

    fn manager() -> (tempfile::TempDir, SpeechAssetManager) {
        let tmp = tempfile::tempdir().unwrap();
        let manager = SpeechAssetManager::new(tmp.path().join("speech"));
        (tmp, manager)
    }

    fn files(manager: &SpeechAssetManager) -> Vec<PathBuf> {
        entries(&manager.dir()).collect()
    }

    #[tokio::test]
    async fn a_wrong_hash_leaves_nothing() {
        let (_tmp, manager) = manager();
        let gz = gzip(b"model");
        let mut asset = asset(&gz, 5);
        asset.sha256 = "0".repeat(64);

        let result = install(&manager, &gz, &asset).await;

        assert_eq!(result, Err("download_sha256_mismatch"));
        assert!(!manager.has(&asset));
        assert_eq!(files(&manager), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn a_wrong_unpacked_size_leaves_nothing_and_stays_under_the_limit() {
        // Larger than one read, so that the limit is hit after some writes.
        const LEN: usize = 300_000;
        let gz = gzip(&vec![7; LEN]);
        for limit in [LEN - 1, LEN + 1, 100_000] {
            let (tmp, manager) = manager();
            let asset = asset(&gz, limit);

            assert_eq!(install(&manager, &gz, &asset).await, Err(UNPACK));
            assert!(!manager.has(&asset));
            assert_eq!(files(&manager), Vec::<PathBuf>::new());

            let (from, to) = (tmp.path().join("a.gz"), tmp.path().join("a"));
            fs::write(&from, &gz).unwrap();
            assert_eq!(unpack(&from, &to, limit as u64), Err(UNPACK));
            assert!(fs::metadata(&to).unwrap().len() <= limit as u64);
        }
    }

    #[tokio::test]
    async fn a_good_file_becomes_ready() {
        let (_tmp, manager) = manager();
        let model: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let gz = gzip(&model);
        let asset = asset(&gz, model.len());

        assert_eq!(install(&manager, &gz, &asset).await, Ok(()));

        assert!(manager.has(&asset));
        assert_eq!(files(&manager), [manager.path(&asset)]);
        assert_eq!(fs::read(manager.path(&asset)).unwrap(), model);
    }

    #[test]
    fn a_pack_in_use_is_not_deleted() {
        let (_tmp, manager) = manager();
        fs::create_dir_all(manager.dir()).unwrap();
        for asset in manager.missing(catalog().pack(PACK).unwrap()) {
            let file = File::create(manager.path(asset)).unwrap();
            file.set_len(asset.unpacked_size).unwrap();
        }

        let lease = manager.acquire(PACK).unwrap();
        assert_eq!(manager.delete(PACK), Err(PACK_IN_USE));
        assert!(manager.is_ready(PACK) && lease.pack.is_file());

        drop(lease);
        assert_eq!(manager.delete(PACK), Ok(()));
        // It was the last pack, so the shared files are gone too.
        assert_eq!(files(&manager), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn a_cancelled_job_does_not_touch_the_next_one() {
        let (_tmp, manager) = manager();
        let old = manager.begin(PACK).unwrap();
        manager.cancel(PACK);
        assert_eq!(manager.state(PACK), DownloadState::NotDownloaded);
        let _new = manager.begin(PACK).unwrap();

        // Late reports of the old job, then its end.
        assert!(!old.set_progress(50));
        assert_eq!(old.fail(STORAGE), "download_cancelled");
        let result = manager.run(old, &reqwest::Client::new(), |_| {}).await;

        assert_eq!(result, Err("download_cancelled"));
        let waiting = DownloadState::Downloading { progress: 0 };
        assert_eq!(manager.state(PACK), waiting);
        assert_eq!(manager.begin(PACK).err(), Some(PACK_DOWNLOADING));
    }

    #[test]
    fn the_clean_up_at_start_removes_only_leftovers() {
        let (tmp, manager) = manager();
        let pack = manager.path(&catalog().pack(PACK).unwrap().asset);
        let old = manager.root.join("old-revision");
        let outside = tmp.path().join("other");
        for dir in [&manager.dir(), &old, &outside] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("model.tzf.part"), b"x").unwrap();
        }
        fs::write(&pack, b"x").unwrap();
        fs::write(with_suffix(&pack, ".gz"), b"x").unwrap();
        fs::write(with_suffix(&pack, ".tmp"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, manager.root.join("link")).unwrap();

        manager.clean_up_at_start();

        assert_eq!(files(&manager), [pack]);
        assert!(!old.exists());
        assert!(outside.join("model.tzf.part").is_file());
    }
}

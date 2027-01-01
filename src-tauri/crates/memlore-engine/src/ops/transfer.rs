//! What a transfer (an import or an export) shares: how it reports and
//! is stopped, how it gets at the vault, the limits an archive from outside is
//! held to, and the readers that enforce them.
//!
//! An archive says itself how large its members are. That is checked before one
//! is read, and [`Capped`] then holds the member to it, so a small file cannot
//! unfold into more than it admits.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;
use zip::read::ZipFile;
use zip::result::ZipError;
use zip::ZipArchive;

use crate::ops::export::TransferProgress;
use crate::AppState;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Disk space that a transfer leaves free.
const DISK_RESERVE: u64 = GIB;

/// A step also ends after this many bytes of text: it is in memory as a whole.
pub(crate) const MAX_STEP_BYTES: usize = 16 * MIB as usize;

/// The error of a transfer that its user stopped.
pub const TRANSFER_CANCELLED: &str = "TRANSFER_CANCELLED";

/// How a running transfer is watched and stopped.
#[derive(Clone, Copy, Default)]
pub struct TransferControl<'a> {
    /// Tests pass `None`.
    pub progress: Option<&'a dyn TransferProgress>,
    /// Set to stop the transfer, and never reset. It belongs to this one, but the
    /// desktop's export gets the flag that is set once the app quits (on Windows
    /// it is reset when the installer of an update does not start).
    pub cancel: Option<&'a AtomicBool>,
    /// Stops the transfer too, with the error it answers. It may take a lock of
    /// the vault, so it is for an export only: an import looks at its control
    /// also while it holds the vault.
    pub refuse: Option<&'a dyn Fn() -> Result<(), String>>,
}

impl<'a> TransferControl<'a> {
    /// [`TRANSFER_CANCELLED`] once the transfer was stopped, or what `refuse`
    /// says.
    pub fn check(&self) -> Result<(), String> {
        self.check_cancel()?;
        self.refuse.map_or(Ok(()), |refuse| refuse())
    }

    /// The part of [`Self::check`] that can be asked while the vault is held.
    pub(crate) fn check_cancel(&self) -> Result<(), String> {
        match self.cancel {
            Some(cancel) if cancel.load(Ordering::Relaxed) => Err(TRANSFER_CANCELLED.to_string()),
            _ => Ok(()),
        }
    }

    pub(crate) fn report(&self, percent: u8, phase: &'static str) {
        if let Some(progress) = self.progress {
            progress.report(percent, phase);
        }
    }

    /// `inner`, which fails to read and write once the transfer was stopped: one
    /// file can take minutes.
    pub(crate) fn stoppable<R>(self, inner: R) -> Stoppable<'a, R> {
        Stoppable {
            inner,
            control: self,
        }
    }
}

pub(crate) struct Stoppable<'a, R> {
    inner: R,
    control: TransferControl<'a>,
}

impl<R: Read> Read for Stoppable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.control.check().map_err(std::io::Error::other)?;
        self.inner.read(buf)
    }
}

impl<W: Write> Write for Stoppable<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.control.check().map_err(std::io::Error::other)?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<S: Seek> Seek for Stoppable<'_, S> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

impl<R> Stoppable<'_, R> {
    pub(crate) fn into_inner(self) -> R {
        self.inner
    }
}

/// The vault, for a transfer that does not hold it from start to end.
///
/// `with_conn` runs `f` once, or fails without running it. When `f` ran, its
/// answer is that of the call. Calls do not nest.
pub trait VaultAccess {
    fn with_conn(&self, f: &mut dyn FnMut(&Connection) -> Result<(), String>)
        -> Result<(), String>;
}

/// The vault of the desktop's import, whose command holds the key for the whole
/// job and which makes one call for all that it writes in its transaction. The
/// desktop's export asks for the key at each call instead: `ops::export`.
impl VaultAccess for AppState {
    fn with_conn(
        &self,
        f: &mut dyn FnMut(&Connection) -> Result<(), String>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        f(&conn)
    }
}

/// [`VaultAccess::with_conn`] for an `f` that returns something.
pub(crate) fn with_vault<T>(
    vault: &dyn VaultAccess,
    f: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let mut f = Some(f);
    let mut answer = None;
    vault.with_conn(&mut |conn| {
        let f = f.take().ok_or("the vault was asked twice")?;
        answer = Some(f(conn)?);
        Ok(())
    })?;
    answer.ok_or_else(|| "the vault did not answer".to_string())
}

/// No export that a released version could write is over one of these.
#[derive(Debug, Clone, Copy)]
pub struct TransferLimits {
    /// Members of a zip.
    pub members: usize,
    /// Entries in `entries.jsonl`.
    pub entries: usize,
    /// Bytes of `manifest.json`.
    pub manifest: u64,
    /// Bytes of a JSON member that is parsed as a whole, of one line of
    /// `entries.jsonl` and of one text file.
    pub text: u64,
    /// Bytes of any other member: an attachment, `entries.jsonl`, the snapshot.
    /// The zip writer cannot make a larger one.
    pub member: u64,
    /// Up to this many bytes a photo is read into memory and compressed. A
    /// larger one is stored as it is.
    pub photo_in_memory: u64,
    /// Bytes that the attachments of a transfer may add to the disk. `None` when
    /// the free space is not known: then they are not counted.
    pub room: Option<u64>,
}

impl TransferLimits {
    pub fn desktop() -> Self {
        Self {
            members: 200_000,
            entries: 200_000,
            manifest: MIB,
            text: 64 * MIB,
            member: 4 * GIB,
            photo_in_memory: 512 * MIB,
            room: None,
        }
    }

    pub fn phone() -> Self {
        Self {
            photo_in_memory: 64 * MIB,
            ..Self::desktop()
        }
    }

    /// With the room there is on the disk of `dir`. Not known on Windows.
    pub fn with_free_space_of(self, dir: &Path) -> Self {
        let free = crate::sync::recovery::free_disk_bytes(dir).ok();
        Self {
            room: free.map(|bytes| bytes.saturating_sub(DISK_RESERVE)),
            ..self
        }
    }
}

/// Refuses attachments that `needed` more bytes on the disk when it has no room
/// for them. Asked before the first one is written.
pub(crate) fn check_room(limits: &TransferLimits, needed: u64) -> Result<(), String> {
    match limits.room {
        Some(room) if needed > room => Err(format!(
            "Not enough free disk space: the attachments need {}, and only {} can be used",
            megabytes(needed),
            megabytes(room)
        )),
        _ => Ok(()),
    }
}

/// Reads `inner` up to `left` bytes. One byte more is an error, not an end: a
/// file cut off there would pass for a whole one.
pub(crate) struct Capped<R> {
    inner: R,
    left: u64,
    over: &'static str,
}

impl<R: Read> Capped<R> {
    /// `over` is the text of that error.
    pub(crate) fn new(inner: R, cap: u64, over: &'static str) -> Self {
        Self {
            inner,
            left: cap,
            over,
        }
    }

    /// How many bytes it still gives at most.
    pub(crate) fn left(&self) -> u64 {
        self.left
    }
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            return match self.inner.read(&mut [0])? {
                0 => Ok(0),
                _ => Err(std::io::Error::other(self.over)),
            };
        }
        let len = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        let n = self.inner.read(&mut buf[..len])?;
        self.left -= n as u64;
        Ok(n)
    }
}

/// The zip at `src`, unless it holds too many members.
pub(crate) fn open_archive(src: &str, limits: &TransferLimits) -> Result<ZipArchive<File>, String> {
    let file = File::open(src).map_err(|e| format!("Failed to open import file: {e}"))?;
    let archive = ZipArchive::new(file).map_err(|e| format!("Invalid zip: {e}"))?;
    if archive.len() > limits.members {
        return Err(format!(
            "The archive holds more than {} files",
            limits.members
        ));
    }
    Ok(archive)
}

/// The member `name`, which gives no byte more than it declares, or `None` when
/// there is none. An error when it declares more than `cap`.
pub(crate) fn open_member<'a>(
    archive: &'a mut ZipArchive<File>,
    name: &str,
    cap: u64,
) -> Result<Option<Capped<ZipFile<'a>>>, String> {
    open_member_as(archive, name, name, cap)
}

/// [`open_member`] for a member whose name is the user's: an error calls it
/// `shown`.
pub(crate) fn open_member_as<'a>(
    archive: &'a mut ZipArchive<File>,
    name: &str,
    shown: &str,
    cap: u64,
) -> Result<Option<Capped<ZipFile<'a>>>, String> {
    let member = match archive.by_name(name) {
        Ok(member) => member,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(format!("Failed to open {shown}: {e}")),
    };
    let size = member.size();
    if size > cap {
        return Err(format!("{shown} is larger than {}", megabytes(cap)));
    }
    Ok(Some(Capped::new(
        member,
        size,
        "it holds more than it declares",
    )))
}

/// The bytes that `name` declares: 0 when the archive has no such member, or one
/// over `cap`, which [`open_member`] refuses.
pub(crate) fn member_size(archive: &mut ZipArchive<File>, name: &str, cap: u64) -> u64 {
    archive
        .index_for_name(name)
        .and_then(|index| Some(archive.by_index_raw(index).ok()?.size()))
        .filter(|size| *size <= cap)
        .unwrap_or(0)
}

/// The text of the member `name`, or `None` when there is none. An error calls
/// it `shown`.
pub(crate) fn read_text_member(
    archive: &mut ZipArchive<File>,
    name: &str,
    shown: &str,
    cap: u64,
) -> Result<Option<String>, String> {
    let Some(mut member) = open_member_as(archive, name, shown, cap)? else {
        return Ok(None);
    };
    let mut text = String::new();
    member
        .read_to_string(&mut text)
        .map_err(|e| format!("Failed to read {shown}: {e}"))?;
    Ok(Some(text))
}

/// `1 MB` and up, rounded up.
pub(crate) fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(MIB))
}

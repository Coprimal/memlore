//! Moves attachments out of the system temp folder.
//!
//! Up to v0.3.0 every import stored its attachments in
//! `<temp>/memlore-import-media` for good and left the media rows pointing
//! there. The OS empties that folder, so in a vault without sync those files
//! are the only copy and disappear. After each unlock this pass copies them
//! into the media folder, repoints the rows, and only then deletes the
//! originals.
//!
//! It starts from the media rows and never lists the temp folder, which other
//! vaults (the dev identity) share. `storage_path` and `thumbnail_path` are
//! local to this device, so nothing is marked for sync and `upload_status`
//! stays as it is.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;

use crate::commands::import::{live_media_files, open_source_nofollow};
use crate::db;
use crate::{AppState, EncryptionKeyState};

/// Two unlocks in a row must not copy the same file at the same time. The
/// second one waits, so its compression sweep also sees the new paths.
static RESCUE_GATE: Mutex<()> = Mutex::new(());

const OLD_IMPORT_DIR_NAME: &str = "memlore-import-media";

/// The folder that imports wrote into up to v0.3.0.
///
/// TODO(later): files in it that no row points at stay there until the OS
/// removes them (docs/LATER.md, "Imported media was stored in the system's temp
/// folder").
pub(crate) fn old_import_dir() -> PathBuf {
    std::env::temp_dir().join(OLD_IMPORT_DIR_NAME)
}

/// Whether only this user can have put files into `dir`. On Linux the temp
/// folder is shared: another account can create our folder first, or as a link,
/// and would then choose what the rescue copies into the vault or deletes.
fn is_ours_alone(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` takes no arguments and cannot fail.
        let user = unsafe { libc::geteuid() };
        if meta.uid() != user || meta.mode() & 0o002 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

/// Copy every attachment that still sits in the temp folder into `media_dir`
/// and repoint its row. Returns the files that are no longer needed, for
/// [`delete_rescued_sources`]. Best-effort: a file that fails keeps its row and
/// its source, and the next unlock tries again. Blocking, so off the UI path.
pub(crate) fn rescue_after_unlock(
    state: &AppState,
    key_state: &EncryptionKeyState,
    media_dir: &Path,
) -> Vec<PathBuf> {
    let _gate = RESCUE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    // While locked, `AppState` may hold the empty placeholder database.
    let is_unlocked = || key_state.is_initialized().unwrap_or(false);
    rescue(state, &old_import_dir(), media_dir, is_unlocked, copy_file)
}

fn copy_file(from: &mut File, to: &Path) -> io::Result<u64> {
    io::copy(from, &mut File::create(to)?)
}

/// Delete the sources of a finished rescue, unless a row points at one again.
///
/// Waits for a running sync first: it may have read the old paths before the
/// rows changed, and a missing file would mark the upload as failed. Blocking.
///
/// `identifier` is the app's own and `is_vault` is
/// `import::is_vault_on_disk`; tests pass others.
pub(crate) fn delete_rescued_sources(
    state: &AppState,
    sources: &[PathBuf],
    identifier: &str,
    is_vault: impl Fn(&Connection) -> bool,
) {
    // The dev build shares the temp folder with the real app, and both can
    // point at the same file (same archive imported in both), so it only copies.
    if identifier != crate::app_identity::PROD_IDENTIFIER || sources.is_empty() {
        return;
    }
    while crate::commands::sync::is_sync_in_progress() {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    // Held to the end, so that no row can start to need a file in between.
    let Ok(conn) = state.lock() else { return };
    if !is_vault(&conn) {
        return;
    }
    let live = match live_media_files(&conn) {
        Ok(live) => live,
        Err(e) => {
            log::warn!("import rescue: kept the temp copies, media check failed: {e}");
            return;
        }
    };
    for source in sources {
        if live.contains(source) {
            continue;
        }
        if !source.parent().is_some_and(is_ours_alone) {
            log::warn!("import rescue: kept the temp copies, their folder is not ours alone");
            return;
        }
        match std::fs::remove_file(source) {
            // Two rows can have shared it.
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                log::warn!("import rescue: could not delete a temp copy: {}", e.kind());
            }
            _ => {}
        }
    }
}

/// The two columns of a media row that name a local file.
#[derive(Debug, Clone, Copy)]
enum MediaFile {
    Original,
    Thumbnail,
}

impl MediaFile {
    fn path(self, media: &db::Media) -> Option<&Path> {
        match self {
            Self::Original => Some(Path::new(&media.storage_path)),
            Self::Thumbnail => media.thumbnail_path.as_deref().map(Path::new),
        }
    }

    fn set_path(self, conn: &Connection, id: &str, path: &Path) -> rusqlite::Result<()> {
        let path = path.to_string_lossy();
        match self {
            Self::Original => db::update_media_storage_path(conn, id, &path),
            Self::Thumbnail => db::update_media_thumbnail_path(conn, id, Some(&path)),
        }
    }
}

/// The files in `temp_dir` that rows point at.
fn files_to_rescue(
    conn: &Connection,
    temp_dir: &Path,
) -> rusqlite::Result<Vec<(String, MediaFile, PathBuf)>> {
    let mut found = Vec::new();
    let mut elsewhere = 0usize;
    for row in db::list_media_local_paths(conn)? {
        let Some(media) = db::get_media(conn, &row.id)? else {
            continue;
        };
        let mut is_elsewhere = false;
        for file in [MediaFile::Original, MediaFile::Thumbnail] {
            let Some(path) = file.path(&media) else {
                continue;
            };
            match path.parent() {
                Some(dir) if dir == temp_dir => {
                    found.push((row.id.clone(), file, path.to_path_buf()));
                }
                Some(dir) if dir.ends_with(OLD_IMPORT_DIR_NAME) => is_elsewhere = true,
                _ => {}
            }
        }
        elsewhere += usize::from(is_elsewhere);
    }
    if elsewhere > 0 {
        log::warn!(
            "import rescue: {elsewhere} attachment(s) point into the import folder of \
             another temp folder and were skipped"
        );
    }
    Ok(found)
}

/// `copy` is a parameter so a test can make it fail.
fn rescue(
    state: &AppState,
    temp_dir: &Path,
    media_dir: &Path,
    is_unlocked: impl Fn() -> bool,
    copy: impl Fn(&mut File, &Path) -> io::Result<u64>,
) -> Vec<PathBuf> {
    let mut sources = Vec::new();
    let found = match state
        .lock()
        .and_then(|conn| files_to_rescue(&conn, temp_dir).map_err(|e| e.to_string()))
    {
        Ok(found) => found,
        Err(e) => {
            log::warn!("import rescue: could not list the media rows: {e}");
            return sources;
        }
    };
    if found.is_empty() {
        return sources;
    }
    if !is_ours_alone(temp_dir) {
        log::warn!(
            "import rescue: skipped {} file(s), the temp import folder is gone or not ours alone",
            found.len()
        );
        return sources;
    }
    // Once, not per file: a cloud restore that swaps the media folder must not
    // find it created again in between. If this fails, the copies fail too.
    let _ = std::fs::create_dir_all(media_dir);
    let mut failed = 0usize;
    for (id, file, source) in found {
        if !is_unlocked() {
            break;
        }
        // The DB lock is never held across a copy.
        match move_into_media_dir(state, &id, file, &source, media_dir, &copy) {
            Ok(true) => sources.push(source),
            Ok(false) => {}
            // `kind()` only: the message of an I/O error may name the file.
            Err(e) => {
                failed += 1;
                log::warn!("import rescue: {file:?} of media {id}: {}", e.kind());
            }
        }
    }
    if !sources.is_empty() || failed > 0 {
        log::info!(
            "import rescue: {} file(s) moved out of the temp folder, {failed} failed",
            sources.len()
        );
    }
    sources
}

/// Copy `source` into `media_dir` and point the row at the copy. `Ok(false)`:
/// nothing to do, because `source` is already gone (the row stays: the cloud or
/// another device may have the file) or the row changed during the copy. On an
/// error the row and `source` are as before.
fn move_into_media_dir(
    state: &AppState,
    id: &str,
    file: MediaFile,
    source: &Path,
    media_dir: &Path,
    copy: impl Fn(&mut File, &Path) -> io::Result<u64>,
) -> io::Result<bool> {
    // Checked before the open, which would block on a pipe.
    match std::fs::symlink_metadata(source) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            log::warn!("import rescue: {file:?} of media {id} is already gone");
            return Ok(false);
        }
        Err(e) => return Err(e),
    }
    // And again on the open file, which is what gets copied.
    let mut original = open_source_nofollow(source).map_err(|e| io::Error::other(e.to_string()))?;
    if !original.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let mut part = media_dir.join(name).into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);

    let moved = copy(&mut original, &part)
        // Opened for writing: Windows cannot flush a read-only handle.
        .and_then(|_| std::fs::OpenOptions::new().write(true).open(&part))
        .and_then(|copied| copied.sync_all())
        .and_then(|()| repoint(state, id, file, source, &part, &media_dir.join(name)));
    if !matches!(moved, Ok(true)) {
        let _ = std::fs::remove_file(&part);
    }
    moved
}

/// Give the finished copy its final name and repoint the row, under one DB
/// lock: an import or a delete in between would otherwise be overwritten.
fn repoint(
    state: &AppState,
    id: &str,
    file: MediaFile,
    source: &Path,
    part: &Path,
    dest: &Path,
) -> io::Result<bool> {
    let conn = state.lock().map_err(io::Error::other)?;
    let media = db::get_media(&conn, id).map_err(io::Error::other)?;
    if media.as_ref().and_then(|m| file.path(m)) != Some(source) {
        return Ok(false);
    }
    // Never replace a file that is already there, and bring in no hidden one:
    // the app trusts its own (the Apple import manifest).
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let dest = if name.starts_with('.') || dest.symlink_metadata().is_ok() {
        dest.with_file_name(format!("{}-{name}", uuid::Uuid::new_v4()))
    } else {
        dest.to_path_buf()
    };
    std::fs::rename(part, &dest)?;
    if let Err(e) = file.set_path(&conn, id, &dest) {
        // Our own copy; the row still points at the source.
        let _ = std::fs::remove_file(&dest);
        return Err(io::Error::other(e));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_identity::PROD_IDENTIFIER;
    use crate::commands::import::is_vault_on_disk;
    use tempfile::TempDir;

    /// A vault as v0.3.0 left it: media rows that point into the temp folder.
    struct OldVault {
        state: AppState,
        entry_id: String,
        temp: TempDir,
        temp_path: PathBuf,
        media: TempDir,
    }

    impl OldVault {
        fn new() -> Self {
            let conn = Connection::open_in_memory().unwrap();
            db::schema::migrate(&conn).unwrap();
            let journal_id = db::create_journal(&conn, "J", None).unwrap().id;
            let entry_id = db::create_entry(
                &conn,
                db::CreateEntryParams {
                    journal_id: &journal_id,
                    title: None,
                    content_text: None,
                    preview_text: None,
                    entry_date: 1_000_000,
                },
            )
            .unwrap()
            .id;
            let temp = TempDir::new().unwrap();
            Self {
                state: AppState::new(conn),
                entry_id,
                temp_path: temp.path().to_path_buf(),
                temp,
                media: TempDir::new().unwrap(),
            }
        }

        fn temp_file(&self, name: &str) -> PathBuf {
            self.temp_path.join(name)
        }

        /// A row in the shape the old import wrote. `bytes: None`: the OS has
        /// already deleted the file.
        fn add_imported(&self, id: &str, bytes: Option<&[u8]>) -> PathBuf {
            let path = self.temp_file(&format!("{id}.jpg"));
            if let Some(bytes) = bytes {
                std::fs::write(&path, bytes).unwrap();
            }
            db::insert_imported_media(
                &self.state.lock().unwrap(),
                id,
                &self.entry_id,
                "IMG_1.jpg",
                "image/jpeg",
                path.to_str().unwrap(),
                Some(5),
                "inline",
            )
            .unwrap();
            path
        }

        fn media_row(&self, id: &str) -> db::Media {
            db::get_media(&self.state.lock().unwrap(), id)
                .unwrap()
                .unwrap()
        }

        fn rescue(&self) -> Vec<PathBuf> {
            self.rescue_with(copy_file)
        }

        fn rescue_with(&self, copy: impl Fn(&mut File, &Path) -> io::Result<u64>) -> Vec<PathBuf> {
            rescue(
                &self.state,
                &self.temp_path,
                self.media.path(),
                || true,
                copy,
            )
        }

        fn delete(&self, sources: &[PathBuf]) {
            delete_rescued_sources(&self.state, sources, PROD_IDENTIFIER, |_| true);
        }
    }

    fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| {
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn moves_the_attachments_of_this_vault_and_nothing_else() {
        let vault = OldVault::new();
        let photo = vault.add_imported("photo", Some(b"photo bytes"));
        let uploaded = vault.add_imported("uploaded", Some(b"uploaded bytes"));
        let thumb = vault.temp_file("uploaded.thumb.jpg");
        std::fs::write(&thumb, b"thumb bytes").unwrap();
        vault.add_imported("purged", None);
        // The dev build and the real app share the temp folder.
        let foreign = vault.temp_file("other-vault.jpg");
        std::fs::write(&foreign, b"other vault").unwrap();
        let normal = {
            let conn = vault.state.lock().unwrap();
            db::update_media_thumbnail_path(&conn, "uploaded", thumb.to_str()).unwrap();
            db::mark_media_uploaded(&conn, "uploaded", "dev-a/media/uploaded", 1_000).unwrap();
            crate::commands::media::save_media_to_media_dir(
                &conn,
                vault.media.path(),
                &vault.entry_id,
                b"normal bytes",
                "mov",
                "inline",
            )
            .unwrap()
        };
        let ids = ["photo", "uploaded", "purged", normal.media_id.as_str()];
        let before = ids.map(|id| vault.media_row(id));
        let pending_entries = db::list_pending_entry_ids(&vault.state.lock().unwrap()).unwrap();

        let sources = vault.rescue();
        assert!(photo.exists(), "the source outlives the copy");
        vault.delete(&sources);

        for (id, bytes) in [
            ("photo", b"photo bytes" as &[u8]),
            ("uploaded", b"uploaded bytes"),
        ] {
            let path = PathBuf::from(vault.media_row(id).storage_path);
            assert_eq!(path.parent(), Some(vault.media.path()));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        let new_thumb = PathBuf::from(vault.media_row("uploaded").thumbnail_path.unwrap());
        assert_eq!(new_thumb.parent(), Some(vault.media.path()));
        assert_eq!(std::fs::read(new_thumb).unwrap(), b"thumb bytes");
        assert!(!photo.exists() && !uploaded.exists() && !thumb.exists());
        assert_eq!(
            files_in(vault.temp.path()),
            [("other-vault.jpg".to_string(), b"other vault".to_vec())]
        );

        // Only the two paths change, and nothing is queued for sync.
        for (id, mut old) in ids.into_iter().zip(before) {
            let new = vault.media_row(id);
            if id == "photo" || id == "uploaded" {
                old.storage_path = new.storage_path.clone();
                old.thumbnail_path = new.thumbnail_path.clone();
            }
            assert_eq!(format!("{old:?}"), format!("{new:?}"));
        }
        assert_eq!(
            db::list_pending_entry_ids(&vault.state.lock().unwrap()).unwrap(),
            pending_entries
        );

        // A second run finds nothing to do.
        let media_files = files_in(vault.media.path());
        assert!(vault.rescue().is_empty());
        assert_eq!(files_in(vault.media.path()), media_files);
    }

    #[test]
    fn failed_copy_changes_nothing_and_is_retried() {
        let vault = OldVault::new();
        let source = vault.add_imported("photo", Some(b"photo bytes"));

        let sources = vault.rescue_with(|_, to| {
            std::fs::write(to, b"pho")?;
            Err(io::Error::other("disk full"))
        });

        assert!(sources.is_empty());
        assert_eq!(std::fs::read(&source).unwrap(), b"photo bytes");
        assert_eq!(
            vault.media_row("photo").storage_path,
            source.to_str().unwrap()
        );
        assert!(files_in(vault.media.path()).is_empty(), "no partial copy");

        // Left by a crash in the middle of a copy.
        std::fs::write(
            vault.media.path().join("photo.jpg.part"),
            b"longer than the photo",
        )
        .unwrap();
        assert_eq!(vault.rescue(), [source]);
        assert_eq!(
            files_in(vault.media.path()),
            [("photo.jpg".to_string(), b"photo bytes".to_vec())]
        );
    }

    #[test]
    fn never_replaces_a_file_of_the_media_folder() {
        let vault = OldVault::new();
        vault.add_imported("photo", Some(b"photo bytes"));
        let taken = vault.media.path().join("photo.jpg");
        std::fs::write(&taken, b"something else").unwrap();

        assert_eq!(vault.rescue().len(), 1);

        assert_eq!(std::fs::read(&taken).unwrap(), b"something else");
        let moved = vault.media_row("photo").storage_path;
        assert_eq!(std::fs::read(moved).unwrap(), b"photo bytes");
    }

    /// An archive imported by an old version could choose the name of the Apple
    /// import manifest, which the cleanup in the media folder trusts.
    #[test]
    fn hidden_file_is_not_rescued_under_its_own_name() {
        let vault = OldVault::new();
        vault.add_imported(".apple-import-x", Some(b"{}"));

        assert_eq!(vault.rescue().len(), 1);

        let names = files_in(vault.media.path());
        assert_eq!(names.len(), 1);
        assert!(!names[0].0.starts_with('.'), "{names:?}");
    }

    /// The user deletes the attachment while it is being copied.
    #[test]
    fn attachment_deleted_during_the_copy_leaves_no_file() {
        let vault = OldVault::new();
        vault.add_imported("photo", Some(b"photo bytes"));

        let sources = vault.rescue_with(|from, to| {
            db::delete_media(&vault.state.lock().unwrap(), "photo").unwrap();
            copy_file(from, to)
        });

        assert!(sources.is_empty());
        assert!(files_in(vault.media.path()).is_empty());
    }

    /// A cloud download or a restore gives the row another file meanwhile.
    #[test]
    fn attachment_repointed_during_the_copy_keeps_its_new_file() {
        let vault = OldVault::new();
        vault.add_imported("photo", Some(b"photo bytes"));

        let sources = vault.rescue_with(|from, to| {
            let conn = vault.state.lock().unwrap();
            db::update_media_storage_path(&conn, "photo", "/elsewhere/photo.jpg").unwrap();
            copy_file(from, to)
        });

        assert!(sources.is_empty());
        assert_eq!(
            vault.media_row("photo").storage_path,
            "/elsewhere/photo.jpg"
        );
        assert!(files_in(vault.media.path()).is_empty());
    }

    /// Only the release app deletes, and only by the rows of a real vault: the
    /// placeholder database has none, so there every file looks unused.
    #[test]
    fn sources_are_deleted_only_by_the_release_app_on_a_real_vault() {
        let vault = OldVault::new();
        let on_disk = AppState::new(Connection::open(vault.media.path().join("v.db")).unwrap());
        db::schema::migrate(&on_disk.lock().unwrap()).unwrap();
        for (state, identifier, deleted) in [
            (&on_disk, "app.memlore.dev", false),
            (&vault.state, PROD_IDENTIFIER, false),
            (&on_disk, PROD_IDENTIFIER, true),
        ] {
            let source = vault.temp_file("photo.jpg");
            std::fs::write(&source, b"photo bytes").unwrap();

            delete_rescued_sources(state, &[source.clone()], identifier, is_vault_on_disk);

            assert_eq!(!source.exists(), deleted, "{identifier}");
        }
    }

    /// The app died after the copy got its final name, before the row changed.
    #[test]
    fn crash_before_the_row_changed_ends_with_a_complete_file() {
        let vault = OldVault::new();
        vault.add_imported("photo", Some(b"photo bytes"));
        std::fs::write(vault.media.path().join("photo.jpg"), b"photo bytes").unwrap();

        vault.delete(&vault.rescue());

        let path = PathBuf::from(vault.media_row("photo").storage_path);
        assert_eq!(path.parent(), Some(vault.media.path()));
        assert_eq!(std::fs::read(path).unwrap(), b"photo bytes");
    }

    #[test]
    fn two_rows_on_one_source_each_get_a_file() {
        let vault = OldVault::new();
        let source = vault.add_imported("photo", Some(b"photo bytes"));
        vault.add_imported("copy", None);
        db::update_media_storage_path(
            &vault.state.lock().unwrap(),
            "copy",
            source.to_str().unwrap(),
        )
        .unwrap();

        vault.delete(&vault.rescue());

        let paths = ["photo", "copy"].map(|id| vault.media_row(id).storage_path);
        assert_ne!(paths[0], paths[1]);
        for path in &paths {
            assert_eq!(std::fs::read(path).unwrap(), b"photo bytes");
        }
        assert!(!source.exists());
    }

    #[test]
    fn source_that_a_row_needs_again_is_not_deleted() {
        let vault = OldVault::new();
        let source = vault.add_imported("photo", Some(b"photo bytes"));

        vault.delete(&[source.clone()]);

        assert!(source.exists());
    }

    /// On Linux the temp folder is shared: another account can create our folder
    /// first, or as a link.
    #[cfg(unix)]
    #[test]
    fn import_folder_that_others_control_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        for case in ["link", "world-writable"] {
            let mut vault = OldVault::new();
            let real = TempDir::new().unwrap();
            let shared = TempDir::new().unwrap();
            if case == "link" {
                let link = shared.path().join("memlore-import-media");
                std::os::unix::fs::symlink(real.path(), &link).unwrap();
                vault.temp_path = link;
            } else {
                std::fs::set_permissions(vault.temp.path(), std::fs::Permissions::from_mode(0o777))
                    .unwrap();
            }
            let source = vault.add_imported("photo", Some(b"planted"));
            let unused = vault.temp_file("unused.jpg");
            std::fs::write(&unused, b"kept").unwrap();

            assert!(vault.rescue().is_empty(), "{case}");
            vault.delete(&[unused.clone()]);
            assert!(unused.exists(), "{case}");

            let row = vault.media_row("photo").storage_path;
            assert_eq!(row, source.to_str().unwrap(), "{case}");
            assert!(files_in(vault.media.path()).is_empty(), "{case}");
        }
    }

    #[test]
    fn locked_vault_is_left_alone() {
        let vault = OldVault::new();
        let source = vault.add_imported("photo", Some(b"photo bytes"));

        let sources = rescue(
            &vault.state,
            vault.temp.path(),
            vault.media.path(),
            || false,
            copy_file,
        );

        assert!(sources.is_empty());
        assert_eq!(
            vault.media_row("photo").storage_path,
            source.to_str().unwrap()
        );
        assert!(files_in(vault.media.path()).is_empty());
    }
}

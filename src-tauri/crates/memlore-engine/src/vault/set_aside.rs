//! Set a journal aside whose boot file is damaged or missing, so that this install can be
//! used again. Everything is renamed into one new folder beside it; nothing is
//! deleted, copied or overwritten.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::db::EncryptionMode;
use crate::utils::boot_file;
use crate::EncryptionKeyState;

use super::startup::holds_no_journal;

/// A move failed and something could not be moved back: the journal lies in two
/// places. The frontend matches "set aside only in part".
pub const SET_ASIDE_INCOMPLETE_ERROR: &str = "The journal was set aside only in part";

/// The boot file may be fine: this process may not read it, or another one holds
/// it. Nothing was moved. The frontend matches "may not read the boot file".
pub const SET_ASIDE_UNREADABLE_ERROR: &str = "Memlore may not read the boot file";

/// A note in the folder, for somebody who finds a backup of the boot file long
/// after the dialog (`auth:boot_file_corrupt.start_again_undo*`, the same steps).
/// Not a journal file by its name, so it does no harm in the data folder either.
const PUT_BACK_FILE: &str = "HOW-TO-PUT-THIS-JOURNAL-BACK.txt";
const PUT_BACK_STEPS: &str = "\
This folder holds a Memlore journal that was set aside because its unlock file,
memlore.db.boot, was damaged or missing. Nothing in it was deleted.

If you find a backup of memlore.db.boot, you can put this journal back. \"The data
folder\" below is the folder that this folder is in.

1. Quit Memlore.
2. In the data folder, move everything whose name starts with \"media\" or
   \"memlore.db\" (also memlore.db-wal and memlore.db-shm), and \"sync_recovery\"
   if it is there, into another folder. Leave only names with \"quarantined\".
   Nothing else of the new journal may stay: a left-over file can destroy the
   old journal.
3. Move everything from this folder into the data folder. This text file is not
   needed there, but it does no harm.
4. Replace memlore.db.boot with your backup, then open Memlore.

The journal then needs its password or its 24 recovery words.
Never delete memlore.db or memlore.db-wal: they hold the entries.
";

/// Move the journal at `db_path` into a new folder `set-aside-<UTC time>` in the
/// same directory and return that folder. The next start-up is a first launch.
///
/// Only for a journal that `startup_init` calls `BootFileCorrupt`: this asks the
/// boot file itself and refuses a journal that can be unlocked, and it refuses
/// while a key is loaded. A boot file it may not read is not called damaged
/// either; one that the disk cannot give back is, or that user has no way on.
/// When a move fails, what was moved goes back.
///
/// Not `quarantine_db_files`: that one runs without being asked and leaves the
/// boot file and the leftovers of a restore where they are.
pub fn set_journal_aside(
    db_path: &Path,
    key_state: &EncryptionKeyState,
) -> Result<PathBuf, String> {
    set_aside_with(db_path, key_state, chrono::Utc::now(), |from, to| {
        fs::rename(from, to)
    })
}

fn set_aside_with(
    db_path: &Path,
    key_state: &EncryptionKeyState,
    now: chrono::DateTime<chrono::Utc>,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<PathBuf, String> {
    if key_state.is_initialized().unwrap_or(true) {
        return Err("The journal is unlocked: it is not set aside".to_string());
    }
    let boot_path = boot_file::boot_path(db_path);
    if let Err(e) = fs::read(&boot_path) {
        if is_refused(&e) {
            return Err(format!("{SET_ASIDE_UNREADABLE_ERROR}: {e}"));
        }
    }
    // The same question as step 2 of `startup_init`.
    match boot_file::load(&boot_path) {
        // Missing (or never set up) beside a journal that the start-up could not
        // set aside: nothing opens that journal either.
        Ok(boot) if boot.mode == EncryptionMode::Unset && !holds_no_journal(db_path) => {
            log::warn!("set aside: asked for, the boot file is missing");
        }
        Ok(_) => return Err("The boot file is not damaged: nothing is set aside".to_string()),
        Err(e) if e == boot_file::NO_MODE_LINE_ERROR && holds_no_journal(db_path) => {
            return Err("There is no journal to set aside".to_string());
        }
        Err(e) => log::warn!("set aside: asked for, the boot file is damaged: {e}"),
    }

    let (Some(dir), Some(db_name)) = (
        db_path.parent(),
        db_path.file_name().and_then(|name| name.to_str()),
    ) else {
        return Err(format!("Not a database path: {}", db_path.display()));
    };
    let items = journal_items(dir, db_name)
        .map_err(|e| format!("Failed to list {}: {e}", dir.display()))?;
    let folder = create_folder(dir, now)?;

    for (done, name) in items.iter().enumerate() {
        let Err(e) = rename(&dir.join(name), &folder.join(name)) else {
            continue;
        };
        let error = format!("Failed to set aside {name}: {e}");
        log::error!("{error}; moving {done} back");
        // All of them, also after one that fails.
        let stuck: Vec<&str> = items[..done]
            .iter()
            .rev()
            .filter(|name| !move_back(&folder.join(name), &dir.join(name), &mut rename))
            .map(String::as_str)
            .collect();
        if stuck.is_empty() {
            // Only ever an empty folder: `remove_dir` refuses any other.
            let _ = fs::remove_dir(&folder);
            return Err(error);
        }
        return Err(format!(
            "{SET_ASIDE_INCOMPLETE_ERROR}: {error}; still in {}: {}",
            folder.display(),
            stuck.join(", ")
        ));
    }
    log::warn!("set aside: {items:?} in {}", folder.display());
    // Last, and only a note: the journal is set aside with or without it.
    if let Err(e) = fs::write(folder.join(PUT_BACK_FILE), PUT_BACK_STEPS) {
        log::warn!("set aside: {PUT_BACK_FILE} was not written: {e}");
    }
    Ok(folder)
}

/// Whether the system refused the read, which says nothing about the file.
fn is_refused(e: &io::Error) -> bool {
    // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: another program has it.
    let is_held = cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33));
    is_held || e.kind() == io::ErrorKind::PermissionDenied
}

/// Whether `from` is back at `to`. Never replaces a file that is there by now.
fn move_back(
    from: &Path,
    to: &Path,
    rename: &mut impl FnMut(&Path, &Path) -> io::Result<()>,
) -> bool {
    let is_free = matches!(fs::symlink_metadata(to), Err(e) if e.kind() == io::ErrorKind::NotFound);
    match is_free.then(|| rename(from, to)) {
        Some(Ok(())) => true,
        failed => {
            log::error!("set aside: {} stays there: {failed:?}", from.display());
            false
        }
    }
}

/// The names in `dir` that belong to the journal, in the order they are moved.
///
/// The boot file, then the database with its `-shm` and `-wal` as the last ones:
/// the WAL can hold the newest entries. After a crash in between, the next
/// start-up finds either the damaged boot file (this page again) or the database
/// without one (`quarantine_db_files` renames it with its siblings). With the
/// database first it could write a new boot file over this one.
fn journal_items(dir: &Path, db_name: &str) -> io::Result<Vec<String>> {
    let boot = boot_file::boot_path(Path::new(db_name));
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        if let Ok(name) = entry?.file_name().into_string() {
            if is_journal_item(&name, db_name) {
                items.push(name);
            }
        }
    }
    items.sort_by_key(|name| {
        let rank = match name.strip_prefix(db_name) {
            Some("") => 4,
            Some("-wal") => 3,
            Some("-shm") => 2,
            _ if Path::new(name) == boot => 1,
            _ => 0,
        };
        (rank, name.clone())
    });
    Ok(items)
}

/// The media go too: on the new install the sweep of cut-off Apple imports would
/// delete files that only the old database knows, and a deleted photo of the same
/// journal, joined again, has the same path. So do the leftovers of a restore
/// from the cloud (`sync::recovery`), which the next restore deletes. What an
/// earlier start-up quarantined, database and media, is another journal and stays.
fn is_journal_item(name: &str, db_name: &str) -> bool {
    let goes_with = |base: &str, also: &[char]| {
        name.strip_prefix(base).is_some_and(|rest| {
            rest.is_empty() || (rest.starts_with(also) && !rest.starts_with(".quarantined-"))
        })
    };
    goes_with(db_name, &['-', '.']) || goes_with("media", &['.']) || name == "sync_recovery"
}

fn create_folder(dir: &Path, now: chrono::DateTime<chrono::Utc>) -> Result<PathBuf, String> {
    let base = format!("set-aside-{}", now.format("%Y%m%d-%H%M%S"));
    let mut folder = dir.join(&base);
    let mut n = 1;
    loop {
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                n += 1;
                folder = dir.join(format!("{base}-{n}"));
            }
            Err(e) => return Err(format!("Failed to create {}: {e}", folder.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::utils::boot_file::{BootFile, UnlockMethod};
    use crate::vault::startup::startup_tests::NoopHooks;
    use crate::vault::startup::{startup_init, StartupMode};
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    const DB_KEY: [u8; 32] = [0x5a; 32];

    /// What a start-up may leave beside a journal, each with its own bytes.
    const MOVED: [&str; 7] = [
        "media/photo.jpg",
        "media/.apple-import-1.manifest.json",
        "media.cloud-restore-rollback/old.jpg",
        "memlore.db-shm",
        "memlore.db.boot.tmp",
        "memlore.db.cloud-restore-rollback",
        "sync_recovery/local_to_cloud/memlore-recovery-1.memlore.zip",
    ];
    const STAY: [&str; 5] = [
        "fonts/geist/400.ttf",
        "media-kit.txt",
        "media.quarantined-1700000000/other.jpg",
        "memlore.db.quarantined-1700000000",
        "titlebar_row_height",
    ];

    struct Journal {
        dir: TempDir,
        db_path: PathBuf,
        entry_id: String,
    }

    impl Journal {
        fn with_boot_file(boot: &str) -> Self {
            let dir = TempDir::new().unwrap();
            let db_path = dir.path().join("memlore.db");
            let entry_id = write_journal(&db_path, boot);
            for name in MOVED.iter().chain(&STAY) {
                let path = dir.path().join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, format!("bytes of {name}")).unwrap();
            }
            Self {
                dir,
                db_path,
                entry_id,
            }
        }

        fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
            files_below(self.dir.path())
        }

        fn start(&self) -> StartupMode {
            startup_init(&self.db_path, &EncryptionKeyState::new(), &NoopHooks)
                .unwrap()
                .1
        }
    }

    /// A journal as a crash leaves it: its one entry is only in the `-wal` file.
    fn write_journal(db_path: &Path, boot: &str) -> String {
        let open_dir = TempDir::new().unwrap();
        let open_path = open_dir.path().join("memlore.db");
        let conn = db::open_with_key(&open_path.to_string_lossy(), &DB_KEY).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA wal_autocheckpoint = 0;",
        )
        .unwrap();
        let journal_id = db::list_journals(&conn, None).unwrap()[0].id.clone();
        let params = db::CreateEntryParams {
            journal_id: &journal_id,
            title: Some("Kept"),
            content_text: None,
            preview_text: None,
            entry_date: 1_700_000_000,
        };
        let entry_id = db::create_entry(&conn, params).unwrap().id;
        // The connection is still open: closing it would empty the WAL.
        for suffix in ["", "-wal"] {
            let name = format!("memlore.db{suffix}");
            fs::copy(open_dir.path().join(&name), db_path.with_file_name(&name)).unwrap();
        }
        fs::write(boot_file::boot_path(db_path), boot).unwrap();
        entry_id
    }

    /// Every file below `root` with its content, by its path from `root`.
    fn files_below(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_path_buf();
                    files.insert(name, fs::read(&path).unwrap());
                }
            }
        }
        files
    }

    fn good_boot_file() -> String {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("boot");
        let boot = BootFile {
            mode: db::EncryptionMode::Password,
            unlock_method: UnlockMethod::Password,
            kek_salt: Some("aabbccdd".to_owned()),
            wrapped_key: Some("11223344".to_owned()),
            ..BootFile::default()
        };
        boot_file::save(&boot, &path).unwrap();
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn every_byte_is_kept_and_the_next_start_is_a_first_launch() {
        // Emptied, and cut off with a key still in it.
        for boot in ["", "wrapped_key=11223344\n", "mode=password\n"] {
            let journal = Journal::with_boot_file(boot);
            assert_eq!(journal.start(), StartupMode::BootFileCorrupt);
            let before = journal.files();

            let folder = set_journal_aside(&journal.db_path, &EncryptionKeyState::new()).unwrap();

            assert_eq!(folder.parent(), Some(journal.dir.path()));
            let folder_name = Path::new(folder.file_name().unwrap());
            assert!(folder_name.to_string_lossy().starts_with("set-aside-"));
            let expected: BTreeMap<_, _> = before
                .into_iter()
                .map(|(name, bytes)| {
                    let stays = STAY.iter().any(|stay| Path::new(stay) == name);
                    let now = if stays { name } else { folder_name.join(name) };
                    (now, bytes)
                })
                .collect();
            let mut after = journal.files();
            let steps = after.remove(&folder_name.join(PUT_BACK_FILE));
            assert_eq!(steps.as_deref(), Some(PUT_BACK_STEPS.as_bytes()));
            assert_eq!(
                after.keys().collect::<Vec<_>>(),
                expected.keys().collect::<Vec<_>>(),
                "boot file {boot:?}"
            );
            assert!(after == expected, "a file changed");

            // The start-up that follows leaves all of them as they are.
            assert_eq!(journal.start(), StartupMode::FirstLaunch);
            let started = journal.files();
            for (name, bytes) in &expected {
                assert!(started.get(name) == Some(bytes), "{}", name.display());
            }

            let has_entry = |db_path: &Path| {
                let conn = db::open_with_key(&db_path.to_string_lossy(), &DB_KEY).unwrap();
                db::get_entry(&conn, &journal.entry_id).unwrap().is_some()
            };
            // Without the WAL it is not there, so the WAL came along intact.
            let alone = TempDir::new().unwrap();
            let without_wal = alone.path().join("memlore.db");
            fs::copy(folder.join("memlore.db"), &without_wal).unwrap();
            assert!(!has_entry(&without_wal));
            assert!(has_entry(&folder.join("memlore.db")));
        }
    }

    /// A journal put back together with the note is set aside again as before,
    /// and a note that cannot be written changes nothing.
    #[test]
    fn the_put_back_note_is_never_part_of_the_journal() {
        let journal = Journal::with_boot_file("");
        let before = journal.files();
        let key_state = EncryptionKeyState::new();
        let folder = set_journal_aside(&journal.db_path, &key_state).unwrap();
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            fs::rename(entry.path(), journal.dir.path().join(entry.file_name())).unwrap();
        }
        fs::remove_dir(&folder).unwrap();
        let note = journal.dir.path().join(PUT_BACK_FILE);
        assert!(note.is_file());
        assert_eq!(journal.start(), StartupMode::BootFileCorrupt);

        let folder = set_aside_with(
            &journal.db_path,
            &key_state,
            chrono::Utc::now(),
            |from, to| {
                // Takes the note's place, so that it cannot be written.
                let _ = fs::create_dir(to.with_file_name(PUT_BACK_FILE));
                fs::rename(from, to)
            },
        )
        .unwrap();

        assert!(note.is_file(), "the old note was moved with the journal");
        assert!(folder.join(PUT_BACK_FILE).is_dir());
        let count = |root: &Path| files_below(root).len();
        assert_eq!(count(journal.dir.path()), before.len() + 1);
        assert_eq!(count(&folder), before.len() - STAY.len());
    }

    #[test]
    fn a_journal_that_can_be_unlocked_is_refused() {
        let journal = Journal::with_boot_file(&good_boot_file());
        assert_eq!(journal.start(), StartupMode::PasswordLocked);
        let before = journal.files();

        assert!(set_journal_aside(&journal.db_path, &EncryptionKeyState::new()).is_err());

        assert!(journal.files() == before, "something was moved");
    }

    #[test]
    fn an_unlocked_journal_is_refused() {
        let journal = Journal::with_boot_file("");
        let before = journal.files();
        let key_state = EncryptionKeyState::new();
        key_state.set_key(zeroize::Zeroizing::new([7; 32])).unwrap();

        assert!(set_journal_aside(&journal.db_path, &key_state).is_err());

        assert!(journal.files() == before, "something was moved");
    }

    /// A good file with the wrong mode or owner, such as after a restore.
    #[cfg(unix)]
    #[test]
    fn a_boot_file_that_may_not_be_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let journal = Journal::with_boot_file(&good_boot_file());
        let before = journal.files();
        let boot_path = boot_file::boot_path(&journal.db_path);
        let set_mode = |mode| {
            fs::set_permissions(&boot_path, fs::Permissions::from_mode(mode)).unwrap();
        };

        set_mode(0o000);
        assert_eq!(journal.start(), StartupMode::BootFileCorrupt);
        let result = set_journal_aside(&journal.db_path, &EncryptionKeyState::new());
        let error = result.expect_err("the file may be fine");
        set_mode(0o600);

        assert!(error.contains(SET_ASIDE_UNREADABLE_ERROR), "{error}");
        assert!(journal.files() == before, "something was moved");
    }

    /// `startup_init` shows the same page for it when it could not set the journal
    /// aside itself.
    #[test]
    fn a_journal_without_a_boot_file_is_set_aside() {
        let journal = Journal::with_boot_file("");
        fs::remove_file(boot_file::boot_path(&journal.db_path)).unwrap();
        let database = fs::read(&journal.db_path).unwrap();
        let folder = set_journal_aside(&journal.db_path, &EncryptionKeyState::new()).unwrap();
        assert_eq!(fs::read(folder.join("memlore.db")).unwrap(), database);
        assert!(folder.join("media/photo.jpg").is_file());
        assert!(!journal.db_path.exists());

        // A new install has nothing to set aside.
        assert_eq!(journal.start(), StartupMode::FirstLaunch);
        set_journal_aside(&journal.db_path, &EncryptionKeyState::new()).unwrap_err();
    }

    #[test]
    fn a_failed_move_puts_everything_back() {
        let journal = Journal::with_boot_file("");
        let before = journal.files();
        let items = journal_items(journal.dir.path(), "memlore.db").unwrap();
        let count = items.len();
        // A crash in between must leave the database with its WAL.
        assert_eq!(
            items[count - 4..],
            [
                "memlore.db.boot",
                "memlore.db-shm",
                "memlore.db-wal",
                "memlore.db"
            ]
        );

        for failing in 0..count {
            let mut calls = 0;
            let result = set_aside_with(
                &journal.db_path,
                &EncryptionKeyState::new(),
                chrono::Utc::now(),
                |from, to| {
                    calls += 1;
                    if calls == failing + 1 {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                },
            );

            let error = result.unwrap_err();
            assert!(!error.contains(SET_ASIDE_INCOMPLETE_ERROR), "{error}");
            assert!(journal.files() == before, "move {failing} was not undone");
            let folders = fs::read_dir(journal.dir.path())
                .unwrap()
                .filter(|e| {
                    let name = e.as_ref().unwrap().file_name();
                    name.to_string_lossy().starts_with("set-aside-")
                })
                .count();
            assert_eq!(folders, 0, "an empty folder was left");
        }
        assert_eq!(journal.start(), StartupMode::BootFileCorrupt);
    }

    /// The fourth move fails, and what moved before cannot all go back: a name is
    /// taken again (by a file, which a rename would replace), or the disk refuses.
    #[test]
    fn an_undo_that_fails_says_so_and_overwrites_nothing() {
        for name_is_taken in [true, false] {
            let journal = Journal::with_boot_file("");
            let before = journal.files();
            let third = "memlore.db.boot.tmp";
            let items = journal_items(journal.dir.path(), "memlore.db").unwrap();
            assert_eq!(items[2], third);
            let mut calls = 0;

            let result = set_aside_with(
                &journal.db_path,
                &EncryptionKeyState::new(),
                chrono::Utc::now(),
                |from, to| {
                    calls += 1;
                    if calls == 4 && name_is_taken {
                        fs::write(journal.dir.path().join(third), "somebody else's").unwrap();
                    }
                    if calls == 4 || (calls > 4 && !name_is_taken) {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                },
            );

            let error = result.unwrap_err();
            assert!(error.contains(SET_ASIDE_INCOMPLETE_ERROR), "{error}");
            let mut after = journal.files();
            if name_is_taken {
                let other = after.remove(Path::new(third));
                assert_eq!(other.as_deref(), Some(&b"somebody else's"[..]));
            }
            let contents = |files: &BTreeMap<PathBuf, Vec<u8>>| {
                let mut all: Vec<_> = files.values().cloned().collect();
                all.sort();
                all
            };
            assert!(contents(&after) == contents(&before), "a file is gone");
            assert_eq!(
                after.contains_key(Path::new("media/photo.jpg")),
                name_is_taken
            );
            assert!(journal.db_path.is_file());
        }
    }

    #[test]
    fn twice_in_one_second_does_not_collide() {
        let journal = Journal::with_boot_file("");
        let now = chrono::Utc::now();
        let set_aside = || {
            set_aside_with(
                &journal.db_path,
                &EncryptionKeyState::new(),
                now,
                |from, to| fs::rename(from, to),
            )
        };

        let first = set_aside().unwrap();
        let kept = files_below(&first);
        assert!(set_aside().is_err(), "there is no journal any more");

        write_journal(&journal.db_path, "");
        let second = set_aside().unwrap();

        assert_ne!(first, second);
        assert!(files_below(&first) == kept, "the first one was touched");
        assert!(second.join("memlore.db").is_file());
    }
}

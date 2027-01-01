//! The recovery sheet: the 24 words and their QR code as a printable PDF, and
//! the way back from such a sheet to the words. The engine renders and reads
//! it (`ops::recovery_sheet`); the phone keeps no phrase, so each call that
//! makes a sheet is given one.
//!
//! No error of these calls holds a word of the phrase, a path or a text of the
//! engine.

use std::panic::{catch_unwind, UnwindSafe};
use std::path::Path;

use memlore_engine::db;
use memlore_engine::ops::recovery_sheet::{
    decode_recovery_qr_file, render_recovery_sheet_for, SheetCloud,
};
use memlore_engine::utils::encryption::key_fingerprint;
use memlore_engine::utils::recovery::validate_recovery_mnemonic;
use memlore_engine::vault::recovery_slot::slot_opens_to;
use zeroize::Zeroizing;

use crate::account::{read_pending_rotation, require_phrase_words};
use crate::icloud::ICLOUD;
use crate::{format_err, io, MemloreEngine, MemloreError};

const FILE_NAME: &str = "memlore-recovery-sheet.pdf";

/// The cloud `conn`'s vault is connected to, as a sheet names it.
fn sheet_cloud(conn: &rusqlite::Connection) -> Result<SheetCloud, rusqlite::Error> {
    if !db::get_sync_enabled(conn)? {
        return Ok(SheetCloud::Other);
    }
    Ok(match db::get_sync_provider(conn)?.as_deref() {
        Some("gdrive") => SheetCloud::GoogleDrive,
        Some(ICLOUD) => SheetCloud::ICloudDrive,
        _ => SheetCloud::Other,
    })
}

/// An `Io` error can hold a path or a text of the engine.
fn without_details(e: MemloreError) -> MemloreError {
    match e {
        MemloreError::Io { .. } => io("The recovery sheet could not be made".to_string()),
        other => other,
    }
}

/// The 24 words in the recovery sheet at `path`: the PDF itself or a picture of
/// its QR code, of at most 8 MB. Needs no vault. They are proven to be a
/// recovery phrase, not to be one of a certain vault. Every failure is
/// `Format`, also a file that cannot be read.
#[uniffi::export]
pub fn decode_recovery_sheet(path: String) -> Result<String, MemloreError> {
    decoded(|| decode_recovery_qr_file(path))
}

/// The answer of `decode`. Its errors are all the same `Format`, and so is a
/// panic of the PDF, image and QR decoders, whose text would reach Swift.
fn decoded(
    decode: impl FnOnce() -> Result<String, String> + UnwindSafe,
) -> Result<String, MemloreError> {
    catch_unwind(decode)
        .unwrap_or_else(|_| {
            log::error!("decode_recovery_sheet: reading a file panicked");
            Err(String::new())
        })
        .map_err(|_| format_err("No recovery phrase was found in this file"))
}

#[uniffi::export]
impl MemloreEngine {
    /// Write the recovery sheet of `phrase`, which is on the screen now (a new
    /// vault, a phrase reset), into the folder `dest_dir`, which must exist;
    /// one that is there is replaced. Returns the name of the file. The phrase
    /// is not checked against the vault. `Format` for words that are no phrase,
    /// `Locked` while locked. Nothing is written after either.
    pub fn render_recovery_sheet(
        &self,
        phrase: String,
        dest_dir: String,
    ) -> Result<String, MemloreError> {
        let phrase = Zeroizing::new(phrase);
        require_phrase_words(&phrase)?;
        self.write_sheet(&phrase, &dest_dir)
            .map_err(without_details)
    }

    /// [`Self::render_recovery_sheet`] for a phrase the user typed: only with
    /// the vault password, and only of the phrase that opens this vault.
    /// `Locked` while locked, `SyncBusy` while an account action, an import or
    /// an export runs, `RotationPending` while a key rotation is unfinished,
    /// `WrongPassword`, `Format` for words that are no phrase, `WrongPhrase`,
    /// and `NoRecoverySlot` when this phone has nothing to check a phrase
    /// against. Nothing is written after any of them.
    pub fn render_vault_recovery_sheet(
        &self,
        password: String,
        phrase: String,
        dest_dir: String,
    ) -> Result<String, MemloreError> {
        let password = Zeroizing::new(password);
        let phrase = Zeroizing::new(phrase);
        // No rotation or password change comes between the checks.
        let _call = self.begin_account_call()?;
        self.prove_phrase(&password, &phrase)
            .and_then(|()| self.write_sheet(&phrase, &dest_dir))
            .map_err(without_details)
    }
}

impl MemloreEngine {
    /// Refuse unless `password` is the vault's and `phrase` opens its recovery
    /// slot to the loaded master.
    fn prove_phrase(&self, password: &str, phrase: &str) -> Result<(), MemloreError> {
        let slot = self.with_unlocked(|conn| {
            if read_pending_rotation(conn).map_err(io)?.is_some() {
                return Err(MemloreError::RotationPending);
            }
            db::get_setting(conn, db::RECOVERY_WRAPPED_MASTER_KEY).map_err(|e| io(e.to_string()))
        })?;
        self.verify_password(password)?;
        require_phrase_words(phrase)?;
        let slot = slot
            .filter(|slot| !slot.is_empty())
            .ok_or(MemloreError::NoRecoverySlot)?;
        let master = self
            .key_state
            .with_master(|master| Ok(hex::encode(key_fingerprint(master))))
            .map_err(|_| MemloreError::Locked)?;
        if validate_recovery_mnemonic(phrase)
            .is_ok_and(|words| slot_opens_to(&slot, &words, &master))
        {
            Ok(())
        } else {
            Err(MemloreError::WrongPhrase)
        }
    }

    /// Behind the lock gate to the end: a `lock()` waits for the file, so the
    /// wipe that follows it finds it.
    fn write_sheet(&self, phrase: &str, dest_dir: &str) -> Result<String, MemloreError> {
        self.with_unlocked(|conn| {
            let cloud = sheet_cloud(conn).map_err(|e| io(e.to_string()))?;
            let sheet = Zeroizing::new(render_recovery_sheet_for(phrase, cloud).map_err(io)?);
            let dest = Path::new(dest_dir).join(FILE_NAME);
            if let Err(e) = std::fs::write(&dest, &*sheet) {
                // What was written of it.
                let _ = std::fs::remove_file(&dest);
                return Err(io(e.to_string()));
            }
            Ok(FILE_NAME.to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use memlore_engine::utils::recovery::generate_recovery_mnemonic;

    use super::*;
    use crate::tests::unlocked_engine;

    const PASSWORD: &str = "password12";

    /// The phrase of the golden sheet.
    fn golden_phrase() -> String {
        format!("{}art", "abandon ".repeat(23))
    }

    /// The QR code of the golden sheet as a picture of 130 x 130.
    fn qr_png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(
                "iVBORw0KGgoAAAANSUhEUgAAAIIAAACCAQAAAACieC1QAAACXklEQVR42s3WMarkMAwGYIFag64i\
                 UCvQ1QVuDb6KQa1Bq0x2t3j21LuBaT4mif3bkgP543L4xwIYbkBC6WuBXcVidWqhMHJE3oWF+9hb\
                 phMEfhNjtrlB9v4urOGMNkC/iQUxLlwQin/G81MA5e/FcJfMphMxyFv7k89PqcdGysItOxfeRbPS\
                 Gtibrd2mXWV0GjZ5G6fLyKtAtv78SEUU7uLII5qwx+7vCE8hNbFUtAnaxK5SgWI0UogGy/MqbYiH\
                 qNggHp/ETjFZFdtcw3bfeRc1JlT0TWs0ukvlWRuPsz9paN7FeuPehDzoTeMifW+y8CH6O41TeAxd\
                 A5Y67jeNU7TzBuNnPl0+Tz6FFCeA8hxoineZHBMjYtuaI++iVQDsWmn0/TufQybUjiTHGoTDJ41T\
                 unFfISFbyPAuLpjZg91Wf1M9BaxiDVzSetrn7acwQJP6M9UCvW8/ZVrGU0dNUeOT6ikknl2Yk9YE\
                 y6v0XFt3+m6RuOwqK6LHk4asqrq7SO4920hxqcnkVUB8JfVRzWSqfZFZmUub2aqgul1FncJm9Nq9\
                 nVZeJYdF951UoazPXacohyxbvCv5N41TUlevodXS9Gp/dpUmQU0cvG2kz12nrIa1U3aGE8un057S\
                 RLBVkQCOUL1LJ97EmjZQ3zROER+9CrxhFdWbxilgTWv3C1W0bxqnZBURVOPPJw39IrWVlCWeqjS5\
                 S92x6SnxOtSE8yoW0KvXhtTpaHCXiil8A1Q3jnd1bgKowk8XNZdvglpnWvdglH4Xi+yIda650MS7\
                 AHKdVLNaltdE7vJ/fZP8Apsn/q/hhDJvAAAAAElFTkSuQmCC",
            )
            .unwrap()
    }

    /// An unlocked vault, its phrase and an empty folder for a sheet.
    struct Fixture {
        _dir: tempfile::TempDir,
        engine: std::sync::Arc<MemloreEngine>,
        phrase: String,
        out: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let engine =
                crate::sync::test_support::engine_at(dir.path(), std::sync::Arc::default());
            let phrase = engine.create_vault(PASSWORD.to_string()).unwrap();
            Self {
                _dir: dir,
                engine,
                phrase,
                out: tempfile::TempDir::new().unwrap(),
            }
        }

        fn out(&self) -> String {
            self.out.path().to_string_lossy().into_owned()
        }

        fn files(&self) -> Vec<String> {
            std::fs::read_dir(self.out.path())
                .unwrap()
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect()
        }

        /// The sheet for Settings.
        fn vault_sheet(&self, password: &str, phrase: &str) -> Result<String, MemloreError> {
            self.engine.render_vault_recovery_sheet(
                password.to_string(),
                phrase.to_string(),
                self.out(),
            )
        }
    }

    fn decode(path: &Path) -> Result<String, MemloreError> {
        decode_recovery_sheet(path.to_string_lossy().into_owned())
    }

    /// Both ways to a sheet write the one file, and it reads back also while
    /// the vault is locked.
    #[test]
    fn a_sheet_of_the_vault_reads_back() {
        let vault = Fixture::new();
        let shown = || {
            vault
                .engine
                .render_recovery_sheet(vault.phrase.clone(), vault.out())
        };
        let typed = || vault.vault_sheet(PASSWORD, &vault.phrase);
        let ways: [&dyn Fn() -> Result<String, MemloreError>; 2] = [&shown, &typed];
        for sheet in ways {
            assert_eq!(sheet().unwrap(), FILE_NAME);
            assert_eq!(vault.files(), [FILE_NAME]);
            let file = vault.out.path().join(FILE_NAME);
            assert!(decode(&file).unwrap() == vault.phrase);
            vault.engine.lock().unwrap();
            assert!(decode(&file).unwrap() == vault.phrase);
            vault.engine.unlock(PASSWORD.to_string()).unwrap();
            std::fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn a_refused_sheet_writes_no_file() {
        let vault = Fixture::new();
        let foreign = generate_recovery_mnemonic().unwrap();
        let short = vault.phrase.split_once(' ').unwrap().1;
        let refusal = |password: &str, phrase: &str| {
            let error = vault
                .vault_sheet(password, phrase)
                .expect_err("the sheet was not refused");
            assert_eq!(vault.files(), Vec::<String>::new(), "{error:?}");
            error
        };

        let error = refusal("password34", &vault.phrase);
        assert!(matches!(error, MemloreError::WrongPassword), "{error:?}");
        let error = refusal(PASSWORD, &foreign);
        assert!(matches!(error, MemloreError::WrongPhrase), "{error:?}");
        // A wrong password never tells whether the phrase was right.
        let error = refusal("password34", &foreign);
        assert!(matches!(error, MemloreError::WrongPassword), "{error:?}");
        let error = refusal(PASSWORD, short);
        assert!(matches!(error, MemloreError::Format { .. }), "{error:?}");

        let set_slot = |slot: &str| {
            let conn = vault.engine.state.lock().unwrap();
            let old = db::get_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY).unwrap();
            db::set_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY, slot).unwrap();
            old.unwrap()
        };
        let slot = set_slot("");
        let error = refusal(PASSWORD, &vault.phrase);
        assert!(matches!(error, MemloreError::NoRecoverySlot), "{error:?}");
        set_slot(&slot);

        let job = {
            let conn = vault.engine.state.lock().unwrap();
            db::insert_rotation_job(&conn, "old", "new", 1, 2, None).unwrap()
        };
        let error = refusal(PASSWORD, &vault.phrase);
        assert!(matches!(error, MemloreError::RotationPending), "{error:?}");
        db::update_rotation_job_state(&vault.engine.state.lock().unwrap(), job, "aborted").unwrap();

        vault.engine.lock().unwrap();
        let error = refusal(PASSWORD, &vault.phrase);
        assert!(matches!(error, MemloreError::Locked), "{error:?}");
        let shown = |phrase: &str| {
            vault
                .engine
                .render_recovery_sheet(phrase.to_string(), vault.out())
        };
        assert!(matches!(shown(&vault.phrase), Err(MemloreError::Locked)));
        vault.engine.unlock(PASSWORD.to_string()).unwrap();
        assert!(matches!(shown(short), Err(MemloreError::Format { .. })));
        assert_eq!(vault.files(), Vec::<String>::new());

        // Nothing above is left in the way of the right one.
        vault.vault_sheet(PASSWORD, &vault.phrase).unwrap();
    }

    /// Neither a folder nor a boot file that is gone puts its path in the error.
    #[test]
    fn a_failed_sheet_names_no_path() {
        let vault = Fixture::new();
        let missing = vault.out.path().join("missing");
        let into_missing = vault
            .engine
            .render_recovery_sheet(vault.phrase.clone(), missing.to_string_lossy().into_owned());
        assert!(!missing.exists());
        let boot = memlore_engine::utils::boot_file::boot_path(&vault.engine.db_path);
        std::fs::write(boot, "mode=unknown\n").unwrap();
        let without_boot_file = vault.vault_sheet(PASSWORD, &vault.phrase);
        for result in [into_missing, without_boot_file] {
            let Err(MemloreError::Io { msg }) = result else {
                panic!("{result:?}");
            };
            assert_eq!(msg, "The recovery sheet could not be made");
        }
        assert_eq!(vault.files(), Vec::<String>::new());
    }

    #[test]
    fn a_sheet_names_the_connected_cloud() {
        let (_dir, engine) = unlocked_engine();
        let conn = engine.state.lock().unwrap();
        assert_eq!(sheet_cloud(&conn).unwrap(), SheetCloud::Other);
        for (provider, cloud) in [
            ("gdrive", SheetCloud::GoogleDrive),
            (ICLOUD, SheetCloud::ICloudDrive),
            ("local", SheetCloud::Other),
        ] {
            db::set_sync_provider(&conn, provider).unwrap();
            db::set_sync_enabled(&conn, true).unwrap();
            assert_eq!(sheet_cloud(&conn).unwrap(), cloud, "{provider}");
            db::set_sync_enabled(&conn, false).unwrap();
            assert_eq!(sheet_cloud(&conn).unwrap(), SheetCloud::Other, "{provider}");
        }
    }

    #[test]
    fn a_kept_sheet_and_a_picture_of_its_qr_code_are_read() {
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../memlore-engine/tests/fixtures/transfer/recovery-sheet-v1.pdf");
        assert_eq!(decode(&golden).unwrap(), golden_phrase());

        let dir = tempfile::TempDir::new().unwrap();
        let picture = dir.path().join("qr.png");
        std::fs::write(&picture, qr_png()).unwrap();
        assert_eq!(decode(&picture).unwrap(), golden_phrase());
    }

    #[test]
    fn what_is_no_sheet_is_a_format_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut large = qr_png();
        large.resize(8 * 1024 * 1024 + 1, 0);
        for (name, bytes) in [
            ("text.pdf", b"not a sheet".to_vec()),
            ("broken.pdf", b"%PDF-1.7 not a sheet".to_vec()),
            ("photo.png", crate::media::tests::png()),
            ("large.png", large),
        ] {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        for name in [
            "text.pdf",
            "broken.pdf",
            "photo.png",
            "large.png",
            "",
            "missing",
        ] {
            let Err(MemloreError::Format { msg }) = decode(&dir.path().join(name)) else {
                panic!("{name:?} was not refused with Format");
            };
            assert_eq!(msg, "No recovery phrase was found in this file");
        }
        // No file is known that does this.
        let Err(MemloreError::Format { msg }) = decoded(|| panic!("a panic of this test")) else {
            panic!("a panic was not refused with Format");
        };
        assert_eq!(msg, "No recovery phrase was found in this file");
    }
}

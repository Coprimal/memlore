//! Vault startup: open the database at launch and detect the encryption state.
//! Moved from the desktop `lib.rs` (mobile-app plan, phase 11.3); the OS
//! keystore wipes go through [`VaultPlatformHooks`].

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::db;
use crate::utils;
use crate::EncryptionKeyState;

use super::VaultPlatformHooks;

/// The outcome of `startup_init`, describing which branch was taken.
///
/// Serialized to the frontend via `get_startup_mode` (`snake_case` strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    /// Truly fresh DB — no encryption mode set yet (boot file absent or mode=unset).
    /// Frontend routes to onboarding.
    FirstLaunch,
    /// Password mode is active — key_state stays empty, LockScreen handles unlock.
    PasswordLocked,
    /// Boot file exists but is invalid/unreadable, or it is missing beside a
    /// journal that cannot be set aside now. Start-up leaves the vault on disk
    /// untouched; the frontend shows recovery instructions (24-word phrase). It is
    /// set aside only when the user asks for it (`vault::set_aside`).
    BootFileCorrupt,
}

/// Build the in-memory placeholder connection used while the real SQLCipher DB
/// cannot be opened yet (`PasswordLocked` / `BootFileCorrupt`).
///
/// Seeds `encryption_mode=password` so the frontend probe does not mis-route
/// to FirstLaunch/onboarding.
fn startup_placeholder_conn() -> Result<rusqlite::Connection, String> {
    let placeholder = rusqlite::Connection::open(":memory:")
        .map_err(|e| format!("Failed to create startup placeholder: {e}"))?;
    db::schema::migrate(&placeholder)
        .map_err(|e| format!("Failed to migrate startup placeholder: {e}"))?;
    db::set_encryption_mode(&placeholder, db::EncryptionMode::Password)
        .map_err(|e| format!("Failed to seed startup placeholder: {e}"))?;
    Ok(placeholder)
}

/// Build the `PasswordLocked` placeholder for `boot`: the migrated `:memory:`
/// connection from `startup_placeholder_conn`, plus the biometric flag when
/// the boot file carries an os_kek wrap. Also used by the mobile `lock()` to
/// replace (and so drop) the keyed connection.
#[doc(hidden)]
pub fn password_locked_placeholder(
    boot: &utils::boot_file::BootFile,
) -> Result<rusqlite::Connection, String> {
    let placeholder = startup_placeholder_conn()?;
    // Mirror the boot file's os_kek availability into the placeholder's
    // `biometric_unlock_enabled` setting. The real setting lives in the
    // still-encrypted DB, unreadable while locked, so without this the
    // lock screen's `is_biometric_unlock_enabled` probe reads the empty
    // placeholder and returns false — hiding the Touch ID button on a
    // device that genuinely has os_kek set up (and making
    // `unlock_with_biometric` reject its own valid path). The boot file's
    // `os_kek_wrapped_master` is the authoritative, lock-time-readable
    // signal that this device can unlock biometrically.
    if boot.os_kek_wrapped_master.is_some() {
        db::set_setting(
            &placeholder,
            crate::vault::BIOMETRIC_ENABLED_SETTING,
            "true",
        )
        .map_err(|e| format!("Failed to seed biometric flag in placeholder: {e}"))?;
    }
    Ok(placeholder)
}

/// Open (or re-open) the SQLite database at `db_path`, detect the encryption
/// state, and return the live connection plus the startup mode.
///
/// ## Branch logic
///
/// 1. **Recovery probe**: inspect the data directory for `.bak` / `.enc`
///    conversion artifacts and restore if needed (handles an interrupted
///    `convert_to_password` call).
///
/// 2. **Boot file exists but is invalid/unreadable** — return an in-memory
///    placeholder and `BootFileCorrupt`. Never touch the on-disk vault.
///
/// 3. **Boot file `mode == Password`** — the DB is SQLCipher-encrypted.
///    Return an in-memory placeholder connection and `PasswordLocked`.
///    The real keyed connection is opened in `initialize_encryption` after
///    the user unlocks.
///
/// 4. **Boot file absent or `mode == Unset`** — fresh install or legacy DB.
///    Open with the bootstrap SQLCipher key and run the existing self-heal
///    detection. Return `FirstLaunch`. A journal found there is set aside
///    whole first; while that fails (on Windows: another program has one of
///    its files open), nothing is changed and the mode is `BootFileCorrupt`,
///    so that no new install starts on top of the old one's files.
///
/// The app is always encrypted — there is no plaintext DB branch. `key_state`
/// is left empty for `FirstLaunch`, `PasswordLocked`, and `BootFileCorrupt`.
pub fn startup_init(
    db_path: &Path,
    _key_state: &EncryptionKeyState,
    hooks: &dyn VaultPlatformHooks,
) -> Result<(rusqlite::Connection, StartupMode), String> {
    startup_init_with(db_path, _key_state, hooks, &mut |from, to| {
        fs::rename(from, to)
    })
}

/// How [`quarantine_db_files`] renames; the tests pass one that fails.
type Rename<'a> = &'a mut dyn FnMut(&Path, &Path) -> std::io::Result<()>;

fn startup_init_with(
    db_path: &Path,
    _key_state: &EncryptionKeyState,
    hooks: &dyn VaultPlatformHooks,
    rename: Rename<'_>,
) -> Result<(rusqlite::Connection, StartupMode), String> {
    // _key_state is not touched here — always-encrypted startup never seeds a
    // key before the user unlocks (or completes first-time setup). Kept as a
    // parameter for signature stability across callers/tests.
    let boot_path = utils::boot_file::boot_path(db_path);

    // ── Step 1: Recovery probe ────────────────────────────────────────────────
    //
    // Must run before any DB open attempt so that a partial conversion does not
    // leave us opening the wrong file.
    match db::conversion::recover_from_interrupted_conversion(db_path, &boot_path) {
        Ok(action) if action != db::conversion::RecoveryAction::None => {
            log::info!("startup recovery: applied {action:?}");
        }
        Ok(_) => {} // RecoveryAction::None — nothing to do
        Err(e) => {
            return Err(format!("startup recovery failed: {e}"));
        }
    }

    // ── Step 2: Read boot file ────────────────────────────────────────────────
    //
    // `load()` returns `Ok(BootFile::default())` when the file is simply
    // absent (fresh install) — safe to treat as FirstLaunch below. It returns
    // `Err` for any other read failure (EACCES/EIO/transient lock — see the
    // `NotFound` discrimination in `boot_file::load`), and when the file EXISTS
    // but is invalid (unknown mode/unlock_method
    // value, or a mode=password file with zero unlock wraps — the exact
    // bricked-vault shape Phase 3's invariant now rejects). Swallowing that
    // Err into `BootFile::default()` would misread a corrupted-but-real vault
    // as FirstLaunch, which falls through to the set-aside-and-recreate path below
    // — turning a recoverable "boot file needs manual repair" situation into
    // silent data loss. Instead return `BootFileCorrupt` with an in-memory
    // placeholder so the app window can open and the frontend can guide the
    // user to recover with the 24-word phrase — never set the vault aside.
    let boot = match utils::boot_file::load(&boot_path) {
        Ok(b) => b,
        Err(e) if e == utils::boot_file::NO_MODE_LINE_ERROR && holds_no_journal(db_path) => {
            // An emptied boot file beside a database nobody has set up yet: a
            // fresh install after all. Written again, because a set-up or a join
            // reads it too.
            log::warn!("startup: {e}; but there is no journal beside it, starting fresh");
            let fresh = utils::boot_file::BootFile::default();
            if let Err(e) = utils::boot_file::save(&fresh, &boot_path) {
                log::warn!("startup: the empty boot file was not replaced: {e}");
            }
            fresh
        }
        Err(e) => {
            log::error!(
                "startup: boot file exists but is invalid ({e}) — \
                 entering BootFileCorrupt recovery (vault left intact)"
            );
            #[cfg(any(test, feature = "test-support"))]
            LAST_BOOT_LOAD_ERROR.with(|c| *c.borrow_mut() = Some(e.clone()));
            let placeholder = startup_placeholder_conn()?;
            return Ok((placeholder, StartupMode::BootFileCorrupt));
        }
    };

    match boot.mode {
        // ── Password mode ─────────────────────────────────────────────────────
        db::EncryptionMode::Password => {
            // DB is SQLCipher-encrypted — return a placeholder until the user
            // unlocks and `initialize_encryption` opens the real keyed connection.
            // The placeholder must have schema so commands like `get_encryption_mode`
            // work correctly while locked (the frontend probe on reconcile must not
            // throw "no such table: settings").
            let placeholder = password_locked_placeholder(&boot)?;
            return Ok((placeholder, StartupMode::PasswordLocked));
        }

        // ── Unset (fresh install or no boot file) ─────────────────────────────
        db::EncryptionMode::Unset => {
            // Fall through to the existing bootstrap + self-heal path below.
        }
    }

    let db_path_str = db_path.to_string_lossy().into_owned();

    // Open (or create) the DB with the bootstrap SQLCipher key. Every file DB
    // is created encrypted from page 1 so that PRAGMA rekey can later rotate
    // it to the real HKDF-derived user key. A plain-SQLite DB from before this
    // patch (or a keyed DB whose boot file is gone) is set aside, never
    // deleted, and a fresh one is created.
    let not_set_aside = |e: String| {
        log::error!("startup: {e} — entering BootFileCorrupt recovery (vault left intact)");
        Ok((startup_placeholder_conn()?, StartupMode::BootFileCorrupt))
    };
    let conn = match db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY) {
        Ok(conn) => conn,
        Err(e) => {
            if db_path.exists() {
                log::warn!(
                    "Failed to open DB with bootstrap key (legacy plain-SQLite?): {e}. \
                     Setting it aside and recreating."
                );
                if let Err(e) = quarantine_db_files(db_path, rename) {
                    return not_set_aside(e);
                }
            }
            db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY).map_err(|e| {
                format!("Failed to recreate database after setting the old one aside: {e}")
            })?
        }
    };

    // Check for a failed encryption setup: encryption_mode=password without a
    // boot file means setup_first_time crashed after writing settings but before
    // writing the boot file. The real PRAGMA rekey never ran — the DB is still
    // bootstrap-encrypted. Set it aside and start fresh.
    let early_enc_mode = db::get_encryption_mode(&conn)
        .map_err(|e| format!("Failed to read encryption_mode: {e}"))?;

    if early_enc_mode == db::EncryptionMode::Password {
        log::warn!(
            "Detected encryption_mode=password without boot file — setup_first_time likely \
             crashed mid-flight. Setting the DB aside and returning FirstLaunch."
        );
        drop(conn);
        if let Err(e) = quarantine_db_files(db_path, rename) {
            return not_set_aside(e);
        }
        let conn = db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY).map_err(|e| {
            format!("Failed to recreate database after setting aside a failed setup: {e}")
        })?;
        if let Err(e) = hooks.wipe_biometric_keychain() {
            log::warn!("Failed to wipe biometric Keychain on failed-setup wipe: {e}");
        }
        return Ok((conn, StartupMode::FirstLaunch));
    }

    // Detect orphaned crypto-material from a crashed setup. If wrapped_key +
    // password_hash + encryption_mode=password are all present but enc_enabled
    // is absent, the DB is still bootstrap-encrypted with no valid user key.
    // Set it aside so the user can start fresh.
    let has_wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
        .map_err(|e| format!("Failed to read wrapped_encryption_key: {e}"))?
        .is_some_and(|s| !s.is_empty());
    let has_hash = db::is_password_hash_set(&conn)
        .map_err(|e| format!("Failed to read password hash: {e}"))?;
    let enc_mode = db::get_encryption_mode(&conn)
        .map_err(|e| format!("Failed to read encryption_mode: {e}"))?;
    let is_password_mode = matches!(enc_mode, db::EncryptionMode::Password);
    if has_wrapped && has_hash && is_password_mode {
        log::warn!(
            "Detected orphaned password-mode crypto material (wrapped_key + password_hash + \
             encryption_mode=password set, no boot file). \
             setup_first_time likely crashed. Setting the DB aside and returning FirstLaunch."
        );
        drop(conn);
        if let Err(e) = quarantine_db_files(db_path, rename) {
            return not_set_aside(e);
        }
        let conn = db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY).map_err(|e| {
            format!("Failed to recreate database after setting aside orphaned setup: {e}")
        })?;
        if let Err(e) = hooks.wipe_biometric_keychain() {
            log::warn!("Failed to wipe biometric Keychain on orphan-wipe: {e}");
        }
        return Ok((conn, StartupMode::FirstLaunch));
    }

    // Fresh DB or Some(false) — wipe biometric Keychain to clear any orphaned
    // entry from a prior uninstall or corrupted settings row.
    if let Err(e) = hooks.wipe_biometric_keychain() {
        log::warn!("Failed to wipe biometric Keychain on first-launch probe: {e}");
    }
    Ok((conn, StartupMode::FirstLaunch))
}

/// Set the journal at `db_path` aside, all of it or nothing: rename its media
/// folder to `media.quarantined-<unix seconds>`, then the WAL/SHM siblings and
/// the DB file to `<db file name>.quarantined-<the same number>` (the siblings
/// get `-wal` / `-shm` appended). Never deletes and never overwrites: the number
/// is bumped until every target name is free. The main file goes last, so a
/// crash part-way leaves it in place (it is set aside again on the next launch).
///
/// The media must not stay behind: a new install beside them could delete files
/// that only this database knows (a restore from the cloud drops the whole
/// folder). An empty folder is nobody's and stays. When a rename fails, what was
/// renamed goes back and the error is returned.
///
/// TODO(later): see `docs/LATER.md` "Wave 2.1": recovery screen for a
/// set-aside database and user-driven cleanup of set-aside files.
fn quarantine_db_files(db_path: &Path, rename: Rename<'_>) -> Result<(), String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    quarantine_db_files_at(db_path, now, rename)
}

fn quarantine_db_files_at(db_path: &Path, mut ts: u64, rename: Rename<'_>) -> Result<(), String> {
    let name = db_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let sibling = |file_name: String| db_path.with_file_name(file_name);
    // `Ok` = the name is taken (any kind of entry, even a dangling symlink);
    // `NotFound` = free; any other error is returned rather than guessed.
    let is_taken = |path: &Path| match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Failed to check {}: {e}", path.display())),
    };

    let media = sibling("media".to_string());
    let (base, media_to) = loop {
        let base = format!("{name}.quarantined-{ts}");
        let media_to = sibling(format!("media.quarantined-{ts}"));
        let mut free = !is_taken(&media_to)?;
        for suffix in ["", "-wal", "-shm"] {
            if is_taken(&sibling(format!("{base}{suffix}")))? {
                free = false;
                break;
            }
        }
        if free {
            break (base, media_to);
        }
        ts += 1;
    };

    let mut moves = Vec::new();
    let has_media = match fs::read_dir(&media) {
        Ok(mut files) => files.next().is_some(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    if has_media {
        moves.push((media, media_to));
    }
    for suffix in ["-wal", "-shm", ""] {
        let from = sibling(format!("{name}{suffix}"));
        if is_taken(&from)? {
            moves.push((from, sibling(format!("{base}{suffix}"))));
        }
    }
    for (done, (from, to)) in moves.iter().enumerate() {
        if let Err(e) = rename(from, to) {
            for (from, to) in moves[..done].iter().rev() {
                // Never over something that has taken the name by now.
                let back = match is_taken(from) {
                    Ok(false) => rename(to, from).map_err(|e| e.to_string()),
                    Ok(true) => Err("the name is taken".to_string()),
                    Err(e) => Err(e),
                };
                if let Err(e) = back {
                    log::error!("startup: {} stays there: {e}", to.display());
                }
            }
            return Err(format!(
                "Failed to set aside {} as {}: {e}",
                from.display(),
                to.display()
            ));
        }
        log::warn!("startup: set aside {} as {}", from.display(), to.display());
    }
    Ok(())
}

/// Whether there is certainly no journal at `db_path`: the file is absent, or it
/// opens with the public bootstrap key, which a set-up or a join replaces before
/// the first entry can be written.
///
/// Changes nothing on disk: `immutable` opens the file read-only, without a
/// lock and without `-wal` / `-shm` files. It sees the database as of its last
/// checkpoint, which is enough to tell whose key it is on. Every doubt (an
/// unreadable file, a path that makes no URL) counts as a journal.
pub(super) fn holds_no_journal(db_path: &Path) -> bool {
    match fs::symlink_metadata(db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
        Ok(_) => {}
    }
    let Ok(mut url) = url::Url::from_file_path(db_path) else {
        return false;
    };
    url.set_query(Some("immutable=1"));
    let opens = || -> rusqlite::Result<()> {
        use rusqlite::OpenFlags;
        let probe = rusqlite::Connection::open_with_flags(
            url.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let key = hex::encode(db::BOOTSTRAP_SQLCIPHER_KEY);
        probe.pragma_update(None, "key", format!("x'{key}'"))?;
        probe.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
    };
    opens().is_ok()
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The `boot_file::load` error behind the last `BootFileCorrupt` that
    /// `startup_init` returned on this thread. `StartupMode` carries no
    /// payload (its serde strings are the frontend contract), so this is
    /// how a test failure can show the real error. libtest runs each test
    /// on its own thread, so no other test can overwrite it.
    static LAST_BOOT_LOAD_ERROR: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) mod startup_tests {
    use super::*;
    use crate::db;
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    /// The startup tests exercise the DB and boot-file logic only; every
    /// platform hook is a no-op so no test touches the OS keystore.
    pub(in crate::vault) struct NoopHooks;

    impl VaultPlatformHooks for NoopHooks {
        fn wipe_biometric_keychain(&self) -> Result<(), String> {
            Ok(())
        }
        fn post_unlock(&self, _state: &crate::AppState) {}
        fn is_os_kek_available(&self) -> bool {
            false
        }
        fn generate_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, String> {
            Err("os_kek is not available on this platform".to_string())
        }
        fn get_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, crate::vault::OsKekError> {
            Err(crate::vault::OsKekError::Unavailable)
        }
        fn remove_os_kek(&self) -> Result<(), String> {
            Ok(())
        }
        fn sync_biometric_setting_for_unlock_method(
            &self,
            _conn: &rusqlite::Connection,
            _method: crate::utils::boot_file::UnlockMethod,
        ) -> Result<(), String> {
            Ok(())
        }
        fn consume_pending_cloud_session(
            &self,
            _conn: &rusqlite::Connection,
            _session_id: &str,
        ) -> Option<Result<(), String>> {
            None
        }
    }

    /// Create a temp dir with a fresh DB and return (TempDir, db_path).
    /// TempDir must be held alive for the duration of the test.
    fn temp_db() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().expect("create temp dir");
        let db_path = dir.path().join("test.db");
        (dir, db_path)
    }

    /// `#[serde(rename_all = "snake_case")]` on `StartupMode` is the entire
    /// contract with the frontend: `src/hooks/useAuth.ts` and `src/lib/tauri.ts`
    /// match on these exact string literals. Nothing else in the test suite
    /// serializes `StartupMode` — without this, a rename, a variant reorder
    /// around a future addition, or dropping `rename_all` would silently break
    /// the frontend match with no test catching it, sending a `BootFileCorrupt`
    /// user to a normal LockScreen with no working unlock method instead of the
    /// recovery screen.
    #[test]
    fn startup_mode_serializes_to_the_frontend_contract_strings() {
        assert_eq!(
            serde_json::to_string(&StartupMode::FirstLaunch).unwrap(),
            "\"first_launch\""
        );
        assert_eq!(
            serde_json::to_string(&StartupMode::PasswordLocked).unwrap(),
            "\"password_locked\""
        );
        assert_eq!(
            serde_json::to_string(&StartupMode::BootFileCorrupt).unwrap(),
            "\"boot_file_corrupt\""
        );
    }

    // ── Test 1: fresh DB → FirstLaunch ───────────────────────────────────────

    #[test]
    fn startup_fresh_db_returns_first_launch() {
        let (_dir, db_path) = temp_db();
        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init failed");
        // TODO(later): docs/LATER.md — under the full parallel suite this once
        // returned BootFileCorrupt on a fresh TempDir; print the real load error.
        assert_eq!(
            mode,
            StartupMode::FirstLaunch,
            "boot_file::load error: {:?}",
            LAST_BOOT_LOAD_ERROR.with(|c| c.borrow_mut().take())
        );
        // The connection is usable and mode is Unset.
        let enc_mode = db::get_encryption_mode(&conn).expect("get_encryption_mode failed");
        assert_eq!(enc_mode, db::EncryptionMode::Unset);
    }

    // ── Test 2: encryption_mode=password without boot file → set aside + FirstLaunch
    //
    // If setup_first_time crashed after writing settings but before writing the
    // boot file, encryption_mode=password is in the DB but no boot file exists.
    // The real PRAGMA rekey never ran — DB is still bootstrap-encrypted.
    // startup_init must set the DB aside and return FirstLaunch.

    #[test]
    fn startup_failed_setup_without_boot_file_returns_first_launch() {
        let (_dir, db_path) = temp_db();
        // Pre-seed: encryption_mode=password, no boot file, bootstrap-encrypted DB.
        {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
                .expect("open bootstrap for pre-seed");
            db::set_encryption_mode(&conn, db::EncryptionMode::Password)
                .expect("set_encryption_mode");
        }
        let ks = EncryptionKeyState::new();
        let (_conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init failed");
        assert_eq!(
            mode,
            StartupMode::FirstLaunch,
            "encryption_mode=password without boot file means failed setup — must set aside and return FirstLaunch"
        );
    }

    // ── Test 3: orphaned crypto markers without boot file → set aside + FirstLaunch
    //
    // setup_first_time crashed mid-flight: wrapped_key + password_hash +
    // encryption_mode=password are present but no boot file was written. DB is
    // still bootstrap-encrypted. startup_init must set the DB aside and return
    // FirstLaunch.
    #[test]
    fn startup_wipes_orphaned_password_mode_markers_returns_first_launch() {
        let (_dir, db_path) = temp_db();
        // Pre-seed: password_hash + wrapped key + KEK salt + encryption_mode=password.
        {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
                .expect("open bootstrap for pre-seed");
            db::set_password_hash(&conn, "dummy-password").expect("set_password_hash");
            db::set_setting(
                &conn,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                "deadbeef".repeat(32).as_str(),
            )
            .expect("set wrapped key");
            db::set_setting(&conn, db::KEK_SALT_KEY, &"a".repeat(64)).expect("set kek salt");
            db::set_encryption_mode(&conn, db::EncryptionMode::Password)
                .expect("set encryption_mode");
        }

        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init");
        assert_eq!(
            mode,
            StartupMode::FirstLaunch,
            "orphaned crypto markers without boot file must set aside and return FirstLaunch"
        );
        // After the set-aside the new DB is clean.
        assert_eq!(
            db::get_encryption_mode(&conn).expect("read mode"),
            db::EncryptionMode::Unset,
            "recreated DB must have Unset encryption_mode"
        );
    }

    #[test]
    fn startup_does_not_self_heal_when_encryption_mode_missing() {
        // The orphan set-aside requires ALL three password-mode markers
        // (wrapped_key + hash + encryption_mode=password). A DB with
        // wrapped_key + hash but missing mode is ambiguous — fall through to
        // FirstLaunch rather than silently setting the DB aside.
        let (_dir, db_path) = temp_db();
        {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
                .expect("open bootstrap for pre-seed");
            db::set_password_hash(&conn, "dummy-password").expect("set_password_hash");
            db::set_setting(
                &conn,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                "deadbeef".repeat(32).as_str(),
            )
            .expect("set wrapped key");
            db::set_setting(&conn, db::KEK_SALT_KEY, &"a".repeat(64)).expect("set kek salt");
            // Deliberately DO NOT set encryption_mode.
        }
        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init");
        assert_eq!(
            mode,
            StartupMode::FirstLaunch,
            "incomplete marker set (no encryption_mode) must NOT self-heal"
        );
        assert_eq!(
            db::get_encryption_mode(&conn).expect("read mode"),
            db::EncryptionMode::Unset,
            "self-heal must not have changed encryption_mode"
        );
    }

    // ── Test 5: missing DB file — graceful creation ───────────────────────────

    #[test]
    fn startup_handles_missing_db_file_gracefully() {
        let (_dir, db_path) = temp_db();
        // The DB file does NOT exist yet — startup_init must create it.
        assert!(!db_path.exists(), "pre-condition: file must not exist");
        let ks = EncryptionKeyState::new();
        let (_conn, mode) =
            startup_init(&db_path, &ks, &NoopHooks).expect("startup_init should succeed");
        assert_eq!(mode, StartupMode::FirstLaunch);
        assert!(db_path.exists(), "DB file should have been created");
    }

    // ── Test 6: boot file with mode=password → PasswordLocked + placeholder ──────

    #[test]
    fn startup_boot_file_encrypted_returns_password_locked_placeholder() {
        let (_dir, db_path) = temp_db();
        // Write a boot file that says the DB is encrypted.
        let boot_path = crate::utils::boot_file::boot_path(&db_path);
        crate::utils::boot_file::save(
            &crate::utils::boot_file::BootFile {
                mode: crate::db::EncryptionMode::Password,
                unlock_method: crate::utils::boot_file::UnlockMethod::Password,
                kek_salt: Some("aabbccdd".to_owned()),
                wrapped_key: Some("11223344".to_owned()),
                os_kek_wrapped_master: None,
                recovery_wrapped: None,
                wrapped_content_list: None,
                wrapped_db_key: None,
                master_wrapped_db_key: None,
                migration_in_progress: None,
            },
            &boot_path,
        )
        .unwrap();

        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init failed");
        assert_eq!(
            mode,
            StartupMode::PasswordLocked,
            "boot file with mode=password must return PasswordLocked"
        );
        // The placeholder must have encryption_mode=password so that the lock
        // screen query works while the real DB is not yet open.
        assert_eq!(
            db::get_encryption_mode(&conn).expect("get_encryption_mode on placeholder"),
            db::EncryptionMode::Password,
            "placeholder must report encryption_mode=password"
        );
        // The real DB file should NOT have been created (we returned placeholder).
        assert!(
            !db_path.exists(),
            "real DB must not be opened when boot says encrypted"
        );
        // A password-only device has no os_kek, so the placeholder must NOT
        // advertise biometric unlock (the lock screen must not offer Touch ID).
        assert_eq!(
            db::get_setting(&conn, crate::vault::BIOMETRIC_ENABLED_SETTING)
                .expect("get biometric setting on placeholder"),
            None,
            "password-only boot file must leave biometric_unlock_enabled unset in the placeholder"
        );
    }

    // ── Test 6b: os_kek boot file seeds biometric_unlock_enabled in placeholder ──
    //
    // Regression guard: the lock-screen `is_biometric_unlock_enabled` probe reads
    // the in-memory placeholder (the real DB is still encrypted/locked). When the
    // boot file carries an `os_kek_wrapped_master`, the placeholder MUST report
    // the biometric flag as enabled, or the Touch ID button is hidden on a device
    // that genuinely supports it — and `unlock_with_biometric` rejects its own
    // valid path.
    #[test]
    fn startup_os_kek_boot_file_seeds_biometric_enabled_in_placeholder() {
        let (_dir, db_path) = temp_db();
        let boot_path = crate::utils::boot_file::boot_path(&db_path);
        crate::utils::boot_file::save(
            &crate::utils::boot_file::BootFile {
                mode: crate::db::EncryptionMode::Password,
                unlock_method: crate::utils::boot_file::UnlockMethod::Both,
                kek_salt: Some("aabbccdd".to_owned()),
                wrapped_key: Some("11223344".to_owned()),
                os_kek_wrapped_master: Some("55667788".to_owned()),
                recovery_wrapped: None,
                wrapped_content_list: None,
                wrapped_db_key: None,
                master_wrapped_db_key: None,
                migration_in_progress: None,
            },
            &boot_path,
        )
        .unwrap();

        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init failed");
        assert_eq!(mode, StartupMode::PasswordLocked);
        assert_eq!(
            db::get_setting(&conn, crate::vault::BIOMETRIC_ENABLED_SETTING)
                .expect("get biometric setting on placeholder"),
            Some("true".to_owned()),
            "an os_kek boot file must make the placeholder report biometric unlock as enabled"
        );
    }

    // ── Test 7: corrupted (not absent) boot file → BootFileCorrupt, never set aside
    //
    // Phase 3 regression guard (updated): `utils::boot_file::load()` returns
    // `Err` for a boot file that EXISTS but is invalid — e.g. `mode=password`
    // with neither `wrapped_key` nor `os_kek_wrapped_master` (zero unlock
    // methods, the exact bricked shape `save()` now refuses to write).
    // Swallowing that `Err` into `BootFile::default()` (mode=Unset) used to
    // route into set-aside-and-recreate. Propagating `Err` out of `startup_init`
    // then panicked the process before any window opened. Correct behaviour:
    // return `Ok(BootFileCorrupt)` with an in-memory placeholder and leave
    // the on-disk vault untouched so the frontend can show recovery UI.
    #[test]
    fn startup_corrupted_boot_file_fails_loudly_without_wiping() {
        let (_dir, db_path) = temp_db();
        // Pre-seed exactly the orphaned password-mode markers from the
        // sibling set-aside test — this is the state that would have been set aside.
        {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
                .expect("open bootstrap for pre-seed");
            db::set_password_hash(&conn, "dummy-password").expect("set_password_hash");
            db::set_setting(
                &conn,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                "deadbeef".repeat(32).as_str(),
            )
            .expect("set wrapped key");
            db::set_setting(&conn, db::KEK_SALT_KEY, &"a".repeat(64)).expect("set kek salt");
            db::set_encryption_mode(&conn, db::EncryptionMode::Password)
                .expect("set encryption_mode");
        }

        // A boot file that EXISTS but is invalid — written directly (not via
        // `boot_file::save`, which would refuse this exact shape) to simulate
        // real on-disk corruption.
        let boot_path = crate::utils::boot_file::boot_path(&db_path);
        std::fs::write(&boot_path, "mode=password\nkek_salt=aabbcc\n")
            .expect("write corrupted boot file");

        let ks = EncryptionKeyState::new();
        let (placeholder, mode) = startup_init(&db_path, &ks, &NoopHooks)
            .expect("corrupted boot file must return Ok(BootFileCorrupt), not panic");
        assert_eq!(
            mode,
            StartupMode::BootFileCorrupt,
            "corrupted boot file must surface BootFileCorrupt for recovery UI"
        );
        // Placeholder must report password mode so the frontend does not
        // mis-route into FirstLaunch/onboarding.
        assert_eq!(
            db::get_encryption_mode(&placeholder).expect("get_encryption_mode on placeholder"),
            db::EncryptionMode::Password,
            "BootFileCorrupt placeholder must report encryption_mode=password"
        );

        // The database must be untouched — re-open with the bootstrap key and
        // confirm the pre-seeded markers survived (a set-aside would reset
        // encryption_mode to Unset and drop the settings).
        let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
            .expect("re-open bootstrap after BootFileCorrupt startup_init");
        assert_eq!(
            db::get_encryption_mode(&conn).expect("read mode"),
            db::EncryptionMode::Password,
            "database must NOT have been set aside — encryption_mode must survive"
        );
        assert!(
            db::is_password_hash_set(&conn).expect("read password hash marker"),
            "pre-seeded password hash marker must survive BootFileCorrupt startup"
        );
    }

    /// A power loss can leave the boot file empty. The journal beside it must
    /// stay where it is, under its name and its key.
    #[test]
    fn startup_with_an_empty_boot_file_leaves_the_journal_alone() {
        let (dir, db_path) = temp_db();
        let key = [0x5au8; 32];
        let entry_id = {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &key).unwrap();
            let journal_id = db::list_journals(&conn, None).unwrap()[0].id.clone();
            let params = db::CreateEntryParams {
                journal_id: &journal_id,
                title: Some("Kept"),
                content_text: None,
                preview_text: None,
                entry_date: 1_700_000_000,
            };
            db::create_entry(&conn, params).unwrap().id
        };
        let boot_path = crate::utils::boot_file::boot_path(&db_path);
        std::fs::write(&boot_path, "").unwrap();

        let (_placeholder, mode) =
            startup_init(&db_path, &EncryptionKeyState::new(), &NoopHooks).unwrap();

        assert_eq!(mode, StartupMode::BootFileCorrupt);
        let conn = db::open_with_key(&db_path.to_string_lossy(), &key)
            .expect("the journal must still be in place, under its own key");
        assert!(db::get_entry(&conn, &entry_id).unwrap().is_some());
        for file in fs::read_dir(dir.path()).unwrap() {
            let name = file.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.contains("quarantined"), "set aside as {name}");
        }
    }

    /// Without a journal beside it, an emptied boot file must not be a dead end:
    /// the recovery words the corrupt page asks for do not exist yet.
    #[test]
    fn startup_with_an_empty_boot_file_and_no_journal_is_a_first_launch() {
        for with_database in [false, true] {
            // A folder name that a URL has to escape.
            let dir = TempDir::with_prefix("fresh install %20#").unwrap();
            let db_path = dir.path().join("memlore.db");
            let ks = EncryptionKeyState::new();
            if with_database {
                // What the first start of an install leaves, with a setting.
                let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).unwrap();
                assert_eq!(mode, StartupMode::FirstLaunch);
                db::set_setting(&conn, "probe", "kept").unwrap();
            }
            let boot_path = crate::utils::boot_file::boot_path(&db_path);
            fs::write(&boot_path, "").unwrap();

            // The probe alone: nothing created, nothing changed.
            let files = || {
                let mut all: Vec<_> = fs::read_dir(dir.path())
                    .unwrap()
                    .map(|f| f.unwrap().path())
                    .map(|p| (fs::read(&p).unwrap(), p))
                    .collect();
                all.sort();
                all
            };
            let before = files();
            assert!(holds_no_journal(&db_path));
            assert!(files() == before, "the probe changed the folder");

            let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).unwrap();

            assert_eq!(mode, StartupMode::FirstLaunch, "database: {with_database}");
            // The database is reused, not set aside, as with no boot file at all.
            assert_eq!(
                db::get_setting(&conn, "probe").unwrap().as_deref(),
                with_database.then_some("kept")
            );
            // A join reads the boot file before it writes: it must load again.
            let boot = crate::utils::boot_file::load(&boot_path).unwrap();
            assert_eq!(boot.mode, db::EncryptionMode::Unset);
        }
    }

    // ── Test 8: keyed DB without boot file → set aside, never destroyed ──────
    //
    // A journal whose boot file is lost (partial restore, cleaner tool, a copy
    // of only the .db) is keyed with a real key, so the bootstrap key cannot
    // open it. startup_init still returns FirstLaunch on a fresh database, but
    // the old file must be set aside as `<db>.quarantined-<unix seconds>` and
    // still open with its own key — never deleted.
    #[test]
    fn startup_never_destroys_a_database_it_cannot_open() {
        let (dir, db_path) = temp_db();
        let real_key = [0x5au8; 32];
        {
            let conn = db::open_with_key(&db_path.to_string_lossy(), &real_key)
                .expect("open with real key");
            db::set_setting(&conn, "v1_probe", "survives").expect("seed row");
        }
        assert!(
            !crate::utils::boot_file::boot_path(&db_path).exists(),
            "pre-condition: no boot file"
        );

        let ks = EncryptionKeyState::new();
        let (conn, mode) = startup_init(&db_path, &ks, &NoopHooks).expect("startup_init failed");
        drop(conn);

        // (a) Still routed to onboarding.
        assert_eq!(mode, StartupMode::FirstLaunch);

        // (b) A fresh database opens at db_path with the bootstrap key.
        db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
            .expect("fresh database must open with the bootstrap key");

        // (c) Exactly one set-aside main file, still keyed and still holding
        // the seeded row. -wal/-shm siblings are ignored.
        let prefix = format!(
            "{}.quarantined-",
            db_path.file_name().unwrap().to_string_lossy()
        );
        let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
            .expect("read temp dir")
            .map(|e| e.expect("dir entry").path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_prefix(prefix.as_str()))
                    .is_some_and(|ts| !ts.is_empty() && ts.bytes().all(|b| b.is_ascii_digit()))
            })
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "expected exactly one `{prefix}<digits>` file beside the database, found {quarantined:?}"
        );
        let old = db::open_with_key(&quarantined[0].to_string_lossy(), &real_key)
            .expect("set-aside database must still open with its original key");
        assert_eq!(
            db::get_setting(&old, "v1_probe").expect("read seeded row"),
            Some("survives".to_owned()),
            "set-aside database must still hold the seeded row"
        );
    }

    /// A restore from the cloud on the new install deletes the old `media`
    /// folder, so a quarantined journal must not leave its files there.
    #[test]
    fn a_quarantine_takes_the_media_of_the_journal_along() {
        let (dir, db_path) = temp_db();
        let media = dir.path().join("media");
        let write_journal = |photo: &str| {
            db::open_with_key(&db_path.to_string_lossy(), &[0x5a; 32]).unwrap();
            fs::create_dir_all(&media).unwrap();
            fs::write(media.join("photo.jpg"), photo).unwrap();
        };
        let quarantined = |ts: u64| {
            assert!(db_path
                .with_file_name(format!("test.db.quarantined-{ts}"))
                .is_file());
            let folder = dir.path().join(format!("media.quarantined-{ts}"));
            fs::read_to_string(folder.join("photo.jpg")).unwrap()
        };

        write_journal("first");
        let (conn, mode) = startup_init(&db_path, &EncryptionKeyState::new(), &NoopHooks).unwrap();
        drop(conn);
        assert_eq!(mode, StartupMode::FirstLaunch);
        assert!(!media.exists(), "the new install must start without media");
        let ts = fs::read_dir(dir.path())
            .unwrap()
            .find_map(|f| {
                let name = f.unwrap().file_name().into_string().unwrap();
                name.strip_prefix("media.quarantined-")?.parse().ok()
            })
            .expect("the media were not set aside");
        assert_eq!(quarantined(ts), "first");

        // The same second again, and a free database name beside a taken folder.
        fs::remove_file(&db_path).unwrap();
        write_journal("second");
        fs::create_dir(dir.path().join(format!("media.quarantined-{}", ts + 1))).unwrap();
        quarantine_db_files_at(&db_path, ts, &mut |from, to| fs::rename(from, to)).unwrap();
        assert_eq!(quarantined(ts), "first");
        assert_eq!(quarantined(ts + 2), "second");

        // An empty folder is nobody's: it stays.
        fs::create_dir(&media).unwrap();
        fs::write(&db_path, "").unwrap();
        quarantine_db_files_at(&db_path, ts + 9, &mut |from, to| fs::rename(from, to)).unwrap();
        assert!(media.is_dir());
    }

    /// Windows refuses to rename a folder while another program has a file in it
    /// open. Then the database must stay too: a new install beside the old
    /// media would share, and could delete, them.
    #[test]
    fn a_journal_that_cannot_be_set_aside_whole_stays_whole() {
        let (dir, db_path) = temp_db();
        let media = dir.path().join("media");
        db::open_with_key(&db_path.to_string_lossy(), &[0x5a; 32]).unwrap();
        fs::write(dir.path().join("test.db-wal"), "wal").unwrap();
        fs::create_dir_all(&media).unwrap();
        fs::write(media.join("photo.jpg"), "photo").unwrap();
        let files = || {
            let mut names: Vec<String> = fs::read_dir(dir.path())
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let database = fs::read(&db_path).unwrap();

        for held in ["media", "test.db"] {
            let (_, mode) = startup_init_with(
                &db_path,
                &EncryptionKeyState::new(),
                &NoopHooks,
                &mut |from, to| {
                    if from.file_name().unwrap() == held {
                        return Err(std::io::ErrorKind::PermissionDenied.into());
                    }
                    fs::rename(from, to)
                },
            )
            .unwrap();
            assert_eq!(mode, StartupMode::BootFileCorrupt, "{held} held");
            assert!(
                !files().iter().any(|name| name.contains("quarantined")),
                "{held} held: {:?}",
                files()
            );
            assert_eq!(fs::read(&db_path).unwrap(), database);
            assert_eq!(fs::read(media.join("photo.jpg")).unwrap(), b"photo");
        }

        // The other program is closed: both go, under one number.
        let (_, mode) = startup_init(&db_path, &EncryptionKeyState::new(), &NoopHooks).unwrap();
        assert_eq!(mode, StartupMode::FirstLaunch);
        let names = files();
        let number = names
            .iter()
            .find_map(|name| name.strip_prefix("media.quarantined-"))
            .expect("the media were set aside");
        assert!(names.contains(&format!("test.db.quarantined-{number}")));
        assert!(!media.exists());
    }
}

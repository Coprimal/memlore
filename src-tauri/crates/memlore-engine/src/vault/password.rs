//! Password change. Moved from the desktop `commands/crypto.rs` (mobile M2d
//! plan, task 2.1); the OS-keystore wipe goes through [`VaultPlatformHooks`].

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::db::EncryptionMode;
use crate::sync::rotation::ROTATION_ALREADY_ACTIVE_ERROR;
use crate::utils::encryption::{
    generate_encryption_salt, parse_kek_params, wrap_content_key, wrap_key_with, KdfParams,
};
use crate::utils::{boot_file, boot_file::BootFile};
use crate::AppState;
use crate::EncryptionKeyState;

use super::biometric::clear_biometric_setting;
use super::{encode_hex, VaultPlatformHooks};

/// What [`change_password`] returns when the old password does not verify.
pub const OLD_PASSWORD_INCORRECT_ERROR: &str = "Old password is incorrect";

/// Change the password. Requires the old password to be correct.
///
/// The encryption salt is intentionally NOT regenerated — changing it would
/// make existing encrypted data undecryptable with any password. However the
/// derived encryption key IS a pure function of `(password, salt)`, so when
/// the password changes the in-memory key must also be re-derived from the
/// new password against the same salt. Without this step, the next write
/// after a password change would be encrypted with a key the user cannot
/// reproduce on unlock, and every existing entry would start failing GCM
/// tag verification once the user eventually re-unlocks with the new
/// password.
///
/// The Tauri-free body of the desktop `change_password` command. The caller
/// checks the length of `new_password` first, runs this off the async executor
/// (three Argon2 derivations) and re-uploads the keyring afterwards. It also keeps
/// every flow that replaces the vault's keys (rotation, re-pair) out meanwhile:
/// the wraps are made from a copy of the keys.
///
/// Refused with [`ROTATION_ALREADY_ACTIVE_ERROR`] while a key rotation is
/// unfinished: its stash is wrapped under the current password, so no other one
/// could finish it, and the keys in memory may still be the old ones.
pub fn change_password(
    db_path: &Path,
    state: &AppState,
    key_state: &EncryptionKeyState,
    old_password: &Zeroizing<String>,
    new_password: &Zeroizing<String>,
    hooks: &dyn VaultPlatformHooks,
) -> Result<(), String> {
    let boot_path = boot_file::boot_path(db_path);

    // Copied before the connection is taken, and never asked for under it: most
    // commands take the key lock first, and the two orders deadlock. Not
    // `snapshot_for_engine`, whose master and db_key are dummies.
    let keys = key_state.content_key_list()?;

    // All DB work in a single block so `conn` (a non-Send MutexGuard) is
    // provably dropped before we leave the blocking closure.
    {
        let conn = state.lock()?;

        if db::has_active_rotation_job(&conn).map_err(|e| e.to_string())? {
            return Err(ROTATION_ALREADY_ACTIVE_ERROR.to_string());
        }

        let is_valid = db::verify_password_hash(&conn, old_password).map_err(|e| e.to_string())?;
        if !is_valid {
            return Err(OLD_PASSWORD_INCORRECT_ERROR.to_string());
        }

        // Preserve the vault's current KDF strength across a password change.
        // Read the existing wrapped blob and parse its params; changing the
        // password must not silently alter the KDF params. If the blob is
        // missing/unparseable, fall back to FAST (all new blobs are FAST;
        // unwrap reads the header we write here regardless).
        let current_params = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .ok()
            .flatten()
            .and_then(|hex| hex::decode(hex).ok())
            .and_then(|blob| parse_kek_params(&blob).ok())
            .unwrap_or(KdfParams::FAST);

        // Stage the new wrapped key + KEK salt BEFORE touching the password_hash.
        // If wrap_key fails, we bail with zero DB mutations. The in-memory entry
        // key is unchanged — only the on-disk wrapping material changes.
        //
        // NOTE: must wrap the MASTER key, not a content key.
        let new_kek_salt = generate_encryption_salt();
        let new_wrapped = wrap_key_with(&keys.master, new_password, &new_kek_salt, current_params)?;
        let new_kek_salt_hex = encode_hex(&new_kek_salt);

        // Phase 3: re-wrap db_key under new password KEK.
        // `wrapped_db_key` is encrypted under the OLD KEK; after changing
        // password the new KEK won't be able to unwrap the old blob, causing
        // a lockout on the next unlock. Re-wrap using the raw db_key from
        // in-memory state.
        let new_kek = crate::utils::encryption::derive_encryption_key_with(
            new_password,
            &new_kek_salt,
            current_params,
        )?;
        let new_wrapped_db_key_hex = hex::encode(wrap_content_key(&new_kek, &keys.db_key)?);

        // Locked meanwhile: nothing is written. This does not wait for the keys.
        if !key_state.is_initialized()? {
            return Err("Encryption key not initialized — app is locked".to_string());
        }

        // Atomically update all three settings (password_hash, wrapped_key,
        // kek_salt) in a single SQLite transaction. If any write fails, the
        // whole set rolls back — preventing the lockout scenario where a new
        // password_hash is committed but the re-wrap fails, leaving the user
        // unable to decrypt with either password.
        {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("Failed to start transaction: {e}"))?;

            db::set_password_hash(&tx, new_password).map_err(|e| e.to_string())?;
            db::set_setting(&tx, db::WRAPPED_ENCRYPTION_KEY_KEY, &new_wrapped)
                .map_err(|e| e.to_string())?;
            db::set_setting(&tx, db::KEK_SALT_KEY, &new_kek_salt_hex).map_err(|e| e.to_string())?;

            tx.commit()
                .map_err(|e| format!("Failed to commit change_password transaction: {e}"))?;
        }
        // In-memory entry key is unchanged — existing entries remain decryptable.
        // sqlcipher_key = HKDF(db_key) is also unchanged — no PRAGMA rekey needed.
        // Update the boot file so the next startup can derive the same master key
        // with the new password + new kek_salt.
        //
        // A load() failure here means the on-disk boot file exists but is
        // invalid — propagate rather than default to mode=Unset, which would
        // silently SKIP the boot-file write below (the `if` guard would be
        // false) even though the DB settings above already committed the new
        // password. Mirrors how a `boot_file::save` failure a few lines down
        // already surfaces as an Err after a successful DB commit — a known,
        // narrow inconsistency window, not a new one.
        let boot = boot_file::load(&boot_path)
            .map_err(|e| format!("Failed to read boot file during password change: {e}"))?;
        if boot.mode == EncryptionMode::Password {
            let updated = boot_after_password_change(
                &boot,
                new_kek_salt_hex,
                new_wrapped,
                new_wrapped_db_key_hex,
            );
            boot_file::save(&updated, &boot_path)
                .map_err(|e| format!("Failed to update boot file after password change: {e}"))?;
        }

        // Biometric unlock stores the derived key in the macOS Keychain. That
        // stored key is bound to the OLD password; after changing password it
        // would decrypt entries with the wrong key. Flip the setting off first
        // (while we still hold the DB lock) so the UI immediately stops
        // offering a broken Touch ID, then drop the lock and wipe the Keychain
        // item.
        //
        // Both halves are best-effort. A Keychain glitch must NOT roll back a
        // successful password change: the DB hash is already updated and the
        // in-memory key rotated. Worst case: a stale Keychain item lingers and
        // the next Touch ID unlock hits the `NotFound`/wrong-bytes path, which
        // `unlock_with_biometric` self-heals by disabling the setting.
        if let Err(e) = clear_biometric_setting(&conn) {
            log::warn!("Failed to clear biometric setting after password change: {e}");
        }
    } // conn dropped here

    if let Err(e) = hooks.wipe_biometric_keychain() {
        log::warn!("Failed to wipe biometric Keychain item after password change: {e}");
    }

    Ok(())
}

/// Compute the boot file `change_password` must write: new password wraps,
/// os_kek dropped, `unlock_method` reverted to `Password`, every other field
/// carried forward from `prev` unchanged. `recover_with_passphrase` applies
/// the same os_kek-drop policy but isn't wired to this helper — its
/// `wrapped_db_key` is `Option` (legacy pre-db_key vaults) and it preserves
/// `migration_in_progress` conditionally, both of which don't fit this
/// function's simpler (always-`Some`, always-clears-the-marker) shape.
///
/// Extracted as a pure function — with no DB/Tauri state — so unit tests can
/// drive the exact transformation the production code applies, rather than
/// re-deriving it by hand. Master is unchanged by a password change, so
/// `os_kek_wrapped_master` stays cryptographically valid; it is dropped here
/// anyway as a deliberate policy choice (force re-enrollment of convenience
/// unlock), matching the `wipe_biometric_keychain()` call callers make
/// alongside this. Password remains the guaranteed fallback (`wrapped_key` is
/// always `Some` in the result), so this is never a lockout.
fn boot_after_password_change(
    prev: &BootFile,
    new_kek_salt_hex: String,
    new_wrapped_key: String,
    new_wrapped_db_key_hex: String,
) -> BootFile {
    BootFile {
        mode: EncryptionMode::Password,
        unlock_method: crate::utils::boot_file::UnlockMethod::Password,
        kek_salt: Some(new_kek_salt_hex),
        wrapped_key: Some(new_wrapped_key),
        os_kek_wrapped_master: None,
        // Recovery slot is wrapped by the independent recovery key, unaffected
        // by a password change — carry it forward untouched.
        recovery_wrapped: prev.recovery_wrapped.clone(),
        // wrapped_content_list is wrapped under master (not password KEK), so
        // it is unchanged across a password rotation.
        wrapped_content_list: prev.wrapped_content_list.clone(),
        // wrapped_db_key is wrapped under the password KEK — freshly re-wrapped.
        wrapped_db_key: Some(new_wrapped_db_key_hex),
        // master_wrapped_db_key is wrapped under master; master is UNCHANGED
        // on a password change, so carry it forward untouched.
        master_wrapped_db_key: prev.master_wrapped_db_key.clone(),
        migration_in_progress: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::boot_file::UnlockMethod;
    use crate::utils::encryption::{unwrap_key, wrap_key};

    /// Task 5(d): password change re-wraps master AND invalidates the os_kek
    /// wrap — matching the existing `wipe_biometric_keychain()` /
    /// `clear_biometric_setting()` policy `change_password` already applies.
    ///
    /// This mirrors (does not literally invoke) `change_password`'s boot-file
    /// transformation, the same way `do_change_password` in the desktop's
    /// `commands::crypto` tests mirrors its DB-settings transformation.
    #[test]
    fn phase3_password_change_invalidates_os_kek_wrap() {
        let master = [5u8; 32];
        let old_password = "oldpassword123";
        let new_password = "newpassword456";
        let kek_salt = generate_encryption_salt();
        let old_wrapped_key = wrap_key(&master, old_password, &kek_salt).unwrap();
        let os_kek = [6u8; 32];
        let old_os_kek_wrapped_master = hex::encode(wrap_content_key(&os_kek, &master).unwrap());

        let before = BootFile {
            mode: db::EncryptionMode::Password,
            unlock_method: UnlockMethod::Both,
            kek_salt: Some(encode_hex(&kek_salt)),
            wrapped_key: Some(old_wrapped_key),
            os_kek_wrapped_master: Some(old_os_kek_wrapped_master),
            recovery_wrapped: Some("aa".repeat(60)),
            wrapped_content_list: Some("bb".repeat(64)),
            wrapped_db_key: None,
            master_wrapped_db_key: Some("cc".repeat(60)),
            migration_in_progress: None,
        };

        // Capture prior state before mutating — anti-vacuous-test requirement.
        let prior_os_kek_wrap = before.os_kek_wrapped_master.clone();
        assert!(
            prior_os_kek_wrap.is_some(),
            "precondition: os_kek was enabled"
        );

        // Call the ACTUAL production function `change_password` uses to
        // compute its boot-file write (`boot_after_password_change`, defined
        // above) — not a hand-authored re-derivation. This is what makes the
        // assert_ne! below bind to real code: deleting the
        // `os_kek_wrapped_master: None` line from that function fails this
        // test.
        let new_kek_salt = generate_encryption_salt();
        let new_wrapped_key = wrap_key(&master, new_password, &new_kek_salt).unwrap();
        let new_wrapped_db_key_hex = "ee".repeat(60); // db_key re-wrap is opaque to this transformation
        let after = boot_after_password_change(
            &before,
            encode_hex(&new_kek_salt),
            new_wrapped_key,
            new_wrapped_db_key_hex,
        );

        assert_ne!(
            prior_os_kek_wrap, after.os_kek_wrapped_master,
            "os_kek_wrapped_master must actually change (Some -> None), not just be \
             asserted None"
        );
        assert!(after.os_kek_wrapped_master.is_none());
        assert_eq!(after.unlock_method, UnlockMethod::Password);
        // Master-bound fields must be carried forward unchanged (master
        // itself does not change on a password change).
        assert_eq!(after.recovery_wrapped, before.recovery_wrapped);
        assert_eq!(after.wrapped_content_list, before.wrapped_content_list);
        assert_eq!(after.master_wrapped_db_key, before.master_wrapped_db_key);

        // Password remains the guaranteed fallback: the NEW password must
        // unlock the SAME master via the NEW wrap — never a lockout.
        let new_kek_salt_bytes = hex::decode(after.kek_salt.as_ref().unwrap()).unwrap();
        let unlocked = unwrap_key(
            after.wrapped_key.as_ref().unwrap(),
            new_password,
            &new_kek_salt_bytes,
        )
        .expect("new password must unlock the vault after change");
        assert_eq!(*unlocked, master);

        // The boot file must still be writable (invariant holds: wrapped_key present).
        let fx = crate::utils::boot_file::test_support::BootFileFixture::new();
        fx.write(&after)
            .expect("post-password-change boot file must be valid");
    }
}

//! Offline "Forgot password" recovery with the 24-word recovery phrase. Moved
//! from the desktop `commands/crypto.rs` (mobile M2d plan, task 2.2); the
//! OS-keystore wipe goes through [`VaultPlatformHooks`].

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::db::EncryptionMode;
use crate::sync::rotation::abort_unresumable_rotation_after_recovery;
use crate::utils::encryption::{
    decode_content_key_list, derive_sqlcipher_key, generate_encryption_salt, parse_kek_params,
    unwrap_content_key, wrap_content_key, wrap_key_with, KdfParams,
};
use crate::utils::{boot_file, boot_file::BootFile};
use crate::AppState;
use crate::EncryptionKeyState;

use super::biometric::clear_biometric_setting;
use super::onboard::recover_master_and_rewrap;
use super::VaultPlatformHooks;

/// Start of the error for a boot file recovery cannot use; `: <cause>` follows.
/// The frontend matches "cannot be repaired".
pub const BOOT_FILE_UNREPAIRABLE_ERROR: &str = "This device's boot file cannot be repaired";

/// The boot file has no recovery slot. The frontend matches "No recovery slot".
pub const NO_RECOVERY_SLOT_ERROR: &str =
    "No recovery slot stored on this device — password recovery is unavailable \
     (this vault was set up before offline recovery existed)";

/// A valid phrase that is not this vault's: it does not open the recovery
/// slot, or the master key it gives does not open the DB.
pub const RECOVERY_PHRASE_MISMATCH_ERROR: &str = "Recovery phrase does not match this vault";

/// The phrase opened the recovery slot, but its master key does not open the
/// boot file's `master_wrapped_db_key`.
pub const RECOVERY_PHRASE_DB_KEY_MISMATCH_ERROR: &str =
    "Recovery phrase does not match this vault (master_wrapped_db_key auth failed)";

/// Reset a forgotten password using the 24-word recovery phrase — fully
/// offline, no Google Drive required.
///
/// Runs at the lock screen while the app is locked (the `:memory:` placeholder
/// connection is in `state`). Flow:
///   1. Read the recovery slot from the plaintext boot file (readable while
///      locked). Absent slot → recovery is impossible on this device.
///   2. Derive the recovery key from the phrase, unwrap the master key.
///   3. **Self-verify**: open the real SQLCipher DB with the recovered key. A
///      wrong phrase fails here cleanly instead of bricking the vault.
///   4. Re-wrap the master under the new password, commit key material +
///      password hash + boot file, end a rotation that only the old password
///      could resume, load the key, and unlock.
///
/// The master key is UNCHANGED — only its password wrapping changes — so there
/// is no PRAGMA rekey (mirrors `change_password`). The recovery slot is carried
/// forward untouched.
///
/// The Tauri-free body of the desktop `recover_with_passphrase` command, which
/// keeps the startup-mode flip, the `app:unlocked` event and the MCP start.
pub fn recover_with_passphrase(
    db_path: &Path,
    state: &AppState,
    key_state: &EncryptionKeyState,
    recovery_mnemonic: &Zeroizing<String>,
    new_password: &Zeroizing<String>,
    hooks: &dyn VaultPlatformHooks,
) -> Result<(), String> {
    let boot_path = boot_file::boot_path(db_path);

    // 1. Load the recovery slot from the plaintext boot file.
    //
    // Uses `load_for_recovery`, NOT `load`: this command is reachable from
    // `BootFileCorruptScreen`, which exists precisely because `startup_init`
    // hit a `load()` error. `startup_init`'s error and this one come from the
    // exact same file, so re-running the strict loader here would deadlock
    // recovery — it would fail identically before ever reaching the
    // `recovery_wrapped` check below. `load_for_recovery` tolerates the one
    // shape recovery is designed to escape (zero unlock methods, recovery
    // slot intact) while still hard-failing on a genuinely unreadable file or
    // unrecognized format — see its doc comment.
    // Distinct, greppable marker ("cannot repair") so the frontend
    // (`ForgotPasswordScreen.tsx`) can tell this apart from a wrong phrase —
    // this failure happens before the phrase is even checked, so telling the
    // user to "double-check your phrase" (the generic fallback) would send
    // them to retry something that can never succeed.
    let boot = boot_file::load_for_recovery(&boot_path)
        .map_err(|e| format!("{BOOT_FILE_UNREPAIRABLE_ERROR}: {e}"))?;
    if boot.mode != EncryptionMode::Password {
        return Err("This device is not password-locked — nothing to recover".to_string());
    }
    let recovery_wrapped = boot
        .recovery_wrapped
        .clone()
        .ok_or_else(|| NO_RECOVERY_SLOT_ERROR.to_string())?;

    // Preserve the vault's current KDF strength: derive it from the existing
    // boot-file wrapped blob (readable while locked). Missing/unparseable → FAST
    // (all new blobs are FAST; unwrap reads the header we write regardless).
    let current_params = boot
        .wrapped_key
        .as_deref()
        .and_then(|hex| hex::decode(hex).ok())
        .and_then(|blob| parse_kek_params(&blob).ok())
        .unwrap_or(KdfParams::FAST);

    // 2. Unwrap master from the phrase.
    let (master_key, _new_wrapped_legacy, _new_kek_salt_hex_legacy) = recover_master_and_rewrap(
        &recovery_wrapped,
        recovery_mnemonic,
        new_password,
        current_params,
    )?;
    // Note: _new_wrapped_legacy / _new_kek_salt_hex_legacy are re-derived below
    // after we know db_key, so we can include all three in the final boot file.

    // 3. T6 — Phase 3 path vs legacy path:
    //
    //    Phase 3 (master_wrapped_db_key present):
    //      master → unwrap master_wrapped_db_key → db_key → open DB under db_key-derived.
    //    Legacy (pre-T5 vault, master_wrapped_db_key absent):
    //      DB is still master-derived → open under master-derived key (pre-Phase-3 behavior).
    //
    //    Self-verify happens before any state mutation.
    let db_path_str = db_path.to_string_lossy().into_owned();

    // Track whether we fell back to opening under the master key due to an
    // interrupted T3 migration.  When true, the final boot file write must
    // preserve migration_in_progress=true so the T3-resume arm fires on the
    // next password-unlock and finishes the rekey.
    let mut took_master_fallback = false;

    let (real_conn, content_keys_opt, db_key_opt) = if let Some(mwdk_hex) =
        boot.master_wrapped_db_key.as_deref()
    {
        // Phase 3 path: unwrap db_key from master_wrapped_db_key.
        //
        // GCM authentication here is the phrase-correctness self-verify: if the
        // phrase is wrong, unwrap_content_key fails and we reject before touching
        // any state.
        let mwdk_blob = hex::decode(mwdk_hex)
            .map_err(|e| format!("master_wrapped_db_key hex decode failed: {e}"))?;
        let db_key = unwrap_content_key(&master_key, &mwdk_blob)
            .map_err(|_| RECOVERY_PHRASE_DB_KEY_MISMATCH_ERROR.to_string())?;

        // Open real DB under db_key-derived SQLCipher key (self-verify).
        //
        // Crash window: if a T3 migration was interrupted (boot has
        // migration_in_progress=true), the on-disk DB may still be keyed under
        // derive_sqlcipher_key(master_key) while master_wrapped_db_key already
        // points to the new db_key.  In that case open_with_key(db_key-derived)
        // fails even though the phrase is correct.  Fall back to master-derived
        // so recovery succeeds; the interrupted migration resumes on the next
        // password-unlock via the existing T3-resume arm.
        let sqlcipher_key = derive_sqlcipher_key(&*db_key);
        let real_conn = match crate::db::open_with_key(&db_path_str, &sqlcipher_key) {
            Ok(c) => c,
            Err(_) if boot.migration_in_progress == Some(true) => {
                // Interrupted migration: DB is still master-keyed; open under master.
                log::warn!(
                    "recover_with_passphrase: open under db_key failed with \
                     migration_in_progress=true — falling back to master-keyed open; \
                     T3 migration will resume on next unlock"
                );
                took_master_fallback = true;
                let master_sqlcipher_key = derive_sqlcipher_key(&*master_key);
                crate::db::open_with_key(&db_path_str, &master_sqlcipher_key)
                    .map_err(|_| RECOVERY_PHRASE_MISMATCH_ERROR.to_string())?
            }
            Err(_) => {
                return Err(RECOVERY_PHRASE_MISMATCH_ERROR.to_string());
            }
        };

        // Decode the content-key list from the boot file (wrapped under master).
        let content_keys = if let Some(list_hex) = boot.wrapped_content_list.as_deref() {
            match decode_content_key_list(&master_key, list_hex) {
                Ok(keys) => Some(keys),
                Err(e) => {
                    log::warn!("recover_with_passphrase: content list decode failed: {e}; will use legacy set_key");
                    None
                }
            }
        } else {
            None
        };

        (real_conn, content_keys, Some(db_key))
    } else {
        // Legacy path: no master_wrapped_db_key → DB is still master-derived.
        let sqlcipher_key = derive_sqlcipher_key(&*master_key);
        let real_conn = crate::db::open_with_key(&db_path_str, &sqlcipher_key)
            .map_err(|_| RECOVERY_PHRASE_MISMATCH_ERROR.to_string())?;
        (real_conn, None, None)
    };

    // 4. Re-wrap master + db_key under the NEW password KEK (post-verify, pre-persist).
    let new_kek_salt = generate_encryption_salt();
    let new_kek_salt_hex = hex::encode(&new_kek_salt);
    let new_wrapped = wrap_key_with(&*master_key, new_password, &new_kek_salt, current_params)?;

    // Re-wrap db_key under the new KEK (if available).
    let new_wrapped_db_key_hex = if let Some(ref dk) = db_key_opt {
        let new_kek = crate::utils::encryption::derive_encryption_key_with(
            new_password,
            &new_kek_salt,
            current_params,
        )?;
        let blob = wrap_content_key(&new_kek, dk)?;
        Some(hex::encode(&blob))
    } else {
        None
    };

    // master_wrapped_db_key is unchanged (master is unchanged; db_key is unchanged).
    // Carry forward from boot file.
    let master_wrapped_db_key = boot.master_wrapped_db_key.clone();

    // Carry forward the content list (master-wrapped, unchanged).
    let wrapped_content_list = boot.wrapped_content_list.clone();

    // Re-encode the content list with the same master (unchanged master).
    // The boot already has the right encoded list; carry it forward.

    // 5. Commit: swap in the real connection, persist new key material +
    //    password hash atomically, rewrite the boot file (recovery slot carried
    //    forward), and load the key into state.
    //
    //    CRITICAL ordering: set_connection first (replaces placeholder), then
    //    write settings, then write boot file. If settings fail, the connection
    //    is already real (no rollback needed for the connection — the old boot
    //    file still has the old key and the DB is still valid). Boot file failure
    //    is also non-fatal: next unlock re-reads from DB settings.
    state.set_connection(real_conn)?;
    {
        let conn = state.lock()?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|e| format!("Failed to start transaction: {e}"))?;
        db::set_password_hash(&tx, new_password).map_err(|e| e.to_string())?;
        db::set_setting(&tx, db::WRAPPED_ENCRYPTION_KEY_KEY, &new_wrapped)
            .map_err(|e| e.to_string())?;
        db::set_setting(&tx, db::KEK_SALT_KEY, &new_kek_salt_hex).map_err(|e| e.to_string())?;
        tx.commit()
            .map_err(|e| format!("Failed to commit recovery transaction: {e}"))?;

        // Biometric Keychain item was bound to the old password — clear it.
        if let Err(e) = clear_biometric_setting(&conn) {
            log::warn!("recover_with_passphrase: failed to clear biometric setting: {e}");
        }
    }

    boot_file::save(
        &BootFile {
            mode: EncryptionMode::Password,
            // Recovery resets the password; the biometric Keychain item was
            // just cleared above (mirrors change_password), so os_kek is
            // invalidated here too even though it wraps the (unchanged)
            // master and would technically still decrypt correctly. Password
            // remains the guaranteed fallback (kek_salt/wrapped_key are
            // always written above), so this is never a lockout.
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            kek_salt: Some(new_kek_salt_hex),
            wrapped_key: Some(new_wrapped),
            os_kek_wrapped_master: None,
            // Master key unchanged — the recovery slot still wraps it; keep it.
            recovery_wrapped: Some(recovery_wrapped),
            // Content list is master-wrapped (master unchanged) — carry forward.
            wrapped_content_list,
            // db_key re-wrapped under new KEK (or None for legacy vaults).
            wrapped_db_key: new_wrapped_db_key_hex,
            // master_wrapped_db_key is unchanged (master unchanged) — carry forward.
            master_wrapped_db_key,
            // If we fell back to the master-keyed open due to an interrupted T3
            // migration, preserve the marker so the T3-resume arm fires on the next
            // password-unlock and finishes re-keying the DB.  Clearing it here would
            // cause the next unlock to skip T3-resume → permanently stuck.
            migration_in_progress: if took_master_fallback {
                Some(true)
            } else {
                None
            },
        },
        &boot_path,
    )
    .map_err(|e| format!("Failed to update boot file after recovery: {e}"))?;

    // The old password is gone for good now, and a rotation it could have
    // resumed with it. Best-effort: the vault is already recovered.
    if let Err(e) = abort_unresumable_rotation_after_recovery(
        state,
        &master_key,
        boot.wrapped_content_list.as_deref(),
    ) {
        log::warn!("recover_with_passphrase: could not end the unfinished rotation: {e}");
    }

    // 6. Load key into state.
    match (content_keys_opt, db_key_opt) {
        (Some(content_keys), Some(db_key)) => {
            // Phase 3: full content-key state.
            let latest = *content_keys
                .keys()
                .next_back()
                .ok_or_else(|| "content-key list is empty after recovery".to_string())?;
            key_state.set_content_state(
                content_keys,
                latest,
                db_key,
                Zeroizing::new(*master_key),
            )?;
        }
        _ => {
            // Legacy (pre-T5 vault): master IS the key.
            key_state.set_key(master_key)?;
        }
    }

    if let Err(e) = hooks.wipe_biometric_keychain() {
        log::warn!("recover_with_passphrase: failed to wipe biometric Keychain item: {e}");
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    recover_with_passphrase_post_unlock(state, now_ms);

    Ok(())
}

/// AI-audit retention purge after a successful phrase recovery. Extracted so
/// unit tests can drive it on a real conn without an `AppHandle` (the
/// `app:unlocked` emit stays in the command wrapper — `lib.rs` starts the
/// indexer from that event).
fn recover_with_passphrase_post_unlock(state: &AppState, now_ms: i64) {
    if let Err(e) = state.with_conn(|c| {
        crate::ai::audit::run_startup_retention_purge(c, now_ms).map_err(|e| e.to_string())
    }) {
        log::warn!("recover_with_passphrase: post-unlock retention purge failed: {e}");
    }
    if let Err(e) = state.with_conn(|c| {
        crate::ops::entries::purge_expired_trash_on_unlock(c, now_ms / 1000);
        Ok(())
    }) {
        log::warn!("trash: unlock retention sweep skipped: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn
    }

    /// Drives the post-success purge helper on a real conn. The full command
    /// (emit + purge) is covered by `test_support::mock_app`.
    #[test]
    fn recover_with_passphrase_post_unlock_purges_expired_audit_rows() {
        let conn = setup();
        let now_ms = 100 * 86_400_000i64;
        let old_ms = now_ms - 100 * 86_400_000;
        let recent_ms = now_ms - 86_400_000;
        let old_row = db::AiAuditLogInsert {
            created_at: old_ms,
            feature: "test".into(),
            operation: "chat".into(),
            provider_id: "p".into(),
            model_id: "m".into(),
            endpoint_host: "h".into(),
            endpoint_class: "remote".into(),
            payload_bytes: 1,
            latency_ms: 1,
            status: "ok".into(),
            error_code: None,
            tokens_in: None,
            tokens_out: None,
        };
        let recent_row = db::AiAuditLogInsert {
            created_at: recent_ms,
            ..old_row.clone()
        };
        db::insert_ai_audit_log(&conn, &old_row).unwrap();
        db::insert_ai_audit_log(&conn, &recent_row).unwrap();

        let state = AppState::new(conn);
        recover_with_passphrase_post_unlock(&state, now_ms);

        let remaining = state
            .with_conn(|c| {
                db::list_ai_audit_log(c, &db::AiAuditLogFilter::default(), 10, 0)
                    .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "only the expired audit row should be purged"
        );
        assert_eq!(remaining[0].created_at, recent_ms);
    }

    /// With no sync configured, the post-unlock maintenance also runs the
    /// 30-day Trash retention sweep (a sync cycle owns it otherwise).
    #[test]
    fn recover_with_passphrase_post_unlock_purges_due_trash_without_sync() {
        let conn = setup();
        let jid: String = conn
            .query_row("SELECT id FROM journals LIMIT 1", [], |r| r.get(0))
            .unwrap();
        let id = crate::ops::entries::create_entry_impl(
            &conn,
            &jid,
            Some("t"),
            Some("body"),
            None,
            1_700_000_000,
        )
        .unwrap()
        .id;
        let now_s = 200 * 86_400i64;
        db::queries::trash_entry(&conn, &id, now_s - 31 * 86_400).unwrap();
        // A prior sweep's watermark, so this one is live, not seed-only.
        db::set_setting(
            &conn,
            crate::ops::entries::TRASH_SWEEP_LAST_RUN_KEY,
            &(now_s - 60).to_string(),
        )
        .unwrap();

        let state = AppState::new(conn);
        recover_with_passphrase_post_unlock(&state, now_s * 1000);

        let row = state
            .with_conn(|c| db::get_entry(c, &id).map_err(|e| e.to_string()))
            .unwrap()
            .unwrap();
        assert!(row.is_deleted);
        assert_eq!(row.trashed_at, None, "due entry purged on unlock");
    }
}

//! Joining an existing cloud vault with the recovery phrase (onboarding and
//! force re-pair), and the offline "Forgot password" unwrap. Moved from the
//! desktop `commands/crypto.rs` (mobile M2a plan, task 1.4). The OS keystore
//! and the pending cloud session go through [`VaultPlatformHooks`].

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::utils::boot_file::BootFile;
use crate::utils::encryption::{
    derive_sqlcipher_key, derive_sync_key, encode_content_key_list, generate_encryption_salt,
    key_fingerprint, unwrap_content_key, wrap_content_key, wrap_key_with, KdfParams,
};

use super::{encode_hex, validate_password_length, VaultPlatformHooks};

/// The user-facing error for a recovery phrase that does not unwrap the
/// cloud vault's recovery slot.
pub const WRONG_RECOVERY_PHRASE_ERROR: &str =
    "Wrong recovery phrase. Check each word and try again.";

/// A re-pair while the journal is locked. Nothing was changed.
pub const RE_PAIR_LOCKED_ERROR: &str =
    "This journal is locked. Unlock it, then re-pair this device.";

/// A re-pair of a journal whose database is still on its master key (see
/// [`db_key_of_open_file`]). Nothing was changed.
pub const RE_PAIR_UNLOCK_AGAIN_ERROR: &str =
    "This journal has to be unlocked with its password once more before it can be re-paired. \
     Quit Memlore, unlock with your password, then re-pair this device.";

/// A join of a journal that has keys but no boot file. Nothing was changed.
pub const RE_PAIR_NO_BOOT_FILE_ERROR: &str =
    "The key file of this journal is missing, so this device cannot be re-paired. \
     Nothing was changed.";

/// A re-pair that failed while it saved the new keys, and could not put the old
/// boot file back. No entry is lost; only the NEW password opens the journal.
pub const RE_PAIR_NEW_PASSWORD_ERROR: &str =
    "The re-pair did not finish, and the old password could not be put back. Your new password \
     now opens this journal. Re-pair this device again.";

/// Validate the mnemonic against the cloud vault.
///
/// 1. Validate mnemonic syntax (24 words, valid BIP39 checksum).
/// 2. Read `_recovery.json` from Drive. Absent → vault corrupted.
/// 3. Derive `recovery_key` from mnemonic via HKDF.
/// 4. Unwrap `recovery_slot.wrapped_master` using `recovery_key`. Failure → wrong phrase.
/// 5. Read `_meta.json`; verify `key_fingerprint(master_key) == meta.master_fingerprint`.
#[doc(hidden)]
pub async fn onboard_validate_passphrase_inner<P: crate::sync::keyring_v2::KeyringV2Io>(
    provider: &P,
    mnemonic: &str,
) -> Result<(), String> {
    use crate::sync::keyring_v2::io as kio;
    use crate::utils::recovery;

    // 1. Validate mnemonic syntax.
    let parsed = recovery::validate_recovery_mnemonic(mnemonic)?;

    // 2. Read recovery slot.
    let recovery_slot = kio::read_recovery(provider)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            "Cloud vault is missing the recovery slot — vault may be corrupted".to_string()
        })?;

    // 3. Derive recovery key.
    let recovery_key = recovery::derive_recovery_key(&parsed);

    // 4. Unwrap master key using raw AES-256-GCM (no Argon2id — recovery_key is
    // already 32 bytes of strong HKDF output). The recovery slot was created as
    // AES-GCM(recovery_key, master_key) in begin_first_time_setup_inner.
    let master_key = unwrap_master_with_recovery_key(&recovery_slot.wrapped_master, &*recovery_key)
        .map_err(|_| WRONG_RECOVERY_PHRASE_ERROR.to_string())?;

    // 5. Verify fingerprint against meta.
    let meta = kio::read_meta(provider)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Cloud vault _meta.json is missing".to_string())?;

    let computed_fp = hex::encode(crate::utils::encryption::key_fingerprint(&*master_key));
    if computed_fp != meta.master_fingerprint {
        return Err(
            "Could not verify the cloud vault — the recovery phrase may not match this vault."
                .to_string(),
        );
    }

    Ok(())
}

/// Complete onboarding: derive master key, write device slot, PRAGMA rekey.
///
/// Returns the post-rekey `Connection`.
///
/// `session_id` mirrors the outer command parameter — see `onboard_complete`
/// docs for the full contract. `unlock_method` mirrors
/// `confirm_first_time_setup_inner`'s parameter of the same name — see
/// `resolve_unlock_method_with_os_kek`. `hooks` carries the platform side
/// effects: the OS keystore and the pending cloud session.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn onboard_complete_inner<P: crate::sync::keyring_v2::KeyringV2Io>(
    conn: rusqlite::Connection,
    key_state: &crate::EncryptionKeyState,
    provider: &P,
    mnemonic: &str,
    new_local_password: &str,
    device_name: &str,
    boot_path: Option<&Path>,
    session_id: Option<String>,
    unlock_method: Option<&str>,
    hooks: &dyn VaultPlatformHooks,
) -> Result<rusqlite::Connection, (rusqlite::Connection, String)> {
    use crate::sync::keyring_v2::io as kio;
    use crate::sync::keyring_v2::types::{DeviceSlotV2, KEYRING_V2_VERSION};
    use crate::utils::recovery;

    let (initial_control, initial_control_revision) =
        match crate::sync::recovery::read_versioned_sync_control(provider).await {
            Ok((control, revision)) if control.recovery_lease.is_none() => (control, revision),
            Ok(_) => return Err((
                conn,
                "An authoritative recovery is active on this cloud vault; retry after it finishes."
                    .to_string(),
            )),
            Err(error) => return Err((conn, format!("Cloud recovery control: {error}"))),
        };
    provider.configure_recovery_fence(initial_control.recovery_generation, None);

    // 0. Declare the pending session binding — consumed just before first DB
    //    write (step 4) so transient network / AES failures (steps 1-3) leave
    //    the session intact for a user retry, matching the behaviour of
    //    confirm_first_time_setup_inner.

    // 1. Re-derive master key (stateless — avoids in-memory stash).
    let parsed = match recovery::validate_recovery_mnemonic(mnemonic) {
        Ok(p) => p,
        Err(e) => return Err((conn, format!("mnemonic: {e}"))),
    };

    let recovery_slot = match kio::read_recovery(provider).await {
        Ok(Some(slot)) => slot,
        Ok(None) => return Err((conn, "Cloud vault is missing the recovery slot".to_string())),
        Err(e) => return Err((conn, e.to_string())),
    };

    let recovery_key = recovery::derive_recovery_key(&parsed);

    // Raw AES-256-GCM unwrap — no Argon2id, recovery_key is already HKDF output.
    let master_key =
        match unwrap_master_with_recovery_key(&recovery_slot.wrapped_master, &*recovery_key) {
            Ok(k) => k,
            Err(_) => return Err((conn, WRONG_RECOVERY_PHRASE_ERROR.to_string())),
        };

    let meta = match kio::read_meta(provider).await {
        Ok(Some(m)) => m,
        Ok(None) => return Err((conn, "Cloud vault _meta.json is missing".to_string())),
        Err(e) => return Err((conn, e.to_string())),
    };
    if meta.recovery_generation != initial_control.recovery_generation {
        return Err((
            conn,
            format!(
                "Recovery generation mismatch: control={}, keyring_meta={}",
                initial_control.recovery_generation, meta.recovery_generation
            ),
        ));
    }

    let computed_fp = hex::encode(crate::utils::encryption::key_fingerprint(&*master_key));
    if computed_fp != meta.master_fingerprint {
        return Err((
            conn,
            "Could not verify the cloud vault — the recovery phrase may not match this vault."
                .to_string(),
        ));
    }

    // 2. Derive new device KEK.
    let kek_salt = generate_encryption_salt();
    let kek_salt_hex = hex::encode(&kek_salt);

    // Wrap master_key with Argon2id(new_local_password, kek_salt).
    //
    // A freshly onboarded device has no prior KDF preset to inherit (the preset
    // is per-device and not stored in the cloud keyring). Default to FAST — the
    // app default for new key material (matches first-time setup). Using the
    // self-describing format keeps the displayed strength consistent with the
    // choice instead of silently reporting High.
    let wrapped_master_hex =
        match wrap_key_with(&*master_key, new_local_password, &kek_salt, KdfParams::FAST) {
            Ok(hex) => hex,
            Err(e) => return Err((conn, format!("wrap_key failed: {e}"))),
        };

    // 3. Get device_id (create if not exists).
    let device_id = match db::get_or_create_device_id(&conn) {
        Ok(id) => id,
        Err(e) => return Err((conn, e.to_string())),
    };

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let master_fingerprint = hex::encode(crate::utils::encryption::key_fingerprint(&*master_key));

    // Phase 3 T1 (joiner path): derive the content-key list and per-device db_key.
    //
    // Try to read `_content.json` from the cloud. Present (Phase 5+ vault):
    //   decode the entries, unwrap each content key with master_key.
    // Absent (pre-Phase-5 vault or bootstrap): fall back to v1=master_key seed,
    //   which matches what existing cloud entries were encrypted under.
    //   This fallback does NOT set NEEDS_CLOUD_CONTENT_MIGRATION (that flag is
    //   for migrating an existing CREATOR install whose cloud _content.json is
    //   absent; a joining device doesn't own the migration decision).
    //
    // In both cases generate a fresh local db_key (never published to cloud).
    let (joiner_content_keys, joiner_latest_epoch, joiner_encoded_list) = {
        match kio::read_content(provider).await {
            Ok(Some(cloud_list)) => {
                // Cloud _content.json present but empty entries is invalid: we cannot
                // determine which keys are in use, and the `.expect("latest_epoch must
                // be in map")` below would panic on cloud-supplied data. Reject early.
                if cloud_list.entries.is_empty() {
                    return Err((
                        conn,
                        "onboard_complete: _content.json has no entries — \
                         the file appears corrupt or was tampered with; please contact \
                         the vault owner to republish their keyring"
                            .to_string(),
                    ));
                }
                // Unwrap each entry with master_key.
                let mut map: std::collections::BTreeMap<u32, Zeroizing<[u8; 32]>> =
                    std::collections::BTreeMap::new();
                for entry in &cloud_list.entries {
                    let blob = match hex::decode(&entry.wrapped_content) {
                        Ok(b) => b,
                        Err(e) => {
                            return Err((
                                conn,
                                format!(
                                    "onboard_complete: _content.json entry epoch={} \
                                     wrapped_content hex decode failed: {e}",
                                    entry.epoch
                                ),
                            ))
                        }
                    };
                    let key = match unwrap_content_key(&master_key, &blob) {
                        Ok(k) => k,
                        Err(e) => {
                            return Err((
                                conn,
                                format!(
                                    "onboard_complete: unwrap content key epoch={} \
                                     failed: {e}",
                                    entry.epoch
                                ),
                            ))
                        }
                    };
                    // Cross-check: the unwrapped key must produce the same fingerprint
                    // as the creator wrote in content_fingerprint.  A mismatch means
                    // the list is corrupt or was written by a different master key —
                    // fail loudly rather than silently using the wrong key.
                    let computed_fp = hex::encode(key_fingerprint(&*derive_sync_key(&*key)));
                    if computed_fp != entry.content_fingerprint {
                        return Err((
                            conn,
                            format!(
                                "onboard_complete: content key fingerprint mismatch at \
                                 epoch={} (expected {}, computed {})",
                                entry.epoch, entry.content_fingerprint, computed_fp
                            ),
                        ));
                    }
                    map.insert(entry.epoch, key);
                }
                let latest = cloud_list.latest_epoch;
                // Re-encode in our compact local codec under master_key for storage.
                let encoded = match encode_content_key_list(&master_key, &map) {
                    Ok(s) => s,
                    Err(e) => return Err((conn, format!("encode_content_key_list failed: {e}"))),
                };
                log::info!(
                    "onboard_complete: loaded content-key list from cloud \
                     ({} epochs, latest={latest})",
                    map.len()
                );
                (map, latest, encoded)
            }
            Ok(None) => {
                // _content.json absent — vault pre-dates Phase 5.
                // Seed with v1=master_key so existing cloud entries remain decryptable.
                // Do NOT set NEEDS_CLOUD_CONTENT_MIGRATION here — only the creator
                // (or T3 migration) sets that flag.
                let mut map: std::collections::BTreeMap<u32, Zeroizing<[u8; 32]>> =
                    std::collections::BTreeMap::new();
                map.insert(1u32, Zeroizing::new(*master_key));
                let encoded = match encode_content_key_list(&master_key, &map) {
                    Ok(s) => s,
                    Err(e) => return Err((conn, format!("encode_content_key_list failed: {e}"))),
                };
                log::info!(
                    "onboard_complete: _content.json absent — seeding v1=master \
                     (pre-Phase-5 vault)"
                );
                (map, 1u32, encoded)
            }
            Err(e) => {
                // Transient cloud read failure (network blip, 5xx, I/O error).
                //
                // IMPORTANT: Err ≠ absent.  Ok(None) means the file genuinely does not
                // exist (legacy pre-Phase-5 vault) and v1=master is correct.  An Err
                // here means we could not determine whether _content.json exists, so we
                // must NOT assume it is absent.  Falling back to v1=master on a vault
                // that actually has a random v1 content key would silently succeed with
                // the wrong key — every entry decryption would fail with no error.
                // Propagate so the user retries when the transient condition clears.
                return Err((
                    conn,
                    format!(
                        "onboard_complete: failed to read _content.json from cloud ({e}); \
                         please retry"
                    ),
                ));
            }
        }
    };

    // The other devices of the vault, for the local device list. Read before
    // the first local write: nothing waits for the cloud inside the transaction.
    let cloud_slots = kio::list_device_slots(provider).await;

    // A device that already has a vault (re-pair) keeps its db_key, as a
    // rotation and a password change do: the database is not re-keyed, so the
    // boot file before this join and the one after it both open it, whatever
    // fails or wherever the app dies. `Some` = the boot file to go back to.
    let old_vault_boot = match boot_path.map(crate::utils::boot_file::load).transpose() {
        Ok(boot) => boot.filter(|b| b.mode == db::EncryptionMode::Password),
        Err(e) => return Err((conn, format!("onboard_complete: {e}"))),
    };
    let is_re_pair = old_vault_boot.is_some();
    // No boot file means a fresh install, whose database is on the bootstrap key
    // and has no entry (entries need a loaded key). A journal with keys must not
    // take that path: it re-keys, and gives the key up when a step fails.
    if boot_path.is_some() && !is_re_pair {
        let has_keys = key_state.is_initialized().and_then(|loaded| {
            let mode = db::get_encryption_mode(&conn).map_err(|e| e.to_string())?;
            Ok(loaded || mode == db::EncryptionMode::Password)
        });
        match has_keys {
            Ok(false) => {}
            Ok(true) => return Err((conn, RE_PAIR_NO_BOOT_FILE_ERROR.to_string())),
            Err(e) => return Err((conn, e)),
        }
    }
    let joiner_db_key = if is_re_pair {
        match db_key_of_open_file(&conn, key_state) {
            Ok(key) => key,
            Err(e) => return Err((conn, e)),
        }
    } else {
        // Generate a per-device random db_key (never published to cloud).
        let mut key = Zeroizing::new([0u8; 32]);
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, key.as_mut());
        key
    };

    // Wrap db_key under the password KEK.
    let joiner_kek = match crate::utils::encryption::derive_encryption_key_with(
        new_local_password,
        &kek_salt,
        KdfParams::FAST,
    ) {
        Ok(k) => k,
        Err(e) => return Err((conn, format!("derive KEK for db_key wrap failed: {e}"))),
    };
    let joiner_wrapped_db_key_hex = match wrap_content_key(&*joiner_kek, &*joiner_db_key) {
        Ok(blob) => hex::encode(&blob),
        Err(e) => return Err((conn, format!("wrap db_key failed: {e}"))),
    };
    // T5: also wrap joiner_db_key under master_key for recover/biometric paths.
    let joiner_master_wrapped_db_key_hex = match wrap_content_key(&master_key, &*joiner_db_key) {
        Ok(blob) => hex::encode(&blob),
        Err(e) => return Err((conn, format!("wrap master_wrapped_db_key failed: {e}"))),
    };

    // Cloud fingerprint is key_fingerprint(derive_sync_key(latest_content_key)).
    let joiner_cloud_fp_hex = {
        let latest_key = match joiner_content_keys.get(&joiner_latest_epoch) {
            Some(k) => k,
            None => {
                return Err((
                    conn,
                    format!(
                        "onboard_complete: _content.json latest_epoch={} not found in \
                         decoded key map — the file is corrupt or was tampered with",
                        joiner_latest_epoch
                    ),
                ))
            }
        };
        hex::encode(key_fingerprint(&*derive_sync_key(latest_key)))
    };

    // 4a. Rollback closure — undoes the committed DB writes if the boot file or
    //     PRAGMA rekey of a FIRST-TIME join fails. Never for a device that has a
    //     vault: it deletes settings instead of restoring them.
    let rollback_settings = |conn: &rusqlite::Connection, device_id: &str| {
        log::warn!("onboard_complete: rekey failed, rolling back settings");
        let _ = db::delete_setting(conn, db::WRAPPED_ENCRYPTION_KEY_KEY);
        let _ = db::delete_setting(conn, db::KEK_SALT_KEY);
        let _ = db::delete_setting(conn, "password_hash");
        let _ = db::set_encryption_mode(conn, db::EncryptionMode::Unset);
        let _ = db::delete_setting(conn, db::KEYRING_V2_LOCAL_EPOCH);
        let _ = db::delete_setting(conn, db::CLOUD_MASTER_FINGERPRINT);
        let _ = db::delete_setting(conn, db::RECOVERY_PASSPHRASE_CREATED_AT);
        let _ = db::delete_setting(conn, db::RECOVERY_WRAPPED_MASTER_KEY);
        // Phase 3 T1: also roll back content-key settings.
        let _ = db::delete_setting(conn, db::WRAPPED_CONTENT_LIST);
        let _ = db::delete_setting(conn, db::CONTENT_KEY_EPOCH);
        let _ = db::delete_setting(conn, db::CLOUD_CONTENT_FINGERPRINT);
        // Paired with `cleanup_os_kek` on every failure path below, so the
        // Keychain item and this setting are rolled back together — otherwise
        // a boot-file failure after an os_kek join would leave the setting
        // reading `true` with the Keychain item already removed.
        let _ = db::delete_setting(conn, super::BIOMETRIC_ENABLED_SETTING);
        let _ = conn.execute("DELETE FROM devices WHERE device_id = ?1", [device_id]);
    };

    // Resolve the unlock method before the first settings write, as setup does:
    // a dismissed keyring prompt must leave the DB as it was. Do not undo with
    // `rollback_settings` instead: on a device that has a vault it would delete
    // that vault's settings. With no explicit request this is `(Password, None)`
    // and never touches the OS keystore.
    let (resolved_unlock_method, os_kek_wrapped_master_hex) =
        match super::setup::resolve_unlock_method_with_os_kek(unlock_method, &master_key, hooks) {
            Ok(v) => v,
            Err(e) => return Err((conn, e)),
        };
    // For every early return until the boot file, which then holds the wrap, is
    // committed with the rekey.
    let cleanup_os_kek = || {
        if os_kek_wrapped_master_hex.is_some() {
            let _ = hooks.remove_os_kek();
        }
    };

    // Write all settings to DB, in one transaction: a join that fails before
    // its COMMIT leaves every row as it was.
    // Helper macro: on error, roll back, remove the os_kek and return
    // Err((conn, msg)).
    macro_rules! db_write {
        ($expr:expr) => {
            if let Err(e) = $expr {
                let _ = conn.execute_batch("ROLLBACK");
                cleanup_os_kek();
                return Err((conn, e.to_string()));
            }
        };
    }

    db_write!(conn.execute_batch("BEGIN IMMEDIATE"));
    db_write!(db::set_setting(
        &conn,
        db::WRAPPED_ENCRYPTION_KEY_KEY,
        &wrapped_master_hex
    ));
    db_write!(db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex));
    db_write!(db::set_password_hash(&conn, new_local_password));
    db_write!(db::set_encryption_mode(&conn, db::EncryptionMode::Password));
    db_write!(db::set_setting(
        &conn,
        db::KEYRING_V2_LOCAL_EPOCH,
        &meta.epoch.to_string()
    ));
    db_write!(db::set_setting(
        &conn,
        db::CLOUD_MASTER_FINGERPRINT,
        &master_fingerprint
    ));
    // Persist the VAULT creation time from the cloud meta so any later keyring
    // republish from this peer (e.g. the keyring_dirty retry) writes the correct
    // `created_at` into `_recovery.json` / `_meta.json` instead of the `0`
    // fallback. The vault-creator path seeds this from its own `now_secs`; a
    // peer inherits it from the cloud meta it just validated against.
    db_write!(db::set_setting(
        &conn,
        db::RECOVERY_PASSPHRASE_CREATED_AT,
        &meta.created_at.to_string()
    ));
    // Persist recovery_wrapped so delayed Drive connect can publish if needed.
    db_write!(db::set_setting(
        &conn,
        db::RECOVERY_WRAPPED_MASTER_KEY,
        &recovery_slot.wrapped_master
    ));

    // Phase 3 T1 (joiner): persist the content-key list and epoch.
    db_write!(db::set_setting(
        &conn,
        db::WRAPPED_CONTENT_LIST,
        &joiner_encoded_list
    ));
    db_write!(db::set_setting(
        &conn,
        db::CONTENT_KEY_EPOCH,
        &joiner_latest_epoch.to_string()
    ));
    db_write!(db::set_setting(
        &conn,
        db::CLOUD_CONTENT_FINGERPRINT,
        &joiner_cloud_fp_hex
    ));

    // Upsert this device row (is_current = true).
    db_write!(db::upsert_device(
        &conn,
        &db::DeviceRow {
            device_id: device_id.clone(),
            name: device_name.to_string(),
            created_at: now_secs,
            last_seen_at: now_secs,
            is_current: true,
            is_revoked: false,
        }
    ));
    // Not `set_current_device`: it opens a transaction of its own.
    db_write!(conn.execute(
        "UPDATE devices SET is_current = 0 WHERE device_id <> ?1",
        [&device_id]
    ));

    // Also insert other known device slots from Drive as non-current rows,
    // then prune local rows absent from the cloud listing so stale/revoked
    // peers don't accumulate on this machine.
    match cloud_slots {
        Ok(slots) => {
            for slot in &slots {
                if slot.device_id == device_id {
                    continue; // Skip this device — already inserted above.
                }
                let _ = db::upsert_device(
                    &conn,
                    &db::DeviceRow {
                        device_id: slot.device_id.clone(),
                        name: slot.name.clone(),
                        created_at: slot.created_at,
                        last_seen_at: slot.last_seen_at,
                        is_current: false,
                        is_revoked: false,
                    },
                );
            }
            // Converge: drop any non-current local row absent from cloud.
            // The current device (device_id, is_current=1) is always kept.
            let keep_ids: Vec<String> = slots.iter().map(|s| s.device_id.clone()).collect();
            if let Err(e) = db::prune_devices_not_in(&conn, &keep_ids) {
                log::warn!("onboard_complete: prune_devices_not_in failed ({e}), continuing");
            }
        }
        Err(e) => {
            log::warn!("onboard_complete: list_device_slots failed ({e}), continuing");
        }
    }

    // Mirror the resolved unlock method into `biometric_unlock_enabled` — the
    // setting every management surface reads. `enable_biometric_unlock` is the
    // only other writer and join never calls it, so without this an os_kek
    // chosen here would wrap the master invisibly and unmanageably. Rolled
    // back together with `cleanup_os_kek`, so the Keychain and the setting can
    // never disagree in either direction.
    db_write!(hooks.sync_biometric_setting_for_unlock_method(&conn, resolved_unlock_method));

    let new_boot = BootFile {
        mode: db::EncryptionMode::Password,
        unlock_method: resolved_unlock_method,
        kek_salt: Some(kek_salt_hex.clone()),
        wrapped_key: Some(wrapped_master_hex.clone()),
        os_kek_wrapped_master: os_kek_wrapped_master_hex.clone(),
        // Persist the recovery slot locally so this device can later
        // reset a forgotten password offline via the recovery phrase.
        recovery_wrapped: Some(recovery_slot.wrapped_master.clone()),
        wrapped_content_list: Some(joiner_encoded_list.clone()),
        wrapped_db_key: Some(joiner_wrapped_db_key_hex.clone()),
        master_wrapped_db_key: Some(joiner_master_wrapped_db_key_hex),
        migration_in_progress: None,
    };

    // 5. Write the boot file (production path only).
    if let (Some(bp), Some(old_boot)) = (boot_path, old_vault_boot) {
        // Re-pair: the boot file first, then the COMMIT. If the app dies
        // between the two, the new password opens the database, whose settings
        // still hold the old vault's fingerprint and the re-pair flag, so the
        // app asks for the re-pair again.
        db_write!(crate::utils::boot_file::save(&new_boot, bp));
        if let Err(e) = conn.execute_batch("COMMIT") {
            let _ = conn.execute_batch("ROLLBACK");
            cleanup_os_kek();
            if let Err(restore) = crate::utils::boot_file::save(&old_boot, bp) {
                // Nothing is lost: both boot files hold the database's key.
                log::error!(
                    "onboard_complete: COMMIT failed ({e}), old boot file not restored ({restore})"
                );
                return Err((conn, RE_PAIR_NEW_PASSWORD_ERROR.to_string()));
            }
            return Err((conn, format!("Failed to save the new keys: {e}")));
        }
    } else {
        db_write!(conn.execute_batch("COMMIT"));
    }

    // First-time join: boot file + PRAGMA rekey from the bootstrap key.
    // Phase 3 T1: rekey DB to db_key-derived (not master-derived).
    if let Some(bp) = boot_path.filter(|_| !is_re_pair) {
        let sqlcipher_key = derive_sqlcipher_key(&*joiner_db_key);
        if let Err(e) = crate::utils::boot_file::save(&new_boot, bp) {
            rollback_settings(&conn, &device_id);
            cleanup_os_kek();
            // rollback borrow ends here; now we can move conn into the Err tuple.
            return Err((conn, format!("Failed to write boot file: {e}")));
        }

        let pre_rekey = conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .and_then(|_| conn.pragma_update(None, "journal_mode", "DELETE"));
        if let Err(e) = pre_rekey {
            rollback_settings(&conn, &device_id);
            let _ = crate::utils::boot_file::save(&BootFile::default(), bp);
            cleanup_os_kek();
            // rollback + boot_file borrows end here; now move conn.
            return Err((conn, format!("Pre-rekey WAL flush failed: {e}")));
        }
        if let Err(e) = conn.pragma_update(
            None,
            "rekey",
            format!("x'{}'", hex::encode(&*sqlcipher_key)),
        ) {
            rollback_settings(&conn, &device_id);
            let _ = crate::utils::boot_file::save(&BootFile::default(), bp);
            cleanup_os_kek();
            // rollback + boot_file borrows end here; now move conn.
            return Err((conn, format!("PRAGMA rekey failed: {e}")));
        }
    }

    // 6. Load key into state.
    // Phase 3 T1: use set_content_state with the full content-key list.
    // Not after a lock that came during a re-pair: nothing below needs the keys.
    let master = Zeroizing::new(*master_key);
    let (keys, latest) = (joiner_content_keys, joiner_latest_epoch);
    let loaded = if is_re_pair {
        key_state
            .replace_content_state(keys, latest, joiner_db_key, master)
            .map(|_| ())
    } else {
        key_state.set_content_state(keys, latest, joiner_db_key, master)
    };
    if let Err(e) = loaded {
        return Err((conn, e));
    }

    // 7. TOCTOU guard, then upload this device's slot + meta bump.
    //
    // `meta` was snapshotted at the top of this function, and the two cloud
    // writes below are unconditional overwrites — Drive has no CAS. If a peer
    // rotated the vault while the user was typing the phrase, the master key
    // validated in step 1 is already stale: writing our slot back would
    // recreate a slot the rotation removed, and the meta bump would roll
    // `_meta.json` back to the pre-rotation fingerprint/epoch. Re-read and
    // abort instead — the caller keeps the force-re-pair guard in place and the
    // user retries with the vault's CURRENT phrase. (This device already has
    // the new keys and the new password at this point; a retried re-pair
    // simply replaces them again.)
    // `content_epoch` is compared too: a content-key rotation/migration that
    // bumps only the content epoch invalidates the content-key list decoded in
    // step 3, and writing the old snapshot back would roll the cloud's
    // content history down.
    let current_meta = match kio::read_meta(provider).await {
        Ok(Some(current)) => {
            if current.master_fingerprint != meta.master_fingerprint
                || current.epoch != meta.epoch
                || current.content_epoch != meta.content_epoch
            {
                return Err((
                    conn,
                    "The cloud vault was rotated by another device while re-pairing. \
                     Please retry with the vault's current recovery phrase."
                        .to_string(),
                ));
            }
            current
        }
        Ok(None) => {
            return Err((
                conn,
                "The cloud vault _meta.json disappeared while re-pairing; please retry."
                    .to_string(),
            ));
        }
        Err(e) => {
            return Err((
                conn,
                format!(
                    "Could not re-verify the cloud vault before publishing ({e}); please retry."
                ),
            ));
        }
    };
    let (control, control_revision) =
        match crate::sync::recovery::read_versioned_sync_control(provider).await {
            Ok((control, revision)) if control.recovery_lease.is_none() => (control, revision),
            Ok(_) => {
                return Err((
                    conn,
                    "An authoritative recovery started while re-pairing; retry after it finishes."
                        .to_string(),
                ))
            }
            Err(error) => return Err((conn, error.to_string())),
        };
    if control != initial_control || control_revision != initial_control_revision {
        return Err((
            conn,
            "Cloud recovery control changed while re-pairing; please retry.".to_string(),
        ));
    }
    if current_meta.recovery_generation != control.recovery_generation {
        return Err((
            conn,
            "Cloud keyring generation changed while re-pairing; please retry.".to_string(),
        ));
    }
    if control.recovery_generation > 0 {
        if let Err(e) = db::set_sync_recovery_generation(&conn, control.recovery_generation) {
            return Err((conn, e.to_string()));
        }
    }
    // Re-pair keeps local journal data (and thus any prior `sync_push_state`
    // rows) but adopts the cloud write namespace (`generations/g-N/...`).
    // Stale surface hashes would make hash-gate skip publishing into the new
    // namespace; re-arm Automatic reconcile so DeviceRoot self-heal can run.
    if let Err(e) = crate::sync::engine::invalidate_surface_push_state(&conn) {
        return Err((conn, e.to_string()));
    }
    provider.configure_recovery_fence(control.recovery_generation, None);

    let device_slot = DeviceSlotV2 {
        version: KEYRING_V2_VERSION,
        device_id: device_id.clone(),
        name: device_name.to_string(),
        created_at: now_secs,
        last_seen_at: now_secs,
    };
    match kio::write_device_slot(provider, &device_slot).await {
        Ok(()) => {
            log::info!("onboard_complete: device slot uploaded for {device_id}");
        }
        Err(e) => {
            log::warn!("onboard_complete: device slot upload failed ({e}), setting keyring_dirty");
            let _ = db::set_setting(&conn, db::KEYRING_DIRTY_KEY, "1");
        }
    }

    // 8. Bump _meta.json.updated_at (best-effort — epoch unchanged). Built
    //    from `current_meta` (the freshly re-read copy), NOT the validation
    //    snapshot, so any field the guard does not compare can never be
    //    rolled back by this write.
    let updated_meta = crate::sync::keyring_v2::types::KeyringMetaV2 {
        updated_at: now_secs,
        ..current_meta
    };
    if let Err(e) = kio::write_meta(provider, &updated_meta).await {
        log::warn!("onboard_complete: _meta.json updated_at bump failed ({e})");
    }

    // 9. Consume pending Drive session + persist sync settings — AFTER rekey.
    //    Consume happens HERE (not before mode-flip) so any rollback from a
    //    boot-file / PRAGMA-rekey failure does NOT burn the pending session.
    //    By this point all user-correctable failures (wrong recovery phrase,
    //    transient cloud reads, fingerprint mismatch) are behind us — only
    //    pure I/O remains and rekey already succeeded.
    //
    //    If session_id is supplied but the pending entry is gone (TTL expired
    //    during user typing, app restart between rekey and this branch), treat
    //    as best-effort skip — same as a persist failure: user lands in
    //    password mode without Drive; they reconnect from Settings → Sync.
    //    Returning PENDING_DRIVE_SESSION_EXPIRED here is no longer possible —
    //    the DB is already committed to Password mode.
    if let Some(sid) = session_id {
        match hooks.consume_pending_cloud_session(&conn, &sid) {
            Some(Ok(())) => {}
            Some(Err(e)) => {
                log::warn!("onboard_complete: persist_connect_settings failed (non-fatal): {e}");
            }
            None => {
                log::warn!(
                    "onboard_complete: pending Drive session expired or missing for session_id; \
                     user will need to reconnect Drive from Settings → Sync"
                );
            }
        }
    }

    // 10. Remove the placeholder default "My Journal" if it is the SOLE
    //     journal in the DB AND has zero entries.
    //
    //     Why: schema migration unconditionally seeds a default journal so
    //     fresh installs are usable. But the Card-3 onboarding flow joins
    //     an existing V2 cloud vault; the user's real journals will arrive
    //     on the next sync. Without this cleanup, the picker would show
    //     the user's cloud journals AND a stray empty "My Journal" that
    //     never existed on the originating device.
    //
    //     Guard: only drop if it is the unique journal AND has no entries.
    //     This is defensive — never destroys a journal a user has written
    //     into, even in the unlikely offline-then-onboard scenario.
    if let Err(e) = remove_default_journal_if_unused(&conn) {
        log::warn!("onboard_complete: default-journal cleanup failed (non-fatal): {e}");
    }

    Ok(conn)
}

/// The db_key that opens the database file of `conn`, proven by opening the
/// file with it a second time: the caller is about to make the boot file its
/// only holder.
///
/// Refuses a file on a key derived from the MASTER. That is the one-time T3
/// migration not done yet: after a phrase recovery in the same session the file
/// is still on the master's key (`vault/recover.rs`), and the key state holds
/// the master itself or a db_key the file does not have yet. Keeping the master
/// as the db_key would store it under another vault's master. The next unlock
/// with the password finishes the migration.
fn db_key_of_open_file(
    conn: &rusqlite::Connection,
    key_state: &crate::EncryptionKeyState,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let path = conn
        .path()
        .filter(|p| !p.is_empty())
        .ok_or(RE_PAIR_LOCKED_ERROR)?;
    let opens = |key: &[u8; 32]| -> rusqlite::Result<()> {
        let probe = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let hex = Zeroizing::new(hex::encode(&*derive_sqlcipher_key(key)));
        probe.pragma_update(None, "key", format!("x'{}'", *hex))?;
        probe.query_row("SELECT count(*) FROM settings", [], |_| Ok(()))
    };
    let db_key = key_state
        .with_db_key(|k| Ok(Zeroizing::new(*k)))
        .map_err(|_| RE_PAIR_LOCKED_ERROR)?;
    let master = key_state
        .with_master(|k| Ok(Zeroizing::new(*k)))
        .map_err(|_| RE_PAIR_LOCKED_ERROR)?;
    if *db_key == *master {
        return Err(RE_PAIR_UNLOCK_AGAIN_ERROR.to_string());
    }
    let Err(error) = opens(&db_key) else {
        return Ok(db_key);
    };
    if opens(&master).is_ok() {
        return Err(RE_PAIR_UNLOCK_AGAIN_ERROR.to_string());
    }
    Err(format!(
        "onboard_complete: could not confirm this device's database key ({error}); \
         nothing was changed, please retry"
    ))
}

/// Drop the schema-seeded placeholder "My Journal" if and only if it is the
/// sole journal in the DB and has no entries attached. Used by
/// `onboard_complete_inner` after joining an existing cloud vault — the
/// real journals will arrive on the next sync.
#[doc(hidden)]
pub fn remove_default_journal_if_unused(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let journals = db::list_journals(conn, None)?;
    if journals.len() != 1 {
        return Ok(());
    }
    let journal = &journals[0];
    let entry_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM entries WHERE journal_id = ?1",
        rusqlite::params![&journal.id],
        |row| row.get(0),
    )?;
    if entry_count > 0 {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM journals WHERE id = ?1",
        rusqlite::params![&journal.id],
    )?;
    Ok(())
}

/// Unwrap a master key using the 32-byte raw recovery key (AES-256-GCM,
/// no Argon2id step — the recovery key is already strong HKDF output).
///
/// `wrapped_hex` is the hex-encoded `nonce || ciphertext || tag` blob.
#[doc(hidden)]
pub fn unwrap_master_with_recovery_key(
    wrapped_hex: &str,
    recovery_key: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, String> {
    use crate::utils::encryption::KEY_SIZE;
    let blob = hex::decode(wrapped_hex).map_err(|e| format!("Invalid wrapped hex: {e}"))?;
    let plaintext = Zeroizing::new(
        crate::utils::encryption::decrypt_data(recovery_key, &blob)
            .map_err(|_| "AES-GCM tag check failed".to_string())?,
    );
    if plaintext.len() != KEY_SIZE {
        return Err(format!(
            "Unwrapped key has wrong size: expected {KEY_SIZE}, got {}",
            plaintext.len()
        ));
    }
    let mut key = Zeroizing::new([0u8; KEY_SIZE]);
    key.copy_from_slice(&plaintext);
    Ok(key)
}

/// Unwrap the master key from a boot-file recovery slot using the 24-word
/// recovery phrase, then re-wrap it under a fresh password KEK.
///
/// Pure (no Tauri state) so it is unit-testable. Returns the verified master
/// key plus the new wrapping material the caller persists. Does NOT touch the
/// DB or boot file — the caller commits those after this succeeds AND after it
/// has independently verified the master key opens the real DB.
///
/// A wrong recovery phrase fails at the AES-GCM tag check inside
/// `unwrap_master_with_recovery_key`, surfaced as a generic error so we do not
/// leak whether the phrase or the slot was at fault.
#[doc(hidden)]
pub fn recover_master_and_rewrap(
    recovery_wrapped_hex: &str,
    mnemonic: &str,
    new_password: &str,
    params: KdfParams,
) -> Result<(Zeroizing<[u8; 32]>, String, String), String> {
    validate_password_length(new_password)?;

    let parsed = crate::utils::recovery::validate_recovery_mnemonic(mnemonic)?;
    let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
    let master_key = unwrap_master_with_recovery_key(recovery_wrapped_hex, &recovery_key)
        .map_err(|_| super::recover::RECOVERY_PHRASE_MISMATCH_ERROR.to_string())?;

    // Wrap the recovered master under a fresh password KEK, preserving the
    // vault's KDF strength (`params`, derived by the caller from the existing
    // boot-file blob) so a password recovery does not silently change it.
    let kek_salt = generate_encryption_salt();
    let new_wrapped = wrap_key_with(&master_key, new_password, &kek_salt, params)
        .map_err(|e| format!("wrap_key failed: {e}"))?;
    let new_kek_salt_hex = encode_hex(&kek_salt);

    Ok((master_key, new_wrapped, new_kek_salt_hex))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use crate::vault::biometric::FakeKeystoreHooks;
    use crate::vault::setup::{
        begin_first_time_setup_inner, confirm_first_time_setup_inner, V2KeyringPublishContext,
    };
    use crate::EncryptionKeyState;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn
    }

    /// Seed a complete V2 vault using `begin_first_time_setup_inner` +
    /// `confirm_first_time_setup_inner`. Returns `(conn, mnemonic_phrase,
    /// publish_ctx)`.
    fn seed_v2_vault(
        password: &str,
        device_name: &str,
    ) -> (Connection, String, V2KeyringPublishContext) {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, password, device_name, KdfParams::FAST).unwrap();
        let mnemonic_phrase = handle.mnemonic.join(" ");
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();
        let key_state = EncryptionKeyState::new();
        let (conn, pub_ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused_onboard.db"),
            None,
            None,
            None,
            &FakeKeystoreHooks::default(),
        )
        .expect("confirm must succeed");
        (conn, mnemonic_phrase, pub_ctx)
    }

    /// Seed the in-memory provider with a real V2 keyring (all three files)
    /// from the publish context of `seed_v2_vault`, plus the sync control.
    ///
    /// The desktop fixture runs `publish_v2_keyring_with_provider` (desktop
    /// `commands/gdrive.rs`) with a fresh DB and a fresh key state. This is
    /// the branch that call takes: recovery generation 0, master epoch 1, and
    /// the epoch-1 content key from the context.
    async fn seed_provider_from_ctx(
        provider: &crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        pub_ctx: &V2KeyringPublishContext,
    ) {
        use crate::sync::keyring_v2::builder::publish_initial_v2_keyring;
        use crate::sync::keyring_v2::io::write_content;
        use crate::sync::keyring_v2::types::{
            ContentEntryV2, ContentListV2, DeviceSlotV2, KeyringMetaV2, RecoverySlotV2,
            KEYRING_V2_VERSION,
        };
        use crate::sync::keyring_v2::KeyringV2Io;

        provider.configure_recovery_fence(0, None);
        let recovery_slot = RecoverySlotV2 {
            version: KEYRING_V2_VERSION,
            wrapped_master: pub_ctx.recovery_wrapped.clone(),
            created_at: pub_ctx.created_at,
        };
        let device_slot = DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: pub_ctx.device_id.clone(),
            name: pub_ctx.device_name.clone(),
            created_at: pub_ctx.device_created_at,
            last_seen_at: pub_ctx.last_seen_at,
        };
        let content_list = ContentListV2 {
            version: KEYRING_V2_VERSION,
            latest_epoch: 1,
            entries: vec![ContentEntryV2 {
                epoch: 1,
                wrapped_content: pub_ctx.wrapped_content_v1.clone(),
                content_fingerprint: pub_ctx.content_fingerprint_v1.clone(),
            }],
            created_at: pub_ctx.created_at,
        };
        let meta = KeyringMetaV2 {
            version: KEYRING_V2_VERSION,
            epoch: 1,
            master_fingerprint: pub_ctx.master_fingerprint.clone(),
            content_epoch: 1,
            recovery_generation: 0,
            created_at: pub_ctx.created_at,
            updated_at: pub_ctx.created_at,
        };
        write_content(provider, &content_list)
            .await
            .expect("write _content.json must succeed");
        publish_initial_v2_keyring(provider, &recovery_slot, &device_slot, &meta)
            .await
            .expect("publish must succeed");
        crate::sync::recovery::bootstrap_sync_control(provider, 1)
            .await
            .expect("sync control bootstrap must succeed");
    }

    // ─── Onboard: validate passphrase ────────────────────────────────────────

    /// Happy path: correct mnemonic → Ok(()).
    #[tokio::test]
    async fn onboard_validate_passphrase_correct_mnemonic_succeeds() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_conn, mnemonic, pub_ctx) = seed_v2_vault("validpass12", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let result = onboard_validate_passphrase_inner(&provider, &mnemonic).await;
        assert!(
            result.is_ok(),
            "correct mnemonic must succeed: {:?}",
            result.err()
        );
    }

    /// Wrong mnemonic → generic error, no info leak.
    #[tokio::test]
    async fn onboard_validate_passphrase_wrong_mnemonic_fails_generic() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_conn, _mnemonic, pub_ctx) = seed_v2_vault("validpass12", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Use a different (but valid) mnemonic by doing a second setup.
        let conn2 = setup();
        let handle2 =
            begin_first_time_setup_inner(&conn2, "differentpass12", "M2", KdfParams::FAST).unwrap();
        let wrong_mnemonic = handle2.mnemonic.join(" ");

        let result = onboard_validate_passphrase_inner(&provider, &wrong_mnemonic).await;
        assert!(result.is_err(), "wrong mnemonic must fail");
        let err = result.unwrap_err();
        // Must not leak internal details like "AES-GCM tag".
        assert!(
            err.contains("Wrong recovery phrase") || err.contains("Could not verify"),
            "error must be generic: {err}"
        );
        assert!(
            !err.contains("AES-GCM"),
            "error must not leak AES-GCM detail: {err}"
        );
    }

    /// Missing recovery slot → vault-corrupted error.
    #[tokio::test]
    async fn onboard_validate_passphrase_missing_recovery_slot_fails() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_conn, mnemonic, pub_ctx) = seed_v2_vault("validpass12", "M1");
        let provider = InMemoryKeyringProvider::new();
        // Publish only meta, skip recovery slot.
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::types::{KeyringMetaV2, KEYRING_V2_VERSION};
        let meta = KeyringMetaV2 {
            version: KEYRING_V2_VERSION,
            epoch: 1,
            master_fingerprint: pub_ctx.master_fingerprint.clone(),
            content_epoch: 0,
            recovery_generation: 0,
            created_at: 0,
            updated_at: 0,
        };
        kio::write_meta(&provider, &meta).await.unwrap();
        // No recovery slot written.

        let result = onboard_validate_passphrase_inner(&provider, &mnemonic).await;
        assert!(result.is_err());
        assert!(
            result.unwrap_err().contains("missing the recovery slot"),
            "must report missing recovery slot"
        );
    }

    /// A `master_fingerprint` mismatch (correct phrase, but `_meta.json` claims
    /// a different master than what `_recovery.json` actually unwraps to — e.g.
    /// a tampered or cross-vault `_meta.json`) must fail cleanly, not panic.
    /// Regression guard for the 🚨 in phase-2: this exercises the SAME
    /// `unwrap → compare fingerprint` path that protects `RecoverySlotV2`,
    /// proving the recovery-slot unwrap itself still works correctly even when
    /// the surrounding metadata is wrong.
    #[tokio::test]
    async fn onboard_validate_passphrase_master_fingerprint_mismatch_fails_cleanly() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::types::{KeyringMetaV2, KEYRING_V2_VERSION};

        let (_conn, mnemonic, pub_ctx) = seed_v2_vault("validpass12", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Tamper _meta.json: keep it well-formed, but point master_fingerprint
        // at a different (unrelated) key than the one _recovery.json actually
        // wraps. The mnemonic is genuinely correct — the mismatch is entirely
        // in the metadata, so decrypt succeeds and only the fingerprint compare
        // must fail.
        let mut meta = kio::read_meta(&provider).await.unwrap().unwrap();
        meta = KeyringMetaV2 {
            master_fingerprint: "f".repeat(64),
            ..meta
        };
        assert_eq!(meta.version, KEYRING_V2_VERSION);
        kio::write_meta(&provider, &meta).await.unwrap();

        let result = onboard_validate_passphrase_inner(&provider, &mnemonic).await;
        assert!(
            result.is_err(),
            "fingerprint mismatch must fail, not silently succeed"
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("Could not verify"),
            "error must be the clean fingerprint-mismatch message, got: {err}"
        );
    }

    /// Garbage input (not 24 words) → rejected before any Drive I/O.
    #[tokio::test]
    async fn onboard_validate_passphrase_garbage_input_fails() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let provider = InMemoryKeyringProvider::new();
        let result = onboard_validate_passphrase_inner(&provider, "not a valid phrase").await;
        assert!(result.is_err(), "garbage input must fail");
    }

    // ─── Onboard: complete ────────────────────────────────────────────────────

    /// Happy path: onboard_complete_inner writes device slot, sets DB settings,
    /// keys the encryption key state.
    #[tokio::test]
    async fn onboard_complete_inner_happy_path() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None, // skip boot file in test
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner must succeed");

        // DB must have encryption_mode = Password.
        assert_eq!(
            db::get_encryption_mode(&new_conn).unwrap(),
            db::EncryptionMode::Password
        );

        // DB must have wrapped_encryption_key.
        let wrapped = db::get_setting(&new_conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .expect("wrapped_encryption_key must be set");
        assert!(!wrapped.is_empty());

        // DB must have kek_salt.
        let kek_salt = db::get_setting(&new_conn, db::KEK_SALT_KEY)
            .unwrap()
            .expect("kek_salt must be set");
        assert!(!kek_salt.is_empty());

        // cloud_master_fingerprint must be set.
        let fp = db::get_setting(&new_conn, db::CLOUD_MASTER_FINGERPRINT)
            .unwrap()
            .expect("cloud_master_fingerprint must be set");
        assert_eq!(fp, pub_ctx.master_fingerprint);

        // key_state must be initialized.
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must be initialized after onboard_complete"
        );
    }

    /// Requirement 4/5(a): a fresh device joins using ONLY `_recovery.json` +
    /// `_content.json` (plus `_meta.json` for the fingerprint check) — no cloud
    /// device slot is needed at all. Deletes M1's device slot from the mock
    /// cloud before M2 joins, proving the join path never depends on any
    /// `devices/*.json` existing.
    #[tokio::test]
    async fn onboard_complete_inner_joins_with_zero_device_slots_present() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Remove every device slot from the mock cloud — simulates a vault
        // whose registry is (or has become) empty. Only _meta.json,
        // _recovery.json, and _content.json remain.
        kio::delete_device_slot(&provider, &pub_ctx.device_id)
            .await
            .unwrap();
        assert!(
            kio::list_device_slots(&provider).await.unwrap().is_empty(),
            "precondition: zero device slots before join"
        );

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None, // skip boot file in test
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("join must succeed with zero device slots present");

        assert_eq!(
            db::get_encryption_mode(&new_conn).unwrap(),
            db::EncryptionMode::Password
        );
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must be initialized after joining with no device slots"
        );

        // The join itself publishes its own (metadata-only) slot at the end —
        // confirms the registry is self-healing, not that a slot was required.
        let slots_after = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(slots_after.len(), 1, "M2's own slot is created by the join");
    }

    /// Serves the original `_meta.json` on the first `good_meta_reads` reads (the validation
    /// snapshot) and a rotated one on every later read (the pre-publish
    /// guard) — simulating a peer rotation inside the window.
    struct RotatingMetaProvider {
        inner: crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        meta_reads: std::sync::atomic::AtomicUsize,
        good_meta_reads: usize,
        rotated_meta: Vec<u8>,
    }

    #[async_trait::async_trait]
    impl crate::sync::keyring_v2::KeyringV2Io for RotatingMetaProvider {
        async fn read_file(&self, path: &str) -> Result<Vec<u8>, crate::sync::provider::SyncError> {
            if path == crate::sync::keyring_v2::io::META_PATH
                && self
                    .meta_reads
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    >= self.good_meta_reads
            {
                return Ok(self.rotated_meta.clone());
            }
            self.inner.read_file(path).await
        }
        async fn write_file(
            &self,
            path: &str,
            data: &[u8],
        ) -> Result<(), crate::sync::provider::SyncError> {
            self.inner.write_file(path, data).await
        }
        async fn delete_file(&self, path: &str) -> Result<(), crate::sync::provider::SyncError> {
            self.inner.delete_file(path).await
        }
        async fn list_files(
            &self,
            prefix: &str,
        ) -> Result<Vec<String>, crate::sync::provider::SyncError> {
            self.inner.list_files(prefix).await
        }
        async fn read_versioned_file(
            &self,
            path: &str,
        ) -> Result<crate::sync::keyring_v2::VersionedFile, crate::sync::provider::SyncError>
        {
            self.inner.read_versioned_file(path).await
        }
    }

    /// A2 TOCTOU guard: a peer rotation landing between the initial `_meta.json`
    /// snapshot and the final publish must abort the onboard instead of writing
    /// the (now stale) device slot + meta back — that write would clobber the
    /// rotation and roll the cloud back to the pre-rotation epoch.
    #[tokio::test]
    async fn onboard_complete_inner_aborts_when_vault_rotated_mid_flow() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::types::{KeyringMetaV2, KEYRING_V2_VERSION};
        use crate::sync::keyring_v2::KeyringV2Io;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let inner = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&inner, &pub_ctx).await;

        // Rotated meta: same fingerprint format, epoch advanced by a peer.
        let rotated = KeyringMetaV2 {
            version: KEYRING_V2_VERSION,
            epoch: 2,
            master_fingerprint: pub_ctx.master_fingerprint.clone(),
            content_epoch: 1,
            recovery_generation: 0,
            created_at: pub_ctx.created_at,
            updated_at: pub_ctx.created_at + 10,
        };
        let provider = RotatingMetaProvider {
            inner,
            meta_reads: Default::default(),
            good_meta_reads: 1,
            rotated_meta: serde_json::to_vec(&rotated).unwrap(),
        };

        let devices_before = provider
            .inner
            .list_files(".meta/keyring/devices")
            .await
            .unwrap();

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let result = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await;

        let (_conn, err) = result.expect_err("a mid-flow rotation must abort the onboard");
        assert!(
            err.contains("rotated by another device"),
            "error must explain the rotation: {err}"
        );
        // No cloud write may have happened: the joiner's device slot must not
        // exist and the seeder's slot set must be unchanged.
        let devices_after = provider
            .inner
            .list_files(".meta/keyring/devices")
            .await
            .unwrap();
        assert_eq!(
            devices_after, devices_before,
            "the stale device slot must NOT be written after a detected rotation"
        );
    }

    /// After onboard_complete_inner, the placeholder default "My Journal"
    /// seeded by schema migration must be removed so the subsequent first
    /// sync can pull the user's real journals from the cloud without a
    /// stray empty journal lingering in the picker. Only removed if it is
    /// the SOLE journal AND has zero entries (defensive — never drops
    /// user-authored journals on re-onboard).
    #[tokio::test]
    async fn onboard_complete_inner_removes_default_empty_my_journal() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        // Verify the seeded default journal exists pre-onboard (schema
        // migration in setup() always inserts "My Journal" on fresh DBs).
        let pre = db::list_journals(&conn2, None).unwrap();
        assert_eq!(
            pre.len(),
            1,
            "setup() must seed exactly one default journal"
        );
        assert_eq!(pre[0].name, "My Journal");

        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner must succeed");

        // The default journal must be gone — cloud sync will populate the
        // user's real journals.
        let post = db::list_journals(&new_conn, None).unwrap();
        assert!(
            post.is_empty(),
            "default empty 'My Journal' must be removed after onboard; got: {post:?}"
        );
    }

    /// Defensive: if the user has authored entries in "My Journal" BEFORE
    /// onboard (unlikely but possible via offline workflow), the cleanup
    /// must NOT drop it.
    #[tokio::test]
    async fn onboard_complete_inner_preserves_my_journal_with_entries() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        // Insert one entry into the seeded "My Journal" so it has content.
        let seeded = db::list_journals(&conn2, None).unwrap();
        let jid = &seeded[0].id;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        conn2
            .execute(
                "INSERT INTO entries (id, journal_id, entry_date, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                rusqlite::params!["entry-1", jid, now_secs, now_secs],
            )
            .unwrap();

        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner must succeed");

        // The journal with entries must still exist.
        let post = db::list_journals(&new_conn, None).unwrap();
        assert_eq!(
            post.len(),
            1,
            "journal with entries must be preserved; got: {post:?}"
        );
        assert_eq!(post[0].id, *jid);
    }

    /// After onboard_complete_inner, the device slot is uploaded to Drive.
    #[tokio::test]
    async fn onboard_complete_inner_uploads_device_slot() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        // Force a stable device_id for this test.
        let device_id = db::get_or_create_device_id(&conn2).unwrap();

        let key_state = EncryptionKeyState::new();
        onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 Device",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("must succeed");

        // Drive must have the device slot.
        let slots = kio::list_device_slots(&provider).await.unwrap();
        let m2_slot = slots.iter().find(|s| s.device_id == device_id);
        assert!(
            m2_slot.is_some(),
            "Drive must contain M2 device slot after onboard"
        );
    }

    /// A peer must persist the vault creation time from the cloud `_meta.json`
    /// into `RECOVERY_PASSPHRASE_CREATED_AT`, so a later keyring republish from
    /// this peer writes the correct `created_at` instead of the `0` fallback.
    #[tokio::test]
    async fn onboard_complete_inner_persists_vault_created_at_from_cloud_meta() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::types::KeyringMetaV2;
        use crate::sync::keyring_v2::KeyringV2Io;

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Overwrite the cloud meta with a distinct, fixed vault creation time so
        // the assertion can't pass by coincidentally matching `now`.
        const VAULT_CREATED_AT: i64 = 1_650_000_000;
        let mut meta = kio::read_meta(&provider).await.unwrap().unwrap();
        meta = KeyringMetaV2 {
            created_at: VAULT_CREATED_AT,
            updated_at: VAULT_CREATED_AT,
            recovery_generation: 9,
            ..meta
        };
        kio::write_meta(&provider, &meta).await.unwrap();
        provider
            .write_file(
                crate::sync::sync_control::SYNC_CONTROL_DRIVE_PATH,
                &serde_json::to_vec(&crate::sync::sync_control::SyncControlV1 {
                    version: crate::sync::sync_control::SYNC_CONTROL_VERSION,
                    recovery_generation: 9,
                    recovery_lease: None,
                    updated_at: VAULT_CREATED_AT,
                })
                .unwrap(),
            )
            .await
            .unwrap();

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 Device",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("must succeed");

        let persisted = db::get_setting(&new_conn, db::RECOVERY_PASSPHRASE_CREATED_AT)
            .unwrap()
            .and_then(|s| s.parse::<i64>().ok());
        assert_eq!(
            persisted,
            Some(VAULT_CREATED_AT),
            "peer must persist the vault created_at from cloud meta, not its own onboard time"
        );
        let adopted_generation = db::get_sync_recovery_generation(&new_conn).unwrap();
        assert_eq!(adopted_generation, 9);
        assert!(
            crate::sync::recovery::authorize_recovery_push(None, 9, adopted_generation, None)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn onboard_complete_inner_rejects_stale_keyring_generation_before_publish() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;
        let mut meta = kio::read_meta(&provider).await.unwrap().unwrap();
        meta.recovery_generation = 3;
        kio::write_meta(&provider, &meta).await.unwrap();
        let slots_before = kio::list_device_slots(&provider).await.unwrap().len();

        let error = onboard_complete_inner(
            setup(),
            &EncryptionKeyState::new(),
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 Device",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect_err("stale keyring meta must be rejected");

        assert!(error.1.contains("generation mismatch"));
        assert_eq!(
            kio::list_device_slots(&provider).await.unwrap().len(),
            slots_before
        );
    }

    /// _meta.json epoch is unchanged after onboarding; only updated_at moves.
    #[tokio::test]
    async fn onboard_complete_inner_epoch_unchanged() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let original_meta = kio::read_meta(&provider).await.unwrap().unwrap();
        let original_epoch = original_meta.epoch;

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 Device",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("must succeed");

        let updated_meta = kio::read_meta(&provider).await.unwrap().unwrap();
        assert_eq!(
            updated_meta.epoch, original_epoch,
            "_meta.json epoch must not change after onboarding"
        );
    }

    /// Multi-device: M1 sets up, M2 onboards, M3 onboards. Drive has three slots.
    #[tokio::test]
    async fn onboard_complete_inner_multi_device() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::KeyringV2Io;

        // M1: first-time setup + publish.
        let (_conn1, mnemonic, pub_ctx) = seed_v2_vault("masterpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Count slots after M1 setup: should be exactly 1.
        let slots_after_m1 = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(slots_after_m1.len(), 1, "exactly 1 slot after M1 setup");

        // M2 onboards.
        let conn2 = setup();
        let ks2 = EncryptionKeyState::new();
        onboard_complete_inner(
            conn2,
            &ks2,
            &provider,
            &mnemonic,
            "m2password123",
            "M2 Device",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("M2 onboard must succeed");

        let slots_after_m2 = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(slots_after_m2.len(), 2, "2 slots after M2 onboards");

        // M3 onboards.
        let conn3 = setup();
        let ks3 = EncryptionKeyState::new();
        onboard_complete_inner(
            conn3,
            &ks3,
            &provider,
            &mnemonic,
            "m3password123",
            "M3 Device",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("M3 onboard must succeed");

        let slots_after_m3 = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(slots_after_m3.len(), 3, "3 slots after M3 onboards");

        // All three devices can unwrap to the same master key.
        let recovery_slot = kio::read_recovery(&provider).await.unwrap().unwrap();
        let mnemonic_parsed =
            crate::utils::recovery::validate_recovery_mnemonic(&mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&mnemonic_parsed);
        let master_key =
            unwrap_master_with_recovery_key(&recovery_slot.wrapped_master, &*recovery_key)
                .expect("must unwrap");
        let expected_fp = hex::encode(crate::utils::encryption::key_fingerprint(&*master_key));
        // Each M1/M2/M3 device joined with a DIFFERENT local password, using only
        // `_recovery.json` + `_content.json` — no cloud device slot ever carried
        // key material (design §3/§4: metadata-only device slots, requirement 4).
        // Verify by matching the fingerprint stored in cloud meta (computed from
        // the original master) and asserting every slot is pure registry metadata.
        let meta = kio::read_meta(&provider).await.unwrap().unwrap();
        assert_eq!(
            meta.master_fingerprint, expected_fp,
            "meta fingerprint must match master"
        );
        // Read RAW bytes off the provider for each slot — asserting via the
        // parsed `DeviceSlotV2` would be meaningless, since that struct cannot
        // carry these fields anymore by construction.
        for slot in &slots_after_m3 {
            let raw = provider
                .read_file(&crate::sync::keyring_v2::io::device_slot_path(
                    &slot.device_id,
                ))
                .await
                .unwrap();
            let raw_text = String::from_utf8_lossy(&raw);
            assert!(
                !raw_text.contains("wrapped_master") && !raw_text.contains("kek_salt"),
                "device slot for {} must carry no key material: {raw_text}",
                slot.device_id
            );
        }
    }

    /// A freshly onboarded device has no prior KDF preset to inherit, so it must
    /// wrap under FAST. Asserts that the persisted `WRAPPED_ENCRYPTION_KEY_KEY`
    /// blob carries FAST params (134-hex self-describing format).
    #[tokio::test]
    async fn onboard_complete_inner_wraps_under_fast() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None, // skip boot file in test
            None, // no Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner must succeed");

        let wrapped = db::get_setting(&new_conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .expect("wrapped key must be set");
        let blob = hex::decode(&wrapped).unwrap();
        assert_eq!(
            crate::utils::encryption::parse_kek_params(&blob)
                .unwrap()
                .m_cost,
            KdfParams::FAST.m_cost,
            "onboarded device must wrap under FAST"
        );
    }

    /// Test 3: When session_id is None, inner flips encryption_mode=Password
    /// but does NOT write any sync settings.
    #[tokio::test]
    async fn onboard_complete_inner_without_session_id_skips_sync_persistence() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None, // skip boot file in test
            None, // no session_id
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner without session_id must succeed");

        // encryption_mode must be Password (normal onboarding completes).
        assert_eq!(
            db::get_encryption_mode(&new_conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password"
        );

        // No sync settings should be written.
        assert!(
            db::get_setting(&new_conn, "sync_connected")
                .unwrap()
                .is_none(),
            "sync_connected must NOT be set when session_id is None"
        );
        assert!(
            db::get_setting(&new_conn, "gdrive_refresh_token")
                .unwrap()
                .is_none(),
            "gdrive_refresh_token must NOT be set when session_id is None"
        );
        assert!(
            !db::get_sync_enabled(&new_conn).unwrap(),
            "sync_enabled must NOT be true when session_id is None"
        );
    }

    /// I2: `onboard_complete_inner` must return `Err` (not panic) when
    /// `_content.json` exists but has an empty `entries` array.  An attacker or
    /// corrupt cloud file can plant such a file; the old `.expect()` would panic.
    #[tokio::test]
    async fn onboard_complete_inner_empty_content_list_returns_err_not_panic() {
        use crate::sync::keyring_v2::{
            io::{test_support::InMemoryKeyringProvider, write_content},
            types::{ContentListV2, KEYRING_V2_VERSION},
        };

        // Build a minimal provider with a valid _meta.json + _recovery.json
        // but an empty _content.json.
        let (_conn_seed, mnemonic, pub_ctx) = seed_v2_vault("testpass9999", "SeedDevice");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Overwrite _content.json with an empty entries list (latest_epoch=0).
        let empty_content = ContentListV2 {
            version: KEYRING_V2_VERSION,
            latest_epoch: 0,
            entries: vec![],
            created_at: 0,
        };
        write_content(&provider, &empty_content)
            .await
            .expect("write empty content list must succeed");

        let conn = setup();
        let ks = EncryptionKeyState::new();
        let result = onboard_complete_inner(
            conn,
            &ks,
            &provider,
            &mnemonic,
            "newpass9999",
            "Joiner",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &FakeKeystoreHooks::default(),
        )
        .await;

        assert!(
            result.is_err(),
            "onboard_complete_inner must return Err when _content.json has empty entries"
        );
        let (_conn, err) = result.unwrap_err();
        assert!(
            err.contains("no entries") || err.contains("empty") || err.contains("corrupt"),
            "error must mention the empty/corrupt content list; got: {err}"
        );
    }

    /// C1: `onboard_validate_passphrase_inner` succeeds when the correct phrase
    /// for THIS vault is supplied — the happy path guard for both commands.
    #[tokio::test]
    async fn c1_vault_match_accepts_correct_phrase() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let (_conn, mnemonic, pub_ctx) = seed_v2_vault("goodpass12345", "DeviceOK");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let result = onboard_validate_passphrase_inner(&provider, &mnemonic).await;
        assert!(
            result.is_ok(),
            "vault-match must accept the correct phrase; err: {:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn phase3_onboard_complete_records_biometric_setting_for_resolved_method() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            setup(),
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None,
            None,
            None, // unlock_method → resolves to Password
            &FakeKeystoreHooks::default(),
        )
        .await
        .expect("onboard_complete_inner must succeed");

        assert_eq!(
            db::get_setting(&new_conn, crate::vault::BIOMETRIC_ENABLED_SETTING).unwrap(),
            Some("false".to_string()),
            "join must state the resolved unlock method in the setting, not leave it absent"
        );
    }

    /// Every row the join writes: all settings and all devices.
    fn settings_and_devices(conn: &Connection) -> Vec<(String, String)> {
        conn.prepare(
            "SELECT 'setting ' || key, value FROM settings
             UNION ALL
             SELECT 'device ' || device_id, name || is_current || is_revoked FROM devices
             ORDER BY 1",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// A dismissed keyring prompt must leave nothing behind. On a fresh DB the
    /// written `encryption_mode=password` without a boot file makes the next
    /// launch set the DB aside; on a device with a vault the settings would
    /// describe another vault than its boot file and its loaded keys.
    #[tokio::test]
    async fn a_failed_os_kek_step_changes_no_setting() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;
        let (existing_vault, _, _) = seed_v2_vault("otherpass123", "Other vault");
        let hooks = FakeKeystoreHooks::default();
        hooks
            .fail_generate
            .store(true, std::sync::atomic::Ordering::SeqCst);

        for (name, conn) in [("fresh DB", setup()), ("existing vault", existing_vault)] {
            // Created on demand by the join itself, before the os_kek step.
            db::get_or_create_device_id(&conn).unwrap();
            let before = settings_and_devices(&conn);

            let (conn, err) = onboard_complete_inner(
                conn,
                &EncryptionKeyState::new(),
                &provider,
                &mnemonic,
                "newdevpassword12",
                "M2 MacBook",
                None,
                None,
                Some("both"),
                &hooks,
            )
            .await
            .expect_err("the os_kek failure must be reported");

            assert!(
                err.starts_with("failed to generate os_kek"),
                "{name}: {err}"
            );
            assert_eq!(settings_and_devices(&conn), before, "{name}");
        }
    }

    /// The os_kek is stored before the first settings write, so a write that
    /// fails must take it out of the keystore again.
    #[tokio::test]
    async fn a_failed_settings_write_removes_the_os_kek() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;
        let conn = setup();
        conn.execute_batch(
            "CREATE TRIGGER fail_device BEFORE INSERT ON devices
               BEGIN SELECT RAISE(ABORT, 'injected device write failure'); END;",
        )
        .unwrap();
        let hooks = FakeKeystoreHooks::default();
        let removed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        *hooks.on_remove.lock().unwrap() = Some(Box::new({
            let removed = removed.clone();
            move || {
                removed.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        }));

        let (_conn, err) = onboard_complete_inner(
            conn,
            &EncryptionKeyState::new(),
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None,
            None,
            Some("both"),
            &hooks,
        )
        .await
        .expect_err("the write failure must be reported");

        assert!(err.contains("injected device write failure"), "{err}");
        assert!(removed.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(hooks.stored_key(), None);
    }

    // ─── Re-pair on a device that already has a vault ────────────────────────

    const OLD_PASSWORD: &str = "oldpass12345";
    const NEW_PASSWORD: &str = "newpass12345";

    /// A device with a vault of its own on disk, cold-started and unlocked
    /// (so the file is in WAL mode), with one entry and the system unlock on,
    /// told to re-pair.
    struct OldVault {
        dir: tempfile::TempDir,
        state: crate::AppState,
        key_state: EncryptionKeyState,
        hooks: FakeKeystoreHooks,
        entry_id: String,
    }

    impl OldVault {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let db_path = dir.path().join("memlore.db");
            let conn = db::open_with_key(&db_path.to_string_lossy(), &db::BOOTSTRAP_SQLCIPHER_KEY)
                .unwrap();
            let handle =
                begin_first_time_setup_inner(&conn, OLD_PASSWORD, "Old", KdfParams::FAST).unwrap();
            let answers: Vec<String> = handle
                .challenge_indices
                .iter()
                .map(|&i| handle.mnemonic[i].clone())
                .collect();
            let (conn, _) = confirm_first_time_setup_inner(
                conn,
                &EncryptionKeyState::new(),
                &handle.setup_id,
                &answers,
                OLD_PASSWORD,
                &db_path,
                Some(&crate::utils::boot_file::boot_path(&db_path)),
                None,
                None,
                &FakeKeystoreHooks::default(),
            )
            .unwrap();
            let journal_id = db::list_journals(&conn, None).unwrap()[0].id.clone();
            let entry_id = db::create_entry(
                &conn,
                db::CreateEntryParams {
                    journal_id: &journal_id,
                    title: Some("Kept"),
                    content_text: Some("words nobody may lose"),
                    preview_text: None,
                    entry_date: 1_700_000_000,
                },
            )
            .unwrap()
            .id;
            db::set_setting(&conn, db::FORCE_RE_PAIR_REQUIRED, "1").unwrap();
            drop(conn);

            let vault = Self {
                dir,
                state: crate::AppState::new(Connection::open_in_memory().unwrap()),
                key_state: EncryptionKeyState::new(),
                hooks: FakeKeystoreHooks::default(),
                entry_id,
            };
            vault.quit_start_and_unlock(OLD_PASSWORD).unwrap();
            crate::vault::biometric::enable_biometric_unlock(
                &vault.db_path(),
                &vault.state,
                &vault.key_state,
                &vault.hooks,
            )
            .unwrap();
            vault
        }

        fn db_path(&self) -> std::path::PathBuf {
            self.dir.path().join("memlore.db")
        }

        fn boot_path(&self) -> std::path::PathBuf {
            crate::utils::boot_file::boot_path(&self.db_path())
        }

        /// What a quit, the next start and an unlock with `password` do.
        fn quit_start_and_unlock(&self, password: &str) -> Result<(), String> {
            self.quit_and_start()?;
            crate::vault::unlock::unlock_with_password(
                &self.db_path(),
                &self.state,
                &self.key_state,
                &Zeroizing::new(password.to_string()),
                &self.hooks,
            )
        }

        fn quit_and_start(&self) -> Result<(), String> {
            use crate::vault::startup::{startup_init, StartupMode};
            self.key_state.clear_key().unwrap();
            self.state
                .set_connection(Connection::open_in_memory().unwrap())
                .unwrap();
            let (placeholder, mode) = startup_init(&self.db_path(), &self.key_state, &self.hooks)?;
            assert_eq!(mode, StartupMode::PasswordLocked, "the vault was given up");
            self.state.set_connection(placeholder)
        }

        fn quit_start_and_unlock_with_the_system(&self) -> bool {
            self.quit_and_start().unwrap();
            crate::vault::biometric::unlock_with_os_kek(
                &self.db_path(),
                &self.state,
                &self.key_state,
                &self.hooks,
            )
            .is_ok()
        }

        fn assert_opens_with(&self, password: &str) {
            self.quit_start_and_unlock(password)
                .unwrap_or_else(|e| panic!("{password} must open the vault: {e}"));
            self.assert_entry_readable();
        }

        fn assert_entry_readable(&self) {
            let conn = self.state.lock().unwrap();
            let entry = db::get_entry(&conn, &self.entry_id).unwrap().unwrap();
            assert_eq!(entry.content_text.as_deref(), Some("words nobody may lose"));
        }

        /// The boot file, every setting and device row, and the keys in memory.
        #[allow(clippy::type_complexity)]
        fn snapshot(&self) -> (String, Vec<(String, String)>, [u8; 32], [u8; 32]) {
            (
                std::fs::read_to_string(self.boot_path()).unwrap(),
                settings_and_devices(&self.state.lock().unwrap()),
                self.key_state.with_master(|k| Ok(*k)).unwrap(),
                self.key_state.with_db_key(|k| Ok(*k)).unwrap(),
            )
        }

        async fn re_pair(
            &self,
            provider: &impl crate::sync::keyring_v2::KeyringV2Io,
            mnemonic: &str,
        ) -> Result<(), String> {
            crate::sync::force_re_pair::complete_force_re_pair_inner(
                &self.state,
                &self.key_state,
                provider,
                mnemonic,
                NEW_PASSWORD,
                Some(&self.boot_path()),
                &self.hooks,
            )
            .await
        }

        /// A second connection to the file that reads, and so holds a lock.
        fn reader(&self) -> Connection {
            let key = self
                .key_state
                .with_sqlcipher_key(|k| Ok(hex::encode(k)))
                .unwrap();
            let reader = Connection::open(self.db_path()).unwrap();
            reader
                .pragma_update(None, "key", format!("x'{key}'"))
                .unwrap();
            reader.execute_batch("BEGIN").unwrap();
            reader
                .query_row("SELECT count(*) FROM settings", [], |r| r.get::<_, i64>(0))
                .unwrap();
            reader
        }
    }

    /// Another vault in the cloud, and its words.
    async fn other_cloud_vault() -> (
        crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        String,
    ) {
        let (_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;
        (provider, mnemonic)
    }

    /// A re-pair that fails on this device must leave the old vault as it
    /// was: the boot file is the only holder of the database's key.
    #[tokio::test]
    async fn a_re_pair_that_fails_locally_leaves_the_old_vault_as_it_was() {
        let (provider, mnemonic) = other_cloud_vault().await;

        for case in ["boot file not writable", "commit refused"] {
            let vault = OldVault::new();
            let blocker = vault.boot_path().with_extension("boot.tmp");
            let mut reader = None;
            if case == "boot file not writable" {
                std::fs::create_dir(&blocker).unwrap();
            } else {
                // Outside WAL mode a reader lets every write through and then
                // refuses the COMMIT, after the boot file was replaced.
                let conn = vault.state.lock().unwrap();
                conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
                conn.busy_timeout(std::time::Duration::ZERO).unwrap();
                reader = Some(vault.reader());
            }
            let before = vault.snapshot();

            let err = vault.re_pair(&provider, &mnemonic).await.expect_err(case);

            assert!(vault.snapshot() == before, "{case}: {err}");
            vault.assert_entry_readable();
            drop(reader);
            assert!(vault.quit_start_and_unlock_with_the_system(), "{case}");
            vault.assert_opens_with(OLD_PASSWORD);

            if blocker.exists() {
                std::fs::remove_dir(&blocker).unwrap();
            }
            vault.re_pair(&provider, &mnemonic).await.expect(case);
            vault.assert_entry_readable();
            // The system unlock is off, and its old key is gone.
            assert_eq!(vault.hooks.stored_key(), None, "{case}");
            assert!(!vault.quit_start_and_unlock_with_the_system(), "{case}");
            vault.assert_opens_with(NEW_PASSWORD);
        }
    }

    /// The failure found on 2027-01-01: a second connection made the flush
    /// before the re-key fail, and the old key was already thrown away.
    #[tokio::test]
    async fn a_re_pair_beside_a_second_open_connection_keeps_the_vault() {
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let reader = vault.reader();

        vault.re_pair(&provider, &mnemonic).await.unwrap();

        drop(reader);
        vault.assert_opens_with(NEW_PASSWORD);
    }

    /// The app dies between the re-pair's two writes: the new boot file is
    /// on disk, the database is still the old one.
    #[tokio::test]
    async fn a_re_pair_cut_off_after_the_boot_file_still_opens() {
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let old_db = vault.dir.path().join("old.db");
        vault
            .state
            .lock()
            .unwrap()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        std::fs::copy(vault.db_path(), &old_db).unwrap();
        vault.re_pair(&provider, &mnemonic).await.unwrap();
        vault
            .state
            .set_connection(Connection::open_in_memory().unwrap())
            .unwrap();
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(vault.dir.path().join(format!("memlore.db{suffix}")));
        }
        std::fs::copy(&old_db, vault.db_path()).unwrap();

        vault.assert_opens_with(NEW_PASSWORD);
        assert!(
            crate::sync::force_re_pair::force_re_pair_required(&vault.state.lock().unwrap()),
            "the device must still ask for the re-pair that did not finish"
        );
        vault.re_pair(&provider, &mnemonic).await.unwrap();
        vault.assert_opens_with(NEW_PASSWORD);
    }

    /// After a phrase recovery in the middle of the one-time key migration the
    /// file is still on the master's key, while the key state holds the key it
    /// is about to get (or, for an older boot file, the master itself). The
    /// master must not become the database key of another vault.
    #[tokio::test]
    async fn a_re_pair_waits_until_the_file_is_off_the_master_key() {
        let (provider, mnemonic) = other_cloud_vault().await;

        for master_in_key_state in [false, true] {
            let vault = OldVault::new();
            let master = vault
                .key_state
                .with_master(|k| Ok(Zeroizing::new(*k)))
                .unwrap();
            {
                let conn = vault.state.lock().unwrap();
                conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
                let key = hex::encode(&*derive_sqlcipher_key(&*master));
                conn.pragma_update(None, "rekey", format!("x'{key}'"))
                    .unwrap();
            }
            let mut boot = crate::utils::boot_file::load(&vault.boot_path()).unwrap();
            boot.migration_in_progress = Some(true);
            crate::utils::boot_file::save(&boot, &vault.boot_path()).unwrap();
            if master_in_key_state {
                vault.key_state.set_key(master).unwrap();
            }
            let before = vault.snapshot();

            let result = vault.re_pair(&provider, &mnemonic).await;

            assert_eq!(result, Err(RE_PAIR_UNLOCK_AGAIN_ERROR.to_string()));
            assert!(vault.snapshot() == before);
            // What the message asks for finishes the migration.
            vault.assert_opens_with(OLD_PASSWORD);
            vault.re_pair(&provider, &mnemonic).await.unwrap();
            vault.assert_opens_with(NEW_PASSWORD);
        }
    }

    /// A lock clears the keys but leaves the desktop's connection open.
    #[tokio::test]
    async fn a_re_pair_of_a_locked_journal_changes_nothing() {
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        vault.key_state.clear_key().unwrap();
        let rows = settings_and_devices(&vault.state.lock().unwrap());
        let boot = std::fs::read(vault.boot_path()).unwrap();

        let result = vault.re_pair(&provider, &mnemonic).await;

        assert_eq!(result, Err(RE_PAIR_LOCKED_ERROR.to_string()));
        assert!(settings_and_devices(&vault.state.lock().unwrap()) == rows);
        assert!(std::fs::read(vault.boot_path()).unwrap() == boot);
        vault.assert_opens_with(OLD_PASSWORD);
    }

    /// Without its boot file an unlocked journal looks like a fresh install.
    /// The path for one would re-key it and give the key up on a failure.
    #[tokio::test]
    async fn a_re_pair_without_a_boot_file_changes_nothing() {
        let (provider, mnemonic) = other_cloud_vault().await;
        for locked in [false, true] {
            let vault = OldVault::new();
            let boot = std::fs::read(vault.boot_path()).unwrap();
            std::fs::remove_file(vault.boot_path()).unwrap();
            if locked {
                vault.key_state.clear_key().unwrap();
            }
            let rows = settings_and_devices(&vault.state.lock().unwrap());

            let result = vault.re_pair(&provider, &mnemonic).await;

            assert_eq!(result, Err(RE_PAIR_NO_BOOT_FILE_ERROR.to_string()));
            assert!(settings_and_devices(&vault.state.lock().unwrap()) == rows);
            assert!(!vault.boot_path().exists());
            std::fs::write(vault.boot_path(), boot).unwrap();
            vault.assert_opens_with(OLD_PASSWORD);
        }
    }

    /// The COMMIT is refused and the old boot file cannot be put back either:
    /// the new password is the valid one, and the error says so.
    #[tokio::test]
    async fn a_re_pair_that_cannot_be_undone_names_the_new_password() {
        thread_local! {
            static BLOCKER: std::cell::RefCell<std::path::PathBuf> = Default::default();
        }
        // Runs when the COMMIT finds the reader, after the new boot file.
        fn block_the_next_boot_file(_: i32) -> bool {
            BLOCKER.with(|path| std::fs::create_dir(&*path.borrow()).unwrap());
            false
        }
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let blocker = vault.boot_path().with_extension("boot.tmp");
        BLOCKER.with(|path| path.replace(blocker.clone()));
        let reader = {
            let conn = vault.state.lock().unwrap();
            conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
            conn.busy_handler(Some(block_the_next_boot_file)).unwrap();
            vault.reader()
        };

        let result = vault.re_pair(&provider, &mnemonic).await;

        assert_eq!(result, Err(RE_PAIR_NEW_PASSWORD_ERROR.to_string()));
        drop(reader);
        std::fs::remove_dir(&blocker).unwrap();
        vault.assert_opens_with(NEW_PASSWORD);
        vault.re_pair(&provider, &mnemonic).await.unwrap();
        vault.assert_opens_with(NEW_PASSWORD);
    }

    /// What somebody who does not know about the re-pair may save meanwhile: an
    /// entry, a setting, and a change of a row that only the real database has.
    fn save_something(conn: &Connection) -> [Result<(), String>; 3] {
        let journal_id = db::list_journals(conn, None).unwrap()[0].id.clone();
        [
            crate::ops::entries::create_entry_impl(
                conn,
                &journal_id,
                Some("Written meanwhile"),
                None,
                None,
                1_700_000_001,
            )
            .map(|_| ()),
            db::set_setting(conn, "written_meanwhile", "1").map_err(|e| e.to_string()),
            db::mark_reminder_fired(conn, "a reminder").map_err(|e| e.to_string()),
        ]
    }

    /// Asks for the encryption mode whenever the re-pair talks to the cloud, and
    /// tries to save something while the real database is away.
    struct AskingProvider {
        inner: crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        db: std::sync::Arc<std::sync::Mutex<Connection>>,
        /// The answer, and whether the real database was away.
        answers: std::sync::Mutex<Vec<(db::EncryptionMode, bool)>>,
        saves: std::sync::Mutex<Vec<Result<(), String>>>,
    }

    impl AskingProvider {
        fn ask(&self) {
            let conn = self.db.try_lock().expect("the database is held");
            let away = conn.path().is_none_or(str::is_empty);
            let mode = db::get_encryption_mode(&conn).unwrap();
            self.answers.lock().unwrap().push((mode, away));
            if away {
                self.saves.lock().unwrap().extend(save_something(&conn));
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::sync::keyring_v2::KeyringV2Io for AskingProvider {
        async fn read_file(&self, path: &str) -> Result<Vec<u8>, crate::sync::provider::SyncError> {
            self.ask();
            self.inner.read_file(path).await
        }
        async fn write_file(
            &self,
            path: &str,
            data: &[u8],
        ) -> Result<(), crate::sync::provider::SyncError> {
            self.ask();
            self.inner.write_file(path, data).await
        }
        async fn delete_file(&self, path: &str) -> Result<(), crate::sync::provider::SyncError> {
            self.inner.delete_file(path).await
        }
        async fn list_files(
            &self,
            prefix: &str,
        ) -> Result<Vec<String>, crate::sync::provider::SyncError> {
            self.ask();
            self.inner.list_files(prefix).await
        }
        async fn read_versioned_file(
            &self,
            path: &str,
        ) -> Result<crate::sync::keyring_v2::VersionedFile, crate::sync::provider::SyncError>
        {
            self.ask();
            self.inner.read_versioned_file(path).await
        }
    }

    /// Found on 2027-01-01: a lock during a re-pair made the page ask, and the
    /// answer `Unset` sent it to the set-up of a new journal, which then
    /// disconnected the cloud.
    #[tokio::test]
    async fn a_running_re_pair_never_looks_like_a_new_install() {
        let (inner, mnemonic) = other_cloud_vault().await;
        for locked in [false, true] {
            let vault = OldVault::new();
            if locked {
                vault.key_state.clear_key().unwrap();
            }
            let provider = AskingProvider {
                inner: inner.clone(),
                db: vault.state.db_handle(),
                answers: Default::default(),
                saves: Default::default(),
            };

            let result = vault.re_pair(&provider, &mnemonic).await;

            assert_eq!(result.is_ok(), !locked, "{result:?}");
            let answers = provider.answers.into_inner().unwrap();
            assert!(answers.iter().any(|(_, away)| *away), "{answers:?}");
            assert!(
                answers
                    .iter()
                    .all(|(mode, _)| *mode == db::EncryptionMode::Password),
                "{answers:?}"
            );
        }
    }

    /// What is saved while the real database is away would be gone when it comes
    /// back, so it is refused; the same is saved afterwards.
    #[tokio::test]
    async fn a_save_during_a_re_pair_is_refused_and_works_afterwards() {
        let (inner, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let provider = AskingProvider {
            inner,
            db: vault.state.db_handle(),
            answers: Default::default(),
            saves: Default::default(),
        };

        vault.re_pair(&provider, &mnemonic).await.unwrap();

        let saves = provider.saves.into_inner().unwrap();
        assert!(!saves.is_empty());
        assert!(saves.iter().all(Result::is_err), "{saves:?}");
        let conn = vault.state.lock().unwrap();
        assert_eq!(save_something(&conn), [Ok(()), Ok(()), Ok(())]);
        assert_eq!(db::count_all_entries(&conn).unwrap(), 2);
        assert!(!crate::vault::is_busy_placeholder(&conn));
    }

    /// A refused set-up keeps the journal's connection, settings and keys.
    #[tokio::test]
    async fn a_set_up_on_a_device_with_a_journal_changes_nothing() {
        let vault = OldVault::new();
        {
            let conn = vault.state.lock().unwrap();
            db::set_setting(&conn, "sync_provider", "local").unwrap();
            db::set_setting(&conn, "sync_connected", "true").unwrap();
            db::set_setting(&conn, "sync_config_json", r#"{"root_path":"/f"}"#).unwrap();
        }
        let before = vault.snapshot();
        let refused = Err(crate::vault::setup::ALREADY_SET_UP_ERROR.to_string());

        let begin = begin_first_time_setup_inner(
            &vault.state.lock().unwrap(),
            NEW_PASSWORD,
            "New",
            KdfParams::FAST,
        );
        assert_eq!(begin.map(|_| ()), refused);
        let confirm = crate::vault::setup::confirm_first_time_setup(
            &vault.db_path(),
            &vault.state,
            &vault.key_state,
            "a set-up begun elsewhere",
            &[],
            NEW_PASSWORD,
            None,
            None,
            &vault.hooks,
        );
        assert_eq!(confirm.map(|_| ()), refused);

        assert!(vault.snapshot() == before);
        vault.assert_entry_readable();
        vault.assert_opens_with(OLD_PASSWORD);
    }

    /// Removing the old OS key can wait for a prompt, and can fail. By then the
    /// re-pair is finished and the journal usable.
    #[tokio::test]
    async fn a_re_pair_removes_the_old_os_key_last() {
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        *vault.hooks.on_remove.lock().unwrap() = Some(Box::new({
            let (db, finished) = (vault.state.db_handle(), finished.clone());
            move || {
                let conn = db.try_lock().map_err(|_| "the database is held")?;
                finished.store(
                    conn.path().is_some_and(|p| !p.is_empty())
                        && !crate::sync::force_re_pair::force_re_pair_required(&conn),
                    std::sync::atomic::Ordering::SeqCst,
                );
                Err("the keystore said no".to_string())
            }
        }));

        vault.re_pair(&provider, &mnemonic).await.unwrap();

        assert!(finished.load(std::sync::atomic::Ordering::SeqCst));
        vault.assert_opens_with(NEW_PASSWORD);
    }

    /// Locks the app between the moment the re-pair has read this device's
    /// database key and the moment it would load the new keys.
    struct LockingHooks<'a> {
        inner: &'a FakeKeystoreHooks,
        vault: &'a OldVault,
        /// Whether keys were loaded when the old OS key was removed, and whether
        /// the real database was back.
        at_the_wipe: std::sync::Mutex<Option<(bool, bool)>>,
    }

    impl VaultPlatformHooks for LockingHooks<'_> {
        fn wipe_biometric_keychain(&self) -> Result<(), String> {
            let real = self
                .vault
                .state
                .lock()?
                .path()
                .is_some_and(|p| !p.is_empty());
            let loaded = self.vault.key_state.is_initialized()?;
            *self.at_the_wipe.lock().unwrap() = Some((loaded, real));
            self.inner.wipe_biometric_keychain()
        }
        fn post_unlock(&self, state: &crate::AppState) {
            self.inner.post_unlock(state)
        }
        fn is_os_kek_available(&self) -> bool {
            self.inner.is_os_kek_available()
        }
        fn generate_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, String> {
            self.inner.generate_os_kek()
        }
        fn get_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, crate::vault::OsKekError> {
            self.inner.get_os_kek()
        }
        fn remove_os_kek(&self) -> Result<(), String> {
            self.inner.remove_os_kek()
        }
        fn sync_biometric_setting_for_unlock_method(
            &self,
            conn: &Connection,
            method: crate::utils::boot_file::UnlockMethod,
        ) -> Result<(), String> {
            self.vault.key_state.clear_key()?;
            self.inner
                .sync_biometric_setting_for_unlock_method(conn, method)
        }
        fn consume_pending_cloud_session(
            &self,
            conn: &Connection,
            session_id: &str,
        ) -> Option<Result<(), String>> {
            self.inner.consume_pending_cloud_session(conn, session_id)
        }
    }

    /// Removing the old OS key can wait for a keyring prompt, with the real
    /// database back in place. A journal locked before must be locked by then.
    #[tokio::test]
    async fn a_lock_during_a_re_pair_keeps_the_new_keys_away() {
        let (provider, mnemonic) = other_cloud_vault().await;
        let vault = OldVault::new();
        let hooks = LockingHooks {
            inner: &vault.hooks,
            vault: &vault,
            at_the_wipe: Default::default(),
        };

        crate::sync::force_re_pair::complete_force_re_pair_inner(
            &vault.state,
            &vault.key_state,
            &provider,
            &mnemonic,
            NEW_PASSWORD,
            Some(&vault.boot_path()),
            &hooks,
        )
        .await
        .unwrap();

        assert_eq!(*hooks.at_the_wipe.lock().unwrap(), Some((false, true)));
        assert!(!vault.key_state.is_initialized().unwrap());
        assert!(!crate::sync::force_re_pair::force_re_pair_required(
            &vault.state.lock().unwrap()
        ));
        vault.assert_opens_with(NEW_PASSWORD);
    }

    /// The cloud fails after this device already has the new keys.
    #[tokio::test]
    async fn a_re_pair_that_fails_in_the_cloud_at_the_end_can_be_repeated() {
        let (inner, mnemonic) = other_cloud_vault().await;
        let provider = RotatingMetaProvider {
            inner: inner.clone(),
            meta_reads: Default::default(),
            good_meta_reads: 2, // the phrase check and the start of the join
            rotated_meta: b"not json".to_vec(),
        };
        let vault = OldVault::new();

        vault.re_pair(&provider, &mnemonic).await.unwrap_err();

        vault.assert_opens_with(NEW_PASSWORD);
        assert!(crate::sync::force_re_pair::force_re_pair_required(
            &vault.state.lock().unwrap()
        ));
        vault.re_pair(&inner, &mnemonic).await.unwrap();
        vault.assert_opens_with(NEW_PASSWORD);
    }
}

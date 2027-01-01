//! Resume an interrupted rotation. Moved from the desktop
//! `commands/crypto.rs` (mobile M2d plan, task 2.5).

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::sync::keyring_v2::{io as kio, KeyringV2Io};
use crate::vault::recover::RECOVERY_PHRASE_MISMATCH_ERROR;
use crate::vault::recovery_slot::{backfill_boot_recovery_slot, slot_opens_to, BootWrapFields};
use crate::AppState;
use crate::EncryptionKeyState;

use super::commit::commit_local_inner;
use super::publish::{
    abort_for_epoch_conflict, read_usable_recovery_slot, resume_finalize_if_published,
    REVOKE_PHRASE_REQUIRED_ERROR,
};
use super::state as rstate;
use super::{publish_keyring, reconstruct_keys_from_stash, RecoverySource, RotationContext};

/// Resume an interrupted rotation after a crash or app restart.
///
/// A rotate or reset job needs only the device password. A revoke job also needs
/// the 24-word mnemonic, proven to be this vault's before anything is written.
///
/// The Tauri-free body of the desktop `resume_rotation` command. `job` is the
/// active job (`db::find_active_rotation_job`). The caller holds the sync guard,
/// has checked the password and restores the biometric unlock after an `Ok`:
/// the OS keystore may still hold `master_old` from before the crash.
pub async fn resume_rotation_inner<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    key_state: &EncryptionKeyState,
    boot_path: Option<&Path>,
    current_password: &Zeroizing<String>,
    recovery_mnemonic: Option<&Zeroizing<String>>,
    job: &db::RotationJobRow,
) -> Result<(), String> {
    // Fast-path: if the job is at enumerate_stragglers or publish_keyring and the
    // cloud _meta.json already shows the new epoch + fingerprint, the rotation was
    // fully published before the crash.  Finalize locally without needing the
    // master-key stashes (which may have been deleted at step 7).
    if matches!(
        job.state.as_str(),
        rstate::ENUMERATE_STRAGGLERS | rstate::PUBLISH_KEYRING
    ) {
        let already_published =
            resume_finalize_if_published(provider, state, key_state, recovery_mnemonic, job).await;
        match already_published {
            Ok(true) => {
                log::info!(
                    "resume_rotation: job {} was already published — finalized locally, done",
                    job.id
                );
                // key_state already holds master_new, loaded at unlock from the
                // rewrapped boot file.
                if let Some(boot_path) = boot_path {
                    // Copied out: the backfill takes the DB lock, which must not
                    // nest inside the key lock.
                    match key_state.with_master(|m| Ok(Zeroizing::new(*m))) {
                        Ok(master) => backfill_boot_recovery_slot(
                            boot_path,
                            state,
                            &master,
                            BootWrapFields::AsLoaded,
                        ),
                        Err(e) => log::warn!("resume_rotation: recovery slot not backfilled: {e}"),
                    }
                }
                return Ok(());
            }
            Ok(false) => {
                // Not yet published — fall through to the normal resume path.
            }
            Err(e) => {
                log::error!(
                    "resume_rotation: resume_finalize_if_published failed for job {}: {e}",
                    job.id
                );
                return Err(e);
            }
        }
    }

    // Non-revoke (rotate) jobs resume via RecoverySource::Stashed.  The stash is
    // guaranteed to be present because rotate_keys writes it atomically in the same
    // tx as the job row (Phase 6 wedge-proof guarantee).  No guard needed here.

    let (master_key_old, master_key_new) = reconstruct_keys_from_stash(state, current_password)?;
    let ctx = RotationContext {
        master_key_old,
        master_key_new,
    };

    // Run the state-machine steps inside a block so a failure from any `?` is
    // logged at the command boundary before it propagates. Without this the
    // real error string (cloud write failure, epoch conflict, etc.) is invisible
    // in the log, and the frontend used to mask it behind a generic
    // "check your password and recovery phrase" fallback.
    let outcome: Result<(), String> = async {
        // Checked before the first write, and held here across the publish.
        let revoke_phrase = match job.state.as_str() {
            rstate::COMMIT_LOCAL | rstate::ENUMERATE_STRAGGLERS | rstate::PUBLISH_KEYRING
                if job.revoked_device_id.is_some() =>
            {
                Some(proven_revoke_phrase(provider, state, recovery_mnemonic, job).await?)
            }
            _ => None,
        };
        // Rotate reads its phrase from the stash.
        let recovery_source = match &revoke_phrase {
            Some(phrase) => RecoverySource::Supplied(phrase),
            None => RecoverySource::Stashed,
        };

        match job.state.as_str() {
            // Phase 4: no job is ever created at ENUMERATE or REENCRYPT state
            // (rotate_keys inserts directly at commit_local). These states are
            // unreachable on new rotations. If somehow we encounter them (e.g. an
            // orphaned job from a pre-Phase-4 code path), surface a clear error.
            rstate::ENUMERATE | rstate::REENCRYPT => {
                return Err(format!(
                    "resume_rotation: job {} is in legacy state '{}' that is no longer supported. \
                     Please abort and start a new rotation.",
                    job.id, job.state
                ));
            }
            rstate::COMMIT_LOCAL => {
                // The job was created by rotate_keys (which already inserted the
                // rotation_job row at commit_local) but crashed before commit_local_inner
                // completed. Resume by running commit_local_inner on the lazy path.
                // The new local password-wrap it produces is persisted to
                // settings + the boot file inside the call; nothing is threaded
                // into publish_keyring — the cloud device slot is metadata-only.
                commit_local_inner(
                    state,
                    job.id,
                    &ctx,
                    current_password,
                    boot_path,
                    Some(key_state),
                    rstate::PUBLISH_KEYRING, // lazy path: skip enumerate/reencrypt
                )
                .await?;

                // Read content epoch from DB (rotate_keys bumped it before creating the job).
                // A missing or unparseable value means the DB is in a broken state; do NOT
                // default to 0 — that silently skips writing _content.json on the cloud, leaving
                // the fleet permanently wedged (publish_keyring guards new_epoch > cloud_epoch).
                let new_content_epoch: u32 = {
                    let conn = state.lock()?;
                    let raw =
                        db::get_setting(&conn, db::CONTENT_KEY_EPOCH).map_err(|e| e.to_string())?;
                    match raw.as_deref().and_then(|s| s.parse().ok()) {
                        Some(v) => v,
                        None => {
                            return Err(format!(
                                "resume_rotation: cannot resume job {} — CONTENT_KEY_EPOCH is \
                                 missing or unreadable ({raw:?}); the DB may be corrupt. \
                                 Aborting to avoid silently skipping the _content.json publish.",
                                job.id
                            ))
                        }
                    }
                };

                publish_keyring(
                    provider,
                    state,
                    job.id,
                    &ctx,
                    recovery_source,
                    job.revoked_device_id.as_deref(),
                    new_content_epoch,
                )
                .await?;
            }
            rstate::ENUMERATE_STRAGGLERS | rstate::PUBLISH_KEYRING => {
                // Job reached publish state (commit_local completed).

                // Read content epoch from DB. Do NOT default to 0: a missing/corrupt
                // value means the DB is broken; defaulting would silently skip writing
                // _content.json (publish_keyring guards new_epoch > cloud_epoch), leaving
                // the fleet permanently wedged.
                let new_content_epoch: u32 = {
                    let conn = state.lock()?;
                    let raw =
                        db::get_setting(&conn, db::CONTENT_KEY_EPOCH).map_err(|e| e.to_string())?;
                    match raw.as_deref().and_then(|s| s.parse().ok()) {
                        Some(v) => v,
                        None => {
                            return Err(format!(
                                "resume_rotation: cannot resume job {} — CONTENT_KEY_EPOCH is \
                                 missing or unreadable ({raw:?}); the DB may be corrupt. \
                                 Aborting to avoid silently skipping the _content.json publish.",
                                job.id
                            ))
                        }
                    }
                };

                publish_keyring(
                    provider,
                    state,
                    job.id,
                    &ctx,
                    recovery_source,
                    job.revoked_device_id.as_deref(),
                    new_content_epoch,
                )
                .await?;
            }
            other => {
                return Err(format!("Unexpected rotation job state: '{other}'"));
            }
        }
        Ok(())
    }
    .await;

    if let Err(e) = &outcome {
        log::error!("resume_rotation: job {} failed: {e}", job.id);
    }
    outcome?;

    // Refresh in-memory key_state to master_new + new content-key list.
    //
    // rotate_keys (normal path) performs this in Step 5 after calling
    // commit_local_inner. resume_rotation skips that step, so after a crash-
    // resume the memory still holds master_old + the old epoch list.  New cloud
    // writes would silently use the revoked epoch key, and a change_password
    // right after resume would re-wrap the boot file under the stale master.
    //
    // Best-effort: if the DB read or decode fails, log and continue — the user
    // is still unlocked with the old key in memory, which is better than
    // returning an error and leaving the UI stuck. The next full unlock will
    // reload state from the boot file with the correct key.
    {
        let refresh_result: Result<(), String> = (|| {
            let list_hex = {
                let conn = state.lock()?;
                db::get_setting(&conn, db::WRAPPED_CONTENT_LIST)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| {
                        "resume_rotation: WRAPPED_CONTENT_LIST absent after rotation".to_string()
                    })?
            };
            let keys_map =
                crate::utils::encryption::decode_content_key_list(&ctx.master_key_new, &list_hex)
                    .map_err(|e| format!("resume_rotation: decode content list: {e}"))?;
            let latest_epoch: u32 = {
                let conn = state.lock()?;
                db::get_setting(&conn, db::CONTENT_KEY_EPOCH)
                    .map_err(|e| e.to_string())?
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| {
                        "resume_rotation: CONTENT_KEY_EPOCH missing after rotation".to_string()
                    })?
            };
            let db_key = key_state
                .with_db_key(|dk| {
                    let mut out = Zeroizing::new([0u8; 32]);
                    out.copy_from_slice(dk);
                    Ok(out)
                })
                .map_err(|e| format!("resume_rotation: read db_key: {e}"))?;
            key_state
                .replace_content_state(keys_map, latest_epoch, db_key, ctx.master_key_new.clone())
                .map(|_| ())
                .map_err(|e| format!("resume_rotation: replace_content_state: {e}"))
        })();
        if let Err(e) = refresh_result {
            log::warn!("resume_rotation: post-resume key_state refresh failed (non-fatal): {e}");
        } else {
            log::info!(
                "resume_rotation: key_state refreshed to master_new after crash-resume (job {})",
                job.id
            );
        }
    }

    if let Some(boot_path) = boot_path {
        backfill_boot_recovery_slot(
            boot_path,
            state,
            &ctx.master_key_new,
            BootWrapFields::AsLoaded,
        );
    }

    Ok(())
}

/// The caller's phrase for a revoke job that is not published yet, proven to be
/// this vault's: any 24 valid words would wrap the new master, and the real
/// phrase would then open nothing.
///
/// It must open a recovery slot to one of the job's two masters; every `Ok` is
/// such a phrase. (The phrase of the vault the cloud holds now, at another epoch,
/// ends the job in the conflict error instead: see below.) The cloud slot
/// holds the old one, or the new one when only `_meta.json` is missing. It can
/// also be absent, broken, or of another device's rotation. The slot in the
/// settings then proves the phrase, so that the right one always gets through:
/// the desktop's resume dialog cannot be dismissed. A rotation writes that slot
/// only at its finalize, so it still holds the old master here.
async fn proven_revoke_phrase<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    recovery_mnemonic: Option<&Zeroizing<String>>,
    job: &db::RotationJobRow,
) -> Result<bip39::Mnemonic, String> {
    let mnemonic = recovery_mnemonic.ok_or(REVOKE_PHRASE_REQUIRED_ERROR)?;
    let phrase = crate::utils::recovery::validate_recovery_mnemonic(mnemonic)?;
    let opens = |slot: &String| {
        slot_opens_to(slot, &phrase, &job.old_fingerprint)
            || slot_opens_to(slot, &phrase, &job.new_fingerprint)
    };

    let cloud_slot = read_usable_recovery_slot(provider).await?;
    if cloud_slot.as_ref().is_some_and(opens) {
        return Ok(phrase);
    }
    let local_slot = {
        let conn = state.lock()?;
        db::get_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY)
            .map_err(|e| e.to_string())?
            .filter(|slot| !slot.is_empty())
    };
    if local_slot.as_ref().is_some_and(opens) {
        return Ok(phrase);
    }
    // Another device rotated and reset the phrase: its user may hold only the
    // new one, and the resume dialog cannot be dismissed. This phrase is proven
    // for the cloud's vault, not for the job's masters, so it must never reach a
    // wrap: the job ends here in the epoch conflict, on the read that showed it.
    // Going on to `publish_keyring` would trust a second read of `_meta.json` to
    // show the same epoch, and a stale or hostile one would publish under it.
    if let Some(slot) = &cloud_slot {
        if let Some(meta) = kio::read_meta(provider).await.map_err(|e| e.to_string())? {
            if meta.epoch != job.old_epoch as u64
                && slot_opens_to(slot, &phrase, &meta.master_fingerprint)
            {
                return Err(abort_for_epoch_conflict(
                    state,
                    job.id,
                    meta.epoch,
                    job.old_epoch as u64,
                    job.state != rstate::COMMIT_LOCAL,
                )?);
            }
        }
    }
    Err(if cloud_slot.is_some() || local_slot.is_some() {
        RECOVERY_PHRASE_MISMATCH_ERROR.to_string()
    } else {
        "resume_rotation: no recovery slot in the cloud or on this device to check the \
         recovery phrase against"
            .to_string()
    })
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::db::schema::migrate;
    use crate::sync::keyring_v2::io::{
        read_meta, read_recovery, test_support::InMemoryKeyringProvider, write_meta, RECOVERY_PATH,
    };
    use crate::sync::keyring_v2::types::{KeyringMetaV2, RecoverySlotV2, KEYRING_V2_VERSION};
    use crate::sync::rotation::rotate::rotate_keys;
    use crate::utils::encryption::{
        encode_content_key_list, encrypt_data, generate_content_key, key_fingerprint,
    };
    use crate::utils::recovery::{
        derive_recovery_key, generate_recovery_mnemonic, validate_recovery_mnemonic,
    };

    const OLD_MASTER: [u8; 32] = [1u8; 32];
    const OTHER_MASTER: [u8; 32] = [3u8; 32];
    pub const PEER_ID: &str = "b1b2c3d4-e5f6-7890-abcd-ef1234567890";

    /// An unlocked vault in memory whose keyring is in the cloud.
    pub struct Vault {
        pub provider: InMemoryKeyringProvider,
        pub state: AppState,
        pub key_state: EncryptionKeyState,
        pub password: Zeroizing<String>,
        pub phrase: Zeroizing<String>,
    }

    impl Vault {
        pub async fn new() -> Self {
            let phrase = generate_recovery_mnemonic().unwrap();
            let fingerprint = hex::encode(key_fingerprint(&OLD_MASTER));
            let content_keys = BTreeMap::from([(1u32, Zeroizing::new(*generate_content_key()))]);

            let conn = rusqlite::Connection::open_in_memory().unwrap();
            migrate(&conn).unwrap();
            for (key, value) in [
                (db::DEVICE_ID_KEY, "a1b2c3d4-e5f6-7890-abcd-ef1234567890"),
                (db::CLOUD_MASTER_FINGERPRINT, &fingerprint),
                (
                    db::RECOVERY_WRAPPED_MASTER_KEY,
                    &slot_of(&OLD_MASTER, &phrase),
                ),
                (
                    db::WRAPPED_CONTENT_LIST,
                    &encode_content_key_list(&OLD_MASTER, &content_keys).unwrap(),
                ),
                (db::CONTENT_KEY_EPOCH, "1"),
            ] {
                db::set_setting(&conn, key, value).unwrap();
            }

            let key_state = EncryptionKeyState::new();
            key_state
                .set_content_state(
                    content_keys,
                    1,
                    Zeroizing::new([4u8; 32]),
                    Zeroizing::new(OLD_MASTER),
                )
                .unwrap();

            let provider = InMemoryKeyringProvider::new();
            let meta = KeyringMetaV2 {
                version: KEYRING_V2_VERSION,
                epoch: 1,
                master_fingerprint: fingerprint,
                content_epoch: 1,
                recovery_generation: 0,
                created_at: 0,
                updated_at: 0,
            };
            write_meta(&provider, &meta).await.unwrap();
            crate::sync::recovery::bootstrap_sync_control(&provider, 0)
                .await
                .unwrap();
            let vault = Self {
                provider,
                state: AppState::new(conn),
                key_state,
                password: Zeroizing::new("correct horse battery".to_string()),
                phrase,
            };
            vault
                .put_recovery_file(&recovery_file(&OLD_MASTER, &vault.phrase))
                .await;
            vault
        }

        async fn put_recovery_file(&self, bytes: &[u8]) {
            self.provider
                .write_file(RECOVERY_PATH, bytes)
                .await
                .unwrap();
        }

        /// The settings a rotation writes.
        pub fn settings(&self) -> Vec<Option<String>> {
            let conn = self.state.lock().unwrap();
            [
                db::RECOVERY_WRAPPED_MASTER_KEY,
                db::CLOUD_MASTER_FINGERPRINT,
                db::KEYRING_V2_LOCAL_EPOCH,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                db::KEK_SALT_KEY,
                db::WRAPPED_CONTENT_LIST,
                db::CONTENT_KEY_EPOCH,
                db::ROTATION_MASTER_OLD_WRAPPED_LOCAL,
                db::ROTATION_MASTER_NEW_WRAPPED_LOCAL,
            ]
            .map(|key| db::get_setting(&conn, key).unwrap())
            .to_vec()
        }

        /// The id and the state of the newest job.
        pub fn latest_job(&self) -> Option<(i64, String)> {
            let conn = self.state.lock().unwrap();
            db::find_latest_rotation_job(&conn)
                .unwrap()
                .map(|job| (job.id, job.state))
        }

        async fn resume(&self, phrase: Option<&Zeroizing<String>>) -> Result<(), String> {
            let job = db::find_active_rotation_job(&self.state.lock().unwrap())
                .unwrap()
                .unwrap();
            resume_rotation_inner(
                &self.provider,
                &self.state,
                &self.key_state,
                None,
                &self.password,
                phrase,
                &job,
            )
            .await
        }
    }

    fn slot_of(master: &[u8; 32], phrase: &str) -> String {
        let key = derive_recovery_key(&validate_recovery_mnemonic(phrase).unwrap());
        hex::encode(encrypt_data(&*key, &master[..]).unwrap())
    }

    fn recovery_file(master: &[u8; 32], phrase: &str) -> Vec<u8> {
        serde_json::to_vec(&RecoverySlotV2 {
            version: KEYRING_V2_VERSION,
            wrapped_master: slot_of(master, phrase),
            created_at: 0,
        })
        .unwrap()
    }

    /// Any 24 valid words would wrap the new master, and the vault's own phrase
    /// would then be dead. The right phrase must always finish: the desktop
    /// dialog cannot be dismissed, whatever `_recovery.json` holds by then.
    #[tokio::test]
    async fn a_resumed_revoke_accepts_only_the_phrase_of_this_vault() {
        #[derive(Debug, Clone, Copy)]
        enum CloudSlot {
            NotPublished,
            Published,
            OfAnotherMaster,
            Unparseable,
            Absent,
        }
        let mut failed = Vec::new();
        'rows: for (job_state, cloud) in [
            (rstate::COMMIT_LOCAL, CloudSlot::NotPublished),
            (rstate::PUBLISH_KEYRING, CloudSlot::NotPublished),
            (rstate::PUBLISH_KEYRING, CloudSlot::Published),
            (rstate::PUBLISH_KEYRING, CloudSlot::OfAnotherMaster),
            (rstate::PUBLISH_KEYRING, CloudSlot::Unparseable),
            (rstate::PUBLISH_KEYRING, CloudSlot::Absent),
        ] {
            let vault = Vault::new().await;
            let (job_id, ctx, _) = rotate_keys(
                &vault.provider,
                &vault.state,
                &vault.key_state,
                &vault.password,
                Some(PEER_ID),
                None,
                None,
            )
            .await
            .unwrap();
            db::update_rotation_job_state(&vault.state.lock().unwrap(), job_id, job_state).unwrap();
            match cloud {
                CloudSlot::NotPublished => {}
                CloudSlot::Published => {
                    let file = recovery_file(&ctx.master_key_new, &vault.phrase);
                    vault.put_recovery_file(&file).await;
                }
                CloudSlot::OfAnotherMaster => {
                    let file = recovery_file(&OTHER_MASTER, &vault.phrase);
                    vault.put_recovery_file(&file).await;
                }
                CloudSlot::Unparseable => vault.put_recovery_file(b"{ not json").await,
                CloudSlot::Absent => vault.provider.delete_file(RECOVERY_PATH).await.unwrap(),
            }

            let settings = vault.settings();
            let file = vault.provider.read_file(RECOVERY_PATH).await.ok();
            let other_phrase = generate_recovery_mnemonic().unwrap();
            for (case, phrase, expected) in [
                (
                    "another phrase",
                    Some(&other_phrase),
                    RECOVERY_PHRASE_MISMATCH_ERROR,
                ),
                ("no phrase", None, REVOKE_PHRASE_REQUIRED_ERROR),
            ] {
                let result = vault.resume(phrase).await;
                if result != Err(expected.to_string())
                    || vault.settings() != settings
                    || vault.provider.read_file(RECOVERY_PATH).await.ok() != file
                    || vault.latest_job() != Some((job_id, job_state.to_string()))
                {
                    failed.push(format!("{job_state}, {cloud:?}, {case}: {result:?}"));
                    // The job may be over: nothing left to resume in this row.
                    continue 'rows;
                }
            }

            let result = vault.resume(Some(&vault.phrase)).await;
            let slot = read_recovery(&vault.provider).await.unwrap().unwrap();
            let phrase = validate_recovery_mnemonic(&vault.phrase).unwrap();
            let new_fp = hex::encode(key_fingerprint(&ctx.master_key_new));
            if result != Ok(())
                || vault.latest_job() != Some((job_id, rstate::DONE.to_string()))
                || !slot_opens_to(&slot.wrapped_master, &phrase, &new_fp)
            {
                failed.push(format!("{job_state}, {cloud:?}, right phrase: {result:?}"));
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Another device rotated and reset the phrase meanwhile. Its phrase must
    /// reach the epoch conflict that ends the job, and only that: at the job's
    /// own epoch the publish would overwrite the keyring found there.
    #[tokio::test]
    async fn a_resumed_revoke_accepts_a_phrase_reset_elsewhere_only_to_end_in_the_conflict() {
        let mut failed = Vec::new();
        for job_state in [rstate::COMMIT_LOCAL, rstate::PUBLISH_KEYRING] {
            for (cloud_epoch, phrase_is_the_clouds, accepted) in
                [(1, true, false), (2, false, false), (2, true, true)]
            {
                let vault = Vault::new().await;
                let (job_id, _, _) = rotate_keys(
                    &vault.provider,
                    &vault.state,
                    &vault.key_state,
                    &vault.password,
                    Some(PEER_ID),
                    None,
                    None,
                )
                .await
                .unwrap();
                db::update_rotation_job_state(&vault.state.lock().unwrap(), job_id, job_state)
                    .unwrap();
                let cloud_phrase = generate_recovery_mnemonic().unwrap();
                let meta = KeyringMetaV2 {
                    epoch: cloud_epoch,
                    master_fingerprint: hex::encode(key_fingerprint(&OTHER_MASTER)),
                    ..read_meta(&vault.provider).await.unwrap().unwrap()
                };
                write_meta(&vault.provider, &meta).await.unwrap();
                vault
                    .put_recovery_file(&recovery_file(&OTHER_MASTER, &cloud_phrase))
                    .await;
                let settings = vault.settings();
                let cloud_writes = vault.provider.write_count();

                let phrase = if phrase_is_the_clouds {
                    cloud_phrase
                } else {
                    generate_recovery_mnemonic().unwrap()
                };
                let result = vault.resume(Some(&phrase)).await;

                // Accepted means ended there and then: no local commit, and no
                // second read of `_meta.json` that could disagree with the first.
                let as_expected = if accepted {
                    result.as_ref().is_err_and(|e| {
                        e.starts_with("Concurrent rotation conflict") && e.contains("force re-pair")
                    }) && vault.latest_job() == Some((job_id, rstate::ABORTED.to_string()))
                        && vault.settings() == settings
                } else {
                    result == Err(RECOVERY_PHRASE_MISMATCH_ERROR.to_string())
                        && vault.latest_job() == Some((job_id, job_state.to_string()))
                        && vault.settings() == settings
                };
                if !as_expected || vault.provider.write_count() != cloud_writes {
                    failed.push(format!(
                        "{job_state}, cloud epoch {cloud_epoch}, \
                         the cloud's phrase: {phrase_is_the_clouds}: {result:?}"
                    ));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }
}

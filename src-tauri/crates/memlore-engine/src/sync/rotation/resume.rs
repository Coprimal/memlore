//! Resume an interrupted rotation. Moved from the desktop
//! `commands/crypto.rs` (mobile M2d plan, task 2.5).

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::sync::keyring_v2::KeyringV2Io;
use crate::vault::recovery_slot::{backfill_boot_recovery_slot, BootWrapFields};
use crate::AppState;
use crate::EncryptionKeyState;

use super::commit::commit_local_inner;
use super::publish::{resume_finalize_if_published, REVOKE_PHRASE_REQUIRED_ERROR};
use super::state as rstate;
use super::{publish_keyring, reconstruct_keys_from_stash, RecoverySource, RotationContext};

/// Resume an interrupted rotation after a crash or app restart.
///
/// Only the device password is required unless the job is at `publish_keyring`
/// state, in which case the 24-word mnemonic is also required for revoke jobs.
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

                // Revoke needs the caller-supplied phrase; rotate reads from the stash.
                // Holder keeps the owned Mnemonic alive across the publish_keyring await.
                let mut revoke_parsed_holder: Option<bip39::Mnemonic> = None;
                if job.revoked_device_id.is_some() {
                    let mnemonic = recovery_mnemonic.ok_or_else(|| {
                        "24-word recovery phrase required to finalize revocation".to_string()
                    })?;
                    revoke_parsed_holder = Some(
                        crate::utils::recovery::validate_recovery_mnemonic(mnemonic)?,
                    );
                }
                let recovery_source = match &revoke_parsed_holder {
                    Some(m) => RecoverySource::Supplied(m),
                    None => RecoverySource::Stashed,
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

                // Revoke needs the caller-supplied phrase; rotate reads from the stash.
                // Holder keeps the owned Mnemonic alive across the publish_keyring await.
                let mut revoke_parsed_holder: Option<bip39::Mnemonic> = None;
                if job.revoked_device_id.is_some() {
                    let mnemonic = recovery_mnemonic
                        .ok_or_else(|| REVOKE_PHRASE_REQUIRED_ERROR.to_string())?;
                    revoke_parsed_holder = Some(
                        crate::utils::recovery::validate_recovery_mnemonic(mnemonic)?,
                    );
                }
                let recovery_source = match &revoke_parsed_holder {
                    Some(m) => RecoverySource::Supplied(m),
                    None => RecoverySource::Stashed,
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
                .set_content_state(keys_map, latest_epoch, db_key, ctx.master_key_new.clone())
                .map_err(|e| format!("resume_rotation: set_content_state: {e}"))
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

//! The account flows on top of the rotation state machine: rotate the master
//! key, reset the recovery phrase, revoke a device. Moved from the desktop
//! `commands/crypto.rs` (mobile M2d plan, task 2.4).
//!
//! The callers hold the sync guard, call [`verify_rotation_password`], check the
//! words of a typed phrase (or mint the new one) and build the provider before
//! they call an inner function. They restore the biometric unlock after it.

use std::path::Path;

use zeroize::Zeroizing;

use crate::db;
use crate::sync::keyring_v2::KeyringV2Io;
use crate::vault::onboard::onboard_validate_passphrase_inner;
use crate::vault::recovery_slot::{backfill_boot_recovery_slot, BootWrapFields};
use crate::vault::validate_password_length;
use crate::AppState;
use crate::EncryptionKeyState;

use super::rotate::rotate_keys;
use super::{publish_keyring, RecoverySource};

/// What the rotation flows return when the current password does not verify.
/// The frontend matches it. Same bytes as the error of
/// `vault::unlock::unlock_with_password`.
pub const INVALID_PASSWORD_ERROR: &str = "Invalid password";

/// Check the current password before a rotation: its length, then the stored
/// hash. Local only, so callers run it before any cloud I/O or state mutation.
pub fn verify_rotation_password(
    state: &AppState,
    current_password: &Zeroizing<String>,
) -> Result<(), String> {
    validate_password_length(current_password)?;

    let conn = state.lock()?;
    if !db::verify_password_hash(&conn, current_password).map_err(|e| e.to_string())? {
        return Err(INVALID_PASSWORD_ERROR.to_string());
    }
    Ok(())
}

/// Guard: the target of a revoke must not be the current device.
///
/// [`revoke_device_inner`] checks it too. The desktop command also calls it
/// before it builds the provider, so this refusal comes first there.
pub fn refuse_current_device_revoke(
    state: &AppState,
    target_device_id: &str,
) -> Result<(), String> {
    let conn = state.lock()?;
    let current_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
    if target_device_id == current_id {
        return Err("Cannot revoke the current device — use Sign Out instead.".to_string());
    }
    Ok(())
}

/// Revoke a peer device and rotate the master key.
///
/// This is the user-facing "Revoke Device" action. It:
/// 1. Guards that `target_device_id` is not the current device.
/// 2. Validates `recovery_mnemonic` against the cloud vault (via
///    `onboard_validate_passphrase_inner`) to confirm it is THIS vault's phrase,
///    not merely a syntactically valid BIP39 mnemonic.  Zero state mutation occurs
///    on mismatch.
/// 3. Runs the full rotation state machine (enumerate → reencrypt → commit_local
///    → enumerate_stragglers → publish_keyring → done).
/// 4. Deletes the revoked device slot from the cloud keyring and marks it
///    `is_revoked = 1` in the local `devices` table.
///
/// **Both `current_password` and `recovery_mnemonic` are required** (Option A
/// from the plan):
/// - `current_password` — to verify the caller and re-wrap the new master into
///   this device's **local** unlock material. It never produces a cloud wrap:
///   device slots are metadata-only.
/// - `recovery_mnemonic` — to write the fresh `_recovery.json`, the only cloud
///   master slot.
///
/// Without the 24-word phrase the vault loses its recovery property.
///
/// The Tauri-free body of the desktop `revoke_device` command.
pub async fn revoke_device_inner<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    key_state: &EncryptionKeyState,
    boot_path: Option<&Path>,
    target_device_id: &str,
    current_password: &Zeroizing<String>,
    recovery_mnemonic: &Zeroizing<String>,
) -> Result<(), String> {
    refuse_current_device_revoke(state, target_device_id)?;

    // Validate mnemonic early (before creating any job rows).
    let parsed = crate::utils::recovery::validate_recovery_mnemonic(recovery_mnemonic)
        .map_err(|e| format!("Invalid recovery mnemonic: {e}"))?;

    // Vault-match: confirm the supplied phrase is THIS vault's phrase by unwrapping
    // the cloud _recovery.json and verifying the master fingerprint against _meta.json.
    // This is a read-only cloud check — zero DB or cloud mutation on mismatch.
    // Must run BEFORE rotate_keys creates any job rows or DB state.
    // Let the inner, already user-facing messages through unchanged: it
    // distinguishes a genuinely wrong phrase ("Wrong recovery phrase…") from a
    // cloud/network failure (so an offline attempt with the CORRECT phrase is not
    // mislabeled as "wrong phrase"). Still fail-closed: any error returns before
    // rotate_keys mutates state.
    onboard_validate_passphrase_inner(provider, recovery_mnemonic).await?;

    // Phase 4 lazy path: generate new content key + new master, skip all cloud re-encryption.
    // Revoke uses RecoverySource::Supplied (caller-provided mnemonic) so no need to stash.
    let (rotation_id, ctx, new_content_epoch) = rotate_keys(
        provider,
        state,
        key_state,
        current_password,
        Some(target_device_id),
        None, // revoke uses Supplied, not Stashed
        boot_path,
    )
    .await?;

    // Publish new keyring with the caller-supplied recovery mnemonic.
    publish_keyring(
        provider,
        state,
        rotation_id,
        &ctx,
        RecoverySource::Supplied(&parsed),
        Some(target_device_id),
        new_content_epoch,
    )
    .await?;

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

/// Shared mechanical tail of [`rotate_master_key_inner`] and [`reset_recovery_phrase_inner`]:
/// `rotate_keys` → `publish_keyring(Stashed)`.
///
/// Divergent security heads stay in each caller (validate-existing phrase vs
/// mint-new phrase + vault-identity proof). Keeping one tail forces any future
/// guard added here onto both flows.
async fn finish_master_rotation<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    key_state: &EncryptionKeyState,
    boot_path: Option<&Path>,
    current_password: &str,
    recovery_mnemonic: &str,
) -> Result<(), String> {
    // Lazy rotate: generate new content key + new master, skip cloud re-encryption.
    // The recovery mnemonic is stashed atomically inside rotate_keys — the stash
    // guarantees publish_keyring(Stashed) can always find it.
    let (rotation_id, ctx, new_content_epoch) = rotate_keys(
        provider,
        state,
        key_state,
        current_password,
        None,                    // not revoking a specific device
        Some(recovery_mnemonic), // stash atomically — wedge-proof
        boot_path,
    )
    .await?;

    // Publish new keyring using the stashed mnemonic.
    // The recovery stash is cleared atomically inside finalize_publish_local when
    // the job transitions to `done` — no separate clear is needed here.
    publish_keyring(
        provider,
        state,
        rotation_id,
        &ctx,
        RecoverySource::Stashed,
        None, // not revoking
        new_content_epoch,
    )
    .await?;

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

/// Rotate the master key without revoking a specific device.
///
/// All other devices' slots are deleted. They carry no key material, so this
/// is a registry cleanup, not a key revocation: peers are locked out because
/// the master rotated and `_recovery.json` now needs the phrase. Each device
/// must re-pair via the `ForceRePairScreen` flow on its next sync, detected by
/// the epoch bump in `_meta.json`.
///
/// The recovery phrase is UNCHANGED — the caller supplies the current 24-word
/// phrase, which is first validated against the cloud vault (via
/// `onboard_validate_passphrase_inner`) and then stashed atomically inside
/// `rotate_keys`.  The stash is cleared atomically when the rotation job
/// transitions to `done` inside `finalize_publish_local`.
///
/// # Wedge-proof guarantee
///
/// `rotate_keys` writes `ROTATION_NEW_RECOVERY_MNEMONIC_STASH` in the **same
/// atomic tx** as the job row.  This means:
///   job-row-exists ⇒ stash-exists
/// so `publish_keyring(Stashed)` always finds the mnemonic, and crash-resume
/// via `resume_rotation` also resolves correctly.
///
/// # Vault-match guarantee
///
/// `onboard_validate_passphrase_inner` is called before `rotate_keys` creates
/// any job rows.  A wrong-but-valid BIP39 phrase is rejected with zero state
/// mutation, preventing `_recovery.json` from being overwritten with a key
/// derived from the wrong phrase.
///
/// The Tauri-free body of the desktop `rotate_master_key` command.
pub async fn rotate_master_key_inner<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    key_state: &EncryptionKeyState,
    boot_path: Option<&Path>,
    current_password: &Zeroizing<String>,
    recovery_mnemonic: &Zeroizing<String>,
) -> Result<(), String> {
    // Vault-match: confirm the supplied phrase is THIS vault's phrase by unwrapping
    // the cloud _recovery.json and verifying the master fingerprint against _meta.json.
    // This is a read-only cloud check — zero DB or cloud mutation on mismatch.
    // Must run BEFORE rotate_keys creates any job rows or DB state.
    // Let the inner, already user-facing messages through unchanged: it
    // distinguishes a genuinely wrong phrase ("Wrong recovery phrase…") from a
    // cloud/network failure (so an offline attempt with the CORRECT phrase is not
    // mislabeled as "wrong phrase"). Still fail-closed: any error returns before
    // rotate_keys mutates state.
    onboard_validate_passphrase_inner(provider, recovery_mnemonic).await?;

    finish_master_rotation(
        provider,
        state,
        key_state,
        boot_path,
        current_password,
        recovery_mnemonic,
    )
    .await
}

/// Full secret reset ("my 24 words leaked") — Flow G from the design doc
/// (`docs/how-sync-and-encryption-work.md` §1.6). Mints a NEW random master key **and** a
/// brand-new 24-word recovery phrase together, then publishes both.
///
/// This differs from `rotate_master_key` in exactly the two ways the phase
/// plan calls out, and nothing else — every other step (mint master_new +
/// content epoch N+1, re-wrap `_content.json`, bump `_meta.json`, lazy
/// rotation, crash-resume via the atomic stash) is the same `rotate_keys` +
/// `publish_keyring` machinery `rotate_master_key` uses:
///
/// 1. **No caller-supplied phrase is validated against the cloud vault
///    first.** `rotate_master_key` calls `onboard_validate_passphrase_inner`
///    before touching any state because it re-wraps the master under the
///    caller's EXISTING phrase — a wrong-but-valid phrase there would
///    silently overwrite `_recovery.json` under the wrong key. That risk
///    does not exist here: this command never derives from an existing
///    phrase, it mints a fresh one, so there is nothing to validate against.
/// 2. **Proof of vault ownership is `current_password` alone**, verified
///    locally exactly as every other rotation command does. The caller is
///    already unlocked, which is the same "vault-match guarantee" in
///    substance — the whole point of Flow G is to replace a phrase the user
///    no longer trusts, so requiring that phrase would defeat the flow.
///
/// The new mnemonic is stashed atomically inside `rotate_keys` (same
/// `ROTATION_NEW_RECOVERY_MNEMONIC_STASH` wedge-proof path: job-row-exists
/// ⇒ stash-exists) and surfaced to the UI via the EXISTING
/// `get_pending_rotation_recovery` / `confirm_rotation_recovery_saved` gate —
/// no new reveal command, no new persistence, no weakening of the "mnemonic
/// is never stored long-term" invariant. Crash-resume is identical to
/// `rotate_master_key`'s: `resume_rotation` drives an interrupted job
/// forward the same way regardless of which command created the stash.
///
/// Per design doc §5 Flow G, operation (a) — "new phrase, same master" — is
/// deliberately NOT offered (Drive revision history can retain a prior
/// `_recovery.json`, so it cannot reliably retire an old phrase on its own).
/// This command performs operation (c): new master AND new phrase together.
/// It is forward-only — it protects everything written after the reset and
/// nothing written before it, because lazy rotation never re-encrypts old
/// envelopes. The UI must state this plainly wherever the flow is offered.
///
/// The Tauri-free body of the desktop `reset_recovery_phrase` command. The
/// caller mints `new_mnemonic` with `generate_recovery_mnemonic` and owns
/// showing it to the user: the stash is gone once this returns `Ok`.
pub async fn reset_recovery_phrase_inner<P: KeyringV2Io>(
    provider: &P,
    state: &AppState,
    key_state: &EncryptionKeyState,
    boot_path: Option<&Path>,
    current_password: &Zeroizing<String>,
    new_mnemonic: &Zeroizing<String>,
) -> Result<(), String> {
    // ── Vault-identity proof (MUST run before anything is rewritten) ─────────
    //
    // Sibling commands (`rotate_master_key`, `revoke_device`) prove they are
    // operating on the right cloud vault by round-tripping the user's phrase
    // through `_recovery.json`: a phrase that unwraps to a master whose
    // fingerprint matches `_meta.json` can only belong to this vault. Flow G
    // mints a *new* phrase, so that proof is unavailable — and without a
    // replacement this command would happily overwrite `_recovery.json`,
    // `_content.json` and `_meta.json` of whatever vault the provider happens
    // to resolve to.
    //
    // The local master is the equivalent proof: it is already unlocked in
    // memory, and its fingerprint is exactly what `_meta.json` records. If they
    // disagree, the connected folder is a different vault (wrong account,
    // folder mixup) and continuing would permanently corrupt someone else's
    // keyring. Note `rotate_keys`' own fingerprint check is *conditional* on a
    // cached `CLOUD_MASTER_FINGERPRINT` being present, so it cannot be relied
    // on here — this check is unconditional by design.
    {
        let cloud_meta = crate::sync::keyring_v2::io::read_meta(provider)
            .await
            .map_err(|e| format!("reset_recovery_phrase: could not read cloud keyring: {e}"))?
            .ok_or_else(|| {
                "reset_recovery_phrase: no cloud keyring found — refusing to reset the recovery                  phrase against an unknown vault"
                    .to_string()
            })?;

        let local_fp = key_state.with_master(|master| {
            Ok(hex::encode(crate::utils::encryption::key_fingerprint(
                master,
            )))
        })?;

        if local_fp != cloud_meta.master_fingerprint {
            return Err(
                "reset_recovery_phrase: the connected cloud vault does not match this device's                  vault. Refusing to overwrite its recovery material."
                    .to_string(),
            );
        }
    }

    finish_master_rotation(
        provider,
        state,
        key_state,
        boot_path,
        current_password,
        new_mnemonic,
    )
    .await
}

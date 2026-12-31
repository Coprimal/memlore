//! Backfill of the recovery slot into the boot file. A rotation drops the slot
//! from the boot file when it commits the new master (the old slot opens the
//! dead one), and older vaults never had it there. Without it the 24-word
//! phrase cannot reset a forgotten password offline.

use std::path::Path;

use bip39::Mnemonic;

use crate::db;
use crate::db::EncryptionMode;
use crate::utils::encryption::key_fingerprint;
use crate::utils::{boot_file, boot_file::BootFile};
use crate::AppState;

use super::onboard::unwrap_master_with_recovery_key;

/// Whether `phrase` opens the recovery slot (hex) to the master with this
/// fingerprint (hex).
pub(crate) fn slot_opens_to(slot_hex: &str, phrase: &Mnemonic, master_fingerprint: &str) -> bool {
    let recovery_key = crate::utils::recovery::derive_recovery_key(phrase);
    unwrap_master_with_recovery_key(slot_hex, &recovery_key)
        .is_ok_and(|master| hex::encode(key_fingerprint(&master)) == master_fingerprint)
}

/// What [`backfill_boot_recovery_slot`] writes for the boot fields around the
/// slot.
pub enum BootWrapFields<'a> {
    /// The password unlock: the password wrap it just opened, and no
    /// `migration_in_progress` marker (the DB is on its `db_key` by then).
    PasswordUnlock {
        kek_salt_hex: &'a str,
        wrapped_hex: &'a str,
    },
    /// Every other caller: all fields but the slot stay as loaded.
    AsLoaded,
}

/// Copy the recovery slot from the DB settings into the boot file, when the
/// boot file has none. Best-effort: it logs a failure and never fails its
/// caller. The real DB must be open in `state`; `master` is the live master.
///
/// CRITICAL guard: `RECOVERY_WRAPPED_MASTER_KEY` and CLOUD_MASTER_FINGERPRINT
/// are co-written at every site (setup, onboard, rotation publish), so
/// the fingerprint always identifies the master the recovery slot
/// currently wraps. During a rotation window (commit_local has
/// written the NEW master but publish_keyring has not yet
/// refreshed the slot + fingerprint) the stored fingerprint is the
/// OLD master while `master` is NEW. Backfilling the stale slot there
/// would permanently poison the boot file (a correct recovery phrase
/// would then unwrap the dead OLD master and be wrongly rejected).
/// So we only backfill when the live master's fingerprint
/// matches the stored one, proving the slot wraps THIS master. This
/// is immune to every rotation/abort interleaving without reasoning
/// about job states. A slot stored by a resumed rotation was opened with the
/// phrase, or built from the live master, before it was stored.
///
/// The fingerprint proves nothing for a vault that the old stale-slot bug
/// already hit: it holds the new fingerprint beside a dead slot.
/// TODO(later): see docs/LATER.md ("Mobile M2d notes").
pub fn backfill_boot_recovery_slot(
    boot_path: &Path,
    state: &AppState,
    master: &[u8; 32],
    fields: BootWrapFields<'_>,
) {
    let live_fp = hex::encode(key_fingerprint(master));
    // The boot file is read and written under the DB lock, which
    // `change_password` also holds until its own boot save: otherwise this
    // could write an older copy over the new password wraps.
    let _ = state.with_conn(|c| {
        let slot = db::get_setting(c, db::RECOVERY_WRAPPED_MASTER_KEY)
            .map_err(|e| e.to_string())?
            .filter(|s| !s.is_empty());
        let stored_fp =
            db::get_setting(c, db::CLOUD_MASTER_FINGERPRINT).map_err(|e| e.to_string())?;
        if let (Some(slot), Some(stored_fp)) = (slot, stored_fp) {
            if stored_fp == live_fp {
                write_slot(boot_path, slot, fields);
            } else {
                log::info!(
                    "skipping recovery slot backfill: stored fingerprint does not match \
                     the live master (likely an in-flight rotation); will retry next unlock"
                );
            }
        }
        Ok(())
    });
}

/// The boot-file half of [`backfill_boot_recovery_slot`].
fn write_slot(boot_path: &Path, slot: String, fields: BootWrapFields<'_>) {
    // A load() failure here means the on-disk boot file exists but is
    // invalid (e.g. hand-corrupted). This backfill must never fail (or
    // brick) an unlock or a rotation that has already succeeded, so skip it
    // and log rather than defaulting to an empty BootFile (which would
    // silently drop wrapped_content_list/wrapped_db_key/
    // master_wrapped_db_key from the write below) or propagating the error.
    let current_boot = match boot_file::load(boot_path) {
        Ok(boot) => boot,
        Err(e) => {
            log::warn!(
                "recovery slot backfill: failed to re-read boot file ({e}); \
                 skipping backfill this unlock"
            );
            return;
        }
    };
    if current_boot.recovery_wrapped.is_some() {
        return;
    }

    let backfilled = match fields {
        BootWrapFields::PasswordUnlock {
            kek_salt_hex,
            wrapped_hex,
        } => BootFile {
            mode: EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.to_owned()),
            wrapped_key: Some(wrapped_hex.to_owned()),
            recovery_wrapped: Some(slot),
            migration_in_progress: None,
            ..current_boot
        },
        BootWrapFields::AsLoaded => {
            // load() reads a missing file as mode=unset. Never write that back:
            // startup takes an unset boot file for a fresh install.
            if current_boot.mode != EncryptionMode::Password {
                log::warn!("recovery slot backfill: boot file is not in password mode; skipping");
                return;
            }
            BootFile {
                recovery_wrapped: Some(slot),
                ..current_boot
            }
        }
    };
    if let Err(e) = boot_file::save(&backfilled, boot_path) {
        log::warn!("recovery slot backfill into boot file failed: {e}");
    } else {
        log::info!("backfilled recovery slot into boot file");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;
    use zeroize::Zeroizing;

    use super::*;
    use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
    use crate::sync::rotation::account::{
        reset_recovery_phrase_inner, revoke_device_inner, rotate_master_key_inner,
    };
    use crate::sync::rotation::resume::resume_rotation_inner;
    use crate::sync::rotation::rotate::rotate_keys;
    use crate::sync::rotation::{publish_keyring, state as job_state, RecoverySource};
    use crate::utils::encryption::KdfParams;
    use crate::utils::recovery::generate_recovery_mnemonic;
    use crate::vault::biometric::FakeKeystoreHooks;
    use crate::vault::{recover, setup, startup};
    use crate::EncryptionKeyState;

    const PASSWORD: &str = "correct horse battery";
    const MARKER: &str = "test_written_before_rotation";

    /// A real, unlocked vault on disk and its keyring in the cloud.
    struct Vault {
        _dir: TempDir,
        db_path: PathBuf,
        boot_path: PathBuf,
        state: AppState,
        key_state: EncryptionKeyState,
        provider: InMemoryKeyringProvider,
        phrase: Zeroizing<String>,
        hooks: FakeKeystoreHooks,
    }

    impl Vault {
        async fn new() -> Self {
            let hooks = FakeKeystoreHooks::default();
            let dir = TempDir::new().unwrap();
            let db_path = dir.path().join("memlore.db");
            let key_state = EncryptionKeyState::new();
            let (conn, _) = startup::startup_init(&db_path, &key_state, &hooks).unwrap();
            let state = AppState::new(conn);
            let handle = setup::begin_first_time_setup_inner(
                &state.lock().unwrap(),
                PASSWORD,
                "test device",
                KdfParams::FAST,
            )
            .unwrap();
            let answers: Vec<String> = handle
                .challenge_indices
                .iter()
                .map(|&i| handle.mnemonic[i].clone())
                .collect();
            setup::confirm_first_time_setup(
                &db_path,
                &state,
                &key_state,
                &handle.setup_id,
                &answers,
                PASSWORD,
                None,
                None,
                &hooks,
            )
            .unwrap();
            db::set_setting(&state.lock().unwrap(), MARKER, "kept").unwrap();

            let provider = InMemoryKeyringProvider::new();
            crate::sync::keyring_publish::try_reupload_keyring_with_provider(
                &state, &provider, &key_state,
            )
            .await
            .unwrap();
            crate::sync::recovery::bootstrap_sync_control(&provider, 1)
                .await
                .unwrap();
            Self {
                boot_path: boot_file::boot_path(&db_path),
                _dir: dir,
                db_path,
                state,
                key_state,
                provider,
                phrase: Zeroizing::new(handle.mnemonic.join(" ")),
                hooks,
            }
        }

        fn boot(&self) -> BootFile {
            boot_file::load(&self.boot_path).unwrap()
        }

        fn setting(&self, key: &str) -> String {
            db::get_setting(&self.state.lock().unwrap(), key)
                .unwrap()
                .unwrap()
        }

        fn master_fingerprint(&self) -> String {
            self.key_state
                .with_master(|m| Ok(hex::encode(key_fingerprint(m))))
                .unwrap()
        }

        /// Rotate up to the local commit, optionally publish too (then with the
        /// local side put back to before the finalize), and resume the job.
        async fn interrupt_and_resume(&self, published: bool) {
            let old_slot = self.setting(db::RECOVERY_WRAPPED_MASTER_KEY);
            let old_fp = self.setting(db::CLOUD_MASTER_FINGERPRINT);
            let (job_id, ctx, content_epoch) = rotate_keys(
                &self.provider,
                &self.state,
                &self.key_state,
                PASSWORD,
                None,
                Some(&self.phrase),
                Some(&self.boot_path),
            )
            .await
            .unwrap();
            assert!(
                self.boot().recovery_wrapped.is_none(),
                "the local commit must drop the old slot"
            );
            if published {
                publish_keyring(
                    &self.provider,
                    &self.state,
                    job_id,
                    &ctx,
                    RecoverySource::Stashed,
                    None,
                    content_epoch,
                )
                .await
                .unwrap();
                let conn = self.state.lock().unwrap();
                db::set_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY, &old_slot).unwrap();
                db::set_setting(&conn, db::CLOUD_MASTER_FINGERPRINT, &old_fp).unwrap();
                db::set_rotation_recovery_stash(&conn, &self.phrase).unwrap();
                db::update_rotation_job_state(&conn, job_id, job_state::PUBLISH_KEYRING).unwrap();
            }
            let job = db::find_active_rotation_job(&self.state.lock().unwrap())
                .unwrap()
                .unwrap();
            resume_rotation_inner(
                &self.provider,
                &self.state,
                &self.key_state,
                Some(&self.boot_path),
                &Zeroizing::new(PASSWORD.to_string()),
                None,
                &job,
            )
            .await
            .unwrap();
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Flow {
        Rotate,
        Reset,
        Revoke,
        Resume,
        ResumeAlreadyPublished,
    }

    /// Whatever finished the rotation, the phrase resets a forgotten password
    /// at once, with no password unlock in between.
    #[tokio::test]
    async fn the_phrase_recovers_offline_right_after_a_rotation() {
        for flow in [
            Flow::Rotate,
            Flow::Reset,
            Flow::Revoke,
            Flow::Resume,
            Flow::ResumeAlreadyPublished,
        ] {
            let vault = Vault::new().await;
            assert!(vault.boot().recovery_wrapped.is_some(), "{flow:?}");
            let old_master = vault.master_fingerprint();
            let password = Zeroizing::new(PASSWORD.to_string());
            let mut phrase = vault.phrase.clone();
            let boot_path = Some(vault.boot_path.as_path());
            match flow {
                Flow::Rotate => rotate_master_key_inner(
                    &vault.provider,
                    &vault.state,
                    &vault.key_state,
                    boot_path,
                    &password,
                    &phrase,
                )
                .await
                .unwrap(),
                Flow::Reset => {
                    phrase = generate_recovery_mnemonic().unwrap();
                    reset_recovery_phrase_inner(
                        &vault.provider,
                        &vault.state,
                        &vault.key_state,
                        boot_path,
                        &password,
                        &phrase,
                        false,
                    )
                    .await
                    .unwrap()
                }
                Flow::Revoke => revoke_device_inner(
                    &vault.provider,
                    &vault.state,
                    &vault.key_state,
                    boot_path,
                    "b1b2c3d4-e5f6-7890-abcd-ef1234567890",
                    &password,
                    &phrase,
                )
                .await
                .unwrap(),
                Flow::Resume => vault.interrupt_and_resume(false).await,
                Flow::ResumeAlreadyPublished => vault.interrupt_and_resume(true).await,
            }
            let new_master = vault.master_fingerprint();
            assert_ne!(new_master, old_master, "{flow:?}");

            // Forget the password: lock, start cold, recover with the phrase.
            vault.key_state.clear_key().unwrap();
            let (placeholder, _) =
                startup::startup_init(&vault.db_path, &vault.key_state, &vault.hooks).unwrap();
            vault.state.set_connection(placeholder).unwrap();
            recover::recover_with_passphrase(
                &vault.db_path,
                &vault.state,
                &vault.key_state,
                &phrase,
                &Zeroizing::new("another horse battery".to_string()),
                &vault.hooks,
            )
            .unwrap_or_else(|e| panic!("{flow:?}: {e}"));

            assert_eq!(vault.master_fingerprint(), new_master, "{flow:?}");
            assert_eq!(vault.setting(MARKER), "kept", "{flow:?}");
        }
    }

    /// A slot that may wrap another master never reaches the boot file. The
    /// same vault with the right fingerprint gets it, and nothing else changes.
    #[tokio::test]
    async fn the_slot_is_written_only_for_the_live_master() {
        let vault = Vault::new().await;
        let complete = vault.boot();
        let without_slot = BootFile {
            recovery_wrapped: None,
            ..complete.clone()
        };
        boot_file::save(&without_slot, &vault.boot_path).unwrap();
        let before = std::fs::read(&vault.boot_path).unwrap();
        let live_fp = vault.master_fingerprint();
        let backfill = || {
            let master = vault
                .key_state
                .with_master(|m| Ok(Zeroizing::new(*m)))
                .unwrap();
            backfill_boot_recovery_slot(
                &vault.boot_path,
                &vault.state,
                &master,
                BootWrapFields::AsLoaded,
            );
            std::fs::read(&vault.boot_path).unwrap()
        };
        let set_fp = |fp: &str| {
            let conn = vault.state.lock().unwrap();
            db::set_setting(&conn, db::CLOUD_MASTER_FINGERPRINT, fp).unwrap();
        };

        set_fp(&hex::encode(key_fingerprint(&[9u8; 32])));
        assert!(backfill() == before, "a foreign slot was written");

        set_fp(&live_fp);
        backfill();
        assert!(
            vault.boot() == complete,
            "only the slot must come back, all other fields as loaded"
        );
    }
}

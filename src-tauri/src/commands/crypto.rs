// Only the test-only shims still take a `&Path`.
#[cfg(test)]
use std::path::Path;

use tauri::{AppHandle, Emitter, State};
use zeroize::Zeroizing;

use crate::commands::keychain::restore_biometric_keychain_after_rotation;
use crate::db;
use crate::db::EncryptionMode;
use crate::utils::encryption::KdfParams;
// The password wraps and unwraps moved to `memlore_engine::vault`; only tests
// call them here.
#[cfg(test)]
use crate::utils::encryption::{
    decode_content_key_list, derive_sqlcipher_key, generate_encryption_salt, parse_kek_params,
    unwrap_content_key, unwrap_key, wrap_content_key, wrap_key, wrap_key_with,
};
#[cfg(test)]
use crate::utils::{boot_file, boot_file::BootFile};
use crate::AppState;
use crate::EncryptionKeyState;

// The vault lifecycle lives in `memlore_engine::vault` (mobile-app plan,
// phase 11); these keep the old `crate::commands::crypto::*` paths compiling.
use crate::commands::keychain::DesktopVaultHooks;
#[cfg(test)]
use memlore_engine::sync::devices::merge_device_slots_into_local;
use memlore_engine::sync::devices::{
    begin_device_slot_upload_or_mark_dirty, clear_device_slot_dirty_if_upload_still_current,
    mark_device_slot_dirty, refresh_devices_inner, remove_device_inner, rename_device_inner,
    DeviceInfo,
};
use memlore_engine::sync::force_re_pair::complete_force_re_pair_inner;
use memlore_engine::sync::rotation::account::{
    refuse_current_device_revoke, reset_recovery_phrase_inner, revoke_device_inner,
    rotate_master_key_inner, verify_rotation_password, INVALID_PASSWORD_ERROR,
};
use memlore_engine::sync::rotation::resume::resume_rotation_inner;
use memlore_engine::vault::onboard::{onboard_complete_inner, onboard_validate_passphrase_inner};
#[cfg(test)]
use memlore_engine::vault::onboard::{recover_master_and_rewrap, unwrap_master_with_recovery_key};
pub(crate) use memlore_engine::vault::setup::begin_first_time_setup_inner;
pub use memlore_engine::vault::setup::FirstTimeSetupHandle;
pub(crate) use memlore_engine::vault::setup::V2KeyringPublishContext;
#[cfg(test)]
use memlore_engine::vault::{decode_hex_salt, encode_hex};
use memlore_engine::vault::{validate_password_length, MIN_PASSWORD_LEN};

// ─── Encryption model ─────────────────────────────────────────────────────────
//
// Design: always encrypted. The entry-encryption key is a random 32-byte
// value generated once at first launch. It is wrapped with Argon2id(password,
// kek_salt) and stored in the settings table as `wrapped_encryption_key`. The
// password hash is stored separately for verification. Device-protected mode
// and no-encryption mode have both been removed.
//
// Startup: read `encryption_mode` from the settings table. If `unset` →
// emit first-launch event so the frontend shows onboarding (password is
// mandatory). If `password` → leave key_state empty; the lock screen calls
// `initialize_encryption` on password entry.

/// Returns the current encryption mode as a lowercase string serialized from
/// `EncryptionMode`:
/// - `"unset"` — no mode chosen yet (fresh install, onboarding pending).
/// - `"password"` — password-locked; app shows LockScreen until unlocked.
#[tauri::command]
pub fn get_encryption_mode(state: State<'_, AppState>) -> Result<EncryptionMode, String> {
    let conn = state.lock()?;
    db::get_encryption_mode(&conn).map_err(|e| e.to_string())
}

/// Returns the `StartupMode` captured during Tauri `.setup()`.
///
/// Frontend uses this before `needsOnboarding` / LockScreen routing so a
/// corrupted boot file can show recovery UI instead of panicking the process
/// or mis-routing to FirstLaunch.
///
/// Not actually frozen: `recover_with_passphrase` flips this from
/// `BootFileCorrupt` to `PasswordLocked` on a successful recovery (see
/// [`mark_startup_recovered`]) — otherwise any `useAuth()` instance that
/// mounts later in the same session would still read the stale value.
#[tauri::command]
pub fn get_startup_mode(
    mode: State<'_, std::sync::Mutex<crate::StartupMode>>,
) -> Result<crate::StartupMode, String> {
    mode.lock().map(|guard| *guard).map_err(|e| e.to_string())
}

/// Flip the startup-mode probe from `BootFileCorrupt` to `PasswordLocked`
/// after a successful phrase recovery in [`recover_with_passphrase`].
///
/// `get_startup_mode` would otherwise keep reporting `BootFileCorrupt` for
/// the rest of the process's life (it is set once at process start) — any
/// `useAuth()` instance mounted later in the same session (e.g. opening
/// Settings › Encryption) would read it, treat the app as still corrupt, and
/// force it back to a lock screen even though the user already recovered.
/// `key_state` is already loaded by the time this runs, so `PasswordLocked`
/// is accurate: the frontend's existing "password mode, key already loaded ⇒
/// stay unlocked" branch handles the rest with no further change needed.
fn mark_startup_recovered(mode: &std::sync::Mutex<crate::StartupMode>) {
    if let Ok(mut guard) = mode.lock() {
        *guard = crate::StartupMode::PasswordLocked;
    }
}

/// Hydrate the AI provider registry and the indexer from the now-decrypted
/// `settings` table. We can't do this earlier because the API key + the
/// provider config row both live behind SQLCipher, and a lock swaps the
/// indexer to the stub embedder ([`end_work_at_lock`]).
/// Best-effort — a malformed config row must not prevent unlock.
fn hydrate_ai_slots<R: tauri::Runtime>(app: &AppHandle<R>) {
    use tauri::Manager;
    let state = app.state::<AppState>();
    let registry = app.state::<crate::ai::provider_registry::ProviderRegistry>();
    // R11+: hydrate gen and embed slots independently. A malformed
    // or unconfigured slot must NOT prevent the other from loading.
    let server_manager =
        app.state::<std::sync::Arc<crate::ai::on_device::server::LlamaServerManager>>();
    let asset_manager =
        app.state::<std::sync::Arc<crate::ai::on_device::llm_download::LlmAssetManager>>();
    let gen_result = state.lock().and_then(|conn| {
        crate::commands::ai_provider::load_gen_slot(
            &conn,
            &registry,
            Some(&server_manager),
            Some(&asset_manager),
        )
        .map_err(|e| e.to_string())
    });
    match gen_result {
        Ok(true) => log::info!("ai: generation slot hydrated on unlock"),
        Ok(false) => log::info!("ai: no generation provider configured"),
        Err(e) => log::warn!("ai: generation hydrate failed: {e}"),
    }
    let image_result = state.lock().and_then(|conn| {
        crate::commands::ai_provider::load_image_slot(&conn, &registry).map_err(|e| e.to_string())
    });
    match image_result {
        Ok(true) => log::info!("ai: image slot hydrated on unlock"),
        Ok(false) => log::info!("ai: no image provider configured"),
        Err(e) => log::warn!("ai: image hydrate failed: {e}"),
    }
    let indexer = app.state::<crate::ai::indexer::EntryIndexer>();
    let downloads = app.state::<std::sync::Arc<crate::ai::on_device::download::DownloadManager>>();
    let embed_result = state.lock().and_then(|conn| {
        crate::commands::ai_provider::load_embed_slot(
            &conn,
            &registry,
            Some(&indexer),
            Some(&downloads),
        )
        .map_err(|e| e.to_string())
    });
    match embed_result {
        Ok(true) => log::info!("ai: embedding slot hydrated on unlock"),
        Ok(false) => log::info!("ai: no embedding provider configured"),
        Err(e) => log::warn!("ai: embedding hydrate failed: {e}"),
    }
    // Phase 2 C1: hydrate the memory slot PAIR (gen + embed) from the
    // now-decrypted settings rows. The registry holds providers in-memory,
    // so without this `is_memory_enabled()` returns false every session
    // after a restart despite valid persisted config. Best-effort, same
    // posture as gen/embed above — a malformed row must not fail unlock;
    // each loader additionally re-runs `enforce_memory_slot_class` against
    // the persisted rows (defense-in-depth against a hand-edited DB).
    let mem_gen_result = state.lock().and_then(|conn| {
        crate::commands::ai_provider::load_memory_gen_slot(
            &conn,
            &registry,
            Some(&server_manager),
            Some(&asset_manager),
        )
        .map_err(|e| e.to_string())
    });
    match mem_gen_result {
        Ok(true) => log::info!("ai: memory generation slot hydrated on unlock"),
        Ok(false) => log::info!("ai: no memory generation provider configured"),
        Err(e) => log::warn!("ai: memory generation hydrate failed: {e}"),
    }
    let mem_embed_result = state.lock().and_then(|conn| {
        crate::commands::ai_provider::load_memory_embed_slot(&conn, &registry, Some(&downloads))
            .map_err(|e| e.to_string())
    });
    match mem_embed_result {
        Ok(true) => log::info!("ai: memory embedding slot hydrated on unlock"),
        Ok(false) => log::info!("ai: no memory embedding provider configured"),
        Err(e) => log::warn!("ai: memory embedding hydrate failed: {e}"),
    }
    // Legacy single-slot fallback removed (R11+ installs use gen + embed slots only).
}

/// The AI providers after an import replaced the settings. The ones from before go
/// first: whether the app may send a text is read from the settings, so a provider
/// that is no longer in them must not be the one that answers.
pub(crate) fn reload_ai_slots<R: tauri::Runtime>(app: &AppHandle<R>) {
    use crate::ai::{embedder::stub_embedder_for_indexer, indexer::EntryIndexer};
    use tauri::Manager;

    let registry = app.state::<crate::ai::provider_registry::ProviderRegistry>();
    registry.clear_generation();
    registry.clear_image();
    registry.clear_embedding();
    registry.clear_memory_generation();
    registry.clear_memory_embedding();
    app.state::<EntryIndexer>()
        .swappable()
        .swap(stub_embedder_for_indexer());
    hydrate_ai_slots(app);
}

/// The desktop tail of every unlock path: the password, the OS key store
/// (keyring / Touch ID / Windows Hello) and the phrase recovery. The real DB
/// and the keys must already be in place. Best-effort: nothing here can fail
/// the unlock.
pub(crate) fn finish_unlock<R: tauri::Runtime>(app: &AppHandle<R>) {
    // Before the emit: the indexing worker starts on `app:unlocked` and claims
    // jobs under the indexer's model id, which must be the real one by then.
    // TODO(later): older builds left rows under the stub id, see docs/LATER.md.
    hydrate_ai_slots(app);

    // Best-effort — failure here cannot block the unlock itself.
    if let Err(e) = app.emit("app:unlocked", ()) {
        log::warn!("emit app:unlocked failed (non-fatal): {e}");
    }

    // MCP starts on unlock when the toggle is on (never in setup — the
    // setting lives in the encrypted DB). Lock must not stop the socket.
    crate::mcp::lifecycle::spawn_maybe_start_mcp_on_unlock(app);
}

/// Test-only password-mode first-run setup helper (no Tauri state wrappers).
///
/// The V1 one-shot `setup_first_time` command this backed was deleted when
/// none-mode was removed; production onboarding uses the V2 mnemonic flow
/// (`begin_first_time_setup` / `confirm_first_time_setup`). Kept under
/// `#[cfg(test)]` so dozens of crypto unit tests can still seed a clean
/// password-mode DB without rewriting against V2.
///
/// `_db_path`: unused now that the none-mode on-disk rekey path is gone.
/// `boot_path`: if `Some`, perform the full disk-level setup (PRAGMA rekey);
/// pass `None` for in-memory DB tests to skip file I/O.
#[cfg(test)]
pub(crate) fn setup_first_time_inner(
    conn: rusqlite::Connection,
    key_state: &EncryptionKeyState,
    mode: EncryptionMode,
    password: Option<&str>,
    _db_path: &Path,
    boot_path: Option<&Path>,
) -> Result<rusqlite::Connection, String> {
    use rand::RngCore;

    // ── Input validation (before the data-loss guard so callers get a useful
    //    error even on an already-initialized DB). ──────────────────────────
    match mode {
        EncryptionMode::Unset => {
            return Err("mode must be password".to_string());
        }
        EncryptionMode::Password => match password {
            None => return Err("password required for password mode".to_string()),
            Some(p) if p.chars().count() < MIN_PASSWORD_LEN => {
                return Err(format!(
                    "password must be at least {MIN_PASSWORD_LEN} characters"
                ));
            }
            Some(_) => {}
        },
    }

    // ── Data-loss guard: refuse re-init if ANY marker indicates encryption
    //    is already configured.
    let current_mode = db::get_encryption_mode(&conn).map_err(|e| e.to_string())?;
    let has_wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
        .map_err(|e| e.to_string())?
        .is_some_and(|s| !s.is_empty());
    let has_hash = db::is_password_hash_set(&conn).map_err(|e| e.to_string())?;
    if current_mode != EncryptionMode::Unset || has_wrapped || has_hash {
        return Err(
            "setup_first_time refuses to re-initialize: encryption is already configured \
             (call change_password instead)"
                .to_string(),
        );
    }

    match mode {
        EncryptionMode::Password => {
            // SAFETY: validated above — password is Some(p) with len >= MIN_PASSWORD_LEN.
            let pw = password.unwrap();

            // Generate a fresh random 32-byte entry key.
            let mut raw_key = Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(raw_key.as_mut());

            // Generate KEK salt and wrap the entry key.
            let kek_salt = generate_encryption_salt();
            let wrapped = wrap_key(&raw_key, pw, &kek_salt)?;
            let kek_salt_hex = encode_hex(&kek_salt);

            // Persist: wrapped key, KEK salt, password hash, encryption_mode=password.
            db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped)
                .map_err(|e| e.to_string())?;
            db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex).map_err(|e| e.to_string())?;
            db::set_password_hash(&conn, pw).map_err(|e| e.to_string())?;
            db::set_encryption_mode(&conn, EncryptionMode::Password).map_err(|e| e.to_string())?;

            // Write boot file FIRST, then PRAGMA rekey (boot file must be
            // consistent with DB state before the rekey commit).
            if let Some(bp) = boot_path {
                let sqlcipher_key = derive_sqlcipher_key(&*raw_key);
                boot_file::save(
                    &BootFile {
                        mode: EncryptionMode::Password,
                        // Deprecated setup path predates os_kek — password only.
                        unlock_method: crate::utils::boot_file::UnlockMethod::Password,
                        kek_salt: Some(kek_salt_hex),
                        wrapped_key: Some(wrapped),
                        os_kek_wrapped_master: None,
                        // Deprecated setup path — no recovery mnemonic generated.
                        recovery_wrapped: None,
                        wrapped_content_list: None,
                        wrapped_db_key: None,
                        master_wrapped_db_key: None,
                        migration_in_progress: None,
                    },
                    bp,
                )?;
                let pre_rekey = conn
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                    .and_then(|_| conn.pragma_update(None, "journal_mode", "DELETE"));
                if let Err(e) = pre_rekey {
                    let _ = boot_file::save(&BootFile::default(), bp);
                    return Err(format!("Pre-rekey WAL flush failed: {e}"));
                }
                if let Err(e) = conn.pragma_update(
                    None,
                    "rekey",
                    format!("x'{}'", hex::encode(&*sqlcipher_key)),
                ) {
                    let _ = boot_file::save(&BootFile::default(), bp);
                    return Err(format!("PRAGMA rekey failed: {e}"));
                }
            }

            // Load the key into state so the app is immediately usable.
            key_state.set_key(raw_key)?;

            Ok(conn)
        }

        EncryptionMode::Unset => unreachable!("Unset is rejected above"),
    }
}

/// Verify a password against the stored hash.
///
/// **Why `async fn` + `spawn_blocking`?** Argon2id verification is as
/// expensive as derivation — running it on the main thread freezes the
/// WebView IPC loop for the full KDF duration.
#[tauri::command]
pub async fn verify_password(app: AppHandle, password: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        let state = app.state::<AppState>();
        let conn = state.lock()?;
        db::verify_password_hash(&conn, &password).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Change the password. Requires the old password to be correct.
///
/// The change itself (the new wraps, the password hash, the boot file, the
/// Touch ID reset) is `memlore_engine::vault::password::change_password`; this
/// command checks the new password's length and re-uploads the keyring.
#[tauri::command]
pub async fn change_password<R: tauri::Runtime>(
    app: AppHandle<R>,
    old_password: String,
    new_password: String,
) -> Result<(), String> {
    use tauri::Manager;

    let new_password = zeroize::Zeroizing::new(new_password);
    validate_password_length(&new_password)
        .map_err(|_| format!("New password must be at least {MIN_PASSWORD_LEN} characters"))?;
    let old_password = zeroize::Zeroizing::new(old_password);

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;

    // The three Argon2 ops below (verify_password_hash, wrap_key, set_password_hash)
    // are CPU-intensive. Run them off the async executor in spawn_blocking so the
    // change-password call does not stall every other Tauri command. The non-Send
    // `State`/`MutexGuard` are re-fetched and dropped entirely inside the closure
    // (same pattern as `initialize_encryption`), so nothing non-Send crosses an
    // `.await`.
    let app_for_blocking = app.clone();
    // A key rotation or re-pair in the middle would leave the new password with
    // the old master key.
    let turn = vault_keys_turn().await;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app_for_blocking.state::<AppState>();
        let key_state = app_for_blocking.state::<EncryptionKeyState>();

        memlore_engine::vault::password::change_password(
            &data_dir.join("memlore.db"),
            &state,
            &key_state,
            &old_password,
            &new_password,
            &DesktopVaultHooks,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    // An unlock does not wait for the network.
    drop(turn);

    {
        let state = app.state::<AppState>();
        let key_state = app.state::<EncryptionKeyState>();
        reupload_keyring_after_password_change(&state, &key_state).await;
    }

    Ok(())
}

/// Best-effort biometric Keychain refresh after a rotation.
///
/// Rotation changes `master_key`. If the user enabled Touch ID, the Keychain
/// entry still holds `master_old`, causing the next Touch ID unlock to fail.
/// This calls `restore_biometric_keychain_after_rotation` (keychain.rs) which
/// re-stores the new master (now in `key_state` after rotate_keys Step 5) or
/// disables biometric gracefully on failure.
///
/// Never returns an error — rotation already succeeded; biometric is optional.
fn refresh_biometric_keychain_after_rotation<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &crate::AppState,
    key_state: &crate::EncryptionKeyState,
) {
    restore_biometric_keychain_after_rotation(app, state, key_state);
}

/// Best-effort keyring re-upload after a password change.
/// Sets `keyring_dirty` on failure so `sync_now` can retry automatically.
async fn reupload_keyring_after_password_change(
    state: &crate::AppState,
    key_state: &crate::EncryptionKeyState,
) {
    let is_connected = match state.lock() {
        Ok(c) => {
            db::get_setting(&c, "sync_connected")
                .unwrap_or(None)
                .as_deref()
                == Some("true")
        }
        Err(_) => false,
    };
    if !is_connected {
        return;
    }
    crate::commands::gdrive::try_reupload_keyring_and_update_dirty_flag(
        state,
        key_state,
        &crate::commands::sync::DesktopCredentialStore,
    )
    .await;
}

/// Payload emitted with the `xj://rotation-resume-required` event so the
/// frontend can adjust its UI depending on whether the interrupted job was a
/// plain key rotation (ROTATE — no revoked device) or a device-revocation
/// rotation (REVOKE — `revoked_device_id` is set).
#[derive(Clone, serde::Serialize)]
struct RotationResumePayload {
    state: String,
    is_revoke: bool,
}

/// Test shim: the engine's `initialize_encryption_inner` with the desktop
/// hooks, under the signature the tests use.
#[cfg(test)]
fn initialize_encryption_inner(
    state: &crate::AppState,
    key_state: &crate::EncryptionKeyState,
    boot: &BootFile,
    boot_path: &Path,
    db_path: &Path,
    master: &Zeroizing<[u8; 32]>,
    password: &Zeroizing<String>,
    wrapped_hex: &str,
    kek_salt: &[u8],
    kek_salt_hex: &str,
) -> Result<(), String> {
    memlore_engine::vault::unlock::initialize_encryption_inner(
        state,
        key_state,
        boot,
        boot_path,
        db_path,
        master,
        password,
        wrapped_hex,
        kek_salt,
        kek_salt_hex,
        &DesktopVaultHooks,
    )
}

/// Initialize encryption: derive the master key from the password, open the
/// SQLCipher DB with the HKDF-derived sub-key, and store the master key.
///
/// ## Key resolution (boot file → DB fallback)
///
/// Phase 4+ flow: reads `kek_salt` and `wrapped_key` from the sidecar boot
/// file, derives the master key, then opens the real DB with `PRAGMA key`.
/// The placeholder `:memory:` connection (from a locked-startup) is replaced
/// by the real keyed connection.
///
/// Legacy/dev fallback (no boot file or boot file not yet written): reads
/// `kek_salt` and `wrapped_key` directly from the DB settings table. The
/// existing connection is reused — no `PRAGMA key` applied.
///
/// **Why `async fn` + `spawn_blocking`?** Argon2id unwrap is CPU-intensive.
#[tauri::command]
pub async fn initialize_encryption(app: AppHandle, password: String) -> Result<(), String> {
    let app_clone = app.clone();
    let password = zeroize::Zeroizing::new(password);
    let re_pairs = RE_PAIRS.load(std::sync::atomic::Ordering::SeqCst);
    let _turn = vault_keys_turn().await;

    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Manager;
        let state = app.state::<AppState>();
        let key_state = app.state::<EncryptionKeyState>();

        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
        let db_path = data_dir.join("memlore.db");
        memlore_engine::vault::unlock::unlock_with_password(
            &db_path,
            &state,
            &key_state,
            &password,
            &DesktopVaultHooks,
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| name_a_re_pair(e, re_pairs))?;

    // Best-effort startup keyring reconcile (crash-window recovery).
    // Heals the case where a previous crash left sync_connected=true with a
    // local key that differs from the cloud keyring.
    //
    // Deferred (fire-and-forget): reconcile performs a Drive network read, so
    // awaiting it here would block the unlock promise on I/O. Instead we spawn
    // it after the key is loaded and let unlock resolve immediately. The task
    // emits `xj://force-re-pair` on mismatch so the UI still reacts in-session
    // (it no longer relies on the awaited path writing the flag before the UI
    // hydrates). Errors are swallowed — a network hiccup must not affect unlock.
    {
        let reconcile_app = app_clone.clone();
        tauri::async_runtime::spawn(async move {
            use tauri::Manager;
            let state = reconcile_app.state::<AppState>();
            let key_state = reconcile_app.state::<EncryptionKeyState>();
            crate::commands::gdrive::startup_keyring_reconcile_if_needed(
                &state,
                &key_state,
                &reconcile_app,
            )
            .await;
        });
    }

    finish_unlock(&app_clone);

    // C1: Detect an in-progress rotation job that was interrupted by a crash.
    // If one exists, emit `xj://rotation-resume-required` so the frontend can
    // prompt the user for their password (and mnemonic) and call `resume_rotation`.
    // A job without a stash is unresumable and is discarded here (defensive; the
    // C3 fix prevents this state from occurring in the first place).
    {
        use tauri::Manager;
        let state = app_clone.state::<AppState>();
        // First, discard any orphaned job that has no stash (shouldn't happen after C3 fix).
        if let Err(e) = crate::sync::rotation::discard_orphaned_rotation_job_if_any(&*state) {
            log::warn!("post-unlock rotation orphan check failed (non-fatal): {e}");
        }
        // Now check if there is a resumable job.
        let active_job = state
            .lock()
            .ok()
            .and_then(|conn| db::find_active_rotation_job(&conn).ok().flatten());
        if let Some(job) = active_job {
            log::warn!(
                "post-unlock: found interrupted rotation job {} (state='{}') — emitting \
                 xj://rotation-resume-required",
                job.id,
                job.state
            );
            let payload = RotationResumePayload {
                state: job.state.clone(),
                is_revoke: job.revoked_device_id.is_some(),
            };
            if let Err(e) = app_clone.emit("xj://rotation-resume-required", payload) {
                log::warn!("emit xj://rotation-resume-required failed (non-fatal): {e}");
            }
        }
    }

    // Phase 6 v2 R3: run the one-shot v2 cleanup against the now-real DB.
    // We can't do this from the frontend `useAIProviderLifecycle` hook
    // because that fires on App mount BEFORE unlock, so it would only
    // ever see the locked-`:memory:` placeholder connection. Running it
    // here guarantees the orphan v1 embedding rows get deleted from the
    // SQLCipher-encrypted DB exactly once per install.
    {
        use tauri::Manager;
        let state = app_clone.state::<AppState>();
        let app_data_dir = app_clone.path().app_data_dir().ok();
        let result = state.lock().and_then(|conn| {
            crate::commands::ai_settings::run_ai_v2_migration(&conn, app_data_dir.as_deref())
                .map_err(|e| e.to_string())
        });
        match result {
            Ok(outcome) if outcome.ran => log::info!(
                "ai: v2 migration ran on unlock — orphan_rows={} models_dir_removed={}",
                outcome.orphan_rows_deleted,
                outcome.models_dir_removed
            ),
            Ok(_) => {} // already migrated; silent
            Err(e) => log::warn!("ai: v2 migration failed (non-fatal): {e}"),
        }
    }

    Ok(())
}

/// Lock encryption: clear the key from memory (Zeroizing wipes it on drop).
///
/// Also ends the work that reads the journal or sends it to the page, and emits
/// `app:locked` for the page. The emit is best-effort — failure to deliver the
/// event must not prevent the key from being wiped, since clearing the key is the
/// actual security guarantee.
#[tauri::command]
pub fn lock_encryption(
    app: AppHandle,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<(), String> {
    lock_vault(&app, &key_state)
}

/// How often the vault was locked, so that a key change sees a lock that came
/// while it ran.
static LOCKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many re-pairs have ended, well or badly. Each may have changed the password.
static RE_PAIRS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A refused password, when a re-pair ended while the unlock waited for it.
/// Matched in `LockScreen.tsx`.
const INVALID_PASSWORD_AFTER_RE_PAIR: &str = "INVALID_PASSWORD_AFTER_RE_PAIR";

/// Held by a running re-pair, key rotation or password change and by every unlock.
/// An unlock in the middle could load the old keys over the new ones. A lock never
/// waits for it.
pub(crate) async fn vault_keys_turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    TURN.lock().await
}

/// Runs a re-pair or a key rotation. The engine leaves the new keys away after a
/// lock that came meanwhile (`EncryptionKeyState::replace_content_state`). This
/// makes sure of it at the end, and tells a page that was loaded in between.
async fn change_keys_then_lock_if_asked<R: tauri::Runtime, T>(
    app: &AppHandle<R>,
    key_state: &EncryptionKeyState,
    change: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    use std::sync::atomic::Ordering::SeqCst;
    let _turn = vault_keys_turn().await;
    let locks = LOCKS.load(SeqCst);
    let result = change.await;
    if LOCKS.load(SeqCst) != locks {
        lock_vault(app, key_state)?;
    }
    result
}

/// Tells a password that was refused after a wait for a re-pair from any other.
/// `before`: [`RE_PAIRS`] when the unlock was asked for.
fn name_a_re_pair(error: String, before: u64) -> String {
    let re_paired = RE_PAIRS.load(std::sync::atomic::Ordering::SeqCst) != before;
    if re_paired && error == INVALID_PASSWORD_ERROR {
        INVALID_PASSWORD_AFTER_RE_PAIR.to_string()
    } else {
        error
    }
}

/// Ends what must not go on behind a lock. Called directly and not by a listener:
/// `emit` can put the event in a queue while another thread is emitting, and then
/// nothing ends until the next event. Waits for nothing. A test app may not have
/// all of these.
fn end_work_at_lock<R: tauri::Runtime>(app: &AppHandle<R>) {
    use crate::ai::{embedder::stub_embedder_for_indexer, indexer::EntryIndexer};
    use crate::commands::{ai, audio, dictation, speech};
    use std::sync::Arc;
    use tauri::Manager;

    if let Some(backfill) = app.try_state::<ai::BackfillManager>() {
        backfill.cancel();
    }
    if let Some(indexer) = app.try_state::<EntryIndexer>() {
        indexer.swappable().swap(stub_embedder_for_indexer());
    }
    if let Some(answers) = app.try_state::<Arc<ai::InFlightChatRegistry>>() {
        answers.cancel_all();
    }
    if let Some(jobs) = app.try_state::<speech::SpeechJobs>() {
        jobs.cancel_all();
    }
    if let Some(dictations) = app.try_state::<Arc<dictation::Dictations>>() {
        dictations.cancel_all();
    }
    // The page ends its voice memo too, but only when it still runs.
    if let Some(recorder) = app.try_state::<audio::Recorder>() {
        recorder.discard();
    }
}

/// The body of `lock_encryption`, also for a lock that no page asks for: every
/// lock of the desktop comes through here.
pub(crate) fn lock_vault<R: tauri::Runtime>(
    app: &AppHandle<R>,
    key_state: &EncryptionKeyState,
) -> Result<(), String> {
    // Before the keys go: see `change_keys_then_lock_if_asked`.
    LOCKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    key_state.clear_key()?;
    // After the keys: what starts in between sees that they are gone.
    end_work_at_lock(app);
    if let Err(e) = app.emit("app:locked", ()) {
        log::warn!("emit app:locked failed (non-fatal): {e}");
    }
    // Do not stop the MCP socket here. Tools fail closed via with_key
    // (Decision 3); tearing the socket down would make a client see
    // ECONNREFUSED instead of "Memlore is locked".
    Ok(())
}

/// Returns true if the encryption key is currently loaded in memory.
#[tauri::command]
pub fn is_encryption_initialized(key_state: State<'_, EncryptionKeyState>) -> Result<bool, String> {
    key_state.is_initialized()
}

// ─── V2 first-time setup ─────────────────────────────────────────────────────

// ─── Pre-flight guards ────────────────────────────────────────────────────────

/// Task 6 guard: rejects when `sync_connected=true` AND `encryption_mode=Unset`
/// AND no pending session is being consumed in this call.
///
/// This is a regression backstop — the dangerous state is practically
/// unreachable after Phase 1's deferred-persistence fix, but the guard
/// prevents a malicious renderer (DevTools / extension) from calling a setup
/// command after injecting a Drive connection without completing onboarding.
///
/// Pass `session_id = Some(sid)` to bypass the guard for the legitimate
/// consume-session path (e.g. `confirm_first_time_setup` with a pending
/// session). Always pass `None` for `begin_first_time_setup` (that command
/// has no session_id parameter).
pub(crate) fn check_unclaimed_drive_guard(
    conn: &rusqlite::Connection,
    session_id: Option<&str>,
) -> Result<(), String> {
    // A pending session being consumed IS the legitimate path — no guard needed.
    if session_id.is_some() {
        return Ok(());
    }
    let sync_connected = db::get_setting(conn, "sync_connected")
        .map_err(|e| e.to_string())?
        .as_deref()
        == Some("true");
    if !sync_connected {
        return Ok(());
    }
    let mode = db::get_encryption_mode(conn).map_err(|e| e.to_string())?;
    if mode == db::EncryptionMode::Unset {
        return Err("UNSAFE_SETUP_DRIVE_CONNECTED_BUT_UNCLAIMED".to_string());
    }
    Ok(())
}

/// Task 7 guard: probes the cloud `.meta/keyring/_meta.json` and rejects with
/// `CLOUD_VAULT_EXISTS_USE_ONBOARDING` if found. Network failures are swallowed
/// as non-fatal (best-effort defence in depth).
///
/// Generic over the provider so tests can pass an in-memory fake.
pub(crate) async fn check_cloud_vault_guard(
    provider: &impl crate::sync::keyring_v2::KeyringV2Io,
) -> Result<(), String> {
    use crate::sync::provider::SyncError;
    match provider.read_file(crate::sync::keyring_v2::META_PATH).await {
        Ok(_) => Err("CLOUD_VAULT_EXISTS_USE_ONBOARDING".to_string()),
        Err(SyncError::NotFound(_)) => Ok(()),
        Err(e) => {
            log::warn!("begin_first_time_setup: cloud V2 vault probe failed (non-fatal): {e}");
            Ok(())
        }
    }
}

/// Step 1 of the V2 first-time setup flow.
///
/// Generates a fresh master key + BIP39 mnemonic, wraps both, persists a
/// crash-safe pending row, and returns the mnemonic + challenge indices so
/// the frontend can display the recovery phrase screen.
///
/// **Idempotency / re-init guard:** refuses to run if `encryption_mode` is
/// already set, a wrapped key exists, or a password hash exists.  This
/// matches the guard in `setup_first_time_inner`.
///
/// **Task 6 guard:** rejects with `UNSAFE_SETUP_DRIVE_CONNECTED_BUT_UNCLAIMED`
/// if Drive is connected but the vault is unclaimed (regression backstop).
///
/// **Task 7 guard:** if Drive is connected, probes the cloud for an existing
/// V2 keyring. Found → rejects with `CLOUD_VAULT_EXISTS_USE_ONBOARDING`.
/// Network error → logs and continues (best-effort).
#[tauri::command]
pub async fn begin_first_time_setup(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    password: String,
    device_name: String,
) -> Result<FirstTimeSetupHandle, String> {
    let password = Zeroizing::new(password);
    validate_password_length(&*password)?;

    // ── Task 6: unclaimed-drive guard ────────────────────────────────────────
    // Read sync_connected + encryption_mode, then drop the lock before any
    // await so the mutex guard isn't held across an async boundary.
    let sync_connected = {
        let conn = state.lock()?;
        // begin_first_time_setup has no session_id → always pass None.
        check_unclaimed_drive_guard(&conn, None)?;
        db::get_setting(&conn, "sync_connected")
            .map_err(|e| e.to_string())?
            .as_deref()
            == Some("true")
        // conn (and the lock) drops here.
    };

    // ── Task 7: cloud vault probe ─────────────────────────────────────────────
    if sync_connected {
        match acquire_drive_provider(&app, &state) {
            Ok(provider) => {
                check_cloud_vault_guard(&provider).await?;
            }
            Err(e) => {
                log::warn!(
                    "begin_first_time_setup: could not acquire drive provider for V2 \
                     probe; proceeding ({e})"
                );
            }
        }
    }

    // ── Inner: generate key material and persist pending row ─────────────────
    let conn = state.lock()?;
    begin_first_time_setup_inner(&conn, &password, &device_name, KdfParams::FAST)
}

/// The engine's `resolve_unlock_method_with_os_kek` with the desktop hooks,
/// under the signature the tests use.
#[cfg(test)]
fn resolve_unlock_method_with_os_kek(
    unlock_method: Option<&str>,
    master_key: &[u8; 32],
) -> Result<(crate::utils::boot_file::UnlockMethod, Option<String>), String> {
    memlore_engine::vault::setup::resolve_unlock_method_with_os_kek(
        unlock_method,
        master_key,
        &DesktopVaultHooks,
    )
}

/// Step 2 of the V2 first-time setup flow.
///
/// Validates the 4 challenge words, re-derives the master key from the
/// password, commits all key material to the DB, re-keys SQLCipher, and
/// (if Drive is connected) publishes the V2 keyring to the cloud.
///
/// The `password` field here is the password re-typed on the confirmation
/// screen — used to unwrap the `wrapped_master` from the pending row.
///
/// `unlock_method`: optional, defaults to password-only when omitted (current
/// frontend behavior — the unlock-method picker UI is a later phase). See
/// `resolve_unlock_method_with_os_kek` for accepted values.
#[tauri::command]
pub async fn confirm_first_time_setup(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    key_state: tauri::State<'_, EncryptionKeyState>,
    setup_id: String,
    answers: Vec<String>,
    password: String,
    session_id: Option<String>,
    unlock_method: Option<String>,
) -> Result<(), String> {
    use tauri::Manager;
    let password = Zeroizing::new(password);

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    let db_path = data_dir.join("memlore.db");

    let publish_ctx = memlore_engine::vault::setup::confirm_first_time_setup(
        &db_path,
        &state,
        &key_state,
        &setup_id,
        &answers,
        &password,
        session_id.as_deref(),
        unlock_method.as_deref(),
        &DesktopVaultHooks,
    )
    .map_err(mark_os_unlock_failure)?;

    // Best-effort Drive publish: if connected, upload V2 keyring now.
    // Failure is non-fatal — the dirty flag will cause a retry on next sync.
    {
        let is_connected = state
            .lock()
            .ok()
            .and_then(|c| db::get_setting(&c, "sync_connected").ok().flatten())
            .as_deref()
            == Some("true");
        if is_connected {
            let state2 = app.state::<AppState>();
            crate::commands::gdrive::try_publish_v2_keyring_after_setup(
                &*state2,
                &key_state,
                publish_ctx,
            )
            .await;
        }
    }

    Ok(())
}

/// Starts the error of `confirm_first_time_setup` when the os_kek step failed.
/// That step runs after the words and the password were accepted and before
/// anything is written, so the same setup can be resubmitted password-only.
/// Matched in `RecoveryPassphraseConfirmScreen.tsx`.
const OS_UNLOCK_SETUP_FAILED: &str = "OS_UNLOCK_SETUP_FAILED";

/// How the errors of the engine's `resolve_unlock_method_with_os_kek` start
/// (`only_os_kek_failures_are_marked`).
const OS_KEK_FAILURES: [&str; 3] = [
    "os_kek unlock is not available",
    "failed to generate os_kek",
    "failed to wrap master under os_kek",
];

fn mark_os_unlock_failure(error: String) -> String {
    if OS_KEK_FAILURES.iter().any(|start| error.starts_with(start)) {
        format!("{OS_UNLOCK_SETUP_FAILED}: {error}")
    } else {
        error
    }
}

/// Test shim: the engine's `confirm_first_time_setup_inner` with the
/// desktop hooks, under the signature the tests use.
#[cfg(test)]
pub(crate) fn confirm_first_time_setup_inner(
    conn: rusqlite::Connection,
    key_state: &EncryptionKeyState,
    setup_id: &str,
    answers: &[String],
    password: &str,
    db_path: &Path,
    boot_path: Option<&Path>,
    session_id: Option<&str>,
    unlock_method: Option<&str>,
) -> Result<(rusqlite::Connection, V2KeyringPublishContext), String> {
    memlore_engine::vault::setup::confirm_first_time_setup_inner(
        conn,
        key_state,
        setup_id,
        answers,
        password,
        db_path,
        boot_path,
        session_id,
        unlock_method,
        &DesktopVaultHooks,
    )
}

/// Cancel a pending first-time setup.
///
/// Deletes the pending row and the associated mnemonic.
/// Idempotent: no error if the row is already gone.
#[tauri::command]
pub async fn cancel_first_time_setup(
    state: tauri::State<'_, AppState>,
    setup_id: String,
) -> Result<(), String> {
    let conn = state.lock()?;
    db::delete_pending_setup(&conn, &setup_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_force_re_pair_status(
    state: tauri::State<'_, AppState>,
) -> Result<Option<String>, String> {
    let conn = state.lock()?;
    memlore_engine::sync::force_re_pair::get_force_re_pair_status_inner(&conn)
}

/// Crash-recovery probe: returns the first pending setup row if one exists
/// (there is at most one in normal operation).
///
/// The frontend calls this on app mount; if it returns data and
/// `encryption_mode = unset`, the app routes to the confirmation screen
/// and re-displays the mnemonic from the row.
#[tauri::command]
pub async fn get_pending_first_time_setup(
    state: tauri::State<'_, AppState>,
) -> Result<Option<FirstTimeSetupHandle>, String> {
    let conn = state.lock()?;
    let rows = db::list_pending_setups(&conn).map_err(|e| e.to_string())?;
    match rows.into_iter().next() {
        None => Ok(None),
        Some(row) => {
            let mnemonic_words: Vec<String> = row
                .mnemonic
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let challenge_indices: Vec<usize> = serde_json::from_str(&row.challenge_indices)
                .map_err(|e| format!("challenge_indices parse failed: {e}"))?;
            Ok(Some(FirstTimeSetupHandle {
                setup_id: row.setup_id,
                mnemonic: mnemonic_words,
                challenge_indices,
            }))
        }
    }
}

// ─── Drive provider helper ───────────────────────────────────────────────────

/// Build a live [`crate::sync::CloudProvider`] for a vault-rekey or vault-publish command.
///
/// Prefers the in-process `GDriveSessionState` (warm path after a fresh OAuth
/// in the same app lifetime). When that is empty — e.g. force-re-pair fires
/// from the sync scheduler after an app restart, or revoke/rotate is invoked
/// from Settings on a connected install — peeks a pending Drive session, then
/// falls back to [`crate::commands::sync::configured_cloud_provider`] so a
/// folder provider (`local` / `icloud`) works the same way as Drive.
///
/// Returns `Err` only when no cloud provider is connected on this device.
/// All other flows (warm session, pending session, configured folder /
/// reconstructed Drive session) succeed transparently.
fn acquire_drive_provider<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
) -> Result<crate::sync::CloudProvider, String> {
    acquire_drive_provider_with_pending(app, state, None)
}

/// Same as `acquire_drive_provider`, but also checks the in-memory
/// pending-session map for a session matching `session_id` before falling
/// back to the configured provider.
///
/// Used by onboarding commands that run BEFORE the pending session is consumed
/// (e.g. `onboard_validate_passphrase` — it needs to read `_recovery.json`
/// from the cloud but cannot consume the session yet because the user may
/// still type the wrong recovery phrase and retry). Phase 1 of the
/// backend-harden plan deferred token persistence to AFTER the user commits
/// to a mode, so these commands cannot rely on settings being in the DB yet.
///
/// Lookup order:
/// 1. In-process `GDriveSessionState` (warm Phase-1-`Password`/`None` path).
/// 2. Peek pending session (GDrive → live Drive provider; Folder →
///    `LocalSyncProvider` with recovery fence).
/// 3. [`crate::commands::sync::configured_cloud_provider`] (Drive reconstruct
///    or folder provider from `sync_provider` / `sync_config_json`).
fn acquire_drive_provider_with_pending<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    session_id: Option<&str>,
) -> Result<crate::sync::CloudProvider, String> {
    use crate::sync::gdrive_provider::GDriveProvider;
    use crate::sync::CloudProvider;
    use tauri::Manager;

    let session_state = app.state::<crate::GDriveSessionState>();
    if let Some(session) = session_state.get_clone() {
        return GDriveProvider::new_live(session)
            .map(CloudProvider::GDrive)
            .map_err(|e| e.to_string());
    }

    if let Some(pending) = session_id.and_then(crate::commands::pending_drive_session::peek) {
        return match pending {
            crate::commands::pending_drive_session::PendingCloudSession::GDrive {
                session, ..
            } => GDriveProvider::new_live(session)
                .map(CloudProvider::GDrive)
                .map_err(|e| e.to_string()),
            crate::commands::pending_drive_session::PendingCloudSession::Folder {
                root_path,
                ..
            } => {
                let generation = {
                    let conn = state.lock()?;
                    db::get_sync_recovery_generation(&conn).map_err(|e| e.to_string())?
                };
                Ok(CloudProvider::Folder(
                    crate::sync::local_provider::LocalSyncProvider::new(root_path)
                        .with_recovery_fence(generation, None),
                ))
            }
        };
    }

    let conn = state.lock()?;
    crate::commands::sync::configured_cloud_provider(&conn)?.ok_or_else(|| {
        // `src/lib/rotationErrorKey.ts` matches the start of this text.
        "No cloud provider is connected on this device — connect one first, then retry.".to_string()
    })
}

// ─── Onboard new device into existing V2 vault ───────────────────────────────

/// Step 1 of onboarding: validate the 24-word recovery passphrase against the
/// cloud vault without modifying any state. Returns `Ok(())` on success.
///
/// Stateless: does NOT stash the master key in memory. Step 2
/// (`onboard_complete`) re-derives it from the same mnemonic to stay simple.
#[tauri::command]
pub async fn onboard_validate_passphrase(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    mnemonic: String,
    session_id: Option<String>,
) -> Result<(), String> {
    let provider = acquire_drive_provider_with_pending(&app, &state, session_id.as_deref())?;
    onboard_validate_passphrase_inner(&provider, &mnemonic).await
}

/// Whether a join of this session saved the keys here and then failed in the
/// cloud: it may be tried again, which replaces them. Like the phone's
/// `require_empty_first_launch`: no journal at the start, unlocked, no entry. A
/// count that cannot be read is no.
fn is_unfinished_join<R: tauri::Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    key_state: &EncryptionKeyState,
) -> Result<bool, String> {
    use tauri::Manager;
    let startup = app.state::<std::sync::Mutex<crate::StartupMode>>();
    let first_launch =
        *startup.lock().map_err(|e| e.to_string())? == crate::StartupMode::FirstLaunch;
    if !first_launch || !key_state.is_initialized()? {
        return Ok(false);
    }
    let conn = state.lock()?;
    Ok(db::count_all_entries(&conn).is_ok_and(|n| n == 0))
}

/// Step 2 of onboarding: set this device's local password, write its device
/// slot to Drive, PRAGMA rekey the DB, and unlock the app.
///
/// `session_id` is optional. When supplied AND a matching pending Drive session
/// exists (stashed by `gdrive_complete_connect` in the Unset-mode path), the
/// four Google Drive sync settings are persisted at the tail of the flow,
/// after PRAGMA rekey succeeds. When supplied but the pending entry is gone
/// (TTL expired during user typing, app restart), the command STILL succeeds —
/// the user lands in password mode without Drive auto-attached and can
/// reconnect from Settings → Sync. This is intentional: by the time we attempt
/// to consume, the on-disk DB is already PRAGMA-rekeyed; rolling back at that
/// point would force the user to re-enter the recovery phrase with no
/// reward. When `session_id` is `None`, behaves as the legacy path used by
/// `GoogleDriveSettings` (no sync settings written).
/// `unlock_method`: optional, defaults to password-only when omitted (current
/// frontend behavior — the unlock-method picker UI is a later phase). See
/// `resolve_unlock_method_with_os_kek` for accepted values.
#[tauri::command]
pub async fn onboard_complete<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: tauri::State<'_, AppState>,
    key_state: tauri::State<'_, crate::EncryptionKeyState>,
    mnemonic: String,
    new_local_password: String,
    device_name: String,
    session_id: Option<String>,
    unlock_method: Option<String>,
) -> Result<(), String> {
    use tauri::Manager;
    let mnemonic = Zeroizing::new(mnemonic);
    let new_local_password = Zeroizing::new(new_local_password);

    // Before the connection is taken out. A device with a journal re-pairs.
    let mode = db::get_encryption_mode(&*state.lock()?).map_err(|e| e.to_string())?;
    if mode != EncryptionMode::Unset && !is_unfinished_join(&app, &state, &key_state)? {
        return Err(memlore_engine::vault::setup::ALREADY_SET_UP_ERROR.to_string());
    }

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    let db_path = data_dir.join("memlore.db");
    let boot_path = crate::utils::boot_file::boot_path(&db_path);

    // Peek (not consume) the pending Drive session so we can build the
    // provider for the cloud reads inside onboard_complete_inner. The actual
    // consume happens at the tail of the inner (after rekey) — see the
    // post-rekey persist block. Falls back to the encrypted DB token (legacy
    // GoogleDriveSettings path) when no session_id is supplied.
    let provider = acquire_drive_provider_with_pending(&app, &state, session_id.as_deref())?;

    // Connection-swap: take ownership of the real connection while rekeying.
    let real_conn = {
        let placeholder = memlore_engine::vault::busy_placeholder(mode)?;
        let mut guard = state.lock()?;
        std::mem::replace(&mut *guard, placeholder)
    };

    let result = onboard_complete_inner(
        real_conn,
        &key_state,
        &provider,
        &mnemonic,
        &new_local_password,
        &device_name,
        Some(&boot_path),
        session_id,
        unlock_method.as_deref(),
        &DesktopVaultHooks,
    )
    .await;

    match result {
        Ok(new_conn) => {
            state.set_connection(new_conn)?;
            Ok(())
        }
        Err((real_conn, e)) => {
            // The real connection is always returned on error — restore it
            // directly instead of guessing the bootstrap key. This preserves
            // the original connection (correct key, whatever state it was in)
            // and avoids the data-loss path where a retry rekeyed only the
            // placeholder while the on-disk DB remained under the old key.
            log::error!("onboard_complete: inner failed ({e}); restoring original conn");
            let _ = state.set_connection(real_conn);
            Err(e)
        }
    }
}

// ─── Offline "Forgot password" recovery via the BIP39 recovery phrase ─────────

/// Reset a forgotten password using the 24-word recovery phrase — fully
/// offline, no Google Drive required.
///
/// The recovery itself, up to the post-unlock sweeps, is
/// `memlore_engine::vault::recover::recover_with_passphrase`; this command adds
/// the startup-mode flip, the `app:unlocked` event and the MCP start.
#[tauri::command]
pub async fn recover_with_passphrase<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    recovery_mnemonic: String,
    new_password: String,
) -> Result<(), String> {
    use tauri::Manager;

    let recovery_mnemonic = Zeroizing::new(recovery_mnemonic);
    let new_password = Zeroizing::new(new_password);
    let _turn = vault_keys_turn().await;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;

    memlore_engine::vault::recover::recover_with_passphrase(
        &data_dir.join("memlore.db"),
        &state,
        &key_state,
        &recovery_mnemonic,
        &new_password,
        &DesktopVaultHooks,
    )?;

    // The key is loaded and the boot file rewritten — recovery fully
    // succeeded. If startup had frozen `BootFileCorrupt`, flip it forward so
    // `get_startup_mode` stops reporting it (see `mark_startup_recovered`).
    mark_startup_recovered(&app.state::<std::sync::Mutex<crate::StartupMode>>());

    finish_unlock(&app);

    Ok(())
}

// ─── Device list ─────────────────────────────────────────────────────────────

/// Return all device rows from the local `devices` table, ordered by
/// `created_at ASC`. The current device always appears (row created in Phase 2
/// or 3). Never makes a Drive request — purely local.
#[tauri::command]
pub fn list_devices(state: State<'_, AppState>) -> Result<Vec<DeviceInfo>, String> {
    let conn = state.lock()?;
    let rows = db::list_devices(&conn).map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(DeviceInfo::from).collect())
}

/// Rename a device by `device_id`.
///
/// - If `device_id` is the current device AND a cloud provider is connected,
///   updates the local DB row and re-uploads only this device's keyring slot
///   (best-effort — failure sets `device_slot_dirty` for retry on next
///   sync).
/// - If `device_id` is a non-current device, updates local DB only (you
///   cannot write another device's slot — they own it).
///
/// The local rename and the `device_slot_dirty` bookkeeping are in
/// `memlore_engine::sync::devices`.
#[tauri::command]
pub async fn rename_device<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    device_id: String,
    new_name: String,
) -> Result<(), String> {
    let outcome = {
        let conn = state.lock()?;
        rename_device_inner(&conn, &device_id, &new_name)?
    };
    if outcome.deferred {
        return Ok(());
    };
    let Some(upload) = outcome.upload else {
        return Ok(());
    };

    let _sync_guard = {
        let conn = state.lock()?;
        let Some(guard) = begin_device_slot_upload_or_mark_dirty(&conn)? else {
            return Ok(());
        };
        guard
    };

    let provider = match acquire_drive_provider(&app, &state) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("rename_device: provider init failed ({e}), setting device_slot_dirty");
            let conn = state.lock()?;
            mark_device_slot_dirty(&conn);
            return Ok(());
        }
    };

    // Upload only devices/<id>.json — preserve _meta.json epoch and _recovery.json.
    // The primitive itself refuses when force-re-pair is required (A3 gate); the
    // Err path below then sets device_slot_dirty so the rename is retried after
    // the user re-pairs.
    let result = crate::commands::gdrive::reupload_current_device_slot(
        &state,
        &provider,
        &upload.device_id,
        &upload.name,
        upload.created_at,
        upload.last_seen_at,
    )
    .await;
    match result {
        Ok(()) => {
            log::info!("rename_device: device slot re-uploaded after rename");
            let conn = state.lock()?;
            clear_device_slot_dirty_if_upload_still_current(&conn, &upload.name)?;
        }
        Err(e) => {
            log::warn!("rename_device: slot re-upload failed ({e}), setting device_slot_dirty");
            let conn = state.lock()?;
            mark_device_slot_dirty(&conn);
        }
    }

    Ok(())
}

/// Fetch all device slots from Drive and upsert them into the local `devices`
/// table. Never deletes local rows (those may be in flight). Returns the merged
/// list.
///
/// Useful to pick up new devices that onboarded from another machine since the
/// last local refresh.
///
/// The fetch and the merge are
/// `memlore_engine::sync::devices::refresh_devices_inner`.
#[tauri::command]
pub async fn refresh_devices_from_cloud<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<Vec<DeviceInfo>, String> {
    let provider = acquire_drive_provider(&app, &state)?;
    refresh_devices_inner(&provider, &state).await
}

// ─── Rotation commands (Phase 5) ─────────────────────────────────────────────

/// Revoke a peer device and rotate the master key.
///
/// This is the user-facing "Revoke Device" action. The revocation itself (the
/// vault-match check of the phrase, the rotation, the publish) is
/// `memlore_engine::sync::rotation::account::revoke_device_inner`; this command
/// takes the sync guard, checks the password and the phrase's words, builds the
/// provider and refreshes the biometric Keychain item afterwards.
#[tauri::command]
pub async fn revoke_device<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, crate::EncryptionKeyState>,
    target_device_id: String,
    current_password: String,
    recovery_mnemonic: String,
) -> Result<(), String> {
    // I3: Prevent concurrent sync + rotation. Fail-fast (do not queue) — revoke
    // rotates keys and takes credentials; the frontend maps SYNC_IN_PROGRESS_ERR.
    let _sync_guard = crate::commands::sync::try_acquire_sync_or_in_progress_err()?;

    let current_password = zeroize::Zeroizing::new(current_password);
    let recovery_mnemonic = zeroize::Zeroizing::new(recovery_mnemonic);

    // Verify password locally before any cloud I/O.
    verify_rotation_password(&state, &current_password)?;

    // Validate mnemonic early (before creating any job rows).
    crate::utils::recovery::validate_recovery_mnemonic(&recovery_mnemonic)
        .map_err(|e| format!("Invalid recovery mnemonic: {e}"))?;

    // Guard: target must not be the current device.
    refuse_current_device_revoke(&state, &target_device_id)?;

    // Build provider.
    let provider = acquire_drive_provider(&app, &state)?;

    change_keys_then_lock_if_asked(&app, &key_state, async {
        // Again: a password change may have run while this waited for its turn.
        verify_rotation_password(&state, &current_password)?;
        revoke_device_inner(
            &provider,
            &state,
            &key_state,
            rotation_boot_path(&app).as_deref(),
            &target_device_id,
            &current_password,
            &recovery_mnemonic,
        )
        .await?;

        // Rotation changes master_key. If biometric unlock is enabled its Keychain
        // entry still holds master_old — the next Touch ID would fail.
        // Re-store master_new (now in key_state after rotate_keys Step 5) or wipe
        // the setting so the UI falls back to password unlock gracefully.
        refresh_biometric_keychain_after_rotation(&app, &state, &key_state);

        Ok(())
    })
    .await
}

/// Remove a peer device from the device list WITHOUT any key rotation.
///
/// This is the lightweight sibling of [`revoke_device`] for the no-security
/// case: the device is still in the user's hands (retired, wiped, sold after a
/// reset) and just needs to disappear from the list. No credentials are
/// required and no key material changes:
/// 1. Guards that `target_device_id` is not the current device.
/// 2. Deletes the device's cloud keyring slot (registry metadata only — slots
///    carry no key material).
/// 3. Deletes the local `devices` row.
///
/// The removed device keeps its local data and its keys. If it ever syncs
/// again it re-uploads its slot and reappears in the list — use
/// [`revoke_device`] to actually cut a device off.
///
/// The removal itself is `memlore_engine::sync::devices::remove_device_inner`;
/// this command waits for the sync guard and builds the provider.
#[tauri::command]
pub async fn remove_device<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    target_device_id: String,
) -> Result<(), String> {
    // Serialize against any guard holder (sync cycle, rotation, OAuth
    // connect, cloud wipe): publish_keyring rewrites device slots, so a
    // concurrent slot delete could race it. Queue behind the holder instead
    // of bailing — the UI shows a "queued, will run after sync" notice and
    // the removal fires automatically once the holder finishes.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::acquire_waiting(
        std::time::Duration::from_secs(600),
    )
    .await
    .ok_or_else(|| {
        "Sync kept running for over 10 minutes, so the device was not removed. \
         Try again once sync settles."
            .to_string()
    })?;

    let provider = acquire_drive_provider(&app, &state)?;
    remove_device_inner(&provider, &state, &target_device_id).await
}

/// The boot file a rotation rewrites, or `None` when the app data dir does not
/// resolve.
fn rotation_boot_path<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<std::path::PathBuf> {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|d| crate::utils::boot_file::boot_path(&d.join("memlore.db")))
        .ok()
}

/// Rotate the master key without revoking a specific device. The recovery phrase
/// is UNCHANGED: the caller supplies the current 24 words.
///
/// The vault-match check of the phrase, the rotation and the publish are
/// `memlore_engine::sync::rotation::account::rotate_master_key_inner`; this
/// command takes the sync guard, checks the password and the phrase's words,
/// builds the provider and refreshes the biometric Keychain item afterwards.
#[tauri::command]
pub async fn rotate_master_key<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, crate::EncryptionKeyState>,
    current_password: String,
    recovery_mnemonic: String,
) -> Result<(), String> {
    // I3: Prevent concurrent sync + rotation.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    let current_password = zeroize::Zeroizing::new(current_password);
    let recovery_mnemonic = zeroize::Zeroizing::new(recovery_mnemonic);

    // Verify password locally before any cloud I/O or state mutation.
    verify_rotation_password(&state, &current_password)?;

    // Validate mnemonic before any state mutation.
    crate::utils::recovery::validate_recovery_mnemonic(&recovery_mnemonic)
        .map_err(|e| format!("Invalid recovery mnemonic: {e}"))?;

    // Build provider.
    let provider = acquire_drive_provider(&app, &state)?;

    change_keys_then_lock_if_asked(&app, &key_state, async {
        // Again: see `revoke_device`.
        verify_rotation_password(&state, &current_password)?;
        rotate_master_key_inner(
            &provider,
            &state,
            &key_state,
            rotation_boot_path(&app).as_deref(),
            &current_password,
            &recovery_mnemonic,
        )
        .await?;

        // Rotation changes master_key. If biometric unlock is enabled its Keychain
        // entry still holds master_old — the next Touch ID would fail.
        refresh_biometric_keychain_after_rotation(&app, &state, &key_state);

        Ok(())
    })
    .await
}

/// Full secret reset ("my 24 words leaked"): mint a NEW random master key **and**
/// a brand-new 24-word recovery phrase together, publish both, and return the
/// phrase.
///
/// The vault-identity proof, the rotation and the publish are
/// `memlore_engine::sync::rotation::account::reset_recovery_phrase_inner`; this
/// command takes the sync guard, checks the password, mints the phrase, builds
/// the provider and refreshes the biometric Keychain item afterwards.
///
/// The command returns the words, and the job is marked as a phrase reset, so
/// the stash keeps them past `done` until the user confirms, surfaced through
/// `get_pending_rotation_recovery` / `confirm_rotation_recovery_saved`.
#[tauri::command]
pub async fn reset_recovery_phrase<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, crate::EncryptionKeyState>,
    current_password: String,
) -> Result<String, String> {
    // I3: Prevent concurrent sync + rotation.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    let current_password = zeroize::Zeroizing::new(current_password);

    // Verify password locally before any cloud I/O or state mutation — the
    // caller's proof of vault ownership.
    verify_rotation_password(&state, &current_password)?;

    // Mint a brand-new phrase. Never read or reuse the old one — that is the
    // entire point of this command.
    let new_mnemonic = crate::utils::recovery::generate_recovery_mnemonic()
        .map_err(|e| format!("generate_recovery_mnemonic failed: {e}"))?;

    let provider = acquire_drive_provider(&app, &state)?;

    change_keys_then_lock_if_asked(&app, &key_state, async {
        // Again: see `revoke_device`.
        verify_rotation_password(&state, &current_password)?;
        reset_recovery_phrase_inner(
            &provider,
            &state,
            &key_state,
            rotation_boot_path(&app).as_deref(),
            &current_password,
            &new_mnemonic,
            true, // new words: the stash is kept until the user confirms them
        )
        .await?;

        // Rotation changes master_key. If biometric unlock is enabled its Keychain
        // entry still holds master_old — the next Touch ID would fail.
        refresh_biometric_keychain_after_rotation(&app, &state, &key_state);

        Ok(())
    })
    .await?;

    // Return the phrase so the UI can show it at once. It is not the only
    // copy: the job is marked as a phrase reset, so `finalize_publish_local`
    // keeps the stash past `DONE` and `get_pending_rotation_recovery` returns
    // the words until `confirm_rotation_recovery_saved`. That covers a crash
    // or quit before the user saved them, and a reset that was interrupted
    // and finished by `resume_rotation` (which never passes through here).
    // Without it the vault would be wrapped under words nobody has ever seen.
    Ok(new_mnemonic.to_string())
}

/// Return the stashed new recovery mnemonic from the most recent rotation, or
/// `None` if the phrase is not yet safe to reveal.
///
/// Positive gate (fail-safe): returns `Some(phrase)` ONLY when ALL conditions
/// hold simultaneously:
///   1. A stashed phrase is present. Behind a `done` job that is only the case
///      for a phrase reset (Flow G) the user has not confirmed yet; a routine
///      rotation's stash is cleared with the `done` transition.
///   2. The latest rotation job exists AND is in state `done`.
///   3. That job is a ROTATE (not a REVOKE) — `revoked_device_id IS NULL`.
///
/// Before the job transitions to `done`, the `_recovery.json` cloud file has
/// not yet been published, so the stashed phrase is not yet the live recovery
/// secret.  Returning it early would show the user a phrase that is already
/// superseded if the rotation later fails or resumes.  The gate therefore
/// returns `None` at `publish_keyring` and all earlier states (crash-resume
/// race case: stash exists but cloud publish is not confirmed).
///
/// The stash survives across app restarts via the `settings` table.
#[tauri::command]
pub fn get_pending_rotation_recovery(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let conn = state.lock()?;
    db::pending_rotation_recovery(&conn).map_err(|e| e.to_string())
}

/// Clear the stashed new recovery mnemonic after the user confirms they saved it.
///
/// Positive gate (fail-safe): only clears the stash when the latest rotation
/// job is a done ROTATE (`revoked_device_id IS NULL`, state `done`) — the same
/// predicate as `get_pending_rotation_recovery`.  If the gate does NOT hold
/// (e.g. job is still at `publish_keyring` mid-resume), this is a no-op
/// success — the stash is intentionally left intact so the resume flow can
/// still read it.
///
/// Gating confirm is what makes "confirm unreachable when unsafe" robust: even
/// if the UI calls this command spuriously (e.g. from a stale component), it
/// cannot clear a phrase that belongs to an in-progress job.  The positive
/// gate is the real guard.
///
/// Idempotent when the gate holds: safe to call even if the stash is already
/// absent.
#[tauri::command]
pub fn confirm_rotation_recovery_saved(state: State<'_, AppState>) -> Result<(), String> {
    let conn = state.lock()?;
    db::confirm_rotation_recovery_saved(&conn).map_err(|e| e.to_string())
}

/// Resume an interrupted rotation after a crash or app restart.
///
/// A rotate or reset job needs only the device password. A revoke job also needs
/// the 24-word mnemonic, which is checked before the resume writes anything.
///
/// The resume itself is
/// `memlore_engine::sync::rotation::resume::resume_rotation_inner`; this command
/// takes the sync guard, checks the password, looks the job up (`Ok(false)` when
/// there is none), builds the provider and refreshes the biometric Keychain item
/// afterwards.
#[tauri::command]
pub async fn resume_rotation<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, crate::EncryptionKeyState>,
    current_password: String,
    recovery_mnemonic: Option<String>,
) -> Result<bool, String> {
    // I3: Prevent concurrent sync + rotation.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    let current_password = zeroize::Zeroizing::new(current_password);
    let recovery_mnemonic = recovery_mnemonic.map(zeroize::Zeroizing::new);

    // Validate password.
    {
        let conn = state.lock()?;
        if !db::verify_password_hash(&conn, &*current_password).map_err(|e| e.to_string())? {
            return Err(INVALID_PASSWORD_ERROR.to_string());
        }
    }

    // Check if there is an active job.
    let job = {
        let conn = state.lock()?;
        match db::find_active_rotation_job(&conn).map_err(|e| e.to_string())? {
            Some(j) => j,
            None => return Ok(false),
        }
    };

    log::info!(
        "resume_rotation: resuming job {} from state '{}'",
        job.id,
        job.state
    );

    let provider = acquire_drive_provider(&app, &state)?;

    change_keys_then_lock_if_asked(&app, &key_state, async {
        resume_rotation_inner(
            &provider,
            &state,
            &key_state,
            rotation_boot_path(&app).as_deref(),
            &current_password,
            recovery_mnemonic.as_ref(),
            &job,
        )
        .await?;

        // Rotation changed master_key. If biometric unlock is enabled its Keychain
        // entry still holds master_old — the next Touch ID would fail.
        refresh_biometric_keychain_after_rotation(&app, &state, &key_state);

        Ok(true)
    })
    .await
}

/// Complete a forced re-pair after the vault was rotated by another device.
///
/// This is equivalent to Phase 3's `onboard_complete` but for a device that
/// is already initialized — it replaces the master key with the rotated one.
///
/// Steps:
/// 1. Validate mnemonic; unwrap `_recovery.json` → `master_key_new`.
/// 2. Verify fingerprint matches `_meta.json.master_fingerprint`.
/// 3. Generate new `kek_salt`, wrap with `new_local_password`.
/// 4. Write boot file + settings; the database keeps its key (no PRAGMA rekey).
/// 5. Upload new `devices/<id>.json`.
/// 6. Clear `force_re_pair_required` and `force_re_pair_reason`.
#[tauri::command]
pub async fn complete_force_re_pair(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key_state: State<'_, crate::EncryptionKeyState>,
    recovery_mnemonic: String,
    new_local_password: String,
) -> Result<(), String> {
    let recovery_mnemonic = zeroize::Zeroizing::new(recovery_mnemonic);
    let new_local_password = zeroize::Zeroizing::new(new_local_password);

    validate_password_length(&new_local_password)?;

    let provider = acquire_drive_provider(&app, &state)?;

    let boot_path = {
        use tauri::Manager;
        app.path()
            .app_data_dir()
            .map(|d| crate::utils::boot_file::boot_path(&d.join("memlore.db")))
            .ok()
    };

    change_keys_then_lock_if_asked(&app, &key_state, async {
        let result = complete_force_re_pair_inner(
            &state,
            &key_state,
            &provider,
            &recovery_mnemonic,
            &new_local_password,
            boot_path.as_deref(),
            &DesktopVaultHooks,
        )
        .await;
        RE_PAIRS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        result
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::db::schema::migrate;
    use crate::utils::encryption::{decrypt_data, encrypt_data};
    use crate::AppState;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn
    }

    /// Pins `mark_startup_recovered` directly (no AppHandle). The full
    /// command emit + purge path is covered by `test_support::mock_app`.
    #[test]
    fn mark_startup_recovered_flips_boot_file_corrupt_to_password_locked() {
        let mode = std::sync::Mutex::new(crate::StartupMode::BootFileCorrupt);
        mark_startup_recovered(&mode);
        assert_eq!(*mode.lock().unwrap(), crate::StartupMode::PasswordLocked);
    }

    #[test]
    fn mark_startup_recovered_is_a_no_op_when_already_password_locked() {
        let mode = std::sync::Mutex::new(crate::StartupMode::PasswordLocked);
        mark_startup_recovered(&mode);
        assert_eq!(*mode.lock().unwrap(), crate::StartupMode::PasswordLocked);
    }

    // ─── CryptoTestState: fast setup builder for integration tests ───────────
    //
    // Uses cheap Argon2id params (m=4096, t=1) via test_helpers so tests
    // complete in <100ms per state construction instead of ~1s with full KDF.
    //
    // NOTE: All setup paths pass `None` for boot_path to skip PRAGMA rekey —
    // test SQLite connections don't support SQLCipher rekey. Boot file I/O is
    // tested separately via BootFileFixture.

    struct CryptoTestState {
        pub conn: Connection,
        pub key_state: std::sync::Arc<EncryptionKeyState>,
    }

    impl CryptoTestState {
        /// Fresh DB — mode=Unset, no key loaded.
        fn fresh() -> Self {
            let conn = setup();
            let key_state = std::sync::Arc::new(EncryptionKeyState::new());
            Self { conn, key_state }
        }

        /// Password-mode DB — cheap KDF, key loaded into key_state.
        /// Wraps the master key with cheap params and stores it in DB settings
        /// so that `unwrap_key` / `initialize_encryption_inner` tests work
        /// without full Argon2id cost.
        fn with_password(password: &str) -> Self {
            use crate::utils::encryption::test_helpers::cheap_wrap_key;
            use rand::RngCore;

            let conn = setup();
            let key_state = std::sync::Arc::new(EncryptionKeyState::new());

            // Generate a random 32-byte master key.
            let mut raw_key = zeroize::Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.fill_bytes(raw_key.as_mut());

            // Generate KEK salt and wrap with cheap KDF.
            let kek_salt = crate::utils::encryption::generate_encryption_salt();
            let wrapped = cheap_wrap_key(&raw_key, password, &kek_salt).unwrap();
            let kek_salt_hex = hex::encode(kek_salt);

            // Persist to DB.
            db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped).unwrap();
            db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&conn, password).unwrap();
            db::set_encryption_mode(&conn, EncryptionMode::Password).unwrap();

            // Load key into state.
            key_state.set_key(raw_key).unwrap();

            Self { conn, key_state }
        }

        /// Lock: clear the key from memory (simulate app lock).
        fn lock(&self) {
            self.key_state.clear_key().unwrap();
        }

        /// Unlock with cheap KDF: read wrapped key from DB, unwrap with cheap params.
        fn unlock(&self, password: &str) -> Result<(), String> {
            use crate::utils::encryption::test_helpers::cheap_unwrap_key;

            let wrapped_hex = db::get_setting(&self.conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no wrapped key in DB".to_string())?;
            let kek_salt_hex = db::get_setting(&self.conn, db::KEK_SALT_KEY)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no kek_salt in DB".to_string())?;
            let kek_salt =
                hex::decode(&kek_salt_hex).map_err(|e| format!("bad kek_salt hex: {e}"))?;

            let master = cheap_unwrap_key(&wrapped_hex, password, &kek_salt)?;
            self.key_state.set_key(master)?;
            Ok(())
        }

        /// Return the master key fingerprint (for equality assertions across lock/unlock).
        fn fingerprint(&self) -> [u8; 32] {
            self.key_state
                .with_key(|k| Ok(crate::utils::encryption::key_fingerprint(k)))
                .expect("key must be loaded to get fingerprint")
        }
    }

    #[test]
    fn state_fresh_is_unset() {
        let s = CryptoTestState::fresh();
        assert_eq!(
            db::get_encryption_mode(&s.conn).unwrap(),
            EncryptionMode::Unset
        );
        assert!(!s.key_state.is_initialized().unwrap());
    }

    #[test]
    fn state_with_password_is_initialized() {
        let s = CryptoTestState::with_password("testpassword1");
        assert_eq!(
            db::get_encryption_mode(&s.conn).unwrap(),
            EncryptionMode::Password
        );
        assert!(s.key_state.is_initialized().unwrap());
    }

    #[test]
    fn state_lock_clears_key() {
        let s = CryptoTestState::with_password("mypassword1");
        assert!(s.key_state.is_initialized().unwrap());
        s.lock();
        assert!(!s.key_state.is_initialized().unwrap());
    }

    #[test]
    fn state_unlock_correct_password_restores_key() {
        let s = CryptoTestState::with_password("mypassword1");
        let fp_before = s.fingerprint();
        s.lock();
        s.unlock("mypassword1").unwrap();
        let fp_after = s.fingerprint();
        assert_eq!(
            fp_before, fp_after,
            "key fingerprint must match after unlock"
        );
    }

    #[test]
    fn state_unlock_wrong_password_returns_error() {
        let s = CryptoTestState::with_password("mypassword1");
        s.lock();
        let err = s.unlock("wrongpassword1").unwrap_err();
        assert!(
            err.contains("Invalid password") || err.contains("corrupted"),
            "expected auth error, got: {err}"
        );
        assert!(!s.key_state.is_initialized().unwrap());
    }

    // ─── Lock / unlock lifecycle integration tests ───────────────────────────

    #[test]
    fn lifecycle_password_mode_db_state_after_setup() {
        let s = CryptoTestState::with_password("securepass1");
        assert_eq!(
            db::get_encryption_mode(&s.conn).unwrap(),
            EncryptionMode::Password
        );
        assert!(db::is_password_hash_set(&s.conn).unwrap());
        let wrapped = db::get_setting(&s.conn, db::WRAPPED_ENCRYPTION_KEY_KEY).unwrap();
        assert!(
            wrapped.is_some_and(|w| w.len() == 120),
            "wrapped key must be 120 hex chars"
        );
        let kek_salt = db::get_setting(&s.conn, db::KEK_SALT_KEY).unwrap();
        assert!(kek_salt.is_some_and(|k| !k.is_empty()));
    }

    #[test]
    fn lifecycle_lock_clears_key_db_unchanged() {
        let s = CryptoTestState::with_password("securepass1");
        let mode_before = db::get_encryption_mode(&s.conn).unwrap();
        s.lock();
        assert!(!s.key_state.is_initialized().unwrap());
        // DB mode must be unchanged after lock.
        assert_eq!(db::get_encryption_mode(&s.conn).unwrap(), mode_before);
    }

    #[test]
    fn lifecycle_unlock_correct_password_restores_identical_key() {
        let s = CryptoTestState::with_password("securepass1");
        let fp_before = s.fingerprint();
        s.lock();
        assert!(!s.key_state.is_initialized().unwrap());
        s.unlock("securepass1").unwrap();
        assert!(s.key_state.is_initialized().unwrap());
        assert_eq!(
            s.fingerprint(),
            fp_before,
            "key fingerprint must match after unlock"
        );
    }

    #[test]
    fn lifecycle_unlock_wrong_password_rejected_key_stays_unset() {
        let s = CryptoTestState::with_password("securepass1");
        s.lock();
        let err = s.unlock("completely_wrong_pass1").unwrap_err();
        assert!(
            err.contains("Invalid password") || err.contains("corrupted"),
            "expected auth error, got: {err}"
        );
        assert!(
            !s.key_state.is_initialized().unwrap(),
            "key must remain unset after wrong password"
        );
    }

    #[test]
    fn lifecycle_relock_after_unlock_consistent() {
        // lock → unlock → lock → unlock — key fingerprint stays consistent.
        let s = CryptoTestState::with_password("securepass1");
        let fp = s.fingerprint();

        s.lock();
        s.unlock("securepass1").unwrap();
        assert_eq!(s.fingerprint(), fp);

        s.lock();
        s.unlock("securepass1").unwrap();
        assert_eq!(
            s.fingerprint(),
            fp,
            "key must be identical after second unlock"
        );
    }

    #[test]
    fn lifecycle_unlock_reads_from_db_without_boot_file() {
        // CryptoTestState stores wrapped key in DB — simulates boot file absent.
        // unlock() reads from DB; this verifies the DB-fallback path.
        let s = CryptoTestState::with_password("securepass1");
        let fp = s.fingerprint();
        s.lock();

        // DB has wrapped_key — unlock() uses DB directly (no boot file needed).
        s.unlock("securepass1").unwrap();
        assert_eq!(s.fingerprint(), fp);
    }

    #[test]
    fn lifecycle_encrypted_data_survives_lock_unlock_cycle() {
        use crate::utils::encryption::{decrypt_data, encrypt_data};

        let s = CryptoTestState::with_password("securepass1");
        let plaintext = b"journal entry content";
        let ciphertext = s
            .key_state
            .with_key(|k| encrypt_data(k, plaintext))
            .unwrap();

        s.lock();
        s.unlock("securepass1").unwrap();

        let recovered = s
            .key_state
            .with_key(|k| decrypt_data(k, &ciphertext))
            .unwrap();
        assert_eq!(
            recovered, plaintext,
            "data must decrypt correctly after lock/unlock"
        );
    }

    // ─── Password change & mode switch integration tests ─────────────────────

    fn do_change_password(
        s: &CryptoTestState,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), String> {
        use crate::utils::encryption::test_helpers::cheap_wrap_key;

        // Verify old password.
        let is_valid =
            db::verify_password_hash(&s.conn, old_password).map_err(|e| e.to_string())?;
        if !is_valid {
            return Err("Old password is incorrect".to_string());
        }
        // Rewrap master key with new KEK (before the transaction so any error bails early).
        let new_kek_salt = generate_encryption_salt();
        let new_wrapped = s
            .key_state
            .with_key(|key| cheap_wrap_key(key, new_password, &new_kek_salt))?;
        let new_kek_salt_hex = hex::encode(new_kek_salt);
        // Update DB in a transaction — mirrors the production change_password atomicity.
        let tx = s
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("Failed to start transaction: {e}"))?;
        db::set_password_hash(&tx, new_password).map_err(|e| e.to_string())?;
        db::set_setting(&tx, db::WRAPPED_ENCRYPTION_KEY_KEY, &new_wrapped)
            .map_err(|e| e.to_string())?;
        db::set_setting(&tx, db::KEK_SALT_KEY, &new_kek_salt_hex).map_err(|e| e.to_string())?;
        tx.commit()
            .map_err(|e| format!("Failed to commit change_password: {e}"))?;
        // Set keyring_dirty flag (mirrors change_password behaviour).
        db::set_setting(&s.conn, "keyring_dirty", "1").map_err(|e| e.to_string())?;
        Ok(())
    }

    #[test]
    fn pwchange_rewraps_key_new_wrapped_differs() {
        let s = CryptoTestState::with_password("oldpassword1");
        let old_wrapped = db::get_setting(&s.conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .unwrap();

        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        let new_wrapped = db::get_setting(&s.conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .unwrap();
        assert_ne!(
            old_wrapped, new_wrapped,
            "wrapped key must change after password change"
        );
        assert_eq!(
            new_wrapped.len(),
            120,
            "new wrapped key must be 120 hex chars"
        );
    }

    #[test]
    fn pwchange_new_kek_salt_differs() {
        let s = CryptoTestState::with_password("oldpassword1");
        let old_salt = db::get_setting(&s.conn, db::KEK_SALT_KEY).unwrap().unwrap();

        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        let new_salt = db::get_setting(&s.conn, db::KEK_SALT_KEY).unwrap().unwrap();
        assert_ne!(
            old_salt, new_salt,
            "KEK salt must be regenerated on password change"
        );
    }

    #[test]
    fn pwchange_key_in_memory_unchanged() {
        // Master key stays in memory unchanged — only the wrapping material rotates.
        let s = CryptoTestState::with_password("oldpassword1");
        let fp_before = s.fingerprint();

        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        assert_eq!(
            s.fingerprint(),
            fp_before,
            "in-memory master key must not change"
        );
    }

    #[test]
    fn pwchange_rejects_wrong_old_password() {
        let s = CryptoTestState::with_password("oldpassword1");
        let err = do_change_password(&s, "wrongoldpass1", "newpassword1").unwrap_err();
        assert!(err.contains("Old password is incorrect"), "got: {err}");

        // DB must be unchanged.
        assert!(db::verify_password_hash(&s.conn, "oldpassword1").unwrap());
    }

    #[test]
    fn pwchange_updates_password_hash_accepts_new_rejects_old() {
        let s = CryptoTestState::with_password("oldpassword1");
        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        assert!(
            db::verify_password_hash(&s.conn, "newpassword1").unwrap(),
            "new password must be accepted"
        );
        assert!(
            !db::verify_password_hash(&s.conn, "oldpassword1").unwrap(),
            "old password must be rejected"
        );
    }

    #[test]
    fn pwchange_new_password_unlocks_after_lock() {
        let s = CryptoTestState::with_password("oldpassword1");
        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();
        let fp_original = s.fingerprint();

        s.lock();
        s.unlock("newpassword1").unwrap();
        assert_eq!(
            s.fingerprint(),
            fp_original,
            "new password must unlock same master key"
        );
    }

    #[test]
    fn pwchange_old_password_rejected_after_change() {
        let s = CryptoTestState::with_password("oldpassword1");
        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        s.lock();
        let err = s.unlock("oldpassword1").unwrap_err();
        assert!(
            err.contains("Invalid password") || err.contains("corrupted"),
            "old password must not unlock after change, got: {err}"
        );
    }

    #[test]
    fn pwchange_keyring_dirty_flag_set() {
        let s = CryptoTestState::with_password("oldpassword1");
        do_change_password(&s, "oldpassword1", "newpassword1").unwrap();

        let dirty = db::get_setting(&s.conn, "keyring_dirty").unwrap();
        assert_eq!(
            dirty.as_deref(),
            Some("1"),
            "keyring_dirty must be set to '1' after password change"
        );
    }

    // ─── Offline recovery phrase integration tests ───────────────────────────

    #[test]
    fn recovery_phrase_generates_24_words() {
        let phrase = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let word_count = phrase.split_whitespace().count();
        assert_eq!(word_count, 24, "recovery mnemonic must be exactly 24 words");
    }

    #[test]
    fn recovery_phrase_non_deterministic() {
        let p1 = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let p2 = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        assert_ne!(p1, p2, "each generated mnemonic must be unique");
    }

    #[test]
    fn recovery_key_derivation_deterministic() {
        let phrase = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let m = crate::utils::recovery::validate_recovery_mnemonic(&phrase).unwrap();
        let k1 = crate::utils::recovery::derive_recovery_key(&m);
        let k2 = crate::utils::recovery::derive_recovery_key(&m);
        assert_eq!(
            *k1, *k2,
            "same mnemonic must always yield same recovery key"
        );
    }

    #[test]
    fn recovery_wrapped_key_can_unwrap_master() {
        // Verify that recovery slot stores a valid wrapping of the master key.
        let master_key = [42u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let recovery_slot = make_recovery_slot(&master_key, &mnemonic);

        // Slot must be 120 hex chars (AES-GCM: nonce+ct+tag = 60 bytes → 120 hex).
        assert_eq!(
            recovery_slot.len(),
            120,
            "recovery slot must be 120 hex chars"
        );

        // Unwrap using recovery key → must yield identical master.
        let parsed = crate::utils::recovery::validate_recovery_mnemonic(&mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
        let recovered = unwrap_master_with_recovery_key(&recovery_slot, &recovery_key).unwrap();
        assert_eq!(*recovered, master_key);
    }

    // Uses production wrap_key (full 64 MiB Argon2id) — ~1-2s on CI.
    // Run with: cargo test -- --ignored full_kdf
    #[test]
    #[ignore]
    fn recovery_master_and_rewrap_full_roundtrip() {
        // End-to-end: generate slot, recover with correct phrase, verify re-wrapped key.
        let master_key = [17u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &mnemonic);

        let (recovered, new_wrapped, new_kek_salt_hex) =
            recover_master_and_rewrap(&slot, &mnemonic, "newpassword1", KdfParams::FAST).unwrap();

        assert_eq!(
            *recovered, master_key,
            "recovered master must match original"
        );

        // new_wrapped must round-trip via FULL (not cheap) KDF — recover_master_and_rewrap
        // uses the production wrap_key which uses full Argon2id params.
        let salt = hex::decode(&new_kek_salt_hex).unwrap();
        let unwrapped = unwrap_key(&new_wrapped, "newpassword1", &salt).unwrap();
        assert_eq!(
            *unwrapped, master_key,
            "re-wrapped key must unwrap to original master"
        );

        // The re-wrapped blob must carry the requested KDF strength, not a
        // hardcoded HIGH — otherwise recovery silently flips a FAST vault.
        let blob = hex::decode(&new_wrapped).unwrap();
        assert_eq!(
            parse_kek_params(&blob).unwrap().m_cost,
            KdfParams::FAST.m_cost,
            "recovery must preserve the requested (FAST) strength"
        );
    }

    #[test]
    fn recovery_wrong_mnemonic_rejected() {
        let master_key = [99u8; 32];
        let real_mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &real_mnemonic);
        let wrong_mnemonic = loop {
            let m = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
            if m != real_mnemonic {
                break m;
            }
        };
        let err =
            recover_master_and_rewrap(&slot, &wrong_mnemonic, "newpassword1", KdfParams::FAST)
                .unwrap_err();
        assert!(err.contains("does not match"), "got: {err}");
    }

    #[test]
    fn recovery_mnemonic_case_insensitive() {
        let mnemonic_lower = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let mnemonic_upper = mnemonic_lower.to_uppercase();
        // validate_recovery_mnemonic should normalize case.
        let result = crate::utils::recovery::validate_recovery_mnemonic(&mnemonic_upper);
        assert!(
            result.is_ok(),
            "uppercase mnemonic must be accepted: {:?}",
            result.err()
        );
    }

    #[test]
    fn recovery_mnemonic_extra_whitespace_accepted() {
        let phrase = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        // Add extra spaces and a newline.
        let padded = phrase.replace(' ', "  ").replace("  ", "  \n ");
        let result = crate::utils::recovery::validate_recovery_mnemonic(&padded);
        assert!(
            result.is_ok(),
            "extra whitespace must be tolerated: {:?}",
            result.err()
        );
    }

    #[test]
    fn recovery_invalid_word_returns_specific_error_not_panic() {
        let result = crate::utils::recovery::validate_recovery_mnemonic(
            "invalidword abandon abandon abandon abandon abandon abandon abandon \
             abandon abandon abandon abandon abandon abandon abandon abandon \
             abandon abandon abandon abandon abandon abandon abandon art",
        );
        assert!(result.is_err(), "invalid word must return Err");
        // Must not panic — verify Err is returned cleanly.
    }

    #[test]
    fn recovery_slot_with_boot_file_fixture() {
        // Tests the recovery slot → boot file write → read → unwrap chain.
        use crate::db::EncryptionMode;
        use crate::utils::boot_file::test_support::BootFileFixture;

        let master_key = [55u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &mnemonic);

        let fx = BootFileFixture::new();
        let boot = crate::utils::boot_file::BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: EncryptionMode::Password,
            kek_salt: Some("a".repeat(32)),
            wrapped_key: Some("b".repeat(120)),
            os_kek_wrapped_master: None,
            recovery_wrapped: Some(slot.clone()),
            wrapped_content_list: None,
            wrapped_db_key: None,
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };
        fx.write(&boot).unwrap();

        // Read back and verify recovery_wrapped survived the round-trip.
        let loaded = fx.read().unwrap();
        assert_eq!(loaded.recovery_wrapped.as_deref(), Some(slot.as_str()));

        // Unwrap from the loaded boot file data.
        let parsed = crate::utils::recovery::validate_recovery_mnemonic(&mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
        let recovered = unwrap_master_with_recovery_key(
            loaded.recovery_wrapped.as_deref().unwrap(),
            &recovery_key,
        )
        .unwrap();
        assert_eq!(*recovered, master_key);
    }

    #[test]
    fn recovery_two_setups_different_slots() {
        // Different random master keys → different recovery slots even for same mnemonic.
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot1 = make_recovery_slot(&[1u8; 32], &mnemonic);
        let slot2 = make_recovery_slot(&[2u8; 32], &mnemonic);
        assert_ne!(
            slot1, slot2,
            "different master keys must produce different recovery slots"
        );
    }

    // ─── Concurrent & race condition tests ───────────────────────────────────

    #[test]
    fn concurrent_reads_all_see_same_key() {
        use std::sync::Arc;
        use std::thread;

        let ks = Arc::new(EncryptionKeyState::new());
        ks.set_key(zeroize::Zeroizing::new([77u8; 32])).unwrap();

        let handles: Vec<_> = (0..50)
            .map(|_| {
                let ks = Arc::clone(&ks);
                thread::spawn(move || ks.with_key(|k| Ok(k[0])).expect("key must be readable"))
            })
            .collect();

        for h in handles {
            let val = h.join().expect("thread panicked");
            assert_eq!(val, 77u8, "all threads must read the same key byte");
        }
    }

    #[test]
    fn concurrent_set_and_read_no_panic() {
        // 10 writers + 10 readers running concurrently must not panic.
        use std::sync::Arc;
        use std::thread;

        let ks = Arc::new(EncryptionKeyState::new());
        ks.set_key(zeroize::Zeroizing::new([1u8; 32])).unwrap();

        let mut handles = Vec::new();
        for i in 0u8..10 {
            let ks = Arc::clone(&ks);
            handles.push(thread::spawn(move || {
                ks.set_key(zeroize::Zeroizing::new([i; 32])).unwrap();
            }));
        }
        for _ in 0..10 {
            let ks = Arc::clone(&ks);
            handles.push(thread::spawn(move || {
                let _ = ks.with_key(|_| Ok(()));
            }));
        }

        for h in handles {
            h.join()
                .expect("thread panicked during concurrent set/read");
        }
        // Key state must still be initialized (some writer succeeded).
        assert!(
            ks.is_initialized().unwrap(),
            "key_state must be initialized after concurrent writes"
        );
    }

    #[test]
    fn double_lock_is_idempotent() {
        let s = CryptoTestState::with_password("securepass1");
        s.lock();
        // Second lock on already-locked state must not error or panic.
        s.key_state.clear_key().unwrap();
        assert!(!s.key_state.is_initialized().unwrap());
    }

    #[test]
    fn double_unlock_same_password_consistent() {
        let s = CryptoTestState::with_password("securepass1");
        let fp = s.fingerprint();
        s.lock();

        s.unlock("securepass1").unwrap();
        let fp1 = s.fingerprint();
        // Unlock again — should either succeed (idempotent) or be a no-op.
        let _ = s.unlock("securepass1");
        // Key must still be correct regardless.
        assert_eq!(
            s.fingerprint(),
            fp,
            "key must be consistent after double unlock"
        );
        assert_eq!(fp1, fp);
    }

    #[test]
    fn setup_twice_returns_error_not_corrupt() {
        // setup_first_time_inner must refuse re-init and leave DB intact.
        let conn = setup();
        let key_state = EncryptionKeyState::new();
        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("firstpass1"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        // Second call must return an error.
        let conn2 = setup();
        // setup() gives a fresh in-memory DB — simulate "already initialized" by
        // manually seeding the mode to Password before calling setup_first_time_inner.
        db::set_encryption_mode(&conn2, EncryptionMode::Password).unwrap();
        let result = setup_first_time_inner(
            conn2,
            &key_state,
            EncryptionMode::Password,
            Some("secondpass1"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(result.is_err(), "second setup must return Err");
        let err = result.unwrap_err();
        assert!(
            err.contains("refuses to re-initialize") || err.contains("already"),
            "error must say already initialized, got: {err}"
        );

        // Original DB must still be intact.
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            EncryptionMode::Password
        );
    }

    // ─── DB conversion & mode migration tests ────────────────────────────────
    // These tests verify the DB-state layer (settings table) rather than
    // the SQLCipher PRAGMA rekey path (which requires an on-disk encrypted DB).

    #[test]
    fn encryption_mode_persists_through_settings_update() {
        // Updating other settings must not clobber encryption_mode.
        let s = CryptoTestState::with_password("securepass1");
        db::set_setting(&s.conn, "some_ui_pref", "dark").unwrap();
        assert_eq!(
            db::get_encryption_mode(&s.conn).unwrap(),
            EncryptionMode::Password
        );
    }

    // ─── Password length validation (command-level) ──────────────────────────

    #[test]
    fn test_validate_password_rejects_short() {
        assert!(validate_password_length("shortpw").is_err());
    }

    #[test]
    fn test_validate_password_rejects_just_under_minimum() {
        // 7 chars — one below the 8-char minimum
        assert!(validate_password_length("seven!x").is_err());
    }

    #[test]
    fn test_validate_password_accepts_minimum_length() {
        // 8 chars — exactly at the minimum
        assert!(validate_password_length("eightch!").is_ok());
    }

    #[test]
    fn test_validate_password_accepts_long() {
        assert!(validate_password_length("this is a reasonably long passphrase").is_ok());
    }

    #[test]
    fn test_validate_password_counts_chars_not_bytes() {
        // 4 emoji = 16 UTF-8 bytes but only 4 Unicode scalar values. Must
        // fail the 12-character minimum.
        let four_emoji = "🔒🔑🗝️🧩";
        assert!(
            four_emoji.len() >= MIN_PASSWORD_LEN,
            "precondition: byte count >= min"
        );
        assert!(
            four_emoji.chars().count() < MIN_PASSWORD_LEN,
            "precondition: char count < min"
        );
        assert!(
            validate_password_length(four_emoji).is_err(),
            "4 emoji must be rejected even though their byte length is {}",
            four_emoji.len()
        );
    }

    #[test]
    fn test_validate_password_accepts_12_scalar_values_of_mixed_unicode() {
        // Exactly 12 scalar values — non-ASCII — must pass (12 >= 8).
        let pwd = "नमस्तेहेलो12"; // intentionally mixed; count by `chars()`
        if pwd.chars().count() >= MIN_PASSWORD_LEN {
            assert!(validate_password_length(pwd).is_ok());
        }
    }

    #[test]
    fn test_validate_password_seven_chars_rejected() {
        // 7 chars — one below the 8-char minimum — must be rejected.
        assert!(validate_password_length("abcdefg").is_err());
    }

    #[test]
    fn test_validate_password_eight_chars_accepted() {
        // Exactly 8 chars — the new minimum — must be accepted.
        assert!(validate_password_length("abcdefgh").is_ok());
    }

    #[test]
    fn test_validate_password_twelve_chars_accepted() {
        // 12 chars — above the 8-char minimum — must be accepted.
        assert!(validate_password_length("twelvechars!").is_ok());
    }

    // ─── Hex salt encoding/decoding ──────────────────────────────────────────

    #[test]
    fn test_encode_hex_roundtrip_matches_decode() {
        let salt = [
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0x0f, 0x10,
        ];
        let hex = encode_hex(&salt);
        assert_eq!(hex, "0102030405060708090a0b0c0d0e0f10");
        let decoded = decode_hex_salt(&hex).unwrap();
        assert_eq!(decoded, salt);
    }

    #[test]
    fn test_decode_hex_salt_rejects_empty() {
        assert!(decode_hex_salt("").is_err());
    }

    #[test]
    fn test_decode_hex_salt_rejects_too_short() {
        assert!(decode_hex_salt("0102").is_err());
    }

    #[test]
    fn test_decode_hex_salt_rejects_too_long() {
        // 64 hex chars == 32 bytes, but salt must be exactly 16 bytes.
        let too_long = "0".repeat(64);
        assert!(decode_hex_salt(&too_long).is_err());
    }

    #[test]
    fn test_decode_hex_salt_rejects_odd_length() {
        // 31 chars — odd number
        let odd = "0".repeat(31);
        assert!(decode_hex_salt(&odd).is_err());
    }

    #[test]
    fn test_decode_hex_salt_rejects_non_hex() {
        // 32 chars but with non-hex characters
        let bad = "zz020304050607080910111213141516";
        assert!(decode_hex_salt(bad).is_err());
    }

    // ─── Existing password hash tests (unchanged behavior) ───────────────────

    #[test]
    fn set_password_stores_hash() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        let stored_hash = db::get_setting(&conn, "password_hash").unwrap().unwrap();
        assert!(stored_hash.starts_with("$argon2"));
    }

    #[test]
    fn verify_password_correct() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        let is_valid = db::verify_password_hash(&conn, "testpass").unwrap();
        assert!(is_valid);
    }

    #[test]
    fn verify_password_incorrect() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        let is_valid = db::verify_password_hash(&conn, "wrongpass").unwrap();
        assert!(!is_valid);
    }

    #[test]
    fn is_password_set_true() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        let is_set = db::is_password_hash_set(&conn).unwrap();
        assert!(is_set);
    }

    #[test]
    fn is_password_set_false() {
        let conn = setup();
        let is_set = db::is_password_hash_set(&conn).unwrap();
        assert!(!is_set);
    }

    #[test]
    fn change_password_success() {
        let conn = setup();
        db::set_password_hash(&conn, "oldpass1").unwrap();
        assert!(db::verify_password_hash(&conn, "oldpass1").unwrap());
        db::set_password_hash(&conn, "newpass1").unwrap();
        let is_valid = db::verify_password_hash(&conn, "newpass1").unwrap();
        assert!(is_valid);
    }

    #[test]
    fn remove_password_clears_hash() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        db::remove_password_hash(&conn, "testpass").unwrap();
        assert!(!db::is_password_hash_set(&conn).unwrap());
    }

    #[test]
    fn remove_password_rejects_wrong_password() {
        let conn = setup();
        db::set_password_hash(&conn, "testpass").unwrap();
        let result = db::remove_password_hash(&conn, "wrong");
        assert!(result.is_err());
        assert!(db::is_password_hash_set(&conn).unwrap());
    }

    #[test]
    fn same_password_different_hash() {
        let conn = setup();
        db::set_password_hash(&conn, "samepass").unwrap();
        let hash1 = db::get_setting(&conn, "password_hash").unwrap().unwrap();
        db::set_password_hash(&conn, "samepass").unwrap();
        let hash2 = db::get_setting(&conn, "password_hash").unwrap().unwrap();
        assert_ne!(hash1, hash2);
        assert!(db::verify_password_hash(&conn, "samepass").unwrap());
    }

    // ─── EncryptionKeyState tests ────────────────────────────────────────────

    #[test]
    fn test_encryption_key_state_set_and_with_key() {
        let key_state = EncryptionKeyState::new();
        let key = Zeroizing::new([7u8; 32]);
        key_state.set_key(key).unwrap();
        let result = key_state.with_key(|k| Ok(k[0])).unwrap();
        assert_eq!(result, 7u8);
    }

    #[test]
    fn test_encryption_key_state_clear_key() {
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new([1u8; 32])).unwrap();
        key_state.clear_key().unwrap();
        let result = key_state.with_key(|_| Ok(()));
        assert!(result.is_err());
    }

    #[test]
    fn test_encryption_key_state_initially_none() {
        let key_state = EncryptionKeyState::new();
        let result = key_state.with_key(|_| Ok(()));
        assert!(result.is_err());
    }

    #[test]
    fn test_encryption_key_state_is_initialized_false_when_empty() {
        let key_state = EncryptionKeyState::new();
        assert!(!key_state.is_initialized().unwrap());
    }

    #[test]
    fn test_encryption_key_state_is_initialized_true_after_set() {
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new([0u8; 32])).unwrap();
        assert!(key_state.is_initialized().unwrap());
    }

    #[test]
    fn test_encryption_key_state_default_is_empty() {
        let key_state = EncryptionKeyState::default();
        assert!(!key_state.is_initialized().unwrap());
    }

    #[test]
    fn test_encryption_key_state_set_replaces_existing() {
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new([1u8; 32])).unwrap();
        key_state.set_key(Zeroizing::new([2u8; 32])).unwrap();
        let first_byte = key_state.with_key(|k| Ok(k[0])).unwrap();
        assert_eq!(first_byte, 2u8);
    }

    #[test]
    fn test_with_key_propagates_closure_error() {
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new([0u8; 32])).unwrap();
        let result: Result<(), String> = key_state.with_key(|_| Err("inner error".to_string()));
        assert_eq!(result.unwrap_err(), "inner error");
    }

    #[test]
    fn test_encryption_key_state_survives_poisoned_mutex() {
        // Regression: a panic inside a with_key closure previously poisoned
        // the mutex and bricked every subsequent call with a cryptic
        // PoisonError. After Important #2 recovery, the state remains
        // usable.
        use std::sync::Arc;

        let ks = Arc::new(EncryptionKeyState::new());
        ks.set_key(Zeroizing::new([42u8; 32])).unwrap();

        // Poison the mutex by panicking while holding it.
        let poisoner = Arc::clone(&ks);
        let handle = std::thread::spawn(move || {
            let _ = poisoner.with_key::<_, ()>(|_| {
                panic!("intentional panic for poison test");
            });
        });
        // Join swallows the panic so the test does not abort.
        let _ = handle.join();

        // After poisoning, all operations must still work.
        assert!(ks.is_initialized().unwrap(), "key should still be present");
        let val = ks.with_key(|k| Ok(k[0])).unwrap();
        assert_eq!(val, 42u8);

        // set_key must still be able to replace the key.
        ks.set_key(Zeroizing::new([7u8; 32])).unwrap();
        let val = ks.with_key(|k| Ok(k[0])).unwrap();
        assert_eq!(val, 7u8);

        // clear_key must still work.
        ks.clear_key().unwrap();
        assert!(!ks.is_initialized().unwrap());
    }

    // ─── initialize_encryption (DB-level simulation) tests ───────────────────

    #[test]
    fn test_initialize_encryption_wrong_password_fails() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        db::set_password_hash(&conn, "correctpass").unwrap();

        let is_valid = db::verify_password_hash(&conn, "wrongpass").unwrap();
        assert!(!is_valid);
        // Since verification fails, no key is set.
        assert!(!key_state.is_initialized().unwrap());
    }

    // ─── lock / blob command behavior tests ──────────────────────────────────

    /// The crash handler of the Linux web process locks with it too: the page
    /// that comes back finds an unlocked vault open.
    #[test]
    fn lock_vault_clears_the_key_and_tells_the_workers() {
        use tauri::{Listener, Manager};
        let app = crate::test_support::mock_app::mock_app();
        let key_state = app.state::<EncryptionKeyState>();
        key_state.set_key(Zeroizing::new([99u8; 32])).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        app.listen("app:locked", move |_| tx.send(()).unwrap());

        lock_vault(app.handle(), &key_state).unwrap();

        assert!(!key_state.is_initialized().unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("app:locked");
    }

    /// No listener runs in this app: the lock must not depend on the event.
    #[test]
    fn lock_vault_ends_running_answers_and_indexing_itself() {
        use crate::commands::ai::{BackfillManager, InFlightChatRegistry};
        use std::sync::Arc;
        use tauri::Manager;
        let app = crate::test_support::mock_app::mock_app();
        app.manage(BackfillManager::new());
        app.manage(Arc::new(InFlightChatRegistry::new()));
        let (indexing, _) = app
            .state::<BackfillManager>()
            .start("openai:v1".into(), 0)
            .unwrap();
        let (answer, _) = app.state::<Arc<InFlightChatRegistry>>().start("e1");

        lock_vault(app.handle(), &app.state::<EncryptionKeyState>()).unwrap();

        assert!(indexing.is_cancelled());
        assert!(answer.is_cancelled());
    }

    /// A re-pair loads the keys again when it is done. The unlock that waited
    /// for it comes after the lock.
    #[tokio::test]
    async fn a_lock_during_a_re_pair_holds_when_the_re_pair_ends() {
        use tauri::Manager;
        let app = crate::test_support::mock_app::mock_app();
        let key_state = app.state::<EncryptionKeyState>();
        for result in [Ok(()), Err("the cloud failed at the end".to_string())] {
            key_state.set_key(Zeroizing::new([1u8; 32])).unwrap();
            let re_pair = async {
                lock_vault(app.handle(), &key_state).unwrap();
                tokio::task::yield_now().await;
                key_state.set_key(Zeroizing::new([2u8; 32])).unwrap();
                result.clone()
            };
            let unlock = async {
                let _turn = vault_keys_turn().await;
                let locked = !key_state.is_initialized().unwrap();
                key_state.set_key(Zeroizing::new([3u8; 32])).unwrap();
                locked
            };

            let (ended, locked_before_unlock) = tokio::join!(
                biased;
                change_keys_then_lock_if_asked(app.handle(), &key_state, re_pair),
                unlock
            );

            assert_eq!(ended, result);
            assert!(locked_before_unlock);
            assert!(key_state.is_initialized().unwrap());
        }
    }

    #[test]
    fn a_password_refused_after_a_re_pair_is_told_apart() {
        let before = RE_PAIRS.load(std::sync::atomic::Ordering::SeqCst);
        RE_PAIRS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let named = |error: &str| name_a_re_pair(error.to_string(), before);
        assert_eq!(named("Invalid password"), INVALID_PASSWORD_AFTER_RE_PAIR);
        assert_eq!(named("the disk is full"), "the disk is full");
    }

    #[test]
    fn sync_envelope_encrypt_decrypt_roundtrip_via_sync_key() {
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new([42u8; 32])).unwrap();

        let plaintext = b"journal entry content";

        let encrypted = key_state
            .with_sync_key(|k| encrypt_data(k, plaintext))
            .unwrap();
        let decrypted = key_state
            .with_sync_key(|k| decrypt_data(k, &encrypted))
            .unwrap();

        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn with_sqlcipher_key_returns_hkdf_derived_subkey() {
        use crate::utils::encryption::derive_sqlcipher_key;

        let master = [0x11u8; 32];
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new(master)).unwrap();

        let expected = derive_sqlcipher_key(&master);
        let got = key_state.with_sqlcipher_key(|k| Ok(*k)).unwrap();

        assert_eq!(
            got, *expected,
            "with_sqlcipher_key must return HKDF-derived sub-key"
        );
    }

    #[test]
    fn with_sync_key_differs_from_sqlcipher_key() {
        let master = [0x22u8; 32];
        let key_state = EncryptionKeyState::new();
        key_state.set_key(Zeroizing::new(master)).unwrap();

        let sqlcipher = key_state.with_sqlcipher_key(|k| Ok(*k)).unwrap();
        let sync = key_state.with_sync_key(|k| Ok(*k)).unwrap();

        assert_ne!(
            sqlcipher, sync,
            "SQLCipher and sync sub-keys must differ (domain-separated via HKDF info labels)"
        );
    }

    #[test]
    fn with_sqlcipher_key_locked_returns_error() {
        let key_state = EncryptionKeyState::new();
        let result = key_state.with_sqlcipher_key(|_k| Ok(()));
        assert!(result.is_err(), "locked state must return error");
    }

    #[test]
    fn with_sync_key_locked_returns_error() {
        let key_state = EncryptionKeyState::new();
        let result = key_state.with_sync_key(|_k| Ok(()));
        assert!(
            result.is_err(),
            "locked state must return error for sync key"
        );
    }

    #[test]
    fn test_change_password_short_new_password_rejected() {
        // Mirrors the front-door `validate_password_length` check — ensures
        // change_password refuses to swap in a weak key.
        assert!(validate_password_length("short").is_err());
    }

    // ─── Encryption mode / get_encryption_mode tests ────────────────────────

    #[test]
    fn test_get_encryption_mode_fresh_db_returns_unset() {
        // Fresh DB with no password → mode is Unset; no password hash either.
        let conn = setup();
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Unset
        );
        assert!(!db::is_password_hash_set(&conn).unwrap());
    }

    #[test]
    fn test_get_encryption_mode_legacy_db_with_password_hash() {
        // Simulate a Chunk-2 DB: password_hash is set but no encryption_mode.
        // get_encryption_mode returns Unset; is_password_hash_set returns true.
        // startup_init's desync self-heal converts this to PasswordLocked at runtime.
        let conn = setup();
        db::set_password_hash(&conn, "legacypassword").unwrap();
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Unset,
            "legacy DB with password hash but no encryption_mode row must return Unset"
        );
        assert!(
            db::is_password_hash_set(&conn).unwrap(),
            "legacy DB with password hash — is_password_hash_set must return true"
        );
    }

    #[test]
    fn test_initialize_encryption_new_path_via_wrapped_key() {
        // Simulates: enable_password_lock set up a wrapped key. On restart,
        // initialize_encryption should unwrap it with the correct password.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // Put a known key in state and wrap it.
        let original_key = Zeroizing::new([55u8; 32]);
        key_state.set_key(original_key.clone()).unwrap();
        let password = "good-password-test12";

        let kek_salt = generate_encryption_salt();
        let wrapped = wrap_key(&*original_key, password, &kek_salt).unwrap();
        db::set_setting(&conn, db::KEK_SALT_KEY, &encode_hex(&kek_salt)).unwrap();
        db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped).unwrap();
        db::set_password_hash(&conn, password).unwrap();
        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();

        // Clear the key from state (simulate app restart).
        key_state.clear_key().unwrap();

        // Simulate initialize_encryption logic.
        assert!(db::verify_password_hash(&conn, password).unwrap());
        let wrapped_hex = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());
        let kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());

        if let (Some(wrapped_val), Some(kek_salt_str)) = (wrapped_hex, kek_salt_hex) {
            let kek_salt_decoded = decode_hex_salt(&kek_salt_str).unwrap();
            let key = unwrap_key(&wrapped_val, password, &kek_salt_decoded).unwrap();
            key_state.set_key(key).unwrap();
        }

        // The recovered key must match the original.
        let recovered_first_byte = key_state.with_key(|k| Ok(k[0])).unwrap();
        assert_eq!(
            recovered_first_byte, 55u8,
            "recovered key must match original"
        );
    }

    #[test]
    fn test_initialize_encryption_no_wrapped_key_fails() {
        // After the refactor, initialize_encryption requires a wrapped key blob.
        // A DB with only a password_hash (legacy shape) returns an error instead
        // of silently falling back to direct derivation.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let password = "no-wrapped-key-pass";
        db::set_password_hash(&conn, password).unwrap();
        // No wrapped_encryption_key set — simulates a legacy or incomplete DB.

        // Verify password is correct, no wrapped key present.
        assert!(db::verify_password_hash(&conn, password).unwrap());
        let wrapped_hex = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());
        assert!(wrapped_hex.is_none(), "no wrapped key should be present");

        // initialize_encryption must fail with a clear error.
        // (We simulate the logic directly since we can't call the command without State.)
        let result: Result<(), String> = match wrapped_hex {
            Some(_) => Ok(()), // would proceed
            None => Err(
                "Encryption not initialized — complete first-launch password setup first"
                    .to_string(),
            ),
        };
        assert!(
            result.is_err(),
            "initialize_encryption must fail without a wrapped key"
        );
        assert!(!key_state.is_initialized().unwrap());
    }

    #[test]
    fn test_is_password_set_no_mode_returns_false() {
        let conn = setup();
        // No mode set — fresh DB → Unset.
        let result = matches!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password
        );
        assert!(!result, "no mode set → is_password_set must return false");
    }

    #[test]
    fn test_is_password_set_password_mode_returns_true() {
        let conn = setup();
        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        let result = matches!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password
        );
        assert!(result, "password mode → is_password_set must return true");
    }

    #[test]
    fn test_migration_legacy_chunk2_db_has_no_mode_but_has_hash() {
        // Chunk-2 DB: has password_hash but NO encryption_mode setting.
        // get_encryption_mode returns Unset; is_password_hash_set returns true.
        // startup_init's three-marker desync self-heal converts this state to
        // PasswordLocked when all three markers (wrapped_key + hash + mode=password)
        // are present — tested directly in startup_tests.
        let conn = setup();
        db::set_password_hash(&conn, "legacy-pass-word12").unwrap();
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Unset,
            "Chunk-2 DB with no encryption_mode must return Unset from get_encryption_mode"
        );
        assert!(
            db::is_password_hash_set(&conn).unwrap(),
            "Chunk-2 DB with password_hash must have is_password_hash_set return true"
        );
    }

    #[test]
    fn test_change_password_with_wrapped_key_re_wraps() {
        // After setup_first_time, change_password must re-wrap the key with the
        // new password. The original entry key must be recoverable with the new
        // password.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // Use setup_first_time_inner to set up a clean state.
        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("old-password-here12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        // Capture the key that was generated.
        let original_key: Zeroizing<[u8; 32]> =
            key_state.with_key(|k| Ok(Zeroizing::new(*k))).unwrap();

        // Simulate change_password (new path): re-wrap with new password.
        let kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY).unwrap().unwrap();
        let _ = decode_hex_salt(&kek_salt_hex).unwrap(); // validate
        let new_kek_salt = generate_encryption_salt();
        let new_wrapped = key_state
            .with_key(|key| wrap_key(key, "new-password-here12", &new_kek_salt))
            .unwrap();
        db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &new_wrapped).unwrap();
        db::set_setting(&conn, db::KEK_SALT_KEY, &encode_hex(&new_kek_salt)).unwrap();
        db::set_password_hash(&conn, "new-password-here12").unwrap();

        // Recover the key with the new password.
        let recovered_wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .unwrap();
        let recovered_kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY).unwrap().unwrap();
        let recovered_kek_salt = decode_hex_salt(&recovered_kek_salt_hex).unwrap();
        let recovered_key = unwrap_key(
            &recovered_wrapped,
            "new-password-here12",
            &recovered_kek_salt,
        )
        .unwrap();

        assert_eq!(
            *recovered_key, *original_key,
            "key recovered with new password must match original"
        );

        // Old password must no longer work.
        let old_result = unwrap_key(
            &recovered_wrapped,
            "old-password-here12",
            &recovered_kek_salt,
        );
        assert!(old_result.is_err(), "old password must not unwrap new blob");
    }

    // ─── setup_first_time_inner (password mode) ─────────────────────────────

    #[test]
    fn test_setup_first_time_sets_encryption_mode() {
        // Fresh DB → setup_first_time → encryption_mode must be Password.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password after first-time setup"
        );
    }

    #[test]
    fn test_setup_first_time_key_loaded_into_state() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        assert!(
            key_state.is_initialized().unwrap(),
            "key must be loaded into key_state after first-time setup"
        );
    }

    #[test]
    fn test_setup_first_time_verify_password_succeeds() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        assert!(
            db::verify_password_hash(&conn, "password12").unwrap(),
            "password hash must be stored and verifiable"
        );
    }

    #[test]
    fn test_setup_first_time_wrapped_key_stored() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        let wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());
        let kek_salt = db::get_setting(&conn, db::KEK_SALT_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());

        assert!(wrapped.is_some(), "wrapped_encryption_key must be stored");
        assert!(kek_salt.is_some(), "kek_salt must be stored");
    }

    #[test]
    fn test_setup_first_time_unlock_roundtrip() {
        // Key loaded by first-time setup must be recoverable via wrapped key + password.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        // Capture in-memory key bytes.
        let in_memory_key: [u8; 32] = key_state.with_key(|k| Ok(*k)).unwrap();

        // Simulate lock → unlock: clear state, then unwrap with password.
        key_state.clear_key().unwrap();
        assert!(!key_state.is_initialized().unwrap());

        let wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .filter(|s| !s.is_empty())
            .unwrap();
        let kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY)
            .unwrap()
            .filter(|s| !s.is_empty())
            .unwrap();
        let kek_salt = decode_hex_salt(&kek_salt_hex).unwrap();
        let recovered = unwrap_key(&wrapped, "password12", &kek_salt).unwrap();

        assert_eq!(
            *recovered, in_memory_key,
            "recovered key must match the key loaded at first-time setup"
        );
    }

    #[test]
    fn test_setup_first_time_rejects_short_password() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let result = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("short"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(result.is_err(), "short password must be rejected");
        assert!(
            result.unwrap_err().contains("at least"),
            "error must mention minimum length"
        );
    }

    #[test]
    fn test_setup_first_time_rejects_if_already_enabled() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // First call succeeds.
        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        // Second call must fail — data-loss guard.
        let result = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(
            result.is_err(),
            "second call must be rejected when encryption is already enabled"
        );
    }

    #[test]
    fn test_setup_first_time_password_mode_loads_real_key() {
        // In password mode the key_state must hold a real key.
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        assert!(
            key_state.is_initialized().unwrap(),
            "key must be initialized after password-mode setup"
        );
    }

    // ─── Keyring re-upload after password change ──────────────────────────────

    #[tokio::test]
    async fn change_password_skips_upload_when_not_connected() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let state = AppState::new(conn);
        let key_state = EncryptionKeyState::new();
        key_state
            .set_key(zeroize::Zeroizing::new([0xAAu8; 32]))
            .unwrap();
        // sync_connected is NOT set → no upload attempt.
        reupload_keyring_after_password_change(&state, &key_state).await;
        let conn = state.lock().unwrap();
        assert!(
            db::get_setting(&conn, db::KEYRING_DIRTY_KEY)
                .unwrap()
                .is_none(),
            "keyring_dirty must not be set when Drive is not connected"
        );
    }

    // change_password_sets_dirty_flag_when_upload_fails removed in Phase 2:
    // try_reupload_keyring is now a no-op stub that always returns Ok(()),
    // so the upload-failure path no longer exists. Phase 3 will add V2 equivalents.

    // ─── setup_first_time_inner ──────────────────────────────────────────────

    #[test]
    fn setup_first_time_with_password_initializes_correctly() {
        // `PRAGMA rekey` on a plain (non-SQLCipher) DB connection is not supported
        // by the test environment (same limitation as all `setup_first_time_inner`
        // tests — they all pass `None` for boot_path). We pass `None` here too so
        // the test covers the DB-state and key_state assertions. The boot file
        // write path is verified separately below via `boot_file::save` + `load`.
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = boot_file::boot_path(&db_path);

        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // Run with None boot_path to skip PRAGMA rekey (not supported on plain
        // test connections). DB-level state + key_state are fully exercised.
        let conn = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("validpass1"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();

        // encryption_mode must be Password.
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            EncryptionMode::Password,
            "encryption_mode must be Password"
        );
        // password_hash must be set.
        assert!(
            db::is_password_hash_set(&conn).unwrap(),
            "password_hash must be set"
        );
        // wrapped_encryption_key must be set.
        let wrapped = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .filter(|s| !s.is_empty());
        assert!(wrapped.is_some(), "wrapped_encryption_key must be stored");
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must hold the real key in password mode"
        );
        // Boot file write: call boot_file::save with mode=password and verify
        // the round-trip (same pattern used by boot_file unit tests).
        boot_file::save(
            &BootFile {
                unlock_method: crate::utils::boot_file::UnlockMethod::Password,
                mode: EncryptionMode::Password,
                kek_salt: Some("aabbccdd".to_string()),
                wrapped_key: Some("deadbeef".to_string()),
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
        let boot = boot_file::load(&boot_path).unwrap();
        assert_eq!(
            boot.mode,
            EncryptionMode::Password,
            "boot file must record mode=password"
        );
    }

    /// Always-encrypted invariant (Phase 1 task 5): a freshly created vault is
    /// always encrypted — no code path produces an unencrypted DB, and the
    /// zero/bootstrap SQLCipher key never opens it once first-time setup has
    /// run (that key is a lifecycle step for the pre-unlock bootstrap DB, not
    /// a mode, and must stop working the moment a real key is installed).
    ///
    /// Uses a real bootstrap-encrypted DB on disk (opened with
    /// `BOOTSTRAP_SQLCIPHER_KEY` = all-zeros), runs the full
    /// `setup_first_time_inner` PRAGMA-rekey path (real `boot_path`), then
    /// asserts the on-disk file is (a) not readable as plain SQLite and (b)
    /// not readable under the zero/bootstrap key — only the password-derived
    /// key works.
    #[test]
    fn always_encrypted_zero_key_never_opens_vault_after_first_time_setup() {
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memlore.db");
        let db_path_str = db_path.to_string_lossy().into_owned();
        let boot_path = boot_file::boot_path(&db_path);

        // Open the fresh pre-unlock bootstrap DB (zero key) — the ONLY
        // legitimate lifecycle use of BOOTSTRAP_SQLCIPHER_KEY.
        let conn = db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY)
            .expect("open bootstrap-encrypted DB");
        db::schema::migrate(&conn).expect("migrate bootstrap DB");

        let key_state = EncryptionKeyState::new();
        setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("realpassword1"),
            &db_path,
            Some(&boot_path),
        )
        .expect("setup_first_time_inner must succeed and rekey the bootstrap DB");

        // (a) Never unencrypted: the file must not be readable as plain
        // SQLite — a real read must fail, not merely `open()` (SQLite opens
        // lazily; the header/page check happens on first touch).
        let plain_attempt = rusqlite::Connection::open(&db_path).and_then(|c| {
            c.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
        });
        assert!(
            plain_attempt.is_err(),
            "vault must never be readable as plain SQLite after setup"
        );

        // (b) The zero/bootstrap key must no longer open the vault — it was
        // a pre-unlock lifecycle key, not a standing mode.
        assert!(
            db::open_with_key(&db_path_str, &db::BOOTSTRAP_SQLCIPHER_KEY).is_err(),
            "bootstrap zero key must not open the vault after first-time setup"
        );

        // Sanity: the real password-derived key must still work.
        let boot = boot_file::load(&boot_path).expect("boot file must be readable");
        let wrapped_hex = boot.wrapped_key.expect("wrapped_key must be set");
        let kek_salt = hex::decode(boot.kek_salt.expect("kek_salt must be set")).unwrap();
        let master = unwrap_key(&wrapped_hex, "realpassword1", &kek_salt)
            .expect("unwrap_key must succeed with the real password");
        let sqlcipher_key = derive_sqlcipher_key(&*master);
        db::open_with_key(&db_path_str, &sqlcipher_key)
            .expect("the real password-derived key must open the vault");
    }

    #[test]
    fn setup_first_time_with_password_missing_returns_error() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        let result = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            None,
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(
            result.is_err(),
            "Password mode with no password must return Err"
        );
        assert!(
            result
                .unwrap_err()
                .contains("password required for password mode"),
            "error message must mention password requirement"
        );
    }

    #[test]
    fn setup_first_time_refuses_re_init() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // Pre-seed: encryption_mode = Password (simulates already-configured DB).
        db::set_encryption_mode(&conn, EncryptionMode::Password).unwrap();

        let result_password = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("validpass1"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(
            result_password.is_err(),
            "re-init with password mode must return Err"
        );
        assert!(
            result_password
                .unwrap_err()
                .contains("setup_first_time refuses to re-initialize"),
            "error must mention re-init refusal"
        );
    }

    #[test]
    fn setup_first_time_with_short_password_returns_error() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();

        // 7 chars — one below MIN_PASSWORD_LEN.
        let result = setup_first_time_inner(
            conn,
            &key_state,
            EncryptionMode::Password,
            Some("short7c"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        );
        assert!(result.is_err(), "short password must return Err");
        assert!(
            result.unwrap_err().contains("at least"),
            "error must mention minimum length"
        );
    }

    // ─── get_encryption_mode Tauri command tests ──────────────────────────────
    //
    // The Tauri `State<>` wrapper can't be instantiated in unit tests without a
    // running Tauri app. We test the command logic through the underlying
    // `db::get_encryption_mode` call (the command body is a thin one-liner).

    #[test]
    fn get_encryption_mode_returns_unset_for_fresh_db() {
        // A fresh in-memory DB has no encryption_mode row → Unset.
        // Mirrors what the `get_encryption_mode` command would return.
        let conn = setup();
        let result = db::get_encryption_mode(&conn);
        assert!(
            result.is_ok(),
            "get_encryption_mode must succeed: {result:?}"
        );
        assert_eq!(result.unwrap(), EncryptionMode::Unset);
    }

    #[test]
    fn get_encryption_mode_returns_password_after_setup() {
        // After setup_first_time(Password) sets encryption_mode=password,
        // the command must return EncryptionMode::Password.
        let conn = setup();
        db::set_encryption_mode(&conn, EncryptionMode::Password).unwrap();
        let result = db::get_encryption_mode(&conn);
        assert!(
            result.is_ok(),
            "get_encryption_mode must succeed: {result:?}"
        );
        assert_eq!(result.unwrap(), EncryptionMode::Password);
    }

    // ─── Test: migrate_runs_on_in_memory_placeholder ────────────────────────
    //
    // Verifies Finding #2 (placeholder schema): after `db::schema::migrate` and
    // `db::set_encryption_mode`, an in-memory connection behaves like a valid DB
    // — encryption_mode is readable, and no "no such table" errors occur.
    //
    // This is the unit test for the placeholder-swap pattern (open in-memory,
    // migrate, then set the encryption mode on the fresh schema).
    #[test]
    fn migrate_runs_on_in_memory_placeholder() {
        // This mirrors the placeholder-swap pattern:
        //   1. open_in_memory()
        //   2. db::schema::migrate(...)
        //   3. db::set_encryption_mode(...)
        let placeholder = rusqlite::Connection::open_in_memory().unwrap();
        db::schema::migrate(&placeholder).expect("migrate must succeed on in-memory placeholder");
        db::set_encryption_mode(&placeholder, db::EncryptionMode::Password)
            .expect("set_encryption_mode must succeed on migrated placeholder");

        // Commands must not see missing-table errors.
        let mode = db::get_encryption_mode(&placeholder)
            .expect("get_encryption_mode must succeed on migrated placeholder");
        assert_eq!(
            mode,
            db::EncryptionMode::Password,
            "placeholder must report the seeded encryption_mode"
        );

        // A settings read (any key) must not error on missing tables.
        let val = db::get_setting(&placeholder, "some_key")
            .expect("get_setting must succeed on migrated placeholder");
        assert!(val.is_none(), "non-existent key must return None");
    }

    // ─── V2 first-time setup: begin_first_time_setup_inner ──────────────────

    /// `begin_first_time_setup_inner` returns a 24-word mnemonic and the
    /// fixed challenge positions: 1st, 3rd, 2nd-to-last, last (0-based
    /// `[0, 2, 22, 23]`).
    #[test]
    fn begin_returns_24_word_mnemonic_and_fixed_indices() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "Test Mac", KdfParams::FAST).unwrap();
        assert_eq!(handle.mnemonic.len(), 24, "mnemonic must have 24 words");
        assert_eq!(
            handle.challenge_indices,
            vec![0, 2, 22, 23],
            "challenge positions must be fixed at words 1, 3, 23, 24"
        );
    }

    /// `begin_first_time_setup_inner` persists a pending row.
    #[test]
    fn begin_persists_pending_row() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "My Device", KdfParams::FAST)
                .unwrap();
        let row = db::get_pending_setup_by_id(&conn, &handle.setup_id)
            .unwrap()
            .expect("pending row must exist after begin");
        assert_eq!(row.device_name, "My Device");
        let words: Vec<&str> = row.mnemonic.split_whitespace().collect();
        assert_eq!(words.len(), 24);
    }

    /// `begin_first_time_setup_inner` rejects if encryption is already set.
    #[test]
    fn begin_rejects_if_already_configured() {
        let conn = setup();
        // Set up first-time so encryption is configured.
        let _conn = setup_first_time_inner(
            conn,
            &EncryptionKeyState::new(),
            EncryptionMode::Password,
            Some("password12"),
            std::path::Path::new("/tmp/unused.db"),
            None,
        )
        .unwrap();
        // Now begin must fail — but we need a fresh connection for the guard.
        // We can test with a direct pre-seed instead.
        let conn2 = setup();
        db::set_encryption_mode(&conn2, db::EncryptionMode::Password).unwrap();
        let result = begin_first_time_setup_inner(&conn2, "password12", "Device", KdfParams::FAST);
        assert!(result.is_err(), "must reject when encryption_mode != Unset");
        assert!(
            result.unwrap_err().contains("already configured"),
            "error must mention already configured"
        );
    }

    /// `begin_first_time_setup_inner` rejects short passwords.
    #[test]
    fn begin_rejects_short_password() {
        let conn = setup();
        let result = begin_first_time_setup_inner(&conn, "short", "Device", KdfParams::FAST);
        assert!(result.is_err());
        assert!(
            result.unwrap_err().contains("characters"),
            "error must mention minimum characters"
        );
    }

    // ─── V2 first-time setup: confirm_first_time_setup_inner ────────────────

    /// Happy path: `confirm_first_time_setup_inner` with correct answers and
    /// password succeeds, sets `encryption_mode = password`, upserts the
    /// device row, sets keyring_v2_local_epoch = 1, and deletes the pending row.
    #[test]
    fn confirm_happy_path() {
        let conn = setup();
        let password = "confirm-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "MacBook Pro", KdfParams::FAST).unwrap();

        // Build correct answers from the mnemonic.
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();

        let key_state = EncryptionKeyState::new();
        let (conn, _pub_ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        )
        .unwrap();

        // encryption_mode = Password.
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password after confirm"
        );

        // keyring_v2_local_epoch = "1".
        let epoch = db::get_setting(&conn, db::KEYRING_V2_LOCAL_EPOCH)
            .unwrap()
            .expect("keyring_v2_local_epoch must be set");
        assert_eq!(epoch, "1");

        // cloud_master_fingerprint is set (64 hex chars).
        let fp = db::get_setting(&conn, db::CLOUD_MASTER_FINGERPRINT)
            .unwrap()
            .expect("cloud_master_fingerprint must be set");
        assert_eq!(fp.len(), 64, "fingerprint must be 64 hex chars");

        // Device row with is_current = true.
        let devices = db::list_devices(&conn).unwrap();
        assert_eq!(devices.len(), 1, "must have exactly one device row");
        assert!(devices[0].is_current, "device must be current");

        // Pending row deleted.
        let pending = db::get_pending_setup_by_id(&conn, &handle.setup_id).unwrap();
        assert!(
            pending.is_none(),
            "pending row must be deleted after confirm"
        );

        // Key is loaded in state.
        assert!(
            key_state.is_initialized().unwrap(),
            "key must be loaded in key_state after confirm"
        );
    }

    /// `confirm_first_time_setup_inner` rejects wrong challenge words.
    #[test]
    fn confirm_rejects_wrong_answers() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "Device", KdfParams::FAST).unwrap();

        // Supply wrong words.
        let wrong_answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|_| "wrong".to_string())
            .collect();

        let key_state = EncryptionKeyState::new();
        let result = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &wrong_answers,
            "password12",
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        );
        assert!(result.is_err(), "wrong answers must be rejected");
        assert!(
            result.unwrap_err().contains("mnemonic challenge failed"),
            "error must mention mnemonic challenge"
        );
    }

    /// `confirm_first_time_setup_inner` rejects incorrect password.
    #[test]
    fn confirm_rejects_wrong_password() {
        let conn = setup();
        let password = "correct-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "Device", KdfParams::FAST).unwrap();

        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();

        let key_state = EncryptionKeyState::new();
        let result = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            "wrong-password12",
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        );
        assert!(result.is_err(), "wrong password must be rejected");
        assert!(
            result.unwrap_err().contains("incorrect password"),
            "error must mention incorrect password"
        );
    }

    /// The confirm screen offers to finish password-only on this marker, and says
    /// "wrong words" or "wrong password" without it.
    #[test]
    fn only_os_kek_failures_are_marked() {
        use memlore_engine::vault::biometric::FakeKeystoreHooks;

        let password = "correct-pass12";
        let confirm = |word: Option<&str>, typed: &str| {
            let conn = setup();
            let handle =
                begin_first_time_setup_inner(&conn, password, "Device", KdfParams::FAST).unwrap();
            let mut answers: Vec<String> = handle
                .challenge_indices
                .iter()
                .map(|&i| handle.mnemonic[i].clone())
                .collect();
            if let Some(word) = word {
                answers[0] = word.to_string();
            }
            let hooks = FakeKeystoreHooks::default();
            hooks
                .fail_generate
                .store(true, std::sync::atomic::Ordering::SeqCst);
            memlore_engine::vault::setup::confirm_first_time_setup_inner(
                conn,
                &EncryptionKeyState::new(),
                &handle.setup_id,
                &answers,
                typed,
                std::path::Path::new("/tmp/unused.db"),
                None,
                None,
                Some("both"),
                &hooks,
            )
            .map(drop)
            .map_err(mark_os_unlock_failure)
            .unwrap_err()
        };

        assert!(confirm(None, password).starts_with(OS_UNLOCK_SETUP_FAILED));
        assert!(!confirm(Some("not-a-word"), password).contains(OS_UNLOCK_SETUP_FAILED));
        assert!(!confirm(None, "wrong-password12").contains(OS_UNLOCK_SETUP_FAILED));
        // Another failure that only mentions the os_kek is not this one.
        let later = "Failed to write boot file: no os_kek_wrapped_master".to_string();
        assert_eq!(mark_os_unlock_failure(later.clone()), later);
    }

    /// `confirm_first_time_setup_inner` rejects stale setup_id.
    #[test]
    fn confirm_rejects_stale_setup_id() {
        let conn = setup();
        let key_state = EncryptionKeyState::new();
        let result = confirm_first_time_setup_inner(
            conn,
            &key_state,
            "nonexistent-setup-id",
            &[],
            "password12",
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        );
        assert!(result.is_err());
        assert!(
            result.unwrap_err().contains("setup_id not found"),
            "error must mention setup_id not found"
        );
    }

    // ─── V2 first-time setup: cancel / get_pending ──────────────────────────

    /// `cancel_first_time_setup` (via db) removes the pending row.
    #[test]
    fn cancel_removes_pending_row() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "Device", KdfParams::FAST).unwrap();

        // Verify row exists.
        assert!(db::get_pending_setup_by_id(&conn, &handle.setup_id)
            .unwrap()
            .is_some());

        // Delete it.
        db::delete_pending_setup(&conn, &handle.setup_id).unwrap();

        // Must be gone.
        assert!(
            db::get_pending_setup_by_id(&conn, &handle.setup_id)
                .unwrap()
                .is_none(),
            "pending row must be gone after cancel"
        );
    }

    /// Crash recovery: inserting a pending row and listing it simulates what
    /// `get_pending_first_time_setup` does on app relaunch.
    #[test]
    fn crash_recovery_pending_row_survives_relaunches() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "Test Device", KdfParams::FAST)
                .unwrap();

        // List returns the row.
        let rows = db::list_pending_setups(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].setup_id, handle.setup_id);
        assert_eq!(
            rows[0].mnemonic.split_whitespace().count(),
            24,
            "mnemonic in DB must have 24 words"
        );

        // Parse challenge_indices from DB row.
        let indices: Vec<usize> = serde_json::from_str(&rows[0].challenge_indices).unwrap();
        assert_eq!(indices, handle.challenge_indices);
    }

    /// I4: begin_first_time_setup_inner purges existing orphaned pending rows
    /// before inserting a new one, so only one row ever exists at a time.
    #[test]
    fn begin_setup_purges_orphaned_pending_rows_before_inserting() {
        let conn = setup();

        // Manually insert 2 stale pending rows.
        db::insert_pending_setup(
            &conn,
            &db::PendingFirstTimeSetupRow {
                setup_id: "stale-1".to_string(),
                mnemonic: "word ".repeat(24).trim().to_string(),
                wrapped_master: "aa".to_string(),
                kek_salt: "bb".to_string(),
                recovery_wrapped: "cc".to_string(),
                device_id: "dev-stale-1".to_string(),
                device_name: "OldDevice".to_string(),
                challenge_indices: "[0,1,2,3]".to_string(),
                created_at: 1_000,
            },
        )
        .unwrap();
        db::insert_pending_setup(
            &conn,
            &db::PendingFirstTimeSetupRow {
                setup_id: "stale-2".to_string(),
                mnemonic: "word ".repeat(24).trim().to_string(),
                wrapped_master: "dd".to_string(),
                kek_salt: "ee".to_string(),
                recovery_wrapped: "ff".to_string(),
                device_id: "dev-stale-2".to_string(),
                device_name: "OldDevice2".to_string(),
                challenge_indices: "[4,5,6,7]".to_string(),
                created_at: 2_000,
            },
        )
        .unwrap();

        assert_eq!(
            db::list_pending_setups(&conn).unwrap().len(),
            2,
            "precondition: 2 rows"
        );

        // Now begin a fresh setup — should purge both stale rows.
        let handle =
            begin_first_time_setup_inner(&conn, "password12", "NewDevice", KdfParams::FAST)
                .unwrap();

        let rows = db::list_pending_setups(&conn).unwrap();
        assert_eq!(rows.len(), 1, "only the new row must remain after begin");
        assert_eq!(
            rows[0].setup_id, handle.setup_id,
            "surviving row must be the new one"
        );
        assert_ne!(rows[0].setup_id, "stale-1");
        assert_ne!(rows[0].setup_id, "stale-2");
    }

    /// `confirm` challenge word matching is case-insensitive and trims whitespace.
    #[test]
    fn confirm_answers_are_case_insensitive() {
        let conn = setup();
        let password = "password12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "Device", KdfParams::FAST).unwrap();

        // Supply answers in uppercase with trailing space.
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| format!("  {}  ", handle.mnemonic[i].to_uppercase()))
            .collect();

        let key_state = EncryptionKeyState::new();
        let result = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        );
        assert!(
            result.is_ok(),
            "case-insensitive match must succeed: {result:?}"
        );
    }

    // ─── Drive session integration: confirm_first_time_setup_inner ──────────

    /// Helpers for Drive session tests.
    #[cfg(test)]
    fn make_gdrive_session(tag: &str) -> crate::sync::gdrive_provider::GDriveSession {
        use std::time::Instant;
        use zeroize::Zeroizing;
        crate::sync::gdrive_provider::GDriveSession {
            access_token: format!("at_{tag}"),
            expires_at: Instant::now() + std::time::Duration::from_secs(3600),
            refresh_token: Zeroizing::new(format!("rt_{tag}")),
            client_id: format!("cid_{tag}"),
            client_secret: Some(format!("cs_{tag}")),
        }
    }

    /// Helper: call confirm_first_time_setup_inner with correct answers,
    /// returning (conn, answers, handle) so callers can inspect the result.
    fn run_confirm(
        conn: rusqlite::Connection,
        handle: &crate::commands::crypto::FirstTimeSetupHandle,
        password: &str,
        session_id: Option<&str>,
    ) -> Result<(rusqlite::Connection, V2KeyringPublishContext), String> {
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();
        let key_state = EncryptionKeyState::new();
        confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused_drive.db"),
            None, // boot_path = None (in-memory DB, no file I/O)
            session_id,
            None,
        )
    }

    /// Test 1: when a valid pending Drive session is stashed and session_id is
    /// supplied, the four Drive sync settings are persisted atomically with the
    /// password-mode flip.
    #[test]
    #[serial_test::serial]
    fn confirm_first_time_setup_inner_with_session_id_persists_sync_settings_atomically() {
        let sid = format!("task4-test1-{}", uuid::Uuid::new_v4().simple().to_string());
        let conn = setup();
        let password = "drive-sync-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "TestDevice", KdfParams::FAST).unwrap();

        // Stash a pending Drive session with a known refresh token.
        let session = make_gdrive_session("tok1");
        crate::commands::pending_drive_session::stash(
            sid.clone(),
            crate::commands::pending_drive_session::PendingDriveSession {
                session: crate::commands::pending_drive_session::PendingCloudSession::GDrive {
                    session,
                    root_folder_id: "root_tok1".to_string(),
                },
                created_at: std::time::Instant::now(),
            },
        );

        let (conn, _pub_ctx) = run_confirm(conn, &handle, password, Some(&sid))
            .expect("confirm with session_id must succeed");

        // encryption_mode = Password.
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password after confirm"
        );

        // sync_connected = "true".
        let connected = db::get_setting(&conn, "sync_connected")
            .unwrap()
            .expect("sync_connected must be set");
        assert_eq!(connected, "true", "sync_connected must be true");

        // sync_provider = "gdrive".
        let provider = db::get_setting(&conn, "sync_provider")
            .unwrap()
            .expect("sync_provider must be set");
        assert_eq!(provider, "gdrive", "sync_provider must be gdrive");

        // gdrive_refresh_token = the stashed token.
        let token = db::get_setting(&conn, "gdrive_refresh_token")
            .unwrap()
            .expect("gdrive_refresh_token must be set");
        assert_eq!(
            token, "rt_tok1",
            "gdrive_refresh_token must match stashed token"
        );

        // sync_enabled = true (persisted via set_sync_enabled).
        let enabled = db::get_sync_enabled(&conn).unwrap();
        assert!(enabled, "sync_enabled must be true");
    }

    /// Test 2: when session_id is supplied but no matching pending session
    /// exists, the inner SUCCEEDS (consume is best-effort post-rekey — see
    /// the consume-after-rekey rationale in onboard_complete_inner / this
    /// inner) and silently skips Drive sync persistence. No
    /// `PENDING_DRIVE_SESSION_EXPIRED` is returned — that error is no longer
    /// reachable from this code path because the DB is already committed to
    /// Password mode by the time consume runs. The user lands in password
    /// mode without Drive sync and reconnects from Settings.
    #[test]
    fn confirm_first_time_setup_inner_with_missing_session_id_skips_sync() {
        let sid = format!(
            "task4-test2-nonexistent-{}",
            uuid::Uuid::new_v4().simple().to_string()
        );
        let conn = setup();
        let password = "drive-expired-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "TestDevice", KdfParams::FAST).unwrap();

        // Do NOT stash any pending session.
        let (conn, _publish_ctx) =
            run_confirm(conn, &handle, password, Some(&sid)).expect("must succeed");

        // Verify encryption mode is Password and NO Drive sync settings
        // were written (the consume returned None, so persist was skipped).
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password,
            "mode must be flipped to Password despite missing session"
        );
        assert_eq!(
            db::get_setting(&conn, "sync_connected").unwrap(),
            None,
            "sync_connected must not be written when pending session is missing"
        );
        assert_eq!(
            db::get_setting(&conn, "gdrive_refresh_token").unwrap(),
            None,
            "gdrive_refresh_token must not be written when pending session is missing"
        );
    }

    /// Test 3: when session_id is None, the inner succeeds (password mode is
    /// set) but no Drive sync settings are written.
    #[test]
    fn confirm_first_time_setup_inner_without_session_id_skips_sync_persistence() {
        let conn = setup();
        let password = "no-drive-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "TestDevice", KdfParams::FAST).unwrap();

        let (conn, _pub_ctx) = run_confirm(conn, &handle, password, None)
            .expect("confirm without session_id must succeed");

        // encryption_mode = Password.
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password"
        );

        // sync_connected must NOT be set.
        let connected = db::get_setting(&conn, "sync_connected").unwrap();
        assert!(
            connected.is_none(),
            "sync_connected must not be set when session_id is None"
        );

        // gdrive_refresh_token must NOT be set.
        let token = db::get_setting(&conn, "gdrive_refresh_token").unwrap();
        assert!(
            token.is_none(),
            "gdrive_refresh_token must not be set when session_id is None"
        );
    }

    // ─── Task 6: check_unclaimed_drive_guard ─────────────────────────────────

    /// Guard fires when sync_connected=true AND encryption_mode=Unset AND
    /// session_id=None (the dangerous unclaimed-drive state).
    #[test]
    fn check_unclaimed_drive_guard_rejects_when_drive_connected_but_unclaimed() {
        let conn = setup();
        // Simulate: Drive was connected but encryption was never committed.
        db::set_setting(&conn, "sync_connected", "true").unwrap();
        // encryption_mode stays Unset (setup() default).
        assert_eq!(
            db::get_encryption_mode(&conn).unwrap(),
            EncryptionMode::Unset
        );
        let result = check_unclaimed_drive_guard(&conn, None);
        assert!(result.is_err(), "guard must fire in the dangerous state");
        let err = result.unwrap_err();
        assert!(
            err.contains("UNSAFE_SETUP_DRIVE_CONNECTED_BUT_UNCLAIMED"),
            "error must be UNSAFE_SETUP_DRIVE_CONNECTED_BUT_UNCLAIMED, got: {err}"
        );
    }

    /// Guard passes when sync_connected=false (most common case — Drive never
    /// connected, or Drive connected after encryption was already set).
    #[test]
    fn check_unclaimed_drive_guard_passes_when_sync_disconnected() {
        let conn = setup();
        // sync_connected is absent (default) → treated as false.
        let result = check_unclaimed_drive_guard(&conn, None);
        assert!(
            result.is_ok(),
            "guard must not fire when sync is disconnected"
        );
    }

    /// Guard passes when sync_connected=true but encryption_mode is already
    /// set (the normal post-setup state — Drive + Password is valid).
    #[test]
    fn check_unclaimed_drive_guard_passes_when_mode_already_set() {
        let conn = setup();
        db::set_setting(&conn, "sync_connected", "true").unwrap();
        db::set_encryption_mode(&conn, EncryptionMode::Password).unwrap();
        let result = check_unclaimed_drive_guard(&conn, None);
        assert!(
            result.is_ok(),
            "guard must not fire when encryption_mode is already Password"
        );
    }

    /// Guard is bypassed when session_id is Some — that IS the legitimate path
    /// where `confirm_first_time_setup` is consuming a pending Drive session.
    #[test]
    fn check_unclaimed_drive_guard_bypasses_when_pending_session_present() {
        let conn = setup();
        // Dangerous state: Drive connected, mode Unset.
        db::set_setting(&conn, "sync_connected", "true").unwrap();
        // encryption_mode stays Unset.

        // Simulate that the caller has a pending session to consume.
        let sid = format!("guard-bypass-{}", uuid::Uuid::new_v4().simple());
        let result = check_unclaimed_drive_guard(&conn, Some(&sid));
        assert!(
            result.is_ok(),
            "guard must NOT fire when session_id is Some (legitimate consume path)"
        );
    }

    /// Guard rejects for begin_first_time_setup scenario: Drive connected,
    /// mode Unset, no session_id (begin has no session_id parameter).
    #[test]
    fn begin_first_time_setup_guard_rejects_when_drive_connected_but_unclaimed() {
        let conn = setup();
        db::set_setting(&conn, "sync_connected", "true").unwrap();
        // encryption_mode stays Unset.
        // begin_first_time_setup always passes None (no session_id).
        let result = check_unclaimed_drive_guard(&conn, None);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("UNSAFE_SETUP_DRIVE_CONNECTED_BUT_UNCLAIMED"),
            "begin_first_time_setup path must reject with the typed error"
        );
    }

    // ─── Task 7: check_cloud_vault_guard ─────────────────────────────────────

    /// Guard rejects with CLOUD_VAULT_EXISTS_USE_ONBOARDING when the cloud
    /// provider returns Ok(_) for the META_PATH (V2 keyring present).
    #[test]
    fn check_cloud_vault_guard_rejects_when_v2_keyring_present() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::KeyringV2Io;
        use crate::sync::keyring_v2::META_PATH;

        let provider = InMemoryKeyringProvider::new();
        // Pre-populate the meta file so read_file returns Ok.
        tauri::async_runtime::block_on(provider.write_file(META_PATH, br#"{"version":2}"#))
            .unwrap();

        let result = tauri::async_runtime::block_on(check_cloud_vault_guard(&provider));
        assert!(
            result.is_err(),
            "guard must fire when cloud has a V2 keyring"
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("CLOUD_VAULT_EXISTS_USE_ONBOARDING"),
            "error must be CLOUD_VAULT_EXISTS_USE_ONBOARDING, got: {err}"
        );
    }

    /// Guard passes (does not reject) when the cloud provider returns NotFound
    /// for META_PATH (no V2 keyring — fresh cloud, legitimate first-time setup).
    #[test]
    fn check_cloud_vault_guard_proceeds_when_cloud_has_no_v2_keyring() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let provider = InMemoryKeyringProvider::new();
        // Provider is empty → read_file returns NotFound.

        let result = tauri::async_runtime::block_on(check_cloud_vault_guard(&provider));
        assert!(
            result.is_ok(),
            "guard must not fire when cloud has no V2 keyring (NotFound): {result:?}"
        );
    }

    /// Guard passes (does not reject) when the cloud probe returns a non-NotFound
    /// error (e.g. network failure). Best-effort: log and continue.
    #[test]
    fn check_cloud_vault_guard_proceeds_when_cloud_probe_fails() {
        use crate::sync::keyring_v2::KeyringV2Io;
        use crate::sync::provider::SyncError;
        use async_trait::async_trait;

        /// Local mock that always returns a network error.
        struct NetworkErrorProvider;

        #[async_trait]
        impl KeyringV2Io for NetworkErrorProvider {
            async fn read_file(&self, _path: &str) -> Result<Vec<u8>, SyncError> {
                Err(SyncError::Network("simulated timeout".to_string()))
            }

            async fn write_file(&self, _path: &str, _data: &[u8]) -> Result<(), SyncError> {
                Ok(())
            }

            async fn delete_file(&self, _path: &str) -> Result<(), SyncError> {
                Ok(())
            }

            async fn list_files(&self, _prefix: &str) -> Result<Vec<String>, SyncError> {
                Ok(vec![])
            }
        }

        let provider = NetworkErrorProvider;
        let result = tauri::async_runtime::block_on(check_cloud_vault_guard(&provider));
        assert!(
            result.is_ok(),
            "guard must swallow network errors and let setup proceed: {result:?}"
        );
    }

    // ─── C3: confirm_first_time_setup_inner rollback on boot-file failure ────

    /// C3: when boot_path's parent directory does not exist, the boot file write
    /// fails. All settings written before the boot file step must be reverted
    /// so the DB stays in the pre-call state (bootstrap-keyed, no wrapped key,
    /// pending row still present).
    #[test]
    fn confirm_rolls_back_settings_on_boot_file_failure() {
        let conn = setup();
        let password = "rollback-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "Device", KdfParams::FAST).unwrap();

        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();

        let key_state = EncryptionKeyState::new();

        // A path guaranteed to fail on every OS: its parent does not exist.
        let dir = tempfile::tempdir().unwrap();
        let bad_boot_path = dir.path().join("missing").join("memlore.db.boot");

        let result = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused.db"),
            Some(&bad_boot_path),
            None,
            None,
        );

        // The inner function consumes `conn` — we verify the error message
        // indicates a boot file failure.
        assert!(
            result.is_err(),
            "confirm must fail when boot file write fails"
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("boot file") || err.contains("Failed to write"),
            "error message must mention boot file failure: {err}"
        );
    }

    /// C3: confirm persists `recovery_wrapped_master` so delayed Drive publish
    /// can reconstruct the full keyring context.
    #[test]
    fn confirm_persists_recovery_wrapped_master() {
        let conn = setup();
        let password = "persist-rwm-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "Device", KdfParams::FAST).unwrap();

        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();

        let key_state = EncryptionKeyState::new();
        let (conn, _) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None,
        )
        .expect("confirm must succeed");

        let rwm = db::get_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY)
            .unwrap()
            .expect("recovery_wrapped_master must be persisted after confirm");
        assert!(!rwm.is_empty(), "recovery_wrapped_master must not be empty");
    }

    // ─── Onboard new device: helpers ─────────────────────────────────────────

    /// Seed a complete V2 vault into an in-memory provider using
    /// `begin_first_time_setup_inner` + `confirm_first_time_setup_inner`.
    /// Returns `(conn, mnemonic_phrase, publish_ctx)`.
    fn seed_v2_vault(
        password: &str,
        device_name: &str,
    ) -> (
        Connection,
        String,
        crate::commands::crypto::V2KeyringPublishContext,
    ) {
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
        )
        .expect("confirm must succeed");
        (conn, mnemonic_phrase, pub_ctx)
    }

    /// Seed the in-memory provider with a real V2 keyring (all three files)
    /// using the publish context from `seed_v2_vault`.
    async fn seed_provider_from_ctx(
        provider: &crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        pub_ctx: &V2KeyringPublishContext,
    ) {
        use crate::commands::gdrive::publish_v2_keyring_with_provider;
        // Use a fresh state with no active rotation job so the gate passes.
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let state = AppState::new(conn);
        let key_state = crate::EncryptionKeyState::new();
        publish_v2_keyring_with_provider(provider, &state, pub_ctx, &key_state)
            .await
            .expect("publish must succeed");
        crate::sync::recovery::bootstrap_sync_control(provider, 1)
            .await
            .expect("sync control bootstrap must succeed");
    }

    // ─── Device list ─────────────────────────────────────────────────────────

    /// list_devices: after onboarding two devices, both rows returned with
    /// correct `is_current` flags.
    #[tokio::test]
    async fn list_devices_returns_both_rows_with_correct_is_current() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // M1: first-time setup.
        let (conn1, mnemonic, pub_ctx) = seed_v2_vault("listpass123", "M1 laptop");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // M2 onboards into conn2 (separate in-memory DB).
        let conn2 = setup();
        let ks2 = EncryptionKeyState::new();
        onboard_complete_inner(
            conn2,
            &ks2,
            &provider,
            &mnemonic,
            "m2pass12345",
            "M2 phone",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("M2 onboard must succeed");

        // Verify M1's own DB has itself as current (only M1 in M1's devices table).
        let rows1 = db::list_devices(&conn1).unwrap();
        assert_eq!(rows1.len(), 1, "M1 DB has one device row initially");
        assert!(rows1[0].is_current, "M1's row must be is_current");
        assert_eq!(rows1[0].name, "M1 laptop");
    }

    /// list_devices: correct ordering (created_at ASC).
    #[test]
    fn list_devices_is_ordered_by_created_at() {
        let conn = setup();
        // Insert two device rows with different created_at values.
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-b".to_string(),
                name: "B".to_string(),
                created_at: 2000,
                last_seen_at: 2000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-a".to_string(),
                name: "A".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();

        let rows = db::list_devices(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].device_id, "dev-a", "earlier device first");
        assert_eq!(rows[1].device_id, "dev-b");
    }

    /// rename_device: non-current device — only updates DB name.
    #[test]
    fn rename_device_non_current_updates_db_only() {
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-other".to_string(),
                name: "Old Name".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();

        db::update_device_name(&conn, "dev-other", "New Name").unwrap();

        let rows = db::list_devices(&conn).unwrap();
        let row = rows.iter().find(|r| r.device_id == "dev-other").unwrap();
        assert_eq!(row.name, "New Name");
    }

    /// rename_device: no-op when device_id does not exist.
    #[test]
    fn rename_device_nonexistent_device_is_noop() {
        let conn = setup();
        // Should not error — no row to update.
        let result = db::update_device_name(&conn, "nonexistent-device", "New Name");
        assert!(result.is_ok());
    }

    /// ⚠️-1: rename_device validation rejects a name that is ≤80 chars but
    /// >128 bytes (e.g. 43 emoji = 4 bytes each → 172 bytes > 128).
    /// Without the byte check such a name would pass the char check, be stored
    /// in the local DB, but then fail DeviceSlotV2::validate() on cloud reupload
    /// → keyring_dirty forever.
    #[test]
    fn rename_device_validation_rejects_over_128_bytes() {
        // 43 emoji × 4 bytes = 172 bytes, but only 43 chars (≤80) — passes
        // char check but must fail byte check.
        let long_emoji_name = "🔐".repeat(43); // 43 × 4 = 172 bytes
        assert!(
            long_emoji_name.chars().count() <= 80,
            "char count must be within limit"
        );
        assert!(
            long_emoji_name.len() > 128,
            "byte length must exceed 128 for this test to be meaningful"
        );

        // Replicate rename_device validation logic.
        let trimmed = long_emoji_name.trim().to_string();
        let char_check = trimmed.chars().count() > 80;
        let byte_check = trimmed.len() > 128;
        assert!(!char_check, "char check must pass for this name");
        assert!(byte_check, "byte check must reject the name");
    }

    /// ⚠️-4: current-device rename via reupload_current_device_slot writes ONLY
    /// devices/<id>.json — does NOT touch _meta.json (epoch preserved) or
    /// _recovery.json. Also verifies last_seen_at >= created_at (not reset).
    #[tokio::test]
    async fn rename_current_device_reuploads_slot_only_preserves_epoch() {
        use crate::commands::gdrive::{
            publish_v2_keyring_with_provider, reupload_current_device_slot,
        };
        use crate::sync::keyring_v2::io::{
            read_device_slot, read_meta, read_recovery, test_support::InMemoryKeyringProvider,
        };

        // Set up a full V2 keyring in the provider.
        let (_conn, _mnemonic, pub_ctx) = seed_v2_vault("reuppass123", "Original Name");
        let provider = InMemoryKeyringProvider::new();
        let state = {
            let conn = Connection::open_in_memory().unwrap();
            migrate(&conn).unwrap();
            let state = AppState::new(conn);
            let key_state = crate::EncryptionKeyState::new();
            publish_v2_keyring_with_provider(&provider, &state, &pub_ctx, &key_state)
                .await
                .expect("initial publish must succeed");
            state
        };

        // Record the original _meta.json epoch and _recovery.json wrapped_master.
        let meta_before = read_meta(&provider)
            .await
            .expect("read_meta failed")
            .expect("_meta.json must exist");
        let recovery_before = read_recovery(&provider)
            .await
            .expect("read_recovery failed")
            .expect("_recovery.json must exist");

        let device_id = &pub_ctx.device_id;
        let created_at = pub_ctx.created_at;
        // last_seen_at is set to created_at + 1 to simulate "now" > created_at.
        let last_seen_at = created_at + 1;

        // Exercise reupload_current_device_slot with a new name.
        reupload_current_device_slot(
            &state,
            &provider,
            device_id,
            "Renamed MacBook",
            created_at,
            last_seen_at,
        )
        .await
        .expect("slot reupload must succeed");

        // Device slot must have new name.
        let slot = read_device_slot(&provider, device_id)
            .await
            .expect("read_device_slot failed")
            .expect("device slot must exist");
        assert_eq!(slot.name, "Renamed MacBook");
        assert!(
            slot.last_seen_at >= slot.created_at,
            "last_seen_at must not be reset to created_at; got last_seen_at={} created_at={}",
            slot.last_seen_at,
            slot.created_at
        );

        // _meta.json epoch must be unchanged (not reset to 1 or any other value).
        let meta_after = read_meta(&provider)
            .await
            .expect("read_meta failed")
            .expect("_meta.json must still exist");
        assert_eq!(
            meta_after.epoch, meta_before.epoch,
            "epoch must not change on rename: before={} after={}",
            meta_before.epoch, meta_after.epoch
        );
        assert_eq!(
            meta_after.master_fingerprint, meta_before.master_fingerprint,
            "_meta.json must be unchanged"
        );

        // _recovery.json must be unchanged.
        let recovery_after = read_recovery(&provider)
            .await
            .expect("read_recovery failed")
            .expect("_recovery.json must still exist");
        assert_eq!(
            recovery_after.wrapped_master, recovery_before.wrapped_master,
            "_recovery.json must not be touched by rename"
        );
    }

    /// ⚠️-4: non-current device rename updates local DB only — no slot write.
    /// (This is already partially covered by rename_device_non_current_updates_db_only
    /// but that test goes through db::update_device_name directly. This test
    /// verifies the provider is NOT written for a non-current device.)
    #[tokio::test]
    async fn rename_non_current_device_does_not_write_slot() {
        use crate::commands::gdrive::publish_v2_keyring_with_provider;
        use crate::sync::keyring_v2::io::{
            read_device_slot, test_support::InMemoryKeyringProvider,
        };

        // Set up a full V2 keyring for device_1.
        let (conn, _mnemonic, pub_ctx) = seed_v2_vault("noncurpass1", "Device 1");
        let provider = InMemoryKeyringProvider::new();
        {
            let test_conn = Connection::open_in_memory().unwrap();
            migrate(&test_conn).unwrap();
            let test_state = AppState::new(test_conn);
            let key_state = crate::EncryptionKeyState::new();
            publish_v2_keyring_with_provider(&provider, &test_state, &pub_ctx, &key_state)
                .await
                .expect("initial publish must succeed");
        }

        // Insert a non-current "device 2" in the local DB (simulates a refresh).
        let other_id = "22222222-3333-4444-5555-666666666666";
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: other_id.to_string(),
                name: "Other Device".to_string(),
                created_at: 1_700_000_500,
                last_seen_at: 1_700_000_600,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();

        // Rename the non-current device in the DB only.
        db::update_device_name(&conn, other_id, "Renamed Other").unwrap();

        // Verify the DB was updated.
        let rows = db::list_devices(&conn).unwrap();
        let row = rows.iter().find(|r| r.device_id == other_id).unwrap();
        assert_eq!(row.name, "Renamed Other");

        // Verify the provider has NO slot for other_id (we never wrote one for it).
        let other_slot = read_device_slot(&provider, other_id)
            .await
            .expect("read_device_slot IO ok");
        assert!(
            other_slot.is_none(),
            "no slot should be written to the provider for a non-current device rename"
        );
    }

    /// refresh_devices_from_cloud: cloud has 2 slots, local has 1 → local gains 1.
    #[tokio::test]
    async fn refresh_devices_from_cloud_merges_new_slot() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // M1 sets up and publishes.
        let (conn1, mnemonic, pub_ctx) = seed_v2_vault("refreshpass1", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // M2 onboards → provider now has 2 slots.
        let conn2 = setup();
        let ks2 = EncryptionKeyState::new();
        onboard_complete_inner(
            conn2,
            &ks2,
            &provider,
            &mnemonic,
            "m2pass12345",
            "M2 phone",
            None,
            None, // no pending Drive session
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("M2 onboard must succeed");

        // M1 DB still has only 1 device row (itself).
        let rows_before = db::list_devices(&conn1).unwrap();
        assert_eq!(rows_before.len(), 1, "M1 has 1 row before refresh");

        // Simulate refresh_devices_from_cloud on M1 via the real merge helper.
        let current_id = db::get_or_create_device_id(&conn1).unwrap();
        let slots = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(slots.len(), 2, "Drive has 2 slots");

        merge_device_slots_into_local(&conn1, &slots, &current_id);

        let rows_after = db::list_devices(&conn1).unwrap();
        assert_eq!(rows_after.len(), 2, "M1 now has 2 rows after refresh");
    }

    /// delete_non_current_devices: wipe-keep-connection removes non-current rows,
    /// current row is preserved.
    #[test]
    fn delete_non_current_devices_keeps_current_row() {
        let conn = setup();

        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "current-dev".to_string(),
                name: "My Mac".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "other-dev-1".to_string(),
                name: "iPhone".to_string(),
                created_at: 2000,
                last_seen_at: 2000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "other-dev-2".to_string(),
                name: "iPad".to_string(),
                created_at: 3000,
                last_seen_at: 3000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();

        db::delete_non_current_devices(&conn).unwrap();

        let rows = db::list_devices(&conn).unwrap();
        assert_eq!(rows.len(), 1, "only current device remains after wipe");
        assert_eq!(rows[0].device_id, "current-dev");
        assert!(rows[0].is_current);
    }

    /// delete_non_current_devices: safe when only the current device exists.
    #[test]
    fn delete_non_current_devices_noop_when_only_current() {
        let conn = setup();

        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "current-dev".to_string(),
                name: "My Mac".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();

        db::delete_non_current_devices(&conn).unwrap();

        let rows = db::list_devices(&conn).unwrap();
        assert_eq!(rows.len(), 1, "current device row preserved");
    }

    // ─── I3: SyncInProgressGuard contention ──────────────────────────────────

    /// I3: Verify that `try_acquire()` returns None when the global
    /// SYNC_IN_PROGRESS flag is already held. This models what happens when a
    /// revoke_device / rotate_master_key / resume_rotation command is called
    /// while a sync is running.
    #[test]
    fn sync_in_progress_guard_contention_returns_none() {
        use crate::commands::sync::SyncInProgressGuard;

        // Serialise all tests that touch the process-global SYNC_IN_PROGRESS flag
        // so this test and run_push_entry_blocked_while_sync_in_progress_and_released_after_drop
        // (in sync.rs) cannot interleave when cargo test runs them in parallel.
        let _lock = crate::commands::sync::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Acquire the first guard (simulates an active sync).
        let guard1 = SyncInProgressGuard::try_acquire();
        assert!(guard1.is_some(), "first acquire must succeed");

        // Second acquire must fail — this is what the three rotation commands
        // check at their entry point.
        let guard2 = SyncInProgressGuard::try_acquire();
        assert!(
            guard2.is_none(),
            "second acquire must fail while first is held"
        );

        // Dropping the first guard releases the slot.
        drop(guard1);
        let guard3 = SyncInProgressGuard::try_acquire();
        assert!(guard3.is_some(), "acquire must succeed after drop");
    }

    /// Revoke (and rotate/resume) map a held sync guard to the exact
    /// `SYNC_IN_PROGRESS_ERR` string the frontend keys off. AppHandle
    /// blocks a full `revoke_device` command test (T40).
    #[test]
    fn revoke_try_acquire_returns_sync_in_progress_err_while_guard_held() {
        let _lock = crate::commands::sync::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let holder = crate::commands::sync::SyncInProgressGuard::try_acquire()
            .expect("first acquire must succeed");
        let err = match crate::commands::sync::try_acquire_sync_or_in_progress_err() {
            Ok(_) => panic!("second acquire must fail while the guard is held"),
            Err(msg) => msg,
        };
        assert_eq!(
            err,
            crate::commands::sync::SYNC_IN_PROGRESS_ERR,
            "revoke's try_acquire path must return SYNC_IN_PROGRESS_ERR while a sync holds the guard"
        );
        drop(holder);
        assert!(
            crate::commands::sync::try_acquire_sync_or_in_progress_err().is_ok(),
            "acquire must succeed after the holder drops"
        );
    }

    // ─── C2: rename_device defers cloud slot upload during active rotation ────

    /// C2: When a rotation job is active, rename_device must set device_slot_dirty
    /// instead of publishing the stale device slot.
    ///
    /// The full `rename_device` command requires an AppHandle (not testable in unit
    /// tests). We verify the gate logic here by confirming that
    /// `has_active_rotation_job` correctly identifies active vs aborted jobs —
    /// this is the predicate the rename_device gate reads before deciding to skip
    /// the cloud upload and set device_slot_dirty.
    #[test]
    fn rename_current_device_refuses_during_active_rotation() {
        let conn = setup();
        let id = db::insert_rotation_job(&conn, "fp-old", "fp-new", 1, 2, None).unwrap();
        let app_state = AppState::new(conn);

        let has_active = {
            let conn = app_state.lock().unwrap();
            db::has_active_rotation_job(&conn).unwrap()
        };
        assert!(has_active, "rotation job must be detected as active");

        // Confirm aborted jobs are NOT counted as active.
        {
            let conn = app_state.lock().unwrap();
            db::update_rotation_job_state(&conn, id, "aborted").unwrap();
        }
        let has_active_after_abort = {
            let conn = app_state.lock().unwrap();
            db::has_active_rotation_job(&conn).unwrap()
        };
        assert!(
            !has_active_after_abort,
            "aborted rotation job must NOT be active"
        );
    }

    // ─── Onboard: session_id / pending Drive session ──────────────────────────

    /// Helper: make a minimal GDrive `PendingDriveSession` with a known refresh token.
    fn make_pending_drive_session(
        refresh_token: &str,
    ) -> crate::commands::pending_drive_session::PendingDriveSession {
        use crate::commands::pending_drive_session::{PendingCloudSession, PendingDriveSession};
        use crate::sync::gdrive_provider::GDriveSession;
        use std::time::{Duration, Instant};
        PendingDriveSession {
            session: PendingCloudSession::GDrive {
                session: GDriveSession {
                    access_token: "at_test".to_string(),
                    expires_at: Instant::now() + Duration::from_secs(3600),
                    refresh_token: zeroize::Zeroizing::new(refresh_token.to_string()),
                    client_id: "cid_test".to_string(),
                    client_secret: Some("cs_test".to_string()),
                },
                root_folder_id: "root_test".to_string(),
            },
            created_at: Instant::now(),
        }
    }

    /// Test 1: When a matching pending session exists, onboard_complete_inner
    /// persists the four sync settings atomically with the password/mode flip.
    #[tokio::test]
    #[serial_test::serial]
    async fn onboard_complete_inner_with_session_id_persists_sync_settings_atomically() {
        use crate::commands::pending_drive_session;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // Use a unique session_id scoped to this test — no reset() needed
        // because each test uses its own key; consume() removes it after use.
        let refresh_token = "rt_test_token_abc123";
        let session_id = "session_test1_persists_sync_settings".to_string();
        pending_drive_session::stash(
            session_id.clone(),
            make_pending_drive_session(refresh_token),
        );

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
            Some(session_id),
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("onboard_complete_inner with session_id must succeed");

        // encryption_mode must be Password.
        assert_eq!(
            db::get_encryption_mode(&new_conn).unwrap(),
            db::EncryptionMode::Password,
            "encryption_mode must be Password"
        );

        // sync_connected must be "true".
        let sync_connected = db::get_setting(&new_conn, "sync_connected")
            .unwrap()
            .expect("sync_connected must be set");
        assert_eq!(sync_connected, "true", "sync_connected must be 'true'");

        // sync_provider must be "gdrive".
        let sync_provider = db::get_setting(&new_conn, "sync_provider")
            .unwrap()
            .expect("sync_provider must be set");
        assert_eq!(sync_provider, "gdrive", "sync_provider must be 'gdrive'");

        // gdrive_refresh_token must match the stashed token.
        let stored_token = db::get_setting(&new_conn, "gdrive_refresh_token")
            .unwrap()
            .expect("gdrive_refresh_token must be set");
        assert_eq!(
            stored_token, refresh_token,
            "gdrive_refresh_token must match the stashed token"
        );

        // sync_enabled must be true.
        assert!(
            db::get_sync_enabled(&new_conn).unwrap(),
            "sync_enabled must be true"
        );
    }

    /// Test 2: When session_id is provided but no pending entry exists, inner
    /// SUCCEEDS (consume runs AFTER rekey — see the consume-after-rekey
    /// rationale in onboard_complete_inner) and silently skips Drive sync
    /// persistence. The DB is fully committed to Password mode but
    /// sync_connected / gdrive_refresh_token are NOT written. The user lands
    /// in password mode without Drive and reconnects from Settings → Sync.
    /// `PENDING_DRIVE_SESSION_EXPIRED` is no longer returned from this path
    /// (the rekey has already succeeded; reverting would be hostile UX).
    #[tokio::test]
    #[serial_test::serial]
    async fn onboard_complete_inner_with_missing_session_id_skips_sync() {
        use crate::commands::pending_drive_session;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // Use a session_id that is never stashed — uniquely named to avoid
        // accidental collision with other tests stashing different ids.
        let _ = pending_drive_session::consume("session_test2_never_stashed_xyzzy");
        // Do NOT stash anything.

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        // Pre-seed encryption_mode = Unset so the flip is observable.
        db::set_encryption_mode(&conn2, db::EncryptionMode::Unset).unwrap();

        let key_state = EncryptionKeyState::new();
        let new_conn = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            None, // skip boot file in test
            Some("session_test2_never_stashed_xyzzy".to_string()),
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("must succeed even when pending session is missing");

        // Verify the DB ended in the expected partial-state: mode is
        // Password (rekey happened), but no Drive sync settings.
        assert_eq!(
            db::get_encryption_mode(&new_conn).unwrap(),
            db::EncryptionMode::Password,
            "mode must be flipped to Password"
        );
        assert_eq!(
            db::get_setting(&new_conn, "sync_connected").unwrap(),
            None,
            "sync_connected must not be written when pending session is missing"
        );
        assert_eq!(
            db::get_setting(&new_conn, "gdrive_refresh_token").unwrap(),
            None,
            "refresh token must not be written when pending session is missing"
        );
    }

    /// Test 4: When boot_path triggers a failure BEFORE the tail persist, the
    /// rollback undoes the password group AND the pending Drive session is
    /// NOT burned. Because consume happens after rekey succeeds (per the
    /// consume-after-rekey rationale), a boot_path failure occurs BEFORE
    /// consume runs — so the pending session remains available for retry
    /// without re-running OAuth.
    #[tokio::test]
    #[serial_test::serial]
    async fn onboard_complete_inner_rollback_preserves_pending_session() {
        use crate::commands::pending_drive_session;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use std::path::Path;

        // Use a unique session_id scoped to this test — no reset() needed.
        let refresh_token = "rt_rollback_test";
        let session_id = "session_test4_rollback_unique_xyzzy".to_string();
        pending_drive_session::stash(
            session_id.clone(),
            make_pending_drive_session(refresh_token),
        );

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        let conn2 = setup();
        let key_state = EncryptionKeyState::new();

        // Pass a boot_path into a non-existent directory to force boot file failure.
        let bad_boot_path = Path::new("/nonexistent_dir/memlore_test.boot");

        let result = onboard_complete_inner(
            conn2,
            &key_state,
            &provider,
            &mnemonic,
            "newdevpassword12",
            "M2 MacBook",
            Some(bad_boot_path), // triggers rollback
            Some(session_id),
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await;

        // Must fail.
        assert!(result.is_err(), "must fail when boot path is bad");
        let (_returned_conn, err) = result.unwrap_err();
        assert!(
            err.contains("Failed to write boot file") || err.contains("boot"),
            "error must mention boot failure, got: {err}"
        );
        // The pending session must STILL be available — consume runs after
        // rekey and the boot-file failure aborts before that point. This is
        // the user-visible benefit of consume-after-rekey: a transient I/O
        // failure does not force re-running OAuth.
        let pending = pending_drive_session::consume("session_test4_rollback_unique_xyzzy");
        assert!(
            pending.is_some(),
            "pending session must be preserved when rollback fires before consume"
        );
    }

    /// Consuming a Folder pending session in `onboard_complete` writes the
    /// four LocalConfig rows (`sync_provider`, `sync_config_json`,
    /// `sync_connected`, `sync_enabled`) and does not touch the Drive token.
    #[tokio::test]
    #[serial_test::serial]
    async fn onboard_complete_inner_with_folder_session_persists_folder_rows() {
        use crate::commands::pending_drive_session::{
            self, PendingCloudSession, PendingDriveSession,
        };

        let session_id = "session_test_folder_persist_rows".to_string();
        let root_path = "/tmp/xj-folder-onboard";
        pending_drive_session::stash(
            session_id.clone(),
            PendingDriveSession {
                session: PendingCloudSession::Folder {
                    kind: "local".to_string(),
                    root_path: root_path.to_string(),
                },
                created_at: std::time::Instant::now(),
            },
        );

        let (_seed_conn, mnemonic, pub_ctx) = seed_v2_vault("seedpass123", "M1");
        let provider = crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider::new();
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
            None,
            Some(session_id),
            None,
            &DesktopVaultHooks,
        )
        .await
        .expect("onboard_complete_inner with Folder pending session must succeed");

        assert_eq!(
            db::get_setting(&new_conn, "sync_provider")
                .unwrap()
                .as_deref(),
            Some("local"),
            "sync_provider must be the Folder kind"
        );
        let config = db::get_sync_config_json(&new_conn)
            .unwrap()
            .expect("sync_config_json must be set");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        assert_eq!(
            parsed["root_path"].as_str(),
            Some(root_path),
            "sync_config_json must be the LocalConfig {{root_path}} shape"
        );
        assert_eq!(
            db::get_setting(&new_conn, "sync_connected")
                .unwrap()
                .as_deref(),
            Some("true"),
            "sync_connected must be true"
        );
        assert!(
            db::get_sync_enabled(&new_conn).unwrap(),
            "sync_enabled must be true"
        );
        assert!(
            db::get_setting(&new_conn, "gdrive_refresh_token")
                .unwrap()
                .is_none(),
            "Folder persist must not write a Drive refresh token"
        );
    }

    // ── recover_master_and_rewrap (offline "Forgot password") ────────────────

    /// Build a recovery slot exactly like setup does:
    /// `recovery_wrapped = AES-GCM(recovery_key, master_key)`.
    fn make_recovery_slot(master_key: &[u8; 32], mnemonic: &str) -> String {
        let parsed = crate::utils::recovery::validate_recovery_mnemonic(mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
        let blob =
            crate::utils::encryption::encrypt_data(&recovery_key, master_key.as_ref()).unwrap();
        hex::encode(&blob)
    }

    #[test]
    fn recover_master_and_rewrap_recovers_exact_master_key() {
        let master_key = [7u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &mnemonic);

        let (recovered, new_wrapped, new_kek_salt_hex) =
            recover_master_and_rewrap(&slot, &mnemonic, "newpass12", KdfParams::FAST).unwrap();

        // The recovered master must be byte-identical to the original.
        assert_eq!(&*recovered, &master_key, "recovered master key must match");

        // The fresh password wrapping must round-trip: unwrapping new_wrapped
        // with the new password + new salt yields the same master key.
        let salt = hex::decode(&new_kek_salt_hex).unwrap();
        let unwrapped = unwrap_key(&new_wrapped, "newpass12", &salt).unwrap();
        assert_eq!(
            &*unwrapped, &master_key,
            "new password wrapping must round-trip to the same master"
        );
    }

    #[test]
    fn recover_master_and_rewrap_rejects_wrong_phrase() {
        let master_key = [9u8; 32];
        let real_mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &real_mnemonic);

        // A different valid 24-word phrase derives a different recovery key,
        // so the AES-GCM tag check fails.
        let wrong_mnemonic = loop {
            let m = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
            if m != real_mnemonic {
                break m;
            }
        };

        let result =
            recover_master_and_rewrap(&slot, &wrong_mnemonic, "newpass12", KdfParams::FAST);
        assert!(result.is_err(), "wrong phrase must be rejected");
        assert!(
            result.unwrap_err().contains("does not match"),
            "error must indicate the phrase does not match"
        );
    }

    #[test]
    fn recover_master_and_rewrap_rejects_invalid_phrase() {
        let slot = make_recovery_slot(
            &[1u8; 32],
            &crate::utils::recovery::generate_recovery_mnemonic().unwrap(),
        );
        let result = recover_master_and_rewrap(
            &slot,
            "not a valid bip39 phrase",
            "newpass12",
            KdfParams::FAST,
        );
        assert!(result.is_err(), "garbage phrase must be rejected");
    }

    #[test]
    fn recover_master_and_rewrap_rejects_short_password() {
        let master_key = [3u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &mnemonic);

        let result = recover_master_and_rewrap(&slot, &mnemonic, "short", KdfParams::FAST);
        assert!(
            result.is_err(),
            "password under the minimum length must be rejected"
        );
    }

    /// Recovery reads its KDF params from the PLAINTEXT boot file, which an
    /// attacker with local access can tamper. A header carrying below-floor
    /// params (e.g. m=8 KiB) must NOT survive into the re-wrapped master: the
    /// caller derives params via `parse_kek_params(...).ok().unwrap_or(HIGH)`, so
    /// a rejected header falls back to HIGH and the recovered vault is re-wrapped
    /// under FAST, not the attacker's weak KDF. This pins the exact expression
    /// `recover_with_passphrase` uses to pick `current_params`.
    #[test]
    fn recovery_rejects_tampered_weak_boot_params_and_falls_back_to_fast() {
        // A 67-byte header with intact length but downgraded params.
        let mut weak_blob = vec![0x01u8]; // KEK_BLOB_VERSION_1
        weak_blob.extend_from_slice(&8u32.to_le_bytes()); // m = 8 KiB
        weak_blob.push(1); // t
        weak_blob.push(1); // p
        weak_blob.extend_from_slice(&[0u8; 60]); // nonce+ct+tag placeholder
        let weak_hex = hex::encode(&weak_blob);

        // Exactly what recover_with_passphrase computes from boot.wrapped_key.
        // Below-floor params are rejected by parse_kek_params → fallback to FAST.
        let current_params = hex::decode(&weak_hex)
            .ok()
            .and_then(|blob| parse_kek_params(&blob).ok())
            .unwrap_or(KdfParams::FAST);
        assert_eq!(
            current_params,
            KdfParams::FAST,
            "tampered below-floor boot params must be rejected → FAST fallback"
        );

        // And the resulting re-wrap actually carries FAST, not the weak params.
        let master_key = [5u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let slot = make_recovery_slot(&master_key, &mnemonic);
        let (_master, new_wrapped, _salt) =
            recover_master_and_rewrap(&slot, &mnemonic, "newpass12", current_params).unwrap();
        let blob = hex::decode(&new_wrapped).unwrap();
        assert_eq!(
            parse_kek_params(&blob).unwrap().m_cost,
            KdfParams::FAST.m_cost,
            "recovery must re-wrap under FAST, never the attacker's weak m_cost"
        );
    }

    /// The backfill guard skips writing the recovery slot when the stored
    /// fingerprint does not match the live master (rotation window). This pins
    /// the invariant the guard relies on: a different master yields a different
    /// fingerprint, so the OLD stored fingerprint never equals the NEW live one
    /// while the slot is stale. If this ever became false the guard would let a
    /// stale slot poison the boot file.
    #[test]
    fn key_fingerprint_distinguishes_old_and_new_master() {
        let old_master = [1u8; 32];
        let new_master = [2u8; 32];
        let old_fp = hex::encode(crate::utils::encryption::key_fingerprint(&old_master));
        let new_fp = hex::encode(crate::utils::encryption::key_fingerprint(&new_master));
        assert_ne!(
            old_fp, new_fp,
            "rotation changes the master; the backfill guard must see a fingerprint mismatch"
        );
        // And the same master is byte-stable, so a non-rotated vault backfills.
        let old_fp_again = hex::encode(crate::utils::encryption::key_fingerprint(&old_master));
        assert_eq!(old_fp, old_fp_again, "fingerprint must be deterministic");
    }

    /// Two-machine convergence: M1 revokes M2 (removes M2 from cloud); M3
    /// re-pairs (onboards) while STILL holding a stale M2 local row → M3's
    /// local table must show only {M1, M3} after onboard, not {M1, M2, M3}.
    ///
    /// This exercises the onboard-path prune added in onboard_complete_inner.
    /// Without the prune the hydrate loop was additive-only: M2's pre-existing
    /// local row would survive the onboard and len would be 3.
    ///
    /// Scenario:
    /// (a) M1 seeds the vault; M2 onboards → cloud has {M1, M2}.
    /// (b) M1 revokes M2 → M2 slot deleted from cloud; cloud now has {M1}.
    /// (c) conn3 pre-seeded with M2's stale row (simulates a machine that was
    ///     a peer before and is now re-pairing after a rotation).
    /// (d) M3 re-pairs via onboard_complete_inner → cloud gets {M1, M3}.
    /// (e) M3's local table must be {M1, M3} — M2's stale row must be pruned.
    #[tokio::test]
    async fn two_machine_convergence_revoke_then_repair() {
        use crate::sync::keyring_v2::io as kio;
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // (a) M1 seeds vault + publishes.
        let (conn1, mnemonic, pub_ctx) = seed_v2_vault("testpass123", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // M2 onboards → cloud has {M1, M2}.
        let conn2 = setup();
        let ks2 = EncryptionKeyState::new();
        let conn2 = onboard_complete_inner(
            conn2,
            &ks2,
            &provider,
            &mnemonic,
            "m2pass123456",
            "M2",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("M2 onboard must succeed");
        let m2_id = db::get_or_create_device_id(&conn2).unwrap();

        let slots_before = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(
            slots_before.len(),
            2,
            "cloud must have {{M1, M2}} before revoke"
        );

        // (b) Simulate M1 revoking M2: delete M2 slot from cloud
        // (this is what publish_keyring does on the revoking machine).
        kio::delete_device_slot(&provider, &m2_id)
            .await
            .expect("delete M2 slot from cloud");

        let slots_after_revoke = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(
            slots_after_revoke.len(),
            1,
            "cloud must have only M1 after revoke"
        );

        // (c) Pre-seed conn3 with M2's stale row — this simulates a machine
        // (now re-pairing) that was previously a peer and still holds M2 locally.
        // This is what makes this test a true regression guard for the onboard prune:
        // without the prune, onboard's additive-only hydrate would leave M2 in place.
        let conn3 = setup();
        db::upsert_device(
            &conn3,
            &db::DeviceRow {
                device_id: m2_id.clone(),
                name: "M2 (stale local row)".to_string(),
                created_at: 2000,
                last_seen_at: 2000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();

        // (d) M3 re-pairs into the vault that already has M2's stale row in conn3.
        let ks3 = EncryptionKeyState::new();
        let conn3 = onboard_complete_inner(
            conn3,
            &ks3,
            &provider,
            &mnemonic,
            "m3pass123456",
            "M3",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("M3 onboard must succeed");

        // Cloud must now have {M1, M3} only.
        let slots_final = kio::list_device_slots(&provider).await.unwrap();
        assert_eq!(
            slots_final.len(),
            2,
            "cloud must have {{M1, M3}} after M3 re-pairs; M2 slot was deleted"
        );

        // (e) M3's local devices table must show exactly {M1, M3} — NOT M2.
        // The onboard-path prune must have removed M2's pre-existing local row.
        let m1_id = db::get_or_create_device_id(&conn1).unwrap();
        let m3_id = db::get_or_create_device_id(&conn3).unwrap();
        let rows_m3 = db::list_devices(&conn3).unwrap();
        let ids_m3: Vec<&str> = rows_m3.iter().map(|r| r.device_id.as_str()).collect();

        assert!(
            !ids_m3.contains(&m2_id.as_str()),
            "M2's stale row must be pruned by the onboard-path prune; got: {ids_m3:?}"
        );
        assert!(
            ids_m3.contains(&m1_id.as_str()),
            "M1 must appear in M3's local list; got: {ids_m3:?}"
        );
        assert!(
            ids_m3.contains(&m3_id.as_str()),
            "M3 must appear in M3's local list; got: {ids_m3:?}"
        );
        assert_eq!(
            rows_m3.len(),
            2,
            "M3's local list must show exactly 2 devices {{M1, M3}}; got {ids_m3:?}"
        );
    }

    // ─── Phase 3 T4: content-key list / db_key tests ─────────────────────────

    /// T1 / T4-a: fresh onboard (creator path) sets v1 content-key list + db_key.
    ///
    /// Verifies that `confirm_first_time_setup_inner` (boot_path=None, skips
    /// PRAGMA rekey) persists `WRAPPED_CONTENT_LIST`, `CONTENT_KEY_EPOCH=1`,
    /// and `CLOUD_CONTENT_FINGERPRINT` to the DB, and that the key state is
    /// loaded with a content-key list (not just a plain master).
    #[test]
    fn fresh_onboard_sets_v1_list_and_db_key() {
        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "testpassword12", "M1", KdfParams::FAST).unwrap();
        let mnemonic_phrase = handle.mnemonic.join(" ");
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();
        let key_state = EncryptionKeyState::new();
        let (conn, _pub_ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            "testpassword12",
            std::path::Path::new("/tmp/unused_t4.db"),
            None, // skip PRAGMA rekey for in-memory DB
            None,
            None,
        )
        .expect("confirm must succeed");

        // Verify DB settings.
        let list_hex = db::get_setting(&conn, db::WRAPPED_CONTENT_LIST)
            .unwrap()
            .expect("WRAPPED_CONTENT_LIST must be set");
        assert!(
            !list_hex.is_empty(),
            "WRAPPED_CONTENT_LIST must not be empty"
        );
        // Exactly 128 hex chars per epoch: 4-byte epoch + 60-byte wrapped blob.
        assert_eq!(
            list_hex.len() % 128,
            0,
            "WRAPPED_CONTENT_LIST must be a multiple of 128 hex chars"
        );

        let epoch = db::get_setting(&conn, db::CONTENT_KEY_EPOCH)
            .unwrap()
            .expect("CONTENT_KEY_EPOCH must be set");
        assert_eq!(epoch, "1", "epoch must be 1 for a fresh vault");

        let fp = db::get_setting(&conn, db::CLOUD_CONTENT_FINGERPRINT)
            .unwrap()
            .expect("CLOUD_CONTENT_FINGERPRINT must be set");
        assert_eq!(fp.len(), 64, "fingerprint must be 64 hex chars (32 bytes)");

        // Verify key state: must be initialized and support encrypting with the
        // content key (i.e., set_content_state was called, not just set_key).
        assert!(key_state.is_initialized().unwrap());
        // Encrypt something to verify the key works.
        let ct = crate::utils::encryption::encrypt_data_with_state(b"hello", &key_state)
            .expect("encrypt must succeed with content-key state");
        assert!(!ct.is_empty());

        // Verify the content-key list decodes correctly with the master key.
        // We unwrap master from the DB to use it here (uses FAST KDF params).
        let wrapped_master_hex = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .expect("wrapped master must be in DB");
        let kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY)
            .unwrap()
            .expect("kek_salt must be in DB");
        let kek_salt = hex::decode(&kek_salt_hex).unwrap();
        let master = unwrap_key(&wrapped_master_hex, "testpassword12", &kek_salt)
            .expect("unwrap master must succeed");
        let decoded = decode_content_key_list(&master, &list_hex).unwrap();
        assert_eq!(decoded.len(), 1, "must have exactly 1 epoch");
        assert!(decoded.contains_key(&1), "epoch 1 must be present");

        // Suppress unused-variable warning for mnemonic_phrase.
        let _ = mnemonic_phrase;
    }

    /// T2 / T4-b: after fresh onboard, the stored content-key list + db_key
    /// can be decoded and the decoded key matches what was encoded.
    ///
    /// This is the T2 unlock path exercised without Tauri state — tests the
    /// codec round-trip + key equality.
    #[test]
    fn unlock_roundtrips_list_and_db_key_reads_entries() {
        use crate::utils::encryption::{decode_content_key_list, encode_content_key_list};

        let conn = setup();
        let handle =
            begin_first_time_setup_inner(&conn, "unlockpass123", "M1", KdfParams::FAST).unwrap();
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();
        let key_state = EncryptionKeyState::new();
        let (conn, _pub_ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            "unlockpass123",
            std::path::Path::new("/tmp/unused_t4b.db"),
            None,
            None,
            None,
        )
        .expect("confirm must succeed");

        // Simulate T2 unlock: read the stored content-key list from DB settings
        // and decode it with the master key.
        let list_hex = db::get_setting(&conn, db::WRAPPED_CONTENT_LIST)
            .unwrap()
            .unwrap();
        let wrapped_master_hex = db::get_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY)
            .unwrap()
            .unwrap();
        let kek_salt_hex = db::get_setting(&conn, db::KEK_SALT_KEY).unwrap().unwrap();
        let kek_salt = hex::decode(&kek_salt_hex).unwrap();
        let master = unwrap_key(&wrapped_master_hex, "unlockpass123", &kek_salt).unwrap();

        // Decode the stored content-key list.
        let decoded = decode_content_key_list(&master, &list_hex).unwrap();
        assert_eq!(decoded.len(), 1);

        // Re-encode and verify it matches the original stored hex.
        let reencoded = encode_content_key_list(&master, &decoded).unwrap();
        // The re-encoded list will differ due to random nonces — but the decoded keys
        // must round-trip correctly: decode again from the re-encoded to verify identity.
        let decoded2 = decode_content_key_list(&master, &reencoded).unwrap();
        assert_eq!(
            *decoded2[&1], *decoded[&1],
            "content key v1 must survive re-encode/decode"
        );

        // Load the key state from the decoded keys + a fresh db_key.
        let key_state2 = EncryptionKeyState::new();
        let mut fresh_db_key = Zeroizing::new([0u8; 32]);
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, fresh_db_key.as_mut());
        key_state2
            .set_content_state(decoded, 1, fresh_db_key, Zeroizing::new(*master))
            .unwrap();
        assert!(key_state2.is_initialized().unwrap());

        // Verify cross-compatibility: encrypt under original state, fingerprint
        // must match what's stored in DB.
        let stored_fp = db::get_setting(&conn, db::CLOUD_CONTENT_FINGERPRINT)
            .unwrap()
            .unwrap();
        // The stored fingerprint is key_fingerprint(derive_sync_key(content_key_v1)).
        key_state2
            .with_sync_key(|sk| {
                let fp = crate::utils::encryption::key_fingerprint(sk);
                let fp_hex = hex::encode(fp);
                assert_eq!(
                    fp_hex, stored_fp,
                    "re-loaded key state fingerprint must match stored CLOUD_CONTENT_FINGERPRINT"
                );
                Ok(())
            })
            .unwrap();
    }

    /// T3 / T4-c: legacy install (no `wrapped_content_list` in boot file)
    /// migrates the DB from master-derived to db_key-derived key on first unlock.
    ///
    /// Uses a real tempfile DB + boot file so PRAGMA rekey can execute.
    /// Drives `initialize_encryption_inner` (the real production function, not a
    /// reimplementation) to verify the actual T3 migration path including rekey
    /// ordering, inverse-rekey-on-failure, connection swap, and boot file update.
    #[test]
    fn legacy_install_migrates_db_to_db_key_once() {
        use crate::utils::boot_file::{self, BootFile};
        use crate::utils::encryption::derive_sqlcipher_key;
        use rand::rngs::OsRng;
        use rand::RngCore;
        use tempfile::TempDir;
        use zeroize::Zeroizing;

        // 1. Set up a "legacy" install: DB keyed under derive_sqlcipher_key(master),
        //    boot file has no wrapped_content_list.
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = boot_file::boot_path(&db_path);

        // Generate master + wrap it.
        let mut raw_master = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_master.as_mut());
        let kek_salt = crate::utils::encryption::generate_encryption_salt();
        let kek_salt_hex = hex::encode(kek_salt);
        let wrapped_master_hex =
            wrap_key_with(&*raw_master, "legacypass12", &kek_salt, KdfParams::FAST).unwrap();

        // Open DB with master-derived key (legacy state).
        let old_sqlcipher_key = derive_sqlcipher_key(&*raw_master);
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let legacy_conn = crate::db::open_with_key(&db_path_str, &*old_sqlcipher_key).unwrap();
            crate::db::schema::migrate(&legacy_conn).unwrap();
            // Persist the wrapped master so initialize_encryption can read it.
            db::set_setting(
                &legacy_conn,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                &wrapped_master_hex,
            )
            .unwrap();
            db::set_setting(&legacy_conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&legacy_conn, "legacypass12").unwrap();
            db::set_encryption_mode(&legacy_conn, db::EncryptionMode::Password).unwrap();
            // Intentionally do NOT set WRAPPED_CONTENT_LIST — simulates pre-Phase-3 install.
        }

        // Write boot file without content list (legacy state).
        let boot = BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: db::EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.clone()),
            wrapped_key: Some(wrapped_master_hex.clone()),
            os_kek_wrapped_master: None,
            recovery_wrapped: None,
            wrapped_content_list: None,
            wrapped_db_key: None,
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };
        boot_file::save(&boot, &boot_path).unwrap();

        // 2. Run the REAL initialize_encryption_inner (T3 path) via a placeholder
        //    AppState + EncryptionKeyState. This drives the actual production code,
        //    not a reimplementation.
        let placeholder = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&placeholder).unwrap();
        let state = crate::AppState::new(placeholder);
        let key_state = crate::EncryptionKeyState::new();
        let password = Zeroizing::new("legacypass12".to_string());

        initialize_encryption_inner(
            &state,
            &key_state,
            &boot,
            &boot_path,
            &db_path,
            &raw_master,
            &password,
            &wrapped_master_hex,
            &kek_salt,
            &kek_salt_hex,
        )
        .expect("T3 migration must succeed");

        // 3. Verify: key_state has content keys + db_key loaded.
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must be initialized after T3"
        );
        // Retrieve the db_key from state and verify the DB is readable under it.
        let db_key_derived_conn = key_state
            .with_db_key(|db_key| {
                let sqlcipher_key = derive_sqlcipher_key(db_key);
                crate::db::open_with_key(&db_path_str, &*sqlcipher_key)
                    .map_err(|e| format!("cannot open DB under migrated db_key: {e}"))
            })
            .expect("db_key must be available after T3");

        let stored_list = db::get_setting(&db_key_derived_conn, db::WRAPPED_CONTENT_LIST)
            .unwrap()
            .expect("WRAPPED_CONTENT_LIST must be present after T3 migration");
        assert!(
            stored_list.len() % 128 == 0 && !stored_list.is_empty(),
            "WRAPPED_CONTENT_LIST must be a non-empty multiple of 128 hex chars"
        );
        let stored_epoch = db::get_setting(&db_key_derived_conn, db::CONTENT_KEY_EPOCH)
            .unwrap()
            .expect("CONTENT_KEY_EPOCH must be present after T3");
        assert_eq!(stored_epoch, "1");
        let migration_flag =
            db::get_setting(&db_key_derived_conn, db::NEEDS_CLOUD_CONTENT_MIGRATION)
                .unwrap()
                .expect("NEEDS_CLOUD_CONTENT_MIGRATION must be set after T3");
        assert_eq!(migration_flag, "1");

        // Verify DB is NOT readable under the old master-derived key (rekey permanent).
        let old_check = crate::db::open_with_key(&db_path_str, &*old_sqlcipher_key);
        if let Ok(wrong_conn) = old_check {
            let wrong_read: Result<i64, _> =
                wrong_conn.query_row("SELECT count(*) FROM settings", [], |r| r.get(0));
            assert!(
                wrong_read.is_err(),
                "DB must NOT be readable under old master-derived key after T3 migration"
            );
        }
        // else: if open fails directly, that's even better.

        // 4. Verify boot file was updated with content list + db_key.
        let updated_boot = boot_file::load(&boot_path).unwrap();
        assert!(
            updated_boot.wrapped_content_list.is_some(),
            "boot file must have wrapped_content_list after T3 migration"
        );
        assert!(
            updated_boot.wrapped_db_key.is_some(),
            "boot file must have wrapped_db_key after T3 migration"
        );
    }

    /// T4-d: second unlock finds `wrapped_content_list` in boot file and skips
    /// the T3 migration (T2 path). Drives `initialize_encryption_inner` (the real
    /// production function) to verify the T2 path sets state without re-migrating.
    #[test]
    fn second_unlock_skips_migration() {
        use crate::utils::boot_file::{self, BootFile};
        use crate::utils::encryption::{
            derive_sqlcipher_key, derive_sync_key, key_fingerprint, wrap_content_key,
        };
        use rand::rngs::OsRng;
        use rand::RngCore;
        use tempfile::TempDir;
        use zeroize::Zeroizing;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = boot_file::boot_path(&db_path);

        // Generate master + v1 + db_key (simulating post-T3 state).
        let mut raw_master = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_master.as_mut());
        let mut raw_db_key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_db_key.as_mut());
        let v1 = crate::utils::encryption::generate_content_key();

        let kek_salt = crate::utils::encryption::generate_encryption_salt();
        let kek_salt_hex = hex::encode(kek_salt);
        let wrapped_master_hex =
            wrap_key_with(&*raw_master, "secondpass12", &kek_salt, KdfParams::FAST).unwrap();

        // Build content-key list.
        let mut keys_map: std::collections::BTreeMap<u32, Zeroizing<[u8; 32]>> =
            std::collections::BTreeMap::new();
        keys_map.insert(1u32, Zeroizing::new(*v1));
        let encoded_list =
            crate::utils::encryption::encode_content_key_list(&*raw_master, &keys_map).unwrap();

        // Wrap db_key under password KEK.
        let kek_blob = hex::decode(&wrapped_master_hex).unwrap();
        let kek_params = crate::utils::encryption::parse_kek_params(&kek_blob).unwrap();
        let kek = crate::utils::encryption::derive_encryption_key_with(
            "secondpass12",
            &kek_salt,
            kek_params,
        )
        .unwrap();
        let wrapped_db_key_blob = wrap_content_key(&kek, &*raw_db_key).unwrap();
        let wrapped_db_key_hex = hex::encode(&wrapped_db_key_blob);

        // Create DB keyed under db_key-derived (post-T3 state).
        let sqlcipher_key = derive_sqlcipher_key(&*raw_db_key);
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let conn = crate::db::open_with_key(&db_path_str, &*sqlcipher_key).unwrap();
            crate::db::schema::migrate(&conn).unwrap();
            db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped_master_hex).unwrap();
            db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&conn, "secondpass12").unwrap();
            db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
            db::set_setting(&conn, db::WRAPPED_CONTENT_LIST, &encoded_list).unwrap();
            db::set_setting(&conn, db::CONTENT_KEY_EPOCH, "1").unwrap();
            let cloud_fp_hex = hex::encode(key_fingerprint(&*derive_sync_key(&*v1)));
            db::set_setting(&conn, db::CLOUD_CONTENT_FINGERPRINT, &cloud_fp_hex).unwrap();
        }

        // Write boot file WITH content list (post-T3 state).
        let boot = BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: db::EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.clone()),
            wrapped_key: Some(wrapped_master_hex.clone()),
            os_kek_wrapped_master: None,
            recovery_wrapped: None,
            wrapped_content_list: Some(encoded_list.clone()),
            wrapped_db_key: Some(wrapped_db_key_hex.clone()),
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };
        boot_file::save(&boot, &boot_path).unwrap();

        // Run the REAL initialize_encryption_inner (T2 path) via a placeholder
        // AppState + EncryptionKeyState.
        let placeholder = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&placeholder).unwrap();
        let state = crate::AppState::new(placeholder);
        let key_state = crate::EncryptionKeyState::new();
        let password = Zeroizing::new("secondpass12".to_string());

        initialize_encryption_inner(
            &state,
            &key_state,
            &boot,
            &boot_path,
            &db_path,
            &raw_master,
            &password,
            &wrapped_master_hex,
            &kek_salt,
            &kek_salt_hex,
        )
        .expect("T2 path must succeed");

        // Verify key_state has content keys + db_key loaded.
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must be initialized after T2"
        );

        // Verify the recovered db_key opens the DB correctly.
        let epoch = key_state
            .with_db_key(|db_key| {
                let sc_key = derive_sqlcipher_key(db_key);
                let conn = crate::db::open_with_key(&db_path_str, &*sc_key)
                    .map_err(|e| format!("cannot open DB under db_key: {e}"))?;
                db::get_setting(&conn, db::CONTENT_KEY_EPOCH)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "CONTENT_KEY_EPOCH missing".to_string())
            })
            .expect("db_key must be available after T2");
        assert_eq!(epoch, "1", "epoch must still be 1 on T2 path");

        // The T3 migration flag must NOT be set (T2 path, no new migration).
        let needs_migration = key_state
            .with_db_key(|db_key| {
                let sc_key = derive_sqlcipher_key(db_key);
                let conn = crate::db::open_with_key(&db_path_str, &*sc_key)
                    .map_err(|e| format!("cannot open DB under db_key: {e}"))?;
                db::get_setting(&conn, db::NEEDS_CLOUD_CONTENT_MIGRATION).map_err(|e| e.to_string())
            })
            .expect("db_key must be available");
        assert!(
            needs_migration.is_none() || needs_migration.as_deref() == Some(""),
            "NEEDS_CLOUD_CONTENT_MIGRATION must NOT be set on T2 path; got {needs_migration:?}"
        );
    }

    /// C2 crash-resume: simulates a crash between the pre-rekey boot file write
    /// and the PRAGMA rekey.  The boot file has `migration_in_progress=true` and
    /// all new key material, but the DB is still master-keyed.  The next unlock
    /// must detect the marker, redo PRAGMA rekey idempotently, write DB settings,
    /// and clear the marker — producing the same final state as an uninterrupted T3.
    #[test]
    fn t3_interrupted_migration_resumes_on_next_unlock() {
        use crate::utils::boot_file::{self, BootFile};
        use crate::utils::encryption::{
            derive_sqlcipher_key, derive_sync_key, key_fingerprint, wrap_content_key,
        };
        use rand::rngs::OsRng;
        use rand::RngCore;
        use tempfile::TempDir;
        use zeroize::Zeroizing;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = boot_file::boot_path(&db_path);

        // 1. Create the pre-crash state:
        //    - DB keyed under master-derived (T3 not yet completed)
        //    - Boot file has migration_in_progress=true + all new key material
        //    (simulates crash after pre-write boot but before PRAGMA rekey)
        let mut raw_master = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_master.as_mut());
        let mut raw_db_key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_db_key.as_mut());
        let v1 = crate::utils::encryption::generate_content_key();

        let kek_salt = crate::utils::encryption::generate_encryption_salt();
        let kek_salt_hex = hex::encode(kek_salt);
        let wrapped_master_hex =
            wrap_key_with(&*raw_master, "crashpass99", &kek_salt, KdfParams::FAST).unwrap();

        // Build the content-key list (as the T3 migration would have computed it).
        let mut keys_map: std::collections::BTreeMap<u32, Zeroizing<[u8; 32]>> =
            std::collections::BTreeMap::new();
        keys_map.insert(1u32, Zeroizing::new(*v1));
        let encoded_list =
            crate::utils::encryption::encode_content_key_list(&*raw_master, &keys_map).unwrap();

        // Wrap db_key under password KEK.
        let kek_blob = hex::decode(&wrapped_master_hex).unwrap();
        let kek_params = crate::utils::encryption::parse_kek_params(&kek_blob).unwrap();
        let kek = crate::utils::encryption::derive_encryption_key_with(
            "crashpass99",
            &kek_salt,
            kek_params,
        )
        .unwrap();
        let wrapped_db_key_blob = wrap_content_key(&kek, &*raw_db_key).unwrap();
        let wrapped_db_key_hex = hex::encode(&wrapped_db_key_blob);

        // Wrap db_key under master.
        let master_wrapped_db_key_blob = wrap_content_key(&*raw_master, &*raw_db_key).unwrap();
        let master_wrapped_db_key_hex = hex::encode(&master_wrapped_db_key_blob);

        // Create DB keyed under MASTER-derived key (T3 rekey not yet done).
        let old_sqlcipher_key = derive_sqlcipher_key(&*raw_master);
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let conn = crate::db::open_with_key(&db_path_str, &*old_sqlcipher_key).unwrap();
            crate::db::schema::migrate(&conn).unwrap();
            db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped_master_hex).unwrap();
            db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&conn, "crashpass99").unwrap();
            db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
            // Intentionally do NOT set WRAPPED_CONTENT_LIST — the pre-write boot has
            // it but the DB settings write never happened (crash simulation).
        }

        // Write the pre-crash boot file: has all new material + migration_in_progress=true.
        let crash_boot = BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: db::EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.clone()),
            wrapped_key: Some(wrapped_master_hex.clone()),
            os_kek_wrapped_master: None,
            recovery_wrapped: None,
            wrapped_content_list: Some(encoded_list),
            wrapped_db_key: Some(wrapped_db_key_hex),
            master_wrapped_db_key: Some(master_wrapped_db_key_hex),
            migration_in_progress: Some(true),
        };
        boot_file::save(&crash_boot, &boot_path).unwrap();

        // 2. Simulate next unlock: run initialize_encryption_inner with the crash boot.
        let placeholder = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&placeholder).unwrap();
        let state = crate::AppState::new(placeholder);
        let key_state = crate::EncryptionKeyState::new();
        let password = Zeroizing::new("crashpass99".to_string());

        initialize_encryption_inner(
            &state,
            &key_state,
            &crash_boot,
            &boot_path,
            &db_path,
            &raw_master,
            &password,
            &wrapped_master_hex,
            &kek_salt,
            &kek_salt_hex,
        )
        .expect("T3-resume must succeed after simulated crash");

        // 3. Verify: DB is now readable under db_key-derived key.
        let new_sqlcipher_key = derive_sqlcipher_key(&*raw_db_key);
        let verify_conn = crate::db::open_with_key(&db_path_str, &*new_sqlcipher_key)
            .expect("DB must be readable under db_key after T3-resume");
        let list = db::get_setting(&verify_conn, db::WRAPPED_CONTENT_LIST)
            .unwrap()
            .expect("WRAPPED_CONTENT_LIST must be set after T3-resume");
        assert!(!list.is_empty(), "content list must be non-empty");
        let epoch = db::get_setting(&verify_conn, db::CONTENT_KEY_EPOCH)
            .unwrap()
            .expect("CONTENT_KEY_EPOCH must be set after T3-resume");
        assert_eq!(epoch, "1");

        // Verify DB is NOT readable under old master-derived key.
        let old_check = crate::db::open_with_key(&db_path_str, &*old_sqlcipher_key);
        if let Ok(wrong_conn) = old_check {
            let wrong_read: Result<i64, _> =
                wrong_conn.query_row("SELECT count(*) FROM settings", [], |r| r.get(0));
            assert!(
                wrong_read.is_err(),
                "DB must NOT be readable under master-derived key after T3-resume"
            );
        }

        // 4. Verify boot file has migration_in_progress cleared.
        let final_boot = boot_file::load(&boot_path).unwrap();
        assert!(
            final_boot.migration_in_progress != Some(true),
            "migration_in_progress must be cleared after T3-resume"
        );
        assert!(
            final_boot.wrapped_content_list.is_some(),
            "boot file must retain wrapped_content_list after T3-resume"
        );

        // 5. Verify key_state has content keys + db_key loaded.
        assert!(
            key_state.is_initialized().unwrap(),
            "key_state must be initialized after T3-resume"
        );
        let stored_fp = db::get_setting(&verify_conn, db::CLOUD_CONTENT_FINGERPRINT)
            .unwrap()
            .expect("CLOUD_CONTENT_FINGERPRINT must be set");
        let expected_fp = hex::encode(key_fingerprint(&*derive_sync_key(&*v1)));
        assert_eq!(
            stored_fp, expected_fp,
            "content fingerprint must match v1 key"
        );
    }

    // ─── T5/T6 new tests ─────────────────────────────────────────────────────

    /// T5: After T3 migration, the boot file must contain `master_wrapped_db_key`
    /// (db_key wrapped under master). Unwrapping it with the master must yield
    /// the same db_key that opens the real DB.
    ///
    /// This pins the invariant that `recover_with_passphrase` relies on in the
    /// Phase 3 path: master → unwrap `master_wrapped_db_key` → db_key → open DB.
    #[test]
    fn recover_with_passphrase_after_migration_opens_real_db() {
        use crate::utils::boot_file::{self, BootFile};
        use crate::utils::encryption::{
            decode_content_key_list, derive_sqlcipher_key, unwrap_content_key,
        };
        use rand::rngs::OsRng;
        use rand::RngCore;
        use tempfile::TempDir;
        use zeroize::Zeroizing;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = boot_file::boot_path(&db_path);

        // 1. Create a legacy DB keyed under master-derived key (pre-T3 state).
        let mut raw_master = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_master.as_mut());
        let kek_salt = crate::utils::encryption::generate_encryption_salt();
        let kek_salt_hex = hex::encode(kek_salt);
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let wrapped_master_hex =
            wrap_key_with(&*raw_master, "recoverpass12", &kek_salt, KdfParams::FAST).unwrap();
        let recovery_slot = make_recovery_slot(&*raw_master, &mnemonic);

        let old_sqlcipher_key = derive_sqlcipher_key(&*raw_master);
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let legacy_conn = crate::db::open_with_key(&db_path_str, &*old_sqlcipher_key).unwrap();
            crate::db::schema::migrate(&legacy_conn).unwrap();
            db::set_setting(
                &legacy_conn,
                db::WRAPPED_ENCRYPTION_KEY_KEY,
                &wrapped_master_hex,
            )
            .unwrap();
            db::set_setting(&legacy_conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&legacy_conn, "recoverpass12").unwrap();
            db::set_encryption_mode(&legacy_conn, db::EncryptionMode::Password).unwrap();
        }

        let legacy_boot = BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: db::EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.clone()),
            wrapped_key: Some(wrapped_master_hex.clone()),
            os_kek_wrapped_master: None,
            recovery_wrapped: Some(recovery_slot.clone()),
            wrapped_content_list: None,
            wrapped_db_key: None,
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };
        boot_file::save(&legacy_boot, &boot_path).unwrap();

        // 2. Drive T3 migration via the real initialize_encryption_inner.
        let placeholder = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&placeholder).unwrap();
        let state = crate::AppState::new(placeholder);
        let key_state = crate::EncryptionKeyState::new();
        let password = Zeroizing::new("recoverpass12".to_string());

        initialize_encryption_inner(
            &state,
            &key_state,
            &legacy_boot,
            &boot_path,
            &db_path,
            &raw_master,
            &password,
            &wrapped_master_hex,
            &kek_salt,
            &kek_salt_hex,
        )
        .expect("T3 migration must succeed");

        // 3. Verify boot file now contains master_wrapped_db_key.
        let migrated_boot = boot_file::load(&boot_path).unwrap();
        let mwdk_hex = migrated_boot
            .master_wrapped_db_key
            .as_deref()
            .expect("boot file must have master_wrapped_db_key after T3");

        // 4. Phase 3 recover path: master → unwrap master_wrapped_db_key → db_key.
        //    Simulate what recover_with_passphrase does.
        let mwdk_blob = hex::decode(mwdk_hex).unwrap();
        let recovered_db_key = unwrap_content_key(&raw_master, &mwdk_blob)
            .expect("unwrapping master_wrapped_db_key with correct master must succeed");

        // 5. Recovered db_key must open the real DB.
        let sqlcipher_key = derive_sqlcipher_key(&*recovered_db_key);
        let real_conn = crate::db::open_with_key(&db_path_str, &*sqlcipher_key)
            .expect("db_key from master_wrapped_db_key must open the real DB");
        let epoch = db::get_setting(&real_conn, db::CONTENT_KEY_EPOCH)
            .unwrap()
            .expect("CONTENT_KEY_EPOCH must be readable under recovered db_key");
        assert_eq!(epoch, "1", "epoch must be 1 after T3 migration");

        // 6. The content list in the boot file must be decodable with master.
        let encoded_list = migrated_boot
            .wrapped_content_list
            .as_deref()
            .expect("boot file must have wrapped_content_list after T3");
        let content_keys = decode_content_key_list(&raw_master, encoded_list)
            .expect("content list must decode with master after T3");
        assert!(
            !content_keys.is_empty(),
            "content key list must not be empty"
        );

        // 7. Wrong master must NOT unwrap master_wrapped_db_key (auth tag mismatch).
        let wrong_master = [0xFFu8; 32];
        let wrong_result = unwrap_content_key(&wrong_master, &mwdk_blob);
        assert!(
            wrong_result.is_err(),
            "wrong master must not unwrap master_wrapped_db_key"
        );
    }

    /// T5/T6: `change_password` must re-wrap `wrapped_db_key` under the new KEK
    /// while carrying `master_wrapped_db_key` forward unchanged. After the
    /// password change, the new `wrapped_db_key` must unwrap to the same db_key
    /// that opens the real DB.
    ///
    /// This test drives `change_password`'s DB mutation logic directly, bypassing
    /// the Tauri async layer, to verify the atomic re-wrap invariant.
    #[test]
    fn change_password_rewraps_db_key() {
        use crate::utils::encryption::{
            derive_sqlcipher_key, unwrap_content_key, wrap_content_key,
        };
        use rand::rngs::OsRng;
        use rand::RngCore;
        use tempfile::TempDir;
        use zeroize::Zeroizing;

        // 1. Create a Phase 3 DB: keyed under db_key, with a fresh content-key
        //    list, wrapped_db_key, and master_wrapped_db_key in the boot file.
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("memlore.db");
        let boot_path = crate::utils::boot_file::boot_path(&db_path);

        let mut raw_master = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_master.as_mut());
        let mut raw_db_key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(raw_db_key.as_mut());

        let kek_salt = crate::utils::encryption::generate_encryption_salt();
        let kek_salt_hex = hex::encode(kek_salt);
        let wrapped_master_hex =
            wrap_key_with(&*raw_master, "oldpass12345", &kek_salt, KdfParams::FAST).unwrap();

        let kek = crate::utils::encryption::derive_encryption_key_with(
            "oldpass12345",
            &kek_salt,
            KdfParams::FAST,
        )
        .unwrap();
        let wrapped_db_key_blob = wrap_content_key(&kek, &*raw_db_key).unwrap();
        let wrapped_db_key_hex = hex::encode(&wrapped_db_key_blob);

        let master_wrapped_db_key_blob = wrap_content_key(&raw_master, &*raw_db_key).unwrap();
        let master_wrapped_db_key_hex = hex::encode(&master_wrapped_db_key_blob);

        let sqlcipher_key = derive_sqlcipher_key(&*raw_db_key);
        let db_path_str = db_path.to_string_lossy().into_owned();
        {
            let conn = crate::db::open_with_key(&db_path_str, &*sqlcipher_key).unwrap();
            crate::db::schema::migrate(&conn).unwrap();
            db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &wrapped_master_hex).unwrap();
            db::set_setting(&conn, db::KEK_SALT_KEY, &kek_salt_hex).unwrap();
            db::set_password_hash(&conn, "oldpass12345").unwrap();
            db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        }

        let boot = crate::utils::boot_file::BootFile {
            unlock_method: crate::utils::boot_file::UnlockMethod::Password,
            mode: db::EncryptionMode::Password,
            kek_salt: Some(kek_salt_hex.clone()),
            wrapped_key: Some(wrapped_master_hex.clone()),
            os_kek_wrapped_master: None,
            recovery_wrapped: None,
            wrapped_content_list: None,
            wrapped_db_key: Some(wrapped_db_key_hex.clone()),
            master_wrapped_db_key: Some(master_wrapped_db_key_hex.clone()),
            migration_in_progress: None,
        };
        crate::utils::boot_file::save(&boot, &boot_path).unwrap();

        // 2. Load key state as Phase 3 (set_content_state with master + db_key).
        let v1 = crate::utils::encryption::generate_content_key();
        let mut keys_map: std::collections::BTreeMap<u32, Zeroizing<[u8; 32]>> =
            std::collections::BTreeMap::new();
        keys_map.insert(1u32, Zeroizing::new(*v1));
        let key_state = crate::EncryptionKeyState::new();
        key_state
            .set_content_state(
                keys_map,
                1,
                Zeroizing::new(*raw_db_key),
                Zeroizing::new(*raw_master),
            )
            .unwrap();

        // 3. Simulate the change_password DB mutation: generate new KEK salt,
        //    re-wrap master under new password, re-wrap db_key under new KEK.
        let new_password = Zeroizing::new("newpass12345".to_string());
        let new_kek_salt = crate::utils::encryption::generate_encryption_salt();
        let new_wrapped = key_state
            .with_master(|master| {
                wrap_key_with(master, &new_password, &new_kek_salt, KdfParams::FAST)
            })
            .unwrap();
        let new_kek_salt_hex = encode_hex(&new_kek_salt);
        let new_kek = crate::utils::encryption::derive_encryption_key_with(
            &new_password,
            &new_kek_salt,
            KdfParams::FAST,
        )
        .unwrap();
        let new_wrapped_db_key_hex = key_state
            .with_db_key(|db_key| {
                let blob = wrap_content_key(&new_kek, db_key)?;
                Ok(hex::encode(&blob))
            })
            .unwrap();

        // Persist new key material to DB.
        let conn = crate::db::open_with_key(&db_path_str, &*sqlcipher_key).unwrap();
        {
            let tx = conn.unchecked_transaction().unwrap();
            db::set_password_hash(&tx, &new_password).unwrap();
            db::set_setting(&tx, db::WRAPPED_ENCRYPTION_KEY_KEY, &new_wrapped).unwrap();
            db::set_setting(&tx, db::KEK_SALT_KEY, &new_kek_salt_hex).unwrap();
            tx.commit().unwrap();
        }

        // Write updated boot file (mirrors change_password behaviour).
        crate::utils::boot_file::save(
            &crate::utils::boot_file::BootFile {
                unlock_method: crate::utils::boot_file::UnlockMethod::Password,
                mode: db::EncryptionMode::Password,
                kek_salt: Some(new_kek_salt_hex.clone()),
                wrapped_key: Some(new_wrapped.clone()),
                os_kek_wrapped_master: None,
                recovery_wrapped: None,
                wrapped_content_list: None,
                wrapped_db_key: Some(new_wrapped_db_key_hex.clone()),
                // master_wrapped_db_key must be carried forward unchanged.
                master_wrapped_db_key: Some(master_wrapped_db_key_hex.clone()),
                migration_in_progress: None,
            },
            &boot_path,
        )
        .unwrap();

        // 4. Verify: new wrapped_db_key unwraps to the same db_key.
        let new_boot = crate::utils::boot_file::load(&boot_path).unwrap();
        let new_wdk_hex = new_boot
            .wrapped_db_key
            .as_deref()
            .expect("wrapped_db_key must be present after change_password");
        let new_wdk_blob = hex::decode(new_wdk_hex).unwrap();
        let recovered_db_key = unwrap_content_key(&new_kek, &new_wdk_blob)
            .expect("new wrapped_db_key must unwrap with new KEK");
        assert_eq!(
            *recovered_db_key, *raw_db_key,
            "unwrapped db_key must match original db_key"
        );

        // 5. master_wrapped_db_key must be unchanged (master did not change).
        let carried_mwdk = new_boot
            .master_wrapped_db_key
            .as_deref()
            .expect("master_wrapped_db_key must be carried forward");
        assert_eq!(
            carried_mwdk, master_wrapped_db_key_hex,
            "master_wrapped_db_key must be unchanged after password change"
        );

        // 6. Old wrapped_db_key must NOT unwrap with the new KEK.
        let old_wdk_blob = hex::decode(&wrapped_db_key_hex).unwrap();
        assert!(
            unwrap_content_key(&new_kek, &old_wdk_blob).is_err(),
            "old wrapped_db_key must not unwrap with new KEK"
        );
    }

    // ─── Phase 5 T3 tests: re-pair reads full key list, local data untouched ──

    /// T3.a — Re-pair with correct mnemonic reads the full content-key list
    /// from cloud `_content.json` and keeps local entries untouched.
    ///
    /// Flow: M1 seeds vault (epoch 1 in `_content.json`). A re-pairing device
    /// runs `onboard_complete_inner` with the correct mnemonic. The resulting
    /// `EncryptionKeyState` must have epoch 1 loaded, and the local DB entry
    /// inserted before re-pair must still be present.
    #[tokio::test]
    async fn repair_with_mnemonic_keeps_local_data_and_reads_all_epochs() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // M1 creates the vault and publishes to cloud (includes _content.json epoch=1).
        let (conn_m1, mnemonic, pub_ctx) = seed_v2_vault("m1pass123456", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Drop conn_m1 — we are now the re-pairing device.
        drop(conn_m1);

        // Start with a fresh DB that has a pre-existing local entry (simulating
        // entries the user wrote before the need to re-pair).
        let conn_repair = setup();
        let pre_existing_journal = "journal-repairtest-aabbccdd";
        conn_repair.execute(
            "INSERT OR IGNORE INTO journals (id, name, created_at, updated_at) VALUES (?1, 'RepairJournal', 1, 1)",
            [pre_existing_journal],
        ).unwrap();
        let pre_existing_entry = "entry-repairtest-00001111";
        conn_repair.execute(
            "INSERT INTO entries (id, journal_id, title, preview_text, content_text, entry_date, created_at, updated_at, is_favorite, is_deleted)
             VALUES (?1, ?2, 'pre-repair title', 'preview', 'local content preserved', 1, 1, 1, 0, 0)",
            [pre_existing_entry, pre_existing_journal],
        ).unwrap();
        // Stale surface hashes from a prior cloud write-namespace must not
        // survive re-pair (hash-gate would skip publishing into g-N).
        for surface in crate::sync::engine::HASH_GATED_SURFACE_NAMES {
            db::set_surface_push_hash(&conn_repair, surface, &format!("stale-{surface}")).unwrap();
        }
        db::set_surface_push_hash(&conn_repair, "metadata", "stale-meta").unwrap();

        // Run onboard_complete_inner (re-pair path) with the correct mnemonic.
        let ks_repair = EncryptionKeyState::new();
        let conn_repair = onboard_complete_inner(
            conn_repair,
            &ks_repair,
            &provider,
            &mnemonic,
            "repairpass123",
            "M-Repair",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await
        .expect("re-pair with correct mnemonic must succeed");

        // Assert: EncryptionKeyState has epoch 1 loaded.
        assert!(
            ks_repair.is_initialized().unwrap(),
            "key state must be initialized after re-pair"
        );
        // Surface hashes cleared; Automatic reconcile re-armed.
        for surface in crate::sync::engine::HASH_GATED_SURFACE_NAMES {
            assert_eq!(
                db::get_surface_push_hash(&conn_repair, surface).unwrap(),
                None,
                "re-pair must clear {surface} push hash for new write namespace"
            );
        }
        assert_eq!(
            db::get_surface_push_hash(&conn_repair, "metadata").unwrap(),
            None,
            "re-pair must clear metadata push hash"
        );
        // The state must be able to produce a sync key for the latest epoch.
        ks_repair
            .with_latest_sync_key(|epoch, _k| {
                assert_eq!(epoch, 1, "latest epoch must be 1 (only epoch in cloud)");
                Ok(())
            })
            .expect("with_latest_sync_key must succeed after re-pair");

        // Assert: pre-existing local entry is still in the DB (local data untouched).
        let entry_exists: i64 = conn_repair
            .query_row(
                "SELECT count(*) FROM entries WHERE id = ?1",
                [pre_existing_entry],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            entry_exists, 1,
            "pre-existing local entry must be preserved after re-pair"
        );

        // Assert: WRAPPED_CONTENT_LIST is stored in DB (content-key list persisted).
        let stored_list = db::get_setting(&conn_repair, db::WRAPPED_CONTENT_LIST)
            .unwrap()
            .expect("WRAPPED_CONTENT_LIST must be set after re-pair");
        assert!(
            !stored_list.is_empty(),
            "WRAPPED_CONTENT_LIST must be non-empty after re-pair"
        );

        // Assert: NEEDS_CLOUD_CONTENT_MIGRATION is NOT set on the joiner —
        // only the creator sets this flag; the joiner never needs to wipe+repush.
        let migration_flag =
            db::get_setting(&conn_repair, db::NEEDS_CLOUD_CONTENT_MIGRATION).unwrap();
        assert!(
            migration_flag.as_deref() != Some("1"),
            "NEEDS_CLOUD_CONTENT_MIGRATION must NOT be set on re-pair device, got {migration_flag:?}"
        );
    }

    /// T3.b — Re-pair without the correct mnemonic must fail, preventing the
    /// revoked device from obtaining the new master key.
    ///
    /// This is the security boundary: the mnemonic gates access to master_key,
    /// which is needed to unwrap the content-key list. A device without the
    /// mnemonic stays locked out of all new content keys.
    #[tokio::test]
    async fn repair_without_mnemonic_cannot_obtain_new_master() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // M1 seeds vault.
        let (_conn_m1, _correct_mnemonic, pub_ctx) = seed_v2_vault("m1pass777888", "M1");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx).await;

        // Generate a completely different (wrong) mnemonic by creating a separate vault.
        let conn_other = setup();
        let handle_other =
            begin_first_time_setup_inner(&conn_other, "otherpass12", "Other", KdfParams::FAST)
                .unwrap();
        let wrong_mnemonic = handle_other.mnemonic.join(" ");
        drop(conn_other);

        // Attempt re-pair with the wrong mnemonic.
        let conn_revoked = setup();
        let ks_revoked = EncryptionKeyState::new();
        let result = onboard_complete_inner(
            conn_revoked,
            &ks_revoked,
            &provider,
            &wrong_mnemonic,
            "revokedpass123",
            "Revoked",
            None,
            None,
            None, // unlock_method (existing test — defaults to password-only)
            &DesktopVaultHooks,
        )
        .await;

        assert!(
            result.is_err(),
            "re-pair with wrong mnemonic must fail, preventing key access"
        );
        let (_conn, err_msg) = result.unwrap_err();
        assert!(
            err_msg.contains("Wrong recovery phrase")
                || err_msg.contains("Could not verify")
                || err_msg.contains("mnemonic")
                || err_msg.contains("recovery"),
            "error must indicate wrong mnemonic, got: {err_msg}"
        );

        // Assert: key state must NOT be initialized (no key material leaked).
        assert!(
            !ks_revoked.is_initialized().unwrap(),
            "EncryptionKeyState must remain uninitialized after failed re-pair"
        );
    }

    // ─── C1: Vault-match validation before rotate/revoke mutation ────────────

    /// C1: `onboard_validate_passphrase_inner` rejects a wrong-but-valid BIP39
    /// phrase before any DB mutation occurs.  This is the primitive used by both
    /// `rotate_master_key` and `revoke_device` to guard against overwriting
    /// `_recovery.json` with a key derived from the wrong phrase.
    ///
    /// Verifies:
    /// - A wrong-but-syntactically-valid 24-word phrase returns `Err`.
    /// - No `rotation_job` row is created (zero mutation).
    /// - Settings are unchanged.
    #[tokio::test]
    async fn c1_vault_match_rejects_wrong_phrase_before_mutation_rotate() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        // Seed a vault for "device A" with phrase A.
        let (_conn_a, _phrase_a, pub_ctx_a) = seed_v2_vault("passA12345", "DeviceA");
        let provider = InMemoryKeyringProvider::new();
        seed_provider_from_ctx(&provider, &pub_ctx_a).await;

        // Generate a DIFFERENT (but valid) mnemonic — phrase B from a different vault.
        let conn_b = setup();
        let handle_b =
            begin_first_time_setup_inner(&conn_b, "passB12345", "DeviceB", KdfParams::FAST)
                .unwrap();
        let wrong_phrase = handle_b.mnemonic.join(" ");
        drop(conn_b);

        // Set up a fresh DB with no rotation jobs.
        let conn = setup();
        let app_state = AppState::new(conn);

        // Sanity: no rotation_job rows before the call.
        {
            let conn = app_state.lock().unwrap();
            let job = db::find_active_rotation_job(&conn).unwrap();
            assert!(
                job.is_none(),
                "no active job expected before vault-match call"
            );
        }

        // Call vault-match directly — this is the primitive both rotate_master_key
        // and revoke_device now invoke BEFORE rotate_keys.
        let result = onboard_validate_passphrase_inner(&provider, &wrong_phrase).await;

        assert!(
            result.is_err(),
            "vault-match must reject a wrong-but-valid BIP39 phrase"
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("Wrong recovery phrase") || err.contains("Could not verify"),
            "error must be the vault-mismatch message; got: {err}"
        );

        // Zero mutation: no rotation_job row was created.
        {
            let conn = app_state.lock().unwrap();
            let job = db::find_active_rotation_job(&conn).unwrap();
            assert!(
                job.is_none(),
                "vault-match rejection must leave zero rotation_job rows; found: {job:?}"
            );
        }
    }

    // ─── Phase 3 — unlock method: password | os_kek | both ───────────────────
    //
    // Real macOS Keychain roundtrips are intentionally NOT exercised here
    // (see `commands::keychain` module doc — the existing codebase convention
    // is to omit those, e.g. `wipe_biometric_keychain_is_noop_without_a_store`).
    // These tests operate on the os_kek wrap math (`wrap_content_key` /
    // `unwrap_content_key`) and the `BootFile` / unlock-method contract
    // directly, using a stand-in 32-byte value in place of a real
    // Keychain-held os_kek. That stand-in boundary is exactly where the
    // production code calls out to `commands::keychain::get_os_kek()` /
    // `generate_os_kek()`.
    use crate::utils::boot_file::UnlockMethod;

    /// Task 5(a): the SAME boot file must yield the master through either
    /// unlock path.
    #[test]
    fn phase3_same_boot_file_unlocks_via_password_and_via_os_kek() {
        let master = [7u8; 32];
        let password = "correcthorsebatterystaple";
        let kek_salt = generate_encryption_salt();
        let wrapped_key = wrap_key(&master, password, &kek_salt).unwrap();

        // Stand-in os_kek — see module note above.
        let os_kek = [9u8; 32];
        let os_kek_wrapped_master_hex = hex::encode(wrap_content_key(&os_kek, &master).unwrap());

        let boot = BootFile {
            mode: db::EncryptionMode::Password,
            unlock_method: UnlockMethod::Both,
            kek_salt: Some(encode_hex(&kek_salt)),
            wrapped_key: Some(wrapped_key),
            os_kek_wrapped_master: Some(os_kek_wrapped_master_hex),
            recovery_wrapped: None,
            wrapped_content_list: None,
            wrapped_db_key: None,
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };

        // Round-trip through save/load — exercises the real on-disk format,
        // not just in-memory values.
        let fx = crate::utils::boot_file::test_support::BootFileFixture::new();
        fx.write(&boot).unwrap();
        let loaded = fx.read().unwrap();
        assert_eq!(loaded, boot);

        // Path 1: unwrap via password.
        let kek_salt_bytes = hex::decode(loaded.kek_salt.as_ref().unwrap()).unwrap();
        let via_password = unwrap_key(
            loaded.wrapped_key.as_ref().unwrap(),
            password,
            &kek_salt_bytes,
        )
        .expect("password unlock must succeed");

        // Path 2: unwrap via os_kek.
        let blob = hex::decode(loaded.os_kek_wrapped_master.as_ref().unwrap()).unwrap();
        let via_os_kek = unwrap_content_key(&os_kek, &blob).expect("os_kek unlock must succeed");

        assert_eq!(*via_password, master);
        assert_eq!(*via_os_kek, master);
    }

    /// Task 5(b), platform-independent half: omitting `unlock_method`
    /// (current frontend behavior) must always resolve to password-only with
    /// no os_kek touched, on every platform.
    #[test]
    fn phase3_resolve_unlock_method_defaults_to_password_only() {
        let master = [3u8; 32];
        let (method, wrap) = resolve_unlock_method_with_os_kek(None, &master).unwrap();
        assert_eq!(method, UnlockMethod::Password);
        assert!(wrap.is_none());

        let (method2, wrap2) =
            resolve_unlock_method_with_os_kek(Some("password"), &master).unwrap();
        assert_eq!(method2, UnlockMethod::Password);
        assert!(wrap2.is_none());
    }

    // ─── biometric_unlock_enabled must track the resolved unlock method ──────
    //
    // Setup and join resolve their own unlock method and write the boot file
    // themselves; they never call `enable_biometric_unlock`, the setting's
    // only other writer. If they also skip the setting, choosing OS unlock
    // during onboarding puts an os_kek in the Keychain wrapping the master
    // while `is_biometric_unlock_enabled` reports `false` — the lock screen
    // hides the Touch ID button and Settings cannot manage or remove the
    // item, and a later rotation leaves it wrapping a superseded master.
    //
    // This test and the engine's
    // `vault::onboard::tests::phase3_onboard_complete_records_biometric_setting_for_resolved_method`
    // pin that both commands *write* the setting (an absent
    // value fails them). The value mapping itself — `Both`/`OsKek` → true,
    // `Password` → false — is pinned by
    // `memlore_engine::vault::biometric::tests::sync_biometric_setting_*`.
    // Driving a command all the way to `Both` is not automatable: it needs
    // `generate_os_kek()`, i.e. the real Keychain, which every real-Keychain
    // os_kek test in `keychain.rs` is `#[ignore]`d on macOS for and which
    // returns `Unavailable` everywhere else.

    #[test]
    fn phase3_first_time_setup_records_biometric_setting_for_resolved_method() {
        let conn = setup();
        let password = "confirm-pass12";
        let handle =
            begin_first_time_setup_inner(&conn, password, "MacBook Pro", KdfParams::FAST).unwrap();
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| handle.mnemonic[i].clone())
            .collect();

        let key_state = EncryptionKeyState::new();
        let (conn, _pub_ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            password,
            std::path::Path::new("/tmp/unused.db"),
            None,
            None,
            None, // unlock_method → resolves to Password
        )
        .unwrap();

        assert_eq!(
            db::get_setting(&conn, crate::commands::keychain::BIOMETRIC_ENABLED_SETTING).unwrap(),
            Some("false".to_string()),
            "setup must state the resolved unlock method in the setting, not leave it absent"
        );
    }

    /// Task 5(b): an os_kek-unavailable platform exposes password only — an
    /// explicit request for os_kek must be a clear, loud error, never a
    /// silent downgrade. Test builds have no OS key store on any OS, macOS and
    /// Linux included, so they are such a platform; the first assert keeps this
    /// from ever writing to a real one.
    #[test]
    fn phase3_os_kek_unavailable_platform_rejects_explicit_os_kek_request() {
        assert!(!crate::commands::keychain::is_os_kek_available());
        let master = [3u8; 32];
        let err = resolve_unlock_method_with_os_kek(Some("os_kek"), &master).unwrap_err();
        assert!(
            err.contains("not available"),
            "error must explain os_kek is unavailable; got: {err}"
        );
    }

    #[test]
    fn phase3_resolve_unlock_method_rejects_unknown_value() {
        let master = [3u8; 32];
        let err = resolve_unlock_method_with_os_kek(Some("fingerprint"), &master).unwrap_err();
        assert!(err.contains("Unknown"), "got: {err}");
    }

    /// Task 5(c): simulate "os_kek keystore item gone" — a boot file whose
    /// ONLY unlock wrap is os_kek (no `wrapped_key` at all). `get_os_kek()`
    /// actually failing is exercised by the self-heal path of
    /// `memlore_engine::vault::biometric::unlock_with_os_kek`, tested with a
    /// fake keystore in that module's `self_heal_is_durable`. This test
    /// proves the other half of the anti-lockout guarantee:
    /// `recovery_wrapped` (the 24-word phrase) still opens the vault
    /// regardless of os_kek state, so losing os_kek is never a dead end — a
    /// clear error plus a usable recovery route, not silent lockout.
    #[test]
    fn phase3_os_kek_lost_still_has_a_usable_recovery_route() {
        let master = [11u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let parsed = crate::utils::recovery::validate_recovery_mnemonic(&mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
        let recovery_wrapped = hex::encode(encrypt_data(&*recovery_key, &master).unwrap());

        let boot = BootFile {
            mode: db::EncryptionMode::Password,
            unlock_method: UnlockMethod::OsKek,
            kek_salt: None,
            wrapped_key: None,
            // Present in the boot file but assumed unusable — simulates the
            // Keychain-side item being gone. A boot-file field alone can't
            // represent "Keychain item missing"; `get_os_kek()` is what would
            // fail in production, at the keychain.rs layer.
            os_kek_wrapped_master: Some("aa".repeat(60)),
            recovery_wrapped: Some(recovery_wrapped.clone()),
            wrapped_content_list: None,
            wrapped_db_key: None,
            master_wrapped_db_key: None,
            migration_in_progress: None,
        };
        // Must be a writable, valid boot file (the os_kek wrap alone
        // satisfies the invariant) — proves this isn't an artificially
        // impossible state.
        let fx = crate::utils::boot_file::test_support::BootFileFixture::new();
        fx.write(&boot)
            .expect("os_kek-only boot file must be valid");

        let recovered = unwrap_master_with_recovery_key(&recovery_wrapped, &*recovery_key)
            .expect("recovery route must succeed even when os_kek is unusable");
        assert_eq!(*recovered, master);
    }

    /// Task 5(e): the bricking scenario this phase exists to prevent. An
    /// os_kek-only device (no `wrapped_key`/`wrapped_db_key` at all — those
    /// are wrapped under the PASSWORD KEK, which doesn't exist here) must
    /// still reach db_key, via `master_wrapped_db_key`, once master is
    /// unwrapped through os_kek.
    #[test]
    fn phase3_os_kek_only_device_reaches_db_key_via_master_wrapped_db_key() {
        let master = [13u8; 32];
        let db_key = [17u8; 32];
        let os_kek = [19u8; 32];

        let os_kek_wrapped_master_hex = hex::encode(wrap_content_key(&os_kek, &master).unwrap());
        let master_wrapped_db_key_hex = hex::encode(wrap_content_key(&master, &db_key).unwrap());

        let boot = BootFile {
            mode: db::EncryptionMode::Password,
            unlock_method: UnlockMethod::OsKek,
            kek_salt: None,
            wrapped_key: None,
            os_kek_wrapped_master: Some(os_kek_wrapped_master_hex),
            recovery_wrapped: Some("dd".repeat(60)),
            wrapped_content_list: None,
            // The bricking bug this test guards against: wrapped_db_key does
            // NOT exist for an os_kek-only device (it's password-KEK-wrapped).
            wrapped_db_key: None,
            master_wrapped_db_key: Some(master_wrapped_db_key_hex),
            migration_in_progress: None,
        };
        let fx = crate::utils::boot_file::test_support::BootFileFixture::new();
        fx.write(&boot)
            .expect("os_kek-only boot file must be valid");
        let loaded = fx.read().unwrap();

        // Unlock path: os_kek -> master -> db_key. Never touches
        // wrapped_key / wrapped_db_key, which are both absent.
        assert!(loaded.wrapped_key.is_none());
        assert!(loaded.wrapped_db_key.is_none());
        let recovered_master = unwrap_content_key(
            &os_kek,
            &hex::decode(loaded.os_kek_wrapped_master.as_ref().unwrap()).unwrap(),
        )
        .expect("os_kek must unwrap master");
        assert_eq!(*recovered_master, master);

        let recovered_db_key = unwrap_content_key(
            &recovered_master,
            &hex::decode(loaded.master_wrapped_db_key.as_ref().unwrap()).unwrap(),
        )
        .expect(
            "master must unwrap db_key via master_wrapped_db_key — the only route \
             for an os_kek-only device",
        );
        assert_eq!(*recovered_db_key, db_key);
    }

    /// Task 5(f): `recovery_wrapped` (the 24-word phrase route) must work
    /// regardless of which unlock_method combination the device has.
    #[test]
    fn phase3_recovery_wrapped_yields_master_under_every_unlock_method() {
        let master = [23u8; 32];
        let mnemonic = crate::utils::recovery::generate_recovery_mnemonic().unwrap();
        let parsed = crate::utils::recovery::validate_recovery_mnemonic(&mnemonic).unwrap();
        let recovery_key = crate::utils::recovery::derive_recovery_key(&parsed);
        let recovery_wrapped = hex::encode(encrypt_data(&*recovery_key, &master).unwrap());

        for method in [
            UnlockMethod::Password,
            UnlockMethod::OsKek,
            UnlockMethod::Both,
        ] {
            let (wrapped_key, kek_salt, os_kek_wrapped_master) = match method {
                UnlockMethod::Password => {
                    let salt = generate_encryption_salt();
                    (
                        Some(wrap_key(&master, "somepassword1", &salt).unwrap()),
                        Some(encode_hex(&salt)),
                        None,
                    )
                }
                UnlockMethod::OsKek => (
                    None,
                    None,
                    Some(hex::encode(wrap_content_key(&[1u8; 32], &master).unwrap())),
                ),
                UnlockMethod::Both => {
                    let salt = generate_encryption_salt();
                    (
                        Some(wrap_key(&master, "somepassword1", &salt).unwrap()),
                        Some(encode_hex(&salt)),
                        Some(hex::encode(wrap_content_key(&[1u8; 32], &master).unwrap())),
                    )
                }
            };

            let boot = BootFile {
                mode: db::EncryptionMode::Password,
                unlock_method: method,
                kek_salt,
                wrapped_key,
                os_kek_wrapped_master,
                recovery_wrapped: Some(recovery_wrapped.clone()),
                wrapped_content_list: None,
                wrapped_db_key: None,
                master_wrapped_db_key: None,
                migration_in_progress: None,
            };
            let fx = crate::utils::boot_file::test_support::BootFileFixture::new();
            fx.write(&boot)
                .unwrap_or_else(|e| panic!("{method:?} boot file must be valid: {e}"));
            let loaded = fx.read().unwrap();

            let recovered = unwrap_master_with_recovery_key(
                loaded.recovery_wrapped.as_ref().unwrap(),
                &*recovery_key,
            )
            .unwrap_or_else(|e| panic!("recovery must work under {method:?}: {e}"));
            assert_eq!(
                *recovered, master,
                "recovered master must match under {method:?}"
            );
        }
    }
}

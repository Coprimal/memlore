//! Biometric unlock via the macOS Keychain — backed by the `UnlockKek`
//! (os_kek) abstraction.
//!
//! **Phase 3 change:** the Keychain item no longer holds the raw vault
//! master. It holds a random 32-byte `os_kek` — a KEK that *wraps* the
//! master. The wrap itself (`os_kek_wrapped_master`) lives in the plaintext
//! boot file sidecar (`utils::boot_file`), peer to the password wrap
//! (`wrapped_key`). This means the boot file stays useless without either
//! the password or the OS keystore — a stolen powered-off device with only
//! os_kek enabled yields nothing (see docs/how-sync-and-encryption-work.md §1.8 B). Enabling
//! biometric unlock retrieving that item triggers the OS Touch ID prompt and
//! unwraps the master directly into the in-memory `EncryptionKeyState` —
//! skipping the password-entry step.
//!
//! ## Where the code lives
//!
//! The orchestration (the `biometric_unlock_enabled` setting, enable,
//! disable, restore after a key rotation, and the os_kek unlock itself) lives
//! in `memlore_engine::vault::biometric`, shared with the mobile FFI. This
//! module keeps the Tauri commands, which resolve the DB path and call the
//! engine with [`DesktopVaultHooks`], and the os_kek glue those hooks forward
//! to (`generate_os_kek` / `get_os_kek` / `remove_os_kek`). The OS key store
//! itself (the macOS Keychain, `MacKeychain`) lives behind the seam in
//! `crate::os_key_store`.
//!
//! ## Platform gating
//!
//! Every function checks `os_key_store::backend()` plus, except for removal off Linux,
//! `is_available()`; macOS (Touch ID), Linux (Secret Service, when one answers)
//! and Windows (Windows Hello, when it is set up) have a backend. Without one:
//! * `is_biometric_available` / `is_os_kek_available` return `false` cleanly.
//! * `is_biometric_unlock_enabled` reads the setting and the boot file but is
//!   meaningful only when combined with a real Keychain.
//! * `enable_biometric_unlock` and `unlock_with_biometric` return an explicit
//!   "not supported" error so the frontend can render the right state
//!   without panicking; `disable_biometric_unlock` only writes the setting
//!   `false`.
//! * `generate_os_kek` / `get_os_kek` return `OsKekError::Unavailable`.
//!
//!
//! ## Password-change interaction
//!
//! os_kek wraps the *master*, which is unchanged by a password change, so an
//! existing `os_kek_wrapped_master` stays cryptographically valid across one.
//! We invalidate it anyway (drop the wrap, flip the setting off) to match the
//! pre-Phase-3 policy of forcing re-enrollment of convenience unlock after a
//! password change — this is a deliberate conservative choice, not a
//! correctness requirement. Password remains the guaranteed fallback
//! (`wrapped_key` is always rewritten by `change_password`), so this is never
//! a lockout. The caller (see `commands::crypto::change_password`) MUST
//! invalidate the Keychain item + boot-file wrap on password change.
//!
//! The invalidation is exposed as two crate-internal helpers
//! (`clear_biometric_setting`, `wipe_biometric_keychain`) rather than a
//! single combined call — callers that already hold the DB lock can flip the
//! setting under the lock and defer the (potentially slow) Keychain wipe
//! outside the critical section.

use tauri::State;
use zeroize::Zeroizing;

use crate::os_key_store::{self, OsKeyStore, OsKeyStoreKind};
use crate::utils::boot_file::UnlockMethod;
use crate::AppState;
use crate::EncryptionKeyState;

/// Keychain service of the OS-protected key. Dev builds get a `.dev` suffix
/// so they never touch production's item.
pub const KEYCHAIN_SERVICE: &str = crate::app_identity::KEYCHAIN_SERVICE;
/// Account for the biometric-protected convenience Keychain item (Touch ID ACL).
/// Only present in password-locked mode when the user opts in to biometric unlock.
pub const KEYCHAIN_ACCOUNT: &str = "default";
use memlore_engine::vault::biometric::BiometricUnlockError;
/// Why an os_kek operation failed. macOS maps a dismissed Touch ID prompt to
/// `Cancelled` (see the error mapping in `os_key_store`).
pub(crate) use memlore_engine::vault::OsKekError;
pub use memlore_engine::vault::BIOMETRIC_ENABLED_SETTING;
// The settings helpers live in the engine; these re-exports keep the
// `crypto.rs` call sites unchanged.
pub(crate) use memlore_engine::vault::biometric::{
    clear_biometric_setting, sync_biometric_setting_for_unlock_method,
};

/// Serializes the biometric enable / disable / unlock / post-rotation restore
/// flows. As sync commands they ran on the main thread, one at a time; as
/// `async` commands they run on tokio worker threads and could overlap (a double
/// click on enable, an unlock racing a disable), interleaving the boot-file
/// and Keychain writes. Lock order is always this mutex, then `AppState`:
/// never take it while holding the `AppState` lock.
static BIOMETRIC_OP: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn biometric_op_guard() -> std::sync::MutexGuard<'static, ()> {
    BIOMETRIC_OP.lock().unwrap_or_else(|e| e.into_inner())
}

/// Codes at the start of a biometric command's error (`CODE: detail`), read by
/// `src/lib/biometricErrors.ts`. An error without one is any other failure.
const CANCELLED_CODE: &str = "BIOMETRIC_CANCELLED";
/// Biometric unlock was refused and usually turned off:
/// [`is_biometric_unlock_enabled`] says whether.
const DISABLED_CODE: &str = "BIOMETRIC_DISABLED";

fn unlock_error(e: BiometricUnlockError) -> String {
    match e {
        BiometricUnlockError::Cancelled => format!("{CANCELLED_CODE}: {e}"),
        BiometricUnlockError::Disabled(_) => format!("{DISABLED_CODE}: {e}"),
        BiometricUnlockError::Failed(_) => e.to_string(),
    }
}

/// Enabling hands the key store's error through the engine as a string, and a
/// dismissed prompt is exactly `OsKekError::Cancelled` there (see
/// `OsKeyStore::store`).
fn enable_error(e: String) -> String {
    if e == OsKekError::Cancelled.to_string() {
        format!("{CANCELLED_CODE}: {e}")
    } else {
        e
    }
}

/// The OS key store when this platform has one and it is usable. Not for
/// removal: see [`remove_os_kek`].
fn available_store() -> Option<&'static dyn OsKeyStore> {
    os_key_store::backend().filter(|store| store.is_available())
}

/// Returns whether biometric unlock is available on this platform at all.
///
/// This is a coarse check: `true` on macOS (actual Touch ID hardware /
/// enrollment is verified lazily by the OS when the Keychain item is accessed),
/// on Linux whether a Secret Service answers, on Windows whether Windows Hello
/// is set up, `false` elsewhere. The call must never panic — callers include
/// settings screens that render on every platform.
#[tauri::command(async)]
pub fn is_biometric_available() -> Result<bool, String> {
    Ok(is_os_kek_available())
}

/// Whether this platform can provide an os_kek backend at all. Coarse check
/// like `is_biometric_available` — real hardware/enrollment is verified
/// lazily by the OS when the item is actually accessed.
pub(crate) fn is_os_kek_available() -> bool {
    available_store().is_some()
}

/// Generate a fresh random 32-byte os_kek and store it in the OS keystore
/// under the same Touch-ID ACL previously used for the raw master. Returns
/// the generated bytes so the caller can immediately wrap the master under
/// it — persisting that wrap (`os_kek_wrapped_master`) into the boot file is
/// the caller's responsibility, not this function's.
///
/// Overwrites any existing os_kek item (see `OsKeyStore::store`).
pub(crate) fn generate_os_kek() -> Result<Zeroizing<[u8; 32]>, OsKekError> {
    let Some(store) = available_store() else {
        return Err(OsKekError::Unavailable);
    };
    use rand::RngCore;
    let mut bytes = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(bytes.as_mut());
    store.store(&bytes).map_err(OsKekError::Other)?;
    Ok(bytes)
}

/// Retrieve the existing os_kek from the OS keystore. Triggers the OS
/// biometric prompt (Touch ID on macOS).
pub(crate) fn get_os_kek() -> Result<Zeroizing<[u8; 32]>, OsKekError> {
    let Some(store) = available_store() else {
        return Err(OsKekError::Unavailable);
    };
    let bytes = store.retrieve()?;
    if bytes.len() != 32 {
        return Err(OsKekError::Other(
            "os_kek item has unexpected size".to_string(),
        ));
    }
    let mut arr = Zeroizing::new([0u8; 32]);
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

/// Remove the os_kek from the OS keystore. Idempotent — a missing item is
/// not an error. No-op without an OS key store.
///
/// A system keyring that is not available is left alone, or the startup wipe
/// would wait for D-Bus or a password prompt (see `SecretServiceStore::
/// is_available`). Windows is asked in any case: Hello counts as not available
/// while it is not set up and after any error, and "removed" would be untrue.
pub(crate) fn remove_os_kek() -> Result<(), String> {
    match os_key_store::backend() {
        Some(store) if store.kind() == OsKeyStoreKind::SystemKeyring && !store.is_available() => {
            Ok(())
        }
        Some(store) => store.remove(),
        None => Ok(()),
    }
}

/// Whether biometric unlock is on for this device: the setting is `"true"`
/// **and** the boot file still carries the os_kek wrap (see
/// `memlore_engine::vault::biometric::biometric_unlock_enabled`). A read
/// error counts as `false`.
#[tauri::command]
pub fn is_biometric_unlock_enabled(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    use tauri::Manager;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("is_biometric_unlock_enabled: failed to resolve app data dir: {e}"))?;
    let conn = state.lock()?;
    Ok(memlore_engine::vault::biometric::biometric_unlock_enabled(
        &data_dir.join("memlore.db"),
        &conn,
    ))
}

/// Enable biometric unlock: generate an os_kek, wrap the current in-memory
/// master key under it, persist the wrap into the boot file, store the
/// os_kek itself in a Touch-ID-protected Keychain item, and flip the setting.
/// The orchestration, its requirements and its rollback contract live in
/// `memlore_engine::vault::biometric::enable_biometric_unlock`.
#[tauri::command(async)]
pub fn enable_biometric_unlock(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<(), String> {
    let _op = biometric_op_guard();
    if !is_os_kek_available() {
        return Err("Biometric unlock is not available on this device".to_string());
    }
    // The engine asks for the master only after the new os_kek has replaced the
    // old one. On Windows that would already have taken Hello from the other
    // install, so a locked vault stops here.
    key_state.with_master(|_| Ok(()))?;
    use tauri::Manager;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("enable_biometric_unlock: failed to resolve app data dir: {e}"))?;
    memlore_engine::vault::biometric::enable_biometric_unlock(
        &data_dir.join("memlore.db"),
        &state,
        &key_state,
        &DesktopVaultHooks,
    )
    .map_err(enable_error)
}

/// Disable biometric unlock: clear `os_kek_wrapped_master` from the boot file
/// (reverting `unlock_method` to `Password`, which remains valid since
/// `wrapped_key` is untouched), clear the setting, and remove the Keychain
/// item. Idempotent — a missing Keychain item or boot file field is not an
/// error. The orchestration (and why the order matters) lives in
/// `memlore_engine::vault::biometric::disable_biometric_unlock`.
#[tauri::command(async)]
pub fn disable_biometric_unlock(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _op = biometric_op_guard();
    if os_key_store::backend().is_none() {
        let conn = state.lock()?;
        return memlore_engine::vault::biometric::write_biometric_enabled(&conn, false);
    }
    use tauri::Manager;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("disable_biometric_unlock: failed to resolve app data dir: {e}"))?;
    memlore_engine::vault::biometric::disable_biometric_unlock(
        &data_dir.join("memlore.db"),
        &state,
        &DesktopVaultHooks,
    )
}

/// Re-wrap the NEW master key under the existing os_kek after a key rotation,
/// updating the boot file's `os_kek_wrapped_master` in place. On failure, or
/// when the OS key store is not reachable, the engine drops the boot file's
/// os_kek wrap, wipes the Keychain entry (a key store that is not reachable
/// keeps its entry, which then wraps nothing) and clears the setting, so the UI
/// falls back to password unlock (never a lockout). See `memlore_engine::vault::biometric::restore_biometric_after_rotation`.
///
/// No-op when biometric is not enabled.
pub(crate) fn restore_biometric_keychain_after_rotation<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &crate::AppState,
    key_state: &crate::EncryptionKeyState,
) {
    let _op = biometric_op_guard();
    use tauri::Manager;

    let data_dir = match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            log::warn!(
                "restore_biometric_keychain_after_rotation: failed to resolve app data dir: {e}"
            );
            return;
        }
    };
    memlore_engine::vault::biometric::restore_biometric_after_rotation(
        &data_dir.join("memlore.db"),
        state,
        key_state,
        &DesktopVaultHooks,
    );
}

/// Wipe the os_kek Keychain item — no DB access, safe to call without
/// holding the app mutex. Without an OS key store this is a no-op. Idempotent: a
/// missing item is not an error. Thin alias over `remove_os_kek` kept under
/// its historical name because `commands::crypto` (change_password,
/// recover_with_passphrase) already calls it paired with
/// `clear_biometric_setting`.
pub(crate) fn wipe_biometric_keychain() -> Result<(), String> {
    remove_os_kek()
}

/// The desktop's [`memlore_engine::vault::VaultPlatformHooks`]: each method
/// forwards to the glue function the moved vault code called at that point
/// before Phase 11.
pub struct DesktopVaultHooks;

impl memlore_engine::vault::VaultPlatformHooks for DesktopVaultHooks {
    fn wipe_biometric_keychain(&self) -> Result<(), String> {
        wipe_biometric_keychain()
    }

    /// Nothing here: the desktop's file sweeps need the app data dir, so they
    /// run on the `app:unlocked` event (`lib.rs`, `CompressionQueue::start`).
    fn post_unlock(&self, _state: &AppState) {}

    fn is_os_kek_available(&self) -> bool {
        is_os_kek_available()
    }

    fn generate_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, String> {
        generate_os_kek().map_err(|e| e.to_string())
    }

    fn get_os_kek(&self) -> Result<Zeroizing<[u8; 32]>, OsKekError> {
        get_os_kek()
    }

    fn remove_os_kek(&self) -> Result<(), String> {
        remove_os_kek()
    }

    fn sync_biometric_setting_for_unlock_method(
        &self,
        conn: &rusqlite::Connection,
        method: UnlockMethod,
    ) -> Result<(), String> {
        sync_biometric_setting_for_unlock_method(conn, method)
    }

    fn consume_pending_cloud_session(
        &self,
        conn: &rusqlite::Connection,
        session_id: &str,
    ) -> Option<Result<(), String>> {
        crate::commands::pending_drive_session::consume(session_id).map(|pending| {
            memlore_engine::sync::connect::persist_connect_settings(
                conn,
                &pending,
                &crate::commands::sync::DesktopCredentialStore,
            )
        })
    }
}

/// Retrieve the os_kek via the Keychain (which triggers Touch ID), unwrap the
/// master from the boot file's `os_kek_wrapped_master`, open the real DB and
/// load the content keys. On success the app is unlocked.
///
/// The unlock itself, its self-healing (a missing Keychain item, a missing or
/// corrupt wrap, or an invalid boot file turns biometric unlock off for good,
/// leaving password unlock untouched) and the post-unlock sweeps (AI audit
/// retention purge, trash purge, `DesktopVaultHooks::post_unlock`) live in
/// `memlore_engine::vault::biometric::unlock_with_os_kek`. This command adds
/// only the desktop tail, `commands::crypto::finish_unlock`.
///
/// Errors surface as user-friendly strings so the frontend can fall back to
/// password entry without leaking low-level OSStatus codes. A cancel and a
/// refusal carry a code in front (see `unlock_error`).
#[tauri::command(async)]
pub fn unlock_with_biometric(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<(), String> {
    let _op = biometric_op_guard();
    if !is_os_kek_available() {
        return Err("Biometric unlock is not available on this device".to_string());
    }
    use tauri::Manager;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("biometric: failed to resolve app data dir: {e}"))?;
    memlore_engine::vault::biometric::unlock_with_os_kek(
        &data_dir.join("memlore.db"),
        &state,
        &key_state,
        &DesktopVaultHooks,
    )
    .map_err(unlock_error)?;

    // TODO(crash-window): biometric unlock does not trigger
    // `startup_keyring_reconcile_if_needed` because the plaintext password
    // is not available on this path (the Keychain holds `os_kek`, a wrapping
    // key — never the password, and since Phase 3 never the raw master
    // either). A crash-window mismatch will persist until the user
    // unlocks with their password. Full recovery here would require either
    // storing the password separately — which is a worse security trade-off
    // than the gap itself — or a password re-prompt after biometric unlock,
    // which would destroy the UX benefit of biometrics. Acceptable risk.

    crate::commands::crypto::finish_unlock(&app);
    Ok(())
}

/// Whether Windows Hello unlock is on for this vault, but set up in the other
/// install: the NSIS and the Microsoft Store build share one vault, and only one
/// of them can hold the key. Here Hello cannot unlock until
/// [`move_windows_hello_here`]. Always `false` off Windows.
#[tauri::command(async)]
pub fn windows_hello_in_other_install(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    if !os_key_store::held_by_other_install() {
        return Ok(false);
    }
    // A blob file left behind by the other install, with no key in the boot file,
    // means nothing.
    is_biometric_unlock_enabled(app, state)
}

/// Windows only: take Windows Hello unlock over from the other install. This is
/// [`enable_biometric_unlock`], whose new os_kek replaces the other install's
/// credential and blob file (`os_key_store::hello`). Needs an unlocked vault.
#[tauri::command(async)]
pub fn move_windows_hello_here(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<(), String> {
    if !os_key_store::held_by_other_install() {
        return Err("Windows Hello is not set up in another install".to_string());
    }
    enable_biometric_unlock(app, state, key_state)
}

#[cfg(test)]
mod tests {
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    use super::*;

    // Real biometric roundtrip tests are intentionally omitted — they'd
    // require a machine with Touch ID enrolled, and fake-keychain shortcuts
    // (tests that skip the biometric access-control flag) would assert
    // nothing the feature actually depends on. We keep only the checks that
    // run meaningfully in CI. The settings-helper tests moved with the
    // helpers to `memlore_engine::vault::biometric`.
    //
    // Not compiled on Linux and Windows, which have a store of their own. The
    // Linux store is tested in `os_key_store::linux`, the Windows rules in
    // `os_key_store::hello`; `backend()` is `None` in their test builds, so no
    // test reaches a user's real key.

    // The frontend shows nothing on a cancel and re-reads the setting after a
    // refusal, by these codes alone.
    #[test]
    fn errors_carry_a_code_only_for_a_cancel_and_a_refusal() {
        use super::{enable_error, unlock_error, BiometricUnlockError, OsKekError};

        assert_eq!(
            unlock_error(BiometricUnlockError::Cancelled),
            "BIOMETRIC_CANCELLED: Biometric unlock was cancelled"
        );
        assert_eq!(
            unlock_error(BiometricUnlockError::Disabled("key is missing".into())),
            "BIOMETRIC_DISABLED: key is missing"
        );
        assert_eq!(
            unlock_error(BiometricUnlockError::Failed("DB open".into())),
            "DB open"
        );
        assert_eq!(
            enable_error(OsKekError::Cancelled.to_string()),
            "BIOMETRIC_CANCELLED: os_kek retrieval was cancelled"
        );
        assert_eq!(enable_error("keychain is full".into()), "keychain is full");
    }

    // ─── is_biometric_available ──────────────────────────────────────────────

    #[test]
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    fn is_biometric_available_matches_target_os() {
        let expected = cfg!(target_os = "macos");
        assert_eq!(is_biometric_available().unwrap(), expected);
    }

    // ─── is_os_kek_available ──────────────────────────────────────────────────

    #[test]
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    fn is_os_kek_available_matches_target_os() {
        let expected = cfg!(target_os = "macos");
        assert_eq!(is_os_kek_available(), expected);
    }

    // ─── os_kek CRUD — non-macOS contract only ───────────────────────────────
    //
    // On macOS these functions touch the real Keychain (generate/store,
    // retrieve with a Touch ID prompt, delete) — exactly the class of test
    // the module already omits from CI (see `wipe_biometric_keychain_is_noop_on_non_macos`
    // above). Ignored on macOS for the same reason; the non-macOS contract
    // (always `Unavailable`, never touches anything) is what's under test.

    #[test]
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    #[cfg_attr(
        target_os = "macos",
        ignore = "Touches the real Keychain via generate/retrieve/delete — \
                  covered by manual QA on macOS"
    )]
    fn os_kek_crud_is_unavailable_on_non_macos() {
        assert!(matches!(generate_os_kek(), Err(OsKekError::Unavailable)));
        assert!(matches!(get_os_kek(), Err(OsKekError::Unavailable)));
        assert!(
            remove_os_kek().is_ok(),
            "remove_os_kek must be a no-op, not an error, on non-macOS"
        );
    }

    // ─── wipe_biometric_keychain (non-macOS contract) ────────────────────────

    #[test]
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    #[cfg_attr(
        target_os = "macos",
        ignore = "Touches the real Keychain via delete — covered by manual QA on macOS"
    )]
    fn wipe_biometric_keychain_is_noop_on_non_macos() {
        // On non-macOS we just want the call to succeed without DB or
        // network side effects. On macOS the test is ignored because it
        // would touch the real user Keychain.
        assert!(wipe_biometric_keychain().is_ok());
    }

    // macOS keychain roundtrip tests are intentionally omitted in the test
    // suite — real Keychain access requires a machine with the Keychain
    // accessible, which varies by CI environment. Manual QA covers the
    // store/retrieve/remove roundtrip on macOS. The non-macOS contracts
    // above verify the error-path behavior.
}

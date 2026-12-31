//! The OS key store seam: where the os_kek (the key that wraps the vault
//! master for OS unlock) lives on each desktop OS.
//!
//! `backend()` returns the store of the build OS, or `None` where there is
//! none yet. The callers (`commands::keychain`) check `backend()` plus
//! `is_available()` and keep the engine orchestration; a backend only
//! stores, retrieves and removes the 32-byte os_kek.
//!
//! Linux uses `linux.rs` (Secret Service); the Windows plan adds `windows.rs`
//! (Windows Hello). Contract: the "Seam contract" → "OsKeyStore"
//! section of `docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md`.

use memlore_engine::vault::OsKekError;
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

/// Which OS unlock a backend provides. Maps 1:1 to the frontend
/// `osTraits.unlockKind` string; no backend means `unlockKind: null`. A new
/// variant is an additive contract change, announced to both OS plans first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OsKeyStoreKind {
    /// `'touch_id'`: `MacKeychain`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    TouchId,
    /// `'system_keyring'`: `SecretServiceStore`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemKeyring,
    /// `'windows_hello'`: Windows Hello (Windows plan).
    #[allow(dead_code)] // seam for the Linux/Windows plans
    WindowsHello,
}

/// An OS key store holding the os_kek.
///
/// These methods may block on an OS prompt (Touch ID, Secret Service,
/// Windows Hello). Every Tauri command that calls them is
/// `#[tauri::command(async)]`, so the prompt never blocks the UI thread.
///
/// # Error mapping of `retrieve`
///
/// The engine self-heal (`memlore_engine::vault::biometric::unlock_with_os_kek`)
/// deletes the item and turns OS unlock off for good on `NotFound`.
///
/// * **Hard rule, every implementation:** return `OsKekError::NotFound` only
///   when the store was reachable and unlocked, and it has no item. Every
///   other failure must be something other than `NotFound`.
/// * Preferred mapping for new implementations (Linux, Windows):
///   * `Cancelled`: the store is locked, or its prompt was dismissed;
///   * `Unavailable`: the store cannot be reached, or is not set up;
///   * `Other(msg)`: anything else.
/// * `MacKeychain` maps a dismissed Touch ID prompt to `Cancelled`, and
///   `errSecItemNotFound` to `NotFound` only when a lookup that shows no
///   prompt also finds no item: a Cancel can come back as
///   `errSecItemNotFound` (MACQA 2026-12-07). Both queries are pinned to the
///   data-protection keychain. Everything else → `Other`.
/// * **Allowed Windows rule.** The Hello implementation keeps a blob
///   encrypted with a key derived from a Hello signature. `NotFound` is also
///   correct in three cases where the os_kek is permanently unrecoverable:
///   * the blob file of this install context is missing AND no other install
///     context's blob exists. Otherwise the result is `Unavailable`, because
///     the NSIS and Store installs share one `os_kek_wrapped_master` slot;
///   * the Hello credential no longer exists (PIN or Hello reset);
///   * the blob cannot be read after a credential change.
///
///   The self-heal plus the password is the right outcome there. Windows maps
///   a dismissed prompt to `Cancelled` and "Hello not set up" to
///   `Unavailable`.
pub(crate) trait OsKeyStore: Send + Sync {
    #[allow(dead_code)] // seam for the Linux/Windows plans
    fn kind(&self) -> OsKeyStoreKind;
    /// Coarse check: whether this store can be used at all. Real hardware or
    /// enrolment is verified lazily by the OS when the item is accessed.
    fn is_available(&self) -> bool;
    /// Store the os_kek, replacing any existing item.
    fn store(&self, kek: &[u8; 32]) -> Result<(), String>;
    /// Retrieve the os_kek (may show the OS prompt). See the error mapping above.
    fn retrieve(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError>;
    /// Remove the os_kek. Idempotent: a missing item is not an error.
    fn remove(&self) -> Result<(), String>;
}

/// The OS key store of the build OS, or `None` where there is none yet.
///
/// Test builds have none on any OS: some tests run whole commands (a password
/// change or a recovery wipes the os_kek). On macOS `cargo test` compiles with
/// the production identifier, so a plain `cargo test` would send a query or a
/// delete for the user's real Keychain item; on Linux the Secret Service lets
/// any process delete the item, so it would remove a developer's real key.
/// The tests in `linux.rs` build their own store on a throwaway bus.
/// `cfg(test)` covers this crate's inline tests only: an integration test
/// under `src-tauri/tests/` or a doctest links the normal lib and reaches the
/// real store, so tests of account commands stay inline.
pub(crate) fn backend() -> Option<&'static dyn OsKeyStore> {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        Some(&macos::MacKeychain)
    }
    #[cfg(all(target_os = "linux", not(test)))]
    {
        static STORE: linux::SecretServiceStore = linux::SecretServiceStore::new();
        Some(&STORE)
    }
    #[cfg(not(all(any(target_os = "macos", target_os = "linux"), not(test))))]
    {
        None
    }
}

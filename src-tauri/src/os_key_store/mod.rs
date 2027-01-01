//! The OS key store seam: where the os_kek (the key that wraps the vault
//! master for OS unlock) lives on each desktop OS.
//!
//! `backend()` returns the store of the build OS, or `None` where there is
//! none yet. The callers (`commands::keychain`) check `backend()` plus
//! `is_available()` and keep the engine orchestration; a backend only
//! stores, retrieves and removes the 32-byte os_kek.
//!
//! Linux uses `linux.rs` (Secret Service), Windows `windows.rs` (Windows
//! Hello). Contract: the "Seam contract" → "OsKeyStore"
//! section of `docs/plans/2026-12-03-desktop-cross-platform-foundation/README.md`.

use memlore_engine::vault::OsKekError;
use zeroize::Zeroizing;

#[cfg(any(windows, test))]
pub(crate) mod hello;
#[cfg(target_os = "linux")]
mod linux;
// Test builds never construct the store: see `backend()`.
#[cfg(target_os = "macos")]
#[cfg_attr(test, allow(dead_code))]
mod macos;
#[cfg(all(windows, not(test)))]
mod windows;

/// Which OS unlock a backend provides. Maps 1:1 to the frontend
/// `osTraits.unlockKind` string; no backend means `unlockKind: null`. A new
/// variant is an additive contract change, announced to both OS plans first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OsKeyStoreKind {
    /// `'touch_id'`: `MacKeychain`.
    #[cfg_attr(any(not(target_os = "macos"), test), allow(dead_code))]
    TouchId,
    /// `'system_keyring'`: `SecretServiceStore`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SystemKeyring,
    /// `'windows_hello'`: `HelloKeyStore`.
    #[cfg_attr(not(all(windows, not(test))), allow(dead_code))]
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
/// * **Allowed Windows rule.** The Hello implementation (`hello.rs`) keeps a
///   blob encrypted with a key derived from a Hello signature. The NSIS and
///   Store installs share one `os_kek_wrapped_master` slot and one credential,
///   and each has a blob file of its own.
///   * `NotFound`, only where the os_kek is gone for good, so that the
///     self-heal plus the password is the right outcome: neither install has a
///     blob; or this one has, and Hello is set up without the credential (PIN
///     or Hello reset).
///   * `Unavailable`: Hello is not set up; a newer Memlore wrote the blob; or
///     only the other install has a blob, so the slot is not ours.
///   * `Cancelled`: the prompt was dismissed.
///   * `Other(msg)`: anything else. That includes a blob that is damaged, that
///     cannot be read, or that does not open with the current credential.
pub(crate) trait OsKeyStore: Send + Sync {
    fn kind(&self) -> OsKeyStoreKind;
    /// Coarse check: whether this store can be used at all. Real hardware or
    /// enrolment is verified lazily by the OS when the item is accessed.
    fn is_available(&self) -> bool;
    /// Store the os_kek, replacing any existing item. When the user dismissed the
    /// OS prompt, the error is exactly `OsKekError::Cancelled.to_string()`:
    /// `commands::keychain` tells a cancel by it.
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
/// The tests in `linux.rs` build their own store on a throwaway bus; the
/// Windows Hello rules are tested in `hello.rs`.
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
    #[cfg(all(windows, not(test)))]
    {
        windows::store().map(|store| store as &dyn OsKeyStore)
    }
    #[cfg(not(all(any(target_os = "macos", target_os = "linux", windows), not(test))))]
    {
        None
    }
}

/// Tells the Windows store which folder holds the vault. There is no backend
/// before that, so it runs before anything touches the vault.
#[cfg(windows)]
pub(crate) fn init(data_dir: &std::path::Path) {
    #[cfg(not(test))]
    windows::init(data_dir);
    #[cfg(test)]
    let _ = data_dir;
}

/// Whether the os_kek belongs to the other Memlore install on this computer (the
/// NSIS and the Microsoft Store build share one vault). Always `false` off
/// Windows.
pub(crate) fn held_by_other_install() -> bool {
    #[cfg(all(windows, not(test)))]
    {
        windows::store().is_some_and(|store| store.held_by_other_install())
    }
    #[cfg(not(all(windows, not(test))))]
    {
        false
    }
}

//! macOS Keychain backend: the os_kek in a Touch-ID-protected generic
//! password item. Moved verbatim from `commands::keychain` (`mod platform`)
//! in Phase 5 of the desktop cross-platform foundation plan: same service,
//! account, label, access control and error mapping.

use memlore_engine::vault::OsKekError;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::passwords::{
    delete_generic_password_options, generic_password, set_generic_password_options,
    AccessControlOptions, PasswordOptions,
};
use zeroize::Zeroizing;

use super::{OsKeyStore, OsKeyStoreKind};
use crate::commands::keychain::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};

// OSStatus for "item not found" — documented constant from
// `security_framework_sys::base::errSecItemNotFound`. We avoid adding the
// sys crate as a direct dependency by hard-coding the stable value.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// The Touch ID Keychain store.
///
/// **Legacy error mapping, kept on purpose.** `retrieve` maps
/// `errSecItemNotFound` → `OsKekError::NotFound` and everything else,
/// including a dismissed Touch ID prompt, → `OsKekError::Other`. It never
/// returns `Cancelled` or `Unavailable`. This is allowed legacy behaviour
/// under the `OsKeyStore` error-mapping rule (it satisfies the hard
/// `NotFound` rule), and MACQA checks exactly this; do not "fix" it.
pub(crate) struct MacKeychain;

fn access_control() -> Result<SecAccessControl, String> {
    SecAccessControl::create_with_protection(
        Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
        AccessControlOptions::BIOMETRY_CURRENT_SET.bits(),
    )
    .map_err(|e| format!("Failed to create access control: {e}"))
}

impl OsKeyStore for MacKeychain {
    fn kind(&self) -> OsKeyStoreKind {
        OsKeyStoreKind::TouchId
    }

    /// `true`: actual Touch ID hardware / enrollment is verified lazily by
    /// the OS when the Keychain item is accessed.
    fn is_available(&self) -> bool {
        true
    }

    fn store(&self, key: &[u8; 32]) -> Result<(), String> {
        // Drop any existing item first: set_generic_password_options falls
        // back to SecItemUpdate on duplicate, which strips custom attributes
        // like access control. Delete-then-add preserves the biometric
        // binding on re-enable after a password change.
        let _ = self.remove();

        let mut options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        options.set_access_control(access_control()?);
        options.set_label("Memlore encryption key");
        set_generic_password_options(key, options)
            .map_err(|e| format!("Failed to store key in Keychain: {e}"))
    }

    /// Retrieve the Keychain item. Returns a `Zeroizing<Vec<u8>>` so the
    /// intermediate plaintext buffer is wiped on drop — leaving only the
    /// caller's copy in the final `EncryptionKeyState`.
    fn retrieve(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError> {
        let options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        match generic_password(options) {
            Ok(bytes) => Ok(Zeroizing::new(bytes)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Err(OsKekError::NotFound),
            Err(e) => Err(OsKekError::Other(format!("Biometric unlock failed: {e}"))),
        }
    }

    fn remove(&self) -> Result<(), String> {
        let options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        match delete_generic_password_options(options) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(format!("Failed to remove key from Keychain: {e}")),
        }
    }
}

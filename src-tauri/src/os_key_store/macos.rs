//! macOS Keychain backend: the os_kek in a Touch-ID-protected generic
//! password item. Moved verbatim from `commands::keychain` (`mod platform`)
//! in Phase 5 of the desktop cross-platform foundation plan: same service,
//! account, label and access control. The error mapping of `retrieve`
//! changed on 2026-12-07 (MACQA 6.1): a Cancel no longer reads as a missing
//! item.

use memlore_engine::vault::OsKekError;
use security_framework::access_control::{ProtectionMode, SecAccessControl};
use security_framework::passwords::{
    delete_generic_password_options, generic_password, set_generic_password_options,
    AccessControlOptions, PasswordOptions,
};
use zeroize::Zeroizing;

use super::{OsKeyStore, OsKeyStoreKind};
use crate::commands::keychain::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};

// OSStatus values from `security_framework_sys::base`, hard-coded because
// they are stable and that module does not export all of them.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
const ERR_SEC_USER_CANCELED: i32 = -128;

/// The Touch ID Keychain store.
///
/// `retrieve` maps a dismissed Touch ID prompt to `OsKekError::Cancelled`
/// and returns `NotFound` only when the item is really gone (see
/// [`classify_retrieve_error`]): `NotFound` makes the engine delete the item
/// and turn Touch ID off for good.
pub(crate) struct MacKeychain;

/// What a failed Touch ID read means.
///
/// Cancelling the Touch ID prompt can come back as `errSecItemNotFound`, not
/// only `errSecUserCanceled` (MACQA 2026-12-07: one Cancel turned Touch ID
/// off). So "not found" counts only when `item_present`, a lookup that shows
/// no prompt, also finds nothing. Anything it cannot rule out counts as
/// present, so a read that fails is never turned into a deletion.
fn classify_retrieve_error(
    code: i32,
    message: &str,
    item_present: impl FnOnce() -> bool,
) -> OsKekError {
    match code {
        ERR_SEC_USER_CANCELED => OsKekError::Cancelled,
        ERR_SEC_ITEM_NOT_FOUND if item_present() => OsKekError::Cancelled,
        ERR_SEC_ITEM_NOT_FOUND => OsKekError::NotFound,
        _ => OsKekError::Other(format!("Biometric unlock failed: {message}")),
    }
}

/// Whether the os_kek item exists, asked without any prompt: attributes
/// only (the data is what Touch ID protects) and
/// `kSecUseAuthenticationUIFail`, so the lookup fails instead of prompting.
/// Fail closed: only `errSecItemNotFound` means absent.
fn item_present() -> bool {
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::{CFString, CFStringRef};
    use security_framework_sys::item::{kSecReturnAttributes, kSecUseAuthenticationUI};
    use security_framework_sys::keychain_item::SecItemCopyMatching;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecUseAuthenticationUIFail: CFStringRef;
    }

    // The same class, service, account and keychain as the `retrieve` read.
    // Attributes only: never add `kSecReturnData`, which is what Touch ID
    // protects and could prompt if the UIFail key were ever ignored.
    let mut options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
    options.use_protected_keychain();
    #[allow(deprecated)]
    let mut pairs: Vec<(CFString, CFType)> = options.query;
    // SAFETY: Security framework constants, valid for the process lifetime.
    unsafe {
        pairs.push((
            CFString::wrap_under_get_rule(kSecReturnAttributes),
            CFBoolean::true_value().into_CFType(),
        ));
        pairs.push((
            CFString::wrap_under_get_rule(kSecUseAuthenticationUI),
            CFString::wrap_under_get_rule(kSecUseAuthenticationUIFail).into_CFType(),
        ));
    }
    let query = CFDictionary::from_CFType_pairs(&pairs);
    let mut result: CFTypeRef = std::ptr::null();
    // SAFETY: `query` is a valid dictionary; `result`, when set, is owned by
    // us (Create rule) and released here.
    let status = unsafe {
        let status = SecItemCopyMatching(query.as_concrete_TypeRef(), &mut result);
        if !result.is_null() {
            drop(CFType::wrap_under_create_rule(result));
        }
        status
    };
    if status != 0 {
        log::info!("biometric: no-prompt Keychain lookup returned OSStatus {status}");
    }
    status != ERR_SEC_ITEM_NOT_FOUND
}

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
        let mut options = PasswordOptions::new_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT);
        // Data-protection keychain only, where the access-controlled item
        // lives: without it macOS also searches the file keychain, whose "not
        // found" hides the real status (a Cancel logged -25300, MACQA 6.1).
        options.use_protected_keychain();
        match generic_password(options) {
            Ok(bytes) => Ok(Zeroizing::new(bytes)),
            Err(e) => {
                log::info!("biometric: Keychain read returned OSStatus {}", e.code());
                Err(classify_retrieve_error(
                    e.code(),
                    &e.to_string(),
                    item_present,
                ))
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    // Regression, MACQA 2026-12-07: a Cancel on the Touch ID prompt that
    // comes back as errSecItemNotFound must not read as a missing item, or
    // the engine self-heal turns Touch ID off for good.
    #[test]
    fn retrieve_error_is_not_found_only_when_the_item_is_gone() {
        const ERR_SEC_AUTH_FAILED: i32 = -25293;
        let cases = [
            (ERR_SEC_USER_CANCELED, false, "Cancelled"),
            (ERR_SEC_ITEM_NOT_FOUND, true, "Cancelled"),
            (ERR_SEC_ITEM_NOT_FOUND, false, "NotFound"),
            (ERR_SEC_AUTH_FAILED, false, "Other"),
        ];
        for (code, present, expected) in cases {
            let got = match classify_retrieve_error(code, "msg", || present) {
                OsKekError::Cancelled => "Cancelled",
                OsKekError::NotFound => "NotFound",
                OsKekError::Other(_) => "Other",
                OsKekError::Unavailable => "Unavailable",
            };
            assert_eq!(got, expected, "OSStatus {code}, item present: {present}");
        }
    }
}

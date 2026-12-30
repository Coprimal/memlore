//! Windows Hello backend: the real calls behind the rules in `hello.rs`.
//!
//! Not compiled in test builds: a Hello prompt would hang the test run.
//!
//! Weaker than Touch ID: another program of the same Windows user can ask Hello
//! to sign with our credential, and Windows does not document how an app can
//! learn whether a TPM holds the key. That is why the feature is opt-in and the
//! UI warns.

use std::path::Path;
use std::sync::OnceLock;

use memlore_engine::vault::OsKekError;
use zeroize::Zeroizing;

use super::hello::{HelloBinding, HelloError, HelloKeyStore, SignedChallenge};
use super::{OsKeyStore, OsKeyStoreKind};
use crate::app_identity::{hello_credential_name, APP_IDENTIFIER};
use crate::windows::hello;

pub(super) struct WindowsHello;

impl HelloBinding for WindowsHello {
    fn create(&self, name: &str) -> Result<Vec<u8>, HelloError> {
        hello::create(name)
    }

    fn sign(&self, name: &str, challenge: &[u8]) -> Result<SignedChallenge, HelloError> {
        hello::sign(name, challenge)
    }

    fn delete(&self, name: &str) -> Result<(), HelloError> {
        hello::delete(name)
    }
}

static STORE: OnceLock<HelloKeyStore<WindowsHello>> = OnceLock::new();

pub(super) fn init(data_dir: &Path) {
    STORE.get_or_init(|| {
        HelloKeyStore::new(
            WindowsHello,
            data_dir,
            hello_credential_name(APP_IDENTIFIER),
            crate::commands::packaging::is_packaged(),
        )
    });
}

/// `None` until [`init`] has run.
pub(super) fn store() -> Option<&'static HelloKeyStore<WindowsHello>> {
    STORE.get()
}

impl OsKeyStore for HelloKeyStore<WindowsHello> {
    fn kind(&self) -> OsKeyStoreKind {
        OsKeyStoreKind::WindowsHello
    }

    /// Whether Hello is set up for this user, asked without a prompt.
    fn is_available(&self) -> bool {
        hello::is_supported().unwrap_or_else(|e| {
            log::warn!("Windows Hello: cannot tell whether it is set up: {e:?}");
            false
        })
    }

    fn store(&self, kek: &[u8; 32]) -> Result<(), String> {
        HelloKeyStore::store(self, kek)
    }

    fn retrieve(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError> {
        HelloKeyStore::retrieve(self)
    }

    fn remove(&self) -> Result<(), String> {
        HelloKeyStore::remove(self)
    }
}

//! Windows Hello through WinRT `KeyCredentialManager`: a named key per user
//! that signs only after the Hello prompt (PIN, face or fingerprint).
//!
//! What gets signed, and what is derived from the signature, is in
//! `commands::hello_kek`.
//!
//! Every function blocks, [`create_if_missing`] and [`sign`] until the user has
//! answered the prompt. The work runs on its own thread in the multithreaded
//! apartment: waiting for a WinRT operation on a UI thread would deadlock.

use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::OnceLock;
use std::time::Duration;

use ::windows::core::{w, Array, HSTRING, PCWSTR};
use ::windows::Security::Credentials::{
    KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
};
use ::windows::Security::Cryptography::CryptographicBuffer;
use ::windows::Storage::Streams::IBuffer;
use ::windows::Win32::System::Com::CoIncrementMTAUsage;
use ::windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, SetForegroundWindow,
};
use zeroize::Zeroizing;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloError {
    /// The user closed the prompt, or chose the password instead.
    Cancelled,
    /// Hello is set up and has no credential of this name.
    NotFound,
    /// Hello is not set up, or Windows cannot say. The key store must map it to
    /// `OsKekError::Unavailable`, never to `NotFound`: that one makes the engine
    /// self-heal, which drops the boot file's os_kek wrap.
    NotSetUp,
    Other(String),
}

impl From<::windows::core::Error> for HelloError {
    fn from(e: ::windows::core::Error) -> Self {
        Self::Other(format!("Windows Hello: {e}"))
    }
}

pub struct SignedChallenge {
    /// The credential's public key: X.509 SubjectPublicKeyInfo, DER.
    pub public_key: Vec<u8>,
    pub signature: Zeroizing<Vec<u8>>,
}

/// Whether Windows Hello is set up for this user (a PIN at least).
pub fn is_supported() -> Result<bool, HelloError> {
    on_mta_thread(|| Ok(KeyCredentialManager::IsSupportedAsync()?.get()?))
}

/// Creates the credential, with a prompt. An existing one is kept without a
/// prompt: replacing it would orphan every blob wrapped under it.
///
/// WARNING: whoever made the existing one is unknown. Another program of the
/// user could have created it first. Whether enabling must replace it instead
/// is an open point for the owner.
// TODO(later): decide with "STOP 2", point 9, in
// `docs/plans/2026-12-03-windows-desktop/README.md` (Windows plan 6.2).
pub fn create_if_missing(name: &str) -> Result<(), HelloError> {
    on_mta_thread(|| {
        let name = HSTRING::from(name);
        let opened = KeyCredentialManager::OpenAsync(&name)?.get()?;
        match check(opened.Status()?) {
            Err(HelloError::NotFound) => {}
            other => return other,
        }
        let created = with_prompt_in_front(|| {
            KeyCredentialManager::RequestCreateAsync(
                &name,
                KeyCredentialCreationOption::FailIfExists,
            )?
            .get()
        })?;
        check(created.Status()?)
    })
}

/// Signs `challenge` with the credential, with a prompt.
pub fn sign(name: &str, challenge: &[u8]) -> Result<SignedChallenge, HelloError> {
    on_mta_thread(|| {
        let opened = KeyCredentialManager::OpenAsync(&HSTRING::from(name))?.get()?;
        check(opened.Status()?)?;
        let credential = opened.Credential()?;
        let public_key = bytes(&credential.RetrievePublicKeyWithDefaultBlobType()?)?;

        let data = CryptographicBuffer::CreateFromByteArray(challenge)?;
        let signed = with_prompt_in_front(|| credential.RequestSignAsync(&data)?.get())?;
        check(signed.Status()?)?;
        Ok(SignedChallenge {
            public_key,
            signature: Zeroizing::new(bytes(&signed.Result()?)?),
        })
    })
}

/// Deletes the credential, without a prompt. A missing one is not an error, nor
/// is Hello not being set up: there is nothing to delete then.
pub fn delete(name: &str) -> Result<(), HelloError> {
    on_mta_thread(|| {
        let name = HSTRING::from(name);
        let opened = KeyCredentialManager::OpenAsync(&name)?.get()?;
        match check(opened.Status()?) {
            Err(HelloError::NotFound | HelloError::NotSetUp) => Ok(()),
            Err(e) => Err(e),
            Ok(()) => Ok(KeyCredentialManager::DeleteAsync(&name)?.get()?),
        }
    })
}

fn check(status: KeyCredentialStatus) -> Result<(), HelloError> {
    match status {
        KeyCredentialStatus::Success => Ok(()),
        KeyCredentialStatus::UserCanceled | KeyCredentialStatus::UserPrefersPassword => {
            Err(HelloError::Cancelled)
        }
        // Windows gives the same answer while Hello is not set up.
        KeyCredentialStatus::NotFound => {
            match KeyCredentialManager::IsSupportedAsync().and_then(|answer| answer.get()) {
                Ok(true) => Err(HelloError::NotFound),
                _ => Err(HelloError::NotSetUp),
            }
        }
        other => Err(HelloError::Other(format!(
            "Windows Hello: credential status {}",
            other.0
        ))),
    }
}

// TODO(later): see docs/LATER.md ("Windows plan — Phase 5 notes"): the WinRT
// buffer behind the signature is not wiped, only our copy.
fn bytes(buffer: &IBuffer) -> Result<Vec<u8>, HelloError> {
    let mut array = Array::<u8>::new();
    CryptographicBuffer::CopyToByteArray(buffer, &mut array)?;
    Ok(array.to_vec())
}

/// A thread that joins no apartment itself runs in the process-wide
/// multithreaded one, which is kept alive for good. Entering and leaving it per
/// call instead would crash: the `windows` crate caches the WinRT factories,
/// and they die with the last thread that leaves.
fn on_mta_thread<T: Send>(
    work: impl FnOnce() -> Result<T, HelloError> + Send,
) -> Result<T, HelloError> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                static MTA: OnceLock<::windows::core::Result<()>> = OnceLock::new();
                // SAFETY: no precondition. The usage count is never given back.
                MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }.map(|_| ()))
                    .clone()?;
                work()
            })
            .join()
            .unwrap_or_else(|_| {
                Err(HelloError::Other(
                    "Windows Hello: the request thread panicked".to_string(),
                ))
            })
    })
}

/// Runs `request` and brings its prompt to the front once.
///
/// The prompt belongs to a system process and, for a desktop app, can open
/// behind the app's window. The window-handle interop that would tie the two
/// together is not in the `windows` crate, so look for the prompt's window.
// TODO(later): see docs/LATER.md ("Windows plan — Phase 5 notes"): check
// which process owns the window.
fn with_prompt_in_front<T>(
    request: impl FnOnce() -> ::windows::core::Result<T>,
) -> ::windows::core::Result<T> {
    const PROMPT_CLASS: PCWSTR = w!("Credential Dialog Xaml Host");

    std::thread::scope(|scope| {
        // Dropped when `request` is over, also by a panic: that ends the loop.
        let (_running, over) = channel::<()>();
        scope.spawn(move || {
            while over.recv_timeout(Duration::from_millis(100)) == Err(RecvTimeoutError::Timeout) {
                // SAFETY: plain window calls. A window that closed meanwhile
                // makes them fail, nothing more.
                unsafe {
                    let Ok(prompt) = FindWindowW(PROMPT_CLASS, None) else {
                        continue;
                    };
                    if GetForegroundWindow() == prompt || SetForegroundWindow(prompt).as_bool() {
                        break;
                    }
                }
            }
        });
        request()
    })
}

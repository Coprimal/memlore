//! Windows Hello through WinRT `KeyCredentialManager`: a named key per user
//! that signs only after the Hello prompt (PIN, face or fingerprint).
//!
//! What gets signed, and what is derived from the signature, is in
//! `commands::hello_kek`.
//!
//! Every function blocks, [`create`] and [`sign`] until the user has answered the
//! prompt. The work runs on its own thread in the multithreaded apartment:
//! waiting for a WinRT operation on a UI thread would deadlock.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::OnceLock;
use std::time::Duration;

use ::windows::core::{w, Array, Interface, HSTRING, PCWSTR};
use ::windows::Security::Credentials::{
    KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
};
use ::windows::Security::Cryptography::CryptographicBuffer;
use ::windows::Storage::Streams::IBuffer;
use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::System::Com::CoIncrementMTAUsage;
use ::windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use ::windows::Win32::System::WinRT::IBufferByteAccess;
use ::windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use zeroize::{Zeroize, Zeroizing};

pub use crate::os_key_store::hello::{HelloError, SignedChallenge};

impl From<::windows::core::Error> for HelloError {
    fn from(e: ::windows::core::Error) -> Self {
        Self::Other(format!("Windows Hello: {e}"))
    }
}

/// Whether Windows Hello is set up for this user (a PIN at least).
pub fn is_supported() -> Result<bool, HelloError> {
    on_mta_thread(|| Ok(KeyCredentialManager::IsSupportedAsync()?.get()?))
}

/// Creates the credential, with a prompt. An existing one is replaced, which
/// orphans every blob wrapped under it: another program of the user could have
/// made it. Returns the public key, like [`SignedChallenge::public_key`].
pub fn create(name: &str) -> Result<Vec<u8>, HelloError> {
    on_mta_thread(|| {
        let created = with_prompt_in_front(|| {
            KeyCredentialManager::RequestCreateAsync(
                &HSTRING::from(name),
                KeyCredentialCreationOption::ReplaceExisting,
            )?
            .get()
        })?;
        check(created.Status()?)?;
        bytes(
            &created
                .Credential()?
                .RetrievePublicKeyWithDefaultBlobType()?,
        )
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
        let buffer = signed.Result()?;
        let signature = bytes(&buffer).map(Zeroizing::new);
        if let Err(e) = wipe(&buffer) {
            log::warn!("Windows Hello: the signature buffer was not wiped: {e}");
        }
        Ok(SignedChallenge {
            public_key,
            signature: signature?,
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

fn bytes(buffer: &IBuffer) -> Result<Vec<u8>, HelloError> {
    let mut array = Array::<u8>::new();
    CryptographicBuffer::CopyToByteArray(buffer, &mut array)?;
    let copy = array.to_vec();
    array.zeroize();
    Ok(copy)
}

/// Overwrites the bytes behind a WinRT buffer that nothing else uses. Copies that
/// Windows made on the way to us are out of reach.
fn wipe(buffer: &IBuffer) -> ::windows::core::Result<()> {
    let len = buffer.Length()? as usize;
    // SAFETY: `Buffer` gives the start of the buffer's memory, which holds at
    // least `Length` bytes and lives as long as `buffer`.
    unsafe {
        let data = buffer.cast::<IBufferByteAccess>()?.Buffer()?;
        if !data.is_null() {
            std::slice::from_raw_parts_mut(data, len).zeroize();
        }
    }
    Ok(())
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
fn with_prompt_in_front<T>(
    request: impl FnOnce() -> ::windows::core::Result<T>,
) -> ::windows::core::Result<T> {
    std::thread::scope(|scope| {
        // Dropped when `request` is over, also by a panic: that ends the loop.
        let (_running, over) = channel::<()>();
        scope.spawn(move || {
            while over.recv_timeout(Duration::from_millis(100)) == Err(RecvTimeoutError::Timeout) {
                let Some(prompt) = prompt_window() else {
                    continue;
                };
                // SAFETY: plain window calls. A window that closed meanwhile
                // makes them fail, nothing more.
                if unsafe {
                    GetForegroundWindow() == prompt || SetForegroundWindow(prompt).as_bool()
                } {
                    break;
                }
            }
        });
        request()
    })
}

/// The window of the open Hello prompt. Any program can name a window class like
/// this one, so only a window of a program in `System32` counts.
fn prompt_window() -> Option<HWND> {
    const PROMPT_CLASS: PCWSTR = w!("Credential Dialog Xaml Host");

    let mut previous = None;
    // Bounded, because windows come and go between two calls.
    for _ in 0..16 {
        // SAFETY: a plain window call. It fails after the last match, and when
        // `previous` has closed.
        let window = unsafe { FindWindowExW(None, previous, PROMPT_CLASS, None) }.ok()?;
        if runs_from_system32(window) {
            return Some(window);
        }
        previous = Some(window);
    }
    None
}

fn runs_from_system32(window: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer, and stays 0 for a closed window.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    // SAFETY: plain call; a null result is checked below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    // SAFETY: `process` is a fresh handle owned (and closed) only here.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: `path` holds `len` UTF-16 units; Windows sets `len` to the length.
    let found = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            path.as_mut_ptr(),
            &mut len,
        )
    };
    if found == 0 {
        return false;
    }
    let program = PathBuf::from(OsString::from_wide(&path[..len as usize]));
    let mut dir = [0u16; 1024];
    // Not `%SystemRoot%`: whoever starts Memlore can set that.
    // SAFETY: plain call. It returns 0 on failure, and the size it needs when
    // `dir` is too small.
    let len = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
    let Some(system32) = dir.get(..len).filter(|dir| !dir.is_empty()) else {
        return false;
    };
    program.parent().is_some_and(|dir| {
        dir.as_os_str()
            .eq_ignore_ascii_case(OsString::from_wide(system32))
    })
}

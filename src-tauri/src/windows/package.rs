//! Package identity: the Microsoft Store build (MSIX) has one, the NSIS install
//! does not. A process can also run with the identity of somebody else's package
//! (started inside it), which says nothing about how Memlore was installed.

use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
};
use windows_sys::Win32::Storage::Packaging::Appx::{
    GetCurrentPackageFamilyName, GetCurrentPackageFullName, GetCurrentPackagePath,
};

use crate::commands::packaging::{classify, PackageContext};

/// Whether this process runs from Memlore's own installed package.
///
/// The package is ours when it holds the running executable. That needs no
/// package name, which differs between the Store and a sideloaded test build.
pub fn context() -> PackageContext {
    let mut len = 0;
    // SAFETY: a null buffer with length 0 asks for the length only.
    let rc = unsafe { GetCurrentPackageFullName(&mut len, null_mut()) };
    classify(rc != APPMODEL_ERROR_NO_PACKAGE, holds_this_exe)
}

/// `<package name>_<publisher id>` of Memlore's own package, or `None`.
pub fn package_family_name() -> Option<String> {
    if context() != PackageContext::Own {
        return None;
    }
    read_string(|len, buf| {
        // SAFETY: `read_string` passes a buffer of `len` units, or null and 0.
        unsafe { GetCurrentPackageFamilyName(len, buf) }
    })
}

/// `None` when Windows does not say.
fn holds_this_exe() -> Option<bool> {
    let package = PathBuf::from(read_string(|len, buf| {
        // SAFETY: `read_string` passes a buffer of `len` units, or null and 0.
        unsafe { GetCurrentPackagePath(len, buf) }
    })?);
    let exe = std::env::current_exe().ok()?;
    if exe.starts_with(&package) {
        return Some(true);
    }
    // One of the two can go through a link, or differ in case.
    Some(
        exe.canonicalize()
            .ok()?
            .starts_with(package.canonicalize().ok()?),
    )
}

/// Call a Windows function that reports the length it needs, then fills a buffer.
fn read_string(call: impl Fn(&mut u32, *mut u16) -> u32) -> Option<String> {
    let mut len = 0;
    if call(&mut len, null_mut()) != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    let mut text = vec![0u16; len as usize];
    if call(&mut len, text.as_mut_ptr()) != ERROR_SUCCESS {
        return None;
    }
    // `len` counts the terminating NUL.
    text.truncate((len as usize).saturating_sub(1));
    String::from_utf16(&text).ok()
}

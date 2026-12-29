//! Package identity: the Microsoft Store build (MSIX) has one, the NSIS install
//! does not.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
};
use windows_sys::Win32::Storage::Packaging::Appx::{
    GetCurrentPackageFamilyName, GetCurrentPackageFullName,
};

/// Whether this process runs from an installed package. An unexpected answer
/// counts as packaged: only "no package" is proof of the NSIS context.
// TODO(later): see docs/LATER.md ("Windows plan — Phase 5 notes"): any package
// counts, not only Memlore's.
pub fn is_packaged() -> bool {
    let mut len = 0;
    // SAFETY: a null buffer with length 0 asks for the length only.
    let rc = unsafe { GetCurrentPackageFullName(&mut len, null_mut()) };
    rc != APPMODEL_ERROR_NO_PACKAGE
}

/// `<package name>_<publisher id>`, or `None` when unpackaged.
pub fn package_family_name() -> Option<String> {
    let mut len = 0;
    // SAFETY: a null buffer with length 0 asks for the length only.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, null_mut()) };
    if rc != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    let mut name = vec![0u16; len as usize];
    // SAFETY: `name` holds `len` UTF-16 units, the length Windows asked for.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, name.as_mut_ptr()) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    // `len` counts the terminating NUL.
    name.truncate((len as usize).saturating_sub(1));
    String::from_utf16(&name).ok()
}

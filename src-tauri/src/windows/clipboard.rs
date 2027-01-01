//! Windows keeps a history of what is copied (Win+V) and can send it to the
//! user's other devices. A copied secret must not end up there.

use std::{slice, thread, time::Duration};

use ::windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND},
            Ole::CF_UNICODETEXT,
        },
    },
};
use tauri::WebviewWindow;
use zeroize::{Zeroize, Zeroizing};

/// Formats that Windows looks for in a copy. The first alone keeps it out of the
/// history and off other devices, whatever its data; a zero in the other two says
/// the same for each. Microsoft: "Clipboard Formats", section "Cloud Clipboard and
/// Clipboard History Formats".
const KEEP_OUT: [PCWSTR; 3] = [
    w!("ExcludeClipboardContentFromMonitorProcessing"),
    w!("CanIncludeInClipboardHistory"),
    w!("CanUploadToCloudClipboard"),
];

/// Copies a secret without leaving it in the clipboard history. The page calls it
/// through `copySecret` (`src/lib/copySecret.ts`).
#[tauri::command]
pub fn copy_without_history(
    window: WebviewWindow,
    text: String,
) -> std::result::Result<(), String> {
    let text = Zeroizing::new(text);
    let owner = window.hwnd().map_err(|e| e.to_string())?;
    copy(owner, &text).map_err(|e| format!("clipboard: {e}"))
}

fn copy(owner: HWND, text: &str) -> Result<()> {
    let _open = open_clipboard(owner)?;
    // SAFETY: the clipboard is open until `_open` is dropped.
    unsafe {
        EmptyClipboard()?;
        // Before the text: if one of them fails, no text is there.
        for name in KEEP_OUT {
            let format = RegisterClipboardFormatW(name);
            if format == 0 {
                return Err(Error::from_win32());
            }
            put(format, &0u32.to_le_bytes())?;
        }
        // Room for all of it at once: growing would leave parts of it behind.
        let mut utf16 = Zeroizing::new(Vec::with_capacity(2 * text.len() + 2));
        utf16.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        put(CF_UNICODETEXT.0.into(), &utf16)
    }
}

struct OpenedClipboard;

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: made only after `OpenClipboard` succeeded, on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Another program may have it open for a moment.
fn open_clipboard(owner: HWND) -> Result<OpenedClipboard> {
    let mut tries = 0;
    loop {
        // SAFETY: a live window of this process.
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => return Ok(OpenedClipboard),
            Err(e) if tries == 10 => return Err(e),
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
        tries += 1;
    }
}

/// # Safety
/// The clipboard must be open and emptied by this thread.
unsafe fn put(format: u32, bytes: &[u8]) -> Result<()> {
    let memory = GlobalAlloc(GHND, bytes.len())?;
    let done = with_memory(memory, bytes.len(), |target| target.copy_from_slice(bytes))
        // The clipboard owns the memory once this succeeds.
        .and_then(|()| SetClipboardData(format, Some(HANDLE(memory.0))).map(drop));
    if done.is_err() {
        let _ = with_memory(memory, bytes.len(), |target| target.zeroize());
        let _ = GlobalFree(Some(memory));
    }
    done
}

/// # Safety
/// `memory` must be ours, initialized and at least `len` bytes long.
unsafe fn with_memory(memory: HGLOBAL, len: usize, run: impl FnOnce(&mut [u8])) -> Result<()> {
    let target = GlobalLock(memory);
    if target.is_null() {
        return Err(Error::from_win32());
    }
    run(slice::from_raw_parts_mut(target.cast(), len));
    // An error here only says that the lock count is zero now.
    let _ = GlobalUnlock(memory);
    Ok(())
}

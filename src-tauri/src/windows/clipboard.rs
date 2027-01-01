//! Windows keeps a history of what is copied (Win+V) and can send it to the
//! user's other devices. A copied secret must not end up there.

use std::{thread, time::Duration};

use ::windows::{
    core::{w, Error, Result, PCWSTR},
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
            Ole::CF_UNICODETEXT,
        },
    },
};
use tauri::WebviewWindow;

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
        let text: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        put(CF_UNICODETEXT.0.into(), &text)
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
    let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
    let target = GlobalLock(memory);
    let done = if target.is_null() {
        Err(Error::from_win32())
    } else {
        target
            .cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        // An error here only says that the lock count is zero now.
        let _ = GlobalUnlock(memory);
        // The clipboard owns the memory from here on.
        SetClipboardData(format, Some(HANDLE(memory.0))).map(drop)
    };
    if done.is_err() {
        let _ = GlobalFree(Some(memory));
    }
    done
}

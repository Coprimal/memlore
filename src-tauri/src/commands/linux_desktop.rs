//! Linux replacements for two calls of Tauri plugins that do not work there:
//! `sendNotification` and the autostart plugin's `enable`. The other OSes use
//! the plugins. Also ends WebKit's web process when the app quits, loads the
//! page again when that process crashes, and reads the pictures on the
//! clipboard, which WebKitGTK keeps from the page.
//!
//! TODO(later): remove the two replacements once the app is on Tauri 2.12 or newer,
//! with `tauri-plugin-notification` and `tauri-plugin-autostart` 2.7 or newer,
//! which fix them (docs/LATER.md, "Linux plan — Phase 7b notes").

use crate::commands::media::PickImageResult;
use crate::AppState;
use tauri::{AppHandle, Runtime, State};

/// Shows a desktop notification.
///
/// The plugin closes its D-Bus connection right after sending, and GNOME Shell
/// then removes the notification. This one stays until Memlore quits.
#[tauri::command]
pub async fn show_linux_notification(title: String, body: String) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        notification::show(&title, &body)
            .await
            .map_err(|e| format!("notification: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (title, body);
        Err("only for Linux".to_string())
    }
}

/// Turns start at login on, with the entry the plugin would write, but its path
/// quoted. The plugin reads and deletes the same file.
#[tauri::command]
pub async fn enable_linux_autostart(app: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        write_autostart_entry(&app).map_err(|e| format!("autostart: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Err("only for Linux".to_string())
    }
}

/// `failed` counts the pictures that were there but could not be read or kept.
#[derive(serde::Serialize)]
pub struct ClipboardPictures {
    saved: Vec<PickImageResult>,
    failed: usize,
}

/// Saves the pictures on the clipboard, or the picture files copied in a file
/// manager, as media of the entry. None there: nothing saved, nothing failed.
///
/// On macOS and Windows the page gets them with the paste event. WebKitGTK gives
/// a page neither files nor pictures (`DataTransfer::allowsFileAccess`,
/// webkit.org/b/271957), and its own paste shows the picture at an address that
/// dies with the page.
#[tauri::command]
pub async fn save_clipboard_pictures(
    app: AppHandle,
    state: State<'_, AppState>,
    entry_id: String,
    insertion_mode: String,
) -> Result<ClipboardPictures, String> {
    #[cfg(target_os = "linux")]
    {
        let (pictures, unreadable) = clipboard::pictures(&app).await?;
        let found = pictures.len();
        let saved = crate::commands::media::save_picked_photos_inner(
            &app,
            &state,
            &entry_id,
            pictures,
            &insertion_mode,
        )
        .await?;
        let failed = unreadable + found - saved.len();
        Ok(ClipboardPictures { saved, failed })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (app, state, entry_id, insertion_mode);
        Err("only for Linux".to_string())
    }
}

/// Kills WebKit's web process as soon as its webview is destroyed. Call it once
/// at setup, when the windows exist. Does nothing off Linux.
///
/// Left alone, that process returns from `main` and runs the exit handlers of
/// its libraries (Mesa) while WebKit's GPU threads still end: about one quit in
/// five crashed there, with a crash dialog from the system. SIGKILL skips those
/// handlers. Keep it on `destroy`: at `CloseRequested` the page still has to
/// save its state.
pub(crate) fn kill_web_process_on_destroy<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::WidgetExt;
        use tauri::Manager;
        use webkit2gtk::WebViewExt;

        for window in app.webview_windows().values() {
            let hooked = window.with_webview(|webview| {
                webview
                    .inner()
                    .connect_destroy(|view| view.terminate_web_process());
            });
            if let Err(e) = hooked {
                log::warn!("quit: no hook on the webview: {e}");
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

/// The same for an exit that destroys no webview (restart, uninstall). Call it
/// on the main thread, right before the process ends: only there does
/// `with_webview` run at once instead of queueing. Does nothing off Linux, and
/// for windows that are gone already.
pub(crate) fn kill_web_process_for_quit<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "linux")]
    {
        use tauri::Manager;
        use webkit2gtk::WebViewExt;

        for window in app.webview_windows().values() {
            let _ = window.with_webview(|webview| webview.inner().terminate_web_process());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

/// Loads the page again when WebKit's web process crashed: WebKitGTK leaves the
/// window blank, and its close button dead, because Tauri waits for the page to
/// answer a close request. Quits when it crashes again soon after. Call it once
/// at setup, when the windows exist. Does nothing off Linux.
///
/// Locks the vault first: the key is in this process, a page locks when it goes
/// away, and a crashed one cannot. The new page would find the vault open.
pub(crate) fn reload_after_web_process_crash<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "linux")]
    {
        use std::cell::Cell;
        use std::time::{Duration, Instant};

        use gtk::prelude::WidgetExt;
        use tauri::Manager;
        use webkit2gtk::{WebProcessTerminationReason, WebViewExt};

        const CRASH_LOOP: Duration = Duration::from_secs(15);

        for window in app.webview_windows().values() {
            let app = app.clone();
            let hooked = window.with_webview(move |webview| {
                let last_reload = Cell::new(None::<Instant>);
                webview
                    .inner()
                    .connect_web_process_terminated(move |view, reason| {
                        // Our own `terminate_web_process` at quit.
                        if reason == WebProcessTerminationReason::TerminatedByApi {
                            return;
                        }
                        let key_state = app.state::<crate::EncryptionKeyState>();
                        if let Err(e) = crate::commands::crypto::lock_vault(&app, &key_state) {
                            log::error!("no lock after a crash of the web process, quitting: {e}");
                            app.exit(0);
                            return;
                        }
                        // Its session id is lost: nothing else could end it, and
                        // the microphone would stay taken.
                        app.state::<crate::commands::audio::Recorder>().discard();
                        let now = Instant::now();
                        let last = last_reload.replace(Some(now));
                        if last.is_some_and(|at| now.duration_since(at) < CRASH_LOOP) {
                            log::error!("the web process ended again ({reason:?}), quitting");
                            app.exit(0);
                            return;
                        }
                        log::error!("the web process ended ({reason:?}), loading the page again");
                        // Once WebKit is done with the end of the old process.
                        let view = view.clone();
                        gtk::glib::idle_add_local_once(move || {
                            // Out of its window: a quit has destroyed it meanwhile,
                            // and a load would start a new web process.
                            if view.parent().is_some() && !view.in_destruction() {
                                view.reload();
                            }
                        });
                    });
            });
            if let Err(e) = hooked {
                log::warn!("no hook for a crash of the web process: {e}");
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}

/// Whether the address of the session bus can be read. The single-instance
/// plugin panics at start when it cannot (`DBUS_SESSION_BUS_ADDRESS` is set to
/// nothing or to no address), and Memlore must start without the guard then.
/// With an address but no bus behind it the plugin does nothing, by itself.
#[cfg(target_os = "linux")]
pub(crate) fn has_session_bus_address() -> bool {
    zbus::connection::Builder::session().is_ok()
}

#[cfg(target_os = "linux")]
mod notification {
    use std::collections::HashMap;
    use std::time::Duration;

    use tokio::sync::Mutex;
    use zbus::{zvariant::Value, Connection};

    const SERVICE: &str = "org.freedesktop.Notifications";
    const CALL_TIMEOUT: Duration = Duration::from_secs(25);
    const MAX_TITLE_CHARS: usize = 200;
    const MAX_BODY_CHARS: usize = 1000;

    /// Kept until the app quits: see `show_linux_notification`.
    static CONNECTION: Mutex<Option<Connection>> = Mutex::const_new(None);

    pub(super) async fn show(title: &str, body: &str) -> zbus::Result<()> {
        let title = &clean(title, MAX_TITLE_CHARS);
        let body = &clean(body, MAX_BODY_CHARS);
        let mut connection = CONNECTION.lock().await;
        if let Some(open) = connection.as_ref() {
            match send(open, title, body).await {
                // The session bus may have restarted: once more, with a new connection.
                Err(e) if is_broken(&e) => log::warn!("notification: connecting again: {e}"),
                result => return result,
            }
        }
        let new = zbus::connection::Builder::session()?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .await?;
        send(connection.insert(new), title, body).await
    }

    /// Whether the connection itself is gone. After any other error it stays: a
    /// new one would make GNOME Shell remove the earlier notifications, and after
    /// a timeout the notification may show already.
    fn is_broken(error: &zbus::Error) -> bool {
        matches!(error, zbus::Error::InputOutput(e) if e.kind() != std::io::ErrorKind::TimedOut)
    }

    /// Without control characters, except line breaks: at a NUL the bus closes
    /// the connection.
    fn clean(text: &str, max_chars: usize) -> String {
        text.chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .take(max_chars)
            .collect()
    }

    /// The same call as the plugin makes.
    async fn send(connection: &Connection, title: &str, body: &str) -> zbus::Result<()> {
        let exe = std::env::current_exe()?;
        // Both the application's name and its icon's.
        let name = exe.file_name().unwrap_or_default().to_string_lossy();
        let replaces_none = 0u32;
        let default_timeout = -1i32;
        connection
            .call_method(
                Some(SERVICE),
                "/org/freedesktop/Notifications",
                Some(SERVICE),
                "Notify",
                &(
                    &*name,
                    replaces_none,
                    &*name,
                    title,
                    body,
                    Vec::<&str>::new(),
                    HashMap::<&str, Value>::new(),
                    default_timeout,
                ),
            )
            .await?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod clipboard {
    use std::path::PathBuf;
    use std::time::Duration;

    use gtk::{gdk, glib, SelectionData};
    use tauri::AppHandle;

    use crate::commands::media::{
        pasted_image_ext, read_picked_file, LIBRARY_PHOTO_EXTENSIONS, MAX_LIBRARY_PHOTO_READ_BYTES,
        MAX_PHOTO_SELECTION,
    };

    /// The program that owns the clipboard sends the data, and it may hang.
    const READ_TIMEOUT: Duration = Duration::from_secs(30);

    /// `(file name, bytes)` of each picture, and how many could not be read.
    /// Copied files come before picture data, which is then only a rendering of them.
    pub(super) async fn pictures(
        app: &AppHandle,
    ) -> Result<(Vec<(String, Vec<u8>)>, usize), String> {
        let offered: Vec<String> = read(app, "TARGETS", |data| {
            let targets = data.targets().unwrap_or_default();
            targets.iter().map(|t| t.name().to_string()).collect()
        })
        .await?;

        if offered.iter().any(|t| t == "text/uri-list") {
            let uris = read(app, "text/uri-list", |data| data.uris()).await?;
            let files: Vec<PathBuf> = uris
                .iter()
                .filter_map(|uri| glib::filename_from_uri(uri).ok())
                .map(|(path, _host)| path)
                .filter(|path| is_picture(path))
                .collect();
            if !files.is_empty() {
                return Ok(read_files(&files));
            }
        }

        let mime = match super::picture_type(&offered) {
            None => return Ok((Vec::new(), 0)),
            Some(None) => return Ok((Vec::new(), 1)),
            Some(Some(mime)) => mime,
        };
        let bytes = read(app, mime, |data| {
            // -1 when the owner did not answer.
            if data.length() > 0 {
                data.data()
            } else {
                Vec::new()
            }
        })
        .await?;
        let ext = pasted_image_ext(mime, &bytes);
        // Bytes that are not the HEIC they claim to be would be stored as a PNG.
        if bytes.is_empty() || (mime.starts_with("image/hei") && ext != "heic") {
            return Ok((Vec::new(), 1));
        }
        Ok((vec![(format!("clipboard.{ext}"), bytes)], 0))
    }

    fn is_picture(path: &std::path::Path) -> bool {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                LIBRARY_PHOTO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
            })
    }

    fn read_files(files: &[PathBuf]) -> (Vec<(String, Vec<u8>)>, usize) {
        let mut pictures = Vec::new();
        for path in files.iter().take(MAX_PHOTO_SELECTION) {
            match read_picked_file(path, MAX_LIBRARY_PHOTO_READ_BYTES) {
                Ok(Some(bytes)) if !bytes.is_empty() => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    pictures.push((name.into_owned(), bytes));
                }
                Ok(_) => log::warn!("clipboard: a picture file is empty or too large"),
                Err(e) => log::warn!("clipboard: a picture file could not be read: {e}"),
            }
        }
        let failed = files.len() - pictures.len();
        (pictures, failed)
    }

    /// Asks the clipboard for `target` and hands the answer to `take`. GTK works on
    /// the main thread only; the answer comes from its event loop, which keeps running.
    async fn read<T: Send + 'static>(
        app: &AppHandle,
        target: &'static str,
        take: fn(&SelectionData) -> T,
    ) -> Result<T, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).request_contents(
                &gdk::Atom::intern(target),
                move |_, data| {
                    let _ = tx.send(take(data));
                },
            );
        })
        .map_err(|e| e.to_string())?;
        tokio::time::timeout(READ_TIMEOUT, rx)
            .await
            .map_err(|_| "the clipboard did not answer".to_string())?
            .map_err(|_| "the clipboard could not be read".to_string())
    }
}

/// The type to ask the clipboard for, of the ones it offers: `None` without a
/// picture, `Some(None)` when every picture type there is one Memlore cannot store.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn picture_type(offered: &[String]) -> Option<Option<&'static str>> {
    const STORED: [&str; 7] = [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/bmp",
        "image/heic",
        "image/heif",
    ];
    let stored = STORED.into_iter().find(|t| offered.iter().any(|o| o == t));
    (stored.is_some() || offered.iter().any(|o| o.starts_with("image/"))).then_some(stored)
}

#[cfg(target_os = "linux")]
fn write_autostart_entry(app: &AppHandle) -> Result<(), String> {
    use std::io::Write;
    use tauri::Manager;

    // `$APPIMAGE` of another AppImage, whose terminal started this app, is not ours.
    let program = match app.env().appimage {
        Some(file) if crate::child_env::in_appimage() => std::path::PathBuf::from(file),
        _ => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let exec = exec_line(&program).ok_or("this path of the app cannot start at login")?;
    let name = &app.package_info().name;
    let dir = app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())?
        .join(".config/autostart");
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name={name}\n\
         Comment={name} startup script\n\
         {exec}\n\
         StartupNotify=false\n\
         Terminal=false\n"
    );
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Renamed into place: never half an entry, and a symlink there is replaced.
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
    file.write_all(entry.as_bytes())
        .map_err(|e| e.to_string())?;
    file.persist(dir.join(format!("{name}.desktop")))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The `Exec` line that starts `program`, by the rules of the Desktop Entry
/// Specification: a quoted argument, then the escapes of a string value.
///
/// `None` for a path that an entry cannot hold, or that is not there or not ours
/// at the next login: a relative one, one in the folder an AppImage is mounted
/// at or unpacked to while it runs, and one in a folder that all accounts share.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn exec_line(program: &std::path::Path) -> Option<String> {
    let unpacked = |c: std::path::Component| {
        c.as_os_str()
            .as_encoded_bytes()
            .starts_with(b"appimage_extracted_")
    };
    if !program.is_absolute()
        || crate::child_env::in_mount(program)
        || program.components().any(unpacked)
        || ["/tmp", "/var/tmp", "/dev/shm"]
            .iter()
            .any(|shared| program.starts_with(shared))
    {
        return None;
    }
    let program = program
        .to_str()
        .filter(|path| !path.contains(char::is_control))?;
    let mut argument = String::new();
    for c in program.chars() {
        match c {
            '"' | '`' | '$' | '\\' => argument.extend(['\\', c]),
            '%' => argument.push_str("%%"),
            _ => argument.push(c),
        }
    }
    Some(format!("Exec=\"{}\"", argument.replace('\\', r"\\")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn clipboard_picture_type_prefers_what_can_be_stored() {
        for (offered, expected) in [
            (
                &["TARGETS", "image/tiff", "image/jpeg", "image/png"][..],
                Some(Some("image/png")),
            ),
            (&["image/heic", "text/plain"], Some(Some("image/heic"))),
            (&["image/tiff", "image/svg+xml"], Some(None)),
            (&["TARGETS", "UTF8_STRING", "text/html"], None),
        ] {
            let offered: Vec<String> = offered.iter().map(|t| t.to_string()).collect();
            assert_eq!(picture_type(&offered), expected, "{offered:?}");
        }
    }

    #[test]
    fn autostart_exec_line_quotes_the_path() {
        for (program, expected) in [
            (
                "/home/me/My Apps/Memlore Dev.AppImage",
                Some(r#"Exec="/home/me/My Apps/Memlore Dev.AppImage""#),
            ),
            (r#"/a"b"#, Some(r#"Exec="/a\\"b""#)),
            ("/a`b", Some(r#"Exec="/a\\`b""#)),
            ("/a$b", Some(r#"Exec="/a\\$b""#)),
            (r"/a\b", Some(r#"Exec="/a\\\\b""#)),
            ("/100%/f", Some(r#"Exec="/100%%/f""#)),
            ("Memlore.AppImage", None),
            ("/home/me/tmp/.mount_MemlorAbC/usr/bin/memlore", None),
            ("/home/me/tmp/appimage_extracted_0a1b/usr/bin/memlore", None),
            ("/tmp/Memlore.AppImage", None),
            ("/var/tmp/Memlore.AppImage", None),
            ("/dev/shm/Memlore.AppImage", None),
        ] {
            assert_eq!(
                exec_line(std::path::Path::new(program)).as_deref(),
                expected,
                "{program}"
            );
        }
    }
}

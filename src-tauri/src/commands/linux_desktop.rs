//! Linux replacements for two calls of Tauri plugins that do not work there:
//! `sendNotification` and the autostart plugin's `enable`. The other OSes use
//! the plugins. Also ends WebKit's web process when the app quits.
//!
//! TODO(later): remove both commands once the app is on Tauri 2.12 or newer,
//! with `tauri-plugin-notification` and `tauri-plugin-autostart` 2.7 or newer,
//! which fix them (docs/LATER.md, "Linux plan — Phase 7b notes").

use tauri::{AppHandle, Runtime};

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

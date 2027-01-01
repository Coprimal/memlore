//! MCP socket lifecycle hooks (task 3.3).
//!
//! Start on toggle-ON and on first unlock. **Never** stop on lock — a
//! locked vault must still answer on the socket so a client (and the
//! Phase 4 `--mcp-stdio` bridge) sees "Memlore is locked" rather than
//! ECONNREFUSED / "Memlore is not running".
//!
//! Stop happens on toggle-OFF and on app exit only.

use std::path::PathBuf;

use rusqlite::Connection;

use crate::ai::provider::settings_keys;
use crate::db;
use crate::mcp::server::McpServerManager;

/// `true` only when the settings row is exactly `"true"`. Missing or any
/// other value is off — the toggle defaults off.
pub fn mcp_server_enabled(conn: &Connection) -> bool {
    db::get_setting(conn, settings_keys::MCP_SERVER_ENABLED)
        .ok()
        .flatten()
        .as_deref()
        == Some("true")
}

/// Unlock hook: if the setting is on, bind the socket. Returns whether
/// `ensure_running` was invoked. Does nothing when the setting is off.
///
/// Production unlock commands call [`spawn_maybe_start_mcp_on_unlock`]
/// (cannot hold a `Connection` across `.await`); this helper is the
/// testable form used by lifecycle tests.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn maybe_start_mcp_on_unlock(
    conn: &Connection,
    manager: &McpServerManager,
) -> Result<bool, String> {
    start_mcp_if_enabled(mcp_server_enabled(conn), manager).await
}

/// Shared start gate used by the unlock helper and the production spawn.
async fn start_mcp_if_enabled(enabled: bool, manager: &McpServerManager) -> Result<bool, String> {
    if enabled {
        manager.ensure_running().await?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Settings toggle hook. ON → `ensure_running`; OFF → `stop` (unlink +
/// abort live connections).
pub async fn on_mcp_feature_toggled(
    enabled: bool,
    manager: &McpServerManager,
) -> Result<(), String> {
    if enabled {
        manager.ensure_running().await
    } else {
        manager.stop().await
    }
}

/// Production toggle entry used by `set_ai_feature`. Awaits start/stop so
/// a bind failure surfaces on the Settings invoke.
pub async fn apply_mcp_feature_toggled<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    use tauri::Manager;
    let Some(manager) = app.try_state::<std::sync::Arc<McpServerManager>>() else {
        return Err("MCP server manager is not initialized".into());
    };
    on_mcp_feature_toggled(enabled, &manager).await
}

/// Production unlock entry. Reads `MCP_SERVER_ENABLED` from the already-
/// swapped vault and starts the manager when the setting is `"true"`.
/// Fire-and-forget so unlock is not blocked on bind.
pub fn spawn_maybe_start_mcp_on_unlock<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    let Some(manager) = app.try_state::<std::sync::Arc<McpServerManager>>() else {
        return;
    };
    let manager = std::sync::Arc::clone(&manager);
    let enabled = match app
        .state::<crate::AppState>()
        .with_conn(|conn| Ok(mcp_server_enabled(conn)))
    {
        Ok(v) => v,
        Err(e) => {
            log::warn!("mcp: could not read toggle on unlock: {e}");
            return;
        }
    };
    if !enabled {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = start_mcp_if_enabled(true, &manager).await {
            log::warn!("mcp: ensure_running on unlock failed: {e}");
            return;
        }
        // The user can turn the server off before the start above got its turn:
        // that stop found nothing to stop. An unreadable setting counts as off.
        let still_enabled = app
            .state::<crate::AppState>()
            .with_conn(|conn| Ok(mcp_server_enabled(conn)))
            .unwrap_or(false);
        if !still_enabled {
            if let Err(e) = manager.stop().await {
                log::warn!("mcp: stop after a late toggle failed: {e}");
            }
        }
    });
}

/// Whether an MCP client can start `appimage` after this app has quit: a file,
/// in no AppImage's mount, whose path can be copied as text. For display only.
/// What may be deleted is decided by `uninstall::is_safe_appimage_path`.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn can_be_shown(appimage: &std::path::Path) -> bool {
    use crate::child_env::in_mount;

    appimage.is_absolute()
        && appimage
            .to_str()
            .is_some_and(|path| !path.contains(char::is_control))
        && !in_mount(appimage)
        && appimage
            .canonicalize()
            .is_ok_and(|real| real.is_file() && !in_mount(&real))
}

/// Whether `appdir` is itself a mount, as in `uninstall::appimage_from_vars`.
/// The folder of an extracted AppImage is not, and there `$APPIMAGE` can be the
/// one of the terminal that started it.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn is_mount(appdir: &std::path::Path) -> bool {
    appdir.canonicalize().is_ok_and(|real| {
        real.file_name()
            .is_some_and(|name| crate::child_env::in_mount(name.as_ref()))
    })
}

/// The AppImage file this process runs from. `None` for a `.deb`, a dev run and
/// an extracted AppImage.
#[cfg(target_os = "linux")]
fn own_appimage() -> Option<std::path::PathBuf> {
    use tauri::utils::{config::BundleType, platform::bundle_type};

    // Every program started from an AppImage inherits its `$APPIMAGE`.
    if bundle_type() != Some(BundleType::AppImage) || !crate::child_env::in_appimage() {
        return None;
    }
    if !is_mount(std::env::var_os("APPDIR")?.as_ref()) {
        return None;
    }
    let file = std::path::PathBuf::from(std::env::var_os("APPIMAGE")?);
    can_be_shown(&file).then_some(file)
}

/// The program this process runs from: the running executable, never a hardcoded
/// `/Applications/…` path. An AppImage's executable is in a mount that is gone
/// once the app quits, so there it is the AppImage file.
fn connect_program() -> std::io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(file) = own_appimage() {
        return Ok(file);
    }
    std::env::current_exe()
}

/// The program an MCP client starts: this executable or, in the packaged
/// Windows build, its App Execution Alias. The packaged executable is in a
/// folder that other programs may not start from and that is renamed by every
/// update.
fn client_binary_path(
    packaged: bool,
    local_app_data: Option<PathBuf>,
    exe: Option<PathBuf>,
) -> Option<PathBuf> {
    if !packaged {
        return exe;
    }
    local_app_data.map(|dir| {
        dir.join("Microsoft")
            .join("WindowsApps")
            .join("memlore.exe")
    })
}

/// Snapshot for the `mcp_status` command. `binary_path` comes from
/// [`client_binary_path`] — never a hardcoded `/Applications/…` path.
pub fn mcp_status_snapshot(manager: &McpServerManager) -> McpStatus {
    let state = manager.state();
    McpStatus {
        running: matches!(state, crate::mcp::server::ServerState::Running),
        error: match state {
            crate::mcp::server::ServerState::Failed { message } => Some(message),
            _ => None,
        },
        socket_path: manager.socket_path().display().to_string(),
        binary_path: client_binary_path(
            crate::commands::packaging::is_packaged(),
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            connect_program().ok(),
        )
        .map(|p| p.display().to_string())
        .unwrap_or_default(),
        server_name: crate::app_identity::MCP_SERVER_NAME.to_string(),
    }
}

/// IPC shape of `mcp_status`. Camel-cased for the frontend wrapper.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    pub running: bool,
    /// Why the last start failed (e.g. the endpoint is already in use by
    /// another instance or, on Windows, a squatted pipe). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The socket path, or on Windows the pipe name (`\\.\pipe\…`).
    pub socket_path: String,
    pub binary_path: String,
    /// `mcpServers` key for the client config: `memlore` in production,
    /// `memlore-dev` in dev builds.
    pub server_name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use crate::mcp::server::ServerState;
    use crate::test_support::mock_app::mock_app;
    use crate::utils::encryption::{derive_encryption_key, SALT_SIZE};
    use crate::EncryptionKeyState;
    use std::path::PathBuf;

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrate");
        conn
    }

    fn temp_socket() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        #[cfg(unix)]
        let path = dir.path().join("mcp.sock");
        #[cfg(windows)]
        let path = crate::mcp::pipe_windows::test_pipe_name();
        (dir, path)
    }

    /// The socket file, or the Windows pipe name (never `Path::exists` on a
    /// pipe: opening it takes a server instance).
    fn endpoint_exists(path: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            path.exists()
        }
        #[cfg(windows)]
        {
            crate::mcp::pipe_windows::pipe_exists(path)
        }
    }

    /// After `stop`: the socket file is unlinked at once; a pipe name goes
    /// once the reactor has closed its last instance, so poll for it.
    async fn endpoint_gone(path: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            !path.exists()
        }
        #[cfg(windows)]
        {
            for _ in 0..100 {
                if !endpoint_exists(path) {
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            false
        }
    }

    fn manager_at(app: &tauri::App<tauri::test::MockRuntime>, path: PathBuf) -> McpServerManager {
        McpServerManager::with_socket_path(app.handle().clone(), path)
    }

    #[tokio::test]
    async fn enabling_mcp_server_starts_the_manager() {
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path.clone());
        assert_eq!(manager.state(), ServerState::Stopped);

        on_mcp_feature_toggled(true, &manager)
            .await
            .expect("toggle ON must start");

        assert_eq!(manager.state(), ServerState::Running);
        assert!(
            endpoint_exists(&path),
            "toggle ON must bind the socket at {}",
            path.display()
        );
        manager.stop().await.unwrap();
    }

    #[tokio::test]
    async fn disabling_mcp_server_stops_the_manager() {
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path.clone());
        on_mcp_feature_toggled(true, &manager).await.unwrap();
        assert_eq!(manager.state(), ServerState::Running);

        on_mcp_feature_toggled(false, &manager)
            .await
            .expect("toggle OFF must stop");

        assert_eq!(manager.state(), ServerState::Stopped);
        assert!(
            endpoint_gone(&path).await,
            "toggle OFF must unlink the socket, {} still exists",
            path.display()
        );
    }

    #[tokio::test]
    async fn unlock_with_setting_true_calls_ensure_running() {
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path.clone());
        let conn = setup_conn();
        db::set_setting(&conn, settings_keys::MCP_SERVER_ENABLED, "true").unwrap();

        let started = maybe_start_mcp_on_unlock(&conn, &manager)
            .await
            .expect("unlock start");

        assert!(started, "setting true must invoke ensure_running");
        assert_eq!(manager.state(), ServerState::Running);
        manager.stop().await.unwrap();
    }

    #[tokio::test]
    async fn unlock_with_setting_unset_or_false_does_not_start() {
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path);
        let conn = setup_conn();

        let started = maybe_start_mcp_on_unlock(&conn, &manager).await.unwrap();
        assert!(!started, "unset toggle must not start");
        assert_eq!(manager.state(), ServerState::Stopped);

        db::set_setting(&conn, settings_keys::MCP_SERVER_ENABLED, "false").unwrap();
        let started = maybe_start_mcp_on_unlock(&conn, &manager).await.unwrap();
        assert!(!started, "false toggle must not start");
        assert_eq!(manager.state(), ServerState::Stopped);
    }

    #[tokio::test]
    async fn lock_does_not_stop_the_running_manager() {
        // Production lock_encryption only clear_key + emit app:locked.
        // There is no MCP stop on that path (Decision 3). This test is the
        // regression: after a start, simulating lock leaves the socket up.
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path.clone());
        let conn = setup_conn();
        db::set_setting(&conn, settings_keys::MCP_SERVER_ENABLED, "true").unwrap();
        maybe_start_mcp_on_unlock(&conn, &manager).await.unwrap();
        assert_eq!(manager.state(), ServerState::Running);

        let ks = EncryptionKeyState::new();
        let key = derive_encryption_key("test-password-1234", &[9u8; SALT_SIZE]).unwrap();
        ks.set_key(key).unwrap();
        ks.clear_key().unwrap();

        assert_eq!(
            manager.state(),
            ServerState::Running,
            "lock (clear_key) must leave the MCP socket up"
        );
        assert!(
            endpoint_exists(&path),
            "lock must not unlink the socket, {} missing",
            path.display()
        );
        manager.stop().await.unwrap();
    }

    /// Users paste this path into their MCP client's config.
    #[test]
    fn packaged_build_hands_out_its_execution_alias() {
        let local = PathBuf::from("Local");
        let exe = PathBuf::from("memlore-exe");
        let path = |packaged, local| client_binary_path(packaged, local, Some(exe.clone()));

        assert_eq!(path(false, Some(local.clone())), Some(exe.clone()));
        assert_eq!(
            path(true, Some(local.clone())),
            Some(
                local
                    .join("Microsoft")
                    .join("WindowsApps")
                    .join("memlore.exe")
            )
        );
        assert_eq!(path(true, None), None, "no path beats one that cannot run");
    }

    #[cfg(unix)]
    #[test]
    fn only_a_lasting_appimage_path_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let link_to = |name: &str, target: &std::path::Path| {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            link
        };
        let appimage = file("My Apps/Memlore.AppImage");
        let mounted = file(".mount_MemlorAbC/usr/bin/memlore");

        for (what, path, shown) in [
            ("a file", appimage.clone(), true),
            ("a link to it", link_to("ok", &appimage), true),
            // Exists: tests run in the folder of the crate.
            ("a relative path", PathBuf::from("Cargo.toml"), false),
            ("a file in a mount", mounted.clone(), false),
            ("a link into a mount", link_to("bad", &mounted), false),
            ("a missing file", dir.path().join("gone.AppImage"), false),
            ("a folder", dir.path().to_path_buf(), false),
            ("a control character", file("a\nb.AppImage"), false),
        ] {
            assert_eq!(can_be_shown(&path), shown, "{what}: {path:?}");
        }

        assert!(is_mount(&dir.path().join(".mount_MemlorAbC")));
        for extracted in ["My Apps", ".mount_MemlorAbC/usr", "gone", ""] {
            assert!(!is_mount(&dir.path().join(extracted)), "{extracted:?}");
        }
    }

    #[tokio::test]
    async fn mcp_status_snapshot_uses_current_exe_and_manager_path() {
        let app = mock_app();
        let (_dir, path) = temp_socket();
        let manager = manager_at(&app, path.clone());

        let status = mcp_status_snapshot(&manager);
        assert!(!status.running, "fresh manager is stopped");
        assert_eq!(status.socket_path, path.display().to_string());
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            status.binary_path,
            exe.display().to_string(),
            "binaryPath must be current_exe, never a hardcoded /Applications path"
        );
        assert!(
            !status.binary_path.starts_with("/Applications/Memlore"),
            "must not hardcode the release .app path, got {}",
            status.binary_path
        );

        on_mcp_feature_toggled(true, &manager).await.unwrap();
        let running = mcp_status_snapshot(&manager);
        assert!(running.running);
        assert_eq!(running.socket_path, status.socket_path);
        assert_eq!(running.binary_path, status.binary_path);
        manager.stop().await.unwrap();
    }
}

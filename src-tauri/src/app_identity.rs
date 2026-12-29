//! Per-identity values for this build: production (`app.memlore`) or dev
//! (`app.memlore.dev`, from `tauri.dev.conf.json`).
//!
//! `build.rs` bakes the effective bundle identifier into the binary as
//! `MEMLORE_APP_IDENTIFIER`; everything that must differ between dev and
//! production derives from it here. Dev and production must never share the
//! Keychain item, the MCP socket, the iCloud folder or the MCP server name:
//! a dev build would otherwise read, overwrite or delete the user's real
//! encryption key and sync data.
//!
//! The production values are frozen. Installed builds already wrote them:
//! changing one orphans every user's Touch ID Keychain item, iCloud sync
//! folder or Claude Desktop MCP config. Any identifier other than
//! `app.memlore` gets the dev values.

use std::path::{Path, PathBuf};

pub const APP_IDENTIFIER: &str = env!("MEMLORE_APP_IDENTIFIER");
pub const PROD_IDENTIFIER: &str = "app.memlore";

pub const KEYCHAIN_SERVICE: &str = keychain_service(APP_IDENTIFIER);
pub const ICLOUD_FOLDER_NAME: &str = icloud_folder_name(APP_IDENTIFIER);
pub const MCP_SERVER_NAME: &str = mcp_server_name(APP_IDENTIFIER);

/// Whether `id` is `PROD_IDENTIFIER`: a byte-wise compare, since `str`
/// equality is not usable in `const` context.
const fn is_prod(id: &str) -> bool {
    let (a, b) = (id.as_bytes(), PROD_IDENTIFIER.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// macOS Keychain service holding the OS-protected key (Touch ID unlock).
pub const fn keychain_service(id: &str) -> &'static str {
    if is_prod(id) {
        "com.memlore.encryption-key"
    } else {
        "com.memlore.encryption-key.dev"
    }
}

/// Folder name under the iCloud Drive container used for sync.
pub const fn icloud_folder_name(id: &str) -> &'static str {
    if is_prod(id) {
        "Memlore"
    } else {
        "Memlore Dev"
    }
}

/// MCP Unix socket: `<home>/Library/Application Support/<id>/mcp.sock`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mcp_socket_path(home: &Path, id: &str) -> PathBuf {
    home.join("Library/Application Support")
        .join(id)
        .join("mcp.sock")
}

/// Linux MCP socket: `$XDG_DATA_HOME/<id>/mcp.sock`, or
/// `<home>/.local/share/<id>/mcp.sock` when `XDG_DATA_HOME` is unset, empty
/// or relative (the XDG spec says to ignore a relative value). Same folder as
/// Tauri's app data dir on Linux. Pure, so it is tested on macOS too.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn linux_mcp_socket_path(home: &Path, xdg_data_home: Option<&Path>, id: &str) -> PathBuf {
    let data_home = match xdg_data_home {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        _ => home.join(".local/share"),
    };
    data_home.join(id).join("mcp.sock")
}

/// The MCP socket of this OS for identifier `id`. The server and the
/// `--mcp-stdio` bridge both call this, so they always agree. `None` on an
/// OS without a socket transport yet (Windows: its plan adds a named pipe).
pub fn default_mcp_socket_path(id: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").unwrap_or_default();
        Some(mcp_socket_path(Path::new(&home), id))
    }
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME").unwrap_or_default();
        let xdg = std::env::var_os("XDG_DATA_HOME");
        Some(linux_mcp_socket_path(
            Path::new(&home),
            xdg.as_deref().map(Path::new),
            id,
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = id;
        None
    }
}

/// Windows MCP named pipe: `\\.\pipe\<id>.mcp.<user_sid>`. Per user (the SID
/// is the user's string SID, e.g. `S-1-5-21-…`) and per identity, so two
/// users or a dev and a production build never share a pipe. The server and
/// the `--mcp-stdio` bridge both build the name here. Pure, so it is tested on
/// every OS. Frozen by the first Windows release.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn mcp_pipe_name(id: &str, user_sid: &str) -> String {
    format!(r"\\.\pipe\{id}.mcp.{user_sid}")
}

/// Windows Hello credential that wraps the os_kek. Part of the blob's AAD
/// (`commands::hello_kek`), so changing it orphans every blob. Frozen by the
/// first Windows release.
#[allow(dead_code)] // used by the Windows Hello key store (Windows plan 6.2)
pub const fn hello_credential_name(id: &str) -> &'static str {
    if is_prod(id) {
        "app.memlore.os-kek"
    } else {
        "app.memlore.dev.os-kek"
    }
}

/// Windows Hello blob file in the app data dir, per device and never synced.
///
/// The NSIS install (unpackaged) and the Store install (packaged,
/// `windows::package::is_packaged`) share one vault, but each keeps its own
/// file, and the file name is the only record of the context. Do not rely on
/// either side being able, or unable, to open the other's blob: in the format
/// spike a sideloaded package and an unpackaged process shared the credential
/// (one could also delete it for both), and a Store-signed package is untested.
///
/// Ownership: the boot file has one `os_kek_wrapped_master` slot, and the
/// context whose blob exists owns it. A context without a blob of its own while
/// the other's (`hello_blob_file_name(!packaged)`) exists must report
/// `Unavailable`, never `NotFound`: the self-heal on `NotFound` would wipe the
/// slot the other install still uses.
#[allow(dead_code)] // used by the Windows Hello key store (Windows plan 6.2)
pub const fn hello_blob_file_name(packaged: bool) -> &'static str {
    if packaged {
        "os_kek.store.hello"
    } else {
        "os_kek.nsis.hello"
    }
}

/// Key of the server entry in the Claude Desktop `mcpServers` config.
pub const fn mcp_server_name(id: &str) -> &'static str {
    if is_prod(id) {
        "memlore"
    } else {
        "memlore-dev"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prod_identifier_maps_to_frozen_literals_and_dev_differs_everywhere() {
        let home = Path::new("/Users/someone");
        let values = |id: &str| {
            (
                keychain_service(id),
                icloud_folder_name(id),
                mcp_socket_path(home, id),
                mcp_server_name(id),
                hello_credential_name(id),
            )
        };

        let prod = values("app.memlore");
        assert_eq!(prod.0, "com.memlore.encryption-key");
        assert_eq!(prod.1, "Memlore");
        assert_eq!(
            prod.2,
            PathBuf::from("/Users/someone/Library/Application Support/app.memlore/mcp.sock")
        );
        assert_eq!(prod.3, "memlore");
        assert_eq!(prod.4, "app.memlore.os-kek");

        let dev = values("app.memlore.dev");
        assert_ne!(dev.0, prod.0);
        assert_ne!(dev.1, prod.1);
        assert_ne!(dev.2, prod.2);
        assert_ne!(dev.3, prod.3);
        assert_ne!(dev.4, prod.4);

        // Same in both identities: their data dirs already differ.
        assert_eq!(hello_blob_file_name(false), "os_kek.nsis.hello");
        assert_eq!(hello_blob_file_name(true), "os_kek.store.hello");
    }

    /// Two users, or a dev and a production build, must never share the
    /// Windows MCP pipe: the name carries both the identifier and the SID.
    #[test]
    fn mcp_pipe_name_is_per_user_and_per_identity() {
        let sid = "S-1-5-21-1-2-3-1001";
        assert_eq!(
            mcp_pipe_name("app.memlore", sid),
            r"\\.\pipe\app.memlore.mcp.S-1-5-21-1-2-3-1001"
        );
        assert_ne!(
            mcp_pipe_name("app.memlore.dev", sid),
            mcp_pipe_name("app.memlore", sid)
        );
        assert_ne!(
            mcp_pipe_name("app.memlore", "S-1-5-21-1-2-3-1002"),
            mcp_pipe_name("app.memlore", sid)
        );
    }

    /// Guards that the bridge finds the server's socket on Linux: both go
    /// through `default_mcp_socket_path`, which uses this formula. Unix only:
    /// `/data/xdg` is not an absolute path on Windows.
    #[cfg(unix)]
    #[test]
    fn linux_mcp_socket_path_follows_xdg_data_home() {
        let home = Path::new("/home/someone");
        let cases: [(Option<&str>, &str); 4] = [
            (None, "/home/someone/.local/share/app.memlore/mcp.sock"),
            (Some("/data/xdg"), "/data/xdg/app.memlore/mcp.sock"),
            (Some(""), "/home/someone/.local/share/app.memlore/mcp.sock"),
            (
                Some("relative/xdg"),
                "/home/someone/.local/share/app.memlore/mcp.sock",
            ),
        ];
        for (xdg, expected) in cases {
            assert_eq!(
                linux_mcp_socket_path(home, xdg.map(Path::new), "app.memlore"),
                PathBuf::from(expected),
                "XDG_DATA_HOME = {xdg:?}"
            );
        }
        assert_ne!(
            linux_mcp_socket_path(home, None, "app.memlore.dev"),
            linux_mcp_socket_path(home, None, "app.memlore"),
            "dev and production must never share a socket"
        );
    }
}

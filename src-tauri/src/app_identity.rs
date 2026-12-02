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
pub fn mcp_socket_path(home: &Path, id: &str) -> PathBuf {
    home.join("Library/Application Support")
        .join(id)
        .join("mcp.sock")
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

        let dev = values("app.memlore.dev");
        assert_ne!(dev.0, prod.0);
        assert_ne!(dev.1, prod.1);
        assert_ne!(dev.2, prod.2);
        assert_ne!(dev.3, prod.3);
    }
}

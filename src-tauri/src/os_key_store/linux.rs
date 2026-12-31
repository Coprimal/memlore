//! Linux Secret Service backend: the os_kek as an item in the user's default
//! keyring (GNOME Keyring, KWallet, ...), reached over the session D-Bus with
//! an encrypted session. D-Bus only: no libsecret, no file fallback.
//!
//! Weaker than Touch ID: while the keyring is unlocked, any app running as the
//! user can read the item. That is why the feature is opt-in and the UI warns.
//!
//! Crate: `secret-service` 5 (zbus 5, already in the tree), because it takes a
//! caller-built connection. Every operation runs on its own thread with its own
//! connection.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use memlore_engine::vault::OsKekError;
use secret_service::{Collection, EncryptionType, Error, Item, SecretService};
use tokio::time::timeout;
use zeroize::Zeroizing;

use super::{OsKeyStore, OsKeyStoreKind};
use crate::commands::keychain::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};

const SERVICE_ATTRIBUTE: &str = "service";
const ACCOUNT_ATTRIBUTE: &str = "account";
const SCHEMA: &str = "app.memlore.OsKek";
const LABEL: &str = "Memlore encryption key";
const CONTENT_TYPE: &str = "application/octet-stream";

/// Reaching the bus and opening an encrypted session on the service.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// One D-Bus call that shows no prompt.
const CALL_TIMEOUT: Duration = Duration::from_secs(25);
/// One keyring prompt: the user may be typing the keyring password.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
/// All of `remove`. Below the uninstall reaper's 60 s wait for the app to
/// quit (`commands::uninstall`): an ignored prompt must not abort an uninstall.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(45);

/// The Secret Service store.
///
/// What the engine does with an error of `retrieve`:
/// * unlocking: `NotFound` deletes the item and turns keyring unlock off for
///   good; every other error changes nothing. So `NotFound` comes from one place
///   only, after a search in which every collection was unlocked. A locked
///   keyring is `Cancelled`.
/// * after a key rotation: every error, `Cancelled` included, turns keyring
///   unlock off, because the new master could not be wrapped.
pub(crate) struct SecretServiceStore {
    /// `None`: the session bus. Tests pass their own.
    bus_address: Option<String>,
    service: &'static str,
    /// For one prompt, and for all of `retrieve`.
    prompt_timeout: Duration,
    /// Set once a probe succeeded. A failed probe is not remembered: D-Bus
    /// activation of the service can be slow.
    available: AtomicBool,
}

impl SecretServiceStore {
    pub(crate) const fn new() -> Self {
        Self {
            bus_address: None,
            service: KEYCHAIN_SERVICE,
            prompt_timeout: PROMPT_TIMEOUT,
            available: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn with_bus_address(address: &str, prompt_timeout: Duration) -> Self {
        Self {
            bus_address: Some(address.to_string()),
            prompt_timeout,
            ..Self::new()
        }
    }

    fn attributes(&self) -> HashMap<&'static str, &'static str> {
        HashMap::from([
            (SERVICE_ATTRIBUTE, self.service),
            (ACCOUNT_ATTRIBUTE, KEYCHAIN_ACCOUNT),
            ("xdg:schema", SCHEMA),
        ])
    }

    /// Whether an unlocked item has all our attributes. It may have others too:
    /// a service can add its own.
    async fn is_ours(&self, item: &Item<'_>) -> Result<bool, OsKekError> {
        let found = item.get_attributes().await.map_err(map_error)?;
        Ok(self
            .attributes()
            .iter()
            .all(|(name, value)| found.get(*name).is_some_and(|v| v == value)))
    }

    /// Whether a Secret Service answers. Shows no prompt.
    fn probe(&self) -> bool {
        run(|| async { self.connect().await.map(drop) }).is_ok()
    }

    /// Any failure here means the store cannot be reached.
    async fn connect(&self) -> Result<SecretService<'static>, OsKekError> {
        let attempt = async {
            let builder = match &self.bus_address {
                Some(address) => zbus::connection::Builder::address(address.as_str())?,
                None => zbus::connection::Builder::session()?,
            };
            let connection = builder.method_timeout(CALL_TIMEOUT).build().await?;
            SecretService::connect_with_existing(EncryptionType::Dh, connection).await
        };
        match timeout(CONNECT_TIMEOUT, attempt).await {
            Ok(Ok(service)) => Ok(service),
            Ok(Err(e)) => {
                log::info!("system keyring: not reachable: {e}");
                Err(OsKekError::Unavailable)
            }
            Err(_) => {
                log::info!("system keyring: no answer within {CONNECT_TIMEOUT:?}");
                Err(OsKekError::Unavailable)
            }
        }
    }

    /// Every item with our service and account in every collection, locked ones
    /// included. Not by schema: GNOME Keyring does not match `xdg:schema` in a
    /// keyring that was never unlocked since login, so our item would look
    /// missing. Check `is_ours` once the item is unlocked.
    async fn find<'a>(&self, service: &'a SecretService<'_>) -> Result<Vec<Item<'a>>, OsKekError> {
        let found = service
            .search_items(HashMap::from([
                (SERVICE_ATTRIBUTE, self.service),
                (ACCOUNT_ATTRIBUTE, KEYCHAIN_ACCOUNT),
            ]))
            .await
            .map_err(map_error)?;
        Ok(found.unlocked.into_iter().chain(found.locked).collect())
    }

    /// Waits for a step that may show a keyring prompt. A prompt nobody answers
    /// stays on the screen until the user closes it. Do not call its `Dismiss`:
    /// that aborts gnome-keyring-daemon (seen with GNOME 50), and with it every
    /// app's keyring session.
    async fn prompted<T>(
        &self,
        step: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, OsKekError> {
        match timeout(self.prompt_timeout, step).await {
            Ok(result) => result.map_err(map_error),
            Err(_) => Err(OsKekError::Cancelled),
        }
    }

    async fn unlock_collection(&self, collection: &Collection<'_>) -> Result<(), OsKekError> {
        if collection.is_locked().await.map_err(map_error)? {
            self.prompted(collection.unlock()).await?;
            collection.ensure_unlocked().await.map_err(map_error)?;
        }
        Ok(())
    }

    async fn unlock_item(&self, item: &Item<'_>) -> Result<(), OsKekError> {
        if item.is_locked().await.map_err(map_error)? {
            self.prompted(item.unlock()).await?;
            item.ensure_unlocked().await.map_err(map_error)?;
        }
        Ok(())
    }

    /// Deletes every match, unlocking its keyring first when it is locked.
    /// Without a match nothing is unlocked, so nothing prompts.
    async fn delete_matches(&self, service: &SecretService<'_>) -> Result<(), OsKekError> {
        for item in self.find(service).await? {
            self.unlock_item(&item).await?;
            if !self.is_ours(&item).await? {
                log::warn!("system keyring: the search returned an item that is not ours; kept");
                continue;
            }
            self.prompted(item.delete()).await?;
        }
        Ok(())
    }

    async fn retrieve_item(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError> {
        let service = self.connect().await?;
        let found = self.find(&service).await?;
        if found.is_empty() {
            return Err(self.confirm_missing(&service).await);
        }
        let mut ours = Vec::new();
        for item in found {
            self.unlock_item(&item).await?;
            if self.is_ours(&item).await? {
                ours.push(item);
            }
        }
        match ours.as_slice() {
            // Not `NotFound`: that would turn keyring unlock off for good.
            [] => Err(OsKekError::Other(
                "the item in the system keyring has other attributes".to_string(),
            )),
            [item] => {
                let secret = item.get_secret().await.map_err(map_error)?;
                Ok(Zeroizing::new(secret))
            }
            _ => Err(OsKekError::Other(
                "several items in the system keyring match".to_string(),
            )),
        }
    }

    /// The only source of `NotFound`: a default keyring exists, and a search
    /// finds nothing while no keyring is locked, neither before nor after it. A
    /// locked one is `Cancelled` and stays locked: no item in it has our service
    /// and account (`retrieve_item` unlocks for any that has, ours or not), and
    /// unlocking it would open the user's other secrets to every app.
    async fn confirm_missing(&self, service: &SecretService<'_>) -> OsKekError {
        // Without a default keyring the store is not set up (or did not load its
        // keyrings), so an empty search proves nothing.
        let default = match service.get_default_collection().await {
            Err(Error::NoResult) => return OsKekError::Unavailable,
            Err(e) => return map_error(e),
            Ok(collection) => collection,
        };
        if let Err(e) = ensure_all_unlocked(service, &default).await {
            return e;
        }
        // Again: a keyring unlocked since the first search may have hidden it.
        match self.find(service).await {
            Ok(items) if items.is_empty() => {}
            Ok(_) => return OsKekError::Cancelled,
            Err(e) => return e,
        }
        // Again: a keyring locked during that search may have hidden it.
        match ensure_all_unlocked(service, &default).await {
            Ok(()) => OsKekError::NotFound,
            Err(e) => e,
        }
    }

    async fn store_item(&self, kek: &[u8; 32]) -> Result<(), OsKekError> {
        let service = self.connect().await?;
        // TODO(later): offer to create a default keyring (docs/LATER.md, "Linux plan — Phase 3 notes").
        let collection = match service.get_default_collection().await {
            Err(Error::NoResult) => {
                return Err(OsKekError::Other("there is no default keyring".to_string()))
            }
            other => other.map_err(map_error)?,
        };
        // Unlock first: a dismissed prompt must leave the old item in place.
        self.unlock_collection(&collection).await?;
        // Everywhere, not only here: after a change of default keyring the old
        // item would be a second match, which `retrieve` refuses.
        self.delete_matches(&service).await?;
        let item = self
            .prompted(collection.create_item(LABEL, self.attributes(), kek, true, CONTENT_TYPE))
            .await?;
        // A service that drops an attribute (`xdg:schema`) would keep a key that
        // `retrieve` refuses and `delete_matches` leaves behind.
        let ours = self.is_ours(&item).await;
        if !matches!(ours, Ok(true)) {
            if let Err(e) = self.prompted(item.delete()).await {
                log::warn!("system keyring: the unusable new item could not be deleted: {e}");
            }
            ours?;
            return Err(OsKekError::Other(
                "the system keyring did not keep the item's attributes".to_string(),
            ));
        }
        Ok(())
    }

    async fn remove_items(&self) -> Result<(), OsKekError> {
        let service = self.connect().await?;
        self.delete_matches(&service).await
    }
}

/// Fails with `Cancelled` when a keyring is locked, without a prompt. The
/// default one is checked on its own: the list may be empty or lack it.
async fn ensure_all_unlocked(
    service: &SecretService<'_>,
    default: &Collection<'_>,
) -> Result<(), OsKekError> {
    default.ensure_unlocked().await.map_err(map_error)?;
    for collection in service.get_all_collections().await.map_err(map_error)? {
        collection.ensure_unlocked().await.map_err(map_error)?;
    }
    Ok(())
}

/// Runs `operation` to its end on its own thread: callers may be tokio
/// workers, where blocking on a runtime panics.
fn run<T, F>(operation: impl FnOnce() -> F + Send) -> Result<T, OsKekError>
where
    T: Send,
    F: Future<Output = Result<T, OsKekError>>,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| OsKekError::Other(format!("system keyring: {e}")))?
                    .block_on(operation())
            })
            .join()
            .unwrap_or_else(|_| {
                Err(OsKekError::Other(
                    "the system keyring thread panicked".to_string(),
                ))
            })
    })
}

/// Maps a failure after `connect`. Never `NotFound`.
fn map_error(error: Error) -> OsKekError {
    match error {
        Error::Locked | Error::Prompt | Error::PromptDisconnected => OsKekError::Cancelled,
        Error::Zbus(zbus::Error::MethodError(ref name, ..))
            if name.as_str() == "org.freedesktop.Secret.Error.IsLocked" =>
        {
            OsKekError::Cancelled
        }
        other => OsKekError::Other(format!("system keyring: {other}")),
    }
}

/// The cause for `store` and `remove`, which return a string.
fn cause(error: OsKekError) -> String {
    match error {
        OsKekError::Unavailable => "the system keyring is not reachable".to_string(),
        OsKekError::Cancelled => "the keyring is locked or its prompt was dismissed".to_string(),
        other => other.to_string(),
    }
}

impl OsKeyStore for SecretServiceStore {
    fn kind(&self) -> OsKeyStoreKind {
        OsKeyStoreKind::SystemKeyring
    }

    /// Never probes on the main thread, which must not wait for D-Bus: there
    /// it answers from the cache. The one caller there is the engine's startup
    /// wipe on a vault-less launch, which is therefore a no-op on Linux: a
    /// leftover item wraps nothing without its boot file, and `store` deletes it.
    fn is_available(&self) -> bool {
        if self.available.load(Ordering::Relaxed) {
            return true;
        }
        if std::thread::current().name() == Some("main") {
            return false;
        }
        let available = self.probe();
        if available {
            self.available.store(true, Ordering::Relaxed);
        }
        available
    }

    fn store(&self, kek: &[u8; 32]) -> Result<(), String> {
        run(|| self.store_item(kek))
            .map_err(|e| format!("Failed to store key in the system keyring: {}", cause(e)))
    }

    fn retrieve(&self) -> Result<Zeroizing<Vec<u8>>, OsKekError> {
        // One limit for the whole call: the lock screen waits for it.
        run(|| async {
            timeout(self.prompt_timeout, self.retrieve_item())
                .await
                .unwrap_or(Err(OsKekError::Cancelled))
        })
    }

    fn remove(&self) -> Result<(), String> {
        run(|| async {
            timeout(REMOVE_TIMEOUT, self.remove_items())
                .await
                .unwrap_or(Err(OsKekError::Cancelled))
        })
        .map_err(|e| format!("Failed to remove key from the system keyring: {}", cause(e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_identity::{keychain_service, PROD_IDENTIFIER};

    const KEK: [u8; 32] = [7; 32];

    /// The throwaway bus of `linux.sh <arch> test-keyring`. Its own variable,
    /// not the session bus: `store` deletes matching items, so on a developer's
    /// desktop these tests would delete the real key.
    fn test_bus() -> String {
        std::env::var("MEMLORE_TEST_KEYRING_BUS")
            .expect("run through: bash scripts/linux/linux.sh aarch64 test-keyring")
    }

    fn keyring_store(service: &'static str) -> SecretServiceStore {
        SecretServiceStore {
            service,
            ..SecretServiceStore::with_bus_address(&test_bus(), Duration::from_secs(3))
        }
    }

    #[test]
    fn unreachable_bus_fails_closed() {
        let store = SecretServiceStore::with_bus_address(
            "unix:path=/nonexistent/memlore-test-bus",
            Duration::from_secs(1),
        );
        assert!(!store.probe());
        assert!(!store.is_available());
        assert!(matches!(store.retrieve(), Err(OsKekError::Unavailable)));
        assert!(store.store(&KEK).is_err());
        assert!(store.remove().is_err());
    }

    #[test]
    #[ignore = "needs a throwaway keyring: linux.sh aarch64 test-keyring"]
    fn round_trip() {
        let store = keyring_store(KEYCHAIN_SERVICE);
        assert!(store.probe());
        assert!(matches!(store.retrieve(), Err(OsKekError::NotFound)));

        store.store(&[1; 32]).unwrap();
        // Replaces: a second match would make `retrieve` fail.
        store.store(&KEK).unwrap();
        assert_eq!(store.retrieve().unwrap().as_slice(), KEK);

        store.remove().unwrap();
        store.remove().unwrap();
        assert!(matches!(store.retrieve(), Err(OsKekError::NotFound)));
    }

    #[test]
    #[ignore = "needs a throwaway keyring: linux.sh aarch64 test-keyring"]
    fn dev_and_prod_items_are_separate() {
        let prod = keyring_store(keychain_service(PROD_IDENTIFIER));
        let dev = keyring_store(keychain_service("app.memlore.dev"));

        prod.store(&KEK).unwrap();
        assert!(matches!(dev.retrieve(), Err(OsKekError::NotFound)));
        dev.store(&[9; 32]).unwrap();
        dev.remove().unwrap();
        assert_eq!(prod.retrieve().unwrap().as_slice(), KEK);
        prod.remove().unwrap();
    }

    /// Another program's item with our service and account must not hide our
    /// key, and must not read as "no key", which would turn the unlock off.
    #[test]
    #[ignore = "needs a throwaway keyring: linux.sh aarch64 test-keyring"]
    fn foreign_items_are_neither_ours_nor_missing() {
        let store = keyring_store("com.memlore.test.foreign");
        run(|| async {
            let service = store.connect().await?;
            let collection = service.get_default_collection().await.map_err(map_error)?;
            let attributes = HashMap::from([
                (SERVICE_ATTRIBUTE, store.service),
                (ACCOUNT_ATTRIBUTE, KEYCHAIN_ACCOUNT),
                ("xdg:schema", "org.example.Other"),
            ]);
            collection
                .create_item("Other", attributes, b"other", false, CONTENT_TYPE)
                .await
                .map(drop)
                .map_err(map_error)
        })
        .unwrap();

        assert!(matches!(store.retrieve(), Err(OsKekError::Other(_))));
        store.store(&KEK).unwrap();
        assert_eq!(store.retrieve().unwrap().as_slice(), KEK);
        store.remove().unwrap();
        assert!(matches!(store.retrieve(), Err(OsKekError::Other(_))));
    }

    /// `NotFound` here would make the engine delete the user's key.
    #[test]
    #[ignore = "needs a throwaway keyring of its own: linux.sh aarch64 test-keyring"]
    fn locked_collection_maps_to_cancelled() {
        let store = keyring_store(KEYCHAIN_SERVICE);
        store.store(&KEK).unwrap();
        run(|| async {
            let service = store.connect().await?;
            let collection = service.get_default_collection().await.map_err(map_error)?;
            collection.lock().await.map_err(map_error)?;
            assert!(collection.is_locked().await.map_err(map_error)?);
            Ok(())
        })
        .unwrap();

        assert!(matches!(store.retrieve(), Err(OsKekError::Cancelled)));
        // Also when no item matches: a locked keyring proves nothing.
        let without_item = keyring_store("com.memlore.test.no-item");
        assert!(matches!(
            without_item.retrieve(),
            Err(OsKekError::Cancelled)
        ));
        assert!(store.store(&KEK).is_err());
        assert!(store.remove().is_err());
        // Nothing to remove: no unlock needed.
        without_item.remove().unwrap();
    }

    /// Runs after `locked_collection_maps_to_cancelled`, on its keyring, with a
    /// new daemon that never unlocked it: such a keyring hides `xdg:schema`.
    /// `Ok` from `remove` would mean "nothing there" and leave the key behind.
    #[test]
    #[ignore = "needs the keyring of the test above: linux.sh aarch64 test-keyring"]
    fn locked_collection_never_opened_still_shows_the_item() {
        let store = keyring_store(KEYCHAIN_SERVICE);
        assert!(store.remove().is_err());
        assert!(matches!(store.retrieve(), Err(OsKekError::Cancelled)));
        keyring_store("com.memlore.test.no-item").remove().unwrap();
    }
}

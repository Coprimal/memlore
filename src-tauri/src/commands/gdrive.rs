//! Google Drive sync commands.
//!
//! ## Connect flow (two-phase)
//!
//! Connecting Google Drive is split into two commands so the frontend can
//! open the browser between them:
//!
//! 1. **`gdrive_begin_connect`** — generate PKCE, start loopback server,
//!    return `{ auth_url, session_id }`. The frontend opens `auth_url` in
//!    the user's browser (via `tauri-plugin-opener`). Google redirects to
//!    the loopback server; this command returns immediately without awaiting
//!    the redirect.
//!
//! 2. **`gdrive_complete_connect(session_id, password)`** — awaits the
//!    loopback callback, verifies the password, exchanges the code for
//!    tokens, persists the refresh token, reconciles the keyring with Drive,
//!    creates the Drive folder structure, and returns `GDriveStatus`.
//!
//! `gdrive_connect` remains for tests and legacy callers — it runs both
//! phases back-to-back but requires the frontend to open the URL via an
//! out-of-band mechanism.
//!
//! ## Always encrypted
//!
//! Every vault is password-encrypted; sync envelopes are always AES-GCM
//! (Phase 4's versioned envelope). There is no plaintext sync mode.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Runtime, State};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::commands::sync::DesktopCredentialStore;
use crate::db;
use crate::sync::cloud_config::CloudCredentialStore;
use crate::sync::gdrive_oauth::{
    build_authorization_url, exchange_code, generate_pkce, revoke_token, AuthCallback,
    GoogleOAuthConfig, PkceVerifier, PLACEHOLDER_CLIENT_ID, PLACEHOLDER_CLIENT_SECRET,
};
use crate::sync::gdrive_provider::{GDriveProvider, GDriveSession};
use crate::sync::platform::CloudConnectHooks;
use crate::sync::CloudProvider;
use crate::{AppState, EncryptionKeyState, GDriveSessionState};
// Keyring publish helpers live in the engine (`sync::keyring_publish`).
pub(crate) use memlore_engine::sync::keyring_publish::{
    publish_v2_keyring_with_provider, reupload_current_device_slot,
    try_reupload_keyring_and_update_dirty_flag,
};
// Force re-pair detection and flag helpers live in the engine
// (`sync::force_re_pair`).
pub(crate) use memlore_engine::sync::force_re_pair::{
    apply_recheck_decision, confirm_post_clear_verification, detect_force_re_pair,
    resolve_force_re_pair_outcome, ForceRePairDecision,
};

/// Error code formerly returned when Drive connect was blocked in non-password
/// mode. Kept for API compatibility; no longer emitted by connect commands
/// (Drive is mode-agnostic since Phase 5).
pub const PASSWORD_REQUIRED_FOR_SYNC: &str = "PASSWORD_REQUIRED_FOR_SYNC";

/// Error code when the refresh token has been revoked and the user must
/// reconnect.
pub const AUTH_REVOKED: &str = "AUTH_REVOKED";

/// Error code for transient network issues.
pub const NETWORK_ERROR: &str = "NETWORK_ERROR";

// Settings keys of the Drive storage quota cache live in the engine.
pub(crate) use memlore_engine::sync::connect::{
    GDRIVE_STORAGE_APP_USED_KEY, GDRIVE_STORAGE_TOTAL_KEY, GDRIVE_STORAGE_USED_KEY,
};

// ─── Response types ──────────────────────────────────────────────────────────

/// Status snapshot returned to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GDriveStatus {
    pub connected: bool,
    pub email: Option<String>,
    /// Account-wide Drive usage (all Google services that share the quota).
    pub storage_used: Option<u64>,
    pub storage_total: Option<u64>,
    /// Bytes occupied by this app in Drive `appDataFolder` (Memlore only).
    pub storage_app_used: Option<u64>,
    pub last_sync: Option<i64>,
    /// Persisted `sync_provider`: `"gdrive"` | `"icloud"` | `"local"`.
    pub provider: Option<String>,
    /// Folder-provider root from `sync_config_json`. `None` for Drive.
    pub root_path: Option<String>,
}

/// Tauri event emitted during `gdrive_complete_connect` to surface which
/// post-callback phase is currently running, so the frontend can show a live
/// hint under the "Connecting…" button. Only fires AFTER the OAuth callback
/// resolves — before that the user is still in the browser.
///
/// Payload is [`GdriveConnectProgress`]: a stable machine `phase` key (never
/// English prose) plus the originating `session_id`. The frontend maps the key
/// to a localized label and filters on its own pending session id. Keep the
/// phase key set in sync with the `t('onboarding.drive.progress.*')` i18n keys.
pub const GDRIVE_CONNECT_PROGRESS_EVENT: &str = "gdrive:connect-progress";

/// Payload for [`GDRIVE_CONNECT_PROGRESS_EVENT`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GdriveConnectProgress {
    /// Session id from `gdrive_begin_connect`; frontend filters stale events on it.
    pub session_id: String,
    /// Stable machine key: `exchanging_token` | `establishing_root` | `finalizing`.
    pub phase: String,
}

/// Best-effort emit of a [`GDRIVE_CONNECT_PROGRESS_EVENT`]. Send failures are
/// ignored — a missing progress hint must never fail the connect itself.
pub(crate) fn emit_connect_progress<R: Runtime>(app: &AppHandle<R>, session_id: &str, phase: &str) {
    let _ = app.emit(
        GDRIVE_CONNECT_PROGRESS_EVENT,
        GdriveConnectProgress {
            session_id: session_id.to_string(),
            phase: phase.to_string(),
        },
    );
}

/// Desktop [`CloudConnectHooks`] for the connect flow and the disconnect
/// clear: the progress hint is the [`GDRIVE_CONNECT_PROGRESS_EVENT`] emit
/// (skipped without an `app`), the live session is the managed
/// [`GDriveSessionState`], and the credentials are [`DesktopCredentialStore`].
/// Generic over the runtime because `cloud_folder_connect` is.
pub(crate) struct DesktopConnectHooks<'a, R: Runtime> {
    pub(crate) app: Option<&'a AppHandle<R>>,
    pub(crate) session_state: &'a GDriveSessionState,
}

impl<R: Runtime> CloudConnectHooks for DesktopConnectHooks<'_, R> {
    fn on_connect_progress(&self, session_id: &str, step: &str) {
        if let Some(app) = self.app {
            emit_connect_progress(app, session_id, step);
        }
    }

    fn set_live_session(&self, session: Option<GDriveSession>) {
        match session {
            Some(session) => self.session_state.set(session),
            None => self.session_state.clear(),
        }
    }

    fn credentials(&self) -> &dyn CloudCredentialStore {
        &DesktopCredentialStore
    }
}

/// Typed outcome of `gdrive_complete_connect`; lives in the engine.
pub use memlore_engine::sync::connect::GdriveConnectOutcome;
pub(crate) use memlore_engine::sync::connect::{
    disconnect_should_revoke_oauth, should_recreate_namespace_after_wipe,
};

/// Output of `gdrive_begin_connect` — frontend opens `auth_url` then calls
/// `gdrive_complete_connect(session_id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginConnectResponse {
    pub auth_url: String,
    pub session_id: String,
}

// ─── Pending session state (in-memory, between begin + complete) ─────────────

/// Holds PKCE + callback receivers for pending OAuth sessions. Keyed by a
/// short-lived random `session_id` that the frontend passes back to
/// `gdrive_complete_connect`.
pub struct PendingOAuthState {
    inner: Mutex<HashMap<String, PendingOAuth>>,
    /// Separate map of cancel notifiers — survives `take()` of the main
    /// entry, so `gdrive_cancel_connect` can still signal cancellation
    /// after `gdrive_complete_connect` has consumed the `PendingOAuth`
    /// entry (which it does immediately, then awaits the loopback
    /// callback for up to 5 min).
    cancel_notifiers: Mutex<HashMap<String, Arc<Notify>>>,
}

pub struct PendingOAuth {
    pub verifier: PkceVerifier,
    pub redirect_uri: String,
    pub client_id: String,
    pub client_secret: String,
    pub state_param: String,
    /// Receiver resolved when the loopback server receives the callback.
    pub callback_rx: tokio::sync::oneshot::Receiver<Result<AuthCallback, String>>,
    /// Shared cancellation signal. Cloned into `cancel_notifiers` map at
    /// insert time. `gdrive_cancel_connect` calls `notify_one()` to wake
    /// any in-flight `gdrive_complete_connect` that is awaiting the
    /// callback.
    pub cancel_notify: Arc<Notify>,
}

impl PendingOAuthState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            cancel_notifiers: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, id: String, pending: PendingOAuth) {
        let notify = pending.cancel_notify.clone();
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(id.clone(), pending);
        drop(guard);
        let mut notifiers = self
            .cancel_notifiers
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        notifiers.insert(id, notify);
    }

    fn take(&self, id: &str) -> Option<PendingOAuth> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(id)
    }

    /// Look up the cancel notifier for an in-flight session WITHOUT
    /// removing it from either map. Currently only used by tests —
    /// production `gdrive_complete_connect` clones the notifier from
    /// the `PendingOAuth` entry it already consumed via `take()`.
    #[cfg(test)]
    fn cancel_notify(&self, id: &str) -> Option<Arc<Notify>> {
        let guard = self
            .cancel_notifiers
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.get(id).cloned()
    }

    /// Remove the cancel notifier for a session — called by
    /// `gdrive_complete_connect` once it has succeeded, failed, or been
    /// cancelled, so the map does not leak entries across reconnect
    /// attempts.
    fn remove_cancel_notify(&self, id: &str) {
        let mut guard = self
            .cancel_notifiers
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(id);
    }

    /// Fire the cancel signal for `id` and remove both map entries.
    /// Returns `true` when a cancel notifier was present (cancellation
    /// was actually delivered to an in-flight `gdrive_complete_connect`
    /// or removed before it consumed the entry); `false` when the
    /// session was already cleaned up.
    fn cancel(&self, id: &str) -> bool {
        let notify = {
            let mut guard = self
                .cancel_notifiers
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.remove(id)
        };
        // Drop the main entry too, in case complete_connect hasn't taken
        // it yet (user clicked Cancel before the browser callback fired).
        let _ = self.take(id);
        if let Some(n) = notify {
            n.notify_one();
            true
        } else {
            false
        }
    }
}

impl Default for PendingOAuthState {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Helpers (sync, testable) ────────────────────────────────────────────────

/// Desktop wrapper of [`memlore_engine::sync::connect::clear_gdrive_settings`]
/// with [`DesktopCredentialStore`].
pub(crate) fn clear_gdrive_settings(conn: &rusqlite::Connection) -> Result<(), String> {
    memlore_engine::sync::connect::clear_gdrive_settings(conn, &DesktopCredentialStore)
}

/// Persist the cached Drive storage quota (account-wide + app-only) in
/// settings rows. `None` values are written as `delete_setting` calls so a
/// previously-cached value never leaks past a fetch failure that returned no
/// quota.
pub(crate) fn persist_storage_quota(
    conn: &rusqlite::Connection,
    used: Option<u64>,
    total: Option<u64>,
    app_used: Option<u64>,
) -> Result<(), String> {
    // `unchecked_transaction` rather than `transaction`: this function may be
    // called from inside an outer transaction (e.g. `gdrive_complete_connect`
    // atomically writes token + quota). `transaction()` would fail with
    // "cannot start a transaction within a transaction". `unchecked_transaction`
    // creates a savepoint when nested, which commits or rolls back with the
    // outer transaction.
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    match used {
        Some(v) => db::set_setting(&tx, GDRIVE_STORAGE_USED_KEY, &v.to_string())
            .map_err(|e| e.to_string())?,
        None => db::delete_setting(&tx, GDRIVE_STORAGE_USED_KEY).map_err(|e| e.to_string())?,
    }
    match total {
        Some(v) => db::set_setting(&tx, GDRIVE_STORAGE_TOTAL_KEY, &v.to_string())
            .map_err(|e| e.to_string())?,
        None => db::delete_setting(&tx, GDRIVE_STORAGE_TOTAL_KEY).map_err(|e| e.to_string())?,
    }
    match app_used {
        Some(v) => db::set_setting(&tx, GDRIVE_STORAGE_APP_USED_KEY, &v.to_string())
            .map_err(|e| e.to_string())?,
        None => db::delete_setting(&tx, GDRIVE_STORAGE_APP_USED_KEY).map_err(|e| e.to_string())?,
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// Read cached Drive storage values back. Any field may be `None` when the
/// cache has never been populated or a stored value is non-numeric (treated
/// as missing rather than an error — the field is a display nicety, not
/// load-bearing).
pub(crate) fn read_cached_storage_quota(
    conn: &rusqlite::Connection,
) -> Result<(Option<u64>, Option<u64>, Option<u64>), String> {
    let used = db::get_setting(conn, GDRIVE_STORAGE_USED_KEY)
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse::<u64>().ok());
    let total = db::get_setting(conn, GDRIVE_STORAGE_TOTAL_KEY)
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse::<u64>().ok());
    let app_used = db::get_setting(conn, GDRIVE_STORAGE_APP_USED_KEY)
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse::<u64>().ok());
    Ok((used, total, app_used))
}

/// Build the status snapshot from a held connection. Pulled out of
/// `gdrive_get_status` so tests can exercise the read path without going
/// through the Tauri command machinery.
pub(crate) fn read_status_snapshot(conn: &rusqlite::Connection) -> Result<GDriveStatus, String> {
    let connected = db::get_setting(conn, "sync_connected")
        .map_err(|e| e.to_string())?
        .as_deref()
        == Some("true");
    let provider = db::get_sync_provider(conn).map_err(|e| e.to_string())?;
    let root_path = folder_root_path_from_settings(conn, provider.as_deref())?;
    if !connected {
        return Ok(GDriveStatus {
            connected: false,
            email: None,
            storage_used: None,
            storage_total: None,
            storage_app_used: None,
            last_sync: None,
            provider,
            root_path,
        });
    }
    let email = db::get_setting(conn, "gdrive_email").map_err(|e| e.to_string())?;
    let last_sync = db::get_last_sync_at(conn).map_err(|e| e.to_string())?;
    let (storage_used, storage_total, storage_app_used) = read_cached_storage_quota(conn)?;
    Ok(GDriveStatus {
        connected: true,
        email,
        storage_used,
        storage_total,
        storage_app_used,
        last_sync,
        provider,
        root_path,
    })
}

/// `root_path` from `sync_config_json` for folder providers; `None` for Drive.
fn folder_root_path_from_settings(
    conn: &rusqlite::Connection,
    provider: Option<&str>,
) -> Result<Option<String>, String> {
    match provider {
        Some("local") | Some("icloud") => {
            let json = match db::get_sync_config_json(conn).map_err(|e| e.to_string())? {
                Some(j) if !j.is_empty() => j,
                _ => return Ok(None),
            };
            #[derive(Deserialize)]
            struct FolderCfg {
                root_path: String,
            }
            Ok(serde_json::from_str::<FolderCfg>(&json)
                .ok()
                .map(|c| c.root_path)
                .filter(|p| !p.is_empty()))
        }
        _ => Ok(None),
    }
}

/// Returns the effective client_id: env-var override at compile time, or the
/// placeholder if not set.
pub fn compiled_client_id() -> &'static str {
    option_env!("GDRIVE_CLIENT_ID").unwrap_or(PLACEHOLDER_CLIENT_ID)
}

/// Returns the effective client_secret for Desktop OAuth flow.
/// See `PLACEHOLDER_CLIENT_SECRET` docs for why Google needs this at all.
pub fn compiled_client_secret() -> &'static str {
    option_env!("GDRIVE_CLIENT_SECRET").unwrap_or(PLACEHOLDER_CLIENT_SECRET)
}

/// Resolve the effective client_id: settings override → compile-time env →
/// placeholder.
fn resolve_client_id(conn: &rusqlite::Connection) -> Result<String, String> {
    Ok(db::get_setting(conn, "gdrive_client_id")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| compiled_client_id().to_string()))
}

/// Resolve the effective client_secret: settings override → compile-time env
/// → placeholder. Google's Desktop-app OAuth flow requires this for token
/// exchange; it is NOT a cryptographic secret — see
/// `gdrive_oauth::PLACEHOLDER_CLIENT_SECRET` docs.
fn resolve_client_secret(conn: &rusqlite::Connection) -> Result<String, String> {
    Ok(db::get_setting(conn, "gdrive_client_secret")
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| compiled_client_secret().to_string()))
}

// ─── Commands ────────────────────────────────────────────────────────────────

/// Begin the OAuth flow. Returns the authorization URL the frontend should
/// open in the user's browser, plus a session_id to pass to
/// `gdrive_complete_connect`.
#[tauri::command]
pub async fn gdrive_begin_connect(
    state: State<'_, AppState>,
    pending: State<'_, PendingOAuthState>,
) -> Result<BeginConnectResponse, String> {
    // No password-mode gate: Google Drive is mode-agnostic. Mode-specific
    // wire format (plaintext for none, AES-GCM for password) is handled
    // inside the sync engine via Phase 4's versioned envelope.
    let (client_id, client_secret) = {
        let conn = state.lock()?;
        (resolve_client_id(&conn)?, resolve_client_secret(&conn)?)
    };

    let config = GoogleOAuthConfig::default();
    let (verifier, challenge) = generate_pkce();

    // 128-bit CSRF state.
    let state_param: String = {
        let mut bytes = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
        hex::encode(bytes)
    };

    // Start loopback server in background and forward callback via oneshot.
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<AuthCallback, String>>();
    let expected_state = state_param.clone();

    // Bind + get the port BEFORE spawning, so we can include it in the URL.
    let (listener, port) = crate::sync::gdrive_oauth::bind_loopback().await?;

    tokio::spawn(async move {
        let result = crate::sync::gdrive_oauth::await_callback(listener, &expected_state).await;
        let _ = tx.send(result);
    });

    let redirect_uri = format!("http://127.0.0.1:{port}");
    let auth_url =
        build_authorization_url(&client_id, &redirect_uri, &state_param, &challenge, &config)?
            .to_string();

    let session_id = Uuid::new_v4().to_string();

    pending.insert(
        session_id.clone(),
        PendingOAuth {
            verifier,
            redirect_uri,
            client_id,
            client_secret,
            state_param,
            callback_rx: rx,
            cancel_notify: Arc::new(Notify::new()),
        },
    );

    Ok(BeginConnectResponse {
        auth_url,
        session_id,
    })
}

/// Cancel an in-flight OAuth session whose user has not completed the
/// browser consent screen (e.g. they closed the tab manually).
///
/// Fires a shared `Notify` so a `gdrive_complete_connect` that has
/// already consumed the `PendingOAuth` entry (and is now awaiting the
/// loopback callback for up to 5 min) wakes up and returns an error
/// instead of blocking the frontend's Connecting… UI indefinitely.
///
/// The loopback listener spawned by `gdrive_begin_connect` is NOT
/// actively killed; it self-terminates when `await_callback` returns
/// (timeout or stray callback). The bound ephemeral port stays in use
/// until then; harmless because each `gdrive_begin_connect` allocates a
/// fresh port.
///
/// Returns `true` when the cancel signal was delivered (an in-flight
/// session existed), `false` when the session was already cleaned up
/// (success, error, or repeated cancel).
#[tauri::command]
pub fn gdrive_cancel_connect(
    session_id: String,
    pending: State<'_, PendingOAuthState>,
) -> Result<bool, String> {
    Ok(pending.cancel(&session_id))
}

/// Complete the OAuth flow: await the loopback callback, exchange the code,
/// persist the refresh token, ensure the Drive folder structure, and return
/// Typed outcome of the Drive connect flow returned to the frontend.
///
/// Decide whether `gdrive_complete_connect` must verify the typed password.
///
/// The password is only an *ownership* proof here — it feeds
/// `verify_password_hash` and nothing else; the master key used for all Drive
/// I/O comes from the already-unlocked `key_state`. So the check is redundant
/// exactly when the vault is already unlocked AND the caller supplied no
/// password: the in-memory master is itself proof of ownership. Every other
/// case still verifies:
///   - Unset mode never had a password to check (welcome-screen adopt path).
///   - A non-empty password (Settings' explicit re-auth) is always verified.
///   - A locked vault (`!unlocked`) with an empty password falls through to the
///     check, which then fails as it should.
pub(crate) fn password_check_required(
    mode: &db::EncryptionMode,
    password_empty: bool,
    unlocked: bool,
) -> bool {
    *mode == db::EncryptionMode::Password && !(password_empty && unlocked)
}

/// `password` is verified against the stored hash before any Drive I/O, unless
/// the vault is already unlocked and no password was supplied (see
/// `password_check_required`). The vault is always encrypted, so the keyring
/// reconcile step always runs.
#[tauri::command]
pub async fn gdrive_complete_connect(
    app: AppHandle,
    session_id: String,
    password: String,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
    session_state: State<'_, GDriveSessionState>,
    pending: State<'_, PendingOAuthState>,
) -> Result<GdriveConnectOutcome, String> {
    use tauri::Manager;
    // Zeroize password on drop so the plaintext doesn't linger in heap memory
    // across the full async flow (token exchange, Drive I/O, etc.).
    let password = zeroize::Zeroizing::new(password);
    // Resolve boot file path so swap_local_key can PRAGMA rekey + update boot file.
    let _boot_path = app
        .path()
        .app_data_dir()
        .map(|d| crate::utils::boot_file::boot_path(&d.join("memlore.db")))
        .ok();

    // Consume the pending session FIRST — any early return below must not leak
    // the PendingOAuth entry (and its live oneshot receiver) in the map.
    let pending_oauth = pending
        .take(&session_id)
        .ok_or_else(|| "Unknown or expired session_id".to_string())?;

    // Clone the cancel notifier BEFORE we start awaiting the loopback
    // callback, so a parallel `gdrive_cancel_connect` can wake this
    // future via `notify_one()` even though the main `PendingOAuth`
    // entry has already been consumed by the `take()` above.
    //
    // `cancel_notifiers` retains its entry across `take()` — that is
    // the whole point of the separate map.
    let cancel_notify = pending_oauth.cancel_notify.clone();

    // RAII cleanup for the cancel notifier map. Ensures the entry is
    // removed on EVERY exit path (success, error, panic) — otherwise a
    // future `gdrive_cancel_connect` against this stale session_id
    // would erroneously claim a session was cancelled and the
    // notifier map would grow unbounded across reconnect attempts.
    struct CancelNotifyGuard<'a> {
        pending: &'a PendingOAuthState,
        session_id: &'a str,
    }
    impl<'a> Drop for CancelNotifyGuard<'a> {
        fn drop(&mut self) {
            self.pending.remove_cancel_notify(self.session_id);
        }
    }
    let _cancel_guard = CancelNotifyGuard {
        pending: &pending,
        session_id: &session_id,
    };

    // Acquire the sync slot BEFORE persisting anything. Without this guard,
    // an in-flight `run_sync_now` cycle that started under the legacy
    // `drive.file` token would (a) snapshot its provider before we land here,
    // (b) finish I/O AFTER we persist the new token and clear the
    // `gdrive_scope_upgrade_required` flag, (c) surface ScopeMismatch and
    // call `handle_scope_upgrade_required` which re-wipes the new credentials
    // and re-sets the flag — silently rolling back this reconnect.
    // Returning `sync_in_progress` here lets the frontend prompt the user to
    // retry after the in-flight cycle completes.
    //
    // Held across the OAuth browser-consent window (up to 5 min via
    // `callback_rx.await` below). Scheduler ticks during that window skip with
    // `sync_in_progress` and retry on the next tick — acceptable since the
    // user is actively reconnecting.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    // No password-mode gate: Google Drive is mode-agnostic. Mode-specific
    // wire format (plaintext for none, AES-GCM for password) is handled
    // inside the sync engine via Phase 4's versioned envelope.
    //
    // In password mode, verify the password before any Drive I/O.
    // In Unset mode (welcome screen), skip password verification — the
    // cloud probe below will route to NeedsOnboarding or NeedsFirstTimeSetup.
    // Read the unlock flag BEFORE taking the `state` lock: it doesn't need
    // `conn`, and keeping the `key_state` mutex acquisition outside the DB
    // critical section avoids any lock-ordering question against paths that
    // hold `key_state` and reach for `state` (see EncryptionKeyState's docs).
    let vault_unlocked = key_state.is_initialized()?;
    let local_mode = {
        let conn = state.lock()?;
        let mode = db::get_encryption_mode(&conn).map_err(|e| e.to_string())?;
        // The typed password is only ever an *ownership* proof here — it feeds
        // `verify_password_hash` and nothing else (the master used for every
        // Drive I/O below comes from `key_state`, already in memory). So when
        // the vault is already unlocked AND the caller supplied no password
        // (onboarding's Drive step, right after first-time setup), the unlocked
        // `key_state` IS the ownership proof and re-typing the password is
        // redundant. Settings' explicit re-auth still sends a real password and
        // is still verified; a locked vault with an empty password still fails.
        if password_check_required(&mode, password.is_empty(), vault_unlocked)
            && !db::verify_password_hash(&conn, &password).map_err(|e| e.to_string())?
        {
            return Err("Invalid password".to_string());
        }
        mode
    };

    let config = GoogleOAuthConfig::default();

    // Await the callback (with the 5-minute timeout inherited from
    // start_loopback_server), racing it against a cancel notification
    // from `gdrive_cancel_connect`. Without this select, a user who
    // closes the browser tab and clicks Cancel in the app is stuck
    // with a disabled "Connecting…" button until the 5-minute timeout.
    let callback = {
        let callback_rx = pending_oauth.callback_rx;
        tokio::select! {
            res = callback_rx => res
                .map_err(|_| "OAuth session cancelled before the loopback server returned".to_string())??,
            _ = cancel_notify.notified() => {
                if let Ok(conn) = state.lock() {
                    let _ = clear_gdrive_settings(&conn);
                }
                return Err("OAUTH_CANCELLED: User cancelled the OAuth flow".to_string());
            }
        }
    };

    // Post-callback progress: from here on the user is back in the app and the
    // slow sequential Drive I/O begins. Best-effort emits (ignore send errors) so
    // the frontend can show which phase is running under the "Connecting…" button.
    emit_connect_progress(&app, &session_id, "exchanging_token");

    // Exchange code → tokens.
    let token_resp = exchange_code(
        &pending_oauth.client_id,
        Some(&pending_oauth.client_secret),
        &callback.code,
        &pending_oauth.verifier,
        &pending_oauth.redirect_uri,
        &config,
    )
    .await?;

    let refresh_token = token_resp
        .refresh_token
        .ok_or_else(|| "Google did not return a refresh token".to_string())?;

    // Build provider + session.
    let expires_at = std::time::Instant::now()
        + std::time::Duration::from_secs(token_resp.expires_in.saturating_sub(60));

    let session = GDriveSession {
        access_token: token_resp.access_token.clone(),
        expires_at,
        refresh_token: zeroize::Zeroizing::new(refresh_token),
        client_id: pending_oauth.client_id,
        client_secret: Some(pending_oauth.client_secret),
    };

    refuse_other_vault(
        &CloudProvider::GDrive(GDriveProvider::new_live(session.clone())?),
        &state,
        &key_state,
    )
    .await?;

    memlore_engine::sync::connect::complete_cloud_connect(
        &DesktopConnectHooks {
            app: Some(&app),
            session_state: &session_state,
        },
        &*state,
        &*key_state,
        &session_id,
        CloudProvider::GDrive(GDriveProvider::new_live(session.clone())?),
        crate::commands::pending_drive_session::PendingCloudSession::GDrive {
            session,
            root_folder_id: String::new(),
        },
        local_mode,
        vault_unlocked,
        password.as_str(),
    )
    .await
}

// Note: the previous single-shot `gdrive_connect` command was removed
// because it could not work end-to-end — there was no way for the frontend
// to open the browser between starting the loopback server and awaiting the
// callback. The two-phase `gdrive_begin_connect` / `gdrive_complete_connect`
// is the sole public API now.

/// A connect refused because the cloud holds another vault. The frontend
/// matches the code (`CLOUD_HOLDS_OTHER_VAULT_MARKER` in `gdriveConnectStore.ts`).
pub(crate) const CLOUD_HOLDS_OTHER_VAULT: &str =
    "CLOUD_HOLDS_OTHER_VAULT: another journal already syncs here; nothing was changed";

/// Refuse to connect a set-up vault to a cloud that holds another one. Runs
/// before the connect stores or writes anything.
///
/// To the connect, another vault looks like this vault rotated by a peer: the
/// master fingerprint differs. Two facts tell them apart. A rotation only
/// appends to `_content.json`, so a rotated vault still lists the content keys
/// this device holds. And a device that has synced with a cloud has a folder
/// there. Only a cloud with neither is refused; a keyring that cannot be parsed
/// is left to the connect, like a rotated one.
pub(crate) async fn refuse_other_vault(
    provider: &CloudProvider,
    state: &AppState,
    key_state: &EncryptionKeyState,
) -> Result<(), String> {
    use crate::sync::provider::{SyncError, SyncProvider};
    use crate::utils::encryption::{derive_sync_key, key_fingerprint};

    if !key_state.is_initialized()? {
        return Ok(());
    }
    let other = async {
        let Some(meta) = crate::sync::keyring_v2::read_meta(provider).await? else {
            return Ok(false);
        };
        let (own_master, device_id) = {
            let conn = state.lock().map_err(SyncError::Io)?;
            let get = |key| db::get_setting(&conn, key).map_err(|e| SyncError::Io(e.to_string()));
            (get(db::CLOUD_MASTER_FINGERPRINT)?, get(db::DEVICE_ID_KEY)?)
        };
        if own_master.is_none_or(|own| own == meta.master_fingerprint) {
            return Ok(false);
        }
        let content = match crate::sync::keyring_v2::io::read_content(provider).await? {
            Some(content) if !content.entries.is_empty() => content,
            // No key to compare: the connect decides, as for a rotated vault.
            _ => return Ok(false),
        };
        let shares_a_key = key_state
            .with_content_key_list(|own| {
                Ok(own.keys.values().any(|key| {
                    let own = hex::encode(key_fingerprint(&*derive_sync_key(key)));
                    content.entries.iter().any(|e| e.content_fingerprint == own)
                }))
            })
            .map_err(SyncError::Io)?;
        if shares_a_key {
            return Ok(false);
        }
        // Device folders live in the cloud's current recovery generation.
        provider.configure_recovery_fence_authority(meta.recovery_generation, None);
        let devices = SyncProvider::list_devices(provider).await?;
        Ok(!device_id.is_some_and(|id| devices.contains(&id)))
    };
    match other.await {
        Ok(false) | Err(SyncError::Serialization(_)) => Ok(()),
        Ok(true) => Err(CLOUD_HOLDS_OTHER_VAULT.to_string()),
        Err(e) => Err(format!("Failed to probe cloud keyring: {e}")),
    }
}

/// Disconnect Google Drive: revoke tokens (falling back to reconstructing the
/// session from the encrypted DB row if the in-memory session is empty),
/// clear all auth settings, clear session state. Removes `sync_connected` so
/// `disable_password_lock` is unblocked again.
#[tauri::command]
pub async fn gdrive_disconnect(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<(), String> {
    // IMPORTANT: Do NOT delete the keyring directory (.meta/keyring/) from Drive on disconnect.
    // The keyring directory is a shared recovery artifact that survives disconnects
    // indefinitely. Other devices (or this device after reinstall) need it
    // to recover the entry key. Deleting it here would permanently break
    // key recovery for every connected device.
    let provider = acquire_cloud_provider(&state, Some(&session_state)).ok();
    if disconnect_should_revoke_oauth(provider.as_ref()) {
        if let Some(gdrive) = provider.as_ref().and_then(|p| p.as_gdrive()) {
            let session = gdrive.session.read().await;
            let config = GoogleOAuthConfig::default();
            // Best-effort — log but ignore network failures.
            if let Err(e) = revoke_token(&session.refresh_token, &config).await {
                log::warn!("gdrive_disconnect: token revoke failed (best-effort): {e}");
            }
        }
    }

    apply_disconnect_clear(&state, &session_state)
}

/// The welcome page's clean-up: [`gdrive_disconnect`] for a join that was given up
/// on a device without a journal. Does nothing when there is one, whose sync
/// settings it must never reach.
#[tauri::command]
pub async fn gdrive_disconnect_abandoned_join(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<(), String> {
    let mode = db::get_encryption_mode(&*state.lock()?).map_err(|e| e.to_string())?;
    if mode != db::EncryptionMode::Unset {
        return Ok(());
    }
    gdrive_disconnect(state, session_state).await
}

/// Wipe every file in the cloud `Memlore` Application Data folder.
///
/// Drive's folder-delete cascades, so this is a single API call that
/// removes every journal/keyring payload while preserving the stable root
/// and `.meta/control.json` recovery authority.
///
/// The `disconnect` flag controls what happens to local state:
///
/// - `disconnect = true` → also runs the standard disconnect path
///   (revoke OAuth token, clear `gdrive_refresh_token` + sync provider
///   settings). The user lands back at the disconnected state and can
///   reconnect fresh from any device. This is the safest option when
///   the user wants to "start completely over".
///
/// - `disconnect = false` → keep Drive connected; instead reset every
///   `sync_state` row + media `upload_status` to `pending`, so the next
///   sync cycle re-uploads the device's local data into the now-empty
///   cloud folder. Use case: the user wants this device to become the
///   new "source of truth" without breaking the OAuth session. Note:
///   peer devices that still hold OAuth credentials will continue to
///   push too — the user must coordinate the wipe across devices.
///
/// Returns Ok(()) on success. Missing payload objects are treated as already
/// cleared while the control authority must remain byte-for-byte unchanged.
#[tauri::command]
pub async fn gdrive_wipe_cloud(
    disconnect: bool,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<(), String> {
    // Acquire the single-flight slot so the wipe can't race a concurrent
    // sync cycle. The sync engine could be mid-push, in which case payload
    // deletion + the engine's writes would interleave unpredictably.
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    let (local_generation, device_id) = {
        let conn = state.lock()?;
        (
            db::get_sync_recovery_generation(&conn).map_err(|e| e.to_string())?,
            db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?,
        )
    };
    let provider = acquire_cloud_provider(&state, Some(&session_state))?
        .with_recovery_fence(local_generation, None);

    // Exclusive wipe authority: gen+1 recovery-style lease on control.json so
    // peer normal sync (same pre-wipe gen, no permit) cannot write_file /
    // recreate folders while deletes run. Local SyncInProgressGuard alone is
    // not multi-device. Resume adopts a stranded same-device cloud_cleanup lease.
    let wipe_permit =
        crate::sync::recovery::acquire_or_resume_cloud_cleanup_lease(&provider, &device_id)
            .await
            .map_err(|e| format!("Failed to acquire exclusive cloud cleanup lease: {e}"))?;
    provider.configure_recovery_fence_authority(
        wipe_permit.recovery_generation,
        Some(wipe_permit.clone()),
    );

    // For `keep_connection` mode, reset the local sync ledger FIRST so
    // a failure here leaves the cloud intact (recoverable: the user
    // retries the same button). The reverse order (cloud-wipe first)
    // would leave the user with an empty cloud + stale local "synced"
    // markers, requiring them to manually click "Reset sync status"
    // to recover — a confusing half-state.
    //
    // For `disconnect` mode the local writes are pure cleanup; their
    // failure mode is benign (the cloud is gone whether or not the
    // local DB rows update), so we keep them AFTER the cloud-wipe to
    // preserve the existing gdrive_disconnect ordering.
    //
    // Note: if clear fails mid-flight we intentionally leave the lease
    // held (fail-closed) so peers cannot re-upload into a half-wiped vault.
    // Retry resumes the same-device cloud_cleanup lease.
    if should_recreate_namespace_after_wipe(disconnect) {
        let conn = state.lock()?;
        let _: crate::commands::sync::ResetCounts =
            crate::commands::sync::reset_local_sync_state(&conn)
                .map_err(|e| format!("Failed to reset local sync state: {e}"))?;
        // Clear non-current device rows — their cloud slots are gone after the
        // wipe. The current device row is preserved so device-list UI stays intact.
        // Per CF Memory convention: sync destructive actions reset local state
        // atomically in the same flow.
        let _ = db::delete_non_current_devices(&conn);
        // Mark keyring as dirty so the current device's slot is re-uploaded on
        // the next sync tick (the wipe cascade deleted it from Drive).
        let _ = db::set_setting(&conn, db::KEYRING_DIRTY_KEY, "1");
        // Adopt the advanced wipe generation before cloud deletes finish so a
        // post-wipe sync on this device is not treated as a stale peer.
        db::set_sync_recovery_generation(&conn, wipe_permit.recovery_generation)
            .map_err(|e| format!("Failed to adopt wipe recovery generation: {e}"))?;
    }

    // Delete journal/keyring payloads while preserving the stable root and
    // control.json generation authority (including our exclusive wipe lease).
    if let Err(e) = provider.clear_cloud_preserving_control().await {
        return Err(format!(
            "Failed to clear cloud data (exclusive cleanup lease left held; retry wipe): {e}"
        ));
    }

    // Release only after successful wipe. Failure to release fails closed —
    // peers stay blocked rather than racing a freshly emptied vault.
    crate::sync::recovery::release_recovery_lease(&provider, &wipe_permit)
        .await
        .map_err(|e| {
            format!(
                "Cloud wiped but failed to release cleanup lease (peers blocked until resolved): {e}"
            )
        })?;
    // Drop local permit after release so subsequent ensure_folder_structure
    // uses normal same-gen push (no lease on control).
    provider.configure_recovery_fence_authority(wipe_permit.recovery_generation, None);

    if !should_recreate_namespace_after_wipe(disconnect) {
        // disconnect path: still record the advanced generation if settings
        // survive… but disconnect clears gdrive settings. Local gen update is
        // still useful if the user reconnects without a full DB wipe.
        let conn = state.lock()?;
        let _ = db::set_sync_recovery_generation(&conn, wipe_permit.recovery_generation);
    }

    if !disconnect {
        provider
            .ensure_folder_structure(&device_id)
            .await
            .map_err(|e| format!("Failed to recreate current sync namespace: {e}"))?;
    }

    if disconnect {
        // Clear in-memory session FIRST — that way, if the DB write
        // below fails (locked, disk full, etc.), the next operation
        // can't accidentally use the now-stale session against a
        // revoked token. Mirrors gdrive_disconnect's pattern but
        // explicitly orders the cleanup for fail-safety.
        session_state.clear();
        if let Some(gdrive) = provider.as_gdrive() {
            let session = gdrive.session.read().await;
            let config = GoogleOAuthConfig::default();
            // Best-effort revoke — log but ignore network failures.
            if let Err(e) = revoke_token(&session.refresh_token, &config).await {
                log::warn!("gdrive_wipe_cloud: token revoke failed (best-effort): {e}");
            }
        }
        {
            let conn = state.lock()?;
            clear_gdrive_settings(&conn)?;
        }
    }

    Ok(())
}

/// Single-flight gate for `gdrive_preflight_local_authoritative_recovery`.
///
/// `local_authoritative_preflight` (unlike `cloud_authoritative_begin_staging`
/// and `local_authoritative_rebuild`, which acquire the guard themselves)
/// takes no `SyncInProgressGuard`. If a sync cycle (or any other guard holder:
/// rotation, OAuth connect, cloud wipe) is active, running preflight would
/// race that work and the user can see a misleading "cloud unreadable"
/// blocker. Refuse up-front with the exact `sync_in_progress` string the
/// frontend maps to "A sync is running right now". Hold the returned guard
/// for the whole command so the scheduler cannot start a sync mid-preflight.
fn acquire_recovery_preflight_guard() -> Result<crate::commands::sync::SyncInProgressGuard, String>
{
    crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())
}

/// Prove local completeness and create a recovery backup before a
/// local-authoritative cloud rebuild. Work dir is under app data; the session
/// provider is reconstructed from the live GDrive session.
#[tauri::command]
pub async fn gdrive_preflight_local_authoritative_recovery<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::LocalAuthoritativePreflightResult, String> {
    use tauri::Manager;

    let provider = acquire_cloud_provider(&state, Some(&session_state))?;
    let _sync_guard = acquire_recovery_preflight_guard()?;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    let work_dir = data_dir.join("sync_recovery").join("local_to_cloud");
    std::fs::create_dir_all(&work_dir)
        .map_err(|e| format!("Failed to create recovery work dir: {e}"))?;
    let opts = crate::sync::recovery::LocalAuthoritativePreflightOpts {
        work_dir,
        free_bytes_override: None,
        existing_job_id: None,
        media_dir: data_dir.join("media"),
    };

    // ConnAccess short-locks AppState per DB call so cloud/keyring I/O and
    // media staging downloads never hold the mutex. AppState is Sync, so the
    // future stays Send without block_in_place.
    let result = crate::sync::recovery::local_authoritative_preflight(
        state.inner(),
        &provider,
        &provider,
        &key_state,
        opts,
    )
    .await
    .map_err(|e| e.to_string());
    // Always emit after job-mutating work so Settings hydrates without waiting
    // for an explicit get_sync_recovery_status poll (success and failure).
    emit_current_sync_recovery_status(&app, &state);
    result
}

/// Load V2 keyring material for local-authoritative rebuild in password mode.
///
/// Reconstructs multi-epoch `_content.json` entries from `WRAPPED_CONTENT_LIST`
/// (per-slot wrapped blobs) plus fingerprints from `key_state` — mirroring
/// [`publish_v2_keyring_with_provider`]. Never places the raw compact list into
/// `ContentEntryV2.wrapped_content` or leaves fingerprints empty.
pub(crate) fn load_rebuild_keyring_material(
    conn: &rusqlite::Connection,
    device_id: &str,
    keys: &crate::ContentKeyList,
) -> Result<crate::sync::recovery::LocalAuthoritativeKeyringMaterial, String> {
    use crate::utils::encryption::{derive_sync_key, key_fingerprint};

    let recovery_wrapped = db::get_setting(conn, db::RECOVERY_WRAPPED_MASTER_KEY)
        .map_err(|e| e.to_string())?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "recovery_wrapped_master missing for rebuild keyring".to_string())?;
    let master_fingerprint = db::get_setting(conn, "cloud_master_fingerprint")
        .map_err(|e| e.to_string())?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "cloud_master_fingerprint missing for rebuild keyring".to_string())?;
    let device = db::list_devices(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|d| d.is_current && d.device_id == device_id)
        .ok_or_else(|| "current device row missing for rebuild keyring".to_string())?;
    let created_at = db::get_setting(conn, "recovery_passphrase_created_at")
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(device.created_at);

    const SLOT_HEX: usize = 128;
    const EPOCH_HEX: usize = 8;

    let list_hex = db::get_setting(conn, db::WRAPPED_CONTENT_LIST)
        .map_err(|e| e.to_string())?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "WRAPPED_CONTENT_LIST missing for rebuild keyring".to_string())?;
    if list_hex.len() < SLOT_HEX || list_hex.len() % SLOT_HEX != 0 {
        return Err(format!(
            "WRAPPED_CONTENT_LIST has invalid length {} (expected multiple of {SLOT_HEX})",
            list_hex.len()
        ));
    }

    let n_slots = list_hex.len() / SLOT_HEX;
    let mut content_entries = Vec::with_capacity(n_slots);
    for i in 0..n_slots {
        let slot = &list_hex[i * SLOT_HEX..(i + 1) * SLOT_HEX];
        let epoch_bytes = hex::decode(&slot[..EPOCH_HEX])
            .map_err(|e| format!("rebuild keyring: bad epoch hex in slot {i}: {e}"))?;
        if epoch_bytes.len() != 4 {
            return Err(format!(
                "rebuild keyring: epoch bytes wrong length in slot {i}"
            ));
        }
        let epoch = u32::from_be_bytes([
            epoch_bytes[0],
            epoch_bytes[1],
            epoch_bytes[2],
            epoch_bytes[3],
        ]);
        let wrapped_content = slot[EPOCH_HEX..].to_owned();
        let content_key = keys.keys.get(&epoch).ok_or_else(|| {
            format!(
                "rebuild keyring: cannot compute fingerprint for epoch {epoch}: no such key here"
            )
        })?;
        let content_fingerprint = hex::encode(key_fingerprint(&*derive_sync_key(content_key)));
        content_entries.push(crate::sync::recovery::LocalAuthoritativeContentEntry {
            epoch,
            wrapped_content,
            content_fingerprint,
        });
    }
    content_entries.sort_by_key(|e| e.epoch);
    let content_epoch = content_entries
        .last()
        .map(|e| e.epoch)
        .or_else(|| {
            db::get_setting(conn, db::CONTENT_KEY_EPOCH)
                .ok()
                .flatten()
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(1);
    let master_epoch = db::get_setting(conn, db::KEYRING_V2_LOCAL_EPOCH)
        .map_err(|e| e.to_string())?
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);

    Ok(crate::sync::recovery::LocalAuthoritativeKeyringMaterial {
        recovery_wrapped,
        device_name: device.name,
        master_fingerprint,
        created_at,
        device_created_at: device.created_at,
        last_seen_at: device.last_seen_at.max(device.created_at),
        content_entries,
        content_epoch,
        master_epoch,
    })
}

/// Rebuild every Google Drive channel from this device after a successful
/// local-authoritative preflight (job phase `backup` or resumable `fenced`).
///
/// This is the single orchestrator that replaces composing
/// `gdrive_wipe_cloud(false)` + `sync_repair_from_this_device`. It acquires
/// the recovery fence (`local_to_cloud`), clears cloud payloads while
/// preserving control authority, adopts all local content, uploads every
/// channel, and advances the job to `transfer` for Task 3 verification.
#[tauri::command]
pub async fn gdrive_rebuild_cloud_from_local<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::LocalAuthoritativeRebuildResult, String> {
    use tauri::Manager;

    let provider = std::sync::Arc::new(acquire_cloud_provider(&state, Some(&session_state))?);

    // The keys before the connection, as everywhere: the other order can wait
    // for an entry command for good.
    let sync_key = key_state.with_sync_key(|k| Ok(*k))?;
    // The upload seals media with this copy. The app's own keys would seal it
    // one derivation short, and no reader of a sync could open it.
    let engine_keys = key_state.snapshot_for_engine()?;
    let (job_id, device_id, keyring_material) = {
        // With the raw master and database key: only for this block.
        let keys = key_state.content_key_list()?;
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "No active local-to-cloud recovery job. Run preflight first.".to_string()
            })?;
        if job.operation != crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION {
            return Err("Active recovery job is not local_to_cloud".to_string());
        }
        let device_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
        // Material must reconstruct a valid multi-epoch content list.
        let keyring = Some(load_rebuild_keyring_material(&conn, &device_id, &keys)?);
        (job.id, device_id, keyring)
    };

    let media_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?
        .join("media");
    let provider_for_clear = provider.clone();

    let result = crate::sync::recovery::local_authoritative_rebuild(
        &*state,
        provider.clone(),
        provider.as_ref(),
        &device_id,
        &sync_key,
        &engine_keys,
        crate::sync::recovery::LocalAuthoritativeRebuildOpts {
            job_id,
            keyring: keyring_material,
            media_dir,
        },
        move || async move { provider_for_clear.clear_cloud_preserving_control().await },
    )
    .await
    .map_err(|e| e.to_string());
    emit_current_sync_recovery_status(&app, &state);
    result
}

/// Verify the rebuilt cloud, release the recovery fence, run one normal sync,
/// and complete the local-to-cloud recovery job. Resumable from `transfer`
/// through `fence_release_pending`.
#[tauri::command]
pub async fn gdrive_finalize_local_authoritative_recovery<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::LocalAuthoritativeVerifyResult, String> {
    let provider = std::sync::Arc::new(acquire_cloud_provider(&state, Some(&session_state))?);

    // Before the connection: see `gdrive_rebuild_cloud_from_local`.
    let sync_key = key_state
        .with_sync_key(|k| Ok(*k))
        .map_err(|e| format!("sync key unavailable: {e}"))?;
    // The sync at the end reads peers' entries under the connection: it gets a
    // copy, as every normal sync does.
    let engine_keys = key_state.snapshot_for_engine()?;
    let (job_id, device_id, expect_keyring) = {
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "No active local-to-cloud recovery job. Run rebuild first.".to_string()
            })?;
        if job.operation != crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION {
            return Err("Active recovery job is not local_to_cloud".to_string());
        }
        let device_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
        let expect_keyring = db::get_setting(&conn, db::RECOVERY_WRAPPED_MASTER_KEY)
            .map_err(|e| e.to_string())?
            .is_some();
        (job.id, device_id, expect_keyring)
    };

    let result = crate::sync::recovery::local_authoritative_verify_and_finalize(
        &*state,
        provider.clone(),
        provider.as_ref(),
        &device_id,
        &sync_key,
        &engine_keys,
        crate::sync::recovery::LocalAuthoritativeVerifyOpts {
            job_id,
            expect_keyring,
        },
    )
    .await
    .map_err(|e| e.to_string());
    emit_current_sync_recovery_status(&app, &state);
    result
}

/// Begin a cloud-authoritative local restore: acquire the single-flight
/// sync guard, write an automatic recovery backup, open a migrated
/// SQLCipher staging database keyed with the current per-device `db_key`,
/// and preserve device-local settings outside the staged dataset.
///
/// Never writes to Google Drive. Leaves the active vault open until a later
/// atomic commit step. Materialize (Task 2) starts from the resulting
/// job phase `backup`.
#[tauri::command]
pub async fn gdrive_begin_cloud_authoritative_staging<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::CloudAuthoritativeStagingResult, String> {
    use tauri::Manager;

    let provider = acquire_cloud_provider(&state, Some(&session_state))?;
    // `cloud_authoritative_begin_staging` owns the real SyncInProgressGuard
    // (first statement, `sync/recovery.rs`) — acquiring it here too would
    // self-refuse every call. Fast-fail before the cloud inventory estimate
    // so a running sync is reported immediately.
    if crate::commands::sync::is_sync_in_progress() {
        return Err(crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string());
    }

    let work_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?
        .join("sync_recovery")
        .join("cloud_to_local");
    std::fs::create_dir_all(&work_dir)
        .map_err(|e| format!("Failed to create recovery work dir: {e}"))?;
    // Prefer cloud inventory for disk preflight so empty local vaults do not
    // under-budget a large cloud restore. It lies in the folder of the cloud's
    // generation, which can be ahead of this device.
    if let Ok(Some(control)) = crate::sync::recovery::read_sync_control(&provider).await {
        provider.configure_recovery_fence_authority(control.recovery_generation, None);
    }
    let cloud_media_bytes_estimate =
        crate::sync::recovery::estimate_cloud_media_bytes_for_preflight(&provider)
            .await
            .ok();
    let opts = crate::sync::recovery::CloudAuthoritativeStagingOpts {
        work_dir,
        free_bytes_override: None,
        existing_job_id: None,
        cloud_media_bytes_estimate,
    };

    // ConnAccess short-locks AppState per DB call; keyring/control-plane
    // probes run without the mutex. AppState is Sync, so the future stays
    // Send without block_in_place.
    let result = crate::sync::recovery::cloud_authoritative_begin_staging(
        state.inner(),
        &provider,
        &key_state,
        opts,
    )
    .await
    .map_err(|e| e.to_string());
    emit_current_sync_recovery_status(&app, &state);
    result
}

/// Stream every cloud channel into the staging vault and verify counts.
/// Requires an active `cloud_to_local` job at phase `backup` (or resumable
/// materialize phases). Never writes to Drive; never mutates the active vault.
#[tauri::command]
pub async fn gdrive_materialize_cloud_authoritative_staging<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::CloudAuthoritativeMaterializeResult, String> {
    let provider = std::sync::Arc::new(acquire_cloud_provider(&state, Some(&session_state))?);

    // Short lock: validate job + build opts, then release before long I/O.
    // The keys before it: see `gdrive_rebuild_cloud_from_local`.
    let content_key = key_state
        .with_sync_key(|k| Ok(*k))
        .map_err(|e| format!("content/sync key unavailable: {e}"))?;
    let (staging, device_id) = {
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                "No active cloud-to-local recovery job. Run begin staging first.".to_string()
            })?;
        if job.operation != crate::sync::recovery::CLOUD_TO_LOCAL_OPERATION {
            return Err("Active recovery job is not cloud_to_local".to_string());
        }
        // Real cloud generation from verified_counts — never job.recovery_generation
        // alone (that column is max(cloud, 1) for DB CHECK).
        let cloud_gen = crate::sync::recovery::cloud_recovery_generation_from_job(&job);
        let staging = crate::sync::recovery::staging_result_from_job(&job, cloud_gen)?;
        let device_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
        (staging, device_id)
    };

    let keyring = provider.clone();

    // ConnAccess short-locks AppState only for job phase updates; pull/media
    // I/O runs without holding the DB mutex. block_in_place is required because
    // the materialize future holds a staging `Connection` across `.await`
    // (rusqlite Connection is !Send).
    let result = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(crate::sync::recovery::cloud_authoritative_materialize(
                &*state,
                provider,
                // GDriveProvider implements KeyringV2Io for control-plane reads.
                keyring.as_ref(),
                &key_state,
                crate::sync::recovery::CloudAuthoritativeMaterializeOpts {
                    staging,
                    device_id,
                    content_key,
                },
            ))
            .map_err(|e| e.to_string())
    });
    emit_current_sync_recovery_status(&app, &state);
    result
}

/// Atomically replace the active vault + media with the verified staging pair,
/// restore preserved device-local settings, reopen through `AppState`, emit a
/// refresh event, run one normal sync, and delete rollback files only on success.
#[tauri::command]
pub async fn gdrive_commit_cloud_authoritative_restore<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<crate::sync::recovery::CloudAuthoritativeCommitResult, String> {
    use tauri::Manager;

    let provider = std::sync::Arc::new(acquire_cloud_provider(&state, Some(&session_state))?);

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    let active_db_path = data_dir.join("memlore.db");
    let active_media_path = data_dir.join("media");

    // For the sync at the end (see `gdrive_finalize_local_authoritative_recovery`).
    // Here, so that a lock cannot stop this between the swap and that sync.
    let engine_keys = key_state.snapshot_for_engine()?;

    // An earlier run may have replaced the vault already and stopped in the
    // sync at the end: then only that is left to do.
    let after_swap = {
        let sync_key = key_state.with_sync_key(|k| Ok(*k))?;
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn).map_err(|e| e.to_string())?;
        match job {
            Some(job) if crate::sync::recovery::restore_found_nothing(&job) => {
                return Err("this restore found no data of any device in the cloud; \
                            cancel it and start again"
                    .to_string());
            }
            Some(job) => {
                let plan = crate::sync::recovery::swap_plan_from_job(
                    &job,
                    &active_db_path,
                    &active_media_path,
                );
                match plan {
                    Ok(plan) if crate::sync::recovery::restore_is_swapped_in(&job, &plan) => {
                        let generation =
                            crate::sync::recovery::cloud_recovery_generation_from_job(&job);
                        let staging =
                            crate::sync::recovery::staging_result_from_job(&job, generation)?;
                        provider.configure_recovery_fence_authority(generation, None);
                        Some(crate::sync::recovery::CloudAuthoritativeFinalizeOpts {
                            job_id: job.id,
                            device_id: db::get_or_create_device_id(&conn)
                                .map_err(|e| e.to_string())?,
                            content_key: sync_key,
                            verified_counts: String::new(),
                            active_db_path: plan.active_db_path,
                            active_media_path: plan.active_media_path,
                            rollback_db_path: plan.rollback_db_path,
                            rollback_media_path: plan.rollback_media_path,
                            backup_path: staging.backup_path,
                            staging_path: staging.staging_path,
                        })
                    }
                    _ => None,
                }
            }
            None => None,
        }
    };
    if let Some(opts) = after_swap {
        return finish_cloud_restore(&app, &state, provider, &engine_keys, opts).await;
    }

    let (staging, device_id, content_key, active_conn) = {
        // Take the live connection out of AppState so we can checkpoint+close
        // it before the filesystem rename. A temporary in-memory placeholder
        // keeps other commands from racing on a half-closed handle.
        let placeholder =
            rusqlite::Connection::open_in_memory().map_err(|e| format!("placeholder conn: {e}"))?;
        let active_conn = {
            let mut guard = state.lock()?;
            std::mem::replace(&mut *guard, placeholder)
        };

        let restore_on_err = |conn: rusqlite::Connection, msg: String| -> String {
            let _ = state.set_connection(conn);
            msg
        };

        let job = match db::find_active_sync_recovery_job(&active_conn) {
            Ok(Some(j)) => j,
            Ok(None) => {
                return Err(restore_on_err(
                    active_conn,
                    "No active cloud-to-local recovery job. Run materialize first.".to_string(),
                ));
            }
            Err(e) => return Err(restore_on_err(active_conn, e.to_string())),
        };
        if job.operation != crate::sync::recovery::CLOUD_TO_LOCAL_OPERATION {
            return Err(restore_on_err(
                active_conn,
                "Active recovery job is not cloud_to_local".to_string(),
            ));
        }
        if job.phase != "verify" && job.phase != "commit" {
            return Err(restore_on_err(
                active_conn,
                format!(
                    "cloud-authoritative commit requires phase verify|commit (got {})",
                    job.phase
                ),
            ));
        }

        // Real cloud generation from verified_counts — never promote from
        // job.recovery_generation (CHECK forces ≥1 even when cloud is 0).
        let cloud_gen = crate::sync::recovery::cloud_recovery_generation_from_job(&job);
        let staging = match crate::sync::recovery::staging_result_from_job(&job, cloud_gen) {
            Ok(s) => s,
            Err(e) => return Err(restore_on_err(active_conn, e)),
        };
        let device_id = match db::get_or_create_device_id(&active_conn) {
            Ok(id) => id,
            Err(e) => return Err(restore_on_err(active_conn, e.to_string())),
        };
        let content_key = match key_state.with_sync_key(|k| Ok(*k)) {
            Ok(k) => k,
            Err(e) => {
                return Err(restore_on_err(
                    active_conn,
                    format!("content/sync key unavailable: {e}"),
                ));
            }
        };
        (staging, device_id, content_key, active_conn)
    };

    // The restored vault has the generation of the cloud, not the one this
    // provider was made with. The sync at the end must use the same.
    provider.configure_recovery_fence_authority(staging.cloud_recovery_generation, None);

    // Swap + reopen only first so AppState is not left on an empty placeholder
    // during the long post-commit normal sync.
    let commit_result = crate::sync::recovery::cloud_authoritative_commit(
        active_conn,
        provider.clone(),
        &key_state,
        crate::sync::recovery::CloudAuthoritativeCommitOpts {
            staging: staging.clone(),
            active_db_path: active_db_path.clone(),
            active_media_path,
            device_id: device_id.clone(),
            content_key,
            run_post_commit_sync: false,
        },
    )
    .await;

    let (new_conn, swap_result) = match commit_result {
        Ok(pair) => pair,
        Err(e) => {
            // Attempt to reopen whatever is on disk (rolled back or not).
            let _ = reopen_active_vault_into_state(&state, &key_state, &active_db_path);
            emit_current_sync_recovery_status(&app, &state);
            let details = e.diagnostics.iter().map(|detail| format!("; {detail}"));
            return Err(e.to_string() + &details.collect::<String>());
        }
    };

    // Install the promoted vault immediately after swap/reopen so AppState
    // never remains on the empty in-memory placeholder during post-sync.
    state.set_connection(new_conn)?;

    finish_cloud_restore(
        &app,
        &state,
        provider,
        &engine_keys,
        crate::sync::recovery::CloudAuthoritativeFinalizeOpts {
            job_id: swap_result.job_id,
            device_id,
            content_key,
            verified_counts: String::new(), // filled from job row inside finalize
            active_db_path: swap_result.active_db_path,
            active_media_path: swap_result.active_media_path,
            rollback_db_path: swap_result.rollback_db_path,
            rollback_media_path: swap_result.rollback_media_path,
            backup_path: swap_result.backup_path,
            staging_path: staging.staging_path,
        },
    )
    .await
}

/// The last step of a restore, with the restored vault in use: one normal sync,
/// then the job is done and the files for the way back go.
async fn finish_cloud_restore<R: Runtime>(
    app: &AppHandle<R>,
    state: &State<'_, AppState>,
    provider: std::sync::Arc<CloudProvider>,
    engine_keys: &EncryptionKeyState,
    opts: crate::sync::recovery::CloudAuthoritativeFinalizeOpts,
) -> Result<crate::sync::recovery::CloudAuthoritativeCommitResult, String> {
    // Re-acquire single-flight while finalize runs (commit guard already dropped).
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;

    // Post-commit normal sync with the real AppState connection (short locks).
    let finalize_result = crate::sync::recovery::cloud_authoritative_finalize_after_swap(
        state.inner(),
        provider,
        engine_keys,
        opts,
    )
    .await;

    match finalize_result {
        Ok(result) => {
            let _ = app.emit(
                "xj://cloud-restore-committed",
                serde_json::json!({
                    "jobId": result.job_id,
                    "status": result.status,
                    "phase": result.phase,
                }),
            );
            // Job should be completed — emit null / inactive so FE clears chrome.
            emit_current_sync_recovery_status(app, state);
            Ok(result)
        }
        Err(e) => {
            // Vault already swapped and installed; surface Err so FE does not
            // treat a failed post-commit as success. Rollback files retained.
            emit_current_sync_recovery_status(app, state);
            Err(e.to_string())
        }
    }
}

fn reopen_active_vault_into_state(
    state: &State<'_, AppState>,
    key_state: &State<'_, EncryptionKeyState>,
    active_db_path: &std::path::Path,
) -> Result<(), String> {
    let db_key = key_state
        .with_db_key(|k| Ok(*k))
        .map_err(|e| format!("db_key unavailable: {e}"))?;
    let conn = crate::sync::recovery::open_cloud_authoritative_staging_db(active_db_path, &db_key)?;
    state.set_connection(conn)
}

// ─── Recovery status / resume / cancel-safe (Phase 4 Task 1) ─────────────────

/// Tauri event for recovery job snapshot changes. Payload is
/// `Option<SyncRecoveryStatus>` (null when no active job).
pub const SYNC_RECOVERY_STATUS_EVENT: &str = "sync:recovery-status-changed";

/// Next invoke step for an interrupted or in-progress recovery job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncRecoveryStep {
    LocalPreflight,
    LocalRebuild,
    LocalFinalize,
    CloudBeginStaging,
    CloudMaterialize,
    CloudCommit,
}

/// Classifies a recovery failure for UI copy and control enablement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncRecoveryErrorClass {
    /// Transient / network / mid-transfer — user can retry resume.
    Retryable,
    /// Hard stop until the user fixes a blocker (force re-pair, competing
    /// recovery, generation mismatch, rotation).
    Terminal,
    /// Preflight gate failed (disk, media completeness, keyring/cloud
    /// readability). User must resolve then re-run preflight.
    PreflightBlocker,
}

/// UI-facing snapshot of the active (or most recent non-completed) recovery job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRecoveryStatus {
    pub job_id: i64,
    /// `local_to_cloud` | `cloud_to_local`
    pub operation: String,
    pub phase: String,
    /// `pending` | `running` | `failed` | `completed`
    pub status: String,
    pub recovery_generation: i64,
    pub backup_path: Option<String>,
    /// Only after a cancel: the folder with staged originals that may be cut
    /// off ([`crate::sync::recovery::recovered_media_dir`]), when it has any.
    #[serde(default)]
    pub kept_media_path: Option<String>,
    pub staging_path: Option<String>,
    /// Parsed `verified_counts` JSON object (channel counts, media totals, …).
    pub verified_counts: serde_json::Value,
    pub last_error: Option<String>,
    /// True while status ≠ completed — keep visible outside collapsed help.
    pub is_active: bool,
    /// Normal Sync Now / push must stay disabled.
    pub blocks_normal_sync: bool,
    pub can_resume: bool,
    /// True only when abandoning leaves cloud + local consistent (no live
    /// fence, no mid-swap).
    pub can_cancel_safely: bool,
    /// Cancel brings back the vault that a restore had replaced, or has done so.
    #[serde(default)]
    pub undoes_restore: bool,
    pub next_step: Option<SyncRecoveryStep>,
    pub error_class: Option<SyncRecoveryErrorClass>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn recovery_phase_rank(phase: &str) -> u8 {
    match phase {
        "created" => 0,
        "preflight" => 1,
        "backup" => 2,
        "fenced" => 3,
        "transfer" => 4,
        "verify" => 5,
        "commit" => 6,
        "finalize" => 7,
        "fence_release_pending" => 8,
        _ => 255,
    }
}

fn classify_recovery_error(message: &str) -> SyncRecoveryErrorClass {
    let lower = message.to_ascii_lowercase();
    if lower.contains("force re-pair")
        || lower.contains("force_re_pair")
        || lower.contains("competing recovery")
        || lower.contains("competing")
        || lower.contains("rotation")
        || lower.contains("generation")
        || lower.contains("recovery_generation")
    {
        return SyncRecoveryErrorClass::Terminal;
    }
    if lower.contains("insufficient")
        || lower.contains("media incomplete")
        || lower.contains("missing media")
        || lower.contains("corrupt")
        || lower.contains("unreadable")
        || lower.contains("disk")
    {
        return SyncRecoveryErrorClass::PreflightBlocker;
    }
    SyncRecoveryErrorClass::Retryable
}

fn next_recovery_step(operation: &str, phase: &str) -> Option<SyncRecoveryStep> {
    match operation {
        crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION => match phase {
            "created" | "preflight" => Some(SyncRecoveryStep::LocalPreflight),
            "backup" | "fenced" => Some(SyncRecoveryStep::LocalRebuild),
            // Rebuild is a no-op success once phase ≥ transfer; finalize owns
            // verify → fence_release_pending.
            "transfer" | "verify" | "commit" | "finalize" | "fence_release_pending" => {
                Some(SyncRecoveryStep::LocalFinalize)
            }
            _ => None,
        },
        crate::sync::recovery::CLOUD_TO_LOCAL_OPERATION => match phase {
            "created" | "preflight" => Some(SyncRecoveryStep::CloudBeginStaging),
            "backup" => Some(SyncRecoveryStep::CloudMaterialize),
            "transfer" => Some(SyncRecoveryStep::CloudMaterialize),
            "verify" | "commit" | "finalize" | "fence_release_pending" => {
                Some(SyncRecoveryStep::CloudCommit)
            }
            // local_to_cloud-only phase should not appear for cloud jobs.
            "fenced" => Some(SyncRecoveryStep::CloudMaterialize),
            _ => None,
        },
        _ => None,
    }
}

fn can_cancel_recovery_safely(operation: &str, phase: &str) -> bool {
    let rank = recovery_phase_rank(phase);
    match operation {
        // The cloud is wiped from `fenced` on. Abandon only before that, or
        // half of it stays gone.
        crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION => rank < recovery_phase_rank("fenced"),
        // Staging discard is safe until atomic local swap (`commit`). There the
        // files have to tell: see `sync_recovery_status`.
        crate::sync::recovery::CLOUD_TO_LOCAL_OPERATION => rank < recovery_phase_rank("commit"),
        _ => false,
    }
}

pub(crate) fn sync_recovery_status_from_job(job: &db::SyncRecoveryJobRow) -> SyncRecoveryStatus {
    let is_active = job.status != "completed";
    let next_step = if is_active {
        next_recovery_step(&job.operation, &job.phase)
    } else {
        None
    };
    // Then cancel brings back the vault from before, also after the swap.
    let found_nothing = crate::sync::recovery::restore_found_nothing(job);
    let can_cancel_safely =
        is_active && (found_nothing || can_cancel_recovery_safely(&job.operation, &job.phase));
    let error_class = job
        .last_error
        .as_deref()
        .filter(|e| !e.is_empty() && *e != "cancelled")
        .map(classify_recovery_error);
    // Resume only for in-flight or retryable failures. Terminal / preflight
    // blockers require the user to fix the underlying issue (or re-run a
    // fresh preflight), not hammer Resume. After the fence of a rebuild there
    // is no fresh preflight and no cancel, and half of the cloud may be gone:
    // only another recovery that took over ends it.
    let past_fence = job.operation == crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION
        && recovery_phase_rank(&job.phase) >= recovery_phase_rank("fenced");
    let taken_over = job
        .last_error
        .as_deref()
        .is_some_and(|e| e.to_ascii_lowercase().contains("competing"));
    // The same after a restore replaced the vault. An empty one must not go on:
    // its sync would take this device's entries out of the cloud.
    let past_swap = job.operation == crate::sync::recovery::CLOUD_TO_LOCAL_OPERATION
        && recovery_phase_rank(&job.phase) >= recovery_phase_rank("commit");
    let can_resume = is_active
        && next_step.is_some()
        && !(found_nothing && next_step == Some(SyncRecoveryStep::CloudCommit))
        && ((past_fence && !taken_over)
            || past_swap
            || !matches!(
                error_class,
                Some(SyncRecoveryErrorClass::Terminal | SyncRecoveryErrorClass::PreflightBlocker)
            ));
    let verified_counts =
        serde_json::from_str(&job.verified_counts).unwrap_or_else(|_| serde_json::json!({}));

    SyncRecoveryStatus {
        job_id: job.id,
        operation: job.operation.clone(),
        phase: job.phase.clone(),
        status: job.status.clone(),
        recovery_generation: job.recovery_generation,
        backup_path: job.backup_path.clone(),
        kept_media_path: None,
        staging_path: job.staging_path.clone(),
        verified_counts,
        last_error: job.last_error.clone(),
        is_active,
        blocks_normal_sync: is_active,
        can_resume,
        can_cancel_safely,
        undoes_restore: found_nothing && past_swap,
        next_step,
        error_class,
        created_at: job.created_at,
        updated_at: job.updated_at,
    }
}

/// The status of `job` of the vault at `conn`. At `commit` only its files say
/// whether the restore replaced it. If it did not, the user may cancel, and
/// without the staged database there is nothing to resume.
fn sync_recovery_status(
    conn: &rusqlite::Connection,
    job: &db::SyncRecoveryJobRow,
) -> SyncRecoveryStatus {
    use crate::sync::recovery;

    let mut status = sync_recovery_status_from_job(job);
    let plan = conn
        .path()
        .filter(|path| !path.is_empty())
        .and_then(|path| {
            let active_db_path = std::path::Path::new(path);
            let media = active_db_path.with_file_name("media");
            recovery::swap_plan_from_job(job, active_db_path, &media).ok()
        });
    if let Some(plan) = plan {
        if status.is_active && recovery::restore_never_swapped(job, &plan) {
            status.can_cancel_safely = true;
            status.can_resume &= plan.staging_db_path.is_file();
        }
    }
    status
}

fn read_sync_recovery_status(
    conn: &rusqlite::Connection,
) -> Result<Option<SyncRecoveryStatus>, String> {
    let job = db::find_active_sync_recovery_job(conn).map_err(|e| e.to_string())?;
    Ok(job.map(|j| sync_recovery_status(conn, &j)))
}

fn emit_sync_recovery_status<R: Runtime>(app: &AppHandle<R>, status: Option<&SyncRecoveryStatus>) {
    if let Err(e) = app.emit(SYNC_RECOVERY_STATUS_EVENT, status) {
        log::warn!("emit_sync_recovery_status: failed to emit {SYNC_RECOVERY_STATUS_EVENT}: {e}");
    }
}

/// Read the active job (if any) and emit `sync:recovery-status-changed`.
/// Best-effort: lock / read failures are logged and never fail the caller.
fn emit_current_sync_recovery_status<R: Runtime>(app: &AppHandle<R>, state: &AppState) {
    match state.lock() {
        Ok(conn) => match read_sync_recovery_status(&conn) {
            Ok(status) => emit_sync_recovery_status(app, status.as_ref()),
            Err(e) => log::warn!("emit_current_sync_recovery_status: read failed: {e}"),
        },
        Err(e) => log::warn!("emit_current_sync_recovery_status: lock failed: {e}"),
    }
}

/// Snapshot the active authoritative recovery job (if any). Returns `null`
/// when no non-completed job exists so Settings can hide recovery chrome.
#[tauri::command]
pub fn get_sync_recovery_status(
    state: State<'_, AppState>,
) -> Result<Option<SyncRecoveryStatus>, String> {
    let conn = state.lock()?;
    read_sync_recovery_status(&conn)
}

/// Cancel-safe abandon of an incomplete recovery job.
///
/// Only succeeds when [`SyncRecoveryStatus::can_cancel_safely`] is true —
/// before a live remote fence (local→cloud) or before local vault swap
/// (cloud→local), also in the phase `commit` when the files show that the swap
/// did not happen or was taken back. Discards local staging when present; never
/// mutates Drive.
///
/// After a swap it succeeds for one case only: an older build replaced the
/// vault with an empty one ([`crate::sync::recovery::restore_found_nothing`]).
/// The vault from before comes back, and the returned `backup_path` is the
/// backup of what was written in the empty one.
///
/// `async`: it can copy media and write that backup, which would freeze the
/// window on the main thread.
#[tauri::command(async)]
pub fn gdrive_cancel_sync_recovery<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<SyncRecoveryStatus, String> {
    use tauri::Manager;

    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data dir: {e}"))?;
    if let Some(status) = undo_empty_restore(&state, &key_state, &data_dir)? {
        emit_sync_recovery_status(&app, None);
        return Ok(status);
    }
    let status = {
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "No active recovery job to cancel".to_string())?;
        let status = sync_recovery_status(&conn, &job);
        if !status.can_cancel_safely {
            return Err(format!(
                "recovery cancel is not safe at phase {} (operation {}); resume instead",
                status.phase, status.operation
            ));
        }
        // A build up to v0.3.0 could wipe the cloud before it reached `fenced`,
        // and a check can stop because a download could not be kept: an original
        // in the staging folder may be the last copy. What cannot be kept stays,
        // with the job, so that the user can try again.
        if job.operation == crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION {
            if let Some(staging) = job.staging_path.as_deref() {
                crate::sync::recovery::adopt_staged_media(
                    &conn,
                    &std::path::Path::new(staging).join("media"),
                    &data_dir.join("media"),
                )
                .map_err(|e| format!("recovery not cancelled, nothing was deleted: {e}"))?;
            }
        }
        // Best-effort discard of local staging / incomplete media downloads.
        if let Some(staging) = job.staging_path.as_deref() {
            let path = std::path::Path::new(staging);
            if path.exists() {
                if let Err(e) = std::fs::remove_dir_all(path) {
                    log::warn!(
                        "gdrive_cancel_sync_recovery: failed to remove staging {staging}: {e}"
                    );
                }
            }
        }
        db::cancel_sync_recovery_job(&conn, job.id).map_err(|e| e.to_string())?;
        let cancelled = db::get_sync_recovery_job(&conn, job.id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "cancelled recovery job missing".to_string())?;
        let mut status = sync_recovery_status_from_job(&cancelled);
        if job.operation == crate::sync::recovery::LOCAL_TO_CLOUD_OPERATION {
            let folder = crate::sync::recovery::recovered_media_dir(&data_dir.join("media"));
            let has_files = std::fs::read_dir(&folder).is_ok_and(|mut dir| dir.next().is_some());
            status.kept_media_path = has_files.then(|| folder.to_string_lossy().into_owned());
        }
        status
    };
    // Active job is gone — emit null so FE clears recovery chrome.
    emit_sync_recovery_status(&app, None);
    Ok(status)
}

/// `None` when the active job is not a restore that replaced the vault with
/// nothing. An error when that cannot be told.
fn undo_empty_restore(
    state: &State<'_, AppState>,
    key_state: &State<'_, EncryptionKeyState>,
    data_dir: &std::path::Path,
) -> Result<Option<SyncRecoveryStatus>, String> {
    use crate::sync::recovery;

    let active_db_path = data_dir.join("memlore.db");
    let (job, plan) = {
        let conn = state.lock()?;
        let Some(job) = db::find_active_sync_recovery_job(&conn).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if !recovery::restore_found_nothing(&job) {
            return Ok(None);
        }
        let plan = recovery::swap_plan_from_job(&job, &active_db_path, &data_dir.join("media"))?;
        if !recovery::restore_is_swapped_in(&job, &plan) {
            // A vault from before lies aside, and there is a staging database as
            // well: the restore was begun again after the swap, or never got to
            // it. Without the job an empty vault would sync.
            if job.phase == "commit" && plan.rollback_db_path.is_file() {
                return Err("recovery not cancelled: whether the restore replaced \
                            this vault is unknown"
                    .to_string());
            }
            return Ok(None);
        }
        (job, plan)
    };
    let _sync_guard = crate::commands::sync::SyncInProgressGuard::try_acquire()
        .ok_or_else(|| crate::commands::sync::SYNC_IN_PROGRESS_ERR.to_string())?;
    let db_key = key_state.with_db_key(|k| Ok(*k))?;
    let empty = {
        let placeholder =
            rusqlite::Connection::open_in_memory().map_err(|e| format!("placeholder conn: {e}"))?;
        std::mem::replace(&mut *state.lock()?, placeholder)
    };
    match recovery::undo_empty_cloud_restore(empty, &job, &plan, &db_key) {
        Ok((conn, backup_path)) => {
            state.set_connection(conn)?;
            let mut status = sync_recovery_status_from_job(&db::SyncRecoveryJobRow {
                status: "completed".to_string(),
                last_error: Some("cancelled".to_string()),
                ..job
            });
            status.backup_path = Some(backup_path.to_string_lossy().into_owned());
            Ok(Some(status))
        }
        Err(e) => {
            reopen_active_vault_into_state(state, key_state, &active_db_path)?;
            Err(e)
        }
    }
}

/// Resume-level single-flight. Distinct from `SyncInProgressGuard` so a
/// resume that dispatches a preflight step does not double-acquire the sync
/// slot (the preflight gate takes that guard itself).
static RESUME_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
struct ResumeInFlightGuard;

impl ResumeInFlightGuard {
    fn try_acquire() -> Result<Self, String> {
        if RESUME_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Ok(Self)
        } else {
            Err("resume already running".into())
        }
    }
}

impl Drop for ResumeInFlightGuard {
    fn drop(&mut self) {
        RESUME_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Claim the resume slot then flip the job to `running`. The loser never
/// writes the row.
fn try_begin_resume(
    conn: &rusqlite::Connection,
    job_id: i64,
) -> Result<ResumeInFlightGuard, String> {
    let guard = ResumeInFlightGuard::try_acquire()?;
    db::mark_sync_recovery_job_running(conn, job_id).map_err(|e| e.to_string())?;
    Ok(guard)
}

#[cfg(test)]
static RESUME_GUARD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Resume an interrupted recovery job by dispatching the next workflow step.
///
/// Re-enters the same phase commands used for start; those paths are
/// idempotent and re-read the persisted job row. Returns the post-step
/// status snapshot (may still be active when more steps remain).
#[tauri::command]
pub async fn gdrive_resume_sync_recovery<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
    key_state: State<'_, EncryptionKeyState>,
) -> Result<SyncRecoveryStatus, String> {
    let _resume_guard;
    let (job_id, next) = {
        let conn = state.lock()?;
        let job = db::find_active_sync_recovery_job(&conn)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "No active recovery job to resume".to_string())?;
        let status = sync_recovery_status(&conn, &job);
        if !status.can_resume {
            return Err(format!(
                "recovery job {} cannot be resumed (status={}, phase={})",
                status.job_id, status.status, status.phase
            ));
        }
        let next = status
            .next_step
            .ok_or_else(|| "recovery job has no next step".to_string())?;
        // Leave any stuck "failed" snapshot immediately so the UI shows
        // progress while the long step is in flight.
        _resume_guard = try_begin_resume(&conn, job.id)?;
        let running = db::get_sync_recovery_job(&conn, job.id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "recovery job missing after mark running".to_string())?;
        let running_status = sync_recovery_status(&conn, &running);
        emit_sync_recovery_status(&app, Some(&running_status));
        (job.id, next)
    };

    // Dispatch one step — callers may re-invoke until status is no longer active.
    // Nested step commands also emit; final snapshot below is authoritative.
    let step_result: Result<(), String> = match next {
        SyncRecoveryStep::LocalPreflight => gdrive_preflight_local_authoritative_recovery(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
        SyncRecoveryStep::LocalRebuild => gdrive_rebuild_cloud_from_local(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
        SyncRecoveryStep::LocalFinalize => gdrive_finalize_local_authoritative_recovery(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
        SyncRecoveryStep::CloudBeginStaging => gdrive_begin_cloud_authoritative_staging(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
        SyncRecoveryStep::CloudMaterialize => gdrive_materialize_cloud_authoritative_staging(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
        SyncRecoveryStep::CloudCommit => gdrive_commit_cloud_authoritative_restore(
            app.clone(),
            state.clone(),
            session_state.clone(),
            key_state.clone(),
        )
        .await
        .map(|_| ()),
    };

    if let Err(err) = step_result {
        // Bookkeeping must never mask the step error: log and still return
        // `err` so the caller sees why the step was refused.
        match state.lock() {
            Ok(conn) => {
                if let Err(e) = record_refused_resume_step(&conn, job_id, &err) {
                    log::warn!("gdrive_resume_sync_recovery: could not record refused step: {e}");
                }
            }
            Err(e) => log::warn!("gdrive_resume_sync_recovery: lock failed after refusal: {e}"),
        }
        emit_current_sync_recovery_status(&app, &state);
        return Err(err);
    }

    let status = {
        let conn = state.lock()?;
        // Prefer still-active job; fall back to latest row after completion.
        match db::find_active_sync_recovery_job(&conn).map_err(|e| e.to_string())? {
            Some(job) => sync_recovery_status(&conn, &job),
            None => {
                let latest = db::find_latest_sync_recovery_job(&conn)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "recovery job missing after resume step".to_string())?;
                sync_recovery_status_from_job(&latest)
            }
        }
    };
    emit_sync_recovery_status(
        &app,
        if status.is_active {
            Some(&status)
        } else {
            None
        },
    );
    Ok(status)
}

/// Persist a resume-step refusal on the job when the step never reached the
/// recovery module.
///
/// A step command can bail before the module writes anything to the job
/// (`sync_in_progress` from the preflight gate, "Not connected to Google
/// Drive", …). `gdrive_resume_sync_recovery` marks the row `running` with a
/// cleared `last_error` before dispatch, so without this the UI would show an
/// in-progress recovery nobody is driving. Only a job the module left
/// untouched (`running`, no error) is failed here — a failure the module
/// recorded itself carries the better classification and must win.
fn record_refused_resume_step(
    conn: &rusqlite::Connection,
    job_id: i64,
    err: &str,
) -> Result<(), String> {
    let Some(job) = db::get_sync_recovery_job(conn, job_id).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let untouched = job.status == "running" && job.last_error.as_deref().is_none_or(str::is_empty);
    if untouched {
        db::fail_sync_recovery_job(conn, job_id, err).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Return the current Google Drive connection status.
///
/// Storage quota fields are read from the cache (populated by
/// `gdrive_complete_connect` and `gdrive_refresh_storage_quota`) so this
/// command stays synchronous and never makes an outbound API call. The
/// frontend triggers `gdrive_refresh_storage_quota` separately when it
/// wants live values.
#[tauri::command]
pub fn gdrive_get_status(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<GDriveStatus, String> {
    let conn = state.lock()?;
    let status = read_status_snapshot(&conn)?;
    if !status.connected {
        // Also clear any stale in-memory session.
        drop(conn);
        session_state.clear();
    }
    Ok(status)
}

/// Fetch live storage quota from Drive, persist it as a cache so future
/// `gdrive_get_status` calls return a non-zero value, and return the
/// updated status snapshot. Called by the frontend when the Settings panel
/// mounts (after the cheap `gdrive_get_status`) so users see fresh numbers
/// without paying API latency on every status read.
#[tauri::command]
pub async fn gdrive_refresh_storage_quota(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<GDriveStatus, String> {
    if let Ok(cloud) = acquire_cloud_provider(&state, Some(&session_state)) {
        if cloud.as_gdrive().is_none() {
            return Err("Storage quota is only available for Google Drive".to_string());
        }
    }
    let session = match session_state.get_clone() {
        Some(s) => s,
        None => {
            let s = reconstruct_session(&state)?
                .ok_or_else(|| "Not connected to Google Drive".to_string())?;
            session_state.set(s.clone());
            s
        }
    };
    let provider = GDriveProvider::new_live(session)?;
    // Account-wide quota + email (`about`) — fail the command if the call
    // errors so the UI keeps the last good cache.
    let about = provider
        .fetch_drive_about()
        .await
        .map_err(|e| e.to_string())?;
    let fetched_used = about
        .quota
        .usage
        .as_deref()
        .and_then(|u| u.parse::<u64>().ok());
    let fetched_total = about
        .quota
        .limit
        .as_deref()
        .and_then(|l| l.parse::<u64>().ok());
    let fetched_email = about.email;
    // App-only sum is best-effort: a list failure leaves the previous
    // `storage_app_used` cache in place rather than clearing it.
    let app_used_result = provider.fetch_appdata_usage_bytes().await;
    let conn = state.lock()?;
    // If the user disconnected while the network calls were in flight, do not
    // re-write storage cache into a cleared settings table.
    let still_connected = db::get_setting(&conn, "gdrive_refresh_token")
        .map_err(|e| e.to_string())?
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    if !still_connected {
        return read_status_snapshot(&conn);
    }
    let (cached_used, cached_total, cached_app) = read_cached_storage_quota(&conn)?;
    // Preserve prior account numbers when `about` omits usage/limit (e.g.
    // unlimited Workspace accounts return no limit field) instead of wiping.
    let storage_used = fetched_used.or(cached_used);
    let storage_total = fetched_total.or(cached_total);
    let storage_app_used = match app_used_result {
        Ok(n) => Some(n),
        Err(e) => {
            log::warn!("gdrive_refresh_storage_quota: appdata usage sum failed: {e}");
            cached_app
        }
    };
    persist_storage_quota(&conn, storage_used, storage_total, storage_app_used)?;
    // Backfill email for sessions connected before about.user was fetched
    // (userinfo never worked without openid/email scopes).
    if let Some(ref email) = fetched_email {
        db::set_setting(&conn, "gdrive_email", email).map_err(|e| e.to_string())?;
    }
    read_status_snapshot(&conn)
}

/// Ping the Drive API with the current access token. Attempts a refresh if
/// the token is expired. On `AUTH_REVOKED`, clears local settings so the
/// next call to `gdrive_get_status` returns `connected: false`.
#[tauri::command]
pub async fn gdrive_test_connection(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<bool, String> {
    if let Ok(cloud) = acquire_cloud_provider(&state, Some(&session_state)) {
        if cloud.as_gdrive().is_none() {
            return Err("Connection test is only available for Google Drive".to_string());
        }
    }
    let session = match session_state.get_clone() {
        Some(s) => s,
        None => reconstruct_session(&state)?
            .ok_or_else(|| "Not connected to Google Drive".to_string())?,
    };

    let provider = GDriveProvider::new_live(session)?;
    match provider.fetch_user_info().await {
        Ok(_) => Ok(true),
        Err(crate::sync::provider::SyncError::Auth(_)) => {
            // Token revoked server-side — clear local state.
            {
                let conn = state.lock()?;
                let _ = clear_gdrive_settings(&conn);
            }
            session_state.clear();
            Err(format!(
                "{AUTH_REVOKED}: Google Drive token has been revoked. Please reconnect."
            ))
        }
        Err(e) => Err(format!("{NETWORK_ERROR}: {e}")),
    }
}

/// Dev-only repair for a stale/unparseable cloud keyring (e.g. an `_meta.json`
/// written before a schema field like `content_epoch` was added).
///
/// Clearing the force-re-pair flag alone does NOT fix this: on the next unlock
/// `detect_force_re_pair` re-reads the stale `_meta.json`, fails the same parse,
/// and re-sets the flag. So this command does BOTH halves of the repair:
///
/// 1. `KEYRING_DIRTY_KEY=1` — on the next unlock `startup_keyring_reconcile_if_needed`
///    re-uploads the keyring from local truth (regenerating `_meta.json` with the
///    current schema) BEFORE the fingerprint check runs.
/// 2. Delete `FORCE_RE_PAIR_REQUIRED` / `FORCE_RE_PAIR_REASON` — the `Clean` arm
///    of `detect_force_re_pair` never clears these, so a leftover flag would keep
///    push blocked even after the keyring is valid again.
///
/// The caller must restart the app after invoking this so the unlock-time
/// reconcile runs.
///
/// Only compiled in debug builds (`cfg(debug_assertions)`). Not present in
/// production binaries — frontend callers get an "unknown command" error if
/// they somehow invoke this in a release build.
#[cfg(debug_assertions)]
pub(crate) fn gdrive_dev_repair_keyring_inner(conn: &rusqlite::Connection) -> Result<(), String> {
    db::set_setting(conn, db::KEYRING_DIRTY_KEY, "1").map_err(|e| e.to_string())?;
    db::delete_setting(conn, db::FORCE_RE_PAIR_REQUIRED).map_err(|e| e.to_string())?;
    db::delete_setting(conn, db::FORCE_RE_PAIR_REASON).map_err(|e| e.to_string())?;
    log::info!(
        "gdrive_dev_repair_keyring: keyring_dirty set + force-re-pair flags cleared \
         (debug build only) — restart the app to regenerate _meta.json"
    );
    Ok(())
}

#[cfg(debug_assertions)]
#[tauri::command]
pub fn gdrive_dev_repair_keyring(state: State<'_, AppState>) -> Result<(), String> {
    let conn = state.lock()?;
    gdrive_dev_repair_keyring_inner(&conn)
}

/// Dev-only: fetch the RAW JSON text of every V2 keyring file on the cloud —
/// `_meta.json`, `_recovery.json`, `_content.json`, and every
/// `devices/<id>.json` — concatenated with a path header per file.
///
/// **Why this exists:** requirement 4 (cloud de-grind) claims the cloud device
/// slot carries no key material. Drive `appdata` is not browsable from the web
/// UI, and no UI surfaces raw slot fields, so without this command that claim
/// is only ever provable by automated tests. This closes that gap for a human.
///
/// **Deliberately reads bytes, not typed structs.** Deserializing through
/// `DeviceSlotV2` would hide exactly the unexpected fields this
/// command exists to expose — a tampered or stale slot that still carried
/// `wrapped_master`/`kek_salt` would look perfectly clean after a
/// `serde(deny_unknown_fields)` round-trip failure or field-drop. Reading raw
/// bytes is the only way the absence of those fields is actually visible.
///
/// Security: debug-only via the same two-layer `cfg(debug_assertions)` gate as
/// `gdrive_dev_repair_keyring` (present on both the function and its `lib.rs`
/// registration, so a release build has no such command at all — an invoke
/// attempt gets "unknown command"). Never invoked automatically. Never written
/// to a log file or to disk — returned to the caller only. Returning the
/// dumped blobs is acceptable precisely because they are wrapped ciphertext
/// (or, for device slots after this phase, pure metadata) — never plaintext
/// key material.
#[cfg(debug_assertions)]
pub(crate) async fn gdrive_dev_dump_keyring_inner<P: crate::sync::keyring_v2::KeyringV2Io>(
    provider: &P,
) -> Result<String, String> {
    use crate::sync::keyring_v2::io::{CONTENT_PATH, DEVICES_DIR, META_PATH, RECOVERY_PATH};

    let mut out = String::new();
    let append = |out: &mut String, path: &str, result: Result<Vec<u8>, crate::sync::SyncError>| {
        out.push_str(&format!("=== {path} ===\n"));
        match result {
            Ok(bytes) => out.push_str(&String::from_utf8_lossy(&bytes)),
            Err(e) => out.push_str(&format!("(absent or unreadable: {e})")),
        }
        out.push_str("\n\n");
    };

    for path in [META_PATH, RECOVERY_PATH, CONTENT_PATH] {
        let result = provider.read_file(path).await;
        append(&mut out, path, result);
    }

    let device_paths = provider
        .list_files(DEVICES_DIR)
        .await
        .map_err(|e| format!("gdrive_dev_dump_keyring: list {DEVICES_DIR} failed: {e}"))?;
    for path in device_paths {
        let result = provider.read_file(&path).await;
        append(&mut out, &path, result);
    }

    Ok(out)
}

#[cfg(debug_assertions)]
#[tauri::command]
pub async fn gdrive_dev_dump_keyring(
    state: State<'_, AppState>,
    session_state: State<'_, GDriveSessionState>,
) -> Result<String, String> {
    let provider = acquire_cloud_provider(&state, Some(&session_state))?;
    gdrive_dev_dump_keyring_inner(&provider).await
}

/// Attempt to reconstruct a `GDriveSession` from the encrypted refresh token
/// stored in settings. Returns `None` if no token is stored.
pub fn reconstruct_session(state: &AppState) -> Result<Option<GDriveSession>, String> {
    let conn = state.lock()?;

    let refresh_token =
        match db::get_setting(&conn, "gdrive_refresh_token").map_err(|e| e.to_string())? {
            Some(h) if !h.is_empty() => h,
            _ => return Ok(None),
        };

    let client_id = resolve_client_id(&conn)?;
    let client_secret = resolve_client_secret(&conn)?;

    Ok(Some(GDriveSession {
        access_token: String::new(),
        // Past expiry → `ensure_fresh_token` refreshes immediately.
        expires_at: std::time::Instant::now() - std::time::Duration::from_secs(1),
        refresh_token: zeroize::Zeroizing::new(refresh_token),
        client_id,
        client_secret: Some(client_secret),
    }))
}

/// A provider for a Drive session in memory, at the recovery generation of this
/// vault, as `configured_cloud_provider` makes one from the settings. A new
/// provider is at generation 0, and in a cloud that was rebuilt once the folder
/// of that generation is empty: every file there would look as if it were gone.
pub(crate) fn session_provider(
    state: &AppState,
    session: GDriveSession,
) -> Result<CloudProvider, String> {
    let generation = {
        let conn = state.lock()?;
        db::get_sync_recovery_generation(&conn).map_err(|e| e.to_string())?
    };
    new_session_provider(session).map(|provider| provider.with_recovery_fence(generation, None))
}

fn new_session_provider(session: GDriveSession) -> Result<CloudProvider, String> {
    #[cfg(test)]
    if let Some(folder) = SESSION_STAND_IN.with_borrow(Clone::clone) {
        use crate::sync::local_provider::LocalSyncProvider;
        return Ok(CloudProvider::Folder(
            LocalSyncProvider::new(folder).with_recovery_fence(0, None),
        ));
    }
    GDriveProvider::new_live(session).map(CloudProvider::GDrive)
}

#[cfg(test)]
thread_local! {
    /// A folder that stands in for Google Drive, for the commands this thread
    /// runs with a session in memory.
    pub(crate) static SESSION_STAND_IN: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Warm in-memory Drive session, else the configured cloud provider
/// (`gdrive` / `icloud` / `local`).
pub(crate) fn acquire_cloud_provider(
    state: &AppState,
    session_state: Option<&GDriveSessionState>,
) -> Result<CloudProvider, String> {
    if let Some(session) = session_state.and_then(|s| s.get_clone()) {
        return session_provider(state, session);
    }
    let conn = state.lock()?;
    crate::commands::sync::configured_cloud_provider(&conn)?
        .ok_or_else(|| "No cloud provider connected".to_string())
}

/// Desktop wrapper of [`memlore_engine::sync::connect::apply_disconnect_clear`]:
/// clears the settings and the managed [`GDriveSessionState`].
pub(crate) fn apply_disconnect_clear(
    state: &AppState,
    session_state: &GDriveSessionState,
) -> Result<(), String> {
    memlore_engine::sync::connect::apply_disconnect_clear(
        state,
        &DesktopConnectHooks::<tauri::Wry> {
            app: None,
            session_state,
        },
    )
}

/// Best-effort V2 keyring publish after `confirm_first_time_setup`.
///
/// Called when Drive is already connected at the moment the user completes
/// the recovery-phrase confirmation. Uploads `_recovery.json`,
/// `devices/<id>.json`, and `_meta.json` (in crash-safe order).
///
/// All errors are logged but swallowed — the local encryption state was
/// already committed. If this upload fails, `KEYRING_DIRTY_KEY` is set so
/// a subsequent sync retries automatically. If the session cannot be
/// reconstructed (Drive disconnected since the wizard started), the dirty
/// flag is set and the function returns early — local setup still succeeds.
pub(crate) async fn try_publish_v2_keyring_after_setup(
    state: &AppState,
    key_state: &EncryptionKeyState,
    ctx: crate::commands::crypto::V2KeyringPublishContext,
) {
    let provider = match acquire_cloud_provider(state, None) {
        Ok(p) => p,
        Err(e) => {
            log::warn!(
                "try_publish_v2_keyring_after_setup: no cloud provider ({e}) — \
                 marking keyring_dirty for retry"
            );
            if let Ok(conn) = state.lock() {
                let _ = db::set_setting(&conn, db::KEYRING_DIRTY_KEY, "1");
            }
            return;
        }
    };

    let result = publish_v2_keyring_with_provider(&provider, state, &ctx, key_state).await;

    match result {
        Ok(()) => {
            log::info!("try_publish_v2_keyring_after_setup: V2 keyring published successfully");
            if let Ok(conn) = state.lock() {
                let _ = db::delete_setting(&conn, db::KEYRING_DIRTY_KEY);
            }
        }
        Err(e) => {
            log::warn!(
                "try_publish_v2_keyring_after_setup: publish failed ({e}) — \
                 marking keyring_dirty for retry"
            );
            if let Ok(conn) = state.lock() {
                let _ = db::set_setting(&conn, db::KEYRING_DIRTY_KEY, "1");
            }
        }
    }
}

/// Desktop wrapper of
/// [`memlore_engine::sync::connect::startup_keyring_reconcile_if_needed`]
/// with [`crate::commands::sync::DesktopSyncHooks`].
pub(crate) async fn startup_keyring_reconcile_if_needed(
    state: &AppState,
    key_state: &EncryptionKeyState,
    app: &AppHandle,
) {
    memlore_engine::sync::connect::startup_keyring_reconcile_if_needed(
        state,
        key_state,
        &crate::commands::sync::DesktopSyncHooks { app },
    )
    .await
}

/// Re-check the cloud keyring and clear a stale force-re-pair flag if — and only
/// if — the fingerprint positively verifies.
///
/// This is the recovery path for a flag written by an `Inconclusive` check (a
/// transient Drive I/O error).  Such a flag is otherwise permanent: the reconcile
/// arms deliberately never clear it, and only `complete_force_re_pair` (which
/// demands the 24-word mnemonic) does — a heavy price for what may be one dropped
/// network read.  `ForceRePairScreen` calls this on mount so a stale flag
/// self-dismisses.
///
/// Detect-only by design: unlike `startup_keyring_reconcile_if_needed`, this does
/// NOT re-upload the keyring first.  A re-upload rewrites cloud `_meta.json` from
/// local truth, so the comparison would verify against this device's own write and
/// clear a legitimate `vault_rotated` flag.
///
/// That protects this call, but not the session: `startup_keyring_reconcile_if_needed`
/// runs at unlock and could re-upload before this ever executes.  The re-upload is
/// therefore gated on the flag there — both halves are needed for the clear to be
/// sound.  Nothing may write to the cloud keyring while the flag stands.
///
/// Returns `true` when the flag was cleared (vault verified in sync), `false` when
/// the flag stands (genuine rotation, or nothing to compare).  `Err` on I/O
/// failure — fail-closed: the caller keeps showing the re-pair screen.
#[tauri::command]
pub async fn recheck_force_re_pair(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    use tauri::Manager;
    // Prefer the warm in-process session, then the configured provider —
    // the same lookup order as `acquire_cloud_provider`.
    // Reading only the DB row would return "flag stands" on a device whose
    // token row is gone but whose in-memory session could still run the check.
    let session_state = app.state::<crate::GDriveSessionState>();
    let provider = match acquire_cloud_provider(&state, Some(&session_state)) {
        Ok(p) => p,
        // No cloud provider anywhere — nothing to verify against; the flag stands.
        Err(_) => return Ok(false),
    };

    // Hold the sync single-flight slot across the whole detect→clear→re-verify
    // sequence. `run_sync_now` / `run_push_entry` read the persisted flag only
    // at entry, so without the guard a push could START inside the window where
    // the flag is cleared but the re-verify has not yet re-armed it. With the
    // guard held no push can begin; if a sync is already in flight, the flag
    // simply stands for now and the screen retries later.
    let Some(_guard) = crate::commands::sync::SyncInProgressGuard::try_acquire() else {
        log::info!("recheck_force_re_pair: a sync is in flight — flag stands for now");
        return Ok(false);
    };

    let decision = resolve_force_re_pair_outcome(detect_force_re_pair(&provider, &state).await);
    let was_verified = matches!(decision, ForceRePairDecision::Verified);
    let cleared = {
        let conn = state.lock()?;
        apply_recheck_decision(&conn, decision)?
    };

    // Remote TOCTOU guard: the detect above ran BEFORE the clear, so a peer
    // rotation landing between the cloud read and `clear_force_re_pair` would be
    // erased by a stale `Verified`. Re-read the cloud once more now that the
    // flag is gone and re-arm it if the vault moved. Skipped for the auth-clear
    // path (`was_verified == false`): dead credentials cannot re-read anything,
    // and that path never observed a healthy vault to race against.
    if cleared && was_verified {
        let second = detect_force_re_pair(&provider, &state).await;
        let conn = state.lock()?;
        return confirm_post_clear_verification(&conn, second);
    }
    Ok(cleared)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::force_re_pair::{apply_inconclusive_force_re_pair, clear_force_re_pair};

    // ─── Recovery preflight single-flight gate ───────────────────────────────
    //
    // Both preflight commands (local_to_cloud preflight, cloud_to_local
    // staging) hold the AppState mutex across network I/O. Running them
    // while a sync cycle is active stalls the sync and freezes every other
    // command, so they must refuse with the exact `sync_in_progress` string
    // the frontend maps to "A sync is running right now".
    #[test]
    fn recovery_preflight_guard_refuses_while_sync_runs_and_frees_after() {
        let _lock = crate::commands::sync::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let held = crate::commands::sync::SyncInProgressGuard::try_acquire()
            .expect("guard must be free at test start");
        let err = acquire_recovery_preflight_guard()
            .err()
            .expect("preflight must be refused while a sync holds the slot");
        assert_eq!(err, crate::commands::sync::SYNC_IN_PROGRESS_ERR);
        drop(held);

        let guard = acquire_recovery_preflight_guard()
            .expect("preflight must acquire the slot once sync is idle");
        assert!(
            crate::commands::sync::SyncInProgressGuard::try_acquire().is_none(),
            "preflight guard must hold the sync slot while alive"
        );
        drop(guard);
        assert!(
            crate::commands::sync::SyncInProgressGuard::try_acquire().is_some(),
            "slot must be released when the preflight guard drops"
        );
    }

    // ─── Resume-level single-flight ──────────────────────────────────────────
    //
    // Two overlapping `gdrive_resume_sync_recovery` calls must not both mark
    // the job running. The loser is refused before any row write.

    #[test]
    fn resume_in_flight_second_acquire_leaves_job_status_unchanged() {
        let _lock = RESUME_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap();
        let before = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();

        let _winner = ResumeInFlightGuard::try_acquire().expect("first acquire must win");
        let err = try_begin_resume(&conn, job_id).expect_err("second acquire must refuse");
        assert_eq!(err, "resume already running");

        let after = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(
            after.status, before.status,
            "loser must not touch the job row"
        );
        assert_eq!(after.last_error, before.last_error);
    }

    #[test]
    fn try_begin_resume_winner_marks_job_running() {
        let _lock = RESUME_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap();
        let before = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(before.status, "pending");

        let winner = try_begin_resume(&conn, job_id).expect("winner must acquire");
        let running = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(running.status, "running");
        drop(winner);

        let again = try_begin_resume(&conn, job_id).expect("slot free after drop");
        let still_running = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(still_running.status, "running");
        drop(again);
    }

    #[test]
    fn try_begin_resume_mark_failure_releases_slot() {
        let _lock = RESUME_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let missing_id = 9_999_i64;

        let err = try_begin_resume(&conn, missing_id).expect_err("unknown job must fail mark");
        assert!(!err.is_empty(), "mark failure must return a non-empty Err");

        let winner = try_begin_resume(
            &conn,
            db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap(),
        )
        .expect("slot must be free after mark-failure Drop");
        drop(winner);
    }

    // ─── Resume-step refusal bookkeeping ─────────────────────────────────────

    #[test]
    fn refused_resume_step_fails_untouched_running_job() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap();
        db::mark_sync_recovery_job_running(&conn, job_id).unwrap();

        record_refused_resume_step(&conn, job_id, "sync_in_progress").unwrap();

        let job = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(job.status, "failed");
        assert_eq!(job.last_error.as_deref(), Some("sync_in_progress"));
    }

    #[test]
    fn refused_resume_step_keeps_failure_recorded_by_the_module() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "cloud_to_local", 1, None, None).unwrap();
        db::fail_sync_recovery_job(&conn, job_id, "insufficient free disk").unwrap();

        record_refused_resume_step(&conn, job_id, "outer command error").unwrap();

        let job = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(job.status, "failed");
        assert_eq!(
            job.last_error.as_deref(),
            Some("insufficient free disk"),
            "module-recorded failure must not be overwritten"
        );
    }

    #[test]
    fn refused_resume_step_keeps_error_on_running_job() {
        // A step that failed mid-flight but was re-marked running by a
        // concurrent phase advance still carries its own error — the outer
        // refusal must not overwrite it (second conjunct of `untouched`).
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap();
        db::mark_sync_recovery_job_running(&conn, job_id).unwrap();
        // Test-only fixture: no db helper sets last_error while running.
        conn.execute(
            "UPDATE sync_recovery_jobs SET last_error = 'insufficient free disk' WHERE id = ?1",
            [job_id],
        )
        .unwrap();

        record_refused_resume_step(&conn, job_id, "sync_in_progress").unwrap();

        let job = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        assert_eq!(job.status, "running");
        assert_eq!(job.last_error.as_deref(), Some("insufficient free disk"));
    }

    #[test]
    fn refused_resume_step_yields_retryable_resumable_status() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        let job_id = db::create_sync_recovery_job(&conn, "local_to_cloud", 1, None, None).unwrap();
        db::mark_sync_recovery_job_running(&conn, job_id).unwrap();

        record_refused_resume_step(&conn, job_id, "sync_in_progress").unwrap();

        let job = db::get_sync_recovery_job(&conn, job_id).unwrap().unwrap();
        let status = sync_recovery_status_from_job(&job);
        assert_eq!(status.error_class, Some(SyncRecoveryErrorClass::Retryable));
        assert!(status.can_resume, "a refused step must stay resumable");
    }

    #[test]
    fn refused_resume_step_ignores_missing_job() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        record_refused_resume_step(&conn, 4242, "sync_in_progress").unwrap();
    }

    // ─── Password-check gate for gdrive_complete_connect ─────────────────────
    //
    // The typed password is only an ownership proof; it is redundant exactly
    // when the vault is already unlocked AND no password was supplied.
    #[test]
    fn password_check_skipped_only_when_unlocked_and_no_password() {
        use db::EncryptionMode::{Password, Unset};

        // Onboarding: unlocked, no password typed → skip the redundant check.
        assert!(!password_check_required(&Password, true, true));

        // Settings re-auth: a real password is always verified.
        assert!(password_check_required(&Password, false, true));

        // Locked vault with an empty password → still verify (and fail).
        assert!(password_check_required(&Password, true, false));

        // Locked vault with a password → verify.
        assert!(password_check_required(&Password, false, false));

        // Unset mode never has a password to check (welcome-screen adopt path).
        assert!(!password_check_required(&Unset, true, true));
        assert!(!password_check_required(&Unset, false, false));
    }

    // ─── Recovery status serialization / cancel-safe / error classes ─────

    fn make_job_row(
        operation: &str,
        phase: &str,
        status: &str,
        last_error: Option<&str>,
    ) -> db::SyncRecoveryJobRow {
        db::SyncRecoveryJobRow {
            id: 42,
            operation: operation.to_string(),
            phase: phase.to_string(),
            status: status.to_string(),
            recovery_generation: 3,
            backup_path: Some("/tmp/recovery.memlore.zip".into()),
            staging_path: Some("/tmp/staging".into()),
            verification_binding: "{}".into(),
            verified_counts: r#"{"media_total":4,"media_local":3}"#.into(),
            last_error: last_error.map(|s| s.to_string()),
            created_at: 100,
            updated_at: 200,
        }
    }

    #[test]
    fn recovery_status_serializes_camel_case_and_active_flags() {
        let status = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "backup",
            "failed",
            Some("network: error sending request for url"),
        ));
        assert!(status.is_active);
        assert!(status.blocks_normal_sync);
        assert!(status.can_resume);
        assert!(status.can_cancel_safely);
        assert_eq!(status.next_step, Some(SyncRecoveryStep::LocalRebuild));
        assert_eq!(status.error_class, Some(SyncRecoveryErrorClass::Retryable));
        assert_eq!(status.verified_counts["media_total"], 4);

        let json = serde_json::to_value(&status).expect("serialize");
        assert_eq!(json["jobId"], 42);
        assert_eq!(json["backupPath"], "/tmp/recovery.memlore.zip");
        assert_eq!(json["blocksNormalSync"], true);
        assert_eq!(json["canCancelSafely"], true);
        assert_eq!(json["nextStep"], "local_rebuild");
        assert_eq!(json["errorClass"], "retryable");
        // Keys inside verified_counts stay as stored on the job row (snake_case).
        assert_eq!(json["verifiedCounts"]["media_local"], 3);
    }

    #[test]
    fn recovery_status_local_to_cloud_cancel_unsafe_after_fence() {
        let status = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "fenced",
            "failed",
            Some("upload failed: timeout"),
        ));
        assert!(!status.can_cancel_safely);
        assert!(status.can_resume);
        assert_eq!(status.next_step, Some(SyncRecoveryStep::LocalRebuild));
        assert_eq!(status.error_class, Some(SyncRecoveryErrorClass::Retryable));

        let finalize_phase = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "fence_release_pending",
            "failed",
            Some("fence release failed: network"),
        ));
        assert!(!finalize_phase.can_cancel_safely);
        assert_eq!(
            finalize_phase.next_step,
            Some(SyncRecoveryStep::LocalFinalize)
        );
    }

    /// From the fence on, half of the cloud may be gone and cancel is refused:
    /// no word of an error may take "Resume" away as well.
    #[test]
    fn recovery_status_local_to_cloud_can_always_resume_after_the_fence() {
        let can_resume = |phase, error| {
            sync_recovery_status_from_job(&make_job_row(
                "local_to_cloud",
                phase,
                "failed",
                Some(error),
            ))
            .can_resume
        };
        for error in [
            "io error: the disk is full",
            "media original unreadable",
            "recovery generation mismatch for fence",
        ] {
            assert!(can_resume("fenced", error), "{error}");
            assert!(can_resume("transfer", error), "{error}");
            // Cancel is still possible here.
            assert!(!can_resume("backup", error), "{error}");
        }
        let taken_over = "a competing authoritative recovery already owns the cloud lease";
        assert!(!can_resume("fenced", taken_over));
    }

    #[test]
    fn recovery_status_cloud_to_local_cancel_safe_before_commit() {
        let staged = sync_recovery_status_from_job(&make_job_row(
            "cloud_to_local",
            "verify",
            "running",
            None,
        ));
        assert!(staged.can_cancel_safely);
        assert_eq!(staged.next_step, Some(SyncRecoveryStep::CloudCommit));
        assert!(staged.error_class.is_none());

        let committing = sync_recovery_status_from_job(&make_job_row(
            "cloud_to_local",
            "commit",
            "failed",
            Some("swap failed"),
        ));
        assert!(!committing.can_cancel_safely);
        assert_eq!(committing.next_step, Some(SyncRecoveryStep::CloudCommit));
    }

    #[test]
    fn recovery_error_class_distinguishes_retryable_terminal_preflight() {
        assert_eq!(
            classify_recovery_error("network: error sending request for url"),
            SyncRecoveryErrorClass::Retryable
        );
        assert_eq!(
            classify_recovery_error("force re-pair is required; finish re-pair"),
            SyncRecoveryErrorClass::Terminal
        );
        assert_eq!(
            classify_recovery_error("competing recovery lease held by peer"),
            SyncRecoveryErrorClass::Terminal
        );
        assert_eq!(
            classify_recovery_error("insufficient free disk: need at least 100"),
            SyncRecoveryErrorClass::PreflightBlocker
        );
        assert_eq!(
            classify_recovery_error("media incomplete: 2 missing originals"),
            SyncRecoveryErrorClass::PreflightBlocker
        );
        assert_eq!(
            classify_recovery_error("cloud unreadable: 401"),
            SyncRecoveryErrorClass::PreflightBlocker
        );
    }

    #[test]
    fn recovery_status_completed_job_does_not_block_sync() {
        let status = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "fence_release_pending",
            "completed",
            None,
        ));
        assert!(!status.is_active);
        assert!(!status.blocks_normal_sync);
        assert!(!status.can_resume);
        assert!(!status.can_cancel_safely);
        assert!(status.next_step.is_none());
    }

    #[test]
    fn recovery_status_event_name_is_stable() {
        assert_eq!(SYNC_RECOVERY_STATUS_EVENT, "sync:recovery-status-changed");
    }

    #[test]
    fn get_sync_recovery_status_reads_active_job_from_db() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::migrate(&conn).unwrap();
        assert!(read_sync_recovery_status(&conn).unwrap().is_none());

        let id = db::create_sync_recovery_job(
            &conn,
            "cloud_to_local",
            2,
            Some("/b.zip"),
            Some("/staging"),
        )
        .unwrap();
        db::advance_sync_recovery_job(&conn, id, "preflight", "{}").unwrap();
        db::fail_sync_recovery_job(&conn, id, "insufficient free disk: need 1").unwrap();

        let status = read_sync_recovery_status(&conn)
            .unwrap()
            .expect("active job");
        assert_eq!(status.job_id, id);
        assert_eq!(status.operation, "cloud_to_local");
        assert_eq!(status.phase, "preflight");
        assert_eq!(status.status, "failed");
        assert!(status.blocks_normal_sync);
        assert!(status.can_cancel_safely);
        // Preflight blockers must not offer Resume.
        assert!(!status.can_resume);
        assert_eq!(status.next_step, Some(SyncRecoveryStep::CloudBeginStaging));
        assert_eq!(
            status.error_class,
            Some(SyncRecoveryErrorClass::PreflightBlocker)
        );
    }

    #[test]
    fn recovery_status_terminal_and_preflight_block_resume() {
        let terminal = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "backup",
            "failed",
            Some("force re-pair is required; finish re-pair"),
        ));
        assert!(!terminal.can_resume);
        assert_eq!(terminal.error_class, Some(SyncRecoveryErrorClass::Terminal));
        assert!(terminal.next_step.is_some());

        let preflight = sync_recovery_status_from_job(&make_job_row(
            "cloud_to_local",
            "preflight",
            "failed",
            Some("media incomplete: 2 missing originals"),
        ));
        assert!(!preflight.can_resume);
        assert_eq!(
            preflight.error_class,
            Some(SyncRecoveryErrorClass::PreflightBlocker)
        );

        let retryable = sync_recovery_status_from_job(&make_job_row(
            "local_to_cloud",
            "transfer",
            "failed",
            Some("network: error sending request for url"),
        ));
        assert!(retryable.can_resume);
        assert_eq!(
            retryable.error_class,
            Some(SyncRecoveryErrorClass::Retryable)
        );
        // local_to_cloud past fence is never cancel-safe.
        assert!(!retryable.can_cancel_safely);
    }

    use crate::db::schema::migrate;
    use rusqlite::Connection;

    fn make_state() -> AppState {
        let conn = Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrate");
        AppState::new(conn)
    }

    fn gdrive_pending_token(
        refresh_token: &str,
    ) -> crate::commands::pending_drive_session::PendingCloudSession {
        crate::commands::pending_drive_session::PendingCloudSession::GDrive {
            session: GDriveSession {
                access_token: "at_test".to_string(),
                expires_at: std::time::Instant::now() + std::time::Duration::from_secs(3600),
                refresh_token: zeroize::Zeroizing::new(refresh_token.to_string()),
                client_id: "cid_test".to_string(),
                client_secret: Some("cs_test".to_string()),
            },
            root_folder_id: "root_test".to_string(),
        }
    }

    // ─── storage quota cache ─────────────────────────────────────────────────

    #[test]
    fn persist_and_read_storage_quota_roundtrips() {
        let state = make_state();
        let conn = state.lock().unwrap();
        persist_storage_quota(
            &conn,
            Some(1_073_741_824),
            Some(16_106_127_360),
            Some(42_000_000),
        )
        .unwrap();
        let (used, total, app_used) = read_cached_storage_quota(&conn).unwrap();
        assert_eq!(used, Some(1_073_741_824));
        assert_eq!(total, Some(16_106_127_360));
        assert_eq!(app_used, Some(42_000_000));
    }

    #[test]
    fn read_cached_storage_quota_returns_none_when_unset() {
        let state = make_state();
        let conn = state.lock().unwrap();
        let (used, total, app_used) = read_cached_storage_quota(&conn).unwrap();
        assert_eq!(used, None);
        assert_eq!(total, None);
        assert_eq!(app_used, None);
    }

    #[test]
    fn persist_storage_quota_with_none_clears_previous_values() {
        let state = make_state();
        let conn = state.lock().unwrap();
        persist_storage_quota(&conn, Some(100), Some(200), Some(50)).unwrap();
        // A subsequent fetch failure should not leave stale numbers behind.
        persist_storage_quota(&conn, None, None, None).unwrap();
        let (used, total, app_used) = read_cached_storage_quota(&conn).unwrap();
        assert_eq!(used, None);
        assert_eq!(total, None);
        assert_eq!(app_used, None);
    }

    #[test]
    fn read_cached_storage_quota_treats_garbage_as_missing() {
        // A future schema bug or manual DB edit shouldn't tank the status read.
        let state = make_state();
        let conn = state.lock().unwrap();
        db::set_setting(&conn, GDRIVE_STORAGE_USED_KEY, "not-a-number").unwrap();
        let (used, _total, _app) = read_cached_storage_quota(&conn).unwrap();
        assert_eq!(used, None);
    }

    // ─── gdrive_get_status ───────────────────────────────────────────────────

    #[test]
    fn gdrive_get_status_returns_disconnected_when_no_token() {
        let state = make_state();
        let conn = state.lock().unwrap();
        let snap = read_status_snapshot(&conn).unwrap();
        assert!(!snap.connected);
        assert!(snap.email.is_none());
        assert!(snap.storage_used.is_none());
        assert!(snap.storage_total.is_none());
        assert!(snap.storage_app_used.is_none());
    }

    #[test]
    fn gdrive_get_status_returns_cached_storage_when_connected() {
        let state = make_state();
        let conn = state.lock().unwrap();
        // Simulate post-connect state: token + cached storage.
        memlore_engine::sync::connect::persist_connect_settings(
            &conn,
            &gdrive_pending_token("fake-encrypted-hex"),
            &crate::commands::sync::DesktopCredentialStore,
        )
        .unwrap();
        persist_storage_quota(
            &conn,
            Some(2_500_000_000),
            Some(16_000_000_000),
            Some(128_000_000),
        )
        .unwrap();
        let snap = read_status_snapshot(&conn).unwrap();
        assert!(snap.connected);
        assert_eq!(snap.storage_used, Some(2_500_000_000));
        assert_eq!(snap.storage_total, Some(16_000_000_000));
        assert_eq!(snap.storage_app_used, Some(128_000_000));
    }

    #[test]
    fn gdrive_get_status_returns_none_storage_when_cache_empty() {
        // The bug: pre-fix `gdrive_get_status` always returned (None, None),
        // and the frontend rendered it as "0.0 MB / 0.0 MB". After the fix,
        // a connected session with no cached quota still surfaces None — the
        // frontend guard must hide the line in that case.
        let state = make_state();
        let conn = state.lock().unwrap();
        memlore_engine::sync::connect::persist_connect_settings(
            &conn,
            &gdrive_pending_token("fake-encrypted-hex"),
            &crate::commands::sync::DesktopCredentialStore,
        )
        .unwrap();
        let snap = read_status_snapshot(&conn).unwrap();
        assert!(snap.connected);
        assert_eq!(snap.storage_used, None);
        assert_eq!(snap.storage_total, None);
        assert_eq!(snap.storage_app_used, None);
    }

    #[test]
    fn gdrive_get_status_reports_local_provider_and_root_path() {
        let state = make_state();
        let conn = state.lock().unwrap();
        db::set_setting(&conn, "sync_connected", "true").unwrap();
        db::set_setting(&conn, "sync_provider", "local").unwrap();
        db::set_sync_config_json(&conn, r#"{"root_path":"/tmp/xj-local-status"}"#).unwrap();
        db::set_sync_enabled(&conn, true).unwrap();

        let snap = read_status_snapshot(&conn).unwrap();
        assert!(snap.connected, "sync_connected=true must report connected");
        assert_eq!(snap.provider.as_deref(), Some("local"));
        assert_eq!(snap.root_path.as_deref(), Some("/tmp/xj-local-status"));
        assert!(snap.email.is_none());
        assert!(snap.storage_used.is_none());
    }

    #[test]
    fn gdrive_disconnect_on_local_provider_clears_rows_without_oauth() {
        let state = make_state();
        let session_state = GDriveSessionState::new();
        {
            let conn = state.lock().unwrap();
            db::set_setting(&conn, "sync_connected", "true").unwrap();
            db::set_setting(&conn, "sync_provider", "local").unwrap();
            db::set_sync_config_json(&conn, r#"{"root_path":"/tmp/xj-local-disconnect"}"#).unwrap();
            db::set_sync_enabled(&conn, true).unwrap();
        }

        let provider = acquire_cloud_provider(&state, Some(&session_state)).ok();
        assert!(
            !disconnect_should_revoke_oauth(provider.as_ref()),
            "folder provider must not touch OAuth revoke"
        );
        apply_disconnect_clear(&state, &session_state).unwrap();

        let conn = state.lock().unwrap();
        assert!(
            db::get_setting(&conn, "sync_provider").unwrap().is_none(),
            "sync_provider must be cleared"
        );
        assert!(
            db::get_setting(&conn, "sync_connected").unwrap().is_none(),
            "sync_connected must be cleared"
        );
        assert!(
            db::get_sync_config_json(&conn).unwrap().is_none(),
            "sync_config_json must be cleared"
        );
        assert!(
            db::get_setting(&conn, "gdrive_refresh_token")
                .unwrap()
                .is_none(),
            "OAuth token row must stay absent"
        );
        assert!(session_state.get_clone().is_none());
    }

    // ─── reconstruct_session ─────────────────────────────────────────────────

    #[test]
    fn reconstruct_session_returns_none_when_no_token() {
        let state = make_state();
        assert!(reconstruct_session(&state).unwrap().is_none());
    }

    #[test]
    fn reconstruct_session_reads_stored_token() {
        let state = make_state();

        let refresh_token = "1//fake-refresh-token";
        {
            let conn = state.lock().unwrap();
            db::set_setting(&conn, "gdrive_refresh_token", refresh_token).unwrap();
        }
        let session = reconstruct_session(&state).unwrap().expect("session");
        assert_eq!(*session.refresh_token, refresh_token);
        assert!(!session.client_id.is_empty());
    }

    // ─── GDriveSessionState ──────────────────────────────────────────────────

    #[test]
    fn session_state_set_clear_roundtrips() {
        let ss = GDriveSessionState::new();
        assert!(ss.get_clone().is_none());

        let session = GDriveSession {
            access_token: "tok".to_string(),
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(3600),
            refresh_token: zeroize::Zeroizing::new("refresh".to_string()),
            client_secret: Some("sec".to_string()),
            client_id: "cid".to_string(),
        };
        ss.set(session);
        assert!(ss.get_clone().is_some());

        ss.clear();
        assert!(ss.get_clone().is_none());
    }

    // ─── PendingOAuthState ───────────────────────────────────────────────────

    // ─── V1 keyring tests removed (Phase 2) ─────────────────────────────────
    //
    // The following test groups were deleted when `sync/keyring.rs` (V1) was
    // removed. Phase 3 will add V2 equivalents:
    //
    // - FakeSharedIO / NeverCalledIO fakes
    // - connect_rolls_back_when_upload_fails
    // - connect_keeps_settings_when_upload_succeeds
    // - reconcile_rejects_wrong_password_before_drive_io
    // - Task 4.2 tests (reconcile_and_maybe_rollback, connect_adopts_cloud_key,
    //   connect_rolls_back_when_swap_fails_wrong_password)
    // - try_reupload_keyring_with_io_uploads_ok
    // - try_reupload_keyring_with_io_returns_err_on_write_failure
    // - reupload_and_update_dirty_flag_clears_flag_on_success
    // - reupload_and_update_dirty_flag_sets_flag_on_failure
    // - build_keyring_for_reupload_{fails_when_wrapped_key_missing,fails_when_kek_salt_missing,succeeds_with_full_setup}
    // - startup_reconcile_* (6 tests)

    #[test]
    fn pending_oauth_state_take_consumes_entry() {
        let ps = PendingOAuthState::new();
        let (_tx, rx) = tokio::sync::oneshot::channel::<Result<AuthCallback, String>>();
        ps.insert(
            "sid".to_string(),
            PendingOAuth {
                verifier: PkceVerifier("v".to_string()),
                redirect_uri: "http://127.0.0.1:1".to_string(),
                client_id: "cid".to_string(),
                client_secret: "sec".to_string(),
                state_param: "s".to_string(),
                callback_rx: rx,
                cancel_notify: Arc::new(Notify::new()),
            },
        );
        assert!(ps.take("sid").is_some());
        assert!(
            ps.take("sid").is_none(),
            "second take must find nothing (session consumed)"
        );
    }

    #[test]
    fn cancel_after_take_still_notifies_complete_connect() {
        // Regression: cancel_connect must reach an in-flight
        // complete_connect that has already consumed the main entry.
        let ps = PendingOAuthState::new();
        let (_tx, rx) = tokio::sync::oneshot::channel::<Result<AuthCallback, String>>();
        let notify = Arc::new(Notify::new());
        ps.insert(
            "sid".to_string(),
            PendingOAuth {
                verifier: PkceVerifier("v".to_string()),
                redirect_uri: "http://127.0.0.1:1".to_string(),
                client_id: "cid".to_string(),
                client_secret: "sec".to_string(),
                state_param: "s".to_string(),
                callback_rx: rx,
                cancel_notify: notify.clone(),
            },
        );

        // Simulate complete_connect consuming the entry first.
        let _consumed = ps.take("sid").expect("take consumes the entry");

        // cancel_connect must STILL be able to fire the notifier — that
        // is the whole point of the separate cancel_notifiers map.
        assert!(
            ps.cancel("sid"),
            "cancel must return true even after take()"
        );

        // And the future cloned from PendingOAuth.cancel_notify must
        // now be notified — completing the `notified()` await without
        // hanging.
        let already_signalled = futures_util::FutureExt::now_or_never(notify.notified());
        assert!(
            already_signalled.is_some(),
            "cancel_notify must have been signalled"
        );
    }

    #[test]
    fn cancel_before_take_clears_both_maps() {
        let ps = PendingOAuthState::new();
        let (_tx, rx) = tokio::sync::oneshot::channel::<Result<AuthCallback, String>>();
        ps.insert(
            "sid".to_string(),
            PendingOAuth {
                verifier: PkceVerifier("v".to_string()),
                redirect_uri: "http://127.0.0.1:1".to_string(),
                client_id: "cid".to_string(),
                client_secret: "sec".to_string(),
                state_param: "s".to_string(),
                callback_rx: rx,
                cancel_notify: Arc::new(Notify::new()),
            },
        );
        assert!(ps.cancel("sid"));
        // Both maps must be empty so a stale cancel returns false.
        assert!(!ps.cancel("sid"));
        assert!(ps.take("sid").is_none());
    }

    #[test]
    fn cancel_notify_helper_removes_entry_from_notifier_map() {
        let ps = PendingOAuthState::new();
        let (_tx, rx) = tokio::sync::oneshot::channel::<Result<AuthCallback, String>>();
        ps.insert(
            "sid".to_string(),
            PendingOAuth {
                verifier: PkceVerifier("v".to_string()),
                redirect_uri: "http://127.0.0.1:1".to_string(),
                client_id: "cid".to_string(),
                client_secret: "sec".to_string(),
                state_param: "s".to_string(),
                callback_rx: rx,
                cancel_notify: Arc::new(Notify::new()),
            },
        );
        assert!(ps.cancel_notify("sid").is_some());
        ps.remove_cancel_notify("sid");
        assert!(ps.cancel_notify("sid").is_none());
    }

    // ─── V1 keyring tests removed (Phase 2) ─────────────────────────────────
    //
    // The following tests were removed because their V1 functions are now stubs:
    //   - make_fake_io_with_cloud_keyring (helper)
    //   - connect_adopts_cloud_key_when_fingerprint_differs
    //   - connect_rolls_back_when_swap_fails_wrong_password
    //   - try_reupload_keyring_with_io_uploads_ok
    //   - try_reupload_keyring_with_io_returns_err_on_write_failure
    //   - reupload_and_update_dirty_flag_clears_flag_on_success
    //   - reupload_and_update_dirty_flag_sets_flag_on_failure
    //   - build_keyring_for_reupload_fails_when_wrapped_key_missing
    //   - build_keyring_for_reupload_fails_when_kek_salt_missing
    //   - build_keyring_for_reupload_succeeds_with_full_setup
    //   - disconnect_does_not_delete_keyring
    //   - startup_reconcile_noop_when_no_keyring_on_drive
    //   - startup_reconcile_noop_when_fingerprints_match
    //   - startup_reconcile_swaps_key_on_fingerprint_mismatch
    //   - startup_reconcile_swallows_download_error
    //   - startup_reconcile_outer_skips_when_not_connected
    //   - startup_reconcile_swallows_wrong_password_swap_failure
    //   - startup_reconcile_outer_skips_for_non_gdrive_provider
    // Phase 3 will add V2 equivalents.

    // ─── publish_v2_keyring_with_provider (I2) ──────────────────────────────

    fn make_publish_ctx() -> crate::commands::crypto::V2KeyringPublishContext {
        crate::commands::crypto::V2KeyringPublishContext {
            // recovery_wrapped: 120 hex chars (nonce=24 + ct=64 + tag=32)
            recovery_wrapped: "ab".repeat(60),
            device_id: "11111111-2222-3333-4444-555555555555".to_string(),
            device_name: "Test Mac".to_string(),
            // master_fingerprint: 64 hex chars (HMAC-SHA256)
            master_fingerprint: "a1".repeat(32),
            // Three distinct values so the test can prove each landed in the
            // right place: vault created_at (recovery/meta), device join time
            // (device slot created_at), and last_seen_at (device slot).
            created_at: 1_700_000_000,
            device_created_at: 1_700_005_555,
            last_seen_at: 1_700_009_999,
            // wrapped_content_v1: 120 hex chars (AES-GCM(master, v1))
            wrapped_content_v1: "cc".repeat(60),
            // content_fingerprint_v1: 64 hex chars (HMAC-SHA256)
            content_fingerprint_v1: "dd".repeat(32),
        }
    }

    /// I2: when no Drive session is available, try_publish_v2_keyring_after_setup
    /// sets keyring_dirty = "1" and returns without error.
    #[tokio::test]
    async fn try_publish_sets_dirty_when_no_session() {
        let state = make_state();
        // No gdrive_refresh_token → reconstruct_session returns None.
        let ctx = make_publish_ctx();
        let key_state = EncryptionKeyState::new();

        try_publish_v2_keyring_after_setup(&state, &key_state, ctx).await;

        let conn = state.lock().unwrap();
        assert_eq!(
            db::get_setting(&conn, db::KEYRING_DIRTY_KEY)
                .unwrap()
                .as_deref(),
            Some("1"),
            "keyring_dirty must be set to '1' when no session is available"
        );
    }

    // ─── I5: resolve_force_re_pair_outcome (fail-closed) ────────────────────

    /// I5-d: Inconclusive sets FORCE_RE_PAIR_REQUIRED so ensure_safe_to_push blocks.
    ///
    /// Calls `apply_inconclusive_force_re_pair` directly (the production helper)
    /// so that stubbing out or deleting the helper body would break this test —
    /// replicating the `set_setting` calls in the test body would NOT achieve that.
    #[test]
    fn inconclusive_force_re_pair_sets_db_flag_blocking_push() {
        use crate::commands::sync::ensure_safe_to_push;

        let state = make_state();

        // Simulate sync_connected=true being persisted before detect_force_re_pair
        // runs (as persist_connect_settings does in gdrive_complete_connect).
        {
            let conn = state.lock().unwrap();
            memlore_engine::sync::connect::persist_connect_settings(
                &conn,
                &gdrive_pending_token("fake-token"),
                &crate::commands::sync::DesktopCredentialStore,
            )
            .unwrap();
        }

        // Call the production helper — this is the exact code both Inconclusive
        // arms delegate to. If the helper body is removed, this test breaks.
        {
            let conn = state.lock().unwrap();
            apply_inconclusive_force_re_pair(&conn, "keyring_check_inconclusive")
                .expect("apply_inconclusive_force_re_pair must succeed on a healthy in-memory db");
        }

        // Push must be blocked.
        let result = ensure_safe_to_push(&state);
        assert!(
            result.is_err(),
            "ensure_safe_to_push must be blocked after Inconclusive keyring check"
        );
        let msg = result.unwrap_err();
        // ensure_safe_to_push returns "Vault was rotated on another device. Re-pair before syncing."
        assert!(
            msg.to_lowercase().contains("re-pair") || msg.contains("force_re_pair"),
            "error must mention force-re-pair: {msg}"
        );

        // Verify the reason was stored by the helper.
        let conn = state.lock().unwrap();
        assert_eq!(
            db::get_setting(&conn, db::FORCE_RE_PAIR_REASON)
                .unwrap()
                .as_deref(),
            Some("keyring_check_inconclusive"),
            "FORCE_RE_PAIR_REASON must be set to keyring_check_inconclusive"
        );
    }

    /// `clear_force_re_pair` unblocks push after a stale Inconclusive flag.
    ///
    /// Calls the production helper directly so deleting its body breaks this
    /// test (same rationale as `inconclusive_force_re_pair_sets_db_flag_blocking_push`).
    #[test]
    fn clear_force_re_pair_unblocks_push_after_stale_inconclusive_flag() {
        use crate::commands::sync::ensure_safe_to_push;

        let state = make_state();
        {
            let conn = state.lock().unwrap();
            memlore_engine::sync::connect::persist_connect_settings(
                &conn,
                &gdrive_pending_token("fake-token"),
                &crate::commands::sync::DesktopCredentialStore,
            )
            .unwrap();
            // A transient Drive I/O error set the fail-closed flag earlier.
            apply_inconclusive_force_re_pair(&conn, "keyring_check_inconclusive")
                .expect("seed the stale flag");
        }
        assert!(
            ensure_safe_to_push(&state).is_err(),
            "precondition: push must be blocked while the flag is set"
        );

        {
            let conn = state.lock().unwrap();
            clear_force_re_pair(&conn).expect("clear_force_re_pair must succeed on a healthy db");
        }

        assert!(
            ensure_safe_to_push(&state).is_ok(),
            "push must be unblocked once the verified check clears the stale flag"
        );
        let conn = state.lock().unwrap();
        assert_eq!(
            db::get_setting(&conn, db::FORCE_RE_PAIR_REASON).unwrap(),
            None,
            "FORCE_RE_PAIR_REASON must be cleared alongside the required flag"
        );
    }

    /// gdrive_dev_repair_keyring (debug-only): sets keyring_dirty=1 AND clears
    /// both force-re-pair flags, so the next unlock regenerates _meta.json and
    /// push is no longer blocked.
    #[cfg(debug_assertions)]
    #[test]
    fn gdrive_dev_repair_keyring_sets_dirty_and_clears_force_re_pair() {
        let state = make_state();

        // Seed the stuck state: force-re-pair flags set, keyring not dirty.
        {
            let conn = state.lock().unwrap();
            apply_inconclusive_force_re_pair(&conn, "keyring_check_inconclusive")
                .expect("seed force-re-pair flags");
            db::delete_setting(&conn, db::KEYRING_DIRTY_KEY).unwrap();
        }

        {
            let conn = state.lock().unwrap();
            gdrive_dev_repair_keyring_inner(&conn)
                .expect("gdrive_dev_repair_keyring_inner must succeed on a healthy in-memory db");
        }

        let conn = state.lock().unwrap();
        assert_eq!(
            db::get_setting(&conn, db::KEYRING_DIRTY_KEY)
                .unwrap()
                .as_deref(),
            Some("1"),
            "keyring_dirty must be set so the next unlock regenerates _meta.json"
        );
        assert_eq!(
            db::get_setting(&conn, db::FORCE_RE_PAIR_REQUIRED).unwrap(),
            None,
            "FORCE_RE_PAIR_REQUIRED must be cleared"
        );
        assert_eq!(
            db::get_setting(&conn, db::FORCE_RE_PAIR_REASON).unwrap(),
            None,
            "FORCE_RE_PAIR_REASON must be cleared"
        );
    }

    // ─── gdrive_dev_dump_keyring (debug-only) ────────────────────────────────

    /// The dump must return every keyring file present on the provider,
    /// including EVERY `devices/*.json` entry — guards against it silently
    /// skipping the directory that matters most for requirement 4 (the cloud
    /// device slot must carry no key material, and a human can only see that
    /// by reading the raw bytes this command returns).
    #[tokio::test]
    async fn gdrive_dev_dump_keyring_inner_returns_every_keyring_file() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;
        use crate::sync::keyring_v2::io::{
            write_content, write_device_slot, write_meta, write_recovery,
        };
        use crate::sync::keyring_v2::types::{
            ContentListV2, DeviceSlotV2, KeyringMetaV2, RecoverySlotV2, KEYRING_V2_VERSION,
        };

        let provider = InMemoryKeyringProvider::new();

        write_meta(
            &provider,
            &KeyringMetaV2 {
                version: KEYRING_V2_VERSION,
                epoch: 1,
                master_fingerprint: "a".repeat(64),
                content_epoch: 0,
                recovery_generation: 0,
                created_at: 0,
                updated_at: 0,
            },
        )
        .await
        .unwrap();
        write_recovery(
            &provider,
            &RecoverySlotV2 {
                version: KEYRING_V2_VERSION,
                wrapped_master: "b".repeat(120),
                created_at: 0,
            },
        )
        .await
        .unwrap();
        write_content(
            &provider,
            &ContentListV2 {
                version: KEYRING_V2_VERSION,
                latest_epoch: 0,
                entries: vec![],
                created_at: 0,
            },
        )
        .await
        .unwrap();
        // Two device slots — the dump must include BOTH, not just the first.
        for id in [
            "11111111-2222-3333-4444-555555555555",
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        ] {
            write_device_slot(
                &provider,
                &DeviceSlotV2 {
                    version: KEYRING_V2_VERSION,
                    device_id: id.to_string(),
                    name: "Test Device".to_string(),
                    created_at: 0,
                    last_seen_at: 0,
                },
            )
            .await
            .unwrap();
        }

        let dump = gdrive_dev_dump_keyring_inner(&provider)
            .await
            .expect("dump must succeed");

        assert!(dump.contains("_meta.json"), "dump must include _meta.json");
        assert!(
            dump.contains("_recovery.json"),
            "dump must include _recovery.json"
        );
        assert!(
            dump.contains("_content.json"),
            "dump must include _content.json"
        );
        assert!(
            dump.contains("devices/11111111-2222-3333-4444-555555555555.json"),
            "dump must include the first device slot"
        );
        assert!(
            dump.contains("devices/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.json"),
            "dump must include the second device slot"
        );
        // The raw bytes of the DEVICE SLOT sections must carry no key
        // material. Scoped to the devices/ section only — `_recovery.json`
        // legitimately has a field literally named `wrapped_master` (the
        // 🚨 of this whole phase: two different structs share that field
        // name, and only one of them is supposed to die).
        let devices_section = dump
            .split_once("=== .meta/keyring/devices/")
            .map(|(_, rest)| rest)
            .expect("dump must contain a devices/ section");
        assert!(
            !devices_section.contains("wrapped_master") && !devices_section.contains("kek_salt"),
            "dumped device slots must carry no key material: {devices_section}"
        );
    }

    /// Absent files (fresh/empty cloud) must not panic — the dump reports them
    /// as absent rather than erroring out entirely.
    #[tokio::test]
    async fn gdrive_dev_dump_keyring_inner_handles_empty_cloud() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let provider = InMemoryKeyringProvider::new();
        let dump = gdrive_dev_dump_keyring_inner(&provider)
            .await
            .expect("dump must succeed even on an empty cloud");
        assert!(dump.contains("_meta.json"));
        assert!(dump.contains("absent"));
    }
}

/// Golden-fixture tests that drive the real first-run setup
/// (`commands::crypto`) and keyring publish (`publish_v2_keyring_with_provider`).
/// Moved from `sync/golden_fixtures.rs` so the engine never reaches into the glue.
#[cfg(test)]
mod golden_publish_tests {
    use crate::db;
    use crate::sync::engine::{SyncEngine, SyncTrigger};
    use crate::sync::golden_fixtures::fenced_provider;
    use crate::sync::golden_fixtures::test_support::{
        fixture_path, fresh_db, insert_entry, setup_golden_outbox_cloud, unb64, yjs_blob,
    };
    use crate::EncryptionKeyState;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    /// The standard all-zero-entropy BIP39 test vector (valid checksum). Not a secret.
    const FIXTURE_PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
         abandon abandon abandon abandon abandon abandon abandon abandon \
         abandon abandon abandon abandon abandon abandon abandon art";
    const FIXTURE_PASSWORD: &str = "12345678";
    const FIXTURE_GEN: u64 = 0;
    /// 1x1 PNG / 1x1 GIF: tiny stand-ins for the image and its thumbnail.
    const TINY_PNG_B64: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    const TINY_GIF_B64: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

    fn b64(bytes: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    /// Real first-run setup (`begin_` + `confirm_first_time_setup_inner`), with the
    /// randomly generated recovery phrase swapped for [`FIXTURE_PHRASE`] in the
    /// pending row, exactly as if the user had been shown that phrase.
    fn setup_fixture_vault() -> (
        crate::commands::crypto::V2KeyringPublishContext,
        crate::AppState,
        EncryptionKeyState,
    ) {
        use crate::commands::crypto::{
            begin_first_time_setup_inner, confirm_first_time_setup_inner,
        };
        use crate::utils::encryption::{encrypt_data, unwrap_key, KdfParams};
        use crate::utils::recovery::{derive_recovery_key, validate_recovery_mnemonic};

        let conn = fresh_db();
        let handle = begin_first_time_setup_inner(
            &conn,
            FIXTURE_PASSWORD,
            "Golden Desktop",
            KdfParams::FAST,
        )
        .unwrap();
        let mut row = db::get_pending_setup_by_id(&conn, &handle.setup_id)
            .unwrap()
            .unwrap();
        let master = unwrap_key(
            &row.wrapped_master,
            FIXTURE_PASSWORD,
            &hex::decode(&row.kek_salt).unwrap(),
        )
        .unwrap();
        let recovery_key =
            derive_recovery_key(&validate_recovery_mnemonic(FIXTURE_PHRASE).unwrap());
        row.recovery_wrapped = hex::encode(encrypt_data(&recovery_key, master.as_ref()).unwrap());
        row.mnemonic = FIXTURE_PHRASE.to_string();
        db::delete_pending_setup(&conn, &handle.setup_id).unwrap();
        db::insert_pending_setup(&conn, &row).unwrap();

        let words: Vec<&str> = FIXTURE_PHRASE.split_whitespace().collect();
        let answers: Vec<String> = handle
            .challenge_indices
            .iter()
            .map(|&i| words[i].to_string())
            .collect();
        let key_state = EncryptionKeyState::new();
        let (conn, ctx) = confirm_first_time_setup_inner(
            conn,
            &key_state,
            &handle.setup_id,
            &answers,
            FIXTURE_PASSWORD,
            Path::new(""),
            None,
            None,
            None,
        )
        .unwrap();
        (ctx, crate::AppState::new(conn), key_state)
    }

    fn collect_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for item in std::fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                collect_files(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap();
                let rel = rel.to_string_lossy().replace('\\', "/");
                out.insert(rel, b64(&std::fs::read(&path).unwrap()));
            }
        }
    }

    /// Regenerates the committed fixture. Gated twice: `#[ignore]` AND the env var,
    /// so a stray `--ignored` run never rewrites the oracle.
    #[tokio::test]
    #[ignore = "writes the frozen oracle; run only with MEMLORE_REGEN_FIXTURES=1"]
    async fn golden_desktop_fixture_regen() {
        if std::env::var("MEMLORE_REGEN_FIXTURES").as_deref() != Ok("1") {
            eprintln!("MEMLORE_REGEN_FIXTURES=1 not set: fixture left untouched");
            return;
        }
        let dir = TempDir::new().unwrap();
        let provider = Arc::new(fenced_provider(dir.path(), FIXTURE_GEN));
        let (ctx, state, key_state) = setup_fixture_vault();
        crate::commands::gdrive::publish_v2_keyring_with_provider(
            &*provider, &state, &ctx, &key_state,
        )
        .await
        .unwrap();

        // Seven synthetic entries. Index 1 carries tags, emotion, favorite and a
        // custom journal; index 5 is locked; index 6 carries the image.
        let media_dir = TempDir::new().unwrap();
        let png = unb64(TINY_PNG_B64);
        let gif = unb64(TINY_GIF_B64);
        let (entries, media_id, version_id) = {
            let conn = state.lock().unwrap();
            let texts = [
                ("Golden one", "First golden body"),
                ("Golden two", "Second golden body with tags"),
                ("Golden three", "Third golden body"),
                ("Golden four", "Fourth golden body"),
                ("Golden five", "Xin chào, đây là bản ghi thứ năm"),
                ("Golden six", "Sixth golden body, locked"),
                ("Golden seven", "Seventh golden body with an image"),
            ];
            let ids: Vec<String> = texts
                .iter()
                .map(|(t, b)| insert_entry(&conn, t, b))
                .collect();
            let journal = db::create_journal(&conn, "Golden journal", Some("#336699")).unwrap();
            db::move_entry_to_journal(&conn, &ids[1], &journal.id).unwrap();
            for name in ["alpha", "beta"] {
                let tag = db::create_tag(&conn, name, None).unwrap();
                db::add_tag_to_entry(&conn, &ids[1], &tag.id).unwrap();
            }
            assert!(db::toggle_favorite(&conn, &ids[1]).unwrap());
            db::update_entry_emotion(&conn, &ids[1], Some("good")).unwrap();
            db::update_entry_emotion(&conn, &ids[2], Some("bad")).unwrap();
            db::update_entry_emotion(&conn, &ids[3], Some("neutral")).unwrap();
            db::set_entry_locked(&conn, &ids[5], true).unwrap();

            let media_path = media_dir.path().join("golden.png");
            let thumb_path = media_dir.path().join("golden.thumb.gif");
            std::fs::write(&media_path, &png).unwrap();
            std::fs::write(&thumb_path, &gif).unwrap();
            let media = db::create_media(
                &conn,
                db::CreateMediaParams {
                    entry_id: &ids[6],
                    file_name: "golden.png",
                    file_type: "image/png",
                    storage_path: &media_path.to_string_lossy(),
                    file_size: Some(png.len() as i64),
                    sort_order: 0,
                    insertion_mode: "inline",
                    width: Some(1),
                    height: Some(1),
                    exif_date: None,
                    exif_latitude: None,
                    exif_longitude: None,
                },
            )
            .unwrap();
            db::update_media_thumbnail_path(&conn, &media.id, Some(&thumb_path.to_string_lossy()))
                .unwrap();

            let version_id = db::insert_entry_version(
                &conn,
                &ids[0],
                &yjs_blob(texts[0].1),
                "Golden version preview",
                &ctx.device_id,
            )
            .unwrap();
            for id in &ids {
                db::mark_entry_pending(&conn, id).unwrap();
            }
            let entries: Vec<serde_json::Value> = ids
                .iter()
                .zip(texts)
                .enumerate()
                .map(|(i, (id, (title, text)))| {
                    serde_json::json!({
                        "entry_id": id,
                        "title": title,
                        "content_text": text,
                        "journal_name": if i == 1 { "Golden journal" } else { "My Journal" },
                        "tags": if i == 1 { vec!["alpha", "beta"] } else { vec![] },
                        "emotion": match i { 1 => Some("good"), 2 => Some("bad"), 3 => Some("neutral"), _ => None },
                        "is_favorite": i == 1,
                        "is_locked": i == 5,
                        "media_ids": if i == 6 { vec![media.id.clone()] } else { vec![] },
                    })
                })
                .collect();
            (entries, media.id, version_id)
        };

        let key = key_state.with_sync_key(|k| Ok(Zeroizing::new(*k))).unwrap();
        let snapshot = key_state.snapshot_for_engine().unwrap();
        let summary = SyncEngine::new(provider.clone(), ctx.device_id.clone())
            .sync_now(&state, &key, &snapshot, SyncTrigger::Manual)
            .await
            .unwrap();
        assert!(
            summary.errors.is_empty(),
            "sync errors: {:?}",
            summary.errors
        );

        let mut files = BTreeMap::new();
        collect_files(dir.path(), dir.path(), &mut files);
        let fixture = serde_json::json!({
            "fixture_version": 1,
            "recovery_phrase": FIXTURE_PHRASE,
            "password": FIXTURE_PASSWORD,
            "device_id": ctx.device_id,
            "generation": FIXTURE_GEN,
            "files": files,
            "expected": {
                "entries": entries,
                "media": [{
                    "media_id": media_id,
                    "entry_index": 6,
                    "file_name": "golden.png",
                    "file_type": "image/png",
                    "bytes_b64": b64(&png),
                    "thumb_b64": b64(&gif),
                }],
                "versions": [{
                    "version_id": version_id,
                    "entry_index": 0,
                    "preview_text": "Golden version preview",
                    "content_text": entries[0]["content_text"].clone(),
                }],
                "tags": ["alpha", "beta"],
            },
        });
        let path = fixture_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_string_pretty(&fixture).unwrap() + "\n").unwrap();
    }

    /// (d) Keyring rotation leaves outbox untouched; web slot deleted by publish_keyring;
    /// (e) Authoritative cloud cleanup deletes outbox.
    #[tokio::test]
    async fn golden_outbox_rotation_and_cleanup() {
        let cloud = setup_golden_outbox_cloud();
        let files_before = cloud.list_outbox_files(&cloud.web_device_id).await.unwrap();
        assert_eq!(files_before.len(), 6, "6 outbox files initially present");

        let (_publish_ctx, app_state, ks) = setup_fixture_vault();
        {
            let conn = app_state.lock().unwrap();
            db::set_setting(
                &conn,
                db::CLOUD_MASTER_FINGERPRINT,
                &cloud.master_fingerprint,
            )
            .unwrap();
        }

        // Run rotation
        let (rotation_id, rot_ctx, new_epoch) = crate::sync::rotation::rotate::rotate_keys(
            cloud.provider.as_ref(),
            &app_state,
            &ks,
            FIXTURE_PASSWORD,
            None,
            Some(FIXTURE_PHRASE),
            None,
        )
        .await
        .unwrap();

        crate::sync::rotation::publish::publish_keyring(
            cloud.provider.as_ref(),
            &app_state,
            rotation_id,
            &rot_ctx,
            crate::sync::rotation::RecoverySource::Stashed,
            None,
            new_epoch,
        )
        .await
        .unwrap();

        // (d) Outbox files untouched by rotation
        let files_after = cloud.list_outbox_files(&cloud.web_device_id).await.unwrap();
        assert_eq!(
            files_before, files_after,
            "outbox files untouched by keyring rotation"
        );

        // (d) Web slot deleted by publish_keyring
        let slots = crate::sync::keyring_v2::io::list_device_slots(cloud.provider.as_ref())
            .await
            .unwrap();
        assert!(
            !slots.iter().any(|s| s.device_id == cloud.web_device_id),
            "web slot was deleted by publish_keyring"
        );

        // (e) Authoritative cloud cleanup deletes outbox
        let control = crate::sync::sync_control::SyncControlV1 {
            version: crate::sync::sync_control::SYNC_CONTROL_VERSION,
            recovery_generation: 0,
            recovery_lease: None,
            updated_at: 1,
        };
        std::fs::write(
            cloud.dir.path().join(".meta/control.json"),
            serde_json::to_vec(&control).unwrap(),
        )
        .unwrap();

        cloud
            .provider
            .clear_cloud_preserving_control()
            .await
            .unwrap();

        let files_cleaned = cloud.list_outbox_files(&cloud.web_device_id).await.unwrap();
        assert!(
            files_cleaned.is_empty(),
            "authoritative cloud cleanup deletes outbox"
        );
    }
}

//! The device list: rename, refresh from the cloud slots and remove. Moved from
//! the desktop `commands/crypto.rs` (mobile M2d plan, task 2.3); the callers
//! build the provider and hold the sync guard where a flow needs one.

use crate::db;
use crate::AppState;

/// Serialisable device info returned to the frontend.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DeviceInfo {
    pub device_id: String,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub is_current: bool,
    pub is_revoked: bool,
}

impl From<db::DeviceRow> for DeviceInfo {
    fn from(r: db::DeviceRow) -> Self {
        Self {
            device_id: r.device_id,
            name: r.name,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
            is_current: r.is_current,
            is_revoked: r.is_revoked,
        }
    }
}

#[derive(Debug)]
pub struct DeviceSlotUploadMaterial {
    pub device_id: String,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
}

#[derive(Debug)]
pub struct RenameDeviceOutcome {
    pub upload: Option<DeviceSlotUploadMaterial>,
    pub deferred: bool,
}

fn normalized_device_name(new_name: &str) -> Result<String, String> {
    let new_name_trimmed = new_name.trim().to_string();
    if new_name_trimmed.is_empty() {
        return Err("device name cannot be empty".to_string());
    }
    if new_name_trimmed.chars().count() > 80 {
        return Err("device name must be 80 characters or fewer".to_string());
    }
    if new_name_trimmed.len() > 128 {
        return Err("device name is too long (byte limit exceeded)".to_string());
    }
    Ok(new_name_trimmed)
}

pub fn rename_device_inner(
    conn: &rusqlite::Connection,
    device_id: &str,
    new_name: &str,
) -> Result<RenameDeviceOutcome, String> {
    let new_name_trimmed = normalized_device_name(new_name)?;
    let current_created_at = db::list_devices(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|r| r.device_id == device_id)
        .and_then(|r| r.is_current.then_some(r.created_at));

    db::update_device_name(conn, device_id, &new_name_trimmed).map_err(|e| e.to_string())?;

    let Some(created_at) = current_created_at else {
        return Ok(RenameDeviceOutcome {
            upload: None,
            deferred: false,
        });
    };

    if crate::sync::guard::is_sync_in_progress()
        || db::has_active_rotation_job(conn).map_err(|e| e.to_string())?
    {
        db::set_setting(conn, db::DEVICE_SLOT_DIRTY_KEY, "1").map_err(|e| e.to_string())?;
        return Ok(RenameDeviceOutcome {
            upload: None,
            deferred: true,
        });
    }

    let last_seen_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    Ok(RenameDeviceOutcome {
        upload: Some(DeviceSlotUploadMaterial {
            device_id: device_id.to_string(),
            name: new_name_trimmed,
            created_at,
            last_seen_at,
        }),
        deferred: false,
    })
}

pub fn mark_device_slot_dirty(conn: &rusqlite::Connection) {
    let _ = db::set_setting(conn, db::DEVICE_SLOT_DIRTY_KEY, "1");
}

pub fn begin_device_slot_upload_or_mark_dirty(
    conn: &rusqlite::Connection,
) -> Result<Option<crate::sync::guard::SyncInProgressGuard>, String> {
    let Some(guard) = crate::sync::guard::SyncInProgressGuard::try_acquire() else {
        mark_device_slot_dirty(conn);
        return Ok(None);
    };
    if db::has_active_rotation_job(conn).map_err(|e| e.to_string())? {
        mark_device_slot_dirty(conn);
        return Ok(None);
    }
    Ok(Some(guard))
}

pub fn clear_device_slot_dirty_if_upload_still_current(
    conn: &rusqlite::Connection,
    uploaded_name: &str,
) -> Result<(), String> {
    let current_name = db::list_devices(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|d| d.is_current)
        .map(|d| d.name);

    if current_name.as_deref() == Some(uploaded_name) {
        let _ = db::delete_setting(conn, db::DEVICE_SLOT_DIRTY_KEY);
    } else {
        mark_device_slot_dirty(conn);
    }

    Ok(())
}

/// Fetch all device slots from the cloud and upsert them into the local
/// `devices` table (see [`merge_device_slots_into_local`]). Returns the merged
/// list. The Tauri-free body of the desktop `refresh_devices_from_cloud`
/// command.
pub async fn refresh_devices_inner<P: crate::sync::keyring_v2::KeyringV2Io>(
    provider: &P,
    state: &AppState,
) -> Result<Vec<DeviceInfo>, String> {
    let slots = crate::sync::keyring_v2::io::list_device_slots(provider)
        .await
        .map_err(|e| e.to_string())?;

    {
        let conn = state.lock()?;
        let current_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
        merge_device_slots_into_local(&conn, &slots, &current_id);
    }

    // Return the merged local list.
    let conn = state.lock()?;
    let rows = db::list_devices(&conn).map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(DeviceInfo::from).collect())
}

/// Upsert cloud device slots into the local `devices` table.
///
/// The local table is authoritative for the CURRENT device's `last_seen_at`
/// (stamped after every successful sync). The cloud slot may carry an older
/// value (e.g. the slot wasn't republished since the last local sync), so for
/// the current device we preserve the local value rather than clobber it with
/// the cloud one. Peers take the cloud value as usual.
///
/// Best-effort per row: a failed upsert is logged and skipped rather than
/// aborting the whole merge.
///
/// Converges the local table to the cloud-authoritative set: after upserting
/// every cloud slot, any non-current local row whose device_id is absent from
/// the cloud listing is pruned (see `db::prune_devices_not_in`). This is what
/// removes a revoked/removed peer from this machine on the next refresh. The
/// current device is never pruned.
pub fn merge_device_slots_into_local(
    conn: &rusqlite::Connection,
    slots: &[crate::sync::keyring_v2::types::DeviceSlotV2],
    current_id: &str,
) {
    let local_current_last_seen = db::list_devices(conn).ok().and_then(|rows| {
        rows.into_iter()
            .find(|d| d.is_current)
            .map(|d| d.last_seen_at)
    });

    for slot in slots {
        let is_current = slot.device_id == current_id;
        let last_seen_at = if is_current {
            local_current_last_seen.unwrap_or(slot.last_seen_at)
        } else {
            slot.last_seen_at
        };
        if let Err(e) = db::upsert_device(
            conn,
            &db::DeviceRow {
                device_id: slot.device_id.clone(),
                name: slot.name.clone(),
                created_at: slot.created_at,
                last_seen_at,
                is_current,
                is_revoked: false,
            },
        ) {
            log::warn!(
                "merge_device_slots_into_local: upsert failed for device {}: {e}",
                slot.device_id
            );
            continue;
        }
        // upsert_device keeps a local revoke; a slot enrolled after the revoke
        // (fresh created_at AND last_seen_at) is a re-enrolment with a reused id
        // (re-onboarded browser), so show it again. The slot's created_at, not
        // the row's: upsert_device keeps the original one.
        match db::clear_device_revoke_if_slot_newer(
            conn,
            &slot.device_id,
            slot.created_at,
            slot.last_seen_at,
        ) {
            Ok(true) => log::info!(
                "merge_device_slots_into_local: device {} re-enrolled after its revoke",
                slot.device_id
            ),
            Ok(false) => {}
            Err(e) => log::warn!(
                "merge_device_slots_into_local: revoke check failed for device {}: {e}",
                slot.device_id
            ),
        }
    }

    // Converge local table to the authoritative cloud listing: delete any
    // non-current row whose device_id is absent from the cloud slots.
    // The current device is protected by the `is_current = 0` guard inside
    // prune_devices_not_in — it is NEVER deleted.
    let keep_ids: Vec<String> = slots.iter().map(|s| s.device_id.clone()).collect();
    if let Err(e) = db::prune_devices_not_in(conn, &keep_ids) {
        log::warn!("merge_device_slots_into_local: prune failed: {e}");
    }
}

/// The Tauri-free core of the desktop `remove_device` command: refuse the
/// current device → delete cloud slot → delete local row.
///
/// The cloud delete runs FIRST: if it fails, the local row survives, the
/// device stays visible, and the user can retry. The reverse order would leave
/// an orphaned cloud slot that `refresh_devices_from_cloud` resurrects locally.
pub async fn remove_device_inner<P: crate::sync::keyring_v2::KeyringV2Io>(
    provider: &P,
    state: &AppState,
    target_device_id: &str,
) -> Result<(), String> {
    {
        let conn = state.lock()?;
        let current_id = db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?;
        if target_device_id == current_id {
            return Err("Cannot remove the current device — use Sign Out instead.".to_string());
        }
    }

    // Idempotent: a slot that is already gone deletes as Ok.
    crate::sync::keyring_v2::io::delete_device_slot(provider, target_device_id)
        .await
        .map_err(|e| format!("remove_device: delete cloud slot: {e}"))?;

    let conn = state.lock()?;
    db::delete_device(&conn, target_device_id).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn
    }

    #[test]
    fn rename_device_sets_device_slot_dirty_when_sync_running() {
        use crate::sync::guard::SyncInProgressGuard;

        let _lock = crate::sync::guard::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-current".to_string(),
                name: "Old Name".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();

        let _held = SyncInProgressGuard::try_acquire().expect("guard must be free");
        let outcome = rename_device_inner(&conn, "dev-current", "New Name").unwrap();

        assert!(
            outcome.deferred,
            "current-device rename must defer slot upload while sync is active"
        );
        assert!(
            outcome.upload.is_none(),
            "deferred rename must not return cloud upload material"
        );
        let row = db::list_devices(&conn)
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == "dev-current")
            .unwrap();
        assert_eq!(row.name, "New Name");
        assert_eq!(
            db::get_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY).unwrap(),
            Some("1".to_string())
        );
        assert_eq!(
            db::get_setting(&conn, db::KEYRING_DIRTY_KEY).unwrap(),
            None,
            "rename-only deferral must not set keyring_dirty"
        );
    }

    #[test]
    fn rename_non_current_device_while_sync_running_updates_db_without_dirty_flag() {
        use crate::sync::guard::SyncInProgressGuard;

        let _lock = crate::sync::guard::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-other".to_string(),
                name: "Other Old".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();

        let _held = SyncInProgressGuard::try_acquire().expect("guard must be free");
        let outcome = rename_device_inner(&conn, "dev-other", "Other New").unwrap();

        assert!(
            !outcome.deferred,
            "non-current rename must remain local-only even during sync"
        );
        assert!(outcome.upload.is_none());
        let row = db::list_devices(&conn)
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == "dev-other")
            .unwrap();
        assert_eq!(row.name, "Other New");
        assert_eq!(
            db::get_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY).unwrap(),
            None
        );
    }

    #[test]
    fn rename_device_defers_if_sync_starts_before_immediate_upload() {
        use crate::sync::guard::SyncInProgressGuard;

        let _lock = crate::sync::guard::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-current".to_string(),
                name: "Old Name".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();
        db::set_setting(&conn, db::WRAPPED_ENCRYPTION_KEY_KEY, &"ab".repeat(67)).unwrap();
        db::set_setting(&conn, db::KEK_SALT_KEY, &"cd".repeat(16)).unwrap();

        let outcome = rename_device_inner(&conn, "dev-current", "New Name").unwrap();
        assert!(
            outcome.upload.is_some(),
            "rename should prepare upload material when sync is initially idle"
        );

        let _held = SyncInProgressGuard::try_acquire().expect("guard must be free");
        let guard = begin_device_slot_upload_or_mark_dirty(&conn).unwrap();

        assert!(
            guard.is_none(),
            "upload guard must not be granted after sync starts"
        );
        assert_eq!(
            db::get_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY).unwrap(),
            Some("1".to_string()),
            "rename must defer retry instead of uploading stale slot material"
        );
    }

    #[test]
    fn rename_upload_success_keeps_dirty_when_local_name_changed_during_upload() {
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-current".to_string(),
                name: "Uploaded Name".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();
        db::set_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY, "1").unwrap();
        db::update_device_name(&conn, "dev-current", "Newer Local Name").unwrap();

        clear_device_slot_dirty_if_upload_still_current(&conn, "Uploaded Name").unwrap();

        assert_eq!(
            db::get_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY).unwrap(),
            Some("1".to_string()),
            "dirty flag must remain so sync flushes the newer local device name"
        );
    }

    #[test]
    fn rename_upload_success_clears_dirty_when_uploaded_name_is_current() {
        let conn = setup();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-current".to_string(),
                name: "Uploaded Name".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();
        db::set_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY, "1").unwrap();

        clear_device_slot_dirty_if_upload_still_current(&conn, "Uploaded Name").unwrap();

        assert_eq!(
            db::get_setting(&conn, db::DEVICE_SLOT_DIRTY_KEY).unwrap(),
            None
        );
    }

    /// merge_device_slots_into_local: the current device's local last_seen_at is
    /// preserved (NOT overwritten by the stale cloud slot value), while a peer
    /// device takes the cloud value. Regression guard for the "This device shows
    /// 10 hours ago right after sync" bug.
    #[test]
    fn merge_preserves_current_device_last_seen() {
        use crate::sync::keyring_v2::types::{DeviceSlotV2, KEYRING_V2_VERSION};

        let conn = setup();

        // Local current device, freshly synced (last_seen_at = 2000).
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "dev-current".to_string(),
                name: "This Mac".to_string(),
                created_at: 1000,
                last_seen_at: 2000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();

        let mk_slot = |id: &str, last_seen: i64| DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: id.to_string(),
            name: id.to_string(),
            created_at: 1000,
            last_seen_at: last_seen,
        };

        // Cloud carries a STALE value (500) for the current device and a fresh
        // value (3000) for a peer.
        let slots = vec![mk_slot("dev-current", 500), mk_slot("dev-peer", 3000)];

        merge_device_slots_into_local(&conn, &slots, "dev-current");

        let rows = db::list_devices(&conn).unwrap();
        let current = rows.iter().find(|d| d.device_id == "dev-current").unwrap();
        let peer = rows.iter().find(|d| d.device_id == "dev-peer").unwrap();
        assert_eq!(
            current.last_seen_at, 2000,
            "current device must keep its fresh local last_seen_at, not the stale cloud 500"
        );
        assert_eq!(
            peer.last_seen_at, 3000,
            "peer device must take the cloud last_seen_at"
        );
    }

    // ─── prune-on-hydrate: regression tests for revoked-device-resurrection ──
    //
    // These tests verify that merge_device_slots_into_local converges the local
    // devices table to the cloud-authoritative set (cloud listing is the source
    // of truth). Before the fix the merge was additive-only and rows absent from
    // the cloud listing were never removed.

    /// merge_device_slots_into_local with cloud={A} and local={A(current),B,C}
    /// must converge to {A} only — peers absent from cloud are pruned.
    ///
    /// This is the direct regression for the "revoked device stays in the list"
    /// bug: before the fix, B and C were never deleted.
    #[test]
    fn merge_device_slots_prunes_peers_absent_from_cloud() {
        use crate::sync::keyring_v2::types::{DeviceSlotV2, KEYRING_V2_VERSION};

        let conn = setup();

        // Seed local table: A (current), B (peer), C (peer — simulates revoked-on-cloud).
        for (id, current) in &[("dev-a", true), ("dev-b", false), ("dev-c", false)] {
            db::upsert_device(
                &conn,
                &db::DeviceRow {
                    device_id: id.to_string(),
                    name: format!("Device {id}"),
                    created_at: 1000,
                    last_seen_at: 1000,
                    is_current: *current,
                    is_revoked: false,
                },
            )
            .unwrap();
        }

        // Cloud listing contains ONLY A.
        let cloud_slots = vec![DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: "dev-a".to_string(),
            name: "Device dev-a".to_string(),
            created_at: 1000,
            last_seen_at: 1000,
        }];

        merge_device_slots_into_local(&conn, &cloud_slots, "dev-a");

        let rows = db::list_devices(&conn).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "local table must converge to cloud listing: expected 1 row, got {} — \
             peers absent from cloud (dev-b, dev-c) must be pruned",
            rows.len()
        );
        assert_eq!(rows[0].device_id, "dev-a", "only dev-a must remain");
        assert!(rows[0].is_current, "dev-a must still be marked current");
    }

    /// A revoked row (is_revoked=1) present locally but absent from cloud IS
    /// pruned on merge — proves revoked devices disappear everywhere on the
    /// next refresh after the revoking machine pushes to cloud.
    #[test]
    fn merge_device_slots_prunes_revoked_row_absent_from_cloud() {
        use crate::sync::keyring_v2::types::{DeviceSlotV2, KEYRING_V2_VERSION};

        let conn = setup();

        // Local: Mac (current) + MacVM (revoked, absent from cloud).
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "mac".to_string(),
                name: "Mac".to_string(),
                created_at: 1000,
                last_seen_at: 1000,
                is_current: true,
                is_revoked: false,
            },
        )
        .unwrap();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: "mac-vm".to_string(),
                name: "Mac VM".to_string(),
                created_at: 2000,
                last_seen_at: 2000,
                is_current: false,
                is_revoked: true, // marked revoked locally by finalize_publish_local
            },
        )
        .unwrap();

        // Cloud listing has only "mac" (mac-vm was deleted by publish_keyring).
        let cloud_slots = vec![DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: "mac".to_string(),
            name: "Mac".to_string(),
            created_at: 1000,
            last_seen_at: 1000,
        }];

        merge_device_slots_into_local(&conn, &cloud_slots, "mac");

        let rows = db::list_devices(&conn).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "revoked device absent from cloud must be pruned on merge; got {} rows",
            rows.len()
        );
        assert!(
            !rows.iter().any(|r| r.device_id == "mac-vm"),
            "mac-vm must not appear after merge"
        );
    }

    /// Local "mac" (current) + "web" revoked locally. With `revoke_job`, a DONE
    /// rotation that revoked "web" is stamped at `REVOKE_AT` (like
    /// `finalize_publish_local`); without it there is no rotation row at all.
    const REVOKE_AT: i64 = 5000;

    fn seed_revoked_web(conn: &Connection, revoke_job: bool) {
        for (id, is_current) in [("mac", true), ("web", false)] {
            db::upsert_device(
                conn,
                &db::DeviceRow {
                    device_id: id.to_string(),
                    name: id.to_string(),
                    created_at: 1000,
                    last_seen_at: 1000,
                    is_current,
                    is_revoked: false,
                },
            )
            .unwrap();
        }
        db::mark_device_revoked(conn, "web").unwrap();
        if revoke_job {
            let _now = crate::utils::time::pin_now_unix(REVOKE_AT);
            let id = db::insert_rotation_job(conn, "fp-a", "fp-b", 1, 2, Some("web")).unwrap();
            db::update_rotation_job_state(conn, id, "done").unwrap();
        }
    }

    fn merge_web_slot(conn: &Connection, web_created_at: i64, web_last_seen: i64) -> bool {
        use crate::sync::keyring_v2::types::{DeviceSlotV2, KEYRING_V2_VERSION};
        let slot = |id: &str, created_at: i64, last_seen_at: i64| DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: id.to_string(),
            name: id.to_string(),
            created_at,
            last_seen_at,
        };
        merge_device_slots_into_local(
            conn,
            &[
                slot("mac", 1000, 1000),
                slot("web", web_created_at, web_last_seen),
            ],
            "mac",
        );
        db::list_devices(conn)
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == "web")
            .expect("the re-uploaded web slot keeps its row")
            .is_revoked
    }

    /// L1083: a browser re-onboarded after a revoke re-uploads the SAME slot id
    /// with a fresh `created_at == last_seen_at` (`buildDeviceSlot(now, now)`).
    /// A slot enrolled strictly after the revoking rotation finished is a new
    /// enrolment, so the row is shown again.
    #[test]
    fn revoked_device_with_newer_slot_becomes_visible() {
        let conn = setup();
        seed_revoked_web(&conn, true);
        assert!(
            !merge_web_slot(&conn, REVOKE_AT + 1, REVOKE_AT + 1),
            "a slot enrolled after the revoke must clear is_revoked"
        );
    }

    /// Fail closed: a slot not strictly newer than the revoke (same second), a
    /// revoked device that only bumps `last_seen_at` (even far in the future)
    /// while keeping its old `created_at`, or a revoked row with no
    /// rotation_job row to date the revoke, stays revoked.
    #[test]
    fn revoked_device_with_same_age_slot_stays_revoked() {
        for (case, revoke_job, web_created_at, web_last_seen) in [
            ("same-age slot", true, REVOKE_AT, REVOKE_AT),
            (
                "old created_at, far-future last_seen_at",
                true,
                1000,
                REVOKE_AT + 1_000_000,
            ),
            (
                "fresh created_at, same-age last_seen_at",
                true,
                REVOKE_AT + 1,
                REVOKE_AT,
            ),
            (
                "no rotation_job row",
                false,
                REVOKE_AT + 1_000_000,
                REVOKE_AT + 1_000_000,
            ),
        ] {
            let conn = setup();
            seed_revoked_web(&conn, revoke_job);
            assert!(
                merge_web_slot(&conn, web_created_at, web_last_seen),
                "{case}: the row must stay revoked"
            );
        }
    }

    // ─── remove_device_inner ─────────────────────────────────────────────────

    fn remove_test_state_with_peer(peer_id: &str) -> AppState {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        db::upsert_device(
            &conn,
            &db::DeviceRow {
                device_id: peer_id.to_string(),
                name: "Old phone".to_string(),
                created_at: 1_700_000_000,
                last_seen_at: 1_700_000_001,
                is_current: false,
                is_revoked: false,
            },
        )
        .unwrap();
        AppState::new(conn)
    }

    async fn write_peer_slot(
        provider: &crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider,
        peer_id: &str,
    ) {
        use crate::sync::keyring_v2::types::DeviceSlotV2;
        use crate::sync::keyring_v2::KEYRING_V2_VERSION;

        let slot = DeviceSlotV2 {
            version: KEYRING_V2_VERSION,
            device_id: peer_id.to_string(),
            name: "Old phone".to_string(),
            created_at: 1_700_000_000,
            last_seen_at: 1_700_000_001,
        };
        crate::sync::keyring_v2::io::write_device_slot(provider, &slot)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn remove_device_inner_deletes_cloud_slot_and_local_row() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let peer_id = "11111111-1111-4111-8111-111111111111";
        let state = remove_test_state_with_peer(peer_id);
        let provider = InMemoryKeyringProvider::new();
        write_peer_slot(&provider, peer_id).await;

        remove_device_inner(&provider, &state, peer_id)
            .await
            .expect("remove must succeed");

        let slots = crate::sync::keyring_v2::io::list_device_slots(&provider)
            .await
            .unwrap();
        assert!(slots.is_empty(), "cloud slot must be deleted");

        let conn = state.lock().unwrap();
        let rows = db::list_devices(&conn).unwrap();
        assert!(
            !rows.iter().any(|d| d.device_id == peer_id),
            "local row must be deleted"
        );
    }

    /// Composed lifecycle of the `remove_device` command body: guard held →
    /// removal queued (nothing touched) → holder releases → waiting acquire
    /// succeeds → inner runs under the guard → guard released after cleanup.
    /// `remove_device` itself takes an `AppHandle` and is not unit-testable,
    /// so this stitches the same two pieces it composes.
    #[tokio::test(start_paused = true)]
    async fn remove_device_queues_behind_sync_guard_then_runs_and_releases() {
        use crate::sync::guard::{is_sync_in_progress, SyncInProgressGuard};
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let _lock = crate::sync::guard::SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let peer_id = "22222222-2222-4222-8222-222222222222";
        let state = remove_test_state_with_peer(peer_id);
        let provider = InMemoryKeyringProvider::new();
        write_peer_slot(&provider, peer_id).await;

        // While a sync holds the guard, the waiting acquire must come back
        // empty (zero timeout) and the removal must not have started.
        let holder = SyncInProgressGuard::try_acquire().expect("guard must be free");
        assert!(
            SyncInProgressGuard::acquire_waiting(std::time::Duration::ZERO)
                .await
                .is_none(),
            "queued removal must not steal the slot from the running sync"
        );
        let slots = crate::sync::keyring_v2::io::list_device_slots(&provider)
            .await
            .unwrap();
        assert_eq!(
            slots
                .iter()
                .map(|s| s.device_id.as_str())
                .collect::<Vec<_>>(),
            vec![peer_id],
            "queued removal must not touch the peer slot yet"
        );

        // Holder releases → the queued acquire wins and the removal runs
        // with the guard held, exactly like the command body.
        drop(holder);
        let guard = SyncInProgressGuard::acquire_waiting(std::time::Duration::from_secs(10))
            .await
            .expect("slot must be granted once the sync releases");
        assert!(
            is_sync_in_progress(),
            "removal must hold the sync slot while it runs"
        );
        remove_device_inner(&provider, &state, peer_id)
            .await
            .expect("queued removal must succeed after the sync releases");
        drop(guard);

        assert!(
            !is_sync_in_progress(),
            "sync slot must be released after the removal finishes"
        );
        let slots = crate::sync::keyring_v2::io::list_device_slots(&provider)
            .await
            .unwrap();
        assert!(slots.is_empty(), "cloud slot must be deleted");
        let conn = state.lock().unwrap();
        assert!(
            !db::list_devices(&conn)
                .unwrap()
                .iter()
                .any(|d| d.device_id == peer_id),
            "local row must be deleted"
        );
    }

    #[tokio::test]
    async fn remove_device_inner_rejects_current_device() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let current_id = db::get_or_create_device_id(&conn).unwrap();
        let state = AppState::new(conn);
        let provider = InMemoryKeyringProvider::new();

        let err = remove_device_inner(&provider, &state, &current_id)
            .await
            .expect_err("removing the current device must fail");
        assert!(
            err.contains("current device"),
            "error must mention the current device, got: {err}"
        );
    }

    #[tokio::test]
    async fn remove_device_inner_keeps_local_row_when_cloud_delete_fails() {
        use crate::sync::keyring_v2::KeyringV2Io;
        use crate::sync::provider::SyncError;
        use async_trait::async_trait;

        struct DeleteFailsProvider;

        #[async_trait]
        impl KeyringV2Io for DeleteFailsProvider {
            async fn read_file(&self, _path: &str) -> Result<Vec<u8>, SyncError> {
                Err(SyncError::NotFound("nope".to_string()))
            }
            async fn write_file(&self, _path: &str, _data: &[u8]) -> Result<(), SyncError> {
                Ok(())
            }
            async fn delete_file(&self, _path: &str) -> Result<(), SyncError> {
                Err(SyncError::Network("simulated timeout".to_string()))
            }
            async fn list_files(&self, _prefix: &str) -> Result<Vec<String>, SyncError> {
                Ok(vec![])
            }
        }

        let peer_id = "22222222-2222-4222-8222-222222222222";
        let state = remove_test_state_with_peer(peer_id);

        let result = remove_device_inner(&DeleteFailsProvider, &state, peer_id).await;
        assert!(result.is_err(), "cloud failure must surface as an error");

        let conn = state.lock().unwrap();
        let rows = db::list_devices(&conn).unwrap();
        assert!(
            rows.iter().any(|d| d.device_id == peer_id),
            "local row must survive when the cloud delete fails"
        );
    }

    #[tokio::test]
    async fn remove_device_inner_is_idempotent_for_unknown_device() {
        use crate::sync::keyring_v2::io::test_support::InMemoryKeyringProvider;

        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let state = AppState::new(conn);
        let provider = InMemoryKeyringProvider::new();

        remove_device_inner(&provider, &state, "33333333-3333-4333-8333-333333333333")
            .await
            .expect("removing an already-gone device must be a no-op success");
    }
}

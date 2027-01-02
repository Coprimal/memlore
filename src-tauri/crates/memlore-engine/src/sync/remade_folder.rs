//! Sync folders that builds up to v0.3.0 made anew when the real one was away.
//!
//! Such a folder has no `control.json`. When the real one never came back, all
//! devices of the vault kept exchanging entries there, and refusing it would
//! stop them all. It is taken over, as the folder it has become, only on proof
//! that it is this vault's and in use by another device too.

use super::force_re_pair::{detect_force_re_pair, ForceRePairCheck};
use super::keyring_publish::try_reupload_keyring_with_provider;
use super::local_provider::LocalSyncProvider;
use super::metadata::DeviceMetadata;
use super::provider::{SyncError, SyncProvider};
use crate::db;
use crate::utils::encryption::decrypt_data_with_state;
use crate::AppState;
use crate::EncryptionKeyState;

/// Give `folder`, in which `control.json` is missing, what connect would have
/// given it: the keyring (so that another device can join) and the control
/// file. `Ok(false)`: not proven, nothing was written.
pub(super) async fn adopt_remade_folder(
    state: &AppState,
    key_state: &EncryptionKeyState,
    folder: &LocalSyncProvider,
) -> Result<bool, String> {
    let (own_id, pushed_manifest) = {
        let conn = state.lock()?;
        // Above 0 the vault was recovered once. A control file at 0 would not
        // match it, and older builds never pushed into such a folder either.
        if db::get_sync_recovery_generation(&conn).map_err(|e| e.to_string())? != 0 {
            return Ok(false);
        }
        (
            db::get_or_create_device_id(&conn).map_err(|e| e.to_string())?,
            db::get_surface_push_hash(&conn, "metadata").map_err(|e| e.to_string())?,
        )
    };
    // Every clean cycle wrote this device's slot, also into a folder made anew.
    // It takes the place of the control file as the proof that the folder is
    // still there, so the writes below cannot make a root either.
    let folder = LocalSyncProvider::new(folder.root())
        .with_recovery_fence(0, None)
        .with_witness(format!("keyring/devices/{own_id}.json"));
    // The keys as the engine opens a peer's files with them.
    let keys = key_state.snapshot_for_engine()?;
    if !is_shared_by_this_vault(&folder, &keys, &own_id, pushed_manifest).await {
        return Ok(false);
    }
    match detect_force_re_pair(&folder, state).await {
        Ok(ForceRePairCheck::Verified) => {}
        // No keyring yet. Before the control file: with that one alone the folder
        // would look like an empty vault to a device that joins.
        Ok(ForceRePairCheck::Skipped) => {
            if let Err(e) = try_reupload_keyring_with_provider(state, &folder, key_state).await {
                log::warn!("sync folder without control.json: keyring not written: {e}");
                return Ok(false);
            }
        }
        // Another keyring (a peer rotated): the device that wrote it takes over.
        Ok(ForceRePairCheck::Mismatch(_)) | Err(_) => return Ok(false),
    }
    // Generation 0 is what the missing file has been read as all along
    // (`read_control_or_initial`).
    super::recovery::bootstrap_sync_control(&folder, crate::utils::time::now_unix())
        .await
        .map_err(|e| e.to_string())?;
    log::warn!("sync folder without control.json: in use by this vault's devices, taken over");
    Ok(true)
}

/// This device's manifest there is the last one it pushed, at least one other
/// device pushes there, and every other device's settings open with this
/// vault's keys. Manifests carry no vault id, so the keys are the identity.
async fn is_shared_by_this_vault(
    folder: &LocalSyncProvider,
    key_state: &EncryptionKeyState,
    own_id: &str,
    pushed_manifest: Option<String>,
) -> bool {
    async fn manifest(folder: &LocalSyncProvider, id: &str) -> Option<DeviceMetadata> {
        let bytes = SyncProvider::read_file(folder, &format!("{id}/metadata.json")).await;
        serde_json::from_slice(&bytes.ok()?).ok()
    }
    let own = manifest(folder, own_id).await;
    let own_hash = own.as_ref().and_then(super::engine::manifest_hash);
    if own_hash.is_none() || own_hash != pushed_manifest || !folder.holds_only_remade_files().await
    {
        return false;
    }
    let Ok(devices) = SyncProvider::list_devices(folder).await else {
        return false;
    };
    let mut peers = 0;
    for id in devices {
        if id == own_id {
            continue;
        }
        let pushes = manifest(folder, &id).await.is_some();
        match SyncProvider::read_file(folder, &format!("{id}/settings.bin")).await {
            Ok(sealed) if decrypt_data_with_state(&sealed, key_state).is_ok() => {
                peers += usize::from(pushes);
            }
            // No data of its own there: the outbox folder of a browser.
            Err(SyncError::NotFound(_)) if !pushes => {}
            _ => return false,
        }
    }
    peers > 0
}

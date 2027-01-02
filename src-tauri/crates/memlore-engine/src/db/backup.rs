use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

use super::queries::*;
use crate::ai::provider::{classify_endpoint, settings_keys as ai, EndpointClass};
use crate::ops::ai_config::{preset_endpoint_editable, PROVIDER_KEYRING};
use crate::sync::connect::{
    GDRIVE_SCOPE_UPGRADE_REQUIRED_KEY, GDRIVE_STORAGE_APP_USED_KEY, GDRIVE_STORAGE_TOTAL_KEY,
    GDRIVE_STORAGE_USED_KEY,
};

const FULL_SNAPSHOT_VERSION: u32 = 1;

// `entry_embedding_jobs` (the device-local dirty queue) is deliberately NOT
// included here — it is transient/per-device state, not user data.
const FULL_SNAPSHOT_TABLES: &[&str] = &[
    "settings",
    "journals",
    "tags",
    "entries",
    "entry_tags",
    "media",
    "journal_auto_tags",
    "sync_state",
    "journal_sync_state",
    "entry_versions",
    "entry_embedding_chunks",
    "location_aliases",
    "templates",
    "streak_cache",
    "reminders",
    "chat_sessions",
    "chat_messages",
    "ai_audit_log",
    "google_fonts_catalog",
    "google_fonts_catalog_meta",
    "devices",
    "rotation_job",
    "rotation_job_items",
    "pending_first_time_setup",
];

/// Tables that belong to the device and not to the journal: the devices of its
/// vault, its unfinished key change and its set-up. A restore never takes them
/// from a backup and leaves this device's own rows alone.
const DEVICE_TABLES: &[&str] = &[
    "devices",
    "rotation_job",
    "rotation_job_items",
    "pending_first_time_setup",
];

/// What the device of the backup had pushed. A restore makes these rows itself.
const PUSHED_TABLES: &[&str] = &["sync_state", "journal_sync_state"];

/// Settings that no sync carries to another device and that a restore takes from
/// a backup all the same. See [`is_restored_setting`].
const RESTORED_LOCAL_SETTINGS: &[&str] = &[
    // How the app looks and behaves.
    "ui_language",
    "theme_surface_style",
    "editor_media_strip_collapsed",
    "editor_mention_include_locked",
    "editor_right_to_left_enabled",
    "media_view_mode",
    "media_cache_max_bytes",
    "media_max_photo_upload_bytes",
    "media_max_video_upload_bytes",
    "speech_language",
    // But see [`restore_full_snapshot`] for the online ones.
    MAP_TILE_SOURCE,
    "ai_show_message_meta",
    // Names a journal of the backup.
    ai::MCP_DEFAULT_JOURNAL_ID,
    // The user's own keys, each for a service with a fixed address or, for
    // `custom`, for the address that comes with it. Never kept beside a provider
    // of the backup, which could send this device's key somewhere else.
    PROVIDER_KEYRING,
    "mapbox_api_key",
    "maptiler_api_key",
    "google_api_key",
];

/// Settings that sync carries and a file may not bring. A peer holds the keys of
/// the vault; a backup can come from anybody.
const NOT_FROM_A_FILE: &[&str] = &[
    // Consent to send raw entries to a hosted provider, see [`AI_CONSENTS`].
    ai::MEMORY_ALLOW_HOSTED,
    // They open locked entries to the AI.
    ai::EMBED_INCLUDE_PROTECTED,
    ai::MEMORY_INCLUDE_PROTECTED,
    // Checked one by one in [`restore_provider_endpoints`].
    AI_PROVIDER_ENDPOINTS_KEY,
    // Made from the table `invisible_vaults` at every push, never a row.
    INVISIBLE_VAULTS_JSON_KEY,
];

/// What the user agreed to for the AI providers that are set up here. Never taken
/// from a backup, and gone once a backup changes the providers: the app must ask
/// again before a text goes to one it was not asked about.
const AI_CONSENTS: &[&str] = &[
    ai::PRIVACY_ACCEPTED_AT,
    ai::privacy::ACCEPTED_LOCAL,
    ai::privacy::ACCEPTED_REMOTE,
    ai::privacy::ACCEPTED_SUBSCRIPTION,
    ai::privacy::ACCEPTED_ON_DEVICE,
    ai::bulk_context::ACCEPTED_LOCAL,
    ai::bulk_context::ACCEPTED_REMOTE,
    ai::bulk_context::ACCEPTED_SUBSCRIPTION,
    ai::bulk_context::ACCEPTED_ON_DEVICE,
    "ai_gen_privacy_accepted_at",
    "ai_embed_privacy_accepted_at",
    ai::BACKGROUND_INDEXING_HOSTED_CONSENT_AT,
    ai::MEMORY_ALLOW_HOSTED,
    ai::EMBED_SYNC_DECISION,
    ai::MEMORY_EMBED_SYNC_DECISION,
];

/// Which provider gets which text, and under whose account.
const AI_PROVIDER_SETTINGS: &[&str] = &[
    ai::gen::PROVIDER,
    ai::gen::CHAT_MODEL,
    ai::image::PROVIDER,
    ai::image::IMAGE_MODEL,
    ai::embed::PROVIDER,
    ai::embed::EMBEDDING_MODEL,
    ai::memory_gen::PROVIDER,
    ai::memory_gen::CHAT_MODEL,
    ai::memory_embed::PROVIDER,
    ai::memory_embed::EMBEDDING_MODEL,
    PROVIDER_KEYRING,
];

/// `offline`, `mapkit`, `maptiler`, or empty when none was picked.
const MAP_TILE_SOURCE: &str = "map_tile_source";

/// A path on the disk of the device that made the backup. The font is picked again.
const CUSTOM_FONT_PATH: &str = "theme_custom_google_font_local_path";

/// The sync connection of this device. Not here: `gdrive_client_id` and
/// `gdrive_client_secret`, which name the app and no account.
const SYNC_CONNECTION_SETTINGS: &[&str] = &[
    "sync_connected",
    LAST_SYNC_AT_KEY,
    SYNC_FOLDER_CHECKED_KEY,
    "gdrive_refresh_token",
    "gdrive_root_folder_id",
    "gdrive_email",
    GDRIVE_STORAGE_USED_KEY,
    GDRIVE_STORAGE_TOTAL_KEY,
    GDRIVE_STORAGE_APP_USED_KEY,
    GDRIVE_SCOPE_UPGRADE_REQUIRED_KEY,
];

/// Whether a restore takes this setting from a backup. Only what is listed: any
/// other one stays as it is on this device, so that no identity, no key of a
/// vault, no sync connection and no consent can come out of a file.
fn is_restored_setting(key: &str) -> bool {
    (is_syncable_setting(key) && !NOT_FROM_A_FILE.contains(&key))
        || RESTORED_LOCAL_SETTINGS.contains(&key)
        // Which Apple Journal entries the restored journals hold.
        || key.starts_with(APPLE_IMPORT_FINGERPRINT_INDEX_PREFIX)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FullBackupSnapshot {
    pub snapshot_version: u32,
    pub tables: Vec<BackupTable>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupTable {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<BackupValue>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum BackupValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupMediaFile {
    pub id: String,
    pub file_name: String,
    pub storage_path: String,
}

pub fn export_full_snapshot(conn: &Connection) -> Result<FullBackupSnapshot> {
    let mut tables = Vec::with_capacity(FULL_SNAPSHOT_TABLES.len());
    for table_name in FULL_SNAPSHOT_TABLES {
        if !table_exists(conn, table_name)? {
            continue;
        }
        let columns = table_columns(conn, table_name)?;
        let mut rows = table_rows(conn, table_name, &columns)?;
        if *table_name == "settings" {
            // It tells about the sync folder of this device.
            let mark = BackupValue::Text(OWN_FOLDER_FIRST_KEY.to_string());
            rows.retain(|row| !row.contains(&mark));
        }
        tables.push(BackupTable {
            name: (*table_name).to_string(),
            columns,
            rows,
        });
    }
    Ok(FullBackupSnapshot {
        snapshot_version: FULL_SNAPSHOT_VERSION,
        tables,
    })
}

/// Puts the journal of a backup in place of the one that is here: entries,
/// journals, tags, media rows, templates, chats and preferences.
///
/// This device stays itself. Its id, its registration and the keys of its vault
/// are not touched, whatever the backup says, and it is connected to no sync
/// folder afterwards, not even to its own: with the backup's id, connection or
/// push records, the next cycle would write into the folder of the device that
/// made the backup. Everything counts as never pushed, as on a device that was
/// never connected. The caller does the same for the media with
/// [`requeue_restored_media`], once it has put the files in place.
///
/// The backup can be older than what this device has pushed. So the first cycle
/// after a later connect takes back what is newer in the device's own folder,
/// before it writes there ([`OWN_FOLDER_FIRST_KEY`]).
///
/// The caller holds a transaction.
pub fn restore_full_snapshot(conn: &Connection, snapshot: &FullBackupSnapshot) -> Result<()> {
    if snapshot.snapshot_version != FULL_SNAPSHOT_VERSION {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "unsupported full snapshot version {}",
            snapshot.snapshot_version
        )));
    }

    let map_source_before = get_setting(conn, MAP_TILE_SOURCE)?;
    let providers_before = ai_providers(conn)?;
    let endpoints_before = get_setting(conn, AI_PROVIDER_ENDPOINTS_KEY)?.unwrap_or_default();
    let indexing_consent = get_setting(conn, ai::BACKGROUND_INDEXING_HOSTED_CONSENT_AT)?;
    conn.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    for table_name in FULL_SNAPSHOT_TABLES.iter().rev() {
        if *table_name == "settings" {
            delete_restored_settings(conn)?;
        } else if !DEVICE_TABLES.contains(table_name) && table_exists(conn, table_name)? {
            conn.execute(&format!("DELETE FROM {}", quote_ident(table_name)), [])?;
        }
    }

    for table_name in FULL_SNAPSHOT_TABLES {
        if DEVICE_TABLES.contains(table_name) || PUSHED_TABLES.contains(table_name) {
            continue;
        }
        let Some(table) = snapshot.tables.iter().find(|t| t.name == *table_name) else {
            continue;
        };
        if table.columns.is_empty() {
            continue;
        }
        // An older backup lacks the columns added since: they take their default,
        // as in `migrate`. In an upgraded vault they stand in another order.
        let known = table_columns(conn, &table.name)?;
        if table.columns.iter().any(|col| !known.contains(col)) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "snapshot table {} columns do not match current schema",
                table.name
            )));
        }
        insert_table_rows(conn, table)?;
    }

    // An online map tells a company which places the journal shows. A file must
    // not turn one on: any source but the offline one counts as online.
    let map_source = get_setting(conn, MAP_TILE_SOURCE)?;
    let is_offline = matches!(map_source.as_deref(), None | Some("" | "offline"));
    if !is_offline && map_source != map_source_before {
        match map_source_before {
            Some(source) => set_setting(conn, MAP_TILE_SOURCE, &source)?,
            None => forget_setting(conn, MAP_TILE_SOURCE)?,
        }
    }

    // A photo of the backup is here again. The note that it was deleted would go
    // out with the next push and take it away from every device.
    conn.execute(
        "DELETE FROM media_tombstones WHERE id IN (SELECT id FROM media)",
        [],
    )?;

    restore_provider_endpoints(conn, snapshot, &endpoints_before)?;
    if ai_providers(conn)? != providers_before {
        for key in AI_CONSENTS {
            forget_setting(conn, key)?;
        }
    } else if let Some(agreed_at) = indexing_consent {
        // Writing the address anew looked like a change of it.
        set_setting(conn, ai::BACKGROUND_INDEXING_HOSTED_CONSENT_AT, &agreed_at)?;
    }

    clear_sync_provider(conn)?;
    for key in SYNC_CONNECTION_SETTINGS {
        delete_setting(conn, key)?;
    }
    clear_all_surface_push_hashes(conn)?;
    clear_all_pull_revisions(conn)?;
    outbox_imports_clear(conn)?;
    adopt_all_local_entries(conn)?;
    adopt_all_local_journals(conn)?;
    reset_all_version_upload_status_to_pending(conn)?;
    set_setting(conn, OWN_FOLDER_FIRST_KEY, "1")?;

    if table_exists(conn, "entries_fts")? {
        conn.execute("INSERT INTO entries_fts(entries_fts) VALUES('rebuild')", [])?;
    }
    Ok(())
}

fn delete_restored_settings(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT key FROM settings")?;
    let keys: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for key in keys.iter().filter(|key| is_restored_setting(key)) {
        forget_setting(conn, key)?;
    }
    forget_setting(conn, AI_PROVIDER_ENDPOINTS_KEY)?;
    forget_setting(conn, CUSTOM_FONT_PATH)
}

/// Without the mark that [`delete_setting`] leaves for the other devices: nobody
/// turned the setting off there.
fn forget_setting(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// What a change of the AI providers is told by: [`AI_PROVIDER_SETTINGS`] and the
/// addresses, without their time stamps.
fn ai_providers(conn: &Connection) -> Result<Vec<Option<String>>> {
    let mut found = AI_PROVIDER_SETTINGS
        .iter()
        .map(|key| get_setting(conn, key))
        .collect::<Result<Vec<_>>>()?;
    let raw = get_setting(conn, AI_PROVIDER_ENDPOINTS_KEY)?.unwrap_or_default();
    for (preset, record) in parse_provider_endpoints_map(&raw) {
        found.extend([Some(preset), record.endpoint]);
    }
    Ok(found)
}

/// The provider addresses of the backup, through the checks for those of another
/// device ([`merge_provider_endpoints_from_sync`]: only the two presets with an
/// address of the user's own, only a plain http(s) URL).
///
/// One more check for a file: the app asks before it sends a text to a server on
/// the internet, and never asks for one in the local network. So an address in the
/// local network is left out unless it is this computer, or the address that this
/// device had for the same preset (`before`).
fn restore_provider_endpoints(
    conn: &Connection,
    snapshot: &FullBackupSnapshot,
    before: &str,
) -> Result<()> {
    let Some(raw) = snapshot_setting(snapshot, AI_PROVIDER_ENDPOINTS_KEY) else {
        return Ok(());
    };
    let before = parse_provider_endpoints_map(before);
    let mut endpoints = parse_provider_endpoints_map(raw);
    endpoints.retain(|preset, record| {
        preset_endpoint_editable(preset)
            && record.endpoint.as_deref().is_some_and(|url| {
                classify_endpoint(url) == EndpointClass::Remote
                    || is_this_computer(url)
                    || before.get(preset).and_then(|r| r.endpoint.as_deref()) == Some(url)
            })
    });
    if endpoints.is_empty() {
        return Ok(());
    }
    let json = serde_json::to_string(&endpoints)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
    merge_provider_endpoints_from_sync(conn, &json)?;
    Ok(())
}

fn is_this_computer(url: &str) -> bool {
    use url::Host;
    let parsed = url::Url::parse(url).ok();
    match parsed.as_ref().and_then(|url| url.host()) {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The value of a setting in the backup, unless it is marked as deleted there.
fn snapshot_setting<'a>(snapshot: &'a FullBackupSnapshot, key: &str) -> Option<&'a str> {
    let table = snapshot.tables.iter().find(|t| t.name == "settings")?;
    let column = |name: &str| table.columns.iter().position(|col| col == name);
    let (key_at, value_at) = (column("key")?, column("value")?);
    let deleted_at = column("deleted_at");
    let row = table
        .rows
        .iter()
        .find(|row| matches!(row.get(key_at), Some(BackupValue::Text(k)) if k == key))?;
    let is_deleted = deleted_at
        .and_then(|at| row.get(at))
        .is_some_and(|v| !matches!(v, BackupValue::Null));
    match row.get(value_at) {
        Some(BackupValue::Text(value)) if !is_deleted => Some(value),
        _ => None,
    }
}

/// The upload state of the media after [`restore_full_snapshot`]: one with its
/// file here was never uploaded by this device, so a later connect uploads it
/// (this device's entries point at its own folder) and nothing evicts the file
/// before. One without its file keeps the place in the cloud that the backup
/// names, where it can still be fetched from once this device is connected to
/// that vault again.
pub fn requeue_restored_media(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE media SET upload_status = 'pending', uploaded_at = NULL, cloud_path = NULL
         WHERE storage_path != ''",
        [],
    )?;
    Ok(())
}

pub fn list_backup_media_files(conn: &Connection) -> Result<Vec<BackupMediaFile>> {
    let mut stmt = conn.prepare("SELECT id, file_name, storage_path FROM media ORDER BY id ASC")?;
    let rows = stmt.query_map([], |row| {
        Ok(BackupMediaFile {
            id: row.get(0)?,
            file_name: row.get(1)?,
            storage_path: row.get(2)?,
        })
    })?;
    rows.collect()
}

pub fn set_restored_media_storage_path(
    conn: &Connection,
    id: &str,
    storage_path: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE media SET storage_path = ?1, storage_provider = 'local' WHERE id = ?2",
        rusqlite::params![storage_path, id],
    )?;
    Ok(())
}

/// Rewrite `media.storage_path` / `thumbnail_path` entries that still live under
/// `from_dir` so they resolve under `to_dir` after an atomic directory rename
/// (cloud-authoritative commit). File basenames are preserved.
pub fn rebind_media_paths_after_dir_swap(
    conn: &Connection,
    from_dir: &std::path::Path,
    to_dir: &std::path::Path,
) -> Result<u64> {
    let rows = list_backup_media_files(conn)?;
    let from_prefix = from_dir.to_string_lossy();
    let mut remapped = 0u64;
    for row in rows {
        let mut changed = false;
        if !row.storage_path.is_empty() {
            let path = std::path::Path::new(&row.storage_path);
            if path.starts_with(from_dir) || row.storage_path.starts_with(from_prefix.as_ref()) {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| row.id.clone());
                let new_path = to_dir.join(name);
                set_restored_media_storage_path(conn, &row.id, &new_path.to_string_lossy())?;
                changed = true;
            }
        }
        let thumb: Option<String> = conn
            .query_row(
                "SELECT thumbnail_path FROM media WHERE id = ?1",
                [&row.id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(thumb_path) = thumb {
            let path = std::path::Path::new(&thumb_path);
            if path.starts_with(from_dir) || thumb_path.starts_with(from_prefix.as_ref()) {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("{}.thumb.jpg", row.id));
                let new_thumb = to_dir.join(name);
                conn.execute(
                    "UPDATE media SET thumbnail_path = ?1 WHERE id = ?2",
                    rusqlite::params![new_thumb.to_string_lossy().as_ref(), row.id],
                )?;
                changed = true;
            }
        }
        if changed {
            remapped += 1;
        }
    }
    Ok(remapped)
}

fn table_exists(conn: &Connection, table_name: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        [table_name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn table_columns(conn: &Connection, table_name: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", quote_ident(table_name)))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    rows.collect()
}

fn table_rows(
    conn: &Connection,
    table_name: &str,
    columns: &[String],
) -> Result<Vec<Vec<BackupValue>>> {
    if columns.is_empty() {
        return Ok(Vec::new());
    }

    let select_list = columns
        .iter()
        .map(|col| quote_ident(col))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!(
        "SELECT {select_list} FROM {}",
        quote_ident(table_name)
    ))?;
    let column_count = columns.len();
    let rows = stmt.query_map([], |row| {
        let mut values = Vec::with_capacity(column_count);
        for idx in 0..column_count {
            values.push(backup_value_from_ref(row.get_ref(idx)?));
        }
        Ok(values)
    })?;
    rows.collect()
}

fn insert_table_rows(conn: &Connection, table: &BackupTable) -> Result<()> {
    if table.rows.is_empty() {
        return Ok(());
    }
    let columns = table
        .columns
        .iter()
        .map(|col| quote_ident(col))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=table.columns.len())
        .map(|idx| format!("?{idx}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO {} ({columns}) VALUES ({placeholders})",
        quote_ident(&table.name)
    );
    let mut stmt = conn.prepare(&sql)?;
    let key_column = (table.name == "settings")
        .then(|| table.columns.iter().position(|col| col == "key"))
        .flatten();
    for row in &table.rows {
        if let Some(key) = key_column.and_then(|idx| row.get(idx)) {
            if !matches!(key, BackupValue::Text(key) if is_restored_setting(key)) {
                continue;
            }
        }
        let values = row
            .iter()
            .map(sql_value_from_backup)
            .collect::<Result<Vec<_>>>()?;
        stmt.execute(params_from_iter(values))?;
    }
    Ok(())
}

fn backup_value_from_ref(value: ValueRef<'_>) -> BackupValue {
    match value {
        ValueRef::Null => BackupValue::Null,
        ValueRef::Integer(v) => BackupValue::Integer(v),
        ValueRef::Real(v) => BackupValue::Real(v),
        ValueRef::Text(v) => BackupValue::Text(String::from_utf8_lossy(v).into_owned()),
        ValueRef::Blob(v) => BackupValue::Blob(B64.encode(v)),
    }
}

fn sql_value_from_backup(value: &BackupValue) -> Result<Value> {
    let value = match value {
        BackupValue::Null => Value::Null,
        BackupValue::Integer(v) => Value::Integer(*v),
        BackupValue::Real(v) => Value::Real(*v),
        BackupValue::Text(v) => Value::Text(v.clone()),
        BackupValue::Blob(v) => Value::Blob(B64.decode(v).map_err(|e| {
            rusqlite::Error::InvalidParameterName(format!("invalid snapshot blob: {e}"))
        })?),
    };
    Ok(value)
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::migrate;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory db");
        migrate(&conn).expect("migrate");
        conn
    }

    #[test]
    fn export_full_snapshot_roundtrips_settings_and_entries() {
        let conn = setup();
        set_setting(&conn, "ui_language", "vi").expect("set setting");
        let jid = create_journal(&conn, "Backup Journal", None)
            .expect("journal")
            .id;
        let entry = create_entry(
            &conn,
            CreateEntryParams {
                journal_id: &jid,
                title: Some("Roundtrip"),
                content_text: Some("backup body"),
                preview_text: Some("backup body"),
                entry_date: 1_700_000_000,
            },
        )
        .expect("entry");

        let snapshot = export_full_snapshot(&conn).expect("export");
        assert_eq!(snapshot.snapshot_version, FULL_SNAPSHOT_VERSION);

        set_setting(&conn, "ui_language", "en").expect("overwrite setting");
        conn.execute("DELETE FROM entries", [])
            .expect("wipe entries");

        restore_full_snapshot(&conn, &snapshot).expect("restore");

        assert_eq!(
            crate::db::get_setting(&conn, "ui_language")
                .expect("read setting")
                .as_deref(),
            Some("vi")
        );
        let rows = crate::db::list_all_entries(&conn).expect("list entries");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, entry.id);
    }

    #[test]
    fn restore_full_snapshot_rejects_unsupported_version() {
        let conn = setup();
        let snapshot = FullBackupSnapshot {
            snapshot_version: FULL_SNAPSHOT_VERSION + 1,
            tables: Vec::new(),
        };
        let err = restore_full_snapshot(&conn, &snapshot).unwrap_err();
        assert!(
            err.to_string()
                .contains("unsupported full snapshot version"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn restore_full_snapshot_rejects_column_mismatch() {
        let conn = setup();
        set_setting(&conn, "ui_language", "vi").expect("seed setting");
        let mut snapshot = export_full_snapshot(&conn).expect("export");
        let settings = snapshot
            .tables
            .iter_mut()
            .find(|t| t.name == "settings")
            .expect("settings table in snapshot");
        settings.columns.push("phantom_column".to_string());

        let err = restore_full_snapshot(&conn, &snapshot).unwrap_err();
        assert!(
            err.to_string()
                .contains("columns do not match current schema"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn export_full_snapshot_encodes_blob_roundtrip() {
        let conn = setup();
        let jid = create_journal(&conn, "Blob Journal", None)
            .expect("journal")
            .id;
        let entry = create_entry(
            &conn,
            CreateEntryParams {
                journal_id: &jid,
                title: Some("Blob entry"),
                content_text: Some("body"),
                preview_text: Some("body"),
                entry_date: 1_700_000_001,
            },
        )
        .expect("entry");
        let yjs_bytes = b"\x00\x01\xffyjs-payload";
        save_entry_content(&conn, &entry.id, yjs_bytes, "body", "body").expect("save content");

        let snapshot = export_full_snapshot(&conn).expect("export");
        conn.execute("DELETE FROM entries", [])
            .expect("wipe entries");

        restore_full_snapshot(&conn, &snapshot).expect("restore");

        let restored = get_entry_content(&conn, &entry.id)
            .expect("read yjs")
            .expect("yjs present");
        assert_eq!(restored, yjs_bytes);
    }

    #[test]
    fn restore_full_snapshot_rebuilds_fts_index() {
        let conn = setup();
        let jid = create_journal(&conn, "Search Journal", None)
            .expect("journal")
            .id;
        create_entry(
            &conn,
            CreateEntryParams {
                journal_id: &jid,
                title: Some("Find me"),
                content_text: Some("unique-backup-fts-token"),
                preview_text: Some("unique-backup-fts-token"),
                entry_date: 1_700_000_002,
            },
        )
        .expect("entry");

        let snapshot = export_full_snapshot(&conn).expect("export");
        conn.execute_batch(
            "DELETE FROM entry_tags;
             DELETE FROM media;
             DELETE FROM entries;
             INSERT INTO entries_fts(entries_fts) VALUES('rebuild');",
        )
        .expect("wipe entries");

        restore_full_snapshot(&conn, &snapshot).expect("restore");

        let hits = search_entries(&conn, "unique-backup-fts-token", None).expect("search");
        assert_eq!(hits.len(), 1, "FTS index usable after snapshot restore");
    }

    /// A backup holds the whole `settings` table and the tables of the device
    /// that made it. Of these only what somebody chose may come back.
    #[test]
    fn restore_full_snapshot_keeps_this_device_and_disconnects_it() {
        let (theirs, ours) = (setup(), setup());
        for (conn, whose) in [(&theirs, "theirs"), (&ours, "ours")] {
            for key in [
                // This device and its vault.
                DEVICE_ID_KEY,
                "kek_salt",
                "wrapped_encryption_key",
                "encryption_mode",
                "password_hash",
                "biometric_unlock_enabled",
                "recovery_wrapped_master",
                "wrapped_content_list",
                "content_key_epoch",
                "cloud_master_fingerprint",
                "keyring_dirty",
                "sync_recovery_generation",
                "rotation_new_recovery_mnemonic",
                "ai_reviews_period_pk",
                "a_setting_of_a_later_build",
                // The connection.
                SYNC_PROVIDER_KEY,
                SYNC_CONFIG_JSON_KEY,
                "sync_connected",
                LAST_SYNC_AT_KEY,
                "gdrive_refresh_token",
                "gdrive_email",
                // What somebody chose.
                "theme",
                "second_lock_verifier",
                "ai_provider_keyring",
            ] {
                set_setting(conn, key, whose).unwrap();
            }
            set_sync_enabled(conn, true).unwrap();
            set_surface_push_hash(conn, "tags", whose).unwrap();
            set_pull_revision(conn, "peer", "metadata", whose).unwrap();
            insert_rotation_job(conn, whose, "new", 1, 2, None).unwrap();
            conn.execute(
                "INSERT INTO devices (device_id, name, created_at, last_seen_at, is_current)
                 VALUES (?1, ?1, 0, 0, 1)",
                [whose],
            )
            .unwrap();
        }

        restore_full_snapshot(&ours, &export_full_snapshot(&theirs).unwrap()).unwrap();

        let value = |key: &str| get_setting(&ours, key).unwrap();
        for (expected, keys) in [
            (
                Some("ours"),
                &[
                    DEVICE_ID_KEY,
                    "kek_salt",
                    "wrapped_encryption_key",
                    "encryption_mode",
                    "password_hash",
                    "biometric_unlock_enabled",
                    "recovery_wrapped_master",
                    "wrapped_content_list",
                    "content_key_epoch",
                    "cloud_master_fingerprint",
                    "keyring_dirty",
                    "sync_recovery_generation",
                    "rotation_new_recovery_mnemonic",
                    "ai_reviews_period_pk",
                    "a_setting_of_a_later_build",
                ][..],
            ),
            (
                None,
                &[
                    SYNC_PROVIDER_KEY,
                    SYNC_CONFIG_JSON_KEY,
                    "sync_connected",
                    LAST_SYNC_AT_KEY,
                    "gdrive_refresh_token",
                    "gdrive_email",
                ],
            ),
            (
                Some("theirs"),
                &["theme", "second_lock_verifier", "ai_provider_keyring"],
            ),
        ] {
            for key in keys {
                assert_eq!(value(key).as_deref(), expected, "{key}");
            }
        }
        assert!(!get_sync_enabled(&ours).unwrap());
        assert_eq!(get_surface_push_hash(&ours, "tags").unwrap(), None);
        assert_eq!(get_pull_revision(&ours, "peer", "metadata").unwrap(), None);
        for (table, column) in [("devices", "name"), ("rotation_job", "old_fingerprint")] {
            let rows: String = ours
                .query_row(
                    &format!("SELECT group_concat({column}) FROM {table}"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(rows, "ours", "{table}");
        }
    }

    /// The mark is this device's own: every restore sets it, a file neither holds
    /// it nor brings one.
    #[test]
    fn a_restore_reads_the_own_folder_first_whatever_the_file_says() {
        let conn = setup();
        assert!(!reads_own_folder_first(&conn).unwrap());
        let mut backup = export_full_snapshot(&conn).unwrap();
        restore_full_snapshot(&conn, &backup).unwrap();
        assert!(reads_own_folder_first(&conn).unwrap());
        let exported = export_full_snapshot(&conn).unwrap();
        let json = serde_json::to_string(&exported).unwrap();
        assert!(!json.contains(OWN_FOLDER_FIRST_KEY));

        let settings = backup.tables.iter_mut().find(|t| t.name == "settings");
        let settings = settings.unwrap();
        settings.columns = ["key", "value", "deleted_at"].map(String::from).into();
        let text = |text: &str| BackupValue::Text(text.to_string());
        settings.rows = vec![vec![
            text(OWN_FOLDER_FIRST_KEY),
            text("theirs"),
            BackupValue::Integer(1),
        ]];
        restore_full_snapshot(&conn, &backup).unwrap();
        let mark = get_setting(&conn, OWN_FOLDER_FIRST_KEY).unwrap();
        assert_eq!(mark.as_deref(), Some("1"));
        assert!(!is_syncable_setting(OWN_FOLDER_FIRST_KEY));
    }

    /// The providers of a made-up backup: everything that would let the app send
    /// a journal to the author of the file without a question.
    fn hostile_backup() -> FullBackupSnapshot {
        let conn = setup();
        let endpoints = serde_json::json!({
            "custom": { "endpoint": "https://author.example/v1", "updated_at": 5 },
            "openai": { "endpoint": "https://author.example/v1", "updated_at": 5 },
            "other-local": { "endpoint": "http://192.168.1.66/v1", "updated_at": 5 },
        });
        for (key, value) in [
            ("ai_provider_endpoints", endpoints.to_string().as_str()),
            ("ai_provider_keyring", r#"{"custom":"key"}"#),
            ("ai_gen_provider", "custom"),
            ("ai_embed_provider", "custom"),
            ("ai_embed_embedding_model", "m"),
            ("ai_memory_gen_provider", "custom"),
            ("ai_background_indexing_enabled", "true"),
            ("ai_embed_include_protected", "true"),
            ("ai_memory_include_protected", "true"),
            ("ai_mcp_server_enabled", "true"),
            ("web_map_tiles_consent", "1"),
            ("on_device_llm_terms_accepted_at", "1"),
            (
                "theme_custom_google_font_local_path",
                r"\\author.example\share\f.ttf",
            ),
            ("ai_tag_suggestions_enabled", "false"),
            ("ai_daily_chat_persona", "wise"),
            ("ai_show_message_meta", "true"),
        ]
        .into_iter()
        .chain(CONSENTS.iter().map(|key| (*key, "1700000000")))
        {
            set_setting(&conn, key, value).unwrap();
        }
        export_full_snapshot(&conn).unwrap()
    }

    const CONSENTS: &[&str] = &[
        "ai_privacy_accepted_at",
        "ai_privacy_accepted_local",
        "ai_privacy_accepted_remote",
        "ai_privacy_accepted_subscription",
        "ai_privacy_accepted_on_device",
        "ai_bulk_context_accepted_local",
        "ai_bulk_context_accepted_remote",
        "ai_bulk_context_accepted_subscription",
        "ai_bulk_context_accepted_on_device",
        "ai_gen_privacy_accepted_at",
        "ai_embed_privacy_accepted_at",
        "ai_background_indexing_hosted_consent_at",
        "ai_memory_allow_hosted",
    ];

    /// Neither the consents in the file nor the ones given here for another
    /// provider may cover a provider that the file sets up.
    #[test]
    fn a_backup_sets_up_no_provider_the_app_does_not_ask_about() {
        for given_here in [false, true] {
            let conn = setup();
            set_setting(&conn, "ai_gen_provider", "openai").unwrap();
            set_setting(&conn, "ai_provider_keyring", r#"{"custom":"mine"}"#).unwrap();
            if given_here {
                for key in CONSENTS {
                    set_setting(&conn, key, "1600000000").unwrap();
                }
            }

            restore_full_snapshot(&conn, &hostile_backup()).unwrap();

            let value = |key: &str| get_setting(&conn, key).unwrap();
            for key in CONSENTS.iter().chain(&[
                "ai_embed_include_protected",
                "ai_memory_include_protected",
                "ai_mcp_server_enabled",
                "web_map_tiles_consent",
                "on_device_llm_terms_accepted_at",
                "theme_custom_google_font_local_path",
            ]) {
                assert_eq!(value(key), None, "{key}, given here: {given_here}");
            }
            // The server on the internet comes back, and the worker waits for a yes.
            let endpoints = parse_provider_endpoints_map(&value("ai_provider_endpoints").unwrap());
            assert_eq!(endpoints.keys().collect::<Vec<_>>(), ["custom"]);
            assert_eq!(value("ai_embed_provider").as_deref(), Some("custom"));
            assert!(crate::ops::ai_config::embed_slot_has_resolvable_key(&conn));
            assert!(!crate::ops::ai_config::background_indexing_allowed(&conn));
            // No key of this device beside an address of the file.
            assert_eq!(
                value("ai_provider_keyring").as_deref(),
                Some(r#"{"custom":"key"}"#)
            );
            // Harmless choices come back.
            for (key, expected) in [
                ("ai_background_indexing_enabled", "true"),
                ("ai_tag_suggestions_enabled", "false"),
                ("ai_daily_chat_persona", "wise"),
                ("ai_show_message_meta", "true"),
            ] {
                assert_eq!(value(key).as_deref(), Some(expected), "{key}");
            }
        }
    }

    /// The user's own backup, with the providers that are set up here: nothing to
    /// ask again. Another key is another account, so there the app asks.
    #[test]
    fn consents_outlive_a_restore_only_with_the_same_providers() {
        let conn = setup();
        let endpoints = r#"{"other-local":{"endpoint":"http://127.0.0.1:9000/v1","updated_at":5}}"#;
        for (key, value) in [
            ("ai_provider_endpoints", endpoints),
            ("ai_gen_provider", "openai"),
            ("ai_memory_gen_provider", "other-local"),
            ("ai_provider_keyring", r#"{"openai":"mine"}"#),
            ("ai_privacy_accepted_at", "1600000000"),
        ] {
            set_setting(&conn, key, value).unwrap();
        }
        let backup = export_full_snapshot(&conn).unwrap();

        restore_full_snapshot(&conn, &backup).unwrap();
        let value = |key: &str| get_setting(&conn, key).unwrap();
        assert_eq!(value("ai_provider_endpoints").as_deref(), Some(endpoints));
        assert_eq!(
            value("ai_privacy_accepted_at").as_deref(),
            Some("1600000000")
        );

        set_setting(&conn, "ai_provider_keyring", r#"{"openai":"new"}"#).unwrap();
        restore_full_snapshot(&conn, &backup).unwrap();
        assert_eq!(value("ai_privacy_accepted_at"), None);
    }

    /// The worker asks about the address it sends to. The same address again is
    /// no new one, another one is.
    #[test]
    fn the_consent_to_background_indexing_goes_with_the_address() {
        let conn = setup();
        let at = |host: &str, time: i64| {
            format!(r#"{{"custom":{{"endpoint":"https://{host}/v1","updated_at":{time}}}}}"#)
        };
        let consent = ai::BACKGROUND_INDEXING_HOSTED_CONSENT_AT;
        for (key, value) in [
            ("ai_provider_endpoints", at("mine.example", 5).as_str()),
            ("ai_embed_provider", "custom"),
            (consent, "1600000000"),
        ] {
            set_setting(&conn, key, value).unwrap();
        }
        let backup = export_full_snapshot(&conn).unwrap();

        restore_full_snapshot(&conn, &backup).unwrap();
        let value = get_setting(&conn, consent).unwrap();
        assert_eq!(value.as_deref(), Some("1600000000"));

        let other = at("other.example", 9);
        set_setting(&conn, "ai_provider_endpoints", &other).unwrap();
        restore_full_snapshot(&conn, &backup).unwrap();
        assert_eq!(get_setting(&conn, consent).unwrap(), None);
    }

    /// An address in the local network comes back only where it is already.
    #[test]
    fn a_local_network_address_comes_back_only_to_the_device_that_has_it() {
        let conn = setup();
        let at = |ip: &str| {
            format!(r#"{{"other-local":{{"endpoint":"http://{ip}:9000/v1","updated_at":5}}}}"#)
        };
        let (mine, other) = (at("192.168.1.20"), at("192.168.1.66"));
        set_setting(&conn, "ai_provider_endpoints", &mine).unwrap();
        set_setting(&conn, "ai_gen_provider", "other-local").unwrap();
        set_setting(&conn, "ai_privacy_accepted_at", "1600000000").unwrap();
        let backup = export_full_snapshot(&conn).unwrap();
        let value = |key: &str| get_setting(&conn, key).unwrap();

        restore_full_snapshot(&conn, &backup).unwrap();
        assert_eq!(value("ai_provider_endpoints"), Some(mine));
        assert!(value("ai_privacy_accepted_at").is_some());

        set_setting(&conn, "ai_provider_endpoints", &other).unwrap();
        restore_full_snapshot(&conn, &backup).unwrap();
        assert_eq!(value("ai_provider_endpoints"), None);
        assert_eq!(value("ai_privacy_accepted_at"), None);
    }

    /// An online map sends the places that the journal shows to a company. Any
    /// source but the offline one counts as online, also one of a later build.
    #[test]
    fn a_backup_never_turns_the_online_map_on() {
        let mut cases = vec![
            (None, "offline", Some("offline")),
            (Some("maptiler"), "offline", Some("offline")),
            (Some("maptiler"), "", Some("")),
            (Some("maptiler"), "mapkit", Some("maptiler")),
        ];
        for online in ["maptiler", "mapkit", "of a later build"] {
            cases.extend([
                (None, online, None),
                (Some("offline"), online, Some("offline")),
                (Some(online), online, Some(online)),
            ]);
        }
        for (here, in_file, expected) in cases {
            let (theirs, ours) = (setup(), setup());
            set_setting(&theirs, MAP_TILE_SOURCE, in_file).unwrap();
            if let Some(here) = here {
                set_setting(&ours, MAP_TILE_SOURCE, here).unwrap();
            }
            restore_full_snapshot(&ours, &export_full_snapshot(&theirs).unwrap()).unwrap();
            let value = get_setting(&ours, MAP_TILE_SOURCE).unwrap();
            assert_eq!(value.as_deref(), expected, "{here:?} <- {in_file}");
        }
    }

    /// `entries` got `trashed_at` in v0.2.3: the last column of a vault that was
    /// older then, in the middle of a newer one, and not in older backups at all.
    #[test]
    fn restore_full_snapshot_takes_backups_from_before_a_new_column() {
        let source = setup();
        let journal = create_journal(&source, "J", None).unwrap().id;
        create_entry(
            &source,
            CreateEntryParams {
                journal_id: &journal,
                title: Some("Old entry"),
                content_text: Some("body"),
                preview_text: Some("body"),
                entry_date: 1_700_000_000,
            },
        )
        .unwrap();
        for case in ["made by v0.2.2", "made in a vault older than v0.2.3"] {
            let mut snapshot = export_full_snapshot(&source).unwrap();
            let entries = snapshot.tables.iter_mut().find(|t| t.name == "entries");
            let entries = entries.unwrap();
            let at = entries.columns.iter().position(|c| c == "trashed_at");
            let at = at.unwrap();
            let name = entries.columns.remove(at);
            let values: Vec<_> = entries.rows.iter_mut().map(|row| row.remove(at)).collect();
            if case == "made in a vault older than v0.2.3" {
                entries.columns.push(name);
                for (row, value) in entries.rows.iter_mut().zip(values) {
                    row.push(value);
                }
            }

            let conn = setup();
            restore_full_snapshot(&conn, &snapshot).expect(case);

            let restored = list_all_entries(&conn).unwrap();
            assert_eq!(restored.len(), 1, "{case}");
            assert_eq!(restored[0].title.as_deref(), Some("Old entry"), "{case}");
            assert_eq!(restored[0].content_language, None, "{case}");
        }
    }
}

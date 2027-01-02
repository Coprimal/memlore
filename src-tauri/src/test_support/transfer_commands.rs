//! Characterisation tests of the desktop export and import commands: whole
//! commands on an in-memory vault. They pin what the commands did before their
//! bodies moved into `memlore-engine` (mobile plan M7, Phase 1). The exports go
//! through the `_to` functions, which take the file the command picks itself.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use memlore_engine::import_markdown::append_markdown_to_doc;
use memlore_engine::yjs_doc::{extract_entry_text, extract_structure_dump};
use rusqlite::Connection;
use serde_json::{json, Value};
use tauri::test::MockRuntime;
use tauri::{Listener, Manager};
use yrs::{Doc, ReadTxn, StateVector, Transact, Xml, XmlElementPrelim, XmlFragment};
use zeroize::Zeroizing;

use super::mock_app::{guard_app_data_dir, mock_app, AppDataDirGuard};
use crate::ai::provider_registry::ProviderRegistry;
use crate::ai::providers::testing::MockAIProvider;
use crate::commands::export::{
    export_data, export_data_to, write_markdown_zip, write_markdown_zip_to, ExportFolder,
    ExportScope, ExportSummary,
};
use crate::commands::import::{
    import_data, preview_apple_journal_import, AppleJournalImportOptions, ImportFormat, ImportMode,
    ImportSummary,
};
use crate::commands::recovery_sheet::render_recovery_sheet;
use crate::commands::sync::DesktopCredentialStore;
use crate::db::{self, AppleImportedMediaParams, SyncEntryRow};
use crate::ops::export::{
    export_selection_after_catchup_guard, ExportFormat, ExportJob, ExportSelection,
};
use crate::ops::recovery_sheet::decode_recovery_qr_file;
use crate::ops::transfer::TransferControl;
use crate::{AppState, EncryptionKeyState};

/// Held around an export command: a second one at the same time is refused.
static ONE_EXPORT: Mutex<()> = Mutex::new(());

fn wait_to_export() -> MutexGuard<'static, ()> {
    ONE_EXPORT.lock().unwrap_or_else(PoisonError::into_inner)
}

const JOURNAL_COLOUR: &str = "a0000000-0000-4000-8000-000000000001";
const JOURNAL_PLAIN: &str = "a0000000-0000-4000-8000-000000000002";

/// Id, name, colour and place in the list.
const GOLDEN_JOURNALS: [(&str, &str, Option<&str>, i64); 2] = [
    (JOURNAL_COLOUR, "Walks", Some("#4F46E5"), 0),
    (JOURNAL_PLAIN, "Notes", None, 1),
];

const TAG_COLOUR: &str = "b0000000-0000-4000-8000-000000000001";
const TAG_PLAIN: &str = "b0000000-0000-4000-8000-000000000002";

/// Headings, marks, a list, a task list and an inline photo; mood good, a
/// place, weather, both tags, a favourite.
const ENTRY_RICH: &str = "e0000000-0000-4000-8000-000000000001";
/// An attached file and an inline video; mood neutral.
const ENTRY_FILES: &str = "e0000000-0000-4000-8000-000000000002";
/// Locked; mood bad.
const ENTRY_LOCKED: &str = "e0000000-0000-4000-8000-000000000003";
const ENTRY_TRASHED: &str = "e0000000-0000-4000-8000-000000000004";
const ENTRY_INVISIBLE: &str = "e0000000-0000-4000-8000-000000000005";
/// A photo and no text.
const ENTRY_PHOTO_ONLY: &str = "e0000000-0000-4000-8000-000000000006";
/// A Vietnamese title with an emoji.
const ENTRY_VIETNAMESE: &str = "e0000000-0000-4000-8000-000000000007";

/// What an export contains: locked in, trashed and invisible out.
const EXPORTED_ENTRIES: [&str; 5] = [
    ENTRY_RICH,
    ENTRY_FILES,
    ENTRY_LOCKED,
    ENTRY_PHOTO_ONLY,
    ENTRY_VIETNAMESE,
];

const MEDIA_PHOTO: &str = "c0000000-0000-4000-8000-000000000001";
const MEDIA_FILE: &str = "c0000000-0000-4000-8000-000000000002";
const MEDIA_VIDEO: &str = "c0000000-0000-4000-8000-000000000003";
const MEDIA_LONE_PHOTO: &str = "c0000000-0000-4000-8000-000000000004";

/// The date of the first entry; every other one is some days later.
const FIRST_DAY: i64 = 1_700_000_000;
const DAY: i64 = 86_400;

/// PNGs of one pixel each.
const PHOTO: &str = "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de\
    0000000f494441547801010400fbff00c850280324014122bbe7610000000049454e44ae426082";
const LONE_PHOTO: &str = "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de\
    0000000f494441547801010400fbff002850c801e401413269d8620000000049454e44ae426082";
/// The boxes of an MP4 file, without a playable track.
const VIDEO: &[u8] =
    b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2\0\0\0\x10mdat\x01\x02\x03\x04\x05\x06\x07\x08";
const ATTACHED_FILE: &[u8] = b"One line in an attached file.\n";

const LOCKED_TEXT: &str = "Behind the second lock.";
const VIETNAMESE_TEXT: &str = "Trời đẹp, gió nhẹ.";

/// Files an older build wrote (see the README beside them). Never made again.
const GOLDEN_ARCHIVE: &str = "golden-v2.memlore.zip";
const GOLDEN_SHEET: &str = "recovery-sheet-v1.pdf";

const EXPORT_PROGRESS: &str = "export:progress";
const IMPORT_PROGRESS: &str = "import:progress";
const DONE: &str = r#"{"percent":100,"phase":"done"}"#;

/// An unlocked in-memory vault on a mock app with its own data folder.
struct Vault {
    // Before the data dir guard: the app closes before its folder goes.
    app: tauri::App<MockRuntime>,
    data_dir: AppDataDirGuard,
}

impl Vault {
    /// A vault as the migration leaves it.
    fn empty() -> Self {
        let app = mock_app();
        // The import writes into this folder and the guard deletes it: never
        // let it be the real `app.memlore` or `app.memlore.dev` one.
        let resolved = app.path().app_data_dir().unwrap();
        assert!(
            resolved
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("app.memlore.mock-app-")),
            "not a mock app data dir: {resolved:?}"
        );
        let data_dir = guard_app_data_dir(&app);
        app.state::<EncryptionKeyState>()
            .set_key(Zeroizing::new([7u8; 32]))
            .unwrap();
        Self { app, data_dir }
    }

    /// The golden vault. What an export writes of it is the same at every
    /// run, except the snapshot and the manifest's date and version.
    fn golden() -> Self {
        let vault = Self::empty();
        let media_dir = vault.data_dir.0.join("media");
        std::fs::create_dir_all(&media_dir).unwrap();
        fill_golden_vault(&vault.app.state::<AppState>().lock().unwrap(), &media_dir);
        vault
    }

    fn entries(&self) -> Vec<db::Entry> {
        db::list_all_entries(&self.app.state::<AppState>().lock().unwrap()).unwrap()
    }

    /// What the vault holds of `ids`: rows, tags, documents and attachments.
    /// Left out is what an import does not bring back as it was: the lock, the
    /// cover (it picks one), the ids of tags, and whether a file is shown in
    /// the text or attached.
    fn contents(&self, ids: &[&str]) -> BTreeMap<String, Value> {
        let state = self.app.state::<AppState>();
        let conn = state.lock().unwrap();
        ids.iter()
            .map(|id| {
                let row = db::get_entry(&conn, id).unwrap().expect(id);
                let mut row = serde_json::to_value(row).unwrap();
                for left_out in ["is_locked", "cover_media_id"] {
                    row.as_object_mut().unwrap().remove(left_out).unwrap();
                }
                let tags = db::get_tags_for_entry(&conn, id).unwrap();
                let yjs = db::get_entry_content(&conn, id).unwrap().unwrap();
                let mut media = db::get_media_for_entry(&conn, id).unwrap();
                media.sort_by(|a, b| a.id.cmp(&b.id));
                let content = json!({
                    "row": row,
                    "tags": tags.iter().map(|t| (&t.name, &t.color)).collect::<Vec<_>>(),
                    "structure": extract_structure_dump(&yjs).unwrap(),
                    "media": media
                        .iter()
                        .map(|m| {
                            // An import must store its files in the app's
                            // media folder, never in a folder the OS empties.
                            assert!(
                                Path::new(&m.storage_path).starts_with(self.data_dir.0.join("media")),
                                "{} is not in the media folder",
                                m.storage_path
                            );
                            let bytes = std::fs::read(&m.storage_path).unwrap();
                            json!([
                                m.id,
                                m.file_name,
                                m.file_type,
                                m.file_size,
                                m.upload_status,
                                hex::encode(bytes)
                            ])
                        })
                        .collect::<Vec<_>>(),
                });
                (id.to_string(), content)
            })
            .collect()
    }

    /// The two journals of the golden vault, and every tag without its id.
    fn journals_and_tags(&self) -> Value {
        let state = self.app.state::<AppState>();
        let conn = state.lock().unwrap();
        let journals = [JOURNAL_COLOUR, JOURNAL_PLAIN]
            .map(|id| db::get_journal(&conn, id).unwrap().expect(id));
        let tags = db::list_tags(&conn, None).unwrap();
        json!([
            journals,
            tags.iter().map(|t| (&t.name, &t.color)).collect::<Vec<_>>()
        ])
    }

    /// The ids of the entries that wait for a push.
    fn pending_entries(&self) -> BTreeSet<String> {
        let state = self.app.state::<AppState>();
        let conn = state.lock().unwrap();
        let ids = db::list_pending_entry_ids(&conn).unwrap();
        ids.into_iter().collect()
    }

    /// Fails unless the live entries are the exported ones of the golden vault.
    fn assert_holds_the_exported_entries(&self) {
        let golden = Vault::golden();
        let ids: BTreeSet<String> = self.entries().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, id_set(&EXPORTED_ENTRIES));
        assert_eq!(
            self.contents(&EXPORTED_ENTRIES),
            golden.contents(&EXPORTED_ENTRIES)
        );
        assert_eq!(self.journals_and_tags(), golden.journals_and_tags());
    }

    fn export(&self, dest: &Path, scope: ExportScope) -> Result<ExportSummary, String> {
        let _one = wait_to_export();
        export_data_to(
            self.app.handle(),
            &self.app.state(),
            &self.app.state(),
            &self.app.state(),
            path_text(dest),
            ExportFormat::default(),
            scope,
        )
    }

    /// Imports an archive in merge mode.
    async fn merge(&self, src: &Path) -> Result<ImportSummary, String> {
        import_data(
            self.app.handle().clone(),
            path_text(src),
            ImportFormat::MemloreZip,
            ImportMode::MergeNewer,
            None,
            None,
        )
        .await
    }

    /// The payloads of `event` from now on.
    fn listen(&self, event: &str) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        self.app.listen(event, move |event| {
            let _ = tx.send(event.payload().to_string());
        });
        rx
    }
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn id_set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

fn transfer_fixture(name: &str) -> PathBuf {
    let folder = ["crates", "memlore-engine", "tests", "fixtures", "transfer"];
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.extend(folder);
    path.join(name)
}

fn fill_golden_vault(conn: &Connection, media_dir: &Path) {
    // The migration's own journal has a random id: replace it.
    let placeholder = db::list_journals(conn, None).unwrap()[0].id.clone();
    for (id, name, color, sort_order) in GOLDEN_JOURNALS {
        db::upsert_journal(conn, id, name, color, FIRST_DAY, FIRST_DAY, sort_order).unwrap();
    }
    db::delete_journal(conn, &placeholder).unwrap();
    db::create_tag_with_id(conn, TAG_COLOUR, "outdoors", Some("#22C55E")).unwrap();
    db::create_tag_with_id(conn, TAG_PLAIN, "weekend", None).unwrap();

    let rich = Body::new(
        1,
        "# Morning walk\n\n\
         Some **bold**, *slanted*, ~~struck~~ and `code` words.\n\n\
         ## Seen\n\n\
         - A heron\n\
         - Two ducks\n\n\
         ## To do\n\n\
         - [x] Dry the boots\n\
         - [ ] Print the map\n",
        &[("image", MEDIA_PHOTO)],
        "The last paragraph follows the photo.",
    );
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("Along the river"),
            emotion: Some("good"),
            is_favorite: true,
            latitude: Some(10.5),
            longitude: Some(106.25),
            location_label: Some("River park"),
            location_address: Some("1 Sample Street"),
            weather_summary: Some("sunny"),
            weather_icon: Some("01d"),
            ..entry_row(ENTRY_RICH, JOURNAL_COLOUR, 0, &rich)
        },
    )
    .unwrap();
    db::add_tag_to_entry(conn, ENTRY_RICH, TAG_COLOUR).unwrap();
    db::add_tag_to_entry(conn, ENTRY_RICH, TAG_PLAIN).unwrap();
    let photo = hex::decode(PHOTO).unwrap();
    add_media(
        conn,
        media_dir,
        ENTRY_RICH,
        MEDIA_PHOTO,
        "photo.png",
        &photo,
    );

    let files = Body::new(2, "Two attachments.", &[("video", MEDIA_VIDEO)], "");
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("With files"),
            emotion: Some("neutral"),
            ..entry_row(ENTRY_FILES, JOURNAL_PLAIN, 1, &files)
        },
    )
    .unwrap();
    db::add_tag_to_entry(conn, ENTRY_FILES, TAG_PLAIN).unwrap();
    add_media(
        conn,
        media_dir,
        ENTRY_FILES,
        MEDIA_FILE,
        "list.txt",
        ATTACHED_FILE,
    );
    add_media(conn, media_dir, ENTRY_FILES, MEDIA_VIDEO, "clip.mp4", VIDEO);

    let locked = Body::new(3, LOCKED_TEXT, &[], "");
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("Locked"),
            emotion: Some("bad"),
            is_locked: true,
            ..entry_row(ENTRY_LOCKED, JOURNAL_PLAIN, 2, &locked)
        },
    )
    .unwrap();

    let trashed = Body::new(4, "In the trash.", &[], "");
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("Trashed"),
            trashed_at: Some(FIRST_DAY + 10 * DAY),
            ..entry_row(ENTRY_TRASHED, JOURNAL_PLAIN, 3, &trashed)
        },
    )
    .unwrap();

    // No vault: its row would hold a password verifier.
    let invisible = Body::new(5, "Not shown anywhere.", &[], "");
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("Invisible"),
            is_invisible: true,
            ..entry_row(ENTRY_INVISIBLE, JOURNAL_PLAIN, 4, &invisible)
        },
    )
    .unwrap();

    let photo_only = Body::new(6, "", &[("image", MEDIA_LONE_PHOTO)], "");
    db::upsert_entry_from_sync(
        conn,
        entry_row(ENTRY_PHOTO_ONLY, JOURNAL_COLOUR, 5, &photo_only),
    )
    .unwrap();
    let lone_photo = hex::decode(LONE_PHOTO).unwrap();
    add_media(
        conn,
        media_dir,
        ENTRY_PHOTO_ONLY,
        MEDIA_LONE_PHOTO,
        "lone.png",
        &lone_photo,
    );

    let vietnamese = Body::new(7, VIETNAMESE_TEXT, &[], "");
    db::upsert_entry_from_sync(
        conn,
        SyncEntryRow {
            title: Some("Một ngày ở Đà Lạt 🌸"),
            ..entry_row(ENTRY_VIETNAMESE, JOURNAL_COLOUR, 6, &vietnamese)
        },
    )
    .unwrap();
}

/// An entry's document and the text the editor saves beside it.
struct Body {
    yjs: Vec<u8>,
    text: String,
    preview: String,
}

impl Body {
    /// `before` and `after` are Markdown around the media nodes. The client id
    /// is fixed and the attributes go in one by one, so that the bytes are the
    /// same at every run.
    fn new(client_id: u64, before: &str, media: &[(&str, &str)], after: &str) -> Self {
        let doc = Doc::with_client_id(client_id);
        append_markdown_to_doc(&doc, before, |_| None);
        let fragment = doc.get_or_insert_xml_fragment("default");
        for (tag, media_id) in media {
            let mut txn = doc.transact_mut();
            let node = fragment.push_back(&mut txn, XmlElementPrelim::new(*tag, []));
            node.insert_attribute(&mut txn, "data-media-id", *media_id);
            node.insert_attribute(&mut txn, "src", "");
        }
        append_markdown_to_doc(&doc, after, |_| None);
        let yjs = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let (text, preview) = extract_entry_text(&yjs).unwrap();
        Self { yjs, text, preview }
    }
}

/// A live entry written on day `day`, one minute after its own date and
/// changed an hour later.
fn entry_row<'a>(id: &'a str, journal_id: &'a str, day: i64, body: &'a Body) -> SyncEntryRow<'a> {
    let entry_date = FIRST_DAY + day * DAY;
    SyncEntryRow {
        id,
        journal_id,
        title: None,
        preview_text: Some(&body.preview),
        content_text: Some(&body.text),
        entry_date,
        created_at: entry_date + 60,
        updated_at: entry_date + 3_600,
        latitude: None,
        longitude: None,
        location_label: None,
        location_address: None,
        weather_summary: None,
        weather_icon: None,
        emotion: None,
        is_favorite: false,
        is_deleted: false,
        is_locked: false,
        is_invisible: false,
        vault_id: None,
        yjs_doc: Some(&body.yjs),
        cover_media_id: None,
        entry_date_user_edited: false,
        content_language: None,
        trashed_at: None,
    }
}

/// The kind of an attachment follows from its name: a text file is attached,
/// anything else is shown in the text. The row goes in without a change to the
/// entry's own dates.
fn add_media(
    conn: &Connection,
    media_dir: &Path,
    entry_id: &str,
    id: &str,
    file_name: &str,
    bytes: &[u8],
) {
    let extension = file_name.rsplit_once('.').unwrap().1;
    let (file_type, insertion_mode, sort_order) = match extension {
        "png" => ("image/png", "inline", 0),
        "txt" => ("text/plain", "attached", 0),
        "mp4" => ("video/mp4", "inline", 1),
        other => panic!("no fixture for .{other}"),
    };
    let path = media_dir.join(format!("{id}.{extension}"));
    std::fs::write(&path, bytes).unwrap();
    db::insert_apple_imported_media(
        conn,
        AppleImportedMediaParams {
            id,
            entry_id,
            file_name,
            file_type,
            storage_path: path.to_str().unwrap(),
            thumbnail_path: None,
            file_size: Some(bytes.len() as i64),
            sort_order,
            insertion_mode,
            width: None,
            height: None,
            duration_seconds: None,
            exif_date: None,
            exif_latitude: None,
            exif_longitude: None,
        },
    )
    .unwrap();
}

/// The name of an attachment in an archive.
fn member_name(id: &str, file_name: &str) -> String {
    format!("media/{id}.{}", file_name.rsplit_once('.').unwrap().1)
}

/// The members of an archive by name, each read to its end.
fn members(zip_path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(zip_path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut member = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            member.read_to_end(&mut bytes).unwrap();
            (member.name().to_string(), bytes)
        })
        .collect()
}

fn member_names(zip_path: &Path) -> BTreeSet<String> {
    members(zip_path).into_keys().collect()
}

/// A member without what differs from one export to the next: the snapshot,
/// and the date and app version of the manifest.
fn comparable_member(name: &str, bytes: &[u8]) -> Value {
    match name {
        "full_snapshot.json" => Value::Null,
        "manifest.json" => {
            let mut manifest: Value = serde_json::from_slice(bytes).unwrap();
            for left_out in ["exported_at", "app_version"] {
                manifest.as_object_mut().unwrap().remove(left_out).unwrap();
            }
            manifest
        }
        "entries.jsonl" => std::str::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect(),
        _ if name.ends_with(".json") => serde_json::from_slice(bytes).unwrap(),
        _ => json!(hex::encode(bytes)),
    }
}

/// Merges `archive` into an empty vault and compares the result with the
/// golden vault.
async fn assert_fills_an_empty_vault(archive: &Path) {
    let vault = Vault::empty();

    let summary = vault.merge(archive).await.unwrap();

    assert_eq!(summary.imported, EXPORTED_ENTRIES.len() as u64);
    assert_eq!(summary.skipped_duplicates, 0);
    assert_eq!(summary.errors, Vec::<String>::new());
    vault.assert_holds_the_exported_entries();
    assert_eq!(vault.pending_entries(), id_set(&EXPORTED_ENTRIES));
    let state = vault.app.state::<AppState>();
    let journals = db::list_pending_journal_ids(&state.lock().unwrap()).unwrap();
    for id in [JOURNAL_COLOUR, JOURNAL_PLAIN] {
        assert!(journals.iter().any(|j| j == id), "journal {id} not queued");
    }
}

/// The recovery phrase of the fixture: a public BIP39 test vector.
fn test_vector_phrase() -> String {
    format!("{}art", "abandon ".repeat(23))
}

/// What a recovery sheet shows. Its resource names, date and ids are new in
/// every file and left out.
struct Sheet {
    page_box: Vec<f32>,
    lines: Vec<String>,
    /// Width, height, bits, colour space and filter of the QR image.
    image: Vec<lopdf::Object>,
    /// The matrix that places the image on the page.
    placement: Vec<f32>,
}

impl Sheet {
    /// Fails unless there is one page with one image.
    fn read(pdf: &[u8]) -> Self {
        let doc = lopdf::Document::load_mem(pdf).unwrap();
        let pages: Vec<_> = doc.get_pages().into_values().collect();
        assert_eq!(pages.len(), 1);
        let page = doc.get_dictionary(pages[0]).unwrap();
        let page_box = page.get(b"MediaBox").unwrap().as_array().unwrap();

        let images: Vec<_> = doc
            .objects
            .values()
            .filter_map(|object| object.as_stream().ok())
            .filter(|stream| {
                let subtype = stream.dict.get(b"Subtype").and_then(|o| o.as_name());
                subtype.is_ok_and(|name| name == b"Image")
            })
            .collect();
        assert_eq!(images.len(), 1);
        let image_keys = [
            "Width",
            "Height",
            "BitsPerComponent",
            "ColorSpace",
            "Filter",
        ];

        let operations = doc
            .get_and_decode_page_content(pages[0])
            .unwrap()
            .operations;
        let lines = operations
            .iter()
            .filter(|op| matches!(op.operator.as_str(), "Tj" | "TJ" | "'" | "\""))
            .map(|op| op.operands.iter().map(shown_text).collect())
            .collect();
        let drawn: Vec<_> = (0..operations.len())
            .filter(|&i| operations[i].operator == "Do")
            .collect();
        assert_eq!(drawn.len(), 1);
        let matrix = &operations[drawn[0] - 1];
        assert_eq!(matrix.operator, "cm");

        Self {
            page_box: numbers(page_box),
            lines,
            image: image_keys
                .map(|key| images[0].dict.get(key.as_bytes()).unwrap().clone())
                .to_vec(),
            placement: numbers(&matrix.operands),
        }
    }
}

/// The strings of a text operand; the numbers between them are kerning.
fn shown_text(operand: &lopdf::Object) -> String {
    match operand {
        lopdf::Object::Array(parts) => parts.iter().map(shown_text).collect(),
        lopdf::Object::String(bytes, _) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

fn numbers(objects: &[lopdf::Object]) -> Vec<f32> {
    objects.iter().map(|o| o.as_float().unwrap()).collect()
}

fn assert_close(actual: &[f32], expected: &[f32]) {
    assert!(
        actual.len() == expected.len()
            && actual
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 0.01),
        "{actual:?} is not {expected:?}"
    );
}

/// Fails when `text` names this computer's home folder or, as a whole word,
/// its user. For the generators only.
fn assert_names_no_user(what: &str, text: &str) {
    let home = std::env::var("HOME").unwrap();
    let user = Path::new(&home).file_name().unwrap().to_str().unwrap();
    assert!(!text.contains(&home), "{what} holds the home folder");
    assert!(
        !text
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case(user)),
        "{what} holds the user name"
    );
}

/// Writes a fixture that is not there yet.
fn keep_fixture(name: &str, bytes: &[u8]) {
    let path = transfer_fixture(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::File::create_new(&path)
        .unwrap_or_else(|e| panic!("never regenerate {name}: {e}"))
        .write_all(bytes)
        .unwrap();
}

#[test]
#[ignore = "wrote golden-v2.memlore.zip once; never regenerate it"]
fn generate_golden_archive() {
    // A media row holds an absolute path and the snapshot copies it, so the
    // files are in a folder that names nobody. `create_dir` fails when it is
    // there already: the guard may only delete a folder made here.
    let root = PathBuf::from("/tmp/memlore-golden-vault");
    std::fs::create_dir(&root).unwrap();
    let root = AppDataDirGuard(root);
    let media_dir = root.0.join("media");
    std::fs::create_dir(&media_dir).unwrap();
    let vault = Vault::empty();
    fill_golden_vault(&vault.app.state::<AppState>().lock().unwrap(), &media_dir);
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join(GOLDEN_ARCHIVE);
    vault.export(&dest, ExportScope::All).unwrap();

    let members = members(&dest);
    let snapshot: Value = serde_json::from_slice(&members["full_snapshot.json"]).unwrap();
    let mut settings = Vec::new();
    for table in snapshot["tables"].as_array().unwrap() {
        let (name, rows) = (
            table["name"].as_str().unwrap(),
            table["rows"].as_array().unwrap(),
        );
        println!("table {name}: {} rows", rows.len());
        if name == "settings" {
            let columns = table["columns"].as_array().unwrap();
            let [key, value] = ["key", "value"].map(|c| columns.iter().position(|n| n == c));
            settings.extend(rows.iter().map(|row| {
                [key, value].map(|i| row[i.unwrap()]["value"].as_str().unwrap_or("").to_string())
            }));
        }
        let of_a_device = ["devices", "rotation_job", "pending_first_time_setup"];
        assert!(!of_a_device.contains(&name) || rows.is_empty(), "{name}");
    }
    for [key, value] in &settings {
        println!("setting {key} = {value}");
    }
    for [key, value] in &settings {
        let secret_name = [
            "token", "wrapped", "salt", "verifier", "password", "secret", "hash",
        ]
        .iter()
        .any(|word| key.contains(word));
        let plain_value =
            matches!(value.as_str(), "true" | "false") || value.parse::<f64>().is_ok();
        assert!(!secret_name || plain_value, "{key} may be a secret");
        let opaque_value = value.len() >= 24
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+/=_-.".contains(c));
        assert!(!opaque_value, "the value of {key} may be a secret");
    }
    for (name, bytes) in &members {
        let text = String::from_utf8_lossy(bytes);
        assert_names_no_user(name, &text);
        assert!(!text.contains("app.memlore.mock-app-"), "{name}");
        assert!(!text.contains(&path_text(&vault.data_dir.0)), "{name}");
    }

    keep_fixture(GOLDEN_ARCHIVE, &std::fs::read(&dest).unwrap());
}

#[test]
#[ignore = "wrote recovery-sheet-v1.pdf once; never regenerate it"]
fn generate_golden_recovery_sheet() {
    let pdf = render_recovery_sheet(test_vector_phrase()).unwrap();

    let doc = lopdf::Document::load_mem(&pdf).unwrap();
    let info = doc.trailer.get(b"Info").unwrap().as_reference().unwrap();
    for (key, value) in doc.get_dictionary(info).unwrap() {
        let value = match value {
            // UTF-16 with its byte order mark.
            lopdf::Object::String(bytes, _) if bytes.starts_with(&[0xfe, 0xff]) => {
                let units = bytes[2..]
                    .chunks(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
                String::from_utf16(&units.collect::<Vec<_>>()).unwrap()
            }
            other => format!("{other:?}"),
        };
        println!("info {} = {value:?}", String::from_utf8_lossy(key));
        assert_names_no_user("the Info dictionary", &value);
    }
    let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    println!("catalog {:?}", doc.get_dictionary(catalog).unwrap());
    println!("trailer {:?}", doc.trailer);
    for object in doc.objects.values() {
        assert_names_no_user("the PDF", &format!("{object:?}"));
        if let Ok(stream) = object.as_stream() {
            let content = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            assert_names_no_user("a PDF stream", &String::from_utf8_lossy(&content));
        }
    }

    keep_fixture(GOLDEN_SHEET, &pdf);
}

#[test]
fn export_of_everything_writes_the_expected_members() {
    let vault = Vault::golden();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("all.memlore.zip");
    let progress = vault.listen(EXPORT_PROGRESS);

    let summary = vault.export(&dest, ExportScope::All).unwrap();

    assert_eq!(summary.entry_count, EXPORTED_ENTRIES.len() as u64);
    assert_eq!(summary.journal_count, 2);
    assert_eq!(summary.tag_count, 2);
    assert_eq!((summary.media_count, summary.media_skipped), (4, 0));
    let expected = [
        "manifest.json".to_string(),
        "journals.json".to_string(),
        "tags.json".to_string(),
        "entries.jsonl".to_string(),
        "full_snapshot.json".to_string(),
        member_name(MEDIA_PHOTO, "photo.png"),
        member_name(MEDIA_FILE, "list.txt"),
        member_name(MEDIA_VIDEO, "clip.mp4"),
        member_name(MEDIA_LONE_PHOTO, "lone.png"),
    ];
    assert_eq!(member_names(&dest), BTreeSet::from(expected));

    let progress: Vec<String> = progress.try_iter().collect();
    assert_eq!(progress[0], r#"{"percent":5,"phase":"collecting"}"#);
    assert_eq!(progress.last().unwrap(), DONE);
}

#[tokio::test]
async fn merging_an_export_into_an_empty_vault_adds_every_exported_entry() {
    let source = Vault::golden();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("all.memlore.zip");
    source.export(&archive, ExportScope::All).unwrap();
    let vault = Vault::empty();
    let progress = vault.listen(IMPORT_PROGRESS);

    let summary = vault.merge(&archive).await.unwrap();

    assert_eq!(summary.imported, EXPORTED_ENTRIES.len() as u64);
    assert_eq!(summary.skipped_duplicates, 0);
    assert!(summary.errors.is_empty());
    let ids: BTreeSet<String> = vault.entries().into_iter().map(|e| e.id).collect();
    assert_eq!(ids, BTreeSet::from(EXPORTED_ENTRIES.map(String::from)));

    let progress: Vec<String> = progress.try_iter().collect();
    assert_eq!(progress[0], r#"{"percent":5,"phase":"reading"}"#);
    assert_eq!(progress.last().unwrap(), DONE);
}

#[test]
fn export_command_writes_one_archive_into_the_chosen_folder() {
    let vault = Vault::golden();
    let out = tempfile::tempdir().unwrap();
    let app = &vault.app;
    *app.state::<ExportFolder>().0.lock().unwrap() = Some(out.path().to_path_buf());

    let one = wait_to_export();
    let summary = export_data(
        app.handle().clone(),
        app.state(),
        app.state(),
        app.state(),
        app.state(),
        None,
        None,
    )
    .unwrap();
    drop(one);

    assert_eq!(summary.entry_count, EXPORTED_ENTRIES.len() as u64);
    let files: Vec<String> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        files[0].starts_with("memlore-export-2") && files[0].ends_with(".memlore.zip"),
        "{files:?}"
    );
}

#[test]
fn second_markdown_export_of_a_day_leaves_the_first_one_as_it_is() {
    let vault = Vault::empty();
    let out = tempfile::tempdir().unwrap();
    let app = &vault.app;
    *app.state::<ExportFolder>().0.lock().unwrap() = Some(out.path().to_path_buf());
    let export = |text: &str| {
        write_markdown_zip(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            vec![("a.md".to_string(), text.to_string())],
        )
        .unwrap()
    };
    let files = || -> Vec<PathBuf> {
        let files = std::fs::read_dir(out.path()).unwrap();
        files.map(|file| file.unwrap().path()).collect()
    };

    let one = wait_to_export();
    export("# First");
    let first = files().remove(0);
    let bytes = std::fs::read(&first).unwrap();
    export("# Second");
    drop(one);

    let second = path_text(&first).replace(".zip", "-2.zip");
    assert_eq!(
        files().into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([first.clone(), PathBuf::from(second)])
    );
    assert_eq!(std::fs::read(&first).unwrap(), bytes);
}

#[test]
fn markdown_zip_holds_the_files_it_was_given() {
    let vault = Vault::empty();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("notes.zip");
    let progress = vault.listen(EXPORT_PROGRESS);

    let one = wait_to_export();
    let written = write_markdown_zip_to(
        vault.app.handle(),
        &vault.app.state(),
        &vault.app.state(),
        path_text(&dest),
        vec![
            ("first.md".to_string(), "# First\n".to_string()),
            ("a/b.md".to_string(), "Second\n".to_string()),
        ],
    )
    .unwrap();
    drop(one);

    assert_eq!(written, 2);
    assert_eq!(
        member_names(&dest),
        BTreeSet::from(["first.md".to_string(), "a-b.md".to_string()])
    );
    assert_eq!(
        progress.try_iter().collect::<Vec<_>>(),
        [r#"{"percent":5,"phase":"writing"}"#, DONE]
    );
}

#[tokio::test]
async fn apple_journal_preview_counts_the_entries_and_writes_nothing() {
    let export = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/memlore-engine/tests/fixtures/apple-journal");
    let vault = Vault::empty();
    let progress = vault.listen(IMPORT_PROGRESS);

    let preview = preview_apple_journal_import(
        vault.app.handle().clone(),
        path_text(&export),
        Some(AppleJournalImportOptions {
            conversion_timezone: Some("Europe/Berlin".to_string()),
            expected_source_hash: None,
        }),
    )
    .await
    .unwrap();

    assert_eq!(preview.entries, 18);
    assert_eq!(preview.conversion_timezone, "Europe/Berlin");
    assert!(vault.entries().is_empty());
    assert_eq!(
        progress.try_iter().collect::<Vec<_>>(),
        [
            r#"{"percent":8,"phase":"reading"}"#,
            r#"{"percent":45,"phase":"reading"}"#,
            DONE
        ]
    );
}

#[test]
fn export_writes_what_the_golden_archive_holds() {
    let vault = Vault::golden();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("all.memlore.zip");

    vault.export(&dest, ExportScope::All).unwrap();

    let [mut written, golden] = [dest, transfer_fixture(GOLDEN_ARCHIVE)].map(|archive| {
        members(&archive)
            .into_iter()
            .map(|(name, bytes)| {
                let content = comparable_member(&name, &bytes);
                (name, content)
            })
            .collect::<BTreeMap<_, _>>()
    });
    // What exports say of an attachment since v0.3.0; the golden one does not.
    let state = vault.app.state::<AppState>();
    let conn = state.lock().unwrap();
    let mut attachments = 0;
    for entry in written
        .get_mut("entries.jsonl")
        .unwrap()
        .as_array_mut()
        .unwrap()
    {
        for media in entry["media"].as_array_mut().unwrap() {
            let row = db::get_media(&conn, media["id"].as_str().unwrap());
            let row = serde_json::to_value(row.unwrap().unwrap()).unwrap();
            for added in [
                "insertion_mode",
                "sort_order",
                "width",
                "height",
                "duration_seconds",
            ] {
                let value = media.as_object_mut().unwrap().remove(added).unwrap();
                assert_eq!(value, row[added], "{added}");
            }
            attachments += 1;
        }
    }
    assert_eq!(attachments, 4);
    assert_eq!(written, golden);
}

#[tokio::test]
async fn golden_archive_fills_an_empty_vault() {
    assert_fills_an_empty_vault(&transfer_fixture(GOLDEN_ARCHIVE)).await;
}

/// The shape of a phone's archive.
#[tokio::test]
async fn golden_archive_without_its_snapshot_fills_an_empty_vault() {
    let mut members = members(&transfer_fixture(GOLDEN_ARCHIVE));
    members.remove("full_snapshot.json").unwrap();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("entries.memlore.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for (name, bytes) in &members {
        zip.start_file(name.as_str(), zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();

    assert_fills_an_empty_vault(&archive).await;
}

/// The snapshot an older build wrote, into a vault that syncs. The import waits
/// for a running sync, and leaves no connection behind, also not the Drive
/// session in memory, and no AI provider that is not in the settings any more.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn golden_archive_replaces_a_synced_vault_and_disconnects_it() {
    let _lock = crate::commands::sync::SYNC_GUARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let vault = Vault::empty();
    let session = vault.app.state::<crate::GDriveSessionState>();
    session.set(memlore_engine::sync::gdrive_provider::GDriveSession {
        access_token: String::new(),
        expires_at: std::time::Instant::now(),
        refresh_token: Zeroizing::new("refresh".to_string()),
        client_id: "client".to_string(),
        client_secret: None,
    });
    let providers = vault.app.state::<ProviderRegistry>();
    providers.swap_generation(Arc::new(MockAIProvider::new("openai", "m")));
    let state = vault.app.state::<AppState>();
    {
        let conn = state.lock().unwrap();
        db::set_setting(&conn, db::DEVICE_ID_KEY, "this-device").unwrap();
        db::set_sync_provider(&conn, "gdrive").unwrap();
        db::set_sync_enabled(&conn, true).unwrap();
    }
    let replace = || {
        import_data(
            vault.app.handle().clone(),
            path_text(&transfer_fixture(GOLDEN_ARCHIVE)),
            ImportFormat::MemloreZip,
            ImportMode::ReplaceAll,
            None,
            None,
        )
    };

    let sync = crate::commands::sync::SyncInProgressGuard::try_acquire().unwrap();
    let while_syncing =
        tokio::time::timeout(std::time::Duration::from_millis(600), replace()).await;
    assert!(while_syncing.is_err(), "it did not wait for the sync");
    assert!(vault.entries().is_empty());
    drop(sync);
    let summary = replace().await.unwrap();

    assert!(summary.sync_off);
    assert!(summary.errors.is_empty(), "{summary:?}");
    let ids: Vec<String> = vault.entries().into_iter().map(|e| e.id).collect();
    for id in EXPORTED_ENTRIES {
        assert!(ids.iter().any(|i| i == id), "{id}");
    }
    assert!(session.get_clone().is_none());
    assert!(providers.generation().is_none());
    let conn = state.lock().unwrap();
    assert_eq!(db::get_sync_provider(&conn).unwrap(), None);
    assert!(!db::get_sync_enabled(&conn).unwrap());
    assert_eq!(db::get_or_create_device_id(&conn).unwrap(), "this-device");
}

/// A phone's export, made in steps, with the media compressed or stored.
#[tokio::test]
async fn readable_export_fills_an_empty_vault() {
    let source = Vault::golden();
    let out = tempfile::tempdir().unwrap();
    let archive = out.path().join("phone.memlore.zip");
    let state = source.app.state::<AppState>();
    let job = ExportJob {
        vault: &*state,
        control: TransferControl::default(),
        media_file: None,
        app_version: "0.0.0-test",
    };
    let selection = ExportSelection::Readable {
        view: db::LockedView::Revealed,
        vault: None,
    };

    let summary = export_selection_after_catchup_guard(
        job,
        &archive,
        &selection,
        false,
        &DesktopCredentialStore,
    )
    .unwrap();

    assert_eq!((summary.media_count, summary.media_skipped), (4, 0));
    assert!(!member_names(&archive).contains("full_snapshot.json"));
    assert_fills_an_empty_vault(&archive).await;
}

/// The older copy has the id, the date and the text of the archive's entry. The
/// archive replaces its title, its mood and its heading, which the text does
/// not show.
#[tokio::test]
async fn golden_archive_adds_skips_and_overwrites_entries_of_one_date_and_text() {
    let vault = Vault::empty();
    {
        let state = vault.app.state::<AppState>();
        let conn = state.lock().unwrap();
        for (id, name, color, sort_order) in GOLDEN_JOURNALS {
            db::upsert_journal(&conn, id, name, color, FIRST_DAY, FIRST_DAY, sort_order).unwrap();
        }
        let same = Body::new(3, LOCKED_TEXT, &[], "");
        let same = SyncEntryRow {
            title: Some("Locked"),
            emotion: Some("bad"),
            ..entry_row(ENTRY_LOCKED, JOURNAL_PLAIN, 2, &same)
        };
        db::upsert_entry_from_sync(&conn, same).unwrap();
        let older = Body::new(8, &format!("# {VIETNAMESE_TEXT}"), &[], "");
        let row = entry_row(ENTRY_VIETNAMESE, JOURNAL_COLOUR, 6, &older);
        let older = SyncEntryRow {
            title: Some("An older title"),
            emotion: Some("bad"),
            updated_at: row.updated_at - 60,
            ..row
        };
        db::upsert_entry_from_sync(&conn, older).unwrap();
    }

    let summary = vault
        .merge(&transfer_fixture(GOLDEN_ARCHIVE))
        .await
        .unwrap();

    // Three new ones and the older copy; the same one is skipped.
    assert_eq!((summary.imported, summary.skipped_duplicates), (4, 1));
    assert_eq!(summary.errors, Vec::<String>::new());
    vault.assert_holds_the_exported_entries();
    let changed = [ENTRY_RICH, ENTRY_FILES, ENTRY_PHOTO_ONLY, ENTRY_VIETNAMESE];
    assert_eq!(vault.pending_entries(), id_set(&changed));
}

#[test]
fn golden_recovery_sheet_decodes_to_its_phrase() {
    let phrase = decode_recovery_qr_file(path_text(&transfer_fixture(GOLDEN_SHEET))).unwrap();
    assert_eq!(phrase, test_vector_phrase());
}

#[test]
fn recovery_sheet_looks_like_the_golden_one() {
    let golden = Sheet::read(&std::fs::read(transfer_fixture(GOLDEN_SHEET)).unwrap());
    let sheet = Sheet::read(&render_recovery_sheet(test_vector_phrase()).unwrap());

    // A4 in points.
    assert_close(&golden.page_box, &[0.0, 0.0, 595.276, 841.89]);
    assert_close(&sheet.page_box, &golden.page_box);
    assert_eq!(golden.lines[0], "Memlore recovery phrase");
    assert_eq!(sheet.lines, golden.lines);
    assert_eq!(sheet.image, golden.image);
    assert_close(&sheet.placement, &golden.placement);
}

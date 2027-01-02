//! Refuses the page's commands while the app is locked.
//!
//! A lock clears the keys but leaves the real database open, and most commands
//! that read it ask for no key. So every command passes [`guard`] first, in
//! `invoke_handler`. MCP tools and background tasks do not come this way: they
//! have their own checks.

use std::sync::Mutex;

use tauri::{ipc::Invoke, AppHandle, Listener, Manager, Runtime};

use crate::{EncryptionKeyState, StartupMode};

/// A command was called while the app is locked. Matched in `src/lib/invoke.ts`.
pub(crate) const VAULT_LOCKED: &str = "VAULT_LOCKED";

/// What answers while locked. Everything else is refused, also a command that was
/// added later. None of these may return anything from the journal.
const ALLOWED_WHILE_LOCKED: &[&str] = &[
    // Which screen and which buttons to draw.
    "get_startup_mode",
    "get_encryption_mode",
    "is_encryption_initialized",
    "is_biometric_available",
    "is_biometric_unlock_enabled",
    "windows_hello_in_other_install",
    "is_boot_file_missing",
    // The ways out of the lock.
    "initialize_encryption",
    "unlock_with_biometric",
    "recover_with_passphrase",
    "set_journal_aside",
    // A second lock must never fail.
    "lock_encryption",
    // The lock screen's line "re-pair waits", after a page reload.
    "get_force_re_pair_status",
    "recheck_force_re_pair",
    // No journal data. The check at the start and the menu's check run while
    // locked, and the update is offered after the unlock. "Start again" needs the
    // restart.
    "check_for_update",
    "install_update",
    "restart_app",
    // Quit, the window buttons, reminders on Linux.
    "quit_app",
    "set_titlebar_row_height",
    "show_linux_notification",
    // The lock closes the part of the page that uses these, and its clean-up runs
    // after the lock. Without `stop_recording` the microphone would stay open.
    "stop_recording",
    "discard_audio_memo",
    "stop_dictation",
    "cancel_dictation",
    "cancel_transcription",
    "cancel_suggestion",
    "gdrive_cancel_connect",
    // The same for the "Replace" wizard: its unconfirmed job would block the sync
    // after the unlock.
    "gdrive_cancel_sync_recovery",
];

/// Puts the lock in front of `handler`: a command that is not on the list is
/// rejected with [`VAULT_LOCKED`] and never starts.
pub(crate) fn guard<R: Runtime>(
    handler: impl Fn(Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke| {
        let command = invoke.message.command();
        if !ALLOWED_WHILE_LOCKED.contains(&command)
            && is_locked(invoke.message.webview_ref().app_handle())
        {
            log::info!("refused while locked: {command}");
            invoke.resolver.reject(VAULT_LOCKED);
            // Answered. `false` would mean "no such command".
            return true;
        }
        handler(invoke)
    }
}

/// Whether the keys are loaded, for work in the background and for events to the
/// page, which [`guard`] does not see. Waits for nothing.
pub(crate) fn is_unlocked<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.try_state::<EncryptionKeyState>()
        .is_some_and(|keys| keys.is_initialized().unwrap_or(false))
}

/// Runs `work` after every unlock. The page can send `app:unlocked` too, so this
/// asks the keys first.
pub(crate) fn after_unlock<R: Runtime>(
    app: &AppHandle<R>,
    work: impl Fn(&AppHandle<R>) + Send + 'static,
) {
    let handle = app.clone();
    app.listen("app:unlocked", move |_event| {
        if is_unlocked(&handle) {
            work(&handle);
        }
    });
}

/// Whether the app counts as locked. This runs on the thread of the window for
/// every command, so it waits for nothing: never ask the database here. Whatever
/// it cannot tell counts as locked.
fn is_locked<R: Runtime>(app: &AppHandle<R>) -> bool {
    // `try_state`: a page can call before `setup` has ended.
    let Some(keys) = app.try_state::<EncryptionKeyState>() else {
        return true;
    };
    if keys.is_initialized().unwrap_or(false) {
        return false;
    }
    // A first launch has no journal to protect, and its pages need the commands.
    // The first keys come with the first journal.
    let no_journal_yet = !keys.was_ever_loaded()
        && app.try_state::<Mutex<StartupMode>>().is_some_and(|mode| {
            mode.try_lock()
                .is_ok_and(|mode| *mode == StartupMode::FirstLaunch)
        });
    !no_journal_yet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::crypto::lock_vault;
    use crate::commands::sync::SYNC_GUARD_TEST_LOCK;
    use crate::sync::rotation::state as job_state;
    use crate::test_support::mock_app::mock_app_with_handler;
    use crate::{db, AppState};
    use rusqlite::Connection;
    use serde_json::{json, Value};
    use std::collections::BTreeSet;
    use std::time::Duration;
    use tauri::test::MockRuntime;
    use tauri::{App, WebviewWindow, WebviewWindowBuilder};
    use zeroize::Zeroizing;

    const LIB_RS: &str = include_str!("lib.rs");
    const GUARD_RS: &str = include_str!("lock_guard.rs");
    const REFUSED: &str = include_str!("lock_guard_refused.txt");

    fn migrated() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::schema::migrate(&conn).unwrap();
        conn
    }

    fn load_keys(app: &App<MockRuntime>) {
        app.state::<EncryptionKeyState>()
            .set_key(Zeroizing::new([7u8; 32]))
            .unwrap();
    }

    fn open_window(app: &App<MockRuntime>) -> WebviewWindow<MockRuntime> {
        WebviewWindowBuilder::new(app, "main", Default::default())
            .build()
            .unwrap()
    }

    /// Calls a command the way the page does.
    fn call(window: &WebviewWindow<MockRuntime>, cmd: &str, args: Value) -> Result<Value, Value> {
        let request = tauri::webview::InvokeRequest {
            cmd: cmd.to_string(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "tauri://localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(args),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        };
        tauri::test::get_ipc_response(window, request).map(|body| body.deserialize().unwrap())
    }

    /// Where the bracket closes that is open at the start of `text`.
    fn closing_bracket(text: &str) -> usize {
        let mut depth = 1;
        for (at, c) in text.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return at;
            }
        }
        panic!("a bracket in lib.rs never closes");
    }

    /// The names in `generate_handler!`, read from the source. Anything in there
    /// that this does not understand fails the test, so that no command can be
    /// registered without being seen here.
    fn registered_commands() -> Vec<String> {
        let source: String = LIB_RS
            .lines()
            .map(|line| line.split("//").next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        // A second `invoke_handler` would replace the guard in silence.
        assert_eq!(source.matches(".invoke_handler(").count(), 1);
        assert_eq!(source.matches("generate_handler![").count(), 1);
        let (_, handler) = source.split_once(".invoke_handler(").unwrap();
        assert!(
            handler.trim_start().starts_with("lock_guard::guard"),
            "the guard is not in front of the commands"
        );

        let (_, list) = handler.split_once("generate_handler![").unwrap();
        let mut list = list[..closing_bracket(list)].to_string();
        while let Some(start) = list.find("#[") {
            let end = start + 2 + closing_bracket(&list[start + 2..]);
            list.replace_range(start..=end, "");
        }
        list.split(',')
            .map(str::trim)
            .filter(|piece| !piece.is_empty())
            .map(|path| {
                let is_identifier = |s: &str| {
                    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                };
                assert!(
                    path.split("::").all(is_identifier),
                    "not a command in generate_handler!: {path:?}"
                );
                path.rsplit("::").next().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn a_locked_app_refuses_every_command_but_the_list() {
        let registered = registered_commands();
        let allowed: BTreeSet<&str> = ALLOWED_WHILE_LOCKED.iter().copied().collect();
        let refused: BTreeSet<&str> = REFUSED.lines().collect();

        // No switch from outside. Put together here, or this line would be found.
        assert!(
            !GUARD_RS.contains(concat!("env", "::")),
            "the guard must not depend on the environment"
        );

        // Every command is on exactly one list, and no list has a dead entry.
        for name in &registered {
            let name = name.as_str();
            assert!(
                allowed.contains(name) || refused.contains(name),
                "`{name}` is refused while the app is locked. If that is right, add it to \
                 lock_guard_refused.txt. Only if the lock screen needs it and it returns nothing \
                 from the journal: ALLOWED_WHILE_LOCKED."
            );
            assert!(
                !(allowed.contains(name) && refused.contains(name)),
                "`{name}` is on both lists"
            );
        }
        let names: BTreeSet<&str> = registered.iter().map(String::as_str).collect();
        assert_eq!(names.len(), registered.len(), "a name is registered twice");
        let dead: Vec<_> = allowed
            .union(&refused)
            .filter(|n| !names.contains(*n))
            .collect();
        assert!(dead.is_empty(), "listed, but not registered: {dead:?}");

        // Without these nobody gets in.
        for name in [
            "get_startup_mode",
            "get_encryption_mode",
            "is_encryption_initialized",
            "is_biometric_unlock_enabled",
            "unlock_with_biometric",
            "initialize_encryption",
            "recover_with_passphrase",
            "set_journal_aside",
            "restart_app",
            "stop_recording",
        ] {
            assert!(allowed.contains(name), "`{name}` must answer while locked");
        }

        let app = mock_app_with_handler(
            AppState::new(migrated()),
            EncryptionKeyState::new(),
            StartupMode::PasswordLocked,
            guard::<MockRuntime>(|invoke| {
                invoke.resolver.resolve("reached");
                true
            }),
        );
        let window = open_window(&app);
        for name in &registered {
            let expected = if allowed.contains(name.as_str()) {
                Ok(json!("reached"))
            } else {
                Err(json!("VAULT_LOCKED"))
            };
            assert_eq!(call(&window, name, json!({})), expected, "{name}");
        }
    }

    #[test]
    fn when_the_app_counts_as_locked() {
        enum Keys {
            Never,
            Loaded,
            Cleared,
        }
        use db::EncryptionMode::{Password, Unset};
        use StartupMode::{BootFileCorrupt, FirstLaunch, PasswordLocked};

        for (case, startup, keys, mode, locked) in [
            ("unlocked", PasswordLocked, Keys::Loaded, Password, false),
            ("cold start", PasswordLocked, Keys::Never, Password, true),
            ("damaged file", BootFileCorrupt, Keys::Never, Password, true),
            ("first launch", FirstLaunch, Keys::Never, Unset, false),
            // The user tries again.
            ("failed set-up", FirstLaunch, Keys::Never, Password, false),
            ("after a set-up", FirstLaunch, Keys::Cleared, Password, true),
            // Whatever a placeholder says about the mode.
            ("database away", PasswordLocked, Keys::Never, Unset, true),
        ] {
            let conn = memlore_engine::vault::busy_placeholder(mode).unwrap();
            let app = mock_app_with_handler(
                AppState::new(conn),
                EncryptionKeyState::new(),
                startup,
                |_| false,
            );
            if !matches!(keys, Keys::Never) {
                load_keys(&app);
            }
            if matches!(keys, Keys::Cleared) {
                app.state::<EncryptionKeyState>().clear_key().unwrap();
            }

            // Asked while somebody holds the database: the window must not wait.
            let state = app.state::<AppState>();
            let _database = state.lock().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let handle = app.handle().clone();
            std::thread::spawn(move || tx.send(is_locked(&handle)));
            let answer = rx.recv_timeout(Duration::from_secs(5));
            assert_eq!(answer, Ok(locked), "{case}");
        }
    }

    #[test]
    fn real_commands_are_refused_after_a_lock_and_answer_after_an_unlock() {
        // `lock_vault` counts a lock that a key change running in another test
        // would take for its own.
        let _lock = SYNC_GUARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        const PHRASE: &str = "the new words that nobody has saved yet";

        let conn = migrated();
        db::set_encryption_mode(&conn, db::EncryptionMode::Password).unwrap();
        db::create_journal(&conn, "Diary", None).unwrap();
        db::create_tag(&conn, "family", None).unwrap();
        db::set_setting(&conn, "x_test", "before").unwrap();
        let job = db::insert_rotation_job(&conn, "old", "new", 1, 2, None).unwrap();
        db::update_rotation_job_state(&conn, job, job_state::DONE).unwrap();
        db::set_rotation_recovery_stash(&conn, PHRASE).unwrap();

        let app = mock_app_with_handler(
            AppState::new(conn),
            EncryptionKeyState::new(),
            StartupMode::PasswordLocked,
            guard::<MockRuntime>(tauri::generate_handler![
                crate::commands::journals::list_journals,
                crate::commands::tags::list_tags,
                crate::commands::stats::stats_mood_histogram,
                crate::commands::ai_memory::get_persona,
                crate::commands::ai_audit::list_ai_audit_log,
                crate::commands::settings::get_setting,
                crate::commands::settings::set_setting,
                crate::commands::crypto::get_pending_rotation_recovery,
                crate::commands::crypto::get_encryption_mode,
                crate::commands::crypto::is_encryption_initialized,
            ]),
        );
        let window = open_window(&app);
        let journal_calls = |value: &str| {
            [
                ("list_journals", json!({ "activeVaultId": null })),
                ("list_tags", json!({ "activeVaultId": null })),
                ("stats_mood_histogram", json!({ "rangeDays": 30 })),
                ("get_persona", json!({})),
                (
                    "list_ai_audit_log",
                    json!({ "filter": {}, "limit": 10, "offset": 0 }),
                ),
                ("get_setting", json!({ "key": "x_test" })),
                ("set_setting", json!({ "key": "x_test", "value": value })),
                ("get_pending_rotation_recovery", json!({})),
            ]
        };
        let stored = || {
            let state = app.state::<AppState>();
            let conn = state.lock().unwrap();
            db::get_setting(&conn, "x_test").unwrap().unwrap()
        };
        let all_answer = |value: &str| {
            for (cmd, args) in journal_calls(value) {
                let answer = call(&window, cmd, args);
                assert!(answer.is_ok(), "{cmd}: {answer:?}");
            }
            assert_eq!(stored(), value);
            assert_eq!(
                call(&window, "get_pending_rotation_recovery", json!({})),
                Ok(json!(PHRASE)),
                "the fixture holds a phrase to protect"
            );
        };

        load_keys(&app);
        all_answer("while unlocked");

        lock_vault(app.handle(), &app.state::<EncryptionKeyState>()).unwrap();
        for (cmd, args) in journal_calls("while locked") {
            assert_eq!(
                call(&window, cmd, args),
                Err(json!("VAULT_LOCKED")),
                "{cmd}"
            );
        }
        assert_eq!(stored(), "while unlocked");
        assert_eq!(
            call(&window, "get_encryption_mode", json!({})),
            Ok(json!("password"))
        );
        assert_eq!(
            call(&window, "is_encryption_initialized", json!({})),
            Ok(json!(false))
        );

        load_keys(&app);
        all_answer("unlocked again");
    }
}

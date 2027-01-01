//! WebView2 starts with a browser's defaults: it stores what is typed into
//! fields, reloads on F5, offers "Refresh" on right-click, sends its crash dumps to
//! Microsoft and shows its own error page after a crash.

use std::{
    fmt::Display,
    fs, io,
    path::Path,
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};

use ::windows::{
    core::{Error, Interface, Result, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_POINTER, E_UNEXPECTED},
        Globalization::{
            GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_ALLOW_NEUTRAL_NAMES, MAX_LOCALE_NAME,
        },
        System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED},
    },
};
use tauri::{AppHandle, Manager, Runtime, WebviewWindowBuilder};
use webview2_com::{
    take_pwstr, wait_with_pump, ClearBrowsingDataCompletedHandler,
    ContextMenuRequestedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2ContextMenuItem,
        ICoreWebView2ContextMenuItemCollection, ICoreWebView2Environment,
        ICoreWebView2EnvironmentOptions, ICoreWebView2Profile2, ICoreWebView2Settings3,
        ICoreWebView2Settings4, ICoreWebView2_11, ICoreWebView2_13,
        COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL,
        COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU, COREWEBVIEW2_PROCESS_FAILED_KIND,
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    },
    ProcessFailedEventHandler,
};

use crate::{
    commands::{audio::Recorder, crypto::lock_vault},
    EncryptionKeyState,
};

/// Menu items that leave, reload, print or share the page, open Edge or a window
/// of its own, save a web page, send a picture to Microsoft, or copy an address
/// that works only inside the app. WebView2 names an item by its English label in
/// lower camel case, with exceptions ("Copy image link" is `copyImageLocation`);
/// "Refresh" is listed under both of its possible names.
///
/// TODO(later): "Save image as" and "Save video as" stay, because the app has no
/// save action of its own for them (docs/LATER.md, "Windows: save a photo or
/// video").
const BROWSER_MENU_ITEMS: [&str; 14] = [
    "back",
    "forward",
    "reload",
    "refresh",
    "saveAs",
    "print",
    "share",
    "moreTools",
    "importPasswords",
    "copyImageLocation",
    "copyLinkToHighlight",
    "getImageDescriptionsFromMicrosoft",
    "openLinkInNewWindow",
    "saveLinkAs",
];

/// What WebView2 calls an item it has no name for: a separator, a submenu, but
/// also a useful command ("Save video frame as").
const UNNAMED_MENU_ITEM: &str = "other";

/// A page that crashes again this soon after its last crash would crash every time.
const CRASH_LOOP: Duration = Duration::from_secs(15);

/// The arguments wry passes when it makes the environment itself.
const BROWSER_ARGUMENTS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
                                 --autoplay-policy=no-user-gesture-required";

/// What could not be turned off or cleared in this run. A release build has no
/// log, so Settings > About shows it.
static PROBLEMS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn note<E: Display>(what: &'static str, done: std::result::Result<(), E>) {
    if let Err(e) = done {
        log::error!("webview: {what}: {e}");
        let mut problems = PROBLEMS.lock().unwrap_or_else(|p| p.into_inner());
        if !problems.contains(&what) {
            problems.push(what);
        }
    }
}

#[tauri::command]
pub fn webview_problems() -> Vec<&'static str> {
    PROBLEMS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Opens the window of `tauri.windows.conf.json`, whose `create: false` leaves
/// it to this function: only the environment can keep crash dumps from being
/// sent, and Tauri has no setting for it.
///
/// Call it first thing at setup, on the main thread.
pub fn open_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    // The folder Tauri itself would use: the webview's stored state is in it.
    let profile = app.path().app_local_data_dir()?;
    fs::create_dir_all(&profile)?;
    note("old-crash-dumps", clear_crash_reports(&profile));
    for config in app.config().app.windows.iter().filter(|w| !w.create) {
        let mut window = WebviewWindowBuilder::from_config(app, config)?;
        match create_environment(&profile) {
            Ok(environment) => window = window.with_environment(environment),
            // Tauri then makes its own: the app opens, and dumps may be sent.
            Err(e) => note("crash-upload", Err(e)),
        }
        window.build()?;
    }
    disable_browser_features(app);
    Ok(())
}

/// A dump is a copy of memory, so it can hold text of an entry. WebView2 has no
/// setting against writing one; this removes those of earlier runs, before its
/// processes start.
fn clear_crash_reports(profile: &Path) -> io::Result<()> {
    let reports = match fs::read_dir(profile.join(r"EBWebView\Crashpad\reports")) {
        Ok(reports) => reports,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut done = Ok(());
    for report in reports {
        let removed = report.and_then(|report| match report.file_type()?.is_dir() {
            true => Ok(()),
            false => fs::remove_file(report.path()),
        });
        if removed.is_err() {
            done = removed;
        }
    }
    done
}

/// As `create_environment` in wry 0.54 (`src/webview2/mod.rs`), which the window
/// would use otherwise, plus the crash setting. Compare the two at every wry
/// upgrade.
fn create_environment(profile: &Path) -> webview2_com::Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: plain calls with live arguments; the callback comes on this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut language = [0; MAX_LOCALE_NAME as usize];
        LCIDToLocaleName(
            GetUserDefaultUILanguage().into(),
            Some(&mut language),
            LOCALE_ALLOW_NEUTRAL_NAMES,
        );
        options.set_language(String::from_utf16_lossy(&language));
        options.set_additional_browser_arguments(BROWSER_ARGUMENTS.into());
        options.set_is_custom_crash_reporting_enabled(true);
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(profile),
            &ICoreWebView2EnvironmentOptions::from(options),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                move |created, environment| {
                    let environment =
                        created.and_then(|()| environment.ok_or_else(|| Error::from(E_POINTER)));
                    tx.send(environment).map_err(|_| Error::from(E_UNEXPECTED))
                },
            )),
        )?;
    }
    Ok(wait_with_pump(rx)??)
}

/// Turns the browser features off that store or lose what the user writes.
///
/// Directly after the window is made, on the main thread: WebView2 applies the key
/// setting to a page only if it is set before that page's `NavigationStarting`
/// event, which cannot arrive until setup gives the thread back.
fn disable_browser_features<R: Runtime>(app: &AppHandle<R>) {
    for window in app.webview_windows().values() {
        let app = app.clone();
        let reached = window.with_webview(move |platform| {
            // SAFETY: a live controller, used on the thread that made it.
            match unsafe { platform.controller().CoreWebView2() } {
                Ok(webview) => harden(&app, &webview),
                Err(e) => note("webview", Err(e)),
            }
        });
        note("webview", reached);
    }
}

/// Each step on its own: one that fails must not skip the others.
fn harden<R: Runtime>(app: &AppHandle<R>, webview: &ICoreWebView2) {
    // SAFETY: plain COM calls on a live webview, on its own thread.
    unsafe {
        note(
            "form-autofill",
            settings::<ICoreWebView2Settings4>(webview)
                .and_then(|s| s.SetIsGeneralAutofillEnabled(false)),
        );
        note(
            "password-autosave",
            settings::<ICoreWebView2Settings4>(webview)
                .and_then(|s| s.SetIsPasswordAutosaveEnabled(false)),
        );
        note(
            "browser-keys",
            settings::<ICoreWebView2Settings3>(webview)
                .and_then(|s| s.SetAreBrowserAcceleratorKeysEnabled(false)),
        );
    }
    note("stored-form-data", clear_stored_form_data(webview));
    note("context-menu", trim_context_menu(webview));
    note("page-crash", lock_after_page_crash(app, webview));
}

/// Locks the vault and loads the page again when the page's process is gone, as
/// `reload_after_web_process_crash` does on Linux. Left alone, WebView2 shows its
/// error page in a window without our title bar, and "Refresh" there finds the
/// vault open: the key is in this process.
///
/// Quits when it happens again soon, and when WebView2's main process is gone,
/// which closes the webview for good. WebView2 replaces its other processes (GPU,
/// utility) by itself.
fn lock_after_page_crash<R: Runtime>(app: &AppHandle<R>, webview: &ICoreWebView2) -> Result<()> {
    let app = app.clone();
    let mut last_crash = None::<Instant>;
    let handler = ProcessFailedEventHandler::create(Box::new(move |webview, args| {
        let kind = args.and_then(|args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            // SAFETY: WebView2 calls this on the webview's thread with live objects.
            unsafe { args.ProcessFailedKind(&mut kind) }.ok()?;
            Some(kind)
        });
        let now = Instant::now();
        let then = after_failure(kind, last_crash.map(|at| now.duration_since(at)));
        if then == AfterFailure::Ignore {
            log::warn!("webview: a process failed ({kind:?}), left to WebView2");
            return Ok(());
        }
        last_crash = Some(now);
        if let Err(e) = lock_vault(&app, &app.state::<EncryptionKeyState>()) {
            log::error!("webview: no lock after a crash ({kind:?}), quitting: {e}");
            app.exit(0);
            return Ok(());
        }
        // Its session id is lost with the page: nothing else could end it.
        app.state::<Recorder>().discard();
        if then == AfterFailure::LockAndQuit {
            log::error!("webview: crashed ({kind:?}), quitting");
            app.exit(0);
            return Ok(());
        }
        log::error!("webview: crashed ({kind:?}), loading the page again");
        // SAFETY: as above. With the window gone this only returns an error.
        let reloaded = webview
            .ok_or_else(|| Error::from(E_POINTER))
            .and_then(|webview| unsafe { webview.Reload() });
        if let Err(e) = reloaded {
            log::error!("webview: no reload after a crash, quitting: {e}");
            app.exit(0);
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: as in `harden`.
    unsafe { webview.add_ProcessFailed(&handler, &mut token) }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum AfterFailure {
    Ignore,
    LockAndQuit,
    LockAndReload,
}

/// `kind` is `None` when WebView2 did not say which process failed: taken for the
/// page's, so that the vault gets locked.
fn after_failure(
    kind: Option<COREWEBVIEW2_PROCESS_FAILED_KIND>,
    since_last_crash: Option<Duration>,
) -> AfterFailure {
    match kind {
        Some(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED) => AfterFailure::LockAndQuit,
        None | Some(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED) => {
            if since_last_crash.is_some_and(|time| time < CRASH_LOOP) {
                AfterFailure::LockAndQuit
            } else {
                AfterFailure::LockAndReload
            }
        }
        Some(_) => AfterFailure::Ignore,
    }
}

unsafe fn settings<T: Interface>(webview: &ICoreWebView2) -> Result<T> {
    webview.Settings()?.cast()
}

/// Earlier builds left form autofill on, so the recovery words are in the
/// profile in plain text. Runs at every start: it costs little, and an older
/// build may have run in between.
fn clear_stored_form_data(webview: &ICoreWebView2) -> Result<()> {
    // SAFETY: as in `harden`.
    unsafe {
        webview
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile2>()?
            .ClearBrowsingData(
                COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL
                    | COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE,
                &ClearBrowsingDataCompletedHandler::create(Box::new(|cleared| {
                    if cleared.is_ok() {
                        log::info!("webview: stored form data cleared");
                    }
                    note("stored-form-data", cleared);
                    Ok(())
                })),
            )
    }
}

/// Keeps the default menu (cut, copy, paste, spelling, Inspect in a dev build)
/// without the browser's own items.
fn trim_context_menu(webview: &ICoreWebView2) -> Result<()> {
    let handler = ContextMenuRequestedEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: WebView2 calls this on the webview's thread with live objects.
        unsafe {
            if remove_browser_items(&args.MenuItems()?)? == 0 {
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: as in `harden`.
    unsafe {
        webview
            .cast::<ICoreWebView2_11>()?
            .add_ContextMenuRequested(&handler, &mut token)
    }
}

/// Removes the browser's items and the separators left without an item above
/// or below them. Returns how many items are left.
unsafe fn remove_browser_items(items: &ICoreWebView2ContextMenuItemCollection) -> Result<u32> {
    let mut count = 0;
    items.Count(&mut count)?;
    let mut index = 0;
    let mut after_item = false;
    // The name of the last item kept, separators left out.
    let mut above = String::new();
    while index < count {
        let item = items.GetValueAtIndex(index)?;
        let separator = kind_of(&item)? == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR;
        if (separator && !after_item) || is_browser_item(&item, &above).unwrap_or(false) {
            log::debug!("webview: menu item removed: {}", describe(&item));
            items.RemoveValueAtIndex(index)?;
            count -= 1;
        } else {
            log::debug!("webview: menu item kept: {}", describe(&item));
            if !separator {
                above = name_of(&item).unwrap_or_default();
            }
            after_item = !separator;
            index += 1;
        }
    }
    if count > 0 && !after_item {
        count -= 1;
        items.RemoveValueAtIndex(count)?;
    }
    Ok(count)
}

/// A submenu goes as a whole when one of its items is the browser's. An item
/// whose name is not in the list stays; only a debug log line names it, and the
/// log file starts at Info.
///
/// "Import passwords" (it opens Edge) has no name of its own. Going by kind alone
/// would also take "Save video frame as", so its place is the mark: a command
/// without a name right below "Emoji". If it moves, it stays in the menu.
unsafe fn is_browser_item(item: &ICoreWebView2ContextMenuItem, above: &str) -> Result<bool> {
    let name = name_of(item)?;
    if BROWSER_MENU_ITEMS.contains(&name.as_str()) {
        return Ok(true);
    }
    let kind = kind_of(item)?;
    if name == UNNAMED_MENU_ITEM
        && kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND
        && above == "emoji"
    {
        return Ok(true);
    }
    if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU {
        let children = item.Children()?;
        let mut count = 0;
        children.Count(&mut count)?;
        for index in 0..count {
            let child = name_of(&children.GetValueAtIndex(index)?)?;
            if BROWSER_MENU_ITEMS.contains(&child.as_str()) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// For the debug log lines, which the log file (Info) leaves out. The label only
/// where the name says nothing: the label of a spelling suggestion is a word of
/// the entry.
unsafe fn describe(item: &ICoreWebView2ContextMenuItem) -> String {
    let name = name_of(item).unwrap_or_default();
    let kind = kind_of(item).unwrap_or_default().0;
    let mut id = 0;
    let _ = item.CommandId(&mut id);
    if name != UNNAMED_MENU_ITEM {
        return format!("{name} (kind {kind}, id {id})");
    }
    let mut label = PWSTR::null();
    let _ = item.Label(&mut label);
    format!("{name} (kind {kind}, id {id}, {:?})", take_pwstr(label))
}

unsafe fn kind_of(
    item: &ICoreWebView2ContextMenuItem,
) -> Result<COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND> {
    let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
    item.Kind(&mut kind)?;
    Ok(kind)
}

unsafe fn name_of(item: &ICoreWebView2ContextMenuItem) -> Result<String> {
    let mut name = PWSTR::null();
    item.Name(&mut name)?;
    Ok(take_pwstr(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED as FRAME,
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED as GPU,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE as HANGS,
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED as UTILITY,
    };

    #[test]
    fn a_crash_of_the_page_or_an_unknown_one_always_locks() {
        use AfterFailure::*;
        const MAIN: COREWEBVIEW2_PROCESS_FAILED_KIND =
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
        const PAGE: COREWEBVIEW2_PROCESS_FAILED_KIND =
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED;
        let soon = Some(CRASH_LOOP - Duration::from_millis(1));
        let later = Some(CRASH_LOOP);

        for (kind, since_last_crash, expected) in [
            (Some(PAGE), None, LockAndReload),
            (Some(PAGE), soon, LockAndQuit),
            (Some(PAGE), later, LockAndReload),
            (None, None, LockAndReload),
            (None, soon, LockAndQuit),
            (None, later, LockAndReload),
            (Some(MAIN), None, LockAndQuit),
            (Some(MAIN), later, LockAndQuit),
            (Some(GPU), soon, Ignore),
            (Some(UTILITY), None, Ignore),
            (Some(FRAME), None, Ignore),
            (Some(HANGS), None, Ignore),
        ] {
            assert_eq!(
                after_failure(kind, since_last_crash),
                expected,
                "{kind:?}, {since_last_crash:?}"
            );
        }
    }
}

//! WebView2 starts with a browser's defaults: it stores what is typed into
//! fields, reloads on F5 and offers "Refresh" on right-click.

use std::{fmt::Display, sync::Mutex};

use ::windows::core::{Interface, Result, PWSTR};
use tauri::{AppHandle, Manager, Runtime};
use webview2_com::{
    take_pwstr, ClearBrowsingDataCompletedHandler, ContextMenuRequestedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2ContextMenuItem, ICoreWebView2ContextMenuItemCollection,
        ICoreWebView2Profile2, ICoreWebView2Settings3, ICoreWebView2Settings4, ICoreWebView2_11,
        ICoreWebView2_13, COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL,
        COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU,
    },
};

/// Menu items that leave, reload, print or share the page, open Edge, send a
/// picture to Microsoft, or copy an address that works only inside the app.
/// WebView2 names an item by its English label in lower camel case; "Refresh"
/// is listed under both of its possible names.
///
/// TODO(later): "Save image as" and "Save video as" stay, because the app has no
/// save action of its own for them (docs/LATER.md, "Windows: save a photo or
/// video").
const BROWSER_MENU_ITEMS: [&str; 12] = [
    "back",
    "forward",
    "reload",
    "refresh",
    "saveAs",
    "print",
    "share",
    "moreTools",
    "importPasswords",
    "copyImageLink",
    "copyLinkToHighlight",
    "getImageDescriptionsFromMicrosoft",
];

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

/// Turns the browser features off that store or lose what the user writes.
///
/// Call it first thing at setup, on the main thread: WebView2 applies the key
/// setting to a page only if it is set before that page's `NavigationStarting`
/// event, which cannot arrive until setup gives the thread back.
pub fn disable_browser_features<R: Runtime>(app: &AppHandle<R>) {
    for window in app.webview_windows().values() {
        let reached = window.with_webview(|platform| {
            // SAFETY: a live controller, used on the thread that made it.
            match unsafe { platform.controller().CoreWebView2() } {
                Ok(webview) => harden(&webview),
                Err(e) => note("webview", Err(e)),
            }
        });
        note("webview", reached);
    }
}

/// Each step on its own: one that fails must not skip the others.
fn harden(webview: &ICoreWebView2) {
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
    while index < count {
        let item = items.GetValueAtIndex(index)?;
        let separator = kind_of(&item)? == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR;
        if (separator && !after_item) || is_browser_item(&item).unwrap_or(false) {
            items.RemoveValueAtIndex(index)?;
            count -= 1;
        } else {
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
/// whose name is not in the list stays; the log of a dev build names it.
unsafe fn is_browser_item(item: &ICoreWebView2ContextMenuItem) -> Result<bool> {
    let name = name_of(item)?;
    if BROWSER_MENU_ITEMS.contains(&name.as_str()) {
        return Ok(true);
    }
    if kind_of(item)? == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU {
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
    log::info!("webview: menu item kept: {name}");
    Ok(false)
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

//! WebView2 starts with a browser's defaults: it stores what is typed into
//! fields, reloads on F5 and offers "Refresh" on right-click.

use ::windows::core::{Interface, Result, PWSTR};
use tauri::{AppHandle, Manager, Runtime};
use webview2_com::{
    take_pwstr, ClearBrowsingDataCompletedHandler, ContextMenuRequestedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2ContextMenuItemCollection, ICoreWebView2Profile2,
        ICoreWebView2Settings4, ICoreWebView2_11, ICoreWebView2_13,
        COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL,
        COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR,
    },
};

/// Menu items that leave, reload or print the page. WebView2 names an item by
/// its English label in lower camel case; "Refresh" is listed under both of its
/// possible names.
const BROWSER_MENU_ITEMS: [&str; 6] = ["back", "forward", "reload", "refresh", "saveAs", "print"];

/// Turns the browser features off that store or lose what the user writes.
///
/// Call it first thing at setup, on the main thread: WebView2 applies the key
/// setting to a page only if it is set before that page's `NavigationStarting`
/// event, which cannot arrive until setup gives the thread back.
pub fn disable_browser_features<R: Runtime>(app: &AppHandle<R>) {
    for window in app.webview_windows().values() {
        let reached = window.with_webview(|platform| {
            // SAFETY: a live controller, used on the thread that made it.
            let webview = match unsafe { platform.controller().CoreWebView2() } {
                Ok(webview) => webview,
                Err(e) => return log::error!("webview: no CoreWebView2: {e}"),
            };
            for (what, done) in [
                ("settings", change_settings(&webview)),
                ("stored form data", clear_stored_form_data(&webview)),
                ("context menu", trim_context_menu(&webview)),
            ] {
                if let Err(e) = done {
                    log::error!("webview: {what}: {e}");
                }
            }
        });
        if let Err(e) = reached {
            log::error!("webview: not reached: {e}");
        }
    }
}

fn change_settings(webview: &ICoreWebView2) -> Result<()> {
    // SAFETY: plain COM calls on a live webview, on its own thread.
    unsafe {
        let settings = webview.Settings()?.cast::<ICoreWebView2Settings4>()?;
        settings.SetIsGeneralAutofillEnabled(false)?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)
    }
}

/// Earlier builds left form autofill on, so the recovery words are in the
/// profile in plain text. Runs at every start: it costs little, and an older
/// build may have run in between.
fn clear_stored_form_data(webview: &ICoreWebView2) -> Result<()> {
    // SAFETY: as in `change_settings`.
    unsafe {
        webview
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile2>()?
            .ClearBrowsingData(
                COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL
                    | COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE,
                &ClearBrowsingDataCompletedHandler::create(Box::new(|cleared| {
                    match cleared {
                        Ok(()) => log::info!("webview: stored form data cleared"),
                        Err(e) => log::error!("webview: stored form data not cleared: {e}"),
                    }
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
    // SAFETY: as in `change_settings`.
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
        let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
        item.Kind(&mut kind)?;
        let separator = kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR;
        let mut name = PWSTR::null();
        item.Name(&mut name)?;
        if (separator && !after_item) || BROWSER_MENU_ITEMS.contains(&take_pwstr(name).as_str()) {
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

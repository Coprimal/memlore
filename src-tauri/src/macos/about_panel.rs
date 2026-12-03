//! `Memlore > About Memlore`: the standard macOS About panel with centred
//! credits.
//!
//! Tauri's `PredefinedMenuItem::about` (muda) passes the credits as a plain
//! attributed string, which the panel draws left-aligned under the centred
//! name and version. Building the string here lets it carry a centred
//! paragraph style; nothing else changes (no font or colour attribute, so the
//! panel keeps its own font and its light/dark text colour).

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName,
    NSAboutPanelOptionCredits, NSApplication, NSImage, NSMutableParagraphStyle,
    NSParagraphStyleAttributeName, NSTextAlignment,
};
use objc2_foundation::{NSAttributedString, NSData, NSDictionary, NSString};

/// The menu item's id, matched in `lib.rs`'s `on_menu_event`.
pub const MENU_ID: &str = "about";

const CREDITS: &str = "Author: Coprimal\n\
Website: https://memlore.app\n\
Email: contact@memlore.app\n\
\n\
Open source under the AGPL-3.0 license\n\
github.com/Coprimal/memlore";

/// Dev builds run outside a bundle, where the panel finds no icon of its own.
const ICON_PNG: &[u8] = include_bytes!("../../icons/icon.png");

/// Show the panel. The version comes from the bundle's Info.plist, as before.
pub fn show(mtm: MainThreadMarker, app_name: &str) {
    let style = NSMutableParagraphStyle::new();
    style.setAlignment(NSTextAlignment::Center);
    let style: Retained<AnyObject> =
        Retained::into_super(Retained::into_super(Retained::into_super(style)));
    // SAFETY: AppKit's exported constant, valid for the life of the process.
    let style_key = unsafe { NSParagraphStyleAttributeName };
    let attributes = NSDictionary::from_retained_objects(&[style_key], &[style]);
    // SAFETY: the dictionary maps an attribute key to the value type AppKit
    // expects for it (an `NSParagraphStyle`).
    let credits = unsafe {
        NSAttributedString::new_with_attributes(&NSString::from_str(CREDITS), &attributes)
    };

    let mut keys = Vec::with_capacity(3);
    let mut values: Vec<Retained<AnyObject>> = Vec::with_capacity(3);
    // SAFETY: AppKit's exported constants, valid for the life of the process.
    unsafe {
        keys.push(NSAboutPanelOptionApplicationName);
        values.push(Retained::into_super(Retained::into_super(
            NSString::from_str(app_name),
        )));
        keys.push(NSAboutPanelOptionCredits);
        values.push(Retained::into_super(Retained::into_super(credits)));
        if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON_PNG)) {
            keys.push(NSAboutPanelOptionApplicationIcon);
            values.push(Retained::into_super(Retained::into_super(icon)));
        }
    }
    let options = NSDictionary::from_retained_objects(&keys, &values);

    // SAFETY: every value has the type its `NSAboutPanelOption*` key documents.
    unsafe {
        NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options)
    };
}

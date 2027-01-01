//! The permission for the microphone.

use swift_rs::{swift, Bool};

swift!(fn xj_request_microphone() -> Bool);

/// Whether the app may record. At the first use macOS asks the user, and this
/// returns once they have answered: never call it on the main thread.
pub fn is_allowed() -> bool {
    // SAFETY: no arguments, and the Swift side returns a plain `Bool`.
    unsafe { xj_request_microphone() }
}

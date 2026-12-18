//! The clipboard.

use wl_clipboard_rs::copy::{MimeType, Options, Source};

use crate::Error;

/// Puts a PNG on the clipboard, for as long as nothing else replaces it.
///
/// Wayland has no clipboard storage: whoever copied serves the bytes to whoever pastes. Here that's
/// a thread of wl-clipboard-rs's own, which it spawns and which ends when something else is
/// copied. The call itself blocks while it talks to the compositor, so the plugin calls it on the
/// blocking pool.
pub fn copy_png(bytes: Vec<u8>) -> Result<(), Error> {
    Options::new()
        .copy(
            Source::Bytes(bytes.into_boxed_slice()),
            MimeType::Specific("image/png".into()),
        )
        .map_err(|error| Error::Wayland(error.to_string()))
}

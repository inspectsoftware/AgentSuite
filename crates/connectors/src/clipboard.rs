//! `clipboard`: the OS clipboard, text only.

use std::sync::{Mutex, PoisonError};

use atoma_core::{Error, Result};

/// Longest text `write` puts on the clipboard.
pub const WRITE_MAX: usize = 100_000;
/// Longest text `read` returns (the rest is cut, saying so).
pub const READ_MAX: usize = 16_000;

/// One clipboard for the daemon's life: on X11 and Wayland the owner must stay alive to serve what
/// it wrote, so it is never dropped after a write.
static CLIP: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut arboard::Clipboard) -> std::result::Result<T, arboard::Error>) -> Result<T> {
    let mut slot = CLIP.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(arboard::Clipboard::new().map_err(unavailable)?);
    }
    let clip = slot.as_mut().expect("set above");
    f(clip).map_err(|e| match e {
        arboard::Error::ContentNotAvailable => Error::not_found("the clipboard holds no text (it is empty, or holds an image or files)").fix("ask the human to copy the text first"),
        e => unavailable(e),
    })
}

fn unavailable(e: arboard::Error) -> Error {
    Error::internal(format!("the clipboard cannot be reached: {e}")).fix("the daemon needs to run in the human's desktop session (on Linux, with DISPLAY or WAYLAND_DISPLAY set)")
}

/// The clipboard's text, cut to [`READ_MAX`] chars: `(text, chars it held)`.
pub fn read() -> Result<(String, usize)> {
    let text = with(|c| c.get_text())?;
    let n = text.chars().count();
    Ok((atoma_core::truncate(&text, READ_MAX), n))
}

/// Puts `text` on the clipboard.
pub fn write(text: &str) -> Result<()> {
    if text.chars().count() > WRITE_MAX {
        return Err(Error::invalid(format!("text is longer than {WRITE_MAX} characters")).fix("put a shorter text on the clipboard, or write a workspace file with files_write"));
    }
    with(|c| c.set_text(text))
}

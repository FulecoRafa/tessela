//! Fonts: the icon font that comes with the runner, and a word when a font
//! a `Label` asks for is not installed (the GPUI renderer's `fonts.rs` and
//! `check_font`).
//!
//! The kit's icons are glyphs of Phosphor Fill: without it they are empty
//! boxes. GTK draws text with Pango, which takes a font from a file only
//! (Pango 1.56's `add_font_file`), so on Linux the embedded bytes become an
//! anonymous file read at `/proc/self/fd/N`: nothing on disk, and nothing a
//! confined app needs a folder for.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;

use gtk::pango;
use gtk::prelude::*;

/// `@phosphor-icons/web` 2.1.1, `src/fill/`, MIT: see the GPUI renderer's
/// `fonts/Phosphor-LICENSE`.
const PHOSPHOR_FILL: &[u8] = include_bytes!("../../tessela-gpui/fonts/Phosphor-Fill.ttf");

/// Names fontconfig resolves to a real family: never missing.
const GENERIC: &[&str] =
    &["sans", "sans-serif", "serif", "monospace", "mono", "system-ui", "cursive", "fantasy", "emoji"];

thread_local! {
    static MAP: RefCell<Option<pango::FontMap>> = const { RefCell::new(None) };
    static SEEN: RefCell<HashSet<String>> = RefCell::default();
}

/// Add the icon font to the font map GTK draws with. After `gtk::init`,
/// before the first window.
pub(crate) fn load() {
    let map = gtk::Label::new(None).pango_context().font_map();
    let Some(map) = map else { return };
    match file().and_then(|path| map.add_font_file(&path).map_err(std::io::Error::other)) {
        Ok(()) => log::debug!("gtk: icon font loaded"),
        Err(e) => log::warn!("the icon font did not load, so icons show as empty boxes: {e}"),
    }
    MAP.with(|m| *m.borrow_mut() = Some(map));
}

/// The font's bytes as a file Pango can open.
#[cfg(target_os = "linux")]
fn file() -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::fd::{FromRawFd as _, IntoRawFd as _};
    // SAFETY: a valid C string and flags; the fd is checked, then owned.
    let fd = unsafe { libc::memfd_create(c"tessela-phosphor-fill".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a fresh fd nothing else owns.
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(PHOSPHOR_FILL)?;
    // Open for the process's life: Pango reopens the path when it draws.
    let fd = f.into_raw_fd();
    Ok(PathBuf::from(format!("/proc/self/fd/{fd}")))
}

/// Elsewhere (a Mac, in development): a file in the temporary folder.
#[cfg(not(target_os = "linux"))]
fn file() -> std::io::Result<PathBuf> {
    let path = std::env::temp_dir().join("tessela-Phosphor-Fill.ttf");
    if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(PHOSPHOR_FILL.len() as u64) {
        std::fs::write(&path, PHOSPHOR_FILL)?;
    }
    Ok(path)
}

/// A font that isn't there is replaced without a word, and an icon font's
/// glyphs turn into empty boxes: say it, once for each font. A generic name
/// (`monospace`) is fontconfig's to resolve, so it is never missing.
pub(crate) fn check(font: &str) {
    if !SEEN.with(|s| s.borrow_mut().insert(font.to_string())) {
        return;
    }
    if GENERIC.iter().any(|g| g.eq_ignore_ascii_case(font)) {
        return;
    }
    let installed = MAP.with(|m| {
        m.borrow().as_ref().is_none_or(|map| {
            map.list_families().iter().any(|f| f.name().eq_ignore_ascii_case(font))
        })
    });
    if !installed {
        log::warn!(
            "font \"{font}\" is not installed: what asks for it falls back to another font, and icons show as empty boxes"
        );
    }
}

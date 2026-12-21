//! Images: what an `Image`'s `src` is on disk, and its texture.
//!
//! The host's resolver maps `src` (a project file, `icon:name`, a path) to a
//! file, as for the GPUI renderer. A raster file is loaded once; an SVG is
//! rendered with resvg straight to the device pixels it covers, centered in
//! its square (the GPUI renderer's `svg.rs`), so a big logo drawn small is
//! not a scaled-down bitmap.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gtk::{gdk, glib};
use resvg::{tiny_skia, usvg};

use crate::ImageResolver;

thread_local! {
    static RESOLVER: RefCell<Option<ImageResolver>> = const { RefCell::new(None) };
    /// By file, and for an SVG its side in device pixels; `None` remembers
    /// a failure.
    static CACHE: RefCell<HashMap<(PathBuf, u32), Option<gdk::Texture>>> = RefCell::default();
}

/// The host's resolver, for this (the UI) thread.
pub(crate) fn set(resolver: ImageResolver) {
    RESOLVER.with(|r| *r.borrow_mut() = Some(resolver));
}

pub(crate) fn resolve(src: &str) -> Option<PathBuf> {
    RESOLVER.with(|r| r.borrow().as_ref().and_then(|f| f(src)))
}

pub(crate) fn is_svg(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// The texture of `path`; an SVG rendered into a `side`×`side` square.
pub(crate) fn texture(path: &Path, side: u32) -> Option<gdk::Texture> {
    let svg = is_svg(path);
    let key = (path.to_path_buf(), if svg { side.clamp(1, 2048) } else { 0 });
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let loaded = if svg {
        rasterize(path, key.1)
    } else {
        gdk::Texture::from_filename(path).map_err(anyhow::Error::from)
    };
    let texture = loaded.inspect_err(|e| log::warn!("image {}: {e}", path.display())).ok();
    CACHE.with(|c| c.borrow_mut().insert(key, texture.clone()));
    texture
}

fn rasterize(path: &Path, side: u32) -> anyhow::Result<gdk::Texture> {
    let data = std::fs::read(path)?;
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default())?;
    let size = tree.size();
    let scale = side as f32 / size.width().max(size.height());
    let (dx, dy) = (
        (side as f32 - size.width() * scale) / 2.0,
        (side as f32 - size.height() * scale) / 2.0,
    );
    let mut pixmap = tiny_skia::Pixmap::new(side, side).ok_or(usvg::Error::InvalidSize)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy),
        &mut pixmap.as_mut(),
    );
    let bytes = glib::Bytes::from_owned(pixmap.take());
    let texture = gdk::MemoryTexture::new(
        side as i32,
        side as i32,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &bytes,
        side as usize * 4,
    );
    Ok(texture.into())
}

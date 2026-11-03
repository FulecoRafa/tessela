//! Image sources for renderers: what `<Image src=...>` may show.
//!
//! - `asset:<path>` — a file of the project (inside its root);
//! - `icon:<name>` — an icon of the desktop's theme;
//! - `file:<absolute path>` — what modules hand out (app icons, tray icons,
//!   album covers): only under the icon/pixmap directories, the image cache,
//!   the user's cache (`$XDG_CACHE_HOME`, where plugins save covers), the
//!   temporary directory and the project.
//!
//! `file:` paths are checked lexically first (absolute, no `..`, under an
//! allowed root, an image extension). Under the icon directories that is all:
//! on NixOS every icon is a symlink into some package in /nix/store, so
//! canonical paths never stay under the theme directory. The others are where
//! apps write, so a link there could name any file: what it really is must be
//! an image under one of those roots too. A guest cannot read pixels back, so
//! the worst a forged path does is show another image file on screen.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::icons::IconTheme;

const IMAGE_EXTENSIONS: &[&str] = &["png", "svg", "jpg", "jpeg", "gif", "webp", "bmp", "xpm"];

/// Where modules write images they produce (tray pixmaps, menu icons).
pub fn cache_dir() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    PathBuf::from(runtime).join("tessela").join("images")
}

/// `$XDG_CACHE_HOME`, else `~/.cache` (`~/Library/Caches` on macOS).
fn user_cache_dir() -> Option<PathBuf> {
    let home = if cfg!(target_os = "macos") { "Library/Caches" } else { ".cache" };
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(home)))
}

fn clean(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir))
}

fn has_image_extension(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

pub struct Images {
    project: Option<PathBuf>,
    icons: Arc<IconTheme>,
    /// The icon directories, whose links are trusted to go anywhere.
    icon_roots: Vec<PathBuf>,
    /// What may hold a file someone else wrote, as given and as it really is.
    written_roots: Vec<PathBuf>,
    cache: Mutex<HashMap<String, Option<PathBuf>>>,
}

impl Images {
    pub fn new(project: Option<PathBuf>, icons: Arc<IconTheme>) -> Self {
        let icon_roots = icons.roots();
        let mut written_roots = vec![cache_dir(), std::env::temp_dir()];
        if let Some(p) = &project {
            written_roots.push(p.clone());
        }
        // MPRIS covers usually come from the browser's or player's cache, or
        // a plugin's (a downloaded or extension-less cover saved as an image).
        written_roots.extend(user_cache_dir());
        Self {
            project: project.map(|p| p.canonicalize().unwrap_or(p)),
            icons,
            icon_roots,
            written_roots,
            cache: Mutex::default(),
        }
    }

    fn file_allowed(&self, p: &Path) -> bool {
        clean(p)
            && has_image_extension(p)
            && self.icon_roots.iter().chain(&self.written_roots).any(|r| p.starts_with(r))
    }

    /// The file a `file:` source draws, if it may. Taken from a written root,
    /// that is the file it really is and not the link, which could be pointed
    /// elsewhere after this check.
    fn file_source(&self, p: &Path) -> Option<PathBuf> {
        if !self.file_allowed(p) || !p.is_file() {
            return None;
        }
        if self.icon_roots.iter().any(|r| p.starts_with(r)) {
            return Some(p.to_path_buf());
        }
        let real = p.canonicalize().ok()?;
        // A root may itself be behind a link: /tmp on a Mac, a runtime dir elsewhere.
        let inside = self.written_roots.iter().any(|r| r.canonicalize().is_ok_and(|r| real.starts_with(r)));
        (inside && has_image_extension(&real)).then_some(real)
    }

    /// The file to draw for `src`, or `None` (the renderer shows nothing).
    pub fn resolve(&self, src: &str) -> Option<PathBuf> {
        if let Some(hit) = self.cache.lock().unwrap().get(src) {
            return hit.clone();
        }
        let hit = if let Some(rel) = src.strip_prefix("asset:") {
            self.project.as_ref().and_then(|root| {
                let p = root.join(rel).canonicalize().ok()?;
                p.starts_with(root).then_some(p)
            })
        } else if let Some(name) = src.strip_prefix("icon:") {
            self.icons.lookup(name)
        } else {
            self.file_source(Path::new(src.strip_prefix("file:").unwrap_or(src)))
        };
        if hit.is_none() {
            log::debug!("images: nothing to show for {src}");
        }
        // A missing file may appear soon (a player writes the cover after
        // announcing it), so `file:` misses are not cached.
        if hit.is_some() || !src.starts_with("file:") {
            self.cache
                .lock()
                .unwrap()
                .insert(src.to_string(), hit.clone());
        }
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_sources_stay_under_allowed_roots() {
        let icons = Arc::new(IconTheme::system());
        let images = Images::new(None, icons);
        let cache = cache_dir();
        assert!(images.file_allowed(&cache.join("a.png")));
        assert!(!images.file_allowed(&cache.join("../../etc/a.png")));
        assert!(!images.file_allowed(Path::new("/etc/shadow")));
        assert!(!images.file_allowed(&cache.join("notes.txt")));
        assert!(!images.file_allowed(Path::new("relative.png")));
        if let Some(user) = user_cache_dir() {
            let art = user.join("tessela/adwaita-shell/art");
            assert!(images.file_allowed(&art.join("0a1b.jpg")));
            assert!(!images.file_allowed(&art.join("../../../../.ssh/id.png")));
            assert!(
                !images.file_allowed(&art.join("cover")),
                "needs an image extension"
            );
        }
    }

    /// In a folder a guest can write to, a link with the right name does not
    /// make what it points at an image of that folder.
    #[test]
    fn a_link_where_someone_can_write_stays_where_it_is_allowed() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("tessela-images-{}", std::process::id()));
        let (project, elsewhere) = (dir.join("project"), dir.join("elsewhere"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut images = Images::new(Some(project.clone()), Arc::new(IconTheme::system()));
        // This folder itself is under the temporary directory, which is a root:
        // the only way to tell its inside from its outside here.
        images.written_roots = vec![project.clone()];
        let real = project.canonicalize().unwrap();

        std::fs::write(project.join("cover.png"), "").unwrap();
        let own = format!("file:{}", project.join("cover.png").display());
        assert_eq!(images.resolve(&own), Some(real.join("cover.png")));

        symlink(project.join("cover.png"), project.join("same.png")).unwrap();
        let same = format!("file:{}", project.join("same.png").display());
        assert_eq!(images.resolve(&same), Some(real.join("cover.png")), "inside, a link is fine");

        std::fs::write(elsewhere.join("secret.png"), "").unwrap();
        symlink(elsewhere.join("secret.png"), project.join("out.png")).unwrap();
        assert_eq!(images.resolve(&format!("file:{}", project.join("out.png").display())), None);

        std::fs::write(project.join("notes.txt"), "").unwrap();
        symlink(project.join("notes.txt"), project.join("notes.png")).unwrap();
        assert_eq!(images.resolve(&format!("file:{}", project.join("notes.png").display())), None, "what it really is counts");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On NixOS every icon is a link out of its theme, and that has to keep working.
    #[test]
    fn a_link_among_the_icons_may_go_anywhere() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("tessela-icons-{}", std::process::id()));
        let (theme, store) = (dir.join("theme"), dir.join("store"));
        std::fs::create_dir_all(&theme).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("pkg.svg"), "").unwrap();
        symlink(store.join("pkg.svg"), theme.join("app.svg")).unwrap();
        let mut images = Images::new(None, Arc::new(IconTheme::system()));
        images.icon_roots = vec![theme.clone()];
        images.written_roots.clear();
        let src = format!("file:{}", theme.join("app.svg").display());
        assert_eq!(images.resolve(&src), Some(theme.join("app.svg")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

//! `files`: the folders of the user, their contents, opening a file.
//!
//! What a listing may reach is not decided here yet: a guest is limited by
//! its `provider:files` capability, and an operating system refusal comes
//! back as `denied`. Per-folder permissions belong to the broker (docs/adr/0024).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tessela_service::{Service, unblock};

#[derive(Serialize, Clone, PartialEq)]
struct Place {
    title: String,
    icon: &'static str,
    path: String,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    path: String,
    dir: bool,
    size: u64,
    /// Epoch milliseconds.
    modified: u64,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Listing {
    Denied,
    Error { message: String },
    Ready { path: String, entries: Vec<Entry> },
}

#[derive(Deserialize)]
struct PathArg {
    path: String,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

fn places() -> Vec<Place> {
    let home = home();
    let mut out = vec![Place {
        title: "Início".into(),
        icon: "house",
        path: home.to_string_lossy().into_owned(),
    }];
    let known = [
        ("Documentos", "file-text", "Documents"),
        ("Downloads", "download-simple", "Downloads"),
        ("Imagens", "image", "Pictures"),
        ("Música", "music-note", "Music"),
        ("Vídeos", "video", "Videos"),
    ];
    out.extend(known.iter().filter_map(|(title, icon, dir)| {
        let path = home.join(dir);
        path.is_dir().then(|| Place {
            title: (*title).into(),
            icon,
            path: path.to_string_lossy().into_owned(),
        })
    }));
    out
}

/// Folders first, by name; hidden entries are left out.
fn list(path: &Path) -> Listing {
    let read = match std::fs::read_dir(path) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Listing::Denied,
        Err(e) => return Listing::Error { message: e.to_string() },
    };
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            // Through symlinks, so a link to a folder opens like a folder.
            let meta = std::fs::metadata(e.path()).ok()?;
            let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some(Entry {
                name,
                path: e.path().to_string_lossy().into_owned(),
                dir: meta.is_dir(),
                size: meta.len(),
                modified: modified.as_millis() as u64,
            })
        })
        .collect();
    entries.sort_by_key(|e| (!e.dir, e.name.to_lowercase()));
    Listing::Ready { path: path.to_string_lossy().into_owned(), entries }
}

fn open(path: &Path) -> std::io::Result<()> {
    // Absolute: never read as an option of the opener, or as a URL.
    if !path.is_absolute() {
        return Err(std::io::Error::other("not an absolute path"));
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(opener)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("files");
    let _places = svc.topic("places", places());
    svc.method("list", |a: PathArg| async move {
        Ok(unblock(move || list(&expand(&a.path))).await)
    });
    svc.method_sync("open", |a: PathArg| {
        open(&expand(&a.path))?;
        Ok(())
    });
    svc.run(std::future::pending())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_and_hidden_entries_stay_out() {
        let dir = std::env::temp_dir().join(format!("tessela-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("z-folder")).unwrap();
        std::fs::write(dir.join("a-file"), "hi").unwrap();
        std::fs::write(dir.join(".hidden"), "").unwrap();
        let Listing::Ready { entries, .. } = list(&dir) else { panic!("not ready") };
        let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
        assert_eq!(names[0].0, "z-folder");
        assert_eq!(names[1], ("a-file", false, 2));
        assert_eq!(names.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_folder_is_an_error_and_the_tilde_is_home() {
        assert!(matches!(list(Path::new("/no/such/folder")), Listing::Error { .. }));
        assert_eq!(expand("~"), home());
        assert_eq!(expand("~/x"), home().join("x"));
        assert_eq!(expand("/x"), PathBuf::from("/x"));
    }
}

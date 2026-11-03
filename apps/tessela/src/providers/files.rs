//! `files`: the folders of the user, their contents, opening a file.
//!
//! Every path goes through `files.read`, decided by the broker for the folder
//! it really resolves to (docs/adr/0024). `pick` is the way that asks nothing:
//! the user chose in the system's own dialog, and the app gets only that.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela_service::{Error, Service, Timer, unblock};

use crate::broker;

const READ: &str = "files.read";
const READ_TITLE: &str = "Ler seus arquivos";
const MAX_RECENT: usize = 20;
const RECENT_POLL: Duration = Duration::from_secs(2);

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

/// What a permission is asked about: where the path really goes, so a link
/// cannot lead out of a granted folder. A path that does not resolve asks as
/// it is, so that a missing file answers no more than a forbidden one.
fn scope(path: &Path) -> String {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).to_string_lossy().into_owned()
}

fn may_read(method: &str, path: &Path) -> bool {
    broker::allowed("files", method, READ, READ_TITLE, &scope(path))
}

/// The system's folder chooser, on the desktop of the user.
fn choose_folder() -> std::io::Result<Option<String>> {
    let mut c = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("osascript");
        c.args(["-e", "POSIX path of (choose folder)"]);
        c
    } else {
        let mut c = std::process::Command::new("zenity");
        c.args(["--file-selection", "--directory"]);
        c
    };
    let out = c.stdin(std::process::Stdio::null()).output()?;
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((out.status.success() && !chosen.is_empty()).then_some(chosen))
}

/// `~/.local/state/tessela/<app>/files-recent.json`: per app, and read back
/// from disk because a widget of the app runs this provider in its own process.
fn recent_file() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"));
    let app = std::env::var("TESSELA_APP").unwrap_or_else(|_| "unknown".into());
    state.join("tessela").join(app).join("files-recent.json")
}

fn read_recent(file: &Path) -> Vec<String> {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Most recent first; replaced whole, so a reader never sees half of it.
fn remember(file: &Path, path: &str) -> std::io::Result<Vec<String>> {
    let mut all = read_recent(file);
    all.retain(|p| p != path);
    all.insert(0, path.to_string());
    all.truncate(MAX_RECENT);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&all)?)?;
    std::fs::rename(tmp, file)?;
    Ok(all)
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("files");
    let _places = svc.topic("places", places());
    let file = recent_file();
    let recent = svc.topic("recent", read_recent(&file));
    let seen = recent.clone();
    let opened = file.clone();
    svc.method("list", move |a: PathArg| {
        let (seen, opened) = (seen.clone(), opened.clone());
        async move {
            let l = unblock(move || {
                let path = expand(&a.path);
                if may_read("list", &path) { list(&path) } else { Listing::Denied }
            })
            .await;
            if let Listing::Ready { path, .. } = &l {
                match remember(&opened, path) {
                    Ok(all) => {
                        seen.publish(all);
                    }
                    Err(e) => log::warn!("files: {e}"),
                }
            }
            Ok(l)
        }
    });
    svc.method("open", |a: PathArg| async move {
        unblock(move || {
            let path = expand(&a.path);
            if !may_read("open", &path) {
                return Err(Error::msg("denied"));
            }
            open(&path).map_err(|e| Error::msg(e.to_string()))
        })
        .await
    });
    svc.method("pick", |_: Value| async move {
        unblock(|| {
            let chosen = choose_folder().map_err(|e| Error::msg(e.to_string()))?;
            let Some(chosen) = chosen else { return Ok(Value::Null) };
            broker::grant("files", READ, &scope(Path::new(&chosen))).map_err(Error::msg)?;
            Ok(Value::String(chosen))
        })
        .await
    });
    svc.run(async move {
        loop {
            Timer::after(RECENT_POLL).await;
            recent.publish(read_recent(&file));
        }
    })?;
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
    fn recent_folders_move_to_the_front_without_repeating() {
        let dir = std::env::temp_dir().join(format!("tessela-recent-{}", std::process::id()));
        let file = dir.join("deep/recent.json");
        remember(&file, "/a").unwrap();
        remember(&file, "/b").unwrap();
        assert_eq!(remember(&file, "/a").unwrap(), ["/a", "/b"]);
        assert_eq!(read_recent(&file), ["/a", "/b"]);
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

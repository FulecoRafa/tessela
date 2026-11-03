//! `files`: the folders of the user, their contents, opening a file.
//!
//! Every path goes through `files.read`, decided by the broker for the folder
//! it really resolves to (docs/adr/0024). `pick` is the way that asks nothing:
//! the user chose in the system's own dialog, and the app gets only that.
//! Opening a program is not reading it: that also asks `files.launch`, per file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela_service::{Error, Service, Timer, unblock};

use crate::broker;

const READ: &str = "files.read";
const READ_TITLE: &str = "Ler seus arquivos";
const LAUNCH: &str = "files.launch";
const LAUNCH_TITLE: &str = "Abrir programas";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE), (LAUNCH, LAUNCH_TITLE)];
const NO_CHOOSER: &str = "Este sistema não tem um seletor de pastas: instale xdg-desktop-portal ou zenity";
const MAX_RECENT: usize = 20;
const RECENT_POLL: Duration = Duration::from_secs(2);
/// What the system's opener runs, installs or follows rather than shows.
const LAUNCHERS: &[&str] = &[
    "action", "app", "appimage", "applescript", "bash", "bat", "bin", "cmd", "command", "csh", "deb", "desktop", "dmg", "exe", "fileloc",
    "fish", "flatpak", "flatpakref", "inetloc", "iso", "jar", "ksh", "mobileconfig", "mpkg", "msi", "osax", "pkg", "pl", "prefpane",
    "ps1", "py", "rb", "rpm", "run", "scpt", "scptd", "sh", "snap", "terminal", "tool", "url", "webloc", "workflow", "zsh",
];
/// The same by how a file starts, whatever it is called: a script, ELF, Mach-O, a `.desktop`.
const LAUNCHER_MAGIC: &[&[u8]] = &[
    b"#!",
    b"\x7fELF",
    b"\xfe\xed\xfa\xce",
    b"\xfe\xed\xfa\xcf",
    b"\xce\xfa\xed\xfe",
    b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
    b"[Desktop Entry]",
];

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
struct Listing {
    path: String,
    entries: Vec<Entry>,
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

/// A call's error for what the system answered, with the system's words after
/// the `:` for whoever looks at the calls. What comes first is what an app reads
/// (`@tessela/kit/lib/failure`). The system refusing is a refusal, and not the
/// person's: nothing they can release in Settings changes it.
fn failure(e: &std::io::Error) -> String {
    use std::io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    let kind = match e.kind() {
        PermissionDenied => "denied/system",
        NotFound => "missing",
        NotADirectory => "not-a-folder",
        _ => "failed",
    };
    format!("{kind}: {e}")
}

/// Folders first, by name; hidden entries are left out. Reads `real`, what the
/// permission was asked about, and answers in the path the app knows it by.
fn list(real: &Path, shown: &Path) -> Result<Listing, String> {
    let read = std::fs::read_dir(real).map_err(|e| failure(&e))?;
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
                path: shown.join(&name).to_string_lossy().into_owned(),
                name,
                dir: meta.is_dir(),
                size: meta.len(),
                modified: modified.as_millis() as u64,
            })
        })
        .collect();
    entries.sort_by_key(|e| (!e.dir, e.name.to_lowercase()));
    Ok(Listing { path: shown.to_string_lossy().into_owned(), entries })
}

fn open(path: &Path) -> std::io::Result<()> {
    // Absolute: never read as an option of the opener, or as a URL.
    if !path.is_absolute() {
        return Err(std::io::Error::other("not an absolute path"));
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut c = std::process::Command::new(opener);
    c.arg(path).env_remove("TESSELA_APP").stdin(std::process::Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        // What opens is the user's: stopping this provider signals its whole
        // process group, and on Linux the handler stays in the opener's.
        c.process_group(0);
    }
    broker::reap(c.spawn()?, opener);
    Ok(())
}

/// What a permission is asked about, and then what is acted on: where the path
/// really goes, so a link cannot lead out of a granted folder, nor change between
/// the question and the act. A path that does not resolve asks as it is, so that
/// a missing file answers no more than a forbidden one.
fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// A refusal is the call's error, as a gate's is, and not a listing that came out
/// fine: what looks at the calls sees what happened, and an app reads one kind of no.
fn may_read(method: &str, real: &Path) -> Result<(), String> {
    broker::allowed("files", method, READ, READ_TITLE, &real.to_string_lossy()).map_err(|denial| denial.error(READ))
}

/// Whether the system's opener would run this instead of showing it. Asks the
/// file itself too, so that a program does not pass for a document by its name.
fn launches(path: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let named = path.extension().and_then(|e| e.to_str()).is_some_and(|e| LAUNCHERS.contains(&e.to_ascii_lowercase().as_str()));
    match std::fs::metadata(path) {
        _ if named => true,
        Ok(meta) if meta.is_file() => {
            let mut start = [0u8; 16];
            let read = std::fs::File::open(path).and_then(|mut f| f.read(&mut start)).unwrap_or(0);
            meta.permissions().mode() & 0o111 != 0 || LAUNCHER_MAGIC.iter().any(|m| start[..read].starts_with(m))
        }
        _ => false,
    }
}

/// The system's folder chooser, on the desktop of the user.
fn choose_folder() -> Result<Option<String>, String> {
    let mut c = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("osascript");
        c.args(["-e", "POSIX path of (choose folder)"]);
        c
    } else {
        match tessela::desktop::choose_folder("Escolher pasta") {
            Ok(chosen) => return Ok(chosen.map(|p| p.to_string_lossy().into_owned())),
            Err(e) => log::info!("files: no folder chooser in the portal ({e}); trying zenity"),
        }
        let mut c = std::process::Command::new("zenity");
        c.args(["--file-selection", "--directory"]);
        c
    };
    let out = c.stdin(std::process::Stdio::null()).output().map_err(|e| {
        log::warn!("files: no folder chooser: {e}");
        NO_CHOOSER.to_string()
    })?;
    chooser_answer(&out, cfg!(target_os = "macos"))
}

/// What a chooser's end means. Cancelling is an answer, nothing was chosen; a
/// chooser that broke is not, and must not look like the user changed their mind.
/// zenity cancels with exit 1. osascript exits 1 for any error, and names this one.
fn chooser_answer(out: &std::process::Output, osascript: bool) -> Result<Option<String>, String> {
    let said = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(1) && (!osascript || said.contains("(-128)")) {
        return Ok(None);
    }
    if !out.status.success() {
        log::warn!("files: the folder chooser failed ({}): {}", out.status, said.trim());
        return Err(format!("O seletor de pastas falhou ({})", out.status));
    }
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((!chosen.is_empty()).then_some(chosen))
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
    // A folder left before its listing arrived was not visited, and it would
    // arrive last and go on top: an app that starts on a large folder and is
    // sent to another by an intent.
    let asked = Arc::new(AtomicU64::new(0));
    svc.method("list", move |a: PathArg| {
        let (seen, opened, asked) = (seen.clone(), opened.clone(), asked.clone());
        async move {
            let turn = asked.fetch_add(1, Ordering::SeqCst) + 1;
            let l = unblock(move || {
                let path = expand(&a.path);
                let real = resolved(&path);
                may_read("list", &real)?;
                list(&real, &path)
            })
            .await
            .map_err(Error::msg)?;
            if asked.load(Ordering::SeqCst) == turn {
                match remember(&opened, &l.path) {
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
            let real = resolved(&expand(&a.path));
            may_read("open", &real).map_err(Error::msg)?;
            if launches(&real) {
                broker::allowed("files", "open", LAUNCH, LAUNCH_TITLE, &real.to_string_lossy()).map_err(|denial| Error::msg(denial.error(LAUNCH)))?;
            }
            // What failed here is the opener. Not found means it, not the file.
            open(&real).map_err(|e| Error::msg(format!("cannot-open: {e}")))
        })
        .await
    });
    svc.method("pick", |_: Value| async move {
        unblock(|| {
            // Already written for the person.
            let chosen = choose_folder().map_err(|e| Error::msg(format!("say: {e}")))?;
            let Some(chosen) = chosen else { return Ok(Value::Null) };
            broker::grant("files", READ, &resolved(Path::new(&chosen)).to_string_lossy()).map_err(|e| {
                log::warn!("files: the chosen folder could not be granted: {e}");
                Error::msg(broker::Denial::Broker.error(READ))
            })?;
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
    fn a_chooser_that_fails_is_not_a_cancel() {
        // A stand-in for the chooser: prints, complains and exits as told.
        let ends = |script: &str, osascript: bool| {
            let out = std::process::Command::new("sh").args(["-c", script]).output().unwrap();
            chooser_answer(&out, osascript)
        };
        for osascript in [false, true] {
            assert_eq!(ends("echo /casa/pasta", osascript), Ok(Some("/casa/pasta".to_string())));
            assert_eq!(ends("exit 0", osascript), Ok(None), "nothing chosen");
            assert!(ends("echo /casa; exit 5", osascript).is_err());
        }
        // zenity: 1 is cancel, 5 the timeout, 255 its own error.
        assert_eq!(ends("exit 1", false), Ok(None));
        assert!(ends("exit 255", false).is_err());
        // osascript: 1 either way.
        assert_eq!(ends("echo 'execution error: User canceled. (-128)' >&2; exit 1", true), Ok(None));
        assert!(ends("echo 'execution error: boom (-2700)' >&2; exit 1", true).is_err());
    }

    #[test]
    fn folders_come_first_and_hidden_entries_stay_out() {
        let dir = std::env::temp_dir().join(format!("tessela-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("z-folder")).unwrap();
        std::fs::write(dir.join("a-file"), "hi").unwrap();
        std::fs::write(dir.join(".hidden"), "").unwrap();
        let Listing { entries, .. } = list(&dir, &dir).unwrap();
        let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect();
        assert_eq!(names[0].0, "z-folder");
        assert_eq!(names[1], ("a-file", false, 2));
        assert_eq!(names.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_listing_reads_the_real_folder_and_answers_in_the_known_path() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("tessela-link-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        std::fs::write(dir.join("real/a"), "").unwrap();
        std::fs::write(dir.join("other/b"), "").unwrap();
        symlink(dir.join("real"), dir.join("link")).unwrap();
        let link = dir.join("link");
        let real = resolved(&link);
        assert_eq!(real, dir.join("real").canonicalize().unwrap());
        // Swapped after the question: what was asked about is what gets read.
        std::fs::remove_file(&link).unwrap();
        symlink(dir.join("other"), &link).unwrap();
        let Listing { path, entries } = list(&real, &link).unwrap();
        assert_eq!(path, link.to_string_lossy());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, link.join("a").to_string_lossy());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_runs_is_told_from_what_shows() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tessela-launch-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Thing.app")).unwrap();
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let write = |name: &str, body: &[u8]| {
            std::fs::write(dir.join(name), body).unwrap();
            dir.join(name)
        };
        for shown in [write("notes.txt", b"hi"), write("photo.PNG", b"\x89PNG"), write("plain", b"hi"), dir.join("folder"), dir.join("missing")] {
            assert!(!launches(&shown), "{shown:?}");
        }
        let exec = write("prog", b"hi");
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        for program in [
            exec,
            dir.join("Thing.app"),
            write("run.SH", b"hi"),
            write("x.desktop", b"hi"),
            write("x.command", b"hi"),
            write("script", b"#!/bin/sh\n"),
            write("named.txt", b"\x7fELF"),
            write("entry", b"[Desktop Entry]\n"),
        ] {
            assert!(launches(&program), "{program:?}");
        }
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
    fn what_the_system_answers_is_told_apart_and_the_tilde_is_home() {
        use std::os::unix::fs::PermissionsExt;
        let error = |path: &Path| list(path, path).err().unwrap();
        let missing = Path::new("/no/such/folder");
        assert!(error(missing).starts_with("missing: "), "{}", error(missing));

        let dir = std::env::temp_dir().join(format!("tessela-failure-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a-file"), "").unwrap();
        assert!(error(&dir.join("a-file")).starts_with("not-a-folder: "), "{}", error(&dir.join("a-file")));
        std::fs::create_dir_all(dir.join("closed")).unwrap();
        std::fs::set_permissions(dir.join("closed"), std::fs::Permissions::from_mode(0o000)).unwrap();
        // As root nothing is closed.
        if std::fs::read_dir(dir.join("closed")).is_err() {
            assert!(error(&dir.join("closed")).starts_with("denied/system: "), "{}", error(&dir.join("closed")));
        }
        std::fs::set_permissions(dir.join("closed"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();

        assert_eq!(expand("~"), home());
        assert_eq!(expand("~/x"), home().join("x"));
        assert_eq!(expand("/x"), PathBuf::from("/x"));
    }
}

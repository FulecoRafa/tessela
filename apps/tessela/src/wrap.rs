//! `tessela wrap`: a sidecar (docs/adr/0035) written from what is installed,
//! for the user to complete. `tessela unwrap` takes it away.
//!
//! ```text
//! tessela wrap <desktop-id | flatpak-id | program | path.AppImage> [--name NAME] [--shadow-desktop]
//! tessela unwrap <name>
//! ```
//!
//! A desktop entry becomes `[native] desktop`, or `flatpak` when it is the
//! one a Flatpak exports. An AppImage is found by the entry its integrator
//! (Gear Lever, AppImageLauncher) wrote, and a program in `PATH` becomes
//! `[native] command`. The entry's actions, types and schemes are not copied:
//! a sidecar for an entry offers them already (providers/registry.rs). What
//! may be added is written as comments.
//!
//! `--shadow-desktop` also writes a copy of the entry in
//! `~/.local/share/applications/`, marked `X-Tessela-Sidecar`, whose `Exec`
//! is `tessela open`: other launchers then start the app in its scope too.
//! Nothing else rewrites the user's entries, and `unwrap` removes only a
//! copy with that mark.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use tessela::desktop::{DesktopEntry, exec_argv, find_program};

use crate::project::{Project, data_home, valid_name};

const USAGE: &str = "tessela wrap <desktop-id | flatpak-id | program | path.AppImage> [--name NAME] [--shadow-desktop]";
const MARK: &str = "X-Tessela-Sidecar";

#[derive(Debug)]
enum Target {
    Entry(DesktopEntry),
    Program(String),
}

pub fn wrap(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let (mut what, mut name, mut shadow) = (None, None, false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--name" => name = Some(args.next().context("--name NAME: what the sidecar is called")?),
            "--shadow-desktop" => shadow = true,
            _ if a.starts_with("--") => bail!("no option {a}: {USAGE}"),
            _ if what.is_none() => what = Some(a),
            _ => bail!("one app at a time: {USAGE}"),
        }
    }
    let what = what.context(USAGE)?;
    let target = find(&what, &tessela::desktop::scan())?;
    let installed = Project::installed();
    let name = match name {
        Some(n) => n,
        None => slug(match &target {
            Target::Entry(e) => &e.name,
            Target::Program(p) => p,
        }),
    };
    anyhow::ensure!(valid_name(&name), "'{name}' is not a name: [a-zA-Z0-9_-], or say one with --name");
    if let Some(p) = installed.iter().find(|p| p.name == name) {
        bail!("there is an app called {name} already, in {}: say another with --name", p.root.display());
    }
    if let Target::Entry(e) = &target
        && let Some(p) = installed.iter().find(|p| p.wrapped_entry() == Some(e.id.as_str()))
    {
        bail!("{} is the sidecar of {} already, in {}", p.name, e.id, p.root.display());
    }
    let entry = match (&target, shadow) {
        (Target::Entry(e), _) => Some(e),
        (Target::Program(p), true) => bail!("{p} has no desktop entry to copy: --shadow-desktop is for an app with one"),
        (Target::Program(_), false) => None,
    };
    let shadow_at = match (entry, shadow) {
        (Some(e), true) => Some(shadow_path(e).context("no home folder to write the copy in")?),
        _ => None,
    };
    if let Some(at) = &shadow_at {
        free_for_shadow(at, &name)?;
    }

    let dir = Project::user_dir().context("no home folder to write the sidecar in")?.join(&name);
    anyhow::ensure!(!dir.exists(), "{} is there already", dir.display());
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let manifest = dir.join("tessela.toml");
    std::fs::write(&manifest, manifest_text(&name, &target, shadow_at.as_deref()))?;
    if let Err(e) = Project::load(&dir) {
        let _ = std::fs::remove_file(&manifest);
        let _ = std::fs::remove_dir(&dir);
        return Err(e.context("the sidecar written does not load: this is a bug in tessela wrap"));
    }
    println!("{name}: {}", manifest.display());
    if let (Some(e), Some(at)) = (entry, &shadow_at) {
        write_shadow(e, &name, at)?;
        println!("  and a copy of {} in {}, for other launchers", e.id, at.display());
    }
    println!("  open it with: tessela open {name}");
    println!("  complete it there: its comments say what a sidecar may add (docs/adr/0035)");
    Ok(())
}

pub fn unwrap(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let name = args.next().context("which sidecar? tessela unwrap <name>")?;
    let app = Project::installed().into_iter().find(|p| p.name == name).with_context(|| format!("no installed app is called '{name}'"))?;
    let mine = Project::user_dir().and_then(|d| d.canonicalize().ok());
    let root = app.root.canonicalize().unwrap_or_else(|_| app.root.clone());
    anyhow::ensure!(
        mine.as_ref().is_some_and(|m| root.parent() == Some(m.as_path())),
        "{name} is in {}, which is not among your own ({}): it came with the system or a package",
        root.display(),
        mine.map_or("~/.local/share/tessela/apps".into(), |m| m.display().to_string())
    );
    if let Some(at) = app.wrapped_entry().and_then(shadow_path_of)
        && shadow_of(&at).as_deref() == Some(name.as_str())
    {
        std::fs::remove_file(&at).with_context(|| format!("removing {}", at.display()))?;
        refresh_desktop_database(at.parent().unwrap_or(&at));
        println!("removed {}", at.display());
    }
    std::fs::remove_file(root.join("tessela.toml")).with_context(|| format!("removing {}", root.join("tessela.toml").display()))?;
    if std::fs::remove_dir(&root).is_ok() {
        println!("removed {}", root.display());
    } else {
        println!("removed {}/tessela.toml; the rest of {} is yours, and stays", root.display(), root.display());
    }
    Ok(())
}

/// What `what` names: an entry by id, an AppImage by the entry that starts
/// it, a program in `PATH`.
fn find(what: &str, scanned: &[DesktopEntry]) -> anyhow::Result<Target> {
    // A copy an earlier wrap left stands for the app's own entry, beneath it.
    let entries: Vec<DesktopEntry> = scanned
        .iter()
        .filter_map(|e| if e.sidecar.is_empty() { Some(e.clone()) } else { tessela::desktop::original(&e.id) })
        .collect();
    if what.contains('/') {
        let path = Path::new(what).canonicalize().with_context(|| format!("{what} does not exist"))?;
        let starts = |e: &&DesktopEntry| {
            exec_argv(&e.exec).first().is_some_and(|p| Path::new(p).canonicalize().is_ok_and(|p| p == path))
        };
        return match entries.iter().find(starts) {
            Some(e) => Ok(Target::Entry(e.clone())),
            None => bail!(
                "nothing in the desktop's entries starts {}. Integrate it first (Gear Lever and AppImageLauncher write an entry), then wrap that",
                path.display()
            ),
        };
    }
    let id = what.strip_suffix(".desktop").unwrap_or(what);
    let exact = entries.iter().find(|e| e.id == id).or_else(|| entries.iter().find(|e| e.id.eq_ignore_ascii_case(id)));
    if let Some(e) = exact {
        return Ok(Target::Entry(e.clone()));
    }
    if let Some(copy) = scanned.iter().find(|e| e.id.eq_ignore_ascii_case(id)) {
        bail!("{} is only a copy that starts {}, not the app's own entry", copy.id, copy.sidecar);
    }
    if find_program(what).is_some() {
        return Ok(Target::Program(what.to_string()));
    }
    // `Viewer` for `org.example.Viewer`, or what the app is called, when only
    // one entry answers to it.
    let last = |e: &&DesktopEntry| {
        e.id.rsplit('.').next().is_some_and(|l| l.eq_ignore_ascii_case(id)) || e.name.eq_ignore_ascii_case(what)
    };
    let named: Vec<&DesktopEntry> = entries.iter().filter(last).collect();
    if let [e] = named[..] {
        return Ok(Target::Entry(e.clone()));
    }
    let lower = what.to_lowercase();
    let near: Vec<&str> = if named.is_empty() {
        entries
            .iter()
            .filter(|e| e.name.to_lowercase().contains(&lower) || e.id.to_lowercase().contains(&lower))
            .map(|e| e.id.as_str())
            .take(5)
            .collect()
    } else {
        named.iter().map(|e| e.id.as_str()).collect()
    };
    let hint = if near.is_empty() { String::new() } else { format!(". Perhaps: {}", near.join(", ")) };
    bail!("no desktop entry has the id '{what}', and no program in PATH has that name{hint}")
}

/// The Flatpak an entry runs, when it is the one that Flatpak exports
/// (`flatpak run … <id> …`, the entry's id): a sidecar for it says `flatpak`.
fn flatpak_of(e: &DesktopEntry) -> Option<&str> {
    let argv = exec_argv(&e.exec);
    let program = Path::new(argv.first()?).file_name()?;
    if program != "flatpak" {
        return None;
    }
    let run = argv.iter().position(|a| a == "run")?;
    let id = argv[run + 1..].iter().find(|a| !a.starts_with('-') && !a.starts_with("@@"))?;
    (*id == e.id).then_some(e.id.as_str())
}

/// A name from what the app is called: `Telegram Desktop` → `telegram-desktop`.
fn slug(from: &str) -> String {
    let mut out = String::new();
    for c in from.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// A TOML string.
fn quoted(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// A valid project id (`org.example.App`), or nothing.
fn as_id(id: &str) -> Option<&str> {
    (id.split('.').count() >= 3 && id.split('.').all(valid_name)).then_some(id)
}

fn manifest_text(name: &str, target: &Target, shadow: Option<&Path>) -> String {
    let mut t = String::new();
    let line = |t: &mut String, s: &str| {
        t.push_str(s);
        t.push('\n');
    };
    match target {
        Target::Entry(e) => {
            let _ = writeln!(t, "# Sidecar of {}, written by `tessela wrap` from {}.", e.name, e.path.display());
            line(&mut t, "# What a sidecar may say: docs/adr/0035-sidecars-e-catalogo.md.");
            let _ = writeln!(t, "name = {}", quoted(name));
            if let Some(id) = as_id(&e.id) {
                let _ = writeln!(t, "id = {}", quoted(id));
            }
            line(&mut t, "# trust = \"trusted\"   # for a widget or intent that runs a program of yours");
            line(&mut t, "");
            line(&mut t, "[native]");
            match flatpak_of(e) {
                Some(id) => _ = writeln!(t, "flatpak = {}", quoted(id)),
                None => _ = writeln!(t, "desktop = {}", quoted(&e.id)),
            }
            if let Some(at) = shadow {
                let _ = writeln!(t, "# A copy of its entry, {}, starts it through Tessela", at.display());
                let _ = writeln!(t, "# for other launchers too; `tessela unwrap {name}` removes both.");
            }
            line(&mut t, "");
            let offered = offered(e);
            if !offered.is_empty() {
                line(&mut t, "# What its desktop entry offers, with nothing written here:");
                for o in offered {
                    let _ = writeln!(t, "#   {o}");
                }
                line(&mut t, "");
            }
            line(&mut t, "# An intent more, with no code: its params fill a URL the system opens.");
            line(&mut t, "# [[intents]]");
            line(&mut t, "# name = \"search\"");
            line(&mut t, "# title = \"Search\"");
            line(&mut t, "# params = { q = \"string\" }");
            line(&mut t, "# open = \"https://example.org/search?q={q}\"");
            line(&mut t, "");
            line(&mut t, "# A widget drawn by a template (count, list, progress, buttons, text):");
            line(&mut t, "# here, the count the app publishes as LauncherEntry, if it does.");
            line(&mut t, "# [[widgets]]");
            line(&mut t, "# name = \"unread\"");
            let _ = writeln!(t, "# title = {}", quoted(&e.name));
            line(&mut t, "# template = \"count\"");
            line(&mut t, "# source = { badge = true }");
        }
        Target::Program(p) => {
            let _ = writeln!(t, "# Sidecar of the program {p}, written by `tessela wrap`.");
            line(&mut t, "# What a sidecar may say: docs/adr/0035-sidecars-e-catalogo.md.");
            let _ = writeln!(t, "name = {}", quoted(name));
            line(&mut t, "# trust = \"trusted\"   # for a widget or intent that runs a program of yours");
            line(&mut t, "");
            line(&mut t, "[native]");
            let _ = writeln!(t, "command = {}", quoted(p));
            line(&mut t, "terminal = false   # true for a full-screen program (a TUI): it opens in a terminal");
            line(&mut t, "");
            line(&mut t, "# An intent with no code: its params are whole arguments (trusted apps).");
            line(&mut t, "# [[intents]]");
            line(&mut t, "# name = \"show\"");
            line(&mut t, "# title = \"Show\"");
            line(&mut t, "# params = { what = \"string\" }");
            let _ = writeln!(t, "# run = [{}, \"{{what}}\"]", quoted(p));
            line(&mut t, "");
            line(&mut t, "# A widget from what a command prints: JSON, or the format of xbar (trusted apps).");
            line(&mut t, "# [[widgets]]");
            line(&mut t, "# name = \"status\"");
            let _ = writeln!(t, "# title = {}", quoted(p));
            line(&mut t, "# template = \"text\"");
            let _ = writeln!(t, "# source = {{ command = [{}, \"--version\"], every = \"1h\" }}", quoted(p));
        }
    }
    t
}

/// The layer-1 intents of an entry, as a person reads them.
fn offered(e: &DesktopEntry) -> Vec<String> {
    let mut out: Vec<String> = e.actions.iter().map(|a| format!("action {}: {}", a.id, a.name)).collect();
    let (schemes, types): (Vec<&String>, Vec<&String>) = e.mime_types.iter().partition(|t| t.starts_with("x-scheme-handler/"));
    if !types.is_empty() {
        let shown: Vec<&str> = types.iter().take(6).map(|t| t.as_str()).collect();
        let more = if types.len() > 6 { format!(" and {} more", types.len() - 6) } else { String::new() };
        out.push(format!("open-file: {}{more}", shown.join(", ")));
    }
    if !schemes.is_empty() {
        let shown: Vec<String> = schemes.iter().map(|s| format!("{}:", &s["x-scheme-handler/".len()..])).collect();
        out.push(format!("open-url: {}", shown.join(" ")));
    }
    out
}

fn shadow_path_of(id: &str) -> Option<PathBuf> {
    Some(data_home()?.join("applications").join(format!("{id}.desktop")))
}

fn shadow_path(e: &DesktopEntry) -> Option<PathBuf> {
    shadow_path_of(&e.id)
}

/// The sidecar a copy at `at` starts, if it is one `wrap` wrote.
fn shadow_of(at: &Path) -> Option<String> {
    let text = std::fs::read_to_string(at).ok()?;
    let e = tessela::desktop::parse_entry("x", &text)?;
    (!e.sidecar.is_empty()).then_some(e.sidecar)
}

/// Nothing there, or a copy this sidecar's name wrote before. An entry of the
/// user's own is never overwritten.
fn free_for_shadow(at: &Path, name: &str) -> anyhow::Result<()> {
    if !at.exists() {
        return Ok(());
    }
    match shadow_of(at) {
        Some(s) if s == name => Ok(()),
        Some(s) => bail!("{} is a copy that starts {s}: tessela unwrap {s} first", at.display()),
        None => bail!("{} is an entry of yours, and stays as it is: wrap without --shadow-desktop", at.display()),
    }
}

fn write_shadow(e: &DesktopEntry, name: &str, at: &Path) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(&e.path).with_context(|| format!("reading {}", e.path.display()))?;
    let copy = shadow_text(&text, name, &tessela_command());
    if let Some(dir) = at.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(at, copy).with_context(|| format!("writing {}", at.display()))?;
    refresh_desktop_database(at.parent().unwrap_or(at));
    Ok(())
}

/// For the MIME cache other launchers read. Without the tool, nothing.
fn refresh_desktop_database(dir: &Path) {
    if find_program("update-desktop-database").is_some() {
        let _ = std::process::Command::new("update-desktop-database").arg(dir).status();
    }
}

/// `tessela`, when that is this binary; else its whole path.
fn tessela_command() -> String {
    let me = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    let in_path = find_program("tessela").and_then(|p| p.canonicalize().ok());
    match me {
        Some(me) if in_path.as_ref() != Some(&me) => exec_arg(&me.to_string_lossy()),
        _ => "tessela".into(),
    }
}

/// An argument of `Exec`, quoted as the spec says when it must be.
fn exec_arg(a: &str) -> String {
    let a = a.replace('%', "%%");
    if a.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c)) {
        return a;
    }
    let mut out = String::from("\"");
    for c in a.chars() {
        if "\"`$\\".contains(c) {
            // Escaped for Exec, then the backslash for the file's string.
            out.push_str("\\\\");
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The first of `%f %F %u %U` in an `Exec`: what it takes, passed on.
fn field_code(exec: &str) -> Option<&str> {
    exec.split_whitespace().find(|a| matches!(*a, "%f" | "%F" | "%u" | "%U"))
}

/// The entry as it was, but every `Exec` is `tessela open`, nothing
/// activates it on the bus behind Tessela's back, and it says whose it is.
fn shadow_text(text: &str, name: &str, tessela: &str) -> String {
    let mut out = String::new();
    let mut group: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            group = Some(line[1..line.len() - 1].to_string());
            out.push_str(raw);
            out.push('\n');
            let exec = |extra: &str, of: &str| {
                let code = field_code(of).map(|c| format!(" {c}")).unwrap_or_default();
                format!("Exec={tessela} open{extra} {name}{code}\n")
            };
            match group.as_deref() {
                Some("Desktop Entry") => {
                    out.push_str(&exec("", &exec_of(text, "Desktop Entry")));
                    let _ = writeln!(out, "{MARK}={name}");
                }
                Some(g) if g.starts_with("Desktop Action ") => {
                    let id = &g["Desktop Action ".len()..];
                    out.push_str(&exec(&format!(" --action {id}"), &exec_of(text, g)));
                }
                _ => {}
            }
            continue;
        }
        let key = line.split_once('=').map(|(k, _)| k.trim());
        let ours = group.as_deref().is_some_and(|g| g == "Desktop Entry" || g.starts_with("Desktop Action "));
        let dropped = match key {
            Some("Exec") => ours,
            Some("TryExec" | "DBusActivatable" | MARK) => group.as_deref() == Some("Desktop Entry"),
            _ => false,
        };
        if !dropped {
            out.push_str(raw);
            out.push('\n');
        }
    }
    out
}

/// The `Exec` of a group of an entry's text.
fn exec_of(text: &str, group: &str) -> String {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            inside = &line[1..line.len() - 1] == group;
        } else if inside && let Some((k, v)) = line.split_once('=') && k.trim() == "Exec" {
            return v.trim().to_string();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, text: &str) -> DesktopEntry {
        tessela::desktop::parse_entry_in(id, text, &[]).unwrap()
    }

    const TELEGRAM: &str = "[Desktop Entry]\nName=Telegram Desktop\nExec=/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=telegram-desktop --file-forwarding org.telegram.desktop -- @@u %u @@\nTryExec=/usr/bin/telegram\nDBusActivatable=true\nIcon=org.telegram.desktop\nMimeType=x-scheme-handler/tg;\nActions=quit;\n\n[Desktop Action quit]\nName=Quit\nExec=/usr/bin/flatpak run org.telegram.desktop -quit\n";

    #[test]
    fn a_flatpak_entry_is_wrapped_as_the_flatpak() {
        let e = entry("org.telegram.desktop", TELEGRAM);
        assert_eq!(flatpak_of(&e), Some("org.telegram.desktop"));
        // Another entry the same Flatpak exports is an entry.
        let writer = entry("org.libreoffice.LibreOffice.writer", "[Desktop Entry]\nName=Writer\nExec=flatpak run org.libreoffice.LibreOffice --writer %U\n");
        assert_eq!(flatpak_of(&writer), None);
        assert_eq!(flatpak_of(&entry("a", "[Desktop Entry]\nName=A\nExec=a\n")), None);
    }

    #[test]
    fn the_manifest_written_loads_and_says_what_is_inherited() {
        let dir = std::env::temp_dir().join(format!("tessela-wrap-{}", std::process::id()));
        let e = entry("org.telegram.desktop", TELEGRAM);
        for (target, has) in [
            (Target::Entry(e), "flatpak = \"org.telegram.desktop\""),
            (Target::Program("gh".into()), "command = \"gh\""),
        ] {
            let name = slug(match &target {
                Target::Entry(e) => &e.name,
                Target::Program(p) => p,
            });
            let text = manifest_text(&name, &target, Some(Path::new("/h/.local/share/applications/x.desktop")));
            assert!(text.contains(has), "{text}");
            let root = dir.join(&name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("tessela.toml"), &text).unwrap();
            let p = Project::load(&root).unwrap();
            assert_eq!(p.name, name);
            // Every example, uncommented, loads too, once the app is trusted.
            fn example(l: &str) -> Option<&str> {
                let rest = l.strip_prefix("# ")?;
                let key = rest.split_once(" = ").map(|(k, _)| k);
                (rest.starts_with("[[") || key.is_some_and(|k| k.chars().all(|c| c.is_ascii_lowercase()))).then_some(rest)
            }
            let open: String = text.lines().map(|l| example(l).unwrap_or(l)).fold(String::new(), |t, l| t + l + "\n");
            std::fs::write(root.join("tessela.toml"), &open).unwrap();
            let p = Project::load(&root).map_err(|e| format!("{e:#}\n{open}")).unwrap();
            assert_eq!((p.intents.len(), p.widgets.len()), (1, 1));
        }
        assert_eq!(slug("Telegram Desktop"), "telegram-desktop");
        assert_eq!(slug("  Ação: X!  "), "a-o-x");
        let text = manifest_text("t", &Target::Entry(entry("org.telegram.desktop", TELEGRAM)), None);
        assert!(text.contains("#   action quit: Quit") && text.contains("#   open-url: tg:"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_copy_starts_the_sidecar_and_nothing_else() {
        let copy = shadow_text(TELEGRAM, "telegram", "tessela");
        let e = entry("org.telegram.desktop", &copy);
        assert_eq!(e.exec, "tessela open telegram %u");
        assert_eq!(e.sidecar, "telegram");
        assert!(!e.dbus_activatable && !copy.contains("TryExec"));
        assert_eq!(e.actions[0].exec, "tessela open --action quit telegram");
        assert_eq!((e.name.as_str(), e.icon.as_str(), e.mime_types.as_slice()), ("Telegram Desktop", "org.telegram.desktop", ["x-scheme-handler/tg".to_string()].as_slice()));
        let odd = entry("x", &shadow_text(TELEGRAM, "t", &exec_arg("/a b/te$la")));
        assert_eq!(exec_argv(&odd.exec), ["/a b/te$la", "open", "t", "%u"].map(String::from)[..3]);
    }

    #[test]
    fn find_takes_an_id_a_program_or_what_starts_a_path() {
        let entries = [entry("org.telegram.desktop", TELEGRAM)];
        assert!(matches!(find("org.Telegram.desktop.desktop", &entries), Ok(Target::Entry(e)) if e.id == "org.telegram.desktop"));
        assert!(matches!(find("sh", &entries), Ok(Target::Program(p)) if p == "sh"));
        assert!(matches!(find("Telegram Desktop", &entries), Ok(Target::Entry(_))));
        let two = [entry("org.a.Notes", "[Desktop Entry]\nName=A\nExec=a\n"), entry("org.b.Notes", "[Desktop Entry]\nName=B\nExec=b\n")];
        let err = find("notes", &two).unwrap_err().to_string();
        assert!(err.contains("Perhaps: org.a.Notes, org.b.Notes"), "{err}");
        let err = find("telegra", &entries).unwrap_err().to_string();
        assert!(err.contains("Perhaps: org.telegram.desktop"), "{err}");
        assert!(find("/nowhere/x.AppImage", &entries).unwrap_err().to_string().contains("does not exist"));
        let sh = find_program("sh").unwrap();
        let by_path = [entry("sh-app", &format!("[Desktop Entry]\nName=Sh\nExec={} %F\n", sh.display()))];
        assert!(matches!(find(&sh.to_string_lossy(), &by_path), Ok(Target::Entry(e)) if e.id == "sh-app"));
    }
}

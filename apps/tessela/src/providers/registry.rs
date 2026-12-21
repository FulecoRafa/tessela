//! `registry`: what installed apps offer to each other, read from their
//! manifests without running them (docs/adr/0024). The launcher and the
//! sidebar are ordinary consumers of it.
//!
//! Installed apps are found by [`Project::installed`]. Every other app with a
//! desktop entry is an implicit app (docs/adr/0035, layer 1): its intents are
//! what the entry declares, `[Desktop Action …]` groups, `MimeType` and
//! `x-scheme-handler/*`, and running one launches it. An entry whose id an
//! installed app has (`id`, or its name) speaks through that app instead,
//! unless the app is a sidecar for that entry (`[native] desktop` or
//! `flatpak`): then the entry's intents stay, and run through
//! `tessela open <sidecar>`, in the sidecar's scope. A sidecar's own intents
//! may have no code to answer them: `open` a URL, or `run` a program.
//!
//! ```text
//! intents: [{ app, id, name, title, params, source, kind, appName, icon, types? }]
//!   source  "tessela" (a manifest's [[intents]]) | "desktop" (a .desktop)
//!   kind    "intent" | "action" | "open-file" { file } | "open-url" { url }
//!   types   the MIME types (open-file) or URL schemes (open-url) it takes
//! run { app, name, params, source? }
//! sidecars: [{ app, entry } | { app, command }]
//!   entry   the desktop entry it is a sidecar for
//!   command a program in a terminal (a TUI) with no entry, for a launcher to list
//! open { app, action? }        an installed app with [native], as `tessela open` starts it
//! suggestions: [{ catalog, id, title, version, match, trust, offers }]
//!   match   { desktop } | { flatpak } | { path }: what is installed here that it is for
//! ```
//!
//! `suggestions` are the catalogs' sidecars (docs/adr/0035, layer 3) for what
//! is installed here and has none: compared here, against the indexes as
//! last fetched, which this fetches again once a day. Installing one is
//! `tessela catalog install <id>`, in a terminal: the person sees what it
//! reaches before saying yes.
//!
//! A launcher that shows desktop entries starts one with a sidecar through
//! `open`, so that the app runs in its sidecar's scope. A `command` sidecar
//! has no entry to show: the launcher lists it by its name. One without
//! `terminal` is left out: launched bare, a command-line program would show
//! nothing (as for an entry with `Terminal=true`, below), and its sidecar is
//! for widgets and intents.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela::desktop::{DesktopEntry, IconTheme, Takes};
use tessela_service::{Error, Service, Timer, unblock};

use crate::intents;
use crate::project::{IntentConfig, Launch, Project, valid_name};

const RESCAN: Duration = Duration::from_secs(5);

pub const TESSELA: &str = "tessela";
pub const DESKTOP: &str = "desktop";
const OPEN_FILE: &str = "open-file";
const OPEN_URL: &str = "open-url";
const SCHEME: &str = "x-scheme-handler/";

#[derive(Serialize, Clone, PartialEq, Debug)]
struct Intent {
    app: String,
    id: String,
    name: String,
    title: String,
    params: BTreeMap<String, String>,
    source: &'static str,
    kind: &'static str,
    #[serde(rename = "appName")]
    app_name: String,
    /// An image source, `""` when the app has none.
    icon: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    types: Vec<String>,
}

#[derive(Serialize, Clone, PartialEq)]
struct Widget {
    app: String,
    name: String,
    title: String,
}

#[derive(Deserialize)]
struct RunArgs {
    app: String,
    name: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    source: Option<String>,
}

#[derive(Deserialize)]
struct OpenArgs {
    app: String,
    #[serde(default)]
    action: Option<String>,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
struct Sidecar {
    app: String,
    /// Its id, without `.desktop`.
    #[serde(skip_serializing_if = "Option::is_none")]
    entry: Option<String>,
    /// The program, for a sidecar that has no entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
}

fn sidecars(apps: &[Project]) -> Vec<Sidecar> {
    apps.iter()
        .filter_map(|p| {
            let (entry, command) = match p.native.as_ref()?.launch() {
                Launch::Desktop(_) | Launch::Flatpak(_) => (Some(p.wrapped_entry()?.to_string()), None),
                Launch::Command(program, true) => (None, Some(program.to_string())),
                Launch::Command(_, false) | Launch::Binary(_) => return None,
            };
            Some(Sidecar { app: p.name.clone(), entry, command })
        })
        .collect()
}

/// `tessela open` for an installed app with `[native]`.
fn open(a: OpenArgs) -> Result<(), String> {
    let apps = Project::installed();
    let app = apps.iter().find(|p| p.name == a.app).ok_or_else(|| format!("no app named '{}'", a.app))?;
    if app.native.is_none() {
        return Err(format!("{} is not a native app: it has no [native]", app.name));
    }
    open_sidecar(&app.name, a.action.as_deref(), &[])
}

fn offered(apps: &[Project]) -> Vec<Intent> {
    apps.iter()
        .flat_map(|p| {
            p.intents.iter().map(|i| Intent {
                app: p.name.clone(),
                id: p.id.clone().unwrap_or_default(),
                name: i.name.clone(),
                title: i.title.clone(),
                params: i.params.clone(),
                source: TESSELA,
                kind: "intent",
                app_name: p.name.clone(),
                icon: String::new(),
                types: Vec::new(),
            })
        })
        .collect()
}

/// What a desktop entry offers, unless an installed app has its id. An entry
/// for a terminal program offers nothing: launched bare it would show nothing
/// (docs/adr/0035, "Programas de terminal"). One hidden from menus
/// (`NoDisplay`) still opens what it declares, as the spec intends.
fn implicit(entry: &DesktopEntry, installed: &[String], icon: &str) -> Vec<Intent> {
    if entry.terminal || installed.contains(&entry.id) {
        return Vec::new();
    }
    let runs = entry.dbus_activatable || !entry.exec.trim().is_empty();
    if !runs {
        return Vec::new();
    }
    let intent = |name: &str,
                  title: &str,
                  kind: &'static str,
                  params: &[(&str, &str)],
                  types: Vec<String>| Intent {
        app: entry.id.clone(),
        id: entry.id.clone(),
        name: name.to_string(),
        title: title.to_string(),
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        source: DESKTOP,
        kind,
        app_name: entry.name.clone(),
        icon: icon.to_string(),
        types,
    };
    let mut out = Vec::new();
    if !entry.hidden {
        for a in &entry.actions {
            let ours = a.id == OPEN_FILE || a.id == OPEN_URL;
            let runs = entry.dbus_activatable || !a.exec.trim().is_empty();
            if valid_name(&a.id) && !ours && runs {
                out.push(intent(&a.id, &a.name, "action", &[], Vec::new()));
            }
        }
    }
    let (schemes, types): (Vec<&String>, Vec<&String>) =
        entry.mime_types.iter().partition(|t| t.starts_with(SCHEME));
    let takes = entry.takes();
    if !types.is_empty() && (takes != Takes::Nothing || entry.dbus_activatable) {
        out.push(intent(
            OPEN_FILE,
            &entry.name,
            OPEN_FILE,
            &[("file", "string")],
            types.into_iter().cloned().collect(),
        ));
    }
    if !schemes.is_empty() && (takes == Takes::Urls || entry.dbus_activatable) {
        let schemes = schemes
            .iter()
            .map(|s| s[SCHEME.len()..].to_lowercase())
            .collect();
        out.push(intent(
            OPEN_URL,
            &entry.name,
            OPEN_URL,
            &[("url", "string")],
            schemes,
        ));
    }
    out
}

/// The desktop ids installed apps speak for. A sidecar does not speak for
/// the entry it is for: it adds to it.
fn spoken_for(apps: &[Project]) -> Vec<String> {
    apps.iter().filter(|p| p.wrapped_entry() != Some(p.desktop_id())).map(|p| p.desktop_id().to_string()).collect()
}

fn implicit_all(entries: &[DesktopEntry], installed: &[String], icons: &IconTheme) -> Vec<Intent> {
    entries
        .iter()
        .flat_map(|e| {
            let icon = tessela::desktop::icon_url(icons.lookup(&e.icon));
            implicit(e, installed, &icon)
        })
        .collect()
}

/// The desktop entries' files changed (added, removed, edited) since `stamp`.
fn entries_stamp() -> (usize, Option<SystemTime>) {
    let mut count = 0;
    let mut newest = None;
    let mut look = |p: &std::path::Path| {
        if let Ok(m) = std::fs::metadata(p).and_then(|m| m.modified()) {
            count += 1;
            newest = newest.max(Some(m));
        }
    };
    for dir in tessela::desktop::data_dirs() {
        let dir = dir.join("applications");
        look(&dir);
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            look(&e.path());
        }
    }
    (count, newest)
}

fn widgets(apps: &[Project]) -> Vec<Widget> {
    apps.iter()
        .flat_map(|p| {
            p.widgets.iter().map(|w| Widget { app: p.name.clone(), name: w.name.clone(), title: w.title.clone() })
        })
        .collect()
}

fn run(a: RunArgs) -> Result<(), String> {
    match a.source.as_deref().unwrap_or(TESSELA) {
        TESSELA => {}
        DESKTOP => return run_implicit(a),
        other => return Err(format!("no source of intents '{other}'")),
    }
    let apps = Project::installed();
    let app = apps.iter().find(|p| p.name == a.app).ok_or_else(|| format!("no app named '{}'", a.app))?;
    let intent = app
        .intents
        .iter()
        .find(|i| i.name == a.name)
        .ok_or_else(|| format!("{} offers no intent '{}'", a.app, a.name))?;
    intent.check(&a.params)?;
    if intent.open.is_some() || intent.run.is_some() {
        log::info!("registry: {} answers {} itself", a.app, a.name);
        if intent.run.is_some() {
            // As for its widgets: someone agreed to what it runs.
            crate::confine::let_run(app).map_err(|e| e.to_string())?;
        }
        let fields = a.params.as_object().cloned().unwrap_or_default();
        return crate::sidecar::act(intent.open.as_deref(), intent.run.as_deref(), &fields);
    }
    intents::deliver_or_start(app, &a.name, &a.params)
}

/// An implicit app's intent: what its entry says now, not what it said when
/// the list was read.
fn run_implicit(a: RunArgs) -> Result<(), String> {
    let entries = tessela::desktop::scan();
    let entry = entries
        .iter()
        .find(|e| e.id == a.app)
        .ok_or_else(|| format!("no desktop entry '{}'", a.app))?;
    let apps = Project::installed();
    let offered = implicit(entry, &spoken_for(&apps), "");
    let intent = offered
        .iter()
        .find(|i| i.name == a.name)
        .ok_or_else(|| format!("{} offers no intent '{}'", a.app, a.name))?;
    IntentConfig { name: intent.name.clone(), title: intent.title.clone(), params: intent.params.clone(), ..Default::default() }
        .check(&a.params)?;
    let targets = match intent.kind {
        OPEN_FILE => vec![file_target(a.params["file"].as_str().unwrap_or_default())?],
        OPEN_URL => vec![url_target(
            a.params["url"].as_str().unwrap_or_default(),
            &intent.types,
        )?],
        _ => Vec::new(),
    };
    let action = (intent.kind == "action").then_some(intent.name.as_str());
    if let Some(sidecar) = apps.iter().find(|p| p.wrapped_entry() == Some(entry.id.as_str())) {
        log::info!("registry: {} {action:?} on {targets:?}, as {}", entry.id, sidecar.name);
        return open_sidecar(&sidecar.name, action, &targets);
    }
    log::info!("registry: {} {action:?} on {targets:?}", entry.id);
    tessela::desktop::launch_entry(entry, action, &targets)
}

/// `tessela open`, which puts it in the sidecar's scope. It outlives whoever asked.
fn open_sidecar(app: &str, action: Option<&str>, targets: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(exe);
    command.arg("open");
    if let Some(a) = action {
        command.args(["--action", a]);
    }
    command.arg(app).args(targets).stdin(std::process::Stdio::null()).process_group(0);
    let child = command.spawn().map_err(|e| format!("cannot start {app}: {e}"))?;
    crate::broker::reap(child, "a sidecar the registry opened");
    Ok(())
}

/// A path that exists (`~/` is the home), or a `file://` URL of one.
fn file_target(given: &str) -> Result<String, String> {
    let given = given.trim();
    let path = match given.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None if given == "~" => PathBuf::from(std::env::var("HOME").unwrap_or_default()),
        None => {
            PathBuf::from(tessela::desktop::url_path(given).unwrap_or_else(|| given.to_string()))
        }
    };
    if !path.is_absolute() {
        return Err(format!("'{given}' is not a full path"));
    }
    if !path.exists() {
        return Err(format!("{} does not exist", path.display()));
    }
    Ok(path.display().to_string())
}

/// A URL of one of the schemes the app takes.
fn url_target(given: &str, schemes: &[String]) -> Result<String, String> {
    let given = given.trim();
    let scheme = given
        .split_once(':')
        .map(|(s, _)| s.to_lowercase())
        .ok_or_else(|| format!("'{given}' is not a URL"))?;
    if !schemes.contains(&scheme) {
        return Err(format!("this app does not open {scheme}: links"));
    }
    Ok(given.to_string())
}

pub fn run_service() -> anyhow::Result<()> {
    let mut svc = Service::new("registry");
    let icons = IconTheme::system();
    let apps = Project::installed();
    let mut stamp = entries_stamp();
    let mut entries = tessela::desktop::scan();
    let mut desktop = implicit_all(&entries, &spoken_for(&apps), &icons);
    let all = |apps: &[Project], desktop: &[Intent]| {
        offered(apps)
            .into_iter()
            .chain(desktop.iter().cloned())
            .collect::<Vec<_>>()
    };
    let mut spoken = spoken_for(&apps);
    let topic = svc.topic("intents", all(&apps, &desktop));
    let shown = svc.topic("widgets", widgets(&apps));
    let cars = svc.topic("sidecars", sidecars(&apps));
    let mut catalogs = Catalogs::default();
    let offered_here = svc.topic("suggestions", catalogs.suggest(&apps, &entries));
    svc.method("run", |a: RunArgs| async move { unblock(move || run(a)).await.map_err(Error::msg) });
    svc.method("open", |a: OpenArgs| async move { unblock(move || open(a)).await.map_err(Error::msg) });
    svc.run(async move {
        let icons = std::sync::Arc::new(icons);
        loop {
            Timer::after(RESCAN).await;
            let apps = unblock(Project::installed).await;
            let now = unblock(entries_stamp).await;
            let installed = spoken_for(&apps);
            if now != stamp || installed != spoken {
                (stamp, spoken) = (now, installed.clone());
                let icons = icons.clone();
                (entries, desktop) = unblock(move || {
                    let entries = tessela::desktop::scan();
                    let desktop = implicit_all(&entries, &installed, &icons);
                    (entries, desktop)
                })
                .await;
            }
            topic.publish(all(&apps, &desktop));
            shown.publish(widgets(&apps));
            cars.publish(sidecars(&apps));
            offered_here.publish(catalogs.suggest(&apps, &entries));
        }
    })?;
    Ok(())
}

/// The catalogs' indexes, read again when one is fetched, and fetched again
/// in the background once they are a day old.
#[derive(Default)]
struct Catalogs {
    stamp: Option<(Vec<crate::catalog::Source>, Vec<Option<SystemTime>>)>,
    indexes: Vec<(String, crate::catalog::Index)>,
    fetching: Option<std::thread::JoinHandle<()>>,
    tried: Option<std::time::Instant>,
}

/// How long after a fetch that failed before trying again.
const RETRY: Duration = Duration::from_secs(3600);

impl Catalogs {
    fn suggest(&mut self, apps: &[Project], entries: &[DesktopEntry]) -> Vec<crate::catalog::Suggestion> {
        use crate::catalog;
        let sources = catalog::sources();
        let idle = self.fetching.as_ref().is_none_or(|t| t.is_finished());
        let stale: Vec<_> = sources.iter().filter(|s| catalog::stale(s)).cloned().collect();
        if idle && !stale.is_empty() && self.tried.is_none_or(|t| t.elapsed() > RETRY) {
            self.tried = Some(std::time::Instant::now());
            self.fetching = Some(std::thread::spawn(move || {
                for s in stale {
                    if let Err(e) = catalog::refresh(&s) {
                        log::warn!("catalog {}: {e:#}", s.name);
                    }
                }
            }));
        }
        let now = Some((sources.clone(), catalog::cache_stamp(&sources)));
        if now != self.stamp {
            self.indexes = catalog::indexes(&sources);
            self.stamp = now;
        }
        catalog::suggestions_here(&self.indexes, apps, entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app(root: &std::path::Path) -> Project {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("tessela.toml"),
            "name = \"a\"\nid = \"org.example.A\"\n[surfaces]\n[[intents]]\nname = \"go\"\ntitle = \"Go\"\nparams = { to = \"string\" }\n",
        )
        .unwrap();
        Project::load(root).unwrap()
    }

    #[test]
    fn a_manifest_is_offered_without_running_the_app() {
        let dir = std::env::temp_dir().join(format!("tessela-registry-{}", std::process::id()));
        let list = offered(&[app(&dir)]);
        assert_eq!(list[0].app, "a");
        assert_eq!(list[0].id, "org.example.A");
        assert_eq!(list[0].params["to"], "string");
        assert!(list[0] == list[0].clone());
        let checked = app(&dir);
        assert!(checked.intents[0].check(&json!({ "to": "x" })).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn entry(id: &str, text: &str) -> DesktopEntry {
        tessela::desktop::parse_entry_in(id, text, &[]).unwrap()
    }

    const VIEWER: &str = "[Desktop Entry]\nName=Viewer\nExec=viewer %F\nMimeType=image/png;x-scheme-handler/view;\nActions=slideshow;open-file;bad name;\n\n[Desktop Action slideshow]\nName=Slideshow\nExec=viewer --slideshow\n\n[Desktop Action open-file]\nName=Clashes\nExec=viewer\n\n[Desktop Action bad name]\nName=Bad\nExec=viewer\n";

    #[test]
    fn a_desktop_entry_offers_its_actions_types_and_schemes() {
        let e = entry("org.example.Viewer", VIEWER);
        let list = implicit(&e, &[], "file:/i.png");
        let names: Vec<(&str, &str)> = list.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        // The action named like a generated intent, and the one whose id is
        // not an intent name, are left out; %F takes files, not URLs.
        assert_eq!(names, [("slideshow", "action"), ("open-file", "open-file")]);
        assert_eq!(list[1].types, ["image/png"]);
        assert_eq!(list[1].params["file"], "string");
        assert!(list.iter().all(|i| i.source == DESKTOP
            && i.app == "org.example.Viewer"
            && i.icon == "file:/i.png"));

        let urls = entry(
            "u",
            "[Desktop Entry]\nName=U\nExec=u %u\nMimeType=x-scheme-handler/Matrix;\n",
        );
        let list = implicit(&urls, &[], "");
        assert_eq!(
            (list[0].name.as_str(), list[0].types.as_slice()),
            ("open-url", ["matrix".to_string()].as_slice())
        );

        // Opening still works for an entry kept out of menus, actions do not.
        let hidden = entry(
            "h",
            &VIEWER.replace("Exec=viewer %F", "Exec=viewer %F\nNoDisplay=true"),
        );
        assert_eq!(
            implicit(&hidden, &[], "")
                .iter()
                .map(|i| i.kind)
                .collect::<Vec<_>>(),
            ["open-file"]
        );
        // D-Bus activation opens through Open even when Exec takes nothing.
        let bus = entry(
            "org.example.Bus",
            "[Desktop Entry]\nName=B\nExec=b --gapplication-service\nDBusActivatable=true\nMimeType=text/plain;\n",
        );
        assert_eq!(implicit(&bus, &[], "")[0].name, "open-file");
    }

    #[test]
    fn some_entries_offer_nothing() {
        let term = entry(
            "htop",
            "[Desktop Entry]\nName=htop\nExec=htop %F\nTerminal=true\nMimeType=text/plain;\n",
        );
        assert!(implicit(&term, &[], "").is_empty());
        let e = entry("org.example.Viewer", VIEWER);
        assert!(implicit(&e, &["org.example.Viewer".into()], "").is_empty());
        let nothing = entry(
            "n",
            "[Desktop Entry]\nName=N\nExec=n\nMimeType=text/plain;\n",
        );
        assert!(implicit(&nothing, &[], "").is_empty());
    }

    #[test]
    fn a_sidecar_adds_to_its_entry_instead_of_speaking_for_it() {
        let dir = std::env::temp_dir().join(format!("tessela-registry-side-{}", std::process::id()));
        let load = |name: &str, native: &str| {
            let root = dir.join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("tessela.toml"), format!("name = \"{name}\"\nid = \"org.example.Viewer\"\n[native]\n{native}\n")).unwrap();
            Project::load(&root).unwrap()
        };
        let by_entry = load("viewer", "desktop = \"org.example.Viewer.desktop\"");
        let by_flatpak = load("flat", "flatpak = \"org.example.Viewer\"");
        let other = load("gh", "command = \"gh\"");
        let tui = load("top", "command = \"btop\"\nterminal = true");
        assert_eq!((by_entry.wrapped_entry(), by_flatpak.wrapped_entry(), other.wrapped_entry()), (Some("org.example.Viewer"), Some("org.example.Viewer"), None));
        let mut all = vec![by_entry, by_flatpak, other];
        assert_eq!(spoken_for(&all), ["org.example.Viewer"]);
        all.push(tui);
        let listed = serde_json::to_value(sidecars(&all)).unwrap();
        assert_eq!(
            listed,
            serde_json::json!([
                { "app": "viewer", "entry": "org.example.Viewer" },
                { "app": "flat", "entry": "org.example.Viewer" },
                { "app": "top", "command": "btop" },
            ])
        );
        let e = entry("org.example.Viewer", VIEWER);
        assert_eq!(implicit(&e, &spoken_for(&[load("v2", "desktop = \"org.example.Viewer\"")]), "").len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn targets_are_checked_before_launching() {
        let schemes = vec!["https".to_string()];
        assert_eq!(
            url_target(" HTTPS://x.y ", &schemes).unwrap(),
            "HTTPS://x.y"
        );
        assert!(url_target("ftp://x", &schemes).is_err());
        assert!(url_target("nope", &schemes).is_err());
        assert!(file_target("relative/path").is_err());
        assert!(file_target("/definitely/not/here").is_err());
        let me = std::env::current_exe().unwrap();
        assert_eq!(
            file_target(&tessela::desktop::file_url(&me.display().to_string())).unwrap(),
            me.display().to_string()
        );
    }
}

//! Module `apps`: desktop entries, their icons and launching.
//!
//! Needs the capability `apps`; `launch` needs `apps:launch`.
//!
//! ```tsx
//! apps.lookup("com.mitchellh.ghostty")  // { id, name, icon } for a window class
//! apps.icon("discord")                   // image source, "" when the theme has none
//! apps.launch("org.gnome.Nautilus")      // a desktop entry id...
//! apps.launch(["ghostty", "-e", "btop"]) // ...or a command (no shell involved)
//! apps.launch({ id: "firefox", action: "new-private-window" })
//! apps.launch({ id: "org.gnome.Loupe", open: ["/tmp/a.png"] })
//! ```
//!
//! `list` and `lookup` give each entry's `actions` (`[Desktop Action …]`,
//! `{ id, name }`), names in the user's language. An entry with
//! `DBusActivatable=true` is started through `org.freedesktop.Application`
//! when the bus can, by its `Exec` otherwise.
//!
//! Launched programs run in their own process group, detached from ours,
//! without the dev shell's `LD_LIBRARY_PATH` (it would load our libraries
//! into them).

use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tessela_core::{Lang, Module, ModuleCx};

use crate::icons::{IconTheme, data_dirs};

const RESCAN: Duration = Duration::from_secs(30);

/// A `[Desktop Action <id>]` group listed in the entry's `Actions`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DesktopAction {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub exec: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DesktopEntry {
    /// File name without `.desktop`: `org.gnome.Nautilus`.
    pub id: String,
    /// Where it was read from, for `%k`; empty when parsed from text alone.
    pub path: PathBuf,
    /// In the user's language when the entry has it (`Name[pt_BR]`).
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub wm_class: String,
    /// `NoDisplay` or `Hidden`: not for a list of apps.
    pub hidden: bool,
    /// `Hidden`: the entry was deleted, and shadows any other of its id.
    pub deleted: bool,
    /// `Terminal`: it needs one, and launching it bare would show nothing.
    pub terminal: bool,
    /// `DBusActivatable`: started through `org.freedesktop.Application` on
    /// the bus name equal to its id.
    pub dbus_activatable: bool,
    pub actions: Vec<DesktopAction>,
    /// `MimeType`, `x-scheme-handler/<scheme>` included.
    pub mime_types: Vec<String>,
    /// `X-Tessela-Sidecar`: a copy `tessela wrap --shadow-desktop` wrote,
    /// which starts this sidecar instead. [`original`] is the entry beneath.
    pub sidecar: String,
}

/// The groups of a desktop file, keys in order of appearance.
fn groups(text: &str) -> Vec<(&str, Vec<(&str, &str)>)> {
    let mut out: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((name, Vec::new()));
        } else if let (Some((_, keys)), Some((k, v))) = (out.last_mut(), line.split_once('=')) {
            keys.push((k.trim(), v.trim()));
        }
    }
    out
}

/// The user's languages, most specific first, from `LC_ALL`, `LC_MESSAGES`
/// or `LANG` (`pt_BR.UTF-8` → `pt_BR`, `pt`), as the spec matches them.
pub fn locales() -> Vec<String> {
    let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    locales_of(&raw)
}

fn locales_of(raw: &str) -> Vec<String> {
    if raw.is_empty() || raw == "C" || raw == "POSIX" {
        return Vec::new();
    }
    let (rest, modifier) = match raw.split_once('@') {
        Some((r, m)) => (r, Some(m)),
        None => (raw, None),
    };
    let rest = rest.split('.').next().unwrap_or(rest);
    let (lang, country) = match rest.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (rest, None),
    };
    let mut out = Vec::new();
    if let (Some(c), Some(m)) = (country, modifier) {
        out.push(format!("{lang}_{c}@{m}"));
    }
    if let Some(c) = country {
        out.push(format!("{lang}_{c}"));
    }
    if let Some(m) = modifier {
        out.push(format!("{lang}@{m}"));
    }
    out.push(lang.to_string());
    out
}

/// A string value with the spec's escapes (`\s`, `\n`, `\t`, `\r`, `\\`).
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// A list value, `;`-separated (`\;` is a semicolon of an item).
fn list(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => cur.push(';'),
                Some(n) => {
                    cur.push('\\');
                    cur.push(n);
                }
                None => {}
            },
            ';' => out.push(unescape(&std::mem::take(&mut cur))),
            c => cur.push(c),
        }
    }
    out.push(unescape(&cur));
    out.retain(|s| !s.trim().is_empty());
    out
}

/// One group's keys, the first of each winning, with localized lookups.
struct Keys<'a> {
    keys: HashMap<&'a str, &'a str>,
    locales: &'a [String],
}

impl<'a> Keys<'a> {
    fn new(pairs: &[(&'a str, &'a str)], locales: &'a [String]) -> Self {
        let mut keys = HashMap::new();
        for (k, v) in pairs {
            keys.entry(*k).or_insert(*v);
        }
        Self { keys, locales }
    }

    fn raw(&self, key: &str) -> Option<&'a str> {
        self.keys.get(key).copied()
    }

    fn string(&self, key: &str) -> String {
        self.raw(key).map(unescape).unwrap_or_default()
    }

    fn localized(&self, key: &str) -> Option<String> {
        self.locales
            .iter()
            .find_map(|l| self.raw(&format!("{key}[{l}]")))
            .or_else(|| self.raw(key))
            .map(unescape)
    }

    fn flag(&self, key: &str) -> bool {
        self.raw(key) == Some("true")
    }
}

/// The `[Desktop Entry]` group of a .desktop file, and the actions it lists,
/// in the user's language.
pub fn parse_entry(id: &str, text: &str) -> Option<DesktopEntry> {
    parse_entry_in(id, text, &locales())
}

pub fn parse_entry_in(id: &str, text: &str, locales: &[String]) -> Option<DesktopEntry> {
    let groups = groups(text);
    let (_, main) = groups.iter().find(|(g, _)| *g == "Desktop Entry")?;
    let keys = Keys::new(main, locales);
    if keys.raw("Type").is_some_and(|t| t != "Application") {
        return None;
    }
    let actions = keys
        .raw("Actions")
        .map(list)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|action| {
            let group = format!("Desktop Action {action}");
            let (_, pairs) = groups.iter().find(|(g, _)| *g == group)?;
            let a = Keys::new(pairs, locales);
            Some(DesktopAction {
                name: a.localized("Name").unwrap_or_else(|| action.clone()),
                icon: a.string("Icon"),
                exec: a.string("Exec"),
                id: action,
            })
        })
        .collect();
    Some(DesktopEntry {
        id: id.to_string(),
        path: PathBuf::new(),
        name: keys.localized("Name").unwrap_or_else(|| id.to_string()),
        icon: keys.string("Icon"),
        exec: keys.string("Exec"),
        wm_class: keys.string("StartupWMClass"),
        hidden: keys.flag("NoDisplay") || keys.flag("Hidden"),
        deleted: keys.flag("Hidden"),
        terminal: keys.flag("Terminal"),
        dbus_activatable: keys.flag("DBusActivatable"),
        actions,
        mime_types: keys.raw("MimeType").map(list).unwrap_or_default(),
        sidecar: keys.string("X-Tessela-Sidecar"),
    })
}

/// Split an `Exec` line into argv, dropping field codes (`%u`, `%F`...).
pub fn exec_argv(exec: &str) -> Vec<String> {
    split_exec(exec)
        .into_iter()
        .filter(|a| !(a.len() == 2 && a.starts_with('%')))
        .map(|a| a.replace("%%", "%"))
        .collect()
}

/// An `Exec` line's arguments, unquoted, field codes still in them.
fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// What an `Exec` line takes: nothing, files (`%f`, `%F`) or URLs (`%u`, `%U`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Takes {
    Nothing,
    Files,
    Urls,
}

pub fn takes(exec: &str) -> Takes {
    for arg in split_exec(exec) {
        let mut chars = arg.chars();
        while let Some(c) = chars.next() {
            if c == '%' {
                match chars.next() {
                    Some('f' | 'F') => return Takes::Files,
                    Some('u' | 'U') => return Takes::Urls,
                    _ => {}
                }
            }
        }
    }
    Takes::Nothing
}

/// A `file://` URL for a local path, percent-encoded.
pub fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The local path of a `file://` URL (`None` for another host or scheme).
pub fn url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = rest
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

impl DesktopEntry {
    /// The argv that runs this entry, or one of its actions, on `targets`
    /// (paths or URLs): field codes filled as the spec says. A target that is
    /// a `file://` URL goes to `%f` as its path; a path goes to `%u` as is.
    /// An `Exec` that takes no files gets none.
    pub fn command(&self, action: Option<&str>, targets: &[String]) -> Result<Vec<String>, String> {
        let (exec, icon) = match action {
            None => (&self.exec, &self.icon),
            Some(id) => {
                let a = self
                    .actions
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| format!("{} has no action '{id}'", self.id))?;
                (
                    &a.exec,
                    if a.icon.is_empty() {
                        &self.icon
                    } else {
                        &a.icon
                    },
                )
            }
        };
        if exec.trim().is_empty() {
            return Err(format!("{} says no command to run", self.id));
        }
        let as_file = |t: &String| url_path(t).unwrap_or_else(|| t.clone());
        let mut out = Vec::new();
        for arg in split_exec(exec) {
            match arg.as_str() {
                "%F" => out.extend(targets.iter().map(as_file)),
                "%U" => out.extend(targets.iter().cloned()),
                "%f" => out.extend(targets.first().map(as_file)),
                "%u" => out.extend(targets.first().cloned()),
                "%i" => {
                    if !icon.is_empty() {
                        out.push("--icon".into());
                        out.push(icon.clone());
                    }
                }
                "%c" => out.push(self.name.clone()),
                "%k" => out.push(self.path.display().to_string()),
                a if a.len() == 2 && a.starts_with('%') && a != "%%" => {}
                _ => {
                    let mut filled = String::new();
                    let mut chars = arg.chars();
                    while let Some(c) = chars.next() {
                        if c != '%' {
                            filled.push(c);
                            continue;
                        }
                        match chars.next() {
                            Some('%') => filled.push('%'),
                            Some('f') => {
                                filled.push_str(&targets.first().map(as_file).unwrap_or_default())
                            }
                            Some('u') => filled
                                .push_str(targets.first().map(String::as_str).unwrap_or_default()),
                            Some('c') => filled.push_str(&self.name),
                            Some('k') => filled.push_str(&self.path.display().to_string()),
                            _ => {}
                        }
                    }
                    out.push(filled);
                }
            }
        }
        Ok(out)
    }

    /// What this entry's own command takes.
    pub fn takes(&self) -> Takes {
        takes(&self.exec)
    }
}

/// Every desktop entry, earlier data dirs shadowing later ones. Deleted
/// entries (`Hidden=true`) shadow too, and are left out.
pub fn scan() -> Vec<DesktopEntry> {
    let locales = locales();
    let mut seen = HashMap::new();
    for dir in data_dirs() {
        scan_dir(&dir.join("applications"), "", &locales, &mut seen);
    }
    let mut out: Vec<DesktopEntry> = seen.into_values().flatten().collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn scan_dir(
    dir: &Path,
    prefix: &str,
    locales: &[String],
    seen: &mut HashMap<String, Option<DesktopEntry>>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            // Subdirectories become part of the id: kde/foo.desktop → kde-foo.
            scan_dir(&path, &format!("{prefix}{name}-"), locales, seen);
        } else if let Some(stem) = name.strip_suffix(".desktop") {
            let id = format!("{prefix}{stem}");
            if seen.contains_key(&id) {
                continue;
            }
            if let Some(mut entry) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| parse_entry_in(&id, &t, locales))
            {
                entry.path = path;
                let kept = (!entry.deleted).then_some(entry);
                seen.insert(id, kept);
            }
        }
    }
}

/// The entry of this id that is not a sidecar's copy: what the app's own
/// package installed, beneath the copy `tessela wrap --shadow-desktop` wrote.
pub fn original(id: &str) -> Option<DesktopEntry> {
    let locales = locales();
    for dir in data_dirs() {
        let path = dir.join("applications").join(format!("{id}.desktop"));
        let Some(mut entry) = std::fs::read_to_string(&path).ok().and_then(|t| parse_entry_in(id, &t, &locales)) else {
            continue;
        };
        if entry.deleted {
            return None;
        }
        if entry.sidecar.is_empty() {
            entry.path = path;
            return Some(entry);
        }
    }
    None
}

/// The entry a window class most likely belongs to.
pub fn lookup<'a>(entries: &'a [DesktopEntry], app_id: &str) -> Option<&'a DesktopEntry> {
    if app_id.is_empty() {
        return None;
    }
    let lower = app_id.to_lowercase();
    let last = lower.rsplit('.').next().unwrap_or(&lower);
    let id_last = |e: &DesktopEntry| {
        e.id.to_lowercase()
            .rsplit('.')
            .next()
            .map(str::to_string)
            .unwrap_or_default()
    };
    entries
        .iter()
        .find(|e| e.id == app_id)
        .or_else(|| entries.iter().find(|e| e.id.to_lowercase() == lower))
        .or_else(|| {
            entries
                .iter()
                .find(|e| !e.wm_class.is_empty() && e.wm_class.to_lowercase() == lower)
        })
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.id.to_lowercase() == last || id_last(e) == last)
        })
        .or_else(|| entries.iter().find(|e| e.name.to_lowercase() == lower))
}

pub struct Apps {
    icons: Arc<IconTheme>,
    entries: Arc<Mutex<Option<(Instant, Arc<Vec<DesktopEntry>>)>>>,
}

const JS: &str = r#"
"use strict";
(() => {
  const rt = globalThis.__rt;
  rt.define("apps", Object.freeze({
    lookup: (appId) => rt.invoke("apps", "lookup", { appId: String(appId) }),
    icon: (name) => rt.invoke("apps", "icon", { name: String(name) }),
    list: () => rt.invoke("apps", "list", null),
    launch: (target) => { rt.invoke("apps", "launch", { target }); },
    launchAction: (target) => rt.action("apps", "launch", { target }),
  }));
})();
"#;

const LUAU: &str = r#"
local rt = __rt
apps = table.freeze({
	lookup = function(appId) return rt.invoke("apps", "lookup", { appId = tostring(appId) }) end,
	icon = function(name) return rt.invoke("apps", "icon", { name = tostring(name) }) end,
	list = function() return rt.invoke("apps", "list", nil) end,
	launch = function(target) rt.invoke("apps", "launch", { target = target }) end,
	launchAction = function(target) return rt.action("apps", "launch", { target = target }) end,
})
"#;

/// An image source for a found icon.
pub(crate) fn icon_source(path: Option<PathBuf>) -> Value {
    json!(icon_url(path))
}

/// An image source for a found icon, `""` for none.
pub fn icon_url(path: Option<PathBuf>) -> String {
    path.map(|p| format!("file:{}", p.display()))
        .unwrap_or_default()
}

impl Apps {
    pub fn new(icons: Arc<IconTheme>) -> Self {
        // Scanning takes tens of milliseconds: do it before anyone asks,
        // off the worker threads.
        let entries: Arc<Mutex<Option<(Instant, Arc<Vec<DesktopEntry>>)>>> = Arc::default();
        let warm = entries.clone();
        thread::spawn(move || {
            let scanned = Arc::new(scan());
            warm.lock()
                .unwrap()
                .get_or_insert((Instant::now(), scanned));
        });
        Self { icons, entries }
    }

    pub fn entries(&self) -> Arc<Vec<DesktopEntry>> {
        let mut cache = self.entries.lock().unwrap();
        match &*cache {
            Some((at, e)) if at.elapsed() < RESCAN => e.clone(),
            _ => {
                let e = Arc::new(scan());
                *cache = Some((Instant::now(), e.clone()));
                e
            }
        }
    }

    fn info(&self, e: &DesktopEntry, fallback_icon: &str) -> Value {
        let icon = self
            .icons
            .lookup(&e.icon)
            .or_else(|| self.icons.lookup(fallback_icon));
        let actions: Vec<Value> = e
            .actions
            .iter()
            .map(|a| json!({ "id": a.id, "name": a.name }))
            .collect();
        json!({ "id": e.id, "name": e.name, "icon": icon_source(icon), "actions": actions })
    }
}

/// Start `entry`, or one of its actions, on `targets` (paths or URLs):
/// through `org.freedesktop.Application` when the entry is D-Bus activatable
/// and the bus has or can start its name, else by its command.
pub fn launch_entry(
    entry: &DesktopEntry,
    action: Option<&str>,
    targets: &[String],
) -> Result<(), String> {
    if let Some(a) = action
        && !entry.actions.iter().any(|x| x.id == a)
    {
        return Err(format!("{} has no action '{a}'", entry.id));
    }
    #[cfg(target_os = "linux")]
    if entry.dbus_activatable {
        match activate(entry, action, targets) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => log::debug!("apps: {} over D-Bus: {e}", entry.id),
        }
    }
    let argv = entry.command(action, targets)?;
    spawn(&if entry.terminal { in_terminal(&argv)? } else { argv })
}

/// Terminals that take a command, and what comes before it, in the order
/// they are tried when `xdg-terminal-exec` is not installed.
const TERMINALS: &[(&str, &[&str])] = &[
    ("ptyxis", &["--"]),
    ("kgx", &["--"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("foot", &[]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("ghostty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("xfce4-terminal", &["-x"]),
    ("xterm", &["-e"]),
];

/// `argv` in a terminal: the default one, by the `xdg-terminal-exec`
/// specification, else the first known that is installed.
pub fn in_terminal(argv: &[String]) -> Result<Vec<String>, String> {
    in_terminal_with(argv, |p| find_program(p).is_some())
}

fn in_terminal_with(argv: &[String], installed: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
    let (program, before): (&str, &[&str]) = if installed("xdg-terminal-exec") {
        ("xdg-terminal-exec", &[])
    } else {
        *TERMINALS
            .iter()
            .find(|(t, _)| installed(t))
            .ok_or("it runs in a terminal, and none is installed (xdg-terminal-exec, or one Tessela knows)")?
    };
    Ok(std::iter::once(program)
        .chain(before.iter().copied())
        .map(String::from)
        .chain(argv.iter().cloned())
        .collect())
}

/// Where `name` is in `PATH`, as an executable file.
pub fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// The object path of an `org.freedesktop.Application`: its bus name with
/// `.` as `/` and `-` as `_`.
pub fn application_path(id: &str) -> String {
    format!("/{}", id.replace('.', "/").replace('-', "_"))
}

/// Asked without waiting for the answer, which comes only once the app is
/// up; `Ok(false)` when nobody has the name and the bus cannot start it.
#[cfg(target_os = "linux")]
fn activate(entry: &DesktopEntry, action: Option<&str>, targets: &[String]) -> zbus::Result<bool> {
    use std::collections::HashMap;
    use zbus::message::{Flags, Message};
    use zbus::names::BusName;
    use zbus::zvariant::Value;

    let conn = zbus::blocking::Connection::session()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)?;
    let name = BusName::try_from(entry.id.as_str())?;
    let reachable = dbus.name_has_owner(name.clone())?
        || dbus
            .list_activatable_names()?
            .iter()
            .any(|n| n.as_str() == entry.id);
    if !reachable {
        return Ok(false);
    }
    let platform: HashMap<&str, Value> = HashMap::new();
    let path = application_path(&entry.id);
    let call = |method: &'static str| {
        Message::method_call(path.as_str(), method)?
            .destination(name.clone())?
            .interface("org.freedesktop.Application")?
            .with_flags(Flags::NoReplyExpected)
    };
    let msg = match action {
        Some(a) => call("ActivateAction")?.build(&(a, Vec::<Value>::new(), &platform))?,
        None if !targets.is_empty() => {
            let urls: Vec<String> = targets
                .iter()
                .map(|t| {
                    if t.starts_with('/') {
                        file_url(t)
                    } else {
                        t.clone()
                    }
                })
                .collect();
            call("Open")?.build(&(urls, &platform))?
        }
        None => call("Activate")?.build(&(&platform,))?,
    };
    conn.send(&msg)?;
    Ok(true)
}

/// Start a program detached: own process group, no stdio, reaped by a thread.
pub fn spawn(argv: &[String]) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("nothing to launch")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("LD_LIBRARY_PATH")
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot launch {program}: {e}"))?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

impl Module for Apps {
    fn name(&self) -> &str {
        "apps"
    }

    fn prelude(&self, lang: Lang) -> Option<&str> {
        Some(match lang {
            Lang::Luau => LUAU,
            Lang::JavaScript => JS,
        })
    }

    fn invoke(&self, cx: &mut ModuleCx<'_>, func: &str, args: Value) -> Result<Value, String> {
        match func {
            "lookup" => {
                cx.require("apps")?;
                let app_id = args["appId"].as_str().ok_or("missing appId")?;
                let entries = self.entries();
                Ok(lookup(&entries, app_id)
                    .map(|e| self.info(e, app_id))
                    .unwrap_or(Value::Null))
            }
            "icon" => {
                cx.require("apps")?;
                let name = args["name"].as_str().ok_or("missing name")?;
                Ok(icon_source(self.icons.lookup(name)))
            }
            "list" => {
                cx.require("apps")?;
                let entries = self.entries();
                Ok(Value::Array(
                    entries
                        .iter()
                        .filter(|e| !e.hidden)
                        .map(|e| self.info(e, ""))
                        .collect(),
                ))
            }
            "launch" => {
                cx.require("apps:launch")?;
                if let Value::Object(target) = &args["target"] {
                    let id = target
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or("launch needs the entry's id")?;
                    let id = id.strip_suffix(".desktop").unwrap_or(id);
                    let action = match target.get("action") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(a)) => Some(a.as_str()),
                        Some(_) => return Err("action must be a string".into()),
                    };
                    let open: Vec<String> = match target.get("open") {
                        None | Some(Value::Null) => Vec::new(),
                        Some(Value::String(one)) => vec![one.clone()],
                        Some(Value::Array(many)) => many
                            .iter()
                            .map(|p| {
                                p.as_str()
                                    .map(String::from)
                                    .ok_or("open takes paths or URLs")
                            })
                            .collect::<Result<_, _>>()?,
                        Some(_) => return Err("open takes paths or URLs".into()),
                    };
                    let entries = self.entries();
                    let entry = entries
                        .iter()
                        .find(|e| e.id == id)
                        .ok_or_else(|| format!("no desktop entry '{id}'"))?;
                    log::info!(
                        "apps: {} launches {id} {action:?} on {open:?}",
                        cx.extension()
                    );
                    launch_entry(entry, action, &open)?;
                    return Ok(Value::Null);
                }
                let argv: Vec<String> = match &args["target"] {
                    Value::String(id) => {
                        let id = id.strip_suffix(".desktop").unwrap_or(id);
                        let entries = self.entries();
                        match entries.iter().find(|e| e.id == id) {
                            Some(e) => exec_argv(&e.exec),
                            None => vec![id.to_string()],
                        }
                    }
                    Value::Array(parts) => parts
                        .iter()
                        .map(|p| {
                            p.as_str()
                                .map(String::from)
                                .ok_or("command parts must be strings")
                        })
                        .collect::<Result<_, _>>()?,
                    _ => return Err(
                        "launch needs a desktop entry id, a command array or { id, action, open }"
                            .into(),
                    ),
                };
                log::info!("apps: {} launches {:?}", cx.extension(), argv);
                spawn(&argv)?;
                Ok(Value::Null)
            }
            other => Err(format!("apps: unknown function '{other}'")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_takes_the_command_its_own_way() {
        let argv = vec!["btop".to_string(), "-p".to_string()];
        let has = |names: &'static [&'static str]| move |p: &str| names.contains(&p);
        assert_eq!(in_terminal_with(&argv, has(&["xdg-terminal-exec", "kitty"])).unwrap(), ["xdg-terminal-exec", "btop", "-p"]);
        assert_eq!(in_terminal_with(&argv, has(&["xterm", "ptyxis"])).unwrap(), ["ptyxis", "--", "btop", "-p"]);
        assert_eq!(in_terminal_with(&argv, has(&["wezterm"])).unwrap(), ["wezterm", "start", "--", "btop", "-p"]);
        assert_eq!(in_terminal_with(&argv, has(&["foot"])).unwrap(), ["foot", "btop", "-p"]);
        assert!(in_terminal_with(&argv, has(&[])).unwrap_err().contains("none is installed"));
    }

    #[test]
    fn parses_entries_and_exec() {
        let e = parse_entry(
            "org.x.Files",
            "[Desktop Entry]\nType=Application\nName=Files\nIcon=folder\nExec=files --new %U\nStartupWMClass=Nautilus\n[Desktop Action new]\nName=Other\n",
        )
        .unwrap();
        assert_eq!(e.name, "Files");
        assert_eq!(exec_argv(&e.exec), vec!["files", "--new"]);
        assert_eq!(
            exec_argv(r#"sh -c "echo \"a b\"" 100%%"#),
            vec!["sh", "-c", "echo \"a b\"", "100%"]
        );
        assert!(parse_entry("l", "[Desktop Entry]\nType=Link\n").is_none());

        let entries = vec![
            e.clone(),
            DesktopEntry {
                id: "com.mitchellh.ghostty".into(),
                name: "Ghostty".into(),
                ..e.clone()
            },
            DesktopEntry {
                id: "discord".into(),
                name: "Discord".into(),
                wm_class: String::new(),
                ..e.clone()
            },
        ];
        assert_eq!(lookup(&entries, "nautilus").unwrap().id, "org.x.Files");
        assert_eq!(
            lookup(&entries, "com.mitchellh.ghostty").unwrap().id,
            "com.mitchellh.ghostty"
        );
        assert_eq!(
            lookup(&entries, "ghostty").unwrap().id,
            "com.mitchellh.ghostty"
        );
        assert_eq!(lookup(&entries, "Discord").unwrap().id, "discord");
        assert!(lookup(&entries, "nothing").is_none());
    }

    const FIREFOX: &str = "[Desktop Entry]\nType=Application\nName=Firefox\nName[pt_BR]=Navegador Firefox\nIcon=firefox\nExec=firefox %u\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\nActions=new-window;new-private-window;missing;\n\n[Desktop Action new-private-window]\nName=New Private Window\nName[pt]=Nova janela privativa\nExec=firefox --private-window %u\n\n[Desktop Action new-window]\nName=New Window\nExec=firefox --new-window %u\n\n[Desktop Action stray]\nName=Not listed\nExec=nope\n";

    #[test]
    fn actions_types_and_names_in_the_users_language() {
        let pt = locales_of("pt_BR.UTF-8");
        assert_eq!(pt, vec!["pt_BR", "pt"]);
        assert_eq!(
            locales_of("sr_RS@latin"),
            vec!["sr_RS@latin", "sr_RS", "sr@latin", "sr"]
        );
        assert!(locales_of("C").is_empty());

        let e = parse_entry_in("firefox", FIREFOX, &pt).unwrap();
        assert_eq!(e.name, "Navegador Firefox");
        // In the order Actions lists them; a listed group that is missing and
        // a group nobody lists are both left out.
        let ids: Vec<&str> = e.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["new-window", "new-private-window"]);
        assert_eq!(e.actions[1].name, "Nova janela privativa");
        assert_eq!(
            e.mime_types,
            [
                "text/html",
                "x-scheme-handler/http",
                "x-scheme-handler/https"
            ]
        );
        assert_eq!(e.takes(), Takes::Urls);
        assert!(!e.dbus_activatable && !e.terminal && !e.deleted);

        let en = parse_entry_in("firefox", FIREFOX, &[]).unwrap();
        assert_eq!(en.name, "Firefox");
        assert_eq!(en.actions[1].name, "New Private Window");
    }

    #[test]
    fn field_codes_are_filled_as_the_spec_says() {
        let mut e = parse_entry_in("firefox", FIREFOX, &[]).unwrap();
        e.path = PathBuf::from("/usr/share/applications/firefox.desktop");
        assert_eq!(e.command(None, &[]).unwrap(), ["firefox"]);
        assert_eq!(
            e.command(Some("new-private-window"), &["https://a.b".into()])
                .unwrap(),
            ["firefox", "--private-window", "https://a.b"]
        );
        assert!(e.command(Some("stray"), &[]).is_err());
        // %u takes a path as it is.
        assert_eq!(
            e.command(None, &["/tmp/a b.html".into()]).unwrap(),
            ["firefox", "/tmp/a b.html"]
        );

        e.exec = r#"viewer --name=%c %i %F -- "100%%" %k"#.into();
        e.icon = "eye".into();
        let argv = e
            .command(None, &["file:///tmp/a%20b.png".into(), "/tmp/c.png".into()])
            .unwrap();
        assert_eq!(
            argv,
            [
                "viewer",
                "--name=Firefox",
                "--icon",
                "eye",
                "/tmp/a b.png",
                "/tmp/c.png",
                "--",
                "100%",
                "/usr/share/applications/firefox.desktop"
            ]
        );
        assert_eq!(takes("app %F"), Takes::Files);
        assert_eq!(takes("app --x"), Takes::Nothing);

        assert_eq!(file_url("/tmp/a b/ç.png"), "file:///tmp/a%20b/%C3%A7.png");
        assert_eq!(
            url_path("file:///tmp/a%20b/%C3%A7.png").unwrap(),
            "/tmp/a b/ç.png"
        );
        assert_eq!(url_path("file://localhost/x").unwrap(), "/x");
        assert!(url_path("file://host/x").is_none() && url_path("https://x").is_none());
        assert_eq!(
            application_path("org.gnome.Char-Map"),
            "/org/gnome/Char_Map"
        );
    }

    #[test]
    fn escapes_lists_and_flags() {
        let e = parse_entry_in(
            "x",
            "[Desktop Entry]\nName=A\\sB\nExec=x\nMimeType=a/b\\;c;;d/e\nDBusActivatable=true\nTerminal=true\nHidden=true\n",
            &[],
        )
        .unwrap();
        assert_eq!(e.name, "A B");
        assert_eq!(e.mime_types, ["a/b;c", "d/e"]);
        assert!(e.dbus_activatable && e.terminal && e.deleted && e.hidden);
        // Keys before any group belong to none.
        assert!(parse_entry_in("y", "Name=Nope\n", &[]).is_none());
    }
}

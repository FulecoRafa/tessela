//! Sidecars (docs/adr/0035, layer 2): a manifest for an app installed some
//! other way. Past `[native]` (project.rs), what it says is here: where a
//! widget's data comes from (a **source**), what a click on one of its items
//! does, and how the parameters of an intent fill a URL or a command.
//!
//! A sidecar's widget has no code of its own: a template of the kit
//! (`packages/kit/sidecar/`) draws what `provider:source` reads, in one shape
//! for all of them, [`Data`]. A program's output becomes it as JSON or in the
//! format of xbar and Argos, which thousands of scripts already print.
//!
//! What is filled in from outside (an intent's parameters, an item's fields)
//! never changes what runs: a value is a whole argument, never an option, and
//! in a URL it is escaped unless it is the whole URL.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The templates of the kit, each a widget in `packages/kit/sidecar/`.
pub const TEMPLATES: [&str; 5] = ["count", "list", "progress", "buttons", "text"];

/// The entry of a template, in the kit every app imports as `@tessela`.
pub fn template_entry(template: &str) -> String {
    format!("@tessela/kit/sidecar/{template}.tsx")
}

/// What `provider:source` is told about the widget it serves, in
/// `TESSELA_SOURCE`: the manifest's, checked.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Spec {
    /// The app's name, and the desktop or Flatpak id its badge and bus names go by.
    pub app: String,
    pub app_id: String,
    pub title: String,
    pub template: String,
    pub source: SourceConfig,
    #[serde(default)]
    pub on_item: Option<OnItem>,
    /// A command's own temporary folder, in the app's data.
    pub tmp: PathBuf,
}

/// The least time between two reads of a command or a property.
const SOONEST: Duration = Duration::from_secs(5);

/// Where a widget's data comes from. Exactly one of `badge`, `dbus`, `file`
/// and `command`; `every`, `reads`, `writes` and `net` go with some of them.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    /// The count and progress the app puts on its launcher icon.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub badge: bool,
    /// A property of an object on the session bus that a process of the app owns.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dbus: Option<DbusSource>,
    /// A JSON or text file, read again when it changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// A program and its arguments, with no shell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// How often a command or a property is read again: `30s`, `5m`, `1h`.
    /// Without it, a command runs once and on a refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// What a command may read (`~/` is the home) and write. Nothing else of
    /// the home, on Linux.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    /// Whether a command may connect over the network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub net: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DbusSource {
    /// A well-known name (`org.example.App`), never a unique one.
    pub name: String,
    pub path: String,
    pub interface: String,
    pub property: String,
}

/// What a [`SourceConfig`] is, once checked.
pub enum Kind<'a> {
    Badge,
    Dbus(&'a DbusSource),
    File(&'a Path),
    Command,
}

impl SourceConfig {
    pub fn kind(&self) -> Kind<'_> {
        if let Some(d) = &self.dbus {
            Kind::Dbus(d)
        } else if let Some(f) = &self.file {
            Kind::File(Path::new(f))
        } else if self.command.is_some() {
            Kind::Command
        } else {
            Kind::Badge
        }
    }

    /// It runs a program of the user's: only a trusted app may say so.
    pub fn runs_code(&self) -> bool {
        self.command.is_some()
    }

    pub fn every(&self) -> Option<Duration> {
        self.every.as_deref().and_then(|e| duration(e).ok())
    }

    /// Exactly one kind, what goes with it, and every path absolute: `~/` is
    /// the home, `./` the sidecar's folder (for a script it brings).
    pub fn check(&mut self, root: &Path) -> anyhow::Result<()> {
        let named = [self.badge, self.dbus.is_some(), self.file.is_some(), self.command.is_some()];
        anyhow::ensure!(
            named.iter().filter(|n| **n).count() == 1,
            "a source names one of badge, dbus, file or command"
        );
        let command = self.command.is_some();
        anyhow::ensure!(
            command || (self.reads.is_empty() && self.writes.is_empty() && !self.net),
            "reads, writes and net are for a command source"
        );
        if let Some(every) = &self.every {
            anyhow::ensure!(command || self.dbus.is_some(), "every is for a command or dbus source: the others are followed as they change");
            let d = duration(every).map_err(anyhow::Error::msg)?;
            anyhow::ensure!(d >= SOONEST, "every = \"{every}\": not more often than every {}s", SOONEST.as_secs());
        }
        if let Some(d) = &self.dbus {
            anyhow::ensure!(
                d.name.split('.').count() >= 2 && d.name.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')),
                "dbus name '{}' is not a well-known bus name",
                d.name
            );
            anyhow::ensure!(
                d.path == "/" || (d.path.starts_with('/') && d.path[1..].split('/').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))),
                "dbus path '{}' is not an object path",
                d.path
            );
            anyhow::ensure!(
                d.interface.split('.').count() >= 2 && d.interface.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')),
                "dbus interface '{}' is not an interface name",
                d.interface
            );
            anyhow::ensure!(
                !d.property.is_empty() && d.property.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "dbus property '{}' is not a member name",
                d.property
            );
        }
        if let Some(f) = &mut self.file {
            *f = absolute(f, root).context("file")?.to_string_lossy().into_owned();
        }
        if let Some(argv) = &mut self.command {
            let program = argv.first().context("command is empty")?;
            anyhow::ensure!(!program.starts_with('-'), "command '{program}' is not a program");
            if program.contains('/') {
                argv[0] = absolute(program, root).context("command")?.to_string_lossy().into_owned();
            } else {
                anyhow::ensure!(
                    program.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)),
                    "command '{program}' is not a program's name"
                );
            }
            // Fixed in the manifest: nothing fills them.
            anyhow::ensure!(placeholders(argv).is_empty(), "a source's command has no {{placeholders}}: nothing fills them");
        }
        for list in [&mut self.reads, &mut self.writes] {
            for p in list.iter_mut() {
                *p = absolute(p, root).context("reads and writes")?.to_string_lossy().into_owned();
            }
        }
        Ok(())
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn reads(&self) -> impl Iterator<Item = &Path> {
        self.reads.iter().map(Path::new)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn writes(&self) -> impl Iterator<Item = &Path> {
        self.writes.iter().map(Path::new)
    }
}

/// `~/x` in the home, `./x` in the sidecar's folder, `/x` as it is. Nothing
/// relative otherwise, and no `..`: what is declared is what is reached.
fn absolute(path: &str, root: &Path) -> anyhow::Result<PathBuf> {
    let p = Path::new(path);
    anyhow::ensure!(
        !p.components().any(|c| c == std::path::Component::ParentDir),
        "'{path}' goes up with '..'"
    );
    if let Some(rest) = path.strip_prefix("~/") {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).context("no HOME for '~/'")?;
        return Ok(PathBuf::from(home).join(rest));
    }
    if let Some(rest) = path.strip_prefix("./") {
        return Ok(root.join(rest));
    }
    anyhow::ensure!(p.is_absolute(), "'{path}' is not absolute: start it with '/', '~/' or './'");
    anyhow::ensure!(p != Path::new("/"), "'/' is everything");
    Ok(p.to_path_buf())
}

/// `30s`, `5m`, `1h`.
pub fn duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("'{text}' is not a duration: a number and s, m or h, as in 5m");
    let (n, unit) = text.trim().split_at(text.trim().find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?);
    let n: u64 = n.parse().map_err(|_| bad())?;
    let secs = match unit.trim() {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return Err(bad()),
    };
    Ok(Duration::from_secs(secs))
}

/// What a click on an item does: open a URL or run a command, filled with the
/// item's fields (`{url}`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OnItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Vec<String>>,
}

impl OnItem {
    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.open.is_some() != self.run.is_some(), "on_item names one of open or run");
        check_action(self.open.as_deref(), self.run.as_deref())
    }
}

/// An `open` that is a URL once filled, or a `run` whose placeholders are
/// whole arguments after a program that is not one.
pub fn check_action(open: Option<&str>, run: Option<&[String]>) -> anyhow::Result<()> {
    if let Some(url) = open {
        anyhow::ensure!(url.trim() == url && !url.is_empty(), "open = '{url}' is not a URL");
        let probe = fill(url, &Fill::Probe).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(is_url(&probe), "open = '{url}' is not a URL: it starts with a scheme, as in https: or tg:");
    }
    if let Some(argv) = run {
        let program = argv.first().context("run is empty")?;
        anyhow::ensure!(!program.contains('{'), "run: the program is fixed, not '{program}'");
        anyhow::ensure!(
            program.chars().all(|c| c.is_ascii_alphanumeric() || "._+-/".contains(c)) && !program.starts_with('-'),
            "run: '{program}' is not a program"
        );
        for a in &argv[1..] {
            anyhow::ensure!(
                !a.contains('{') || whole_placeholder(a).is_some(),
                "run: '{a}' — a placeholder is a whole argument, as in \"{{url}}\""
            );
        }
    }
    Ok(())
}

/// The names of the placeholders in a command.
fn placeholders(argv: &[String]) -> Vec<&str> {
    argv.iter().filter_map(|a| whole_placeholder(a)).collect()
}

/// What an `open` or a `run` that [`check_action`] passed fills in.
pub fn fields<'a>(open: Option<&'a str>, run: Option<&'a [String]>) -> Vec<&'a str> {
    let mut out = run.map(placeholders).unwrap_or_default();
    let mut rest = open.unwrap_or("");
    while let Some(at) = rest.find(['{', '}']) {
        let tail = &rest[at..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            rest = &tail[2..];
            continue;
        }
        let Some(end) = tail.find('}') else { break };
        out.push(&tail[1..end]);
        rest = &tail[end + 1..];
    }
    out
}

fn whole_placeholder(arg: &str) -> Option<&str> {
    let name = arg.strip_prefix('{')?.strip_suffix('}')?;
    valid_field(name).then_some(name)
}

fn valid_field(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A scheme, then something, and no space or control character: what
/// `xdg-open` takes for a URL and not for a file or an option.
pub fn is_url(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else { return false };
    // What a click on a widget may open: never a local file, nor a page
    // made of what follows the scheme.
    if ["file", "data", "javascript"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
        return false;
    }
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        && !rest.is_empty()
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

enum Fill<'a> {
    /// Checking a template: every placeholder is a sample.
    Probe,
    Fields(&'a Map<String, Value>),
}

/// A field as text: a string, a number or a boolean.
fn field(fields: &Map<String, Value>, name: &str) -> Result<String, String> {
    match fields.get(name) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        Some(Value::Bool(b)) => Ok(b.to_string()),
        Some(_) => Err(format!("'{name}' is not a string, a number or a boolean")),
        None => Err(format!("there is no '{name}' to fill in")),
    }
}

/// `{name}` replaced; `{{` and `}}` are braces. The value is escaped as a part
/// of a URL, unless the placeholder is the whole template.
fn fill(template: &str, with: &Fill) -> Result<String, String> {
    if let Some(name) = whole_placeholder(template) {
        return match with {
            Fill::Probe => Ok("https://example.org".into()),
            Fill::Fields(f) => field(f, name),
        };
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if tail.starts_with('}') {
            return Err(format!("'{template}' has a '}}' that closes nothing"));
        }
        let end = tail.find('}').ok_or_else(|| format!("'{template}' has a '{{' that is not closed"))?;
        let name = &tail[1..end];
        if !valid_field(name) {
            return Err(format!("'{{{name}}}' is not a placeholder"));
        }
        let value = match with {
            Fill::Probe => "x".to_string(),
            Fill::Fields(f) => field(f, name)?,
        };
        out.push_str(&escape(&value));
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Percent-encoding of all but what is unreserved in a URL.
fn escape(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An `open` filled in: a URL, or why not.
pub fn fill_url(template: &str, fields: &Map<String, Value>) -> Result<String, String> {
    let url = fill(template, &Fill::Fields(fields))?;
    if is_url(&url) { Ok(url) } else { Err(format!("'{url}' is not a URL")) }
}

/// A `run` filled in. A value never starts with `-`: it would be an option.
pub fn fill_argv(argv: &[String], fields: &Map<String, Value>) -> Result<Vec<String>, String> {
    argv.iter()
        .map(|a| match whole_placeholder(a) {
            Some(name) => {
                let v = field(fields, name)?;
                if v.starts_with('-') {
                    Err(format!("'{v}' would be read as an option"))
                } else {
                    Ok(v)
                }
            }
            None => Ok(a.clone()),
        })
        .collect()
}

/// What an `open` or a `run` says, filled in by `fields`, done.
pub fn act(open: Option<&str>, run: Option<&[String]>, fields: &Map<String, Value>) -> Result<(), String> {
    match (open, run) {
        (Some(url), _) => open_url(&fill_url(url, fields)?),
        (_, Some(argv)) => start(&fill_argv(argv, fields)?),
        _ => Err("there is nothing to do".into()),
    }
}

pub fn open_url(url: &str) -> Result<(), String> {
    // Checked again: what is opened is a URL, never a file or an option.
    if !is_url(url) {
        return Err(format!("'{url}' is not a URL"));
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    start(&[opener.to_string(), url.to_string()])
}

/// What a click starts is the user's: it leaves this provider's process
/// group, so stopping the widget leaves it running.
pub fn start(argv: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let program = argv.first().ok_or("nothing to run")?;
    let mut c = std::process::Command::new(program);
    c.args(&argv[1..]).stdin(std::process::Stdio::null()).process_group(0);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("TESSELA_") {
            c.env_remove(k);
        }
    }
    let child = c.spawn().map_err(|e| format!("{program}: {e}"))?;
    crate::broker::reap(child, "a sidecar's command");
    Ok(())
}

/// What every template draws, whatever the source.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Data {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<f64>,
    /// From 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    pub urgent: bool,
    /// Each with a `title`, and what else the source gave (`url`, `href`,
    /// `subtitle`, `color`, `depth`).
    pub items: Vec<Map<String, Value>>,
}

/// The longest output read; past it, the rest is left.
pub const MAX_OUTPUT: usize = 1 << 20;

/// A program's output or a file: JSON if it is JSON, a number if it is one,
/// else xbar's format (plain text is a title and nothing else).
pub fn parse(text: &str) -> Data {
    let t = text.trim();
    if t.starts_with('{') || t.starts_with('[') || t.starts_with('"') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return from_json(v);
        }
    }
    if let Ok(n) = t.parse::<f64>() {
        return Data { count: n.is_finite().then_some(n), ..Data::default() };
    }
    xbar(text)
}

/// `[...]` is the items; `{ title, text, count, progress, urgent, items }` is
/// all of it; a number is a count and a string a text.
pub fn from_json(v: Value) -> Data {
    match v {
        Value::Array(list) => Data { items: list.into_iter().filter_map(item).collect(), ..Data::default() },
        Value::Object(mut o) => Data {
            title: o.get("title").and_then(text_of),
            text: o.get("text").and_then(text_of),
            count: o.get("count").and_then(Value::as_f64),
            progress: o.get("progress").and_then(Value::as_f64).map(|p| p.clamp(0.0, 1.0)),
            urgent: o.get("urgent").and_then(Value::as_bool).unwrap_or(false),
            items: match o.remove("items") {
                Some(Value::Array(list)) => list.into_iter().filter_map(item).collect(),
                _ => Vec::new(),
            },
        },
        Value::Number(n) => Data { count: n.as_f64(), ..Data::default() },
        Value::String(s) => Data { text: Some(s), ..Data::default() },
        Value::Bool(b) => Data { text: Some(b.to_string()), ..Data::default() },
        Value::Null => Data::default(),
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// An object keeps its fields, and gets a `title` from `name` or `label` if
/// it has none; a string or a number is the title.
fn item(v: Value) -> Option<Map<String, Value>> {
    let mut o = match v {
        Value::Object(o) => o,
        other => {
            let mut o = Map::new();
            o.insert("title".into(), Value::String(text_of(&other)?));
            return Some(o);
        }
    };
    if !o.get("title").is_some_and(Value::is_string) {
        let title = ["title", "name", "label"].iter().find_map(|k| o.get(*k).and_then(text_of)).unwrap_or_default();
        o.insert("title".into(), Value::String(title));
    }
    Some(o)
}

/// The parameters of an xbar line kept: what shows it and where it leads.
/// `bash`, `shell` and `terminal` are not: what a click runs is the
/// manifest's to say, and the output's only to fill in.
const XBAR_KEPT: [&str; 5] = ["href", "color", "refresh", "length", "iconName"];

/// xbar and Argos: lines before `---` are the title (the first) and more of
/// it; those after are the menu, `--` deeper for each level, `| key=value`
/// after the text.
pub fn xbar(text: &str) -> Data {
    let mut header: Vec<Map<String, Value>> = Vec::new();
    let mut items = Vec::new();
    let mut in_menu = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim() == "---" {
            in_menu = true;
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let mut rest = line;
        let mut depth = 0;
        if in_menu {
            while let Some(r) = rest.strip_prefix("--") {
                depth += 1;
                rest = r;
            }
            if rest.trim() == "---" || rest.trim() == "-" {
                continue;
            }
        }
        let (label, params) = match rest.split_once('|') {
            Some((l, p)) => (l.trim(), xbar_params(p)),
            None => (rest.trim(), Vec::new()),
        };
        let mut o = Map::new();
        o.insert("title".into(), Value::String(label.to_string()));
        for (k, v) in params {
            if !XBAR_KEPT.contains(&k.as_str()) {
                continue;
            }
            let v = match (k.as_str(), v.as_str()) {
                ("refresh", "true") => Value::Bool(true),
                ("refresh", _) => Value::Bool(false),
                _ => Value::String(v),
            };
            o.insert(k, v);
        }
        if let Some(href) = o.get("href").and_then(Value::as_str) {
            if !is_url(href) {
                o.remove("href");
            }
        }
        if in_menu {
            o.insert("depth".into(), Value::from(depth));
            items.push(o);
        } else {
            header.push(o);
        }
    }
    let title = header.first().and_then(|h| h.get("title")).and_then(text_of);
    let more: Vec<String> = header.iter().skip(1).filter_map(|h| h.get("title").and_then(text_of)).collect();
    let count = title.as_deref().and_then(leading_number);
    Data { title, text: (!more.is_empty()).then(|| more.join("\n")), count, progress: None, urgent: false, items }
}

/// `key=value key="a value" key='a value'`.
fn xbar_params(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim().to_string();
        let after = &rest[eq + 1..];
        let (value, next) = match after.chars().next() {
            Some(q @ ('"' | '\'')) => match after[1..].find(q) {
                Some(end) => (after[1..end + 1].to_string(), &after[end + 2..]),
                None => (after[1..].to_string(), ""),
            },
            _ => {
                let end = after.find(char::is_whitespace).unwrap_or(after.len());
                (after[..end].to_string(), &after[end..])
            }
        };
        if !key.is_empty() && !key.contains(char::is_whitespace) {
            out.push((key, value));
        }
        rest = next.trim_start();
    }
    out
}

/// "3", "3 PRs", "12 novas": a count.
fn leading_number(title: &str) -> Option<f64> {
    let word = title.split_whitespace().next()?;
    word.parse::<f64>().ok().filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn the_fields_an_action_fills() {
        let run = ["gh".to_string(), "{repo}".into(), "--web".into()];
        assert_eq!(fields(None, Some(&run)), ["repo"]);
        assert_eq!(fields(Some("https://x/{{a}}/{b}?q={c}"), None), ["b", "c"]);
        assert!(fields(None, None).is_empty());
    }

    #[test]
    fn every_template_is_in_the_kit() {
        let kit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages");
        for t in TEMPLATES {
            let entry = template_entry(t);
            let file = kit.join(entry.trim_start_matches("@tessela/"));
            assert!(file.is_file(), "{t}: no {}", file.display());
        }
    }

    #[test]
    fn a_source_names_one_thing_and_what_goes_with_it() {
        let root = Path::new("/apps/gh");
        let load = |toml: &str| -> anyhow::Result<SourceConfig> {
            let mut s: SourceConfig = toml::from_str(toml)?;
            s.check(root)?;
            Ok(s)
        };
        assert!(load("badge = true").is_ok());
        assert!(load("").is_err());
        assert!(load("badge = true\nfile = '/x'").is_err());
        assert!(load("badge = true\nnet = true").is_err(), "net goes with a command");
        assert!(load("badge = true\nevery = '5m'").is_err());

        let s = load("command = ['gh', 'pr', 'list']\nevery = '5m'\nreads = ['~/.config/gh']\nnet = true").unwrap();
        assert!(s.runs_code());
        assert_eq!(s.every(), Some(Duration::from_secs(300)));
        let home = std::env::var("HOME").unwrap();
        assert_eq!(s.reads, vec![format!("{home}/.config/gh")]);

        let s = load("command = ['./weather.sh']").unwrap();
        assert_eq!(s.command.unwrap()[0], "/apps/gh/weather.sh");
        assert!(load("command = ['../x']").is_err());
        assert!(load("command = ['gh', '{user}']").is_err(), "nothing fills a source's command");
        assert!(load("command = ['--x']").is_err());
        assert!(load("command = ['gh']\nevery = '1s'").is_err());
        assert!(load("command = ['gh']\nreads = ['relative']").is_err());
        assert!(load("command = ['gh']\nwrites = ['/']").is_err());

        assert!(load("file = 'status.json'").is_err());
        assert!(load("file = '~/.cache/x/status.json'").is_ok());

        let ok = "dbus = { name = 'org.example.App', path = '/org/example/App', interface = 'org.example.App', property = 'Unread' }";
        assert!(load(ok).is_ok());
        assert!(load(&format!("{ok}\nevery = '30s'")).is_ok());
        assert!(load(&ok.replace("org.example.App'", ":1.42'")).is_err());
        assert!(load(&ok.replace("/org/example/App", "org/x")).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(duration("2h"), Ok(Duration::from_secs(7200)));
        assert!(duration("5").is_err());
        assert!(duration("m").is_err());
        assert!(duration("5d").is_err());
    }

    #[test]
    fn a_value_fills_a_place_and_changes_nothing_else() {
        let f = obj(json!({ "user": "a&b c", "url": "https://github.com/x/y/pull/1", "n": 7, "opt": "--exec=rm" }));
        assert_eq!(fill_url("tg://resolve?domain={user}", &f).unwrap(), "tg://resolve?domain=a%26b%20c");
        assert_eq!(fill_url("{url}", &f).unwrap(), "https://github.com/x/y/pull/1");
        assert!(fill_url("{user}", &f).is_err(), "a whole value that is no URL is refused");
        assert!(fill_url("{missing}", &f).is_err());
        assert_eq!(fill_url("https://x/{{a}}/{n}", &f).unwrap(), "https://x/{a}/7");

        let argv = vec!["gh".to_string(), "pr".into(), "view".into(), "{n}".into()];
        assert_eq!(fill_argv(&argv, &f).unwrap(), ["gh", "pr", "view", "7"]);
        assert!(fill_argv(&["gh".to_string(), "{opt}".into()], &f).is_err());

        assert!(check_action(Some("tg://resolve?domain={user}"), None).is_ok());
        assert!(check_action(Some("{url}"), None).is_ok());
        assert!(check_action(Some("resolve/{user}"), None).is_err());
        assert!(check_action(Some("https://x/{bad name}"), None).is_err());
        assert!(check_action(None, Some(&["gh".into(), "issue".into(), "create".into(), "--web".into()])).is_ok());
        assert!(check_action(None, Some(&["gh".into(), "--repo={repo}".into()])).is_err());
        assert!(check_action(None, Some(&["{prog}".into()])).is_err());
        assert!(OnItem { open: Some("{url}".into()), run: Some(vec!["x".into()]) }.check().is_err());
    }

    #[test]
    fn urls() {
        assert!(is_url("https://example.org"));
        assert!(is_url("tg://resolve?domain=x"));
        assert!(is_url("mailto:a@b"));
        assert!(!is_url("/etc/passwd"));
        assert!(!is_url("-x:y"));
        assert!(!is_url("https://a b"));
        assert!(!is_url("1http:x"));
        assert!(!is_url("https:"));
        assert!(!is_url("file:///home/x/run.desktop"));
        assert!(!is_url("FILE:/x"));
        assert!(!is_url("javascript:alert(1)"));
    }

    #[test]
    fn output_as_json() {
        let d = parse(r#"[{"title":"Fix the bar","url":"https://x/1"},{"name":"Other"},"plain",3]"#);
        assert_eq!(d.items.len(), 4);
        assert_eq!(d.items[0]["url"], "https://x/1");
        assert_eq!(d.items[1]["title"], "Other");
        assert_eq!(d.items[2]["title"], "plain");
        assert_eq!(d.items[3]["title"], "3");

        let d = parse(r#"{"title":"Build","progress":1.7,"count":2,"urgent":true,"items":[{"title":"a"}]}"#);
        assert_eq!(d.title.as_deref(), Some("Build"));
        assert_eq!(d.progress, Some(1.0));
        assert_eq!(d.count, Some(2.0));
        assert!(d.urgent);
        assert_eq!(d.items.len(), 1);

        assert_eq!(parse("  42\n").count, Some(42.0));
        assert_eq!(parse("\"hi\"").text.as_deref(), Some("hi"));
    }

    #[test]
    fn output_as_xbar() {
        let out = "☀ 23°C | color=orange\nSão Paulo\n---\nAmanhã: 25°C\nAbrir previsão | href=https://wttr.in/sp bash=/bin/rm param1=-rf\n--Detalhes | href='https://wttr.in/sp?format=v2' refresh=true\n-----\nAtualizar | refresh=true\n";
        let d = parse(out);
        assert_eq!(d.title.as_deref(), Some("☀ 23°C"));
        assert_eq!(d.text.as_deref(), Some("São Paulo"));
        assert_eq!(d.count, None);
        assert_eq!(d.items.len(), 4);
        assert_eq!(d.items[0]["title"], "Amanhã: 25°C");
        assert_eq!(d.items[1]["href"], "https://wttr.in/sp");
        assert!(d.items[1].get("bash").is_none(), "what runs is the manifest's to say");
        assert_eq!(d.items[2]["depth"], 1);
        assert_eq!(d.items[2]["href"], "https://wttr.in/sp?format=v2");
        assert_eq!(d.items[2]["refresh"], true);
        assert_eq!(d.items[3]["refresh"], true);

        let d = parse("3 PRs\n---\nfix bar | href=/etc/passwd\n");
        assert_eq!(d.count, Some(3.0));
        assert!(d.items[0].get("href").is_none(), "only a URL is a link");

        let d = parse("just a line");
        assert_eq!(d.title.as_deref(), Some("just a line"));
        assert!(d.items.is_empty());
    }
}

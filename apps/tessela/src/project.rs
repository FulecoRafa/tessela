//! `tessela.toml`: a project's surfaces, plugins, provider and theme.
//!
//! ```toml
//! name = "my-shell"
//! id = "io.github.me.MyShell"          # identity of an installed app (docs/adr/0024)
//! trust = "trusted"                    # "system", "trusted" or "confined" (default)
//! font = "Inter"
//! themes = ["../my-kit/theme.toml"]   # [dark] and [light] tokens, merged in order (confined: inside the project)
//!
//! [surfaces.bar]                       # one extension per surface
//! entry = "src/surfaces/bar.tsx"       # relative to the project
//! capabilities = ["context", "state"]
//! memory_mb = 32                       # optional limits, as in widget.toml
//!
//! [plugins.audio]                      # a service the runner keeps alive
//! command = ["python3", "plugins/audio.py"]
//!
//! [plugins.services]                   # one process serving several sockets
//! command = ["services/target/release/my-services"]   # relative paths: inside the project
//! services = ["network", "power"]     # waited for before the first render
//!
//! [provider]                           # a plugin that does not decide for itself:
//! name = "notes"                       # the guest reaches it through a gate (gate.rs)
//! [provider.permissions."notes.write"]
//! title = "Escrever nas suas notas"    # what the user reads when asked
//! scoped = true                        # asked per value of a call's argument...
//! scope_arg = "notebook"               # ...this one ("path" if not said)
//! [provider.methods]                   # what is not here is denied
//! add = "notes.write"
//! [provider.topics]                    # likewise, for what can be subscribed to
//! notebooks = "notes.index"            # never scoped: a topic has no arguments
//!
//! [imports]                            # packages: import { Icon } from "@kit/Icon"
//! kit = "../my-kit"                     # a directory, relative to the project
//!
//! [[intents]]                          # what other apps may ask this one to do
//! name = "open-folder"
//! title = "Abrir pasta"
//! params = { path = "string" }        # string, number or boolean; a surface
//!                                      # answers with onIntent("open-folder", fn)
//! # Or, with no code to answer (a sidecar, docs/adr/0035), the params fill one of:
//! # open = "tg://resolve?domain={user}"   a URL, opened by the system
//! # run = ["gh", "issue", "create"]       a program (trusted apps), whole arguments
//!
//! [[widgets]]                          # what other apps may show
//! name = "recent"
//! title = "Pastas recentes"
//! entry = "src/widgets/recent.tsx"
//! capabilities = ["provider:files"]
//!
//! [theme.dark]                         # tokens for "$name" colors (override the files)
//! surface = "#232834"
//! [theme.light]
//! surface = "#FCFCFC"
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use crate::sidecar::{OnItem, SourceConfig};
use serde::Deserialize;
use tessela::core::Limits;
use tessela::host::Entry;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub trust: Trust,
    #[serde(default)]
    pub intents: Vec<IntentConfig>,
    #[serde(default)]
    pub widgets: Vec<WidgetConfig>,
    #[serde(default)]
    pub settings: Vec<SettingsConfig>,
    #[serde(default)]
    pub font: Option<String>,
    /// None for a sidecar, whose app draws its own windows (docs/adr/0035).
    #[serde(default)]
    pub surfaces: BTreeMap<String, SurfaceConfig>,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginConfig>,
    #[serde(default)]
    pub provider: Option<ProviderConfig>,
    /// An app with a binary of its own, outside the runner (docs/adr/0027).
    #[serde(default)]
    pub native: Option<NativeConfig>,
    #[serde(default)]
    pub imports: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub themes: Vec<PathBuf>,
    #[serde(default)]
    pub theme: ThemeConfig,
    #[serde(skip)]
    pub root: PathBuf,
    /// Set while running one widget (`--widget`): sockets and state of its
    /// own, beside those of the running app.
    #[serde(skip)]
    pub instance: Option<String>,
    /// Set while running one sidecar widget: what `provider:source` reads.
    #[serde(skip)]
    pub source: Option<crate::sidecar::Spec>,
}

/// How much the system trusts a project (docs/adr/0024). `Confined` is refused
/// what it may not declare, the broker asks the user about its calls and, on
/// Linux, it runs in a sandbox (confine.rs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    System,
    Trusted,
    #[default]
    Confined,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentConfig {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// Answered without the app: a URL its params fill, which the system opens…
    #[serde(default)]
    pub open: Option<String>,
    /// …or a program they are arguments of. Only a trusted app runs one.
    #[serde(default)]
    pub run: Option<Vec<String>>,
}

/// `$XDG_DATA_HOME`, or `~/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))
}

impl IntentConfig {
    /// `open` or `run`, not both, filled only by its own params.
    fn check_action(&self, trust: Trust) -> anyhow::Result<()> {
        if self.open.is_none() && self.run.is_none() {
            return Ok(());
        }
        anyhow::ensure!(self.open.is_none() || self.run.is_none(), "open or run, not both");
        crate::sidecar::check_action(self.open.as_deref(), self.run.as_deref())?;
        for field in crate::sidecar::fields(self.open.as_deref(), self.run.as_deref()) {
            anyhow::ensure!(self.params.contains_key(field), "'{{{field}}}' is none of its params");
        }
        anyhow::ensure!(
            self.run.is_none() || trust != Trust::Confined,
            "it runs a program of yours, so the app must say trust = \"trusted\" and be let run"
        );
        Ok(())
    }

    /// Every declared parameter, of its type, and nothing else.
    pub fn check(&self, params: &serde_json::Value) -> Result<(), String> {
        let empty = serde_json::Map::new();
        let given = match params {
            serde_json::Value::Null => &empty,
            serde_json::Value::Object(o) => o,
            _ => return Err("params must be an object".into()),
        };
        if let Some(extra) = given.keys().find(|k| !self.params.contains_key(*k)) {
            return Err(format!("{}: unknown parameter '{extra}'", self.name));
        }
        for (name, kind) in &self.params {
            let v = given.get(name).ok_or_else(|| format!("{}: missing parameter '{name}'", self.name))?;
            let fits = match kind.as_str() {
                "string" => v.is_string(),
                "number" => v.is_number(),
                _ => v.is_boolean(),
            };
            if !fits {
                return Err(format!("{}: parameter '{name}' must be a {kind}", self.name));
            }
        }
        Ok(())
    }
}

/// A page of settings, drawn by Settings from a schema (settings.rs).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsConfig {
    pub title: String,
    pub schema: String,
    /// The desktop's own, read by every app; only for a system app.
    #[serde(default)]
    pub global: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetConfig {
    pub name: String,
    pub title: String,
    /// Its code. A sidecar's widget has none: a `template` of the kit draws
    /// what its `source` reads (docs/adr/0035, sidecar.rs).
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub source: Option<SourceConfig>,
    /// What a click on an item does, filled with its fields.
    #[serde(default)]
    pub on_item: Option<OnItem>,
}

impl WidgetConfig {
    /// Code, or a template and a source, and nothing that runs a program
    /// unless the app is trusted with it.
    fn check(&mut self, trust: Trust, root: &Path) -> anyhow::Result<()> {
        let name = &self.name;
        anyhow::ensure!(valid_name(name), "widget name '{name}' must be [a-zA-Z0-9_-]");
        let Some(template) = &self.template else {
            anyhow::ensure!(
                self.source.is_none() && self.on_item.is_none(),
                "widget {name}: source and on_item go with a template"
            );
            let entry = self.entry.as_deref().with_context(|| format!("widget {name}: it needs an entry, or a template and a source"))?;
            anyhow::ensure!(inside_project(entry), "widget {name}: entry must be a path inside the project");
            return Ok(());
        };
        anyhow::ensure!(self.entry.is_none(), "widget {name}: an entry or a template, not both");
        anyhow::ensure!(
            crate::sidecar::TEMPLATES.contains(&template.as_str()),
            "widget {name}: no template '{template}': there are {}",
            crate::sidecar::TEMPLATES.join(", ")
        );
        anyhow::ensure!(self.capabilities.is_empty(), "widget {name}: a template asks for nothing but its source");
        let source = self.source.as_mut().with_context(|| format!("widget {name}: a template needs a source"))?;
        source.check(root).with_context(|| format!("widget {name}: source"))?;
        if let Some(on) = &self.on_item {
            on.check().with_context(|| format!("widget {name}: on_item"))?;
        }
        let runs = source.runs_code() || self.on_item.as_ref().is_some_and(|o| o.run.is_some());
        anyhow::ensure!(
            !runs || trust != Trust::Confined,
            "widget {name} runs a program of yours, so the app must say trust = \"trusted\" and be let run"
        );
        Ok(())
    }

    /// The program this widget runs, as the person who lets the app run
    /// should see it.
    pub fn commands(&self) -> Vec<String> {
        let source = self.source.as_ref().and_then(|s| s.command.as_ref());
        let on_item = self.on_item.as_ref().and_then(|o| o.run.as_ref());
        source.into_iter().chain(on_item).map(|argv| argv.join(" ")).collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceConfig {
    pub entry: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub memory_mb: Option<usize>,
    pub budget_ms: Option<u64>,
    pub calls_per_sec: Option<u32>,
    pub max_resources: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfig {
    pub command: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// The services (sockets) it serves, when it is not just the one named
    /// like the plugin: the runner waits for them before the first render
    /// and devtools shows which are up.
    #[serde(default)]
    pub services: Vec<String>,
    /// Where its sockets go, when not with the project's other services.
    #[serde(skip)]
    pub services_dir: Option<PathBuf>,
    /// Its own sandbox, when it is the `[provider]` of a confined app.
    #[serde(skip)]
    pub sandbox: Option<crate::confine::PluginRules>,
}

/// `[native]`: what this app is when it runs by itself, one of four.
///
/// - `binary` (docs/adr/0027): an executable of its own. The broker knows it
///   by this file when it connects, and `tessela open` starts it with a
///   connection of its own.
/// - `desktop`, `flatpak`, `command` (docs/adr/0035): a program installed
///   some other way, which this manifest is a sidecar of. `tessela open`
///   starts it in the app's scope and hands it nothing: it does not speak to
///   the broker.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeConfig {
    /// Absolute, or relative to the project. Resolved when the manifest loads.
    #[serde(default)]
    pub binary: Option<PathBuf>,
    /// The id of an installed desktop entry, started by its `Exec`.
    #[serde(default)]
    pub desktop: Option<String>,
    /// An installed Flatpak: `flatpak run <id>`.
    #[serde(default)]
    pub flatpak: Option<String>,
    /// A program's name, looked up in `PATH`.
    #[serde(default)]
    pub command: Option<String>,
    /// For a `command` that draws in a terminal (a TUI): started in one.
    #[serde(default)]
    pub terminal: bool,
    /// What `tessela open` passes it, before the arguments it was given.
    #[serde(default)]
    pub args: Vec<String>,
}

/// How `tessela open` starts an app with `[native]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch<'a> {
    Binary(&'a Path),
    Desktop(&'a str),
    Flatpak(&'a str),
    /// The program, and whether it needs a terminal.
    Command(&'a str, bool),
}

impl NativeConfig {
    /// Which of the four it is. A manifest that loaded has exactly one.
    pub fn launch(&self) -> Launch<'_> {
        match (&self.binary, &self.desktop, &self.flatpak, &self.command) {
            (Some(b), ..) => Launch::Binary(b),
            (_, Some(d), ..) => Launch::Desktop(d),
            (_, _, Some(f), _) => Launch::Flatpak(f),
            (_, _, _, Some(c)) => Launch::Command(c, self.terminal),
            _ => unreachable!("a [native] that loaded names what it starts"),
        }
    }

    /// Its own executable, when it has one: only that kind talks to the broker.
    pub fn own_binary(&self) -> Option<&Path> {
        self.binary.as_deref()
    }

    fn check(&mut self, trust: Trust, root: &Path) -> anyhow::Result<()> {
        let named = [self.binary.is_some(), self.desktop.is_some(), self.flatpak.is_some(), self.command.is_some()];
        anyhow::ensure!(
            named.iter().filter(|n| **n).count() == 1,
            "[native] names one of binary, desktop, flatpak or command"
        );
        anyhow::ensure!(!self.terminal || self.command.is_some(), "[native]: terminal = true is for a command");
        anyhow::ensure!(
            self.desktop.is_none() || self.args.is_empty(),
            "[native]: a desktop entry says its own command, so args are for binary, flatpak and command"
        );
        if let Some(binary) = &mut self.binary {
            // Its code runs as the user's, wherever it was started from: nothing to confine.
            anyhow::ensure!(
                trust != Trust::Confined,
                "[native]: an app with a binary of its own runs outside any sandbox, so it says trust = \"trusted\""
            );
            anyhow::ensure!(!binary.as_os_str().is_empty(), "[native]: binary is empty");
            *binary = root.join(&*binary);
        }
        if let Some(id) = &self.desktop {
            let id = id.strip_suffix(".desktop").unwrap_or(id);
            anyhow::ensure!(
                !id.is_empty() && !id.starts_with('-') && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                "[native]: desktop = \"{id}\" is not a desktop entry's id"
            );
            self.desktop = Some(id.to_string());
        }
        if let Some(id) = &self.flatpak {
            anyhow::ensure!(
                id.split('.').count() >= 3 && id.split('.').all(valid_name),
                "[native]: flatpak = \"{id}\" is not a Flatpak's id (org.example.App)"
            );
        }
        if let Some(c) = &self.command {
            anyhow::ensure!(
                !c.is_empty() && !c.starts_with(['-', '.']) && c.chars().all(|ch| ch.is_ascii_alphanumeric() || "._+-".contains(ch)),
                "[native]: command = \"{c}\" is a program's name, looked up in PATH"
            );
        }
        Ok(())
    }
}

/// What a plugin's guest may ask of it, and which permission each thing needs
/// (docs/adr/0024). Whatever is not listed never reaches the plugin.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub name: String,
    #[serde(default)]
    pub permissions: BTreeMap<String, PermissionConfig>,
    #[serde(default)]
    pub methods: BTreeMap<String, String>,
    #[serde(default)]
    pub topics: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionConfig {
    pub title: String,
    #[serde(default)]
    pub scoped: bool,
    #[serde(default)]
    pub scope_arg: Option<String>,
}

impl PermissionConfig {
    pub fn scope_arg(&self) -> &str {
        self.scope_arg.as_deref().unwrap_or("path")
    }
}

const MAX_PERMISSIONS: usize = 64;
const MAX_ENTRIES: usize = 256;
const MAX_TITLE_CHARS: usize = 120;

fn valid_permission(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Invisible or reordering characters would show the user something other
/// than what the manifest says.
fn valid_title(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= MAX_TITLE_CHARS && !s.chars().any(hidden)
}

/// What draws nothing, moves what comes after it, or breaks the line.
pub(crate) fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

impl ProviderConfig {
    fn check(&self, plugins: &BTreeMap<String, PluginConfig>) -> anyhow::Result<()> {
        let name = &self.name;
        anyhow::ensure!(tessela::unix::valid_service_name(name), "provider '{name}': a name is [a-z0-9_-]");
        // Grants go by the provider's name: one of ours must stay ours.
        anyhow::ensure!(!crate::providers::official(name), "provider '{name}': the name of an official provider");
        let serving: Vec<_> = plugins
            .iter()
            .filter(|(n, c)| c.services.contains(name) || (c.services.is_empty() && *n == name))
            .collect();
        let [(plugin, config)] = serving[..] else {
            anyhow::bail!("provider '{name}': exactly one plugin must serve it");
        };
        anyhow::ensure!(
            config.services.len() <= 1,
            "provider '{name}': plugin {plugin} serves other sockets too, which nothing would guard"
        );
        anyhow::ensure!(self.permissions.len() <= MAX_PERMISSIONS, "provider '{name}': too many permissions");
        anyhow::ensure!(self.methods.len() + self.topics.len() <= MAX_ENTRIES, "provider '{name}': too many methods and topics");
        for (permission, p) in &self.permissions {
            anyhow::ensure!(valid_permission(permission), "provider '{name}': permission name '{permission}' must be [a-zA-Z0-9_.-]");
            anyhow::ensure!(
                valid_title(&p.title),
                "provider '{name}': the title of {permission} must be 1 to {MAX_TITLE_CHARS} visible characters"
            );
            if let Some(arg) = &p.scope_arg {
                anyhow::ensure!(p.scoped, "provider '{name}': {permission} is not scoped, yet has a scope_arg");
                anyhow::ensure!(valid_name(arg), "provider '{name}': scope_arg '{arg}' must be [a-zA-Z0-9_-]");
            }
        }
        for (method, permission) in &self.methods {
            anyhow::ensure!(valid_permission(method), "provider '{name}': method name '{method}' must be [a-zA-Z0-9_.-]");
            anyhow::ensure!(
                self.permissions.contains_key(permission),
                "provider '{name}': method {method} needs {permission}, which is not declared"
            );
        }
        for (topic, permission) in &self.topics {
            anyhow::ensure!(valid_permission(topic), "provider '{name}': topic name '{topic}' must be [a-zA-Z0-9_.-]");
            let p = self.permissions.get(permission);
            let p = p.with_context(|| format!("provider '{name}': topic {topic} needs {permission}, which is not declared"))?;
            anyhow::ensure!(!p.scoped, "provider '{name}': topic {topic} has no arguments to scope {permission} by");
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeConfig {
    #[serde(default)]
    pub dark: HashMap<String, String>,
    #[serde(default)]
    pub light: HashMap<String, String>,
}

pub(crate) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// All a confined project may ask for: what touches nothing outside itself,
/// and the official providers that ask the broker. Anything else would act on
/// the desktop with no one to ask (`provider:registry` runs any app's intents).
const CONFINED_MAY_ASK: &[&str] = &[
    "context",
    "state",
    "timer",
    "provider:files",
    "provider:settings",
    "provider:media",
    "provider:network",
    "provider:power",
    "provider:notifications",
    "provider:tray",
    "provider:badges",
    "provider:search",
    "provider:secrets",
    "provider:source",
];

/// Whether a capability takes a guest to the service called `service`: by
/// either of its two names, or by a wildcard (`Grants::allows`).
fn reaches(capability: &str, service: &str) -> bool {
    matches!(capability.split_once(':'), Some(("provider" | "service", s)) if s == service || s == "*")
}

/// Names that mean something to the system, whatever the case: a folder
/// name is not case sensitive everywhere. `global` is the settings space of
/// the whole desktop, and `settings` the app that shows the broker's questions.
fn check_reserved(name: &str, trust: Trust) -> anyhow::Result<()> {
    anyhow::ensure!(!name.eq_ignore_ascii_case(crate::settings::GLOBAL), "the name '{name}' is reserved: it is the settings of the whole desktop");
    anyhow::ensure!(
        !name.eq_ignore_ascii_case("settings") || trust == Trust::System,
        "the name '{name}' is reserved for the system's Settings app"
    );
    Ok(())
}

/// A manifest or a theme, read by whoever scans the installed apps.
const MAX_MANIFEST_FILE: u64 = 256 << 10;
const MAX_THEMES: usize = 16;

/// What a manifest names can be anything: only a regular file is read, and only
/// so much of one. Opened without waiting, so that a FIFO is refused, not waited on.
pub fn read_limited(path: &Path, max: u64) -> anyhow::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file(), "not a regular file");
    anyhow::ensure!(meta.len() <= max, "larger than {max} bytes");
    let mut text = String::new();
    file.take(max).read_to_string(&mut text)?;
    Ok(text)
}

fn inside_project(entry: &str) -> bool {
    !entry.starts_with('/') && !entry.split('/').any(|c| c == "..")
}

/// Where `@tessela/...` lives: `$TESSELA_PACKAGES`, next to an installed
/// binary, or this checkout.
fn packages_dir() -> Option<PathBuf> {
    let installed = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.parent()?.join("share/tessela/packages")));
    std::env::var_os("TESSELA_PACKAGES")
        .map(PathBuf::from)
        .into_iter()
        .chain(installed)
        .chain([Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages")])
        .find(|d| d.is_dir())
}

/// An app that is not there because its manifest would not load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenManifest {
    pub path: PathBuf,
    pub error: String,
}

/// What of `now` has not been said since it was last so, keeping `told` for
/// the next time. One that was fixed is forgotten: broken again, it is news.
fn to_tell(told: &mut Vec<BrokenManifest>, now: &[BrokenManifest]) -> Vec<BrokenManifest> {
    let news = now.iter().filter(|b| !told.contains(b)).cloned().collect();
    *told = now.to_vec();
    news
}

impl Project {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let root = dir
            .canonicalize()
            .with_context(|| format!("no project at {}", dir.display()))?;
        let file = root.join("tessela.toml");
        let text = read_limited(&file, MAX_MANIFEST_FILE)
            .with_context(|| format!("reading {}", file.display()))?;
        let mut p: Project =
            toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        anyhow::ensure!(
            valid_name(&p.name),
            "project name '{}' must be [a-zA-Z0-9_-]",
            p.name
        );
        check_reserved(&p.name, p.trust)?;
        anyhow::ensure!(
            p.provider.as_ref().is_none_or(|d| !d.name.eq_ignore_ascii_case(crate::broker::TESSELA)),
            "the provider name '{}' is reserved: a request under it would be a request to run unconfined",
            crate::broker::TESSELA
        );
        for name in p.surfaces.keys().chain(p.plugins.keys()) {
            anyhow::ensure!(valid_name(name), "name '{name}' must be [a-zA-Z0-9_-]");
        }
        let mut served = std::collections::BTreeSet::new();
        for (name, plugin) in &p.plugins {
            for s in &plugin.services {
                anyhow::ensure!(
                    valid_name(s),
                    "plugin {name}: service name '{s}' must be [a-zA-Z0-9_-]"
                );
                anyhow::ensure!(
                    served.insert(s.clone()),
                    "service '{s}' is declared by two plugins"
                );
            }
        }
        for (name, s) in &p.surfaces {
            anyhow::ensure!(
                inside_project(&s.entry),
                "surface {name}: entry must be a path inside the project"
            );
        }
        for intent in &p.intents {
            anyhow::ensure!(valid_name(&intent.name), "intent name '{}' must be [a-zA-Z0-9_-]", intent.name);
            for (param, kind) in &intent.params {
                anyhow::ensure!(
                    matches!(kind.as_str(), "string" | "number" | "boolean"),
                    "intent {}: parameter '{param}' has unknown type '{kind}'",
                    intent.name
                );
            }
            intent.check_action(p.trust).with_context(|| format!("intent {}", intent.name))?;
        }
        for w in &mut p.widgets {
            w.check(p.trust, &root)?;
        }
        for t in &p.settings {
            anyhow::ensure!(inside_project(&t.schema), "settings {}: schema must be a path inside the project", t.title);
            anyhow::ensure!(!t.global || p.trust == Trust::System, "settings {}: only a system app has global settings", t.title);
        }
        if let Some(id) = &p.id {
            anyhow::ensure!(
                id.split('.').count() >= 3 && id.split('.').all(valid_name),
                "id '{id}' must look like org.example.App"
            );
        }
        p.check_capabilities()?;
        if p.trust == Trust::System {
            let real = dir.canonicalize()?;
            anyhow::ensure!(
                Self::system_dirs().iter().any(|d| real.starts_with(d)),
                "trust = \"system\" is for what comes with tessela (share/tessela/apps or $TESSELA_SYSTEM_APPS)"
            );
        }
        if let Some(provider) = &p.provider {
            provider.check(&p.plugins)?;
        }
        if let Some(native) = &mut p.native {
            native.check(p.trust, &root)?;
        }
        if p.trust == Trust::Confined {
            // Only one that answers to the broker: the others have no gate.
            let gated = |(name, c): (&String, &PluginConfig)| {
                p.provider.as_ref().is_some_and(|d| c.services.contains(&d.name) || (c.services.is_empty() && *name == d.name))
            };
            anyhow::ensure!(
                p.plugins.iter().all(gated),
                "a confined project cannot declare plugins other than its [provider]: they run unsandboxed"
            );
        }
        for (name, dir) in p.imports.iter_mut() {
            anyhow::ensure!(
                valid_name(name),
                "import name '{name}' must be [a-zA-Z0-9_-]"
            );
            let full = root.join(&*dir);
            *dir = full
                .canonicalize()
                .with_context(|| format!("import '{name}': no directory {}", full.display()))?;
            let packages = packages_dir().and_then(|d| d.canonicalize().ok());
            anyhow::ensure!(
                p.trust != Trust::Confined || dir.starts_with(&root) || packages.is_some_and(|k| dir.starts_with(k)),
                "a confined project imports from itself or the packages only, and '{name}' is {}",
                dir.display()
            );
        }
        // The kit's theme first, then theme files, then the manifest's own
        // tokens on top. `@tessela` is always there, unless declared otherwise.
        let packages = packages_dir();
        if let Some(dir) = &packages {
            p.imports
                .entry("tessela".into())
                .or_insert(dir.canonicalize()?);
        }
        anyhow::ensure!(p.themes.len() <= MAX_THEMES, "more than {MAX_THEMES} themes");
        for f in &p.themes {
            anyhow::ensure!(
                p.trust != Trust::Confined || inside_project(&f.to_string_lossy()),
                "a confined project's themes stay inside the project: {}",
                f.display()
            );
        }
        let builtin = packages.iter().map(|d| d.join("kit/theme.toml"));
        let mut theme = ThemeConfig::default();
        for path in builtin.chain(p.themes.iter().map(|f| root.join(f))) {
            let text = read_limited(&path, MAX_MANIFEST_FILE)
                .with_context(|| format!("theme {}", path.display()))?;
            let t: ThemeConfig =
                toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
            theme.dark.extend(t.dark);
            theme.light.extend(t.light);
        }
        theme.dark.extend(std::mem::take(&mut p.theme.dark));
        theme.light.extend(std::mem::take(&mut p.theme.light));
        p.theme = theme;
        for (scheme, tokens) in [("dark", &p.theme.dark), ("light", &p.theme.light)] {
            for (k, v) in tokens {
                anyhow::ensure!(
                    tessela::view::styled::parse_hex(v).is_some(),
                    "theme.{scheme}.{k}: '{v}' is not a #rrggbb color"
                );
            }
        }
        p.root = root;
        Ok(p)
    }

    /// `--name`: this run under a name of its own (docs/adr/0024).
    pub fn rename(&mut self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(valid_name(name), "--name must be [a-zA-Z0-9_-]");
        check_reserved(name, self.trust)?;
        self.name = name.to_string();
        Ok(())
    }

    /// A name belongs to the root it is installed from (docs/adr/0024). The
    /// broker, the settings and the sockets know an app by its name, so another
    /// root under that name would inherit its trust, grants and values. A name
    /// no one installed is free: the broker treats it as confined.
    pub fn check_identity(&self) -> anyhow::Result<()> {
        self.check_identity_among(&Self::installed())
    }

    fn check_identity_among(&self, installed: &[Project]) -> anyhow::Result<()> {
        // Ignoring case: on some systems both would share one folder.
        let owner = installed.iter().find(|p| p.name.eq_ignore_ascii_case(&self.name));
        if let Some(owner) = owner {
            anyhow::ensure!(
                owner.root == self.root,
                "'{}' is the app installed at {}, and this is {}: run it with --name, as a copy with an identity of its own",
                self.name,
                owner.root.display(),
                self.root.display()
            );
        }
        Ok(())
    }

    /// Over what the surfaces ask and what the widgets ask, which become
    /// surfaces under `--widget`.
    fn check_capabilities(&self) -> anyhow::Result<()> {
        let surfaces = self.surfaces.values().map(|s| &s.capabilities);
        let widgets = self.widgets.iter().map(|w| &w.capabilities);
        for c in surfaces.chain(widgets).flatten() {
            anyhow::ensure!(
                !reaches(c, "permissions") || self.trust == Trust::System,
                "only a system app can use {c}: it reaches the permissions provider, which is how decisions get made"
            );
            // Its own [provider] comes through the gate, by name: never a wildcard.
            let own = self.provider.as_ref().is_some_and(|d| c.split_once(':').is_some_and(|(_, s)| s == d.name) && reaches(c, &d.name));
            anyhow::ensure!(
                self.trust != Trust::Confined || own || CONFINED_MAY_ASK.contains(&c.as_str()),
                "a confined project, which is what one without `trust` is, cannot use {c}: it may ask for {}, and its own [provider]",
                CONFINED_MAY_ASK.join(", ")
            );
        }
        Ok(())
    }

    /// What an official provider is told: whose it is, and for `source`, what
    /// the widget reads.
    fn provider_env(&self, name: &str) -> anyhow::Result<HashMap<String, String>> {
        let mut env = HashMap::from([("TESSELA_APP".to_string(), self.name.clone())]);
        if name == "source" {
            let spec = self.source.as_ref().context("provider:source is a sidecar widget's: its template and source say what it reads")?;
            env.insert("TESSELA_SOURCE".into(), serde_json::to_string(spec)?);
        }
        Ok(env)
    }

    /// Starts the official providers the surfaces ask for, as plugins of this
    /// run (`tessela provider <name>`), unless the project serves them itself.
    pub fn add_providers(&mut self) -> anyhow::Result<()> {
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        let asked: std::collections::BTreeSet<&str> = self
            .surfaces
            .values()
            .flat_map(|s| &s.capabilities)
            .filter_map(|c| c.strip_prefix("provider:"))
            .collect();
        let mut added = Vec::new();
        for name in asked {
            let served = self
                .plugins
                .iter()
                .any(|(n, c)| n == name || c.services.iter().any(|s| s == name));
            if served {
                continue;
            }
            anyhow::ensure!(
                crate::providers::official(name),
                "provider:{name}: no official provider has this name and no plugin serves it"
            );
            added.push((
                format!("provider-{name}"),
                PluginConfig {
                    command: vec![exe.clone(), "provider".into(), name.into()],
                    env: self.provider_env(name)?,
                    services: vec![name.into()],
                    services_dir: None,
                    sandbox: None,
                },
            ));
        }
        if let Some(name) = self.provider.as_ref().map(|d| d.name.clone()) {
            let gated = self.runtime_dir().join("gated");
            let data = self.data_dir();
            {
                use std::os::unix::fs::DirBuilderExt;
                // Even what it names its files says something.
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&data)?;
            }
            let plugin = self.plugins.iter_mut().find(|(n, c)| c.services.contains(&name) || (c.services.is_empty() && **n == name));
            let (_, plugin) = plugin.context("a declared provider has its plugin")?;
            plugin.services = vec![name.clone()];
            plugin.services_dir = Some(gated.clone());
            plugin.env.insert("TESSELA_APP".into(), self.name.clone());
            plugin.env.insert("TESSELA_DATA_DIR".into(), data.to_string_lossy().into_owned());
            added.push((
                format!("gate-{name}"),
                PluginConfig {
                    command: vec![exe.clone(), "gate".into(), self.root.to_string_lossy().into_owned()],
                    env: HashMap::from([
                        ("TESSELA_APP".to_string(), self.name.clone()),
                        ("TESSELA_GATE_UPSTREAM".to_string(), gated.to_string_lossy().into_owned()),
                    ]),
                    services: vec![name],
                    services_dir: None,
                    sandbox: None,
                },
            ));
        }
        self.plugins.extend(added);
        Ok(())
    }

    /// Where a system app may live: not a claim a manifest can make for itself.
    fn system_dirs() -> Vec<PathBuf> {
        let bundled = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.join("share/tessela/apps")));
        std::env::var_os("TESSELA_SYSTEM_APPS")
            .iter()
            .flat_map(std::env::split_paths)
            .chain(bundled)
            .filter_map(|d| d.canonicalize().ok())
            .collect()
    }

    /// The file the kernel names for this app's process, when it has `[native]`:
    /// what a binary that connects to the broker is compared with. Links are
    /// followed, as the kernel does; one not there yet is nobody's.
    pub fn native_binary(&self) -> Option<PathBuf> {
        self.native.as_ref()?.own_binary()?.canonicalize().ok()
    }

    /// The id the desktop knows this app by: `id`, or else its name (both
    /// valid desktop app ids). The scope `tessela open` puts it in carries it.
    pub fn desktop_id(&self) -> &str {
        self.id.as_deref().unwrap_or(&self.name)
    }

    /// Replaces the surfaces with this one widget, for `--widget`.
    pub fn only_widget(&mut self, name: &str) -> anyhow::Result<()> {
        let at = self.widgets.iter().position(|w| w.name == name);
        let w = at.map(|i| self.widgets.remove(i)).with_context(|| format!("{} offers no widget '{name}'", self.name))?;
        let (entry, capabilities) = match (&w.template, w.source) {
            (Some(template), Some(source)) => {
                self.source = Some(crate::sidecar::Spec {
                    app: self.name.clone(),
                    app_id: self.native.as_ref().and_then(|n| n.desktop.clone().or_else(|| n.flatpak.clone())).unwrap_or_else(|| self.desktop_id().to_string()),
                    title: w.title.clone(),
                    template: template.clone(),
                    source,
                    on_item: w.on_item,
                    tmp: self.data_dir().join("tmp"),
                });
                (crate::sidecar::template_entry(template), vec!["provider:source".to_string()])
            }
            _ => (w.entry.unwrap_or_default(), w.capabilities),
        };
        self.surfaces = BTreeMap::from([(
            w.name.clone(),
            SurfaceConfig {
                entry,
                capabilities,
                memory_mb: None,
                budget_ms: None,
                calls_per_sec: None,
                max_resources: None,
            },
        )]);
        self.instance = Some(widget_instance(name));
        self.check_capabilities()
    }

    /// The projects installed on this system (docs/adr/0024): the system's
    /// own first, so that nothing can stand in for them, then under
    /// `$TESSELA_APPS` (a list, like `PATH`), `$XDG_DATA_HOME/tessela/apps` or
    /// `share/tessela/apps` next to the binary.
    pub fn installed() -> Vec<Project> {
        Self::scan().0
    }

    /// `$XDG_DATA_HOME/tessela/apps`: where the user's own go, from the
    /// catalog or `tessela wrap`.
    pub fn user_dir() -> Option<PathBuf> {
        Some(data_home()?.join("tessela/apps"))
    }

    /// The desktop entry a sidecar is for: its own, or the one its Flatpak
    /// exports, which has the Flatpak's id.
    pub fn wrapped_entry(&self) -> Option<&str> {
        match self.native.as_ref()?.launch() {
            Launch::Desktop(id) => Some(id.strip_suffix(".desktop").unwrap_or(id)),
            Launch::Flatpak(id) => Some(id),
            Launch::Binary(_) | Launch::Command(..) => None,
        }
    }

    /// [`installed`](Self::installed), and the manifests that would not load.
    /// A process rescans for as long as it lives and each answer may be the
    /// same as the last: a problem is logged when it appears or changes.
    pub fn scan() -> (Vec<Project>, Vec<BrokenManifest>) {
        static TOLD: std::sync::Mutex<Vec<BrokenManifest>> = std::sync::Mutex::new(Vec::new());
        let listed = std::env::var_os("TESSELA_APPS");
        let bundled = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.join("share/tessela/apps")));
        let dirs = Self::system_dirs()
            .into_iter()
            .chain(listed.iter().flat_map(std::env::split_paths))
            .chain([Self::user_dir(), bundled].into_iter().flatten());
        let (apps, broken) = Self::first_with_each_name(dirs);
        for b in to_tell(&mut TOLD.lock().unwrap(), &broken) {
            log::warn!("{}: {}", b.path.display(), b.error);
        }
        (apps, broken)
    }

    /// In the order of `dirs`, by path inside each. The first with a name wins,
    /// and a broken manifest is one app missing, not an error.
    fn first_with_each_name(dirs: impl Iterator<Item = PathBuf>) -> (Vec<Project>, Vec<BrokenManifest>) {
        let mut seen = std::collections::BTreeSet::new();
        let mut apps: BTreeMap<String, Project> = BTreeMap::new();
        let mut broken = Vec::new();
        for dir in dirs.filter_map(|d| d.canonicalize().ok()).filter(|d| seen.insert(d.clone())) {
            let Ok(read) = std::fs::read_dir(dir) else { continue };
            let mut entries: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
            entries.sort();
            for entry in entries.iter().filter(|e| e.join("tessela.toml").is_file()) {
                match Project::load(entry) {
                    Ok(p) => {
                        apps.entry(p.name.clone()).or_insert(p);
                    }
                    Err(e) => broken.push(BrokenManifest { path: entry.clone(), error: format!("{e:#}") }),
                }
            }
        }
        (apps.into_values().collect(), broken)
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.surfaces
            .iter()
            .map(|(name, s)| {
                let d = Limits::default();
                // These reach outside the app: a confined one may only ask for less.
                let confined = self.trust == Trust::Confined;
                Entry {
                    name: name.clone(),
                    root: self.root.clone(),
                    file: s.entry.clone(),
                    capabilities: s.capabilities.clone(),
                    packages: self
                        .imports
                        .iter()
                        .map(|(n, d)| (n.clone(), d.clone()))
                        .collect(),
                    limits: Limits {
                        memory_bytes: s.memory_mb.map(|m| m << 20).unwrap_or(32 << 20),
                        budget: s.budget_ms.map(Duration::from_millis).unwrap_or(d.budget),
                        calls_per_sec: s.calls_per_sec.unwrap_or(d.calls_per_sec).min(if confined { d.calls_per_sec } else { u32::MAX }),
                        max_resources: s.max_resources.unwrap_or(d.max_resources).min(if confined { d.max_resources } else { usize::MAX }),
                        ..d
                    },
                }
            })
            .collect()
    }

    /// `$XDG_RUNTIME_DIR/tessela/<name>` (else the temp dir, per user on
    /// macOS): sockets of this project's services.
    pub fn runtime_dir(&self) -> PathBuf {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        PathBuf::from(runtime).join("tessela").join(self.instance_name())
    }

    /// The same app as `only_widget` will make of it, as far as its files go.
    pub fn as_widget(mut self, name: &str) -> Project {
        self.instance = Some(widget_instance(name));
        self
    }

    /// What this app said on stderr when nobody started it by hand (see
    /// `fresh_stderr`). One file per instance, beside its sockets.
    pub fn stderr_log(&self) -> PathBuf {
        self.runtime_dir().join("stderr.log")
    }

    /// A stderr for a child about to run this app: nobody is looking, so a crash
    /// has to land somewhere. Empty, because only the last run is of interest,
    /// unless a run is still writing there: the new one will only hand over to
    /// it. A widget's host has no lock to ask, and may be the one writing, so its
    /// log is not emptied at all. The run itself keeps it from growing
    /// (`keep_stderr_log_short`).
    pub fn fresh_stderr(&self) -> Stdio {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let path = self.stderr_log();
        let file = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.runtime_dir())
            // Appending, so that whoever cuts it does not leave the others writing
            // past the end, with a hole behind them.
            .and_then(|()| std::fs::File::options().create(true).append(true).mode(0o600).open(&path))
            .and_then(|file| if self.instance.is_some() || self.running() { Ok(file) } else { file.set_len(0).map(|()| file) });
        file.map_or_else(
            |e| {
                log::warn!("{}: {e}", path.display());
                Stdio::null()
            },
            Stdio::from,
        )
    }

    /// Whether the run named by the instance lock is alive. Reads it without
    /// taking it, which would look like a run to one starting right then. The pid
    /// may be a stranger's by now, and then a log just goes uncut once.
    fn running(&self) -> bool {
        let Ok(pid) = std::fs::read_to_string(self.runtime_dir().join("instance.lock")) else { return false };
        // SAFETY: signal 0 only asks whether the process is there.
        pid.trim().parse::<libc::pid_t>().is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
    }

    /// Keeps this run's stderr log short while the run lasts, for an app that
    /// logs for weeks into a directory that is often memory. Only when stderr
    /// really is that file: someone's `2> my.log` is theirs.
    pub fn keep_stderr_log_short(&self) {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        let path = self.stderr_log();
        let ours = || -> std::io::Result<bool> {
            let stderr = std::fs::File::from(std::io::stderr().as_fd().try_clone_to_owned()?).metadata()?;
            let log = std::fs::metadata(&path)?;
            Ok((stderr.dev(), stderr.ino()) == (log.dev(), log.ino()))
        };
        if !ours().unwrap_or(false) {
            return;
        }
        let _ = std::thread::Builder::new().name("stderr-log".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                if let Err(e) = cut_log(&path, MAX_STDERR_LOG) {
                    log::warn!("{}: {e}", path.display());
                    return;
                }
            }
        });
    }

    fn instance_name(&self) -> String {
        match &self.instance {
            // A dot, which no name has: an app called `files-widget-recent`
            // is not that widget of `files`, and gets none of its sockets.
            Some(i) => format!("{}.{i}", self.name),
            None => self.name.clone(),
        }
    }

    /// Where the running app (not this instance) receives intents.
    pub fn intents_socket(&self) -> PathBuf {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        runtime.join("tessela").join(&self.name).join("intents.sock")
    }

    fn state_base() -> PathBuf {
        let base = std::env::var("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
            });
        base.join("tessela")
    }

    /// `~/.local/state/tessela/<name>/state.json`: values saved with `shared(..., { store: true })`.
    pub fn state_file(&self) -> PathBuf {
        Self::state_base().join(self.instance_name()).join("state.json")
    }

    /// `~/.local/state/tessela/.data/<name>`: all a provider is meant to keep
    /// (docs/adr/0024). One per app, whichever instance runs it, and out of the
    /// app's state: only the gate stands between the app and this. No name starts
    /// with a dot, so this is nobody's state.
    pub fn data_dir(&self) -> PathBuf {
        Self::state_base().join(".data").join(&self.name)
    }
}

/// A log this size holds the last crash and what led to it, many times over.
const MAX_STDERR_LOG: u64 = 1 << 20;

fn widget_instance(name: &str) -> String {
    format!("widget-{name}")
}

/// Past `max` bytes, keeps the last half, from a line's start. The writers append,
/// so what they write next lands after it.
fn cut_log(path: &Path, max: u64) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::File::options().read(true).append(true).open(path)?;
    let len = file.metadata()?.len();
    if len <= max {
        return Ok(());
    }
    file.seek(SeekFrom::Start(len - max / 2))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    let line = tail.iter().position(|b| *b == b'\n').map_or(0, |at| at + 1);
    file.set_len(0)?;
    file.write_all(b"(older lines were dropped)\n")?;
    file.write_all(&tail[line..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stderr_log_starts_empty_and_stays_short() {
        let dir = std::env::temp_dir().join(format!("tessela-stderr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stderr.log");
        let lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, &lines).unwrap();

        cut_log(&path, lines.len() as u64).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), lines, "under the limit it is left alone");

        cut_log(&path, 1000).unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.len() < 600, "{}", kept.len());
        assert!(kept.starts_with("(older lines were dropped)\nline "), "{kept}");
        assert!(kept.ends_with("line 999\n"), "{kept}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn project(toml: &str) -> anyhow::Result<Project> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tessela-project-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tessela.toml"), toml).unwrap();
        Project::load(&dir)
    }

    #[test]
    fn a_plugin_may_declare_several_services_once_each() {
        let ok = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces]\n[plugins.all]\ncommand = [\"bin/all\"]\nservices = [\"audio\", \"power\"]\n",
        )
        .unwrap();
        assert_eq!(ok.plugins["all"].services, ["audio", "power"]);
        let twice = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces]\n[plugins.a]\ncommand = [\"a\"]\nservices = [\"audio\"]\n[plugins.b]\ncommand = [\"b\"]\nservices = [\"audio\", \"x\"]\n",
        );
        assert!(
            twice
                .unwrap_err()
                .to_string()
                .contains("declared by two plugins")
        );
        let bad = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces]\n[plugins.a]\ncommand = [\"a\"]\nservices = [\"../x\"]\n",
        );
        assert!(bad.is_err());
    }

    #[test]
    fn a_native_app_runs_outside_any_sandbox() {
        let ok = project("name = \"n\"\ntrust = \"trusted\"\n[surfaces]\n[native]\nbinary = \"bin/n\"\nargs = [\"--x\"]\n").unwrap();
        let native = ok.native.as_ref().unwrap();
        let binary = native.own_binary().unwrap();
        assert!(binary.is_absolute() && binary.ends_with("bin/n"));
        assert_eq!(native.launch(), Launch::Binary(binary));
        assert_eq!(native.args, ["--x"]);
        assert_eq!(ok.native_binary(), None, "no such file yet");
        let confined = project("name = \"n\"\ntrust = \"confined\"\n[surfaces]\n[native]\nbinary = \"bin/n\"\n");
        assert!(confined.unwrap_err().to_string().contains("outside any sandbox"));
        assert!(project("name = \"n\"\ntrust = \"trusted\"\n[surfaces]\n[native]\nbinary = \"\"\n").is_err());
    }

    #[test]
    fn a_sidecar_points_at_a_program_installed_otherwise() {
        let desktop = project("name = \"t\"\n[native]\ndesktop = \"org.telegram.desktop.desktop\"\n").unwrap();
        assert!(desktop.surfaces.is_empty(), "a sidecar has no surfaces");
        assert_eq!(desktop.trust, Trust::Confined, "starting an installed app runs nothing new");
        let native = desktop.native.as_ref().unwrap();
        assert_eq!(native.launch(), Launch::Desktop("org.telegram.desktop"));
        assert_eq!(native.own_binary(), None, "it never speaks to the broker");
        assert_eq!(desktop.native_binary(), None);

        let flatpak = project("name = \"f\"\n[native]\nflatpak = \"org.gnome.Calculator\"\nargs = [\"--x\"]\n").unwrap();
        assert_eq!(flatpak.native.as_ref().unwrap().launch(), Launch::Flatpak("org.gnome.Calculator"));
        let tui = project("name = \"b\"\n[native]\ncommand = \"btop\"\nterminal = true\n").unwrap();
        assert_eq!(tui.native.as_ref().unwrap().launch(), Launch::Command("btop", true));

        let refused = |toml: &str, why: &str| {
            let e = project(toml).unwrap_err().to_string();
            assert!(e.contains(why), "{toml}: {e}");
        };
        refused("name = \"x\"\n[native]\n", "names one of");
        refused("name = \"x\"\n[native]\ncommand = \"gh\"\nflatpak = \"a.b.C\"\n", "names one of");
        refused("name = \"x\"\n[native]\ncommand = \"/usr/bin/gh\"\n", "looked up in PATH");
        refused("name = \"x\"\n[native]\ncommand = \"-gh\"\n", "looked up in PATH");
        refused("name = \"x\"\n[native]\nflatpak = \"telegram\"\n", "Flatpak's id");
        refused("name = \"x\"\n[native]\ndesktop = \"../x\"\n", "desktop entry's id");
        refused("name = \"x\"\n[native]\ndesktop = \"a.b\"\nargs = [\"-x\"]\n", "says its own command");
        refused("name = \"x\"\n[native]\ndesktop = \"a.b\"\nterminal = true\n", "for a command");
    }

    #[test]
    fn a_confined_project_declares_no_plugins() {
        let ok = project("name = \"p\"\ntrust = \"confined\"\n[surfaces]\n").unwrap();
        assert_eq!(ok.trust, Trust::Confined);
        let refused = project(
            "name = \"p\"\ntrust = \"confined\"\n[surfaces]\n[plugins.a]\ncommand = [\"a\"]\n",
        );
        assert!(refused.unwrap_err().to_string().contains("confined"));
    }

    #[test]
    fn a_widget_asks_for_no_more_than_a_surface_could() {
        let widget = |trust: &str, cap: &str| {
            project(&format!(
                "name = \"p\"\ntrust = \"{trust}\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"W\"\nentry = \"w.tsx\"\ncapabilities = [\"{cap}\"]\n"
            ))
        };
        assert!(widget("trusted", "provider:permissions").unwrap_err().to_string().contains("system"));
        assert!(widget("confined", "provider:registry").unwrap_err().to_string().contains("registry"));
    }

    fn with_provider(provider: &str) -> anyhow::Result<Project> {
        project(&format!(
            "name = \"p\"\ntrust = \"confined\"\n[surfaces]\n[plugins.notes]\ncommand = [\"node\"]\n{provider}"
        ))
    }

    const NOTES: &str = "[provider]\nname = \"notes\"\n[provider.permissions.\"notes.read\"]\ntitle = \"Ler\"\n[provider.methods]\nlist = \"notes.read\"\n";

    #[test]
    fn a_confined_project_may_bring_its_provider_and_nothing_else() {
        let p = with_provider(NOTES).unwrap();
        assert_eq!(p.provider.unwrap().methods["list"], "notes.read");
        let other = with_provider(&format!("{NOTES}[plugins.more]\ncommand = [\"x\"]\n"));
        assert!(other.unwrap_err().to_string().contains("other than its [provider]"));
    }

    #[test]
    fn a_provider_declaration_is_checked() {
        let bad = |extra: &str, says: &str| {
            let e = with_provider(extra).unwrap_err();
            assert!(format!("{e:#}").contains(says), "{e:#} should say {says}");
        };
        bad("[provider]\nname = \"notes\"\nfoo = 1\n", "unknown field");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"A\"\nwhat = 1\n", "unknown field");
        bad("[provider]\nname = \"Notes\"\n", "[a-z0-9_-]");
        bad("[provider]\nname = \"elsewhere\"\n", "exactly one plugin");
        bad("[provider]\nname = \"notes\"\n[provider.methods]\nlist = \"nope\"\n", "not declared");
        bad("[provider]\nname = \"notes\"\n[provider.topics]\nall = \"nope\"\n", "not declared");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.\"a b\"]\ntitle = \"A\"\n", "permission name");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"\"\n", "title");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"Ler\\u202Earquivos\"\n", "title");
        bad(&format!("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"{}\"\n", "x".repeat(121)), "title");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"A\"\nscope_arg = \"x\"\n", "not scoped");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"A\"\nscoped = true\nscope_arg = \"a/b\"\n", "scope_arg");
        bad("[provider]\nname = \"notes\"\n[provider.permissions.a]\ntitle = \"A\"\nscoped = true\n[provider.topics]\nall = \"a\"\n", "no arguments");
    }

    #[test]
    fn no_provider_may_ask_in_the_name_of_tessela() {
        for name in ["tessela", "Tessela"] {
            let err = with_provider(&NOTES.replace("\"notes\"", &format!("\"{name}\""))).unwrap_err();
            assert!(err.to_string().contains("reserved"), "{err}");
        }
    }

    #[test]
    fn a_provider_cannot_take_an_official_name() {
        let p = project(
            "name = \"p\"\n[surfaces]\n[plugins.files]\ncommand = [\"x\"]\n[provider]\nname = \"files\"\n",
        );
        assert!(p.unwrap_err().to_string().contains("official"));
    }

    #[test]
    fn a_provider_guards_the_only_socket_of_its_plugin() {
        let p = project(
            "name = \"p\"\n[surfaces]\n[plugins.all]\ncommand = [\"x\"]\nservices = [\"notes\", \"other\"]\n[provider]\nname = \"notes\"\n",
        );
        assert!(p.unwrap_err().to_string().contains("other sockets"));
    }

    #[test]
    fn contributions_stay_inside_the_project() {
        let bad = project(
            "name = \"p\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"W\"\nentry = \"../w.tsx\"\n",
        );
        assert!(bad.unwrap_err().to_string().contains("inside the project"));
    }

    #[test]
    fn intent_params_follow_the_manifest() {
        let p = project(
            "name = \"p\"\n[surfaces]\n[[intents]]\nname = \"i\"\ntitle = \"I\"\nparams = { path = \"string\", n = \"number\" }\n",
        )
        .unwrap();
        let i = &p.intents[0];
        assert!(i.check(&serde_json::json!({ "path": "/", "n": 1 })).is_ok());
        assert!(i.check(&serde_json::json!({ "path": "/" })).unwrap_err().contains("missing"));
        assert!(i.check(&serde_json::json!({ "path": 1, "n": 1 })).unwrap_err().contains("must be"));
        assert!(i.check(&serde_json::json!({ "path": "/", "n": 1, "x": 0 })).unwrap_err().contains("unknown"));
        assert!(i.check(&serde_json::json!([1])).is_err());
        let bad = project(
            "name = \"q\"\n[surfaces]\n[[intents]]\nname = \"i\"\ntitle = \"I\"\nparams = { a = \"date\" }\n",
        );
        assert!(bad.unwrap_err().to_string().contains("unknown type"));
    }

    #[test]
    fn a_sidecar_intent_opens_or_runs_what_its_params_fill() {
        let intent = |trust: &str, rest: &str| {
            project(&format!(
                "name = \"s\"\ntrust = \"{trust}\"\n[native]\ncommand = \"gh\"\n[[intents]]\nname = \"i\"\ntitle = \"I\"\nparams = {{ user = \"string\" }}\n{rest}\n"
            ))
            .map_err(|e| format!("{e:#}"))
        };
        let p = intent("confined", "open = \"tg://resolve?domain={user}\"").unwrap();
        assert_eq!(p.intents[0].open.as_deref(), Some("tg://resolve?domain={user}"));
        assert!(intent("trusted", "run = [\"gh\", \"repo\", \"view\", \"{user}\"]").is_ok());
        for (trust, rest, says) in [
            ("confined", "run = [\"gh\", \"{user}\"]", "trust = \"trusted\""),
            ("trusted", "open = \"https://x/{user}\"\nrun = [\"gh\"]", "not both"),
            ("trusted", "open = \"https://x/{who}\"", "'{who}' is none of its params"),
            ("trusted", "run = [\"gh\", \"--repo={user}\"]", "whole argument"),
            ("trusted", "open = \"{user}/x\"", "not a URL"),
        ] {
            let err = intent(trust, rest).unwrap_err();
            assert!(err.contains("intent i") && err.contains(says), "{rest}: {err}");
        }
    }

    #[test]
    fn only_a_system_app_reaches_the_permissions_provider() {
        for cap in ["provider:permissions", "service:permissions", "provider:*", "service:*"] {
            for trust in ["trusted", "confined"] {
                let surface = format!("name = \"p\"\ntrust = \"{trust}\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"{cap}\"]\n");
                assert!(project(&surface).is_err(), "surface, {trust}, {cap}");
                let widget = format!(
                    "name = \"p\"\ntrust = \"{trust}\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"w\"\nentry = \"w.tsx\"\ncapabilities = [\"{cap}\"]\n"
                );
                assert!(project(&widget).is_err(), "widget, {trust}, {cap}");
            }
        }
        assert!(project("name = \"p\"\ntrust = \"trusted\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"service:audio\"]\n").is_ok());
    }

    #[test]
    fn a_project_that_says_nothing_is_confined() {
        let p = project("name = \"p\"\n[surfaces]\n").unwrap();
        assert_eq!(p.trust, Trust::Confined);
        let asked = project("name = \"p\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"service:audio\"]\n");
        assert!(asked.unwrap_err().to_string().contains("without `trust`"));
    }

    #[test]
    fn a_sidecar_widget_is_a_template_and_a_source() {
        let sidecar = |trust: &str, widget: &str| {
            project(&format!(
                "name = \"gh\"\ntrust = \"{trust}\"\n[native]\ncommand = \"gh\"\nterminal = true\n[[widgets]]\nname = \"w\"\ntitle = \"PRs\"\n{widget}\n"
            ))
        };
        let badge = "template = \"count\"\nsource = { badge = true }";
        sidecar("confined", badge).unwrap();
        assert!(sidecar("confined", "template = \"pie\"\nsource = { badge = true }").unwrap_err().to_string().contains("no template"));
        assert!(sidecar("confined", "template = \"count\"").is_err(), "a template needs a source");
        assert!(sidecar("confined", "entry = \"w.tsx\"\nsource = { badge = true }").is_err());
        assert!(sidecar("confined", "entry = \"w.tsx\"\ntemplate = \"count\"\nsource = { badge = true }").is_err());
        assert!(sidecar("confined", &format!("{badge}\ncapabilities = [\"provider:files\"]")).is_err());
        assert!(sidecar("confined", "title2 = 1").is_err());

        let command = "template = \"list\"\nsource = { command = [\"gh\", \"pr\", \"list\", \"--json\", \"title,url\"], every = \"5m\", net = true }\non_item = { open = \"{url}\" }";
        assert!(sidecar("confined", command).unwrap_err().to_string().contains("trust"), "a command is a program of the user's");
        let run = "template = \"list\"\nsource = { badge = true }\non_item = { run = [\"gh\", \"pr\", \"view\", \"{number}\"] }";
        assert!(sidecar("confined", run).is_err());

        let mut p = sidecar("trusted", command).unwrap();
        assert_eq!(p.widgets[0].commands(), ["gh pr list --json title,url"]);
        p.only_widget("w").unwrap();
        let surface = &p.surfaces["w"];
        assert_eq!(surface.entry, "@tessela/kit/sidecar/list.tsx");
        assert_eq!(surface.capabilities, ["provider:source"]);
        let env = p.provider_env("source").unwrap();
        let spec: crate::sidecar::Spec = serde_json::from_str(&env["TESSELA_SOURCE"]).unwrap();
        assert_eq!(spec.app, "gh");
        assert_eq!(spec.template, "list");
        assert_eq!(spec.source.every(), Some(Duration::from_secs(300)));
        assert_eq!(spec.on_item.unwrap().open.as_deref(), Some("{url}"));
        assert!(spec.tmp.ends_with("gh/tmp"));
    }

    #[test]
    fn a_widget_run_is_checked_too() {
        let mut p = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"w\"\nentry = \"w.tsx\"\ncapabilities = [\"service:audio\"]\n",
        )
        .unwrap();
        p.widgets[0].capabilities = vec!["service:permissions".into()];
        assert!(p.only_widget("w").is_err());
    }

    #[test]
    fn a_confined_project_asks_only_for_what_is_listed() {
        let with = |cap: &str| {
            project(&format!(
                "name = \"p\"\ntrust = \"confined\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"{cap}\"]\n"
            ))
        };
        for cap in CONFINED_MAY_ASK {
            assert!(with(cap).is_ok(), "{cap}");
        }
        for cap in [
            "apps", "apps:launch", "apps:*", "hyprland", "hyprland:dispatch", "system", "tray", "provider:registry",
            "service:files", "service:audio",
        ] {
            assert!(with(cap).is_err(), "{cap}");
        }
    }

    #[test]
    fn a_confined_project_reaches_its_own_provider_by_name() {
        let with = |cap: &str| {
            project(&format!(
                "name = \"p\"\ntrust = \"confined\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"{cap}\"]\n\
                 [plugins.mine]\ncommand = [\"x\"]\n[provider]\nname = \"mine\"\n"
            ))
        };
        assert!(with("provider:mine").is_ok());
        assert!(with("service:mine").is_ok());
        for cap in ["service:*", "provider:*", "service:other", "mine"] {
            assert!(with(cap).is_err(), "{cap}");
        }
    }

    #[test]
    fn a_confined_project_imports_from_itself() {
        let with = |trust: &str, dir: &str| {
            project(&format!("name = \"p\"\ntrust = \"{trust}\"\n[surfaces]\n[imports]\nkit = \"{dir}\"\n"))
        };
        assert!(with("confined", ".").is_ok());
        assert!(with("confined", "/").is_err());
        assert!(with("confined", "..").is_err());
        assert!(with("trusted", "..").is_ok());
    }

    #[test]
    fn some_names_are_not_for_everyone() {
        let with = |name: &str| project(&format!("name = \"{name}\"\n[surfaces]\n"));
        for name in ["global", "Global", "settings", "SETTINGS"] {
            assert!(with(name).is_err(), "{name}");
        }
        let mut p = with("p").unwrap();
        for name in ["global", "Settings", "../x", ""] {
            assert!(p.rename(name).is_err(), "{name}");
        }
        p.rename("copy").unwrap();
        assert_eq!(p.name, "copy");
        assert!(check_reserved("settings", Trust::System).is_ok());
        assert!(check_reserved("global", Trust::System).is_err());
    }

    #[test]
    fn the_first_directory_keeps_the_name() {
        let base = std::env::temp_dir().join(format!("tessela-installed-{}", std::process::id()));
        let app = |dir: &str, folder: &str, name: &str| {
            let at = base.join(dir).join(folder);
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join("tessela.toml"), format!("name = \"{name}\"\n[surfaces]\n")).unwrap();
        };
        app("system", "a", "a");
        app("user", "z", "a");
        app("user", "b", "b");
        app("user", "c", "b");
        std::fs::create_dir_all(base.join("user/broken")).unwrap();
        std::fs::write(base.join("user/broken/tessela.toml"), "nope").unwrap();
        let dirs = [base.join("system"), base.join("user"), base.join("system"), base.join("none")];
        let (apps, broken) = Project::first_with_each_name(dirs.into_iter());
        assert_eq!(broken.len(), 1);
        assert!(broken[0].path.ends_with("user/broken"), "{:?}", broken[0].path);
        assert!(!broken[0].error.is_empty());
        let found: Vec<(&str, &str)> = apps
            .iter()
            .map(|p| (p.name.as_str(), p.root.parent().unwrap().file_name().unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(found, [("a", "system"), ("b", "user")]);
        assert!(apps[1].root.ends_with("b"), "by path inside a directory");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_broken_manifest_is_told_when_it_appears_or_changes_and_not_on_each_rescan() {
        let broken = |path: &str, error: &str| BrokenManifest { path: path.into(), error: error.into() };
        let (a, b) = (broken("/apps/a", "line 1"), broken("/apps/b", "line 2"));
        let mut told = Vec::new();
        assert_eq!(to_tell(&mut told, &[a.clone()]), [a.clone()], "it appears");
        assert!(to_tell(&mut told, &[a.clone()]).is_empty(), "the next rescan");
        assert!(to_tell(&mut told, &[a.clone()]).is_empty(), "and the next");
        assert_eq!(to_tell(&mut told, &[a.clone(), b.clone()]), [b.clone()], "another, only that one");
        let other = broken("/apps/a", "line 9");
        assert_eq!(to_tell(&mut told, &[other.clone(), b.clone()]), [other.clone()], "another problem in it");
        assert!(to_tell(&mut told, &[b.clone()]).is_empty(), "a fixed one is no news");
        assert_eq!(to_tell(&mut told, &[other.clone(), b]), [other], "broken again, it is");
    }

    #[test]
    fn a_name_belongs_to_the_root_installed_under_it() {
        let installed = [project("name = \"app\"\n[surfaces]\n").unwrap()];
        let at_the_same_root = Project::load(&installed[0].root).unwrap();
        assert!(at_the_same_root.check_identity_among(&installed).is_ok());

        let mut another = project("name = \"app\"\n[surfaces]\n").unwrap();
        assert!(another.check_identity_among(&installed).is_err());
        another.rename("APP").unwrap();
        assert!(another.check_identity_among(&installed).is_err());
        another.rename("copy").unwrap();
        assert!(another.check_identity_among(&installed).is_ok());
    }

    #[test]
    fn a_name_cannot_be_a_widget_of_another_app() {
        let mut widget = project(
            "name = \"app\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"w\"\nentry = \"w.tsx\"\ncapabilities = []\n",
        )
        .unwrap();
        widget.only_widget("w").unwrap();
        let other = project("name = \"app-widget-w\"\n[surfaces]\n").unwrap();
        assert_ne!(widget.runtime_dir(), other.runtime_dir());
        assert_ne!(widget.state_file(), other.state_file());
    }

    #[test]
    fn only_a_regular_file_of_a_bounded_size_is_read() {
        let dir = std::env::temp_dir().join(format!("tessela-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, fifo) = (dir.join("file"), dir.join("fifo"));
        std::fs::write(&file, "12345").unwrap();
        let _ = std::fs::remove_file(&fifo);
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid path, for a test.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(read_limited(&file, 5).unwrap(), "12345");
        assert!(read_limited(&file, 4).unwrap_err().to_string().contains("larger"));
        assert!(read_limited(&fifo, 5).unwrap_err().to_string().contains("regular"), "a FIFO is not waited on");
        assert!(read_limited(Path::new("/dev/zero"), 5).unwrap_err().to_string().contains("regular"));
        assert!(read_limited(&dir, 5).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_confined_project_keeps_its_themes_at_home() {
        let far = project("name = \"p\"\ntrust = \"confined\"\nthemes = [\"/dev/zero\"]\n[surfaces]\n");
        assert!(far.unwrap_err().to_string().contains("inside the project"));
        let up = project("name = \"p\"\ntrust = \"confined\"\nthemes = [\"../kit/theme.toml\"]\n[surfaces]\n");
        assert!(up.unwrap_err().to_string().contains("inside the project"));
        let device = project("name = \"p\"\ntrust = \"trusted\"\nthemes = [\"/dev/zero\"]\n[surfaces]\n");
        assert!(format!("{:#}", device.unwrap_err()).contains("regular"), "nor may a trusted one read a device");
    }

    #[test]
    fn a_confined_project_may_only_ask_for_less() {
        let ask = "[surfaces.a]\nentry = \"a.tsx\"\ncalls_per_sec = 1000000\nmax_resources = 1000000\n";
        let d = Limits::default();
        let limits = |trust: &str| project(&format!("name = \"p\"\ntrust = \"{trust}\"\n{ask}")).unwrap().entries()[0].limits.clone();
        assert_eq!(limits("confined").calls_per_sec, d.calls_per_sec);
        assert_eq!(limits("confined").max_resources, d.max_resources);
        assert_eq!(limits("trusted").calls_per_sec, 1000000);
        let less = project("name = \"p\"\ntrust = \"confined\"\n[surfaces.a]\nentry = \"a.tsx\"\ncalls_per_sec = 5\n").unwrap();
        assert_eq!(less.entries()[0].limits.calls_per_sec, 5);
    }

    #[test]
    fn unknown_providers_are_refused() {
        let mut p = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"provider:nope\"]\n",
        )
        .unwrap();
        assert!(p.add_providers().is_err());
    }

    #[test]
    fn a_trusted_plugin_with_no_declaration_keeps_its_socket() {
        let mut p = project(
            "name = \"p\"\ntrust = \"trusted\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"context\", \"timer\", \"service:core\", \"provider:registry\"]\n[plugins.core]\ncommand = [\"core/bin\"]\nservices = [\"core\"]\n",
        )
        .unwrap();
        p.add_providers().unwrap();
        assert!(p.provider.is_none());
        assert!(p.plugins["core"].services_dir.is_none());
        assert!(p.plugins.contains_key("provider-registry"));
        assert!(!p.plugins.keys().any(|n| n.starts_with("gate-")));
    }
}

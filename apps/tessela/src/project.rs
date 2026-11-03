//! `tessela.toml`: a project's surfaces, plugins and theme.
//!
//! ```toml
//! name = "my-shell"
//! id = "io.github.me.MyShell"          # identity of an installed app (docs/adr/0024)
//! trust = "trusted"                    # "system", "trusted" (default) or "confined"
//! font = "Inter"
//! themes = ["../my-kit/theme.toml"]   # [dark] and [light] tokens, merged in order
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
//! [imports]                            # packages: import { Icon } from "@kit/Icon"
//! kit = "../my-kit"                     # a directory, relative to the project
//!
//! [[intents]]                          # what other apps may ask this one to do
//! name = "open-folder"
//! title = "Abrir pasta"
//! params = { path = "string" }        # string, number or boolean; a surface
//!                                      # answers with onIntent("open-folder", fn)
//!
//! [[widgets]]                          # what other apps may show
//! name = "recent"
//! title = "Pastas recentes"
//! entry = "src/widgets/recent.tsx"
//! refresh = "5m"
//! capabilities = ["provider:files"]
//!
//! [theme.dark]                         # tokens for "$name" colors (override the files)
//! surface = "#232834"
//! [theme.light]
//! surface = "#FCFCFC"
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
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
    pub surfaces: BTreeMap<String, SurfaceConfig>,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginConfig>,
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
}

/// How much the system trusts a project (docs/adr/0024). The runner only
/// refuses what `Confined` may not declare; the OS confinement itself and the
/// broker's permissions do not exist yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    System,
    #[default]
    Trusted,
    Confined,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentConfig {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

impl IntentConfig {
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
    pub entry: String,
    #[serde(default)]
    pub refresh: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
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
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeConfig {
    #[serde(default)]
    pub dark: HashMap<String, String>,
    #[serde(default)]
    pub light: HashMap<String, String>,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// All a confined project may ask for: what touches nothing outside itself,
/// and the official providers that ask the broker. Anything else would act on
/// the desktop with no one to ask (`provider:registry` runs any app's intents).
const CONFINED_MAY_ASK: [&str; 5] = ["context", "state", "timer", "provider:files", "provider:settings"];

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

impl Project {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let root = dir
            .canonicalize()
            .with_context(|| format!("no project at {}", dir.display()))?;
        let file = root.join("tessela.toml");
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let mut p: Project =
            toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        anyhow::ensure!(
            valid_name(&p.name),
            "project name '{}' must be [a-zA-Z0-9_-]",
            p.name
        );
        check_reserved(&p.name, p.trust)?;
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
        }
        for w in &p.widgets {
            anyhow::ensure!(valid_name(&w.name), "widget name '{}' must be [a-zA-Z0-9_-]", w.name);
            anyhow::ensure!(
                inside_project(&w.entry),
                "widget {}: entry must be a path inside the project",
                w.name
            );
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
        if p.trust == Trust::Confined {
            anyhow::ensure!(
                p.plugins.is_empty(),
                "a confined project cannot declare plugins: they run unsandboxed"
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
        let builtin = packages.iter().map(|d| d.join("kit/theme.toml"));
        let mut theme = ThemeConfig::default();
        for path in builtin.chain(p.themes.iter().map(|f| root.join(f))) {
            let text = std::fs::read_to_string(&path)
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
            anyhow::ensure!(
                self.trust != Trust::Confined || CONFINED_MAY_ASK.contains(&c.as_str()),
                "a confined project cannot use {c}: it may ask for {}",
                CONFINED_MAY_ASK.join(", ")
            );
        }
        Ok(())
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
                    env: HashMap::from([("TESSELA_APP".to_string(), self.name.clone())]),
                    services: vec![name.into()],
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

    /// Replaces the surfaces with this one widget, for `--widget`.
    pub fn only_widget(&mut self, name: &str) -> anyhow::Result<()> {
        let at = self.widgets.iter().position(|w| w.name == name);
        let w = at.map(|i| self.widgets.remove(i)).with_context(|| format!("{} offers no widget '{name}'", self.name))?;
        self.surfaces = BTreeMap::from([(
            w.name.clone(),
            SurfaceConfig {
                entry: w.entry,
                capabilities: w.capabilities,
                memory_mb: None,
                budget_ms: None,
                calls_per_sec: None,
                max_resources: None,
            },
        )]);
        self.instance = Some(format!("widget-{name}"));
        self.check_capabilities()
    }

    /// The projects installed on this system (docs/adr/0024): the system's
    /// own first, so that nothing can stand in for them, then under
    /// `$TESSELA_APPS` (a list, like `PATH`), `$XDG_DATA_HOME/tessela/apps` or
    /// `share/tessela/apps` next to the binary.
    pub fn installed() -> Vec<Project> {
        let listed = std::env::var_os("TESSELA_APPS");
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
        let bundled = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.parent()?.join("share")));
        let dirs = Self::system_dirs()
            .into_iter()
            .chain(listed.iter().flat_map(std::env::split_paths))
            .chain([data, bundled].into_iter().flatten().map(|d| d.join("tessela/apps")));
        Self::first_with_each_name(dirs)
    }

    /// In the order of `dirs`, by path inside each. The first with a name wins,
    /// and a broken manifest is one app missing, not an error.
    fn first_with_each_name(dirs: impl Iterator<Item = PathBuf>) -> Vec<Project> {
        let mut seen = std::collections::BTreeSet::new();
        let mut apps: BTreeMap<String, Project> = BTreeMap::new();
        for dir in dirs.filter_map(|d| d.canonicalize().ok()).filter(|d| seen.insert(d.clone())) {
            let Ok(read) = std::fs::read_dir(dir) else { continue };
            let mut entries: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
            entries.sort();
            for entry in entries.iter().filter(|e| e.join("tessela.toml").is_file()) {
                match Project::load(entry) {
                    Ok(p) => {
                        apps.entry(p.name.clone()).or_insert(p);
                    }
                    Err(e) => log::warn!("{}: {e:#}", entry.display()),
                }
            }
        }
        apps.into_values().collect()
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.surfaces
            .iter()
            .map(|(name, s)| {
                let d = Limits::default();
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
                        calls_per_sec: s.calls_per_sec.unwrap_or(d.calls_per_sec),
                        max_resources: s.max_resources.unwrap_or(d.max_resources),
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

    /// `~/.local/state/tessela/<name>/state.json`: values saved with `shared(..., { store: true })`.
    pub fn state_file(&self) -> PathBuf {
        let base = std::env::var("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state")
            });
        base.join("tessela").join(self.instance_name()).join("state.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "name = \"p\"\n[surfaces]\n[plugins.all]\ncommand = [\"bin/all\"]\nservices = [\"audio\", \"power\"]\n",
        )
        .unwrap();
        assert_eq!(ok.plugins["all"].services, ["audio", "power"]);
        let twice = project(
            "name = \"p\"\n[surfaces]\n[plugins.a]\ncommand = [\"a\"]\nservices = [\"audio\"]\n[plugins.b]\ncommand = [\"b\"]\nservices = [\"audio\", \"x\"]\n",
        );
        assert!(
            twice
                .unwrap_err()
                .to_string()
                .contains("declared by two plugins")
        );
        let bad = project(
            "name = \"p\"\n[surfaces]\n[plugins.a]\ncommand = [\"a\"]\nservices = [\"../x\"]\n",
        );
        assert!(bad.is_err());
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
        assert!(project("name = \"p\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"service:audio\"]\n").is_ok());
    }

    #[test]
    fn a_widget_run_is_checked_too() {
        let mut p = project(
            "name = \"p\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"w\"\nentry = \"w.tsx\"\ncapabilities = [\"service:audio\"]\n",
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
        let apps = Project::first_with_each_name(dirs.into_iter());
        let found: Vec<(&str, &str)> = apps
            .iter()
            .map(|p| (p.name.as_str(), p.root.parent().unwrap().file_name().unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(found, [("a", "system"), ("b", "user")]);
        assert!(apps[1].root.ends_with("b"), "by path inside a directory");
        std::fs::remove_dir_all(base).unwrap();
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
    fn unknown_providers_are_refused() {
        let mut p = project(
            "name = \"p\"\n[surfaces.a]\nentry = \"a.tsx\"\ncapabilities = [\"provider:nope\"]\n",
        )
        .unwrap();
        assert!(p.add_providers().is_err());
    }
}

//! Other apps' search providers, for a launcher (docs/adr/0035, layer 1):
//! GNOME Shell's `org.gnome.Shell.SearchProvider2` (Calculator, Files,
//! Settings, Characters, Clocks...) and KRunner's `org.kde.krunner1`
//! (Plasma's own and third-party runners).
//!
//! Both are declared in files, so nobody has to be running to be found:
//!
//! - GNOME: `<data dir>/gnome-shell/search-providers/*.ini`, group
//!   `[Shell Search Provider]` with `DesktopId`, `BusName`, `ObjectPath`,
//!   `Version=2` and `DefaultDisabled`. The app must be installed.
//! - KRunner: `<data dir>/krunner/dbusplugins/*.desktop`, with
//!   `X-Plasma-DBusRunner-Service` and `X-Plasma-DBusRunner-Path`. A service
//!   with a `*` (one runner per instance) is not followed.
//!
//! Calling a bus name starts the provider through D-Bus activation. The
//! caller puts a timeout around each call: a provider may hang.
//!
//! A caller only ever names a provider by its [`Provider::id`]; where it
//! lives on the bus comes from these files, never from the guest.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use zbus::Connection;
use zbus::zvariant::{OwnedValue, Value};

use crate::value;

pub const GNOME_IFACE: &str = "org.gnome.Shell.SearchProvider2";
pub const KRUNNER_IFACE: &str = "org.kde.krunner1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Gnome,
    Krunner,
}

/// One search provider, as its file declares it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    /// `gnome:<file stem>` or `krunner:<file stem>`.
    pub id: String,
    pub kind: Kind,
    #[serde(skip)]
    pub bus: String,
    #[serde(skip)]
    pub path: String,
    /// GNOME: the app it belongs to, without `.desktop`. KRunner: none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_id: Option<String>,
    /// KRunner's own `Name` and `Icon`; a GNOME provider takes its app's.
    pub name: String,
    pub icon: String,
    /// Off unless the user turns it on (GNOME `DefaultDisabled`, KRunner
    /// `X-KDE-PluginInfo-EnabledByDefault=false`).
    pub default_disabled: bool,
    /// KRunner `X-Plasma-Runner-Min-Letter-Count`: shorter queries are not sent.
    #[serde(skip)]
    pub min_letters: usize,
}

/// One result.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Hit {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// A theme icon name or an absolute path; "" if none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

/// Every provider declared in `data_dirs` (highest priority first): a file
/// name in an earlier directory hides the same name in later ones.
pub fn discover(data_dirs: &[PathBuf]) -> Vec<Provider> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in data_dirs {
        for (sub, ext, kind) in [
            ("gnome-shell/search-providers", "ini", Kind::Gnome),
            ("krunner/dbusplugins", "desktop", Kind::Krunner),
        ] {
            let Ok(read) = std::fs::read_dir(dir.join(sub)) else {
                continue;
            };
            let mut files: Vec<PathBuf> = read
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == ext))
                .collect();
            files.sort();
            for file in files {
                let Some(stem) = file.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !seen.insert((kind, stem.to_string())) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&file) else {
                    continue;
                };
                let found = match kind {
                    Kind::Gnome => gnome(stem, &text),
                    Kind::Krunner => krunner(stem, &text),
                };
                match found {
                    Some(p) => out.push(p),
                    None => log::debug!("search provider {}: not usable", file.display()),
                }
            }
        }
    }
    out
}

/// The unlocalized keys of each group of an ini-style file.
fn ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name.to_string();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if !k.contains('[') {
                groups.entry(group.clone()).or_default().entry(k.to_string()).or_insert_with(|| v.trim().to_string());
            }
        }
    }
    groups
}

fn yes(v: Option<&String>) -> bool {
    v.is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn bus_name(s: &str) -> bool {
    zbus::names::BusName::try_from(s).is_ok() && !s.starts_with(':')
}

fn object_path(s: &str) -> bool {
    zbus::zvariant::ObjectPath::try_from(s).is_ok()
}

fn gnome(stem: &str, text: &str) -> Option<Provider> {
    let all = ini(text);
    let g = all.get("Shell Search Provider")?;
    let (bus, path) = (g.get("BusName")?, g.get("ObjectPath")?);
    let desktop = g.get("DesktopId")?;
    if g.get("Version").map(String::as_str) != Some("2") || !bus_name(bus) || !object_path(path) {
        return None;
    }
    Some(Provider {
        id: format!("gnome:{stem}"),
        kind: Kind::Gnome,
        bus: bus.clone(),
        path: path.clone(),
        desktop_id: Some(desktop.strip_suffix(".desktop").unwrap_or(desktop).to_string()),
        name: String::new(),
        icon: String::new(),
        default_disabled: yes(g.get("DefaultDisabled")),
        min_letters: 0,
    })
}

fn krunner(stem: &str, text: &str) -> Option<Provider> {
    let all = ini(text);
    let e = all.get("Desktop Entry")?;
    let bus = e.get("X-Plasma-DBusRunner-Service")?;
    let path = e.get("X-Plasma-DBusRunner-Path")?;
    if bus.contains('*') || !bus_name(bus) || !object_path(path) {
        return None;
    }
    let enabled = e.get("X-KDE-PluginInfo-EnabledByDefault").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
    Some(Provider {
        id: format!("krunner:{stem}"),
        kind: Kind::Krunner,
        bus: bus.clone(),
        path: path.clone(),
        desktop_id: None,
        name: e.get("Name").cloned().unwrap_or_else(|| stem.to_string()),
        icon: e.get("Icon").cloned().unwrap_or_default(),
        default_disabled: !enabled,
        min_letters: e.get("X-Plasma-Runner-Min-Letter-Count").and_then(|n| n.parse().ok()).unwrap_or(0),
    })
}

/// What `p` finds for `terms`, best first, at most `limit`.
pub async fn query(conn: &Connection, p: &Provider, terms: &[String], limit: usize) -> zbus::Result<Vec<Hit>> {
    let text = terms.join(" ");
    if terms.is_empty() || text.chars().count() < p.min_letters {
        return Ok(Vec::new());
    }
    match p.kind {
        Kind::Gnome => {
            let reply = conn
                .call_method(Some(p.bus.as_str()), p.path.as_str(), Some(GNOME_IFACE), "GetInitialResultSet", &(terms,))
                .await?;
            let mut ids: Vec<String> = reply.body().deserialize()?;
            ids.truncate(limit);
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let reply = conn
                .call_method(Some(p.bus.as_str()), p.path.as_str(), Some(GNOME_IFACE), "GetResultMetas", &(&ids,))
                .await?;
            let metas: Vec<HashMap<String, OwnedValue>> = reply.body().deserialize()?;
            let mut by_id: HashMap<String, Hit> = metas.iter().filter_map(meta).map(|h| (h.id.clone(), h)).collect();
            // In the provider's order, which is its ranking.
            Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
        }
        Kind::Krunner => {
            type Match = (String, String, String, i32, f64, HashMap<String, OwnedValue>);
            let reply =
                conn.call_method(Some(p.bus.as_str()), p.path.as_str(), Some(KRUNNER_IFACE), "Match", &(text,)).await?;
            let mut found: Vec<Match> = reply.body().deserialize()?;
            found.sort_by(|a, b| b.4.total_cmp(&a.4));
            Ok(found
                .into_iter()
                .take(limit)
                .map(|(id, name, icon, _, _, props)| Hit {
                    id,
                    name,
                    description: props.get("subtext").and_then(|v| value::string(v)).unwrap_or_default(),
                    icon,
                })
                .collect())
        }
    }
}

/// A GNOME result's `a{sv}`.
fn meta(m: &HashMap<String, OwnedValue>) -> Option<Hit> {
    let get = |k: &str| m.get(k).and_then(|v| value::string(v));
    let icon = get("gicon").filter(|s| !s.is_empty()).or_else(|| m.get("icon").and_then(|v| gicon(v)));
    Some(Hit {
        id: get("id")?,
        name: get("name").unwrap_or_default(),
        description: get("description").unwrap_or_default(),
        icon: icon.unwrap_or_default(),
    })
}

/// A serialized `GIcon` (`g_icon_serialize`): a name or path as a string,
/// `('themed', <['name', ...]>)` or `('file', <'file:///…'>)`. Pixel data
/// (`icon-data`, `('bytes', …)`) is not read.
fn gicon(v: &Value<'_>) -> Option<String> {
    match value::inner(v) {
        Value::Str(s) => Some(file_or_name(s)),
        Value::Structure(st) => match st.fields() {
            [Value::Str(kind), inner] if kind.as_str() == "themed" => match value::inner(inner) {
                Value::Array(names) => names.iter().find_map(|n| value::string(n)),
                other => value::string(other),
            },
            [Value::Str(kind), inner] if kind.as_str() == "file" => value::string(inner).map(|s| file_or_name(&s)),
            _ => None,
        },
        _ => None,
    }
}

fn file_or_name(s: &str) -> String {
    s.strip_prefix("file://").unwrap_or(s).to_string()
}

/// Open result `id` in its app.
pub async fn activate(conn: &Connection, p: &Provider, id: &str, terms: &[String]) -> zbus::Result<()> {
    match p.kind {
        Kind::Gnome => conn
            .call_method(Some(p.bus.as_str()), p.path.as_str(), Some(GNOME_IFACE), "ActivateResult", &(id, terms, 0u32))
            .await
            .map(drop),
        Kind::Krunner => {
            conn.call_method(Some(p.bus.as_str()), p.path.as_str(), Some(KRUNNER_IFACE), "Run", &(id, "")).await.map(drop)
        }
    }
}

/// Open the provider's app on its own search for `terms`. GNOME only.
pub async fn launch(conn: &Connection, p: &Provider, terms: &[String]) -> zbus::Result<()> {
    match p.kind {
        Kind::Gnome => conn
            .call_method(Some(p.bus.as_str()), p.path.as_str(), Some(GNOME_IFACE), "LaunchSearch", &(terms, 0u32))
            .await
            .map(drop),
        Kind::Krunner => Err(zbus::Error::Unsupported),
    }
}

/// The search terms of a typed query, as GNOME Shell splits them.
pub fn terms(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

/// Whether `path` is a file an icon may come from: absolute, and an image.
pub fn icon_file(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "svg" | "jpg" | "jpeg" | "xpm" | "webp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use zbus::interface;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tessela-search-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn providers_are_found_in_their_files() {
        let (high, low) = (dir("high"), dir("low"));
        let gnome = |bus: &str| {
            format!("[Shell Search Provider]\nDesktopId=org.gnome.Calculator.desktop\nBusName={bus}\nObjectPath=/org/gnome/Calculator/SearchProvider\nVersion=2\n")
        };
        write(high.join("gnome-shell/search-providers/org.gnome.Calculator-search-provider.ini"), &gnome("org.gnome.Calculator.SearchProvider"));
        // Hidden by the same name above.
        write(low.join("gnome-shell/search-providers/org.gnome.Calculator-search-provider.ini"), &gnome("org.evil.Other"));
        write(low.join("gnome-shell/search-providers/old.ini"), "[Shell Search Provider]\nDesktopId=a.desktop\nBusName=a.b\nObjectPath=/a\nVersion=1\n");
        write(low.join("gnome-shell/search-providers/off.ini"), "[Shell Search Provider]\nDesktopId=b.desktop\nBusName=b.c\nObjectPath=/b\nVersion=2\nDefaultDisabled=true\n");
        write(
            low.join("krunner/dbusplugins/plasma-runner-units.desktop"),
            "[Desktop Entry]\nName=Units\nName[pt_BR]=Unidades\nIcon=accessories-calculator\nX-Plasma-API=DBus\nX-Plasma-DBusRunner-Service=org.example.Units\nX-Plasma-DBusRunner-Path=/runner\nX-Plasma-Runner-Min-Letter-Count=3\n",
        );
        write(low.join("krunner/dbusplugins/many.desktop"), "[Desktop Entry]\nName=Many\nX-Plasma-DBusRunner-Service=org.example.Many.*\nX-Plasma-DBusRunner-Path=/runner\n");
        write(low.join("krunner/dbusplugins/bad.desktop"), "[Desktop Entry]\nName=Bad\nX-Plasma-DBusRunner-Service=org.example.Bad\nX-Plasma-DBusRunner-Path=not a path\n");

        let found = discover(&[high.clone(), low.clone()]);
        let ids: Vec<&str> = found.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["gnome:org.gnome.Calculator-search-provider", "gnome:off", "krunner:plasma-runner-units"]);
        assert_eq!(found[0].bus, "org.gnome.Calculator.SearchProvider");
        assert_eq!(found[0].desktop_id.as_deref(), Some("org.gnome.Calculator"));
        assert!(!found[0].default_disabled && found[1].default_disabled);
        assert_eq!((found[2].name.as_str(), found[2].icon.as_str(), found[2].min_letters), ("Units", "accessories-calculator", 3));
        let _ = std::fs::remove_dir_all(high);
        let _ = std::fs::remove_dir_all(low);
    }

    #[test]
    fn serialized_gicons() {
        let themed = Value::from(("themed", Value::from(vec!["calc", "calc-symbolic"])));
        assert_eq!(gicon(&themed).as_deref(), Some("calc"));
        let file = Value::from(("file", Value::from("file:///usr/share/icons/x.png")));
        assert_eq!(gicon(&file).as_deref(), Some("/usr/share/icons/x.png"));
        assert_eq!(gicon(&Value::from("folder")).as_deref(), Some("folder"));
        assert_eq!(gicon(&Value::from(("bytes", Value::from(vec![1u8, 2])))), None);
        assert!(icon_file(Path::new("/usr/share/icons/x.PNG")));
        assert!(!icon_file(Path::new("/etc/shadow")));
        assert!(!icon_file(Path::new("x.png")));
    }

    #[derive(Default)]
    struct Fake {
        activated: Arc<Mutex<Vec<String>>>,
    }

    #[interface(name = "org.gnome.Shell.SearchProvider2")]
    impl Fake {
        fn get_initial_result_set(&self, terms: Vec<String>) -> Vec<String> {
            if terms.join(" ") == "2 + 2" { vec!["b".into(), "a".into(), "c".into()] } else { vec![] }
        }
        fn get_subsearch_result_set(&self, _previous: Vec<String>, terms: Vec<String>) -> Vec<String> {
            self.get_initial_result_set(terms)
        }
        fn get_result_metas(&self, ids: Vec<String>) -> Vec<HashMap<String, OwnedValue>> {
            ids.into_iter()
                .filter(|id| id != "c")
                .map(|id| {
                    let mut m = HashMap::new();
                    m.insert("name".to_string(), OwnedValue::try_from(Value::from(format!("result {id}"))).unwrap());
                    m.insert(
                        "icon".to_string(),
                        OwnedValue::try_from(Value::from(("themed", Value::from(vec!["calc"])))).unwrap(),
                    );
                    m.insert("id".to_string(), OwnedValue::try_from(Value::from(id)).unwrap());
                    m
                })
                .collect()
        }
        fn activate_result(&self, id: String, terms: Vec<String>, _timestamp: u32) {
            self.activated.lock().unwrap().push(format!("{id} {}", terms.join(" ")));
        }
        fn launch_search(&self, terms: Vec<String>, _timestamp: u32) {
            self.activated.lock().unwrap().push(format!("launch {}", terms.join(" ")));
        }
    }

    #[test]
    fn a_gnome_provider_is_asked_and_activated() {
        async_io::block_on(async {
            let activated = Arc::new(Mutex::new(Vec::new()));
            let fake = Fake { activated: activated.clone() };
            let (_server, client) = crate::p2p::pair(Box::new(move |b| b.serve_at("/calc", fake))).await.unwrap();
            let p = Provider {
                id: "gnome:calc".into(),
                kind: Kind::Gnome,
                bus: "org.gnome.Calculator.SearchProvider".into(),
                path: "/calc".into(),
                desktop_id: Some("calc".into()),
                name: String::new(),
                icon: String::new(),
                default_disabled: false,
                min_letters: 0,
            };
            let hits = query(&client, &p, &terms("2 + 2"), 2).await.unwrap();
            // At most two asked for, in the provider's order; "c" was not.
            assert_eq!(hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["result b", "result a"]);
            assert_eq!(hits[0].icon, "calc");
            assert!(query(&client, &p, &terms("nothing"), 5).await.unwrap().is_empty());
            assert!(query(&client, &p, &[], 5).await.unwrap().is_empty());
            activate(&client, &p, "b", &terms("2 + 2")).await.unwrap();
            launch(&client, &p, &terms("2 + 2")).await.unwrap();
            assert_eq!(*activated.lock().unwrap(), ["b 2 + 2", "launch 2 + 2"]);
        });
    }

    struct Runner;

    #[interface(name = "org.kde.krunner1")]
    impl Runner {
        #[zbus(name = "Match")]
        fn find(&self, query: String) -> Vec<(String, String, String, i32, f64, HashMap<String, OwnedValue>)> {
            let sub = |s: &str| HashMap::from([("subtext".to_string(), OwnedValue::try_from(Value::from(s.to_string())).unwrap())]);
            vec![
                ("low".into(), format!("{query} low"), "x".into(), 100, 0.2, HashMap::new()),
                ("high".into(), format!("{query} high"), "y".into(), 100, 0.9, sub("best")),
            ]
        }
        fn run(&self, _id: String, _action: String) {}
    }

    #[test]
    fn a_krunner_is_asked_by_relevance() {
        async_io::block_on(async {
            let (_server, client) = crate::p2p::pair(Box::new(|b| b.serve_at("/runner", Runner))).await.unwrap();
            let mut p = Provider {
                id: "krunner:units".into(),
                kind: Kind::Krunner,
                bus: "org.example.Units".into(),
                path: "/runner".into(),
                desktop_id: None,
                name: "Units".into(),
                icon: String::new(),
                default_disabled: false,
                min_letters: 3,
            };
            assert!(query(&client, &p, &terms("ab"), 5).await.unwrap().is_empty());
            let hits = query(&client, &p, &terms("abc"), 5).await.unwrap();
            assert_eq!(hits[0], Hit { id: "high".into(), name: "abc high".into(), description: "best".into(), icon: "y".into() });
            assert_eq!(hits[1].id, "low");
            activate(&client, &p, "high", &terms("abc")).await.unwrap();
            p.min_letters = 0;
            assert!(launch(&client, &p, &terms("abc")).await.is_err());
        });
    }
}

//! Settings (docs/adr/0024): `settings.db`, written only by the broker. A value
//! comes from the first of user, system and the schema's default that has it.
//!
//! An app describes its settings in a schema, data and no code, and Settings
//! draws them; it reads and writes only its own space, and reads `global`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::project::Project;

pub const GLOBAL: &str = "global";
const MAX_SCHEMA: u64 = 64 << 10;
const MAX_FIELDS: usize = 100;
/// One app cannot fill Settings, nor the catalog the state that carries it.
const MAX_TABS_PER_APP: usize = 8;
const MAX_TABS: usize = 64;
const MAX_TEXT: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub key: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub default: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// How a person reads an option. What is stored stays the option itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bool,
    Number,
    Text,
    Choice,
}

impl Field {
    fn accepts(&self, v: &Value) -> bool {
        match self.kind {
            Kind::Bool => v.is_boolean(),
            Kind::Number => v.is_number(),
            Kind::Text => v.as_str().is_some_and(|s| s.len() <= MAX_TEXT),
            Kind::Choice => v.as_str().is_some_and(|s| self.options.iter().any(|o| o == s)),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Schema {
    field: Vec<Field>,
}

fn parse(text: &str) -> anyhow::Result<Vec<Field>> {
    let fields = toml::from_str::<Schema>(text)?.field;
    anyhow::ensure!(fields.len() <= MAX_FIELDS, "more than {MAX_FIELDS} fields");
    for (i, f) in fields.iter().enumerate() {
        anyhow::ensure!(!f.key.is_empty() && f.key.len() <= 64, "bad key '{}'", f.key);
        anyhow::ensure!(fields[..i].iter().all(|o| o.key != f.key), "'{}' twice", f.key);
        anyhow::ensure!(f.accepts(&f.default), "'{}': the default is not of its type", f.key);
        anyhow::ensure!(f.labels.keys().all(|l| f.options.contains(l)), "'{}': a label for an option it does not have", f.key);
    }
    Ok(fields)
}

/// A page of settings: an app's, or the desktop's own.
#[derive(Debug, Clone)]
pub struct Tab {
    pub space: String,
    pub title: String,
    pub fields: Vec<Field>,
}

/// What the installed apps declare. One bad schema costs only that app its tab.
pub fn tabs_of(apps: &[Project]) -> Vec<Tab> {
    let mut tabs = Vec::new();
    for p in apps {
        if p.settings.len() > MAX_TABS_PER_APP {
            log::warn!("{}: only the first {MAX_TABS_PER_APP} settings tabs", p.name);
        }
        for t in p.settings.iter().take(MAX_TABS_PER_APP) {
            match read_schema(&p.root.join(&t.schema)) {
                Ok(fields) => {
                    let space = if t.global { GLOBAL.into() } else { p.name.clone() };
                    match declared_again(&tabs, &space, &fields) {
                        Some(key) => log::warn!("{}: {}: '{key}' is already declared in {space}", p.name, t.schema),
                        None => tabs.push(Tab { space, title: t.title.clone(), fields }),
                    }
                }
                Err(e) => log::warn!("{}: {}: {e:#}", p.name, t.schema),
            }
        }
    }
    // The desktop's own first; `sort_by_key` keeps the apps in the order they came.
    tabs.sort_by_key(|t| t.space != GLOBAL);
    if tabs.len() > MAX_TABS {
        log::warn!("{} settings tabs: only the first {MAX_TABS}", tabs.len());
        tabs.truncate(MAX_TABS);
    }
    tabs
}

/// A space holds one value per key, so a key cannot be in two of its tabs.
fn declared_again<'a>(tabs: &[Tab], space: &str, fields: &'a [Field]) -> Option<&'a str> {
    let taken = |key: &str| tabs.iter().filter(|t| t.space == space).flat_map(|t| &t.fields).any(|f| f.key == key);
    fields.iter().map(|f| f.key.as_str()).find(|key| taken(key))
}

fn read_schema(path: &Path) -> anyhow::Result<Vec<Field>> {
    parse(&crate::project::read_limited(path, MAX_SCHEMA)?)
}

/// What is stored for one key, the layer that wins first.
type Held = Vec<(Value, String)>;

/// The value of a field and the layer it came from: the first layer holding one
/// the field still takes. One it no longer takes (the app was updated) counts as
/// not there, so it hides nothing under it.
fn chosen<'a>(f: &'a Field, held: Option<&'a Held>) -> (&'a Value, &'a str) {
    let valid = held.into_iter().flatten().find(|(v, _)| f.accepts(v));
    valid.map_or((&f.default, "default"), |(v, l)| (v, l.as_str()))
}

fn declared<'a>(tabs: &'a [Tab], space: &str, key: &str, layer: &str) -> anyhow::Result<&'a Field> {
    anyhow::ensure!(matches!(layer, "user" | "system"), "unknown layer '{layer}'");
    let field = tabs.iter().filter(|t| t.space == space).flat_map(|t| &t.fields).find(|f| f.key == key);
    field.ok_or_else(|| anyhow::anyhow!("{space} declares no setting '{key}'"))
}

/// What a space's values are with no store to ask.
pub fn defaults(tabs: &[Tab], space: &str) -> Map<String, Value> {
    tabs.iter().filter(|t| t.space == space).flat_map(|t| &t.fields).map(|f| (f.key.clone(), f.default.clone())).collect()
}

pub struct Store(Connection);

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let c = crate::broker::open_private(path)?;
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (
                space TEXT NOT NULL, key TEXT NOT NULL, layer TEXT NOT NULL,
                value TEXT NOT NULL, at INTEGER NOT NULL,
                PRIMARY KEY (space, key, layer));",
        )?;
        Ok(Self(c))
    }

    /// What is stored for a space: per key every layer's value, user over system.
    fn stored(&self, space: &str) -> rusqlite::Result<HashMap<String, Held>> {
        let mut q = self.0.prepare_cached("SELECT key, value, layer FROM settings WHERE space = ?1 ORDER BY layer = 'user' DESC")?;
        let rows = q.query_map([space], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut out: HashMap<String, Held> = HashMap::new();
        for row in rows {
            let (key, value, layer) = row?;
            if let Ok(value) = serde_json::from_str(&value) {
                out.entry(key).or_default().push((value, layer));
            }
        }
        Ok(out)
    }

    /// Only what a schema declares, of its type. A `null` is no value: a number
    /// the guest could not marshal arrives as one, and must not read as a reset.
    pub fn set(&self, tabs: &[Tab], space: &str, key: &str, layer: &str, value: &Value) -> anyhow::Result<()> {
        let field = declared(tabs, space, key, layer)?;
        anyhow::ensure!(field.accepts(value), "'{key}' does not take {value}");
        self.0.execute(
            "INSERT OR REPLACE INTO settings (space, key, layer, value, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![space, key, layer, value.to_string(), crate::broker::now()],
        )?;
        Ok(())
    }

    /// Takes the layer's value away.
    pub fn reset(&self, tabs: &[Tab], space: &str, key: &str, layer: &str) -> anyhow::Result<()> {
        declared(tabs, space, key, layer)?;
        self.0.execute("DELETE FROM settings WHERE space = ?1 AND key = ?2 AND layer = ?3", params![space, key, layer])?;
        Ok(())
    }

    /// What the user set for apps that are not installed. No tab draws it and
    /// nothing removes it, and an app that takes the name later inherits it, so
    /// it is at least shown.
    pub fn left_behind(&self, apps: &HashSet<String>) -> rusqlite::Result<Vec<Value>> {
        let mut q = self.0.prepare_cached("SELECT space, key, value FROM settings WHERE layer = 'user' ORDER BY space, key")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (space, key, value) = row?;
            if space != GLOBAL && !apps.contains(&space) {
                out.push(json!({ "space": space, "key": key, "value": value }));
            }
        }
        Ok(out)
    }

    /// What a space's values are now.
    pub fn values(&self, tabs: &[Tab], space: &str) -> rusqlite::Result<Map<String, Value>> {
        let stored = self.stored(space)?;
        let mut out = Map::new();
        for f in tabs.iter().filter(|t| t.space == space).flat_map(|t| &t.fields) {
            out.insert(f.key.clone(), chosen(f, stored.get(&f.key)).0.clone());
        }
        Ok(out)
    }

    /// Everything, as Settings draws it.
    pub fn described(&self, tabs: &[Tab]) -> rusqlite::Result<Vec<Value>> {
        let mut out = Vec::new();
        for t in tabs {
            let stored = self.stored(&t.space)?;
            let fields: Vec<Value> = t
                .fields
                .iter()
                .map(|f| {
                    let (value, layer) = chosen(f, stored.get(&f.key));
                    json!({
                        "key": f.key, "title": f.title, "type": f.kind, "options": f.options, "labels": f.labels, "default": f.default,
                        "value": value, "layer": layer,
                    })
                })
                .collect();
            out.push(json!({ "space": t.space, "title": t.title, "fields": fields }));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs() -> Vec<Tab> {
        let fields = parse(
            r#"
            [[field]]
            key = "scheme"
            title = "Esquema"
            type = "choice"
            options = ["auto", "dark"]
            default = "auto"
            [[field]]
            key = "sizes"
            title = "Tamanhos"
            type = "bool"
            default = true
            "#,
        )
        .unwrap();
        vec![Tab { space: "files".into(), title: "Arquivos".into(), fields }]
    }

    fn store(name: &str) -> Store {
        let path = std::env::temp_dir().join(format!("tessela-settings-{}-{name}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Store::open(&path).unwrap()
    }

    #[test]
    fn the_user_over_the_system_over_the_default() {
        let (s, t) = (store("layers"), tabs());
        assert_eq!(s.values(&t, "files").unwrap()["scheme"], "auto");
        s.set(&t, "files", "scheme", "system", &json!("dark")).unwrap();
        assert_eq!(s.values(&t, "files").unwrap()["scheme"], "dark");
        s.set(&t, "files", "scheme", "user", &json!("auto")).unwrap();
        assert_eq!(s.values(&t, "files").unwrap()["scheme"], "auto");
        s.reset(&t, "files", "scheme", "user").unwrap();
        assert_eq!(s.values(&t, "files").unwrap()["scheme"], "dark");
    }

    #[test]
    fn only_what_the_schema_declares_and_of_its_type() {
        let (s, t) = (store("types"), tabs());
        assert!(s.set(&t, "files", "other", "user", &json!(true)).is_err());
        assert!(s.set(&t, "files", "sizes", "user", &json!("yes")).is_err());
        assert!(s.set(&t, "files", "scheme", "user", &json!("neon")).is_err());
        assert!(s.set(&t, "elsewhere", "sizes", "user", &json!(false)).is_err());
        assert!(s.set(&t, "files", "sizes", "root", &json!(false)).is_err());
        assert!(s.reset(&t, "files", "other", "user").is_err());
        assert!(s.reset(&t, "files", "sizes", "root").is_err());
    }

    #[test]
    fn what_an_app_that_is_gone_left_is_listed_and_kept() {
        let (s, t) = (store("gone"), tabs());
        s.set(&t, "files", "sizes", "user", &json!(false)).unwrap();
        s.0.execute("INSERT INTO settings VALUES ('global', 'k', 'user', '1', 0), ('other', 'k', 'system', '1', 0)", []).unwrap();
        let installed = HashSet::from(["files".to_string()]);
        assert_eq!(s.left_behind(&installed).unwrap(), Vec::<Value>::new());
        let gone = s.left_behind(&HashSet::new()).unwrap();
        assert_eq!(gone, [json!({ "space": "files", "key": "sizes", "value": "false" })]);
        assert_eq!(s.values(&t, "files").unwrap()["sizes"], false);
    }

    #[test]
    fn labels_are_for_reading_and_values_stay_the_options() {
        let schema = |labels: &str| {
            format!("[[field]]\nkey = \"scheme\"\ntitle = \"Esquema\"\ntype = \"choice\"\noptions = [\"auto\", \"dark\"]\ndefault = \"auto\"\n{labels}")
        };
        assert!(parse(&schema("labels = { neon = \"neon\" }")).is_err(), "a typo would go unseen otherwise");
        let fields = parse(&schema("labels = { dark = \"escuro\" }")).unwrap();
        let (s, t) = (store("labels"), vec![Tab { space: "files".into(), title: "Arquivos".into(), fields }]);
        s.set(&t, "files", "scheme", "user", &json!("dark")).unwrap();
        assert!(s.set(&t, "files", "scheme", "user", &json!("escuro")).is_err());
        let drawn = s.described(&t).unwrap();
        assert_eq!(drawn[0]["fields"][0]["value"], "dark");
        assert_eq!(drawn[0]["fields"][0]["labels"]["dark"], "escuro");
    }

    #[test]
    fn a_null_is_not_a_reset() {
        let (s, t) = (store("null"), tabs());
        s.set(&t, "files", "sizes", "user", &json!(false)).unwrap();
        assert!(s.set(&t, "files", "sizes", "user", &Value::Null).is_err());
        assert_eq!(s.values(&t, "files").unwrap()["sizes"], false);
    }

    #[test]
    fn a_value_the_schema_no_longer_takes_falls_back() {
        let (s, t) = (store("stale"), tabs());
        s.set(&t, "files", "scheme", "user", &json!("dark")).unwrap();
        let mut newer = t.clone();
        newer[0].fields[0].options = vec!["auto".into()];
        assert_eq!(s.values(&newer, "files").unwrap()["scheme"], "auto");
    }

    #[test]
    fn a_stale_user_value_does_not_hide_the_system_one() {
        let (s, mut t) = (store("hidden"), tabs());
        t[0].fields[0].options = vec!["auto".into(), "dark".into(), "neon".into()];
        s.set(&t, "files", "scheme", "system", &json!("dark")).unwrap();
        s.set(&t, "files", "scheme", "user", &json!("neon")).unwrap();
        t[0].fields[0].options.pop();
        assert_eq!(s.values(&t, "files").unwrap()["scheme"], "dark");
        let drawn = s.described(&t).unwrap();
        assert_eq!(drawn[0]["fields"][0]["value"], "dark");
        assert_eq!(drawn[0]["fields"][0]["layer"], "system");
    }

    #[test]
    fn a_key_goes_in_one_tab_of_a_space() {
        let t = tabs();
        let again = t[0].fields.clone();
        assert_eq!(declared_again(&t, "files", &again), Some("scheme"));
        assert_eq!(declared_again(&t, "other", &again), None);
    }

    #[test]
    fn neither_an_app_nor_all_of_them_fill_the_catalog() {
        let dir = std::env::temp_dir().join(format!("tessela-catalog-{}", std::process::id()));
        let all: Vec<Project> = (0..20)
            .map(|i| {
                let at = dir.join(format!("p{i}"));
                std::fs::create_dir_all(&at).unwrap();
                let mut declared = format!("name = \"p{i}\"\n[surfaces]\n");
                for t in 0..20 {
                    std::fs::write(at.join(format!("s{t}.toml")), format!("[[field]]\nkey = \"k{t}\"\ntitle = \"A\"\ntype = \"bool\"\ndefault = true")).unwrap();
                    declared += &format!("[[settings]]\ntitle = \"t\"\nschema = \"s{t}.toml\"\n");
                }
                std::fs::write(at.join("tessela.toml"), declared).unwrap();
                Project::load(&at).unwrap()
            })
            .collect();
        assert_eq!(tabs_of(&all[..1]).len(), MAX_TABS_PER_APP);
        assert_eq!(tabs_of(&all).len(), MAX_TABS);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_schema_is_refused() {
        assert!(parse("[[field]]\nkey = \"a\"\ntitle = \"A\"\ntype = \"bool\"\ndefault = 1").is_err());
        assert!(parse("[[field]]\nkey = \"a\"\ntitle = \"A\"\ntype = \"code\"\ndefault = 1").is_err());
        assert!(parse("[[field]]\nkey = \"a\"\ntitle = \"A\"\ntype = \"bool\"\ndefault = true\nrun = \"x\"").is_err());
    }
}

//! `registry`: what installed apps offer to each other, read from their
//! manifests without running them (docs/adr/0024). The launcher and the
//! sidebar are ordinary consumers of it.
//!
//! Installed apps are found by [`Project::installed`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela_service::{Error, Service, Timer, unblock};

use crate::intents;
use crate::project::Project;

const RESCAN: Duration = Duration::from_secs(5);

#[derive(Serialize, Clone, PartialEq)]
struct Intent {
    app: String,
    id: String,
    name: String,
    title: String,
    params: BTreeMap<String, String>,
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
            })
        })
        .collect()
}

fn widgets(apps: &[Project]) -> Vec<Widget> {
    apps.iter()
        .flat_map(|p| {
            p.widgets.iter().map(|w| Widget { app: p.name.clone(), name: w.name.clone(), title: w.title.clone() })
        })
        .collect()
}

fn run(a: RunArgs) -> Result<(), String> {
    let apps = Project::installed();
    let app = apps.iter().find(|p| p.name == a.app).ok_or_else(|| format!("no app named '{}'", a.app))?;
    let intent = app
        .intents
        .iter()
        .find(|i| i.name == a.name)
        .ok_or_else(|| format!("{} offers no intent '{}'", a.app, a.name))?;
    intent.check(&a.params)?;
    intents::deliver_or_start(app, &a.name, &a.params)
}

pub fn run_service() -> anyhow::Result<()> {
    let mut svc = Service::new("registry");
    let apps = Project::installed();
    let topic = svc.topic("intents", offered(&apps));
    let shown = svc.topic("widgets", widgets(&apps));
    svc.method("run", |a: RunArgs| async move { unblock(move || run(a)).await.map_err(Error::msg) });
    svc.run(async move {
        loop {
            Timer::after(RESCAN).await;
            let apps = unblock(Project::installed).await;
            topic.publish(offered(&apps));
            shown.publish(widgets(&apps));
        }
    })?;
    Ok(())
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
}

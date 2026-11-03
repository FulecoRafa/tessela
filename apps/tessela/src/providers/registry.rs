//! `registry`: what installed apps offer to each other, read from their
//! manifests without running them (docs/adr/0024). The launcher and the
//! sidebar are ordinary consumers of it.
//!
//! An installed app is a project directory under `$TESSELA_APPS` (a list, like
//! `PATH`), `$XDG_DATA_HOME/tessela/apps` or `share/tessela/apps` next to the
//! binary. The first one with a name wins.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tessela_service::{Error, Service, Timer, unblock};

use crate::intents;
use crate::project::Project;

const RESCAN: Duration = Duration::from_secs(5);
const STARTS_WITHIN: Duration = Duration::from_secs(10);

#[derive(Serialize, Clone, PartialEq)]
struct Intent {
    app: String,
    id: String,
    name: String,
    title: String,
    params: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RunArgs {
    app: String,
    name: String,
    #[serde(default)]
    params: Value,
}

fn app_dirs() -> Vec<PathBuf> {
    let listed = std::env::var_os("TESSELA_APPS");
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.parent()?.join("share")));
    listed
        .iter()
        .flat_map(std::env::split_paths)
        .chain([data, bundled].into_iter().flatten().map(|d| d.join("tessela/apps")))
        .collect()
}

/// The manifests that load; a broken one is one app missing, not an error.
fn scan() -> Vec<Project> {
    let mut apps: BTreeMap<String, Project> = BTreeMap::new();
    let projects = app_dirs()
        .into_iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|d| d.flatten())
        .filter(|e| e.path().join("tessela.toml").is_file());
    for entry in projects {
        match Project::load(&entry.path()) {
            Ok(p) => {
                apps.entry(p.name.clone()).or_insert(p);
            }
            Err(e) => log::warn!("registry: {}: {e:#}", entry.path().display()),
        }
    }
    apps.into_values().collect()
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

/// Delivers to the running app, or starts it and delivers once it listens.
fn run(a: RunArgs) -> Result<(), String> {
    let apps = scan();
    let app = apps.iter().find(|p| p.name == a.app).ok_or_else(|| format!("no app named '{}'", a.app))?;
    let intent = app
        .intents
        .iter()
        .find(|i| i.name == a.name)
        .ok_or_else(|| format!("{} offers no intent '{}'", a.app, a.name))?;
    intent.check(&a.params)?;
    let socket = app.runtime_dir().join("intents.sock");
    if let Some(done) = intents::send(&socket, &a.name, &a.params) {
        return done;
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(exe);
    command.arg("run").arg(&app.root).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        // It outlives whoever asked.
        command.process_group(0);
    }
    command.spawn().map_err(|e| format!("cannot start {}: {e}", a.app))?;
    let deadline = Instant::now() + STARTS_WITHIN;
    while Instant::now() < deadline {
        if let Some(done) = intents::send(&socket, &a.name, &a.params) {
            return done;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("{} did not start", a.app))
}

pub fn run_service() -> anyhow::Result<()> {
    let mut svc = Service::new("registry");
    let topic = svc.topic("intents", offered(&scan()));
    svc.method("run", |a: RunArgs| async move { unblock(move || run(a)).await.map_err(Error::msg) });
    svc.run(async move {
        loop {
            Timer::after(RESCAN).await;
            let now = unblock(|| offered(&scan())).await;
            topic.publish(now);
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

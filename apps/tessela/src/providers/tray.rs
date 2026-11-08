//! `tray`: the other programs' status icons (StatusNotifierItem), and their
//! clicks (docs/adr/0029). The watcher, or the host of someone else's, is the
//! bridge's; this provider runs for one app and checks its permissions.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tessela_service::{Error, Service, Timer, unblock};

use super::system;
use crate::bridge;

const READ: &str = "tray.read";
const READ_TITLE: &str = "Ver os ícones da bandeja";
const ACTIVATE: &str = "tray.activate";
const ACTIVATE_TITLE: &str = "Usar os ícones da bandeja de outros apps";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE), (ACTIVATE, ACTIVATE_TITLE)];

#[derive(Deserialize)]
struct Key {
    key: String,
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("tray");
    let items = svc.topic("items", Value::Array(Vec::new()));
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "tray", "items", READ, READ_TITLE);
    for name in ["activate", "secondaryActivate"] {
        svc.method(name, move |k: Key| async move {
            system::check("tray", name.into(), ACTIVATE, ACTIVATE_TITLE).await?;
            unblock(move || bridge::call("tray", name, json!({ "key": k.key }))).await.map_err(Error::msg)
        });
    }
    {
        let (items, status) = (items.clone(), status.clone());
        bridge::follow("tray", &["items", "status"], move |path, value| {
            match path {
                "items" => items.publish(value),
                _ => status.publish(value),
            };
        })?;
    }
    svc.run(async move {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

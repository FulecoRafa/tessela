//! `settings`: for any app, its own settings and the desktop's. Which space
//! is written is not the guest's to say: it comes with the process.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tessela_service::{Error, Service, Timer, unblock};
use std::time::Duration;

use crate::broker;

#[derive(Deserialize)]
struct Set {
    key: String,
    value: Value,
}

pub fn run() -> anyhow::Result<()> {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    let mut svc = Service::new("settings");
    let own = svc.topic("own", Value::Object(Map::new()));
    let global = svc.topic("global", Value::Object(Map::new()));
    let space = app.clone();
    svc.method("set", move |a: Set| {
        let space = space.clone();
        async move {
            unblock(move || broker::request(&json!({ "op": "settings-set", "space": space, "key": a.key, "value": a.value, "layer": "user" })))
                .await
                .map(drop)
                .map_err(Error::msg)
        }
    });
    broker::watching(json!({ "op": "settings-watch", "app": app }), move |s| {
        own.publish(s["own"].clone());
        global.publish(s["global"].clone());
    })?;
    svc.run(async {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

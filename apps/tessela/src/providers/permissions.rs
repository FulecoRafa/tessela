//! `permissions`: what Settings draws, a window into the broker: requests,
//! decisions and every app's settings. Only a system app may ask for it
//! (project.rs), since it is how a decision gets made.

use serde::Deserialize;
use serde_json::{Value, json};
use tessela_service::{Error, Service, Timer, unblock};

use crate::broker;
use std::time::Duration;

#[derive(Deserialize)]
struct Decide {
    id: u64,
    decision: String,
}

#[derive(Deserialize)]
struct Revoke {
    app: String,
    provider: String,
    permission: String,
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct SetSetting {
    space: String,
    key: String,
    value: Value,
}

#[derive(Deserialize)]
struct Secret {
    owner: String,
    name: String,
}

#[derive(Deserialize)]
struct ResetSetting {
    space: String,
    key: String,
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("permissions");
    let pending = svc.topic("pending", Value::Array(Vec::new()));
    let grants = svc.topic("grants", Value::Array(Vec::new()));
    let trace = svc.topic("trace", Value::Array(Vec::new()));
    let titles = svc.topic("titles", json!({}));
    let settings = svc.topic("settings", Value::Array(Vec::new()));
    let left_behind = svc.topic("leftBehind", Value::Array(Vec::new()));
    let problems = svc.topic("problems", json!({ "truncated": false }));
    let secrets = svc.topic("secrets", Value::Array(Vec::new()));
    svc.method("decide", |a: Decide| async move {
        unblock(move || broker::request(&json!({ "op": "decide", "id": a.id, "decision": a.decision })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    svc.method("revoke", |a: Revoke| async move {
        unblock(move || broker::request(&json!({ "op": "revoke", "app": a.app, "provider": a.provider, "permission": a.permission, "scope": a.scope })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    svc.method("setSetting", |a: SetSetting| async move {
        unblock(move || broker::request(&json!({ "op": "settings-set", "space": a.space, "key": a.key, "value": a.value, "layer": "user" })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    svc.method("resetSetting", |a: ResetSetting| async move {
        unblock(move || broker::request(&json!({ "op": "settings-reset", "space": a.space, "key": a.key, "layer": "user" })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    // From the vault first: an index that outlives its secret only shows a name.
    svc.method("forgetSecret", |a: Secret| async move {
        unblock(move || super::secrets::forget(&a.owner, &a.name)).await.map_err(Error::msg)
    });
    let env = |var| std::env::var(var).unwrap_or_default();
    broker::watching(json!({ "op": "watch", "wayland": env("WAYLAND_DISPLAY"), "x11": env("DISPLAY") }), move |s| {
        pending.publish(s["pending"].clone());
        grants.publish(s["grants"].clone());
        trace.publish(s["trace"].clone());
        titles.publish(s["titles"].clone());
        settings.publish(s["settings"].clone());
        left_behind.publish(s["left_behind"].clone());
        secrets.publish(s["secrets"].clone());
        problems.publish(json!({ "permissions": s["permissions_error"], "permissionsFile": s["permissions_file"],
                                 "settings": s["settings_error"], "settingsFile": s["settings_file"], "truncated": s["truncated"] == true,
                                 "manifests": s["manifests"] }));
    })?;
    svc.run(async {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

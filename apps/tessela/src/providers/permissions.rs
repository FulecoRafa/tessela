//! `permissions`: what Settings draws, a window into the broker. Only a system
//! app may ask for it (project.rs), since it is how a decision gets made.

use std::io::{BufRead, BufReader, Write};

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
    permission: String,
    #[serde(default)]
    scope: String,
}

fn publish_lines(mut on_state: impl FnMut(Value)) -> std::io::Result<()> {
    let mut conn = broker::connect()?;
    writeln!(conn, "{}", json!({ "op": "watch" }))?;
    for line in BufReader::new(conn).lines() {
        if let Ok(state) = serde_json::from_str(&line?) {
            on_state(state);
        }
    }
    Ok(())
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("permissions");
    let pending = svc.topic("pending", Value::Array(Vec::new()));
    let grants = svc.topic("grants", Value::Array(Vec::new()));
    let trace = svc.topic("trace", Value::Array(Vec::new()));
    svc.method("decide", |a: Decide| async move {
        unblock(move || broker::request(&json!({ "op": "decide", "id": a.id, "decision": a.decision })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    svc.method("revoke", |a: Revoke| async move {
        unblock(move || broker::request(&json!({ "op": "revoke", "app": a.app, "permission": a.permission, "scope": a.scope })))
            .await
            .map(drop)
            .map_err(Error::msg)
    });
    let topics = (pending, grants, trace);
    std::thread::Builder::new().name("watch".into()).spawn(move || {
        let (pending, grants, trace) = topics;
        loop {
            // A broker that went away is started again by the next connect.
            let done = publish_lines(|s| {
                pending.publish(s["pending"].clone());
                grants.publish(s["grants"].clone());
                trace.publish(s["trace"].clone());
            });
            if let Err(e) = done {
                log::warn!("permissions: {e}");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;
    svc.run(async {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

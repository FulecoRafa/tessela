//! `notifications`: post a notification, and, with a permission of its own,
//! read and answer everyone's (docs/adr/0029). The store and the D-Bus name
//! are the bridge's, one per session; this provider runs for one app, checks
//! its permissions and passes on, naming the app itself.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tessela_dbus::notifications::Notification;
use tessela_service::{Error, Service, Timer, Topic, unblock};

use super::system;
use crate::bridge;

const POST: &str = bridge::POST;
const POST_TITLE: &str = bridge::POST_TITLE;
const MANAGE: &str = "notifications.manage";
const MANAGE_TITLE: &str = "Ler e responder às notificações de todos os apps";
pub const TITLES: &[(&str, &str)] = &[(POST, POST_TITLE), (MANAGE, MANAGE_TITLE)];

#[derive(Deserialize)]
struct Post {
    summary: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    actions: Vec<Value>,
    #[serde(default)]
    urgency: Option<u8>,
    #[serde(default)]
    replaces: u32,
}

#[derive(Deserialize)]
struct Id {
    id: u32,
}

#[derive(Deserialize)]
struct Invoke {
    id: u32,
    key: String,
}

fn app() -> String {
    std::env::var("TESSELA_APP").unwrap_or_default()
}

/// The app's own notification, posted through tessela: closing it needs no
/// more than posting did.
fn own(list: &[Notification], id: u32, app: &str) -> bool {
    list.iter().any(|n| n.id == id && !n.dbus && n.from == app)
}

async fn bridge_call(method: &'static str, args: Value) -> Result<Value, Error> {
    unblock(move || bridge::call("notifications", method, args)).await.map_err(Error::msg)
}

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("notifications");
    let list = svc.topic("list", Vec::<Notification>::new());
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "notifications", "list", MANAGE, MANAGE_TITLE);

    svc.method("post", move |p: Post| async move {
        system::check("notifications", "post".into(), POST, POST_TITLE).await?;
        let args = json!({
            "app": app(),
            "summary": p.summary,
            "body": p.body,
            "icon": p.icon,
            "actions": p.actions,
            "urgency": p.urgency,
            "replaces": p.replaces,
        });
        bridge_call("post", args).await
    });
    let l = list.clone();
    svc.method("dismiss", move |a: Id| {
        let l = l.clone();
        async move {
            if !own(&l.get(), a.id, &app()) {
                system::check("notifications", "dismiss".into(), MANAGE, MANAGE_TITLE).await?;
            }
            bridge_call("dismiss", json!({ "id": a.id })).await
        }
    });
    svc.method("invoke", move |a: Invoke| async move {
        system::check("notifications", "invoke".into(), MANAGE, MANAGE_TITLE).await?;
        bridge_call("invoke", json!({ "id": a.id, "key": a.key })).await
    });

    follow(&list, &status)?;
    svc.run(async move {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

/// The bridge's `list` and `status`, as they change.
fn follow(list: &Topic<Vec<Notification>>, status: &Topic<Value>) -> std::io::Result<()> {
    let (list, status) = (list.clone(), status.clone());
    bridge::follow("notifications", &["list", "status"], move |path, value| match path {
        "list" => {
            if let Ok(l) = serde_json::from_value(value) {
                list.publish(l);
            }
        }
        _ => {
            status.publish(value);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_own_notification_is_closed_without_asking() {
        let mut mine = Notification::new("a", "hi");
        mine.id = 1;
        let mut dbus = Notification::new("a", "hi");
        (dbus.id, dbus.dbus) = (2, true);
        let mut theirs = Notification::new("b", "hi");
        theirs.id = 3;
        let list = [mine, dbus, theirs];
        assert!(own(&list, 1, "a"));
        assert!(!own(&list, 2, "a"));
        assert!(!own(&list, 3, "a"));
        assert!(!own(&list, 9, "a"));
    }
}

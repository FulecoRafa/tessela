//! `badges`: the count, progress and urgency other programs put on their
//! launcher icon (`com.canonical.Unity.LauncherEntry`, docs/adr/0035). The
//! bridge listens on the bus from the start and keeps the sum; this provider
//! runs for one app and checks its permission.
//!
//! ```text
//! list: [{ app, count?, progress?, urgent, from }]   app: a desktop id
//! status: { state, detail }
//! ```

use std::time::Duration;

use serde_json::Value;
use tessela_service::{Service, Timer};

use super::system;
use crate::bridge;

const READ: &str = "badges.read";
const READ_TITLE: &str = "Ver contadores e progresso dos apps";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE)];

pub fn run() -> anyhow::Result<()> {
    let mut svc = Service::new("badges");
    let list = svc.topic("list", Value::Array(Vec::new()));
    let status = svc.topic("status", system::status("starting", Value::Null));
    system::guard(&mut svc, "badges", "list", READ, READ_TITLE);
    {
        let (list, status) = (list.clone(), status.clone());
        bridge::follow("badges", &["list", "status"], move |path, value| {
            match path {
                "list" => list.publish(value),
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

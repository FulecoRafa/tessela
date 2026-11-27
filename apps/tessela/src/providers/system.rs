//! What the system providers share (docs/adr/0029): a `status` topic that says
//! whether this system has a backend, and topics read only with a permission.

use serde::Serialize;
use serde_json::{Value, json};
use tessela_service::{Error, Service, unblock};

use crate::broker;

/// The `status` topic: `ok`, `unsupported` (this system has no backend for the
/// function), `unavailable` (it has one, and it does not answer: no UPower, no
/// session bus), `taken` (another program owns the name, with `owner`) or
/// `denied` (the system's own setting turns it off).
pub fn status(state: &str, detail: impl Serialize) -> Value {
    json!({ "state": state, "detail": detail })
}

pub fn ok() -> Value {
    status("ok", Value::Null)
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn unsupported(why: &str) -> Value {
    status("unsupported", why)
}

/// Make reading `path` ask the broker for `permission` first.
pub fn guard(svc: &mut Service, provider: &'static str, path: &str, permission: &'static str, title: &'static str) {
    let method = path.to_string();
    svc.guard(path, move || check(provider, method.clone(), permission, title));
}

/// The broker's answer, off the service's thread: it may wait on the user.
pub async fn check(provider: &'static str, method: String, permission: &'static str, title: &'static str) -> Result<(), Error> {
    unblock(move || broker::allowed(provider, &method, permission, title, "").map_err(|d| Error::msg(d.error(permission)))).await
}

/// Wait for the next item of `changes` (a backend's "read again") or `poll`,
/// whichever comes first; a burst of changes is one. A stream that ended is
/// dropped for the polling alone.
#[cfg(target_os = "linux")]
pub async fn next_change(changes: &mut tessela_service::futures_lite::stream::BoxedLocal<()>, poll: std::time::Duration) {
    use tessela_service::futures_lite::StreamExt;
    use tessela_service::Timer;
    let ended = tessela_service::futures_lite::future::or(async { changes.next().await.is_none() }, async {
        Timer::after(poll).await;
        false
    })
    .await;
    if ended {
        *changes = tessela_service::futures_lite::stream::pending().boxed_local();
    }
    Timer::after(std::time::Duration::from_millis(150)).await;
}

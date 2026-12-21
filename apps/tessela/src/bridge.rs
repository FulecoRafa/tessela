//! `tessela bridge`: the one process that answers for tessela on the
//! system's buses (docs/adr/0029). Started on demand, like the broker, by the
//! first `notifications`, `tray` or `badges` provider that needs it; one per
//! session.
//!
//! It serves three services of the usual protocol in `$XDG_RUNTIME_DIR/tessela/bridge/`,
//! `notifications`, `tray` and `badges`, to the providers of each app, which
//! check permissions and pass on. On Linux it is also, when nobody else is,
//! `org.freedesktop.Notifications` and `org.kde.StatusNotifierWatcher`: names
//! claimed without taking them from anyone ([`tessela_dbus::names`]). Badges
//! (`com.canonical.Unity.LauncherEntry`) are broadcast, so it only listens.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tessela_dbus::item::Item;
use tessela_dbus::launcher_entry::Badge;
use tessela_dbus::notifications::{Notification, NotificationAction, Store};
use tessela_service::{Error, Host, Service, Timer, Topic};

use crate::broker;
use crate::providers::system;

#[cfg(target_os = "macos")]
mod user_notifications;

/// What a D-Bus caller asks for when it posts: the permission of `provider:notifications`.
pub const POST: &str = "notifications.post";
pub const POST_TITLE: &str = "Mostrar notificações";

const MAX_SUMMARY: usize = 400;
const MAX_BODY: usize = 4000;
const MAX_ACTIONS: usize = 8;

pub fn dir() -> PathBuf {
    broker::tessela_runtime().join("bridge")
}

fn socket(service: &str) -> PathBuf {
    dir().join(format!("{service}.sock"))
}

/// What a tessela app posts, through its `notifications` provider. `app` is
/// set by the provider, from the process it runs for, never by the guest.
#[derive(Deserialize)]
struct Post {
    app: String,
    summary: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    actions: Vec<Action>,
    #[serde(default)]
    urgency: Option<u8>,
    #[serde(default)]
    replaces: u32,
}

#[derive(Deserialize)]
struct Action {
    key: String,
    label: String,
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

#[derive(Deserialize)]
struct Key {
    key: String,
}

fn clip(text: String, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => text[..at].to_string(),
        None => text,
    }
}

fn notification(p: Post) -> Notification {
    let mut n = Notification::new(p.app.clone(), clip(p.summary, MAX_SUMMARY));
    n.app_name = p.app;
    n.body = clip(p.body, MAX_BODY);
    n.icon = clip(p.icon, MAX_SUMMARY);
    n.actions = p.actions.into_iter().take(MAX_ACTIONS).map(|a| NotificationAction { key: clip(a.key, 64), label: clip(a.label, 64) }).collect();
    n.urgency = p.urgency.unwrap_or(1).min(2);
    n
}

/// `tessela bridge`. Exits quietly if another one holds the lock.
pub fn run() -> anyhow::Result<()> {
    let runtime = broker::make_runtime()?;
    let lock = std::fs::File::create(runtime.join("bridge.lock"))?;
    // SAFETY: a valid descriptor, kept open for the life of the process.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let store = Store::new();
    let bus = Bus::default();

    let mut notes = Service::new("notifications");
    let list = notes.topic("list", Vec::<Notification>::new());
    let notes_status = notes.topic("status", system::status("starting", Value::Null));
    {
        let list = list.clone();
        let s = store.clone();
        store.on_change(move || {
            list.publish(s.list());
        });
    }
    let s = store.clone();
    notes.method_sync("post", move |p: Post| {
        if p.app.is_empty() || p.summary.is_empty() {
            return Err(Error::msg("a notification needs an app and a summary"));
        }
        let replaces = p.replaces;
        let n = notification(p);
        let posted = n.clone();
        let (id, dropped) = s.post(n, replaces);
        if let Some(old) = dropped {
            system_remove(old.id);
        }
        system_notify(id, &posted);
        Ok(id)
    });
    let (s, b) = (store.clone(), bus.clone());
    notes.method("dismiss", move |a: Id| {
        let (s, b) = (s.clone(), b.clone());
        async move {
            system_remove(a.id);
            Ok(tessela_dbus::notifications::close(b.conn().as_ref(), &s, a.id, tessela_dbus::notifications::Reason::Dismissed).await)
        }
    });
    let (s, b) = (store.clone(), bus.clone());
    notes.method("invoke", move |a: Invoke| {
        let (s, b) = (s.clone(), b.clone());
        async move { Ok(tessela_dbus::notifications::invoke(b.conn().as_ref(), &s, a.id, &a.key).await) }
    });

    let mut tray = Service::new("tray");
    let items = tray.topic("items", Vec::<Item>::new());
    let tray_status = tray.topic("status", system::status("starting", Value::Null));
    for (name, secondary) in [("activate", false), ("secondaryActivate", true)] {
        let (items, b) = (items.clone(), bus.clone());
        tray.method(name, move |a: Key| {
            let (items, b) = (items.clone(), b.clone());
            async move { activate(&b, &items.get(), &a.key, secondary).await }
        });
    }

    let mut badges = Service::new("badges");
    let badge_list = badges.topic("list", Vec::<Badge>::new());
    let badges_status = badges.topic("status", system::status("starting", Value::Null));

    let backend = Backend { store, bus, notes_status, items, tray_status, badge_list, badges_status };
    Host::new()
        .dir(dir())
        .keep_running_without_parent()
        .add(notes)
        .add(tray)
        .add(badges)
        .run(async move {
            backend.run().await;
            loop {
                Timer::after(Duration::from_secs(3600)).await;
            }
        })?;
    drop(lock);
    Ok(())
}

/// The session bus, once there is one.
#[derive(Clone, Default)]
struct Bus(std::rc::Rc<std::cell::OnceCell<tessela_dbus::zbus::Connection>>);

impl Bus {
    fn conn(&self) -> Option<tessela_dbus::zbus::Connection> {
        self.0.get().cloned()
    }
}

struct Backend {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    store: Store,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    bus: Bus,
    notes_status: Topic<Value>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    items: Topic<Vec<Item>>,
    tray_status: Topic<Value>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    badge_list: Topic<Vec<Badge>>,
    badges_status: Topic<Value>,
}

/// Only an item in the list: the guest never names a bus destination of its own.
#[cfg(target_os = "linux")]
async fn activate(bus: &Bus, items: &[Item], key: &str, secondary: bool) -> Result<(), Error> {
    use tessela_dbus::{item, watcher};
    let listed = items.iter().find(|i| i.key == key).ok_or_else(|| Error::msg("no such item"))?;
    let conn = bus.conn().ok_or_else(|| Error::msg("no session bus"))?;
    let (service, path) = watcher::split_entry(&listed.key);
    let done = if secondary { item::secondary_activate(&conn, &service, &path).await } else { item::activate(&conn, &service, &path).await };
    done.map_err(Error::msg)
}

#[cfg(not(target_os = "linux"))]
async fn activate(_: &Bus, _: &[Item], _: &str, _: bool) -> Result<(), Error> {
    Err(Error::msg("unsupported"))
}

/// A tessela app's notification, shown by the system too where it can. On
/// Linux the bridge is that system (or someone else is, and the app's
/// notification stays in tessela).
fn system_notify(_id: u32, _n: &Notification) {
    #[cfg(target_os = "macos")]
    user_notifications::show(_id, _n);
}

fn system_remove(_id: u32) {
    #[cfg(target_os = "macos")]
    user_notifications::remove(_id);
}

#[cfg(not(target_os = "linux"))]
impl Backend {
    async fn run(self) {
        #[cfg(target_os = "macos")]
        let bundle = user_notifications::bundle();
        #[cfg(not(target_os = "macos"))]
        let bundle: Option<String> = None;
        match bundle {
            #[cfg(target_os = "macos")]
            Some(bundle) => user_notifications::start(bundle, self.notes_status.clone()),
            _ => {
                self.notes_status.publish(system::status(
                    "ok",
                    "kept by tessela: the system shows them only from inside an app bundle (packaging/macos)",
                ));
            }
        }
        self.tray_status.publish(system::unsupported("no public API reads other apps' status items on this system"));
        self.badges_status.publish(system::unsupported("apps put their badges on the Dock themselves on this system"));
    }
}

#[cfg(target_os = "linux")]
impl Backend {
    async fn run(self) {
        use std::sync::Arc;
        use tessela_dbus::notifications::{self, Server};
        use tessela_dbus::watcher::{Items, Watcher};
        use tessela_service::spawn;

        let (ask_tx, ask_rx) = async_channel_like();
        let ask: notifications::Ask = Arc::new(move |id, from| {
            let _ = ask_tx.send((id, from));
        });
        let watched = Items::new();
        // Served on the builder: an interface added after the connection is
        // up can miss the first call (see tessela_dbus::p2p::pair).
        let builder = tessela_dbus::zbus::connection::Builder::session()
            .and_then(|b| b.serve_at(notifications::PATH, Server::new(self.store.clone(), ask)))
            .and_then(|b| b.serve_at(tessela_dbus::watcher::PATH, Watcher::new(watched.clone())));
        let conn = match builder {
            Ok(b) => tessela_service::dbus::connect(b).await,
            Err(e) => Err(e),
        };
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                let why = format!("session bus: {e}");
                self.notes_status.publish(system::status("unavailable", &why));
                self.tray_status.publish(system::status("unavailable", &why));
                self.badges_status.publish(system::status("unavailable", &why));
                return;
            }
        };
        let _ = self.bus.0.set(conn.clone());

        // Notifications from D-Bus wait, hidden, for the broker.
        {
            let (store, bus) = (self.store.clone(), self.bus.clone());
            spawn(async move {
                while let Ok((id, from)) = ask_rx.recv().await {
                    let (store, bus) = (store.clone(), bus.clone());
                    spawn(async move {
                        let asked = from.clone();
                        let allowed = tessela_service::unblock(move || {
                            let q = broker::question(&asked, "notifications", "Notify", POST, POST_TITLE, "");
                            broker::request(&q).is_ok_and(|r| broker::Denial::of_reply(&r).is_ok())
                        })
                        .await;
                        if allowed {
                            store.show(id);
                        } else {
                            notifications::close(bus.conn().as_ref(), &store, id, notifications::Reason::Undefined).await;
                        }
                    })
                    .detach();
                }
            })
            .detach();
        }

        badges(&conn, self.badge_list.clone(), self.badges_status.clone());
        claim::<Server>(&conn, notifications::NAME, notifications::PATH, &self.notes_status, "receives D-Bus notifications").await;
        tray(&conn, watched, &self.items, &self.tray_status).await;
    }
}

/// Badges: every `LauncherEntry.Update` on the bus, from now on. Nothing
/// before can be read back; apps send again when they change.
#[cfg(target_os = "linux")]
fn badges(conn: &tessela_dbus::zbus::Connection, list: Topic<Vec<Badge>>, status: Topic<Value>) {
    use tessela_dbus::launcher_entry::{self, Badges};
    let conn = conn.clone();
    tessela_service::spawn(async move {
        let badges = Badges::new();
        status.publish(system::status("ok", json!({ "interface": launcher_entry::IFACE })));
        let shown = badges.clone();
        let done = launcher_entry::listen(&conn, &badges, move || {
            list.publish(shown.list());
        })
        .await;
        if let Err(e) = done {
            status.publish(system::status("unavailable", format!("listening for badges: {e}")));
        }
    })
    .detach();
}

/// A channel the D-Bus callback (any thread) sends on and a host task reads.
#[cfg(target_os = "linux")]
fn async_channel_like() -> (std::sync::mpsc::Sender<(u32, String)>, Receiver) {
    let (tx, rx) = std::sync::mpsc::channel();
    (tx, Receiver(std::sync::Arc::new(std::sync::Mutex::new(rx))))
}

/// The std receiver, read off the host thread.
#[cfg(target_os = "linux")]
struct Receiver(std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<(u32, String)>>>);

#[cfg(target_os = "linux")]
impl Receiver {
    async fn recv(&self) -> Result<(u32, String), ()> {
        let rx = self.0.clone();
        tessela_service::unblock(move || rx.lock().map_err(drop)?.recv().map_err(drop)).await
    }
}

/// Claim `name` for the interface already served at `path`. Taken: stop
/// serving it there, and say who has it. Lost later: the same.
#[cfg(target_os = "linux")]
async fn claim<I: tessela_dbus::zbus::object_server::Interface>(
    conn: &tessela_dbus::zbus::Connection,
    name: &'static str,
    path: &'static str,
    status: &Topic<Value>,
    what: &'static str,
) -> bool {
    use tessela_dbus::names::{self, Claim};
    match names::claim(conn, name).await {
        Ok(Claim::Owned) => {
            status.publish(system::status("ok", json!({ "name": name, "role": what })));
            let (conn, status) = (conn.clone(), status.clone());
            tessela_service::spawn(async move {
                if names::lost(&conn, name).await.is_ok() {
                    let _ = conn.object_server().remove::<I, _>(path).await;
                    status.publish(system::status("taken", json!({ "name": name, "owner": names::owner(&conn, name).await })));
                }
            })
            .detach();
            true
        }
        Ok(Claim::Taken(owner)) => {
            let _ = conn.object_server().remove::<I, _>(path).await;
            status.publish(system::status("taken", json!({ "name": name, "owner": owner })));
            false
        }
        Err(e) => {
            let _ = conn.object_server().remove::<I, _>(path).await;
            status.publish(system::status("unavailable", format!("{name}: {e}")));
            false
        }
    }
}

/// The tray: the watcher when nobody else is, a host of the other one
/// otherwise. Either way the items are read again on every change, and every
/// few seconds for what items say only through their own signals.
#[cfg(target_os = "linux")]
async fn tray(conn: &tessela_dbus::zbus::Connection, watched: tessela_dbus::watcher::Items, items: &Topic<Vec<Item>>, status: &Topic<Value>) {
    use tessela_dbus::zbus::fdo::DBusProxy;
    use tessela_dbus::{item, names, watcher};
    use tessela_service::futures_lite::StreamExt;
    use tessela_service::spawn;

    let ours = claim::<watcher::Watcher>(conn, watcher::NAME, watcher::PATH, status, "watcher and host").await;
    if ours {
        // Items whose program left the bus go with it.
        let (conn, watched) = (conn.clone(), watched.clone());
        spawn(async move {
            let Ok(dbus) = DBusProxy::new(&conn).await else { return };
            let Ok(mut owners) = dbus.receive_name_owner_changed().await else { return };
            while let Some(signal) = owners.next().await {
                if let Ok(a) = signal.args()
                    && a.new_owner().is_none()
                {
                    watcher::forget(&conn, &watched, a.name()).await;
                }
            }
        })
        .detach();
    } else {
        let host = format!("org.kde.StatusNotifierHost-{}", std::process::id());
        let registered = matches!(names::claim(conn, &host).await, Ok(names::Claim::Owned)) && watcher::register_host(conn, &host).await.is_ok();
        let owner = names::owner(conn, watcher::NAME).await;
        if registered {
            status.publish(system::status("ok", json!({ "name": watcher::NAME, "role": "host", "owner": owner })));
        } else if owner.is_none() {
            status.publish(system::status("unavailable", "no StatusNotifierWatcher answers"));
        }
    }
    let mut changes = match tessela_service::dbus::signals_from(conn, watcher::NAME).await {
        Ok(s) => s.boxed_local(),
        Err(_) => tessela_service::futures_lite::stream::pending().boxed_local(),
    };
    loop {
        if !ours && let Ok(foreign) = watcher::foreign_items(conn).await {
            watched.replace(foreign);
        }
        let mut read = Vec::new();
        for r in watched.list() {
            if let Ok(mut i) = item::read(conn, &r.service, &r.path).await {
                i.key = r.key.clone();
                i.from = r.from.clone();
                read.push(i);
            }
        }
        items.publish(read);
        system::next_change(&mut changes, Duration::from_secs(3)).await;
    }
}

/// A connection to the bridge's `service`, starting the bridge if nobody listens.
fn connect(service: &str) -> std::io::Result<UnixStream> {
    if let Ok(c) = UnixStream::connect(socket(service)) {
        return Ok(c);
    }
    if crate::confine::active() {
        return Err(std::io::Error::other("a sandbox does not start the bridge"));
    }
    let mut failed = std::io::Error::other("no executable to start the bridge from");
    for exe in executables() {
        match start(&exe, service) {
            Ok(c) => return Ok(c),
            Err(e) => failed = std::io::Error::other(format!("{}: {e}", exe.display())),
        }
    }
    Err(failed)
}

fn start(exe: &std::path::Path, service: &str) -> std::io::Result<UnixStream> {
    let mut c = Command::new(exe);
    // It answers for every app, so not as the one that happened to ask first.
    c.arg("bridge").env_remove("TESSELA_APP").stdin(Stdio::null()).stdout(Stdio::null()).stderr(broker::log_file());
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut started = c.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let connected = loop {
        match UnixStream::connect(socket(service)) {
            Ok(c) => break Ok(c),
            Err(e) if Instant::now() > deadline => break Err(e),
            // An older Tessela.app without `bridge`, say: the next one.
            Err(_) if matches!(started.try_wait(), Ok(Some(status)) if !status.success()) => {
                break Err(std::io::Error::other("the bridge did not start"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    broker::reap(started, "bridge");
    connected
}

/// What the bridge may run as, in order. On macOS, Tessela.app's first when
/// it is installed: the system shows the notifications as coming from the
/// bundle the bridge runs in, and that should not be whichever app happened
/// to start it.
fn executables() -> Vec<PathBuf> {
    let mut found = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        for app in [PathBuf::from("/Applications"), home.join("Applications")] {
            let stub = app.join("Tessela.app/Contents/MacOS/tessela");
            if stub.is_file() {
                found.push(stub);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && !found.contains(&exe)
    {
        found.push(exe);
    }
    found
}

/// One `call` to the bridge's `service`. Blocking: run it with `unblock`.
pub fn call(service: &str, method: &str, args: Value) -> Result<Value, String> {
    let mut conn = connect(service).map_err(|e| format!("bridge: {e}"))?;
    conn.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
    writeln!(conn, "{}", json!({ "id": 1, "op": "call", "method": method, "args": args })).map_err(|e| format!("bridge: {e}"))?;
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line).map_err(|e| format!("bridge: {e}"))?;
    let reply: Value = serde_json::from_str(&line).map_err(|e| format!("bridge: {e}"))?;
    match reply.get("error") {
        Some(e) => Err(e.as_str().unwrap_or("error").to_string()),
        None => Ok(reply["result"].clone()),
    }
}

/// Follow `paths` of the bridge's `service` on a thread of its own: every value
/// goes to `on_value`, and a lost bridge is reconnected (and started again).
pub fn follow(service: &'static str, paths: &'static [&'static str], mut on_value: impl FnMut(&str, Value) + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new().name(format!("bridge-{service}")).spawn(move || {
        loop {
            let run = (|| -> std::io::Result<()> {
                let mut conn = connect(service)?;
                for (i, path) in paths.iter().enumerate() {
                    writeln!(conn, "{}", json!({ "id": i + 1, "op": "subscribe", "path": path }))?;
                }
                for line in BufReader::new(conn).lines() {
                    let line: Value = serde_json::from_str(&line?).unwrap_or(Value::Null);
                    let path = line["id"].as_u64().and_then(|i| paths.get((i as usize).checked_sub(1)?));
                    if let (Some(path), Some(v)) = (path, line.get("event")) {
                        on_value(path, v.clone());
                    }
                }
                Ok(())
            })();
            if let Err(e) = run {
                log::warn!("bridge {service}: {e}");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_app_posts_is_bounded() {
        let n = notification(Post {
            app: "a".into(),
            summary: "s".repeat(MAX_SUMMARY + 10),
            body: String::new(),
            icon: String::new(),
            actions: (0..20).map(|i| Action { key: i.to_string(), label: "x".into() }).collect(),
            urgency: Some(9),
            replaces: 0,
        });
        assert_eq!(n.summary.chars().count(), MAX_SUMMARY);
        assert_eq!(n.actions.len(), MAX_ACTIONS);
        assert_eq!((n.urgency, n.from.as_str(), n.dbus), (2, "a", false));
        assert_eq!(clip("ação".into(), 2), "aç");
    }
}

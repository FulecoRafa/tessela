//! A StatusNotifierWatcher (`org.kde.StatusNotifierWatcher`), for sessions
//! where nobody else serves one, and the client side for sessions where
//! someone does (waybar, a KDE or GNOME shell with the extension).

use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

use crate::value::{self, PropsExt};

pub const NAME: &str = "org.kde.StatusNotifierWatcher";
pub const PATH: &str = "/StatusNotifierWatcher";

/// One registered item.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Registered {
    /// `service` + `path`: what `RegisteredStatusNotifierItems` lists.
    pub key: String,
    /// The bus name to call it on.
    pub service: String,
    pub path: String,
    /// The unique name of the connection that registered it, empty when not
    /// known (a foreign watcher's items, a peer-to-peer connection).
    #[serde(skip)]
    pub unique: String,
    /// Who registered it: `dbus:<executable>`, weak as such (ADR 0029).
    pub from: String,
}

/// An entry of `RegisteredStatusNotifierItems`: a bus name with the object
/// path after it, or a bare name at the default path.
pub fn split_entry(entry: &str) -> (String, String) {
    match entry.find('/') {
        Some(i) => (entry[..i].to_string(), entry[i..].to_string()),
        None => (entry.to_string(), "/StatusNotifierItem".to_string()),
    }
}

type OnChange = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    items: Vec<Registered>,
    hosts: Vec<String>,
    on_change: Option<OnChange>,
}

/// The items a watcher holds. Cheap to clone.
#[derive(Clone, Default)]
pub struct Items(Arc<Mutex<Inner>>);

impl Items {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        self.lock().on_change = Some(Arc::new(f));
    }

    fn changed(&self) {
        let f = self.lock().on_change.clone();
        if let Some(f) = f {
            f();
        }
    }

    pub fn list(&self) -> Vec<Registered> {
        self.lock().items.clone()
    }

    pub fn keys(&self) -> Vec<String> {
        self.lock().items.iter().map(|i| i.key.clone()).collect()
    }

    /// Answers whether it is new.
    pub fn add(&self, item: Registered) -> bool {
        let new = {
            let mut s = self.lock();
            let new = !s.items.iter().any(|i| i.key == item.key);
            if new {
                s.items.push(item);
            }
            new
        };
        if new {
            self.changed();
        }
        new
    }

    /// Drop every item `name` (a unique or well-known name) served, now that
    /// it left the bus. Answers their keys.
    pub fn forget(&self, name: &str) -> Vec<String> {
        let gone: Vec<String> = {
            let mut s = self.lock();
            let (gone, kept) = std::mem::take(&mut s.items)
                .into_iter()
                .partition::<Vec<_>, _>(|i| i.service == name || i.unique == name);
            s.items = kept;
            gone.into_iter().map(|i| i.key).collect()
        };
        if !gone.is_empty() {
            self.changed();
        }
        gone
    }

    /// The whole list, for a foreign watcher's items.
    pub fn replace(&self, items: Vec<Registered>) {
        let changed = {
            let mut s = self.lock();
            let changed = s.items != items;
            s.items = items;
            changed
        };
        if changed {
            self.changed();
        }
    }
}

/// The watcher interface. Serve it at [`PATH`].
pub struct Watcher {
    items: Items,
}

impl Watcher {
    pub fn new(items: Items) -> Self {
        Self { items }
    }
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let unique = header.sender().map(|s| s.to_string()).unwrap_or_default();
        // Ayatana items pass only their object path; the sender is the service.
        let (bus, path) = if service.starts_with('/') {
            (unique.clone(), service)
        } else {
            split_entry(&service)
        };
        if bus.is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "an item needs a bus name".into(),
            ));
        }
        let from =
            crate::caller::identify(conn, (!unique.is_empty()).then_some(unique.as_str())).await;
        let key = format!("{bus}{path}");
        let item = Registered {
            key: key.clone(),
            service: bus,
            path,
            unique,
            from,
        };
        if self.items.add(item) {
            let _ = Self::status_notifier_item_registered(&emitter, &key).await;
            let _ = self
                .registered_status_notifier_items_changed(&emitter)
                .await;
        }
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        service: String,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let new = {
            let mut s = self.items.lock();
            let new = !s.hosts.contains(&service);
            if new {
                s.hosts.push(service);
            }
            new
        };
        if new {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.keys()
    }

    /// tessela itself is a host whenever it serves the watcher.
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    pub async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// `name` left the bus: drop its items and tell hosts.
pub async fn forget(conn: &Connection, items: &Items, name: &str) {
    let gone = items.forget(name);
    if gone.is_empty() {
        return;
    }
    if let Ok(e) = SignalEmitter::new(conn, PATH) {
        for key in &gone {
            let _ = Watcher::status_notifier_item_unregistered(&e, key).await;
        }
        if let Ok(iface) = conn.object_server().interface::<_, Watcher>(PATH).await {
            let _ = iface
                .get()
                .await
                .registered_status_notifier_items_changed(&e)
                .await;
        }
    }
}

/// Another program's watcher: its items, read now.
pub async fn foreign_items(conn: &Connection) -> zbus::Result<Vec<Registered>> {
    let props = value::all(conn, NAME, PATH, NAME).await?;
    let keys = props
        .get("RegisteredStatusNotifierItems")
        .map(|v| value::strings(v))
        .unwrap_or_default();
    let _ = props.str("ProtocolVersion");
    Ok(keys
        .into_iter()
        .map(|key| {
            let (service, path) = split_entry(&key);
            Registered {
                key,
                service: service.clone(),
                path,
                unique: String::new(),
                from: format!("dbus:{service}"),
            }
        })
        .collect())
}

/// Register as a host with another program's watcher. `host` is a name of
/// ours (`org.kde.StatusNotifierHost-<pid>`), claimed beforehand.
pub async fn register_host(conn: &Connection, host: &str) -> zbus::Result<()> {
    conn.call_method(
        Some(NAME),
        PATH,
        Some(NAME),
        "RegisterStatusNotifierHost",
        &(host,),
    )
    .await?;
    Ok(())
}

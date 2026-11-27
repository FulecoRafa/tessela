//! A notifications daemon: `org.freedesktop.Notifications`, version 1.2 of
//! the spec, keeping what it receives in a [`Store`] for the sidebar to list.
//!
//! The caller of `Notify` is a stranger (see [`crate::caller`]): its
//! notification enters the store hidden, the server reports it through the
//! `ask` callback, and whoever runs the server shows it ([`Store::show`]) or
//! closes it ([`close`] with [`Reason::Undefined`]) once the broker answers.
//! `Notify` itself answers the id at once, as the protocol expects.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, interface};

use crate::value;

pub const NAME: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
/// At most this many are kept; the oldest goes first, as expired.
pub const MAX_KEPT: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationAction {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: u32,
    /// Who posted it: a tessela app's name, or `dbus:<executable>`.
    pub from: String,
    /// What the poster calls itself: shown, never trusted.
    pub app_name: String,
    pub summary: String,
    pub body: String,
    /// An icon theme name or a file, as the poster gave it.
    pub icon: String,
    pub actions: Vec<NotificationAction>,
    /// 0 low, 1 normal, 2 critical.
    pub urgency: u8,
    /// Unix milliseconds.
    pub time: u64,
    /// It came over D-Bus: closing it and its actions are D-Bus signals.
    pub dbus: bool,
    #[serde(skip)]
    pub shown: bool,
}

impl Notification {
    pub fn new(from: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            id: 0,
            from: from.into(),
            app_name: String::new(),
            summary: summary.into(),
            body: String::new(),
            icon: String::new(),
            actions: Vec::new(),
            urgency: 1,
            time: now_ms(),
            dbus: false,
            shown: true,
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Why a notification closed, as `NotificationClosed` says it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reason {
    Expired = 1,
    Dismissed = 2,
    Closed = 3,
    Undefined = 4,
}

type OnChange = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    next: u32,
    /// Oldest first.
    list: Vec<Notification>,
    on_change: Option<OnChange>,
}

/// The notifications the server holds. Cheap to clone; shared between the
/// D-Bus interface and whoever lists them.
#[derive(Clone, Default)]
pub struct Store(Arc<Mutex<Inner>>);

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called after every change, outside the store's lock.
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        self.lock().on_change = Some(Arc::new(f));
    }

    fn changed(&self) {
        let f = self.lock().on_change.clone();
        if let Some(f) = f {
            f();
        }
    }

    /// The shown ones, newest first.
    pub fn list(&self) -> Vec<Notification> {
        self.lock()
            .list
            .iter()
            .rev()
            .filter(|n| n.shown)
            .cloned()
            .collect()
    }

    pub fn get(&self, id: u32) -> Option<Notification> {
        self.lock().list.iter().find(|n| n.id == id).cloned()
    }

    /// Add `n`, or put it in place of `replaces` if that one exists and came
    /// from the same poster. Answers its id, and the one dropped to make
    /// room, if any.
    pub fn post(&self, mut n: Notification, replaces: u32) -> (u32, Option<Notification>) {
        let (id, dropped) = {
            let mut s = self.lock();
            if let Some(old) = (replaces != 0)
                .then(|| {
                    s.list
                        .iter_mut()
                        .find(|o| o.id == replaces && o.from == n.from)
                })
                .flatten()
            {
                n.id = replaces;
                n.shown = n.shown || old.shown;
                *old = n;
                (replaces, None)
            } else {
                s.next = s.next.checked_add(1).unwrap_or(1);
                n.id = s.next;
                let id = n.id;
                s.list.push(n);
                let dropped = (s.list.len() > MAX_KEPT).then(|| s.list.remove(0));
                (id, dropped)
            }
        };
        self.changed();
        (id, dropped)
    }

    /// The broker said yes: list it.
    pub fn show(&self, id: u32) {
        let found = self
            .lock()
            .list
            .iter_mut()
            .find(|n| n.id == id)
            .map(|n| n.shown = true);
        if found.is_some() {
            self.changed();
        }
    }

    pub fn take(&self, id: u32) -> Option<Notification> {
        let taken = {
            let mut s = self.lock();
            s.list
                .iter()
                .position(|n| n.id == id)
                .map(|i| s.list.remove(i))
        };
        if taken.is_some() {
            self.changed();
        }
        taken
    }
}

/// Called with each notification that arrived over D-Bus and waits, hidden,
/// for a yes: its id and who sent it.
pub type Ask = Arc<dyn Fn(u32, String) + Send + Sync>;

/// The `org.freedesktop.Notifications` interface. Serve it at [`PATH`].
pub struct Server {
    store: Store,
    ask: Ask,
}

impl Server {
    pub fn new(store: Store, ask: Ask) -> Self {
        Self { store, ask }
    }
}

fn hint_urgency(hints: &HashMap<String, OwnedValue>) -> u8 {
    hints
        .get("urgency")
        .and_then(|v| value::int(v))
        .map_or(1, |u| u.clamp(0, 2) as u8)
}

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["actions", "body", "icon-static", "persistence"]
    }

    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> u32 {
        let sender = header.sender().map(|s| s.to_string());
        let from = crate::caller::identify(conn, sender.as_deref()).await;
        let mut n = Notification::new(from.clone(), summary);
        n.app_name = app_name;
        n.body = body;
        n.icon = app_icon;
        n.actions = (actions.chunks(2))
            .filter(|c| c.len() == 2)
            .map(|c| NotificationAction {
                key: c[0].clone(),
                label: c[1].clone(),
            })
            .collect();
        n.urgency = hint_urgency(&hints);
        n.dbus = true;
        n.shown = false;
        let (id, dropped) = self.store.post(n, replaces_id);
        if let Some(old) = dropped.filter(|o| o.dbus) {
            let _ = Self::notification_closed(&emitter, old.id, Reason::Expired as u32).await;
        }
        (self.ask)(id, from);
        id
    }

    async fn close_notification(
        &self,
        id: u32,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        if self.store.take(id).is_some() {
            let _ = Self::notification_closed(&emitter, id, Reason::Closed as u32).await;
        }
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Tessela".into(),
            "tessela".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }

    #[zbus(signal)]
    pub async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

/// Take `id` out of the store, and tell D-Bus listeners if it came from one.
pub async fn close(conn: Option<&Connection>, store: &Store, id: u32, reason: Reason) -> bool {
    let Some(n) = store.take(id) else {
        return false;
    };
    if let (true, Some(conn)) = (n.dbus, conn)
        && let Ok(e) = SignalEmitter::new(conn, PATH)
    {
        let _ = Server::notification_closed(&e, id, reason as u32).await;
    }
    true
}

/// The user chose `key` on `id`: tell its poster and close it.
pub async fn invoke(conn: Option<&Connection>, store: &Store, id: u32, key: &str) -> bool {
    let Some(n) = store.get(id) else {
        return false;
    };
    if !n.actions.iter().any(|a| a.key == key) {
        return false;
    }
    if let (true, Some(conn)) = (n.dbus, conn)
        && let Ok(e) = SignalEmitter::new(conn, PATH)
    {
        let _ = Server::action_invoked(&e, id, key).await;
    }
    close(conn, store, id, Reason::Dismissed).await
}

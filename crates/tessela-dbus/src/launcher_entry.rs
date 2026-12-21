//! `com.canonical.Unity.LauncherEntry`: the count, progress and urgency apps
//! put on their launcher icon (Telegram's unread messages, Firefox's
//! downloads, any Electron app's `app.setBadgeCount`). docs/adr/0035, layer 1.
//!
//! There is nobody to ask: an app broadcasts
//! `Update(s app_uri, a{sv} properties)`, with `app_uri` as
//! `application://<desktop id>.desktop`, and only the keys that changed.
//! Whoever shows badges listens from the start and keeps the sum
//! ([`Badges`]), and drops what an app said when it leaves the bus.
//!
//! Anyone on the session bus can speak for any desktop id, as on every
//! desktop that shows these. Each badge says who set it (`from`, as
//! [`crate::caller::identify`] names it) and the list is bounded.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_lite::StreamExt;
use serde::Serialize;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, MatchRule, MessageStream};

use crate::value;

pub const IFACE: &str = "com.canonical.Unity.LauncherEntry";
pub const UPDATE: &str = "Update";

/// More apps than this showing a badge at once is someone filling the list.
pub const MAX_ENTRIES: usize = 256;

/// What a launcher or a bar draws on an app's icon.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Badge {
    /// The desktop id (`org.telegram.desktop`), without `.desktop`.
    pub app: String,
    /// Shown only when the app says it is visible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    /// 0 to 1, shown only when the app says it is visible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    pub urgent: bool,
    /// Who said so: `flatpak:<id>`, `desktop:<id>`, `dbus:<executable>`.
    pub from: String,
}

#[derive(Debug, Clone, Default)]
struct Entry {
    sender: String,
    from: String,
    count: i64,
    count_visible: bool,
    progress: f64,
    progress_visible: bool,
    urgent: bool,
}

impl Entry {
    fn badge(&self, app: &str) -> Option<Badge> {
        let b = Badge {
            app: app.to_string(),
            count: self.count_visible.then_some(self.count),
            progress: self.progress_visible.then_some(self.progress.clamp(0.0, 1.0)),
            urgent: self.urgent,
            from: self.from.clone(),
        };
        (b.count.is_some() || b.progress.is_some() || b.urgent).then_some(b)
    }
}

/// The desktop id in an `application://….desktop` URI. Some apps send the
/// bare id or the file name; those are taken too.
pub fn app_id(uri: &str) -> Option<String> {
    let id = uri.strip_prefix("application://").unwrap_or(uri);
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    let ok = !id.is_empty()
        && id.len() <= 255
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    ok.then(|| id.to_string())
}

/// Every app's latest word, shared between the listener and its readers.
#[derive(Clone, Default)]
pub struct Badges(Arc<Mutex<BTreeMap<String, Entry>>>);

impl Badges {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the apps show now, by desktop id.
    pub fn list(&self) -> Vec<Badge> {
        self.lock()
            .iter()
            .filter_map(|(app, e)| e.badge(app))
            .collect()
    }

    /// One `Update`; true if what is shown changed. A new app past
    /// [`MAX_ENTRIES`] is ignored.
    pub fn update(
        &self,
        sender: &str,
        from: &str,
        app_uri: &str,
        props: &HashMap<String, OwnedValue>,
    ) -> bool {
        let Some(app) = app_id(app_uri) else {
            return false;
        };
        let mut all = self.lock();
        if !all.contains_key(&app) && all.len() >= MAX_ENTRIES {
            log::warn!("launcher entry: {from} past {MAX_ENTRIES} apps, {app} ignored");
            return false;
        }
        let e = all.entry(app.clone()).or_default();
        let before = e.badge(&app);
        e.sender = sender.to_string();
        e.from = from.to_string();
        for (k, v) in props {
            match k.as_str() {
                "count" => e.count = value::int(v).unwrap_or(e.count),
                "count-visible" => e.count_visible = value::boolean(v).unwrap_or(e.count_visible),
                "progress" => e.progress = value::float(v).filter(|p| p.is_finite()).unwrap_or(e.progress),
                "progress-visible" => {
                    e.progress_visible = value::boolean(v).unwrap_or(e.progress_visible)
                }
                "urgent" => e.urgent = value::boolean(v).unwrap_or(e.urgent),
                _ => {}
            }
        }
        before != e.badge(&app)
    }

    /// `sender` (a unique name) left the bus; true if a badge went with it.
    pub fn forget(&self, sender: &str) -> bool {
        let mut all = self.lock();
        let shown = |all: &BTreeMap<String, Entry>| {
            all.iter()
                .filter(|(app, e)| e.sender == sender && e.badge(app).is_some())
                .count()
        };
        let gone = shown(&all);
        all.retain(|_, e| e.sender != sender);
        gone > 0
    }
}

enum Event {
    Update(zbus::Message),
    Left(String),
}

/// Listens on `conn` for as long as it is up, keeping `badges` and calling
/// `changed` whenever what is shown changes. On a connection with no bus
/// daemon (a peer) nobody can be seen leaving, and badges stay until replaced.
pub async fn listen(conn: &Connection, badges: &Badges, mut changed: impl FnMut()) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(IFACE)?
        .member(UPDATE)?
        .build();
    let updates = MessageStream::for_match_rule(rule, conn, None)
        .await?
        .filter_map(|m| m.ok().map(Event::Update))
        .boxed();
    let left = match zbus::fdo::DBusProxy::new(conn).await {
        Ok(dbus) if conn.unique_name().is_some() => match dbus.receive_name_owner_changed().await {
            Ok(s) => s
                .filter_map(|signal| {
                    let a = signal.args().ok()?;
                    let unique = a.name().starts_with(':');
                    (unique && a.new_owner().is_none()).then(|| Event::Left(a.name().to_string()))
                })
                .boxed(),
            Err(_) => futures_lite::stream::pending().boxed(),
        },
        _ => futures_lite::stream::pending().boxed(),
    };
    let mut events = updates.or(left);
    // Who a sender is, asked once per sender.
    let mut names: HashMap<String, String> = HashMap::new();
    while let Some(ev) = events.next().await {
        let shown = match ev {
            Event::Update(msg) => {
                let header = msg.header();
                let sender = header.sender().map(|s| s.to_string());
                let Ok((uri, props)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>)>() else {
                    continue;
                };
                let key = sender.clone().unwrap_or_default();
                let from = match names.get(&key) {
                    Some(n) => n.clone(),
                    None => {
                        let n = crate::caller::identify(conn, sender.as_deref()).await;
                        names.insert(key.clone(), n.clone());
                        n
                    }
                };
                badges.update(&key, &from, &uri, &props)
            }
            Event::Left(name) => {
                names.remove(&name);
                badges.forget(&name)
            }
        };
        if shown {
            changed();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn props(kv: &[(&str, Value<'_>)]) -> HashMap<String, OwnedValue> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), OwnedValue::try_from(v.try_clone().unwrap()).unwrap()))
            .collect()
    }

    #[test]
    fn app_ids_from_uris() {
        assert_eq!(app_id("application://org.telegram.desktop.desktop").as_deref(), Some("org.telegram.desktop"));
        assert_eq!(app_id("firefox.desktop").as_deref(), Some("firefox"));
        assert_eq!(app_id("code").as_deref(), Some("code"));
        assert!(app_id("application://").is_none());
        assert!(app_id("application://../etc/passwd.desktop").is_none());
    }

    #[test]
    fn updates_add_up_and_visibility_counts() {
        let b = Badges::new();
        let uri = "application://chat.desktop";
        // A count nobody may see is no badge.
        assert!(!b.update(":1.5", "desktop:chat", uri, &props(&[("count", Value::I64(3))])));
        assert!(b.list().is_empty());
        assert!(b.update(":1.5", "desktop:chat", uri, &props(&[("count-visible", Value::Bool(true))])));
        assert_eq!(b.list()[0].count, Some(3));
        assert!(b.update(":1.5", "desktop:chat", uri, &props(&[("progress", Value::F64(1.7)), ("progress-visible", Value::Bool(true)), ("urgent", Value::Bool(true))])));
        let shown = &b.list()[0];
        assert_eq!((shown.app.as_str(), shown.count, shown.progress, shown.urgent), ("chat", Some(3), Some(1.0), true));
        assert_eq!(shown.from, "desktop:chat");
        // The same again changes nothing; a wrong type keeps what was there.
        assert!(!b.update(":1.5", "desktop:chat", uri, &props(&[("count", Value::Str("x".into()))])));

        assert!(!b.forget(":1.9"));
        assert!(b.forget(":1.5"));
        assert!(b.list().is_empty());
    }

    #[test]
    fn the_list_is_bounded() {
        let b = Badges::new();
        let urgent = props(&[("urgent", Value::Bool(true))]);
        for i in 0..MAX_ENTRIES + 5 {
            b.update(":1.1", "dbus:x", &format!("app{i}"), &urgent);
        }
        assert_eq!(b.list().len(), MAX_ENTRIES);
    }

    #[test]
    fn a_signal_on_the_bus_becomes_a_badge() {
        async_io::block_on(async {
            let (listener, app) = crate::p2p::pair(Box::new(Ok)).await.unwrap();
            let badges = Badges::new();
            let (tx, rx) = std::sync::mpsc::channel();
            let b = badges.clone();
            let listening = async move {
                let _ = listen(&listener, &b, move || {
                    let _ = tx.send(());
                })
                .await;
            };
            let sending = async {
                // Until the listener's stream is up, a signal can be missed.
                for _ in 0..50 {
                    let p = props(&[("count", Value::I64(7)), ("count-visible", Value::Bool(true))]);
                    app.emit_signal(None::<&str>, "/x", IFACE, UPDATE, &("application://mail.desktop", p))
                        .await
                        .unwrap();
                    if rx.try_recv().is_ok() {
                        return;
                    }
                    async_io::Timer::after(std::time::Duration::from_millis(20)).await;
                }
                panic!("no badge");
            };
            futures_lite::future::or(sending, async {
                listening.await;
                panic!("the listener stopped");
            })
            .await;
            let shown = badges.list();
            assert_eq!(shown[0].app, "mail");
            assert_eq!(shown[0].count, Some(7));
            assert_eq!(shown[0].from, "dbus:peer");
        });
    }
}

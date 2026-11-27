//! The real client and server code against interfaces of the test's own, over
//! a peer-to-peer connection: no bus daemon, so this runs anywhere.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_lite::{FutureExt, StreamExt};
use tessela_dbus::notifications::{self, Notification, Store};
use tessela_dbus::p2p::{self, FakeBus};
use tessela_dbus::watcher::{self, Items};
use tessela_dbus::{item, mpris, names, network, upower, value};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, interface};

fn run<T>(f: impl Future<Output = T>) -> T {
    async_io::block_on(f.or(async {
        async_io::Timer::after(Duration::from_secs(10)).await;
        panic!("timed out");
    }))
}

/// The serving side of a pair serves `iface` at `path`.
fn serve(path: &'static str, iface: impl zbus::object_server::Interface) -> p2p::Serve {
    Box::new(move |b| b.serve_at(path, iface))
}

fn owned(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).unwrap()
}

async fn signals(conn: &Connection, iface: &'static str, member: &'static str) -> MessageStream {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(iface)
        .unwrap()
        .member(member)
        .unwrap()
        .build();
    MessageStream::for_match_rule(rule, conn, None)
        .await
        .unwrap()
}

// ---- names ------------------------------------------------------------------

#[test]
fn a_taken_name_stays_taken_and_says_who_has_it() {
    run(async {
        let fake = FakeBus::default();
        {
            let mut s = fake.state();
            s.request_reply = p2p::reply(RequestNameReply::Exists);
            s.owners.insert(notifications::NAME.into(), ":1.7".into());
            s.pids.insert(":1.7".into(), 4242);
        }
        let (_bus, ours) = p2p::pair(serve("/org/freedesktop/DBus", fake.clone()))
            .await
            .unwrap();

        let claim = names::claim(&ours, notifications::NAME).await.unwrap();
        let names::Claim::Taken(Some(owner)) = claim else {
            panic!("{claim:?}")
        };
        assert_eq!(owner.unique, ":1.7");
        assert_eq!(owner.pid, Some(4242));

        let requested = fake.state().requested.clone();
        assert_eq!(requested.len(), 1);
        let (name, raw) = &requested[0];
        assert_eq!(name, notifications::NAME);
        let flags = p2p::flags(*raw);
        assert!(
            !flags.contains(RequestNameFlags::ReplaceExisting),
            "never replaces an owner"
        );
        assert!(
            flags.contains(RequestNameFlags::DoNotQueue),
            "never waits in line"
        );
        assert!(
            flags.contains(RequestNameFlags::AllowReplacement),
            "lets the user's daemon take it back"
        );
    });
}

#[test]
fn a_free_name_is_ours() {
    run(async {
        let fake = FakeBus::default();
        fake.state().request_reply = p2p::reply(RequestNameReply::PrimaryOwner);
        let (_bus, ours) = p2p::pair(serve("/org/freedesktop/DBus", fake))
            .await
            .unwrap();
        assert_eq!(
            names::claim(&ours, watcher::NAME).await.unwrap(),
            names::Claim::Owned
        );
    });
}

#[test]
fn losing_a_name_ends_the_watch() {
    run(async {
        let (bus, ours) = p2p::pair(p2p::nothing()).await.unwrap();
        let lost = async {
            names::lost(&ours, notifications::NAME)
                .await
                .map(|_| "lost")
        };
        let send = async {
            // Another name first: it is not ours to stop over.
            async_io::Timer::after(Duration::from_millis(200)).await;
            for name in ["org.example.Other", notifications::NAME] {
                bus.emit_signal(
                    None::<&str>,
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "NameLost",
                    &(name,),
                )
                .await
                .unwrap();
            }
            async_io::Timer::after(Duration::from_secs(5)).await;
            Ok("not lost")
        };
        assert_eq!(lost.or(send).await.unwrap(), "lost");
    });
}

// ---- mpris ------------------------------------------------------------------

struct Root;

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> String {
        "Fake Player".into()
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "fake-player".into()
    }
}

#[derive(Clone, Default)]
struct PlayerIface(Arc<Mutex<Vec<&'static str>>>);

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl PlayerIface {
    fn play_pause(&self) {
        self.0.lock().unwrap().push("PlayPause");
    }
    fn next(&self) {
        self.0.lock().unwrap().push("Next");
    }
    #[zbus(property)]
    fn playback_status(&self) -> String {
        "Playing".into()
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        HashMap::from([
            ("xesam:title".into(), owned(Value::from("Song"))),
            (
                "xesam:artist".into(),
                owned(Value::from(vec!["Ana", "Bia"])),
            ),
            ("xesam:album".into(), owned(Value::from("Album"))),
            (
                "mpris:artUrl".into(),
                owned(Value::from("file:///tmp/cover.png")),
            ),
            ("mpris:length".into(), owned(Value::from(180_000_000i64))),
        ])
    }
}

#[test]
fn players_are_found_on_the_bus_and_read() {
    run(async {
        let fake = FakeBus::default();
        fake.state().names = vec![
            "org.freedesktop.Notifications".into(),
            "org.mpris.MediaPlayer2.fake".into(),
        ];
        let calls = PlayerIface::default();
        let served = calls.clone();
        let (_peer, ours) = p2p::pair(Box::new(move |b| {
            b.serve_at("/org/freedesktop/DBus", fake)?
                .serve_at(mpris::PATH, Root)?
                .serve_at(mpris::PATH, served)
        }))
        .await
        .unwrap();

        let players = mpris::players(&ours).await.unwrap();
        assert_eq!(
            players,
            vec![mpris::Player {
                bus: "org.mpris.MediaPlayer2.fake".into(),
                identity: "Fake Player".into(),
                icon: "fake-player".into(),
                status: "playing".into(),
                title: "Song".into(),
                artist: "Ana, Bia".into(),
                album: "Album".into(),
                art_url: "file:///tmp/cover.png".into(),
                length: Some(180_000_000),
                can_play: true,
                can_pause: true,
                can_go_next: true,
                can_go_previous: false,
            }]
        );

        mpris::control(
            &ours,
            "org.mpris.MediaPlayer2.fake",
            mpris::Action::PlayPause,
        )
        .await
        .unwrap();
        mpris::control(&ours, "org.mpris.MediaPlayer2.fake", mpris::Action::Next)
            .await
            .unwrap();
        assert_eq!(*calls.0.lock().unwrap(), vec!["PlayPause", "Next"]);
        assert!(
            mpris::control(&ours, "org.freedesktop.Notifications", mpris::Action::Play)
                .await
                .is_err(),
            "a name that is not a player is never called"
        );
    });
}

// ---- upower -----------------------------------------------------------------

struct Device;

#[interface(name = "org.freedesktop.UPower.Device")]
impl Device {
    #[zbus(property)]
    fn percentage(&self) -> f64 {
        84.0
    }
    #[zbus(property)]
    fn state(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn time_to_empty(&self) -> i64 {
        16_440
    }
    #[zbus(property)]
    fn time_to_full(&self) -> i64 {
        0
    }
    #[zbus(property)]
    fn is_present(&self) -> bool {
        true
    }
    #[zbus(property, name = "Type")]
    fn kind(&self) -> u32 {
        2
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        "battery-good-symbolic".into()
    }
}

#[test]
fn the_battery_comes_from_the_display_device() {
    run(async {
        let (_peer, ours) = p2p::pair(serve(upower::DISPLAY_DEVICE, Device))
            .await
            .unwrap();
        assert_eq!(
            upower::battery(&ours).await.unwrap(),
            upower::Battery {
                present: true,
                percent: 84.0,
                state: "discharging".into(),
                seconds_left: Some(16_440),
                icon: "battery-good-symbolic".into(),
            }
        );
    });
}

#[test]
fn battery_icons_follow_level_and_state() {
    assert_eq!(upower::icon(95.0, "discharging"), "battery-full-symbolic");
    assert_eq!(
        upower::icon(40.0, "charging"),
        "battery-medium-charging-symbolic"
    );
    assert_eq!(upower::icon(5.0, "discharging"), "battery-caution-symbolic");
    assert_eq!(upower::icon(100.0, "full"), "battery-full-charged-symbolic");
}

// ---- network ----------------------------------------------------------------

struct Nm;

#[interface(name = "org.freedesktop.NetworkManager")]
impl Nm {
    #[zbus(property)]
    fn state(&self) -> u32 {
        70
    }
    #[zbus(property)]
    fn connectivity(&self) -> u32 {
        4
    }
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn primary_connection(&self) -> zbus::zvariant::OwnedObjectPath {
        "/org/freedesktop/NetworkManager/ActiveConnection/1"
            .try_into()
            .unwrap()
    }
}

struct Active;

#[interface(name = "org.freedesktop.NetworkManager.Connection.Active")]
impl Active {
    #[zbus(property)]
    fn id(&self) -> String {
        "Casa (perfil)".into()
    }
    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        "802-11-wireless".into()
    }
    #[zbus(property)]
    fn specific_object(&self) -> zbus::zvariant::OwnedObjectPath {
        "/org/freedesktop/NetworkManager/AccessPoint/7"
            .try_into()
            .unwrap()
    }
}

struct Ap;

#[interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl Ap {
    #[zbus(property)]
    fn ssid(&self) -> Vec<u8> {
        b"Casa".to_vec()
    }
    #[zbus(property)]
    fn strength(&self) -> u8 {
        62
    }
}

#[test]
fn the_network_is_the_primary_connection_and_its_access_point() {
    run(async {
        let (_peer, ours) = p2p::pair(Box::new(|b| {
            b.serve_at(network::PATH, Nm)?
                .serve_at("/org/freedesktop/NetworkManager/ActiveConnection/1", Active)?
                .serve_at("/org/freedesktop/NetworkManager/AccessPoint/7", Ap)
        }))
        .await
        .unwrap();
        assert_eq!(
            network::network(&ours).await.unwrap(),
            network::Network {
                state: "connected".into(),
                connectivity: "full".into(),
                kind: "wifi".into(),
                name: "Casa".into(),
                strength: Some(62),
                wifi_enabled: Some(true),
                icon: "network-wireless-signal-good-symbolic".into(),
            }
        );
    });
}

// ---- notifications ----------------------------------------------------------

type Asked = Arc<Mutex<Vec<(u32, String)>>>;

async fn notifications_server() -> (Connection, Connection, Store, Asked) {
    let store = Store::new();
    let asked: Asked = Default::default();
    let a = asked.clone();
    let iface = notifications::Server::new(
        store.clone(),
        Arc::new(move |id, from| a.lock().unwrap().push((id, from))),
    );
    let (server, client) = p2p::pair(serve(notifications::PATH, iface)).await.unwrap();
    (server, client, store, asked)
}

async fn notify(client: &Connection, summary: &str, replaces: u32) -> u32 {
    let hints: HashMap<&str, Value<'_>> = HashMap::from([("urgency", Value::from(2u8))]);
    let reply = client
        .call_method(
            Some(notifications::NAME),
            notifications::PATH,
            Some(notifications::NAME),
            "Notify",
            &(
                "notify-send",
                replaces,
                "dialog-information",
                summary,
                "body",
                vec!["default", "Abrir"],
                hints,
                -1i32,
            ),
        )
        .await
        .unwrap();
    reply.body().deserialize().unwrap()
}

#[test]
fn a_dbus_notification_waits_hidden_until_someone_says_yes() {
    run(async {
        let (_server, client, store, asked) = notifications_server().await;
        let id = notify(&client, "Oi", 0).await;
        assert_eq!(id, 1);
        assert_eq!(*asked.lock().unwrap(), vec![(1, "dbus:peer".to_string())]);
        assert!(store.list().is_empty(), "hidden until the broker answers");

        store.show(id);
        let list = store.list();
        assert_eq!(list.len(), 1);
        let n = &list[0];
        assert_eq!(
            (n.summary.as_str(), n.app_name.as_str(), n.from.as_str()),
            ("Oi", "notify-send", "dbus:peer")
        );
        assert_eq!(n.urgency, 2);
        assert_eq!(n.actions[0].key, "default");
        assert!(n.dbus);

        // Replacing keeps the id and the yes.
        assert_eq!(notify(&client, "Oi de novo", id).await, id);
        assert_eq!(store.list()[0].summary, "Oi de novo");
    });
}

#[test]
fn closing_and_invoking_are_signals_to_the_poster() {
    run(async {
        let (server, client, store, _) = notifications_server().await;
        let mut closed = signals(&client, notifications::NAME, "NotificationClosed").await;
        let mut invoked = signals(&client, notifications::NAME, "ActionInvoked").await;

        let first = notify(&client, "Um", 0).await;
        client
            .call_method(
                Some(notifications::NAME),
                notifications::PATH,
                Some(notifications::NAME),
                "CloseNotification",
                &(first,),
            )
            .await
            .unwrap();
        let m = closed.next().await.unwrap().unwrap();
        assert_eq!(m.body().deserialize::<(u32, u32)>().unwrap(), (first, 3));
        assert!(store.get(first).is_none());

        let second = notify(&client, "Dois", 0).await;
        store.show(second);
        assert!(
            !notifications::invoke(Some(&server), &store, second, "nope").await,
            "only its own actions"
        );
        assert!(notifications::invoke(Some(&server), &store, second, "default").await);
        let m = invoked.next().await.unwrap().unwrap();
        assert_eq!(
            m.body().deserialize::<(u32, String)>().unwrap(),
            (second, "default".into())
        );
        let m = closed.next().await.unwrap().unwrap();
        assert_eq!(m.body().deserialize::<(u32, u32)>().unwrap(), (second, 2));
    });
}

#[test]
fn the_server_says_who_it_is() {
    run(async {
        let (_server, client, _, _) = notifications_server().await;
        let reply = client
            .call_method(
                Some(notifications::NAME),
                notifications::PATH,
                Some(notifications::NAME),
                "GetServerInformation",
                &(),
            )
            .await
            .unwrap();
        let (name, vendor, _, spec): (String, String, String, String) =
            reply.body().deserialize().unwrap();
        assert_eq!(
            (name.as_str(), vendor.as_str(), spec.as_str()),
            ("Tessela", "tessela", "1.2")
        );
        let reply = client
            .call_method(
                Some(notifications::NAME),
                notifications::PATH,
                Some(notifications::NAME),
                "GetCapabilities",
                &(),
            )
            .await
            .unwrap();
        let caps: Vec<String> = reply.body().deserialize().unwrap();
        assert!(caps.iter().any(|c| c == "actions") && caps.iter().any(|c| c == "persistence"));
    });
}

#[test]
fn a_poster_replaces_only_its_own() {
    let store = Store::new();
    let (mine, _) = store.post(Notification::new("app-a", "A"), 0);
    let (other, _) = store.post(Notification::new("app-b", "B"), mine);
    assert_ne!(other, mine, "app-b cannot overwrite app-a's notification");
    assert_eq!(store.list().len(), 2);
}

#[test]
fn the_store_keeps_a_bounded_list() {
    let store = Store::new();
    let mut dropped = Vec::new();
    for i in 0..notifications::MAX_KEPT + 3 {
        if let (_, Some(old)) = store.post(Notification::new("app", format!("{i}")), 0) {
            dropped.push(old.summary);
        }
    }
    assert_eq!(store.list().len(), notifications::MAX_KEPT);
    assert_eq!(dropped, vec!["0", "1", "2"]);
    assert_eq!(
        store.list()[0].summary,
        format!("{}", notifications::MAX_KEPT + 2),
        "newest first"
    );
}

// ---- tray -------------------------------------------------------------------

#[derive(Clone, Default)]
struct FakeItem(Arc<AtomicU32>);

#[interface(name = "org.kde.StatusNotifierItem")]
impl FakeItem {
    fn activate(&self, _x: i32, _y: i32) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    #[zbus(property)]
    fn id(&self) -> String {
        "nm-applet".into()
    }
    #[zbus(property)]
    fn title(&self) -> String {
        "Rede".into()
    }
    #[zbus(property)]
    fn status(&self) -> String {
        "Active".into()
    }
    #[zbus(property)]
    fn icon_name(&self) -> String {
        "network-wireless-symbolic".into()
    }
    #[zbus(property)]
    fn category(&self) -> String {
        "Hardware".into()
    }
    #[zbus(property)]
    #[allow(clippy::type_complexity)] // the shape the spec gives it
    fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        (
            String::new(),
            vec![],
            "Conectado a Casa".into(),
            String::new(),
        )
    }
}

#[test]
fn items_register_with_the_watcher_and_leave_with_their_owner() {
    run(async {
        let items = Items::new();
        let (server, client) =
            p2p::pair(serve(watcher::PATH, watcher::Watcher::new(items.clone())))
                .await
                .unwrap();
        let mut registered = signals(&client, watcher::NAME, "StatusNotifierItemRegistered").await;
        let mut unregistered =
            signals(&client, watcher::NAME, "StatusNotifierItemUnregistered").await;

        let register = |service: &'static str| {
            let client = client.clone();
            async move {
                client
                    .call_method(
                        Some(watcher::NAME),
                        watcher::PATH,
                        Some(watcher::NAME),
                        "RegisterStatusNotifierItem",
                        &(service,),
                    )
                    .await
            }
        };
        register("org.kde.StatusNotifierItem-12-1").await.unwrap();
        register("org.kde.StatusNotifierItem-12-1").await.unwrap(); // twice is once
        assert!(
            register("/org/ayatana/NotificationItem/x").await.is_err(),
            "a bare path needs a sender to belong to"
        );

        let m = registered.next().await.unwrap().unwrap();
        assert_eq!(
            m.body().deserialize::<String>().unwrap(),
            "org.kde.StatusNotifierItem-12-1/StatusNotifierItem"
        );
        let props = value::all(&client, watcher::NAME, watcher::PATH, watcher::NAME)
            .await
            .unwrap();
        assert_eq!(
            value::strings(&props["RegisteredStatusNotifierItems"]),
            vec!["org.kde.StatusNotifierItem-12-1/StatusNotifierItem"]
        );
        assert_eq!(items.list()[0].from, "dbus:peer");

        watcher::forget(&server, &items, "org.kde.StatusNotifierItem-12-1").await;
        let m = unregistered.next().await.unwrap().unwrap();
        assert_eq!(
            m.body().deserialize::<String>().unwrap(),
            "org.kde.StatusNotifierItem-12-1/StatusNotifierItem"
        );
        assert!(items.list().is_empty());
    });
}

#[test]
fn an_item_is_read_and_activated() {
    run(async {
        let fake = FakeItem::default();
        let (_peer, ours) = p2p::pair(serve("/StatusNotifierItem", fake.clone()))
            .await
            .unwrap();
        let read = item::read(
            &ours,
            "org.kde.StatusNotifierItem-12-1",
            "/StatusNotifierItem",
        )
        .await
        .unwrap();
        assert_eq!(
            read,
            item::Item {
                key: "org.kde.StatusNotifierItem-12-1/StatusNotifierItem".into(),
                id: "nm-applet".into(),
                title: "Rede".into(),
                status: "Active".into(),
                icon: "network-wireless-symbolic".into(),
                tooltip: "Conectado a Casa".into(),
                category: "Hardware".into(),
                from: String::new(),
            }
        );
        item::activate(
            &ours,
            "org.kde.StatusNotifierItem-12-1",
            "/StatusNotifierItem",
        )
        .await
        .unwrap();
        assert_eq!(fake.0.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn watcher_entries_split_into_service_and_path() {
    assert_eq!(
        watcher::split_entry(":1.45/org/ayatana/NotificationItem/x"),
        (":1.45".into(), "/org/ayatana/NotificationItem/x".into())
    );
    assert_eq!(
        watcher::split_entry("org.kde.StatusNotifierItem-12-1"),
        (
            "org.kde.StatusNotifierItem-12-1".into(),
            "/StatusNotifierItem".into()
        )
    );
}

#[test]
fn serialized_shapes_are_camel_case() {
    let b = upower::Battery {
        present: true,
        percent: 50.0,
        state: "charging".into(),
        seconds_left: Some(60),
        icon: String::new(),
    };
    let j = serde_json::to_value(b).unwrap();
    assert_eq!(j["secondsLeft"], 60);
    let n = network::Network {
        wifi_enabled: Some(false),
        ..Default::default()
    };
    assert_eq!(serde_json::to_value(n).unwrap()["wifiEnabled"], false);
}

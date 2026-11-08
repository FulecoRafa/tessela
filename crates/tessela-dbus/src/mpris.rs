//! Media players, through MPRIS (`org.mpris.MediaPlayer2.*`).
//!
//! Every player owns a name under [`PREFIX`] and serves `/org/mpris/MediaPlayer2`.
//! Reading is two `GetAll`s per player; controlling is a method call on the
//! player's name.

use futures_lite::StreamExt;
use serde::Serialize;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::zvariant::{OwnedValue, Value};

use crate::value::{self, Props, PropsExt};

pub const PREFIX: &str = "org.mpris.MediaPlayer2.";
pub const PATH: &str = "/org/mpris/MediaPlayer2";
pub const ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
pub const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";

/// One player, as `provider:media` publishes it.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    /// Its bus name: what `play`, `pause`... take to pick a player.
    pub bus: String,
    /// What the player calls itself ("Spotify", "Firefox").
    pub identity: String,
    /// `playing`, `paused` or `stopped`.
    pub status: String,
    pub title: String,
    /// Artists, joined with ", ".
    pub artist: String,
    pub album: String,
    /// `mpris:artUrl`: a file or an http URL, not an icon name.
    pub art_url: String,
    /// Length in microseconds, when the player says.
    pub length: Option<i64>,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    /// The icon theme name of the player's desktop entry, if it has one.
    pub icon: String,
}

/// What a control method does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
}

impl Action {
    pub fn method(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::PlayPause => "PlayPause",
            Self::Next => "Next",
            Self::Previous => "Previous",
        }
    }
}

/// The bus names of every player on the bus.
pub async fn names(conn: &Connection) -> zbus::Result<Vec<String>> {
    let dbus = DBusProxy::new(conn).await?;
    let mut names: Vec<String> = (dbus.list_names().await?.into_iter())
        .map(|n| n.to_string())
        .filter(|n| n.starts_with(PREFIX))
        .collect();
    names.sort();
    Ok(names)
}

fn status(raw: &str) -> String {
    match raw {
        "Playing" => "playing",
        "Paused" => "paused",
        _ => "stopped",
    }
    .into()
}

/// The `Metadata` map, read into a [`Player`].
pub fn apply_metadata(p: &mut Player, metadata: Option<&OwnedValue>) {
    let Some(Value::Dict(dict)) = metadata.map(|m| value::inner(m)) else {
        return;
    };
    let entries: Vec<(String, &Value<'_>)> = (dict.iter())
        .filter_map(|(k, v)| value::string(k).map(|k| (k, v)))
        .collect();
    let get = |key: &str| entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v);
    p.title = get("xesam:title")
        .and_then(value::string)
        .unwrap_or_default();
    p.artist = get("xesam:artist")
        .map(|v| value::strings(v).join(", "))
        .unwrap_or_default();
    p.album = get("xesam:album")
        .and_then(value::string)
        .unwrap_or_default();
    p.art_url = get("mpris:artUrl")
        .and_then(value::string)
        .unwrap_or_default();
    p.length = get("mpris:length").and_then(value::int);
}

/// Two property maps, read into a [`Player`].
pub fn player(bus: &str, root: &Props, props: &Props) -> Player {
    let mut p = Player {
        bus: bus.into(),
        identity: root.str("Identity"),
        icon: root.str("DesktopEntry"),
        status: status(&props.str("PlaybackStatus")),
        can_play: props.bool("CanPlay"),
        can_pause: props.bool("CanPause"),
        can_go_next: props.bool("CanGoNext"),
        can_go_previous: props.bool("CanGoPrevious"),
        ..Default::default()
    };
    if p.identity.is_empty() {
        p.identity = bus.strip_prefix(PREFIX).unwrap_or(bus).to_string();
    }
    apply_metadata(&mut p, props.get("Metadata"));
    p
}

/// One player, read now.
pub async fn read(conn: &Connection, bus: &str) -> zbus::Result<Player> {
    let root = value::all(conn, bus, PATH, ROOT_IFACE)
        .await
        .unwrap_or_default();
    let props = value::all(conn, bus, PATH, PLAYER_IFACE).await?;
    Ok(player(bus, &root, &props))
}

/// Every player that answers, the playing ones first.
pub async fn players(conn: &Connection) -> zbus::Result<Vec<Player>> {
    let mut out = Vec::new();
    for bus in names(conn).await? {
        match read(conn, &bus).await {
            Ok(p) => out.push(p),
            Err(e) => log::debug!("{bus}: {e}"),
        }
    }
    out.sort_by_key(|p| p.status != "playing");
    Ok(out)
}

/// `bus` plays, pauses, skips... `bus` must be one of [`names`]: the call
/// goes to nothing else.
pub async fn control(conn: &Connection, bus: &str, action: Action) -> zbus::Result<()> {
    if !bus.starts_with(PREFIX) {
        return Err(zbus::Error::Failure(format!("{bus} is not a media player")));
    }
    conn.call_method(Some(bus), PATH, Some(PLAYER_IFACE), action.method(), &())
        .await?;
    Ok(())
}

/// One item whenever a player appears, goes away or changes a property: the
/// cue to read [`players`] again.
pub async fn changes(
    conn: &Connection,
) -> zbus::Result<impl futures_lite::Stream<Item = ()> + use<>> {
    let dbus = DBusProxy::new(conn).await?;
    let owners = dbus
        .receive_name_owner_changed()
        .await?
        .filter(|s| s.args().is_ok_and(|a| a.name().starts_with(PREFIX)))
        .map(|_| ());
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus.Properties")?
        .member("PropertiesChanged")?
        .path(PATH)?
        .build();
    let props = zbus::MessageStream::for_match_rule(rule, conn, None)
        .await?
        .map(|_| ());
    Ok(owners.or(props))
}

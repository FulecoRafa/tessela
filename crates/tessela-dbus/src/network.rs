//! The connection, through NetworkManager: its state, the primary active
//! connection, and for Wi-Fi the access point's name and strength.

use serde::Serialize;
use zbus::Connection;

use crate::value::{self, PropsExt};

pub const SERVICE: &str = "org.freedesktop.NetworkManager";
pub const PATH: &str = "/org/freedesktop/NetworkManager";
pub const IFACE: &str = "org.freedesktop.NetworkManager";
pub const ACTIVE_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
pub const AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";

/// What `provider:network` publishes, whatever the backend.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    /// `connected`, `connecting`, `disconnected`, `asleep` or `unknown`.
    pub state: String,
    /// `full`, `limited`, `portal`, `none` or `unknown`.
    pub connectivity: String,
    /// `wifi`, `ethernet`, `vpn`, another word for other kinds, or empty when
    /// nothing is connected.
    pub kind: String,
    /// The connection's name, or the Wi-Fi network's.
    pub name: String,
    /// Wi-Fi signal, 0 to 100.
    pub strength: Option<u8>,
    pub wifi_enabled: Option<bool>,
    /// An icon theme name for the current state.
    pub icon: String,
}

/// NetworkManager's `NMState`.
pub fn state(raw: i64) -> &'static str {
    match raw {
        70 => "connected",
        60 | 50 => "connected", // site/local: connected, without full reach
        40 => "connecting",
        30 | 20 => "disconnected",
        10 => "asleep",
        _ => "unknown",
    }
}

/// NetworkManager's `NMConnectivityState`.
pub fn connectivity(raw: i64) -> &'static str {
    match raw {
        4 => "full",
        3 => "limited",
        2 => "portal",
        1 => "none",
        _ => "unknown",
    }
}

/// A connection type, in the words the topic uses.
pub fn kind(nm_type: &str) -> String {
    match nm_type {
        "802-11-wireless" => "wifi".into(),
        "802-3-ethernet" => "ethernet".into(),
        "vpn" | "wireguard" => "vpn".into(),
        "" => String::new(),
        other => other.into(),
    }
}

/// An icon name for what is connected, for backends that have none.
pub fn icon(kind: &str, state: &str, strength: Option<u8>) -> String {
    if state != "connected" {
        return "network-offline-symbolic".into();
    }
    match kind {
        "wifi" => match strength.unwrap_or(100) {
            s if s >= 75 => "network-wireless-signal-excellent-symbolic",
            s if s >= 50 => "network-wireless-signal-good-symbolic",
            s if s >= 25 => "network-wireless-signal-ok-symbolic",
            _ => "network-wireless-signal-weak-symbolic",
        }
        .into(),
        "vpn" => "network-vpn-symbolic".into(),
        _ => "network-wired-symbolic".into(),
    }
}

pub async fn network(conn: &Connection) -> zbus::Result<Network> {
    let nm = value::all(conn, SERVICE, PATH, IFACE).await?;
    let mut n = Network {
        state: state(nm.int("State").unwrap_or(0)).into(),
        connectivity: connectivity(nm.int("Connectivity").unwrap_or(0)).into(),
        wifi_enabled: nm.get("WirelessEnabled").and_then(|v| value::boolean(v)),
        ..Default::default()
    };
    let primary = nm.str("PrimaryConnection");
    if !primary.is_empty()
        && primary != "/"
        && let Ok(active) = value::all(conn, SERVICE, &primary, ACTIVE_IFACE).await
    {
        n.kind = kind(&active.str("Type"));
        n.name = active.str("Id");
        let ap = active.str("SpecificObject");
        if n.kind == "wifi"
            && !ap.is_empty()
            && ap != "/"
            && let Ok(ap) = value::all(conn, SERVICE, &ap, AP_IFACE).await
        {
            let ssid = ap.get("Ssid").map(|v| value::bytes(v)).unwrap_or_default();
            if !ssid.is_empty() {
                n.name = String::from_utf8_lossy(&ssid).into_owned();
            }
            n.strength = ap.int("Strength").and_then(|s| u8::try_from(s).ok());
        }
    }
    n.icon = icon(&n.kind, &n.state, n.strength);
    Ok(n)
}

//! The battery, through UPower's display device: the one device UPower sums
//! every battery into, which is what a bar shows.

use serde::Serialize;
use zbus::Connection;

use crate::value::{self, Props, PropsExt};

pub const SERVICE: &str = "org.freedesktop.UPower";
pub const DISPLAY_DEVICE: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
pub const DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";

/// What `provider:power` publishes, whatever the backend.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Battery {
    /// False on a desktop without a battery: nothing else here means anything.
    pub present: bool,
    /// 0 to 100.
    pub percent: f64,
    /// `charging`, `discharging`, `full`, `empty`, `pending-charge`,
    /// `pending-discharge` or `unknown`.
    pub state: String,
    /// Seconds until empty while discharging, until full while charging.
    pub seconds_left: Option<i64>,
    /// An icon theme name for the current state (`battery-good-symbolic`).
    pub icon: String,
}

/// UPower's `State`.
pub fn state(raw: i64) -> &'static str {
    match raw {
        1 => "charging",
        2 => "discharging",
        3 => "empty",
        4 => "full",
        5 => "pending-charge",
        6 => "pending-discharge",
        _ => "unknown",
    }
}

/// An icon name for a level and a state, for backends that have none.
pub fn icon(percent: f64, state: &str) -> String {
    let level = match percent {
        p if p >= 90.0 => "full",
        p if p >= 60.0 => "good",
        p if p >= 30.0 => "medium",
        p if p >= 10.0 => "low",
        _ => "caution",
    };
    match state {
        "charging" | "pending-charge" => format!("battery-{level}-charging-symbolic"),
        "full" => "battery-full-charged-symbolic".into(),
        _ => format!("battery-{level}-symbolic"),
    }
}

/// The display device's properties, read into a [`Battery`].
pub fn battery_of(props: &Props) -> Battery {
    let state = state(props.int("State").unwrap_or(0)).to_string();
    let percent = props.float("Percentage").unwrap_or(0.0);
    let left = match state.as_str() {
        "charging" => props.int("TimeToFull"),
        "discharging" => props.int("TimeToEmpty"),
        _ => None,
    }
    .filter(|s| *s > 0);
    let icon = match props.str("IconName") {
        i if i.is_empty() => icon(percent, &state),
        i => i,
    };
    Battery {
        // The display device is "present" only with a battery behind it
        // (Type 2); on a desktop it is a line-power stand-in.
        present: props.bool("IsPresent") && props.int("Type") == Some(2),
        percent,
        state,
        seconds_left: left,
        icon,
    }
}

pub async fn battery(conn: &Connection) -> zbus::Result<Battery> {
    let props = value::all(conn, SERVICE, DISPLAY_DEVICE, DEVICE_IFACE).await?;
    Ok(battery_of(&props))
}

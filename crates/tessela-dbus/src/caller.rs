//! Who called, as far as the bus can say.
//!
//! On the session bus anyone can connect and call itself anything: the
//! `app_name` of a notification is text, not identity. The pid the bus reports
//! for the sender's connection, and that process's executable, are the best
//! there is, and they are still weak (ADR 0029). A D-Bus caller becomes the
//! app `dbus:<executable>`, which the broker treats as any app it does not
//! know: confined, asked about.

use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;

/// The pid behind a unique name.
pub async fn pid(conn: &Connection, unique: &str) -> Option<u32> {
    let dbus = DBusProxy::new(conn).await.ok()?;
    dbus.get_connection_unix_process_id(BusName::try_from(unique).ok()?)
        .await
        .ok()
}

/// A process's executable.
pub fn exe(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// The app name a D-Bus caller gets: `dbus:<executable>`, or `dbus:<unique
/// name>` when there is no executable to name (and `dbus:peer` on a
/// peer-to-peer connection, which has no names at all).
pub async fn identify(conn: &Connection, sender: Option<&str>) -> String {
    let Some(sender) = sender else {
        return "dbus:peer".into();
    };
    match pid(conn, sender).await.and_then(exe) {
        Some(exe) => format!("dbus:{exe}"),
        None => format!("dbus:{sender}"),
    }
}

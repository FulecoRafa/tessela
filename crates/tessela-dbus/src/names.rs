//! Claiming a well-known name without taking it from anyone.
//!
//! A user who runs mako, dunst or waybar already has an owner for
//! `org.freedesktop.Notifications` or `org.kde.StatusNotifierWatcher`.
//! tessela asks for a name with `DoNotQueue | AllowReplacement` and never
//! with `ReplaceExisting`: if the name is taken it stays out and says who has
//! it; if someone takes it later (it allows that), it stops serving.

use enumflags2::BitFlags;
use futures_lite::StreamExt;
use serde::Serialize;
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::{BusName, WellKnownName};
use zbus::{Connection, MatchRule, MessageStream};

/// The only flags tessela asks for a name with.
pub fn flags() -> BitFlags<RequestNameFlags> {
    RequestNameFlags::DoNotQueue | RequestNameFlags::AllowReplacement
}

/// Whoever owns a name: what the warning and the `status` topic show.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Owner {
    /// The connection's unique name (`:1.42`).
    pub unique: String,
    pub pid: Option<u32>,
    /// Its executable, where the system says (`/proc/<pid>/exe` on Linux).
    pub exe: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// The name is ours now.
    Owned,
    /// Someone else has it, and keeps it.
    Taken(Option<Owner>),
}

/// Ask for `name`. Never queues and never replaces.
pub async fn claim(conn: &Connection, name: &str) -> zbus::Result<Claim> {
    let wk = WellKnownName::try_from(name)?;
    let dbus = DBusProxy::new(conn).await?;
    match dbus.request_name(wk, flags()).await? {
        RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner => Ok(Claim::Owned),
        RequestNameReply::Exists | RequestNameReply::InQueue => {
            // InQueue cannot happen with DoNotQueue; reading it as taken is safe.
            let owner = owner(conn, name).await;
            if let Some(o) = &owner {
                log::warn!(
                    "{name} belongs to {} (pid {}, {}): tessela stays out",
                    o.unique,
                    o.pid.map_or("?".into(), |p| p.to_string()),
                    o.exe.as_deref().unwrap_or("?")
                );
            } else {
                log::warn!("{name} has another owner: tessela stays out");
            }
            Ok(Claim::Taken(owner))
        }
    }
}

/// Who owns `name` now, if anyone.
pub async fn owner(conn: &Connection, name: &str) -> Option<Owner> {
    let dbus = DBusProxy::new(conn).await.ok()?;
    let unique = dbus
        .get_name_owner(BusName::try_from(name).ok()?)
        .await
        .ok()?;
    let pid = crate::caller::pid(conn, unique.as_str()).await;
    Some(Owner {
        unique: unique.to_string(),
        pid,
        exe: pid.and_then(crate::caller::exe),
    })
}

/// Resolves once `name` is no longer ours: another owner asked to replace us
/// (we allow it) or the bus said so. Watch this beside the server and stop
/// serving when it ends.
pub async fn lost(conn: &Connection, name: &str) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.DBus")?
        .member("NameLost")?;
    // On a bus only the bus itself may say a name is lost; a peer-to-peer
    // connection (the tests) has no bus and no sender.
    let rule = match conn.unique_name() {
        Some(_) => rule.sender("org.freedesktop.DBus")?,
        None => rule,
    };
    let mut lost = MessageStream::for_match_rule(rule.build(), conn, None).await?;
    while let Some(message) = lost.next().await {
        let Ok(message) = message else { continue };
        if message
            .body()
            .deserialize::<&str>()
            .is_ok_and(|lost| lost == name)
        {
            log::warn!("{name} was taken by another program: tessela stops serving it");
            return Ok(());
        }
    }
    Ok(())
}

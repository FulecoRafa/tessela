//! Reading and using one StatusNotifierItem: what the tray shows of it.

use serde::Serialize;
use zbus::Connection;
use zbus::zvariant::Value;

use crate::value::{self, PropsExt};

pub const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
/// Some items name the interface after freedesktop instead.
pub const ITEM_IFACE_FDO: &str = "org.freedesktop.StatusNotifierItem";

/// What `provider:tray` publishes of an item.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    /// The watcher's key: what `activate` takes.
    pub key: String,
    pub id: String,
    pub title: String,
    /// `Active`, `Passive` or `NeedsAttention`.
    pub status: String,
    /// An icon theme name; empty for an item that only sends pixels.
    pub icon: String,
    pub tooltip: String,
    pub category: String,
    /// Who registered it, weak as such (ADR 0029).
    pub from: String,
}

/// The tooltip's title: the third field of `(sa(iiay)ss)`.
fn tooltip(v: Option<&zbus::zvariant::OwnedValue>) -> String {
    match v.map(|v| value::inner(v)) {
        Some(Value::Structure(s)) => s
            .fields()
            .get(2)
            .and_then(value::string)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub async fn read(conn: &Connection, service: &str, path: &str) -> zbus::Result<Item> {
    let props = match value::all(conn, service, path, ITEM_IFACE).await {
        Ok(p) => p,
        Err(_) => value::all(conn, service, path, ITEM_IFACE_FDO).await?,
    };
    let status = props.str("Status");
    let attention = props.str("AttentionIconName");
    let icon = if status == "NeedsAttention" && !attention.is_empty() {
        attention
    } else {
        props.str("IconName")
    };
    Ok(Item {
        key: format!("{service}{path}"),
        id: props.str("Id"),
        title: props.str("Title"),
        status,
        icon,
        tooltip: tooltip(props.get("ToolTip")),
        category: props.str("Category"),
        from: String::new(),
    })
}

async fn call(conn: &Connection, service: &str, path: &str, method: &str) -> zbus::Result<()> {
    let args = (0i32, 0i32);
    match conn
        .call_method(Some(service), path, Some(ITEM_IFACE), method, &args)
        .await
    {
        Ok(_) => Ok(()),
        Err(_) => {
            conn.call_method(Some(service), path, Some(ITEM_IFACE_FDO), method, &args)
                .await?;
            Ok(())
        }
    }
}

/// A left click.
pub async fn activate(conn: &Connection, service: &str, path: &str) -> zbus::Result<()> {
    call(conn, service, path, "Activate").await
}

/// A middle click.
pub async fn secondary_activate(conn: &Connection, service: &str, path: &str) -> zbus::Result<()> {
    call(conn, service, path, "SecondaryActivate").await
}

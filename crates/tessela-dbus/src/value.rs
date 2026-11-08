//! Reading loosely typed D-Bus values: property maps, `a{sv}` hints.

use std::collections::HashMap;

use zbus::Connection;
use zbus::fdo::PropertiesProxy;
use zbus::names::InterfaceName;
use zbus::zvariant::{OwnedValue, Value};

pub type Props = HashMap<String, OwnedValue>;

/// Every property of `iface` on `dest` at `path`, in one call.
pub async fn all(conn: &Connection, dest: &str, path: &str, iface: &str) -> zbus::Result<Props> {
    let proxy = PropertiesProxy::builder(conn)
        .destination(dest.to_string())?
        .path(path.to_string())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    Ok(proxy.get_all(InterfaceName::try_from(iface)?).await?)
}

/// A value inside any number of variants.
pub fn inner<'a>(v: &'a Value<'a>) -> &'a Value<'a> {
    match v {
        Value::Value(b) => inner(b),
        v => v,
    }
}

pub fn string(v: &Value<'_>) -> Option<String> {
    match inner(v) {
        Value::Str(s) => Some(s.to_string()),
        Value::ObjectPath(p) => Some(p.to_string()),
        Value::Signature(s) => Some(s.to_string()),
        _ => None,
    }
}

pub fn boolean(v: &Value<'_>) -> Option<bool> {
    match inner(v) {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

pub fn int(v: &Value<'_>) -> Option<i64> {
    match inner(v) {
        Value::U8(i) => Some(*i as i64),
        Value::I16(i) => Some(*i as i64),
        Value::U16(i) => Some(*i as i64),
        Value::I32(i) => Some(*i as i64),
        Value::U32(i) => Some(*i as i64),
        Value::I64(i) => Some(*i),
        Value::U64(i) => i64::try_from(*i).ok(),
        _ => None,
    }
}

pub fn float(v: &Value<'_>) -> Option<f64> {
    match inner(v) {
        Value::F64(f) => Some(*f),
        other => int(other).map(|i| i as f64),
    }
}

pub fn bytes(v: &Value<'_>) -> Vec<u8> {
    match inner(v) {
        Value::Array(a) => a
            .inner()
            .iter()
            .filter_map(|b| match b {
                Value::U8(b) => Some(*b),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// An `as`, or a single string read as a list of one.
pub fn strings(v: &Value<'_>) -> Vec<String> {
    match inner(v) {
        Value::Array(a) => a.inner().iter().filter_map(string).collect(),
        other => string(other).into_iter().collect(),
    }
}

/// Lookups on a property map.
pub trait PropsExt {
    fn str(&self, key: &str) -> String;
    fn bool(&self, key: &str) -> bool;
    fn int(&self, key: &str) -> Option<i64>;
    fn float(&self, key: &str) -> Option<f64>;
}

impl PropsExt for Props {
    fn str(&self, key: &str) -> String {
        self.get(key).and_then(|v| string(v)).unwrap_or_default()
    }
    fn bool(&self, key: &str) -> bool {
        self.get(key).and_then(|v| boolean(v)).unwrap_or(false)
    }
    fn int(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| int(v))
    }
    fn float(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|v| float(v))
    }
}

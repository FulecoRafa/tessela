//! The desktop portal's file chooser: a dialog on the user's desktop for any
//! process on the session bus.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const OBJECT: &str = "/org/freedesktop/portal/desktop";

/// A folder the user chose, `None` if they cancelled; blocks while the dialog
/// is open. `Err` when no portal can show it.
pub fn choose_folder(title: &str) -> Result<Option<PathBuf>, String> {
    ask_folder(title).map_err(|e| e.to_string())
}

fn ask_folder(title: &str) -> zbus::Result<Option<PathBuf>> {
    let conn = Connection::session()?;
    let sender = conn.unique_name().ok_or_else(|| zbus::Error::Failure("no bus name".into()))?;
    let sender = sender.trim_start_matches(':').replace('.', "_");
    // The answer's address is known in advance: listen before asking, or a
    // fast answer is missed.
    let token = "tessela";
    let request = Proxy::new(
        &conn,
        PORTAL,
        format!("{OBJECT}/request/{sender}/{token}"),
        "org.freedesktop.portal.Request",
    )?;
    let mut answers = request.receive_signal("Response")?;
    let chooser = Proxy::new(&conn, PORTAL, OBJECT, "org.freedesktop.portal.FileChooser")?;
    let options = HashMap::from([
        ("handle_token", Value::from(token)),
        ("directory", Value::from(true)),
    ]);
    let _: OwnedObjectPath = chooser.call("OpenFile", &("", title, options))?;
    let answer = answers
        .next()
        .ok_or_else(|| zbus::Error::Failure("the portal left without answering".into()))?;
    let (code, mut results): (u32, HashMap<String, OwnedValue>) = answer.body().deserialize()?;
    match code {
        0 => {}
        1 => return Ok(None),
        n => return Err(zbus::Error::Failure(format!("the portal answered {n}"))),
    }
    let uris = results.remove("uris").map(Vec::<String>::try_from).transpose()?;
    let path = uris.as_deref().and_then(<[String]>::first).and_then(|u| local_path(u));
    path.map(Some)
        .ok_or_else(|| zbus::Error::Failure("the portal answered no local path".into()))
}

/// `file:///a%20b` is `/a b`. Other hosts and schemes are not paths here.
fn local_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://").filter(|p| p.starts_with('/'))?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        let hex = (encoded[i] == b'%')
            .then(|| encoded.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        if let Some(byte) = hex {
            bytes.push(byte);
            i += 3;
        } else {
            bytes.push(encoded[i]);
            i += 1;
        }
    }
    Some(OsString::from_vec(bytes).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_become_paths() {
        assert_eq!(local_path("file:///home/a%20b/%C3%A9"), Some("/home/a b/é".into()));
        assert_eq!(local_path("file:///100%"), Some("/100%".into()));
        assert_eq!(local_path("file://host/x"), None);
        assert_eq!(local_path("https://x/y"), None);
    }
}

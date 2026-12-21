//! Which desktop app a process belongs to, as the system says (docs/adr/0035).
//!
//! Two places name it, neither of them the process's own word:
//!
//! - **A Flatpak** has `/.flatpak-info` at the root of its sandbox, read from
//!   outside through `/proc/<pid>/root`. The app inside cannot change it. A
//!   process outside any sandbox can build a mount namespace that has one,
//!   but such a process already has every power of the user.
//! - **A systemd scope.** Desktops start each app in a unit of the user's
//!   manager named `app-<launcher>-<app id>-<random>.scope` (or
//!   `app-<launcher>-<app id>@<random>.service`), and the app's children stay
//!   in it. `tessela open` does the same with launcher `tessela`. Any process
//!   of the user can start such a unit, or move itself into one: this says
//!   which app a process is, among processes outside a sandbox, and does not
//!   stop one from pretending (as docs/adr/0027 says of the executable).
//!
//! The parsers are plain functions over text, so that they are tested on any
//! system; only [`of`] reads `/proc`, and only on Linux.

/// What the system says a process is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Inside the Flatpak sandbox of this app id.
    Flatpak { app: String },
    /// In a desktop app's unit. `launcher` is the part between `app-` and the
    /// id (`gnome`, `tessela`), when the unit has one.
    Scope { app: String, launcher: Option<String>, unit: String },
}

impl Origin {
    /// The desktop app id.
    pub fn app(&self) -> &str {
        match self {
            Origin::Flatpak { app } | Origin::Scope { app, .. } => app,
        }
    }

    /// The app name a D-Bus caller gets (docs/adr/0029, 0035): `flatpak:<id>`
    /// or `desktop:<id>`. Stable across runs, unlike an AppImage's path.
    pub fn caller_name(&self) -> String {
        match self {
            Origin::Flatpak { app } => format!("flatpak:{app}"),
            Origin::Scope { app, .. } => format!("desktop:{app}"),
        }
    }
}

/// The Flatpak, then the scope, of `pid`. `None` off Linux, for a process
/// that is gone, or for one in neither.
pub fn of(pid: u32) -> Option<Origin> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(info) = std::fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info")) {
            if let Some(app) = flatpak_app(&info) {
                return Some(Origin::Flatpak { app });
            }
        }
        let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        scope_of(&cgroup)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// `name` under `[Application]` of a `.flatpak-info`.
pub fn flatpak_app(info: &str) -> Option<String> {
    let mut in_group = false;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_group = line == "[Application]";
        } else if let Some(("name", value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())).filter(|_| in_group) {
            return valid_app_id(value).then(|| value.to_string());
        }
    }
    None
}

/// The app unit in a `/proc/<pid>/cgroup` (the cgroup v2 line, `0::/...`).
/// The innermost unit that is an app's wins: a process may sit in a cgroup
/// its app made inside the unit.
pub fn scope_of(cgroup: &str) -> Option<Origin> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    path.rsplit('/').find_map(parse_unit)
}

/// `app-[<launcher>-]<app id>-<random>.scope` or
/// `app-[<launcher>-]<app id>[@<random>].service`, as in systemd's "Desktop
/// Environment Integration". The id's own dashes are escaped (`\x2d`), so
/// the first unescaped dash ends the launcher.
pub fn parse_unit(unit: &str) -> Option<Origin> {
    let rest = unit.strip_prefix("app-")?;
    let middle = if let Some(s) = rest.strip_suffix(".scope") {
        // The random part is required for a scope.
        // GNOME and Tessela put a pid there, KDE a hex string: never a dot,
        // which is what keeps `app-gnome-org.x.Y.scope` from being app
        // `gnome` with random `org.x.Y`.
        let (middle, random) = s.rsplit_once('-')?;
        if random.is_empty() || !random.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        middle
    } else {
        let s = rest.strip_suffix(".service")?;
        s.split_once('@').map_or(s, |(middle, _)| middle)
    };
    let (launcher, id) = match middle.split_once('-') {
        Some((launcher, id)) => (Some(launcher), id),
        None => (None, middle),
    };
    if launcher.is_some_and(|l| l.is_empty() || l.contains('\\')) {
        return None;
    }
    let app = unescape(id)?;
    if !valid_app_id(&app) {
        return None;
    }
    Some(Origin::Scope {
        app,
        launcher: launcher.map(str::to_string),
        unit: unit.to_string(),
    })
}

/// The unit `tessela open` puts an app in: `app-tessela-<id>-<pid>.scope`.
pub fn tessela_unit(app_id: &str, pid: u32) -> String {
    format!("app-tessela-{}-{pid}.scope", escape(app_id))
}

/// Puts `pid` in a new scope of the user's systemd, `app-tessela-<id>-<pid>`,
/// as desktops do when they start an app, and waits until it is in. What `pid`
/// starts afterwards is in it too. `Ok(None)` when there is no systemd to ask
/// (another init, no session bus, not Linux): the app runs as before, known
/// by its executable only.
pub async fn start_scope(app_id: &str, pid: u32) -> zbus::Result<Option<String>> {
    use futures_lite::StreamExt;
    use zbus::zvariant::{OwnedObjectPath, Value};

    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(_) => return Ok(None),
    };
    let manager = zbus::Proxy::new(
        &conn,
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    // systemd sends job signals to those who asked; listening before the
    // call, so that a job that ends at once is not missed.
    if let Err(e) = manager.call_method("Subscribe", &()).await {
        return match e {
            zbus::Error::MethodError(..) | zbus::Error::FDO(_) => Ok(None),
            e => Err(e),
        };
    }
    let mut removed = manager.receive_signal("JobRemoved").await?;
    let unit = tessela_unit(app_id, pid);
    let props: Vec<(&str, Value)> = vec![
        ("Description", Value::from(format!("{app_id}, started by tessela"))),
        ("PIDs", Value::from(vec![pid])),
        // Gone when it ends, failed or not, so that the name is free again.
        ("CollectMode", Value::from("inactive-or-failed")),
    ];
    let aux: Vec<(&str, Vec<(&str, Value)>)> = Vec::new();
    let job: OwnedObjectPath = manager
        .call("StartTransientUnit", &(unit.as_str(), "fail", props, aux))
        .await?;
    while let Some(msg) = removed.next().await {
        let (_, path, _, result): (u32, OwnedObjectPath, String, String) = msg.body().deserialize()?;
        if path == job {
            if result != "done" {
                return Err(zbus::Error::Failure(format!("{unit}: {result}")));
            }
            break;
        }
    }
    let _ = manager.call_method("Unsubscribe", &()).await;
    Ok(Some(unit))
}

/// systemd's escaping of a unit name part: what is not `[A-Za-z0-9:_.]`
/// becomes `\xNN`, and so does a leading dot.
pub fn escape(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for (i, b) in part.bytes().enumerate() {
        let plain = b.is_ascii_alphanumeric() || b == b':' || b == b'_' || (b == b'.' && i > 0);
        if plain {
            out.push(b as char);
        } else {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out
}

fn unescape(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let hex = s.get(i + 2..i + 4)?;
            if bytes.get(i + 1) != Some(&b'x') {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// An app id as desktop entries and Flatpak use them: dot-separated parts of
/// `[A-Za-z0-9_-]`, none empty, at most 255 bytes. One part is allowed too
/// (`firefox`), as desktops name such apps by their desktop file.
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(app: &str, launcher: Option<&str>, unit: &str) -> Option<Origin> {
        Some(Origin::Scope { app: app.into(), launcher: launcher.map(Into::into), unit: unit.into() })
    }

    #[test]
    fn units_desktops_start() {
        let u = "app-gnome-org.gnome.Nautilus-4242.scope";
        assert_eq!(parse_unit(u), scope("org.gnome.Nautilus", Some("gnome"), u));
        let u = "app-flatpak-org.telegram.desktop-123.scope";
        assert_eq!(parse_unit(u), scope("org.telegram.desktop", Some("flatpak"), u));
        let u = "app-org.kde.dolphin@0a1b2c.service";
        assert_eq!(parse_unit(u), scope("org.kde.dolphin", None, u));
        let u = "app-gnome-firefox-77.scope";
        assert_eq!(parse_unit(u), scope("firefox", Some("gnome"), u));
    }

    #[test]
    fn an_id_with_dashes_comes_escaped() {
        let u = r"app-tessela-dev.my\x2dapp-9.scope";
        assert_eq!(parse_unit(u), scope("dev.my-app", Some("tessela"), u));
        assert_eq!(tessela_unit("dev.my-app", 9), u);
    }

    #[test]
    fn what_is_not_an_app_unit() {
        for u in [
            "session-2.scope",
            "app.slice",
            "app-gnome-org.x.Y.scope", // a scope needs its random part
            "app-gnome-org.x.Y-.scope",
            "app-.scope",
            r"app-a\x2db-org.x.Y-1.scope", // a launcher has no escapes
            r"app-gnome-org.x/Y-1.scope",
            r"app-gnome-org..Y-1.scope",
            "app-gnome-org.x.Y-1.mount",
        ] {
            assert_eq!(parse_unit(u), None, "{u}");
        }
    }

    #[test]
    fn the_innermost_app_unit_of_a_cgroup() {
        let cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-org.gnome.Nautilus-4242.scope\n";
        assert_eq!(scope_of(cg).map(|o| o.app().to_string()), Some("org.gnome.Nautilus".into()));
        // A cgroup the app made inside its unit.
        let cg = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-tessela-dev.fuchico-7.scope/worker\n";
        assert_eq!(scope_of(cg).map(|o| o.app().to_string()), Some("dev.fuchico".into()));
        // A terminal's shell: no app unit at all.
        assert_eq!(scope_of("0::/user.slice/user-1000.slice/session-2.scope\n"), None);
        // Only cgroup v2 counts.
        assert_eq!(scope_of("1:name=systemd:/app-gnome-x-1.scope\n"), None);
    }

    #[test]
    fn the_app_of_a_flatpak_info() {
        let info = "[Application]\nname=org.telegram.desktop\nruntime=runtime/org.freedesktop.Platform/x86_64/25.08\n\n[Instance]\ninstance-id=123\n";
        assert_eq!(flatpak_app(info), Some("org.telegram.desktop".into()));
        assert_eq!(flatpak_app("[Instance]\nname=org.x.Y\n"), None);
        assert_eq!(flatpak_app("[Application]\nname=../etc\n"), None);
    }

    #[test]
    fn escaping_round_trips() {
        for id in ["org.gnome.Nautilus", "dev.my-app", "a_b.c-d-e", "x"] {
            assert_eq!(unescape(&escape(id)).as_deref(), Some(id));
        }
        assert_eq!(escape(".hidden"), r"\x2ehidden");
    }

    #[test]
    fn names_a_caller_gets() {
        assert_eq!(Origin::Flatpak { app: "org.x.Y".into() }.caller_name(), "flatpak:org.x.Y");
        assert_eq!(parse_unit("app-gnome-org.x.Y-1.scope").unwrap().caller_name(), "desktop:org.x.Y");
    }
}

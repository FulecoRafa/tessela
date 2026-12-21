//! `source`: what a sidecar's widget shows (docs/adr/0035, layer 2). The
//! runner starts one for each such widget, told in `TESSELA_SOURCE` what the
//! manifest says ([`Spec`]); the widget is a template of the kit, which only
//! draws `data` and calls `activate` on a click.
//!
//! ```text
//! data: { title?, text?, count?, progress?, urgent, items: [{ title, ... }] }
//! widget: { title, template, app, kind }
//! status: { state, detail }
//! refresh {}                 read again now
//! activate { index }         what a click on item `index` does
//! ```
//!
//! A command runs with no shell, its output capped and its time limited, and
//! on Linux in a Landlock domain of its own: the system, what the manifest
//! says it reads and writes, a temporary folder, and the network only with
//! `net`. A bus property is read only if a process of the app owns the name.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tessela_service::{Error, Service, Topic, Wake};

use super::system;
use crate::bridge;
use crate::sidecar::{self, Data, Kind, Spec};

/// How long a command may take before it is stopped.
const LIMIT: Duration = Duration::from_secs(30);
/// How often a file is looked at, and a property read without `every`.
const FILE_EVERY: Duration = Duration::from_secs(2);
const DBUS_EVERY: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Activate {
    index: usize,
}

pub fn run() -> anyhow::Result<()> {
    let spec: Spec = serde_json::from_str(&std::env::var("TESSELA_SOURCE").map_err(|_| anyhow::anyhow!("no TESSELA_SOURCE: provider:source is started for a sidecar's widget"))?)?;
    let mut svc = Service::new("source");
    let kind = match spec.source.kind() {
        Kind::Badge => "badge",
        Kind::Dbus(_) => "dbus",
        Kind::File(_) => "file",
        Kind::Command => "command",
    };
    svc.topic("widget", json!({ "title": spec.title, "template": spec.template, "app": spec.app, "kind": kind }));
    let data = svc.topic("data", Data::default());
    let status = svc.topic("status", system::status("starting", Value::Null));
    let wake = Wake::new();
    {
        let wake = wake.clone();
        svc.method_sync("refresh", move |_: Value| {
            wake.wake();
            Ok(Value::Null)
        });
    }
    {
        let (data, wake, on_item) = (data.clone(), wake.clone(), spec.on_item.clone());
        svc.method_sync("activate", move |a: Activate| {
            let item = data.get().items.into_iter().nth(a.index).ok_or_else(|| Error::msg(format!("no item {}", a.index)))?;
            // xbar's `refresh=true` alone is an action: it reads the source again.
            let refreshes = item.get("refresh").and_then(Value::as_bool) == Some(true);
            let acted = activate(on_item.as_ref(), &item).map_err(Error::msg)?;
            if refreshes {
                wake.wake();
            } else if !acted {
                // Already written for the person: nothing went wrong, there is just nothing to do.
                return Err(Error::msg("say: Este item não faz nada ao ser clicado"));
            }
            Ok(Value::Null)
        });
    }
    if let Kind::Badge = spec.source.kind() {
        let (data, status, app) = (data.clone(), status.clone(), spec.app_id.clone());
        bridge::follow("badges", &["list", "status"], move |path, value| {
            match path {
                "list" => data.publish(badge(&value, &app)),
                _ => status.publish(value),
            };
        })?;
    }
    svc.run(async move {
        match spec.source.kind() {
            Kind::Badge => loop {
                wake.wait().await;
            },
            Kind::File(path) => follow_file(path.to_path_buf(), &data, &status, &wake).await,
            Kind::Command => run_every(&spec, &data, &status, &wake).await,
            Kind::Dbus(d) => dbus::follow(d.clone(), spec.app_id.clone(), spec.source.every().unwrap_or(DBUS_EVERY), &data, &status, &wake).await,
        }
    })?;
    Ok(())
}

/// The same app, whether or not one of them says `.desktop`: an id may end
/// in it too (`org.telegram.desktop`), so it is never taken away.
fn same_app(a: &str, b: &str) -> bool {
    a == b || a.strip_suffix(".desktop") == Some(b) || b.strip_suffix(".desktop") == Some(a)
}

/// The app's own entry in the badges the bridge keeps.
fn badge(list: &Value, app: &str) -> Data {
    let mine = list.as_array().into_iter().flatten().find(|b| b.get("app").and_then(Value::as_str).is_some_and(|a| same_app(a, app)));
    let Some(b) = mine else { return Data::default() };
    Data {
        count: b.get("count").and_then(Value::as_f64),
        progress: b.get("progress").and_then(Value::as_f64).map(|p| p.clamp(0.0, 1.0)),
        urgent: b.get("urgent").and_then(Value::as_bool).unwrap_or(false),
        ..Data::default()
    }
}

/// Read again when the file's time or size changes, or on a refresh.
async fn follow_file(path: std::path::PathBuf, data: &Topic<Data>, status: &Topic<Value>, wake: &Wake) {
    let mut seen: Option<(SystemTime, u64)> = None;
    let mut forced = true;
    loop {
        let now = std::fs::metadata(&path).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        if forced || now != seen {
            seen = now;
            match now {
                None => {
                    data.publish(Data::default());
                    status.publish(system::status("missing", format!("{} is not there yet", path.display())));
                }
                Some(_) => {
                    let p = path.clone();
                    match tessela_service::unblock(move || read_capped(&p)).await {
                        Ok(text) => {
                            data.publish(sidecar::parse(&text));
                            status.publish(system::ok());
                        }
                        Err(e) => {
                            status.publish(system::status("error", format!("{}: {e}", path.display())));
                        }
                    }
                }
            }
        }
        forced = wake.wait_for(FILE_EVERY).await;
    }
}

fn read_capped(path: &Path) -> std::io::Result<String> {
    let mut buf = Vec::new();
    std::fs::File::open(path)?.take(sidecar::MAX_OUTPUT as u64).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// A command now, then every `every` (or only on a refresh), and when an
/// item asks for it.
async fn run_every(spec: &Spec, data: &Topic<Data>, status: &Topic<Value>, wake: &Wake) {
    loop {
        let s = spec.clone();
        match tessela_service::unblock(move || run_command(&s)).await {
            Ok((text, how)) => {
                data.publish(sidecar::parse(&text));
                status.publish(system::status("ok", how));
            }
            Err(e) => {
                status.publish(system::status("error", e));
            }
        }
        match spec.source.every() {
            Some(every) => {
                wake.wait_for(every).await;
            }
            None => wake.wait().await,
        }
    }
}

/// The output, and how it ran: confined or, where there is no sandbox, not.
fn run_command(spec: &Spec) -> Result<(String, &'static str), String> {
    let argv = spec.source.command.as_deref().unwrap_or_default();
    let program = argv.first().ok_or("no command")?;
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its name is enough in a widget: the manifest has the whole path.
    let name = Path::new(program).file_name().map_or(program.as_str().into(), |n| n.to_string_lossy());
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("TESSELA_") {
            cmd.env_remove(k);
        }
    }
    std::fs::create_dir_all(&spec.tmp).map_err(|e| format!("{}: {e}", spec.tmp.display()))?;
    cmd.env("TMPDIR", &spec.tmp);
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    let (how, _domain) = {
        let rules = crate::confine::CommandRules {
            program: program.into(),
            reads: spec.source.reads().map(Path::to_path_buf).collect(),
            writes: spec.source.writes().map(Path::to_path_buf).collect(),
            tmp: spec.tmp.clone(),
            net: spec.source.net,
        };
        let domain = crate::confine::Ruleset::for_command(&rules).map_err(|e| format!("no sandbox for {name}, so it does not run: {e}"))?;
        let child = domain.for_child();
        // SAFETY: prctl and enter are only system calls; nothing else runs
        // before exec. `domain` stays open until the spawn below is over.
        unsafe {
            cmd.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                child.enter()
            });
        }
        ("confined", domain)
    };
    #[cfg(not(target_os = "linux"))]
    let how = "unconfined: no sandbox on this system";
    let mut child = cmd.spawn().map_err(|e| format!("{name}: {e}"))?;
    let mut out = child.stdout.take().ok_or("no output")?;
    let mut err = child.stderr.take().ok_or("no output")?;
    let reading = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(sidecar::MAX_OUTPUT as u64).read_to_end(&mut buf);
        // The rest is left, but read, so the program is not stuck writing it.
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        buf
    });
    let erring = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut err).take(16 * 1024).read_to_end(&mut buf);
        let _ = std::io::copy(&mut err, &mut std::io::sink());
        buf
    });
    let started = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if started.elapsed() > LIMIT => {
                // SAFETY: a signal to the group this child leads.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return Err(format!("{name} took longer than {}s and was stopped", LIMIT.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{name}: {e}")),
        }
    };
    let out = reading.join().unwrap_or_default();
    let err = erring.join().unwrap_or_default();
    if !exit.success() {
        let last = String::from_utf8_lossy(&err);
        let last = last.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        return Err(format!("{name} ended with {exit}{}{last}", if last.is_empty() { "" } else { ": " }));
    }
    Ok((String::from_utf8_lossy(&out).into_owned(), how))
}

/// A click: the manifest's `on_item`, or else the item's own link.
/// Whether it did something: an item with neither may still refresh.
fn activate(on_item: Option<&sidecar::OnItem>, item: &Map<String, Value>) -> Result<bool, String> {
    match on_item {
        Some(sidecar::OnItem { open: Some(template), .. }) => open_url(&sidecar::fill_url(template, item)?),
        Some(sidecar::OnItem { run: Some(argv), .. }) => start(&sidecar::fill_argv(argv, item)?),
        _ => match item.get("href").and_then(Value::as_str) {
            Some(href) if sidecar::is_url(href) => open_url(href),
            Some(href) => Err(format!("'{href}' is not a URL")),
            None => return Ok(false),
        },
    }
    .map(|()| true)
}

fn open_url(url: &str) -> Result<(), String> {
    // Checked again: what is opened is a URL, never a file or an option.
    if !sidecar::is_url(url) {
        return Err(format!("'{url}' is not a URL"));
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    start(&[opener.to_string(), url.to_string()])
}

/// What a click starts is the user's: it leaves this provider's process
/// group, so stopping the widget leaves it running.
fn start(argv: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let program = argv.first().ok_or("nothing to run")?;
    let mut c = Command::new(program);
    c.args(&argv[1..]).stdin(Stdio::null()).process_group(0);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("TESSELA_") {
            c.env_remove(k);
        }
    }
    let child = c.spawn().map_err(|e| format!("{program}: {e}"))?;
    crate::broker::reap(child, "a sidecar item's command");
    Ok(())
}

#[cfg(target_os = "linux")]
mod dbus {
    use super::*;
    use tessela_dbus::zbus;

    /// Read the property now, then every `every` or on a refresh, as long as
    /// a process of the app owns the name.
    pub(super) async fn follow(d: sidecar::DbusSource, app: String, every: Duration, data: &Topic<Data>, status: &Topic<Value>, wake: &Wake) {
        loop {
            match read(&d, &app).await {
                Ok(v) => {
                    data.publish(v);
                    status.publish(system::ok());
                }
                Err(e) => {
                    status.publish(system::status("error", e));
                }
            }
            wake.wait_for(every).await;
        }
    }

    async fn read(d: &sidecar::DbusSource, app: &str) -> Result<Data, String> {
        let conn = tessela_service::dbus::session().await.map_err(|e| e.to_string())?;
        let owner = tessela_dbus::names::owner(&conn, &d.name).await.ok_or_else(|| format!("{} is not on the bus: is the app running?", d.name))?;
        let pid = owner.pid.ok_or_else(|| format!("the bus does not say who owns {}", d.name))?;
        let whose = tessela_dbus::origin::of(pid).map(|o| o.app().to_string());
        if !whose.as_deref().is_some_and(|w| super::same_app(w, app)) {
            return Err(format!("{} belongs to {}, not to {app}", d.name, whose.as_deref().unwrap_or("a process of no app")));
        }
        let proxy = zbus::Proxy::new(&conn, owner.unique.as_str(), d.path.as_str(), d.interface.as_str()).await.map_err(|e| e.to_string())?;
        let v: zbus::zvariant::OwnedValue = proxy.get_property(d.property.as_str()).await.map_err(|e| e.to_string())?;
        Ok(from_value(&v))
    }

    /// A string is read as a program's output is (JSON, a number, xbar); a
    /// number is a count, a boolean urgency, a list of strings the items.
    fn from_value(v: &zbus::zvariant::Value<'_>) -> Data {
        use tessela_dbus::value;
        let v = value::inner(v);
        if let Some(s) = value::string(v) {
            return sidecar::parse(&s);
        }
        if let Some(b) = value::boolean(v) {
            return Data { urgent: b, ..Data::default() };
        }
        if let Some(n) = value::float(v).or_else(|| value::int(v).map(|i| i as f64)) {
            return Data { count: Some(n), ..Data::default() };
        }
        if let zbus::zvariant::Value::Array(a) = v {
            let items = a.iter().filter_map(value::string).map(Value::String).collect();
            return sidecar::from_json(Value::Array(items));
        }
        Data::default()
    }
}

#[cfg(not(target_os = "linux"))]
mod dbus {
    use super::*;

    pub(super) async fn follow(_: sidecar::DbusSource, _: String, _: Duration, _: &Topic<Data>, status: &Topic<Value>, wake: &Wake) {
        status.publish(system::unsupported("a bus property is a D-Bus thing; not on this system"));
        loop {
            wake.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_badge_is_the_apps_own() {
        let list = json!([
            { "app": "org.telegram.desktop", "count": 3, "urgent": false, "from": ":1.5" },
            { "app": "firefox.desktop", "progress": 0.4, "urgent": true, "from": ":1.9" },
        ]);
        assert_eq!(badge(&list, "org.telegram.desktop").count, Some(3.0));
        let ff = badge(&list, "firefox");
        assert_eq!(ff.progress, Some(0.4));
        assert!(ff.urgent);
        assert_eq!(badge(&list, "other"), Data::default());
        assert_eq!(badge(&list, "org.telegram.desktop.desktop").count, Some(3.0));
    }

    #[test]
    fn a_click_does_what_the_manifest_says_or_follows_the_link() {
        let item = json!({ "title": "x" }).as_object().unwrap().clone();
        assert_eq!(activate(None, &item), Ok(false), "no link, no on_item: nothing (it may still refresh)");
        let item = json!({ "title": "x", "href": "/bin/sh" }).as_object().unwrap().clone();
        assert!(activate(None, &item).is_err(), "a path is not a link");
        let on = sidecar::OnItem { open: Some("https://x/{missing}".into()), run: None };
        assert!(activate(Some(&on), &item).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_command_runs_with_a_limit_on_its_output() {
        let dir = std::env::temp_dir().join(format!("tessela-source-{}", std::process::id()));
        let spec = |argv: &[&str]| Spec {
            app: "t".into(),
            app_id: "t".into(),
            title: "T".into(),
            template: "text".into(),
            source: sidecar::SourceConfig { command: Some(argv.iter().map(|s| s.to_string()).collect()), ..Default::default() },
            on_item: None,
            tmp: dir.clone(),
        };
        let (out, _) = run_command(&spec(&["echo", "3 PRs"])).unwrap();
        assert_eq!(sidecar::parse(&out).count, Some(3.0));
        let (out, _) = run_command(&spec(&["sh", "-c", "echo $TMPDIR; echo ${TESSELA_SOURCE:-none}"])).unwrap();
        assert_eq!(out, format!("{}\nnone\n", dir.display()));
        let (out, _) = run_command(&spec(&["head", "-c", "3000000", "/dev/zero"])).unwrap();
        assert_eq!(out.len(), sidecar::MAX_OUTPUT);
        let e = run_command(&spec(&["sh", "-c", "echo oops >&2; exit 3"])).unwrap_err();
        assert!(e.ends_with(": oops"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! What other apps ask this one to do (docs/adr/0024): `onIntent(name, fn)`
//! in a surface, and `<runtime>/intents.sock`, where the registry delivers.
//!
//! ```text
//! → {"name":"open-folder","params":{"path":"~"}}
//! ← {"ok":true} | {"ok":false,"error":"..."}
//! ```
//!
//! The intent runs in this process, with this app's authority. Parameters are
//! checked against the manifest here too, since the socket has no broker in
//! front of it yet: any process of the same user outside a sandbox can reach it.
//!
//! ```tsx
//! // True in a run started for this intent, which is on its way.
//! const opening = onIntent("open-folder", ({ path }) => go(path));
//! if (!opening) go(lastFolder());
//! ```

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::{Value, json};
use tessela::core::{FN, FnId, Inbound, Lang, Module, ModuleCx, Sink};

use crate::project::{IntentConfig, Project};

/// How long a delivery waits for the surface to register, which it does on
/// its first evaluation when the app has just been started for this intent.
const REGISTERS_WITHIN: Duration = Duration::from_secs(5);
const MAX_REQUEST: u64 = 64 << 10;
const STARTS_WITHIN: Duration = Duration::from_secs(10);

const LUAU: &str = r#"
local rt = __rt
function on_intent(name, fn) return rt.invoke("intents", "on", { name = name, cb = fn }) end
function intent(name, params) return rt.action("intents", "run", { name = name, params = params or {} }) end
"#;

const JS: &str = r#"
"use strict";
(() => {
  const rt = globalThis.__rt;
  // True when this run was started for this intent, which is on its way: what
  // the app would show by itself would only be in front of it.
  rt.define("onIntent", (name, fn) => rt.invoke("intents", "on", { name, cb: fn }));
  // For event props, in a widget: runs in the app, which starts if it must.
  rt.define("intent", (name, params) => rt.action("intents", "run", { name, params: params ?? {} }));
})();
"#;

struct Handler {
    key: u64,
    sink: Sink,
    f: FnId,
}

pub struct Intents {
    app: Arc<Project>,
    declared: Vec<IntentConfig>,
    handlers: Mutex<HashMap<String, Handler>>,
    /// The intent this run was started for, until it arrives.
    awaited: Mutex<Option<String>>,
    registered: Condvar,
    /// How each surface fares, once it has come to anything: why a surface
    /// has not registered is the first thing whoever asked needs to hear.
    /// Changed with `handlers` held, so that a wait on `registered` misses nothing.
    fares: Mutex<BTreeMap<String, Option<String>>>,
    next_key: AtomicU64,
    raise: (Sender<()>, Receiver<()>),
    /// In a sandbox, delivering is done from outside it (outside.rs).
    through: OnceLock<Arc<crate::outside::Relay>>,
}

impl Intents {
    pub fn new(app: Project, awaited: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            declared: app.intents.clone(),
            app: Arc::new(app),
            handlers: Mutex::default(),
            awaited: Mutex::new(awaited),
            registered: Condvar::new(),
            fares: Mutex::default(),
            next_key: AtomicU64::new(1),
            // One is enough however many arrive, and it waits for nobody.
            raise: bounded(1),
            through: OnceLock::new(),
        })
    }

    /// A message for each intent delivered: whoever asked wants to see the app.
    /// The GPUI shell raises its windows; a renderer without any never reads it.
    pub fn raises(&self) -> Receiver<()> {
        self.raise.1.clone()
    }

    pub fn deliver_through(&self, relay: Arc<crate::outside::Relay>) {
        let _ = self.through.set(relay);
    }

    /// What this app's own sandboxed runner asks, heard outside of it: checked
    /// again here, since the runner may no longer be what it was.
    pub fn deliver_from_outside(&self, name: &str, params: &Value) -> Result<(), String> {
        let intent = self.declared.iter().find(|i| i.name == name).ok_or_else(|| format!("this app offers no intent '{name}'"))?;
        intent.check(params)?;
        deliver_or_start(&self.app, name, params)
    }

    /// From the host: `error` is why this surface cannot draw.
    pub fn surface_fares(&self, surface: &str, error: Option<&str>) {
        let _handlers = self.handlers.lock().unwrap();
        self.fares.lock().unwrap().insert(surface.to_string(), error.map(String::from));
        self.registered.notify_all();
    }

    /// Why nothing handles `name`, if a surface failed: with `done`, whoever
    /// else there is must have settled too, since they may yet register it.
    fn nobody_will_handle(&self, name: &str, done: bool) -> Option<String> {
        let fares = self.fares.lock().unwrap();
        if !done && !self.app.surfaces.keys().all(|s| fares.contains_key(s)) {
            return None;
        }
        let failed: Vec<String> = fares.iter().filter_map(|(s, e)| Some(format!("'{s}' failed: {}", e.as_ref()?))).collect();
        (!failed.is_empty()).then(|| format!("nothing handles the intent '{name}', because {}", failed.join("; ")))
    }

    fn deliver(&self, name: &str, params: Value) -> Result<(), String> {
        let intent = self
            .declared
            .iter()
            .find(|i| i.name == name)
            .ok_or_else(|| format!("this app offers no intent '{name}'"))?;
        intent.check(&params)?;
        let deadline = Instant::now() + REGISTERS_WITHIN;
        let mut handlers = self.handlers.lock().unwrap();
        loop {
            if let Some(h) = handlers.get(name) {
                h.sink.send(Inbound::Callback { f: h.f, value: params });
                let mut awaited = self.awaited.lock().unwrap();
                if awaited.as_deref() == Some(name) {
                    *awaited = None;
                }
                let _ = self.raise.0.try_send(());
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(why) = self.nobody_will_handle(name, left.is_zero()) {
                return Err(why);
            }
            if left.is_zero() {
                return Err(format!("no surface handles the intent '{name}' (onIntent)"));
            }
            handlers = self.registered.wait_timeout(handlers, left).unwrap().0;
        }
    }

    fn answer(&self, conn: UnixStream) -> std::io::Result<()> {
        let mut line = String::new();
        BufReader::new((&conn).take(MAX_REQUEST)).read_line(&mut line)?;
        let reply = serde_json::from_str::<Value>(&line)
            .map_err(|e| e.to_string())
            .and_then(|req| {
                let name = req["name"].as_str().ok_or("missing name")?;
                self.deliver(name, req.get("params").cloned().unwrap_or(json!({})))
            });
        let reply = match reply {
            Ok(()) => json!({ "ok": true }),
            Err(error) => json!({ "ok": false, "error": error }),
        };
        writeln!(&conn, "{reply}")
    }

    /// Apart from [`Self::serve`]: a sandbox could not create it.
    pub fn bind(path: PathBuf) -> anyhow::Result<UnixListener> {
        // Left by a run that did not end cleanly.
        let _ = std::fs::remove_file(&path);
        Ok(UnixListener::bind(&path)?)
    }

    /// Answers on it until the process ends.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) -> anyhow::Result<()> {
        let this = self.clone();
        std::thread::Builder::new().name("intents".into()).spawn(move || {
            for conn in listener.incoming().flatten() {
                let this = this.clone();
                let _ = std::thread::Builder::new().name("intent".into()).spawn(move || {
                    if let Err(e) = this.answer(conn) {
                        log::debug!("intents: {e}");
                    }
                });
            }
        })?;
        Ok(())
    }
}

/// Delivers to the running app, or starts it and delivers once it listens.
pub fn deliver_or_start(app: &Project, name: &str, params: &Value) -> Result<(), String> {
    let socket = app.intents_socket();
    if let Some(done) = send(&socket, name, params) {
        return done;
    }
    let mut command = starting(app, name).map_err(|e| e.to_string())?;
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(app.fresh_stderr());
    {
        use std::os::unix::process::CommandExt;
        // It outlives whoever asked.
        command.process_group(0);
    }
    crate::broker::reap(command.spawn().map_err(|e| format!("cannot start {}: {e}", app.name))?, "app started for an intent");
    deliver_when_up(app, name, params)
}

fn starting(app: &Project, name: &str) -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("run").arg(&app.root).arg("--for-intent").arg(name);
    // Under `--name` its manifest alone would start someone else, and this would
    // wait in vain on a socket nobody opens.
    if Project::load(&app.root).is_ok_and(|p| p.name != app.name) {
        command.arg("--name").arg(&app.name);
    }
    Ok(command)
}

/// Delivers to an app that is running or about to be: it may not listen yet.
pub fn deliver_when_up(app: &Project, name: &str, params: &Value) -> Result<(), String> {
    let socket = app.intents_socket();
    let deadline = Instant::now() + STARTS_WITHIN;
    while Instant::now() < deadline {
        if let Some(done) = send(&socket, name, params) {
            return done;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("{} did not start, see {}", app.name, app.stderr_log().display()))
}

/// Connects to a running app and delivers; `None` when nothing listens.
fn send(socket: &Path, name: &str, params: &Value) -> Option<Result<(), String>> {
    let conn = UnixStream::connect(socket).ok()?;
    conn.set_read_timeout(Some(REGISTERS_WITHIN * 2)).ok()?;
    writeln!(&conn, "{}", json!({ "name": name, "params": params })).ok()?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).ok()?;
    let reply: Value = serde_json::from_str(&line).ok()?;
    Some(if reply["ok"] == true {
        Ok(())
    } else {
        Err(reply["error"].as_str().unwrap_or("the app did not answer").to_string())
    })
}

impl Module for Intents {
    fn name(&self) -> &str {
        "intents"
    }

    fn prelude(&self, lang: Lang) -> Option<&str> {
        Some(match lang {
            Lang::Luau => LUAU,
            Lang::JavaScript => JS,
        })
    }

    fn invoke(&self, cx: &mut ModuleCx<'_>, func: &str, args: Value) -> Result<Value, String> {
        match func {
            "on" => {
                let name = args["name"].as_str().ok_or("expected an intent name")?;
                if !self.declared.iter().any(|i| i.name == name) {
                    return Err(format!("intent '{name}' is not declared in tessela.toml"));
                }
                let f = args["cb"].get(FN).and_then(Value::as_u64).ok_or("expected a function")?;
                let key = self.next_key.fetch_add(1, Ordering::Relaxed);
                cx.own(key)?;
                let handler = Handler { key, sink: cx.sink(), f };
                self.handlers.lock().unwrap().insert(name.to_string(), handler);
                self.registered.notify_all();
                Ok(json!(self.awaited.lock().unwrap().as_deref() == Some(name)))
            }
            "run" => {
                let name = args["name"].as_str().ok_or("expected an intent name")?;
                let intent = self
                    .declared
                    .iter()
                    .find(|i| i.name == name)
                    .ok_or_else(|| format!("intent '{name}' is not declared in tessela.toml"))?;
                intent.check(&args["params"])?;
                // The app may have to start: not on the guest's thread.
                let (app, name, params, sink) = (self.app.clone(), name.to_string(), args["params"].clone(), cx.sink());
                let relay = self.through.get().cloned();
                std::thread::Builder::new()
                    .name("intent".into())
                    .spawn(move || {
                        let delivered = match &relay {
                            Some(relay) => relay.ask(&name, &params),
                            None => deliver_or_start(&app, &name, &params),
                        };
                        let error = delivered.err();
                        if let Some(e) = &error {
                            log::warn!("intent {name}: {e}");
                        }
                        sink.send(Inbound::Ended { called: "intents.run".into(), error });
                    })
                    .map_err(|e| e.to_string())?;
                Ok(Value::Null)
            }
            other => Err(format!("intents: unknown function '{other}'")),
        }
    }

    fn release(&self, key: u64) {
        self.handlers.lock().unwrap().retain(|_, h| h.key != key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_runs_under_another_name_is_started_under_it() {
        let dir = std::env::temp_dir().join(format!("tessela-starting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tessela.toml"), "name = \"a\"\n[surfaces]\n").unwrap();
        let args = |app: &Project| starting(app, "go").unwrap().get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let mut app = Project::load(&dir).unwrap();
        assert!(!args(&app).contains(&"--name".to_string()));
        app.rename("other").unwrap();
        assert!(args(&app).ends_with(&["--name".to_string(), "other".to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delivered_intent_raises_and_a_refused_one_does_not() {
        let dir = std::env::temp_dir().join(format!("tessela-raise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("tessela.toml"),
            "name = \"a\"\n[surfaces]\n[[intents]]\nname = \"go\"\ntitle = \"Go\"\nparams = { to = \"string\" }\n",
        )
        .unwrap();
        let intents = Intents::new(Project::load(&dir).unwrap(), None);
        std::fs::remove_dir_all(dir).unwrap();
        intents.handlers.lock().unwrap().insert("go".into(), Handler { key: 1, sink: Sink::none(), f: 1 });
        let raises = intents.raises();
        assert!(intents.deliver("other", json!({})).is_err());
        assert!(intents.deliver("go", json!({ "to": 1 })).is_err());
        assert!(raises.try_recv().is_err());
        // Nobody reading: delivering never waits, and one message is left.
        intents.deliver("go", json!({ "to": "x" })).unwrap();
        intents.deliver("go", json!({ "to": "y" })).unwrap();
        assert!(raises.try_recv().is_ok());
        assert!(raises.try_recv().is_err());
    }

    /// An app with these surfaces and one intent, `go`.
    fn offering(what: &str, surfaces: &[&str]) -> Arc<Intents> {
        let dir = std::env::temp_dir().join(format!("tessela-fares-{what}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let surfaces: String = surfaces.iter().map(|s| format!("[surfaces.{s}]\nentry = \"{s}.tsx\"\n")).collect();
        let intent = "[[intents]]\nname = \"go\"\ntitle = \"Go\"\n";
        std::fs::write(dir.join("tessela.toml"), format!("name = \"a\"\n{surfaces}{intent}")).unwrap();
        let intents = Intents::new(Project::load(&dir).unwrap(), None);
        std::fs::remove_dir_all(dir).unwrap();
        intents
    }

    #[test]
    fn a_surface_that_failed_is_the_answer_and_at_once() {
        let intents = offering("once", &["window"]);
        intents.surface_fares("window", Some("boom"));
        let started = Instant::now();
        let error = intents.deliver("go", json!({})).unwrap_err();
        assert!(started.elapsed() < REGISTERS_WITHIN / 2, "{:?}", started.elapsed());
        assert!(error.contains("'window' failed: boom"), "{error}");
        assert!(error.contains("'go'"), "{error}");
    }

    #[test]
    fn who_waits_for_a_surface_hears_when_it_fails() {
        let intents = offering("waits", &["window"]);
        let waiting = intents.clone();
        let started = Instant::now();
        let asked = std::thread::spawn(move || waiting.deliver("go", json!({})));
        std::thread::sleep(Duration::from_millis(100));
        intents.surface_fares("window", Some("boom"));
        let error = asked.join().unwrap().unwrap_err();
        assert!(started.elapsed() < REGISTERS_WITHIN / 2, "{:?}", started.elapsed());
        assert!(error.contains("boom"), "{error}");
    }

    #[test]
    fn a_surface_still_starting_may_yet_register_it() {
        let intents = offering("beside", &["other", "window"]);
        intents.surface_fares("other", Some("boom"));
        assert_eq!(intents.nobody_will_handle("go", false), None, "window may have it");
        intents.handlers.lock().unwrap().insert("go".into(), Handler { key: 1, sink: Sink::none(), f: 1 });
        intents.deliver("go", json!({})).unwrap();
        intents.handlers.lock().unwrap().clear();
        // Out of time, it is still the best reason there is.
        assert!(intents.nobody_will_handle("go", true).unwrap().contains("boom"));
        // Settled, and the one that failed is said, not the one that is well.
        intents.surface_fares("window", None);
        let why = intents.nobody_will_handle("go", false).unwrap();
        assert!(why.contains("'other' failed") && !why.contains("'window'"), "{why}");
        // Fixed, there is no failure to blame.
        intents.surface_fares("other", None);
        assert_eq!(intents.nobody_will_handle("go", false), None);
        assert_eq!(intents.nobody_will_handle("go", true), None);
    }
}

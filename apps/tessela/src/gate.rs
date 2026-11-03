//! The gate (docs/adr/0024): what a guest really talks to when its project
//! declares a `[provider]`. A provider that is not ours cannot be trusted to
//! enforce its own permissions, so something else has to, before the call
//! reaches it.
//!
//! ```text
//! guest ── runner ──▶ services/notes.sock ── gate ──▶ gated/notes.sock ── provider
//!                                             │
//!                                           broker ──▶ Settings
//! ```
//!
//! A process and not a check in the runner: the runner of a confined app is in
//! its sandbox (confine.rs), while the gate stays out, started by what stays out
//! with it (outside.rs), and the provider, in a sandbox of its own, just gets
//! another directory for its socket. The sandbox has no rule for `gated/`, so the
//! runner cannot get past the gate. That takes Landlock ABI 9: below it, and for any
//! process of the same user outside a sandbox, what keeps them away from `gated/`
//! is nothing: guests cannot name it, that is all.
//!
//! What is not in the manifest is denied here. What is goes to the broker on
//! every call, no answer kept, so a revocation holds from the next one. A
//! subscription lost to a revocation or a denial has its connection closed: the
//! runner reconnects and subscribes again, which asks again.
//!
//! A call waiting for the user must not hold up the others, so each
//! (permission, scope) is a lane of its own. Order holds within a lane, and only
//! there: who wants `list` to see an `add` of another permission waits for its
//! answer, as with any provider that serves calls concurrently.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use crossbeam_channel::{Sender, bounded};
use serde_json::{Value, json};
use tessela::proto::{self, Description, Op, Request, Response};

use crate::broker;
use crate::project::{Project, ProviderConfig};

/// As the SDK takes it: a longer request is not a request.
const MAX_REQUEST: u64 = 1 << 20;
const MAX_REPLY: u64 = 16 << 20;
const MAX_SCOPE: usize = 4096;
/// What one connection may leave waiting for the user.
const MAX_WAITING: usize = 256;
const MAX_WAITING_BYTES: usize = 16 << 20;
const MAX_LANES: usize = 32;
const STUCK: Duration = Duration::from_secs(30);
const UPSTREAM_WITHIN: Duration = Duration::from_secs(1);

/// The permission a call needs and the scope it is asked about.
fn route_call(rules: &ProviderConfig, method: &str, args: &Value) -> Result<(String, String), String> {
    let permission = rules.methods.get(method).ok_or_else(|| format!("denied: method '{method}' is not declared"))?;
    let declared = rules.permissions.get(permission).ok_or("denied: undeclared permission")?;
    if !declared.scoped {
        return Ok((permission.clone(), String::new()));
    }
    let arg = declared.scope_arg();
    let scope = args.get(arg).and_then(Value::as_str);
    let scope = scope.ok_or_else(|| format!("denied: {permission} needs the argument '{arg}', a string"))?;
    if scope.is_empty() || scope.len() > MAX_SCOPE || scope.chars().any(char::is_control) {
        return Err(format!("denied: '{arg}' cannot be a scope"));
    }
    Ok((permission.clone(), scope.into()))
}

fn route_topic(rules: &ProviderConfig, path: &str) -> Result<String, String> {
    rules.topics.get(path).cloned().ok_or_else(|| format!("denied: topic '{path}' is not declared"))
}

type Lane = (String, String);

enum Work {
    /// Goes on only if the broker says so.
    Ask { method: String, permission: String, scope: String, subscribes: bool },
    /// Behind its subscribe in the lane, which may still be waiting.
    Unsubscribe { sub: u64 },
}

struct Job {
    id: u64,
    line: String,
    work: Work,
}

#[derive(Default)]
struct Lanes {
    queues: HashMap<Lane, VecDeque<Job>>,
    waiting: usize,
    bytes: usize,
}

/// What the provider may answer: only what was let through.
enum Open {
    Call,
    Subscription { permission: String, saved: bool },
}

struct Pipe {
    stream: UnixStream,
    writing: Mutex<()>,
}

impl Pipe {
    fn new(stream: UnixStream) -> std::io::Result<Self> {
        stream.set_write_timeout(Some(STUCK))?;
        Ok(Self { stream, writing: Mutex::new(()) })
    }

    fn send(&self, line: &str) -> std::io::Result<()> {
        let _whole_lines = self.writing.lock().unwrap();
        (&self.stream).write_all(line.as_bytes())
    }
}

struct Conn {
    guest: Pipe,
    provider: Pipe,
    open: Mutex<HashMap<u64, Open>>,
    lanes: Mutex<Lanes>,
    /// The broker's connection of each question up, at most one per lane.
    asking: Mutex<HashMap<Lane, UnixStream>>,
    closed: AtomicBool,
}

impl Conn {
    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.guest.stream.shutdown(Shutdown::Both);
        let _ = self.provider.stream.shutdown(Shutdown::Both);
        // Closing these is what withdraws a question: nobody is left to answer.
        for question in self.asking.lock().unwrap().values() {
            let _ = question.shutdown(Shutdown::Both);
        }
    }

    fn reply(&self, response: &Response) {
        if self.guest.send(&proto::encode(response)).is_err() {
            self.close();
        }
    }

    fn forward(&self, line: &str) {
        if self.provider.send(line).is_err() {
            self.close();
        }
    }
}

struct Gate {
    app: String,
    rules: ProviderConfig,
    upstream: PathBuf,
    conns: Mutex<Vec<Weak<Conn>>>,
    trace: Sender<Value>,
}

impl Gate {
    fn decided(&self, permission: &str, scope: &str) -> Result<Option<bool>, String> {
        let req = json!({ "op": "decided", "app": self.app, "provider": self.rules.name, "permission": permission, "scope": scope });
        broker::request(&req).map(|v| v["allow"].as_bool())
    }

    /// Never blocks whoever reads the guest; under a flood some go unrecorded.
    fn refused(&self, method: &str, why: &str) {
        let method: String = method.chars().take(64).collect();
        let _ = self.trace.try_send(json!({ "op": "refused", "app": self.app, "provider": self.rules.name, "method": method, "why": why }));
    }

    fn enqueue(self: &Arc<Self>, conn: &Arc<Conn>, lane: Lane, job: Job) -> Result<(), String> {
        let mut lanes = conn.lanes.lock().unwrap();
        let full = lanes.waiting >= MAX_WAITING || lanes.bytes + job.line.len() > MAX_WAITING_BYTES;
        if full || (lanes.queues.len() >= MAX_LANES && !lanes.queues.contains_key(&lane)) {
            return Err("denied: too many calls waiting".into());
        }
        lanes.waiting += 1;
        lanes.bytes += job.line.len();
        if let Some(queue) = lanes.queues.get_mut(&lane) {
            queue.push_back(job);
            return Ok(());
        }
        lanes.queues.insert(lane.clone(), VecDeque::from([job]));
        let (gate, runs) = (self.clone(), conn.clone());
        let spawned = thread::Builder::new().name("gate-lane".into()).spawn({
            let lane = lane.clone();
            move || gate.run_lane(&runs, &lane)
        });
        if spawned.is_err() {
            lanes.queues.remove(&lane);
            drop(lanes);
            conn.close();
        }
        Ok(())
    }

    fn run_lane(&self, conn: &Conn, lane: &Lane) {
        loop {
            let job = {
                let mut lanes = conn.lanes.lock().unwrap();
                let Some(job) = lanes.queues.get_mut(lane).and_then(VecDeque::pop_front) else {
                    lanes.queues.remove(lane);
                    return;
                };
                lanes.waiting -= 1;
                lanes.bytes -= job.line.len();
                job
            };
            // A guest that has gone asks nothing of the user, and what it was
            // already asking goes with it (Conn::close).
            if !conn.closed.load(Ordering::Relaxed) {
                self.run_job(conn, lane, job);
            }
        }
    }

    /// As `broker::allowed` asks it, on a connection `Conn::close` can reach. Any
    /// failure is a no.
    fn allowed(&self, conn: &Conn, lane: &Lane, method: &str) -> bool {
        let (permission, scope) = lane;
        let title = self.rules.permissions.get(permission).map_or("", |p| p.title.as_str());
        let env = |var| std::env::var(var).unwrap_or_default();
        let req = json!({ "op": "check", "app": self.app, "provider": self.rules.name, "method": method,
                          "permission": permission, "title": title, "scope": scope,
                          "wayland": env("WAYLAND_DISPLAY"), "x11": env("DISPLAY") });
        let answer = (|| {
            let question = broker::connect().map_err(|e| format!("broker: {e}"))?;
            let ours = question.try_clone().map_err(|e| format!("broker: {e}"))?;
            {
                // Close says so before taking this lock: either it finds this, or this sees that.
                let mut asking = conn.asking.lock().unwrap();
                if conn.closed.load(Ordering::Relaxed) {
                    return Ok(json!({ "allow": false }));
                }
                asking.insert(lane.clone(), ours);
            }
            let answer = broker::exchange(question, &req);
            conn.asking.lock().unwrap().remove(lane);
            answer
        })();
        match answer {
            Ok(v) => v["allow"].as_bool().unwrap_or(false),
            Err(e) => {
                if !conn.closed.load(Ordering::Relaxed) {
                    log::warn!("{e}: denying {permission} on {scope}");
                }
                false
            }
        }
    }

    fn run_job(&self, conn: &Conn, lane: &Lane, job: Job) {
        let Job { id, line, work } = job;
        match work {
            Work::Ask { method, permission, scope, subscribes } => {
                if !self.allowed(conn, lane, &method) {
                    conn.reply(&Response::error(id, format!("denied: {permission}")));
                    return;
                }
                let open = if subscribes {
                    // "Once" answers for the connection; a saved grant can be taken back.
                    let saved = self.decided(&permission, &scope) == Ok(Some(true));
                    Open::Subscription { permission, saved }
                } else {
                    Open::Call
                };
                conn.open.lock().unwrap().insert(id, open);
                conn.forward(&line);
            }
            Work::Unsubscribe { sub } => {
                let mut open = conn.open.lock().unwrap();
                if open.remove(&sub).is_some() {
                    open.insert(id, Open::Call);
                    drop(open);
                    conn.forward(&line);
                } else {
                    drop(open);
                    conn.reply(&Response::result(id, Value::Null));
                }
            }
        }
    }

    /// A subscription stays only while what let it in still stands.
    fn recheck(&self) {
        let conns: Vec<Arc<Conn>> = {
            let mut conns = self.conns.lock().unwrap();
            conns.retain(|c| c.strong_count() > 0);
            conns.iter().filter_map(Weak::upgrade).collect()
        };
        for conn in conns {
            let subscribed: Vec<(String, bool)> = {
                let open = conn.open.lock().unwrap();
                open.values()
                    .filter_map(|o| match o {
                        Open::Subscription { permission, saved } => Some((permission.clone(), *saved)),
                        Open::Call => None,
                    })
                    .collect()
            };
            for (permission, saved) in subscribed {
                // A broker that cannot answer takes nothing back; the next call will not pass it.
                let Ok(now) = self.decided(&permission, "") else { continue };
                if now == Some(false) || (saved && now != Some(true)) {
                    log::info!("gate: {permission} no longer stands, closing a connection");
                    conn.close();
                    break;
                }
            }
        }
    }

    fn describe(&self) -> Value {
        let keys = |m: &BTreeMap<String, String>| m.keys().cloned().collect::<Vec<_>>();
        let d = Description { name: self.rules.name.clone(), paths: keys(&self.rules.topics), methods: keys(&self.rules.methods) };
        serde_json::to_value(d).unwrap_or(Value::Null)
    }

    /// One request from the guest. Never waits for the user or the provider:
    /// that is what lanes are for.
    fn handle(self: &Arc<Self>, conn: &Arc<Conn>, subscriptions: &mut HashMap<u64, Lane>, request: Request) {
        let id = request.id;
        let routed = match &request.op {
            Op::Describe => return conn.reply(&Response::result(id, self.describe())),
            Op::Unsubscribe { sub } => match subscriptions.remove(sub) {
                Some(lane) => Ok((lane, Work::Unsubscribe { sub: *sub })),
                None => return conn.reply(&Response::result(id, Value::Null)),
            },
            Op::Call { method, args } => route_call(&self.rules, method, args).map_err(|e| (method.as_str(), e)).map(|(permission, scope)| {
                let work = Work::Ask { method: method.clone(), permission: permission.clone(), scope: scope.clone(), subscribes: false };
                ((permission, scope), work)
            }),
            Op::Get { path } | Op::Subscribe { path } => route_topic(&self.rules, path).map_err(|e| (path.as_str(), e)).map(|permission| {
                let subscribes = matches!(request.op, Op::Subscribe { .. });
                let work = Work::Ask { method: path.clone(), permission: permission.clone(), scope: String::new(), subscribes };
                ((permission, String::new()), work)
            }),
        };
        let (lane, work) = match routed {
            Ok(routed) => routed,
            Err((what, why)) => {
                log::info!("gate: {why}");
                self.refused(what, &why);
                return conn.reply(&Response::error(id, why));
            }
        };
        if matches!(request.op, Op::Subscribe { .. }) {
            subscriptions.insert(id, lane.clone());
        }
        // Written anew: what the provider reads is what was just checked, not
        // a line a parser elsewhere could read differently (a key given twice).
        let job = Job { id, line: proto::encode(&request), work };
        if let Err(why) = self.enqueue(conn, lane, job) {
            conn.reply(&Response::error(id, why));
        }
    }
}

/// A line of at most `max` bytes. `None` at the end, or past the limit.
fn read_line(reader: &mut impl BufRead, max: u64) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let read = reader.by_ref().take(max + 1).read_until(b'\n', &mut line).ok()?;
    (read > 0 && line.last() == Some(&b'\n')).then_some(line)
}

fn from_provider(conn: &Conn, stream: UnixStream) {
    let mut reader = BufReader::new(stream);
    while let Some(line) = read_line(&mut reader, MAX_REPLY) {
        let Ok(response) = serde_json::from_slice::<Response>(&line) else {
            log::warn!("gate: the provider sent something that is not a response");
            continue;
        };
        {
            let mut open = conn.open.lock().unwrap();
            match open.get(&response.id) {
                // Nothing the guest did not ask gets to it.
                None => continue,
                Some(Open::Call) => drop(open.remove(&response.id)),
                Some(Open::Subscription { .. }) if response.error.is_some() => drop(open.remove(&response.id)),
                Some(Open::Subscription { .. }) => {}
            }
        }
        conn.reply(&response);
    }
    // The provider died or misbehaved: the runner fails what is pending and reconnects.
    conn.close();
}

fn connect_upstream(path: &Path) -> std::io::Result<UnixStream> {
    let deadline = Instant::now() + UPSTREAM_WITHIN;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn serve(gate: Arc<Gate>, guest: UnixStream) -> std::io::Result<()> {
    let upstream = connect_upstream(&gate.upstream)?;
    let conn = Arc::new(Conn {
        guest: Pipe::new(guest.try_clone()?)?,
        provider: Pipe::new(upstream.try_clone()?)?,
        open: Mutex::default(),
        lanes: Mutex::default(),
        asking: Mutex::default(),
        closed: AtomicBool::new(false),
    });
    gate.conns.lock().unwrap().push(Arc::downgrade(&conn));
    {
        let conn = conn.clone();
        thread::Builder::new().name("gate-provider".into()).spawn(move || from_provider(&conn, upstream))?;
    }
    let mut reader = BufReader::new(guest);
    let mut subscriptions = HashMap::new();
    while let Some(line) = read_line(&mut reader, MAX_REQUEST) {
        match serde_json::from_slice::<Request>(&line) {
            Ok(request) => gate.handle(&conn, &mut subscriptions, request),
            Err(e) => {
                log::warn!("gate: closing a connection: {e}");
                break;
            }
        }
    }
    conn.close();
    Ok(())
}

fn bind(path: &Path) -> anyhow::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    anyhow::ensure!(UnixStream::connect(path).is_err(), "{} already has someone listening", path.display());
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| path.display().to_string())?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// `PR_SET_PDEATHSIG` is Linux only, and a plain poll serves both.
fn exit_with_parent() {
    // SAFETY: no arguments, cannot fail.
    let parent = unsafe { libc::getppid() };
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            // SAFETY: as above.
            if unsafe { libc::getppid() } != parent {
                std::process::exit(0);
            }
        }
    });
}

/// `tessela gate <project>`, started by the runner.
pub fn run(project: &Path) -> anyhow::Result<()> {
    let project = Project::load(project)?;
    let rules = project.provider.context("this project declares no [provider]")?;
    let app = std::env::var("TESSELA_APP").context("TESSELA_APP says whose calls these are")?;
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).with_context(|| format!("{name} is not set"));
    let socket = format!("{}.sock", rules.name);
    let listener = bind(&var("TESSELA_SERVICES_DIR")?.join(&socket))?;
    exit_with_parent();
    let (trace, traced) = bounded::<Value>(64);
    thread::Builder::new().name("gate-trace".into()).spawn(move || {
        for refused in traced {
            if let Err(e) = broker::request(&refused) {
                log::warn!("{e}");
            }
        }
    })?;
    let gate = Arc::new(Gate { app: app.clone(), rules, upstream: var("TESSELA_GATE_UPSTREAM")?.join(&socket), conns: Mutex::default(), trace });
    // Told apart from Settings by having an app; only a nudge: reading the
    // answer from here could block the broker writing to this same connection.
    let (nudge, nudged) = bounded::<()>(1);
    broker::watching(json!({ "op": "settings-watch", "app": app }), move |_| {
        let _ = nudge.try_send(());
    })?;
    {
        let gate = gate.clone();
        thread::Builder::new().name("gate-recheck".into()).spawn(move || {
            for () in nudged {
                gate.recheck();
            }
        })?;
    }
    log::info!("gate: {} in front of {}", gate.rules.name, gate.upstream.display());
    for guest in listener.incoming() {
        let Ok(guest) = guest else { continue };
        let gate = gate.clone();
        thread::Builder::new().name("gate-conn".into()).spawn(move || {
            // Usually the runner checking the socket is up: it hangs up at once.
            if let Err(e) = serve(gate, guest) {
                log::debug!("gate: {e}");
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::PermissionConfig;

    fn rules() -> ProviderConfig {
        let permission = |scoped: bool, scope_arg: Option<&str>| PermissionConfig { title: "T".into(), scoped, scope_arg: scope_arg.map(Into::into) };
        ProviderConfig {
            name: "notes".into(),
            permissions: BTreeMap::from([
                ("plain".to_string(), permission(false, None)),
                ("by-path".to_string(), permission(true, None)),
                ("by-book".to_string(), permission(true, Some("notebook"))),
            ]),
            methods: BTreeMap::from([
                ("count".to_string(), "plain".to_string()),
                ("read".to_string(), "by-path".to_string()),
                ("add".to_string(), "by-book".to_string()),
            ]),
            topics: BTreeMap::from([("all".to_string(), "plain".to_string())]),
        }
    }

    #[test]
    fn what_is_not_declared_is_denied() {
        let r = rules();
        assert!(route_call(&r, "wipe", &Value::Null).unwrap_err().contains("not declared"));
        assert!(route_topic(&r, "secrets").unwrap_err().contains("not declared"));
        assert_eq!(route_call(&r, "count", &json!({ "path": "/ignored" })).unwrap(), ("plain".into(), String::new()));
        assert_eq!(route_topic(&r, "all").unwrap(), "plain");
    }

    #[test]
    fn the_scope_comes_from_the_declared_argument_and_nothing_else() {
        let r = rules();
        assert_eq!(route_call(&r, "read", &json!({ "path": "/a" })).unwrap().1, "/a");
        assert_eq!(route_call(&r, "add", &json!({ "notebook": "casa", "path": "/a" })).unwrap().1, "casa");
        for args in [
            Value::Null,
            json!([]),
            json!("casa"),
            json!({}),
            json!({ "path": "casa" }),
            json!({ "notebook": 1 }),
            json!({ "notebook": ["casa"] }),
            json!({ "notebook": "" }),
            json!({ "notebook": "ca\nsa" }),
            json!({ "notebook": "x".repeat(MAX_SCOPE + 1) }),
        ] {
            assert!(route_call(&r, "add", &args).unwrap_err().starts_with("denied"), "{args}");
        }
    }

    #[test]
    fn a_line_past_the_limit_is_no_line() {
        let mut short = std::io::Cursor::new(b"ab\ncd".to_vec());
        assert_eq!(read_line(&mut short, 10).unwrap(), b"ab\n");
        assert_eq!(read_line(&mut short, 10), None, "cut off, not a line");
        let mut long = std::io::Cursor::new(vec![b'x'; 100]);
        assert_eq!(read_line(&mut long, 10), None);
        let mut exact = std::io::Cursor::new(b"0123456789\n".to_vec());
        assert_eq!(read_line(&mut exact, 10).unwrap().len(), 11);
    }
}

//! The broker (docs/adr/0024): the one process that decides what a confined app
//! may reach, and the only writer of `permissions.db`.
//!
//! ```text
//! tessela provider files ── check ──▶ tessela broker ── pending ──▶ Settings
//!        (waits)         ◀─ allowed ──      │        ◀─ decide ───  (a system
//!                                     permissions.db                  surface)
//! ```
//!
//! A provider of ours asks before it acts, the gate (gate.rs) asks for one that
//! is not; a call nobody has decided stays pending until the user answers. Started on demand by the first who asks, it stays
//! as one per user (a lock), and anything that goes wrong along the way means
//! denied.
//!
//! Not done yet. The identity of a caller is what its provider says it is,
//! and the socket is open to every process of the user: until apps run in an
//! OS sandbox, this decides for apps that cooperate. The broker does not yet
//! start confined processes or route their calls itself.
//!
//! Line JSON, one request per connection except `watch`:
//! `{"op":"check","app","provider","method","permission","title","scope"}`,
//! `{"op":"grant","app","provider","permission","scope"}`, `{"op":"state"}`,
//! `{"op":"trace","app"}`,
//! `{"op":"watch"}`, `{"op":"decide","id","decision":"once|always|deny"}`,
//! `{"op":"revoke","app","provider","permission","scope"}` (no scope: in all of them),
//! `{"op":"decided","app","provider","permission","scope"}`,
//! `{"op":"refused","app","provider","method","permission","scope","why"}`,
//! `{"op":"settings-watch","app"}`, `{"op":"settings-set","space","key","value","layer"}`,
//! `{"op":"settings-reset","space","key","layer"}`.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use crossbeam_channel::{Sender, bounded};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::project::{Project, Trust};
use crate::settings::{self, Store, Tab};

const MAX_REQUEST: u64 = 64 << 10;
/// Unanswered, a call is denied and nothing is saved: it will ask again.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
/// One app cannot bury the user in requests.
const MAX_PENDING_PER_APP: usize = 8;
/// A watcher that stops reading is dropped: everyone waits while it is written to.
const WATCHER_STUCK: Duration = Duration::from_secs(1);
const TRACE_KEPT: i64 = 2000;
const TRACE_SHOWN: i64 = 200;
/// How long the installed apps' settings schemas are taken as read.
const CATALOG_FOR: Duration = Duration::from_secs(5);

fn tessela_runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("tessela")
}

pub fn socket() -> PathBuf {
    tessela_runtime().join("broker.sock")
}

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"))
        .join("tessela")
}

/// A database only this user can read.
pub fn open_private(path: &Path) -> anyhow::Result<Connection> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    let c = Connection::open(path).with_context(|| path.display().to_string())?;
    c.execute_batch("PRAGMA journal_mode = WAL;")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(c)
}

/// Whether a grant on `grant` covers `scope`: the same path or one below it, by
/// components (`/home/a` does not cover `/home/ab`). Unscoped is the empty one.
fn covers(grant: &str, scope: &str) -> bool {
    grant == scope || (!grant.is_empty() && Path::new(scope).starts_with(grant))
}

/// A scope is what the provider really resolved; `..` means it did not.
fn well_formed(scope: &str) -> bool {
    !Path::new(scope).components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

struct Db(Connection);

impl Db {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let c = open_private(path)?;
        // Grants used to belong to the permission's name alone, and only `files` asked.
        let old = c.prepare("PRAGMA table_info(grants)")?.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
        if !old.is_empty() && !old.iter().any(|column| column == "provider") {
            c.execute_batch(
                "BEGIN;
                 ALTER TABLE grants RENAME TO grants_old;
                 CREATE TABLE grants (
                    app TEXT NOT NULL, provider TEXT NOT NULL, permission TEXT NOT NULL, scope TEXT NOT NULL,
                    allow INTEGER NOT NULL, at INTEGER NOT NULL,
                    PRIMARY KEY (app, provider, permission, scope));
                 INSERT INTO grants SELECT app, 'files', permission, scope, allow, at FROM grants_old;
                 DROP TABLE grants_old;
                 COMMIT;",
            )?;
        }
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS grants (
                app TEXT NOT NULL, provider TEXT NOT NULL, permission TEXT NOT NULL, scope TEXT NOT NULL,
                allow INTEGER NOT NULL, at INTEGER NOT NULL,
                PRIMARY KEY (app, provider, permission, scope));
             CREATE TABLE IF NOT EXISTS trace (
                id INTEGER PRIMARY KEY, at INTEGER NOT NULL, app TEXT NOT NULL,
                provider TEXT NOT NULL, method TEXT NOT NULL, permission TEXT NOT NULL,
                scope TEXT NOT NULL, decision TEXT NOT NULL, waited INTEGER NOT NULL DEFAULT 0);",
        )?;
        // A database from before `waited`: `IF NOT EXISTS` leaves its table alone.
        let waited = c.query_row("SELECT COUNT(*) FROM pragma_table_info('trace') WHERE name = 'waited'", [], |r| r.get::<_, i64>(0))?;
        if waited == 0 {
            c.execute_batch("ALTER TABLE trace ADD COLUMN waited INTEGER NOT NULL DEFAULT 0;")?;
        }
        Ok(Self(c))
    }

    /// The saved answer for this scope: the nearest grant at or above it wins,
    /// so a picked folder can sit inside a denied one. A permission belongs to
    /// its provider: another one using the same name has no grant from this.
    fn lookup(&self, app: &str, provider: &str, permission: &str, scope: &str) -> rusqlite::Result<Option<bool>> {
        let mut q = self.0.prepare_cached("SELECT scope, allow FROM grants WHERE app = ?1 AND provider = ?2 AND permission = ?3")?;
        let rows = q.query_map(params![app, provider, permission], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))?;
        let mut best: Option<(String, bool)> = None;
        for row in rows {
            let (grant, allow) = row?;
            if covers(&grant, scope) && best.as_ref().is_none_or(|(b, _)| grant.len() > b.len()) {
                best = Some((grant, allow));
            }
        }
        Ok(best.map(|(_, allow)| allow))
    }

    fn save(&self, app: &str, provider: &str, permission: &str, scope: &str, allow: bool) -> rusqlite::Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO grants (app, provider, permission, scope, allow, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![app, provider, permission, scope, allow, now()],
        )?;
        Ok(())
    }

    fn revoke(&self, app: &str, provider: &str, permission: &str, scope: Option<&str>) -> rusqlite::Result<usize> {
        self.0.execute(
            "DELETE FROM grants WHERE app = ?1 AND provider = ?2 AND permission = ?3 AND (?4 IS NULL OR scope = ?4)",
            params![app, provider, permission, scope],
        )
    }

    fn trace(&self, a: &Ask, decision: &str) {
        self.trace_waited(a, decision, 0);
    }

    /// `waited`: how long the call stood waiting for the user, in ms.
    fn trace_waited(&self, a: &Ask, decision: &str, waited: i64) {
        let done = self.0.execute(
            "INSERT INTO trace (at, app, provider, method, permission, scope, decision, waited) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![now(), a.app, a.provider, a.method, a.permission, a.scope, decision, waited],
        );
        let trimmed = self.0.execute("DELETE FROM trace WHERE id <= (SELECT MAX(id) FROM trace) - ?1", params![TRACE_KEPT]);
        if let Err(e) = done.and(trimmed) {
            log::warn!("permissions.db: {e}");
        }
    }

    fn grants(&self) -> rusqlite::Result<Vec<Value>> {
        let mut q = self.0.prepare_cached("SELECT app, provider, permission, scope, allow, at FROM grants ORDER BY app, provider, permission, scope")?;
        let rows = q.query_map([], |r| {
            Ok(json!({ "app": r.get::<_, String>(0)?, "provider": r.get::<_, String>(1)?, "permission": r.get::<_, String>(2)?,
                       "scope": r.get::<_, String>(3)?, "allow": r.get::<_, bool>(4)?, "at": r.get::<_, i64>(5)? }))
        })?;
        rows.collect()
    }

    /// Newest first; of one app, or of all of them.
    fn recent(&self, app: Option<&str>) -> rusqlite::Result<Vec<Value>> {
        let mut q = self.0.prepare_cached(
            "SELECT at, app, provider, method, permission, scope, decision, waited, id FROM trace
             WHERE ?1 IS NULL OR app = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = q.query_map(params![app, TRACE_SHOWN], |r| {
            Ok(json!({ "at": r.get::<_, i64>(0)?, "app": r.get::<_, String>(1)?, "provider": r.get::<_, String>(2)?,
                       "method": r.get::<_, String>(3)?, "permission": r.get::<_, String>(4)?,
                       "scope": r.get::<_, String>(5)?, "decision": r.get::<_, String>(6)?,
                       "waited": r.get::<_, i64>(7)?, "id": r.get::<_, i64>(8)? }))
        })?;
        rows.collect()
    }
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub app: String,
    pub provider: String,
    pub method: String,
    pub permission: String,
    pub title: String,
    pub scope: String,
}

/// A call standing on a question. Several can stand on one, each with its own
/// method and its own wait.
struct Waiter {
    ask: Ask,
    asked: i64,
    reply: Sender<bool>,
}

struct Pending {
    id: u64,
    ask: Ask,
    waiters: Vec<Waiter>,
}

/// Who is told of changes: Settings sees everything, an app (`for_app`) only
/// its settings and the desktop's.
struct Watcher {
    out: UnixStream,
    for_app: Option<String>,
}

struct Inner {
    dir: PathBuf,
    /// Opened when needed, each on its own: a broken one costs only what needs
    /// it, says why, and works again once it is fixed.
    db: Option<Db>,
    settings: Option<Store>,
    catalog: Option<(Instant, Vec<Tab>)>,
    pending: Vec<Pending>,
    next_id: u64,
    watchers: Vec<Watcher>,
    surface_started: Option<Instant>,
}

impl Inner {
    fn new(dir: PathBuf) -> Self {
        Self { dir, db: None, settings: None, catalog: None, pending: Vec::new(), next_id: 0, watchers: Vec::new(), surface_started: None }
    }

    fn db(&mut self) -> anyhow::Result<&Db> {
        if self.db.is_none() {
            self.db = Some(Db::open(&self.dir.join("permissions.db")).context("permissions.db")?);
        }
        self.db.as_ref().context("permissions.db")
    }

    fn settings(&mut self) -> anyhow::Result<&Store> {
        if self.settings.is_none() {
            self.settings = Some(Store::open(&self.dir.join("settings.db")).context("settings.db")?);
        }
        self.settings.as_ref().context("settings.db")
    }

    /// A trace that cannot be kept stops no call: what stops one says so itself.
    fn trace(&mut self, ask: &Ask, how: &str) {
        self.trace_waited(ask, how, 0);
    }

    fn trace_waited(&mut self, ask: &Ask, how: &str, waited: i64) {
        match self.db() {
            Ok(db) => db.trace_waited(ask, how, waited),
            Err(e) => log::debug!("{e:#}"),
        }
    }

    fn tabs(&mut self) -> Vec<Tab> {
        match &self.catalog {
            Some((at, tabs)) if at.elapsed() < CATALOG_FOR => tabs.clone(),
            _ => {
                let tabs = settings::catalog();
                self.catalog = Some((Instant::now(), tabs.clone()));
                tabs
            }
        }
    }

    /// Whichever store is broken is empty here and named, not the whole answer lost.
    fn state(&mut self) -> Value {
        let tabs = self.tabs();
        let pending: Vec<Value> = self
            .pending
            .iter()
            .map(|p| json!({ "id": p.id, "app": p.ask.app, "provider": p.ask.provider, "permission": p.ask.permission,
                             "title": p.ask.title, "scope": p.ask.scope }))
            .collect();
        let mut state = json!({ "pending": pending, "grants": [], "trace": [], "settings": [] });
        match self.db().and_then(|db| Ok((db.grants()?, db.recent(None)?))) {
            Ok((grants, trace)) => {
                state["grants"] = grants.into();
                state["trace"] = trace.into();
            }
            Err(e) => state["permissions_error"] = format!("{e:#}").into(),
        }
        match self.settings().and_then(|s| Ok(s.described(&tabs)?)) {
            Ok(described) => state["settings"] = described.into(),
            Err(e) => state["settings_error"] = format!("{e:#}").into(),
        }
        state
    }

    /// Without its store an app still runs, on what its schema says.
    fn settings_of(&mut self, app: &str) -> Value {
        let tabs = self.tabs();
        match self.settings().and_then(|s| Ok((s.values(&tabs, app)?, s.values(&tabs, settings::GLOBAL)?))) {
            Ok((own, global)) => json!({ "own": own, "global": global }),
            Err(e) => json!({ "own": settings::defaults(&tabs, app), "global": settings::defaults(&tabs, settings::GLOBAL),
                              "settings_error": format!("{e:#}") }),
        }
    }

    /// Tells whoever draws; a closed one just leaves the list.
    fn publish(&mut self) {
        let everything = format!("{}\n", self.state());
        let mut watchers = std::mem::take(&mut self.watchers);
        watchers.retain_mut(|w| {
            let line = match &w.for_app {
                None => everything.clone(),
                Some(app) => format!("{}\n", self.settings_of(app)),
            };
            w.out.write_all(line.as_bytes()).is_ok()
        });
        self.watchers = watchers;
    }

    fn settle(&mut self, id: u64, allow: bool, how: &str) -> bool {
        let Some(at) = self.pending.iter().position(|p| p.id == id) else { return false };
        let p = self.pending.remove(at);
        for w in p.waiters {
            self.trace_waited(&w.ask, how, (now() - w.asked).max(0));
            let _ = w.reply.send(allow);
        }
        true
    }

    /// What draws the request is Settings, a system app, started if not there.
    /// `false` when no one can show it: the call is denied, not left waiting.
    fn surface(&mut self) -> bool {
        if self.watchers.iter().any(|w| w.for_app.is_none()) {
            return true;
        }
        if self.surface_started.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return true;
        }
        let Some(app) = Project::installed().into_iter().find(|p| p.name == "settings" && p.trust == Trust::System) else {
            log::warn!("broker: no system app named 'settings' to show permission requests");
            return false;
        };
        let started = std::env::current_exe().and_then(|exe| {
            let mut c = Command::new(exe);
            c.arg("run").arg(&app.root).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            {
                use std::os::unix::process::CommandExt;
                c.process_group(0);
            }
            c.spawn().map(drop)
        });
        if let Err(e) = started {
            log::warn!("broker: cannot start settings: {e}");
            return false;
        }
        self.surface_started = Some(Instant::now());
        true
    }
}

/// Only a confined app is asked about. The others have no containment to
/// protect (docs/adr/0024), and what they did is still in the trace.
/// An app that is not installed counts as confined.
fn confined(app: &str) -> bool {
    Project::installed().into_iter().find(|p| p.name == app).is_none_or(|p| p.trust == Trust::Confined)
}

fn check(broker: &Mutex<Inner>, ask: Ask) -> anyhow::Result<bool> {
    let refused = |b: &Mutex<Inner>, why: &str| {
        b.lock().unwrap().trace(&ask, why);
        false
    };
    if !well_formed(&ask.scope) || ask.app.is_empty() || ask.provider.is_empty() || ask.permission.is_empty() {
        return Ok(refused(broker, "malformed"));
    }
    if !confined(&ask.app) {
        broker.lock().unwrap().trace(&ask, "trusted");
        return Ok(true);
    }
    let (tx, rx) = bounded(1);
    let id = {
        let mut b = broker.lock().unwrap();
        if let Some(allow) = b.db()?.lookup(&ask.app, &ask.provider, &ask.permission, &ask.scope)? {
            b.trace(&ask, if allow { "allowed" } else { "denied" });
            b.publish();
            return Ok(allow);
        }
        // The same question from a window and its widget is one question.
        let same = |p: &&mut Pending| p.ask.app == ask.app && p.ask.provider == ask.provider && p.ask.permission == ask.permission && p.ask.scope == ask.scope;
        if let Some(p) = b.pending.iter_mut().find(|p| same(p)) {
            p.waiters.push(Waiter { ask: ask.clone(), asked: now(), reply: tx });
            p.id
        } else {
            if b.pending.iter().filter(|p| p.ask.app == ask.app).count() >= MAX_PENDING_PER_APP {
                b.trace(&ask, "too many requests");
                return Ok(false);
            }
            // Finds out about a Settings that has gone before relying on it.
            b.publish();
            if !b.surface() {
                b.trace(&ask, "nothing to ask with");
                return Ok(false);
            }
            b.next_id += 1;
            let id = b.next_id;
            let first = Waiter { ask: ask.clone(), asked: now(), reply: tx };
            b.pending.push(Pending { id, ask: ask.clone(), waiters: vec![first] });
            b.publish();
            id
        }
    };
    match rx.recv_timeout(ANSWER_WITHIN) {
        Ok(allow) => Ok(allow),
        Err(_) => {
            let mut b = broker.lock().unwrap();
            b.settle(id, false, "unanswered");
            b.publish();
            Ok(false)
        }
    }
}

fn answer(broker: &Mutex<Inner>, req: &Value, conn: &UnixStream) -> anyhow::Result<Option<Value>> {
    let text = |k: &str| req[k].as_str().unwrap_or_default();
    Ok(Some(match text("op") {
        "check" => json!({ "allow": check(broker, serde_json::from_value(req.clone())?)? }),
        // What the user chose in the system's own picker (see files.pick).
        "grant" => {
            let ask = Ask {
                app: text("app").into(),
                provider: text("provider").into(),
                method: "pick".into(),
                permission: text("permission").into(),
                scope: text("scope").into(),
                ..Default::default()
            };
            anyhow::ensure!(well_formed(&ask.scope) && !ask.scope.is_empty(), "a grant needs a resolved scope");
            anyhow::ensure!(!ask.provider.is_empty(), "a grant needs a provider");
            let mut b = broker.lock().unwrap();
            b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, true)?;
            b.trace(&ask, "picked");
            b.publish();
            json!({ "ok": true })
        }
        "state" => broker.lock().unwrap().state(),
        "trace" => {
            let mut b = broker.lock().unwrap();
            let waiting: Vec<Value> = (b.pending.iter().flat_map(|p| &p.waiters))
                .filter(|w| w.ask.app == text("app"))
                .map(|w| json!({ "provider": w.ask.provider, "method": w.ask.method, "permission": w.ask.permission,
                                 "scope": w.ask.scope, "asked": w.asked }))
                .collect();
            json!({ "trace": b.db()?.recent(Some(text("app")))?, "waiting": waiting })
        }
        "watch" => {
            let mut b = broker.lock().unwrap();
            let mut out = conn.try_clone()?;
            out.set_write_timeout(Some(WATCHER_STUCK))?;
            writeln!(out, "{}", b.state())?;
            b.watchers.push(Watcher { out, for_app: None });
            return Ok(None);
        }
        "settings-watch" => {
            let mut b = broker.lock().unwrap();
            let mut out = conn.try_clone()?;
            out.set_write_timeout(Some(WATCHER_STUCK))?;
            let app = text("app").to_string();
            writeln!(out, "{}", b.settings_of(&app))?;
            b.watchers.push(Watcher { out, for_app: Some(app) });
            return Ok(None);
        }
        "settings-set" => {
            let mut b = broker.lock().unwrap();
            let tabs = b.tabs();
            let layer = req["layer"].as_str().unwrap_or("user");
            b.settings()?.set(&tabs, text("space"), text("key"), layer, &req["value"])?;
            b.publish();
            json!({ "ok": true })
        }
        "settings-reset" => {
            let mut b = broker.lock().unwrap();
            let tabs = b.tabs();
            let layer = req["layer"].as_str().unwrap_or("user");
            b.settings()?.reset(&tabs, text("space"), text("key"), layer)?;
            b.publish();
            json!({ "ok": true })
        }
        "decide" => {
            let id = req["id"].as_u64().context("missing id")?;
            let mut b = broker.lock().unwrap();
            let ask = b.pending.iter().find(|p| p.id == id).map(|p| p.ask.clone());
            let ask = ask.context("no such request")?;
            let (allow, how) = match text("decision") {
                "once" => (true, "allowed once"),
                "always" => {
                    b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, true)?;
                    (true, "allowed always")
                }
                "deny" => {
                    b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, false)?;
                    (false, "denied by the user")
                }
                other => anyhow::bail!("unknown decision '{other}'"),
            };
            b.settle(id, allow, how);
            b.publish();
            json!({ "ok": true })
        }
        "revoke" => {
            let mut b = broker.lock().unwrap();
            let n = b.db()?.revoke(text("app"), text("provider"), text("permission"), req["scope"].as_str())?;
            b.publish();
            json!({ "ok": n > 0 })
        }
        // What is saved, without asking: how a gate learns a subscription lost its grant.
        "decided" => {
            let saved = if confined(text("app")) {
                broker.lock().unwrap().db()?.lookup(text("app"), text("provider"), text("permission"), text("scope"))?
            } else {
                None
            };
            json!({ "allow": saved })
        }
        // A call a gate turned away before it could ask: only the trace hears of it.
        "refused" => {
            let ask: Ask = serde_json::from_value(req.clone())?;
            let mut b = broker.lock().unwrap();
            b.trace(&ask, text("why"));
            b.publish();
            json!({ "ok": true })
        }
        other => anyhow::bail!("unknown op '{other}'"),
    }))
}

fn serve_conn(broker: Arc<Mutex<Inner>>, conn: UnixStream) {
    let mut line = String::new();
    let Ok(clone) = conn.try_clone() else { return };
    if BufReader::new(clone).take(MAX_REQUEST).read_line(&mut line).is_err() {
        return;
    }
    let reply = serde_json::from_str::<Value>(&line)
        .map_err(anyhow::Error::from)
        .and_then(|req| answer(&broker, &req, &conn));
    let reply = match reply {
        Ok(None) => return,
        Ok(Some(v)) => v,
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let mut out = &conn;
    let _ = writeln!(out, "{reply}");
}

/// `tessela broker`. Exits quietly if another one holds the lock.
pub fn run() -> anyhow::Result<()> {
    let dir = tessela_runtime();
    std::fs::create_dir_all(&dir)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let lock = std::fs::File::create(dir.join("broker.lock"))?;
    // SAFETY: a valid descriptor, kept open for the life of the process.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let mut inner = Inner::new(state_dir());
    if let Err(e) = inner.db() {
        log::error!("{e:#}");
    }
    if let Err(e) = inner.settings() {
        log::error!("{e:#}");
    }
    let path = socket();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| path.display().to_string())?;
    log::info!("broker: listening on {}", path.display());
    let broker = Arc::new(Mutex::new(inner));
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let broker = broker.clone();
        std::thread::Builder::new().name("broker-conn".into()).spawn(move || serve_conn(broker, conn))?;
    }
    drop(lock);
    Ok(())
}

/// Its own: holding the stderr of whoever asked would keep their pipe open for as long as it lives.
fn log_file() -> Stdio {
    let dir = tessela_runtime();
    let file = std::fs::create_dir_all(&dir).and_then(|_| std::fs::File::options().create(true).append(true).open(dir.join("broker.log")));
    file.map_or_else(|_| Stdio::null(), Stdio::from)
}

/// The end of the log, for whoever started a broker that did not stay.
fn log_tail() -> String {
    let log = std::fs::read(tessela_runtime().join("broker.log")).unwrap_or_default();
    String::from_utf8_lossy(&log[log.len().saturating_sub(300)..]).trim().to_string()
}

/// A connection to the broker, starting it if nobody listens.
pub fn connect() -> std::io::Result<UnixStream> {
    if let Ok(c) = UnixStream::connect(socket()) {
        return Ok(c);
    }
    let mut c = Command::new(std::env::current_exe()?);
    // Not on behalf of the app that happened to ask first.
    c.arg("broker").env_remove("TESSELA_APP").stdin(Stdio::null()).stdout(Stdio::null()).stderr(log_file());
    {
        use std::os::unix::process::CommandExt;
        // It outlives whoever asked.
        c.process_group(0);
    }
    let mut started = c.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match UnixStream::connect(socket()) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() > deadline => return Err(e),
            // Quietly means that another one holds the lock and is about to listen.
            Err(_) if matches!(started.try_wait(), Ok(Some(status)) if !status.success()) => {
                return Err(std::io::Error::other(format!("it did not start: {}", log_tail())));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

pub fn request(req: &Value) -> Result<Value, String> {
    exchange(connect().map_err(|e| format!("broker: {e}"))?, req)
}

fn exchange(mut conn: UnixStream, req: &Value) -> Result<Value, String> {
    writeln!(conn, "{req}").map_err(|e| format!("broker: {e}"))?;
    let mut line = String::new();
    BufReader::new(conn).take(16 << 20).read_line(&mut line).map_err(|e| format!("broker: {e}"))?;
    if line.is_empty() {
        return Err("broker: it closed the connection without answering".into());
    }
    let v: Value = serde_json::from_str(&line).map_err(|e| format!("broker: {e}"))?;
    match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(v),
    }
}

/// What the broker decided for `app` and who still waits on it. `None` when no
/// broker is running: looking does not start one.
pub fn trace_of(app: &str) -> Option<Value> {
    exchange(UnixStream::connect(socket()).ok()?, &json!({ "op": "trace", "app": app })).ok()
}

/// Keeps `on_state` told of what `req` watches, in a thread of its own. A broker
/// that goes away is started again by the next connection.
pub fn watching(req: Value, on_state: impl FnMut(Value) + Send + 'static) -> std::io::Result<()> {
    let mut on_state = on_state;
    std::thread::Builder::new().name("broker-watch".into()).spawn(move || {
        loop {
            let run = (|| -> std::io::Result<()> {
                let mut conn = connect()?;
                writeln!(conn, "{req}")?;
                for line in BufReader::new(conn).lines() {
                    match serde_json::from_str::<Value>(&line?) {
                        Ok(state) if state["error"].is_string() => log::warn!("broker: {}", state["error"]),
                        Ok(state) => on_state(state),
                        Err(_) => {}
                    }
                }
                Ok(())
            })();
            if let Err(e) = run {
                log::warn!("broker: {e}");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    })?;
    Ok(())
}

/// For a provider, before it acts. Blocks while the user decides; any failure
/// here is a no.
pub fn allowed(provider: &str, method: &str, permission: &str, title: &str, scope: &str) -> bool {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    let req = json!({ "op": "check", "app": app, "provider": provider, "method": method,
                      "permission": permission, "title": title, "scope": scope });
    match request(&req) {
        Ok(v) => v["allow"].as_bool().unwrap_or(false),
        Err(e) => {
            log::warn!("{e}: denying {permission} on {scope}");
            false
        }
    }
}

pub fn grant(provider: &str, permission: &str, scope: &str) -> Result<(), String> {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    request(&json!({ "op": "grant", "app": app, "provider": provider, "permission": permission, "scope": scope })).map(drop)
}

/// `tessela permissions`: the same questions, for a person or a script.
pub fn client(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut next = |what: &str| args.next().with_context(|| format!("expected {what}"));
    let cmd = next("list, trace, pending, decide or revoke")?;
    // A list that is empty only because its database is broken is not an answer.
    let state = || {
        let state = request(&json!({ "op": "state" })).map_err(anyhow::Error::msg)?;
        match state["permissions_error"].as_str() {
            Some(e) => Err(anyhow::anyhow!("{e}")),
            None => Ok(state),
        }
    };
    let print = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match cmd.as_str() {
        "list" => print(&state()?["grants"]),
        "trace" => print(&state()?["trace"]),
        "pending" => print(&request(&json!({ "op": "state" })).map_err(anyhow::Error::msg)?["pending"]),
        "decide" => {
            let id: u64 = next("a request id")?.parse()?;
            let decision = next("once, always or deny")?;
            print(&request(&json!({ "op": "decide", "id": id, "decision": decision })).map_err(anyhow::Error::msg)?);
        }
        "revoke" => {
            let (app, provider, permission) = (next("an app")?, next("a provider")?, next("a permission")?);
            let mut ask = json!({ "op": "revoke", "app": app, "provider": provider, "permission": permission });
            if let Ok(scope) = next("a scope") {
                ask["scope"] = scope.into();
            }
            let reply = request(&ask).map_err(anyhow::Error::msg)?;
            print(&reply);
            anyhow::ensure!(reply["ok"] == true, "nothing to revoke");
        }
        other => anyhow::bail!("unknown command '{other}'"),
    }
    Ok(())
}

/// `tessela settings`: `list`, `set SPACE KEY JSON [--system]`, `reset SPACE KEY [--system]`.
pub fn settings_client(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut args: Vec<String> = args.collect();
    let layer = if args.iter().any(|a| a == "--system") { "system" } else { "user" };
    args.retain(|a| a != "--system");
    let arg = |i: usize| args.get(i).map(String::as_str).context("expected: list | set SPACE KEY JSON | reset SPACE KEY");
    let change = |op: &str, value: Value| {
        request(&json!({ "op": op, "space": arg(1)?, "key": arg(2)?, "value": value, "layer": layer })).map_err(anyhow::Error::msg)
    };
    match arg(0)? {
        "list" => {
            let state = request(&json!({ "op": "state" })).map_err(anyhow::Error::msg)?;
            if let Some(e) = state["settings_error"].as_str() {
                anyhow::bail!("{e}");
            }
            println!("{}", serde_json::to_string_pretty(&state["settings"])?);
        }
        "set" => drop(change("settings-set", serde_json::from_str(arg(3)?).context("the value is JSON: true, 3, \"dark\"")?)?),
        "reset" => drop(change("settings-reset", Value::Null)?),
        other => anyhow::bail!("unknown command '{other}'"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let path = std::env::temp_dir().join(format!("tessela-perm-{}-{:?}.db", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap()
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tessela-broker-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_broken_store_costs_only_what_needs_it_and_says_why() {
        let dir = self::dir("broken-settings");
        std::fs::write(dir.join("settings.db"), [7u8; 8192]).unwrap();
        let mut b = Inner::new(dir.clone());
        b.db().unwrap().save("files", "files", "files.read", "/x", true).unwrap();
        assert_eq!(b.db().unwrap().lookup("files", "files", "files.read", "/x").unwrap(), Some(true));
        let state = b.state();
        assert_eq!(state["grants"].as_array().unwrap().len(), 1);
        assert!(state["settings_error"].as_str().unwrap().starts_with("settings.db"));
        assert!(state["permissions_error"].is_null());
        assert!(b.settings_of("files")["settings_error"].is_string());
        // Fixed, it works without a new broker.
        std::fs::remove_file(dir.join("settings.db")).unwrap();
        assert!(b.state()["settings_error"].is_null());

        let dir = self::dir("broken-permissions");
        std::fs::write(dir.join("permissions.db"), [7u8; 8192]).unwrap();
        let mut b = Inner::new(dir);
        assert!(format!("{:#}", b.db().err().unwrap()).contains("not a database"));
        let state = b.state();
        assert!(state["permissions_error"].as_str().unwrap().starts_with("permissions.db"));
        assert!(state["settings_error"].is_null());
        assert!(b.settings().is_ok());
    }

    #[test]
    fn a_grant_covers_what_is_below_it_and_nothing_beside_it() {
        assert!(covers("/home/a", "/home/a"));
        assert!(covers("/home/a", "/home/a/docs/x"));
        assert!(!covers("/home/a", "/home/ab"));
        assert!(!covers("/home/a", "/home"));
        assert!(covers("", ""));
        assert!(!covers("", "/home"), "an unscoped grant is not a grant on every path");
        assert!(!well_formed("/home/a/../b"));
        assert!(!well_formed("./a"));
        assert!(well_formed("/home/a"));
    }

    #[test]
    fn the_nearest_decision_wins_and_apps_do_not_share() {
        let d = db();
        d.save("app", "files", "files.read", "/home/a", false).unwrap();
        d.save("app", "files", "files.read", "/home/a/picked", true).unwrap();
        assert_eq!(d.lookup("app", "files", "files.read", "/home/a/x").unwrap(), Some(false));
        assert_eq!(d.lookup("app", "files", "files.read", "/home/a/picked/x").unwrap(), Some(true));
        assert_eq!(d.lookup("app", "files", "files.read", "/home").unwrap(), None);
        assert_eq!(d.lookup("other", "files", "files.read", "/home/a/picked").unwrap(), None);
        assert_eq!(d.lookup("app", "files", "files.write", "/home/a/picked").unwrap(), None);
    }

    #[test]
    fn a_provider_gets_nothing_from_another_using_the_same_name() {
        let d = db();
        d.save("app", "files", "files.read", "/x", true).unwrap();
        assert_eq!(d.lookup("app", "mine", "files.read", "/x").unwrap(), None);
        d.save("app", "mine", "files.read", "/x", false).unwrap();
        assert_eq!(d.lookup("app", "files", "files.read", "/x").unwrap(), Some(true), "nor can it undo one");
        assert_eq!(d.revoke("app", "mine", "files.read", Some("/x")).unwrap(), 1);
        assert_eq!(d.lookup("app", "files", "files.read", "/x").unwrap(), Some(true));
    }

    #[test]
    fn grants_saved_before_providers_had_any_stay_with_files() {
        let path = std::env::temp_dir().join(format!("tessela-perm-before-providers-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE grants (app TEXT NOT NULL, permission TEXT NOT NULL, scope TEXT NOT NULL,
                allow INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (app, permission, scope));
             INSERT INTO grants VALUES ('app', 'files.read', '/x', 1, 5);",
        )
        .unwrap();
        drop(old);
        for _ in 0..2 {
            let d = Db::open(&path).unwrap();
            assert_eq!(d.lookup("app", "files", "files.read", "/x/y").unwrap(), Some(true));
            assert_eq!(d.lookup("app", "mine", "files.read", "/x/y").unwrap(), None);
            assert_eq!(d.grants().unwrap()[0]["provider"], "files");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn revoking_asks_again() {
        let d = db();
        d.save("app", "files", "files.read", "/x", true).unwrap();
        assert_eq!(d.lookup("app", "files", "files.read", "/x/y").unwrap(), Some(true));
        assert_eq!(d.revoke("app", "files", "files.read", Some("/x")).unwrap(), 1);
        assert_eq!(d.lookup("app", "files", "files.read", "/x/y").unwrap(), None);
    }

    #[test]
    fn revoking_without_a_scope_takes_all_of_them_and_only_those() {
        let d = db();
        d.save("app", "files", "files.read", "/x", true).unwrap();
        d.save("app", "files", "files.read", "/y", true).unwrap();
        d.save("app", "files", "files.launch", "/x", true).unwrap();
        d.save("app", "notes", "files.read", "/x", true).unwrap();
        assert_eq!(d.revoke("app", "files", "files.read", Some("")).unwrap(), 0);
        assert_eq!(d.revoke("app", "files", "files.read", None).unwrap(), 2);
        assert_eq!(d.lookup("app", "files", "files.read", "/y").unwrap(), None);
        assert_eq!(d.lookup("app", "files", "files.launch", "/x").unwrap(), Some(true));
        assert_eq!(d.lookup("app", "notes", "files.read", "/x").unwrap(), Some(true));
    }

    #[test]
    fn a_decision_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("tessela-perm-restart-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap().save("app", "files", "files.read", "/x", true).unwrap();
        assert_eq!(Db::open(&path).unwrap().lookup("app", "files", "files.read", "/x").unwrap(), Some(true));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_trace_keeps_who_asked_what_and_the_answer() {
        let d = db();
        let ask = Ask { app: "files".into(), provider: "files".into(), method: "list".into(), permission: "files.read".into(), scope: "/x".into(), ..Default::default() };
        d.trace(&ask, "denied");
        let t = d.recent(None).unwrap();
        assert_eq!(t[0]["app"], "files");
        assert_eq!(t[0]["method"], "list");
        assert_eq!(t[0]["decision"], "denied");
        assert_eq!(t[0]["waited"], 0);
    }

    #[test]
    fn a_database_from_before_waited_is_kept_and_grows_the_column() {
        let path = std::env::temp_dir().join(format!("tessela-perm-old-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE trace (
                    id INTEGER PRIMARY KEY, at INTEGER NOT NULL, app TEXT NOT NULL,
                    provider TEXT NOT NULL, method TEXT NOT NULL, permission TEXT NOT NULL,
                    scope TEXT NOT NULL, decision TEXT NOT NULL);
                 INSERT INTO trace (at, app, provider, method, permission, scope, decision)
                    VALUES (1, 'files', 'files', 'list', 'files.read', '/x', 'denied');",
            )
            .unwrap();
        let d = Db::open(&path).unwrap();
        let ask = Ask { app: "files".into(), provider: "files".into(), method: "open".into(), ..Default::default() };
        d.trace_waited(&ask, "allowed once", 1200);
        let t = d.recent(None).unwrap();
        assert_eq!((&t[0]["method"], &t[0]["waited"]), (&json!("open"), &json!(1200)));
        assert_eq!((&t[1]["decision"], &t[1]["waited"]), (&json!("denied"), &json!(0)));
        drop(d);
        assert_eq!(Db::open(&path).unwrap().recent(None).unwrap().len(), 2, "opening twice migrates once");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn one_app_is_asked_about_without_the_others() {
        let d = db();
        let ask = |app: &str| Ask { app: app.into(), provider: "files".into(), method: "list".into(), ..Default::default() };
        d.trace(&ask("files"), "allowed");
        d.trace(&ask("other"), "denied");
        let t = d.recent(Some("files")).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0]["decision"], "allowed");
        assert_eq!(d.recent(None).unwrap().len(), 2);
    }

    #[test]
    fn every_call_on_one_question_leaves_its_own_row_and_its_own_wait() {
        let mut inner = Inner::new(self::dir("every-call"));
        let ask = |method: &str| Ask { app: "files".into(), provider: "files".into(), method: method.into(), permission: "files.read".into(), scope: "/x".into(), ..Default::default() };
        let (first, second) = (bounded(1), bounded(1));
        let waiters = vec![
            Waiter { ask: ask("list"), asked: now() - 5000, reply: first.0 },
            Waiter { ask: ask("open"), asked: now() - 1000, reply: second.0 },
        ];
        inner.pending.push(Pending { id: 1, ask: ask("list"), waiters });
        assert!(inner.settle(1, true, "allowed once"));
        assert!(first.1.try_recv().unwrap() && second.1.try_recv().unwrap());
        let t = inner.db().unwrap().recent(None).unwrap();
        assert_eq!(t.len(), 2);
        let row = |m: &str| t.iter().find(|r| r["method"] == m).unwrap();
        assert!(row("list")["waited"].as_i64().unwrap() >= 5000);
        let open = row("open")["waited"].as_i64().unwrap();
        assert!((1000..5000).contains(&open));
    }
}

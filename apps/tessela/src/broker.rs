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
//! Who may ask. Every request carries a token, read from a file only processes
//! outside a sandbox can read (confine.rs): it is made anew each time a broker
//! starts, and without it nothing is answered, so a confined process cannot claim
//! to be `settings` or send a `decide`, whichever its kernel. It proves that much.
//! Among the processes outside, the identity of a caller is still what it says it
//! is: they are all of this user, and could rewrite `permissions.db` as well.
//!
//! Line JSON, one request per connection except `watch`:
//! `{"op":"check","app","provider","method","permission","title","scope"}`,
//! `{"op":"grant","app","provider","permission","scope"}`, `{"op":"state"}`,
//! `{"op":"trace","app"}`,
//! `{"op":"watch","wayland","x11"}`, `{"op":"decide","id","decision":"once|always|deny"}`,
//! `{"op":"revoke","app","provider","permission","scope"}` (no scope: in all of them),
//! `{"op":"decided","app","provider","permission","scope"}`,
//! `{"op":"refused","app","provider","method","permission","scope","why"}`,
//! `{"op":"settings-watch","app"}`, `{"op":"settings-set","space","key","value","layer"}`,
//! `{"op":"settings-reset","space","key","layer"}`.
//! A connection stays open until its answer: closing it, or only its sending
//! half, withdraws the question.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::project::{hidden, BrokenManifest, Project, Trust};
use crate::settings::{self, Store, Tab};
use tessela_dbus::origin::Origin;

const MAX_REQUEST: u64 = 64 << 10;
/// What a client reads of an answer, and what the state may take of that.
const MAX_REPLY: u64 = 16 << 20;
const MAX_STATE: usize = 8 << 20;
/// No path is longer. A longer scope is refused, not cut: cut, it would name
/// something above what was asked for, and could fall under a grant it should not.
const MAX_SCOPE: usize = 4096;
const MAX_FIELD: usize = 256;
/// Unanswered, a call is denied and nothing is saved: it will ask again.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);
/// One app cannot bury the user in requests.
const MAX_PENDING_PER_APP: usize = 8;
/// Those waiting on them, who joined one included: each is a thread and a socket here.
const MAX_WAITERS_PER_APP: usize = 16;
/// How often someone waiting for the user is checked to be still there.
const STILL_THERE_EVERY: Duration = Duration::from_millis(200);
/// Whatever the descriptors allow, up to this.
const MAX_CONNECTIONS: usize = 512;
/// To say what it wants; one that says nothing is not worth a thread.
const READ_WITHIN: Duration = Duration::from_secs(5);
const TRACE_KEPT: i64 = 2000;
const TRACE_SHOWN: i64 = 200;
/// How long the installed apps' settings schemas are taken as read.
const CATALOG_FOR: Duration = Duration::from_secs(5);
/// Broken manifests shown at a time.
const MAX_MANIFESTS: usize = 20;
/// Who takes longer than this to read what it is sent is dropped.
const WRITE_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 5000 });
/// Changes closer than this reach the watchers together.
const PUBLISH_EVERY: Duration = Duration::from_millis(50);
/// How long a Settings started is given to show up, before another is.
const SURFACE_STARTS_WITHIN: Duration = Duration::from_secs(10);
/// A client's patience with anything but the user.
const REPLY_WITHIN: Duration = Duration::from_secs(10);
/// How soon a broken store that was fixed by hand is noticed.
const BROKEN_STORE_TRIED_EVERY: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 3000 });

pub(crate) fn tessela_runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("tessela")
}

/// Its own folder, and not what that sits in: the session's runtime folder being
/// gone means the session ended, and it is not for a broker to bring it back.
pub(crate) fn make_runtime() -> std::io::Result<PathBuf> {
    let dir = tessela_runtime();
    match std::fs::create_dir(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(dir),
    }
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

fn fits(a: &Ask) -> bool {
    a.scope.len() <= MAX_SCOPE && [&a.app, &a.provider, &a.method, &a.permission, &a.title, &a.wayland, &a.x11].iter().all(|f| f.len() <= MAX_FIELD)
}

/// A scope or a method is whatever the guest passed. The user decides on what
/// they read, so what does not draw is written out rather than dropped: the
/// grant stays on the real name, and that name looks as odd as it is.
fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// The same, shortened to where it can be written down.
fn clipped(a: &Ask) -> Ask {
    let clip = |text: &str, max: usize| {
        let mut end = text.len().min(max);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_string()
    };
    Ask {
        app: clip(&a.app, MAX_FIELD),
        provider: clip(&a.provider, MAX_FIELD),
        method: clip(&a.method, MAX_FIELD),
        permission: clip(&a.permission, MAX_FIELD),
        title: clip(&a.title, MAX_FIELD),
        scope: clip(&a.scope, MAX_SCOPE),
        ..Ask::default()
    }
}

/// What must arrive, whatever piled up. The part least needed goes first, and it
/// is said that something went.
fn fit(mut state: Value) -> Value {
    for part in ["trace", "titles", "left_behind", "secrets", "grants", "settings"] {
        if state.to_string().len() <= MAX_STATE {
            break;
        }
        let Some(left) = state.get(part) else { continue };
        log::warn!("broker: the state is too large, leaving out {part}");
        state[part] = if left.is_object() { json!({}) } else { json!([]) };
        state["truncated"] = true.into();
    }
    state
}

/// What the installed apps declare, from one walk over them.
#[derive(Default)]
struct Catalog {
    tabs: Vec<Tab>,
    titles: Value,
    /// To tell what was left by an app that is gone.
    apps: HashSet<String>,
    /// Manifests that would not load: to a person, an app that is just not there.
    broken: Vec<BrokenManifest>,
}

impl Catalog {
    fn of(apps: &[Project], broken: Vec<BrokenManifest>) -> Self {
        Self { tabs: settings::tabs_of(apps), titles: titles_of(apps), apps: apps.iter().map(|p| p.name.clone()).collect(), broken }
    }

    /// A bounded part of the state: Settings has a banner to fit them in.
    fn manifests(&self) -> Value {
        let clipped = |error: &str| error.chars().take(MAX_FIELD).collect::<String>();
        self.broken.iter().take(MAX_MANIFESTS).map(|b| json!({ "path": b.path.display().to_string(), "error": clipped(&b.error) })).collect()
    }
}

/// What each permission is called, once per provider, because grants repeat
/// them and outlive who asked: a row looks its title up and may find none. An
/// app's own provider goes under `app/provider`, since two apps may give the
/// same name to theirs and neither gets to title the other's grants.
fn titles_of(apps: &[Project]) -> Value {
    let mut all = serde_json::Map::new();
    for (provider, titles) in crate::providers::TITLES {
        all.insert(provider.to_string(), titles.iter().copied().collect());
    }
    for p in apps {
        if let Some(provider) = &p.provider {
            let titles = provider.permissions.iter().map(|(id, permission)| (id.as_str(), permission.title.as_str()));
            all.insert(format!("{}/{}", p.name, provider.name), titles.collect());
        }
    }
    all.into()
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
                scope TEXT NOT NULL, decision TEXT NOT NULL, waited INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS secrets (
                owner TEXT NOT NULL, name TEXT NOT NULL, created INTEGER NOT NULL,
                used INTEGER, used_by TEXT,
                PRIMARY KEY (owner, name));",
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

    /// Saved again keeps when it was first, and when it was last read.
    fn secret_saved(&self, owner: &str, name: &str) -> rusqlite::Result<()> {
        self.0.execute("INSERT INTO secrets (owner, name, created) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![owner, name, now()])?;
        Ok(())
    }

    /// A secret read that was saved before the index: it joins it now.
    fn secret_used(&self, owner: &str, name: &str, by: &str) -> rusqlite::Result<()> {
        self.secret_saved(owner, name)?;
        self.0.execute("UPDATE secrets SET used = ?3, used_by = ?4 WHERE owner = ?1 AND name = ?2", params![owner, name, now(), by])?;
        Ok(())
    }

    /// With it go the grants other apps had on it: one saved anew is asked about anew.
    fn secret_forgotten(&self, owner: &str, name: &str) -> rusqlite::Result<()> {
        self.0.execute("DELETE FROM secrets WHERE owner = ?1 AND name = ?2", params![owner, name])?;
        self.0.execute(
            "DELETE FROM grants WHERE provider = 'secrets' AND permission = ?1 AND scope = ?2",
            params![crate::providers::secrets::OTHER, format!("{owner}/{name}")],
        )?;
        Ok(())
    }

    fn secrets(&self) -> rusqlite::Result<Vec<Value>> {
        let mut q = self.0.prepare_cached("SELECT owner, name, created, used, used_by FROM secrets ORDER BY owner, name")?;
        let rows = q.query_map([], |r| {
            Ok(json!({ "owner": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "created": r.get::<_, i64>(2)?,
                       "used": r.get::<_, Option<i64>>(3)?, "used_by": r.get::<_, Option<String>>(4)? }))
        })?;
        rows.collect()
    }

    fn grants(&self) -> rusqlite::Result<Vec<Value>> {
        let mut q = self.0.prepare_cached("SELECT app, provider, permission, scope, allow, at FROM grants ORDER BY app, provider, permission, scope")?;
        let rows = q.query_map([], |r| {
            let scope = r.get::<_, String>(3)?;
            let mut grant = json!({ "app": r.get::<_, String>(0)?, "provider": r.get::<_, String>(1)?, "permission": r.get::<_, String>(2)?,
                                    "scope": scope, "allow": r.get::<_, bool>(4)?, "at": r.get::<_, i64>(5)? });
            // Forgetting it needs its real name, and most have only the one.
            if scope.chars().any(hidden) {
                grant["shown_scope"] = shown(&scope).into();
            }
            Ok(grant)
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
                       "method": shown(&r.get::<_, String>(3)?), "permission": r.get::<_, String>(4)?,
                       "scope": shown(&r.get::<_, String>(5)?), "decision": r.get::<_, String>(6)?,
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
    /// `WAYLAND_DISPLAY` and `DISPLAY` of who asks: where they are, the broker
    /// may have been started from a tty.
    pub wayland: String,
    pub x11: String,
}

/// Why a question came back no. All of them fail closed; they differ in what is
/// true to tell the person, who refused nothing in most of them, and in whether
/// asking again can change the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    /// A decision kept from before: it answers without asking.
    Kept,
    /// The person chose to deny, on this question.
    Person,
    /// Nobody answered in time. Nothing was kept: the next call asks again.
    Unanswered,
    /// There was no way to ask: no display, or no Settings to draw the question.
    NoPrompt,
    /// Not something that gets asked: malformed, too long, one too many.
    Refused,
    /// The broker could not be reached, or could not answer. It decided nothing.
    Broker,
}

impl Denial {
    fn code(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Person => "person",
            Self::Unanswered => "unanswered",
            Self::NoPrompt => "no-prompt",
            Self::Refused => "refused",
            Self::Broker => "broker",
        }
    }

    /// What a guest gets as the call's error, about `what` it needed. It starts
    /// with `denied`, as every refusal does, and the part up to the `:` is what an
    /// app reads (`@tessela/kit/lib/failure`). What went wrong with a broker stays
    /// in the log: a guest has no use for the paths of who decides for it.
    pub fn error(self, what: &str) -> String {
        format!("denied/{}: {what}", self.code())
    }

    /// The answer to a `check`. Only a plain yes passes. A no with no reason we
    /// know comes from a broker of another version, still up after an update.
    pub fn of_reply(reply: &Value) -> Verdict {
        if reply["allow"] == true {
            return Ok(());
        }
        Err(match reply["why"].as_str() {
            Some("kept") => Self::Kept,
            Some("person") => Self::Person,
            Some("unanswered") => Self::Unanswered,
            Some("no-prompt") => Self::NoPrompt,
            Some("broker") => Self::Broker,
            _ => Self::Refused,
        })
    }
}

pub type Verdict = Result<(), Denial>;

/// A call standing on a question. Several can stand on one, each with its own
/// method and its own wait.
struct Waiter {
    ask: Ask,
    asked: i64,
    reply: Sender<Verdict>,
}

struct Pending {
    id: u64,
    ask: Ask,
    waiters: Vec<Waiter>,
}

/// Who is told of changes: Settings sees everything, an app (`for_app`) only
/// its settings and the desktop's. Its own thread does the writing (`feed`), so
/// a slow one costs only itself; what it has not taken yet is replaced, since
/// only the last state matters.
struct Watcher {
    conn: Arc<UnixStream>,
    tx: Sender<Arc<str>>,
    rx: Receiver<Arc<str>>,
    for_app: Option<String>,
    /// Where it draws, for a Settings that says so (`drawn_on`).
    display: String,
}

impl Watcher {
    fn offer(&self, line: Arc<str>) {
        let _ = self.rx.try_recv();
        let _ = self.tx.try_send(line);
    }
}

/// What the connections share. One mutex keeps the stores and the requests, so
/// nothing slow happens under it: walking the installed apps has its own lock,
/// and watchers are written to by their own threads.
struct Broker {
    /// What a request must carry. Unset in tests of the rest of it.
    token: std::sync::OnceLock<String>,
    inner: Mutex<Inner>,
    catalog: Mutex<Option<(Instant, Arc<Catalog>)>>,
    changed: (Sender<()>, Receiver<()>),
}

impl Broker {
    fn new(dir: PathBuf) -> std::io::Result<Arc<Self>> {
        let broker = Arc::new(Self { token: Default::default(), inner: Mutex::new(Inner::new(dir)), catalog: Mutex::new(None), changed: bounded(1) });
        let publisher = broker.clone();
        std::thread::Builder::new().name("broker-publish".into()).spawn(move || {
            let mut told = Vec::new();
            loop {
                // Fixing a store is moving a file, and a manifest breaks with no
                // write to the broker: nothing tells us of either, and what
                // Settings says about them would stay after it stopped being true.
                let asked = match publisher.changed.1.recv_timeout(BROKEN_STORE_TRIED_EVERY) {
                    Ok(()) => true,
                    Err(RecvTimeoutError::Timeout) => publisher.inner.lock().unwrap().store_fixed(),
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if !asked && publisher.inner.lock().unwrap().watchers.is_empty() {
                    continue;
                }
                let catalog = publisher.catalog();
                if asked || catalog.broken != told {
                    told = catalog.broken.clone();
                    publisher.inner.lock().unwrap().tell_watchers(&catalog);
                    std::thread::sleep(PUBLISH_EVERY);
                }
            }
        })?;
        Ok(broker)
    }

    fn catalog(&self) -> Arc<Catalog> {
        let mut cached = self.catalog.lock().unwrap();
        match &*cached {
            Some((at, catalog)) if at.elapsed() < CATALOG_FOR => catalog.clone(),
            _ => {
                let (apps, broken) = Project::scan();
                let catalog = Arc::new(Catalog::of(&apps, broken));
                *cached = Some((Instant::now(), catalog.clone()));
                catalog
            }
        }
    }

    /// Never waits: the telling is the publisher's.
    fn publish(&self) {
        let _ = self.changed.0.try_send(());
    }
}

struct Inner {
    dir: PathBuf,
    /// Opened when needed, each on its own: a broken one costs only what needs
    /// it, says why, and works again once it is fixed.
    db: Option<Db>,
    settings: Option<Store>,
    /// As the watchers were last told.
    db_broken: bool,
    settings_broken: bool,
    pending: Vec<Pending>,
    next_id: u64,
    watchers: Vec<Watcher>,
    /// Display → when a Settings was last started for it.
    surfaces_started: HashMap<String, Instant>,
    /// `ANSWER_WITHIN`, but for a test that cannot wait that long.
    answer_within: Duration,
}

impl Inner {
    fn new(dir: PathBuf) -> Self {
        Self { dir, db: None, settings: None, db_broken: false, settings_broken: false, pending: Vec::new(), next_id: 0, watchers: Vec::new(), surfaces_started: HashMap::new(), answer_within: ANSWER_WITHIN }
    }

    fn store_fixed(&mut self) -> bool {
        (self.db_broken && self.db().is_ok()) || (self.settings_broken && self.settings().is_ok())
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
        match self.db() {
            Ok(db) => db.trace(ask, how),
            Err(e) => log::debug!("{e:#}"),
        }
    }

    fn trace_waited(&mut self, ask: &Ask, how: &str, waited: i64) {
        match self.db() {
            Ok(db) => db.trace_waited(ask, how, waited),
            Err(e) => log::debug!("{e:#}"),
        }
    }

    /// Whichever store is broken is empty here and named, not the whole answer lost.
    fn state(&mut self, catalog: &Catalog) -> Value {
        let pending: Vec<Value> = self
            .pending
            .iter()
            .map(|p| json!({ "id": p.id, "app": p.ask.app, "provider": p.ask.provider, "permission": p.ask.permission,
                             "title": p.ask.title, "scope": shown(&p.ask.scope) }))
            .collect();
        let mut state = json!({ "pending": pending, "grants": [], "trace": [], "titles": catalog.titles, "settings": [], "left_behind": [], "secrets": [] });
        match self.db().and_then(|db| Ok((db.grants()?, db.recent(None)?, db.secrets()?))) {
            Ok((mut grants, trace, mut secrets)) => {
                for g in &mut grants {
                    g["installed"] = catalog.apps.contains(g["app"].as_str().unwrap_or_default()).into();
                }
                for s in &mut secrets {
                    s["installed"] = catalog.apps.contains(s["owner"].as_str().unwrap_or_default()).into();
                }
                state["grants"] = grants.into();
                state["trace"] = trace.into();
                state["secrets"] = secrets.into();
            }
            Err(e) => {
                state["permissions_error"] = format!("{e:#}").into();
                state["permissions_file"] = self.dir.join("permissions.db").to_string_lossy().into();
            }
        }
        match self.settings().and_then(|s| Ok((s.described(&catalog.tabs)?, s.left_behind(&catalog.apps)?))) {
            Ok((described, left_behind)) => {
                state["settings"] = described.into();
                state["left_behind"] = left_behind.into();
            }
            Err(e) => {
                state["settings_error"] = format!("{e:#}").into();
                state["settings_file"] = self.dir.join("settings.db").to_string_lossy().into();
            }
        }
        self.db_broken = state["permissions_error"].is_string();
        self.settings_broken = state["settings_error"].is_string();
        if !catalog.broken.is_empty() {
            state["manifests"] = catalog.manifests();
        }
        fit(state)
    }

    /// Without its store an app still runs, on what its schema says.
    fn settings_of(&mut self, tabs: &[Tab], app: &str) -> Value {
        match self.settings().and_then(|s| Ok((s.values(tabs, app)?, s.values(tabs, settings::GLOBAL)?))) {
            Ok((own, global)) => json!({ "own": own, "global": global }),
            Err(e) => json!({ "own": settings::defaults(tabs, app), "global": settings::defaults(tabs, settings::GLOBAL),
                              "settings_error": format!("{e:#}") }),
        }
    }

    /// Tells whoever draws, by leaving it for the thread that writes to it.
    fn tell_watchers(&mut self, catalog: &Catalog) {
        if self.watchers.is_empty() {
            return;
        }
        let everything: Arc<str> = if self.watchers.iter().any(|w| w.for_app.is_none()) { format!("{}\n", self.state(catalog)).into() } else { "".into() };
        let watchers = std::mem::take(&mut self.watchers);
        for w in &watchers {
            w.offer(match &w.for_app {
                None => everything.clone(),
                Some(app) => format!("{}\n", self.settings_of(&catalog.tabs, app)).into(),
            });
        }
        self.watchers = watchers;
    }

    fn settle(&mut self, id: u64, verdict: Verdict, how: &str) -> bool {
        let Some(at) = self.pending.iter().position(|p| p.id == id) else { return false };
        let p = self.pending.remove(at);
        for w in p.waiters {
            self.trace_waited(&w.ask, how, (now() - w.asked).max(0));
            let _ = w.reply.send(verdict);
        }
        true
    }

    /// Someone who asked has left. With nobody else waiting, the question leaves
    /// too: it stops being shown, and no answer gets saved for no one.
    fn withdraw(&mut self, id: u64, who: &Sender<Verdict>) {
        let Some(at) = self.pending.iter().position(|p| p.id == id) else { return };
        let waiters = &mut self.pending[at].waiters;
        let left = waiters.iter().position(|w| w.reply.same_channel(who)).map(|i| waiters.remove(i));
        if waiters.is_empty() {
            self.pending.remove(at);
        }
        if let Some(w) = left {
            self.trace_waited(&w.ask, "asker gone", (now() - w.asked).max(0));
        }
    }

    /// Whether it falls to the caller to start Settings for someone on `display`,
    /// with `surface`: none is there to be seen from it, one that has gone
    /// included, and none was just started for it. Who does not say what display
    /// it is on (always, on macOS) is taken to be on the same as everyone else.
    fn claim_surface(&mut self, display: &str) -> bool {
        if self.settings_shown().any(|w| w.display.is_empty() || display.is_empty() || w.display == display) {
            return false;
        }
        if self.surfaces_started.get(display).is_some_and(|t| t.elapsed() < SURFACE_STARTS_WITHIN) {
            return false;
        }
        self.surfaces_started.insert(display.to_string(), Instant::now());
        true
    }

    /// Whether a Settings runs, or is on its way, on a display other than this
    /// one. It has the app's name, and a plain run would only hand over to it.
    fn surface_elsewhere(&self, display: &str) -> bool {
        self.settings_shown().any(|w| w.display != display)
            || self.surfaces_started.iter().any(|(d, t)| d != display && t.elapsed() < SURFACE_STARTS_WITHIN)
    }

    fn settings_shown(&self) -> impl Iterator<Item = &Watcher> {
        self.watchers.iter().filter(|w| w.for_app.is_none() && !gone(&w.conn))
    }
}

/// The display something with these two variables draws on: what GPUI would pick.
fn drawn_on<'a>(wayland: &'a str, x11: &'a str) -> &'a str {
    if wayland.is_empty() { x11 } else { wayland }
}

/// A Settings beside the one on another display gets a name of its own for this
/// display: `wayland-1`, a path or `:0` become `settings-wayland-1`, `settings-_0`.
fn name_beside(display: &str) -> String {
    let last = display.rsplit('/').next().unwrap_or_default();
    let clean: String = last.chars().take(32).map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!("settings-{clean}")
}

/// What draws the request is Settings, a system app, started if not there.
/// `false` when no one can show it: the call is denied, not left waiting.
fn surface(ask: &Ask, beside: bool) -> bool {
    // Without one GPUI runs headless, without an error: nobody would see it.
    if !cfg!(target_os = "macos") && ask.wayland.is_empty() && ask.x11.is_empty() {
        log::warn!("broker: {} asks from no display, cannot show the request", ask.app);
        return false;
    }
    let Some(mut app) = Project::installed().into_iter().find(|p| p.name == "settings" && p.trust == Trust::System) else {
        log::warn!("broker: no system app named 'settings' to show permission requests");
        return false;
    };
    // With a log of its own, as the name gives it: the other one's goes on.
    if beside {
        app.name = name_beside(drawn_on(&ask.wayland, &ask.x11));
    }
    let started = std::env::current_exe().and_then(|exe| {
        let mut c = Command::new(exe);
        c.arg("run").arg(&app.root).stdin(Stdio::null()).stdout(Stdio::null()).stderr(app.fresh_stderr());
        if beside {
            c.arg("--name").arg(&app.name);
        }
        for (var, value) in [("WAYLAND_DISPLAY", &ask.wayland), ("DISPLAY", &ask.x11)] {
            if value.is_empty() {
                c.env_remove(var);
            } else {
                c.env(var, value);
            }
        }
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        c.spawn().map(|child| reap(child, "settings"))
    });
    if let Err(e) = started {
        log::warn!("broker: cannot start settings: {e}");
        return false;
    }
    true
}

/// Who answers for what a manifest cannot say of itself. No provider has this name.
pub const TESSELA: &str = "tessela";
/// Running with no sandbox, asked by an app that says it is trusted, under the folder it is in.
pub const RUN_UNCONFINED: &str = "trust.run";
pub const RUN_TITLE: &str = "Rodar sem sandbox, com acesso a tudo que é seu";

/// The folder a [`RUN_UNCONFINED`] is for: another app with the name, elsewhere, asks anew.
pub fn run_scope(root: &Path) -> String {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().into_owned()
}

fn asks_to_run(provider: &str, permission: &str) -> bool {
    provider == TESSELA && permission == RUN_UNCONFINED
}

/// What is asked even of an app that is trusted: running unconfined, another
/// app's secret, a command as administrator (docs/adr/0028).
fn always_asked(provider: &str, permission: &str) -> bool {
    asks_to_run(provider, permission) || reaches_beyond_itself(provider, permission)
}

/// What a sandboxed app never gets, whoever would say yes: its sandbox is what
/// keeps it to its own secrets, and to the user's privileges.
fn reaches_beyond_itself(provider: &str, permission: &str) -> bool {
    provider == "secrets" && matches!(permission, crate::providers::secrets::OTHER | crate::providers::secrets::ELEVATE)
}

/// Asked every time: a yes is for this one command, and no answer is kept.
fn asked_each_time(provider: &str, permission: &str) -> bool {
    provider == "secrets" && permission == crate::providers::secrets::ELEVATE
}

/// An app in a sandbox, by its manifest, or one that is not installed. Unlike
/// [`confined`], a trusted app nobody approved yet is not one: it is asked.
fn sandboxed(app: &str) -> bool {
    Project::installed().into_iter().find(|p| p.name == app).is_none_or(|p| p.trust == Trust::Confined)
}

/// Only a confined app is asked about. The others have no containment to
/// protect (docs/adr/0024), and what they did is still in the trace. One that says
/// it is trusted is that only once someone agreed, and until then is asked like
/// the rest. An app that is not installed counts as confined.
fn confined(broker: &Broker, app: &str) -> anyhow::Result<bool> {
    let Some(p) = Project::installed().into_iter().find(|p| p.name == app) else {
        return Ok(true);
    };
    Ok(match p.trust {
        Trust::System => false,
        Trust::Confined => true,
        Trust::Trusted => {
            let mut b = broker.inner.lock().unwrap();
            b.db()?.lookup(app, TESSELA, RUN_UNCONFINED, &run_scope(&p.root))? != Some(true)
        }
    })
}

fn check(broker: &Broker, ask: Ask, conn: &UnixStream) -> anyhow::Result<Verdict> {
    let refused = |why: &str| {
        broker.inner.lock().unwrap().trace(&ask, why);
        Err(Denial::Refused)
    };
    if !fits(&ask) {
        broker.inner.lock().unwrap().trace(&clipped(&ask), "too long");
        return Ok(Err(Denial::Refused));
    }
    if !well_formed(&ask.scope) || ask.app.is_empty() || ask.provider.is_empty() || ask.permission.is_empty() {
        return Ok(refused("malformed"));
    }
    if reaches_beyond_itself(&ask.provider, &ask.permission) && sandboxed(&ask.app) {
        return Ok(refused("confined: its own only"));
    }
    if !always_asked(&ask.provider, &ask.permission) && !confined(broker, &ask.app)? {
        broker.inner.lock().unwrap().trace(&ask, "trusted");
        return Ok(Ok(()));
    }
    let display = drawn_on(&ask.wayland, &ask.x11);
    let (tx, rx) = bounded(1);
    let (id, start_surface) = {
        let mut b = broker.inner.lock().unwrap();
        let saved = if asked_each_time(&ask.provider, &ask.permission) { None } else { b.db()?.lookup(&ask.app, &ask.provider, &ask.permission, &ask.scope)? };
        if let Some(allow) = saved {
            b.trace(&ask, if allow { "allowed" } else { "denied" });
            broker.publish();
            return Ok(if allow { Ok(()) } else { Err(Denial::Kept) });
        }
        let waiting: usize = b.pending.iter().filter(|p| p.ask.app == ask.app).map(|p| p.waiters.len()).sum();
        if waiting >= MAX_WAITERS_PER_APP {
            b.trace(&ask, "too many requests");
            return Ok(Err(Denial::Refused));
        }
        // The same question from a window and its widget is one question.
        let same = |p: &&mut Pending| p.ask.app == ask.app && p.ask.provider == ask.provider && p.ask.permission == ask.permission && p.ask.scope == ask.scope;
        if let Some(p) = b.pending.iter_mut().find(|p| same(p)) {
            p.waiters.push(Waiter { ask: ask.clone(), asked: now(), reply: tx.clone() });
            let id = p.id;
            // Asked first from another display, where this one cannot see it.
            (id, b.claim_surface(display).then(|| b.surface_elsewhere(display)))
        } else {
            if b.pending.iter().filter(|p| p.ask.app == ask.app).count() >= MAX_PENDING_PER_APP {
                b.trace(&ask, "too many requests");
                return Ok(Err(Denial::Refused));
            }
            let start_surface = b.claim_surface(display).then(|| b.surface_elsewhere(display));
            b.next_id += 1;
            let id = b.next_id;
            let first = Waiter { ask: ask.clone(), asked: now(), reply: tx.clone() };
            b.pending.push(Pending { id, ask: ask.clone(), waiters: vec![first] });
            (id, start_surface)
        }
    };
    broker.publish();
    if start_surface.is_some_and(|beside| !surface(&ask, beside)) {
        let mut b = broker.inner.lock().unwrap();
        b.surfaces_started.remove(display);
        // Those asked from another display have a Settings of their own.
        let here = |p: &&Pending| drawn_on(&p.ask.wayland, &p.ask.x11) == display;
        let waiting: Vec<u64> = b.pending.iter().filter(here).map(|p| p.id).collect();
        for id in waiting {
            b.settle(id, Err(Denial::NoPrompt), "nothing to ask with");
        }
        broker.publish();
    }
    let asked = Instant::now();
    let within = broker.inner.lock().unwrap().answer_within;
    loop {
        match rx.recv_timeout(STILL_THERE_EVERY) {
            Ok(verdict) => return Ok(verdict),
            // Nobody is left to read this one.
            Err(_) if gone(conn) => {
                broker.inner.lock().unwrap().withdraw(id, &tx);
                broker.publish();
                return Ok(Err(Denial::Refused));
            }
            Err(_) if asked.elapsed() >= within => {
                broker.inner.lock().unwrap().settle(id, Err(Denial::Unanswered), "unanswered");
                broker.publish();
                return Ok(Err(Denial::Unanswered));
            }
            Err(_) => {}
        }
    }
}

/// Whether the other end has closed. A client stays connected until it has what
/// it asked for, so one that has only stopped sending counts as gone too.
fn gone(conn: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: one byte into a local; peeked, nothing is taken from the socket.
    let n = unsafe { libc::recv(conn.as_raw_fd(), (&raw mut byte).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
    n == 0 || (n < 0 && !matches!(std::io::Error::last_os_error().kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted))
}

/// A watcher's thread, for as long as the watcher reads what it is sent.
fn feed(broker: &Broker, conn: &Arc<UnixStream>, rx: &Receiver<Arc<str>>) {
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(line) => {
                if (&**conn).write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
            Err(_) if gone(conn) => break,
            Err(_) => {}
        }
    }
    broker.inner.lock().unwrap().watchers.retain(|w| !Arc::ptr_eq(&w.conn, conn));
}

fn answer(broker: &Broker, req: &Value, conn: &Arc<UnixStream>) -> anyhow::Result<Option<Value>> {
    let text = |k: &str| req[k].as_str().unwrap_or_default();
    Ok(Some(match text("op") {
        "check" => {
            let verdict = check(broker, serde_json::from_value(req.clone())?, conn)?;
            json!({ "allow": verdict.is_ok(), "why": verdict.err().map(Denial::code) })
        }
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
            anyhow::ensure!(fits(&ask), "a grant on something this long is refused");
            let mut b = broker.inner.lock().unwrap();
            b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, true)?;
            b.trace(&ask, if asks_to_run(&ask.provider, &ask.permission) { "approved" } else { "picked" });
            broker.publish();
            json!({ "ok": true })
        }
        "state" => {
            let catalog = broker.catalog();
            broker.inner.lock().unwrap().state(&catalog)
        }
        "trace" => {
            let mut b = broker.inner.lock().unwrap();
            let waiting: Vec<Value> = (b.pending.iter().flat_map(|p| &p.waiters))
                .filter(|w| w.ask.app == text("app"))
                .map(|w| json!({ "provider": w.ask.provider, "method": w.ask.method, "permission": w.ask.permission,
                                 "scope": w.ask.scope, "asked": w.asked }))
                .collect();
            json!({ "trace": b.db()?.recent(Some(text("app")))?, "waiting": waiting })
        }
        op @ ("watch" | "settings-watch") => {
            let for_app = (op == "settings-watch").then(|| text("app").to_string());
            let catalog = broker.catalog();
            let (tx, rx) = bounded(1);
            {
                let mut b = broker.inner.lock().unwrap();
                let first = match &for_app {
                    None => b.state(&catalog),
                    Some(app) => b.settings_of(&catalog.tabs, app),
                };
                let display = drawn_on(text("wayland"), text("x11")).to_string();
                let w = Watcher { conn: conn.clone(), tx, rx: rx.clone(), for_app, display };
                w.offer(format!("{first}\n").into());
                b.watchers.push(w);
            }
            feed(broker, conn, &rx);
            return Ok(None);
        }
        "settings-set" => {
            let catalog = broker.catalog();
            let mut b = broker.inner.lock().unwrap();
            let layer = req["layer"].as_str().unwrap_or("user");
            b.settings()?.set(&catalog.tabs, text("space"), text("key"), layer, &req["value"])?;
            broker.publish();
            json!({ "ok": true })
        }
        "settings-reset" => {
            let catalog = broker.catalog();
            let mut b = broker.inner.lock().unwrap();
            let layer = req["layer"].as_str().unwrap_or("user");
            b.settings()?.reset(&catalog.tabs, text("space"), text("key"), layer)?;
            broker.publish();
            json!({ "ok": true })
        }
        "decide" => {
            let id = req["id"].as_u64().context("missing id")?;
            let mut b = broker.inner.lock().unwrap();
            let ask = b.pending.iter().find(|p| p.id == id).map(|p| p.ask.clone());
            let ask = ask.context("no such request")?;
            let each_time = asked_each_time(&ask.provider, &ask.permission);
            let (verdict, how) = match text("decision") {
                "once" => (Ok(()), "allowed once"),
                "always" if each_time => (Ok(()), "allowed once"),
                "deny" if each_time => (Err(Denial::Person), "denied by the user"),
                "always" => {
                    b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, true)?;
                    (Ok(()), "allowed always")
                }
                "deny" => {
                    b.db()?.save(&ask.app, &ask.provider, &ask.permission, &ask.scope, false)?;
                    (Err(Denial::Person), "denied by the user")
                }
                other => anyhow::bail!("unknown decision '{other}'"),
            };
            b.settle(id, verdict, how);
            broker.publish();
            json!({ "ok": true })
        }
        "revoke" => {
            let mut b = broker.inner.lock().unwrap();
            let n = b.db()?.revoke(text("app"), text("provider"), text("permission"), req["scope"].as_str())?;
            broker.publish();
            json!({ "ok": n > 0, "removed": n })
        }
        // What is saved, without asking: how a gate learns a subscription lost its grant.
        "decided" => {
            let saved = if asked_each_time(text("provider"), text("permission")) {
                None
            } else if always_asked(text("provider"), text("permission")) || confined(broker, text("app"))? {
                broker.inner.lock().unwrap().db()?.lookup(text("app"), text("provider"), text("permission"), text("scope"))?
            } else {
                None
            };
            json!({ "allow": saved })
        }
        // A call a gate turned away before it could ask: only the trace hears of it.
        // Or what came of one that was allowed (an elevation): the same line.
        "refused" | "happened" => {
            let ask: Ask = serde_json::from_value(req.clone())?;
            let why: String = text("why").chars().take(200).collect();
            broker.inner.lock().unwrap().trace(&clipped(&ask), &why);
            broker.publish();
            json!({ "ok": true })
        }
        // The index of provider:secrets (docs/adr/0028): names, never values.
        op @ ("secret-saved" | "secret-used" | "secret-forgotten") => {
            let (owner, name) = (text("owner"), text("name"));
            anyhow::ensure!(!owner.is_empty() && !name.is_empty() && owner.len() <= MAX_FIELD && name.len() <= MAX_FIELD, "a secret is an owner and a name");
            let mut b = broker.inner.lock().unwrap();
            let db = b.db()?;
            match op {
                "secret-saved" => db.secret_saved(owner, name)?,
                "secret-used" => db.secret_used(owner, name, text("by"))?,
                _ => db.secret_forgotten(owner, name)?,
            }
            broker.publish();
            json!({ "ok": true })
        }
        // A native app that connected by itself (docs/adr/0027): it is the
        // installed app whose binary the kernel says it runs, or none.
        "hello" => {
            let pid = crate::peer::pid(conn).context("cannot tell who connected")?;
            let binary = crate::peer::exe(pid);
            let origin = tessela_dbus::origin::of(pid as u32);
            let app = native_app(Project::installed(), binary.as_deref(), origin.as_ref())?;
            session(broker, conn, app, "peer")?;
            return Ok(None);
        }
        // `tessela open`, handing this connection to the app it is about to exec.
        "adopt" => {
            let ours = std::env::current_exe().ok().and_then(|e| e.canonicalize().ok());
            anyhow::ensure!(
                ours.is_some() && crate::peer::binary(conn) == ours,
                "only tessela itself hands a connection to an app it starts"
            );
            let installed = Project::installed();
            let app = installed.into_iter().find(|p| p.name == text("app") && p.native.as_ref().is_some_and(|n| n.own_binary().is_some()));
            let app = app.with_context(|| format!("no installed app '{}' has [native] binary", text("app")))?;
            session(broker, conn, app, "launched")?;
            return Ok(None);
        }
        other => anyhow::bail!("unknown op '{other}'"),
    }))
}

/// The installed app that is `binary`. Two that claim one file are refused:
/// the broker cannot tell which of them is calling.
/// Which installed app with `[native]` a peer is (docs/adr/0027, 0035).
///
/// Its executable first: the code that runs. When no app or more than one has
/// that binary, the scope `tessela open` put it in says which: a child the
/// app started (an Electron helper, an interpreter) or one of two apps that
/// share a binary. Inside a Flatpak neither counts: the path is the
/// sandbox's. A sidecar (`desktop`, `flatpak`, `command`) is never one: its
/// program does not speak to the broker.
fn native_app(installed: Vec<Project>, binary: Option<&Path>, origin: Option<&Origin>) -> anyhow::Result<Project> {
    if let Some(Origin::Flatpak { app }) = origin {
        anyhow::bail!("{app} runs in a Flatpak, and no installed app is one");
    }
    let scoped = match origin {
        Some(Origin::Scope { app, launcher: Some(l), .. }) if l == "tessela" => Some(app.as_str()),
        _ => None,
    };
    let (mut by_binary, rest): (Vec<Project>, Vec<Project>) =
        installed.into_iter().filter(|p| p.native.as_ref().is_some_and(|n| n.own_binary().is_some())).partition(|p| binary.is_some() && p.native_binary().as_deref() == binary);
    let shown = || binary.map_or("an unknown binary".into(), |b| b.display().to_string());
    if by_binary.len() == 1 {
        return Ok(by_binary.remove(0));
    }
    let Some(scope) = scoped else {
        match by_binary.len() {
            0 => anyhow::bail!("no installed app has [native] binary = \"{}\"", shown()),
            _ => anyhow::bail!("{} and {} both say they are {}", by_binary[0].name, by_binary[1].name, shown()),
        }
    };
    // Among those with the binary, if any; else among all.
    let pool = if by_binary.is_empty() { rest } else { by_binary };
    let mut found: Vec<Project> = pool.into_iter().filter(|p| p.desktop_id() == scope).collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => anyhow::bail!("{} runs in the scope of {scope}, which is no installed app with that binary", shown()),
        _ => anyhow::bail!("{} and {} both are {scope}", found[0].name, found[1].name),
    }
}

/// Official providers a native app may have started for it: the ones a
/// surface of its trust could ask for.
fn may_attach(app: &Project, provider: &str) -> bool {
    crate::providers::official(provider) && (provider != "permissions" || app.trust == Trust::System)
}

/// Where the providers started for a native app put their sockets: beside the
/// runner's, not among them, so that both can run.
pub fn native_services(app: &Project) -> PathBuf {
    app.runtime_dir().join("native")
}

/// What a session answers first, and to `who`.
fn greeting(broker: &Broker, app: &Project, how: &str) -> anyhow::Result<Value> {
    let trust = match app.trust {
        Trust::System => "system",
        Trust::Trusted => "trusted",
        Trust::Confined => "confined",
    };
    Ok(json!({ "app": app.name, "id": app.id, "trust": trust, "approved": !confined(broker, &app.name)?, "how": how,
               "services": native_services(app) }))
}

/// Providers started for one session, stopped when it ends.
#[derive(Default)]
struct Started(Vec<(String, Child)>);

impl Drop for Started {
    fn drop(&mut self) {
        for (_, child) in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// How long a provider started for a session has to bind its socket.
const PROVIDER_UP_WITHIN: Duration = Duration::from_secs(5);

fn attach(app: &Project, started: &mut Started, provider: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_provider(provider) && may_attach(app, provider), "{} cannot have provider:{provider}", app.name);
    let dir = native_services(app);
    let sock = dir.join(format!("{provider}.sock"));
    let live = |s: &mut Started| s.0.iter_mut().any(|(n, c)| n == provider && matches!(c.try_wait(), Ok(None)));
    // Served already: by this session, or by another of the same app.
    if live(started) || UnixStream::connect(&sock).is_ok() {
        return Ok(());
    }
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    }
    let mut c = Command::new(std::env::current_exe()?);
    c.args(["provider", provider])
        .env("TESSELA_APP", &app.name)
        .env("TESSELA_SERVICES_DIR", &dir)
        .env("MARATHON_SERVICES_DIR", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file());
    let mut child = c.spawn().with_context(|| format!("starting provider:{provider}"))?;
    let deadline = Instant::now() + PROVIDER_UP_WITHIN;
    while UnixStream::connect(&sock).is_err() {
        if let Ok(Some(status)) = child.try_wait() {
            anyhow::bail!("provider:{provider} ended: {status}");
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("provider:{provider} did not listen within {}s", PROVIDER_UP_WITHIN.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    started.0.retain(|(n, _)| n != provider);
    started.0.push((provider.to_string(), child));
    Ok(())
}

fn valid_provider(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A connection that is one native app: every request on it is that app's,
/// whatever its fields say. Line JSON, one answer per request, until it closes:
/// `{"op":"who"}`, `{"op":"check", ...}` (the app is the session's),
/// `{"op":"attach","providers":[...]}` (started under its name, in
/// `services`, and stopped with the session), `{"op":"trace"}`.
fn session(broker: &Broker, conn: &Arc<UnixStream>, app: Project, how: &str) -> anyhow::Result<()> {
    let first = greeting(broker, &app, how)?;
    log::info!("broker: {} connected ({how})", app.name);
    (&**conn).write_all(format!("{first}\n").as_bytes())?;
    let _ = conn.set_read_timeout(None);
    let mut started = Started::default();
    let mut reader = BufReader::new(&**conn);
    loop {
        let mut line = String::new();
        match (&mut reader).take(MAX_REQUEST).read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if !line.ends_with('\n') => break,
            Ok(_) => {}
        }
        let reply = serde_json::from_str::<Value>(&line).map_err(anyhow::Error::from).and_then(|req| {
            let text = |k: &str| req[k].as_str().unwrap_or_default();
            Ok(match text("op") {
                "who" => greeting(broker, &app, how)?,
                "check" => {
                    let mut ask: Ask = serde_json::from_value(req.clone())?;
                    ask.app = app.name.clone();
                    let verdict = check(broker, ask, conn)?;
                    json!({ "allow": verdict.is_ok(), "why": verdict.err().map(Denial::code) })
                }
                "attach" => {
                    let asked = req["providers"].as_array().context("attach takes providers: [names]")?;
                    for p in asked {
                        attach(&app, &mut started, p.as_str().unwrap_or_default())?;
                    }
                    json!({ "services": native_services(&app) })
                }
                "trace" => {
                    let mut b = broker.inner.lock().unwrap();
                    json!({ "trace": b.db()?.recent(Some(&app.name))? })
                }
                other => anyhow::bail!("unknown op '{other}' for a native app"),
            })
        });
        let reply = reply.unwrap_or_else(|e| json!({ "error": format!("{e:#}") }));
        if writeln!(&**conn, "{reply}").is_err() {
            break;
        }
    }
    log::info!("broker: {} left", app.name);
    Ok(())
}

/// For `tessela open`: a session for `app`, to be inherited by its binary.
/// The greeting is read here; the app asks `who` to learn it again.
pub fn adopt(app: &str) -> Result<(UnixStream, Value), String> {
    let conn = connect().map_err(|e| format!("broker: {e}"))?;
    let _ = conn.set_read_timeout(Some(REPLY_WITHIN));
    let signed = with_token(&json!({ "op": "adopt", "app": app })).map_err(|e| format!("broker: its token: {e}"))?;
    writeln!(&conn, "{signed}").map_err(|e| format!("broker: {e}"))?;
    // One byte at a time: what comes after the greeting is the app's to read.
    let mut line = Vec::new();
    let mut byte = [0u8];
    while line.len() < MAX_REPLY as usize {
        match (&conn).read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => line.push(byte[0]),
            Ok(_) => return Err("broker: it closed the connection without answering".into()),
            Err(e) => return Err(format!("broker: {e}")),
        }
    }
    let v: Value = serde_json::from_slice(&line).map_err(|e| format!("broker: {e}"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    let _ = conn.set_read_timeout(None);
    Ok((conn, v))
}

fn serve_conn(broker: Arc<Broker>, conn: UnixStream) {
    let conn = Arc::new(conn);
    let _ = conn.set_read_timeout(Some(READ_WITHIN));
    let _ = conn.set_write_timeout(Some(WRITE_WITHIN));
    let mut line = String::new();
    if BufReader::new(&*conn).take(MAX_REQUEST).read_line(&mut line).is_err() {
        return;
    }
    let reply = serde_json::from_str::<Value>(&line)
        .map_err(anyhow::Error::from)
        .and_then(|req| {
            anyhow::ensure!(broker.token.get().is_none_or(|t| req["token"] == t.as_str()), "this request does not have the broker's token");
            answer(&broker, &req, &conn)
        });
    let reply = match reply {
        Ok(None) => return,
        Ok(Some(v)) => v,
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let _ = writeln!(&*conn, "{reply}");
}

fn token_file() -> PathBuf {
    tessela_runtime().join("broker.token")
}

/// Written before there is a socket: who can connect can read it. A file of its
/// own, for a rule to leave out, and no other's: this one holds the lock.
fn new_token() -> anyhow::Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut random = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let path = token_file();
    let _ = std::fs::remove_file(&path);
    std::fs::File::options().write(true).create_new(true).mode(0o600).open(&path)?.write_all(token.as_bytes()).with_context(|| path.display().to_string())?;
    Ok(token)
}

/// The request as it goes out. Read at each one: a broker started again has another.
fn with_token(req: &Value) -> std::io::Result<Value> {
    let mut req = req.clone();
    req["token"] = std::fs::read_to_string(token_file())?.into();
    Ok(req)
}

/// As many as the descriptors allow, with some left for what the broker opens itself.
fn max_connections() -> usize {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a valid place for the answer.
    let known = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } == 0;
    let descriptors = if known { limit.rlim_cur as usize } else { 256 };
    descriptors.saturating_sub(64).clamp(8, MAX_CONNECTIONS)
}

/// `tessela broker`. Exits quietly if another one holds the lock.
pub fn run() -> anyhow::Result<()> {
    let dir = make_runtime().with_context(|| tessela_runtime().display().to_string())?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let lock = std::fs::File::create(dir.join("broker.lock"))?;
    // SAFETY: a valid descriptor, kept open for the life of the process.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let broker = Broker::new(state_dir())?;
    {
        let mut b = broker.inner.lock().unwrap();
        if let Err(e) = b.db() {
            log::error!("{e:#}");
        }
        if let Err(e) = b.settings() {
            log::error!("{e:#}");
        }
    }
    let _ = broker.token.set(new_token()?);
    let path = socket();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| path.display().to_string())?;
    log::info!("broker: listening on {}", path.display());
    end_when_gone(path);
    let max = max_connections();
    let seats = Arc::new(());
    for conn in listener.incoming() {
        let conn = match conn {
            Ok(conn) => conn,
            Err(e) => {
                log::warn!("broker: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if Arc::strong_count(&seats) > max {
            log::warn!("broker: more than {max} connections");
            let _ = conn.set_nonblocking(true);
            let _ = writeln!(&conn, "{}", json!({ "error": "broker: too many connections" }));
            continue;
        }
        let (broker, seat) = (broker.clone(), seats.clone());
        let started = std::thread::Builder::new().name("broker-conn".into()).spawn(move || {
            let _seat = seat;
            serve_conn(broker, conn);
        });
        if let Err(e) = started {
            log::warn!("broker: {e}");
        }
    }
    drop(lock);
    Ok(())
}

/// Nobody can reach it without its socket: the session ended, and its runtime
/// folder went with it. Nothing else would ever end this process. Another socket
/// at that path is another broker's, and has the same effect.
fn end_when_gone(path: PathBuf) {
    use std::os::unix::fs::MetadataExt;
    let ours = std::fs::symlink_metadata(&path).map(|m| m.ino()).ok();
    let gone = move || match std::fs::symlink_metadata(&path) {
        Ok(now) => Some(now.ino()) != ours,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    let watch = std::thread::Builder::new().name("broker-gone".into()).spawn(move || {
        while !gone() {
            std::thread::sleep(Duration::from_secs(2));
        }
        log::info!("broker: its socket is gone");
        std::process::exit(0);
    });
    if let Err(e) = watch {
        log::warn!("broker: {e}");
    }
}

/// Its own: holding the stderr of whoever asked would keep their pipe open for as long as it lives.
pub(crate) fn log_file() -> Stdio {
    let file = make_runtime().and_then(|dir| std::fs::File::options().create(true).append(true).open(dir.join("broker.log")));
    file.map_or_else(|_| Stdio::null(), Stdio::from)
}

/// The end of the log, for whoever started a broker that did not stay.
fn log_tail() -> String {
    let log = std::fs::read(tessela_runtime().join("broker.log")).unwrap_or_default();
    String::from_utf8_lossy(&log[log.len().saturating_sub(300)..]).trim().to_string()
}

/// For a child left to run: it does not stay a zombie, and its failure is logged.
pub fn reap(mut child: Child, what: &'static str) {
    std::thread::spawn(move || match child.wait() {
        Ok(status) if !status.success() => log::warn!("{what}: {status}"),
        Err(e) => log::warn!("{what}: {e}"),
        Ok(_) => {}
    });
}

/// A connection to the broker, starting it if nobody listens.
pub fn connect() -> std::io::Result<UnixStream> {
    if let Ok(c) = UnixStream::connect(socket()) {
        return Ok(c);
    }
    // A broker started from a sandbox would be in it, and it must decide for all.
    if crate::confine::active() {
        return Err(std::io::Error::other("a sandbox does not start the broker"));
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
    let connected = loop {
        match UnixStream::connect(socket()) {
            Ok(c) => break Ok(c),
            Err(e) if Instant::now() > deadline => break Err(e),
            // Quietly means that another one holds the lock and is about to listen.
            Err(_) if matches!(started.try_wait(), Ok(Some(status)) if !status.success()) => {
                break Err(std::io::Error::other(format!("it did not start: {}", log_tail())));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    reap(started, "broker");
    connected
}

pub fn request(req: &Value) -> Result<Value, String> {
    exchange(connect().map_err(|e| format!("broker: {e}"))?, req)
}

/// `request`, on a connection of the caller's: closing it from elsewhere withdraws
/// the question.
pub fn exchange(mut conn: UnixStream, req: &Value) -> Result<Value, String> {
    // Only a `check` waits for someone: the user, and the broker gives up first.
    let within = if req["op"] == "check" { ANSWER_WITHIN + REPLY_WITHIN } else { REPLY_WITHIN };
    let _ = conn.set_read_timeout(Some(within));
    let _ = conn.set_write_timeout(Some(REPLY_WITHIN));
    let signed = with_token(req).map_err(|e| format!("broker: its token: {e}"))?;
    // A broker that refuses says why, and it may do so before this gets written.
    let sent = writeln!(conn, "{signed}");
    let mut line = String::new();
    BufReader::new(conn).take(MAX_REPLY).read_line(&mut line).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => format!("broker: no answer within {}s", within.as_secs()),
        _ => format!("broker: {e}"),
    })?;
    if line.is_empty() {
        return Err(sent.err().map_or("broker: it closed the connection without answering".into(), |e| format!("broker: {e}")));
    }
    let v: Value = serde_json::from_str(&line).map_err(|e| format!("broker: {e}"))?;
    match v["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(v),
    }
}

/// What the broker decided for `app` and who still waits on it. `None` when no
/// broker is running: looking does not start one. One that is running but cannot
/// answer is something else, and says why.
pub fn trace_of(app: &str) -> Result<Option<Value>, String> {
    let Ok(conn) = UnixStream::connect(socket()) else { return Ok(None) };
    exchange(conn, &json!({ "op": "trace", "app": app })).map(Some)
}

/// Keeps `on_state` told of what `req` watches, in a thread of its own. A broker
/// that goes away is started again by the next connection.
pub fn watching(req: Value, on_state: impl FnMut(Value) + Send + 'static) -> std::io::Result<()> {
    let mut on_state = on_state;
    std::thread::Builder::new().name("broker-watch".into()).spawn(move || {
        loop {
            let run = (|| -> std::io::Result<()> {
                let mut conn = connect()?;
                writeln!(conn, "{}", with_token(&req)?)?;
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

/// A `check` from this process: the display is where a prompt has to show up.
pub fn question(app: &str, provider: &str, method: &str, permission: &str, title: &str, scope: &str) -> Value {
    let env = |var| std::env::var(var).unwrap_or_default();
    json!({ "op": "check", "app": app, "provider": provider, "method": method,
            "permission": permission, "title": title, "scope": scope,
            "wayland": env("WAYLAND_DISPLAY"), "x11": env("DISPLAY") })
}

/// For a provider, before it acts. Blocks while the user decides; any failure
/// here is a no, and one that does not say the user gave it.
pub fn allowed(provider: &str, method: &str, permission: &str, title: &str, scope: &str) -> Verdict {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    match request(&question(&app, provider, method, permission, title, scope)) {
        Ok(reply) => Denial::of_reply(&reply),
        Err(e) => {
            log::warn!("{e}: denying {permission} on {scope}");
            Err(Denial::Broker)
        }
    }
}

pub fn grant(provider: &str, permission: &str, scope: &str) -> Result<(), String> {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    request(&json!({ "op": "grant", "app": app, "provider": provider, "permission": permission, "scope": scope })).map(drop)
}

/// The state for a person or a script, who are told if some was left out.
fn state_to_show() -> anyhow::Result<Value> {
    let state = request(&json!({ "op": "state" })).map_err(anyhow::Error::msg)?;
    if state["truncated"] == true {
        eprintln!("broker: the state is too large: part of it was left out");
    }
    Ok(state)
}

/// `tessela permissions`: the same questions, for a person or a script.
pub fn client(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut next = |what: &str| args.next().with_context(|| format!("expected {what}"));
    let cmd = next("list, trace, pending, decide, approve or revoke")?;
    // A list that is empty only because its database is broken is not an answer.
    let state = || {
        let state = state_to_show()?;
        match state["permissions_error"].as_str() {
            Some(e) => Err(anyhow::anyhow!("{e}")),
            None => Ok(state),
        }
    };
    let print = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match cmd.as_str() {
        "list" => print(&state()?["grants"]),
        "trace" => print(&state()?["trace"]),
        "pending" => print(&state()?["pending"]),
        "decide" => {
            let id: u64 = next("a request id")?.parse()?;
            let decision = next("once, always or deny")?;
            print(&request(&json!({ "op": "decide", "id": id, "decision": decision })).map_err(anyhow::Error::msg)?);
        }
        // The other way to say yes, for who has no display to be asked on.
        "approve" => {
            let project = Project::load(Path::new(&next("a project's folder")?))?;
            anyhow::ensure!(project.trust == Trust::Trusted, "{} does not say it is trusted: there is nothing to approve", project.name);
            let scope = run_scope(&project.root);
            print(&request(&json!({ "op": "grant", "app": project.name, "provider": TESSELA, "permission": RUN_UNCONFINED, "scope": scope })).map_err(anyhow::Error::msg)?);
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
    let print = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match arg(0)? {
        "list" => {
            let state = state_to_show()?;
            if let Some(e) = state["settings_error"].as_str() {
                anyhow::bail!("{e}");
            }
            print(&state["settings"]);
        }
        "set" => print(&change("settings-set", serde_json::from_str(arg(3)?).context("the value is JSON: true, 3, \"dark\"")?)?),
        "reset" => print(&change("settings-reset", Value::Null)?),
        other => anyhow::bail!("unknown command '{other}'"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    fn broker(name: &str) -> Arc<Broker> {
        let b = Broker::new(dir(name)).unwrap();
        // These tests never start a Settings.
        b.inner.lock().unwrap().surfaces_started.insert(String::new(), Instant::now() + Duration::from_secs(3600));
        b
    }

    #[test]
    fn a_surface_counts_for_the_display_it_draws_on() {
        let b = Broker::new(dir("surface-display")).unwrap();
        let watch = |wayland: &str| open(&b, json!({ "op": "watch", "wayland": wayland }));
        let claim = |display: &str| b.inner.lock().unwrap().claim_surface(display);
        let elsewhere = |display: &str| b.inner.lock().unwrap().surface_elsewhere(display);

        let first = watch("wayland-1");
        reply(&first);
        assert!(!claim("wayland-1"), "already there");
        assert!(!elsewhere("wayland-1"));
        assert!(claim("wayland-2"), "where the first cannot be seen");
        assert!(!claim("wayland-2"), "just started");
        assert!(elsewhere("wayland-1"), "on its way, beside this one");
        assert!(elsewhere("wayland-3"));
        assert!(!claim(""), "no display: what there is will do");

        // One that does not say where it draws is seen from everywhere, as it was.
        let anywhere = open(&b, json!({ "op": "watch" }));
        reply(&anywhere);
        assert!(!claim("wayland-9"));
        drop(anywhere);
        std::thread::sleep(Duration::from_millis(50));
        assert!(claim("wayland-9"));
        drop(first);
        std::thread::sleep(Duration::from_millis(50));
        assert!(claim("wayland-1"), "the one there has gone");

        assert_eq!(drawn_on("wayland-1", ":0"), "wayland-1");
        assert_eq!(drawn_on("", ":0"), ":0");
        assert_eq!(name_beside("wayland-1"), "settings-wayland-1");
        assert_eq!(name_beside("/run/user/1000/wayland-1"), "settings-wayland-1");
        assert_eq!(name_beside(":0"), "settings-_0");
    }

    /// A connection served as the broker would, with `req` already sent.
    fn open(broker: &Arc<Broker>, req: Value) -> UnixStream {
        let (mine, theirs) = UnixStream::pair().unwrap();
        let broker = broker.clone();
        std::thread::spawn(move || serve_conn(broker, theirs));
        writeln!(&mine, "{req}").unwrap();
        mine
    }

    fn reply(conn: &UnixStream) -> Value {
        let mut line = String::new();
        BufReader::new(conn).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn question() -> Value {
        json!({ "op": "check", "app": "no-such-app", "provider": "files", "method": "list",
                "permission": "files.read", "title": "Read", "scope": "/x" })
    }

    fn waiting(b: &Broker) -> usize {
        b.inner.lock().unwrap().pending.iter().map(|p| p.waiters.len()).sum()
    }

    #[test]
    fn nobody_answering_is_not_someone_denying_and_it_asks_again() {
        let b = broker("unanswered");
        b.inner.lock().unwrap().answer_within = Duration::from_millis(300);
        let (first, joined) = (open(&b, question()), open(&b, question()));
        until("both ask", || waiting(&b) == 2);
        for asker in [&first, &joined] {
            assert_eq!(reply(asker), json!({ "allow": false, "why": "unanswered" }));
        }
        let mut i = b.inner.lock().unwrap();
        assert!(i.pending.is_empty());
        assert_eq!(i.db().unwrap().lookup("no-such-app", "files", "files.read", "/x").unwrap(), None, "nothing kept: it asks again");
        assert_eq!(i.db().unwrap().recent(None).unwrap()[0]["decision"], "unanswered");
    }

    #[test]
    fn a_no_to_running_is_kept_and_a_once_is_not() {
        let b = broker("run");
        let ask = || {
            let mut q = question();
            q["provider"] = TESSELA.into();
            q["permission"] = RUN_UNCONFINED.into();
            q["scope"] = "/apps/one".into();
            q
        };
        let asker = open(&b, ask());
        until("it asks", || waiting(&b) == 1);
        let id = b.inner.lock().unwrap().pending[0].id;
        reply(&open(&b, json!({ "op": "decide", "id": id, "decision": "once" })));
        assert_eq!(reply(&asker)["allow"], true);
        let asker = open(&b, ask());
        until("it asks again", || waiting(&b) == 1);
        let id = b.inner.lock().unwrap().pending[0].id;
        reply(&open(&b, json!({ "op": "decide", "id": id, "decision": "deny" })));
        assert_eq!(reply(&asker)["why"], "person");
        assert_eq!(reply(&open(&b, ask()))["why"], "kept");
        let mut decided = ask();
        decided["op"] = "decided".into();
        assert_eq!(reply(&open(&b, decided))["allow"], false, "said before asking");
    }

    fn secret(permission: &str, scope: &str) -> Value {
        json!({ "op": "check", "app": "no-such-app", "provider": "secrets", "method": "get",
                "permission": permission, "title": "Secret", "scope": scope })
    }

    #[test]
    fn a_sandboxed_app_is_never_asked_about_secrets_beyond_its_own() {
        let b = broker("secrets-sandboxed");
        for permission in [crate::providers::secrets::OTHER, crate::providers::secrets::ELEVATE] {
            assert_eq!(reply(&open(&b, secret(permission, "mail/token"))), json!({ "allow": false, "why": "refused" }), "{permission}");
        }
        assert_eq!(waiting(&b), 0, "nobody was asked");
        let mut i = b.inner.lock().unwrap();
        assert_eq!(i.db().unwrap().recent(None).unwrap()[0]["decision"], "confined: its own only");
        // Even a grant someone saved for it does not reach past its sandbox.
        i.db().unwrap().save("no-such-app", "secrets", crate::providers::secrets::OTHER, "mail/token", true).unwrap();
        drop(i);
        assert_eq!(reply(&open(&b, secret(crate::providers::secrets::OTHER, "mail/token")))["why"], "refused");
        assert!(always_asked("secrets", crate::providers::secrets::OTHER) && !always_asked("files", "files.read"));
    }

    #[test]
    fn an_elevation_is_asked_every_time_whatever_was_answered() {
        let b = broker("secrets-elevate");
        let elevate = |id: u64| {
            let (tx, rx) = bounded(1);
            let mut ask: Ask = serde_json::from_value(secret(crate::providers::secrets::ELEVATE, "/usr/bin/true")).unwrap();
            ask.app = "fuchico".into();
            let waiter = Waiter { ask: ask.clone(), asked: now(), reply: tx };
            b.inner.lock().unwrap().pending.push(Pending { id, ask, waiters: vec![waiter] });
            rx
        };
        let rx = elevate(1);
        reply(&open(&b, json!({ "op": "decide", "id": 1, "decision": "always" })));
        assert_eq!(rx.recv().unwrap(), Ok(()));
        let rx = elevate(2);
        reply(&open(&b, json!({ "op": "decide", "id": 2, "decision": "deny" })));
        assert_eq!(rx.recv().unwrap(), Err(Denial::Person));
        let mut i = b.inner.lock().unwrap();
        assert_eq!(i.db().unwrap().lookup("fuchico", "secrets", crate::providers::secrets::ELEVATE, "/usr/bin/true").unwrap(), None, "nothing kept");
        assert_eq!(i.db().unwrap().recent(None).unwrap()[1]["decision"], "allowed once", "an always is a once here");
        drop(i);
        let mut decided = secret(crate::providers::secrets::ELEVATE, "/usr/bin/true");
        decided["op"] = "decided".into();
        assert_eq!(reply(&open(&b, decided))["allow"], Value::Null);
    }

    #[test]
    fn the_secrets_index_has_names_and_use_and_never_a_value() {
        let b = broker("secrets-index");
        for op in [
            json!({ "op": "secret-saved", "owner": "mail", "name": "imap" }),
            json!({ "op": "secret-saved", "owner": "mail", "name": "smtp" }),
            json!({ "op": "secret-used", "owner": "mail", "name": "imap", "by": "chat" }),
        ] {
            assert_eq!(reply(&open(&b, op)), json!({ "ok": true }));
        }
        b.inner.lock().unwrap().db().unwrap().save("chat", "secrets", crate::providers::secrets::OTHER, "mail/imap", true).unwrap();
        let state = reply(&open(&b, json!({ "op": "state" })));
        let secrets = state["secrets"].as_array().unwrap();
        assert_eq!(secrets.len(), 2);
        assert_eq!((secrets[0]["name"].as_str(), secrets[0]["used_by"].as_str()), (Some("imap"), Some("chat")));
        assert_eq!(secrets[1]["used"], Value::Null, "never read");
        assert_eq!(secrets[0]["installed"], false);

        reply(&open(&b, json!({ "op": "secret-forgotten", "owner": "mail", "name": "imap" })));
        let mut i = b.inner.lock().unwrap();
        assert_eq!(i.db().unwrap().secrets().unwrap().len(), 1);
        assert_eq!(i.db().unwrap().lookup("chat", "secrets", crate::providers::secrets::OTHER, "mail/imap").unwrap(), None, "saved anew, asked anew");
        drop(i);
        let r = reply(&open(&b, json!({ "op": "secret-saved", "owner": "", "name": "x" })));
        assert!(r["error"].is_string(), "{r}");
    }

    #[test]
    fn a_no_says_whose_it_is() {
        let b = broker("whose");
        let asker = open(&b, question());
        until("it asks", || waiting(&b) == 1);
        let id = b.inner.lock().unwrap().pending[0].id;
        assert_eq!(reply(&open(&b, json!({ "op": "decide", "id": id, "decision": "deny" })))["ok"], true);
        assert_eq!(reply(&asker)["why"], "person", "just now");
        assert_eq!(reply(&open(&b, question()))["why"], "kept", "from then on");

        let mut long = question();
        long["scope"] = "x".repeat(MAX_SCOPE + 1).into();
        assert_eq!(reply(&open(&b, long))["why"], "refused");
        let mut above = question();
        above["scope"] = "/a/../b".into();
        assert_eq!(reply(&open(&b, above))["why"], "refused");
    }

    #[test]
    fn only_a_plain_yes_passes_and_every_no_reads_as_denied() {
        assert_eq!(Denial::of_reply(&json!({ "allow": true, "why": null })), Ok(()));
        for reply in [json!({}), json!({ "allow": "true" }), json!({ "allow": 1 }), json!({ "allow": null }), json!({ "why": "kept", "allow": "yes" }), Value::Null] {
            assert!(Denial::of_reply(&reply).is_err(), "{reply}");
        }
        assert_eq!(Denial::of_reply(&json!({ "allow": false })), Err(Denial::Refused), "a broker from before reasons");
        assert_eq!(Denial::of_reply(&json!({ "allow": false, "why": "whatever" })), Err(Denial::Refused));
        for denial in [Denial::Kept, Denial::Person, Denial::Unanswered, Denial::NoPrompt, Denial::Refused, Denial::Broker] {
            assert_eq!(Denial::of_reply(&json!({ "allow": false, "why": denial.code() })), Err(denial));
            assert_eq!(denial.error("files.read"), format!("denied/{}: files.read", denial.code()));
        }
    }

    #[test]
    fn an_asker_that_leaves_takes_its_question_along() {
        let b = broker("leaves");
        let asker = open(&b, question());
        until("it asks", || waiting(&b) == 1);
        let id = b.inner.lock().unwrap().pending[0].id;
        drop(asker);
        until("it leaves", || b.inner.lock().unwrap().pending.is_empty());
        let late = reply(&open(&b, json!({ "op": "decide", "id": id, "decision": "always" })));
        assert_eq!(late["error"], "no such request");
        let mut i = b.inner.lock().unwrap();
        assert_eq!(i.db().unwrap().lookup("no-such-app", "files", "files.read", "/x").unwrap(), None);
        assert_eq!(i.db().unwrap().recent(None).unwrap()[0]["decision"], "asker gone");
    }

    #[test]
    fn a_question_stays_while_someone_still_waits_for_it() {
        let b = broker("stays");
        let (first, second) = (open(&b, question()), open(&b, question()));
        until("both ask", || waiting(&b) == 2);
        let id = b.inner.lock().unwrap().pending[0].id;
        drop(first);
        until("one leaves", || waiting(&b) == 1);
        let decided = reply(&open(&b, json!({ "op": "decide", "id": id, "decision": "once" })));
        assert_eq!(decided["ok"], true);
        assert_eq!(reply(&second)["allow"], true);
    }

    #[test]
    fn who_joins_a_question_counts_against_the_app() {
        let b = broker("joiners");
        let askers: Vec<UnixStream> = (0..MAX_WAITERS_PER_APP).map(|_| open(&b, question())).collect();
        until("they all ask", || waiting(&b) == MAX_WAITERS_PER_APP);
        assert_eq!(reply(&open(&b, question()))["allow"], false, "one too many gets its no at once");
        assert_eq!(waiting(&b), MAX_WAITERS_PER_APP);
        let mut other = question();
        other["app"] = "no-such-other-app".into();
        let other = open(&b, other);
        until("another app is still heard", || waiting(&b) == MAX_WAITERS_PER_APP + 1);
        drop(askers);
        until("they leave", || waiting(&b) == 1);
        drop(other);
    }

    #[test]
    fn a_scope_too_long_is_refused_even_under_a_grant() {
        let b = broker("scope");
        b.inner.lock().unwrap().db().unwrap().save("no-such-app", "files", "files.read", "/x", true).unwrap();
        assert_eq!(reply(&open(&b, question()))["allow"], true);
        let long = format!("/x/{}", "é".repeat(MAX_SCOPE));
        let mut asked = question();
        asked["scope"] = long.clone().into();
        assert_eq!(reply(&open(&b, asked))["allow"], false);
        let granted = reply(&open(&b, json!({ "op": "grant", "app": "no-such-app", "provider": "files", "permission": "files.read", "scope": long })));
        assert!(granted["error"].is_string());
        let mut i = b.inner.lock().unwrap();
        let trace = i.db().unwrap().recent(None).unwrap();
        assert_eq!(trace[0]["decision"], "too long");
        assert!(trace[0]["scope"].as_str().unwrap().len() <= MAX_SCOPE, "and the trace keeps it short");
        assert_eq!(i.db().unwrap().grants().unwrap().len(), 1);
    }

    #[test]
    fn a_state_too_large_loses_what_is_least_needed_and_says_so() {
        let big = "x".repeat(MAX_STATE);
        let small = fit(json!({ "pending": [], "grants": [1], "trace": [2], "settings": [3] }));
        assert_eq!(small, json!({ "pending": [], "grants": [1], "trace": [2], "settings": [3] }));
        let fitted = fit(json!({ "pending": [], "grants": [1], "trace": [big], "settings": [3] }));
        assert_eq!(fitted, json!({ "pending": [], "grants": [1], "trace": [], "settings": [3], "truncated": true }));
        let fitted = fit(json!({ "pending": [], "grants": [1], "trace": [], "titles": { "files": big }, "settings": [3] }));
        assert_eq!(fitted, json!({ "pending": [], "grants": [1], "trace": [], "titles": {}, "settings": [3], "truncated": true }));
        let fitted = fit(json!({ "pending": [], "grants": [big], "trace": [big], "settings": [3] }));
        assert_eq!(fitted, json!({ "pending": [], "grants": [], "trace": [], "settings": [3], "truncated": true }));
    }

    #[test]
    fn titles_are_kept_once_per_provider_and_only_for_who_declares_them() {
        let dir = self::dir("titles");
        let app = |name: &str, title: &str| {
            let root = dir.join(name);
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("src/window.tsx"), "").unwrap();
            let manifest = format!(
                "name = \"{name}\"\ntrust = \"confined\"\n[surfaces.window]\nentry = \"src/window.tsx\"\ncapabilities = [\"provider:notes\"]\n[plugins.notes]\ncommand = [\"true\"]\nservices = [\"notes\"]\n[provider]\nname = \"notes\"\n[provider.permissions.\"notes.read\"]\ntitle = \"{title}\"\n"
            );
            std::fs::write(root.join("tessela.toml"), manifest).unwrap();
            Project::load(&root).unwrap()
        };
        let titles = titles_of(&[app("one", "Ler as notas de um"), app("two", "Ler as notas de dois")]);
        assert_eq!(titles["one/notes"]["notes.read"], "Ler as notas de um");
        assert_eq!(titles["two/notes"]["notes.read"], "Ler as notas de dois");
        assert!(titles["notes"].is_null(), "no app speaks for a name it does not own alone");
        assert_eq!(titles["files"]["files.read"], "Ler seus arquivos");
    }

    #[test]
    fn a_watcher_that_stops_reading_costs_only_itself() {
        let b = broker("stuck");
        // More than the socket holds, so that writing to it blocks.
        for i in 0..200 {
            let scope = format!("/{i}/{}", "x".repeat(3000));
            b.inner.lock().unwrap().db().unwrap().save("files", "files", "files.read", &scope, true).unwrap();
        }
        let _stuck = open(&b, json!({ "op": "watch" }));
        let watchers = || b.inner.lock().unwrap().watchers.len();
        until("it watches", || watchers() == 1);

        let reader = open(&b, json!({ "op": "watch" }));
        let told = Arc::new(AtomicUsize::new(0));
        let seen = told.clone();
        std::thread::spawn(move || BufReader::new(reader).lines().for_each(|_| {
            seen.fetch_add(1, Ordering::Relaxed);
        }));
        until("the other watches", || watchers() == 2);

        let started = Instant::now();
        for i in 0..50 {
            b.inner.lock().unwrap().db().unwrap().save("files", "files", "files.write", &format!("/{i}"), true).unwrap();
            b.publish();
            assert!(reply(&open(&b, json!({ "op": "state" })))["grants"].is_array());
        }
        // Waiting on the stuck one every time would take 15 s. Under load the rest
        // alone has taken 8.
        assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
        until("the stuck one is dropped and the reader is not", || watchers() == 1);
        until("the reader goes on being told", || told.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn a_manifest_that_would_not_load_reaches_who_draws_the_state() {
        let dir = self::dir("broken-manifest");
        let mut b = Inner::new(dir);
        assert!(b.state(&Catalog::default())["manifests"].is_null());
        let broken = |n: usize, error: String| BrokenManifest { path: format!("/apps/{n}").into(), error };
        let catalog = Catalog { broken: vec![broken(1, "line 1".into())], ..Catalog::default() };
        assert_eq!(b.state(&catalog)["manifests"], json!([{ "path": "/apps/1", "error": "line 1" }]));
        // However many, however long: a bad directory does not bury the rest.
        let many = (0..MAX_MANIFESTS * 2).map(|n| broken(n, "x".repeat(MAX_FIELD * 2))).collect();
        let state = b.state(&Catalog { broken: many, ..Catalog::default() });
        let shown = state["manifests"].as_array().unwrap();
        assert_eq!(shown.len(), MAX_MANIFESTS);
        assert_eq!(shown[0]["error"].as_str().unwrap().len(), MAX_FIELD);
    }

    #[test]
    fn a_broken_store_costs_only_what_needs_it_and_says_why() {
        let dir = self::dir("broken-settings");
        std::fs::write(dir.join("settings.db"), [7u8; 8192]).unwrap();
        let mut b = Inner::new(dir.clone());
        b.db().unwrap().save("files", "files", "files.read", "/x", true).unwrap();
        assert_eq!(b.db().unwrap().lookup("files", "files", "files.read", "/x").unwrap(), Some(true));
        let state = b.state(&Catalog::default());
        assert_eq!(state["grants"].as_array().unwrap().len(), 1);
        assert!(state["settings_error"].as_str().unwrap().starts_with("settings.db"));
        // Whoever reads this has to know which file to move away.
        assert_eq!(state["settings_file"], dir.join("settings.db").to_string_lossy().as_ref());
        assert!(state["permissions_error"].is_null());
        assert!(state["permissions_file"].is_null());
        assert!(b.settings_of(&[], "files")["settings_error"].is_string());
        // Fixed, it works without a new broker.
        std::fs::remove_file(dir.join("settings.db")).unwrap();
        let state = b.state(&Catalog::default());
        assert!(state["settings_error"].is_null());
        assert!(state["settings_file"].is_null());

        let dir = self::dir("broken-permissions");
        std::fs::write(dir.join("permissions.db"), [7u8; 8192]).unwrap();
        let mut b = Inner::new(dir.clone());
        assert!(format!("{:#}", b.db().err().unwrap()).contains("not a database"));
        let state = b.state(&Catalog::default());
        assert!(state["permissions_error"].as_str().unwrap().starts_with("permissions.db"));
        assert_eq!(state["permissions_file"], dir.join("permissions.db").to_string_lossy().as_ref());
        assert!(state["settings_error"].is_null());
        assert!(b.settings().is_ok());
    }

    #[test]
    fn a_store_moved_away_stops_being_told_as_broken_with_nobody_asking() {
        let dir = self::dir("fixed-by-hand");
        std::fs::write(dir.join("permissions.db"), [7u8; 8192]).unwrap();
        let b = Broker::new(dir.clone()).unwrap();
        let watcher = open(&b, json!({ "op": "watch" }));
        watcher.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut told = BufReader::new(watcher).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
        assert!(told.next().unwrap()["permissions_error"].is_string());
        std::fs::remove_file(dir.join("permissions.db")).unwrap();
        // Nothing here calls publish: the read timing out is what it was without the fix.
        assert!(told.next().unwrap()["permissions_error"].is_null());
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
    fn what_a_guest_passed_cannot_hide_from_who_reads_it() {
        let scope = "/tmp/\u{202e}gnp.exe\u{202c}\u{200b}\n   Documentos";
        assert_eq!(shown(scope), "/tmp/\\u{202e}gnp.exe\\u{202c}\\u{200b}\\u{a}   Documentos");
        assert_eq!(shown("/home/me/Música e fotos 🎵"), "/home/me/Música e fotos 🎵");

        let b = Broker::new(dir("hidden")).unwrap();
        let ask = Ask { app: "files".into(), provider: "files".into(), method: "m\u{2028}".into(), permission: "files.read".into(), scope: scope.into(), ..Ask::default() };
        let mut i = b.inner.lock().unwrap();
        let (tx, _rx) = bounded(1);
        i.pending.push(Pending { id: 1, ask: ask.clone(), waiters: vec![Waiter { ask: ask.clone(), asked: now(), reply: tx }] });
        i.db().unwrap().save("files", "files", "files.read", scope, true).unwrap();
        i.trace(&ask, "denied");
        let state = i.state(&Catalog::default());
        let line = serde_json::to_string(&json!({ "p": state["pending"], "t": state["trace"] })).unwrap();
        assert!(!line.contains('\u{202e}') && !line.contains('\u{2028}'), "{line}");
        // Forgetting a grant needs its real name.
        assert_eq!(state["grants"][0]["scope"], scope);
        assert_eq!(state["grants"][0]["shown_scope"], shown(scope));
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
    fn without_the_token_nothing_is_answered() {
        let b = broker("token");
        b.token.set("the-token".into()).unwrap();
        for request in [json!({ "op": "state" }), json!({ "op": "state", "token": "other" }), json!({ "op": "decide", "id": 1, "decision": "always" })] {
            let answered = reply(&open(&b, request));
            assert!(answered["error"].as_str().unwrap().contains("token"), "{answered}");
        }
        assert!(reply(&open(&b, json!({ "op": "state", "token": "the-token" })))["error"].is_null());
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
        assert!(inner.settle(1, Ok(()), "allowed once"));
        assert_eq!((first.1.try_recv().unwrap(), second.1.try_recv().unwrap()), (Ok(()), Ok(())));
        let t = inner.db().unwrap().recent(None).unwrap();
        assert_eq!(t.len(), 2);
        let row = |m: &str| t.iter().find(|r| r["method"] == m).unwrap();
        assert!(row("list")["waited"].as_i64().unwrap() >= 5000);
        let open = row("open")["waited"].as_i64().unwrap();
        assert!((1000..5000).contains(&open));
    }

    /// An installed app whose `[native] binary` is this test binary.
    fn native(dir: &Path, name: &str) -> Project {
        let root = dir.join(name);
        std::fs::create_dir_all(&root).unwrap();
        let exe = std::env::current_exe().unwrap();
        std::fs::write(
            root.join("tessela.toml"),
            format!("name = \"{name}\"\ntrust = \"trusted\"\n[surfaces]\n[native]\nbinary = {:?}\n", exe.display().to_string()),
        )
        .unwrap();
        Project::load(&root).unwrap()
    }

    /// A session for `app`, served as `hello` or `adopt` would, and its greeting.
    fn session_for(b: &Arc<Broker>, app: Project) -> (UnixStream, BufReader<UnixStream>, Value) {
        let (mine, theirs) = UnixStream::pair().unwrap();
        let b = b.clone();
        std::thread::spawn(move || session(&b, &Arc::new(theirs), app, "peer"));
        let mut lines = BufReader::new(mine.try_clone().unwrap());
        let greeting = next(&mut lines);
        (mine, lines, greeting)
    }

    fn next(lines: &mut BufReader<UnixStream>) -> Value {
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn a_native_app_is_the_one_whose_binary_connected() {
        let dir = self::dir("native-which");
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let exe = Some(exe.as_path());
        assert_eq!(native_app(vec![native(&dir, "a")], exe, None).unwrap().name, "a");
        let both = native_app(vec![native(&dir, "a"), native(&dir, "b")], exe, None).unwrap_err().to_string();
        assert!(both.contains("both say they are"), "{both}");
        let none = native_app(vec![], exe, None).unwrap_err().to_string();
        assert!(none.contains("no installed app"), "{none}");
    }

    fn scope(app: &str, launcher: &str) -> Origin {
        tessela_dbus::origin::parse_unit(&format!("app-{launcher}-{}-7.scope", tessela_dbus::origin::escape(app))).unwrap()
    }

    #[test]
    fn the_scope_tessela_open_made_says_which_app_when_the_binary_cannot() {
        let dir = self::dir("native-scope");
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let exe = Some(exe.as_path());
        let apps = || vec![native(&dir, "a"), native(&dir, "b")];
        // Two apps share the binary: the scope picks one.
        assert_eq!(native_app(apps(), exe, Some(&scope("b", "tessela"))).unwrap().name, "b");
        // A child with a binary of its own (an Electron helper) is its app's.
        let helper = Path::new("/usr/lib/electron/chrome-sandbox");
        assert_eq!(native_app(apps(), Some(helper), Some(&scope("a", "tessela"))).unwrap().name, "a");
        // Only a scope tessela made: one GNOME made names a desktop app.
        let gnome = native_app(apps(), Some(helper), Some(&scope("a", "gnome"))).unwrap_err().to_string();
        assert!(gnome.contains("no installed app"), "{gnome}");
        // A scope of no installed app.
        let other = native_app(apps(), exe, Some(&scope("c", "tessela"))).unwrap_err().to_string();
        assert!(other.contains("in the scope of c"), "{other}");
        // The binary, when it names one app, wins over the scope: that is the
        // code running.
        assert_eq!(native_app(vec![native(&dir, "a")], exe, Some(&scope("b", "tessela"))).unwrap().name, "a");
    }

    #[test]
    fn a_flatpak_is_no_native_app_whatever_its_path() {
        let dir = self::dir("native-flatpak");
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let flatpak = Origin::Flatpak { app: "org.x.Y".into() };
        let e = native_app(vec![native(&dir, "a")], Some(&exe), Some(&flatpak)).unwrap_err().to_string();
        assert!(e.contains("Flatpak"), "{e}");
    }

    #[test]
    fn a_session_is_one_app_whatever_its_requests_say() {
        let b = broker("native-session");
        b.inner.lock().unwrap().answer_within = Duration::from_millis(200);
        let app = native(&self::dir("native-session-apps"), "fuchico");
        let (conn, mut lines, greeting) = session_for(&b, app);
        assert_eq!(greeting["app"], "fuchico");
        assert_eq!(greeting["trust"], "trusted");
        assert_eq!(greeting["approved"], false, "nobody let it run yet");
        assert_eq!(greeting["how"], "peer");

        writeln!(&conn, "{}", json!({ "op": "who" })).unwrap();
        assert_eq!(next(&mut lines), greeting);

        // It asks as itself: the app it names is not the one asked about.
        let mut q = question();
        q["app"] = json!("someone-else");
        writeln!(&conn, "{q}").unwrap();
        assert_eq!(next(&mut lines), json!({ "allow": false, "why": "unanswered" }));
        writeln!(&conn, "{}", json!({ "op": "trace" })).unwrap();
        let trace = next(&mut lines)["trace"].as_array().unwrap().clone();
        assert!(!trace.is_empty() && trace.iter().all(|row| row["app"] == "fuchico"), "{trace:?}");

        for (provider, why) in [("notes", "not official"), ("permissions", "system only"), ("../x", "not a name")] {
            writeln!(&conn, "{}", json!({ "op": "attach", "providers": [provider] })).unwrap();
            let r = next(&mut lines);
            assert!(r["error"].as_str().unwrap().contains("cannot have"), "{provider} ({why}): {r}");
        }
        writeln!(&conn, "{}", json!({ "op": "grant", "app": "fuchico" })).unwrap();
        assert!(next(&mut lines)["error"].as_str().unwrap().contains("unknown op"));
    }

    #[test]
    fn only_tessela_hands_a_connection_on() {
        // The test binary is the broker here, so what connects is tessela itself:
        // the app it names must still be installed, with [native].
        let b = broker("adopt");
        let conn = open(&b, json!({ "op": "adopt", "app": "no-such-app-anywhere" }));
        let r = reply(&conn);
        assert!(r["error"].as_str().unwrap().contains("has [native]"), "{r}");
    }
}

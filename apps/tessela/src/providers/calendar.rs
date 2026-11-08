//! `calendar`: the person's CalDAV calendars, kept in a local cache
//! (docs/adr/0029). An app sees the events of a range in the `events` topic,
//! today unless it asked for another, and creates or changes one with
//! `create` and `update`. Reading and writing are the broker's usual
//! questions. An account's password is a secret of the app that connected it
//! (docs/adr/0028), in the system's vault, never in the cache.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as Span, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tessela_caldav::events::{Event, EventDraft, to_vevent_ics};
use tessela_service::{Error, Service, Wake, unblock};

use crate::broker::{self, Verdict};
use crate::vault::{self, Vault};

pub const READ: &str = "calendar.read";
const READ_TITLE: &str = "Ver seu calendário";
pub const WRITE: &str = "calendar.write";
const WRITE_TITLE: &str = "Criar e alterar eventos";
pub const ACCOUNT: &str = "calendar.account";
const ACCOUNT_TITLE: &str = "Conectar uma conta de calendário";
pub const TITLES: &[(&str, &str)] = &[(READ, READ_TITLE), (WRITE, WRITE_TITLE), (ACCOUNT, ACCOUNT_TITLE)];

/// What reading asks about: every calendar at once, as the person sees them.
const ALL: &str = "all";
const SYNC_EVERY: Duration = Duration::from_secs(5 * 60);
/// The longest range one call may ask for, so one call is not the whole history.
const MAX_RANGE_DAYS: i64 = 366;
const MAX_TEXT: usize = 4096;

/// The secret that holds an account's password, under the app that connected it.
fn secret_of(account: &str) -> String {
    format!("caldav/{account}")
}

/// What the provider needs from around it. Tests put their own.
pub trait Host: Send + Sync {
    fn allowed(&self, method: &str, permission: &str, title: &str, scope: &str) -> Verdict;
    /// The secrets index (`secret-saved`, `secret-used`, …). Best effort.
    fn tell(&self, op: Value);
}

pub struct Login<'a> {
    pub server: &'a str,
    pub username: &'a str,
    pub password: &'a str,
}

/// One resource of a calendar as the server sent it: a plain event, or the
/// occurrences of a recurring one in the range asked.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub href: String,
    pub etag: Option<String>,
    pub events: Vec<Event>,
}

/// The server. Blocking: the provider calls it off its own executor.
pub trait Remote: Send + Sync {
    /// The calendars that hold events: (url, name).
    fn calendars(&self, login: &Login) -> Result<Vec<(String, String)>, String>;
    fn events(&self, login: &Login, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Fetched>, String>;
    /// `if_match: None` creates (and fails if it exists). An error that starts
    /// with `changed:` means someone else changed it first.
    fn put(&self, login: &Login, url: &str, ics: &str, if_match: Option<&str>) -> Result<Option<String>, String>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Range {
    /// The local day, which moves at midnight.
    Today,
    Fixed(DateTime<Utc>, DateTime<Utc>),
}

impl Range {
    fn bounds(self) -> (DateTime<Utc>, DateTime<Utc>) {
        match self {
            Range::Today => {
                let today = Local::now().date_naive();
                (midnight(today), midnight(today + Span::days(1)))
            }
            Range::Fixed(from, to) => (from, to),
        }
    }
}

/// The start of a local day, as an instant.
fn midnight(d: NaiveDate) -> DateTime<Utc> {
    let t = d.and_hms_opt(0, 0, 0).unwrap();
    Local.from_local_datetime(&t).earliest().map(|t| t.with_timezone(&Utc)).unwrap_or_else(|| t.and_utc())
}

/// An instant as a caller writes one: RFC 3339, a local `YYYY-MM-DDTHH:MM`,
/// or a date, meaning the start of that local day.
fn instant(s: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    for f in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, f) {
            return Local.from_local_datetime(&t).earliest().map(|t| t.with_timezone(&Utc)).ok_or_else(|| format!("invalid-time: {s} does not exist here"));
        }
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map(midnight).map_err(|_| format!("invalid-time: {s} is not RFC 3339, YYYY-MM-DDTHH:MM or YYYY-MM-DD"))
}

fn date(s: &str) -> Result<NaiveDate, String> {
    let d = s.get(..10).unwrap_or(s);
    NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|_| format!("invalid-date: {s} does not start with YYYY-MM-DD"))
}

fn range(from: &str, to: &str) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let (from, to) = (instant(from)?, instant(to)?);
    if to <= from || to - from > Span::days(MAX_RANGE_DAYS) {
        return Err(format!("invalid-range: `to` after `from`, and at most {MAX_RANGE_DAYS} days"));
    }
    Ok((from, to))
}

/// An all-day event spans local days, whatever zone the server wrote it in:
/// the 8th is from this machine's midnight of the 8th to that of the 9th.
fn local_days(mut e: Event) -> Event {
    if e.all_day {
        let first = e.start.date_naive();
        let last = e.end.date_naive().max(first + Span::days(1));
        (e.start, e.end) = (midnight(first), midnight(last));
    }
    e
}

/// A server a password may be sent to: over TLS, or on this machine.
fn valid_server(server: &str) -> Result<(), String> {
    let local = ["http://localhost", "http://127.0.0.1", "http://[::1]"]
        .iter()
        .any(|p| server.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/'])));
    if !(server.starts_with("https://") || local) || server.len() > 2048 {
        return Err("invalid-server: an https:// address (http:// only on this machine), so the password is not sent in the clear".into());
    }
    Ok(())
}

fn text(field: &str, s: &str) -> Result<(), String> {
    if s.len() > MAX_TEXT || s.contains('\0') {
        return Err(format!("invalid-{field}: up to {MAX_TEXT} bytes, with no NUL"));
    }
    Ok(())
}

/// A resource's url inside its calendar, for one this provider creates.
fn href_in(calendar: &str, uid: &str) -> String {
    format!("{}/{uid}.ics", calendar.trim_end_matches('/'))
}

/// One event of the cache, as `update` needs it.
struct Found {
    calendar: String,
    href: String,
    etag: Option<String>,
    uid: String,
    /// One occurrence of a series.
    occurrence: bool,
}

struct Account {
    id: String,
    owner: String,
    server: String,
    username: String,
}

/// What an app gives to create or change an event.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub summary: String,
    pub start: String,
    pub end: Option<String>,
    #[serde(default)]
    pub all_day: bool,
    pub location: Option<String>,
    pub description: Option<String>,
}

impl Draft {
    fn parse(&self) -> Result<EventDraft, String> {
        for (field, s) in [("summary", Some(&self.summary)), ("location", self.location.as_ref()), ("description", self.description.as_ref())] {
            text(field, s.map(String::as_str).unwrap_or_default())?;
        }
        if self.summary.trim().is_empty() {
            return Err("invalid-summary: an event needs a title".into());
        }
        let (start, end) = if self.all_day {
            // to_vevent_ics writes the UTC date: midnight UTC is that date.
            let first = date(&self.start)?;
            let last = self.end.as_deref().map(date).transpose()?.unwrap_or(first + Span::days(1));
            (first.and_hms_opt(0, 0, 0).unwrap().and_utc(), last.and_hms_opt(0, 0, 0).unwrap().and_utc())
        } else {
            let start = instant(&self.start)?;
            (start, self.end.as_deref().map(instant).transpose()?.unwrap_or(start + Span::hours(1)))
        };
        if end < start {
            return Err("invalid-range: an event ends after it starts".into());
        }
        let blank = |s: &Option<String>| s.clone().filter(|s| !s.trim().is_empty());
        Ok(EventDraft { summary: self.summary.clone(), start, end, all_day: self.all_day, location: blank(&self.location), description: blank(&self.description) })
    }
}

/// The cache: accounts, their calendars and the events last fetched. It holds
/// no password, and it is a copy: the server is the truth.
struct Cache(Mutex<Connection>);

impl Cache {
    fn open(db: Connection) -> rusqlite::Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS accounts (id TEXT PRIMARY KEY, owner TEXT NOT NULL, label TEXT NOT NULL,
                 server TEXT NOT NULL, username TEXT NOT NULL, added INTEGER NOT NULL, synced INTEGER, error TEXT);
             CREATE TABLE IF NOT EXISTS calendars (url TEXT PRIMARY KEY, account TEXT NOT NULL, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS events (calendar TEXT NOT NULL, href TEXT NOT NULL, rid TEXT NOT NULL,
                 uid TEXT NOT NULL, etag TEXT, summary TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL,
                 all_day INTEGER NOT NULL, location TEXT, description TEXT, PRIMARY KEY (href, rid));
             CREATE INDEX IF NOT EXISTS events_by_time ON events (start, end);",
        )?;
        Ok(Self(Mutex::new(db)))
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn accounts(&self) -> Result<Vec<Account>, String> {
        let db = self.db();
        let mut q = db.prepare("SELECT id, owner, server, username FROM accounts ORDER BY added").map_err(said)?;
        let rows = q.query_map([], |r| Ok(Account { id: r.get(0)?, owner: r.get(1)?, server: r.get(2)?, username: r.get(3)? }));
        rows.and_then(Iterator::collect).map_err(said)
    }

    fn account(&self, id: &str) -> Result<Option<Account>, String> {
        self.db()
            .query_row("SELECT id, owner, server, username FROM accounts WHERE id = ?1", [id], |r| {
                Ok(Account { id: r.get(0)?, owner: r.get(1)?, server: r.get(2)?, username: r.get(3)? })
            })
            .optional()
            .map_err(said)
    }

    fn account_of(&self, calendar: &str) -> Result<Option<Account>, String> {
        let id: Option<String> = self.db().query_row("SELECT account FROM calendars WHERE url = ?1", [calendar], |r| r.get(0)).optional().map_err(said)?;
        id.map_or(Ok(None), |id| self.account(&id))
    }

    fn set_calendars(&self, account: &str, calendars: &[(String, String)]) -> Result<(), String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(said)?;
        let keep: HashSet<&str> = calendars.iter().map(|(url, _)| url.as_str()).collect();
        let gone: Vec<String> = {
            let mut q = tx.prepare("SELECT url FROM calendars WHERE account = ?1").map_err(said)?;
            let urls = q.query_map([account], |r| r.get::<_, String>(0)).and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>).map_err(said)?;
            urls.into_iter().filter(|u| !keep.contains(u.as_str())).collect()
        };
        for url in gone {
            tx.execute("DELETE FROM events WHERE calendar = ?1", [&url]).map_err(said)?;
            tx.execute("DELETE FROM calendars WHERE url = ?1", [&url]).map_err(said)?;
        }
        for (url, name) in calendars {
            tx.execute("INSERT INTO calendars (url, account, name) VALUES (?1, ?2, ?3) ON CONFLICT (url) DO UPDATE SET name = ?3", params![url, account, name])
                .map_err(said)?;
        }
        tx.commit().map_err(said)
    }

    fn calendars_of(&self, account: &str) -> Result<Vec<String>, String> {
        let db = self.db();
        let mut q = db.prepare("SELECT url FROM calendars WHERE account = ?1 ORDER BY name").map_err(said)?;
        let rows = q.query_map([account], |r| r.get(0));
        rows.and_then(Iterator::collect).map_err(said)
    }

    fn put_event(db: &Connection, calendar: &str, href: &str, etag: Option<&str>, e: &Event) -> rusqlite::Result<usize> {
        let rid = e.recurrence_id.map(|t| t.to_rfc3339()).unwrap_or_default();
        db.execute(
            "INSERT OR REPLACE INTO events (calendar, href, rid, uid, etag, summary, start, end, all_day, location, description)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![calendar, href, rid, e.uid, etag, e.summary, e.start.timestamp(), e.end.timestamp(), e.all_day, e.location, e.description],
        )
    }

    /// What the server has for `calendar` over the range, in place of what the
    /// cache had: one deleted there is gone here.
    fn replace(&self, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>, fetched: &[Fetched]) -> Result<(), String> {
        let mut db = self.db();
        let tx = db.transaction().map_err(said)?;
        tx.execute(
            "DELETE FROM events WHERE calendar = ?1 AND start < ?3 AND max(end, start + 1) > ?2",
            params![calendar, from.timestamp(), to.timestamp()],
        )
        .map_err(said)?;
        for f in fetched {
            for e in &f.events {
                Self::put_event(&tx, calendar, &f.href, f.etag.as_deref(), &local_days(e.clone())).map_err(said)?;
            }
        }
        tx.commit().map_err(said)
    }

    fn mark(&self, account: &str, error: Option<&str>) -> Result<(), String> {
        let sql = if error.is_some() { "UPDATE accounts SET error = ?2 WHERE id = ?1" } else { "UPDATE accounts SET error = ?2, synced = unixepoch() WHERE id = ?1" };
        self.db().execute(sql, params![account, error]).map(drop).map_err(said)
    }

    fn events(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Value>, String> {
        let db = self.db();
        let mut q = db
            .prepare(
                "SELECT e.calendar, c.name, e.href, e.rid, e.uid, e.summary, e.start, e.end, e.all_day, e.location, e.description
                 FROM events e JOIN calendars c ON c.url = e.calendar
                 WHERE e.start < ?2 AND max(e.end, e.start + 1) > ?1 ORDER BY e.all_day DESC, e.start, e.summary",
            )
            .map_err(said)?;
        let at = |t: i64| DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(&Local).to_rfc3339();
        let rows = q.query_map(params![from.timestamp(), to.timestamp()], |r| {
            let (href, rid): (String, String) = (r.get(2)?, r.get(3)?);
            let id = if rid.is_empty() { href.clone() } else { format!("{href}#{rid}") };
            Ok(json!({
                "id": id, "calendar": r.get::<_, String>(0)?, "calendarName": r.get::<_, String>(1)?,
                "uid": r.get::<_, String>(4)?, "summary": r.get::<_, String>(5)?,
                "start": at(r.get(6)?), "end": at(r.get(7)?), "allDay": r.get::<_, bool>(8)?,
                "location": r.get::<_, Option<String>>(9)?, "description": r.get::<_, Option<String>>(10)?,
                "occurrence": !rid.is_empty(),
            }))
        });
        rows.and_then(Iterator::collect).map_err(said)
    }

    /// What an `id` from `events` names.
    fn find(&self, id: &str) -> Result<Option<Found>, String> {
        let (href, rid) = id.split_once('#').unwrap_or((id, ""));
        self.db()
            .query_row("SELECT calendar, href, etag, uid FROM events WHERE href = ?1 AND rid = ?2", params![href, rid], |r| {
                Ok(Found { calendar: r.get(0)?, href: r.get(1)?, etag: r.get(2)?, uid: r.get(3)?, occurrence: !rid.is_empty() })
            })
            .optional()
            .map_err(said)
    }

    /// Accounts and their calendars, as the topic shows them: no password, and
    /// no username either, which is the owner's to show.
    fn listing(&self) -> Result<Value, String> {
        let db = self.db();
        let mut q = db
            .prepare("SELECT a.id, a.label, a.owner, a.synced, a.error, c.url, c.name FROM accounts a LEFT JOIN calendars c ON c.account = a.id ORDER BY a.added, c.name")
            .map_err(said)?;
        let mut out: Vec<Value> = Vec::new();
        let rows = q
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?))
            })
            .map_err(said)?;
        for row in rows {
            let (id, label, owner, synced, error, url, name) = row.map_err(said)?;
            if out.last().is_none_or(|a| a["id"] != id.as_str()) {
                let synced = synced.and_then(|t| DateTime::from_timestamp(t, 0)).map(|t| t.with_timezone(&Local).to_rfc3339());
                out.push(json!({ "id": id, "label": label, "owner": owner, "synced": synced, "error": error, "calendars": [] }));
            }
            if let (Some(url), Some(name)) = (url, name) {
                out.last_mut().unwrap()["calendars"].as_array_mut().unwrap().push(json!({ "id": url, "name": name }));
            }
        }
        Ok(Value::Array(out))
    }
}

fn said(e: rusqlite::Error) -> String {
    format!("cache: {e}")
}

pub struct Calendar {
    app: String,
    cache: Cache,
    vault: Box<dyn Vault>,
    remote: Box<dyn Remote>,
    host: Box<dyn Host>,
    range: Mutex<Range>,
    /// The accounts whose calendars were listed since this process started.
    listed: Mutex<HashSet<String>>,
}

impl Calendar {
    fn new(app: String, db: Connection, vault: Box<dyn Vault>, remote: Box<dyn Remote>, host: Box<dyn Host>) -> Result<Self, String> {
        let cache = Cache::open(db).map_err(said)?;
        Ok(Self { app, cache, vault, remote, host, range: Mutex::new(Range::Today), listed: Mutex::default() })
    }

    fn may(&self, method: &str, permission: &str, title: &str, scope: &str) -> Result<(), String> {
        self.host.allowed(method, permission, title, scope).map_err(|d| d.error(permission))
    }

    pub fn may_read(&self) -> Result<(), String> {
        self.may("events", READ, READ_TITLE, ALL)
    }

    /// The password, from the vault of the app that connected the account.
    /// It never leaves the provider: whoever asked gets events, not it.
    fn password(&self, a: &Account) -> Result<String, String> {
        let name = secret_of(&a.id);
        let value = self.vault.get(&a.owner, &name)?.ok_or_else(|| format!("no-password: {} has no password for this account; connect it again", a.owner))?;
        self.host.tell(json!({ "op": "secret-used", "owner": a.owner, "name": name, "by": self.app }));
        String::from_utf8(value).map_err(|_| "no-password: the saved password is not text".into())
    }

    /// Connects an account and lists its calendars, which also checks the
    /// password. The password goes into the vault as this app's secret.
    pub fn add_account(&self, server: &str, username: &str, password: &str, label: Option<&str>) -> Result<Value, String> {
        valid_server(server)?;
        text("username", username)?;
        text("password", password)?;
        self.may("addAccount", ACCOUNT, ACCOUNT_TITLE, server)?;
        let calendars = self.remote.calendars(&Login { server, username, password })?;
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        self.vault.set(&self.app, &secret_of(&id), password.as_bytes())?;
        self.host.tell(json!({ "op": "secret-saved", "owner": self.app, "name": secret_of(&id) }));
        let label = label.map(str::trim).filter(|l| !l.is_empty()).unwrap_or(username).chars().take(200).collect::<String>();
        self.cache
            .db()
            .execute(
                "INSERT INTO accounts (id, owner, label, server, username, added) VALUES (?1, ?2, ?3, ?4, ?5, unixepoch())",
                params![id, self.app, label, server, username],
            )
            .map_err(said)?;
        self.cache.set_calendars(&id, &calendars)?;
        self.listed.lock().unwrap().insert(id.clone());
        let names: Vec<Value> = calendars.iter().map(|(url, name)| json!({ "id": url, "name": name })).collect();
        Ok(json!({ "id": id, "calendars": names }))
    }

    /// Only the app that connected it disconnects it: the password is its secret.
    pub fn remove_account(&self, id: &str) -> Result<bool, String> {
        let Some(a) = self.cache.account(id)? else { return Ok(false) };
        if a.owner != self.app {
            return Err(format!("not-yours: {} connected this account; it or Settings removes it", a.owner));
        }
        self.vault.delete(&a.owner, &secret_of(id))?;
        self.host.tell(json!({ "op": "secret-forgotten", "owner": a.owner, "name": secret_of(id) }));
        let mut db = self.cache.db();
        let tx = db.transaction().map_err(said)?;
        tx.execute("DELETE FROM events WHERE calendar IN (SELECT url FROM calendars WHERE account = ?1)", [id]).map_err(said)?;
        tx.execute("DELETE FROM calendars WHERE account = ?1", [id]).map_err(said)?;
        tx.execute("DELETE FROM accounts WHERE id = ?1", [id]).map_err(said)?;
        tx.commit().map_err(said)?;
        Ok(true)
    }

    /// Fetches the current range from every account. One that fails keeps
    /// what the cache had, and says why in the listing.
    pub fn sync(&self) -> Result<(), String> {
        let (from, to) = self.range.lock().unwrap().bounds();
        for a in self.cache.accounts()? {
            let outcome = self.sync_account(&a, from, to);
            if let Err(e) = &outcome {
                log::warn!("calendar: account {}: {e}", a.id);
            }
            self.cache.mark(&a.id, outcome.err().as_deref())?;
        }
        Ok(())
    }

    fn sync_account(&self, a: &Account, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<(), String> {
        let password = self.password(a)?;
        let login = Login { server: &a.server, username: &a.username, password: &password };
        if !self.listed.lock().unwrap().contains(&a.id) {
            self.cache.set_calendars(&a.id, &self.remote.calendars(&login)?)?;
            self.listed.lock().unwrap().insert(a.id.clone());
        }
        for calendar in self.cache.calendars_of(&a.id)? {
            let fetched = self.remote.events(&login, &calendar, from, to)?;
            self.cache.replace(&calendar, from, to, &fetched)?;
        }
        Ok(())
    }

    /// The events of a range from the cache, without going to the server.
    pub fn events(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Value>, String> {
        self.may_read()?;
        self.cache.events(from, to)
    }

    /// What the topic shows: the range, its events and the accounts.
    fn snapshot(&self) -> Result<Value, String> {
        let (from, to) = self.range.lock().unwrap().bounds();
        let at = |t: DateTime<Utc>| t.with_timezone(&Local).to_rfc3339();
        Ok(json!({ "from": at(from), "to": at(to), "events": self.cache.events(from, to)?, "accounts": self.cache.listing()?, "error": null }))
    }

    fn set_range(&self, r: Range) -> Result<(), String> {
        self.may_read()?;
        *self.range.lock().unwrap() = r;
        Ok(())
    }

    pub fn create(&self, calendar: &str, draft: &Draft) -> Result<Value, String> {
        let draft = draft.parse()?;
        let a = self.cache.account_of(calendar)?.ok_or("no-calendar: no connected account has that calendar")?;
        self.may("create", WRITE, WRITE_TITLE, calendar)?;
        let uid = uuid::Uuid::new_v4().to_string();
        let href = href_in(calendar, &uid);
        let password = self.password(&a)?;
        let etag = self.remote.put(&Login { server: &a.server, username: &a.username, password: &password }, &href, &to_vevent_ics(&uid, &draft), None)?;
        self.keep(calendar, &href, etag.as_deref(), &uid, &draft)?;
        Ok(json!({ "id": href }))
    }

    /// One whole event, against the version the cache saw (`If-Match`). An
    /// occurrence of a series is refused: putting it back would put the series
    /// back as that one instance.
    pub fn update(&self, id: &str, draft: &Draft) -> Result<Value, String> {
        let draft = draft.parse()?;
        let Found { calendar, href, etag, uid, occurrence } = self.cache.find(id)?.ok_or("no-event: not in the cache; sync the range that has it")?;
        if occurrence {
            return Err("occurrence: one occurrence of a recurring event is changed in a calendar app, not here".into());
        }
        let a = self.cache.account_of(&calendar)?.ok_or("no-calendar: its account is gone")?;
        self.may("update", WRITE, WRITE_TITLE, &calendar)?;
        let password = self.password(&a)?;
        // A server that sent no etag: still only over one that exists.
        let if_match = etag.as_deref().unwrap_or("*");
        let etag = self.remote.put(&Login { server: &a.server, username: &a.username, password: &password }, &href, &to_vevent_ics(&uid, &draft), Some(if_match))?;
        self.keep(&calendar, &href, etag.as_deref(), &uid, &draft)?;
        Ok(json!({ "id": href }))
    }

    /// What was just written, in the cache until the next sync replaces it.
    fn keep(&self, calendar: &str, href: &str, etag: Option<&str>, uid: &str, d: &EventDraft) -> Result<(), String> {
        let e = Event {
            uid: uid.into(),
            summary: d.summary.clone(),
            start: d.start,
            end: d.end,
            all_day: d.all_day,
            location: d.location.clone(),
            description: d.description.clone(),
            recurrence_id: None,
        };
        let db = self.cache.db();
        db.execute("DELETE FROM events WHERE href = ?1", [href]).map_err(said)?;
        Cache::put_event(&db, calendar, href, etag, &local_days(e)).map(drop).map_err(said)
    }
}

/// The broker, as it is.
struct Real;

impl Host for Real {
    fn allowed(&self, method: &str, permission: &str, title: &str, scope: &str) -> Verdict {
        broker::allowed("calendar", method, permission, title, scope)
    }

    fn tell(&self, op: Value) {
        if let Err(e) = broker::request(&op) {
            log::warn!("calendar: the broker did not hear {}: {e}", op["op"]);
        }
    }
}

/// The server over CalDAV. reqwest needs tokio, which the rest of tessela
/// does not run: it gets a runtime of its own, with one worker.
struct Dav(tokio::runtime::Runtime);

impl Dav {
    fn new() -> std::io::Result<Self> {
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().thread_name("calendar-dav").build().map(Self)
    }
}

fn dav_error(e: tessela_caldav::client::CalDavError) -> String {
    match e {
        tessela_caldav::client::CalDavError::Status { status: 412, .. } => "changed: it changed on the server since it was read; sync and try again".into(),
        tessela_caldav::client::CalDavError::Status { status: 401 | 403, .. } => "unauthorized: the server refused this username and password".into(),
        e => format!("server: {e}"),
    }
}

impl Remote for Dav {
    fn calendars(&self, l: &Login) -> Result<Vec<(String, String)>, String> {
        let client = tessela_caldav::client::CalDavClient::new(l.server, l.username, l.password);
        self.0.block_on(async {
            let home = client.discover_calendar_home().await.map_err(dav_error)?;
            let found = client.list_event_calendars(&home).await.map_err(dav_error)?;
            Ok(found
                .into_iter()
                .map(|c| {
                    let url = client.resolve(&c.href);
                    let name = c.displayname.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| c.href.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string());
                    (url, name)
                })
                .collect())
        })
    }

    fn events(&self, l: &Login, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Fetched>, String> {
        let client = tessela_caldav::client::CalDavClient::new(l.server, l.username, l.password);
        let found = self.0.block_on(client.list_events(calendar, from, to)).map_err(dav_error)?;
        let mut out = Vec::new();
        for r in found {
            let Some(data) = &r.calendar_data else { continue };
            match tessela_caldav::events::parse_vevents(data) {
                Ok(events) => out.push(Fetched { href: client.resolve(&r.href), etag: r.etag.clone(), events }),
                Err(e) => log::warn!("calendar: {} left out: {e}", r.href),
            }
        }
        Ok(out)
    }

    fn put(&self, l: &Login, url: &str, ics: &str, if_match: Option<&str>) -> Result<Option<String>, String> {
        let client = tessela_caldav::client::CalDavClient::new(l.server, l.username, l.password);
        self.0.block_on(client.put_ics(url, ics, if_match)).map_err(dav_error)
    }
}

/// Shared by every app's provider: what one fetched, another shows.
fn cache_file() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"))
        .join("tessela/calendar.db")
}

#[derive(Deserialize)]
struct Between {
    from: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddAccount {
    server: String,
    username: String,
    password: String,
    label: Option<String>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Create {
    calendar: String,
    #[serde(flatten)]
    draft: Draft,
}

#[derive(Deserialize)]
struct Update {
    id: String,
    #[serde(flatten)]
    draft: Draft,
}

pub fn run() -> anyhow::Result<()> {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    let file = cache_file();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let vault = vault::system().unwrap_or_else(|e| Box::new(vault::Missing(e)));
    let cal = Arc::new(Calendar::new(app, Connection::open(&file)?, vault, Box::new(Dav::new()?), Box::new(Real)).map_err(anyhow::Error::msg)?);
    let mut svc = Service::new("calendar");
    let topic = svc.topic("events", json!({ "events": [], "accounts": [], "error": null }));
    let wake = Wake::new();
    // Until reading is allowed, the topic stays empty. A `range` asks again.
    let readable = Arc::new(AtomicBool::new(false));

    let (c, w, r) = (cal.clone(), wake.clone(), readable.clone());
    svc.method("range", move |a: Value| {
        let (c, w, r) = (c.clone(), w.clone(), r.clone());
        async move {
            let chosen = match (a["from"].as_str(), a["to"].as_str()) {
                (Some(from), Some(to)) => {
                    let (from, to) = range(from, to).map_err(Error::msg)?;
                    Range::Fixed(from, to)
                }
                _ => Range::Today,
            };
            unblock(move || c.set_range(chosen)).await.map_err(Error::msg)?;
            r.store(true, Ordering::SeqCst);
            w.wake();
            Ok(Value::Null)
        }
    });
    let c = cal.clone();
    svc.method("events", move |a: Between| {
        let c = c.clone();
        async move {
            unblock(move || {
                let (from, to) = range(&a.from, &a.to)?;
                c.events(from, to)
            })
            .await
            .map_err(Error::msg)
        }
    });
    let (c, w) = (cal.clone(), wake.clone());
    svc.method("addAccount", move |a: AddAccount| {
        let (c, w) = (c.clone(), w.clone());
        async move {
            let added = unblock(move || c.add_account(&a.server, &a.username, &a.password, a.label.as_deref())).await.map_err(Error::msg)?;
            w.wake();
            Ok(added)
        }
    });
    let (c, w) = (cal.clone(), wake.clone());
    svc.method("removeAccount", move |a: Id| {
        let (c, w) = (c.clone(), w.clone());
        async move {
            let had = unblock(move || c.remove_account(&a.id)).await.map_err(Error::msg)?;
            w.wake();
            Ok(had)
        }
    });
    let (c, w) = (cal.clone(), wake.clone());
    svc.method("create", move |a: Create| {
        let (c, w) = (c.clone(), w.clone());
        async move {
            let made = unblock(move || c.create(&a.calendar, &a.draft)).await.map_err(Error::msg)?;
            w.wake();
            Ok(made)
        }
    });
    let (c, w) = (cal.clone(), wake.clone());
    svc.method("update", move |a: Update| {
        let (c, w) = (c.clone(), w.clone());
        async move {
            let changed = unblock(move || c.update(&a.id, &a.draft)).await.map_err(Error::msg)?;
            w.wake();
            Ok(changed)
        }
    });

    svc.run(async move {
        let c = cal.clone();
        match unblock(move || c.may_read()).await {
            Ok(()) => readable.store(true, Ordering::SeqCst),
            Err(e) => {
                topic.publish(json!({ "events": [], "accounts": [], "error": e }));
            }
        }
        loop {
            if readable.load(Ordering::SeqCst) {
                let c = cal.clone();
                // What the cache has first, then what the server says.
                let shown = unblock(move || c.snapshot()).await;
                if let Ok(s) = shown {
                    topic.publish(s);
                }
                let c = cal.clone();
                let synced = unblock(move || c.sync().and_then(|()| c.snapshot())).await;
                topic.publish(synced.unwrap_or_else(|e| json!({ "events": [], "accounts": [], "error": e })));
            }
            wake.wait_for(SYNC_EVERY).await;
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Denial;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Seen {
        asked: Mutex<Vec<(String, String)>>,
        told: Mutex<Vec<Value>>,
        puts: Mutex<Vec<(String, String, Option<String>)>>,
        fetched: Mutex<Vec<String>>,
    }

    #[derive(Default)]
    struct Server {
        password: String,
        calendars: Vec<(String, String)>,
        events: Mutex<HashMap<String, Vec<Fetched>>>,
        down: AtomicBool,
    }

    struct FakeHost {
        deny: Option<&'static str>,
        seen: Arc<Seen>,
    }

    impl Host for FakeHost {
        fn allowed(&self, _method: &str, permission: &str, _title: &str, scope: &str) -> Verdict {
            self.seen.asked.lock().unwrap().push((permission.into(), scope.into()));
            if self.deny == Some(permission) { Err(Denial::Person) } else { Ok(()) }
        }

        fn tell(&self, op: Value) {
            self.seen.told.lock().unwrap().push(op);
        }
    }

    struct FakeRemote {
        server: Arc<Server>,
        seen: Arc<Seen>,
    }

    impl FakeRemote {
        fn check(&self, l: &Login) -> Result<(), String> {
            if self.server.down.load(Ordering::SeqCst) {
                return Err("server: connection failed".into());
            }
            if l.password != self.server.password {
                return Err("unauthorized: wrong password".into());
            }
            Ok(())
        }
    }

    impl Remote for FakeRemote {
        fn calendars(&self, l: &Login) -> Result<Vec<(String, String)>, String> {
            self.check(l)?;
            Ok(self.server.calendars.clone())
        }

        fn events(&self, l: &Login, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Fetched>, String> {
            self.check(l)?;
            self.seen.fetched.lock().unwrap().push(calendar.into());
            let all = self.server.events.lock().unwrap().get(calendar).cloned().unwrap_or_default();
            Ok(all.into_iter().filter(|f| f.events.iter().any(|e| e.overlaps(from, to))).collect())
        }

        fn put(&self, l: &Login, url: &str, ics: &str, if_match: Option<&str>) -> Result<Option<String>, String> {
            self.check(l)?;
            self.seen.puts.lock().unwrap().push((url.into(), ics.into(), if_match.map(str::to_string)));
            Ok(Some("\"e2\"".into()))
        }
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn event(uid: &str, start: &str, end: &str) -> Event {
        Event { uid: uid.into(), summary: uid.to_uppercase(), start: at(start), end: at(end), all_day: false, location: None, description: None, recurrence_id: None }
    }

    const HOME: &str = "https://dav.example/cal/home/";
    const WORK: &str = "https://dav.example/cal/work/";

    fn server() -> Arc<Server> {
        let s = Server { password: "pw".into(), calendars: vec![(HOME.into(), "Casa".into()), (WORK.into(), "Trabalho".into())], ..Default::default() };
        Arc::new(s)
    }

    /// One app's provider on a shared vault, cache and server.
    struct World {
        vault: Arc<vault::Memory>,
        server: Arc<Server>,
        db: PathBuf,
        _dir: tempfile::TempDir,
    }

    struct Shared<V: ?Sized>(Arc<V>);

    impl Vault for Shared<vault::Memory> {
        fn get(&self, owner: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
            self.0.get(owner, name)
        }
        fn set(&self, owner: &str, name: &str, value: &[u8]) -> Result<(), String> {
            self.0.set(owner, name, value)
        }
        fn delete(&self, owner: &str, name: &str) -> Result<bool, String> {
            self.0.delete(owner, name)
        }
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self { vault: Arc::default(), server: server(), db: dir.path().join("calendar.db"), _dir: dir }
        }

        fn app(&self, app: &str, deny: Option<&'static str>) -> (Calendar, Arc<Seen>) {
            let seen = Arc::new(Seen::default());
            let remote = FakeRemote { server: self.server.clone(), seen: seen.clone() };
            let host = FakeHost { deny, seen: seen.clone() };
            let cal = Calendar::new(app.into(), Connection::open(&self.db).unwrap(), Box::new(Shared(self.vault.clone())), Box::new(remote), Box::new(host)).unwrap();
            (cal, seen)
        }
    }

    fn draft(summary: &str, start: &str, end: Option<&str>) -> Draft {
        Draft { summary: summary.into(), start: start.into(), end: end.map(str::to_string), all_day: false, location: None, description: None }
    }

    #[test]
    fn an_account_keeps_its_password_in_the_vault_of_the_app_that_connected_it() {
        let w = World::new();
        let (fuchico, seen) = w.app("fuchico", None);
        let added = fuchico.add_account("https://dav.example", "ana", "pw", Some("Pessoal")).unwrap();
        let id = added["id"].as_str().unwrap().to_string();
        assert_eq!(added["calendars"].as_array().unwrap().len(), 2);
        assert_eq!(*seen.asked.lock().unwrap(), [(ACCOUNT.to_string(), "https://dav.example".to_string())]);
        assert_eq!(w.vault.get("fuchico", &secret_of(&id)).unwrap().as_deref(), Some(&b"pw"[..]));
        assert_eq!(seen.told.lock().unwrap()[0]["op"], "secret-saved");

        let dump: String = fuchico.cache.db().query_row("SELECT group_concat(id || owner || label || server || username) FROM accounts", [], |r| r.get(0)).unwrap();
        assert!(!dump.contains("pw"), "the cache holds no password");
        let listing = fuchico.cache.listing().unwrap();
        assert_eq!(listing[0]["label"], "Pessoal");
        assert!(listing[0].get("username").is_none());

        let wrong = fuchico.add_account("https://dav.example", "ana", "nope", None).unwrap_err();
        assert!(wrong.starts_with("unauthorized"), "{wrong}");
        assert_eq!(fuchico.cache.accounts().unwrap().len(), 1, "a refused password connects nothing");
    }

    #[test]
    fn a_password_goes_only_over_tls_or_to_this_machine() {
        let w = World::new();
        let (app, seen) = w.app("fuchico", None);
        assert!(app.add_account("http://dav.example", "ana", "pw", None).unwrap_err().starts_with("invalid-server"));
        assert!(app.add_account("http://localhost.evil.example", "ana", "pw", None).unwrap_err().starts_with("invalid-server"));
        assert!(seen.asked.lock().unwrap().is_empty(), "refused before anyone is asked");
        app.add_account("http://localhost:5232/", "ana", "pw", None).unwrap();
    }

    #[test]
    fn the_range_shows_what_the_server_has_and_another_app_sees_it_too() {
        let w = World::new();
        let (fuchico, _) = w.app("fuchico", None);
        fuchico.add_account("https://dav.example", "ana", "pw", None).unwrap();
        w.server.events.lock().unwrap().insert(
            HOME.into(),
            vec![
                Fetched { href: format!("{HOME}a.ics"), etag: Some("\"1\"".into()), events: vec![event("dentista", "2026-11-08T13:00:00Z", "2026-11-08T14:00:00Z")] },
                Fetched { href: format!("{HOME}b.ics"), etag: Some("\"1\"".into()), events: vec![event("depois", "2026-11-20T13:00:00Z", "2026-11-20T14:00:00Z")] },
            ],
        );
        let (from, to) = (at("2026-11-08T00:00:00Z"), at("2026-11-09T00:00:00Z"));
        fuchico.set_range(Range::Fixed(from, to)).unwrap();
        fuchico.sync().unwrap();
        let shown = fuchico.events(from, to).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!((shown[0]["summary"].as_str(), shown[0]["calendarName"].as_str()), (Some("DENTISTA"), Some("Casa")));
        assert_eq!(shown[0]["occurrence"], false);

        // Another app reads the same cache, asking its own question, and the
        // index hears whose password was used for whom.
        let (sidebar, seen) = w.app("sidebar", None);
        assert_eq!(sidebar.events(from, to).unwrap().len(), 1);
        sidebar.set_range(Range::Fixed(from, to)).unwrap();
        sidebar.sync().unwrap();
        assert!(seen.asked.lock().unwrap().iter().all(|(p, s)| p == READ && s == ALL));
        let used = seen.told.lock().unwrap().iter().find(|op| op["op"] == "secret-used").cloned().unwrap();
        assert_eq!((used["owner"].as_str(), used["by"].as_str()), (Some("fuchico"), Some("sidebar")));

        // Deleted on the server: gone from the cache on the next sync.
        w.server.events.lock().unwrap().get_mut(HOME).unwrap().remove(0);
        sidebar.sync().unwrap();
        assert!(sidebar.events(from, to).unwrap().is_empty());
    }

    #[test]
    fn reading_denied_shows_nothing() {
        let w = World::new();
        let (fuchico, _) = w.app("fuchico", None);
        fuchico.add_account("https://dav.example", "ana", "pw", None).unwrap();
        let (other, _) = w.app("other", Some(READ));
        let (from, to) = (at("2026-11-08T00:00:00Z"), at("2026-11-09T00:00:00Z"));
        assert!(other.events(from, to).unwrap_err().starts_with("denied/"));
        assert!(other.set_range(Range::Fixed(from, to)).is_err());
    }

    #[test]
    fn a_server_that_is_down_keeps_the_cache_and_says_why() {
        let w = World::new();
        let (app, _) = w.app("fuchico", None);
        app.add_account("https://dav.example", "ana", "pw", None).unwrap();
        w.server.events.lock().unwrap().insert(
            WORK.into(),
            vec![Fetched { href: format!("{WORK}x.ics"), etag: None, events: vec![event("reunião", "2026-11-08T15:00:00Z", "2026-11-08T16:00:00Z")] }],
        );
        let (from, to) = (at("2026-11-08T00:00:00Z"), at("2026-11-09T00:00:00Z"));
        app.set_range(Range::Fixed(from, to)).unwrap();
        app.sync().unwrap();
        w.server.down.store(true, Ordering::SeqCst);
        app.sync().unwrap();
        assert_eq!(app.events(from, to).unwrap().len(), 1, "what was fetched stays");
        let listing = app.cache.listing().unwrap();
        assert!(listing[0]["error"].as_str().unwrap().contains("connection failed"));
        assert!(listing[0]["synced"].is_string(), "the last time it worked");
    }

    #[test]
    fn an_occurrence_is_not_changed_and_an_event_is_changed_against_its_etag() {
        let w = World::new();
        let (app, seen) = w.app("fuchico", None);
        app.add_account("https://dav.example", "ana", "pw", None).unwrap();
        let mut daily = event("daily", "2026-11-08T12:00:00Z", "2026-11-08T12:15:00Z");
        daily.recurrence_id = Some(daily.start);
        w.server.events.lock().unwrap().insert(
            HOME.into(),
            vec![
                Fetched { href: format!("{HOME}d.ics"), etag: Some("\"s\"".into()), events: vec![daily] },
                Fetched { href: format!("{HOME}a.ics"), etag: Some("\"1\"".into()), events: vec![event("dentista", "2026-11-08T13:00:00Z", "2026-11-08T14:00:00Z")] },
            ],
        );
        let (from, to) = (at("2026-11-08T00:00:00Z"), at("2026-11-09T00:00:00Z"));
        app.set_range(Range::Fixed(from, to)).unwrap();
        app.sync().unwrap();
        let shown = app.events(from, to).unwrap();
        let occurrence = shown.iter().find(|e| e["occurrence"] == true).unwrap();
        assert!(occurrence["id"].as_str().unwrap().contains('#'));

        let asked = seen.asked.lock().unwrap().len();
        let refused = app.update(occurrence["id"].as_str().unwrap(), &draft("x", "2026-11-08T12:00:00Z", None)).unwrap_err();
        assert!(refused.starts_with("occurrence"), "{refused}");
        assert_eq!(seen.asked.lock().unwrap().len(), asked, "refused before anyone is asked");

        app.update(&format!("{HOME}a.ics"), &draft("Dentista, 14h", "2026-11-08T14:00:00Z", None)).unwrap();
        let (url, ics, if_match) = seen.puts.lock().unwrap().last().cloned().unwrap();
        assert_eq!((url.as_str(), if_match.as_deref()), (format!("{HOME}a.ics").as_str(), Some("\"1\"")));
        assert!(ics.contains("UID:dentista"), "the same resource, the same uid");
        let now = app.events(from, to).unwrap();
        let changed = now.iter().find(|e| e["id"] == format!("{HOME}a.ics").as_str()).unwrap();
        assert_eq!(changed["summary"], "Dentista, 14h");
        let etag: Option<String> = app.cache.db().query_row("SELECT etag FROM events WHERE href = ?1", [format!("{HOME}a.ics")], |r| r.get(0)).unwrap();
        assert_eq!(etag.as_deref(), Some("\"e2\""), "the next change is against the server's new version");
    }

    #[test]
    fn create_asks_to_write_in_that_calendar_and_lands_in_the_cache() {
        let w = World::new();
        let (app, seen) = w.app("fuchico", None);
        app.add_account("https://dav.example", "ana", "pw", None).unwrap();
        let made = app.create(WORK, &draft("Planejamento", "2026-11-09T10:00:00Z", Some("2026-11-09T11:00:00Z"))).unwrap();
        let id = made["id"].as_str().unwrap();
        assert!(id.starts_with(WORK) && id.ends_with(".ics"));
        assert!(seen.asked.lock().unwrap().contains(&(WRITE.to_string(), WORK.to_string())));
        let (url, _, if_match) = seen.puts.lock().unwrap()[0].clone();
        assert_eq!((url.as_str(), if_match), (id, None), "a create never replaces");
        let shown = app.events(at("2026-11-09T00:00:00Z"), at("2026-11-10T00:00:00Z")).unwrap();
        assert_eq!(shown[0]["summary"], "Planejamento");

        assert!(app.create("https://elsewhere.example/cal/", &draft("x", "2026-11-09T10:00:00Z", None)).unwrap_err().starts_with("no-calendar"));
        let (denied, seen) = w.app("other", Some(WRITE));
        assert!(denied.create(WORK, &draft("x", "2026-11-09T10:00:00Z", None)).unwrap_err().starts_with("denied/"));
        assert!(seen.puts.lock().unwrap().is_empty());
    }

    #[test]
    fn an_all_day_event_is_this_machines_day() {
        let e = Event { all_day: true, ..event("feriado", "2026-11-15T00:00:00Z", "2026-11-16T00:00:00Z") };
        let local = local_days(e);
        let d = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        assert_eq!((local.start, local.end), (midnight(d), midnight(d + Span::days(1))));
        assert!(local.overlaps(midnight(d), midnight(d + Span::days(1))));
        assert!(!local.overlaps(midnight(d + Span::days(1)), midnight(d + Span::days(2))), "not the next day, in any zone");
        let day = Draft { all_day: true, ..draft("Feriado", "2026-11-15", None) }.parse().unwrap();
        assert_eq!((day.start, day.end), (at("2026-11-15T00:00:00Z"), at("2026-11-16T00:00:00Z")));
    }

    #[test]
    fn only_the_app_that_connected_an_account_removes_it() {
        let w = World::new();
        let (fuchico, _) = w.app("fuchico", None);
        let id = fuchico.add_account("https://dav.example", "ana", "pw", None).unwrap()["id"].as_str().unwrap().to_string();
        let (other, _) = w.app("other", None);
        assert!(other.remove_account(&id).unwrap_err().starts_with("not-yours"));
        assert!(fuchico.remove_account(&id).unwrap());
        assert_eq!(w.vault.get("fuchico", &secret_of(&id)).unwrap(), None);
        assert!(fuchico.cache.listing().unwrap().as_array().unwrap().is_empty());
    }

    #[test]
    fn times_and_ranges_are_read_as_a_caller_writes_them() {
        assert_eq!(instant("2026-11-08T13:00:00Z").unwrap(), at("2026-11-08T13:00:00Z"));
        assert_eq!(instant("2026-11-08").unwrap(), midnight(NaiveDate::from_ymd_opt(2026, 11, 8).unwrap()));
        assert!(instant("amanhã").is_err());
        assert!(range("2026-11-09", "2026-11-08").is_err());
        assert!(range("2026-01-01", "2028-01-01").is_err(), "at most a year");
        assert!(Draft { summary: " ".into(), ..draft("", "2026-11-08", None) }.parse().is_err());
    }
}

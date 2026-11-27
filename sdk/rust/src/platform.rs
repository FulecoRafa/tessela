//! For an app with a binary of its own (docs/adr/0027): Tessela when it is
//! there, and nothing when it is not. Blocking and std-only, so an app on any
//! runtime (or none) can ask once at start and go on either way.
//!
//! ```no_run
//! match tessela_service::platform::detect() {
//!     Some(mut tessela) => {
//!         let services = tessela.attach(&["calendar", "secrets"]).unwrap();
//!         let mut calendar = tessela_service::platform::Client::connect(services.join("calendar.sock")).unwrap();
//!         let today = calendar.get("events").unwrap();
//!         # let _ = today;
//!     }
//!     None => { /* by hand: the app's own config, its own keyring */ }
//! }
//! ```
//!
//! Two ways in, one answer. Started by `tessela open <app>`, the app holds a
//! connection the broker opened for it (`TESSELA_BROKER_FD`). Started by
//! itself, it connects and says `hello`: the broker asks the kernel which
//! binary connected and looks for the installed app whose `[native] binary`
//! that is. Either way every request on the connection is that app's.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

/// How long the broker has to answer anything but a question to the person.
const REPLY_WITHIN: Duration = Duration::from_secs(10);
/// A reply longer than this ends the connection.
const MAX_REPLY: u64 = 4 << 20;

/// Who the broker says this app is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Me {
    pub app: String,
    #[serde(default)]
    pub id: Option<String>,
    /// `"trusted"` or `"system"`: a native app is never confined.
    pub trust: String,
    /// Someone let it run (`tessela run`, or `tessela open`, asked once).
    /// Until then the broker asks the person about each permission.
    pub approved: bool,
    /// `"launched"` (by `tessela open`) or `"peer"` (it connected by itself).
    pub how: String,
    /// Where the providers it attaches put their sockets.
    pub services: PathBuf,
}

/// A connection to the broker that is this app.
pub struct Tessela {
    conn: BufReader<UnixStream>,
    me: Me,
}

/// Tessela, if it runs and this binary is an installed app; `None` otherwise,
/// for the app to do the work by hand. [`connect`] says why not.
pub fn detect() -> Option<Tessela> {
    connect().ok()
}

/// Like [`detect`], with the reason when there is no Tessela for this app.
pub fn connect() -> io::Result<Tessela> {
    if let Some(conn) = inherited() {
        return Tessela::open(conn, &json!({ "op": "who" }));
    }
    let conn = broker()?;
    let mut hello = json!({ "op": "hello" });
    if let Ok(token) = std::fs::read_to_string(runtime().join("broker.token")) {
        hello["token"] = json!(token.trim());
    }
    Tessela::open(conn, &hello)
}

/// `$XDG_RUNTIME_DIR/tessela` (the temp dir without one: per user on macOS).
fn runtime() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("tessela")
}

/// The connection `tessela open` left this process: `TESSELA_BROKER_FD` is
/// `<fd>:<pid>`, and only that pid has it (a child sees the variable, not the
/// descriptor).
fn inherited() -> Option<UnixStream> {
    let var = std::env::var("TESSELA_BROKER_FD").ok()?;
    let (fd, pid) = var.split_once(':')?;
    let (fd, pid): (i32, u32) = (fd.parse().ok()?, pid.parse().ok()?);
    if pid != std::process::id() || fd < 3 {
        return None;
    }
    // SAFETY: fstat writes into a struct of its own size.
    let socket = unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK
    };
    if !socket {
        return None;
    }
    // SAFETY: a socket this process was handed and nothing else owns.
    let conn = unsafe { UnixStream::from_raw_fd(fd) };
    // Not for what this app starts in turn.
    // SAFETY: fcntl on the descriptor just taken.
    unsafe { libc::fcntl(conn.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(conn)
}

/// The broker's socket; started first when `tessela` is installed and it is
/// not running, as the `tessela` command does.
fn broker() -> io::Result<UnixStream> {
    let sock = runtime().join("broker.sock");
    if let Ok(c) = UnixStream::connect(&sock) {
        return Ok(c);
    }
    let Some(tessela) = on_path("tessela") else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no tessela: neither a broker running nor the command"));
    };
    let mut c = Command::new(tessela);
    c.arg("broker").env_remove("TESSELA_APP").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut started = c.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match UnixStream::connect(&sock) {
            Ok(conn) => {
                // A broker that went on is the session's; one that ended is reaped.
                std::thread::spawn(move || started.wait());
                return Ok(conn);
            }
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) if matches!(started.try_wait(), Ok(Some(s)) if !s.success()) => {
                return Err(io::Error::other("tessela broker did not start"));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// One line out, one line back.
fn exchange(conn: &mut BufReader<UnixStream>, req: &Value) -> io::Result<Value> {
    writeln!(conn.get_ref(), "{req}")?;
    let mut line = String::new();
    if conn.by_ref().take(MAX_REPLY).read_line(&mut line)? == 0 || !line.ends_with('\n') {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "tessela closed the connection"));
    }
    let v: Value = serde_json::from_str(&line).map_err(io::Error::other)?;
    match v.get("error").and_then(Value::as_str) {
        Some(e) => Err(io::Error::other(e.to_string())),
        None => Ok(v),
    }
}

/// What the app may be asked about, as the person will read it.
#[derive(Debug, Clone, Default)]
pub struct Ask {
    /// The provider the permission is of (`"calendar"`), or the app's own name
    /// for one of its own.
    pub provider: String,
    pub method: String,
    pub permission: String,
    /// The question as the person reads it.
    pub title: String,
    pub scope: String,
}

impl Tessela {
    fn open(conn: UnixStream, first: &Value) -> io::Result<Self> {
        conn.set_read_timeout(Some(REPLY_WITHIN))?;
        let mut conn = BufReader::new(conn);
        let greeting = exchange(&mut conn, first)?;
        let me = serde_json::from_value(greeting).map_err(io::Error::other)?;
        Ok(Self { conn, me })
    }

    pub fn me(&self) -> &Me {
        &self.me
    }

    /// Ask the broker who this app is again (`approved` may have changed).
    pub fn who(&mut self) -> io::Result<&Me> {
        let v = exchange(&mut self.conn, &json!({ "op": "who" }))?;
        self.me = serde_json::from_value(v).map_err(io::Error::other)?;
        Ok(&self.me)
    }

    /// Start official providers for this app (`"calendar"`, `"secrets"`, ...),
    /// under its name; they stop when this connection closes. Their sockets
    /// are `<returned dir>/<name>.sock`.
    pub fn attach(&mut self, providers: &[&str]) -> io::Result<PathBuf> {
        let v = exchange(&mut self.conn, &json!({ "op": "attach", "providers": providers }))?;
        let dir = v["services"].as_str().ok_or_else(|| io::Error::other("attach: no services in the answer"))?;
        Ok(PathBuf::from(dir))
    }

    /// Whether the person lets this app do `ask`. It may wait while they decide.
    pub fn check(&mut self, ask: &Ask) -> io::Result<bool> {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        let req = json!({ "op": "check", "provider": ask.provider, "method": ask.method,
                          "permission": ask.permission, "title": ask.title, "scope": ask.scope,
                          "wayland": env("WAYLAND_DISPLAY"), "x11": env("DISPLAY") });
        // The person may take their time.
        self.conn.get_ref().set_read_timeout(None)?;
        let v = exchange(&mut self.conn, &req);
        self.conn.get_ref().set_read_timeout(Some(REPLY_WITHIN))?;
        Ok(v?["allow"] == true)
    }
}

/// A blocking client for one service socket (a provider, or a plugin's).
pub struct Client {
    conn: BufReader<UnixStream>,
    next: u64,
}

impl Client {
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        let conn = UnixStream::connect(path)?;
        conn.set_read_timeout(Some(Duration::from_secs(60)))?;
        Ok(Self { conn: BufReader::new(conn), next: 1 })
    }

    fn request(&mut self, mut req: Value) -> io::Result<Value> {
        let id = self.next;
        self.next += 1;
        req["id"] = json!(id);
        writeln!(self.conn.get_ref(), "{req}")?;
        loop {
            let mut line = String::new();
            if self.conn.by_ref().take(MAX_REPLY).read_line(&mut line)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the service closed the connection"));
            }
            let v: Value = serde_json::from_str(&line).map_err(io::Error::other)?;
            if v["id"] != id {
                continue;
            }
            return match v.get("error") {
                Some(e) => Err(io::Error::other(e.as_str().map(String::from).unwrap_or_else(|| e.to_string()))),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
        }
    }

    pub fn call(&mut self, method: &str, args: Value) -> io::Result<Value> {
        self.request(json!({ "op": "call", "method": method, "args": args }))
    }

    pub fn get(&mut self, path: &str) -> io::Result<Value> {
        self.request(json!({ "op": "get", "path": path }))
    }
}

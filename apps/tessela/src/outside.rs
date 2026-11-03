//! The part of a confined app that stays out of its sandbox (docs/adr/0024).
//!
//! A domain passes to whatever its process starts, so a runner that started its
//! providers would have them confined too, and they exist to do what it may not.
//! So before going in, while it is still one thread, the runner forks:
//!
//! ```text
//!  tessela run (confined) ── services/*.sock ──▶ provider files, gate ──▶ broker
//!        │                                        ▲ (started by this)
//!        └── socket pair ──▶ what stayed out ─────┘
//! ```
//!
//! What stayed out started with what the manifest said, read before the fork, and
//! the name it had then. It takes no command to start anything, so there is no
//! request a compromised runner could change: which providers run, under which app's
//! name, and that the gate stands before the app's own provider, were settled before
//! the runner had any guest in it. All it hears on the pair is one thing, and that is
//! the app's own, checked here against the manifest:
//!
//! ```text
//! → {"name":"open-folder","params":{...}}           an intent of this app
//! ← {"delivered":true} | {"delivered":false,"error":"..."}
//! ```
//!
//! Because a widget cannot start the app that offers it, nor reach its socket. And it
//! tells the runner what it can no longer ask: `{"scheme":"dark"}` (the portal's,
//! or what the user chose over it) and `{"plugins":{...}}`, and, for a devtools
//! console, what it logs: `{"log":"INFO","text":"..."}`. The log the runner writes
//! to is kept short from here, as it cannot be opened from inside.
//!
//! It ends when the pair closes, which the runner dying also does, stopping the
//! plugins. Signals for the whole group (Ctrl-C, a service manager) are the runner's to
//! act on: it flushes its state and dies of them, and the pair closes then.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, unbounded};
use serde_json::{Value, json};
use tessela::desktop::Context;

use crate::intents::Intents;
use crate::plugins::{PluginStatus, Plugins};
use crate::project::Project;

/// The longest line either side reads: more than this closes the pair.
const MAX_LINE: u64 = 1 << 20;
const PLUGINS_EVERY: Duration = Duration::from_secs(1);

/// What the run needs of this side, beyond the plugins.
pub struct Wants {
    /// A devtools console is listening, on the other side.
    pub console: bool,
    /// Someone looks at this app, so it follows the `colorScheme` setting, which
    /// starts the broker if it is not there.
    pub setting: bool,
}

/// How what is logged here reaches the console, when one is listening.
static CONSOLE: OnceLock<Box<dyn Fn(log::Level, &str) + Send + Sync>> = OnceLock::new();

/// For the logger: a line logged on this side.
pub fn to_console(level: log::Level, text: &str) {
    if let Some(tell) = CONSOLE.get() {
        tell(level, text);
    }
}

/// The runner's end.
pub struct Relay {
    /// The process that stayed out.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub outside: i32,
    conn: UnixStream,
    /// One question at a time: the answers have no name on them.
    asking: Mutex<()>,
    answers: (Sender<Result<(), String>>, Receiver<Result<(), String>>),
    scheme: (Sender<String>, Receiver<String>),
    plugins: Arc<Mutex<BTreeMap<String, PluginStatus>>>,
}

/// Forks. In the runner this returns; the other side never does. The caller is
/// on the process's only thread, which fork would otherwise leave half-held locks of.
pub fn start(project: &Project, offers: &Arc<Intents>, services: &Path, lock: Option<RawFd>, wants: Wants) -> anyhow::Result<Relay> {
    let threads = std::fs::read_dir("/proc/self/task").map(Iterator::count).unwrap_or(1);
    anyhow::ensure!(threads == 1, "a sandbox needs to start on one thread, and this process has {threads}");
    let (ours, theirs) = UnixStream::pair().context("a socket pair")?;
    // SAFETY: one thread, so nothing is left half done on the other side.
    match unsafe { libc::fork() } {
        -1 => anyhow::bail!("fork: {}", std::io::Error::last_os_error()),
        0 => {
            drop(ours);
            // The run's lock stays with the run: restarting it after it died
            // does not wait for this side to finish stopping plugins.
            if let Some(lock) = lock {
                // SAFETY: inherited, and nobody here uses it. Closing leaves the
                // lock with the runner's copy of the descriptor.
                unsafe { libc::close(lock) };
            }
            stay_outside(theirs, project, offers, services, wants)
        }
        outside => Ok(Relay {
            outside,
            conn: ours,
            asking: Mutex::new(()),
            answers: unbounded(),
            scheme: unbounded(),
            plugins: Arc::default(),
        }),
    }
}

/// Not ignoring: that would pass on to the plugins through exec, and they are
/// stopped with one of these. A handler goes away there.
extern "C" fn left_to_the_runner(_: libc::c_int) {}

fn stay_outside(conn: UnixStream, project: &Project, offers: &Arc<Intents>, services: &Path, wants: Wants) -> ! {
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler does nothing.
        unsafe {
            // What started this asked for it to be ignored (nohup, `&` in a script).
            if libc::signal(sig, left_to_the_runner as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN);
            }
        }
    }
    #[cfg(target_os = "linux")]
    // SAFETY: a valid name, for the thread that is this process.
    unsafe {
        libc::prctl(libc::PR_SET_NAME, c"tessela-outside".as_ptr());
    }
    // The runner's stdin and stdout may be a widget's pipes, whose end means the
    // end of the widget. Its stderr is what plugins should be logging to anyway.
    if let Ok(null) = std::fs::File::options().read(true).write(true).open("/dev/null") {
        // SAFETY: valid descriptors.
        unsafe {
            libc::dup2(null.as_raw_fd(), 0);
            libc::dup2(null.as_raw_fd(), 1);
        }
    }
    project.keep_stderr_log_short();
    let out = Arc::new(Mutex::new(conn.try_clone().expect("the other half of a socket pair")));

    let tell = {
        let out = out.clone();
        move |v: Value| {
            let _ = writeln!(out.lock().unwrap(), "{v}");
        }
    };
    if wants.console {
        let tell = tell.clone();
        let _ = CONSOLE.set(Box::new(move |level, text| tell(json!({ "log": level.as_str(), "text": text }))));
    }
    let plugins = Arc::new(Plugins::start(&project.plugins, &project.root, services));
    let context = Arc::new(Context::new(None));
    if wants.setting {
        crate::follow_scheme_setting(context.clone());
    }
    let forward = |values: Receiver<String>, key: &'static str| {
        let tell = tell.clone();
        std::thread::spawn(move || {
            for v in values {
                tell(json!({ key: v }));
            }
        });
    };
    forward(context.color_scheme(), "scheme");
    {
        let (tell, plugins) = (tell.clone(), plugins.clone());
        std::thread::spawn(move || {
            let mut told = String::new();
            loop {
                let now = json!({ "plugins": plugins.status() }).to_string();
                if now != told {
                    tell(serde_json::from_str(&now).unwrap_or_default());
                    told = now;
                }
                std::thread::sleep(PLUGINS_EVERY);
            }
        });
    }

    // Apart from the reading: delivering can take seconds, and the pair closing has
    // to be heard meanwhile. One at a time, as there is one runner, which waits.
    let (ask, asked) = bounded::<String>(1);
    {
        let (tell, offers) = (tell.clone(), offers.clone());
        std::thread::spawn(move || {
            for line in asked {
                let done = serde_json::from_str::<Value>(&line).map_err(|e| e.to_string()).and_then(|req| {
                    let name = req["name"].as_str().ok_or("missing name")?;
                    offers.deliver_from_outside(name, &req["params"])
                });
                tell(match done {
                    Ok(()) => json!({ "delivered": true }),
                    Err(error) => json!({ "delivered": false, "error": error }),
                });
            }
        });
    }
    let mut lines = BufReader::new(conn);
    loop {
        let mut line = String::new();
        let read = (&mut lines).take(MAX_LINE).read_line(&mut line);
        if !matches!(read, Ok(n) if n > 0) || !line.ends_with('\n') {
            break;
        }
        if matches!(ask.try_send(line), Err(TrySendError::Full(_))) {
            tell(json!({ "delivered": false, "error": "still delivering the last one" }));
        }
    }
    plugins.stop();
    std::process::exit(0)
}

impl Relay {
    /// From here on it hears what comes, on a thread of its own, so only once in
    /// the sandbox. Without the other side it has no providers and no way to get
    /// them back, so losing it ends the app, saying why.
    pub fn listen(self: &Arc<Self>) -> anyhow::Result<()> {
        let this = self.clone();
        let conn = self.conn.try_clone()?;
        std::thread::Builder::new().name("relay".into()).spawn(move || {
            let mut lines = BufReader::new(conn);
            loop {
                let mut line = String::new();
                let read = (&mut lines).take(MAX_LINE).read_line(&mut line);
                if !matches!(read, Ok(n) if n > 0) {
                    log::error!("what runs outside the sandbox (providers, gate) is gone: stopping");
                    std::process::exit(1);
                }
                let Ok(told) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(s) = told["scheme"].as_str() {
                    let _ = this.scheme.0.send(s.to_string());
                } else if let Some(p) = told.get("plugins") {
                    if let Ok(status) = serde_json::from_value(p.clone()) {
                        *this.plugins.lock().unwrap() = status;
                    }
                } else if let Some(level) = told["log"].as_str().and_then(|l| l.parse().ok()) {
                    if let Some(d) = crate::DEVTOOLS.get() {
                        d.host_log(level, told["text"].as_str().unwrap_or_default());
                    }
                } else if let Some(delivered) = told["delivered"].as_bool() {
                    let error = told["error"].as_str().unwrap_or("the app did not answer").to_string();
                    let _ = this.answers.0.send(if delivered { Ok(()) } else { Err(error) });
                }
            }
        })?;
        Ok(())
    }

    /// An intent of this app, delivered from outside. Waits, like delivering would.
    pub fn ask(&self, name: &str, params: &Value) -> Result<(), String> {
        let line = json!({ "name": name, "params": params }).to_string();
        // Longer would close the pair and end the app, for what is a refusal elsewhere.
        if line.len() as u64 >= MAX_LINE {
            return Err(format!("the parameters of '{name}' are too long"));
        }
        let _one = self.asking.lock().unwrap();
        writeln!(&self.conn, "{line}").map_err(|e| e.to_string())?;
        self.answers.1.recv().map_err(|e| e.to_string())?
    }

    pub fn scheme(&self) -> Receiver<String> {
        self.scheme.1.clone()
    }

    pub fn plugins(&self) -> BTreeMap<String, PluginStatus> {
        self.plugins.lock().unwrap().clone()
    }
}

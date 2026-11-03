//! Keeps a project's plugins (its services) running.
//!
//! Each plugin is a command run from the project directory with
//! `TESSELA_SERVICES_DIR` (and `MARATHON_SERVICES_DIR`, which the SDKs read)
//! pointing at the directory where it must create `<name>.sock`. Output goes
//! to the log, prefixed with the plugin's name. A plugin that exits is
//! restarted, waiting longer each time it dies quickly; all of them are
//! killed (with their children) when the runner exits. What a run left behind
//! at its sockets is cleared before each start, if nobody is listening there:
//! most languages do not remove theirs. Those that do remove it by its path, so
//! a run ends only once its plugins have, or the next run would lose its sockets
//! to them.
//!
//! A plugin may serve several services (one socket each) from one process;
//! `services = [...]` names them, so the runner can wait for their sockets
//! and devtools can tell which are up. A relative program path with a `/`
//! (`services/target/release/x`) is inside the project.

use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::project::PluginConfig;

const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Running at least this long resets the backoff.
const HEALTHY: Duration = Duration::from_secs(10);
/// Of a line a plugin prints, what reaches the log. It may print anything: this
/// is what is kept in memory for it.
const MAX_LINE: u64 = 64 * 1024;
/// How long a stop waits for the plugins to go. One that takes longer is killed:
/// left to it, it could hold its sockets, and the next run's, for as long as it liked.
pub const STOPPING: Duration = Duration::from_secs(2);

/// What devtools shows per plugin.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PluginStatus {
    pub pid: Option<u32>,
    pub starts: u32,
    /// How the last run ended (exit status or a spawn error).
    pub last_exit: Option<String>,
    /// The sockets it serves (declared, or the one named like it) and
    /// whether each exists.
    pub services: Vec<(String, bool)>,
}

pub struct Plugins {
    /// Declared services per plugin (or its own name), and where they live.
    serves: std::collections::BTreeMap<String, (Vec<String>, PathBuf)>,
    children: Arc<Mutex<Vec<(String, u32)>>>,
    status: Arc<Mutex<std::collections::BTreeMap<String, PluginStatus>>>,
    stopping: Arc<AtomicBool>,
}

fn spawn(name: &str, cfg: &PluginConfig, root: &Path, services: &Path) -> std::io::Result<Child> {
    let (program, args) = cfg
        .command
        .split_first()
        .ok_or_else(|| std::io::Error::other("empty command"))?;
    let services = cfg.services_dir.as_deref().unwrap_or(services);
    let program = resolve(root, program);
    let sandbox = cfg.sandbox.as_ref().map(|rules| crate::confine::Ruleset::for_plugin(rules, &program));
    let sandbox = sandbox.transpose().map_err(std::io::Error::other)?;
    let mut cmd = Command::new(&program);
    // The manifest's env first: it does not choose where a socket goes.
    cmd.args(args)
        .current_dir(root)
        .envs(&cfg.env)
        .env("TESSELA_SERVICES_DIR", services)
        .env("MARATHON_SERVICES_DIR", services)
        .env("TESSELA_PLUGIN", name)
        .env("PYTHONUNBUFFERED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // If the runner dies, even by SIGKILL, the kernel stops the plugin too.
    // Elsewhere a plugin on the Rust SDK watches its parent itself.
    // SAFETY: prctl and restrict are only system calls; nothing else runs before
    // exec. `sandbox` stays open until the spawn below is over.
    #[cfg(target_os = "linux")]
    unsafe {
        let domain = sandbox.as_ref().map(|s| s.raw());
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            domain.map_or(Ok(()), crate::confine::restrict)
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = sandbox;
    let mut child = cmd.spawn()?;
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as _),
    ]
    .into_iter()
    .flatten()
    {
        let name = name.to_string();
        thread::spawn(move || {
            each_line(stream, |line| log::info!(target: "tessela::plugin", "[{name}] {line}"));
        });
    }
    Ok(child)
}

/// A plugin's output, until it closes it. Whatever it prints: a line that is too
/// long is cut and one that is not text is shown as it can be, because stopping
/// here would leave it blocked on a full pipe.
fn each_line(stream: impl Read, mut each: impl FnMut(&str)) {
    let mut stream = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!((&mut stream).take(MAX_LINE).read_until(b'\n', &mut line), Ok(1..)) {
            return;
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        } else if stream.skip_until(b'\n').is_err() {
            return;
        }
        each(&String::from_utf8_lossy(&line));
    }
}

impl Plugins {
    pub fn start(
        plugins: &std::collections::BTreeMap<String, PluginConfig>,
        root: &Path,
        services: &Path,
    ) -> Self {
        let children: Arc<Mutex<Vec<(String, u32)>>> = Arc::default();
        let stopping = Arc::new(AtomicBool::new(false));
        let status: Arc<Mutex<std::collections::BTreeMap<String, PluginStatus>>> =
            Arc::new(Mutex::new(
                plugins
                    .keys()
                    .map(|n| (n.clone(), PluginStatus::default()))
                    .collect(),
            ));
        for (name, cfg) in plugins {
            let (name, cfg) = (name.clone(), cfg.clone());
            let (root, services): (PathBuf, PathBuf) = (root.to_path_buf(), services.to_path_buf());
            let (children, stopping, status) = (children.clone(), stopping.clone(), status.clone());
            thread::Builder::new()
                .name(format!("plugin-{name}"))
                .spawn(move || {
                    let (serves, dir) = served(&name, &cfg, &services);
                    let mut backoff = Duration::from_secs(1);
                    while !stopping.load(Ordering::Relaxed) {
                        let started = Instant::now();
                        clear_stale(&serves, &dir);
                        match spawn(&name, &cfg, &root, &services) {
                            Ok(mut child) => {
                                log::info!("plugin {name}: started (pid {})", child.id());
                                children.lock().unwrap().push((name.clone(), child.id()));
                                if let Some(s) = status.lock().unwrap().get_mut(&name) {
                                    s.pid = Some(child.id());
                                    s.starts += 1;
                                }
                                let exit = ended(child.wait());
                                let pid = child.id();
                                children.lock().unwrap().retain(|(_, p)| *p != pid);
                                if let Some(s) = status.lock().unwrap().get_mut(&name) {
                                    s.pid = None;
                                    s.last_exit = Some(exit.clone());
                                }
                                if stopping.load(Ordering::Relaxed) {
                                    break;
                                }
                                log::warn!("plugin {name}: {exit}");
                            }
                            Err(e) => {
                                if let Some(s) = status.lock().unwrap().get_mut(&name) {
                                    s.last_exit = Some(e.to_string());
                                }
                                log::warn!("plugin {name}: cannot start {:?}: {e}", cfg.command);
                            }
                        }
                        if started.elapsed() > HEALTHY {
                            backoff = Duration::from_secs(1);
                        }
                        thread::sleep(backoff);
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                    }
                })
                .expect("spawn plugin supervisor");
        }
        let serves = plugins.iter().map(|(n, c)| (n.clone(), served(n, c, services))).collect();
        Self {
            children,
            status,
            stopping,
            serves,
        }
    }

    /// Every configured plugin, running or not.
    pub fn status(&self) -> std::collections::BTreeMap<String, PluginStatus> {
        let mut all = self.status.lock().unwrap().clone();
        for (name, s) in all.iter_mut() {
            let (serves, dir) = &self.serves[name];
            s.services = services_up(serves, dir);
        }
        all
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let groups: Vec<(String, i32)> = self.children.lock().unwrap().drain(..).map(|(name, pid)| (name, pid as i32)).collect();
        for (name, group) in &groups {
            // The whole group: plugins may have children of their own.
            // SAFETY: plain syscall; a stale pid only fails with ESRCH.
            unsafe {
                libc::kill(-group, libc::SIGTERM);
            }
            log::info!("plugin {name}: stopped");
        }
        // A group is there while anyone in it is, whoever was asked first having gone or not.
        // SAFETY: plain syscall, signal 0 only asks.
        let there = |group: i32| unsafe { libc::kill(-group, 0) } == 0;
        let going = || self.status.lock().unwrap().values().any(|s| s.pid.is_some()) || groups.iter().any(|(_, g)| there(*g));
        let until = Instant::now() + STOPPING;
        while going() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        for (name, group) in groups.iter().filter(|(_, g)| there(*g)) {
            log::warn!("plugin {name}: did not stop in {STOPPING:?}, killing it");
            // SAFETY: as above, and the group was there a moment ago.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        // Killed, it only needs waiting for by its supervisor.
        let until = Instant::now() + Duration::from_millis(500);
        while going() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A relative program path with a `/` is relative to the project, whatever
/// the runner's own directory; a bare name is looked up in `PATH`.
fn resolve(root: &Path, program: &str) -> PathBuf {
    let p = Path::new(program);
    if program.contains('/') && p.is_relative() {
        root.join(p)
    } else {
        p.to_path_buf()
    }
}

/// The sockets a plugin serves (declared, or the one named like it), and where.
fn served(name: &str, cfg: &PluginConfig, services: &Path) -> (Vec<String>, PathBuf) {
    let names = if cfg.services.is_empty() { vec![name.to_string()] } else { cfg.services.clone() };
    (names, cfg.services_dir.clone().unwrap_or_else(|| services.to_path_buf()))
}

/// A socket outlives whoever made it, and whoever comes next cannot bind over it:
/// a provider that does not remove it first, which is most of them in most
/// languages, would die of EADDRINUSE at every restart. So one that refuses a
/// connection goes. One that answers is someone's, and what is not a socket is
/// not ours to remove.
fn clear_stale(names: &[String], dir: &Path) {
    for name in names {
        let path = dir.join(format!("{name}.sock"));
        let socket = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket());
        if !socket || !UnixStream::connect(&path).is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => log::info!("{}: nobody was listening, cleared", path.display()),
            Err(e) => log::warn!("{}: nobody is listening, and it stays: {e}", path.display()),
        }
    }
}

/// How a run ended, for people.
fn ended(exit: std::io::Result<ExitStatus>) -> String {
    match exit {
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("exited with status {code}"),
            (None, Some(signal)) => format!("killed by signal {signal}"),
            (None, None) => status.to_string(),
        },
        Err(e) => format!("cannot tell how it ended: {e}"),
    }
}

/// Wait until every named service accepts connections on `<dir>/<name>.sock`,
/// at most `timeout`. Returns the ones still missing.
pub fn wait_for_services(names: &[String], dir: &Path, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    let mut missing: Vec<String> = names.to_vec();
    loop {
        missing.retain(|n| {
            std::os::unix::net::UnixStream::connect(dir.join(format!("{n}.sock"))).is_err()
        });
        if missing.is_empty() || Instant::now() >= deadline {
            return missing;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Which of `names` have a socket in `dir` right now.
pub fn services_up(names: &[String], dir: &Path) -> Vec<(String, bool)> {
    names
        .iter()
        .map(|n| (n.clone(), dir.join(format!("{n}.sock")).exists()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn whatever_a_plugin_prints_does_not_stop_the_reading() {
        let mut out = b"one\n\xffnot text\n".to_vec();
        out.extend(vec![b'x'; MAX_LINE as usize * 3]);
        out.extend(b"\nafter\nno newline");
        let mut lines = Vec::new();
        each_line(&out[..], |l| lines.push(l.to_string()));
        assert_eq!(lines.len(), 5, "{:?}", lines.iter().map(String::len).collect::<Vec<_>>());
        assert_eq!(lines[0], "one");
        assert_eq!(lines[1], "\u{fffd}not text");
        assert_eq!(lines[2].len(), MAX_LINE as usize);
        assert_eq!(&lines[3..], ["after", "no newline"]);
    }

    #[test]
    fn what_nobody_listens_on_goes_and_nothing_else_does() {
        let dir = temp("stale");
        let names = ["left", "live", "file", "link", "absent"].map(String::from);
        // Dropped, it closes and stays, as what a process that died leaves.
        drop(UnixListener::bind(dir.join("left.sock")).unwrap());
        drop(UnixListener::bind(dir.join("other.sock")).unwrap());
        let live = UnixListener::bind(dir.join("live.sock")).unwrap();
        std::fs::write(dir.join("file.sock"), "not a socket").unwrap();
        std::os::unix::fs::symlink(dir.join("other.sock"), dir.join("link.sock")).unwrap();

        clear_stale(&names, &dir);

        let there = |n: &str| std::fs::symlink_metadata(dir.join(n)).is_ok();
        assert!(!there("left.sock"), "it would stop the next start");
        assert!(UnixStream::connect(dir.join("live.sock")).is_ok(), "someone is serving it");
        assert!(live.accept().is_ok());
        assert!(there("file.sock") && there("link.sock"), "not sockets");
        assert!(there("other.sock"), "not one of this plugin's");
        assert!(!there("absent.sock"));
    }

    fn sh(script: &str, root: &Path) -> Plugins {
        let cfg = PluginConfig {
            command: vec!["sh".into(), "-c".into(), script.into()],
            env: Default::default(),
            services: vec![],
            services_dir: None,
            sandbox: None,
        };
        let plugins = [("it".to_string(), cfg)].into_iter().collect();
        Plugins::start(&plugins, root, &root.join("run"))
    }

    fn until_up(root: &Path) {
        let until = Instant::now() + Duration::from_secs(10);
        while !root.join("up").exists() {
            assert!(Instant::now() < until, "it never started");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_stop_is_over_when_the_plugin_is() {
        let root = temp("stop");
        let plugins = sh("trap 'sleep 0.3; touch gone; exit 0' TERM; touch up; while :; do sleep 0.05; done", &root);
        until_up(&root);
        plugins.stop();
        assert!(root.join("gone").exists());
        assert_eq!(plugins.status()["it"].pid, None);
    }

    #[test]
    fn a_plugin_that_will_not_go_is_killed() {
        let root = temp("stubborn");
        let plugins = sh("trap '' TERM; touch up; while :; do sleep 0.05; done", &root);
        until_up(&root);
        let pid = plugins.status()["it"].pid.unwrap();
        let started = Instant::now();
        plugins.stop();
        let took = started.elapsed();
        assert!(took >= STOPPING && took < STOPPING * 2, "{took:?}");
        // SAFETY: a plain system call, signal 0 only asks.
        assert_ne!(unsafe { libc::kill(-(pid as i32), 0) }, 0, "the group is still there");
        assert_eq!(plugins.status()["it"].pid, None);
    }

    /// The plugin went when asked, and what it started did not.
    #[test]
    fn what_a_plugin_started_does_not_outlast_it() {
        let root = temp("stubborn-child");
        let plugins = sh("(trap '' TERM; touch up; while :; do sleep 0.05; done) & wait", &root);
        until_up(&root);
        let pid = plugins.status()["it"].pid.unwrap();
        plugins.stop();
        // SAFETY: a plain system call, signal 0 only asks.
        assert_ne!(unsafe { libc::kill(-(pid as i32), 0) }, 0, "the group is still there");
    }

    #[test]
    fn how_a_run_ended_is_written_for_people() {
        let run = |script: &str| Command::new("sh").args(["-c", script]).status();
        assert_eq!(ended(run("exit 1")), "exited with status 1");
        assert_eq!(ended(run("exit 0")), "exited with status 0");
        assert_eq!(ended(run("kill -9 $$")), "killed by signal 9");
        assert!(ended(Err(std::io::Error::other("no child"))).contains("no child"));
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tessela-plugins-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn relative_programs_live_in_the_project() {
        let root = Path::new("/p/shell");
        assert_eq!(
            resolve(root, "services/target/release/x"),
            Path::new("/p/shell/services/target/release/x")
        );
        assert_eq!(resolve(root, "./bin/x"), Path::new("/p/shell/./bin/x"));
        assert_eq!(resolve(root, "python3"), Path::new("python3"));
        assert_eq!(resolve(root, "/usr/bin/x"), Path::new("/usr/bin/x"));
    }

    #[test]
    fn a_relative_program_starts_from_the_project() {
        let root = temp("prog");
        let services = root.join("run");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let script = root.join("bin/hello");
        std::fs::write(
            &script,
            "#!/bin/sh\necho \"$TESSELA_PLUGIN\" > \"$TESSELA_SERVICES_DIR/../out\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(&services).unwrap();
        let cfg = PluginConfig {
            command: vec!["bin/hello".into()],
            env: Default::default(),
            services: vec![],
            services_dir: None,
            sandbox: None,
        };
        // The runner's own directory is elsewhere; the path still resolves.
        let mut child = spawn("hello", &cfg, &root, &services).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(
            std::fs::read_to_string(root.join("out")).unwrap().trim(),
            "hello"
        );
    }

    #[test]
    fn waits_for_every_declared_socket() {
        let dir = temp("wait");
        let names = vec!["audio".to_string(), "power".to_string()];
        let d = dir.clone();
        let t = thread::spawn(move || {
            let a = UnixListener::bind(d.join("audio.sock")).unwrap();
            thread::sleep(Duration::from_millis(150));
            let p = UnixListener::bind(d.join("power.sock")).unwrap();
            thread::sleep(Duration::from_millis(500));
            drop((a, p));
        });
        let start = Instant::now();
        assert!(wait_for_services(&names, &dir, Duration::from_secs(3)).is_empty());
        assert!(start.elapsed() >= Duration::from_millis(100));
        assert_eq!(
            services_up(&names, &dir),
            vec![("audio".into(), true), ("power".into(), true)]
        );
        t.join().unwrap();
        // Never comes up: reported after the timeout.
        let missing = wait_for_services(&["nope".to_string()], &dir, Duration::from_millis(100));
        assert_eq!(missing, vec!["nope".to_string()]);
    }
}

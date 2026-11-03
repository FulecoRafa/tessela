//! Keeps a project's plugins (its services) running.
//!
//! Each plugin is a command run from the project directory with
//! `TESSELA_SERVICES_DIR` (and `MARATHON_SERVICES_DIR`, which the SDKs read)
//! pointing at the directory where it must create `<name>.sock`. Output goes
//! to the log, prefixed with the plugin's name. A plugin that exits is
//! restarted, waiting longer each time it dies quickly; all of them are
//! killed (with their children) when the runner exits.
//!
//! A plugin may serve several services (one socket each) from one process;
//! `services = [...]` names them, so the runner can wait for their sockets
//! and devtools can tell which are up. A relative program path with a `/`
//! (`services/target/release/x`) is inside the project.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
                    let mut backoff = Duration::from_secs(1);
                    while !stopping.load(Ordering::Relaxed) {
                        let started = Instant::now();
                        match spawn(&name, &cfg, &root, &services) {
                            Ok(mut child) => {
                                log::info!("plugin {name}: started (pid {})", child.id());
                                children.lock().unwrap().push((name.clone(), child.id()));
                                if let Some(s) = status.lock().unwrap().get_mut(&name) {
                                    s.pid = Some(child.id());
                                    s.starts += 1;
                                }
                                let exit = child.wait();
                                let pid = child.id();
                                children.lock().unwrap().retain(|(_, p)| *p != pid);
                                if let Some(s) = status.lock().unwrap().get_mut(&name) {
                                    s.pid = None;
                                    s.last_exit = Some(format!("{exit:?}"));
                                }
                                if stopping.load(Ordering::Relaxed) {
                                    break;
                                }
                                log::warn!("plugin {name}: exited ({exit:?})");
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
        let serves = plugins
            .iter()
            .map(|(n, c)| {
                let s = if c.services.is_empty() {
                    vec![n.clone()]
                } else {
                    c.services.clone()
                };
                (n.clone(), (s, c.services_dir.clone().unwrap_or_else(|| services.to_path_buf())))
            })
            .collect();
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
        for (name, pid) in self.children.lock().unwrap().drain(..) {
            // The whole group: plugins may have children of their own.
            // SAFETY: plain syscall; a stale pid only fails with ESRCH.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
            log::info!("plugin {name}: stopped");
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

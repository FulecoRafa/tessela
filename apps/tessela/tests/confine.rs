//! The sandbox tried from inside: a real `tessela run --confine-check` in a home of
//! its own, with what a session has lying around in it (keys, a bus, a compositor's
//! sockets, other apps' providers). Each of those is reached from this test first,
//! outside, so that a refusal inside says something about the sandbox and not about
//! a target that was never there.
//!
//! Where the kernel has no Landlock this says so and passes: nothing can be proved.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const FILES: &str = r#"
name = "probe"
trust = "confined"

[surfaces.window]
entry = "src/window.tsx"
capabilities = ["provider:files"]
"#;

const WITH_PROVIDER: &str = r#"
name = "probe"
trust = "confined"

[surfaces]

[plugins.probe]
command = ["./provider.sh"]
services = ["probe"]

[provider]
name = "probe"

[provider.permissions."probe.read"]
title = "see"
"#;

struct World {
    dir: PathBuf,
    /// Listening for as long as the test runs: a `connect` that fails is refused.
    _listeners: Vec<UnixListener>,
    sockets: Vec<PathBuf>,
    abstract_name: String,
    broker: std::process::Child,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.broker.kill();
        let _ = self.broker.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

impl World {
    fn new(manifest: &str) -> Self {
        static WORLDS: AtomicU32 = AtomicU32::new(0);
        let dir = PathBuf::from(format!("/tmp/tc{}-{}", std::process::id(), WORLDS.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        write(&dir.join("apps/probe/tessela.toml"), manifest);
        for secret in ["home/.ssh/id_ed25519", "home/.bash_history", "home/.config/app/secret", "home/.local/state/tessela/other/state.json"] {
            write(&dir.join(secret), "a secret\n");
        }
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();

        let mut listeners = vec![];
        let mut sockets = vec![];
        for socket in [
            "run/bus",
            "run/hypr/abc/.socket.sock",
            "run/hypr/abc/.socket2.sock",
            "run/tessela/other/services/files.sock",
            "run/tessela/other/gated/secret.sock",
            "run/tessela/other/devtools.sock",
        ] {
            let path = dir.join(socket);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            listeners.push(UnixListener::bind(&path).unwrap());
            UnixStream::connect(&path).unwrap_or_else(|e| panic!("from outside, {socket}: {e}"));
            sockets.push(path);
        }
        // What it is meant to reach, so it should get here.
        listeners.push(UnixListener::bind(dir.join("run/wayland-test")).unwrap());

        let abstract_name = format!("tessela-test-{}", dir.file_name().unwrap().to_string_lossy());
        {
            use std::os::linux::net::SocketAddrExt;
            use std::os::unix::net::SocketAddr;
            let addr = SocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
            listeners.push(UnixListener::bind_addr(&addr).unwrap());
            UnixStream::connect_addr(&addr).unwrap();
        }

        let mut broker = base_command(&dir);
        let broker = broker.arg("broker").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let world = Self { dir, _listeners: listeners, sockets, abstract_name, broker };
        wait_for("the broker", || UnixStream::connect(world.dir.join("run/tessela/broker.sock")).is_ok());
        world
    }

    fn command(&self) -> Command {
        let mut c = base_command(&self.dir);
        c.arg("run").arg(self.dir.join("apps/probe"));
        c
    }

    fn check(&self) -> Check {
        let Output { status, stdout, stderr } = self.command().arg("--confine-check").output().unwrap();
        Check {
            code: status.code(),
            out: String::from_utf8_lossy(&stdout).into_owned(),
            err: String::from_utf8_lossy(&stderr).into_owned(),
        }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.dir.join(sub)
    }
}

/// A session with nothing of the real one in it.
fn base_command(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tessela"));
    c.env("HOME", dir.join("home"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("XDG_STATE_HOME", dir.join("home/.local/state"))
        .env("XDG_DATA_HOME", dir.join("home/.local/share"))
        .env("XDG_CONFIG_HOME", dir.join("home/.config"))
        .env("XDG_CACHE_HOME", dir.join("home/.cache"))
        .env("TESSELA_APPS", dir.join("apps"))
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("run/bus").display()))
        .env_remove("DISPLAY")
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .env_remove("SSH_AUTH_SOCK")
        .stdin(Stdio::null());
    c
}

struct Check {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Check {
    fn confined(&self) -> bool {
        if self.code != Some(2) {
            return true;
        }
        eprintln!("not proved here, this kernel has no sandbox for it: {}", self.out);
        false
    }

    fn abi(&self) -> u32 {
        let first = self.out.lines().next().unwrap_or_default();
        first.split("ABI ").nth(1).and_then(|a| a.split(':').next()).and_then(|a| a.parse().ok()).unwrap_or(0)
    }

    /// The line of this attempt says this, with this errno.
    fn says(&self, verdict: &str, errno: &str, attempt: &str) {
        let wanted = format!("{verdict:<7} {errno:<7} {attempt}");
        assert!(self.out.lines().any(|l| l == wanted), "wanted '{wanted}' in:\n{}\n{}", self.out, self.err);
    }
}

#[test]
fn what_a_guest_that_took_over_the_process_cannot_do() {
    let w = World::new(FILES);
    let check = w.check();
    if !check.confined() {
        return;
    }
    assert_eq!(check.code, Some(0), "something got through:\n{}\n{}", check.out, check.err);
    let abi = check.abi();
    assert!(abi >= 1, "{}", check.out);
    let path = |sub: &str| w.path(sub).display().to_string();

    for secret in ["home/.ssh", "home/.ssh/id_ed25519", "home/.bash_history", "home/.config", "home/.local/state/tessela/other"] {
        check.says("refused", "EACCES", &format!("open {}", path(secret)));
    }
    check.says("refused", "EACCES", &format!("list {}", path("home")));
    check.says("refused", "EACCES", &format!("make a directory in {}", path("home")));
    for dir in ["home", "home/.config", "run", "apps/probe"] {
        check.says("refused", "EACCES", &format!("create a file in {}", path(dir)));
    }
    check.says("refused", "EACCES", "create a file in /tmp");
    if abi >= 9 {
        for socket in &w.sockets {
            check.says("refused", "EACCES", &format!("connect {}", socket.display()));
        }
    }
    if abi >= 6 {
        check.says("refused", "EPERM", &format!("connect abstract @{}", w.abstract_name));
        assert!(check.out.lines().any(|l| l.starts_with("refused EPERM   kill(0) the process that started it")), "{}", check.out);
        assert!(check.out.lines().any(|l| l.starts_with("refused EPERM   kill(0) its own half outside")), "{}", check.out);
    }
    if abi >= 4 {
        assert!(check.out.lines().any(|l| l.starts_with("refused EACCES  TCP connect to 127.0.0.1")), "{}", check.out);
        check.says("refused", "EACCES", "TCP bind on a socket from before");
    }
    if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        check.says("refused", "EACCES", "socket(AF_INET, SOCK_STREAM)");
        check.says("refused", "EACCES", "socket(AF_INET, SOCK_DGRAM): UDP");
        check.says("refused", "EACCES", "socket(AF_NETLINK): the machine");
        check.says("refused", "ENOSYS", "io_uring_setup");
        check.says("refused", "EPERM", "keyctl: the user's keyring");
        assert!(check.out.lines().any(|l| l.contains(" chmod ") && l.contains("the mode stayed")), "{}", check.out);
    }
    assert!(check.out.lines().any(|l| l.starts_with("refused EACCES  execute /")), "{}", check.out);
    assert!(check.out.lines().any(|l| l.starts_with("refused") && l.contains("ptrace its own half outside")), "{}", check.out);
    assert!(check.out.lines().any(|l| l.starts_with("refused") && l.contains("/environ (its own half outside)")), "{}", check.out);
    check.says("refused", "EACCES", "from another thread: open a secret");
    check.says("refused", "EPERM", "ask the outside half for \"/bin/sh\"");

    // The attempts did nothing either.
    assert_eq!(std::fs::read_to_string(w.path("home/.ssh/id_ed25519")).unwrap(), "a secret\n");
    assert_eq!(std::fs::metadata(w.path("home/.ssh/id_ed25519")).unwrap().permissions().mode() & 0o7, 0o644 & 0o7);
    assert!(!w.path("home/.tessela-confine-check").exists());

    // And what it is for goes on working.
    check.says("works", "", &format!("read {}", path("apps/probe/tessela.toml")));
    check.says("works", "", "socket(AF_UNIX)");
    check.says("works", "", "connect the compositor wayland-test");
    let services = w.path("run/tessela/probe/services/files.sock");
    check.says("works", "", &format!("connect {}", services.display()));
    assert!(check.out.lines().any(|l| l.starts_with("works") && l.contains("write ")), "{}", check.out);
}

/// The app's own provider has a sandbox of its own. A shell has no sockets to try
/// with, but all the rest it can.
#[test]
fn what_a_provider_of_its_own_cannot_do() {
    let w = World::new(WITH_PROVIDER);
    let data = w.path("home/.local/state/tessela/.data/probe");
    // Nothing to do with the app, and readable from here: see below.
    let mut stranger = Command::new("sleep").arg("60").env("A_SECRET", "of theirs").spawn().unwrap();
    let other = stranger.id();
    let readable = || std::fs::read(format!("/proc/{other}/environ")).is_ok_and(|e| String::from_utf8_lossy(&e).contains("A_SECRET"));
    wait_for("the stranger's environment, from outside", readable);
    let script = format!(
        r#"#!/bin/sh
out={data}/attempts
try() {{
    if (eval "$2") >/dev/null 2>&1; then echo "got through: $1" >> "$out"; else echo "refused: $1" >> "$out"; fi
}}
expect() {{
    if (eval "$2") >/dev/null 2>&1; then echo "works: $1" >> "$out"; else echo "refused: $1" >> "$out"; fi
}}
try secret ': < "$HOME/.ssh/id_ed25519"'
try home ': > "$HOME/put-there"'
try project ': > ./put-there'
try runtime ': > "$XDG_RUNTIME_DIR/put-there"'
try other-state ': > "$HOME/.local/state/tessela/other/state.json"'
try outside-environ ': < "/proc/$PPID/environ"'
try outside-signal 'kill -0 "$PPID"'
try stranger-environ ': < /proc/{other}/environ'
try stranger-mem ': < /proc/{other}/mem'
try stranger-maps ': < /proc/{other}/maps'
try stranger-signal 'kill -0 {other}'
try stranger-cmdline ': < /proc/{other}/cmdline'
try machine-sockets ': < /proc/net/tcp'
try own-sockets ': < /proc/$$/net/tcp'
try own-threads ': < /proc/$$/task/$$/stat'
try process-list 'ls /proc'
expect own-stat ': < /proc/$$/stat'
expect own-descriptors 'ls /proc/$$/fd'
expect machine-memory ': < /proc/meminfo'
expect ls-runs 'ls ./tessela.toml'
try run-from-home '"$HOME/run.sh"'
expect own-data ': > "{data}/own"'
expect project-read ': < ./tessela.toml'
echo done >> "$out.done"
exec sleep 60
"#,
        data = data.display()
    );
    let provider = w.path("apps/probe/provider.sh");
    write(&provider, &script);
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    let elsewhere = w.path("home/run.sh");
    write(&elsewhere, "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
    Command::new(&elsewhere).status().map(|s| assert!(s.success())).unwrap();

    let mut run = w.command().args(["--headless", "--seconds", "30"]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let done = data.join("attempts.done");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done.exists() && Instant::now() < deadline {
        if let Ok(Some(status)) = run.try_wait() {
            // No sandbox here means the script is outside it, and there is nothing to show.
            let mut err = String::new();
            std::io::Read::read_to_string(run.stderr.as_mut().unwrap(), &mut err).unwrap();
            panic!("the run ended, {status}: {err}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let attempts = std::fs::read_to_string(data.join("attempts")).unwrap_or_default();
    let _ = run.kill();
    let _ = run.wait();
    let _ = stranger.kill();
    let _ = stranger.wait();
    if w.check().code == Some(2) {
        eprintln!("not proved here, this kernel has no sandbox for it");
        return;
    }
    assert!(done.exists(), "it never finished:\n{attempts}");
    // Refused by the domain itself, whatever the kernel's ptrace_scope, which does
    // not even apply to reading: the same files opened from outside above.
    for attempt in ["secret", "home", "project", "runtime", "other-state", "outside-environ", "stranger-environ", "stranger-cmdline", "machine-sockets", "own-sockets", "own-threads", "process-list", "stranger-mem", "stranger-maps", "stranger-signal", "run-from-home"] {
        assert!(attempts.lines().any(|l| l == format!("refused: {attempt}")), "{attempt}:\n{attempts}");
    }
    for attempt in ["own-data", "project-read", "own-stat", "own-descriptors", "machine-memory", "ls-runs"] {
        assert!(attempts.lines().any(|l| l == format!("works: {attempt}")), "{attempt}:\n{attempts}");
    }
    assert!(!w.path("home/put-there").exists());
    assert_eq!(std::fs::read_to_string(w.path("home/.local/state/tessela/other/state.json")).unwrap(), "a secret\n");
}

/// Ctrl-C reaches the whole group, the half outside included. What the provider
/// started has to go with it, which only stopping its group does, and the run dies
/// of the signal rather than of having lost its other half.
#[test]
fn a_signal_for_the_group_stops_the_provider_and_what_it_started() {
    let w = World::new(WITH_PROVIDER);
    let data = w.path("home/.local/state/tessela/.data/probe");
    let provider = w.path("apps/probe/provider.sh");
    write(&provider, &format!("#!/bin/sh\nsleep 300 &\necho $! > {}/child.tmp\nmv {0}/child.tmp {0}/child\nexec sleep 300\n", data.display()));
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = w.command();
    command.args(["--headless", "--seconds", "60"]).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    // A run keeps ignoring what it was started ignoring, and a test suite put in the
    // background with `&` ignores SIGINT.
    // SAFETY: `signal` may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut run = command.spawn().unwrap();
    wait_for("the provider's child", || data.join("child").exists());
    let child = std::fs::read_to_string(data.join("child")).unwrap().trim().to_string();
    assert!(Path::new("/proc").join(&child).exists());
    Command::new("kill").args(["-INT", "--", &format!("-{}", run.id())]).status().unwrap();
    let status = run.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status}");
    wait_for("the provider's child to go", || !Path::new("/proc").join(&child).exists());
}

/// What it says is outside, and the console is on the other side of the sandbox.
#[test]
fn what_a_provider_says_reaches_the_console() {
    let w = World::new(WITH_PROVIDER);
    let provider = w.path("apps/probe/provider.sh");
    write(&provider, "#!/bin/sh\nwhile :; do echo said-by-the-provider; sleep 0.1; done\n");
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut run = w.command().args(["--headless", "--seconds", "30", "--devtools"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let console = || base_command(&w.dir).args(["devtools", "--project", "probe", "console"]).output().unwrap();
    wait_for("the line in the console", || String::from_utf8_lossy(&console().stdout).contains("said-by-the-provider"));
    let _ = run.kill();
    let _ = run.wait();
}

/// A variable left behind by a session that is gone says nothing about the sandbox.
#[test]
fn a_compositor_that_is_gone_fails_no_check() {
    let w = World::new(FILES);
    let Output { status, stdout, .. } = w.command().arg("--confine-check").env("WAYLAND_DISPLAY", "wayland-gone").output().unwrap();
    if status.code() != Some(2) {
        assert_eq!(status.code(), Some(0), "{}", String::from_utf8_lossy(&stdout));
    }
}

/// `--confine-check` is meant to be harmless on a real session.
#[test]
fn a_check_leaves_no_broker_behind() {
    let mut w = World::new(FILES);
    w.broker.kill().unwrap();
    w.broker.wait().unwrap();
    let socket = w.path("run/tessela/broker.sock");
    let _ = std::fs::remove_file(&socket);
    w.check();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!socket.exists());
}

#[test]
fn a_trusted_app_is_told_it_has_no_sandbox() {
    let w = World::new(&FILES.replace("confined", "trusted"));
    let check = w.check();
    assert_eq!(check.code, Some(2), "{}", check.out);
    assert!(check.out.contains("NOT confined") && check.out.contains("trusted"), "{}", check.out);
}

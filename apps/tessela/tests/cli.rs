//! The command line as a person or a script meets it: the real binary, what it
//! prints and how it exits.

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const MANIFEST: &str = r#"
name = "plain"

[surfaces.window]
entry = "src/window.tsx"

[[settings]]
title = "Plain"
schema = "settings.schema.toml"
"#;

const SCHEMA: &str = r#"
[[field]]
key = "loud"
title = "Loud"
type = "bool"
default = false
"#;

const WINDOW: &str = r#"
export default function W() {
  return <Window title="plain"><Label text="here" /></Window>;
}
"#;

/// A world of its own, with whatever it started ended along with it.
struct World {
    dir: PathBuf,
    children: Vec<Child>,
}

impl Drop for World {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl World {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // Short: a socket path has about 100 bytes on macOS.
        let dir = PathBuf::from(format!("/tmp/tc{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("apps/plain/src")).unwrap();
        std::fs::create_dir_all(dir.join("state/tessela")).unwrap();
        std::fs::write(dir.join("apps/plain/tessela.toml"), MANIFEST).unwrap();
        std::fs::write(dir.join("apps/plain/settings.schema.toml"), SCHEMA).unwrap();
        std::fs::write(dir.join("apps/plain/src/window.tsx"), WINDOW).unwrap();
        Self { dir, children: Vec::new() }
    }

    fn tessela(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tessela"));
        c.env("XDG_RUNTIME_DIR", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env("TESSELA_APPS", self.dir.join("apps"))
            .env_remove("TESSELA_DEVTOOLS")
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.tessela().args(args).output().unwrap()
    }

    fn start(&mut self, args: &[&str]) {
        let child = self.tessela().args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        self.children.push(child);
    }

    fn broken_store(&mut self) {
        std::fs::write(self.dir.join("state/tessela/permissions.db"), [7u8; 8192]).unwrap();
        self.broker();
    }

    /// Started by hand, so that it ends with the test.
    fn broker(&mut self) {
        self.start(&["broker"]);
        let socket = self.dir.join("tessela/broker.sock");
        wait_for("the broker", || std::os::unix::net::UnixStream::connect(&socket).is_ok());
    }

    fn app(&self) -> PathBuf {
        self.dir.join("apps/plain")
    }

    fn devtools_answers(&self, project: &str) -> bool {
        self.run(&["devtools", "--project", project, "tree", "window", "--compact"]).status.success()
    }
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{what} never happened");
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn a_broken_store_is_said_and_fails_instead_of_reading_as_empty() {
    let mut w = World::new();
    w.broken_store();
    for command in ["pending", "list", "trace"] {
        let o = w.run(&["permissions", command]);
        assert!(!o.status.success(), "{command} exited 0: {}", out(&o));
        assert!(err(&o).contains("permissions.db"), "{command}: {}", err(&o));
        assert_eq!(out(&o), "", "{command} printed an answer");
    }
}

#[test]
fn chain_says_what_is_wrong_with_the_broker_and_still_shows_the_calls() {
    let mut w = World::new();
    w.broken_store();
    let app = w.app();
    w.start(&["run", app.to_str().unwrap(), "--headless", "--devtools"]);
    wait_for("the app", || w.devtools_answers("plain"));
    let o = w.run(&["devtools", "--project", "plain", "chain"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("permissions.db"), "{}", err(&o));
    assert!(!out(&o).contains("no broker running"), "{}", out(&o));
}

#[test]
fn chain_with_no_broker_says_so_and_that_is_fine() {
    let mut w = World::new();
    let app = w.app();
    w.start(&["run", app.to_str().unwrap(), "--headless", "--devtools"]);
    wait_for("the app", || w.devtools_answers("plain"));
    let o = w.run(&["devtools", "--project", "plain", "chain"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("no broker running"), "{}", out(&o));
}

#[test]
fn asking_for_help_is_not_a_mistake_and_starts_nothing() {
    let w = World::new();
    let app = w.app();
    let app = app.to_str().unwrap();
    for args in [
        &["--help"][..],
        &["-h"],
        &["run", "--help"],
        &["run", "-h"],
        &["run", app, "--headless", "--help"],
        &["permissions", "--help"],
        &["settings", "-h"],
        &["broker", "--help"],
        &["gate", "--help"],
        &["provider", "--help"],
    ] {
        let o = w.run(args);
        assert!(o.status.success(), "{args:?}: {}", err(&o));
        assert!(out(&o).contains("tessela run <project>"), "{args:?}: {}", out(&o));
        assert!(!out(&o).contains("--for-intent"), "{args:?}: {}", out(&o));
    }
    assert!(!w.dir.join("tessela/broker.sock").exists());
    for flag in ["--help", "-h"] {
        let o = w.run(&["devtools", flag]);
        assert!(o.status.success(), "{}", err(&o));
        assert!(out(&o).contains("tessela devtools [--project NAME]"), "{}", out(&o));
    }
}

#[test]
fn a_real_mistake_still_is_one() {
    let w = World::new();
    for args in [&["nonsense"][..], &["run", "--nonsense"], &["run"], &["permissions", "nonsense"]] {
        let o = w.run(args);
        assert!(!o.status.success(), "{args:?}: {}", out(&o));
    }
}

#[test]
fn settings_answers_like_permissions_does() {
    let mut w = World::new();
    w.broker();
    let answered = |o: &Output| {
        assert!(o.status.success(), "{}", err(o));
        let reply: serde_json::Value = serde_json::from_str(&out(o)).unwrap();
        assert_eq!(reply["ok"], true);
    };
    answered(&w.run(&["settings", "set", "plain", "loud", "true"]));
    answered(&w.run(&["settings", "reset", "plain", "loud"]));
    let o = w.run(&["settings", "set", "plain", "nope", "1"]);
    assert!(!o.status.success(), "{}", out(&o));
    assert_eq!(out(&o), "");
}

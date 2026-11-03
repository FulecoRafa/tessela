//! The command line as a person or a script meets it: the real binary, what it
//! prints and how it exits.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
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

[[intents]]
name = "show"
title = "Mostrar"
"#;

const SCHEMA: &str = r#"
[[field]]
key = "loud"
title = "Loud"
type = "bool"
default = false
"#;

/// An app of the system that, on opening, asks another for its intent `show`:
/// nobody started that one, so the registry does.
const ASKER: &str = r#"
name = "asker"
trust = "system"
[surfaces.window]
entry = "src/window.tsx"
capabilities = ["provider:registry"]
"#;

const ASKER_WINDOW: &str = r#"
provider("registry").call("run", { app: "plain", name: "show", params: {} }, () => {});
export default function W() {
  return <Window title="asker"><Label text="asked" /></Window>;
}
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
        // What the registry started outlives its asker, on purpose. Only this
        // world's: the path is in its command line, and the slash keeps world 1
        // from ending world 10.
        let _ = Command::new("pkill").arg("-f").arg(format!("{}/", self.dir.display())).status();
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
            .env("TESSELA_SYSTEM_APPS", self.dir.join("system"))
            .env_remove("TESSELA_DEVTOOLS")
            // What the registry starts, too: these tests are about logs and words,
            // and a machine running them may have no display to open a window on.
            .env("TESSELA_HEADLESS", "1")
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
        wait_for("the broker", || UnixStream::connect(&socket).is_ok());
    }

    /// `asker` opens with this environment, and with it `plain`.
    fn ask(&mut self, env: &[(&str, &str)]) {
        let asker = self.dir.join("system/asker");
        std::fs::create_dir_all(asker.join("src")).unwrap();
        std::fs::write(asker.join("tessela.toml"), ASKER).unwrap();
        std::fs::write(asker.join("src/window.tsx"), ASKER_WINDOW).unwrap();
        let child = self
            .tessela()
            .envs(env.iter().copied())
            .args(["run", asker.to_str().unwrap(), "--headless", "--seconds", "60"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.children.push(child);
    }

    fn log(&self, instance: &str) -> String {
        std::fs::read_to_string(self.dir.join("tessela").join(instance).join("stderr.log")).unwrap_or_default()
    }

    fn app(&self) -> PathBuf {
        self.dir.join("apps/plain")
    }

    /// As the system's picker saves one.
    fn grant(&self, scope: &str) {
        self.grant_to("plain", scope);
    }

    fn grant_to(&self, app: &str, scope: &str) {
        let token = std::fs::read_to_string(self.dir.join("tessela/broker.token")).unwrap();
        let mut conn = UnixStream::connect(self.dir.join("tessela/broker.sock")).unwrap();
        let request = format!(r#"{{"op":"grant","app":"{app}","provider":"files","permission":"files.read","scope":"{scope}","token":"{token}"}}"#);
        writeln!(conn, "{request}").unwrap();
        let mut reply = String::new();
        BufReader::new(conn).read_line(&mut reply).unwrap();
        assert!(reply.contains(r#""ok":true"#), "{reply}");
    }

    /// What a person agrees to once for an app that says it is trusted.
    fn approve(&mut self, app: &std::path::Path) {
        self.broker();
        let approved = self.run(&["permissions", "approve", app.to_str().unwrap()]);
        assert!(approved.status.success(), "{}", err(&approved));
    }

    /// The app, now saying it is trusted, with a plugin that leaves a mark if it gets to run.
    fn says_trusted(&self) -> (String, PathBuf) {
        let mark = self.dir.join("it-ran");
        let manifest = format!(
            "name = \"plain\"\ntrust = \"trusted\"\n[surfaces.window]\nentry = \"src/window.tsx\"\n[plugins.mark]\ncommand = [\"touch\", \"{}\"]\n",
            mark.display()
        );
        std::fs::write(self.app().join("tessela.toml"), manifest).unwrap();
        (self.app().canonicalize().unwrap().to_str().unwrap().to_string(), mark)
    }

    fn check(&self, permission: &str) -> String {
        let token = std::fs::read_to_string(self.dir.join("tessela/broker.token")).unwrap();
        let mut conn = UnixStream::connect(self.dir.join("tessela/broker.sock")).unwrap();
        let request = format!(r#"{{"op":"check","app":"plain","provider":"files","method":"read","permission":"{permission}","scope":"/x","token":"{}"}}"#, token.trim());
        writeln!(conn, "{request}").unwrap();
        let mut reply = String::new();
        BufReader::new(conn).read_line(&mut reply).unwrap();
        reply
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

/// A session's runtime folder goes when it ends, and takes the socket along.
#[test]
fn a_broker_nobody_can_reach_any_more_ends() {
    let mut w = World::new();
    w.broker();
    std::fs::remove_file(w.dir.join("tessela/broker.sock")).unwrap();
    w.waits_for_broker_to_end();
}

/// Asked for just as the session ended: its folder is not the broker's to bring
/// back, and one living in it would have a socket, so nothing would ever end it.
#[test]
fn a_broker_does_not_bring_back_a_session_that_ended() {
    let mut w = World::new();
    let gone = w.dir.join("gone");
    let broker = w.tessela().env("XDG_RUNTIME_DIR", &gone).arg("broker").stderr(Stdio::null()).spawn().unwrap();
    w.children.push(broker);
    w.waits_for_broker_to_end();
    assert!(!w.children[0].wait().unwrap().success());
    assert!(!gone.exists());
}

/// The folder can come back before the broker looks, with another broker in it.
#[test]
fn a_broker_whose_path_is_someone_elses_ends() {
    let mut w = World::new();
    w.broker();
    let other = w.dir.join("tessela/other.sock");
    std::fs::write(&other, "").unwrap();
    std::fs::rename(&other, w.dir.join("tessela/broker.sock")).unwrap();
    w.waits_for_broker_to_end();
}

impl World {
    fn waits_for_broker_to_end(&mut self) {
        let broker = self.children.last_mut().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while broker.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "it stayed");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Saying `trusted` is how an app leaves the sandbox, and the app is who says it.
#[test]
fn a_manifest_saying_trusted_runs_nothing_until_someone_agrees() {
    let mut w = World::new();
    w.broker();
    let (app, mark) = w.says_trusted();
    let run = ["run", &app, "--headless", "--seconds", "1"];

    let refused = w.run(&run);
    assert!(!refused.status.success(), "{}", out(&refused));
    assert!(err(&refused).contains(&format!("tessela permissions approve '{app}'")), "says how: {}", err(&refused));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!mark.exists(), "none of it ran");
    assert!(w.check("files.read").contains("no-prompt"), "and until then it is asked about like the confined are");

    let approved = w.run(&["permissions", "approve", &app]);
    assert!(approved.status.success(), "{}", err(&approved));
    let listed = out(&w.run(&["permissions", "list"]));
    assert!(listed.contains("trust.run") && listed.contains(&app), "it is a grant like the others: {listed}");
    let ran = w.run(&run);
    assert!(ran.status.success(), "{}", err(&ran));
    wait_for("its plugin", || mark.exists());
    assert!(w.check("files.read").contains(r#""allow":true"#), "what it is trusted with needs no asking now");

    std::fs::remove_file(&mark).unwrap();
    let revoked = w.run(&["permissions", "revoke", "plain", "tessela", "trust.run", &app]);
    assert!(revoked.status.success(), "{}", err(&revoked));
    assert!(!w.run(&run).status.success(), "taken back, it is taken back");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!mark.exists());
}

#[test]
fn being_approved_is_for_that_folder() {
    let mut w = World::new();
    w.broker();
    let (app, _) = w.says_trusted();
    assert!(w.run(&["permissions", "approve", &app]).status.success());

    let copy = w.dir.join("elsewhere");
    std::fs::create_dir_all(copy.join("src")).unwrap();
    std::fs::copy(w.app().join("tessela.toml"), copy.join("tessela.toml")).unwrap();
    std::fs::write(copy.join("src/window.tsx"), WINDOW).unwrap();
    let there = w.run(&["run", copy.to_str().unwrap(), "--headless", "--seconds", "1"]);
    assert!(!there.status.success(), "the same name in another folder is another app");
}

#[test]
fn only_what_says_it_is_trusted_has_something_to_approve() {
    let mut w = World::new();
    w.broker();
    let app = w.app();
    let approved = w.run(&["permissions", "approve", app.to_str().unwrap()]);
    assert!(!approved.status.success());
    assert!(err(&approved).contains("does not say it is trusted"), "{}", err(&approved));
    assert!(!out(&w.run(&["permissions", "list"])).contains("trust.run"));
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

/// All the way to the words on the window: with a broken store nobody is asked,
/// so nobody may be told they said no. What went wrong is in the console.
#[test]
fn a_window_does_not_blame_someone_nobody_asked() {
    let mut w = World::new();
    w.broken_store();
    let app = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/files");
    let child = w
        .tessela()
        .env("HOME", &w.dir)
        .args(["run", app, "--headless", "--devtools"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    w.children.push(child);
    let says = |text: &str| {
        let o = w.run(&["devtools", "--project", "files", "find", "window", text]);
        o.status.success() && !out(&o).contains("nothing matches")
    };
    wait_for("the window to say what happened", || says("verificar a permissão"));
    assert!(says("Você não negou nada"));
    assert!(!says("Se você negou"));
    assert!(!says("Sem permissão"));
    assert!(!says("Escolher pasta"), "with no broker, choosing a folder could not be granted");
    let console = out(&w.run(&["devtools", "--project", "files", "console"]));
    assert!(console.contains("denied/broker: files.read"), "{console}");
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

/// Only a headless run ends by itself: anywhere else it would be ignored, and
/// whoever asked for a few seconds would be left with a window open for good.
#[test]
fn seconds_are_refused_where_nothing_would_count_them() {
    let w = World::new();
    let app = w.app();
    let mut plain = w.tessela();
    plain.env_remove("TESSELA_HEADLESS").args(["run", app.to_str().unwrap(), "--seconds", "1"]);
    let o = plain.output().unwrap();
    assert!(!o.status.success(), "{}", out(&o));
    assert!(err(&o).contains("--seconds") && err(&o).contains("--headless"), "{}", err(&o));
    // The environment stands for the flag here as everywhere.
    assert!(w.run(&["run", app.to_str().unwrap(), "--seconds", "1"]).status.success());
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

#[test]
fn an_app_started_for_an_intent_leaves_a_trace_of_how_it_went() {
    let mut w = World::new();
    w.broker();
    w.ask(&[]);
    wait_for("the log of the app", || w.log("plain").contains("plain: 1 surfaces"));
    assert!(!w.devtools_answers("plain"), "nobody asked for devtools");
}

#[test]
fn an_app_that_cannot_start_says_why_in_its_log() {
    let mut w = World::new();
    w.broker();
    std::fs::write(w.app().join("src/window.tsx"), "export default function {").unwrap();
    w.ask(&[]);
    wait_for("the reason in the log of the app", || w.log("plain").contains("window.tsx"));
}

#[test]
fn the_log_starts_over_with_each_start() {
    let mut w = World::new();
    w.broker();
    let log = w.dir.join("tessela/plain/stderr.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "from the last run\n").unwrap();
    w.ask(&[]);
    wait_for("the new log", || w.log("plain").contains("plain: 1 surfaces"));
    assert!(!w.log("plain").contains("from the last run"), "{}", w.log("plain"));
}

#[test]
fn a_log_a_live_run_still_writes_is_not_emptied() {
    let mut w = World::new();
    w.broker();
    let dir = w.dir.join("tessela/plain");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stderr.log"), "still being written\n").unwrap();
    std::fs::write(dir.join("instance.lock"), w.children[0].id().to_string()).unwrap();
    w.ask(&[]);
    wait_for("the new run in the log", || w.log("plain").contains("plain: 1 surfaces"));
    assert!(w.log("plain").contains("still being written"), "{}", w.log("plain"));
}

#[test]
fn someone_elses_stderr_is_not_taken_for_the_log() {
    let w = World::new();
    let mine = w.dir.join("mine.log");
    let file = std::fs::File::create(&mine).unwrap();
    let app = w.app();
    let mut run = w.tessela().args(["run", app.to_str().unwrap(), "--headless", "--seconds", "1"]).stdout(Stdio::null()).stderr(file).spawn().unwrap();
    run.wait().unwrap();
    assert!(std::fs::read_to_string(&mine).unwrap().contains("plain: 1 surfaces"));
    assert_eq!(w.log("plain"), "");
}

#[test]
fn the_environment_stands_for_the_flag_and_is_inherited() {
    let mut w = World::new();
    w.broker();
    w.ask(&[("TESSELA_DEVTOOLS", "1")]);
    wait_for("devtools on the app it asked", || w.devtools_answers("plain"));
    assert!(w.run(&["devtools", "--project", "asker", "tree", "window", "--compact"]).status.success());
}

#[test]
fn a_log_that_grows_is_cut_while_the_app_runs() {
    let mut w = World::new();
    w.broker();
    w.ask(&[]);
    wait_for("the log of the app", || w.log("plain").contains("plain: 1 surfaces"));
    let path = w.dir.join("tessela/plain/stderr.log");
    let mut log = std::fs::File::options().append(true).open(&path).unwrap();
    log.write_all(&b"a line of someone talking too much\n".repeat(60_000)).unwrap();
    wait_for("the cut", || w.log("plain").len() < 1 << 20);
    assert!(w.log("plain").starts_with("(older lines were dropped)\n"), "cut mid-line");
}

#[test]
fn only_one_turns_devtools_on() {
    let mut w = World::new();
    let app = w.app();
    let child = w.tessela().env("TESSELA_DEVTOOLS", "0").args(["run", app.to_str().unwrap(), "--headless"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    w.children.push(child);
    wait_for("the app", || UnixStream::connect(w.dir.join("tessela/plain/intents.sock")).is_ok());
    assert!(!w.devtools_answers("plain"));
}

#[test]
fn revoking_says_how_many_went() {
    let mut w = World::new();
    w.broker();
    for scope in ["/a", "/b", "/c"] {
        w.grant(scope);
    }
    let revoke = ["permissions", "revoke", "plain", "files", "files.read"];
    let removed = |o: &Output| {
        let reply: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        reply["removed"].clone()
    };

    let one = w.run(&[&revoke[..], &["/a"]].concat());
    assert!(one.status.success(), "{}", err(&one));
    assert_eq!(removed(&one), 1);

    let all = w.run(&revoke);
    assert!(all.status.success(), "{}", err(&all));
    assert_eq!(removed(&all), 2, "no scope is every scope");

    let none = w.run(&revoke);
    assert_eq!(none.status.code(), Some(1));
    assert!(err(&none).contains("nothing to revoke"), "{}", err(&none));
    assert_eq!(removed(&none), 0);

    assert!(out(&w.run(&["--help"])).contains("(no SCOPE: all of them)"));
}

#[test]
fn a_project_that_is_not_there_says_what_was_looked_at() {
    let w = World::new();
    let run = |what: &str| w.tessela().current_dir(&w.dir).args(["run", what, "--headless"]).output().unwrap();

    let nothing = run("kept");
    assert!(!nothing.status.success());
    let said = err(&nothing);
    assert!(said.contains("no project at kept"), "{said}");
    assert!(said.contains("a project's directory, not an app's name"), "{said}");
    assert!(said.contains("TESSELA_APPS") && said.contains("plain"), "what there is: {said}");

    let installed = run("plain");
    assert!(!installed.status.success(), "a run takes a path: {}", out(&installed));
    let said = err(&installed);
    assert!(said.contains("plain is installed: tessela run /"), "{said}");
    assert!(said.contains("apps/plain"), "{said}");

    let elsewhere = w.dir.join("nothing-here");
    let empty = w.tessela().env("TESSELA_APPS", &elsewhere).env("XDG_DATA_HOME", &elsewhere).args(["run", "kept"]).output().unwrap();
    assert!(err(&empty).contains("apps): none"), "{}", err(&empty));
}

#[test]
fn a_broken_manifest_is_said_once_however_often_the_registry_looks() {
    let mut w = World::new();
    std::fs::create_dir_all(w.dir.join("apps/broken")).unwrap();
    std::fs::write(w.dir.join("apps/broken/tessela.toml"), "nope").unwrap();
    let said = w.dir.join("registry.log");
    let log = std::fs::File::create(&said).unwrap();
    let registry = w.tessela().args(["provider", "registry"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log).spawn().unwrap();
    w.children.push(registry);
    // Long enough for it to look again.
    std::thread::sleep(Duration::from_secs(11));
    assert!(w.children[0].try_wait().unwrap().is_none(), "the registry went on: {}", std::fs::read_to_string(&said).unwrap());
    let said = std::fs::read_to_string(&said).unwrap();
    assert_eq!(said.matches("apps/broken: ").count(), 1, "{said}");
}

/// A name can turn the text around it: `a\u{202e}txt.exe` draws as `aexe.txt`.
#[test]
fn a_name_that_would_not_draw_is_written_out_in_the_files_window() {
    let mut w = World::new();
    w.broker();
    let home = w.dir.join("h\u{202e}ome");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("a\u{202e}txt.exe"), "").unwrap();
    // The grant is on the real path, and on a Mac /tmp is a link.
    let home = home.canonicalize().unwrap();
    w.grant_to("files", home.to_str().unwrap());
    let app = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/files");
    let child = w.tessela().env("HOME", &home).args(["run", app, "--headless", "--devtools"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    w.children.push(child);
    let tree = || out(&w.run(&["devtools", "--project", "files", "tree", "window", "--compact"]));
    // The tree quotes what it shows, so the backslash comes doubled.
    wait_for("the file in the window", || tree().contains("a\\\\u{202e}txt.exe"));
    let tree = tree();
    assert!(tree.contains("h\\\\u{202e}ome"), "the path above the folder: {tree}");
    assert!(!tree.contains('\u{202e}'), "{tree}");
}

/// The folder it was in comes back with it, and one that is gone does not keep it from opening.
#[test]
fn the_files_window_opens_on_the_last_folder() {
    let mut w = World::new();
    w.broker();
    let home = w.dir.join("home");
    std::fs::create_dir_all(home.join("deep")).unwrap();
    std::fs::write(home.join("at-home"), "").unwrap();
    std::fs::write(home.join("deep/in-deep"), "").unwrap();
    // The grant is on the real path, and on a Mac /tmp is a link.
    let home = home.canonicalize().unwrap();
    w.grant_to("files", home.to_str().unwrap());
    let app = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/files");
    let run = |w: &World| {
        w.tessela().env("HOME", &home).args(["run", app, "--headless", "--devtools"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    };
    let shows = |w: &World, what: &str| out(&w.run(&["devtools", "--project", "files", "tree", "window", "--compact"])).contains(what);
    let stop = |mut child: Child| {
        // SAFETY: plain call, on a pid this test started and has not waited for.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        child.wait().unwrap();
    };

    let first = run(&w);
    wait_for("the home folder", || shows(&w, "at-home"));
    let mut conn = UnixStream::connect(w.dir.join("tessela/files/intents.sock")).unwrap();
    let request = format!(r#"{{"name":"open-folder","params":{{"path":"{}"}}}}"#, home.join("deep").display());
    writeln!(conn, "{request}").unwrap();
    wait_for("the folder asked for", || shows(&w, "in-deep"));
    stop(first);

    let second = run(&w);
    wait_for("the last folder, with nobody asking", || shows(&w, "in-deep"));
    stop(second);

    std::fs::remove_dir_all(home.join("deep")).unwrap();
    let third = run(&w);
    w.children.push(third);
    wait_for("the home folder, the last one being gone", || shows(&w, "at-home"));
}

/// Asked to stop while it still waits for a provider's socket: what it started stops too.
#[test]
fn a_signal_while_starting_stops_what_was_started() {
    let mut w = World::new();
    let app = w.dir.join("apps/slow");
    let pid = w.dir.join("provider.pid");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(app.join("src/window.tsx"), WINDOW).unwrap();
    std::fs::write(
        app.join("provider.sh"),
        // Not `exec`: the world finds what is left by the path in its command line.
        format!("echo $$ > {0}.tmp\nmv {0}.tmp {0}\nwhile :; do sleep 1; done\n", pid.display()),
    )
    .unwrap();
    std::fs::write(
        app.join("tessela.toml"),
        "name = \"slow\"\ntrust = \"trusted\"\n[surfaces.window]\nentry = \"src/window.tsx\"\n[plugins.slow]\ncommand = [\"sh\", \"provider.sh\"]\nservices = [\"never-comes\"]\n",
    )
    .unwrap();
    w.approve(&app);
    let mut run = w.tessela().args(["run", app.to_str().unwrap(), "--headless"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !pid.exists() {
        assert!(Instant::now() < deadline, "the provider never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let provider: i32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
    // SAFETY: plain calls, on pids this test started.
    unsafe { libc::kill(run.id() as i32, libc::SIGTERM) };
    run.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::kill(provider, 0) } == 0 {
        assert!(Instant::now() < deadline, "the provider outlived the run");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A bar that shows one widget, and the app that offers it, with this entry.
fn a_bar_with_a_widget(w: &mut World, widget: &str) {
    a_bar_showing(w, "offers", "w", widget);
}

/// The same bar, asking for this widget of this app; `offers/w` is what there is.
fn a_bar_showing(w: &mut World, app: &str, name: &str, widget: &str) {
    let bar = w.dir.join("apps/bar");
    std::fs::create_dir_all(bar.join("src")).unwrap();
    std::fs::write(
        bar.join("tessela.toml"),
        "name = \"bar\"\ntrust = \"trusted\"\n[surfaces.window]\nentry = \"src/bar.tsx\"\ncapabilities = [\"provider:registry\"]\n",
    )
    .unwrap();
    std::fs::write(
        bar.join("src/bar.tsx"),
        format!(r#"export default function B() {{ return <Window title="bar"><Box><Widget app="{app}" name="{name}" /></Box></Window>; }}"#),
    )
    .unwrap();
    let offers = w.dir.join("apps/offers");
    std::fs::create_dir_all(offers.join("src")).unwrap();
    std::fs::write(
        offers.join("tessela.toml"),
        "name = \"offers\"\n[surfaces]\n[[widgets]]\nname = \"w\"\ntitle = \"W\"\nentry = \"src/w.tsx\"\n",
    )
    .unwrap();
    std::fs::write(offers.join("src/w.tsx"), widget).unwrap();
    w.approve(&bar);
    w.start(&["run", bar.to_str().unwrap(), "--headless", "--devtools"]);
}

fn wait_for_bar_to_say(w: &World, text: &str) {
    let mut last = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        last = out(&w.run(&["devtools", "--project", "bar", "tree", "window", "--compact"]));
        if last.contains(text) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the bar never said {text}: {last}");
}

#[test]
fn a_widget_that_throws_is_said_by_whoever_shows_it() {
    let mut w = World::new();
    a_bar_with_a_widget(&mut w, r#"throw new Error("quebrei o widget");"#);
    wait_for_bar_to_say(&w, "quebrei o widget");
    wait_for_bar_to_say(&w, "O widget offers/w falhou");
}

/// A window that failed is an `Error` node, and the short tree is the one people read.
#[test]
fn the_short_tree_says_what_an_error_is() {
    let mut w = World::new();
    let app = w.dir.join("apps/quebra");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(app.join("tessela.toml"), "name = \"quebra\"\n[surfaces.window]\nentry = \"src/w.tsx\"\n").unwrap();
    std::fs::write(app.join("src/w.tsx"), "export default function W() { return <Surface />; }").unwrap();
    w.start(&["run", app.to_str().unwrap(), "--headless", "--devtools"]);
    let tree = || out(&w.run(&["devtools", "--project", "quebra", "tree", "window", "--compact"]));
    wait_for("the error", || tree().contains("Error"));
    assert!(tree().contains("Surface needs 'anchor'"), "{}", tree());
}

/// Removing an app must not take down whoever shows its widget.
#[test]
fn a_widget_that_is_not_there_is_said_by_whoever_shows_it() {
    for (app, name, says) in [("sumiu", "w", "Não há um app chamado sumiu"), ("offers", "outro", "offers não oferece um widget")] {
        let mut w = World::new();
        a_bar_showing(&mut w, app, name, r#"export default function W() { return <Box />; }"#);
        wait_for_bar_to_say(&w, &format!("O widget {app}/{name} falhou"));
        wait_for_bar_to_say(&w, says);
    }
}

#[test]
fn a_widget_whose_process_ends_is_said_by_whoever_shows_it() {
    let mut w = World::new();
    a_bar_with_a_widget(&mut w, r#"export default function W() { return <Box><Label text="de pe" /></Box>; }"#);
    wait_for_bar_to_say(&w, "de pe");
    // Only this world's: the path is in the widget's command line.
    Command::new("pkill").arg("-f").arg(format!("{}/apps/offers", w.dir.display())).status().unwrap();
    wait_for_bar_to_say(&w, "O widget offers/w falhou");
    wait_for_bar_to_say(&w, "O processo dele terminou");
}

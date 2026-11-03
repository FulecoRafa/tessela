//! An app started for an intent, as a guest meets it: a real runner, and this
//! test in the place of whoever asks.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const MANIFEST: &str = r#"
name = "waits"

[surfaces.window]
entry = "src/window.tsx"

[[intents]]
name = "show"
title = "Mostrar"
params = { text = "string" }

[[intents]]
name = "open"
title = "Abrir"
"#;

const WINDOW: &str = r#"
const shown = signal("");
const waiting = onIntent("show", ({ text }: { text: string }) => shown.set(text));
if (!waiting) shown.set("by itself");
onIntent("open", () => shown.set("opened"));

export default function W() {
  return (
    <Window title="waits">
      <Label text={() => `shown:${shown()}`} />
    </Window>
  );
}
"#;

struct Run {
    dir: PathBuf,
    child: Child,
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Run {
    fn start(extra: &[&str]) -> Self {
        Self::with_window(WINDOW, extra)
    }

    fn with_window(window: &str, extra: &[&str]) -> Self {
        Self::with(MANIFEST, window, extra)
    }

    fn with(manifest: &str, window: &str, extra: &[&str]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ti{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/src")).unwrap();
        std::fs::write(dir.join("app/tessela.toml"), manifest).unwrap();
        std::fs::write(dir.join("app/src/window.tsx"), window).unwrap();
        let child = tessela(&dir)
            .args(["run", "app", "--headless", "--devtools"])
            .args(extra)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Run { dir, child }
    }

    fn tree(&self) -> Output {
        tessela(&self.dir).args(["devtools", "--project", "waits", "tree", "window", "--compact"]).output().unwrap()
    }

    fn wait_for_text(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut last = String::new();
        while Instant::now() < deadline {
            last = String::from_utf8_lossy(&self.tree().stdout).into_owned();
            if last.contains(text) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("never showed {text}: {last}");
    }

    fn send(&self, line: &str) -> String {
        let socket = runtime(&self.dir).join("intents.sock");
        let conn = UnixStream::connect(socket).unwrap();
        writeln!(&conn, "{line}").unwrap();
        let mut reply = String::new();
        BufReader::new(&conn).read_line(&mut reply).unwrap();
        reply
    }
}

fn runtime(dir: &Path) -> PathBuf {
    dir.join("tessela/waits")
}

fn tessela(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tessela"));
    command.env("XDG_RUNTIME_DIR", dir).env("XDG_STATE_HOME", dir.join("state")).env_remove("TESSELA_APPS");
    command
}

#[test]
fn started_for_an_intent_it_shows_nothing_in_front_of_it() {
    let run = Run::start(&["--for-intent", "show"]);
    run.wait_for_text("shown:\"");
    assert!(run.send(r#"{"name":"show","params":{"text":"asked"}}"#).contains("true"));
    run.wait_for_text("shown:asked");
}

/// A second `run` of the app in `run`, and what it left the first showing.
fn second(run: &Run, extra: &[&str], env: &[(&str, &str)]) -> (Output, String) {
    let done = tessela(&run.dir).args(["run", "app"]).args(extra).envs(env.iter().copied()).current_dir(&run.dir).stdin(Stdio::null()).output().unwrap();
    (done, String::from_utf8_lossy(&run.tree().stdout).into_owned())
}

#[test]
fn a_second_plain_run_opens_the_first_whatever_the_session_has_on() {
    let run = Run::start(&[]);
    run.wait_for_text("shown:by itself");
    let (done, _) = second(&run, &[], &[("TESSELA_HEADLESS", "1"), ("TESSELA_DEVTOOLS", "1")]);
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    run.wait_for_text("shown:opened");
}

/// A check that handed over would have tried nothing, and exit 0 reads as a pass.
#[test]
fn a_second_run_asked_for_something_else_is_refused_and_opens_nothing() {
    let run = Run::start(&[]);
    run.wait_for_text("shown:by itself");
    for asked in ["--confine-check", "--headless", "--devtools"] {
        let (done, tree) = second(&run, &[asked], &[]);
        assert!(!done.status.success(), "{asked}");
        assert!(String::from_utf8_lossy(&done.stderr).contains("already running"), "{asked}");
        assert!(tree.contains("shown:by itself"), "{asked}: {tree}");
    }
}

/// Two intents at once when nothing runs yet start two, and one of them loses.
#[test]
fn one_started_for_an_intent_that_came_second_leaves_it_to_the_first() {
    let run = Run::start(&[]);
    run.wait_for_text("shown:by itself");
    let (done, tree) = second(&run, &["--for-intent", "show"], &[]);
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    assert!(tree.contains("shown:by itself"), "{tree}");
}

#[test]
fn started_by_itself_it_does_not_wait() {
    let run = Run::start(&[]);
    run.wait_for_text("shown:by itself");
}

#[test]
fn started_for_another_intent_it_does_not_wait_for_this_one() {
    let run = Run::start(&["--for-intent", "other"]);
    run.wait_for_text("shown:by itself");
}

#[test]
fn an_app_that_uses_console_keeps_its_intents_and_its_lines_reach_devtools() {
    let window = format!("console.warn(\"cuidado\", {{ a: 1 }});\n{WINDOW}");
    let run = Run::with_window(&window, &[]);
    run.wait_for_text("shown:by itself");
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(reply.contains("\"ok\":true"), "{reply}");
    run.wait_for_text("shown:opened");
    let console = tessela(&run.dir).args(["devtools", "--project", "waits", "console"]).output().unwrap();
    let console = String::from_utf8_lossy(&console.stdout).into_owned();
    assert!(console.contains("warn"), "{console}");
    assert!(console.contains("cuidado {\"a\":1}"), "{console}");
}

const THROWS: &str = r#"
throw new Error("quebrei ao iniciar");
"#;

#[test]
fn an_app_that_throws_at_start_says_so_and_does_not_keep_anyone_waiting() {
    let run = Run::with_window(THROWS, &[]);
    run.wait_for_text("Error");
    let asked = Instant::now();
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
    assert!(reply.contains("\"ok\":false"), "{reply}");
    assert!(reply.contains("'window' failed: quebrei ao iniciar"), "{reply}");
    assert!(reply.contains("'open'"), "{reply}");
}

#[test]
fn asked_before_it_threw_the_answer_is_still_why() {
    // Who starts an app for an intent asks as soon as the socket is there.
    let run = Run::with_window(THROWS, &[]);
    let socket = runtime(&run.dir).join("intents.sock");
    let deadline = Instant::now() + Duration::from_secs(30);
    while UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "no socket");
        std::thread::sleep(Duration::from_millis(5));
    }
    let asked = Instant::now();
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(asked.elapsed() < Duration::from_secs(4), "{:?}", asked.elapsed());
    assert!(reply.contains("quebrei ao iniciar"), "{reply}");
}

#[test]
fn fixed_while_running_it_answers_again() {
    let run = Run::with_window(THROWS, &[]);
    run.wait_for_text("Error");
    assert!(run.send(r#"{"name":"open","params":{}}"#).contains("quebrei"));
    std::fs::write(run.dir.join("app/src/window.tsx"), WINDOW).unwrap();
    run.wait_for_text("shown:");
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(reply.contains("\"ok\":true"), "{reply}");
    run.wait_for_text("shown:opened");
}

#[test]
fn an_app_that_is_well_and_handles_nothing_still_says_that() {
    // Not a failure to report, and it may register late: the old wait and words.
    let run = Run::with_window(r#"export default function W() { return <Window title="w"><Label text="up" /></Window>; }"#, &[]);
    run.wait_for_text("up");
    let asked = Instant::now();
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(asked.elapsed() >= Duration::from_secs(4), "{:?}", asked.elapsed());
    assert!(reply.contains("no surface handles the intent 'open'"), "{reply}");
}

#[cfg(target_os = "linux")]
#[test]
fn in_a_sandbox_the_answer_is_the_same() {
    let manifest = MANIFEST.replace("name = \"waits\"", "name = \"waits\"\ntrust = \"confined\"");
    let run = Run::with(&manifest, THROWS, &[]);
    run.wait_for_text("Error");
    let reply = run.send(r#"{"name":"open","params":{}}"#);
    assert!(reply.contains("'window' failed: quebrei ao iniciar"), "{reply}");
}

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
"#;

const WINDOW: &str = r#"
const shown = signal("");
const waiting = onIntent("show", ({ text }: { text: string }) => shown.set(text));
if (!waiting) shown.set("by itself");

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
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ti{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app/src")).unwrap();
        std::fs::write(dir.join("app/tessela.toml"), MANIFEST).unwrap();
        std::fs::write(dir.join("app/src/window.tsx"), WINDOW).unwrap();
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

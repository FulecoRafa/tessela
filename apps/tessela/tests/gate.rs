//! The gate as a guest meets it: real `tessela broker` and `tessela gate`
//! processes, a raw socket in the runner's place, a provider that only records
//! what reaches it, and this test answering in Settings' place.

use std::ffi::CString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const NOTES: &str = r#"
name = "notes"
trust = "confined"

[surfaces.window]
entry = "src/window.tsx"
capabilities = ["provider:notes"]

[plugins.notes]
command = ["./provider"]
services = ["notes"]

[provider]
name = "notes"

[provider.permissions."notes.read"]
title = "Ler suas notas"
scoped = true
scope_arg = "notebook"

[provider.permissions."notes.index"]
title = "Ver os cadernos"

[provider.methods]
list = "notes.read"
count = "notes.index"

[provider.topics]
notebooks = "notes.index"
"#;

type Received = Arc<Mutex<Vec<Value>>>;

struct World {
    dir: PathBuf,
    children: Vec<Child>,
    received: Received,
}

impl Drop for World {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// As the broker's clients send it: a process that cannot read the file cannot.
fn with_token(dir: &Path, mut request: Value) -> Value {
    request["token"] = std::fs::read_to_string(dir.join("run/tessela/broker.token")).unwrap().into();
    request
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Records every line. `crash` ends the connection without answering, `noisy`
/// also answers something nobody asked.
fn provider(path: &Path, received: Received) {
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let received = received.clone();
            std::thread::spawn(move || {
                let mut out = stream.try_clone().unwrap();
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    received.lock().unwrap().push(request.clone());
                    let id = request["id"].clone();
                    let reply = match (request["op"].as_str().unwrap(), request["method"].as_str()) {
                        (_, Some("crash")) => return,
                        (_, Some("noisy")) => {
                            writeln!(out, "{}", json!({ "id": 999_999, "result": "unasked" })).unwrap();
                            json!({ "id": id, "result": "ok" })
                        }
                        ("subscribe", _) => json!({ "id": id, "event": ["casa"] }),
                        ("call", _) => json!({ "id": id, "result": request["args"] }),
                        _ => json!({ "id": id, "result": null }),
                    };
                    let _ = writeln!(out, "{reply}");
                }
            });
        }
    });
}

/// A session with nothing of the real one in it.
fn tessela(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tessela"));
    c.env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("TESSELA_APPS", dir.join("apps"))
        .env("TESSELA_SYSTEM_APPS", dir.join("system"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

impl World {
    fn new(manifest: &str) -> Self {
        Self::start(manifest, true, |_| {})
    }

    /// `settings`: whether something stands in for Settings. `before` gets the
    /// directory before anything has run in it.
    fn start(manifest: &str, settings: bool, before: impl FnOnce(&Path)) -> Self {
        let mut world = Self::alone(manifest, settings, before);
        provider(&world.dir.join("gated/notes.sock"), world.received.clone());
        let gate = tessela(&world.dir)
            .arg("gate")
            .arg(world.dir.join("apps/notes"))
            .env("TESSELA_APP", "notes")
            .env("TESSELA_SERVICES_DIR", world.dir.join("services"))
            .env("TESSELA_GATE_UPSTREAM", world.dir.join("gated"))
            .spawn()
            .unwrap();
        world.children.push(gate);
        wait_for("the gate", || UnixStream::connect(world.dir.join("services/notes.sock")).is_ok());
        world
    }

    fn without_a_gate(manifest: &str) -> Self {
        Self::alone(manifest, true, |_| {})
    }

    fn alone(manifest: &str, settings: bool, before: impl FnOnce(&Path)) -> Self {
        static WORLDS: AtomicU32 = AtomicU32::new(0);
        // Short: a socket path has about 100 bytes on macOS.
        let dir = PathBuf::from(format!("/tmp/tg{}-{}", std::process::id(), WORLDS.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["apps/notes", "run", "state", "services", "gated"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("apps/notes/tessela.toml"), manifest).unwrap();
        before(&dir);
        let broker = tessela(&dir).arg("broker").spawn().unwrap();
        let socket = dir.join("run/tessela/broker.sock");
        wait_for("the broker", || UnixStream::connect(&socket).is_ok());
        if settings {
            let mut settings = UnixStream::connect(&socket).unwrap();
            writeln!(settings, "{}", with_token(&dir, json!({ "op": "watch" }))).unwrap();
            // Being connected makes the broker take this for Settings.
            std::thread::spawn(move || std::io::copy(&mut settings, &mut std::io::sink()));
        }
        Self { dir, children: vec![broker], received: Arc::default() }
    }

    fn broker(&self, request: Value) -> Value {
        let mut conn = UnixStream::connect(self.dir.join("run/tessela/broker.sock")).unwrap();
        writeln!(conn, "{}", with_token(&self.dir, request)).unwrap();
        let mut line = String::new();
        BufReader::new(conn).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn state(&self) -> Value {
        self.broker(json!({ "op": "state" }))
    }

    /// Whatever the user is being asked about `permission`, once it shows up.
    fn asked(&self, permission: &str, scope: &str) -> Value {
        let mut found = Value::Null;
        wait_for(&format!("a prompt for {permission} {scope}"), || {
            let state = self.state();
            let pending = state["pending"].as_array().cloned().unwrap_or_default();
            match pending.into_iter().find(|p| p["permission"] == permission && p["scope"] == scope) {
                Some(p) => {
                    found = p;
                    true
                }
                None => false,
            }
        });
        found
    }

    fn answer(&self, permission: &str, scope: &str, decision: &str) -> Value {
        let asked = self.asked(permission, scope);
        self.broker(json!({ "op": "decide", "id": asked["id"], "decision": decision }));
        asked
    }

    fn nothing_pending(&self) -> bool {
        self.state()["pending"].as_array().is_none_or(Vec::is_empty)
    }

    fn revoke(&self, permission: &str, scope: &str) {
        self.broker(json!({ "op": "revoke", "app": "notes", "provider": "notes", "permission": permission, "scope": scope }));
    }

    fn received(&self) -> Vec<Value> {
        self.received.lock().unwrap().clone()
    }

    fn methods_received(&self) -> Vec<String> {
        self.received().iter().filter_map(|r| r["method"].as_str().map(Into::into)).collect()
    }

    /// Gone, and it cannot come back: what the broker starts from has become a
    /// file, and the gate would otherwise start another one when asked.
    fn broker_dies(&mut self) {
        let run = self.dir.join("run/tessela");
        std::fs::rename(&run, self.dir.join("run/moved")).unwrap();
        std::fs::write(&run, "").unwrap();
        let broker = &mut self.children[0];
        broker.kill().unwrap();
        broker.wait().unwrap();
    }

    /// The official `files`, which asks the broker itself, on behalf of this app.
    fn files(&mut self) -> Guest {
        let child = tessela(&self.dir)
            .args(["provider", "files"])
            .env("TESSELA_APP", "notes")
            .env("TESSELA_SERVICES_DIR", self.dir.join("services"))
            .spawn()
            .unwrap();
        self.children.push(child);
        let socket = self.dir.join("services/files.sock");
        wait_for("the files provider", || UnixStream::connect(&socket).is_ok());
        self.guest_of("files")
    }

    fn guest(&self) -> Guest {
        self.guest_of("notes")
    }

    fn guest_of(&self, service: &str) -> Guest {
        guest_at(&self.dir.join(format!("services/{service}.sock")))
    }
}

fn guest_at(socket: &Path) -> Guest {
    let stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    Guest { out: stream.try_clone().unwrap(), lines: BufReader::new(stream), early: Vec::new(), ids: 0 }
}

struct Guest {
    out: UnixStream,
    lines: BufReader<UnixStream>,
    early: Vec<Value>,
    ids: u64,
}

impl Guest {
    fn send(&mut self, op: Value) -> u64 {
        self.ids += 1;
        let mut request = op;
        request["id"] = json!(self.ids);
        writeln!(self.out, "{request}").unwrap();
        self.ids
    }

    fn call(&mut self, method: &str, args: Value) -> u64 {
        self.send(json!({ "op": "call", "method": method, "args": args }))
    }

    fn next(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.lines.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => panic!("nothing came and it did not close"),
            Err(_) => None,
        }
    }

    fn reply(&mut self, id: u64) -> Value {
        if let Some(at) = self.early.iter().position(|r| r["id"] == id) {
            return self.early.remove(at);
        }
        loop {
            let reply = self.next().unwrap_or_else(|| panic!("connection closed waiting for {id}"));
            if reply["id"] == id {
                return reply;
            }
            self.early.push(reply);
        }
    }

    fn closed(&mut self) -> bool {
        loop {
            match self.next() {
                None => return true,
                Some(reply) => self.early.push(reply),
            }
        }
    }
}

fn denied(reply: &Value) -> bool {
    reply["error"].as_str().is_some_and(|e| e.starts_with("denied"))
}

#[test]
fn what_the_manifest_does_not_map_never_reaches_the_provider() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let id = guest.call("wipe", json!({ "notebook": "casa" }));
    assert!(denied(&guest.reply(id)));
    let id = guest.send(json!({ "op": "get", "path": "secrets" }));
    assert!(denied(&guest.reply(id)));
    let id = guest.send(json!({ "op": "subscribe", "path": "secrets" }));
    assert!(denied(&guest.reply(id)));
    assert!(w.nothing_pending(), "nothing to ask about");

    let id = guest.send(json!({ "op": "describe" }));
    let description = guest.reply(id);
    assert_eq!(description["result"]["methods"], json!(["count", "list"]));
    assert_eq!(description["result"]["paths"], json!(["notebooks"]));
    assert!(w.received().is_empty(), "{:?}", w.received());

    wait_for("the refusal in the trace", || {
        let trace = w.state()["trace"].to_string();
        trace.contains("wipe") && trace.contains("not declared")
    });
}

#[test]
fn deny_stops_it_here_allow_lets_it_through_revoke_asks_again() {
    let w = World::new(NOTES);
    let mut guest = w.guest();

    let id = guest.call("list", json!({ "notebook": "casa" }));
    let asked = w.answer("notes.read", "casa", "deny");
    assert_eq!(asked["title"], "Ler suas notas", "the title the manifest declares");
    assert_eq!(asked["provider"], "notes");
    assert_eq!(asked["app"], "notes");
    assert!(denied(&guest.reply(id)));
    assert!(w.received().is_empty(), "{:?}", w.received());

    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert!(denied(&guest.reply(id)), "a saved no needs no prompt");
    w.revoke("notes.read", "casa");

    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "once");
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa");
    assert_eq!(w.methods_received(), ["list"]);

    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "always");
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa");
    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa", "asks no more");
    assert_eq!(w.methods_received().len(), 3);

    w.revoke("notes.read", "casa");
    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "deny");
    assert!(denied(&guest.reply(id)));
    assert_eq!(w.methods_received().len(), 3, "the revocation holds from the next call");
}

#[test]
fn the_scope_is_what_the_provider_will_read_and_a_grant_covers_only_it() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "/a" }));
    w.answer("notes.read", "/a", "always");
    guest.reply(id);
    let id = guest.call("list", json!({ "notebook": "/a/b" }));
    guest.reply(id);
    assert_eq!(w.received().len(), 2, "a grant covers what is below it");

    // Beside it, not below it.
    let id = guest.call("list", json!({ "notebook": "/ab" }));
    w.answer("notes.read", "/ab", "deny");
    assert!(denied(&guest.reply(id)));
    // Through it and out.
    let id = guest.call("list", json!({ "notebook": "/a/../b" }));
    assert!(denied(&guest.reply(id)));
    // Not the declared argument, or not one that can be a scope.
    for args in [json!(null), json!(["/a"]), json!("/a"), json!({ "path": "/a" }), json!({ "notebook": 1 }), json!({ "notebook": ["/a"] }), json!({ "notebook": "" })] {
        let id = guest.call("list", args.clone());
        assert!(denied(&guest.reply(id)), "{args}");
    }
    assert_eq!(w.received().len(), 2, "{:?}", w.received());
    assert!(w.nothing_pending());
}

#[test]
fn a_key_given_twice_reaches_the_provider_as_what_was_checked() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "b" }));
    w.answer("notes.read", "b", "always");
    guest.reply(id);

    // A parser that keeps the first key would read `a`, which nobody allowed.
    let line = r#"{"id":100,"op":"call","method":"list","args":{"notebook":"a","notebook":"b"}}"#;
    writeln!(guest.out, "{line}").unwrap();
    guest.reply(100);
    assert_eq!(w.received().last().unwrap()["args"], json!({ "notebook": "b" }));

    // The other way round is asked about as `a`, and refused, and never sent.
    let line = r#"{"id":101,"op":"call","method":"list","args":{"notebook":"b","notebook":"a"}}"#;
    writeln!(guest.out, "{line}").unwrap();
    w.answer("notes.read", "a", "deny");
    assert!(denied(&guest.reply(101)));
    assert_eq!(w.received().len(), 2);

    // Two methods: whatever the parser makes of it, `wipe` does not go through.
    let line = r#"{"id":102,"op":"call","method":"count","method":"wipe","args":{}}"#;
    writeln!(guest.out, "{line}").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(!w.methods_received().iter().any(|m| m == "wipe"));
}

#[test]
fn a_grant_under_the_same_name_given_to_another_provider_is_not_this_ones() {
    let manifest = NOTES.replace("notes.read", "files.read");
    let w = World::new(&manifest);
    let grant = json!({ "op": "grant", "app": "notes", "provider": "files", "permission": "files.read", "scope": "/" });
    w.broker(grant);
    let saved = json!({ "op": "decided", "app": "notes", "provider": "files", "permission": "files.read", "scope": "/x" });
    assert_eq!(w.broker(saved)["allow"], true);

    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "/x" }));
    let asked = w.answer("files.read", "/x", "deny");
    assert_eq!(asked["provider"], "notes", "the prompt says who is really asking");
    assert!(denied(&guest.reply(id)));
    assert!(w.received().is_empty());
}

#[test]
fn a_provider_that_crashes_fails_the_call_and_not_the_gate() {
    let manifest = NOTES.replace("count = \"notes.index\"", "count = \"notes.index\"\ncrash = \"notes.index\"\nnoisy = \"notes.index\"");
    let w = World::new(&manifest);
    let mut guest = w.guest();
    guest.call("crash", json!({}));
    w.answer("notes.index", "", "always");
    assert!(guest.closed(), "the runner has to find out: it fails what is pending");

    // Answers nobody asked for stay with the gate.
    let mut guest = w.guest();
    let id = guest.call("noisy", json!({}));
    assert_eq!(guest.reply(id)["result"], "ok");
    let id = guest.call("count", json!({}));
    assert_eq!(guest.reply(id)["id"], id);
    assert!(guest.early.is_empty(), "{:?}", guest.early);
}

#[test]
fn a_line_too_long_ends_that_connection_and_only_that() {
    let w = World::new(NOTES);
    let mut other = w.guest();
    let mut guest = w.guest();
    let huge = "x".repeat(2 << 20);
    let _ = writeln!(guest.out, r#"{{"id":1,"op":"call","method":"list","args":{{"notebook":"a","blob":"{huge}"}}}}"#);
    assert!(guest.closed());
    assert!(w.received().is_empty());
    assert!(w.nothing_pending());

    let mut garbage = w.guest();
    writeln!(garbage.out, "not json").unwrap();
    assert!(garbage.closed());

    // Long but under the limit is the provider's to take.
    let id = other.call("list", json!({ "notebook": "a", "blob": "x".repeat(1 << 19) }));
    w.answer("notes.read", "a", "always");
    assert_eq!(other.reply(id)["result"]["blob"].as_str().unwrap().len(), 1 << 19);
}

#[test]
fn a_call_waiting_for_the_user_holds_up_only_its_own_kind() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let id = guest.call("count", json!({}));
    w.answer("notes.index", "", "always");
    guest.reply(id);

    let waiting = guest.call("list", json!({ "notebook": "casa" }));
    w.asked("notes.read", "casa");
    let passing = guest.call("count", json!({}));
    assert_eq!(guest.reply(passing)["id"], passing);
    assert!(!w.methods_received().iter().any(|m| m == "list"));

    w.answer("notes.read", "casa", "once");
    assert_eq!(guest.reply(waiting)["id"], waiting);
}

#[test]
fn calls_of_one_kind_keep_their_order() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let ids: Vec<u64> = (0..5).map(|n| guest.call("list", json!({ "notebook": "casa", "n": n }))).collect();
    w.answer("notes.read", "casa", "always");
    for id in ids {
        guest.reply(id);
    }
    let order: Vec<i64> = w.received().iter().map(|r| r["args"]["n"].as_i64().unwrap()).collect();
    assert_eq!(order, [0, 1, 2, 3, 4]);
}

#[test]
fn a_subscription_lasts_as_long_as_its_permission() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let id = guest.send(json!({ "op": "subscribe", "path": "notebooks" }));
    w.answer("notes.index", "", "always");
    assert_eq!(guest.reply(id)["event"], json!(["casa"]));

    w.revoke("notes.index", "");
    assert!(guest.closed(), "revoking ends what is already running");

    // As the runner would: it comes back and subscribes again, which asks again.
    let mut guest = w.guest();
    let id = guest.send(json!({ "op": "subscribe", "path": "notebooks" }));
    w.answer("notes.index", "", "deny");
    assert!(denied(&guest.reply(id)));
    assert_eq!(w.received().iter().filter(|r| r["op"] == "subscribe").count(), 1);
}

#[test]
fn unsubscribing_goes_after_a_subscribe_still_waiting() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    let sub = guest.send(json!({ "op": "subscribe", "path": "notebooks" }));
    w.asked("notes.index", "");
    let gone = guest.send(json!({ "op": "unsubscribe", "sub": sub }));
    w.answer("notes.index", "", "once");
    assert_eq!(guest.reply(gone)["id"], gone);
    let received = w.received();
    let ops: Vec<&str> = received.iter().map(|r| r["op"].as_str().unwrap()).collect();
    assert_eq!(ops, ["subscribe", "unsubscribe"]);
}

#[test]
fn asked_by_an_app_trusted_it_passes_and_the_map_still_holds() {
    let manifest = NOTES.replace("trust = \"confined\"", "trust = \"trusted\"");
    let w = World::new(&manifest);
    let root = w.dir.join("apps/notes").canonicalize().unwrap();
    w.broker(json!({ "op": "grant", "app": "notes", "provider": "tessela", "permission": "trust.run", "scope": root }));
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa");
    let id = guest.call("wipe", json!({}));
    assert!(denied(&guest.reply(id)));
    assert_eq!(w.methods_received(), ["list"]);
}

#[test]
fn who_cannot_read_the_token_is_not_answered() {
    let w = World::new(NOTES);
    let token = w.dir.join("run/tessela/broker.token");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&token).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let mut conn = UnixStream::connect(w.dir.join("run/tessela/broker.sock")).unwrap();
    writeln!(conn, r#"{{"op":"decide","id":1,"decision":"always"}}"#).unwrap();
    let mut line = String::new();
    BufReader::new(conn).read_line(&mut line).unwrap();
    assert!(line.contains("token"), "{line}");
}

#[test]
fn a_watcher_that_stops_reading_stops_nothing() {
    let w = World::new(NOTES);
    let mut stuck = UnixStream::connect(w.dir.join("run/tessela/broker.sock")).unwrap();
    writeln!(stuck, "{}", with_token(&w.dir, json!({ "op": "watch" }))).unwrap();
    let mut guest = w.guest();
    for _ in 0..200 {
        let id = guest.call("wipe", json!({ "blob": "x".repeat(200) }));
        assert!(denied(&guest.reply(id)));
    }
    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "once");
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa");
}

/// Not a test: the provider of the one below, as most are, in whatever language. It
/// binds, and that is all it does about the socket: it neither removes one it finds
/// nor the one it made. It is this binary because that is there on every machine;
/// the runner starts it, in the sandbox where there is one. By anyone else, nothing.
#[test]
#[ignore = "started by a_provider_that_leaves_its_socket_behind_comes_back"]
fn provider_that_never_unlinks() {
    let Ok(dir) = std::env::var("TESSELA_SERVICES_DIR") else { return };
    // Only Linux stops it with the runner, and the test may kill that outright.
    let runner = std::os::unix::process::parent_id();
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == runner {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::process::exit(0);
    });
    let listener = UnixListener::bind(Path::new(&dir).join("notes.sock")).unwrap_or_else(|e| {
        eprintln!("cannot bind: {e}");
        std::process::exit(3)
    });
    answers_with_its_pid(&listener);
}

fn answers_with_its_pid(listener: &UnixListener) {
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let mut out = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let request: Value = serde_json::from_str(&line).unwrap();
                if request["method"] == "die" {
                    std::process::exit(1);
                }
                let _ = writeln!(out, "{}", json!({ "id": request["id"], "result": std::process::id() }));
            }
        });
    }
}

/// How long a provider takes to go, in a run that ends: less than a stop waits, more
/// than the next run takes to start.
const ON_ITS_WAY_OUT: Duration = Duration::from_secs(1);

static ITS_SOCKET: OnceLock<CString> = OnceLock::new();

extern "C" fn goes_slowly(_: libc::c_int) {
    // SAFETY: both can be called from a handler, as can reading what was set before it.
    unsafe {
        libc::usleep(ON_ITS_WAY_OUT.as_micros() as libc::c_uint);
        libc::unlink(ITS_SOCKET.get().unwrap().as_ptr());
        libc::_exit(0);
    }
}

/// As the Python SDK and Node have it: the socket removed by its path, at the start and
/// on the way out, whoever's it is by then.
#[test]
#[ignore = "started by a_run_that_ends_leaves_the_next_one_its_socket"]
fn provider_that_unlinks_on_its_way_out() {
    let Ok(dir) = std::env::var("TESSELA_SERVICES_DIR") else { return };
    let path = Path::new(&dir).join("notes.sock");
    ITS_SOCKET.set(CString::new(path.as_os_str().as_bytes()).unwrap()).unwrap();
    // SAFETY: the handler is a plain function that does what a handler may.
    unsafe { libc::signal(libc::SIGTERM, goes_slowly as *const () as libc::sighandler_t) };
    // Only Linux stops it with the runner, and the test may kill that outright.
    let runner = std::os::unix::process::parent_id();
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == runner {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(ON_ITS_WAY_OUT * 3);
        std::process::exit(0);
    });
    let _ = std::fs::remove_file(&path);
    answers_with_its_pid(&UnixListener::bind(path).unwrap());
}

fn manifest_for(helper: &str) -> String {
    format!(
        r#"
name = "notes"
trust = "confined"

[surfaces]

[plugins.notes]
command = [{:?}, "--exact", {helper:?}, "--ignored", "--nocapture"]
services = ["notes"]

[provider]
name = "notes"

[provider.permissions."notes.index"]
title = "Ver os cadernos"

[provider.methods]
count = "notes.index"
die = "notes.index"
"#,
        std::env::current_exe().unwrap()
    )
}

/// A whole run and not a gate started by hand: what restarts a provider is the runner.
#[test]
fn a_provider_that_leaves_its_socket_behind_comes_back() {
    let mut w = World::without_a_gate(&manifest_for("provider_that_never_unlinks"));
    let run = tessela(&w.dir)
        .env("HOME", w.dir.join("state"))
        .arg("run")
        .arg(w.dir.join("apps/notes"))
        .args(["--headless", "--devtools"])
        .spawn()
        .unwrap();
    w.children.push(run);
    let runtime = w.dir.join("run/tessela/notes");
    let (services, gated) = (runtime.join("services/notes.sock"), runtime.join("gated/notes.sock"));
    wait_for("the gate", || UnixStream::connect(&services).is_ok());
    wait_for("the provider", || UnixStream::connect(&gated).is_ok());

    let mut guest = guest_at(&services);
    let id = guest.call("count", json!({}));
    w.answer("notes.index", "", "always");
    let first = guest.reply(id)["result"].clone();
    assert!(first.is_u64(), "{first}");

    guest.call("die", json!({}));
    assert!(guest.closed());
    wait_for("the socket refusing", || UnixStream::connect(&gated).is_err());
    assert!(std::fs::symlink_metadata(&gated).is_ok(), "this provider leaves it there");

    wait_for("another provider answering", || {
        let mut guest = guest_at(&services);
        let id = guest.call("count", json!({}));
        guest.next().is_some_and(|r| r["id"] == id && r["result"].is_u64() && r["result"] != first)
    });

    // Told across the sandbox from time to time, so not at once.
    let plugin = || {
        let mut devtools = UnixStream::connect(runtime.join("devtools.sock")).unwrap();
        writeln!(devtools, "{}", json!({ "op": "overview" })).unwrap();
        let mut line = String::new();
        BufReader::new(devtools).read_line(&mut line).unwrap();
        let overview: Value = serde_json::from_str(&line).unwrap();
        overview["plugins"].as_array().unwrap().iter().find(|p| p["name"] == "notes").unwrap().clone()
    };
    wait_for("devtools to see the second start", || plugin()["starts"] == 2);
    assert_eq!(plugin()["lastExit"], "exited with status 1");
}

/// Quitting and starting again at once is ordinary, and a provider left with no socket
/// is not restarted: it is running, and nothing can reach it until the app is closed.
#[test]
fn a_run_that_ends_leaves_the_next_one_its_socket() {
    let mut w = World::without_a_gate(&manifest_for("provider_that_unlinks_on_its_way_out"));
    let run = |w: &World| {
        tessela(&w.dir).env("HOME", w.dir.join("state")).arg("run").arg(w.dir.join("apps/notes")).args(["--headless", "--devtools"]).spawn().unwrap()
    };
    let runtime = w.dir.join("run/tessela/notes");
    let gated = runtime.join("gated/notes.sock");
    let answering = || {
        let mut conn = UnixStream::connect(&gated).ok()?;
        writeln!(conn, "{}", json!({ "id": 1, "op": "call", "method": "count" })).ok()?;
        let mut line = String::new();
        BufReader::new(conn).read_line(&mut line).ok()?;
        serde_json::from_str::<Value>(&line).ok()?["result"].as_u64()
    };

    let mut first = run(&w);
    wait_for("the provider", || answering().is_some());
    let was = answering();
    // Having answered, it is past the point where a signal stops its plugins.
    wait_for("devtools", || UnixStream::connect(runtime.join("devtools.sock")).is_ok());
    let mut devtools = UnixStream::connect(runtime.join("devtools.sock")).unwrap();
    writeln!(devtools, "{}", json!({ "op": "overview" })).unwrap();
    BufReader::new(devtools).read_line(&mut String::new()).unwrap();

    // SAFETY: a plain system call, to a child not yet reaped.
    unsafe { libc::kill(first.id() as i32, libc::SIGTERM) };
    first.wait().unwrap();
    w.children.push(run(&w));

    wait_for("another provider answering", || answering().is_some_and(|pid| Some(pid) != was));
    let up = answering();
    std::thread::sleep(ON_ITS_WAY_OUT + Duration::from_millis(300));
    assert!(std::fs::symlink_metadata(&gated).is_ok(), "the old provider took the new one's socket");
    assert_eq!(answering(), up);
}

#[test]
fn a_prompt_goes_with_whoever_asked() {
    let w = World::new(NOTES);
    let mut guest = w.guest();
    guest.call("list", json!({ "notebook": "casa" }));
    let asked = w.asked("notes.read", "casa");
    drop(guest);
    wait_for("the prompt to go", || w.nothing_pending());
    wait_for("the reason in the trace", || w.state()["trace"].to_string().contains("asker gone"));

    let late = w.broker(json!({ "op": "decide", "id": asked["id"], "decision": "always" }));
    assert!(late["error"].is_string(), "{late}");
    assert_eq!(w.state()["grants"], json!([]), "nobody waits for it");

    // And whoever asks next is asked for.
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "once");
    assert_eq!(guest.reply(id)["result"]["notebook"], "casa");
}

#[test]
fn a_prompt_stays_for_whoever_still_waits() {
    let w = World::new(NOTES);
    let waiting = |n: usize| w.broker(json!({ "op": "trace", "app": "notes" }))["waiting"].as_array().is_some_and(|l| l.len() == n);
    let mut leaves = w.guest();
    let mut stays = w.guest();
    leaves.call("list", json!({ "notebook": "casa" }));
    w.asked("notes.read", "casa");
    let id = stays.call("list", json!({ "notebook": "casa" }));
    wait_for("both waiting on one prompt", || waiting(2));
    drop(leaves);
    wait_for("one left waiting", || waiting(1));
    assert!(!w.nothing_pending());
    w.answer("notes.read", "casa", "once");
    assert_eq!(stays.reply(id)["result"]["notebook"], "casa");
}

/// The error of a call that had to be refused. Not a result, and nothing of what
/// a person could read as theirs when it was not.
fn error_of(reply: &Value) -> &str {
    assert!(reply.get("result").is_none(), "{reply}");
    reply["error"].as_str().unwrap_or_else(|| panic!("{reply}"))
}

#[test]
fn a_no_says_whose_it_is_and_the_provider_never_sees_it() {
    let w = World::new(NOTES);
    let mut guest = w.guest();

    let id = guest.call("list", json!({ "notebook": "casa" }));
    w.answer("notes.read", "casa", "deny");
    assert_eq!(error_of(&guest.reply(id)), "denied/person: notes.read", "just now, by the person");

    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert_eq!(error_of(&guest.reply(id)), "denied/kept: notes.read", "from then on, without asking");
    assert!(w.nothing_pending());
    assert!(w.methods_received().is_empty(), "{:?}", w.received());
}

#[test]
fn with_nothing_to_ask_with_nobody_denied_anything() {
    // No Settings connected and none installed to start.
    let w = World::start(NOTES, false, |_| {});
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert_eq!(error_of(&guest.reply(id)), "denied/no-prompt: notes.read");
    assert!(w.methods_received().is_empty(), "{:?}", w.received());
    assert!(w.state()["trace"].to_string().contains("nothing to ask with"));
}

#[test]
fn a_broker_that_cannot_be_reached_fails_closed_and_blames_nobody() {
    let mut w = World::new(NOTES);
    let mut guest = w.guest();
    w.broker_dies();
    let id = guest.call("list", json!({ "notebook": "casa" }));
    assert_eq!(error_of(&guest.reply(id)), "denied/broker: notes.read");
    assert!(w.methods_received().is_empty(), "{:?}", w.received());
}

#[test]
fn a_broker_that_cannot_read_its_decisions_fails_closed_and_blames_nobody() {
    let w = World::start(NOTES, true, |dir| {
        std::fs::create_dir_all(dir.join("state/tessela")).unwrap();
        std::fs::write(dir.join("state/tessela/permissions.db"), [7u8; 8192]).unwrap();
    });
    let mut guest = w.guest();
    let id = guest.call("list", json!({ "notebook": "casa" }));
    let error = guest.reply(id);
    assert_eq!(error_of(&error), "denied/broker: notes.read", "and what is wrong stays out of the guest's sight");
    assert!(w.methods_received().is_empty(), "{:?}", w.received());
}

#[test]
fn files_says_no_the_way_a_gate_does() {
    let mut w = World::new(NOTES);
    let mut guest = w.files();
    let dir = w.dir.canonicalize().unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.join("closed")).unwrap();

    let id = guest.call("list", json!({ "path": path("closed") }));
    w.answer("files.read", &path("closed"), "deny");
    assert_eq!(error_of(&guest.reply(id)), "denied/person: files.read", "not a listing that says denied");
    let id = guest.call("list", json!({ "path": path("closed") }));
    assert_eq!(error_of(&guest.reply(id)), "denied/kept: files.read");
    let id = guest.call("open", json!({ "path": path("closed") }));
    assert_eq!(error_of(&guest.reply(id)), "denied/kept: files.read");

    let id = guest.call("list", json!({ "path": path("run") }));
    w.answer("files.read", &path("run"), "once");
    let listed = guest.reply(id);
    assert_eq!(listed["result"]["path"], path("run"), "{listed}");
    assert!(listed["result"]["entries"].is_array(), "{listed}");

    // Asked first: a missing folder answers no more than a forbidden one.
    let id = guest.call("list", json!({ "path": path("gone") }));
    w.answer("files.read", &path("gone"), "once");
    let missing = guest.reply(id);
    assert!(error_of(&missing).starts_with("missing: "), "{missing}");

    w.broker_dies();
    let id = guest.call("list", json!({ "path": path("state") }));
    assert_eq!(error_of(&guest.reply(id)), "denied/broker: files.read");
    let id = guest.call("open", json!({ "path": path("state") }));
    assert_eq!(error_of(&guest.reply(id)), "denied/broker: files.read");
}

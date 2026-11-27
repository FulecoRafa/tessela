//! `platform` against a stand-in broker: the two ways in, and nothing when
//! there is no Tessela. One test, since it sets the environment.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::thread;

use serde_json::{Value, json};
use tessela_service::platform::{self, Ask, Client};
use tessela_service::{Host, Service};

fn greeting(how: &str, services: &PathBuf) -> Value {
    json!({ "app": "fuchico", "id": "dev.fuchico", "trust": "trusted", "approved": true, "how": how, "services": services })
}

/// Answers as the broker's session would, and keeps what it was asked.
fn serve(conn: UnixStream, services: PathBuf, seen: std::sync::mpsc::Sender<Value>) {
    let mut lines = BufReader::new(conn.try_clone().unwrap());
    loop {
        let mut line = String::new();
        if lines.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let req: Value = serde_json::from_str(&line).unwrap();
        let _ = seen.send(req.clone());
        let reply = match req["op"].as_str().unwrap() {
            "hello" => greeting("peer", &services),
            "who" => greeting("launched", &services),
            "attach" => json!({ "services": services }),
            "check" => json!({ "allow": req["permission"] == "calendar.read", "why": null }),
            _ => json!({ "error": "unknown op" }),
        };
        writeln!(&conn, "{reply}").unwrap();
    }
}

#[test]
fn tessela_when_it_is_there_and_nothing_when_it_is_not() {
    let root = std::env::temp_dir().join(format!("tessela-platform-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("tessela")).unwrap();
    // SAFETY: the only test in this binary; nothing else reads the environment.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", &root);
        std::env::set_var("PATH", "/nonexistent");
        std::env::remove_var("TESSELA_BROKER_FD");
    }

    // No broker, no `tessela`: the app goes on by hand.
    assert!(platform::detect().is_none());
    assert_eq!(platform::connect().err().unwrap().kind(), std::io::ErrorKind::NotFound);

    // Connected by itself: `hello`, with the broker's token.
    let services = root.join("services");
    std::fs::write(root.join("tessela/broker.token"), "secret-token\n").unwrap();
    let listener = UnixListener::bind(root.join("tessela/broker.sock")).unwrap();
    let (seen_tx, seen) = std::sync::mpsc::channel();
    {
        let services = services.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let (s, t) = (services.clone(), seen_tx.clone());
                thread::spawn(move || serve(conn.unwrap(), s, t));
            }
        });
    }
    let mut tessela = platform::detect().expect("a broker is there");
    assert_eq!(seen.recv().unwrap(), json!({ "op": "hello", "token": "secret-token" }));
    assert_eq!(tessela.me().app, "fuchico");
    assert_eq!(tessela.me().how, "peer");
    assert_eq!(tessela.attach(&["calendar"]).unwrap(), services);
    assert_eq!(seen.recv().unwrap(), json!({ "op": "attach", "providers": ["calendar"] }));
    let ask = |permission: &str| Ask { provider: "calendar".into(), method: "events".into(), permission: permission.into(), title: "t".into(), scope: "".into() };
    assert!(tessela.check(&ask("calendar.read")).unwrap());
    assert!(!tessela.check(&ask("calendar.write")).unwrap());
    let asked = seen.recv().unwrap();
    assert_eq!((asked["op"].as_str(), asked["provider"].as_str()), (Some("check"), Some("calendar")));
    let _ = seen.recv();
    drop(tessela);

    // Launched by `tessela open`: the connection is inherited, and `who` is asked.
    let (mine, theirs) = UnixStream::pair().unwrap();
    {
        let (s, (t, _)) = (services.clone(), std::sync::mpsc::channel());
        thread::spawn(move || serve(theirs, s, t));
    }
    let fd = mine.into_raw_fd();
    // Another pid's: a child's view of the variable, not taken.
    unsafe { std::env::set_var("TESSELA_BROKER_FD", format!("{fd}:1")) };
    assert_eq!(platform::detect().unwrap().me().how, "peer", "not the inherited one");
    unsafe { std::env::set_var("TESSELA_BROKER_FD", format!("{fd}:{}", std::process::id())) };
    let launched = platform::detect().unwrap();
    assert_eq!(launched.me().how, "launched");

    // A service the app reaches through what it attached.
    let dir = root.join("svc");
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let dir = dir.clone();
        thread::spawn(move || {
            let mut svc = Service::new("calendar");
            svc.topic("events", json!([{ "title": "Dentista" }]));
            svc.method_sync("add", |a: Value| Ok(json!({ "added": a["title"] })));
            let host = Host::new().dir(dir).keep_running_without_parent().add(svc);
            tx.send(host.shutdown_handle()).unwrap();
            host.run(async {})
        });
    }
    let stop = rx.recv().unwrap();
    let sock = dir.join("calendar.sock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while UnixStream::connect(&sock).is_err() {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut calendar = Client::connect(&sock).unwrap();
    assert_eq!(calendar.get("events").unwrap(), json!([{ "title": "Dentista" }]));
    assert_eq!(calendar.call("add", json!({ "title": "Feira" })).unwrap(), json!({ "added": "Feira" }));
    assert!(calendar.call("nope", Value::Null).unwrap_err().to_string().contains("unknown method"));
    stop.stop();
}

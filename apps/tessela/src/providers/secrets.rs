//! `secrets`: an app's passwords and tokens, in the system's vault
//! (docs/adr/0028). Each one belongs to the app that saved it: that app reads,
//! replaces and forgets it asking nothing. Another app's needs a person to
//! say yes, and a confined app never gets one. Running a command as
//! administrator asks every time, and the password goes to the system's own
//! prompt (polkit, Authorization Services), never to tessela.

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tessela_service::{Error, Service, Timer, unblock};

use crate::broker::{self, Verdict};
use crate::vault::{self, Vault};

pub const OTHER: &str = "secrets.other";
const OTHER_TITLE: &str = "Ler um segredo de outro app";
pub const ELEVATE: &str = "secrets.elevate";
const ELEVATE_TITLE: &str = "Executar um comando como administrador";
pub const TITLES: &[(&str, &str)] = &[(OTHER, OTHER_TITLE), (ELEVATE, ELEVATE_TITLE)];

const MAX_NAME: usize = 128;
const MAX_VALUE: usize = 64 * 1024;
const MAX_ARGV: usize = 64;
const MAX_WHY: usize = 200;

/// What the provider needs from around it: the broker that decides and keeps
/// the index, and the system that elevates. Tests put their own.
pub trait Host: Send + Sync {
    fn allowed(&self, method: &str, permission: &str, title: &str, scope: &str) -> Verdict;
    /// The index and the trace (`secret-saved`, `secret-used`, …). Best effort:
    /// a vault that has the secret is what counts.
    fn tell(&self, op: Value);
    fn elevate(&self, argv: &[String]) -> Result<Elevated, String>;
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Elevated {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub struct Secrets {
    app: String,
    vault: Box<dyn Vault>,
    host: Box<dyn Host>,
}

/// A name is a key, not a path: what it may hold is what reads the same in the
/// keychain, in a log and in Settings.
fn valid_name(name: &str) -> Result<(), String> {
    let chars = name.chars().all(|c| c.is_ascii_alphanumeric() || "._-/@".contains(c));
    let parts = name.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
    if name.is_empty() || name.len() > MAX_NAME || !chars || !parts {
        return Err(format!("invalid-name: a secret's name is 1 to {MAX_NAME} of A-Z a-z 0-9 . _ - / @, with no empty, . or .. part"));
    }
    Ok(())
}

fn valid_app(app: &str) -> Result<(), String> {
    if app.is_empty() || app.len() > MAX_NAME || !app.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err("invalid-owner: not the name of an app".into());
    }
    Ok(())
}

/// What a person reads to decide: each word as the shell would need it.
pub fn quoted(argv: &[String]) -> String {
    let one = |a: &String| {
        if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
            a.clone()
        } else {
            format!("'{}'", a.replace('\'', "'\\''"))
        }
    };
    argv.iter().map(one).collect::<Vec<_>>().join(" ")
}

impl Secrets {
    pub fn new(app: String, vault: Box<dyn Vault>, host: Box<dyn Host>) -> Self {
        Self { app, vault, host }
    }

    /// Its own, or with `owner`, another app's.
    pub fn get(&self, name: &str, owner: Option<&str>) -> Result<Option<String>, String> {
        valid_name(name)?;
        let owner = owner.filter(|o| *o != self.app).map(str::to_string);
        if let Some(owner) = &owner {
            valid_app(owner)?;
            let scope = format!("{owner}/{name}");
            self.host.allowed("get", OTHER, OTHER_TITLE, &scope).map_err(|d| d.error(OTHER))?;
        }
        let owner = owner.as_deref().unwrap_or(&self.app);
        valid_app(owner)?;
        let Some(value) = self.vault.get(owner, name)? else { return Ok(None) };
        self.host.tell(json!({ "op": "secret-used", "owner": owner, "name": name, "by": self.app }));
        String::from_utf8(value).map(Some).map_err(|_| "not-text: this secret was not saved as text".into())
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        valid_name(name)?;
        valid_app(&self.app)?;
        if value.len() > MAX_VALUE {
            return Err(format!("too-large: a secret holds up to {MAX_VALUE} bytes"));
        }
        self.vault.set(&self.app, name, value.as_bytes())?;
        self.host.tell(json!({ "op": "secret-saved", "owner": self.app, "name": name }));
        Ok(())
    }

    /// Whether there was one.
    pub fn delete(&self, name: &str) -> Result<bool, String> {
        valid_name(name)?;
        valid_app(&self.app)?;
        let had = self.vault.delete(&self.app, name)?;
        self.host.tell(json!({ "op": "secret-forgotten", "owner": self.app, "name": name }));
        Ok(had)
    }

    /// `argv` as root, after a person said yes to exactly it. What the system
    /// prompt then decides is the system's: tessela only hears how it ended.
    pub fn elevate(&self, argv: &[String], why: &str) -> Result<Elevated, String> {
        if argv.is_empty() || argv.len() > MAX_ARGV || argv.iter().any(|a| a.contains('\0')) || !argv[0].starts_with('/') {
            return Err(format!("invalid-command: an absolute program and up to {} arguments", MAX_ARGV - 1));
        }
        let scope = quoted(argv);
        self.host.allowed("elevate", ELEVATE, ELEVATE_TITLE, &scope).map_err(|d| d.error(ELEVATE))?;
        let why: String = why.chars().take(MAX_WHY).collect();
        let outcome = self.host.elevate(argv);
        let what = match &outcome {
            Ok(e) if e.code == 0 => "elevated".to_string(),
            Ok(e) => format!("elevated, exit {}", e.code),
            Err(e) => format!("not elevated: {}", e.chars().take(120).collect::<String>()),
        };
        self.host.tell(json!({ "op": "happened", "app": self.app, "provider": "secrets", "method": "elevate",
                               "permission": ELEVATE, "scope": scope, "why": what, "reason": why }));
        outcome
    }
}

/// The broker and the system, as they are.
struct Real;

impl Host for Real {
    fn allowed(&self, method: &str, permission: &str, title: &str, scope: &str) -> Verdict {
        broker::allowed("secrets", method, permission, title, scope)
    }

    fn tell(&self, op: Value) {
        if let Err(e) = broker::request(&op) {
            log::warn!("secrets: the broker did not hear {}: {e}", op["op"]);
        }
    }

    fn elevate(&self, argv: &[String]) -> Result<Elevated, String> {
        let out = elevation(argv).output().map_err(|e| format!("cannot ask the system: {e}"))?;
        Ok(Elevated {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// The system's way to run as root behind its own password prompt. On Linux,
/// polkit's `pkexec` (with an agent of the desktop's to ask; not verified
/// here). On macOS, Authorization Services through `osascript`.
fn elevation(argv: &[String]) -> Command {
    if cfg!(target_os = "macos") {
        let script = format!("do shell script \"{}\" with administrator privileges", quoted(argv).replace('\\', "\\\\").replace('"', "\\\""));
        let mut c = Command::new("/usr/bin/osascript");
        c.args(["-e", &script]);
        c
    } else {
        let mut c = Command::new("pkexec");
        c.args(argv);
        c
    }
}

#[derive(Deserialize)]
struct Get {
    name: String,
    #[serde(default)]
    owner: Option<String>,
}

#[derive(Deserialize)]
struct Set {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Elevate {
    argv: Vec<String>,
    #[serde(default)]
    why: String,
}

pub fn run() -> anyhow::Result<()> {
    let app = std::env::var("TESSELA_APP").unwrap_or_default();
    let vault = vault::system().unwrap_or_else(|e| Box::new(vault::Missing(e)));
    let secrets = Arc::new(Secrets::new(app, vault, Box::new(Real)));
    let mut svc = Service::new("secrets");
    let s = secrets.clone();
    svc.method("get", move |a: Get| {
        let s = s.clone();
        async move { unblock(move || s.get(&a.name, a.owner.as_deref())).await.map_err(Error::msg) }
    });
    let s = secrets.clone();
    svc.method("set", move |a: Set| {
        let s = s.clone();
        async move { unblock(move || s.set(&a.name, &a.value)).await.map_err(Error::msg) }
    });
    let s = secrets.clone();
    svc.method("delete", move |a: Name| {
        let s = s.clone();
        async move { unblock(move || s.delete(&a.name)).await.map_err(Error::msg) }
    });
    let s = secrets;
    svc.method("elevate", move |a: Elevate| {
        let s = s.clone();
        async move { unblock(move || s.elevate(&a.argv, &a.why)).await.map_err(Error::msg) }
    });
    svc.run(async {
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    })?;
    Ok(())
}

/// What Settings does to forget one: from the vault, then from the index.
pub fn forget(owner: &str, name: &str) -> Result<bool, String> {
    valid_app(owner)?;
    valid_name(name)?;
    let had = vault::system()?.delete(owner, name)?;
    broker::request(&json!({ "op": "secret-forgotten", "owner": owner, "name": name }))?;
    Ok(had)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Denial;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Seen {
        asked: Mutex<Vec<(String, String)>>,
        told: Mutex<Vec<Value>>,
        elevated: Mutex<Vec<Vec<String>>>,
    }

    struct Fake {
        answer: Verdict,
        seen: Arc<Seen>,
    }

    impl Host for Fake {
        fn allowed(&self, _method: &str, permission: &str, _title: &str, scope: &str) -> Verdict {
            self.seen.asked.lock().unwrap().push((permission.into(), scope.into()));
            self.answer
        }

        fn tell(&self, op: Value) {
            self.seen.told.lock().unwrap().push(op);
        }

        fn elevate(&self, argv: &[String]) -> Result<Elevated, String> {
            self.seen.elevated.lock().unwrap().push(argv.to_vec());
            Ok(Elevated { code: 0, stdout: "done\n".into(), stderr: String::new() })
        }
    }

    /// Two apps on one vault, the person answering `answer` to both.
    fn two(answer: Verdict) -> (Secrets, Secrets, Arc<Seen>) {
        let vault = Arc::new(vault::Memory::default());
        let seen = Arc::new(Seen::default());
        let of = |app: &str| Secrets::new(app.into(), Box::new(Shared(vault.clone())), Box::new(Fake { answer, seen: seen.clone() }));
        (of("mail"), of("chat"), seen)
    }

    struct Shared(Arc<vault::Memory>);

    impl Vault for Shared {
        fn get(&self, o: &str, n: &str) -> Result<Option<Vec<u8>>, String> {
            self.0.get(o, n)
        }
        fn set(&self, o: &str, n: &str, v: &[u8]) -> Result<(), String> {
            self.0.set(o, n, v)
        }
        fn delete(&self, o: &str, n: &str) -> Result<bool, String> {
            self.0.delete(o, n)
        }
    }

    #[test]
    fn an_app_has_its_own_asking_nothing() {
        let (mail, _, seen) = two(Err(Denial::Person));
        mail.set("imap/password", "hunter2").unwrap();
        assert_eq!(mail.get("imap/password", None).unwrap().as_deref(), Some("hunter2"));
        assert_eq!(mail.get("imap/password", Some("mail")).unwrap().as_deref(), Some("hunter2"), "naming itself is still its own");
        assert!(seen.asked.lock().unwrap().is_empty());
        assert!(mail.delete("imap/password").unwrap());
        assert_eq!(mail.get("imap/password", None).unwrap(), None);
        let told: Vec<_> = seen.told.lock().unwrap().iter().map(|op| op["op"].as_str().unwrap().to_string()).collect();
        assert_eq!(told, ["secret-saved", "secret-used", "secret-used", "secret-forgotten"]);
        assert!(seen.told.lock().unwrap().iter().all(|op| !op.to_string().contains("hunter2")), "the index never holds a value");
    }

    #[test]
    fn another_apps_secret_is_asked_for_and_a_no_keeps_it() {
        let (mail, chat, seen) = two(Err(Denial::Person));
        mail.set("token", "s3cret").unwrap();
        assert_eq!(chat.get("token", None).unwrap(), None, "the same name is chat's own, and it has none");
        let e = chat.get("token", Some("mail")).unwrap_err();
        assert!(e.starts_with("denied/person"), "{e}");
        assert_eq!(*seen.asked.lock().unwrap(), [(OTHER.to_string(), "mail/token".to_string())]);

        let (mail, chat, seen) = two(Ok(()));
        mail.set("token", "s3cret").unwrap();
        assert_eq!(chat.get("token", Some("mail")).unwrap().as_deref(), Some("s3cret"));
        let used = seen.told.lock().unwrap().last().cloned().unwrap();
        assert_eq!(used, json!({ "op": "secret-used", "owner": "mail", "name": "token", "by": "chat" }));
    }

    #[test]
    fn a_name_is_a_key_and_not_a_way_out() {
        let (mail, _, _) = two(Ok(()));
        for bad in ["", "a b", "../x", "a//b", "a/./b", "/x", "x/", &"a".repeat(MAX_NAME + 1), "é"] {
            assert!(mail.set(bad, "v").unwrap_err().starts_with("invalid-name"), "{bad:?}");
        }
        assert!(mail.get("x", Some("../mail")).unwrap_err().starts_with("invalid-owner"));
        assert!(mail.set("x", &"v".repeat(MAX_VALUE + 1)).unwrap_err().starts_with("too-large"));
        mail.set("user@host/imap.pass_2-b", "v").unwrap();
    }

    #[test]
    fn without_a_vault_nothing_is_kept_anywhere() {
        let seen = Arc::new(Seen::default());
        let s = Secrets::new("mail".into(), Box::new(vault::Missing(format!("{}: none", vault::NO_VAULT))), Box::new(Fake { answer: Ok(()), seen: seen.clone() }));
        assert!(s.set("token", "v").unwrap_err().starts_with(vault::NO_VAULT));
        assert!(s.get("token", None).unwrap_err().starts_with(vault::NO_VAULT));
        assert!(seen.told.lock().unwrap().is_empty(), "nothing saved, nothing indexed");
    }

    #[test]
    fn elevating_asks_for_exactly_the_command_and_traces_how_it_ended() {
        let (mail, _, seen) = two(Ok(()));
        let argv: Vec<String> = ["/usr/bin/tee", "/etc/hosts entry", "it's"].map(String::from).into();
        let out = mail.elevate(&argv, "add a host").unwrap();
        assert_eq!(out.code, 0);
        let scope = "/usr/bin/tee '/etc/hosts entry' 'it'\\''s'";
        assert_eq!(*seen.asked.lock().unwrap(), [(ELEVATE.to_string(), scope.to_string())]);
        assert_eq!(*seen.elevated.lock().unwrap(), [argv.clone()]);
        let traced = seen.told.lock().unwrap().last().cloned().unwrap();
        assert_eq!((traced["op"].as_str(), traced["why"].as_str(), traced["scope"].as_str()), (Some("happened"), Some("elevated"), Some(scope)));

        let (mail, _, seen) = two(Err(Denial::Person));
        assert!(mail.elevate(&argv, "").unwrap_err().starts_with("denied/person"));
        assert!(seen.elevated.lock().unwrap().is_empty(), "a no runs nothing, and asks the system nothing");
        assert!(mail.elevate(&["rm".to_string()], "").unwrap_err().starts_with("invalid-command"), "a program found on PATH is not what was asked");
    }

    #[test]
    fn the_system_prompt_is_the_one_that_asks_for_the_password() {
        let argv: Vec<String> = ["/bin/echo", "a \"b\""].map(String::from).into();
        let c = elevation(&argv);
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if cfg!(target_os = "macos") {
            assert_eq!(c.get_program(), "/usr/bin/osascript");
            assert_eq!(args, ["-e", "do shell script \"/bin/echo 'a \\\"b\\\"'\" with administrator privileges"]);
        } else {
            assert_eq!(c.get_program(), "pkexec");
            assert_eq!(args, argv);
        }
    }
}

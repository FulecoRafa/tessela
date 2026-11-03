//! Widgets as remote surfaces (docs/adr/0024): the code of a widget runs in a
//! process of the app that offers it, and whoever shows it only draws.
//!
//! ```text
//! sidebar's runner ── spawns ──▶ tessela run <app> --widget <name>
//!    `widgets` module ◀── stdout: {"patches":[...]}   (Remote, below)
//!                     ── stdin:  {"handler":...,"payload":...} ──▶
//! ```
//!
//! ```tsx
//! <Widget app="files" name="recent" />    // needs "provider:registry"
//! ```
//!
//! What arrives is not trusted. [`restricted`] keeps a smaller vocabulary than
//! a surface's (no popups, inputs, windows or dragging; images only `icon:`)
//! and rewrites every handler into an action of this module, so a widget can
//! only ever call back into its own process and never names a function of the
//! host. The vocabulary of the host's guest validates the rest.
//!
//! The process lives as long as the widget is shown. Evaluating it on demand
//! (docs/adr/0024) is still to come, and with it a `refresh` in the manifest.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tessela::core::view::{Node, Patch, ViewTree, styled};
use tessela::core::{Inbound, Lang, Module, ModuleCx};
use tessela::host::{Renderer, Surface, UiEvent};

use crate::project::Project;

const MAX_FRAME: u64 = 1 << 20;
const MAX_NODES: usize = 500;
/// A busy widget backs up in its own pipe instead of flooding the host.
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(50);

const KINDS: &[&str] = &[styled::BOX, styled::LABEL, styled::IMAGE, styled::RING];
const HANDLERS: &[&str] = &["on_click", "on_right_click", "on_middle_click", "on_scroll"];
const REFUSED_PROPS: &[&str] = &["drag", "tooltip_window"];

const LUAU: &str = r#"
local rt = __rt
function Widget(p)
	local tree = rt.wrap(rt.invoke("widgets", "open", { app = p.app, name = p.name }).sig)
	return function() return tree() end
end
"#;

const JS: &str = r#"
"use strict";
(() => {
  const rt = globalThis.__rt;
  rt.define("Widget", ({ app, name }) => {
    const tree = rt.wrap(rt.invoke("widgets", "open", { app, name }).sig);
    return () => tree();
  });
})();
"#;

/// One value of a prop that holds no function of anyone: a function would be
/// the host guest's, named by a process that should not know any.
fn plain(v: &Value) -> bool {
    match v {
        Value::Object(_) => false,
        Value::Array(a) => a.iter().all(plain),
        _ => true,
    }
}

/// The node as a guest element, or `None` if its kind is not allowed here.
fn restricted(n: &Node, widget: u64, count: &mut usize) -> Option<Value> {
    *count += 1;
    if *count > MAX_NODES || !KINDS.contains(&n.kind.as_str()) {
        return None;
    }
    if n.kind == styled::IMAGE && !n.props.get("src").and_then(Value::as_str).is_some_and(|s| s.starts_with("icon:")) {
        return None;
    }
    let mut out = Map::new();
    for (k, v) in &n.props {
        if HANDLERS.contains(&k.as_str()) {
            let args = json!({ "widget": widget, "handler": v });
            out.insert(k.clone(), json!({ "$action": { "module": "widgets", "func": "event", "args": args } }));
        } else if !k.starts_with("on_") && !REFUSED_PROPS.contains(&k.as_str()) && plain(v) {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("type".into(), n.kind.clone().into());
    if let Some(key) = &n.key {
        out.insert("key".into(), key.clone().into());
    }
    let children: Vec<Value> = n.children.iter().filter_map(|c| restricted(c, widget, count)).collect();
    if !children.is_empty() {
        out.insert("children".into(), children.into());
    }
    Some(out.into())
}

struct Running {
    child: Child,
    stdin: ChildStdin,
}

#[derive(Default)]
pub struct Widgets {
    running: Mutex<HashMap<u64, Running>>,
    next_key: AtomicU64,
}

impl Module for Widgets {
    fn name(&self) -> &str {
        "widgets"
    }

    fn prelude(&self, lang: Lang) -> Option<&str> {
        Some(match lang {
            Lang::Luau => LUAU,
            Lang::JavaScript => JS,
        })
    }

    fn invoke(&self, cx: &mut ModuleCx<'_>, func: &str, args: Value) -> Result<Value, String> {
        cx.require("provider:registry")?;
        match func {
            "open" => {
                let (app, name) = (args["app"].as_str().ok_or("missing app")?, args["name"].as_str().ok_or("missing name")?);
                let project = Project::installed()
                    .into_iter()
                    .find(|p| p.name == app)
                    .ok_or_else(|| format!("no app named '{app}'"))?;
                if !project.widgets.iter().any(|w| w.name == name) {
                    return Err(format!("{app} offers no widget '{name}'"));
                }
                let key = self.next_key.fetch_add(1, Ordering::Relaxed) + 1;
                let sig = cx.signal(Value::Null, Some(key))?;
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let project = project.as_widget(name);
                // Someone at a terminal reads it there; otherwise it would be
                // lost in, or lost with, whatever its host does with its own.
                let stderr = if std::io::stderr().is_terminal() { Stdio::inherit() } else { project.fresh_stderr() };
                let mut child = Command::new(exe)
                    .arg("run")
                    .arg(&project.root)
                    .args(["--widget", name])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(stderr)
                    .spawn()
                    .map_err(|e| format!("cannot start {app}: {e}"))?;
                let stdin = child.stdin.take().ok_or("no stdin")?;
                let stdout = child.stdout.take().ok_or("no stdout")?;
                self.running.lock().unwrap().insert(key, Running { child, stdin });
                let sink = cx.sink();
                let who = format!("{app}/{name}");
                std::thread::Builder::new().name("widget".into()).spawn(move || {
                    let mut lines = BufReader::new(stdout);
                    let mut tree = ViewTree::default();
                    loop {
                        let mut line = String::new();
                        match lines.by_ref().take(MAX_FRAME).read_line(&mut line) {
                            Ok(n) if n > 0 && line.ends_with('\n') => {}
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                log::warn!("widget {who}: frame over {MAX_FRAME} bytes");
                                break;
                            }
                        }
                        let patches: Vec<Patch> = match serde_json::from_str(&line) {
                            Ok(p) => p,
                            Err(e) => {
                                log::warn!("widget {who}: {e}");
                                break;
                            }
                        };
                        if let Err(e) = tree.apply(&patches) {
                            log::warn!("widget {who}: {e}");
                            break;
                        }
                        let value = tree
                            .to_node()
                            .and_then(|n| restricted(&n, key, &mut 0))
                            .unwrap_or(Value::Null);
                        sink.send(Inbound::Signal { sig, value });
                        std::thread::sleep(MIN_FRAME_INTERVAL);
                    }
                    sink.send(Inbound::Signal { sig, value: Value::Null });
                }).map_err(|e| e.to_string())?;
                Ok(json!({ "sig": sig }))
            }
            "event" => {
                let key = args["widget"]
                    .as_u64()
                    .or_else(|| args["widget"].as_f64().map(|f| f as u64))
                    .ok_or("missing widget")?;
                let event = json!({ "handler": args["handler"], "payload": args["event"] });
                if let Some(r) = self.running.lock().unwrap().get_mut(&key) {
                    let _ = writeln!(r.stdin, "{event}");
                }
                Ok(Value::Null)
            }
            other => Err(format!("widgets: unknown function '{other}'")),
        }
    }

    fn release(&self, key: u64) {
        if let Some(mut r) = self.running.lock().unwrap().remove(&key) {
            drop(r.stdin);
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }
}

impl Drop for Widgets {
    fn drop(&mut self) {
        for (_, mut r) in self.running.lock().unwrap().drain() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }
}

/// The other end: the renderer of a widget's process. Patches go out on
/// stdout, events come in on stdin, and the end of stdin ends the process.
pub struct Remote;

impl Renderer for Remote {
    fn supports(&self, kind: &str) -> bool {
        tessela::core::view::CORE.contains(&kind) || styled::STYLED.contains(&kind)
    }

    fn run(self, surface: Surface) -> anyhow::Result<()> {
        let Surface { slots, frames, .. } = surface;
        std::thread::Builder::new().name("frames".into()).spawn(move || {
            let mut out = std::io::stdout().lock();
            while let Ok(frame) = frames.recv() {
                let Ok(line) = serde_json::to_string(&frame.patches) else { continue };
                if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                    return;
                }
            }
        })?;
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            let Some(handler) = tessela::core::view::Handler::from_value(&event["handler"]) else { continue };
            if let Some(slot) = slots.first() {
                slot.send(UiEvent::new(handler, event["payload"].clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: &str, props: Value) -> Node {
        let mut n = Node::new(kind);
        n.props = serde_json::from_value(props).unwrap();
        n
    }

    #[test]
    fn handlers_become_actions_of_this_module() {
        let n = node("Box", json!({ "on_click": { "$fn": 7 }, "gap": 4 }));
        let out = restricted(&n, 3, &mut 0).unwrap();
        assert_eq!(out["type"], "Box");
        assert_eq!(out["gap"], 4);
        let action = &out["on_click"]["$action"];
        assert_eq!(action["module"], "widgets");
        assert_eq!(action["args"]["widget"], 3);
        assert_eq!(action["args"]["handler"]["$fn"], 7);
    }

    #[test]
    fn a_widget_cannot_name_a_function_of_the_host() {
        // A prop that smuggles a function, or an action of another module.
        let n = node(
            "Box",
            json!({
                "bg": { "$fn": 1 },
                "gap": [{ "$action": { "module": "service", "func": "call" } }],
                "on_dismiss": { "$fn": 2 },
                "on_key": { "$fn": 3 },
                "drag": "/etc/passwd"
            }),
        );
        let out = restricted(&n, 1, &mut 0).unwrap();
        assert_eq!(out.as_object().unwrap().keys().collect::<Vec<_>>(), ["type"]);
    }

    #[test]
    fn only_a_small_vocabulary_passes() {
        for kind in ["Surface", "Window", "Popup", "Input", "Slider"] {
            assert!(restricted(&node(kind, json!({})), 1, &mut 0).is_none(), "{kind}");
        }
        for src in ["asset:a.png", "file:///etc/x.png"] {
            assert!(restricted(&node("Image", json!({ "src": src })), 1, &mut 0).is_none());
        }
        assert!(restricted(&node("Image", json!({ "src": "icon:folder" })), 1, &mut 0).is_some());
        let mut wide = Node::new("Box");
        wide.children = vec![Node::new("Box"); MAX_NODES + 10];
        let out = restricted(&wide, 1, &mut 0).unwrap();
        assert_eq!(out["children"].as_array().unwrap().len(), MAX_NODES - 1);
    }
}

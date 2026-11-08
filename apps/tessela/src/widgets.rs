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
//! Of the rich components (docs/adr/0026) only Markdown passes: it is read,
//! and a link it is clicked on only tells the widget. TextArea takes the
//! keyboard, and Tree takes focus and keys besides items that are objects.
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
use tessela::core::view::text::error_parts;
use tessela::core::view::{ERROR, Node, Patch, ViewTree, rich, styled};
use tessela::core::{Inbound, Lang, Module, ModuleCx};
use tessela::host::{Renderer, Surface, UiEvent};

use crate::project::Project;

const MAX_FRAME: u64 = 1 << 20;
const MAX_NODES: usize = 500;
/// A busy widget backs up in its own pipe instead of flooding the host.
const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(50);

const KINDS: &[&str] = &[styled::BOX, styled::LABEL, styled::IMAGE, styled::RING, rich::MARKDOWN];
const HANDLERS: &[&str] = &["on_click", "on_right_click", "on_middle_click", "on_scroll", "on_link"];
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

/// In the place of a widget, for a person: whoever shows one knows nothing else
/// of it, and a blank space says that all is well and there is nothing to see.
fn failed(who: &str, why: &str) -> Value {
    const MAX: usize = 300;
    let why = match why.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &why[..end]),
        None => why.to_string(),
    };
    json!({
        "type": styled::BOX,
        "direction": "column",
        "gap": 2,
        "children": [
            { "type": styled::LABEL, "text": format!("⚠ O widget {who} falhou"), "size": 12, "weight": "semibold", "color": "$red", "wrap": true },
            { "type": styled::LABEL, "text": why, "size": 11, "color": "$textMuted", "wrap": true, "lines": 6 },
        ],
    })
}

/// What the host's guest gets for the tree a widget has now. Nothing while it
/// has not drawn; its own error, with the location for its log, if it cannot.
fn shown(who: &str, tree: Option<Node>, widget: u64) -> Value {
    let Some(n) = tree else { return Value::Null };
    if n.is(ERROR) {
        return failed(who, error_parts(n.str("message").unwrap_or_default()).0);
    }
    restricted(&n, widget, &mut 0).unwrap_or_else(|| failed(who, &format!("Um widget não pode mostrar {}.", n.kind)))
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
                // Apps come and go, and whoever shows a widget should outlive
                // one that is gone: what is wrong goes where it would be.
                let who = format!("{app}/{name}");
                let Some(project) = Project::installed().into_iter().find(|p| p.name == app) else {
                    let sig = cx.signal(failed(&who, &format!("Não há um app chamado {app} instalado.")), None)?;
                    return Ok(json!({ "sig": sig }));
                };
                if !project.widgets.iter().any(|w| w.name == name) {
                    let sig = cx.signal(failed(&who, &format!("{app} não oferece um widget chamado {name}.")), None)?;
                    return Ok(json!({ "sig": sig }));
                }
                let key = self.next_key.fetch_add(1, Ordering::Relaxed) + 1;
                let sig = cx.signal(Value::Null, Some(key))?;
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let project = project.as_widget(name);
                // Someone at a terminal reads it there; otherwise it would be
                // lost in, or lost with, whatever its host does with its own.
                let at_terminal = std::io::stderr().is_terminal();
                let stderr = if at_terminal { Stdio::inherit() } else { project.fresh_stderr() };
                let ended = match at_terminal {
                    true => "O processo dele terminou.".to_string(),
                    false => format!("O processo dele terminou. O motivo deve estar em {}.", project.stderr_log().display()),
                };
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
                std::thread::Builder::new().name("widget".into()).spawn(move || {
                    let mut lines = BufReader::new(stdout);
                    let mut tree = ViewTree::default();
                    const UNREADABLE: &str = "O que ele enviou não deu para ler.";
                    let why = loop {
                        let mut line = String::new();
                        match lines.by_ref().take(MAX_FRAME).read_line(&mut line) {
                            Ok(n) if n > 0 && line.ends_with('\n') => {}
                            Ok(0) | Err(_) => break ended.as_str(),
                            Ok(_) => {
                                log::warn!("widget {who}: frame over {MAX_FRAME} bytes");
                                break UNREADABLE;
                            }
                        }
                        let patches: Vec<Patch> = match serde_json::from_str(&line) {
                            Ok(p) => p,
                            Err(e) => {
                                log::warn!("widget {who}: {e}");
                                break UNREADABLE;
                            }
                        };
                        if let Err(e) = tree.apply(&patches) {
                            log::warn!("widget {who}: {e}");
                            break UNREADABLE;
                        }
                        sink.send(Inbound::Signal { sig, value: shown(&who, tree.to_node(), key) });
                        std::thread::sleep(MIN_FRAME_INTERVAL);
                    };
                    sink.send(Inbound::Signal { sig, value: failed(&who, why) });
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
        // Markdown goes as itself, not as its fallback: Text and Column do not pass.
        tessela::core::view::CORE.contains(&kind) || styled::STYLED.contains(&kind) || kind == rich::MARKDOWN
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
        for kind in ["Surface", "Window", "Popup", "Input", "Slider", "TextArea", "Tree"] {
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

    #[test]
    fn markdown_is_read_and_its_links_come_back_here() {
        let n = node("Markdown", json!({ "source": "[a](https://a)", "on_link": { "$fn": 4 } }));
        let out = restricted(&n, 2, &mut 0).unwrap();
        assert_eq!(out["source"], "[a](https://a)");
        let action = &out["on_link"]["$action"];
        assert_eq!(action["module"], "widgets");
        assert_eq!(action["args"]["widget"], 2);
        assert_eq!(action["args"]["handler"]["$fn"], 4);
        assert!(Remote.supports("Markdown") && !Remote.supports("TextArea") && !Remote.supports("Tree"));
    }

    /// Every text of an element, to read what it says.
    fn said(v: &Value) -> String {
        let children = v["children"].as_array().map(|c| c.iter().map(said).collect::<Vec<_>>().join(" "));
        format!("{} {}", v["text"].as_str().unwrap_or(""), children.unwrap_or_default())
    }

    #[test]
    fn a_widget_that_failed_says_so_where_it_would_be() {
        let out = shown("a/b", Some(Node::error("b", "boom (at <eval>:1:1)")), 1);
        let text = said(&out);
        assert!(text.contains("a/b") && text.contains("falhou") && text.contains("boom"), "{text}");
        assert!(!text.contains("<eval>"), "{text}");
        // And in words of the vocabulary a widget has: no special case on the way.
        assert_eq!(out["type"], "Box");
        assert_eq!(out["children"][0]["type"], "Label");
    }

    #[test]
    fn a_widget_of_what_it_may_not_show_says_that_instead_of_nothing() {
        let text = said(&shown("a/b", Some(node("Window", json!({}))), 1));
        assert!(text.contains("falhou") && text.contains("Window"), "{text}");
    }

    #[test]
    fn one_that_has_not_drawn_and_one_that_is_well_are_left_alone() {
        assert_eq!(shown("a/b", None, 1), Value::Null);
        assert_eq!(shown("a/b", Some(node("Box", json!({}))), 1)["type"], "Box");
    }

    #[test]
    fn what_a_widget_throws_is_bounded() {
        let long = "é".repeat(100_000);
        assert!(said(&shown("a/b", Some(Node::error("b", &long)), 1)).chars().count() < 400);
    }
}

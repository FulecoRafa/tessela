//! Devtools: watch a running project from another terminal.
//!
//! `tessela run <project> --devtools` serves `<runtime dir>/devtools.sock`,
//! one JSON request per line; `tessela devtools <command>` is the client.
//!
//! | panel | what | source |
//! |---|---|---|
//! | elements | live trees with node ids, props and handlers | a mirror fed by the same patches the renderer gets |
//! | console | guest `log(...)`, load errors, host warnings | worker probe, logger |
//! | calls | every module call: args, result, time | core invoke trace |
//! | chain | a provider call or intent, whole: who, permission, result, total time | invoke and delivery probes, joined with the broker's trace by the client |
//! | events | clicks/scrolls delivered to guest code | worker probe |
//! | frames | renders: time, patches, live graph objects | worker probe |
//! | perf | per surface: renders, render time, window draw time | worker + renderer probes |
//! | state | shared values, desktop topics, plugins, windows | modules, renderer |
//!
//! Actions: `click` triggers a node's handler as if the user did it; `shot`
//! captures a surface's window with grim; `highlight` outlines a node in the
//! running shell and `pick` makes the next click there select a node instead
//! (reported on the `picks` channel). `tessela devtools ui` is the graphical
//! client (devtools_ui).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossbeam_channel::{Sender, unbounded};
use serde_json::{Value, json};
use tessela::core::{FN, Inbound, InvokeRecord, LogLevel};
use tessela::host::{Frame, GraphStats, Probe, Slot, Trees, UiEvent};
use tessela::view::{Handler, NodeId, ViewTree};

const RING: usize = 1000;
/// Signal values up to this size (JSON bytes) are kept with their delivery.
const SIGNAL_VALUE_MAX: usize = 4096;
/// A call's start and a broker row come from one clock, truncated to ms.
const CHAIN_SLACK_MS: i64 = 2;
pub(crate) const CHANNELS: &[&str] = &[
    "console",
    "calls",
    "events",
    "frames",
    "deliveries",
    "picks",
];

#[derive(Default, Clone)]
struct SurfaceStats {
    loads: u64,
    load_ms: f64,
    files: usize,
    error: Option<String>,
    renders: u64,
    frames: u64,
    patches: u64,
    render_total_ms: f64,
    render_max_ms: f64,
    graph: GraphStats,
    deliveries: u64,
    calls: u64,
    draws: u64,
    draw_total_ms: f64,
}

struct State {
    names: Vec<String>,
    slots: Vec<Slot>,
    trees: Trees,
    surfaces: Vec<SurfaceStats>,
    rings: Vec<(&'static str, VecDeque<Value>)>,
    windows: Value,
    /// Slot → the size its window was last drawn at.
    drawn: std::collections::HashMap<usize, [f32; 2]>,
    /// (slot, signal) → where it comes from: "hyprland:clients", "service:audio/state".
    signal_names: std::collections::HashMap<(usize, u64), String>,
    /// Provider calls and intents as they start and end: `invoke` returns
    /// before the provider answers, so the `calls` channel only saw them leave.
    chain: VecDeque<Value>,
    /// (slot, handler) → the intent it answers.
    intent_handlers: std::collections::HashMap<(usize, u64), String>,
    /// The outlined node, and where the renderer last drew it.
    highlight: Option<(usize, NodeId)>,
    measured: Option<(usize, NodeId, [f32; 4])>,
}

/// What the runner shares with devtools besides the probes.
pub struct Sources {
    pub project: String,
    pub state: Arc<tessela::state::SharedState>,
    pub desktop: Arc<tessela::desktop::Desktop>,
    /// Every configured plugin, wherever they run (outside.rs).
    pub plugins: Arc<dyn Fn() -> std::collections::BTreeMap<String, crate::plugins::PluginStatus> + Send + Sync>,
    /// What keeps this app in, and what does not.
    pub confinement: crate::confine::Statement,
    /// Logical size of the screen surfaces are on, when it is not the
    /// desktop's (--nested).
    pub screen: Option<[f64; 2]>,
}

pub struct Devtools {
    started: Instant,
    state: Mutex<State>,
    watchers: Mutex<Vec<(Vec<String>, Sender<String>)>>,
    sources: Mutex<Option<Sources>>,
    /// Highlight and pick requests, once the renderer attached.
    #[cfg(feature = "gpui")]
    control: Mutex<Option<tessela::gpui::InspectControl>>,
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e6).round() / 1e3
}

/// `fn#12`, `action:service.call(...)`: handlers as devtools show them. Only
/// `on_*` props hold handlers (a bare number would parse as one).
fn handler_label(key: &str, v: &Value) -> Option<String> {
    if !key.starts_with("on_") {
        return None;
    }
    match Handler::from_value(v)? {
        Handler::Fn(id) => Some(format!("fn#{id}")),
        Handler::Action { action } => Some(format!("action:{}.{}", action.module, action.func)),
    }
}

/// One patch in a line: `#45 Label text="22:41"`, `+#12 Box`, `-3 nodes`.
fn describe(tree: Option<&ViewTree>, p: &tessela::view::Patch) -> String {
    use tessela::view::Patch;
    let kind = |id: &NodeId| {
        tree.and_then(|t| t.get(*id))
            .map(|r| r.kind.clone())
            .unwrap_or_default()
    };
    match p {
        Patch::Create { id, kind, .. } => format!("+#{id} {kind}"),
        Patch::Update { id, set, unset } => {
            let mut parts: Vec<String> = set
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{k}={}",
                        handler_label(k, v).unwrap_or_else(|| short(v, 24))
                    )
                })
                .collect();
            parts.extend(unset.iter().map(|k| format!("-{k}")));
            format!("#{id} {} {}", kind(id), parts.join(" "))
        }
        Patch::Children { id, children } => {
            format!("#{id} {} children({})", kind(id), children.len())
        }
        Patch::Root { id } => format!("root #{id}"),
        Patch::Remove { ids } => format!("-{} nodes", ids.len()),
    }
}

fn tree_json(tree: &ViewTree, id: NodeId, depth: usize, max: usize) -> Value {
    let Some(r) = tree.get(id) else {
        return Value::Null;
    };
    let props: serde_json::Map<String, Value> = r
        .props
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                handler_label(k, v)
                    .map(Value::String)
                    .unwrap_or_else(|| v.clone()),
            )
        })
        .collect();
    let children: Vec<Value> = if depth >= max {
        vec![]
    } else {
        r.children
            .iter()
            .map(|c| tree_json(tree, *c, depth + 1, max))
            .collect()
    };
    json!({
        "id": id,
        "kind": r.kind,
        "key": r.key,
        "props": props,
        "children": children,
        "childCount": r.children.len(),
    })
}

impl Devtools {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            state: Mutex::new(State {
                names: vec![],
                slots: vec![],
                trees: Trees::new(0),
                surfaces: vec![],
                rings: CHANNELS.iter().map(|c| (*c, VecDeque::new())).collect(),
                windows: json!([]),
                drawn: Default::default(),
                signal_names: Default::default(),
                chain: VecDeque::new(),
                intent_handlers: Default::default(),
                highlight: None,
                measured: None,
            }),
            watchers: Mutex::default(),
            sources: Mutex::default(),
            #[cfg(feature = "gpui")]
            control: Mutex::default(),
        })
    }

    pub fn attach(&self, sources: Sources) {
        *self.sources.lock().unwrap() = Some(sources);
    }

    fn t(&self) -> f64 {
        (self.started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
    }

    fn name(st: &State, slot: usize) -> String {
        st.names
            .get(slot)
            .cloned()
            .unwrap_or_else(|| format!("#{slot}"))
    }

    fn push(&self, st: &mut State, channel: &'static str, mut record: Value) {
        record["t"] = json!(self.t());
        let line = record.to_string();
        if let Some((_, ring)) = st.rings.iter_mut().find(|(c, _)| *c == channel) {
            ring.push_back(record);
            while ring.len() > RING {
                ring.pop_front();
            }
        }
        self.watchers.lock().unwrap().retain(|(channels, tx)| {
            !channels.iter().any(|c| c == channel)
                || tx
                    .send(format!("{{\"channel\":\"{channel}\",\"record\":{line}}}"))
                    .is_ok()
        });
    }

    fn chain_push(&self, st: &mut State, record: Value) {
        st.chain.push_back(record);
        while st.chain.len() > RING {
            st.chain.pop_front();
        }
    }

    /// A call that went out, if it is one the chain follows.
    fn chain_call(&self, st: &mut State, slot: usize, r: &InvokeRecord) {
        let (provider, method, args, cb) = match (r.module.as_str(), r.func.as_str()) {
            ("service", "call") => (
                r.args["service"].as_str().unwrap_or("?"),
                r.args["method"].as_str().unwrap_or("?"),
                r.args.get("args").cloned().unwrap_or(Value::Null),
                r.args["cb"].get(FN).and_then(Value::as_u64),
            ),
            // The gate decides on a subscription by its path, and it stays open.
            ("service", "subscribe") => (r.args["service"].as_str().unwrap_or("?"), r.args["path"].as_str().unwrap_or("?"), json!("subscribe"), None),
            ("intents", "run") => ("intents", "run", json!({ "name": r.args["name"], "params": r.args["params"] }), None),
            ("intents", "on") => {
                if let (Some(name), Some(f)) = (r.args["name"].as_str(), r.args["cb"].get(FN).and_then(Value::as_u64)) {
                    st.intent_handlers.insert((slot, f), name.to_string());
                }
                return;
            }
            _ => return,
        };
        let took = r.took.as_millis() as i64;
        let mut rec = json!({
            "slot": slot, "surface": Self::name(st, slot), "provider": provider, "method": method,
            "args": short(&args, 80), "fn": cb, "at": crate::broker::now() - took,
            "t": self.t() - r.took.as_secs_f64(), "subscription": r.func == "subscribe",
        });
        // Refused here (a capability, a bad argument): it never left.
        if let Err(e) = &r.result {
            end_call(&mut rec, crate::broker::now(), false, e.clone());
        }
        self.chain_push(st, rec);
    }

    /// The handler ran for `took` just now: the calls it made are its calls.
    /// One that made none and failed is the click that did nothing.
    fn chain_event(&self, st: &mut State, slot: usize, handler: &str, took: Duration, error: Option<&str>) {
        let start = self.t() - took.as_secs_f64() - 0.001;
        let mut any = false;
        for c in st.chain.iter_mut().rev() {
            if c["t"].as_f64().unwrap_or(0.0) < start {
                break;
            }
            if c["slot"] == slot {
                c["by"] = json!(handler);
                any = true;
            }
        }
        if let (false, Some(e)) = (any, error) {
            let rec = json!({ "slot": slot, "surface": Self::name(st, slot), "by": handler, "threw": e,
                              "at": crate::broker::now(), "t": self.t() });
            self.chain_push(st, rec);
        }
    }

    /// What came back for a call in the chain, or an intent arriving here.
    fn chain_delivered(&self, st: &mut State, slot: usize, inbound: &Inbound, took: Duration, error: Option<&str>) {
        let arrived = crate::broker::now() - took.as_millis() as i64;
        let handler_ms = ms(took);
        let open = |c: &Value| c["slot"] == slot && c["done"].is_null() && !c["provider"].is_null();
        let call = match inbound {
            Inbound::Reply { f, value } => {
                let ok = value["ok"] == true;
                let result = if ok { short(&value["value"], 80) } else { value["error"].as_str().unwrap_or("").to_string() };
                st.chain.iter_mut().find(|c| open(c) && c["fn"] == *f).map(|c| (c, ok, result))
            }
            Inbound::Ended { called, error } => {
                let same = |c: &Value| format!("{}.{}", c["provider"].as_str().unwrap_or(""), c["method"].as_str().unwrap_or("")) == *called;
                let found = st.chain.iter_mut().find(|c| open(c) && c["fn"].is_null() && same(c));
                found.map(|c| match error {
                    Some(e) => (c, false, e.clone()),
                    None => (c, true, String::new()),
                })
            }
            Inbound::Callback { f, value } => {
                let Some(name) = st.intent_handlers.get(&(slot, *f)).cloned() else { return };
                let mut rec = json!({
                    "slot": slot, "surface": Self::name(st, slot), "intent": name, "args": short(value, 80),
                    "at": arrived, "t": self.t() - took.as_secs_f64(), "handlerMs": handler_ms,
                });
                if let Some(e) = error {
                    rec["threw"] = json!(e);
                }
                self.chain_push(st, rec);
                return;
            }
            _ => None,
        };
        if let Some((c, ok, result)) = call {
            end_call(c, arrived, ok, result);
            if matches!(inbound, Inbound::Reply { .. }) {
                c["handlerMs"] = json!(handler_ms);
            }
            if let Some(e) = error {
                c["threw"] = json!(e);
            }
        }
    }

    /// Host log lines (warnings and errors from everywhere, info from tessela).
    pub fn host_log(&self, level: log::Level, line: &str) {
        let mut st = self.state.lock().unwrap();
        self.push(
            &mut st,
            "console",
            json!({ "source": "host", "level": level.to_string().to_lowercase(), "text": line }),
        );
    }

    // ------------------------------------------------------------ server

    /// Apart from [`Self::serve`]: a sandbox could not create it.
    pub fn bind(socket: PathBuf) -> anyhow::Result<UnixListener> {
        let _ = std::fs::remove_file(&socket);
        let listener =
            UnixListener::bind(&socket).with_context(|| format!("binding {}", socket.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        }
        log::info!("devtools: {}", socket.display());
        Ok(listener)
    }

    pub fn serve(self: &Arc<Self>, listener: UnixListener) -> anyhow::Result<()> {
        let me = self.clone();
        std::thread::Builder::new()
            .name("devtools".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    let me = me.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = me.connection(conn) {
                            log::debug!("devtools client: {e}");
                        }
                    });
                }
            })?;
        Ok(())
    }

    fn connection(&self, conn: UnixStream) -> anyhow::Result<()> {
        let mut out = conn.try_clone()?;
        for line in BufReader::new(conn).lines() {
            let req: Value = serde_json::from_str(&line?).unwrap_or(Value::Null);
            if req["op"] == "watch" {
                let channels: Vec<String> = req["channels"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|c| c.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_else(|| CHANNELS.iter().map(|c| c.to_string()).collect());
                let (tx, rx) = unbounded();
                self.watchers.lock().unwrap().push((channels, tx));
                for line in rx {
                    writeln!(out, "{line}")?;
                }
                return Ok(());
            }
            let reply = self
                .request(&req)
                .unwrap_or_else(|e| json!({ "error": e.to_string() }));
            writeln!(out, "{reply}")?;
        }
        Ok(())
    }

    fn slot_of(st: &State, req: &Value) -> anyhow::Result<usize> {
        let name = req["surface"].as_str().context("which surface?")?;
        st.names
            .iter()
            .position(|n| n == name)
            .with_context(|| format!("no surface '{name}' (have: {})", st.names.join(", ")))
    }

    fn request(&self, req: &Value) -> anyhow::Result<Value> {
        let op = req["op"].as_str().unwrap_or("overview");
        let st = self.state.lock().unwrap();
        Ok(match op {
            "overview" | "perf" => {
                let src = self.sources.lock().unwrap();
                let surfaces: Vec<Value> = st
                    .surfaces
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        json!({
                            "name": Self::name(&st, i),
                            "loads": s.loads, "loadMs": s.load_ms, "files": s.files, "error": s.error,
                            "renders": s.renders, "frames": s.frames, "patches": s.patches,
                            "renderAvgMs": if s.renders > 0 { (s.render_total_ms / s.renders as f64 * 1000.0).round() / 1000.0 } else { 0.0 },
                            "renderMaxMs": s.render_max_ms,
                            "bindings": s.graph.bindings, "signals": s.graph.signals, "resources": s.graph.resources,
                            "deliveries": s.deliveries, "calls": s.calls,
                            "draws": s.draws,
                            "drawAvgMs": if s.draws > 0 { (s.draw_total_ms / s.draws as f64 * 1000.0).round() / 1000.0 } else { 0.0 },
                        })
                    })
                    .collect();
                json!({
                    "project": src.as_ref().map(|s| s.project.clone()),
                    "uptime": self.t(),
                    "surfaces": surfaces,
                    "windows": st.windows,
                    "plugins": src.as_ref().map(|s| (s.plugins)().into_iter().map(|(n, p)| json!({"name": n, "pid": p.pid, "starts": p.starts, "lastExit": p.last_exit, "services": p.services.iter().map(|(s, up)| json!({"name": s, "up": up})).collect::<Vec<_>>()})).collect::<Vec<_>>()),
                    "highlight": st.highlight.map(|(s, id)| json!({ "surface": Self::name(&st, s), "id": id })),
                    "confinement": src.as_ref().map(|s| s.confinement.clone()),
                })
            }
            "tree" => {
                let slot = Self::slot_of(&st, req)?;
                let tree = st.trees.tree(slot).context("no tree yet")?;
                let root = req["id"].as_u64().or(tree.root()).context("empty tree")?;
                tree_json(tree, root, 0, req["depth"].as_u64().unwrap_or(64) as usize)
            }
            "chain" => {
                let n = req["limit"].as_u64().unwrap_or(50) as usize;
                let src = self.sources.lock().unwrap();
                json!({
                    "project": src.as_ref().map(|s| s.project.clone()),
                    "calls": st.chain.iter().skip(st.chain.len().saturating_sub(n)).collect::<Vec<_>>(),
                })
            }
            "console" | "calls" | "events" | "frames" | "deliveries" | "picks" => {
                let n = req["limit"].as_u64().unwrap_or(50) as usize;
                let ring = &st
                    .rings
                    .iter()
                    .find(|(c, _)| *c == op)
                    .context("channel")?
                    .1;
                Value::Array(
                    ring.iter()
                        .skip(ring.len().saturating_sub(n))
                        .cloned()
                        .collect(),
                )
            }
            "state" => {
                let src = self.sources.lock().unwrap();
                let src = src.as_ref().context("not attached")?;
                json!({ "shared": src.state.snapshot(), "desktop": src.desktop.snapshot() })
            }
            "windows" => st.windows.clone(),
            "set" => {
                let key = req["key"].as_str().context("which key?")?;
                let src = self.sources.lock().unwrap();
                src.as_ref()
                    .context("not attached")?
                    .state
                    .set(key, req["value"].clone());
                json!({ "set": key, "value": req["value"] })
            }
            "click" => {
                let slot = Self::slot_of(&st, req)?;
                let id = req["id"].as_u64().context("which node id?")?;
                let tree = st.trees.tree(slot).context("no tree yet")?;
                let node = tree.get(id).with_context(|| format!("no node #{id}"))?;
                let (prop, payload) = match req["button"].as_str().unwrap_or("left") {
                    _ if req["prop"].is_string() => {
                        (req["prop"].as_str().unwrap_or(""), req["payload"].clone())
                    }
                    "right" => ("on_right_click", Value::Null),
                    "middle" => ("on_middle_click", Value::Null),
                    "scroll" => (
                        "on_scroll",
                        json!({ "delta": req["delta"].as_i64().unwrap_or(1).signum() }),
                    ),
                    _ => ("on_click", Value::Null),
                };
                let prop = handler_prop(prop, |p| node.props.contains_key(p));
                let handler = node
                    .props
                    .get(&prop)
                    .and_then(Handler::from_value)
                    .with_context(|| format!("#{id} ({}) has no {prop}", node.kind))?;
                st.slots[slot].send(UiEvent::new(handler, payload.clone()));
                json!({ "sent": prop, "to": id, "kind": node.kind, "payload": payload })
            }
            "geometry" => {
                let slot = Self::slot_of(&st, req)?;
                let src = self.sources.lock().unwrap();
                let screen = match src.as_ref() {
                    Some(s) => match s.screen {
                        Some([w, h]) => json!({ "width": w, "height": h }),
                        None => s.desktop.snapshot()["hyprland"]["screen"].clone(),
                    },
                    None => Value::Null,
                };
                let win = st
                    .windows
                    .as_array()
                    .and_then(|ws| {
                        ws.iter()
                            .find(|w| w["slot"] == slot && w["popup"].is_null())
                    })
                    .cloned()
                    .context("that surface has no open window")?;
                // The display it renders on (a nested compositor with --nested).
                json!({ "window": win, "drawn": st.drawn.get(&slot), "screen": screen, "display": std::env::var("WAYLAND_DISPLAY").ok() })
            }
            "node" => {
                let slot = Self::slot_of(&st, req)?;
                let id = req["id"].as_u64().context("which node id?")?;
                let tree = st.trees.tree(slot).context("no tree yet")?;
                let mut v = node_json(tree, id).with_context(|| format!("no node #{id}"))?;
                v["surface"] = json!(Self::name(&st, slot));
                v["bounds"] = match st.measured {
                    Some((s, n, b)) if s == slot && n == id => json!(b),
                    _ => Value::Null,
                };
                v
            }
            "highlight" => {
                // Without a surface and id: clear.
                let target = match req["id"].as_u64() {
                    Some(id) => {
                        let slot = Self::slot_of(&st, req)?;
                        st.trees
                            .tree(slot)
                            .and_then(|t| t.get(id))
                            .with_context(|| format!("no node #{id}"))?;
                        Some((slot, id))
                    }
                    None => None,
                };
                self.to_renderer(Ask::Highlight(target))?;
                drop(st);
                let mut st = self.state.lock().unwrap();
                st.highlight = target;
                json!({ "highlight": target.map(|(s, id)| json!({ "surface": Self::name(&st, s), "id": id })) })
            }
            "pick" => {
                let on = req["on"].as_bool().unwrap_or(true);
                self.to_renderer(Ask::Pick(on))?;
                json!({ "picking": on })
            }
            other => anyhow::bail!("unknown op '{other}'"),
        })
    }

    #[cfg(feature = "gpui")]
    fn to_renderer(&self, ask: Ask) -> anyhow::Result<()> {
        use tessela::gpui::InspectCommand;
        let control = self.control.lock().unwrap();
        let control = control
            .as_ref()
            .context("the renderer does not inspect (headless?)")?;
        let command = match ask {
            Ask::Highlight(h) => InspectCommand::Highlight(h),
            Ask::Pick(on) => InspectCommand::Pick(on),
        };
        anyhow::ensure!(control.send(command), "the renderer is gone");
        Ok(())
    }

    #[cfg(not(feature = "gpui"))]
    fn to_renderer(&self, _: Ask) -> anyhow::Result<()> {
        anyhow::bail!("built without the gpui renderer")
    }
}

/// What devtools asks of the renderer (see `tessela::gpui::InspectCommand`).
enum Ask {
    Highlight(Option<(usize, NodeId)>),
    Pick(bool),
}

/// One node in full: props (handlers labeled), handlers by prop, children
/// ids and the path from the root.
fn node_json(tree: &ViewTree, id: NodeId) -> Option<Value> {
    let r = tree.get(id)?;
    let mut props = serde_json::Map::new();
    let mut handlers = serde_json::Map::new();
    for (k, v) in &r.props {
        match handler_label(k, v) {
            Some(h) => {
                handlers.insert(k.clone(), json!(h));
            }
            None => {
                props.insert(k.clone(), v.clone());
            }
        }
    }
    // Parents are not stored: walk down from the root.
    fn path(tree: &ViewTree, at: NodeId, to: NodeId, out: &mut Vec<NodeId>) -> bool {
        out.push(at);
        if at == to {
            return true;
        }
        let children = tree.get(at).map(|r| r.children.clone()).unwrap_or_default();
        if children.into_iter().any(|c| path(tree, c, to, out)) {
            return true;
        }
        out.pop();
        false
    }
    let mut ids = vec![];
    if let Some(root) = tree.root() {
        path(tree, root, id, &mut ids);
    }
    let path: Vec<Value> = ids
        .iter()
        .filter_map(|i| Some(json!({ "id": i, "kind": tree.get(*i)?.kind })))
        .collect();
    Some(json!({
        "id": id,
        "kind": r.kind,
        "key": r.key,
        "props": props,
        "handlers": handlers,
        "children": r.children,
        "path": path,
    }))
}

impl Probe for Devtools {
    fn started(&self, slots: &[Slot]) {
        let mut st = self.state.lock().unwrap();
        st.names = slots.iter().map(|s| s.name.clone()).collect();
        st.slots = slots.to_vec();
        st.trees = Trees::new(slots.len());
        st.surfaces = vec![SurfaceStats::default(); slots.len()];
    }

    fn loaded(&self, slot: usize, name: &str, files: &[PathBuf], took: Duration) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.loads += 1;
            s.load_ms = ms(took);
            s.files = files.len();
            s.error = None;
        }
        let rec = json!({ "source": name, "level": "info", "text": format!("loaded {} files in {:.1} ms", files.len(), ms(took)) });
        self.push(&mut st, "console", rec);
    }

    fn failed(&self, slot: usize, name: &str, error: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.error = Some(error.to_string());
        }
        self.push(
            &mut st,
            "console",
            json!({ "source": name, "level": "error", "text": error }),
        );
    }

    fn rendered(&self, slot: usize, took: Duration, frame: Option<&Frame>, stats: GraphStats) {
        let mut st = self.state.lock().unwrap();
        let t = ms(took);
        let patches = frame.map(|f| f.patches.len()).unwrap_or(0);
        // Described against the tree before applying, to name updated kinds.
        let changes: Vec<String> = frame
            .map(|f| {
                f.patches
                    .iter()
                    .map(|p| describe(st.trees.tree(slot), p))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(f) = frame {
            st.trees.apply(f);
        }
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.renders += 1;
            s.render_total_ms += t;
            s.render_max_ms = s.render_max_ms.max(t);
            s.graph = stats;
            if frame.is_some() {
                s.frames += 1;
                s.patches += patches as u64;
            }
        }
        let name = Self::name(&st, slot);
        let rec = json!({
            "surface": name, "ms": t, "patches": patches, "changes": changes,
            "bindings": stats.bindings, "signals": stats.signals, "resources": stats.resources,
        });
        self.push(&mut st, "frames", rec);
    }

    fn delivered(&self, slot: usize, inbound: &Inbound, took: Duration, error: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.deliveries += 1;
        }
        let (kind, detail) = match inbound {
            Inbound::Signal { sig, value } => {
                let bytes = value.to_string().len();
                // Small values are kept for the devtools network panel.
                let value = if bytes <= SIGNAL_VALUE_MAX {
                    value.clone()
                } else {
                    Value::Null
                };
                (
                    "signal",
                    json!({ "sig": sig, "from": st.signal_names.get(&(slot, *sig)), "bytes": bytes, "value": value }),
                )
            }
            Inbound::Callback { f, value } | Inbound::Reply { f, value } => {
                ("callback", json!({ "fn": f, "value": value }))
            }
            Inbound::Ended { called, error } => ("ended", json!({ "called": called, "error": error })),
            Inbound::Finished(r) => ("finished", json!({ "module": r.module, "key": r.key })),
        };
        let rec = json!({ "surface": Self::name(&st, slot), "kind": kind, "detail": detail, "ms": ms(took), "error": error });
        self.push(&mut st, "deliveries", rec);
        self.chain_delivered(&mut st, slot, inbound, took, error);
    }

    fn event(&self, slot: usize, event: &UiEvent, took: Duration, error: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        let handler = match &event.handler {
            Handler::Fn(id) => format!("fn#{id}"),
            Handler::Action { action } => format!("action:{}.{}", action.module, action.func),
        };
        self.chain_event(&mut st, slot, &handler, took, error);
        let rec = json!({ "surface": Self::name(&st, slot), "handler": handler, "payload": event.payload, "ms": ms(took), "error": error });
        self.push(&mut st, "events", rec);
        if let Some(e) = error {
            let rec = json!({ "source": Self::name(&st, slot), "level": "error", "text": e });
            self.push(&mut st, "console", rec);
        }
    }

    fn log_at(&self, slot: usize, line: &str, at: Option<&str>, level: LogLevel) {
        let mut st = self.state.lock().unwrap();
        let level = match level {
            LogLevel::Log => "log",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        };
        let rec =
            json!({ "source": Self::name(&st, slot), "level": level, "text": line, "at": at });
        self.push(&mut st, "console", rec);
    }

    fn invoke(&self, slot: usize, r: InvokeRecord) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.calls += 1;
        }
        if let Ok(Some(sig)) = r.result.as_ref().map(|v| v["sig"].as_u64()) {
            let what = r.args["topic"]
                .as_str()
                .or(r.args["key"].as_str())
                .map(String::from)
                .unwrap_or_else(|| {
                    format!(
                        "{}/{}",
                        r.args["service"].as_str().unwrap_or("?"),
                        r.args["path"].as_str().unwrap_or("?")
                    )
                });
            st.signal_names
                .insert((slot, sig), format!("{}:{what}", r.module));
        }
        self.chain_call(&mut st, slot, &r);
        let rec = json!({
            "surface": Self::name(&st, slot),
            "call": format!("{}.{}", r.module, r.func),
            "args": r.args,
            "ok": r.result.is_ok(),
            "result": match &r.result { Ok(v) => v.clone(), Err(e) => json!(e) },
            "ms": ms(r.took),
        });
        self.push(&mut st, "calls", rec);
    }
}

#[cfg(feature = "gpui")]
impl tessela::gpui::RenderProbe for Devtools {
    fn rendered(&self, slot: usize, _popup: bool, took: Duration) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.surfaces.get_mut(slot) {
            s.draws += 1;
            s.draw_total_ms += ms(took);
        }
    }

    fn drawn(&self, slot: usize, size: [f32; 2]) {
        self.state.lock().unwrap().drawn.insert(slot, size);
    }

    fn windows(&self, windows: Vec<tessela::gpui::WindowInfo>) {
        self.state.lock().unwrap().windows = serde_json::to_value(windows).unwrap_or(Value::Null);
    }

    fn attach(&self, control: tessela::gpui::InspectControl) {
        *self.control.lock().unwrap() = Some(control);
    }

    fn picked(&self, slot: usize, node: Option<u64>, done: bool) {
        let mut st = self.state.lock().unwrap();
        if done && node.is_some() {
            st.highlight = node.map(|n| (slot, n));
        }
        let kind = node
            .and_then(|n| st.trees.tree(slot)?.get(n))
            .map(|r| r.kind.clone());
        let rec =
            json!({ "surface": Self::name(&st, slot), "id": node, "kind": kind, "done": done });
        self.push(&mut st, "picks", rec);
    }

    fn measured(&self, slot: usize, node: u64, bounds: [f32; 4]) {
        self.state.lock().unwrap().measured = Some((slot, node, bounds));
    }
}

/// The prop a `click --handler` means: `tree` prints handlers without `on_`,
/// and what it shows is a name to ask for.
fn handler_prop(asked: &str, has: impl Fn(&str) -> bool) -> String {
    if has(asked) || asked.starts_with("on_") {
        asked.to_string()
    } else {
        format!("on_{asked}")
    }
}

// ---------------------------------------------------------------- client

pub const USAGE: &str = "\
tessela devtools [--project NAME] <command>
  overview                      surfaces, windows, plugins, what confines it (default)
  perf                          render and draw times per surface
  tree <surface> [--depth N] [--id N] [--compact]
  find <surface> <text>         nodes whose kind or props contain text
  click <surface> <id> [--right|--middle|--scroll ±1|--handler NAME [--payload JSON]]
                                NAME as tree prints it (change) or whole (on_change)
  console|calls|events|frames|deliveries|picks [-n N] [-f]
  chain [-n N]                  provider calls and intents, whole: who called,
                                what the broker decided, how long it waited, result
  watch [channel...]            follow channels (all by default)
  state                         shared values and desktop topics
  set <key> <json>              change a shared value, as an extension would
  windows                       open windows and their placement
  shot <surface> [file.png]     capture the surface's window (grim)
  node <surface> <id>           one node: props, handlers, path; bounds if highlighted and drawn
  highlight <surface> <id>|off  outline a node in the running shell
  pick                          next click in the shell selects a node; prints it
  introspect [service]          the run's services and the bridge's: topics with
                                their values, methods, a provider's permissions
  ui                            graphical devtools (a window of its own)";

pub(crate) fn socket(project: Option<&str>) -> anyhow::Result<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir))
        .join("tessela");
    if let Some(p) = project {
        return Ok(runtime.join(p).join("devtools.sock"));
    }
    let found: Vec<PathBuf> = std::fs::read_dir(&runtime)
        .map(|d| {
            d.flatten()
                .map(|e| e.path().join("devtools.sock"))
                .filter(|p| p.exists())
                .collect()
        })
        .unwrap_or_default();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => anyhow::bail!(
            "no running project with devtools (start it with `tessela run <project> --devtools`)"
        ),
        many => anyhow::bail!(
            "several projects running; pick one with --project: {}",
            many.iter()
                .filter_map(|p| p.parent()?.file_name()?.to_str().map(String::from))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub(crate) fn ask(sock: &Path, req: Value) -> anyhow::Result<Value> {
    let mut s =
        UnixStream::connect(sock).with_context(|| format!("connecting to {}", sock.display()))?;
    writeln!(s, "{req}")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    let v: Value = serde_json::from_str(&line)?;
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        anyhow::bail!("{e}");
    }
    Ok(v)
}

fn short(v: &Value, max: usize) -> String {
    let s = match v {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    };
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s
    }
}

fn end_call(c: &mut Value, done: i64, ok: bool, result: String) {
    c["done"] = json!(done);
    c["ms"] = json!((done - c["at"].as_i64().unwrap_or(done)).max(0));
    c["ok"] = json!(ok);
    c["result"] = json!(result);
}

/// Gives each call the broker's answer to it: the oldest row for the same
/// provider and method that was asked and decided while the call was open. A
/// call that is still open may instead be one of those `waiting`.
fn chain_join(calls: &mut [Value], trace: &[Value], waiting: &[Value], now: i64) {
    let same = |c: &Value, r: &Value| c["provider"] == r["provider"] && c["method"] == r["method"];
    let mut rows: Vec<&Value> = trace.iter().rev().collect();
    let mut standing: Vec<&Value> = waiting.iter().collect();
    for c in calls.iter_mut().filter(|c| !c["provider"].is_null()) {
        let at = c["at"].as_i64().unwrap_or(0) - CHAIN_SLACK_MS;
        let done = c["done"].as_i64().map_or(i64::MAX, |d| d + CHAIN_SLACK_MS);
        let decided = rows.iter().position(|r| {
            let (when, waited) = (r["at"].as_i64().unwrap_or(0), r["waited"].as_i64().unwrap_or(0));
            same(c, r) && when - waited >= at && when <= done
        });
        if let Some(i) = decided {
            c["permission"] = rows.remove(i).clone();
        } else if c["done"].is_null()
            && let Some(i) = standing.iter().position(|r| same(c, r) && r["asked"].as_i64().unwrap_or(0) >= at)
        {
            let r = standing.remove(i);
            c["permission"] = json!({ "permission": r["permission"], "scope": r["scope"], "decision": "asked, no answer yet",
                                      "waited": (now - r["asked"].as_i64().unwrap_or(now)).max(0) });
        }
    }
}

/// With no broker to ask, whether a call was decided is not known. That is not
/// the same as a call that had nothing to decide.
fn chain_not_known(calls: &mut [Value], why: &str) {
    for c in calls.iter_mut().filter(|c| !c["provider"].is_null() && c["permission"].is_null() && !runs_an_intent(c)) {
        c["permission"] = json!({ "decision": why });
    }
}

/// Starting an intent asks no one: an app can only start what it declared.
fn runs_an_intent(c: &Value) -> bool {
    c["provider"] == "intents" && c["method"] == "run"
}

fn duration(millis: i64) -> String {
    if millis < 1000 { format!("{millis}ms") } else { format!("{:.1}s", millis as f64 / 1000.0) }
}

fn chain_line(c: &Value, now: i64) -> String {
    let text = |k: &str| c[k].as_str().unwrap_or("");
    let by = c["by"].as_str().map(|h| format!(" [{h}]")).unwrap_or_default();
    let threw = c["threw"].as_str().map(|e| format!(" · handler threw: {e}")).unwrap_or_default();
    let handled = c["handlerMs"].as_f64().map(|h| format!(" · handler {h:.1}ms")).unwrap_or_default();
    let head = format!("{:>9.3}s {}{by}", c["t"].as_f64().unwrap_or(0.0), text("surface"));
    if !c["intent"].is_null() {
        return format!("{head} ← intent {}({}){handled}{threw}", text("intent"), text("args"));
    }
    if c["provider"].is_null() {
        return format!("{head} → no call{threw}");
    }
    let p = &c["permission"];
    let decision = match p["decision"].as_str() {
        // Before any row: the broker that refused this one kept none, and an
        // older row for the same method would pass for its decision.
        _ if text("result").starts_with("denied/broker") => "the broker gave no answer, so nothing was decided".to_string(),
        None if runs_an_intent(c) => "no permission to ask".to_string(),
        None => "no broker decision".to_string(),
        Some(d) => {
            let waited = p["waited"].as_i64().unwrap_or(0);
            let waited = if waited > 0 { format!(", waited {}", duration(waited)) } else { String::new() };
            // A call refused for what it is has no permission to name: its reason says it all.
            let what = [&p["permission"], &p["scope"]].map(|v| v.as_str().unwrap_or("")).into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
            if what.is_empty() { format!("{d}{waited}") } else { format!("{what}: {d}{waited}") }
        }
    };
    // Open for as long as the surface is: no answer is coming, and none is missing.
    if c["done"].is_null() && c["subscription"] == true {
        return format!("{head} → {}.{}({}) → {decision}", text("provider"), text("method"), text("args"));
    }
    let result = match (c["done"].is_null(), c["ok"] == true) {
        (true, _) => format!("no answer yet · {} so far", duration((now - c["at"].as_i64().unwrap_or(now)).max(0))),
        (false, ok) => {
            let shown = if text("result").is_empty() { String::new() } else { format!(" {}", text("result")) };
            format!("{}{shown} · {}", if ok { "ok" } else { "ERROR" }, duration(c["ms"].as_i64().unwrap_or(0)))
        }
    };
    format!("{head} → {}.{}({}) → {decision} → {result}{handled}{threw}", text("provider"), text("method"), text("args"))
}

fn print_tree(v: &Value, indent: usize, compact: bool) {
    let props = v["props"].as_object();
    let mut parts = vec![];
    let mut handlers = vec![];
    for (k, val) in props.into_iter().flatten() {
        if let Some(name) = k.strip_prefix("on_") {
            handlers.push(name.to_string());
        } else if !compact
            || matches!(
                k.as_str(),
                "text" | "src" | "name" | "label" | "value" | "tooltip" | "message"
            )
        {
            // An `Error` is nothing without what it says, however long.
            let max = if k == "message" { 400 } else { 40 };
            parts.push(format!("{k}={}", short(val, max)));
        }
    }
    let key = v["key"]
        .as_str()
        .map(|k| format!(" key={k:?}"))
        .unwrap_or_default();
    let h = if handlers.is_empty() {
        String::new()
    } else {
        format!(" [{}]", handlers.join(" "))
    };
    println!(
        "{}#{} {}{key} {}{h}",
        "  ".repeat(indent),
        v["id"],
        v["kind"].as_str().unwrap_or("?"),
        parts.join(" ")
    );
    let children = v["children"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for c in children {
        print_tree(c, indent + 1, compact);
    }
    let hidden = v["childCount"].as_u64().unwrap_or(0) as usize
        - children
            .len()
            .min(v["childCount"].as_u64().unwrap_or(0) as usize);
    if hidden > 0 {
        println!("{}… {hidden} more", "  ".repeat(indent + 1));
    }
}

fn find(v: &Value, text: &str, path: &mut Vec<String>, out: &mut Vec<String>) {
    let me = format!("#{} {}", v["id"], v["kind"].as_str().unwrap_or("?"));
    let hay = format!("{} {}", v["kind"], v["props"]).to_lowercase();
    if hay.contains(&text.to_lowercase()) {
        let props: Vec<String> = v["props"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, val)| format!("{k}={}", short(val, 30)))
            .collect();
        out.push(format!(
            "{me} {}\n    in {}",
            props.join(" "),
            if path.is_empty() {
                "(root)".into()
            } else {
                path.join(" › ")
            }
        ));
    }
    path.push(me);
    for c in v["children"].as_array().into_iter().flatten() {
        find(c, text, path, out);
    }
    path.pop();
}

fn print_record(channel: &str, r: &Value) {
    let t = r["t"].as_f64().unwrap_or(0.0);
    let line = match channel {
        "console" => format!(
            "{:<5} [{}] {}{}",
            r["level"].as_str().unwrap_or(""),
            r["source"].as_str().unwrap_or(""),
            r["text"].as_str().unwrap_or(""),
            r["at"]
                .as_str()
                .map(|a| format!("  ({a})"))
                .unwrap_or_default()
        ),
        "calls" => format!(
            "{:<7} {}({}) → {}{} {:.2}ms",
            r["surface"].as_str().unwrap_or(""),
            r["call"].as_str().unwrap_or(""),
            short(&r["args"], 70),
            if r["ok"] == true { "" } else { "ERROR " },
            short(&r["result"], 60),
            r["ms"].as_f64().unwrap_or(0.0)
        ),
        "events" => format!(
            "{:<7} {} {} {:.2}ms{}",
            r["surface"].as_str().unwrap_or(""),
            r["handler"].as_str().unwrap_or(""),
            short(&r["payload"], 40),
            r["ms"].as_f64().unwrap_or(0.0),
            r["error"]
                .as_str()
                .map(|e| format!(" ERROR {e}"))
                .unwrap_or_default()
        ),
        "frames" => format!(
            "{:<7} render {:.2}ms, {} patches · graph {}b/{}s/{}r{}",
            r["surface"].as_str().unwrap_or(""),
            r["ms"].as_f64().unwrap_or(0.0),
            r["patches"],
            r["bindings"],
            r["signals"],
            r["resources"],
            r["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| format!("\n{:>21}{}", "", c.as_str().unwrap_or("")))
                .collect::<String>()
        ),
        "deliveries" => format!(
            "{:<7} {} {} {:.2}ms",
            r["surface"].as_str().unwrap_or(""),
            r["kind"].as_str().unwrap_or(""),
            short(&r["detail"], 60),
            r["ms"].as_f64().unwrap_or(0.0)
        ),
        _ => r.to_string(),
    };
    println!("{t:>9.3}s {line}");
}

/// Where a layer surface is: `[x, y, width, height]`. Without the screen's size
/// only what starts at the top left corner can be told, from the size it was
/// drawn at (which also says how far it stretches between two anchors).
fn shot_region(w: &Value, drawn: &Value, screen: Option<[f64; 2]>) -> Option<[f64; 4]> {
    let [top, right, bottom, left] = [0, 1, 2, 3].map(|i| w["anchors"][i] == true);
    let [mt, mr, mb, ml] = [0, 1, 2, 3].map(|i| w["margin"][i].as_f64().unwrap_or(0.0));
    let (ww, wh) = (
        w["size"][0].as_f64().unwrap_or(0.0),
        w["size"][1].as_f64().unwrap_or(0.0),
    );
    let overlay = w["overlay"] == true;
    let Some([sw, sh]) = screen else {
        let (dw, dh) = (drawn[0].as_f64()?, drawn[1].as_f64()?);
        return (overlay || (top && left)).then_some(if overlay { [0.0, 0.0, dw, dh] } else { [ml, mt, dw, dh] });
    };
    let (x, width) = if overlay || (left && right) {
        (
            if overlay { 0.0 } else { ml },
            if overlay { sw } else { sw - ml - mr },
        )
    } else if right {
        (sw - ww - mr, ww)
    } else if left {
        (ml, ww)
    } else {
        ((sw - ww) / 2.0, ww)
    };
    let (y, height) = if overlay || (top && bottom) {
        (
            if overlay { 0.0 } else { mt },
            if overlay { sh } else { sh - mt - mb },
        )
    } else if bottom {
        (sh - wh - mb, wh)
    } else if top {
        (mt, wh)
    } else {
        ((sh - wh) / 2.0, wh)
    };
    Some([x, y, width, height])
}

/// Captures a surface's window with grim; returns `file (geometry)`. A `Window`
/// is where the compositor put it, unknown here: then the whole display.
pub(crate) fn shot(sock: &Path, surface: &str, file: Option<String>) -> anyhow::Result<String> {
    let g = ask(sock, json!({ "op": "geometry", "surface": surface }))?;
    let (w, s) = (&g["window"], &g["screen"]);
    let screen = s["width"].as_f64().zip(s["height"].as_f64()).map(|(w, h)| [w, h]);
    let file = file.unwrap_or_else(|| format!("{surface}.png"));
    let mut grim = std::process::Command::new("grim");
    let geometry = if w["native"] == true {
        grim.arg(&file);
        "whole display: a Window is placed by the compositor".to_string()
    } else {
        let [x, y, width, height] = shot_region(w, &g["drawn"], screen).with_context(|| {
            format!(
                "cannot tell where '{surface}' is: it is not anchored to the top left and the screen's size is \
                 unknown (it comes from Hyprland or --nested). Run the app with --nested, or capture the whole \
                 display with: grim {file}"
            )
        })?;
        let geometry = format!("{},{} {}x{}", x.round(), y.round(), width.round(), height.round());
        grim.args(["-g", &geometry, &file]);
        geometry
    };
    if let Some(display) = g["display"].as_str() {
        grim.env("WAYLAND_DISPLAY", display);
    }
    match grim.status() {
        Ok(s) if s.success() => Ok(format!("{file} ({geometry})")),
        _ => anyhow::bail!("grim failed or is missing, so nothing was captured ({file}, {geometry})"),
    }
}

pub fn client(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut project = None;
    let mut rest = vec![];
    while let Some(a) = args.next() {
        if a == "--project" {
            project = args.next();
        } else {
            rest.push(a);
        }
    }
    if matches!(rest.first().map(String::as_str), Some("-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    if rest.first().map(String::as_str) == Some("ui") {
        return ui(project);
    }
    let sock = socket(project.as_deref())?;
    let cmd = rest.first().cloned().unwrap_or_else(|| "overview".into());
    let arg = |i: usize| rest.get(i).cloned();
    let flag = |f: &str| rest.iter().position(|a| a == f);
    let num = |f: &str| {
        flag(f)
            .and_then(|i| rest.get(i + 1))
            .and_then(|v| v.parse::<i64>().ok())
    };
    match cmd.as_str() {
        "overview" | "perf" => {
            let v = ask(&sock, json!({ "op": "overview" }))?;
            println!(
                "project {} · up {:.0}s",
                v["project"].as_str().unwrap_or("?"),
                v["uptime"].as_f64().unwrap_or(0.0)
            );
            for s in v["surfaces"].as_array().into_iter().flatten() {
                println!(
                    "  {:<8} {} · {} loads ({:.0} ms, {} files) · {} renders avg {:.2} ms max {:.2} · {} frames {} patches · draw avg {:.2} ms ×{} · graph {} bindings {} signals {} resources · {} calls {} deliveries",
                    s["name"].as_str().unwrap_or(""),
                    if s["error"].is_null() {
                        "ok".to_string()
                    } else {
                        format!("ERROR {}", s["error"].as_str().unwrap_or(""))
                    },
                    s["loads"],
                    s["loadMs"].as_f64().unwrap_or(0.0),
                    s["files"],
                    s["renders"],
                    s["renderAvgMs"].as_f64().unwrap_or(0.0),
                    s["renderMaxMs"].as_f64().unwrap_or(0.0),
                    s["frames"],
                    s["patches"],
                    s["drawAvgMs"].as_f64().unwrap_or(0.0),
                    s["draws"],
                    s["bindings"],
                    s["signals"],
                    s["resources"],
                    s["calls"],
                    s["deliveries"]
                );
            }
            if cmd == "overview" {
                for w in v["windows"].as_array().into_iter().flatten() {
                    if w["native"] == true {
                        println!("  window slot {} native size {}", w["slot"], w["size"]);
                        continue;
                    }
                    println!(
                        "  window slot {} {} {} size {} margin {}{}",
                        w["slot"],
                        w["layer"].as_str().unwrap_or(""),
                        w["anchors"],
                        w["size"],
                        w["margin"],
                        if w["popup"].is_null() {
                            String::new()
                        } else {
                            format!(" popup #{}", w["popup"])
                        }
                    );
                }
                let plugins: Vec<String> = v["plugins"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|p| {
                        let state = match p["pid"].as_u64() {
                            Some(pid) => format!("{} ({pid})", p["name"].as_str().unwrap_or("")),
                            None => format!(
                                "{} (stopped: {})",
                                p["name"].as_str().unwrap_or(""),
                                p["lastExit"].as_str().unwrap_or("not started")
                            ),
                        };
                        // A plugin serving several sockets: say which are down.
                        let services = p["services"].as_array().cloned().unwrap_or_default();
                        let down: Vec<&str> = services
                            .iter()
                            .filter(|s| s["up"] != true)
                            .filter_map(|s| s["name"].as_str())
                            .collect();
                        match (services.len(), down.is_empty()) {
                            (0 | 1, true) => state,
                            (n, true) => format!("{state} [{n} services up]"),
                            _ => format!("{state} [down: {}]", down.join(" ")),
                        }
                    })
                    .collect();
                println!("  plugins: {}", plugins.join(", "));
                if let Ok(statement) = serde_json::from_value::<crate::confine::Statement>(v["confinement"].clone()) {
                    println!("  {}", statement.line());
                }
            }
        }
        "tree" => {
            let surface = arg(1).context("tree <surface>")?;
            let mut req = json!({ "op": "tree", "surface": surface });
            if let Some(d) = num("--depth") {
                req["depth"] = json!(d);
            }
            if let Some(id) = num("--id") {
                req["id"] = json!(id);
            }
            print_tree(&ask(&sock, req)?, 0, flag("--compact").is_some());
        }
        "find" => {
            let (surface, text) = (
                arg(1).context("find <surface> <text>")?,
                arg(2).context("find <surface> <text>")?,
            );
            let tree = ask(&sock, json!({ "op": "tree", "surface": surface }))?;
            let mut out = vec![];
            find(&tree, &text, &mut vec![], &mut out);
            if out.is_empty() {
                println!("nothing matches {text:?}");
            }
            for o in out {
                println!("{o}");
            }
        }
        "click" => {
            let (surface, id) = (
                arg(1).context("click <surface> <id>")?,
                arg(2).context("click <surface> <id>")?,
            );
            let id: u64 = id.trim_start_matches('#').parse()?;
            let button = if flag("--right").is_some() {
                "right"
            } else if flag("--middle").is_some() {
                "middle"
            } else if flag("--scroll").is_some() {
                "scroll"
            } else {
                "left"
            };
            let mut req = json!({ "op": "click", "surface": surface, "id": id, "button": button, "delta": num("--scroll").unwrap_or(1) });
            if let Some(prop) = flag("--handler").and_then(|i| rest.get(i + 1)) {
                req["prop"] = json!(prop);
            }
            if let Some(payload) = flag("--payload").and_then(|i| rest.get(i + 1)) {
                req["payload"] = serde_json::from_str(payload).context("--payload must be JSON")?;
            }
            let v = ask(&sock, req)?;
            println!(
                "sent {} to #{} ({}) {}",
                v["sent"].as_str().unwrap_or(""),
                v["to"],
                v["kind"].as_str().unwrap_or(""),
                v["payload"]
            );
        }
        c @ ("console" | "calls" | "events" | "frames" | "deliveries" | "picks") => {
            if flag("-f").is_some() {
                return watch(&sock, vec![c.to_string()]);
            }
            let v = ask(&sock, json!({ "op": c, "limit": num("-n").unwrap_or(30) }))?;
            for r in v.as_array().into_iter().flatten() {
                print_record(c, r);
            }
        }
        "chain" => {
            let v = ask(&sock, json!({ "op": "chain", "limit": num("-n").unwrap_or(30) }))?;
            let mut calls = v["calls"].as_array().cloned().unwrap_or_default();
            let now = crate::broker::now();
            let decisions = crate::broker::trace_of(v["project"].as_str().unwrap_or(""));
            match &decisions {
                Ok(Some(b)) => chain_join(
                    &mut calls,
                    b["trace"].as_array().map_or(&[], Vec::as_slice),
                    b["waiting"].as_array().map_or(&[], Vec::as_slice),
                    now,
                ),
                Ok(None) => {
                    println!("(no broker running: decisions not shown)");
                    chain_not_known(&mut calls, "decision not known, no broker running");
                }
                Err(_) => chain_not_known(&mut calls, "decision not known, the broker cannot say"),
            }
            for c in &calls {
                println!("{}", chain_line(c, now));
            }
            // The calls are still worth having, but this is not a clean answer.
            if let Err(e) = decisions {
                anyhow::bail!("the broker cannot say what it decided: {e}");
            }
        }
        "watch" => watch(&sock, rest[1..].to_vec())?,
        "state" | "windows" => println!(
            "{}",
            serde_json::to_string_pretty(&ask(&sock, json!({ "op": cmd }))?)?
        ),
        "set" => {
            let (key, value) = (
                arg(1).context("set <key> <json>")?,
                arg(2).context("set <key> <json>")?,
            );
            let value: Value = serde_json::from_str(&value).with_context(|| {
                format!("not JSON: {value} (strings need quotes: '\"drawer\"')")
            })?;
            println!(
                "{}",
                ask(&sock, json!({ "op": "set", "key": key, "value": value }))?
            );
        }
        "shot" => println!(
            "{}",
            shot(&sock, &arg(1).context("shot <surface>")?, arg(2))?
        ),
        "node" => {
            let (surface, id) = (
                arg(1).context("node <surface> <id>")?,
                arg(2).context("node <surface> <id>")?,
            );
            let id: u64 = id.trim_start_matches('#').parse()?;
            let v = ask(&sock, json!({ "op": "node", "surface": surface, "id": id }))?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        "highlight" => {
            let req = match (arg(1), arg(2)) {
                (Some(s), Some(id)) => {
                    json!({ "op": "highlight", "surface": s, "id": id.trim_start_matches('#').parse::<u64>()? })
                }
                _ => json!({ "op": "highlight" }),
            };
            println!("{}", ask(&sock, req)?);
        }
        "pick" => {
            // Listen first, so the pick cannot slip between the two.
            let mut s = UnixStream::connect(&sock)?;
            writeln!(s, "{}", json!({ "op": "watch", "channels": ["picks"] }))?;
            ask(&sock, json!({ "op": "pick", "on": true }))?;
            println!("click a node in the shell (right click cancels)");
            for line in BufReader::new(s).lines() {
                let v: Value = serde_json::from_str(&line?)?;
                let r = &v["record"];
                if r["done"] != true {
                    continue;
                }
                match r["id"].as_u64() {
                    Some(id) => println!(
                        "{} #{id} {}",
                        r["surface"].as_str().unwrap_or(""),
                        r["kind"].as_str().unwrap_or("")
                    ),
                    None => println!("cancelled"),
                }
                break;
            }
        }
        "introspect" => introspect(&sock, arg(1).as_deref())?,
        other => anyhow::bail!("unknown devtools command {other}\n{USAGE}"),
    }
    Ok(())
}

/// The service sockets of a run, and the bridge's: `(name, socket)`, by name.
fn service_sockets(sock: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let dirs = [(sock.with_file_name("services"), ""), (crate::bridge::dir(), "bridge/")];
    for (dir, prefix) in dirs {
        let mut here: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let name = path.file_name()?.to_str()?.strip_suffix(".sock")?.to_string();
                Some((format!("{prefix}{name}"), path))
            })
            .collect();
        here.sort();
        found.extend(here);
    }
    found
}

/// `introspect [service]`: what each service answers, as `busctl introspect`
/// shows a D-Bus object. Topics with their value, methods, and, for an
/// official provider, the permissions it asks for. A guarded topic is not
/// read: that would ask the broker, for nobody, on this command's behalf.
fn introspect(sock: &Path, only: Option<&str>) -> anyhow::Result<()> {
    let sockets: Vec<_> = service_sockets(sock).into_iter().filter(|(n, _)| only.is_none_or(|o| n == o || n.strip_prefix("bridge/") == Some(o))).collect();
    if sockets.is_empty() {
        anyhow::bail!("no service named {}", only.unwrap_or("at all"));
    }
    for (name, path) in sockets {
        let d = match ask(&path, json!({ "id": 1, "op": "describe" })) {
            Ok(d) => d["result"].clone(),
            Err(e) => {
                println!("{name}  (not answering: {e})\n");
                continue;
            }
        };
        println!("{name}  {}", path.display());
        println!("  {:<20} {:<8} VALUE", "NAME", "TYPE");
        let guarded: Vec<&str> = d["guarded"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        for topic in d["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let value = if guarded.contains(&topic) {
                "(guarded: read with a permission)".to_string()
            } else {
                match ask(&path, json!({ "id": 2, "op": "get", "path": topic })) {
                    Ok(v) => short(&v["result"], 60),
                    Err(e) => format!("(error: {e})"),
                }
            };
            println!("  {topic:<20} {:<8} {value}", "topic");
        }
        for method in d["methods"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            println!("  {method:<20} method");
        }
        let provider = name.strip_prefix("bridge/").unwrap_or(&name);
        if !name.starts_with("bridge/")
            && let Some((_, titles)) = crate::providers::TITLES.iter().find(|(p, _)| *p == provider)
        {
            for (permission, title) in titles.iter() {
                println!("  {permission:<20} {:<8} {title}", "perm");
            }
        }
        println!();
    }
    Ok(())
}

fn watch(sock: &Path, channels: Vec<String>) -> anyhow::Result<()> {
    let mut s = UnixStream::connect(sock)?;
    let channels = if channels.is_empty() {
        CHANNELS.iter().map(|c| c.to_string()).collect()
    } else {
        channels
    };
    writeln!(s, "{}", json!({ "op": "watch", "channels": channels }))?;
    for line in BufReader::new(s).lines() {
        let v: Value = serde_json::from_str(&line?)?;
        let channel = v["channel"].as_str().unwrap_or("");
        print!("{channel:<10} ");
        print_record(channel, &v["record"]);
    }
    Ok(())
}

#[cfg(feature = "gpui")]
fn ui(project: Option<String>) -> anyhow::Result<()> {
    crate::devtools_ui::run(project)
}

#[cfg(not(feature = "gpui"))]
fn ui(_: Option<String>) -> anyhow::Result<()> {
    anyhow::bail!("built without the `gpui` feature: no graphical devtools")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessela::view::Patch;

    #[test]
    fn a_shot_without_the_screen_goes_by_what_was_drawn() {
        let at = |anchors: Value, size: Value, overlay: bool| {
            json!({ "anchors": anchors, "size": size, "margin": [4.0, 0.0, 0.0, 8.0], "overlay": overlay })
        };
        let drawn = json!([300.0, 500.0]);
        let screen = Some([1000.0, 800.0]);
        // [top, right, bottom, left]
        let corner = at(json!([true, false, false, true]), json!([300.0, 200.0]), false);
        assert_eq!(shot_region(&corner, &json!([300.0, 200.0]), None), Some([8.0, 4.0, 300.0, 200.0]));
        assert_eq!(shot_region(&corner, &Value::Null, None), None, "not drawn yet");

        // A sidebar: its height is the compositor's.
        let side = at(json!([true, false, true, true]), json!([300.0, 0.0]), false);
        assert_eq!(shot_region(&side, &drawn, None), Some([8.0, 4.0, 300.0, 500.0]));
        assert_eq!(shot_region(&side, &drawn, screen), Some([8.0, 4.0, 300.0, 796.0]));

        let right = at(json!([true, true, false, false]), json!([300.0, 200.0]), false);
        assert_eq!(shot_region(&right, &drawn, None), None);
        assert_eq!(shot_region(&right, &drawn, screen), Some([700.0, 4.0, 300.0, 200.0]));

        let centered = at(json!([false, false, false, false]), json!([300.0, 200.0]), false);
        assert_eq!(shot_region(&centered, &drawn, None), None);
        assert_eq!(shot_region(&centered, &drawn, screen), Some([350.0, 300.0, 300.0, 200.0]));

        let overlay = at(json!([true, true, true, true]), json!([0.0, 0.0]), true);
        assert_eq!(shot_region(&overlay, &drawn, None), Some([0.0, 0.0, 300.0, 500.0]));
    }

    /// Devtools with one surface, `bar`: Surface #1 › Box #2 (on_click) › Label #3.
    fn devtools() -> Arc<Devtools> {
        let d = Devtools::new();
        {
            let mut st = d.state.lock().unwrap();
            st.names = vec!["bar".into()];
            st.trees = Trees::new(1);
            st.surfaces = vec![SurfaceStats::default()];
            let node = |id, kind: &str, props: Value| Patch::Create {
                id,
                kind: kind.into(),
                key: None,
                props: serde_json::from_value(props).unwrap(),
            };
            st.trees.apply(&Frame {
                slot: 0,
                patches: vec![
                    node(1, "Surface", json!({ "anchor": "top" })),
                    node(2, "Box", json!({ "on_click": 7, "gap": 4 })),
                    node(3, "Label", json!({ "text": "hi" })),
                    Patch::Children {
                        id: 1,
                        children: vec![2],
                    },
                    Patch::Children {
                        id: 2,
                        children: vec![3],
                    },
                    Patch::Root { id: 1 },
                ],
            });
        }
        d
    }

    fn call(service: &str, method: &str, cb: Option<u64>) -> InvokeRecord {
        let mut args = json!({ "service": service, "method": method, "args": { "path": "~" } });
        if let Some(f) = cb {
            args["cb"] = json!({ FN: f });
        }
        InvokeRecord {
            extension: "bar".into(),
            module: "service".into(),
            func: "call".into(),
            args,
            result: Ok(Value::Null),
            took: Duration::from_micros(40),
        }
    }

    fn chain(d: &Devtools) -> Vec<Value> {
        d.request(&json!({ "op": "chain" })).unwrap()["calls"].as_array().unwrap().clone()
    }

    #[test]
    fn a_refused_call_says_what_was_refused_with_no_empty_slot() {
        let line = |permission: Value| {
            chain_line(&json!({ "t": 1.0, "surface": "window", "provider": "notes", "method": "wipe", "args": "{}", "done": 2, "ok": false,
                                "result": "denied", "ms": 0, "permission": permission }), 0)
        };
        let refused = line(json!({ "permission": "", "scope": "", "decision": "denied: method 'wipe' is not declared" }));
        assert!(refused.contains("notes.wipe({}) → denied: method 'wipe' is not declared → ERROR"), "{refused}");
        let whole = line(json!({ "permission": "notes.index", "scope": "", "decision": "allowed" }));
        assert!(whole.contains("→ notes.index: allowed →"), "{whole}");
        let scoped = line(json!({ "permission": "notes.read", "scope": "casa", "decision": "denied", "waited": 1500 }));
        assert!(scoped.contains("→ notes.read casa: denied, waited 1.5s →"), "{scoped}");
    }

    #[test]
    fn a_dead_broker_is_not_a_call_with_nothing_to_decide() {
        let call = |provider: &str, method: &str, result: &str| {
            json!({ "t": 1.0, "surface": "window", "provider": provider, "method": method, "args": "{}", "at": 0, "done": 2, "ok": result.is_empty(),
                    "result": result, "ms": 0 })
        };
        let dead = chain_line(&call("notes", "list", "denied/broker: notes.read"), 0);
        assert!(dead.contains("→ the broker gave no answer, so nothing was decided → ERROR denied/broker: notes.read"), "{dead}");
        assert!(!dead.contains("no broker decision"), "{dead}");

        let mut stale = call("files", "list", "denied/broker: files.read");
        stale["permission"] = json!({ "permission": "files.read", "scope": "/x", "decision": "allowed" });
        assert!(chain_line(&stale, 0).contains("the broker gave no answer"), "not an older row's word");

        let intent = chain_line(&call("intents", "run", ""), 0);
        assert!(intent.contains("→ no permission to ask → ok"), "{intent}");

        let quiet = chain_line(&call("files", "stat", ""), 0);
        assert!(quiet.contains("→ no broker decision → ok"), "{quiet}");

        let mut calls = [call("files", "stat", ""), call("intents", "run", ""), json!({ "t": 1.0, "surface": "window" })];
        chain_not_known(&mut calls, "decision not known, no broker running");
        assert!(chain_line(&calls[0], 0).contains("→ decision not known, no broker running → ok"));
        assert!(chain_line(&calls[1], 0).contains("→ no permission to ask → ok"));
        assert!(calls[2]["permission"].is_null());
    }

    #[test]
    fn a_call_stays_open_until_its_answer_arrives() {
        let d = devtools();
        d.invoke(0, call("files", "list", Some(9)));
        d.invoke(0, InvokeRecord { module: "timer".into(), func: "after".into(), ..call("files", "x", None) });
        let open = chain(&d);
        assert_eq!(open.len(), 1, "only provider calls and intents");
        assert_eq!(open[0]["surface"], "bar");
        assert_eq!(open[0]["provider"], "files");
        assert_eq!(open[0]["method"], "list");
        assert!(open[0]["done"].is_null(), "invoke returning is not the provider answering");

        let reply = Inbound::Reply { f: 9, value: json!({ "ok": true, "value": { "state": "ok" } }) };
        d.delivered(0, &reply, Duration::from_micros(10), None);
        let done = &chain(&d)[0];
        assert_eq!(done["ok"], true);
        assert_eq!(done["result"], "{\"state\":\"ok\"}");
        assert!(done["ms"].is_i64());
    }

    #[test]
    fn a_call_nobody_waits_for_still_shows_how_it_ended() {
        let d = devtools();
        d.invoke(0, call("files", "open", None));
        d.invoke(0, call("files", "open", None));
        let failed = Inbound::Ended { called: "files.open".into(), error: Some("denied".into()) };
        d.delivered(0, &failed, Duration::ZERO, None);
        let calls = chain(&d);
        assert_eq!((&calls[0]["ok"], &calls[0]["result"]), (&json!(false), &json!("denied")));
        assert!(calls[1]["done"].is_null(), "in order: the oldest open one ended");
    }

    #[test]
    fn a_call_refused_on_this_side_never_left() {
        let d = devtools();
        let refused = InvokeRecord { result: Err("capability".into()), ..call("files", "list", Some(9)) };
        d.invoke(0, refused);
        assert_eq!(chain(&d)[0]["ok"], false);
        assert_eq!(chain(&d)[0]["result"], "capability");
    }

    #[test]
    fn a_handler_that_threw_on_the_answer_is_in_the_chain() {
        let d = devtools();
        d.invoke(0, call("files", "list", Some(9)));
        let reply = Inbound::Reply { f: 9, value: json!({ "ok": false, "error": "denied" }) };
        d.delivered(0, &reply, Duration::ZERO, Some("boom"));
        let c = &chain(&d)[0];
        assert_eq!((&c["ok"], &c["result"], &c["threw"]), (&json!(false), &json!("denied"), &json!("boom")));
    }

    #[test]
    fn a_click_owns_its_calls_and_one_that_only_failed_is_shown() {
        let d = devtools();
        let click = |error: Option<&str>| {
            let event = UiEvent { handler: Handler::Fn(7), payload: Value::Null };
            d.event(0, &event, Duration::from_millis(50), error);
        };
        d.invoke(0, call("files", "list", Some(9)));
        click(None);
        assert_eq!(chain(&d)[0]["by"], "fn#7");
        std::thread::sleep(Duration::from_millis(80));
        click(Some("boom"));
        let calls = chain(&d);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1]["threw"], "boom");
        assert!(chain_line(&calls[1], 0).contains("no call"));
    }

    #[test]
    fn an_intent_arriving_is_told_from_other_callbacks() {
        let d = devtools();
        let on = InvokeRecord {
            module: "intents".into(),
            func: "on".into(),
            args: json!({ "name": "open-folder", "cb": { FN: 4 } }),
            ..call("x", "y", None)
        };
        d.invoke(0, on);
        assert!(chain(&d).is_empty(), "registering is not a call");
        d.delivered(0, &Inbound::Callback { f: 5, value: json!(1) }, Duration::ZERO, None);
        assert!(chain(&d).is_empty(), "a timer");
        d.delivered(0, &Inbound::Callback { f: 4, value: json!({ "path": "~" }) }, Duration::ZERO, None);
        let line = chain_line(&chain(&d)[0], 0);
        assert!(line.contains("← intent open-folder({\"path\":\"~\"})"), "{line}");
    }

    #[test]
    fn a_subscription_is_in_the_chain_with_its_decision() {
        let d = devtools();
        let subscribe = InvokeRecord {
            module: "service".into(),
            func: "subscribe".into(),
            args: json!({ "service": "notes", "path": "notebooks" }),
            ..call("x", "y", None)
        };
        d.invoke(0, subscribe);
        let mut calls = chain(&d);
        let at = calls[0]["at"].as_i64().unwrap();
        let line = chain_line(&calls[0], at + 60_000);
        assert!(line.contains("notes.notebooks(\"subscribe\") → no broker decision"), "{line}");
        assert!(!line.contains("no answer yet"), "none is coming: {line}");

        let row = json!({ "provider": "notes", "method": "notebooks", "at": at + 4000, "waited": 3900,
                          "decision": "denied by the person", "permission": "notes.index", "scope": "" });
        chain_join(&mut calls, &[row], &[], at + 60_000);
        let line = chain_line(&calls[0], at + 60_000);
        assert!(line.contains("→ notes.index: denied by the person, waited 3.9s"), "{line}");
    }

    #[test]
    fn the_chain_joins_each_call_with_the_row_decided_while_it_was_open() {
        let c = |method: &str, at: i64, done: Option<i64>| {
            json!({ "surface": "window", "provider": "files", "method": method, "at": at, "done": done, "t": 1.0, "args": "{}" })
        };
        let row = |method: &str, at: i64, waited: i64, decision: &str| {
            json!({ "provider": "files", "method": method, "at": at, "waited": waited, "decision": decision,
                    "permission": "files.read", "scope": "/x" })
        };
        let mut calls = vec![
            c("list", 1000, Some(1010)),
            c("list", 2000, Some(6100)),
            c("stat", 7000, Some(7005)),
            c("list", 8000, None),
            c("open", 9000, None),
        ];
        // Newest first, like the broker.
        let trace = [
            row("list", 6090, 4000, "allowed always"),
            row("list", 1005, 0, "allowed"),
            row("open", 500, 0, "before any of these"),
        ];
        let waiting = [json!({ "provider": "files", "method": "open", "permission": "files.read", "scope": "/y", "asked": 9001 })];
        chain_join(&mut calls, &trace, &waiting, 9501);
        assert_eq!(calls[0]["permission"]["decision"], "allowed");
        assert_eq!(calls[1]["permission"]["decision"], "allowed always");
        assert_eq!(calls[1]["permission"]["waited"], 4000);
        assert!(calls[2]["permission"].is_null(), "this method asks nothing");
        assert!(calls[3]["permission"].is_null());
        assert_eq!(calls[4]["permission"]["decision"], "asked, no answer yet");
        assert_eq!(calls[4]["permission"]["waited"], 500);
        assert!(chain_line(&calls[1], 0).contains("waited 4.0s"));
        assert!(chain_line(&calls[2], 0).contains("no broker decision"));
        assert!(chain_line(&calls[4], 9501).contains("no answer yet · 501ms so far"));
    }

    #[test]
    fn two_calls_on_one_answer_take_one_row_each() {
        let c = json!({ "provider": "files", "method": "list", "at": 100, "done": 300, "surface": "w" });
        let mut calls = vec![c.clone(), c];
        let trace = [
            json!({ "provider": "files", "method": "list", "at": 200, "waited": 50, "decision": "second" }),
            json!({ "provider": "files", "method": "list", "at": 200, "waited": 90, "decision": "first" }),
        ];
        chain_join(&mut calls, &trace, &[], 400);
        assert_eq!(calls[0]["permission"]["decision"], "first");
        assert_eq!(calls[1]["permission"]["decision"], "second");
    }

    #[test]
    fn node_has_props_handlers_and_path() {
        let d = devtools();
        let v = d
            .request(&json!({ "op": "node", "surface": "bar", "id": 2 }))
            .unwrap();
        assert_eq!(v["kind"], "Box");
        assert_eq!(v["props"], json!({ "gap": 4 }));
        assert_eq!(v["handlers"], json!({ "on_click": "fn#7" }));
        assert_eq!(v["children"], json!([3]));
        let path: Vec<u64> = v["path"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_u64().unwrap())
            .collect();
        assert_eq!(path, [1, 2]);
        assert!(v["bounds"].is_null(), "not measured yet");
        assert!(
            d.request(&json!({ "op": "node", "surface": "bar", "id": 9 }))
                .is_err()
        );
    }

    #[test]
    fn click_takes_a_handler_by_the_name_tree_prints() {
        let has = |p: &str| p == "on_change";
        assert_eq!(handler_prop("change", has), "on_change");
        assert_eq!(handler_prop("on_change", has), "on_change");
        // Neither there: the refusal names the prop as a handler.
        assert_eq!(handler_prop("submit", has), "on_submit");
        assert_eq!(handler_prop("on_submit", has), "on_submit");
        // A prop of that very name wins over the prefix.
        assert_eq!(handler_prop("change", |p| p == "change"), "change");
    }

    #[cfg(feature = "gpui")]
    #[test]
    fn highlight_and_pick_go_to_the_renderer() {
        use futures::StreamExt;
        use tessela::gpui::{InspectCommand, InspectControl, RenderProbe};

        let d = devtools();
        let highlight = json!({ "op": "highlight", "surface": "bar", "id": 3 });
        let err = d.request(&highlight).unwrap_err().to_string();
        assert!(err.contains("does not inspect"), "{err}");

        let (control, mut commands) = InspectControl::channel();
        RenderProbe::attach(&*d, control);
        let v = d.request(&highlight).unwrap();
        assert_eq!(v["highlight"], json!({ "surface": "bar", "id": 3 }));
        let next = |c: &mut futures::channel::mpsc::UnboundedReceiver<InspectCommand>| {
            futures::executor::block_on(c.next()).unwrap()
        };
        assert_eq!(next(&mut commands), InspectCommand::Highlight(Some((0, 3))));
        // Unknown nodes are refused; no id clears.
        assert!(
            d.request(&json!({ "op": "highlight", "surface": "bar", "id": 99 }))
                .is_err()
        );
        let v = d.request(&json!({ "op": "highlight" })).unwrap();
        assert!(v["highlight"].is_null());
        assert_eq!(next(&mut commands), InspectCommand::Highlight(None));

        d.request(&json!({ "op": "pick" })).unwrap();
        assert_eq!(next(&mut commands), InspectCommand::Pick(true));
        // The renderer reports the hover, then the click.
        d.picked(0, Some(2), false);
        d.picked(0, Some(3), true);
        let picks = d.request(&json!({ "op": "picks" })).unwrap();
        assert_eq!(picks.as_array().unwrap().len(), 2);
        assert_eq!(picks[1]["id"], 3);
        assert_eq!(picks[1]["kind"], "Label");
        assert_eq!(picks[1]["done"], true);
        assert_eq!(
            d.state.lock().unwrap().highlight,
            Some((0, 3)),
            "a pick selects"
        );

        // Bounds the renderer measured show up in `node`.
        d.measured(0, 3, [10.0, 4.0, 80.0, 16.0]);
        let v = d
            .request(&json!({ "op": "node", "surface": "bar", "id": 3 }))
            .unwrap();
        assert_eq!(v["bounds"], json!([10.0, 4.0, 80.0, 16.0]));
    }

    #[test]
    fn picks_is_a_channel_and_log_lines_carry_their_place() {
        assert!(CHANNELS.contains(&"picks"));
        let d = devtools();
        let (tx, rx) = unbounded();
        d.watchers
            .lock()
            .unwrap()
            .push((vec!["console".into()], tx));
        d.log_at(0, "hello", Some("src/bar.tsx:12"), LogLevel::Warn);
        let line: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["channel"], "console");
        assert_eq!(line["record"]["level"], "warn");
        assert_eq!(line["record"]["at"], "src/bar.tsx:12");
        assert_eq!(line["record"]["source"], "bar");
    }
}

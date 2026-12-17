//! Behaviour every engine must share, and the sandbox guarantees, tested
//! through the public API with real engines and a real socket module.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, unbounded};
use serde_json::{Value, json};
use tessela::core::{
    FnId, Grants, Handler, Inbound, Instance, InstanceSpec, Limits, Module, Node, PersistStore,
    Sink, Vocabulary,
};
use tessela::proto::{Op, Request, Response, encode};
use tessela::unix::UnixServices;
use tessela::view::ERROR;

fn limits() -> Limits {
    Limits {
        memory_bytes: 8 << 20,
        budget: Duration::from_millis(100),
        ..Limits::default()
    }
}

struct Harness {
    inst: Instance,
    inbound: Receiver<Inbound>,
}

fn text(s: &str) -> Node {
    Node::new("Text").prop("text", s)
}

fn fn_id(n: &Node, prop: &str) -> Option<FnId> {
    match n.handler(prop) {
        Some(Handler::Fn(id)) => Some(id),
        _ => None,
    }
}

impl Harness {
    fn try_new(
        file: &str,
        src: &str,
        caps: &[&str],
        modules: Vec<Arc<dyn Module>>,
    ) -> Result<Self, String> {
        Self::with(file, src, caps, modules, None)
    }

    fn with(
        file: &str,
        src: &str,
        caps: &[&str],
        modules: Vec<Arc<dyn Module>>,
        persist: Option<PersistStore>,
    ) -> Result<Self, String> {
        let (tx, inbound) = unbounded();
        let inst = Instance::new(InstanceSpec {
            name: "test",
            file,
            source: src,
            grants: Grants::new(caps.iter().map(|s| s.to_string())),
            limits: limits(),
            engines: &tessela::engines(),
            modules,
            vocabulary: Arc::new(Vocabulary::default()),
            sink: Sink::new(move |i| {
                let _ = tx.send(i);
            }),
            persist,
            sources: None,
            trace: None,
        })
        .map_err(|e| e.0)?;
        Ok(Self { inst, inbound })
    }

    fn new(file: &str, src: &str, caps: &[&str], modules: Vec<Arc<dyn Module>>) -> Self {
        Self::try_new(file, src, caps, modules).unwrap_or_else(|e| panic!("load failed: {e}"))
    }

    fn plain(file: &str, src: &str) -> Self {
        Self::new(file, src, &[], vec![])
    }

    /// Deliver module inputs until `done(render)` holds or the timeout passes.
    fn pump_until(&mut self, mut done: impl FnMut(&Node) -> bool) -> Node {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let node = self.inst.render();
            if done(&node) {
                return node;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.inbound.recv_timeout(left) {
                Ok(i) => {
                    let _ = self.inst.deliver(i);
                }
                Err(_) => panic!("timed out; last render: {node:?}"),
            }
        }
    }

    fn logs(&mut self) -> Vec<String> {
        self.inst.take_logs()
    }
}

fn load_err(file: &str, src: &str) -> String {
    match Harness::try_new(file, src, &[], vec![]) {
        Ok(mut h) => match h.inst.render() {
            n if n.is(ERROR) => n.str("message").unwrap_or("").to_string(),
            other => panic!("expected an error, rendered {other:?}"),
        },
        Err(e) => e,
    }
}

fn pill(node: &Node) -> (&str, Option<FnId>) {
    match node.kind.as_str() {
        "Pill" => (node.str("label").unwrap(), fn_id(node, "on_click")),
        "Row" => pill(&node.children[0]),
        _ => panic!("not a pill: {node:?}"),
    }
}

// ---------------------------------------------------------------- reactivity

const LUA_COUNTER: &str = r#"
local n = signal(0)
return Row {
  gap = 4,
  Pill {
    icon = "plus",
    label = function() log("label"); return "clicks: " .. n() end,
    on_click = function() n:update(function(v) return v + 1 end) end,
  },
  Text { text = "static", tone = "muted" },
}
"#;

const TSX_COUNTER: &str = r#"
export default function Counter() {
  const n = signal<number>(0);
  return (
    <Row gap={4}>
      <Pill icon="plus"
            label={() => { log("label"); return `clicks: ${n()}`; }}
            onClick={() => n.update((v: number) => v + 1)} />
      <Text text="static" tone="muted" />
    </Row>
  );
}
"#;

fn counter_behaves(file: &str, src: &str) {
    let mut h = Harness::plain(file, src);
    let tree = h.inst.render();
    let (label, click) = pill(&tree);
    assert_eq!(label, "clicks: 0");
    assert!(tree.is("Row"));
    assert_eq!(tree.f32("gap"), Some(4.0));
    assert_eq!(tree.children[1], text("static").prop("tone", "muted"));
    assert_eq!(h.logs(), ["label"]);

    // Nothing changed: re-render must not re-enter the guest.
    h.inst.render();
    assert!(h.logs().is_empty(), "clean bindings are cached");

    h.inst.ui(click.unwrap(), Value::Null).unwrap();
    assert!(h.inst.needs_render());
    assert_eq!(pill(&h.inst.render()).0, "clicks: 1");
    assert_eq!(h.logs(), ["label"], "only the dependent binding re-ran");
}

#[test]
fn lua_counter() {
    counter_behaves("counter.luau", LUA_COUNTER);
}

#[test]
fn tsx_counter() {
    counter_behaves("counter.tsx", TSX_COUNTER);
}

#[test]
fn whole_widget_function_rerenders_react_style() {
    let mut h = Harness::plain(
        "w.luau",
        r#"
local on = signal(false)
return function()
  return Pill { label = on() and "on" or "off", active = on(), on_click = function() on:set(not on:peek()) end }
end
"#,
    );
    let tree = h.inst.render();
    let (label, click) = pill(&tree);
    assert_eq!(label, "off");
    let click = click.unwrap();
    h.inst.ui(click, Value::Null).unwrap();
    assert!(h.inst.render().bool("active"));
    // The old click handler was owned by the previous render and is gone.
    assert!(h.inst.ui(click, Value::Null).is_err());
}

#[test]
fn rebuilding_lists_does_not_leak() {
    let mut h = Harness::plain(
        "list.tsx",
        r#"
const items = signal<number[]>([1, 2, 3]);
export default () => (
  <Column>
    {() => items().map((i: number) => <Button label={() => `#${i}`} onClick={() => items.set([...items.peek(), i])} />)}
  </Column>
);
"#,
    );
    h.inst.render();
    assert_eq!(h.inst.live_counts(), (3 + 1, 1));
    for _ in 0..50 {
        let handler = first_button(&h.inst.render());
        h.inst.ui(handler, Value::Null).unwrap();
        h.inst.render();
    }
    assert_eq!(h.inst.render().children.len(), 53);
    // One label binding per item plus the list binding; nothing from older renders.
    assert_eq!(h.inst.live_counts(), (53 + 1, 1));
}

fn first_button(n: &Node) -> FnId {
    match n.kind.as_str() {
        "Column" => first_button(&n.children[0]),
        "Button" => fn_id(n, "on_click").unwrap(),
        _ => panic!("{n:?}"),
    }
}

// ---------------------------------------------------------------- modules: service over a real socket

/// A one-connection `power` service. Records every op it receives.
fn power_service(dir: &std::path::Path) -> Receiver<String> {
    let listener = UnixListener::bind(dir.join("power.sock")).unwrap();
    let (ops_tx, ops) = unbounded();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut w = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let req: Request = serde_json::from_str(&line).unwrap();
            let reply = match &req.op {
                Op::Subscribe { .. } => {
                    Response::event(req.id, json!({"percent": 87, "charging": true}))
                }
                Op::Call { method, args } if method == "set_profile" => {
                    Response::result(req.id, args["profile"].clone())
                }
                Op::Call { method, .. } if method == "hang_up" => return, // drops the connection
                _ => Response::result(req.id, Value::Null),
            };
            let _ = ops_tx.send(
                format!("{:?}", req.op)
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .to_string(),
            );
            w.write_all(encode(&reply).as_bytes()).unwrap();
        }
    });
    ops
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tessela-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wait_for_log(h: &mut Harness, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        seen.extend(h.logs());
        if seen.iter().any(|l| l == want) {
            return;
        }
        if let Ok(i) = h.inbound.recv_timeout(Duration::from_millis(50)) {
            let _ = h.inst.deliver(i);
        }
    }
    panic!("never logged {want:?}; saw {seen:?}");
}

const LUA_BATTERY: &str = r#"
local power = use("power")
local bat = power:subscribe("battery")
return Pill {
  icon = "battery",
  label = function()
    local b = bat()
    if not b then return "—" end
    return b.percent .. "%" .. (b.charging and "+" or "")
  end,
  on_click = function()
    power:call("set_profile", { profile = "performance" }, function(r)
      log("profile is now " .. r.value)
      power:call("hang_up")
    end)
  end,
}
"#;

const TSX_BATTERY: &str = r#"
interface Battery { percent: number; charging: boolean }
export default function BatteryPill() {
  const power = use("power");
  const bat = power.subscribe("battery");
  const label = () => {
    const b = bat() as Battery | null;
    return b ? `${b.percent}%${b.charging ? "+" : ""}` : "—";
  };
  return <Pill icon="battery" label={label}
    onClick={() => power.call("set_profile", { profile: "performance" },
      (r: { value: string }) => { log(`profile is now ${r.value}`); power.call("hang_up"); })} />;
}
"#;

fn battery_flow(tag: &str, file: &str, src: &str) {
    let dir = temp_dir(tag);
    let _ops = power_service(&dir);
    let services: Arc<dyn Module> = Arc::new(UnixServices::new([dir.clone()]));
    let mut h = Harness::new(file, src, &["service:power"], vec![services]);

    let tree = h.pump_until(|n| pill(n).0 == "87%+");
    h.inst.ui(pill(&tree).1.unwrap(), Value::Null).unwrap();
    wait_for_log(&mut h, "profile is now performance");
    // The service hung up: the subscription becomes unavailable (nil/null).
    h.pump_until(|n| pill(n).0 == "—");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lua_service() {
    battery_flow("lua", "battery.luau", LUA_BATTERY);
}

#[test]
fn tsx_service() {
    battery_flow("tsx", "battery.tsx", TSX_BATTERY);
}

#[test]
fn dropping_an_instance_releases_subscriptions() {
    let dir = temp_dir("drop");
    let ops = power_service(&dir);
    let services: Arc<dyn Module> = Arc::new(UnixServices::new([dir.clone()]));
    let mut h = Harness::new(
        "d.luau",
        r#"local b = use("power"):subscribe("battery"); return Text(function() local v = b(); return tostring(v and v.percent) end)"#,
        &["service:power"],
        vec![services],
    );
    h.pump_until(|n| n.str("text") == Some("87"));
    assert_eq!(
        ops.recv_timeout(Duration::from_secs(2)).unwrap(),
        "Subscribe"
    );
    drop(h);
    assert_eq!(
        ops.recv_timeout(Duration::from_secs(2)).unwrap(),
        "Unsubscribe"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- sandbox: capabilities

#[test]
fn lua_has_no_ambient_authority() {
    // `require` exists, but only imports project files through the host
    // (see `luau_requires_resolve_inside_the_project_only`).
    let mut h = Harness::plain(
        "probe.luau",
        r#"
local probes = {
  io = io, loadstring = loadstring, getfenv = getfenv,
  dofile = dofile, load = load, execute = os.execute, remove = os.remove,
  getenv = os.getenv, popen = io and io.popen, host = __host, rt = __rt,
  debug_getinfo = debug and debug.getinfo,
}
local leaked = {}
for name, v in pairs(probes) do table.insert(leaked, name) end
table.sort(leaked)
return Text { text = "leaked:" .. table.concat(leaked, ",") }
"#,
    );
    assert_eq!(h.inst.render(), text("leaked:"));
}

#[test]
fn js_has_no_ambient_authority() {
    let mut h = Harness::plain(
        "probe.tsx",
        r#"
const g = globalThis as any;
const probes = ["require", "process", "fetch", "XMLHttpRequest", "setTimeout", "std", "os",
                "Deno", "Bun", "__host", "__rt", "WebSocket", "importScripts"];
export default <Text text={"leaked:" + probes.filter((p) => g[p] !== undefined).join(",")} />;
"#,
    );
    assert_eq!(h.inst.render(), text("leaked:"));
}

#[test]
fn console_is_frozen_and_hands_out_nothing() {
    let mut h = Harness::plain(
        "probe.tsx",
        r#"
const g = globalThis as any;
const tried = (f: () => void) => { try { f(); return "took"; } catch { return "refused"; } };
const report = [
  // Only what the page says it has.
  Object.getOwnPropertyNames(console).sort().join(","),
  tried(() => { g.console = { log() {} }; }),
  tried(() => { (console as any).log = () => {}; }),
  tried(() => { (console as any).extra = 1; }),
  tried(() => Object.defineProperty(g, "console", { value: 1 })),
  // Nothing of the host through its methods, not even by asking the engine.
  String(g.__host) + String(g.__rt),
  tried(() => (console.log as any).caller),
  Object.getOwnPropertyDescriptor(g, "console")!.enumerable,
];
export default <Text text={report.join(" ")} />;
"#,
    );
    assert_eq!(
        h.inst.render(),
        text("error,info,log,warn refused refused refused refused undefinedundefined refused false")
    );
}

#[test]
fn without_the_module_there_is_no_use() {
    // A host that registers no `service` module gives extensions no `use` at all.
    let err = load_err("x.luau", r#"local a = use("power"); return Text "x""#);
    assert!(err.contains("attempt to call a nil value"), "{err}");
    let err = load_err(
        "x.tsx",
        r#"const a = use("power"); export default <Text text="x" />;"#,
    );
    assert!(err.contains("use"), "{err}");
}

#[test]
fn js_cannot_import_anything() {
    let err = load_err(
        "imp.tsx",
        r#"import fs from "fs"; export default <Text text={String(fs)} />;"#,
    );
    assert!(err.contains("fs") || err.contains("module"), "{err}");
    let err = load_err(
        "imp2.tsx",
        r#"const m = await import("./other.js"); export default <Text text="x" />;"#,
    );
    assert!(!err.is_empty());
}

#[test]
fn undeclared_service_is_refused() {
    let services: Arc<dyn Module> = Arc::new(UnixServices::new(Vec::<PathBuf>::new()));
    for (file, src) in [
        ("x.luau", r#"local a = use("audio"); return Text "x""#),
        (
            "x.tsx",
            r#"const a = use("audio"); export default <Text text="x" />;"#,
        ),
    ] {
        let err = Harness::try_new(file, src, &["service:power"], vec![services.clone()])
            .err()
            .unwrap();
        assert!(
            err.contains("did not declare capability 'service:audio'"),
            "{err}"
        );
    }
}

#[test]
fn service_names_cannot_escape_the_directory() {
    let services: Arc<dyn Module> = Arc::new(UnixServices::new(Vec::<PathBuf>::new()));
    let err = Harness::try_new(
        "x.luau",
        r#"use("../../run/user/1000/bus"); return Text "x""#,
        &["service:*"],
        vec![services],
    )
    .err()
    .unwrap();
    assert!(err.contains("invalid service name"), "{err}");
}

#[test]
fn prelude_is_read_only() {
    // Luau sandbox: built-ins and preludes cannot be modified.
    let err = load_err("x.luau", r#"string.rep = nil; return Text "x""#);
    assert!(
        err.to_lowercase().contains("readonly")
            || err.contains("read-only")
            || err.contains("attempt to modify"),
        "{err}"
    );
    // JS globals from the prelude are non-writable, non-configurable.
    let mut h = Harness::plain(
        "x.tsx",
        r#"try { (globalThis as any).signal = () => 1; } catch {} export default <Text text={typeof signal} />;"#,
    );
    assert_eq!(h.inst.render(), text("function"));
}

// ---------------------------------------------------------------- sandbox: resources

fn cpu_bomb(file: &str, src: &str) {
    let start = Instant::now();
    let err = load_err(file, src);
    assert!(err.contains("CPU budget exceeded"), "{err}");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "interrupt was too slow: {:?}",
        start.elapsed()
    );
}

#[test]
fn infinite_loops_are_interrupted() {
    cpu_bomb("loop.luau", "while true do end");
    cpu_bomb("loop.tsx", "for (;;) {}");
    // Inside a binding, at render time.
    cpu_bomb(
        "loop2.luau",
        "return Text(function() while true do end end)",
    );
    cpu_bomb(
        "loop2.tsx",
        "export default <Text text={() => { while (true) {} }} />;",
    );
}

#[test]
fn infinite_loop_in_handler_is_interrupted_and_widget_survives() {
    let mut h = Harness::plain(
        "h.luau",
        r#"
local n = signal(0)
return Pill { label = function() return tostring(n()) end,
              on_click = function() n:set(1); while true do end end }
"#,
    );
    let tree = h.inst.render();
    let (_, click) = pill(&tree);
    let err = h.inst.ui(click.unwrap(), Value::Null).unwrap_err();
    assert!(err.0.contains("CPU budget exceeded"));
    assert_eq!(
        pill(&h.inst.render()).0,
        "1",
        "the extension keeps working after the runaway handler"
    );
}

#[test]
fn memory_bombs_are_contained() {
    let err = load_err(
        "mem.luau",
        r#"local t = {} for i = 1, 1e9 do t[i] = string.rep("x", 1024) end return Text "x""#,
    );
    assert!(
        err.contains("memory") || err.contains("CPU budget"),
        "{err}"
    );
    let err = load_err(
        "mem.tsx",
        r#"const a: string[] = []; for (;;) a.push("x".repeat(1024)); export default <Text text="x" />;"#,
    );
    assert!(
        err.contains("memory") || err.contains("CPU budget"),
        "{err}"
    );
}

#[test]
fn huge_trees_are_rejected() {
    let err = load_err(
        "big.tsx",
        r#"export default <Column>{Array.from({ length: 7000 }, (_, i) => <Text text={String(i)} />)}</Column>;"#,
    );
    assert!(err.contains("too large"), "{err}");
}

#[test]
fn unknown_components_are_rejected() {
    let err = load_err(
        "x.luau",
        r#"return { type = "WebView", url = "https://example.com" }"#,
    );
    assert!(err.contains("invalid view tree"), "{err}");
}

#[test]
fn unknown_file_types_name_the_engines() {
    let err = load_err("x.py", "print(1)");
    assert!(
        err.contains("no engine for '.py'") && err.contains("luau") && err.contains("quickjs"),
        "{err}"
    );
}

/// Project files, as the host would serve them (it also refuses symlinks out
/// of the root; see tessela-host).
struct MapSources(std::collections::HashMap<String, String>);

impl tessela::core::Sources for MapSources {
    fn read(&self, path: &str) -> Option<String> {
        self.0.get(path).cloned()
    }
}

fn project(entry: &str, files: &[(&str, &str)]) -> Result<Node, String> {
    let sources: std::collections::HashMap<String, String> = files
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let source = sources[entry].clone();
    let mut inst = Instance::new(InstanceSpec {
        name: "project",
        file: entry,
        source: &source,
        grants: Grants::new([]),
        limits: limits(),
        engines: &tessela::engines(),
        modules: vec![],
        vocabulary: Arc::new(Vocabulary::default()),
        sink: Sink::none(),
        persist: None,
        sources: Some(Arc::new(MapSources(sources))),
        trace: None,
    })
    .map_err(|e| e.0)?;
    Ok(inst.render())
}

#[test]
fn js_imports_resolve_inside_the_project_only() {
    let files = [
        (
            "src/main.tsx",
            r#"import { Tile } from "../lib/tile"; import { n } from "./n"; export default <Tile label={`x${n}`} />;"#,
        ),
        ("src/n.ts", "export const n: number = 2;"),
        (
            "lib/tile.tsx",
            r#"export function Tile(p: { label: string }) { return <Text text={p.label} />; }"#,
        ),
        (
            "escape.tsx",
            r#"import x from "../outside"; export default <Text text={String(x)} />;"#,
        ),
        (
            "bare.tsx",
            r#"import x from "fs"; export default <Text text={String(x)} />;"#,
        ),
        (
            "missing.tsx",
            r#"import x from "./nope"; export default <Text text={String(x)} />;"#,
        ),
    ];
    let node = project("src/main.tsx", &files).unwrap();
    assert_eq!(node.str("text"), Some("x2"));
    for (entry, needle) in [
        ("escape.tsx", "outside the project"),
        ("bare.tsx", "only relative imports"),
        ("missing.tsx", "cannot find"),
    ] {
        let err = project(entry, &files).unwrap_err();
        assert!(err.contains(needle), "{entry}: {err}");
    }
}

#[test]
fn jsx_survives_a_variable_named_h() {
    let files = [(
        "main.tsx",
        r#"const hours = ["22h", "23h"];
           export default <Row>{hours.map((h) => <Text key={h} text={h} />)}</Row>;"#,
    )];
    let node = project("main.tsx", &files).unwrap();
    assert_eq!(node.children.len(), 2, "{node:?}");
    assert_eq!(node.children[1].str("text"), Some("23h"));
}

#[test]
fn luau_requires_resolve_inside_the_project_only() {
    let files = [
        (
            "src/main.luau",
            r#"local tile = require("../lib/tile"); local n = require("./n"); local again = require("./n.luau")
               return tile.Tile("x" .. n.value .. tostring(n == again))"#,
        ),
        ("src/n.luau", "return { value = 2 }"),
        (
            "lib/tile/init.luau",
            r#"local label = require("./label"); return { Tile = function(s) return Text(label(s)) end }"#,
        ),
        ("lib/tile/label.lua", "return function(s) return '[' .. s .. ']' end"),
        ("pkg.luau", r#"return Text(require("@kit/hello").text)"#),
        ("@kit/hello.luau", r#"return { text = "from kit" }"#),
        ("escape.luau", r#"return Text(require("../outside"))"#),
        ("bare.luau", r#"return Text(require("fs"))"#),
        ("missing.luau", r#"return Text(require("./nope"))"#),
        ("cycle.luau", r#"return Text(require("./cycle_b"))"#),
        ("cycle_b.luau", r#"return require("./cycle")"#),
        ("tsx.luau", r#"return Text(require("./n_ts"))"#),
        ("n_ts.ts", "export const n = 1;"),
    ];
    let node = project("src/main.luau", &files).unwrap();
    assert_eq!(node.str("text"), Some("[x2true]"));
    let node = project("pkg.luau", &files).unwrap();
    assert_eq!(node.str("text"), Some("from kit"));
    for (entry, needle) in [
        ("escape.luau", "outside the project"),
        ("bare.luau", "only relative imports"),
        ("missing.luau", "cannot find"),
        ("cycle.luau", "cycle"),
        ("tsx.luau", "cannot find"),
    ] {
        let err = project(entry, &files).unwrap_err();
        assert!(err.contains(needle), "{entry}: {err}");
    }
}

#[test]
fn luau_require_without_project_files_is_refused() {
    let err = load_err("req.luau", r#"return Text(require("./x"))"#);
    assert!(err.contains("no project files"), "{err}");
}

#[test]
fn luau_builder_blocks_collect_children() {
    let files = [(
        "b.luau",
        r#"
local items = { "a", "b" }
return Column { gap = 4, function()
    Text "title"
    Row { Text "inside" }
    when(false, Text "hidden")
    when(true, function() Text "shown" end)
    each(items, function(i, n) Text(i .. n) end)
    local orphan = Text "kept by a variable"
    Row(function() Text "nested" end)
end }
"#,
    )];
    let node = project("b.luau", &files).unwrap();
    let texts: Vec<_> = node
        .children
        .iter()
        .map(|c| match c.kind.as_str() {
            "Text" => c.str("text").unwrap().to_string(),
            k => format!("{k}:{}", c.children[0].str("text").unwrap()),
        })
        .collect();
    assert_eq!(
        texts,
        [
            "title",
            "Row:inside",
            "shown",
            "a1",
            "b2",
            "kept by a variable",
            "Row:nested"
        ]
    );
}

#[test]
fn luau_when_and_each_follow_signals() {
    let mut h = Harness::plain(
        "r.luau",
        r#"
local open = signal(false)
local items = signal({ "x" })
return Column {
    Button { label = "go", on_click = function() open:set(true); items:set({ "x", "y" }) end },
    when(open, Text "open", Text "closed"),
    each(items, function(i) return Text(i) end),
    function() if open() then Text "extra" end end,
    each({}, function(i) return Text(i) end),
}
"#,
    );
    let n = h.inst.render();
    assert!(!n.is(ERROR), "{n:?}");
    let words = |n: &Node| -> Vec<String> {
        n.children[1..].iter().map(|c| c.str("text").unwrap_or_else(|| panic!("{c:?}")).to_string()).collect()
    };
    assert_eq!(words(&n), ["closed", "x"]);
    let click = fn_id(&n.children[0], "on_click").unwrap();
    h.inst.ui(click, Value::Null).unwrap();
    assert_eq!(words(&h.inst.render()), ["open", "x", "y", "extra"]);
}

#[test]
fn luau_block_recovers_after_the_cpu_budget() {
    // The first run spins past the budget: the error goes through the
    // block's pcall and still fails the render. The next render works, with
    // no collector left over from the aborted run.
    let mut h = Harness::plain(
        "spin.luau",
        r#"
local runs = 0
local stray = signal(0)
return Column {
    Button { label = "go", on_click = function() Text "stray"; stray:set(1) end },
    function()
        stray()
        runs += 1
        Text "before"
        if runs == 1 then while true do end end
        Text "after"
    end,
}
"#,
    );
    let n = h.inst.render();
    assert!(n.is(ERROR), "{n:?}");
    assert!(n.str("message").unwrap().contains("CPU budget"), "{n:?}");
    let words = |n: &Node| -> Vec<String> {
        n.children[1..].iter().map(|c| c.str("text").unwrap().to_string()).collect()
    };
    let n = h.inst.render();
    assert!(!n.is(ERROR), "{n:?}");
    assert_eq!(words(&n), ["before", "after"]);
    let go = fn_id(&n.children[0], "on_click").unwrap();
    h.inst.ui(go, Value::Null).unwrap();
    assert_eq!(words(&h.inst.render()), ["before", "after"]);
}

#[test]
fn luau_each_wants_a_list() {
    for (src, needle) in [
        (r#"return Column { each({ a = 1 }, function(v) return Text(v) end) }"#, "a table with keys"),
        (r#"return Column { each("ab", function(v) return Text(v) end) }"#, "got string"),
    ] {
        let err = load_err("each.luau", src);
        assert!(err.contains(needle), "{src}: {err}");
    }
    let mut h = Harness::plain("none.luau", r#"return Column { Text "x", each(nil, function(v) return Text(v) end) }"#);
    assert_eq!(h.inst.render().children.len(), 1);
}

// ---------------------------------------------------------------- .tes (ADR 0033)

const TES_COUNTER: &str = r#"
var n = state(0)
export default Row(gap = 4) {
    Pill(icon = "plus",
         label = { log("label"); "clicks: $n" },
         onClick = { n += 1 })
    Text("static", tone = "muted")
}
"#;

#[test]
fn tes_counter() {
    counter_behaves("counter.tes", TES_COUNTER);
}

fn texts(n: &Node) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = n.str("text") {
        out.push(t.to_string());
    }
    for c in &n.children {
        out.extend(texts(c));
    }
    out
}

#[test]
fn tes_control_flow_follows_signals() {
    let mut h = Harness::plain(
        "flow.tes",
        r#"
var n = state(0)
var items = state(listOf("a"))
export default Column {
    Button("add", onClick = {
        n += 1
        items = items.concat(listOf("x$n"))
    })
    if (n > 0) Text("clicked $n") else Text("never")
    for (i in items) Text(i)
    when {
        n > 1 -> Text("many")
        else -> Text("few")
    }
}
"#,
    );
    let tree = h.inst.render();
    assert_eq!(texts(&tree), ["never", "a", "few"]);
    let click = fn_id(&tree.children[0], "on_click").unwrap();
    h.inst.ui(click, Value::Null).unwrap();
    assert_eq!(texts(&h.inst.render()), ["clicked 1", "a", "x1", "few"]);
    h.inst.ui(click, Value::Null).unwrap();
    assert_eq!(texts(&h.inst.render()), ["clicked 2", "a", "x1", "x2", "many"]);
}

#[test]
fn tes_components_take_bound_props_and_children() {
    let mut h = Harness::plain(
        "card.tes",
        r#"
fun Card(title: String) {
    Text("[$title]")
    children
}
var n = state(1)
export default Column {
    Card("n=$n") { Text("inside") }
    Button("more", onClick = { n += 1 })
}
"#,
    );
    let tree = h.inst.render();
    assert_eq!(texts(&tree), ["[n=1]", "inside"]);
    let button = tree.children.iter().find(|c| c.is("Button")).unwrap();
    h.inst.ui(fn_id(button, "on_click").unwrap(), Value::Null).unwrap();
    assert_eq!(texts(&h.inst.render()), ["[n=2]", "inside"]);
}

#[test]
fn tes_and_tsx_import_each_other() {
    let files = [
        (
            "main.tes",
            "import { Tile } from \"./tile\"\nimport n from \"./n\"\nexport default Tile(label = \"x$n\")",
        ),
        ("n.ts", "export default 2;"),
        (
            "tile.tsx",
            r#"export function Tile(p: { label: string }) { return <Text text={p.label} />; }"#,
        ),
        (
            "app.tsx",
            r#"import { Card } from "./card"; export default <Card title="hi" />;"#,
        ),
        ("card.tes", "export fun Card(title: String) = Text(\"[$title]\")"),
    ];
    assert_eq!(project("main.tes", &files).unwrap().str("text"), Some("x2"));
    assert_eq!(project("app.tsx", &files).unwrap().str("text"), Some("[hi]"));
}

#[test]
fn tes_compile_errors_say_where() {
    for (src, want) in [
        ("val x = 1\nx = 2", "bad.tes:2:1: `x` is a val"),
        ("export default Nope()", "bad.tes:1:16: unknown component `Nope`"),
        ("export default Column(\"x\")", "bad.tes:1:23: Column takes no positional argument"),
        ("val s = \"${1 + }\"", "bad.tes:1:"),
    ] {
        let err = load_err("bad.tes", src);
        assert!(err.contains(want), "{src:?}: {err}");
    }
}

#[test]
fn tes_runaway_loops_are_interrupted() {
    cpu_bomb("loop.tes", "while (true) {}\nexport default Text(\"x\")");
    cpu_bomb("loop2.tes", "export default Text({ while (true) {} })");
}

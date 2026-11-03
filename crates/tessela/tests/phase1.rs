//! Phase 1 features: declarative actions, timers, persist, quotas, keys,
//! app components with fallbacks, patches and the worker pool.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, unbounded};
use serde_json::{Value, json};
use tessela::core::view::{ComponentSpec, Fallback, PropSpec, PropType};
use tessela::core::{
    Grants, Handler, Inbound, Instance, InstanceSpec, Limits, Module, Node, PersistStore, Sink,
    Vocabulary,
};
use tessela::host::{App, Trees};
use tessela::proto::{Op, Request, Response, encode};
use tessela::timer::Timers;
use tessela::unix::UnixServices;
use tessela::view::ERROR;

struct H {
    inst: Instance,
    inbound: Receiver<Inbound>,
}

fn build(
    file: &str,
    src: &str,
    caps: &[&str],
    modules: Vec<Arc<dyn Module>>,
    limits: Limits,
    persist: Option<PersistStore>,
) -> Result<H, String> {
    let (tx, inbound) = unbounded();
    let inst = Instance::new(InstanceSpec {
        name: "t",
        file,
        source: src,
        grants: Grants::new(caps.iter().map(|s| s.to_string())),
        limits,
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
    Ok(H { inst, inbound })
}

fn h(file: &str, src: &str, caps: &[&str], modules: Vec<Arc<dyn Module>>) -> H {
    build(file, src, caps, modules, Limits::default(), None)
        .unwrap_or_else(|e| panic!("load failed: {e}"))
}

impl H {
    /// Deliver module inputs for `d`, rendering after each.
    fn pump(&mut self, d: Duration) -> Node {
        let until = Instant::now() + d;
        while let Ok(i) = self.inbound.recv_deadline(until) {
            if let Err(e) = self.inst.deliver(i) {
                panic!("delivery failed: {e}");
            }
        }
        self.inst.render()
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tessela-p1-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A `power` service that records every call (method + args).
fn recording_service(dir: &Path) -> Receiver<(String, Value)> {
    let listener = UnixListener::bind(dir.join("power.sock")).unwrap();
    let (tx, rx) = unbounded();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let tx = tx.clone();
            thread::spawn(move || {
                let mut w = stream.try_clone().unwrap();
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { return };
                    let req: Request = serde_json::from_str(&line).unwrap();
                    let reply = match req.op {
                        Op::Subscribe { .. } => Response::event(req.id, json!(1)),
                        Op::Call { method, args } => {
                            let _ = tx.send((method, args.clone()));
                            Response::result(req.id, Value::Null)
                        }
                        _ => Response::result(req.id, Value::Null),
                    };
                    let _ = w.write_all(encode(&reply).as_bytes());
                }
            });
        }
    });
    rx
}

// ---------------------------------------------------------------- declarative actions

const ACTION_LUAU: &str = r#"
local power = use("power")
return Pill {
  label = "p",
  on_click = power:action("set_profile", { profile = "performance" }),
  on_scroll = power:action("step"),
}
"#;

const ACTION_TSX: &str = r#"
const power = use("power");
export default <Pill label="p"
  onClick={power.action("set_profile", { profile: "performance" })}
  onScroll={power.action("step")} />;
"#;

fn actions_reach_the_module_without_guest_code(tag: &str, file: &str, src: &str) {
    let dir = temp_dir(tag);
    let calls = recording_service(&dir);
    let svc: Arc<dyn Module> = Arc::new(UnixServices::new([dir.clone()]));
    let mut h = h(file, src, &["service:power"], vec![svc]);
    let node = h.inst.render();
    let click = node.handler("on_click").unwrap();
    assert!(matches!(click, Handler::Action { .. }), "{click:?}");
    let (bindings, _) = h.inst.live_counts();

    h.inst.trigger(&click, Value::Null).unwrap();
    let (method, args) = calls.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(
        (method.as_str(), args),
        ("set_profile", json!({ "profile": "performance" }))
    );

    // Event data rides along as `event`.
    h.inst
        .trigger(&node.handler("on_scroll").unwrap(), json!({ "delta": -1 }))
        .unwrap();
    let (method, args) = calls.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(
        (method.as_str(), args),
        ("step", json!({ "event": { "delta": -1 } }))
    );

    assert_eq!(
        h.inst.live_counts().0,
        bindings,
        "no guest function was registered or run"
    );
    assert!(!h.inst.needs_render());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn luau_actions() {
    actions_reach_the_module_without_guest_code("act-lua", "a.luau", ACTION_LUAU);
}

#[test]
fn tsx_actions() {
    actions_reach_the_module_without_guest_code("act-tsx", "a.tsx", ACTION_TSX);
}

#[test]
fn forged_actions_still_need_the_capability() {
    let svc: Arc<dyn Module> = Arc::new(UnixServices::new(Vec::<PathBuf>::new()));
    let mut h = h(
        "f.luau",
        r#"return Button { label = "x", on_click = { ["$action"] = { module = "service", func = "call",
             args = { service = "audio", method = "mute" } } } }"#,
        &["service:power"],
        vec![svc],
    );
    let click = h.inst.render().handler("on_click").unwrap();
    let err = h.inst.trigger(&click, Value::Null).unwrap_err();
    assert!(
        err.0.contains("did not declare capability 'service:audio'"),
        "{err}"
    );
}

// ---------------------------------------------------------------- timers

fn timers() -> Vec<Arc<dyn Module>> {
    vec![Arc::new(Timers::new())]
}

#[test]
fn after_fires_once_and_frees_its_quota() {
    for (file, src) in [
        (
            "t.luau",
            r#"local n = signal(0); after(30, function() n:update(function(v) return v + 1 end) end)
           return Text(function() return tostring(n()) end)"#,
        ),
        (
            "t.tsx",
            r#"const n = signal(0); after(30, () => n.update((v: number) => v + 1));
           export default <Text text={() => String(n())} />;"#,
        ),
    ] {
        let mut h = h(file, src, &["timer"], timers());
        assert_eq!(h.inst.live_resources(), 1);
        let n = h.pump(Duration::from_millis(250));
        assert_eq!(n.str("text"), Some("1"), "{file}");
        assert_eq!(
            h.inst.live_resources(),
            0,
            "{file}: a fired one-shot no longer counts"
        );
    }
}

#[test]
fn every_repeats_and_cancel_stops_it() {
    let mut h = h(
        "e.luau",
        r#"
local n = signal(0)
local stop
stop = every(20, function()
  n:update(function(v) return v + 1 end)
  if n:peek() >= 3 then stop() end
end)
return Text(function() return tostring(n()) end)
"#,
        &["timer"],
        timers(),
    );
    let n = h.pump(Duration::from_millis(300));
    assert_eq!(n.str("text"), Some("3"));
    assert_eq!(h.inst.live_resources(), 0);
}

#[test]
fn timers_belong_to_their_binding() {
    // Each time `mode` changes the binding re-runs: the previous `every` must stop.
    let mut h = h(
        "b.luau",
        r#"
local mode = signal("a")
local ticks = signal(0)
return Pill {
  label = function()
    local m = mode()
    every(20, function() ticks:update(function(v) return v + 1 end) end)
    return m
  end,
  on_click = function() mode:set(mode:peek() == "a" and "b" or "a") end,
}
"#,
        &["timer"],
        timers(),
    );
    let node = h.inst.render();
    let click = node.handler("on_click").unwrap();
    for _ in 0..5 {
        h.inst.trigger(&click, Value::Null).unwrap();
        h.inst.render();
    }
    assert_eq!(
        h.inst.live_resources(),
        1,
        "only the latest binding run owns a timer"
    );
    drop(h);
}

#[test]
fn a_call_answers_even_if_the_view_that_made_it_is_gone() {
    // The click re-runs the binding that made the button, which disposes the
    // handler: the answer still has to arrive.
    let dir = temp_dir("reply");
    let _calls = recording_service(&dir);
    let mut h = h(
        "b.tsx",
        r#"
const mode = signal(0);
const answer = signal("waiting");
const power = use("power");
export default (
  <Box>
    <Label text={() => answer()} />
    {() => {
      const m = mode();
      return <Pill label={`${m}`} onClick={() => {
        mode.set(m + 1);
        power.call("x", null, (r) => answer.set(r.ok ? "answered" : "failed"));
      }} />;
    }}
  </Box>
);
"#,
        &["service:power"],
        vec![Arc::new(UnixServices::new([dir.clone()]))],
    );
    let node = h.inst.render();
    let click = node.children[1].handler("on_click").unwrap();
    h.inst.trigger(&click, Value::Null).unwrap();
    h.inst.render();
    let node = h.pump(Duration::from_millis(500));
    assert_eq!(node.children[0].props["text"], json!("answered"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn timers_need_the_capability() {
    let err = build(
        "t.luau",
        "after(10, function() end); return Text 'x'",
        &[],
        timers(),
        Limits::default(),
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("did not declare capability 'timer'"), "{err}");
}

// ---------------------------------------------------------------- persist

#[test]
fn persisted_signals_survive_a_reload() {
    let store = PersistStore::default();
    for (file, src) in [
        (
            "p.luau",
            r#"local on = persist("on", false)
           return Pill { label = function() return tostring(on()) end, on_click = function() on:set(true) end }"#,
        ),
        (
            "p.tsx",
            r#"const on = persist("on2", false);
           export default <Pill label={() => String(on())} onClick={() => on.set(true)} />;"#,
        ),
    ] {
        let mut a = build(
            file,
            src,
            &[],
            vec![],
            Limits::default(),
            Some(store.clone()),
        )
        .unwrap();
        let click = a.inst.render().handler("on_click").unwrap();
        a.inst.trigger(&click, Value::Null).unwrap();
        assert_eq!(a.inst.render().str("label"), Some("true"));
        drop(a);
        let mut b = build(
            file,
            src,
            &[],
            vec![],
            Limits::default(),
            Some(store.clone()),
        )
        .unwrap();
        assert_eq!(b.inst.render().str("label"), Some("true"), "{file}");
    }
}

// ---------------------------------------------------------------- quotas

#[test]
fn call_rate_is_limited() {
    let limits = Limits {
        calls_per_sec: 20,
        ..Limits::default()
    };
    let err = build(
        "q.luau",
        "for i = 1, 100 do after(1000, function() end) end return Text 'x'",
        &["timer"],
        timers(),
        limits,
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("exceeded 20 module calls per second"), "{err}");
}

#[test]
fn live_resources_are_limited() {
    let limits = Limits {
        max_resources: 10,
        ..Limits::default()
    };
    let err = build(
        "q.tsx",
        "for (let i = 0; i < 11; i++) after(60000, () => {}); export default <Text text='x' />;",
        &["timer"],
        timers(),
        limits,
        None,
    )
    .err()
    .unwrap();
    assert!(err.contains("too many resources (limit 10)"), "{err}");
}

// ---------------------------------------------------------------- keys

#[test]
fn guests_can_key_nodes() {
    let mut a = h(
        "k.luau",
        r#"return Row { Text { key = "a", text = "x" }, Text { key = 2, text = "y" } }"#,
        &[],
        vec![],
    );
    let n = a.inst.render();
    assert_eq!(n.children[0].key.as_deref(), Some("a"));
    assert_eq!(n.children[1].key.as_deref(), Some("2"));
    let mut b = h(
        "k.tsx",
        r#"export default <Row>{["a", "b"].map((k) => <Text key={k} text={k} />)}</Row>;"#,
        &[],
        vec![],
    );
    assert_eq!(b.inst.render().children[1].key.as_deref(), Some("b"));
}

// ---------------------------------------------------------------- app: pool, patches, components

fn write_ext(root: &Path, name: &str, file: &str, src: &str, caps: &str) {
    let d = root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("widget.toml"),
        format!("name = \"{name}\"\nentry = \"{file}\"\ncapabilities = [{caps}]\n"),
    )
    .unwrap();
    std::fs::write(d.join(file), src).unwrap();
}

fn meter() -> ComponentSpec {
    const PROPS: &[PropSpec] = &[
        PropSpec {
            name: "label",
            ty: PropType::String,
            required: true,
        },
        PropSpec {
            name: "value",
            ty: PropType::Number,
            required: true,
        },
    ];
    let fallback: Fallback = Arc::new(|n: &Node| {
        Node::new("Row")
            .prop("gap", 4)
            .child(Node::new("Text").prop("text", n.str("label").unwrap_or("")))
            .child(Node::new("Progress").prop("value", n.f32("value").unwrap_or(0.0)))
    });
    ComponentSpec {
        name: "Meter",
        shorthand: None,
        props: PROPS,
        children: false,
        fallback: Some(fallback),
    }
}

fn wait_for(
    surface: &tessela::host::Surface,
    trees: &mut Trees,
    mut done: impl FnMut(&Trees) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(trees) {
        match surface.frames.recv_deadline(deadline) {
            Ok(f) => trees.apply(&f),
            Err(_) => panic!("timed out: {:?}", trees.nodes()),
        }
    }
}

#[test]
fn many_extensions_share_a_small_pool() {
    let root = temp_dir("pool");
    for i in 0..12 {
        let (file, src) = if i % 2 == 0 {
            (
                "w.luau",
                format!("return Meter {{ label = \"m{i}\", value = 0.5 }}"),
            )
        } else {
            (
                "w.tsx",
                format!("export default <Meter label=\"m{i}\" value={{0.5}} />;"),
            )
        };
        write_ext(&root, &format!("e{i}"), file, &src, "");
    }
    let app = (0..12)
        .fold(
            App::builder()
                .engines(tessela::engines())
                .workers(2)
                .component(meter())
                .unwrap(),
            |b, i| b.extension(root.join(format!("e{i}"))),
        )
        .build()
        .unwrap();
    let surface = app.start();
    let mut trees = Trees::new(12);
    wait_for(&surface, &mut trees, |t| {
        t.nodes().iter().all(Option::is_some)
    });
    for (i, n) in trees.nodes().iter().enumerate() {
        let n = n.as_ref().unwrap();
        // The renderer only knows core components: Meter arrives lowered.
        assert!(n.is("Row"), "slot {i}: {n:?}");
        assert_eq!(n.children[0].str("text"), Some(format!("m{i}").as_str()));
    }
    assert_eq!(surface.workers, 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hot_reload_keeps_ids_and_persisted_state() {
    let root = temp_dir("reload");
    let src = r#"local on = persist("on", false)
return Row { Text "title", Pill { label = function() return on() and "on" or "off" end,
  on_click = function() on:set(true) end } }"#;
    write_ext(&root, "w", "w.luau", src, "");
    let surface = App::builder()
        .engines(tessela::engines())
        .extension(root.join("w"))
        .build()
        .unwrap()
        .start();
    let mut trees = Trees::new(1);
    wait_for(&surface, &mut trees, |t| t.nodes()[0].is_some());
    let title_id = trees
        .tree(0)
        .unwrap()
        .get(trees.tree(0).unwrap().root().unwrap())
        .unwrap()
        .children[0];

    let pill = trees.nodes()[0].as_ref().unwrap().children[1].clone();
    surface.send(
        0,
        tessela::host::UiEvent::new(pill.handler("on_click").unwrap(), Value::Null),
    );
    wait_for(&surface, &mut trees, |t| {
        t.nodes()[0].as_ref().unwrap().children[1].str("label") == Some("on")
    });

    // Edit the file: the extension reloads, keeps `on`, and the untouched
    // title keeps its node id (only changed nodes are patched).
    thread::sleep(Duration::from_millis(1100)); // coarse mtime on some filesystems
    std::fs::write(
        root.join("w/w.luau"),
        src.replace(r#""on" or "off""#, r#""ON" or "off""#),
    )
    .unwrap();
    wait_for(&surface, &mut trees, |t| {
        t.nodes()[0].as_ref().unwrap().children[1].str("label") == Some("ON")
    });
    let tree = trees.tree(0).unwrap();
    assert_eq!(
        tree.get(tree.root().unwrap()).unwrap().children[0],
        title_id
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn broken_extensions_render_an_error_node() {
    let root = temp_dir("broken");
    write_ext(&root, "bad", "b.luau", "return Text { text = 1 }", "");
    let surface = App::builder()
        .engines(tessela::engines())
        .extension(root.join("bad"))
        .build()
        .unwrap()
        .start();
    let mut trees = Trees::new(1);
    wait_for(&surface, &mut trees, |t| t.nodes()[0].is_some());
    let n = trees.nodes()[0].as_ref().unwrap();
    assert!(n.is(ERROR));
    assert!(
        n.str("message")
            .unwrap()
            .contains("Text.text must be a string"),
        "{n:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// The handler a node's `on_click` points at.
fn click_fn(n: &Node) -> u64 {
    match n.handler("on_click") {
        Some(Handler::Fn(id)) => id,
        other => panic!("no click handler: {other:?}"),
    }
}

#[test]
fn memos_spare_readers_when_the_result_is_unchanged() {
    for (file, src) in [
        (
            "m.tsx",
            r#"const wins = signal([{ cls: "term", title: "a" }]);
               const classes = memo(() => wins().map((w) => w.cls).join(","));
               export default <Row>
                 <Button label="retitle" onClick={() => wins.update((ws) => ws.map((w) => ({ ...w, title: w.title + "!" })))} />
                 <Button label="open" onClick={() => wins.update((ws) => [...ws, { cls: "web", title: "x" }])} />
                 <Text text={() => { log("read"); return classes(); }} />
               </Row>;"#,
        ),
        (
            "m.luau",
            r#"local wins = signal({ { cls = "term", title = "a" } })
               local classes = memo(function()
                 local out = {}
                 for _, w in wins() do table.insert(out, w.cls) end
                 return table.concat(out, ",")
               end)
               return Row {
                 Button { label = "retitle", on_click = function()
                   wins:update(function(ws)
                     local out = {}
                     for _, w in ws do table.insert(out, { cls = w.cls, title = w.title .. "!" }) end
                     return out
                   end)
                 end },
                 Button { label = "open", on_click = function()
                   wins:update(function(ws)
                     local out = table.clone(ws)
                     table.insert(out, { cls = "web", title = "x" })
                     return out
                   end)
                 end },
                 Text { text = function() log("read"); return classes() end },
               }"#,
        ),
    ] {
        let mut h = h(file, src, &[], vec![]);
        let node = h.inst.render();
        assert_eq!(node.children[2].str("text"), Some("term"), "{file}");
        assert_eq!(
            h.inst.take_logs().len(),
            1,
            "{file}: first render reads once"
        );
        let (retitle, open) = (click_fn(&node.children[0]), click_fn(&node.children[1]));

        h.inst.ui(retitle, Value::Null).unwrap();
        let node = h.inst.render();
        assert_eq!(node.children[2].str("text"), Some("term"));
        assert!(
            h.inst.take_logs().is_empty(),
            "{file}: a title change must not re-run the reader"
        );

        h.inst.ui(open, Value::Null).unwrap();
        let node = h.inst.render();
        assert_eq!(node.children[2].str("text"), Some("term,web"), "{file}");
        assert_eq!(
            h.inst.take_logs().len(),
            1,
            "{file}: a new class re-runs it once"
        );
    }
}

#[test]
fn hidden_surfaces_and_closed_popups_skip_their_content() {
    let src = r#"
        const shown = signal(false);
        export default <Surface anchor="top" height={10} visible={shown}>
          <Text text={() => { log("content"); return "x"; }} />
          <Popup open={false} width={10}><Text text={() => { log("menu"); return "m"; }} /></Popup>
        </Surface>;"#;
    let mut h = h("s.tsx", src, &[], vec![]);
    let node = h.inst.render();
    assert!(
        node.children.is_empty(),
        "hidden surface has no content: {node:?}"
    );
    assert!(h.inst.take_logs().is_empty());

    let mut h = self::h(
        "v.tsx",
        &src.replace("signal(false)", "signal(true)"),
        &[],
        vec![],
    );
    let node = h.inst.render();
    assert_eq!(node.children.len(), 2);
    assert_eq!(
        h.inst.take_logs(),
        vec!["content".to_string()],
        "closed popup content never ran"
    );
    assert!(node.children[1].children.is_empty());
}

#[test]
fn console_reaches_the_log_at_its_level_and_where_it_was_called() {
    use tessela::core::LogLevel::{Error, Log, Warn};

    let src = r#"
console.log("hi", 1, { a: [true] });
console.info("info");
console.warn("careful");
console.error("bad");
export default <Text text="a" />;
"#;
    let mut h = h("w.tsx", src, &[], vec![]);
    assert_eq!(h.inst.render().str("text"), Some("a"));
    let lines = h.inst.take_log_lines();
    let seen: Vec<_> = lines.iter().map(|l| (l.text.as_str(), l.level)).collect();
    assert_eq!(
        seen,
        [
            ("hi 1 {\"a\":[true]}", Log),
            ("info", Log),
            ("careful", Warn),
            ("bad", Error),
        ]
    );
    assert_eq!(lines[3].at.as_deref(), Some("w.tsx:5"));
}

#[test]
fn nothing_given_to_console_breaks_the_guest() {
    let src = r#"
const cycle: any = {};
cycle.self = cycle;
const hostile = { toJSON() { throw 1; }, toString() { throw 2; } };
console.log(cycle);
console.log(Object.create(null));
console.log(hostile);
console.log(undefined, null, 1n, Symbol("s"), () => 1);
console.error(new Error("boom"));
console.log();
export default <Text text="survived" />;
"#;
    let mut h = h("w.tsx", src, &[], vec![]);
    assert_eq!(h.inst.render().str("text"), Some("survived"));
    let lines = h.inst.take_logs();
    assert_eq!(lines.len(), 6, "{lines:?}");
    assert_eq!(lines[3].split(' ').take(2).collect::<Vec<_>>(), ["undefined", "null"]);
    assert!(lines[4].starts_with("Error: boom"), "{}", lines[4]);
}

#[test]
fn logs_know_where_they_were_called() {
    for (file, src, line) in [
        (
            "w.luau",
            "local x = 1\n\nlog('hi', x)\nreturn Text { text = 'a' }",
            3,
        ),
        // TSX is transpiled: the line is mapped back to the source.
        (
            "w.tsx",
            "type T = { a: number };\nconst t: T = { a: 1 };\n\nlog(\"hi\", t.a);\nexport default <Text text=\"a\" />;",
            4,
        ),
    ] {
        let mut h = h(file, src, &[], vec![]);
        h.inst.render();
        let lines = h.inst.take_log_lines();
        assert_eq!(lines.len(), 1, "{file}");
        assert_eq!(lines[0].text, "hi 1", "{file}");
        assert_eq!(
            lines[0].at.as_deref(),
            Some(format!("{file}:{line}").as_str()),
            "{file}"
        );
    }
}

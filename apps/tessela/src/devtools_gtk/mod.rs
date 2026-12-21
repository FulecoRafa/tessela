//! `tessela devtools ui` on GTK 4 (docs/spikes/devtools-on-gtk.md): the same
//! window as the GPUI one (`devtools_ui`), written with gtk4-rs.
//!
//! The project's socket is read by `devtools_link` on threads of its own;
//! messages reach the GTK main loop over a channel. The state lives in
//! [`State`]; a message or a click changes it and marks parts of the window
//! dirty, and [`Dt::redraw`] then rebuilds only those parts, reading the
//! state. Redrawing never writes the state, so a signal fired while
//! rebuilding cannot find it borrowed for writing.
//!
//! Panels: Elements, Console, Network, Performance, Application, as in the
//! GPUI window.

mod application;
mod console;
mod elements;
mod network;
mod perf;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};

use crossbeam_channel::Sender;
use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::devtools_link::{self as link, Cmd, Msg};
use crate::devtools_model::{self as model, KEEP};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Elements,
    Console,
    Network,
    Performance,
    Application,
}

const TABS: [(Tab, &str); 5] = [
    (Tab::Elements, "Elements"),
    (Tab::Console, "Console"),
    (Tab::Network, "Network"),
    (Tab::Performance, "Performance"),
    (Tab::Application, "Application"),
];

/// Parts of the window to rebuild.
mod dirty {
    pub const TOP: u8 = 1;
    pub const TREE: u8 = 2;
    pub const NODE: u8 = 4;
    pub const CONSOLE: u8 = 8;
    pub const PERF: u8 = 16;
    pub const NET: u8 = 32;
    pub const APP: u8 = 64;
    pub const ALL: u8 = 127;
}

struct Rec {
    seq: u64,
    /// The channel it came on; the network list mixes three.
    channel: &'static str,
    v: Value,
}

struct State {
    link: Sender<Cmd>,
    tab: Tab,
    /// Project name while connected; why not, otherwise.
    connected: Option<String>,
    offline: String,
    /// Last action result: (text, is error).
    status: Option<(String, bool)>,
    overview: Value,
    trees: BTreeMap<String, Value>,
    seq: u64,
    console: VecDeque<Rec>,
    frames: VecDeque<Rec>,
    network: VecDeque<Rec>,
    /// Shared values and desktop topics, from the `state` request.
    state: Value,
    el: elements::Elements,
    con: console::Console,
    net: network::Network,
    perf: perf::Perf,
    app: application::Application,
    /// What the shell currently outlines, to send only changes.
    outlined: Option<(String, u64)>,
    /// Took over the project's highlight since connecting.
    adopted: bool,
    dirty: u8,
}

/// The window: its state and its widgets.
pub(super) struct Dt {
    st: RefCell<State>,
    w: Widgets,
    /// A redraw is queued.
    queued: Cell<bool>,
}

struct Widgets {
    window: gtk::Window,
    tabs: Vec<(Tab, gtk::Button)>,
    stack: gtk::Stack,
    status: gtk::Label,
    dot: gtk::Label,
    who: gtk::Label,
    el: elements::View,
    con: console::View,
    net: network::View,
    perf: perf::View,
    app: application::View,
}

impl State {
    fn send(&self, cmd: Cmd) {
        let _ = self.link.send(cmd);
    }

    /// A request whose outcome goes to the status line.
    fn act(&self, what: &str, req: Value) {
        self.send(Cmd::Ask(what.to_string(), req));
    }

    fn push(&mut self, channel: &'static str, v: Value) {
        self.seq += 1;
        let rec = Rec {
            seq: self.seq,
            channel,
            v,
        };
        let list = match channel {
            "console" => {
                self.dirty |= dirty::CONSOLE;
                &mut self.console
            }
            "frames" => {
                self.dirty |= dirty::PERF;
                &mut self.frames
            }
            _ => {
                self.dirty |= dirty::NET;
                &mut self.network
            }
        };
        list.push_back(rec);
        while list.len() > KEEP {
            list.pop_front();
        }
    }

    fn receive(&mut self, m: Msg) {
        match m {
            Msg::Connected(name) => {
                self.connected = Some(name);
                self.console.clear();
                self.frames.clear();
                self.network.clear();
                self.trees.clear();
                self.adopted = false;
                self.outlined = None;
                self.el.picking = false;
                self.dirty = dirty::ALL;
            }
            Msg::Disconnected(why) => {
                self.connected = None;
                self.offline = why;
                self.el.picking = false;
                self.dirty |= dirty::TOP | dirty::TREE;
            }
            Msg::Overview(v) => {
                // First news from a project: adopt what it already outlines.
                if !self.adopted {
                    self.adopted = true;
                    if let (Some(s), Some(id)) = (
                        v["highlight"]["surface"].as_str(),
                        v["highlight"]["id"].as_u64(),
                    ) {
                        self.outlined = Some((s.to_string(), id));
                        self.overview = v.clone();
                        self.select(Some((s.to_string(), id)));
                    }
                }
                if self.surfaces_of(&v) != self.surfaces() {
                    self.dirty |= dirty::TREE;
                }
                self.overview = v;
                self.dirty |= dirty::TOP | dirty::PERF | dirty::APP;
            }
            Msg::State(v) => {
                if v != self.state {
                    self.state = v;
                    self.dirty |= dirty::APP;
                }
            }
            Msg::Tree(surface, v) => {
                self.el.saw_tree(&surface, &v);
                self.trees.insert(surface, v);
                if self.tab == Tab::Elements && !self.el.picking {
                    self.sync_outline();
                }
                self.dirty |= dirty::TREE | dirty::NODE;
            }
            Msg::Node(v) => {
                // Bounds only come while a node is outlined: remember them.
                if let (Some(s), Some(id)) = (v["surface"].as_str(), v["id"].as_u64())
                    && v["bounds"].is_array()
                {
                    self.el
                        .bounds
                        .insert((s.to_string(), id), v["bounds"].clone());
                    self.dirty |= dirty::NODE;
                }
            }
            Msg::History(channel, records) => {
                let Some(c) = model::channel_name(&channel) else {
                    return;
                };
                for r in records {
                    if c != "picks" {
                        self.push(c, r);
                    }
                }
                // Channels arrive one after the other; the network list mixes three.
                self.network.make_contiguous().sort_by(|a, b| {
                    let t = |r: &Rec| r.v["t"].as_f64().unwrap_or(0.0);
                    t(a).total_cmp(&t(b))
                });
            }
            Msg::Record(channel, r) => match model::channel_name(&channel) {
                Some("picks") => self.picked(&r),
                Some("frames") => {
                    if r["patches"].as_u64().unwrap_or(0) > 0
                        && let Some(s) = r["surface"].as_str()
                    {
                        self.send(Cmd::Tree(s.to_string()));
                    }
                    if !self.perf.paused {
                        self.push("frames", r);
                    }
                }
                Some(c) => self.push(c, r),
                None => {}
            },
            // Outlines and pick mode show in the shell itself.
            Msg::Done(what, Ok(_)) if what == "highlight" || what == "pick" => {}
            Msg::Done(what, r) => {
                self.status = Some(match r {
                    Ok(v) => (
                        format!("{what}: {}", model::ellipsize(&v.to_string(), 120)),
                        false,
                    ),
                    Err(e) => (format!("{what}: {e}"), true),
                });
                if what == "pick" && self.status.as_ref().is_some_and(|s| s.1) {
                    self.el.picking = false;
                    self.dirty |= dirty::TREE;
                }
                self.dirty |= dirty::TOP;
            }
            Msg::Shot(surface, r) => {
                self.status = Some(match &r {
                    Ok(path) => (format!("captured {surface}: {path}"), false),
                    Err(e) => (format!("capture {surface}: {e}"), true),
                });
                if let Ok(path) = r {
                    self.app.shot = Some((surface, path));
                    self.dirty |= dirty::APP;
                }
                self.dirty |= dirty::TOP;
            }
        }
    }

    fn surfaces_of(&self, overview: &Value) -> Vec<String> {
        overview["surfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str().map(String::from))
            .collect()
    }

    /// Names of open surfaces, in project order.
    fn surfaces(&self) -> Vec<String> {
        self.surfaces_of(&self.overview)
    }

    /// Outline `target` in the shell, if it changed.
    fn outline(&mut self, target: Option<(String, u64)>) {
        if self.outlined == target {
            return;
        }
        let req = match &target {
            Some((s, id)) => json!({ "op": "highlight", "surface": s, "id": id }),
            None => json!({ "op": "highlight" }),
        };
        self.outlined = target;
        self.act("highlight", req);
    }

    fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        if tab != Tab::Elements {
            self.el.hovered = None;
            self.outline(None);
        }
        self.dirty |= dirty::TOP;
    }
}

/// Changes the state from a signal handler, then redraws. A signal that
/// fires while the window is being redrawn (a crossing event as rows go,
/// say) finds the state borrowed: its change waits for the next idle.
fn with(me: &Weak<Dt>, f: impl FnOnce(&mut State) + 'static) {
    let Some(dt) = me.upgrade() else { return };
    if dt.st.try_borrow_mut().is_ok() {
        dt.update(f);
    } else {
        let me = me.clone();
        glib::idle_add_local_once(move || with(&me, f));
    }
}

impl Dt {
    /// Changes the state, then redraws what it marked dirty.
    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.st.borrow_mut());
        self.redraw();
    }

    /// Redraws on the next idle, once for any number of calls.
    fn queue(self: &Rc<Self>) {
        if self.queued.replace(true) {
            return;
        }
        let me = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(me) = me.upgrade() {
                me.queued.set(false);
                me.redraw();
            }
        });
    }

    /// Rebuilds the dirty parts of the visible tab and the top bar.
    fn redraw(&self) {
        let visible = match self.st.borrow().tab {
            Tab::Elements => dirty::TREE | dirty::NODE,
            Tab::Console => dirty::CONSOLE,
            Tab::Network => dirty::NET,
            Tab::Performance => dirty::PERF,
            Tab::Application => dirty::APP,
        } | dirty::TOP;
        let now = {
            let mut st = self.st.borrow_mut();
            // Hidden tabs keep their marks until shown.
            let now = st.dirty & visible;
            st.dirty &= !visible;
            if now & dirty::TREE != 0 {
                st.el_rebuild_rows();
            }
            if now & dirty::CONSOLE != 0 {
                st.con_filter();
            }
            if now & dirty::NET != 0 {
                st.net_filter();
            }
            now
        };
        let st = self.st.borrow();
        if now & dirty::TOP != 0 {
            self.top_bar(&st);
        }
        if now & dirty::TREE != 0 {
            self.w.el.draw_tree(&st);
        }
        if now & dirty::NODE != 0 {
            self.w.el.draw_node(&st);
        }
        if now & dirty::CONSOLE != 0 {
            self.w.con.draw(&st);
        }
        if now & dirty::NET != 0 {
            self.w.net.draw(&st);
        }
        if now & dirty::PERF != 0 {
            self.w.perf.draw(&st);
        }
        if now & dirty::APP != 0 {
            self.w.app.draw(&st);
        }
    }

    fn top_bar(&self, st: &State) {
        for (tab, b) in &self.w.tabs {
            if *tab == st.tab {
                b.add_css_class("on");
            } else {
                b.remove_css_class("on");
            }
        }
        let name = match st.tab {
            Tab::Elements => "elements",
            Tab::Console => "console",
            Tab::Network => "network",
            Tab::Performance => "performance",
            Tab::Application => "application",
        };
        self.w.stack.set_visible_child_name(name);
        match &st.status {
            Some((s, err)) => {
                self.w.status.set_text(s);
                self.w.status.set_visible(true);
                if *err {
                    self.w.status.add_css_class("error");
                } else {
                    self.w.status.remove_css_class("error");
                }
            }
            None => self.w.status.set_visible(false),
        }
        match &st.connected {
            Some(p) => {
                self.w.dot.set_css_classes(&["dot", "ok"]);
                self.w.who.set_text(&format!(
                    "{p} · up {:.0}s",
                    st.overview["uptime"].as_f64().unwrap_or(0.0)
                ));
            }
            None => {
                self.w.dot.set_css_classes(&["dot", "error"]);
                self.w.who.set_text(&st.offline);
            }
        }
    }
}

fn build(me: &Weak<Dt>, project: Option<&str>) -> Widgets {
    let window = gtk::Window::new();
    window.set_title(Some(&match project {
        Some(p) => format!("tessela devtools — {p}"),
        None => "tessela devtools".into(),
    }));
    window.set_default_size(1280, 800);
    window.add_css_class("devtools");

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    top.add_css_class("top");
    let brand = gtk::Label::new(Some("tessela"));
    brand.add_css_class("brand");
    top.append(&brand);
    let mut tabs = vec![];
    for (tab, label) in TABS {
        let b = gtk::Button::with_label(label);
        b.add_css_class("tab");
        let me = me.clone();
        b.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.update(|st| {
                    st.set_tab(tab);
                    st.dirty |= match tab {
                        Tab::Elements => dirty::TREE | dirty::NODE,
                        _ => 0,
                    };
                });
            }
        });
        top.append(&b);
        tabs.push((tab, b));
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    top.append(&spacer);
    let status = gtk::Label::new(None);
    status.add_css_class("status");
    status.add_css_class("mono");
    status.set_max_width_chars(80);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    status.set_visible(false);
    status.set_tooltip_text(Some("Click to dismiss"));
    let dismiss = gtk::GestureClick::new();
    let m = me.clone();
    dismiss.connect_pressed(move |_, _, _, _| {
        if let Some(me) = m.upgrade() {
            me.update(|st| {
                st.status = None;
                st.dirty |= dirty::TOP;
            });
        }
    });
    status.add_controller(dismiss);
    top.append(&status);
    let dot = gtk::Label::new(Some("●"));
    dot.add_css_class("dot");
    top.append(&dot);
    let who = gtk::Label::new(None);
    who.add_css_class("who");
    top.append(&who);

    let el = elements::View::new(me);
    let con = console::View::new(me);
    let net = network::View::new(me);
    let perf = perf::View::new(me);
    let app = application::View::new(me);
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    stack.add_named(&el.root, Some("elements"));
    stack.add_named(&con.root, Some("console"));
    stack.add_named(&net.root, Some("network"));
    stack.add_named(&perf.root, Some("performance"));
    stack.add_named(&app.root, Some("application"));

    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&top);
    body.append(&stack);
    window.set_child(Some(&body));
    Widgets {
        window,
        tabs,
        stack,
        status,
        dot,
        who,
        el,
        con,
        net,
        perf,
        app,
    }
}

/// `devtools_ui`'s theme, for GTK.
const CSS: &str = "
window.devtools { background: #202124; color: #e8eaed; font-size: 9pt; }
.devtools .top { background: #292a2d; border-bottom: 1px solid #3c4043; min-height: 34px; }
.devtools .brand { color: #8ab4f8; font-weight: 600; padding: 0 12px; }
.devtools button.tab { background: none; border: none; box-shadow: none; border-radius: 0;
  color: #9aa0a6; padding: 0 12px; border-bottom: 2px solid transparent; }
.devtools button.tab:hover { background: #2f3236; }
.devtools button.tab.on { color: #e8eaed; border-bottom-color: #8ab4f8; }
.devtools .status { color: #9aa0a6; padding: 0 8px; }
.devtools .status.error { color: #f28b82; }
.devtools .dot { font-size: 8pt; padding-left: 12px; }
.devtools .dot.ok { color: #81c995; }
.devtools .dot.error { color: #f28b82; }
.devtools .who { color: #9aa0a6; padding: 0 12px 0 6px; }
.devtools .mono { font-family: monospace; }
.devtools .toolbar { min-height: 34px; border-bottom: 1px solid #3c4043; padding: 0 8px; }
.devtools button.chip { background: #35363a; color: #9aa0a6; border: 1px solid #3c4043;
  box-shadow: none; border-radius: 4px; padding: 1px 8px; min-height: 20px; font-size: 9pt; }
.devtools button.chip:hover { background: #2f3236; }
.devtools button.chip.on { color: #e8eaed; border-color: #8ab4f8; background: #1f3a5f; }
.devtools button.chip.on.error { border-color: #f28b82; background: #3c2626; }
.devtools button.chip.on.warn { border-color: #fdd663; background: #3a3320; }
.devtools .panel { background: #292a2d; }
.devtools .muted { color: #9aa0a6; }
.devtools .faint { color: #6e7378; }
.devtools .section { color: #9aa0a6; font-weight: 600; padding: 8px 8px 2px 8px;
  border-bottom: 1px solid #3c4043; }
.devtools .empty { color: #9aa0a6; padding: 16px; }
.devtools listview, .devtools listview > row { background: none; }
.devtools listview > row { padding: 0; min-height: 0; }
.devtools listview > row:hover { background: #2f3236; }
.devtools .tree-row { min-height: 20px; }
.devtools .tree-row.selected { background: #1f3a5f; }
.devtools .tree-row.matched { border-left: 2px solid #fdd663; }
.devtools .log-row { min-height: 20px; padding: 0 8px; border-bottom: 1px solid alpha(#3c4043, 0.5); }
.devtools .log-row.error { background: #3c2626; }
.devtools .log-row.warn { background: #3a3320; }
.devtools .card { background: #292a2d; border: 1px solid #3c4043; border-radius: 6px; padding: 8px; }
.devtools .card.error { border-color: #f28b82; }
.devtools .link { color: #5db0d7; }
.devtools .link:hover { text-decoration: underline; }
.devtools entry { background: #35363a; color: #e8eaed; min-height: 22px; }
.devtools .net-header { min-height: 22px; padding: 0 8px; background: #292a2d; color: #9aa0a6;
  font-size: 8pt; border-bottom: 1px solid #3c4043; }
.devtools .net-row { min-height: 20px; padding: 0 8px; border-bottom: 1px solid alpha(#3c4043, 0.5); }
.devtools .net-row.error { background: #3c2626; }
.devtools .net-row.selected { background: #1f3a5f; }
.devtools .kind.call { color: #8ab4f8; }
.devtools .kind.event { color: #c58af9; }
.devtools .kind.signal { color: #81c995; }
.devtools .kind.other { color: #9aa0a6; }
.devtools .bar-track { background: #35363a; border-radius: 2px; min-height: 8px; }
.devtools .bar-fill { border-radius: 2px; min-height: 8px; min-width: 1px; background: #9aa0a6; }
.devtools .bar-fill.call { background: #8ab4f8; }
.devtools .bar-fill.event { background: #c58af9; }
.devtools .bar-fill.signal { background: #81c995; }
.devtools .bar-fill.slow { background: #fdd663; }
.devtools .kv { padding: 4px 8px; }
.devtools .nav { background: #292a2d; border-right: 1px solid #3c4043; padding: 4px 0; min-width: 180px; }
.devtools button.nav-item { background: none; border: none; box-shadow: none; border-radius: 0;
  color: #9aa0a6; padding: 2px 12px; min-height: 22px; }
.devtools button.nav-item label { font-weight: normal; }
.devtools button.nav-item:hover { background: #2f3236; }
.devtools button.nav-item.on { background: #1f3a5f; color: #e8eaed; }
.devtools .key-row { min-height: 22px; padding: 0 8px; border-bottom: 1px solid alpha(#3c4043, 0.5); }
.devtools .key-row.selected { background: #1f3a5f; }
.devtools .win-row { min-height: 26px; padding: 0 8px; border-bottom: 1px solid alpha(#3c4043, 0.5); }
.devtools .hint { color: #6e7378; font-size: 8pt; }
.devtools .pid.ok { color: #81c995; }
.devtools .pid.error { color: #f28b82; }
.devtools paned > separator { background: #3c4043; min-width: 5px; }
";

/// Colors, for Pango markup.
mod color {
    pub const TEXT: &str = "#e8eaed";
    pub const MUTED: &str = "#9aa0a6";
    pub const FAINT: &str = "#6e7378";
    pub const RAISED: &str = "#35363a";
    pub const ERROR: &str = "#f28b82";
    pub const WARN: &str = "#fdd663";
    pub const OK: &str = "#81c995";
    pub const ACCENT: &str = "#8ab4f8";
    pub const KIND: &str = "#5db0d7";
    pub const PROP: &str = "#9bbbdc";
    pub const STRING: &str = "#f29766";
    pub const NUMBER: &str = "#9980ff";
    pub const KEYWORD: &str = "#c58af9";
}

/// `text` in a color, as Pango markup.
fn span(color: &str, text: &str) -> String {
    format!(
        "<span foreground=\"{color}\">{}</span>",
        glib::markup_escape_text(text)
    )
}

/// A JSON value as markup, colored by type.
fn value_markup(v: &Value, max: usize) -> String {
    let (text, c) = match v {
        Value::String(s) => (format!("{s:?}"), color::STRING),
        Value::Number(n) => (n.to_string(), color::NUMBER),
        Value::Bool(b) => (b.to_string(), color::KEYWORD),
        Value::Null => ("null".into(), color::KEYWORD),
        other => (other.to_string(), color::TEXT),
    };
    span(c, &model::ellipsize(&text, max))
}

/// Pretty JSON as markup lines (keys, strings, numbers, keywords), at most
/// `max_lines`.
fn json_markup(v: &Value, max_lines: usize) -> String {
    let pretty = serde_json::to_string_pretty(v).unwrap_or_default();
    let total = pretty.lines().count();
    let mut out: Vec<String> = pretty
        .lines()
        .take(max_lines)
        .map(|line| {
            let indent = &line[..line.len() - line.trim_start().len()];
            let body = line.trim_start();
            let (key, rest) = match body.find("\": ") {
                Some(i) if body.starts_with('"') => (Some(&body[..i + 1]), &body[i + 3..]),
                _ => (None, body),
            };
            let c = match rest.trim_end_matches(',') {
                s if s.starts_with('"') => color::STRING,
                "true" | "false" | "null" => color::KEYWORD,
                s if s.starts_with(|c: char| c == '-' || c.is_ascii_digit()) => color::NUMBER,
                _ => color::MUTED,
            };
            let mut l = indent.to_string();
            if let Some(k) = key {
                l += &span(color::PROP, k);
                l += &span(color::MUTED, ": ");
            }
            l + &span(c, rest)
        })
        .collect();
    if total > max_lines {
        out.push(span(color::FAINT, &format!("… {} more lines", total - max_lines)));
    }
    out.join("\n")
}

/// A label for markup, left aligned.
fn markup_label(markup: &str) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_markup(markup);
    l.set_xalign(0.0);
    l
}

fn section(title: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(title));
    l.set_xalign(0.0);
    l.add_css_class("section");
    l
}

fn chip(label: &str, on: bool, tint: Option<&str>) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    b.add_css_class("chip");
    if on {
        b.add_css_class("on");
        if let Some(t) = tint {
            b.add_css_class(t);
        }
    }
    b
}

fn clear(b: &impl IsA<gtk::Widget>) {
    while let Some(c) = b.as_ref().first_child() {
        c.unparent();
    }
}

/// Brings `model` (a list of ids) from `old` to `new` with as few changes as
/// it can see: records dropped at the front, and changes between a common
/// start and end. Rows that stay keep their place, so the list keeps its
/// scroll.
fn sync_ids(model: &gtk::StringList, old: &mut Vec<u64>, new: &[u64]) {
    if let Some(first) = new.first()
        && let Some(k) = old.iter().position(|o| o == first)
        && k > 0
    {
        model.splice(0, k as u32, &[]);
        old.drain(..k);
    }
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suf = old.len().min(new.len()) - pre;
    let suf = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suf)
        .take_while(|(a, b)| a == b)
        .count();
    let removed = old.len() - pre - suf;
    let added: Vec<String> = new[pre..new.len() - suf]
        .iter()
        .map(u64::to_string)
        .collect();
    if removed > 0 || !added.is_empty() {
        let added: Vec<&str> = added.iter().map(String::as_str).collect();
        model.splice(pre as u32, removed as u32, &added);
    }
    *old = new.to_vec();
}

/// List items set up by a factory, to bind again those that are showing
/// when what they show changed but their item did not.
#[derive(Default, Clone)]
struct Bound(Rc<RefCell<Vec<glib::WeakRef<gtk::ListItem>>>>);

impl Bound {
    fn add(&self, item: &gtk::ListItem) {
        self.0.borrow_mut().push(item.downgrade());
    }

    fn each(&self, mut f: impl FnMut(&gtk::ListItem, usize)) {
        self.0.borrow_mut().retain(|w| w.upgrade().is_some());
        let items: Vec<gtk::ListItem> = self.0.borrow().iter().filter_map(|w| w.upgrade()).collect();
        for item in items {
            let pos = item.position();
            if pos != gtk::INVALID_LIST_POSITION && item.item().is_some() {
                f(&item, pos as usize);
            }
        }
    }
}

pub fn run(project: Option<String>) -> anyhow::Result<()> {
    glib::set_prgname(Some("tessela-devtools"));
    glib::set_application_name("tessela devtools");
    gtk::init()?;
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_application_prefer_dark_theme(true);
    }
    let css = gtk::CssProvider::new();
    css.load_from_string(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    let (tx, rx) = async_channel::unbounded();
    let link = link::start(
        project.clone(),
        link::Out::new(move |m| tx.send_blocking(m).is_ok()),
    );
    let dt = Rc::new_cyclic(|me: &Weak<Dt>| Dt {
        st: RefCell::new(State {
            link,
            tab: Tab::Elements,
            connected: None,
            offline: "connecting…".into(),
            status: None,
            overview: Value::Null,
            trees: BTreeMap::new(),
            seq: 0,
            console: VecDeque::new(),
            frames: VecDeque::new(),
            network: VecDeque::new(),
            state: Value::Null,
            el: elements::Elements::default(),
            con: console::Console::default(),
            net: network::Network::default(),
            perf: perf::Perf::default(),
            app: application::Application::default(),
            outlined: None,
            adopted: false,
            dirty: dirty::ALL,
        }),
        w: build(me, project.as_deref()),
        queued: Cell::new(false),
    });
    let me = Rc::downgrade(&dt);
    glib::spawn_future_local(async move {
        while let Ok(first) = rx.recv().await {
            let Some(dt) = me.upgrade() else { break };
            let mut st = dt.st.borrow_mut();
            st.receive(first);
            while let Ok(m) = rx.try_recv() {
                st.receive(m);
            }
            drop(st);
            dt.queue();
        }
    });
    let main = glib::MainLoop::new(None, false);
    let m = main.clone();
    dt.w.window.connect_close_request(move |_| {
        m.quit();
        glib::Propagation::Proceed
    });
    dt.redraw();
    dt.w.window.present();
    main.run();
    drop(dt);
    // Leave the shell as it was: no outline, no pick mode.
    if let Ok(sock) = crate::devtools::socket(project.as_deref()) {
        let _ = crate::devtools::ask(&sock, json!({ "op": "highlight" }));
        let _ = crate::devtools::ask(&sock, json!({ "op": "pick", "on": false }));
    }
    Ok(())
}

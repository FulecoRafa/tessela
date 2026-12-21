//! The widgets: one per node, made on `Create`, synced on `Update`, moved on
//! `Children`, dropped on `Remove`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use serde_json::{Value, json};
use tessela_host::{Frame, Slot, Surface, UiEvent};
use tessela_view::patch::{Patch, Retained};
use tessela_view::styled::{self, Length};
use tessela_view::text::{icon, short_error};
use tessela_view::{ERROR, Handler, NodeId, Props, Tone, ViewTree};

use crate::{Shell, Theme};

type Key = (usize, NodeId);

/// A node's current props, shared with its event controllers: they look the
/// handler up when the event comes, so they are attached once.
type Live = Rc<RefCell<Props>>;

struct Widget {
    /// What goes into the parent.
    widget: gtk::Widget,
    /// Where the children go, for containers.
    content: Option<gtk::Box>,
    part: Part,
    css: gtk::CssProvider,
    /// The CSS last loaded, to skip reloading the same text.
    css_text: String,
    live: Live,
}

enum Part {
    Plain,
    Label(gtk::Label),
    Button(gtk::Button),
    Pill { icon: gtk::Label, label: gtk::Label },
    Progress { label: gtk::Label, bar: gtk::ProgressBar },
    /// `quiet` while the guest's value is being set; `sent` holds the texts
    /// told to the guest that it has not answered yet (ADR 0025's echo rule).
    Entry { entry: gtk::Entry, quiet: Rc<Cell<bool>>, sent: Rc<RefCell<Vec<String>>> },
}

struct Win {
    window: gtk::Window,
    kind: String,
    root: NodeId,
}

struct Ui {
    app_id: String,
    theme: Theme,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    dev: bool,
    slots: Vec<Slot>,
    trees: Vec<ViewTree>,
    nodes: HashMap<Key, Widget>,
    parents: HashMap<Key, NodeId>,
    windows: HashMap<usize, Win>,
    main: glib::MainLoop,
    started: Instant,
    frames: u64,
}

pub(crate) fn run(shell: Shell, surface: Surface) -> anyhow::Result<()> {
    let started = Instant::now();
    glib::set_prgname(Some(&shell.app_id));
    gtk::init()?;
    let display = gdk::Display::default().ok_or_else(|| anyhow::anyhow!("no display"))?;
    let base = gtk::CssProvider::new();
    base.load_from_string(&base_css(&shell));
    gtk::style_context_add_provider_for_display(
        &display,
        &base,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let Surface { slots, frames, .. } = surface;
    // The extension threads' channel, bridged into one the main loop awaits.
    let (tx, rx) = async_channel::unbounded::<Frame>();
    std::thread::Builder::new()
        .name("frame-bridge".into())
        .spawn(move || {
            while let Ok(f) = frames.recv() {
                if tx.send_blocking(f).is_err() {
                    break;
                }
            }
        })?;

    let main = glib::MainLoop::new(None, false);
    let n = slots.len();
    let ui = Rc::new(RefCell::new(Ui {
        app_id: shell.app_id,
        theme: shell.theme,
        dev: shell.dev_placement,
        slots,
        trees: vec![ViewTree::default(); n],
        nodes: HashMap::new(),
        parents: HashMap::new(),
        windows: HashMap::new(),
        main: main.clone(),
        started,
        frames: 0,
    }));
    glib::spawn_future_local(async move {
        while let Ok(first) = rx.recv().await {
            let mut batch = vec![first];
            while let Ok(f) = rx.try_recv() {
                batch.push(f);
            }
            let mut ui = ui.borrow_mut();
            for f in &batch {
                ui.apply(f);
            }
        }
    });
    main.run();
    Ok(())
}

fn base_css(shell: &Shell) -> String {
    let token = |name: &str, or: u32| shell.theme.dark.get(name).copied().unwrap_or(or);
    let (text, accent, track) = (token("text", 0xbfbdb6), token("yellow", 0xe6b450), token("track", 0x2d3640));
    let font = shell
        .font
        .as_ref()
        .map(|f| format!("font-family: \"{f}\";"))
        .unwrap_or_default();
    format!(
        "window.tessela {{ background: transparent; color: #{text:06x}; font-size: 14px; {font} }}
         button.tessela {{ background: none; border: none; box-shadow: none; min-height: 0; min-width: 0; padding: 0 8px; border-radius: 999px; }}
         progressbar.tessela trough {{ min-width: 48px; min-height: 6px; border-radius: 3px; background: #{track:06x}; border: none; }}
         progressbar.tessela progress {{ min-height: 6px; border-radius: 3px; background: #{accent:06x}; border: none; margin: 0; }}
         entry.tessela {{ background: none; border: none; box-shadow: none; outline: none; min-height: 0; padding: 0; }}"
    )
}

fn hex(c: u32) -> String {
    format!("#{c:06x}")
}

fn send(slot: &Slot, live: &Live, prop: &str, payload: Value) -> bool {
    let h = live.borrow().get(prop).and_then(Handler::from_value);
    match h {
        Some(h) => {
            slot.send(UiEvent::new(h, payload));
            true
        }
        None => false,
    }
}

fn str_of<'a>(r: &'a Retained, k: &str) -> Option<&'a str> {
    r.props.get(k).and_then(Value::as_str)
}

fn f32_of(r: &Retained, k: &str) -> Option<f32> {
    r.props.get(k).and_then(Value::as_f64).map(|v| v as f32)
}

fn bool_of(r: &Retained, k: &str) -> bool {
    r.props.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn horizontal(r: &Retained) -> bool {
    match r.kind.as_str() {
        "Column" => false,
        styled::BOX => str_of(r, "direction") != Some("column"),
        _ => true,
    }
}

impl Ui {
    fn apply(&mut self, frame: &Frame) {
        let slot = frame.slot;
        let Some(tree) = self.trees.get_mut(slot) else {
            return;
        };
        if let Err(e) = tree.apply(&frame.patches) {
            log::error!("slot {slot}: bad patch stream: {e}");
            return;
        }
        let mut dirty: Vec<NodeId> = Vec::new();
        let mut root_changed = false;
        for p in &frame.patches {
            match p {
                Patch::Create { id, kind, .. } => {
                    let w = self.make(slot, kind);
                    self.nodes.insert((slot, *id), w);
                    dirty.push(*id);
                }
                Patch::Update { id, .. } => dirty.push(*id),
                Patch::Children { id, children } => {
                    self.set_children(slot, *id, children);
                }
                Patch::Root { .. } => root_changed = true,
                Patch::Remove { ids } => {
                    for id in ids {
                        if let Some(w) = self.nodes.remove(&(slot, *id)) {
                            detach(&w.widget);
                        }
                        self.parents.remove(&(slot, *id));
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        for id in dirty {
            if seen.insert(id) {
                self.sync(slot, id);
            }
        }
        let root = self.trees[slot].root();
        let root_dirty = root.is_some_and(|r| seen.contains(&r));
        if root_changed || root_dirty {
            self.sync_window(slot);
        }
        self.frames += 1;
        if self.frames == 1 {
            log::info!(
                "gtk: first frame applied {:.0} ms after the renderer started",
                self.started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    // ------------------------------------------------------------ making

    fn make(&self, slot: usize, kind: &str) -> Widget {
        let live: Live = Rc::new(RefCell::new(Props::new()));
        let ui = self.slots[slot].clone();
        let (widget, content, part): (gtk::Widget, Option<gtk::Box>, Part) = match kind {
            "Row" | "Column" | styled::BOX | styled::SURFACE | styled::WINDOW => {
                let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                if kind == styled::BOX {
                    clicks(b.upcast_ref(), &ui, &live);
                    scrolls(b.upcast_ref(), &ui, &live);
                }
                (b.clone().upcast(), Some(b), Part::Plain)
            }
            "Text" | "Icon" | ERROR | styled::LABEL => {
                let l = gtk::Label::new(None);
                (l.clone().upcast(), None, Part::Label(l))
            }
            "Button" | "Pill" => {
                let b = gtk::Button::new();
                b.add_css_class("tessela");
                let (part, child) = if kind == "Pill" {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                    let (i, l) = (gtk::Label::new(None), gtk::Label::new(None));
                    row.append(&i);
                    row.append(&l);
                    (Part::Pill { icon: i, label: l }, Some(row))
                } else {
                    (Part::Button(b.clone()), None)
                };
                if let Some(c) = child {
                    b.set_child(Some(&c));
                }
                {
                    let (ui, live) = (ui.clone(), live.clone());
                    b.connect_clicked(move |_| {
                        send(&ui, &live, "on_click", Value::Null);
                    });
                }
                presses(b.upcast_ref(), &ui, &live);
                scrolls(b.upcast_ref(), &ui, &live);
                (b.upcast(), None, part)
            }
            "Progress" => {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let label = gtk::Label::new(None);
                let bar = gtk::ProgressBar::new();
                bar.add_css_class("tessela");
                bar.set_valign(gtk::Align::Center);
                row.append(&label);
                row.append(&bar);
                (row.upcast(), None, Part::Progress { label, bar })
            }
            styled::INPUT => {
                let entry = gtk::Entry::new();
                entry.add_css_class("tessela");
                let quiet = Rc::new(Cell::new(false));
                let sent: Rc<RefCell<Vec<String>>> = Default::default();
                {
                    let (ui, live, quiet, sent) = (ui.clone(), live.clone(), quiet.clone(), sent.clone());
                    entry.connect_changed(move |e| {
                        if !quiet.get() {
                            let text = e.text().to_string();
                            if send(&ui, &live, "on_change", json!({ "value": text })) {
                                sent.borrow_mut().push(text);
                            }
                        }
                    });
                }
                {
                    let (ui, live, sent) = (ui.clone(), live.clone(), sent.clone());
                    entry.connect_activate(move |e| {
                        // A key for the guest ends the wait for its echo.
                        if send(&ui, &live, "on_submit", json!({ "value": e.text().as_str() })) {
                            sent.borrow_mut().clear();
                        }
                    });
                }
                keys(&entry, &ui, &live, &sent);
                (
                    entry.clone().upcast(),
                    None,
                    Part::Entry { entry, quiet, sent },
                )
            }
            // Spacer, and anything unknown: an empty box.
            _ => {
                let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                (b.upcast(), None, Part::Plain)
            }
        };
        let css = gtk::CssProvider::new();
        // Deprecated since 4.10 with no replacement for one widget's own
        // style: the alternative is a stylesheet of generated class names.
        #[allow(deprecated)]
        widget
            .style_context()
            .add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        Widget {
            widget,
            content,
            part,
            css,
            css_text: String::new(),
            live,
        }
    }

    // ------------------------------------------------------------ syncing

    fn color(&self, s: &str) -> String {
        if let Some(token) = s.strip_prefix('$') {
            return match self.theme.dark.get(token) {
                Some(c) => hex(*c),
                None => {
                    log::warn!("theme: no token {s}");
                    "#ff00ff".into()
                }
            };
        }
        match styled::parse_hex(s) {
            Some([r, g, b, a]) => format!("rgba({r},{g},{b},{:.3})", a as f32 / 255.0),
            None => "#ff00ff".into(),
        }
    }

    fn token_or(&self, token: &str, fallback: u32) -> String {
        hex(self.theme.dark.get(token).copied().unwrap_or(fallback))
    }

    fn tone(&self, t: Tone) -> String {
        match t {
            Tone::Normal => self.token_or("text", 0xbfbdb6),
            Tone::Muted => self.token_or("textMuted", 0x565b66),
            Tone::Accent => self.token_or("yellow", 0xe6b450),
            Tone::Warning => self.token_or("orange", 0xffb454),
            Tone::Critical => self.token_or("red", 0xd95757),
        }
    }

    /// Make the node's widget show its current props.
    fn sync(&mut self, slot: usize, id: NodeId) {
        let Some(r) = self.trees[slot].get(id).cloned() else {
            return;
        };
        let mut css = String::new();
        let mut hover = String::new();
        {
            let Some(w) = self.nodes.get(&(slot, id)) else {
                return;
            };
            *w.live.borrow_mut() = r.props.clone();
            let tone = || {
                str_of(&r, "tone")
                    .and_then(Tone::parse)
                    .unwrap_or_default()
            };
            match (&w.part, r.kind.as_str()) {
                (Part::Label(l), "Text") => {
                    set_text(l, str_of(&r, "text").unwrap_or_default());
                    css += &format!("color: {};", self.tone(tone()));
                }
                (Part::Label(l), "Icon") => {
                    set_text(l, icon(str_of(&r, "name").unwrap_or_default()));
                    let t = if r.props.contains_key("tone") { tone() } else { Tone::Accent };
                    css += &format!("color: {};", self.tone(t));
                }
                (Part::Label(l), ERROR) => {
                    set_text(
                        l,
                        &short_error(
                            str_of(&r, "widget").unwrap_or_default(),
                            str_of(&r, "message").unwrap_or_default(),
                        ),
                    );
                    l.set_wrap(true);
                    css += &format!(
                        "color: {}; font-weight: bold; background: {}; padding: 4px 12px;",
                        self.tone(Tone::Critical),
                        self.token_or("redTint", 0x3a2a2e)
                    );
                }
                (Part::Label(l), _) => self.sync_label(l, &r, &mut css),
                (Part::Button(b), _) => {
                    let label = str_of(&r, "label").unwrap_or_default();
                    if b.label().as_deref() != Some(label) {
                        b.set_label(label);
                    }
                    css += &format!("color: {};", self.tone(Tone::Accent));
                }
                (Part::Pill { icon: i, label }, _) => {
                    let ic = str_of(&r, "icon");
                    i.set_visible(ic.is_some());
                    set_text(i, ic.map(icon).unwrap_or_default());
                    set_text(label, str_of(&r, "label").unwrap_or_default());
                    let active = bool_of(&r, "active");
                    css += &format!(
                        "background: {}; color: {};",
                        if active { self.token_or("cyan", 0x39bae6) } else { self.token_or("raised", 0x272d38) },
                        if active { self.token_or("onAccent", 0x0b0e14) } else { self.tone(Tone::Normal) },
                    );
                }
                (Part::Progress { label, bar }, _) => {
                    let l = str_of(&r, "label");
                    label.set_visible(l.is_some());
                    set_text(label, l.unwrap_or_default());
                    bar.set_fraction(f32_of(&r, "value").unwrap_or(0.0).clamp(0.0, 1.0) as f64);
                    // The trough and fill are sub-nodes: the base stylesheet
                    // shapes them; colors would need generated class names.
                }
                (Part::Entry { entry, quiet, sent }, _) => {
                    // With focus, a value the field told the guest is an echo
                    // and takes nothing back; any other is the guest's and wins.
                    // Without focus, the guest rules.
                    let value = str_of(&r, "value");
                    let echo = value.and_then(|v| {
                        let sent = sent.borrow();
                        (entry.has_focus()).then(|| sent.iter().position(|s| s == v)).flatten()
                    });
                    if let Some(i) = echo {
                        sent.borrow_mut().drain(..=i);
                    } else if let Some(value) = value {
                        sent.borrow_mut().clear();
                        if entry.text().as_str() != value {
                            quiet.set(true);
                            entry.set_text(value);
                            entry.set_position(-1);
                            quiet.set(false);
                        }
                    }
                    entry.set_placeholder_text(str_of(&r, "placeholder"));
                    entry.set_visibility(!bool_of(&r, "secret"));
                    if let Some(s) = f32_of(&r, "size") {
                        css += &format!("font-size: {s}px;");
                    }
                    css += &format!(
                        "color: {};",
                        self.color(str_of(&r, "color").unwrap_or("$text"))
                    );
                    if bool_of(&r, "autofocus") && !entry.has_focus() {
                        let e = entry.clone();
                        glib::idle_add_local_once(move || {
                            e.grab_focus();
                        });
                    }
                }
                (Part::Plain, _) => {
                    if let Some(b) = &w.content {
                        self.sync_box(b, &r, &mut css, &mut hover);
                    } else if r.kind == "Spacer" {
                        w.widget.set_hexpand(true);
                    }
                }
            }
            if r.props.contains_key("on_click") {
                w.widget.set_cursor_from_name(Some("pointer"));
            } else if r.kind == styled::BOX {
                w.widget.set_cursor(None::<&gdk::Cursor>);
            }
        }
        let text = if hover.is_empty() {
            format!("* {{ {css} }}")
        } else {
            format!("* {{ {css} }} *:hover {{ {hover} }}")
        };
        if let Some(w) = self.nodes.get_mut(&(slot, id))
            && w.css_text != text
        {
            w.css.load_from_string(&text);
            w.css_text = text;
        }
        // Its place in the parent depends on its own props (grow).
        if let Some(parent) = self.parents.get(&(slot, id)).copied() {
            self.place(slot, parent, id);
        }
        // And its children's on its props (direction, align).
        for c in r.children {
            self.place(slot, id, c);
        }
    }

    fn sync_label(&self, l: &gtk::Label, r: &Retained, css: &mut String) {
        set_text(l, str_of(r, "text").unwrap_or_default());
        if let Some(c) = str_of(r, "color") {
            *css += &format!("color: {};", self.color(c));
        }
        if let Some(s) = f32_of(r, "size") {
            *css += &format!("font-size: {s}px;");
        }
        if let Some(f) = str_of(r, "font") {
            *css += &format!("font-family: \"{f}\";");
        }
        let weight = match str_of(r, "weight") {
            Some("medium") => 500,
            Some("semibold") => 600,
            Some("bold") => 700,
            _ => 400,
        };
        *css += &format!("font-weight: {weight};");
        let wrap = bool_of(r, "wrap");
        l.set_wrap(wrap);
        l.set_lines(f32_of(r, "lines").map_or(-1, |n| n as i32));
        let max = f32_of(r, "maxWidth");
        // GTK measures a label's width in characters, not pixels.
        l.set_max_width_chars(max.map_or(-1, |w| (w / 7.0) as i32));
        l.set_ellipsize(if max.is_some() || f32_of(r, "lines").is_some() {
            pango::EllipsizeMode::End
        } else {
            pango::EllipsizeMode::None
        });
        l.set_xalign(0.0);
    }

    fn sync_box(&self, b: &gtk::Box, r: &Retained, css: &mut String, hover: &mut String) {
        b.set_orientation(if horizontal(r) {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        });
        b.set_spacing(f32_of(r, "gap").unwrap_or(0.0) as i32);
        if r.kind == "Row" || r.kind == "Column" {
            return;
        }
        if let Some([t, rt, bt, l]) = r.props.get("padding").and_then(styled::sides) {
            *css += &format!("padding: {t}px {rt}px {bt}px {l}px;");
        }
        let (w, h) = (
            r.props.get("width").and_then(Length::parse),
            r.props.get("height").and_then(Length::parse),
        );
        // A size request is a minimum: GTK has no fixed or maximum size, and
        // no percentages (those would take a custom LayoutManager).
        let px = |l: Option<Length>| match l {
            Some(Length::Px(v)) => v as i32,
            _ => -1,
        };
        let min_w = f32_of(r, "minWidth").map_or(-1, |v| v as i32);
        if r.kind == styled::BOX {
            b.set_size_request(px(w).max(min_w), px(h));
        }
        if let Some(c) = str_of(r, "bg") {
            *css += &format!("background-color: {};", self.color(c));
        }
        if let Some(c) = str_of(r, "border") {
            *css += &format!("border: 1px solid {};", self.color(c));
        }
        if let Some([a, bb, c, d]) = r.props.get("radius").and_then(styled::radius) {
            *css += &format!("border-radius: {a}px {bb}px {c}px {d}px;");
        }
        if let Some(o) = f32_of(r, "opacity") {
            *css += &format!("opacity: {};", o.clamp(0.0, 1.0));
        }
        if let Some(c) = str_of(r, "hoverBg") {
            *hover += &format!("background-color: {};", self.color(c));
        }
        if let Some(o) = f32_of(r, "hoverOpacity") {
            *hover += &format!("opacity: {o};");
        }
        b.set_tooltip_text(str_of(r, "tooltip").filter(|t| !t.is_empty()));
        if r.kind == styled::SURFACE {
            let anchor = str_of(r, "anchor").unwrap_or_default();
            let has = |e: &str| anchor.split_whitespace().any(|a| a == e);
            b.set_hexpand(has("left") && has("right"));
            b.set_vexpand(has("top") && has("bottom"));
        }
    }

    /// The child's alignment and growth inside its parent: GTK puts these
    /// on the child, where flexbox puts align and justify on the parent.
    fn place(&self, slot: usize, parent: NodeId, child: NodeId) {
        let tree = &self.trees[slot];
        let (Some(p), Some(c), Some(w)) = (
            tree.get(parent),
            tree.get(child),
            self.nodes.get(&(slot, child)),
        ) else {
            return;
        };
        if self.nodes.get(&(slot, parent)).and_then(|n| n.content.as_ref()).is_none() {
            return;
        }
        let row = horizontal(p);
        let cross = match (p.kind.as_str(), str_of(p, "align")) {
            ("Row" | "Column", _) => gtk::Align::Center,
            (_, Some("start")) => gtk::Align::Start,
            (_, Some("center")) => gtk::Align::Center,
            (_, Some("end")) => gtk::Align::End,
            _ => gtk::Align::Fill,
        };
        let grow = c.kind == "Spacer" || bool_of(c, "grow");
        let w = &w.widget;
        if row {
            w.set_valign(cross);
            w.set_hexpand(grow);
        } else {
            w.set_halign(cross);
            w.set_vexpand(grow);
        }
        // `justify` has no counterpart: GTK's Box packs from the start.
    }

    fn set_children(&mut self, slot: usize, id: NodeId, children: &[NodeId]) {
        let Some(content) = self.nodes.get(&(slot, id)).and_then(|w| w.content.clone()) else {
            return;
        };
        let want: Vec<gtk::Widget> = children
            .iter()
            .filter_map(|c| self.nodes.get(&(slot, *c)).map(|w| w.widget.clone()))
            .collect();
        let mut c = content.first_child();
        while let Some(w) = c {
            c = w.next_sibling();
            if !want.contains(&w) {
                content.remove(&w);
            }
        }
        let mut prev: Option<gtk::Widget> = None;
        for w in &want {
            if w.parent().as_ref() == Some(content.upcast_ref()) {
                content.reorder_child_after(w, prev.as_ref());
            } else {
                detach(w);
                content.insert_child_after(w, prev.as_ref());
            }
            prev = Some(w.clone());
        }
        for c in children {
            self.parents.insert((slot, *c), id);
            self.place(slot, id, *c);
        }
    }

    // ------------------------------------------------------------ windows

    fn sync_window(&mut self, slot: usize) {
        let tree = &self.trees[slot];
        let Some(root) = tree.root() else { return };
        let Some(r) = tree.get(root).cloned() else { return };
        let Some(child) = self.nodes.get(&(slot, root)).map(|w| w.widget.clone()) else {
            return;
        };
        let kind = match r.kind.as_str() {
            styled::SURFACE | styled::WINDOW => r.kind.clone(),
            _ => "Other".to_string(),
        };
        if self.windows.get(&slot).is_some_and(|w| w.kind != kind) {
            if let Some(old) = self.windows.remove(&slot) {
                old.window.set_child(None::<&gtk::Widget>);
                old.window.destroy();
            }
        }
        if !self.windows.contains_key(&slot) {
            let window = self.new_window(slot, &kind, &r);
            self.windows.insert(slot, Win { window, kind: kind.clone(), root });
        }
        let win = self.windows.get_mut(&slot).expect("just made");
        if win.root != root || win.window.child().as_ref() != Some(&child) {
            detach(&child);
            win.window.set_child(Some(&child));
            win.root = root;
        }
        let window = win.window.clone();
        match kind.as_str() {
            styled::SURFACE => self.place_surface(slot, &window, &r),
            styled::WINDOW => {
                window.set_title(str_of(&r, "title"));
                let min = (
                    f32_of(&r, "minWidth").unwrap_or(0.0) as i32,
                    f32_of(&r, "minHeight").unwrap_or(0.0) as i32,
                );
                child.set_size_request(min.0, min.1);
            }
            _ => {}
        }
        let visible = r.props.get("visible").and_then(Value::as_bool).unwrap_or(true);
        if visible && !window.is_visible() {
            window.present();
        } else if !visible && window.is_visible() {
            window.set_visible(false);
        }
    }

    fn new_window(&self, slot: usize, kind: &str, r: &Retained) -> gtk::Window {
        let window = gtk::Window::new();
        window.add_css_class("tessela");
        match kind {
            styled::WINDOW => {
                window.set_default_size(
                    f32_of(r, "width").unwrap_or(800.0) as i32,
                    f32_of(r, "height").unwrap_or(600.0) as i32,
                );
                let (ui, main) = (self.slots[slot].clone(), self.main.clone());
                let live = self.nodes.get(&(slot, self.trees[slot].root().unwrap_or(0))).map(|w| w.live.clone());
                window.connect_close_request(move |_| {
                    // Closing asks the guest when it listens; else it ends the app.
                    if live.as_ref().is_some_and(|l| send(&ui, l, "on_close", Value::Null)) {
                        return glib::Propagation::Stop;
                    }
                    main.quit();
                    glib::Propagation::Proceed
                });
            }
            styled::SURFACE => {
                window.set_decorated(false);
                self.init_layer(slot, &window);
            }
            _ => {
                window.set_title(Some(&self.app_id));
                window.set_default_size(640, 120);
            }
        }
        window
    }

    #[cfg(target_os = "linux")]
    fn init_layer(&self, slot: usize, window: &gtk::Window) {
        use gtk4_layer_shell::LayerShell;
        if !gtk4_layer_shell::is_supported() {
            log::warn!("no layer-shell here: the surface opens as a plain window");
            return;
        }
        window.init_layer_shell();
        window.set_namespace(Some(&format!("{}-{}", self.app_id, self.slots[slot].name)));
    }

    #[cfg(not(target_os = "linux"))]
    fn init_layer(&self, _slot: usize, _window: &gtk::Window) {}

    #[cfg(target_os = "linux")]
    fn place_surface(&self, _slot: usize, window: &gtk::Window, r: &Retained) {
        use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
        let (w, h) = (
            f32_of(r, "width").unwrap_or(0.0) as i32,
            f32_of(r, "height").unwrap_or(0.0) as i32,
        );
        window.set_default_size(w.max(1), h.max(1));
        if !window.is_layer_window() {
            return;
        }
        window.set_layer(match str_of(r, "layer") {
            Some("background") => Layer::Background,
            Some("bottom") => Layer::Bottom,
            Some("overlay") => Layer::Overlay,
            _ => Layer::Top,
        });
        let anchor = str_of(r, "anchor").unwrap_or_default();
        let margin = r.props.get("margin").and_then(styled::sides).unwrap_or([0.0; 4]);
        for (i, (edge, name)) in [
            (Edge::Top, "top"),
            (Edge::Right, "right"),
            (Edge::Bottom, "bottom"),
            (Edge::Left, "left"),
        ]
        .into_iter()
        .enumerate()
        {
            let on = anchor.split_whitespace().any(|a| a == name);
            // --dev: at the bottom edge, beside the desktop's own bar.
            let on = if self.dev && name == "top" { false } else if self.dev && name == "bottom" { on || anchor.contains("top") } else { on };
            window.set_anchor(edge, on);
            window.set_margin(edge, margin[i] as i32);
        }
        let exclusive = if self.dev { None } else { f32_of(r, "exclusive") };
        window.set_exclusive_zone(exclusive.map_or(0, |e| e as i32));
        window.set_keyboard_mode(match str_of(r, "keyboard") {
            Some("exclusive") => KeyboardMode::Exclusive,
            _ if self.wants_keyboard(r) => KeyboardMode::OnDemand,
            _ => KeyboardMode::None,
        });
    }

    #[cfg(not(target_os = "linux"))]
    fn place_surface(&self, _slot: usize, window: &gtk::Window, r: &Retained) {
        window.set_default_size(
            f32_of(r, "width").unwrap_or(800.0).max(1.0) as i32,
            f32_of(r, "height").unwrap_or(32.0).max(1.0) as i32,
        );
    }

    /// A surface with a dismiss handler takes the keyboard on demand.
    /// (GPUI also looks for an `Input` inside; the spike's bar has none.)
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn wants_keyboard(&self, r: &Retained) -> bool {
        r.props.contains_key("on_dismiss") || str_of(r, "keyboard") == Some("on-demand")
    }
}

fn set_text(l: &gtk::Label, text: &str) {
    if l.text().as_str() != text {
        l.set_text(text);
    }
}

/// Take a widget out of whatever holds it.
fn detach(w: &gtk::Widget) {
    let Some(parent) = w.parent() else { return };
    if let Some(b) = parent.downcast_ref::<gtk::Box>() {
        b.remove(w);
    } else if let Some(win) = parent.downcast_ref::<gtk::Window>() {
        win.set_child(None::<&gtk::Widget>);
    } else {
        w.unparent();
    }
}

/// Left, right and middle clicks. The innermost box with a handler claims
/// the press, so a button on a clickable card does not also click the card.
fn clicks(w: &gtk::Widget, ui: &Slot, live: &Live) {
    let g = gtk::GestureClick::new();
    g.set_button(0);
    {
        let live = live.clone();
        g.connect_pressed(move |g, _, _, _| {
            let prop = button_prop(g.current_button());
            if live.borrow().contains_key(prop) {
                g.set_state(gtk::EventSequenceState::Claimed);
            }
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_released(move |g, _, x, y| {
            let prop = button_prop(g.current_button());
            let inside = g
                .widget()
                .is_some_and(|w| w.contains(x, y));
            if inside {
                send(&ui, &live, prop, Value::Null);
            }
        });
    }
    w.add_controller(g);
}

fn button_prop(button: u32) -> &'static str {
    match button {
        gdk::BUTTON_SECONDARY => "on_right_click",
        gdk::BUTTON_MIDDLE => "on_middle_click",
        _ => "on_click",
    }
}

/// `on_press` / `on_release` on a button: in the capture phase, since the
/// button's own gesture claims the press.
fn presses(w: &gtk::Widget, ui: &Slot, live: &Live) {
    let g = gtk::GestureClick::new();
    g.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_pressed(move |_, _, _, _| {
            send(&ui, &live, "on_press", Value::Null);
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_released(move |_, _, _, _| {
            send(&ui, &live, "on_release", Value::Null);
        });
    }
    w.add_controller(g);
}

fn scrolls(w: &gtk::Widget, ui: &Slot, live: &Live) {
    let c = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    let (ui, live) = (ui.clone(), live.clone());
    c.connect_scroll(move |_, _, dy| {
        let d = if dy < 0.0 { 1 } else if dy > 0.0 { -1 } else { 0 };
        if d != 0 && send(&ui, &live, "on_scroll", json!({ "delta": d })) {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    w.add_controller(c);
}

/// `on_key` of an `Input`: the keys the field does not edit with.
fn keys(entry: &gtk::Entry, ui: &Slot, live: &Live, sent: &Rc<RefCell<Vec<String>>>) {
    let c = gtk::EventControllerKey::new();
    c.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (ui, live, e, sent) = (ui.clone(), live.clone(), entry.clone(), sent.clone());
    c.connect_key_pressed(move |_, key, _, state| {
        let name = match key {
            gdk::Key::Up => "up",
            gdk::Key::Down => "down",
            gdk::Key::Tab | gdk::Key::ISO_Left_Tab => "tab",
            gdk::Key::Escape => "escape",
            gdk::Key::Page_Up => "pageup",
            gdk::Key::Page_Down => "pagedown",
            _ => return glib::Propagation::Proceed,
        };
        let name = if state.contains(gdk::ModifierType::SHIFT_MASK) {
            format!("shift+{name}")
        } else {
            name.to_string()
        };
        let payload = json!({ "key": name, "value": e.text().as_str() });
        if send(&ui, &live, "on_key", payload) {
            sent.borrow_mut().clear();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    entry.add_controller(c);
}

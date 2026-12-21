//! Application: shared values (editable), desktop topics, windows with
//! their placement (and captures), plugins. The GPUI window's
//! `devtools_ui::application`, in GTK.
//!
//! The state polls every second; the key lists and tables are rebuilt when
//! it changes, but the two entries stay, so typing is never lost.

use std::rc::Weak;

use gtk::prelude::*;
use serde_json::{Value, json};

use super::{Dt, State, color, dirty, json_markup, markup_label, section, span, value_markup, with};
use crate::devtools_link::Cmd;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Pane {
    #[default]
    Shared,
    Desktop,
    Windows,
    Plugins,
}

const PANES: [(Pane, &str, &str); 4] = [
    (Pane::Shared, "shared", "Shared state"),
    (Pane::Desktop, "desktop", "Desktop topics"),
    (Pane::Windows, "windows", "Windows"),
    (Pane::Plugins, "plugins", "Plugins"),
];

#[derive(Default)]
pub(super) struct Application {
    pane: Pane,
    /// Selected shared key or desktop topic.
    key: Option<String>,
    /// Last capture: (surface, png).
    pub shot: Option<(String, String)>,
}

pub(super) struct View {
    pub root: gtk::Box,
    me: Weak<Dt>,
    nav: Vec<(Pane, gtk::Button)>,
    stack: gtk::Stack,
    shared_keys: gtk::Box,
    shared_prompt: gtk::Label,
    shared_current: gtk::Box,
    editor: gtk::Entry,
    desktop_keys: gtk::Box,
    desktop_value: gtk::Box,
    windows: gtk::Box,
    shot: gtk::Box,
    plugins: gtk::Box,
}

/// A key list on the left, `right` beside it.
fn keyed(right: &impl IsA<gtk::Widget>) -> (gtk::Paned, gtk::Box) {
    let keys = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let left = gtk::ScrolledWindow::new();
    left.set_child(Some(&keys));
    left.set_hscrollbar_policy(gtk::PolicyType::Never);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.add_css_class("mono");
    paned.set_start_child(Some(&left));
    paned.set_end_child(Some(right));
    paned.set_position(480);
    (paned, keys)
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let s = gtk::ScrolledWindow::new();
    s.set_child(Some(child));
    s.set_hscrollbar_policy(gtk::PolicyType::Never);
    s.set_vexpand(true);
    s.set_hexpand(true);
    s
}

fn vbox() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, 0)
}

fn empty(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.add_css_class("empty");
    l.set_xalign(0.0);
    l
}

/// A label of a fixed width, for table cells.
fn cell(markup: &str, width: i32) -> gtk::Label {
    let l = markup_label(markup);
    l.set_size_request(width, -1);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

/// Pretty JSON, selectable, wrapping.
fn json_block(v: &Value, max_lines: usize) -> gtk::Label {
    let l = markup_label(&json_markup(v, max_lines));
    l.add_css_class("kv");
    l.set_selectable(true);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

/// A placement length: 0 stretches (or sizes to content).
fn length(v: &Value) -> String {
    match v.as_f64().unwrap_or(0.0) {
        0.0 => "auto".into(),
        n => format!("{n}"),
    }
}

impl View {
    pub fn new(me: &Weak<Dt>) -> Self {
        let nav_box = vbox();
        nav_box.add_css_class("nav");
        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        let mut nav = vec![];
        for (pane, _, label) in PANES {
            let b = gtk::Button::with_label(label);
            b.add_css_class("nav-item");
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            let m = me.clone();
            b.connect_clicked(move |_| {
                with(&m, move |st| {
                    st.app.pane = pane;
                    st.app.key = None;
                    st.dirty |= dirty::APP;
                })
            });
            nav_box.append(&b);
            nav.push((pane, b));
        }

        // Shared state: keys, and an editor for the selected or a new one.
        let new_key = gtk::Entry::new();
        new_key.set_placeholder_text(Some("new key"));
        let editor = gtk::Entry::new();
        editor.set_placeholder_text(Some("JSON value; Enter applies"));
        let apply = {
            let (m, new_key, editor) = (me.clone(), new_key.clone(), editor.clone());
            move || {
                let typed = new_key.text().trim().to_string();
                let text = editor.text().to_string();
                let parsed = serde_json::from_str::<Value>(&text);
                if parsed.is_ok() && !typed.is_empty() {
                    new_key.set_text("");
                }
                with(&m, move |st| {
                    let key = if typed.is_empty() { st.app.key.clone() } else { Some(typed) };
                    match (key, parsed) {
                        (None, _) => st.status = Some(("pick a key, or type a new one".into(), true)),
                        (Some(key), Ok(v)) => {
                            st.act("set", json!({ "op": "set", "key": key, "value": v }));
                            st.app.key = Some(key);
                            st.dirty |= dirty::APP;
                        }
                        (Some(_), Err(e)) => {
                            st.status = Some((format!("not JSON ({e}); strings need quotes: \"drawer\""), true))
                        }
                    }
                    st.dirty |= dirty::TOP;
                })
            }
        };
        let a = apply.clone();
        editor.connect_activate(move |_| a());
        let apply_b = super::chip("✓ Apply", false, None);
        apply_b.set_halign(gtk::Align::Start);
        apply_b.connect_clicked(move |_| apply());
        let shared_prompt = gtk::Label::new(None);
        shared_prompt.add_css_class("muted");
        shared_prompt.set_xalign(0.0);
        let hint = gtk::Label::new(Some(
            "Sets the value as an extension would: every surface reading it re-renders.",
        ));
        hint.add_css_class("hint");
        hint.set_xalign(0.0);
        hint.set_wrap(true);
        let form = gtk::Box::new(gtk::Orientation::Vertical, 8);
        form.add_css_class("kv");
        for w in [shared_prompt.upcast_ref::<gtk::Widget>(), new_key.upcast_ref(), editor.upcast_ref(), apply_b.upcast_ref(), hint.upcast_ref()] {
            form.append(w);
        }
        let shared_current = vbox();
        let right = vbox();
        right.append(&section("Edit"));
        right.append(&form);
        right.append(&shared_current);
        let (shared, shared_keys) = keyed(&scrolled(&right));

        // Desktop topics: read only.
        let desktop_value = vbox();
        let (desktop, desktop_keys) = keyed(&scrolled(&desktop_value));

        // Windows: placement, and a capture.
        let windows = vbox();
        let shot = vbox();
        let win_page = vbox();
        win_page.add_css_class("mono");
        win_page.append(&windows);
        win_page.append(&shot);

        let plugins = vbox();
        plugins.add_css_class("mono");

        stack.add_named(&shared, Some("shared"));
        stack.add_named(&desktop, Some("desktop"));
        stack.add_named(&scrolled(&win_page), Some("windows"));
        stack.add_named(&scrolled(&plugins), Some("plugins"));
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.append(&nav_box);
        root.append(&stack);
        Self {
            root,
            me: me.clone(),
            nav,
            stack,
            shared_keys,
            shared_prompt,
            shared_current,
            editor,
            desktop_keys,
            desktop_value,
            windows,
            shot,
            plugins,
        }
    }

    pub fn draw(&self, st: &State) {
        for (pane, b) in &self.nav {
            if *pane == st.app.pane {
                b.add_css_class("on");
            } else {
                b.remove_css_class("on");
            }
        }
        if let Some((_, name, _)) = PANES.iter().find(|p| p.0 == st.app.pane) {
            self.stack.set_visible_child_name(name);
        }
        match st.app.pane {
            Pane::Shared => self.draw_shared(st),
            Pane::Desktop => self.draw_desktop(st),
            Pane::Windows => self.draw_windows(st),
            Pane::Plugins => self.draw_plugins(st),
        }
    }

    /// The key list of `source` (`state.shared` or `state.desktop`); a
    /// click selects a key and, for shared values, puts it in the editor.
    fn draw_keys(&self, st: &State, keys: &gtk::Box, source: &Value, none: &str) {
        super::clear(keys);
        let Some(o) = source.as_object().filter(|o| !o.is_empty()) else {
            keys.append(&empty(none));
            return;
        };
        for (k, v) in o {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("key-row");
            if st.app.key.as_deref() == Some(k.as_str()) {
                row.add_css_class("selected");
            }
            row.append(&cell(&span(color::PROP, k), 180));
            let val = markup_label(&value_markup(v, 80));
            val.set_ellipsize(gtk::pango::EllipsizeMode::End);
            val.set_hexpand(true);
            row.append(&val);
            let click = gtk::GestureClick::new();
            let (m, key, text) = (self.me.clone(), k.clone(), v.to_string());
            let editor = (st.app.pane == Pane::Shared).then(|| self.editor.clone());
            click.connect_released(move |_, _, _, _| {
                if let Some(e) = &editor {
                    e.set_text(&text);
                }
                let key = key.clone();
                with(&m, move |st| {
                    st.app.key = Some(key);
                    st.dirty |= dirty::APP;
                })
            });
            row.add_controller(click);
            keys.append(&row);
        }
    }

    fn draw_shared(&self, st: &State) {
        let shared = &st.state["shared"];
        self.draw_keys(st, &self.shared_keys, shared, "No shared values yet.");
        self.shared_prompt.set_text(&match &st.app.key {
            Some(k) => format!("{k} — or a new key:"),
            None => "Select a key, or type a new one:".into(),
        });
        super::clear(&self.shared_current);
        if let Some(k) = &st.app.key {
            self.shared_current.append(&section(&format!("Current value of {k}")));
            self.shared_current.append(&json_block(&shared[k.as_str()], 300));
        }
    }

    fn draw_desktop(&self, st: &State) {
        let desktop = &st.state["desktop"];
        self.draw_keys(st, &self.desktop_keys, desktop, "No desktop topics.");
        super::clear(&self.desktop_value);
        match &st.app.key {
            Some(k) => {
                self.desktop_value.append(&section(k));
                self.desktop_value.append(&json_block(&desktop[k.as_str()], 600));
            }
            None => self
                .desktop_value
                .append(&empty("Topics the desktop modules publish; select one.")),
        }
    }

    fn draw_windows(&self, st: &State) {
        super::clear(&self.windows);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("net-header");
        for (t, w) in [("Surface", 110), ("Layer", 70), ("Anchors", 150), ("Size", 100), ("Margin", 130), ("Flags", 110)] {
            let l = gtk::Label::new(Some(t));
            l.set_xalign(0.0);
            l.set_size_request(w, -1);
            header.append(&l);
        }
        self.windows.append(&header);
        let names = st.surfaces();
        for w in st.overview["windows"].as_array().into_iter().flatten() {
            let slot = w["slot"].as_u64().unwrap_or(0) as usize;
            let name = names.get(slot).cloned().unwrap_or_else(|| format!("#{slot}"));
            let anchors: Vec<&str> = ["top", "right", "bottom", "left"]
                .into_iter()
                .enumerate()
                .filter(|(i, _)| w["anchors"][*i] == true)
                .map(|(_, a)| a)
                .collect();
            let flags: Vec<&str> = ["overlay", "keyboard"].into_iter().filter(|f| w[*f] == true).collect();
            let popup = w["popup"].as_u64();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("win-row");
            let title = match popup {
                Some(p) => format!("{name} popup #{p}"),
                None => name.clone(),
            };
            row.append(&cell(&span(color::PROP, &title), 110));
            row.append(&cell(&span(color::TEXT, w["layer"].as_str().unwrap_or("")), 70));
            row.append(&cell(&span(color::TEXT, &anchors.join(" ")), 150));
            row.append(&cell(
                &span(color::TEXT, &format!("{} × {}", length(&w["size"][0]), length(&w["size"][1]))),
                100,
            ));
            let margin = (0..4)
                .map(|i| w["margin"][i].as_f64().unwrap_or(0.0).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            row.append(&cell(&span(color::TEXT, &margin), 130));
            row.append(&cell(&span(color::MUTED, &flags.join(" ")), 110));
            if popup.is_none() {
                let b = super::chip("◉ Capture", false, None);
                b.set_valign(gtk::Align::Center);
                let m = self.me.clone();
                b.connect_clicked(move |_| {
                    let name = name.clone();
                    with(&m, move |st| {
                        st.send(Cmd::Shot(name.clone()));
                        st.status = Some((format!("capturing {name}…"), false));
                        st.dirty |= dirty::TOP;
                    })
                });
                row.append(&b);
            }
            self.windows.append(&row);
        }
        super::clear(&self.shot);
        if let Some((surface, path)) = &st.app.shot {
            self.shot.append(&section(&format!("Capture of {surface}: {path}")));
            let pic = gtk::Picture::for_filename(path);
            pic.set_content_fit(gtk::ContentFit::ScaleDown);
            pic.set_halign(gtk::Align::Start);
            pic.set_size_request(-1, 480);
            pic.add_css_class("kv");
            self.shot.append(&pic);
        }
    }

    fn draw_plugins(&self, st: &State) {
        super::clear(&self.plugins);
        self.plugins
            .append(&section("Plugins: services the project ships; the runner restarts them"));
        let list = st.overview["plugins"].as_array().filter(|l| !l.is_empty());
        let Some(list) = list else {
            self.plugins.append(&empty("No plugins."));
            return;
        };
        for p in list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("win-row");
            let pid = p["pid"].as_u64();
            let dot = gtk::Label::new(Some("●"));
            dot.set_css_classes(&["pid", if pid.is_some() { "ok" } else { "error" }]);
            row.append(&dot);
            row.append(&cell(&span(color::PROP, p["name"].as_str().unwrap_or("")), 140));
            let state = match pid {
                Some(pid) => format!("pid {pid}"),
                None => "stopped".into(),
            };
            row.append(&cell(&span(color::TEXT, &state), 110));
            row.append(&cell(&span(color::MUTED, &format!("{} starts", p["starts"])), 90));
            if let Some(e) = p["lastExit"].as_str() {
                row.append(&markup_label(&span(color::MUTED, &format!("last exit: {e}"))));
            }
            self.plugins.append(&row);
        }
    }
}

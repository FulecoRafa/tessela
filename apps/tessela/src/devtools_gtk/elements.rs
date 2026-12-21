//! Elements: the live tree of each surface, and the selected node.
//!
//! Hovering a row outlines its node in the shell; without a hover, the
//! selection stays outlined. Pick mode hands the next click in the shell to
//! devtools: the node under the pointer is revealed while moving, selected
//! on click.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};

use super::{
    Bound, Dt, State, Tab, color, dirty, json_markup, markup_label, section, span, with,
};
use crate::devtools_link::Cmd;
use crate::devtools_model::{self as model, Row, find, path_to};

#[derive(Default)]
pub(super) struct Elements {
    pub surface: Option<String>,
    expanded: HashSet<(String, u64)>,
    /// Nodes seen before: only new ones get expanded by default.
    seen: HashSet<(String, u64)>,
    pub selected: Option<(String, u64)>,
    pub hovered: Option<(String, u64)>,
    /// Last drawn bounds seen per node.
    pub bounds: HashMap<(String, u64), Value>,
    pub picking: bool,
    /// The rows shown, of `shown`.
    rows: Vec<Row>,
    shown: Option<String>,
    search: String,
    /// Scroll to the selection on the next rebuild.
    reveal: bool,
    /// The row to scroll to, once.
    scroll_to: Option<usize>,
}

impl Elements {
    pub fn saw_tree(&mut self, surface: &str, tree: &Value) {
        model::saw_tree(&mut self.seen, &mut self.expanded, surface, tree);
    }
}

impl State {
    fn tree_surface(&self) -> Option<String> {
        let surfaces = self.surfaces();
        match &self.el.surface {
            Some(s) if surfaces.contains(s) => Some(s.clone()),
            _ => surfaces.first().cloned(),
        }
    }

    /// Flattens the shown tree into rows.
    pub(super) fn el_rebuild_rows(&mut self) {
        let surface = self.tree_surface();
        // Open the way to the selection (its tree may arrive after it).
        if self.el.reveal
            && let Some((s, id)) = self.el.selected.clone()
            && let Some(tree) = self.trees.get(&s)
        {
            let mut path = vec![];
            path_to(tree, id, &mut path);
            path.pop();
            for p in path {
                self.el.expanded.insert((s.clone(), p));
            }
        }
        let q = self.el.search.to_lowercase();
        self.el.rows = match surface.as_ref().and_then(|s| Some((s, self.trees.get(s)?))) {
            Some((s, tree)) => model::rows(tree, s, &q, &mut self.el.expanded),
            None => vec![],
        };
        self.el.shown = surface;
        self.el.scroll_to = None;
        if self.el.reveal
            && let Some(i) = self
                .el
                .selected
                .as_ref()
                .filter(|(s, _)| Some(s) == self.el.shown.as_ref())
                .and_then(|(_, id)| self.el.rows.iter().position(|r| r.id == *id))
        {
            self.el.reveal = false;
            self.el.scroll_to = Some(i);
        }
    }

    /// Selects the next search match after the selection.
    fn next_match(&mut self) {
        self.el_rebuild_rows();
        let Some(surface) = self.el.shown.clone() else {
            return;
        };
        let at = self
            .el
            .selected
            .as_ref()
            .and_then(|(_, id)| self.el.rows.iter().position(|r| r.id == *id));
        let n = self.el.rows.len();
        let start = at.map_or(0, |a| a + 1);
        let next = (0..n)
            .map(|i| (start + i) % n)
            .find(|i| self.el.rows.get(*i).is_some_and(|r| r.matched));
        if let Some(i) = next {
            let id = self.el.rows[i].id;
            self.select(Some((surface, id)));
        }
    }

    pub(super) fn select(&mut self, node: Option<(String, u64)>) {
        if let Some((s, _)) = &node {
            self.el.surface = Some(s.clone());
            self.el.reveal = true;
        }
        self.el.selected = node.clone();
        self.send(Cmd::Node(node));
        self.sync_outline();
        self.dirty |= dirty::TREE | dirty::NODE;
    }

    /// Hover wins over the selection.
    pub(super) fn sync_outline(&mut self) {
        // Only nodes that still exist: a closed panel takes its nodes along.
        let exists =
            |n: &(String, u64)| self.trees.get(&n.0).is_some_and(|t| find(t, n.1).is_some());
        let target = self
            .el
            .hovered
            .clone()
            .filter(exists)
            .or(self.el.selected.clone().filter(exists));
        self.outline(target);
    }

    /// A record from the `picks` channel.
    pub(super) fn picked(&mut self, r: &Value) {
        let surface = r["surface"].as_str().unwrap_or("").to_string();
        let done = r["done"] == true;
        if done {
            self.el.picking = false;
            self.dirty |= dirty::TREE;
        }
        match r["id"].as_u64() {
            Some(id) => {
                // The renderer already outlines it.
                self.outlined = Some((surface.clone(), id));
                self.el.hovered = None;
                self.select(Some((surface, id)));
                if done {
                    self.set_tab(Tab::Elements);
                }
            }
            None => self.sync_outline(),
        }
    }

    fn toggle_pick(&mut self) {
        self.el.picking = !self.el.picking;
        self.act("pick", json!({ "op": "pick", "on": self.el.picking }));
        if !self.el.picking {
            self.sync_outline();
        }
        self.dirty |= dirty::TREE;
    }

    fn row_key(&self, pos: usize) -> Option<(String, u64)> {
        Some((self.el.shown.clone()?, self.el.rows.get(pos)?.id))
    }
}

pub(super) struct View {
    pub root: gtk::Paned,
    me: Weak<Dt>,
    pick: gtk::Button,
    chips: gtk::Box,
    empty: gtk::Label,
    scroller: gtk::ScrolledWindow,
    list: gtk::ListView,
    model: gtk::StringList,
    ids: RefCell<Vec<u64>>,
    bound: Bound,
    head: gtk::Box,
    handlers: gtk::Box,
    handler_rows: gtk::Box,
    payload: gtk::Entry,
    body: gtk::Box,
    /// What the node panel shows, to rebuild it only on change.
    showing: RefCell<String>,
}

impl View {
    pub fn new(me: &Weak<Dt>) -> Self {
        // Toolbar: pick, surfaces, search.
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        toolbar.add_css_class("toolbar");
        let pick = super::chip("⌖ Pick", false, None);
        pick.set_valign(gtk::Align::Center);
        pick.set_tooltip_text(Some("Click a node in the shell to select it"));
        let m = me.clone();
        pick.connect_clicked(move |_| with(&m, State::toggle_pick));
        toolbar.append(&pick);
        toolbar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chips.set_valign(gtk::Align::Center);
        toolbar.append(&chips);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        toolbar.append(&spacer);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Find by kind, prop or text"));
        search.set_size_request(220, -1);
        search.set_valign(gtk::Align::Center);
        let m = me.clone();
        search.connect_search_changed(move |e| {
            let q = e.text().to_string();
            with(&m, move |st| {
                st.el.search = q;
                st.dirty |= dirty::TREE;
            });
        });
        let m = me.clone();
        search.connect_activate(move |_| with(&m, State::next_match));
        toolbar.append(&search);

        // The tree.
        let model = gtk::StringList::new(&[]);
        let bound = Bound::default();
        let factory = gtk::SignalListItemFactory::new();
        let (m, b) = (me.clone(), bound.clone());
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            b.add(item);
            item.set_child(Some(&tree_row(&m, item)));
        });
        let m = me.clone();
        factory.connect_bind(move |_, item| {
            let (Some(item), Some(dt)) = (item.downcast_ref::<gtk::ListItem>(), m.upgrade())
            else {
                return;
            };
            bind_row(&dt.st.borrow(), item, item.position() as usize);
        });
        let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model.clone()))), Some(factory));
        list.add_css_class("mono");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&list));
        scroller.set_vexpand(true);
        let leave = gtk::EventControllerMotion::new();
        let m = me.clone();
        leave.connect_leave(move |_| {
            with(&m, move |st| {
                if st.el.hovered.take().is_some() {
                    st.sync_outline();
                }
            })
        });
        scroller.add_controller(leave);
        let empty = gtk::Label::new(Some("No surfaces yet."));
        empty.add_css_class("empty");
        empty.set_xalign(0.0);
        let tree = gtk::Box::new(gtk::Orientation::Vertical, 0);
        tree.append(&toolbar);
        tree.append(&empty);
        tree.append(&scroller);

        // The node panel.
        let head = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let payload = gtk::Entry::new();
        payload.set_placeholder_text(Some("payload JSON (optional)"));
        payload.add_css_class("mono");
        payload.set_margin_start(8);
        payload.set_margin_end(8);
        payload.set_margin_top(4);
        let handler_rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let handlers = gtk::Box::new(gtk::Orientation::Vertical, 0);
        handlers.append(&section("Handlers"));
        handlers.append(&payload);
        handlers.append(&handler_rows);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let node = gtk::Box::new(gtk::Orientation::Vertical, 0);
        node.add_css_class("mono");
        node.append(&head);
        node.append(&handlers);
        node.append(&body);
        let node_scroll = gtk::ScrolledWindow::new();
        node_scroll.set_child(Some(&node));
        node_scroll.add_css_class("panel");
        node_scroll.set_hscrollbar_policy(gtk::PolicyType::Never);

        let root = gtk::Paned::new(gtk::Orientation::Horizontal);
        root.set_start_child(Some(&tree));
        root.set_end_child(Some(&node_scroll));
        root.set_position(740);
        root.set_shrink_start_child(false);
        root.set_shrink_end_child(false);
        Self {
            root,
            me: me.clone(),
            pick,
            chips,
            empty,
            scroller,
            list,
            model,
            ids: RefCell::default(),
            bound,
            head,
            handlers,
            handler_rows,
            payload,
            body,
            showing: RefCell::default(),
        }
    }

    pub fn draw_tree(&self, st: &State) {
        if st.el.picking {
            self.pick.add_css_class("on");
        } else {
            self.pick.remove_css_class("on");
        }
        // Surface chips.
        super::clear(&self.chips);
        let open: HashSet<usize> = st.overview["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| w["slot"].as_u64().map(|s| s as usize))
            .collect();
        for (i, name) in st.surfaces().into_iter().enumerate() {
            let on = st.el.shown.as_deref() == Some(name.as_str());
            let label = if open.contains(&i) {
                name.clone()
            } else {
                format!("{name} (hidden)")
            };
            let b = super::chip(&label, on, None);
            let m = self.me.clone();
            b.connect_clicked(move |_| {
                let n = name.clone();
                with(&m, move |st| {
                    st.el.surface = Some(n);
                    st.dirty |= dirty::TREE;
                })
            });
            self.chips.append(&b);
        }
        self.empty.set_visible(st.el.shown.is_none());
        self.scroller.set_visible(st.el.shown.is_some());
        // Rows: new ids spliced in, the rest bound again.
        let ids: Vec<u64> = st.el.rows.iter().map(|r| r.id).collect();
        let surface_changed = self.list.widget_name() != st.el.shown.clone().unwrap_or_default();
        if surface_changed {
            self.list
                .set_widget_name(&st.el.shown.clone().unwrap_or_default());
            let n = self.model.n_items();
            self.model.splice(0, n, &[]);
            self.ids.borrow_mut().clear();
        }
        super::sync_ids(&self.model, &mut self.ids.borrow_mut(), &ids);
        self.bound.each(|item, pos| bind_row(st, item, pos));
        if let Some(i) = st.el.scroll_to {
            self.list
                .scroll_to(i as u32, gtk::ListScrollFlags::NONE, None);
        }
    }

    pub fn draw_node(&self, st: &State) {
        let node = st
            .el
            .selected
            .as_ref()
            .map(|(s, id)| (s, *id, st.trees.get(s).and_then(|t| find(t, *id))));
        let bounds = st.el.selected.as_ref().and_then(|k| st.el.bounds.get(k));
        let key = format!("{:?} {:?} {:?}", st.el.selected, node.map(|n| n.2), bounds);
        if *self.showing.borrow() == key {
            return;
        }
        *self.showing.borrow_mut() = key;
        super::clear(&self.head);
        super::clear(&self.handler_rows);
        super::clear(&self.body);
        let Some((surface, id, node)) = node else {
            self.handlers.set_visible(false);
            let l = gtk::Label::new(Some(
                "Select a node, or use ⌖ Pick and click something in the shell.",
            ));
            l.add_css_class("empty");
            l.set_xalign(0.0);
            l.set_wrap(true);
            self.head.append(&l);
            return;
        };
        let Some(node) = node else {
            self.handlers.set_visible(false);
            let l = gtk::Label::new(Some(&format!("#{id} is gone from {surface}.")));
            l.add_css_class("empty");
            l.set_xalign(0.0);
            self.head.append(&l);
            return;
        };
        let surface = surface.clone();

        // Kind, id, key, surface.
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title.set_margin_start(8);
        title.set_margin_end(8);
        title.set_margin_top(8);
        title.set_margin_bottom(4);
        let mut t = format!(
            "<span size=\"large\">{}</span> {}",
            span(color::KIND, node["kind"].as_str().unwrap_or("?")),
            span(color::MUTED, &format!("#{id}"))
        );
        if let Some(k) = node["key"].as_str() {
            t += &format!(" {}", span(color::STRING, &format!("key={k:?}")));
        }
        title.append(&markup_label(&t));
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        title.append(&spacer);
        title.append(&markup_label(&span(color::FAINT, &surface)));
        self.head.append(&title);

        // Breadcrumb from the root: links to each ancestor.
        let mut path = vec![];
        if let Some(tree) = st.trees.get(&surface) {
            path_to(tree, id, &mut path);
        }
        let crumbs: Vec<String> = path
            .iter()
            .map(|pid| {
                let k = st
                    .trees
                    .get(&surface)
                    .and_then(|tr| find(tr, *pid))
                    .and_then(|n| n["kind"].as_str())
                    .unwrap_or("?");
                if *pid == id {
                    span(color::TEXT, k)
                } else {
                    format!(
                        "<a href=\"{pid}\">{}</a>",
                        glib::markup_escape_text(k)
                    )
                }
            })
            .collect();
        let crumbs = markup_label(&crumbs.join(&span(color::FAINT, " › ")));
        crumbs.set_wrap(true);
        crumbs.set_margin_start(8);
        crumbs.set_margin_end(8);
        crumbs.set_margin_bottom(4);
        let (m, s) = (self.me.clone(), surface.clone());
        crumbs.connect_activate_link(move |_, uri| {
            if let Ok(pid) = uri.parse::<u64>() {
                let s = s.clone();
                with(&m, move |st| st.select(Some((s, pid))));
            }
            glib::Propagation::Stop
        });
        self.head.append(&crumbs);

        // Handlers, each with Invoke.
        let props = node["props"].as_object().cloned().unwrap_or_default();
        let mut any = false;
        for (prop, label) in props.iter().filter(|(k, _)| k.starts_with("on_")) {
            any = true;
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_margin_start(8);
            row.set_margin_end(8);
            row.set_margin_top(2);
            let name = markup_label(&span(color::PROP, prop));
            name.set_size_request(130, -1);
            row.append(&name);
            let what = markup_label(&span(color::MUTED, label.as_str().unwrap_or("")));
            what.set_hexpand(true);
            what.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&what);
            let invoke = gtk::Button::with_label("▶ Invoke");
            invoke.add_css_class("chip");
            let (m, s, p, payload) = (
                self.me.clone(),
                surface.clone(),
                prop.clone(),
                self.payload.clone(),
            );
            invoke.connect_clicked(move |_| {
                let text = payload.text().trim().to_string();
                let (s, p) = (s.clone(), p.clone());
                with(&m, move |st| {
                    let mut req = json!({ "op": "click", "surface": s, "id": id, "prop": p });
                    if !text.is_empty() {
                        match serde_json::from_str::<Value>(&text) {
                            Ok(v) => req["payload"] = v,
                            Err(e) => {
                                st.status = Some((format!("payload is not JSON: {e}"), true));
                                st.dirty |= dirty::TOP;
                                return;
                            }
                        }
                    }
                    st.act("invoke", req);
                })
            });
            row.append(&invoke);
            self.handler_rows.append(&row);
        }
        self.handlers.set_visible(any);

        // Props.
        self.body.append(&section("Props"));
        for (k, v) in props.iter().filter(|(k, _)| !k.starts_with("on_")) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.set_margin_start(8);
            row.set_margin_end(8);
            row.set_margin_top(2);
            let name = markup_label(&span(color::PROP, k));
            name.set_size_request(130, -1);
            name.set_valign(gtk::Align::Start);
            row.append(&name);
            let long = matches!(v, Value::Object(_) | Value::Array(_));
            let value = markup_label(&if long {
                json_markup(v, 40)
            } else {
                super::value_markup(v, 400)
            });
            value.set_selectable(true);
            value.set_wrap(!long);
            value.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            value.set_hexpand(true);
            row.append(&value);
            self.body.append(&row);
        }

        // Layout.
        self.body.append(&section("Layout"));
        let b = match bounds.and_then(model::bounds_text) {
            Some(b) => span(color::TEXT, &b),
            None => span(
                color::FAINT,
                "not drawn (closed popup, hidden surface) or not measured yet",
            ),
        };
        let l = markup_label(&b);
        l.set_margin_start(8);
        l.set_margin_top(4);
        l.set_wrap(true);
        self.body.append(&l);
        let l = markup_label(&span(
            color::MUTED,
            &format!("{} children", node["childCount"]),
        ));
        l.set_margin_start(8);
        l.set_margin_top(4);
        l.set_margin_bottom(8);
        self.body.append(&l);
    }
}

/// A row's widgets: an arrow that expands, the line. Hover outlines, a
/// click selects.
fn tree_row(me: &Weak<Dt>, item: &gtk::ListItem) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("tree-row");
    let arrow = gtk::Label::new(None);
    arrow.set_width_chars(2);
    arrow.add_css_class("muted");
    row.append(&arrow);
    let line = gtk::Label::new(None);
    line.set_xalign(0.0);
    line.set_hexpand(true);
    row.append(&line);
    let pos = {
        let item = item.downgrade();
        move || {
            item.upgrade()
                .map(|i| i.position())
                .filter(|p| *p != gtk::INVALID_LIST_POSITION)
                .map(|p| p as usize)
        }
    };
    let pos = Rc::new(pos);

    let toggle = gtk::GestureClick::new();
    let (m, p) = (me.clone(), pos.clone());
    toggle.connect_pressed(move |g, _, _, _| {
        g.set_state(gtk::EventSequenceState::Claimed);
        let Some(i) = p() else { return };
        with(&m, move |st| {
            if let Some(k) = st.row_key(i)
                && !st.el.expanded.remove(&k)
            {
                st.el.expanded.insert(k);
            }
            st.dirty |= dirty::TREE;
        });
    });
    arrow.add_controller(toggle);

    let click = gtk::GestureClick::new();
    let (m, p) = (me.clone(), pos.clone());
    click.connect_released(move |_, _, _, _| {
        let Some(i) = p() else { return };
        with(&m, move |st| {
            let k = st.row_key(i);
            st.select(k);
        });
    });
    row.add_controller(click);

    let hover = gtk::EventControllerMotion::new();
    let (m, p) = (me.clone(), pos);
    hover.connect_enter(move |_, _, _| {
        let Some(i) = p() else { return };
        with(&m, move |st| {
            let k = st.row_key(i);
            if k.is_some() && st.el.hovered != k {
                st.el.hovered = k;
                st.sync_outline();
            }
        });
    });
    row.add_controller(hover);
    row
}

fn bind_row(st: &State, item: &gtk::ListItem, pos: usize) {
    let (Some(row), Some(r)) = (
        item.child().and_downcast::<gtk::Box>(),
        st.el.rows.get(pos),
    ) else {
        return;
    };
    let (Some(arrow), Some(line)) = (
        row.first_child().and_downcast::<gtk::Label>(),
        row.last_child().and_downcast::<gtk::Label>(),
    ) else {
        return;
    };
    arrow.set_text(if r.children == 0 {
        " "
    } else if r.expanded {
        "▾"
    } else {
        "▸"
    });
    arrow.set_margin_start(6 + r.depth as i32 * 14);
    let attr = |k: &str, v: &Value| {
        format!(
            "{}{}{}",
            span(color::PROP, k),
            span(color::MUTED, "="),
            super::value_markup(v, 48)
        )
    };
    let mut m = vec![span(color::KIND, &r.kind)];
    if let Some(k) = &r.key {
        m.push(attr("key", &Value::String(k.clone())));
    }
    for (k, v) in &r.summary {
        m.push(attr(k, v));
    }
    for h in &r.handlers {
        m.push(format!(
            "<span background=\"{}\" foreground=\"{}\" size=\"small\"> {} </span>",
            color::RAISED,
            color::MUTED,
            glib::markup_escape_text(h)
        ));
    }
    if r.children > 0 && !r.expanded {
        m.push(span(color::FAINT, &format!("… {}", r.children)));
    }
    m.push(span(color::FAINT, &format!("#{}", r.id)));
    line.set_markup(&m.join(" "));
    let me = st.el.shown.clone().map(|s| (s, r.id));
    row.set_css_classes(&["tree-row"]);
    if me.is_some() && st.el.selected == me {
        row.add_css_class("selected");
    }
    if r.matched {
        row.add_css_class("matched");
    }
}

//! Network: everything that crosses the sandbox. Module calls (guest →
//! module), deliveries (module → guest: signal values, callbacks, finished
//! resources) and events (user → guest), with size and time. The GPUI
//! window's `devtools_ui::network`, in GTK.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Weak;

use gtk::prelude::*;
use serde_json::Value;

use super::{Bound, Dt, Rec, State, color, dirty, json_markup, markup_label, section, span, with};

const KINDS: [&str; 5] = ["call", "signal", "callback", "finished", "event"];
/// Width of the duration bar, in pixels.
const BAR: f64 = 90.0;

#[derive(Default)]
pub(super) struct Network {
    hidden: HashSet<&'static str>,
    selected: Option<u64>,
    /// Records up to this one are cleared.
    cleared: u64,
    filter: String,
    /// Records that pass the filters, by seq.
    shown: Vec<u64>,
    /// The longest call shown, for the bars.
    max_ms: f64,
    /// Their size, summed.
    bytes: usize,
}

impl State {
    pub(super) fn net_filter(&mut self) {
        let q = self.net.filter.to_lowercase();
        let n = &self.net;
        let (mut shown, mut bytes, mut max_ms) = (vec![], 0, 1.0f64);
        for r in self.network.iter().filter(|r| r.seq > n.cleared) {
            let (kind, _, size, ms, _) = summarize(r);
            if n.hidden.contains(kind) || !(q.is_empty() || r.v.to_string().to_lowercase().contains(&q)) {
                continue;
            }
            shown.push(r.seq);
            bytes += size;
            max_ms = max_ms.max(ms);
        }
        self.net.shown = shown;
        self.net.bytes = bytes;
        self.net.max_ms = max_ms;
    }

    /// After a history the network list is sorted by time, not by seq, so
    /// this looks it up.
    fn net_record(&self, seq: u64) -> Option<&Rec> {
        self.network.iter().find(|r| r.seq == seq)
    }
}

/// One row: (kind, name, bytes, ms, error).
fn summarize(r: &Rec) -> (&'static str, String, usize, f64, Option<String>) {
    let v = &r.v;
    let ms = v["ms"].as_f64().unwrap_or(0.0);
    let err = |e: &Value| e.as_str().map(String::from);
    match r.channel {
        "calls" => (
            "call",
            // `service.subscribe audio/state`: what was asked, in short.
            match &v["args"] {
                Value::Object(a) if !a.is_empty() => {
                    let text = |x: &Value| x.as_str().map(String::from).unwrap_or_else(|| x.to_string());
                    // Service paths read as `service/path`; other args in key order.
                    let what = match (a.get("service"), a.get("path")) {
                        (Some(s), Some(p)) => format!("{}/{}", text(s), text(p)),
                        _ => a.values().map(text).collect::<Vec<_>>().join(" "),
                    };
                    format!("{} {what}", v["call"].as_str().unwrap_or(""))
                }
                _ => v["call"].as_str().unwrap_or("").to_string(),
            },
            v["args"].to_string().len() + v["result"].to_string().len(),
            ms,
            (v["ok"] == false).then(|| v["result"].as_str().unwrap_or("error").to_string()),
        ),
        "events" => (
            "event",
            v["handler"].as_str().unwrap_or("").to_string(),
            if v["payload"].is_null() { 0 } else { v["payload"].to_string().len() },
            ms,
            err(&v["error"]),
        ),
        _ => {
            let d = &v["detail"];
            let (kind, name, bytes) = match v["kind"].as_str().unwrap_or("") {
                "signal" => (
                    "signal",
                    d["from"].as_str().map(String::from).unwrap_or_else(|| format!("signal #{}", d["sig"])),
                    d["bytes"].as_u64().unwrap_or(0) as usize,
                ),
                "callback" => ("callback", format!("fn#{}", d["fn"]), d["value"].to_string().len()),
                _ => (
                    "finished",
                    format!("{} {}", d["module"].as_str().unwrap_or(""), d["key"].as_str().unwrap_or("")),
                    0,
                ),
            };
            (kind, name, bytes, ms, err(&v["error"]))
        }
    }
}

fn size(bytes: usize) -> String {
    if bytes >= 1024 {
        format!("{:.1} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn tint(kind: &str) -> &'static str {
    match kind {
        "call" => "call",
        "event" => "event",
        "signal" => "signal",
        _ => "other",
    }
}

pub(super) struct View {
    pub root: gtk::Paned,
    me: Weak<Dt>,
    kinds: gtk::Box,
    count: gtk::Label,
    empty: gtk::Label,
    scroller: gtk::ScrolledWindow,
    list: gtk::ListView,
    model: gtk::StringList,
    ids: RefCell<Vec<u64>>,
    bound: Bound,
    detail: gtk::Box,
}

/// Column widths: time, surface, type, (name), size, ms, duration.
const COLUMNS: [i32; 6] = [64, 70, 64, 64, 60, BAR as i32];

impl View {
    pub fn new(me: &Weak<Dt>) -> Self {
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        toolbar.add_css_class("toolbar");
        let clear = super::chip("⊘ Clear", false, None);
        clear.set_valign(gtk::Align::Center);
        let m = me.clone();
        clear.connect_clicked(move |_| {
            with(&m, move |st| {
                st.net.cleared = st.seq;
                st.net.selected = None;
                st.dirty |= dirty::NET;
            })
        });
        toolbar.append(&clear);
        let filter = gtk::SearchEntry::new();
        filter.set_placeholder_text(Some("Filter by name, surface or payload"));
        filter.set_size_request(200, -1);
        filter.set_valign(gtk::Align::Center);
        let m = me.clone();
        filter.connect_search_changed(move |e| {
            let q = e.text().to_string();
            with(&m, move |st| {
                st.net.filter = q;
                st.dirty |= dirty::NET;
            })
        });
        toolbar.append(&filter);
        let kinds = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        kinds.set_valign(gtk::Align::Center);
        toolbar.append(&kinds);
        let count = gtk::Label::new(None);
        count.add_css_class("muted");
        count.set_hexpand(true);
        count.set_xalign(1.0);
        toolbar.append(&count);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header.add_css_class("net-header");
        for (i, title) in ["Time", "Surface", "Type", "Name", "Size", "ms", "Duration"].into_iter().enumerate() {
            let l = gtk::Label::new(Some(title));
            l.set_xalign(0.0);
            match i {
                3 => l.set_hexpand(true),
                _ => l.set_size_request(COLUMNS[if i > 3 { i - 1 } else { i }], -1),
            }
            header.append(&l);
        }

        let model = gtk::StringList::new(&[]);
        let bound = Bound::default();
        let factory = gtk::SignalListItemFactory::new();
        let (b, m) = (bound.clone(), me.clone());
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            b.add(item);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("net-row");
            for i in 0..6 {
                let l = gtk::Label::new(None);
                l.set_xalign(0.0);
                match i {
                    3 => {
                        l.set_hexpand(true);
                        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    }
                    _ => {
                        l.set_size_request(COLUMNS[if i > 3 { i - 1 } else { i }], -1);
                        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    }
                }
                row.append(&l);
            }
            let track = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            track.add_css_class("bar-track");
            track.set_size_request(BAR as i32, 8);
            track.set_valign(gtk::Align::Center);
            let fill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            fill.add_css_class("bar-fill");
            track.append(&fill);
            row.append(&track);
            // A click selects the row, a second one lets it go.
            let click = gtk::GestureClick::new();
            let (m, it) = (m.clone(), item.downgrade());
            click.connect_released(move |_, _, _, _| {
                let Some(seq) = it
                    .upgrade()
                    .and_then(|i| i.item())
                    .and_downcast::<gtk::StringObject>()
                    .and_then(|s| s.string().parse::<u64>().ok())
                else {
                    return;
                };
                with(&m, move |st| {
                    st.net.selected = if st.net.selected == Some(seq) { None } else { Some(seq) };
                    st.dirty |= dirty::NET;
                })
            });
            row.add_controller(click);
            item.set_child(Some(&row));
        });
        let m = me.clone();
        factory.connect_bind(move |_, item| {
            let (Some(item), Some(dt)) = (item.downcast_ref::<gtk::ListItem>(), m.upgrade()) else {
                return;
            };
            bind_row(&dt.st.borrow(), item);
        });
        let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model.clone()))), Some(factory));
        list.add_css_class("mono");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&list));
        scroller.set_vexpand(true);
        let empty = gtk::Label::new(Some("Nothing crossed the sandbox yet."));
        empty.add_css_class("empty");
        empty.set_xalign(0.0);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left.append(&toolbar);
        left.append(&header);
        left.append(&empty);
        left.append(&scroller);

        let detail = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail.add_css_class("mono");
        let right = gtk::ScrolledWindow::new();
        right.add_css_class("panel");
        right.set_child(Some(&detail));
        right.set_hscrollbar_policy(gtk::PolicyType::Never);

        let root = gtk::Paned::new(gtk::Orientation::Horizontal);
        root.set_start_child(Some(&left));
        root.set_end_child(Some(&right));
        root.set_resize_start_child(true);
        root.set_shrink_start_child(false);
        root.set_shrink_end_child(false);
        root.set_position(760);
        Self {
            root,
            me: me.clone(),
            kinds,
            count,
            empty,
            scroller,
            list,
            model,
            ids: RefCell::default(),
            bound,
            detail,
        }
    }

    pub fn draw(&self, st: &State) {
        super::clear(&self.kinds);
        for k in KINDS {
            let b = super::chip(k, !st.net.hidden.contains(k), None);
            let m = self.me.clone();
            b.connect_clicked(move |_| {
                with(&m, move |st| {
                    if !st.net.hidden.remove(k) {
                        st.net.hidden.insert(k);
                    }
                    st.dirty |= dirty::NET;
                })
            });
            self.kinds.append(&b);
        }
        self.count.set_text(&format!("{} requests · {}", st.net.shown.len(), size(st.net.bytes)));
        self.empty.set_visible(st.net.shown.is_empty());
        self.scroller.set_visible(!st.net.shown.is_empty());
        // Following the tail unless the user scrolled up or picked a row.
        let adj = self.scroller.vadjustment();
        let follow = st.net.selected.is_none() && adj.value() + adj.page_size() >= adj.upper() - 4.0;
        super::sync_ids(&self.model, &mut self.ids.borrow_mut(), &st.net.shown);
        self.bound.each(|item, _| bind_row(st, item));
        if follow && !st.net.shown.is_empty() {
            self.list.scroll_to(st.net.shown.len() as u32 - 1, gtk::ListScrollFlags::NONE, None);
        }
        self.draw_detail(st);
    }

    fn draw_detail(&self, st: &State) {
        super::clear(&self.detail);
        let Some(r) = st.net.selected.and_then(|s| st.net_record(s)) else {
            let l = gtk::Label::new(Some("Select a row to see its payload."));
            l.add_css_class("empty");
            l.set_xalign(0.0);
            self.detail.append(&l);
            return;
        };
        let (kind, name, bytes, ms, error) = summarize(r);
        let v = &r.v;
        self.detail.append(&section("General"));
        let general = gtk::Box::new(gtk::Orientation::Vertical, 2);
        general.add_css_class("kv");
        let kv = |k: &str, val: &str| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let key = markup_label(&span(color::MUTED, k));
            key.set_size_request(90, -1);
            row.append(&key);
            let val = markup_label(&span(color::TEXT, val));
            val.set_selectable(true);
            val.set_wrap(true);
            val.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            row.append(&val);
            general.append(&row);
        };
        kv("Name", &name);
        kv("Type", kind);
        kv("Surface", v["surface"].as_str().unwrap_or(""));
        kv("At", &format!("{:.3} s", v["t"].as_f64().unwrap_or(0.0)));
        kv("Duration", &format!("{ms:.3} ms"));
        kv("Size", &size(bytes));
        if let Some(e) = error {
            let l = markup_label(&span(color::ERROR, &format!("Error: {e}")));
            l.set_wrap(true);
            general.append(&l);
        }
        self.detail.append(&general);
        let parts: Vec<(&str, &Value)> = match r.channel {
            "calls" => vec![("Arguments", &v["args"]), ("Result", &v["result"])],
            "events" => vec![("Payload", &v["payload"])],
            _ => vec![("Detail", &v["detail"])],
        };
        for (title, val) in parts {
            self.detail.append(&section(title));
            let l = markup_label(&json_markup(val, 400));
            l.add_css_class("kv");
            l.set_selectable(true);
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            self.detail.append(&l);
        }
    }
}

fn bind_row(st: &State, item: &gtk::ListItem) {
    let Some(row) = item.child().and_downcast::<gtk::Box>() else {
        return;
    };
    let Some(r) = item
        .item()
        .and_downcast::<gtk::StringObject>()
        .and_then(|s| s.string().parse::<u64>().ok())
        .and_then(|seq| st.net_record(seq))
    else {
        return;
    };
    let children: Vec<gtk::Widget> = std::iter::successors(row.first_child(), |w| w.next_sibling()).collect();
    let labels: Vec<gtk::Label> = children.iter().filter_map(|w| w.clone().downcast::<gtk::Label>().ok()).collect();
    let [time, surface, kind_l, name_l, size_l, ms_l] = labels.as_slice() else {
        return;
    };
    let Some(fill) = children.last().and_then(|t| t.first_child()) else {
        return;
    };
    let (kind, name, bytes, ms, error) = summarize(r);
    let selected = st.net.selected == Some(r.seq);
    let mut classes = vec!["net-row"];
    if selected {
        classes.push("selected");
    } else if error.is_some() {
        classes.push("error");
    }
    row.set_css_classes(&classes);
    time.set_markup(&span(color::FAINT, &format!("{:>8.3}", r.v["t"].as_f64().unwrap_or(0.0))));
    surface.set_markup(&span(color::MUTED, r.v["surface"].as_str().unwrap_or("")));
    kind_l.set_text(kind);
    kind_l.set_css_classes(&["kind", tint(kind)]);
    name_l.set_markup(&span(if error.is_some() { color::ERROR } else { color::TEXT }, &name));
    size_l.set_markup(&span(color::MUTED, &size(bytes)));
    ms_l.set_markup(&span(color::MUTED, &format!("{ms:.2}")));
    let frac = (ms / st.net.max_ms).clamp(0.0, 1.0);
    fill.set_size_request((BAR * frac).max(1.0) as i32, 8);
    fill.set_css_classes(&["bar-fill", if ms > 16.0 { "slow" } else { tint(kind) }]);
}

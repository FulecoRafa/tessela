//! Console: guest `log(...)`, load errors and host log lines.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Weak;

use gtk::prelude::*;

use super::{Bound, Dt, Rec, State, color, dirty, span, with};
use crate::devtools_model::{LEVELS, level};

#[derive(Default)]
pub(super) struct Console {
    hidden: HashSet<&'static str>,
    /// Only this source (a surface name or "host").
    source: Option<String>,
    /// Records up to this one are cleared.
    cleared: u64,
    filter: String,
    /// Records that pass the filters, by seq.
    shown: Vec<u64>,
}

impl State {
    pub(super) fn con_filter(&mut self) {
        let q = self.con.filter.to_lowercase();
        let c = &self.con;
        let shown = self
            .console
            .iter()
            .filter(|r| r.seq > c.cleared)
            .filter(|r| !c.hidden.contains(level(&r.v)))
            .filter(|r| {
                c.source
                    .as_ref()
                    .is_none_or(|s| r.v["source"].as_str() == Some(s))
            })
            .filter(|r| q.is_empty() || r.v.to_string().to_lowercase().contains(&q))
            .map(|r| r.seq)
            .collect();
        self.con.shown = shown;
    }

    fn record(&self, seq: u64) -> Option<&Rec> {
        let i = self.console.binary_search_by_key(&seq, |r| r.seq).ok()?;
        self.console.get(i)
    }
}

pub(super) struct View {
    pub root: gtk::Box,
    me: Weak<Dt>,
    levels: gtk::Box,
    sources: gtk::Box,
    empty: gtk::Label,
    scroller: gtk::ScrolledWindow,
    list: gtk::ListView,
    model: gtk::StringList,
    ids: RefCell<Vec<u64>>,
    bound: Bound,
}

impl View {
    pub fn new(me: &Weak<Dt>) -> Self {
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        toolbar.add_css_class("toolbar");
        let clear = super::chip("⊘ Clear", false, None);
        clear.set_valign(gtk::Align::Center);
        let m = me.clone();
        clear.connect_clicked(move |_| {
            with(&m, move |st| {
                st.con.cleared = st.seq;
                st.dirty |= dirty::CONSOLE;
            })
        });
        toolbar.append(&clear);
        let filter = gtk::SearchEntry::new();
        filter.set_placeholder_text(Some("Filter"));
        filter.set_size_request(220, -1);
        filter.set_valign(gtk::Align::Center);
        let m = me.clone();
        filter.connect_search_changed(move |e| {
            let q = e.text().to_string();
            with(&m, move |st| {
                st.con.filter = q;
                st.dirty |= dirty::CONSOLE;
            })
        });
        toolbar.append(&filter);
        let levels = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        levels.set_valign(gtk::Align::Center);
        toolbar.append(&levels);
        toolbar.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        let sources = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        sources.set_valign(gtk::Align::Center);
        toolbar.append(&sources);

        let model = gtk::StringList::new(&[]);
        let bound = Bound::default();
        let factory = gtk::SignalListItemFactory::new();
        let b = bound.clone();
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            b.add(item);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("log-row");
            for _ in 0..5 {
                let l = gtk::Label::new(None);
                l.set_xalign(0.0);
                row.append(&l);
            }
            item.set_child(Some(&row));
        });
        let m = me.clone();
        factory.connect_bind(move |_, item| {
            let (Some(item), Some(dt)) = (item.downcast_ref::<gtk::ListItem>(), m.upgrade())
            else {
                return;
            };
            bind_row(&dt.st.borrow(), item);
        });
        let list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(model.clone()))),
            Some(factory),
        );
        list.add_css_class("mono");
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_child(Some(&list));
        scroller.set_vexpand(true);
        let empty = gtk::Label::new(Some("Nothing logged."));
        empty.add_css_class("empty");
        empty.set_xalign(0.0);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&toolbar);
        root.append(&empty);
        root.append(&scroller);
        Self {
            root,
            me: me.clone(),
            levels,
            sources,
            empty,
            scroller,
            list,
            model,
            ids: RefCell::default(),
            bound,
        }
    }

    pub fn draw(&self, st: &State) {
        // Level chips, with counts.
        super::clear(&self.levels);
        let mut counts = HashMap::new();
        for r in st.console.iter().filter(|r| r.seq > st.con.cleared) {
            *counts.entry(level(&r.v)).or_insert(0usize) += 1;
        }
        for l in LEVELS {
            let on = !st.con.hidden.contains(l);
            let tint = match l {
                "error" => "error",
                "warn" => "warn",
                _ => "accent",
            };
            let b = super::chip(&format!("{l} {}", counts.get(l).unwrap_or(&0)), on, Some(tint));
            let m = self.me.clone();
            b.connect_clicked(move |_| {
                with(&m, move |st| {
                    if !st.con.hidden.remove(l) {
                        st.con.hidden.insert(l);
                    }
                    st.dirty |= dirty::CONSOLE;
                })
            });
            self.levels.append(&b);
        }
        // Source chips.
        super::clear(&self.sources);
        let mut sources: Vec<String> = vec!["host".into()];
        sources.extend(st.surfaces());
        for s in std::iter::once(None).chain(sources.into_iter().map(Some)) {
            let on = st.con.source == s;
            let b = super::chip(s.as_deref().unwrap_or("all"), on, None);
            let m = self.me.clone();
            b.connect_clicked(move |_| {
                let s = s.clone();
                with(&m, move |st| {
                    st.con.source = s;
                    st.dirty |= dirty::CONSOLE;
                })
            });
            self.sources.append(&b);
        }
        self.empty.set_visible(st.con.shown.is_empty());
        self.scroller.set_visible(!st.con.shown.is_empty());
        // Following the tail unless the user scrolled up.
        let adj = self.scroller.vadjustment();
        let follow = adj.value() + adj.page_size() >= adj.upper() - 4.0;
        super::sync_ids(&self.model, &mut self.ids.borrow_mut(), &st.con.shown);
        self.bound.each(|item, _| bind_row(st, item));
        if follow && !st.con.shown.is_empty() {
            self.list.scroll_to(
                st.con.shown.len() as u32 - 1,
                gtk::ListScrollFlags::NONE,
                None,
            );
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
        .and_then(|seq| st.record(seq))
    else {
        return;
    };
    let labels: Vec<gtk::Label> = std::iter::successors(row.first_child(), |w| w.next_sibling())
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .collect();
    let [time, mark, source, text, at] = labels.as_slice() else {
        return;
    };
    let lvl = level(&r.v);
    let (fg, m) = match lvl {
        "error" => (color::ERROR, "✖"),
        "warn" => (color::WARN, "▲"),
        "info" => (color::TEXT, "ℹ"),
        "debug" => (color::MUTED, "·"),
        _ => (color::TEXT, " "),
    };
    row.set_css_classes(&["log-row", lvl]);
    time.set_markup(&span(
        color::FAINT,
        &format!("{:>8.3}", r.v["t"].as_f64().unwrap_or(0.0)),
    ));
    mark.set_markup(&span(fg, m));
    source.set_markup(&format!(
        "<span background=\"{}\" foreground=\"{}\" size=\"small\"> {} </span>",
        color::RAISED,
        color::MUTED,
        gtk::glib::markup_escape_text(r.v["source"].as_str().unwrap_or(""))
    ));
    text.set_markup(&span(
        fg,
        &r.v["text"].as_str().unwrap_or("").replace('\n', " ⏎ "),
    ));
    text.set_hexpand(true);
    text.set_ellipsize(gtk::pango::EllipsizeMode::End);
    match r.v["at"].as_str() {
        Some(a) => {
            at.set_markup(&span(color::ACCENT, a));
            at.set_visible(true);
        }
        None => at.set_visible(false),
    }
}

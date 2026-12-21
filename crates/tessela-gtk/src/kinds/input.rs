//! `Input` (styled): one line of text the guest owns (ADR 0025).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use serde_json::json;
use taffy::prelude::*;
use taffy::{Overflow, Point};
use tessela_view::styled;

use super::{Kind, Make, Made, Sync};
use crate::events;
use crate::props::{bool_of, f32_of, str_of};
use crate::style::Styles;

pub(crate) const KINDS: &[Kind] = &[Kind { names: &[styled::INPUT], make, sync, css: Some(css) }];

struct Part {
    entry: gtk::Entry,
    /// True while the guest's value is being set: no `on_change` for it.
    quiet: Rc<Cell<bool>>,
    /// Texts told to the guest that it has not answered yet (the echo rule).
    sent: Rc<RefCell<Vec<String>>>,
}

fn make(m: &Make) -> Made {
    let entry = gtk::Entry::new();
    entry.add_css_class("tessela");
    // Its width is the layout's (it grows); GTK's default asks for 150px.
    entry.set_width_chars(1);
    let quiet = Rc::new(Cell::new(false));
    let sent: Rc<RefCell<Vec<String>>> = Default::default();
    {
        let (ui, live, quiet, sent) = (m.slot.clone(), m.live.clone(), quiet.clone(), sent.clone());
        entry.connect_changed(move |e| {
            if !quiet.get() {
                let text = e.text().to_string();
                if events::send(&ui, &live, "on_change", json!({ "value": text })) {
                    sent.borrow_mut().push(text);
                }
            }
        });
    }
    {
        let (ui, live, sent) = (m.slot.clone(), m.live.clone(), sent.clone());
        entry.connect_activate(move |e| {
            // A key for the guest ends the wait for its echo.
            if events::send(&ui, &live, "on_submit", json!({ "value": e.text().as_str() })) {
                sent.borrow_mut().clear();
            }
        });
    }
    events::keys(&entry, m.slot, m.live, &sent);
    // Grown taller than its line (`grow` in a column), GPUI keeps the text
    // at the top, where GTK would center it: the entry sits at the top of a
    // box that takes the item's size. Font and color reach it by inheritance.
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
    entry.set_valign(gtk::Align::Start);
    holder.append(&entry);
    Made::leaf(holder, Part { entry, quiet, sent })
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let Part { entry, quiet, sent } = cx.part::<Part>();
    // With focus, a value the field told the guest is an echo and takes
    // nothing back; any other is the guest's and wins. Without focus, the
    // guest rules.
    let value = str_of(r, "value");
    let echo = value.and_then(|v| {
        let sent = sent.borrow();
        entry.has_focus().then(|| sent.iter().position(|s| s == v)).flatten()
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
    entry.set_placeholder_text(str_of(r, "placeholder"));
    entry.set_visibility(!bool_of(r, "secret"));
    if bool_of(r, "autofocus") && !entry.has_focus() {
        let e = entry.clone();
        glib::idle_add_local_once(move || {
            e.grab_focus();
        });
    }
    let size = f32_of(r, "size").unwrap_or(13.0);
    let color = str_of(r, "color").unwrap_or("$text").to_string();
    let color = cx.color(&color);
    cx.decl.add(format!("font-size: {size}px; color: {color};"));
    cx.item.flex_grow = 1.0;
    cx.item.min_size.width = Dimension::length(20.0);
    cx.item.overflow = Point { x: Overflow::Hidden, y: Overflow::Hidden };
}

fn css(s: &mut Styles) -> String {
    let (placeholder, caret) = (s.token_or("textFaint", 0x707a8c), s.token_or("yellow", 0xffcc66));
    format!(
        "entry.tessela {{ caret-color: {caret}; }}
         entry.tessela > text {{ background: none; border: none; box-shadow: none; outline: none; min-height: 0; padding: 0; margin: 0; }}
         entry.tessela > text > placeholder {{ color: {placeholder}; }}\n"
    )
}

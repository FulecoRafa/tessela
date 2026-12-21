//! `Tree` (ADR 0026): rows that open, drawn over [`TreeState`], the model
//! GPUI's tree draws over too (`tessela-gpui/src/tree.rs`). What a click or
//! a key does is the model's; this file only shows its rows and tells the
//! guest the effects.
//!
//! The rows are a `gtk::ListView` (only the visible ones are widgets) over a
//! `gio::ListStore` of [`Row`]s. A change keeps the rows whose ids did not
//! move, so their widgets (and a click in progress on one) stay; the cursor
//! is a class on the bound rows, not a change of the model. Focus is the
//! tree's own box: the list and its rows never take it, so GTK's list keys
//! never run and every key goes through [`TreeState::key`].

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Instant;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};
use serde_json::Value;
use taffy::prelude::*;
use tessela_host::Slot;
use tessela_view::tree::{Effect, Key, Row, TreeState};

use super::{Kind, Make, Made, Sync};
use crate::events::{self, Live};
use crate::props::{bool_of, f32_of, str_of};
use crate::style::Styles;

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Tree"], make, sync, css: Some(css) }];

/// A row's height and a level's indent, in body sizes (GPUI's).
const ROW: f32 = 24.0 / 13.0;
const INDENT: f32 = 12.0 / 13.0;

#[derive(Clone, PartialEq)]
struct Look {
    size: f32,
    icon_font: Option<String>,
}

struct Tree {
    root: gtk::Box,
    scroller: gtk::ScrolledWindow,
    list: gtk::ListView,
    store: gio::ListStore,
    slot: Slot,
    live: Live,
    state: RefCell<State>,
    look: RefCell<Look>,
    /// The cursor's row, for the rows being bound.
    cursor: Cell<Option<u32>>,
    /// The list items bound now: the rows to draw again.
    bound: RefCell<Vec<gtk::ListItem>>,
    /// Focus asked for before the box was shown.
    focus_pending: Cell<bool>,
}

struct State {
    tree: TreeState,
    /// The rows in the store.
    shown: Rc<Vec<Row>>,
    /// Bring the cursor into view at the next refresh.
    follow: bool,
    autofocused: bool,
}

fn make(m: &Make) -> Made {
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    // GTK's rows are list items (a ListItem's role is fixed): a list, then.
    let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(store.clone()))), None::<gtk::ListItemFactory>);
    list.remove_css_class("view");
    list.add_css_class("tessela");
    list.set_can_focus(false);
    let scroller = gtk::ScrolledWindow::new();
    // GPUI draws no scrollbar: the list scrolls with none.
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::External);
    scroller.set_propagate_natural_height(true);
    scroller.set_vexpand(true);
    scroller.set_can_focus(false);
    scroller.set_child(Some(&list));
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.add_css_class("tessela-tree");
    root.set_focusable(true);
    root.append(&scroller);
    let tree = Rc::new(Tree {
        root: root.clone(),
        scroller,
        list: list.clone(),
        store,
        slot: m.slot.clone(),
        live: m.live.clone(),
        state: RefCell::new(State {
            tree: TreeState::default(),
            shown: Rc::default(),
            follow: true,
            autofocused: false,
        }),
        look: RefCell::new(Look { size: 13.0, icon_font: None }),
        cursor: Cell::new(None),
        bound: RefCell::default(),
        focus_pending: Cell::new(false),
    });
    list.set_factory(Some(&factory(Rc::downgrade(&tree))));
    keys(&tree);
    {
        let t = Rc::downgrade(&tree);
        root.connect_map(move |r| {
            if t.upgrade().is_some_and(|t| t.focus_pending.take()) {
                r.grab_focus();
            }
        });
    }
    Made::leaf(root, tree)
}

fn sync(cx: &mut Sync) {
    static NULL: Value = Value::Null;
    let r = cx.r;
    let size = f32_of(r, "size").unwrap_or(13.0);
    cx.decl.add(format!("font-size: {size}px; line-height: {}px;", crate::style::line_px(size, crate::style::PHI)));
    cx.item.flex_grow = 1.0;
    cx.item.size.width = Dimension::percent(1.0);
    cx.item.min_size.height = Dimension::length(size * ROW);
    let t = cx.part::<Rc<Tree>>().clone();
    let look = Look { size, icon_font: str_of(r, "iconFont").map(str::to_string) };
    if *t.look.borrow() != look {
        *t.look.borrow_mut() = look;
    }
    let autofocus = {
        let mut s = t.state.borrow_mut();
        let before = s.tree.cursor.clone();
        s.tree.reconcile(r.props.get("items").unwrap_or(&NULL), str_of(r, "selected"));
        if s.tree.cursor != before {
            s.follow = true;
        }
        // Like GPUI's: asked for once, when the tree is made.
        let first = !s.autofocused;
        s.autofocused = true;
        first && bool_of(r, "autofocus")
    };
    refresh(&t);
    if autofocus {
        if t.root.is_mapped() {
            let root = t.root.clone();
            glib::idle_add_local_once(move || {
                root.grab_focus();
            });
        } else {
            t.focus_pending.set(true);
        }
    }
}

/// Show the model's rows: the store takes what changed, the bound rows are
/// drawn again, and the cursor comes into view if it should.
fn refresh(t: &Tree) {
    let (rows, cursor, follow) = {
        let mut s = t.state.borrow_mut();
        let rows = s.tree.rows();
        let cursor = s.tree.cursor_row();
        (rows, cursor, std::mem::take(&mut s.follow))
    };
    t.cursor.set(cursor.map(|c| c as u32));
    let old = t.state.borrow().shown.clone();
    if !Rc::ptr_eq(&old, &rows) {
        let (n_old, n_new) = (old.len(), rows.len());
        let mut p = 0;
        while p < n_old.min(n_new) && old[p].id == rows[p].id {
            p += 1;
        }
        let mut q = 0;
        while q < (n_old - p).min(n_new - p) && old[n_old - 1 - q].id == rows[n_new - 1 - q].id {
            q += 1;
        }
        // Rows that stay keep their item (and widget); what they show changes.
        let kept = (0..p).map(|i| (i, i)).chain((0..q).map(|k| (n_old - 1 - k, n_new - 1 - k)));
        for (i, j) in kept {
            if old[i] != rows[j]
                && let Some(obj) = t.store.item(i as u32).and_downcast::<glib::BoxedAnyObject>()
            {
                *obj.borrow_mut::<Row>() = rows[j].clone();
            }
        }
        let added: Vec<glib::BoxedAnyObject> =
            rows[p..n_new - q].iter().map(|r| glib::BoxedAnyObject::new(r.clone())).collect();
        t.state.borrow_mut().shown = rows.clone();
        t.store.splice(p as u32, (n_old - p - q) as u32, &added);
    }
    let bound = t.bound.borrow().clone();
    for li in &bound {
        draw(t, li);
    }
    if follow && let Some(c) = cursor {
        t.list.scroll_to(c as u32, gtk::ListScrollFlags::NONE, None);
    }
}

fn tell(t: &Tree, effects: Vec<Effect>) {
    for e in effects {
        let (prop, payload) = e.event();
        events::send(&t.slot, &t.live, prop, payload);
    }
}

/// Each row: chevron, icon, label, detail, in a box that wears the cursor.
fn factory(tree: Weak<Tree>) -> gtk::SignalListItemFactory {
    let f = gtk::SignalListItemFactory::new();
    {
        let tree = tree.clone();
        f.connect_setup(move |_, obj| {
            let Some(li) = obj.downcast_ref::<gtk::ListItem>() else { return };
            li.set_activatable(false);
            li.set_selectable(false);
            li.set_focusable(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            row.add_css_class("trow");
            let inner = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            inner.set_hexpand(true);
            // The row tells its label and detail itself: its labels are only drawn.
            let label = |class: Option<&str>| {
                let l: gtk::Label =
                    glib::Object::builder().property("accessible-role", gtk::AccessibleRole::Presentation).build();
                if let Some(c) = class {
                    l.add_css_class(c);
                }
                inner.append(&l);
                l
            };
            label(Some("chev")).set_xalign(0.5);
            label(Some("dim"));
            let name = label(None);
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(pango::EllipsizeMode::End);
            label(Some("dim"));
            row.append(&inner);
            let g = gtk::GestureClick::new();
            g.connect_pressed(|g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
            });
            let (tree, item) = (tree.clone(), li.downgrade());
            g.connect_released(move |g, n, x, y| {
                let (Some(t), Some(li)) = (tree.upgrade(), item.upgrade()) else { return };
                let pos = li.position();
                if pos == gtk::INVALID_LIST_POSITION || !g.widget().is_some_and(|w| w.contains(x, y)) {
                    return;
                }
                t.root.grab_focus();
                let effects = t.state.borrow_mut().tree.click(pos as usize, n.max(1) as usize);
                tell(&t, effects);
                refresh(&t);
            });
            row.add_controller(g);
            li.set_child(Some(&row));
        });
    }
    {
        let tree = tree.clone();
        f.connect_bind(move |_, obj| {
            let (Some(t), Some(li)) = (tree.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
            t.bound.borrow_mut().push(li.clone());
            draw(&t, li);
        });
    }
    f.connect_unbind(move |_, obj| {
        let (Some(t), Some(li)) = (tree.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
        t.bound.borrow_mut().retain(|b| b != li);
    });
    f
}

/// Show the row `li` holds, as GPUI's `row` draws it.
fn draw(t: &Tree, li: &gtk::ListItem) {
    let (Some(obj), Some(row)) = (li.item().and_downcast::<glib::BoxedAnyObject>(), li.child()) else {
        return;
    };
    let Some(inner) = row.first_child() else { return };
    let labels: Vec<gtk::Label> = std::iter::successors(inner.first_child(), |w| w.next_sibling())
        .filter_map(|w| w.downcast().ok())
        .collect();
    let [chev, icon, name, detail] = labels.as_slice() else { return };
    let r = obj.borrow::<Row>();
    let look = t.look.borrow();
    let size = look.size;
    let px = |v: f32| v.round() as i32;
    row.set_height_request(px(size * ROW));
    if let Some(b) = inner.downcast_ref::<gtk::Box>() {
        b.set_spacing(px(size * 0.45));
    }
    inner.set_margin_start(px(size * 0.45 + r.depth as f32 * size * INDENT));
    inner.set_margin_end(px(size * 0.45));
    chev.set_width_request(px(size));
    set(chev, if !r.branch { "" } else if r.open { "▾" } else { "▸" });
    icon.set_visible(r.icon.is_some());
    set(icon, r.icon.as_deref().unwrap_or_default());
    let family = look.icon_font.as_ref().map(|f| {
        let a = pango::AttrList::new();
        a.insert(pango::AttrString::new_family(f));
        a
    });
    icon.set_attributes(family.as_ref());
    if name.text().as_str() != r.label {
        li.set_accessible_label(&r.label);
    }
    set(name, &r.label);
    if detail.text().as_str() != r.detail.as_deref().unwrap_or_default() {
        li.set_accessible_description(r.detail.as_deref().unwrap_or_default());
    }
    detail.set_visible(r.detail.is_some());
    set(detail, r.detail.as_deref().unwrap_or_default());
    if detail.attributes().is_none() {
        let a = pango::AttrList::new();
        a.insert(pango::AttrFloat::new_scale(0.85));
        detail.set_attributes(Some(&a));
    }
    let at = t.cursor.get() == Some(li.position());
    if at != row.has_css_class("cursor") {
        if at {
            row.add_css_class("cursor");
        } else {
            row.remove_css_class("cursor");
        }
    }
}

fn set(l: &gtk::Label, text: &str) {
    if l.text().as_str() != text {
        l.set_text(text);
    }
}

/// The keys of a focused tree, before anything else sees them.
fn keys(tree: &Rc<Tree>) {
    let c = gtk::EventControllerKey::new();
    c.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(tree);
    c.connect_key_pressed(move |_, key, _, state| {
        let held = gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::META_MASK
            | gdk::ModifierType::HYPER_MASK;
        let (Some(t), Some(key), false) = (weak.upgrade(), key_of(key), state.intersects(held)) else {
            return glib::Propagation::Proceed;
        };
        let row_h = t.look.borrow().size * ROW;
        let page = (t.scroller.height() as f32 / row_h) as usize;
        let effects = {
            let mut s = t.state.borrow_mut();
            let effects = s.tree.key(key, page.saturating_sub(1), Instant::now());
            if effects.is_some() {
                s.follow = true;
            }
            effects
        };
        let Some(effects) = effects else { return glib::Propagation::Proceed };
        tell(&t, effects);
        refresh(&t);
        glib::Propagation::Stop
    });
    tree.root.add_controller(c);
}

/// What a GDK key means to the tree (GPUI's names, through `Key`).
fn key_of(k: gdk::Key) -> Option<Key> {
    use gdk::Key as K;
    Some(match k {
        K::Up | K::KP_Up => Key::Up,
        K::Down | K::KP_Down => Key::Down,
        K::Left | K::KP_Left => Key::Left,
        K::Right | K::KP_Right => Key::Right,
        K::Home | K::KP_Home => Key::Home,
        K::End | K::KP_End => Key::End,
        K::Page_Up | K::KP_Page_Up => Key::PageUp,
        K::Page_Down | K::KP_Page_Down => Key::PageDown,
        K::Return | K::KP_Enter | K::ISO_Enter => Key::Enter,
        _ => {
            let c = k.to_unicode()?;
            if c.is_control() {
                return None;
            }
            Key::Char(c)
        }
    })
}

fn css(s: &mut Styles) -> String {
    let text = s.token_or("text", 0xbfbdb6);
    let muted = s.token_or("textMuted", 0x565b66);
    let selected = s.token_or("yellow", 0xe6b450);
    let on_selected = s.token_or("onAccent", 0x0b0e14);
    let hover = s.token_or("raised", 0x272d38);
    format!(
        "box.tessela-tree {{ outline: none; }}
         box.tessela-tree scrolledwindow, box.tessela-tree listview.tessela {{ background: none; }}
         box.tessela-tree listview.tessela > row {{ all: unset; }}
         box.tessela-tree .trow {{ color: {text}; border-radius: 4px; }}
         box.tessela-tree .trow:hover:not(.cursor) {{ background-color: {hover}; }}
         box.tessela-tree .trow.cursor {{ background-color: alpha({selected}, 0.5); color: {on_selected}; }}
         box.tessela-tree:focus-within .trow.cursor {{ background-color: {selected}; }}
         box.tessela-tree .trow .chev, box.tessela-tree .trow .dim {{ color: {muted}; }}
         box.tessela-tree .trow.cursor .dim {{ color: {on_selected}; }}\n"
    )
}

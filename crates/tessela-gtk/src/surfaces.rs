//! The windows, as the GPUI renderer places them (`tessela-gpui`'s
//! `Placement`, `Model::wanted`, `draw_window`), so both put a slot in the
//! same spot:
//!
//! - a `Surface` root is a layer-shell surface (gtk4-layer-shell) placed by
//!   its props; one that dismisses (`onDismiss`) covers the output, draws its
//!   content where it would have been, and its backdrop dismisses;
//! - a `Window` root is a normal toplevel;
//! - any other root, an `Error` included, a small overlay at the top left;
//! - each open `Popup` is an overlay of its own, its content next to the box
//!   that holds it.
//!
//! Every pass works out the windows that should exist ([`Ui::wanted`]), opens
//! the missing ones, closes the unwanted, and updates the rest in place.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use serde_json::Value;
use taffy::prelude::*;
use tessela_view::patch::Retained;
use tessela_view::text::readable_error;
use tessela_view::{ERROR, NodeId, ViewTree, rich, styled};

use crate::events::{Live, send};
use crate::layout::{self, FlexBox};
use crate::props::{anchored, f32_of, str_of};
use crate::ui::{Ui, detach};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum WinKey {
    Surface(usize),
    Popup(usize, NodeId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layer {
    Background,
    Bottom,
    Top,
    Overlay,
}

/// Where a window's content sits. The same fields, defaults and rules as the
/// GPUI renderer's `Placement`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placement {
    layer: Layer,
    top: bool,
    bottom: bool,
    left: bool,
    right: bool,
    width: f32,
    height: f32,
    /// `[top, right, bottom, left]`.
    margin: [f32; 4],
    exclusive: Option<f32>,
    /// Covers the output and draws the content inside (outside click dismisses).
    overlay: bool,
    /// Placed beside the desktop's own bar (dev placement): reserves nothing.
    beside: bool,
    keyboard: bool,
    /// Takes the keyboard while shown (`keyboard="exclusive"`).
    grab: bool,
    /// A `Window`: its smallest size; the layer fields mean nothing.
    native: Option<[f32; 2]>,
}

/// What the text of a failed surface takes, on the 640 of a fallback.
const CHARS_PER_LINE: f32 = 70.0;
const LINE_HEIGHT: f32 = 22.0;

impl Placement {
    fn of(r: &Retained, dev: bool) -> Self {
        let margin = r.props.get("margin").and_then(styled::sides).unwrap_or([0.0; 4]);
        Placement {
            layer: match str_of(r, "layer") {
                Some("background") => Layer::Background,
                Some("bottom") => Layer::Bottom,
                Some("overlay") => Layer::Overlay,
                _ => Layer::Top,
            },
            top: anchored(r, "top"),
            bottom: anchored(r, "bottom"),
            left: anchored(r, "left"),
            right: anchored(r, "right"),
            width: f32_of(r, "width").unwrap_or(0.0),
            height: f32_of(r, "height").unwrap_or(0.0),
            margin,
            exclusive: if dev { None } else { f32_of(r, "exclusive") },
            overlay: r.props.contains_key("on_dismiss"),
            beside: dev,
            keyboard: false,
            grab: false,
            native: None,
        }
    }

    /// A `Window` root. Its title is not here: changing it must not reopen it.
    fn window(r: &Retained) -> Self {
        Placement {
            width: f32_of(r, "width").unwrap_or(800.0),
            height: f32_of(r, "height").unwrap_or(600.0),
            keyboard: true,
            native: Some([f32_of(r, "minWidth").unwrap_or(0.0), f32_of(r, "minHeight").unwrap_or(0.0)]),
            ..Self::fallback(false)
        }
    }

    /// A slot that failed or has no `Surface` root.
    fn fallback(dev: bool) -> Self {
        Placement {
            layer: Layer::Overlay,
            top: true,
            bottom: false,
            left: true,
            right: false,
            width: 640.0,
            height: 40.0,
            margin: [8.0, 0.0, 8.0, 8.0],
            exclusive: None,
            overlay: false,
            beside: dev,
            keyboard: false,
            grab: false,
            native: None,
        }
    }

    /// A surface that could not draw: as tall as what it has to say takes.
    fn failed(dev: bool, widget: &str, message: &str) -> Self {
        let (what, at) = readable_error(widget, message);
        let lines = |s: &str| -> f32 {
            s.split('\n').map(|l| (l.chars().count() as f32 / CHARS_PER_LINE).ceil().max(1.0)).sum()
        };
        let lines = lines(&what) + at.as_deref().map_or(0.0, lines);
        Placement { height: (24.0 + lines * LINE_HEIGHT).clamp(40.0, 480.0), ..Self::fallback(dev) }
    }

    fn popup(dev: bool) -> Self {
        Placement {
            layer: Layer::Overlay,
            top: true,
            bottom: true,
            left: true,
            right: true,
            width: 0.0,
            height: 0.0,
            margin: [0.0; 4],
            exclusive: None,
            overlay: true,
            beside: dev,
            keyboard: false,
            grab: false,
            native: None,
        }
    }

    /// What cannot change on an open window: it is reopened instead.
    fn reopens(&self, other: &Placement) -> bool {
        self.native.is_some() != other.native.is_some()
            || self.overlay != other.overlay
            || self.width != other.width
            || self.height != other.height
    }
}

/// An open window.
pub(crate) struct Win {
    pub window: gtk::Window,
    placement: Placement,
    /// Overlays and popups: the full-output box whose clicks dismiss.
    backdrop: Option<FlexBox>,
    /// Overlay surfaces: the box in the backdrop the content is drawn in.
    frame: Option<FlexBox>,
    /// What is drawn now: the root's widget, or the popup's content box.
    content: Option<gtk::Widget>,
    title: Option<String>,
    shared: Rc<Shared>,
}

/// What a window's own callbacks read, kept current by each pass.
#[derive(Default)]
struct Shared {
    /// The props of the root (`onClose`, `onDismiss`) or of the popup.
    live: RefCell<Option<Live>>,
    /// Overlay surfaces: what other surfaces reserve, `[top, right, bottom, left]`.
    reserved: Cell<[f32; 4]>,
    /// The input region last set (`Some(None)`: the whole window), so it is
    /// set again only when it changes.
    region: RefCell<Option<Option<Vec<[i32; 4]>>>>,
    /// Popups: the box it opens next to, the window that box is in, and how
    /// that window is placed.
    anchor: RefCell<Option<(gtk::Widget, gtk::Window, Placement)>>,
    /// Popups: the content's width.
    width: Cell<f32>,
}

impl Ui {
    /// Make the open windows the ones the slots want.
    pub(crate) fn sync_windows(&mut self) {
        let wanted = self.wanted();
        let stale: Vec<WinKey> = self
            .windows
            .iter()
            .filter(|(k, w)| match wanted.iter().find(|(wk, _)| wk == *k) {
                None => true,
                Some((_, p)) => w.placement.reopens(p),
            })
            .map(|(k, _)| *k)
            .collect();
        for k in stale {
            if let Some(w) = self.windows.remove(&k) {
                close(w);
            }
        }
        for (key, placement) in wanted {
            let opened = !self.windows.contains_key(&key);
            if opened {
                let w = self.open(key, &placement);
                self.windows.insert(key, w);
            } else if let Some(w) = self.windows.get_mut(&key)
                && w.placement != placement
            {
                place_layer(&w.window, &placement);
                w.placement = placement;
            }
            self.fill(key);
            if opened && let Some(w) = self.windows.get(&key) {
                w.window.present();
                log::info!("gtk: opened {}", self.namespace(key));
            }
        }
    }

    /// Bring up the `Window`s; the shell's own surfaces stay put.
    pub(crate) fn raise(&self) {
        let mut raised = false;
        for w in self.windows.values().filter(|w| w.placement.native.is_some()) {
            w.window.present();
            raised = true;
        }
        if raised {
            log::info!("gtk: raised");
        }
    }

    fn root(&self, slot: usize) -> Option<(&ViewTree, NodeId, &Retained)> {
        let tree = self.trees.get(slot)?;
        let id = tree.root()?;
        Some((tree, id, tree.get(id)?))
    }

    /// Every window that should exist now, with its placement.
    fn wanted(&self) -> Vec<(WinKey, Placement)> {
        let mut out = Vec::new();
        for slot in 0..self.slots.len() {
            let Some((tree, id, root)) = self.root(slot) else { continue };
            if root.kind != styled::SURFACE && root.kind != styled::WINDOW {
                let placement = if root.kind == ERROR {
                    let text = |p: &str| root.props.get(p).and_then(Value::as_str).unwrap_or_default();
                    Placement::failed(self.dev, text("widget"), text("message"))
                } else {
                    Placement::fallback(self.dev)
                };
                out.push((WinKey::Surface(slot), placement));
                continue;
            }
            if root.props.get("visible").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let placement = if root.kind == styled::WINDOW {
                Placement::window(root)
            } else {
                let mut p = Placement::of(root, self.dev);
                // A panel may grow an `Input` while open: it has the keyboard
                // already, so its window is not reopened.
                p.keyboard = p.overlay || takes_text(tree, id) || str_of(root, "keyboard") == Some("on-demand");
                p.grab = str_of(root, "keyboard") == Some("exclusive");
                p.keyboard |= p.grab;
                p
            };
            out.push((WinKey::Surface(slot), placement));
            for popup in open_popups(tree, id) {
                let mut p = Placement::popup(self.dev);
                p.keyboard = takes_text(tree, popup);
                out.push((WinKey::Popup(slot, popup), p));
            }
        }
        out
    }

    /// Space reserved at each edge by the visible surfaces of other slots: a
    /// bar's `exclusive` as declared, also under dev placement, where nothing
    /// really reserves it.
    fn reserved(&self, except: usize) -> [f32; 4] {
        let mut out = [0.0f32; 4];
        for slot in (0..self.slots.len()).filter(|s| *s != except) {
            let Some((_, _, r)) = self.root(slot) else { continue };
            let zone = f32_of(r, "exclusive").unwrap_or(0.0);
            if r.kind != styled::SURFACE
                || zone <= 0.0
                || r.props.get("visible").and_then(Value::as_bool) == Some(false)
            {
                continue;
            }
            let p = Placement::of(r, false);
            // The edge a bar sits on: anchored there and not to the opposite one.
            let edge = match (p.top, p.right, p.bottom, p.left) {
                (true, _, false, _) => 0,
                (false, _, true, _) => 2,
                (_, true, _, false) => 1,
                (_, false, _, true) => 3,
                _ => continue,
            };
            out[edge] = out[edge].max(zone);
        }
        out
    }

    fn namespace(&self, key: WinKey) -> String {
        let (slot, suffix) = match key {
            WinKey::Surface(s) => (s, String::new()),
            WinKey::Popup(s, n) => (s, format!("-popup{n}")),
        };
        format!("{}-{}{suffix}", self.app_id, self.slots[slot].name)
    }

    fn open(&self, key: WinKey, p: &Placement) -> Win {
        let window = gtk::Window::new();
        window.add_css_class("tessela");
        let shared = Rc::new(Shared::default());
        let slot = match key {
            WinKey::Surface(s) | WinKey::Popup(s, _) => s,
        };
        if let Some(min) = p.native {
            window.set_title(Some(&self.app_id));
            window.set_default_size(p.width as i32, p.height as i32);
            window.set_size_request(min[0] as i32, min[1] as i32);
            // With `onClose` the guest decides (usually `visible`); without
            // it, closing ends the app.
            let (ui, main, shared) = (self.slots[slot].clone(), self.main.clone(), shared.clone());
            window.connect_close_request(move |_| {
                let live = shared.live.borrow().clone();
                if live.is_some_and(|l| send(&ui, &l, "on_close", Value::Null)) {
                    return glib::Propagation::Stop;
                }
                main.quit();
                glib::Propagation::Proceed
            });
        } else {
            window.set_decorated(false);
            init_layer(&window, &self.namespace(key));
            place_layer(&window, p);
        }
        let (mut backdrop, mut frame) = (None, None);
        if p.overlay {
            let b = FlexBox::new();
            b.set_hexpand(true);
            b.set_vexpand(true);
            window.set_child(Some(&b));
            let popup = matches!(key, WinKey::Popup(..));
            dismisses(&b, &self.slots[slot], &shared, popup);
            if !popup {
                let f = FlexBox::new();
                layout::set_item(&f, overlay_frame(p));
                b.set_children(&[f.clone().upcast()]);
                frame = Some(f);
            }
            backdrop = Some(b);
        }
        if p.native.is_none() {
            follow_frames(&window, &shared, frame.as_ref(), backdrop.as_ref(), key);
        }
        Win { window, placement: p.clone(), backdrop, frame, content: None, title: None, shared }
    }

    /// Put the content in, and refresh what the window's callbacks read.
    fn fill(&mut self, key: WinKey) {
        let content: Option<(gtk::Widget, Live)>;
        let mut title = None;
        let mut anchor = None;
        let mut width = 240.0;
        let mut reserved = [0.0; 4];
        match key {
            WinKey::Surface(slot) => {
                let Some((_, id, r)) = self.root(slot) else { return };
                content = self.nodes.get(&(slot, id)).map(|n| (n.widget.clone(), n.live.clone()));
                if r.kind == styled::WINDOW {
                    title = Some(str_of(r, "title").unwrap_or(&self.app_id).to_string());
                }
                reserved = self.reserved(slot);
            }
            WinKey::Popup(slot, node) => {
                let Some(r) = self.trees[slot].get(node) else { return };
                width = f32_of(r, "width").unwrap_or(240.0);
                content = self
                    .nodes
                    .get(&(slot, node))
                    .and_then(|n| Some((n.content.clone()?.upcast(), n.live.clone())));
                let host = self.windows.get(&WinKey::Surface(slot)).map(|w| w.window.clone());
                let parent = self.parents.get(&(slot, node)).and_then(|p| self.nodes.get(&(slot, *p)));
                let placed = self.root(slot).map(|(_, _, r)| Placement::of(r, self.dev));
                if let (Some(host), Some(parent), Some(placed)) = (host, parent, placed) {
                    anchor = Some((parent.widget.clone(), host, placed));
                }
            }
        }
        let Some(w) = self.windows.get_mut(&key) else { return };
        if let Some((widget, live)) = content {
            if w.content.as_ref() != Some(&widget) {
                match (&w.frame, &w.backdrop) {
                    (Some(f), _) => f.set_children(std::slice::from_ref(&widget)),
                    (None, Some(b)) => b.set_children(std::slice::from_ref(&widget)),
                    (None, None) => {
                        detach(&widget);
                        w.window.set_child(Some(&widget));
                    }
                }
                w.content = Some(widget);
            }
            *w.shared.live.borrow_mut() = Some(live);
        }
        if let Some(min) = w.placement.native {
            w.window.set_size_request(min[0] as i32, min[1] as i32);
        }
        if title.is_some() && w.title != title {
            w.window.set_title(title.as_deref());
            w.title = title;
        }
        if w.shared.reserved.replace(reserved) != reserved {
            w.window.queue_draw();
        }
        w.shared.width.set(width);
        *w.shared.anchor.borrow_mut() = anchor;
        if matches!(key, WinKey::Popup(..)) && let Some(c) = &w.content {
            place_popup(&w.window, c, &w.shared);
        }
    }
}

fn close(w: Win) {
    if let Some(c) = &w.content {
        detach(c);
    }
    w.window.destroy();
}

/// Whether the user types in something under `id`: it needs the keyboard.
fn takes_text(tree: &ViewTree, id: NodeId) -> bool {
    has_kind(tree, id, styled::INPUT) || has_kind(tree, id, rich::TEXTAREA)
}

fn has_kind(tree: &ViewTree, id: NodeId, kind: &str) -> bool {
    let Some(r) = tree.get(id) else { return false };
    r.kind == kind || r.children.iter().any(|c| has_kind(tree, *c, kind))
}

fn open_popups(tree: &ViewTree, id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        let Some(r) = tree.get(id) else { continue };
        if r.kind == styled::POPUP {
            if r.props.get("open").and_then(Value::as_bool) == Some(true) {
                out.push(id);
            }
            continue; // popups inside closed popups stay closed
        }
        stack.extend(r.children.iter().copied());
    }
    out
}

/// A press on the backdrop itself (not on the content) sends `onDismiss`:
/// the left button, and the right one too for a popup.
fn dismisses(backdrop: &FlexBox, ui: &tessela_host::Slot, shared: &Rc<Shared>, popup: bool) {
    let g = gtk::GestureClick::new();
    g.set_button(0);
    let (ui, shared) = (ui.clone(), shared.clone());
    g.connect_pressed(move |g, _, x, y| {
        let b = g.current_button();
        if b != gdk::BUTTON_PRIMARY && !(popup && b == gdk::BUTTON_SECONDARY) {
            return;
        }
        let Some(w) = g.widget() else { return };
        if w.pick(x, y, gtk::PickFlags::DEFAULT).as_ref() != Some(&w) {
            return;
        }
        let live = shared.live.borrow().clone();
        if live.is_some_and(|l| send(&ui, &l, "on_dismiss", Value::Null)) {
            g.set_state(gtk::EventSequenceState::Claimed);
        }
    });
    backdrop.add_controller(g);
}

/// Where an overlay surface's content sits in its backdrop: by its anchors
/// and margins, centered along an axis anchored on neither end.
fn overlay_frame(p: &Placement) -> Style {
    let [mt, mr, mb, ml] = p.margin;
    let at = LengthPercentageAuto::length;
    let mut s = Style { position: Position::Absolute, ..Style::DEFAULT };
    s.inset = Rect { top: auto(), right: auto(), bottom: auto(), left: auto() };
    if p.top {
        s.inset.top = at(mt);
    }
    if p.bottom {
        s.inset.bottom = at(mb);
    }
    if p.left {
        s.inset.left = at(ml);
    }
    if p.right {
        s.inset.right = at(mr);
    }
    if !p.left && !p.right && p.width > 0.0 {
        s.inset.left = LengthPercentageAuto::percent(0.5);
        s.margin.left = at(-p.width / 2.0);
    }
    if !p.top && !p.bottom && p.height > 0.0 {
        s.inset.top = LengthPercentageAuto::percent(0.5);
        s.margin.top = at(-p.height / 2.0);
    }
    if !(p.left && p.right) && p.width > 0.0 {
        s.size.width = Dimension::length(p.width);
    }
    if !(p.top && p.bottom) && p.height > 0.0 {
        s.size.height = Dimension::length(p.height);
    }
    s
}

/// A popup's content: `width` wide at `left`, its top at `top`, or its
/// bottom there when it opens `above`, in a viewport `vh` tall.
fn popup_frame(left: f32, top: f32, vh: f32, above: bool, width: f32) -> Style {
    let at = LengthPercentageAuto::length;
    let mut s = Style { position: Position::Absolute, ..Style::DEFAULT };
    s.inset = Rect { top: at(top), right: auto(), bottom: auto(), left: at(left) };
    if above {
        s.inset.top = auto();
        s.inset.bottom = at(vh - top);
    }
    s.size.width = Dimension::length(width);
    s
}

/// Open the popup next to the box that holds it, as GPUI does: centered on
/// it, kept 8 from the sides; from a bar, past the whole bar.
fn place_popup(window: &gtk::Window, content: &gtk::Widget, shared: &Shared) {
    let (vw, vh) = (window.width() as f32, window.height() as f32);
    if vw <= 0.0 || vh <= 0.0 {
        return;
    }
    let width = shared.width.get();
    let placed = shared.anchor.borrow().as_ref().and_then(|(a, host, h)| {
        let b = a.compute_bounds(host)?;
        let (hw, hh) = (
            if h.width > 0.0 { h.width } else { host.width() as f32 },
            if h.height > 0.0 { h.height } else { host.height() as f32 },
        );
        // Where the host window sits on the output. An overlay covers it:
        // its boxes are in output coordinates already.
        let (ox, oy) = if h.overlay {
            (0.0, 0.0)
        } else {
            (
                if h.left { h.margin[3] } else if h.right { vw - hw - h.margin[1] } else { 0.0 },
                if h.top { h.margin[0] } else if h.bottom { vh - hh - h.margin[2] } else { 0.0 },
            )
        };
        let center = ox + b.x() + b.width() / 2.0;
        let x = (center - width / 2.0).clamp(8.0, (vw - width - 8.0).max(8.0));
        let (a_top, a_bottom) = (b.y(), b.y() + b.height());
        let bar = h.height > 0.0 && h.top != h.bottom && !h.overlay;
        Some(if h.bottom && !h.top {
            let edge = if bar { 0.0 } else { a_top };
            (x, oy + edge.min(a_top) - 6.0, true)
        } else {
            let edge = if bar { h.height } else { a_bottom };
            (x, oy + edge.max(a_bottom) + 6.0, false)
        })
    });
    let (left, top, above) = placed.unwrap_or((8.0, 8.0, false));
    layout::set_item(content, popup_frame(left, top, vh, above, width));
}

/// After each frame: keep the input region and a popup's place current.
fn follow_frames(
    window: &gtk::Window,
    shared: &Rc<Shared>,
    frame: Option<&FlexBox>,
    backdrop: Option<&FlexBox>,
    key: WinKey,
) {
    let (shared, frame, backdrop) = (shared.clone(), frame.cloned(), backdrop.cloned());
    window.connect_realize(move |window| {
        let Some(clock) = window.frame_clock() else { return };
        let (w, shared, frame, backdrop) = (window.downgrade(), shared.clone(), frame.clone(), backdrop.clone());
        clock.connect_after_paint(move |_| {
            let Some(window) = w.upgrade() else { return };
            if let (WinKey::Popup(..), Some(b)) = (key, &backdrop)
                && let Some(c) = b.first_child()
            {
                place_popup(&window, &c, &shared);
            }
            set_region(&window, &shared, frame.as_ref());
        });
    });
}

/// The input region: none while a drag leaves the window; for an overlay
/// surface, its content and the backdrop minus what other surfaces reserve,
/// so their clicks pass; else the whole window.
fn set_region(window: &gtk::Window, shared: &Shared, frame: Option<&FlexBox>) {
    let Some(surface) = window.surface() else { return };
    let (w, h) = (window.width(), window.height());
    // `None`: the whole window.
    let rects: Option<Vec<[i32; 4]>> = if crate::drag::dragging(&surface) {
        Some(Vec::new())
    } else if let Some(f) = frame {
        let [rt, rr, rb, rl] = shared.reserved.get().map(|v| v.round() as i32);
        let mut v = vec![[rl, rt, (w - rl - rr).max(0), (h - rt - rb).max(0)]];
        if let Some(b) = f.compute_bounds(window) {
            v.push([b.x() as i32, b.y() as i32, b.width().ceil() as i32, b.height().ceil() as i32]);
        }
        Some(v)
    } else {
        None
    };
    if shared.region.borrow().as_ref() == Some(&rects) {
        return;
    }
    match &rects {
        Some(rects) => {
            let region = cairo::Region::create();
            for [x, y, w, h] in rects {
                let _ = region.union_rectangle(&cairo::RectangleInt::new(*x, *y, *w, *h));
            }
            surface.set_input_region(Some(&region));
        }
        None => surface.set_input_region(None),
    }
    *shared.region.borrow_mut() = Some(rects);
    // Wayland takes the region with the next commit.
    window.queue_draw();
}

#[cfg(target_os = "linux")]
fn init_layer(window: &gtk::Window, namespace: &str) {
    use gtk4_layer_shell::LayerShell;
    if !gtk4_layer_shell::is_supported() {
        log::warn!("no layer-shell here: {namespace} opens as a plain window");
        return;
    }
    window.init_layer_shell();
    window.set_namespace(Some(namespace));
}

#[cfg(not(target_os = "linux"))]
fn init_layer(window: &gtk::Window, namespace: &str) {
    window.set_title(Some(namespace));
}

#[cfg(target_os = "linux")]
fn place_layer(window: &gtk::Window, p: &Placement) {
    use gtk4_layer_shell::{Edge, KeyboardMode, Layer as L, LayerShell};
    let (top, bottom, left, right) =
        if p.overlay { (true, true, true, true) } else { (p.top, p.bottom, p.left, p.right) };
    // Stretched along an axis anchored on both ends: the output's size.
    let w = if left && right { 0 } else { p.width as i32 };
    let h = if top && bottom { 0 } else { p.height as i32 };
    window.set_default_size(w.max(1), h.max(1));
    if !window.is_layer_window() {
        return;
    }
    window.set_layer(match p.layer {
        Layer::Background => L::Background,
        Layer::Bottom => L::Bottom,
        Layer::Top => L::Top,
        Layer::Overlay => L::Overlay,
    });
    let margin = if p.overlay { [0.0; 4] } else { p.margin };
    for (i, (edge, on)) in
        [(Edge::Top, top), (Edge::Right, right), (Edge::Bottom, bottom), (Edge::Left, left)].into_iter().enumerate()
    {
        window.set_anchor(edge, on);
        window.set_margin(edge, margin[i] as i32);
    }
    // Overlays ignore other surfaces' reserved space (-1), unless placed
    // beside the desktop's bar (0: below it).
    window.set_exclusive_zone(if p.overlay {
        if p.beside { 0 } else { -1 }
    } else {
        p.exclusive.map_or(0, |e| e as i32)
    });
    window.set_keyboard_mode(if p.grab {
        KeyboardMode::Exclusive
    } else if p.keyboard {
        KeyboardMode::OnDemand
    } else {
        KeyboardMode::None
    });
}

/// Off Linux there is no layer-shell: a plain window of the surface's size.
#[cfg(not(target_os = "linux"))]
fn place_layer(window: &gtk::Window, p: &Placement) {
    let (w, h) = if p.overlay { (800, 600) } else { (p.width as i32, p.height as i32) };
    window.set_default_size(if w > 0 { w } else { 800 }, if h > 0 { h } else { 32 });
}

//! The renderer side of the inspector (docs/adr/0019), as the GPUI one
//! does it: outline a node with a `Kind #id w×h` tag, pick a node with the
//! pointer, and tell the devtools what was drawn, where, and in which windows.
//!
//! GTK keeps its widgets, so nothing is drawn over the window:
//!
//! - the target wears a class, from a sheet above the generated one, that
//!   tints it and draws an outline over its children;
//! - the tag is a `gtk::Popover` parented to the window, pointing at the
//!   target: it can sit outside the window, where the GPUI tag is clamped in;
//! - picking is a capture-phase controller on each window that takes every
//!   pointer event before the widgets do, so no handler fires. Crossing
//!   events still reach the widgets, so hover looks can show while picking,
//!   and a menu's own popover is not pickable (GPUI opens popups as windows
//!   with their own layer);
//! - bounds are the target's, relative to the window's content, checked after
//!   each painted frame of its window: `measured` is sent when they change;
//! - `rendered` is the time from a frame of patches arriving to its window
//!   being painted, and `drawn` the size it was painted at.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Instant;

use gtk::prelude::*;
use gtk::{gdk, glib};
use tessela_host::inspect::{InspectCommand, InspectControl, Inspector, WindowInfo};
use tessela_view::{NodeId, styled};

use crate::props::{anchored, f32_of, sides_of, str_of};
use crate::surfaces::WinKey;
use crate::ui::Ui;

/// The kind of the slot's root.
fn root_kind(ui: &Ui, slot: usize) -> Option<&str> {
    let tree = ui.trees.get(slot)?;
    tree.get(tree.root()?).map(|r| r.kind.as_str())
}

/// Worn by the target node's widget.
const MARK: &str = "tessela-inspect";
/// The tag's popover.
const TAG: &str = "tessela-inspect-tag";
const CSS: &str = "
.tessela-inspect {
  outline: 1px solid #4fa3ff;
  outline-offset: -1px;
  box-shadow: inset 0 0 0 100000px rgba(79, 163, 255, 0.22);
}
popover.tessela-inspect-tag { padding: 0; margin: 0; }
popover.tessela-inspect-tag > contents {
  background: #4fa3ff;
  color: #ffffff;
  padding: 1px 4px;
  border-radius: 0;
  box-shadow: none;
  border: none;
  min-height: 0;
  min-width: 0;
}
popover.tessela-inspect-tag label { font-size: 11px; line-height: 18px; color: #ffffff; }
";

pub(crate) struct Inspect {
    inspector: Inspector,
    ui: Weak<RefCell<Ui>>,
    highlight: Option<(usize, NodeId)>,
    picking: bool,
    /// Under the pointer while picking.
    hover: Option<(usize, NodeId)>,
    /// The press that ended a pick: its release is swallowed too.
    swallow_release: bool,
    marked: Option<gtk::Widget>,
    tag: Option<Tag>,
    reported: Option<(usize, NodeId, [i32; 4])>,
    /// Windows given a picker and a frame-clock hook, by slot.
    hooked: HashMap<usize, gtk::Window>,
    /// When a frame of patches for the slot arrived and is not painted yet.
    pending: HashMap<usize, Instant>,
    windows: Vec<WindowInfo>,
}

struct Tag {
    window: gtk::Window,
    popover: gtk::Popover,
    label: gtk::Label,
    at: Option<gdk::Rectangle>,
}

/// Starts taking the devtools' commands; called once the `Ui` exists.
pub(crate) fn start(ui: &Rc<RefCell<Ui>>, inspector: Inspector) {
    if let Some(display) = gdk::Display::default() {
        let sheet = gtk::CssProvider::new();
        sheet.load_from_string(CSS);
        // Above the generated classes (APPLICATION + 1) and the user's sheet.
        let prio = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
        gtk::style_context_add_provider_for_display(&display, &sheet, prio);
    }
    let (tx, rx) = async_channel::unbounded::<InspectCommand>();
    inspector.attach(InspectControl::new(move |c| tx.send_blocking(c).is_ok()));
    ui.borrow_mut().inspect = Some(Inspect {
        inspector,
        ui: Rc::downgrade(ui),
        highlight: None,
        picking: false,
        hover: None,
        swallow_release: false,
        marked: None,
        tag: None,
        reported: None,
        hooked: HashMap::new(),
        pending: HashMap::new(),
        windows: Vec::new(),
    });
    let weak = Rc::downgrade(ui);
    glib::spawn_future_local(async move {
        while let Ok(c) = rx.recv().await {
            let Some(ui) = weak.upgrade() else { break };
            let mut ui = ui.borrow_mut();
            ui.with_inspect(|ins, ui| {
                match c {
                    InspectCommand::Highlight(h) => ins.highlight = h,
                    InspectCommand::Pick(on) => {
                        ins.picking = on;
                        ins.hover = None;
                    }
                }
                ins.refresh(ui);
            });
        }
    });
}

impl Ui {
    /// Runs `f` with the inspector, when there is one, and the rest of `self`.
    pub(crate) fn with_inspect(&mut self, f: impl FnOnce(&mut Inspect, &Ui)) {
        if let Some(mut ins) = self.inspect.take() {
            f(&mut ins, self);
            self.inspect = Some(ins);
        }
    }

    /// Before a frame of patches is applied.
    pub(crate) fn inspect_before(&mut self, slot: usize) {
        if let Some(ins) = &mut self.inspect {
            ins.pending.entry(slot).or_insert_with(Instant::now);
        }
    }

    /// After frames were applied: new windows are hooked, the window list
    /// is told when it changed, and the outline follows its node.
    pub(crate) fn inspect_after(&mut self) {
        self.with_inspect(|ins, ui| {
            ins.hook(ui);
            let windows = window_infos(ui);
            if windows != ins.windows {
                ins.inspector.set_windows(windows.clone());
                ins.windows = windows;
            }
            ins.refresh(ui);
        });
    }
}

impl Inspect {
    fn target(&self) -> Option<(usize, NodeId)> {
        if self.picking { self.hover.or(self.highlight) } else { self.highlight }
    }

    /// Mark the target, place its tag, report its bounds, and set each
    /// window's cursor for picking.
    fn refresh(&mut self, ui: &Ui) {
        for w in self.hooked.values() {
            w.set_cursor_from_name(self.picking.then_some("crosshair"));
        }
        let target = self.target();
        let found = target.and_then(|(slot, id)| {
            let widget = ui.nodes.get(&(slot, id))?.widget.clone();
            let window = ui.windows.get(&WinKey::Surface(slot))?.window.clone();
            Some((slot, id, widget, window))
        });
        let widget = found.as_ref().map(|f| f.2.clone());
        if self.marked != widget {
            if let Some(old) = self.marked.take() {
                old.remove_css_class(MARK);
            }
            if let Some(w) = &widget {
                w.add_css_class(MARK);
            }
            self.marked = widget;
        }
        let Some((slot, id, widget, window)) = found else {
            self.hide_tag();
            return;
        };
        let content = window.child();
        let (Some(inner), Some(outer)) = (
            content.as_ref().and_then(|c| widget.compute_bounds(c)),
            widget.compute_bounds(&window),
        ) else {
            // Not laid out yet: the next painted frame tries again.
            self.hide_tag();
            return;
        };
        let rect = [inner.x(), inner.y(), inner.width(), inner.height()].map(|v| v.round() as i32);
        if self.reported != Some((slot, id, rect)) {
            self.reported = Some((slot, id, rect));
            self.inspector.measured(slot, id, rect.map(|v| v as f32));
        }
        let kind = ui.trees[slot].get(id).map(|r| r.kind.as_str()).unwrap_or_default();
        let text = format!("{kind} #{id}  {}×{}", rect[2], rect[3]);
        let at = gdk::Rectangle::new(
            outer.x().round() as i32,
            outer.y().round() as i32,
            (outer.width().round() as i32).max(1),
            (outer.height().round() as i32).max(1),
        );
        self.show_tag(&window, &text, at);
    }

    fn show_tag(&mut self, window: &gtk::Window, text: &str, at: gdk::Rectangle) {
        if self.tag.as_ref().is_some_and(|t| &t.window != window) {
            self.hide_tag();
            if let Some(t) = self.tag.take() {
                t.popover.unparent();
            }
        }
        let tag = self.tag.get_or_insert_with(|| {
            let label = gtk::Label::new(None);
            let popover = gtk::Popover::new();
            popover.add_css_class(TAG);
            popover.set_has_arrow(false);
            popover.set_autohide(false);
            popover.set_can_focus(false);
            popover.set_can_target(false);
            popover.set_position(gtk::PositionType::Top);
            popover.set_child(Some(&label));
            popover.set_parent(window);
            Tag { window: window.clone(), popover, label, at: None }
        });
        if tag.label.text() != text {
            tag.label.set_text(text);
        }
        if tag.at != Some(at) {
            tag.popover.set_pointing_to(Some(&at));
            tag.at = Some(at);
            if tag.popover.is_visible() {
                tag.popover.present();
            }
        }
        if !tag.popover.is_visible() && window.is_visible() {
            tag.popover.popup();
        }
    }

    fn hide_tag(&mut self) {
        if let Some(t) = &mut self.tag
            && t.popover.is_visible()
        {
            t.popover.popdown();
            t.at = None;
        }
    }

    /// Give each new window its picker and frame-clock hook.
    fn hook(&mut self, ui: &Ui) {
        self.hooked
            .retain(|&slot, w| ui.windows.get(&WinKey::Surface(slot)).is_some_and(|win| &win.window == w));
        for (&key, win) in &ui.windows {
            // A popup's nodes are picked in the surface that holds them.
            let WinKey::Surface(slot) = key else { continue };
            if self.hooked.contains_key(&slot) {
                continue;
            }
            let window = win.window.clone();
            window.add_controller(self.picker(slot, &window));
            window.add_controller(self.enterer(slot, &window));
            let weak = self.ui.clone();
            let painted = move |clock: &gdk::FrameClock| {
                let _ = clock;
                if let Some(ui) = weak.upgrade()
                    && let Ok(mut ui) = ui.try_borrow_mut()
                {
                    ui.with_inspect(|ins, ui| ins.painted(ui, slot));
                }
            };
            match window.frame_clock() {
                Some(clock) => {
                    clock.connect_after_paint(painted);
                }
                None => {
                    window.connect_realize(move |w| {
                        if let Some(clock) = w.frame_clock() {
                            clock.connect_after_paint(painted.clone());
                        }
                    });
                }
            }
            self.hooked.insert(slot, window);
        }
    }

    /// A frame of the slot's window was painted.
    fn painted(&mut self, ui: &Ui, slot: usize) {
        if let Some(since) = self.pending.remove(&slot) {
            self.inspector.rendered(slot, false, since.elapsed());
            if let Some(win) = ui.windows.get(&WinKey::Surface(slot))
                && root_kind(ui, slot) == Some(styled::SURFACE)
            {
                let w = &win.window;
                self.inspector.drawn(slot, [w.width() as f32, w.height() as f32]);
            }
        }
        if self.target().is_some_and(|(s, _)| s == slot) {
            self.refresh(ui);
        }
    }

    /// Takes the window's pointer events while picking: hover names the node
    /// under the pointer, a left press picks it, a right press cancels.
    fn picker(&self, slot: usize, window: &gtk::Window) -> gtk::EventControllerLegacy {
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.ui.clone();
        let win = window.downgrade();
        legacy.connect_event(move |_, event| {
            let (Some(ui), Some(window)) = (weak.upgrade(), win.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let Ok(mut ui) = ui.try_borrow_mut() else {
                return glib::Propagation::Proceed;
            };
            let mut stop = false;
            ui.with_inspect(|ins, ui| stop = ins.pointer(ui, slot, &window, event));
            if stop { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        legacy
    }

    /// A pointer that lands on the window (a warp, a window mapped under it)
    /// gets an enter and no motion, and the legacy controller never sees
    /// crossings: hover from the enter too.
    fn enterer(&self, slot: usize, window: &gtk::Window) -> gtk::EventControllerMotion {
        let motion = gtk::EventControllerMotion::new();
        let weak = self.ui.clone();
        let win = window.downgrade();
        motion.connect_enter(move |_, x, y| {
            let (Some(ui), Some(window)) = (weak.upgrade(), win.upgrade()) else { return };
            let Ok(mut ui) = ui.try_borrow_mut() else { return };
            // Widget coordinates; `node_at` takes the surface's.
            let (sx, sy) = window.surface_transform();
            ui.with_inspect(|ins, ui| {
                if ins.picking {
                    ins.hover_at(ui, slot, &window, x + sx, y + sy);
                }
            });
        });
        motion
    }

    /// Hover the node under a point of the window's surface, while picking.
    fn hover_at(&mut self, ui: &Ui, slot: usize, window: &gtk::Window, x: f64, y: f64) {
        if let Some(node) = self.node_at(ui, slot, window, x, y)
            && self.hover != Some((slot, node))
        {
            self.hover = Some((slot, node));
            self.inspector.picked(slot, Some(node), false);
            self.refresh(ui);
        }
    }

    /// Whether the event is taken.
    fn pointer(&mut self, ui: &Ui, slot: usize, window: &gtk::Window, event: &gdk::Event) -> bool {
        use gdk::EventType as E;
        let kind = event.event_type();
        if !self.picking {
            if self.swallow_release && kind == E::ButtonRelease {
                self.swallow_release = false;
                return true;
            }
            return false;
        }
        let at = || {
            let (x, y) = event.position()?;
            self.node_at(ui, slot, window, x, y)
        };
        match kind {
            E::MotionNotify => {
                if let Some((x, y)) = event.position() {
                    self.hover_at(ui, slot, window, x, y);
                }
            }
            E::ButtonPress => {
                let button = event.downcast_ref::<gdk::ButtonEvent>().map_or(0, |b| b.button());
                match button {
                    gdk::BUTTON_PRIMARY => {
                        let Some(node) = at() else { return true };
                        self.picking = false;
                        self.hover = None;
                        self.highlight = Some((slot, node));
                        self.swallow_release = true;
                        self.inspector.picked(slot, Some(node), true);
                    }
                    gdk::BUTTON_SECONDARY => {
                        self.picking = false;
                        self.hover = None;
                        self.swallow_release = true;
                        self.inspector.picked(slot, None, true);
                    }
                    _ => return true,
                }
                self.refresh(ui);
            }
            E::ButtonRelease
            | E::Scroll
            | E::TouchBegin
            | E::TouchUpdate
            | E::TouchEnd
            | E::TouchCancel
            | E::TouchpadSwipe
            | E::TouchpadPinch
            | E::TouchpadHold => {}
            _ => return false,
        }
        true
    }

    /// The innermost node of the slot under a point of the window's surface.
    fn node_at(&self, ui: &Ui, slot: usize, window: &gtk::Window, x: f64, y: f64) -> Option<NodeId> {
        let (sx, sy) = window.surface_transform();
        let flags = gtk::PickFlags::INSENSITIVE | gtk::PickFlags::NON_TARGETABLE;
        let hit = window.pick(x - sx, y - sy, flags)?;
        let by_widget: HashMap<&gtk::Widget, NodeId> = ui
            .nodes
            .iter()
            .filter(|((s, _), _)| *s == slot)
            .map(|((_, id), n)| (&n.widget, *id))
            .collect();
        let tag = self.tag.as_ref().map(|t| t.popover.upcast_ref::<gtk::Widget>());
        let mut at = Some(hit);
        while let Some(w) = at {
            if Some(&w) == tag {
                return None;
            }
            if let Some(id) = by_widget.get(&w) {
                return Some(*id);
            }
            at = w.parent();
        }
        None
    }
}

/// One entry per open window, from its root's props; on Linux the
/// layer-shell fields are read back from the surface.
fn window_infos(ui: &Ui) -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = ui
        .windows
        .iter()
        .filter_map(|(&key, win)| {
            let WinKey::Surface(slot) = key else { return None };
            let r = ui.trees[slot].root().and_then(|id| ui.trees[slot].get(id))?;
            let native = r.kind == styled::WINDOW;
            let mut info = WindowInfo {
                slot,
                popup: None,
                native,
                layer: str_of(r, "layer").unwrap_or("top").to_string(),
                anchors: ["top", "right", "bottom", "left"].map(|e| anchored(r, e)),
                size: [
                    f32_of(r, "width").unwrap_or(if native { 800.0 } else { 0.0 }),
                    f32_of(r, "height").unwrap_or(if native { 600.0 } else { 0.0 }),
                ],
                margin: sides_of(r, "margin").unwrap_or([0.0; 4]),
                overlay: r.props.contains_key("on_dismiss"),
                keyboard: native,
            };
            read_back(&win.window, &mut info);
            Some(info)
        })
        .collect();
    out.sort_by_key(|w| w.slot);
    out
}

#[cfg(target_os = "linux")]
fn read_back(window: &gtk::Window, info: &mut WindowInfo) {
    use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
    if !window.is_layer_window() {
        return;
    }
    info.layer = match window.layer() {
        Layer::Background => "background",
        Layer::Bottom => "bottom",
        Layer::Overlay => "overlay",
        _ => "top",
    }
    .to_string();
    let edges = [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left];
    info.anchors = edges.map(|e| window.is_anchor(e));
    info.margin = edges.map(|e| window.margin(e) as f32);
    info.keyboard = window.keyboard_mode() != KeyboardMode::None;
}

#[cfg(not(target_os = "linux"))]
fn read_back(_window: &gtk::Window, _info: &mut WindowInfo) {}

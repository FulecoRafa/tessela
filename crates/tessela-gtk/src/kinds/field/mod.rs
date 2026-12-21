//! The text fields, `Input` and `TextArea`: a widget of Tessela's own that
//! draws `tessela_view::edit` with Pango, as GPUI's `field.rs` does.
//!
//! Why not `gtk::Text` or `gtk::TextView`: what a field does is decided in
//! `edit.rs`, not by the toolkit. The echo rule (`Field::reconcile`, ADR
//! 0025), undo steps and their limits, what each key means
//! (`edit::command`), word and line selection, the secret's mask: GPUI only
//! draws that model and feeds it events. GTK's own widgets have their own
//! undo, key bindings, selection, focus moves and placeholder, which would
//! have to be turned off one by one and would still differ. Drawing the
//! same model keeps the behavior the same and its tests shared; GTK brings
//! the input method (`gtk::IMMulticontext`, text-input-v3 on Wayland), the
//! clipboard and the text shaping.

mod keys;

use std::cell::{Ref, RefMut};
use std::ops::Range;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, pango};
use serde_json::json;
use taffy::prelude::*;
use taffy::{Overflow, Point};
use tessela_host::Slot;
use tessela_view::Handler;
use tessela_view::edit::{self, Command, Field, Motion, Unit};

use super::Sync;
use crate::events::{self, Live};
use crate::props::{bool_of, f32_of, str_of};

/// The caret is on for this long, then off as long.
const BLINK: Duration = Duration::from_millis(500);
const CARET: f32 = 1.5;
/// GPUI's default line height, in ems: an `Input`'s.
const PHI: f32 = std::f32::consts::GOLDEN_RATIO;
/// A `TextArea`'s line height, in ems.
const AREA_LINE: f32 = 1.4;
/// Lines a wheel notch scrolls.
const WHEEL_LINES: f32 = 3.0;
const SCALE: f32 = pango::SCALE as f32;

/// What the widget keeps between events.
pub(crate) struct State {
    field: Field,
    slot: Slot,
    live: Live,
    /// A `TextArea`.
    lines: bool,
    secret: bool,
    size: f32,
    rows: usize,
    placeholder: String,
    /// Theme colors by their `@define-color` name, looked up when drawn so
    /// they follow a scheme switch.
    placeholder_color: String,
    caret_color: String,
    /// How far an `Input` is scrolled left, and a `TextArea` down.
    scroll: f32,
    scroll_y: f32,
    /// Scroll a `TextArea` to the caret when next drawn: after the user typed,
    /// moved or clicked, not after the wheel or the guest.
    follow: bool,
    /// The left button went down, selecting by this unit from this range.
    selecting: Option<(Unit, Range<usize>)>,
    /// Where up and down started, across the rows of a `TextArea`.
    goal_x: Option<f32>,
    blink_from: Instant,
    /// The last press, to count clicks: when, where and how many.
    last_press: Option<(u32, f64, f64, u32)>,
    /// Where the input method was told the caret is.
    told_cursor: Option<(i32, i32, i32, i32)>,
    synced: bool,
}

impl State {
    fn line_height(&self) -> f32 {
        self.size * if self.lines { AREA_LINE } else { PHI }
    }

    /// Where an offset of the text is in what is drawn.
    fn drawn(&self, at: usize) -> usize {
        if self.secret { self.field.edit.to_masked(at) } else { at }
    }

    fn text_at(&self, at: usize) -> usize {
        if self.secret { self.field.edit.from_masked(at) } else { at }
    }

    /// What is drawn, with no way back to the text for a secret.
    fn display(&self) -> String {
        let e = &self.field.edit;
        if self.secret {
            e.masked()
        } else if self.lines {
            // A tab is drawn as a space: the same length, so offsets hold.
            e.text().replace('\t', " ")
        } else {
            e.text().to_string()
        }
    }

    fn marked_drawn(&self) -> Option<Range<usize>> {
        self.field.edit.marked().map(|m| self.drawn(m.start)..self.drawn(m.end))
    }

    fn caret_on(&self) -> bool {
        (self.blink_from.elapsed().as_millis() / BLINK.as_millis()).is_multiple_of(2)
    }
}

mod imp {
    use std::cell::{OnceCell, RefCell};

    use gtk::subclass::prelude::*;
    use gtk::{glib, prelude::*};

    #[derive(Default)]
    pub struct TextField {
        pub(crate) state: RefCell<Option<super::State>>,
        /// The input method, and the one a secret uses: compose and dead
        /// keys in-process, nothing for a daemon.
        pub ims: OnceCell<(gtk::IMMulticontext, gtk::IMContextSimple)>,
        pub blink: RefCell<Option<glib::SourceId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TextField {
        const NAME: &'static str = "TesselaTextField";
        type Type = super::TextField;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("tessela-field");
            klass.set_accessible_role(gtk::AccessibleRole::TextBox);
        }
    }

    impl ObjectImpl for TextField {
        fn dispose(&self) {
            if let Some(id) = self.blink.take() {
                id.remove();
            }
            if let Some((multi, simple)) = self.ims.get() {
                multi.set_client_widget(None::<&gtk::Widget>);
                simple.set_client_widget(None::<&gtk::Widget>);
            }
        }
    }

    impl WidgetImpl for TextField {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (min, nat) = self.obj().measure_text(orientation, for_size);
            (min, nat, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }
    }
}

glib::wrapper! {
    pub struct TextField(ObjectSubclass<imp::TextField>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

/// What `sync` hands the widget.
struct Props<'a> {
    value: Option<&'a str>,
    secret: bool,
    size: f32,
    rows: usize,
    placeholder: &'a str,
    placeholder_color: String,
    caret_color: String,
    autofocus: bool,
}

/// The `sync` of both kinds.
pub(crate) fn sync(cx: &mut Sync, lines: bool) {
    let r = cx.r;
    let w = cx.part::<TextField>().clone();
    let size = f32_of(r, "size").unwrap_or(13.0);
    let rows = f32_of(r, "rows").map_or(3, |n| n.max(0.0) as usize).clamp(1, 200);
    let color = str_of(r, "color").unwrap_or("$text").to_string();
    let color = cx.color(&color);
    let named = |s: String| s.trim_start_matches('@').to_string();
    let placeholder_color = named(cx.styles.token_or("textFaint", 0x707a8c));
    let caret_color = named(cx.styles.token_or("yellow", 0xffcc66));
    w.set_props(Props {
        value: str_of(r, "value"),
        secret: bool_of(r, "secret") && !lines,
        size,
        rows,
        placeholder: str_of(r, "placeholder").unwrap_or_default(),
        placeholder_color,
        caret_color,
        autofocus: bool_of(r, "autofocus"),
    });
    cx.decl.add(format!("font-size: {size}px; color: {color};"));
    cx.item.flex_grow = 1.0;
    cx.item.min_size.width = Dimension::length(20.0);
    cx.item.overflow = Point { x: Overflow::Hidden, y: Overflow::Hidden };
    if lines {
        cx.item.size.width = Dimension::percent(1.0);
        cx.item.min_size.height = Dimension::length(size * AREA_LINE * rows as f32);
    }
}

fn has(live: &Live, prop: &str) -> bool {
    live.borrow().get(prop).and_then(Handler::from_value).is_some()
}

impl TextField {
    pub(crate) fn new(slot: &Slot, live: &Live, lines: bool) -> Self {
        let w: Self = glib::Object::new();
        *w.imp().state.borrow_mut() = Some(State {
            field: if lines { Field::multiline("") } else { Field::new("") },
            slot: slot.clone(),
            live: live.clone(),
            lines,
            secret: false,
            size: 13.0,
            rows: 3,
            placeholder: String::new(),
            placeholder_color: String::new(),
            caret_color: String::new(),
            scroll: 0.0,
            scroll_y: 0.0,
            follow: false,
            selecting: None,
            goal_x: None,
            blink_from: Instant::now(),
            last_press: None,
            told_cursor: None,
            synced: false,
        });
        w.set_focusable(true);
        w.set_focus_on_click(true);
        w.set_overflow(gtk::Overflow::Hidden);
        w.set_cursor_from_name(Some("text"));
        w.add_css_class("tessela");
        w.input_methods();
        w.keys();
        w.mouse();
        w.wheel();
        w.focus_events();
        w
    }

    fn st(&self) -> RefMut<'_, State> {
        RefMut::map(self.imp().state.borrow_mut(), |s| s.as_mut().expect("made"))
    }

    fn st_ref(&self) -> Ref<'_, State> {
        Ref::map(self.imp().state.borrow(), |s| s.as_ref().expect("made"))
    }

    fn im(&self) -> gtk::IMContext {
        let (multi, simple) = self.imp().ims.get().expect("made");
        if self.st_ref().secret { simple.clone().upcast() } else { multi.clone().upcast() }
    }

    fn focused(&self) -> bool {
        self.is_focus()
    }

    fn set_props(&self, p: Props) {
        let focused = self.focused();
        let (first, replaced, secret_changed);
        {
            let mut s = self.st();
            first = !s.synced;
            if first {
                let value = p.value.unwrap_or_default();
                s.field = if s.lines { Field::multiline(value) } else { Field::new(value) };
                s.synced = true;
            }
            secret_changed = s.secret != p.secret;
            s.secret = p.secret;
            s.size = p.size;
            s.rows = p.rows;
            s.placeholder = p.placeholder.to_string();
            s.placeholder_color = p.placeholder_color;
            s.caret_color = p.caret_color;
            let marked = s.field.edit.marked().is_some();
            replaced = match p.value {
                Some(v) if !first && s.field.reconcile(v, focused) => {
                    // Another text: from its top, unless the user is in it.
                    if focused {
                        s.follow = true;
                    } else {
                        s.scroll_y = 0.0;
                    }
                    marked
                }
                _ => false,
            };
        }
        if first && p.autofocus {
            let w = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(w) = w.upgrade() {
                    w.grab_focus();
                }
            });
        }
        if focused && secret_changed {
            let (multi, simple) = self.imp().ims.get().expect("made");
            let (from, to): (gtk::IMContext, gtk::IMContext) = if p.secret {
                (multi.clone().upcast(), simple.clone().upcast())
            } else {
                (simple.clone().upcast(), multi.clone().upcast())
            };
            from.focus_out();
            to.focus_in();
        }
        // The guest replaced what was being composed: the input method starts over.
        if replaced && focused {
            self.im().reset();
        }
        self.queue_resize();
        self.queue_draw();
    }

    // -------------------------------------------------------------- the guest

    /// After an edit: tell the guest if the value changed, and redraw with
    /// the caret on and in view.
    fn edited(&self) {
        let (change, slot, live) = {
            let mut s = self.st();
            s.blink_from = Instant::now();
            s.follow = true;
            (s.field.take_change(), s.slot.clone(), s.live.clone())
        };
        if let Some(value) = change {
            events::send(&slot, &live, "on_change", json!({ "value": value }));
        }
        self.restart_blink();
        self.queue_resize();
        self.queue_draw();
    }

    /// A key that is not the field's: `on_key`, or with none, Escape leaves.
    fn to_guest(&self, name: &str, key: &str) {
        let (slot, live) = {
            let s = self.st_ref();
            (s.slot.clone(), s.live.clone())
        };
        if has(&live, "on_key") {
            let value = {
                let mut s = self.st();
                s.field.asked();
                s.field.edit.committed()
            };
            events::send(&slot, &live, "on_key", json!({ "key": name, "value": value }));
        } else if key == "escape"
            && let Some(root) = self.root()
        {
            root.set_focus(None::<&gtk::Widget>);
        }
    }

    // ------------------------------------------------------------------ keys

    fn keys(&self) {
        let c = gtk::EventControllerKey::new();
        let weak = self.downgrade();
        c.connect_key_pressed(move |c, keyval, keycode, state| match weak.upgrade() {
            Some(w) => w.key_pressed(c, keyval, keycode, state),
            None => glib::Propagation::Proceed,
        });
        let weak = self.downgrade();
        c.connect_key_released(move |c, _, _, _| {
            if let (Some(w), Some(e)) = (weak.upgrade(), c.current_event()) {
                w.im().filter_keypress(&e);
            }
        });
        self.add_controller(c);
    }

    fn key_pressed(
        &self,
        c: &gtk::EventControllerKey,
        keyval: gdk::Key,
        keycode: u32,
        state: gdk::ModifierType,
    ) -> glib::Propagation {
        use glib::Propagation::{Proceed, Stop};
        let event = c.current_event();
        let filtered = |w: &Self| event.as_ref().is_some_and(|e| w.im().filter_keypress(e));
        // While composing, every key is the input method's first. No borrow
        // of the state may be held here: the input method answers at once.
        let composing = self.st_ref().field.edit.marked().is_some();
        if composing && filtered(self) {
            return Stop;
        }
        let ks = keys::Keystroke::new(keyval, keycode, state);
        let lines = self.st_ref().lines;
        let command = edit::command(&ks.key, ks.mods(), lines);
        // Text takes the input method's path, where dead keys and composing
        // also arrive.
        if command == Command::Type {
            return if filtered(self) { Stop } else { Proceed };
        }
        let vertical = matches!(command, Command::Move { motion, .. } if motion.vertical());
        if !vertical {
            self.st().goal_x = None;
        }
        let name = ks.name();
        match command {
            Command::Type => {}
            Command::Guest => self.to_guest(&name, &ks.key),
            Command::Move { motion, extend } => {
                // Up and down in a text area go by the rows drawn, which the
                // model does not know of.
                let (lh, page) = (self.st_ref().line_height(), self.height() as f32);
                let delta = match motion {
                    _ if !lines => None,
                    Motion::Up => Some(-lh),
                    Motion::Down => Some(lh),
                    Motion::PageUp => Some(-(page - lh).max(lh)),
                    Motion::PageDown => Some((page - lh).max(lh)),
                    _ => None,
                };
                match delta.map(|d| (d, self.row_by(d))) {
                    Some((d, at)) => {
                        let max = self.max_scroll_y();
                        let mut s = self.st();
                        s.field.edit.unmark();
                        s.field.edit.place(at, extend);
                        if matches!(motion, Motion::PageUp | Motion::PageDown) {
                            s.scroll_y = (s.scroll_y + d).clamp(0.0, max);
                        }
                    }
                    None => self.st().field.edit.go(motion, extend),
                }
                self.edited();
            }
            Command::Delete(motion) => {
                self.st().field.edit.delete(motion);
                self.edited();
            }
            Command::SelectAll => {
                self.st().field.edit.select_all();
                self.edited();
            }
            Command::Undo | Command::Redo => {
                let done = {
                    let edit = &mut self.st().field.edit;
                    if command == Command::Undo { edit.undo() } else { edit.redo() }
                };
                if done {
                    self.edited();
                } else {
                    self.to_guest(&name, &ks.key);
                }
            }
            Command::Newline => {
                self.st().field.edit.insert("\n");
                self.edited();
            }
            Command::Copy | Command::Cut => {
                let copied = {
                    let s = self.st_ref();
                    s.field.edit.copyable(s.secret).map(str::to_string)
                };
                match copied {
                    None => self.to_guest(&name, &ks.key),
                    Some(text) => {
                        self.clipboard().set_text(&text);
                        if command == Command::Cut {
                            self.st().field.edit.paste("");
                            self.edited();
                        }
                    }
                }
            }
            Command::Paste => {
                let clipboard = self.clipboard();
                let weak = self.downgrade();
                let key = ks.key.clone();
                glib::spawn_future_local(async move {
                    let text = clipboard.read_text_future().await.ok().flatten();
                    let Some(w) = weak.upgrade() else {
                        return;
                    };
                    match text {
                        None => w.to_guest(&name, &key),
                        Some(text) => {
                            let text = if lines { &text } else { edit::first_line(&text) };
                            w.st().field.edit.paste(text);
                            w.edited();
                        }
                    }
                });
            }
            Command::Submit => {
                self.st().field.edit.unmark();
                self.edited();
                let (slot, live) = {
                    let s = self.st_ref();
                    (s.slot.clone(), s.live.clone())
                };
                if has(&live, "on_submit") {
                    let value = {
                        let mut s = self.st();
                        s.field.asked();
                        s.field.edit.committed()
                    };
                    events::send(&slot, &live, "on_submit", json!({ "value": value }));
                }
            }
        }
        Stop
    }

    // ---------------------------------------------------------------- mouse

    /// A click places the caret, Shift extends to it, a second selects the
    /// word, a third the line and a fourth everything. A drag after any of
    /// them goes on selecting by the same unit, also outside the field.
    fn mouse(&self) {
        let g = gtk::GestureDrag::new();
        g.set_button(gdk::BUTTON_PRIMARY);
        let weak = self.downgrade();
        g.connect_drag_begin(move |g, x, y| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            // A press in a field is the field's: no `Box` around it drags or
            // clicks.
            g.set_state(gtk::EventSequenceState::Claimed);
            let shift = g.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
            let clicks = w.count_click(g.current_event_time(), x, y);
            w.press(clicks, x, y, shift);
        });
        let weak = self.downgrade();
        g.connect_drag_update(move |g, dx, dy| {
            if let (Some(w), Some((x, y))) = (weak.upgrade(), g.start_point()) {
                w.drag_to(x + dx, y + dy);
            }
        });
        let weak = self.downgrade();
        g.connect_drag_end(move |_, _, _| {
            if let Some(w) = weak.upgrade() {
                w.st().selecting = None;
            }
        });
        self.add_controller(g);
    }

    /// Presses close in time and place count up, as GTK's own do.
    fn count_click(&self, time: u32, x: f64, y: f64) -> u32 {
        let settings = gtk::Settings::default();
        let (most, far) = settings.map_or((400, 5.0), |s| {
            (s.gtk_double_click_time().max(0) as u32, s.gtk_double_click_distance() as f64)
        });
        let mut s = self.st();
        let n = match s.last_press {
            Some((t, px, py, n))
                if time.wrapping_sub(t) <= most && (x - px).abs() <= far && (y - py).abs() <= far =>
            {
                n + 1
            }
            _ => 1,
        };
        s.last_press = Some((time, x, y, n));
        n
    }

    fn press(&self, clicks: u32, x: f64, y: f64, shift: bool) {
        if !self.focused() {
            self.grab_focus();
        }
        // What was being composed stays, as typed; the input method lets go.
        if self.st_ref().field.edit.marked().is_some() {
            self.st().field.edit.unmark();
            self.im().reset();
        }
        let at = self.offset_at(x as f32, y as f32);
        {
            let mut s = self.st();
            let edit = &mut s.field.edit;
            edit.unmark();
            s.selecting = match clicks {
                0 | 1 => {
                    let edit = &mut s.field.edit;
                    edit.place(at, shift);
                    Some((Unit::Grapheme, edit.selection()))
                }
                2 | 3 => {
                    let unit = if clicks == 2 { Unit::Word } else { Unit::Line };
                    let edit = &mut s.field.edit;
                    let range = edit.unit_at(at, unit);
                    edit.select_units(range.clone(), at, unit);
                    Some((unit, range))
                }
                _ => {
                    s.field.edit.select_all();
                    None
                }
            };
            s.goal_x = None;
        }
        self.edited();
    }

    fn drag_to(&self, x: f64, y: f64) {
        let Some((unit, origin)) = self.st_ref().selecting.clone() else {
            return;
        };
        let at = self.offset_at(x as f32, y as f32);
        let mut s = self.st();
        let before = s.field.edit.selection();
        match unit {
            Unit::Grapheme => s.field.edit.place(at, true),
            unit => s.field.edit.select_units(origin, at, unit),
        }
        if s.field.edit.selection() != before {
            s.follow = true;
            drop(s);
            self.queue_draw();
        }
    }

    /// The mouse wheel scrolls a text area; at either end it goes on to
    /// whatever scrolls around it.
    fn wheel(&self) {
        let c = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = self.downgrade();
        c.connect_scroll(move |c, _, dy| {
            let Some(w) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let (lines, lh, from) = {
                let s = w.st_ref();
                (s.lines, s.line_height(), s.scroll_y)
            };
            if !lines {
                return glib::Propagation::Proceed;
            }
            let dy = match c.unit() {
                gdk::ScrollUnit::Wheel => dy as f32 * WHEEL_LINES * lh,
                _ => dy as f32,
            };
            let to = (from + dy).clamp(0.0, w.max_scroll_y());
            if to == from {
                return glib::Propagation::Proceed;
            }
            {
                let mut s = w.st();
                s.scroll_y = to;
                s.follow = false;
            }
            w.queue_draw();
            glib::Propagation::Stop
        });
        self.add_controller(c);
    }

    // ---------------------------------------------------------------- focus

    fn focus_events(&self) {
        let c = gtk::EventControllerFocus::new();
        let weak = self.downgrade();
        c.connect_enter(move |_| {
            if let Some(w) = weak.upgrade() {
                w.im().focus_in();
                w.st().blink_from = Instant::now();
                w.restart_blink();
                // The placeholder gives way to the text and caret.
                w.queue_resize();
                w.queue_draw();
            }
        });
        let weak = self.downgrade();
        c.connect_leave(move |_| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            w.stop_blink();
            // Focus went while composing: what was composed is what was typed.
            // Before the input method hears it, or its empty preedit would
            // take the text away.
            let (change, slot, live) = {
                let mut s = w.st();
                s.told_cursor = None;
                if s.field.edit.marked().is_some() {
                    s.field.edit.unmark();
                    (s.field.take_change(), s.slot.clone(), s.live.clone())
                } else {
                    (None, s.slot.clone(), s.live.clone())
                }
            };
            w.im().focus_out();
            if let Some(value) = change {
                events::send(&slot, &live, "on_change", json!({ "value": value }));
            }
            w.queue_resize();
            w.queue_draw();
        });
        self.add_controller(c);
    }

    fn restart_blink(&self) {
        self.stop_blink();
        if !self.focused() {
            return;
        }
        let weak = self.downgrade();
        let id = glib::timeout_add_local(BLINK, move || match weak.upgrade() {
            Some(w) => {
                w.queue_draw();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        self.imp().blink.replace(Some(id));
    }

    fn stop_blink(&self) {
        if let Some(id) = self.imp().blink.take() {
            id.remove();
        }
    }

    // --------------------------------------------------------- input method

    fn input_methods(&self) {
        let multi = gtk::IMMulticontext::new();
        let simple = gtk::IMContextSimple::new();
        multi.set_input_purpose(gtk::InputPurpose::FreeForm);
        simple.set_input_purpose(gtk::InputPurpose::Password);
        for im in [multi.upcast_ref::<gtk::IMContext>(), simple.upcast_ref()] {
            im.set_client_widget(Some(self));
            let weak = self.downgrade();
            im.connect_commit(move |_, text| {
                if let Some(w) = weak.upgrade() {
                    {
                        let mut s = w.st();
                        s.field.edit.replace_utf16(None, text);
                        s.goal_x = None;
                    }
                    w.edited();
                }
            });
            let weak = self.downgrade();
            im.connect_preedit_changed(move |im| {
                let Some(w) = weak.upgrade() else {
                    return;
                };
                // The caret goes after what is composed, as GPUI puts it: GPUI
                // drops text-input-v3's preedit cursor, and fcitx5 through GTK
                // reports 0 there, which would draw the caret before it all.
                let (text, ..) = im.preedit_string();
                {
                    let mut s = w.st();
                    // An input method that ends nothing being composed.
                    if text.is_empty() && s.field.edit.marked().is_none() {
                        return;
                    }
                    s.field.edit.mark_utf16(None, &text, None);
                    s.goal_x = None;
                }
                w.edited();
            });
            let weak = self.downgrade();
            im.connect_retrieve_surrounding(move |im| {
                let Some(w) = weak.upgrade() else {
                    return false;
                };
                let (text, cursor, anchor) = {
                    let s = w.st_ref();
                    if s.secret {
                        return false;
                    }
                    let e = &s.field.edit;
                    match e.marked() {
                        // What is being composed is not text around it yet.
                        Some(m) => (e.committed(), m.start, m.start),
                        None => {
                            let sel = e.selection();
                            let anchor = if e.reversed() { sel.end } else { sel.start };
                            (e.text().to_string(), e.caret(), anchor)
                        }
                    }
                };
                im.set_surrounding_with_selection(&text, cursor as i32, anchor as i32);
                true
            });
            let weak = self.downgrade();
            im.connect_delete_surrounding(move |_, offset, n| {
                let Some(w) = weak.upgrade() else {
                    return false;
                };
                {
                    let mut s = w.st();
                    if s.secret {
                        return false;
                    }
                    let e = &mut s.field.edit;
                    let from = e.marked().map_or(e.caret(), |m| m.start);
                    let start = by_chars(e.text(), from, offset);
                    let end = by_chars(e.text(), start, n);
                    let range = e.utf16_of_byte(start)..e.utf16_of_byte(end);
                    e.replace_utf16(Some(range), "");
                }
                w.edited();
                true
            });
        }
        let _ = self.imp().ims.set((multi, simple));
    }

    // ------------------------------------------------------------- geometry

    /// `text` as drawn: one line, or wrapped at `width`, each row the field's
    /// line height, what is being composed underlined.
    fn shape(&self, text: &str, lh: f32, width: Option<f32>, marked: Option<Range<usize>>) -> pango::Layout {
        let l = self.create_pango_layout(Some(text));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrInt::new_line_height_absolute((lh * SCALE).round() as i32));
        if let Some(m) = marked.filter(|m| !m.is_empty()) {
            let mut a = pango::AttrInt::new_underline(pango::Underline::Single);
            a.set_start_index(m.start as u32);
            a.set_end_index(m.end as u32);
            attrs.insert(a);
        }
        l.set_attributes(Some(&attrs));
        match width {
            Some(w) => {
                l.set_width((w.max(1.0) * SCALE) as i32);
                l.set_wrap(pango::WrapMode::WordChar);
            }
            None => {
                l.set_width(-1);
                l.set_single_paragraph_mode(true);
            }
        }
        l
    }

    /// The text of a text area at the field's width.
    fn area(&self, s: &State) -> pango::Layout {
        let width = self.width() as f32 - CARET;
        self.shape(&s.display(), s.line_height(), Some(width), s.marked_drawn())
    }

    /// The most a text area scrolls: its last row at the bottom.
    fn max_scroll_y(&self) -> f32 {
        let s = self.st_ref();
        if !s.lines {
            return 0.0;
        }
        (height(&self.area(&s)) - self.height() as f32).max(0.0)
    }

    /// The offset of the text under a point of the widget. Off either end of
    /// the field is the end of the text on that side.
    fn offset_at(&self, x: f32, y: f32) -> usize {
        let s = self.st_ref();
        let text = s.display();
        if s.lines {
            let l = self.area(&s);
            return area_index(&l, &text, x, y + s.scroll_y);
        }
        let l = self.shape(&text, s.line_height(), None, None);
        let (_, i, trailing) =
            l.xy_to_index(((x + s.scroll).max(0.0) * SCALE) as i32, (s.line_height() / 2.0 * SCALE) as i32);
        s.text_at(advance(&text, i as usize, trailing))
    }

    /// The offset `delta` above or below the caret in a text area, at the x up
    /// and down started from.
    fn row_by(&self, delta: f32) -> usize {
        let (l, text, caret, lh) = {
            let s = self.st_ref();
            (self.area(&s), s.display(), s.field.edit.caret(), s.line_height())
        };
        let (cx, cy) = pos(&l, caret);
        let x = *self.st().goal_x.get_or_insert(cx);
        let y = cy + lh / 2.0 + delta;
        if y < 0.0 {
            0
        } else if y >= height(&l) {
            text.len()
        } else {
            area_index(&l, &text, x, y)
        }
    }

    fn measure_text(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32) {
        let focused = self.focused();
        let s = self.st_ref();
        let lh = s.line_height();
        let placeholder = s.field.edit.text().is_empty() && !focused;
        let text = if placeholder { s.placeholder.clone() } else { s.display() };
        let caret = if placeholder { 0.0 } else { CARET };
        match (s.lines, orientation) {
            (false, gtk::Orientation::Horizontal) => {
                let l = self.shape(&text, lh, None, None);
                (0, (l.size().0 as f32 / SCALE + caret).ceil() as i32)
            }
            (false, _) => {
                let h = lh.round() as i32;
                (h, h)
            }
            // Its width is the field around it's; with none known, GPUI's.
            (true, gtk::Orientation::Horizontal) => (0, 200),
            (true, _) => {
                let width = if for_size >= 0 { for_size as f32 } else { 200.0 };
                let l = self.shape(&text, lh, Some(width - caret), None);
                let min = (lh * s.rows as f32).round() as i32;
                (min, (height(&l).round() as i32).max(min))
            }
        }
    }

    /// A color of the theme by its `@define-color` name.
    #[allow(deprecated)]
    fn named(&self, name: &str, fallback: u32) -> gdk::RGBA {
        self.style_context().lookup_color(name).unwrap_or_else(|| {
            let c = |shift: u32| ((fallback >> shift) & 0xff) as f32 / 255.0;
            gdk::RGBA::new(c(16), c(8), c(0), 1.0)
        })
    }

    // -------------------------------------------------------------- drawing

    fn draw(&self, snap: &gtk::Snapshot) {
        let (w, h) = (self.width() as f32, self.height() as f32);
        let focused = self.focused();
        let color = self.color();
        let (caret_name, placeholder_name) = {
            let s = self.st_ref();
            (s.caret_color.clone(), s.placeholder_color.clone())
        };
        let caret_color = self.named(&caret_name, 0xffcc66);
        let shade = gdk::RGBA::new(caret_color.red(), caret_color.green(), caret_color.blue(), 0.3);
        let rect = |x: f32, y: f32, w: f32, h: f32| graphene::Rect::new(x, y, w, h);
        snap.push_clip(&rect(0.0, 0.0, w, h));
        let mut cursor = None;
        {
            let mut s = self.st();
            let lh = s.line_height();
            if s.field.edit.text().is_empty() && !focused {
                let width = s.lines.then_some(w);
                let l = self.shape(&s.placeholder, lh, width, None);
                snap.append_layout(&l, &self.named(&placeholder_name, 0x707a8c));
            } else {
                let text = s.display();
                let sel = s.field.edit.selection();
                let selected = focused && !sel.is_empty();
                let caret = s.field.edit.caret();
                let ime_at = s.field.edit.marked().map_or(caret, |m| m.start);
                let on = focused && !selected && s.caret_on();
                if !s.lines {
                    let l = self.shape(&text, lh, None, s.marked_drawn());
                    let x = |at: usize| pos(&l, s.drawn(at)).0;
                    let (caret_x, sel_x, ime_x) = (x(caret), (x(sel.start), x(sel.end)), x(ime_at));
                    // Blurred, a field shows its start. The caret needs its
                    // width in view.
                    s.scroll = if focused {
                        edit::scroll_to_show(caret_x, s.scroll, w - CARET, l.size().0 as f32 / SCALE)
                    } else {
                        0.0
                    };
                    let left = -s.scroll;
                    if selected {
                        let (a, b) = sel_x;
                        snap.append_color(&shade, &rect(left + a, 0.0, b - a, h));
                    }
                    snap.save();
                    snap.translate(&graphene::Point::new(left, 0.0));
                    snap.append_layout(&l, &color);
                    snap.restore();
                    if on {
                        snap.append_color(&caret_color, &rect(left + caret_x, 0.0, CARET, h));
                    }
                    cursor = Some((left + ime_x, 0.0, h));
                } else {
                    let l = self.area(&s);
                    let area_h = height(&l);
                    if s.follow && focused {
                        let y = pos(&l, caret).1;
                        s.scroll_y = edit::scroll_to_show(
                            y,
                            s.scroll_y,
                            (h - lh).max(0.0),
                            (area_h - lh).max(0.0),
                        );
                    }
                    s.follow = false;
                    s.scroll_y = s.scroll_y.clamp(0.0, (area_h - h).max(0.0));
                    let top = -s.scroll_y;
                    if selected {
                        for (x0, y0, x1) in rows(&l, &text, sel, lh) {
                            snap.append_color(&shade, &rect(x0, top + y0, x1 - x0, lh));
                        }
                    }
                    snap.save();
                    snap.translate(&graphene::Point::new(0.0, top));
                    snap.append_layout(&l, &color);
                    snap.restore();
                    if on {
                        let (cx, cy) = pos(&l, caret);
                        snap.append_color(&caret_color, &rect(cx, top + cy, CARET, lh));
                    }
                    let (ix, iy) = pos(&l, ime_at);
                    cursor = Some((ix, top + iy, lh));
                }
            }
        }
        snap.pop();
        // The input method's candidates go under where the text goes in.
        if let (true, Some((x, y, h))) = (focused, cursor) {
            let r = (x.round() as i32, y.round() as i32, CARET.ceil() as i32, h.round() as i32);
            let told = self.st().told_cursor.replace(r);
            if told != Some(r) {
                self.im().set_cursor_location(&gdk::Rectangle::new(r.0, r.1, r.2, r.3));
            }
        }
    }
}

// ----------------------------------------------------------- Pango helpers

/// The top left of the row `at` is on, and its x there. An offset where a row
/// wraps is the start of the next row.
fn pos(l: &pango::Layout, at: usize) -> (f32, f32) {
    let r = l.index_to_pos(at as i32);
    (r.x() as f32 / SCALE, r.y() as f32 / SCALE)
}

fn height(l: &pango::Layout) -> f32 {
    l.size().1 as f32 / SCALE
}

/// Pango's index and trailing graphemes, as one offset.
fn advance(text: &str, at: usize, trailing: i32) -> usize {
    let at = at.min(text.len());
    text[at..]
        .char_indices()
        .nth(trailing.max(0) as usize)
        .map_or(text.len(), |(i, _)| at + i)
}

/// `n` characters on from `from`, or back when negative.
fn by_chars(text: &str, from: usize, n: i32) -> usize {
    let from = from.min(text.len());
    if n >= 0 {
        text[from..].char_indices().nth(n as usize).map_or(text.len(), |(i, _)| from + i)
    } else {
        text[..from].char_indices().rev().nth((-n - 1) as usize).map_or(0, |(i, _)| i)
    }
}

/// The offset closest to a point of a text area's text. Above it is its
/// start; below, its end. Past the end of a row that wraps is before its last
/// character, so the caret stays on the row clicked (Pango's own rule).
fn area_index(l: &pango::Layout, text: &str, x: f32, y: f32) -> usize {
    if y < 0.0 {
        return 0;
    }
    if y >= height(l) {
        return text.len();
    }
    let (_, i, trailing) = l.xy_to_index((x.max(0.0) * SCALE) as i32, (y * SCALE) as i32);
    advance(text, i as usize, trailing)
}

/// The rows that show `range` selected: x from, top, x to. A selection that
/// takes the break at the end of a line shows a little past it.
fn rows(l: &pango::Layout, text: &str, range: Range<usize>, lh: f32) -> Vec<(f32, f32, f32)> {
    let mut out = Vec::new();
    let mut it = l.iter();
    loop {
        if let Some(line) = it.line_readonly() {
            let start = line.start_index().max(0) as usize;
            let mut end = (start + line.length().max(0) as usize).min(text.len());
            if text[..end].ends_with('\n') {
                end -= 1;
            }
            let past_break = range.end > end && text[end..].starts_with('\n');
            let (a, b) = (range.start.max(start), range.end.min(end));
            if a < b || (a == b && past_break) {
                // The x where `at` ends the row: the trailing edge of the
                // character before it.
                let x = |at: usize| {
                    if at <= start {
                        return 0.0;
                    }
                    let before = text[..at].char_indices().next_back().map_or(0, |(i, _)| i);
                    line.index_to_x(before as i32, true) as f32 / SCALE
                };
                let (x0, mut x1) = (x(a), x(b));
                if past_break {
                    x1 += lh / 3.0;
                }
                let top = it.line_yrange().0 as f32 / SCALE;
                out.push((x0, top, x1));
            }
        }
        if !it.next_line() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pango_offsets_become_text_offsets() {
        assert_eq!(advance("ação", 0, 0), 0);
        assert_eq!(advance("ação", 1, 1), 3);
        assert_eq!(advance("ab", 1, 1), 2);
        assert_eq!(advance("ab", 2, 0), 2);
    }

    #[test]
    fn surrounding_text_is_counted_in_characters() {
        let t = "olá mundo";
        // Two back from after "olá" (byte 4), then three on.
        let start = by_chars(t, 4, -2);
        assert_eq!(start, 1);
        assert_eq!(by_chars(t, start, 3), 5);
        assert_eq!(by_chars(t, 0, -1), 0);
        assert_eq!(by_chars(t, 9, 5), t.len());
    }
}

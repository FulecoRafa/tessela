//! `Input`, drawn: the editing model of [`tessela_view::edit`] with pixels,
//! the platform's text input and the host's clipboard around it
//! (docs/adr/0025).
//!
//! Typed text does not come from key events. A key that produces text is left
//! alone, and the platform hands it to the [`InputHandler`] registered while
//! painting: the path dead keys and input methods take, and the only one that
//! exists for them. Without a handler they are dropped on the floor.
//!
//! The clipboard is here and not in the vocabulary. A guest learns a paste as
//! it learns a key, by the value changing, and has no way to read or write
//! the clipboard, nor to select what Ctrl+C copies.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ContentMask, DispatchPhase, Element, ElementId,
    FocusHandle, GlobalElementId, Hsla, InputHandler, InspectorElementId, InteractiveElement,
    IntoElement, KeyDownEvent, Keystroke, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, ShapedLine, SharedString, Size, Style, Styled,
    TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill, point, px, size,
};
use serde_json::json;
use tessela_host::UiEvent;
use tessela_view::edit::{self, Command, Field, Mods};
use tessela_view::{Handler, NodeId};

const CARET_WIDTH: f32 = 1.5;

/// Everything being edited, by node. Lives in the model, so it survives
/// re-renders; dropped with the node.
pub(crate) type Inputs = Rc<RefCell<HashMap<(usize, NodeId), Rc<RefCell<InputState>>>>>;

pub(crate) struct InputState {
    field: Field,
    focus: FocusHandle,
    /// The line last painted and where, to turn pixels into offsets.
    line: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    /// How far the line is scrolled left, to keep the caret in view.
    scroll: Pixels,
    /// The left button went down here and is extending the selection.
    selecting: bool,
    secret: bool,
}

impl InputState {
    /// Where an offset of the text is in the line as drawn.
    fn drawn(&self, at: usize) -> usize {
        if self.secret {
            self.field.edit.to_masked(at)
        } else {
            at
        }
    }

    /// What is drawn, with no way back to the text for a secret.
    fn display(&self) -> String {
        if self.secret {
            self.field.edit.masked()
        } else {
            self.field.edit.text().to_string()
        }
    }

    /// The offset of the text under a window position. Off either end of the
    /// field is the end of the text on that side.
    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let (Some(line), Some(bounds)) = (&self.line, self.bounds) else {
            return self.field.edit.text().len();
        };
        let at = line.closest_index_for_x(position.x - bounds.left() + self.scroll);
        if self.secret {
            self.field.edit.from_masked(at)
        } else {
            at
        }
    }
}

/// The way to the guest: its slot, or a test's list.
pub(crate) type Sink = Rc<dyn Fn(UiEvent)>;

/// An `Input`'s props, resolved.
pub(crate) struct Props {
    pub key: (usize, NodeId),
    pub element_id: ElementId,
    /// `None`, no `value` at all: the text is the Input's own.
    pub value: Option<String>,
    pub secret: bool,
    pub size: f32,
    pub color: Hsla,
    pub placeholder: String,
    pub placeholder_color: Hsla,
    pub caret: Hsla,
    pub autofocus: bool,
    pub on_change: Option<Handler>,
    pub on_submit: Option<Handler>,
    pub on_key: Option<Handler>,
    pub send: Sink,
}

/// What an edit has to reach besides the model.
#[derive(Clone)]
struct Guest {
    send: Sink,
    on_change: Option<Handler>,
}

impl Guest {
    /// Tells the guest if the value changed, and redraws.
    fn edited(&self, state: &Rc<RefCell<InputState>>, window: &mut Window) {
        let change = state.borrow_mut().field.take_change();
        if let (Some(value), Some(h)) = (change, &self.on_change) {
            (self.send)(UiEvent::new(h.clone(), json!({ "value": value })));
        }
        window.refresh();
        window.invalidate_character_coordinates();
    }
}

pub(crate) fn input(inputs: &Inputs, p: Props, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = inputs
        .borrow_mut()
        .entry(p.key)
        .or_insert_with(|| {
            let focus = cx.focus_handle();
            if p.autofocus {
                let focus = focus.clone();
                window.defer(cx, move |window, cx| window.focus(&focus, cx));
            }
            Rc::new(RefCell::new(InputState {
                field: Field::new(p.value.as_deref().unwrap_or_default()),
                focus,
                line: None,
                bounds: None,
                scroll: px(0.),
                selecting: false,
                secret: p.secret,
            }))
        })
        .clone();
    let guest = Guest {
        send: p.send.clone(),
        on_change: p.on_change.clone(),
    };
    let focus = state.borrow().focus.clone();
    let focused = focus.is_focused(window);
    {
        let mut s = state.borrow_mut();
        s.secret = p.secret;
        // Focus went while composing: what was composed is what was typed.
        if !focused && s.field.edit.marked().is_some() {
            s.field.edit.unmark();
            if let (Some(value), Some(h)) = (s.field.take_change(), &p.on_change) {
                (p.send)(UiEvent::new(h.clone(), json!({ "value": value })));
            }
        }
        if let Some(value) = &p.value {
            s.field.reconcile(value, focused);
        }
    }
    let empty = state.borrow().field.edit.text().is_empty();
    let shown: AnyElement = if empty && !focused {
        div()
            .text_color(p.placeholder_color)
            .child(p.placeholder.clone())
            .into_any_element()
    } else {
        FieldText {
            state: state.clone(),
            guest: guest.clone(),
            color: p.color,
            caret: p.caret,
        }
        .into_any_element()
    };
    let (on_press, on_keys) = (state.clone(), state);
    let press_guest = guest.clone();
    let on_submit = p.on_submit;
    let on_key = p.on_key;
    let keys_guest = guest.clone();
    div()
        .id(p.element_id)
        .track_focus(&focus)
        .flex_grow(1.0)
        .min_w(px(20.0))
        .text_size(px(p.size))
        .whitespace_nowrap()
        .overflow_hidden()
        .cursor_text()
        // A press in a field is the field's: it does not start the drag of a
        // `Box` around it, nor click one.
        .on_mouse_down(MouseButton::Left, move |e, window, cx| {
            press(&on_press, &press_guest, e, window, cx);
            cx.stop_propagation();
        })
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            let ks = &e.keystroke;
            let command = edit::command(&ks.key, mods(ks));
            // Text takes the platform's path to the handler: leave the key be.
            if command == Command::Type {
                return;
            }
            cx.stop_propagation();
            let guest = &keys_guest;
            let state = &on_keys;
            let to_guest = |window: &mut Window, cx: &mut App| match &on_key {
                Some(h) => {
                    let value = {
                        let mut s = state.borrow_mut();
                        s.field.asked();
                        s.field.edit.committed()
                    };
                    let payload = json!({ "key": key_name(ks), "value": value });
                    (guest.send)(UiEvent::new(h.clone(), payload));
                }
                None if ks.key == "escape" => window.blur(cx),
                None => {}
            };
            match command {
                Command::Type => {}
                Command::Guest => to_guest(window, cx),
                Command::Move { motion, extend } => {
                    state.borrow_mut().field.edit.go(motion, extend);
                    guest.edited(state, window);
                }
                Command::Delete(motion) => {
                    state.borrow_mut().field.edit.delete(motion);
                    guest.edited(state, window);
                }
                Command::SelectAll => {
                    state.borrow_mut().field.edit.select_all();
                    guest.edited(state, window);
                }
                Command::Copy | Command::Cut => {
                    let copied = {
                        let s = state.borrow();
                        s.field.edit.copyable(s.secret).map(str::to_string)
                    };
                    let Some(text) = copied else {
                        return to_guest(window, cx);
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    if command == Command::Cut {
                        state.borrow_mut().field.edit.insert("");
                        guest.edited(state, window);
                    }
                }
                Command::Paste => {
                    let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                        return to_guest(window, cx);
                    };
                    state
                        .borrow_mut()
                        .field
                        .edit
                        .insert(edit::first_line(&text));
                    guest.edited(state, window);
                }
                Command::Submit => {
                    state.borrow_mut().field.edit.unmark();
                    guest.edited(state, window);
                    if let Some(h) = &on_submit {
                        let mut s = state.borrow_mut();
                        s.field.asked();
                        let value = s.field.edit.committed();
                        (guest.send)(UiEvent::new(h.clone(), json!({ "value": value })));
                    }
                }
            }
        })
        .child(shown)
        .into_any_element()
}

/// A click places the caret, Shift extends to it, a second selects the word
/// and a third everything. Only the first can go on to drag. Whatever was
/// being composed stays, and the guest hears of it.
fn press(
    state: &Rc<RefCell<InputState>>,
    guest: &Guest,
    e: &MouseDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let focus = state.borrow().focus.clone();
    window.focus(&focus, cx);
    {
        let mut s = state.borrow_mut();
        let at = s.offset_at(e.position);
        s.field.edit.unmark();
        s.selecting = match e.click_count {
            1 => {
                s.field.edit.place(at, e.modifiers.shift);
                true
            }
            2 => {
                s.field.edit.select_word_at(at);
                false
            }
            _ => {
                s.field.edit.select_all();
                false
            }
        };
    }
    guest.edited(state, window);
}

fn mods(ks: &Keystroke) -> Mods {
    let m = &ks.modifiers;
    Mods {
        ctrl: m.control,
        // On macOS Option types characters; it is a modifier only when it
        // does not.
        alt: m.alt && !(cfg!(target_os = "macos") && ks.key_char.is_some()),
        shift: m.shift,
        platform: m.platform,
    }
}

/// `ctrl+shift+tab`: modifiers in a fixed order, then the key.
fn key_name(ks: &Keystroke) -> String {
    let m = &ks.modifiers;
    let mut out = String::new();
    for (on, name) in [
        (m.control, "ctrl+"),
        (m.alt, "alt+"),
        (m.shift, "shift+"),
        (m.platform, "super+"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&ks.key);
    out
}

// ---------------------------------------------------------------- the element

/// The line of a field: text, selection, caret and the handler that makes it
/// a place to type.
struct FieldText {
    state: Rc<RefCell<InputState>>,
    guest: Guest,
    color: Hsla,
    caret: Hsla,
}

struct Prepainted {
    selection: Option<Bounds<Pixels>>,
    caret: Option<Bounds<Pixels>>,
}

impl IntoElement for FieldText {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for FieldText {
    type RequestLayoutState = ShapedLine;
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ShapedLine) {
        let style = window.text_style();
        let s = self.state.borrow();
        let text = s.display();
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color: self.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // What is being composed is underlined, as everywhere.
        let runs: Vec<TextRun> = match s.field.edit.marked() {
            Some(m) => {
                let (start, end) = (s.drawn(m.start), s.drawn(m.end));
                vec![
                    TextRun {
                        len: start,
                        ..run.clone()
                    },
                    TextRun {
                        len: end - start,
                        underline: Some(UnderlineStyle {
                            color: Some(self.color),
                            thickness: px(1.0),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: text.len() - end,
                        ..run
                    },
                ]
            }
            None => vec![run],
        };
        let runs: Vec<TextRun> = runs.into_iter().filter(|r| r.len > 0).collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line =
            window
                .text_system()
                .shape_line(SharedString::from(text), font_size, &runs, None);
        // As wide as the text, unless the field around it says otherwise.
        let width = line.width() + px(CARET_WIDTH);
        let height = window.line_height();
        let layout = window.request_measured_layout(
            Style::default(),
            move |known: Size<Option<Pixels>>, _, _, _| {
                size(known.width.unwrap_or(width), known.height.unwrap_or(height))
            },
        );
        (layout, line)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        line: &mut ShapedLine,
        window: &mut Window,
        _: &mut App,
    ) -> Prepainted {
        let mut s = self.state.borrow_mut();
        let focused = s.focus.is_focused(window);
        let selection = s.field.edit.selection();
        let caret_x = line.x_for_index(s.drawn(s.field.edit.caret()));
        // Blurred, a field shows its start. The caret needs its width in view.
        s.scroll = if focused {
            px(edit::scroll_to_show(
                f32::from(caret_x),
                f32::from(s.scroll),
                f32::from(bounds.size.width) - CARET_WIDTH,
                f32::from(line.width()),
            ))
        } else {
            px(0.)
        };
        let left = bounds.left() - s.scroll;
        let x = |at: usize| left + line.x_for_index(s.drawn(at));
        let selected = focused && !selection.is_empty();
        Prepainted {
            selection: selected.then(|| {
                Bounds::from_corners(
                    point(x(selection.start), bounds.top()),
                    point(x(selection.end), bounds.bottom()),
                )
            }),
            caret: (focused && !selected).then(|| {
                Bounds::new(
                    point(left + caret_x, bounds.top()),
                    size(px(CARET_WIDTH), bounds.size.height),
                )
            }),
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        line: &mut ShapedLine,
        prepainted: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus, scroll) = {
            let s = self.state.borrow();
            (s.focus.clone(), s.scroll)
        };
        window.handle_input(
            &focus,
            FieldHandler {
                state: self.state.clone(),
                guest: self.guest.clone(),
            },
            cx,
        );
        let height = window.line_height();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(selection) = prepainted.selection {
                window.paint_quad(fill(
                    selection,
                    Hsla {
                        a: 0.3,
                        ..self.caret
                    },
                ));
            }
            let origin = point(bounds.left() - scroll, bounds.top());
            if let Err(e) = line.paint(origin, height, TextAlign::Left, None, window, cx) {
                log::warn!("input: paint: {e}");
            }
            if let Some(caret) = prepainted.caret {
                window.paint_quad(fill(caret, self.caret));
            }
        });
        {
            let mut s = self.state.borrow_mut();
            s.line = Some(line.clone());
            s.bounds = Some(bounds);
        }
        // Window-wide: a selection goes on being dragged outside the field.
        let state = self.state.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble || !state.borrow().selecting {
                return;
            }
            if e.pressed_button != Some(MouseButton::Left) {
                state.borrow_mut().selecting = false;
                return;
            }
            let mut s = state.borrow_mut();
            let at = s.offset_at(e.position);
            if at != s.field.edit.caret() {
                s.field.edit.place(at, true);
                window.refresh();
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
            if phase == DispatchPhase::Bubble {
                state.borrow_mut().selecting = false;
            }
        });
    }
}

// ------------------------------------------------------- platform text input

/// How the platform reaches a focused field: typed text, dead keys, input
/// methods and where to put their candidate windows. In UTF-16.
struct FieldHandler {
    state: Rc<RefCell<InputState>>,
    guest: Guest,
}

impl InputHandler for FieldHandler {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        let s = self.state.borrow();
        let edit = &s.field.edit;
        let selection = edit.selection();
        Some(UTF16Selection {
            range: edit.utf16_of_byte(selection.start)..edit.utf16_of_byte(selection.end),
            reversed: edit.reversed(),
        })
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        let s = self.state.borrow();
        let edit = &s.field.edit;
        edit.marked()
            .map(|m| edit.utf16_of_byte(m.start)..edit.utf16_of_byte(m.end))
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        let s = self.state.borrow();
        if s.secret {
            return None;
        }
        let (text, actual) = s.field.edit.text_utf16(range);
        *adjusted = Some(actual);
        Some(text)
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        _: &mut App,
    ) {
        self.state
            .borrow_mut()
            .field
            .edit
            .replace_utf16(range, text);
        self.guest.edited(&self.state, window);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        _: &mut App,
    ) {
        self.state
            .borrow_mut()
            .field
            .edit
            .mark_utf16(range, text, selected);
        self.guest.edited(&self.state, window);
    }

    fn unmark_text(&mut self, window: &mut Window, _: &mut App) {
        self.state.borrow_mut().field.edit.unmark();
        self.guest.edited(&self.state, window);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        let s = self.state.borrow();
        let (line, bounds) = (s.line.as_ref()?, s.bounds?);
        let x = |units: usize| {
            let at = s.drawn(s.field.edit.byte_of_utf16(units));
            bounds.left() - s.scroll + line.x_for_index(at)
        };
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        let s = self.state.borrow();
        s.bounds?.localize(&position)?;
        Some(s.field.edit.utf16_of_byte(s.offset_at(position)))
    }

    fn set_selected_text_range(&mut self, range: Range<usize>, window: &mut Window, _: &mut App) {
        self.state.borrow_mut().field.edit.select_utf16(range);
        self.guest.edited(&self.state, window);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut App) -> Option<usize> {
        Some(self.state.borrow().field.edit.len_utf16())
    }

    fn element_bounds(&mut self, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        self.state.borrow().bounds
    }

    /// A password stays away from input method daemons. Dead keys still work:
    /// they are composed in-process.
    fn accepts_text_input(&mut self, _: &mut Window, _: &mut App) -> bool {
        !self.state.borrow().secret
    }
}

#[cfg(test)]
mod tests {
    //! The field on GPUI's headless platform: real dispatch, layout, paint and
    //! the handler it registers; no compositor, no input method, no fonts.
    use gpui::{Context, Entity, Modifiers, Render, TestAppContext, VisualTestContext};

    use super::*;

    fn on_change() -> Handler {
        Handler::Fn(1)
    }
    fn on_submit() -> Handler {
        Handler::Fn(2)
    }
    fn on_key() -> Handler {
        Handler::Fn(3)
    }

    struct Bench {
        inputs: Inputs,
        value: Option<String>,
        secret: bool,
        sent: Rc<RefCell<Vec<UiEvent>>>,
        parent_pressed: Rc<RefCell<usize>>,
    }

    impl Render for Bench {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let sent = self.sent.clone();
            let props = Props {
                key: (0, 1),
                element_id: "field".into(),
                value: self.value.clone(),
                secret: self.secret,
                size: 13.0,
                color: gpui::white(),
                placeholder: "empty".into(),
                placeholder_color: gpui::white(),
                caret: gpui::white(),
                autofocus: true,
                on_change: Some(on_change()),
                on_submit: Some(on_submit()),
                on_key: Some(on_key()),
                send: Rc::new(move |e| sent.borrow_mut().push(e)),
            };
            let pressed = self.parent_pressed.clone();
            div()
                .id("parent")
                .flex()
                .size_full()
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    *pressed.borrow_mut() += 1;
                })
                .child(input(&self.inputs, props, window, cx))
        }
    }

    struct Open<'a> {
        bench: Entity<Bench>,
        cx: &'a mut VisualTestContext,
    }

    fn open<'a>(cx: &'a mut TestAppContext, value: &str, secret: bool) -> Open<'a> {
        let value = Some(value.to_string());
        open_with(cx, value, secret)
    }

    fn open_with<'a>(cx: &'a mut TestAppContext, value: Option<String>, secret: bool) -> Open<'a> {
        let (bench, cx) = cx.add_window_view(move |_, _| Bench {
            inputs: Rc::default(),
            value,
            secret,
            sent: Rc::default(),
            parent_pressed: Rc::default(),
        });
        cx.run_until_parked();
        Open { bench, cx }
    }

    impl Open<'_> {
        fn state(&mut self) -> Rc<RefCell<InputState>> {
            self.bench.read_with(self.cx, |b, _| {
                b.inputs.borrow().values().next().unwrap().clone()
            })
        }

        fn keys(&mut self, keys: &str) {
            self.cx.simulate_keystrokes(keys);
        }

        /// A key as a compose sequence or layout delivers it: `e`, typing `é`.
        fn key_typing(&mut self, key: &str, text: &str) {
            let keystroke = Keystroke {
                modifiers: Modifiers::none(),
                key: key.into(),
                key_char: Some(text.into()),
            };
            self.cx
                .update(|window, cx| window.dispatch_keystroke(keystroke, cx));
            self.cx.run_until_parked();
        }

        fn text(&mut self) -> String {
            self.state().borrow().field.edit.text().to_string()
        }

        fn selected(&mut self) -> String {
            self.state().borrow().field.edit.selected_text().to_string()
        }

        fn sent(&mut self, handler: Handler) -> Vec<serde_json::Value> {
            self.bench.read_with(self.cx, |b, _| {
                let sent = b.sent.borrow();
                let events = sent.iter().filter(|e| e.handler == handler);
                events.map(|e| e.payload.clone()).collect()
            })
        }

        fn changes(&mut self) -> Vec<String> {
            let values = self.sent(on_change());
            let values = values
                .iter()
                .map(|v| v["value"].as_str().unwrap().to_string());
            values.collect()
        }

        fn keys_seen(&mut self) -> Vec<String> {
            let keys = self.sent(on_key());
            keys.iter()
                .map(|v| v["key"].as_str().unwrap().to_string())
                .collect()
        }

        fn guest_sets(&mut self, value: &str) {
            let value = Some(value.to_string());
            self.bench.update(self.cx, |b, cx| {
                b.value = value;
                cx.notify();
            });
            self.cx.run_until_parked();
        }

        /// Where an offset of the text is on screen.
        fn at(&mut self, offset: usize) -> Point<Pixels> {
            let state = self.state();
            let s = state.borrow();
            let bounds = s.bounds.expect("painted");
            let x = s.line.as_ref().expect("painted").x_for_index(offset);
            point(bounds.left() + x - s.scroll, bounds.center().y)
        }

        fn press(&mut self, position: Point<Pixels>, modifiers: Modifiers, clicks: usize) {
            self.cx.simulate_event(MouseDownEvent {
                position,
                button: MouseButton::Left,
                modifiers,
                click_count: clicks,
                first_mouse: false,
            });
            self.cx.run_until_parked();
        }

        fn release(&mut self, position: Point<Pixels>) {
            self.cx
                .simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
            self.cx.run_until_parked();
        }

        fn handler(&mut self) -> FieldHandler {
            let state = self.state();
            let sent = self.bench.read_with(self.cx, |b, _| b.sent.clone());
            FieldHandler {
                state,
                guest: Guest {
                    send: Rc::new(move |e| sent.borrow_mut().push(e)),
                    on_change: Some(on_change()),
                },
            }
        }
    }

    #[gpui::test]
    fn typed_text_goes_through_the_handler_to_the_guest(cx: &mut TestAppContext) {
        let mut f = open(cx, "", false);
        f.keys("a b");
        f.key_typing("e", "é");
        assert_eq!(f.text(), "abé");
        assert_eq!(f.changes(), ["a", "ab", "abé"]);
        assert_eq!(
            f.keys_seen(),
            Vec::<String>::new(),
            "text is not a key to the guest"
        );
    }

    #[gpui::test]
    fn the_caret_moves_and_text_goes_in_at_it(cx: &mut TestAppContext) {
        let mut f = open(cx, "abc", false);
        f.keys("left x");
        assert_eq!(f.text(), "abxc");
        f.keys("home y");
        assert_eq!(f.text(), "yabxc");
        f.keys("end z");
        assert_eq!(f.text(), "yabxcz");
        f.keys("home delete");
        assert_eq!(f.text(), "abxcz");
        assert_eq!(f.keys_seen(), Vec::<String>::new());
    }

    #[gpui::test]
    fn the_caret_steps_over_whole_graphemes(cx: &mut TestAppContext) {
        let mut f = open(cx, "a🇧🇷b", false);
        f.keys("left left backspace");
        assert_eq!(f.text(), "🇧🇷b");
        f.keys("delete");
        assert_eq!(f.text(), "b");
    }

    #[gpui::test]
    fn shift_selects_and_typing_replaces_it(cx: &mut TestAppContext) {
        let mut f = open(cx, "café", false);
        f.keys("shift-left shift-left");
        assert_eq!(f.selected(), "fé");
        f.keys("x");
        assert_eq!(f.text(), "cax");
    }

    #[gpui::test]
    fn the_chords_of_the_field_are_not_the_guests(cx: &mut TestAppContext) {
        let mut f = open(cx, "hello", false);
        f.keys("ctrl-a");
        assert_eq!(f.selected(), "hello");
        f.keys("ctrl-c ctrl-x ctrl-v left right home end");
        assert_eq!(f.keys_seen(), Vec::<String>::new());
    }

    #[gpui::test]
    fn the_keys_a_launcher_uses_still_reach_the_guest(cx: &mut TestAppContext) {
        let mut f = open(cx, "query", false);
        f.keys("up down pagedown pageup tab shift-tab escape ctrl-n ctrl-enter");
        assert_eq!(
            f.keys_seen(),
            [
                "up",
                "down",
                "pagedown",
                "pageup",
                "tab",
                "shift+tab",
                "escape",
                "ctrl+n",
                "ctrl+enter"
            ]
        );
        assert_eq!(f.text(), "query");
    }

    #[gpui::test]
    fn enter_submits_what_is_there(cx: &mut TestAppContext) {
        let mut f = open(cx, "ab", false);
        f.keys("c enter");
        assert_eq!(f.sent(on_submit())[0]["value"], "abc");
    }

    #[gpui::test]
    fn copy_cut_and_paste_are_the_hosts(cx: &mut TestAppContext) {
        let mut f = open(cx, "one two", false);
        f.cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        f.cx.run_until_parked();
        assert_eq!(
            f.changes(),
            Vec::<String>::new(),
            "nothing reads it unasked"
        );

        f.keys("shift-left shift-left shift-left ctrl-c");
        assert_eq!(f.cx.read_from_clipboard().unwrap().text().unwrap(), "two");
        assert_eq!(f.text(), "one two");

        f.keys("ctrl-x");
        assert_eq!(f.cx.read_from_clipboard().unwrap().text().unwrap(), "two");
        assert_eq!(f.text(), "one ");

        f.cx.write_to_clipboard(ClipboardItem::new_string("três\nlinhas".into()));
        f.keys("ctrl-v");
        assert_eq!(f.text(), "one três", "one line, however many were copied");
        assert_eq!(f.changes().last().unwrap(), "one três");
    }

    #[gpui::test]
    fn copy_with_nothing_selected_leaves_the_clipboard(cx: &mut TestAppContext) {
        let mut f = open(cx, "text", false);
        f.cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        f.keys("ctrl-c");
        assert_eq!(
            f.cx.read_from_clipboard().unwrap().text().unwrap(),
            "before"
        );
    }

    #[gpui::test]
    fn a_secret_stays_in_the_field(cx: &mut TestAppContext) {
        let mut f = open(cx, "hunter2", true);
        f.cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        f.keys("ctrl-a ctrl-c");
        assert_eq!(
            f.cx.read_from_clipboard().unwrap().text().unwrap(),
            "before"
        );
        f.keys("ctrl-x");
        assert_eq!(
            f.cx.read_from_clipboard().unwrap().text().unwrap(),
            "before"
        );
        assert_eq!(f.text(), "hunter2", "cut takes nothing it cannot copy");

        // Nothing for an input method or the accessibility of a platform.
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            let mut adjusted = None;
            assert_eq!(
                handler.text_for_range(0..3, &mut adjusted, window, cx),
                None
            );
            assert!(!handler.accepts_text_input(window, cx));
        });

        // What is drawn has the length of the text and nothing else of it.
        let state = f.state();
        let drawn = state.borrow().display();
        assert_eq!(drawn.chars().count(), "hunter2".chars().count());
        assert!(!drawn.contains('h'));

        // It can still be typed and pasted into.
        f.keys("end x");
        assert_eq!(f.text(), "hunter2x");
        f.cx.write_to_clipboard(ClipboardItem::new_string("y".into()));
        f.keys("ctrl-v");
        assert_eq!(f.text(), "hunter2xy");
    }

    #[gpui::test]
    fn a_click_places_the_caret_and_a_drag_selects(cx: &mut TestAppContext) {
        let mut f = open(cx, "hello world", false);
        let two = f.at(2);
        f.press(two, Modifiers::none(), 1);
        f.release(two);
        f.keys("x");
        assert_eq!(f.text(), "hexllo world");

        let (from, to) = (f.at(0), f.at(5));
        f.press(from, Modifiers::none(), 1);
        f.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        f.cx.run_until_parked();
        f.release(to);
        assert_eq!(f.selected(), "hexll");

        // Done dragging: the pointer no longer extends anything.
        let far = f.at(9);
        f.cx.simulate_mouse_move(far, None, Modifiers::none());
        f.cx.run_until_parked();
        assert_eq!(f.selected(), "hexll");

        let shift = Modifiers::shift();
        let end = f.at(7);
        f.press(end, shift, 1);
        f.release(end);
        assert_eq!(f.selected(), "hexllo ");
    }

    #[gpui::test]
    fn more_clicks_select_more(cx: &mut TestAppContext) {
        let mut f = open(cx, "hello world", false);
        let inside = f.at(8);
        f.press(inside, Modifiers::none(), 2);
        f.release(inside);
        assert_eq!(f.selected(), "world");
        f.press(inside, Modifiers::none(), 3);
        f.release(inside);
        assert_eq!(f.selected(), "hello world");
    }

    #[gpui::test]
    fn a_press_in_the_field_stays_in_the_field(cx: &mut TestAppContext) {
        let mut f = open(cx, "hello", false);
        let inside = f.at(1);
        f.press(inside, Modifiers::none(), 1);
        f.release(inside);
        let pressed = f.bench.read_with(f.cx, |b, _| *b.parent_pressed.borrow());
        assert_eq!(pressed, 0);
    }

    #[gpui::test]
    fn the_handler_composes_and_the_guest_sees_only_the_result(cx: &mut TestAppContext) {
        let mut f = open(cx, "caf", false);
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "´", None, window, cx);
        });
        f.cx.run_until_parked();
        assert_eq!(f.text(), "caf´");
        assert_eq!(
            f.changes(),
            Vec::<String>::new(),
            "pre-edit is not the value"
        );
        f.cx.update(|window, cx| {
            assert_eq!(handler.marked_text_range(window, cx), Some(3..4));
        });

        // The way a compose sequence ends: a key, carrying what it composed.
        f.key_typing("e", "é");
        assert_eq!(f.text(), "café");
        assert_eq!(f.changes(), ["café"]);
        f.cx.update(|window, cx| {
            assert_eq!(handler.marked_text_range(window, cx), None);
        });
    }

    #[gpui::test]
    fn a_key_while_composing_does_not_tell_the_guest_the_pre_edit(cx: &mut TestAppContext) {
        let mut f = open(cx, "ab", false);
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        f.keys("up");
        let seen = f.sent(on_key());
        assert_eq!(seen[0]["value"], "ab");
    }

    #[gpui::test]
    fn losing_focus_commits_what_was_being_composed(cx: &mut TestAppContext) {
        let mut f = open(cx, "ab", false);
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        f.cx.run_until_parked();
        f.cx.update(|window, cx| window.blur(cx));
        f.cx.run_until_parked();
        assert_eq!(f.changes(), ["abに"]);
    }

    #[gpui::test]
    fn a_click_commits_what_was_being_composed(cx: &mut TestAppContext) {
        let mut f = open(cx, "ab", false);
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            handler.replace_and_mark_text_in_range(None, "に", None, window, cx);
        });
        f.cx.run_until_parked();
        let start = f.at(0);
        f.press(start, Modifiers::none(), 1);
        f.release(start);
        assert_eq!(f.text(), "abに");
        assert_eq!(f.changes(), ["abに"]);
    }

    #[gpui::test]
    fn the_handler_counts_in_utf16(cx: &mut TestAppContext) {
        let mut f = open(cx, "a🇧🇷b", false);
        let mut handler = f.handler();
        f.cx.update(|window, cx| {
            assert_eq!(handler.text_length_utf16(window, cx), Some(6));
            handler.set_selected_text_range(1..5, window, cx);
            let selection = handler.selected_text_range(false, window, cx).unwrap();
            assert_eq!(selection.range, 1..5);
            let mut adjusted = None;
            let text = handler.text_for_range(1..5, &mut adjusted, window, cx);
            assert_eq!(text.as_deref(), Some("🇧🇷"));
        });
        assert_eq!(f.selected(), "🇧🇷");
    }

    #[gpui::test]
    fn an_old_echo_does_not_take_back_what_was_typed(cx: &mut TestAppContext) {
        let mut f = open(cx, "", false);
        f.keys("a b c");
        f.guest_sets("a");
        assert_eq!(f.text(), "abc");
        f.guest_sets("abc");
        assert_eq!(f.text(), "abc");
        f.guest_sets("cleared by the guest");
        assert_eq!(f.text(), "cleared by the guest");
    }

    /// A field nobody answers for: a frame for any other reason leaves it alone.
    #[gpui::test]
    fn without_a_value_the_text_is_the_fields_own(cx: &mut TestAppContext) {
        let mut f = open_with(cx, None, false);
        f.keys("a b");
        f.bench.update(f.cx, |_, cx| cx.notify());
        f.cx.run_until_parked();
        assert_eq!(f.text(), "ab");
        assert_eq!(f.changes(), ["a", "ab"]);
    }

    /// Late answers from a guest, with the text back where the first one left it.
    #[gpui::test]
    fn deleting_back_does_not_bring_the_letter_back(cx: &mut TestAppContext) {
        let mut f = open(cx, "", false);
        f.keys("a b backspace");
        for late in ["a", "ab", "a"] {
            f.guest_sets(late);
            assert_eq!(f.text(), "a", "after {late:?}");
        }
    }

    /// Escape clearing a field whose guest never heard what was typed: its
    /// `value` goes from "" to "", and this side has to take that as an answer.
    #[gpui::test]
    fn a_key_for_the_guest_ends_the_wait_for_its_echo(cx: &mut TestAppContext) {
        let mut f = open(cx, "", false);
        f.keys("a b");
        f.guest_sets("");
        assert_eq!(f.text(), "ab", "still answering keys");
        f.keys("escape");
        f.guest_sets("");
        assert_eq!(f.text(), "");
    }

    #[gpui::test]
    fn a_long_line_scrolls_to_keep_the_caret_in_view(cx: &mut TestAppContext) {
        let mut f = open(cx, &"long ".repeat(200), false);
        let state = f.state();
        assert!(
            state.borrow().scroll > px(0.),
            "the caret starts at the far end"
        );
        f.keys("home");
        assert_eq!(state.borrow().scroll, px(0.));
    }
}

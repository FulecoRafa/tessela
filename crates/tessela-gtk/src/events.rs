//! Event controllers. Each is attached once, when the widget is made, and
//! looks its handler up in the node's live props when the event comes.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};
use tessela_host::{Slot, UiEvent};
use tessela_view::{Handler, Props};

/// A node's current props, shared with its event controllers.
pub(crate) type Live = Rc<RefCell<Props>>;

/// Send the event of handler `prop`, if the node has one. True if sent.
pub(crate) fn send(slot: &Slot, live: &Live, prop: &str, payload: Value) -> bool {
    let h = live.borrow().get(prop).and_then(Handler::from_value);
    match h {
        Some(h) => {
            slot.send(UiEvent::new(h, payload));
            true
        }
        None => false,
    }
}

/// Left, right and middle clicks. The innermost box with a handler claims
/// the press, so a button on a clickable card does not also click the card.
pub(crate) fn clicks(w: &impl IsA<gtk::Widget>, ui: &Slot, live: &Live) {
    let g = gtk::GestureClick::new();
    g.set_button(0);
    {
        let live = live.clone();
        g.connect_pressed(move |g, _, _, _| {
            let prop = button_prop(g.current_button());
            if live.borrow().contains_key(prop) {
                g.set_state(gtk::EventSequenceState::Claimed);
            }
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_released(move |g, _, x, y| {
            let prop = button_prop(g.current_button());
            if g.widget().is_some_and(|w| w.contains(x, y)) {
                send(&ui, &live, prop, Value::Null);
            }
        });
    }
    w.as_ref().add_controller(g);
}

fn button_prop(button: u32) -> &'static str {
    match button {
        gdk::BUTTON_SECONDARY => "on_right_click",
        gdk::BUTTON_MIDDLE => "on_middle_click",
        _ => "on_click",
    }
}

/// `on_press` / `on_release`, in the capture phase: a button's own gesture
/// claims the press. (`Pill`/`Button` have their own, in `kinds::button`.)
#[allow(dead_code)]
pub(crate) fn presses(w: &impl IsA<gtk::Widget>, ui: &Slot, live: &Live) {
    let g = gtk::GestureClick::new();
    g.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_pressed(move |_, _, _, _| {
            send(&ui, &live, "on_press", Value::Null);
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_released(move |_, _, _, _| {
            send(&ui, &live, "on_release", Value::Null);
        });
    }
    w.as_ref().add_controller(g);
}

/// `on_scroll`: one step per wheel notch, +1 up.
pub(crate) fn scrolls(w: &impl IsA<gtk::Widget>, ui: &Slot, live: &Live) {
    let c = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    let (ui, live) = (ui.clone(), live.clone());
    c.connect_scroll(move |_, _, dy| {
        let d = if dy < 0.0 { 1 } else if dy > 0.0 { -1 } else { 0 };
        if d != 0 && send(&ui, &live, "on_scroll", json!({ "delta": d })) {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    w.as_ref().add_controller(c);
}

/// `on_key` of a text field: the keys it does not edit with. `sent` is the
/// field's unanswered values (ADR 0025): a key for the guest ends the wait.
pub(crate) fn keys(entry: &gtk::Entry, ui: &Slot, live: &Live, sent: &Rc<RefCell<Vec<String>>>) {
    let c = gtk::EventControllerKey::new();
    c.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (ui, live, e, sent) = (ui.clone(), live.clone(), entry.clone(), sent.clone());
    c.connect_key_pressed(move |_, key, _, state| {
        let name = match key {
            gdk::Key::Up => "up",
            gdk::Key::Down => "down",
            gdk::Key::Tab | gdk::Key::ISO_Left_Tab => "tab",
            gdk::Key::Escape => "escape",
            gdk::Key::Page_Up => "pageup",
            gdk::Key::Page_Down => "pagedown",
            _ => return glib::Propagation::Proceed,
        };
        let name = if state.contains(gdk::ModifierType::SHIFT_MASK) {
            format!("shift+{name}")
        } else {
            name.to_string()
        };
        let payload = json!({ "key": name, "value": e.text().as_str() });
        if send(&ui, &live, "on_key", payload) {
            sent.borrow_mut().clear();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    entry.add_controller(c);
}

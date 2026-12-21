//! `Pill` and `Button` (core): an optional icon and a label in a rounded
//! row; a `Pill` has a background, cyan when `active`.

use gtk::gdk;
use gtk::prelude::*;
use serde_json::Value;
use tessela_view::Tone;
use tessela_view::text::icon;

use super::text::set_text;
use super::{Kind, Make, Made, Sync};
use crate::events::{self, Live};
use tessela_host::Slot;
use crate::props::{bool_of, str_of};

pub(crate) const KINDS: &[Kind] = &[Kind {
    names: &["Pill", "Button"],
    make,
    sync,
    css: Some(|_| {
        "button.tessela.pill { padding: 0 8px; border-radius: 9999px; }\n".into()
    }),
}];

struct Part {
    icon: gtk::Label,
    label: gtk::Label,
}

fn make(m: &Make) -> Made {
    let b = gtk::Button::new();
    b.add_css_class("tessela");
    b.add_css_class("pill");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let (i, l) = (gtk::Label::new(None), gtk::Label::new(None));
    row.append(&i);
    row.append(&l);
    b.set_child(Some(&row));
    {
        let (ui, live) = (m.slot.clone(), m.live.clone());
        b.connect_clicked(move |_| {
            events::send(&ui, &live, "on_click", Value::Null);
        });
    }
    presses(&b, m.slot, m.live);
    events::scrolls(&b, m.slot, m.live);
    Made::leaf(b, Part { icon: i, label: l })
}

/// As GPUI: `on_press` on the left button's press; `on_release` on its
/// release only when there is no `on_click`, which takes the release; the
/// right and middle buttons click on press, and claim it from the boxes
/// around. In the capture phase: the button's own gesture claims the left.
fn presses(b: &gtk::Button, ui: &Slot, live: &Live) {
    let g = gtk::GestureClick::new();
    g.set_button(0);
    g.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_pressed(move |g, _, _, _| {
            let prop = match g.current_button() {
                gdk::BUTTON_PRIMARY => {
                    events::send(&ui, &live, "on_press", Value::Null);
                    return;
                }
                gdk::BUTTON_SECONDARY => "on_right_click",
                gdk::BUTTON_MIDDLE => "on_middle_click",
                _ => return,
            };
            if events::send(&ui, &live, prop, Value::Null) {
                g.set_state(gtk::EventSequenceState::Claimed);
            }
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        g.connect_released(move |g, _, _, _| {
            if g.current_button() == gdk::BUTTON_PRIMARY && !live.borrow().contains_key("on_click") {
                events::send(&ui, &live, "on_release", Value::Null);
            }
        });
    }
    b.add_controller(g);
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let p = cx.part::<Part>();
    let ic = str_of(r, "icon");
    p.icon.set_visible(ic.is_some());
    set_text(&p.icon, ic.map(icon).unwrap_or_default());
    set_text(&p.label, str_of(r, "label").unwrap_or_default());
    let active = bool_of(r, "active");
    if r.kind == "Pill" {
        let bg = if active {
            cx.styles.token_or("cyan", 0x39bae6)
        } else {
            cx.styles.token_or("raised", 0x272d38)
        };
        cx.decl.add(format!("background-color: {bg};"));
    }
    let fg = if active {
        cx.styles.token_or("onAccent", 0x0b0e14)
    } else {
        cx.styles.tone(Tone::Normal)
    };
    cx.decl.add(format!("color: {fg};"));
}

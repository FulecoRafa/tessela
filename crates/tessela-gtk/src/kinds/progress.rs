//! `Progress` (core): an optional label and a 48×6 bar.

use gtk::prelude::*;
use tessela_view::Tone;

use super::text::set_text;
use super::{Kind, Make, Made, Sync};
use crate::props::{f32_of, str_of};
use crate::style::Styles;

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Progress"], make, sync, css: Some(css) }];

struct Part {
    label: gtk::Label,
    bar: gtk::ProgressBar,
}

fn make(_: &Make) -> Made {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let label = gtk::Label::new(None);
    let bar = gtk::ProgressBar::new();
    bar.add_css_class("tessela");
    bar.set_valign(gtk::Align::Center);
    row.append(&label);
    row.append(&bar);
    Made::leaf(row, Part { label, bar })
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let p = cx.part::<Part>();
    let l = str_of(r, "label");
    p.label.set_visible(l.is_some());
    set_text(&p.label, l.unwrap_or_default());
    p.bar.set_fraction(f32_of(r, "value").unwrap_or(0.0).clamp(0.0, 1.0) as f64);
}

fn css(s: &mut Styles) -> String {
    let (track, fill) = (s.token_or("track", 0x272d38), s.tone(Tone::Accent));
    let bare = "border: none; box-shadow: none; outline: none; margin: 0; padding: 0;";
    format!(
        "progressbar.tessela > trough {{ {bare} min-width: 48px; min-height: 6px; border-radius: 9999px; background-color: {track}; }}
         progressbar.tessela > trough > progress {{ {bare} min-height: 6px; border-radius: 9999px; background-color: {fill}; }}\n"
    )
}

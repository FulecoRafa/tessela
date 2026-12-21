//! Text: `Text`, `Icon`, `Error` (core) and `Label` (styled).

use gtk::pango;
use gtk::prelude::*;
use taffy::prelude::*;
use taffy::{Overflow, Point};
use tessela_view::text::{icon, readable_error};
use tessela_view::{ERROR, Tone, styled};

use super::{Kind, Make, Made, Sync};
use crate::props::{bool_of, f32_of, str_of, tone_of};
use crate::style::{PHI, Styles, line_px};

pub(crate) const KINDS: &[Kind] = &[
    Kind { names: &["Text", "Icon"], make: label, sync: sync_core, css: None },
    Kind { names: &[styled::LABEL], make: label, sync: sync_label, css: None },
    Kind { names: &[ERROR], make: error, sync: sync_error, css: Some(error_css) },
];

fn label(m: &Make) -> Made {
    // An icon's glyph is a private-use character: say its name instead.
    let role = if m.kind == "Icon" { gtk::AccessibleRole::Img } else { gtk::AccessibleRole::Label };
    let l: gtk::Label = gtk::glib::Object::builder().property("accessible-role", role).build();
    // Stretched, GPUI draws the text at the top left.
    l.set_xalign(0.0);
    l.set_yalign(0.0);
    Made::leaf(l.clone(), l)
}

pub(crate) fn set_text(l: &gtk::Label, text: &str) {
    if l.text().as_str() != text {
        l.set_text(text);
    }
}

fn sync_core(cx: &mut Sync) {
    let r = cx.r;
    let l: gtk::Label = cx.part::<gtk::Label>().clone();
    let tone = if r.kind == "Icon" {
        let name = str_of(r, "name").unwrap_or_default();
        let changed = l.text().as_str() != icon(name);
        set_text(&l, icon(name));
        // After the text: setting it makes the glyph the label's name again.
        if changed {
            l.update_property(&[gtk::accessible::Property::Label(&name.replace(['-', '_'], " "))]);
        }
        if r.props.contains_key("tone") { tone_of(r) } else { Tone::Accent }
    } else {
        set_text(&l, str_of(r, "text").unwrap_or_default());
        tone_of(r)
    };
    let c = cx.styles.tone(tone);
    cx.decl.add(format!("color: {c};"));
}

/// GPUI's `label`: one line that keeps its width, unless `maxWidth` lets it
/// end in an ellipsis or `wrap` lets it take the lines it needs.
fn sync_label(cx: &mut Sync) {
    let r = cx.r;
    let l: gtk::Label = cx.part::<gtk::Label>().clone();
    set_text(&l, str_of(r, "text").unwrap_or_default());
    if let Some(c) = str_of(r, "color") {
        let c = cx.color(c);
        cx.decl.add(format!("color: {c};"));
    }
    if let Some(s) = f32_of(r, "size") {
        // A length: a bare factor is Pango's, of the font's own height.
        cx.decl.add(format!("font-size: {s}px; line-height: {}px;", line_px(s, 1.25)));
    }
    if let Some(f) = str_of(r, "font") {
        crate::fonts::check(f);
        cx.decl.add(format!("font-family: \"{}\";", f.replace('"', "")));
    }
    let weight = match str_of(r, "weight") {
        Some("medium") => Some(500),
        Some("semibold") => Some(600),
        Some("bold") => Some(700),
        _ => None,
    };
    if let Some(w) = weight {
        cx.decl.add(format!("font-weight: {w};"));
    }
    let mut item = Style::DEFAULT;
    item.flex_shrink = 0.0;
    let mut ellipsize = false;
    if let Some(w) = f32_of(r, "maxWidth") {
        item.max_size.width = Dimension::length(w);
        item.overflow = Point { x: Overflow::Hidden, y: Overflow::Hidden };
        item.flex_shrink = 1.0;
        ellipsize = true;
    }
    let wrap = bool_of(r, "wrap");
    let lines = f32_of(r, "lines").filter(|n| *n >= 1.0).filter(|_| wrap);
    if wrap {
        item.flex_shrink = 1.0;
        item.min_size.width = Dimension::length(0.0);
        ellipsize |= lines.is_some();
    }
    l.set_wrap(wrap);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l.set_lines(lines.map_or(-1, |n| n as i32));
    l.set_ellipsize(if ellipsize { pango::EllipsizeMode::End } else { pango::EllipsizeMode::None });
    cx.item = item;
}

struct ErrorPart {
    what: gtk::Label,
    at: gtk::Label,
}

fn error(_: &Make) -> Made {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    b.add_css_class("tessela-error");
    b.set_overflow(gtk::Overflow::Hidden);
    let what = gtk::Label::new(None);
    let at = gtk::Label::new(None);
    for (l, class) in [(&what, "what"), (&at, "at")] {
        l.add_css_class(class);
        l.set_xalign(0.0);
        l.set_yalign(0.0);
        l.set_wrap(true);
        l.set_wrap_mode(pango::WrapMode::WordChar);
        b.append(l);
    }
    Made::leaf(b, ErrorPart { what, at })
}

fn sync_error(cx: &mut Sync) {
    let r = cx.r;
    let p = cx.part::<ErrorPart>();
    let (what, at) = readable_error(
        str_of(r, "widget").unwrap_or_default(),
        str_of(r, "message").unwrap_or_default(),
    );
    set_text(&p.what, &what);
    p.at.set_visible(at.is_some());
    set_text(&p.at, at.as_deref().unwrap_or_default());
    cx.item.size.width = Dimension::percent(1.0);
    cx.item.min_size.width = Dimension::length(0.0);
}

fn error_css(s: &mut Styles) -> String {
    let (bg, fg) = (s.token_or("redTint", 0x3a2a2e), s.tone(Tone::Critical));
    format!(
        "box.tessela-error {{ background-color: {bg}; color: {fg}; padding: 8px 12px; border-radius: 6px; }}
         box.tessela-error > label.what {{ font-size: 14px; line-height: {}px; font-weight: bold; }}
         box.tessela-error > label.at {{ font-size: 12px; }}\n",
        line_px(14.0, PHI)
    )
}

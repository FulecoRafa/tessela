//! Containers: `Box` and `Surface` (styled), `Row`, `Column`, `Spacer` (core),
//! `Window`. Their layout mirrors the GPUI renderer's (`boxed`, `core`) prop
//! for prop, in the same flexbox engine.

use gtk::prelude::*;
use taffy::prelude::*;
use taffy::{Overflow, Point};
use tessela_view::styled::{self, Length};

use super::{Kind, Make, Made, Sync};
use crate::events;
use crate::layout::FlexBox;
use crate::props::{anchored, bool_of, f32_of, length_of, sides_of, str_of};
use crate::style::Styles;

pub(crate) const KINDS: &[Kind] = &[
    Kind { names: &[styled::BOX, styled::SURFACE], make: boxed, sync: sync_boxed, css: Some(tooltip_css) },
    Kind { names: &["Row", "Column"], make: plain, sync: sync_line, css: None },
    Kind { names: &[styled::WINDOW], make: plain, sync: sync_window, css: None },
    Kind { names: &["Spacer"], make: plain, sync: sync_spacer, css: None },
];

fn plain(_: &Make) -> Made {
    Made::container(FlexBox::new())
}

fn boxed(m: &Make) -> Made {
    let b = FlexBox::new();
    events::clicks(&b, m.slot, m.live);
    events::scrolls(&b, m.slot, m.live);
    crate::drag::attach(&b, m.slot, m.live);
    Made::container(b)
}

fn sync_boxed(cx: &mut Sync) {
    let r = cx.r;
    cx.container = container(r);
    let mut item = Style::DEFAULT;
    if r.kind == styled::SURFACE {
        // Anchored on both ends, along that axis its size is the window's.
        if anchored(r, "left") && anchored(r, "right") {
            item.size.width = Dimension::percent(1.0);
        }
        if anchored(r, "top") && anchored(r, "bottom") {
            item.size.height = Dimension::percent(1.0);
        }
    }
    match length_of(r, "width") {
        Some(Length::Px(w)) => {
            item.size.width = Dimension::length(w);
            item.flex_shrink = 0.0;
        }
        Some(Length::Percent(f)) => item.size.width = Dimension::percent(f / 100.0),
        None => {}
    }
    match length_of(r, "height") {
        Some(Length::Px(h)) => {
            item.size.height = Dimension::length(h);
            item.flex_shrink = 0.0;
        }
        Some(Length::Percent(f)) => item.size.height = Dimension::percent(f / 100.0),
        None => {}
    }
    if let Some(w) = f32_of(r, "minWidth") {
        item.min_size.width = Dimension::length(w);
    }
    let mut clips = false;
    if let Some(w) = f32_of(r, "maxWidth") {
        item.max_size.width = Dimension::length(w);
        clips = true;
    }
    if let Some(h) = f32_of(r, "maxHeight") {
        item.max_size.height = Dimension::length(h);
        clips = true;
    }
    if clips {
        item.overflow = Point { x: Overflow::Hidden, y: Overflow::Hidden };
    }
    if bool_of(r, "grow") {
        item.flex_grow = 1.0;
        item.flex_basis = Dimension::length(0.0);
        item.min_size.width = Dimension::length(0.0);
    }
    if let Some([t, rt, b, l]) = r.props.get("place").and_then(styled::place) {
        let at = |v: Option<f32>| v.map_or(LengthPercentageAuto::auto(), LengthPercentageAuto::length);
        item.position = Position::Absolute;
        item.inset = Rect { top: at(t), right: at(rt), bottom: at(b), left: at(l) };
    }
    cx.item = item;
    cx.clips = clips;

    if let Some(c) = str_of(r, "bg") {
        let c = cx.color(c);
        cx.decl.add(format!("background-color: {c};"));
    }
    if let Some(c) = str_of(r, "border") {
        let c = cx.color(c);
        cx.decl.add(format!("border: 1px solid {c};"));
    }
    if let Some([tl, tr, br, bl]) = r.props.get("radius").and_then(styled::radius) {
        cx.decl.add(format!("border-radius: {tl}px {tr}px {br}px {bl}px;"));
    }
    if let Some(o) = f32_of(r, "opacity") {
        cx.decl.add(format!("opacity: {};", o.clamp(0.0, 1.0)));
    }
    if let Some(c) = str_of(r, "hoverBg") {
        let c = cx.color(c);
        cx.decl.hover(format!("background-color: {c};"));
    }
    if let Some(o) = f32_of(r, "hoverOpacity") {
        cx.decl.hover(format!("opacity: {o};"));
    }
    cx.widget.set_tooltip_text(str_of(r, "tooltip").filter(|t| !t.is_empty()));
}

/// How a `Box` lays out its children.
fn container(r: &tessela_view::patch::Retained) -> Style {
    let mut s = Style::DEFAULT;
    if str_of(r, "direction") == Some("column") {
        s.flex_direction = FlexDirection::Column;
    }
    if bool_of(r, "wrap") {
        s.flex_wrap = FlexWrap::Wrap;
    }
    if let Some(g) = f32_of(r, "gap") {
        s.gap = Size { width: LengthPercentage::length(g), height: LengthPercentage::length(g) };
    }
    if let Some([t, rt, b, l]) = sides_of(r, "padding") {
        let p = LengthPercentage::length;
        s.padding = Rect { top: p(t), right: p(rt), bottom: p(b), left: p(l) };
    }
    s.align_items = match str_of(r, "align") {
        Some("start") => Some(AlignItems::FLEX_START),
        Some("center") => Some(AlignItems::CENTER),
        Some("end") => Some(AlignItems::FLEX_END),
        _ => None,
    };
    s.justify_content = match str_of(r, "justify") {
        Some("center") => Some(JustifyContent::CENTER),
        Some("end") => Some(JustifyContent::FLEX_END),
        Some("between") => Some(JustifyContent::SPACE_BETWEEN),
        _ => None,
    };
    s
}

/// `Row` / `Column`: centered across, `gap` between.
fn sync_line(cx: &mut Sync) {
    let mut s = Style::DEFAULT;
    if cx.r.kind == "Column" {
        s.flex_direction = FlexDirection::Column;
    }
    s.align_items = Some(AlignItems::CENTER);
    let g = f32_of(cx.r, "gap").unwrap_or(0.0);
    s.gap = Size { width: LengthPercentage::length(g), height: LengthPercentage::length(g) };
    cx.container = s;
}

/// A `Window`'s size is the desktop's: its children are laid in a row.
fn sync_window(cx: &mut Sync) {
    cx.item.size = Size { width: Dimension::percent(1.0), height: Dimension::percent(1.0) };
}

fn sync_spacer(cx: &mut Sync) {
    cx.item.flex_grow = 1.0;
    cx.item.flex_shrink = 1.0;
    cx.item.flex_basis = Dimension::percent(0.0);
}

/// A box's `tooltip`, as GPUI draws it.
fn tooltip_css(s: &mut Styles) -> String {
    let (bg, border, text) = (
        s.token_or("surface", 0x232834),
        s.token_or("surfaceBorder", 0x2e3542),
        s.token_or("text", 0xcccac2),
    );
    format!(
        "tooltip.background {{ background-color: {bg}; border: 1px solid {border}; border-radius: 6px;
           box-shadow: none; color: {text}; font-size: 11px; padding: 4px 8px; }}\n"
    )
}

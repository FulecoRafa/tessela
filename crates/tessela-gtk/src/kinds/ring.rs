//! `Ring` (styled): a circular level with its children centered inside, as
//! the GPUI renderer's `ring` draws it: a full track circle, then the value
//! arc clockwise from the top.

use std::cell::Cell;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

use gtk::prelude::*;
use taffy::prelude::*;

use super::{Kind, Make, Made, Sync};
use crate::layout::FlexBox;
use crate::paint::{self, Layers, Paint};
use crate::props::{f32_of, str_of};
use crate::style::{Decl, Worn};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Ring"], make, sync, css: None }];

/// size, thickness, value
type Shape = Rc<Cell<(f32, f32, f32)>>;

struct Part {
    layers: Layers,
    track: Paint,
    fill: Paint,
    worn: [Worn; 2],
    shape: Shape,
}

fn make(_: &Make) -> Made {
    let shape = Shape::default();
    let layers = Layers::new(gtk::AccessibleRole::Meter);
    let track = Paint::new({
        let shape = shape.clone();
        move |s, w| {
            let (size, t, _) = shape.get();
            arc(s, w, size, t, 1.0);
        }
    });
    let fill = Paint::new({
        let shape = shape.clone();
        move |s, w| {
            let (size, t, value) = shape.get();
            if value > 0.0 {
                arc(s, w, size, t, value);
            }
        }
    });
    let content = FlexBox::new();
    layers.add(&track);
    layers.add(&fill);
    layers.add(&content);
    let part = Part { layers: layers.clone(), track, fill, worn: Default::default(), shape };
    Made { widget: layers.upcast(), content: Some(content), part: Box::new(part) }
}

/// `value` of the circle, stroked `t` wide, from the top clockwise.
fn arc(s: &gtk::Snapshot, w: &gtk::Widget, size: f32, t: f32, value: f32) {
    let cr = paint::cairo(s, w);
    let (cx, cy) = (w.width() as f64 / 2.0, w.height() as f64 / 2.0);
    let radius = ((size - t) / 2.0) as f64;
    cr.set_line_width(t as f64);
    let top = -FRAC_PI_2;
    cr.arc(cx, cy, radius.max(0.0), top, top + TAU * value as f64);
    if let Err(e) = cr.stroke() {
        log::debug!("ring: {e}");
    }
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let size = f32_of(r, "size").unwrap_or(32.0);
    let thickness = f32_of(r, "thickness").unwrap_or(3.0);
    let value = f32_of(r, "value").unwrap_or(0.0).clamp(0.0, 1.0);
    cx.item.size = Size { width: Dimension::length(size), height: Dimension::length(size) };
    cx.item.flex_shrink = 0.0;
    cx.container.align_items = Some(AlignItems::CENTER);
    cx.container.justify_content = Some(JustifyContent::CENTER);

    let color = cx.styles.color(str_of(r, "color").unwrap_or("$cyan"));
    let track = cx.styles.color(str_of(r, "track").unwrap_or("$track"));
    let p: &mut Part = cx.part.downcast_mut().expect("the ring's part");
    let mut decl = Decl::default();
    decl.add(format!("color: {track};"));
    cx.styles.wear(&p.track, &mut p.worn[0], &decl);
    let mut decl = Decl::default();
    decl.add(format!("color: {color};"));
    cx.styles.wear(&p.fill, &mut p.worn[1], &decl);

    if p.shape.replace((size, thickness, value)) != (size, thickness, value) {
        p.layers.redraw();
    }
    p.layers.update_property(&[
        gtk::accessible::Property::ValueMin(0.0),
        gtk::accessible::Property::ValueMax(1.0),
        gtk::accessible::Property::ValueNow(value as f64),
    ]);
}

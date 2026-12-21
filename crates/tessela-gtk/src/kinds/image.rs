//! `Image` (styled): a `size` square showing `src`, fitted (`contain`, or
//! `cover`), with `radius` and `opacity`, as the GPUI renderer draws it. An
//! unresolved `src` is an empty square.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{graphene, gsk};
use taffy::prelude::*;
use tessela_view::styled;

use super::{Kind, Make, Made, Sync};
use crate::images;
use crate::paint::Paint;
use crate::props::{f32_of, str_of};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Image"], make, sync, css: None }];

#[derive(Default, Clone, PartialEq)]
struct Look {
    path: Option<PathBuf>,
    cover: bool,
    /// `[tl, tr, br, bl]`.
    radius: [f32; 4],
}

type Shared = Rc<RefCell<Look>>;

fn make(_: &Make) -> Made {
    let look = Shared::default();
    let paint = Paint::with_role(gtk::AccessibleRole::Img, {
        let look = look.clone();
        move |s, w| draw(&look.borrow(), s, w)
    });
    Made::leaf(paint, look)
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let side = f32_of(r, "size").unwrap_or(16.0);
    cx.item.size = Size { width: Dimension::length(side), height: Dimension::length(side) };
    cx.item.flex_shrink = 0.0;
    if let Some(o) = f32_of(r, "opacity") {
        cx.decl.add(format!("opacity: {};", o.clamp(0.0, 1.0)));
    }
    let look = Look {
        path: images::resolve(str_of(r, "src").unwrap_or_default()),
        cover: str_of(r, "fit") == Some("cover"),
        radius: r.props.get("radius").and_then(styled::radius).unwrap_or_default(),
    };
    let shared = cx.part::<Shared>();
    if *shared.borrow() != look {
        *shared.borrow_mut() = look;
        cx.widget.queue_draw();
    }
}

fn draw(look: &Look, s: &gtk::Snapshot, w: &gtk::Widget) {
    let Some(path) = &look.path else { return };
    let (bw, bh) = (w.width() as f32, w.height() as f32);
    if bw <= 0.0 || bh <= 0.0 {
        return;
    }
    let side = (bw.max(bh) * w.scale_factor() as f32).ceil() as u32;
    let Some(texture) = images::texture(path, side) else { return };
    // GPUI's `ObjectFit`, and its corners on what of the image shows.
    let (iw, ih) = (texture.width() as f32, texture.height() as f32);
    let fitted = if images::is_svg(path) {
        (0.0, 0.0, bw, bh)
    } else {
        let scale = if look.cover { (bw / iw).max(bh / ih) } else { (bw / iw).min(bh / ih) };
        let (fw, fh) = (iw * scale, ih * scale);
        ((bw - fw) / 2.0, (bh - fh) / 2.0, fw, fh)
    };
    let (x0, y0) = (fitted.0.max(0.0), fitted.1.max(0.0));
    let (x1, y1) = ((fitted.0 + fitted.2).min(bw), (fitted.1 + fitted.3).min(bh));
    let shown = graphene::Rect::new(x0, y0, x1 - x0, y1 - y0);
    let corner = |r: f32| graphene::Size::new(r, r);
    let [tl, tr, br, bl] = look.radius;
    let mut clip = gsk::RoundedRect::new(shown, corner(tl), corner(tr), corner(br), corner(bl));
    clip.normalize();
    s.push_rounded_clip(&clip);
    s.append_scaled_texture(
        &texture,
        gsk::ScalingFilter::Linear,
        &graphene::Rect::new(fitted.0, fitted.1, fitted.2, fitted.3),
    );
    s.pop();
}

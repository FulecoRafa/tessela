//! `Popup` (styled): in its parent it is nothing, an empty point; open, its
//! children are drawn in a window of their own next to that parent
//! (`surfaces`), in a column, as GPUI draws them.

use gtk::prelude::*;
use taffy::prelude::*;
use tessela_view::styled;

use super::{Kind, Make, Made, Sync};
use crate::layout::FlexBox;

pub(crate) const KINDS: &[Kind] = &[Kind { names: &[styled::POPUP], make, sync, css: None }];

fn make(_: &Make) -> Made {
    // The point it opens from takes no room; the content box is the popup
    // window's to place.
    let point = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    point.set_can_target(false);
    Made { widget: point.upcast(), content: Some(FlexBox::new()), part: Box::new(()) }
}

fn sync(cx: &mut Sync) {
    cx.item.position = Position::Absolute;
    cx.item.size = Size { width: Dimension::length(0.0), height: Dimension::length(0.0) };
    cx.container.flex_direction = FlexDirection::Column;
}

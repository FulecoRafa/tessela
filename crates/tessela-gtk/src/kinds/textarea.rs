//! `TextArea` (rich): text of many lines, wrapped, scrolled to its caret,
//! drawn by the field in `field/` over `tessela_view::edit`.

use tessela_view::rich;

use super::field::{self, TextField};
use super::{Kind, Make, Made, Sync};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &[rich::TEXTAREA], make, sync, css: None }];

fn make(m: &Make) -> Made {
    let w = TextField::new(m.slot, m.live, true);
    Made::leaf(w.clone(), w)
}

fn sync(cx: &mut Sync) {
    field::sync(cx, true);
}

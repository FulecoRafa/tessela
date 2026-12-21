//! `Input` (styled): one line of text the guest owns (ADR 0025), drawn by
//! the field in `field/` over `tessela_view::edit`, as GPUI does.

use tessela_view::styled;

use super::field::{self, TextField};
use super::{Kind, Make, Made, Sync};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &[styled::INPUT], make, sync, css: None }];

fn make(m: &Make) -> Made {
    let w = TextField::new(m.slot, m.live, false);
    Made::leaf(w.clone(), w)
}

fn sync(cx: &mut Sync) {
    field::sync(cx, false);
}

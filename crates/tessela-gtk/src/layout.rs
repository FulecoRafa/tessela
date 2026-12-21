//! Flexbox for GTK: the container every Tessela box is, laid out by taffy,
//! the engine (and the version) GPUI lays out with.
//!
//! A [`FlexBox`]'s own [`FlexLayout`] holds its *container* style (direction,
//! wrap, gap, padding, align, justify). Each child carries its *item* style
//! (size, min/max, grow, shrink, absolute placement), set with [`set_item`]:
//! whatever widget it is, a label or another box. On every measure and
//! allocate the layout builds a taffy tree of one root and one leaf per
//! child, and taffy asks GTK for the leaves' sizes through `measure`.
//!
//! What is GTK's stays GTK's: CSS margins, borders and paddings wrap around
//! the layout (so Tessela's `padding` goes to taffy, its 1px `border` to CSS),
//! and no child is allocated below its GTK minimum.

use std::cell::{Cell, RefCell};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use taffy::prelude::*;

/// A child's flex-item style, kept on the child widget.
const ITEM: &str = "tessela-flex-item";

/// The style `child` has as an item of whatever [`FlexBox`] holds it.
pub(crate) fn set_item(child: &impl IsA<gtk::Widget>, style: Style) {
    let child = child.as_ref();
    if item(child) == style {
        return;
    }
    // SAFETY: only this module reads or writes the ITEM key, always as a Style.
    unsafe { child.set_data(ITEM, style) };
    child.queue_resize();
}

fn item(child: &gtk::Widget) -> Style {
    // SAFETY: see set_item.
    unsafe { child.data::<Style>(ITEM).map(|p| p.as_ref().clone()) }.unwrap_or_default()
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FlexBox {
        /// `opacity` and `hoverOpacity`, given to each child as it is drawn.
        pub fade: Cell<Option<f32>>,
        pub hover_fade: Cell<Option<f32>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FlexBox {
        const NAME: &'static str = "TesselaFlexBox";
        type Type = super::FlexBox;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<super::FlexLayout>();
            klass.set_css_name("tessela-box");
        }
    }

    impl ObjectImpl for FlexBox {
        fn constructed(&self) {
            self.parent_constructed();
            // Hovered, the children's opacity may change though no CSS does.
            self.obj().connect_state_flags_changed(|b, old| {
                let hovered = |f: gtk::StateFlags| f.contains(gtk::StateFlags::PRELIGHT);
                if b.imp().hover_fade.get().is_some() && hovered(b.state_flags()) != hovered(old) {
                    b.queue_draw();
                }
            });
        }

        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for FlexBox {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let b = self.obj();
            let hovered = b.state_flags().contains(gtk::StateFlags::PRELIGHT);
            let fade = self.hover_fade.get().filter(|_| hovered).or(self.fade.get());
            let mut c = b.first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                match fade.filter(|o| *o < 1.0) {
                    Some(o) => {
                        snapshot.push_opacity(o as f64);
                        b.snapshot_child(&child, snapshot);
                        snapshot.pop();
                    }
                    None => b.snapshot_child(&child, snapshot),
                }
            }
        }
    }

    #[derive(Default)]
    pub struct FlexLayout {
        pub style: RefCell<Style>,
        /// With overflow hidden the box asks for no minimum: it clips.
        pub clips: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FlexLayout {
        const NAME: &'static str = "TesselaFlexLayout";
        type Type = super::FlexLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for FlexLayout {}

    impl LayoutManagerImpl for FlexLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let style = self.style.borrow().clone();
            let clips = self.clips.get();
            let (min, nat) = if orientation == gtk::Orientation::Horizontal {
                let w = |space| solve(widget, style.clone(), Size { width: space, height: AvailableSpace::MaxContent }, None).0.width;
                (w(AvailableSpace::MinContent), w(AvailableSpace::MaxContent))
            } else {
                let width = (for_size >= 0).then_some(for_size as f32);
                let space = Size {
                    width: width.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                    height: AvailableSpace::MaxContent,
                };
                let h = solve(widget, style, space, width.map(|w| (w, None))).0.height;
                (h, h)
            };
            let (min, nat) = (min.ceil() as i32, nat.ceil() as i32);
            // A box of a fixed size keeps it, as GPUI's does, and what does
            // not fit overflows: no minimum, or GTK would floor it at its
            // content's when the parent allocates it.
            let size = item(widget).size;
            let fixed = match orientation {
                gtk::Orientation::Horizontal => size.width,
                _ => size.height,
            }
            .into_raw()
            .tag()
                == taffy::CompactLength::LENGTH_TAG;
            let floor = !(clips || fixed);
            (if floor { min } else { 0 }, nat.max(if floor { min } else { 0 }), -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            let style = self.style.borrow().clone();
            let space = Size {
                width: AvailableSpace::Definite(width as f32),
                height: AvailableSpace::Definite(height as f32),
            };
            let (_, placed) = solve(widget, style, space, Some((width as f32, Some(height as f32))));
            for (child, l) in placed {
                // GTK's minimum is a floor: a label cannot be drawn smaller.
                let (min_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let w = (l.size.width.round() as i32).max(min_w);
                let (min_h, ..) = child.measure(gtk::Orientation::Vertical, w);
                let h = (l.size.height.round() as i32).max(min_h);
                let at = gtk::Allocation::new(l.location.x.round() as i32, l.location.y.round() as i32, w, h);
                child.size_allocate(&at, -1);
            }
        }
    }
}

glib::wrapper! {
    /// A Tessela box: GTK children laid out by flexbox.
    pub struct FlexBox(ObjectSubclass<imp::FlexBox>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

glib::wrapper! {
    pub struct FlexLayout(ObjectSubclass<imp::FlexLayout>)
        @extends gtk::LayoutManager;
}

impl FlexBox {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    /// `role` is what assistive technologies are told it is.
    pub(crate) fn with_role(role: gtk::AccessibleRole) -> Self {
        glib::Object::builder().property("accessible-role", role).build()
    }

    fn flex(&self) -> FlexLayout {
        self.layout_manager()
            .and_downcast::<FlexLayout>()
            .expect("a FlexBox lays out with a FlexLayout")
    }

    /// How it lays out its children.
    pub(crate) fn set_container(&self, style: Style) {
        let flex = self.flex();
        let imp = flex.imp();
        if *imp.style.borrow() != style {
            *imp.style.borrow_mut() = style;
            self.queue_resize();
        }
    }

    /// GPUI's `opacity`: it fades each thing drawn, not the box as a group.
    /// The box's CSS fades its own background and border; this fades each
    /// child, so text over a faded background blends with it.
    pub(crate) fn set_fade(&self, fade: Option<f32>, hover: Option<f32>) {
        let imp = self.imp();
        if imp.fade.replace(fade) != fade || imp.hover_fade.replace(hover) != hover {
            self.queue_draw();
        }
    }

    /// Clip the children, and ask for no minimum size.
    pub(crate) fn set_clips(&self, clips: bool) {
        let flex = self.flex();
        if flex.imp().clips.replace(clips) != clips {
            self.set_overflow(if clips { gtk::Overflow::Hidden } else { gtk::Overflow::Visible });
            self.queue_resize();
        }
    }

    /// Make `want` the children, in order, taking each from wherever it is.
    pub(crate) fn set_children(&self, want: &[gtk::Widget]) {
        let mut c = self.first_child();
        while let Some(w) = c {
            c = w.next_sibling();
            if !want.contains(&w) {
                w.unparent();
            }
        }
        let mut prev: Option<gtk::Widget> = None;
        for w in want {
            if w.parent().as_ref() != Some(self.upcast_ref()) {
                crate::ui::detach(w);
            }
            w.insert_after(self, prev.as_ref());
            prev = Some(w.clone());
        }
    }
}

/// Lay `widget`'s children out in `space`. `root` fixes the box's own width
/// (and height) when GTK has decided it. Returns the box's size and each
/// child with its place.
fn solve(
    widget: &gtk::Widget,
    mut style: Style,
    space: Size<AvailableSpace>,
    root: Option<(f32, Option<f32>)>,
) -> (Size<f32>, Vec<(gtk::Widget, Layout)>) {
    // Taffy sizes a flex root by its content: one GTK has sized is fixed.
    if let Some((w, h)) = root {
        style.size.width = Dimension::length(w);
        if let Some(h) = h {
            style.size.height = Dimension::length(h);
        }
    }
    let mut tree: TaffyTree<gtk::Widget> = TaffyTree::new();
    let mut leaves = Vec::new();
    let mut c = widget.first_child();
    while let Some(child) = c {
        c = child.next_sibling();
        if !child.should_layout() {
            continue;
        }
        let leaf = tree
            .new_leaf_with_context(item(&child), child.clone())
            .expect("a taffy leaf");
        leaves.push(leaf);
    }
    let root_id = tree.new_with_children(style, &leaves).expect("a taffy node");
    let measured = tree.compute_layout_with_measure(root_id, space, |known, avail, _, child, _| {
        let Some(child) = child else { return Size::ZERO };
        measure(child, known, avail)
    });
    if let Err(e) = measured {
        log::error!("layout: {e}");
    }
    let size = tree.layout(root_id).map(|l| l.size).unwrap_or(Size::ZERO);
    let placed = leaves
        .iter()
        .filter_map(|&l| {
            let layout = *tree.layout(l).ok()?;
            Some((tree.get_node_context(l)?.clone(), layout))
        })
        .collect();
    (size, placed)
}

/// A GTK widget's size as taffy asks for it.
fn measure(child: &gtk::Widget, known: Size<Option<f32>>, avail: Size<AvailableSpace>) -> Size<f32> {
    let (min_w, nat_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
    let (min_w, nat_w) = (min_w as f32, nat_w as f32);
    let width = known.width.unwrap_or(match avail.width {
        AvailableSpace::MinContent => min_w,
        AvailableSpace::MaxContent => nat_w,
        AvailableSpace::Definite(a) => nat_w.min(a).max(min_w),
    });
    let height = known.height.unwrap_or_else(|| {
        let for_width = width.max(min_w).ceil() as i32;
        let (min_h, nat_h, ..) = child.measure(gtk::Orientation::Vertical, for_width);
        match avail.height {
            AvailableSpace::MinContent => min_h as f32,
            _ => nat_h as f32,
        }
    });
    Size { width, height }
}

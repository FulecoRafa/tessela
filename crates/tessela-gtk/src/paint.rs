//! What the drawn kinds (`Slider`, `Ring`, `Image`) are made of.
//!
//! A [`Paint`] is a leaf that draws with a closure, in GSK nodes (cairo only
//! for curves: GSK paths need GTK 4.14). Its color is its CSS `color`, so a
//! paint wears a generated class like any widget, and a theme token in it
//! follows the color scheme: GTK redraws the paint when the color changes.
//! A kind of two colors stacks two paints.
//!
//! [`Layers`] stacks its children, each the size of the whole: the paints,
//! and for a `Ring` the box its children go in.

use std::cell::RefCell;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

/// Draws a paint: the widget gives its size, `color()` and scale.
pub(crate) type Draw = Box<dyn Fn(&gtk::Snapshot, &gtk::Widget)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Paint {
        pub draw: RefCell<Option<Draw>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Paint {
        const NAME: &'static str = "TesselaPaint";
        type Type = super::Paint;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("tessela-paint");
        }
    }

    impl ObjectImpl for Paint {}

    impl WidgetImpl for Paint {
        /// Its size comes from its item style or from its [`Layers`].
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(draw) = &*self.draw.borrow() {
                draw(snapshot, self.obj().upcast_ref());
            }
        }
    }

    #[derive(Default)]
    pub struct Layers;

    #[glib::object_subclass]
    impl ObjectSubclass for Layers {
        const NAME: &'static str = "TesselaLayers";
        type Type = super::Layers;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("tessela-layers");
        }
    }

    impl ObjectImpl for Layers {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Layers {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let (mut min, mut nat) = (0, 0);
            let mut c = self.obj().first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                if child.should_layout() {
                    let (m, n, ..) = child.measure(orientation, for_size);
                    min = min.max(m);
                    nat = nat.max(n);
                }
            }
            (min, nat, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let mut c = self.obj().first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                if child.should_layout() {
                    child.allocate(width, height, -1, None);
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct Paint(ObjectSubclass<imp::Paint>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

glib::wrapper! {
    pub struct Layers(ObjectSubclass<imp::Layers>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Paint {
    /// A layer of a drawn kind: not itself told to assistive technologies.
    pub(crate) fn new(draw: impl Fn(&gtk::Snapshot, &gtk::Widget) + 'static) -> Self {
        Self::with_role(gtk::AccessibleRole::Presentation, draw)
    }

    pub(crate) fn with_role(
        role: gtk::AccessibleRole,
        draw: impl Fn(&gtk::Snapshot, &gtk::Widget) + 'static,
    ) -> Self {
        let p: Self = glib::Object::builder().property("accessible-role", role).build();
        *p.imp().draw.borrow_mut() = Some(Box::new(draw));
        p
    }
}

impl Layers {
    /// `role` is what assistive technologies are told it is.
    pub(crate) fn new(role: gtk::AccessibleRole) -> Self {
        glib::Object::builder().property("accessible-role", role).build()
    }

    /// A layer over what was added before. A paint takes no input.
    pub(crate) fn add(&self, w: &impl IsA<gtk::Widget>) {
        let w = w.as_ref();
        if w.is::<Paint>() {
            w.set_can_target(false);
        }
        w.insert_before(self, None::<&gtk::Widget>);
    }

    /// Redraw every paint in it.
    pub(crate) fn redraw(&self) {
        let mut c = self.first_child();
        while let Some(child) = c {
            c = child.next_sibling();
            if child.is::<Paint>() {
                child.queue_draw();
            }
        }
    }
}

/// A rectangle with corners of `radius`, filled.
pub(crate) fn rounded(s: &gtk::Snapshot, x: f32, y: f32, w: f32, h: f32, radius: f32, c: &gdk::RGBA) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let rect = graphene::Rect::new(x, y, w, h);
    let mut clip = gsk::RoundedRect::from_rect(rect, radius.min(w / 2.0).min(h / 2.0).max(0.0));
    clip.normalize();
    s.push_rounded_clip(&clip);
    s.append_color(c, &rect);
    s.pop();
}

/// A pill, as GPUI's `paint_quad` with `corner_radii(min(w, h) / 2)`.
pub(crate) fn pill(s: &gtk::Snapshot, x: f32, y: f32, w: f32, h: f32, c: &gdk::RGBA) {
    rounded(s, x, y, w, h, w.min(h) / 2.0, c);
}

/// A cairo context over the whole widget, in its color.
pub(crate) fn cairo(s: &gtk::Snapshot, w: &gtk::Widget) -> gtk::cairo::Context {
    let cr = s.append_cairo(&graphene::Rect::new(0.0, 0.0, w.width() as f32, w.height() as f32));
    let c = w.color();
    cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
    cr
}

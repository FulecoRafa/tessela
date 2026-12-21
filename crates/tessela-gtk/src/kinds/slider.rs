//! `Slider` (styled): a level bar that takes clicks, drags and the wheel, and
//! with `wave` a moving wave (docs/adr/0021): the GPUI renderer's `slider`
//! and `paint_wave`, prop for prop.
//!
//! The level moves without the guest: `rate` per second from `at`, the wave
//! every frame. While something moves the slider redraws on the frame clock
//! (a tick callback, only while its window is mapped); while only the level
//! creeps, on a timer; otherwise never.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};
use taffy::prelude::*;
use tessela_host::Slot;
use tessela_view::Handler;
use tessela_view::patch::Retained;
use tessela_view::styled::{self, Length};

use super::{Kind, Make, Made, Sync};
use crate::events::{self, Live};
use tessela_view::motion::{self, Motion, Params, Sample};
use crate::paint::{self, Layers, Paint};
use crate::props::{f32_of, length_of, str_of};
use crate::style::{Decl, Worn};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Slider"], make, sync, css: None }];

/// What the paints draw and the controllers change.
#[derive(Default)]
struct State {
    wavy: bool,
    thickness: f32,
    wavelength: f32,
    /// The `value` prop, 0..=1.
    value: f32,
    /// For a slider that moves by itself (`wave` or `rate`).
    timed: Option<(Params, Motion)>,
    sample: Option<Sample>,
    /// While dragged: the level under the pointer, and the last level sent.
    drag: Option<(f32, f32)>,
    /// A tick callback is on the frame clock.
    ticking: bool,
}

impl State {
    /// Where to draw the level now: under the pointer while dragged, since
    /// the guest's answer arrives a round trip later.
    fn shown(&self) -> f32 {
        match self.drag {
            Some((v, _)) => v,
            None => self.sample.map_or(self.value, |s| s.level),
        }
    }
}

type Shared = Rc<RefCell<State>>;

struct Part {
    layers: Layers,
    track: Paint,
    fill: Paint,
    worn: [Worn; 2],
    state: Shared,
    pointer: bool,
}

fn make(m: &Make) -> Made {
    let state = Shared::default();
    let layers = Layers::new(gtk::AccessibleRole::Slider);
    let track = Paint::new({
        let st = state.clone();
        move |s, w| draw_track(&st.borrow(), s, w)
    });
    let fill = Paint::new({
        let st = state.clone();
        move |s, w| draw_fill(&st.borrow(), s, w)
    });
    layers.add(&track);
    layers.add(&fill);
    drags(&layers, &state, m.slot, m.live);
    wheel(&layers, m.slot, m.live);
    let part = Part { layers: layers.clone(), track, fill, worn: Default::default(), state, pointer: false };
    Made::leaf(layers, part)
}

fn has(r: &Retained, handler: &str) -> bool {
    r.props.get(handler).and_then(Handler::from_value).is_some()
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let wavy = r.props.contains_key("wave");
    let thickness = f32_of(r, "thickness").unwrap_or(if wavy { 3.0 } else { 8.0 }).max(1.0);
    let value = f32_of(r, "value").unwrap_or(0.0).clamp(0.0, 1.0);
    let params = Params {
        value,
        rate: f32_of(r, "rate").unwrap_or(0.0),
        at: r.props.get("at").and_then(Value::as_f64),
        wave: f32_of(r, "wave").unwrap_or(0.0).clamp(0.0, 64.0),
        speed: f32_of(r, "speed").unwrap_or(7.0),
    };
    let interactive = has(r, "on_change") || has(r, "on_commit");
    // Taller than the bar when it takes input; a wave needs room for its
    // swing and the 18 px pill.
    let hit = if wavy {
        (thickness + 2.0 * params.wave + 4.0).max(18.0) + 8.0
    } else if interactive {
        thickness + 12.0
    } else {
        thickness
    };
    cx.item.size.height = Dimension::length(hit);
    cx.item.flex_shrink = 0.0;
    cx.item.size.width = match length_of(r, "width") {
        Some(Length::Px(w)) => Dimension::length(w),
        Some(Length::Percent(f)) => Dimension::percent(f / 100.0),
        None => Dimension::percent(1.0),
    };

    let color = cx.styles.color(str_of(r, "color").unwrap_or("$yellow"));
    let track = cx.styles.color(str_of(r, "track").unwrap_or("$raised"));
    let p: &mut Part = cx.part.downcast_mut().expect("the slider's part");
    let mut decl = Decl::default();
    decl.add(format!("color: {track};"));
    cx.styles.wear(&p.track, &mut p.worn[0], &decl);
    let mut decl = Decl::default();
    decl.add(format!("color: {color};"));
    cx.styles.wear(&p.fill, &mut p.worn[1], &decl);

    {
        let mut s = p.state.borrow_mut();
        s.wavy = wavy;
        s.thickness = thickness;
        s.wavelength = f32_of(r, "wavelength").unwrap_or(26.0).max(4.0);
        s.value = value;
        if wavy || params.rate != 0.0 {
            match &mut s.timed {
                Some((p, _)) => *p = params,
                None => s.timed = Some((params, Motion::new(&params, styled::now_ms()))),
            }
        } else {
            s.timed = None;
            s.sample = None;
        }
    }
    if interactive != p.pointer {
        p.layers.set_cursor_from_name(interactive.then_some("pointer"));
        p.pointer = interactive;
    }
    p.layers.update_property(&[
        gtk::accessible::Property::ValueMin(0.0),
        gtk::accessible::Property::ValueMax(1.0),
        gtk::accessible::Property::ValueNow(value as f64),
    ]);
    advance(&p.state, &p.layers);
}

// ---------------------------------------------------------------- time

/// Step the motion to now, redraw, and ask for the next redraw it needs.
fn advance(st: &Shared, layers: &Layers) {
    let sample = step(st);
    layers.redraw();
    let Some(sample) = sample else { return };
    if sample.animating {
        if !st.borrow().ticking {
            st.borrow_mut().ticking = true;
            let st = st.clone();
            layers.add_tick_callback(move |l, _| {
                let s = step(&st);
                l.redraw();
                if s.is_some_and(|s| s.animating) {
                    glib::ControlFlow::Continue
                } else {
                    st.borrow_mut().ticking = false;
                    later(&st, l);
                    glib::ControlFlow::Break
                }
            });
        }
    } else if !st.borrow().ticking {
        later(st, layers);
    }
}

fn step(st: &Shared) -> Option<Sample> {
    let mut s = st.borrow_mut();
    let (params, motion) = s.timed.as_mut()?;
    let sample = motion.step(params, styled::now_ms());
    s.sample = Some(sample);
    Some(sample)
}

/// Only the level creeps: one timed redraw at a time.
fn later(st: &Shared, layers: &Layers) {
    let delay = {
        let mut s = st.borrow_mut();
        let Some(delay) = s.sample.and_then(|x| x.tick) else { return };
        let Some((_, motion)) = s.timed.as_mut() else { return };
        if !motion.claim_tick(styled::now_ms(), delay) {
            return;
        }
        delay
    };
    let (st, weak) = (st.clone(), layers.downgrade());
    glib::timeout_add_local_once(delay, move || {
        if let Some((_, motion)) = st.borrow_mut().timed.as_mut() {
            motion.tick_fired();
        }
        if let Some(l) = weak.upgrade() {
            advance(&st, &l);
        }
    });
}

// ---------------------------------------------------------------- input

/// 0..=1 along the slider at `x`.
fn at(w: &gtk::Widget, x: f64) -> f32 {
    (x as f32 / (w.width() as f32).max(1.0)).clamp(0.0, 1.0)
}

/// A 0..=1 level as a whole percent, exact in JSON (0.79, not 0.7900000214).
fn percent(v: f32) -> f64 {
    (v as f64 * 100.0).round() / 100.0
}

/// `on_change` with whole percents only: a drag across the bar is ~100
/// events, not one per pointer motion.
fn report(ui: &Slot, live: &Live, drag: &mut (f32, f32)) {
    if !live.borrow().get("on_change").is_some_and(|h| Handler::from_value(h).is_some()) {
        return;
    }
    let v = (drag.0 * 100.0).round() / 100.0;
    if v != drag.1 {
        drag.1 = v;
        events::send(ui, live, "on_change", json!({ "value": percent(v) }));
    }
}

/// Press, drag, release: `on_change` as the level moves, then one
/// `on_commit` with the finer level (a seek), which the slider keeps showing
/// until the guest reports a new value.
fn drags(layers: &Layers, st: &Shared, ui: &Slot, live: &Live) {
    let g = gtk::GestureDrag::new();
    g.set_button(gdk::BUTTON_PRIMARY);
    {
        let (st, ui, live) = (st.clone(), ui.clone(), live.clone());
        g.connect_drag_begin(move |g, x, _| {
            let interactive = {
                let props = live.borrow();
                ["on_change", "on_commit"].iter().any(|h| props.get(*h).and_then(Handler::from_value).is_some())
            };
            if !interactive {
                g.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            g.set_state(gtk::EventSequenceState::Claimed);
            let Some(w) = g.widget() else { return };
            let mut d = (at(&w, x), -1.0);
            report(&ui, &live, &mut d);
            st.borrow_mut().drag = Some(d);
            redraw(&w);
        });
    }
    {
        let (st, ui, live) = (st.clone(), ui.clone(), live.clone());
        g.connect_drag_update(move |g, dx, _| {
            let (Some(w), Some((x0, _))) = (g.widget(), g.start_point()) else { return };
            let Some(mut d) = st.borrow().drag else { return };
            d.0 = at(&w, x0 + dx);
            report(&ui, &live, &mut d);
            st.borrow_mut().drag = Some(d);
            redraw(&w);
        });
    }
    {
        let (st, ui, live) = (st.clone(), ui.clone(), live.clone());
        g.connect_drag_end(move |g, _, _| {
            let Some((v, _)) = st.borrow_mut().drag.take() else { return };
            if live.borrow().get("on_commit").and_then(Handler::from_value).is_some() {
                if let Some((_, motion)) = st.borrow_mut().timed.as_mut() {
                    motion.commit(v, styled::now_ms());
                }
                let fine = (v as f64 * 1000.0).round() / 1000.0;
                events::send(&ui, &live, "on_commit", json!({ "value": fine }));
            }
            if let Some(w) = g.widget() {
                redraw(&w);
            }
        });
    }
    layers.add_controller(g);
}

fn redraw(w: &gtk::Widget) {
    if let Some(l) = w.downcast_ref::<Layers>() {
        l.redraw();
    }
}

/// The wheel steps a level the guest owns (volume), from its `value` prop;
/// seeking stays with clicks and drags. Only with `on_change`; otherwise the
/// wheel scrolls what is around.
fn wheel(layers: &Layers, ui: &Slot, live: &Live) {
    let c = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
    );
    let (ui, live) = (ui.clone(), live.clone());
    c.connect_scroll(move |_, _, dy| {
        let d = if dy < 0.0 { 1.0 } else if dy > 0.0 { -1.0 } else { 0.0 };
        let v = {
            let props = live.borrow();
            if d == 0.0 || props.get("on_change").and_then(Handler::from_value).is_none() {
                return glib::Propagation::Proceed;
            }
            let num = |k: &str| props.get(k).and_then(Value::as_f64).map(|v| v as f32);
            let value = num("value").unwrap_or(0.0).clamp(0.0, 1.0);
            (value + num("step").unwrap_or(0.05) * d).clamp(0.0, 1.0)
        };
        events::send(&ui, &live, "on_change", json!({ "value": percent(v) }));
        glib::Propagation::Stop
    });
    layers.add_controller(c);
}

// ---------------------------------------------------------------- drawing

/// The track: the whole bar, or with a wave the flat part after a gap.
fn draw_track(s: &State, snap: &gtk::Snapshot, w: &gtk::Widget) {
    let (width, height, t) = (w.width() as f32, w.height() as f32, s.thickness);
    let c = w.color();
    if s.wavy {
        let cut = (width * s.shown()).clamp(0.0, width);
        if cut + 8.0 < width {
            paint::pill(snap, cut + 8.0, height / 2.0 - t / 2.0, width - cut - 8.0, t, &c);
        }
    } else {
        paint::rounded(snap, 0.0, (height - t) / 2.0, width, t, t / 2.0 + 1.0, &c);
    }
}

/// The filled part: a bar, or a wave that settles at both ends, a round
/// start cap and the 5×18 pill at the level.
fn draw_fill(s: &State, snap: &gtk::Snapshot, w: &gtk::Widget) {
    let (width, height, t) = (w.width() as f32, w.height() as f32, s.thickness);
    let c = w.color();
    let level = s.shown();
    if !s.wavy {
        paint::rounded(snap, 0.0, (height - t) / 2.0, width * level, t, t / 2.0 + 1.0, &c);
        return;
    }
    let mid = height / 2.0;
    let cut = (width * level).clamp(0.0, width);
    let (amplitude, phase) = s.sample.map_or((0.0, 0.0), |x| (x.amplitude, x.phase));
    if cut > 2.0 {
        let cr = paint::cairo(snap, w);
        cr.set_line_width(t as f64);
        let mut x = 0.0f32;
        loop {
            let y = mid + motion::wave_y(x, cut, amplitude, s.wavelength, phase);
            if x == 0.0 {
                cr.move_to(x as f64, y as f64);
            } else {
                cr.line_to(x as f64, y as f64);
            }
            if x >= cut {
                break;
            }
            x = (x + 2.0).min(cut);
        }
        if let Err(e) = cr.stroke() {
            log::debug!("slider wave: {e}");
        }
        drop(cr);
        paint::pill(snap, -t / 2.0, mid - t / 2.0, t, t, &c);
    }
    let (pw, ph) = (5.0, 18.0);
    let x = (cut - pw / 2.0).clamp(0.0, (width - pw).max(0.0));
    paint::pill(snap, x, mid - ph / 2.0, pw, ph, &c);
}

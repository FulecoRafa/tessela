//! Performance: per-surface totals, a timeline of renders and what each one
//! changed.

use std::rc::Weak;

use gtk::prelude::*;
use serde_json::Value;

use super::{Dt, State, color, dirty, markup_label, section, span, with};

/// Frames in the timeline.
const BARS: usize = 180;
const CHART_H: f64 = 140.0;
/// A bar and the gap after it.
const BAR_W: f64 = 8.0;
const STEP: f64 = 10.0;

#[derive(Default)]
pub(super) struct Perf {
    pub paused: bool,
    selected: Option<u64>,
}

/// A stable color per surface.
fn tint(i: usize) -> u32 {
    [0x8ab4f8, 0x81c995, 0xfdd663, 0xc58af9, 0xf29766, 0x78d9ec][i % 6]
}

fn hex(c: u32) -> String {
    format!("#{c:06x}")
}

pub(super) struct View {
    pub root: gtk::ScrolledWindow,
    me: Weak<Dt>,
    pause: gtk::Button,
    legend: gtk::Box,
    cards: gtk::FlowBox,
    caption: gtk::Label,
    chart: gtk::DrawingArea,
    detail: gtk::Box,
}

impl View {
    pub fn new(me: &Weak<Dt>) -> Self {
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        toolbar.add_css_class("toolbar");
        let pause = super::chip("⏸ Pause", false, None);
        pause.set_valign(gtk::Align::Center);
        let m = me.clone();
        pause.connect_clicked(move |_| {
            with(&m, move |st| {
                st.perf.paused = !st.perf.paused;
                st.dirty |= dirty::PERF;
            })
        });
        toolbar.append(&pause);
        let clear = super::chip("⊘ Clear", false, None);
        clear.set_valign(gtk::Align::Center);
        let m = me.clone();
        clear.connect_clicked(move |_| {
            with(&m, move |st| {
                st.frames.clear();
                st.perf.selected = None;
                st.dirty |= dirty::PERF;
            })
        });
        toolbar.append(&clear);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        toolbar.append(&spacer);
        let legend = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        legend.set_valign(gtk::Align::Center);
        toolbar.append(&legend);

        let cards = gtk::FlowBox::new();
        cards.set_selection_mode(gtk::SelectionMode::None);
        cards.set_homogeneous(true);
        cards.set_max_children_per_line(8);
        cards.set_column_spacing(8);
        cards.set_row_spacing(8);
        cards.set_margin_start(8);
        cards.set_margin_end(8);
        cards.set_margin_top(8);
        cards.set_margin_bottom(8);

        let caption = section("");
        let chart = gtk::DrawingArea::new();
        chart.set_content_height(CHART_H as i32);
        chart.set_margin_start(8);
        chart.set_margin_end(8);
        chart.set_margin_top(8);
        let m = me.clone();
        chart.set_draw_func(move |_, cr, w, h| {
            let Some(dt) = m.upgrade() else { return };
            let Ok(st) = dt.st.try_borrow() else { return };
            draw_chart(&st, cr, w as f64, h as f64);
        });
        let click = gtk::GestureClick::new();
        let m = me.clone();
        click.connect_pressed(move |_, _, x, _| {
            let i = (x / STEP) as usize;
            with(&m, move |st| {
                let frames = last_frames(st);
                if let Some(r) = frames.get(i) {
                    // Clicking the selected bar again goes back to the list.
                    st.perf.selected = (st.perf.selected != Some(r.0)).then_some(r.0);
                    st.dirty |= dirty::PERF;
                }
            })
        });
        chart.add_controller(click);

        let detail = gtk::Box::new(gtk::Orientation::Vertical, 0);
        detail.add_css_class("mono");
        detail.set_margin_top(8);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&toolbar);
        body.append(&cards);
        body.append(&caption);
        body.append(&chart);
        body.append(&detail);
        let root = gtk::ScrolledWindow::new();
        root.set_child(Some(&body));
        root.set_hscrollbar_policy(gtk::PolicyType::Never);
        Self {
            root,
            me: me.clone(),
            pause,
            legend,
            cards,
            caption,
            chart,
            detail,
        }
    }

    pub fn draw(&self, st: &State) {
        self.pause.set_label(if st.perf.paused {
            "▶ Resume"
        } else {
            "⏸ Pause"
        });
        let surfaces = st.surfaces();
        super::clear(&self.legend);
        for (i, s) in surfaces.iter().enumerate() {
            self.legend.append(&markup_label(&format!(
                "{} {}",
                span(&hex(tint(i)), "■"),
                span(color::MUTED, s)
            )));
        }
        self.cards.remove_all();
        for (i, s) in st.overview["surfaces"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            self.cards.insert(&card(i, s), -1);
        }
        let n = last_frames(st).len();
        self.caption.set_text(&format!(
            "Renders (last {n}): height is render time, dim bars changed nothing, red tops are off the scale. Click one."
        ));
        self.chart.queue_draw();
        super::clear(&self.detail);
        match st
            .perf
            .selected
            .and_then(|s| st.frames.iter().find(|r| r.seq == s))
        {
            Some(r) => self.frame_detail(&r.v),
            None => self.recent(st),
        }
    }

    fn frame_detail(&self, v: &Value) {
        self.detail.append(&section(&format!(
            "{} at {:.3} s: render {:.2} ms, {} patches · graph {} bindings {} signals {} resources",
            v["surface"].as_str().unwrap_or(""),
            v["t"].as_f64().unwrap_or(0.0),
            v["ms"].as_f64().unwrap_or(0.0),
            v["patches"],
            v["bindings"],
            v["signals"],
            v["resources"]
        )));
        let changes: Vec<&str> = v["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if changes.is_empty() {
            let l = markup_label(&span(
                color::MUTED,
                "Nothing changed: the render produced no patches.",
            ));
            l.set_margin_start(8);
            self.detail.append(&l);
        }
        for c in changes {
            let fg = if c.starts_with('+') {
                color::OK
            } else if c.starts_with('-') {
                color::ERROR
            } else {
                color::TEXT
            };
            let l = markup_label(&span(fg, c));
            l.set_margin_start(8);
            l.set_selectable(true);
            self.detail.append(&l);
        }
    }

    /// The latest renders that changed something, newest first.
    fn recent(&self, st: &State) {
        self.detail.append(&section("Recent renders with changes"));
        for r in st
            .frames
            .iter()
            .rev()
            .filter(|r| r.v["patches"].as_u64().unwrap_or(0) > 0)
            .take(40)
        {
            let first = r.v["changes"][0].as_str().unwrap_or("");
            let more = r.v["changes"]
                .as_array()
                .map_or(0, |c| c.len().saturating_sub(1));
            let text = format!(
                "{}  {} {}  {} {}",
                span(
                    color::FAINT,
                    &format!("{:>8.3}", r.v["t"].as_f64().unwrap_or(0.0))
                ),
                span(
                    color::MUTED,
                    &format!("{:<10}", r.v["surface"].as_str().unwrap_or(""))
                ),
                span(
                    color::TEXT,
                    &format!("{:>8}", format!("{:.2} ms", r.v["ms"].as_f64().unwrap_or(0.0)))
                ),
                span(color::MUTED, &format!("{:<11}", format!("{} patches", r.v["patches"]))),
                span(
                    color::TEXT,
                    &if more > 0 {
                        format!("{first}  (+{more})")
                    } else {
                        first.to_string()
                    }
                )
            );
            let b = gtk::Button::new();
            let l = markup_label(&text);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            b.set_child(Some(&l));
            b.add_css_class("flat");
            let (m, seq) = (self.me.clone(), r.seq);
            b.connect_clicked(move |_| {
                with(&m, move |st| {
                    st.perf.selected = Some(seq);
                    st.dirty |= dirty::PERF;
                })
            });
            self.detail.append(&b);
        }
    }
}

/// The timeline's frames: (seq, surface, ms, patches).
fn last_frames(st: &State) -> Vec<(u64, String, f64, u64)> {
    st.frames
        .iter()
        .skip(st.frames.len().saturating_sub(BARS))
        .map(|r| {
            (
                r.seq,
                r.v["surface"].as_str().unwrap_or("").to_string(),
                r.v["ms"].as_f64().unwrap_or(0.0),
                r.v["patches"].as_u64().unwrap_or(0),
            )
        })
        .collect()
}

fn rgb(c: u32) -> (f64, f64, f64) {
    (
        ((c >> 16) & 0xff) as f64 / 255.0,
        ((c >> 8) & 0xff) as f64 / 255.0,
        (c & 0xff) as f64 / 255.0,
    )
}

fn draw_chart(st: &State, cr: &gtk::cairo::Context, w: f64, h: f64) {
    let surfaces = st.surfaces();
    let frames = last_frames(st);
    // Scaled to the 90th percentile (at least two frame budgets), so one
    // slow load does not flatten everything else; taller bars are capped.
    let mut times: Vec<f64> = frames.iter().map(|f| f.2).collect();
    times.sort_by(f64::total_cmp);
    let max = times
        .get(times.len() * 9 / 10)
        .copied()
        .unwrap_or(0.0)
        .max(33.4);
    for (i, (seq, surface, ms, patches)) in frames.iter().enumerate() {
        let x = i as f64 * STEP;
        if x > w {
            break;
        }
        if st.perf.selected == Some(*seq) {
            let (r, g, b) = rgb(0x1f3a5f);
            cr.set_source_rgb(r, g, b);
            cr.rectangle(x - 1.0, 0.0, BAR_W + 2.0, h);
            let _ = cr.fill();
        }
        let bh = ((ms.min(max) / max) * h).max(2.0);
        let (r, g, b) = rgb(tint(surfaces.iter().position(|s| s == surface).unwrap_or(0)));
        // Renders that changed nothing are dimmed.
        cr.set_source_rgba(r, g, b, if *patches == 0 { 0.35 } else { 1.0 });
        cr.rectangle(x, h - bh, BAR_W, bh);
        let _ = cr.fill();
        if *ms > max {
            let (r, g, b) = rgb(0xf28b82);
            cr.set_source_rgb(r, g, b);
            cr.rectangle(x, h - bh, BAR_W, 2.0);
            let _ = cr.fill();
        }
    }
    // The frame budget.
    let y = h - (16.7 / max) * h;
    let (r, g, b) = rgb(0xfdd663);
    cr.set_source_rgba(r, g, b, 0.5);
    cr.rectangle(0.0, y, w, 1.0);
    let _ = cr.fill();
    cr.set_source_rgb(r, g, b);
    cr.move_to(w - 44.0, (y - 4.0).max(10.0));
    cr.set_font_size(10.0);
    let _ = cr.show_text("16.7 ms");
    let (r, g, b) = rgb(0x3c4043);
    cr.set_source_rgb(r, g, b);
    cr.rectangle(0.0, h - 1.0, w, 1.0);
    let _ = cr.fill();
}

fn card(i: usize, s: &Value) -> gtk::Box {
    let f = |k: &str| s[k].as_f64().unwrap_or(0.0);
    let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
    b.add_css_class("card");
    b.set_size_request(250, -1);
    b.append(&markup_label(&format!(
        "{} <b>{}</b>",
        span(&hex(tint(i)), "■"),
        gtk::glib::markup_escape_text(s["name"].as_str().unwrap_or(""))
    )));
    if let Some(e) = s["error"].as_str() {
        b.add_css_class("error");
        let l = markup_label(&span(color::ERROR, e));
        l.set_wrap(true);
        b.append(&l);
    }
    let stat = |label: &str, value: String| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let l = markup_label(&span(color::MUTED, label));
        l.set_hexpand(true);
        row.append(&l);
        row.append(&gtk::Label::new(Some(&value)));
        row
    };
    b.append(&stat(
        "render avg / max",
        format!("{:.2} / {:.2} ms", f("renderAvgMs"), f("renderMaxMs")),
    ));
    b.append(&stat(
        "draw avg",
        format!("{:.2} ms × {}", f("drawAvgMs"), s["draws"]),
    ));
    b.append(&stat(
        "renders / frames",
        format!("{} / {}", s["renders"], s["frames"]),
    ));
    b.append(&stat("patches", s["patches"].to_string()));
    b.append(&stat(
        "graph",
        format!(
            "{} b · {} s · {} r",
            s["bindings"], s["signals"], s["resources"]
        ),
    ));
    b.append(&stat(
        "calls / deliveries",
        format!("{} / {}", s["calls"], s["deliveries"]),
    ));
    b.append(&stat(
        "load",
        format!("{:.0} ms, {} files", f("loadMs"), s["files"]),
    ));
    b
}

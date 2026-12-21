//! `Markdown` (ADR 0026): the blocks of [`tessela_view::markdown`] as GTK
//! boxes and labels, shaped like GPUI's (`tessela-gpui/src/markdown.rs`).
//! Read only. A link is a run the user clicks; the guest hears of it
//! (`on_link`, `{href}`) and the renderer opens nothing.
//!
//! The blocks are built again only when the source or the size changes. Each
//! paragraph is one label of Pango markup; what CSS cannot reach inside it
//! (the background of inline code) is a concrete color, written again when
//! the color scheme changes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{glib, pango};
use serde_json::json;
use taffy::prelude::*;
use tessela_host::Slot;
use tessela_view::markdown::{self, Align, Block, Inline};

use super::{Kind, Make, Made, Sync};
use crate::events::{self, Live};
use crate::layout::{FlexBox, set_item};
use crate::props::{f32_of, str_of};
use crate::style::{Decl, Styles, Worn, line_px};

pub(crate) const KINDS: &[Kind] = &[Kind { names: &["Markdown"], make, sync, css: Some(css) }];

/// The family code is drawn in (GPUI's `MONO` off macOS).
const MONO: &str = "monospace";

struct Part {
    root: FlexBox,
    slot: Slot,
    live: Live,
    /// The source and size drawn now.
    shown: Option<(String, f32)>,
    /// The classes the inner widgets wear.
    worn: Vec<Worn>,
    texts: Rc<RefCell<Texts>>,
}

/// The labels of markup, to write again when the scheme changes.
#[derive(Default)]
struct Texts {
    labels: Vec<(gtk::Label, Inline)>,
    /// Inline code's background: (dark, light).
    code_bg: (u32, u32),
    light: bool,
}

impl Texts {
    fn write(&self) {
        let bg = if self.light { self.code_bg.1 } else { self.code_bg.0 };
        for (l, inline) in &self.labels {
            let m = markup(inline, bg);
            if l.label().as_str() != m {
                l.set_markup(&m);
            }
        }
    }
}

fn make(m: &Make) -> Made {
    let root = FlexBox::with_role(gtk::AccessibleRole::Document);
    root.add_css_class("tessela-markdown");
    let texts: Rc<RefCell<Texts>> = Default::default();
    if let Some(settings) = gtk::Settings::default() {
        // `Styles::set_light` flips this; nothing else does.
        let t = Rc::downgrade(&texts);
        let id = settings.connect_gtk_application_prefer_dark_theme_notify(move |s| {
            if let Some(t) = t.upgrade() {
                let mut t = t.borrow_mut();
                t.light = !s.is_gtk_application_prefer_dark_theme();
                t.write();
            }
        });
        let id = Cell::new(Some(id));
        root.connect_destroy(move |_| {
            if let Some(id) = id.take() {
                settings.disconnect(id);
            }
        });
    }
    let part = Part {
        root: root.clone(),
        slot: m.slot.clone(),
        live: m.live.clone(),
        shown: None,
        worn: Vec::new(),
        texts,
    };
    Made::leaf(root, part)
}

fn sync(cx: &mut Sync) {
    let r = cx.r;
    let source = str_of(r, "source").unwrap_or_default();
    let size = f32_of(r, "size").unwrap_or(14.0);
    let text = cx.color(str_of(r, "color").unwrap_or("$text"));
    cx.decl.add(format!("font-size: {size}px; color: {text};"));
    cx.item.size.width = Dimension::percent(1.0);
    cx.item.min_size.width = Dimension::length(0.0);
    let code_bg = cx.styles.token_values("raised", 0x272d38);
    let light = cx.styles.is_light();
    let pal = Palette::new(cx.styles);
    let part: &mut Part = cx.part.downcast_mut().expect("the part make gave");
    part.root.set_container(column(size * 0.6));
    {
        let mut t = part.texts.borrow_mut();
        t.code_bg = code_bg;
        t.light = light;
    }
    let same = part.shown.as_ref().is_some_and(|(s, z)| s == source && *z == size);
    if !same {
        let blocks = markdown::parse(source);
        let mut b = Build {
            styles: cx.styles,
            worn: Vec::new(),
            labels: Vec::new(),
            size,
            pal,
            slot: &part.slot,
            live: &part.live,
        };
        let children: Vec<gtk::Widget> = blocks.iter().map(|x| b.block(x)).collect();
        let Build { worn, labels, .. } = b;
        part.root.set_children(&children);
        // The old classes go after the new are worn: a shared one stays.
        part.worn = worn;
        part.texts.borrow_mut().labels = labels;
        part.shown = Some((source.to_string(), size));
    }
    part.texts.borrow().write();
}

/// The colors, as CSS (GPUI's markdown palette).
struct Palette {
    muted: String,
    heading: String,
    border: String,
    code_bg: String,
}

impl Palette {
    fn new(s: &mut Styles) -> Self {
        Self {
            muted: s.token_or("textMuted", 0x565b66),
            heading: s.token_or("yellow", 0xe6b450),
            border: s.token_or("surfaceBorder", 0x2e3542),
            code_bg: s.token_or("raised", 0x272d38),
        }
    }
}

fn column(gap: f32) -> Style {
    Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        gap: Size { width: LengthPercentage::length(gap), height: LengthPercentage::length(gap) },
        ..Style::DEFAULT
    }
}

fn row(gap: f32) -> Style {
    Style {
        display: Display::Flex,
        gap: Size { width: LengthPercentage::length(gap), height: LengthPercentage::length(gap) },
        ..Style::DEFAULT
    }
}

/// The size of a heading, in body sizes (Fuchico's scale).
fn heading_scale(level: u8) -> f32 {
    match level {
        1 => 1.6,
        2 => 1.4,
        3 => 1.2,
        4 => 1.08,
        _ => 1.0,
    }
}

struct Build<'a> {
    styles: &'a mut Styles,
    worn: Vec<Worn>,
    labels: Vec<(gtk::Label, Inline)>,
    size: f32,
    pal: Palette,
    slot: &'a Slot,
    live: &'a Live,
}

impl Build<'_> {
    fn wear(&mut self, w: &impl IsA<gtk::Widget>, css: String) {
        let mut decl = Decl::default();
        decl.add(css);
        let mut worn = Worn::default();
        self.styles.wear(w, &mut worn, &decl);
        self.worn.push(worn);
    }

    /// A box of `children`; `role` is what assistive technologies are told.
    fn boxed(&mut self, role: gtk::AccessibleRole, container: Style, item: Style, children: &[gtk::Widget]) -> FlexBox {
        let b = FlexBox::with_role(role);
        b.set_container(container);
        set_item(&b, item);
        b.set_children(children);
        b
    }

    fn blocks(&mut self, blocks: &[Block]) -> Vec<gtk::Widget> {
        blocks.iter().map(|b| self.block(b)).collect()
    }

    fn block(&mut self, block: &Block) -> gtk::Widget {
        let size = self.size;
        let full = Style { size: Size { width: Dimension::percent(1.0), height: Dimension::auto() }, ..Style::DEFAULT };
        match block {
            Block::Heading(level, inline) => {
                let fs = size * heading_scale(*level);
                let color = match level {
                    1..=3 => Some(self.pal.heading.clone()),
                    6 => Some(self.pal.muted.clone()),
                    _ => None,
                };
                let color = color.map(|c| format!("color: {c};")).unwrap_or_default();
                let l = self.text_as(
                    gtk::AccessibleRole::Heading,
                    inline,
                    format!("font-size: {fs}px; line-height: {}px; font-weight: bold; {color}", line_px(fs, 1.3)),
                );
                l.update_property(&[gtk::accessible::Property::Level(*level as i32)]);
                if *level <= 2 {
                    let mut item = Style::DEFAULT;
                    item.margin.top = LengthPercentageAuto::length(size * 0.4);
                    set_item(&l, item);
                }
                l.upcast()
            }
            Block::Paragraph(inline) => self.text(inline, self.body()).upcast(),
            Block::Code(_, text) => {
                let l = plain_label();
                let fs = size * 0.9;
                self.wear(&l, format!("font-family: {MONO}; font-size: {fs}px; line-height: {}px;", line_px(fs, 1.4)));
                l.set_text(text.replace('\t', "    ").trim_end_matches('\n'));
                let mut c = Style::DEFAULT;
                let (x, y) = (LengthPercentage::length(size * 0.7), LengthPercentage::length(size * 0.5));
                c.padding = Rect { left: x, right: x, top: y, bottom: y };
                let b = self.boxed(gtk::AccessibleRole::Group, c, full, &[l.upcast()]);
                let bg = self.pal.code_bg.clone();
                self.wear(&b, format!("background-color: {bg}; border-radius: 4px;"));
                b.upcast()
            }
            Block::Quote(blocks) => {
                let children = self.blocks(blocks);
                let mut c = column(size * 0.4);
                c.padding.left = LengthPercentage::length(size * 0.8);
                let b = self.boxed(gtk::AccessibleRole::Group, c, Style::DEFAULT, &children);
                let (border, muted) = (self.pal.border.clone(), self.pal.muted.clone());
                self.wear(&b, format!("border-left: 3px solid {border}; color: {muted};"));
                b.upcast()
            }
            Block::List { start, items } => {
                let mut rows = Vec::new();
                for (k, item) in items.iter().enumerate() {
                    let mark = match (item.task, start) {
                        (Some(true), _) => "☑".to_string(),
                        (Some(false), _) => "☐".to_string(),
                        (None, Some(n)) => format!("{}.", n + k as u64),
                        (None, None) => "•".to_string(),
                    };
                    // A bullet or number is the list's to tell; a task's box is not.
                    let m = match item.task {
                        Some(_) => plain_label(),
                        None => role_label(gtk::AccessibleRole::Presentation),
                    };
                    m.set_text(&mark);
                    let muted = self.pal.muted.clone();
                    let body = self.body();
                    self.wear(&m, format!("{body} color: {muted};"));
                    let mut mi = Style::DEFAULT;
                    mi.flex_grow = 0.0;
                    mi.flex_shrink = 0.0;
                    mi.min_size.width = Dimension::length(size * 1.2);
                    set_item(&m, mi);
                    let children = self.blocks(&item.blocks);
                    let mut ci = Style::DEFAULT;
                    ci.flex_grow = 1.0;
                    ci.flex_shrink = 1.0;
                    ci.flex_basis = Dimension::percent(0.0);
                    ci.min_size.width = Dimension::length(0.0);
                    let content = self.boxed(gtk::AccessibleRole::Generic, column(size * 0.3), ci, &children);
                    if item.task == Some(true) {
                        self.wear(&content, format!("color: {muted};"));
                    }
                    rows.push(self.boxed(gtk::AccessibleRole::ListItem, row(size * 0.5), Style::DEFAULT, &[m.upcast(), content.upcast()]).upcast());
                }
                self.boxed(gtk::AccessibleRole::List, column(size * 0.2), Style::DEFAULT, &rows).upcast()
            }
            Block::Table { align, head, rows } => {
                let mut out = vec![self.table_row(align, head, true)];
                for r in rows {
                    out.push(self.table_row(align, r, false));
                }
                let b = self.boxed(gtk::AccessibleRole::Table, column(0.0), full, &out);
                let border = self.pal.border.clone();
                self.wear(&b, format!("border-top: 1px solid {border};"));
                b.upcast()
            }
            Block::Rule => {
                let mut item = full;
                item.size.height = Dimension::length(1.0);
                let m = LengthPercentageAuto::length(size * 0.3);
                item.margin.top = m;
                item.margin.bottom = m;
                let b = self.boxed(gtk::AccessibleRole::Separator, Style::DEFAULT, item, &[]);
                let border = self.pal.border.clone();
                self.wear(&b, format!("background-color: {border};"));
                b.upcast()
            }
        }
    }

    fn table_row(&mut self, align: &[Align], cells: &[Inline], head: bool) -> gtk::Widget {
        let size = self.size;
        let mut out = Vec::new();
        for (i, c) in cells.iter().enumerate() {
            let weight = if head { "font-weight: bold;" } else { "" };
            let l = self.text(c, format!("{} {weight}", self.body()));
            let mut cs = row(0.0);
            cs.justify_content = match align.get(i).copied().unwrap_or(Align::Left) {
                Align::Center => Some(JustifyContent::CENTER),
                Align::Right => Some(JustifyContent::FLEX_END),
                _ => None,
            };
            let (x, y) = (LengthPercentage::length(size * 0.5), LengthPercentage::length(size * 0.2));
            cs.padding = Rect { left: x, right: x, top: y, bottom: y };
            let mut ci = Style::DEFAULT;
            ci.flex_grow = 1.0;
            ci.flex_shrink = 1.0;
            ci.flex_basis = Dimension::percent(0.0);
            ci.min_size.width = Dimension::length(0.0);
            let role = if head { gtk::AccessibleRole::ColumnHeader } else { gtk::AccessibleRole::Cell };
            out.push(self.boxed(role, cs, ci, &[l.upcast()]).upcast());
        }
        let full = Style { size: Size { width: Dimension::percent(1.0), height: Dimension::auto() }, ..Style::DEFAULT };
        let b = self.boxed(gtk::AccessibleRole::Row, row(0.0), full, &out);
        let border = self.pal.border.clone();
        self.wear(&b, format!("border-bottom: 1px solid {border};"));
        b.upcast()
    }

    /// Body text's line, in pixels: a bare factor would be Pango's.
    fn body(&self) -> String {
        format!("line-height: {}px;", line_px(self.size, 1.5))
    }

    /// The runs as one label of markup; links go to the guest when clicked.
    fn text(&mut self, inline: &Inline, css: String) -> gtk::Label {
        self.text_as(gtk::AccessibleRole::Label, inline, css)
    }

    fn text_as(&mut self, role: gtk::AccessibleRole, inline: &Inline, css: String) -> gtk::Label {
        let l = role_label(role);
        l.set_use_markup(true);
        self.wear(&l, css);
        if inline.runs.iter().any(|r| r.style.link.is_some()) {
            let (slot, live) = (self.slot.clone(), self.live.clone());
            l.connect_activate_link(move |_, href| {
                events::send(&slot, &live, "on_link", json!({ "href": href }));
                glib::Propagation::Stop
            });
        }
        self.labels.push((l.clone(), inline.clone()));
        l
    }
}

fn plain_label() -> gtk::Label {
    role_label(gtk::AccessibleRole::Label)
}

fn role_label(role: gtk::AccessibleRole) -> gtk::Label {
    let l: gtk::Label = glib::Object::builder().property("accessible-role", role).build();
    l.set_xalign(0.0);
    l.set_yalign(0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

/// Pango markup of `inline`, inline code on `code_bg`.
fn markup(inline: &Inline, code_bg: u32) -> String {
    let mut out = String::new();
    for run in &inline.runs {
        let s = &run.style;
        let mut open = String::new();
        let mut close = String::new();
        let mut tag = |o: String, c: &str| {
            open.push_str(&o);
            close.insert_str(0, c);
        };
        if let Some(href) = &s.link {
            tag(format!("<a href=\"{}\">", glib::markup_escape_text(href)), "</a>");
        }
        if s.strong {
            tag("<b>".into(), "</b>");
        }
        if s.emphasis {
            tag("<i>".into(), "</i>");
        }
        if s.strike {
            tag("<s>".into(), "</s>");
        }
        if s.code {
            tag(format!("<span font_family=\"{MONO}\" background=\"#{code_bg:06x}\">"), "</span>");
        }
        if s.sup || s.sub {
            tag("<span fgalpha=\"80%\">".into(), "</span>");
        }
        out.push_str(&open);
        out.push_str(&glib::markup_escape_text(&run.text));
        out.push_str(&close);
    }
    out
}

fn css(s: &mut Styles) -> String {
    let link = s.token_or("cyan", 0x39bae6);
    format!(
        "tessela-box.tessela-markdown label link,
         tessela-box.tessela-markdown label link:visited,
         tessela-box.tessela-markdown label link:hover,
         tessela-box.tessela-markdown label link:active {{
           color: {link}; text-decoration-line: underline; text-decoration-color: {link}; }}\n"
    )
}

#[cfg(test)]
mod tests {
    use tessela_view::markdown::parse;

    use super::markup;

    #[test]
    fn markup_escapes_and_nests() {
        let b = parse("a **b** `c<` [d](x\"y)");
        let tessela_view::markdown::Block::Paragraph(i) = &b[0] else { panic!() };
        let m = markup(i, 0x112233);
        assert!(m.contains("<b>b</b>"), "{m}");
        assert!(m.contains("background=\"#112233\">c&lt;</span>"), "{m}");
        assert!(m.contains("<a href=\"x&quot;y\">d</a>"), "{m}");
    }
}

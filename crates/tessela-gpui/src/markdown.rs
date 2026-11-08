//! `Markdown`, drawn: the blocks of [`tessela_view::markdown`] as GPUI text
//! (docs/adr/0026). Read only. A link is a run the user clicks; the guest
//! hears of it and the renderer opens nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ElementId, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveText,
    IntoElement, ParentElement, SharedString, StrikethroughStyle, Styled, StyledText,
    UnderlineStyle, Window, div, px, relative,
};
use serde_json::json;
use tessela_host::UiEvent;
use tessela_view::markdown::{self, Align, Block, Inline};
use tessela_view::{Handler, NodeId};

/// The family code is drawn in.
pub(crate) const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "monospace"
};

/// What was parsed for each `Markdown`, by the source it came from: a frame
/// that does not change the source does not parse it again.
pub(crate) type Docs = Rc<RefCell<HashMap<(usize, NodeId), (String, Rc<Vec<Block>>)>>>;

pub(crate) struct Palette {
    pub text: Hsla,
    pub muted: Hsla,
    pub heading: Hsla,
    pub link: Hsla,
    pub code_bg: Hsla,
    pub border: Hsla,
}

pub(crate) struct Props {
    pub key: (usize, NodeId),
    pub element_id: ElementId,
    pub source: String,
    pub size: f32,
    pub palette: Palette,
    pub on_link: Option<Handler>,
    pub send: Rc<dyn Fn(UiEvent)>,
}

/// The parsed blocks of `p.source`, from the cache when it did not change.
fn blocks(docs: &Docs, p: &Props) -> Rc<Vec<Block>> {
    let mut docs = docs.borrow_mut();
    if let Some((source, blocks)) = docs.get(&p.key)
        && *source == p.source
    {
        return blocks.clone();
    }
    let blocks = Rc::new(markdown::parse(&p.source));
    docs.insert(p.key, (p.source.clone(), blocks.clone()));
    blocks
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

struct Draw<'a> {
    p: &'a Props,
    /// Text elements made so far: each one interactive needs its own id.
    count: usize,
}

pub(crate) fn markdown(docs: &Docs, p: Props, _: &mut Window, _: &mut App) -> AnyElement {
    let blocks = blocks(docs, &p);
    let mut d = Draw { p: &p, count: 0 };
    let children: Vec<AnyElement> = blocks.iter().map(|b| d.block(b)).collect();
    div()
        .flex()
        .flex_col()
        .gap(px(p.size * 0.6))
        .w_full()
        .min_w(px(0.))
        .text_size(px(p.size))
        .line_height(relative(1.5))
        .text_color(p.palette.text)
        .children(children)
        .into_any_element()
}

impl Draw<'_> {
    fn blocks(&mut self, blocks: &[Block]) -> Vec<AnyElement> {
        blocks.iter().map(|b| self.block(b)).collect()
    }

    fn block(&mut self, block: &Block) -> AnyElement {
        let pal = &self.p.palette;
        let size = self.p.size;
        match block {
            Block::Heading(level, inline) => {
                let color = if *level <= 3 { pal.heading } else { pal.text };
                let color = if *level == 6 { pal.muted } else { color };
                div()
                    .text_size(px(size * heading_scale(*level)))
                    .line_height(relative(1.3))
                    .font_weight(FontWeight::BOLD)
                    .text_color(color)
                    .when(*level <= 2, |d| d.mt(px(size * 0.4)))
                    .child(self.inline(inline))
                    .into_any_element()
            }
            Block::Paragraph(inline) => div().child(self.inline(inline)).into_any_element(),
            Block::Code(_, text) => div()
                .w_full()
                .bg(pal.code_bg)
                .rounded(px(4.))
                .px(px(size * 0.7))
                .py(px(size * 0.5))
                .font_family(SharedString::from(MONO))
                .text_size(px(size * 0.9))
                .line_height(relative(1.4))
                .child(text.replace('\t', "    "))
                .into_any_element(),
            Block::Quote(blocks) => div()
                .flex()
                .flex_col()
                .gap(px(size * 0.4))
                .border_l(px(3.))
                .border_color(pal.border)
                .pl(px(size * 0.8))
                .text_color(pal.muted)
                .children(self.blocks(blocks))
                .into_any_element(),
            Block::List { start, items } => {
                let rows: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(k, item)| {
                        let mark = match (item.task, start) {
                            (Some(true), _) => "☑".to_string(),
                            (Some(false), _) => "☐".to_string(),
                            (None, Some(n)) => format!("{}.", n + k as u64),
                            (None, None) => "•".to_string(),
                        };
                        let done = item.task == Some(true);
                        div()
                            .flex()
                            .gap(px(size * 0.5))
                            .child(
                                div()
                                    .flex_none()
                                    .min_w(px(size * 1.2))
                                    .text_color(pal.muted)
                                    .child(mark),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .gap(px(size * 0.3))
                                    .when(done, |d| d.text_color(pal.muted))
                                    .children(self.blocks(&item.blocks)),
                            )
                            .into_any_element()
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(size * 0.2))
                    .children(rows)
                    .into_any_element()
            }
            Block::Table { align, head, rows } => {
                let border = pal.border;
                let row = |cells: &[Inline], head: bool, this: &mut Self| {
                    let cells: Vec<AnyElement> = cells
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let a = align.get(i).copied().unwrap_or(Align::Left);
                            div()
                                .flex()
                                .flex_1()
                                .min_w(px(0.))
                                .px(px(size * 0.5))
                                .py(px(size * 0.2))
                                .when(a == Align::Center, |d| d.justify_center())
                                .when(a == Align::Right, |d| d.justify_end())
                                .when(head, |d| d.font_weight(FontWeight::BOLD))
                                .child(this.inline(c))
                                .into_any_element()
                        })
                        .collect();
                    div()
                        .flex()
                        .w_full()
                        .border_b(px(1.))
                        .border_color(border)
                        .children(cells)
                        .into_any_element()
                };
                let mut out = vec![row(head, true, self)];
                for r in rows {
                    out.push(row(r, false, self));
                }
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .border_t(px(1.))
                    .border_color(border)
                    .children(out)
                    .into_any_element()
            }
            Block::Rule => div()
                .w_full()
                .h(px(1.))
                .my(px(size * 0.3))
                .bg(pal.border)
                .into_any_element(),
        }
    }

    /// The runs as one text, styled; links go to the guest when clicked.
    fn inline(&mut self, inline: &Inline) -> AnyElement {
        let pal = &self.p.palette;
        let mut text = String::new();
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut mono: Vec<(Range<usize>, SharedString)> = Vec::new();
        let mut links: Vec<(Range<usize>, String)> = Vec::new();
        for run in &inline.runs {
            let start = text.len();
            text.push_str(&run.text);
            let range = start..text.len();
            let s = &run.style;
            let mut h = HighlightStyle::default();
            if s.strong {
                h.font_weight = Some(FontWeight::BOLD);
            }
            if s.emphasis {
                h.font_style = Some(FontStyle::Italic);
            }
            if s.strike {
                h.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
            }
            if s.code {
                h.background_color = Some(pal.code_bg);
                mono.push((range.clone(), SharedString::from(MONO)));
            }
            if s.sup || s.sub {
                h.fade_out = Some(0.2);
            }
            if let Some(href) = &s.link {
                h.color = Some(pal.link);
                h.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(pal.link),
                    wavy: false,
                });
                links.push((range.clone(), href.clone()));
            }
            if h != HighlightStyle::default() {
                highlights.push((range, h));
            }
        }
        let styled = StyledText::new(text)
            .with_highlights(highlights)
            .with_font_family_overrides(mono);
        let (Some(handler), false) = (self.p.on_link.clone(), links.is_empty()) else {
            return styled.into_any_element();
        };
        self.count += 1;
        let id = ElementId::NamedChild(
            std::sync::Arc::new(self.p.element_id.clone()),
            SharedString::from(format!("t{}", self.count)),
        );
        let send = self.p.send.clone();
        let (ranges, hrefs): (Vec<_>, Vec<_>) = links.into_iter().unzip();
        InteractiveText::new(id, styled)
            .on_click(ranges, move |i, _, _| {
                send(UiEvent::new(handler.clone(), json!({ "href": hrefs[i] })));
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext};

    use super::*;

    struct Bench {
        docs: Docs,
        source: String,
        sent: Rc<RefCell<Vec<UiEvent>>>,
    }

    impl Render for Bench {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Props {
                key: (0, 1),
                element_id: "md".into(),
                source: self.source.clone(),
                size: 14.,
                palette: Palette {
                    text: gpui::white(),
                    muted: gpui::white(),
                    heading: gpui::white(),
                    link: gpui::white(),
                    code_bg: gpui::black(),
                    border: gpui::white(),
                },
                on_link: Some(Handler::Fn(1)),
                send: {
                    let sent = self.sent.clone();
                    Rc::new(move |e| sent.borrow_mut().push(e))
                },
            };
            div().size_full().child(markdown(&self.docs, p, window, cx))
        }
    }

    #[gpui::test]
    fn a_document_is_drawn_and_parsed_once_per_source(cx: &mut TestAppContext) {
        let src = "# Title\n\nText with a [link](x) and `code`.\n\n- [x] a\n- b\n\n| a | b |\n|-|-|\n| 1 | 2 |\n\n> q\n\n---\n\n```\ncode\n```\n";
        let (bench, cx) = cx.add_window_view(|_, _| Bench {
            docs: Rc::default(),
            source: src.into(),
            sent: Rc::default(),
        });
        cx.run_until_parked();
        let first = bench.read_with(cx, |b, _| b.docs.borrow()[&(0, 1)].1.clone());
        assert_eq!(first.len(), 7);
        bench.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let again = bench.read_with(cx, |b, _| b.docs.borrow()[&(0, 1)].1.clone());
        assert!(Rc::ptr_eq(&first, &again), "not parsed again");
        bench.update(cx, |b, cx| {
            b.source = "other".into();
            cx.notify();
        });
        cx.run_until_parked();
        let other = bench.read_with(cx, |b, _| b.docs.borrow()[&(0, 1)].1.clone());
        assert_eq!(other.len(), 1);
    }

    #[gpui::test]
    fn a_link_clicked_goes_to_the_guest(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, point};
        use serde_json::Value;
        let (bench, cx) = cx.add_window_view(|_, _| Bench {
            docs: Rc::default(),
            source: "[here](https://example.org) and on".into(),
            sent: Rc::default(),
        });
        cx.run_until_parked();
        let at = point(px(8.), px(8.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let sent: Vec<Value> = bench.read_with(cx, |b, _| {
            b.sent.borrow().iter().map(|e| e.payload.clone()).collect()
        });
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], json!({ "href": "https://example.org" }));
        // Past the link, nothing.
        let off = point(px(200.), px(8.));
        cx.simulate_mouse_down(off, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(off, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(bench.read_with(cx, |b, _| b.sent.borrow().len()), 1);
    }
}

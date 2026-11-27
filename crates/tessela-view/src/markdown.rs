//! `Markdown`, read: the source parsed into blocks of styled runs, without
//! pixels (docs/adr/0026). GPUI draws the blocks; the fallback turns them
//! into lines of `Text`.
//!
//! CommonMark with tables, strikethrough, task lists, superscript and
//! subscript. What would reach outside the text does not: images show their
//! description, raw HTML shows as text, and a link is only a run the user
//! can click, which the guest hears of (`on_link`) and decides about.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// How much of a source is read: past it, the text is cut at a line.
pub const MAX_SOURCE: usize = 256 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    pub sup: bool,
    pub sub: bool,
    /// The target of a link, as written.
    pub link: Option<String>,
}

/// A piece of text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

/// Text that flows: runs, with a hard break as `\n`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inline {
    pub runs: Vec<Run>,
}

impl Inline {
    /// The text without its styles.
    pub fn plain(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.iter().all(|r| r.text.is_empty())
    }

    fn push(&mut self, text: &str, style: &Style) {
        if text.is_empty() {
            return;
        }
        match self.runs.last_mut() {
            Some(last) if last.style == *style => last.text.push_str(text),
            _ => self.runs.push(Run {
                text: text.to_string(),
                style: style.clone(),
            }),
        }
    }

    fn trim_end(&mut self) {
        while let Some(last) = self.runs.last_mut() {
            let len = last.text.trim_end().len();
            last.text.truncate(len);
            if !last.text.is_empty() {
                break;
            }
            self.runs.pop();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// A task list item: done or not.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// 1 to 6.
    Heading(u8, Inline),
    Paragraph(Inline),
    /// Its language, as the fence says, and its text.
    Code(Option<String>, String),
    Quote(Vec<Block>),
    /// Numbered from `start`, or with bullets.
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Table {
        align: Vec<Align>,
        head: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
    Rule,
}

/// Where the parser is: the blocks being filled, innermost last.
enum Frame {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List(Option<u64>, Vec<Item>),
    Item(Option<bool>, Vec<Block>),
}

impl Frame {
    fn blocks(&mut self) -> &mut Vec<Block> {
        match self {
            Frame::Root(b) | Frame::Quote(b) | Frame::Item(_, b) => b,
            Frame::List(_, items) => {
                // Text straight in a list (never from the parser): an item.
                if items.is_empty() {
                    items.push(Item {
                        task: None,
                        blocks: Vec::new(),
                    });
                }
                &mut items.last_mut().unwrap().blocks
            }
        }
    }
}

struct Table {
    align: Vec<Align>,
    head: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    in_head: bool,
}

struct Builder {
    frames: Vec<Frame>,
    /// The text of the block being read: a paragraph, heading or cell.
    inline: Option<Inline>,
    /// The styles open around the text, innermost last.
    style: Vec<Style>,
    code: Option<(Option<String>, String)>,
    table: Option<Table>,
    heading: Option<u8>,
}

impl Builder {
    fn style(&self) -> Style {
        self.style.last().cloned().unwrap_or_default()
    }

    fn with(&mut self, f: impl FnOnce(&mut Style)) {
        let mut s = self.style();
        f(&mut s);
        self.style.push(s);
    }

    fn text(&mut self, text: &str) {
        if let Some((_, code)) = &mut self.code {
            code.push_str(text);
            return;
        }
        let style = self.style();
        self.inline.get_or_insert_default().push(text, &style);
    }

    fn block(&mut self, block: Block) {
        self.frames.last_mut().unwrap().blocks().push(block);
    }

    /// Ends the text being read as a paragraph, if it is not a heading or a
    /// cell: the text of a tight list item.
    fn flush(&mut self) {
        if let Some(mut inline) = self.inline.take() {
            inline.trim_end();
            if !inline.is_empty() {
                self.block(Block::Paragraph(inline));
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.frames.push(Frame::Quote(Vec::new()));
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .filter(|l| !l.is_empty())
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => self.flush(),
            Tag::List(start) => {
                self.flush();
                self.frames.push(Frame::List(start, Vec::new()));
            }
            Tag::Item => {
                self.flush();
                self.frames.push(Frame::Item(None, Vec::new()));
            }
            Tag::Table(align) => {
                self.flush();
                self.table = Some(Table {
                    align: align
                        .into_iter()
                        .map(|a| match a {
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::Right,
                            Alignment::None | Alignment::Left => Align::Left,
                        })
                        .collect(),
                    head: Vec::new(),
                    rows: Vec::new(),
                    in_head: false,
                });
            }
            Tag::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = true;
                }
            }
            Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
            }
            Tag::TableCell => self.inline = Some(Inline::default()),
            Tag::Emphasis => self.with(|s| s.emphasis = true),
            Tag::Strong => self.with(|s| s.strong = true),
            Tag::Strikethrough => self.with(|s| s.strike = true),
            Tag::Superscript => self.with(|s| s.sup = true),
            Tag::Subscript => self.with(|s| s.sub = true),
            Tag::Link { dest_url, .. } => {
                let to = dest_url.to_string();
                self.with(|s| s.link = Some(to));
            }
            // The description stands for it; nothing is fetched.
            Tag::Image { .. } => self.with(|s| s.emphasis = true),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                let mut inline = self.inline.take().unwrap_or_default();
                inline.trim_end();
                let level = self.heading.take().unwrap_or(1);
                self.block(Block::Heading(level, inline));
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                if let Some(Frame::Quote(blocks)) = self.frames.pop() {
                    self.block(Block::Quote(blocks));
                }
            }
            TagEnd::CodeBlock => {
                if let Some((lang, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.block(Block::Code(lang, text));
                }
            }
            TagEnd::HtmlBlock => self.flush(),
            TagEnd::List(_) => {
                self.flush();
                if let Some(Frame::List(start, items)) = self.frames.pop() {
                    self.block(Block::List { start, items });
                }
            }
            TagEnd::Item => {
                self.flush();
                if let Some(Frame::Item(task, blocks)) = self.frames.pop()
                    && let Some(Frame::List(_, items)) = self.frames.last_mut()
                {
                    items.push(Item { task, blocks });
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = false;
                }
            }
            TagEnd::TableCell => {
                let mut cell = self.inline.take().unwrap_or_default();
                cell.trim_end();
                if let Some(t) = &mut self.table {
                    if t.in_head {
                        t.head.push(cell);
                    } else if let Some(row) = t.rows.last_mut() {
                        row.push(cell);
                    }
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.block(Block::Table {
                        align: t.align,
                        head: t.head,
                        rows: t.rows,
                    });
                }
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image => {
                self.style.pop();
            }
            _ => {}
        }
    }
}

/// `source` as blocks.
pub fn parse(source: &str) -> Vec<Block> {
    let source = cut(source);
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT;
    let mut b = Builder {
        frames: vec![Frame::Root(Vec::new())],
        inline: None,
        style: Vec::new(),
        code: None,
        table: None,
        heading: None,
    };
    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(tag) => b.start(tag),
            Event::End(tag) => b.end(tag),
            Event::Text(t) => b.text(&t),
            Event::Code(t) => {
                b.with(|s| s.code = true);
                b.text(&t);
                b.style.pop();
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => b.text(&t),
            // Shown, never interpreted.
            Event::Html(t) | Event::InlineHtml(t) => {
                if b.code.is_some() {
                    b.text(&t);
                } else {
                    b.text(t.trim_end_matches('\n'));
                }
            }
            Event::FootnoteReference(t) => b.text(&format!("[{t}]")),
            Event::SoftBreak => b.text(" "),
            Event::HardBreak => b.text("\n"),
            Event::Rule => {
                b.flush();
                b.block(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                if let Some(Frame::Item(task, _)) = b.frames.last_mut() {
                    *task = Some(done);
                }
            }
        }
    }
    b.flush();
    while b.frames.len() > 1 {
        // Unclosed frames cannot happen with the parser, but stay safe.
        match b.frames.pop() {
            Some(Frame::Quote(blocks)) => b.block(Block::Quote(blocks)),
            Some(Frame::List(start, items)) => b.block(Block::List { start, items }),
            Some(Frame::Item(task, blocks)) => {
                if let Some(Frame::List(_, items)) = b.frames.last_mut() {
                    items.push(Item { task, blocks });
                }
            }
            _ => {}
        }
    }
    match b.frames.pop() {
        Some(Frame::Root(blocks)) => blocks,
        _ => Vec::new(),
    }
}

/// At most [`MAX_SOURCE`] bytes, cut at a line.
fn cut(source: &str) -> &str {
    if source.len() <= MAX_SOURCE {
        return source;
    }
    let mut end = MAX_SOURCE;
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let end = source[..end].rfind('\n').unwrap_or(end);
    &source[..end]
}

/// The blocks as lines of plain text, each with how far it is indented and
/// what it is, for renderers that only draw text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub kind: LineKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Heading(u8),
    Body,
    /// Code, quotes and rules: dimmed.
    Muted,
}

pub fn lines(blocks: &[Block]) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 && !matches!(block, Block::List { .. }) {
            out.push(Line {
                text: String::new(),
                kind: LineKind::Body,
            });
        }
        block_lines(block, "", &mut out);
    }
    out
}

fn block_lines(block: &Block, indent: &str, out: &mut Vec<Line>) {
    let mut line = |text: String, kind| {
        out.push(Line {
            text: format!("{indent}{text}"),
            kind,
        })
    };
    match block {
        Block::Heading(level, inline) => line(inline.plain(), LineKind::Heading(*level)),
        Block::Paragraph(inline) => {
            for l in inline.plain().split('\n') {
                line(l.to_string(), LineKind::Body);
            }
        }
        Block::Code(_, text) => {
            for l in text.split('\n') {
                line(format!("    {}", l.replace('\t', "    ")), LineKind::Muted);
            }
        }
        Block::Quote(blocks) => {
            let inner = format!("{indent}│ ");
            for b in blocks {
                block_lines(b, &inner, out);
            }
        }
        Block::List { start, items } => {
            for (k, item) in items.iter().enumerate() {
                let mark = match (item.task, start) {
                    (Some(true), _) => "☑ ".to_string(),
                    (Some(false), _) => "☐ ".to_string(),
                    (None, Some(n)) => format!("{}. ", n + k as u64),
                    (None, None) => "• ".to_string(),
                };
                let inner = format!("{indent}{}", " ".repeat(mark.chars().count()));
                let at = out.len();
                for b in &item.blocks {
                    block_lines(b, &inner, out);
                }
                // The mark goes on the item's first line.
                match out.get_mut(at) {
                    Some(first) => {
                        first.text = format!("{indent}{mark}{}", &first.text[inner.len()..]);
                    }
                    None => out.push(Line {
                        text: format!("{indent}{mark}"),
                        kind: LineKind::Body,
                    }),
                }
            }
        }
        Block::Table { head, rows, .. } => {
            let row = |cells: &[Inline]| {
                cells
                    .iter()
                    .map(Inline::plain)
                    .collect::<Vec<_>>()
                    .join(" │ ")
            };
            line(row(head), LineKind::Heading(6));
            for r in rows {
                line(row(r), LineKind::Body);
            }
        }
        Block::Rule => line("───".into(), LineKind::Muted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, style: Style) -> Run {
        Run {
            text: text.into(),
            style,
        }
    }

    #[test]
    fn headings_paragraphs_and_styles() {
        let blocks = parse("# Title\n\nSome **bold** and *it*\nwrapped, `code` ~~gone~~.");
        assert_eq!(blocks.len(), 2);
        let Block::Heading(1, title) = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(title.plain(), "Title");
        let Block::Paragraph(p) = &blocks[1] else {
            panic!()
        };
        assert_eq!(p.plain(), "Some bold and it wrapped, code gone.");
        let strong = Style {
            strong: true,
            ..Style::default()
        };
        assert_eq!(p.runs[1], run("bold", strong));
        assert!(p.runs.iter().any(|r| r.style.code && r.text == "code"));
        assert!(p.runs.iter().any(|r| r.style.strike && r.text == "gone"));
    }

    #[test]
    fn a_link_is_a_run_with_its_target() {
        let blocks = parse("See [the docs](https://example.org/a) now.");
        let Block::Paragraph(p) = &blocks[0] else {
            panic!()
        };
        let link = p.runs.iter().find(|r| r.style.link.is_some()).unwrap();
        assert_eq!(link.text, "the docs");
        assert_eq!(link.style.link.as_deref(), Some("https://example.org/a"));
    }

    #[test]
    fn lists_nest_and_tasks_keep_their_state() {
        let blocks = parse("- one\n- [x] done\n  1. inner\n  2. more\n- [ ] todo\n");
        let Block::List { start: None, items } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].task, Some(true));
        assert_eq!(items[2].task, Some(false));
        assert!(matches!(
            &items[1].blocks[1],
            Block::List { start: Some(1), items } if items.len() == 2
        ));
        let lines: Vec<_> = lines(&blocks).into_iter().map(|l| l.text).collect();
        assert_eq!(
            lines,
            ["• one", "☑ done", "  1. inner", "  2. more", "☐ todo"]
        );
    }

    #[test]
    fn code_quotes_tables_and_rules() {
        let src =
            "```rust\nfn main() {}\n```\n\n> quoted\n\n| a | b |\n|:-|-:|\n| 1 | 2 |\n\n---\n";
        let blocks = parse(src);
        assert_eq!(
            blocks[0],
            Block::Code(Some("rust".into()), "fn main() {}".into())
        );
        assert!(matches!(&blocks[1], Block::Quote(b) if b.len() == 1));
        let Block::Table { align, head, rows } = &blocks[2] else {
            panic!("{blocks:?}")
        };
        assert_eq!(align, &[Align::Left, Align::Right]);
        assert_eq!(head[1].plain(), "b");
        assert_eq!(rows[0][0].plain(), "1");
        assert_eq!(blocks[3], Block::Rule);
    }

    #[test]
    fn nothing_reaches_outside_the_text() {
        let blocks = parse("![a cat](https://x/cat.png)\n\n<script>alert(1)</script>\n");
        let Block::Paragraph(p) = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(p.plain(), "a cat");
        assert!(p.runs.iter().all(|r| r.style.link.is_none()));
        let shown: String = lines(&blocks).into_iter().map(|l| l.text).collect();
        assert!(shown.contains("<script>alert(1)</script>"), "{shown}");
    }

    #[test]
    fn a_huge_source_is_cut_at_a_line() {
        let src = "line\n".repeat(MAX_SOURCE / 4);
        let blocks = parse(&src);
        let Block::Paragraph(p) = &blocks[0] else {
            panic!()
        };
        assert!(p.plain().len() <= MAX_SOURCE);
        assert!(p.plain().ends_with("line"));
    }
}

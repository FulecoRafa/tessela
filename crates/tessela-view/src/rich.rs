//! Rich components (docs/adr/0026): what an app of documents needs and the
//! styled primitives do not give, a `TextArea` to write in, `Markdown` to
//! read and a `Tree` of rows that open.
//!
//! Like the styled primitives, they are in the default vocabulary but not in
//! [`CORE`]: each has a fallback in core components, so the terminal and
//! headless renderers show the text, and GPUI draws them natively. Their
//! models are here, without pixels: the editing of [`crate::edit`] for the
//! text area.
//!
//! [`CORE`]: crate::CORE

use std::sync::Arc;

use crate::{ComponentSpec, Node, PropSpec, PropType};

/// Lines of text the user edits: the editing of `Input` with line breaks,
/// rows that wrap and a scroll.
pub const TEXTAREA: &str = "TextArea";
/// A Markdown source, drawn to be read (crate::markdown).
pub const MARKDOWN: &str = "Markdown";

/// Rows that open to show the rows under them, drawn as they scroll into
/// view (crate::tree).
pub const TREE: &str = "Tree";

/// Names of the rich components.
pub const RICH: &[&str] = &[TEXTAREA, MARKDOWN, TREE];

const fn opt(name: &'static str, ty: PropType) -> PropSpec {
    PropSpec {
        name,
        ty,
        required: false,
    }
}
const fn req(name: &'static str, ty: PropType) -> PropSpec {
    PropSpec {
        name,
        ty,
        required: true,
    }
}

const TEXT_EVENT: PropType = PropType::Handler {
    payload: "{ value: string }",
};
const KEY_EVENT: PropType = PropType::Handler {
    payload: "{ key: string, value: string }",
};

const TEXTAREA_PROPS: &[PropSpec] = &[
    req("value", PropType::String),
    opt("placeholder", PropType::String),
    opt("size", PropType::Number),
    opt("color", PropType::Color),
    opt("autofocus", PropType::Bool),
    // How many rows tall it is at least (3); it grows with its container.
    opt("rows", PropType::Number),
    opt("on_change", TEXT_EVENT),
    // Ctrl+Enter (Command+Enter on macOS): Enter is a line break.
    opt("on_submit", TEXT_EVENT),
    // Keys the area does not edit with: Escape, Tab and the chords that are
    // not its own. Up, down and Page Up/Down move in the text.
    opt("on_key", KEY_EVENT),
];

const LINK_EVENT: PropType = PropType::Handler {
    payload: "{ href: string }",
};

const MARKDOWN_PROPS: &[PropSpec] = &[
    req("source", PropType::String),
    // The size of body text (14); headings are larger.
    opt("size", PropType::Number),
    opt("color", PropType::Color),
    // A link was clicked. Nothing is opened unless the guest does it.
    opt("on_link", LINK_EVENT),
];

const ID_EVENT: PropType = PropType::Handler {
    payload: "{ id: string }",
};

const TREE_PROPS: &[PropSpec] = &[
    req("items", PropType::Items),
    // The id the cursor is on; it follows when this changes.
    opt("selected", PropType::String),
    opt("size", PropType::Number),
    // The font of the items' icons, e.g. "Phosphor-Fill".
    opt("icon_font", PropType::String),
    opt("autofocus", PropType::Bool),
    // A branch opened or closed, by the user: { id, open }.
    opt(
        "on_toggle",
        PropType::Handler {
            payload: "{ id: string, open: boolean }",
        },
    ),
    // The cursor moved to a row.
    opt("on_select", ID_EVENT),
    // A leaf was opened: Enter, or a second click.
    opt("on_open", ID_EVENT),
];

pub(crate) fn specs() -> Vec<ComponentSpec> {
    let spec = |name, shorthand, props, children, f: fn(&Node) -> Node| ComponentSpec {
        name,
        shorthand,
        props,
        children,
        fallback: Some(Arc::new(f)),
    };
    vec![
        spec(
            TEXTAREA,
            Some("value"),
            TEXTAREA_PROPS,
            false,
            textarea_fallback,
        ),
        spec(
            MARKDOWN,
            Some("source"),
            MARKDOWN_PROPS,
            false,
            markdown_fallback,
        ),
        spec(TREE, None, TREE_PROPS, false, tree_fallback),
    ]
}

/// A line of `Text` for each row, indented, with what is open by the
/// items' word; the selected row accented.
fn tree_fallback(n: &Node) -> Node {
    use std::collections::HashSet;

    use crate::tree::{self, Item};
    let items = n.props.get("items").map(tree::items).unwrap_or_default();
    fn open(items: &[Item], out: &mut HashSet<String>) {
        for i in items {
            if i.open == Some(true) {
                out.insert(i.id.clone());
            }
            open(&i.children, out);
        }
    }
    let mut is_open = HashSet::new();
    open(&items, &mut is_open);
    let selected = n.str("selected");
    let mut out = Node::new("Column");
    for row in tree::flatten(&items, &is_open) {
        let mark = match (row.branch, row.open) {
            (true, true) => "▾ ",
            (true, false) => "▸ ",
            _ => "  ",
        };
        let mut text = format!("{}{mark}{}", "  ".repeat(row.depth), row.label);
        if let Some(d) = &row.detail {
            text.push_str("  ");
            text.push_str(d);
        }
        let mut t = Node::new("Text").prop("text", text);
        if selected == Some(row.id.as_str()) {
            t = t.prop("tone", "accent");
        }
        out.children.push(t);
    }
    out
}

/// A line of `Text` for each line of the document: headings accented, code
/// and quotes dimmed.
fn markdown_fallback(n: &Node) -> Node {
    use crate::markdown::{self, LineKind};
    let mut out = Node::new("Column");
    let blocks = markdown::parse(n.str("source").unwrap_or(""));
    for line in markdown::lines(&blocks) {
        let mut text = Node::new("Text").prop("text", line.text);
        match line.kind {
            LineKind::Heading(_) => text = text.prop("tone", "accent"),
            LineKind::Muted => text = text.prop("tone", "muted"),
            LineKind::Body => {}
        }
        out.children.push(text);
    }
    out
}

/// The text as lines of `Text`, or the placeholder dimmed.
fn textarea_fallback(n: &Node) -> Node {
    match n.str("value").filter(|v| !v.is_empty()) {
        Some(v) => {
            let mut out = Node::new("Column");
            for line in crate::edit::multi_line(v).split('\n') {
                out.children
                    .push(Node::new("Text").prop("text", line.replace('\t', "    ")));
            }
            out
        }
        None => Node::new("Text")
            .prop("text", n.str("placeholder").unwrap_or(""))
            .prop("tone", "muted"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_area_falls_back_to_its_lines() {
        let n = Node::new(TEXTAREA).prop("value", "one\r\ntwo\n\tthree");
        let out = textarea_fallback(&n);
        assert_eq!(out.kind, "Column");
        let lines: Vec<_> = out
            .children
            .iter()
            .map(|c| c.str("text").unwrap())
            .collect();
        assert_eq!(lines, ["one", "two", "    three"]);
        let empty = Node::new(TEXTAREA)
            .prop("value", "")
            .prop("placeholder", "Write");
        let out = textarea_fallback(&empty);
        assert_eq!(
            (out.kind.as_str(), out.str("text")),
            ("Text", Some("Write"))
        );
    }

    #[test]
    fn a_tree_falls_back_to_indented_rows() {
        let items = serde_json::json!([
            { "id": "a", "label": "src", "open": true, "children": [
                { "id": "b", "label": "lib.rs", "detail": "2 KB" },
            ]},
            { "id": "c", "label": "docs", "branch": true },
        ]);
        let n = Node::new(TREE).prop("items", items).prop("selected", "b");
        let out = tree_fallback(&n);
        let lines: Vec<_> = out
            .children
            .iter()
            .map(|c| (c.str("text").unwrap(), c.str("tone")))
            .collect();
        assert_eq!(
            lines,
            [
                ("▾ src", None),
                ("    lib.rs  2 KB", Some("accent")),
                ("▸ docs", None)
            ]
        );
    }

    #[test]
    fn markdown_falls_back_to_lines_of_text() {
        let n = Node::new(MARKDOWN).prop("source", "# Hi\n\nbody\n\n    code");
        let out = markdown_fallback(&n);
        let lines: Vec<_> = out
            .children
            .iter()
            .map(|c| (c.str("text").unwrap(), c.str("tone")))
            .collect();
        assert_eq!(
            lines,
            [
                ("Hi", Some("accent")),
                ("", None),
                ("body", None),
                ("", None),
                ("    code", Some("muted"))
            ]
        );
    }
}

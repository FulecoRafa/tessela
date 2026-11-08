//! `Tree`, as a model: the items a guest gives, which of them are open, the
//! rows that shows, and what keys do there (docs/adr/0026). The renderer
//! keeps what is open and where the cursor is; the guest hears of each
//! change and may say otherwise.
//!
//! The keys are Fuchico's explorer's: up and down move, right opens a branch
//! or goes into it, left closes it or goes to its parent, enter opens or
//! toggles, and typing finds by the start of a label.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// At most this many items in a tree, and this deep: past them it is cut.
pub const MAX_ITEMS: usize = 100_000;
pub const MAX_DEPTH: usize = 64;
/// Typed characters form one search until this long without typing.
pub const TYPE_AHEAD_RESET: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub id: String,
    pub label: String,
    /// A glyph drawn before the label (in the tree's `icon_font`).
    pub icon: Option<String>,
    /// Dim text after the label.
    pub detail: Option<String>,
    pub children: Vec<Item>,
    /// It can open even without children: they come once it does.
    pub branch: bool,
    /// What the guest says about it being open, if anything.
    pub open: Option<bool>,
}

impl Item {
    pub fn is_branch(&self) -> bool {
        self.branch || !self.children.is_empty()
    }
}

/// Whether `v` is a list of items: `{ id, label, icon?, detail?, children?,
/// branch?, open? }`, children being items too.
pub fn is_items(v: &Value) -> bool {
    fn item(v: &Value, depth: usize) -> bool {
        let Some(o) = v.as_object() else { return false };
        let opt_str = |k| {
            o.get(k)
                .is_none_or(|v: &Value| v.is_string() || v.is_null())
        };
        let opt_bool = |k| {
            o.get(k)
                .is_none_or(|v: &Value| v.is_boolean() || v.is_null())
        };
        o.get("id").is_some_and(Value::is_string)
            && o.get("label").is_some_and(Value::is_string)
            && opt_str("icon")
            && opt_str("detail")
            && opt_bool("branch")
            && opt_bool("open")
            && o.get("children")
                .is_none_or(|c| c.is_null() || list(c, depth + 1))
    }
    fn list(v: &Value, depth: usize) -> bool {
        depth <= MAX_DEPTH
            && v.as_array()
                .is_some_and(|a| a.iter().all(|i| item(i, depth)))
    }
    list(v, 0)
}

/// The items in `v`, as many as fit in [`MAX_ITEMS`] and [`MAX_DEPTH`].
/// What is not an item is skipped.
pub fn items(v: &Value) -> Vec<Item> {
    fn list(v: &Value, depth: usize, budget: &mut usize) -> Vec<Item> {
        let Some(a) = v.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in a {
            if *budget == 0 {
                break;
            }
            let Some(o) = i.as_object() else { continue };
            let (Some(id), Some(label)) = (
                o.get("id").and_then(Value::as_str),
                o.get("label").and_then(Value::as_str),
            ) else {
                continue;
            };
            *budget -= 1;
            let s = |k| o.get(k).and_then(Value::as_str).map(str::to_string);
            let children = match o.get("children") {
                Some(c) if depth < MAX_DEPTH => list(c, depth + 1, budget),
                _ => Vec::new(),
            };
            out.push(Item {
                id: id.to_string(),
                label: label.to_string(),
                icon: s("icon"),
                detail: s("detail"),
                children,
                branch: o.get("branch").and_then(Value::as_bool).unwrap_or(false),
                open: o.get("open").and_then(Value::as_bool),
            });
        }
        out
    }
    list(v, 0, &mut MAX_ITEMS.clone())
}

/// A row shown: an item, how deep, and whether it is open.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub detail: Option<String>,
    pub depth: usize,
    pub branch: bool,
    pub open: bool,
    /// The row of its parent, if it has one.
    pub parent: Option<usize>,
}

/// The rows `items` shows with `open` open: each item, then its children
/// when it is open.
pub fn flatten(items: &[Item], open: &HashSet<String>) -> Vec<Row> {
    fn walk(
        items: &[Item],
        open: &HashSet<String>,
        depth: usize,
        parent: Option<usize>,
        out: &mut Vec<Row>,
    ) {
        for i in items {
            let is_open = i.is_branch() && open.contains(&i.id);
            let at = out.len();
            out.push(Row {
                id: i.id.clone(),
                label: i.label.clone(),
                icon: i.icon.clone(),
                detail: i.detail.clone(),
                depth,
                branch: i.is_branch(),
                open: is_open,
                parent,
            });
            if is_open {
                walk(&i.children, open, depth + 1, Some(at), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(items, open, 0, None, &mut out);
    out
}

/// What a key means to a focused tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    /// A character typed, to find a label by.
    Char(char),
}

impl Key {
    /// The key a renderer names `key` (GPUI's names), unmodified.
    pub fn parse(key: &str, typed: Option<&str>) -> Option<Key> {
        Some(match key {
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "enter" => Key::Enter,
            _ => {
                let typed = typed.or(Some(key).filter(|k| k.chars().count() == 1))?;
                let mut chars = typed.chars();
                let c = chars.next()?;
                if chars.next().is_some() || c.is_control() {
                    return None;
                }
                Key::Char(c)
            }
        })
    }
}

/// What the guest hears of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Toggle { id: String, open: bool },
    Select { id: String },
    Open { id: String },
}

impl Effect {
    /// The handler prop it goes to, and what it carries.
    pub fn event(&self) -> (&'static str, Value) {
        match self {
            Effect::Toggle { id, open } => ("on_toggle", json!({ "id": id, "open": open })),
            Effect::Select { id } => ("on_select", json!({ "id": id })),
            Effect::Open { id } => ("on_open", json!({ "id": id })),
        }
    }
}

/// What a renderer keeps of a tree between frames.
#[derive(Debug, Default)]
pub struct TreeState {
    pub open: HashSet<String>,
    /// What the guest said last of each item being open: a change is followed,
    /// the same word again is not.
    told_open: HashMap<String, bool>,
    /// The row the keys act on, by id.
    pub cursor: Option<String>,
    told_selected: Option<Option<String>>,
    typed: String,
    typed_at: Option<Instant>,
    /// The items, and the rows they show, while neither changes.
    cache: Option<(Value, Rc<Vec<Item>>)>,
    rows: Option<Rc<Vec<Row>>>,
}

impl TreeState {
    /// Takes in what the guest says now: its items (parsed again only when
    /// they change), what is open and what is selected. What it said before
    /// and says again changes nothing here.
    pub fn reconcile(&mut self, items: &Value, selected: Option<&str>) -> Rc<Vec<Item>> {
        let parsed = match &self.cache {
            Some((v, parsed)) if v == items => parsed.clone(),
            _ => {
                let parsed = Rc::new(self::items(items));
                self.cache = Some((items.clone(), parsed.clone()));
                self.rows = None;
                parsed
            }
        };
        let mut said = HashMap::new();
        fn walk(items: &[Item], said: &mut HashMap<String, bool>) {
            for i in items {
                if let Some(o) = i.open {
                    said.insert(i.id.clone(), o);
                }
                walk(&i.children, said);
            }
        }
        walk(&parsed, &mut said);
        for (id, &o) in &said {
            if self.told_open.get(id) != Some(&o) {
                if o {
                    self.open.insert(id.clone());
                } else {
                    self.open.remove(id);
                }
                self.rows = None;
            }
        }
        self.told_open = said;
        let selected = selected.map(str::to_string);
        if self.told_selected.as_ref() != Some(&selected) {
            if selected.is_some() {
                self.cursor = selected.clone();
            }
            self.told_selected = Some(selected);
        }
        parsed
    }

    /// The rows shown now.
    pub fn rows(&mut self) -> Rc<Vec<Row>> {
        if let Some(rows) = &self.rows {
            return rows.clone();
        }
        let items = self
            .cache
            .as_ref()
            .map(|(_, i)| i.clone())
            .unwrap_or_default();
        let rows = Rc::new(flatten(&items, &self.open));
        self.rows = Some(rows.clone());
        rows
    }

    /// The row of the cursor, if it is shown.
    pub fn cursor_row(&mut self) -> Option<usize> {
        let id = self.cursor.clone()?;
        self.rows().iter().position(|r| r.id == id)
    }

    /// Opens or closes `id`.
    pub fn toggle(&mut self, id: &str) -> Effect {
        let open = !self.open.contains(id);
        if open {
            self.open.insert(id.to_string());
        } else {
            self.open.remove(id);
        }
        self.rows = None;
        Effect::Toggle {
            id: id.to_string(),
            open,
        }
    }

    /// Puts the cursor on row `i`.
    fn select(&mut self, i: usize) -> Vec<Effect> {
        let rows = self.rows();
        let Some(row) = rows.get(i) else {
            return Vec::new();
        };
        if self.cursor.as_deref() == Some(&row.id) {
            return Vec::new();
        }
        self.cursor = Some(row.id.clone());
        vec![Effect::Select { id: row.id.clone() }]
    }

    /// A click on row `i`: the cursor goes there, and a branch toggles. A
    /// second click on a leaf opens it.
    pub fn click(&mut self, i: usize, count: usize) -> Vec<Effect> {
        let rows = self.rows();
        let Some(row) = rows.get(i) else {
            return Vec::new();
        };
        let mut out = self.select(i);
        if row.branch {
            if count == 1 {
                out.push(self.toggle(&row.id));
            }
        } else if count >= 2 {
            out.push(Effect::Open { id: row.id.clone() });
        }
        out
    }

    /// What `key` does, with `page` rows to a page. `None` when it does
    /// nothing here and may go on to the guest.
    pub fn key(&mut self, key: Key, page: usize, now: Instant) -> Option<Vec<Effect>> {
        let rows = self.rows();
        if rows.is_empty() {
            return None;
        }
        let last = rows.len() - 1;
        let cur = self.cursor_row();
        let to = |n: isize| n.clamp(0, last as isize) as usize;
        let page = page.max(1) as isize;
        let out = match key {
            Key::Down => self.select(cur.map_or(0, |c| to(c as isize + 1))),
            Key::Up => self.select(cur.map_or(last, |c| to(c as isize - 1))),
            Key::Home => self.select(0),
            Key::End => self.select(last),
            Key::PageDown => self.select(cur.map_or(0, |c| to(c as isize + page))),
            Key::PageUp => self.select(cur.map_or(0, |c| to(c as isize - page))),
            Key::Right => {
                let c = cur?;
                let row = &rows[c];
                match (row.branch, row.open) {
                    (true, false) => vec![self.toggle(&row.id)],
                    (true, true) if rows.get(c + 1).is_some_and(|n| n.parent == Some(c)) => {
                        self.select(c + 1)
                    }
                    _ => Vec::new(),
                }
            }
            Key::Left => {
                let c = cur?;
                let row = &rows[c];
                if row.branch && row.open {
                    vec![self.toggle(&row.id)]
                } else if let Some(p) = row.parent {
                    self.select(p)
                } else {
                    Vec::new()
                }
            }
            Key::Enter => {
                let c = cur?;
                let row = &rows[c];
                if row.branch {
                    vec![self.toggle(&row.id)]
                } else {
                    vec![Effect::Open { id: row.id.clone() }]
                }
            }
            Key::Char(ch) => {
                let fresh = self
                    .typed_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= TYPE_AHEAD_RESET);
                if fresh {
                    self.typed.clear();
                }
                self.typed.extend(ch.to_lowercase());
                self.typed_at = Some(now);
                let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
                match type_ahead(&self.typed, &labels, cur) {
                    Some(i) => self.select(i),
                    None => Vec::new(),
                }
            }
        };
        Some(out)
    }
}

/// The row a search for `typed` lands on, from `current`: the next label
/// that starts with it. The same character again and again goes through the
/// labels starting with it, one by one (Fuchico's `type_ahead_target`).
pub fn type_ahead(typed: &str, labels: &[&str], current: Option<usize>) -> Option<usize> {
    let first = typed.chars().next()?;
    let len = typed.chars().count();
    let cycling = len > 1 && typed.chars().all(|c| c == first);
    let prefix = if cycling {
        first.to_string()
    } else {
        typed.to_string()
    };
    let cur = current.map_or(-1, |c| c as isize);
    let start = if cycling || len == 1 { cur + 1 } else { cur }.max(0) as usize;
    let n = labels.len();
    (0..n)
        .map(|step| (start + step) % n)
        .find(|&i| labels[i].to_lowercase().starts_with(&prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!([
            { "id": "a", "label": "Alpha", "children": [
                { "id": "a1", "label": "One" },
                { "id": "a2", "label": "Two", "branch": true },
            ]},
            { "id": "b", "label": "Beta" },
            { "id": "c", "label": "Bravo", "detail": "3" },
        ])
    }

    fn ids(s: &mut TreeState) -> Vec<String> {
        s.rows().iter().map(|r| r.id.clone()).collect()
    }

    #[test]
    fn items_are_checked_and_read() {
        assert!(is_items(&sample()));
        assert!(!is_items(&json!([{ "id": "a" }])));
        assert!(!is_items(
            &json!([{ "id": "a", "label": "A", "children": [1] }])
        ));
        assert!(!is_items(&json!({ "id": "a", "label": "A" })));
        let items = items(&sample());
        assert_eq!(items.len(), 3);
        assert!(items[0].is_branch() && items[0].children[1].is_branch());
        assert!(!items[1].is_branch());
        assert_eq!(items[2].detail.as_deref(), Some("3"));
    }

    #[test]
    fn deep_or_many_items_are_cut() {
        let mut v = json!({ "id": "x", "label": "x" });
        for _ in 0..MAX_DEPTH + 5 {
            v = json!({ "id": "x", "label": "x", "children": [v] });
        }
        assert!(!is_items(&json!([v.clone()])));
        let mut depth = 0;
        let mut it = &items(&json!([v]))[0];
        while let Some(c) = it.children.first() {
            it = c;
            depth += 1;
        }
        assert_eq!(depth, MAX_DEPTH);
        let many: Vec<_> = (0..MAX_ITEMS + 10)
            .map(|i| json!({ "id": i.to_string(), "label": "" }))
            .collect();
        assert_eq!(items(&Value::Array(many)).len(), MAX_ITEMS);
    }

    #[test]
    fn open_branches_show_their_children() {
        let mut s = TreeState::default();
        s.reconcile(&sample(), None);
        assert_eq!(ids(&mut s), ["a", "b", "c"]);
        assert_eq!(
            s.toggle("a"),
            Effect::Toggle {
                id: "a".into(),
                open: true
            }
        );
        assert_eq!(ids(&mut s), ["a", "a1", "a2", "b", "c"]);
        let rows = s.rows();
        assert_eq!((rows[1].depth, rows[1].parent), (1, Some(0)));
        assert!(rows[2].branch && !rows[2].open);
    }

    #[test]
    fn the_guests_word_is_followed_when_it_changes() {
        let mut v = sample();
        v[0]["open"] = json!(true);
        let mut s = TreeState::default();
        s.reconcile(&v, Some("b"));
        assert_eq!(ids(&mut s).len(), 5);
        assert_eq!(s.cursor.as_deref(), Some("b"));
        // The user closes it; the guest says the same as before: it stays closed.
        s.toggle("a");
        s.cursor = Some("c".into());
        s.reconcile(&v, Some("b"));
        assert_eq!(ids(&mut s).len(), 3);
        assert_eq!(s.cursor.as_deref(), Some("c"));
        // Now the guest says otherwise.
        v[0]["open"] = json!(false);
        s.reconcile(&v, Some("a"));
        v[0]["open"] = json!(true);
        s.reconcile(&v, Some("a"));
        assert_eq!(ids(&mut s).len(), 5);
        assert_eq!(s.cursor.as_deref(), Some("a"));
    }

    #[test]
    fn keys_move_open_and_close() {
        let now = Instant::now();
        let mut s = TreeState::default();
        s.reconcile(&sample(), None);
        let sel = |id: &str| vec![Effect::Select { id: id.into() }];
        assert_eq!(s.key(Key::Down, 10, now), Some(sel("a")));
        // Right opens, then goes in.
        assert_eq!(
            s.key(Key::Right, 10, now),
            Some(vec![Effect::Toggle {
                id: "a".into(),
                open: true
            }])
        );
        assert_eq!(s.key(Key::Right, 10, now), Some(sel("a1")));
        // Left on a leaf goes to the parent; on an open branch, closes it.
        assert_eq!(s.key(Key::Left, 10, now), Some(sel("a")));
        assert_eq!(
            s.key(Key::Left, 10, now),
            Some(vec![Effect::Toggle {
                id: "a".into(),
                open: false
            }])
        );
        assert_eq!(s.key(Key::End, 10, now), Some(sel("c")));
        assert_eq!(s.key(Key::Down, 10, now), Some(vec![]), "at the end");
        assert_eq!(
            s.key(Key::Enter, 10, now),
            Some(vec![Effect::Open { id: "c".into() }])
        );
        assert_eq!(s.key(Key::PageUp, 10, now), Some(sel("a")));
        // An open branch whose children have not come: right stays.
        s.toggle("a");
        s.cursor = Some("a2".into());
        assert_eq!(
            s.key(Key::Right, 10, now),
            Some(vec![Effect::Toggle {
                id: "a2".into(),
                open: true
            }])
        );
        assert_eq!(s.key(Key::Right, 10, now), Some(vec![]));
    }

    #[test]
    fn typing_finds_by_label() {
        let t = Instant::now();
        let mut s = TreeState::default();
        s.reconcile(&sample(), None);
        let at = |s: &mut TreeState| s.cursor.clone().unwrap();
        s.key(Key::Char('b'), 10, t);
        assert_eq!(at(&mut s), "b");
        s.key(Key::Char('b'), 10, t);
        assert_eq!(at(&mut s), "c", "the same letter goes on");
        s.key(Key::Char('b'), 10, t);
        assert_eq!(at(&mut s), "b", "and round");
        let later = t + TYPE_AHEAD_RESET;
        s.key(Key::Char('B'), 10, later);
        s.key(Key::Char('r'), 10, later);
        assert_eq!(at(&mut s), "c", "\"br\" is Bravo");
        assert_eq!(Key::parse("a", None), Some(Key::Char('a')));
        assert_eq!(Key::parse("space", Some(" ")), Some(Key::Char(' ')));
        assert_eq!(Key::parse("escape", None), None);
    }

    #[test]
    fn clicks_select_toggle_and_open() {
        let mut s = TreeState::default();
        s.reconcile(&sample(), None);
        assert_eq!(
            s.click(0, 1),
            vec![
                Effect::Select { id: "a".into() },
                Effect::Toggle {
                    id: "a".into(),
                    open: true
                }
            ]
        );
        assert_eq!(s.click(3, 1), vec![Effect::Select { id: "b".into() }]);
        assert_eq!(s.click(3, 2), vec![Effect::Open { id: "b".into() }]);
        assert_eq!(Effect::Open { id: "b".into() }.event().0, "on_open");
    }
}

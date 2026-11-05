//! The editing model of a one-line text field: text, caret, selection and
//! the range being composed, with what a key means to the field. Graphical
//! renderers draw it and feed it; it knows nothing about pixels, windows or
//! the clipboard, and nothing here reaches a guest except the committed text
//! (docs/adr/0025).
//!
//! Offsets are bytes into the text, always on a `char` boundary. Motion and
//! deletion go by grapheme, so `é` written as `e` + U+0301 and a flag are one
//! step. Platform text input speaks UTF-16; the `*_utf16` methods convert.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// Values told to a guest and not yet seen back, at most. A guest that never
/// echoes (no `on_change`, or one that ignores it) must not grow this forever.
const MAX_TOLD: usize = 64;

/// The dot a `secret` field draws per grapheme.
const MASK: char = '•';

/// Besides whitespace, what ends a word: Ctrl+Backspace in a path drops one
/// component.
const SEPARATORS: &str = "/.-_:";

/// Where a key moves the caret, or how far it deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
}

/// The text of a field and where the caret is in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextEdit {
    text: String,
    /// The fixed end of the selection; equal to `head` when there is none.
    anchor: usize,
    /// The caret: the end of the selection that moves.
    head: usize,
    /// What the input method is still composing. Not yet part of the value.
    marked: Option<Range<usize>>,
}

impl TextEdit {
    /// `text` with the caret at its end.
    pub fn new(text: &str) -> Self {
        let text = one_line(text).into_owned();
        let end = text.len();
        Self {
            text,
            anchor: end,
            head: end,
            marked: None,
        }
    }

    /// Everything on screen, including what is being composed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The field's value: the text without what is being composed. A dead
    /// key waiting for its letter is not something a guest should search for.
    pub fn committed(&self) -> String {
        match &self.marked {
            Some(m) => format!("{}{}", &self.text[..m.start], &self.text[m.end..]),
            None => self.text.clone(),
        }
    }

    pub fn caret(&self) -> usize {
        self.head
    }

    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Whether the caret is at the start of the selection.
    pub fn reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    // ------------------------------------------------------------ motion

    /// Moves the caret; `extend` keeps the anchor, selecting. A key that
    /// moves also ends a composition: the text stays, as typed.
    pub fn go(&mut self, motion: Motion, extend: bool) {
        self.marked = None;
        let selection = self.selection();
        let target = match motion {
            // A plain arrow collapses a selection to the side it points at.
            Motion::Left if !extend && !selection.is_empty() => selection.start,
            Motion::Right if !extend && !selection.is_empty() => selection.end,
            _ => self.target(motion),
        };
        self.place(target, extend);
    }

    /// Puts the caret at `at`, as a click does, on a grapheme boundary.
    pub fn place(&mut self, at: usize, extend: bool) {
        self.head = self.floor_grapheme(at);
        if !extend {
            self.anchor = self.head;
        }
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.head = self.text.len();
    }

    /// Selects what a double click at `at` means: the word, the run of spaces
    /// or the one separator there.
    /// What Copy and Cut may take: the selection, unless the field holds a
    /// secret, which never leaves for the clipboard.
    pub fn copyable(&self, secret: bool) -> Option<&str> {
        let text = self.selected_text();
        (!secret && !text.is_empty()).then_some(text)
    }

    pub fn select_word_at(&mut self, at: usize) {
        let g = self.graphemes();
        let at = at.min(self.text.len());
        // Past the last grapheme is the last grapheme.
        let Some(i) = g
            .iter()
            .rposition(|(start, _)| *start <= at && *start < self.text.len())
        else {
            return;
        };
        let kind = Kind::of(g[i].1);
        let same = |g: &(usize, &str)| Kind::of(g.1) == kind;
        let (first, last) = if kind == Kind::Separator {
            (i, i + 1)
        } else {
            (
                g[..i].iter().rposition(|g| !same(g)).map_or(0, |j| j + 1),
                g[i..]
                    .iter()
                    .position(|g| !same(g))
                    .map_or(g.len(), |j| i + j),
            )
        };
        let (start, end) = (g[first].0, g.get(last).map_or(self.text.len(), |g| g.0));
        self.anchor = start;
        self.head = end;
    }

    /// Where `motion` leads from the caret.
    fn target(&self, motion: Motion) -> usize {
        match motion {
            Motion::Home => 0,
            Motion::End => self.text.len(),
            Motion::Left => self.before(self.head),
            Motion::Right => self.after(self.head),
            Motion::WordLeft => self.word_before(self.head),
            Motion::WordRight => self.word_after(self.head),
        }
    }

    // ----------------------------------------------------------- editing

    /// Types `text` over what is being composed, or the selection.
    pub fn insert(&mut self, text: &str) {
        let range = self.marked.take().unwrap_or_else(|| self.selection());
        self.splice(range, text);
    }

    /// Deletes the selection, or from the caret to where `motion` leads.
    pub fn delete(&mut self, motion: Motion) {
        self.marked = None;
        let selection = self.selection();
        let range = if !selection.is_empty() {
            selection
        } else {
            let target = self.target(motion);
            self.head.min(target)..self.head.max(target)
        };
        self.splice(range, "");
    }

    /// The composition is done: its text stays, as typed.
    pub fn unmark(&mut self) {
        self.marked = None;
    }

    /// Takes a value set from outside. The caret keeps its distance from the
    /// end: at the end it stays there, and a guest that normalizes the text
    /// while the user types in the middle does not throw the caret away.
    pub fn set_text(&mut self, text: &str) {
        let from_end = self.text.len() - self.head;
        self.text = one_line(text).into_owned();
        self.marked = None;
        self.head = self.floor_grapheme(self.text.len().saturating_sub(from_end));
        self.anchor = self.head;
    }

    fn splice(&mut self, range: Range<usize>, with: &str) {
        let with = one_line(with);
        self.text.replace_range(range.clone(), &with);
        self.head = range.start + with.len();
        self.anchor = self.head;
    }

    // ------------------------------------------- platform text input (UTF-16)

    /// Replaces `range` (by default what is being composed, or the selection)
    /// and ends any composition.
    pub fn replace_utf16(&mut self, range: Option<Range<usize>>, text: &str) {
        let range = self.range_from_utf16(range);
        self.marked = None;
        self.splice(range, text);
    }

    /// Replaces `range` the same way, marking the new text as being composed.
    /// `selected` is relative to it; by default the caret goes to its end.
    pub fn mark_utf16(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = self.range_from_utf16(range);
        let start = range.start;
        self.marked = None;
        self.splice(range, text);
        let end = self.head;
        if end > start {
            self.marked = Some(start..end);
        }
        if let Some(s) = selected {
            let inside = |u: usize| start + utf16_to_byte(&self.text[start..end], u);
            self.anchor = inside(s.start);
            self.head = inside(s.end);
        }
    }

    pub fn select_utf16(&mut self, range: Range<usize>) {
        self.anchor = self.byte_of_utf16(range.start);
        self.head = self.byte_of_utf16(range.end);
    }

    /// The text in `range`, with the range it really covers.
    pub fn text_utf16(&self, range: Range<usize>) -> (String, Range<usize>) {
        let bytes = self.byte_of_utf16(range.start)..self.byte_of_utf16(range.end);
        let actual = self.utf16_of_byte(bytes.start)..self.utf16_of_byte(bytes.end);
        (self.text[bytes].to_string(), actual)
    }

    pub fn byte_of_utf16(&self, offset: usize) -> usize {
        utf16_to_byte(&self.text, offset)
    }

    pub fn utf16_of_byte(&self, byte: usize) -> usize {
        self.text[..byte.min(self.text.len())]
            .encode_utf16()
            .count()
    }

    pub fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    fn range_from_utf16(&self, range: Option<Range<usize>>) -> Range<usize> {
        match range {
            Some(r) => {
                let start = self.byte_of_utf16(r.start);
                start..self.byte_of_utf16(r.end).max(start)
            }
            None => self.marked.clone().unwrap_or_else(|| self.selection()),
        }
    }

    // ------------------------------------------------------------ secret

    /// What a `secret` field draws: one dot per grapheme.
    pub fn masked(&self) -> String {
        MASK.to_string().repeat(self.text.graphemes(true).count())
    }

    /// Where the byte offset `at` of the text falls in [`Self::masked`].
    pub fn to_masked(&self, at: usize) -> usize {
        self.graphemes().iter().take_while(|(i, _)| *i < at).count() * MASK.len_utf8()
    }

    /// The offset in the text of the byte offset `at` of [`Self::masked`].
    pub fn from_masked(&self, at: usize) -> usize {
        self.graphemes()
            .get(at / MASK.len_utf8())
            .map_or(self.text.len(), |(i, _)| *i)
    }

    // -------------------------------------------------------- boundaries

    fn graphemes(&self) -> Vec<(usize, &str)> {
        self.text.grapheme_indices(true).collect()
    }

    /// The grapheme boundary at or before `at`.
    fn floor_grapheme(&self, at: usize) -> usize {
        if at >= self.text.len() {
            return self.text.len();
        }
        self.graphemes()
            .iter()
            .map(|(i, _)| *i)
            .take_while(|i| *i <= at)
            .last()
            .unwrap_or(0)
    }

    fn before(&self, at: usize) -> usize {
        self.graphemes()
            .iter()
            .map(|(i, _)| *i)
            .take_while(|i| *i < at)
            .last()
            .unwrap_or(0)
    }

    fn after(&self, at: usize) -> usize {
        self.graphemes()
            .iter()
            .map(|(i, _)| *i)
            .find(|i| *i > at)
            .unwrap_or(self.text.len())
    }

    /// Spaces, then a separator alone or the word before it.
    fn word_before(&self, at: usize) -> usize {
        let g = self.graphemes();
        let mut i = g.iter().take_while(|(start, _)| *start < at).count();
        while i > 0 && Kind::of(g[i - 1].1) == Kind::Space {
            i -= 1;
        }
        if i > 0 && Kind::of(g[i - 1].1) == Kind::Separator {
            return g[i - 1].0;
        }
        while i > 0 && Kind::of(g[i - 1].1) == Kind::Word {
            i -= 1;
        }
        g.get(i).map_or(self.text.len(), |g| g.0)
    }

    /// Spaces, then a separator alone or the word after it.
    fn word_after(&self, at: usize) -> usize {
        let g = self.graphemes();
        let mut i = g.iter().take_while(|(start, _)| *start < at).count();
        while i < g.len() && Kind::of(g[i].1) == Kind::Space {
            i += 1;
        }
        if i < g.len() && Kind::of(g[i].1) == Kind::Separator {
            i += 1;
        } else {
            while i < g.len() && Kind::of(g[i].1) == Kind::Word {
                i += 1;
            }
        }
        g.get(i).map_or(self.text.len(), |g| g.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    Space,
    Separator,
}

impl Kind {
    fn of(grapheme: &str) -> Kind {
        match grapheme.chars().next() {
            Some(c) if c.is_whitespace() => Kind::Space,
            Some(c) if SEPARATORS.contains(c) => Kind::Separator,
            _ => Kind::Word,
        }
    }
}

/// The byte offset of a UTF-16 offset; inside a surrogate pair, its start.
fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > offset {
            return i;
        }
    }
    text.len()
}

/// A field is one line: breaks and tabs become spaces, other control
/// characters go. Text shapers refuse newlines, and a guest may set anything.
pub fn one_line(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) && !text.contains(['\u{2028}', '\u{2029}']) {
        return Cow::Borrowed(text);
    }
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// What a paste brings into a one-line field: the first line of the clipboard.
pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

// ---------------------------------------------------------------- the guest

/// A field and the guest that owns its value. While focused the renderer owns
/// the text, because the guest is always behind: its frames answer keys typed
/// a moment ago. So a `value` that is merely old must not undo what was typed
/// since, while one the guest set on its own (cleared after submit, say) wins.
///
/// Only what the guest was told can be its echo. A guest that refuses a key by
/// leaving its `value` alone looks like one that is late, so it is heard when
/// the focus leaves.
#[derive(Debug, Clone, Default)]
pub struct Field {
    pub edit: TextEdit,
    /// The guest's last answer, then what it has been told since. Never empty;
    /// the last is the committed text as the guest will know it.
    told: VecDeque<String>,
}

impl Field {
    pub fn new(value: &str) -> Self {
        let edit = TextEdit::new(value);
        let told = VecDeque::from([edit.committed()]);
        Self { edit, told }
    }

    /// After an edit: the value to send to the guest, if it changed.
    pub fn take_change(&mut self) -> Option<String> {
        let now = self.edit.committed();
        if self.told.back() == Some(&now) {
            return None;
        }
        // What the guest last said stays, or a guest that never answers would
        // have its old value taken for one it just set.
        if self.told.len() == MAX_TOLD {
            self.told.remove(1);
        }
        self.told.push_back(now.clone());
        Some(now)
    }

    /// The guest was sent a key, and may answer with a text of its own, even
    /// one it had before: an Enter that clears what was just typed can leave
    /// its `value` where it was. Whatever it says next is not an echo.
    pub fn asked(&mut self) {
        self.told = VecDeque::from([self.edit.committed()]);
    }

    /// Takes the guest's `value` prop, as rendered now. Returns whether it
    /// replaced the text.
    pub fn reconcile(&mut self, value: &str, focused: bool) -> bool {
        let value = one_line(value);
        let value = value.as_ref();
        // An echo can only be heard over the text while focused: without focus,
        // nothing more is coming and the guest has the last word. The first
        // match, because a text can come round again.
        let echo = if focused {
            self.told.iter().position(|t| t == value)
        } else {
            (value == self.edit.committed()).then(|| self.told.len() - 1)
        };
        if let Some(n) = echo {
            self.told.drain(..n);
            return false;
        }
        self.edit.set_text(value);
        self.told = VecDeque::from([self.edit.committed()]);
        true
    }
}

// --------------------------------------------------------------------- keys

/// Modifiers of a key, as renderers report them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Super, Command on macOS.
    pub platform: bool,
}

/// What a key means to a focused field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Move {
        motion: Motion,
        extend: bool,
    },
    Delete(Motion),
    SelectAll,
    /// The host's clipboard, never the guest's: the renderer does these. If
    /// there is nothing to copy or paste the key goes to the guest instead.
    Copy,
    Cut,
    Paste,
    Submit,
    /// Not the field's: `on_key`.
    Guest,
    /// Text, if it produces any. It takes the platform's path to the field,
    /// where dead keys and input methods also arrive.
    Type,
}

/// What `key` (lower case, `"left"`, `"a"`) does in a field.
pub fn command(key: &str, m: Mods) -> Command {
    // Ctrl on Linux, Command on macOS.
    let primary = (m.ctrl || m.platform) && !m.alt;
    let chord = m.ctrl || m.alt || m.platform;
    let extend = m.shift;
    let horizontal = |left: Motion, word_left: Motion, far: Motion| {
        let motion = if m.platform {
            far
        } else if m.ctrl || m.alt {
            word_left
        } else {
            left
        };
        Command::Move { motion, extend }
    };
    match key {
        "left" => horizontal(Motion::Left, Motion::WordLeft, Motion::Home),
        "right" => horizontal(Motion::Right, Motion::WordRight, Motion::End),
        "home" => Command::Move {
            motion: Motion::Home,
            extend,
        },
        "end" => Command::Move {
            motion: Motion::End,
            extend,
        },
        "backspace" if m.platform => Command::Delete(Motion::Home),
        "backspace" if chord => Command::Delete(Motion::WordLeft),
        "backspace" => Command::Delete(Motion::Left),
        "delete" if m.platform => Command::Delete(Motion::End),
        "delete" if chord => Command::Delete(Motion::WordRight),
        "delete" => Command::Delete(Motion::Right),
        "w" if m.ctrl && !m.alt && !m.shift => Command::Delete(Motion::WordLeft),
        "a" if primary && !m.shift => Command::SelectAll,
        "c" if primary && !m.shift => Command::Copy,
        "x" if primary && !m.shift => Command::Cut,
        "v" if primary => Command::Paste,
        "enter" if !chord && !m.shift => Command::Submit,
        "enter" | "escape" | "up" | "down" | "tab" | "pageup" | "pagedown" => Command::Guest,
        _ if chord => Command::Guest,
        _ => Command::Type,
    }
}

// ------------------------------------------------------------------ drawing

/// The horizontal scroll that shows a caret at `caret`, of a line `content`
/// wide in a field `view` wide, moving as little as possible from `scroll`.
pub fn scroll_to_show(caret: f32, scroll: f32, view: f32, content: f32) -> f32 {
    let scroll = scroll.min((content - view).max(0.0));
    if caret < scroll {
        caret
    } else if caret > scroll + view {
        caret - view
    } else {
        scroll
    }
    .max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_reaches_the_clipboard() {
        let mut e = TextEdit::new("hunter2");
        e.select_all();
        assert_eq!(e.copyable(false), Some("hunter2"));
        assert_eq!(e.copyable(true), None);
        e.go(Motion::End, false);
        assert_eq!(e.copyable(false), None, "nothing selected, nothing copied");
    }

    #[test]
    fn a_guest_cannot_swap_the_text_under_a_selection() {
        let mut f = Field::new("public");
        f.edit.select_all();
        f.reconcile("private", true);
        assert_eq!(f.edit.copyable(false), None);
    }

    // A flag, a family and a decomposed é: one grapheme each, many code points.
    const FLAG: &str = "🇧🇷";
    const FAMILY: &str = "👨‍👩‍👧";
    const E_ACUTE: &str = "e\u{301}";

    fn edit(text: &str, caret: usize) -> TextEdit {
        let mut e = TextEdit::new(text);
        e.place(caret, false);
        e
    }

    #[test]
    fn a_new_field_has_its_caret_at_the_end() {
        let e = TextEdit::new("abc");
        assert_eq!(e.caret(), 3);
        assert!(e.selection().is_empty());
    }

    #[test]
    fn types_and_deletes_at_the_caret() {
        let mut e = edit("ac", 1);
        e.insert("b");
        assert_eq!((e.text(), e.caret()), ("abc", 2));
        e.delete(Motion::Left);
        assert_eq!((e.text(), e.caret()), ("ac", 1));
        e.delete(Motion::Right);
        assert_eq!((e.text(), e.caret()), ("a", 1));
        e.delete(Motion::Right);
        assert_eq!((e.text(), e.caret()), ("a", 1));
    }

    #[test]
    fn arrows_stop_at_the_ends() {
        let mut e = edit("ab", 0);
        e.go(Motion::Left, false);
        assert_eq!(e.caret(), 0);
        e.go(Motion::Right, false);
        e.go(Motion::Right, false);
        e.go(Motion::Right, false);
        assert_eq!(e.caret(), 2);
        e.delete(Motion::Right);
        assert_eq!(e.text(), "ab");
        e.go(Motion::Home, false);
        assert_eq!(e.caret(), 0);
        e.delete(Motion::Left);
        assert_eq!(e.text(), "ab");
        e.go(Motion::End, false);
        assert_eq!(e.caret(), 2);
    }

    #[test]
    fn motion_never_splits_a_grapheme() {
        for g in [FLAG, FAMILY, E_ACUTE, "ã", "語"] {
            let text = format!("a{g}b");
            let mut e = TextEdit::new(&text);
            e.go(Motion::Left, false);
            assert_eq!(e.caret(), 1 + g.len(), "{g}");
            e.go(Motion::Left, false);
            assert_eq!(e.caret(), 1, "{g}");
            e.go(Motion::Right, false);
            assert_eq!(e.caret(), 1 + g.len(), "{g}");
        }
    }

    #[test]
    fn deletion_takes_a_whole_grapheme() {
        for g in [FLAG, FAMILY, E_ACUTE, "ã", "語"] {
            let mut e = TextEdit::new(&format!("a{g}b"));
            e.go(Motion::Left, false);
            e.delete(Motion::Left);
            assert_eq!((e.text(), e.caret()), ("ab", 1), "backspace {g}");

            let mut e = edit(&format!("a{g}b"), 1);
            e.delete(Motion::Right);
            assert_eq!((e.text(), e.caret()), ("ab", 1), "delete {g}");
        }
    }

    #[test]
    fn a_click_inside_a_grapheme_lands_on_its_start() {
        let mut e = TextEdit::new(FLAG);
        e.place(4, false);
        assert_eq!(e.caret(), 0);
        let mut e = TextEdit::new("ã");
        e.place(99, false);
        assert_eq!(e.caret(), 2);
    }

    #[test]
    fn shift_extends_and_a_plain_arrow_collapses() {
        let mut e = edit("abcd", 2);
        e.go(Motion::Left, true);
        assert_eq!((e.selection(), e.reversed()), (1..2, true));
        assert_eq!(e.selected_text(), "b");
        e.go(Motion::Right, true);
        e.go(Motion::Right, true);
        assert_eq!((e.selection(), e.reversed()), (2..3, false));

        let mut e = edit("abcd", 1);
        e.go(Motion::End, true);
        e.go(Motion::Left, false);
        assert_eq!((e.caret(), e.selection()), (1, 1..1));

        let mut e = edit("abcd", 1);
        e.go(Motion::End, true);
        e.go(Motion::Right, false);
        assert_eq!((e.caret(), e.selection()), (4, 4..4));

        let mut e = edit("abcd", 1);
        e.go(Motion::End, true);
        e.go(Motion::Home, false);
        assert_eq!(e.selection(), 0..0);
    }

    #[test]
    fn typing_and_deleting_replace_the_selection() {
        let mut e = TextEdit::new("hello");
        e.select_all();
        assert_eq!(e.selected_text(), "hello");
        e.insert("é");
        assert_eq!((e.text(), e.caret()), ("é", 2));

        let mut e = edit("abcd", 1);
        e.go(Motion::Right, true);
        e.go(Motion::Right, true);
        e.delete(Motion::Left);
        assert_eq!((e.text(), e.caret()), ("ad", 1));

        let mut e = edit("abcd", 1);
        e.go(Motion::Right, true);
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "acd", "a word deletion takes only the selection");
    }

    #[test]
    fn a_word_is_a_path_component() {
        // As Ctrl+Backspace always did: a word, then each separator alone.
        let mut e = TextEdit::new("foo bar/baz  ");
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "foo bar/");
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "foo bar");
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "foo ");
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "");
        e.delete(Motion::WordLeft);
        assert_eq!(e.text(), "");

        let mut e = edit("foo bar/baz", 0);
        e.go(Motion::WordRight, false);
        assert_eq!(e.caret(), 3);
        e.go(Motion::WordRight, false);
        assert_eq!(e.caret(), 7);
        e.go(Motion::WordRight, false);
        assert_eq!(e.caret(), 8);
        e.go(Motion::WordRight, false);
        assert_eq!(e.caret(), 11);
        e.go(Motion::WordLeft, true);
        assert_eq!(e.selected_text(), "baz");

        let mut e = edit("ação rápida", 0);
        e.delete(Motion::WordRight);
        assert_eq!(e.text(), " rápida");
    }

    #[test]
    fn a_double_click_selects_a_word_a_space_or_a_separator() {
        let text = "ação  rá/pida";
        let mut e = TextEdit::new(text);
        e.select_word_at(2);
        assert_eq!(e.selected_text(), "ação");
        e.select_word_at("ação".len());
        assert_eq!(e.selected_text(), "  ");
        e.select_word_at(text.find('/').unwrap());
        assert_eq!(e.selected_text(), "/");
        e.select_word_at(text.len());
        assert_eq!(e.selected_text(), "pida");

        let mut empty = TextEdit::new("");
        empty.select_word_at(0);
        assert_eq!(empty.selection(), 0..0);
    }

    #[test]
    fn utf16_offsets_convert_around_astral_characters() {
        let e = TextEdit::new("a😀é");
        assert_eq!(e.len_utf16(), 4);
        for (units, byte) in [(0, 0), (1, 1), (2, 1), (3, 5), (4, 7), (9, 7)] {
            assert_eq!(e.byte_of_utf16(units), byte, "{units} units");
        }
        for (byte, units) in [(0, 0), (1, 1), (5, 3), (7, 4), (99, 4)] {
            assert_eq!(e.utf16_of_byte(byte), units, "byte {byte}");
        }
        let (text, actual) = e.text_utf16(1..3);
        assert_eq!((text.as_str(), actual), ("😀", 1..3));
        // A range that splits the pair comes back whole on the side it can.
        let (text, actual) = e.text_utf16(2..4);
        assert_eq!((text.as_str(), actual), ("😀é", 1..4));
    }

    #[test]
    fn composition_is_shown_but_is_not_the_value() {
        let mut e = TextEdit::new("ab");
        e.mark_utf16(None, "´", None);
        assert_eq!(e.text(), "ab´");
        assert_eq!(e.committed(), "ab");
        assert_eq!(e.marked(), Some(2..4));
        assert_eq!(e.caret(), 4);
    }

    // What the platform does, in order, for dead acute + a under xkb compose
    // on Wayland: SetMarkedText on the dead key, then the composed character
    // arrives as the text of the second key.
    #[test]
    fn a_dead_key_becomes_its_letter() {
        let mut e = edit("xy", 1);
        e.mark_utf16(None, "´", None);
        assert_eq!((e.text(), e.committed().as_str()), ("x´y", "xy"));
        e.replace_utf16(None, "á");
        assert_eq!((e.text(), e.committed().as_str()), ("xáy", "xáy"));
        assert_eq!((e.caret(), e.marked()), (3, None));
    }

    // Dead acute + x: xkb cancels. The dead character is typed as itself, then
    // the key goes on.
    #[test]
    fn a_dead_key_that_goes_nowhere_is_typed_as_itself() {
        let mut e = TextEdit::new("");
        e.mark_utf16(None, "´", None);
        e.replace_utf16(None, "´");
        e.replace_utf16(None, "x");
        assert_eq!((e.text(), e.marked()), ("´x", None));
    }

    // Two dead keys in a row, the second composing on its own.
    #[test]
    fn a_second_dead_key_replaces_the_mark_after_committing_the_first() {
        let mut e = TextEdit::new("");
        e.mark_utf16(None, "´", None);
        e.replace_utf16(None, "´");
        e.mark_utf16(None, "~", None);
        assert_eq!((e.text(), e.committed().as_str()), ("´~", "´"));
        e.replace_utf16(None, "ã");
        assert_eq!((e.text(), e.marked()), ("´ã", None));
    }

    // What an input method does: pre-edit growing with a caret inside it, then
    // a commit that replaces it. Replaces a selection on the way in.
    #[test]
    fn an_input_method_composes_over_the_selection() {
        let mut e = TextEdit::new("abc");
        e.place(1, false);
        e.go(Motion::Right, true);
        e.mark_utf16(None, "k", None);
        assert_eq!((e.text(), e.marked()), ("akc", Some(1..2)));
        e.mark_utf16(None, "か", Some(0..0));
        assert_eq!((e.text(), e.marked()), ("aかc", Some(1..4)));
        assert_eq!(e.caret(), 1);
        e.mark_utf16(None, "かん", Some(2..2));
        assert_eq!((e.text(), e.marked()), ("aかんc", Some(1..7)));
        assert_eq!(e.caret(), 7);
        e.replace_utf16(None, "漢");
        assert_eq!((e.text(), e.marked()), ("a漢c", None));
        assert_eq!(e.caret(), 4);
    }

    #[test]
    fn an_empty_preedit_cancels_the_composition() {
        let mut e = TextEdit::new("ab");
        e.mark_utf16(None, "´", None);
        e.mark_utf16(None, "", None);
        assert_eq!((e.text(), e.marked(), e.caret()), ("ab", None, 2));

        // And so does the platform deleting the marked range.
        e.mark_utf16(None, "´", None);
        let marked = e.marked().unwrap();
        let units = e.utf16_of_byte(marked.start)..e.utf16_of_byte(marked.end);
        e.replace_utf16(Some(units), "");
        assert_eq!((e.text(), e.marked(), e.caret()), ("ab", None, 2));
    }

    #[test]
    fn moving_or_deleting_ends_a_composition_keeping_its_text() {
        let mut e = TextEdit::new("ab");
        e.mark_utf16(None, "´", None);
        e.go(Motion::Left, false);
        assert_eq!((e.committed().as_str(), e.marked()), ("ab´", None));

        let mut e = TextEdit::new("ab");
        e.mark_utf16(None, "´", None);
        e.delete(Motion::Left);
        assert_eq!((e.text(), e.marked()), ("ab", None));

        let mut e = TextEdit::new("ab");
        e.mark_utf16(None, "´", None);
        e.unmark();
        assert_eq!((e.committed().as_str(), e.marked()), ("ab´", None));
    }

    #[test]
    fn the_platform_can_replace_any_range() {
        let mut e = TextEdit::new("a😀b");
        e.replace_utf16(Some(1..3), "é");
        assert_eq!((e.text(), e.caret()), ("aéb", 3));
        e.select_utf16(0..2);
        assert_eq!(e.selected_text(), "aé");
        // A reversed range must not panic.
        e.replace_utf16(Some(2..1), "x");
        assert_eq!(e.text(), "aéxb");
    }

    #[test]
    fn a_field_stays_on_one_line() {
        let mut e = TextEdit::new("a\nb\tc\u{1b}d\u{7f}");
        assert_eq!(e.text(), "a b cd");
        e.insert("\r\n\u{2028}\u{8}");
        assert_eq!(e.text(), "a b cd   ");
        assert_eq!(first_line("one\ntwo\n"), "one");
        assert_eq!(first_line(""), "");
        assert!(matches!(one_line("clean é"), Cow::Borrowed(_)));
    }

    #[test]
    fn a_secret_has_one_dot_per_grapheme_and_offsets_map_both_ways() {
        let text = format!("a{FLAG}{E_ACUTE}");
        let e = TextEdit::new(&text);
        assert_eq!(e.masked(), "•••");
        for (byte, masked) in [(0, 0), (1, 3), (1 + FLAG.len(), 6), (text.len(), 9)] {
            assert_eq!(e.to_masked(byte), masked, "byte {byte}");
            assert_eq!(e.from_masked(masked), byte, "masked {masked}");
        }
        assert_eq!(e.from_masked(99), text.len());
    }

    #[test]
    fn set_text_keeps_the_distance_from_the_end() {
        let mut e = edit("abcd", 4);
        e.set_text("abcdef");
        assert_eq!(e.caret(), 6, "at the end it stays at the end");

        let mut e = edit("abcd", 2);
        e.set_text("ABCD");
        assert_eq!(e.caret(), 2, "normalizing keeps the caret");

        let mut e = edit("abcd", 2);
        e.set_text("");
        assert_eq!(e.caret(), 0, "cleared");

        let mut e = edit("abcd", 2);
        e.go(Motion::End, true);
        e.mark_utf16(None, "x", None);
        e.set_text("q");
        assert_eq!((e.selection(), e.marked()), (1..1, None), "or set anew");

        let mut e = TextEdit::new(&format!("{FLAG}a"));
        e.place(8, false);
        e.set_text(&format!("x{FLAG}"));
        assert_eq!(e.caret(), 1, "on a grapheme boundary");
    }

    fn typed(f: &mut Field, text: &str) -> Option<String> {
        f.edit.insert(text);
        f.take_change()
    }

    #[test]
    fn only_committed_changes_go_to_the_guest() {
        let mut f = Field::new("ab");
        assert_eq!(f.take_change(), None);
        f.edit.mark_utf16(None, "´", None);
        assert_eq!(f.take_change(), None, "composing");
        f.edit.replace_utf16(None, "á");
        assert_eq!(f.take_change().as_deref(), Some("abá"));
        assert_eq!(f.take_change(), None);
        f.edit.go(Motion::Left, false);
        assert_eq!(f.take_change(), None, "moving is the field's business");
        f.edit.select_all();
        assert_eq!(f.take_change(), None);
    }

    #[test]
    fn an_old_value_on_its_way_back_does_not_undo_typing() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        typed(&mut f, "b");
        typed(&mut f, "c");
        // An unrelated frame, before the guest saw any key.
        assert!(!f.reconcile("", true));
        // Answers to "a" and "ab" arrive after "abc" was typed.
        assert!(!f.reconcile("a", true));
        assert!(!f.reconcile("ab", true));
        assert_eq!(f.edit.text(), "abc");
        assert!(!f.reconcile("abc", true));
        assert_eq!(f.edit.text(), "abc");
    }

    #[test]
    fn an_answer_leaves_the_caret_where_the_user_put_it() {
        let mut f = Field::new("");
        typed(&mut f, "abc");
        f.edit.go(Motion::Home, false);
        typed(&mut f, "x");
        assert!(!f.reconcile("abc", true));
        assert_eq!(f.edit.caret(), 1);
        assert!(!f.reconcile("xabc", true));
        assert_eq!(f.edit.caret(), 1);
    }

    #[test]
    fn a_value_the_guest_set_itself_wins() {
        let mut f = Field::new("");
        typed(&mut f, "abc");
        assert!(!f.reconcile("abc", true));
        // Cleared after submit.
        assert!(f.reconcile("", true));
        assert_eq!((f.edit.text(), f.edit.caret()), ("", 0));
        // Set while keys are in flight: completion, or Escape clearing.
        typed(&mut f, "x");
        assert!(f.reconcile("/home/", true));
        assert_eq!((f.edit.text(), f.edit.caret()), ("/home/", 6));
        assert_eq!(f.take_change(), None, "and is not echoed back to it");
        // A normalized value is the guest setting it too.
        typed(&mut f, "x");
        assert!(f.reconcile("/HOME/X", true));
        assert_eq!(f.edit.text(), "/HOME/X");
    }

    #[test]
    fn typing_after_the_guest_set_a_value_still_reports() {
        let mut f = Field::new("");
        assert!(f.reconcile("abc", true));
        assert_eq!(typed(&mut f, "d").as_deref(), Some("abcd"));
    }

    #[test]
    fn deleting_back_to_an_old_value_is_not_mistaken_for_it() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        typed(&mut f, "b");
        f.edit.delete(Motion::Left);
        assert_eq!(f.take_change().as_deref(), Some("a"));
        typed(&mut f, "c");
        for answer in ["a", "ab", "a", "ac"] {
            assert!(!f.reconcile(answer, true), "{answer}");
            assert_eq!(f.edit.text(), "ac");
        }
    }

    #[test]
    fn composing_survives_the_guests_answers() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        f.edit.mark_utf16(None, "´", None);
        assert!(!f.reconcile("a", true));
        assert_eq!(f.edit.text(), "a´");
        // The guest setting a value does end it.
        assert!(f.reconcile("z", true));
        assert_eq!((f.edit.text(), f.edit.marked()), ("z", None));
    }

    #[test]
    fn unfocused_the_guests_value_is_the_truth() {
        let mut f = Field::new("");
        typed(&mut f, "abc");
        assert!(f.reconcile("", false));
        assert_eq!(f.edit.text(), "");
    }

    #[test]
    fn after_submit_any_answer_counts_even_an_unchanged_one() {
        // `on_submit` alone: the guest never moved from "".
        let mut f = Field::new("");
        typed(&mut f, "abc");
        assert!(!f.reconcile("", true), "still answering keys");
        f.asked();
        assert!(f.reconcile("", true));
        assert_eq!(f.edit.text(), "");
    }

    #[test]
    fn a_guest_that_skips_answers_is_not_lost() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        typed(&mut f, "b");
        typed(&mut f, "c");
        assert!(!f.reconcile("ab", true));
        assert_eq!(f.edit.text(), "abc");
        // What it skipped is behind it, and is its own if it ever comes back.
        assert!(f.reconcile("a", true));
        assert_eq!(f.edit.text(), "a");
    }

    #[test]
    fn a_text_that_comes_round_again_is_still_an_echo() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        typed(&mut f, "b");
        f.edit.delete(Motion::Left);
        assert_eq!(f.take_change().as_deref(), Some("a"));
        // The first "a" must not end the wait: "ab" is still on its way.
        for late in ["a", "ab", "a"] {
            assert!(!f.reconcile(late, true), "{late}");
            assert_eq!(f.edit.text(), "a", "after {late:?}");
        }
    }

    #[test]
    fn typing_back_to_where_the_guest_is_is_still_waiting_for_it() {
        let mut f = Field::new("");
        typed(&mut f, "a");
        f.edit.delete(Motion::Left);
        assert_eq!(f.take_change().as_deref(), Some(""));
        for late in ["", "a", ""] {
            assert!(!f.reconcile(late, true), "{late:?}");
            assert_eq!(f.edit.text(), "", "after {late:?}");
        }
    }

    #[test]
    fn what_was_told_before_the_guest_spoke_is_not_an_echo_any_more() {
        let mut f = Field::new("");
        typed(&mut f, "ABC");
        assert!(f.reconcile("abc", true));
        assert_eq!(f.edit.text(), "abc");
        assert!(f.reconcile("ABC", true));
        assert_eq!(f.edit.text(), "ABC");
    }

    #[test]
    fn without_focus_the_guest_has_the_last_word() {
        let mut f = Field::new("");
        typed(&mut f, "1");
        typed(&mut f, "x");
        // A guest that took digits only never moved past "1".
        assert!(!f.reconcile("1", true));
        assert_eq!(f.edit.text(), "1x");
        assert!(f.reconcile("1", false));
        assert_eq!(f.edit.text(), "1");
    }

    #[test]
    fn what_the_guest_was_told_stays_small() {
        let mut f = Field::new("");
        for (key, answer) in [("a", "a"), ("b", "ab"), ("c", "abc")] {
            typed(&mut f, key);
            f.reconcile(answer, true);
        }
        assert_eq!(f.told.len(), 1);
    }

    #[test]
    fn a_guest_value_with_a_line_break_settles() {
        let mut f = Field::new("a\nb");
        assert_eq!(f.edit.text(), "a b");
        f.edit.select_all();
        assert!(!f.reconcile("a\nb", true), "same line, same value");
        assert_eq!(f.edit.selected_text(), "a b");
    }

    #[test]
    fn a_guest_that_never_answers_holds_a_bounded_queue() {
        let mut f = Field::new("");
        for _ in 0..1000 {
            typed(&mut f, "a");
        }
        assert_eq!(f.told.len(), MAX_TOLD);
        assert!(!f.reconcile("", true));
        assert_eq!(f.edit.text().len(), 1000);
    }

    fn mods(spec: &str) -> Mods {
        Mods {
            ctrl: spec.contains('c'),
            alt: spec.contains('a'),
            shift: spec.contains('s'),
            platform: spec.contains('p'),
        }
    }

    #[test]
    fn keys_the_field_keeps() {
        use Motion::*;
        let moved = |motion, extend| Command::Move { motion, extend };
        for (key, m, want) in [
            ("left", "", moved(Left, false)),
            ("right", "s", moved(Right, true)),
            ("left", "c", moved(WordLeft, false)),
            ("right", "cs", moved(WordRight, true)),
            ("left", "a", moved(WordLeft, false)),
            ("left", "p", moved(Home, false)),
            ("right", "ps", moved(End, true)),
            ("home", "", moved(Home, false)),
            ("end", "s", moved(End, true)),
            ("backspace", "", Command::Delete(Left)),
            ("backspace", "s", Command::Delete(Left)),
            ("backspace", "c", Command::Delete(WordLeft)),
            ("backspace", "a", Command::Delete(WordLeft)),
            ("backspace", "p", Command::Delete(Home)),
            ("delete", "", Command::Delete(Right)),
            ("delete", "c", Command::Delete(WordRight)),
            ("delete", "p", Command::Delete(End)),
            ("w", "c", Command::Delete(WordLeft)),
            ("a", "c", Command::SelectAll),
            ("a", "p", Command::SelectAll),
            ("c", "c", Command::Copy),
            ("c", "p", Command::Copy),
            ("x", "c", Command::Cut),
            ("v", "c", Command::Paste),
            ("v", "cs", Command::Paste),
            ("v", "p", Command::Paste),
            ("enter", "", Command::Submit),
        ] {
            assert_eq!(command(key, mods(m)), want, "{m}+{key}");
        }
    }

    // What launchers bind (farol: ctrl+n, ctrl+j, ctrl+,, shift+tab) has to
    // keep reaching them.
    #[test]
    fn keys_that_stay_with_the_guest() {
        for (key, m) in [
            ("escape", ""),
            ("up", ""),
            ("down", ""),
            ("up", "s"),
            ("tab", ""),
            ("tab", "s"),
            ("pageup", ""),
            ("pagedown", ""),
            ("enter", "s"),
            ("enter", "c"),
            ("enter", "a"),
            ("n", "c"),
            ("j", "c"),
            ("p", "c"),
            ("k", "c"),
            (",", "c"),
            ("a", "a"),
            ("a", "cs"),
            ("c", "cs"),
            ("z", "c"),
            ("w", "a"),
        ] {
            assert_eq!(command(key, mods(m)), Command::Guest, "{m}+{key}");
        }
    }

    #[test]
    fn keys_that_type() {
        for (key, m) in [
            ("a", ""),
            ("a", "s"),
            ("space", ""),
            ("dead_acute", ""),
            ("aacute", ""),
        ] {
            assert_eq!(command(key, mods(m)), Command::Type, "{m}+{key}");
        }
    }

    #[test]
    fn scrolling_moves_only_as_far_as_the_caret_needs() {
        // Fits: no scroll.
        assert_eq!(scroll_to_show(10.0, 0.0, 100.0, 50.0), 0.0);
        // Past the right edge.
        assert_eq!(scroll_to_show(150.0, 0.0, 100.0, 300.0), 50.0);
        // Within the view at this scroll: stays.
        assert_eq!(scroll_to_show(120.0, 50.0, 100.0, 300.0), 50.0);
        // Past the left edge.
        assert_eq!(scroll_to_show(20.0, 50.0, 100.0, 300.0), 20.0);
        // The line got shorter: no empty space on the right.
        assert_eq!(scroll_to_show(60.0, 200.0, 100.0, 120.0), 20.0);
        assert_eq!(scroll_to_show(0.0, 200.0, 100.0, 0.0), 0.0);
    }
}

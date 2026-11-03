//! The text of an `Input` while it is being edited, and what to make of the
//! `value` the guest answers with.
//!
//! Typing never waits for the guest, so its answer trails: a `value` that is
//! older than the text is the guest catching up, not the guest asking for that
//! text back. Taken for the second, it undoes whatever was typed since, which
//! on a real keyboard is a letter lost now and then. A launcher whose field is
//! answered by a service loses more.
//!
//! Only what the guest was told can be its echo. Anything else it set itself
//! (cleared after submit, say) and wins. A guest that refuses a keystroke by
//! leaving its `value` alone looks like one that is late, so it is heard when
//! the focus leaves.

use std::collections::VecDeque;

pub(crate) struct Edit {
    pub text: String,
    /// The guest's last answer, then what it has been told since. Never empty;
    /// the last is always `text`.
    told: VecDeque<String>,
}

impl Edit {
    pub fn new(value: String) -> Self {
        Edit { text: value.clone(), told: VecDeque::from([value]) }
    }

    /// How far `value` caught up in what the guest was told, or `None` when it
    /// is the guest's own. An echo can only be heard over the text while
    /// focused: without focus, nothing more is coming and the guest has the
    /// last word. The first match, because a text can come round again.
    pub fn answered(&self, value: &str, focused: bool) -> Option<usize> {
        if focused {
            self.told.iter().position(|t| t == value)
        } else {
            (self.text == value).then(|| self.told.len() - 1)
        }
    }

    pub fn hear(&mut self, value: &str, focused: bool) {
        match self.answered(value, focused) {
            Some(n) => drop(self.told.drain(..n)),
            None => *self = Edit::new(value.to_string()),
        }
    }

    /// `text` changed and the guest is being told.
    pub fn told(&mut self) {
        self.told.push_back(self.text.clone());
    }

    /// The guest was sent a key, and may answer with a text of its own, even
    /// one it had before: an Enter that clears what was just typed can leave
    /// its `value` where it was. Whatever it says next is not an echo.
    pub fn asked(&mut self) {
        self.told = VecDeque::from([self.text.clone()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(e: &mut Edit, text: &str) {
        e.text = text.into();
        e.told();
    }

    #[test]
    fn a_value_that_is_late_undoes_nothing() {
        let mut e = Edit::new(String::new());
        typed(&mut e, "h");
        typed(&mut e, "he");
        typed(&mut e, "hel");
        for late in ["", "h", "he"] {
            assert_ne!(e.answered(late, true), None, "{late:?} is an echo");
            e.hear(late, true);
            assert_eq!(e.text, "hel");
        }
        e.hear("hel", true);
        assert_eq!(e.text, "hel");
    }

    #[test]
    fn a_guest_that_skips_answers_is_not_lost() {
        let mut e = Edit::new(String::new());
        typed(&mut e, "a");
        typed(&mut e, "ab");
        typed(&mut e, "abc");
        e.hear("ab", true);
        // What it skipped is behind it, and is its own if it ever comes back.
        assert_eq!(e.answered("a", true), None);
        assert_eq!(e.answered("ab", true), Some(0));
        assert_eq!(e.text, "abc");
    }

    #[test]
    fn a_text_that_comes_round_again_is_still_an_echo() {
        let mut e = Edit::new(String::new());
        typed(&mut e, "a");
        typed(&mut e, "ab");
        typed(&mut e, "a");
        for late in ["a", "ab", "a"] {
            e.hear(late, true);
            assert_eq!(e.text, "a", "after {late:?}");
        }
    }

    #[test]
    fn what_the_guest_was_never_told_is_its_own_and_wins() {
        let mut e = Edit::new(String::new());
        typed(&mut e, "ABC");
        e.hear("abc", true);
        assert_eq!(e.text, "abc");
        // Nor is what was told before that an echo any more.
        e.hear("ABC", true);
        assert_eq!(e.text, "ABC");
    }

    #[test]
    fn clearing_after_submit_works_when_the_echo_never_came() {
        // The change and the Enter reach the guest together: its `value` goes
        // from "" to "" and nothing tells this side that "a" was ever heard.
        let mut e = Edit::new(String::new());
        typed(&mut e, "a");
        e.asked();
        e.hear("", true);
        assert_eq!(e.text, "");
    }

    #[test]
    fn without_focus_the_guest_has_the_last_word() {
        let mut e = Edit::new(String::new());
        typed(&mut e, "1");
        typed(&mut e, "1x");
        // A guest that took digits only never moved past "1".
        e.hear("1", true);
        assert_eq!(e.text, "1x");
        e.hear("1", false);
        assert_eq!(e.text, "1");
    }

    #[test]
    fn what_the_guest_was_told_stays_small() {
        let mut e = Edit::new(String::new());
        for text in ["a", "ab", "abc"] {
            typed(&mut e, text);
            e.hear(text, true);
        }
        assert_eq!(e.told.len(), 1);
    }
}

//! Keys as GPUI names them on Linux (`keystroke_from_xkb`), so a guest's
//! `on_key` hears the same names from both renderers: `enter`, `pageup`,
//! `shift+tab`, `ctrl+n`, never the character a key types.

use gtk::gdk;
use gtk::glib::translate::IntoGlib;
use tessela_view::edit::Mods;

/// A key press: its name and the modifiers that count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Keystroke {
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    /// Only for keys whose case it changes: `shift+a`, `shift+tab`, but `!`.
    pub shift: bool,
    /// Super.
    pub platform: bool,
}

impl Keystroke {
    pub fn new(keyval: gdk::Key, keycode: u32, state: gdk::ModifierType) -> Self {
        let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
        let key = key_of(keyval, keycode, shift);
        // Shift is part of the name only where it changes the case.
        let one = key.chars().count() == 1;
        let shift = shift && !(one && key.to_lowercase() == key.to_uppercase());
        Self {
            key,
            ctrl: state.contains(gdk::ModifierType::CONTROL_MASK),
            alt: state.contains(gdk::ModifierType::ALT_MASK),
            shift,
            platform: state.contains(gdk::ModifierType::SUPER_MASK),
        }
    }

    /// What `edit::command` reads.
    pub fn mods(&self) -> Mods {
        Mods { ctrl: self.ctrl, alt: self.alt, shift: self.shift, platform: self.platform }
    }

    /// `ctrl+shift+tab`: modifiers in a fixed order, then the key.
    pub fn name(&self) -> String {
        let mut out = String::new();
        for (on, name) in [
            (self.ctrl, "ctrl+"),
            (self.alt, "alt+"),
            (self.shift, "shift+"),
            (self.platform, "super+"),
        ] {
            if on {
                out.push_str(name);
            }
        }
        out.push_str(&self.key);
        out
    }
}

/// The key's name, lower case. `keycode` is the evdev code + 8, as xkb has it.
fn key_of(keyval: gdk::Key, keycode: u32, shift: bool) -> String {
    use gdk::Key as K;
    let named = match keyval {
        K::Return => "enter",
        K::Page_Up | K::KP_Page_Up => "pageup",
        K::Page_Down | K::KP_Page_Down => "pagedown",
        K::Tab | K::ISO_Left_Tab => "tab",
        K::Back => "back",
        K::Forward => "forward",
        K::Cut => "cut",
        K::Copy => "copy",
        K::Paste => "paste",
        K::New => "new",
        K::Open => "open",
        K::Save => "save",
        K::space => "space",
        K::BackSpace => "backspace",
        K::Delete => "delete",
        K::Escape => "escape",
        K::Left => "left",
        K::Right => "right",
        K::Up => "up",
        K::Down => "down",
        K::Home => "home",
        K::End => "end",
        K::Insert => "insert",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    let name = keyval.name().map(|n| n.to_lowercase()).unwrap_or_default();
    // xkb's `is_keypad_key`: KP_Space to KP_Equal.
    let raw = keyval.into_glib();
    if (0xff80..=0xffbd).contains(&raw) {
        return name.replace("kp_", "");
    }
    match keyval.to_unicode() {
        // A character of its own: `a` (also for Shift+A and Ctrl+A), `[`.
        Some(c) if c.is_ascii_graphic() => c.to_ascii_lowercase().to_string(),
        Some(c) if c.is_ascii() => name,
        // A letter of another layout: the key it is on in US English.
        _ => guess_ascii(keycode, shift).map_or(name, String::from),
    }
}

/// GPUI's table, quirks included (Shift with the comma key is `>`).
fn guess_ascii(keycode: u32, shift: bool) -> Option<char> {
    Some(match (keycode, shift) {
        (24, _) => 'q',
        (25, _) => 'w',
        (26, _) => 'e',
        (27, _) => 'r',
        (28, _) => 't',
        (29, _) => 'y',
        (30, _) => 'u',
        (31, _) => 'i',
        (32, _) => 'o',
        (33, _) => 'p',
        (34, false) => '[',
        (34, true) => '{',
        (35, false) => ']',
        (35, true) => '}',
        (38, _) => 'a',
        (39, _) => 's',
        (40, _) => 'd',
        (41, _) => 'f',
        (42, _) => 'g',
        (43, _) => 'h',
        (44, _) => 'j',
        (45, _) => 'k',
        (46, _) => 'l',
        (47, false) => ';',
        (47, true) => ':',
        (48, false) => '\'',
        (48, true) => '"',
        (49, false) => '`',
        (49, true) => '~',
        (51, false) => '\\',
        (51, true) => '|',
        (52, _) => 'z',
        (53, _) => 'x',
        (54, _) => 'c',
        (55, _) => 'v',
        (56, _) => 'b',
        (57, _) => 'n',
        (58, _) => 'm',
        (59, false) => ',',
        (59, true) => '>',
        (60, false) => '.',
        (60, true) => '<',
        (61, false) => '/',
        (61, true) => '?',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gdk::Key as K;
    use gdk::ModifierType as M;

    fn name(k: gdk::Key, code: u32, m: M) -> String {
        Keystroke::new(k, code, m).name()
    }

    #[test]
    fn the_keys_the_parity_app_sends_are_named_as_gpui_names_them() {
        assert_eq!(name(K::Up, 111, M::empty()), "up");
        assert_eq!(name(K::Down, 116, M::empty()), "down");
        assert_eq!(name(K::Page_Down, 117, M::empty()), "pagedown");
        assert_eq!(name(K::Page_Up, 112, M::empty()), "pageup");
        assert_eq!(name(K::Tab, 23, M::empty()), "tab");
        // Shift+Tab comes as ISO_Left_Tab.
        assert_eq!(name(K::ISO_Left_Tab, 23, M::SHIFT_MASK), "shift+tab");
        assert_eq!(name(K::Escape, 9, M::empty()), "escape");
        assert_eq!(name(K::n, 57, M::CONTROL_MASK), "ctrl+n");
        assert_eq!(name(K::Return, 36, M::CONTROL_MASK), "ctrl+enter");
        assert_eq!(name(K::Return, 36, M::SHIFT_MASK), "shift+enter");
    }

    #[test]
    fn shift_stays_only_where_it_changes_the_case() {
        assert_eq!(name(K::A, 38, M::SHIFT_MASK | M::CONTROL_MASK), "ctrl+shift+a");
        assert_eq!(name(K::exclam, 10, M::SHIFT_MASK), "!");
        assert_eq!(name(K::_1, 10, M::CONTROL_MASK), "ctrl+1");
        assert_eq!(name(K::space, 65, M::SHIFT_MASK), "shift+space");
    }

    #[test]
    fn modifiers_come_in_a_fixed_order() {
        let all = M::CONTROL_MASK | M::ALT_MASK | M::SHIFT_MASK | M::SUPER_MASK;
        assert_eq!(name(K::Tab, 23, all), "ctrl+alt+shift+super+tab");
    }

    #[test]
    fn keypad_function_and_foreign_keys() {
        assert_eq!(name(K::KP_Enter, 104, M::empty()), "enter");
        assert_eq!(name(K::KP_1, 87, M::empty()), "1");
        assert_eq!(name(K::F5, 71, M::empty()), "f5");
        // ç on a Portuguese layout sits where US English has `;`.
        assert_eq!(name(K::ccedilla, 47, M::CONTROL_MASK), "ctrl+;");
        // Cyrillic ф is on A.
        assert_eq!(name(K::Cyrillic_ef, 38, M::CONTROL_MASK), "ctrl+a");
    }

    #[test]
    fn the_field_reads_the_same_modifiers() {
        let k = Keystroke::new(K::Return, 36, M::CONTROL_MASK);
        let m = k.mods();
        assert!(m.ctrl && !m.alt && !m.shift && !m.platform);
    }
}

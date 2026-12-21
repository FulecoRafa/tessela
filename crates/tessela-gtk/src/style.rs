//! Styles: one stylesheet for every widget, of generated classes.
//!
//! A node's look is a [`Decl`], CSS declarations for its normal and hover
//! states. Equal declarations share one class (`.t17`), interned here and
//! kept alive by the [`Class`] handles the nodes hold: when the last node
//! that used one is gone, the class leaves the sheet at the next rebuild.
//! The sheet is reloaded at most once per batch of frames.
//!
//! Colors never go into a class as values. A theme token is a named color,
//! `@t_surface`, defined in a second, small sheet that is all that changes
//! when the color scheme does; every class follows.
//!
//! Three providers: the reset (Adwaita's look taken off the widgets Tessela
//! draws, in selectors of low specificity, then each kind's fixed rules) and
//! the token colors at application priority, the generated classes above.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::{Rc, Weak};

use gtk::gdk;
use gtk::prelude::*;
use tessela_view::Tone;
use tessela_view::styled;

use crate::{Shell, Theme};

/// CSS declarations for a widget: `color: @t_text; padding: 0 8px;`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Decl {
    pub normal: String,
    pub hover: String,
}

impl Decl {
    pub fn add(&mut self, decl: impl AsRef<str>) {
        self.normal.push_str(decl.as_ref());
        self.normal.push(' ');
    }

    pub fn hover(&mut self, decl: impl AsRef<str>) {
        self.hover.push_str(decl.as_ref());
        self.hover.push(' ');
    }

    fn is_empty(&self) -> bool {
        self.normal.is_empty() && self.hover.is_empty()
    }
}

/// A generated class, alive while a widget holds it.
#[derive(Debug)]
pub(crate) struct Class(String);

/// The class a widget wears now, swapped when its look changes.
#[derive(Debug, Default)]
pub(crate) struct Worn(Option<Rc<Class>>);

pub(crate) struct Styles {
    theme: Theme,
    light: bool,
    reset: gtk::CssProvider,
    sheet: gtk::CssProvider,
    tokens: gtk::CssProvider,
    classes: HashMap<Decl, (String, Weak<Class>)>,
    next: u64,
    sheet_dirty: bool,
    /// Tokens asked with a fixed fallback: (token, fallback).
    fallbacks: BTreeSet<(String, u32)>,
    tokens_dirty: bool,
    warned: HashSet<String>,
}

const MAGENTA: &str = "#ff00ff";

impl Styles {
    pub fn new(shell: &Shell) -> Self {
        let reset = gtk::CssProvider::new();
        let sheet = gtk::CssProvider::new();
        let tokens = gtk::CssProvider::new();
        if let Some(display) = gdk::Display::default() {
            let prio = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
            gtk::style_context_add_provider_for_display(&display, &reset, prio);
            gtk::style_context_add_provider_for_display(&display, &tokens, prio);
            gtk::style_context_add_provider_for_display(&display, &sheet, prio + 1);
        }
        let mut s = Self {
            theme: shell.theme.clone(),
            light: false,
            reset,
            sheet,
            tokens,
            classes: HashMap::new(),
            next: 0,
            sheet_dirty: false,
            fallbacks: BTreeSet::new(),
            tokens_dirty: true,
            warned: HashSet::new(),
        };
        let mut css = s.base(shell);
        for kind in crate::kinds::all() {
            if let Some(rules) = kind.css {
                css += &rules(&mut s);
            }
        }
        s.reset.load_from_string(&css);
        s.flush();
        s
    }

    /// Adwaita's look off what Tessela draws; the window's text defaults.
    /// A label at another size sets its own line height.
    fn base(&mut self, shell: &Shell) -> String {
        let font = shell
            .font
            .as_ref()
            .map(|f| format!("font-family: \"{f}\";"))
            .unwrap_or_default();
        let text = self.token_or("text", 0xcccac2);
        let accent = self.token_or("yellow", 0xffcc66);
        format!(
            "window.tessela {{ background: transparent; box-shadow: none; color: {text}; font-size: 12px; {font} }}
             tessela-box, label {{ all: unset; }}
             label {{ line-height: {}px; }}
             button.tessela, entry.tessela, progressbar.tessela {{ all: unset; }}
             label selection, text selection {{ background-color: alpha({accent}, 0.35); }}\n",
            line_px(12.0, PHI)
        )
    }

    pub fn set_light(&mut self, light: bool) {
        if self.light != light {
            self.light = light;
            self.tokens_dirty = true;
            if let Some(settings) = gtk::Settings::default() {
                // What Tessela does not draw (a scrollbar, a selection) follows.
                settings.set_gtk_application_prefer_dark_theme(!light);
            }
        }
    }

    // ------------------------------------------------------------ colors

    /// A color prop: `$token` or hex. An unknown token is magenta, warned once.
    pub fn color(&mut self, s: &str) -> String {
        if let Some(token) = s.strip_prefix('$') {
            if self.theme.dark.contains_key(token) || self.theme.light.contains_key(token) {
                return format!("@t_{}", ident(token));
            }
            if self.warned.insert(s.to_string()) {
                log::warn!("theme: no token {s}");
            }
            return MAGENTA.into();
        }
        match styled::parse_hex(s) {
            Some([r, g, b, a]) => format!("rgba({r},{g},{b},{:.3})", a as f32 / 255.0),
            None => MAGENTA.into(),
        }
    }

    /// A token of the current scheme, else a fixed color.
    pub fn token_or(&mut self, token: &str, fallback: u32) -> String {
        if self.fallbacks.insert((token.to_string(), fallback)) {
            self.tokens_dirty = true;
        }
        format!("@f_{}_{fallback:06x}", ident(token))
    }

    /// What `token_or` names, as values: (dark, light). For what CSS cannot
    /// color, such as Pango attributes inside a label.
    pub fn token_values(&self, token: &str, fallback: u32) -> (u32, u32) {
        let get = |m: &HashMap<String, u32>| m.get(token).copied().unwrap_or(fallback);
        (get(&self.theme.dark), get(&self.theme.light))
    }

    /// Whether the light scheme is shown now.
    pub fn is_light(&self) -> bool {
        self.light
    }

    pub fn tone(&mut self, t: Tone) -> String {
        match t {
            Tone::Normal => self.token_or("text", 0xbfbdb6),
            Tone::Muted => self.token_or("textMuted", 0x565b66),
            Tone::Accent => self.token_or("yellow", 0xe6b450),
            Tone::Warning => self.token_or("orange", 0xffb454),
            Tone::Critical => self.token_or("red", 0xd95757),
        }
    }

    fn token_css(&self) -> String {
        let now = if self.light { &self.theme.light } else { &self.theme.dark };
        let mut css = String::new();
        // `$token`: the scheme's, else the dark one, else magenta (GPUI's `color`).
        let names: BTreeSet<&String> = self.theme.dark.keys().chain(self.theme.light.keys()).collect();
        for name in names {
            match now.get(name).or_else(|| self.theme.dark.get(name)) {
                Some(c) => writeln!(css, "@define-color t_{} #{c:06x};", ident(name)),
                None => writeln!(css, "@define-color t_{} {MAGENTA};", ident(name)),
            }
            .ok();
        }
        // `token_or`: the scheme's, else the fixed color (GPUI's `token_or`).
        for (name, fallback) in &self.fallbacks {
            let c = now.get(name).copied().unwrap_or(*fallback);
            let _ = writeln!(css, "@define-color f_{}_{fallback:06x} #{c:06x};", ident(name));
        }
        css
    }

    // ------------------------------------------------------------ classes

    /// Make `widget` wear the class for `decl`.
    pub fn wear(&mut self, widget: &impl IsA<gtk::Widget>, worn: &mut Worn, decl: &Decl) {
        let new = (!decl.is_empty()).then(|| self.intern(decl));
        let same = match (&worn.0, &new) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let widget = widget.as_ref();
        if let Some(old) = &worn.0 {
            widget.remove_css_class(&old.0);
        }
        if let Some(c) = &new {
            widget.add_css_class(&c.0);
        }
        worn.0 = new;
    }

    fn intern(&mut self, decl: &Decl) -> Rc<Class> {
        if let Some(rc) = self.classes.get(decl).and_then(|(_, w)| w.upgrade()) {
            return rc;
        }
        self.next += 1;
        let name = format!("t{}", self.next);
        let rc = Rc::new(Class(name.clone()));
        self.classes.insert(decl.clone(), (name, Rc::downgrade(&rc)));
        self.sheet_dirty = true;
        rc
    }

    /// Load what changed: called once per batch of frames.
    pub fn flush(&mut self) {
        if self.tokens_dirty {
            self.tokens.load_from_string(&self.token_css());
            self.tokens_dirty = false;
        }
        if self.sheet_dirty {
            self.classes.retain(|_, (_, w)| w.strong_count() > 0);
            let mut css = String::new();
            for (d, (name, _)) in &self.classes {
                if !d.normal.is_empty() {
                    let _ = writeln!(css, ".{name} {{ {} }}", d.normal);
                }
                if !d.hover.is_empty() {
                    let _ = writeln!(css, ".{name}:hover {{ {} }}", d.hover);
                }
            }
            self.sheet.load_from_string(&css);
            self.sheet_dirty = false;
        }
    }
}

/// A token name as a CSS identifier.
fn ident(token: &str) -> String {
    token
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect()
}

/// GPUI's default line height, a factor of the font size.
pub(crate) const PHI: f32 = std::f32::consts::GOLDEN_RATIO;

/// A line height in whole pixels, as GPUI rounds it. A CSS `em` or factor
/// stays fractional and GTK rounds the label up: one pixel taller per line.
pub(crate) fn line_px(size: f32, factor: f32) -> f32 {
    (size * factor).round()
}

//! The kinds GTK draws, one file per kind or group of kinds.
//!
//! A kind is a [`Kind`]: how to make its widget once, and how to sync that
//! widget with the node's props. Syncing fills a [`Sync`]: its CSS ([`Decl`]),
//! its style as a flex item of its parent, and, for a container, how it lays
//! its children out. The renderer applies all three, so a kind never touches
//! stylesheets or layout managers.
//!
//! To add a kind: write its file's `KINDS` (each placeholder below already
//! is registered), or add a new file and its name to `kinds!` here.
//! `Renderer::supports` answers from this registry: a kind registered is
//! drawn natively, one not is lowered through its fallback.

use std::any::Any;

use gtk::prelude::*;
use taffy::Style;
use tessela_host::Slot;
use tessela_view::patch::Retained;

use crate::events::Live;
use crate::layout::FlexBox;
use crate::style::{Decl, Styles};

macro_rules! kinds {
    ($($group:ident),* $(,)?) => {
        $(mod $group;)*
        const GROUPS: &[&[Kind]] = &[$($group::KINDS),*];
    };
}

kinds!(
    boxes, text, button, progress, input, textarea,
    // Not drawn yet: each lowers through its fallback until its KINDS fill.
    image, ring, slider, popup, markdown, tree,
);

/// The text fields `input` and `textarea` draw.
mod field;

pub(crate) struct Kind {
    /// The node kinds this entry draws.
    pub names: &'static [&'static str],
    /// The widget, made once per node. Event controllers go on it here.
    pub make: fn(&Make) -> Made,
    /// Show the node's current props.
    pub sync: fn(&mut Sync),
    /// Fixed CSS for the kind's widgets, added once to the reset sheet.
    /// Colors come from `Styles::token_or`/`tone`, so they follow the scheme.
    pub css: Option<fn(&mut Styles) -> String>,
}

/// What `make` gets.
pub(crate) struct Make<'a> {
    /// Which of the entry's `names` this node is.
    #[allow(dead_code)]
    pub kind: &'a str,
    pub slot: &'a Slot,
    pub live: &'a Live,
}

/// What `make` gives.
pub(crate) struct Made {
    /// What goes into the parent.
    pub widget: gtk::Widget,
    /// Where the children go, for containers.
    pub content: Option<FlexBox>,
    /// The kind's own handles (sub-widgets, state), downcast in `sync`.
    pub part: Box<dyn Any>,
}

impl Made {
    pub fn leaf(widget: impl IsA<gtk::Widget>, part: impl Any) -> Self {
        Self { widget: widget.upcast(), content: None, part: Box::new(part) }
    }

    pub fn container(b: FlexBox) -> Self {
        Self { widget: b.clone().upcast(), content: Some(b), part: Box::new(()) }
    }
}

/// What `sync` fills.
pub(crate) struct Sync<'a> {
    pub r: &'a Retained,
    pub widget: &'a gtk::Widget,
    pub part: &'a mut dyn Any,
    pub styles: &'a mut Styles,
    /// The widget's look: one generated class.
    pub decl: Decl,
    /// Its style as an item of its parent's flexbox.
    pub item: Style,
    /// How it lays its children out, for containers.
    pub container: Style,
    /// For containers: clip the children (and ask for no minimum).
    pub clips: bool,
}

impl Sync<'_> {
    pub fn part<T: 'static>(&self) -> &T {
        self.part.downcast_ref().expect("the part its make gave")
    }

    /// `$token` or hex, as CSS.
    pub fn color(&mut self, s: &str) -> String {
        self.styles.color(s)
    }
}

pub(crate) fn all() -> impl Iterator<Item = &'static Kind> {
    GROUPS.iter().flat_map(|g| g.iter())
}

pub(crate) fn find(kind: &str) -> Option<&'static Kind> {
    all().find(|k| k.names.contains(&kind))
}

/// For a kind the host did not lower (it should not happen): an empty box.
pub(crate) static FALLBACK: Kind = Kind {
    names: &[],
    make: |_| Made::container(FlexBox::new()),
    sync: |_| {},
    css: None,
};

//! GTK 4 renderer: a spike to compare with the GPUI one on facts
//! (docs/spikes/gtk4-renderer.md).
//!
//! Retained, unlike GPUI: every node of a slot's tree is one GTK widget kept
//! by its [`NodeId`], and each patch (docs/adr/0011) changes that widget in
//! place. Props are read from the slot's [`ViewTree`], already patched, so a
//! node's widget is always synced from its whole prop set. Event controllers
//! are attached once, when the widget is made, and look the handler up when
//! the event comes: an `Update` that swaps `on_click` touches no controller.
//!
//! A `Surface` root is a layer-shell window (gtk4-layer-shell), a `Window`
//! root a normal toplevel. Of the vocabulary it draws the core components and
//! `Box`, `Label`, `Input`; the rest goes through its fallback.
//!
//! [`ViewTree`]: tessela_view::ViewTree
//! [`NodeId`]: tessela_view::NodeId

use std::collections::HashMap;

use tessela_host::{Renderer, Surface};
use tessela_view::{CORE, styled};

mod ui;

/// Theme tokens per color scheme: `"$surface"` → `0x232834`.
#[derive(Debug, Clone, Default)]
pub struct Theme {
    pub dark: HashMap<String, u32>,
    pub light: HashMap<String, u32>,
}

pub struct Shell {
    /// Wayland app id; layer namespaces are `<app_id>-<slot name>`.
    pub app_id: String,
    /// Default font family for every surface.
    pub font: Option<String>,
    pub theme: Theme,
    /// Run next to the desktop's own bar: no surface reserves space.
    pub dev_placement: bool,
}

impl Shell {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            font: None,
            theme: Theme::default(),
            dev_placement: false,
        }
    }
}

/// Kinds drawn natively; everything else is lowered through its fallback.
pub const NATIVE: &[&str] = &[
    styled::BOX,
    styled::LABEL,
    styled::INPUT,
    styled::SURFACE,
    styled::WINDOW,
];

impl Renderer for Shell {
    fn supports(&self, kind: &str) -> bool {
        CORE.contains(&kind) || NATIVE.contains(&kind)
    }

    /// Off Linux (no layer-shell) a `Surface` opens as a plain window.
    fn run(self, surface: Surface) -> anyhow::Result<()> {
        ui::run(self, surface)
    }
}

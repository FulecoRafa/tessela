//! GTK 4 renderer, on its way to parity with the GPUI one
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
//! root a normal toplevel.
//!
//! - `ui`: the node registry and patch application;
//! - `kinds`: one module per kind or kind group, each a `KINDS` table of
//!   make/sync/css functions; a kind not in any table is lowered by the host
//!   through its fallback;
//! - `layout`: containers lay their children out with taffy's flexbox, the
//!   engine GPUI uses, through a `gtk::LayoutManager`;
//! - `style`: looks become generated classes on one global sheet, with theme
//!   tokens as `@define-color`s reloaded on a light/dark switch;
//! - `events`, `props`, `surfaces`: controllers, prop reading, windows;
//! - `inspect`: the devtools' outline, pick mode and probes.
//!
//! [`ViewTree`]: tessela_view::ViewTree
//! [`NodeId`]: tessela_view::NodeId

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tessela_host::{Renderer, Surface};

mod drag;
mod events;
mod fonts;
mod images;
mod inspect;
mod kinds;
mod layout;
mod motion;
mod paint;
mod props;
mod style;
mod surfaces;
mod ui;

/// Theme tokens per color scheme: `"$surface"` → `0x232834`.
#[derive(Debug, Clone, Default)]
pub struct Theme {
    pub dark: HashMap<String, u32>,
    pub light: HashMap<String, u32>,
}

/// What an `Image`'s `src` is on disk: the host's resolver (project files,
/// `icon:` names), as the GPUI renderer gets it.
pub type ImageResolver = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

pub struct Shell {
    /// Wayland app id; layer namespaces are `<app_id>-<slot name>`.
    pub app_id: String,
    /// Default font family for every surface.
    pub font: Option<String>,
    pub theme: Theme,
    /// Run next to the desktop's own bar: no surface reserves space.
    pub dev_placement: bool,
    /// The desktop's color scheme, `"dark"` or `"light"`, as it changes.
    pub scheme: Option<crossbeam_channel::Receiver<String>>,
    pub images: ImageResolver,
    /// Asks to bring the app's `Window`s up (another launch of it).
    pub raise: Option<crossbeam_channel::Receiver<()>>,
    /// The devtools' view of what is drawn (docs/adr/0019).
    pub inspector: Option<tessela_host::inspect::Inspector>,
}

impl Shell {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            font: None,
            theme: Theme::default(),
            dev_placement: false,
            scheme: None,
            images: Arc::new(|_| None),
            raise: None,
            inspector: None,
        }
    }
}

impl Renderer for Shell {
    fn supports(&self, kind: &str) -> bool {
        kinds::find(kind).is_some()
    }

    /// Off Linux (no layer-shell) a `Surface` opens as a plain window.
    fn run(self, surface: Surface) -> anyhow::Result<()> {
        images::set(self.images.clone());
        ui::run(self, surface)
    }
}

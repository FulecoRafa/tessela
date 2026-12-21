//! The renderer side of devtools (docs/adr/0019), the same for every
//! renderer: what only the renderer knows (which windows are open where, how
//! long drawing each took, where a node landed) and the two requests it takes
//! back, outline a node and pick mode. Everything else (trees, patches, module
//! traffic) is observed in the host, whatever draws.
//!
//! A renderer that supports it takes an [`Inspector`], reports through it,
//! and hands the probe an [`InspectControl`] when it starts.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WindowInfo {
    pub slot: usize,
    /// Node id of the `Popup` this window shows, for popup windows.
    pub popup: Option<u64>,
    /// A normal window of the desktop (`Window`): the compositor places it,
    /// and `layer`, `anchors` and `margin` mean nothing.
    pub native: bool,
    pub layer: String,
    /// `[top, right, bottom, left]`.
    pub anchors: [bool; 4],
    pub size: [f32; 2],
    pub margin: [f32; 4],
    /// Covers the output; an outside press dismisses.
    pub overlay: bool,
    pub keyboard: bool,
}

/// A request from devtools to the renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InspectCommand {
    /// Outline `(slot, node)` in whatever window draws it; `None` clears.
    Highlight(Option<(usize, u64)>),
    /// Pick mode: pointer moves outline the node under them, a left click
    /// reports it through [`RenderProbe::picked`] and ends the mode, a right
    /// click cancels. Handlers see none of it.
    Pick(bool),
}

/// Sends [`InspectCommand`]s to a running renderer, over whatever channel its
/// main loop reads.
#[derive(Clone)]
pub struct InspectControl(Arc<dyn Fn(InspectCommand) -> bool + Send + Sync>);

impl InspectControl {
    /// `send` delivers one command, `false` once the renderer is gone.
    pub fn new(send: impl Fn(InspectCommand) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(send))
    }

    /// `false` once the renderer is gone.
    pub fn send(&self, command: InspectCommand) -> bool {
        (self.0)(command)
    }
}

#[allow(unused_variables)]
pub trait RenderProbe: Send + Sync {
    /// One window finished building (or, in a retained renderer, applying)
    /// its content.
    fn rendered(&self, slot: usize, popup: bool, took: Duration);
    /// The size a surface's window was given, which an anchored one gets from
    /// the compositor.
    fn drawn(&self, slot: usize, size: [f32; 2]) {}
    /// The set of open windows changed.
    fn windows(&self, windows: Vec<WindowInfo>);
    /// The renderer started and accepts inspect commands.
    fn attach(&self, control: InspectControl) {}
    /// Pick mode: the pointer is over `node` (`done == false`), or the user
    /// clicked it (`done == true`: pick mode is over; `node == None` when
    /// cancelled).
    fn picked(&self, slot: usize, node: Option<u64>, done: bool) {}
    /// Where the highlighted node was drawn, in its window's content:
    /// `[x, y, w, h]`.
    fn measured(&self, slot: usize, node: u64, bounds: [f32; 4]) {}
}

/// What a renderer holds to report to devtools.
#[derive(Clone)]
pub struct Inspector(pub Arc<dyn RenderProbe>);

impl Inspector {
    pub fn rendered(&self, slot: usize, popup: bool, took: Duration) {
        self.0.rendered(slot, popup, took);
    }

    pub fn drawn(&self, slot: usize, size: [f32; 2]) {
        self.0.drawn(slot, size);
    }

    pub fn set_windows(&self, windows: Vec<WindowInfo>) {
        self.0.windows(windows);
    }

    pub fn attach(&self, control: InspectControl) {
        self.0.attach(control);
    }

    pub fn picked(&self, slot: usize, node: Option<u64>, done: bool) {
        self.0.picked(slot, node, done);
    }

    pub fn measured(&self, slot: usize, node: u64, bounds: [f32; 4]) {
        self.0.measured(slot, node, bounds);
    }
}

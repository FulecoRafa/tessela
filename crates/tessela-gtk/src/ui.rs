//! The node registry: one widget per node, made on `Create`, synced on
//! `Update`, moved on `Children`, dropped on `Remove`. What each kind's
//! widget is and shows is in `kinds`; the windows are in `surfaces`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gtk::prelude::*;
use gtk::{gdk, glib};
use tessela_host::{Frame, Slot, Surface};
use tessela_view::patch::Patch;
use tessela_view::{NodeId, Props, ViewTree};

use crate::Shell;
use crate::events::Live;
use crate::kinds::{self, Kind, Make, Sync};
use crate::layout::{self, FlexBox};
use crate::style::{Decl, Styles, Worn};
use crate::surfaces::{Win, WinKey};

pub(crate) type Key = (usize, NodeId);

pub(crate) struct Node {
    /// What goes into the parent.
    pub widget: gtk::Widget,
    /// Where the children go, for containers.
    pub content: Option<FlexBox>,
    pub part: Box<dyn std::any::Any>,
    pub live: Live,
    pub kind: &'static Kind,
    worn: Worn,
    pointer: bool,
}

pub(crate) struct Ui {
    pub app_id: String,
    /// Dev placement (`--dev` or `TESSELA_DEV_PLACEMENT`): nothing reserves space.
    pub dev: bool,
    pub slots: Vec<Slot>,
    pub trees: Vec<ViewTree>,
    pub nodes: HashMap<Key, Node>,
    pub parents: HashMap<Key, NodeId>,
    pub windows: HashMap<WinKey, Win>,
    pub styles: Styles,
    pub main: glib::MainLoop,
    pub inspect: Option<crate::inspect::Inspect>,
    started: Instant,
    frames: u64,
}

pub(crate) fn run(shell: Shell, surface: Surface) -> anyhow::Result<()> {
    let started = Instant::now();
    glib::set_prgname(Some(&shell.app_id));
    gtk::init()?;
    gdk::Display::default().ok_or_else(|| anyhow::anyhow!("no display"))?;
    crate::fonts::load();
    let styles = Styles::new(&shell);

    let Surface { slots, frames, .. } = surface;
    // The extension threads' channel, bridged into one the main loop awaits.
    let (tx, rx) = async_channel::unbounded::<Frame>();
    std::thread::Builder::new()
        .name("frame-bridge".into())
        .spawn(move || {
            while let Ok(f) = frames.recv() {
                if tx.send_blocking(f).is_err() {
                    break;
                }
            }
        })?;

    let main = glib::MainLoop::new(None, false);
    let n = slots.len();
    let ui = Rc::new(RefCell::new(Ui {
        app_id: shell.app_id.clone(),
        dev: shell.dev_placement || std::env::var_os("TESSELA_DEV_PLACEMENT").is_some(),
        slots,
        trees: vec![ViewTree::default(); n],
        nodes: HashMap::new(),
        parents: HashMap::new(),
        windows: HashMap::new(),
        styles,
        main: main.clone(),
        inspect: None,
        started,
        frames: 0,
    }));

    if let Some(inspector) = shell.inspector {
        crate::inspect::start(&ui, inspector);
    }

    if let Some(scheme) = shell.scheme {
        let (tx, rx) = async_channel::unbounded::<String>();
        std::thread::Builder::new()
            .name("scheme-bridge".into())
            .spawn(move || {
                while let Ok(s) = scheme.recv() {
                    if tx.send_blocking(s).is_err() {
                        break;
                    }
                }
            })?;
        let ui = ui.clone();
        glib::spawn_future_local(async move {
            while let Ok(s) = rx.recv().await {
                let mut ui = ui.borrow_mut();
                ui.styles.set_light(s == "light");
                ui.styles.flush();
            }
        });
    }

    if let Some(raise) = shell.raise {
        let (tx, rx) = async_channel::unbounded::<()>();
        std::thread::Builder::new()
            .name("raise-bridge".into())
            .spawn(move || {
                while raise.recv().is_ok() {
                    if tx.send_blocking(()).is_err() {
                        break;
                    }
                }
            })?;
        let ui = ui.clone();
        glib::spawn_future_local(async move {
            while rx.recv().await.is_ok() {
                ui.borrow().raise();
            }
        });
    }

    glib::spawn_future_local(async move {
        while let Ok(first) = rx.recv().await {
            let mut batch = vec![first];
            while let Ok(f) = rx.try_recv() {
                batch.push(f);
            }
            let mut ui = ui.borrow_mut();
            for f in &batch {
                ui.inspect_before(f.slot);
                ui.apply(f);
            }
            ui.sync_windows();
            ui.styles.flush();
            ui.inspect_after();
        }
    });
    main.run();
    Ok(())
}

impl Ui {
    fn apply(&mut self, frame: &Frame) {
        let slot = frame.slot;
        let Some(tree) = self.trees.get_mut(slot) else {
            return;
        };
        if let Err(e) = tree.apply(&frame.patches) {
            log::error!("slot {slot}: bad patch stream: {e}");
            return;
        }
        let mut dirty: Vec<NodeId> = Vec::new();
        for p in &frame.patches {
            match p {
                Patch::Create { id, kind, .. } => {
                    let node = self.make(slot, kind);
                    self.nodes.insert((slot, *id), node);
                    dirty.push(*id);
                }
                Patch::Update { id, .. } => dirty.push(*id),
                Patch::Children { id, children } => self.set_children(slot, *id, children),
                Patch::Root { .. } => {}
                Patch::Remove { ids } => {
                    for id in ids {
                        if let Some(n) = self.nodes.remove(&(slot, *id)) {
                            detach(&n.widget);
                        }
                        self.parents.remove(&(slot, *id));
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        for id in dirty {
            if seen.insert(id) {
                self.sync(slot, id);
            }
        }
        self.frames += 1;
        if self.frames == 1 {
            log::info!(
                "gtk: first frame applied {:.0} ms after the renderer started",
                self.started.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    fn make(&self, slot: usize, kind: &str) -> Node {
        let live: Live = Rc::new(RefCell::new(Props::new()));
        let k = kinds::find(kind).unwrap_or_else(|| {
            log::warn!("gtk: no widget for {kind}, and the host did not lower it");
            &kinds::FALLBACK
        });
        let made = (k.make)(&Make { kind, slot: &self.slots[slot], live: &live });
        Node {
            widget: made.widget,
            content: made.content,
            part: made.part,
            live,
            kind: k,
            worn: Worn::default(),
            pointer: false,
        }
    }

    /// Make the node's widget show its current props: what its kind syncs,
    /// then the look, the item style and the container style it gave.
    fn sync(&mut self, slot: usize, id: NodeId) {
        let Some(r) = self.trees[slot].get(id) else {
            return;
        };
        let Some(n) = self.nodes.get_mut(&(slot, id)) else {
            return;
        };
        *n.live.borrow_mut() = r.props.clone();
        let mut cx = Sync {
            r,
            widget: &n.widget,
            part: n.part.as_mut(),
            styles: &mut self.styles,
            decl: Decl::default(),
            item: taffy::Style::DEFAULT,
            container: taffy::Style::DEFAULT,
            clips: false,
        };
        (n.kind.sync)(&mut cx);
        let Sync { decl, item, container, clips, .. } = cx;
        self.styles.wear(&n.widget, &mut n.worn, &decl);
        layout::set_item(&n.widget, item);
        if let Some(b) = &n.content {
            b.set_container(container);
            b.set_clips(clips);
        }
        let pointer = r.props.contains_key("on_click");
        if pointer != n.pointer {
            n.widget.set_cursor_from_name(pointer.then_some("pointer"));
            n.pointer = pointer;
        }
    }

    fn set_children(&mut self, slot: usize, id: NodeId, children: &[NodeId]) {
        let Some(content) = self.nodes.get(&(slot, id)).and_then(|n| n.content.clone()) else {
            return;
        };
        let want: Vec<gtk::Widget> = children
            .iter()
            .filter_map(|c| self.nodes.get(&(slot, *c)).map(|n| n.widget.clone()))
            .collect();
        content.set_children(&want);
        for c in children {
            self.parents.insert((slot, *c), id);
        }
    }
}

/// Take a widget out of whatever holds it.
pub(crate) fn detach(w: &gtk::Widget) {
    let Some(parent) = w.parent() else { return };
    if let Some(win) = parent.downcast_ref::<gtk::Window>() {
        win.set_child(None::<&gtk::Widget>);
    } else {
        w.unparent();
    }
}

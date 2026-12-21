//! The windows: a slot's root is a layer-shell surface (`Surface`), a
//! toplevel (`Window`), or, for any other root, a plain window.

use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;
use tessela_view::patch::Retained;
use tessela_view::{NodeId, rich, styled};

use crate::events::send;
use crate::props::{f32_of, str_of};
use crate::ui::{Ui, Win, detach};

impl Ui {
    pub(crate) fn sync_window(&mut self, slot: usize) {
        let tree = &self.trees[slot];
        let Some(root) = tree.root() else { return };
        let Some(r) = tree.get(root).cloned() else { return };
        let Some(child) = self.nodes.get(&(slot, root)).map(|n| n.widget.clone()) else {
            return;
        };
        let kind = match r.kind.as_str() {
            styled::SURFACE | styled::WINDOW => r.kind.clone(),
            _ => "Other".to_string(),
        };
        if self.windows.get(&slot).is_some_and(|w| w.kind != kind)
            && let Some(old) = self.windows.remove(&slot)
        {
            old.window.set_child(None::<&gtk::Widget>);
            old.window.destroy();
        }
        if !self.windows.contains_key(&slot) {
            let window = self.new_window(slot, &kind, &r);
            self.windows.insert(slot, Win { window, kind: kind.clone(), root });
        }
        let win = self.windows.get_mut(&slot).expect("just made");
        if win.root != root || win.window.child().as_ref() != Some(&child) {
            detach(&child);
            win.window.set_child(Some(&child));
            win.root = root;
        }
        let window = win.window.clone();
        match kind.as_str() {
            styled::SURFACE => self.place_surface(slot, &window, &r),
            styled::WINDOW => {
                window.set_title(str_of(&r, "title"));
                let min = (
                    f32_of(&r, "minWidth").unwrap_or(0.0) as i32,
                    f32_of(&r, "minHeight").unwrap_or(0.0) as i32,
                );
                child.set_size_request(min.0, min.1);
            }
            _ => {}
        }
        let visible = r.props.get("visible").and_then(Value::as_bool).unwrap_or(true);
        if visible && !window.is_visible() {
            window.present();
        } else if !visible && window.is_visible() {
            window.set_visible(false);
        }
    }

    fn new_window(&self, slot: usize, kind: &str, r: &Retained) -> gtk::Window {
        let window = gtk::Window::new();
        window.add_css_class("tessela");
        match kind {
            styled::WINDOW => {
                window.set_default_size(
                    f32_of(r, "width").unwrap_or(800.0) as i32,
                    f32_of(r, "height").unwrap_or(600.0) as i32,
                );
                let (ui, main) = (self.slots[slot].clone(), self.main.clone());
                let root = self.trees[slot].root().unwrap_or(0);
                let live = self.nodes.get(&(slot, root)).map(|n| n.live.clone());
                window.connect_close_request(move |_| {
                    // Closing asks the guest when it listens; else it ends the app.
                    if live.as_ref().is_some_and(|l| send(&ui, l, "on_close", Value::Null)) {
                        return glib::Propagation::Stop;
                    }
                    main.quit();
                    glib::Propagation::Proceed
                });
            }
            styled::SURFACE => {
                window.set_decorated(false);
                self.init_layer(slot, &window);
            }
            _ => {
                window.set_title(Some(&self.app_id));
                window.set_default_size(640, 120);
            }
        }
        window
    }

    #[cfg(target_os = "linux")]
    fn init_layer(&self, slot: usize, window: &gtk::Window) {
        use gtk4_layer_shell::LayerShell;
        if !gtk4_layer_shell::is_supported() {
            log::warn!("no layer-shell here: the surface opens as a plain window");
            return;
        }
        window.init_layer_shell();
        window.set_namespace(Some(&format!("{}-{}", self.app_id, self.slots[slot].name)));
    }

    #[cfg(not(target_os = "linux"))]
    fn init_layer(&self, _slot: usize, _window: &gtk::Window) {}

    #[cfg(target_os = "linux")]
    fn place_surface(&self, slot: usize, window: &gtk::Window, r: &Retained) {
        use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
        let (w, h) = (
            f32_of(r, "width").unwrap_or(0.0) as i32,
            f32_of(r, "height").unwrap_or(0.0) as i32,
        );
        window.set_default_size(w.max(1), h.max(1));
        if !window.is_layer_window() {
            return;
        }
        window.set_layer(match str_of(r, "layer") {
            Some("background") => Layer::Background,
            Some("bottom") => Layer::Bottom,
            Some("overlay") => Layer::Overlay,
            _ => Layer::Top,
        });
        let margin = r.props.get("margin").and_then(styled::sides).unwrap_or([0.0; 4]);
        for (i, (edge, name)) in [
            (Edge::Top, "top"),
            (Edge::Right, "right"),
            (Edge::Bottom, "bottom"),
            (Edge::Left, "left"),
        ]
        .into_iter()
        .enumerate()
        {
            let on = crate::props::anchored(r, name);
            // --dev: at the bottom edge, beside the desktop's own bar.
            let on = match name {
                "top" if self.dev => false,
                "bottom" if self.dev => on || crate::props::anchored(r, "top"),
                _ => on,
            };
            window.set_anchor(edge, on);
            window.set_margin(edge, margin[i] as i32);
        }
        let exclusive = if self.dev { None } else { f32_of(r, "exclusive") };
        window.set_exclusive_zone(exclusive.map_or(0, |e| e as i32));
        window.set_keyboard_mode(match str_of(r, "keyboard") {
            Some("exclusive") => KeyboardMode::Exclusive,
            _ if self.wants_keyboard(slot, r) => KeyboardMode::OnDemand,
            _ => KeyboardMode::None,
        });
    }

    #[cfg(not(target_os = "linux"))]
    fn place_surface(&self, _slot: usize, window: &gtk::Window, r: &Retained) {
        window.set_default_size(
            f32_of(r, "width").unwrap_or(800.0).max(1.0) as i32,
            f32_of(r, "height").unwrap_or(32.0).max(1.0) as i32,
        );
    }

    /// A surface takes the keyboard on demand when it can be dismissed, says
    /// so, or holds a text field.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn wants_keyboard(&self, slot: usize, r: &Retained) -> bool {
        if r.props.contains_key("on_dismiss") || str_of(r, "keyboard") == Some("on-demand") {
            return true;
        }
        let tree = &self.trees[slot];
        let mut stack: Vec<NodeId> = r.children.to_vec();
        while let Some(id) = stack.pop() {
            let Some(n) = tree.get(id) else { continue };
            if n.kind == styled::INPUT || n.kind == rich::TEXTAREA {
                return true;
            }
            stack.extend(n.children.iter().copied());
        }
        false
    }
}

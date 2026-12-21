//! Drag out (docs/adr/0023): a `Box drag={paths}` pressed and moved past the
//! threshold starts a drag of those files, offered as `text/uri-list` (a
//! `gdk::FileList`) and as plain text, one path per line, like the GPUI
//! renderer's `drag_out`. A release before the threshold is still a click.
//!
//! While the drag lasts, a shell surface takes no input, so the drop lands
//! on the window below and not on the surface (an overlay covers the whole
//! output); `surfaces` puts its input region back when the drag ends.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib};
use serde_json::{Value, json};
use tessela_host::Slot;
use tessela_view::styled;

use crate::events::{Live, send};

/// How far, in pixels, the pointer goes before a press is a drag (GPUI's).
const THRESHOLD: i32 = 6;

thread_local! {
    /// The surface a drag is leaving, if one is.
    static DRAGGING: RefCell<Option<gdk::Surface>> = const { RefCell::new(None) };
}

/// Whether a drag is leaving `surface` now: it takes no input meanwhile.
pub(crate) fn dragging(surface: &gdk::Surface) -> bool {
    DRAGGING.with(|d| d.borrow().as_ref() == Some(surface))
}

/// Lets a box be dragged out when its props have `drag`.
pub(crate) fn attach(w: &impl IsA<gtk::Widget>, ui: &Slot, live: &Live) {
    if let Some(s) = gtk::Settings::default()
        && s.gtk_dnd_drag_threshold() != THRESHOLD
    {
        s.set_gtk_dnd_drag_threshold(THRESHOLD);
    }
    let src = gtk::DragSource::new();
    src.set_actions(gdk::DragAction::COPY);
    {
        let live = live.clone();
        src.connect_prepare(move |_, _, _| {
            let paths = live.borrow().get("drag").and_then(styled::paths)?;
            Some(content(&paths))
        });
    }
    let dropped = Rc::new(Cell::new(false));
    {
        let (ui, live, dropped) = (ui.clone(), live.clone(), dropped.clone());
        src.connect_drag_begin(move |src, _| {
            dropped.set(true);
            if let Some((window, surface)) = shell_surface(src) {
                surface.set_input_region(Some(&cairo::Region::create()));
                DRAGGING.with(|d| *d.borrow_mut() = Some(surface));
                // `surfaces` keeps the region empty, frame after frame.
                window.queue_draw();
            }
            send(&ui, &live, "on_drag_start", Value::Null);
        });
    }
    {
        let dropped = dropped.clone();
        src.connect_drag_cancel(move |_, _, _| {
            dropped.set(false);
            false
        });
    }
    {
        let (ui, live) = (ui.clone(), live.clone());
        src.connect_drag_end(move |src, _, _| {
            DRAGGING.with(|d| d.borrow_mut().take());
            if let Some((window, _)) = shell_surface(src) {
                // Its next frame sets its input region again.
                window.queue_draw();
            }
            send(&ui, &live, "on_drag_end", json!({ "dropped": dropped.get() }));
        });
    }
    w.as_ref().add_controller(src);
}

/// The undecorated window (a shell surface) the drag starts in. A `Window`
/// keeps its input region: GTK manages it for its decorations.
fn shell_surface(src: &gtk::DragSource) -> Option<(gtk::Window, gdk::Surface)> {
    let window = src.widget()?.root()?.downcast::<gtk::Window>().ok()?;
    if window.is_decorated() {
        return None;
    }
    let surface = window.surface()?;
    Some((window, surface))
}

/// The files, and the same as text.
fn content(paths: &[String]) -> gdk::ContentProvider {
    let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
    let text = glib::Bytes::from_owned(paths.join("\n").into_bytes());
    gdk::ContentProvider::new_union(&[
        gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()),
        gdk::ContentProvider::for_bytes("text/plain;charset=utf-8", &text),
        gdk::ContentProvider::for_bytes("text/plain", &text),
    ])
}

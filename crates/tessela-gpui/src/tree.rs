//! `Tree`, drawn: the rows of [`tessela_view::tree`] in a `uniform_list`, so
//! only the rows in view are laid out (docs/adr/0026). What is open and the
//! cursor live here, across frames; the guest hears of each change.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, FocusHandle, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, ScrollStrategy, SharedString, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use serde_json::Value;
use tessela_host::UiEvent;
use tessela_view::tree::{Effect, Key, Row, TreeState};
use tessela_view::{Handler, NodeId};

/// The height of a row, in body sizes.
const ROW: f32 = 24. / 13.;
/// The indent of each level, in body sizes.
const INDENT: f32 = 12. / 13.;

pub(crate) struct State {
    tree: TreeState,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The cursor moved by a key: scroll it into view on the next frame.
    follow: bool,
}

pub(crate) type Trees = Rc<RefCell<HashMap<(usize, NodeId), Rc<RefCell<State>>>>>;

pub(crate) struct Palette {
    pub text: Hsla,
    pub muted: Hsla,
    /// The row of the cursor.
    pub selected: Hsla,
    pub on_selected: Hsla,
    pub hover: Hsla,
}

pub(crate) struct Props {
    pub key: (usize, NodeId),
    pub element_id: ElementId,
    pub items: Value,
    pub selected: Option<String>,
    pub size: f32,
    pub icon_font: Option<SharedString>,
    pub autofocus: bool,
    pub palette: Palette,
    pub on_toggle: Option<Handler>,
    pub on_select: Option<Handler>,
    pub on_open: Option<Handler>,
    pub send: Rc<dyn Fn(UiEvent)>,
}

/// Where the effects go: each to its handler, if the guest gave one.
#[derive(Clone)]
struct Guest {
    on_toggle: Option<Handler>,
    on_select: Option<Handler>,
    on_open: Option<Handler>,
    send: Rc<dyn Fn(UiEvent)>,
}

impl Guest {
    fn tell(&self, effects: Vec<Effect>) {
        for e in effects {
            let (prop, payload) = e.event();
            let h = match prop {
                "on_toggle" => &self.on_toggle,
                "on_select" => &self.on_select,
                _ => &self.on_open,
            };
            if let Some(h) = h {
                (self.send)(UiEvent::new(h.clone(), payload));
            }
        }
    }
}

fn now(cx: &App) -> Instant {
    cx.background_executor().now()
}

pub(crate) fn tree(trees: &Trees, p: Props, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = trees
        .borrow_mut()
        .entry(p.key)
        .or_insert_with(|| {
            let focus = cx.focus_handle();
            if p.autofocus {
                let focus = focus.clone();
                window.defer(cx, move |window, cx| window.focus(&focus, cx));
            }
            Rc::new(RefCell::new(State {
                tree: TreeState::default(),
                focus,
                scroll: UniformListScrollHandle::new(),
                follow: true,
            }))
        })
        .clone();
    let (rows, focus, scroll, cursor) = {
        let mut s = state.borrow_mut();
        let before = s.tree.cursor.clone();
        s.tree.reconcile(&p.items, p.selected.as_deref());
        if s.tree.cursor != before {
            s.follow = true;
        }
        let rows = s.tree.rows();
        let cursor = s.tree.cursor_row();
        if std::mem::take(&mut s.follow)
            && let Some(c) = cursor
        {
            s.scroll.scroll_to_item(c, ScrollStrategy::Nearest);
        }
        (rows, s.focus.clone(), s.scroll.clone(), cursor)
    };
    let guest = Guest {
        on_toggle: p.on_toggle,
        on_select: p.on_select,
        on_open: p.on_open,
        send: p.send,
    };
    let size = p.size;
    let row_h = size * ROW;
    let focused = focus.is_focused(window);
    let look = Rc::new(Look {
        size,
        row_h,
        icon_font: p.icon_font,
        palette: p.palette,
        focused,
    });
    let (keys_state, keys_guest) = (state.clone(), guest.clone());
    let list_id = ElementId::NamedChild(std::sync::Arc::new(p.element_id.clone()), "rows".into());
    let count = rows.len();
    div()
        .id(p.element_id)
        .track_focus(&focus)
        .flex()
        .flex_col()
        .flex_grow(1.0)
        .w_full()
        .min_h(px(row_h))
        .text_size(px(size))
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            let ks = &e.keystroke;
            let m = ks.modifiers;
            if m.control || m.platform || m.alt || m.function {
                return;
            }
            let Some(key) = Key::parse(&ks.key, ks.key_char.as_deref()) else {
                return;
            };
            let effects = {
                let mut s = keys_state.borrow_mut();
                let view = s.scroll.0.borrow().base_handle.bounds().size.height;
                let page = (f32::from(view) / row_h) as usize;
                let effects = s.tree.key(key, page.saturating_sub(1), now(cx));
                if effects.is_some() {
                    s.follow = true;
                }
                effects
            };
            let Some(effects) = effects else { return };
            cx.stop_propagation();
            keys_guest.tell(effects);
            window.refresh();
        })
        .child(
            uniform_list(list_id, count, move |range, _, _| {
                range
                    .map(|i| row(&rows[i], i, cursor == Some(i), &look, &state, &guest))
                    .collect::<Vec<_>>()
            })
            .track_scroll(&scroll)
            .flex_grow(1.0)
            .size_full(),
        )
        .into_any_element()
}

struct Look {
    size: f32,
    row_h: f32,
    icon_font: Option<SharedString>,
    palette: Palette,
    focused: bool,
}

fn row(
    row: &Row,
    i: usize,
    at_cursor: bool,
    look: &Look,
    state: &Rc<RefCell<State>>,
    guest: &Guest,
) -> AnyElement {
    let pal = &look.palette;
    let size = look.size;
    let chevron = div()
        .flex_none()
        .w(px(size))
        .flex()
        .justify_center()
        .text_color(pal.muted)
        .when(row.branch, |d| {
            d.child(if row.open { "▾" } else { "▸" })
        });
    let icon = row.icon.clone().map(|glyph| {
        div()
            .flex_none()
            .text_color(if at_cursor {
                pal.on_selected
            } else {
                pal.muted
            })
            .when_some(look.icon_font.clone(), |d, f| d.font_family(f))
            .child(glyph)
    });
    let detail = row.detail.clone().map(|d| {
        div()
            .flex_none()
            .text_size(px(size * 0.85))
            .text_color(if at_cursor {
                pal.on_selected
            } else {
                pal.muted
            })
            .child(d)
    });
    let (state, guest) = (state.clone(), guest.clone());
    let hover = pal.hover;
    div()
        .id(("tree-row", i))
        .h(px(look.row_h))
        .w_full()
        .flex()
        .items_center()
        .gap(px(size * 0.45))
        .pl(px(size * 0.45 + row.depth as f32 * size * INDENT))
        .pr(px(size * 0.45))
        .rounded(px(4.))
        .text_color(pal.text)
        .whitespace_nowrap()
        .when(at_cursor, |d| {
            let bg = if look.focused {
                pal.selected
            } else {
                pal.selected.opacity(0.5)
            };
            d.bg(bg).text_color(pal.on_selected)
        })
        .when(!at_cursor, |d| d.hover(move |s| s.bg(hover)))
        .child(chevron)
        .children(icon)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .child(row.label.clone()),
        )
        .children(detail)
        .on_click(move |e: &ClickEvent, window, cx| {
            let effects = {
                let mut s = state.borrow_mut();
                window.focus(&s.focus, cx);
                s.tree.click(i, e.click_count())
            };
            guest.tell(effects);
            window.refresh();
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Modifiers, MouseButton, Render, TestAppContext, VisualTestContext, point};
    use serde_json::json;

    use super::*;

    struct Bench {
        trees: Trees,
        items: Value,
        selected: Option<String>,
        sent: Rc<RefCell<Vec<Value>>>,
    }

    impl Render for Bench {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let white = gpui::white();
            let sent = self.sent.clone();
            let p = Props {
                key: (0, 1),
                element_id: "tree".into(),
                items: self.items.clone(),
                selected: self.selected.clone(),
                size: 13.,
                icon_font: None,
                autofocus: true,
                palette: Palette {
                    text: white,
                    muted: white,
                    selected: white,
                    on_selected: white,
                    hover: white,
                },
                on_toggle: Some(Handler::Fn(1)),
                on_select: Some(Handler::Fn(2)),
                on_open: Some(Handler::Fn(3)),
                send: Rc::new(move |e: UiEvent| {
                    let Handler::Fn(n) = e.handler else { return };
                    sent.borrow_mut().push(json!([n, e.payload]));
                }),
            };
            div().size_full().child(tree(&self.trees, p, window, cx))
        }
    }

    fn bench(
        cx: &mut TestAppContext,
        items: Value,
    ) -> (gpui::Entity<Bench>, &mut VisualTestContext) {
        let (bench, cx) = cx.add_window_view(|_, _| Bench {
            trees: Rc::default(),
            items,
            selected: None,
            sent: Rc::default(),
        });
        cx.run_until_parked();
        (bench, cx)
    }

    fn sent(bench: &gpui::Entity<Bench>, cx: &mut VisualTestContext) -> Vec<Value> {
        bench.read_with(cx, |b, _| b.sent.borrow_mut().drain(..).collect())
    }

    fn shown(bench: &gpui::Entity<Bench>, cx: &mut VisualTestContext) -> Vec<String> {
        bench.read_with(cx, |b, _| {
            let t = b.trees.borrow();
            let mut s = t[&(0, 1)].borrow_mut();
            s.tree.rows().iter().map(|r| r.id.clone()).collect()
        })
    }

    fn sample() -> Value {
        json!([
            { "id": "src", "label": "src", "children": [
                { "id": "lib", "label": "lib.rs" },
            ]},
            { "id": "readme", "label": "README.md" },
        ])
    }

    #[gpui::test]
    fn keys_move_open_and_tell_the_guest(cx: &mut TestAppContext) {
        let (bench, cx) = bench(cx, sample());
        cx.simulate_keystrokes("down right down enter");
        assert_eq!(
            sent(&bench, cx),
            [
                json!([2, { "id": "src" }]),
                json!([1, { "id": "src", "open": true }]),
                json!([2, { "id": "lib" }]),
                json!([3, { "id": "lib" }]),
            ]
        );
        assert_eq!(shown(&bench, cx), ["src", "lib", "readme"]);
        cx.simulate_keystrokes("left left");
        assert_eq!(shown(&bench, cx), ["src", "readme"]);
        cx.simulate_keystrokes("r");
        assert_eq!(
            sent(&bench, cx).last(),
            Some(&json!([2, { "id": "readme" }]))
        );
    }

    #[gpui::test]
    fn a_click_selects_and_opens_a_branch(cx: &mut TestAppContext) {
        let (bench, cx) = bench(cx, sample());
        let first = point(px(40.), px(10.));
        cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(shown(&bench, cx), ["src", "lib", "readme"]);
        assert_eq!(sent(&bench, cx).len(), 2);
        // The guest selects another and closes it.
        bench.update(cx, |b, cx| {
            b.items[0]["open"] = json!(false);
            b.selected = Some("readme".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(shown(&bench, cx), ["src", "readme"]);
        let cursor = bench.read_with(cx, |b, _| {
            b.trees.borrow()[&(0, 1)].borrow().tree.cursor.clone()
        });
        assert_eq!(cursor.as_deref(), Some("readme"));
    }

    #[gpui::test]
    fn only_the_rows_in_view_are_drawn(cx: &mut TestAppContext) {
        let many: Vec<_> = (0..5000)
            .map(|i| json!({ "id": i.to_string(), "label": format!("row {i}") }))
            .collect();
        let (bench, cx) = bench(cx, Value::Array(many));
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        let last = sent(&bench, cx);
        assert_eq!(last, [json!([2, { "id": "4999" }])]);
        let offset = bench.read_with(cx, |b, _| {
            b.trees.borrow()[&(0, 1)]
                .borrow()
                .scroll
                .0
                .borrow()
                .base_handle
                .offset()
        });
        assert!(offset.y < px(-1000.), "scrolled to the end: {offset:?}");
    }
}

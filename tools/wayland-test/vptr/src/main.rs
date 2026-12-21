//! A virtual pointer that stays: `move X Y` (absolute, in output pixels),
//! `down`, `up`, `click`, `scroll N` (wheel ticks, negative is up), one per
//! line on stdin. `down`, `up` and `click` take an optional button:
//! `left` (the default), `right` or `middle`.
use std::io::BufRead;
use std::time::Instant;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct S;
impl Dispatch<WlRegistry, GlobalListContents> for S {
    fn event(_: &mut S, _: &WlRegistry, _: <WlRegistry as wayland_client::Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<S>) {}
}
delegate_noop!(S: ignore WlSeat);
delegate_noop!(S: ZwlrVirtualPointerManagerV1);
delegate_noop!(S: ZwlrVirtualPointerV1);

fn main() {
    let a: Vec<u32> = std::env::args().skip(1).map(|s| s.parse().unwrap()).collect();
    let (w, h) = (a[0], a[1]);
    let conn = Connection::connect_to_env().unwrap();
    let (globals, mut q) = registry_queue_init::<S>(&conn).unwrap();
    let qh = q.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let mgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).unwrap();
    let p = mgr.create_virtual_pointer(Some(&seat), &qh, ());
    q.roundtrip(&mut S).unwrap();
    eprintln!("vptr ready");
    let t0 = Instant::now();
    let t = || t0.elapsed().as_millis() as u32;
    // BTN_LEFT, BTN_RIGHT, BTN_MIDDLE of linux/input-event-codes.h.
    let button = |b: Option<&&str>| match b.copied() {
        Some("right") => 0x111,
        Some("middle") => 0x112,
        _ => 0x110,
    };
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["move", x, y] => p.motion_absolute(t(), x.parse().unwrap(), y.parse().unwrap(), w, h),
            ["down", b @ ..] => p.button(t(), button(b.first()), ButtonState::Pressed),
            ["up", b @ ..] => p.button(t(), button(b.first()), ButtonState::Released),
            ["click", b @ ..] => {
                let b = button(b.first());
                p.button(t(), b, ButtonState::Pressed);
                p.frame();
                p.button(t(), b, ButtonState::Released);
            }
            ["scroll", n] => {
                let n: i32 = n.parse().unwrap();
                p.axis_source(AxisSource::Wheel);
                p.axis_discrete(t(), Axis::VerticalScroll, 15.0 * n as f64, n);
            }
            _ => { eprintln!("? {line}"); continue; }
        }
        p.frame();
        q.roundtrip(&mut S).unwrap();
    }
}

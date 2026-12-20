//! Touchpad pinches and resting fingers on Wayland, which winit does not
//! report: read from the compositor on a queue of our own, over winit's
//! connection.

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_pointer::WlPointer, wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{Event, ZwpPointerGesturePinchV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

#[derive(Clone, Copy, Debug)]
pub enum Pinch {
    Begin,
    /// Scale since the last event, and movement in logical pixels.
    Move { zoom: f64, dx: f64, dy: f64 },
    End,
    /// One or two fingers rest on the touchpad, as to stop what moves.
    Hold,
}

struct State {
    tell: Box<dyn Fn(Pinch) + Send>,
    gestures: ZwpPointerGesturesV1,
    pinch: Option<(WlPointer, ZwpPointerGesturePinchV1, Option<ZwpPointerGestureHoldV1>)>,
    scale: f64,
}

/// Report pinches from now on. Does nothing where there are none.
pub fn listen(display: &impl HasDisplayHandle, tell: Box<dyn Fn(Pinch) + Send>) {
    let Ok(RawDisplayHandle::Wayland(h)) = display.display_handle().map(|h| h.as_raw()) else { return };
    // SAFETY: winit's connection lives as long as the event loop, and the
    // program ends with it.
    let backend = unsafe { wayland_backend::client::Backend::from_foreign_display(h.display.as_ptr().cast()) };
    let _ = std::thread::Builder::new().name("pinch".into()).spawn(move || {
        let conn = Connection::from_backend(backend);
        let Ok((globals, mut queue)) = registry_queue_init::<State>(&conn) else { return };
        let qh = queue.handle();
        let Ok(gestures) = globals.bind::<ZwpPointerGesturesV1, _, _>(&qh, 1..=3, ()) else { return };
        let Ok(_seat) = globals.bind::<WlSeat, _, _>(&qh, 1..=5, ()) else { return };
        let mut state = State { tell, gestures, pinch: None, scale: 1.0 };
        while queue.blocking_dispatch(&mut state).is_ok() {}
    });
}

impl Dispatch<WlSeat, ()> for State {
    fn event(s: &mut State, seat: &WlSeat, e: wayland_client::protocol::wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<State>) {
        use wayland_client::protocol::wl_seat::{Capability, Event};
        if let Event::Capabilities { capabilities: WEnum::Value(c) } = e {
            if !c.contains(Capability::Pointer) {
                s.pinch = None;
            } else if s.pinch.is_none() {
                let p = seat.get_pointer(qh, ());
                let g = s.gestures.get_pinch_gesture(&p, qh, ());
                // Older compositors have no holds.
                let hold = (s.gestures.version() >= 3).then(|| s.gestures.get_hold_gesture(&p, qh, ()));
                s.pinch = Some((p, g, hold));
            }
        }
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for State {
    fn event(s: &mut State, _: &ZwpPointerGesturePinchV1, e: Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        match e {
            Event::Begin { .. } => {
                s.scale = 1.0;
                (s.tell)(Pinch::Begin);
            }
            Event::Update { dx, dy, scale, .. } if scale > 0.0 => {
                let zoom = scale / s.scale;
                s.scale = scale;
                (s.tell)(Pinch::Move { zoom, dx, dy });
            }
            Event::End { .. } => (s.tell)(Pinch::End),
            _ => {}
        }
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for State {
    fn event(s: &mut State, _: &ZwpPointerGestureHoldV1, e: zwp_pointer_gesture_hold_v1::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        // As GTK 4 does. With more fingers it is for the desktop.
        if let zwp_pointer_gesture_hold_v1::Event::Begin { fingers: 1 | 2, .. } = e {
            (s.tell)(Pinch::Hold);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut State, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<State>) {}
}

delegate_noop!(State: ignore WlPointer);
delegate_noop!(State: ZwpPointerGesturesV1);

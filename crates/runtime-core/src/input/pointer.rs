//! The computer's one pointer: what a pointer or wheel event at the host means.
//!
//! A host reports where the pointer is on a screen of a given size, or how far
//! it moved, with a snapshot of its buttons (`shared::host_input_wire`). This
//! module moves the absolute pointer `/dev/input/event1`, presses its buttons,
//! and makes the packets of `/dev/input/mice` from the same motion, as Linux's
//! `mousedev` does.

extern crate alloc;

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::Ordering;

use wasm_posix_shared::host_input_wire as wire;
use wasm_posix_shared::input::*;

/// PS/2 counts per framebuffer pixel. At Doom's default sensitivity, four make
/// locked motion turn the view about as far as a visible cursor would travel
/// over its 90 degrees.
const COUNTS_PER_FRAMEBUFFER_PIXEL: f64 = 4.0;

/// The buttons of a snapshot, by their `host_input_wire` flag, which is also
/// their bit in a PS/2 packet.
const BUTTONS: [(u32, u16); 3] = [
    (wire::BUTTON_LEFT, BTN_LEFT),
    (wire::BUTTON_RIGHT, BTN_RIGHT),
    (wire::BUTTON_MIDDLE, BTN_MIDDLE),
];

/// What the pointer sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A record of `/dev/input/event1`.
    Event { ev_type: u16, code: u16, value: i32 },
    /// Everything since the last one happened at once (`SYN_REPORT`).
    Report,
    /// A packet of `/dev/input/mice`: right, up, buttons.
    Mouse { dx: i32, dy: i32, buttons: u32 },
}

/// The device's side of an event.
#[derive(Debug, Clone, Copy)]
pub struct Devices {
    /// The buttons the guest holds down.
    pub buttons: u32,
    /// The range of the absolute axes.
    pub range: (u32, u32),
    /// The size of `/dev/fb0`'s screen if a program draws on it.
    pub framebuffer: Option<(u32, u32)>,
    /// A program has `/dev/input/mice` open.
    pub mouse_open: bool,
}

#[derive(Default)]
struct Pointer {
    /// Where the pointer is, in pixels of the screen last reported.
    at: (f64, f64),
    /// A press on the screen started a gesture that has not ended. Only then
    /// may a snapshot introduce presses: moving onto the screen with a button
    /// held is not a click there.
    gesture: bool,
    /// Where a reader of the PS/2 stream has moved its cursor to. It can only
    /// start from the middle of the screen.
    mouse_at: Option<(i64, i64)>,
    /// Counts of relative motion too small to send yet.
    rest: (f64, f64),
}

fn round(value: f64) -> i64 {
    // `as` truncates towards zero.
    (value + if value < 0.0 { -0.5 } else { 0.5 }) as i64
}

/// A pixel in the device's range, rounded up so that a reader that divides
/// back with integers gets the pixel again.
fn axis_value(pixel: f64, extent: f64, range: u32) -> i32 {
    let last = extent as i64 - 1;
    if last < 1 {
        return 0;
    }
    let pixel = round(pixel).clamp(0, last);
    ((pixel * (i64::from(range) - 1) + last - 1) / last) as i32
}

impl Pointer {
    fn motion(&mut self, record: &wire::Record, devices: Devices) -> Vec<Signal> {
        let mut out = Vec::new();
        let [x, y, width, height] = record.numbers().map(f64::from);
        let snapshot = record.flags & (wire::BUTTON_LEFT | wire::BUTTON_RIGHT | wire::BUTTON_MIDDLE);
        if record.flags & wire::POINTER_OUTSIDE != 0 {
            // Only a release can matter there.
            self.buttons(devices.buttons & snapshot, devices, &mut out);
            return out;
        }
        if ![x, y].iter().all(|value| value.is_finite()) || !(width >= 1.0 && height >= 1.0) {
            return out;
        }
        if record.flags & wire::POINTER_RELATIVE != 0 {
            self.at.0 = (self.at.0 + x).clamp(0.0, width - 1.0);
            self.at.1 = (self.at.1 + y).clamp(0.0, height - 1.0);
            let (right, down) = match devices.framebuffer {
                Some((columns, rows)) => (
                    x * f64::from(columns) / width * COUNTS_PER_FRAMEBUFFER_PIXEL,
                    y * f64::from(rows) / height * COUNTS_PER_FRAMEBUFFER_PIXEL,
                ),
                None => (x, y),
            };
            self.rest = (self.rest.0 + right, self.rest.1 + down);
            let counts = (self.rest.0 as i64, self.rest.1 as i64);
            self.rest = (self.rest.0 - counts.0 as f64, self.rest.1 - counts.1 as f64);
            let to = (round(self.at.0), round(self.at.1));
            self.mouse_at = devices.mouse_open.then_some(to);
            mouse_motion(counts, devices, &mut out);
        } else {
            self.at = (x.clamp(0.0, width - 1.0), y.clamp(0.0, height - 1.0));
            let to = (round(self.at.0), round(self.at.1));
            let from = self.mouse_at.unwrap_or((width as i64 / 2, height as i64 / 2));
            self.mouse_at = devices.mouse_open.then_some(to);
            mouse_motion((to.0 - from.0, to.1 - from.1), devices, &mut out);
        }
        // The position, then the buttons: a reader takes motion at the report,
        // so its cursor is in place when the press arrives.
        for (code, value) in [
            (ABS_X, axis_value(self.at.0, width, devices.range.0)),
            (ABS_Y, axis_value(self.at.1, height, devices.range.1)),
        ] {
            out.push(Signal::Event { ev_type: EV_ABS, code, value });
        }
        out.push(Signal::Report);
        self.gesture |= record.flags & wire::POINTER_DOWN != 0;
        let next = if self.gesture { snapshot } else { devices.buttons & snapshot };
        self.gesture &= record.flags & wire::POINTER_ANY_BUTTON != 0;
        self.buttons(next, devices, &mut out);
        out
    }

    /// Hold down exactly `next`. A snapshot may end one press and begin
    /// another; the old gesture ends first.
    fn buttons(&self, next: u32, devices: Devices, out: &mut Vec<Signal>) {
        let changed = devices.buttons ^ next;
        if changed == 0 {
            return;
        }
        for value in [0, 1] {
            for (flag, code) in BUTTONS {
                if changed & flag != 0 && (next & flag != 0) == (value == 1) {
                    out.push(Signal::Event { ev_type: EV_KEY, code, value });
                }
            }
        }
        out.push(Signal::Report);
        if devices.mouse_open {
            out.push(Signal::Mouse { dx: 0, dy: 0, buttons: next });
        }
    }

    fn lost(&mut self, devices: Devices) -> Vec<Signal> {
        let mut out = Vec::new();
        self.gesture = false;
        self.buttons(0, devices, &mut out);
        out
    }
}

/// A PS/2 packet holds a signed byte each way, so a long way takes several.
fn mouse_motion((mut right, mut down): (i64, i64), devices: Devices, out: &mut Vec<Signal>) {
    if !devices.mouse_open {
        return;
    }
    while (right, down) != (0, 0) {
        let dx = right.clamp(i8::MIN.into(), i8::MAX.into());
        let dy = (-down).clamp(i8::MIN.into(), i8::MAX.into());
        out.push(Signal::Mouse { dx: dx as i32, dy: dy as i32, buttons: devices.buttons });
        right -= dx;
        down += dy;
    }
}

/// The wheel detents of one event. A mouse reports about 120 pixels or three
/// lines for each, by browser. A touchpad reports less, which still counts as
/// one, or slow scrolling would do nothing.
fn wheel(record: &wire::Record) -> Vec<Signal> {
    let [across, down, ..] = record.numbers();
    let unit = if record.flags & wire::WHEEL_LINES != 0 { 3.0 } else { 120.0 };
    let detents = |delta: f32| match (delta / unit) as i32 {
        0 if delta > 0.0 => 1,
        0 if delta < 0.0 => -1,
        detents => detents,
    };
    let mut out = Vec::new();
    for (code, value) in [(REL_WHEEL, detents(down).saturating_neg()), (REL_HWHEEL, detents(across))] {
        if value != 0 {
            out.push(Signal::Event { ev_type: EV_REL, code, value });
        }
    }
    if !out.is_empty() {
        out.push(Signal::Report);
    }
    out
}

struct GlobalPointer(UnsafeCell<Pointer>);
// SAFETY: the kernel is entered by one caller at a time.
unsafe impl Sync for GlobalPointer {}
static POINTER: GlobalPointer = GlobalPointer(UnsafeCell::new(Pointer {
    at: (0.0, 0.0),
    gesture: false,
    mouse_at: None,
    rest: (0.0, 0.0),
}));

/// The next program to open `/dev/input/mice` puts its cursor in the middle.
pub fn forget_mouse() {
    // SAFETY: see `GlobalPointer`.
    let pointer = unsafe { &mut *POINTER.0.get() };
    pointer.mouse_at = None;
    pointer.rest = (0.0, 0.0);
}

/// Take one record. Returns false if it is not one of the pointer's.
pub(super) fn report(record: &wire::Record, tv_sec: i64, tv_usec: i32) -> bool {
    // SAFETY: see `GlobalPointer`.
    let pointer = unsafe { &mut *POINTER.0.get() };
    let pressed = super::pressed_keys(1);
    let framebuffer = crate::framebuffer::geometry();
    let devices = Devices {
        buttons: BUTTONS.iter().filter(|(_, code)| pressed.contains(code)).map(|(flag, _)| flag).sum(),
        range: super::pointer_range(),
        framebuffer: (crate::process_table::FB0_OWNER.load(Ordering::SeqCst) != -1)
            .then_some((framebuffer.width, framebuffer.height)),
        mouse_open: crate::mouse::MICE_OWNER.load(Ordering::SeqCst) != -1,
    };
    let signals = match record.kind {
        wire::KIND_POINTER => pointer.motion(record, devices),
        wire::KIND_POINTER_LOST => pointer.lost(devices),
        wire::KIND_WHEEL => wheel(record),
        _ => return false,
    };
    for signal in signals {
        match signal {
            Signal::Event { ev_type, code, value } => {
                super::dispatch::push_event(1, ev_type, code, value, tv_sec, tv_usec);
            }
            Signal::Report => {
                super::dispatch::push_event(1, EV_SYN, SYN_REPORT, 0, tv_sec, tv_usec);
            }
            Signal::Mouse { dx, dy, buttons } => crate::mouse::inject_event(dx, dy, buttons),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = wire::BUTTON_LEFT;
    const RIGHT: u32 = wire::BUTTON_RIGHT;
    const DOWN: u32 = wire::POINTER_DOWN;
    const RELATIVE: u32 = wire::POINTER_RELATIVE;
    const ANY: u32 = wire::POINTER_ANY_BUTTON;

    fn devices() -> Devices {
        Devices { buttons: 0, range: (0x10000, 0x10000), framebuffer: None, mouse_open: true }
    }

    /// A pointer on a 960 x 540 screen, with the buttons the guest holds.
    struct Screen {
        pointer: Pointer,
        devices: Devices,
    }

    impl Screen {
        fn new() -> Self {
            Self { pointer: Pointer::default(), devices: devices() }
        }

        fn event(&mut self, flags: u32, x: f32, y: f32) -> Vec<Signal> {
            self.on(flags, x, y, 960.0, 540.0)
        }

        fn on(&mut self, flags: u32, x: f32, y: f32, width: f32, height: f32) -> Vec<Signal> {
            let record = wire::Record::of_numbers(wire::KIND_POINTER, flags, [x, y, width, height]);
            let out = self.pointer.motion(&record, self.devices);
            for (flag, button) in BUTTONS {
                for signal in &out {
                    match signal {
                        Signal::Event { ev_type: EV_KEY, code, value } if *code == button => {
                            self.devices.buttons &= !flag;
                            self.devices.buttons |= *value as u32 * flag;
                        }
                        _ => {}
                    }
                }
            }
            out
        }
    }

    fn keys(signals: &[Signal]) -> Vec<(u16, i32)> {
        signals.iter().filter_map(|signal| match signal {
            Signal::Event { ev_type: EV_KEY, code, value } => Some((*code, *value)),
            _ => None,
        }).collect()
    }

    fn position(signals: &[Signal]) -> Vec<i32> {
        signals.iter().filter_map(|signal| match signal {
            Signal::Event { ev_type: EV_ABS, value, .. } => Some(*value),
            _ => None,
        }).collect()
    }

    /// The motion of every packet, added up.
    fn moved(signals: &[Signal]) -> (i32, i32) {
        signals.iter().fold((0, 0), |sum, signal| match signal {
            Signal::Mouse { dx, dy, .. } => {
                assert!((-128..=127).contains(dx) && (-128..=127).contains(dy));
                (sum.0 + dx, sum.1 + dy)
            }
            _ => sum,
        })
    }

    #[test]
    fn a_position_comes_before_its_button() {
        let mut screen = Screen::new();
        screen.devices.mouse_open = false;
        assert_eq!(screen.event(DOWN | ANY | RIGHT, 959.0, 0.0), [
            Signal::Event { ev_type: EV_ABS, code: ABS_X, value: 65535 },
            Signal::Event { ev_type: EV_ABS, code: ABS_Y, value: 0 },
            Signal::Report,
            Signal::Event { ev_type: EV_KEY, code: BTN_RIGHT, value: 1 },
            Signal::Report,
        ]);
    }

    #[test]
    fn every_pixel_survives_the_device_range() {
        for extent in [2_i64, 640, 1366, 1920, 3840] {
            for pixel in 0..extent {
                let value = i64::from(axis_value(pixel as f64, extent as f64, 0x10000));
                assert_eq!(value * (extent - 1) / 0xffff, pixel, "{extent}");
            }
        }
        assert_eq!(axis_value(0.0, 1.0, 0x10000), 0);
        assert_eq!(axis_value(-4.0, 100.0, 0x10000), 0);
        assert_eq!(axis_value(400.0, 100.0, 0x10000), 0xffff);
    }

    #[test]
    fn a_position_that_is_no_number_is_ignored() {
        let mut screen = Screen::new();
        assert_eq!(screen.event(DOWN | LEFT | ANY, f32::NAN, f32::INFINITY), []);
        assert_eq!(screen.on(0, 1.0, 1.0, 0.0, 0.0), []);
    }

    #[test]
    fn overlapping_buttons_follow_the_snapshot() {
        let mut screen = Screen::new();
        assert_eq!(keys(&screen.event(DOWN | ANY | LEFT, 1.0, 1.0)), [(BTN_LEFT, 1)]);
        assert_eq!(keys(&screen.event(ANY | LEFT | RIGHT, 1.0, 1.0)), [(BTN_RIGHT, 1)]);
        assert_eq!(keys(&screen.event(ANY | RIGHT, 1.0, 1.0)), [(BTN_LEFT, 0)]);
        // One snapshot ends a press and begins another.
        assert_eq!(keys(&screen.event(ANY | LEFT, 1.0, 1.0)), [(BTN_RIGHT, 0), (BTN_LEFT, 1)]);
        assert_eq!(keys(&screen.event(0, 1.0, 1.0)), [(BTN_LEFT, 0)]);
    }

    #[test]
    fn only_a_press_on_the_screen_starts_a_gesture() {
        let mut screen = Screen::new();
        assert_eq!(keys(&screen.event(ANY | LEFT, 1.0, 1.0)), []);
        // A side button the device does not have still starts one.
        assert_eq!(keys(&screen.event(DOWN | ANY, 1.0, 1.0)), []);
        assert_eq!(keys(&screen.event(ANY | LEFT, 1.0, 1.0)), [(BTN_LEFT, 1)]);
        assert_eq!(keys(&screen.event(0, 1.0, 1.0)), [(BTN_LEFT, 0)]);
        assert_eq!(keys(&screen.event(ANY | LEFT, 1.0, 1.0)), []);
    }

    #[test]
    fn a_release_outside_the_screen_counts_and_nothing_else_does() {
        let mut screen = Screen::new();
        screen.event(DOWN | ANY | LEFT, 5.0, 5.0);
        let outside = wire::POINTER_OUTSIDE;
        assert_eq!(screen.event(outside | ANY | LEFT | RIGHT, 900.0, 5.0), []);
        let out = screen.event(outside, 900.0, 5.0);
        assert_eq!(keys(&out), [(BTN_LEFT, 0)]);
        assert_eq!((position(&out), moved(&out)), (alloc::vec![], (0, 0)));
    }

    #[test]
    fn losing_the_pointer_releases_its_buttons() {
        let mut screen = Screen::new();
        screen.event(DOWN | ANY | LEFT, 5.0, 5.0);
        let out = screen.pointer.lost(screen.devices);
        assert_eq!(keys(&out), [(BTN_LEFT, 0)]);
        assert_eq!(out.last(), Some(&Signal::Mouse { dx: 0, dy: 0, buttons: 0 }));
        screen.devices.buttons = 0;
        assert_eq!(screen.pointer.lost(screen.devices), []);
        // What is still held belongs to no gesture.
        assert_eq!(keys(&screen.event(ANY | LEFT, 5.0, 5.0)), []);
    }

    #[test]
    fn a_mouse_reader_follows_from_the_middle_of_the_screen() {
        let mut screen = Screen::new();
        assert_eq!(moved(&screen.event(0, 0.0, 0.0)), (-480, 270));
        // Steps of less than a pixel add up to where the pointer is.
        let mut sum = (0, 0);
        for step in 1..=10 {
            let out = moved(&screen.event(0, step as f32 * 0.4, 0.0));
            sum = (sum.0 + out.0, sum.1 + out.1);
        }
        assert_eq!(sum, (4, 0));
        // Nobody reads: no packets, and the next reader starts over.
        screen.devices.mouse_open = false;
        assert_eq!(moved(&screen.event(0, 100.0, 100.0)), (0, 0));
        screen.devices.mouse_open = true;
        assert_eq!(moved(&screen.event(0, 480.0, 260.0)), (0, 10));
    }

    #[test]
    fn locked_motion_stops_at_the_edge_for_a_position_and_not_for_a_mouse() {
        let mut screen = Screen::new();
        screen.event(0, 950.0, 0.0);
        let out = screen.event(RELATIVE, 200.0, 0.0);
        assert_eq!((position(&out)[0], moved(&out)), (65535, (200, 0)));
        // The way back starts at the edge.
        let out = screen.event(RELATIVE, -0.5, 3.0);
        assert_eq!((screen.pointer.at.0, moved(&out)), (958.5, (0, -3)));
        assert_eq!(moved(&screen.event(RELATIVE, -0.5, 0.0)), (-1, 0));
    }

    #[test]
    fn locked_motion_over_a_framebuffer_is_scaled_to_its_pixels() {
        let mut screen = Screen::new();
        screen.devices.framebuffer = Some((640, 400));
        // 10 of 320 columns are 20 of 640, at four counts each.
        assert_eq!(moved(&screen.on(RELATIVE, 10.0, -5.0, 320.0, 200.0)), (80, 40));
        assert_eq!(moved(&screen.on(RELATIVE, 0.05, 0.0, 320.0, 200.0)), (0, 0));
        assert_eq!(moved(&screen.on(RELATIVE, 0.1, 0.0, 320.0, 200.0)), (1, 0));
    }

    #[test]
    fn a_wheel_notch_is_one_detent_in_every_unit() {
        let turn = |flags, across, down| {
            wheel(&wire::Record::of_numbers(wire::KIND_WHEEL, flags, [across, down, 0.0, 0.0]))
        };
        let detent = |code, value| {
            alloc::vec![Signal::Event { ev_type: EV_REL, code, value }, Signal::Report]
        };
        assert_eq!(turn(0, 0.0, 120.0), detent(REL_WHEEL, -1));
        assert_eq!(turn(0, 0.0, -360.0), detent(REL_WHEEL, 3));
        assert_eq!(turn(wire::WHEEL_LINES, 0.0, -3.0), detent(REL_WHEEL, 1));
        assert_eq!(turn(0, 0.0, 0.3), detent(REL_WHEEL, -1));
        assert_eq!(turn(0, 240.0, 0.0), detent(REL_HWHEEL, 2));
        assert_eq!(turn(0, 0.0, 0.0), []);
        assert_eq!(turn(0, f32::NAN, 0.0), []);
    }
}

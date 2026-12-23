// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: the GameCube controller adapter (`gcadapter/`), without the USB calls.
//!
//! A report has 37 bytes: `0x21`, then 9 for each of the four ports. Those are the type of the controller in the upper
//! half of the first byte, two bytes of buttons, and the axes: stick, C-stick (x and y each) and both triggers.

use cal3ds_common::host::{StopThread, StopToken};
use cal3ds_common::math::ParamPackage;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

/// Bits of `GcPad::buttons`.
pub mod gc_button {
    pub const LEFT: u16 = 0x0001;
    pub const RIGHT: u16 = 0x0002;
    pub const DOWN: u16 = 0x0004;
    pub const UP: u16 = 0x0008;
    pub const Z: u16 = 0x0010;
    pub const R: u16 = 0x0020;
    pub const L: u16 = 0x0040;
    pub const A: u16 = 0x0100;
    pub const B: u16 = 0x0200;
    pub const X: u16 = 0x0400;
    pub const Y: u16 = 0x0800;
    pub const START: u16 = 0x1000;
    /// Never in a report. In a binding: an axis acts as the button.
    pub const STICK: u16 = 0x2000;
}
use gc_button as b;

pub(super) const REPORT_SIZE: usize = 37;
const REPORT_TYPE: u8 = 0x21;

/// The buttons of the bits of both bytes, lowest bit first.
const REPORT_BUTTONS: [u16; 12] =
    [b::A, b::B, b::X, b::Y, b::LEFT, b::RIGHT, b::DOWN, b::UP, b::START, b::Z, b::R, b::L];

/// One controller in a 37-byte report of the GameCube adapter. The app gets the reports from USB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcPad {
    pub buttons: u16,
    pub stick: [u8; 2],
    pub c_stick: [u8; 2],
    pub triggers: [u8; 2],
}

/// `None` for a port without a controller, and for all four if this is no report of the adapter.
pub fn decode_gc_report(report: &[u8; 37]) -> [Option<GcPad>; 4] {
    std::array::from_fn(|port| {
        let (kind, pad) = decode_port(report, port);
        (report[0] == REPORT_TYPE && kind != 0).then_some(pad)
    })
}

/// The type is 0 for none, 1 for a controller with a cable, 2 for one without.
fn decode_port(report: &[u8; REPORT_SIZE], port: usize) -> (u8, GcPad) {
    let data = &report[1 + 9 * port..][..9];
    let bits = u16::from_le_bytes([data[1], data[2]]);
    let held = REPORT_BUTTONS.iter().enumerate().filter(|(bit, _)| bits & 1 << bit != 0);
    let pad = GcPad {
        buttons: held.map(|(_, button)| button).sum(),
        stick: [data[3], data[4]],
        c_stick: [data[5], data[6]],
        triggers: [data[7], data[8]],
    };
    (data[0] >> 4, pad)
}

/// Not measured yet.
const NO_ORIGIN: u8 = 255;

#[derive(Clone, Copy, Debug)]
struct Port {
    kind: u8,
    buttons: u16,
    /// How far each axis is from its origin.
    axes: [i16; 6],
    /// Where each axis was when the controller was plugged in: the middle is not at 128 on all of them.
    origin: [u8; 6],
}

impl Default for Port {
    fn default() -> Self {
        Self { kind: 0, buttons: 0, axes: [0; 6], origin: [NO_ORIGIN; 6] }
    }
}

/// The four ports as they are now.
#[derive(Clone, Copy, Debug, Default)]
pub struct GcPads([Port; 4]);

impl GcPads {
    fn connected(&self, port: u32) -> Option<&Port> {
        self.0.get(port as usize).filter(|port| port.kind != 0)
    }
    /// `None` if there is no controller.
    pub fn buttons(&self, port: u32) -> Option<u16> {
        self.connected(port).map(|port| port.buttons)
    }
    /// Stick x and y, C-stick x and y, left and right trigger, from -255 to 255.
    pub fn axis(&self, port: u32, axis: u32) -> Option<i16> {
        self.connected(port)?.axes.get(axis as usize).copied()
    }
    /// The controllers there are, for a list to choose from.
    pub fn devices(&self) -> Vec<ParamPackage> {
        let ports = (0..4).filter(|port| self.connected(*port).is_some());
        ports
            .map(|port| {
                let mut params = ParamPackage::default();
                params.set("class", "gcpad");
                params.set("display", format!("Gamecube Controller {}", port + 1));
                params.set("port", port.to_string());
                params
            })
            .collect()
    }

    fn update(&mut self, report: &[u8; REPORT_SIZE]) {
        for (index, port) in self.0.iter_mut().enumerate() {
            let (kind, pad) = decode_port(report, index);
            if port.kind != kind {
                *port = Port { kind, ..Port::default() };
            }
            if kind == 0 {
                continue;
            }
            port.buttons = pad.buttons;
            let values = [pad.stick, pad.c_stick, pad.triggers];
            for (i, &value) in values.as_flattened().iter().enumerate() {
                if port.origin[i] == NO_ORIGIN {
                    port.origin[i] = value;
                }
                port.axes[i] = i16::from(value) - i16::from(port.origin[i]);
            }
        }
    }
}

/// What the user did while a binding was asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GcInput {
    port: usize,
    /// 0 for none.
    button: u16,
    axis: Option<(u8, i16)>,
}

#[derive(Default)]
struct State {
    pads: GcPads,
    /// While a binding is asked for.
    inputs: Option<VecDeque<GcInput>>,
}

impl State {
    fn update(&mut self, report: &[u8; REPORT_SIZE]) {
        self.pads.update(report);
        let Some(inputs) = &mut self.inputs else { return };
        for (index, port) in self.pads.0.iter().enumerate().filter(|(_, port)| port.kind != 0) {
            // Of several buttons the last one in the report counts. It also goes with each axis, as in the C++.
            let button = REPORT_BUTTONS.iter().rfind(|button| port.buttons & **button != 0).copied().unwrap_or(0);
            if button != 0 {
                inputs.push_back(GcInput { port: index, button, axis: None });
            }
            // Far enough that it is meant.
            for (axis, &value) in (0..).zip(&port.axes).filter(|(_, value)| value.abs() > 50) {
                inputs.push_back(GcInput { port: index, button, axis: Some((axis, value)) });
            }
        }
    }
}

/// The adapter with its up to four controllers.
pub struct GcAdapter {
    state: Arc<Mutex<State>>,
    _thread: Option<StopThread>,
}

impl GcAdapter {
    /// Gets its reports from the caller, through [`Self::feed`]. For Android, where only the app may open USB devices.
    pub fn fed() -> Self {
        Self { state: Arc::default(), _thread: None }
    }
    /// Looks for the adapter once per second, with the libusb of the system. `None` if there is none.
    pub fn open_usb() -> Option<Self> {
        let usb = super::gc_usb::Usb::load()?;
        Some(Self::with_reader(move || usb.open()))
    }

    /// `open` finds the adapter. What it returns reads one report and gives the number of bytes it got, 0 for an error.
    fn with_reader<R>(open: impl FnMut() -> Option<R> + Send + 'static) -> Self
    where
        R: FnMut(&mut [u8; REPORT_SIZE]) -> usize,
    {
        let state = Arc::<Mutex<State>>::default();
        let shared = state.clone();
        let thread = StopThread::spawn("GcAdapter", move |stop| read_adapter(&stop, &shared, open));
        Self { state, _thread: Some(thread) }
    }

    /// One transfer from the adapter. `false` if it is no report, after which the pads stay as they were. The caller
    /// calls [`Self::disconnect`] after more than 20 of those in a row.
    pub fn feed(&self, transfer: &[u8]) -> bool {
        feed(&self.state, transfer)
    }
    /// The adapter was taken off.
    pub fn disconnect(&self) {
        self.state.lock().pads = GcPads::default();
    }
    pub fn pads(&self) -> GcPads {
        self.state.lock().pads
    }
}

fn feed(state: &Mutex<State>, transfer: &[u8]) -> bool {
    match transfer.try_into() {
        Ok(report) if transfer[0] == REPORT_TYPE => {
            state.lock().update(report);
            true
        }
        _ => {
            let kind = transfer.first().copied().unwrap_or(0);
            log::debug!("Error reading payload (size: {}, type: {kind:02x})", transfer.len());
            false
        }
    }
}

fn read_adapter<R>(stop: &StopToken, state: &Mutex<State>, mut open: impl FnMut() -> Option<R>)
where
    R: FnMut(&mut [u8; REPORT_SIZE]) -> usize,
{
    while !stop.is_stopped() {
        if let Some(mut read) = open() {
            log::info!("GC adapter is now connected");
            let mut errors = 0;
            let mut report = [0; REPORT_SIZE];
            while errors <= 20 && !stop.is_stopped() {
                let size = read(&mut report).min(REPORT_SIZE);
                errors = if feed(state, &report[..size]) { 0 } else { errors + 1 };
            }
            if errors > 20 {
                log::error!("GC adapter timeout, Is the adapter connected?");
            }
            state.lock().pads = GcPads::default();
        }
        stop.sleep(Duration::from_secs(1));
    }
}

/// What a binding is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcPollerKind {
    Button,
    Stick,
}

/// Collects what is pressed on the controllers, to bind it. One at a time: a second one takes the inputs of the first.
pub struct GcPoller {
    state: Arc<Mutex<State>>,
    kind: GcPollerKind,
    /// The first axis of a stick that is made of two triggers, with its port.
    first_axis: Option<(usize, u8)>,
}

impl GcPoller {
    pub fn new(adapter: &GcAdapter, kind: GcPollerKind) -> Self {
        adapter.state.lock().inputs = Some(VecDeque::new());
        Self { state: adapter.state.clone(), kind, first_axis: None }
    }

    /// The next binding, empty if there was no input.
    pub fn next_input(&mut self) -> ParamPackage {
        let mut state = self.state.lock();
        let inputs = state.inputs.get_or_insert_default();
        match self.kind {
            GcPollerKind::Button => next_button(inputs),
            GcPollerKind::Stick => next_stick(inputs, &mut self.first_axis),
        }
    }
}

impl Drop for GcPoller {
    fn drop(&mut self) {
        self.state.lock().inputs = None;
    }
}

fn gc_params(port: usize) -> ParamPackage {
    let mut params = ParamPackage::default();
    params.set("engine", "gcpad");
    params.set_int("port", port as i32);
    params
}

/// Everything up to the first axis goes into one binding, the later input over the earlier.
fn next_button(inputs: &mut VecDeque<GcInput>) -> ParamPackage {
    let mut params = ParamPackage::default();
    while let Some(input) = inputs.pop_front() {
        params.set("engine", "gcpad");
        params.set_int("port", input.port as i32);
        if input.button != 0 {
            params.set_int("button", input.button.into());
        }
        if let Some((axis, value)) = input.axis {
            params.set_int("axis", axis.into());
            params.set_int("button", b::STICK.into());
            params.set("threshold", "0.25");
            params.set("direction", if value > 0 { "+" } else { "-" });
            break;
        }
    }
    params
}

fn next_stick(inputs: &mut VecDeque<GcInput>, first_axis: &mut Option<(usize, u8)>) -> ParamPackage {
    while let Some(input) = inputs.pop_front() {
        if input.button != 0 {
            let mut params = gc_params(input.port);
            params.set_int("button", input.button.into());
            return params;
        }
        let Some((axis, _)) = input.axis else { continue };
        // A stick has two axes. For one of a stick we know the other; for a trigger we wait for the other one, which
        // must be on the same controller.
        let (x, y) = match (axis, *first_axis) {
            (0 | 1, _) => (0, 1),
            (2 | 3, _) => (2, 3),
            (_, None) => {
                *first_axis = Some((input.port, axis));
                continue;
            }
            (_, Some((port, first))) if port == input.port && first != axis => (first, axis),
            _ => continue,
        };
        *first_axis = None;
        let mut params = gc_params(input.port);
        params.set_int("axis_x", x.into());
        params.set_int("axis_y", y.into());
        return params;
    }
    ParamPackage::default()
}

/// The binding of a console button (its bit number in `cal3ds_api::host::button`) when a controller is mapped at once.
/// Without `button` where the controller has none for it.
pub fn gc_button_params(port: i32, button: usize) -> ParamPackage {
    const BUTTONS: [u16; 12] = [b::A, b::B, b::X, b::Y, b::UP, b::DOWN, b::LEFT, b::RIGHT, b::L, b::R, b::START, b::Z];
    let mut params = gc_params(0);
    params.set_int("port", port);
    if let Some(&button) = BUTTONS.get(button) {
        params.set_int("button", button.into());
    }
    params
}

/// The same for the circle pad or the C-stick.
pub fn gc_stick_params(port: i32, c_stick: bool) -> ParamPackage {
    let (x, y) = if c_stick { (2, 3) } else { (0, 1) };
    let mut params = gc_params(0);
    params.set_int("port", port);
    params.set_int("axis_x", x);
    params.set_int("axis_y", y);
    params
}

#[cfg(test)]
mod tests {
    use super::super::{ButtonBinding, Held, StickBinding};
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    const REST: [u8; 6] = [128, 127, 130, 125, 30, 28];

    fn report(ports: [(u8, [u8; 2], [u8; 6]); 4]) -> [u8; REPORT_SIZE] {
        let mut report = vec![0x21];
        for (kind, buttons, axes) in ports {
            report.push(kind << 4 | 4); // The lower half has other flags.
            report.extend(buttons);
            report.extend(axes);
        }
        report.try_into().unwrap()
    }
    const NONE: (u8, [u8; 2], [u8; 6]) = (0, [0xFF; 2], [9; 6]);

    #[test]
    fn report_bits() {
        let single = |b1, b2| decode_gc_report(&report([NONE, (1, [b1, b2], REST), NONE, NONE]))[1].unwrap().buttons;
        let first = [b::A, b::B, b::X, b::Y, b::LEFT, b::RIGHT, b::DOWN, b::UP];
        for (bit, button) in first.into_iter().enumerate() {
            assert_eq!(single(1 << bit, 0), button);
        }
        for (bit, button) in [b::START, b::Z, b::R, b::L].into_iter().enumerate() {
            assert_eq!(single(0, 1 << bit), button);
        }
        assert_eq!(single(0xFF, 0xFF), 0x1F7F);
    }

    #[test]
    fn report_ports() {
        let pad = |x| (2, [1, 0], [x, 2, 3, 4, 5, 6]);
        let mut data = report([pad(1), NONE, pad(7), NONE]);
        let expect = |x| Some(GcPad { buttons: b::A, stick: [x, 2], c_stick: [3, 4], triggers: [5, 6] });
        assert_eq!(decode_gc_report(&data), [expect(1), None, expect(7), None]);
        data[0] = 0;
        assert_eq!(decode_gc_report(&data), [None; 4]);
    }

    #[test]
    fn axes_count_from_where_they_were_first() {
        let adapter = GcAdapter::fed();
        let feed = |kind, axes| assert!(adapter.feed(&report([(kind, [0; 2], axes), NONE, NONE, NONE])));
        let axes = || (0..6).map(|axis| adapter.pads().axis(0, axis).unwrap()).collect::<Vec<_>>();
        feed(1, REST);
        assert_eq!(axes(), [0; 6]);
        feed(1, [228, 0, 130, 125, 255, 28]);
        assert_eq!(axes(), [100, -127, 0, 0, 225, 0]);
        feed(2, [228, 127, 130, 125, 30, 28]); // Another controller.
        assert_eq!(axes(), [0; 6]);
        feed(0, REST);
        assert_eq!((adapter.pads().axis(0, 0), adapter.pads().buttons(0)), (None, None));
        assert!(!adapter.feed(&[0x21; 36]) && !adapter.feed(&[0x20; 37]) && !adapter.feed(&[]));
    }

    fn pads(buttons: [u8; 2], axes: [u8; 6]) -> GcPads {
        let mut pads = GcPads::default();
        pads.update(&report([NONE, NONE, (1, [0; 2], [100; 6]), NONE]));
        pads.update(&report([NONE, NONE, (1, buttons, axes), NONE]));
        pads
    }

    #[test]
    fn button_bindings() {
        let pressed = |text: &str, pads: &GcPads| {
            ButtonBinding::from_params(&ParamPackage::parse(text)).is_pressed(&Held::new(), pads)
        };
        let now = pads([0b10, 0], [133, 132, 68, 67, 100, 100]); // 33 / 128 is over a quarter, 32 / 128 is not.
        assert!(pressed("engine:gcpad,port:2,button:512", &now));
        assert!(!pressed("engine:gcpad,port:2,button:256", &now));
        assert!(!pressed("engine:gcpad,port:1,button:512", &now));
        assert!(!pressed("engine:gcpad,port:-1,button:512", &now));
        for (axis, direction, expect) in
            [(0, '+', true), (0, '-', false), (1, '+', false), (2, '-', false), (3, '-', true), (3, '+', false)]
        {
            let text = format!("engine:gcpad,port:2,button:8192,axis:{axis},direction:{direction}");
            assert_eq!(pressed(&text, &now), expect, "{text}");
        }
        assert!(pressed("engine:gcpad,port:2,button:8192,axis:0", &now)); // Upwards by default.
        assert!(!pressed("engine:gcpad,port:2,button:8192,axis:9,direction:-", &now));
    }

    #[test]
    fn stick_bindings() {
        let stick = |text: &str, x, y| {
            let binding = StickBinding::from_params(&ParamPackage::parse(text));
            binding.position(&Held::new(), &pads([0; 2], [x, y, 100, 100, 100, 100]))
        };
        let near = |a: [f32; 2], b: [f32; 2]| {
            assert!((a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6, "{a:?} is not {b:?}");
        };
        near(stick("engine:gcpad,port:2", 125, 90), [0.5, -0.2]);
        near(stick("engine:gcpad,port:2", 250, 100), [1.0, 0.0]);
        near(stick("engine:gcpad,port:2", 160, 180), [0.6, 0.8]);
        near(stick("engine:gcpad,port:2,axis_x:1,axis_y:0", 125, 100), [0.0, 0.5]);
        near(stick("engine:gcpad,port:2,deadzone:0.2", 110, 100), [0.0, 0.0]);
        near(stick("engine:gcpad,port:2,deadzone:0.2", 130, 100), [0.5, 0.0]);
        near(stick("engine:gcpad,port:0", 130, 100), [0.0, 0.0]);
        // All of the stick is dead, also where its length is rounded up.
        for (x, y) in (0..=255).flat_map(|x| (0..=255).map(move |y| (x, y))) {
            assert_eq!(stick("engine:gcpad,port:2,deadzone:1", x, y), [0.0, 0.0], "{x} {y}");
        }
    }

    #[test]
    fn devices_and_mapping_at_once() {
        let devices = pads([0; 2], REST).devices();
        assert_eq!(
            devices.iter().map(ParamPackage::serialize).collect::<Vec<_>>(),
            ["class:gcpad,display:Gamecube Controller 3,port:2"]
        );
        assert_eq!(gc_button_params(3, 11).serialize(), "button:16,engine:gcpad,port:3");
        assert_eq!(gc_button_params(3, 12).serialize(), "engine:gcpad,port:3");
        assert_eq!(gc_stick_params(1, true).serialize(), "axis_x:2,axis_y:3,engine:gcpad,port:1");
    }

    #[test]
    fn asking_for_a_binding() {
        let adapter = GcAdapter::fed();
        let feed = |buttons, axes| assert!(adapter.feed(&report([NONE, (1, buttons, axes), NONE, NONE])));
        feed([0; 2], [100; 6]);
        feed([1, 0], [100; 6]); // Before anyone asks.
        let mut poller = GcPoller::new(&adapter, GcPollerKind::Button);
        assert_eq!(poller.next_input(), ParamPackage::default());
        feed([1, 0], [150; 6]); // 50 is not enough.
        assert_eq!(poller.next_input().serialize(), "button:256,engine:gcpad,port:1");
        feed([0; 2], [100, 49, 100, 100, 100, 100]);
        assert_eq!(
            poller.next_input().serialize(),
            "axis:1,button:8192,direction:-,engine:gcpad,port:1,threshold:0.25"
        );
        drop(poller);

        let mut poller = GcPoller::new(&adapter, GcPollerKind::Stick);
        feed([0; 2], [100, 100, 100, 200, 100, 100]);
        assert_eq!(poller.next_input().serialize(), "axis_x:2,axis_y:3,engine:gcpad,port:1");
        feed([0; 2], [100, 100, 100, 100, 100, 200]);
        feed([0; 2], [100, 100, 100, 100, 100, 200]);
        assert_eq!(poller.next_input(), ParamPackage::default()); // Waits for the second axis.
        feed([0; 2], [100, 100, 100, 100, 200, 100]);
        assert_eq!(poller.next_input().serialize(), "axis_x:5,axis_y:4,engine:gcpad,port:1");
        feed([2, 0], [100; 6]);
        assert_eq!(poller.next_input().serialize(), "button:512,engine:gcpad,port:1");
    }

    #[test]
    fn the_adapter_is_looked_for_again_after_errors() {
        let opened = Arc::new(AtomicUsize::new(0));
        let count = opened.clone();
        let adapter = GcAdapter::with_reader(move || {
            let time = count.fetch_add(1, Ordering::SeqCst);
            let mut reads = 0;
            Some(move |data: &mut [u8; REPORT_SIZE]| {
                reads += 1;
                std::thread::sleep(Duration::from_millis(1));
                *data = report([(1, [1 << time, 0], REST), NONE, NONE, NONE]);
                // 20 errors in a row are fine, then the first adapter goes away.
                if time == 0 && (reads > 30 || (2..22).contains(&reads)) { 0 } else { REPORT_SIZE }
            })
        });
        let end = Instant::now() + Duration::from_secs(10);
        while adapter.pads().buttons(0) != Some(b::B) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(opened.load(Ordering::SeqCst), 2);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/hid (hid, hid_user, hid_spvr).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-hid`: hid:USER and hid:SPVR (pad, touch, motion, input override, run-ahead input).
//!
//! `hid:USER` and `hid:SPVR`: buttons, touch, motion. The game reads them from shared memory, where each sensor has a
//! ring of samples that a timing event of its own fills.
//!
//! What others use:
//!
//! - `ir` and `apt` read the host through [`Hid::read_host`], not `Host::input`: a host keeps a short press only until
//!   somebody has read it, and the next one to read it may be HID.
//! - Run-Ahead calls [`Hid::sample`], then [`Hid::freeze`] and `Ir::freeze` with what it got.
//! - The Artic loader calls [`Hid::use_artic_client`], which also tells `ir`.

use crate::ir::Ir;
use crate::movie::{Movie, PlayMode};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::{InputState, button};
use cal3ds_api::{KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::{RegionId, perm};
use cal3ds_kernel::timing::{CLOCK_HZ, EventId};
use cal3ds_net::artic::{self, Client, UdpStream};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;

/// How often each sensor is read, in cycles. Measured on a console with system version 11.2.
const PAD_PERIOD: i64 = (CLOCK_HZ / 234) as i64;
const ACCELEROMETER_PERIOD: i64 = (CLOCK_HZ / 104) as i64;
const GYROSCOPE_PERIOD: i64 = (CLOCK_HZ / 101) as i64;

/// Units of the accelerometer per g. Measured on the console.
const ACCELEROMETER_UNIT: f32 = 512.0;
/// Units of the gyroscope per degree and second: what `GetGyroscopeLowRawToDpsCoefficient` answers on the console.
const GYROSCOPE_UNIT: f32 = 14.375;
/// The calibrated limit of the circle pad. Found with very large digital inputs of an input redirector, after a
/// calibration in the system settings.
const CIRCLE_PAD_MAX: i16 = 0x9A;
/// The same of the C-stick, for `ir:rst`.
const C_STICK_MAX: i16 = 0x9C;
const BOTTOM_SCREEN: [u16; 2] = [320, 240];

/// Buttons of the host and their bits in the pad state of the console.
const BUTTONS: [(u32, u32); 14] = [
    (button::A, 1 << 0),
    (button::B, 1 << 1),
    (button::SELECT, 1 << 2),
    (button::START, 1 << 3),
    (button::RIGHT, 1 << 4),
    (button::LEFT, 1 << 5),
    (button::UP, 1 << 6),
    (button::DOWN, 1 << 7),
    (button::R, 1 << 8),
    (button::L, 1 << 9),
    (button::X, 1 << 10),
    (button::Y, 1 << 11),
    (button::DEBUG, 1 << 12),
    (button::GPIO14, 1 << 13),
];
/// The bits of [`BUTTONS`] in the pad state.
const PAD_BUTTONS: u32 = 0x3FFF;
const CIRCLE_RIGHT: u32 = 1 << 28;
const CIRCLE_LEFT: u32 = 1 << 29;
const CIRCLE_UP: u32 = 1 << 30;
const CIRCLE_DOWN: u32 = 1 << 31;
const CIRCLE_BITS: u32 = 0xF << 28;
/// The same bits in the pad state of `ir:rst` and of `libctru`.
const CONSOLE_ZL: u32 = 1 << 14;
const CONSOLE_ZR: u32 = 1 << 15;
/// `KEY_TOUCH` of `libctru`, in what an Artic console sends.
const CONSOLE_TOUCH: u32 = 1 << 20;

fn to_console(buttons: u32) -> u32 {
    BUTTONS.iter().filter(|(host, _)| buttons & host != 0).fold(0, |pad, (_, bit)| pad | bit)
}
fn to_host(pad: u32) -> u32 {
    BUTTONS.iter().filter(|(_, bit)| pad & bit != 0).fold(0, |buttons, (host, _)| buttons | host)
}

/// What a console that runs the Artic setup sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ControllerData {
    pub index: u32,
    /// The keys of `libctru`: those of `hid` and of `ir:rst`, and whether the screen is touched.
    pub pad: u32,
    pub circle_pad: [i16; 2],
    pub touch: [u16; 2],
    pub c_stick: [i16; 2],
    pub accelerometer: [i16; 3],
    pub gyroscope: [i16; 3],
}
const _: () = assert!(size_of::<ControllerData>() == 0x20);

/// Buttons of a console that runs the Artic setup, for `hid` and `ir`.
pub struct ArticController {
    pub stream: UdpStream,
    last: Mutex<ControllerData>,
}

impl ArticController {
    /// `None` if the console has no such stream.
    pub fn open(client: &Arc<Client>) -> Option<Arc<Self>> {
        let stream =
            client.open_udp_stream("ArticController", size_of::<ControllerData>(), Duration::from_millis(2))?;
        stream.start();
        Some(Arc::new(Self { stream, last: Mutex::default() }))
    }
    /// The newest state, or `None` while the stream is not ready, when the input of the host counts.
    pub fn data(&self) -> Option<ControllerData> {
        if !self.stream.is_ready() {
            return None;
        }
        let mut last = self.last.lock();
        if let Ok(new) = bytemuck::try_pod_read_unaligned::<ControllerData>(&self.stream.last_packet()) {
            // Packets may arrive in another order than they were sent.
            if new.index.wrapping_sub(last.index) < u32::MAX / 2 {
                *last = new;
            }
        }
        Some(*last)
    }
    /// The same as input of a host. `hid` and `ir` turn it into the numbers that the console sent.
    pub fn input(&self) -> Option<InputState> {
        self.data().map(|data| data.input())
    }
}

impl ControllerData {
    fn input(&self) -> InputState {
        let mut buttons = to_host(self.pad);
        for (host, bit) in [(button::ZL, CONSOLE_ZL), (button::ZR, CONSOLE_ZR)] {
            if self.pad & bit != 0 {
                buttons |= host;
            }
        }
        InputState {
            buttons,
            circle: self.circle_pad.map(|axis| f32::from(axis) / f32::from(CIRCLE_PAD_MAX)),
            // Half a step more, because `ir:rst` rounds toward 0.
            c_stick: self
                .c_stick
                .map(|axis| (f32::from(axis) + 0.5 * f32::from(axis.signum())) / f32::from(C_STICK_MAX)),
            touch: (self.pad & CONSOLE_TOUCH != 0).then_some(self.touch),
            accel: self.accelerometer.map(|axis| f32::from(axis) / ACCELEROMETER_UNIT),
            gyro: self.gyroscope.map(|axis| f32::from(axis) / GYROSCOPE_UNIT),
        }
    }
}

/// Up, down, left and right of a circle pad position.
pub fn stick_directions(x: i16, y: i16) -> [bool; 4] {
    // The directions meet at 30 and 60 degrees, and between those two count.
    const TAN30: f32 = 0.577_350_27;
    const TAN60: f32 = 1.0 / TAN30;
    /// Only further from the middle than this is a direction.
    const THRESHOLD: i64 = 40;
    let (wide_x, wide_y) = (i64::from(x), i64::from(y));
    if wide_x * wide_x + wide_y * wide_y <= THRESHOLD * THRESHOLD {
        return [false; 4];
    }
    let slope = (f32::from(y) / f32::from(x)).abs();
    let horizontal = x != 0 && slope < TAN60;
    let vertical = x == 0 || slope > TAN30;
    [vertical && y > 0, vertical && y <= 0, horizontal && x < 0, horizontal && x > 0]
}

/// Start of each ring in shared memory.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct RingHeader {
    /// Time of the last sample at index 0, and of the one before.
    reset_ticks: i64,
    previous_reset_ticks: i64,
    /// Of the newest sample.
    index: u32,
    _unused: u32,
}

impl RingHeader {
    /// Goes on to the sample `next`, which it returns, and counts `next` on.
    fn advance(&mut self, next: &mut u32, len: usize, ticks: i64) -> usize {
        self.index = *next;
        *next = (*next + 1) % len as u32;
        if self.index == 0 {
            self.previous_reset_ticks = self.reset_ticks;
            self.reset_ticks = ticks;
        }
        self.index as usize
    }
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PadEntry {
    state: u32,
    pressed: u32,
    released: u32,
    circle: [i16; 2],
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct TouchEntry {
    position: [u16; 2],
    touched: u32,
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SharedMem {
    pad: RingHeader,
    slider_3d: f32,
    pad_state: u32,
    // TODO of the C++: the circle pad before it is converted.
    _raw_circle_pad: u32,
    _unused: u32,
    pads: [PadEntry; 8],

    touch: RingHeader,
    // TODO of the C++: supposedly the touch position before it is converted to pixels.
    _raw_touch: TouchEntry,
    touches: [TouchEntry; 8],

    accelerometer: RingHeader,
    raw_accelerometer: [i16; 3],
    _unused_accelerometer: u16,
    accelerometers: [[i16; 3]; 8],

    gyroscope: RingHeader,
    raw_gyroscope: [i16; 3],
    _unused_gyroscope: u16,
    gyroscopes: [[i16; 3]; 32],
}
const _: () = {
    assert!(std::mem::offset_of!(SharedMem, touch) == 0xA8);
    assert!(std::mem::offset_of!(SharedMem, accelerometer) == 0x108);
    assert!(std::mem::offset_of!(SharedMem, gyroscope) == 0x158);
    assert!(size_of::<SharedMem>() == 0x238);
};

/// Input of the RPC server or a test, besides that of the player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputOverride {
    /// As in the pad state of the console: A is bit 0, B bit 1, Select bit 2.
    pub buttons: u32,
    /// For `apt`.
    pub home: bool,
    pub power: bool,
    /// Counts while the player does not touch the screen.
    pub touch: Option<[u16; 2]>,
    /// Instead of the player's.
    pub circle_pad: Option<[i16; 2]>,
}

/// The accelerometer or the gyroscope.
struct Sensor {
    signal: KRef,
    update: EventId,
    period: i64,
    /// How often a game enabled it more than it disabled it. It runs from 1 on.
    enabled: i32,
    next: u32,
}

impl Sensor {
    /// The sensor starts at the first of several calls, and stops at the last.
    fn enable(&mut self, m: &mut Machine, on: bool) {
        self.enabled += if on { 1 } else { -1 };
        match (on, self.enabled) {
            (true, 1) => m.timing.schedule(self.period, self.update, 0, None),
            (false, 0) => m.timing.unschedule(self.update, 0),
            _ => {}
        }
    }
    fn finish_update(&self, m: &mut Machine, late: i64) {
        m.signal(self.signal.id());
        m.timing.schedule(self.period - late, self.update, 0, None);
    }
}

pub struct Hid {
    memory: KRef,
    /// Pad or touch, twice.
    pad_signals: [KRef; 2],
    /// Of the debug pad. Never signalled.
    debug_signal: KRef,
    pad_update: EventId,
    next_pad: u32,
    next_touch: u32,
    accelerometer: Sensor,
    gyroscope: Sensor,
    /// The console does not keep it. It is for cheats and scripts.
    pad: u32,
    /// The last two positions of the circle pad. The mean with the new one makes it as slow as the real one: the
    /// Theatrhythm games drop inputs with fewer than three.
    old_circle: [[i16; 2]; 2],

    // Not part of a state from here on.
    /// Pressed or touched since the last read that was after it, see [`Hid::read_host`].
    missed_buttons: u32,
    missed_touch: Option<[u16; 2]>,
    input_override: InputOverride,
    frozen: Option<InputState>,
    controller: Option<Arc<ArticController>>,
    client: Option<Arc<Client>>,
}
impl Module for Hid {
    const NAME: &'static str = "HID";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "hid:USER", kind: PortKind::Service, max_sessions: 6, commands: HID_USER },
        Port { name: "hid:SPVR", kind: PortKind::Service, max_sessions: 6, commands: HID_SPVR },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let rw = perm::READ | perm::WRITE;
        let memory = m
            .kernel
            .create_shared_memory(None, 0x1000, rw, perm::READ, VAddr(0), RegionId::Base, "HID:SharedMemory")
            .expect("no memory for the shared memory of HID");
        let mut signal = |name| m.kernel.create_event(Reset::OneShot, name);
        let pad_signals = [signal("HID:EventPadOrTouch1"), signal("HID:EventPadOrTouch2")];
        let accelerometer = signal("HID:EventAccelerometer");
        let gyroscope = signal("HID:EventGyroscope");
        let debug_signal = signal("HID:EventDebugPad");

        let pad_update = m.register_event("HID::UpdatePadCallback", |m, _, late| {
            m.with::<Self, _>(|hid, m| hid.update_pad(m, late));
        });
        let accelerometer_update = m.register_event("HID::UpdateAccelerometerCallback", |m, _, late| {
            m.with::<Self, _>(|hid, m| hid.update_accelerometer(m, late));
        });
        let gyroscope_update = m.register_event("HID::UpdateGyroscopeCallback", |m, _, late| {
            m.with::<Self, _>(|hid, m| hid.update_gyroscope(m, late));
        });
        m.timing.schedule(PAD_PERIOD, pad_update, 0, None);
        m.hooks.frame_begin = Some(|m| {
            m.with::<Self, _>(|hid, m| hid.restart_pad_updates(m));
        });

        let sensor = |signal, update, period| Sensor { signal, update, period, enabled: 0, next: 0 };
        Self {
            memory,
            pad_signals,
            debug_signal,
            pad_update,
            next_pad: 0,
            next_touch: 0,
            accelerometer: sensor(accelerometer, accelerometer_update, ACCELEROMETER_PERIOD),
            gyroscope: sensor(gyroscope, gyroscope_update, GYROSCOPE_PERIOD),
            pad: 0,
            old_circle: [[0; 2]; 2],
            missed_buttons: 0,
            missed_touch: None,
            input_override: InputOverride::default(),
            frozen: None,
            controller: None,
            client: None,
        }
    }
}
impl State for Hid {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"HID ", 1, |w| {
            let [first, second] = &self.pad_signals;
            let (accelerometer, gyroscope) = (&self.accelerometer, &self.gyroscope);
            for object in [&self.memory, first, second, &accelerometer.signal, &gyroscope.signal, &self.debug_signal] {
                w.object(Some(object));
            }
            w.pod(&[self.next_pad, self.next_touch, accelerometer.next, gyroscope.next]);
            w.pod(&[accelerometer.enabled, gyroscope.enabled]);
            w.pod(&self.pad);
            w.pod(&self.old_circle);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"HID ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let [first, second] = &mut self.pad_signals;
            let (accelerometer, gyroscope) = (&mut self.accelerometer, &mut self.gyroscope);
            for object in [
                &mut self.memory,
                first,
                second,
                &mut accelerometer.signal,
                &mut gyroscope.signal,
                &mut self.debug_signal,
            ] {
                *object = r.object()?.ok_or(StateError::Invalid("HID without one of its objects"))?;
            }
            let next: [u32; 4] = r.pod()?;
            if next.iter().zip([8, 8, 8, 32]).any(|(next, len)| *next >= len) {
                return Err(StateError::Invalid("HID with an index past the end of a ring"));
            }
            [self.next_pad, self.next_touch, accelerometer.next, gyroscope.next] = next;
            [accelerometer.enabled, gyroscope.enabled] = r.pod()?;
            self.pad = r.pod()?;
            self.old_circle = r.pod()?;
            Ok(())
        })
    }
}
impl Hid {
    /// Buttons held by the RPC server or a test, besides the player's. Ends the rest of [`Self::set_input_override`].
    pub fn set_override(&mut self, pad: Option<u32>) {
        self.set_input_override(InputOverride { buttons: pad.unwrap_or(0), ..InputOverride::default() });
    }
    pub fn set_input_override(&mut self, input: InputOverride) {
        self.input_override = input;
    }
    /// `apt` takes `home` and `power` from it.
    pub fn input_override(&self) -> InputOverride {
        self.input_override
    }
    /// The buttons and circle pad directions of the last update, as the game sees them.
    pub fn pad(&self) -> u32 {
        self.pad
    }

    /// The input of the host, with what was pressed for a moment since the last call for the same buttons. `takes` says
    /// which buttons the caller uses. The touch belongs to the buttons of the pad.
    ///
    /// A press waits for as long as nobody asks. So who starts to read (`Initialize` of `ir:rst`) calls this once before and
    /// leaves out the result, or the game sees a press from long ago. The C++ makes new devices there.
    ///
    /// In the C++ each service asks the devices. A device keeps a short press until it was asked, so with one question for
    /// everything, the sensors would take presses from the pad, and the pad ZL from `ir:rst`.
    pub fn read_host(&mut self, m: &Machine, takes: u32) -> InputState {
        let mut input = m.host.input();
        self.missed_buttons |= input.buttons;
        self.missed_touch = input.touch.or(self.missed_touch);
        input.buttons = self.missed_buttons;
        self.missed_buttons &= !takes;
        if takes & button::A != 0 {
            input.touch = self.missed_touch.take();
        }
        input
    }
    /// The host's input with that of the RPC server.
    fn read_player(&mut self, m: &Machine, takes: u32) -> InputState {
        let mut input = self.read_host(m, takes | to_host(PAD_BUTTONS));
        let forced = &self.input_override;
        input.buttons |= to_host(forced.buttons);
        if let Some(circle) = forced.circle_pad {
            let limit = |axis: i16| axis.clamp(-CIRCLE_PAD_MAX, CIRCLE_PAD_MAX);
            input.circle = circle.map(|axis| f32::from(limit(axis)) / f32::from(CIRCLE_PAD_MAX));
        }
        input.touch =
            input.touch.or(forced.touch.map(|[x, y]| [x.min(BOTTOM_SCREEN[0] - 1), y.min(BOTTOM_SCREEN[1] - 1)]));
        input
    }
    /// Run-ahead reads the input once and shows the speculative frames that one. Changes nothing that the game sees.
    pub fn sample(&mut self, m: &mut Machine) -> InputState {
        if let Some(data) = self.artic_data() {
            return data.input();
        }
        // ZL, ZR and the C-stick are in it, so `Ir::sample` need not be asked, which could not call `read_host` from here.
        let takes = button::ZL | button::ZR;
        let mut input = self.read_player(m, takes);
        // Run-Ahead compares samples. HOME changes nothing in them, and stays pressed until `apt` asks for it.
        input.buttons &= takes | to_host(PAD_BUTTONS);
        input
    }
    /// From now on the pad shows this instead of the input of the moment, until `None`. Motion goes on. `Ir` has its own.
    pub fn freeze(&mut self, input: Option<InputState>) {
        self.frozen = input;
    }
    pub fn frozen(&self) -> Option<InputState> {
        self.frozen
    }

    /// Input comes from the console at the other end from now on. Also tells `ir`.
    pub fn use_artic_client(&mut self, m: &mut Machine, client: &Arc<Client>) {
        self.client = Some(client.clone());
        self.controller = None;
        if let Some(controller) = ArticController::open(client) {
            self.use_artic_controller(controller.clone());
            m.with::<Ir, _>(|ir, _| ir.use_artic_controller(controller));
        }
    }
    /// Only the buttons, not the commands for the sensors. The loader wants [`Self::use_artic_client`].
    pub fn use_artic_controller(&mut self, controller: Arc<ArticController>) {
        self.controller = Some(controller);
    }
    fn artic_data(&self) -> Option<ControllerData> {
        self.controller.as_ref()?.data()
    }

    /// Updates the pad now and counts its period from now.
    fn restart_pad_updates(&mut self, m: &mut Machine) {
        // Movies need the same times in each run.
        let mode = m.ext.get::<Movie>().map(Movie::mode);
        if matches!(mode, Some(PlayMode::Recording | PlayMode::Playing)) {
            return;
        }
        m.timing.unschedule(self.pad_update, 0);
        self.update_pad(m, 0);
    }

    fn edit_memory(&self, m: &Machine, edit: impl FnOnce(&mut SharedMem)) {
        let mut memory = SharedMem::zeroed();
        m.kernel.read_shared(self.memory.id(), 0, bytemuck::bytes_of_mut(&mut memory));
        edit(&mut memory);
        m.kernel.write_shared(self.memory.id(), 0, bytemuck::bytes_of(&memory));
    }

    /// Position of the circle pad that the game gets when the player moves it to `circle`.
    fn slow_circle(&mut self, circle: [f32; 2]) -> [i16; 2] {
        // The console rounds, it does not cut off.
        let new = circle.map(|axis| (axis * f32::from(CIRCLE_PAD_MAX)).round() as i16);
        let [oldest, old] = self.old_circle;
        self.old_circle = [old, new];
        std::array::from_fn(|axis| ([oldest, old, new].iter().map(|at| i32::from(at[axis])).sum::<i32>() / 3) as i16)
    }

    fn update_pad(&mut self, m: &mut Machine, late: i64) {
        let artic = if self.frozen.is_none() { self.artic_data() } else { None };
        let (mut circle, mut touch);
        if let Some(data) = artic {
            self.pad = data.pad & (CIRCLE_BITS | PAD_BUTTONS);
            circle = data.circle_pad.into();
            touch = (data.touch[0], data.touch[1], data.pad & CONSOLE_TOUCH != 0);
        } else {
            let input = self.frozen.unwrap_or_else(|| self.read_player(m, 0));
            // A script can also set bits that no button has.
            self.pad = to_console(input.buttons) | self.input_override.buttons & !PAD_BUTTONS;
            circle = self.slow_circle(input.circle).into();
            touch = input.touch.map_or((0, 0, false), |[x, y]| (x, y, true));
        }
        if let Some(movie) = m.ext.get_mut::<Movie>() {
            movie.handle_pad(&mut self.pad, &mut circle);
            movie.handle_touch(&mut touch);
        }
        if artic.is_none() {
            let directions = stick_directions(circle.0, circle.1);
            let bits = [CIRCLE_UP, CIRCLE_DOWN, CIRCLE_LEFT, CIRCLE_RIGHT];
            self.pad &= !CIRCLE_BITS;
            self.pad |= bits.iter().zip(directions).filter(|(_, on)| *on).fold(0, |pad, (bit, _)| pad | bit);
        }

        let (state, ticks, slider) = (self.pad, m.timing.ticks(), m.settings.factor_3d as f32 / 100.0);
        let (mut next_pad, mut next_touch) = (self.next_pad, self.next_touch);
        self.edit_memory(m, |memory| {
            let index = memory.pad.advance(&mut next_pad, memory.pads.len(), ticks);
            let old = memory.pads[index.wrapping_sub(1) % memory.pads.len()].state;
            let changed = state ^ old;
            memory.pad_state = state;
            memory.pads[index] =
                PadEntry { state, pressed: changed & state, released: changed & old, circle: circle.into() };

            let index = memory.touch.advance(&mut next_touch, memory.touches.len(), ticks);
            memory.touches[index] = TouchEntry { position: [touch.0, touch.1], touched: touch.2.into() };

            // TODO of the C++: how the console updates the slider is not known, perhaps with an event of its own.
            memory.slider_3d = slider;
        });
        (self.next_pad, self.next_touch) = (next_pad, next_touch);
        m.kernel.set_3d_slider_value(slider);

        for signal in &self.pad_signals {
            m.signal(signal.id());
        }
        m.timing.schedule(PAD_PERIOD - late, self.pad_update, 0, None);
    }

    fn update_accelerometer(&mut self, m: &mut Machine, late: i64) {
        // TODO of the C++: stretch it by the length of a frame, as the gyroscope. That would be
        // (value - gravity) * stretch + gravity.
        let mut value = match self.artic_data() {
            Some(data) => data.accelerometer,
            None => self.read_host(m, 0).accel.map(|axis| (axis * ACCELEROMETER_UNIT) as i16),
        };
        if let Some(movie) = m.ext.get_mut::<Movie>() {
            movie.handle_accelerometer(&mut value);
        }
        let (ticks, mut next) = (m.timing.ticks(), self.accelerometer.next);
        self.edit_memory(m, |memory| {
            let index = memory.accelerometer.advance(&mut next, memory.accelerometers.len(), ticks);
            memory.accelerometers[index] = value;
            // TODO of the C++: on the console these are about twice the values, not exactly, perhaps from the calibration.
            let [x, y, z] = value;
            memory.raw_accelerometer = [x.wrapping_mul(-2), z.wrapping_mul(-2), y.wrapping_mul(2)];
        });
        self.accelerometer.next = next;
        self.accelerometer.finish_update(m, late);
    }

    fn update_gyroscope(&mut self, m: &mut Machine, late: i64) {
        let mut value = match self.artic_data() {
            Some(data) => data.gyroscope,
            None => {
                // The game multiplies by the time of a frame, which for it always has the length it has on the console.
                let unit = GYROSCOPE_UNIT * m.pacing.last_frame_time_scale.get() as f32;
                self.read_host(m, 0).gyro.map(|axis| (axis * unit) as i16)
            }
        };
        if let Some(movie) = m.ext.get_mut::<Movie>() {
            movie.handle_gyroscope(&mut value);
        }
        let (ticks, mut next) = (m.timing.ticks(), self.gyroscope.next);
        self.edit_memory(m, |memory| {
            let index = memory.gyroscope.advance(&mut next, memory.gyroscopes.len(), ticks);
            memory.gyroscopes[index] = value;
            let [x, y, z] = value;
            memory.raw_gyroscope = [x, z, y.wrapping_neg()];
        });
        self.gyroscope.next = next;
        self.gyroscope.finish_update(m, late);
    }
}

static HID_USER: &[Command<Hid>] = &[
    Command { id: 0x0001, name: "CalibrateTouchScreen", run: None },
    Command { id: 0x0002, name: "UpdateTouchConfig", run: None },
    Command { id: 0x000A, name: "GetIPCHandles", run: Some(Hid::get_ipc_handles) },
    Command { id: 0x000B, name: "StartAnalogStickCalibration", run: None },
    Command { id: 0x000E, name: "GetAnalogStickCalibrateParam", run: None },
    Command { id: 0x0011, name: "EnableAccelerometer", run: Some(Hid::enable_accelerometer) },
    Command { id: 0x0012, name: "DisableAccelerometer", run: Some(Hid::disable_accelerometer) },
    Command { id: 0x0013, name: "EnableGyroscopeLow", run: Some(Hid::enable_gyroscope_low) },
    Command { id: 0x0014, name: "DisableGyroscopeLow", run: Some(Hid::disable_gyroscope_low) },
    Command {
        id: 0x0015,
        name: "GetGyroscopeLowRawToDpsCoefficient",
        run: Some(Hid::get_gyroscope_low_raw_to_dps_coefficient),
    },
    Command { id: 0x0016, name: "GetGyroscopeLowCalibrateParam", run: Some(Hid::get_gyroscope_low_calibrate_param) },
    Command { id: 0x0017, name: "GetSoundVolume", run: Some(Hid::get_sound_volume) },
];

static HID_SPVR: &[Command<Hid>] = &[
    Command { id: 0x0001, name: "CalibrateTouchScreen", run: None },
    Command { id: 0x0002, name: "UpdateTouchConfig", run: None },
    Command { id: 0x000A, name: "GetIPCHandles", run: Some(Hid::get_ipc_handles) },
    Command { id: 0x000B, name: "StartAnalogStickCalibration", run: None },
    Command { id: 0x000E, name: "GetAnalogStickCalibrateParam", run: None },
    Command { id: 0x0011, name: "EnableAccelerometer", run: Some(Hid::enable_accelerometer) },
    Command { id: 0x0012, name: "DisableAccelerometer", run: Some(Hid::disable_accelerometer) },
    Command { id: 0x0013, name: "EnableGyroscopeLow", run: Some(Hid::enable_gyroscope_low) },
    Command { id: 0x0014, name: "DisableGyroscopeLow", run: Some(Hid::disable_gyroscope_low) },
    Command {
        id: 0x0015,
        name: "GetGyroscopeLowRawToDpsCoefficient",
        run: Some(Hid::get_gyroscope_low_raw_to_dps_coefficient),
    },
    Command { id: 0x0016, name: "GetGyroscopeLowCalibrateParam", run: Some(Hid::get_gyroscope_low_calibrate_param) },
    Command { id: 0x0017, name: "GetSoundVolume", run: Some(Hid::get_sound_volume) },
];

/// Asks the console at the other end. The value is zero if there is none.
fn ask<T: Pod>(client: &Client, method: &str) -> (ResultCode, T) {
    let Some(response) = client.send(artic::Request::new(method)) else { return (ResultCode::UNKNOWN, T::zeroed()) };
    let result = ResultCode(response.result as u32);
    if result.is_error() {
        return (result, T::zeroed());
    }
    response.value(0).map_or((ResultCode::UNKNOWN, T::zeroed()), |value| (result, value))
}

// Handlers of the tables above.
impl Hid {
    fn get_ipc_handles(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let [first, second] = &self.pad_signals;
        let (accelerometer, gyroscope) = (&self.accelerometer.signal, &self.gyroscope.signal);
        let objects = [&self.memory, first, second, accelerometer, gyroscope, &self.debug_signal];
        r.reply(ResultCode::SUCCESS, 1, 7).copy_objects(&objects.map(|object| Some(object.clone())));
        Ok(())
    }
    /// The answer of an Artic console goes to the game, but the sensor here is switched in any case.
    fn reply_switched(&self, r: &mut Request, method: &str) {
        let result = self.client.as_ref().map_or(ResultCode::SUCCESS, |client| {
            client
                .send(artic::Request::new(method))
                .map_or(ResultCode::UNKNOWN, |response| ResultCode(response.result as u32))
        });
        r.reply(result, 1, 0);
    }
    fn enable_accelerometer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.reply_switched(r, "HIDUSER_EnableAccelerometer");
        self.accelerometer.enable(m, true);
        Ok(())
    }
    fn disable_accelerometer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.reply_switched(r, "HIDUSER_DisableAccelerometer");
        self.accelerometer.enable(m, false);
        Ok(())
    }
    fn enable_gyroscope_low(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.reply_switched(r, "HIDUSER_EnableGyroscope");
        self.gyroscope.enable(m, true);
        Ok(())
    }
    fn disable_gyroscope_low(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.reply_switched(r, "HIDUSER_DisableGyroscope");
        self.gyroscope.enable(m, false);
        Ok(())
    }
    fn get_gyroscope_low_raw_to_dps_coefficient(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let (result, unit) = match &self.client {
            Some(client) => ask::<f32>(client, "HIDUSER_GetGyroRawToDpsCoef"),
            None => (ResultCode::SUCCESS, GYROSCOPE_UNIT),
        };
        r.reply(result, 2, 0).raw(unit);
        Ok(())
    }
    fn get_gyroscope_low_calibrate_param(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let (result, axes) = match &self.client {
            Some(client) => ask::<[[i16; 3]; 3]>(client, "HIDUSER_GetGyroCalibrateParam"),
            None => {
                log::warn!(target: "Service.HID", "(STUBBED) GetGyroscopeLowCalibrateParam");
                // Of each axis: zero, one unit forward, one unit back. About what the console has.
                (ResultCode::SUCCESS, [[0, 6700, -6700]; 3])
            }
        };
        r.reply(result, 6, 0).raw(axes);
        Ok(())
    }
    fn get_sound_volume(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let volume = (f32::from(0x3Fu8) * m.settings.volume) as u8;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(volume);
        Ok(())
    }
}

#[cfg(test)]
mod tests;

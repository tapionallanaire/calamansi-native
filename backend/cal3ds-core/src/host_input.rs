// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: Host input devices: bindings, motion, Cemuhook UDP, GameCube adapter.
//!
//! Devices behind `Host::input`: button and stick bindings, motion from a pointer, Cemuhook motion servers and the
//! GameCube adapter. The Android host and `cal3ds-run` both build one `InputState` with it.

use cal3ds_api::host::InputState;
use std::collections::HashMap;
use std::net::SocketAddr;

/// What a binding in the settings names, for example a key code or an axis with a direction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Key(i32),
    Axis { device: i32, axis: i32, positive: bool },
}

/// The input of the console a source drives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Target {
    /// Bit of `InputState::buttons`.
    Button(u32),
    /// Circle pad or C-stick: up, down, left, right.
    Circle(u8),
    CStick(u8),
    /// Halves the stick.
    Modifier,
    /// Holds the touch screen at a pixel.
    Touch(u16, u16),
}

#[derive(Default)]
pub struct Bindings {
    pub map: HashMap<Source, Target>,
}

impl Bindings {
    /// From the lines of the settings, and back for them.
    pub fn parse(lines: &[(String, String)]) -> Self {
        todo!("applets-misc-host-input")
    }
    pub fn describe(source: Source) -> String {
        todo!("applets-misc-host-input")
    }
    pub fn state(&self, held: &HashMap<Source, f32>) -> InputState {
        todo!("applets-misc-host-input")
    }
}

/// Motion from a drag of the pointer.
#[derive(Default)]
pub struct MotionFromPointer {
    _private: (),
}

impl MotionFromPointer {
    pub fn begin(&mut self, x: i32, y: i32) {
        todo!("applets-misc-host-input")
    }
    pub fn drag(&mut self, x: i32, y: i32) {
        todo!("applets-misc-host-input")
    }
    pub fn end(&mut self) {
        todo!("applets-misc-host-input")
    }
    /// Acceleration and rotation rate.
    pub fn motion(&self) -> ([f32; 3], [f32; 3]) {
        todo!("applets-misc-host-input")
    }
}

/// Cemuhook client.
pub struct UdpMotion {
    _private: (),
}

impl UdpMotion {
    pub fn connect(server: SocketAddr, pad: u8) -> std::io::Result<Self> {
        todo!("applets-misc-host-input")
    }
    /// Acceleration, rotation rate, touch.
    pub fn state(&self) -> Option<([f32; 3], [f32; 3], Option<[u16; 2]>)> {
        todo!("applets-misc-host-input")
    }
}

/// One controller in a 37-byte report of the GameCube adapter. The app gets the reports from USB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcPad {
    pub buttons: u16,
    pub stick: [u8; 2],
    pub c_stick: [u8; 2],
    pub triggers: [u8; 2],
}

pub fn decode_gc_report(report: &[u8; 37]) -> [Option<GcPad>; 4] {
    todo!("applets-misc-host-input")
}

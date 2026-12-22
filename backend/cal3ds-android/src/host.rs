// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-host-devices`: Host devices and applets: cameras, motion, input mapping, stick and D-pad swap, keyboard, Mii selector.
//!
//! Buttons, sticks, sensors, cameras, microphone, keyboard and Mii list of the device, as a `Host`. Put more files
//! into the folder `host/`.

use cal3ds_api::host::{Host, HostEvent, InputState};
use std::sync::Arc;

pub struct AndroidHost {
    _private: (),
}

impl AndroidHost {
    pub fn new() -> Arc<Self> {
        todo!("rf-delta-host-devices")
    }
    /// Codes 700 to 782 of the app. `true` if something is bound.
    pub fn button(&self, code: i32, pressed: bool) -> bool {
        todo!("rf-delta-host-devices")
    }
    pub fn axis(&self, code: i32, x: f32, y: f32) -> bool {
        todo!("rf-delta-host-devices")
    }
    /// A pixel of the bottom screen, or the end of the touch. A tap that ends before the next `input` must still be in it:
    /// `cal3ds_video::layout::TouchState` keeps one.
    pub fn touch(&self, position: Option<[u16; 2]>) {
        todo!("rf-delta-host-devices")
    }
    /// Raw values and the turn of the screen in quarters.
    pub fn motion(&self, accelerometer: [f32; 3], gyroscope: [f32; 3], rotation: u8) {
        todo!("rf-delta-host-devices")
    }
    /// The picture for the still camera, or `None` when the user declined.
    pub fn still_picture(&self, rgba: Option<(u32, u32, Vec<u8>)>) {
        todo!("rf-delta-host-devices")
    }
    /// What the app has to show, one at a time.
    pub fn next_event(&self) -> Option<HostEvent> {
        todo!("rf-delta-host-devices")
    }
}

impl Host for AndroidHost {
    fn input(&self) -> InputState {
        todo!("rf-delta-host-devices")
    }
    fn event(&self, event: HostEvent) {
        todo!("rf-delta-host-devices")
    }
    fn camera_in_use(&self, which: u8, in_use: bool) {
        todo!("rf-delta-host-devices")
    }
    fn camera(&self, which: u8, width: u32, height: u32) -> Option<Vec<u16>> {
        todo!("rf-delta-host-devices")
    }
    fn microphone(&self, rate: u32, out: &mut [i16]) -> usize {
        todo!("rf-delta-host-devices")
    }
    fn rumble(&self, strength: f32) {
        todo!("rf-delta-host-devices")
    }
    fn battery(&self) -> Option<(u8, bool)> {
        todo!("rf-delta-host-devices")
    }
}

/// D-pad presses from the stick and back, with a gap between press and release.
#[derive(Default)]
pub struct StickDpadSwap {
    pub on: bool,
}

impl StickDpadSwap {
    pub fn apply(&mut self, input: &mut InputState) {
        todo!("rf-delta-host-devices")
    }
    /// The controller went away.
    pub fn reset(&mut self) {
        todo!("rf-delta-host-devices")
    }
}

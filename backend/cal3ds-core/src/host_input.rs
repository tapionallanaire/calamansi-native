// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: Host input devices: bindings, motion, Cemuhook UDP, GameCube adapter.
//!
//! Devices behind `Host::input`: button and stick bindings, motion from a pointer, Cemuhook motion servers and the
//! GameCube adapter. The Android host and `cal3ds-run` both build one `InputState` with it.
//!
//! The C++ creates devices through global factories, found by the `engine` of a parameter package. Here the engine
//! selects a variant of [`ButtonBinding`], [`StickBinding`], [`MotionDevice`] or [`TouchDevice`], and a binding is
//! evaluated on the inputs that are held now. [`HostInput`] puts all of them together. The engine `sdl` is not ported.

mod bindings;
mod gc_adapter;
mod gc_usb;
mod motion;
mod udp;

pub use bindings::{
    Bindings, ButtonBinding, Held, Source, StickBinding, analog_text, button_text, hold_axis, stick_from_keys,
};
pub use gc_adapter::{
    GcAdapter, GcPad, GcPads, GcPoller, GcPollerKind, decode_gc_report, gc_button, gc_button_params, gc_stick_params,
};
pub use motion::MotionFromPointer;
pub use udp::{
    CalibrationJob, CalibrationStatus, DEFAULT_ADDRESS, DEFAULT_PORT, PadState, TouchCalibration, UdpMotion,
    test_connection,
};

use cal3ds_api::host::InputState;
use cal3ds_common::math::ParamPackage;
use parking_lot::Mutex;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

const BOTTOM_WIDTH: u16 = 320;
const BOTTOM_HEIGHT: u16 = 240;

/// From 0.0 to 1.0 on each axis to a pixel. The far edge becomes 320 or 240, as in the C++.
fn touch_pixel(position: [f32; 2]) -> [u16; 2] {
    [(position[0] * f32::from(BOTTOM_WIDTH)) as u16, (position[1] * f32::from(BOTTOM_HEIGHT)) as u16]
}

/// The engine of a package, `None` for no device.
fn engine(params: &ParamPackage) -> Option<&str> {
    params.get("engine").filter(|name| *name != "null")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MotionDevice {
    None,
    /// `motion_emu`. A device with sensors uses those for it.
    Pointer,
    /// `cemuhookudp`
    Udp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TouchDevice {
    None,
    /// `emu_window`: a finger or the pointer on the picture of the bottom screen.
    Window,
    /// `cemuhookudp`
    Udp,
    /// `touch_from_button`
    Buttons,
}

impl TouchDevice {
    fn parse(params: &ParamPackage) -> Self {
        match engine(params) {
            None => Self::None,
            Some("emu_window") => Self::Window,
            Some("cemuhookudp") => Self::Udp,
            Some("touch_from_button") => Self::Buttons,
            Some(name) => {
                log::error!("Unknown engine name: {name}");
                Self::None
            }
        }
    }
}

/// All input devices of a profile.
pub struct HostInput {
    pub bindings: Bindings,
    pub motion: MotionDevice,
    /// In the order they are asked; the first one that is pressed wins.
    pub touch: Vec<TouchDevice>,
    /// Drives [`MotionDevice::Pointer`].
    pub pointer: Mutex<MotionFromPointer>,
    held: Mutex<Held>,
    udp: Option<UdpMotion>,
    gc: Option<Arc<GcAdapter>>,
}

impl HostInput {
    /// `lines` are the keys and values of the section `Controls`, see [`Bindings::parse`] and [`Self::reload`]. The
    /// adapter outlives the profiles.
    pub fn new(lines: &[(String, String)], gc: Option<Arc<GcAdapter>>) -> Self {
        let mut input = Self {
            bindings: Bindings::default(),
            motion: MotionDevice::None,
            touch: Vec::new(),
            pointer: Mutex::default(),
            held: Mutex::default(),
            udp: None,
            gc,
        };
        input.reload(lines);
        input
    }

    /// Another profile, or other settings of this one. What is held stays held.
    pub fn reload(&mut self, lines: &[(String, String)]) {
        let get = |key: &str| lines.iter().rfind(|line| line.0 == key).map_or("", |line| line.1.as_str());
        let or =
            |key: &str, default: &'static str| Some(get(key)).filter(|v| !v.is_empty()).unwrap_or(default).to_owned();
        let on = |key: &str| matches!(get(key), "1" | "true");

        self.bindings = Bindings::parse(lines);

        let motion = or("motion_device", "engine:motion_emu,update_period:100,sensitivity:0.01,tilt_clamp:90.0");
        let motion = ParamPackage::parse(&motion);
        self.motion = match engine(&motion) {
            None => MotionDevice::None,
            Some("motion_emu") => MotionDevice::Pointer,
            Some("cemuhookudp") => MotionDevice::Udp,
            Some(name) => {
                log::error!("Unknown engine name: {name}");
                MotionDevice::None
            }
        };
        *self.pointer.get_mut() = MotionFromPointer::from_params(&motion);

        let mut touch = vec![ParamPackage::parse(&or("touch_device", "engine:emu_window"))];
        if on("use_touch_from_button") {
            touch.push(ParamPackage::parse("engine:touch_from_button"));
        }
        if on("use_touchpad") && !get("controller_touch_device").is_empty() {
            touch.push(ParamPackage::parse(get("controller_touch_device")));
        }
        self.touch = touch.iter().map(TouchDevice::parse).collect();

        self.udp = None; // The old one ends before the new one starts.
        if self.motion == MotionDevice::Udp || self.touch.contains(&TouchDevice::Udp) {
            let address = or("udp_input_address", DEFAULT_ADDRESS);
            let address = address.parse().unwrap_or_else(|_| {
                log::error!("Invalid IPv4 address \"{address}\" provided to socket");
                Ipv4Addr::UNSPECIFIED
            });
            let port = get("udp_input_port").trim().parse::<i64>().map_or(DEFAULT_PORT, |port| port as u16);
            let pad = get("udp_pad_index").trim().parse::<i64>().map_or(0, |pad| pad as u8);
            match UdpMotion::connect(SocketAddr::from((address, port)), pad) {
                Ok(udp) => {
                    // One client has one calibration: the last device that names one decides.
                    if let Some(params) = touch.iter().rfind(|params| engine(params) == Some("cemuhookudp")) {
                        udp.set_calibration(TouchCalibration::from_params(params));
                    }
                    self.udp = Some(udp);
                }
                Err(error) => log::error!("The UDP input client did not start: {error}"),
            }
        }
    }

    pub fn key(&self, code: i32, pressed: bool) {
        let mut held = self.held.lock();
        if pressed {
            held.insert(Source::Key(code), 1.0);
        } else {
            held.remove(&Source::Key(code));
        }
    }
    /// The window lost the keyboard.
    pub fn release_all_keys(&self) {
        self.held.lock().retain(|source, _| !matches!(source, Source::Key(_)));
    }
    /// See [`hold_axis`].
    pub fn axis(&self, device: i32, axis: i32, value: f32) {
        hold_axis(&mut self.held.lock(), device, axis, value);
    }

    /// `window_touch` is where the picture of the bottom screen is touched.
    pub fn state(&self, window_touch: Option<[u16; 2]>) -> InputState {
        let held = self.held.lock();
        let (mut input, buttons_touch) = match &self.gc {
            Some(gc) => self.bindings.evaluate(&held, &gc.pads()),
            None => self.bindings.evaluate(&held, &GcPads::default()),
        };
        drop(held);

        let udp = self.udp.as_ref().and_then(UdpMotion::state);
        (input.accel, input.gyro) = match self.motion {
            MotionDevice::None => ([0.0; 3], [0.0; 3]),
            MotionDevice::Pointer => self.pointer.lock().motion(),
            MotionDevice::Udp => udp.map(|(accel, gyro, _)| (accel, gyro)).unwrap_or_default(),
        };
        input.touch = self.touch.iter().find_map(|device| match device {
            TouchDevice::None => None,
            TouchDevice::Window => window_touch,
            TouchDevice::Udp => udp.and_then(|(_, _, touch)| touch),
            TouchDevice::Buttons => buttons_touch,
        });
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::button;

    fn lines(text: &[(&str, &str)]) -> Vec<(String, String)> {
        text.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    }

    #[test]
    fn defaults_are_the_window_and_the_pointer() {
        let input = HostInput::new(&[], None);
        assert_eq!((input.motion, input.touch.as_slice()), (MotionDevice::Pointer, &[TouchDevice::Window][..]));
        let state = input.state(Some([12, 34]));
        assert_eq!(state.touch, Some([12, 34]));
        assert_eq!((state.accel, state.buttons), ([0.0, -1.0, 0.0], 0));
        assert_eq!(input.state(None).touch, None);
    }

    #[test]
    fn touch_devices_are_asked_in_order() {
        let mut settings = lines(&[
            ("button_a", "engine:keyboard,code:65"),
            ("touch_from_button", "engine:keyboard,code:65,x:10,y:20"),
        ]);
        let mut input = HostInput::new(&settings, None);
        input.key(65, true);
        assert_eq!(input.state(None).touch, None); // Not turned on.
        settings.extend(lines(&[("use_touch_from_button", "true")]));
        input.reload(&settings);
        assert_eq!(input.state(None).touch, Some([10, 20]));
        assert_eq!(input.state(None).buttons, button::A); // Still held after the reload.
        assert_eq!(input.state(Some([1, 2])).touch, Some([1, 2]));
        input.release_all_keys();
        assert_eq!(input.state(None), InputState { accel: [0.0, -1.0, 0.0], ..Default::default() });
    }

    #[test]
    fn unknown_motion_is_no_motion() {
        let input = HostInput::new(&lines(&[("motion_device", "engine:sdl"), ("touch_device", "engine:null")]), None);
        assert_eq!(input.state(Some([1, 2])), InputState::default());
    }

    #[test]
    fn the_adapter_drives_bindings() {
        let gc = Arc::new(GcAdapter::fed());
        let input = HostInput::new(&lines(&[("button_b", "engine:gcpad,port:1,button:256")]), Some(gc.clone()));
        let mut report = [0; 37];
        report[0] = 0x21;
        (report[10], report[11]) = (0x10, 1);
        assert!(gc.feed(&report));
        assert_eq!(input.state(None).buttons, button::B);
        gc.disconnect();
        assert_eq!(input.state(None).buttons, 0);
    }
}

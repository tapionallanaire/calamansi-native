// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni (input_manager, ndk_motion, camera, applets). Copyright Citra /
// Azahar Emulator Project contributors.
//! Unit `rf-delta-host-devices`: Host devices and applets: cameras, motion, input mapping, stick and D-pad swap, keyboard, Mii selector.
//!
//! Buttons, sticks, sensors, cameras, microphone, keyboard and Mii list of the device, as a `Host`.
//!
//! The app makes one host for each session, calls [`AndroidHost::configure`] before the start, polls
//! [`AndroidHost::next_event`] and [`AndroidHost::next_camera_request`], and calls [`AndroidHost::close`] before it ends the
//! session. The microphone is opened by `cal3ds-audio`.
//!
//! Dialogs come as events and are answered with `HostCommand::Keyboard` and `HostCommand::Mii`. The C++ stops the
//! emulation for them.

mod camera;
mod motion;
#[cfg(target_os = "android")]
mod ndk_camera;
mod pad;
mod picture;

pub use camera::CameraRequest;
pub use pad::{StickDpadSwap, code};

use cal3ds_api::Settings;
use cal3ds_api::host::{Host, HostEvent, InputState, KeyboardRequest, OutputFormat};
use cal3ds_common::math::ParamPackage;
use cal3ds_core::host_input::{GcAdapter, HostInput, MotionDevice};
use cal3ds_hle::applets::{self, ValidationError};
use cal3ds_video::layout::{TouchReader, TouchState};
use camera::Cameras;
use motion::Motion;
use pad::Pad;
use parking_lot::Mutex;
use picture::Picture;
use std::collections::VecDeque;
use std::mem::discriminant;
use std::sync::Arc;

/// Milliseconds between two values of a sensor, if the settings do not say.
const SENSOR_PERIOD: i32 = 100;

/// The devices that the settings name, apart from those of the app itself.
struct Devices {
    input: HostInput,
    sensor_period: i32,
}

#[derive(Default)]
struct Events {
    waiting: VecDeque<HostEvent>,
    /// The keyboard that is on the screen, or about to be.
    keyboard: Option<KeyboardRequest>,
}

pub struct AndroidHost {
    pad: Mutex<Pad>,
    devices: Mutex<Devices>,
    touch: Arc<TouchState>,
    touch_reader: Mutex<TouchReader>,
    motion: Motion,
    #[cfg(target_os = "android")]
    sensors: Mutex<Option<motion::Sensors>>,
    cameras: Cameras,
    events: Mutex<Events>,
    battery: Mutex<Option<(u8, bool)>>,
}

impl AndroidHost {
    pub fn new() -> Arc<Self> {
        #[cfg(target_os = "android")]
        let system = ndk_camera::NdkCameras::default();
        #[cfg(not(target_os = "android"))]
        let system = camera::NoCameras;
        let touch = Arc::<TouchState>::default();
        Arc::new(Self {
            pad: Mutex::default(),
            devices: Mutex::new(Devices { input: HostInput::new(&[], None), sensor_period: SENSOR_PERIOD }),
            touch_reader: Mutex::new(TouchReader::new(touch.clone())),
            touch,
            motion: Motion::default(),
            #[cfg(target_os = "android")]
            sensors: Mutex::default(),
            cameras: Cameras::new(Box::new(system)),
            events: Mutex::default(),
            battery: Mutex::default(),
        })
    }

    /// `lines` are those of `SettingsFiles::input_lines`. Lines that bind buttons work as well, for the GameCube adapter;
    /// the buttons of the app itself need none.
    pub fn configure(&self, settings: &Settings, lines: &[(String, String)], gc: Option<Arc<GcAdapter>>) {
        self.cameras.configure(&settings.cameras);
        let motion = lines.iter().rfind(|(key, value)| key == "motion_device" && !value.is_empty());
        let sensor_period = motion.map_or(SENSOR_PERIOD, |(_, value)| {
            ParamPackage::parse(value).get_int("update_period").unwrap_or(4) // As the C++ has it.
        });
        *self.devices.lock() = Devices { input: HostInput::new(lines, gc), sensor_period };
    }

    /// A control on the screen. Codes 700 to 782 of the app, see [`code`]. `true` if something is bound.
    pub fn button(&self, code: i32, pressed: bool) -> bool {
        self.pad.lock().button(code, pressed)
    }
    /// A stick on the screen: 713 or 718, right and up positive. Android has down positive, so turn `y` round. A position
    /// outside of the circle is moved to its edge.
    pub fn axis(&self, code: i32, x: f32, y: f32) -> bool {
        self.pad.lock().axis(code, x, y)
    }
    /// As [`Self::button`], for what a key or trigger of the controller is mapped to.
    pub fn controller_button(&self, code: i32, pressed: bool) -> bool {
        self.pad.lock().controller_button(code, pressed)
    }
    /// As [`Self::axis`], for the controller.
    pub fn controller_axis(&self, code: i32, x: f32, y: f32) -> bool {
        self.pad.lock().controller_axis(code, x, y)
    }
    /// The setting `swap_left_stick_dpad`: exchanges the circle pad and the D-pad of the controller, from now on and for
    /// what is held.
    pub fn set_stick_dpad_swap(&self, on: bool) {
        self.pad.lock().set_swapped(on);
    }
    /// The controller is not listened to any more: nothing is held from here on.
    pub fn controller_gone(&self) {
        self.pad.lock().controller_gone();
    }

    /// A pixel of the bottom screen, or the end of the touch. A tap that ends before the next `input` is still in it.
    pub fn touch(&self, position: Option<[u16; 2]>) {
        self.touch.set(position);
    }
    /// For a window that knows its layout, and a finger that moves off the bottom screen.
    pub fn touch_state(&self) -> &Arc<TouchState> {
        &self.touch
    }

    /// Raw values as `SensorEvent` has them, and the turn of the screen in quarters, for an app that listens itself. Else
    /// see [`Self::enable_sensors`].
    pub fn motion(&self, accelerometer: [f32; 3], gyroscope: [f32; 3], rotation: u8) {
        self.motion.set_rotation(rotation);
        self.motion.set(Some(accelerometer), Some(gyroscope));
    }
    /// For an app that has turned them to the axes of the console: what pulls it down in g, and degrees per second.
    pub fn motion_of_console(&self, acceleration: [f32; 3], rate: [f32; 3]) {
        self.motion.set_of_console(acceleration, rate);
    }
    /// `Display.getRotation`: how far the screen is turned, in quarters. The sensors and the cameras need it.
    pub fn set_rotation(&self, rotation: u8) {
        self.motion.set_rotation(rotation);
    }
    /// Listens to the sensors, at the start and after a pause. `package` is the name of the app.
    pub fn enable_sensors(&self, package: &str) {
        let devices = self.devices.lock();
        if devices.input.motion == MotionDevice::Pointer {
            #[cfg(target_os = "android")]
            {
                let mut sensors = self.sensors.lock();
                *sensors = None; // The old ones end first.
                *sensors = Some(motion::Sensors::start(self.motion.clone(), package, devices.sensor_period));
            }
            #[cfg(not(target_os = "android"))]
            log::debug!("{package} would get its sensors every {} ms", devices.sensor_period);
        }
    }
    /// While the emulation is paused. The game goes on to see the last values.
    pub fn disable_sensors(&self) {
        #[cfg(target_os = "android")]
        {
            *self.sensors.lock() = None;
        }
    }

    /// What the user has to be asked for a camera. A worker waits for the answer, the game does not.
    pub fn next_camera_request(&self) -> Option<CameraRequest> {
        self.cameras.next_request()
    }
    /// Answers [`CameraRequest::Permission`].
    pub fn camera_permission(&self, granted: bool) {
        self.cameras.permission(granted);
    }
    /// The picture for the still camera, or `None` when the user declined: width, height, and red, green, blue and alpha of
    /// each pixel. Answers [`CameraRequest::Picture`]. It is stretched to the size that the game wants, 640x480 at most.
    pub fn still_picture(&self, rgba: Option<(u32, u32, Vec<u8>)>) {
        self.cameras.picture(rgba.and_then(|(width, height, rgba)| {
            let picture = Picture::from_rgba(width, height, &rgba);
            if picture.is_none() {
                log::error!("Could not load image from file: {} bytes for {width}x{height}", rgba.len());
            }
            picture
        }));
    }
    /// The app is in the foreground again: opens cameras that another app had taken.
    pub fn reload_cameras(&self) {
        self.cameras.reload();
    }

    pub fn pause_cameras(&self) {
        self.cameras.pause();
    }

    /// What the app has to show, one at a time.
    pub fn next_event(&self) -> Option<HostEvent> {
        self.events.lock().waiting.pop_front()
    }
    /// Whether the text in the open keyboard may be changed to `text`. The names of the errors are those of the C++ app.
    pub fn validate_filters(&self, text: &str) -> Result<(), ValidationError> {
        self.events.lock().keyboard.as_ref().map_or(Ok(()), |request| applets::validate_filters(request, text))
    }
    /// Whether the open keyboard takes `text`. Only the button that confirms, the last one, has to ask, before the dialog
    /// closes.
    pub fn validate_input(&self, text: &str) -> Result<(), ValidationError> {
        self.events.lock().keyboard.as_ref().map_or(Ok(()), |request| applets::validate(request, text))
    }

    /// Percent, and whether the device is charging. The app knows it from `ACTION_BATTERY_CHANGED`.
    pub fn set_battery(&self, percent: u8, charging: bool) {
        *self.battery.lock() = Some((percent.min(100), charging));
    }
    /// The refresh rate that a display has and the highest it can have.
    pub fn set_display_rates(&self, active: f32, highest: f32, secondary: bool) {
        cal3ds_vulkan::front_buffer::set_display_rates(active, highest, secondary);
    }

    /// The session ends: whoever waits for the user stops waiting. Comes before the `Backend` is dropped, which waits for
    /// its workers.
    pub fn close(&self) {
        self.cameras.close();
        self.disable_sensors();
    }
}

impl Host for AndroidHost {
    fn input(&self) -> InputState {
        let touch = self.touch_reader.lock().read();
        let devices = self.devices.lock();
        let mut input = devices.input.state(touch);
        if devices.input.motion == MotionDevice::Pointer {
            (input.accel, input.gyro) = self.motion.get();
        }
        drop(devices);
        self.pad.lock().read_into(&mut input);
        input
    }

    fn event(&self, event: HostEvent) {
        let mut events = self.events.lock();
        let is_dialog = |event: &HostEvent| matches!(event, HostEvent::Keyboard(_) | HostEvent::MiiSelector { .. });
        match &event {
            HostEvent::Keyboard(request) => events.keyboard = Some(request.clone()),
            HostEvent::MiiSelector { .. } => events.keyboard = None,
            HostEvent::CloseDialog => {
                events.keyboard = None;
                // One that the app has not seen yet does not have to be opened. One before it may be open.
                events.waiting.retain(|event| !is_dialog(event));
            }
            // Only the newest counts, and an app in the background does not fetch them.
            HostEvent::InfoLed(_) | HostEvent::Refresh(_) | HostEvent::ShaderProgress { .. } => {
                events.waiting.retain(|other| discriminant(other) != discriminant(&event));
            }
            _ => {}
        }
        events.waiting.push_back(event);
    }

    fn camera_in_use(&self, which: u8, in_use: bool) {
        self.cameras.in_use(which, in_use);
    }
    fn camera_captures(&self, which: u8, on: bool) {
        self.cameras.captures(which, on);
    }
    fn camera(&self, which: u8, width: u32, height: u32, format: OutputFormat) -> Option<Vec<u16>> {
        self.cameras.frame(which, width, height, format, self.motion.rotation())
    }
    fn battery(&self) -> Option<(u8, bool)> {
        *self.battery.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::{AcceptedInput, button};
    use cal3ds_api::settings::CameraSettings;

    #[test]
    fn all_devices_in_one_input() {
        let host = AndroidHost::new();
        assert_eq!(host.input(), InputState::default());
        assert!(host.button(code::A, true) && host.controller_button(code::B, true));
        assert!(host.axis(code::C_STICK, 0.0, 0.5) && host.controller_axis(code::CIRCLE_PAD, -0.5, 0.0));
        assert!(!host.button(code::CIRCLE_PAD, true) && !host.axis(code::A, 1.0, 1.0));
        host.motion([0.0, 9.80665, 0.0], [0.0; 3], 0);
        host.touch(Some([12, 34]));
        host.touch(None);
        let input = host.input();
        assert_eq!(input.buttons, button::A | button::B);
        assert_eq!((input.circle, input.c_stick), ([-0.5, 0.0], [0.0, 0.5]));
        assert_eq!((input.accel, input.touch), ([0.0, 0.0, -1.0], Some([12, 34])));
        assert_eq!(host.input().touch, None);
        host.set_stick_dpad_swap(true);
        host.controller_axis(code::CIRCLE_PAD, -0.9, 0.0);
        let input = host.input();
        assert_eq!((input.buttons, input.circle), (button::A | button::B | button::LEFT, [0.0; 2]));
        host.controller_gone();
        assert_eq!(host.input().buttons, button::A); // What the screen holds.
    }

    #[test]
    fn devices_of_the_settings() {
        let host = AndroidHost::new();
        host.motion([1.0; 3], [1.0; 3], 0);
        let gc = Arc::new(GcAdapter::fed());
        let lines = [("motion_device", "engine:null"), ("button_b", "engine:gcpad,port:1,button:256")];
        let lines = lines.map(|(key, value)| (key.to_owned(), value.to_owned()));
        host.configure(&Settings::default(), &lines, Some(gc.clone()));
        let mut report = [0; 37];
        report[0] = 0x21;
        (report[10], report[11]) = (0x10, 1);
        assert!(gc.feed(&report));
        host.button(code::A, true);
        // Without a motion device the sensors do not count.
        assert_eq!(host.input(), InputState { buttons: button::A | button::B, ..Default::default() });
    }

    #[test]
    fn dialogs() {
        let host = AndroidHost::new();
        assert_eq!(host.validate_input("anything"), Ok(()));
        let request = KeyboardRequest {
            accepted: AcceptedInput::NotEmpty,
            max_length: 3,
            max_digits: 1,
            prevent_digit: true,
            buttons: vec![String::new()],
            ..Default::default()
        };
        host.event(HostEvent::Keyboard(request.clone()));
        assert_eq!(host.next_event(), Some(HostEvent::Keyboard(request.clone())));
        // It stays open after the app took the event.
        assert_eq!(host.validate_filters("12"), Err(ValidationError::MaxDigitsExceeded));
        assert_eq!((host.validate_filters(""), host.validate_filters("abcd")), (Ok(()), Ok(())));
        assert_eq!(host.validate_input(""), Err(ValidationError::EmptyInputNotAllowed));
        assert_eq!(host.validate_input("abcd"), Err(ValidationError::MaxLengthExceeded));
        assert_eq!(host.validate_input("abc"), Ok(()));

        // A second one that the game takes back before anyone saw it.
        host.event(HostEvent::Message("a".into()));
        host.event(HostEvent::Keyboard(request));
        host.event(HostEvent::CloseDialog);
        assert_eq!(host.next_event(), Some(HostEvent::Message("a".into())));
        assert_eq!(host.next_event(), Some(HostEvent::CloseDialog));
        assert_eq!((host.next_event(), host.validate_input("")), (None, Ok(())));
    }

    #[test]
    fn only_the_newest_state_waits() {
        let host = AndroidHost::new();
        for level in 0..100 {
            host.event(HostEvent::InfoLed([level, 0, 0, 255]));
            host.event(HostEvent::Refresh(f32::from(level)));
        }
        host.event(HostEvent::Exited);
        let events: Vec<_> = std::iter::from_fn(|| host.next_event()).collect();
        assert_eq!(events, [HostEvent::InfoLed([99, 0, 0, 255]), HostEvent::Refresh(99.0), HostEvent::Exited]);
    }

    #[test]
    fn battery_and_still_picture() {
        let host = AndroidHost::new();
        assert_eq!(host.battery(), None);
        host.set_battery(200, false);
        assert_eq!(host.battery(), Some((100, false)));

        let image = CameraSettings { name: "image".into(), ..Default::default() };
        let settings = Settings { cameras: [image.clone(), image.clone(), image], ..Default::default() };
        host.configure(&settings, &[], None);
        host.camera_in_use(1, true);
        let worker = std::thread::spawn({
            let host = host.clone();
            move || [(1, 1), (2, 1)].map(|(width, height)| host.camera(1, width, height, OutputFormat::Rgb565))
        });
        while host.next_camera_request() != Some(CameraRequest::Picture) {
            std::thread::yield_now();
        }
        host.still_picture(Some((1, 1, vec![0, 255, 0, 255])));
        assert_eq!(worker.join().unwrap(), [Some(vec![0x07E0]), Some(vec![0x07E0; 2])]);
        host.camera_in_use(1, false);
        host.close();
        host.camera_in_use(1, true);
        assert_eq!(host.camera(1, 1, 1, OutputFormat::Rgb565), None);
    }
}

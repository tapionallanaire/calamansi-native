// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/camera and camera/StillImageCameraHelper.kt. Copyright Citra /
// Azahar Emulator Project contributors.
//! Unit `rf-delta-host-devices`: which camera of the device stands for which of the console, the picture of the user that
//! stands in for one, and what the app has to be asked for.

use super::picture::{Frame, Picture, upright};
use cal3ds_api::host::OutputFormat;
use cal3ds_api::settings::CameraSettings;
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facing {
    Front,
    Back,
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: String,
    pub facing: Facing,
}

/// The cameras that the device has.
pub trait DeviceCameras: Send + Sync {
    /// An error of the system means that no camera can be used now.
    fn list(&self) -> Result<Vec<CameraInfo>, i32>;
    /// Returns with the first frame there, or when `stop` is set.
    fn open(&self, id: &str, stop: &AtomicBool) -> Option<Box<dyn OpenCamera>>;
}

/// A camera that takes pictures as long as it lives.
pub trait OpenCamera: Send {
    fn frame(&self) -> Arc<Frame>;
    /// Degrees by which the sensor is turned, and whether it looks at the user.
    fn mounting(&self) -> (i32, bool);
    /// Another app, or the system, has taken it away.
    fn is_disconnected(&self) -> bool;
}

/// What the app has to ask the user for. A worker of the emulation waits for the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraRequest {
    /// Opens the picture chooser. Every way out of it has to end in `AndroidHost::still_picture`, also the ones without a
    /// picture, or the camera waits for good.
    Picture,
    /// `AndroidHost::camera_permission` is the answer.
    Permission,
}

/// A question to the user.
enum Answer<T> {
    /// Not needed so far.
    None,
    /// `true` once the app knows of it.
    Asked(bool),
    /// `None` is a no.
    Given(Option<T>),
}

struct Chosen {
    picture: Picture,
    /// For the size that was asked for last, since a game asks for the same one again and again.
    scaled: Mutex<Option<((u32, u32, OutputFormat), Vec<u16>)>>,
}

enum Opened {
    NotYet,
    /// Not tried again before the app comes back to the foreground.
    Failed,
    Yes(Box<dyn OpenCamera>),
}

struct Device {
    camera: Mutex<Opened>,
    reload: AtomicBool,
}

struct State {
    settings: [CameraSettings; 3],
    /// How often each camera of the console is open.
    open: [u32; 3],
    /// Whether the game takes pictures with it.
    captures: [bool; 3],
    /// Cameras of the device, by their id. Two of the console can share one, which could not be opened twice.
    devices: HashMap<String, Arc<Device>>,
    /// Looked up at the first frame. Whoever has none gives a picture of the user instead.
    list: Option<Result<Vec<CameraInfo>, i32>>,
    picture: Answer<Arc<Chosen>>,
    /// Asked for once in a session.
    permission: Answer<()>,
}

impl State {
    fn gives_picture(&self, which: usize) -> bool {
        self.settings[which].name == "image" || matches!(&self.list, Some(Ok(list)) if list.is_empty())
    }
    fn wants_picture(&self) -> bool {
        (0..3).any(|which| self.open[which] != 0 && self.gives_picture(which))
    }
    /// The devices that nobody takes pictures with. Two cameras may use the same one, so ask what each has.
    fn take_unused(&mut self) -> Vec<Arc<Device>> {
        let list = self.list.as_ref().and_then(|list| list.as_deref().ok()).unwrap_or_default();
        let used: Vec<_> = (0..3)
            .filter(|&which| self.captures[which] && !self.gives_picture(which) && !list.is_empty())
            .filter_map(|which| choose(&self.settings[which].config, list))
            .map(|camera| camera.id.clone())
            .collect();
        self.devices.extract_if(|id, _| !used.contains(id)).map(|(_, device)| device).collect()
    }
}

pub struct Cameras {
    system: Box<dyn DeviceCameras>,
    state: Mutex<State>,
    answered: Condvar,
    /// The session ends, and nobody will answer any more.
    closed: AtomicBool,
}

/// The settings for "any camera on this side".
const FRONT: &str = "_front";
const BACK: &str = "_back";

/// The camera that a setting names. An empty one is the first.
fn choose<'a>(config: &str, list: &'a [CameraInfo]) -> Option<&'a CameraInfo> {
    let camera = list.iter().find(|camera| {
        config.is_empty()
            || config == camera.id
            || (config == FRONT && camera.facing == Facing::Front)
            || (config == BACK && camera.facing == Facing::Back)
    });
    if camera.is_none() {
        log::error!("Camera ID {config} not found");
    }
    camera
}

/// The size to take pictures in, of those that a camera has: the smallest one above 640x640 if there is one, or the
/// largest.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn choose_size(sizes: impl Iterator<Item = (i32, i32)>) -> Option<(i32, i32)> {
    let mut best = (0, 0);
    for size in sizes {
        if best.0 <= 640 || best.1 <= 640 {
            best = best.max(size);
        } else if size.0 >= 640 && size.1 >= 640 {
            best = best.min(size);
        }
    }
    (best != (0, 0)).then_some(best)
}

impl Cameras {
    pub fn new(system: Box<dyn DeviceCameras>) -> Self {
        let camera = |config: &str| CameraSettings { name: "ndk".into(), config: config.into(), flip: 0 };
        let state = State {
            settings: [camera(BACK), camera(FRONT), camera(BACK)],
            open: [0; 3],
            captures: [false; 3],
            devices: HashMap::new(),
            list: None,
            picture: Answer::None,
            permission: Answer::None,
        };
        Self { system, state: Mutex::new(state), answered: Condvar::new(), closed: AtomicBool::new(false) }
    }

    /// Cameras that are open now go on as they are, as far as they were asked for a frame.
    pub fn configure(&self, settings: &[CameraSettings; 3]) {
        self.state.lock().settings.clone_from(settings);
    }

    pub fn in_use(&self, which: u8, in_use: bool) {
        let mut state = self.state.lock();
        let Some(open) = state.open.get_mut(usize::from(which)) else { return };
        *open = if in_use { *open + 1 } else { open.saturating_sub(1) };
        if in_use {
            return;
        }
        if *open == 0 {
            state.captures[usize::from(which)] = false;
        }
        if !state.wants_picture() {
            // The game is through with the camera: the next time it starts one, the user is asked anew. While one camera
            // stands in for another, as when the driver is started again or the settings change, the choice stays.
            // A chooser that is on the screen stays, too, and its answer is for whoever asks next.
            if !matches!(state.picture, Answer::Asked(true)) {
                state.picture = Answer::None;
                // Other settings can have a camera that still waits for it, which has to ask again.
                self.answered.notify_all();
            }
        }
        let unused = state.take_unused();
        if state.open == [0; 3] {
            state.list = None;
        }
        drop(state);
        drop(unused); // Closes them, which takes its time.
    }

    /// A device goes on with the first frame, and off when none of its cameras takes pictures any more.
    pub fn captures(&self, which: u8, on: bool) {
        let mut state = self.state.lock();
        let Some(captures) = state.captures.get_mut(usize::from(which)) else { return };
        *captures = on;
        let unused = state.take_unused();
        drop(state);
        drop(unused);
    }

    /// The app is in the foreground again, and has priority with the cameras: opens those that were taken away.
    pub fn reload(&self) {
        for device in self.state.lock().devices.values() {
            device.reload.store(true, Ordering::Relaxed);
        }
    }

    /// The emulation stands still: lets go of the devices. The next frame opens the one it needs.
    pub fn pause(&self) {
        let devices = std::mem::take(&mut self.state.lock().devices);
        drop(devices); // without the lock, as closing takes its time
    }

    /// Ends all waiting, now and later.
    pub fn close(&self) {
        let state = self.state.lock();
        self.closed.store(true, Ordering::Relaxed);
        self.answered.notify_all();
        drop(state);
    }

    pub fn next_request(&self) -> Option<CameraRequest> {
        let mut state = self.state.lock();
        if let Answer::Asked(known @ false) = &mut state.permission {
            *known = true;
            return Some(CameraRequest::Permission);
        }
        if let Answer::Asked(known @ false) = &mut state.picture {
            *known = true;
            return Some(CameraRequest::Picture);
        }
        None
    }

    pub fn permission(&self, granted: bool) {
        if !granted {
            log::error!("Camera permissions denied");
        }
        self.state.lock().permission = Answer::Given(granted.then_some(()));
        self.answered.notify_all();
    }

    pub fn picture(&self, picture: Option<Picture>) {
        if picture.is_none() {
            log::info!("No picture chosen for the camera: it gives black frames until the game starts the camera anew");
        }
        let chosen = picture.map(|picture| Arc::new(Chosen { picture, scaled: Mutex::default() }));
        let mut state = self.state.lock();
        // Nobody may want it any more. Without a list it is not known yet whether one does.
        let is_wanted = state.wants_picture() || (state.open != [0; 3] && state.list.is_none());
        state.picture = if is_wanted { Answer::Given(chosen) } else { Answer::None };
        self.answered.notify_all();
    }

    /// Asks the user, unless that was done before, and waits for what they say.
    fn ask<T: Clone>(&self, which: usize, question: fn(&mut State) -> &mut Answer<T>) -> Option<T> {
        let mut state = self.state.lock();
        while !self.closed.load(Ordering::Relaxed) {
            let is_open = state.open[which] != 0;
            match question(&mut state) {
                Answer::Given(answer) => return answer.clone(),
                Answer::Asked(_) => {}
                Answer::None if !is_open => return None,
                unasked => *unasked = Answer::Asked(false),
            }
            self.answered.wait(&mut state);
        }
        None
    }

    /// A frame for a camera of the console. It asks for the picture and the permission here, and not when the camera is
    /// opened: a game opens all three as it starts the driver, which it may do while it loads, with no capture to follow
    /// (Ridge Racer 3D, a second after its start).
    pub fn frame(&self, which: u8, width: u32, height: u32, format: OutputFormat, rotation: u8) -> Option<Vec<u16>> {
        let which = usize::from(which);
        let mut state = self.state.lock();
        let setting = state.settings.get(which)?.clone();
        if setting.name != "image" && state.list.is_none() {
            drop(state);
            let list = self.system.list();
            match &list {
                Err(error) => log::error!("Failed to get camera ID list: ret {error}"),
                Ok(list) if list.is_empty() => log::warn!("No camera devices found, falling back to StillImage"),
                Ok(_) => {}
            }
            state = self.state.lock();
            state.list = Some(list);
        }
        if state.gives_picture(which) {
            drop(state);
            let chosen = self.ask(which, |state| &mut state.picture)?;
            let mut scaled = chosen.scaled.lock();
            let kind = (width, height, format);
            if let Some((_, picture)) = scaled.as_ref().filter(|(last, _)| *last == kind) {
                return Some(picture.clone());
            }
            let picture = chosen.picture.convert(width as usize, height as usize, format)?;
            *scaled = Some((kind, picture.clone()));
            return Some(picture);
        }
        let camera = choose(&setting.config, state.list.as_ref()?.as_ref().ok()?).cloned();
        drop(state);
        self.ask(which, |state| &mut state.permission)?;
        let (frame, degrees) = self.device_frame(which, &camera?.id, rotation)?;
        frame.convert(degrees, width as usize, height as usize, format)
    }

    fn device_frame(&self, which: usize, id: &str, rotation: u8) -> Option<(Arc<Frame>, u32)> {
        let mut state = self.state.lock();
        if !state.captures[which] {
            return None; // Closed while the user was asked. Nobody would close the device after this.
        }
        let device = state
            .devices
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(Device { camera: Mutex::new(Opened::NotYet), reload: AtomicBool::new(false) }))
            .clone();
        drop(state);
        let mut camera = device.camera.lock();
        if device.reload.swap(false, Ordering::Relaxed) {
            let is_gone = match &*camera {
                Opened::NotYet => false,
                Opened::Failed => true,
                Opened::Yes(camera) => camera.is_disconnected(),
            };
            if is_gone {
                log::info!("Reloading camera session");
                *camera = Opened::NotYet; // Closes the old one first.
            }
        }
        if matches!(*camera, Opened::NotYet) {
            *camera = self.system.open(id, &self.closed).map_or(Opened::Failed, Opened::Yes);
        }
        let Opened::Yes(open) = &*camera else { return None };
        let (sensor, front) = open.mounting();
        Some((open.frame(), upright(sensor, front, rotation)))
    }
}

/// For systems whose cameras nobody can use.
#[cfg(not(target_os = "android"))]
pub struct NoCameras;
#[cfg(not(target_os = "android"))]
impl DeviceCameras for NoCameras {
    fn list(&self) -> Result<Vec<CameraInfo>, i32> {
        Ok(Vec::new())
    }
    fn open(&self, _: &str, _: &AtomicBool) -> Option<Box<dyn OpenCamera>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::OutputFormat::Rgb565;
    use std::time::{Duration, Instant};

    /// What happens to the cameras of a made-up phone.
    #[derive(Default)]
    struct Phone {
        cameras: Vec<CameraInfo>,
        error: Option<i32>,
        log: Mutex<Vec<String>>,
        disconnected: AtomicBool,
        broken: AtomicBool,
    }
    struct System(Arc<Phone>);
    struct Open(Arc<Phone>, String);
    impl DeviceCameras for System {
        fn list(&self) -> Result<Vec<CameraInfo>, i32> {
            self.0.error.map_or(Ok(self.0.cameras.clone()), Err)
        }
        fn open(&self, id: &str, _: &AtomicBool) -> Option<Box<dyn OpenCamera>> {
            self.0.log.lock().push(format!("open {id}"));
            self.0.disconnected.store(false, Ordering::Relaxed);
            (!self.0.broken.load(Ordering::Relaxed)).then(|| Box::new(Open(self.0.clone(), id.into())) as _)
        }
    }
    impl OpenCamera for Open {
        fn frame(&self) -> Arc<Frame> {
            // All white, or all black for camera 1.
            let luma = if self.1 == "1" { 0 } else { 255 };
            let planes = [vec![luma; 64], vec![128; 16], vec![128; 16]];
            Arc::new(Frame { width: 8, height: 8, planes, row_stride: [8, 4, 4], chroma_step: 1 })
        }
        fn mounting(&self) -> (i32, bool) {
            (90, false)
        }
        fn is_disconnected(&self) -> bool {
            self.0.disconnected.load(Ordering::Relaxed)
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.log.lock().push(format!("close {}", self.1));
        }
    }

    fn info(id: &str, facing: Facing) -> CameraInfo {
        CameraInfo { id: id.into(), facing }
    }
    fn phone() -> Phone {
        Phone { cameras: vec![info("0", Facing::Back), info("1", Facing::Front)], ..Phone::default() }
    }
    fn cameras(phone: Phone) -> (Arc<Cameras>, Arc<Phone>) {
        let phone = Arc::new(phone);
        (Arc::new(Cameras::new(Box::new(System(phone.clone())))), phone)
    }
    /// The game opens a camera and starts to take pictures.
    fn start(cameras: &Cameras, which: u8) {
        cameras.in_use(which, true);
        cameras.captures(which, true);
    }
    fn red() -> Option<Picture> {
        Picture::from_rgba(1, 1, &[255, 0, 0, 255])
    }
    /// Asks for a frame on a thread, as `cam` does, and answers what comes.
    fn frame_with(cameras: &Arc<Cameras>, which: u8, answer: impl Fn(CameraRequest)) -> (Option<Vec<u16>>, usize) {
        let worker = std::thread::spawn({
            let cameras = cameras.clone();
            move || cameras.frame(which, 2, 1, Rgb565, 0)
        });
        let start = Instant::now();
        let mut asked = 0;
        while !worker.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(20), "the camera waits for ever");
            if let Some(request) = cameras.next_request() {
                asked += 1;
                assert_eq!(cameras.next_request(), None);
                answer(request);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        (worker.join().unwrap(), asked)
    }

    #[test]
    fn settings_name_a_camera() {
        let list =
            [info("0", Facing::Back), info("1", Facing::Front), info("2", Facing::Back), info("x", Facing::External)];
        let id = |config| choose(config, &list).map(|camera| camera.id.as_str());
        assert_eq!(
            [id(""), id(FRONT), id(BACK), id("2"), id("x"), id("7")],
            [Some("0"), Some("1"), Some("0"), Some("2"), Some("x"), None]
        );
    }

    #[test]
    fn sizes() {
        let size = |sizes: &[(i32, i32)]| choose_size(sizes.iter().copied());
        assert_eq!(size(&[(4000, 3000), (1280, 720), (1920, 1080), (640, 480)]), Some((1280, 720)));
        assert_eq!(size(&[(320, 240), (640, 480), (176, 144)]), Some((640, 480)));
        assert_eq!(size(&[(640, 480), (1920, 1080), (640, 640)]), Some((640, 640)));
        assert_eq!(size(&[]), None);
    }

    #[test]
    fn the_picture_is_asked_for_at_the_first_frame_and_kept_until_the_last_camera_goes() {
        let (cameras, _) = cameras(Phone::default()); // Without a camera the picture stands in for `ndk`.
        for which in 0..3 {
            start(&cameras, which);
        }
        assert_eq!(cameras.next_request(), None);
        let choose = |request| {
            assert_eq!(request, CameraRequest::Picture);
            cameras.picture(red());
        };
        assert_eq!(frame_with(&cameras, 0, choose), (Some(vec![0xF800; 2]), 1));
        assert_eq!(frame_with(&cameras, 1, choose), (Some(vec![0xF800; 2]), 0));
        assert_eq!(cameras.frame(1, 3, 2, Rgb565, 0), Some(vec![0xF800; 6]));
        // One camera for another: the new one opens first.
        start(&cameras, 0);
        for which in 0..3 {
            cameras.in_use(which, false);
        }
        assert_eq!(frame_with(&cameras, 0, choose).1, 0);
        cameras.in_use(0, false);
        start(&cameras, 0);
        assert_eq!(frame_with(&cameras, 0, choose).1, 1);
    }

    #[test]
    fn a_declined_picture_is_not_asked_for_again() {
        let (cameras, _) = cameras(phone());
        let setting = CameraSettings { name: "image".into(), ..Default::default() };
        cameras.configure(&[setting.clone(), CameraSettings { name: "ndk".into(), ..Default::default() }, setting]);
        start(&cameras, 0);
        start(&cameras, 1);
        assert_eq!(frame_with(&cameras, 0, |_| cameras.picture(None)), (None, 1));
        assert_eq!(frame_with(&cameras, 0, |_| cameras.picture(None)), (None, 0));
        // The camera of the device does not keep the answer.
        cameras.in_use(0, false);
        start(&cameras, 2);
        assert_eq!(frame_with(&cameras, 2, |_| cameras.picture(red())), (Some(vec![0xF800; 2]), 1));
    }

    #[test]
    fn an_answer_that_comes_late() {
        let (cameras, _) = cameras(Phone::default());
        start(&cameras, 0);
        let (mut frame, _) = frame_with(&cameras, 0, |_| {
            // The game is through with the camera while the chooser is there, and starts it again.
            cameras.in_use(0, false);
            start(&cameras, 0);
            assert_eq!(cameras.next_request(), None);
            cameras.picture(red());
        });
        assert!(frame.take().is_some());
        // Nobody wants it.
        cameras.in_use(0, false);
        cameras.picture(red());
        start(&cameras, 0);
        assert_eq!(frame_with(&cameras, 0, |_| cameras.picture(None)), (None, 1));
    }

    #[test]
    fn a_picture_that_only_a_closed_camera_wanted_is_dropped() {
        let (cameras, _) = cameras(phone());
        let setting = |name: &str| CameraSettings { name: name.into(), ..Default::default() };
        cameras.configure(&[setting("image"), setting("ndk"), setting("image")]);
        cameras.permission(true);
        start(&cameras, 0);
        start(&cameras, 1);
        assert!(cameras.frame(1, 2, 1, Rgb565, 0).is_some());
        // Closed while the chooser is there. The worker gets its end and does not ask once more.
        let answer = |_| {
            cameras.in_use(0, false);
            cameras.picture(red());
        };
        assert_eq!(frame_with(&cameras, 0, answer), (None, 1));
        start(&cameras, 0);
        assert_eq!(frame_with(&cameras, 0, |_| cameras.picture(None)), (None, 1));
    }

    #[test]
    fn a_question_that_is_taken_back_leaves_nobody_waiting() {
        let (cameras, _) = cameras(phone());
        let setting = |name: &str| CameraSettings { name: name.into(), ..Default::default() };
        cameras.configure(&[setting("image"), setting("image"), setting("image")]);
        start(&cameras, 0);
        start(&cameras, 1);
        let worker = std::thread::spawn({
            let cameras = cameras.clone();
            move || cameras.frame(0, 2, 1, Rgb565, 0)
        });
        while !matches!(cameras.state.lock().picture, Answer::Asked(false)) {
            std::thread::yield_now();
        }
        // Before the app has seen it, the settings change and another camera closes.
        cameras.configure(&[setting("ndk"), setting("ndk"), setting("ndk")]);
        cameras.in_use(1, false);
        let start = Instant::now();
        while cameras.next_request() != Some(CameraRequest::Picture) {
            assert!(start.elapsed() < Duration::from_secs(20), "the camera waits for ever");
            std::thread::yield_now();
        }
        // The game closes the camera while the chooser is there.
        cameras.in_use(0, false);
        cameras.picture(red());
        assert_eq!(worker.join().unwrap(), None);
    }

    #[test]
    fn a_camera_goes_off_when_the_capture_stops() {
        let (cameras, phone) = cameras(phone());
        cameras.permission(true);
        start(&cameras, 0);
        assert!(cameras.frame(0, 2, 1, Rgb565, 0).is_some());
        assert_eq!(*phone.log.lock(), ["open 0"]);
        cameras.captures(0, false);
        // Nor does a frame that comes after that turn it on.
        assert_eq!(cameras.frame(0, 2, 1, Rgb565, 0), None);
        assert_eq!(*phone.log.lock(), ["open 0", "close 0"]);
        cameras.captures(0, true);
        assert!(cameras.frame(0, 2, 1, Rgb565, 0).is_some());
        assert_eq!(*phone.log.lock(), ["open 0", "close 0", "open 0"]);
        // Nor while the emulation stands still.
        cameras.pause();
        assert_eq!(phone.log.lock().last().unwrap(), "close 0");
        assert!(cameras.frame(0, 2, 1, Rgb565, 0).is_some());
        assert_eq!(phone.log.lock().drain(3..).collect::<Vec<_>>(), ["close 0", "open 0"]);
        // A frame that comes after the end does not turn it on.
        cameras.in_use(0, false);
        assert_eq!(cameras.frame(0, 2, 1, Rgb565, 0), None);
        assert_eq!(phone.log.lock().len(), 4);
    }

    #[test]
    fn the_end_of_the_session_ends_the_wait() {
        let (cameras, _) = cameras(Phone::default());
        start(&cameras, 0);
        assert_eq!(frame_with(&cameras, 0, |_| cameras.close()), (None, 1));
        assert_eq!(cameras.frame(0, 2, 1, Rgb565, 0), None);
    }

    #[test]
    fn two_cameras_share_a_device() {
        let (cameras, phone) = cameras(phone());
        for which in 0..3 {
            start(&cameras, which);
        }
        let allow = |request| {
            assert_eq!(request, CameraRequest::Permission);
            cameras.permission(true);
        };
        let (white, black) = (Some(vec![0xFFFF; 2]), Some(vec![0; 2]));
        assert_eq!(frame_with(&cameras, 0, allow), (white.clone(), 1));
        assert_eq!(frame_with(&cameras, 2, allow), (white.clone(), 0));
        assert_eq!(frame_with(&cameras, 1, allow), (black, 0));
        assert_eq!(*phone.log.lock(), ["open 0", "open 1"]);
        cameras.in_use(1, false);
        cameras.in_use(0, false);
        assert_eq!(*phone.log.lock(), ["open 0", "open 1", "close 1"]);
        // Taken away: the last picture stays until the app is back.
        phone.disconnected.store(true, Ordering::Relaxed);
        assert_eq!(cameras.frame(2, 2, 1, Rgb565, 0), white);
        cameras.reload();
        assert_eq!(cameras.frame(2, 2, 1, Rgb565, 0), white);
        assert_eq!(phone.log.lock()[3..], ["close 0", "open 0"]);
        cameras.reload(); // It is there.
        assert_eq!(cameras.frame(2, 2, 1, Rgb565, 0), white);
        cameras.in_use(2, false);
        assert_eq!(phone.log.lock()[3..], ["close 0", "open 0", "close 0"]);
    }

    #[test]
    fn without_a_usable_camera_frames_are_missing() {
        // The user says no, once.
        let (denied, log) = cameras(phone());
        start(&denied, 0);
        assert_eq!(frame_with(&denied, 0, |_| denied.permission(false)), (None, 1));
        denied.in_use(0, false);
        start(&denied, 0);
        assert_eq!(frame_with(&denied, 0, |_| panic!("asked twice")), (None, 0));
        assert!(log.log.lock().is_empty());
        // The system has an error: no picture stands in.
        let (failing, _) = cameras(Phone { error: Some(-10_000), ..phone() });
        start(&failing, 0);
        assert_eq!(frame_with(&failing, 0, |_| panic!("asked")), (None, 0));
        assert_eq!(failing.frame(3, 2, 1, Rgb565, 0), None);
        // One that does not open is tried again when the app comes back.
        let (broken, log) = cameras(phone());
        broken.permission(true);
        start(&broken, 0);
        log.broken.store(true, Ordering::Relaxed);
        assert_eq!((broken.frame(0, 2, 1, Rgb565, 0), broken.frame(0, 2, 1, Rgb565, 0)), (None, None));
        log.broken.store(false, Ordering::Relaxed);
        broken.reload();
        assert!(broken.frame(0, 2, 1, Rgb565, 0).is_some());
        assert_eq!(*log.log.lock(), ["open 0", "open 0"]);
    }
}

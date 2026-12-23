// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cam (cam*). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cam-y2r`: CAM cameras and the Y2R service.
//!
//! `cam:u`, `cam:s`, `cam:c` and `cam:q`: the three cameras. A game activates a camera, which connects it to one of two
//! ports, starts the capture there, and asks for one picture after another.
//!
//! What the game asked for is in [`Cam`] and in states. The cameras of the host are fitted to it: each capture begins with
//! the settings that count then, and after a state was loaded [`Cam::fit_devices`] opens, starts and stops what does not
//! agree. Run-Ahead keeps the devices that are open, because an operating system takes long to open one.

#[cfg(test)]
mod tests;

use crate::frontend_camera::{self, Camera};
use crate::y2r::{Numbered, choose};
use cal3ds_api::{KRef, KResult, ObjId, ResultCode, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::Process;
use cal3ds_kernel::timing::{EventId, ms_to_cycles};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

/// `cam_params.h`, as the guest numbers them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Flip {
    None,
    Horizontal,
    Vertical,
    Reverse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Effect {
    None,
    Mono,
    Sepia,
    Negative,
    Negafilm,
    Sepia01,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OutputFormat {
    Yuv422,
    Rgb565,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum FrameRate {
    Rate15,
    Rate15To5,
    Rate15To2,
    Rate10,
    Rate8_5,
    Rate5,
    Rate20,
    Rate20To5,
    Rate30,
    Rate30To5,
    Rate15To10,
    Rate20To10,
    Rate30To10,
}

impl Numbered for Flip {
    const ALL: &'static [Self] = &[Self::None, Self::Horizontal, Self::Vertical, Self::Reverse];
}
#[rustfmt::skip]
impl Numbered for Effect {
    const ALL: &'static [Self] =
        &[Self::None, Self::Mono, Self::Sepia, Self::Negative, Self::Negafilm, Self::Sepia01];
}
impl Numbered for OutputFormat {
    const ALL: &'static [Self] = &[Self::Yuv422, Self::Rgb565];
}
#[rustfmt::skip]
impl Numbered for FrameRate {
    const ALL: &'static [Self] = &[
        Self::Rate15, Self::Rate15To5, Self::Rate15To2, Self::Rate10, Self::Rate8_5, Self::Rate5, Self::Rate20,
        Self::Rate20To5, Self::Rate30, Self::Rate30To5, Self::Rate15To10, Self::Rate20To10, Self::Rate30To10,
    ];
}
impl FrameRate {
    /// Cycles from one picture to the next.
    fn period(self) -> i64 {
        ms_to_cycles(match self {
            Self::Rate15 | Self::Rate15To5 | Self::Rate15To2 | Self::Rate15To10 => 67,
            Self::Rate10 => 100,
            Self::Rate8_5 => 118,
            Self::Rate5 => 200,
            Self::Rate20 | Self::Rate20To5 | Self::Rate20To10 => 50,
            Self::Rate30 | Self::Rate30To5 | Self::Rate30To10 => 33,
        })
    }
}

/// The cameras have 640 by 480 pixels. The picture is what lies between the two corners, both included, scaled to `width`
/// by `height`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Resolution {
    pub width: u16,
    pub height: u16,
    pub crop_from: (u16, u16),
    pub crop_to: (u16, u16),
}
impl Resolution {
    const fn new([width, height, x0, y0, x1, y1]: [u16; 6]) -> Self {
        Self { width, height, crop_from: (x0, y0), crop_to: (x1, y1) }
    }
    fn numbers(&self) -> [u16; 6] {
        [self.width, self.height, self.crop_from.0, self.crop_from.1, self.crop_to.0, self.crop_to.1]
    }
}

/// What `SetSize` has numbers for.
const SIZES: [Resolution; 8] = [
    Resolution::new([640, 480, 0, 0, 639, 479]),  // VGA
    Resolution::new([320, 240, 0, 0, 639, 479]),  // QVGA, the lower screen
    Resolution::new([160, 120, 0, 0, 639, 479]),  // QQVGA
    Resolution::new([352, 288, 26, 0, 613, 479]), // CIF
    Resolution::new([176, 144, 26, 0, 613, 479]), // QCIF
    Resolution::new([256, 192, 0, 0, 639, 479]),  // A screen of the DS
    Resolution::new([512, 384, 0, 0, 639, 479]),  // Four of them
    Resolution::new([400, 240, 0, 48, 639, 431]), // The upper screen
];
const VGA: usize = 0;
const DS_LCD: usize = 5;

/// 0xE0E053ED
const INVALID_ENUM: ResultCode = ResultCode(0xE0E0_53ED);
/// 0xE0E053FD
const OUT_OF_RANGE: ResultCode = ResultCode(0xE0E0_53FD);

const CAMERAS: usize = 3;
const PORTS: usize = 2;
const CONTEXTS: usize = 2;
/// How many of the last vertical blanks a port remembers.
const MAX_VSYNC_TIMINGS: usize = 5;
// `GetMaxLines` and `GetMaxBytes` were tested on a console, for widths below 640 and heights below 480.
const MIN_TRANSFER_UNIT: u32 = 256;
const MAX_BUFFER_SIZE: u32 = 2560;

/// One of the two sets of settings that a camera can switch between.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Context {
    flip: Flip,
    effect: Effect,
    format: OutputFormat,
    resolution: Resolution,
}
impl Context {
    const NEW: Self = Self {
        flip: Flip::None,
        effect: Effect::None,
        format: OutputFormat::Yuv422,
        resolution: Resolution::new([0; 6]),
    };
}

#[derive(Clone, Copy)]
struct CameraState {
    contexts: [Context; CONTEXTS],
    current: usize,
    frame_rate: FrameRate,
}
impl CameraState {
    fn context(&self) -> Context {
        self.contexts[self.current]
    }
}

/// Where the pictures of one camera go.
struct PortState {
    camera: usize,
    /// From `Activate` on.
    active: bool,
    /// `SetReceiving` came before `StartCapture`, which will begin with the picture.
    pending: bool,
    /// Between `StartCapture` and `StopCapture`.
    busy: bool,
    /// A picture is on its way.
    receiving: bool,
    trimming: bool,
    /// Left, top, right and bottom; the last two are outside.
    trim: [u16; 4],
    transfer_bytes: u16,
    completion: KRef,
    /// Nothing signals it, as in the C++.
    buffer_error: KRef,
    vsync: KRef,
    /// In microseconds, the last one first.
    vsync_timings: VecDeque<i64>,
    /// Of the picture. Not a reference: the process may be gone, and then nothing is written.
    process: Option<ObjId>,
    address: u32,
    size: u32,
    /// Not in a state. It begins anew after a load.
    capture: Option<Capture>,
}

/// A picture that a worker gets.
struct Capture {
    camera: usize,
    context: Context,
    thread: JoinHandle<Vec<u16>>,
}
impl Capture {
    /// Waits for it. The host may take its time.
    fn finish(self) -> Vec<u16> {
        self.thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }
}

/// A camera of the host.
struct Device {
    /// Only a [`Capture`] keeps it locked.
    camera: Arc<Mutex<Box<dyn Camera>>>,
    started: bool,
    /// What it was told last.
    told: Option<(Context, FrameRate)>,
    /// The settings name another one.
    outdated: bool,
}
impl Device {
    fn open(m: &Machine, which: usize) -> Self {
        let settings = &m.settings.cameras[which];
        let flip = usize::try_from(settings.flip).ok().and_then(|flip| Flip::ALL.get(flip)).unwrap_or(&Flip::None);
        let camera = frontend_camera::open(&m.host, which as u8, &settings.name, *flip);
        Self { camera: Arc::new(Mutex::new(camera)), started: false, told: None, outdated: false }
    }
    fn set_started(&mut self, on: bool) {
        if self.started != on {
            let mut camera = self.camera.lock();
            if on {
                camera.start()
            } else {
                camera.stop()
            }
            self.started = on;
        }
    }
    fn tell(&mut self, context: Context, rate: FrameRate) {
        if self.told != Some((context, rate)) {
            let mut camera = self.camera.lock();
            camera.set_flip(context.flip);
            camera.set_effect(context.effect);
            camera.set_format(context.format);
            camera.set_resolution(context.resolution);
            camera.set_frame_rate(rate);
            self.told = Some((context, rate));
        }
    }
}

pub struct Cam {
    /// Between `DriverInitialize` and `DriverFinalize`.
    initialized: bool,
    cameras: [CameraState; CAMERAS],
    ports: [PortState; PORTS],
    completion: EventId,
    vsync: EventId,
    /// Not in a state.
    devices: [Option<Device>; CAMERAS],
}
impl Module for Cam {
    const NAME: &'static str = "CAM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cam:u", kind: PortKind::Service, max_sessions: 1, commands: CAM },
        Port { name: "cam:s", kind: PortKind::Service, max_sessions: 1, commands: CAM },
        Port { name: "cam:c", kind: PortKind::Service, max_sessions: 1, commands: CAM },
        // TODO of the C++: find the true number of sessions.
        Port { name: "cam:q", kind: PortKind::Service, max_sessions: 1, commands: &[] },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let ports = std::array::from_fn(|_| PortState {
            camera: 0,
            active: false,
            pending: false,
            busy: false,
            receiving: false,
            trimming: false,
            trim: [0; 4],
            transfer_bytes: 256,
            completion: m.kernel.create_event(Reset::Sticky, "CAM::completion_event"),
            buffer_error: m.kernel.create_event(Reset::OneShot, "CAM::buffer_error_interrupt_event"),
            vsync: m.kernel.create_event(Reset::OneShot, "CAM::vsync_interrupt_event"),
            vsync_timings: VecDeque::new(),
            process: None,
            address: 0,
            size: 0,
            capture: None,
        });
        let completion = m.register_event("CAM::CompletionEventCallBack", |m, port, _| {
            m.with::<Self, _>(|cam, m| cam.complete(m, port as usize));
        });
        let vsync = m.register_event("CAM::VsyncInterruptEventCallBack", |m, port, late| {
            m.with::<Self, _>(|cam, m| cam.vertical_blank(m, port as usize, late));
        });
        Self {
            initialized: false,
            cameras: [CameraState { contexts: [Context::NEW; CONTEXTS], current: 0, frame_rate: FrameRate::Rate15 };
                CAMERAS],
            ports,
            completion,
            vsync,
            devices: [const { None }; CAMERAS],
        }
    }
    fn loaded(&mut self, m: &mut Machine) {
        self.fit_devices(m);
    }
}
impl State for Cam {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"CAM ", 1, |w| {
            w.flag(self.initialized);
            for camera in &self.cameras {
                for context in &camera.contexts {
                    w.pod(&[context.flip as u8, context.effect as u8, context.format as u8]);
                    w.pod(&context.resolution.numbers());
                }
                w.pod(&[camera.current as u8, camera.frame_rate as u8]);
            }
            for port in &self.ports {
                w.pod(&(port.camera as u8));
                [port.active, port.pending, port.busy, port.receiving, port.trimming]
                    .into_iter()
                    .for_each(|flag| w.flag(flag));
                w.pod(&port.trim);
                w.pod(&port.transfer_bytes);
                [&port.completion, &port.buffer_error, &port.vsync].into_iter().for_each(|event| w.object(Some(event)));
                w.slice(&port.vsync_timings.iter().copied().collect::<Vec<_>>());
                w.flag(port.process.is_some());
                w.pod(&port.process.unwrap_or_default());
                w.pod(&[port.address, port.size]);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"CAM ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.initialized = r.flag()?;
            for camera in &mut self.cameras {
                for context in &mut camera.contexts {
                    let [flip, effect, format] = r.pod()?;
                    choose(&mut context.flip, flip);
                    choose(&mut context.effect, effect);
                    choose(&mut context.format, format);
                    context.resolution = Resolution::new(r.pod()?);
                }
                let [current, frame_rate]: [u8; 2] = r.pod()?;
                camera.current = below(current, CONTEXTS)?;
                choose(&mut camera.frame_rate, frame_rate);
            }
            for port in &mut self.ports {
                port.camera = below(r.pod()?, CAMERAS)?;
                for flag in
                    [&mut port.active, &mut port.pending, &mut port.busy, &mut port.receiving, &mut port.trimming]
                {
                    *flag = r.flag()?;
                }
                port.trim = r.pod()?;
                port.transfer_bytes = r.pod()?;
                for event in [&mut port.completion, &mut port.buffer_error, &mut port.vsync] {
                    *event = r.object()?.ok_or(StateError::Invalid("CAM without its events"))?;
                }
                port.vsync_timings = r.vec()?.into();
                port.vsync_timings.truncate(MAX_VSYNC_TIMINGS);
                let (has_process, process) = (r.flag()?, r.pod()?);
                port.process = has_process.then_some(process);
                [port.address, port.size] = r.pod()?;
            }
            Ok(())
        })
    }
}
fn below(index: u8, end: usize) -> Result<usize, StateError> {
    Some(usize::from(index))
        .filter(|index| *index < end)
        .ok_or(StateError::Invalid("CAM has no such camera or context"))
}

impl Cam {
    /// The settings name other cameras. Each is changed when its next picture is due. The C++ changes only the one that is
    /// first, and leaves the other eye of a picture in 3D as it was.
    pub fn reload(&mut self, _m: &mut Machine) {
        self.devices.iter_mut().flatten().for_each(|device| device.outdated = true);
    }

    /// The devices of the host do what the loaded state says, and go on if they do already.
    ///
    /// The time at which a picture is complete is in the state of the timing. The C++ schedules it once more here.
    fn fit_devices(&mut self, m: &Machine) {
        for port in &mut self.ports {
            let context = self.cameras[port.camera].context();
            let fits = |capture: &Capture| (capture.camera, capture.context) == (port.camera, context);
            if !(self.initialized && port.receiving && port.capture.as_ref().is_some_and(fits)) {
                port.capture.take().map(Capture::finish);
            }
        }
        if !self.initialized {
            self.close();
            return;
        }
        for (which, device) in self.devices.iter_mut().enumerate() {
            let is_used = self.ports.iter().any(|port| port.busy && port.camera == which);
            device.get_or_insert_with(|| Device::open(m, which)).set_started(is_used);
        }
        for port in 0..PORTS {
            if self.ports[port].receiving && self.ports[port].capture.is_none() {
                self.capture(m, port);
            }
        }
    }
    fn close(&mut self) {
        for device in &mut self.devices {
            if let Some(mut device) = device.take() {
                device.set_started(false);
            }
        }
    }
    fn device(&mut self, m: &Machine, which: usize) -> &mut Device {
        self.devices[which].get_or_insert_with(|| Device::open(m, which))
    }

    /// A worker gets the next picture for `port`.
    fn capture(&mut self, m: &Machine, port: usize) {
        let which = self.ports[port].camera;
        let (context, rate) = (self.cameras[which].context(), self.cameras[which].frame_rate);
        let device = self.device(m, which);
        if device.outdated {
            device.set_started(false);
            // The new one is open before the old one closes, so a still picture that the user chose stays.
            *device = Device::open(m, which);
        }
        device.set_started(true);
        device.tell(context, rate);
        let camera = device.camera.clone();
        let thread = thread::Builder::new().name("Camera".into()).spawn(move || camera.lock().frame());
        let thread = thread.expect("no thread for the camera");
        self.ports[port].capture = Some(Capture { camera: which, context, thread });
    }
    fn receive(&mut self, m: &mut Machine, port: usize) {
        self.ports[port].receiving = true;
        self.capture(m, port);
        // The event waits for the worker if that is not done by then.
        let period = self.cameras[self.ports[port].camera].frame_rate.period();
        m.timing.schedule(period, self.completion, port as u64, None);
    }
    fn cancel(&mut self, m: &mut Machine, index: usize) {
        let port = &mut self.ports[index];
        if !port.receiving {
            return;
        }
        log::warn!(target: "Service.CAM", "tries to cancel an ongoing receiving process.");
        m.timing.unschedule(self.completion, index as u64);
        port.capture.take().map(Capture::finish);
        port.receiving = false;
    }
    /// Ends the capture of a port that is busy.
    fn stop(&mut self, m: &mut Machine, port: usize) {
        self.cancel(m, port);
        if let Some(device) = &mut self.devices[self.ports[port].camera] {
            device.set_started(false);
        }
        self.ports[port].busy = false;
    }
    fn connect(&mut self, m: &mut Machine, port: usize, camera: usize) {
        if self.ports[port].busy && self.ports[port].camera != camera {
            self.stop(m, port);
        }
        self.ports[port].active = true;
        self.ports[port].camera = camera;
        // As in the C++, a port that is active already gets a second row of vertical blanks on top of the first.
        m.timing.schedule(self.cameras[camera].frame_rate.period(), self.vsync, port as u64, None);
    }

    /// The picture is there.
    fn complete(&mut self, m: &mut Machine, port: usize) {
        let port = &mut self.ports[port];
        // There is none after a second `DriverInitialize` in the middle of one, if a state was loaded since.
        if let Some(capture) = port.capture.take() {
            let picture = capture.finish();
            port.write(m, self.cameras[port.camera].context().resolution, &picture);
        }
        port.receiving = false;
        m.signal(port.completion.id());
    }
    fn vertical_blank(&mut self, m: &mut Machine, index: usize, late: i64) {
        let port = &mut self.ports[index];
        if !port.active {
            return;
        }
        port.vsync_timings.push_front(m.timing.global_time_us());
        port.vsync_timings.truncate(MAX_VSYNC_TIMINGS);
        m.signal(port.vsync.id());
        let period = self.cameras[port.camera].frame_rate.period();
        m.timing.schedule(period - late, self.vsync, index as u64, None);
    }

    /// Changes the settings that the bits of `cameras` and `contexts` name.
    fn change(&mut self, cameras: u8, contexts: u8, change: impl Fn(&mut Context)) -> KResult {
        let (cameras, contexts) = (several::<CAMERAS>(cameras)?, several::<CONTEXTS>(contexts)?);
        for camera in cameras {
            contexts.clone().for_each(|context| change(&mut self.cameras[camera].contexts[context]));
        }
        Ok(())
    }
    fn change_ports(&mut self, ports: u8, change: impl Fn(&mut PortState)) -> KResult {
        several::<PORTS>(ports)?.for_each(|port| change(&mut self.ports[port]));
        Ok(())
    }
    fn set_package(
        &mut self,
        cameras: u8,
        contexts: u8,
        (flip, effect): (u8, u8),
        resolution: Option<Resolution>,
    ) -> KResult {
        self.change(cameras, contexts, |context| {
            choose(&mut context.flip, flip);
            choose(&mut context.effect, effect);
            context.resolution = resolution.unwrap_or(context.resolution);
        })
    }
}

impl PortState {
    fn clear(&mut self, m: &mut Machine) {
        for event in [&self.completion, &self.buffer_error, &self.vsync] {
            m.kernel.clear(event.id());
        }
        self.vsync_timings.clear();
        (self.receiving, self.active, self.pending, self.busy, self.trimming) = (false, false, false, false, false);
        self.trim = [0; 4];
        self.transfer_bytes = 256;
    }

    /// `resolution` is what the camera has now.
    fn write(&self, m: &Machine, resolution: Resolution, picture: &[u16]) {
        let Some(process) = self.process.and_then(|process| m.kernel.get::<Process>(process)) else {
            log::error!(target: "Service.CAM", "There is no process for the picture");
            return;
        };
        let write = |at: usize, data: &[u8]| {
            process.vm.space.write_block(VAddr(self.address.wrapping_add(at as u32)), data);
        };
        let picture: &[u8] = bytemuck::cast_slice(picture);
        let size = self.size as usize;
        let check_size = |source: usize| {
            if size != source {
                log::error!(target: "Service.CAM", "The destination size ({size}) doesn't match the source ({source})!");
            }
        };
        if !self.trimming {
            check_size(picture.len());
            write(0, &picture[..size.min(picture.len())]);
            return;
        }

        let [x0, y0, x1, y1] = self.trim.map(usize::from);
        let (width, height) = (usize::from(resolution.width), usize::from(resolution.height));
        if x1 <= x0 || y1 <= y0 || x1 > width || y1 > height {
            log::error!(target: "Service.CAM", "Invalid trimming coordinates x0={x0}, y0={y0}, x1={x1}, y1={y1}");
            return;
        }
        let line = (x1 - x0) * size_of::<u16>();
        check_size(line * (y1 - y0));
        // The picture may be smaller than the game has the camera set to by now.
        let from = picture.get((y0 * width + x0) * size_of::<u16>()..).unwrap_or_default();
        let mut done = 0;
        for row in from.chunks(width * size_of::<u16>()).take(y1 - y0) {
            let len = line.min(size - done).min(row.len());
            write(done, &row[..len]);
            done += len;
        }
    }
}

/// The numbers of the bits that are set. More than `N` is an error, none is not.
fn several<const N: usize>(bits: u8) -> KResult<impl Iterator<Item = usize> + Clone> {
    if bits >> N != 0 {
        log::error!(target: "Service.CAM", "invalid selection {bits:#X}");
        return Err(INVALID_ENUM);
    }
    Ok((0..N).filter(move |bit| bits >> bit & 1 != 0))
}
fn single<const N: usize>(bits: u8) -> KResult<usize> {
    if bits >> N != 0 || bits.count_ones() != 1 {
        log::error!(target: "Service.CAM", "invalid selection {bits:#X}");
        return Err(INVALID_ENUM);
    }
    Ok(bits.trailing_zeros() as usize)
}
/// The reply has the same length if there is no value.
fn answer<T: bytemuck::Pod>(r: &mut Request, value: KResult<T>) -> KResult {
    let words = size_of::<T>().div_ceil(4);
    match value {
        Ok(value) => r.reply(ResultCode::SUCCESS, 1 + words as u32, 0).raw(value),
        Err(code) => r.reply(code, 1 + words as u32, 0).skip(words),
    };
    Ok(())
}
fn answer_event(r: &mut Request, event: KResult<KRef>) -> KResult {
    let code = event.as_ref().err().copied().unwrap_or(ResultCode::SUCCESS);
    r.reply(code, 1, 2).copy_objects(&[event.ok()]);
    Ok(())
}

/// How many lines fit into the buffer of the camera at once. All transfers are as long, and end at a unit of 256 bytes.
fn max_lines(width: u16, height: u16) -> KResult<u32> {
    let (width, height) = (u32::from(width), u32::from(height));
    if width == 0 || !(width.wrapping_mul(height).wrapping_mul(2)).is_multiple_of(MIN_TRANSFER_UNIT) {
        return Err(OUT_OF_RANGE);
    }
    // No picture, and lines longer than the buffer, divide by zero in the C++.
    let most = (MAX_BUFFER_SIZE / width).min(height);
    let fits = |lines: &u32| height.is_multiple_of(*lines) && (lines * width * 2).is_multiple_of(MIN_TRANSFER_UNIT);
    (1..=most).rev().find(fits).ok_or(OUT_OF_RANGE)
}
fn max_bytes(width: u16, height: u16) -> KResult<u32> {
    let picture = u32::from(width).wrapping_mul(height.into()).wrapping_mul(2);
    if !picture.is_multiple_of(MIN_TRANSFER_UNIT) {
        return Err(OUT_OF_RANGE);
    }
    let units = (1..=MAX_BUFFER_SIZE / MIN_TRANSFER_UNIT).rev().map(|units| units * MIN_TRANSFER_UNIT);
    // One unit always fits.
    Ok(units.into_iter().find(|bytes| picture.is_multiple_of(*bytes)).unwrap_or(MIN_TRANSFER_UNIT))
}

/// `cam:u`, `cam:s` and `cam:c` have the same commands.
static CAM: &[Command<Cam>] = &[
    Command { id: 0x0001, name: "StartCapture", run: Some(Cam::start_capture) },
    Command { id: 0x0002, name: "StopCapture", run: Some(Cam::stop_capture) },
    Command { id: 0x0003, name: "IsBusy", run: Some(Cam::is_busy) },
    Command { id: 0x0004, name: "ClearBuffer", run: Some(Cam::clear_buffer) },
    Command { id: 0x0005, name: "GetVsyncInterruptEvent", run: Some(Cam::get_vsync_interrupt_event) },
    Command { id: 0x0006, name: "GetBufferErrorInterruptEvent", run: Some(Cam::get_buffer_error_interrupt_event) },
    Command { id: 0x0007, name: "SetReceiving", run: Some(Cam::set_receiving) },
    Command { id: 0x0008, name: "IsFinishedReceiving", run: Some(Cam::is_finished_receiving) },
    Command { id: 0x0009, name: "SetTransferLines", run: Some(Cam::set_transfer_lines) },
    Command { id: 0x000A, name: "GetMaxLines", run: Some(Cam::get_max_lines) },
    Command { id: 0x000B, name: "SetTransferBytes", run: Some(Cam::set_transfer_bytes) },
    Command { id: 0x000C, name: "GetTransferBytes", run: Some(Cam::get_transfer_bytes) },
    Command { id: 0x000D, name: "GetMaxBytes", run: Some(Cam::get_max_bytes) },
    Command { id: 0x000E, name: "SetTrimming", run: Some(Cam::set_trimming) },
    Command { id: 0x000F, name: "IsTrimming", run: Some(Cam::is_trimming) },
    Command { id: 0x0010, name: "SetTrimmingParams", run: Some(Cam::set_trimming_params) },
    Command { id: 0x0011, name: "GetTrimmingParams", run: Some(Cam::get_trimming_params) },
    Command { id: 0x0012, name: "SetTrimmingParamsCenter", run: Some(Cam::set_trimming_params_center) },
    Command { id: 0x0013, name: "Activate", run: Some(Cam::activate) },
    Command { id: 0x0014, name: "SwitchContext", run: Some(Cam::switch_context) },
    Command { id: 0x0015, name: "SetExposure", run: None },
    Command { id: 0x0016, name: "SetWhiteBalance", run: None },
    Command { id: 0x0017, name: "SetWhiteBalanceWithoutBaseUp", run: None },
    Command { id: 0x0018, name: "SetSharpness", run: None },
    Command { id: 0x0019, name: "SetAutoExposure", run: None },
    Command { id: 0x001A, name: "IsAutoExposure", run: None },
    Command { id: 0x001B, name: "SetAutoWhiteBalance", run: None },
    Command { id: 0x001C, name: "IsAutoWhiteBalance", run: None },
    Command { id: 0x001D, name: "FlipImage", run: Some(Cam::flip_image) },
    Command { id: 0x001E, name: "SetDetailSize", run: Some(Cam::set_detail_size) },
    Command { id: 0x001F, name: "SetSize", run: Some(Cam::set_size) },
    Command { id: 0x0020, name: "SetFrameRate", run: Some(Cam::set_frame_rate) },
    Command { id: 0x0021, name: "SetPhotoMode", run: None },
    Command { id: 0x0022, name: "SetEffect", run: Some(Cam::set_effect) },
    Command { id: 0x0023, name: "SetContrast", run: None },
    Command { id: 0x0024, name: "SetLensCorrection", run: None },
    Command { id: 0x0025, name: "SetOutputFormat", run: Some(Cam::set_output_format) },
    Command { id: 0x0026, name: "SetAutoExposureWindow", run: None },
    Command { id: 0x0027, name: "SetAutoWhiteBalanceWindow", run: None },
    Command { id: 0x0028, name: "SetNoiseFilter", run: None },
    Command { id: 0x0029, name: "SynchronizeVsyncTiming", run: Some(Cam::synchronize_vsync_timing) },
    Command { id: 0x002A, name: "GetLatestVsyncTiming", run: Some(Cam::get_latest_vsync_timing) },
    Command { id: 0x002B, name: "GetStereoCameraCalibrationData", run: Some(Cam::get_stereo_camera_calibration_data) },
    Command { id: 0x002C, name: "SetStereoCameraCalibrationData", run: None },
    Command { id: 0x002D, name: "WriteRegisterI2c", run: None },
    Command { id: 0x002E, name: "WriteMcuVariableI2c", run: None },
    Command { id: 0x002F, name: "ReadRegisterI2cExclusive", run: None },
    Command { id: 0x0030, name: "ReadMcuVariableI2cExclusive", run: None },
    Command { id: 0x0031, name: "SetImageQualityCalibrationData", run: None },
    Command { id: 0x0032, name: "GetImageQualityCalibrationData", run: None },
    Command {
        id: 0x0033,
        name: "SetPackageParameterWithoutContext",
        run: Some(Cam::set_package_parameter_without_context),
    },
    Command { id: 0x0034, name: "SetPackageParameterWithContext", run: Some(Cam::set_package_parameter_with_context) },
    Command {
        id: 0x0035,
        name: "SetPackageParameterWithContextDetail",
        run: Some(Cam::set_package_parameter_with_context_detail),
    },
    Command {
        id: 0x0036,
        name: "GetSuitableY2rStandardCoefficient",
        run: Some(Cam::get_suitable_y2r_standard_coefficient),
    },
    Command { id: 0x0037, name: "PlayShutterSoundWithWave", run: None },
    Command { id: 0x0038, name: "PlayShutterSound", run: Some(Cam::play_shutter_sound) },
    Command { id: 0x0039, name: "DriverInitialize", run: Some(Cam::driver_initialize) },
    Command { id: 0x003A, name: "DriverFinalize", run: Some(Cam::driver_finalize) },
    Command { id: 0x003B, name: "GetActivatedCamera", run: None },
    Command { id: 0x003C, name: "GetSleepCamera", run: None },
    Command { id: 0x003D, name: "SetSleepCamera", run: None },
    Command { id: 0x003E, name: "SetBrightnessSynchronization", run: None },
];

// Handlers of the table above.
impl Cam {
    fn start_capture(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        for index in several::<PORTS>(r.args().raw()?)? {
            let port = &self.ports[index];
            if port.busy {
                log::warn!(target: "Service.CAM", "port {index} already started");
                continue;
            }
            if !port.active {
                // Not an error, but the camera seems to be in an undefined state after it.
                log::error!(target: "Service.CAM", "port {index} hasn't been activated");
                continue;
            }
            self.device(m, self.ports[index].camera).set_started(true);
            self.ports[index].busy = true;
            if std::mem::take(&mut self.ports[index].pending) {
                self.receive(m, index);
            }
        }
        r.reply_ok();
        Ok(())
    }
    fn stop_capture(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        for port in several::<PORTS>(r.args().raw()?)? {
            if self.ports[port].busy {
                self.stop(m, port);
            } else {
                log::warn!(target: "Service.CAM", "port {port} already stopped");
            }
        }
        r.reply_ok();
        Ok(())
    }
    fn is_busy(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        // Both ports, and none, were tried on a console.
        let busy = several::<PORTS>(r.args().raw()?).map(|mut ports| ports.all(|port| self.ports[port].busy));
        answer(r, busy.map(u32::from))
    }
    fn clear_buffer(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) ClearBuffer");
        r.reply_ok();
        Ok(())
    }
    fn get_vsync_interrupt_event(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let port = single::<PORTS>(r.args().raw()?);
        answer_event(r, port.map(|port| self.ports[port].vsync.clone()))
    }
    fn get_buffer_error_interrupt_event(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) GetBufferErrorInterruptEvent");
        let port = single::<PORTS>(r.args().raw()?);
        answer_event(r, port.map(|port| self.ports[port].buffer_error.clone()))
    }
    fn set_receiving(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let address = args.raw()?;
        let port = single::<PORTS>(args.raw()?);
        let size = args.raw()?;
        let _transfer_unit: u16 = args.raw()?;
        let process = args.object()?.filter(|process| m.kernel.get::<Process>(process.id()).is_some());
        let completion = port.map(|index| {
            self.cancel(m, index);
            let port = &mut self.ports[index];
            m.kernel.clear(port.completion.id());
            (port.address, port.size) = (address, size);
            port.process = process.map(|process| process.id());
            if port.busy {
                self.receive(m, index);
            } else {
                port.pending = true;
            }
            self.ports[index].completion.clone()
        });
        answer_event(r, completion)
    }
    fn is_finished_receiving(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let port = single::<PORTS>(r.args().raw()?).map(|port| &self.ports[port]);
        answer(r, port.map(|port| u32::from(!port.receiving && !port.pending)))
    }
    fn set_transfer_lines(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ports = args.raw()?;
        let [lines, width]: [u32; 2] = args.raw()?;
        self.change_ports(ports, |port| {
            port.transfer_bytes = (lines as u16).wrapping_mul(width as u16).wrapping_mul(2)
        })?;
        r.reply_ok();
        Ok(())
    }
    fn get_max_lines(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [width, height]: [u32; 2] = r.args().raw()?;
        let lines = max_lines(width as u16, height as u16);
        r.reply(lines.err().unwrap_or(ResultCode::SUCCESS), 2, 0).raw(lines.unwrap_or(0));
        Ok(())
    }
    fn set_transfer_bytes(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (ports, bytes) = (args.raw()?, args.raw()?);
        self.change_ports(ports, |port| port.transfer_bytes = bytes)?;
        r.reply_ok();
        Ok(())
    }
    fn get_transfer_bytes(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let port = single::<PORTS>(r.args().raw()?);
        answer(r, port.map(|port| self.ports[port].transfer_bytes))
    }
    fn get_max_bytes(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [width, height]: [u32; 2] = r.args().raw()?;
        answer(r, max_bytes(width as u16, height as u16))
    }
    fn set_trimming(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (ports, on) = (args.raw()?, args.flag()?);
        self.change_ports(ports, |port| port.trimming = on)?;
        r.reply_ok();
        Ok(())
    }
    fn is_trimming(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let port = single::<PORTS>(r.args().raw()?);
        answer(r, port.map(|port| u32::from(self.ports[port].trimming)))
    }
    fn set_trimming_params(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ports = args.raw()?;
        let trim: [u32; 4] = args.raw()?;
        self.change_ports(ports, |port| port.trim = trim.map(|at| at as u16))?;
        r.reply_ok();
        Ok(())
    }
    fn get_trimming_params(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let port = single::<PORTS>(r.args().raw()?);
        answer(r, port.map(|port| self.ports[port].trim.map(u32::from)))
    }
    fn set_trimming_params_center(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ports = args.raw()?;
        let sizes: [u32; 4] = args.raw()?;
        let [width, height, camera_width, camera_height] = sizes.map(|size| i32::from(size as u16));
        let (x0, y0) = ((camera_width - width) / 2, (camera_height - height) / 2);
        let trim = [x0, y0, x0 + width, y0 + height].map(|at| at as u16);
        self.change_ports(ports, |port| port.trim = trim)?;
        r.reply_ok();
        Ok(())
    }
    fn activate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let cameras: u8 = r.args().raw()?;
        let _ = several::<CAMERAS>(cameras)?;
        if cameras == 0 {
            for port in 0..PORTS {
                if self.ports[port].busy {
                    self.stop(m, port);
                }
                self.ports[port].active = false;
                m.timing.unschedule(self.vsync, port as u64);
            }
        }
        // The right one outside and the one inside share a port.
        match cameras & 0b11 {
            0b01 => self.connect(m, 0, 0),
            0b10 => self.connect(m, 0, 1),
            0b11 => {
                log::error!(target: "Service.CAM", "camera 0 and 1 can't be both activated");
                return Err(INVALID_ENUM);
            }
            _ => {}
        }
        if cameras & 0b100 != 0 {
            self.connect(m, 1, 2);
        }
        r.reply_ok();
        Ok(())
    }
    fn switch_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, context) = (several::<CAMERAS>(args.raw()?)?, single::<CONTEXTS>(args.raw()?)?);
        cameras.for_each(|camera| self.cameras[camera].current = context);
        r.reply_ok();
        Ok(())
    }
    fn flip_image(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, flip, contexts) = (args.raw()?, args.raw()?, args.raw()?);
        self.change(cameras, contexts, |context| choose(&mut context.flip, flip))?;
        r.reply_ok();
        Ok(())
    }
    fn set_detail_size(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let cameras = args.raw()?;
        let numbers: [u32; 6] = args.raw()?;
        let resolution = Resolution::new(numbers.map(|number| number as u16));
        self.change(cameras, args.raw()?, |context| context.resolution = resolution)?;
        r.reply_ok();
        Ok(())
    }
    fn set_size(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, size, contexts) = (args.raw()?, args.raw()?, args.raw()?);
        let resolution = size_of_number(size);
        self.change(cameras, contexts, |context| context.resolution = resolution.unwrap_or(context.resolution))?;
        r.reply_ok();
        Ok(())
    }
    fn set_frame_rate(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, rate) = (several::<CAMERAS>(args.raw()?)?, args.raw()?);
        cameras.for_each(|camera| choose(&mut self.cameras[camera].frame_rate, rate));
        r.reply_ok();
        Ok(())
    }
    fn set_effect(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, effect, contexts) = (args.raw()?, args.raw()?, args.raw()?);
        self.change(cameras, contexts, |context| choose(&mut context.effect, effect))?;
        r.reply_ok();
        Ok(())
    }
    fn set_output_format(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (cameras, format, contexts) = (args.raw()?, args.raw()?, args.raw()?);
        self.change(cameras, contexts, |context| choose(&mut context.format, format))?;
        r.reply_ok();
        Ok(())
    }
    fn synchronize_vsync_timing(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) SynchronizeVsyncTiming");
        r.reply_ok();
        Ok(())
    }
    fn get_latest_vsync_timing(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let port = single::<PORTS>(args.raw()?);
        let count = args.raw::<u32>()? as usize;
        let (code, timings) = match port {
            Ok(port) if count <= MAX_VSYNC_TIMINGS => {
                let mut timings: Vec<i64> = self.ports[port].vsync_timings.iter().copied().collect();
                timings.resize(count, 0);
                (ResultCode::SUCCESS, timings)
            }
            _ => (OUT_OF_RANGE, Vec::new()),
        };
        r.reply(code, 1, 2).static_buffer(0, bytemuck::cast_slice(&timings).to_vec());
        Ok(())
    }
    fn get_stereo_camera_calibration_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        // Of yuriks' 3DS. Games that use the calibration never come out of a loop if it is not valid.
        #[rustfmt::skip]
        let floats = [
            1.001776f32,  // Scale of the left picture to that of the right
            0.008322907,  // Rotation around Z
            -87.70484,    // Translation in X
            -7.640977,    // Translation in Y
            0.0,          // Rotation around X, not valid as the first word says
            0.0,          // Rotation around Y
            64.66875,     // Angle of view, right
            64.76067,     // Angle of view, left
            250.0,        // Distance to the chart
            35.0,         // Distance between the cameras
        ];
        let mut data = [0u32; 16];
        for (word, float) in data[1..].iter_mut().zip(floats) {
            *word = float.to_bits();
        }
        data[11] = 640 | 480 << 16;
        answer(r, Ok(data))
    }
    fn set_package_parameter_without_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) SetPackageParameterWithoutContext");
        r.reply_ok();
        Ok(())
    }
    fn set_package_parameter_with_context(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [cameras, contexts, flip, effect, size, ..]: [u8; 20] = r.args().raw()?;
        self.set_package(cameras, contexts, (flip, effect), size_of_number(size))?;
        r.reply_ok();
        Ok(())
    }
    fn set_package_parameter_with_context_detail(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [cameras, contexts, flip, effect]: [u8; 4] = args.raw()?;
        self.set_package(cameras, contexts, (flip, effect), Some(Resolution::new(args.raw()?)))?;
        r.reply_ok();
        Ok(())
    }
    fn get_suitable_y2r_standard_coefficient(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) GetSuitableY2rStandardCoefficient");
        answer(r, Ok(0u32))
    }
    fn play_shutter_sound(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CAM", "(STUBBED) PlayShutterSound: {}", r.args().raw::<u8>()?);
        r.reply_ok();
        Ok(())
    }
    fn driver_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        for (which, camera) in self.cameras.iter_mut().enumerate() {
            camera.current = 0;
            // As on a console. The frame rate stays.
            let flip = if which == 1 { Flip::Horizontal } else { Flip::None };
            camera.contexts = [DS_LCD, VGA].map(|size| Context { flip, resolution: SIZES[size], ..Context::NEW });
            self.devices[which] = Some(Device::open(m, which));
        }
        self.ports.iter_mut().for_each(|port| port.clear(m));
        self.initialized = true;
        r.reply_ok();
        Ok(())
    }
    fn driver_finalize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        (0..PORTS).for_each(|port| self.cancel(m, port));
        self.close();
        self.initialized = false;
        r.reply_ok();
        Ok(())
    }
}

/// A number without a size leaves the size as it was. The C++ reads past its table.
fn size_of_number(number: u8) -> Option<Resolution> {
    let size = SIZES.get(usize::from(number));
    if size.is_none() {
        log::error!(target: "Service.CAM", "There is no size {number}");
    }
    size.copied()
}

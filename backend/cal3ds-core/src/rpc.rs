// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-rpc`: UDP scripting/RPC server.
// Ported from azahar-rf src/core/rpc/. Copyright Citra / Azahar Emulator Project contributors.
//!
//! Scripts over UDP: memory, process list, screenshots, states, input and the free camera. `dist/scripting/AzaharRPC.py` of
//! azahar-rf is a client.
//!
//! A thread receives. It passes requests on to the emulation thread, which handles them between frames
//! (`ENABLE_SCRIPTING_SYNC` of the C++), and answers by itself only what reads the server's own picture. A picture is waited
//! for and encoded on one more thread.

use cal3ds_api::VAddr;
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::{Display, HostCommand};
use cal3ds_api::regions::{
    HEAP_VADDR, HEAP_VADDR_END, LINEAR_HEAP_VADDR, LINEAR_HEAP_VADDR_END, N3DS_EXTRA_RAM_VADDR,
    N3DS_EXTRA_RAM_VADDR_END, PROCESS_IMAGE_VADDR, PROCESS_IMAGE_VADDR_END,
};
use cal3ds_api::settings::LayoutOption;
use cal3ds_hle::hid::{Hid, InputOverride};
use cal3ds_kernel::Kernel;
use cal3ds_kernel::process::{CodeSet, Process};
use cal3ds_mem::AddressSpace;
use cal3ds_video::layout::FramebufferLayout;
use parking_lot::Mutex;
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::system::Backend;
use packet::{Envelope, HEADER_SIZE, InputInfo, MAX_DATA, Packet, ScreenshotResult, perf_info, screenshot_flag};

mod packet;

const PORT: u16 = 45987;
const MAX_SCREENSHOT_SCALE: u32 = 10;
/// Without frames, such as while the emulation is paused, there is no picture.
const SCREENSHOT_PATIENCE: Duration = Duration::from_secs(10);
/// How soon the thread that waits for a picture sees that the server closes.
const STOP_INTERVAL: Duration = Duration::from_millis(50);

/// A script sends its next request once it has the reply to the last. The C++ answers while it waits for the time of the
/// next frame; here the emulation thread looks for the next request for this long after each, or a script could do one
/// thing per frame.
const LINGER: Duration = Duration::from_micros(500);
/// The most that takes of a frame.
const BUDGET: Duration = Duration::from_millis(4);

/// The last picture, which the client reads in pieces.
#[derive(Default)]
struct Picture {
    /// One is being taken or encoded.
    pending: bool,
    data: Vec<u8>,
}

/// What the threads share.
struct Link {
    socket: UdpSocket,
    stop: AtomicBool,
    picture: Mutex<Picture>,
}

pub struct RpcServer {
    link: Arc<Link>,
    requests: Receiver<(Envelope, Packet)>,
    /// Whose memory is read and written. `None`: of the one that runs.
    selected: Option<u32>,
    /// A state was asked for at the last poll. It is saved or loaded right after the next one.
    waits_for_state: bool,
    listener: Option<JoinHandle<()>>,
    encoder: Option<JoinHandle<()>>,
}

/// In `Machine::ext`: this console has been served. A reset makes a new one, and its processes have other numbers.
struct Served;

impl RpcServer {
    /// On the loopback address only.
    pub fn listen() -> io::Result<Self> {
        Self::listen_on(PORT)
    }
    fn listen_on(port: u16) -> io::Result<Self> {
        // ponytail: buffers of the system's size, which hold a request of any size or two. The C++ asks for four; that
        // takes `socket2`, and matters only for a client that does not wait for replies.
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port))?;
        let link = Arc::new(Link { socket, stop: AtomicBool::new(false), picture: Mutex::default() });
        let (sender, requests) = channel();
        let listener = thread::Builder::new().name("RPC".into()).spawn({
            let link = link.clone();
            move || link.receive(&sender)
        })?;
        log::info!("RPC server started");
        Ok(Self { link, requests, selected: None, waits_for_state: false, listener: Some(listener), encoder: None })
    }

    fn space(&self, kernel: &Kernel, cores: usize) -> Option<AddressSpace> {
        let id = match self.selected {
            Some(id) => {
                let process = kernel.process_by_id(id);
                if process.is_none() {
                    log::error!("The selected process does not exist");
                }
                process?
            }
            None => {
                log::error!("No target process selected, memory access may be invalid");
                // A core that never ran a program leaves the one of the core before it in place.
                kernel.current_process().or_else(|| (0..cores).find_map(|core| kernel.process_on(core)))?
            }
        };
        Some(kernel.get::<Process>(id)?.vm.space.clone())
    }
}

impl Drop for RpcServer {
    /// No replies after this.
    fn drop(&mut self) {
        self.link.stop.store(true, Relaxed);
        if let Some(encoder) = self.encoder.take() {
            _ = encoder.join();
        }
        // An empty datagram wakes the thread. A timeout on the socket would not do: on Windows one that runs out can take
        // a datagram with it.
        let Some(listener) = self.listener.take() else { return };
        for _ in 0..200 {
            if let Ok(address) = self.link.socket.local_addr() {
                _ = self.link.socket.send_to(&[], address);
            }
            thread::sleep(Duration::from_millis(1));
            if listener.is_finished() {
                _ = listener.join();
                return;
            }
        }
        log::error!("The RPC server does not stop");
    }
}

impl Link {
    fn receive(&self, requests: &Sender<(Envelope, Packet)>) {
        // One more, so that a longer datagram is not taken for one of the largest size.
        let mut buffer = vec![0; HEADER_SIZE + MAX_DATA + 1];
        loop {
            let (datagram, from) = match self.socket.recv_from(&mut buffer) {
                _ if self.stop.load(Relaxed) => return,
                Ok((size, from)) => (&buffer[..size], from),
                Err(error) => {
                    // Windows also reports here that a client did not wait for its reply.
                    log::warn!("Failed to receive data on the UDP socket: {error}");
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            if !(HEADER_SIZE..=HEADER_SIZE + MAX_DATA).contains(&datagram.len()) {
                log::warn!("Received a message of a wrong size: {}", datagram.len());
                continue;
            }
            let Some((envelope, data)) = Envelope::read(datagram, from) else { continue };
            log::debug!("Received {envelope:?} with {} bytes", data.len());
            match envelope.packet(data) {
                None => self.reply(&envelope, &[]),
                Some(Packet::ReadScreenshot { offset, len }) => {
                    let picture = self.picture.lock();
                    let data = picture.data.get(offset as usize..).filter(|_| !picture.pending).unwrap_or_default();
                    self.reply(&envelope, &data[..data.len().min(len as usize)]);
                }
                Some(packet) => _ = requests.send((envelope, packet)),
            }
        }
    }

    fn reply(&self, envelope: &Envelope, data: &[u8]) {
        match self.socket.send_to(&envelope.reply(data), envelope.from) {
            Ok(_) => log::debug!("Sent the reply to {envelope:?} with {} bytes", data.len()),
            Err(error) => log::warn!("Failed to send a reply: {error}"),
        }
    }

    /// Waits for the picture, keeps it for the client and answers.
    fn finish_screenshot(&self, envelope: &Envelope, picture: &Receiver<Screenshot>, raw: bool) {
        let deadline = Instant::now() + SCREENSHOT_PATIENCE;
        let shot = loop {
            match picture.recv_timeout(STOP_INTERVAL) {
                Ok(shot) => break Some(shot),
                Err(RecvTimeoutError::Timeout) if !self.stop.load(Relaxed) && Instant::now() < deadline => {}
                Err(_) => break None,
            }
        };
        let (mut result, mut size, mut data) = (ScreenshotResult::Timeout, (0, 0), Vec::new());
        if let Some(shot) = shot {
            let rgb: Vec<u8> = shot.rgba.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
            match if raw { Ok(rgb) } else { encode(shot.width, shot.height, &rgb) } {
                Ok(done) => (result, size, data) = (ScreenshotResult::Success, (shot.width, shot.height), done),
                Err(error) => {
                    log::error!("Failed to encode a screenshot: {error}");
                    result = ScreenshotResult::EncodeFailed;
                }
            }
        } else {
            log::error!("Timed out waiting for a screenshot");
        }
        let info = result.info(size.0, size.1, data.len() as u32);
        *self.picture.lock() = Picture { pending: false, data };
        self.reply(envelope, &info);
    }
}

fn encode(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgb)?;
    writer.finish()?;
    Ok(data)
}

/// Both ends of a region count, as in the C++.
fn may_write(addr: u32) -> bool {
    [
        PROCESS_IMAGE_VADDR..=PROCESS_IMAGE_VADDR_END,
        HEAP_VADDR..=HEAP_VADDR_END,
        LINEAR_HEAP_VADDR..=LINEAR_HEAP_VADDR_END,
        N3DS_EXTRA_RAM_VADDR..=N3DS_EXTRA_RAM_VADDR_END,
    ]
    .iter()
    .any(|region| region.contains(&addr))
}

fn process_list(kernel: &Kernel, start: u32, max: u32) -> Vec<u8> {
    const ENTRY: usize = 0x14;
    let most = (max as usize).min((MAX_DATA - 4) / ENTRY);
    let mut entries = Vec::new();
    for process in kernel.memory.processes.iter().skip(start as usize).take(most) {
        let process = kernel.get::<Process>(process.id()).expect("the list holds processes");
        let code = kernel.get::<CodeSet>(process.code_set.id()).expect("a process has a code set");
        let mut name = [0; 8];
        let len = code.name.len().min(name.len());
        name[..len].copy_from_slice(&code.name.as_bytes()[..len]);
        entries.extend(process.id.to_le_bytes());
        entries.extend(code.program_id.to_le_bytes());
        entries.extend(name);
    }
    [&((entries.len() / ENTRY) as u32).to_le_bytes()[..], &entries].concat()
}

impl Backend {
    /// Between frames.
    pub(crate) fn poll_rpc(&mut self) {
        let Some(mut rpc) = self.rpc.take() else { return };
        if self.machine.ext.get::<Served>().is_none() {
            self.machine.ext.insert(Served);
            rpc.selected = None;
        }
        // What comes after a state is served once that is done: a load would undo it, and a save would have it in it.
        if std::mem::take(&mut rpc.waits_for_state) {
            self.rpc = Some(rpc);
            return;
        }
        let start = Instant::now();
        let mut last: Option<Instant> = None;
        loop {
            if let Ok((envelope, packet)) = rpc.requests.try_recv() {
                self.serve(&mut rpc, envelope, packet);
                last = Some(Instant::now());
            } else if last.is_none_or(|last| last.elapsed() > LINGER) {
                break;
            } else {
                // Not a sleep, which can take a whole frame on Windows.
                thread::yield_now();
            }
            if rpc.waits_for_state || start.elapsed() > BUDGET {
                break;
            }
        }
        self.rpc = Some(rpc);
    }

    fn serve(&mut self, rpc: &mut RpcServer, envelope: Envelope, packet: Packet) {
        let (m, cores) = (&mut self.machine, self.cores.len());
        let data = match packet {
            Packet::ReadMemory { addr, len } => match rpc.space(&m.kernel, cores) {
                Some(space) => {
                    let mut data = vec![0; len as usize];
                    space.read_block(VAddr(addr), &mut data);
                    data
                }
                None => Vec::new(),
            },
            Packet::WriteMemory { addr, data } => {
                if may_write(addr) {
                    if let Some(space) = rpc.space(&m.kernel, cores) {
                        space.write_block(VAddr(addr), &data);
                    }
                    // It may be code.
                    m.kernel.code_changes.push((VAddr(addr), data.len() as u32));
                }
                Vec::new()
            }
            Packet::ProcessList { start, max } => process_list(&m.kernel, start, max),
            Packet::GetProcess => rpc.selected.unwrap_or(u32::MAX).to_le_bytes().into(),
            Packet::SetProcess(id) => {
                rpc.selected = (id != u32::MAX).then_some(id);
                Vec::new()
            }
            Packet::TakeScreenshot { scale, flags } => {
                if let Err(result) = self.take_screenshot(rpc, envelope, scale, flags) {
                    rpc.link.reply(&envelope, &result.info(0, 0, 0));
                }
                return;
            }
            Packet::ReadScreenshot { .. } => unreachable!("the receiving thread answers it"),
            Packet::PerfStats { mode } => match mode {
                0 => perf_info(&m.perf.last()),
                1 => perf_info(&self.perf()),
                _ => Vec::new(),
            },
            Packet::FreeCamera { matrix, skip_2d } => {
                m.gpu.set_free_camera(&matrix, skip_2d);
                Vec::new()
            }
            Packet::State { load, slot } => {
                let accepted = slot < 11;
                if accepted {
                    let command = if load { HostCommand::LoadState } else { HostCommand::SaveState };
                    _ = self.sender.send(command(slot));
                    rpc.waits_for_state = true;
                }
                u32::from(accepted).to_le_bytes().into()
            }
            Packet::SetInput(InputInfo { buttons, home, power, touch, circle_pad }) => {
                let input = InputOverride { buttons, home, power, touch, circle_pad };
                m.with::<Hid, _>(|hid, _| hid.set_input_override(input));
                Vec::new()
            }
        };
        rpc.link.reply(&envelope, &data);
    }

    /// The reply comes later, once there is a picture. An error is still to be told.
    fn take_screenshot(
        &mut self,
        rpc: &mut RpcServer,
        envelope: Envelope,
        scale: u32,
        flags: u32,
    ) -> Result<(), ScreenshotResult> {
        let [secondary, raw] =
            [screenshot_flag::SECONDARY_WINDOW, screenshot_flag::RAW_RGB].map(|bit| flags & bit != 0);
        if flags & !(screenshot_flag::SECONDARY_WINDOW | screenshot_flag::RAW_RGB) != 0 || scale > MAX_SCREENSHOT_SCALE
        {
            return Err(ScreenshotResult::InvalidArgument);
        }
        if rpc.link.picture.lock().pending {
            return Err(ScreenshotResult::Busy);
        }
        let (settings, paused) = (self.machine.settings.clone(), self.paused);
        let (sender, picture) = channel();
        let done = Box::new(move |shot| _ = sender.send(shot));
        self.video.with_core(|core| {
            let layout = |own: u32| {
                let scale = if scale == 0 { own } else { scale };
                FramebufferLayout::from_scale(scale.max(1), secondary, false, &settings)
            };
            let Some(state) = core.renderer.frame_state() else {
                // The software renderer of the C++ gives no pictures at all. This one does, but not of a second window.
                if secondary && settings.layout_option == LayoutOption::SingleScreen && !settings.swap_screen {
                    return Err(ScreenshotResult::Unsupported);
                }
                let layout = layout(1);
                core.renderer.screenshot(layout.width, layout.height, done);
                return Ok(());
            };
            if state.requests.screenshot.is_some() {
                return Err(ScreenshotResult::Busy);
            }
            // The scale is no whole number.
            let layout = layout(state.resolution_scale(&settings).rounded_up());
            state.request_screenshot(layout, done);
            if paused {
                // No frame comes. The C++ lets the client wait until its patience is over.
                core.renderer.redraw(Display::Primary);
            }
            Ok(())
        })?;

        *rpc.link.picture.lock() = Picture { pending: true, data: Vec::new() };
        if let Some(last) = rpc.encoder.take() {
            // It has cleared `pending`, so only its reply is left.
            _ = last.join();
        }
        let link = rpc.link.clone();
        rpc.encoder = Some(thread::spawn(move || link.finish_screenshot(&envelope, &picture, raw)));
        Ok(())
    }
}

#[cfg(test)]
mod tests;

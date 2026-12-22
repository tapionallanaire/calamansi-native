// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/gsp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-gsp`: gsp::Gpu and gsp::Lcd services (GX queue, interrupts, GPU rights, VRAM save area).
//!
//! `gsp::Gpu` and `gsp::Lcd`: the command queue to the GPU, its interrupts and the framebuffers.
//! `Gsp::create` sets `Hooks::gpu_interrupt`.
//!
//! What this module expects of others:
//!
//! - `GpuPort::apply_settings`, which names the title, comes right before `disk_resources_load_crashed` and
//!   `switch_disk_resources`.
//! - `GpuPort::submit` of a [`GxCommand::Dma`] only raises the interrupt. The copy is done here, since it goes through the
//!   memory of a process, which the GPU does not know.
//! - The run loop calls [`Gsp::show_framebuffers`] right before `GpuPort::vblank`.
//! - The run loop takes [`ShaderCacheCrash`] after a slice, and Run-Ahead keeps [`HiddenFrames`] in the machine.
//! - After a state was loaded, [`Module::loaded`] gives the GPU the settings and shaders of the title that draws.

#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use cal3ds_api::gpu::{FRAME_TICKS, FillUnit, GpuWait, GspInterrupt, GxCommand, RaisedInterrupt};
use cal3ds_api::regions::{
    LINEAR_HEAP_VADDR, LINEAR_HEAP_VADDR_END, N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_VADDR_END, NEW_LINEAR_HEAP_VADDR,
    NEW_LINEAR_HEAP_VADDR_END, VRAM_PADDR, VRAM_SIZE, VRAM_VADDR, VRAM_VADDR_END,
};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, PAddr, ResultCode, State,
    StateError, StateReader, StateWriter, VAddr,
};
use cal3ds_common::hitch_tracker::{GpuCall, note_command_list_done, note_game_frame, note_gpu_calls};
use cal3ds_common::settings::{Hack, is_listed};
use cal3ds_common::speculation;
use cal3ds_kernel::errors::INVALID_HANDLE;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy, Target};
use cal3ds_kernel::ipc::{Request, Wake};
use cal3ds_kernel::objects::{Event, Thread, WakeReason};
use cal3ds_kernel::perf::PerfSpan;
use cal3ds_kernel::process::{CodeSet, Process, RegionId, perm};
use cal3ds_kernel::timing::{EventId, cycles_to_ns, ns_to_cycles};
use cal3ds_kernel::{Kernel, Machine};
use cal3ds_mem::AddressSpace;
use std::collections::VecDeque;
use std::time::Duration;

/// One buffer of a screen, as the guest writes it to shared memory.
pub use cal3ds_api::gpu::FramebufferInfo as FrameBufferInfo;

const fn gx(description: u32, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
    ResultCode::new(description, ErrorModule::GX, summary, level)
}
/// 0xD8202A06. Also for the save area of video memory without the flag for it.
const NO_PERMISSION: ResultCode = gx(518, ErrorSummary::NothingHappened, ErrorLevel::Permanent);
/// 0x2A07, no error.
const FIRST_INITIALIZATION: ResultCode = gx(519, ErrorSummary::Success, ErrorLevel::Success);
/// 0x01202A08, no error.
const FORCE_MODE_CANCELED: ResultCode = gx(520, ErrorSummary::Canceled, ErrorLevel::Success);
/// 0x2BEB, no error.
const ALREADY_DONE: ResultCode = gx(ErrorDescription::AlreadyDone as u32, ErrorSummary::Success, ErrorLevel::Success);
/// 0xC8402BF0
const GPU_RIGHT_BUSY: ResultCode = gx(ErrorDescription::Busy as u32, ErrorSummary::WouldBlock, ErrorLevel::Status);
/// 0xE0E02BF5
const INVALID_BUFFER: ResultCode =
    gx(ErrorDescription::InvalidAddress as u32, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
/// 0xE0E02BE8
const INVALID_PRIORITY: ResultCode =
    gx(ErrorDescription::InvalidSection as u32, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
/// 0xE0C02BF4
const NOT_SUPPORTED: ResultCode =
    gx(ErrorDescription::NotImplemented as u32, ErrorSummary::NotSupported, ErrorLevel::Usage);
/// 0xE0E02A01
const REGS_OUT_OF_RANGE: ResultCode = gx(513, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
/// 0xE0E02BF2
const REGS_MISALIGNED: ResultCode =
    gx(ErrorDescription::MisalignedSize as u32, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
/// 0xE0E02BEC
const REGS_INVALID_SIZE: ResultCode =
    gx(ErrorDescription::InvalidSize as u32, ErrorSummary::InvalidArgument, ErrorLevel::Usage);

/// The GPU's registers, and where commands that name one by its offset stop.
const REGS_BEGIN: u32 = 0x1EB0_0000;
const REGS_LEN: u32 = 0x42_0000;
/// The module of the console takes no more bytes of registers at once.
const MAX_REGS_SIZE: u32 = 0x80;

/// Threads of the module, and with them clients.
const MAX_CLIENTS: usize = 4;
const SHARED_MEMORY_SIZE: u32 = 0x1000;
/// Bit of the flags of `RegisterInterruptRelayQueue`: the client may use `SaveVramSysArea`.
const ALLOW_SAVE_VRAM: u32 = 1;

/// Loading the shaders of the title that gets the GPU right crashed the emulator the last time (`ErrorShaderCacheCrash`).
/// In [`Machine::ext`] for the run loop, which stops after the slice, before it runs more events, and asks the user. If
/// the game goes on, its shaders are loaded all the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderCacheCrash {
    pub title_id: u64,
}

/// In [`Machine::ext`] while Run-Ahead plays frames that are not shown (`GpuPort::set_run_ahead_suppressed`): their buffer
/// swaps are no frames of the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenFrames;

/// Queue of interrupts for a client, at `0x40 * client` in shared memory.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct RelayQueue {
    /// The next one for the program to take.
    index: u8,
    count: u8,
    error: u8,
    /// Bit 0: no interrupts of the screens.
    config: u8,
    /// Interrupts of the two screens that did not get in.
    missed: [u32; 2],
    slots: [u8; RelayQueue::SLOTS],
}
impl RelayQueue {
    const SLOTS: usize = 0x34;
    /// From here on those of the screens are only counted.
    const PDC_LIMIT: u8 = 0x20;
    const FULL: u8 = 1;

    fn at(client: usize) -> u32 {
        size_of::<Self>() as u32 * client as u32
    }
    fn push(&mut self, id: GspInterrupt) -> bool {
        if usize::from(self.count) >= Self::SLOTS {
            self.error = Self::FULL;
            return false;
        }
        self.slots[usize::from(self.index.wrapping_add(self.count)) % Self::SLOTS] = id as u8;
        self.count += 1;
        true
    }
}
const _: () = assert!(size_of::<RelayQueue>() == 0x40);

/// Buffers that a client wants to be shown, for each screen, behind the queues of interrupts.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct FramebufferUpdate {
    index: u8,
    dirty: u8,
    pad: u16,
    info: [FrameBufferInfo; 2],
    pad2: u32,
}
impl FramebufferUpdate {
    fn at(client: usize, screen: usize) -> u32 {
        0x200 + (2 * client + screen) as u32 * size_of::<Self>() as u32
    }
}
const _: () = assert!(size_of::<FramebufferUpdate>() == 0x40);

/// Queue of GX commands of a client: a head of 0x20 bytes and 15 commands.
struct CommandQueue;
impl CommandQueue {
    const STOPPED: u8 = 0x01;
    const COMMAND_FAILED: u8 = 0x80;

    fn at(client: usize) -> u32 {
        0x800 + client as u32 * 0x200
    }
}

/// A GX command from the queue. `None` for a number that does not exist.
fn decode(words: &[u32; 8]) -> Option<GxCommand> {
    let v = |index: usize| VAddr(words[index]);
    Some(match words[0] as u8 {
        0 => GxCommand::Dma { src: v(1), dst: v(2), len: words[3] },
        1 => GxCommand::CommandList { addr: v(1), len: words[2], flags: words[3], flush: words[7] != 0 },
        2 => GxCommand::Fill([
            FillUnit { start: v(1), value: words[2], end: v(3), control: words[7] as u16 },
            FillUnit { start: v(4), value: words[5], end: v(6), control: (words[7] >> 16) as u16 },
        ]),
        3 => GxCommand::DisplayTransfer { src: v(1), dst: v(2), src_dim: words[3], dst_dim: words[4], flags: words[5] },
        4 => GxCommand::TextureCopy {
            src: v(1),
            dst: v(2),
            len: words[3],
            src_gap: words[4],
            dst_gap: words[5],
            flags: words[6],
        },
        5 => GxCommand::CacheFlush([(v(1), words[2]), (v(3), words[4]), (v(5), words[6])]),
        _ => return None,
    })
}

/// A session with `gsp::Gpu`. In the module of the console each has a thread; the number of that is the index here.
struct Client {
    session: ObjId,
    interrupt_event: Option<KRef>,
    registered: bool,
    relay_flags: u32,
    /// Ends `SaveVramSysArea` or `RestoreVramSysArea` at the next VBlank of the bottom screen.
    on_vblank: Option<KRef>,
}

/// Who sleeps in `AcquireRight`.
struct Waiter {
    client: usize,
    thread: ObjId,
    force: bool,
    title_id: u64,
    event: KRef,
}

/// Interrupts on their way, so that the GPU seems to take its time. The console has nothing like it.
struct PendingInterrupts {
    head: usize,
    /// Interrupt and client.
    slots: Vec<Option<(GspInterrupt, usize)>>,
}
impl PendingInterrupts {
    const SIZE: usize = 512;

    fn push(&mut self, id: GspInterrupt, client: usize) -> Option<usize> {
        let at = self.head;
        if self.slots[at].is_some() {
            return None;
        }
        self.slots[at] = Some((id, client));
        self.head = (at + 1) % Self::SIZE;
        Some(at)
    }
    fn pop(&mut self, at: usize) -> Option<(GspInterrupt, usize)> {
        self.slots.get_mut(at)?.take()
    }
}
impl Default for PendingInterrupts {
    fn default() -> Self {
        Self { head: 0, slots: vec![None; Self::SIZE] }
    }
}

const INTERRUPTS: [GspInterrupt; 7] = [
    GspInterrupt::Psc0,
    GspInterrupt::Psc1,
    GspInterrupt::Pdc0,
    GspInterrupt::Pdc1,
    GspInterrupt::Ppf,
    GspInterrupt::P3d,
    GspInterrupt::Dma,
];

/// Time of the last work and of all, in nanoseconds, by interrupt.
#[derive(Default)]
struct PerfLog {
    enabled: bool,
    times: [[u32; 2]; INTERRUPTS.len()],
}
impl PerfLog {
    fn note(&mut self, id: GspInterrupt, ns: u64) {
        if self.enabled {
            let [last, sum] = &mut self.times[id as usize];
            *last = ns as u32;
            // An overflow is normal.
            *sum = sum.wrapping_add(ns as u32);
        }
    }
}

/// Copies of video memory for `SaveVramSysArea`, which goes two steps down and `RestoreVramSysArea` two steps up again.
/// What the steps mean is not known; they and their banks are from the module of the console.
#[derive(Default)]
struct VramBackup {
    step: usize,
    banks: [Vec<u8>; Self::BANKS],
}
impl VramBackup {
    const BANK_SIZE: u32 = 0x8_0000;
    const BANKS: usize = (VRAM_SIZE / Self::BANK_SIZE) as usize;
    const BANKS_OF_STEP: [&'static [usize]; 2] = [&[3, 4, 5, 9, 10, 11], &[7, 8]];

    fn addr(bank: usize) -> u32 {
        bank as u32 * Self::BANK_SIZE
    }
    /// Does nothing if this is not the next step.
    fn save(&mut self, m: &Machine, space: &AddressSpace, step: usize) {
        if self.step != step {
            return;
        }
        self.step = step + 1;
        if speculation::is_active() {
            return speculation::note_abort();
        }
        for &bank in Self::BANKS_OF_STEP[step] {
            space.flush_gpu(VAddr(VRAM_VADDR + Self::addr(bank)), Self::BANK_SIZE, false);
            self.banks[bank].resize(Self::BANK_SIZE as usize, 0);
            if let Some(vram) = m.mem.phys(PAddr(VRAM_PADDR + Self::addr(bank)), Self::BANK_SIZE) {
                vram.copy_to(0, &mut self.banks[bank]);
            }
        }
    }
    fn restore(&mut self, m: &Machine, step: usize) {
        if self.step != step + 1 {
            return;
        }
        self.step = step;
        if speculation::is_active() {
            return speculation::note_abort();
        }
        for &bank in Self::BANKS_OF_STEP[step] {
            // Six megabytes in all, so not kept for the next time.
            let data = std::mem::take(&mut self.banks[bank]);
            if let Some(mut vram) = m.mem.begin_write(PAddr(VRAM_PADDR + Self::addr(bank)), data.len() as u32) {
                vram.write(0, &data);
            }
        }
    }
}

const FRAMEBUFFER_WIDTH: u32 = 240;
/// Rows of the two screens as they are in memory, on their side.
const FRAMEBUFFER_ROWS: [u32; 2] = [400, 320];
/// Where `SaveVramSysArea` puts the pictures in video memory: top left, top right, bottom.
const SAVED_TOP_LEFT: u32 = 0x27_3000;
const SAVED_TOP_RIGHT: u32 = 0x2B_9800;
const SAVED_BOTTOM: u32 = 0x4C_7800;

/// Copies the picture at `src`, or clears if there is none, to `dst` in video memory.
fn capture(m: &Machine, space: &AddressSpace, dst: u32, src: Option<VAddr>, stride: u32, dst_stride: u32, rows: u32) {
    let width = stride.min(dst_stride) as usize;
    let picture = match src {
        Some(src) => {
            // As one piece from where the first row is.
            let len = u64::from(stride) * u64::from(rows - 1) + width as u64;
            let picture = u32::try_from(len).ok().and_then(|len| m.mem.phys(space.to_phys(src)?, len));
            let Some(picture) = picture else {
                return log::warn!("Cannot find the framebuffer {src:?} to capture, skipping the screen");
            };
            space.flush_gpu(src, len as u32, false);
            Some(picture)
        }
        None => None,
    };
    let Some(mut out) = m.mem.begin_write(PAddr(VRAM_PADDR + dst), dst_stride * rows) else { return };
    let mut row = vec![0; dst_stride as usize];
    for y in 0..rows as usize {
        // What the picture is too narrow for stays as it is.
        let part = match picture {
            Some(picture) => {
                picture.copy_to(y * stride as usize, &mut row[..width]);
                &row[..width]
            }
            None => &row[..],
        };
        out.write(y * dst_stride as usize, part);
    }
}

pub struct Gsp {
    shared_memory: KRef,
    /// By number of the thread that the module would have for it.
    clients: [Option<Client>; MAX_CLIENTS],
    /// Who has the GPU right, and which thread asked for it.
    right: Option<(usize, ObjId)>,
    waiters: VecDeque<Waiter>,
    /// Threads that wake in `AcquireRight` without the right.
    canceled: Vec<ObjId>,
    /// Titles whose shaders are loaded once the run loop has told the user of a crash, and who sleeps until then.
    deferred_switches: VecDeque<(u64, KRef)>,
    /// Since the first forced `AcquireRight`. From then on one without force does not give the right, until the system
    /// starts again.
    force_mode: bool,
    reset_by_force: bool,
    registered_before: bool,
    /// The title that draws needs texture copies that take long.
    delay_texture_copy: bool,
    pending: PendingInterrupts,
    perf_log: PerfLog,
    /// The console keeps copies too, and refreshes one only if its buffer in shared memory is marked.
    framebuffers: [FrameBufferInfo; 2],
    /// Show it at the next VBlank, even if it is not new.
    force_swap: [bool; 2],
    vram_backup: VramBackup,
    interrupt_due: EventId,
    switch_due: EventId,
}
impl Module for Gsp {
    const NAME: &'static str = "GSP";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "gsp::Gpu", kind: PortKind::Service, max_sessions: MAX_CLIENTS as u32, commands: GSP_GPU },
        Port { name: "gsp::Lcd", kind: PortKind::Service, max_sessions: 10, commands: GSP_LCD },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        let rw = perm::READ | perm::WRITE;
        let (base, name) = (RegionId::Base, "GSP:SharedMemory");
        let shared_memory = m.kernel.create_shared_memory(None, SHARED_MEMORY_SIZE, rw, rw, VAddr(0), base, name);
        let interrupt_due = m.register_event("GSPPendingInterrupt", |m, slot, _| {
            m.with::<Gsp, _>(|gsp, m| {
                if let Some((id, client)) = gsp.pending.pop(slot as usize) {
                    gsp.queue_interrupt(m, id, client);
                }
            });
        });
        let switch_due = m.register_event("GSPDeferredDiskResourcesSwitch", |m, _, _| {
            m.with::<Gsp, _>(|gsp, m| {
                if let Some((title_id, event)) = gsp.deferred_switches.pop_front() {
                    m.gpu.switch_disk_resources(title_id);
                    m.signal(event.id());
                }
            });
        });
        m.hooks.gpu_interrupt = Some(|m, raised| {
            if m.with::<Gsp, _>(|gsp, m| gsp.signal_interrupt(m, raised)).is_none() {
                log::error!("{raised:?} is lost: gsp is busy");
            }
        });
        Self {
            shared_memory: shared_memory.expect("no memory for GSP"),
            clients: Default::default(),
            right: None,
            waiters: VecDeque::new(),
            canceled: Vec::new(),
            deferred_switches: VecDeque::new(),
            force_mode: false,
            reset_by_force: false,
            registered_before: false,
            delay_texture_copy: false,
            pending: PendingInterrupts::default(),
            perf_log: PerfLog::default(),
            framebuffers: Default::default(),
            force_swap: [false; 2],
            vram_backup: VramBackup::default(),
            interrupt_due,
            switch_due,
        }
    }

    fn connected(&mut self, _: &mut Machine, target: Target, session: ObjId) {
        if target.port != 0 {
            return;
        }
        match self.clients.iter_mut().find(|client| client.is_none()) {
            Some(free) => {
                *free =
                    Some(Client { session, interrupt_event: None, registered: false, relay_flags: 0, on_vblank: None });
            }
            None => log::error!("All GSP threads are in use"),
        }
    }
    fn closed(&mut self, m: &mut Machine, _: Target, session: ObjId) {
        // None for `gsp::Lcd`.
        let Ok(index) = self.client_of(session) else { return };
        let client = self.clients[index].take();
        self.waiters.retain(|waiter| waiter.client != index);
        self.release(m, index);
        for screen in 0..2 {
            let mut update: FramebufferUpdate = self.shared(m, FramebufferUpdate::at(index, screen));
            (update.index, update.dirty, update.pad) = (0, 0, 0);
            update.info.iter_mut().for_each(|info| info.left = VAddr(0));
            self.set_shared(m, FramebufferUpdate::at(index, screen), &update);
        }
        if client.is_some_and(|client| client.relay_flags & ALLOW_SAVE_VRAM != 0) {
            self.vram_backup = VramBackup::default();
        }
    }
    /// The reply is written before the thread sleeps. Only for a wait that ends without the right it is another one.
    fn woken(&mut self, _: &mut Machine, r: &mut Request, _: Wake, _: WakeReason) -> KResult {
        match self.canceled.iter().position(|thread| *thread == r.thread) {
            Some(at) => {
                self.canceled.swap_remove(at);
                Err(FORCE_MODE_CANCELED)
            }
            None => Ok(()),
        }
    }
    fn loaded(&mut self, m: &mut Machine) {
        let process = self.right.and_then(|(_, thread)| Some(m.kernel.get::<Thread>(thread)?.owner));
        if let Some(title_id) = process.and_then(|process| title_of(&m.kernel, process)) {
            m.gpu.apply_settings(&m.settings, title_id);
            m.gpu.switch_disk_resources(title_id);
        }
    }
}

fn title_of(kernel: &Kernel, process: ObjId) -> Option<u64> {
    let code_set = kernel.get::<Process>(process)?.code_set.id();
    Some(kernel.get::<CodeSet>(code_set)?.program_id)
}

const SECTION: [u8; 4] = *b"GSP ";
const VERSION: u16 = 1;

impl State for Gsp {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, VERSION, |w| {
            w.object(Some(&self.shared_memory));
            for client in &self.clients {
                w.flag(client.is_some());
                if let Some(Client { session, interrupt_event, registered, relay_flags, on_vblank }) = client {
                    w.pod(session);
                    w.object(interrupt_event.as_ref());
                    w.flag(*registered);
                    w.pod(relay_flags);
                    w.object(on_vblank.as_ref());
                }
            }
            w.flag(self.right.is_some());
            if let Some((client, thread)) = self.right {
                w.pod(&(client as u8));
                w.pod(&thread);
            }
            w.pod(&(self.waiters.len() as u32));
            for Waiter { client, thread, force, title_id, event } in &self.waiters {
                w.pod(&(*client as u8));
                w.pod(thread);
                w.flag(*force);
                w.pod(title_id);
                w.object(Some(event));
            }
            w.slice(&self.canceled);
            w.pod(&(self.deferred_switches.len() as u32));
            for (title_id, event) in &self.deferred_switches {
                w.pod(title_id);
                w.object(Some(event));
            }
            let flags = [self.force_mode, self.reset_by_force, self.registered_before, self.delay_texture_copy];
            flags.into_iter().chain(self.force_swap).chain([self.perf_log.enabled]).for_each(|flag| w.flag(flag));
            // There are few, and a checkpoint is taken in each frame.
            let pending = self.pending.slots.iter().enumerate();
            let pending: Vec<[u16; 3]> = pending
                .filter_map(|(at, slot)| slot.map(|(id, client)| [at as u16, id as u16, client as u16]))
                .collect();
            w.slice(&pending);
            w.pod(&(self.pending.head as u16));
            w.pod(&self.perf_log.times);
            w.pod(&self.framebuffers);
            w.pod(&(self.vram_backup.step as u8));
            self.vram_backup.banks.iter().for_each(|bank| w.slice(bank));
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let (interrupt_due, switch_due) = (self.interrupt_due, self.switch_due);
        *self = r.section(SECTION, |r, version| {
            if version != VERSION {
                return Err(StateError::Version { found: version, want: VERSION });
            }
            let shared_memory = object(r)?;
            let mut clients: [Option<Client>; MAX_CLIENTS] = Default::default();
            for client in &mut clients {
                if r.flag()? {
                    *client = Some(Client {
                        session: r.pod()?,
                        interrupt_event: r.object()?,
                        registered: r.flag()?,
                        relay_flags: r.pod()?,
                        on_vblank: r.object()?,
                    });
                }
            }
            let right = if r.flag()? { Some((client_index(r.pod::<u8>()?.into())?, r.pod()?)) } else { None };
            let waiter = |r: &mut StateReader<'_>| {
                Ok(Waiter {
                    client: client_index(r.pod::<u8>()?.into())?,
                    thread: r.pod()?,
                    force: r.flag()?,
                    title_id: r.pod()?,
                    event: object(r)?,
                })
            };
            let waiters = (0..r.pod::<u32>()?).map(|_| waiter(r)).collect::<Result<_, StateError>>()?;
            let canceled = r.vec()?;
            let deferred_switches =
                (0..r.pod::<u32>()?).map(|_| Ok((r.pod()?, object(r)?))).collect::<Result<_, StateError>>()?;
            let [force_mode, reset_by_force, registered_before, delay_texture_copy] =
                [r.flag()?, r.flag()?, r.flag()?, r.flag()?];
            let force_swap = [r.flag()?, r.flag()?];
            let enabled = r.flag()?;
            let mut pending = PendingInterrupts::default();
            for [at, id, client] in r.vec::<[u16; 3]>()? {
                let id = *INTERRUPTS.get(usize::from(id)).ok_or(StateError::Invalid("unknown interrupt"))?;
                let slot =
                    pending.slots.get_mut(usize::from(at)).ok_or(StateError::Invalid("interrupt out of range"))?;
                *slot = Some((id, client_index(client)?));
            }
            pending.head = usize::from(r.pod::<u16>()?) % PendingInterrupts::SIZE;
            let perf_log = PerfLog { enabled, times: r.pod()? };
            let framebuffers = r.pod()?;
            let mut vram_backup = VramBackup { step: r.pod::<u8>()?.into(), ..VramBackup::default() };
            for bank in &mut vram_backup.banks {
                *bank = r.vec()?;
                if !bank.is_empty() && bank.len() != VramBackup::BANK_SIZE as usize {
                    return Err(StateError::Invalid("a bank of video memory has the wrong size"));
                }
            }
            Ok(Self {
                shared_memory,
                clients,
                right,
                waiters,
                canceled,
                deferred_switches,
                force_mode,
                reset_by_force,
                registered_before,
                delay_texture_copy,
                pending,
                perf_log,
                framebuffers,
                force_swap,
                vram_backup,
                interrupt_due,
                switch_due,
            })
        })?;
        Ok(())
    }
}
fn object(r: &mut StateReader<'_>) -> Result<KRef, StateError> {
    r.object()?.ok_or(StateError::Invalid("GSP needs this object"))
}
fn client_index(index: u16) -> Result<usize, StateError> {
    let index = usize::from(index);
    if index < MAX_CLIENTS { Ok(index) } else { Err(StateError::Invalid("GSP has four clients")) }
}

impl Gsp {
    /// Thread index of the client that holds the GPU right; `apt` captures its framebuffers.
    pub fn active_client(&self) -> Option<u32> {
        self.right.map(|(client, _)| client as u32)
    }
    /// The interrupts of the screens go to every client, whoever has the GPU right. Others only go to who has it.
    pub fn signal_interrupt(&mut self, m: &mut Machine, interrupt: RaisedInterrupt) {
        let RaisedInterrupt { id, submitted, delay_ns } = interrupt;
        let screen = match id {
            GspInterrupt::Pdc0 => 0,
            GspInterrupt::Pdc1 => 1,
            _ => {
                let Some((client, _)) = self.right else { return };
                // What the game has run through since it sent the command is gone already.
                let gone = cycles_to_ns((m.timing.global_ticks() - submitted).max(0));
                return self.delay_interrupt(m, id, client, delay_ns.saturating_sub(gone));
            }
        };
        self.show_framebuffer(m, screen);
        // It comes from an event of its own, so it has the right time.
        self.perf_log.note(id, cycles_to_ns(FRAME_TICKS as i64));
        (0..MAX_CLIENTS).for_each(|client| self.queue_interrupt(m, id, client));
    }
    /// For right before `GpuPort::vblank`, which composes the image. In the C++ the interrupts of the screens arrive within
    /// the VBlank and before that, so the image has what the game marked since the last one. Here they are queued and come
    /// after it, which would show everything one frame late.
    pub fn show_framebuffers(&mut self, m: &mut Machine) {
        (0..2).for_each(|screen| self.show_framebuffer(m, screen));
    }
    fn show_framebuffer(&mut self, m: &mut Machine, screen: usize) {
        let is_new = self.refresh_framebuffer(m, self.right.map(|(client, _)| client), screen, false);
        if std::mem::take(&mut self.force_swap[screen]) || is_new {
            self.swap(m, screen as u32, self.framebuffers[screen]);
        }
    }
    /// The last buffer that `client` marked for a screen, or its current one with `force`. Takes the mark away. `None` if
    /// there is no such client or screen.
    pub fn framebuffer(&mut self, m: &mut Machine, client: u32, screen: usize, force: bool) -> Option<FrameBufferInfo> {
        let client = usize::try_from(client).ok().filter(|client| *client < MAX_CLIENTS && screen < 2)?;
        self.refresh_framebuffer(m, Some(client), screen, force);
        Some(self.framebuffers[screen])
    }

    fn shared<T: Pod>(&self, m: &Machine, offset: u32) -> T {
        let mut value = T::zeroed();
        m.kernel.read_shared(self.shared_memory.id(), offset, bytemuck::bytes_of_mut(&mut value));
        value
    }
    fn set_shared<T: Pod>(&self, m: &Machine, offset: u32, value: &T) {
        m.kernel.write_shared(self.shared_memory.id(), offset, bytemuck::bytes_of(value));
    }
    fn client_of(&self, session: ObjId) -> KResult<usize> {
        let is_it = |client: &Option<Client>| client.as_ref().is_some_and(|client| client.session == session);
        self.clients.iter().position(is_it).ok_or(INVALID_HANDLE)
    }
    fn client(&mut self, r: &Request) -> KResult<(usize, &mut Client)> {
        let index = self.client_of(r.session)?;
        Ok((index, self.clients[index].as_mut().ok_or(INVALID_HANDLE)?))
    }
    fn needs_right(&self, r: &Request) -> KResult {
        let client = self.client_of(r.session)?;
        if self.right.is_some_and(|(owner, _)| owner == client) { Ok(()) } else { Err(NO_PERMISSION) }
    }

    /// Whether there was a new one. Without a client the copy stays as it was last.
    fn refresh_framebuffer(&mut self, m: &Machine, client: Option<usize>, screen: usize, force: bool) -> bool {
        let Some(client) = client else { return false };
        let at = FramebufferUpdate::at(client, screen);
        let mut update: FramebufferUpdate = self.shared(m, at);
        if update.dirty == 0 && !force {
            return false;
        }
        self.framebuffers[screen] = update.info[usize::from(update.index & 1)];
        update.dirty = 0;
        self.set_shared(m, at, &update);
        true
    }
    fn swap(&self, m: &mut Machine, screen: u32, info: FrameBufferInfo) {
        m.gpu.set_buffer_swap(screen, &info);
        // The game's frame ends here.
        if screen == 0 {
            if m.ext.get::<HiddenFrames>().is_some() {
                m.perf.end_replay_frame();
            } else {
                m.perf.end_game_frame();
                note_game_frame();
            }
        }
    }

    fn delay_interrupt(&mut self, m: &mut Machine, id: GspInterrupt, client: usize, delay_ns: u64) {
        /// Every request to GSP takes about this long until the program goes on.
        const SYNC_DELAY_NS: u64 = 300 * 1000;
        /// Super Mario 3D Land hangs on a white screen after its title screen if a save slot has the icon for completion,
        /// unless texture copies take longer. Why is not known. Better times for the GPU may solve it.
        const SYNC_DELAY_NS_TEXTURE_COPY: u64 = 1000 * 1000;

        self.perf_log.note(id, delay_ns);
        let simulate = m.settings.simulate_3ds_gpu_timings;
        let delay_ns = if self.delay_texture_copy && id == GspInterrupt::Ppf {
            delay_ns + SYNC_DELAY_NS_TEXTURE_COPY
        } else if simulate {
            delay_ns + SYNC_DELAY_NS
        } else {
            return self.queue_interrupt(m, id, client);
        };
        match self.pending.push(id, client) {
            Some(slot) => m.timing.schedule(ns_to_cycles(delay_ns as i64), self.interrupt_due, slot as u64, None),
            None => {
                log::error!("The queue of delayed interrupts is full");
                self.queue_interrupt(m, id, client);
            }
        }
    }
    fn queue_interrupt(&mut self, m: &mut Machine, id: GspInterrupt, index: usize) {
        let Some(client) = self.clients[index].as_ref().filter(|client| client.registered) else { return };
        let Some(event) = client.interrupt_event.as_ref().map(KRef::id) else {
            return log::warn!("cannot synchronize until GSP event has been created!");
        };
        let at = RelayQueue::at(index);
        let mut queue: RelayQueue = self.shared(m, at);
        let screen = match id {
            GspInterrupt::Pdc0 => Some(0),
            GspInterrupt::Pdc1 => Some(1),
            _ => None,
        };
        let signal = match screen {
            Some(_) if queue.config & 1 != 0 => false,
            Some(screen) if queue.count >= RelayQueue::PDC_LIMIT => {
                queue.missed[screen] = queue.missed[screen].wrapping_add(1);
                false
            }
            _ => queue.push(id),
        };
        self.set_shared(m, at, &queue);
        if signal {
            m.signal(event);
        }
        if id == GspInterrupt::Pdc1
            && let Some(event) = self.clients[index].as_mut().and_then(|client| client.on_vblank.take())
        {
            m.signal(event.id());
        }
    }
    /// What the GPU raised in a call from here, without waiting for the end of the slice.
    fn signal_raised(&mut self, m: &mut Machine) {
        let mut raised = Vec::new();
        m.gpu.take_interrupts(&mut raised);
        raised.into_iter().for_each(|raised| self.signal_interrupt(m, raised));
    }

    /// Returns whether the shaders of the title still have to be loaded, because that crashed the last time.
    fn grant(&mut self, m: &mut Machine, client: usize, thread: ObjId, title_id: u64) -> bool {
        self.delay_texture_copy = is_listed(Hack::DelayTextureCopyCompletion, title_id);
        m.gpu.apply_settings(&m.settings, title_id);
        let crashed = m.gpu.disk_resources_load_crashed();
        if crashed {
            m.ext.insert(ShaderCacheCrash { title_id });
        } else {
            m.gpu.switch_disk_resources(title_id);
        }
        self.right = Some((client, thread));
        for screen in 0..2 {
            let at = FramebufferUpdate::at(client, screen);
            let mut update: FramebufferUpdate = self.shared(m, at);
            update.dirty = 0;
            self.set_shared(m, at, &update);
        }
        crashed
    }
    fn defer_switch(&mut self, m: &mut Machine, title_id: u64, event: KRef) {
        self.deferred_switches.push_back((title_id, event));
        m.timing.schedule(0, self.switch_due, 0, None);
    }
    /// The result, and what [`Self::grant`] returned.
    fn acquire(
        &mut self,
        m: &mut Machine,
        client: usize,
        thread: ObjId,
        title_id: u64,
        force: bool,
        try_only: bool,
    ) -> (ResultCode, bool) {
        log::debug!("acquire right: client={client} title={title_id:016X} force={force} try={try_only}");
        let owner = self.right.map(|(owner, _)| owner);
        if owner == Some(client) {
            return (ALREADY_DONE, false);
        }
        if force && !self.force_mode {
            if let Some(owner) = owner {
                log::warn!("GPU right taken from client {owner} by force");
            }
            self.force_mode = true;
        } else if owner.is_some() {
            return (GPU_RIGHT_BUSY, false);
        } else if self.force_mode && !force && !try_only {
            return (FORCE_MODE_CANCELED, false);
        }
        (ResultCode::SUCCESS, self.grant(m, client, thread, title_id))
    }
    /// Does nothing if `client` does not have it. Goes to who waits longest. In force mode those that wait without force
    /// are sent away.
    fn release(&mut self, m: &mut Machine, client: usize) {
        if self.right.is_none_or(|(owner, _)| owner != client) {
            return;
        }
        self.right = None;
        while let Some(Waiter { client, thread, force, title_id, event }) = self.waiters.pop_front() {
            if self.force_mode && !force {
                self.canceled.push(thread);
                m.signal(event.id());
                continue;
            }
            if self.grant(m, client, thread, title_id) {
                self.defer_switch(m, title_id, event);
            } else {
                m.signal(event.id());
            }
            break;
        }
    }
    /// The console turns both screens black, resets the GPU and applies the framebuffers again. The screens stay black
    /// until `SetLcdForceBlack(0)`.
    // TODO of the C++: the details of a reset.
    fn reset_gpu(&mut self, m: &Machine) {
        force_black(m, true);
        self.force_swap = [true; 2];
    }
}

fn force_black(m: &Machine, on: bool) {
    m.gpu.set_color_fill(u32::from(on) << 24);
}

static GSP_GPU: &[Command<Gsp>] = &[
    Command { id: 0x0001, name: "WriteHWRegs", run: Some(Gsp::write_hw_regs) },
    Command { id: 0x0002, name: "WriteHWRegsWithMask", run: Some(Gsp::write_hw_regs_with_mask) },
    Command { id: 0x0003, name: "WriteHWRegRepeat", run: Some(Gsp::write_hw_reg_repeat) },
    Command { id: 0x0004, name: "ReadHWRegs", run: Some(Gsp::read_hw_regs) },
    Command { id: 0x0005, name: "SetBufferSwap", run: Some(Gsp::set_buffer_swap) },
    Command { id: 0x0006, name: "SetCommandList", run: Some(Gsp::accept) },
    Command { id: 0x0007, name: "RequestDma", run: Some(Gsp::accept) },
    Command { id: 0x0008, name: "FlushDataCache", run: Some(Gsp::flush_data_cache) },
    Command { id: 0x0009, name: "InvalidateDataCache", run: Some(Gsp::invalidate_data_cache) },
    Command { id: 0x000A, name: "RegisterInterruptEvents", run: Some(Gsp::not_supported) },
    Command { id: 0x000B, name: "SetLcdForceBlack", run: Some(Gsp::set_lcd_force_black) },
    Command { id: 0x000C, name: "TriggerCmdReqQueue", run: Some(Gsp::trigger_cmd_req_queue) },
    Command { id: 0x000D, name: "SetDisplayTransfer", run: Some(Gsp::not_supported) },
    Command { id: 0x000E, name: "SetTextureCopy", run: Some(Gsp::not_supported) },
    Command { id: 0x000F, name: "SetMemoryFill", run: Some(Gsp::not_supported) },
    Command { id: 0x0010, name: "SetAxiConfigQoSMode", run: Some(Gsp::set_axi_config_qos_mode) },
    Command { id: 0x0011, name: "SetPerfLogMode", run: Some(Gsp::set_perf_log_mode) },
    Command { id: 0x0012, name: "GetPerfLog", run: Some(Gsp::get_perf_log) },
    Command { id: 0x0013, name: "RegisterInterruptRelayQueue", run: Some(Gsp::register_interrupt_relay_queue) },
    Command { id: 0x0014, name: "UnregisterInterruptRelayQueue", run: Some(Gsp::unregister_interrupt_relay_queue) },
    Command { id: 0x0015, name: "TryAcquireRight", run: Some(Gsp::try_acquire_right) },
    Command { id: 0x0016, name: "AcquireRight", run: Some(Gsp::acquire_right) },
    Command { id: 0x0017, name: "ReleaseRight", run: Some(Gsp::release_right) },
    Command { id: 0x0018, name: "ImportDisplayCaptureInfo", run: Some(Gsp::import_display_capture_info) },
    Command { id: 0x0019, name: "SaveVramSysArea", run: Some(Gsp::save_vram_sys_area) },
    Command { id: 0x001A, name: "RestoreVramSysArea", run: Some(Gsp::restore_vram_sys_area) },
    Command { id: 0x001B, name: "ResetGpuCore", run: Some(Gsp::reset_gpu_core) },
    Command { id: 0x001C, name: "SetLedForceOff", run: Some(Gsp::set_led_force_off) },
    Command { id: 0x001D, name: "SetTestCommand", run: Some(Gsp::not_supported) },
    Command { id: 0x001E, name: "SetInternalPriorities", run: Some(Gsp::set_internal_priorities) },
    Command { id: 0x001F, name: "StoreDataCache", run: Some(Gsp::flush_data_cache) },
];

static GSP_LCD: &[Command<Gsp>] = &[
    Command { id: 0x000A, name: "SetBrightnessRaw", run: None },
    Command { id: 0x000B, name: "SetBrightness", run: None },
    Command { id: 0x000F, name: "PowerOnAllBacklights", run: None },
    Command { id: 0x0010, name: "PowerOffAllBacklights", run: None },
    Command { id: 0x0011, name: "PowerOnBacklight", run: None },
    Command { id: 0x0012, name: "PowerOffBacklight", run: None },
    Command { id: 0x0013, name: "SetLedForceOff", run: None },
    Command { id: 0x0014, name: "GetVendor", run: None },
    Command { id: 0x0015, name: "GetBrightness", run: None },
];

/// The module does not look at the size that a program gives beside the buffer.
fn check_regs(addr: u32, size: usize) -> KResult {
    let result = if addr & 3 != 0 || addr >= REGS_LEN {
        Err(REGS_OUT_OF_RANGE)
    } else if size > MAX_REGS_SIZE as usize {
        Err(REGS_INVALID_SIZE)
    } else if size & 3 != 0 {
        Err(REGS_MISALIGNED)
    } else {
        Ok(())
    };
    if result.is_err() {
        log::error!("Registers at {addr:#010X}, {size:#X} bytes, are out of range or misaligned");
    }
    result
}

/// The words of a buffer whose length is a multiple of 4.
fn words(data: &[u8]) -> impl Iterator<Item = u32> {
    data.as_chunks().0.iter().map(|word| u32::from_le_bytes(*word))
}

// Handlers of the tables above.
impl Gsp {
    /// For writes that may start work. The GPU is not told the time with them, so what they raise counts from now, and what
    /// it still had to do goes first with the time of its own.
    fn write_regs(&mut self, m: &mut Machine, write: impl FnOnce(&Machine)) {
        m.gpu.wait_idle(GpuWait::Register);
        self.signal_raised(m);
        write(m);
        let mut raised = Vec::new();
        m.gpu.take_interrupts(&mut raised);
        let submitted = m.timing.global_ticks();
        raised.into_iter().for_each(|raised| self.signal_interrupt(m, RaisedInterrupt { submitted, ..raised }));
    }
    fn write_hw_regs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [addr, _size] = args.raw()?;
        let data = args.static_buffer()?;
        self.needs_right(r)?;
        check_regs(addr, data.len())?;
        self.write_regs(m, |m| {
            for (index, value) in (0..).zip(words(&data)) {
                m.gpu.write_reg(VAddr(REGS_BEGIN + addr + 4 * index), value);
            }
        });
        r.reply_ok();
        Ok(())
    }
    fn write_hw_regs_with_mask(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [addr, _size] = args.raw()?;
        let (data, mut mask) = (args.static_buffer()?, args.static_buffer()?);
        // What a shorter mask does not cover stays as it is.
        mask.resize(data.len(), 0);
        self.needs_right(r)?;
        // The console takes these for the mode of the screens and does not write them.
        // TODO of the C++: the state of the LCD.
        if !(addr == 0x40_0424 && data.len() == 0x50) {
            check_regs(addr, data.len())?;
            self.write_regs(m, |m| {
                for (index, (value, mask)) in (0..).zip(words(&data).zip(words(&mask))) {
                    let reg = VAddr(REGS_BEGIN + addr + 4 * index);
                    m.gpu.write_reg(reg, m.gpu.read_reg(reg) & !mask | value & mask);
                }
            });
        }
        r.reply_ok();
        Ok(())
    }
    /// All of the data into one register.
    fn write_hw_reg_repeat(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [addr, _size] = args.raw()?;
        let data = args.static_buffer()?;
        self.needs_right(r)?;
        check_regs(addr, data.len())?;
        self.write_regs(m, |m| words(&data).for_each(|value| m.gpu.write_reg(VAddr(REGS_BEGIN + addr), value)));
        r.reply_ok();
        Ok(())
    }
    fn read_hw_regs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        note_gpu_calls(GpuCall::RegisterRead, 1);
        let [addr, size]: [u32; 2] = r.args().raw()?;
        let size = size.min(MAX_REGS_SIZE);
        self.needs_right(r)?;
        check_regs(addr, size as usize)?;
        let regs = (0..size / 4).flat_map(|index| m.gpu.read_reg(VAddr(REGS_BEGIN + addr + 4 * index)).to_le_bytes());
        let regs = regs.collect();
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, regs);
        Ok(())
    }
    fn set_buffer_swap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (screen, info) = (args.raw::<u32>()?, args.raw::<FrameBufferInfo>()?);
        self.needs_right(r)?;
        if screen < 2 {
            self.swap(m, screen, info);
        } else {
            // No error on the console either.
            log::error!("Invalid screen id {screen}");
        }
        r.reply_ok();
        Ok(())
    }
    /// Commands that did something in older versions of the module.
    fn accept(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        Ok(())
    }
    /// The same, but these tell.
    fn not_supported(&mut self, _: &mut Machine, _: &mut Request) -> KResult {
        Err(NOT_SUPPORTED)
    }
    /// The cache of the processor is not emulated, only the check of the address.
    fn flush_data_cache(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        cache_operation(r, false)
    }
    fn invalidate_data_cache(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        cache_operation(r, true)
    }
    fn set_lcd_force_black(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let black = r.args().flag()?;
        // After the reset of a forced `AcquireRight` only who has the right turns the screens on again.
        if self.reset_by_force && !black {
            self.needs_right(r)?;
        }
        force_black(m, black);
        r.reply_ok();
        Ok(())
    }
    /// Works off the queue of the client that has the GPU right, whoever asks.
    fn trigger_cmd_req_queue(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut has_list = false;
        if let Some((client, _)) = self.right {
            let at = CommandQueue::at(client);
            loop {
                let [index, count, mut status, should_stop]: [u8; 4] = self.shared(m, at);
                if count == 0 || status == CommandQueue::STOPPED {
                    break;
                }
                if should_stop != 0 {
                    self.set_shared(m, at + 2, &CommandQueue::STOPPED);
                    break;
                }
                let command: [u32; 8] = self.shared(m, at + 0x20 + 0x20 * u32::from(index));
                has_list |= command[0] as u8 == 1;
                self.set_shared(m, at, &[((u32::from(index) + 1) % 15) as u8, count - 1]);

                // The console keeps the error and goes on.
                if let Err(code) = self.run_command(m, r, &command) {
                    self.set_shared(m, at + 4, &code);
                    status = CommandQueue::COMMAND_FAILED;
                }
                if command[0] >> 16 & 0xFF != 0 {
                    status = CommandQueue::STOPPED;
                }
                self.set_shared(m, at + 2, &status);
            }
        }
        let delay = Duration::from_micros(m.settings.delay_game_render_thread_us.into());
        if has_list && !delay.is_zero() {
            // Unlike async work, a sleep can be saved.
            r.sleep(m, "GSP_GPU::TriggerCmdReqQueue", Some(delay), Wake::default());
        }
        r.reply_ok();
        Ok(())
    }
    fn run_command(&mut self, m: &mut Machine, r: &Request, words: &[u32; 8]) -> KResult {
        m.perf.begin(PerfSpan::Gpu);
        let command = decode(words);
        let result = match &command {
            Some(command) => {
                if let GxCommand::Dma { src, dst, len } = *command
                    && let Some(process) = m.kernel.get::<Process>(r.process)
                {
                    // What was sent before it has to be done first: a fill that still waits would clear what this writes.
                    m.gpu.wait_idle(GpuWait::Command);
                    // TODO of the C++: it should go through the memory of the GSP module, not of the program.
                    let space = &process.vm.space;
                    space.flush_gpu(src, len, false);
                    space.invalidate_gpu(dst, len);
                    space.copy_block(space, dst, src, len);
                }
                m.gpu.submit(m.timing.global_ticks(), command)
            }
            None => {
                log::error!("Unknown command {:#04X}", words[0] as u8);
                Err(NOT_SUPPORTED)
            }
        };
        m.perf.end(PerfSpan::Gpu);
        self.signal_raised(m);

        let call = match command {
            Some(GxCommand::CommandList { .. }) => GpuCall::CommandList,
            Some(GxCommand::Fill(_)) => GpuCall::Fill,
            Some(GxCommand::DisplayTransfer { .. } | GxCommand::TextureCopy { .. }) => GpuCall::Transfer,
            _ => GpuCall::OtherCommand,
        };
        note_gpu_calls(call, 1);
        if call == GpuCall::CommandList
            && let Some(thread) = m.kernel.get::<Thread>(r.thread)
        {
            note_command_list_done(thread.id);
        }
        result
    }
    fn set_axi_config_qos_mode(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        // TODO of the C++: the AXI registers, though they would do nothing.
        log::debug!("(STUBBED) SetAxiConfigQoSMode mode={:#010X}", r.args().raw::<u32>()?);
        r.reply_ok();
        Ok(())
    }
    fn set_perf_log_mode(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.perf_log.enabled = r.args().raw::<u32>()? != 0;
        if self.perf_log.enabled {
            self.perf_log.times = Default::default();
        }
        r.reply_ok();
        Ok(())
    }
    /// The C++ leaves the result out, so that all times are one word early.
    fn get_perf_log(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 15, 0).raw(self.perf_log.times);
        Ok(())
    }
    fn register_interrupt_relay_queue(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (flags, event) = (args.raw::<u32>()?, args.object()?);
        // The console keeps the handle without a look at it.
        match event.as_ref().and_then(|event| m.kernel.get_mut::<Event>(event.id())) {
            Some(event) => event.name = "GSP_GPU::interrupt_event".into(),
            None => log::error!("Invalid interrupt event handle"),
        }
        let (index, client) = self.client(r)?;
        client.interrupt_event = event.filter(|event| m.kernel.get::<Event>(event.id()).is_some());
        client.registered = true;
        client.relay_flags = flags;
        // The slots stay, as on the console.
        self.set_shared(m, RelayQueue::at(index), &[0u32; 3]);

        // Programs want to see this one the first time, not 0.
        let first = !std::mem::replace(&mut self.registered_before, true);
        let result = if first { FIRST_INITIALIZATION } else { ResultCode::SUCCESS };
        r.reply(result, 2, 2).raw(index as u32).copy_object(&self.shared_memory);
        Ok(())
    }
    fn unregister_interrupt_relay_queue(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let (_, client) = self.client(r)?;
        client.interrupt_event = None;
        client.registered = false;
        r.reply_ok();
        Ok(())
    }
    fn try_acquire_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let title_id =
            r.args().object()?.and_then(|process| title_of(&m.kernel, process.id())).ok_or(INVALID_HANDLE)?;
        let client = self.client_of(r.session)?;
        let (result, deferred) = self.acquire(m, client, r.thread, title_id, false, true);
        if deferred {
            let event = r.sleep(m, "GSP_GPU::TryAcquireRight", None, Wake::default());
            self.defer_switch(m, title_id, event);
        }
        r.reply(result, 1, 0);
        Ok(())
    }
    fn acquire_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (force, process) = (args.flag()?, args.object()?);
        let title_id = process.and_then(|process| title_of(&m.kernel, process.id())).ok_or(INVALID_HANDLE)?;
        let client = self.client_of(r.session)?;
        let (result, deferred) = self.acquire(m, client, r.thread, title_id, force, false);
        if result == GPU_RIGHT_BUSY {
            // Until who has it gives it back.
            let event = r.sleep(m, "GSP_GPU::AcquireRight", None, Wake::default());
            self.waiters.push_back(Waiter { client, thread: r.thread, force, title_id, event });
            r.reply_ok();
            return Ok(());
        }
        // The first time with force resets the GPU, and from then on `SetLcdForceBlack(0)` needs the right.
        if force && !self.reset_by_force {
            self.reset_by_force = true;
            self.reset_gpu(m);
        }
        if deferred {
            let event = r.sleep(m, "GSP_GPU::AcquireRight", None, Wake::default());
            self.defer_switch(m, title_id, event);
        }
        r.reply(result, 1, 0);
        Ok(())
    }
    /// No error for who does not have it.
    fn release_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.release(m, self.client_of(r.session)?);
        r.reply_ok();
        Ok(())
    }
    fn import_display_capture_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let client = self.right.map(|(client, _)| client);
        for screen in 0..2 {
            // The mark is gone now, so the next VBlank has to show it without.
            self.force_swap[screen] |= self.refresh_framebuffer(m, client, screen, false);
        }
        let entry = |info: FrameBufferInfo| [info.left.0, info.right.0, info.format, info.stride];
        r.reply(ResultCode::SUCCESS, 9, 0).raw(self.framebuffers.map(entry));
        Ok(())
    }
    fn save_vram_sys_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        /// By format. The module does something special for formats of 0 or 4 bytes, probably clears.
        const BYTES_PER_PIXEL: [u32; 8] = [4, 3, 2, 2, 2, 0, 0, 0];

        if self.client(r)?.1.relay_flags & ALLOW_SAVE_VRAM == 0 {
            return Err(NO_PERMISSION);
        }
        let space = m.kernel.get::<Process>(r.process).ok_or(INVALID_HANDLE)?.vm.space.clone();
        self.vram_backup.save(m, &space, 0);

        let owner = self.right.map(|(client, _)| client);
        for (screen, rows) in FRAMEBUFFER_ROWS.into_iter().enumerate() {
            self.refresh_framebuffer(m, owner, screen, false);
            let info = &mut self.framebuffers[screen];
            let bytes = BYTES_PER_PIXEL[(info.format & 7) as usize];
            let width = FRAMEBUFFER_WIDTH * bytes;
            let take = |dst: u32, src: &mut VAddr| {
                let picture = Some(*src).filter(|src| !src.is_null() && matches!(bytes, 2 | 3));
                capture(m, &space, dst, picture, info.stride, width, rows);
                *src = VAddr(VRAM_VADDR + dst);
            };
            if screen == 0 {
                take(SAVED_TOP_LEFT, &mut info.left);
                take(SAVED_TOP_RIGHT, &mut info.right);
            } else {
                take(SAVED_BOTTOM, &mut info.left);
            }
            info.stride = width;
            self.force_swap[screen] = true;
        }

        self.vram_backup.save(m, &space, 1);
        self.reply_at_vblank(m, r, "GSP_GPU::SaveVRAMSysArea")
    }
    fn restore_vram_sys_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if self.client(r)?.1.relay_flags & ALLOW_SAVE_VRAM == 0 {
            return Err(NO_PERMISSION);
        }
        self.vram_backup.restore(m, 1);
        let owner = self.right.map(|(client, _)| client);
        for screen in 0..2 {
            self.refresh_framebuffer(m, owner, screen, true);
            self.force_swap[screen] = true;
        }
        self.vram_backup.restore(m, 0);
        self.reply_at_vblank(m, r, "GSP_GPU::RestoreVramSysArea")
    }
    fn reply_at_vblank(&mut self, m: &mut Machine, r: &mut Request, why: &'static str) -> KResult {
        let event = r.sleep(m, why, None, Wake::default());
        self.client(r)?.1.on_vblank = Some(event);
        r.reply_ok();
        Ok(())
    }
    fn reset_gpu_core(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.needs_right(r)?;
        self.reset_gpu(m);
        r.reply_ok();
        Ok(())
    }
    /// The light of the 3D slider: 0 is on.
    fn set_led_force_off(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        m.kernel.set_3d_led(r.args().raw::<u32>()? as u8);
        r.reply_ok();
        Ok(())
    }
    /// Only the check. Without and with the GPU right.
    fn set_internal_priorities(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [priority, with_right]: [u32; 2] = r.args().raw()?;
        if !(0x10..=0x3F).contains(&priority) || !(0x11..=0x3F).contains(&with_right) {
            return Err(INVALID_PRIORITY);
        }
        r.reply_ok();
        Ok(())
    }
}

fn cache_operation(r: &mut Request, allow_vram: bool) -> KResult {
    let [start, size]: [u32; 2] = r.args().raw()?;
    let end = start.wrapping_add(size);
    // The end counts as inside, for both.
    let inside = |from: u32, to: u32| (from..=to).contains(&start) && (from..=to).contains(&end);
    let valid = inside(LINEAR_HEAP_VADDR, LINEAR_HEAP_VADDR_END)
        || inside(NEW_LINEAR_HEAP_VADDR, NEW_LINEAR_HEAP_VADDR_END)
        || inside(N3DS_EXTRA_RAM_VADDR, N3DS_EXTRA_RAM_VADDR_END)
        // The size does not matter here.
        || allow_vram && (VRAM_VADDR..=VRAM_VADDR_END).contains(&start);
    if !valid {
        log::error!("Invalid range for a cache operation: {start:#010X}, {size:#X} bytes");
        return Err(INVALID_BUFFER);
    }
    r.reply_ok();
    Ok(())
}

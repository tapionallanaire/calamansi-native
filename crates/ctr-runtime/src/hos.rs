//! Horizon OS HLE Kernel, Cooperative ARM11 Scheduler & System Services (`calamansi-3ds-rs`).
//!
//! Handles ARM11 `SVC` traps, multi-threaded cooperative scheduling (`CreateThread`,
//! `ArbitrateAddress`, `WaitSynchronization1/N`, `Event`, `Mutex`, `Semaphore`, `Timer`),
//! and IPC `SendSyncRequest` calls for `srv:`, `gsp::Gpu`, `hid:USER`, `APT:*`, `dsp::DSP`,
//! `fs:USER` (+ `File`/`Directory`), `cfg:*`, `am:*`, `ptm:*`, `ndm:u`, `frd:u`, `cecd:u`,
//! `boss:U`, `ac:u`, `soc:U`, `err:f`.

use crate::a64_exec::AotImage;
use crate::cpu_ctx::{CpuContext, StepEvent};
use crate::cro::LdrRoState;
use crate::fs_hle::{ArchiveKind, FsHle, LowPathType, RESULT_SUCCESS};

use ctr_recomp::ncch::CtrDumpInfo;
use crate::mem::{
    CODE_BASE, DSP_RAM_BASE, GSP_SHMEM_BASE, HEAP_BASE, HID_SHMEM_BASE, LINEAR_HEAP_BASE,
    MAP_BASE, Memory3ds, SHARED_FONT_BASE, STACK_BASE, STACK_TOP, TLS_BASE, TLS_SLOT_SIZE,
    TLS_TOTAL_SIZE,
};
use crate::pica_cmd::Pica200;
use crate::y2r::{ConversionBuffer, STANDARD_COEFFICIENTS, Y2rEngine};
use crate::input::{CtrButton, CtrInputState};

use std::collections::{HashMap, VecDeque};
use std::path::Path;

/// Horizon OS `ResultTimeout` (`0x09401BFE`)
pub const RESULT_TIMEOUT: u32 = 0x0940_1BFE;

/// GSP Interrupt IDs for Horizon OS `gsp::Gpu`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GspInterruptId {
    Psc0 = 0,
    Psc1 = 1,
    Pdc0 = 2, // Top screen VBlank
    Pdc1 = 3, // Bottom screen VBlank
    Ppf = 4,  // DisplayTransfer / TextureCopy done
    P3d = 5,  // PICA200 3D command list done
    Dma = 6,
}

#[derive(Debug, Clone)]
pub enum HandleKind {
    Port(String),
    Service(String),
    FsFile,
    FsDir,
    Event { signaled: bool, sticky: bool },
    Mutex { locked_by: Option<u32> },
    Semaphore { count: i32, max: i32 },
    Timer { signaled: bool, sticky: bool },
    MemoryBlock { kind: MemBlockKind, addr: u32, size: u32 },
    AddressArbiter,
    Thread(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemBlockKind {
    Generic,
    HidShmem,
    GspShmem,
    SharedFont,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadWait {
    Ready,
    Exited,
    WaitArb { addr: u32, has_timeout: bool },
    WaitHandles { handles: Vec<u32>, wait_all: bool, has_timeout: bool },
    Sleeping(u32),
}

#[derive(Debug, Clone)]
pub struct ThreadState {
    pub id: u32,
    pub handle: u32,
    pub priority: u32,
    pub cpu: CpuContext,
    pub wait: ThreadWait,
}

#[derive(Debug, Clone, Copy)]
pub struct GspFramebufferConfig {
    pub active_fb: u32,
    pub left_fb_vaddr: u32,
    pub right_fb_vaddr: u32,
    pub stride: u32,
    pub format: u32,
    pub valid: bool,
}

impl Default for GspFramebufferConfig {
    fn default() -> Self {
        Self {
            active_fb: 0,
            left_fb_vaddr: 0,
            right_fb_vaddr: 0,
            stride: 0,
            format: 0,
            valid: false,
        }
    }
}

/// Optional callback hook for PICA200 GX command list execution (`GX cmd 0x01`).
#[derive(Debug, Clone, Copy)]
pub struct PendingPicaCmdList {
    pub addr: u32,
    pub size: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PendingDisplayTransfer {
    pub in_addr: u32,
    pub out_addr: u32,
    pub in_dim: u32,
    pub out_dim: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PendingTextureCopy {
    pub in_addr: u32,
    pub out_addr: u32,
    pub size: u32,
    pub in_dim: u32,
    pub out_dim: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct PendingMemoryFill {
    pub start1: u32,
    pub val1: u32,
    pub end1: u32,
    pub start2: u32,
    pub val2: u32,
    pub end2: u32,
    pub control: u32,
}

#[derive(Debug, Clone, Copy)]
pub enum GxWorkItem {
    ProcessCmdList(PendingPicaCmdList),
    MemoryFill(PendingMemoryFill),
    DisplayTransfer(PendingDisplayTransfer),
    TextureCopy(PendingTextureCopy),
}

#[derive(Debug, Clone, Copy, Default)]
struct DspVoiceState {
    enabled: bool,
    sync_count: u16,
    current_buffer_id: u16,
    last_buffer_id: u16,
    buffer_position: u32,
    current_length: u32,
    looping: bool,
}

pub struct HorizonKernel {
    handles: HashMap<u32, HandleKind>,
    next_handle: u32,
    next_thread_id: u32,
    heap_cursor: u32,
    linear_cursor: u32,
    pub threads: Vec<ThreadState>,
    pub current_thread: usize,
    pub process_halted: bool,
    pub system_tick: u64,
    pub svc_count: u64,
    pub ipc_count: u64,
    pub recent_trace: VecDeque<String>,
    pub top_fb: GspFramebufferConfig,
    pub bottom_fb: GspFramebufferConfig,
    top_fb_addrs: [u32; 2],
    bottom_fb_addrs: [u32; 2],
    pub gsp_presented: bool,
    pub gsp_interrupt_event: Option<u32>,
    pub pending_gsp_interrupts: VecDeque<(GspInterruptId, u32)>,
    pub gsp_hw_regs: HashMap<u32, u32>,
    pub pica: Pica200,
    pub y2r: Y2rEngine,
    pub aot: Option<AotImage>,
    hid_pad_index: u32,
    hid_prev_pad: u32,
    hid_touch_index: u32,
    hid_ticks: u64,
    hid_events: [Option<u32>; 5],
    pub dsp_pipe_events: [Option<u32>; 4],
    pub dsp_pipe_data: [VecDeque<u8>; 4],
    pub dsp_semaphore_event: Option<u32>,
    pub dsp_initialized: bool,
    dsp_voices: [DspVoiceState; 24],
    pub fs: FsHle,
    pub ldr_ro: LdrRoState,
    pub shared_font_loaded: bool,
    pub cecd_change_event: Option<u32>,
    pub ir_conn_event: Option<u32>,
    pub ir_recv_event: Option<u32>,
    pub ir_send_event: Option<u32>,
    pub ir_shmem_vaddr: u32,
    pub ir_connected: bool,
    ir_req_count: u32,
    save_secure_values: HashMap<u32, u64>,
    pub debug_output: Vec<String>,
    pub trace_all_svcs: bool,
    pub svc_log_hook: Option<fn(u32, u8, u32, &[u32; 6], &[u32; 6], &str)>,
    /// Calamansi critical fix: title-only GSP render-thread yield (e.g. 3000us for Castlevania).
    pub delay_game_render_thread_us: u32,
    pub region_value: i8,
    pub system_language: u8,
    pub new_3ds_mode: bool,
}

impl HorizonKernel {
    pub fn new() -> Self {
        let mut handles = HashMap::new();
        handles.insert(0xFFFF_8000, HandleKind::Thread(0)); // Current thread pseudo-handle
        handles.insert(0xFFFF_8001, HandleKind::Port("process".to_owned()));
        Self {
            handles,
            next_handle: 0x0001_0001,
            next_thread_id: 1,
            heap_cursor: HEAP_BASE,
            linear_cursor: LINEAR_HEAP_BASE,
            threads: Vec::new(),
            current_thread: 0,
            process_halted: false,
            system_tick: 0,
            svc_count: 0,
            ipc_count: 0,
            recent_trace: VecDeque::with_capacity(64),
            top_fb: GspFramebufferConfig::default(),
            bottom_fb: GspFramebufferConfig::default(),
            top_fb_addrs: [0; 2],
            bottom_fb_addrs: [0; 2],
            gsp_presented: false,
            gsp_interrupt_event: None,
            pending_gsp_interrupts: VecDeque::new(),
            gsp_hw_regs: HashMap::new(),
            pica: Pica200::new(),
            y2r: Y2rEngine::new(),
            aot: None,
            hid_pad_index: 0,
            hid_prev_pad: 0,
            hid_touch_index: 0,
            hid_ticks: 0,
            hid_events: [None; 5],
            dsp_pipe_events: [None; 4],
            dsp_pipe_data: [
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
            ],
            dsp_semaphore_event: None,
            dsp_initialized: false,
            dsp_voices: [DspVoiceState::default(); 24],
            fs: FsHle::new(),
            ldr_ro: LdrRoState::default(),
            shared_font_loaded: false,
            cecd_change_event: None,
            ir_conn_event: None,
            ir_recv_event: None,
            ir_send_event: None,
            ir_shmem_vaddr: 0,
            ir_connected: false,
            ir_req_count: 0,
            save_secure_values: HashMap::new(),
            debug_output: Vec::new(),
            trace_all_svcs: false,
            svc_log_hook: None,
            delay_game_render_thread_us: 0,
            region_value: -1,
            system_language: 1,
            new_3ds_mode: true,
        }
    }

    pub fn attach_app(&mut self, rom_path: &Path, app: &CtrDumpInfo, save_dir: &Path) {
        self.fs.attach_app(rom_path, app, save_dir);
    }

    pub fn init_main_thread(&mut self, entry_point: u32, halted: bool) {
        self.threads.clear();
        self.current_thread = 0;
        self.next_thread_id = 1;
        self.process_halted = halted;
        let mut cpu = CpuContext::new(entry_point);
        cpu.halted = halted;
        let h = self.alloc_handle(HandleKind::Thread(0));
        self.threads.push(ThreadState {
            id: 0,
            handle: h,
            priority: 0x30,
            cpu,
            wait: ThreadWait::Ready,
        });
    }

    pub fn current_cpu(&self) -> Option<&CpuContext> {
        self.threads.get(self.current_thread).map(|t| &t.cpu)
    }

    pub fn total_instructions(&self) -> u64 {
        self.threads.iter().map(|t| t.cpu.instructions).sum()
    }

    fn alloc_handle(&mut self, kind: HandleKind) -> u32 {
        let h = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1);
        self.handles.insert(h, kind);
        h
    }

    fn push_trace(&mut self, line: String) {
        if self.recent_trace.len() >= 48 {
            self.recent_trace.pop_front();
        }
        self.recent_trace.push_back(line);
    }

    fn resolve_thread_id(&self, handle: u32, cur_tid: u32) -> Option<u32> {
        if handle == 0xFFFF_8000 {
            return Some(cur_tid);
        }
        match self.handles.get(&handle) {
            Some(HandleKind::Thread(tid)) => Some(*tid),
            _ => None,
        }
    }

    /// Push a GSP interrupt into `gsp_shmem` (`InterruptRelayQueue` for thread 0) and signal its event.
    pub fn push_gsp_interrupt(&mut self, id: GspInterruptId, mem: &mut Memory3ds) {
        let base = mem.gsp_vaddr;
        let index = mem.read8(base);
        let num = mem.read8(base + 1);
        if num < 0x34 {
            let slot = ((index as u32) + (num as u32)) % 0x34;
            mem.write8(base + 0x0C + slot, id as u8);
            mem.write8(base + 1, num + 1);
        }
        if let Some(ev) = self.gsp_interrupt_event {
            self.signal_event(ev);
        }
    }

    /// Inspect `gsp_shmem` FrameBufferUpdate slots (`+0x200` top, `+0x240` bottom) for dirty swaps.
    pub fn poll_gsp_framebuffer_updates(&mut self, mem: &mut Memory3ds) {
        let base = mem.gsp_vaddr;
        for screen_id in 0..2u32 {
            let upd = base + 0x200 + screen_id * 0x40;
            let idx = mem.read8(upd) & 1;
            let dirty = mem.read8(upd + 1);
            let need_init = (screen_id == 0 && !self.top_fb.valid)
                || (screen_id == 1 && !self.bottom_fb.valid);
            if dirty != 0 || need_init {
                let fb_off = upd + 4 + (idx as u32) * 0x1C;
                let active_fb = mem.read32(fb_off);
                let left_paddr = mem.read32(fb_off + 4);
                let right_paddr = mem.read32(fb_off + 8);
                let stride = mem.read32(fb_off + 12);
                let format = mem.read32(fb_off + 16);
                if dirty != 0 {
                    mem.write8(upd + 1, 0); // clear dirty
                }
                if left_paddr != 0 {
                    let cfg = GspFramebufferConfig {
                        active_fb,
                        left_fb_vaddr: Memory3ds::phys_to_virt(left_paddr),
                        right_fb_vaddr: Memory3ds::phys_to_virt(right_paddr),
                        stride,
                        format,
                        valid: true,
                    };
                    if screen_id == 0 {
                        self.top_fb = cfg;
                        self.pica.register_eye_framebuffers(cfg.left_fb_vaddr, cfg.right_fb_vaddr);
                        self.pica.register_lcd_framebuffer(0, cfg.left_fb_vaddr);
                    } else {
                        self.bottom_fb = cfg;
                        self.pica.register_eye_framebuffers(cfg.left_fb_vaddr, 0);
                        self.pica.register_lcd_framebuffer(1, cfg.left_fb_vaddr);
                    }
                    self.gsp_presented = true;
                }
            }
        }
    }

    /// Queue a GSP completion interrupt with a realistic hardware delay (~4,096 ARM11 insns)
    /// so `T0` finishes submitting and arming its `LightEvent` before the GSP interrupt thread
    /// preempts it.
    pub fn schedule_gsp_interrupt(&mut self, id: GspInterruptId) {
        self.pending_gsp_interrupts.push_back((id, 4096));
    }

    /// Deliver any matured GSP interrupts; if `flush_next` is true (all threads idle waiting on GPU),
    /// immediately deliver the earliest pending GPU interrupt so we never waste idle cycles.
    fn pump_pending_gsp_interrupts(&mut self, steps: u32, flush_next: bool, mem: &mut Memory3ds) -> bool {
        if self.pending_gsp_interrupts.is_empty() {
            return false;
        }
        if flush_next {
            if let Some((id, _)) = self.pending_gsp_interrupts.pop_front() {
                self.push_gsp_interrupt(id, mem);
                return true;
            }
            return false;
        }
        let mut fired = false;
        if let Some((_, rem)) = self.pending_gsp_interrupts.front_mut() {
            *rem = rem.saturating_sub(steps);
        }
        while matches!(self.pending_gsp_interrupts.front(), Some((_, 0))) {
            if let Some((id, _)) = self.pending_gsp_interrupts.pop_front() {
                self.push_gsp_interrupt(id, mem);
                fired = true;
            }
        }
        fired
    }

    /// Fire end-of-frame VBlank interrupts (`PDC0`, `PDC1`) and DSP tick interrupts.
    pub fn on_vblank(&mut self, mem: &mut Memory3ds) {
        // Advance 268.123480 MHz ARM11 system clock by 1/60s (~4,468,725 ticks)
        self.system_tick = self.system_tick.wrapping_add(4_468_725);
        while let Some((id, _)) = self.pending_gsp_interrupts.pop_front() {
            self.push_gsp_interrupt(id, mem);
        }
        self.poll_gsp_framebuffer_updates(mem);
        self.push_gsp_interrupt(GspInterruptId::Pdc0, mem);
        self.push_gsp_interrupt(GspInterruptId::Pdc1, mem);
        // Signal any timers waiting
        let timer_handles: Vec<u32> = self
            .handles
            .iter()
            .filter_map(|(&h, k)| matches!(k, HandleKind::Timer { .. }).then_some(h))
            .collect();
        for h in timer_handles {
            if let Some(HandleKind::Timer { signaled, .. }) = self.handles.get_mut(&h) {
                *signaled = true;
            }
            self.wake_waiters_for_handle(h);
        }
        // Tick DSP audio HLE and signal DSP Audio Pipe interrupt
        if self.dsp_initialized {
            self.tick_dsp(mem);
            if let Some(ev) = self.dsp_pipe_events[2] {
                self.signal_event(ev);
            }
        } else if let Some(ev) = self.dsp_pipe_events[2] {
            if !self.dsp_pipe_data[2].is_empty() {
                self.signal_event(ev);
            }
        }
        if let Some(ev) = self.dsp_semaphore_event {
            self.signal_event(ev);
        }
    }

    /// Minimal DSP HLE frame tick: mirrors `SourceConfiguration` -> `SourceStatus`,
    /// advances playing audio buffer sample positions, and updates double-buffered DSP DRAM regions.
    fn tick_dsp(&mut self, mem: &mut Memory3ds) {
        #[inline]
        fn dsp_u32(raw: u32) -> u32 {
            raw.rotate_left(16)
        }
        let r0 = DSP_RAM_BASE + 0x50000;
        let r1 = DSP_RAM_BASE + 0x70000;
        let fc0 = mem.read16(r0);
        let fc1 = mem.read16(r1);
        let cur_is_0 = if fc0 == 0xFFFF && fc1 != 0xFFFE {
            false
        } else if fc1 == 0xFFFF && fc0 != 0xFFFE {
            true
        } else {
            fc0 > fc1
        };
        let (read_base, write_base) = if cur_is_0 { (r0, r1) } else { (r1, r0) };

        for i in 0..24usize {
            let cfg = read_base + 0x0004 + (i as u32) * 192;
            let dirty = mem.read32(cfg);
            let v = &mut self.dsp_voices[i];
            let mut buf_id_dirty = 0u8;

            if (dirty & (1 << 29)) != 0 {
                // reset_flag
                *v = DspVoiceState::default();
            }
            if (dirty & (1 << 16)) != 0 {
                v.enabled = mem.read8(cfg + 0xA0) != 0;
            }
            if (dirty & (1 << 28)) != 0 {
                v.sync_count = mem.read16(cfg + 0xA2);
            }
            if (dirty & (1 << 21)) != 0 {
                v.buffer_position = dsp_u32(mem.read32(cfg + 0xA4));
            }
            if (dirty & (1 << 30)) != 0 {
                // embedded_buffer_dirty
                v.current_length = dsp_u32(mem.read32(cfg + 0xB0));
                v.looping = (mem.read16(cfg + 0xBC) & 2) != 0;
                v.current_buffer_id = mem.read16(cfg + 0xBE);
                v.buffer_position = 0;
                buf_id_dirty = 1;
            }
            if (dirty & (1 << 19)) != 0 {
                // buffer_queue_dirty
                let bmask = mem.read16(cfg + 0x4A);
                for b in 0..4u32 {
                    if (bmask & (1 << b)) != 0 {
                        let boff = cfg + 0x4C + b * 20;
                        let blen = dsp_u32(mem.read32(boff + 4));
                        let bid = mem.read16(boff + 16);
                        let bloop = mem.read8(boff + 15) != 0;
                        if !v.enabled || v.current_length == 0 {
                            v.current_length = blen;
                            v.current_buffer_id = bid;
                            v.looping = bloop;
                            v.buffer_position = 0;
                            buf_id_dirty = 1;
                        } else {
                            v.last_buffer_id = bid;
                        }
                    }
                }
            }
            if dirty != 0 {
                mem.write32(cfg, 0); // clear dirty flags like real DSP
            }

            if v.enabled {
                // ~545 samples per 60 Hz frame at 32728 Hz DSP sample rate
                v.buffer_position = v.buffer_position.saturating_add(545);
                if v.current_length > 0 && v.buffer_position >= v.current_length {
                    if v.looping {
                        v.buffer_position %= v.current_length.max(1);
                    } else {
                        v.last_buffer_id = v.current_buffer_id;
                        v.current_buffer_id = 0;
                        v.buffer_position = 0;
                        v.current_length = 0;
                        v.enabled = false;
                        buf_id_dirty = 1;
                    }
                }
            }

            let st = write_base + 0x1204 + (i as u32) * 12;
            mem.write8(st, u8::from(v.enabled));
            mem.write8(st + 1, buf_id_dirty);
            mem.write16(st + 2, v.sync_count);
            mem.write32(st + 4, dsp_u32(v.buffer_position));
            mem.write16(st + 8, v.current_buffer_id);
            mem.write16(st + 10, v.last_buffer_id);
        }
        // DspStatus at write_base + (0x8C62 - 0x8000)*2 = write_base + 0x18C4
        mem.write16(write_base + 0x18C4, 0); // unknown
        mem.write16(write_base + 0x18C6, 0); // dropped_frames = 0
    }

    /// Update Horizon OS `hid:USER` shared memory from live controls.
    pub fn update_hid_shared_memory(&mut self, mem: &mut Memory3ds, input: &CtrInputState) {
        let mut pad: u32 = 0;
        if input.pressed(CtrButton::A) { pad |= 1 << 0; }
        if input.pressed(CtrButton::B) { pad |= 1 << 1; }
        if input.pressed(CtrButton::Select) { pad |= 1 << 2; }
        if input.pressed(CtrButton::Start) { pad |= 1 << 3; }
        if input.pressed(CtrButton::Right) { pad |= 1 << 4; }
        if input.pressed(CtrButton::Left) { pad |= 1 << 5; }
        if input.pressed(CtrButton::Up) { pad |= 1 << 6; }
        if input.pressed(CtrButton::Down) { pad |= 1 << 7; }
        if input.pressed(CtrButton::R) { pad |= 1 << 8; }
        if input.pressed(CtrButton::L) { pad |= 1 << 9; }
        if input.pressed(CtrButton::X) { pad |= 1 << 10; }
        if input.pressed(CtrButton::Y) { pad |= 1 << 11; }
        if input.stick_x > 0.35 { pad |= 1 << 28; }
        if input.stick_x < -0.35 { pad |= 1 << 29; }
        if input.stick_y < -0.35 { pad |= 1 << 30; }
        if input.stick_y > 0.35 { pad |= 1 << 31; }

        let cpad_x = (input.stick_x.clamp(-1.0, 1.0) * 156.0) as i16 as u16;
        let cpad_y = (-input.stick_y.clamp(-1.0, 1.0) * 156.0) as i16 as u16;

        let base = mem.hid_vaddr;
        let slot = self.hid_pad_index % 8;
        self.hid_pad_index = (self.hid_pad_index + 1) % 8;
        let pressed = pad & !self.hid_prev_pad;
        let released = !pad & self.hid_prev_pad;
        self.hid_prev_pad = pad;

        if slot == 0 {
            let prev_ticks = self.hid_ticks;
            self.hid_ticks = self.system_tick;
            mem.write32(base + 0x08, prev_ticks as u32);
            mem.write32(base + 0x0C, (prev_ticks >> 32) as u32);
            mem.write32(base + 0x00, self.hid_ticks as u32);
            mem.write32(base + 0x04, (self.hid_ticks >> 32) as u32);
        }
        mem.write32(base + 0x10, slot);
        mem.write32(base + 0x1C, pad);
        let entry = base + 0x28 + slot * 0x10;
        mem.write32(entry, pad);
        mem.write32(entry + 4, pressed);
        mem.write32(entry + 8, released);
        mem.write16(entry + 12, cpad_x);
        mem.write16(entry + 14, cpad_y);

        let tslot = self.hid_touch_index % 8;
        self.hid_touch_index = (self.hid_touch_index + 1) % 8;
        if tslot == 0 {
            let prev_ticks = self.hid_ticks;
            mem.write32(base + 0xB0, prev_ticks as u32);
            mem.write32(base + 0xB4, (prev_ticks >> 32) as u32);
            mem.write32(base + 0xA8, self.system_tick as u32);
            mem.write32(base + 0xAC, (self.system_tick >> 32) as u32);
        }
        mem.write32(base + 0xB8, tslot);
        let tx = input.touch_x.min(319);
        let ty = input.touch_y.min(239);
        let tentry = base + 0xC8 + tslot * 0x08;
        mem.write16(tentry, tx);
        mem.write16(tentry + 2, ty);
        mem.write32(tentry + 4, u32::from(input.touch_pressed));
        // Signal hid:USER pad/touch events so threads waiting on HID updates wake cleanly
        if let Some(ev) = self.hid_events[0] {
            self.signal_event(ev);
        }
        if let Some(ev) = self.hid_events[1] {
            self.signal_event(ev);
        }
    }

    fn is_handle_ready(&self, handle: u32, tid: u32) -> bool {
        match self.handles.get(&handle) {
            Some(HandleKind::Event { signaled, .. }) => *signaled,
            Some(HandleKind::Timer { signaled, .. }) => *signaled,
            Some(HandleKind::Mutex { locked_by }) => {
                locked_by.is_none() || *locked_by == Some(tid)
            }
            Some(HandleKind::Semaphore { count, .. }) => *count > 0,
            Some(HandleKind::Thread(target_tid)) => self
                .threads
                .iter()
                .find(|t| t.id == *target_tid)
                .map(|t| t.wait == ThreadWait::Exited)
                .unwrap_or(true),
            _ => true,
        }
    }

    fn acquire_handle(&mut self, handle: u32, tid: u32) {
        if let Some(kind) = self.handles.get_mut(&handle) {
            match kind {
                HandleKind::Event { signaled, sticky } => {
                    if !*sticky {
                        *signaled = false;
                    }
                }
                HandleKind::Timer { signaled, sticky } => {
                    if !*sticky {
                        *signaled = false;
                    }
                }
                HandleKind::Mutex { locked_by } => {
                    *locked_by = Some(tid);
                }
                HandleKind::Semaphore { count, .. } => {
                    if *count > 0 {
                        *count -= 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn signal_event(&mut self, handle: u32) {
        if let Some(HandleKind::Event { signaled, .. }) = self.handles.get_mut(&handle) {
            *signaled = true;
        }
        self.wake_waiters_for_handle(handle);
    }

    fn wake_waiters_for_handle(&mut self, handle: u32) {
        for idx in 0..self.threads.len() {
            let tid = self.threads[idx].id;
            let wake_info = match &self.threads[idx].wait {
                ThreadWait::WaitHandles { handles, wait_all, .. } => {
                    if !handles.contains(&handle) {
                        None
                    } else if *wait_all {
                        if handles.iter().all(|&h| self.is_handle_ready(h, tid)) {
                            Some((handles.clone(), 0i32, true))
                        } else {
                            None
                        }
                    } else if let Some(pos) = handles.iter().position(|&h| self.is_handle_ready(h, tid)) {
                        Some((vec![handles[pos]], pos as i32, false))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some((to_acq, pos, is_all)) = wake_info {
                for h in to_acq {
                    self.acquire_handle(h, tid);
                }
                self.threads[idx].wait = ThreadWait::Ready;
                self.threads[idx].cpu.r[0] = RESULT_SUCCESS;
                if !is_all {
                    self.threads[idx].cpu.r[1] = pos as u32;
                }
                // For OneShot events or mutexes, only wake one waiter if handle became unready
                if !self.is_handle_ready(handle, tid) {
                    break;
                }
            }
        }
    }

    /// Pick the next Ready thread (fair round-robin across cores/threads so background
    /// worker threads at lower priority are never starved by a main-thread spin-wait).
    fn select_next_thread(&mut self, prefer_priority: bool) -> Option<usize> {
        let n = self.threads.len();
        if n == 0 {
            return None;
        }
        // Decrement sleep counters on sleeping threads
        for t in &mut self.threads {
            if let ThreadWait::Sleeping(rem) = t.wait {
                if rem <= 1 {
                    t.wait = ThreadWait::Ready;
                } else {
                    t.wait = ThreadWait::Sleeping(rem - 1);
                }
            }
        }
        if !prefer_priority {
            for step in 1..=n {
                let idx = (self.current_thread + step) % n;
                let t = &self.threads[idx];
                if t.wait == ThreadWait::Ready && !t.cpu.halted {
                    return Some(idx);
                }
            }
            return None;
        }
        let mut best: Option<(usize, u32)> = None;
        for step in 1..=n {
            let idx = (self.current_thread + step) % n;
            let t = &self.threads[idx];
            if t.wait == ThreadWait::Ready && !t.cpu.halted {
                match best {
                    None => best = Some((idx, t.priority)),
                    Some((_, bp)) if t.priority < bp => best = Some((idx, t.priority)),
                    _ => {}
                }
            }
        }
        best.map(|(i, _)| i)
    }

    /// Run cooperative multi-threaded ARM11 execution for up to `max_insns` instructions.
    pub fn step_scheduler(&mut self, mem: &mut Memory3ds, max_insns: usize) -> usize {
        if self.process_halted || self.threads.is_empty() {
            return 0;
        }
        let mut executed = 0usize;
        let mut slice_remaining = 4096usize;
        let mut priority_preempt = false;
        let mut gsp_pump_accum = 0u32;

        while executed < max_insns && !self.process_halted {
            let cur_ready = self
                .threads
                .get(self.current_thread)
                .map(|t| t.wait == ThreadWait::Ready && !t.cpu.halted)
                .unwrap_or(false);

            let cur_has_exclusive = self
                .threads
                .get(self.current_thread)
                .map(|t| t.cpu.exclusive_addr.is_some())
                .unwrap_or(false);

            if !cur_ready || (slice_remaining == 0 && !cur_has_exclusive) {
                let prev_idx = self.current_thread;
                if let Some(next_idx) = self.select_next_thread(priority_preempt) {
                    if next_idx != prev_idx {
                        if let Some(prev) = self.threads.get_mut(prev_idx) {
                            prev.cpu.exclusive_addr = None;
                        }
                        self.threads[next_idx].cpu.exclusive_addr = None;
                    }
                    self.current_thread = next_idx;
                    slice_remaining = 4096;
                    priority_preempt = false;
                } else {
                    // If the GPU has a pending completion interrupt, deliver it right away!
                    if self.pump_pending_gsp_interrupts(0, true, mem) {
                        if let Some(next_idx) = self.select_next_thread(true) {
                            if next_idx != prev_idx {
                                if let Some(prev) = self.threads.get_mut(prev_idx) {
                                    prev.cpu.exclusive_addr = None;
                                }
                                self.threads[next_idx].cpu.exclusive_addr = None;
                            }
                            self.current_thread = next_idx;
                            slice_remaining = 4096;
                            priority_preempt = false;
                            continue;
                        }
                    }
                    // All threads blocked: wake any sleeping or timeout waiters; otherwise yield the rest of
                    // the frame so VBlank fires cleanly at 60 Hz instead of spinning 1,000 VBlanks/frame!
                    let mut woke_any = false;
                    for t in &mut self.threads {
                        match t.wait {
                            ThreadWait::Sleeping(_) => {
                                t.wait = ThreadWait::Ready;
                                woke_any = true;
                            }
                            ThreadWait::WaitHandles { has_timeout: true, .. }
                            | ThreadWait::WaitArb { has_timeout: true, .. } => {
                                t.wait = ThreadWait::Ready;
                                t.cpu.r[0] = RESULT_TIMEOUT;
                                t.cpu.r[1] = u32::MAX;
                                woke_any = true;
                            }
                            _ => {}
                        }
                    }
                    if let Some(next_idx) = self.select_next_thread(false) {
                        if next_idx != prev_idx {
                            if let Some(prev) = self.threads.get_mut(prev_idx) {
                                prev.cpu.exclusive_addr = None;
                            }
                            self.threads[next_idx].cpu.exclusive_addr = None;
                        }
                        self.current_thread = next_idx;
                        slice_remaining = 4096;
                        priority_preempt = false;
                    } else if !woke_any {
                        break;
                    }
                }
            }

            let idx = self.current_thread;
            let tid = self.threads[idx].id;
            // Execute an entire time-slice burst directly on `self.threads[idx].cpu` (zero per-insn copies!)
            let burst_limit = slice_remaining.max(1).min(max_insns - executed);
            let mut burst_ran = 0usize;
            let mut stop_ev = StepEvent::Continue;

            {
                let cpu = &mut self.threads[idx].cpu;
                let aot = &mut self.aot;
                while burst_ran < burst_limit {
                    let rem = (burst_limit - burst_ran) as u32;
                    if let Some(img) = aot.as_mut() {
                        let aran = img.run_slice(cpu, mem, rem);
                        if aran > 0 {
                            burst_ran += aran as usize;
                            continue;
                        }
                        img.fallback_insns_executed = img.fallback_insns_executed.wrapping_add(1);
                    }
                    let ev = cpu.step(mem);
                    burst_ran += 1;
                    if ev != StepEvent::Continue {
                        stop_ev = ev;
                        break;
                    }
                }
            }

            executed += burst_ran;
            slice_remaining = slice_remaining.saturating_sub(burst_ran);
            self.system_tick = self.system_tick.wrapping_add((burst_ran as u64) * 4);
            gsp_pump_accum = gsp_pump_accum.saturating_add(burst_ran as u32);

            match stop_ev {
                StepEvent::Continue => {}
                StepEvent::Halted => {
                    self.threads[idx].wait = ThreadWait::Exited;
                    slice_remaining = 0;
                    priority_preempt = false;
                }
                StepEvent::Svc(svc) => {
                    let mut cpu = std::mem::replace(&mut self.threads[idx].cpu, CpuContext::new(CODE_BASE));
                    cpu.exclusive_addr = None;
                    let resched = self.handle_svc_for_thread(svc, idx, tid, &mut cpu, mem);
                    self.threads[idx].cpu = cpu;
                    if resched {
                        slice_remaining = 0;
                        priority_preempt = svc == 0x08 || svc == 0x18 || svc == 0x16 || svc == 0x14;
                    }
                }
            }
            if gsp_pump_accum >= 64 {
                let steps = gsp_pump_accum;
                gsp_pump_accum = 0;
                if self.pump_pending_gsp_interrupts(steps, false, mem) {
                    priority_preempt = true;
                    slice_remaining = 0;
                }
            }
        }
        executed
    }

    /// Single-CPU entry point preserved for standalone unit tests.
    pub fn handle_svc(&mut self, svc: u8, cpu: &mut CpuContext, mem: &mut Memory3ds) {
        let _ = self.handle_svc_for_thread(svc, 0, 0, cpu, mem);
    }

    fn handle_svc_for_thread(
        &mut self,
        svc: u8,
        thread_idx: usize,
        tid: u32,
        cpu: &mut CpuContext,
        mem: &mut Memory3ds,
    ) -> bool {
        self.svc_count = self.svc_count.wrapping_add(1);
        let ipc_addr = cpu.tpidruro.wrapping_add(0x80);
        let mut need_resched = false;

        let pre_regs = [cpu.r[0], cpu.r[1], cpu.r[2], cpu.r[3], cpu.r[4], cpu.r[5]];
        let pre_ipc = [
            mem.read32(ipc_addr),
            mem.read32(ipc_addr + 4),
            mem.read32(ipc_addr + 8),
            mem.read32(ipc_addr + 12),
            mem.read32(ipc_addr + 16),
            mem.read32(ipc_addr + 20),
        ];

        match svc {
            0x01 => {
                // svcControlMemory(out_addr, addr0=r1, addr1=r2, size=r3, op=r0, perm=r4)
                let op = cpu.r[0];
                let addr0 = cpu.r[1];
                let addr1 = cpu.r[2];
                let size = cpu.r[3].next_multiple_of(0x1000);
                let is_linear = (op & 0x10000) != 0;
                let base_op = op & 0xFF;
                let out_addr = match base_op {
                    3 => {
                        // MEMOP_COMMIT (ALLOC)
                        if is_linear {
                            let a = self.linear_cursor;
                            self.linear_cursor = self.linear_cursor.wrapping_add(size);
                            a
                        } else if addr0 >= HEAP_BASE && addr0 < HEAP_BASE + mem.heap.len() as u32 {
                            let end = addr0.wrapping_add(size);
                            if end > self.heap_cursor {
                                self.heap_cursor = end;
                            }
                            addr0
                        } else {
                            let a = self.heap_cursor;
                            self.heap_cursor = self.heap_cursor.wrapping_add(size);
                            a
                        }
                    }
                    4 => {
                        // MEMOP_MAP: alias/copy addr1 -> addr0 (e.g. thread stack in 0x0E00_0000)
                        if addr0 != 0 && addr1 != 0 && size > 0 {
                            mem.copy_bytes(addr0, addr1, size as usize);
                        }
                        addr0
                    }
                    5 => {
                        // MEMOP_UNMAP: copy addr0 -> addr1
                        if addr0 != 0 && addr1 != 0 && size > 0 {
                            mem.copy_bytes(addr1, addr0, size as usize);
                        }
                        addr0
                    }
                    _ => addr0,
                };
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = out_addr;
                self.push_trace(format!(
                    "T{tid} ControlMemory op={op:#x} a0={addr0:#x} a1={addr1:#x} sz={size:#x} -> {out_addr:#x}"
                ));
            }
            0x02 => {
                // svcQueryMemory(addr=r2)
                let addr = cpu.r[2];
                let (base, size, perm, state) = if addr >= CODE_BASE
                    && (addr - CODE_BASE) < mem.code.len() as u32
                {
                    (CODE_BASE, mem.code.len() as u32, 5, 3)
                } else if let Some((mb, ms)) = mem.query_mapped_region(addr) {
                    (mb, ms, 5, 3)
                } else if addr >= HEAP_BASE && (addr - HEAP_BASE) < mem.heap.len() as u32 {
                    (HEAP_BASE, mem.heap.len() as u32, 3, 4)
                } else if addr >= MAP_BASE && (addr - MAP_BASE) < mem.map_area.len() as u32 {
                    (MAP_BASE, mem.map_area.len() as u32, 3, 4)
                } else if addr >= STACK_BASE && addr < STACK_TOP {
                    (STACK_BASE, STACK_TOP - STACK_BASE, 3, 4)
                } else if addr >= LINEAR_HEAP_BASE
                    && (addr - LINEAR_HEAP_BASE) < mem.linear_heap.len() as u32
                {
                    (LINEAR_HEAP_BASE, mem.linear_heap.len() as u32, 3, 5)
                } else if addr >= mem.shared_font_vaddr
                    && (addr - mem.shared_font_vaddr) < mem.shared_font.len() as u32
                {
                    (mem.shared_font_vaddr, mem.shared_font.len() as u32, 1, 6)
                } else if addr >= TLS_BASE && (addr - TLS_BASE) < TLS_TOTAL_SIZE as u32 {
                    (TLS_BASE, TLS_TOTAL_SIZE as u32, 3, 4)
                } else {
                    (addr & !0xFFF, 0x1000, 0, 0) // FREE
                };
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = base;
                cpu.r[2] = size;
                cpu.r[3] = perm;
                cpu.r[4] = state;
                cpu.r[5] = 0;
            }
            0x03 => {
                // svcExitProcess
                cpu.halted = true;
                self.process_halted = true;
                need_resched = true;
                self.push_trace("SVC ExitProcess".to_owned());
            }
            0x08 => {
                // svcCreateThread(priority=r0, entry=r1, arg=r2, stack_top=r3, proc_id=r4)
                let priority = cpu.r[0];
                let entry_pc = cpu.r[1];
                let arg = cpu.r[2];
                let stack_top = cpu.r[3];
                let new_tid = self.next_thread_id;
                self.next_thread_id += 1;
                let tls_slot = TLS_BASE.wrapping_add((new_tid % 128) * TLS_SLOT_SIZE);
                let h = self.alloc_handle(HandleKind::Thread(new_tid));
                let new_cpu = CpuContext::new_thread(entry_pc, arg, stack_top, tls_slot);
                if !self.threads.is_empty() {
                    self.threads.push(ThreadState {
                        id: new_tid,
                        handle: h,
                        priority,
                        cpu: new_cpu,
                        wait: ThreadWait::Ready,
                    });
                    need_resched = true;
                }
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
                self.push_trace(format!(
                    "T{tid} CreateThread T{new_tid} pc={entry_pc:#x} sp={stack_top:#x} prio={priority:#x} -> {h:#x}"
                ));
            }
            0x09 => {
                // svcExitThread
                if let Some(t) = self.threads.get_mut(thread_idx) {
                    t.wait = ThreadWait::Exited;
                    let th = t.handle;
                    self.wake_waiters_for_handle(th);
                }
                need_resched = true;
                self.push_trace(format!("T{tid} ExitThread"));
            }
            0x0A => {
                // svcSleepThread(ns_lo=r0, ns_hi=r1) -> yield cooperatively and advance 268 MHz tick clock!
                let ns = (cpu.r[0] as u64) | ((cpu.r[1] as u64) << 32);
                if ns > 0 {
                    let add_ticks = (ns.min(16_666_666) * 268) / 1000;
                    self.system_tick = self.system_tick.wrapping_add(add_ticks.max(1024));
                }
                if let Some(t) = self.threads.get_mut(thread_idx) {
                    t.wait = ThreadWait::Sleeping(1);
                }
                need_resched = true;
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x0B => {
                // svcGetThreadPriority(out_prio, handle=r1)
                let target = self.resolve_thread_id(cpu.r[1], tid);
                let prio = target
                    .and_then(|id| self.threads.iter().find(|t| t.id == id))
                    .map(|t| t.priority)
                    .unwrap_or(0x30);
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = prio;
            }
            0x0C => {
                // svcSetThreadPriority(handle=r0, priority=r1)
                let target = self.resolve_thread_id(cpu.r[0], tid);
                let new_prio = cpu.r[1];
                if let Some(id) = target {
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == id) {
                        t.priority = new_prio;
                    }
                }
                need_resched = true;
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x13 => {
                // svcCreateMutex(out_h, initial_locked=r1)
                let locked = cpu.r[1] != 0;
                let h = self.alloc_handle(HandleKind::Mutex {
                    locked_by: if locked { Some(tid) } else { None },
                });
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x14 => {
                // svcReleaseMutex(handle=r0)
                let h = cpu.r[0];
                if let Some(HandleKind::Mutex { locked_by }) = self.handles.get_mut(&h) {
                    *locked_by = None;
                }
                self.wake_waiters_for_handle(h);
                need_resched = true;
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x15 => {
                // svcCreateSemaphore(out_h, initial=r1, max=r2)
                let h = self.alloc_handle(HandleKind::Semaphore {
                    count: cpu.r[1] as i32,
                    max: cpu.r[2] as i32,
                });
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x16 => {
                // svcReleaseSemaphore(out_count, handle=r1, release_count=r2)
                let h = cpu.r[1];
                let rel = cpu.r[2] as i32;
                let mut prev = 0i32;
                if let Some(HandleKind::Semaphore { count, max }) = self.handles.get_mut(&h) {
                    prev = *count;
                    *count = (*count + rel).min(*max);
                }
                self.wake_waiters_for_handle(h);
                need_resched = true;
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = prev as u32;
            }
            0x17 => {
                // svcCreateEvent(out_h, reset_type=r1: 0=OneShot, 1=Sticky)
                let sticky = cpu.r[1] == 1;
                let h = self.alloc_handle(HandleKind::Event {
                    signaled: false,
                    sticky,
                });
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x18 => {
                // svcSignalEvent(handle=r0)
                let h = cpu.r[0];
                self.signal_event(h);
                need_resched = true;
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x19 => {
                // svcClearEvent(handle=r0)
                let h = cpu.r[0];
                if let Some(HandleKind::Event { signaled, .. }) = self.handles.get_mut(&h) {
                    *signaled = false;
                }
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x1A => {
                // svcCreateTimer(out_h, reset_type=r1)
                let sticky = cpu.r[1] == 1;
                let h = self.alloc_handle(HandleKind::Timer {
                    signaled: false,
                    sticky,
                });
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x1B => {
                // svcSetTimer(handle=r0, initial_lo=r2, initial_hi=r3, ...)
                let h = cpu.r[0];
                if let Some(HandleKind::Timer { signaled, .. }) = self.handles.get_mut(&h) {
                    *signaled = true;
                }
                self.wake_waiters_for_handle(h);
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x1C | 0x1D => {
                // svcCancelTimer / svcClearTimer
                let h = cpu.r[0];
                if let Some(HandleKind::Timer { signaled, .. }) = self.handles.get_mut(&h) {
                    *signaled = false;
                }
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x1E => {
                // svcCreateMemoryBlock(out_h, addr=r1, size=r2, my_perm=r3, other_perm=r0)
                let addr = cpu.r[1];
                let size = cpu.r[2];
                let h = self.alloc_handle(HandleKind::MemoryBlock {
                    kind: MemBlockKind::Generic,
                    addr,
                    size,
                });
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x1F => {
                // svcMapMemoryBlock(handle=r0, addr=r1, my_perm=r2, other_perm=r3)
                let h = cpu.r[0];
                let addr = cpu.r[1];
                if let Some(HandleKind::MemoryBlock { kind, addr: block_addr, .. }) =
                    self.handles.get(&h).cloned()
                {
                    let mapped = if addr != 0 { addr } else { block_addr };
                    match kind {
                        MemBlockKind::HidShmem if mapped != 0 => mem.set_hid_vaddr(mapped),
                        MemBlockKind::GspShmem if mapped != 0 => mem.set_gsp_vaddr(mapped),
                        MemBlockKind::SharedFont => {
                            let target = if mapped != 0 { mapped } else { SHARED_FONT_BASE };
                            if mem.shared_font_vaddr != target {
                                relocate_shared_font(&mut mem.shared_font, target);
                                mem.set_shared_font_vaddr(target);
                            }
                        }
                        _ => {}
                    }
                    self.push_trace(format!("T{tid} MapMemoryBlock {kind:?} -> {mapped:#x}"));
                }
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x20 => {
                // svcUnmapMemoryBlock
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x21 => {
                // svcCreateAddressArbiter
                let h = self.alloc_handle(HandleKind::AddressArbiter);
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x22 => {
                // svcArbitrateAddress(handle=r0, addr=r1, type=r2, value=r3, ns_lo=r4, ns_hi=r5)
                let addr = cpu.r[1];
                let arb_type = cpu.r[2];
                let val = cpu.r[3] as i32;
                let mut ret = RESULT_SUCCESS;
                match arb_type {
                    0 => {
                        // Signal: val < 0 wakes all waiting on addr; else wakes up to val threads
                        let mut left = if val < 0 { i32::MAX } else { val };
                        for t in &mut self.threads {
                            if left <= 0 {
                                break;
                            }
                            if matches!(t.wait, ThreadWait::WaitArb { addr: wa, .. } if wa == addr) {
                                t.wait = ThreadWait::Ready;
                                t.cpu.r[0] = RESULT_SUCCESS;
                                left -= 1;
                            }
                        }
                        need_resched = true;
                    }
                    1 | 3 => {
                        // WaitIfLessThan / WaitIfLessThanWithTimeout
                        let ns = (cpu.r[4] as i64) | ((cpu.r[5] as i64) << 32);
                        let cur = mem.read32(addr) as i32;
                        if cur < val && !self.threads.is_empty() {
                            if arb_type == 3 && ns == 0 {
                                ret = RESULT_TIMEOUT;
                            } else if let Some(t) = self.threads.get_mut(thread_idx) {
                                t.wait = ThreadWait::WaitArb {
                                    addr,
                                    has_timeout: arb_type == 3 && ns > 0,
                                };
                                need_resched = true;
                            }
                        }
                    }
                    2 | 4 => {
                        // DecrementAndWaitIfLessThan / WithTimeout
                        let ns = (cpu.r[4] as i64) | ((cpu.r[5] as i64) << 32);
                        let cur = mem.read32(addr) as i32;
                        if cur < val && !self.threads.is_empty() {
                            mem.write32(addr, cur.wrapping_sub(1) as u32);
                            if arb_type == 4 && ns == 0 {
                                ret = RESULT_TIMEOUT;
                            } else if let Some(t) = self.threads.get_mut(thread_idx) {
                                t.wait = ThreadWait::WaitArb {
                                    addr,
                                    has_timeout: arb_type == 4 && ns > 0,
                                };
                                need_resched = true;
                            }
                        }
                    }
                    _ => {}
                }
                cpu.r[0] = ret;
            }
            0x23 => {
                // svcCloseHandle
                let h = cpu.r[0];
                self.handles.remove(&h);
                self.fs.open_files.remove(&h);
                self.fs.open_dirs.remove(&h);
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x24 => {
                // svcWaitSynchronization1(handle=r0, ns_lo=r2, ns_hi=r3)
                let h = cpu.r[0];
                let ns = (cpu.r[2] as i64) | ((cpu.r[3] as i64) << 32);
                if self.is_handle_ready(h, tid) {
                    self.acquire_handle(h, tid);
                    cpu.r[0] = RESULT_SUCCESS;
                } else if ns == 0 {
                    cpu.r[0] = RESULT_TIMEOUT;
                } else if !self.threads.is_empty() {
                    if let Some(t) = self.threads.get_mut(thread_idx) {
                        t.wait = ThreadWait::WaitHandles {
                            handles: vec![h],
                            wait_all: false,
                            has_timeout: ns > 0,
                        };
                    }
                    need_resched = true;
                    cpu.r[0] = RESULT_SUCCESS;
                } else {
                    cpu.r[0] = RESULT_SUCCESS;
                }
            }
            0x25 => {
                // svcWaitSynchronizationN(ns_lo=r0, handles_ptr=r1, count=r2, wait_all=r3, ns_hi=r4)
                let ns = (cpu.r[0] as i64) | ((cpu.r[4] as i64) << 32);
                let ptr = cpu.r[1];
                let count = (cpu.r[2] as usize).min(64);
                let wait_all = cpu.r[3] != 0;
                let mut list = Vec::with_capacity(count);
                for i in 0..count {
                    list.push(mem.read32(ptr.wrapping_add((i * 4) as u32)));
                }
                if count == 0 {
                    cpu.r[0] = RESULT_SUCCESS;
                    cpu.r[1] = 0;
                } else if wait_all {
                    if list.iter().all(|&h| self.is_handle_ready(h, tid)) {
                        for h in list {
                            self.acquire_handle(h, tid);
                        }
                        cpu.r[0] = RESULT_SUCCESS;
                    } else if ns == 0 {
                        cpu.r[0] = RESULT_TIMEOUT;
                        cpu.r[1] = u32::MAX;
                    } else if !self.threads.is_empty() {
                        if let Some(t) = self.threads.get_mut(thread_idx) {
                            t.wait = ThreadWait::WaitHandles {
                                handles: list,
                                wait_all: true,
                                has_timeout: ns > 0,
                            };
                        }
                        need_resched = true;
                    } else {
                        cpu.r[0] = RESULT_SUCCESS;
                    }
                } else if let Some(pos) = list.iter().position(|&h| self.is_handle_ready(h, tid)) {
                    self.acquire_handle(list[pos], tid);
                    cpu.r[0] = RESULT_SUCCESS;
                    cpu.r[1] = pos as u32;
                } else if ns == 0 {
                    cpu.r[0] = RESULT_TIMEOUT;
                    cpu.r[1] = u32::MAX;
                } else if !self.threads.is_empty() {
                    if let Some(t) = self.threads.get_mut(thread_idx) {
                        t.wait = ThreadWait::WaitHandles {
                            handles: list,
                            wait_all: false,
                            has_timeout: ns > 0,
                        };
                    }
                    need_resched = true;
                } else {
                    cpu.r[0] = RESULT_SUCCESS;
                    cpu.r[1] = 0;
                }
            }
            0x27 => {
                // svcDuplicateHandle(out_handle, handle=r1)
                let src_h = cpu.r[1];
                let kind = if src_h == 0xFFFF_8000 {
                    HandleKind::Thread(tid)
                } else {
                    self.handles.get(&src_h).cloned().unwrap_or(HandleKind::Thread(tid))
                };
                let dup = self.alloc_handle(kind);
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = dup;
            }
            0x28 => {
                // svcGetSystemTick (268.123480 MHz ARM11 timer)
                self.system_tick = self.system_tick.wrapping_add(4096);
                cpu.r[0] = self.system_tick as u32;
                cpu.r[1] = (self.system_tick >> 32) as u32;
            }
            0x2A => {
                // svcGetSystemInfo(out_val, type=r1, param=r2)
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = 0;
                cpu.r[2] = 0;
            }
            0x2B => {
                // svcGetProcessInfo(out_val, process_handle=r1, type=r2)
                let info_type = cpu.r[2];
                cpu.r[0] = RESULT_SUCCESS;
                match info_type {
                    20 => {
                        // LINEAR_BASE_ADDR_OFFSET = 0x2000_0000 - LINEAR_HEAP_BASE
                        cpu.r[1] = 0x2000_0000u32.wrapping_sub(LINEAR_HEAP_BASE);
                        cpu.r[2] = 0;
                    }
                    19 => {
                        // MEMORY_REGION_FLAGS: APPLICATION (0x100)
                        cpu.r[1] = 0x100;
                        cpu.r[2] = 0;
                    }
                    _ => {
                        cpu.r[1] = 0;
                        cpu.r[2] = 0;
                    }
                }
            }
            0x2C => {
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = 0;
                cpu.r[2] = 0;
            }
            0x2D => {
                // svcConnectToPort(out_handle, port_name_ptr=r1)
                let name = mem.read_cstr(cpu.r[1], 32);
                let h = self.alloc_handle(HandleKind::Port(name.clone()));
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
                self.push_trace(format!("T{tid} ConnectToPort('{name}') -> {h:#x}"));
            }
            0x32 => {
                // svcSendSyncRequest(session_handle=r0)
                let handle = cpu.r[0];
                let rc = self.handle_ipc_request(tid, handle, ipc_addr, cpu.r[13], cpu.r[14], mem);
                cpu.r[0] = rc;
            }
            0x35 | 0x36 => {
                // GetProcessId / GetProcessIdOfThread
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = 1;
            }
            0x37 => {
                // GetThreadId(out_id, handle=r1)
                let out_tid = self.resolve_thread_id(cpu.r[1], tid).unwrap_or(tid);
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = out_tid + 1; // 1-based non-zero thread ID
            }
            0x38 => {
                // svcGetResourceLimit
                let h = self.alloc_handle(HandleKind::Port("reslimit".to_owned()));
                cpu.r[0] = RESULT_SUCCESS;
                cpu.r[1] = h;
            }
            0x39 | 0x3A => {
                // svcGetResourceLimitLimitValues / CurrentValues
                let out_ptr = cpu.r[0];
                let names_ptr = cpu.r[2];
                let count = cpu.r[3].min(16);
                for i in 0..count {
                    let name = mem.read32(names_ptr.wrapping_add(i * 4));
                    let val_lo: u32 = if svc == 0x39 {
                        match name {
                            0 => 0x18,              // Priority
                            1 => mem.app_mem_alloc, // Commit (64/80/96/124 MiB from ExHeader)
                            2 => 32,                // Thread
                            3 => 32,                // Event
                            4 => 32,                // Mutex
                            5 => 16,                // Semaphore
                            6 => 16,                // Timer
                            7 => 16,                // SharedMemory
                            8 => 8,                 // AddressArbiter
                            9 => 80,                // CpuTime
                            _ => mem.app_mem_alloc,
                        }
                    } else {
                        0
                    };
                    mem.write32(out_ptr.wrapping_add(i * 8), val_lo);
                    mem.write32(out_ptr.wrapping_add(i * 8 + 4), 0);
                }
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x3C => {
                // svcBreak(reason)
                let reason = cpu.r[0];
                self.push_trace(format!("T{tid} SVC Break(reason={reason}) at PC={:#x}", cpu.pc()));
                self.debug_output.push(format!("BREAK reason={reason} pc={:#x}", cpu.pc()));
                cpu.halted = true;
                need_resched = true;
            }
            0x3D => {
                // svcOutputDebugString(ptr=r0, len=r1)
                let len = (cpu.r[1] as usize).min(256);
                let msg = mem.read_cstr(cpu.r[0], len);
                self.debug_output.push(msg.clone());
                self.push_trace(format!("DBG: {msg}"));
                cpu.r[0] = RESULT_SUCCESS;
            }
            0x52 | 0x53 | 0x54 => {
                // Cache invalidate / store / flush
                cpu.r[0] = RESULT_SUCCESS;
            }
            _ => {
                self.push_trace(format!("T{tid} SVC {svc:#04x} (stubbed OK)"));
                cpu.r[0] = RESULT_SUCCESS;
            }
        }

        if let Some(hook) = self.svc_log_hook {
            let last = self.recent_trace.back().map(|s| s.as_str()).unwrap_or("");
            hook(tid, svc, cpu.pc(), &pre_regs, &pre_ipc, last);
        }

        need_resched
    }

    fn handle_ipc_request(&mut self, tid: u32, handle: u32, ipc: u32, sp: u32, lr: u32, mem: &mut Memory3ds) -> u32 {
        self.ipc_count = self.ipc_count.wrapping_add(1);
        let cmd_header = mem.read32(ipc);
        let cmd_id = cmd_header >> 16;

        let target_kind = self.handles.get(&handle).cloned();
        match target_kind {
            Some(HandleKind::FsFile) => {
                self.handle_fs_file_ipc(tid, handle, cmd_id, ipc, mem);
                return RESULT_SUCCESS;
            }
            Some(HandleKind::FsDir) => {
                self.handle_fs_dir_ipc(handle, cmd_id, ipc, mem);
                return RESULT_SUCCESS;
            }
            _ => {}
        }

        let target = match target_kind {
            Some(HandleKind::Port(p)) => p,
            Some(HandleKind::Service(s)) => s,
            _ => "unknown".to_owned(),
        };

        match target.as_str() {
            "srv:" => match cmd_id {
                0x0001 => {
                    mem.write32(ipc, 0x0001_0040);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                }
                0x0002 => {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    mem.write32(ipc, 0x0002_0042);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 0);
                    mem.write32(ipc + 12, ev);
                }
                0x0005 => {
                    let mut raw = [0u8; 8];
                    raw[0..4].copy_from_slice(&mem.read32(ipc + 4).to_le_bytes());
                    raw[4..8].copy_from_slice(&mem.read32(ipc + 8).to_le_bytes());
                    let raw_len = mem.read32(ipc + 12) as usize;
                    let nlen = if raw_len == 0 || raw_len > 8 {
                        raw.iter().position(|&b| b == 0).unwrap_or(8)
                    } else {
                        raw_len
                    };
                    let sname = String::from_utf8_lossy(&raw[..nlen]).into_owned();
                    let sh = self.alloc_handle(HandleKind::Service(sname.clone()));
                    mem.write32(ipc, 0x0005_0042);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 0x0000_0010);
                    mem.write32(ipc + 12, sh);
                    self.push_trace(format!("T{tid} srv:GetService('{sname}') -> {sh:#x}"));
                }
                _ => {
                    mem.write32(ipc, (cmd_id << 16) | 0x0040);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                }
            },
            "err:f" => {
                let err_code = mem.read32(ipc + 8);
                let pc = mem.read32(ipc + 20);
                let recent: Vec<String> = self.recent_trace.iter().cloned().collect();
                for r in recent {
                    self.debug_output.push(format!("  prev: {r}"));
                }
                let mut bt = String::from("  stack_code_addrs:");
                for off in (0..256u32).step_by(4) {
                    let w = mem.read32(sp.wrapping_add(off));
                    if (0x0010_0000..0x0060_0000).contains(&w) {
                        bt.push_str(&format!(" {w:#x}"));
                    }
                }
                self.debug_output.push(bt);
                let msg = format!("T{tid} err:f ThrowFatalError code={err_code:#010x} pc={pc:#010x} lr={lr:#010x}");
                self.debug_output.push(msg.clone());
                self.push_trace(msg);
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            "fs:USER" => self.handle_fs_user_ipc(tid, cmd_id, ipc, mem),
            "gsp::Gpu" => self.handle_gsp_ipc(tid, cmd_id, ipc, mem),
            "hid:USER" | "hid:SPVR" => {
                if cmd_id == 0x000A {
                    let shmem = self.alloc_handle(HandleKind::MemoryBlock {
                        kind: MemBlockKind::HidShmem,
                        addr: HID_SHMEM_BASE,
                        size: 0x4000,
                    });
                    mem.write32(ipc, 0x000A_0047);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 0x1400_0000);
                    mem.write32(ipc + 12, shmem);
                    for i in 0..5u32 {
                        let ev = self.alloc_handle(HandleKind::Event {
                            signaled: true,
                            sticky: false,
                        });
                        self.hid_events[i as usize] = Some(ev);
                        mem.write32(ipc + 16 + i * 4, ev);
                    }
                    self.push_trace(format!("T{tid} hid:USER GetIPCHandles"));
                } else {
                    mem.write32(ipc, (cmd_id << 16) | 0x0040);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                }
            }
            "APT:U" | "APT:A" | "APT:S" | "apt:U" | "apt:A" | "apt:S" => {
                self.handle_apt_ipc(tid, &target, cmd_id, ipc, mem);
            }
            "dsp::DSP" => self.handle_dsp_ipc(tid, cmd_id, ipc, mem),
            "y2r:u" => self.handle_y2r_ipc(tid, cmd_id, ipc, mem),
            "cfg:u" | "cfg:s" | "cfg:i" => self.handle_cfg_ipc(tid, cmd_id, ipc, mem),
            "cecd:u" | "cecd:s" => self.handle_cecd_ipc(tid, cmd_id, ipc, mem),
            "frd:u" | "frd:a" => self.handle_frd_ipc(tid, cmd_id, ipc, mem),
            "ir:USER" | "ir:rst" | "ir:u" => self.handle_ir_ipc(tid, cmd_id, ipc, mem),
            "ldr:ro" => {
                let tr = self.ldr_ro.handle_ipc(tid, cmd_id, ipc, mem);
                self.push_trace(tr);
            }
            "ptm:u" | "ptm:s" | "ptm:sysm" => match cmd_id {
                0x0007 => {
                    // GetAdapterState -> plugged in
                    mem.write32(ipc, 0x0007_0080);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 1);
                }
                0x0008 => {
                    // GetBatteryLevel -> 5 (full)
                    mem.write32(ipc, 0x0008_0080);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 5);
                }
                _ => {
                    mem.write32(ipc, (cmd_id << 16) | 0x0040);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                }
            },
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} {target} cmd {cmd_id:#06x} (stubbed OK)"));
            }
        }
        RESULT_SUCCESS
    }

    fn handle_apt_ipc(&mut self, tid: u32, target: &str, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0001 => {
                let mtx = self.alloc_handle(HandleKind::Mutex { locked_by: None });
                mem.write32(ipc, 0x0001_00C2);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, 0);
                mem.write32(ipc + 16, 0x0000_0000);
                mem.write32(ipc + 20, mtx);
                self.push_trace(format!("T{tid} {target} GetLockHandle -> {mtx:#x}"));
            }
            0x0002 => {
                let e1 = self.alloc_handle(HandleKind::Event { signaled: false, sticky: false });
                let e2 = self.alloc_handle(HandleKind::Event { signaled: true, sticky: false });
                mem.write32(ipc, 0x0002_0043);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0x0400_0000);
                mem.write32(ipc + 12, e1);
                mem.write32(ipc + 16, e2);
                self.push_trace(format!("T{tid} {target} Initialize -> ({e1:#x},{e2:#x})"));
            }
            0x0003 | 0x0043 | 0x003E | 0x004F => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} {target} cmd {cmd_id:#06x} OK"));
            }
            0x0006 => {
                // GetAppletInfo(app_id) -> (Result, title_id: u64, media_type: u8, registered: bool, loaded: bool, attrs: u32)
                let tid64 = self.fs.title_id;
                mem.write32(ipc, 0x0006_01C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, tid64 as u32);
                mem.write32(ipc + 12, (tid64 >> 32) as u32);
                mem.write32(ipc + 16, 2); // MediaType::GameCard
                mem.write32(ipc + 20, 1); // registered = true
                mem.write32(ipc + 24, 1); // loaded = true
                mem.write32(ipc + 28, 0); // attributes
            }
            0x0009 => {
                // IsRegistered(app_id) -> true (1)
                mem.write32(ipc, 0x0009_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x000B => {
                mem.write32(ipc, 0x000B_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x000D | 0x000E => {
                // ReceiveParameter / GlanceParameter -> SignalType::Wakeup (1) from HomeMenu (0x101)
                mem.write32(ipc, (cmd_id << 16) | 0x0104);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0x101);
                mem.write32(ipc + 12, 1); // SignalType::Wakeup
                mem.write32(ipc + 16, 0);
                mem.write32(ipc + 20, 0x10);
                mem.write32(ipc + 24, 0);
                mem.write32(ipc + 28, 0x02);
                mem.write32(ipc + 32, 0);
                self.push_trace(format!("T{tid} {target} ReceiveParameter -> Wakeup"));
            }
            0x0044 => {
                // APT::GetSharedFont -> load real cbf_std.bcfnt (+ 0x80 header, CFNT->CFNU, relocate to SHARED_FONT_BASE)
                let font_addr = SHARED_FONT_BASE;
                if !self.shared_font_loaded {
                    load_and_relocate_shared_font(&self.fs.user_dir, &mut mem.shared_font, font_addr);
                    mem.set_shared_font_vaddr(font_addr);
                    self.shared_font_loaded = true;
                }
                let h = self.alloc_handle(HandleKind::MemoryBlock {
                    kind: MemBlockKind::SharedFont,
                    addr: font_addr,
                    size: mem.shared_font.len() as u32,
                });
                mem.write32(ipc, 0x0044_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, font_addr);
                mem.write32(ipc + 12, 0);
                mem.write32(ipc + 16, h);
                self.push_trace(format!("T{tid} {target} GetSharedFont -> {font_addr:#x}"));
            }
            0x004B => {
                mem.write32(ipc, 0x004B_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, 0x02);
                mem.write32(ipc + 16, 0);
            }
            0x0050 => {
                mem.write32(ipc, 0x0050_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 30);
            }
            0x0102 => {
                mem.write32(ipc, 0x0102_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} {target} cmd {cmd_id:#06x} OK"));
            }
        }
    }

    fn handle_cfg_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0001 | 0x0401 | 0x0801 => {
                // GetConfigInfoBlk2(size=cmd[1], blk_id=cmd[2], map_desc=cmd[3], buf_addr=cmd[4])
                let size = mem.read32(ipc + 4).min(1024) as usize;
                let blk_id = mem.read32(ipc + 8);
                let dst = mem.read32(ipc + 16);
                let mut data = vec![0u8; size];
                match blk_id {
                    0x000A_0002 => {
                        // SystemLanguage (default 1 = English)
                        if !data.is_empty() {
                            data[0] = self.system_language.min(11);
                        }
                    }
                    0x000B_0000 => {
                        // CountryInfo: subregion=2, country=49 (US)
                        if data.len() >= 4 {
                            data[2] = 2;
                            data[3] = 49;
                        }
                    }
                    0x000A_0000 => {
                        // Username (UTF-16LE "Calamansi")
                        let name: Vec<u16> = "Calamansi".encode_utf16().collect();
                        for (i, ch) in name.iter().enumerate() {
                            if i * 2 + 1 < data.len() {
                                let b = ch.to_le_bytes();
                                data[i * 2] = b[0];
                                data[i * 2 + 1] = b[1];
                            }
                        }
                    }
                    0x0005_0005 => {
                        // Default StereoCameraSettings (prevents NaN projection uniforms)
                        const STEREO: [f32; 8] = [
                            62.0,
                            289.0,
                            76.80000305175781,
                            46.08000183105469,
                            10.0,
                            5.0,
                            55.58000183105469,
                            21.56999969482422,
                        ];
                        for (i, f) in STEREO.iter().enumerate() {
                            if i * 4 + 4 <= data.len() {
                                data[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
                            }
                        }
                    }
                    0x0007_0001 => {
                        // Sound output mode: 1 = Stereo
                        if !data.is_empty() {
                            data[0] = 1;
                        }
                    }
                    0x000F_0004 => {
                        // ConsoleModel: 2 = New 3DS XL, 0 = Old 3DS
                        if !data.is_empty() {
                            data[0] = if self.new_3ds_mode { 2 } else { 0 };
                        }
                    }
                    0x0013_0000 => {
                        // Unknown/EULA/Parental flags: 0x0000_0000
                    }
                    _ => {}
                }
                if dst != 0 {
                    mem.write_bytes(dst, &data);
                }
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} cfg:GetConfigBlk({blk_id:#010x}, sz={size}) -> {dst:#x}"));
            }
            0x0002 => {
                // SecureInfoGetRegion: -1 Auto -> USA (1), else 0=JPN, 1=USA, 2=EUR, 3=AUS, 4=CHN, 5=KOR, 6=TWN
                let reg = if self.region_value < 0 { 1u32 } else { (self.region_value as u32).min(6) };
                mem.write32(ipc, 0x0002_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, reg);
            }
            0x0003 => {
                // GenHashConsoleUnique -> stable non-zero hash
                mem.write32(ipc, 0x0003_00C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0x1234_5678);
                mem.write32(ipc + 12, 0x9ABC_DEF0);
            }
            0x0005 => {
                // GetSystemModel -> New 3DS XL (2) or Old 3DS (0)
                mem.write32(ipc, 0x0005_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, if self.new_3ds_mode { 2 } else { 0 });
            }
            0x0006 => {
                // GetModelNintendo2DS -> true (not 2DS)
                mem.write32(ipc, 0x0006_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x0009 => {
                // GetCountryCodeString -> "US"
                mem.write32(ipc, 0x0009_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, (b'U' as u32) | ((b'S' as u32) << 8));
            }
            0x000A => {
                // GetCountryCodeID -> 49 (US)
                mem.write32(ipc, 0x000A_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 49);
            }
            0x000B => {
                // IsCoppacsSupported -> true (USA)
                mem.write32(ipc, 0x000B_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
        }
    }

    fn handle_fs_user_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0801 | 0x0861 | 0x0862 | 0x0863 | 0x085A | 0x085B | 0x085C => {
                // Initialize / InitializeWithSdkVersion / SetPriority / GetPriority
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                if cmd_id == 0x0863 || cmd_id == 0x085B {
                    mem.write32(ipc, (cmd_id << 16) | 0x0080);
                    mem.write32(ipc + 8, 0);
                }
                self.push_trace(format!("T{tid} fs:USER cmd {cmd_id:#06x} OK"));
            }
            0x0802 => {
                // OpenFile(tx, arch_lo, arch_hi, path_type, path_size, mode, attrs, static_desc, path_ptr)
                let arch_lo = mem.read32(ipc + 8) as u64;
                let arch_hi = mem.read32(ipc + 12) as u64;
                let arch_h = arch_lo | (arch_hi << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let path_size = mem.read32(ipc + 20) as usize;
                let mode = mem.read32(ipc + 24);
                let path_ptr = mem.read32(ipc + 36);
                let raw_path = if path_ptr != 0 && path_size > 0 {
                    mem.read_bytes(path_ptr, path_size)
                } else {
                    Vec::new()
                };
                let kind = self
                    .fs
                    .open_archives
                    .get(&arch_h)
                    .copied()
                    .unwrap_or(ArchiveKind::SaveData);
                match self.fs.open_file(kind, path_type, &raw_path, mode) {
                    Ok(backend) => {
                        let fh = self.alloc_handle(HandleKind::FsFile);
                        self.fs.open_files.insert(fh, backend);
                        mem.write32(ipc, 0x0802_0042);
                        mem.write32(ipc + 4, RESULT_SUCCESS);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, fh);
                        self.push_trace(format!(
                            "T{tid} fs:OpenFile({kind:?}, '{}', m={mode:#x}) -> {fh:#x}",
                            FsHle::decode_path(path_type, &raw_path)
                        ));
                    }
                    Err(code) => {
                        mem.write32(ipc, 0x0802_0042);
                        mem.write32(ipc + 4, code);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, 0);
                        self.push_trace(format!(
                            "T{tid} fs:OpenFile({kind:?}, '{}', m={mode:#x}) -> ERR {code:#x}",
                            FsHle::decode_path(path_type, &raw_path)
                        ));
                    }
                }
            }
            0x0803 => {
                // OpenFileDirectly(tx, archive_id, arch_path_type, arch_path_size, file_path_type,
                //                  file_path_size, mode, attrs, arch_desc, arch_ptr, file_desc, file_ptr)
                let archive_id = mem.read32(ipc + 8);
                let arch_path_ptr = mem.read32(ipc + 40);
                let file_path_type = LowPathType::from_u32(mem.read32(ipc + 20));
                let file_path_size = mem.read32(ipc + 24) as usize;
                let mode = mem.read32(ipc + 28);
                let file_path_ptr = mem.read32(ipc + 48);
                let raw_path = if file_path_ptr != 0 && file_path_size > 0 {
                    mem.read_bytes(file_path_ptr, file_path_size)
                } else {
                    Vec::new()
                };
                let kind = if archive_id == 0x2345_678A {
                    let tid_lo = if arch_path_ptr != 0 {
                        mem.read32(arch_path_ptr)
                    } else {
                        0
                    };
                    let tid_hi = if arch_path_ptr != 0 {
                        mem.read32(arch_path_ptr.wrapping_add(4))
                    } else {
                        0
                    };
                    let ncch_tid = ((tid_hi as u64) << 32) | (tid_lo as u64);
                    if tid_hi == 0x0004_009B || tid_hi == 0x0004_00DB {
                        ArchiveKind::Ncch(ncch_tid)
                    } else {
                        ArchiveKind::Unknown(archive_id)
                    }
                } else {
                    ArchiveKind::from_id(archive_id)
                };
                match self.fs.open_file(kind, file_path_type, &raw_path, mode) {
                    Ok(backend) => {
                        let fh = self.alloc_handle(HandleKind::FsFile);
                        let sz = match &backend {
                            crate::fs_hle::OpenFileBackend::RomSlice { size, .. } => *size,
                            crate::fs_hle::OpenFileBackend::Memory(v) => v.len() as u64,
                            _ => 0,
                        };
                        self.fs.open_files.insert(fh, backend);
                        mem.write32(ipc, 0x0803_0042);
                        mem.write32(ipc + 4, RESULT_SUCCESS);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, fh);
                        self.push_trace(format!(
                            "T{tid} fs:OpenFileDirectly(arch={archive_id:#x}, sz={sz}) -> {fh:#x}"
                        ));
                    }
                    Err(code) => {
                        mem.write32(ipc, 0x0803_0042);
                        mem.write32(ipc + 4, code);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, 0);
                        self.push_trace(format!(
                            "T{tid} fs:OpenFileDirectly(arch={archive_id:#x}, type={file_path_type:?}) -> ERR {code:#x}"
                        ));
                    }
                }
            }
            0x0804 => {
                // DeleteFile(tx, arch_lo, arch_hi, path_type, path_size, static_desc, path_ptr)
                let arch_h = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let path_size = mem.read32(ipc + 20) as usize;
                let path_ptr = mem.read32(ipc + 28);
                let raw_path = mem.read_bytes(path_ptr, path_size);
                let kind = self.fs.open_archives.get(&arch_h).copied().unwrap_or(ArchiveKind::SaveData);
                let rc = self.fs.delete_file(kind, path_type, &raw_path);
                mem.write32(ipc, 0x0804_0040);
                mem.write32(ipc + 4, rc);
            }
            0x0805 => {
                // RenameFile(tx, src_arch_lo/hi, src_type, src_sz, dst_arch_lo/hi, dst_type, dst_sz, d1, p1, d2, p2)
                let s_arch = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                let s_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let s_sz = mem.read32(ipc + 20) as usize;
                let d_arch = (mem.read32(ipc + 24) as u64) | ((mem.read32(ipc + 28) as u64) << 32);
                let d_type = LowPathType::from_u32(mem.read32(ipc + 32));
                let d_sz = mem.read32(ipc + 36) as usize;
                let s_ptr = mem.read32(ipc + 44);
                let d_ptr = mem.read32(ipc + 52);
                let s_raw = mem.read_bytes(s_ptr, s_sz);
                let d_raw = mem.read_bytes(d_ptr, d_sz);
                let s_kind = self.fs.open_archives.get(&s_arch).copied().unwrap_or(ArchiveKind::SaveData);
                let d_kind = self.fs.open_archives.get(&d_arch).copied().unwrap_or(ArchiveKind::SaveData);
                let rc = self.fs.rename_file(s_kind, s_type, &s_raw, d_kind, d_type, &d_raw);
                mem.write32(ipc, 0x0805_0040);
                mem.write32(ipc + 4, rc);
            }
            0x0806 | 0x0807 => {
                // DeleteDirectory / DeleteDirectoryRecursively
                let arch_h = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let path_size = mem.read32(ipc + 20) as usize;
                let path_ptr = mem.read32(ipc + 28);
                let raw_path = mem.read_bytes(path_ptr, path_size);
                let kind = self.fs.open_archives.get(&arch_h).copied().unwrap_or(ArchiveKind::SaveData);
                let rc = self.fs.delete_dir(kind, path_type, &raw_path, cmd_id == 0x0807);
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, rc);
            }
            0x080D => {
                // ControlArchive(arch_lo, arch_hi, action, in_sz, out_sz, in_desc, in_ptr, out_desc, out_ptr)
                // Action 0 = CommitSaveDataChanges (always succeeds cleanly)
                let in_desc = mem.read32(ipc + 24);
                let in_ptr = mem.read32(ipc + 28);
                let out_desc = mem.read32(ipc + 32);
                let out_ptr = mem.read32(ipc + 36);
                mem.write32(ipc, 0x080D_0044);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, in_desc);
                mem.write32(ipc + 12, in_ptr);
                mem.write32(ipc + 16, out_desc);
                mem.write32(ipc + 20, out_ptr);
            }
            0x080F | 0x084C | 0x084D => {
                // FormatThisUserSaveData / FormatSaveData
                let rc = self.fs.format_save_data();
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, rc);
                self.push_trace(format!("T{tid} fs:FormatSaveData -> {rc:#x}"));
            }
            0x0808 => {
                // CreateFile(tx, arch_lo, arch_hi, path_type, path_size, attrs, size_lo, size_hi, desc, ptr)
                let arch_h = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let path_size = mem.read32(ipc + 20) as usize;
                let size = (mem.read32(ipc + 28) as u64) | ((mem.read32(ipc + 32) as u64) << 32);
                let path_ptr = mem.read32(ipc + 40);
                let raw_path = mem.read_bytes(path_ptr, path_size);
                let kind = self.fs.open_archives.get(&arch_h).copied().unwrap_or(ArchiveKind::SaveData);
                let rc = self.fs.create_file(kind, path_type, &raw_path, size);
                mem.write32(ipc, 0x0808_0040);
                mem.write32(ipc + 4, rc);
                self.push_trace(format!(
                    "T{tid} fs:CreateFile({kind:?}, '{}', sz={size}) -> {rc:#x}",
                    FsHle::decode_path(path_type, &raw_path)
                ));
            }
            0x0809 => {
                // CreateDirectory
                let arch_h = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 16));
                let path_size = mem.read32(ipc + 20) as usize;
                let path_ptr = mem.read32(ipc + 32);
                let raw_path = mem.read_bytes(path_ptr, path_size);
                let kind = self.fs.open_archives.get(&arch_h).copied().unwrap_or(ArchiveKind::SaveData);
                let rc = self.fs.create_dir(kind, path_type, &raw_path);
                mem.write32(ipc, 0x0809_0040);
                mem.write32(ipc + 4, rc);
            }
            0x080B => {
                // OpenDirectory
                let arch_h = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                let path_type = LowPathType::from_u32(mem.read32(ipc + 12));
                let path_size = mem.read32(ipc + 16) as usize;
                let path_ptr = mem.read32(ipc + 24);
                let raw_path = mem.read_bytes(path_ptr, path_size);
                let kind = self.fs.open_archives.get(&arch_h).copied().unwrap_or(ArchiveKind::SaveData);
                match self.fs.open_dir(kind, path_type, &raw_path) {
                    Ok(st) => {
                        let dh = self.alloc_handle(HandleKind::FsDir);
                        self.fs.open_dirs.insert(dh, st);
                        mem.write32(ipc, 0x080B_0042);
                        mem.write32(ipc + 4, RESULT_SUCCESS);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, dh);
                    }
                    Err(code) => {
                        mem.write32(ipc, 0x080B_0042);
                        mem.write32(ipc + 4, code);
                        mem.write32(ipc + 8, 0x0000_0010);
                        mem.write32(ipc + 12, 0);
                    }
                }
            }
            0x080C => {
                // OpenArchive(archive_id, path_type, path_size, static_desc, path_ptr)
                let archive_id = mem.read32(ipc + 4);
                match self.fs.open_archive(archive_id) {
                    Ok(ah) => {
                        mem.write32(ipc, 0x080C_00C0);
                        mem.write32(ipc + 4, RESULT_SUCCESS);
                        mem.write32(ipc + 8, ah as u32);
                        mem.write32(ipc + 12, (ah >> 32) as u32);
                        self.push_trace(format!("T{tid} fs:OpenArchive({archive_id:#x}) -> {ah}"));
                    }
                    Err(code) => {
                        mem.write32(ipc, 0x080C_00C0);
                        mem.write32(ipc + 4, code);
                        mem.write32(ipc + 8, 0);
                        mem.write32(ipc + 12, 0);
                        self.push_trace(format!("T{tid} fs:OpenArchive({archive_id:#x}) -> ERR {code:#x}"));
                    }
                }
            }
            0x0830 => {
                // CreateExtSaveDataLegacy(media_type, save_low, save_high, icon_size, dirs, files, map_desc, icon_ptr)
                let map_desc = mem.read32(ipc + 28);
                let icon_ptr = mem.read32(ipc + 32);
                let rc = self.fs.create_ext_save_data();
                mem.write32(ipc, 0x0830_0042);
                mem.write32(ipc + 4, rc);
                mem.write32(ipc + 8, map_desc);
                mem.write32(ipc + 12, icon_ptr);
                self.push_trace(format!("T{tid} fs:CreateExtSaveDataLegacy -> {rc:#x}"));
            }
            0x0851 => {
                // CreateExtSaveData(ExtSaveDataInfo[4], dirs, files, size_limit_lo/hi, icon_size, map_desc, icon_ptr)
                let map_desc = mem.read32(ipc + 40);
                let icon_ptr = mem.read32(ipc + 44);
                let rc = self.fs.create_ext_save_data();
                mem.write32(ipc, 0x0851_0042);
                mem.write32(ipc + 4, rc);
                mem.write32(ipc + 8, map_desc);
                mem.write32(ipc + 12, icon_ptr);
                self.push_trace(format!("T{tid} fs:CreateExtSaveData -> {rc:#x}"));
            }
            0x080E => {
                // CloseArchive(arch_lo, arch_hi)
                let ah = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                self.fs.close_archive(ah);
                mem.write32(ipc, 0x080E_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0812 => {
                // GetFreeBytes -> 64 MiB free
                mem.write32(ipc, 0x0812_00C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 64 * 1024 * 1024);
                mem.write32(ipc + 12, 0);
            }
            0x0813 => {
                // GetCardType -> 0 (CTR)
                mem.write32(ipc, 0x0813_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x0817 | 0x0818 | 0x0821 => {
                // IsSdmcDetected / IsSdmcWritable / CardSlotIsInserted -> true
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x0814 | 0x0815 | 0x0849 => {
                // GetArchiveResource -> 512B sector, 16KB cluster, 65536 total, 32768 free
                mem.write32(ipc, (cmd_id << 16) | 0x0140);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 512);
                mem.write32(ipc + 12, 16384);
                mem.write32(ipc + 16, 65536);
                mem.write32(ipc + 20, 32768);
            }
            0x0845 => {
                // GetFormatInfo(archive_id, ...)
                let archive_id = mem.read32(ipc + 4);
                if archive_id == 0x0000_0004 && !self.fs.is_save_data_formatted() {
                    mem.write32(ipc, 0x0845_0140);
                    mem.write32(ipc + 4, crate::fs_hle::RESULT_NOT_FORMATTED);
                    for off in [8u32, 12, 16, 20] {
                        mem.write32(ipc + off, 0);
                    }
                } else {
                    mem.write32(ipc, 0x0845_0140);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 512 * 1024); // total size
                    mem.write32(ipc + 12, 64);        // dirs
                    mem.write32(ipc + 16, 64);        // files
                    mem.write32(ipc + 20, 0);         // duplicate
                }
            }
            0x0865 | 0x086E | 0x0875 => {
                // ObsoletedSetSaveDataSecureValue / SetThisSaveDataSecureValue / SetSaveDataSecureValue
                let (slot, val) = if cmd_id == 0x086E {
                    let s = mem.read32(ipc + 4);
                    let v = (mem.read32(ipc + 8) as u64) | ((mem.read32(ipc + 12) as u64) << 32);
                    (s, v)
                } else {
                    let v = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                    let s = mem.read32(ipc + 12);
                    (s, v)
                };
                self.save_secure_values.insert(slot, val);
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} fs:SetSaveDataSecureValue(slot={slot}, val={val:#x})"));
            }
            0x0866 | 0x086F | 0x0876 => {
                // ObsoletedGetSaveDataSecureValue / GetThisSaveDataSecureValue / GetSaveDataSecureValue
                // Fixes Pokemon OR/AS / Sun / Ultra Sun false "The saved game data is corrupted" dialog!
                let slot = mem.read32(ipc + 4);
                let found = self.save_secure_values.get(&slot).copied();
                let exists = u32::from(found.is_some());
                let val = found.unwrap_or(0);
                if cmd_id == 0x0876 {
                    // (Result, exists, is_gamecard, value_lo, value_hi)
                    mem.write32(ipc, 0x0876_0140);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, exists);
                    mem.write32(ipc + 12, 0);
                    mem.write32(ipc + 16, val as u32);
                    mem.write32(ipc + 20, (val >> 32) as u32);
                } else {
                    // (Result, exists, value_lo, value_hi)
                    mem.write32(ipc, (cmd_id << 16) | 0x0100);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, exists);
                    mem.write32(ipc + 12, val as u32);
                    mem.write32(ipc + 16, (val >> 32) as u32);
                }
                self.push_trace(format!("T{tid} fs:GetSaveDataSecureValue(slot={slot}) -> exists={exists}"));
            }
            0x0868 => {
                // GetMediaType -> 2 (GameCard)
                mem.write32(ipc, 0x0868_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 2);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} fs:USER cmd {cmd_id:#06x} (stubbed OK)"));
            }
        }
    }

    fn handle_fs_file_ipc(&mut self, tid: u32, handle: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0801 => {
                // File::OpenSubFile(off_lo, off_hi, size_lo, size_hi) -> MoveHandle(1)
                let off = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                let sz = (mem.read32(ipc + 12) as u64) | ((mem.read32(ipc + 16) as u64) << 32);
                let sub = self
                    .fs
                    .open_files
                    .get(&handle)
                    .and_then(|f| f.open_subfile(off, sz));
                if let Some(backend) = sub {
                    let fh = self.alloc_handle(HandleKind::FsFile);
                    self.fs.open_files.insert(fh, backend);
                    mem.write32(ipc, 0x0801_0042);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 0x0000_0010);
                    mem.write32(ipc + 12, fh);
                    self.push_trace(format!("T{tid} File::OpenSubFile({handle:#x}, off={off:#x}, sz={sz:#x}) -> {fh:#x}"));
                } else {
                    mem.write32(ipc, 0x0801_0042);
                    mem.write32(ipc + 4, crate::fs_hle::RESULT_NOT_FOUND);
                    mem.write32(ipc + 8, 0x0000_0010);
                    mem.write32(ipc + 12, 0);
                }
            }
            0x0802 => {
                // File::Read(off_lo, off_hi, len, map_desc, buf_ptr)
                let off = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                let len = mem.read32(ipc + 12) as usize;
                let map_desc = mem.read32(ipc + 16);
                let buf_ptr = mem.read32(ipc + 20);
                let bytes = self
                    .fs
                    .open_files
                    .get_mut(&handle)
                    .map(|f| f.read_at(off, len))
                    .unwrap_or_default();
                if buf_ptr != 0 && !bytes.is_empty() {
                    mem.write_bytes(buf_ptr, &bytes);
                }
                mem.write32(ipc, 0x0802_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, bytes.len() as u32);
                mem.write32(ipc + 12, map_desc);
                mem.write32(ipc + 16, buf_ptr);
                if self.ipc_count < 300 || self.y2r.conversions_done > 0 {
                    self.push_trace(format!(
                        "T{tid} File::Read({handle:#x}, off={off:#x}, len={len:#x}) -> {}",
                        bytes.len()
                    ));
                }
            }
            0x0803 => {
                // File::Write(off_lo, off_hi, len, flags, map_desc, buf_ptr)
                let off = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                let len = mem.read32(ipc + 12) as usize;
                let map_desc = mem.read32(ipc + 20);
                let buf_ptr = mem.read32(ipc + 24);
                let data = mem.read_bytes(buf_ptr, len);
                let written = self
                    .fs
                    .open_files
                    .get_mut(&handle)
                    .map(|f| f.write_at(off, &data))
                    .unwrap_or(0);
                mem.write32(ipc, 0x0803_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, written as u32);
                mem.write32(ipc + 12, map_desc);
                mem.write32(ipc + 16, buf_ptr);
            }
            0x0804 => {
                // File::GetSize -> u64
                let sz = self
                    .fs
                    .open_files
                    .get_mut(&handle)
                    .map(|f| f.get_size())
                    .unwrap_or(0);
                mem.write32(ipc, 0x0804_00C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, sz as u32);
                mem.write32(ipc + 12, (sz >> 32) as u32);
            }
            0x0805 => {
                // File::SetSize(size_lo, size_hi)
                let sz = (mem.read32(ipc + 4) as u64) | ((mem.read32(ipc + 8) as u64) << 32);
                if let Some(f) = self.fs.open_files.get_mut(&handle) {
                    f.set_size(sz);
                }
                mem.write32(ipc, 0x0805_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0808 => {
                // File::Close
                self.fs.open_files.remove(&handle);
                mem.write32(ipc, 0x0808_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0809 | 0x080A => {
                // Flush / SetPriority
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x080B => {
                // GetPriority
                mem.write32(ipc, 0x080B_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x080C => {
                // File::OpenLinkFile -> MoveHandle(1)
                let linked = self.fs.open_files.get(&handle).and_then(|f| f.open_link());
                if let Some(backend) = linked {
                    let fh = self.alloc_handle(HandleKind::FsFile);
                    self.fs.open_files.insert(fh, backend);
                    mem.write32(ipc, 0x080C_0042);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, 0x0000_0010);
                    mem.write32(ipc + 12, fh);
                    self.push_trace(format!("T{tid} File::OpenLinkFile({handle:#x}) -> {fh:#x}"));
                } else {
                    mem.write32(ipc, 0x080C_0042);
                    mem.write32(ipc + 4, crate::fs_hle::RESULT_NOT_FOUND);
                    mem.write32(ipc + 8, 0x0000_0010);
                    mem.write32(ipc + 12, 0);
                }
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} File::{cmd_id:#06x} (stubbed OK)"));
            }
        }
    }

    fn handle_fs_dir_ipc(&mut self, handle: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0801 => {
                // Directory::Read(count, map_desc, buf_ptr)
                let max_count = mem.read32(ipc + 4) as usize;
                let map_desc = mem.read32(ipc + 8);
                let buf_ptr = mem.read32(ipc + 12);
                let mut written = 0usize;
                if let Some(dir) = self.fs.open_dirs.get_mut(&handle) {
                    while written < max_count && dir.cursor < dir.entries.len() {
                        let (ref name, is_dir, size) = dir.entries[dir.cursor];
                        dir.cursor += 1;
                        let mut entry = [0u8; 0x228];
                        for (i, ch) in name.encode_utf16().take(260).enumerate() {
                            let b = ch.to_le_bytes();
                            entry[i * 2] = b[0];
                            entry[i * 2 + 1] = b[1];
                        }
                        if is_dir {
                            entry[0x21C] = 1;
                        }
                        entry[0x220..0x228].copy_from_slice(&size.to_le_bytes());
                        mem.write_bytes(buf_ptr.wrapping_add((written * 0x228) as u32), &entry);
                        written += 1;
                    }
                }
                mem.write32(ipc, 0x0801_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, written as u32);
                mem.write32(ipc + 12, map_desc);
                mem.write32(ipc + 16, buf_ptr);
            }
            0x0802 => {
                self.fs.open_dirs.remove(&handle);
                mem.write32(ipc, 0x0802_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
        }
    }

    fn handle_dsp_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0001 => {
                // RecvData -> 1 (DSP ready)
                mem.write32(ipc, 0x0001_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x0002 | 0x0004 => {
                // RecvDataIsReady / SendDataIsEmpty -> true
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x000C => {
                // ConvertProcessAddressFromDspDram(addr)
                let addr = mem.read32(ipc + 4);
                let vaddr = (addr << 1).wrapping_add(DSP_RAM_BASE + 0x40000);
                mem.write32(ipc, 0x000C_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, vaddr);
            }
            0x000D => {
                // WriteProcessPipe(channel, size, static_desc, buf_ptr)
                let channel = (mem.read32(ipc + 4) as usize).min(3);
                let size = mem.read32(ipc + 8) as usize;
                let buf_ptr = mem.read32(ipc + 16);
                let state_byte = if size > 0 && buf_ptr != 0 {
                    mem.read8(buf_ptr)
                } else {
                    0
                };
                if channel == 2 && state_byte == 0 {
                    // Audio pipe Initialize -> push the 15 DSP struct DRAM addresses!
                    self.dsp_pipe_data[2].clear();
                    let addrs: [u16; 16] = [
                        15,     // count
                        0x8000, // frame_counter
                        0x8002, // source_configurations
                        0x8902, // source_statuses
                        0x8A82, // adpcm_coefficients
                        0x8BC2, // dsp_configuration
                        0x8C62, // dsp_status
                        0x8C72, // final_samples
                        0x8E72, // intermediate_mix_samples
                        0x9672, // compressor
                        0x9682, // dsp_debug
                        0x9782, 0x9792, 0x97A2, 0x97B2, 0x97C2,
                    ];
                    for w in addrs {
                        let b = w.to_le_bytes();
                        self.dsp_pipe_data[2].push_back(b[0]);
                        self.dsp_pipe_data[2].push_back(b[1]);
                    }
                    self.dsp_initialized = true;
                    if let Some(ev) = self.dsp_pipe_events[2] {
                        self.signal_event(ev);
                    }
                }
                mem.write32(ipc, 0x000D_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} dsp:WritePipe(ch={channel}, sz={size}, b0={state_byte})"));
            }
            0x000E | 0x0010 => {
                // ReadPipe / ReadPipeIfPossible(channel, peer, size) -> writes to static receive buf at TLS+0x180
                let channel = (mem.read32(ipc + 4) as usize).min(3);
                let size = (mem.read32(ipc + 12) & 0xFFFF) as usize;
                let recv_buf_addr = mem.read32(ipc + 0x104); // TLS+0x184 static buffer target
                let avail = self.dsp_pipe_data[channel].len().min(size);
                let mut out = Vec::with_capacity(avail);
                for _ in 0..avail {
                    if let Some(b) = self.dsp_pipe_data[channel].pop_front() {
                        out.push(b);
                    }
                }
                if recv_buf_addr != 0 && !out.is_empty() {
                    mem.write_bytes(recv_buf_addr, &out);
                }
                if cmd_id == 0x000E {
                    mem.write32(ipc, 0x000E_0042);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, ((out.len() as u32) << 14) | 2);
                    mem.write32(ipc + 12, recv_buf_addr);
                } else {
                    mem.write32(ipc, 0x0010_0082);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    mem.write32(ipc + 8, out.len() as u32);
                    mem.write32(ipc + 12, ((out.len() as u32) << 14) | 2);
                    mem.write32(ipc + 16, recv_buf_addr);
                }
            }
            0x000F => {
                // GetPipeReadableSize(channel, peer)
                let channel = (mem.read32(ipc + 4) as usize).min(3);
                let avail = self.dsp_pipe_data[channel].len() as u32;
                mem.write32(ipc, 0x000F_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, avail);
            }
            0x0011 => {
                // LoadComponent(size, prog_mask, data_mask, map_desc, ptr)
                let prog_mask = mem.read32(ipc + 8);
                let data_mask = mem.read32(ipc + 12);
                let map_desc = mem.read32(ipc + 16);
                let ptr = mem.read32(ipc + 20);
                mem.write32(ipc, 0x0011_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1); // loaded = true
                mem.write32(ipc + 12, prog_mask);
                mem.write32(ipc + 16, data_mask);
                mem.write32(ipc + 20, map_desc);
                mem.write32(ipc + 24, ptr);
                self.push_trace(format!("T{tid} dsp:LoadComponent OK"));
            }
            0x0015 => {
                // RegisterInterruptEvents(interrupt, channel, desc, event_handle)
                let intr = mem.read32(ipc + 4);
                let channel = (mem.read32(ipc + 8) as usize).min(3);
                let ev_handle = mem.read32(ipc + 16);
                if intr == 2 {
                    self.dsp_pipe_events[channel] = if ev_handle != 0 { Some(ev_handle) } else { None };
                    if ev_handle != 0 && !self.dsp_pipe_data[channel].is_empty() {
                        self.signal_event(ev_handle);
                    }
                }
                mem.write32(ipc, 0x0015_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0016 => {
                // GetSemaphoreEventHandle
                let ev = if let Some(ev) = self.dsp_semaphore_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: true,
                        sticky: false,
                    });
                    self.dsp_semaphore_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x0016_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, ev);
            }
            0x001F => {
                // GetHeadphoneStatus -> false
                mem.write32(ipc, 0x001F_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
        }
    }

    fn handle_gsp_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0001 => {
                // WriteHWRegs(reg_addr, size, static_desc, data_ptr)
                let reg_addr = mem.read32(ipc + 4);
                let size = mem.read32(ipc + 8).min(0x80);
                let data_ptr = mem.read32(ipc + 16);
                for off in (0..size).step_by(4) {
                    let val = mem.read32(data_ptr.wrapping_add(off));
                    let r = reg_addr.wrapping_add(off);
                    self.gsp_hw_regs.insert(r, val);
                    // Sniff direct LCD framebuffer address & active_fb writes
                    match r {
                        0x400468 => {
                            if val != 0 {
                                self.top_fb_addrs[0] = Memory3ds::phys_to_virt(val);
                                if (self.top_fb.active_fb & 1) == 0 || self.top_fb_addrs[1] == 0 {
                                    self.top_fb.left_fb_vaddr = self.top_fb_addrs[0];
                                }
                                self.top_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x40046C => {
                            if val != 0 {
                                self.top_fb_addrs[1] = Memory3ds::phys_to_virt(val);
                                if (self.top_fb.active_fb & 1) == 1 || self.top_fb_addrs[0] == 0 {
                                    self.top_fb.left_fb_vaddr = self.top_fb_addrs[1];
                                }
                                self.top_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x400478 => {
                            self.top_fb.active_fb = val & 1;
                            let a = self.top_fb_addrs[(val & 1) as usize];
                            if a != 0 {
                                self.top_fb.left_fb_vaddr = a;
                                self.top_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x400470 => self.top_fb.format = val,
                        0x400490 => self.top_fb.stride = val,
                        0x400568 => {
                            if val != 0 {
                                self.bottom_fb_addrs[0] = Memory3ds::phys_to_virt(val);
                                if (self.bottom_fb.active_fb & 1) == 0 || self.bottom_fb_addrs[1] == 0 {
                                    self.bottom_fb.left_fb_vaddr = self.bottom_fb_addrs[0];
                                }
                                self.bottom_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x40056C => {
                            if val != 0 {
                                self.bottom_fb_addrs[1] = Memory3ds::phys_to_virt(val);
                                if (self.bottom_fb.active_fb & 1) == 1 || self.bottom_fb_addrs[0] == 0 {
                                    self.bottom_fb.left_fb_vaddr = self.bottom_fb_addrs[1];
                                }
                                self.bottom_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x400578 => {
                            self.bottom_fb.active_fb = val & 1;
                            let a = self.bottom_fb_addrs[(val & 1) as usize];
                            if a != 0 {
                                self.bottom_fb.left_fb_vaddr = a;
                                self.bottom_fb.valid = true;
                                self.gsp_presented = true;
                            }
                        }
                        0x400570 => self.bottom_fb.format = val,
                        0x400590 => self.bottom_fb.stride = val,
                        _ => {}
                    }
                }
                mem.write32(ipc, 0x0001_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0002 => {
                // WriteHWRegsWithMask
                let reg_addr = mem.read32(ipc + 4);
                let size = mem.read32(ipc + 8).min(0x80);
                let data_ptr = mem.read32(ipc + 16);
                let mask_ptr = mem.read32(ipc + 24);
                for off in (0..size).step_by(4) {
                    let r = reg_addr.wrapping_add(off);
                    let cur = *self.gsp_hw_regs.get(&r).unwrap_or(&0);
                    let val = mem.read32(data_ptr.wrapping_add(off));
                    let mask = mem.read32(mask_ptr.wrapping_add(off));
                    let merged = (cur & !mask) | (val & mask);
                    self.gsp_hw_regs.insert(r, merged);
                    match r {
                        0x400468 | 0x40046C if merged != 0 => {
                            self.top_fb.left_fb_vaddr = Memory3ds::phys_to_virt(merged);
                            self.top_fb.valid = true;
                            self.gsp_presented = true;
                        }
                        0x400470 => self.top_fb.format = merged,
                        0x400490 => self.top_fb.stride = merged,
                        0x400568 | 0x40056C if merged != 0 => {
                            self.bottom_fb.left_fb_vaddr = Memory3ds::phys_to_virt(merged);
                            self.bottom_fb.valid = true;
                            self.gsp_presented = true;
                        }
                        0x400570 => self.bottom_fb.format = merged,
                        0x400590 => self.bottom_fb.stride = merged,
                        _ => {}
                    }
                }
                mem.write32(ipc, 0x0002_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0004 => {
                // ReadHWRegs(reg_addr, size) -> static recv buf at TLS+0x184
                let reg_addr = mem.read32(ipc + 4);
                let size = mem.read32(ipc + 8).min(0x80);
                let dst = mem.read32(ipc + 0x104);
                if dst != 0 {
                    for off in (0..size).step_by(4) {
                        let r = reg_addr.wrapping_add(off);
                        let val = *self.gsp_hw_regs.get(&r).unwrap_or(&0);
                        mem.write32(dst.wrapping_add(off), val);
                    }
                }
                mem.write32(ipc, 0x0004_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, (size << 14) | 2);
                mem.write32(ipc + 12, dst);
            }
            0x0005 => {
                // SetBufferSwap(screen_id, FramebufferInfo)
                let screen_id = mem.read32(ipc + 4);
                let active_fb = mem.read32(ipc + 8);
                let left_paddr = mem.read32(ipc + 12);
                let right_paddr = mem.read32(ipc + 16);
                let stride = mem.read32(ipc + 20);
                let format = mem.read32(ipc + 24);
                let cfg = GspFramebufferConfig {
                    active_fb,
                    left_fb_vaddr: Memory3ds::phys_to_virt(left_paddr),
                    right_fb_vaddr: Memory3ds::phys_to_virt(right_paddr),
                    stride,
                    format,
                    valid: left_paddr != 0,
                };
                if screen_id == 0 {
                    self.top_fb = cfg;
                } else {
                    self.bottom_fb = cfg;
                }
                if cfg.valid {
                    self.gsp_presented = true;
                }
                mem.write32(ipc, 0x0005_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} gsp:SetBufferSwap scr={screen_id} addr={left_paddr:#x}"));
            }
            0x000C => {
                // TriggerCmdReqQueue -> drain GX command queue in GSP shared memory
                let prev_cmds = self.pica.cmd_lists_processed;
                self.process_gx_cmd_queue(mem);
                // Calamansi critical fix (`delay_game_render_thread_us`): yield render thread
                // after submitting a 3D command list so animation/gameplay threads keep steady cadence.
                if self.delay_game_render_thread_us > 0 && self.pica.cmd_lists_processed > prev_cmds {
                    let yield_slices = (self.delay_game_render_thread_us / 1500).clamp(1, 8);
                    if let Some(t) = self.threads.get_mut(self.current_thread) {
                        t.wait = ThreadWait::Sleeping(yield_slices);
                    }
                    self.system_tick = self
                        .system_tick
                        .wrapping_add((self.delay_game_render_thread_us as u64) * 268);
                }
                mem.write32(ipc, 0x000C_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0013 => {
                // RegisterInterruptRelayQueue(flags, desc, event_handle) -> (Result, thread_id, shmem)
                let ev_handle = mem.read32(ipc + 12);
                if ev_handle != 0 {
                    self.gsp_interrupt_event = Some(ev_handle);
                }
                let shmem = self.alloc_handle(HandleKind::MemoryBlock {
                    kind: MemBlockKind::GspShmem,
                    addr: GSP_SHMEM_BASE,
                    size: 0x4000,
                });
                mem.write32(ipc, 0x0013_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0); // thread_id = 0
                mem.write32(ipc + 12, 0);
                mem.write32(ipc + 16, shmem);
                self.push_trace(format!(
                    "T{tid} gsp:RegisterInterruptRelayQueue(ev={ev_handle:#x}) -> shmem={shmem:#x}"
                ));
            }
            0x0016 => {
                // AcquireRight
                mem.write32(ipc, 0x0016_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} gsp:AcquireRight"));
            }
            0x0018 => {
                // ImportDisplayCaptureInfo -> return current top/bottom FB info
                mem.write32(ipc, 0x0018_0240);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for w in 0..8u32 {
                    mem.write32(ipc + 8 + w * 4, 0);
                }
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
        }
    }

    /// Drain GX command queue from `gsp_shmem + 0x800`, execute synchronously on PICA200, and push completion interrupts!
    fn process_gx_cmd_queue(&mut self, mem: &mut Memory3ds) {
        let queue_base = mem.gsp_vaddr + 0x800;
        let header = mem.read32(queue_base);
        let idx = header & 0xFF;
        let count = (header >> 8) & 0xFF;
        for i in 0..count.min(15) {
            let slot = (idx + i) % 15;
            let cmd_addr = queue_base + 0x20 + slot * 0x20;
            let cmd_id = mem.read8(cmd_addr);
            match cmd_id & 0x7F {
                0x00 => {
                    // RequestDma(src, dst, size)
                    let src = Memory3ds::phys_to_virt(mem.read32(cmd_addr + 4));
                    let dst = Memory3ds::phys_to_virt(mem.read32(cmd_addr + 8));
                    let size = mem.read32(cmd_addr + 12) as usize;
                    mem.copy_bytes(dst, src, size);
                    self.schedule_gsp_interrupt(GspInterruptId::Dma);
                }
                0x01 => {
                    // ProcessCommandList(addr, size, flags) -> execute on PICA200, delay interrupt!
                    let addr = Memory3ds::phys_to_virt(mem.read32(cmd_addr + 4));
                    let size = mem.read32(cmd_addr + 8);
                    self.pica.execute_work(
                        GxWorkItem::ProcessCmdList(PendingPicaCmdList { addr, size }),
                        mem,
                    );
                    self.schedule_gsp_interrupt(GspInterruptId::P3d);
                }
                0x02 => {
                    // SetMemoryFill -> execute on PICA200, delay interrupt!
                    // If both buffers are set, GSP dispatches PSC0 only.
                    let raw_start1 = mem.read32(cmd_addr + 4);
                    let raw_start2 = mem.read32(cmd_addr + 16);
                    let work = PendingMemoryFill {
                        start1: Memory3ds::phys_to_virt(raw_start1),
                        val1: mem.read32(cmd_addr + 8),
                        end1: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 12)),
                        start2: Memory3ds::phys_to_virt(raw_start2),
                        val2: mem.read32(cmd_addr + 20),
                        end2: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 24)),
                        control: mem.read32(cmd_addr + 28),
                    };
                    self.pica.execute_work(GxWorkItem::MemoryFill(work), mem);
                    let has_both = raw_start1 != 0 && raw_start2 != 0;
                    if has_both || raw_start1 != 0 {
                        self.schedule_gsp_interrupt(GspInterruptId::Psc0);
                    } else if raw_start2 != 0 {
                        self.schedule_gsp_interrupt(GspInterruptId::Psc1);
                    }
                }
                0x03 => {
                    // SetDisplayTransfer -> execute on PICA200, delay interrupt!
                    let work = PendingDisplayTransfer {
                        in_addr: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 4)),
                        out_addr: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 8)),
                        in_dim: mem.read32(cmd_addr + 12),
                        out_dim: mem.read32(cmd_addr + 16),
                        flags: mem.read32(cmd_addr + 20),
                    };
                    self.pica.execute_work(GxWorkItem::DisplayTransfer(work), mem);
                    self.gsp_presented = true;
                    self.schedule_gsp_interrupt(GspInterruptId::Ppf);
                }
                0x04 => {
                    // SetTextureCopy -> execute on PICA200, delay interrupt!
                    let work = PendingTextureCopy {
                        in_addr: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 4)),
                        out_addr: Memory3ds::phys_to_virt(mem.read32(cmd_addr + 8)),
                        size: mem.read32(cmd_addr + 12),
                        in_dim: mem.read32(cmd_addr + 16),
                        out_dim: mem.read32(cmd_addr + 20),
                        flags: mem.read32(cmd_addr + 24),
                    };
                    self.pica.execute_work(GxWorkItem::TextureCopy(work), mem);
                    self.schedule_gsp_interrupt(GspInterruptId::Ppf);
                }
                _ => {}
            }
        }
        let next_idx = (idx + count) % 15;
        mem.write32(queue_base, next_idx & 0xFF);
    }

    fn handle_y2r_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        let pop_buf = |mem: &mut Memory3ds| ConversionBuffer {
            address: mem.read32(ipc + 4),
            image_size: mem.read32(ipc + 8),
            transfer_unit: (mem.read32(ipc + 12) & 0xFFFF) as u16,
            gap: (mem.read32(ipc + 16) & 0xFFFF) as u16,
        };
        match cmd_id {
            0x0001 => {
                self.y2r.input_format = (mem.read32(ipc + 4) & 0xFF) as u8;
                mem.write32(ipc, 0x0001_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0002 => {
                mem.write32(ipc, 0x0002_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.input_format as u32);
            }
            0x0003 => {
                self.y2r.output_format = (mem.read32(ipc + 4) & 0xFF) as u8;
                mem.write32(ipc, 0x0003_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0004 => {
                mem.write32(ipc, 0x0004_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.output_format as u32);
            }
            0x0005 => {
                self.y2r.rotation = (mem.read32(ipc + 4) & 0xFF) as u8;
                mem.write32(ipc, 0x0005_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0006 => {
                mem.write32(ipc, 0x0006_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.rotation as u32);
            }
            0x0007 => {
                self.y2r.block_alignment = (mem.read32(ipc + 4) & 0xFF) as u8;
                mem.write32(ipc, 0x0007_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0008 => {
                mem.write32(ipc, 0x0008_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.block_alignment as u32);
            }
            0x0009 => {
                self.y2r.spacial_dithering = (mem.read32(ipc + 4) & 0xFF) != 0;
                mem.write32(ipc, 0x0009_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x000A => {
                mem.write32(ipc, 0x000A_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.spacial_dithering as u32);
            }
            0x000B => {
                self.y2r.temporal_dithering = (mem.read32(ipc + 4) & 0xFF) != 0;
                mem.write32(ipc, 0x000B_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x000C => {
                mem.write32(ipc, 0x000C_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.temporal_dithering as u32);
            }
            0x000D => {
                self.y2r.transfer_end_interrupt = (mem.read32(ipc + 4) & 0xFF) != 0;
                mem.write32(ipc, 0x000D_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x000E => {
                mem.write32(ipc, 0x000E_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.transfer_end_interrupt as u32);
            }
            0x000F => {
                // GetTransferEndEvent -> CopyHandle(1)
                let ev = if let Some(ev) = self.y2r.completion_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    self.y2r.completion_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x000F_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0x0000_0000);
                mem.write32(ipc + 12, ev);
            }
            0x0010 => {
                self.y2r.src_y = pop_buf(mem);
                mem.write32(ipc, 0x0010_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0011 => {
                self.y2r.src_u = pop_buf(mem);
                mem.write32(ipc, 0x0011_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0012 => {
                self.y2r.src_v = pop_buf(mem);
                mem.write32(ipc, 0x0012_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0013 => {
                self.y2r.src_yuyv = pop_buf(mem);
                mem.write32(ipc, 0x0013_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0014..=0x0017 | 0x0019 => {
                // IsFinishedSending* / IsFinishedReceiving -> true
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x0018 => {
                self.y2r.dst = pop_buf(mem);
                mem.write32(ipc, 0x0018_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x001A => {
                let w = (mem.read32(ipc + 4) & 0xFFFF) as u16;
                let rc = if w == 0 || w > 1024 || w % 8 != 0 {
                    0xE0E0_53FD
                } else {
                    self.y2r.input_line_width = w;
                    RESULT_SUCCESS
                };
                mem.write32(ipc, 0x001A_0040);
                mem.write32(ipc + 4, rc);
            }
            0x001B => {
                mem.write32(ipc, 0x001B_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.input_line_width as u32);
            }
            0x001C => {
                let h = (mem.read32(ipc + 4) & 0xFFFF) as u16;
                let rc = if h == 0 || h > 1024 {
                    0xE0E0_53FD
                } else {
                    if h != 1024 {
                        self.y2r.input_lines = h;
                    }
                    RESULT_SUCCESS
                };
                mem.write32(ipc, 0x001C_0040);
                mem.write32(ipc + 4, rc);
            }
            0x001D => {
                mem.write32(ipc, 0x001D_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.input_lines as u32);
            }
            0x001E => {
                for i in 0..4u32 {
                    let w = mem.read32(ipc + 4 + i * 4);
                    self.y2r.coefficients[(i * 2) as usize] = (w & 0xFFFF) as i16;
                    self.y2r.coefficients[(i * 2 + 1) as usize] = ((w >> 16) & 0xFFFF) as i16;
                }
                mem.write32(ipc, 0x001E_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x001F => {
                mem.write32(ipc, 0x001F_0140);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for i in 0..4u32 {
                    let lo = self.y2r.coefficients[(i * 2) as usize] as u16 as u32;
                    let hi = self.y2r.coefficients[(i * 2 + 1) as usize] as u16 as u32;
                    mem.write32(ipc + 8 + i * 4, lo | (hi << 16));
                }
            }
            0x0020 => {
                let idx = mem.read32(ipc + 4);
                let rc = if self.y2r.set_standard_coefficient(idx) {
                    RESULT_SUCCESS
                } else {
                    0xE0E0_53ED
                };
                mem.write32(ipc, 0x0020_0040);
                mem.write32(ipc + 4, rc);
            }
            0x0021 => {
                let idx = mem.read32(ipc + 4) as usize;
                if let Some(c) = STANDARD_COEFFICIENTS.get(idx) {
                    mem.write32(ipc, 0x0021_0140);
                    mem.write32(ipc + 4, RESULT_SUCCESS);
                    for i in 0..4u32 {
                        let lo = c[(i * 2) as usize] as u16 as u32;
                        let hi = c[(i * 2 + 1) as usize] as u16 as u32;
                        mem.write32(ipc + 8 + i * 4, lo | (hi << 16));
                    }
                } else {
                    mem.write32(ipc, 0x0021_0040);
                    mem.write32(ipc + 4, 0xE0E0_53ED);
                }
            }
            0x0022 => {
                self.y2r.alpha = (mem.read32(ipc + 4) & 0xFFFF) as u16;
                mem.write32(ipc, 0x0022_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0023 => {
                mem.write32(ipc, 0x0023_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, self.y2r.alpha as u32);
            }
            0x0026 => {
                // StartConversion -> run immediately and signal completion event
                self.y2r.perform_conversion(mem);
                if let Some(ev) = self.y2r.completion_event {
                    self.signal_event(ev);
                }
                mem.write32(ipc, 0x0026_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                if self.y2r.conversions_done <= 3 {
                    self.push_trace(format!(
                        "T{tid} y2r:StartConversion #{} {}x{} in={} out={} rot={} align={} dst={:#x}",
                        self.y2r.conversions_done,
                        self.y2r.input_line_width,
                        self.y2r.input_lines,
                        self.y2r.input_format,
                        self.y2r.output_format,
                        self.y2r.rotation,
                        self.y2r.block_alignment,
                        self.y2r.dst.address
                    ));
                }
            }
            0x0027 => {
                mem.write32(ipc, 0x0027_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0028 | 0x002A => {
                // IsBusyConversion / PingProcess -> false/0
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x0029 => {
                // SetPackageParameter(ConversionParameters: 3 words)
                let w0 = mem.read32(ipc + 4);
                let w1 = mem.read32(ipc + 8);
                let w2 = mem.read32(ipc + 12);
                self.y2r.input_format = (w0 & 0xFF) as u8;
                self.y2r.output_format = ((w0 >> 8) & 0xFF) as u8;
                self.y2r.rotation = ((w0 >> 16) & 0xFF) as u8;
                self.y2r.block_alignment = ((w0 >> 24) & 0xFF) as u8;
                let width = (w1 & 0xFFFF) as u16;
                let lines = ((w1 >> 16) & 0xFFFF) as u16;
                let std_c = w2 & 0xFF;
                self.y2r.padding = ((w2 >> 8) & 0xFF) as u8;
                self.y2r.alpha = ((w2 >> 16) & 0xFFFF) as u16;
                let mut rc = RESULT_SUCCESS;
                if width == 0 || width > 1024 || width % 8 != 0 {
                    rc = 0xE0E0_53FD;
                } else {
                    self.y2r.input_line_width = width;
                    if lines == 0 || lines > 1024 {
                        rc = 0xE0E0_53FD;
                    } else {
                        if lines != 1024 {
                            self.y2r.input_lines = lines;
                        }
                        if !self.y2r.set_standard_coefficient(std_c) {
                            rc = 0xE0E0_53ED;
                        }
                    }
                }
                mem.write32(ipc, 0x0029_0040);
                mem.write32(ipc + 4, rc);
            }
            0x002B => {
                self.y2r.driver_initialize();
                if let Some(ev) = self.y2r.completion_event {
                    if let Some(HandleKind::Event { signaled, .. }) = self.handles.get_mut(&ev) {
                        *signaled = false;
                    }
                }
                mem.write32(ipc, 0x002B_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x002C => {
                mem.write32(ipc, 0x002C_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
        }
    }

    fn handle_cecd_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x000D => {
                // GetCecInfoBuffer(state_out, buf_desc, buf_ptr) -> state=0 (CEC_STATE_IDLE)
                let buf_desc = mem.read32(ipc + 12);
                let buf_ptr = mem.read32(ipc + 16);
                let buf_sz = ((buf_desc >> 4) as usize).min(0x1000);
                if buf_ptr != 0 && buf_sz > 0 {
                    mem.write_bytes(buf_ptr, &vec![0u8; buf_sz]);
                }
                mem.write32(ipc, 0x000D_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0); // CEC_STATE_IDLE
                mem.write32(ipc + 12, buf_desc);
                mem.write32(ipc + 16, buf_ptr);
            }
            0x000E => {
                // GetCecStateAbbreviated -> 1 (CEC_STATE_ABBREV_IDLE)
                mem.write32(ipc, 0x000E_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
            }
            0x000F => {
                // GetChangeStateEventHandle
                let ev = if let Some(ev) = self.cecd_change_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    self.cecd_change_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x000F_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, ev);
            }
            0x000A => {
                // OpenAndRead / Open -> return NoData (0xC8806865) cleanly so games don't spin reading StreetPass
                mem.write32(ipc, 0x000A_0080);
                mem.write32(ipc + 4, 0xC880_6865);
                mem.write32(ipc + 8, 0);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} cecd:u cmd {cmd_id:#06x} OK"));
            }
        }
    }

    fn handle_frd_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        // Horizon OS `frd:u` / `frd:a` service: prevents Mario Kart 7 infinite
        // friend-list polling loop when `GetFriendKeyList` returned stale non-zero count.
        match cmd_id {
            0x0001 | 0x0002 => {
                // HasLoggedIn / IsOnline -> false (0)
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x0005 => {
                // GetMyFriendKey -> 16-byte zeroed FriendKey
                mem.write32(ipc, 0x0005_0140);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for i in 0..4u32 {
                    mem.write32(ipc + 8 + i * 4, 0);
                }
            }
            0x0006 => {
                // GetMyPreference(is_public, show_game, show_history)
                mem.write32(ipc, 0x0006_0100);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1);
                mem.write32(ipc + 12, 1);
                mem.write32(ipc + 16, 0);
            }
            0x0007 => {
                // GetMyProfile (8 bytes: region=1, country=49, area=1, lang=1, platform=1)
                mem.write32(ipc, 0x0007_00C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 1 | (49 << 8) | (1 << 16) | (1 << 24));
                mem.write32(ipc + 12, 1);
            }
            0x0008 => {
                // GetMyPresence -> static recv buf at TLS+0x184 (0x12C bytes zeroed)
                let dst = mem.read32(ipc + 0x104);
                if dst != 0 {
                    mem.write_bytes(dst, &[0u8; 0x12C]);
                }
                mem.write32(ipc, 0x0008_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, (0x12Cu32 << 14) | 2);
                mem.write32(ipc + 12, dst);
            }
            0x0009 => {
                // GetMyScreenName -> UTF-16LE "Calamansi" (24 bytes = 6 words)
                mem.write32(ipc, 0x0009_01C0);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                let mut raw = [0u8; 24];
                for (i, ch) in "Calamansi".encode_utf16().take(10).enumerate() {
                    let b = ch.to_le_bytes();
                    raw[i * 2] = b[0];
                    raw[i * 2 + 1] = b[1];
                }
                for i in 0..6u32 {
                    let w = u32::from_le_bytes(raw[(i * 4) as usize..(i * 4 + 4) as usize].try_into().unwrap_or([0; 4]));
                    mem.write32(ipc + 8 + i * 4, w);
                }
            }
            0x000A => {
                // GetMyMii -> 0x60 bytes (24 words) zeroed
                mem.write32(ipc, 0x000A_0640);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for i in 0..24u32 {
                    mem.write32(ipc + 8 + i * 4, 0);
                }
            }
            0x000C | 0x000D => {
                // GetMyPlayingGame / GetMyFavoriteGame (16 bytes = 4 words)
                mem.write32(ipc, (cmd_id << 16) | 0x0140);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for i in 0..4u32 {
                    mem.write32(ipc + 8 + i * 4, 0);
                }
            }
            0x000F => {
                // GetMyComment (36 bytes = 9 words)
                mem.write32(ipc, 0x000F_0280);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                for i in 0..9u32 {
                    mem.write32(ipc + 8 + i * 4, 0);
                }
            }
            0x0011 => {
                // GetFriendKeyList(unknown, max_count) -> (Result, count=0, static_buf)
                let dst = mem.read32(ipc + 0x104);
                mem.write32(ipc, 0x0011_0082);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0); // 0 friends!
                mem.write32(ipc + 12, 2);
                mem.write32(ipc + 16, dst);
            }
            0x0012..=0x001A | 0x001C => {
                // Friend queries -> empty static buf
                let dst = mem.read32(ipc + 0x104);
                mem.write32(ipc, (cmd_id << 16) | 0x0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 2);
                mem.write32(ipc + 12, dst);
            }
            0x001B => {
                // IsIncludedInFriendList -> false
                mem.write32(ipc, 0x001B_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
            }
            0x0032 => {
                // SetClientSdkVersion
                mem.write32(ipc, 0x0032_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} frd:u cmd {cmd_id:#06x} OK"));
            }
        }
    }

    fn handle_ir_ipc(&mut self, tid: u32, cmd_id: u32, ipc: u32, mem: &mut Memory3ds) {
        match cmd_id {
            0x0018 => {
                // InitializeIrNopShared(shared_sz, recv_sz, recv_cnt, send_sz, send_cnt, baud, copy_desc, shmem_h)
                let shmem_h = mem.read32(ipc + 32);
                if let Some(HandleKind::MemoryBlock { addr, .. }) = self.handles.get(&shmem_h).cloned() {
                    self.ir_shmem_vaddr = addr;
                    if addr != 0 {
                        // Zero SharedMemoryHeader (16 bytes) and set initialized = 1 (offset 14)
                        mem.write_bytes(addr, &[0u8; 32]);
                        mem.write8(addr.wrapping_add(14), 1);
                    }
                }
                mem.write32(ipc, 0x0018_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} ir:USER InitializeIrNopShared(shmem={:#x})", self.ir_shmem_vaddr));
            }
            0x0006 => {
                // RequireConnection(device_id) — report no Circle Pad Pro / IR peripheral attached.
                // Signal conn_status_event at most once so games (DQ VIII) exit IR init without
                // triggering an infinite retry loop (One Piece T7 411K IPC spin).
                let device_id = mem.read32(ipc + 4) & 0xFF;
                let base = self.ir_shmem_vaddr;
                if base != 0 {
                    mem.write8(base.wrapping_add(8), 0);  // connection_status = 0 (disconnected)
                    mem.write8(base.wrapping_add(9), 0);  // trying_to_connect_status = 0
                    mem.write8(base.wrapping_add(12), 0); // connected = 0
                }
                self.ir_connected = false;
                self.ir_req_count = self.ir_req_count.saturating_add(1);
                if self.ir_req_count == 1 {
                    if let Some(ev) = self.ir_conn_event {
                        self.signal_event(ev);
                    }
                    self.push_trace(format!("T{tid} ir:USER RequireConnection(dev={device_id}) -> no-dev"));
                }
                mem.write32(ipc, 0x0006_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0009 => {
                // Disconnect
                let base = self.ir_shmem_vaddr;
                if base != 0 {
                    mem.write8(base.wrapping_add(8), 0);
                    mem.write8(base.wrapping_add(12), 0);
                }
                if self.ir_connected {
                    self.ir_connected = false;
                    if let Some(ev) = self.ir_conn_event {
                        self.signal_event(ev);
                    }
                }
                mem.write32(ipc, 0x0009_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x0002 => {
                // FinalizeIrNop
                self.ir_connected = false;
                self.ir_shmem_vaddr = 0;
                mem.write32(ipc, 0x0002_0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
            }
            0x000A => {
                // GetReceiveEvent
                let ev = if let Some(ev) = self.ir_recv_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    self.ir_recv_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x000A_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, ev);
            }
            0x000B => {
                // GetSendEvent
                let ev = if let Some(ev) = self.ir_send_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    self.ir_send_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x000B_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, ev);
            }
            0x000C => {
                // GetConnectionStatusEvent
                let ev = if let Some(ev) = self.ir_conn_event {
                    ev
                } else {
                    let ev = self.alloc_handle(HandleKind::Event {
                        signaled: false,
                        sticky: false,
                    });
                    self.ir_conn_event = Some(ev);
                    ev
                };
                mem.write32(ipc, 0x000C_0042);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, 0);
                mem.write32(ipc + 12, ev);
            }
            0x0013 => {
                // GetConnectionStatus
                mem.write32(ipc, 0x0013_0080);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                mem.write32(ipc + 8, if self.ir_connected { 2 } else { 0 });
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                self.push_trace(format!("T{tid} ir:USER cmd {cmd_id:#06x} OK"));
            }
        }
    }
}

/// Load real 3DS System Shared Font (`cbf_std.bcfnt`) into `dst[0x80..]`, write the exact 0x80-byte
/// APT shared font header (`status=2`, `region=1`, `size`), patch `CFNT->CFNU`, and rebase all
/// internal BCFNT pointers to `target_vaddr`.
fn load_and_relocate_shared_font(user_dir: &Path, dst: &mut [u8], target_vaddr: u32) {
    dst.fill(0);
    let candidates = [
        user_dir.join("sysdata").join("cbf_std.bcfnt"),
        std::path::PathBuf::from("/sdcard/calamansi-native/sysdata/cbf_std.bcfnt"),
        std::path::PathBuf::from("/sdcard/calamansi/sysdata/cbf_std.bcfnt"),
        std::path::PathBuf::from("/sdcard/citra-emu/sysdata/cbf_std.bcfnt"),
        std::path::PathBuf::from("/storage/emulated/0/citra-emu/sysdata/cbf_std.bcfnt"),
        std::path::PathBuf::from("/sdcard/azahar/sysdata/cbf_std.bcfnt"),
        std::path::PathBuf::from("/sdcard/lime3ds/sysdata/cbf_std.bcfnt"),
        user_dir.join("sysdata").join("shared_font.bin"),
        std::path::PathBuf::from("/sdcard/calamansi-native/sysdata/shared_font.bin"),
        std::path::PathBuf::from("/sdcard/calamansi/sysdata/shared_font.bin"),
        std::path::PathBuf::from("/sdcard/citra-emu/sysdata/shared_font.bin"),
        std::path::PathBuf::from("/storage/emulated/0/citra-emu/sysdata/shared_font.bin"),
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if bytes.len() >= 0x100 && &bytes[0..4] == b"CFNT" || bytes.get(0..4) == Some(b"CFNU") {
                let copy_len = bytes.len().min(dst.len().saturating_sub(0x80));
                dst[0x80..0x80 + copy_len].copy_from_slice(&bytes[..copy_len]);
                dst[0..4].copy_from_slice(&2u32.to_le_bytes()); // status = 2 (loaded)
                dst[4..8].copy_from_slice(&1u32.to_le_bytes()); // region = 1 (USA/EUR/JPN)
                dst[8..12].copy_from_slice(&(copy_len as u32).to_le_bytes());
                if dst.len() > 0x83 {
                    dst[0x83] = b'U'; // CFNT -> CFNU
                }
                relocate_shared_font(dst, target_vaddr);
                return;
            } else if bytes.len() >= 0x180
                && (bytes.get(0x80..0x84) == Some(b"CFNT") || bytes.get(0x80..0x84) == Some(b"CFNU"))
            {
                let copy_len = bytes.len().min(dst.len());
                dst[..copy_len].copy_from_slice(&bytes[..copy_len]);
                dst[0..4].copy_from_slice(&2u32.to_le_bytes());
                dst[0x83] = b'U';
                relocate_shared_font(dst, target_vaddr);
                return;
            }
        }
    }
    // Minimal synthetic BCFNT fallback when sysdata/cbf_std.bcfnt is not on disk
    dst[0..4].copy_from_slice(&2u32.to_le_bytes());
    dst[4..8].copy_from_slice(&1u32.to_le_bytes());
    dst[8..12].copy_from_slice(&0x1000u32.to_le_bytes());
    dst[0x80..0x84].copy_from_slice(b"CFNU");
    dst[0x84..0x86].copy_from_slice(&0xFEFFu16.to_le_bytes());
    dst[0x86..0x88].copy_from_slice(&0x14u16.to_le_bytes());
    dst[0x88..0x8C].copy_from_slice(&0x0300_0000u32.to_le_bytes());
    dst[0x8C..0x90].copy_from_slice(&0x1000u32.to_le_bytes());
    dst[0x90..0x94].copy_from_slice(&0u32.to_le_bytes());
}

/// Relocate internal BCFNT shared font pointers to `new_address`.
fn relocate_shared_font(buf: &mut [u8], new_address: u32) {
    const START: usize = 0x80;
    if buf.len() < START + 0x14 {
        return;
    }
    let header_size = u16::from_le_bytes([buf[START + 6], buf[START + 7]]) as usize;
    let num_blocks = u32::from_le_bytes(buf[START + 16..START + 20].try_into().unwrap_or([0; 4]));
    if header_size == 0 || num_blocks == 0 || num_blocks > 64 {
        return;
    }
    let read_u32 = |b: &[u8], off: usize| -> u32 {
        if off + 4 <= b.len() {
            u32::from_le_bytes(b[off..off + 4].try_into().unwrap_or([0; 4]))
        } else {
            0
        }
    };
    let mut assumed_cmap = 0u32;
    let mut first_cmap = 0u32;
    let mut cur = START + header_size;
    for _ in 0..num_blocks {
        if cur + 8 > buf.len() {
            break;
        }
        let magic = &buf[cur..cur + 4];
        let sec_size = read_u32(buf, cur + 4) as usize;
        if sec_size < 8 || cur + sec_size > buf.len() {
            break;
        }
        if first_cmap == 0 && magic == b"CMAP" {
            first_cmap = cur as u32;
        } else if magic == b"FINF" && cur + 28 <= buf.len() {
            assumed_cmap = read_u32(buf, cur + 24).wrapping_sub(8);
        }
        cur += sec_size;
    }
    if first_cmap == 0 || assumed_cmap == 0 {
        return;
    }
    let prev_base = assumed_cmap.wrapping_sub(first_cmap);
    let delta = new_address.wrapping_sub(prev_base);
    if delta == 0 {
        return;
    }

    let mut cur = START + header_size;
    for _ in 0..num_blocks {
        if cur + 8 > buf.len() {
            break;
        }
        let magic: [u8; 4] = buf[cur..cur + 4].try_into().unwrap_or([0; 4]);
        let sec_size = read_u32(buf, cur + 4) as usize;
        if sec_size < 8 || cur + sec_size > buf.len() {
            break;
        }
        match &magic {
            b"FINF" if cur + 28 <= buf.len() => {
                for field_off in [16usize, 20, 24] {
                    let v = read_u32(buf, cur + field_off).wrapping_add(delta);
                    buf[cur + field_off..cur + field_off + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            b"CMAP" if cur + 20 <= buf.len() => {
                let next = read_u32(buf, cur + 16);
                if next != 0 {
                    let v = next.wrapping_add(delta);
                    buf[cur + 16..cur + 20].copy_from_slice(&v.to_le_bytes());
                }
            }
            b"CWDH" if cur + 16 <= buf.len() => {
                let next = read_u32(buf, cur + 12);
                if next != 0 {
                    let v = next.wrapping_add(delta);
                    buf[cur + 12..cur + 16].copy_from_slice(&v.to_le_bytes());
                }
            }
            b"TGLP" if cur + 28 <= buf.len() => {
                let v = read_u32(buf, cur + 24).wrapping_add(delta);
                buf[cur + 24..cur + 28].copy_from_slice(&v.to_le_bytes());
            }
            _ => {}
        }
        cur += sec_size;
    }
}

impl Default for HorizonKernel {
    fn default() -> Self {
        Self::new()
    }
}

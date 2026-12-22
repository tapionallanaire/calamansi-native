// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-gsp`: gsp::Gpu and gsp::Lcd services (GX queue, interrupts, GPU rights, VRAM save area).
//!
//! `gsp::Gpu` and `gsp::Lcd`: the command queue to the GPU, its interrupts and the framebuffers.
//! `Gsp::create` sets `Hooks::gpu_interrupt`.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::gpu::RaisedInterrupt;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;

/// One buffer of a screen, as the guest writes it to shared memory.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct FrameBufferInfo {
    pub active: u32,
    pub left: u32,
    pub right: u32,
    pub stride: u32,
    pub format: u32,
    pub shown: u32,
    pub unknown: u32,
}
const _: () = assert!(size_of::<FrameBufferInfo>() == 0x1C);

pub struct Gsp {
    _private: (),
}
impl Module for Gsp {
    const NAME: &'static str = "GSP";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "gsp::Gpu", kind: PortKind::Service, max_sessions: 4, commands: GSP_GPU },
        Port { name: "gsp::Lcd", kind: PortKind::Service, max_sessions: 10, commands: GSP_LCD },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-gsp")
    }
}
impl State for Gsp {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-gsp")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-gsp")
    }
}
impl Gsp {
    /// Thread index of the client that holds the GPU right; `apt` captures its framebuffers.
    pub fn active_client(&self) -> Option<u32> {
        todo!("svc-b-gsp")
    }
    pub fn signal_interrupt(&mut self, m: &mut Machine, interrupt: RaisedInterrupt) {
        todo!("svc-b-gsp")
    }
    pub fn framebuffer(&mut self, m: &mut Machine, client: u32, screen: usize, force: bool) -> Option<FrameBufferInfo> {
        todo!("svc-b-gsp")
    }
}

static GSP_GPU: &[Command<Gsp>] = &[
    Command { id: 0x0001, name: "WriteHWRegs", run: Some(Gsp::write_hw_regs) },
    Command { id: 0x0002, name: "WriteHWRegsWithMask", run: Some(Gsp::write_hw_regs_with_mask) },
    Command { id: 0x0003, name: "WriteHWRegRepeat", run: Some(Gsp::write_hw_reg_repeat) },
    Command { id: 0x0004, name: "ReadHWRegs", run: Some(Gsp::read_hw_regs) },
    Command { id: 0x0005, name: "SetBufferSwap", run: Some(Gsp::set_buffer_swap) },
    Command { id: 0x0006, name: "SetCommandList", run: Some(Gsp::set_command_list) },
    Command { id: 0x0007, name: "RequestDma", run: Some(Gsp::request_dma) },
    Command { id: 0x0008, name: "FlushDataCache", run: Some(Gsp::flush_data_cache) },
    Command { id: 0x0009, name: "InvalidateDataCache", run: Some(Gsp::invalidate_data_cache) },
    Command { id: 0x000A, name: "RegisterInterruptEvents", run: Some(Gsp::register_interrupt_events) },
    Command { id: 0x000B, name: "SetLcdForceBlack", run: Some(Gsp::set_lcd_force_black) },
    Command { id: 0x000C, name: "TriggerCmdReqQueue", run: Some(Gsp::trigger_cmd_req_queue) },
    Command { id: 0x000D, name: "SetDisplayTransfer", run: Some(Gsp::set_display_transfer) },
    Command { id: 0x000E, name: "SetTextureCopy", run: Some(Gsp::set_texture_copy) },
    Command { id: 0x000F, name: "SetMemoryFill", run: Some(Gsp::set_memory_fill) },
    Command { id: 0x0010, name: "SetAxiConfigQoSMode", run: Some(Gsp::set_axi_config_qo_s_mode) },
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
    Command { id: 0x001D, name: "SetTestCommand", run: Some(Gsp::set_test_command) },
    Command { id: 0x001E, name: "SetInternalPriorities", run: Some(Gsp::set_internal_priorities) },
    Command { id: 0x001F, name: "StoreDataCache", run: Some(Gsp::store_data_cache) },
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

// Handlers of the tables above.
impl Gsp {
    fn write_hw_regs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn write_hw_regs_with_mask(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn write_hw_reg_repeat(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn read_hw_regs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_buffer_swap(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_command_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn request_dma(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn flush_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn invalidate_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn register_interrupt_events(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_lcd_force_black(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn trigger_cmd_req_queue(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_display_transfer(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_texture_copy(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_memory_fill(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_axi_config_qo_s_mode(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_perf_log_mode(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn get_perf_log(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn register_interrupt_relay_queue(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn unregister_interrupt_relay_queue(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn try_acquire_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn acquire_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn release_right(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn import_display_capture_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn save_vram_sys_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn restore_vram_sys_area(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn reset_gpu_core(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_led_force_off(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_test_command(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn set_internal_priorities(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
    fn store_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-gsp")
    }
}

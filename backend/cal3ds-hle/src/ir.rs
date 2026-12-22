// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ir (ir, ir_u, ir_user, ir_rst, extra_hid).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-ir-mic`: ir:u, ir:USER (Circle Pad Pro), ir:rst (C-stick, ZL/ZR) and mic:u.
//!
//! `ir:u`, `ir:USER` (Circle Pad Pro, in `user.rs`) and `ir:rst` (C-stick, ZL and ZR of a New 3DS).
//!
//! The C++ makes its input devices anew when the settings change. Here input arrives mapped, so there is nothing to
//! reload.

mod extra_hid;
#[cfg(test)]
mod tests;
mod user;

use crate::hid::{ArticController, ControllerData, Hid, stick_directions};
use crate::movie::Movie;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::{InputState, button};
use cal3ds_api::{KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::{RegionId, perm};
use cal3ds_kernel::timing::{EventId, ms_to_cycles};
use std::sync::Arc;
use user::User;

/// The buttons that only `ir` reads.
const EXTRA_BUTTONS: u32 = button::ZL | button::ZR;
const ZL: u32 = 1 << 14;
const ZR: u32 = 1 << 15;
const C_STICK_RIGHT: u32 = 1 << 24;
const C_STICK_LEFT: u32 = 1 << 25;
const C_STICK_UP: u32 = 1 << 26;
const C_STICK_DOWN: u32 = 1 << 27;
/// All of the above, in what an Artic console sends.
const VALID_KEYS: u32 = 0xF00_C000;
/// How far the C-stick goes, in the units of `ir:rst`.
const C_STICK_MAX: f32 = 156.0;

/// Cycles until the next update of a device that is to be read every `ms`. With 0 the C++ never gets past the event.
fn period(ms: u32) -> i64 {
    ms_to_cycles(ms.max(1).into())
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct PadEntry {
    state: u32,
    pressed: u32,
    released: u32,
    c_stick: [i16; 2],
}

/// Start of the shared memory of `ir:rst`.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct SharedMem {
    /// Time of the last update of entry 0, and of the one before.
    reset_ticks: i64,
    previous_reset_ticks: i64,
    /// Of the newest entry.
    index: u32,
    _unused: u32,
    entries: [PadEntry; 8],
}
const _: () = assert!(size_of::<SharedMem>() == 0x98);

pub struct Ir {
    user: User,

    // `ir:rst`
    memory: KRef,
    update_signal: KRef,
    update: EventId,
    next: u32,
    raw_c_stick: bool,
    /// Milliseconds.
    update_period: u32,

    // Not part of a state from here on.
    frozen: Option<InputState>,
    controller: Option<Arc<ArticController>>,
}
impl Module for Ir {
    const NAME: &'static str = "IR";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ir:u", kind: PortKind::Service, max_sessions: 1, commands: IR_U },
        Port { name: "ir:USER", kind: PortKind::Service, max_sessions: 1, commands: IR_USER },
        Port { name: "ir:rst", kind: PortKind::Service, max_sessions: 2, commands: IR_RST },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let rw = perm::READ | perm::WRITE;
        // Both can be asked for before `Initialize`.
        let memory = m
            .kernel
            .create_shared_memory(None, 0x1000, rw, perm::READ, VAddr(0), RegionId::Base, "IRRST:SharedMemory")
            .expect("no memory for the shared memory of ir:rst");
        let update_signal = m.kernel.create_event(Reset::OneShot, "IRRST:UpdateEvent");
        let update = m.register_event("IRRST:UpdateCallBack", |m, _, late| {
            m.with::<Self, _>(|ir, m| ir.update(m, late));
        });
        Self {
            user: User::create(m),
            memory,
            update_signal,
            update,
            next: 0,
            raw_c_stick: false,
            update_period: 0,
            frozen: None,
            controller: None,
        }
    }
}
impl State for Ir {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"IR  ", 1, |w| {
            self.user.save(w);
            w.object(Some(&self.memory));
            w.object(Some(&self.update_signal));
            w.pod(&[self.next, self.update_period]);
            w.flag(self.raw_c_stick);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"IR  ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.user.load(r)?;
            for object in [&mut self.memory, &mut self.update_signal] {
                *object = r.object()?.ok_or(StateError::Invalid("ir:rst without one of its objects"))?;
            }
            [self.next, self.update_period] = r.pod()?;
            if self.next >= 8 {
                return Err(StateError::Invalid("ir:rst with an index past the end of its ring"));
            }
            self.raw_c_stick = r.flag()?;
            Ok(())
        })
    }
}
impl Ir {
    /// As `Hid::sample`: the ZL, ZR and C-stick part of the input. `Hid::sample` has these too and takes a short press with
    /// it, so do not ask both.
    pub fn sample(&mut self, m: &mut Machine) -> InputState {
        let input = self.controller.as_ref().and_then(|controller| controller.input());
        let input = input.unwrap_or_else(|| read_host(m));
        InputState { buttons: input.buttons & EXTRA_BUTTONS, c_stick: input.c_stick, ..InputState::default() }
    }
    /// From now on `ir:rst` and the Circle Pad Pro show this instead of the input of the moment, until `None`.
    ///
    /// In the C++ the Circle Pad Pro goes on with the input of the moment. Here it would take a short press away from the
    /// frame that counts, since all services read one host.
    pub fn freeze(&mut self, input: Option<InputState>) {
        self.frozen = input;
    }
    pub fn use_artic_controller(&mut self, controller: Arc<ArticController>) {
        self.controller = Some(controller);
    }

    /// Of an Artic console, unless the input is frozen.
    fn artic_data(&self) -> Option<ControllerData> {
        if self.frozen.is_some() {
            return None;
        }
        self.controller.as_ref()?.data()
    }
    /// Reads ZL, ZR and the C-stick and shows them to the game.
    fn update(&mut self, m: &mut Machine, late: i64) {
        let artic = self.artic_data();
        let (mut state, mut c_stick);
        if let Some(data) = artic {
            state = data.pad & VALID_KEYS;
            c_stick = data.c_stick.into();
        } else {
            let input = self.frozen.unwrap_or_else(|| read_host(m));
            state = [(button::ZL, ZL), (button::ZR, ZR)]
                .iter()
                .filter(|(host, _)| input.buttons & host != 0)
                .fold(0, |state, (_, bit)| state | bit);
            c_stick = input.c_stick.map(|axis| (axis * C_STICK_MAX) as i16).into();
        }
        if let Some(movie) = m.ext.get_mut::<Movie>() {
            movie.handle_ir_rst(&mut state, &mut c_stick);
        }
        // TODO of the C++: what the C-stick gives with `raw_c_stick` is not known.
        if artic.is_none() && !self.raw_c_stick {
            let bits = [C_STICK_UP, C_STICK_DOWN, C_STICK_LEFT, C_STICK_RIGHT];
            for (bit, on) in bits.into_iter().zip(stick_directions(c_stick.0, c_stick.1)) {
                state = if on { state | bit } else { state & !bit };
            }
        }

        let mut memory = SharedMem::zeroed();
        m.kernel.read_shared(self.memory.id(), 0, bytemuck::bytes_of_mut(&mut memory));
        // The newest entry, which is not the one before `next` after a second `Initialize`.
        let old = memory.entries[memory.index as usize % memory.entries.len()].state;
        let changed = state ^ old;
        memory.index = self.next;
        memory.entries[self.next as usize] =
            PadEntry { state, pressed: changed & state, released: changed & old, c_stick: c_stick.into() };
        if self.next == 0 {
            memory.previous_reset_ticks = memory.reset_ticks;
            memory.reset_ticks = m.timing.ticks();
        }
        self.next = (self.next + 1) % memory.entries.len() as u32;
        m.kernel.write_shared(self.memory.id(), 0, bytemuck::bytes_of(&memory));

        m.signal(self.update_signal.id());
        m.timing.schedule(period(self.update_period) - late, self.update, 0, None);
    }
}

/// The host's input through `hid`, which keeps short presses. That is not there if the console's own module runs.
fn read_host(m: &mut Machine) -> InputState {
    m.with::<Hid, _>(|hid, m| hid.read_host(m, EXTRA_BUTTONS)).unwrap_or_else(|| m.host.input())
}

static IR_U: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Shutdown", run: None },
    Command { id: 0x0003, name: "StartSendTransfer", run: None },
    Command { id: 0x0004, name: "WaitSendTransfer", run: None },
    Command { id: 0x0005, name: "StartRecvTransfer", run: None },
    Command { id: 0x0006, name: "WaitRecvTransfer", run: None },
    Command { id: 0x0007, name: "GetRecvTransferCount", run: None },
    Command { id: 0x0008, name: "GetSendState", run: None },
    Command { id: 0x0009, name: "SetBitRate", run: None },
    Command { id: 0x000A, name: "GetBitRate", run: None },
    Command { id: 0x000B, name: "SetIRLEDState", run: None },
    Command { id: 0x000C, name: "GetIRLEDRecvState", run: None },
    Command { id: 0x000D, name: "GetSendFinishedEvent", run: None },
    Command { id: 0x000E, name: "GetRecvFinishedEvent", run: None },
    Command { id: 0x000F, name: "GetTransferState", run: None },
    Command { id: 0x0010, name: "GetErrorStatus", run: None },
    Command { id: 0x0011, name: "SetSleepModeActive", run: None },
    Command { id: 0x0012, name: "SetSleepModeState", run: None },
];

static IR_USER: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "InitializeIrNop", run: None },
    Command { id: 0x0002, name: "FinalizeIrNop", run: Some(Ir::finalize_ir_nop) },
    Command { id: 0x0003, name: "ClearReceiveBuffer", run: None },
    Command { id: 0x0004, name: "ClearSendBuffer", run: None },
    Command { id: 0x0005, name: "WaitConnection", run: None },
    Command { id: 0x0006, name: "RequireConnection", run: Some(Ir::require_connection) },
    Command { id: 0x0007, name: "AutoConnection", run: None },
    Command { id: 0x0008, name: "AnyConnection", run: None },
    Command { id: 0x0009, name: "Disconnect", run: Some(Ir::disconnect) },
    Command { id: 0x000A, name: "GetReceiveEvent", run: Some(Ir::get_receive_event) },
    Command { id: 0x000B, name: "GetSendEvent", run: Some(Ir::get_send_event) },
    Command { id: 0x000C, name: "GetConnectionStatusEvent", run: Some(Ir::get_connection_status_event) },
    Command { id: 0x000D, name: "SendIrNop", run: Some(Ir::send_ir_nop) },
    Command { id: 0x000E, name: "SendIrNopLarge", run: None },
    Command { id: 0x000F, name: "ReceiveIrnop", run: None },
    Command { id: 0x0010, name: "ReceiveIrnopLarge", run: None },
    Command { id: 0x0011, name: "GetLatestReceiveErrorResult", run: None },
    Command { id: 0x0012, name: "GetLatestSendErrorResult", run: None },
    Command { id: 0x0013, name: "GetConnectionStatus", run: None },
    Command { id: 0x0014, name: "GetTryingToConnectStatus", run: None },
    Command { id: 0x0015, name: "GetReceiveSizeFreeAndUsed", run: None },
    Command { id: 0x0016, name: "GetSendSizeFreeAndUsed", run: None },
    Command { id: 0x0017, name: "GetConnectionRole", run: None },
    Command { id: 0x0018, name: "InitializeIrNopShared", run: Some(Ir::initialize_ir_nop_shared) },
    Command { id: 0x0019, name: "ReleaseReceivedData", run: Some(Ir::release_received_data) },
    Command { id: 0x001A, name: "SetOwnMachineId", run: None },
];

static IR_RST: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "GetHandles", run: Some(Ir::get_handles) },
    Command { id: 0x0002, name: "Initialize", run: Some(Ir::initialize) },
    Command { id: 0x0003, name: "Shutdown", run: Some(Ir::shutdown) },
    Command { id: 0x0009, name: "WriteToTwoFields", run: None },
];

// Handlers of `ir:rst`. Those of `ir:USER` are in `user.rs`.
impl Ir {
    fn get_handles(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let objects = [&self.memory, &self.update_signal].map(|object| Some(object.clone()));
        r.reply(ResultCode::SUCCESS, 1, 3).move_objects(objects.into());
        Ok(())
    }
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        self.update_period = args.raw()?;
        self.raw_c_stick = args.flag()?;
        if self.raw_c_stick {
            log::error!(target: "Service.IR", "raw C-stick data is not implemented!");
        }
        self.next = 0;
        // What was pressed before the game asked does not count.
        read_host(m);
        m.timing.schedule(period(self.update_period), self.update, 0, None);
        r.reply_ok();
        Ok(())
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        m.timing.unschedule(self.update, 0);
        r.reply_ok();
        Ok(())
    }
}

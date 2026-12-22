// SPDX-License-Identifier: GPL-3.0-or-later
//! Kernel, services and processor together: a program that finds a service through `srv:` and asks it something.

use super::testing::Rig;
use crate::{ac::Ac, sm::Sm};
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_cpu::fast_exec_arm::FastInterpreter;
use cal3ds_cpu::ref_exec::RefInterpreter;
use cal3ds_cpu::{CpuCore, CpuEnv, ExclusiveMonitor, RunContext};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::header;
use cal3ds_kernel::objects::{Thread, ThreadStatus};
use cal3ds_kernel::timing::MAX_SLICE;

/// From clang:
///
/// ```text
/// start: adr r1, srv;  svc 0x2D;  mov r4, r1               @ svcConnectToPort
///        mrc p15, 0, r5, c13, c0, 3;  add r5, r5, #0x80    @ the command buffer
///        adr r0, command;  ldmia r0, {r0-r3, r6};  stmia r5, {r0-r3, r6}
///        mov r0, r4;  blx call;  ldr r7, [r5, #12]         @ srv: GetServiceHandle("ac:u", 4, 0)
///        mov r0, #0xD0000;  str r0, [r5]
///        mov r0, r7;  blx call                             @ ac:u GetWifiStatus
///        ldmia r5, {r0-r2};  mov r3, #0x08000000;  stmia r3, {r0-r2};  svc 0x09
/// srv:   .asciz "srv:"
/// command: .word 0x00050100;  .ascii "ac:u\0\0\0\0";  .word 4, 0
///        .thumb
/// call:  push {lr};  svc 0x32;  cmp r0, #0;  bne fail;  pop {pc}
/// fail:  udf #0
/// ```
#[rustfmt::skip]
const PROGRAM: [u32; 29] = [
    0xE28F_1044, 0xEF00_002D, 0xE1A0_4001, 0xEE1D_5F70, 0xE285_5080, 0xE28F_0038, 0xE890_004F, 0xE885_004F, 0xE1A0_0004,
    0xFA00_000F, 0xE595_700C, 0xE3A0_080D, 0xE585_0000, 0xE1A0_0007, 0xFA00_000A, 0xE895_0007, 0xE3A0_3302, 0xE883_0007,
    0xEF00_0009, 0x3A76_7273, 0x0000_0000, 0x0005_0100, 0x753A_6361, 0x0000_0000, 0x0000_0004, 0x0000_0000, 0xDF32_B500,
    0xD100_2800, 0xDE00_BD00,
];

struct Env<'a>(&'a mut Machine);
impl CpuEnv for Env<'_> {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.0.svc(0, state, number & 0xFF)
    }
    fn ticks_left(&self) -> u64 {
        self.0.timing.instructions_left()
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.0.timing.add_instructions(ticks);
    }
}

fn run_with(cpu: &mut dyn CpuCore) {
    let mut rig = Rig::new();
    install::<Sm>(&mut rig.m);
    install::<Ac>(&mut rig.m);
    let space = rig.space();
    space.write_block(VAddr(0x10_0000), bytemuck::cast_slice(&PROGRAM));
    let monitor = ExclusiveMonitor::new(1);
    let mut state = CpuState::default();
    // The order that DESIGN.md gives for a core's turn.
    for _ in 0..100 {
        rig.m.kernel.set_running_core(&mut rig.m.timing, 0);
        rig.m.run_events(0);
        rig.m.deliver_wakes();
        let runs = rig.m.kernel.reschedule(&mut rig.m.timing, 0, &mut state).is_some();
        monitor.clear(0);
        if !runs {
            // A reply takes its time.
            rig.m.timing.idle_slice(0, MAX_SLICE);
            continue;
        }
        rig.m.timing.begin_slice(0, MAX_SLICE);
        let mut env = Env(&mut rig.m);
        let halt = cpu.run(&mut state, &mut RunContext { core: 0, space: &space, monitor: &monitor, env: &mut env });
        rig.m.kernel.reschedule(&mut rig.m.timing, 0, &mut state);
        assert!(matches!(halt, Halt::SliceEnd | Halt::Reschedule), "{halt:?} at {:X}", state.ctx.r[15]);
    }
    assert!(rig.m.kernel.get::<Thread>(rig.thread).is_none_or(|thread| thread.status == ThreadStatus::Dead));
    // Header, success, and connected with the first access point.
    assert_eq!(space.read::<[u32; 3]>(rig.memory()), [header(0xD, 2, 0), 0, 1]);
}

#[test]
fn a_program_gets_a_service_through_srv() {
    run_with(&mut RefInterpreter::new());
    run_with(&mut FastInterpreter::new());
}

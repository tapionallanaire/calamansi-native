// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: the IR of whole programs as machine code, through `jit_ops` and `jit_runtime`.

use super::*;
use crate::jit_ir::Place;
use crate::jit_ops::emit_placed;
use crate::jit_runtime::{JitRuntime, Translated};

/// Stops at call 0.
struct Time(u64);
impl CpuEnv for Time {
    fn svc(&mut self, _: &mut CpuState, number: u32) -> SvcExit {
        if number == 0 { SvcExit::Stop } else { SvcExit::Continue }
    }
    fn ticks_left(&self) -> u64 {
        self.0
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.0 = self.0.saturating_sub(ticks);
    }
}

/// Any free place for each value, up to where it is used last. The most simple there is, until `jit_ir::allocate`.
fn places(block: &IrBlock, random: &mut Random) -> Vec<Place> {
    let mut last: Vec<usize> = (0..block.insts.len()).collect();
    for (at, inst) in block.insts.iter().enumerate() {
        for arg in inst.args {
            if let Some(Operand::Value(value)) = arg {
                last[value.0 as usize] = at;
            }
        }
    }
    let mut free: Vec<Place> =
        (0..6).map(Place::X).chain((3..8).map(Place::V)).chain((0..64).map(Place::Spill)).collect();
    let mut places: Vec<Place> = Vec::new();
    for at in 0..block.insts.len() {
        places.push(free.swap_remove(random.next() as usize % free.len().min(12)));
        // Behind the instruction only: a result may not take the place of an argument before that was read.
        free.extend((0..=at).filter(|value| last[*value] == at).map(|value| places[value]));
        last[..=at].iter_mut().filter(|last| **last == at).for_each(|last| *last = usize::MAX);
    }
    places
}

pub struct Jit {
    machine: Machine,
    runtime: JitRuntime,
    random: Random,
}

impl Jit {
    pub fn new() -> Self {
        let machine = Machine::new();
        assert!(machine.space.host_view().is_some());
        Self { machine, runtime: JitRuntime::new(16 << 20).expect("this host runs it"), random: Random(4) }
    }

    /// Runs the program in `data` up to behind `svc 0`.
    pub fn run(&mut self, from: &CpuState, data: &[u8], most_instructions: usize) -> (CpuState, Vec<u8>) {
        let Machine { space, monitor, state, .. } = &mut self.machine;
        space.write_block(VAddr(CODE), data);
        self.runtime.clear();
        monitor.clear(0);
        *state = *from;
        let random = &mut self.random;
        // Alone, or with the direct translator's blocks in between as in a game; and with accesses by the runtime only.
        let (alone, slow) = (random.next() % 2 == 0, random.next() % 4 == 0);
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            let config = Config { most_instructions, ..cx.config.clone() };
            if !alone && let Some(code) = jit_direct::translate(cx.config, cx.guest, location) {
                return Translated::Direct(code);
            }
            let block =
                super::translate(&TranslateContext { config: &config, fastmem: cx.fastmem && !alone, ..*cx }, location);
            let cx = TranslateContext { fastmem: cx.fastmem && !slow, ..*cx };
            Translated::Ir(emit_placed(&cx, &block, &places(&block, random)))
        };
        let mut time = Time(4000);
        let mut cx = RunContext { core: 0, space, monitor, env: &mut time };
        assert_eq!(self.runtime.run(state, &mut cx, &mut translate), Halt::Reschedule);
        (*state, self.machine.data())
    }
}

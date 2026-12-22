// SPDX-License-Identifier: GPL-3.0-or-later
//! Resource limits (`resource_limit.cpp`).

use super::threads::Core1Mode;
use crate::kernel::Kernel;
use crate::process::{CodeSet, Process};
use crate::timing::Timing;
use cal3ds_api::{KRef, ObjId, regions};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum LimitCategory {
    #[default]
    Application = 0,
    SysApplet = 1,
    LibApplet = 2,
    Other = 3,
}
impl LimitCategory {
    pub const ALL: [Self; 4] = [Self::Application, Self::SysApplet, Self::LibApplet, Self::Other];
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LimitType {
    Priority = 0,
    Commit = 1,
    Thread = 2,
    Event = 3,
    Mutex = 4,
    Semaphore = 5,
    Timer = 6,
    SharedMemory = 7,
    AddressArbiter = 8,
    CpuTime = 9,
}
impl LimitType {
    pub const ALL: [Self; 10] = [
        Self::Priority,
        Self::Commit,
        Self::Thread,
        Self::Event,
        Self::Mutex,
        Self::Semaphore,
        Self::Timer,
        Self::SharedMemory,
        Self::AddressArbiter,
        Self::CpuTime,
    ];
    /// `None` for a number the console does not know.
    pub fn from_raw(raw: u32) -> Option<Self> {
        Self::ALL.get(raw as usize).copied()
    }
}

/// Values of [`LimitType::CpuTime`] besides percentages of core 1.
pub mod cpu_time {
    pub const PREEMPTION_DISABLED: i32 = 0;
    pub const PREEMPTION_SYSMODULE: i32 = 1000;
    pub const PREEMPTION_EXEMPTED: i32 = 10000;
}
use cpu_time::*;

/// Index both with [`LimitType`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceLimit {
    pub category: LimitCategory,
    pub current: [i32; 10],
    pub max: [i32; 10],
}
/// The four limits of the system, by [`LimitCategory`].
#[derive(Clone, Default)]
pub struct ResourceLimits {
    pub categories: [Option<KRef>; 4],
}

/// By category, then type. The process manager makes the application's `Commit` the size of its memory region,
/// which stands as 0 here.
const OLD_3DS: [[i32; 10]; 4] = [
    [0x18, 0, 0x20, 0x20, 0x20, 0x8, 0x8, 0x10, 0x2, PREEMPTION_DISABLED],
    [0x4, 0x260_6000, 0xE, 0x8, 0x8, 0x4, 0x4, 0x8, 0x3, PREEMPTION_EXEMPTED],
    [0x4, 0x60_2000, 0xE, 0x8, 0x8, 0x4, 0x4, 0x8, 0x1, PREEMPTION_EXEMPTED],
    [0x4, 0x168_2000, 0xCA, 0xF8, 0x23, 0x40, 0x2B, 0x1E, 0x2B, PREEMPTION_SYSMODULE],
];
const NEW_3DS: [[i32; 10]; 4] = [
    OLD_3DS[0],
    [0x4, 0x5E0_6000, 0x1D, 0xB, 0x8, 0x4, 0x4, 0x8, 0x3, PREEMPTION_EXEMPTED],
    OLD_3DS[2],
    [0x4, 0x218_2000, 0xE1, 0x108, 0x25, 0x43, 0x2C, 0x1F, 0x2D, PREEMPTION_SYSMODULE],
];

/// Titles of firmware 1.0 with their own share of core 1, by unique id. Not a list of hacks: these values are in the
/// console's kernel.
const CPU_TIME_OVERRIDES: [(u32, i32); 16] = [
    // 3DS sound (JPN, USA, EUR)
    (0x205, PREEMPTION_EXEMPTED),
    (0x215, PREEMPTION_EXEMPTED),
    (0x225, PREEMPTION_EXEMPTED),
    // Star Fox 64 3D (JPN)
    (0x304, PREEMPTION_EXEMPTED),
    // Super Monkey Ball 3D (JPN)
    (0x32E, PREEMPTION_EXEMPTED),
    // The Legend of Zelda: Ocarina of Time 3D (JPN, USA, EUR)
    (0x334, 30),
    (0x335, 30),
    (0x336, 30),
    // Doctor Lautrec to Boukyaku no Kishidan (JPN, USA, EUR)
    (0x348, PREEMPTION_EXEMPTED),
    (0x368, PREEMPTION_EXEMPTED),
    (0x562, PREEMPTION_EXEMPTED),
    // Pro Yakyuu Spirits 2011 (JPN)
    (0x349, PREEMPTION_EXEMPTED),
    // Super Monkey Ball 3D (USA, EUR)
    (0x370, PREEMPTION_EXEMPTED),
    (0x389, PREEMPTION_EXEMPTED),
    // Star Fox 64 3D (USA, EUR)
    (0x490, PREEMPTION_EXEMPTED),
    (0x491, PREEMPTION_EXEMPTED),
];

/// Schedule mode of core 1, limit and current value of the application's CPU time, from the exheader.
pub(super) fn app_cpu_time(program_id: u64, mode: u8, limit: u8) -> (Core1Mode, i32, i32) {
    if mode == 0 && limit == 0 {
        // A title of firmware 1.0, which has no value set. (The console reads an override of 100 to 199 as `Multi`
        // with 100 less, but none is.)
        let unique_id = (program_id >> 8) as u32 & 0xF_FFFF;
        let time = CPU_TIME_OVERRIDES.iter().find(|(id, _)| *id == unique_id).map_or(25, |(_, time)| *time);
        return (Core1Mode::Single, 80, time);
    }
    let mode = if mode == 0 { Core1Mode::Single } else { Core1Mode::Multi };
    (mode, i32::from(limit), PREEMPTION_DISABLED)
}

impl Kernel {
    /// Creates the four categories for the memory layout. After `init_memory`, whose regions say how much memory an
    /// application has and which console this is.
    pub fn init_resource_limits(&mut self) {
        let regions = &self.memory.regions;
        let new_3ds = regions.iter().map(|region| region.size).sum::<u32>() > regions::FCRAM_SIZE;
        let app_memory = regions[0].size as i32;
        for category in LimitCategory::ALL {
            let mut max = if new_3ds { NEW_3DS } else { OLD_3DS }[category as usize];
            if category == LimitCategory::Application {
                max[LimitType::Commit as usize] = app_memory;
            }
            let limit = self.insert(ResourceLimit { category, current: [0; 10], max });
            self.limits.categories[category as usize] = Some(limit);
        }
    }
    pub fn limit(&self, category: LimitCategory) -> Option<ObjId> {
        self.limits.categories[category as usize].as_ref().map(KRef::id)
    }
    /// Always `true`: as in the C++, passing a limit is only logged, because the accounting is not exact enough to
    /// refuse a game something.
    pub fn reserve(&mut self, limit: ObjId, what: LimitType, amount: i32) -> bool {
        if let Some(limit) = self.get_mut::<ResourceLimit>(limit) {
            let (current, max) = (&mut limit.current[what as usize], limit.max[what as usize]);
            *current = current.wrapping_add(amount);
            if *current > max {
                log::error!("New value {current} exceeds limit {max} for resource type {what:?}");
            }
        }
        true
    }
    pub fn release(&mut self, limit: ObjId, what: LimitType, amount: i32) {
        if let Some(limit) = self.get_mut::<ResourceLimit>(limit) {
            let current = &mut limit.current[what as usize];
            if amount > *current {
                log::error!("Amount {amount} exceeds current value {current} for resource type {what:?}");
            }
            *current = current.wrapping_sub(amount);
        }
    }

    /// `ApplyAppMaxCPUSetting`: the share of core 1 that the program's header asks for. On the console the process
    /// manager does this. A loader calls it with the process it made.
    pub fn apply_app_max_cpu(&mut self, timing: &mut Timing, process: ObjId, mode: u8, cpu_limit: u8) {
        let Some(process) = self.get::<Process>(process) else { return };
        let program_id = self.get::<CodeSet>(process.code_set.id()).map_or(0, |code| code.program_id);
        let limit = process.resource_limit.as_ref().map(KRef::id);
        let (mode, max, current) = app_cpu_time(program_id, mode, cpu_limit);
        if let Some(limit) = limit.and_then(|limit| self.get_mut::<ResourceLimit>(limit)) {
            limit.max[LimitType::CpuTime as usize] = max;
            limit.current[LimitType::CpuTime as usize] = current;
        }
        self.set_core1_mode(timing, mode);
        self.update_core1_app_limit(timing);
    }
}

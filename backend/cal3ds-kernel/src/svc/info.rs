// SPDX-License-Identifier: GPL-3.0-or-later
//! What the kernel tells of itself, the system and its objects. Some of it only exists in Luma3DS or in this emulator.

use super::Call;
use crate::errors::*;
use crate::process::{CodeSet, Process};
use cal3ds_api::KResult;
use cal3ds_api::regions::{FCRAM_PADDR, PAGE_MASK};
use cal3ds_common::settings::build;
use std::sync::LazyLock;
use std::time::Instant;

/// Ticks since the console was switched on.
// TODO of the C++: maybe those of the core that is furthest ahead.
pub fn get_system_tick(c: &mut Call<'_>) {
    let ticks = c.m.timing.ticks_of(c.core);
    c.set(0, ticks as u32);
    c.set(1, (ticks >> 32) as u32);
}

pub fn get_handle_info(c: &mut Call<'_>) -> KResult {
    const PROCESS_CREATION_TICKS: u32 = 0;
    const REFERENCE_COUNT: u32 = 1;
    /// The kernel does nothing for these.
    const STUBBED: [u32; 2] = [2, 0x3_2107];
    let [handle, what] = c.args([1, 2]);
    let object = c.m.kernel.resolve(c.process, handle)?;
    let value = match what {
        PROCESS_CREATION_TICKS => c.m.kernel.get::<Process>(object.id()).map_or(0, |process| process.creation_ticks),
        // As close as it gets without real kernel objects. Neither the one here nor that of the object table counts.
        REFERENCE_COUNT => object.count() as i64 - 2,
        _ if STUBBED.contains(&what) => 0,
        _ => return Err(INVALID_ENUM_VALUE),
    };
    c.set_long(value);
    Ok(())
}

/// Part `index` of a text, 7 bytes and a zero.
fn text_part(text: &str, index: usize) -> i64 {
    let mut part = [0; 8];
    for (to, from) in part[..7].iter_mut().zip(text.bytes().skip(7 * index)) {
        *to = from;
    }
    i64::from_le_bytes(part)
}

/// Never an error on the console, whatever is asked for.
pub fn get_system_info(c: &mut Call<'_>) -> KResult {
    let [what, param] = c.args([1, 2]);
    log::trace!("GetSystemInfo type={what} param={param}");
    let regions = &c.m.kernel.memory.regions;
    let unknown = || {
        log::error!("unknown GetSystemInfo type={what:#X} param={param}");
        0
    };
    let value = match what {
        // Memory in use: all, or one of the regions.
        0 => match param {
            0 => regions.iter().map(|region| i64::from(region.used)).sum(),
            1..=3 => regions[param as usize - 1].used.into(),
            _ => unknown(),
        },
        // Memory that the kernel uses itself.
        2 => {
            log::error!("unimplemented GetSystemInfo type=2 param={param}");
            0
        }
        // Processes that the kernel started: sm, fs, pm, loader and pxi.
        26 => 5,
        // Luma3DS.
        0x1_0000 => match param {
            // The real size of the application's region. The configuration page may say another.
            0x80 => regions[0].size.into(),
            0x201 => c.m.settings.is_new_3ds.into(),
            _ => unknown(),
        },
        // Programs only look whether this is an error, which says that it is an Old 3DS.
        0x1_0001 => {
            log::error!("unimplemented GetSystemInfo type={what:#X} param={param}");
            let is_new_3ds = c.m.kernel.memory.mode.is_new_3ds();
            c.set_long(0);
            return if is_new_3ds { Ok(()) } else { Err(INVALID_ENUM_VALUE) };
        }
        0x2_0000 => emulator_info(c, param).unwrap_or_else(unknown),
        _ => unknown(),
    };
    c.set_long(value);
    Ok(())
}

/// For programs that want to know which emulator they run in. Longer texts come in parts.
fn emulator_info(c: &Call<'_>, param: u32) -> Option<i64> {
    /// Azahar, whose behaviour this is. Citra was 1.
    const EMULATOR: i64 = 2;
    const PLATFORM: i64 = if cfg!(windows) {
        1
    } else if cfg!(target_os = "android") {
        4
    } else if cfg!(target_os = "linux") {
        2
    } else if cfg!(target_vendor = "apple") {
        3
    } else {
        0
    };
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    Some(match param {
        0 => EMULATOR,
        // Nanoseconds of the host, which know nothing of lag or of the speed of the emulation.
        1 => START.elapsed().as_nanos() as i64,
        // In percent, set by the user or by svcKernelSetState.
        2 => c.m.frame_limit_override.unwrap_or(c.m.settings.frame_limit) as i64,
        10 => text_part(build::NAME, 0),
        11 => text_part(build::VERSION, 0),
        12 => PLATFORM,
        20..=23 => text_part(build::DATE, param as usize - 20),
        30..=31 => text_part(build::BRANCH, param as usize - 30),
        40..=41 => text_part(build::DESCRIPTION, param as usize - 40),
        _ => return None,
    })
}

pub fn get_process_info(c: &mut Call<'_>) -> KResult {
    let [handle, what] = c.args([1, 2]);
    log::trace!("GetProcessInfo process={handle:#010X} type={what}");
    let process = c.find_process(handle)?;
    let process = c.m.kernel.get::<Process>(process).ok_or(INVALID_HANDLE)?;
    let code = c.m.kernel.get::<CodeSet>(process.code_set.id()).ok_or(INVALID_HANDLE)?;
    let value = match what {
        // Private and shared memory; 2 is without the shared.
        // TODO of the C++: 0 gives a little more than 2 on the console, and it is not clear why.
        0 | 2 => {
            if process.memory_used & PAGE_MASK != 0 {
                log::error!("GetProcessInfo: memory size not page-aligned");
                return Err(MISALIGNED_SIZE);
            }
            process.memory_used.into()
        }
        // Memory of the kernel for the process, handles now and at most, always 0, threads now and at most.
        1 | 3..=8 => {
            log::error!("unimplemented GetProcessInfo type={what}");
            0
        }
        // What makes a physical address out of one in the linear heap, in 32 bits: the newer area is above main memory.
        20 => FCRAM_PADDR.wrapping_sub(process.linear_area()).into(),
        // Memory for QTM, which the header of a program can ask for.
        21..=23 => {
            log::error!("unknown GetProcessInfo type={what}");
            return Err(NOT_IMPLEMENTED);
        }
        // From here on it is Luma3DS, for plugins: name, title, and sizes and addresses of code, constants and data.
        0x1_0000 => {
            let mut name = [0; 8];
            name.iter_mut().zip(code.name.bytes()).for_each(|(to, from)| *to = from);
            i64::from_le_bytes(name)
        }
        0x1_0001 => code.program_id as i64,
        0x1_0002..=0x1_0004 => code.segments[what as usize - 0x1_0002].size.into(),
        0x1_0005..=0x1_0007 => code.segments[what as usize - 0x1_0005].addr.0.into(),
        _ => {
            log::error!("unknown GetProcessInfo type={what}");
            return Err(INVALID_ENUM_VALUE);
        }
    };
    c.set_long(value);
    Ok(())
}

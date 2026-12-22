// SPDX-License-Identifier: GPL-3.0-or-later
//! What a game waits for and from where, for finding how it paces its frames. Only in builds for profiling.
//!
//! For a number of VBlanks every wait, sleep, address arbitration, signal and service request of the game's threads is
//! written down with the thread, its priority, the VBlank and the time into it, the game frame, and the return
//! addresses on its stack that follow a call. The game's code is written out once as well. The frontend starts it
//! (`debug.azahar.wait_trace` on Android).
//!
//! Trace points (`debug.azahar.trace_points`) are instructions of the game swapped for `svc 0xFE`. When one runs, the
//! time, the thread, its registers and the callers on its stack are written down, and the kernel carries out the
//! instruction that was there. No ticks are added for it, so the game's emulated timing stays as it was.
//!
//! The run loop calls [`start`], [`arm_points`] and [`disarm_points`] between stretches of emulated time, and
//! [`note_vblank`] at every VBlank.

use crate::Machine;
use crate::objects::Thread;
use crate::process::{CodeSet, Process, Segment};
use crate::timing::CLOCK_HZ;
use cal3ds_api::{CpuState, ObjId, ThreadContext, VAddr};
use cal3ds_common::hitch_tracker::current_game_frame;
use cal3ds_common::logging::PROFILING;
use cal3ds_mem::AddressSpace;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};

const ENABLED: bool = PROFILING || cfg!(test);
/// Of the SVC that stands for a trace point.
pub const POINT_NUMBER: u32 = 0xFE;
const POINT: u32 = 0xEF00_0000 | POINT_NUMBER;
/// The most lines kept for trace points: the latest.
const MAX_POINT_LINES: usize = 400_000;
const NOP: u32 = 0xE320_F000;

/// In [`Machine::ext`].
#[derive(Default)]
struct State {
    trace: Option<Trace>,
    points: Option<Points>,
    /// Registers of the thread whose call is under way, while trace points are in.
    live: Option<ThreadContext>,
}
/// The VBlank, counted from the start, and when it was.
#[derive(Clone, Copy)]
struct Clock {
    vblank: u32,
    ticks: i64,
}
struct Trace {
    clock: Clock,
    vblanks_left: u32,
    dir: PathBuf,
    text: String,
}
struct Points {
    clock: Clock,
    with_waits: bool,
    dir: PathBuf,
    originals: BTreeMap<VAddr, u32>,
    lines: VecDeque<String>,
    dropped: u64,
}
impl Points {
    fn add(&mut self, line: Option<String>) {
        let Some(line) = line else { return };
        if self.lines.len() >= MAX_POINT_LINES {
            self.lines.pop_front();
            self.dropped += 1;
        }
        self.lines.push_back(line);
    }
}

fn state(m: &Machine) -> Option<&State> {
    if ENABLED { m.ext.get::<State>() } else { None }
}
fn state_mut(m: &mut Machine) -> Option<&mut State> {
    if ENABLED { m.ext.get_mut::<State>() } else { None }
}
fn make_state(m: &mut Machine) -> &mut State {
    if m.ext.get::<State>().is_none() {
        m.ext.insert(State::default());
    }
    m.ext.get_mut().expect("it was put there")
}
fn now(m: &Machine) -> i64 {
    m.timing.global_ticks()
}

/// Memory and code of the process that runs.
fn program(m: &Machine) -> Option<(AddressSpace, &CodeSet)> {
    let process = m.kernel.get::<Process>(m.kernel.current_process()?)?;
    Some((process.vm.space.clone(), m.kernel.get(process.code_set.id())?))
}

/// Starts a trace of `vblanks` VBlanks, written to `wait-trace.txt` in `dir`; the game's code to
/// `code-<title id>-<segment>-<address>.bin`. Nothing if one is under way.
pub fn start(m: &mut Machine, vblanks: u32, dir: &Path) {
    if !ENABLED || vblanks == 0 || state(m).is_some_and(|state| state.trace.is_some()) {
        return;
    }
    let mut text = String::new();
    if let Some((space, code)) = program(m) {
        match write_code(&space, code, dir) {
            Ok(()) => {
                log::info!("Wait trace: the code of {:016X} written to {}", code.program_id, dir.display());
            }
            Err(error) => log::error!("Wait trace: the code could not be written to {}: {error}", dir.display()),
        }
        let Segment { addr, size, .. } = code.segments[0];
        let _ = writeln!(
            text,
            "# title {:016X}, text {:08X}+{size:X}; columns: VBlank, ms into it, game frame, thread, priority, kind, \
             details, pc, lr, return addresses on the stack",
            code.program_id, addr.0
        );
    }
    let clock = Clock { vblank: 0, ticks: now(m) };
    make_state(m).trace = Some(Trace { clock, vblanks_left: vblanks, dir: dir.into(), text });
    log::info!("Wait trace of {vblanks} VBlanks started");
}
fn write_code(space: &AddressSpace, code: &CodeSet, dir: &Path) -> io::Result<()> {
    for (segment, name) in code.segments.iter().zip(["text", "rodata", "data"]) {
        if segment.size != 0 {
            let mut bytes = vec![0; segment.size as usize];
            space.read_block(segment.addr, &mut bytes);
            let name = format!("code-{:016X}-{name}-{:08X}.bin", code.program_id, segment.addr.0);
            std::fs::write(dir.join(name), bytes)?;
        }
    }
    Ok(())
}

/// Whether [`record`] has anywhere to write to.
pub fn is_active(m: &Machine) -> bool {
    state(m).is_some_and(|state| state.trace.is_some() || state.points.as_ref().is_some_and(|points| points.with_waits))
}
pub fn points_armed(m: &Machine) -> bool {
    state(m).is_some_and(|state| state.points.is_some())
}

/// The trace ends after as many VBlanks as it was started for.
pub fn note_vblank(m: &mut Machine) {
    let ticks = now(m);
    let Some(state) = state_mut(m) else { return };
    if let Some(points) = &mut state.points {
        points.clock = Clock { vblank: points.clock.vblank + 1, ticks };
    }
    let Some(trace) = &mut state.trace else { return };
    trace.clock = Clock { vblank: trace.clock.vblank + 1, ticks };
    trace.vblanks_left -= 1;
    if trace.vblanks_left == 0
        && let Some(trace) = state.trace.take()
    {
        let path = trace.dir.join("wait-trace.txt");
        match std::fs::write(&path, &trace.text) {
            Ok(()) => log::info!("Wait trace written to {} ({} bytes)", path.display(), trace.text.len()),
            Err(error) => log::error!("Wait trace could not be written to {}: {error}", path.display()),
        }
    }
}

/// Notes the registers for [`note_point`], which services call without having them.
pub(super) fn enter(m: &mut Machine, cpu: &CpuState) {
    if let Some(state) = state_mut(m)
        && state.points.is_some()
    {
        state.live = Some(cpu.ctx);
    }
}
pub(super) fn leave(m: &mut Machine) {
    if let Some(state) = state_mut(m) {
        state.live = None;
    }
}

/// One entry: `kind` and `details` of what the thread that runs does. Registers are in `cpu`.
pub(super) fn record(m: &mut Machine, cpu: &CpuState, kind: &str, details: &str) {
    let Some(state) = state(m) else { return };
    let line = state.trace.as_ref().and_then(|trace| entry(m, &cpu.ctx, kind, details, trace.clock, false));
    let points = state.points.as_ref().filter(|points| points.with_waits);
    let point_line = points.and_then(|points| entry(m, &cpu.ctx, kind, details, points.clock, true));

    let Some(state) = state_mut(m) else { return };
    if let (Some(trace), Some(line)) = (&mut state.trace, line) {
        trace.text += &line;
    }
    if let Some(points) = &mut state.points {
        points.add(point_line);
    }
}

fn in_ms(ticks: i64) -> f64 {
    ticks as f64 / (CLOCK_HZ as f64 / 1000.0)
}

/// One line: the thread that runs, `kind` and `details`, with its registers and callers. `None` when no thread of a
/// game runs. `with_total` adds the time since the console was switched on.
fn entry(
    m: &Machine,
    ctx: &ThreadContext,
    kind: &str,
    details: &str,
    clock: Clock,
    with_total: bool,
) -> Option<String> {
    let (space, code) = program(m)?;
    let thread = m.kernel.get::<Thread>(m.kernel.current_thread()?)?;
    let Segment { addr, size, .. } = code.segments[0];
    let (r, now) = (&ctx.r, now(m));

    let mut line = format!("v{} {:.3} ", clock.vblank, in_ms(now - clock.ticks));
    if with_total {
        let _ = write!(line, "T{:.3} ", in_ms(now));
    }
    let _ = write!(
        line,
        "f{} th{} pr{} {kind} {details} pc={:08X} lr={:08X} sp={:08X} st=",
        current_game_frame(),
        thread.id,
        thread.priority,
        r[15],
        r[14],
        r[13]
    );
    let stack = (0..512).map(|i| VAddr(r[13].wrapping_add(4 * i)));
    let words = stack.take_while(|&at| space.is_mapped(at, 1)).map(|at| space.read::<u32>(at));
    let callers = words.filter(|&word| {
        u64::from(word) >= u64::from(addr.0) + 4
            && u64::from(word) < u64::from(addr.0) + u64::from(size)
            && follows_call(&space, word)
    });
    for caller in callers.take(10) {
        let _ = write!(line, " {caller:08X}");
    }
    let _ = write!(line, " r={:08X}", r[0]);
    for value in &r[1..8] {
        let _ = write!(line, ",{value:08X}");
    }
    line.push('\n');
    Some(line)
}

/// Whether the instruction before `address` calls (ARM: BL, BLX with an immediate or a register).
fn follows_call(space: &AddressSpace, address: u32) -> bool {
    if address & 1 != 0 {
        // Thumb: a return address with its bit set is taken as it is.
        return true;
    }
    let word: u32 = space.read(VAddr(address - 4));
    word & 0x0F00_0000 == 0x0B00_0000 || word & 0xFE00_0000 == 0xFA00_0000 || word & 0x0FFF_FFF0 == 0x012F_FF30
}

/// Puts trace points in the process that runs, in place of those that are there. Entries go into a ring of the latest
/// lines, written to `trace-points.txt` in `dir` when the points are taken out. With `with_waits`, those of the wait
/// trace go into it as well.
pub fn arm_points(m: &mut Machine, addresses: &[VAddr], with_waits: bool, dir: &Path) {
    if !ENABLED {
        return;
    }
    disarm_points(m);
    let Some(space) = process_space(m, m.kernel.current_process()) else { return };
    let mut originals = BTreeMap::new();
    for &address in addresses {
        if address.0 & 3 != 0 || !space.is_mapped(address, 1) {
            log::warn!("Trace point {:08X}: not an address of the game's code", address.0);
            continue;
        }
        let word: u32 = space.read(address);
        if !can_carry_out(word) {
            log::warn!("Trace point {:08X}: {word:08X} is not an instruction it can carry out", address.0);
            continue;
        }
        originals.insert(address, word);
        write_code_word(m, &space, address, POINT);
        log::info!("Trace point {:08X} ({word:08X})", address.0);
    }
    if !originals.is_empty() {
        let clock = Clock { vblank: 0, ticks: now(m) };
        let (dir, lines) = (dir.into(), VecDeque::new());
        make_state(m).points = Some(Points { clock, with_waits, dir, originals, lines, dropped: 0 });
    }
}
fn process_space(m: &Machine, process: Option<ObjId>) -> Option<AddressSpace> {
    Some(m.kernel.get::<Process>(process?)?.vm.space.clone())
}
fn write_code_word(m: &mut Machine, space: &AddressSpace, address: VAddr, word: u32) {
    space.write(address, word);
    m.kernel.code_changes.push((address, 4));
}

/// Puts the game's instructions back and writes the file.
pub fn disarm_points(m: &mut Machine) {
    let Some(points) = state_mut(m).and_then(|state| state.points.take()) else { return };
    if let Some(space) = process_space(m, m.kernel.current_process()) {
        for (&address, &word) in &points.originals {
            // The program may have loaded other code there.
            if space.read::<u32>(address) == POINT {
                write_code_word(m, &space, address, word);
            }
        }
    }
    let path = points.dir.join("trace-points.txt");
    match write_points(&points, &path) {
        Ok(()) => log::info!("Trace points out; {} lines written to {}", points.lines.len(), path.display()),
        Err(error) => log::error!("Trace points could not be written to {}: {error}", path.display()),
    }
}
fn write_points(points: &Points, path: &Path) -> io::Result<()> {
    let mut file = BufWriter::new(File::create(path)?);
    writeln!(
        file,
        "# {} lines, {} older ones dropped; columns: VBlank, ms into it, T = ms of emulated time, game frame, thread, \
         priority, kind, details, pc, lr, sp, return addresses on the stack, r0-r7",
        points.lines.len(),
        points.dropped
    )?;
    points.lines.iter().try_for_each(|line| file.write_all(line.as_bytes()))?;
    file.flush()
}

/// `svc 0xFE`: true if it is a trace point, which has then been carried out.
pub(super) fn hit_point(m: &mut Machine, cpu: &mut CpuState) -> bool {
    let Some(points) = state(m).and_then(|state| state.points.as_ref()) else { return false };
    let pc = cpu.ctx.r[15];
    // The pc is past the call, but an interpreter may leave it at the call.
    let found = [pc.wrapping_sub(4), pc].into_iter().find_map(|at| points.originals.get_key_value(&VAddr(at)));
    let (Some((&at, &word)), Some(space)) = (found, process_space(m, m.kernel.current_process())) else {
        return false;
    };
    let line = entry(m, &cpu.ctx, "TP", &format!("{:08X}", at.0), points.clock, true);
    if let Some(points) = state_mut(m).and_then(|state| state.points.as_mut()) {
        points.add(line);
    }
    carry_out(word, at, &mut cpu.ctx.r, &space);
    true
}

/// An entry among the trace points from outside of one: a file read handed back. Outside of a call, as in a timed
/// event, the registers are not known, and the line has the times only.
pub fn note_point(m: &mut Machine, kind: &str, details: &str) {
    let Some(State { points: Some(points), live, .. }) = state(m) else { return };
    let clock = points.clock;
    let line = live.as_ref().and_then(|ctx| entry(m, ctx, kind, details, clock, true)).unwrap_or_else(|| {
        let now = now(m);
        format!(
            "v{} {:.3} T{:.3} f{} th0 pr0 {kind} {details} pc=0 lr=0 sp=0 st= r=0\n",
            clock.vblank,
            in_ms(now - clock.ticks),
            in_ms(now),
            current_game_frame()
        )
    });
    if let Some(points) = state_mut(m).and_then(|state| state.points.as_mut()) {
        points.add(Some(line));
    }
}

fn is_transfer(word: u32) -> bool {
    word & 0x0F20_0000 == 0x0500_0000
}
fn is_load(word: u32) -> bool {
    word & 1 << 20 != 0
}
fn is_push(word: u32) -> bool {
    word & 0x0FFF_0000 == 0x092D_0000
}
fn is_move_of_immediate(word: u32) -> bool {
    word & 0x0FFF_0000 == 0x03A0_0000
}
fn destination(word: u32) -> usize {
    (word >> 12 & 0xF) as usize
}

/// Whether the kernel can carry out an instruction for a trace point: nop, push (not of sp), mov of an immediate or a
/// register (not to pc, no flags), and ldr/str/ldrb/strb with an immediate offset and no write-back (not to pc);
/// always executed. The C++ also took a mov that sets flags, and left them as they were.
fn can_carry_out(word: u32) -> bool {
    if word == NOP {
        return true;
    }
    if word >> 28 != 0xE {
        return false;
    }
    if is_transfer(word) {
        destination(word) != 15 || !is_load(word)
    } else if is_push(word) {
        word & 1 << 13 == 0 && word & 0xFFFF != 0
    } else {
        (is_move_of_immediate(word) || word & 0x0FFF_0FF0 == 0x01A0_0000) && destination(word) != 15
    }
}

fn carry_out(word: u32, at: VAddr, r: &mut [u32; 16], space: &AddressSpace) {
    let read = |r: &[u32; 16], n: u32| if n == 15 { at.0.wrapping_add(8) } else { r[n as usize] };
    let to = destination(word);
    if word == NOP {
    } else if is_transfer(word) {
        let (base, offset) = (read(r, word >> 16 & 0xF), word & 0xFFF);
        let address = VAddr(if word & 1 << 23 != 0 { base.wrapping_add(offset) } else { base.wrapping_sub(offset) });
        let is_byte = word & 1 << 22 != 0;
        match (is_load(word), is_byte) {
            (true, true) => r[to] = space.read::<u8>(address).into(),
            (true, false) => r[to] = space.read(address),
            (false, true) => space.write(address, read(r, to as u32) as u8),
            (false, false) => space.write(address, read(r, to as u32)),
        }
    } else if is_push(word) {
        let list = word & 0xFFFF;
        r[13] = r[13].wrapping_sub(4 * list.count_ones());
        let registers = (0..16).filter(|n| list >> n & 1 != 0);
        for (i, n) in (0..).zip(registers) {
            space.write(VAddr(r[13].wrapping_add(4 * i)), read(r, n));
        }
    } else if is_move_of_immediate(word) {
        r[to] = (word & 0xFF).rotate_right(2 * (word >> 8 & 0xF));
    } else {
        r[to] = read(r, word & 0xF);
    }
}

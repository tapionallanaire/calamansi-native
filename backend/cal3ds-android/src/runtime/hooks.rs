// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: requests by system property, for measuring and debugging on a device without touching
//! it, such as `adb shell setprop debug.azahar.load_state 1`. Only in profiling builds
//! ([`PROFILING`]). `diag.txt` can set the same properties.
//!
//! | `debug.azahar.` | value | what it does when it changes |
//! |---|---|---|
//! | `load_state`, `save_state` | slot | loads or saves a state, 0 is nothing. A slot to save that is there at the start is not acted on: it would save over the slot before anything is shown |
//! | `wait_trace` | VBlanks | what the game waits for, and its code: `wait-trace.txt` |
//! | `trace_points` | `ADDR,...`, `w:ADDR,...` | trace points, `w:` with the waits of the threads as well. Empty takes them out and writes `trace-points.txt` |
//! | `read_slope` | ns | time a byte of a RomFS read takes, 0 is the default |
//! | `poke` | `ADDR:VALUE,...` | writes words into the game's memory, to try a patch on a running game |
//! | `watch` | `ADDR:SIZE` | logs writes of the game into this stretch, empty for none |
//! | `peek` | `COUNT:ADDR,...` | logs these words for so many frames |
//! | `memdump` | `ADDR:SIZE:LABEL` | writes memory to `mem-LABEL-ADDR.bin`. `data:0:LABEL` is the data segment with its zeroed part, and `maps` logs the memory areas |
//! | `dump_blocks` | number | writes where the recompiler has the code of the game: `recompiler-blocks.txt`, `recompiler-code.bin` |
//! | `reapply`, `reload_settings` | number | applies the settings again, or reads their files first |
//! | `layout` | number | switches the layout between the single screen and what it was |
//! | `camera_pick` | number | takes a picture with the outer camera, 0 closes it |
//!
//! Numbers are decimal in `load_state`, `save_state`, `wait_trace`, `read_slope`, `dump_blocks`, `reapply`,
//! `reload_settings`, `layout` and `camera_pick`, and hexadecimal elsewhere. `emu_cores` is read by `place_emulation_thread`. Files go to the app's
//! folder on the shared storage.
//!
//! `watch` of the C++ logs the registers at the write, too, which here are out of reach. A trace point at the code that
//! writes has them.

use cal3ds_api::host::{Host, HostCommand, OutputFormat};
use cal3ds_api::settings::LayoutOption;
use cal3ds_api::{Settings, VAddr};
use cal3ds_common::hitch_tracker;
use cal3ds_common::logging::trace_markers::guest_ticks;
use cal3ds_common::logging::{PROFILING, diagnostics};
use cal3ds_core::Backend;
use cal3ds_cpu::jit_glue::{note_watched_write, set_debug_watch};
use cal3ds_fs::archive::DEBUG_ROMFS_NS_PER_BYTE;
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{CodeSet, Process};
use cal3ds_kernel::svc::wait_trace;
use cal3ds_mem::{AccessKind, AddressSpace};
use parking_lot::Mutex;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

const LOG: &str = "Frontend";

/// Value of a system property.
type Property = Box<dyn Fn(&str) -> Option<String> + Send>;
/// Reads the settings files, with those of the running title on top.
type Reload = Box<dyn Fn() -> io::Result<Arc<Settings>> + Send>;

/// Which values were acted on. The app keeps one for as long as it runs, so that a value from an earlier game is not acted
/// on again in the next.
pub struct DebugHooks {
    property: Property,
    folder: PathBuf,
    reload: Reload,
    load_state: i32,
    /// `None` until it was looked at.
    save_state: Option<i32>,
    wait_trace: i32,
    trace_points: Option<String>,
    read_slope: u32,
    poke: Option<String>,
    watch: String,
    watched: Option<Watched>,
    peek: String,
    peeks_left: u32,
    peeked: Vec<VAddr>,
    memdump: String,
    dump_blocks: i32,
    reapply: i32,
    reload_settings: i32,
    layout: i32,
    other_layout: LayoutOption,
    camera_pick: i32,
    /// Who has the camera open.
    camera: Option<Arc<dyn Host>>,
}

/// A stretch whose writes are logged.
struct Watched {
    /// Address and size of the writes since the last frame.
    writes: Arc<Mutex<Vec<(VAddr, u32)>>>,
    space: AddressSpace,
    start: VAddr,
    size: u32,
}
const OUTER_CAMERA: u8 = 0;
/// More in one frame are not logged.
const MOST_WRITES: usize = 64;

impl Watched {
    // ponytail: the handlers of `enable_exception_handler` and of the debugger are deaf meanwhile.
    fn new(process: &Process, start: VAddr, size: u32) -> Self {
        let space = process.vm.space.clone();
        space.set_watchpoint(start, size, true);
        let watched = Self { writes: Arc::default(), space, start, size };
        watched.listen();
        set_debug_watch(Some(&watched.space));
        watched
    }
    fn listen(&self) {
        let (writes, start, size) = (self.writes.clone(), self.start, self.size);
        self.space.set_watch_handler(Some(Arc::new(move |address, len, kind| {
            // Whole pages are watched.
            if kind != AccessKind::Write || address.0.wrapping_sub(start.0) >= size {
                return;
            }
            note_watched_write(address, len);
            let mut writes = writes.lock();
            if writes.len() < MOST_WRITES {
                writes.push((address, len));
            }
        })));
    }
    /// Logs the writes since the last call.
    fn log(&self) {
        // The reads below come to the handler as well, so the lock must be free again.
        let written = std::mem::take(&mut *self.writes.lock());
        for (address, len) in written {
            let word: u32 = self.space.read(address);
            log::info!(
                target: LOG,
                "Watched write of {len} bytes at {:08X}, which has {word:08X} at the end of the frame", address.0
            );
        }
        // Again in each frame, because the run loop puts its own handler there when settings were applied.
        self.listen();
    }
}
impl Drop for Watched {
    fn drop(&mut self) {
        set_debug_watch(None);
        self.space.set_watchpoint(self.start, self.size, false);
        self.space.set_watch_handler(None);
    }
}

impl DebugHooks {
    pub fn new(reload: impl Fn() -> io::Result<Arc<Settings>> + Send + 'static) -> Self {
        let folder = diagnostics::files_dir().map_or_else(std::env::temp_dir, Into::into);
        Self::with(Box::new(diagnostics::property), folder, Box::new(reload))
    }
    fn with(property: Property, folder: PathBuf, reload: Reload) -> Self {
        Self {
            property,
            folder,
            reload,
            load_state: 0,
            save_state: None,
            wait_trace: 0,
            trace_points: None,
            read_slope: 0,
            poke: None,
            watch: String::new(),
            watched: None,
            peek: String::new(),
            peeks_left: 0,
            peeked: Vec::new(),
            memdump: String::new(),
            dump_blocks: 0,
            reapply: 0,
            reload_settings: 0,
            layout: 0,
            other_layout: LayoutOption::SingleScreen,
            camera_pick: 0,
            camera: None,
        }
    }

    /// Between frames, on the emulation thread. `settings` are those the app has given the session last, and are changed
    /// with those that the session gets here.
    pub fn poll(&mut self, backend: &mut Backend, settings: &mut Arc<Settings>) {
        if PROFILING {
            let handle = backend.handle();
            self.block_dump(backend);
            self.run(backend.machine(), settings).into_iter().for_each(|command| handle.send(command));
        }
    }
    /// For telling the samples that a CPU profile has in recompiled code apart by the game's own code.
    fn block_dump(&mut self, backend: &Backend) {
        let request = self.number("dump_blocks");
        if !changed(&mut self.dump_blocks, request) || request <= 0 {
            return;
        }
        let write = || {
            let file = |name| File::create(self.folder.join(name)).map(BufWriter::new);
            let (mut blocks, mut code) = (file("recompiler-blocks.txt")?, file("recompiler-code.bin")?);
            backend.dump_translated_code(&mut blocks, &mut code)?;
            blocks.flush()?;
            code.flush()
        };
        match write() {
            // The ticks are for a count of what ran between two of these.
            Ok(()) => log::info!(
                target: LOG, "Wrote the recompiler's blocks to {} after {} guest ticks (request {request})",
                self.folder.display(), guest_ticks()
            ),
            Err(error) => log::error!(target: LOG, "Could not write the recompiler's blocks: {error}"),
        }
    }
    /// The session is over: lets go of what belongs to its memory, and of the camera.
    pub fn end_session(&mut self) {
        self.watched = None;
        self.close_camera();
    }
    fn close_camera(&mut self) {
        // The host counts who has it open.
        if let Some(host) = self.camera.take() {
            host.camera_in_use(OUTER_CAMERA, false);
        }
    }

    /// What is left for the session to do.
    fn run(&mut self, m: &mut Machine, settings: &mut Arc<Settings>) -> Vec<HostCommand> {
        // The core that had the last turn of a frame may be one without a process. The C++ stays with the process of the
        // core before it then; a program is always on core 0.
        let core = m.kernel.running_core();
        if m.kernel.current_process().is_none() {
            m.kernel.set_running_core(&mut m.timing, 0);
        }
        let mut commands = Vec::new();
        self.states(&mut commands);
        self.wait_traces(m);
        self.read_slope();
        self.pokes(m);
        self.watches(m);
        self.peeks(m);
        self.memory_dumps(m);
        self.settings(settings, &mut commands);
        self.camera(m);
        m.kernel.set_running_core(&mut m.timing, core);
        commands
    }

    /// Empty if it is not set.
    fn text(&self, name: &str) -> String {
        (self.property)(&format!("debug.azahar.{name}")).unwrap_or_default()
    }
    fn number(&self, name: &str) -> i32 {
        diagnostics::leading_number(&self.text(name), 10) as i32
    }

    fn states(&mut self, commands: &mut Vec<HostCommand>) {
        let slot = self.number("load_state");
        if changed(&mut self.load_state, slot) && slot > 0 {
            log::info!(target: LOG, "Loading save state {slot} on request");
            commands.push(HostCommand::LoadState(slot as u32));
        }
        let slot = self.number("save_state");
        if changed(self.save_state.get_or_insert(slot), slot) && slot > 0 {
            log::info!(target: LOG, "Saving save state {slot} on request");
            commands.push(HostCommand::SaveState(slot as u32));
        }
    }

    fn wait_traces(&mut self, m: &mut Machine) {
        let vblanks = self.number("wait_trace");
        if changed(&mut self.wait_trace, vblanks) && vblanks > 0 {
            wait_trace::start(m, vblanks as u32, &self.folder);
        }
        let request = self.text("trace_points");
        if !changed(self.trace_points.get_or_insert_with(|| request.clone()), request.clone()) {
            return;
        }
        if request.is_empty() || request == "0" {
            return wait_trace::disarm_points(m);
        }
        let (with_waits, list) = match request.strip_prefix("w:") {
            Some(list) => (true, list),
            None => (false, &*request),
        };
        let addresses: Vec<VAddr> = words(list).map(|(address, _)| VAddr(address)).collect();
        wait_trace::arm_points(m, &addresses, with_waits, &self.folder);
    }

    /// A measuring aid.
    fn read_slope(&mut self) {
        let slope = self.number("read_slope") as u32;
        if changed(&mut self.read_slope, slope) {
            DEBUG_ROMFS_NS_PER_BYTE.store(slope, Relaxed);
            log::info!(target: LOG, "RomFS reads take {slope} ns per byte (0 = the default)");
        }
    }

    /// The translated code of each word is thrown away. A value already there at the start is left alone: one from an
    /// earlier round would be written into the next game as it starts.
    fn pokes(&mut self, m: &mut Machine) {
        let request = self.text("poke");
        if !changed(self.poke.get_or_insert_with(|| request.clone()), request.clone()) {
            return;
        }
        let Some(space) = process(m).map(|process| process.vm.space.clone()) else { return };
        for (address, word) in words(&request) {
            let at = VAddr(address);
            if !space.is_mapped(at, 4) {
                log::warn!(target: LOG, "Poke {address:08X}: not an address of the game");
                continue;
            }
            let before: u32 = space.read(at);
            space.write(at, word);
            m.kernel.code_changes.push((at, 4));
            log::info!(target: LOG, "Poke {address:08X}: {before:08X} -> {word:08X}");
        }
    }

    fn watches(&mut self, m: &mut Machine) {
        if let Some(watched) = &self.watched {
            watched.log();
        }
        let request = self.text("watch");
        if !changed(&mut self.watch, request.clone()) {
            return;
        }
        self.watched = None;
        let (Some(process), Some((start, size))) = (process(m), request.split_once(':')) else { return };
        let (start, size) = (VAddr(hex(start)), hex(size));
        if size == 0 {
            return;
        }
        self.watched = Some(Watched::new(process, start, size));
        m.kernel.code_changes.push((start, size));
        log::info!(target: LOG, "Writes into {:08X}+{size:X} are watched", start.0);
    }

    fn peeks(&mut self, m: &Machine) {
        let request = self.text("peek");
        if changed(&mut self.peek, request.clone()) {
            let (count, list) = request.split_once(':').unwrap_or_default();
            self.peeks_left = hex(count);
            self.peeked = words(list).map(|(address, _)| VAddr(address)).collect();
        }
        let Some(process) = process(m).filter(|_| self.peeks_left != 0 && !self.peeked.is_empty()) else { return };
        let space = &process.vm.space;
        self.peeks_left -= 1;
        let value = |&at: &VAddr| match space.is_mapped(at, 4) {
            true => format!(" {:08X}={:08X}", at.0, space.read::<u32>(at)),
            false => format!(" {:08X}=?", at.0),
        };
        let values: String = self.peeked.iter().map(value).collect();
        log::info!(target: LOG, "Peek frame {}:{values}", hitch_tracker::current_game_frame());
    }

    /// For finding what changes from frame to frame.
    fn memory_dumps(&mut self, m: &Machine) {
        let request = self.text("memdump");
        if !changed(&mut self.memdump, request.clone()) || request.is_empty() {
            return;
        }
        let Some(process) = process(m) else { return };
        if request.starts_with("maps") {
            // For finding the heaps of the game.
            for area in process.vm.areas().filter(|area| area.backing.is_some()) {
                log::info!(
                    target: LOG, "Memory area {:08X}+{:08X} state {:?} permissions {}", area.base.0, area.size,
                    area.state, area.permissions
                );
            }
            return;
        }
        let Some((start, rest)) = request.split_once(':') else { return };
        let (size, label) = rest.split_once(':').unwrap_or((rest, ""));
        let (mut start, mut size) = (hex(start), hex(size));
        if request.starts_with("data:")
            && let Some(code) = m.kernel.get::<CodeSet>(process.code_set.id())
        {
            (start, size) = (code.segments[2].addr.0, code.segments[2].size);
        }
        // The label goes into a file name.
        let label = label.replace(['/', '\\'], "_");
        let path = self.folder.join(format!("mem-{label}-{start:08X}.bin"));
        match write_memory(process, start, size, &path) {
            Ok(()) => log::info!(
                target: LOG, "Memory {start:08X}+{size:X} written to {} at game frame {}, emulated tick {}",
                path.display(), hitch_tracker::current_game_frame(), m.timing.global_ticks()
            ),
            Err(error) => log::error!(target: LOG, "Could not write {}: {error}", path.display()),
        }
    }

    fn settings(&mut self, settings: &mut Arc<Settings>, commands: &mut Vec<HostCommand>) {
        let mut apply = |settings: &Arc<Settings>| commands.push(HostCommand::Settings(settings.clone()));
        let request = self.number("reapply");
        if changed(&mut self.reapply, request) && request > 0 {
            log::info!(target: LOG, "Applying the settings anew on request");
            apply(settings);
        }
        let request = self.number("reload_settings");
        if changed(&mut self.reload_settings, request) && request > 0 {
            match (self.reload)() {
                Ok(new) => {
                    log::info!(target: LOG, "Settings files read on request");
                    *settings = new;
                    apply(settings);
                }
                Err(error) => log::error!(target: LOG, "Could not read the settings files: {error}"),
            }
        }
        let request = self.number("layout");
        if changed(&mut self.layout, request) && request > 0 {
            let current = settings.layout_option;
            if current == self.other_layout {
                self.other_layout = LayoutOption::LargeScreen;
            }
            let layout_option = std::mem::replace(&mut self.other_layout, current);
            log::info!(target: LOG, "Switching the screen layout from {current:?} to {layout_option:?} on request");
            *settings = Arc::new(Settings { layout_option, ..Settings::clone(settings) });
            apply(settings);
        }
    }

    /// Does what a game's start of a capture does, here on the emulation thread. The camera stays open until the switch
    /// goes back to 0, as a game keeps its cameras from the driver's start to its end. With the setting for a picture of
    /// the user's and none chosen yet, the chooser opens over the game and this thread waits for the user, as in the
    /// game's call: for checking that every way out of the chooser lets the game go on, and that a chooser left without a
    /// picture does not come again for the same camera.
    fn camera(&mut self, m: &Machine) {
        let request = self.number("camera_pick");
        if !changed(&mut self.camera_pick, request) {
            return;
        }
        if request <= 0 {
            return self.close_camera();
        }
        log::info!(target: LOG, "Starting a capture on request");
        if self.camera.is_none() {
            m.host.camera_in_use(OUTER_CAMERA, true);
            m.host.camera_captures(OUTER_CAMERA, true);
            self.camera = Some(m.host.clone());
        }
        match m.host.camera(OUTER_CAMERA, 640, 480, OutputFormat::Rgb565) {
            Some(frame) => {
                let black = if frame.iter().all(|&pixel| pixel == 0) { "all" } else { "not all" };
                log::info!(target: LOG, "The capture gave a frame of {} pixels, {black} black", frame.len());
            }
            None => log::info!(target: LOG, "The capture gave no frame"),
        }
    }
}

/// Takes the new value over.
fn changed<T: PartialEq>(last: &mut T, now: T) -> bool {
    std::mem::replace(last, now) != *last
}

/// The number a text begins with, with or without `0x`: `strtoul`.
pub(super) fn hex(text: &str) -> u32 {
    let text = text.trim_start();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    diagnostics::leading_number(digits, 16) as u32
}
/// The words of `A:B,C:D` or `A,B` as pairs; the second is 0 where there is none.
fn words(text: &str) -> impl Iterator<Item = (u32, u32)> {
    text.split(',').filter(|item| !item.is_empty()).map(|item| {
        let (first, second) = item.split_once(':').unwrap_or((item, ""));
        (hex(first), hex(second))
    })
}

fn process(m: &Machine) -> Option<&Process> {
    m.kernel.get(m.kernel.current_process()?)
}
/// What is not mapped is written as zeroes.
fn write_memory(process: &Process, start: u32, size: u32, path: &Path) -> io::Result<()> {
    let space = &process.vm.space;
    let mut file = BufWriter::new(File::create(path)?);
    let mut offset = 0;
    while offset < size {
        let at = VAddr(start.wrapping_add(offset));
        // Up to the end of the page.
        let len = (0x1000 - (at.0 & 0xFFF)).min(size - offset);
        let mut bytes = [0; 0x1000];
        let bytes = &mut bytes[..len as usize];
        if space.is_mapped(at, 1) {
            space.read_block(at, bytes);
        }
        file.write_all(bytes)?;
        offset += len;
    }
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::surfaces::tests::Folder;
    use cal3ds_api::host::{HostEvent, InputState};
    use cal3ds_api::settings::{GraphicsApi, SinkType};
    use cal3ds_core::{OpenRequest, RunOutcome};
    use std::collections::HashMap;

    /// Notes what happens to its camera.
    #[derive(Default)]
    struct Camera(Mutex<Vec<String>>);
    impl Host for Camera {
        fn input(&self) -> InputState {
            InputState::default()
        }
        fn event(&self, _: HostEvent) {}
        fn camera_in_use(&self, which: u8, in_use: bool) {
            self.0.lock().push(format!("{which} {in_use}"));
        }
        fn camera(&self, _: u8, width: u32, height: u32, _: OutputFormat) -> Option<Vec<u16>> {
            self.0.lock().push(format!("{width}x{height}"));
            None
        }
    }

    const CODE: u32 = 0x10_0000;
    const DATA: u32 = 0x10_1000;
    /// Counts the first word of its data up, and sleeps for 1 ms each time.
    const PROGRAM: [u32; 9] = [
        0xE59F_4018, // ldr r4, [pc, #24]
        0xE594_5000, // loop: ldr r5, [r4]
        0xE285_5001, // add r5, r5, #1
        0xE584_5000, // str r5, [r4]
        0xE59F_000C, // ldr r0, [pc, #12]
        0xE3A0_1000, // mov r1, #0
        0xEF00_000A, // svc SleepThread
        0xEAFF_FFF8, // b loop
        DATA,
    ];
    const MILLISECOND: u32 = 1_000_000;

    /// Code and data, 32 bytes of which are not in the file.
    fn elf() -> Vec<u8> {
        let mut file = b"\x7FELF\x01\x01\x01".to_vec();
        file.resize(16, 0);
        let half = |file: &mut Vec<u8>, value: u16| file.extend(value.to_le_bytes());
        let word = |file: &mut Vec<u8>, value: u32| file.extend(value.to_le_bytes());
        half(&mut file, 2);
        half(&mut file, 40);
        [1, CODE, 52, 0, 0].into_iter().for_each(|value| word(&mut file, value));
        [52, 32, 2, 0, 0, 0].into_iter().for_each(|value| half(&mut file, value));
        let code: Vec<u32> = PROGRAM.into_iter().chain([MILLISECOND]).collect();
        let size = 4 * code.len() as u32;
        for header in [[1, 0x100, CODE, CODE, size, size, 5, 0x1000], [1, 0x100 + size, DATA, DATA, 8, 40, 6, 0x1000]] {
            header.into_iter().for_each(|value| word(&mut file, value));
        }
        file.resize(0x100, 0);
        code.into_iter().chain([100, 7]).for_each(|value| word(&mut file, value));
        file
    }

    /// A console with a program, and properties to set.
    struct Rig {
        backend: Backend,
        host: Arc<Camera>,
        hooks: DebugHooks,
        properties: Arc<Mutex<HashMap<String, String>>>,
        settings: Arc<Settings>,
        folder: Folder,
    }
    impl Rig {
        fn new(name: &str) -> Self {
            let folder = Folder::new(name);
            let dump = folder.0.join("counter.elf");
            std::fs::write(&dump, elf()).unwrap();
            let settings = Arc::new(Settings {
                use_cpu_jit: false,
                graphics_api: GraphicsApi::Software,
                output_type: SinkType::Null,
                frame_limit: 0.0,
                is_new_3ds: false,
                ..Settings::default()
            });
            let request = OpenRequest {
                dump,
                game_card: None,
                user_dir: folder.0.join("user"),
                cache_dir: folder.0.join("cache"),
                bundled_mods: None,
                settings: settings.clone(),
                driver: None,
                start_state: None,
                nce_runner: None,
                room: None,
                movie: None,
            };
            let host = Arc::new(Camera::default());
            let backend = Backend::open(request, host.clone(), [None, None]).unwrap();
            let properties = Arc::<Mutex<HashMap<String, String>>>::default();
            let asked = properties.clone();
            let hooks = DebugHooks::with(
                Box::new(move |name| asked.lock().get(name.strip_prefix("debug.azahar.")?).cloned()),
                folder.0.clone(),
                Box::new(|| Ok(Arc::new(Settings { volume: 0.25, ..Settings::default() }))),
            );
            Self { backend, host, hooks, properties, settings, folder }
        }
        fn set(&mut self, name: &str, value: &str) -> Vec<HostCommand> {
            self.properties.lock().insert(name.into(), value.into());
            self.poll()
        }
        fn poll(&mut self) -> Vec<HostCommand> {
            self.hooks.run(self.backend.machine(), &mut self.settings)
        }
        fn word(&mut self, at: u32) -> u32 {
            let kernel = &self.backend.machine().kernel;
            kernel.get::<Process>(kernel.process_on(0).unwrap()).unwrap().vm.space.read(VAddr(at))
        }
        fn frame(&mut self) {
            assert_eq!(self.backend.run_frame(), RunOutcome::Frame);
        }
    }

    #[test]
    fn numbers() {
        assert_eq!([hex("1F"), hex("0x1f,"), hex(" FFFFFFFF"), hex("g"), hex("")], [0x1F, 0x1F, u32::MAX, 0, 0]);
        let list = |text| words(text).collect::<Vec<_>>();
        assert_eq!(list("10:20,,0x30:4"), [(0x10, 0x20), (0x30, 4)]);
        assert_eq!(list("A,B"), [(10, 0), (11, 0)]);
        assert_eq!(list(""), []);
    }

    #[test]
    fn requests_on_a_running_program() {
        let mut rig = Rig::new("hooks");
        rig.frame();
        let count = rig.word(DATA);
        assert!(count > 100, "it counts: {count}");

        // Words of memory, and of code that has run already: it counts by 0x10 from then on.
        rig.set("poke", "");
        rig.set("poke", &format!("{DATA:X}:5000,{:X}:E2855010,FFFFFFF0:1", CODE + 8));
        assert_eq!(rig.word(DATA), 0x5000);
        rig.frame();
        let count = rig.word(DATA) - 0x5000;
        assert!(count >= 0x100 && count % 0x10 <= 1, "{count:X}");
        // The same value again is no request.
        rig.poll();
        assert_ne!(rig.word(DATA), 0x5000);

        rig.set("watch", &format!("{DATA:X}:4"));
        assert!(rig.hooks.watched.is_some());
        rig.frame();
        rig.poll();
        let watched = rig.word(DATA);
        rig.set("watch", "");
        assert!(rig.hooks.watched.is_none());
        rig.frame();
        assert!(rig.word(DATA) > watched, "it goes on with and without");

        rig.set("peek", &format!("2:{DATA:X},0"));
        assert_eq!(rig.hooks.peeks_left, 1);
        rig.poll();
        rig.poll();
        assert_eq!(rig.hooks.peeks_left, 0);
    }

    /// The kernel has these only in profiling builds: `cargo test -p cal3ds-android --features cal3ds-common/profiling`.
    #[test]
    fn traces_of_the_kernel() {
        if !PROFILING {
            return;
        }
        let mut rig = Rig::new("traces");
        rig.frame();
        rig.set("trace_points", "");
        let at = CODE + 4;
        rig.set("trace_points", &format!("w:{at:X}"));
        assert_ne!(rig.word(at), PROGRAM[1]);
        rig.frame();
        rig.set("trace_points", "0");
        assert_eq!(rig.word(at), PROGRAM[1]);
        assert!(std::fs::metadata(rig.folder.0.join("trace-points.txt")).unwrap().len() > 100);

        rig.set("wait_trace", "1");
        rig.frame();
        rig.frame();
        assert!(std::fs::metadata(rig.folder.0.join("wait-trace.txt")).unwrap().len() > 100);
    }

    #[test]
    fn the_watch_hears_of_writes_inside_only() {
        let mut rig = Rig::new("watch");
        rig.set("watch", &format!("{:X}:4", DATA + 4));
        let space = process(rig.backend.machine()).unwrap().vm.space.clone();
        let write_all = || {
            space.write(VAddr(DATA), 1u32);
            space.write(VAddr(DATA + 4), 2u32);
            _ = space.read::<u32>(VAddr(DATA + 4));
        };
        let heard = |rig: &Rig| rig.hooks.watched.as_ref().unwrap().writes.lock().clone();
        write_all();
        assert_eq!(heard(&rig), [(VAddr(DATA + 4), 4)]);
        // Applied settings may have taken the handler away.
        space.set_watch_handler(None);
        rig.poll();
        assert_eq!(heard(&rig), []);
        write_all();
        assert_eq!(heard(&rig).len(), 1);
        rig.hooks.end_session();
        assert_eq!(rig.word(DATA + 4), 2);
    }

    #[test]
    fn memory_goes_to_files() {
        let mut rig = Rig::new("dumps");
        let read = |rig: &Rig, name: &str| std::fs::read(rig.folder.0.join(name)).unwrap();
        // Over the end of a page, with the unmapped one before the code.
        rig.set("memdump", &format!("{:X}:14:a/b", CODE - 8));
        let bytes = read(&rig, "mem-a_b-000FFFF8.bin");
        assert_eq!(bytes[..8], [0; 8]);
        assert_eq!(bytes[8..], bytemuck::cast_slice::<u32, u8>(&PROGRAM[..3])[..]);
        rig.set("memdump", "data:0:x");
        let data = read(&rig, &format!("mem-x-{DATA:08X}.bin"));
        assert!(data.len() >= 40);
        assert_eq!(data[..8], [100, 0, 0, 0, 7, 0, 0, 0]);
        rig.properties.lock().insert("dump_blocks".into(), "1".into());
        rig.hooks.block_dump(&rig.backend);
        // An interpreter has no code.
        assert_eq!((read(&rig, "recompiler-blocks.txt"), read(&rig, "recompiler-code.bin")), (vec![], vec![]));
        rig.set("memdump", "maps");
        rig.set("memdump", "nothing");
        assert_eq!(read(&rig, &format!("mem-x-{DATA:08X}.bin")), data);
    }

    #[test]
    fn states() {
        let mut rig = Rig::new("states");
        rig.properties.lock().extend([("save_state".into(), "3".into()), ("load_state".into(), "2".into())]);
        // The one to save was there before.
        assert!(matches!(rig.poll()[..], [HostCommand::LoadState(2)]));
        assert!(rig.poll().is_empty());
        assert!(matches!(rig.set("save_state", "4")[..], [HostCommand::SaveState(4)]));
        assert!(rig.set("save_state", "0").is_empty());
        assert!(matches!(rig.set("save_state", "4")[..], [HostCommand::SaveState(4)]));
        assert!(rig.set("load_state", "-1").is_empty());
    }

    #[test]
    fn settings_and_layout() {
        let mut rig = Rig::new("settings");
        let given = |commands: Vec<HostCommand>| match &commands[..] {
            [HostCommand::Settings(settings)] => settings.clone(),
            _ => panic!("{} commands", commands.len()),
        };
        let first = rig.settings.clone();
        assert!(Arc::ptr_eq(&given(rig.set("reapply", "1")), &first));
        let layout = |rig: &mut Rig, value| {
            let new = given(rig.set("layout", value));
            assert!(Arc::ptr_eq(&new, &rig.settings));
            new.layout_option
        };
        assert_eq!(layout(&mut rig, "1"), LayoutOption::SingleScreen);
        assert_eq!(layout(&mut rig, "2"), first.layout_option);
        rig.settings = Arc::new(Settings { layout_option: LayoutOption::SingleScreen, ..Settings::default() });
        assert_eq!(layout(&mut rig, "3"), LayoutOption::LargeScreen);
        assert_eq!(given(rig.set("reload_settings", "1")).volume, 0.25);
        assert_eq!(rig.settings.volume, 0.25);
    }

    #[test]
    fn camera() {
        let mut rig = Rig::new("camera");
        for value in ["1", "2", "0", "0", "3"] {
            rig.set("camera_pick", value);
        }
        // The session ends with the camera open.
        rig.hooks.end_session();
        rig.hooks.end_session();
        let heard = std::mem::take(&mut *rig.host.0.lock());
        assert_eq!(heard, ["0 true", "640x480", "640x480", "0 false", "0 true", "640x480", "0 false"]);
    }

    #[test]
    fn slope_of_reads() {
        let mut rig = Rig::new("slope");
        rig.set("read_slope", "250");
        assert_eq!(DEBUG_ROMFS_NS_PER_BYTE.load(Relaxed), 250);
        rig.set("read_slope", "");
        assert_eq!(DEBUG_ROMFS_NS_PER_BYTE.load(Relaxed), 0);
    }
}

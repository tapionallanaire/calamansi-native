//! saved states, the whole console as it was at a moment, to go back to. a
//! file holds a header, then the state of everything but memory as
//! postcard writes it, then each memory, then the marks of the images and
//! layers it read (see Marks; a state from before them ends at the memories),
//! all of them in LZ4. a state is for the game it was saved from and the
//! version of Zakuro that saved it.

pub(crate) mod arrays;

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use std::collections::{BTreeMap, HashMap};

use crate::cheats::Overwrote;
use crate::cro::CroManager;
use crate::kernel::Kernel;
use crate::memory::MapState;
use crate::services::fs::{FileBacking, OpenFile, SavedFile};
use crate::services::ServiceState;
use crate::{GuestMemory, Pacing, System, HISTORY_LENGTH};

const MAGIC: &[u8; 8] = b"ZAKUROST";
/// what a state holds changes from one version to the next, and the number after it goes up when
/// that changes within a version: 2 is the first with 3comp's engine
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (save state format 2)");

/// everything but memory, as it's written
#[derive(Serialize)]
struct SavedRef<'a> {
    cpu: &'a zakuro_cpu::Cpu,
    kernel: &'a Kernel,
    services: &'a ServiceState,
    files: Vec<(u32, SavedFile)>,
    cro: &'a CroManager,
    gpu: zakuro_gpu::state::GpuState,
    map: MapState,
    console: Console,
}

/// same, as it's read back
#[derive(Deserialize)]
struct Saved {
    cpu: zakuro_cpu::Cpu,
    kernel: Kernel,
    services: ServiceState,
    files: Vec<(u32, SavedFile)>,
    cro: CroManager,
    gpu: zakuro_gpu::state::GpuState,
    map: MapState,
    console: Console,
}

/// the system's own, how far it ran and what it's due to do next
#[derive(Serialize, Deserialize)]
struct Console {
    exited: bool,
    broke: bool,
    debug_output: String,
    fatal_errors: Vec<String>,
    lcd_force_black: bool,
    frames: u64,
    boot_clock: u64,
    next_frame_boundary: u64,
    next_audio_frame: u64,
    next_preempt: u64,
    #[serde(with = "arrays")]
    history: [u32; HISTORY_LENGTH],
    history_index: u64,
    interpreted_instructions: u64,
    recompiled_instructions: u64,
    /// what each enhancement overwrote, by name, so turning it off after loading puts that back too
    enhancements: Vec<(String, BTreeMap<u32, Overwrote>)>,
}

/// the ROM images and RomFS layers the title's files read, in the order a state names them by
type Images = (Vec<Arc<zakuro_fs::RomImage>>, Vec<Arc<zakuro_fs::layered::Layered>>);

fn images(system: &System) -> Images {
    let (mut images, mut layers) = (Vec::new(), Vec::new());
    if let Some(title) = &system.title {
        images.push(title.shared_image());
        layers.extend(title.layered.clone());
        if let Some(update) = title.update() {
            images.push(update.title.shared_image());
            layers.extend(update.title.layered.clone());
        }
    }
    images.extend(system.dlc.iter().map(|dlc| dlc.image()));
    (images, layers)
}

/// how much of the start of an image its mark hashes: the headers there carry the hashes of
/// the rest (a card's NCSD and NCCH headers, a CIA's TMD), and hashing a whole dump is too slow.
const IMAGE_MARK_SPAN: usize = 0x1_0000;

/// whether loading a state compares its marks (Check) or loads it whatever its open files read
/// now (Trust: the player chose to, after a FilesChanged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    Check,
    Trust,
}

/// why a state was not loaded. Nothing changed in either case.
#[derive(Debug)]
pub enum LoadError {
    /// its open files now read other game, update, DLC or mod content than when it was saved
    FilesChanged(String),
    /// anything else: not a state, another game or Zakuro, damaged
    Refused(String),
}

/// restore's error, FilesChanged only from the marks; the rest converts from the String errors.
enum Restore {
    FilesChanged(String),
    Refused(String),
}

impl From<String> for Restore {
    fn from(why: String) -> Restore { Restore::Refused(why) }
}

impl From<&str> for Restore {
    fn from(why: &str) -> Restore { Restore::Refused(why.into()) }
}

/// a mark of each image's and layer's content, in the order a state names them by. A saved open
/// file names its image by its place: set up again without a DLC, or with another in its place,
/// the place reads other bytes than were saved, so loading compares the marks first.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Marks {
    images: Vec<[u8; 20]>,
    layers: Vec<[u8; 20]>,
}

impl Marks {
    fn of((images, layers): (&[Arc<zakuro_fs::RomImage>], &[Arc<zakuro_fs::layered::Layered>])) -> Marks {
        Marks { images: images.iter().map(|image| image_mark(image)).collect(), layers: layers.iter().map(|layer| layer_mark(layer)).collect() }
    }

    /// an error naming the first open file that reads an image or layer other than the one it
    /// read when these marks were taken. The same content set up again elsewhere is the same.
    fn check(&self, files: &HashMap<u32, OpenFile>, (images, layers): (&[Arc<zakuro_fs::RomImage>], &[Arc<zakuro_fs::layered::Layered>])) -> Result<(), String> {
        for file in files.values() {
            let (image, layer) = match &file.backing {
                FileBacking::RomImage { image, .. } => (image, None),
                FileBacking::Layered(layer, image) => (image, Some(layer)),
                FileBacking::Host(_) | FileBacking::Memory(_) => continue,
            };
            let place = images.iter().position(|known| Arc::ptr_eq(known, image));
            if place.and_then(|place| self.images.get(place)) != Some(&image_mark(image)) {
                return Err(format!(
                    "it has {} open from a game, update or DLC file other than the one set up now ({})",
                    file.path,
                    image.path().display()
                ));
            }
            if let Some(layer) = layer {
                let place = layers.iter().position(|known| Arc::ptr_eq(known, layer));
                if place.and_then(|place| self.layers.get(place)) != Some(&layer_mark(layer)) {
                    return Err(format!("it has {} open with other mods than are set up now", file.path));
                }
            }
        }
        Ok(())
    }
}

fn image_mark(image: &zakuro_fs::RomImage) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let data = image.data();
    let mut hash = Sha1::new();
    hash.update((data.len() as u64).to_le_bytes());
    hash.update(&data[..data.len().min(IMAGE_MARK_SPAN)]);
    hash.finalize().into()
}

/// a layer's metadata lays out every file it has and its size, the mods' files with them.
fn layer_mark(layer: &zakuro_fs::layered::Layered) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut hash = Sha1::new();
    hash.update(layer.len().to_le_bytes());
    hash.update(layer.metadata());
    hash.finalize().into()
}

impl System {
    /// the console as it is between frames, as a save state
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        let state = self.save_core()?;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(VERSION.len() as u32).to_le_bytes());
        out.extend_from_slice(VERSION.as_bytes());
        out.extend_from_slice(&self.kernel.program_id.to_le_bytes());
        section(&mut out, &state);
        let phys = &self.memory.phys;
        for memory in [&phys.fcram, &phys.vram, &phys.dsp_ram, &phys.axi_wram] {
            section(&mut out, memory);
        }
        let (images, layers) = images(self);
        let marks = postcard::to_allocvec(&Marks::of((&images, &layers))).map_err(|error| format!("the state could not be written, {error}"))?;
        section(&mut out, &marks);
        Ok(out)
    }

    /// everything of a saved state but the four memories (FCRAM, VRAM, DSP RAM, AXI WRAM, which
    /// stay in self.memory.phys, with what the host's GPU drew written back into them), not
    /// compressed. For a caller that keeps the memories its own way (Recall Fate keeps the pages
    /// that changed); load_core takes it back with them.
    pub fn save_core(&mut self) -> Result<Vec<u8>, String> {
        // what the host GPU drew comes down first, so memory holds all of it
        let linear_base = self.kernel.linear_base;
        self.gpu.write_back_all(&mut GuestMemory { memory: &mut self.memory, linear_base, writes: 0 });
        let (images, layers) = images(self);
        let mut files = Vec::with_capacity(self.services.fs.files.len());
        for (&handle, file) in &self.services.fs.files {
            let saved = file.save((&images, &layers)).ok_or_else(|| format!("the open file {} reads from no image of the game's", file.path))?;
            files.push((handle, saved));
        }
        let console = Console {
            exited: self.exited,
            broke: self.broke,
            debug_output: self.debug_output.clone(),
            fatal_errors: self.fatal_errors.clone(),
            lcd_force_black: self.lcd_force_black,
            frames: self.frames,
            boot_clock: self.boot_clock,
            next_frame_boundary: self.next_frame_boundary,
            next_audio_frame: self.next_audio_frame,
            next_preempt: self.next_preempt,
            history: self.history,
            history_index: self.history_index as u64,
            interpreted_instructions: self.interpreted_instructions,
            recompiled_instructions: self.recompiled_instructions,
            enhancements: self
                .cheats
                .iter()
                .filter(|cheat| cheat.builtin && !cheat.overwrote.is_empty())
                .map(|cheat| (cheat.name.clone(), cheat.overwrote.clone()))
                .collect(),
        };
        let saved = SavedRef {
            cpu: &self.cpu,
            kernel: &self.kernel,
            services: &self.services,
            files,
            cro: &self.cro,
            gpu: self.gpu.save_state(),
            map: self.memory.save_map(),
            console,
        };
        postcard::to_allocvec(&saved).map_err(|error| format!("the state could not be written, {error}"))
    }

    /// puts the console back like a save state had it, nothing changes when the state isn't one this game and this Zakuro can take
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.load_state_with(bytes, Files::Check).map_err(|error| match error {
            LoadError::FilesChanged(why) | LoadError::Refused(why) => why,
        })
    }

    /// load_state, telling apart a state whose only problem is that its open files now read
    /// other game, update, DLC or mod content (the player may load it anyway, Files::Trust).
    pub fn load_state_with(&mut self, bytes: &[u8], files: Files) -> Result<(), LoadError> {
        self.read_state(bytes, files).map_err(|error| match error {
            Restore::FilesChanged(why) => LoadError::FilesChanged(why),
            Restore::Refused(why) => LoadError::Refused(why),
        })
    }

    fn read_state(&mut self, bytes: &[u8], files: Files) -> Result<(), Restore> {
        let mut reader = Reader(bytes);
        if reader.take(MAGIC.len())? != MAGIC {
            return Err("it is not a saved state".into());
        }
        let length = reader.u32()? as usize;
        let version = String::from_utf8_lossy(reader.take(length)?).into_owned();
        if version != VERSION {
            return Err(format!("it was saved by Zakuro {version}, and this is {VERSION}").into());
        }
        if reader.u64()? != self.kernel.program_id {
            return Err("it was saved from another game".into());
        }
        let state = reader.section()?;
        let memories = [reader.section()?, reader.section()?, reader.section()?, reader.section()?];
        // a state from before the marks reads its images unchecked, as it always did
        let marks = if reader.0.is_empty() {
            None
        } else {
            Some(postcard::from_bytes::<Marks>(&reader.section()?).map_err(|error| format!("the state could not be read, {error}"))?)
        };
        let marks = match files {
            Files::Check => marks.as_ref(),
            Files::Trust => None,
        };
        self.restore(&state, [&memories[0], &memories[1], &memories[2], &memories[3]], marks)
    }

    /// puts the console back from what save_core gave and the four memories as they were then.
    /// Nothing changes when they do not fit this console.
    pub fn load_core(&mut self, state: &[u8], memories: [&[u8]; 4]) -> Result<(), String> {
        self.restore(state, memories, None).map_err(|error| match error {
            Restore::FilesChanged(why) | Restore::Refused(why) => why,
        })
    }

    /// load_core, and with marks, nothing changes either when the state's open files read
    /// images or layers other than the ones they did.
    fn restore(&mut self, state: &[u8], memories: [&[u8]; 4], marks: Option<&Marks>) -> Result<(), Restore> {
        self.idle_interrupted(true);
        self.spin.forget();
        let saved: Saved = postcard::from_bytes(state).map_err(|error| format!("the state could not be read, {error}"))?;
        let phys = &self.memory.phys;
        let sizes = [phys.fcram.len(), phys.vram.len(), phys.dsp_ram.len(), phys.axi_wram.len()];
        if memories.iter().zip(sizes).any(|(memory, size)| memory.len() != size) {
            return Err("the console's memory is not the size the state has".into());
        }
        let (images, layers) = images(self);
        let mut files = std::collections::HashMap::new();
        for (handle, file) in saved.files {
            let file = file.open((&images, &layers)).ok_or("an open file of the state reads from no image of the game's")?;
            files.insert(handle, file);
        }
        if let Some(marks) = marks {
            marks.check(&files, (&images, &layers)).map_err(Restore::FilesChanged)?;
        }

        // all of it read, the console takes it
        self.states_loaded += 1;
        let phys = &mut self.memory.phys;
        for (memory, store) in memories.iter().zip([&mut phys.fcram, &mut phys.vram, &mut phys.dsp_ram, &mut phys.axi_wram]) {
            store.copy_from_slice(memory);
        }
        self.memory.load_map(saved.map)?;
        self.cpu = saved.cpu;
        self.kernel = saved.kernel;
        let user_dir = std::mem::take(&mut self.services.fs.user_dir);
        self.services = saved.services;
        self.services.fs.user_dir = user_dir;
        self.services.fs.files = files;
        // its saves where this run keeps them, not where the state was saved
        self.services.fs.rebase();
        // the computer's camera on while the state has a camera capturing
        crate::services::cam::capturing(self);
        // and the microphone while it has a title sampling
        crate::services::mic::sampling(self);
        // the recompiled code of the modules goes where the state has them
        if let Some(library) = &mut self.recompiled {
            for module in &self.cro.modules {
                library.place(&module.name, 0, &mut self.memory);
            }
        }
        self.cro = saved.cro;
        if let Some(library) = &mut self.recompiled {
            // the executable's code as the state has it: an enhancement or cheat on when it was
            // saved changed functions there, which the interpreter has to run. its cheats write
            // the same words again and change nothing, so they would never ask for this check
            if library.checks_itself() {
                let started = std::time::Instant::now();
                let stale = library.check(&mut self.memory);
                log::info!("the state's code checked in {:.1} ms, {stale} functions run in the interpreter", started.elapsed().as_secs_f64() * 1000.0);
            }
            for module in &self.cro.modules {
                library.place(&module.name, module.base, &mut self.memory);
            }
        }
        self.gpu.load_state(&saved.gpu)?;
        let console = saved.console;
        self.exited = console.exited;
        self.broke = console.broke;
        self.debug_output = console.debug_output;
        self.fatal_errors = console.fatal_errors;
        self.lcd_force_black = console.lcd_force_black;
        self.frames = console.frames;
        self.boot_clock = console.boot_clock;
        self.next_frame_boundary = console.next_frame_boundary;
        self.next_audio_frame = console.next_audio_frame;
        self.next_preempt = console.next_preempt;
        self.history = console.history;
        self.history_index = console.history_index as usize % HISTORY_LENGTH;
        self.interpreted_instructions = console.interpreted_instructions;
        self.recompiled_instructions = console.recompiled_instructions;
        // an enhancement that's off now but was on when the state was saved puts back what it overwrote at the next frame
        let mut overwrote: std::collections::HashMap<String, BTreeMap<u32, Overwrote>> = console.enhancements.into_iter().collect();
        for cheat in self.cheats.iter_mut().filter(|cheat| cheat.builtin) {
            cheat.overwrote = overwrote.remove(&cheat.name).unwrap_or_default();
        }
        // what was about to be shown, and the pace of the in between pictures, start again
        self.showing = [None, None, None];
        self.pacing = Pacing::default();
        self.prefetch_aborts.clear();
        self.undefined_seen.clear();
        Ok(())
    }
}

/// a part of the file, its length in LZ4 and its bytes in LZ4
fn section(out: &mut Vec<u8>, bytes: &[u8]) {
    let compressed = lz4_flex::compress_prepend_size(bytes);
    out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
    out.extend_from_slice(&compressed);
}

/// reads a state's file from the start on
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        if self.0.len() < length {
            return Err("the state ends early".into());
        }
        let (taken, rest) = self.0.split_at(length);
        self.0 = rest;
        Ok(taken)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn section(&mut self) -> Result<Vec<u8>, String> {
        let length = self.u64()?;
        let compressed = self.take(usize::try_from(length).map_err(|_| "a part of the state is too long")?)?;
        lz4_flex::decompress_size_prepended(compressed).map_err(|error| format!("a part of the state is damaged, {error}"))
    }
}

#[cfg(test)]
mod tests {
    use crate::kernel::sync::ResetType;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;

    /// whatever changes after a state is saved goes back to how it was when it's loaded, registers, memory,
    /// the memory map and the kernel's objects
    #[test]
    fn a_state_puts_everything_back() {
        let (mut system, _) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x2000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0000, b"saved");
        system.cpu.regs[3] = 7;
        let (event, handle) = system.kernel.create_event(ResetType::OneShot, "saved");
        system.frames = 600;

        let state = system.save_state().unwrap();
        system.memory.write_bytes(0x0800_0000, b"after");
        system.memory.unmap(0x0800_1000, 0x1000);
        system.cpu.regs[3] = 9;
        system.kernel.handles.close(&mut system.kernel.objects, handle);
        system.frames = 900;

        system.load_state(&state).unwrap();
        let mut bytes = [0u8; 5];
        system.memory.read_bytes(0x0800_0000, &mut bytes);
        assert_eq!(&bytes, b"saved");
        assert!(system.memory.mapping_at(0x0800_1000).is_some());
        assert_eq!(system.cpu.regs[3], 7);
        assert_eq!(system.kernel.resolve(handle), Some(event));
        assert_eq!(system.frames, 600);
    }

    /// an enhancement on when a state got saved and off when it's loaded in another session puts back what it overwrote
    #[test]
    fn a_state_keeps_what_an_enhancement_overwrote() {
        let (mut system, _) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x1000, Permission::RW, MemoryState::Private);
        system.memory.write_bytes(0x0800_0000, &[1]);
        let mut fps = crate::cheats::Cheat::new("60 FPS", vec!["28000000 00000000".into()], Vec::new());
        fps.builtin = true;
        fps.enabled = true;
        system.cheats = vec![fps];
        crate::cheats::run(&mut system);
        let state = system.save_state().unwrap();

        // Zakuro started again, w/ the enhancement off
        system.cheats[0].enabled = false;
        system.cheats[0].overwrote.clear();
        system.load_state(&state).unwrap();
        let mut byte = [9];
        system.memory.read_bytes(0x0800_0000, &mut byte);
        assert_eq!(byte, [0], "the state has what the enhancement wrote");
        crate::cheats::run(&mut system);
        system.memory.read_bytes(0x0800_0000, &mut byte);
        assert_eq!(byte, [1]);
    }

    /// a state of another game, or not a state at all, gets turned down and nothing changes
    #[test]
    fn a_state_of_another_game_is_turned_down() {
        let (mut system, _) = system_with_thread();
        let state = system.save_state().unwrap();
        system.cpu.regs[0] = 5;
        system.kernel.program_id = 0x0004_0000_0000_1234;
        assert!(system.load_state(&state).is_err());
        assert!(system.load_state(b"nothing").is_err());
        assert_eq!(system.cpu.regs[0], 5);
        assert_eq!(system.states_loaded, 0, "nothing was put in place");
        system.kernel.program_id = system_with_thread().0.kernel.program_id;
        system.load_state(&state).unwrap();
        assert_eq!(system.states_loaded, 1);
    }

    /// a state from before what states hold changed, which says the same version of Zakuro, gets turned down with why
    #[test]
    fn a_state_of_an_older_format_is_turned_down() {
        let (mut system, _) = system_with_thread();
        let state = system.save_state().unwrap();
        let version = env!("CARGO_PKG_VERSION").as_bytes();
        let mut old = super::MAGIC.to_vec();
        old.extend_from_slice(&(version.len() as u32).to_le_bytes());
        old.extend_from_slice(version);
        old.extend_from_slice(&state[super::MAGIC.len() + 4 + super::VERSION.len()..]);
        system.cpu.regs[0] = 5;
        let why = system.load_state(&old).unwrap_err();
        assert!(why.contains("save state format 2"), "{why}");
        assert_eq!((system.cpu.regs[0], system.states_loaded), (5, 0));
    }

    /// loading anyway (Files::Trust) only skips the marks: a state of another game, or not a
    /// state, is still turned down as Refused and nothing changes; a good state loads.
    #[test]
    fn loading_anyway_skips_only_the_marks() {
        use super::{Files, LoadError};
        let (mut system, _) = system_with_thread();
        system.cpu.regs[2] = 4;
        let state = system.save_state().unwrap();
        system.cpu.regs[2] = 6;
        system.load_state_with(&state, Files::Trust).unwrap();
        assert_eq!(system.cpu.regs[2], 4);
        assert!(matches!(system.load_state_with(b"nothing", Files::Trust), Err(LoadError::Refused(_))));
        system.kernel.program_id = 0x0004_0000_0000_1234;
        system.cpu.regs[2] = 6;
        assert!(matches!(system.load_state_with(&state, Files::Trust), Err(LoadError::Refused(_))));
        assert_eq!(system.cpu.regs[2], 6);
    }

    /// a state from before the marks, which ends at the memories, still loads.
    #[test]
    fn a_state_without_marks_still_loads() {
        let (mut system, _) = system_with_thread();
        system.cpu.regs[3] = 7;
        let state = system.save_state().unwrap();
        let mut marks = Vec::new();
        super::section(&mut marks, &postcard::to_allocvec(&super::Marks { images: Vec::new(), layers: Vec::new() }).unwrap());
        let old = state.strip_suffix(&marks[..]).expect("a state ends with its marks");
        system.cpu.regs[3] = 9;
        system.load_state(old).unwrap();
        assert_eq!(system.cpu.regs[3], 7);
    }

    /// a state with a file open on an image, loaded where another image is in that place (set up
    /// again with other DLC), is turned down; the same image set up elsewhere is not.
    #[test]
    fn a_state_reading_an_image_that_changed_is_turned_down() {
        use std::sync::Arc;
        use crate::services::fs::{FileBacking, OpenFile};
        let dir = std::env::temp_dir().join(format!("zakuro-state-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            Arc::new(zakuro_fs::RomImage::open(dir.join(name)).unwrap())
        };
        let (dlc, moved, other) = (image("dlc.cia", b"the DLC"), image("moved.cia", b"the DLC"), image("other.cia", b"other DLC"));
        let saved = super::Marks::of((&[dlc.clone()], &[]));
        let open = |image: &Arc<zakuro_fs::RomImage>| {
            let file = OpenFile { path: "dlc:/0".into(), backing: FileBacking::RomImage { image: image.clone(), offset: 0, size: 4 } };
            std::collections::HashMap::from([(1, file)])
        };
        saved.check(&open(&moved), (&[moved.clone()], &[])).unwrap();
        let error = saved.check(&open(&other), (&[other.clone()], &[])).unwrap_err();
        assert!(error.contains("dlc:/0"), "{error}");
        // nothing open on an image, nothing to check
        saved.check(&std::collections::HashMap::new(), (&[], &[])).unwrap();
        drop((dlc, moved, other));
        let _ = std::fs::remove_dir_all(dir);
    }
}

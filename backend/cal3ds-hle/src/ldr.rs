// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ldr_ro. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-ldr-ro`: ldr:ro CRO/CRS dynamic module loader and linker.
//!
//! `ldr:ro`: loads and links CRO modules. The format and the linker are in `ldr/cro.rs`.
//!
//! While a module is loaded it is seen at its place in the program image, and the buffer it came in is locked. Both are
//! the same memory.

mod cro;
#[cfg(test)]
mod testing;

use cal3ds_api::regions::{PAGE_MASK, PROCESS_IMAGE_VADDR, PROCESS_IMAGE_VADDR_END};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError,
    StateReader, StateWriter, VAddr, code_of,
};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_HANDLE;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, Target};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::process::{Process, VmaState, perm};
use cro::{HEADER_SIZE, Linker, Placement};
use std::collections::BTreeMap;

const fn error(description: u32, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
    ResultCode::new(description, ErrorModule::RO, summary, level)
}
/// 0xD9612FF9
const ALREADY_INITIALIZED: ResultCode =
    error(ErrorDescription::AlreadyInitialized as u32, ErrorSummary::Internal, ErrorLevel::Permanent);
/// 0xD9612FF8
const NOT_INITIALIZED: ResultCode =
    error(ErrorDescription::NotInitialized as u32, ErrorSummary::Internal, ErrorLevel::Permanent);
/// 0xE0E12C1F
const TOO_SMALL: ResultCode = error(31, ErrorSummary::InvalidArgument, ErrorLevel::Usage);
/// 0xD9012FF1
const MISALIGNED_ADDRESS: ResultCode =
    error(ErrorDescription::MisalignedAddress as u32, ErrorSummary::WrongArgument, ErrorLevel::Permanent);
/// 0xD9012FF2
const MISALIGNED_SIZE: ResultCode =
    error(ErrorDescription::MisalignedSize as u32, ErrorSummary::WrongArgument, ErrorLevel::Permanent);
/// 0xE1612C0F
const ILLEGAL_ADDRESS: ResultCode = error(15, ErrorSummary::Internal, ErrorLevel::Usage);
/// 0xE1612C1D
const NOT_ZERO: ResultCode = error(29, ErrorSummary::Internal, ErrorLevel::Usage);
/// 0xD8A12C08
const INVALID_MEMORY_STATE: ResultCode = error(8, ErrorSummary::InvalidState, ErrorLevel::Permanent);
/// 0xD8A12C0D
const NOT_LOADED: ResultCode = error(13, ErrorSummary::InvalidState, ErrorLevel::Permanent);

#[derive(Default)]
pub struct Ldr {
    /// By session, where the static module (CRS) is that it was initialized with.
    static_modules: BTreeMap<ObjId, VAddr>,
}
impl Module for Ldr {
    const NAME: &'static str = "LDR";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "ldr:ro", kind: PortKind::Service, max_sessions: 2, commands: LDR_RO }];

    fn create(_: &mut Machine) -> Self {
        Self::default()
    }
    fn closed(&mut self, _: &mut Machine, _: Target, session: ObjId) {
        self.static_modules.remove(&session);
    }
}
impl State for Ldr {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"LDR ", 1, |w| {
            w.pod(&(self.static_modules.len() as u32));
            for (session, crs) in &self.static_modules {
                w.pod(session);
                w.pod(crs);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.static_modules = r.section(*b"LDR ", |r, version| match version {
            1 => (0..r.pod::<u32>()?).map(|_| Ok((r.pod()?, r.pod()?))).collect(),
            found => Err(StateError::Version { found, want: 1 }),
        })?;
        Ok(())
    }
}

static LDR_RO: &[Command<Ldr>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Ldr::initialize) },
    Command { id: 0x0002, name: "LoadCRR", run: Some(Ldr::load_crr) },
    Command { id: 0x0003, name: "UnloadCRR", run: Some(Ldr::unload_crr) },
    Command { id: 0x0004, name: "LoadCRO", run: Some(Ldr::load_cro) },
    Command { id: 0x0005, name: "UnloadCRO", run: Some(Ldr::unload_cro) },
    Command { id: 0x0006, name: "LinkCRO", run: Some(Ldr::link_cro) },
    Command { id: 0x0007, name: "UnlinkCRO", run: Some(Ldr::unlink_cro) },
    Command { id: 0x0008, name: "Shutdown", run: Some(Ldr::shutdown) },
    Command { id: 0x0009, name: "LoadCRO_New", run: Some(Ldr::load_cro_new) },
];

/// `buffer` holds a module of `size` bytes that is to be seen at `address`.
#[derive(Clone, Copy)]
struct Image {
    process: ObjId,
    buffer: VAddr,
    address: VAddr,
    size: u32,
}
impl Image {
    fn check(&self, m: &Machine) -> KResult {
        let Self { buffer, address, size, .. } = *self;
        let refuse = |code, why: &str| {
            log::error!(target: "Service.LDR", "Module of {size:#X} bytes in {buffer:?} for {address:?}: {why}");
            Err(code)
        };
        if size < HEADER_SIZE {
            refuse(TOO_SMALL, "too small")
        } else if buffer.0 & PAGE_MASK != 0 {
            refuse(MISALIGNED_ADDRESS, "original address is not aligned")
        } else if address.0 & PAGE_MASK != 0 {
            refuse(MISALIGNED_ADDRESS, "mapping address is not aligned")
        } else if size & PAGE_MASK != 0 {
            refuse(MISALIGNED_SIZE, "size is not aligned")
        } else if !self.is_plain_memory(m)? {
            refuse(INVALID_MEMORY_STATE, "original buffer is in invalid state")
        } else if address.0 < PROCESS_IMAGE_VADDR || address.offset(size).0 > PROCESS_IMAGE_VADDR_END {
            refuse(ILLEGAL_ADDRESS, "mapping address is not in the process image region")
        } else {
            Ok(())
        }
    }
    /// Whether the program itself has all of the buffer, to be read and written.
    fn is_plain_memory(&self, m: &Machine) -> KResult<bool> {
        let vm = &m.kernel.get::<Process>(self.process).ok_or(INVALID_HANDLE)?.vm;
        let end = self.buffer.offset(self.size);
        let mut at = self.buffer;
        while let Some(area) = vm.find(at) {
            if (area.permissions, area.state) != (perm::READ | perm::WRITE, VmaState::Private) {
                return Ok(false);
            }
            at = area.base.offset(area.size);
            if at >= end {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn map(&self, m: &mut Machine) -> KResult {
        m.kernel.map_alias(self.process, self.address, self.buffer, self.size, perm::READ, true)
    }
    /// The program gets everything from `keep` bytes on back.
    fn unmap_from(&self, m: &mut Machine, keep: u32) -> KResult {
        let (address, buffer) = (self.address.offset(keep), self.buffer.offset(keep));
        let size = self.size.wrapping_sub(keep);
        m.kernel.unmap_alias(self.process, address, buffer, size, perm::READ | perm::WRITE, true)
    }
}

fn linker(m: &Machine, process: ObjId) -> KResult<Linker> {
    Ok(Linker::new(m.kernel.get::<Process>(process).ok_or(INVALID_HANDLE)?.vm.space.clone()))
}
/// Tells the processor of code that relocations changed, and of all of `module`.
fn note_code_changes(m: &mut Machine, linker: &Linker, module: (VAddr, u32)) {
    m.kernel.code_changes.extend(linker.take_changed(module));
    if module.1 != 0 {
        m.kernel.code_changes.push(module);
    }
}
/// The C++ ends the program without a process.
fn id_of(process: Option<KRef>) -> KResult<ObjId> {
    process.map(|process| process.id()).ok_or(INVALID_HANDLE)
}

// Handlers of the tables above.
// TODO of the C++: the console refuses a wrong descriptor for the process with 0xD9001830.
impl Ldr {
    fn static_module(&self, r: &Request) -> KResult<VAddr> {
        self.static_modules.get(&r.session).copied().ok_or_else(|| {
            log::error!(target: "Service.LDR", "Not initialized");
            NOT_INITIALIZED
        })
    }

    /// Maps the static module of the program, which stands for the program itself.
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [buffer, size, address] = args.raw::<[u32; 3]>()?;
        let process = args.object()?;
        log::debug!(target: "Service.LDR", "Initialize buffer={buffer:#010X}, address={address:#010X}, size={size:#X}");
        if self.static_modules.contains_key(&r.session) {
            log::error!(target: "Service.LDR", "Already initialized");
            return Err(ALREADY_INITIALIZED);
        }
        let image = Image { process: id_of(process)?, buffer: VAddr(buffer), address: VAddr(address), size };
        image.check(m)?;
        image.map(m)?;
        let linker = linker(m, image.process)?;
        let crs = linker.module(image.address);
        crs.init_lists();
        // It stays mapped if this fails, as in the C++.
        let result = crs.rebase(size, None);
        note_code_changes(m, &linker, (image.address, 0));
        result?;
        self.static_modules.insert(r.session, image.address);
        r.reply_ok();
        Ok(())
    }
    /// The hashes of modules are not checked, so nothing is done with the list of them.
    fn load_crr(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [buffer, size] = r.args().raw::<[u32; 2]>()?;
        log::warn!(target: "Service.LDR", "(STUBBED) LoadCRR buffer={buffer:#010X}, size={size:#X}");
        r.reply_ok();
        Ok(())
    }
    fn unload_crr(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let buffer = r.args().raw::<u32>()?;
        log::warn!(target: "Service.LDR", "(STUBBED) UnloadCRR buffer={buffer:#010X}");
        r.reply_ok();
        Ok(())
    }
    fn load_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.load_as(m, r, false)
    }
    fn load_cro_new(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.load_as(m, r, true)
    }
    /// The reply has a second word even if this fails.
    fn load_as(&mut self, m: &mut Machine, r: &mut Request, data_in_file: bool) -> KResult {
        let result = self.load_module(m, r, data_in_file);
        r.reply(code_of(&result), 2, 0).raw(result.unwrap_or(0));
        Ok(())
    }
    /// Returns how much of the module stays mapped.
    fn load_module(&self, m: &mut Machine, r: &mut Request, data_in_file: bool) -> KResult<u32> {
        let mut args = r.args();
        let [buffer, address, size, data, zero, data_size, bss, bss_size] = args.raw::<[u32; 8]>()?;
        let auto_link = args.flag()?;
        let [fix_level, crr] = args.raw::<[u32; 2]>()?;
        let process = args.object()?;
        log::debug!(
            target: "Service.LDR",
            "LoadCRO ({}) buffer={buffer:#010X}, address={address:#010X}, size={size:#X}, data={data:#010X}, \
             zero={zero}, data_size={data_size:#X}, bss={bss:#010X}, bss_size={bss_size:#X}, auto_link={auto_link}, \
             fix_level={fix_level}, crr={crr:#010X}",
            if data_in_file { "new" } else { "old" }
        );
        let crs = self.static_module(r)?;
        let image = Image { process: id_of(process)?, buffer: VAddr(buffer), address: VAddr(address), size };
        image.check(m)?;
        if zero != 0 {
            log::error!(target: "Service.LDR", "Zero is not zero {zero}");
            return Err(NOT_ZERO);
        }
        image.map(m)?;

        let linker = linker(m, image.process)?;
        let placement = Placement { crs, data, data_size, bss, bss_size };
        let result = link_new(m, &linker, &image, &placement, data_in_file, auto_link, fix_level);
        if result.is_err() {
            // Fails if part of it is unmapped already, as in the C++. The first error is the one to tell.
            let _ = image.unmap_from(m, 0);
        }
        note_code_changes(m, &linker, (image.address, size));
        result
    }
    fn unload_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [address, zero, buffer] = args.raw::<[u32; 3]>()?;
        let process = args.object()?;
        log::debug!(target: "Service.LDR", "UnloadCRO address={address:#010X}, zero={zero}, buffer={buffer:#010X}");
        let crs = self.static_module(r)?;
        let (process, linker) = open_loaded(m, address, process)?;
        let cro = linker.module(VAddr(address));
        log::info!(target: "Service.LDR", "Unloading CRO \"{}\"", cro.name());

        let size = cro.fixed_size();
        cro.unregister(crs);
        let mut result = cro.unlink(crs);
        if result.is_ok() && !cro.is_fixed() {
            // As it was before it was loaded, so that it can be loaded again.
            result = cro.clear_relocations();
        }
        if result.is_ok() {
            cro.unrebase(false);
            let image = Image { process, buffer: VAddr(buffer), address: VAddr(address), size };
            result = image.unmap_from(m, 0);
        }
        note_code_changes(m, &linker, (VAddr(address), size));
        if let Err(code) = result {
            log::error!(target: "Service.LDR", "Error unloading CRO: {code:?}");
        }
        r.reply(code_of(&result), 1, 0);
        Ok(())
    }
    fn link_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.relink(m, r, "Linking", |cro, crs| cro.link(crs, false))
    }
    fn unlink_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.relink(m, r, "Unlinking", |cro, crs| cro.unlink(crs))
    }
    fn relink(
        &self,
        m: &mut Machine,
        r: &mut Request,
        what: &str,
        change: impl Fn(cro::Module<'_>, VAddr) -> KResult,
    ) -> KResult {
        let mut args = r.args();
        let address = args.raw::<u32>()?;
        let process = args.object()?;
        let crs = self.static_module(r)?;
        let (_, linker) = open_loaded(m, address, process)?;
        let cro = linker.module(VAddr(address));
        log::info!(target: "Service.LDR", "{what} CRO \"{}\" at {address:#010X}", cro.name());
        let result = change(cro, crs);
        note_code_changes(m, &linker, (VAddr(address), 0));
        result?;
        r.reply_ok();
        Ok(())
    }
    /// Modules that are still loaded stay as they are.
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let buffer = args.raw::<u32>()?;
        let process = args.object()?;
        log::debug!(target: "Service.LDR", "Shutdown buffer={buffer:#010X}");
        let address = self.static_module(r)?;
        let process = id_of(process)?;
        let linker = linker(m, process)?;
        let crs = linker.module(address);
        crs.unrebase(true);
        let image = Image { process, buffer: VAddr(buffer), address, size: crs.file_size() };
        let result = image.unmap_from(m, 0);
        self.static_modules.remove(&r.session);
        if let Err(code) = result {
            log::error!(target: "Service.LDR", "Error unmapping CRS: {code:?}");
        }
        r.reply(code_of(&result), 1, 0);
        Ok(())
    }
}

/// What is left to do with a module once it is mapped.
fn link_new(
    m: &mut Machine,
    linker: &Linker,
    image: &Image,
    placement: &Placement,
    data_in_file: bool,
    auto_link: bool,
    fix_level: u32,
) -> KResult<u32> {
    let cro = linker.module(image.address);
    // TODO of the C++: check its hash.
    cro.rebase(image.size, Some(placement))?;
    cro.link(placement.crs, data_in_file)?;
    cro.register(placement.crs, auto_link);
    let kept = cro.fix(fix_level);
    if kept != image.size {
        image.unmap_from(m, kept)?;
    }
    if let Some((start, size)) = cro.code_pages().filter(|(start, _)| !start.is_null()) {
        let process = m.kernel.get_mut::<Process>(image.process).ok_or(INVALID_HANDLE)?;
        process.vm.reprotect(start, size, perm::READ | perm::EXECUTE)?;
    }
    log::info!(
        target: "Service.LDR",
        "CRO \"{}\" loaded at {:?}, fixed_end={:?}",
        cro.name(),
        image.address,
        image.address.offset(kept)
    );
    Ok(kept)
}

/// The checks of the commands for a module that is loaded.
fn open_loaded(m: &Machine, address: u32, process: Option<KRef>) -> KResult<(ObjId, Linker)> {
    if address & PAGE_MASK != 0 {
        log::error!(target: "Service.LDR", "CRO address {address:#010X} is not aligned");
        return Err(MISALIGNED_ADDRESS);
    }
    let process = id_of(process)?;
    let linker = linker(m, process)?;
    if !linker.module(VAddr(address)).is_loaded() {
        log::error!(target: "Service.LDR", "Invalid or not loaded CRO at {address:#010X}");
        return Err(NOT_LOADED);
    }
    Ok((process, linker))
}

#[cfg(test)]
mod tests {
    use super::testing::{
        ABSOLUTE, BSS_SEGMENT, CODE_SEGMENT, DATA_SEGMENT, Image as File, Imports, RELATIVE, RODATA_SEGMENT, tag,
    };
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::StateMode;
    use cal3ds_api::regions::PAGE_SIZE;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{copy_handles, header};
    use cal3ds_kernel::process::Vma;

    const RW: u32 = perm::READ | perm::WRITE;
    /// Memory of the program: the words of the static module that others change, then what modules get for their data.
    const STATIC_WORDS: u32 = 0x0800_0000;
    const DATA: u32 = 0x0800_1000;
    const BSS: u32 = 0x0800_2000;
    const BUFFERS: u32 = 0x0810_0000;
    /// Where modules are seen.
    const CRS: u32 = 0x0020_0000;
    const LIBRARY: u32 = 0x0030_0000;
    const GAME: u32 = 0x0040_0000;

    struct Loader {
        rig: Rig,
        session: KRef,
        process: u32,
    }
    impl Loader {
        fn new() -> Self {
            let mut rig = Rig::new();
            install::<Ldr>(&mut rig.m);
            rig.m.kernel.heap_allocate(rig.process, VAddr(BUFFERS), 0x4_0000, RW, VmaState::Private, false).unwrap();
            let session = rig.connect("ldr:ro").unwrap();
            let process = rig.m.kernel.strong(rig.process).unwrap();
            let process = rig.give(&process);
            Self { rig, session, process }
        }
        /// Result and second word.
        fn call(&mut self, id: u16, args: &[u32]) -> (u32, u32) {
            let mut command = vec![header(id, args.len() as u32, 2)];
            command.extend(args);
            command.extend([copy_handles(1), self.process]);
            let reply = self.rig.call(&self.session, &command);
            let has_value = matches!(id, 4 | 9);
            assert_eq!(reply[0], header(id, 1 + u32::from(has_value), 0));
            (reply[1], if has_value { reply[2] } else { 0 })
        }
        fn put(&mut self, buffer: u32, file: &[u8]) -> u32 {
            self.rig.space().write_block(VAddr(buffer), file);
            file.len() as u32
        }
        fn initialize(&mut self) {
            let size = self.put(BUFFERS, &static_module().build());
            assert_eq!(self.call(1, &[BUFFERS, size, CRS]), (0, 0));
        }
        fn load(&mut self, id: u16, buffer: u32, address: u32, file: &[u8], auto_link: u32, fix: u32) -> (u32, u32) {
            let size = self.put(buffer, file);
            // Of the flag only the low byte counts.
            self.call(id, &[buffer, address, size, DATA, 0, 0x100, BSS, 0x100, auto_link | 0x100, fix, 0])
        }
        fn word(&self, address: u32) -> u32 {
            self.rig.space().read(VAddr(address))
        }
        fn area(&self, address: u32) -> Vma {
            *self.rig.m.kernel.get::<Process>(self.rig.process).unwrap().vm.find(VAddr(address)).unwrap()
        }
        fn kind(&self, address: u32) -> (VmaState, u32) {
            let area = self.area(address);
            (area.state, area.permissions)
        }
    }

    fn static_module() -> File {
        File {
            name: "|static|".into(),
            placed: Some([(0x10_0000, 0x1000), (STATIC_WORDS, 0x40), (STATIC_WORDS + 0x40, 0x40), (0, 0)]),
            exports: vec![("nnroAeabiAtexit_".into(), tag(0, 0x10)), ("malloc".into(), tag(0, 0x20))],
            // The program has a call that only a module can answer.
            named_imports: vec![("start".into(), vec![(tag(1, 0), ABSOLUTE, 0)])],
            on_unresolved: tag(0, 0x30),
            ..File::default()
        }
    }
    fn library() -> File {
        File {
            name: "library".into(),
            code: vec![0; 0x400],
            rodata: vec![7; 4],
            data: vec![0; 4],
            bss: 0x20,
            on_unresolved: tag(CODE_SEGMENT, 0x3C),
            exports: vec![("start".into(), tag(CODE_SEGMENT, 0x100)), ("sin".into(), tag(CODE_SEGMENT, 0x104))],
            indexed_exports: vec![tag(CODE_SEGMENT, 0x200), tag(DATA_SEGMENT, 4)],
            named_imports: vec![
                ("__aeabi_atexit".into(), vec![(tag(CODE_SEGMENT, 0), ABSOLUTE, 0)]),
                ("malloc".into(), vec![(tag(CODE_SEGMENT, 4), RELATIVE, 8)]),
            ],
            internal: vec![
                (tag(CODE_SEGMENT, 8), ABSOLUTE, BSS_SEGMENT as u8, 0x10),
                (tag(DATA_SEGMENT, 0), ABSOLUTE, RODATA_SEGMENT as u8, 4),
                (tag(DATA_SEGMENT, 8), RELATIVE, CODE_SEGMENT as u8, 0),
            ],
            static_anonymous: vec![(tag(CODE_SEGMENT, 0x300), vec![(tag(RODATA_SEGMENT, 8), ABSOLUTE, 1)])],
            ..File::default()
        }
    }
    fn game() -> File {
        File {
            name: "game".into(),
            code: vec![0; 0x10],
            data: vec![0; 4],
            on_unresolved: tag(CODE_SEGMENT, 0x3C),
            named_imports: vec![
                ("sin".into(), vec![(tag(CODE_SEGMENT, 0), ABSOLUTE, 0), (tag(DATA_SEGMENT, 0), ABSOLUTE, 0)]),
                ("nowhere".into(), vec![(tag(CODE_SEGMENT, 4), ABSOLUTE, 0)]),
            ],
            imports: vec![Imports {
                module: "library".into(),
                indexed: vec![(1, vec![(tag(CODE_SEGMENT, 8), ABSOLUTE, 0)])],
                anonymous: vec![(tag(BSS_SEGMENT, 0x1C), vec![(tag(CODE_SEGMENT, 12), ABSOLUTE, 0)])],
            }],
            ..File::default()
        }
    }
    /// Where the data segment is in a file.
    fn data_offset(file: &[u8]) -> u32 {
        u32::from_le_bytes(file[0xB8..0xBC].try_into().unwrap())
    }

    #[test]
    fn error_codes() {
        let codes = [
            ALREADY_INITIALIZED,
            NOT_INITIALIZED,
            TOO_SMALL,
            MISALIGNED_ADDRESS,
            MISALIGNED_SIZE,
            ILLEGAL_ADDRESS,
            INVALID_MEMORY_STATE,
            NOT_LOADED,
        ];
        #[rustfmt::skip]
        let want = [
            0xD961_2FF9, 0xD961_2FF8, 0xE0E1_2C1F, 0xD901_2FF1, 0xD901_2FF2, 0xE161_2C0F, 0xD8A1_2C08, 0xD8A1_2C0D,
        ];
        assert_eq!(codes.map(|code| code.0), want);
    }

    #[test]
    fn refuses_bad_buffers() {
        let mut loader = Loader::new();
        let (end, stack) = (PROCESS_IMAGE_VADDR_END, 0x0FFF_F000);
        let cases = [
            (BUFFERS, 0x100, CRS, TOO_SMALL),
            (BUFFERS + 4, 0x1000, CRS, MISALIGNED_ADDRESS),
            (BUFFERS, 0x1000, CRS + 0x80, MISALIGNED_ADDRESS),
            (BUFFERS, 0x1004, CRS, MISALIGNED_SIZE),
            // Nothing there, code, and a buffer that goes on behind its memory.
            (0x0900_0000, 0x1000, CRS, INVALID_MEMORY_STATE),
            (0x0010_0000, 0x1000, CRS, INVALID_MEMORY_STATE),
            (BUFFERS + 0x3_F000, 0x2000, CRS, INVALID_MEMORY_STATE),
            (BUFFERS, 0x1000, 0x000F_F000, ILLEGAL_ADDRESS),
            (BUFFERS, 0x2000, end - 0x1000, ILLEGAL_ADDRESS),
            // Above the end of the address space.
            (0xFFFF_F000, 0x1000, CRS, INVALID_MEMORY_STATE),
        ];
        assert_ne!(loader.kind(stack).0, VmaState::Private);
        for (buffer, size, address, want) in cases {
            assert_eq!(loader.call(1, &[buffer, size, address]).0, want.0, "{buffer:#X} {size:#X} {address:#X}");
        }
        for id in [4, 9] {
            let args = [BUFFERS, LIBRARY, 0x1000, 0, 0, 0, 0, 0, 1, 0, 0];
            assert_eq!(loader.call(id, &args), (NOT_INITIALIZED.0, 0));
        }
        assert_eq!(loader.call(5, &[LIBRARY, 0, BUFFERS]).0, NOT_INITIALIZED.0);
        for id in [6, 7, 8] {
            assert_eq!(loader.call(id, &[LIBRARY]).0, NOT_INITIALIZED.0);
        }

        loader.initialize();
        assert_eq!(loader.call(1, &[BUFFERS, 0x1000, CRS]).0, ALREADY_INITIALIZED.0);
        for (buffer, size, address, want) in cases {
            let args = [buffer, address, size, 0, 0, 0, 0, 0, 1, 0, 0];
            // The first buffer belongs to the static module now.
            let args = args.map(|arg| if arg == BUFFERS { BUFFERS + 0x1_0000 } else { arg });
            assert_eq!(loader.call(4, &args), (want.0, 0), "{buffer:#X} {size:#X} {address:#X}");
        }
        let args = [BUFFERS, LIBRARY, 0x1000, 0, 0, 0, 0, 0, 1, 0, 0];
        assert_eq!(loader.call(4, &args), (INVALID_MEMORY_STATE.0, 0), "locked");
        let args = [BUFFERS + 0x1_0000, LIBRARY, 0x1000, 0, 1, 0, 0, 0, 1, 0, 0];
        assert_eq!(loader.call(4, &args), (0xE161_2C1D, 0), "the zero is not one");
        assert_eq!(loader.call(5, &[LIBRARY + 4, 0, BUFFERS]).0, MISALIGNED_ADDRESS.0);
        assert_eq!(loader.call(5, &[LIBRARY, 0, BUFFERS]).0, NOT_LOADED.0);
        for id in [6, 7] {
            assert_eq!(loader.call(id, &[LIBRARY + 4]).0, MISALIGNED_ADDRESS.0);
            assert_eq!(loader.call(id, &[LIBRARY]).0, NOT_LOADED.0);
        }
        // Not a module. The program has its buffer back.
        assert_eq!(loader.load(4, BUFFERS + 0x1_0000, LIBRARY, &[0; 0x1000], 1, 0), (0xD901_2C11, 0));
        assert_eq!(loader.kind(BUFFERS + 0x1_0000), (VmaState::Private, RW));
        assert_eq!(loader.kind(LIBRARY).0, VmaState::Free);
        // Without a process.
        let reply = loader.rig.call(&loader.session, &[header(6, 1, 2), LIBRARY, copy_handles(1), 0]);
        assert_eq!(reply[..2], [header(6, 1, 0), INVALID_HANDLE.0]);
        // Both are stubs.
        assert_eq!((loader.call(2, &[0, 0]).0, loader.call(3, &[0]).0), (0, 0));
    }

    #[test]
    fn loads_links_and_unloads() {
        let mut loader = Loader::new();
        loader.initialize();
        assert_eq!(loader.kind(BUFFERS), (VmaState::Locked, perm::NONE));
        assert_eq!(loader.kind(CRS), (VmaState::AliasCode, perm::READ));
        assert_eq!(loader.word(STATIC_WORDS), 0x10_0030, "nobody has it yet");

        // The game comes before the library that it needs.
        let (game_buffer, library_buffer) = (BUFFERS + 0x1_0000, BUFFERS + 0x2_0000);
        let game = game().build();
        assert_eq!(loader.load(4, game_buffer, GAME, &game, 1, 0), (0, 0x1000));
        assert_eq!([0, 4, 8, 12].map(|at| loader.word(GAME + 0x180 + at)), [GAME + 0x1BC; 4], "unresolved");

        loader.rig.m.kernel.code_changes.clear();
        let file = library().build();
        let (result, size) = loader.load(4, library_buffer, LIBRARY, &file, 1, 1);
        assert_eq!((result, size, file.len()), (0, 0x2000, 0x2000));
        let code = LIBRARY + 0x180;
        assert_eq!(loader.word(code), 0x10_0010, "__aeabi_atexit");
        assert_eq!(loader.word(code + 4), 0x10_0028_u32.wrapping_sub(code + 4), "malloc");
        assert_eq!(loader.word(code + 8), BSS + 0x10);
        let data = LIBRARY + data_offset(&file);
        assert_eq!(loader.word(data), code + 0x1004, "read-only data");
        assert_eq!(loader.word(data + 8), code.wrapping_sub(DATA + 8), "relative to where it will be");
        // What others need of it.
        assert_eq!(loader.word(STATIC_WORDS), code + 0x100);
        assert_eq!(loader.word(STATIC_WORDS + 8), code + 0x301, "of the static module");
        let game_code = [0, 4, 8, 12].map(|at| loader.word(GAME + 0x180 + at));
        assert_eq!(game_code, [code + 0x104, GAME + 0x1BC, DATA + 4, BSS + 0x1C]);
        // The buffer is the same memory.
        assert_eq!(loader.word(library_buffer + 0x184), loader.word(code + 4));
        assert_eq!(loader.kind(library_buffer), (VmaState::Locked, perm::NONE));
        assert_eq!(loader.kind(LIBRARY), (VmaState::AliasCode, perm::READ | perm::EXECUTE));
        let changes = &loader.rig.m.kernel.code_changes;
        assert!(changes.contains(&(VAddr(LIBRARY), 0x2000)), "{changes:X?}");
        assert!(changes.contains(&(VAddr(GAME + 0x180), 32)), "{changes:X?}");
        assert!(changes.iter().all(|&(at, size)| at.0 == LIBRARY || size <= 64), "{changes:X?}");

        // Once more by hand, and back.
        assert_eq!(loader.call(7, &[LIBRARY]).0, 0);
        assert_eq!(loader.word(code + 4), (code + 0x3C + 8).wrapping_sub(code + 4));
        assert_eq!(loader.word(GAME + 0x180), GAME + 0x1BC);
        assert_eq!(loader.call(6, &[LIBRARY]).0, 0);
        assert_eq!(loader.word(code + 4), 0x10_0028_u32.wrapping_sub(code + 4));
        assert_eq!(loader.word(GAME + 0x180), code + 0x104);

        assert_eq!(loader.call(5, &[LIBRARY, 0, library_buffer]).0, 0);
        assert_eq!([0, 4, 8, 12].map(|at| loader.word(GAME + 0x180 + at)), [GAME + 0x1BC; 4], "unresolved again");
        assert_eq!(loader.word(STATIC_WORDS), 0x10_0030);
        assert_eq!(loader.kind(LIBRARY).0, VmaState::Free);
        assert_eq!(loader.kind(library_buffer), (VmaState::Private, RW));
        // At another place.
        assert_eq!(loader.load(4, library_buffer, LIBRARY + 0x5000, &file, 1, 2), (0, 0x2000));
        assert_eq!(loader.word(GAME + 0x180), code + 0x5104);

        // A module that is not linked automatically is not seen by others.
        assert_eq!(loader.call(5, &[LIBRARY + 0x5000, 0, library_buffer]).0, 0);
        assert_eq!(loader.load(4, library_buffer, LIBRARY, &file, 0, 0), (0, 0x2000));
        assert_eq!(loader.word(code), 0x10_0010);
        assert_eq!(loader.word(CRS + 0x88), GAME, "the first of the one list");
        assert_eq!(loader.word(CRS + 0x8C), LIBRARY, "the first of the other");
        // Without being fixed it is what it was, but for the segment that the program placed.
        assert_eq!(loader.call(5, &[LIBRARY, 0, library_buffer]).0, 0);
        let mut left = vec![0; file.len()];
        loader.rig.space().read_block(VAddr(library_buffer), &mut left);
        let changed: Vec<usize> = (0..file.len() / 4).filter(|at| left[at * 4..][..4] != file[at * 4..][..4]).collect();
        let segments = u32::from_le_bytes(file[0xC8..0xCC].try_into().unwrap()) as usize;
        // Data that was relocated stays: it is not looked for in the file. So does the mark of the static relocation.
        let data = data_offset(&file) as usize;
        assert_eq!(changed, [(segments + 24) / 4, data / 4 - 2, data / 4, data / 4 + 2]);

        assert_eq!(loader.call(5, &[GAME, 0, game_buffer]).0, 0);
        assert_eq!(loader.call(8, &[BUFFERS]).0, 0);
        assert_eq!(loader.kind(BUFFERS), (VmaState::Private, RW));
        assert_eq!(loader.kind(CRS).0, VmaState::Free);
        assert_eq!(loader.call(8, &[BUFFERS]).0, NOT_INITIALIZED.0);
        loader.initialize();
    }

    /// `LoadCRO` puts imports of the data segment where it will be, from where they are lost when the program copies
    /// the segment there. `LoadCRO_New` puts them into the file.
    #[test]
    fn the_new_command_links_data_in_the_file() {
        let file = game().build();
        for id in [4, 9] {
            let mut loader = Loader::new();
            loader.initialize();
            assert_eq!(loader.load(4, BUFFERS + 0x2_0000, LIBRARY, &library().build(), 1, 0).0, 0);
            loader.rig.space().write(VAddr(DATA), 0u32);
            assert_eq!(loader.load(id, BUFFERS + 0x1_0000, GAME, &file, 1, 0).0, 0);
            let sin = LIBRARY + 0x180 + 0x104;
            // The unresolved value is written at the later place in both.
            let placed = if id == 9 { GAME + 0x1BC } else { sin };
            let in_file = if id == 9 { sin } else { 0 };
            assert_eq!([loader.word(DATA), loader.word(GAME + data_offset(&file))], [placed, in_file], "{id}");
            assert_eq!(loader.word(GAME + 0x180), sin);
        }
    }

    /// Parts that are no longer needed go back to the program.
    #[test]
    fn fixing_gives_pages_back() {
        let mut file = library();
        file.data = vec![0; 0x800];
        let file = file.build();
        assert_eq!(file.len(), 0x4000);
        let buffer = BUFFERS + 0x2_0000;
        for level in [0, 3, 9] {
            let mut loader = Loader::new();
            loader.initialize();
            for (data_size, want) in [(0x1000, (TOO_SMALL.0, 0)), (0x2000, (0, 0x2000))] {
                assert_eq!(loader.kind(buffer), (VmaState::Private, RW));
                let size = loader.put(buffer, &file);
                let data = BUFFERS + 0x3_0000;
                let args = [buffer, LIBRARY, size, data, 0, data_size, BSS, 0x100, 1, level, 0];
                assert_eq!(loader.call(9, &args), want);
            }
            assert_eq!(loader.kind(LIBRARY + 0x1000).0, VmaState::AliasCode);
            assert_eq!(loader.kind(LIBRARY + 0x2000).0, VmaState::Free);
            assert_eq!(loader.kind(buffer + 0x1000), (VmaState::Locked, perm::NONE));
            assert_eq!(loader.kind(buffer + 0x2000), (VmaState::Private, RW));
            let magic = if level == 0 { *b"CRO0" } else { *b"FIXD" };
            assert_eq!(loader.word(LIBRARY + 0x80), u32::from_le_bytes(magic));
            assert_eq!(loader.word(LIBRARY + 0x98), 0x2000);
            assert_eq!(loader.call(5, &[LIBRARY, 0, buffer]).0, 0);
            assert_eq!(loader.kind(buffer), (VmaState::Private, RW));
        }
    }

    /// Only pages with code can be run.
    #[test]
    fn pages_without_code_are_read_only() {
        let mut file = library();
        file.rodata = vec![7; 0x800];
        let mut loader = Loader::new();
        loader.initialize();
        assert_eq!(loader.load(4, BUFFERS + 0x2_0000, LIBRARY, &file.build(), 1, 0), (0, 0x4000));
        assert_eq!(loader.kind(LIBRARY + 0x1000), (VmaState::AliasCode, perm::READ | perm::EXECUTE));
        assert_eq!(loader.kind(LIBRARY + 0x2000), (VmaState::AliasCode, perm::READ));
        assert_eq!(loader.area(LIBRARY + 0x2000).size, 2 * PAGE_SIZE);
    }

    #[test]
    fn sessions_have_modules_of_their_own() {
        let mut loader = Loader::new();
        loader.initialize();
        let first = loader.session.clone();
        loader.session = loader.rig.connect("ldr:ro").unwrap();
        assert_eq!(loader.call(6, &[CRS]).0, NOT_INITIALIZED.0);
        let buffer = BUFFERS + 0x1_0000;
        let size = loader.put(buffer, &static_module().build());
        assert_eq!(loader.call(1, &[buffer, size, GAME]).0, 0);
        let known = |loader: &mut Loader| {
            loader.rig.m.with::<Ldr, _>(|ldr, _| ldr.static_modules.values().copied().collect::<Vec<_>>()).unwrap()
        };
        assert_eq!(known(&mut loader), [VAddr(CRS), VAddr(GAME)]);

        let mut state = Vec::new();
        loader.rig.m.with::<Ldr, _>(|ldr, _| ldr.save(&mut StateWriter::new(&mut state, StateMode::SaveState)));
        let mut loaded = Ldr { static_modules: BTreeMap::from([(ObjId::default(), VAddr(1))]) };
        let mut r = StateReader::new(&state, StateMode::SaveState);
        loaded.load(&mut r).unwrap();
        assert_eq!(r.remaining(), 0);
        let sessions = loader.rig.m.with::<Ldr, _>(|ldr, _| ldr.static_modules.clone()).unwrap();
        assert_eq!(loaded.static_modules, sessions);

        let (&session, _) = sessions.iter().find(|(_, crs)| crs.0 == GAME).unwrap();
        let target = Target::default();
        loader.rig.m.with::<Ldr, _>(|ldr, m| Module::closed(ldr, m, target, session));
        assert_eq!(known(&mut loader), [VAddr(CRS)]);
        loader.session = first;
        assert_eq!(loader.call(1, &[buffer, size, GAME]).0, ALREADY_INITIALIZED.0);
    }
}

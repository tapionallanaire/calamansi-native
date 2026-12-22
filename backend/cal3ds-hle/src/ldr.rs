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

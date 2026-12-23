// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/elf.cpp. Copyright Dolphin / Citra / Azahar Emulator Project contributors.
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! ELF homebrew. Its loadable segments go to the program's code, read-only data and data by what they permit.
//!
//! The C++ trusts every offset and size in the file. Here one that leaves the file or its segment is an error.

use crate::loader::{MAX_IMAGE, start_homebrew, stem};
use cal3ds_api::regions::{PAGE_SIZE, PROCESS_IMAGE_VADDR};
use cal3ds_api::{KRef, VAddr};
use cal3ds_common::files;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::loader_api::{AppLoader, FileType};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Segment};
use std::path::{Path, PathBuf};

const EXECUTABLE: u16 = 2;
const LOADABLE: u32 = 1;
const PROGRAM_HEADER_SIZE: usize = 32;
/// Bits of what a segment permits: run, write, read.
const PERMISSIONS: u32 = 0b111;

pub fn open(path: &Path) -> LoadResult<Box<dyn AppLoader>> {
    open_with(path, None)
}
/// `memory_mode` is that of [`crate::loader::open_with`].
pub(crate) fn open_with(path: &Path, memory_mode: Option<MemoryMode>) -> LoadResult<Box<dyn AppLoader>> {
    Ok(Box::new(Elf { path: path.to_owned(), memory_mode, is_loaded: false }))
}

struct Elf {
    path: PathBuf,
    memory_mode: Option<MemoryMode>,
    is_loaded: bool,
}
impl AppLoader for Elf {
    fn file_type(&self) -> FileType {
        FileType::Elf
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if self.is_loaded {
            return Err(LoadError::AlreadyLoaded);
        }
        let data = files::read(&self.path).map_err(|_| LoadError::Error)?;
        let code = CodeSet { name: stem(&self.path), ..parse(&data, PROCESS_IMAGE_VADDR)? };
        let process = start_homebrew(m, code, None)?;
        self.is_loaded = true;
        Ok(process)
    }
    fn core_version(&mut self) -> LoadResult<Option<u32>> {
        Ok(Some(2))
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        Ok(self.memory_mode.or(Some(MemoryMode::Dev1)))
    }
    fn set_memory_mode(&mut self, mode: MemoryMode) {
        self.memory_mode = Some(mode);
    }
}

/// `address` is where a file without places of its own goes.
fn parse(data: &[u8], address: u32) -> LoadResult<CodeSet> {
    let half = |at: usize| data.get(at..at + 2).map(|raw| u16::from_le_bytes([raw[0], raw[1]]));
    let word = |at: usize| Some(u32::from_le_bytes(*data.get(at..)?.first_chunk()?));
    // 32 bits, little endian.
    if !data.starts_with(b"\x7FELF\x01\x01") {
        return Err(LoadError::InvalidFormat);
    }
    let header = || Some((half(16)?, word(24)?, word(28)? as usize, usize::from(half(44)?)));
    let (kind, entry, headers, count) = header().ok_or(LoadError::InvalidFormat)?;
    let base = if kind == EXECUTABLE { 0 } else { address };

    let mut code = CodeSet { entry: VAddr(base.wrapping_add(entry)), ..CodeSet::default() };
    for i in 0..count {
        let raw =
            headers.checked_add(i * PROGRAM_HEADER_SIZE).and_then(|at| data.get(at..)?.get(..PROGRAM_HEADER_SIZE));
        let raw: &[u8] = raw.ok_or(LoadError::InvalidFormat)?;
        let field = |i: usize| u32::from_le_bytes(raw.as_chunks().0[i]);
        let (offset, size_in_file, size, flags) = (field(1) as usize, field(4) as usize, field(5), field(6));
        log::debug!("Type: {} Vaddr: {:08X} Filesz: {size_in_file:08X} Memsz: {size:08X}", field(0), field(2));
        if field(0) != LOADABLE {
            continue;
        }
        let segment = match flags & PERMISSIONS {
            0b101 => 0,
            0b100 => 1,
            0b110 => 2,
            _ => {
                log::error!("Unexpected ELF PT_LOAD segment id {i} with flags {flags:X}");
                continue;
            }
        };
        if code.segments[segment].size != 0 {
            log::error!("ELF has more than one segment of the same type. Skipping extra segment (id {i})");
            continue;
        }
        let start = code.memory.len();
        let size = size.checked_next_multiple_of(PAGE_SIZE).ok_or(LoadError::InvalidFormat)?;
        let content = data.get(offset..).and_then(|data| data.get(..size_in_file));
        let content = content.filter(|content| content.len() <= size as usize && start + size as usize <= MAX_IMAGE);
        let content = content.ok_or(LoadError::InvalidFormat)?;
        code.memory.extend_from_slice(content);
        code.memory.resize(start + size as usize, 0);
        code.segments[segment] = Segment { offset: start, addr: VAddr(base.wrapping_add(field(2))), size };
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::testing::{Folder, machine};
    use cal3ds_kernel::process::Process;

    /// Type, offset, address, sizes in the file and in memory, flags.
    fn elf(kind: u16, entry: u32, segments: &[[u32; 6]], content: &[u8]) -> Vec<u8> {
        let mut data = b"\x7FELF\x01\x01\x01".to_vec();
        data.resize(16, 0);
        data.extend([kind, 40].map(u16::to_le_bytes).concat());
        data.extend([1, entry, 52, 0, 0].map(u32::to_le_bytes).concat());
        data.extend([52, 32, segments.len() as u16, 0, 0, 0].map(u16::to_le_bytes).concat());
        for [kind, offset, address, in_file, in_memory, flags] in segments {
            let fields = [*kind, *offset, *address, *address, *in_file, *in_memory, *flags, 0x1000];
            data.extend(fields.map(u32::to_le_bytes).concat());
        }
        data.resize(0x200, 0);
        data.extend(content);
        data
    }
    const SEGMENTS: &[[u32; 6]] = &[
        // Notes, and one that may be written and run, are left out.
        [4, 0x200, 0, 4, 4, 4],
        [1, 0x200, 0x9000, 4, 4, 7],
        [1, 0x204, 0x3000, 4, 0x1001, 6],
        [1, 0x200, 0x1000, 4, 4, 5],
        [1, 0x208, 0x2000, 2, 0x1000, 4],
        [1, 0x200, 0x8000, 4, 4, 5],
    ];

    #[test]
    fn segments() {
        let data = elf(2, 0x1004, SEGMENTS, b"codedatard");
        let code = parse(&data, 0x10_0000).unwrap();
        assert_eq!(code.entry.0, 0x1004);
        let place = |segment: Segment| (segment.offset, segment.addr.0, segment.size);
        assert_eq!(code.segments.map(place), [(0x2000, 0x1000, 0x1000), (0x3000, 0x2000, 0x1000), (0, 0x3000, 0x2000)]);
        assert_eq!(code.memory.len(), 0x4000);
        for (at, content) in [(0, b"data\0"), (0x2000, b"code\0"), (0x3000, b"rd\0\0\0")] {
            assert_eq!(&code.memory[at..at + 5], content);
        }
        // One that is not an executable is moved.
        let moved = parse(&elf(3, 0x1004, SEGMENTS, b"codedatard"), 0x10_0000).unwrap();
        assert_eq!((moved.entry.0, moved.segments[0].addr.0), (0x10_1004, 0x10_1000));
    }

    #[test]
    fn damaged_files() {
        let good = elf(2, 0, SEGMENTS, b"codedatard");
        for len in 0..good.len() {
            assert_eq!(parse(&good[..len], 0).err(), Some(LoadError::InvalidFormat), "{len}");
        }
        for bad in [
            [1, u32::MAX, 0, 4, 4, 5],
            [1, 0x200, 0, u32::MAX, u32::MAX, 5],
            [1, 0x200, 0, 4, 0xFFFF_F000, 5],
            [1, 0, 0, 0x201, 0, 5],
            [1, 0x200, 0, 4, 0, 5],
        ] {
            assert_eq!(parse(&elf(2, 0, &[bad], b"code"), 0).err(), Some(LoadError::InvalidFormat), "{bad:X?}");
        }
        let mut wide = good;
        wide[4] = 2;
        assert_eq!(parse(&wide, 0).err(), Some(LoadError::InvalidFormat));
    }

    #[test]
    fn it_runs() {
        let folder = Folder::new("elf");
        let path = folder.put("tool.v1.elf", &elf(3, 4, &[[1, 0x200, 0, 4, 4, 5]], b"code"));
        let mut loader = crate::loader::open(&path, &folder.dirs()).unwrap();
        assert_eq!((loader.file_type(), loader.path()), (FileType::Elf, &*path));
        assert_eq!((loader.core_version(), loader.memory_mode()), (Ok(Some(2)), Ok(Some(MemoryMode::Dev1))));
        let mut m = machine(&folder, Default::default());
        let id = loader.load(&mut m).unwrap().id();
        let process = m.kernel.get::<Process>(id).unwrap();
        assert_eq!(process.kernel_version, 0x23A);
        assert_eq!(process.vm.space.read::<[u8; 4]>(VAddr(0x10_0000)), *b"code");
        let code = m.kernel.get::<CodeSet>(process.code_set.id()).unwrap();
        assert_eq!((&*code.name, code.entry.0), ("tool.v1", 0x10_0004));
        assert_eq!(loader.load(&mut m).err(), Some(LoadError::AlreadyLoaded));
    }
}

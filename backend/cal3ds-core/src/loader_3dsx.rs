// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/3dsx.cpp. Copyright Dolphin / Citra / Azahar Emulator Project contributors.
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! 3DSX homebrew: relocations, SMDH and RomFS inside the file.
//!
//! In the file: header, a header of relocation counts for each segment, the segments code, read-only data and data
//! without its .bss, and then the relocations of each segment, table by table. The program starts at its first byte and
//! clears its .bss itself.
//!
//! The C++ trusts the sizes of the .bss, SMDH and RomFS, and that a relocation stays in its segment. Here a size that
//! does not fit is an error.

use crate::loader::{MAX_IMAGE, read_part, start_homebrew, stem, title_of};
use cal3ds_api::regions::{PAGE_SIZE, PROCESS_IMAGE_VADDR};
use cal3ds_api::{KRef, VAddr};
use cal3ds_common::container::{open_z3ds, sub_file};
use cal3ds_common::files::{self, RandomRead, UserDirs};
use cal3ds_fs::ncch_archive::SelfNcchData;
use cal3ds_fs::romfs::{self, RomFs};
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_hle::fs::Fs;
use cal3ds_hle::loader_api::{AppLoader, FileType};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Segment};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn open(path: &Path, _dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    open_with(path, None)
}
/// `memory_mode` is that of [`crate::loader::open_with`].
pub(crate) fn open_with(path: &Path, memory_mode: Option<MemoryMode>) -> LoadResult<Box<dyn AppLoader>> {
    let failed = |error| {
        log::error!("could not open {}: {error}", path.display());
        LoadError::Error
    };
    let file = files::open_random(path).map_err(failed)?;
    let file = open_z3ds(file.clone()).map_err(failed)?.unwrap_or(file);
    Ok(Box::new(Threedsx { path: path.to_owned(), file, memory_mode, is_loaded: false }))
}

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Header {
    magic: [u8; 4],
    header_size: u16,
    relocation_header_size: u16,
    version: u32,
    flags: u32,
    code_size: u32,
    rodata_size: u32,
    /// With the .bss.
    data_size: u32,
    bss_size: u32,
    /// From here on only in files with a longer header.
    smdh_offset: u32,
    smdh_size: u32,
    romfs_offset: u32,
}
const HEADER_SIZE: usize = size_of::<Header>();
const _: () = assert!(HEADER_SIZE == 44);
impl Header {
    /// A file with the short header has the numbers of what follows it in the last three fields.
    fn read(file: &dyn RandomRead) -> LoadResult<Self> {
        let mut header: Self = bytemuck::Zeroable::zeroed();
        file.read_exact_at(0, bytemuck::bytes_of_mut(&mut header)).map_err(|_| LoadError::Error)?;
        if &header.magic != b"3DSX" {
            return Err(LoadError::InvalidFormat);
        }
        Ok(header)
    }
    /// For the SMDH and the RomFS.
    fn read_long(file: &dyn RandomRead) -> LoadResult<Self> {
        Self::read(file).and_then(|header| match usize::from(header.header_size) {
            HEADER_SIZE => Ok(header),
            _ => Err(LoadError::Error),
        })
    }
}

struct Threedsx {
    path: PathBuf,
    /// Unpacked.
    file: Arc<dyn RandomRead>,
    memory_mode: Option<MemoryMode>,
    is_loaded: bool,
}
impl AppLoader for Threedsx {
    fn file_type(&self) -> FileType {
        FileType::Threedsx
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef> {
        if self.is_loaded {
            return Err(LoadError::AlreadyLoaded);
        }
        let code = CodeSet { name: stem(&self.path), ..read_program(&*self.file, PROCESS_IMAGE_VADDR)? };
        let process = start_homebrew(m, code, Some(&self.path))?;
        let shown = SelfNcchData {
            icon: self.icon(false).ok().map(Arc::new),
            romfs: self.romfs().ok(),
            ..SelfNcchData::default()
        };
        m.with::<Fs, _>(|fs, _| fs.archives().self_ncch().register(0, shown));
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
    /// The SMDH. [`LoadError::NotUsed`] if there is none.
    fn icon(&mut self, _prefer_update: bool) -> LoadResult<Vec<u8>> {
        let header = Header::read_long(&*self.file)?;
        if header.smdh_offset == 0 {
            return Err(LoadError::NotUsed);
        }
        read_part(&*self.file, header.smdh_offset.into(), header.smdh_size.into())
    }
    fn romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        let header = Header::read_long(&*self.file)?;
        let offset = u64::from(header.romfs_offset);
        if offset == 0 {
            log::debug!("3DSX has no RomFS");
            return Err(LoadError::NotUsed);
        }
        let size = self.file.len().checked_sub(offset).ok_or(LoadError::Error)?;
        log::debug!("RomFS offset: {offset:#010X}, size: {size:#010X}");
        Ok(romfs::from_file(sub_file(self.file.clone(), offset, size).map_err(|_| LoadError::Error)?))
    }
    fn title(&mut self, prefer_update: bool) -> LoadResult<String> {
        title_of(&self.icon(prefer_update)?)
    }
}

/// Reads one part of the file after the other.
struct Parts<'a> {
    file: &'a dyn RandomRead,
    at: u64,
}
impl Parts<'_> {
    fn next(&mut self, size: u64) -> LoadResult<Vec<u8>> {
        let part = read_part(self.file, self.at, size)?;
        self.at += size;
        Ok(part)
    }
}

/// `base` is where it runs.
fn read_program(file: &dyn RandomRead, base: u32) -> LoadResult<CodeSet> {
    let header = Header::read(file)?;
    let sizes = [header.code_size, header.rodata_size, header.data_size];
    let mut segments = [Segment::default(); 3];
    let mut end = 0;
    for (segment, size) in segments.iter_mut().zip(sizes) {
        let size = size.checked_next_multiple_of(PAGE_SIZE).filter(|size| end + *size as usize <= MAX_IMAGE);
        let size = size.ok_or(LoadError::Error)?;
        *segment = Segment { offset: end, addr: VAddr(base + end as u32), size };
        end += size as usize;
    }
    let mut memory = vec![0; end];

    // The header may be longer in files to come.
    let mut parts = Parts { file, at: header.header_size.into() };
    let tables = usize::from(header.relocation_header_size) / 4;
    let counts = parts.next(3 * 4 * tables as u64)?;
    let counts: Vec<u32> = counts.as_chunks().0.iter().map(|count| u32::from_le_bytes(*count)).collect();
    let data_in_file = header.data_size.checked_sub(header.bss_size).ok_or(LoadError::Error)?;
    for (segment, size) in segments.iter().zip([header.code_size, header.rodata_size, data_in_file]) {
        let content = parts.next(size.into())?;
        memory[segment.offset..][..content.len()].copy_from_slice(&content);
    }

    for (i, segment) in segments.iter().enumerate() {
        for (table, &count) in counts[i * tables..][..tables].iter().enumerate() {
            let size = u64::from(count) * 4;
            let Some(kind) = [Relocation::Absolute, Relocation::Relative].get(table) else {
                // It is not known what the others are for.
                parts.at += size;
                continue;
            };
            relocate(&mut memory, segment, *kind, &parts.next(size)?, base)?;
        }
    }
    log::debug!(
        "code size: {:#X}, rodata size: {:#X}, data size: {:#X} (including {:#X} of bss)",
        segments[0].size,
        segments[1].size,
        segments[2].size,
        header.bss_size
    );
    Ok(CodeSet { segments, entry: VAddr(base), memory, ..CodeSet::default() })
}

#[derive(Clone, Copy)]
enum Relocation {
    /// The word becomes the address that it means.
    Absolute,
    /// The word becomes the distance to there from itself.
    Relative,
}
/// Each entry of the table says how many words to skip, and how many to change after that. What a word means is an
/// offset in the image: the segments follow each other in memory as they do there, so its segment does not matter.
fn relocate(image: &mut [u8], segment: &Segment, kind: Relocation, table: &[u8], base: u32) -> LoadResult {
    let words = image[segment.offset..][..segment.size as usize].as_chunks_mut::<4>().0;
    let mut at = 0;
    for &[skip_low, skip_high, count_low, count_high] in table.as_chunks().0 {
        at += usize::from(u16::from_le_bytes([skip_low, skip_high]));
        let count = usize::from(u16::from_le_bytes([count_low, count_high]));
        for word in words.iter_mut().skip(at).take(count) {
            let value = u32::from_le_bytes(*word);
            let target = base.wrapping_add(value & 0x0FFF_FFFF);
            let place = segment.addr.0 + at as u32 * 4;
            let relative = target.wrapping_sub(place);
            let new = match (kind, value >> 28) {
                (Relocation::Absolute, 0) => target,
                (Relocation::Relative, 0) => relative,
                // 31 bits, for the tables of the unwinder.
                (Relocation::Relative, 1) => relative & !(1 << 31),
                _ => return Err(LoadError::Error),
            };
            *word = new.to_le_bytes();
            at += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::testing::{Folder, machine, smdh};
    use cal3ds_common::container::compress_z3ds;
    use cal3ds_fs::archive::MediaType;
    use cal3ds_kernel::objects::ResourceLimit;
    use cal3ds_kernel::process::Process;

    /// Two pages of code, one of read-only data, two of data. `tables` has the relocations of each segment, by table.
    fn program(tables: [&[&[(u16, u16)]]; 3], change: impl FnOnce(&mut [Vec<u32>; 3])) -> Vec<u8> {
        let mut segments = [vec![0u32; 0x401], vec![0x11; 3], vec![0x22; 5]];
        change(&mut segments);
        let count = tables[0].len();
        let sizes = segments.each_ref().map(|segment| segment.len() as u32 * 4);
        let mut out = b"3DSX".to_vec();
        out.extend([HEADER_SIZE as u16, count as u16 * 4].map(u16::to_le_bytes).concat());
        out.extend([0, 0, sizes[0], sizes[1], sizes[2] + 0x1000, 0x1000, 0, 0, 0].map(u32::to_le_bytes).concat());
        for table in tables.iter().flat_map(|tables| *tables) {
            out.extend((table.len() as u32).to_le_bytes());
        }
        out.extend(segments.iter().flatten().flat_map(|word| word.to_le_bytes()));
        for (skip, patch) in tables.iter().flat_map(|tables| *tables).flat_map(|table| *table) {
            out.extend([skip.to_le_bytes(), patch.to_le_bytes()].concat());
        }
        out
    }
    fn word(code: &CodeSet, at: usize) -> u32 {
        u32::from_le_bytes(*code.memory[at..].first_chunk().unwrap())
    }
    fn read(data: Vec<u8>) -> LoadResult<CodeSet> {
        read_program(&data, 0x10_0000)
    }
    const NONE: &[&[(u16, u16)]] = &[&[], &[]];

    #[test]
    fn every_kind_of_relocation() {
        // In code: words 1, 2 and 1025 absolute, 4 and 5 relative. A third table is skipped.
        let code: &[&[(u16, u16)]] = &[&[(1, 2), (1022, 1)], &[(4, 2)], &[(9, 9), (9, 9)]];
        let data: &[&[(u16, u16)]] = &[&[(0, 1), (1, 1)], &[(4, 1)], &[]];
        let image = program([code, &[&[], &[], &[]], data], |[code, _, data]| {
            code[1] = 0x1FFC;
            code[2] = 0x2004;
            code[4] = 0x3008;
            code[5] = 0x1000_0000;
            (data[0], data[2], data[4]) = (0x5000, 0x10, 0x1000_3000);
        });
        let code = read(image).unwrap();
        let place = |segment: Segment| (segment.offset, segment.addr.0, segment.size);
        assert_eq!(
            code.segments.map(place),
            [(0, 0x10_0000, 0x2000), (0x2000, 0x10_2000, 0x1000), (0x3000, 0x10_3000, 0x2000)]
        );
        assert_eq!((code.entry.0, code.memory.len()), (0x10_0000, 0x5000));
        let expected = [
            (0x0, 0),
            (0x4, 0x10_1FFC),
            (0x8, 0x10_2004),
            (0xC, 0),
            // 0x103008 - 0x100010.
            (0x10, 0x2FF8),
            // 0x100000 - 0x100014, 31 bits of it.
            (0x14, 0x7FFF_FFEC),
            // It was 0, in the zeros behind the code.
            (0x1004, 0x10_0000),
            (0x1008, 0),
            (0x2000, 0x11),
            (0x3000, 0x10_5000),
            (0x3004, 0x22),
            (0x3008, 0x10_0010),
            // 0x103000 - 0x103010, 31 bits of it.
            (0x3010, 0x7FFF_FFF0),
            (0x3014, 0),
        ];
        for (at, value) in expected {
            assert_eq!(word(&code, at), value, "{at:X}");
        }
    }

    #[test]
    fn relocations_end_with_their_segment() {
        let long: &[&[(u16, u16)]] = &[&[(0x3FF, 9), (0xFFFF, 0xFFFF)], &[]];
        let code = read(program([NONE, long, NONE], |_| {})).unwrap();
        assert_eq!((word(&code, 0x2FFC), word(&code, 0x3000)), (0x10_0000, 0x22));
        for (table, value) in [(0, 0x1000_0000), (0, 0xF000_0000), (1, 0x2000_0000)] {
            let mut tables: [&[(u16, u16)]; 2] = [&[], &[]];
            tables[table] = &[(0, 1)];
            let image = program([&tables, NONE, NONE], |[code, ..]| code[0] = value);
            assert_eq!(read(image).err(), Some(LoadError::Error), "{value:X}");
        }
    }

    #[test]
    fn damaged_files() {
        let good = program([&[&[(0, 1)], &[]], NONE, &[&[], &[(1, 1)]]], |_| {});
        assert!(read(good.clone()).is_ok());
        for len in 0..good.len() {
            assert!(read(good[..len].to_vec()).is_err(), "{len}");
        }
        // The sizes, that of the .bss, and a count of relocations.
        for at in [16, 20, 24, 28, 44] {
            for value in [u32::MAX, 0xFFFF_F000, 0x0FFF_FFFF, 0x7FFF_FFFF] {
                let mut bad = good.clone();
                bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
                assert!(read(bad).is_err(), "{at} {value:X}");
            }
        }
        let mut bad = good;
        bad[0] = 0;
        assert_eq!(read(bad).err(), Some(LoadError::InvalidFormat));
    }

    #[test]
    fn a_longer_header() {
        let mut image = program([NONE; 3], |[code, ..]| code[0] = 77);
        image.splice(HEADER_SIZE..HEADER_SIZE, [9; 8]);
        image[4] += 8;
        assert_eq!(word(&read(image.clone()).unwrap(), 0), 77);
        // As in the C++, no icon is looked for then.
        let folder = Folder::new("3dsx-long");
        let mut loader = open(&folder.put("a.3dsx", &image), &folder.dirs()).unwrap();
        assert_eq!((loader.icon(false).err(), loader.romfs().err()), (Some(LoadError::Error), Some(LoadError::Error)));
    }

    #[test]
    fn it_runs_with_icon_and_romfs() {
        let folder = Folder::new("3dsx");
        let mut image = program([NONE; 3], |[code, ..]| code[0] = 0xABCD);
        let plain = folder.put("plain.3dsx", &image);
        let mut loader = open(&plain, &folder.dirs()).unwrap();
        let none = Some(LoadError::NotUsed);
        assert_eq!((loader.icon(false).err(), loader.title(false).err(), loader.romfs().err()), (none, none, none));

        let icon = smdh("Homebrew");
        let at = image.len() as u32;
        image[32..44].copy_from_slice(&[at, icon.len() as u32, at + icon.len() as u32].map(u32::to_le_bytes).concat());
        image.extend(&icon);
        image.extend(b"the romfs");
        let path = folder.put("My app.3dsx", &image);
        let packed = folder.0.join("My app.z3dsx");
        compress_z3ds(&image, &packed, *b"3DSX", &mut |_, _| true).unwrap();
        for path in [path, packed] {
            let mut loader = crate::loader::open(&path, &folder.dirs()).unwrap();
            assert_eq!((loader.file_type(), loader.path()), (FileType::Threedsx, &*path));
            assert_eq!(loader.title(true).unwrap(), "Homebrew");
            let mut m = machine(&folder, Default::default());
            let id = loader.load(&mut m).unwrap().id();
            assert_eq!(loader.load(&mut m).err(), Some(LoadError::AlreadyLoaded));
            let process = m.kernel.get::<Process>(id).unwrap();
            assert_eq!(process.vm.space.read::<u32>(VAddr(0x10_0000)), 0xABCD);
            assert_eq!((process.svc_access, process.address_mappings.len()), (u128::MAX, 3));
            assert_eq!(m.kernel.get::<CodeSet>(process.code_set.id()).unwrap().name, "My app");
            let limit = m.kernel.get::<ResourceLimit>(process.resource_limit.as_ref().unwrap().id()).unwrap();
            assert_eq!(limit.max[9], 89);
            let id = process.id;
            m.with::<Fs, _>(|fs, _| {
                let program = fs.program(id).unwrap();
                assert_eq!((program.program_id, program.media, &program.path), (0, MediaType::GameCard, &path));
                assert_eq!(fs.registered_gamecard(), Some(&*path));
            })
            .unwrap();
            let romfs = loader.romfs().unwrap();
            let mut data = [0; 9];
            assert_eq!((romfs.size(), romfs.read(0, &mut data), &data), (9, 9, b"the romfs"));
        }
    }
}

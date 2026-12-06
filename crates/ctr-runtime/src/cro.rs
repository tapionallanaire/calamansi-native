//! Pure-Rust Horizon OS `ldr:ro` (CRO/CRS dynamic module loader & linker).
//!
//! Implements Horizon OS `ldr:ro` CRO0/CRR0 dynamic module loading and relocation.
//! Enables dynamic module loading for Pokémon Omega Ruby / Alpha Sapphire / Ultra Sun,
//! Mario & Luigi: Dream Team / Superstar Saga, and other CTR-SDK CRO titles.

use crate::mem::{CODE_BASE, Memory3ds};

pub const RESULT_SUCCESS: u32 = 0;
const ERROR_ALREADY_INITIALIZED: u32 = 0xD961_2FF9;
const ERROR_NOT_INITIALIZED: u32 = 0xD961_2FF8;
const ERROR_BUFFER_TOO_SMALL: u32 = 0xE0E1_2C1F;
const ERROR_MISALIGNED_ADDRESS: u32 = 0xD901_2FF1;
const ERROR_MISALIGNED_SIZE: u32 = 0xD901_2FF2;
const ERROR_ILLEGAL_ADDRESS: u32 = 0xE161_2C0F;
const ERROR_NOT_LOADED: u32 = 0xD8A1_2C0D;

const CRO_HEADER_SIZE: u32 = 0x138;
const CRO_HASH_SIZE: u32 = 0x80;
const PAGE_SIZE: u32 = 0x1000;
const PAGE_MASK: u32 = PAGE_SIZE - 1;
const PROCESS_IMAGE_VADDR_END: u32 = 0x0400_0000;

const MAGIC_CRO0: u32 = 0x304F_5243;
const MAGIC_FIXD: u32 = 0x4458_4946;

#[inline]
const fn cro_format_error(desc: u32) -> u32 {
    // Result(desc, ErrorModule::RO(0x4B), ErrorSummary::WrongArgument(8), ErrorLevel::Permanent(27))
    (27 << 27) | (8 << 21) | (0x4B << 10) | (desc & 0x3FF)
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(u32)]
enum Field {
    Magic = 0,
    NameOffset = 1,
    NextCro = 2,
    PreviousCro = 3,
    FileSize = 4,
    BssSize = 5,
    FixedSize = 6,
    UnknownZero = 7,
    UnkSegmentTag = 8,
    OnLoadSegmentTag = 9,
    OnExitSegmentTag = 10,
    OnUnresolvedSegmentTag = 11,
    CodeOffset = 12,
    CodeSize = 13,
    DataOffset = 14,
    DataSize = 15,
    ModuleNameOffset = 16,
    ModuleNameSize = 17,
    SegmentTableOffset = 18,
    SegmentNum = 19,
    ExportNamedSymbolTableOffset = 20,
    ExportNamedSymbolNum = 21,
    ExportIndexedSymbolTableOffset = 22,
    ExportIndexedSymbolNum = 23,
    ExportStringsOffset = 24,
    ExportStringsSize = 25,
    ExportTreeTableOffset = 26,
    ExportTreeNum = 27,
    ImportModuleTableOffset = 28,
    ImportModuleNum = 29,
    ExternalRelocationTableOffset = 30,
    ExternalRelocationNum = 31,
    ImportNamedSymbolTableOffset = 32,
    ImportNamedSymbolNum = 33,
    ImportIndexedSymbolTableOffset = 34,
    ImportIndexedSymbolNum = 35,
    ImportAnonymousSymbolTableOffset = 36,
    ImportAnonymousSymbolNum = 37,
    ImportStringsOffset = 38,
    ImportStringsSize = 39,
    StaticAnonymousSymbolTableOffset = 40,
    StaticAnonymousSymbolNum = 41,
    InternalRelocationTableOffset = 42,
    InternalRelocationNum = 43,
    StaticRelocationTableOffset = 44,
    StaticRelocationNum = 45,
}

const FIX0_BARRIER: u32 = 46;
const FIX_BARRIERS: [u32; 4] = [
    FIX0_BARRIER,
    Field::StaticAnonymousSymbolTableOffset as u32,
    Field::ImportModuleTableOffset as u32,
    Field::ExportNamedSymbolTableOffset as u32,
];

const ENTRY_SIZES: [u32; 17] = [
    1,  // Code
    1,  // Data
    1,  // ModuleName
    12, // SegmentEntry
    8,  // ExportNamedSymbolEntry
    4,  // ExportIndexedSymbolEntry
    1,  // ExportStrings
    8,  // ExportTreeEntry
    20, // ImportModuleEntry
    12, // ExternalRelocationEntry
    8,  // ImportNamedSymbolEntry
    8,  // ImportIndexedSymbolEntry
    8,  // ImportAnonymousSymbolEntry
    1,  // ImportStrings
    8,  // StaticAnonymousSymbolEntry
    12, // InternalRelocationEntry
    12, // StaticRelocationEntry
];

#[derive(Default)]
pub struct LdrRoState {
    pub loaded_crs: u32,
}

#[derive(Clone, Copy)]
struct CroHelper {
    base: u32,
}

impl CroHelper {
    #[inline]
    fn field_addr(&self, field_idx: u32) -> u32 {
        self.base.wrapping_add(CRO_HASH_SIZE).wrapping_add(field_idx * 4)
    }

    #[inline]
    fn get_idx(&self, mem: &mut Memory3ds, field_idx: u32) -> u32 {
        mem.read32(self.field_addr(field_idx))
    }

    #[inline]
    fn set_idx(&self, mem: &mut Memory3ds, field_idx: u32, val: u32) {
        mem.write32(self.field_addr(field_idx), val);
    }

    #[inline]
    fn get(&self, mem: &mut Memory3ds, f: Field) -> u32 {
        self.get_idx(mem, f as u32)
    }

    #[inline]
    fn set(&self, mem: &mut Memory3ds, f: Field, val: u32) {
        self.set_idx(mem, f as u32, val);
    }

    fn module_name(&self, mem: &mut Memory3ds) -> String {
        let off = self.get(mem, Field::ModuleNameOffset);
        let sz = self.get(mem, Field::ModuleNameSize) as usize;
        if off == 0 || sz == 0 {
            return String::new();
        }
        mem.read_cstr(off, sz)
    }

    fn read_segment(&self, mem: &mut Memory3ds, idx: u32) -> (u32, u32, u32) {
        let a = self.get(mem, Field::SegmentTableOffset).wrapping_add(idx * 12);
        (mem.read32(a), mem.read32(a + 4), mem.read32(a + 8))
    }

    fn write_segment(&self, mem: &mut Memory3ds, idx: u32, offset: u32, size: u32, ty: u32) {
        let a = self.get(mem, Field::SegmentTableOffset).wrapping_add(idx * 12);
        mem.write32(a, offset);
        mem.write32(a + 4, size);
        mem.write32(a + 8, ty);
    }

    fn segment_tag_to_addr(&self, mem: &mut Memory3ds, tag: u32) -> u32 {
        let seg_idx = tag & 0xF;
        let seg_off = tag >> 4;
        if seg_idx >= self.get(mem, Field::SegmentNum) {
            return 0;
        }
        let (offset, size, _) = self.read_segment(mem, seg_idx);
        if seg_off >= size {
            return 0;
        }
        offset.wrapping_add(seg_off)
    }

    fn apply_relocation(
        mem: &mut Memory3ds,
        target: u32,
        rel_type: u8,
        addend: u32,
        symbol_addr: u32,
        target_future: u32,
    ) -> u32 {
        match rel_type {
            0 => RESULT_SUCCESS, // Nothing
            2 | 38 => {
                // AbsoluteAddress / AbsoluteAddress2
                mem.write32(target, symbol_addr.wrapping_add(addend));
                RESULT_SUCCESS
            }
            3 => {
                // RelativeAddress
                mem.write32(target, symbol_addr.wrapping_add(addend).wrapping_sub(target_future));
                RESULT_SUCCESS
            }
            28 | 29 => {
                // ArmBranch / ModifyArmBranch
                let orig = mem.read32(target);
                let disp = symbol_addr
                    .wrapping_add(addend)
                    .wrapping_sub(target_future)
                    .wrapping_sub(8);
                let imm24 = (disp >> 2) & 0x00FF_FFFF;
                mem.write32(target, (orig & 0xFF00_0000) | imm24);
                RESULT_SUCCESS
            }
            42 => {
                // AlignedRelativeAddress
                let val = symbol_addr
                    .wrapping_add(addend)
                    .wrapping_sub(target_future & !3);
                mem.write32(target, val);
                RESULT_SUCCESS
            }
            10 => {
                // ThumbBranch
                RESULT_SUCCESS
            }
            _ => cro_format_error(0x22),
        }
    }

    fn clear_relocation(mem: &mut Memory3ds, target: u32, rel_type: u8) -> u32 {
        match rel_type {
            0 => RESULT_SUCCESS,
            2 | 3 | 38 | 42 => {
                mem.write32(target, 0);
                RESULT_SUCCESS
            }
            10 | 28 | 29 => RESULT_SUCCESS,
            _ => cro_format_error(0x22),
        }
    }

    fn apply_relocation_batch(&self, mem: &mut Memory3ds, batch: u32, symbol_addr: u32, reset: bool) -> u32 {
        if symbol_addr == 0 && !reset {
            return cro_format_error(0x10);
        }
        let mut addr = batch;
        for _ in 0..0x10000 {
            let target_tag = mem.read32(addr);
            let flags = mem.read32(addr + 4);
            let rel_type = (flags & 0xFF) as u8;
            let is_end = ((flags >> 8) & 0xFF) != 0;
            let addend = mem.read32(addr + 8);

            let target = self.segment_tag_to_addr(mem, target_tag);
            if target == 0 {
                return cro_format_error(0x12);
            }
            let rc = Self::apply_relocation(mem, target, rel_type, addend, symbol_addr, target);
            if rc != RESULT_SUCCESS {
                return rc;
            }
            if is_end {
                break;
            }
            addr = addr.wrapping_add(12);
        }
        // Set is_batch_resolved byte at batch+6
        mem.write8(batch.wrapping_add(6), if reset { 0 } else { 1 });
        RESULT_SUCCESS
    }

    fn find_export_named_symbol(&self, mem: &mut Memory3ds, name: &str) -> u32 {
        let tree_num = self.get(mem, Field::ExportTreeNum);
        if tree_num == 0 {
            return 0;
        }
        let tree_base = self.get(mem, Field::ExportTreeTableOffset);
        let name_bytes = name.as_bytes();
        let len = name_bytes.len();

        let mut next = mem.read16(tree_base.wrapping_add(2)); // entry[0].left
        let mut found_id = 0u32;
        for _ in 0..=tree_num {
            let next_idx = (next & 0x7FFF) as u32;
            let is_end = (next & 0x8000) != 0;
            let entry_addr = tree_base.wrapping_add(next_idx * 8);
            if is_end {
                found_id = mem.read16(entry_addr.wrapping_add(6)) as u32;
                break;
            }
            let test_bit = mem.read16(entry_addr) as usize;
            let test_byte = test_bit >> 3;
            let bit_in_byte = test_bit & 7;
            let left = mem.read16(entry_addr.wrapping_add(2));
            let right = mem.read16(entry_addr.wrapping_add(4));
            if test_byte >= len {
                next = left;
            } else if ((name_bytes[test_byte] >> bit_in_byte) & 1) != 0 {
                next = right;
            } else {
                next = left;
            }
        }

        if found_id >= self.get(mem, Field::ExportNamedSymbolNum) {
            return 0;
        }
        let exp_base = self.get(mem, Field::ExportNamedSymbolTableOffset);
        let entry_addr = exp_base.wrapping_add(found_id * 8);
        let name_off = mem.read32(entry_addr);
        let sym_tag = mem.read32(entry_addr.wrapping_add(4));
        let max_len = self.get(mem, Field::ExportStringsSize) as usize;
        if mem.read_cstr(name_off, max_len) != name {
            return 0;
        }
        self.segment_tag_to_addr(mem, sym_tag)
    }

    fn init_crs(&self, mem: &mut Memory3ds) {
        self.set(mem, Field::NextCro, 0);
        self.set(mem, Field::PreviousCro, 0);
    }

    fn is_loaded(&self, mem: &mut Memory3ds) -> bool {
        let m = self.get(mem, Field::Magic);
        m == MAGIC_CRO0 || m == MAGIC_FIXD
    }

    fn is_fixed(&self, mem: &mut Memory3ds) -> bool {
        self.get(mem, Field::Magic) == MAGIC_FIXD
    }

    fn rebase_header(&self, mem: &mut Memory3ds, cro_size: u32) -> u32 {
        let err = cro_format_error(0x11);
        if self.get(mem, Field::Magic) != MAGIC_CRO0 {
            return err;
        }
        if self.get(mem, Field::NextCro) != 0 || self.get(mem, Field::PreviousCro) != 0 {
            return err;
        }
        if self.get(mem, Field::FileSize) > 0x1000_0000 || self.get(mem, Field::BssSize) > 0x1000_0000 {
            return err;
        }
        if self.get(mem, Field::FixedSize) != 0 || self.get(mem, Field::CodeOffset) < CRO_HEADER_SIZE {
            return err;
        }

        const OFFSET_ORDER: [Field; 18] = [
            Field::CodeOffset,
            Field::ModuleNameOffset,
            Field::SegmentTableOffset,
            Field::ExportNamedSymbolTableOffset,
            Field::ExportTreeTableOffset,
            Field::ExportIndexedSymbolTableOffset,
            Field::ExportStringsOffset,
            Field::ImportModuleTableOffset,
            Field::ExternalRelocationTableOffset,
            Field::ImportNamedSymbolTableOffset,
            Field::ImportIndexedSymbolTableOffset,
            Field::ImportAnonymousSymbolTableOffset,
            Field::ImportStringsOffset,
            Field::StaticAnonymousSymbolTableOffset,
            Field::InternalRelocationTableOffset,
            Field::StaticRelocationTableOffset,
            Field::DataOffset,
            Field::FileSize,
        ];
        let mut prev = self.get(mem, OFFSET_ORDER[0]);
        for &f in &OFFSET_ORDER[1..] {
            let cur = self.get(mem, f);
            if cur < prev {
                return err;
            }
            prev = cur;
        }

        let name_off = self.get(mem, Field::NameOffset);
        if name_off != 0 {
            self.set(mem, Field::NameOffset, name_off.wrapping_add(self.base));
        }
        let mut field = Field::CodeOffset as u32;
        while field < FIX0_BARRIER {
            let off = self.get_idx(mem, field);
            if off != 0 {
                self.set_idx(mem, field, off.wrapping_add(self.base));
            }
            field += 2;
        }

        let file_end = self.base.wrapping_add(cro_size);
        let mut field = Field::CodeOffset as u32;
        let mut i = 0usize;
        while field < FIX0_BARRIER {
            let off = self.get_idx(mem, field);
            let cnt = self.get_idx(mem, field + 1);
            if off.saturating_add(cnt.saturating_mul(ENTRY_SIZES[i])) > file_end {
                return err;
            }
            field += 2;
            i += 1;
        }
        RESULT_SUCCESS
    }

    fn verify_str_table(mem: &mut Memory3ds, addr: u32, size: u32) -> u32 {
        if size != 0 && mem.read8(addr.wrapping_add(size - 1)) != 0 {
            return cro_format_error(0x0B);
        }
        RESULT_SUCCESS
    }

    #[allow(clippy::too_many_arguments)]
    fn rebase(
        &self,
        mem: &mut Memory3ds,
        crs_addr: u32,
        cro_size: u32,
        data_addr: u32,
        data_size: u32,
        bss_addr: u32,
        bss_size: u32,
        is_crs: bool,
    ) -> u32 {
        let rc = self.rebase_header(mem, cro_size);
        if rc != RESULT_SUCCESS {
            return rc;
        }
        let mname_off = self.get(mem, Field::ModuleNameOffset);
        let mname_sz = self.get(mem, Field::ModuleNameSize);
        let rc = Self::verify_str_table(mem, mname_off, mname_sz);
        if rc != RESULT_SUCCESS {
            return rc;
        }

        // Rebase segment table
        let mut prev_data_seg = 0u32;
        if !is_crs {
            let seg_num = self.get(mem, Field::SegmentNum);
            for i in 0..seg_num {
                let (mut off, sz, ty) = self.read_segment(mem, i);
                if ty == 2 {
                    // Data
                    if sz != 0 {
                        if sz > data_size {
                            return ERROR_BUFFER_TOO_SMALL;
                        }
                        prev_data_seg = off;
                        off = data_addr;
                    }
                } else if ty == 3 {
                    // BSS
                    if sz != 0 {
                        if sz > bss_size {
                            return ERROR_BUFFER_TOO_SMALL;
                        }
                        off = bss_addr;
                    }
                } else if off != 0 {
                    off = off.wrapping_add(self.base);
                    if off > self.base.wrapping_add(cro_size) {
                        return cro_format_error(0x19);
                    }
                }
                self.write_segment(mem, i, off, sz, ty);
            }
            prev_data_seg = prev_data_seg.wrapping_add(self.base);
        }

        // Rebase ExportNamedSymbolTable
        let exp_str_off = self.get(mem, Field::ExportStringsOffset);
        let exp_str_end = exp_str_off.wrapping_add(self.get(mem, Field::ExportStringsSize));
        let exp_num = self.get(mem, Field::ExportNamedSymbolNum);
        let exp_base = self.get(mem, Field::ExportNamedSymbolTableOffset);
        for i in 0..exp_num {
            let a = exp_base.wrapping_add(i * 8);
            let mut name_off = mem.read32(a);
            if name_off != 0 {
                name_off = name_off.wrapping_add(self.base);
                if name_off < exp_str_off || name_off >= exp_str_end {
                    return cro_format_error(0x11);
                }
                mem.write32(a, name_off);
            }
        }

        // Verify ExportTreeTable
        let tree_num = self.get(mem, Field::ExportTreeNum);
        let tree_base = self.get(mem, Field::ExportTreeTableOffset);
        for i in 0..tree_num {
            let a = tree_base.wrapping_add(i * 8);
            let left = (mem.read16(a + 2) & 0x7FFF) as u32;
            let right = (mem.read16(a + 4) & 0x7FFF) as u32;
            if left >= tree_num || right >= tree_num {
                return cro_format_error(0x11);
            }
        }
        let exp_str_sz = self.get(mem, Field::ExportStringsSize);
        let rc = Self::verify_str_table(mem, exp_str_off, exp_str_sz);
        if rc != RESULT_SUCCESS {
            return rc;
        }

        // Rebase ImportModuleTable
        let imp_str_off = self.get(mem, Field::ImportStringsOffset);
        let imp_str_end = imp_str_off.wrapping_add(self.get(mem, Field::ImportStringsSize));
        let imp_idx_off = self.get(mem, Field::ImportIndexedSymbolTableOffset);
        let imp_idx_end = imp_idx_off.wrapping_add(self.get(mem, Field::ImportIndexedSymbolNum) * 8);
        let imp_anon_off = self.get(mem, Field::ImportAnonymousSymbolTableOffset);
        let imp_anon_end = imp_anon_off.wrapping_add(self.get(mem, Field::ImportAnonymousSymbolNum) * 8);
        let imp_mod_num = self.get(mem, Field::ImportModuleNum);
        let imp_mod_base = self.get(mem, Field::ImportModuleTableOffset);
        for i in 0..imp_mod_num {
            let a = imp_mod_base.wrapping_add(i * 20);
            let mut n = mem.read32(a);
            if n != 0 {
                n = n.wrapping_add(self.base);
                if n < imp_str_off || n >= imp_str_end {
                    return cro_format_error(0x18);
                }
                mem.write32(a, n);
            }
            let mut idx_t = mem.read32(a + 4);
            if idx_t != 0 {
                idx_t = idx_t.wrapping_add(self.base);
                if idx_t < imp_idx_off || idx_t > imp_idx_end {
                    return cro_format_error(0x18);
                }
                mem.write32(a + 4, idx_t);
            }
            let mut anon_t = mem.read32(a + 12);
            if anon_t != 0 {
                anon_t = anon_t.wrapping_add(self.base);
                if anon_t < imp_anon_off || anon_t > imp_anon_end {
                    return cro_format_error(0x18);
                }
                mem.write32(a + 12, anon_t);
            }
        }

        // ResetExternalRelocations
        let ext_rel_num = self.get(mem, Field::ExternalRelocationNum);
        if ext_rel_num > 0 {
            let ext_rel_base = self.get(mem, Field::ExternalRelocationTableOffset);
            let last_flags = mem.read32(ext_rel_base.wrapping_add((ext_rel_num - 1) * 12 + 4));
            if ((last_flags >> 8) & 0xFF) == 0 {
                return cro_format_error(0x12);
            }
            let unres_tag = self.get(mem, Field::OnUnresolvedSegmentTag);
        let unresolved = self.segment_tag_to_addr(mem, unres_tag);
            let mut batch_begin = true;
            for i in 0..ext_rel_num {
                let a = ext_rel_base.wrapping_add(i * 12);
                let tag = mem.read32(a);
                let flags = mem.read32(a + 4);
                let rel_type = (flags & 0xFF) as u8;
                let is_end = ((flags >> 8) & 0xFF) != 0;
                let addend = mem.read32(a + 8);
                let target = self.segment_tag_to_addr(mem, tag);
                if target == 0 {
                    return cro_format_error(0x12);
                }
                let rc = Self::apply_relocation(mem, target, rel_type, addend, unresolved, target);
                if rc != RESULT_SUCCESS {
                    return rc;
                }
                if batch_begin {
                    mem.write8(a + 6, 0);
                }
                batch_begin = is_end;
            }
        }

        let ext_rel_off = self.get(mem, Field::ExternalRelocationTableOffset);
        let ext_rel_end = ext_rel_off.wrapping_add(ext_rel_num * 12);

        // Rebase ImportNamedSymbolTable
        let imp_named_num = self.get(mem, Field::ImportNamedSymbolNum);
        let imp_named_base = self.get(mem, Field::ImportNamedSymbolTableOffset);
        for i in 0..imp_named_num {
            let a = imp_named_base.wrapping_add(i * 8);
            let mut n = mem.read32(a);
            if n != 0 {
                n = n.wrapping_add(self.base);
                if n < imp_str_off || n >= imp_str_end {
                    return cro_format_error(0x1B);
                }
                mem.write32(a, n);
            }
            let mut b = mem.read32(a + 4);
            if b != 0 {
                b = b.wrapping_add(self.base);
                if b < ext_rel_off || b > ext_rel_end {
                    return cro_format_error(0x1B);
                }
                mem.write32(a + 4, b);
            }
        }

        // Rebase ImportIndexedSymbolTable
        let imp_idx_num = self.get(mem, Field::ImportIndexedSymbolNum);
        for i in 0..imp_idx_num {
            let a = imp_idx_off.wrapping_add(i * 8);
            let mut b = mem.read32(a + 4);
            if b != 0 {
                b = b.wrapping_add(self.base);
                if b < ext_rel_off || b > ext_rel_end {
                    return cro_format_error(0x14);
                }
                mem.write32(a + 4, b);
            }
        }

        // Rebase ImportAnonymousSymbolTable
        let imp_anon_num = self.get(mem, Field::ImportAnonymousSymbolNum);
        for i in 0..imp_anon_num {
            let a = imp_anon_off.wrapping_add(i * 8);
            let mut b = mem.read32(a + 4);
            if b != 0 {
                b = b.wrapping_add(self.base);
                if b < ext_rel_off || b > ext_rel_end {
                    return cro_format_error(0x17);
                }
                mem.write32(a + 4, b);
            }
        }

        let imp_str_sz = self.get(mem, Field::ImportStringsSize);
        let rc = Self::verify_str_table(mem, imp_str_off, imp_str_sz);
        if rc != RESULT_SUCCESS {
            return rc;
        }

        // ApplyStaticAnonymousSymbolToCRS
        if !is_crs {
            let stat_num = self.get(mem, Field::StaticAnonymousSymbolNum);
            let stat_base = self.get(mem, Field::StaticAnonymousSymbolTableOffset);
            let stat_rel_off = self.get(mem, Field::StaticRelocationTableOffset);
            let stat_rel_end = stat_rel_off.wrapping_add(self.get(mem, Field::StaticRelocationNum) * 12);
            let crs = CroHelper { base: crs_addr };
            for i in 0..stat_num {
                let a = stat_base.wrapping_add(i * 8);
                let sym_tag = mem.read32(a);
                let batch = mem.read32(a + 4).wrapping_add(self.base);
                if batch < stat_rel_off || batch > stat_rel_end {
                    return cro_format_error(0x16);
                }
                let sym_addr = self.segment_tag_to_addr(mem, sym_tag);
                let rc = crs.apply_relocation_batch(mem, batch, sym_addr, false);
                if rc != RESULT_SUCCESS {
                    return rc;
                }
            }
        }

        // ApplyInternalRelocations
        let seg_num = self.get(mem, Field::SegmentNum);
        let int_rel_num = self.get(mem, Field::InternalRelocationNum);
        let int_rel_base = self.get(mem, Field::InternalRelocationTableOffset);
        for i in 0..int_rel_num {
            let a = int_rel_base.wrapping_add(i * 12);
            let target_tag = mem.read32(a);
            let flags = mem.read32(a + 4);
            let rel_type = (flags & 0xFF) as u8;
            let sym_seg = ((flags >> 8) & 0xFF) as u32;
            let addend = mem.read32(a + 8);
            let target_b = self.segment_tag_to_addr(mem, target_tag);
            if target_b == 0 {
                return cro_format_error(0x15);
            }
            let target_seg_idx = target_tag & 0xF;
            let (_, _, target_seg_ty) = self.read_segment(mem, target_seg_idx);
            let target = if target_seg_ty == 2 {
                prev_data_seg.wrapping_add(target_tag >> 4)
            } else {
                target_b
            };
            if sym_seg >= seg_num {
                return cro_format_error(0x15);
            }
            let (sym_seg_off, _, _) = self.read_segment(mem, sym_seg);
            let rc = Self::apply_relocation(mem, target, rel_type, addend, sym_seg_off, target_b);
            if rc != RESULT_SUCCESS {
                return rc;
            }
        }

        // ApplyExitRelocations (__aeabi_atexit -> nnroAeabiAtexit_)
        if !is_crs {
            let imp_str_sz = self.get(mem, Field::ImportStringsSize) as usize;
            for i in 0..imp_named_num {
                let a = imp_named_base.wrapping_add(i * 8);
                let name_off = mem.read32(a);
                let batch = mem.read32(a + 4);
                if mem.read_cstr(name_off, imp_str_sz) == "__aeabi_atexit" {
                    let mut cur = crs_addr;
                    while cur != 0 {
                        let src = CroHelper { base: cur };
                        let sym = src.find_export_named_symbol(mem, "nnroAeabiAtexit_");
                        if sym != 0 {
                            let rc = self.apply_relocation_batch(mem, batch, sym, false);
                            if rc != RESULT_SUCCESS {
                                return rc;
                            }
                            break;
                        }
                        cur = src.get(mem, Field::NextCro);
                    }
                }
            }
        }

        RESULT_SUCCESS
    }

    fn unrebase(&self, mem: &mut Memory3ds, is_crs: bool) {
        let imp_anon_off = self.get(mem, Field::ImportAnonymousSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportAnonymousSymbolNum) {
            let a = imp_anon_off.wrapping_add(i * 8);
            let b = mem.read32(a + 4);
            if b != 0 {
                mem.write32(a + 4, b.wrapping_sub(self.base));
            }
        }
        let imp_idx_off = self.get(mem, Field::ImportIndexedSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportIndexedSymbolNum) {
            let a = imp_idx_off.wrapping_add(i * 8);
            let b = mem.read32(a + 4);
            if b != 0 {
                mem.write32(a + 4, b.wrapping_sub(self.base));
            }
        }
        let imp_named_base = self.get(mem, Field::ImportNamedSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportNamedSymbolNum) {
            let a = imp_named_base.wrapping_add(i * 8);
            let n = mem.read32(a);
            if n != 0 {
                mem.write32(a, n.wrapping_sub(self.base));
            }
            let b = mem.read32(a + 4);
            if b != 0 {
                mem.write32(a + 4, b.wrapping_sub(self.base));
            }
        }
        let imp_mod_base = self.get(mem, Field::ImportModuleTableOffset);
        for i in 0..self.get(mem, Field::ImportModuleNum) {
            let a = imp_mod_base.wrapping_add(i * 20);
            for off in [0u32, 4, 12] {
                let v = mem.read32(a + off);
                if v != 0 {
                    mem.write32(a + off, v.wrapping_sub(self.base));
                }
            }
        }
        let exp_base = self.get(mem, Field::ExportNamedSymbolTableOffset);
        for i in 0..self.get(mem, Field::ExportNamedSymbolNum) {
            let a = exp_base.wrapping_add(i * 8);
            let n = mem.read32(a);
            if n != 0 {
                mem.write32(a, n.wrapping_sub(self.base));
            }
        }
        if !is_crs {
            for i in 0..self.get(mem, Field::SegmentNum) {
                let (mut off, sz, ty) = self.read_segment(mem, i);
                if ty == 3 {
                    off = 0;
                } else if off != 0 {
                    off = off.wrapping_sub(self.base);
                }
                self.write_segment(mem, i, off, sz, ty);
            }
        }
        self.set(mem, Field::NextCro, 0);
        self.set(mem, Field::PreviousCro, 0);
        self.set(mem, Field::FixedSize, 0);
        let n = self.get(mem, Field::NameOffset);
        if n != 0 {
            self.set(mem, Field::NameOffset, n.wrapping_sub(self.base));
        }
        let mut field = Field::CodeOffset as u32;
        while field < FIX0_BARRIER {
            let off = self.get_idx(mem, field);
            if off != 0 {
                self.set_idx(mem, field, off.wrapping_sub(self.base));
            }
            field += 2;
        }
    }

    fn apply_import_named_symbol(&self, mem: &mut Memory3ds, crs_addr: u32) -> u32 {
        let imp_str_sz = self.get(mem, Field::ImportStringsSize) as usize;
        let num = self.get(mem, Field::ImportNamedSymbolNum);
        let base = self.get(mem, Field::ImportNamedSymbolTableOffset);
        for i in 0..num {
            let a = base.wrapping_add(i * 8);
            let name_off = mem.read32(a);
            let batch = mem.read32(a + 4);
            if mem.read8(batch.wrapping_add(6)) == 0 {
                let sym_name = mem.read_cstr(name_off, imp_str_sz);
                let mut cur = crs_addr;
                while cur != 0 {
                    let src = CroHelper { base: cur };
                    let sym_addr = src.find_export_named_symbol(mem, &sym_name);
                    if sym_addr != 0 {
                        let rc = self.apply_relocation_batch(mem, batch, sym_addr, false);
                        if rc != RESULT_SUCCESS {
                            return rc;
                        }
                        break;
                    }
                    cur = src.get(mem, Field::NextCro);
                }
            }
        }
        RESULT_SUCCESS
    }

    fn apply_module_import(&self, mem: &mut Memory3ds, crs_addr: u32) -> u32 {
        let imp_str_sz = self.get(mem, Field::ImportStringsSize) as usize;
        let mod_num = self.get(mem, Field::ImportModuleNum);
        let mod_base = self.get(mem, Field::ImportModuleTableOffset);
        for i in 0..mod_num {
            let a = mod_base.wrapping_add(i * 20);
            let name_off = mem.read32(a);
            let idx_off = mem.read32(a + 4);
            let idx_num = mem.read32(a + 8);
            let anon_off = mem.read32(a + 12);
            let anon_num = mem.read32(a + 16);
            let want_name = mem.read_cstr(name_off, imp_str_sz);

            let mut cur = crs_addr;
            while cur != 0 {
                let src = CroHelper { base: cur };
                if src.module_name(mem) == want_name {
                    let src_exp_idx_base = src.get(mem, Field::ExportIndexedSymbolTableOffset);
                    for j in 0..idx_num {
                        let im_a = idx_off.wrapping_add(j * 8);
                        let im_idx = mem.read32(im_a);
                        let batch = mem.read32(im_a + 4);
                        let sym_tag = mem.read32(src_exp_idx_base.wrapping_add(im_idx * 4));
                        let sym_addr = src.segment_tag_to_addr(mem, sym_tag);
                        let rc = self.apply_relocation_batch(mem, batch, sym_addr, false);
                        if rc != RESULT_SUCCESS {
                            return rc;
                        }
                    }
                    for j in 0..anon_num {
                        let im_a = anon_off.wrapping_add(j * 8);
                        let sym_tag = mem.read32(im_a);
                        let batch = mem.read32(im_a + 4);
                        let sym_addr = src.segment_tag_to_addr(mem, sym_tag);
                        let rc = self.apply_relocation_batch(mem, batch, sym_addr, false);
                        if rc != RESULT_SUCCESS {
                            return rc;
                        }
                    }
                    break;
                }
                cur = src.get(mem, Field::NextCro);
            }
        }
        RESULT_SUCCESS
    }

    fn apply_export_to_target(&self, mem: &mut Memory3ds, target: CroHelper) -> u32 {
        // Export named symbols
        let t_imp_sz = target.get(mem, Field::ImportStringsSize) as usize;
        let t_imp_num = target.get(mem, Field::ImportNamedSymbolNum);
        let t_imp_base = target.get(mem, Field::ImportNamedSymbolTableOffset);
        for i in 0..t_imp_num {
            let a = t_imp_base.wrapping_add(i * 8);
            let name_off = mem.read32(a);
            let batch = mem.read32(a + 4);
            if mem.read8(batch.wrapping_add(6)) == 0 {
                let sym_name = mem.read_cstr(name_off, t_imp_sz);
                let sym_addr = self.find_export_named_symbol(mem, &sym_name);
                if sym_addr != 0 {
                    let rc = target.apply_relocation_batch(mem, batch, sym_addr, false);
                    if rc != RESULT_SUCCESS {
                        return rc;
                    }
                }
            }
        }
        // Export indexed & anonymous module symbols
        let my_name = self.module_name(mem);
        let t_mod_num = target.get(mem, Field::ImportModuleNum);
        let t_mod_base = target.get(mem, Field::ImportModuleTableOffset);
        let my_exp_idx_base = self.get(mem, Field::ExportIndexedSymbolTableOffset);
        for i in 0..t_mod_num {
            let a = t_mod_base.wrapping_add(i * 20);
            let name_off = mem.read32(a);
            if mem.read_cstr(name_off, t_imp_sz) != my_name {
                continue;
            }
            let idx_off = mem.read32(a + 4);
            let idx_num = mem.read32(a + 8);
            let anon_off = mem.read32(a + 12);
            let anon_num = mem.read32(a + 16);
            for j in 0..idx_num {
                let im_a = idx_off.wrapping_add(j * 8);
                let im_idx = mem.read32(im_a);
                let batch = mem.read32(im_a + 4);
                let sym_tag = mem.read32(my_exp_idx_base.wrapping_add(im_idx * 4));
                let sym_addr = self.segment_tag_to_addr(mem, sym_tag);
                let rc = target.apply_relocation_batch(mem, batch, sym_addr, false);
                if rc != RESULT_SUCCESS {
                    return rc;
                }
            }
            for j in 0..anon_num {
                let im_a = anon_off.wrapping_add(j * 8);
                let sym_tag = mem.read32(im_a);
                let batch = mem.read32(im_a + 4);
                let sym_addr = self.segment_tag_to_addr(mem, sym_tag);
                let rc = target.apply_relocation_batch(mem, batch, sym_addr, false);
                if rc != RESULT_SUCCESS {
                    return rc;
                }
            }
        }
        RESULT_SUCCESS
    }

    fn link(&self, mem: &mut Memory3ds, crs_addr: u32, link_on_load_bug_fix: bool) -> u32 {
        let mut saved_data_off = 0u32;
        let has_data_seg = link_on_load_bug_fix && self.get(mem, Field::SegmentNum) > 2;
        if has_data_seg {
            let (off, sz, ty) = self.read_segment(mem, 2);
            if ty == 2 {
                saved_data_off = off;
                let data_off = self.get(mem, Field::DataOffset);
                self.write_segment(mem, 2, data_off, sz, ty);
            }
        }

        let mut rc = self.apply_import_named_symbol(mem, crs_addr);
        if rc == RESULT_SUCCESS {
            rc = self.apply_module_import(mem, crs_addr);
        }

        if has_data_seg && saved_data_off != 0 {
            let (_, sz, ty) = self.read_segment(mem, 2);
            self.write_segment(mem, 2, saved_data_off, sz, ty);
        }
        if rc != RESULT_SUCCESS {
            return rc;
        }

        let mut cur = crs_addr;
        while cur != 0 {
            let target = CroHelper { base: cur };
            let rc = self.apply_export_to_target(mem, target);
            if rc != RESULT_SUCCESS {
                return rc;
            }
            cur = target.get(mem, Field::NextCro);
        }
        RESULT_SUCCESS
    }

    fn unlink(&self, mem: &mut Memory3ds, crs_addr: u32) -> u32 {
        let unres_tag = self.get(mem, Field::OnUnresolvedSegmentTag);
        let unresolved = self.segment_tag_to_addr(mem, unres_tag);
        let imp_named_base = self.get(mem, Field::ImportNamedSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportNamedSymbolNum) {
            let batch = mem.read32(imp_named_base.wrapping_add(i * 8 + 4));
            let rc = self.apply_relocation_batch(mem, batch, unresolved, true);
            if rc != RESULT_SUCCESS {
                return rc;
            }
        }
        let imp_idx_base = self.get(mem, Field::ImportIndexedSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportIndexedSymbolNum) {
            let batch = mem.read32(imp_idx_base.wrapping_add(i * 8 + 4));
            let rc = self.apply_relocation_batch(mem, batch, unresolved, true);
            if rc != RESULT_SUCCESS {
                return rc;
            }
        }
        let imp_anon_base = self.get(mem, Field::ImportAnonymousSymbolTableOffset);
        for i in 0..self.get(mem, Field::ImportAnonymousSymbolNum) {
            let batch = mem.read32(imp_anon_base.wrapping_add(i * 8 + 4));
            let rc = self.apply_relocation_batch(mem, batch, unresolved, true);
            if rc != RESULT_SUCCESS {
                return rc;
            }
        }

        let my_name = self.module_name(mem);
        let mut cur = crs_addr;
        while cur != 0 {
            let target = CroHelper { base: cur };
            let t_unres_tag = target.get(mem, Field::OnUnresolvedSegmentTag);
            let t_unres = target.segment_tag_to_addr(mem, t_unres_tag);
            let t_imp_sz = target.get(mem, Field::ImportStringsSize) as usize;
            let t_named_base = target.get(mem, Field::ImportNamedSymbolTableOffset);
            for i in 0..target.get(mem, Field::ImportNamedSymbolNum) {
                let a = t_named_base.wrapping_add(i * 8);
                let name_off = mem.read32(a);
                let batch = mem.read32(a + 4);
                if mem.read8(batch.wrapping_add(6)) != 0 {
                    let sym_name = mem.read_cstr(name_off, t_imp_sz);
                    if self.find_export_named_symbol(mem, &sym_name) != 0 {
                        let rc = target.apply_relocation_batch(mem, batch, t_unres, true);
                        if rc != RESULT_SUCCESS {
                            return rc;
                        }
                    }
                }
            }
            let t_mod_base = target.get(mem, Field::ImportModuleTableOffset);
            for i in 0..target.get(mem, Field::ImportModuleNum) {
                let a = t_mod_base.wrapping_add(i * 20);
                let name_off = mem.read32(a);
                if mem.read_cstr(name_off, t_imp_sz) != my_name {
                    continue;
                }
                let idx_off = mem.read32(a + 4);
                let idx_num = mem.read32(a + 8);
                let anon_off = mem.read32(a + 12);
                let anon_num = mem.read32(a + 16);
                for j in 0..idx_num {
                    let batch = mem.read32(idx_off.wrapping_add(j * 8 + 4));
                    let rc = target.apply_relocation_batch(mem, batch, t_unres, true);
                    if rc != RESULT_SUCCESS {
                        return rc;
                    }
                }
                for j in 0..anon_num {
                    let batch = mem.read32(anon_off.wrapping_add(j * 8 + 4));
                    let rc = target.apply_relocation_batch(mem, batch, t_unres, true);
                    if rc != RESULT_SUCCESS {
                        return rc;
                    }
                }
            }
            cur = target.get(mem, Field::NextCro);
        }
        RESULT_SUCCESS
    }

    fn clear_relocations(&self, mem: &mut Memory3ds) -> u32 {
        let ext_num = self.get(mem, Field::ExternalRelocationNum);
        let ext_base = self.get(mem, Field::ExternalRelocationTableOffset);
        let mut batch_begin = true;
        for i in 0..ext_num {
            let a = ext_base.wrapping_add(i * 12);
            let tag = mem.read32(a);
            let flags = mem.read32(a + 4);
            let rel_type = (flags & 0xFF) as u8;
            let is_end = ((flags >> 8) & 0xFF) != 0;
            let target = self.segment_tag_to_addr(mem, tag);
            if target == 0 {
                return cro_format_error(0x12);
            }
            let rc = Self::clear_relocation(mem, target, rel_type);
            if rc != RESULT_SUCCESS {
                return rc;
            }
            if batch_begin {
                mem.write8(a + 6, 0);
            }
            batch_begin = is_end;
        }

        let int_num = self.get(mem, Field::InternalRelocationNum);
        let int_base = self.get(mem, Field::InternalRelocationTableOffset);
        for i in 0..int_num {
            let a = int_base.wrapping_add(i * 12);
            let tag = mem.read32(a);
            let rel_type = (mem.read32(a + 4) & 0xFF) as u8;
            let target = self.segment_tag_to_addr(mem, tag);
            if target == 0 {
                return cro_format_error(0x15);
            }
            let rc = Self::clear_relocation(mem, target, rel_type);
            if rc != RESULT_SUCCESS {
                return rc;
            }
        }
        RESULT_SUCCESS
    }

    fn register(&self, mem: &mut Memory3ds, crs_addr: u32, auto_link: bool) {
        let crs = CroHelper { base: crs_addr };
        let head_addr = if auto_link {
            crs.get(mem, Field::NextCro)
        } else {
            crs.get(mem, Field::PreviousCro)
        };
        if head_addr != 0 {
            let head = CroHelper { base: head_addr };
            let tail = CroHelper {
                base: head.get(mem, Field::PreviousCro),
            };
            self.set(mem, Field::PreviousCro, tail.base);
            tail.set(mem, Field::NextCro, self.base);
            head.set(mem, Field::PreviousCro, self.base);
        } else {
            self.set(mem, Field::PreviousCro, self.base);
            if auto_link {
                crs.set(mem, Field::NextCro, self.base);
            } else {
                crs.set(mem, Field::PreviousCro, self.base);
            }
        }
        self.set(mem, Field::NextCro, 0);
    }

    fn unregister(&self, mem: &mut Memory3ds, crs_addr: u32) {
        let crs = CroHelper { base: crs_addr };
        let next_head_addr = crs.get(mem, Field::NextCro);
        let prev_head_addr = crs.get(mem, Field::PreviousCro);
        let next_addr = self.get(mem, Field::NextCro);
        let prev_addr = self.get(mem, Field::PreviousCro);

        if self.base == next_head_addr || self.base == prev_head_addr {
            if next_addr != 0 {
                CroHelper { base: next_addr }.set(mem, Field::PreviousCro, prev_addr);
            }
            if self.base == prev_head_addr {
                crs.set(mem, Field::PreviousCro, next_addr);
            } else {
                crs.set(mem, Field::NextCro, next_addr);
            }
        } else if next_addr != 0 {
            CroHelper { base: prev_addr }.set(mem, Field::NextCro, next_addr);
            CroHelper { base: next_addr }.set(mem, Field::PreviousCro, prev_addr);
        } else {
            CroHelper { base: prev_addr }.set(mem, Field::NextCro, 0);
            if next_head_addr != 0
                && (CroHelper { base: next_head_addr }).get(mem, Field::PreviousCro) == self.base
            {
                (CroHelper { base: next_head_addr }).set(mem, Field::PreviousCro, prev_addr);
            } else if prev_head_addr != 0
                && (CroHelper { base: prev_head_addr }).get(mem, Field::PreviousCro) == self.base
            {
                (CroHelper { base: prev_head_addr }).set(mem, Field::PreviousCro, prev_addr);
            }
        }
        self.set(mem, Field::NextCro, 0);
        self.set(mem, Field::PreviousCro, 0);
    }

    fn fix(&self, mem: &mut Memory3ds, fix_level: u32) -> u32 {
        let level = (fix_level as usize).min(3);
        let mut end = self.base.wrapping_add(CRO_HEADER_SIZE);
        let code_end = self.get(mem, Field::CodeOffset).wrapping_add(self.get(mem, Field::CodeSize));
        if code_end > end {
            end = code_end;
        }
        let mut entry_i = 2usize;
        let mut field = Field::ModuleNameOffset as u32;
        while field < FIX_BARRIERS[level] {
            let f_end = self
                .get_idx(mem, field)
                .wrapping_add(self.get_idx(mem, field + 1).wrapping_mul(ENTRY_SIZES[entry_i]));
            if f_end > end {
                end = f_end;
            }
            entry_i += 1;
            field += 2;
        }
        if level != 0 {
            self.set(mem, Field::Magic, MAGIC_FIXD);
            let mut f = FIX_BARRIERS[level];
            while f < FIX0_BARRIER {
                self.set_idx(mem, f, end);
                self.set_idx(mem, f + 1, 0);
                f += 2;
            }
        }
        let aligned_end = (end.wrapping_add(PAGE_MASK)) & !PAGE_MASK;
        let fixed_size = aligned_end.wrapping_sub(self.base);
        self.set(mem, Field::FixedSize, fixed_size);
        fixed_size
    }
}

impl LdrRoState {
    pub fn handle_ipc(
        &mut self,
        tid: u32,
        cmd_id: u32,
        ipc: u32,
        mem: &mut Memory3ds,
    ) -> String {
        match cmd_id {
            0x0001 => {
                // Initialize(crs_buf_ptr, crs_size, crs_addr, copy_desc, proc_h)
                let crs_buf = mem.read32(ipc + 4);
                let crs_size = mem.read32(ipc + 8);
                let crs_addr = mem.read32(ipc + 12);
                let rc = if self.loaded_crs != 0 {
                    ERROR_ALREADY_INITIALIZED
                } else if crs_size < CRO_HEADER_SIZE {
                    ERROR_BUFFER_TOO_SMALL
                } else if (crs_buf & PAGE_MASK) != 0 || (crs_addr & PAGE_MASK) != 0 {
                    ERROR_MISALIGNED_ADDRESS
                } else if (crs_size & PAGE_MASK) != 0 {
                    ERROR_MISALIGNED_SIZE
                } else if crs_addr < CODE_BASE || crs_addr.saturating_add(crs_size) > PROCESS_IMAGE_VADDR_END {
                    ERROR_ILLEGAL_ADDRESS
                } else {
                    mem.map_region_from_vaddr(crs_addr, crs_buf, crs_size);
                    let crs = CroHelper { base: crs_addr };
                    crs.init_crs(mem);
                    let r = crs.rebase(mem, 0, crs_size, 0, 0, 0, 0, true);
                    if r == RESULT_SUCCESS {
                        self.loaded_crs = crs_addr;
                    } else {
                        mem.unmap_region_to_vaddr(crs_addr, crs_buf, crs_size);
                    }
                    r
                };
                mem.write32(ipc, 0x0001_0040);
                mem.write32(ipc + 4, rc);
                format!("T{tid} ldr:ro::Initialize(crs={crs_addr:#x}, sz={crs_size:#x}) -> {rc:#x}")
            }
            0x0002 | 0x0003 => {
                // LoadCRR / UnloadCRR (hash verification bypassed)
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                format!("T{tid} ldr:ro::{}(OK)", if cmd_id == 2 { "LoadCRR" } else { "UnloadCRR" })
            }
            0x0004 | 0x0009 => {
                // LoadCRO / LoadCRO_New
                let bug_fix = cmd_id == 0x0009;
                let cro_buf = mem.read32(ipc + 4);
                let cro_addr = mem.read32(ipc + 8);
                let cro_size = mem.read32(ipc + 12);
                let data_addr = mem.read32(ipc + 16);
                let zero = mem.read32(ipc + 20);
                let data_size = mem.read32(ipc + 24);
                let bss_addr = mem.read32(ipc + 28);
                let bss_size = mem.read32(ipc + 32);
                let auto_link = mem.read32(ipc + 36) != 0;
                let fix_level = mem.read32(ipc + 40);

                let (rc, fix_size, name) = if self.loaded_crs == 0 {
                    (ERROR_NOT_INITIALIZED, 0, String::new())
                } else if cro_size < CRO_HEADER_SIZE {
                    (ERROR_BUFFER_TOO_SMALL, 0, String::new())
                } else if (cro_buf & PAGE_MASK) != 0 || (cro_addr & PAGE_MASK) != 0 {
                    (ERROR_MISALIGNED_ADDRESS, 0, String::new())
                } else if (cro_size & PAGE_MASK) != 0 {
                    (ERROR_MISALIGNED_SIZE, 0, String::new())
                } else if cro_addr < CODE_BASE || cro_addr.saturating_add(cro_size) > PROCESS_IMAGE_VADDR_END {
                    (ERROR_ILLEGAL_ADDRESS, 0, String::new())
                } else if zero != 0 {
                    (cro_format_error(29), 0, String::new())
                } else {
                    mem.map_region_from_vaddr(cro_addr, cro_buf, cro_size);
                    let cro = CroHelper { base: cro_addr };
                    let r1 = cro.rebase(
                        mem,
                        self.loaded_crs,
                        cro_size,
                        data_addr,
                        data_size,
                        bss_addr,
                        bss_size,
                        false,
                    );
                    if r1 != RESULT_SUCCESS {
                        mem.unmap_region_to_vaddr(cro_addr, cro_buf, cro_size);
                        (r1, 0, String::new())
                    } else {
                        let r2 = cro.link(mem, self.loaded_crs, bug_fix);
                        if r2 != RESULT_SUCCESS {
                            mem.unmap_region_to_vaddr(cro_addr, cro_buf, cro_size);
                            (r2, 0, String::new())
                        } else {
                            let mname = cro.module_name(mem);
                            cro.register(mem, self.loaded_crs, auto_link);
                            let fsz = cro.fix(mem, fix_level);
                            if fsz < cro_size {
                                mem.unmap_region_to_vaddr(
                                    cro_addr.wrapping_add(fsz),
                                    cro_buf.wrapping_add(fsz),
                                    cro_size - fsz,
                                );
                            }
                            (RESULT_SUCCESS, fsz, mname)
                        }
                    }
                };
                mem.write32(ipc, (cmd_id << 16) | 0x0080);
                mem.write32(ipc + 4, rc);
                mem.write32(ipc + 8, fix_size);
                format!(
                    "T{tid} ldr:ro::LoadCRO{}('{}' @{cro_addr:#x} fix={fix_size:#x}) -> {rc:#x}",
                    if bug_fix { "_New" } else { "" },
                    name
                )
            }
            0x0005 => {
                // UnloadCRO(cro_addr, zero, cro_buf)
                let cro_addr = mem.read32(ipc + 4);
                let cro_buf = mem.read32(ipc + 12);
                let cro = CroHelper { base: cro_addr };
                let rc = if self.loaded_crs == 0 {
                    ERROR_NOT_INITIALIZED
                } else if (cro_addr & PAGE_MASK) != 0 {
                    ERROR_MISALIGNED_ADDRESS
                } else if !cro.is_loaded(mem) {
                    ERROR_NOT_LOADED
                } else {
                    let fixed_size = cro.get(mem, Field::FixedSize);
                    cro.unregister(mem, self.loaded_crs);
                    let mut r = cro.unlink(mem, self.loaded_crs);
                    if r == RESULT_SUCCESS && !cro.is_fixed(mem) {
                        r = cro.clear_relocations(mem);
                    }
                    if r == RESULT_SUCCESS {
                        cro.unrebase(mem, false);
                        mem.unmap_region_to_vaddr(cro_addr, cro_buf, fixed_size);
                    }
                    r
                };
                mem.write32(ipc, 0x0005_0040);
                mem.write32(ipc + 4, rc);
                format!("T{tid} ldr:ro::UnloadCRO({cro_addr:#x}) -> {rc:#x}")
            }
            0x0006 => {
                // LinkCRO(cro_addr)
                let cro_addr = mem.read32(ipc + 4);
                let cro = CroHelper { base: cro_addr };
                let rc = if self.loaded_crs == 0 {
                    ERROR_NOT_INITIALIZED
                } else if (cro_addr & PAGE_MASK) != 0 {
                    ERROR_MISALIGNED_ADDRESS
                } else if !cro.is_loaded(mem) {
                    ERROR_NOT_LOADED
                } else {
                    cro.link(mem, self.loaded_crs, false)
                };
                mem.write32(ipc, 0x0006_0040);
                mem.write32(ipc + 4, rc);
                format!("T{tid} ldr:ro::LinkCRO({cro_addr:#x}) -> {rc:#x}")
            }
            0x0007 => {
                // UnlinkCRO(cro_addr)
                let cro_addr = mem.read32(ipc + 4);
                let cro = CroHelper { base: cro_addr };
                let rc = if self.loaded_crs == 0 {
                    ERROR_NOT_INITIALIZED
                } else if (cro_addr & PAGE_MASK) != 0 {
                    ERROR_MISALIGNED_ADDRESS
                } else if !cro.is_loaded(mem) {
                    ERROR_NOT_LOADED
                } else {
                    cro.unlink(mem, self.loaded_crs)
                };
                mem.write32(ipc, 0x0007_0040);
                mem.write32(ipc + 4, rc);
                format!("T{tid} ldr:ro::UnlinkCRO({cro_addr:#x}) -> {rc:#x}")
            }
            0x0008 => {
                // Shutdown(crs_buf)
                let crs_buf = mem.read32(ipc + 4);
                let rc = if self.loaded_crs == 0 {
                    ERROR_NOT_INITIALIZED
                } else {
                    let crs = CroHelper { base: self.loaded_crs };
                    let sz = crs.get(mem, Field::FileSize);
                    crs.unrebase(mem, true);
                    mem.unmap_region_to_vaddr(self.loaded_crs, crs_buf, sz);
                    self.loaded_crs = 0;
                    RESULT_SUCCESS
                };
                mem.write32(ipc, 0x0008_0040);
                mem.write32(ipc + 4, rc);
                format!("T{tid} ldr:ro::Shutdown -> {rc:#x}")
            }
            _ => {
                mem.write32(ipc, (cmd_id << 16) | 0x0040);
                mem.write32(ipc + 4, RESULT_SUCCESS);
                format!("T{tid} ldr:ro cmd {cmd_id:#06x} (stubbed OK)")
            }
        }
    }
}

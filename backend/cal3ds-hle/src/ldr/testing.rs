// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ldr-ro`: CRO files made for the tests.

use super::cro::{HEADER_SIZE, field::*};
use cal3ds_api::regions::PAGE_SIZE;

/// Offset in a segment and number of the segment, as in the files.
pub const fn tag(segment: u32, offset: u32) -> u32 {
    offset << 4 | segment
}
pub const CODE_SEGMENT: u32 = 0;
pub const RODATA_SEGMENT: u32 = 1;
pub const DATA_SEGMENT: u32 = 2;
pub const BSS_SEGMENT: u32 = 3;
pub const ABSOLUTE: u8 = 2;
pub const RELATIVE: u8 = 3;

/// Where, type and addend of a relocation.
pub type Reloc = (u32, u8, u32);

#[derive(Clone, Default)]
pub struct Imports {
    pub module: String,
    /// Index of the symbol and who needs it.
    pub indexed: Vec<(u32, Vec<Reloc>)>,
    /// Place of the symbol and who needs it.
    pub anonymous: Vec<(u32, Vec<Reloc>)>,
}

#[derive(Clone, Default)]
pub struct Image {
    pub name: String,
    pub code: Vec<u32>,
    pub rodata: Vec<u32>,
    pub data: Vec<u32>,
    pub bss: u32,
    pub on_unresolved: u32,
    pub exports: Vec<(String, u32)>,
    pub indexed_exports: Vec<u32>,
    pub named_imports: Vec<(String, Vec<Reloc>)>,
    pub imports: Vec<Imports>,
    /// Where, type, segment of the symbol and addend.
    pub internal: Vec<(u32, u8, u8, u32)>,
    pub static_anonymous: Vec<(u32, Vec<Reloc>)>,
    /// Of the static module: where its segments are.
    pub placed: Option<[(u32, u32); 4]>,
}

fn add_batch(table: &mut Vec<u32>, start: u32, relocations: &[Reloc]) -> u32 {
    let batch = start + table.len() as u32 * 4;
    for (index, &(target, kind, addend)) in relocations.iter().enumerate() {
        let is_end = index + 1 == relocations.len();
        table.extend([target, u32::from(kind) | u32::from(is_end) << 8, addend]);
    }
    batch
}

/// Puts the tree for `names` (index and name) behind `nodes` and returns the child that leads to it. Inner nodes and
/// those where a search ends are apart.
fn add_tree(nodes: &mut Vec<[u16; 4]>, names: &[(u16, &[u8])]) -> u16 {
    let at = nodes.len() as u16;
    if let [(export, _)] = names {
        nodes.push([0, 0, 0, *export]);
        return at | 0x8000;
    }
    let bit_of = |name: &[u8], bit: u16| name.get(usize::from(bit / 8)).copied().unwrap_or(0) >> (bit % 8) & 1;
    let differs = |bit: &u16| names.iter().any(|(_, name)| bit_of(name, *bit) != bit_of(names[0].1, *bit));
    let bit = (0..=u16::MAX).find(differs).expect("names are different");
    let (right, left): (Vec<_>, Vec<_>) = names.iter().copied().partition(|(_, name)| bit_of(name, bit) != 0);
    nodes.push([bit, 0, 0, 0]);
    nodes[usize::from(at)][1] = add_tree(nodes, &left);
    nodes[usize::from(at)][2] = add_tree(nodes, &right);
    at
}

impl Image {
    /// The file, in whole pages.
    pub fn build(&self) -> Vec<u8> {
        let mut header = [0; END as usize];
        let mut file: Vec<u32> = vec![0; 0x180 / 4];
        let mut put = |field: u32, words: &[u32], count: usize| {
            header[field as usize] = file.len() as u32 * 4;
            header[field as usize + 1] = count as u32;
            file.extend(words);
            file.len() as u32 * 4
        };
        let strings = |names: &[&str]| {
            let mut bytes = Vec::new();
            let mut offsets = Vec::new();
            for name in names {
                offsets.push(bytes.len() as u32);
                bytes.extend(name.as_bytes());
                bytes.push(0);
            }
            let len = bytes.len();
            bytes.resize(len.next_multiple_of(4), 0);
            (bytemuck::pod_collect_to_vec::<u8, u32>(&bytes), offsets, len)
        };

        let code = [&self.code[..], &self.rodata].concat();
        let at = put(CODE, &code, code.len() * 4);
        let (words, _, len) = strings(&[&self.name]);
        let at_segments = put(MODULE_NAME, &words, len);
        assert_eq!(at, 0x180 + code.len() as u32 * 4);

        // The sizes of all tables are known, so their places are, too.
        let export_names: Vec<&str> = self.exports.iter().map(|(name, _)| name.as_str()).collect();
        let (export_strings, export_offsets, export_len) = strings(&export_names);
        let mut nodes = Vec::new();
        if !self.exports.is_empty() {
            let names: Vec<_> = (0..).zip(self.exports.iter().map(|(name, _)| name.as_bytes())).collect();
            nodes.push([0; 4]);
            nodes[0][1] = add_tree(&mut nodes, &names);
        }
        let at_named = at_segments + 4 * 12;
        let at_tree = at_named + self.exports.len() as u32 * 8;
        let at_indexed = at_tree + nodes.len() as u32 * 8;
        let at_strings = at_indexed + self.indexed_exports.len() as u32 * 4;
        let at_modules = at_strings + export_strings.len() as u32 * 4;
        let at_relocations = at_modules + self.imports.len() as u32 * 20;

        let mut relocations = Vec::new();
        let mut batch = |list: &[Reloc]| add_batch(&mut relocations, at_relocations, list);
        let named: Vec<u32> = self.named_imports.iter().map(|(_, list)| batch(list)).collect();
        let indexed: Vec<u32> =
            self.imports.iter().flat_map(|import| &import.indexed).flat_map(|(at, list)| [*at, batch(list)]).collect();
        let anonymous: Vec<u32> = self
            .imports
            .iter()
            .flat_map(|import| &import.anonymous)
            .flat_map(|(at, list)| [*at, batch(list)])
            .collect();
        let at_import_named = at_relocations + relocations.len() as u32 * 4;
        let at_import_indexed = at_import_named + named.len() as u32 * 8;
        let at_import_anonymous = at_import_indexed + indexed.len() as u32 * 4;
        let at_import_strings = at_import_anonymous + anonymous.len() as u32 * 4;
        let import_names: Vec<&str> = (self.named_imports.iter().map(|(name, _)| name.as_str()))
            .chain(self.imports.iter().map(|import| import.module.as_str()))
            .collect();
        let (import_strings, import_offsets, import_len) = strings(&import_names);
        let at_static = at_import_strings + import_strings.len() as u32 * 4;
        let at_internal = at_static + self.static_anonymous.len() as u32 * 8;
        let at_static_relocations = at_internal + self.internal.len() as u32 * 12;
        let mut static_relocations = Vec::new();
        let statics: Vec<u32> = (self.static_anonymous.iter())
            .flat_map(|(at, list)| [*at, add_batch(&mut static_relocations, at_static_relocations, list)])
            .collect();
        let at_data = at_static_relocations + static_relocations.len() as u32 * 4;

        let code_len = self.code.len() as u32 * 4;
        let placed = self.placed.unwrap_or([
            (0x180, code_len),
            (0x180 + code_len, self.rodata.len() as u32 * 4),
            (at_data, self.data.len() as u32 * 4),
            (0, self.bss),
        ]);
        let segments: Vec<u32> = (0..).zip(placed).flat_map(|(kind, (offset, size))| [offset, size, kind]).collect();
        put(SEGMENTS, &segments, 4);
        let exports: Vec<u32> =
            self.exports.iter().zip(&export_offsets).flat_map(|((_, at), name)| [at_strings + name, *at]).collect();
        put(EXPORT_NAMED, &exports, self.exports.len());
        put(
            EXPORT_TREE,
            bytemuck::cast_slice(&nodes.iter().map(|node| bytemuck::cast(*node)).collect::<Vec<[u32; 2]>>()),
            nodes.len(),
        );
        put(EXPORT_INDEXED, &self.indexed_exports, self.indexed_exports.len());
        put(EXPORT_STRINGS, &export_strings, export_len);
        let (mut next_indexed, mut next_anonymous) = (at_import_indexed, at_import_anonymous);
        let mut modules = Vec::new();
        for (import, name) in self.imports.iter().zip(&import_offsets[self.named_imports.len()..]) {
            let (indexed, anonymous) = (import.indexed.len() as u32, import.anonymous.len() as u32);
            modules.extend([at_import_strings + name, next_indexed, indexed, next_anonymous, anonymous]);
            next_indexed += indexed * 8;
            next_anonymous += anonymous * 8;
        }
        put(IMPORT_MODULES, &modules, self.imports.len());
        put(EXTERNAL_RELOCATIONS, &relocations, relocations.len() / 3);
        let named: Vec<u32> =
            named.iter().zip(&import_offsets).flat_map(|(batch, name)| [at_import_strings + name, *batch]).collect();
        put(IMPORT_NAMED, &named, self.named_imports.len());
        put(IMPORT_INDEXED, &indexed, indexed.len() / 2);
        put(IMPORT_ANONYMOUS, &anonymous, anonymous.len() / 2);
        put(IMPORT_STRINGS, &import_strings, import_len);
        put(STATIC_ANONYMOUS, &statics, self.static_anonymous.len());
        let internal: Vec<u32> = (self.internal.iter())
            .flat_map(|&(target, kind, symbol, addend)| [target, u32::from(kind) | u32::from(symbol) << 8, addend])
            .collect();
        put(INTERNAL_RELOCATIONS, &internal, self.internal.len());
        put(STATIC_RELOCATIONS, &static_relocations, static_relocations.len() / 3);
        let end = put(DATA, &self.data, self.data.len() * 4);
        assert_eq!(header[DATA as usize], at_data);

        header[MAGIC as usize] = u32::from_le_bytes(*b"CRO0");
        header[NAME as usize] = header[MODULE_NAME as usize];
        header[BSS_SIZE as usize] = self.bss;
        header[ON_UNRESOLVED as usize] = self.on_unresolved;
        let size = end.next_multiple_of(PAGE_SIZE);
        header[FILE_SIZE as usize] = size;
        file[0x80 / 4..HEADER_SIZE as usize / 4].copy_from_slice(&header);
        file.resize(size as usize / 4, 0);
        bytemuck::cast_slice(&file).to_vec()
    }
}

/// SplitMix64: the same numbers each time.
pub struct Random(pub u64);
impl Random {
    pub fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ z >> 31) % u64::from(end)) as u32
    }
    fn words(&mut self, count: u32) -> Vec<u32> {
        (0..count).map(|_| self.below(u32::MAX)).collect()
    }
    /// `sizes` are those of the segments in bytes.
    fn place(&mut self, sizes: [u32; 4]) -> u32 {
        let segment = self.below(4);
        tag(segment, self.below(sizes[segment as usize] / 4) * 4)
    }
    fn relocations(&mut self, sizes: [u32; 4]) -> Vec<Reloc> {
        // Also a type that does nothing, and one that is not implemented.
        let kinds = [ABSOLUTE, RELATIVE, 38, ABSOLUTE, RELATIVE, 0, 10];
        let count = 1 + self.below(4);
        (0..count).map(|_| (self.place(sizes), kinds[self.below(7) as usize], self.below(0x100))).collect()
    }

    /// Module `index` of `names`, which needs things of all of them. The first is the static one, with its segments at
    /// `placed`.
    pub fn image(&mut self, names: &[&str], index: usize, placed: [(u32, u32); 4]) -> Image {
        let is_static = index == 0;
        let sizes = if is_static {
            placed.map(|(_, size)| size)
        } else {
            [4 * (8 + self.below(24)), 4 * (1 + self.below(8)), 4 * (4 + self.below(16)), 4 * (4 + self.below(16))]
        };
        // Some names are exported twice or by nobody.
        let symbol = |random: &mut Self| {
            let owner = names[random.below(names.len() as u32) as usize];
            format!("{}{}", &owner[..1 + random.below(2) as usize], random.below(6))
        };
        let mut exports = std::collections::BTreeMap::new();
        for _ in 0..self.below(9) {
            exports.insert(symbol(self), self.place(sizes));
        }
        if is_static || self.below(4) == 0 {
            exports.insert("nnroAeabiAtexit_".into(), self.place(sizes));
        }
        let mut named_imports = std::collections::BTreeMap::new();
        for _ in 0..1 + self.below(6) {
            named_imports.insert(symbol(self), self.relocations(sizes));
        }
        if self.below(2) == 0 {
            named_imports.insert("__aeabi_atexit".into(), self.relocations(sizes));
        }
        let mut imports = Vec::new();
        for name in names {
            if self.below(2) == 0 {
                let indexed = (0..self.below(4)).map(|_| (self.below(4), self.relocations(sizes))).collect();
                let anonymous =
                    (0..self.below(4)).map(|_| (tag(self.below(4), self.below(4) * 4), self.relocations(sizes)));
                let anonymous = anonymous.collect();
                imports.push(Imports { module: (*name).into(), indexed, anonymous });
            }
        }
        let static_count = if is_static { 0 } else { self.below(3) };
        Image {
            name: names[index].into(),
            code: if is_static { Vec::new() } else { self.words(sizes[0] / 4) },
            rodata: if is_static { Vec::new() } else { self.words(sizes[1] / 4) },
            data: if is_static { Vec::new() } else { self.words(sizes[2] / 4) },
            bss: if is_static { 0 } else { sizes[3] },
            on_unresolved: self.place(sizes),
            exports: exports.into_iter().collect(),
            indexed_exports: (0..4).map(|_| self.place(sizes)).collect(),
            named_imports: named_imports.into_iter().collect(),
            imports,
            internal: (0..self.below(8))
                .map(|_| {
                    let (target, kind, addend) = self.relocations(sizes)[0];
                    (target, kind, self.below(4) as u8, addend)
                })
                .filter(|(target, ..)| !is_static || target & 0xF != DATA_SEGMENT)
                .collect(),
            static_anonymous: (0..static_count)
                .map(|_| (self.place(sizes), self.relocations(placed.map(|(_, size)| size))))
                .collect(),
            placed: is_static.then_some(placed),
        }
    }
}

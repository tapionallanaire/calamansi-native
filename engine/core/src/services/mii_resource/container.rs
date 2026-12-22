//! the layout of the Mii resource file, `CFL_Res.dat`: sections of items,
//! each a model or a texture. docs/mii-resource-format.md describes it.

/// the second half-word of the file, after its section count.
const VERSION: u16 = 0x0509;
/// an item's word in a section's table holds its offset in the low bits and,
/// above them, one more than the index of the item whose data it shares.
const OFFSET_BITS: u32 = 22;
/// what index lists start with. TODO(unknown): no other value is known, it
/// matches OpenGL's code for separate triangles.
const TRIANGLES: u16 = 4;
/// positions and normals are stored as this many steps per unit.
const POSITION_SCALE: f32 = 256.0;
/// texture coordinates are stored as this many steps per repeat.
const TEXCOORD_SCALE: f32 = 8192.0;
/// the side of the tiles a texture is stored in, each in Z order.
const TILE: usize = 8;
/// the grid the triangles of a face canvas are sorted into, a side.
const COVERAGE_GRID: f32 = 16.0;

/// one entry of a section.
pub enum Item {
    /// its own data.
    Data(Vec<u8>),
    /// the data of the item at this index of the same section.
    Same(usize),
}

/// the whole file from its sections.
pub fn file(sections: &[Vec<Item>]) -> Vec<u8> {
    let header_size = 4 + 4 * sections.len();
    let mut offsets = Vec::new();
    let mut body = Vec::new();
    for items in sections {
        offsets.extend_from_slice(&((header_size + body.len()) as u32).to_le_bytes());
        section(&mut body, items);
    }
    let mut out = Vec::with_capacity(header_size + body.len());
    out.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&offsets);
    out.extend_from_slice(&body);
    out
}

/// a section: the item count, the size of the largest item, a table of
/// where each starts and where the last ends, then the items.
fn section(out: &mut Vec<u8>, items: &[Item]) {
    let size = |item: &Item| match item {
        Item::Data(data) => data.len(),
        Item::Same(_) => 0,
    };
    let largest = items.iter().map(size).max().unwrap_or(0);
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&u16::try_from(largest).expect("a Mii part of 64 KiB or more").to_le_bytes());
    let mut offset = 0u32;
    for item in items {
        let shared = match *item {
            Item::Data(_) => 0,
            Item::Same(index) => {
                assert!(matches!(items[index], Item::Data(_)), "a Mii part shares the data of one that has none");
                index as u32 + 1
            }
        };
        out.extend_from_slice(&(offset | shared << OFFSET_BITS).to_le_bytes());
        offset += size(item) as u32;
    }
    assert!(offset < 1 << OFFSET_BITS);
    out.extend_from_slice(&offset.to_le_bytes());
    for item in items {
        if let Item::Data(data) = item {
            assert_eq!(data.len() % 4, 0);
            out.extend_from_slice(data);
        }
    }
}

/// a model. `normals` and `texcoords` hold one value per position, a single
/// one for all of them, or nothing.
#[derive(Default, Clone)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub texcoords: Vec<[f32; 2]>,
    pub triangles: Vec<[u8; 3]>,
}

impl Mesh {
    /// the model as an item, after the floats its section puts first (where
    /// the parts attached to this one go).
    pub fn item(&self, attachments: &[[f32; 3]]) -> Item {
        let mut out: Vec<u8> = attachments.iter().flatten().flat_map(|value| value.to_le_bytes()).collect();
        self.write(&mut out);
        pad(&mut out);
        Item::Data(out)
    }

    /// a face canvas as an item: the model, then for each triangle the cells
    /// it covers of a grid over the texture, as first to last column and
    /// first to last row.
    pub fn canvas_item(&self) -> Item {
        let mut out = Vec::new();
        self.write(&mut out);
        for triangle in &self.triangles {
            for axis in 0..2 {
                let cells = triangle.map(|index| (self.texcoords[usize::from(index)][axis] * COVERAGE_GRID).clamp(0.0, COVERAGE_GRID - 1.0) as u8);
                let first = cells.into_iter().min().unwrap_or(0);
                let last = cells.into_iter().max().unwrap_or(0);
                out.push(first << 4 | last);
            }
        }
        pad(&mut out);
        Item::Data(out)
    }

    fn write(&self, out: &mut Vec<u8>) {
        let count = self.positions.len();
        assert!(count <= usize::from(u8::MAX) + 1, "a Mii model's indices are bytes");
        for per_vertex in [self.normals.len(), self.texcoords.len()] {
            assert!(per_vertex == count || per_vertex <= 1);
        }
        let lists = u16::from(!self.triangles.is_empty());
        for half in [count as u16, self.normals.len() as u16, self.texcoords.len() as u16, lists] {
            out.extend_from_slice(&half.to_le_bytes());
        }
        let fixed = |value: f32, scale: f32| ((value * scale).round() as i16).to_le_bytes();
        let normal = |out: &mut Vec<u8>, normal: &[f32; 3]| out.extend(normal.iter().flat_map(|&value| fixed(value, POSITION_SCALE)));
        let texcoord = |out: &mut Vec<u8>, texcoord: &[f32; 2]| out.extend(texcoord.iter().flat_map(|&value| fixed(value, TEXCOORD_SCALE)));
        // values there are one of for every position sit beside it, a single
        // one for all follows the positions.
        for (index, position) in self.positions.iter().enumerate() {
            out.extend(position.iter().flat_map(|&value| fixed(value, POSITION_SCALE)));
            if self.normals.len() == count && count > 1 {
                normal(out, &self.normals[index]);
            }
            if self.texcoords.len() == count && count > 1 {
                texcoord(out, &self.texcoords[index]);
            }
        }
        if self.normals.len() == 1 {
            normal(out, &self.normals[0]);
        }
        if self.texcoords.len() == 1 {
            texcoord(out, &self.texcoords[0]);
        }
        if lists != 0 {
            out.extend_from_slice(&TRIANGLES.to_le_bytes());
            out.extend_from_slice(&((self.triangles.len() * 3) as u16).to_le_bytes());
            out.extend(self.triangles.iter().flatten());
        }
    }
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// how a texture's texels are stored, by the number the file gives each.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    /// opacity alone, 4 bits.
    A4 = 2,
    /// brightness and opacity, 4 bits each.
    La4 = 4,
    /// red, green, blue and opacity, 4 bits each.
    Rgba4 = 10,
}

/// what happens past a texture's edge, by the number the file gives each.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wrap {
    Clamp = 0,
    Mirror = 2,
}

/// a picture, rows from the top, each texel red, green, blue and opacity
/// from 0 to 1.
pub struct Texture {
    pub width: usize,
    pub height: usize,
    pub format: Format,
    pub wrap: [Wrap; 2],
    pub texels: Vec<[f32; 4]>,
}

impl Texture {
    /// the texture as an item: its size, one level, the format and wraps,
    /// then the texels of a picture as wide and high as the next powers of
    /// two, in tiles of 8 by 8 as the console's GPU reads them.
    pub fn item(&self) -> Item {
        assert_eq!(self.texels.len(), self.width * self.height);
        let stored = [self.width.next_power_of_two().max(TILE), self.height.next_power_of_two().max(TILE)];
        let mut out = Vec::new();
        out.extend_from_slice(&(self.width as u16).to_le_bytes());
        out.extend_from_slice(&(self.height as u16).to_le_bytes());
        out.extend_from_slice(&[1, self.format as u8, self.wrap[0] as u8, self.wrap[1] as u8]);
        let nibble = |value: f32| (value.clamp(0.0, 1.0) * 15.0).round() as u8;
        let mut nibbles = Vec::with_capacity(stored[0] * stored[1] * 4);
        for index in 0..stored[0] * stored[1] {
            let (x, y) = tiled(index, stored[0]);
            // titles read the first stored row as the picture's top one
            let [red, green, blue, opacity] = match x < self.width && y < self.height {
                true => self.texels[y * self.width + x],
                false => [0.0; 4],
            };
            match self.format {
                Format::A4 => nibbles.push(nibble(opacity)),
                Format::La4 => nibbles.extend([nibble(opacity), nibble(red)]),
                Format::Rgba4 => nibbles.extend([nibble(opacity), nibble(blue), nibble(green), nibble(red)]),
            }
        }
        out.extend(nibbles.chunks(2).map(|pair| pair[0] | pair[1] << 4));
        pad(&mut out);
        Item::Data(out)
    }
}

/// where the texel stored at an index is, as its column and row: tiles go
/// left to right, row after row, and inside a tile the bits of the column
/// and the row interleave.
fn tiled(index: usize, stored_width: usize) -> (usize, usize) {
    let tile = index / (TILE * TILE);
    let (mut x, mut y) = (0, 0);
    for bit in 0..3 {
        x |= (index >> (2 * bit) & 1) << bit;
        y |= (index >> (2 * bit + 1) & 1) << bit;
    }
    let across = stored_width / TILE;
    (tile % across * TILE + x, tile / across * TILE + y)
}

#[cfg(test)]
pub mod reading {
    //! reads a resource file back, for the tests.
    use super::*;

    fn half(data: &[u8], at: usize) -> usize {
        usize::from(u16::from_le_bytes([data[at], data[at + 1]]))
    }

    fn word(data: &[u8], at: usize) -> usize {
        u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize
    }

    /// the items of every section, each with the index of the item it shares
    /// the data of, if any. checks that sections and items follow each other
    /// without gaps and that the file ends with the last.
    pub fn sections(data: &[u8]) -> Vec<Vec<(Option<usize>, &[u8])>> {
        assert_eq!(half(data, 2), usize::from(VERSION));
        let count = half(data, 0);
        let mut end = 4 + 4 * count;
        let sections = (0..count)
            .map(|index| {
                let start = word(data, 4 + 4 * index);
                assert_eq!(start, end, "section {index} should follow the last");
                let items = half(data, start);
                let table = start + 4;
                let base = table + 4 * (items + 1);
                let offset = |item: usize| word(data, table + 4 * item) & ((1 << OFFSET_BITS) - 1);
                let own = |item: usize| &data[base + offset(item)..base + offset(item + 1)];
                end = base + offset(items);
                assert_eq!((0..items).map(|item| own(item).len()).max().unwrap_or(0), half(data, start + 2), "section {index}'s largest item");
                (0..items)
                    .map(|item| match word(data, table + 4 * item) >> OFFSET_BITS {
                        0 => (None, own(item)),
                        shared => {
                            assert!(own(item).is_empty());
                            (Some(shared - 1), own(shared - 1))
                        }
                    })
                    .collect()
            })
            .collect();
        assert_eq!(end, data.len());
        sections
    }

    /// a model read back from an item past the floats it starts with, with
    /// the bytes that follow it.
    pub fn mesh(item: &[u8]) -> (Mesh, &[u8]) {
        let counts: Vec<usize> = (0..4).map(|index| half(item, 2 * index)).collect();
        let (count, normals, texcoords) = (counts[0], counts[1], counts[2]);
        let mut at = 8;
        let mut fixed = |scale: f32| {
            at += 2;
            f32::from(i16::from_le_bytes([item[at - 2], item[at - 1]])) / scale
        };
        let mut mesh = Mesh::default();
        for _ in 0..count {
            mesh.positions.push([(); 3].map(|_| fixed(POSITION_SCALE)));
            if normals == count && count > 1 {
                mesh.normals.push([(); 3].map(|_| fixed(POSITION_SCALE)));
            }
            if texcoords == count && count > 1 {
                mesh.texcoords.push([(); 2].map(|_| fixed(TEXCOORD_SCALE)));
            }
        }
        if normals == 1 {
            mesh.normals.push([(); 3].map(|_| fixed(POSITION_SCALE)));
        }
        if texcoords == 1 {
            mesh.texcoords.push([(); 2].map(|_| fixed(TEXCOORD_SCALE)));
        }
        if counts[3] != 0 {
            assert_eq!(half(item, at), usize::from(TRIANGLES));
            let indices = half(item, at + 2);
            at += 4;
            mesh.triangles = item[at..at + indices].chunks(3).map(|triangle| triangle.try_into().unwrap()).collect();
            at += indices;
        }
        (mesh, &item[at..])
    }

    /// a texture item's width, height, format number and wraps, with its
    /// texel bytes.
    pub fn texture(item: &[u8]) -> ([usize; 2], u8, [u8; 2], &[u8]) {
        assert_eq!(item[4], 1, "one level");
        ([half(item, 0), half(item, 2)], item[5], [item[6], item[7]], &item[8..])
    }
}

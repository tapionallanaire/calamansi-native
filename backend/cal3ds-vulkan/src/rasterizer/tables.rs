// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! The lookup tables of the PICA as texel buffers, and the blocks of uniforms.

use super::VulkanRasterizer;
use bytemuck::bytes_of;
use cal3ds_pica::PicaState;
use cal3ds_pica::shader_gen::VsPicaUniforms;

/// Bits of `Luts::dirty`.
const LIGHTS: u32 = (1 << 24) - 1;
const FOG: u32 = 1 << 24;
/// Noise, colour map, alpha map, colours, differences of the colours.
const PROCTEX: u32 = 0x1F << 25;

/// What is known of the tables of the lights without looking anything up in them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LightTables {
    /// Tables that hold 0 throughout, and those that hold 1. A bit each. The fragment shader is made with them.
    pub zero: u32,
    pub one: u32,
    /// The value of those that hold one throughout. For the census.
    pub flat: [Option<u16>; 24],
    /// How many straight pieces each is made of, 0 for more than three: what arithmetic could stand in for. For the census.
    pub pieces: [u8; 24],
}
impl LightTables {
    fn note(&mut self, index: usize, table: &[u32; 256]) {
        const DIFFERENCE: u32 = 0x7FF << 12;
        let first = value_of(table[0]);
        let is_flat = table.iter().all(|entry| entry & DIFFERENCE == 0 && value_of(*entry) == first);
        self.flat[index] = is_flat.then_some(first);
        for (tables, value) in [(&mut self.zero, 0), (&mut self.one, 0xFFF)] {
            *tables = *tables & !(1 << index) | u32::from(is_flat && first == value) << index;
        }
        // An entry goes on the piece of the one before it where it has its slope and begins where that one ends, to half a
        // step of the table's values.
        let breaks = table.windows(2).filter(|pair| {
            let ([value, slope], [next, next_slope]) = (light_entry(pair[0]), light_entry(pair[1]));
            next_slope != slope || (next - (value + slope)).abs() > 0.5 / 4095.0
        });
        let pieces = 1 + breaks.take(3).count() as u8;
        self.pieces[index] = if pieces <= 3 { pieces } else { 0 };
    }
}
fn value_of(entry: u32) -> u16 {
    (entry & 0xFFF) as u16
}

/// Value and difference to the next entry.
fn light_entry(raw: u32) -> [f32; 2] {
    let difference = (raw >> 12 & 0x7FF) as f32 / 2047.0;
    [f32::from(value_of(raw)) / 4095.0, if raw >> 23 & 1 != 0 { -difference } else { difference }]
}
fn fog_entry(raw: u32) -> [f32; 2] {
    [(raw >> 13 & 0x7FF) as f32 / 2047.0, ((raw << 19) as i32 >> 19) as f32 / 2047.0]
}
fn proctex_entry(raw: u32) -> [f32; 2] {
    [f32::from(value_of(raw)) / 4095.0, ((raw << 8) as i32 >> 20) as f32 / 4095.0]
}
fn proctex_colour(raw: u32) -> [f32; 4] {
    raw.to_le_bytes().map(|value| f32::from(value) / 255.0)
}
/// The entries are halves of the differences.
fn proctex_difference(raw: u32) -> [f32; 4] {
    raw.to_le_bytes().map(|value| f32::from(value as i8) * 2.0 / 255.0)
}

/// For frame dumps: the range of the values in the tables a lit draw can use, and whether they are flat (one value, no
/// slope), in which case a lookup tells nothing.
pub(super) fn describe(pica: &PicaState) -> String {
    let describe = |name: &str, index: u32| {
        let entries = pica.luts.lighting[index as usize].map(light_entry);
        let low = entries.iter().fold(1.0f32, |low, [value, _]| low.min(*value));
        let high = entries.iter().fold(0.0f32, |high, [value, _]| high.max(*value));
        let is_flat = low == high && entries.iter().all(|[_, difference]| *difference == 0.0);
        format!(" {name}={low:.3}..{high:.3}{}", if is_flat { " flat" } else { "" })
    };
    let shared = [("D0", 0), ("D1", 1), ("FR", 3), ("RB", 4), ("RG", 5), ("RR", 6)];
    let lighting = &pica.regs.internal.lighting;
    let of_lights = (0..=lighting.max_light_index()).map(|slot| {
        let light = lighting.light_enable().num(slot);
        describe(&format!("SP{light}"), 8 + light) + &describe(&format!("DA{light}"), 16 + light)
    });
    let shared = shared.into_iter().map(|(name, index)| describe(name, index));
    std::iter::once("  luts:".to_owned()).chain(shared).chain(of_lights).collect()
}

impl VulkanRasterizer {
    /// Before the fragment shader is chosen: tables that hold 0 or 1 throughout are put in the shader.
    pub(super) fn upload_light_tables(&mut self, pica: &mut PicaState) {
        const PAIR: usize = size_of::<[f32; 2]>();
        const MOST: usize = (24 * 256 + 128) * PAIR;
        let luts = &mut pica.luts;
        if luts.dirty & (LIGHTS | FOG) == 0 {
            return;
        }
        let (start, began_again) = self.light_buffer.map(&mut self.runtime.gfx, MOST as u32, 16);
        if began_again {
            luts.dirty |= LIGHTS | FOG;
        }
        let mut used = 0;
        // Where the next table goes, in texels.
        let mut place = |table: &[[f32; 2]]| {
            let bytes: &[u8] = bytemuck::cast_slice(table);
            let at = start + used;
            self.light_buffer.data(at, bytes.len() as u32).copy_from_slice(bytes);
            used += bytes.len() as u32;
            (at as usize / PAIR) as i32
        };
        for index in (0..24).filter(|index| luts.dirty >> index & 1 != 0) {
            let table = &luts.lighting[index];
            self.light_tables.note(index, table);
            self.uniforms.fs.lighting_lut_offset[index / 4][index % 4] = place(&table.map(light_entry));
        }
        if luts.dirty & FOG != 0 {
            let table: Vec<_> = luts.fog.iter().copied().map(fog_entry).collect();
            self.uniforms.fs.fog_lut_offset = place(&table);
        }
        luts.dirty &= !(LIGHTS | FOG);
        self.uniforms.fs_dirty = true;
        self.light_buffer.commit(&self.runtime.gfx.scheduler, used);
    }

    /// The tables of the procedural texture.
    pub(super) fn upload_proctex_tables(&mut self, pica: &mut PicaState) {
        const MOST: usize = 3 * 128 * size_of::<[f32; 2]>() + 2 * 256 * size_of::<[f32; 4]>();
        let luts = &mut pica.luts;
        if luts.dirty & PROCTEX == 0 {
            return;
        }
        let (start, began_again) = self.table_buffer.map(&mut self.runtime.gfx, MOST as u32, 16);
        if began_again {
            luts.dirty |= PROCTEX;
        }
        let fs = &mut self.uniforms.fs;
        let mut used = 0;
        let mut place = |bytes: &[u8], texel: u32| {
            let at = start + used;
            self.table_buffer.data(at, bytes.len() as u32).copy_from_slice(bytes);
            used += bytes.len() as u32;
            (at / texel) as i32
        };
        let maps = [
            (25, &luts.proctex_noise, &mut fs.proctex_noise_lut_offset),
            (26, &luts.proctex_color_map, &mut fs.proctex_color_map_offset),
            (27, &luts.proctex_alpha_map, &mut fs.proctex_alpha_map_offset),
        ];
        for (_, table, offset) in maps.into_iter().filter(|(bit, ..)| luts.dirty >> bit & 1 != 0) {
            let table: Vec<_> = table.iter().copied().map(proctex_entry).collect();
            *offset = place(bytemuck::cast_slice(&table), 8);
        }
        let colours = [
            (28, &luts.proctex_color, proctex_colour as fn(u32) -> _, &mut fs.proctex_lut_offset),
            (29, &luts.proctex_diff, proctex_difference, &mut fs.proctex_diff_lut_offset),
        ];
        for (_, table, decode, offset) in colours.into_iter().filter(|(bit, ..)| luts.dirty >> bit & 1 != 0) {
            let table: Vec<_> = table.iter().copied().map(decode).collect();
            *offset = place(bytemuck::cast_slice(&table), 16);
        }
        luts.dirty &= !PROCTEX;
        self.uniforms.fs_dirty = true;
        self.table_buffer.commit(&self.runtime.gfx.scheduler, used);
    }

    /// Uploads the blocks that changed. That of the console's own uniforms only for a draw whose vertices the GPU shades.
    pub(super) fn upload_uniforms(&mut self, pica: &mut PicaState, accelerated: bool) {
        let vs_pica = accelerated && pica.vs.uniforms_dirty;
        if !vs_pica && !self.uniforms.vs_dirty && !self.uniforms.fs_dirty {
            return;
        }
        let sizes = self.sizes;
        let most = sizes.vs_pica + sizes.vs + sizes.fs;
        // Where the buffer begins again, nothing that was uploaded before stays.
        let (start, began_again) = self.uniform_buffer.map(&mut self.runtime.gfx, most, sizes.alignment);
        let mut used = 0;
        let mut place = |binding: usize, bytes: &[u8], size: u32| {
            self.uniform_buffer.data(start + used, bytes.len() as u32).copy_from_slice(bytes);
            self.pipelines.bindings.offsets[binding] = start + used;
            used += size;
        };
        if self.uniforms.vs_dirty || began_again {
            place(1, bytes_of(&self.uniforms.vs), sizes.vs);
            self.uniforms.vs_dirty = false;
        }
        if self.uniforms.fs_dirty || began_again {
            place(2, bytes_of(&self.uniforms.fs), sizes.fs);
            self.uniforms.fs_dirty = false;
        }
        if vs_pica || began_again {
            place(0, bytes_of(&VsPicaUniforms::new(&pica.vs)), sizes.vs_pica);
            pica.vs.uniforms_dirty = false;
        }
        self.uniform_buffer.commit(&self.runtime.gfx.scheduler, used);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries() {
        assert_eq!(light_entry(0xFFF), [1.0, 0.0]);
        assert_eq!(light_entry(0x7FF << 12), [0.0, 1.0]);
        assert_eq!(light_entry(1 << 23 | 0x7FF << 12 | 0xFFF), [1.0, -1.0]);
        assert_eq!(fog_entry(0x7FF << 13 | 0x1FFF), [1.0, -1.0 / 2047.0]);
        assert_eq!(fog_entry(0xFFF), [0.0, 4095.0 / 2047.0]);
        assert_eq!(proctex_entry(0x7FF << 12 | 0xFFF), [1.0, 2047.0 / 4095.0]);
        assert_eq!(proctex_entry(0x800 << 12), [0.0, -2048.0 / 4095.0]);
        assert_eq!(proctex_colour(0xFF00_3300), [0.0, 0.2, 0.0, 1.0]);
        assert_eq!(proctex_difference(0x8000_7F01), [2.0 / 255.0, 254.0 / 255.0, 0.0, -256.0 / 255.0]);
    }

    #[test]
    fn what_tables_hold() {
        let mut tables = LightTables::default();
        tables.note(3, &[0; 256]);
        tables.note(5, &[0xFFF; 256]);
        tables.note(7, &[0x123; 256]);
        assert_eq!((tables.zero, tables.one), (1 << 3, 1 << 5));
        assert_eq!((tables.flat[3], tables.flat[5], tables.flat[7]), (Some(0), Some(0xFFF), Some(0x123)));
        assert_eq!((tables.pieces[3], tables.pieces[7]), (1, 1));
        // A slope of nothing with a sign is flat too.
        tables.note(3, &[1 << 23; 256]);
        assert_eq!(tables.zero, 1 << 3);

        // Up to 128, then level. The slopes are in 2047ths, the values in 4095ths.
        let ramp: [u32; 256] = std::array::from_fn(|at| match at as u32 {
            at @ 0..128 => (at * 2) | (1 << 12),
            _ => 256,
        });
        tables.note(3, &ramp);
        assert_eq!((tables.zero, tables.flat[3], tables.pieces[3]), (0, None, 2));
        let steps: [u32; 256] = std::array::from_fn(|at| at as u32 % 2 * 100);
        tables.note(5, &steps);
        assert_eq!((tables.one, tables.pieces[5]), (0, 0));
    }
}

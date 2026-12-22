// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! Figures for the log of the renderer: what makes fragment shaders change, and what lighting costs. Kept while
//! `hitch_tracker` is on.

use super::tables::LightTables;
use cal3ds_pica::fs_config::{FsConfig, LightingFsConfig, Lut};
use cal3ds_pica::regs::{LightingLutInput, LightingSampler};

/// Where the fragment shader changes, which parts of its key differ from the one before, and how often each is the only
/// one: framebuffer, texture bits, single-level units, rows from the top, borders and wraps, combiner stages, lighting,
/// lights, the lights' zero terms, procedural texture, level of detail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FragmentShaderChanges {
    pub changes: u32,
    pub differs: [u32; 11],
    pub only: [u32; 11],
}
/// The lookups in tables of lit draws, each counted with the pixels of its draw's rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LightingLookups {
    pub lit_draws: u32,
    pub lit_pixels: u64,
    pub lookups: u64,
    /// Into a table that holds one value.
    pub flat: u64,
    /// Those that a flat table of zeros makes needless: its own and those of the term it zeroes.
    pub needless: u64,
    /// D0, D1, SP, FR, RB, RG, RR, DA.
    pub by_table: [u64; 8],
    pub flat_by_table: [u64; 8],
    /// NH, VH, NV, LN, SP, CP, none, distance.
    pub by_input: [u64; 8],
    /// Looked up by normal and view for an earlier light already.
    pub repeated: u64,
    /// By how many straight pieces the table is made of, 1 to 3; 0 for more.
    pub by_pieces: [u64; 4],
}

#[derive(Default)]
pub(super) struct Census {
    pub changes: FragmentShaderChanges,
    pub lookups: LightingLookups,
    /// The fragment shader of the draw before.
    last: Option<(u64, FsConfig)>,
}
impl Census {
    /// A draw uses the fragment shader `hash`. `config` is only called when that is another than before.
    pub fn note_fragment_shader(&mut self, hash: u64, config: impl FnOnce() -> FsConfig) {
        let before = match self.last {
            Some((last, _)) if last == hash => return,
            Some((_, before)) => before,
            None => {
                self.last = Some((hash, config()));
                return;
            }
        };
        let now = config();
        let differs = differences(&before, &now);
        let is_only = differs.iter().filter(|differs| **differs).count() == 1;
        self.changes.changes += 1;
        for (part, _) in differs.iter().enumerate().filter(|(_, differs)| **differs) {
            self.changes.differs[part] += 1;
            self.changes.only[part] += u32::from(is_only);
        }
        self.last = Some((hash, now));
    }
}

fn differences(was: &FsConfig, now: &FsConfig) -> [bool; 11] {
    const SINGLE_LEVEL: u32 = 0x7 << 17;
    const ROWS_FROM_TOP: u32 = 0x7 << 21;
    const HARDWARE_LOD: u32 = 1 << 20;
    /// Specular 0, specular 1, diffuse and ambient zero, spot one.
    const ZERO_BITS: u16 = 0x7C00;
    let texture = now.texture.raw ^ was.texture.raw;
    let (light, light_was) = (&now.lighting, &was.lighting);
    let lights = light.lights.iter().zip(&light_was.lights).fold(0, |all, (now, was)| all | (now ^ was));
    [
        now.framebuffer != was.framebuffer,
        texture & !(SINGLE_LEVEL | ROWS_FROM_TOP | HARDWARE_LOD) != 0,
        texture & SINGLE_LEVEL != 0,
        texture & ROWS_FROM_TOP != 0,
        now.texture.borders != was.texture.borders || now.texture.wrap != was.texture.wrap,
        now.texture.stages != was.texture.stages,
        light.raw != light_was.raw || light.luts != light_was.luts,
        lights & !ZERO_BITS != 0,
        lights & ZERO_BITS != 0,
        now.proctex != was.proctex,
        texture & HARDWARE_LOD != 0,
    ]
}

/// Place in [`LightingLookups::by_table`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    D0,
    D1,
    Sp,
    Fr,
    Rb,
    Rg,
    Rr,
    Da,
}
/// What a lookup is for, by what a zero from it takes with it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Term {
    Fresnel,
    /// The whole light.
    Attenuation,
    Specular0,
    Specular1,
}
struct Lookup {
    table: Table,
    term: Term,
    sampler: LightingSampler,
    /// What it is looked up by, and whether by its absolute value. `None` for the distance.
    input: Option<(LightingLutInput, bool)>,
}

impl LightingLookups {
    /// A draw over so many pixels whose shader has this lighting: what flat tables leave of the lookups.
    pub(super) fn count(&mut self, lighting: &LightingFsConfig, tables: &LightTables, pixels: u64) {
        self.lit_draws += 1;
        self.lit_pixels += pixels;
        let is_looked_up = |lut| lighting.uses(lut) && lighting.lut(lut).flat().is_none();
        let shared = |table, term, lut: Lut| {
            let config = lighting.lut(lut);
            is_looked_up(lut).then(|| Lookup {
                table,
                term,
                sampler: lut.sampler(),
                input: Some((config.input(), config.abs_input())),
            })
        };
        // Tables that were looked up by normal and view, which give every light the same.
        let mut seen: Vec<u32> = Vec::new();
        for slot in 0..lighting.src_num() {
            let light = lighting.light(slot as usize);
            let (specular_0, specular_1) = (!light.specular_0_zero(), !light.specular_1_zero());
            let is_used = specular_0 || specular_1 || !light.diffuse_zero() || !light.ambient_zero();
            let is_last = slot == lighting.src_num() - 1;
            let alpha = lighting.enable_primary_alpha() || lighting.enable_secondary_alpha();
            let has_spot = lighting.config().supports(LightingSampler::SPOTLIGHT_ATTENUATION);
            let spot = lighting.lut(Lut::Sp);

            let when = |is: bool, lookup: Option<Lookup>| lookup.filter(|_| is);
            let distance = Lookup {
                table: Table::Da,
                term: Term::Attenuation,
                sampler: LightingSampler::distance_attenuation(light.num()),
                input: None,
            };
            let spot = Lookup {
                table: Table::Sp,
                term: Term::Attenuation,
                sampler: LightingSampler::spotlight_attenuation(light.num()),
                input: Some((spot.input(), spot.abs_input())),
            };
            let lookups: Vec<_> = [
                when(is_last && alpha, shared(Table::Fr, Term::Fresnel, Lut::Fr)),
                when(is_used && light.dist_atten_enable(), Some(distance)),
                when(is_used && light.spot_atten_enable() && !light.spot_one() && has_spot, Some(spot)),
                when(specular_0, shared(Table::D0, Term::Specular0, Lut::D0)),
                when(specular_1, shared(Table::Rr, Term::Specular1, Lut::Rr)),
                when(specular_1, shared(Table::Rg, Term::Specular1, Lut::Rg)),
                when(specular_1, shared(Table::Rb, Term::Specular1, Lut::Rb)),
                when(specular_1, shared(Table::D1, Term::Specular1, Lut::D1)),
            ]
            .into_iter()
            .flatten()
            .collect();

            // A flat zero in an attenuation zeroes the whole light, in D0 the first specular term, in D1 (or in the red
            // reflection where green and blue take it) the second.
            let is_zero = |lookup: &Lookup| tables.flat[lookup.sampler.0 as usize] == Some(0);
            let red_is_all = !lighting.lut(Lut::Rg).enable() && !lighting.lut(Lut::Rb).enable();
            let takes_term = |lookup: &Lookup| match lookup.table {
                Table::Rr => red_is_all,
                Table::Rg | Table::Rb => false,
                _ => true,
            };
            let zeroed = |term| lookups.iter().any(|one| one.term == term && takes_term(one) && is_zero(one));
            let light_is_zero = zeroed(Term::Attenuation);
            for lookup in &lookups {
                let sampler = lookup.sampler.0 as usize;
                self.lookups += pixels;
                self.by_table[lookup.table as usize] += pixels;
                if tables.flat[sampler].is_some() {
                    self.flat += pixels;
                    self.flat_by_table[lookup.table as usize] += pixels;
                }
                self.by_pieces[tables.pieces[sampler] as usize & 3] += pixels;
                if lookup.term != Term::Fresnel && (light_is_zero || zeroed(lookup.term)) {
                    self.needless += pixels;
                }
                self.by_input[lookup.input.map_or(7, |(input, _)| input.0.min(7) as usize)] += pixels;
                if let Some((LightingLutInput::NV, is_abs)) = lookup.input {
                    let two_sided = is_abs && light.two_sided_diffuse();
                    let key = lookup.sampler.0 | u32::from(is_abs) << 8 | u32::from(two_sided) << 9;
                    if seen.contains(&key) {
                        self.repeated += pixels;
                    } else {
                        seen.push(key);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;
    use cal3ds_pica::fs_config::{Light, LutFsConfig};
    use cal3ds_pica::regs::LightingConfig;

    #[test]
    fn parts_that_differ() {
        let mut census = Census::default();
        let mut config = FsConfig::zeroed();
        census.note_fragment_shader(1, || config);
        census.note_fragment_shader(1, || unreachable!("the same shader"));
        assert_eq!(census.changes.changes, 0);

        config.texture.set_hardware_lod(true);
        census.note_fragment_shader(2, || config);
        config.texture.set_single_level(5);
        config.lighting.lights[7] = 1 << 12;
        census.note_fragment_shader(3, || config);
        config.lighting.lights[7] |= 1 << 5;
        census.note_fragment_shader(4, || config);
        assert_eq!(census.changes.changes, 3);
        assert_eq!(census.changes.differs, [0, 0, 1, 0, 0, 0, 0, 1, 1, 0, 1]);
        assert_eq!(census.changes.only, [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1]);
    }

    /// Two lights that both use D0, by normal and view, and D1.
    fn lit() -> LightingFsConfig {
        let mut lighting = LightingFsConfig::zeroed();
        lighting.set_enable(true);
        lighting.set_src_num(2);
        lighting.set_config(LightingConfig::CONFIG7);
        for (lut, input) in [(Lut::D0, LightingLutInput::NV), (Lut::D1, LightingLutInput::NH)] {
            let mut config = LutFsConfig::zeroed();
            config.set_enable(true);
            config.set_input(input);
            lighting.luts[lut as usize] = bytemuck::cast(config);
        }
        let mut light = Light::default();
        light.set_dist_atten_enable(true);
        light.set_num(3);
        lighting.lights[1] = light.raw;
        lighting
    }

    #[test]
    fn lookups_of_a_draw() {
        let mut tables = LightTables { pieces: [1; 24], ..Default::default() };
        let mut counts = LightingLookups::default();
        counts.count(&lit(), &tables, 10);
        assert_eq!((counts.lit_draws, counts.lit_pixels, counts.lookups), (1, 10, 50));
        assert_eq!(counts.by_table, [20, 20, 0, 0, 0, 0, 0, 10]);
        assert_eq!(counts.by_input, [20, 0, 20, 0, 0, 0, 0, 10]);
        assert_eq!((counts.repeated, counts.by_pieces), (10, [0, 50, 0, 0]));
        assert_eq!((counts.flat, counts.needless), (0, 0));

        // The second light gets nothing: its three lookups go. The first term of the first light too.
        (tables.flat[16 + 3], tables.flat[0], tables.flat[1]) = (Some(0), Some(0), Some(9));
        let mut counts = LightingLookups::default();
        counts.count(&lit(), &tables, 1);
        assert_eq!((counts.flat, counts.needless), (5, 4));
        assert_eq!(counts.flat_by_table, [2, 2, 0, 0, 0, 0, 0, 1]);
    }
}

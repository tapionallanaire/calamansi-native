// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: the key of a draw, over all that the pixels it makes go by.

use super::prior::Buffer;
use super::{RepeatEnd, Target, policy};
use crate::accelerated::index_range;
use crate::core::PicaState;
use crate::draw_facts::{small_draw_outputs, small_draw_texture_span};
use crate::list_handover::index_bounds;
use crate::program_analysis::ProgramAnalysis;
use crate::regs::{
    AttributeLoader, CommandBuffer, CubeFace, DefaultAttributesSetup, FogMode, GsMode, LightingRegs, RegsInternal,
    TextureConfig, TextureFilter, TextureFormat, TextureType, UniformSetup, UploadPort, UseGs, base, id, shader_id,
};
use crate::shader::{AttributeBuffer, GeometryPipeline, ShaderSetup, ShaderUnit};
use cal3ds_api::{PAddr, State, StateMode, StateWriter};
use cal3ds_common::math::{Rect, hash_combine, hash_struct, hash64};
use cal3ds_mem::{GpuUse, GuestMemory, GuestSlice};
use std::fmt::Write;

/// Made of parts, so that it can be told where two runs differ.
///
/// 0 to 11: the registers in twelve blocks. 12 to 14: program of the vertex shader, its bools and ints, its floats that
/// are read. 15 to 17: the same of the geometry shader. 18: default attributes. 19: tables. 20: vertex data. 21: textures.
/// 22 to 25: what the geometry shader's unit held before the list.
pub type KeyParts = [u64; 26];
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DrawKey {
    /// Over the parts, and for the first draw also over what was there before.
    pub hash: u64,
    pub parts: KeyParts,
}
impl DrawKey {
    pub fn new(parts: KeyParts) -> Self {
        Self { hash: hash_struct(&parts), parts }
    }
    /// Numbers of the parts that differ, with a space before each.
    pub fn differing(&self, other: &Self) -> String {
        let mut text = String::new();
        for (part, _) in self.parts.iter().zip(&other.parts).enumerate().filter(|(_, (a, b))| a != b) {
            let _ = write!(text, " {part}");
        }
        text
    }
}

/// The draw that the registers describe now.
pub struct Draw<'a> {
    pub memory: &'a GuestMemory,
    pub pica: &'a mut PicaState,
    pub programs: &'a mut ProgramAnalysis,
    pub geometry: &'a GeometryPipeline,
    pub indexed: bool,
}

struct SeenTexture {
    buffer: Buffer,
    /// By the emulated GPU: what it draws is newer than memory.
    writes: u32,
    hash: u64,
}
/// What the draws of one list add up to.
#[derive(Default)]
pub struct Tally {
    vertices: u32,
    texture_bytes: u32,
    textures: Vec<SeenTexture>,
    /// A draw went through the geometry shader.
    pub used_gs: bool,
}
impl Tally {
    pub fn clear(&mut self) {
        self.textures.clear();
        *self = Self { textures: std::mem::take(&mut self.textures), ..Self::default() };
    }
}
/// Kept from list to list.
#[derive(Default)]
pub struct Hasher {
    /// Copies of guest memory.
    room: Vec<u8>,
    /// Hash of the lighting tables, and `Luts::lighting_writes` when it was made.
    lighting: Option<(u32, u64)>,
}
impl Hasher {
    /// The count of writes went back.
    pub fn forget_tables(&mut self) {
        self.lighting = None;
    }
    fn memory(&mut self, data: &GuestSlice<'_>) -> u64 {
        self.room.resize(data.len(), 0);
        data.copy_to(0, &mut self.room);
        hash64(&self.room)
    }
}

type Failure = (RepeatEnd, String);
fn fails<T>(why: RepeatEnd) -> Result<T, Failure> {
    Err((why, String::new()))
}

impl Draw<'_> {
    /// `area` of the target that the list draws in, and whether this is its first draw.
    pub fn parts(
        &mut self,
        tally: &mut Tally,
        hasher: &mut Hasher,
        target: &Target,
        area: &Rect<i32>,
        first: bool,
    ) -> Result<KeyParts, Failure> {
        let regs = self.pica.regs.internal;
        let count = regs.pipeline.num_vertices();
        tally.vertices = tally.vertices.saturating_add(count);
        if count == 0 || tally.vertices > policy::MOST_VERTICES {
            return fails(RepeatEnd::TooManyVertices);
        }
        let mut parts: KeyParts = [0; 26];
        let masked = masked_registers(&regs);
        for (part, block) in parts.iter_mut().zip(masked.chunks(RegsInternal::COUNT / 12)) {
            *part = hash64(bytemuck::cast_slice(block));
        }
        self.programs(&regs, tally, &mut parts)?;
        parts[18] = hash_struct(&self.pica.default_attributes);
        parts[19] = self.tables(&regs, hasher);
        parts[20] = self.vertices(&regs, hasher)?;
        parts[21] = self.textures(&regs, tally, hasher, target, area, first)?;
        Ok(parts)
    }

    fn programs(&mut self, regs: &RegsInternal, tally: &mut Tally, parts: &mut KeyParts) -> Result<(), Failure> {
        // A small draw the host shades: what its vertex shader gives, worked out here, rather than the program and what it
        // reads. A quad that clears the screen whose shader also reads the scene's uniforms, of no effect on its corners,
        // would otherwise change with the camera.
        let use_gs = regs.pipeline.use_gs() != UseGs::NO;
        let small = !use_gs && regs.pipeline.num_vertices() <= 16 && self.pica.draw.assembler_empty;
        if small && let Some(outputs) = small_draw_outputs(self.memory, self.pica, self.indexed) {
            parts[12] = outputs;
        } else {
            let of_vs = self.shader(false, regs.vs.main_offset(), false);
            parts[12..15].copy_from_slice(&of_vs);
        }
        if !use_gs {
            return Ok(());
        }
        // Only the mode that hands vertices to the shader's inputs. The others put them in its float uniforms, which then
        // hold what the draws carried out before left there.
        if regs.pipeline.gs_config().mode() != GsMode::POINT {
            return fails(RepeatEnd::GsUniformInput);
        }
        if !self.geometry.is_empty() {
            return fails(RepeatEnd::GsBusyAtEnd);
        }
        // The pipeline sets b15 after every run, and the shader unit keeps its registers from one to the next. What the
        // draws before in the list left there is told by their keys. Before the first such draw they are what the list
        // began with, and are part of its key.
        let first = !std::mem::replace(&mut tally.used_gs, true);
        let of_gs = self.shader(true, regs.gs.main_offset(), !first);
        parts[15..18].copy_from_slice(&of_gs);
        if first {
            let unit = self.geometry.unit();
            // Of its temporaries only those the program can read before it writes them: what other lists left in the rest
            // is of no matter.
            let read_first = self.programs.temporaries_read_first(&mut self.pica.gs, regs.gs.main_offset());
            let read = unit.temporary.iter().enumerate().filter(|(register, _)| read_first >> register & 1 != 0);
            parts[22] = read.fold(0, |hash, (_, value)| hash_combine(hash, hash_struct(value)));
            parts[23] = hash_combine(hash_struct(&unit.output), unit.output_bank.into());
            parts[24] = [hash_struct(&unit.condition), hash_struct(&unit.input)]
                .into_iter()
                .fold(hash_struct(&unit.address), hash_combine);
            parts[25] = emitter_hash(self.geometry);
        }
        Ok(())
    }
    /// Program, bools and ints, floats that are read.
    fn shader(&mut self, geometry: bool, entry: u32, without_b15: bool) -> [u64; 3] {
        let setup: &mut ShaderSetup = if geometry { &mut self.pica.gs } else { &mut self.pica.vs };
        let read = self.programs.floats_read_with_tables(setup, entry);
        let program = hash_combine(setup.program_hash(), setup.swizzle_hash());
        let uniforms = &setup.uniforms;
        let mut bools = uniforms.b;
        bools[15] &= u8::from(!without_b15);
        let floats = uniforms.f.iter().enumerate().filter(|(index, _)| read[index / 64] >> (index % 64) & 1 != 0);
        [
            program,
            hash_combine(hash_struct(&bools), hash_struct(&uniforms.i)),
            floats.fold(0, |hash, (_, value)| hash_combine(hash, hash_struct(value))),
        ]
    }

    fn tables(&self, regs: &RegsInternal, hasher: &mut Hasher) -> u64 {
        let luts = &self.pica.luts;
        let mut hash = 0;
        if !regs.lighting.disable() {
            let writes = luts.lighting_writes;
            let (_, lighting) = match hasher.lighting {
                Some(known) if known.0 == writes => known,
                _ => *hasher.lighting.insert((writes, hash64(bytemuck::cast_slice(&luts.lighting)))),
            };
            hash = hash_combine(hash, lighting);
        }
        if regs.texturing.fog_mode() != FogMode::NONE {
            hash = hash_combine(hash, hash64(bytemuck::cast_slice(&luts.fog)));
        }
        if regs.texturing.main_config().texture3_enable() {
            let tables = [
                &luts.proctex_noise,
                &luts.proctex_color_map,
                &luts.proctex_alpha_map,
                &luts.proctex_color,
                &luts.proctex_diff,
            ];
            hash = tables.iter().fold(hash, |hash, table| hash_combine(hash, hash64(bytemuck::cast_slice(table))));
        }
        hash
    }

    /// The vertex and index data, as the draw reads them.
    fn vertices(&self, regs: &RegsInternal, hasher: &mut Hasher) -> Result<u64, Failure> {
        let pipeline = &regs.pipeline;
        let attributes = pipeline.vertex_attributes();
        let (mut lowest, count) = (pipeline.vertex_offset(), pipeline.num_vertices());
        let mut highest = lowest.wrapping_add(count - 1);
        let mut hash = 0;
        if self.indexed {
            let (addr, bytes) = index_range(pipeline);
            let Some(indices) = self.read(addr, bytes, GpuUse::IndexData) else { return fails(RepeatEnd::IndexData) };
            hash = hash_combine(hash, hasher.memory(&indices));
            (lowest, highest) = index_bounds(&indices, pipeline.index_array().format());
        }
        for loader in attributes.attribute_loaders() {
            if loader.component_count() == 0 || loader.byte_count() == 0 {
                continue;
            }
            let start = attributes.physical_base_address().offset(loader.data_offset());
            let bytes = highest.wrapping_sub(lowest).checked_add(1).and_then(|n| n.checked_mul(loader.byte_count()));
            let data = bytes.and_then(|bytes| {
                self.read(start.offset(lowest.wrapping_mul(loader.byte_count())), bytes, GpuUse::VertexData)
            });
            let Some(data) = data else { return fails(RepeatEnd::VertexData) };
            hash = hash_combine(hash, hasher.memory(&data));
        }
        Ok(hash)
    }
    fn read(&self, addr: PAddr, bytes: u32, what: GpuUse) -> Option<GuestSlice<'_>> {
        (self.memory.phys_len_from(addr) >= bytes).then(|| self.memory.gpu_read(addr, bytes, what)).flatten()
    }

    /// What is in memory, and how often the emulated GPU wrote there. The list's own target only where the draw reads what
    /// the list drew itself before, inside of the area.
    fn textures(
        &mut self,
        regs: &RegsInternal,
        tally: &mut Tally,
        hasher: &mut Hasher,
        target: &Target,
        area: &Rect<i32>,
        first: bool,
    ) -> Result<u64, Failure> {
        let mut hash = 0;
        for (unit, texture) in regs.texturing.textures().into_iter().enumerate().filter(|(_, it)| it.enabled) {
            let config = texture.config;
            let kind = if unit == 0 { config.texture_type() } else { TextureType::TEXTURE_2D };
            if matches!(kind, TextureType::SHADOW_2D | TextureType::SHADOW_CUBE) {
                return fails(RepeatEnd::ShadowTexture);
            }
            let (width, height, nibbles) = (config.width(), config.height(), nibbles(texture.format));
            let bytes = width * height * nibbles / 2;
            let faces = if kind == TextureType::TEXTURE_CUBE {
                &CubeFace::ALL.map(|face| regs.texturing.cube_physical_address(face))[..]
            } else {
                &[config.physical_address()]
            };
            for &addr in faces {
                if target.depth.overlaps(addr, bytes) {
                    return fails(RepeatEnd::OwnDepthRead);
                }
                if target.colour.overlaps(addr, bytes) {
                    // The target itself, the way the draw reads it.
                    let shares = unit == 2 && regs.texturing.main_config().texture2_use_coord1();
                    let is_target = !first
                        && kind == TextureType::TEXTURE_2D
                        && addr == target.colour.addr
                        && (width, height) == (target.width, target.height)
                        && nibbles * 4 == target.colour_format.bytes_per_pixel() * 8;
                    let span = if is_target {
                        small_draw_texture_span(self.memory, self.pica, self.indexed, if shares { 1 } else { unit })
                    } else {
                        None
                    };
                    let inside =
                        span.filter(|(low, high)| low.iter().all(|&at| at >= 0.0) && high.iter().all(|&at| at <= 1.0));
                    let Some((low, high)) = inside else {
                        let text = format!(
                            "; unit {unit} reads the target {:08X} ({:08X} {width}x{height} format {}): first {first}, \
                             type {}, span {span:?}, {} vertices, gs {}",
                            addr.0,
                            target.colour.addr.0,
                            texture.format.0,
                            kind.0,
                            regs.pipeline.num_vertices(),
                            regs.pipeline.use_gs().0
                        );
                        return Err((RepeatEnd::OwnColourRead, text));
                    };
                    // A filtered read takes in the texel beside as well.
                    let linear = [config.mag_filter(), config.min_filter()].contains(&TextureFilter::LINEAR);
                    let margin = if linear { 1.0 } else { 0.0 };
                    let size = [width as f32, height as f32];
                    if low[0] * size[0] - margin < area.left as f32
                        || high[0] * size[0] + margin > area.right as f32
                        || low[1] * size[1] - margin < area.bottom as f32
                        || high[1] * size[1] + margin > area.top as f32
                    {
                        return fails(RepeatEnd::OwnColourOutside);
                    }
                    hash = hash_combine(hash, 0x6F_776E);
                    continue;
                }
                let buffer = Buffer { addr, bytes };
                let writes = self.memory.guard.write_counts(addr, bytes).gpu;
                let known = tally.textures.iter().find(|it| it.buffer == buffer && it.writes == writes);
                let content = if let Some(known) = known {
                    known.hash
                } else {
                    tally.texture_bytes = tally.texture_bytes.saturating_add(bytes);
                    let there = self.memory.phys_len_from(addr);
                    if bytes == 0 || tally.texture_bytes > policy::MOST_TEXTURE_BYTES || there < bytes {
                        let text = format!(
                            "; unit {unit} texture {:08X} {width}x{height} format {} type {}: {bytes} bytes, {} in all, \
                             {} textures before, {there} bytes in its memory",
                            addr.0,
                            texture.format.0,
                            kind.0,
                            tally.texture_bytes,
                            tally.textures.len()
                        );
                        return Err((RepeatEnd::TooManyTextureBytes, text));
                    }
                    let Some(data) = self.read(addr, bytes, GpuUse::Texture) else {
                        return fails(RepeatEnd::TextureData);
                    };
                    let hash = hash_combine(hasher.memory(&data), writes.into());
                    tally.textures.push(SeenTexture { buffer, writes, hash });
                    hash
                };
                hash = hash_combine(hash, content);
            }
        }
        Ok(hash)
    }
}

/// Per texel, those of ETC included.
fn nibbles(format: TextureFormat) -> u32 {
    match format {
        TextureFormat::ETC1 => 1,
        TextureFormat::ETC1A4 => 2,
        _ => format.nibbles_per_pixel(),
    }
}

/// Every register: what the draw goes by is somewhere in them.
///
/// Left out is what only uploads data that has a part of its own (programs, uniforms, tables, default attributes), the
/// registers of interrupts and command buffers, and what a part that is switched off would go by: the lights of a draw
/// without lighting, a texture unit that is off, the procedural texture. What a list draws after the scene then does not
/// change with the lights the scene left set (Monster Hunter's panel, while one plays).
fn masked_registers(regs: &RegsInternal) -> [u32; RegsInternal::COUNT] {
    let mut words = *regs.words();
    let mut clear = |first: u32, count: usize| words[first as usize..][..count].fill(0);
    let words_of = |bytes: usize| bytes / 4;
    clear(0, base::RASTERIZER as usize);
    clear(id::COMMAND_BUFFER_SIZE[0], words_of(size_of::<CommandBuffer>()));
    clear(id::DEFAULT_ATTRIBUTE_INDEX, words_of(size_of::<DefaultAttributesSetup>()));
    for unit in [base::GS, base::VS] {
        clear(unit + shader_id::UNIFORM_SETUP, words_of(size_of::<UniformSetup>()));
        clear(unit + shader_id::PROGRAM, words_of(size_of::<UploadPort>()));
        clear(unit + shader_id::SWIZZLE_PATTERNS, words_of(size_of::<UploadPort>()));
    }
    clear(id::LIGHTING_LUT_CONFIG, 1);
    clear(id::LIGHTING_LUT_DATA, 8);
    clear(id::FOG_LUT_OFFSET, 1);
    clear(id::FOG_LUT_DATA, 8);
    clear(id::PROCTEX_LUT_CONFIG, 1);
    clear(id::PROCTEX_LUT_DATA, 8);
    let units = regs.texturing.main_config();
    if !units.texture3_enable() {
        clear(id::PROCTEX, (id::PROCTEX_LUT_DATA + 8 - id::PROCTEX) as usize);
    }
    for (unit, texture) in regs.texturing.textures().iter().enumerate() {
        if !texture.enabled {
            clear(id::TEXTURES[unit], words_of(size_of::<TextureConfig>()));
            clear(id::TEXTURE_FORMATS[unit], 1);
        }
    }
    // Where the vertex and index data are. What the draw reads there has a part of its own, byte for byte, so that a list
    // whose data moves along with it in memory is still the same (Metal Gear Solid writes its touch screen's lists a little
    // further on every frame).
    clear(id::VERTEX_BASE_ADDRESS, 1);
    for loader in 0..12 {
        clear(id::ATTRIBUTE_LOADERS + loader * words_of(size_of::<AttributeLoader>()) as u32, 1);
    }
    if regs.lighting.disable() {
        clear(base::LIGHTING, words_of(size_of::<LightingRegs>()));
        words[id::LIGHTING_DISABLE as usize] = regs.words()[id::LIGHTING_DISABLE as usize];
    }
    words[id::INDEX_ARRAY as usize] &= 0xF000_0000; // the format stays
    words
}

/// The state of a geometry pipeline has the emitter between the unit and what waits for the unit.
fn emitter_hash(geometry: &GeometryPipeline) -> u64 {
    const LEN: usize = 3 + size_of::<u32>() + 3 * size_of::<AttributeBuffer>();
    let mut state = Vec::new();
    geometry.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
    hash64(&state[size_of::<ShaderUnit>()..][..LEN])
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: PicaCore: command processor, draws, GPU timing, list hand-over to a decoder thread, save state.
//!
//! Texture and shader dumps for the debugger, and what the frame dump says of a draw's vertices and geometry shader
//! (`pica_debug`).

use crate::F24;
use crate::accelerated::index_range;
use crate::core::{MAX_COVER_VERTICES, PicaState};
use crate::frame_state::line;
use crate::regs::{GsMode, IndexFormat, PipelineRegs, Semantic, ShaderRegs, UseGs};
use crate::shader::{AttributeBuffer, OutputVertex, ShaderEngine, ShaderUnit, VertexLoader};
use crate::texture::{TextureInfo, lookup, tile_size};
use cal3ds_mem::GuestMemory;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::Path;

/// Sign, seven bits of exponent, sixteen of mantissa.
fn float24(value: F24) -> u32 {
    let bits = value.get().to_bits();
    let exponent = (bits >> 23 & 0xFF) as i32 - 127 + 63;
    let sign = bits >> 31 << 23;
    if exponent <= 0 { sign } else { sign | (exponent.min(127) as u32) << 16 | bits >> 7 & 0xFFFF }
}

/// Outputs of the vertex shader for the table in a DVLE: type, register, components.
fn output_table(pica: &PicaState) -> Vec<(u16, u16, u32)> {
    let mut table: Vec<(u16, u16, u32)> = Vec::new();
    for (register, output) in (0..).zip(pica.regs.internal.rasterizer.vs_output_attributes()) {
        for semantic in output.semantics() {
            // First component of each meaning, how many it has, and its type in the file.
            const TYPES: [(u32, u32, u16); 7] = [
                (Semantic::POSITION_X.0, 4, 0),
                (Semantic::QUATERNION_X.0, 4, 1),
                (Semantic::COLOR_R.0, 4, 2),
                (Semantic::TEXCOORD0_U.0, 2, 3),
                (Semantic::TEXCOORD1_U.0, 2, 5),
                (Semantic::TEXCOORD2_U.0, 2, 6),
                (Semantic::VIEW_X.0, 3, 8),
            ];
            if semantic == Semantic::INVALID {
                continue;
            }
            let Some((first, _, kind)) =
                TYPES.into_iter().find(|&(first, count, _)| (first..first + count).contains(&semantic.0))
            else {
                log::error!(target: "HW.GPU", "Unknown output attribute mapping: {:03x?}", output.semantics());
                continue;
            };
            let component = 1 << (semantic.0 - first);
            match table.iter_mut().find(|entry| (entry.0, entry.1) == (kind, register)) {
                Some(entry) => entry.2 |= component,
                None => table.push((kind, register, component)),
            }
        }
    }
    table
}
fn shader_binary(pica: &PicaState) -> Vec<u8> {
    const DVLP: u32 = 12;
    const DVLP_WORDS: usize = 7;
    const DVLE: u32 = DVLP + DVLP_WORDS as u32 * 4;
    const DVLE_WORDS: usize = 16;
    let magic = |name: &[u8; 4]| u32::from_le_bytes(*name);
    let setup = &pica.vs;
    let code = (setup.program.len() as u32, DVLE + DVLE_WORDS as u32 * 4);
    let patterns = (setup.swizzles.len() as u32, code.1 + code.0 * 4);

    let outputs = output_table(pica);
    let outputs_at = patterns.1 + patterns.0 * 8;
    let mut constants: Vec<[u32; 5]> = Vec::new();
    let mut constant = |kind: u32, register: usize, value: [u32; 4]| {
        let [a, b, c, d] = value;
        constants.push([kind | (register as u32) << 16, a, b, c, d]);
    };
    for (i, &value) in setup.uniforms.b.iter().enumerate() {
        constant(0, i, [value.into(), 0, 0, 0]);
    }
    for (i, &value) in setup.uniforms.i.iter().enumerate() {
        constant(1, i, [u32::from_le_bytes(value), 0, 0, 0]);
    }
    for (i, value) in setup.uniforms.f.iter().enumerate() {
        if is_set(value) {
            constant(2, i, value.map(float24));
        }
    }

    let mut words = vec![magic(b"DVLB"), 1, DVLE];
    words.extend([magic(b"DVLP"), 0, code.1 - DVLP, code.0, patterns.1 - DVLP, patterns.0, 0]);
    let mut dvle = [0; DVLE_WORDS];
    dvle[0] = magic(b"DVLE");
    dvle[2] = pica.regs.internal.vs.main_offset();
    dvle[6] = outputs_at + outputs.len() as u32 * 8 - DVLE;
    dvle[7] = constants.len() as u32;
    dvle[10] = outputs_at - DVLE;
    dvle[11] = outputs.len() as u32;
    words.extend(dvle);
    // TODO: only the part of the program that is used
    words.extend(setup.program.iter());
    words.extend(setup.swizzles.iter().flat_map(|&pattern| [pattern, 0]));
    words.extend(outputs.iter().flat_map(|&(kind, register, mask)| [kind as u32 | (register as u32) << 16, mask]));
    words.extend(constants.as_flattened());
    words.into_iter().flat_map(u32::to_le_bytes).collect()
}
/// The shader binary (SHBIN) of the running program.
pub fn dump_shader(path: &Path, pica: &PicaState) -> std::io::Result<()> {
    std::fs::write(path, shader_binary(pica))
}
/// The textures of the current draw as RGBA: width, height, pixels. Units that are off or whose texture is not in
/// memory are left out.
pub fn dump_textures(memory: &GuestMemory, pica: &PicaState) -> Vec<(u32, u32, Vec<u8>)> {
    let texturing = &pica.regs.internal.texturing;
    let config = texturing.main_config();
    let on = [config.texture0_enable(), config.texture1_enable(), config.texture2_enable()];
    let units = (0..3).filter(|&unit| on[unit]);
    let dump = |unit| {
        let info = TextureInfo::of_unit(texturing, unit);
        let (width, height) = (info.width, info.height);
        let tiles = width.div_ceil(8) as usize * height.div_ceil(8) as usize;
        let mut source = vec![0; tiles * tile_size(info.format)];
        memory.phys(info.addr, source.len() as u32)?.copy_to(0, &mut source);
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        Some((width, height, pixels.flat_map(|(x, y)| lookup(&source, x, y, &info, false)).collect()))
    };
    units.filter_map(dump).collect()
}

fn is_set(value: &[F24; 4]) -> bool {
    value.iter().any(|component| component.get() != 0.0)
}
fn is_ordinary(value: F24) -> bool {
    value.get().abs() <= 3.0e38
}
struct Brief<'a>(&'a [F24]);
impl std::fmt::Display for Brief<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digits = f.precision().unwrap_or(3);
        for (i, value) in self.0.iter().enumerate() {
            write!(f, "{}{:.digits$}", if i == 0 { "" } else { "," }, value.get())?;
        }
        Ok(())
    }
}

/// Keys of the geometry shaders that were dumped last.
pub(crate) type DumpedPrograms = VecDeque<u64>;

fn input_registers(config: &ShaderRegs) -> String {
    let registers = (0..=config.max_input_attribute_index() as usize).map(|n| config.register_for_attribute(n));
    registers.map(|register| format!("v{register}")).collect::<Vec<_>>().join(",")
}
/// The geometry shader and how it is set up, once for each.
pub(crate) fn dump_geometry_program(pica: &mut PicaState, dumped: &mut DumpedPrograms) {
    let PicaState { regs, vs: vs_setup, gs: setup, .. } = pica;
    let (pipeline, gs, vs) = (&regs.internal.pipeline, &regs.internal.gs, &regs.internal.vs);
    if pipeline.use_gs() != UseGs::YES {
        return;
    }
    let config = pipeline.gs_config();
    let outputs = pipeline.vs_outmap_total_minus_1_a();
    let (code, operands) = (setup.program_hash(), setup.swizzle_hash());
    let key = code
        ^ operands.wrapping_mul(3)
        ^ u64::from(gs.main_offset()) << 48
        ^ u64::from(gs.input_buffer_config()) << 16
        ^ u64::from(gs.output_mask())
        ^ if config.mode() == GsMode::POINT { 1 } else { 2 } << 40
        ^ u64::from(outputs) << 44;
    if dumped.contains(&key) {
        return;
    }
    dumped.push_back(key);
    if dumped.len() > 16 {
        dumped.pop_front();
    }

    let ints: String = (0..4).map(|i| gs.int_uniform(i)).map(|[x, y, z, _]| format!(" ({x},{y},{z})")).collect();
    line(|| {
        format!(
            "  gs program {code:016X} swizzle {operands:016X} main={} mode={} vs_outputs={} vs_output_mask={:04X} \
             gs_inputs={} [{}] gs_output_mask={:04X} exclusive={} variable={} fixed_vertices={} stride={} start={} \
             main_vertices={} input_to_uniform={} bools={:04X} ints={ints} | vs {:016X} main={} inputs [{}] | outmap \
             total {}",
            gs.main_offset(),
            config.mode().0,
            outputs + 1,
            vs.output_mask(),
            gs.max_input_attribute_index() + 1,
            input_registers(gs),
            gs.output_mask(),
            pipeline.gs_unit_exclusive_configuration() as u32,
            pipeline.variable_primitive() as u32,
            config.fixed_vertex_num_minus_1() + 1,
            config.stride_minus_1() + 1,
            config.start_index(),
            pipeline.variable_vertex_main_num_minus_1().wrapping_add(1),
            gs.input_to_uniform(),
            gs.bool_uniforms(),
            vs_setup.program_hash(),
            vs.main_offset(),
            input_registers(vs),
            regs.internal.rasterizer.vs_output_total(),
        )
    });
    let rasterizer = &regs.internal.rasterizer;
    let outputs = rasterizer.vs_output_attributes().iter().take(rasterizer.vs_output_total() as usize);
    for (i, map) in outputs.enumerate() {
        let [x, y, z, w] = map.semantics().map(|semantic| semantic.0);
        line(|| format!("  gs outmap {i}: {x} {y} {z} {w}"));
    }
    for (name, words) in [("code", &setup.program[..]), ("operands", &setup.swizzles[..])] {
        let used = words.iter().rposition(|&word| word != 0).map_or(0, |last| last + 1);
        for (row, words) in words[..used].chunks(8).enumerate() {
            let text: String = words.iter().map(|word| format!(" {word:08X}")).collect();
            line(|| format!("  gs {name} {:04X}:{text}", row * 8));
        }
    }
    // The float uniforms it has now, which tell what its constants are.
    for (i, value) in setup.uniforms.f.iter().enumerate().filter(|(_, value)| is_set(value)) {
        let [x, y, z, w] = value.map(F24::get);
        line(|| format!("  gs c{i}: {x} {y} {z} {w}"));
    }
}

/// A vertex of the draw, shaded here.
struct Shaded {
    vertex: u32,
    input: AttributeBuffer,
    output: OutputVertex,
    /// Pixel in the target, depth, w.
    place: [f32; 4],
}
/// `false` if the indices are not in memory.
fn for_vertices(
    memory: &GuestMemory,
    pica: &mut PicaState,
    engine: &mut dyn ShaderEngine,
    indexed: bool,
    mut visit: impl FnMut(Shaded),
) -> bool {
    let regs = &pica.regs.internal;
    let pipeline = &regs.pipeline;
    let (addr, len) = index_range(pipeline);
    let indices = memory.gpu_peek(addr, len);
    if indexed && indices.is_none() {
        return false;
    }
    let loader = VertexLoader::new(pipeline);
    let base = pipeline.vertex_attributes().physical_base_address();
    engine.prepare(&mut pica.vs, regs.vs.main_offset());
    let mut unit = ShaderUnit::default();
    let rasterizer = &regs.rasterizer;
    let half = [rasterizer.viewport_size_x(), rasterizer.viewport_size_y()].map(|raw| F24::from_raw(raw).get());
    let corner = [rasterizer.viewport_corner().x() as f32, rasterizer.viewport_corner().y() as f32];
    for index in 0..pipeline.num_vertices() as usize {
        let vertex = match &indices {
            Some(indices) if indexed && pipeline.index_array().format() == IndexFormat::BYTE => {
                indices.read::<u8>(index).unwrap_or(0).into()
            }
            Some(indices) if indexed => indices.read::<u16>(index * 2).unwrap_or(0).into(),
            _ => (index as u32).wrapping_add(pipeline.vertex_offset()),
        };
        let input = loader.load(memory, base, vertex, &pica.default_attributes);
        unit.load_input(&regs.vs, &input);
        engine.run(&pica.vs, &mut unit, None);
        let output = OutputVertex::new(rasterizer, &unit.output(&regs.vs));
        let [x, y, z, w] = output.position.map(F24::get);
        let place = [(x / w + 1.0) * half[0] + corner[0], (y / w + 1.0) * half[1] + corner[1], z / w, w];
        visit(Shaded { vertex, input, output, place });
    }
    true
}
fn loaders(pipeline: &PipelineRegs, components: bool) -> String {
    let used = pipeline.vertex_attributes().attribute_loaders().iter();
    let mut text = String::new();
    for loader in used.filter(|loader| loader.component_count() != 0 && loader.byte_count() != 0) {
        let _ = write!(text, " +{:X}/{}", loader.data_offset(), loader.byte_count());
        if components {
            let _ = write!(text, "x{}", loader.component_count());
        }
    }
    text
}
/// Where the vertices and indices are.
fn sources(pipeline: &PipelineRegs) -> String {
    let base = pipeline.vertex_attributes().physical_base_address();
    let size = if pipeline.index_array().format() == IndexFormat::BYTE { 1 } else { 2 };
    format!("base {:08X} indices at {:08X} ({size} bytes each)", base.0, index_range(pipeline).0.0)
}

/// Where the vertices of a draw end up, and for one of a few triangles all that goes into them.
pub(crate) fn dump_small_draw(
    memory: &GuestMemory,
    pica: &mut PicaState,
    engine: &mut dyn ShaderEngine,
    indexed: bool,
) {
    let pipeline = pica.regs.internal.pipeline;
    let count = pipeline.num_vertices();
    if pipeline.use_gs() != UseGs::NO || count == 0 {
        return;
    }
    if count > MAX_COVER_VERTICES {
        return dump_mesh_draw(memory, pica, engine, indexed);
    }
    let whole = count <= 6;
    let mut text = String::from(if whole {
        "  draw vertices (pixel in the target; texture coordinates 0, 1, 2; colour; depth):"
    } else {
        "  draw vertices (pixel in the target; depth):"
    });
    // What went into the shader: which vertices, their first attributes, and the float uniforms that are not zero. It
    // tells a draw whose data is wrong from one whose constants are.
    let mut inputs = format!("  draw inputs: {} loaders{} |", sources(&pipeline), loaders(&pipeline, false));
    let in_memory = for_vertices(memory, pica, engine, indexed, |Shaded { vertex, input, output, place }| {
        let [x, y, depth, _] = place;
        let _ = if whole {
            let OutputVertex { tc0, tc1, tc2, colour, .. } = &output;
            write!(
                text,
                " [{x:.2},{y:.2}; {:.4}; {:.4}; {:.4}; {:.3}; {depth:.6}]",
                Brief(tc0),
                Brief(tc1),
                Brief(tc2),
                Brief(colour)
            )
        } else {
            write!(text, " [{x:.2},{y:.2}; {depth:.4}]")
        };
        let _ = write!(inputs, " #{vertex}");
        for attribute in &input[..3] {
            let _ = write!(inputs, "({:.3})", Brief(attribute));
        }
    });
    if !in_memory {
        return;
    }
    line(|| text);
    if whole {
        line(|| inputs);
        let used = pica.vs.uniforms.f.iter().enumerate().filter(|(_, value)| is_set(value)).take(48);
        let used: String = used.map(|(i, value)| format!(" c{i}=({:.3})", Brief(value))).collect();
        line(|| format!("  draw uniforms:{used}"));
    }
}

/// What a mesh covers, and what is odd about its inputs.
fn dump_mesh_draw(memory: &GuestMemory, pica: &mut PicaState, engine: &mut dyn ShaderEngine, indexed: bool) {
    let (mut lowest, mut highest) = ([1e30f32; 4], [-1e30f32; 4]);
    let (mut behind, mut broken) = (0, 0);
    let mut vertices = (u32::MAX, 0);
    let mut first = String::new();
    // Inputs that are no ordinary numbers: the console multiplies an infinity by zero to zero, a host GPU to "not a
    // number", so these are where a mesh can differ between the two.
    let (mut infinite, mut nan, mut largest) = ([0; 12], [0; 12], [0f32; 12]);
    let mut odd_vertex = String::new();
    let mut seen = 0;
    let in_memory = for_vertices(memory, pica, engine, indexed, |Shaded { vertex, input, output, place }| {
        vertices = (vertices.0.min(vertex), vertices.1.max(vertex));
        for (attribute, value) in input[..12].iter().enumerate() {
            for number in value.map(F24::get) {
                if number.is_nan() {
                    nan[attribute] += 1;
                } else if number.abs() > 3.0e38 {
                    infinite[attribute] += 1;
                } else {
                    largest[attribute] = largest[attribute].max(number.abs());
                }
            }
            if odd_vertex.is_empty() && !value.iter().all(|&number| is_ordinary(number)) {
                odd_vertex = format!(" the first: vertex #{vertex} a{attribute}=({:.6})", Brief(value));
            }
        }
        if place.iter().any(|number| number.is_nan()) {
            broken += 1;
        } else {
            behind += u32::from(place[3] <= 0.0);
            for (i, number) in place.into_iter().enumerate() {
                (lowest[i], highest[i]) = (lowest[i].min(number), highest[i].max(number));
            }
        }
        if seen < 3 {
            let _ = write!(first, " #{vertex} in");
            for value in &input[..8] {
                let _ = write!(first, "({:.3})", Brief(value));
            }
            let OutputVertex { position, colour, tc0, .. } = &output;
            let _ =
                write!(first, " out pos({:.3}) colour({:.3}) tc0({:.4})", Brief(position), Brief(colour), Brief(tc0));
        }
        seen += 1;
    });
    if !in_memory {
        line(|| "  draw mesh: its indices are not in memory".into());
        return;
    }

    let (pipeline, vs) = (&pica.regs.internal.pipeline, &pica.regs.internal.vs);
    let arrays = pipeline.vertex_attributes();
    // The attributes as the game declares them: b, ub, s or f and how many, or "fixed" for one that has the same value
    // for every vertex. And the register of the shader each goes to, for as many as the shader takes.
    let mut attributes = String::new();
    for n in 0..arrays.num_total_attributes() as usize {
        let _ = if arrays.is_default_attribute(n) {
            write!(attributes, " a{n}=fixed")
        } else {
            let format = ["b", "ub", "s", "f"][arrays.format(n).0 as usize & 3];
            write!(attributes, " a{n}={format}{}", arrays.num_elements(n))
        };
    }
    let _ = write!(attributes, "; the shader takes {}:", vs.max_input_attribute_index() + 1);
    for n in 0..=vs.max_input_attribute_index() as usize {
        let _ = write!(attributes, " a{n}>v{}", vs.register_for_attribute(n));
    }
    line(|| {
        format!(
            "  draw mesh, shaded here: x {:.1} to {:.1}, y {:.1} to {:.1} (pixels of the target), depth {:.4} to {:.4}, \
             w {:.3} to {:.3}; {behind} of {seen} vertices behind the viewer, {broken} not numbers; vertices {} to {}; \
             {} loaders{}; attributes{attributes}",
            lowest[0],
            highest[0],
            lowest[1],
            highest[1],
            lowest[2],
            highest[2],
            lowest[3],
            highest[3],
            vertices.0,
            vertices.1,
            sources(pipeline),
            loaders(pipeline, true)
        )
    });
    line(|| format!("  draw mesh, its first vertices:{first}"));

    let mut odd = String::new();
    for attribute in (0..12).filter(|&n| infinite[n] != 0 || nan[n] != 0) {
        let _ = write!(odd, " a{attribute}: {} infinite, {} not numbers;", infinite[attribute], nan[attribute]);
    }
    let uniforms = &pica.vs.uniforms;
    for (i, value) in uniforms.f.iter().enumerate() {
        if !value.iter().all(|&number| is_ordinary(number)) {
            let _ = write!(odd, " c{i}=({:.6});", Brief(value));
        }
    }
    if odd.is_empty() {
        odd.push_str(" none");
    }
    let sizes = largest.iter().enumerate().take(arrays.num_total_attributes() as usize);
    let sizes: String = sizes.map(|(n, largest)| format!(" a{n} {largest:.3e}")).collect();
    line(|| {
        format!(
            "  draw mesh, inputs that are no ordinary numbers:{odd}{odd_vertex}; largest ordinary value of each \
             attribute:{sizes}"
        )
    });

    let mut text = String::from("  draw uniforms: bools");
    text.extend(uniforms.b.iter().map(|&on| if on != 0 { '1' } else { '0' }));
    for (i, [x, y, z, w]) in uniforms.i.iter().enumerate() {
        let _ = write!(text, " i{i}=({x},{y},{z},{w})");
    }
    let mut shown = 0;
    for (i, value) in uniforms.f.iter().enumerate().filter(|(_, value)| is_set(value)) {
        // All of the last ones, where games keep constants, and the others while there is room.
        if i >= 88 || shown < 64 {
            let _ = write!(text, " c{i}=({:.3})", Brief(value));
            shown += 1;
        }
    }
    line(|| text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regs::ShaderMode;

    fn state() -> PicaState {
        crate::core::PicaCore::new(GuestMemory::new(false).unwrap()).state
    }

    #[test]
    fn shader_binaries_have_their_parts_where_the_headers_say() {
        let mut pica = state();
        pica.vs.write_program(0, &[0x8800_0000]);
        pica.vs.write_swizzles(1, &[0x1234]);
        pica.vs.uniforms.b[3] = 1;
        pica.vs.uniforms.i[1] = [1, 2, 3, 4];
        pica.vs.uniforms.f[95] = [F24::new(-1.5), F24::new(0.0), F24::new(1.0), F24::new(2.0)];
        pica.regs.internal.vs.set_main_offset(7);
        for output in pica.regs.internal.rasterizer.vs_output_attributes_mut() {
            output.0[0] = 0x1F1F_1F1F;
        }
        // x and y of a position, u and v of a texture coordinate.
        pica.regs.internal.rasterizer.vs_output_attributes_mut()[2].0[0] = 0x0D0C_0100;

        let bytes = shader_binary(&pica);
        let word = |at: u32| u32::from_le_bytes(bytes[at as usize..][..4].try_into().unwrap());
        assert_eq!((&bytes[..4], word(4)), (&b"DVLB"[..], 1));
        let (dvlp, dvle) = (12, word(8));
        assert_eq!((&bytes[12..16], &bytes[dvle as usize..][..4]), (&b"DVLP"[..], &b"DVLE"[..]));
        assert_eq!((word(dvlp + 12), word(dvlp + word(dvlp + 8))), (4096, 0x8800_0000));
        let patterns = dvlp + word(dvlp + 16);
        assert_eq!((word(dvlp + 20), word(patterns), word(patterns + 8)), (4096, 0, 0x1234));
        assert_eq!(word(dvle + 8), 7);
        let outputs = dvle + word(dvle + 0x28);
        assert_eq!(word(dvle + 0x2C), 2);
        assert_eq!([0, 4, 8, 12].map(|at| word(outputs + at)), [2 << 16, 3, 3 | 2 << 16, 3]);
        let constants = dvle + word(dvle + 0x18);
        assert_eq!(word(dvle + 0x1C), 16 + 4 + 1);
        assert_eq!([word(constants + 60), word(constants + 64)], [3 << 16, 1]);
        assert_eq!([word(constants + 17 * 20), word(constants + 17 * 20 + 4)], [1 | 1 << 16, 0x0403_0201]);
        let last = constants + 20 * 20;
        assert_eq!([0, 4, 8, 12, 16].map(|at| word(last + at)), [2 | 95 << 16, 0xBF_8000, 0, 0x3F_0000, 0x40_0000]);
        assert_eq!(last as usize + 20, bytes.len());
    }
    #[test]
    fn floats_of_24_bits_come_back() {
        for raw in [0, 0x80_0000, 0x3F_0000, 0xBF_8000, 0x01_0001, 0x7E_FFFF] {
            assert_eq!(float24(F24::from_raw(raw)), raw);
        }
    }
    #[test]
    fn dumps_of_draws_do_not_disturb_them() {
        // The text only goes somewhere while a frame is dumped. This is for what the functions do on their way.
        let memory = GuestMemory::new(false).unwrap();
        let mut pica = state();
        pica.vs.write_program(0, &[0x8800_0000]);
        let pipeline = &mut pica.regs.internal.pipeline;
        pipeline.vertex_attributes_mut().set_base_address(0x1800_0000 / 16);
        for count in [3, 40] {
            pica.regs.internal.pipeline.set_num_vertices(count);
            dump_small_draw(&memory, &mut pica, &mut crate::shader::Interpreter, true);
        }
        let mut dumped = DumpedPrograms::default();
        dump_geometry_program(&mut pica, &mut dumped);
        assert!(dumped.is_empty());
        pica.regs.internal.pipeline.set_use_gs(UseGs::YES);
        pica.regs.internal.gs.set_shader_mode(ShaderMode::GS);
        for entry in (0..20).chain(4..20) {
            pica.regs.internal.gs.set_main_offset(entry);
            dump_geometry_program(&mut pica, &mut dumped);
        }
        assert_eq!(dumped.len(), 16);
    }
}

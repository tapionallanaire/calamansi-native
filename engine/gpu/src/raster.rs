//! software rasterization of PICA200 draw calls

use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex};

use rayon::prelude::*;

use crate::registers::*;
use crate::lighting::{Lighting, Tables};

#[cfg(feature = "vulkan")]
pub(crate) mod hardware;
#[cfg(feature = "gles")]
pub(crate) mod gles;
#[cfg(feature = "vulkan")]
pub(crate) mod host_gpu;
use crate::texture::TextureFormat;
use crate::shader::{self, ShaderUnit, Vec4};
use crate::{format::ColorFormat, GpuMemory};

/// reads a float24 encoded viewport register
fn read_float24(registers: &[u32], index: usize) -> f32 {
    crate::shader::isa::decode_float24(registers[index])
}

/// decodes a GPUREG_*_LOC register into a physical addr
fn loc_register(registers: &[u32], index: usize) -> u32 {
    (registers[index] & 0x0FFF_FFFF) << 3
}

struct AttributeLoader {
    offset: u32,
    /// for each of the loader's up to twelve components, the attribute (0 to 11) it holds, or 12 to 15 for four to sixteen bytes of padding
    components: u64,
    stride: u32,
    component_count: u32,
}

fn read_loaders(registers: &[u32]) -> [AttributeLoader; REG_ATTRIBUTE_LOADER_COUNT] {
    std::array::from_fn(|i| {
        let base = REG_ATTRIBUTE_LOADER + i * REG_ATTRIBUTE_LOADER_STRIDE;
        let word1 = registers[base + 1];
        let word2 = registers[base + 2];
        // the third word holds components 8 to 11 in its low half,
        // the bytes per vertex in bits 23 to 16 and the component count in 31 to 28
        AttributeLoader {
            offset: registers[base] & 0x0FFF_FFFF,
            components: word1 as u64 | (((word2 & 0xFFFF) as u64) << 32),
            // bits 16 to 23, not 24 to 31, wasted hours on this shit
            stride: (word2 >> 16) & 0xFF,
            component_count: (word2 >> 28) & 0xF,
        }
    })
}

/// (type, component_count) for attribute slot, from the combined 64 bit format register
fn attribute_format(registers: &[u32], slot: u32) -> (u32, u32) {
    let combined =
        registers[REG_ATTRIBUTE_FORMAT_LOW] as u64 | ((registers[REG_ATTRIBUTE_FORMAT_HIGH] as u64) << 32);
    let nibble = ((combined >> (slot * 4)) & 0xF) as u32;
    (nibble & 0x3, (nibble >> 2) + 1)
}

/// byte size of one component of the given attribute type (0 byte, 1 ubyte, 2 short, 3 float)
fn component_size(ty: u32) -> u32 {
    match ty {
        0 | 1 => 1,
        2 => 2,
        _ => 4,
    }
}

/// one component of an attribute from its bytes, like LoaderPlan::place reads them
#[cfg(test)]
fn component(bytes: &[u8], ty: u32) -> f32 {
    match ty {
        0 => bytes[0] as i8 as f32,
        1 => bytes[0] as f32,
        2 => i16::from_le_bytes([bytes[0], bytes[1]]) as f32,
        _ => f32::from_bits(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
    }
}

/// where an attribute sits in a loader's vertex
struct Field {
    id: usize,
    offset: u32,
    ty: u32,
    count: u32,
}

/// one attribute array, as a vertex of it is laid out
struct LoaderLayout {
    /// the loader, 0 to 11
    index: usize,
    offset: u32,
    stride: u32,
    /// the bytes of a vertex the fields take
    size: u32,
    fields: Vec<Field>,
}

/// how the attribute arrays lay out a vertex, worked out once per draw instead of per vertex
struct VertexLayout {
    loaders: Vec<LoaderLayout>,
}

impl VertexLayout {
    fn read(registers: &[u32]) -> VertexLayout {
        let loaders = read_loaders(registers)
            .iter()
            .enumerate()
            .filter(|(_, loader)| loader.component_count > 0)
            .map(|(index, loader)| {
                let mut offset = 0u32;
                let mut fields = Vec::new();
                for slot in 0..loader.component_count.min(12) {
                    let id = ((loader.components >> (slot * 4)) & 0xF) as usize;
                    if id >= 12 {
                        // padding, aligned to a word, then 4, 8, 12 or 16 bytes
                        offset = offset.next_multiple_of(4) + (id as u32 - 11) * 4;
                        continue;
                    }
                    let (ty, count) = attribute_format(registers, id as u32);
                    let size = component_size(ty);
                    // each attribute starts aligned to its component size
                    offset = offset.next_multiple_of(size);
                    fields.push(Field { id, offset, ty, count });
                    offset += size * count;
                }
                LoaderLayout { index, offset: loader.offset, stride: loader.stride, size: offset, fields }
            })
            .collect();
        VertexLayout { loaders }
    }
}

/// a draw's vertices as the shader takes them, worked out once per draw
/// what each input register holds when no array feeds it, and the fields the arrays do give, each going straight to its register
#[derive(Clone)]
struct InputPlan {
    template: [Vec4; shader::INPUT_REGISTERS],
    /// for each input register, the fixed attribute it takes, if one does
    fixed: [Option<usize>; shader::INPUT_REGISTERS],
    loaders: Vec<LoaderPlan>,
}

/// the fields one array gives, and where a vertex of it is
#[derive(Clone)]
struct LoaderPlan {
    /// the loader, 0 to 11, whose register holds the array's offset
    index: usize,
    offset: u32,
    stride: u32,
    size: u32,
    fields: Vec<PlacedField>,
}

/// a field of an array's vertex, and the input register it lands in
#[derive(Clone)]
struct PlacedField {
    offset: u32,
    ty: u32,
    count: u32,
    register: usize,
}

impl InputPlan {
    /// what fetch_vertex works out for every vertex, the same way
    /// an attribute an array gives gets read, one flagged fixed takes the value the command list set,
    /// the rest read (0, 0, 0, 1), and the unit's permutation places them,
    /// a later attribute over an earlier one in the same register
    fn new(registers: &[u32], layout: &VertexLayout, fixed: &[Vec4; 16]) -> InputPlan {
        // the array field that gives each attribute, the last when several do
        let mut source = [None; 12];
        for (l, loader) in layout.loaders.iter().enumerate() {
            for (f, field) in loader.fields.iter().enumerate() {
                source[field.id] = Some((l, f));
            }
        }
        let count = (((registers[REG_VS_NUM_INPUT_ATTRIBUTES] & 0xF) + 1) as usize).min(12);
        let map = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] as u64
            | ((registers[REG_VS_BLOCK + SHADER_INPUT_MAP_HIGH] as u64) << 32);
        let mut owner = [None; shader::INPUT_REGISTERS];
        for id in 0..count {
            owner[((map >> (id * 4)) & 0xF) as usize] = Some(id);
        }
        let fixed_mask = (registers[REG_ATTRIBUTE_FORMAT_HIGH] >> 16) & 0xFFF;
        let mut template = [shader::ZERO; shader::INPUT_REGISTERS];
        let mut fixed_registers = [None; shader::INPUT_REGISTERS];
        let mut loaders: Vec<LoaderPlan> = layout
            .loaders
            .iter()
            .map(|loader| LoaderPlan {
                index: loader.index,
                offset: loader.offset,
                stride: loader.stride,
                size: loader.size,
                fields: Vec::new(),
            })
            .collect();
        for (register, id) in owner.iter().enumerate() {
            let Some(id) = *id else { continue };
            match source[id] {
                Some((l, f)) => {
                    let field = &layout.loaders[l].fields[f];
                    loaders[l].fields.push(PlacedField { offset: field.offset, ty: field.ty, count: field.count, register });
                }
                None if fixed_mask & (1 << id) != 0 => fixed_registers[register] = Some(id),
                None => template[register] = [0.0, 0.0, 0.0, 1.0],
            }
        }
        loaders.retain(|loader| !loader.fields.is_empty());
        let mut plan = InputPlan { template, fixed: fixed_registers, loaders };
        plan.refresh(registers, fixed);
        plan
    }

    /// what a draw changes w/o changing how its vertices are laid out, where its arrays start and the values of its fixed attributes
    fn refresh(&mut self, registers: &[u32], fixed: &[Vec4; 16]) {
        for loader in &mut self.loaders {
            loader.offset = registers[REG_ATTRIBUTE_LOADER + loader.index * REG_ATTRIBUTE_LOADER_STRIDE] & 0x0FFF_FFFF;
        }
        for (register, id) in self.fixed.iter().enumerate() {
            if let Some(id) = *id {
                self.template[register] = fixed[id];
            }
        }
    }

    /// the input registers of each of vertices, into inputs, written where they stay
    /// the template for each vertex, then each array's fields over it
    /// an array whose vertices sit together in memory (from the first used to the last) gets looked up once for
    /// all of them instead of once per vertex
    fn fetch_all<M: GpuMemory>(&self, memory: &mut M, base: u32, vertices: &[u32], inputs: &mut Vec<[Vec4; shader::INPUT_REGISTERS]>) {
        inputs.clear();
        inputs.resize(vertices.len(), self.template);
        let (Some(&low), Some(&high)) = (vertices.iter().min(), vertices.iter().max()) else {
            return;
        };
        for loader in &self.loaders {
            let size = loader.size as usize;
            let (first, last) = (base + loader.offset + low * loader.stride, base + loader.offset + high * loader.stride);
            let start = memory.translate(first);
            // the translation goes on in step to the last vertex, a region ending in between wouldn't
            let along = memory.translate(last) == start.wrapping_add(last - first);
            if let Some(bytes) = along.then(|| memory.slice(start, (last - first) as usize + size)).flatten() {
                loader.place_all(bytes, low, vertices, inputs);
                continue;
            }
            for (input, &vertex) in inputs.iter_mut().zip(vertices) {
                // base is physical, and a loader's offset can carry it from one region into another,
                // titles point the base at the start of VRAM and reach vertex data in FCRAM thru the offset
                let vertex = memory.translate(base + loader.offset + vertex * loader.stride);
                match memory.slice(vertex, size) {
                    Some(bytes) => loader.place(bytes, input),
                    None => {
                        // twelve fields of sixteen bytes, plus their alignment, fit
                        let mut bytes = [0u8; 256];
                        memory.read(vertex, &mut bytes[..size]);
                        loader.place(&bytes[..size], input);
                    }
                }
            }
        }
    }

    /// each array's bytes from vertex low to high, copied, for decoding on another thread w/ decode
    /// none where an array's vertices don't sit together in memory,
    /// or the vertices between them make it way longer than the count drawn needs
    fn copy<M: GpuMemory>(&self, memory: &mut M, base: u32, (low, high): (u32, u32), count: u32) -> Option<Vec<Vec<u8>>> {
        let mut arrays = Vec::with_capacity(self.loaders.len());
        for loader in &self.loaders {
            let size = loader.size as usize;
            let (first, last) = (base + loader.offset + low * loader.stride, base + loader.offset + high * loader.stride);
            let len = (last - first) as usize + size;
            if len > (count as usize * loader.stride.max(loader.size) as usize).saturating_mul(4) + 4096 {
                return None;
            }
            let start = memory.translate(first);
            if memory.translate(last) != start.wrapping_add(last - first) {
                return None;
            }
            arrays.push(memory.slice(start, len)?.to_vec());
        }
        Some(arrays)
    }

    /// the input registers of each of vertices, into inputs,
    /// from the bytes copy made of each array from vertex low on, like fetch_all reads them from memory
    fn decode(&self, arrays: &[Vec<u8>], low: u32, vertices: &[u32], inputs: &mut Vec<[Vec4; shader::INPUT_REGISTERS]>) {
        inputs.clear();
        inputs.resize(vertices.len(), self.template);
        for (loader, bytes) in self.loaders.iter().zip(arrays) {
            loader.place_all(bytes, low, vertices, inputs);
        }
    }

    /// one vertex's input registers
    #[cfg(test)]
    fn fetch<M: GpuMemory>(&self, memory: &mut M, base: u32, vertex_index: u32) -> [Vec4; shader::INPUT_REGISTERS] {
        let mut inputs = Vec::new();
        self.fetch_all(memory, base, &[vertex_index], &mut inputs);
        inputs[0]
    }
}

impl LoaderPlan {
    /// puts the fields of each of vertices in its input registers, from the array's bytes starting at vertex low
    fn place_all(&self, bytes: &[u8], low: u32, vertices: &[u32], inputs: &mut [[Vec4; shader::INPUT_REGISTERS]]) {
        let size = self.size as usize;
        for (input, &vertex) in inputs.iter_mut().zip(vertices) {
            let at = ((vertex - low) * self.stride) as usize;
            self.place(&bytes[at..at + size], input);
        }
    }

    /// puts the fields of a vertex's bytes in their registers
    /// components an array doesn't give read as (0, 0, 0, 1), a two component texture coord arrives as (u, v, 0, 1)
    fn place(&self, bytes: &[u8], input: &mut [Vec4; shader::INPUT_REGISTERS]) {
        for field in &self.fields {
            // the type once per field instead of once per component, like component reads it
            let (at, count) = (field.offset as usize, field.count as usize);
            let mut value = [0.0f32, 0.0, 0.0, 1.0];
            let slots = value.iter_mut().enumerate().take(count);
            match field.ty {
                0 => slots.for_each(|(i, slot)| *slot = bytes[at + i] as i8 as f32),
                1 => slots.for_each(|(i, slot)| *slot = bytes[at + i] as f32),
                2 => slots.for_each(|(i, slot)| *slot = i16::from_le_bytes([bytes[at + i * 2], bytes[at + i * 2 + 1]]) as f32),
                _ => slots.for_each(|(i, slot)| {
                    let word = &bytes[at + i * 4..at + i * 4 + 4];
                    *slot = f32::from_bits(u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
                }),
            }
            input[field.register] = value;
        }
    }
}

/// the words a draw's vertex layout comes from, the attribute formats, each loader's components, stride and count,
/// and how the vertex shader takes its inputs
/// the loaders' offsets aren't among them, titles go from one mesh to the next by changing just those
const PLAN_KEY: usize = 2 + REG_ATTRIBUTE_LOADER_COUNT * 2 + 3;
/// the vertex layouts kept, more than a busy frame draws with
const PLANS: usize = 32;

/// the input plans of the vertex layouts draws used last, working one out takes longer than the rest of a small draw
#[derive(Default)]
struct Plans {
    keys: Vec<[u32; PLAN_KEY]>,
    plans: Vec<InputPlan>,
    /// the plan the last draw used, and the one a new layout replaces next
    current: usize,
    next: usize,
}

impl Plans {
    /// the plan for the layout the registers set, brought up to the draw
    fn update(&mut self, registers: &[u32], fixed: &[Vec4; 16]) -> &InputPlan {
        let mut key = [0; PLAN_KEY];
        key[0] = registers[REG_ATTRIBUTE_FORMAT_LOW];
        key[1] = registers[REG_ATTRIBUTE_FORMAT_HIGH];
        for i in 0..REG_ATTRIBUTE_LOADER_COUNT {
            let base = REG_ATTRIBUTE_LOADER + i * REG_ATTRIBUTE_LOADER_STRIDE;
            key[2 + i * 2] = registers[base + 1];
            key[3 + i * 2] = registers[base + 2];
        }
        key[PLAN_KEY - 3] = registers[REG_VS_NUM_INPUT_ATTRIBUTES];
        key[PLAN_KEY - 2] = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW];
        key[PLAN_KEY - 1] = registers[REG_VS_BLOCK + SHADER_INPUT_MAP_HIGH];
        let found = if self.keys.get(self.current) == Some(&key) {
            Some(self.current)
        } else {
            self.keys.iter().position(|kept| *kept == key)
        };
        self.current = match found {
            Some(i) => {
                self.plans[i].refresh(registers, fixed);
                i
            }
            None => {
                let plan = InputPlan::new(registers, &VertexLayout::read(registers), fixed);
                if self.keys.len() < PLANS {
                    self.keys.push(key);
                    self.plans.push(plan);
                    self.keys.len() - 1
                } else {
                    let i = self.next;
                    self.next = (i + 1) % PLANS;
                    self.keys[i] = key;
                    self.plans[i] = plan;
                    i
                }
            }
        };
        &self.plans[self.current]
    }

    /// the plan update last gave
    fn current(&self) -> &InputPlan {
        &self.plans[self.current]
    }
}

/// fetches one vertex's attributes and lays them out as shader input
#[cfg(test)]
fn fetch_vertex<M: GpuMemory>(
    registers: &[u32],
    memory: &mut M,
    // physical addr of the attribute arrays
    base: u32,
    layout: &VertexLayout,
    fixed: &[Vec4; 16],
    vertex_index: u32,
) -> [Vec4; shader::INPUT_REGISTERS] {
    InputPlan::new(registers, layout, fixed).fetch(memory, base, vertex_index)
}

/// places attributes in a shader unit's input registers (v0 to v15) like the unit's attribute permutation (in the
/// block at block) assigns them
fn map_inputs(registers: &[u32], block: usize, attributes: &[Vec4]) -> [Vec4; shader::INPUT_REGISTERS] {
    let map = registers[block + SHADER_INPUT_MAP_LOW] as u64
        | ((registers[block + SHADER_INPUT_MAP_HIGH] as u64) << 32);
    let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
    for (id, value) in attributes.iter().enumerate() {
        let register = ((map >> (id * 4)) & 0xF) as usize;
        input[register] = *value;
    }
    input
}

/// one vertex after shading, clip space position plus varyings
#[derive(Clone, Copy)]
struct Vertex {
    clip: Vec4,
    color: Vec4,
    /// texture coord sets 0 to 2, each (u, v)
    texcoords: [[f32; 2]; 3],
    /// the surface's orientation and the vector to the viewer, fragment lighting works from those
    quaternion: Vec4,
    view: [f32; 3],
    /// set 0's w, which a projected texture divides u and v by
    texcoord0_w: f32,
}

impl Vertex {
    /// the vertex a fraction t of the way from self to other, that's how clipping makes new vertices where an edge crosses a plane
    fn lerp(&self, other: &Vertex, t: f32) -> Vertex {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Vertex {
            clip: std::array::from_fn(|i| mix(self.clip[i], other.clip[i])),
            color: std::array::from_fn(|i| mix(self.color[i], other.color[i])),
            texcoords: std::array::from_fn(|set| {
                std::array::from_fn(|i| mix(self.texcoords[set][i], other.texcoords[set][i]))
            }),
            quaternion: std::array::from_fn(|i| mix(self.quaternion[i], other.quaternion[i])),
            view: std::array::from_fn(|i| mix(self.view[i], other.view[i])),
            texcoord0_w: mix(self.texcoord0_w, other.texcoord0_w),
        }
    }
}

/// where each varying the rasterizer needs lives in the shader's output registers, as GPUREG_SH_OUTMAP_O* describes it
#[derive(Debug, Clone, Copy)]
struct OutputMap {
    /// (register, component) for each of x, y, z, w
    position: [(usize, usize); 4],
    color: [Option<(usize, usize)>; 4],
    /// (u, v) of texture coord sets 0, 1 and 2
    texcoords: [[Option<(usize, usize)>; 2]; 3],
    quaternion: [Option<(usize, usize)>; 4],
    view: [Option<(usize, usize)>; 3],
    texcoord0_w: Option<(usize, usize)>,
}

impl Default for OutputMap {
    fn default() -> Self {
        // the layout picasso/nihstro assign when a shader doesn't say otherwise, only used when the registers describe nothing at all
        OutputMap {
            position: [(0, 0), (0, 1), (0, 2), (0, 3)],
            color: [
                Some((2, 0)),
                Some((2, 1)),
                Some((2, 2)),
                Some((2, 3)),
            ],
            texcoords: [[Some((3, 0)), Some((3, 1))], [None; 2], [None; 2]],
            quaternion: [None; 4],
            view: [None; 3],
            texcoord0_w: None,
        }
    }
}

fn read_output_map(registers: &[u32]) -> OutputMap {
    let total = (registers[REG_SHADER_OUTPUT_TOTAL] & 0x7).min(7) as usize;
    if total == 0 {
        return OutputMap::default();
    }

    let mut map = OutputMap {
        position: [(0, 0), (0, 1), (0, 2), (0, 3)],
        color: [None; 4],
        texcoords: [[None; 2]; 3],
        quaternion: [None; 4],
        view: [None; 3],
        texcoord0_w: None,
    };
    let mut saw_position = false;

    for register in 0..total {
        let word = registers[REG_SHADER_OUTPUT_MAP + register];
        for component in 0..4 {
            // each byte names the semantic that output component carries
            let semantic = ((word >> (component * 8)) & 0x1F) as usize;
            let slot = (register, component);
            match semantic {
                0..=3 => {
                    map.position[semantic] = slot;
                    saw_position = true;
                }
                4..=7 => map.quaternion[semantic - 4] = Some(slot),
                8..=11 => map.color[semantic - 8] = Some(slot),
                12..=13 => map.texcoords[0][semantic - 12] = Some(slot),
                14..=15 => map.texcoords[1][semantic - 14] = Some(slot),
                16 => map.texcoord0_w = Some(slot),
                18..=20 => map.view[semantic - 18] = Some(slot),
                22..=23 => map.texcoords[2][semantic - 22] = Some(slot),
                _ => {}
            }
        }
    }

    if !saw_position {
        return OutputMap::default();
    }
    map
}

/// runs the vertex shader over one vertex's inputs and returns the attributes it outputs, packed like the rest of the pipeline sees them
/// a stage's output attributes are the output registers its mask turns on, in order,
/// attribute 2 is the third enabled register, not necessarily o2
fn pack_outputs(outputs: &[Vec4; shader::OUTPUT_REGISTERS], mask: u32) -> [Vec4; 16] {
    // a mask of zero is a stage nobody set up, take the registers as they are instead of dropping everything
    if mask & 0xFFFF == 0 {
        return *outputs;
    }
    let mut packed = [shader::ZERO; 16];
    let enabled = (0..shader::OUTPUT_REGISTERS).filter(|register| mask & (1 << register) != 0);
    for (slot, register) in enabled.enumerate() {
        packed[slot] = outputs[register];
    }
    packed
}

/// where each of a vertex's 22 values comes from in a stage's output registers,
/// worked out once per draw from the output map and the stage's output mask
/// what packing the outputs and picking the varyings out of them gives, w/o packing every vertex
#[derive(Clone, Copy)]
struct VertexPlan {
    /// the output register times four plus the component, or PLAN_ZERO or PLAN_ONE, in the order of clip, color,
    /// texcoords, quaternion, view and set 0's w
    from: [u8; 22],
}

/// a value that no output register gives
const PLAN_ZERO: u8 = 64;
/// a color no output register gives
/// a shader that writes no color means "use white", not "use whatever happened to be in that register",
/// an untextured draw should come out lit instead of black, and a textured one unmodulated
const PLAN_ONE: u8 = 65;

impl VertexPlan {
    fn new(map: &OutputMap, mask: u32) -> VertexPlan {
        // the output register behind each attribute, like pack_outputs packs them, a mask of zero takes the registers as they are
        let mut registers = [None; shader::OUTPUT_REGISTERS];
        let enabled = (0..shader::OUTPUT_REGISTERS).filter(|register| mask & 0xFFFF == 0 || mask & (1 << register) != 0);
        for (slot, register) in enabled.enumerate() {
            registers[slot] = Some(register);
        }
        // an attribute past the enabled registers is packed as zero
        let read = |(attribute, component): (usize, usize)| registers[attribute].map_or(PLAN_ZERO, |register| (register * 4 + component) as u8);
        let or = |slot: Option<(usize, usize)>, missing: u8| slot.map_or(missing, read);
        let mut from = [PLAN_ZERO; 22];
        for i in 0..4 {
            from[i] = read(map.position[i]);
            from[4 + i] = or(map.color[i], PLAN_ONE);
            from[14 + i] = or(map.quaternion[i], PLAN_ZERO);
        }
        for (set, coordinates) in map.texcoords.iter().enumerate() {
            for (i, &slot) in coordinates.iter().enumerate() {
                from[8 + set * 2 + i] = or(slot, PLAN_ZERO);
            }
        }
        for (i, &slot) in map.view.iter().enumerate() {
            from[18 + i] = or(slot, PLAN_ZERO);
        }
        // a w no register gives divides nothing
        from[21] = or(map.texcoord0_w, PLAN_ONE);
        VertexPlan { from }
    }

    /// picks the rasterizer's varyings out of a vertex's output registers
    fn vertex(&self, outputs: &[Vec4; shader::OUTPUT_REGISTERS]) -> Vertex {
        let outputs = outputs.as_flattened();
        let get = |i: usize| match self.from[i] {
            PLAN_ZERO => 0.0,
            PLAN_ONE => 1.0,
            from => outputs[from as usize],
        };
        Vertex {
            clip: [get(0), get(1), get(2), get(3)],
            color: [get(4), get(5), get(6), get(7)],
            texcoords: [[get(8), get(9)], [get(10), get(11)], [get(12), get(13)]],
            quaternion: [get(14), get(15), get(16), get(17)],
            view: [get(18), get(19), get(20)],
            texcoord0_w: get(21),
        }
    }
}

/// takes shader inputs thru the vertex shader (over threads when there are enough of them) and the geometry shader
/// when one's on, making the vertices the rasterizer assembles
/// order says which input each vertex comes from when an index buffer repeats them,
/// and comes back saying which of the vertices made each one is, none for the geometry shader's,
/// which come in order
fn process_vertices<'a>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    inputs: &[[Vec4; shader::INPUT_REGISTERS]],
    order: Option<&'a [usize]>,
) -> (Vec<Vertex>, Option<&'a [usize]>) {
    let _timed = crate::timed(2);
    if log::log_enabled!(log::Level::Trace) {
        if let Some(input) = inputs.first() {
            let used_uniforms = vertex_shader.float_uniforms.iter().filter(|u| **u != shader::ZERO).count();
            log::trace!(
                "vertex shader: entry {}, {used_uniforms} non-zero uniforms, output mask 0x{:X}, \
                 first vertex inputs {:?}",
                vertex_shader.entry_point,
                registers[REG_VS_OUTPUT_MASK],
                &input[..8],
            );
        }
    }
    let map = read_output_map(registers);
    if registers[REG_GEOSTAGE_CONFIG] & 0x3 == 2 {
        // the results in draw order, which repeats vertices an index buffer names more than once
        let shaded = shade(registers, vertex_shader, inputs);
        let outputs: Box<dyn Iterator<Item = [Vec4; 16]>> = match order {
            Some(order) => Box::new(order.iter().map(|&i| shaded[i])),
            None => Box::new(shaded.iter().copied()),
        };
        let vertices = geometry_stage(registers, geometry_shader, &map, outputs);
        Spare::give(shaded);
        return (vertices, None);
    }
    // each vertex made once, by the threads that shade it
    let plan = VertexPlan::new(&map, registers[REG_VS_OUTPUT_MASK]);
    let vertices = shade_with(vertex_shader, inputs, Spare::take(inputs.len()), |outputs| plan.vertex(&outputs));
    (vertices, order)
}

/// a draw's vertices, as shader inputs or already through the shaders
#[derive(Clone, Copy)]
enum Vertices<'a> {
    Unshaded {
        vertex_shader: &'a ShaderUnit,
        geometry_shader: &'a ShaderUnit,
        inputs: &'a [[Vec4; shader::INPUT_REGISTERS]],
        /// which input each vertex is, when an index buffer repeats them
        order: Option<&'a [usize]>,
    },
    /// vertex arrays for the GPU to decode and shade
    #[cfg(feature = "vulkan")]
    Raw {
        vertex_shader: &'a ShaderUnit,
        raw: &'a hardware::RawInputs,
        /// each vertex of the draw, counted from the first of the arrays
        order: hardware::RawOrder<'a>,
    },
    Shaded(&'a [Vertex]),
    /// thru the shaders and placed on the screen by another thread, see hand_out
    Prepared(&'a Prepared),
}

impl Vertices<'_> {
    fn len(&self) -> usize {
        match self {
            Vertices::Unshaded { inputs, order, .. } => order.map_or(inputs.len(), <[usize]>::len),
            #[cfg(feature = "vulkan")]
            Vertices::Raw { order, .. } => order.len(),
            Vertices::Shaded(shaded) => shaded.len(),
            Vertices::Prepared(prepared) => prepared.order.as_ref().map_or(prepared.shaded.len(), Vec::len),
        }
    }
}

/// a draw's vertices through the shaders, then clipped, culled and placed
/// on the screen as the GPU or the software fill takes them.
pub(crate) struct Prepared {
    shaded: Vec<Vertex>,
    /// which of the shaded vertices each vertex of the draw is
    order: Option<Vec<usize>>,
    placement: Placement,
}

/// a real draw's CPU outputs before clipping, and the identities the
/// original arrays gave them. compacted order alone loses those identities.
pub(crate) struct ShadedDraw {
    shaded: Vec<Vertex>,
    order: Option<Vec<usize>>,
    indices: Vec<u8>,
    indexed: bool,
    first: u32,
    count: u32,
    short: bool,
    topology: u32,
    output: [u32; 9],
}

impl ShadedDraw {
    fn new(registers: &[u32], shaded: Vec<Vertex>, order: Option<Vec<usize>>, indices: Vec<u8>, indexed: bool) -> Self {
        let mut output = [0; 9];
        output[0] = registers[REG_SHADER_OUTPUT_TOTAL];
        output[1..8].copy_from_slice(&registers[REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END]);
        output[8] = registers[REG_VS_OUTPUT_MASK];
        Self {
            shaded, order, indices, indexed, output,
            first: if indexed { 0 } else { registers[REG_VERTEX_OFFSET] },
            count: registers[REG_VERTEX_COUNT],
            short: indexed && registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0,
            topology: registers[REG_PRIMITIVE_CONFIG],
        }
    }

    /// keeps at most one draw's spare storage when the older frame goes.
    pub(crate) fn recycle(self, scratch: &mut BlendScratch) {
        scratch.keep(self.shaded, self.order);
    }
}

/// storage reused by successive twins, and replenished from older samples.
#[derive(Default)]
pub(crate) struct BlendScratch {
    shaded: Vec<Vertex>,
    order: Vec<usize>,
}

impl BlendScratch {
    fn keep(&mut self, mut shaded: Vec<Vertex>, order: Option<Vec<usize>>) {
        if shaded.capacity() > self.shaded.capacity() {
            shaded.clear();
            self.shaded = shaded;
        }
        if let Some(mut order) = order {
            if order.capacity() > self.order.capacity() {
                order.clear();
                self.order = order;
            }
        }
    }

    pub(crate) fn recycle(&mut self, mut prepared: Prepared) {
        // taken out, Prepared's drop gives the pool nothing (Spare::give skips empty vectors)
        self.keep(std::mem::take(&mut prepared.shaded), prepared.order.take());
    }
}

/// averages homogeneous coordinates and varyings, aligning quaternion
/// signs before averaging and normalising. nothing divided by w is blended.
/// whole blends every output; otherwise colour and the textures' coordinates are the frame's own. only the clip
/// coordinates must be finite: an output that can't be averaged (one the program leaves unwritten, a quaternion of
/// a draw without light, which is all zeros, or two that cancel out) is the frame's own, as the shader would give it.
fn blend_vertices(before: &[Vertex], now: &[Vertex], whole: bool, out: &mut Vec<Vertex>) -> Option<()> {
    out.clear();
    if before.len() != now.len() {
        return None;
    }
    let average = |a: f32, b: f32| if a.is_finite() && b.is_finite() { a * 0.5 + b * 0.5 } else { b };
    let shading = |a: f32, b: f32| if whole { average(a, b) } else { b };
    for (before, now) in before.iter().zip(now) {
        if !before.clip.iter().chain(&now.clip).all(|v| v.is_finite()) {
            return None;
        }
        let quaternion = {
            let finite = before.quaternion.iter().chain(&now.quaternion).all(|v| v.is_finite());
            let dot = before.quaternion.iter().zip(now.quaternion).map(|(&a, b)| a as f64 * b as f64).sum::<f64>();
            let sign = if dot < 0.0 { -1.0 } else { 1.0 };
            let sum: [f64; 4] = std::array::from_fn(|i| sign * before.quaternion[i] as f64 + now.quaternion[i] as f64);
            let norm = sum.iter().map(|v| v * v).sum::<f64>().sqrt();
            match finite && norm.is_finite() && norm >= 1e-8 {
                // as long as the frame's own, which is what fragment lighting expects of a rotation
                true => {
                    let length = now.quaternion.iter().map(|&v| (v as f64).powi(2)).sum::<f64>().sqrt();
                    std::array::from_fn(|i| (sum[i] / norm * length) as f32)
                }
                false => now.quaternion,
            }
        };
        out.push(Vertex {
            clip: std::array::from_fn(|i| before.clip[i] * 0.5 + now.clip[i] * 0.5),
            color: std::array::from_fn(|i| shading(before.color[i], now.color[i])),
            texcoords: std::array::from_fn(|set| std::array::from_fn(|i| shading(before.texcoords[set][i], now.texcoords[set][i]))),
            quaternion,
            view: std::array::from_fn(|i| average(before.view[i], now.view[i])),
            texcoord0_w: shading(before.texcoord0_w, now.texcoord0_w),
        });
    }
    Some(())
}

/// prepares a twin without running a shader, only when both real draws
/// have compatible CPU outputs and the same original vertex identities.
pub(crate) fn blend_shaded(registers: &[u32], before: &ShadedDraw, now: &ShadedDraw, whole: bool, scratch: &mut BlendScratch) -> Option<Prepared> {
    // which check failed, counted for the benchmark line (crate::TWIN_MISMATCH)
    let failed = [
        registers[REG_GEOSTAGE_CONFIG] & 0x3 == 2,
        before.indexed != now.indexed,
        before.count != now.count,
        before.indices != now.indices,
        before.order != now.order,
        before.first != now.first || before.short != now.short,
        before.topology != now.topology,
        before.output != now.output,
        before.shaded.len() != now.shaded.len(),
    ];
    if let Some(check) = failed.iter().position(|&failed| failed) {
        crate::TWIN_MISMATCH[check].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return None;
    }
    let viewport = viewport(registers)?;
    if ![viewport.0, viewport.1, viewport.2, viewport.3].into_iter().all(f32::is_finite) {
        return None;
    }
    if blend_vertices(&before.shaded, &now.shaded, whole, &mut scratch.shaded).is_none() {
        crate::TWIN_MISMATCH[9].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return None;
    }
    let placement = place(registers, &scratch.shaded, now.order.as_deref(), viewport);
    if !placement.placed.iter().all(|v| {
        [v.x, v.y, v.z, v.inv_w, v.texcoord0_w_over_w].iter().chain(&v.color_over_w)
            .chain(v.texcoords_over_w.iter().flatten()).chain(&v.quaternion_over_w).chain(&v.view_over_w).all(|v| v.is_finite())
    }) {
        return None;
    }
    let order = now.order.as_ref().map(|order| {
        scratch.order.clear();
        scratch.order.extend_from_slice(order);
        std::mem::take(&mut scratch.order)
    });
    Some(Prepared { shaded: std::mem::take(&mut scratch.shaded), order, placement })
}

/// draws vertices whose twin placement was rebuilt from blended outputs.
pub(crate) fn draw_prepared<M: GpuMemory>(registers: &[u32], memory: &mut M, resources: &mut Resources, prepared: &Prepared) {
    rasterize(registers, memory, resources, Vertices::Prepared(prepared));
}

/// the triangles of a draw on the screen. each vertex inside the volume
/// lands once however many triangles share it, the triangles index those,
/// and what clipping makes goes after them.
struct Placement {
    placed: Vec<Screen>,
    indices: Vec<u32>,
    /// the triangles b4 clipping and culling
    triangles: usize,
    clipped_away: u32,
    culled: u32,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        Spare::give(std::mem::take(&mut self.shaded));
        if let Some(order) = self.order.take() {
            Spare::give(order);
        }
    }
}

/// a vector from Spares, given back when it is dropped.
struct Pooled<T: Spare>(Vec<T>);

impl<T: Spare> Drop for Pooled<T> {
    fn drop(&mut self) {
        Spare::give(std::mem::take(&mut self.0));
    }
}

impl Drop for Placement {
    fn drop(&mut self) {
        Spare::give(std::mem::take(&mut self.placed));
        Spare::give(std::mem::take(&mut self.indices));
    }
}

/// vectors of draws' vertex work kept for the next draws to fill once a
/// draw is done with them. a draw of thousands of vertices makes vectors of
/// hundreds of KiB, which the allocator maps for the thread that shades it
/// and unmaps on the thread that draws it, its pages faulted in zeroed each
/// time (Echoes' battle, about 90 such draws a frame).
#[derive(Default)]
struct Spares {
    vertices: Vec<Vec<Vertex>>,
    screens: Vec<Vec<Screen>>,
    words: Vec<Vec<u32>>,
    /// shader inputs and outputs, 256 bytes a vertex.
    registers: Vec<Vec<[Vec4; 16]>>,
    /// which vertex each of a draw's is.
    places: Vec<Vec<usize>>,
}

/// the most vectors of a kind kept, the largest kept, and the most bytes of a
/// kind kept, so that at most a few MiB wait here. Echoes' battle has dozens
/// of draws' vectors out at once, the workers taking them for the draws ahead
/// while the emulation thread gives back the ones it drew: with 8 kept, a
/// third of the takes found none and the big vectors given back when 8 were
/// kept went back to the system, unmapped.
const SPARES: usize = 64;
const SPARE_BYTES: usize = 1 << 20;
const SPARE_TOTAL_BYTES: usize = 8 << 20;

static SPARE: Mutex<Spares> =
    Mutex::new(Spares { vertices: Vec::new(), screens: Vec::new(), words: Vec::new(), registers: Vec::new(), places: Vec::new() });

/// the kinds of vector kept in Spares.
trait Spare: Sized {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>>;

    /// an empty vector for at least capacity items: the smallest kept that
    /// holds them, else the largest kept grown, else a new one.
    fn take(capacity: usize) -> Vec<Self> {
        let found = SPARE.lock().ok().and_then(|mut spares| {
            let kept = Self::kept(&mut spares);
            let fits = (0..kept.len()).filter(|&i| kept[i].capacity() >= capacity).min_by_key(|&i| kept[i].capacity());
            let at = fits.or_else(|| (0..kept.len()).max_by_key(|&i| kept[i].capacity()))?;
            Some(kept.swap_remove(at))
        });
        let mut vector = found.unwrap_or_default();
        vector.reserve(capacity);
        vector
    }

    /// a vector holding a copy of items.
    fn copied(items: &[Self]) -> Vec<Self>
    where
        Self: Copy,
    {
        let mut vector = Self::take(items.len());
        vector.extend_from_slice(items);
        vector
    }

    /// keeps a vector done with, emptied, unless it is too big or there are
    /// enough of its kind.
    fn give(mut vector: Vec<Self>) {
        if vector.capacity() == 0 || vector.capacity() * size_of::<Self>() > SPARE_BYTES {
            return;
        }
        vector.clear();
        if let Ok(mut spares) = SPARE.lock() {
            let kept = Self::kept(&mut spares);
            let bytes: usize = kept.iter().map(|kept| kept.capacity()).sum::<usize>() * size_of::<Self>();
            if kept.len() < SPARES && bytes + vector.capacity() * size_of::<Self>() <= SPARE_TOTAL_BYTES {
                kept.push(vector);
            }
        }
    }
}

impl Spare for Vertex {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>> {
        &mut spares.vertices
    }
}

impl Spare for Screen {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>> {
        &mut spares.screens
    }
}

impl Spare for u32 {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>> {
        &mut spares.words
    }
}

impl Spare for [Vec4; 16] {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>> {
        &mut spares.registers
    }
}

impl Spare for usize {
    fn kept(spares: &mut Spares) -> &mut Vec<Vec<Self>> {
        &mut spares.places
    }
}

/// what a draw's vertex work reads besides the vertices, as the walk ahead
/// of a command list saw it at the draw: what another thread shades with,
/// and what the real walk checks it reached the draw with.
struct Seen {
    registers: Box<[u32]>,
    vertex_shader: ShaderUnit,
    /// none while the geometry stage is off
    geometry_shader: Option<ShaderUnit>,
    fixed_attributes: [Vec4; 16],
}

/// a draw's vertex work, handed to another thread by the walk ahead of a command list, see Gpu::scout
pub struct Handed {
    seen: Arc<Seen>,
    /// memory's count of writes when the walk read the vertices
    writes: Option<u64>,
    job: Arc<Job>,
}

/// a draw's vertex work, whichever thread gets to it first does it,
/// a pool thread or the real walk when it reaches the draw b4 any did,
/// which costs less than waiting for one to start
struct Job {
    state: Mutex<Work>,
    done: Condvar,
}

enum Work {
    Waiting(Fetched),
    Running,
    /// none for a draw w/ no viewport to place it in
    Done(Option<Prepared>),
    /// taken, or not wanted anymore
    Gone,
}

impl Job {
    /// does the work, unless another thread took it, and says whether it did.
    fn run(&self, seen: &Seen) -> bool {
        let mut state = self.state.lock().unwrap();
        if !matches!(*state, Work::Waiting(_)) {
            return false;
        }
        let Work::Waiting(fetched) = std::mem::replace(&mut *state, Work::Running) else {
            unreachable!("work that was waiting")
        };
        drop(state);
        let prepared = prepare(seen, fetched);
        *self.state.lock().unwrap() = Work::Done(prepared);
        self.done.notify_all();
        true
    }
}

/// work handed to the pool and not yet run by one of its threads, which
/// take the heaviest first, then the earliest in the list.
struct Queued {
    weight: u64,
    order: u64,
    seen: Arc<Seen>,
    job: Arc<Job>,
}

impl Queued {
    fn key(&self) -> (u64, std::cmp::Reverse<u64>) {
        (self.weight, std::cmp::Reverse(self.order))
    }
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Queued {}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// the work queued, and the order the next goes in at.
static QUEUED: Mutex<(std::collections::BinaryHeap<Queued>, u64)> = Mutex::new((std::collections::BinaryHeap::new(), 0));

/// the pool's threads running queued work, at most runners().
static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// how many of the pool's threads run queued work at once: the pool's size.
fn runners() -> usize {
    rayon::current_num_threads()
}

/// on a thread of the pool: runs the work queued, the heaviest first, until
/// there is none, skipping work the real walk took or dropped. a runner
/// that goes on rather than one spawned for each piece of work: waking a
/// sleeping thread for each cost the emulation thread a futex call a draw.
fn run_queued() {
    use std::sync::atomic::Ordering;
    loop {
        loop {
            let popped = QUEUED.lock().ok().and_then(|mut queued| {
                let next = queued.0.pop()?;
                Some((next, !queued.0.is_empty()))
            });
            let Some((next, more)) = popped else { break };
            // Further runners are woken from here, so the emulation thread pays
            // for at most one wake per idle period (see `Handed::start`).
            if more && claim_runner() {
                rayon::spawn(run_queued);
            }
            next.job.run(&next.seen);
        }
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        // work queued after the queue looked empty, and before this runner
        // stopped counting, would wait for the next start otherwise
        let more = QUEUED.lock().is_ok_and(|queued| !queued.0.is_empty());
        if !more || !claim_runner() {
            return;
        }
    }
}

/// counts one more runner unless there are enough, and says whether it did.
fn claim_runner() -> bool {
    use std::sync::atomic::Ordering;
    RUNNING.try_update(Ordering::SeqCst, Ordering::SeqCst, |running| (running < runners()).then_some(running + 1)).is_ok()
}

impl Handed {
    /// the work done, here if no thread started on it yet, none when the draw has no viewport or the thread doing it died
    fn take(self) -> Option<Option<Prepared>> {
        let mut state = self.job.state.lock().unwrap();
        loop {
            match std::mem::replace(&mut *state, Work::Gone) {
                Work::Waiting(fetched) => {
                    drop(state);
                    return Some(prepare(&self.seen, fetched));
                }
                Work::Running => {
                    *state = Work::Running;
                    state = self.job.done.wait(state).unwrap();
                }
                Work::Done(prepared) => return Some(prepared),
                Work::Gone => return None,
            }
        }
    }
}

impl Drop for Handed {
    /// work no draw took is left undone
    fn drop(&mut self) {
        if let Ok(mut state) = self.job.state.lock() {
            if matches!(*state, Work::Waiting(_)) {
                *state = Work::Gone;
            }
        }
    }
}

impl Handed {
    /// did the walk ahead see this draw as it is, the same registers, shaders and fixed attributes,
    /// and memory unwritten since it read the vertices
    fn holds(
        &self,
        registers: &[u32],
        vertex_shader: &ShaderUnit,
        geometry_shader: &ShaderUnit,
        fixed_attributes: &[Vec4; 16],
        writes: Option<u64>,
    ) -> bool {
        let seen = &*self.seen;
        writes.is_some()
            && writes == self.writes
            && *seen.registers == *registers
            && same_bits(&seen.fixed_attributes, fixed_attributes)
            && seen.vertex_shader.runs_like(vertex_shader)
            && seen.geometry_shader.as_ref().is_none_or(|unit| unit.runs_like(geometry_shader))
    }
}

/// do two runs of vectors hold the same bits, NaNs included
pub(crate) fn same_bits(a: &[Vec4], b: &[Vec4]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits))
}

/// whether draws hand their vertex work to other threads, see Gpu::scout,
/// unless ZAKURO_SHADE_AHEAD is 0 or the renderer options turn it off.
#[cfg(feature = "vulkan")]
fn shading_ahead() -> bool {
    if let Some(options) = crate::backend::renderer_options() {
        return options.shade_ahead;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ZAKURO_SHADE_AHEAD").map_or(true, |value| value != "0"))
}

/// the walk ahead's half of a command list's draw
/// what draw reads of memory first (the index buffer and the vertices it names) handed w/ the state shading takes
/// to another thread, which shades, clips and places them for the real walk's draw
/// none for a draw w/ no vertices
pub(crate) fn hand_out<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    fixed_attributes: &[Vec4; 16],
    memory: &mut M,
    resources: &mut Resources,
    indexed: bool,
) -> Option<Handed> {
    let vertex_count = registers[REG_VERTEX_COUNT];
    if vertex_count < HAND_OUT_FROM || vertex_count > 0x1_0000 {
        return None;
    }
    let writes = memory.writes();
    let scratch = resources.scratch.get_or_insert_with(Box::default);
    read_indices(registers, memory, scratch, indexed);
    let plan = scratch.plans.update(registers, fixed_attributes);
    // the vertices the draw names, from the first to the last
    let short = registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0;
    let range = match (indexed, short) {
        (false, _) => {
            let first = registers[REG_VERTEX_OFFSET];
            (first, first + vertex_count - 1)
        }
        (true, true) => {
            let halves = scratch.bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32);
            halves.fold((u32::MAX, 0), |(low, high), index| (low.min(index), high.max(index)))
        }
        (true, false) => scratch.bytes.iter().fold((u32::MAX, 0), |(low, high), &index| (low.min(index as u32), high.max(index as u32))),
    };
    // the bytes the thread decodes the vertices from, or the vertices decoded here where the arrays don't sit together in memory
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    let fetched = match plan.copy(memory, attribute_base, range, vertex_count) {
        Some(arrays) => Fetched::Arrays(Box::new(Arrays {
            plan: plan.clone(),
            indices: indexed.then(|| (scratch.bytes.clone(), short)),
            first: registers[REG_VERTEX_OFFSET],
            count: vertex_count,
            low: range.0,
            arrays,
        })),
        None => {
            fetch(registers, memory, scratch, indexed);
            let fresh = Spare::take(scratch.inputs.len());
            let inputs = std::mem::replace(&mut scratch.inputs, fresh);
            Fetched::Inputs(inputs, indexed.then(|| Spare::copied(&scratch.order)))
        }
    };
    let seen = Arc::new(Seen {
        registers: registers.into(),
        vertex_shader: vertex_shader.for_draw(),
        geometry_shader: (registers[REG_GEOSTAGE_CONFIG] & 0x3 == 2).then(|| geometry_shader.for_draw()),
        fixed_attributes: *fixed_attributes,
    });
    let job = Arc::new(Job { state: Mutex::new(Work::Waiting(fetched)), done: Condvar::new() });
    Some(Handed { seen, writes, job })
}

impl Handed {
    /// about how long the work takes: its vertices, a geometry shader's
    /// several times over for the primitives it makes of them (Echoes'
    /// battle: about 980 primitives a frame making 15.9k vertices).
    fn weight(&self) -> u64 {
        let vertices = self.seen.registers[REG_VERTEX_COUNT] as u64;
        if self.seen.geometry_shader.is_some() { vertices * 8 } else { vertices }
    }

    /// hands the work to the pool's threads, as the walk ahead finds it:
    /// they start on it at once, the heaviest queued first.
    pub(crate) fn start(&self) {
        if let Ok(mut queued) = QUEUED.lock() {
            let order = queued.1;
            queued.1 += 1;
            queued.0.push(Queued { weight: self.weight(), order, seen: self.seen.clone(), job: self.job.clone() });
        }
        // Wake a runner only when none is running. A running one wakes the
        // others as it pops jobs, and one that is leaving decrements RUNNING
        // before it checks the queue, so a job pushed here is never stranded.
        if RUNNING.load(std::sync::atomic::Ordering::SeqCst) == 0 && claim_runner() {
            rayon::spawn(run_queued);
        }
    }

    /// whether a thread of the pool is doing the work now.
    fn running(&self) -> bool {
        matches!(*self.job.state.lock().unwrap(), Work::Running)
    }
}

/// while a thread of the pool still does the work of the draw the real walk
/// reached, the walk does the work of the draws after it that no thread
/// started yet, nearest first, instead of waiting: it would do most of them
/// itself on reaching them. Echoes' battle at 3x: the real walk waited on
/// about 3 draws a frame, 1 ms in all, while the pool's threads were busy a
/// quarter of the time.
pub(crate) fn help<'a>(handed: &Handed, after: impl Iterator<Item = &'a Handed>) {
    for next in after {
        if !handed.running() {
            return;
        }
        next.job.run(&next.seen);
    }
}

/// what the walk ahead read of a draw's vertices: the shader inputs of
/// each vertex it names, once each, and which one each vertex of the draw
/// is when it is indexed, or what the thread doing the work decodes them
/// from.
enum Fetched {
    Inputs(Vec<[Vec4; shader::INPUT_REGISTERS]>, Option<Vec<usize>>),
    Arrays(Box<Arrays>),
}

/// a draw's index buffer and the bytes of its arrays from the first vertex it names to the last, copied, w/ the plan that decodes them
struct Arrays {
    plan: InputPlan,
    /// the index buffer's bytes and if they're halfwords, none for a draw w/o one, which takes count vertices from first on
    indices: Option<(Vec<u8>, bool)>,
    first: u32,
    count: u32,
    /// the vertex each array's bytes start at
    low: u32,
    arrays: Vec<Vec<u8>>,
}

impl Arrays {
    /// the shader inputs as fetch makes them, on the thread doing the work
    fn decode(&self) -> (Vec<[Vec4; shader::INPUT_REGISTERS]>, Option<Vec<usize>>) {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::default();
        }
        SCRATCH.with_borrow_mut(|scratch| {
            match &self.indices {
                Some((bytes, short)) => {
                    scratch.indices.clear();
                    if *short {
                        scratch.indices.extend(bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32));
                    } else {
                        scratch.indices.extend(bytes.iter().map(|&b| b as u32));
                    }
                    scratch.unique();
                }
                None => {
                    scratch.unique.clear();
                    scratch.unique.extend((0..self.count).map(|i| self.first + i));
                }
            }
            let mut inputs = Spare::take(scratch.unique.len());
            self.plan.decode(&self.arrays, self.low, &scratch.unique, &mut inputs);
            (inputs, self.indices.is_some().then(|| Spare::copied(&scratch.order)))
        })
    }
}

/// the fewest vertices a draw needs for its work to go to another thread, fewer cost less to shade than to hand out
/// 64 and 256 timed the same in the games measured
const HAND_OUT_FROM: u32 = 64;

/// a draw's vertex work on whichever thread does it, the vertices thru the shaders, then placed on the screen
fn prepare(seen: &Seen, fetched: Fetched) -> Option<Prepared> {
    static OFF: std::sync::OnceLock<ShaderUnit> = std::sync::OnceLock::new();
    let registers = &seen.registers[..];
    let viewport = viewport(registers)?;
    let (inputs, order) = match fetched {
        Fetched::Inputs(inputs, order) => (inputs, order),
        Fetched::Arrays(arrays) => arrays.decode(),
    };
    let geometry_shader = seen.geometry_shader.as_ref().unwrap_or_else(|| OFF.get_or_init(ShaderUnit::new));
    let (shaded, kept) = process_vertices(registers, &seen.vertex_shader, geometry_shader, &inputs, order.as_deref());
    let kept = kept.is_some();
    Spare::give(inputs);
    // the geometry shader's vertices come in order
    let order = match order {
        Some(order) if !kept => {
            Spare::give(order);
            None
        }
        order => order,
    };
    let placement = place(registers, &shaded, order.as_deref(), viewport);
    Some(Prepared { shaded, order, placement })
}

/// the viewport's left, bottom, width and height, none where it has no
/// extent to draw in.
pub(crate) fn viewport(registers: &[u32]) -> Option<(f32, f32, f32, f32)> {
    // the offset is two signed 10-bit fields.
    let signed10 = |value: u32| (((value & 0x3FF) << 22) as i32 >> 22) as f32;
    let viewport_x = signed10(registers[REG_VIEWPORT_XY]);
    let viewport_y = signed10(registers[REG_VIEWPORT_XY] >> 16);
    // the viewport registers hold *half* the extent,
    // bc what the hardware actually wants is the scale factor that maps clip space (-1..1) onto the target
    let viewport_width = read_float24(registers, REG_VIEWPORT_WIDTH) * 2.0;
    let viewport_height = read_float24(registers, REG_VIEWPORT_HEIGHT) * 2.0;
    if viewport_width <= 0.0 || viewport_height <= 0.0 {
        return None;
    }
    Some((viewport_x, viewport_y, viewport_width, viewport_height))
}

/// a draw's shaded vertices assembled into triangles and placed on the screen, clipped to the volume and culled
fn place(registers: &[u32], shaded: &[Vertex], order: Option<&[usize]>, viewport: (f32, f32, f32, f32)) -> Placement {
    // GPUREG_PRIMITIVE_CONFIG bits 9 to 8, 0 = triangle list, 1 = strip, 2 = fan, 3 = whatever the geometry shader emitted, which is a list
    let topology = (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3;
    // GPUREG_FACECULLING_CONFIG, 0 keeps everything, 1 keeps triangles wound clockwise and 2 counterclockwise, seen w/ y pointing up
    let cull_mode = registers[REG_FACE_CULLING] & 0x3;
    // which of the vertices made each vertex of the draw is
    let at = |i: usize| order.map_or(i, |order| order.get(i).copied().unwrap_or(usize::MAX));
    let triangle_indices = assemble(topology, order.map_or(shaded.len(), <[usize]>::len));
    // on an upside down buffer the window's rows run from its top, and the triangles that flips cull like they would right side up
    let flip = upside_down(registers).then(|| buffer_size(registers, viewport).1 as f32);
    let to_window = |vertex: &Vertex| {
        to_screen(vertex, viewport).map(|screen| match flip {
            Some(height) => Screen { y: height - screen.y, ..screen },
            None => screen,
        })
    };

    let triangles = triangle_indices.len();
    let mut clipped_away = 0u32;
    let mut culled = 0u32;
    const OUTSIDE: u32 = u32::MAX;
    let mut placed: Vec<Screen> = Spare::take(shaded.len());
    let mut slots: Vec<u32> = Spare::take(shaded.len());
    slots.extend(shaded.iter().map(|vertex| match inside(vertex).then(|| to_window(vertex)).flatten() {
        Some(screen) => {
            placed.push(screen);
            placed.len() as u32 - 1
        }
        None => OUTSIDE,
    }));
    let mut indices: Vec<u32> = Spare::take(triangles * 3);
    let culls = |p: &Screen, q: &Screen, r: &Screen| {
        let counter_clockwise = (q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x) > 0.0;
        cull_mode != 0 && (counter_clockwise != flip.is_some()) == (cull_mode == 1)
    };
    let (mut polygon, mut spare, mut screen) = (Vec::new(), Vec::new(), Vec::new());
    for (ia, ib, ic) in triangle_indices {
        let (a, b, c) = (at(ia), at(ib), at(ic));
        if a >= slots.len() || b >= slots.len() || c >= slots.len() || a >= shaded.len() || b >= shaded.len() || c >= shaded.len() {
            continue;
        }
        let [sa, sb, sc] = [slots[a], slots[b], slots[c]];
        if sa != OUTSIDE && sb != OUTSIDE && sc != OUTSIDE {
            let (usa, usb, usc) = (sa as usize, sb as usize, sc as usize);
            if usa >= placed.len() || usb >= placed.len() || usc >= placed.len() {
                continue;
            }
            if culls(&placed[usa], &placed[usb], &placed[usc]) {
                culled += 1;
            } else {
                indices.extend([sa, sb, sc]);
            }
            continue;
        }
        clip_triangle([shaded[a], shaded[b], shaded[c]], &mut polygon, &mut spare);
        screen.clear();
        screen.extend(polygon.iter().filter_map(to_window));
        if screen.len() < 3 || screen.len() != polygon.len() {
            clipped_away += 1;
            continue;
        }
        if culls(&screen[0], &screen[1], &screen[2]) {
            culled += 1;
            continue;
        }
        let first = placed.len() as u32;
        placed.extend_from_slice(&screen);
        for i in 1..screen.len() as u32 - 1 {
            indices.extend([first, first + i, first + i + 1]);
        }
    }
    Spare::give(slots);
    Placement { placed, indices, triangles, clipped_away, culled }
}

/// is texture unit 0 projected (a texture of type 3 in bits 28 to 30 of its GPUREG_TEXUNIT0_PARAM)
/// its u and v get divided by coord set 0's w, titles cast reflections and shadows onto a surface w/ that
fn projected(registers: &[u32]) -> bool {
    (registers[TEXTURE_UNIT_BASES[0] + 2] >> 28) & 7 == 3
}

/// the window a draw is kept in, its first pixel and the one past its last, cut down to the
/// scissor's rectangle when the scissor test keeps drawing inside it. one keeping drawing
/// outside it is left alone, which a rectangle cannot hold, and no title seen uses.
fn scissored(registers: &[u32], (left, bottom): (i32, i32), (right, top): (i32, i32)) -> ((i32, i32), (i32, i32)) {
    if registers[REG_SCISSOR_MODE] & 3 != 3 {
        return ((left, bottom), (right, top));
    }
    let corner = |register: u32| ((register & 0x3FF) as i32, ((register >> 16) & 0x3FF) as i32);
    let (first, last) = (corner(registers[REG_SCISSOR_FIRST]), corner(registers[REG_SCISSOR_LAST]));
    let (left, bottom) = (left.max(first.0), bottom.max(first.1));
    // nothing at all when the rectangle misses the window
    let (right, top) = (right.min(last.0 + 1).max(left), top.min(last.1 + 1).max(bottom));
    ((left, bottom), (right, top))
}

/// whether the framebuffer is upside down, the window's rows running from
/// the top of the buffer down: bit 24 of GPUREG_FRAMEBUFFER_DIMENSIONS
/// clear. titles set it, Star Fox 64 3D clears it for some passes.
pub(super) fn upside_down(registers: &[u32]) -> bool {
    registers[REG_FRAMEBUFFER_DIMENSIONS] & (1 << 24) == 0
}

/// the buffer's real width and height, which the tile addressing uses
/// it's often padded past the viewport, and tiling at the viewport's width instead reads back as the image repeating down the screen
/// a viewport reaching past it makes it that much bigger
fn buffer_size(registers: &[u32], (x, y, width, height): (f32, f32, f32, f32)) -> (u32, u32) {
    let dimensions = registers[REG_FRAMEBUFFER_DIMENSIONS];
    let right = (x + width).round() as i32;
    let top = (y + height).round() as i32;
    ((dimensions & 0x7FF).max(right.max(1) as u32), (((dimensions >> 12) & 0x3FF) + 1).max(top.max(1) as u32))
}

/// where the GPU's vertex shader finds each varying, per semantic component of position, color, texture coords 0,
/// 1 and 2, the quaternion, the view vector and coord set 0's w
/// the output register times four plus the component, like to_vertex reads them
#[cfg(feature = "vulkan")]
pub(super) fn output_semantics(registers: &[u32]) -> [u32; 24] {
    let map = read_output_map(registers);
    let mask = registers[REG_VS_OUTPUT_MASK] & 0xFFFF;
    // the output register behind each attribute, as pack_outputs packs them
    let mut enabled = [0; shader::OUTPUT_REGISTERS];
    let mut count = 0;
    for register in (0..shader::OUTPUT_REGISTERS).filter(|r| mask == 0 || mask & (1 << r) != 0) {
        enabled[count] = register;
        count += 1;
    }
    let enabled = &enabled[..count];
    let slot = |slot: Option<(usize, usize)>| match slot {
        None => hardware::MISSING,
        Some((attribute, component)) => {
            enabled.get(attribute).map_or(hardware::ZERO, |&register| (register * 4 + component) as u32)
        }
    };
    let [t0, t1, t2] = map.texcoords;
    let slots = map
        .position
        .map(Some)
        .into_iter()
        .chain(map.color)
        .chain(t0)
        .chain(t1)
        .chain(t2)
        .chain(map.quaternion)
        .chain(map.view)
        .chain([map.texcoord0_w]);
    let mut semantics = [hardware::MISSING; 24];
    for (semantic, found) in semantics.iter_mut().zip(slots) {
        *semantic = slot(found);
    }
    semantics
}

/// the output registers that place a vertex (its position,
/// and the normal and view the lighting takes) and those of its textures' coords, one bit each
pub(crate) fn placing_outputs(registers: &[u32]) -> (u16, u16) {
    let map = read_output_map(registers);
    let mask = registers[REG_VS_OUTPUT_MASK] & 0xFFFF;
    // the output register behind an attribute, as pack_outputs packs them
    let register = |attribute: usize| (0..shader::OUTPUT_REGISTERS).filter(|r| mask == 0 || mask & (1 << r) != 0).nth(attribute);
    let outputs = |slots: &mut dyn Iterator<Item = (usize, usize)>| {
        slots.filter_map(|(attribute, _)| register(attribute)).fold(0, |outputs, register| outputs | 1 << register)
    };
    let placing = outputs(&mut map.position.into_iter().chain(map.quaternion.into_iter().flatten()).chain(map.view.into_iter().flatten()));
    let coordinates = outputs(&mut map.texcoords.into_iter().flatten().flatten());
    (placing, coordinates)
}

/// the semantics output_semantics worked out for the last draw,
/// and the registers they came from (the output map and mask), draws mostly keep those
#[cfg(feature = "vulkan")]
#[derive(Default)]
struct LastSemantics {
    read: [u32; 9],
    semantics: Option<[u32; 24]>,
}

/// whether the GPU shades a draw's vertices, as Hardware::shades_program
/// says for its program.
#[cfg(feature = "vulkan")]
fn gpu_shades(resources: &mut Resources, registers: &[u32], unit: &ShaderUnit) -> bool {
    let semantics = resources.semantics.get(registers);
    resources.hardware.as_mut().is_some_and(|hardware| hardware.shades() && hardware.shades_program(unit, semantics))
}

#[cfg(feature = "vulkan")]
impl LastSemantics {
    fn get(&mut self, registers: &[u32]) -> [u32; 24] {
        let mut read = [0; 9];
        read[0] = registers[REG_SHADER_OUTPUT_TOTAL];
        read[1..8].copy_from_slice(&registers[REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END]);
        read[8] = registers[REG_VS_OUTPUT_MASK];
        match self.semantics {
            Some(semantics) if self.read == read => semantics,
            _ => {
                let semantics = output_semantics(registers);
                *self = LastSemantics { read, semantics: Some(semantics) };
                semantics
            }
        }
    }
}

/// vertices a draw needs b4 shading them is worth splitting over threads,
/// fewer cost more in handing out than the threads save, most of all on a laptop's four cores
const PARALLEL_VERTICES: usize = 512;
/// the fewest vertices each thread takes at a time, whole batches of the shader's
const PARALLEL_CHUNK: usize = 64;

/// whether this thread is one of the pool's, whose work it can share out.
/// the emulation thread is not: what it shares out it waits for until the
/// pool's threads come to it, which at the draws they are busy shading for
/// it is later than it would have done the work itself.
fn in_pool() -> bool {
    rayon::current_thread_index().is_some()
}

fn shade(registers: &[u32], unit: &ShaderUnit, inputs: &[[Vec4; shader::INPUT_REGISTERS]]) -> Vec<[Vec4; 16]> {
    let mask = registers[REG_VS_OUTPUT_MASK];
    shade_with(unit, inputs, Spare::take(inputs.len()), |outputs| pack_outputs(&outputs, mask))
}

/// runs the vertex shader over inputs, over threads when there are enough
/// of them, and what to do with each one's outputs on the thread that made
/// them, in the inputs' order, onto the end of made.
fn shade_with<T: Send>(
    unit: &ShaderUnit,
    inputs: &[[Vec4; shader::INPUT_REGISTERS]],
    mut made: Vec<T>,
    then: impl Fn([Vec4; shader::OUTPUT_REGISTERS]) -> T + Sync,
) -> Vec<T> {
    if inputs.len() < PARALLEL_VERTICES || !in_pool() {
        let mut outputs = Spare::take(inputs.len());
        shader::run_vertices_into(unit, inputs, &mut outputs);
        made.extend(outputs.drain(..).map(then));
        Spare::give(outputs);
        return made;
    }
    // a few chunks per thread, handing out lots of small ones costs more than the threads waiting on the last
    let chunk = (inputs.len() / (rayon::current_num_threads() * 4)).next_multiple_of(8).max(PARALLEL_CHUNK);
    made.par_extend(inputs.par_chunks(chunk).flat_map_iter(|chunk| {
        let mut outputs = Vec::new();
        shader::run_vertices_into(unit, chunk, &mut outputs);
        outputs.into_iter().map(&then)
    }));
    made
}

fn geometry_stage(
    registers: &[u32],
    unit: &ShaderUnit,
    map: &OutputMap,
    vertex_outputs: impl Iterator<Item = [Vec4; 16]>,
) -> Vec<Vertex> {
    let mode = registers[REG_GS_CONFIG] & 0xFF;
    if mode == 2 {
        return fixed_geometry(registers, unit, map, vertex_outputs);
    }
    if mode != 0 {
        log::warn!("geometry shader mode {mode} is not implemented");
        return Vec::new();
    }
    let per_vertex = ((registers[REG_VS_OUTPUT_TOTAL] & 0xF) + 1) as usize;
    let per_invocation = ((registers[REG_GS_BLOCK + SHADER_INPUT_CONFIG] & 0xF) + 1) as usize;
    let output_mask = registers[REG_GS_BLOCK + SHADER_OUTPUT_MASK];

    // every invocation's inputs, then all of them thru the shader in batches
    let mut pending: Vec<Vec4> = Vec::with_capacity(16);
    let mut invocations: Vec<[Vec4; 16]> = Spare::take(vertex_outputs.size_hint().0 / per_invocation);
    for outputs in vertex_outputs {
        pending.extend_from_slice(&outputs[..per_vertex]);
        if pending.len() < per_invocation {
            continue;
        }
        invocations.push(map_inputs(registers, REG_GS_BLOCK, &pending[..per_invocation]));
        pending.clear();
    }
    // many primitives go over threads, like many vertices do, each chunk's
    // triangles made vertices where they were shaded
    let plan = VertexPlan::new(map, output_mask);
    let shade = |chunk: &[[Vec4; shader::INPUT_REGISTERS]]| -> Vec<Vertex> {
        // a quad or so a primitive, as most emit
        let mut vertices: Vec<Vertex> = Spare::take(chunk.len() * 6);
        shader::run_geometry_with(unit, chunk, |triangle| vertices.extend(triangle.iter().map(|outputs| plan.vertex(outputs))));
        vertices
    };
    let vertices: Vec<Vertex> = if invocations.len() < PARALLEL_VERTICES / 4 || !in_pool() {
        shade(&invocations)
    } else {
        invocations.par_chunks(PARALLEL_CHUNK / 4).flat_map_iter(shade).collect()
    };
    if log::log_enabled!(log::Level::Trace) {
        let used_uniforms = unit.float_uniforms.iter().filter(|u| **u != shader::ZERO).count();
        log::trace!(
            "geometry shader: entry {} com mode 0x{:X}, {per_vertex} per vertex, \
             {per_invocation} per invocation, input map 0x{:08X}, output mask 0x{:X}, \
             {used_uniforms} non-zero uniforms, bools 0x{:X}, ints {:?}, first inputs {:?}, \
             {} primitives, {} vertices",
            unit.entry_point,
            registers[REG_VS_COM_MODE],
            registers[REG_GS_BLOCK + SHADER_INPUT_MAP_LOW],
            output_mask,
            unit.bool_uniforms,
            unit.int_uniforms,
            invocations.first().map(|input| &input[..per_invocation.min(4)]),
            invocations.len(),
            vertices.len(),
        );
    }
    Spare::give(invocations);
    vertices
}

/// the fixed primitive mode: each vertex's outputs go into the geometry
/// shader's float uniforms from the one bits 16-23 name on, and the shader
/// runs, with no inputs, once every vertex count in bits 8-11 has.
/// Kid Icarus: Uprising draws with it.
fn fixed_geometry(registers: &[u32], unit: &ShaderUnit, map: &OutputMap, vertex_outputs: impl Iterator<Item = [Vec4; 16]>) -> Vec<Vertex> {
    let config = registers[REG_GS_CONFIG];
    let per_vertex = ((registers[REG_VS_OUTPUT_TOTAL] & 0xF) + 1) as usize;
    let start = (config >> 16 & 0xFF) as usize;
    let end = start + per_vertex * ((config >> 8 & 0xF) + 1) as usize;
    let plan = VertexPlan::new(map, registers[REG_GS_BLOCK + SHADER_OUTPUT_MASK]);
    let mut unit = unit.clone();
    let mut at = start;
    let mut vertices = Vec::new();
    for outputs in vertex_outputs {
        for &value in &outputs[..per_vertex] {
            if let Some(uniform) = unit.float_uniforms.get_mut(at) {
                *uniform = value;
            }
            at += 1;
        }
        if at >= end {
            at = start;
            for triangle in shader::run_geometry_many(&unit, &[[shader::ZERO; shader::INPUT_REGISTERS]]) {
                vertices.extend(triangle.iter().map(|outputs| plan.vertex(outputs)));
            }
        }
    }
    vertices
}

/// screen space vertex, w/ every varying pre divided by w so the rasterizer only has to interpolate linearly and divide once per pixel
#[derive(Clone, Copy, Debug)]
struct Screen {
    x: f32,
    y: f32,
    /// z/w, which is linear in screen space, the depth map turns it into the value the depth buffer holds
    z: f32,
    inv_w: f32,
    color_over_w: Vec4,
    texcoords_over_w: [[f32; 2]; 3],
    quaternion_over_w: Vec4,
    view_over_w: [f32; 3],
    texcoord0_w_over_w: f32,
}

fn to_screen(vertex: &Vertex, viewport: (f32, f32, f32, f32)) -> Option<Screen> {
    let (vx, vy, vw, vh) = viewport;
    let w = vertex.clip[3];
    if w.abs() < 1e-8 {
        return None;
    }
    let inv_w = 1.0 / w;
    let ndc_x = vertex.clip[0] * inv_w;
    let ndc_y = vertex.clip[1] * inv_w;

    // window coords, y points up, from the bottom of the buffer, like the PICA's viewport is defined,
    // it places vertices on a 16th of a pixel
    let snap = |c: f32| (c * 16.0).round() / 16.0;
    Some(Screen {
        x: snap(vx + (ndc_x * 0.5 + 0.5) * vw),
        y: snap(vy + (ndc_y * 0.5 + 0.5) * vh),
        z: vertex.clip[2] * inv_w,
        inv_w,
        color_over_w: vertex.color.map(|c| c * inv_w),
        texcoords_over_w: vertex.texcoords.map(|[u, v]| [u * inv_w, v * inv_w]),
        quaternion_over_w: vertex.quaternion.map(|c| c * inv_w),
        view_over_w: vertex.view.map(|c| c * inv_w),
        texcoord0_w_over_w: vertex.texcoord0_w * inv_w,
    })
}

/// signed distances to the planes of the volume the PICA draws, w positive and -w <= z <= 0, a vertex is inside when all are >= 0
const CLIP_PLANES: [fn(&Vertex) -> f32; 3] = [|v| v.clip[3] - 1e-5, |v| -v.clip[2], |v| v.clip[2] + v.clip[3]];

/// whether a vertex is inside the volume the PICA draws
fn inside(vertex: &Vertex) -> bool {
    CLIP_PLANES.iter().all(|plane| plane(vertex) >= 0.0)
}

/// a vertex w/ z on an end of the range the PICA draws when it only misses one by rounding
/// the PICA works positions out in 24 bit floats that land on 0 and -w, singles can miss them by a bit,
/// and 2D drawn on the near or far plane (like a title's video) lost triangles to it
fn held_in_range(mut vertex: Vertex) -> Vertex {
    let [_, _, z, w] = vertex.clip;
    let z_over_w = z / w;
    if z_over_w > 0.0 && z_over_w < 1e-8 {
        vertex.clip[2] = 0.0;
    } else if z_over_w < -1.0 && z_over_w > -1.00001 {
        vertex.clip[2] = -w;
    }
    vertex
}

/// clips a triangle to the volume the PICA draws,
/// into polygon, with spare as the second buffer: a draw reuses both
/// for all its triangles, an allocation for each costs more than the clipping.
fn clip_triangle(triangle: [Vertex; 3], polygon: &mut Vec<Vertex>, spare: &mut Vec<Vertex>) {
    let triangle = triangle.map(held_in_range);
    polygon.clear();
    polygon.extend_from_slice(&triangle);
    if triangle.iter().all(inside) {
        return;
    }
    for plane in CLIP_PLANES {
        spare.clear();
        for (i, current) in polygon.iter().enumerate() {
            let next = &polygon[(i + 1) % polygon.len()];
            let (d0, d1) = (plane(current), plane(next));
            if d0 >= 0.0 {
                spare.push(*current);
            }
            if (d0 >= 0.0) != (d1 >= 0.0) {
                spare.push(current.lerp(next, d0 / (d0 - d1)));
            }
        }
        std::mem::swap(polygon, spare);
        if polygon.len() < 3 {
            polygon.clear();
            return;
        }
    }
}

/// a texture that's rows of a buffer the GPU drew and still holds, the GPU copies it instead of guest memory getting the buffer back
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DrawnTexture {
    pub(crate) addr: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: ColorFormat,
}

/// texture unit 0's configuration and backing data for one draw call
struct BoundTexture {
    /// the texture decoded, row by row from the top, none when it's drawn unless it reaches past the rows drawn, its smaller sizes follow
    texels: Arc<[[u8; 4]]>,
    drawn: Option<DrawnTexture>,
    /// bilinear instead of point sampling when magnifying
    linear: bool,
    wrap_s: Wrap,
    wrap_t: Wrap,
    width: u32,
    height: u32,
    border: [f32; 4],
    /// the texture pack's picture for it, the host's GPU draws w/ it in its place once it's been read
    replacement: Option<Arc<crate::pack::Material>>,
    /// the HD movie frame drawn in its place, see movie.rs.
    movie: Option<Arc<crate::movie::Frame>>,
    /// how many sizes the texels hold, each half the last.
    levels: u32,
    lod: Lod,
}

/// how a unit goes between a texture's sizes, from GPUREG_TEXUNITi_LOD and
/// the filters in GPUREG_TEXUNITi_PARAM: the level of detail the rate the
/// coordinates change across the screen gives, plus the bias, kept between
/// the smallest and largest level the unit allows, 0 being the largest
/// size and each step up half the last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Lod {
    /// in 256ths
    bias: i16,
    min: u8,
    max: u8,
    /// bilinear instead of point sampling when minifying
    linear: bool,
    /// blends the two sizes about the level instead of taking the nearer
    between: bool,
}

impl Lod {
    /// the unit's, for a texture of levels sizes
    fn read(registers: &[u32], base: usize, levels: u32) -> Lod {
        let config = registers[base + 2];
        let lod = registers[base + 3];
        let max = ((lod >> 16) & 0xF).min(levels - 1);
        Lod {
            // 13 bits w/ the sign, 8 of them a fraction
            bias: ((lod << 19) as i32 >> 19) as i16,
            min: ((lod >> 24) & 0xF).min(max) as u8,
            max: max as u8,
            linear: config & 0x4 != 0,
            between: config & (1 << 24) != 0,
        }
    }
}

/// how many sizes a unit's texture has, as many as the largest level of detail GPUREG_TEXUNITi_LOD allows,
/// each half the last, down to 8 texels a side (the tiles' size)
fn level_count(registers: &[u32], base: usize, width: u32, height: u32) -> u32 {
    let largest = (registers[base + 3] >> 16) & 0xF;
    1 + largest.min(width.trailing_zeros().min(height.trailing_zeros()).saturating_sub(3))
}

/// one of a texture's sizes, its width and height, and where it starts in the texture's bytes and in its texels
#[derive(Clone, Copy, Debug)]
struct Level {
    width: u32,
    height: u32,
    bytes: usize,
    texels: usize,
}

/// a texture's sizes, biggest first, one after another in memory like in the decoded texels
fn texture_levels(format: TextureFormat, width: u32, height: u32, levels: u32) -> impl Iterator<Item = Level> {
    let bits = format.bits_per_pixel() as u64;
    (0..levels).scan((0, 0), move |(bytes, texels), level| {
        let (width, height) = (width >> level, height >> level);
        let found = Level { width, height, bytes: *bytes, texels: *texels };
        *bytes += (width as u64 * height as u64 * bits).div_ceil(8) as usize;
        *texels += (width * height) as usize;
        Some(found)
    })
}

/// how many bytes a texture's sizes take in memory
fn texture_bytes(format: TextureFormat, width: u32, height: u32, levels: u32) -> usize {
    let bits = format.bits_per_pixel() as u64;
    texture_levels(format, width, height, levels)
        .last()
        .map_or(0, |last| last.bytes + (last.width as u64 * last.height as u64 * bits).div_ceil(8) as usize)
}

/// what a draw does for frame interpolation, see crate::interpolation
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Pass {
    /// the title's draw, which also goes into the twins of the buffers it draws into or reads, where they have any
    #[default]
    Real,
    /// the title's draw, followed by a draw of its own in between, its buffers get twins b4 it
    Twinned,
    /// the draw in between, into the twins alone
    Twin,
}

/// what draws keep from one to the next
#[derive(Default)]
pub struct Resources {
    pub textures: TextureCache,
    pub light_tables: Tables,
    pub proctex_tables: crate::proctex::Tables,
    pub fog_table: crate::fog::Table,
    /// boxed, a draw takes it for itself and puts it back, that moved a KB each way
    scratch: Option<Box<Scratch>>,
    /// the bytes of the last memory fill, the next one's buffer
    pub(crate) fill: Vec<u8>,
    /// the words of the last command list, the next one's buffer
    pub(crate) words: Vec<u32>,
    /// the last draw's triangles as the GPU takes them, the next one's
    /// buffer
    triangles: Vec<u32>,
    /// the last draw's texture environment and lighting, the next one mostly keeps them
    tex_env: crate::tev::LastTexEnv,
    lighting: crate::lighting::LastLighting,
    /// where the last draw's varyings were in the output registers
    #[cfg(feature = "vulkan")]
    semantics: LastSemantics,
    /// the host GPU, when draws go to it instead of the software path
    #[cfg(feature = "vulkan")]
    pub(crate) hardware: Option<host_gpu::HostGpu>,
}

impl Resources {
    /// do draws hand their vertex work to other threads (see Gpu::scout), on the host's GPU while the CPU shades
    pub(crate) fn hands_out(&self) -> bool {
        #[cfg(feature = "vulkan")]
        return shading_ahead() && self.hardware.as_ref().is_some_and(|hardware| !hardware.shades());
        #[cfg(not(feature = "vulkan"))]
        false
    }

    /// drops the textures decoded, what the last draws left to the next and what the host's GPU drew,
    /// memory having been put back like a save state had it
    pub(crate) fn forget(&mut self) {
        self.textures.forget();
        self.tex_env = Default::default();
        self.lighting = Default::default();
        #[cfg(feature = "vulkan")]
        {
            self.semantics = Default::default();
            if let Some(hardware) = self.hardware.as_mut() {
                hardware.forget();
            }
        }
    }

    /// whether the next draws go into the bottom screen's buffer, see Gpu::prepare_bottom_draw.
    pub(crate) fn set_bottom_draw(&mut self, bottom: bool) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.hardware.as_mut() {
            hardware.set_bottom_draw(bottom);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = bottom;
    }

    /// what the next draws do for frame interpolation.
    pub(crate) fn set_pass(&mut self, pass: Pass) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.hardware.as_mut() {
            hardware.set_pass(pass);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = pass;
    }

    /// do draws go into twins, frame interpolation drawing the in between pictures
    pub(crate) fn twins(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.hardware.as_ref() {
            return hardware.twins();
        }
        false
    }
}

/// the buffers a draw fills, kept from one draw to the next
/// allocating them per draw costs more than filling them, way more on Windows,
/// which hands a big block out fresh from the system every time,
/// its pages faulting in again as they're first written
#[derive(Default)]
struct Scratch {
    bytes: Vec<u8>,
    indices: Vec<u32>,
    /// for each vertex index, the stamp of the last draw that named it and its place among that draw's vertices
    /// a draw stamps the entries it uses instead of clearing a table as long as its largest index
    stamps: Vec<u32>,
    places: Vec<u32>,
    stamp: u32,
    unique: Vec<u32>,
    order: Vec<usize>,
    inputs: Vec<[Vec4; shader::INPUT_REGISTERS]>,
    plans: Plans,
    /// the arrays a draw hands the GPU to decode
    #[cfg(feature = "vulkan")]
    raw: hardware::RawInputs,
}

impl Scratch {
    /// the vertices the indices name, each once, in the order they first come, and each index's place among them
    fn unique(&mut self) {
        let last = self.indices.iter().copied().max().unwrap_or(0) as usize;
        if self.stamps.len() <= last {
            self.stamps.resize(last + 1, 0);
            self.places.resize(last + 1, 0);
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            // the stamps came around, none of the old ones may match
            self.stamps.fill(0);
            self.stamp = 1;
        }
        self.unique.clear();
        self.order.clear();
        for &index in &self.indices {
            let i = index as usize;
            if self.stamps[i] != self.stamp {
                self.stamps[i] = self.stamp;
                self.places[i] = self.unique.len() as u32;
                self.unique.push(index);
            }
            self.order.push(self.places[i] as usize);
        }
    }
}

/// textures decoded to RGBA, kept across draws as long as the bytes they came from stay the same
/// decoding a texel for every sample (four of them when filtering) costs way more than looking one up
#[derive(Default)]
pub struct TextureCache {
    /// by addr, format and size, hashed by a multiply instead of SipHash, since each draw looks its textures up
    entries: zakuro_common::hash::IntMap<TextureKey, Decoded>,
    texels: usize,
    /// counts command lists
    /// nothing but drawing changes memory while one runs, so a texture checked during it isn't checked again unless a draw writes over it
    list: u64,
    /// where this list's draws wrote, as addr and length,
    /// each w/ how many writes the list had made when it was last written, and how many it made
    /// titles draw into a few buffers in turn, which stay a few entries instead of one per draw to look thru
    written: Vec<(u32, u32, usize)>,
    writes: usize,
    /// the texture pack whose pictures replace textures, and where a texture is laid out to hash it like Citra did
    pack: Option<Arc<crate::pack::Pack>>,
    rows: Vec<u8>,
    /// fast_texture_decode, read on the first decode.
    fast: Option<bool>,
    /// async_pack_lookup, read on the first decode.
    threaded_lookup: Option<bool>,
    /// textures the walk ahead of this command list read and handed to the
    /// pool to decode, which a draw takes when memory still holds what was
    /// read, see prefetch_textures.
    prefetched: zakuro_common::hash::IntMap<TextureKey, Prefetched>,
}

/// addr, format, width, height and how many sizes
type TextureKey = (u32, TextureFormat, u32, u32, u32);

/// a texture's texels, and the texture pack's picture replacing it
type Found = (Arc<[[u8; 4]]>, Option<Arc<crate::pack::Material>>);

struct Decoded {
    /// the hash of the bytes it was decoded from, plus the bytes, so a change only decodes again the tiles it touched
    hash: u64,
    bytes: Vec<u8>,
    texels: Arc<[[u8; 4]]>,
    /// the list it was last checked in, and how many writes that list had made by then
    checked: (u64, usize),
    replacement: Lookup,
    /// what memory gave when the bytes were last read, which tells while
    /// nothing wrote them since, see GpuMemory::watch.
    watch: Option<u64>,
}

/// the pack's picture for a texture, set once its lookup has run.
type Lookup = Arc<std::sync::OnceLock<Option<Arc<crate::pack::Material>>>>;
fn found(lookup: &Lookup) -> Option<Arc<crate::pack::Material>> {
    lookup.get().cloned().flatten()
}

/// how many texels the cache holds before it starts over, 256 MiB of them.
const CACHED_TEXELS: usize = 64 * 1024 * 1024;

impl TextureCache {
    /// replaces textures w/ the pack's pictures from now on, or w/ none
    pub fn set_pack(&mut self, pack: Option<Arc<crate::pack::Pack>>) {
        self.pack = pack;
        self.entries.clear();
        self.texels = 0;
    }

    /// drops every texture, memory having been put back like a save state had it
    pub fn forget(&mut self) {
        self.entries.clear();
        self.texels = 0;
    }

    /// a new command list starts, and memory may have changed since the last
    pub fn begin_list(&mut self) {
        self.list += 1;
        self.written.clear();
        self.writes = 0;
    }

    /// a draw writes to size bytes at addr
    fn wrote(&mut self, addr: u32, size: u32) {
        self.writes += 1;
        match self.written.iter_mut().find(|(start, length, _)| (*start, *length) == (addr, size)) {
            Some(entry) => entry.2 = self.writes,
            None => self.written.push((addr, size, self.writes)),
        }
    }

    /// the texture, when it was checked during this list and nothing drew over it since
    fn checked(&self, key: TextureKey, size: u32) -> Option<Found> {
        let decoded = self.entries.get(&key)?;
        let (list, writes) = decoded.checked;
        let addr = key.0;
        let overwritten = self
            .written
            .iter()
            .any(|&(start, length, at)| at > writes && start < addr.saturating_add(size) && addr < start.saturating_add(length));
        (list == self.list && !overwritten).then(|| (decoded.texels.clone(), found(&decoded.replacement)))
    }

    /// the texture, when memory had nothing written over it since its bytes were last read, which then counts as checked in this list too
    fn unchanged<M: GpuMemory>(&mut self, key: TextureKey, size: u32, memory: &mut M) -> Option<Found> {
        let decoded = self.entries.get_mut(&key)?;
        let watch = decoded.watch?;
        if !memory.unchanged(key.0, size, watch) {
            return None;
        }
        decoded.checked = (self.list, self.writes);
        Some((decoded.texels.clone(), found(&decoded.replacement)))
    }

    /// has memory watch the bytes the texture was just read from
    fn watch<M: GpuMemory>(&mut self, key: TextureKey, size: u32, memory: &mut M) {
        if let Some(decoded) = self.entries.get_mut(&key) {
            decoded.watch = memory.watch(key.0, size);
        }
    }

    fn decoded(&mut self, key: TextureKey, data: &[u8]) -> Found {
        let _timed = crate::timed(1);
        let (_, format, width, height, levels) = key;
        let hash = fingerprint(data);
        let checked = (self.list, self.writes);
        let threaded = *self.threaded_lookup.get_or_insert_with(|| crate::backend::renderer_options().is_none_or(|options| options.async_pack_lookup));
        if let Some(decoded) = self.entries.get_mut(&key) {
            if decoded.hash != hash && decoded.bytes.len() == data.len() && width % 8 == 0 && height % 8 == 0 {
                // a title changing a few sprites of an atlas rewrites a handful of its 8x8 tiles,
                // only those get decoded again, into a copy, since the old texels may still be uploading
                let mut copy: Arc<[[u8; 4]]> = Arc::from(&decoded.texels[..]);
                let texels = Arc::get_mut(&mut copy).expect("a copy no one else holds");
                let tile = 64 * format.bits_per_pixel() as usize / 8;
                for level in texture_levels(format, width, height, levels) {
                    let span = level.bytes..level.bytes + (level.width * level.height) as usize * tile / 64;
                    let (old, new) = (&decoded.bytes[span.clone()], &data[span]);
                    let tiles = old.chunks(tile).zip(new.chunks(tile)).enumerate();
                    for (index, (_, bytes)) in tiles.filter(|(_, (old, new))| old != new) {
                        let columns = level.width / 8;
                        let (tile_x, tile_y) = (index as u32 % columns * 8, index as u32 / columns * 8);
                        // a tile is stored as a texture of its own 8x8 texels
                        let whole = bytes.len() == tile;
                        let same = (self.fast == Some(true) && whole).then(|| crate::texture::decode_texture(bytes, format, 8, 8)).flatten();
                        if let Some(same) = same {
                            for (row, line) in same.chunks_exact(8).enumerate() {
                                let start = level.texels + (tile_y as usize + row) * level.width as usize + tile_x as usize;
                                texels[start..start + 8].copy_from_slice(line);
                            }
                            continue;
                        }
                        for y in tile_y..tile_y + 8 {
                            for x in tile_x..tile_x + 8 {
                                texels[level.texels + (y * level.width + x) as usize] =
                                    crate::texture::sample_texel(new, format, level.width, x, y);
                            }
                        }
                    }
                }
                decoded.bytes.copy_from_slice(data);
                decoded.texels = copy;
                decoded.hash = hash;
                decoded.replacement = lookup(&self.pack, threaded, &mut self.rows, data, &decoded.texels, key);
            }
            if decoded.hash == hash {
                decoded.checked = checked;
                return (decoded.texels.clone(), found(&decoded.replacement));
            }
        }
        let texels = decode_whole(data, key, self.fast());
        self.insert(key, hash, data.to_vec(), texels)
    }

    /// fast_texture_decode, read once.
    fn fast(&mut self) -> bool {
        *self.fast.get_or_insert_with(|| crate::backend::renderer_options().is_none_or(|options| options.fast_texture_decode))
    }

    /// keeps a texture decoded whole from bytes of the hash given, as
    /// checked in this list, and looks it up in the pack.
    fn insert(&mut self, key: TextureKey, hash: u64, bytes: Vec<u8>, texels: Arc<[[u8; 4]]>) -> Found {
        let threaded = *self.threaded_lookup.get_or_insert_with(|| crate::backend::renderer_options().is_none_or(|options| options.async_pack_lookup));
        let count = texels.len();
        if self.texels + count > CACHED_TEXELS {
            self.entries.clear();
            self.texels = 0;
        }
        let replacement = lookup(&self.pack, threaded, &mut self.rows, &bytes, &texels, key);
        let checked = (self.list, self.writes);
        let decoded = Decoded { hash, bytes, texels: texels.clone(), checked, replacement: replacement.clone(), watch: None };
        let replacement = found(&replacement);
        if let Some(old) = self.entries.insert(key, decoded) {
            self.texels -= old.texels.len();
        }
        self.texels += count;
        (texels, replacement)
    }

    /// the texture the walk ahead read and the pool decoded, when memory
    /// still holds the bytes it read; waits for the pool's thread if one
    /// is on it, or decodes it here if none started. none when nothing was
    /// read ahead for it, or memory was written since.
    fn take_prefetched<M: GpuMemory>(&mut self, key: TextureKey, size: u32, memory: &mut M) -> Option<Found> {
        let prefetched = self.prefetched.remove(&key)?;
        if !memory.unchanged(key.0, size, prefetched.watch) {
            count(&crate::TEXTURES_AHEAD[2]);
            return None;
        }
        let (hash, bytes, texels) = {
            let _timed = crate::timed(1);
            prefetched.job.take()?
        };
        count(&crate::TEXTURES_AHEAD[1]);
        Some(self.insert(key, hash, bytes, texels))
    }

    /// lets go of what was read ahead for a command list and not drawn.
    pub fn drop_prefetched(&mut self) {
        self.prefetched.clear();
    }
}

fn count(counter: &std::sync::atomic::AtomicU32) {
    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// a texture's bytes decoded to RGBA, every size, the way a draw and the
/// pool's threads both do it: each size on its own, those not made of 8x8
/// tiles texel by texel.
fn decode_whole(data: &[u8], key: TextureKey, fast: bool) -> Arc<[[u8; 4]]> {
    let (_, format, width, height, levels) = key;
    let mut texels: Vec<[u8; 4]> = Vec::new();
    for level in texture_levels(format, width, height, levels) {
        let data = &data[level.bytes..];
        let blocks = if fast && matches!(format, TextureFormat::Etc1 | TextureFormat::Etc1A4) {
            crate::texture::decode_etc1_texture(data, format, level.width, level.height)
        } else if fast {
            crate::texture::decode_texture(data, format, level.width, level.height)
        } else {
            None
        };
        match blocks {
            Some(blocks) => texels.extend_from_slice(&blocks),
            None => texels.extend(
                (0..level.height)
                    .flat_map(|y| (0..level.width).map(move |x| (x, y)))
                    .map(|(x, y)| crate::texture::sample_texel(data, format, level.width, x, y)),
            ),
        }
    }
    texels.into()
}

/// a texture read ahead of its draw: what memory gave at the read, see
/// GpuMemory::watch, and its decode.
struct Prefetched {
    watch: u64,
    job: Arc<TextureJob>,
}

/// a texture's decode, which whichever thread gets to it first does: a
/// thread of the pool, or the draw when it comes before any did.
struct TextureJob {
    state: Mutex<TextureWork>,
    done: Condvar,
}

enum TextureWork {
    /// the bytes, the texture, and fast_texture_decode.
    Waiting(Vec<u8>, TextureKey, bool),
    Running,
    /// the bytes' hash, the bytes and the texels.
    Done(u64, Vec<u8>, Arc<[[u8; 4]]>),
    /// taken, or not wanted any more.
    Gone,
}

impl TextureJob {
    fn decode(bytes: Vec<u8>, key: TextureKey, fast: bool) -> (u64, Vec<u8>, Arc<[[u8; 4]]>) {
        let texels = decode_whole(&bytes, key, fast);
        (fingerprint(&bytes), bytes, texels)
    }

    /// on a thread of the pool: decodes, unless the draw took it first.
    fn run(&self) {
        let mut state = self.state.lock().unwrap();
        let (bytes, key, fast) = match std::mem::replace(&mut *state, TextureWork::Running) {
            TextureWork::Waiting(bytes, key, fast) => (bytes, key, fast),
            // taken by the draw, or not wanted
            other => {
                *state = other;
                return;
            }
        };
        drop(state);
        let (hash, bytes, texels) = TextureJob::decode(bytes, key, fast);
        *self.state.lock().unwrap() = TextureWork::Done(hash, bytes, texels);
        self.done.notify_all();
    }

    /// the decode, here if no thread started on it, else once the thread
    /// doing it finishes. none when the thread doing it died.
    fn take(&self) -> Option<(u64, Vec<u8>, Arc<[[u8; 4]]>)> {
        let mut state = self.state.lock().unwrap();
        loop {
            match std::mem::replace(&mut *state, TextureWork::Gone) {
                TextureWork::Waiting(bytes, key, fast) => {
                    drop(state);
                    return Some(TextureJob::decode(bytes, key, fast));
                }
                TextureWork::Running => {
                    *state = TextureWork::Running;
                    count(&crate::TEXTURES_AHEAD[3]);
                    state = self.done.wait(state).unwrap();
                }
                TextureWork::Done(hash, bytes, texels) => return Some((hash, bytes, texels)),
                TextureWork::Gone => return None,
            }
        }
    }
}

impl Drop for Prefetched {
    /// a decode no draw took is left undone.
    fn drop(&mut self) {
        if let Ok(mut state) = self.job.state.lock() {
            if matches!(*state, TextureWork::Waiting(..)) {
                *state = TextureWork::Gone;
            }
        }
    }
}

/// whether the walk ahead of a command list reads textures and has the
/// pool decode them, see prefetch_textures, unless ZAKURO_TEXTURES_AHEAD is 0.
fn textures_ahead() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ZAKURO_TEXTURES_AHEAD").map_or(true, |value| value != "0"))
}

/// the walk ahead of a command list's half of bind_texture: reads each
/// texture a draw's units use that the cache has nothing at, and hands it
/// to the pool to decode, so the draw finds it decoded. Only formats a
/// color buffer cannot have: one the GPU drew into is the GPU's to copy
/// and may be written back from it before the draw (see raster::draw),
/// which a read this early would not see. memory's watch tells the draw
/// whether anything wrote the bytes since, a draw before it in the list
/// among them.
pub(crate) fn prefetch_textures<M: GpuMemory>(registers: &[u32], memory: &mut M, cache: &mut TextureCache) {
    if !textures_ahead() {
        return;
    }
    for unit in 0..3 {
        if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
            continue;
        }
        let Some((addr, format, width, height)) = unit_texture(registers, memory, unit) else { continue };
        if drawable(format) {
            continue;
        }
        let levels = level_count(registers, TEXTURE_UNIT_BASES[unit], width, height);
        let size = texture_bytes(format, width, height, levels);
        let key = (addr, format, width, height, levels);
        if cache.entries.contains_key(&key) || cache.prefetched.contains_key(&key) {
            continue;
        }
        let Some(watch) = memory.watch(addr, size as u32) else { continue };
        let bytes = match memory.slice(addr, size) {
            Some(data) => data.to_vec(),
            None => {
                let mut data = vec![0u8; size];
                memory.read(addr, &mut data);
                data
            }
        };
        let job = Arc::new(TextureJob { state: Mutex::new(TextureWork::Waiting(bytes, key, cache.fast())), done: Condvar::new() });
        let running = job.clone();
        rayon::spawn(move || running.run());
        count(&crate::TEXTURES_AHEAD[0]);
        cache.prefetched.insert(key, Prefetched { watch, job });
    }
}

/// whether a color buffer can have the format, and a texture of it may be
/// one the GPU drew, see drawn_texture.
fn drawable(format: TextureFormat) -> bool {
    matches!(format, TextureFormat::Rgba8 | TextureFormat::Rgb8 | TextureFormat::Rgba5551 | TextureFormat::Rgb565 | TextureFormat::Rgba4)
}

/// looks a texture up in the pack, on the lookup thread when threaded (the
/// picture shows a frame or so later; it is read in the background anyway),
/// else at once. recording a dump stays here, in draw order.
fn lookup(pack: &Option<Arc<crate::pack::Pack>>, threaded: bool, rows: &mut Vec<u8>, data: &[u8], texels: &Arc<[[u8; 4]]>, key: TextureKey) -> Lookup {
    let result: Lookup = Arc::default();
    match pack {
        Some(pack) if threaded && !crate::pack::recording() => {
            let (pack, set, data, texels) = (pack.clone(), result.clone(), data.to_vec(), texels.clone());
            crate::pack::look_up(move || {
                let _ = set.set(picture_for(Some(&pack), &data, &texels, key, &mut Vec::new()));
            });
        }
        _ => {
            let _timed = crate::timed(6);
            let _ = result.set(picture_for(pack.as_deref(), data, texels, key, rows));
        }
    }
    result
}

/// the pack's picture for a texture of these bytes, whenever they change
fn picture_for(
    pack: Option<&crate::pack::Pack>,
    data: &[u8],
    texels: &[[u8; 4]],
    key: TextureKey,
    rows: &mut Vec<u8>,
) -> Option<Arc<crate::pack::Material>> {
    // packs know textures by their largest size alone
    let (_, format, width, height, _) = key;
    let (data, texels) = (&data[..texture_bytes(format, width, height, 1)], &texels[..(width * height) as usize]);
    if crate::pack::recording() {
        crate::pack::record(data, texels, format, width, height);
    }
    pack?.find(data, format, width, height, rows)
}

/// a quick hash of a texture's bytes, to notice when they change, four running hashes side by side so the CPU works on them at once
fn fingerprint(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517C_C1B7_2722_0A95;
    let step = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(K);
    let mut lanes = [bytes.len() as u64, 1, 2, 3];
    let (blocks, rest) = bytes.as_chunks::<32>();
    for block in blocks {
        for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = step(*lane, u64::from_le_bytes(*word));
        }
    }
    let hash = lanes.into_iter().fold(0, step);
    rest.iter().fold(hash, |hash, &byte| step(hash, byte as u64))
}

/// how a texture coordinate outside 0..1 is brought back inside
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Wrap {
    ClampToEdge,
    /// outside the texture, the unit's border color
    ClampToBorder,
    Repeat,
    MirroredRepeat,
}

impl Wrap {
    fn from_raw(value: u32) -> Wrap {
        // three bits, only the low two are documented, the upper four encodings act like these, as Citra found
        match value & 0x7 {
            0 | 4 => Wrap::ClampToEdge,
            1 | 5 => Wrap::ClampToBorder,
            3 => Wrap::MirroredRepeat,
            _ => Wrap::Repeat,
        }
    }

    /// maps an integer texel coordinate into 0..size
    fn apply(self, coordinate: i32, size: u32) -> u32 {
        let size = size as i32;
        let wrapped = match self {
            Wrap::ClampToEdge | Wrap::ClampToBorder => coordinate.clamp(0, size - 1),
            Wrap::Repeat => coordinate.rem_euclid(size),
            Wrap::MirroredRepeat => {
                let period = coordinate.rem_euclid(size * 2);
                if period < size {
                    period
                } else {
                    size * 2 - 1 - period
                }
            }
        };
        wrapped as u32
    }
}

impl BoundTexture {
    /// a texel of one of the sizes, 0 the biggest
    fn texel(&self, level: u32, x: i32, y: i32) -> [f32; 4] {
        let (width, height) = (self.width >> level, self.height >> level);
        let outside = |wrap: Wrap, coordinate: i32, size: u32| {
            wrap == Wrap::ClampToBorder && !(0..size as i32).contains(&coordinate)
        };
        if outside(self.wrap_s, x, width) || outside(self.wrap_t, y, height) {
            return self.border;
        }
        let x = self.wrap_s.apply(x, width);
        let y = self.wrap_t.apply(y, height);
        let start: u32 = (0..level).map(|level| (self.width >> level) * (self.height >> level)).sum();
        self.texels[(start + y * width + x) as usize].map(|c| c as f32 / 255.0)
    }

    /// samples at (u, v), magnifying like the unit is set up
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        self.sample_level(0, u, v, self.linear)
    }

    /// samples at (u, v) where the coords change by about 2^level texels from one pixel to the next,
    /// like Vulkan picks and filters the sizes, see Lod
    fn sample_at(&self, u: f32, v: f32, level: f32) -> [f32; 4] {
        let lod = self.lod;
        let level = (level + lod.bias as f32 / 256.0).clamp(lod.min as f32, lod.max as f32);
        // magnified, or no rate to tell
        if !(level > 0.0) {
            return self.sample(u, v);
        }
        if !lod.between {
            // the nearer size, the bigger one halfway
            let nearest = ((level + 0.5).ceil() - 1.0) as u32;
            return self.sample_level(nearest, u, v, lod.linear);
        }
        let larger = level.floor() as u32;
        let smaller = (larger + 1).min(lod.max as u32);
        let blend = level - larger as f32;
        let (a, b) = (self.sample_level(larger, u, v, lod.linear), self.sample_level(smaller, u, v, lod.linear));
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * blend)
    }

    /// samples one of the sizes at (u, v), filtering it or not
    fn sample_level(&self, level: u32, u: f32, v: f32, linear: bool) -> [f32; 4] {
        // PICA texture coords have v=0 at the bottom row
        let fx = u * (self.width >> level) as f32;
        let fy = (1.0 - v) * (self.height >> level) as f32;

        if !linear {
            // the PICA rounds v down to a texel counted from the bottom and
            // flips that: on a texel's edge flipping first would round into the
            // texel above. Etrian Odyssey V's map overlay samples its icon
            // atlas at v = 1 for nothing, the transparent bottom row.
            let rows = (self.height >> level) as i32;
            let y = rows - 1 - (v * rows as f32).floor() as i32;
            return self.texel(level, fx.floor() as i32, y);
        }

        // texel centers sit at half integer positions
        let fx = fx - 0.5;
        let fy = fy - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let (x0, y0) = (x0 as i32, y0 as i32);

        let a = self.texel(level, x0, y0);
        let b = self.texel(level, x0 + 1, y0);
        let c = self.texel(level, x0, y0 + 1);
        let d = self.texel(level, x0 + 1, y0 + 1);
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bottom = c[i] + (d[i] - c[i]) * tx;
            top + (bottom - top) * ty
        })
    }
}

/// first register of each texture unit's block
const TEXTURE_UNIT_BASES: [usize; 3] = [0x081, 0x091, 0x099];

/// what a unit that's on but points at no texture samples, transparent black
/// the PICA gives the last color it fetched there, which drawing can't follow, and transparent comes closest
/// Pokémon X and Y draw the male player's cheeks w/ no texture, squares an alpha test drops instead of showing them black
fn empty_texture() -> BoundTexture {
    static TEXELS: std::sync::OnceLock<Arc<[[u8; 4]]>> = std::sync::OnceLock::new();
    BoundTexture {
        texels: TEXELS.get_or_init(|| Arc::from([[0u8; 4]].as_slice())).clone(),
        drawn: None,
        linear: false,
        wrap_s: Wrap::Repeat,
        wrap_t: Wrap::Repeat,
        width: 1,
        height: 1,
        border: [0.0; 4],
        replacement: None,
        movie: None,
        levels: 1,
        lod: Lod::default(),
    }
}

/// the texture a unit reads, at its address in memory, with its format,
/// width and height: none when it has no size or points at nothing.
fn unit_texture<M: GpuMemory>(registers: &[u32], memory: &M, unit: usize) -> Option<(u32, TextureFormat, u32, u32)> {
    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let (height, width) = (dimensions & 0x7FF, (dimensions >> 16) & 0x7FF);
    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = TextureFormat::from_raw(registers[format_register]);
    let address = loc_register(registers, base + 4);
    (width != 0 && height != 0 && address != 0).then(|| (memory.translate(address), format, width, height))
}

/// reads the configuration of one texture unit and copies its image out of
/// guest memory, or None when the unit is disabled or unusable.
fn bind_texture<M: GpuMemory>(
    registers: &[u32],
    memory: &mut M,
    cache: &mut TextureCache,
    unit: usize,
    drawn: Option<DrawnTexture>,
    past: bool,
) -> Option<BoundTexture> {
    // one bit per unit in GPUREG_TEXUNIT_CONFIG
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }

    let base = TEXTURE_UNIT_BASES[unit];
    let Some((addr, format, width, height)) = unit_texture(registers, memory, unit) else {
        return Some(empty_texture());
    };
    let address = loc_register(registers, base + 4);
    log::trace!("texture unit {unit}: 0x{address:08X} -> 0x{addr:08X}, {width}x{height} {format:?}");
    // a buffer drawn into has the one size
    let levels = if drawn.is_some() { 1 } else { level_count(registers, base, width, height) };
    let size = texture_bytes(format, width, height, levels);

    let key = (addr, format, width, height, levels);
    let (texels, replacement) = match (drawn, cache.checked(key, size as u32)) {
        (Some(_), _) if !past => (Arc::default(), None),
        (_, Some(found)) => found,
        (_, None) => match cache.unchanged(key, size as u32, memory) {
            Some(found) => found,
            None => {
                let found = match cache.take_prefetched(key, size as u32, memory) {
                    Some(found) => found,
                    None => match memory.slice(addr, size) {
                        Some(data) => cache.decoded(key, data),
                        None => {
                            let mut data = vec![0u8; size];
                            memory.read(addr, &mut data);
                            cache.decoded(key, &data)
                        }
                    },
                };
                cache.watch(key, size as u32, memory);
                found
            }
        },
    };

    // a movie frame the game converted through y2r, drawn from the player's
    // HD movies instead when they have the frame
    let movie = match (drawn, format) {
        (None, crate::texture::TextureFormat::Rgb8) => crate::movie::frame_for(&texels, width, height),
        _ => None,
    };
    // filter mode in bit 1 (magnification) and 2 (minification), the wrap
    // modes for T and S in bits 8-10 and 12-14.
    let config = registers[base + 2];
    Some(BoundTexture {
        texels,
        drawn,
        linear: config & 0x2 != 0,
        wrap_t: Wrap::from_raw(config >> 8),
        wrap_s: Wrap::from_raw(config >> 12),
        width,
        height,
        // the border color register comes first in each unit's block, RGBA8
        border: registers[base].to_le_bytes().map(|c| c as f32 / 255.0),
        // a buffer drawn into is the GPU's, not a pack's picture
        replacement: replacement.filter(|_| drawn.is_none()),
        movie,
        levels,
        lod: Lod::read(registers, base, levels),
    })
}

/// a texture unit's texture as rows of a color buffer, when it's on and in a format a color buffer has
#[cfg(feature = "vulkan")]
fn drawn_texture<M: GpuMemory>(registers: &[u32], memory: &M, unit: usize) -> Option<DrawnTexture> {
    use crate::texture::TextureFormat;
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }
    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let (height, width) = (dimensions & 0x7FF, (dimensions >> 16) & 0x7FF);
    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = match TextureFormat::from_raw(registers[format_register]) {
        TextureFormat::Rgba8 => ColorFormat::Rgba8,
        TextureFormat::Rgb8 => ColorFormat::Rgb8,
        TextureFormat::Rgba5551 => ColorFormat::Rgb5A1,
        TextureFormat::Rgb565 => ColorFormat::Rgb565,
        TextureFormat::Rgba4 => ColorFormat::Rgba4,
        _ => return None,
    };
    let address = loc_register(registers, base + 4);
    (width != 0 && height != 0 && address != 0).then(|| DrawnTexture { addr: memory.translate(address), width, height, format })
}

/// the guest memory a texture unit reads, when it's on
#[cfg(feature = "vulkan")]
fn texture_range<M: GpuMemory>(registers: &[u32], memory: &M, unit: usize) -> Option<(u32, u32)> {
    if registers[REG_TEXTURE_CONFIG] & (1 << unit) == 0 {
        return None;
    }
    let base = TEXTURE_UNIT_BASES[unit];
    let dimensions = registers[base + 1];
    let (height, width) = (dimensions & 0x7FF, (dimensions >> 16) & 0x7FF);
    let format_register = if unit == 0 { base + 13 } else { base + 5 };
    let format = crate::texture::TextureFormat::from_raw(registers[format_register]);
    let address = loc_register(registers, base + 4);
    if width == 0 || height == 0 || address == 0 {
        return None;
    }
    let size = texture_bytes(format, width, height, level_count(registers, base, width, height));
    Some((memory.translate(address), size as u32))
}

/// where and how depth testing reads/writes, or None when off
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    Never,
    Always,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Compare {
    fn from_raw(value: u32) -> Compare {
        match value & 0x7 {
            0 => Compare::Never,
            1 => Compare::Always,
            2 => Compare::Equal,
            3 => Compare::NotEqual,
            4 => Compare::Less,
            5 => Compare::LessOrEqual,
            6 => Compare::Greater,
            _ => Compare::GreaterOrEqual,
        }
    }

    fn passes<T: PartialOrd>(self, value: T, reference: T) -> bool {
        match self {
            Compare::Never => false,
            Compare::Always => true,
            Compare::Equal => value == reference,
            Compare::NotEqual => value != reference,
            Compare::Less => value < reference,
            Compare::LessOrEqual => value <= reference,
            Compare::Greater => value > reference,
            Compare::GreaterOrEqual => value >= reference,
        }
    }
}

/// discards fragments whose alpha fails a comparison
#[derive(Debug, Clone, Copy)]
struct AlphaTest {
    function: Compare,
    reference: u8,
}

impl AlphaTest {
    fn read(registers: &[u32]) -> Option<AlphaTest> {
        let config = registers[REG_ALPHA_TEST];
        (config & 1 != 0).then(|| AlphaTest {
            function: Compare::from_raw(config >> 4),
            reference: ((config >> 8) & 0xFF) as u8,
        })
    }

    fn passes(&self, alpha: u8) -> bool {
        self.function.passes(alpha, self.reference)
    }
}

/// what a stencil update does to the stored value
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StencilOp {
    Keep,
    Zero,
    Replace,
    IncrementSaturate,
    DecrementSaturate,
    Invert,
    IncrementWrap,
    DecrementWrap,
}

impl StencilOp {
    fn from_raw(value: u32) -> StencilOp {
        match value & 0x7 {
            0 => StencilOp::Keep,
            1 => StencilOp::Zero,
            2 => StencilOp::Replace,
            3 => StencilOp::IncrementSaturate,
            4 => StencilOp::DecrementSaturate,
            5 => StencilOp::Invert,
            6 => StencilOp::IncrementWrap,
            _ => StencilOp::DecrementWrap,
        }
    }

    fn apply(self, value: u8, reference: u8) -> u8 {
        match self {
            StencilOp::Keep => value,
            StencilOp::Zero => 0,
            StencilOp::Replace => reference,
            StencilOp::IncrementSaturate => value.saturating_add(1),
            StencilOp::DecrementSaturate => value.saturating_sub(1),
            StencilOp::Invert => !value,
            StencilOp::IncrementWrap => value.wrapping_add(1),
            StencilOp::DecrementWrap => value.wrapping_sub(1),
        }
    }
}

/// GPUREG_STENCIL_TEST and GPUREG_STENCIL_OP
#[derive(Debug, Clone, Copy)]
struct Stencil {
    function: Compare,
    reference: u8,
    /// bits the comparison looks at
    compare_mask: u8,
    /// bits an update may change
    write_mask: u8,
    /// applied when the stencil test fails, when it passes but the depth
    /// test fails, and when both pass
    fail: StencilOp,
    depth_fail: StencilOp,
    pass: StencilOp,
}

impl Stencil {
    /// the stencil test, none when it does nothing
    /// w/ bit 0 of GPUREG_STENCIL_TEST clear it always passes, like the depth test does,
    /// but its ops still change the buffer where it may be written
    /// Star Fox 64 3D counts its shadow volumes into the stencil that way, having zeroed it w/ the draws b4 them
    fn read(registers: &[u32], writable: bool) -> Option<Stencil> {
        let test = registers[REG_STENCIL_TEST];
        let op = registers[REG_STENCIL_OP];
        let enabled = test & 1 != 0;
        let changes = writable && (test >> 8) & 0xFF != 0 && op & 0x777 != 0;
        if !enabled && !changes {
            return None;
        }
        Some(Stencil {
            function: if enabled { Compare::from_raw(test >> 4) } else { Compare::Always },
            write_mask: (test >> 8) as u8,
            reference: (test >> 16) as u8,
            compare_mask: (test >> 24) as u8,
            fail: StencilOp::from_raw(op),
            depth_fail: StencilOp::from_raw(op >> 4),
            pass: StencilOp::from_raw(op >> 8),
        })
    }

    /// the reference, not the stored value, is on the left of the comparison
    fn passes(&self, stored: u8) -> bool {
        self.function
            .passes(self.reference & self.compare_mask, stored & self.compare_mask)
    }

    fn update(&self, stored: u8, op: StencilOp) -> u8 {
        let new = op.apply(stored, self.reference);
        (stored & !self.write_mask) | (new & self.write_mask)
    }
}

/// the depth/stencil buffer, and what a draw does w/ it
struct DepthStencil {
    addr: u32,
    /// bytes per sample, 2 for D16, 3 for D24, 4 for D24S8, which keeps the stencil in the top byte
    bytes: u32,
    test: Option<Compare>,
    write_depth: bool,
    stencil: Option<Stencil>,
    write_stencil: bool,
}

impl DepthStencil {
    fn read<M: GpuMemory>(registers: &[u32], memory: &M) -> Option<DepthStencil> {
        // GPUREG_DEPTH_COLOR_MASK, bit 0 turns on the depth test, bits 4 to 6 pick the comparison, bit 12 turns on writing depth back
        let mask = registers[REG_DEPTH_COLOR_MASK];
        let writable = registers[REG_DEPTH_STENCIL_WRITE] != 0;
        let format = registers[REG_DEPTH_BUFFER_FORMAT] & 0x3;
        let test = (mask & 1 != 0).then(|| Compare::from_raw(mask >> 4));
        let write_depth = writable && mask & (1 << 12) != 0;
        let stencil = if format == 3 { Stencil::read(registers, writable) } else { None };
        if test.is_none() && !write_depth && stencil.is_none() {
            return None;
        }
        Some(DepthStencil {
            addr: memory.translate(loc_register(registers, REG_DEPTH_BUFFER_ADDRESS)),
            bytes: match format {
                0 => 2,
                2 => 3,
                _ => 4,
            },
            test,
            write_depth,
            stencil,
            write_stencil: writable,
        })
    }

    /// the stored depth (as 0..1) and stencil
    fn read_sample(&self, surface: &mut Band, index: u32) -> (f32, u8) {
        let mut raw = [0u8; 4];
        raw[..self.bytes as usize].copy_from_slice(surface.at(index));
        let value = u32::from_le_bytes(raw);
        match self.bytes {
            2 => (value as f32 / 65535.0, 0),
            _ => ((value & 0x00FF_FFFF) as f32 / 16_777_215.0, (value >> 24) as u8),
        }
    }

    fn write_depth(&self, surface: &mut Band, index: u32, depth: f32) {
        let sample = surface.at(index);
        if self.bytes == 2 {
            sample.copy_from_slice(&((depth * 65535.0) as u16).to_le_bytes());
        } else {
            // only the low three bytes, the stencil shares the word
            sample[..3].copy_from_slice(&((depth * 16_777_215.0) as u32).to_le_bytes()[..3]);
        }
    }

    fn write_stencil(&self, surface: &mut Band, index: u32, value: u8) {
        if self.write_stencil && self.bytes == 4 {
            surface.at(index)[3] = value;
        }
    }
}

/// how clip space depth becomes the value in the depth buffer, z/w scaled and offset by GPUREG_DEPTHMAP_SCALE and _OFFSET
#[derive(Debug, Clone, Copy)]
struct DepthMap {
    scale: f32,
    offset: f32,
    /// a w buffer multiplies the mapped value by w
    w_buffer: bool,
}

impl DepthMap {
    fn read(registers: &[u32]) -> DepthMap {
        DepthMap {
            scale: read_float24(registers, REG_VIEWPORT_DEPTH_RANGE),
            offset: read_float24(registers, REG_VIEWPORT_DEPTH_NEAR),
            w_buffer: registers[REG_DEPTHMAP_ENABLE] & 1 == 0,
        }
    }
}

/// the color buffer a draw renders into
/// a copy of the rows of a buffer a draw can reach, so its pixels don't each go thru guest memory, it goes back when the draw's done
struct Surface {
    base: u32,
    bytes: u32,
    /// where the copy starts in the buffer, in bytes
    first: u32,
    data: Vec<u8>,
}

impl Surface {
    /// copies buffer rows rows of a tiled buffer, rounded out to whole rows of tiles, which keeps the copy one piece of memory
    fn load<M: GpuMemory>(memory: &mut M, base: u32, bytes: u32, width: u32, height: u32, rows: Range<u32>) -> Surface {
        let tile_row = width / 8 * 64 * bytes;
        let total = height.div_ceil(8) * tile_row;
        // a width that isn't a whole number of tiles spills into the next row of tiles
        let spill = if width.is_multiple_of(8) { 0 } else { 64 * bytes };
        let first = rows.start / 8 * tile_row;
        let end = (rows.end.div_ceil(8) * tile_row + spill).min(total).max(first);
        let mut data = vec![0u8; (end - first) as usize];
        memory.read(base + first, &mut data);
        Surface { base, bytes, first, data }
    }

    fn store<M: GpuMemory>(&self, memory: &mut M) {
        memory.write(self.base + self.first, &self.data);
    }

    fn whole(&mut self) -> Band<'_> {
        Band { bytes: self.bytes, first: self.first, data: &mut self.data }
    }

    /// the copy cut into one band per row of tiles, top of the buffer first
    fn tile_rows(&mut self, width: u32) -> Vec<Band<'_>> {
        let tile_row = (width / 8 * 64 * self.bytes) as usize;
        let (bytes, first) = (self.bytes, self.first);
        self.data
            .chunks_mut(tile_row)
            .enumerate()
            .map(|(i, data)| Band { bytes, first: first + (i * tile_row) as u32, data })
            .collect()
    }
}

/// a stretch of a surface's rows, the part one thread fills
struct Band<'a> {
    bytes: u32,
    /// where the stretch starts in the buffer, in bytes
    first: u32,
    data: &'a mut [u8],
}

impl Band<'_> {
    /// the bytes of the pixel at a tiled index
    fn at(&mut self, index: u32) -> &mut [u8] {
        let offset = (index * self.bytes - self.first) as usize;
        &mut self.data[offset..offset + self.bytes as usize]
    }
}

struct ColorTarget {
    addr: u32,
    /// the pixels a draw may touch in window coords, the viewport cut to the buffer
    left: i32,
    bottom: i32,
    right: i32,
    top: i32,
    /// the buffer's size
    buffer_width: u32,
    buffer_height: u32,
    format: ColorFormat,
    /// which of red, green, blue and alpha the draw may change
    write: [bool; 4],
}

/// what happened to the fragments of a draw, for tracing why a draw that covers the screen leaves nothing on it
#[derive(Debug, Default, Clone, Copy)]
struct FillStats {
    written: u32,
    depth_failed: u32,
    stencil_failed: u32,
    alpha_failed: u32,
}

impl FillStats {
    fn add(&mut self, other: FillStats) {
        self.written += other.written;
        self.depth_failed += other.depth_failed;
        self.stencil_failed += other.stencil_failed;
        self.alpha_failed += other.alpha_failed;
    }
}

/// everything about a draw that stays the same from triangle to triangle
struct DrawState<'a> {
    target: ColorTarget,
    depth_map: DepthMap,
    depth_stencil: Option<DepthStencil>,
    tex_env: &'a crate::tev::TexEnv,
    alpha_test: Option<AlphaTest>,
    blend: Option<crate::blend::Blend>,
    logic_op: Option<crate::blend::LogicOp>,
    textures: &'a [Option<BoundTexture>; 3],
    /// texture unit 2 can read coord set 1 instead of its own
    texture2_uses_coord1: bool,
    /// texture unit 0 is projected, see projected
    texture0_projected: bool,
    lighting: Option<&'a Lighting>,
    tables: &'a Tables,
    /// texture 3, made up from its coords, and its tables
    proctex: Option<crate::proctex::ProcTex<'a>>,
    proctex_tables: &'a crate::proctex::Tables,
    fog: Option<crate::fog::Fog<'a>>,
    fog_table: &'a crate::fog::Table,
    /// adds up a density instead of a color, or turns one into an alpha, see gas.rs
    gas: Option<crate::gas::Accumulate>,
    gas_shade: Option<crate::gas::Shade>,
}

#[cfg(feature = "vulkan")]
impl DrawState<'_> {
    /// the draw as the GPU takes it
    fn hardware<'a>(&'a self, registers: &'a [u32], geometry: hardware::Geometry<'a>) -> hardware::Draw<'a> {
        let target = &self.target;
        hardware::Draw {
            registers,
            target: target.addr,
            format: target.format,
            width: target.buffer_width,
            height: target.buffer_height,
            scissor: [target.left, target.bottom, target.right, target.top],
            depth: self.depth_stencil.as_ref().map(|d| (d.addr, d.bytes)),
            depth_map: self.depth_map,
            geometry,
            textures: self.textures,
            lighting: self.lighting,
            tables: self.tables,
            proctex: self.proctex.is_some(),
            proctex_tables: self.proctex_tables,
            fog: self.fog.is_some(),
            gas: self.gas,
            gas_shade: self.gas_shade,
            fog_table: self.fog_table,
        }
    }
}

/// rasterizes one triangle, texturing and the combiners, then the alpha,
/// stencil and depth tests in the order the hardware runs them, then blending and the color write
fn fill_triangle(
    color_surface: Option<&mut Band>,
    mut depth_surface: Option<&mut Band>,
    rows: Range<i32>,
    [a, b, c]: [Screen; 3],
    state: &DrawState,
    stats: &mut FillStats,
) {
    let target = &state.target;
    let min_x = (a.x.min(b.x).min(c.x).floor() as i32).max(target.left);
    let max_x = (a.x.max(b.x).max(c.x).ceil() as i32).min(target.right);
    let min_y = (a.y.min(b.y).min(c.y).floor() as i32).max(target.bottom).max(rows.start);
    let max_y = (a.y.max(b.y).max(c.y).ceil() as i32).min(target.top).min(rows.end);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    // q and -q are the same orientation but halfway between them isn't, so the quaternions all go to the first one's side
    let flip = |mut vertex: Screen| {
        let q = vertex.quaternion_over_w;
        if (0..4).map(|i| q[i] * a.quaternion_over_w[i]).sum::<f32>() < 0.0 {
            vertex.quaternion_over_w = q.map(|c| -c);
        }
        vertex
    };
    let (b, c) = (flip(b), flip(c));

    // wind every triangle the same way, so "inside" is the positive side of all three edges
    let mut area = Edge::new(&a, &b).at(fixed(c.x), fixed(c.y));
    let (b, c) = if area < 0 {
        area = -area;
        (c, b)
    } else {
        (b, c)
    };
    // zero area means the triangle is degenerate
    if area == 0 {
        return;
    }
    let inverse_area = 1.0 / area as f32;
    let edges = [Edge::new(&b, &c), Edge::new(&c, &a), Edge::new(&a, &b)];
    // how the weights change a pixel to the right and a pixel up, for how fast texture coords change across the screen
    let steps = [edges.map(|edge| (-edge.dy * 16) as f32 * inverse_area), edges.map(|edge| (edge.dx * 16) as f32 * inverse_area)];
    let weigh = |weights: &[f32; 3], values: [f32; 3]| weights[0] * values[0] + weights[1] * values[1] + weights[2] * values[2];

    let bpp = target.format.bytes_per_pixel();
    let mut color_surface = color_surface;
    let writes_color = color_surface.is_some();
    let partial_write = writes_color && !target.write.iter().all(|&w| w);
    let any_texture = state.textures.iter().any(Option::is_some) || state.proctex.is_some();
    let mut pixel = [0u8; 4];

    for y in min_y..max_y {
        for x in min_x..max_x {
            // the pixel's center, in 16ths
            let (px, py) = (x as i64 * 16 + 8, y as i64 * 16 + 8);

            // barycentric weights from the edge functions
            let values = edges.map(|edge| edge.at(px, py));
            if !edges.iter().zip(values).all(|(edge, value)| edge.covers(value)) {
                continue;
            }
            let [w0, w1, w2] = values.map(|value| value as f32 * inverse_area);

            // perspective correct interpolation, interpolate attribute/w and 1/w linearly in screen space, then divide
            let inv_w = w0 * a.inv_w + w1 * b.inv_w + w2 * c.inv_w;
            if inv_w.abs() < 1e-8 {
                continue;
            }
            let w = 1.0 / inv_w;

            let mut depth = (w0 * a.z + w1 * b.z + w2 * c.z) * state.depth_map.scale
                + state.depth_map.offset;
            if state.depth_map.w_buffer {
                depth *= w;
            }
            let depth = depth.clamp(0.0, 1.0);

            let row = target.buffer_height - 1 - y as u32;
            let index = crate::format::morton_offset(x as u32, row, target.buffer_width, 1);

            // w/ no stencil to update, a fragment failing the depth test is gone whatever its color, so skip the shading
            let stored = state
                .depth_stencil
                .as_ref()
                .zip(depth_surface.as_deref_mut())
                .map(|(buffer, surface)| buffer.read_sample(surface, index));
            if let (Some(buffer), Some((stored_depth, _))) = (&state.depth_stencil, stored) {
                if buffer.stencil.is_none()
                    && buffer.test.is_some_and(|test| !test.passes(depth, stored_depth))
                {
                    stats.depth_failed += 1;
                    continue;
                }
            }

            let interpolate = |values: [f32; 3]| (w0 * values[0] + w1 * values[1] + w2 * values[2]) * w;
            let color: Vec4 = std::array::from_fn(|i| {
                interpolate([a.color_over_w[i], b.color_over_w[i], c.color_over_w[i]]).clamp(0.0, 1.0)
            });

            // sample the bound textures, then let the texture environment decide what the fragment's color
            // actually is, the samples and the vertex color are just its inputs
            let mut samples = [[0.0f32, 0.0, 0.0, 1.0]; 4];
            if any_texture {
                for (unit, texture) in state.textures.iter().enumerate() {
                    let Some(texture) = texture else { continue };
                    let set = match unit {
                        2 if state.texture2_uses_coord1 => 1,
                        unit => unit,
                    };
                    let us = [a.texcoords_over_w[set][0], b.texcoords_over_w[set][0], c.texcoords_over_w[set][0]];
                    let vs = [a.texcoords_over_w[set][1], b.texcoords_over_w[set][1], c.texcoords_over_w[set][1]];
                    let (u, v) = (interpolate(us), interpolate(vs));
                    // a projected texture divides its coordinates by set 0's w
                    let projected = unit == 0 && state.texture0_projected;
                    let qs = [a.texcoord0_w_over_w, b.texcoord0_w_over_w, c.texcoord0_w_over_w];
                    let (u, v) = match projected {
                        true => {
                            let q = interpolate(qs);
                            (u / q, v / q)
                        }
                        false => (u, v),
                    };
                    samples[unit] = match texture.levels {
                        1 => texture.sample(u, v),
                        _ => {
                            // a coord is a numerator over 1/w (or over set 0's w over w when projected),
                            // both going linearly across the screen
                            // so it changes by the numerator's change minus the coord times the denominator's, over the denominator
                            let over = if projected { qs } else { [a.inv_w, b.inv_w, c.inv_w] };
                            let denominator = weigh(&[w0, w1, w2], over);
                            let rate = |step: &[f32; 3]| {
                                let change = weigh(step, over);
                                let du = (weigh(step, us) - u * change) / denominator * texture.width as f32;
                                let dv = (weigh(step, vs) - v * change) / denominator * texture.height as f32;
                                du * du + dv * dv
                            };
                            // the longer step's length in texels, as a power of 2
                            texture.sample_at(u, v, 0.5 * rate(&steps[0]).max(rate(&steps[1])).log2())
                        }
                    };
                }
                if let Some(proctex) = &state.proctex {
                    let set = proctex.coordinates;
                    let u = interpolate([a.texcoords_over_w[set][0], b.texcoords_over_w[set][0], c.texcoords_over_w[set][0]]);
                    let v = interpolate([a.texcoords_over_w[set][1], b.texcoords_over_w[set][1], c.texcoords_over_w[set][1]]);
                    samples[3] = proctex.sample(u, v);
                }
            }

            let fragment = state.lighting.map(|lighting| {
                let quaternion = std::array::from_fn(|i| {
                    interpolate([a.quaternion_over_w[i], b.quaternion_over_w[i], c.quaternion_over_w[i]])
                });
                let view = std::array::from_fn(|i| interpolate([a.view_over_w[i], b.view_over_w[i], c.view_over_w[i]]));
                lighting.shade(state.tables, quaternion, view, &samples)
            });
            let combined = state.tex_env.apply(color, samples, fragment);
            let mut rgba = combined.map(|c| (c * 255.0) as u8);

            if let Some(test) = state.alpha_test {
                if !test.passes(rgba[3]) {
                    stats.alpha_failed += 1;
                    continue;
                }
            }
            if let Some(fog) = &state.fog {
                fog.apply(&mut rgba, depth);
            }
            if let Some(shade) = &state.gas_shade {
                rgba[3] = shade.alpha(samples[shade.unit], state.fog_table);
            }
            if let Some(gas) = &state.gas {
                rgba = gas.density(rgba[0], depth, stored.map(|(depth, _)| depth));
            }

            if let (Some(buffer), Some((stored_depth, stored_stencil)), Some(surface)) =
                (&state.depth_stencil, stored, depth_surface.as_deref_mut())
            {
                if let Some(stencil) = &buffer.stencil {
                    if !stencil.passes(stored_stencil) {
                        buffer.write_stencil(surface, index, stencil.update(stored_stencil, stencil.fail));
                        stats.stencil_failed += 1;
                        continue;
                    }
                }
                let depth_passes = buffer.test.is_none_or(|test| test.passes(depth, stored_depth));
                if let Some(stencil) = &buffer.stencil {
                    let op = if depth_passes { stencil.pass } else { stencil.depth_fail };
                    buffer.write_stencil(surface, index, stencil.update(stored_stencil, op));
                }
                if !depth_passes {
                    stats.depth_failed += 1;
                    continue;
                }
                if buffer.write_depth {
                    buffer.write_depth(surface, index, depth);
                }
            }

            let Some(surface) = color_surface.as_deref_mut() else { continue };

            // combine w/ what's already in the buffer like the output merger is set up to, and keep the channels the draw may not change
            if state.blend.is_some() || state.logic_op.is_some() || partial_write {
                pixel[..bpp].copy_from_slice(surface.at(index));
                let existing = target.format.decode(&pixel[..bpp]);
                if let Some(blend) = &state.blend {
                    let blended = blend.apply(
                        rgba.map(|c| c as f32 / 255.0),
                        existing.map(|c| c as f32 / 255.0),
                    );
                    rgba = blended.map(|c| (c * 255.0) as u8);
                } else if let Some(op) = state.logic_op {
                    rgba = std::array::from_fn(|channel| op.apply(rgba[channel], existing[channel]));
                }
                for channel in 0..4 {
                    if !target.write[channel] {
                        rgba[channel] = existing[channel];
                    }
                }
            }

            target.format.encode(rgba, &mut pixel[..bpp]);
            surface.at(index).copy_from_slice(&pixel[..bpp]);
            stats.written += 1;
        }
    }
}

/// a row of tiles, its color and depth and the window rows it holds
type Piece<'a> = (Option<Band<'a>>, Option<Band<'a>>, Range<i32>);

/// pixels a draw has to cover b4 it's worth splitting over threads
const PARALLEL_PIXELS: f32 = 4096.0;

/// fills the triangles on the copies of the buffers, rows being the window rows they can reach
/// a big draw gets cut into rows of tiles that threads take on, which never touch the same pixel
fn fill(
    color: &mut Option<Surface>,
    depth: &mut Option<Surface>,
    triangles: &[[Screen; 3]],
    rows: Range<i32>,
    state: &DrawState,
    stats: &mut FillStats,
) {
    let target = &state.target;
    let area: f32 = triangles
        .iter()
        .map(|t| {
            let (x, y) = (t.map(|v| v.x), t.map(|v| v.y));
            let span = |c: [f32; 3]| c.iter().copied().fold(f32::MIN, f32::max) - c.iter().copied().fold(f32::MAX, f32::min);
            span(x) * span(y)
        })
        .sum();
    // a width that isn't a whole number of tiles spills across rows of tiles, so those stay on one thread
    if area < PARALLEL_PIXELS || !target.buffer_width.is_multiple_of(8) {
        let mut color_band = color.as_mut().map(Surface::whole);
        let mut depth_band = depth.as_mut().map(Surface::whole);
        for &triangle in triangles {
            fill_triangle(color_band.as_mut(), depth_band.as_mut(), rows.clone(), triangle, state, stats);
        }
        return;
    }

    let width = target.buffer_width;
    let height = target.buffer_height as i32;
    let first_tile_row = color.as_ref().or(depth.as_ref()).map_or(0, |s| s.first / (width / 8 * 64 * s.bytes)) as i32;
    let colors = color.as_mut().map(|surface| surface.tile_rows(width));
    let depths = depth.as_mut().map(|surface| surface.tile_rows(width));
    let count = colors.as_ref().or(depths.as_ref()).map_or(0, Vec::len);
    let mut colors = colors.map(|bands| bands.into_iter().map(Some).collect::<Vec<_>>());
    let mut depths = depths.map(|bands| bands.into_iter().map(Some).collect::<Vec<_>>());
    let pieces: Vec<Piece> = (0..count)
        .map(|i| {
            // tile row t holds buffer rows 8t to 8t+7, window rows counting from the other end
            let t = first_tile_row + i as i32;
            let band_rows = (height - 8 * t - 8).max(rows.start)..(height - 8 * t).min(rows.end);
            let color_band = colors.as_mut().and_then(|bands| bands[i].take());
            let depth_band = depths.as_mut().and_then(|bands| bands[i].take());
            (color_band, depth_band, band_rows)
        })
        .filter(|piece| !piece.2.is_empty())
        .collect();
    let total = pieces
        .into_par_iter()
        .map(|(mut color_band, mut depth_band, band_rows)| {
            let mut stats = FillStats::default();
            for &triangle in triangles {
                fill_triangle(color_band.as_mut(), depth_band.as_mut(), band_rows.clone(), triangle, state, &mut stats);
            }
            stats
        })
        .reduce(FillStats::default, |mut all, stats| {
            all.add(stats);
            all
        });
    stats.add(total);
}

/// a screen coord in 16ths of a pixel, the steps the PICA places vertices on
fn fixed(c: f32) -> i64 {
    (c * 16.0).round() as i64
}

/// one edge of a triangle, as a function that's zero on the edge and positive on the triangle's side of it,
/// in whole 16ths so a pixel exactly on the edge is known to be
#[derive(Debug, Clone, Copy)]
struct Edge {
    x: i64,
    y: i64,
    dx: i64,
    dy: i64,
    owns_ties: bool,
}

impl Edge {
    fn new(from: &Screen, to: &Screen) -> Edge {
        let (x, y) = (fixed(from.x), fixed(from.y));
        let (dx, dy) = (fixed(to.x) - x, fixed(to.y) - y);
        // a pixel centered on an edge goes to the triangle on its right, or above it when the edge is flat, like on the PICA
        Edge { x, y, dx, dy, owns_ties: dy < 0 || (dy == 0 && dx > 0) }
    }

    /// the function at a point in 16ths
    #[inline]
    fn at(&self, px: i64, py: i64) -> i64 {
        self.dx * (py - self.y) - self.dy * (px - self.x)
    }

    #[inline]
    fn covers(&self, value: i64) -> bool {
        value > 0 || (value == 0 && self.owns_ties)
    }
}

/// runs a draw call, fetches vertices, shades them, assembles triangles and fills them, returns the number of vertices processed
pub fn draw<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    fixed_attributes: &[Vec4; 16],
    memory: &mut M,
    resources: &mut Resources,
    indexed: bool,
    handed: Option<Handed>,
) -> u32 {
    draw_with_sample::<M, false>(registers, vertex_shader, geometry_shader, fixed_attributes, memory, resources, indexed, handed, None)
}

/// draws as usual, optionally moving actual CPU outputs into history.
/// a successful GPU shading path leaves the sample absent.
/// capture is compiled out of ordinary draws.
pub(crate) fn draw_with_sample<M: GpuMemory, const CAPTURE: bool>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    fixed_attributes: &[Vec4; 16],
    memory: &mut M,
    resources: &mut Resources,
    indexed: bool,
    handed: Option<Handed>,
    sample: Option<&mut Option<ShadedDraw>>,
) -> u32 {
    let sample = if CAPTURE { sample.filter(|_| registers[REG_GEOSTAGE_CONFIG] & 0x3 != 2) } else { None };
    let vertex_count = registers[REG_VERTEX_COUNT];
    if vertex_count == 0 || vertex_count > 0x1_0000 {
        return 0;
    }

    // the vertex work another thread did, when the walk ahead saw the draw as it is
    if let Some(handed) = handed.filter(|handed| handed.holds(registers, vertex_shader, geometry_shader, fixed_attributes, memory.writes())) {
        match handed.take() {
            Some(Some(mut prepared)) => {
                // holds checked that memory has not changed since the
                // walk ahead fetched these vertices. read their original
                // identities before rasterizing can write over them.
                let indices = if sample.is_some() && indexed {
                    let scratch = resources.scratch.get_or_insert_with(Box::default);
                    read_indices(registers, memory, scratch, indexed);
                    std::mem::take(&mut scratch.bytes)
                } else {
                    Vec::new()
                };
                rasterize(registers, memory, resources, Vertices::Prepared(&prepared));
                if let Some(sample) = sample {
                    *sample = Some(ShadedDraw::new(registers, std::mem::take(&mut prepared.shaded), prepared.order.take(), indices, indexed));
                }
                return vertex_count;
            }
            // nothing to draw it in
            Some(None) => return vertex_count,
            None => {}
        }
    }

    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);

    // an index buffer names most vertices several times, fetch and shade each of them once
    let mut scratch = resources.scratch.take().unwrap_or_default();
    read_indices(registers, memory, &mut scratch, indexed);
    let plan = scratch.plans.update(registers, fixed_attributes);
    log::trace!(
        "array draw: {vertex_count} vertices from 0x{attribute_base:08X}, indexed {indexed}, formats \
         0x{:08X}{:08X}, arrays {:?}",
        registers[REG_ATTRIBUTE_FORMAT_HIGH],
        registers[REG_ATTRIBUTE_FORMAT_LOW],
        plan.loaders.iter().map(|l| (l.offset, l.stride, l.size)).collect::<Vec<_>>(),
    );
    // the GPU decodes the arrays itself when it shades the draw, from the
    // first vertex the draw uses to the last
    // development switch: ZAKURO_NO_RAW (debug.zakuro.no_raw on Android) has the CPU decode the arrays
    // of a draw the GPU shades, as when they are not in one piece; read once
    #[cfg(feature = "vulkan")]
    static NO_RAW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(feature = "vulkan")]
    if registers[REG_GEOSTAGE_CONFIG] & 0x3 != 2 && !*NO_RAW.get_or_init(|| std::env::var_os("ZAKURO_NO_RAW").is_some()) && gpu_shades(resources, registers, vertex_shader) {
        let index_short = registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0;
        let first_vertex = registers[REG_VERTEX_OFFSET];
        let (first, span) = if indexed {
            // over the index buffer's own bytes or halfwords, the vector units compare many at a time,
            // they have no unsigned comparison of whole words
            let (low, high) = if index_short {
                let halves = scratch.bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b));
                let (low, high) = halves.fold((u16::MAX, 0), |(low, high), index| (low.min(index), high.max(index)));
                (low as u32, high as u32)
            } else {
                let (low, high) = scratch.bytes.iter().fold((u8::MAX, 0), |(low, high), &index| (low.min(index), high.max(index)));
                (low as u32, high as u32)
            };
            (low, high - low + 1)
        } else {
            (first_vertex, vertex_count)
        };
        if raw_inputs(plan, memory, attribute_base, first, span, &mut scratch.raw) {
            // straight from the index buffer, the draw only needs its indices as words when the CPU decodes its arrays
            let order = match indexed {
                true => hardware::RawOrder::Indexed { bytes: &scratch.bytes, short: index_short, first },
                false => hardware::RawOrder::InARow(vertex_count as usize),
            };
            let vertices = Vertices::Raw { vertex_shader, raw: &scratch.raw, order };
            if rasterize(registers, memory, resources, vertices).is_some() {
                resources.scratch = Some(scratch);
                return vertex_count;
            }
        }
    }
    fetch(registers, memory, &mut scratch, indexed);
    let order = indexed.then_some(&scratch.order[..]);
    let vertices = Vertices::Unshaded { vertex_shader, geometry_shader, inputs: &scratch.inputs, order };
    let mut shaded = None;
    rasterize_with_sample::<M, CAPTURE>(registers, memory, resources, vertices, sample.as_ref().map(|_| &mut shaded));
    if let (Some(sample), Some(shaded)) = (sample, shaded) {
        let order = indexed.then(|| std::mem::take(&mut scratch.order));
        let indices = if indexed { std::mem::take(&mut scratch.bytes) } else { Vec::new() };
        *sample = Some(ShadedDraw::new(registers, shaded, order, indices, indexed));
    }
    resources.scratch = Some(scratch);
    vertex_count
}

/// a draw's index buffer into scratch.bytes, all of it at once, a read per index costs way more
fn read_indices<M: GpuMemory>(registers: &[u32], memory: &mut M, scratch: &mut Scratch, indexed: bool) {
    if !indexed {
        return;
    }
    // resolve each of the vertex_count draw indices to an actual vertex array index, sequential for DrawArrays,
    // looked up in the index buffer for DrawElements
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    let index_config = registers[REG_INDEX_ARRAY];
    let index_short = index_config & 0x8000_0000 != 0;
    let index_base = memory.translate(attribute_base + (index_config & 0x0FFF_FFFF));
    let size = if index_short { 2 } else { 1 };
    let len = (registers[REG_VERTEX_COUNT] * size) as usize;
    let bytes = &mut scratch.bytes;
    bytes.clear();
    match memory.slice(index_base, len) {
        Some(slice) => bytes.extend_from_slice(slice),
        None => {
            bytes.resize(len, 0);
            memory.read(index_base, bytes);
        }
    }
}

/// the shader inputs of each vertex a draw names, once each, into scratch.inputs,
/// w/ scratch.order saying which one each vertex of the draw is when it's indexed
/// the plan is the one plans.update made
fn fetch<M: GpuMemory>(registers: &[u32], memory: &mut M, scratch: &mut Scratch, indexed: bool) {
    let vertex_count = registers[REG_VERTEX_COUNT];
    if indexed {
        scratch.indices.clear();
        if registers[REG_INDEX_ARRAY] & 0x8000_0000 != 0 {
            scratch.indices.extend(scratch.bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b) as u32));
        } else {
            scratch.indices.extend(scratch.bytes.iter().map(|&b| b as u32));
        }
        scratch.unique();
    } else {
        let first_vertex = registers[REG_VERTEX_OFFSET];
        scratch.unique.clear();
        scratch.unique.extend((0..vertex_count).map(|i| first_vertex + i));
    }
    let attribute_base = loc_register(registers, REG_ATTRIBUTE_BASE);
    scratch.plans.current().fetch_all(memory, attribute_base, &scratch.unique, &mut scratch.inputs);
}

/// draws vertices a title sent one attribute at a time thru the fixed attribute registers ("immediate mode")
/// instead of from arrays in memory
pub fn draw_immediate<M: GpuMemory>(
    registers: &[u32],
    vertex_shader: &ShaderUnit,
    geometry_shader: &ShaderUnit,
    memory: &mut M,
    resources: &mut Resources,
    vertices: &[[Vec4; 16]],
) -> u32 {
    // immediate mode sizes its vertices by GPUREG_VSH_NUM_ATTR
    let count = ((registers[REG_VS_ATTRIBUTE_COUNT] & 0xF) + 1) as usize;
    log::trace!("immediate draw: {} vertices of {count} attributes", vertices.len());
    let inputs: Vec<_> = vertices
        .iter()
        .map(|attributes| map_inputs(registers, REG_VS_BLOCK, &attributes[..count]))
        .collect();
    let vertices = Vertices::Unshaded { vertex_shader, geometry_shader, inputs: &inputs, order: None };
    rasterize(registers, memory, resources, vertices).unwrap_or(0)
}

/// puts a draw's arrays for the GPU to decode in raw, from the first vertex the draw uses on
/// false when they cost more to hand over than to decode on the CPU, or don't lie in one piece of memory
#[cfg(feature = "vulkan")]
fn raw_inputs<M: GpuMemory>(
    plan: &InputPlan,
    memory: &mut M,
    base: u32,
    first: u32,
    span: u32,
    raw: &mut hardware::RawInputs,
) -> bool {
    // past this the vertices between the ones a draw uses cost too much
    const LIMIT: u64 = 4 << 20;
    raw.arrays.clear();
    raw.fields = [None; shader::INPUT_REGISTERS];
    raw.defaults = plan.template;
    let mut total = 0u64;
    for loader in &plan.loaders {
        let start = base.wrapping_add(loader.offset).wrapping_add(first.wrapping_mul(loader.stride));
        let len = (span - 1) * loader.stride + loader.size;
        total += len as u64;
        if total > LIMIT {
            return false;
        }
        // a vertex's addr gets translated on its own on the CPU, which comes to the same where the array is in one piece
        let addr = memory.translate(start);
        if memory.slice(addr, len as usize).is_none() {
            return false;
        }
        for field in &loader.fields {
            // a field fills its components over (0, 0, 0, 1)
            raw.defaults[field.register] = [0.0, 0.0, 0.0, 1.0];
            raw.fields[field.register] = Some(hardware::RawField {
                array: raw.arrays.len(),
                stride: loader.stride,
                offset: field.offset,
                ty: field.ty,
                count: field.count,
            });
        }
        raw.arrays.push((addr, len));
    }
    true
}

/// the vertices of each triangle out of count of them, like assemble puts them, each the vertex it names, into indices
fn assemble_into(topology: u32, count: usize, vertex: impl Fn(usize) -> u32, indices: &mut Vec<u32>) {
    indices.clear();
    if !matches!(topology, 1 | 2) {
        indices.extend((0..count / 3 * 3).map(vertex));
        return;
    }
    // a strip or a fan a triangle at a time, written in place, pushing kept the length in memory, each push waiting on the last one's
    indices.resize(count.saturating_sub(2) * 3, 0);
    let triangles = indices.as_chunks_mut::<3>().0;
    if topology == 1 {
        for (i, triangle) in (2..count).zip(triangles) {
            *triangle = match i % 2 {
                0 => [vertex(i - 2), vertex(i - 1), vertex(i)],
                _ => [vertex(i - 1), vertex(i - 2), vertex(i)],
            };
        }
    } else {
        for (i, triangle) in (2..count).zip(triangles) {
            *triangle = [vertex(0), vertex(i - 1), vertex(i)];
        }
    }
}

/// the triangles of a draw of count vertices as the GPU takes them
/// a list or a strip of raw vertices goes as the guest's index buffer has it (or w/ none for vertices in a row)
/// instead of three indices a triangle, which a strip has three times the vertices of
/// the rest go three vertices a triangle, numbered like the raw arrays number them,
/// or by their place among the vertices order gives, or by their place in the draw
/// not every GPU draws fans (MoltenVK), they stay triangles
#[cfg(feature = "vulkan")]
fn primitives<'a>(
    topology: u32,
    count: usize,
    raw: Option<hardware::RawOrder<'a>>,
    order: Option<&[usize]>,
    assembled: &'a mut Vec<u32>,
) -> hardware::Primitives<'a> {
    use hardware::RawOrder;
    match raw {
        Some(order) if topology != 2 => return hardware::Primitives::Raw { strip: topology == 1, order },
        Some(RawOrder::InARow(_)) => assemble_into(topology, count, |i| i as u32, assembled),
        Some(RawOrder::Indexed { bytes, short: true, first }) => {
            let halves = &bytes.as_chunks::<2>().0[..count];
            assemble_into(topology, count, |i| u16::from_le_bytes(halves[i]) as u32 - first, assembled);
        }
        Some(RawOrder::Indexed { bytes, short: false, first }) => {
            let bytes = &bytes[..count];
            assemble_into(topology, count, |i| bytes[i] as u32 - first, assembled);
        }
        None => assemble_into(topology, count, |i| order.map_or(i, |order| order[i]) as u32, assembled),
    }
    hardware::Primitives::Triangles(assembled)
}

/// the vertices of each triangle out of count of them, for a list, a strip
/// (1) or a fan (2), made as they are wanted rather than kept in a vector.
fn assemble(topology: u32, count: usize) -> impl ExactSizeIterator<Item = (usize, usize, usize)> {
    let triangles = if matches!(topology, 1 | 2) { count.saturating_sub(2) } else { count / 3 };
    (0..triangles).map(move |t| match topology {
        1 if t % 2 == 0 => (t, t + 1, t + 2),
        1 => (t + 1, t, t + 2),
        2 => (0, t + 1, t + 2),
        _ => (t * 3, t * 3 + 1, t * 3 + 2),
    })
}

/// assembles shaded vertices into triangles like the primitive config says and fills them w/ the current back end state
/// returns the triangles drawn, none for arrays the GPU couldn't decode, the CPU decodes those then
fn rasterize<M: GpuMemory>(registers: &[u32], memory: &mut M, resources: &mut Resources, vertices: Vertices) -> Option<u32> {
    rasterize_with_sample::<M, false>(registers, memory, resources, vertices, None)
}

/// keeps CPU outputs before any placement or hardware return can drop
/// them. unshaded inputs successfully shaded by the GPU never reach here.
fn rasterize_with_sample<M: GpuMemory, const CAPTURE: bool>(
    registers: &[u32], memory: &mut M, resources: &mut Resources, vertices: Vertices,
    sample: Option<&mut Option<Vec<Vertex>>>,
) -> Option<u32> {
    let vertex_count = vertices.len();
    let Some(viewport) = viewport(registers) else {
        return Some(0);
    };
    #[cfg(feature = "vulkan")]
    let gpu = resources.hardware.is_some();
    #[cfg(not(feature = "vulkan"))]
    let gpu = false;
    let gas = crate::gas::accumulating(registers, buffer_size(registers, viewport), gpu);
    let registers = gas.as_deref().unwrap_or(registers);
    let (viewport_x, viewport_y, viewport_width, viewport_height) = viewport;

    let color_buffer_raw = loc_register(registers, REG_COLOR_BUFFER_ADDRESS);
    let target_addr = memory.translate(color_buffer_raw);
    // the format sits in bits 16 to 18 of the register, not the low bits, the low half holds how many bytes a pixel takes
    let target_format = ColorFormat::from_color_buffer((registers[REG_COLOR_BUFFER_FORMAT] >> 16) & 7);
    let viewport_right = (viewport_x + viewport_width).round() as i32;
    let viewport_top = (viewport_y + viewport_height).round() as i32;
    let (buffer_width, buffer_height) = buffer_size(registers, viewport);
    let (target_width, target_height) = (buffer_width, buffer_height);
    // drawing stays inside the viewport, its rows flipped on an upside down buffer
    let (bottom, top) = ((viewport_y.round() as i32).max(0), viewport_top.min(buffer_height as i32));
    let (left, right) = ((viewport_x.round() as i32).max(0), viewport_right.min(buffer_width as i32));
    // and inside the scissor's rectangle, Fire Emblem Awakening scrolls a line of text up out
    // of its box under one (B03)
    let ((left, bottom), (right, top)) = scissored(registers, (left, bottom), (right, top));
    let (bottom, top) = match upside_down(registers) {
        true => (buffer_height as i32 - top, buffer_height as i32 - bottom),
        false => (bottom, top),
    };

    // draws happen way more often than fills or transfers (thousands per second vs dozens),
    // so this stays at trace level to keep debug usable for spotting the rarer GX commands
    if log::log_enabled!(log::Level::Trace) {
        log::trace!(
            "draw: {vertex_count} vertices, topology reg 0x{:X}, viewport \
             {viewport_width}x{viewport_height} @({viewport_x},{viewport_y}), color buffer raw \
             0x{color_buffer_raw:08X} -> 0x{target_addr:08X} {target_format:?}, \
             texture0_addr=0x{:08X} texture0_config=0x{:08X} texture0_format=0x{:X} texture0_parameters=0x{:08X}",
            registers[REG_PRIMITIVE_CONFIG],
            registers[REG_TEXTURE0_ADDRESS],
            registers[REG_TEXTURE_CONFIG],
            registers[REG_TEXTURE0_FORMAT],
            registers[REG_TEXTURE0_PARAMETERS],
        );
    }

    // color writes need the buffer to allow them at all, then each channel's bit in GPUREG_DEPTH_COLOR_MASK
    let color_writable = registers[REG_COLOR_BUFFER_WRITE] != 0;
    let color_mask = registers[REG_DEPTH_COLOR_MASK] >> 8;
    // a texture can be a buffer the GPU drew into, guest memory has to have it b4 it's read
    // one the GPU still holds it copies there
    let mut drawn: [Option<DrawnTexture>; 3] = [None; 3];
    // the rest of one reaching past the rows drawn gets read as memory holds it, as of what was written back last
    let mut past = [false; 3];
    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        for (unit, drawn) in drawn.iter_mut().enumerate() {
            // one memory holds as drawn is still the GPU's to copy, unless the unit reads smaller sizes after it, which memory has
            let one_size = |texture: &DrawnTexture| level_count(registers, TEXTURE_UNIT_BASES[unit], texture.width, texture.height) == 1;
            let candidate = drawn_texture(registers, memory, unit);
            // a texture that starts before a buffer the GPU drew, around it (B04 D1)
            if let Some(texture) = &candidate {
                hardware.merge_for_texture(memory, texture);
            }
            *drawn = candidate.filter(|texture| hardware.holds(texture) || (one_size(texture) && hardware.holds_unchanged(memory, texture)));
            if let Some(texture) = drawn {
                past[unit] = !hardware.covers(texture);
                continue;
            }
            if let Some((addr, len)) = texture_range(registers, memory, unit) {
                if let Err(error) = hardware.prepare_read(memory, addr, len) {
                    log::error!("the GPU could not write back a buffer, {error}");
                }
            }
        }
    }
    let textures: [Option<BoundTexture>; 3] =
        std::array::from_fn(|unit| bind_texture(registers, memory, &mut resources.textures, unit, drawn[unit], past[unit]));
    let tex_env = resources.tex_env.read(registers);
    // the lighting only matters to a draw whose combiners read it
    let lighting = if tex_env.reads_lighting() { resources.lighting.read(registers) } else { None };
    let state = DrawState {
        target: ColorTarget {
            addr: target_addr,
            left,
            bottom,
            right,
            top,
            buffer_width,
            buffer_height,
            format: target_format,
            write: std::array::from_fn(|channel| color_writable && color_mask & (1 << channel) != 0),
        },
        depth_map: DepthMap::read(registers),
        depth_stencil: DepthStencil::read(registers, memory),
        tex_env,
        alpha_test: AlphaTest::read(registers),
        blend: crate::blend::Blend::read(registers),
        logic_op: crate::blend::LogicOp::read(registers),
        textures: &textures,
        texture2_uses_coord1: registers[REG_TEXTURE_CONFIG] & (1 << 13) != 0,
        texture0_projected: projected(registers),
        lighting,
        tables: &resources.light_tables,
        proctex: crate::proctex::ProcTex::read(registers, &resources.proctex_tables),
        proctex_tables: &resources.proctex_tables,
        fog: crate::fog::Fog::read(registers, &resources.fog_table),
        fog_table: &resources.fog_table,
        gas: crate::gas::Accumulate::read(registers),
        gas_shade: crate::gas::Shade::read(registers),
    };
    // what the draw writes, the textures of later draws in the list may be that
    let pixels = buffer_width * buffer_height;
    resources.textures.wrote(target_addr, pixels * target_format.bytes_per_pixel() as u32);
    if let Some(depth) = &state.depth_stencil {
        resources.textures.wrote(depth.addr, pixels * depth.bytes);
    }

    // the GPU runs the vertex shader itself, unless a geometry shader comes after it
    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        let target = &state.target;
        let whole = target.buffer_width.is_multiple_of(8) && target.buffer_height.is_multiple_of(8);
        let unshaded = match vertices {
            Vertices::Unshaded { vertex_shader, inputs, order, .. } => {
                Some((vertex_shader, hardware::Inputs::Decoded(inputs), order, None))
            }
            Vertices::Raw { vertex_shader, raw, order } => Some((vertex_shader, hardware::Inputs::Raw(raw), None, Some(order))),
            Vertices::Shaded(_) | Vertices::Prepared(_) => None,
        };
        let gpu = |unit: &ShaderUnit, hardware: &mut host_gpu::HostGpu, semantics: &mut LastSemantics| {
            hardware.shades() && whole && registers[REG_GEOSTAGE_CONFIG] & 0x3 != 2 && hardware.shades_program(unit, semantics.get(registers))
        };
        if let Some((unit, inputs, order, raw)) = unshaded.filter(|&(unit, ..)| gpu(unit, hardware, &mut resources.semantics)) {
            // GPUREG_PRIMITIVE_CONFIG bits [9:8], 0 = triangle list, 1 =
            // strip, 2 = fan, 3 = whatever the geometry shader emitted,
            // which is a list.
            let topology = (registers[REG_PRIMITIVE_CONFIG] >> 8) & 0x3;
            // GPUREG_FACECULLING_CONFIG, 0 keeps everything,
            // 1 keeps triangles wound clockwise and 2 counterclockwise, seen w/ y pointing up
            let cull_mode = registers[REG_FACE_CULLING] & 0x3;
            let mut assembled = std::mem::take(&mut resources.triangles);
            let primitives = primitives(topology, vertex_count, raw, order, &mut assembled);
            let shading = hardware::Shading {
                unit,
                inputs,
                primitives,
                semantics: resources.semantics.get(registers),
                viewport,
                cull: cull_mode,
            };
            let draw = state.hardware(registers, hardware::Geometry::Shaded(&shading));
            let triangles = primitives.triangles() as u32;
            // a quad that would replace what another buffer drew over the
            // same memory is shaded on the CPU instead, which places its
            // corners where the surface cache sees that it does, and then
            // has no need to bring that buffer down first. Echoes copies its
            // scene down over the same memory with such quads every frame
            let drawn = match triangles <= 2 && hardware.replaces_if_placed(&draw) {
                true => None,
                false => Some(hardware.draw(memory, &draw)),
            };
            resources.triangles = assembled;
            match drawn {
                None => {}
                Some(Ok(())) => return Some(triangles),
                Some(Err(error)) if error == hardware::NOT_MADE_YET => log::debug!("{error}, shading on the CPU"),
                Some(Err(error)) => log::error!("the GPU could not shade, {error}, shading on the CPU"),
            }
        }
    }
    let (shaded_here, placed_here);
    // the order goes to the software path the GPU falls back on alone
    #[cfg_attr(not(feature = "vulkan"), allow(unused_variables))]
    let (shaded, order, placement) = match vertices {
        Vertices::Prepared(prepared) => (&prepared.shaded[..], prepared.order.as_deref(), &prepared.placement),
        Vertices::Shaded(shaded) => {
            placed_here = place(registers, shaded, None, viewport);
            (shaded, None, &placed_here)
        }
        Vertices::Unshaded { vertex_shader, geometry_shader, inputs, order } => {
            let (shaded, order) = process_vertices(registers, vertex_shader, geometry_shader, inputs, order);
            // a captured sample keeps the vertices; otherwise they go back to the pool after the draw
            let shaded = match if CAPTURE { sample } else { None } {
                Some(sample) => &sample.insert(shaded)[..],
                None => {
                    shaded_here = Pooled(shaded);
                    &shaded_here.0[..]
                }
            };
            placed_here = place(registers, shaded, order, viewport);
            (shaded, order, &placed_here)
        }
        // arrays the GPU didn't draw, the CPU decodes those first
        #[cfg(feature = "vulkan")]
        Vertices::Raw { .. } => return None,
    };
    let (placed, indices) = (&placement.placed, &placement.indices);
    let (triangle_count, clipped_away, culled) = (placement.triangles, placement.clipped_away, placement.culled);
    let mut stats = FillStats::default();

    #[cfg(feature = "vulkan")]
    if let Some(hardware) = resources.hardware.as_mut() {
        let target = &state.target;
        // tiles are whole in any buffer a title really draws into
        if target.buffer_width.is_multiple_of(8) && target.buffer_height.is_multiple_of(8) {
            let geometry = hardware::Geometry::Placed { vertices: placed, indices };
            match hardware.draw(memory, &state.hardware(registers, geometry)) {
                Ok(()) => return Some(triangle_count as u32),
                Err(error) => log::error!("the GPU could not draw, {error}, drawing in software"),
            }
        }
        // the draw in between goes into twins alone, which the software
        // path has none of
        if hardware.pass() == Pass::Twin {
            return Some(0);
        }
        // the software path works on guest memory, which has to hold what the GPU drew
        if let Err(error) = hardware.flush(memory) {
            log::error!("the GPU could not write back its buffers, {error}");
        }
        // and on textures read from it, which the ones the GPU was going to copy weren't
        if drawn.iter().any(Option::is_some) {
            let hardware = resources.hardware.take();
            // which of the vertices made each vertex of the draw is
            let at = |i: usize| order.map_or(i, |order| order[i]);
            let in_order: Vec<Vertex> = (0..order.map_or(shaded.len(), <[usize]>::len)).map(|i| shaded[at(i)]).collect();
            let drawn = rasterize(registers, memory, resources, Vertices::Shaded(&in_order));
            resources.hardware = hardware;
            return drawn;
        }
    }

    let triangles: Vec<[Screen; 3]> =
        indices.as_chunks::<3>().0.iter().map(|&[a, b, c]| [placed[a as usize], placed[b as usize], placed[c as usize]]).collect();
    // the rows the triangles can reach, as window rows then as rows of the buffer, which counts from the other end
    let target = &state.target;
    let low = triangles.iter().map(|t| t.iter().map(|v| v.y).fold(f32::MAX, f32::min).floor() as i32).min();
    let high = triangles.iter().map(|t| t.iter().map(|v| v.y).fold(f32::MIN, f32::max).ceil() as i32).max();
    if let (Some(low), Some(high)) = (low, high) {
        let (low, high) = (low.max(target.bottom), high.min(target.top));
        if low < high {
            let rows = (target.buffer_height - high as u32)..(target.buffer_height - low as u32);
            let (width, height) = (target.buffer_width, target.buffer_height);
            let bpp = target.format.bytes_per_pixel() as u32;
            let mut color = target
                .write
                .iter()
                .any(|&w| w)
                .then(|| Surface::load(memory, target.addr, bpp, width, height, rows.clone()));
            let mut depth = state
                .depth_stencil
                .as_ref()
                .map(|buffer| Surface::load(memory, buffer.addr, buffer.bytes, width, height, rows.clone()));
            fill(&mut color, &mut depth, &triangles, low..high, &state, &mut stats);
            if let Some(color) = color.as_ref().filter(|_| stats.written > 0) {
                color.store(memory);
            }
            if let (Some(depth), Some(buffer)) = (&depth, &state.depth_stencil) {
                if buffer.write_depth || buffer.write_stencil {
                    depth.store(memory);
                }
            }
        }
    }

    if log::log_enabled!(log::Level::Trace) {
        let first_screen = shaded.first().and_then(|v| to_screen(v, viewport));
        log::trace!(
            "draw result: {vertex_count} verts, {triangle_count} tris ({clipped_away} clipped \
             away, {culled} culled), {} pixels written ({} failed depth, {} failed stencil, {} failed alpha), \
             target 0x{target_addr:08X} {target_width}x{target_height} {target_format:?}, \
             texture={} first vertex clip={:?} screen(x,y,inv_w)={first_screen:?}, depth/color \
             mask 0x{:08X}, color op 0x{:08X}, blend 0x{:08X}, depth map {:?}, tev0 {:08X?}, \
             tev1 {:08X?}, tev buffer 0x{:08X}",
            stats.written,
            stats.depth_failed,
            stats.stencil_failed,
            stats.alpha_failed,
            textures[0].is_some(),
            shaded.first().map(|v| v.clip),
            registers[REG_DEPTH_COLOR_MASK],
            registers[REG_COLOR_OPERATION],
            registers[REG_BLEND_FUNC],
            state.depth_map,
            &registers[0x0C0..0x0C5],
            &registers[0x0C8..0x0CD],
            registers[0x0E0],
        );
    }

    Some(stats.written)
}

#[cfg(test)]
mod tests {
    /// a lookup on the lookup thread finds the picture a direct one does.
    #[test]
    fn threaded_pack_lookup_finds_the_same_picture() {
        let data: Vec<u8> = (0..256).map(|i| (i * 7 % 251) as u8).collect();
        let key = (0, TextureFormat::Rgba8, 8, 8, 1);
        let pack = Some(crate::pack::pack_for(&data, TextureFormat::Rgba8, 8, 8));
        let texels: Arc<[[u8; 4]]> = vec![[0; 4]; 64].into();
        let direct = found(&lookup(&pack, false, &mut Vec::new(), &data, &texels, key)).map(|m| m.hash());
        assert!(direct.is_some());
        let threaded = lookup(&pack, true, &mut Vec::new(), &data, &texels, key);
        let start = std::time::Instant::now();
        while threaded.get().is_none() && start.elapsed().as_secs() < 5 {
            std::thread::yield_now();
        }
        assert_eq!(found(&threaded).map(|m| m.hash()), direct);
    }

    use super::*;
    use std::collections::HashMap;

    /// twins average clip coordinates before dividing, all the varyings,
    /// and sign-aligned unit quaternions, rejecting unsafe outputs.
    #[test]
    fn twin_vertices_blend_before_dividing() {
        let before = Vertex {
            clip: [2.0, 4.0, -2.0, 2.0], color: [0.0; 4], texcoords: [[2.0, 4.0]; 3],
            quaternion: [0.0, 0.0, 0.0, -2.0], view: [2.0; 3], texcoord0_w: 2.0,
        };
        let now = Vertex {
            clip: [6.0, 8.0, -4.0, 4.0], color: [1.0; 4], texcoords: [[4.0, 8.0]; 3],
            quaternion: [0.0, 0.0, 2.0, 2.0], view: [4.0; 3], texcoord0_w: 4.0,
        };
        let mut out = Vec::new();
        assert!(blend_vertices(&[before], &[now], true, &mut out).is_some());
        // geometry only: colour and coordinates are the frame's own
        let mut part = Vec::new();
        assert!(blend_vertices(&[before], &[now], false, &mut part).is_some());
        assert_eq!((part[0].color, part[0].texcoords, part[0].clip), (now.color, now.texcoords, out[0].clip));
        let blended = out[0];
        assert_eq!(blended.clip, [4.0, 6.0, -3.0, 3.0]);
        assert_eq!(blended.color, [0.5; 4]);
        assert_eq!(blended.texcoords, [[3.0, 6.0]; 3]);
        assert_eq!(blended.view, [3.0; 3]);
        assert_eq!(blended.texcoord0_w, 3.0);
        // the direction halfway, as long as the frame's own (2√2)
        let length = 8.0f32.sqrt();
        assert!((blended.quaternion[2] - length / 5.0f32.sqrt()).abs() < 1e-5);
        assert!((blended.quaternion[3] - 2.0 * length / 5.0f32.sqrt()).abs() < 1e-5);
        assert!(blend_vertices(&[before], &[], true, &mut out).is_none());
        // a draw without light has no quaternion, and keeps none
        let zero = Vertex { quaternion: [0.0; 4], ..now };
        assert!(blend_vertices(&[zero], &[zero], true, &mut out).is_some());
        assert_eq!(out[0].quaternion, [0.0; 4]);
        let opposite = Vertex { quaternion: before.quaternion.map(|v| -v), ..before };
        assert!(blend_vertices(&[before], &[opposite], true, &mut out).is_some());
        assert_eq!(out[0].quaternion, [0.0, 0.0, 0.0, 2.0]);
        // only the clip coordinates must be finite; anything else that isn't is the frame's own
        assert!(blend_vertices(&[before], &[Vertex { clip: [f32::NAN; 4], ..now }], true, &mut out).is_none());
        assert!(blend_vertices(&[Vertex { clip: [f32::INFINITY; 4], ..now }], &[now], true, &mut out).is_none());
        let unwritten = Vertex { color: [f32::NAN; 4], view: [f32::INFINITY; 3], ..now };
        assert!(blend_vertices(&[unwritten], &[now], true, &mut out).is_some());
        assert_eq!((out[0].color, out[0].view), (now.color, now.view));
    }

    /// equal compacted orders do not mean the same source vertices. twins
    /// also need the same output layout and topology, and fresh placement.
    #[test]
    fn twin_samples_check_identity_and_rebuild_placement() {
        let mut registers = target_registers();
        registers[REG_VERTEX_COUNT] = 3;
        let sample = || ShadedDraw::new(&registers, cover(-0.5, [1.0; 4]), Some(vec![0, 1, 2]), vec![2, 4, 6], true);
        let before = sample();
        let mut now = sample();
        let mut scratch = BlendScratch::default();
        let prepared = blend_shaded(&registers, &before, &now, true, &mut scratch).unwrap();
        assert_eq!(prepared.order.as_deref(), Some(&[0, 1, 2][..]));
        assert_eq!(prepared.placement.triangles, 1);
        scratch.recycle(prepared);
        now.indices = vec![3, 5, 7];
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.order = Some(vec![0, 2, 1]);
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.indexed = false;
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.topology ^= 1 << 8;
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.output[1] ^= 1;
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.shaded.pop();
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        now.first += 1;
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
        now = sample();
        // one endpoint lies outside the near plane, but their midpoint is
        // inside. placement must be made from the midpoint, not an endpoint.
        for v in &mut now.shaded { v.clip[2] = 0.25; }
        let prepared = blend_shaded(&registers, &before, &now, true, &mut scratch).unwrap();
        assert_eq!(prepared.placement.clipped_away, 0);
        assert!(prepared.shaded.iter().all(|v| v.clip[2] == -0.125));
        scratch.recycle(prepared);
        registers[REG_GEOSTAGE_CONFIG] = 2;
        assert!(blend_shaded(&registers, &before, &now, true, &mut scratch).is_none());
    }

    /// samples follow the match rather than draw order, including samples
    /// recorded before twins start. an absent CPU result cannot reuse one.
    #[test]
    fn twin_history_follows_the_matched_draw() {
        let mut registers = target_registers();
        registers[REG_VERTEX_COUNT] = 3;
        let unit = |x| {
            let mut unit = ShaderUnit::new();
            unit.float_uniforms[0][3] = x;
            unit
        };
        let sample = |x| {
            let mut shaded = cover(-0.5, [1.0; 4]);
            for v in &mut shaded { v.clip[0] = x; }
            ShadedDraw::new(&registers, shaded, None, Vec::new(), false)
        };
        let mut interpolation = crate::interpolation::Interpolation::default();
        for (x, clip) in [(-3.7, -0.6), (3.7, 0.6)] {
            assert!(interpolation.draw(&registers, &unit(x), None, false).is_none());
            interpolation.record(Some(sample(clip)));
        }
        interpolation.frame_done();
        let uniforms = interpolation.draw(&registers, &unit(3.8), None, true).unwrap();
        interpolation.record(Some(sample(0.7)));
        let prepared = interpolation.prepare_twin(&registers).unwrap();
        assert!(prepared.shaded.iter().all(|v| (v.clip[0] - 0.65).abs() < 1e-6));
        interpolation.recycle_twin(prepared);
        interpolation.give_back(uniforms);
        let uniforms = interpolation.draw(&registers, &unit(-3.6), None, true).unwrap();
        interpolation.record(None);
        assert!(interpolation.prepare_twin(&registers).is_none(), "this draw was not shaded on the CPU");
        interpolation.give_back(uniforms);
        interpolation.frame_done();
        let uniforms = interpolation.draw(&registers, &unit(-3.5), None, true).unwrap();
        interpolation.record(Some(sample(-0.4)));
        assert!(interpolation.prepare_twin(&registers).is_none(), "its matched predecessor had no CPU sample");
        interpolation.give_back(uniforms);
        interpolation.frame_done();
    }

    /// the varyings picked out of packed attributes one by one, the way
    /// they were before VertexPlan.
    fn picked_vertex(map: &OutputMap, attributes: &[Vec4; 16]) -> Vertex {
        let get = |slot: (usize, usize)| attributes[slot.0][slot.1];
        let color_or = |slot: Option<(usize, usize)>| slot.map_or(1.0, get);
        Vertex {
            clip: map.position.map(get),
            color: map.color.map(color_or),
            texcoords: map.texcoords.map(|set| [set[0].map_or(0.0, get), set[1].map_or(0.0, get)]),
            quaternion: map.quaternion.map(|slot| slot.map_or(0.0, get)),
            view: map.view.map(|slot| slot.map_or(0.0, get)),
            texcoord0_w: map.texcoord0_w.map_or(1.0, get),
        }
    }

    fn vertex_bits(vertex: &Vertex) -> Vec<u32> {
        let texcoords = vertex.texcoords.as_flattened();
        [&vertex.clip[..], &vertex.color, texcoords, &vertex.quaternion, &vertex.view, &[vertex.texcoord0_w]].concat().iter().map(|v| v.to_bits()).collect()
    }

    /// placing a vertex's fields gives the bits reading each component does, for every type and count
    #[test]
    fn placing_fields_reads_what_each_component_does() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        for case in 0..20_000 {
            let bytes: Vec<u8> = (0..64).map(|_| next() as u8).collect();
            let mut fields = Vec::new();
            let mut offset = 0u32;
            for register in 0..(1 + next() % 4) as usize {
                let (ty, count) = (next() % 4, 1 + next() % 4);
                let size = component_size(ty);
                offset = offset.next_multiple_of(size);
                fields.push(PlacedField { offset, ty, count, register: register * 3 % shader::INPUT_REGISTERS });
                offset += size * count;
            }
            let loader = LoaderPlan { index: 0, offset: 0, stride: offset, size: offset, fields };
            let mut placed = [[f32::from_bits(next()); 4]; shader::INPUT_REGISTERS];
            let mut expected = placed;
            loader.place(&bytes, &mut placed);
            for field in &loader.fields {
                let size = component_size(field.ty) as usize;
                let mut value = [0.0f32, 0.0, 0.0, 1.0];
                for (i, slot) in value.iter_mut().enumerate().take(field.count as usize) {
                    let at = field.offset as usize + i * size;
                    *slot = component(&bytes[at..at + size], field.ty);
                }
                expected[field.register] = value;
            }
            let bits = |input: &[Vec4; shader::INPUT_REGISTERS]| input.as_flattened().iter().map(|v| v.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&placed), bits(&expected), "case {case}");
        }
    }

    /// a plan gives the same bits as packing the outputs and picking the varyings, for any output map and mask, missing values and NaNs too
    #[test]
    fn a_vertex_plan_picks_what_packing_did() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        let mut registers = vec![0u32; 0x300];
        for case in 0..20_000 {
            registers[REG_SHADER_OUTPUT_TOTAL] = next() % 9;
            for word in &mut registers[REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END] {
                // semantics, the unused 0x1F among them
                *word = u32::from_le_bytes(std::array::from_fn(|_| [0x1F, (next() % 24) as u8][(next() % 4 != 0) as usize]));
            }
            let mask = match case % 4 {
                0 => 0,
                1 => 0xFFFF,
                _ => next() & 0xFFFF,
            };
            let map = read_output_map(&registers);
            let plan = VertexPlan::new(&map, mask);
            let outputs: [Vec4; shader::OUTPUT_REGISTERS] = std::array::from_fn(|_| {
                std::array::from_fn(|_| match next() % 8 {
                    0 => f32::from_bits(0x7FC0_0000 | next() & 0x3F_FFFF),
                    1 => -0.0,
                    _ => next() as f32 / 1000.0 - 1000.0,
                })
            });
            let expected = picked_vertex(&map, &pack_outputs(&outputs, mask));
            assert_eq!(vertex_bits(&plan.vertex(&outputs)), vertex_bits(&expected), "case {case}, mask 0x{mask:04X}, map {map:?}");
        }
    }

    /// guest memory seen like the GPU sees it, physical VRAM and FCRAM translate to different virtual windows
    /// its first MBs lie in one piece like the linear heap and VRAM do, unless it's scattered
    #[derive(Clone)]
    struct ConsoleMemory {
        flat: Vec<u8>,
        rest: HashMap<u32, u8>,
        /// does slice hand out the flat bytes
        whole: bool,
    }

    impl Default for ConsoleMemory {
        fn default() -> ConsoleMemory {
            ConsoleMemory { flat: vec![0; 4 << 20], rest: HashMap::new(), whole: true }
        }
    }

    impl ConsoleMemory {
        /// memory nothing's in one piece of, for the paths that copy
        fn scattered() -> ConsoleMemory {
            ConsoleMemory { whole: false, ..ConsoleMemory::default() }
        }
    }

    impl GpuMemory for ConsoleMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            for (i, byte) in out.iter_mut().enumerate() {
                let at = addr + i as u32;
                *byte = self.flat.get(at as usize).copied().unwrap_or_else(|| self.rest.get(&at).copied().unwrap_or(0));
            }
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            for (i, &byte) in data.iter().enumerate() {
                let at = addr + i as u32;
                match self.flat.get_mut(at as usize) {
                    Some(flat) => *flat = byte,
                    None => {
                        self.rest.insert(at, byte);
                    }
                }
            }
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.slice_mut(addr, len).map(|slice| &*slice)
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            let at = addr as usize;
            if !self.whole || at + len > self.flat.len() {
                return None;
            }
            Some(&mut self.flat[at..at + len])
        }

        fn translate(&self, paddr: u32) -> u32 {
            match paddr {
                0x2000_0000.. => 0x1400_0000 + (paddr - 0x2000_0000),
                0x1800_0000..=0x185F_FFFF => 0x1F00_0000 + (paddr - 0x1800_0000),
                _ => paddr,
            }
        }
    }

    /// titles point the attribute base at the start of VRAM and reach their vertex data in FCRAM thru each loader's offset
    #[test]
    fn a_loader_offset_can_reach_another_memory_region() {
        let mut memory = ConsoleMemory::default();
        // vertex data at physical 0x20000100, virtual 0x14000100
        for (i, value) in [1.5f32, -2.0, 0.25, 1.0].iter().enumerate() {
            memory.write(0x1400_0100 + i as u32 * 4, &value.to_le_bytes());
        }

        let mut registers = vec![0u32; 0x300];
        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0xF; // attribute 0, four floats
        registers[REG_ATTRIBUTE_LOADER] = 0x0800_0100;
        registers[REG_ATTRIBUTE_LOADER + 2] = (1 << 28) | (16 << 16);
        let layout = VertexLayout::read(&registers);

        let input = fetch_vertex(&registers, &mut memory, 0x1800_0000, &layout, &[shader::ZERO; 16], 0);
        assert_eq!(input[0], [1.5, -2.0, 0.25, 1.0]);
    }

    /// a draw that keeps the last one's layout but moves its array or changes a fixed attribute reads its own vertices and values
    #[test]
    fn a_kept_input_plan_follows_the_draw() {
        let mut memory = ConsoleMemory::default();
        for (i, value) in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0].iter().enumerate() {
            memory.write(0x1400_0100 + i as u32 * 4, &value.to_le_bytes());
        }
        let mut registers = vec![0u32; 0x300];
        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0xF; // attribute 0, four floats
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 17; // attribute 1 fixed
        registers[REG_ATTRIBUTE_LOADER] = 0x100;
        registers[REG_ATTRIBUTE_LOADER + 2] = (1 << 28) | (16 << 16);
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10; // attribute 1 in v1
        let mut fixed = [shader::ZERO; 16];
        fixed[1] = [0.5; 4];

        let mut plans = Plans::default();
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[..2], [[1.0, 2.0, 3.0, 4.0], [0.5; 4]]);

        registers[REG_ATTRIBUTE_LOADER] = 0x110;
        fixed[1] = [0.25; 4];
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[..2], [[5.0, 6.0, 7.0, 8.0], [0.25; 4]]);
        assert_eq!(plans.keys.len(), 1);

        // two floats a vertex is another layout
        registers[REG_ATTRIBUTE_FORMAT_LOW] = 0x7;
        let plan = plans.update(&registers, &fixed);
        assert_eq!(plan.fetch(&mut memory, 0x2000_0000, 0)[0], [5.0, 6.0, 0.0, 1.0]);
        assert_eq!(plans.keys.len(), 2);
    }

    const COLOR: u32 = 0x1000;
    const DEPTH: u32 = 0x3000;

    /// the inverse of decode_float24, for normal values
    fn float24(value: f32) -> u32 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 23) & 0xFF) - 127 + 63;
        ((bits >> 31) << 23) | (exponent << 16) | ((bits >> 7) & 0xFFFF)
    }

    /// an 8x8 RGBA8 target w/ color writes on and a D24S8 buffer beside it
    fn rasterize_shaded<M: GpuMemory>(registers: &[u32], memory: &mut M, resources: &mut Resources, shaded: &[Vertex]) -> u32 {
        rasterize(registers, memory, resources, Vertices::Shaded(shaded)).unwrap_or(0)
    }

    /// B03: the scissor test keeping drawing inside its rectangle, both corners' pixels
    /// in, its y counted up from the window's bottom as the viewport's is, in software and
    /// on the GPU at every scale. Fire Emblem Awakening clips a line scrolling out of its
    /// text box with it.
    #[test]
    fn the_scissor_keeps_drawing_inside_its_rectangle() {
        let mut registers = target_registers();
        registers[REG_SCISSOR_MODE] = 3;
        registers[REG_SCISSOR_FIRST] = 2 | 1 << 16;
        registers[REG_SCISSOR_LAST] = 4 | 5 << 16;
        let check = |memory: &mut ConsoleMemory, what: &str| {
            let mut bytes = vec![0u8; 8 * 8 * 4];
            memory.read(COLOR, &mut bytes);
            for y in 0..8u32 {
                for x in 0..8u32 {
                    // memory's rows run down from the window's top
                    let at = crate::format::morton_offset(x, 7 - y, 8, 4) as usize;
                    let drawn = ColorFormat::Rgba8.decode(&bytes[at..at + 4]) == [255, 0, 0, 255];
                    let inside = (2..=4).contains(&x) && (1..=5).contains(&y);
                    assert_eq!(drawn, inside, "{what}: pixel ({x}, {y})");
                }
            }
        };
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources::default();
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        check(&mut memory, "software");
        #[cfg(feature = "vulkan")]
        for scale in [1, 4] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            assert_eq!(hardware.set_scale(scale), scale);
            let mut memory = ConsoleMemory::default();
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            check(&mut memory, &format!("GPU at {scale}x"));
        }
        // off, everything
        registers[REG_SCISSOR_MODE] = 0;
        let mut memory = ConsoleMemory::default();
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, RED));
        let mut bytes = vec![0u8; 8 * 8 * 4];
        memory.read(COLOR, &mut bytes);
        assert!(bytes.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]));
    }

    #[cfg(feature = "vulkan")]
    /// the resolution changed with the title running on (Gpu::restart_hardware_renderer): what
    /// the GPU drew comes down to memory, and the renderer at the new scale draws on from it as
    /// one that started at that scale does.
    #[test]
    fn the_resolution_changes_with_the_picture_kept() {
        let Ok(device) = hardware::own_device() else { return };
        let device = std::sync::Arc::new(device);
        let registers = target_registers();
        // the target's lower left half, drawn over the whole
        let half: Vec<Vertex> = cover(-0.5, RED)
            .into_iter()
            .zip([[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0]])
            .map(|(vertex, [x, y])| Vertex { clip: [x, y, -0.5, 1.0], ..vertex })
            .collect();
        let draw = |gpu: &mut crate::Gpu, memory: &mut ConsoleMemory, shaded: &[Vertex]| {
            rasterize_shaded(&registers, memory, &mut gpu.resources, shaded);
        };
        let read = |memory: &mut ConsoleMemory| {
            let mut bytes = vec![0u8; 8 * 8 * 4];
            memory.read(COLOR, &mut bytes);
            bytes
        };

        let mut fresh = crate::Gpu::default();
        let mut fresh_memory = ConsoleMemory::default();
        fresh.enable_hardware_renderer(4, Some(device.clone()), None).unwrap();
        draw(&mut fresh, &mut fresh_memory, &cover(-0.5, BLUE));
        draw(&mut fresh, &mut fresh_memory, &half);
        fresh.resources.hardware.as_mut().unwrap().flush(&mut fresh_memory).unwrap();
        let expected = read(&mut fresh_memory);
        assert!(expected.as_chunks::<4>().0.iter().any(|p| ColorFormat::Rgba8.decode(p) == [0, 0, 255, 255]), "some of the first draw shows");

        let mut gpu = crate::Gpu::default();
        let mut memory = ConsoleMemory::default();
        assert!(gpu.restart_hardware_renderer(&mut memory, 4, false, Some(device.clone()), None).is_err(), "no renderer to restart");
        gpu.enable_hardware_renderer(2, Some(device.clone()), None).unwrap();
        draw(&mut gpu, &mut memory, &cover(-0.5, BLUE));
        let name = gpu.restart_hardware_renderer(&mut memory, 4, false, Some(device), None).unwrap();
        assert!(name.contains("at 4x"), "{name}");
        assert_eq!(gpu.scale(), 4);
        assert!(read(&mut memory).as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [0, 0, 255, 255]), "the 2x picture came down to memory");
        draw(&mut gpu, &mut memory, &half);
        gpu.resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
        assert_eq!(read(&mut memory), expected);
    }

    fn target_registers() -> Vec<u32> {
        let mut registers = vec![0u32; 0x300];
        registers[REG_VIEWPORT_WIDTH] = float24(4.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
        registers[REG_COLOR_BUFFER_ADDRESS] = COLOR >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = DEPTH >> 3;
        registers[REG_DEPTH_BUFFER_FORMAT] = 3;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (7 << 12) | 1 << 24;
        registers[REG_COLOR_BUFFER_WRITE] = 0xF;
        registers[REG_DEPTH_STENCIL_WRITE] = 0x3;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8;
        registers[REG_LOGIC_OP] = 3;
        registers
    }

    /// a triangle covering the whole target at clip space depth z
    fn cover(z: f32, color: Vec4) -> Vec<Vertex> {
        [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
            .into_iter()
            .map(|[x, y]| Vertex { clip: [x, y, z, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
            .collect()
    }

    /// the fixed primitive mode: three vertices' outputs go into the
    /// geometry shader's uniforms, c0.. two to a vertex, and one run of its
    /// program, which emits them as they are, gives the triangle back.
    #[test]
    fn fixed_geometry_runs_once_per_primitive_over_uniforms() {
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_TOTAL] = 1; // two outputs a vertex
        registers[REG_GS_CONFIG] = 2 | 2 << 8; // fixed, three vertices, from c0
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mov = |destination: u32, uniform: u32| 0x13 << 26 | destination << 21 | (0x20 + uniform) << 12;
        let setemit = |vertex: u32, completes: u32| 0x2B << 26 | vertex << 24 | completes << 23;
        let mut program = Vec::new();
        for vertex in 0..3 {
            program.extend([setemit(vertex, (vertex == 2) as u32), mov(0, vertex * 2), mov(1, vertex * 2 + 1), 0x2A << 26]);
        }
        program.push(0x22 << 26);
        unit.program[..program.len()].copy_from_slice(&program);
        unit.prepare();

        let vertex_outputs = (0..3u32).map(|vertex| {
            let mut outputs = [shader::ZERO; 16];
            outputs[0] = [vertex as f32, 1.0, 0.5, 1.0];
            outputs[1] = [0.0, vertex as f32 / 4.0, 1.0, 1.0];
            outputs
        });
        let map = read_output_map(&registers);
        let vertices = fixed_geometry(&registers, &unit, &map, vertex_outputs);
        assert_eq!(vertices.len(), 3, "one triangle");
        for (index, vertex) in vertices.iter().enumerate() {
            assert_eq!(vertex.clip, [index as f32, 1.0, 0.5, 1.0], "position {index}");
            assert_eq!(vertex.color, [0.0, index as f32 / 4.0, 1.0, 1.0], "color {index}");
        }
    }

    fn pixels(memory: &mut ConsoleMemory) -> Vec<[u8; 4]> {
        (0..64)
            .map(|i| {
                let mut raw = [0u8; 4];
                memory.read(COLOR + i * 4, &mut raw);
                ColorFormat::Rgba8.decode(&raw)
            })
            .collect()
    }

    const RED: Vec4 = [1.0, 0.0, 0.0, 1.0];
    const GREEN: Vec4 = [0.0, 1.0, 0.0, 1.0];
    const BLUE: Vec4 = [0.0, 0.0, 1.0, 1.0];

    /// titles map depth w/ a scale of -1 so near is 1, and keep the nearer surface w/ a GREATER test against a buffer cleared to 0
    #[test]
    fn reversed_depth_keeps_the_nearer_surface() {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        // test on, GREATER, w/ writes
        registers[REG_DEPTH_COLOR_MASK] |= 1 | (6 << 4) | (1 << 12);

        let mut memory = ConsoleMemory::default();
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.2, RED));
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.8, GREEN));
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.3, BLUE));
        assert!(pixels(&mut memory).iter().all(|&p| p == [0, 255, 0, 255]));
    }

    #[test]
    fn the_stencil_test_masks_pixels() {
        let mut registers = target_registers();
        // stencil on, EQUAL, write mask 0xFF, reference 1, compare 0xFF
        registers[REG_STENCIL_TEST] = 1 | (2 << 4) | (0xFF << 8) | (1 << 16) | (0xFF << 24);
        let mut memory = ConsoleMemory::default();
        // half the samples hold a stencil of 1
        for sample in 0..32 {
            memory.write(DEPTH + sample * 4 + 3, &[1]);
        }
        let written = rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, RED));
        assert_eq!(written, 32);
    }

    /// w/ bit 0 of GPUREG_STENCIL_TEST clear the test always passes but its ops still change the stencil,
    /// like Star Fox 64 3D's shadow volumes need
    /// a draw marks where a later one testing it fills, on the CPU and GPU alike
    #[test]
    fn the_stencil_changes_with_its_test_off() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        // the lower left, its long edge through no pixel's center
        let triangle = [vertex(-1.0, -1.0), vertex(1.1, -1.0), vertex(-1.0, 1.1)];
        let mut alone = ConsoleMemory::default();
        rasterize_shaded(&target_registers(), &mut alone, &mut Resources::default(), &triangle);
        let expected = pixels(&mut alone);
        assert!(expected.contains(&[0; 4]) && expected.contains(&[255, 0, 0, 255]));

        #[cfg_attr(not(feature = "vulkan"), allow(unused_mut))]
        let mut renderers = vec![("the CPU", Resources::default())];
        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            renderers.push(("the GPU", Resources { hardware: Some(hardware.into()), ..Default::default() }));
        }
        for (renderer, mut resources) in renderers {
            let mut memory = ConsoleMemory::default();
            // the triangle w/ no colors and the test off, replacing the stencil w/ 1 where it draws
            let mut marking = target_registers();
            marking[REG_DEPTH_COLOR_MASK] = 0;
            marking[REG_STENCIL_TEST] = (1 << 4) | (0xFF << 8) | (1 << 16);
            marking[REG_STENCIL_OP] = 2 << 8;
            rasterize_shaded(&marking, &mut memory, &mut resources, &triangle);
            // then all of the target where the stencil is 1
            let mut testing = target_registers();
            testing[REG_STENCIL_TEST] = 1 | (2 << 4) | (1 << 16) | (0xFF << 24);
            rasterize_shaded(&testing, &mut memory, &mut resources, &cover(-0.5, RED));
            #[cfg(feature = "vulkan")]
            if let Some(hardware) = resources.hardware.as_mut() {
                hardware.flush(&mut memory).unwrap();
            }
            assert_eq!(pixels(&mut memory), expected, "{renderer}");
        }
    }

    /// an upside down buffer (bit 24 of its dimensions clear) gets in its first rows what the same draw puts in
    /// its last ones, and the same triangles cull
    #[test]
    fn a_buffer_upside_down_has_the_drawing_turned_over() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        // the lower left of the window, wound counterclockwise
        let triangle = [vertex(-1.0, -1.0), vertex(0.5, -1.0), vertex(-1.0, 0.25)];
        // which pixels it covers, row after row of memory
        let drawn = |flag: u32, cull: u32| {
            let mut registers = target_registers();
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (7 << 12) | flag;
            registers[REG_FACE_CULLING] = cull;
            let mut memory = ConsoleMemory::default();
            rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle);
            let pixels = pixels(&mut memory);
            let rows: Vec<Vec<bool>> =
                (0..8).map(|row| (0..8).map(|x| pixels[(crate::format::morton_offset(x, row, 8, 4) / 4) as usize] != [0; 4]).collect()).collect();
            rows
        };
        let upright = drawn(1 << 24, 0);
        assert!(upright.iter().flatten().filter(|&&on| on).count() > 8, "too little drawn to tell");
        assert!(upright[7].iter().any(|&on| on) && !upright[0].iter().any(|&on| on), "drawn at the bottom of the window");
        let turned: Vec<Vec<bool>> = upright.iter().rev().cloned().collect();
        assert_eq!(drawn(0, 0), turned);
        // keeping the counterclockwise ones keeps it either way up, keeping the clockwise ones drops it
        assert_eq!(drawn(1 << 24, 2), upright);
        assert_eq!(drawn(0, 2), turned);
        assert!(drawn(1 << 24, 1).iter().flatten().all(|&on| !on));
        assert!(drawn(0, 1).iter().flatten().all(|&on| !on));
    }

    /// a floor like triangle w/ its far corner behind the camera, the part in front of the camera covers everything above its near edge
    #[test]
    fn a_triangle_crossing_the_camera_is_clipped_not_dropped() {
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let vertex = |clip: Vec4| Vertex { clip, color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let triangle = [
            vertex([-1.0, -1.0, -0.5, 1.0]),
            vertex([1.0, -1.0, -0.5, 1.0]),
            vertex([0.0, 2.0, 0.5, -1.0]),
        ];
        let written = rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle);
        assert_eq!(written, 64);
    }

    #[test]
    fn the_color_mask_keeps_channels_it_does_not_write() {
        let mut registers = target_registers();
        registers[REG_DEPTH_COLOR_MASK] = 1 << 8; // red only
        let mut memory = ConsoleMemory::default();
        for i in 0..64 {
            let mut raw = [0u8; 4];
            ColorFormat::Rgba8.encode([10, 20, 30, 40], &mut raw);
            memory.write(COLOR + i * 4, &raw);
        }
        rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, [1.0, 1.0, 1.0, 1.0]));
        assert!(pixels(&mut memory).iter().all(|&p| p == [255, 20, 30, 40]));
    }

    /// the two triangles of a quad cover each pixel exactly once, along the diagonal they share too
    #[test]
    fn a_quad_covers_every_pixel_once() {
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let quad = [
            vertex(-1.0, -1.0),
            vertex(1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, 1.0),
        ];
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad), 64);
    }

    /// a draw big enough to be split over threads covers the same pixels, each once, that it would on one
    #[test]
    fn a_big_draw_split_over_threads_covers_every_pixel_once() {
        const BIG_COLOR: u32 = 0x10_0000;
        const BIG_DEPTH: u32 = 0x20_0000;
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(128.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(128.0);
        registers[REG_COLOR_BUFFER_ADDRESS] = BIG_COLOR >> 3;
        registers[REG_DEPTH_BUFFER_ADDRESS] = BIG_DEPTH >> 3;
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 256 | (255 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        let quad = [
            vertex(-1.0, -1.0),
            vertex(1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, -1.0),
            vertex(1.0, 1.0),
            vertex(-1.0, 1.0),
        ];
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad), 256 * 256);
        for i in 0..256 * 256 {
            let mut raw = [0u8; 4];
            memory.read(BIG_COLOR + i * 4, &mut raw);
            assert_eq!(ColorFormat::Rgba8.decode(&raw), [255, 0, 0, 255], "pixel {i}");
        }
    }

    /// culling keeps the winding the register asks for and drops the other
    #[test]
    fn face_culling_keeps_one_winding() {
        let vertex = |x: f32, y: f32| Vertex { clip: [x, y, -0.5, 1.0], color: RED, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 };
        // counterclockwise w/ y up
        let triangle = [vertex(-1.0, -1.0), vertex(3.0, -1.0), vertex(-1.0, 3.0)];
        for (mode, expected) in [(0, 64), (1, 0), (2, 64)] {
            let mut registers = target_registers();
            registers[REG_FACE_CULLING] = mode;
            let mut memory = ConsoleMemory::default();
            assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &triangle), expected, "mode {mode}");
        }
    }

    /// window y counts up from the bottom of the buffer, whose rows are stored top first
    /// a viewport over the upper half of an 8x8 buffer fills its first four rows in memory and leaves the rest alone
    #[test]
    fn a_viewport_offset_places_the_image_from_the_bottom() {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(2.0);
        registers[REG_VIEWPORT_XY] = 4 << 16;
        let mut memory = ConsoleMemory::default();
        assert_eq!(rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &cover(-0.5, RED)), 32);
        for row in 0..8 {
            for x in 0..8 {
                let index = crate::format::morton_offset(x, row, 8, 1);
                let mut raw = [0u8; 4];
                memory.read(COLOR + index * 4, &mut raw);
                let red = ColorFormat::Rgba8.decode(&raw) == [255, 0, 0, 255];
                assert_eq!(red, row < 4, "row {row}, column {x}");
            }
        }
    }

    #[test]
    fn clamp_to_border_reads_the_border_color() {
        let texture = |wrap: Wrap| BoundTexture {
            drawn: None,
            texels: vec![[0xFF; 4]; 8 * 8].into(),
            linear: false,
            wrap_s: wrap,
            wrap_t: wrap,
            width: 8,
            height: 8,
            border: RED,
            replacement: None,
            movie: None,
            levels: 1,
            lod: Lod::default(),
        };
        let white = [1.0; 4];
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, -1, 3), RED);
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, 3, 8), RED);
        assert_eq!(texture(Wrap::ClampToBorder).texel(0, 3, 3), white);
        assert_eq!(texture(Wrap::ClampToEdge).texel(0, -1, 3), white);
    }

    /// point sampling on a texel's edge takes the texel above the edge
    /// counted from the bottom, as the PICA rounds v before it flips it:
    /// Etrian Odyssey V's map overlay reads v = 1 as the bottom row.
    #[test]
    fn point_samples_on_a_texel_edge_round_up_from_the_bottom() {
        // rows top to bottom, one texel each
        let rows: [[u8; 4]; 4] = [[0, 0, 0, 255], [85, 0, 0, 255], [170, 0, 0, 255], [255, 0, 0, 255]];
        let texture = |wrap: Wrap| BoundTexture {
            drawn: None,
            texels: rows.to_vec().into(),
            linear: false,
            wrap_s: wrap,
            wrap_t: wrap,
            width: 1,
            height: 4,
            border: RED,
            replacement: None,
            movie: None,
            levels: 1,
            lod: Lod::default(),
        };
        let row = |index: usize| rows[index].map(|c| c as f32 / 255.0);
        let repeat = texture(Wrap::Repeat);
        assert_eq!(repeat.sample(0.0, 0.0), row(3));
        assert_eq!(repeat.sample(0.0, 0.5), row(1));
        assert_eq!(repeat.sample(0.0, 0.6), row(1));
        assert_eq!(repeat.sample(0.0, 1.0), row(3));
        assert_eq!(texture(Wrap::ClampToEdge).sample(0.0, 1.0), row(0));
        assert_eq!(texture(Wrap::ClampToBorder).sample(0.0, 1.0), RED);
    }

    /// a texture drawn at half its size samples the half size after it in
    /// memory, when GPUREG_TEXUNIT0_LOD lets it, the nearer size or a blend
    /// of the two, the bias moving the level, on the CPU and the GPU alike.
    #[test]
    fn a_minified_texture_samples_its_smaller_sizes() {
        const TEXTURE: u32 = 0x10000;
        // the 8x8 target, the texture across it once
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        // the biggest level, the bias in 256ths, if it blends, and the color it comes out
        let cases = [
            (0, 0, false, [255, 0, 0, 255]),
            (1, 0, false, [0, 255, 0, 255]),
            // levels of about 0.6 and 0.4
            (1, -102, false, [0, 255, 0, 255]),
            (1, -154, false, [255, 0, 0, 255]),
            (1, -128, true, [127, 127, 0, 255]),
        ];
        #[cfg_attr(not(feature = "vulkan"), allow(unused_mut))]
        let mut renderers = vec![("the CPU", Resources::default())];
        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            renderers.push(("the GPU", Resources { hardware: Some(hardware.into()), ..Default::default() }));
        }
        for (renderer, mut resources) in renderers {
            // 16x16 red, then 8x8 green, A, B, G and R a texel
            let mut memory = ConsoleMemory::default();
            memory.write(TEXTURE, &[0xFF, 0, 0, 0xFF].repeat(16 * 16));
            memory.write(TEXTURE + 16 * 16 * 4, &[0xFF, 0, 0xFF, 0].repeat(8 * 8));
            for (largest, bias, between, expected) in cases {
                let mut registers = target_registers();
                registers[REG_TEXTURE_CONFIG] = 1;
                registers[REG_TEXTURE0_DIMENSIONS] = 16 | (16 << 16);
                registers[REG_TEXTURE0_ADDRESS] = TEXTURE >> 3;
                registers[REG_TEXTURE0_PARAMETERS] = (between as u32) << 24;
                registers[REG_TEXTURE0_LOD] = largest << 16 | (bias as u32 & 0x1FFF);
                registers[0x0C0] = 0x3 | (0x3 << 16);
                for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                    registers[stage] = 0xF | (0xF << 16);
                }
                rasterize_shaded(&registers, &mut memory, &mut resources, &quad);
                #[cfg(feature = "vulkan")]
                if let Some(hardware) = resources.hardware.as_mut() {
                    hardware.flush(&mut memory).unwrap();
                }
                for pixel in pixels(&mut memory) {
                    let near = pixel.iter().zip(expected).all(|(&got, want)| got.abs_diff(want) <= 1);
                    assert!(near, "{renderer}, largest level {largest}, bias {bias}: {pixel:?}");
                }
            }
        }
    }

    /// inside a command list memory only changes where draws write, so a texture gets checked once,
    /// and again after a draw over it or in the next list
    #[test]
    fn textures_are_checked_once_a_list_unless_drawn_over() {
        let mut cache = TextureCache::default();
        let key = (0x1000, TextureFormat::Rgba8, 8, 8, 1);
        cache.begin_list();
        assert!(cache.checked(key, 256).is_none(), "never seen");
        cache.decoded(key, &[0x11; 256]);
        assert!(cache.checked(key, 256).is_some());
        cache.wrote(0x5000, 0x100);
        assert!(cache.checked(key, 256).is_some(), "a draw somewhere else");
        cache.wrote(0x1080, 0x10);
        assert!(cache.checked(key, 256).is_none(), "a draw over it");
        cache.decoded(key, &[0x11; 256]);
        assert!(cache.checked(key, 256).is_some(), "checked again after the draw");
        // buffers drawn into in turn, the one over it again after
        cache.wrote(0x5000, 0x100);
        assert!(cache.checked(key, 256).is_some(), "drawn over before it was checked");
        cache.wrote(0x1080, 0x10);
        assert!(cache.checked(key, 256).is_none(), "drawn over again");
        cache.begin_list();
        assert!(cache.checked(key, 256).is_none(), "a new list");
    }

    /// a few tiles of a texture rewritten (like a title animating sprites in an atlas) come out the same as the
    /// whole texture decoded again, in its smaller size too
    #[test]
    fn a_partly_changed_texture_decodes_as_a_whole_one_would() {
        for format in [TextureFormat::Etc1, TextureFormat::Etc1A4, TextureFormat::Rgba8] {
            let (width, height) = (32, 16);
            let size = (width * height * format.bits_per_pixel() / 8) as usize;
            // the half size after the whole
            let before: Vec<u8> = (0..size + size / 4).map(|i| (i * 7 % 251) as u8).collect();
            let mut after = before.clone();
            // the third tile of the second row, and the second of the half
            let tile = size / 8;
            let change = |bytes: &mut [u8]| bytes.iter_mut().for_each(|byte| *byte = byte.wrapping_mul(3).wrapping_add(1));
            change(&mut after[6 * tile..7 * tile]);
            change(&mut after[size + tile..size + 2 * tile]);
            let key = (0x1000, format, width, height, 2);
            let mut cache = TextureCache::default();
            let old = cache.decoded(key, &before).0;
            let updated = cache.decoded(key, &after).0;
            let whole = TextureCache::default().decoded(key, &after).0;
            assert_eq!(updated, whole, "{format:?}");
            // the fast decode of every size gives what sampling each texel does
            let sampled = TextureCache { fast: Some(false), ..TextureCache::default() }.decoded(key, &after).0;
            assert_eq!(sampled, whole, "{format:?} fast");
            let changed = old.iter().zip(updated.iter()).enumerate().filter(|(_, (a, b))| a != b);
            let mut levels = [false; 2];
            for (index, _) in changed {
                let (level, index, width) = match index as u32 {
                    index if index < width * height => (0, index, width),
                    index => (1, index - width * height, width / 2),
                };
                let (x, y) = (index % width, index / width);
                assert_eq!((x / 8, y / 8), [(2, 1), (1, 0)][level], "{format:?} changed outside the tile, at {x}, {y} of size {level}");
                levels[level] = true;
            }
            assert_eq!(levels, [true; 2], "{format:?} changed nothing in a size");
        }
    }

    #[test]
    fn the_texture_cache_notices_changed_bytes() {
        let mut cache = TextureCache::default();
        let key = (0x1000, TextureFormat::Rgba8, 8, 8, 1);
        let first = cache.decoded(key, &[0x11; 256]).0;
        let again = cache.decoded(key, &[0x11; 256]).0;
        assert!(Arc::ptr_eq(&first, &again));
        let changed = cache.decoded(key, &[0x22; 256]).0;
        assert_ne!(first[0], changed[0]);
    }

    /// a pixel centered on an edge goes to the triangle on its right, or above a flat edge,
    /// and a corner a hair off a center counts as on it
    #[test]
    fn edges_through_pixel_centers_follow_the_pica() {
        let registers = target_registers();
        let corner = |x: f32, y: f32| Vertex {
            clip: [x / 4.0 - 1.0, y / 4.0 - 1.0, -0.5, 1.0],
            color: RED,
            texcoords: [[0.0; 2]; 3],
            quaternion: [0.0, 0.0, 0.0, 1.0],
            view: [0.0; 3],
            texcoord0_w: 1.0,
        };
        for (left, right) in [(1.5, 3.5), (1.4999967, 3.499992)] {
            let quad = [(left, 1.5), (right, 1.5), (right, 3.5), (left, 1.5), (right, 3.5), (left, 3.5)];
            let mut memory = ConsoleMemory::default();
            rasterize_shaded(&registers, &mut memory, &mut Resources::default(), &quad.map(|(x, y)| corner(x, y)));
            // the rows as the window counts them, from the bottom
            let covered: Vec<(u32, u32)> = (0..8)
                .flat_map(|y| (0..8).map(move |x| (x, y)))
                .filter(|&(x, y)| {
                    let mut raw = [0u8; 4];
                    memory.read(COLOR + crate::format::morton_offset(x, 7 - y, 8, 4), &mut raw);
                    raw != [0; 4]
                })
                .collect();
            assert_eq!(covered, [(1, 1), (2, 1), (1, 2), (2, 2)]);
        }
    }

    /// a pixel whose center sits on an edge, or just beside a steep one, goes to the same triangle on the GPU as in software
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_covers_the_same_pixels() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;

        let mut seed = 1u32;
        let mut random = move |range: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % range
        };
        // corners on a 16th of a pixel, which every GPU places exactly, half of them on pixel centers
        let mut coordinate = || {
            let sixteenths = random(SIZE * 16 + 1);
            let sixteenths = if random(2) == 0 { sixteenths / 8 * 8 + 8 } else { sixteenths };
            (sixteenths as f32 / 16.0) / (SIZE as f32 / 2.0) - 1.0
        };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut differing = 0;
        // one at a time over a cleared buffer, so every edge shows
        for _ in 0..200 {
            let triangle: Vec<Vertex> = (0..3)
                .map(|_| Vertex {
                    clip: [coordinate(), coordinate(), -0.5, 1.0],
                    color: RED,
                    texcoords: [[0.0; 2]; 3],
                    quaternion: [0.0, 0.0, 0.0, 1.0],
                    view: [0.0; 3],
                    texcoord0_w: 1.0,
                })
                .collect();
            let cleared = vec![0u8; (SIZE * SIZE * 4) as usize];
            software.write(COLOR, &cleared);
            gpu.write(COLOR, &cleared);
            rasterize_shaded(&registers, &mut software, &mut Resources::default(), &triangle);
            rasterize_shaded(&registers, &mut gpu, &mut resources, &triangle);
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            differing += (0..SIZE * SIZE)
                .filter(|i| {
                    let (mut a, mut b) = ([0u8; 4], [0u8; 4]);
                    software.read(COLOR + i * 4, &mut a);
                    gpu.read(COLOR + i * 4, &mut b);
                    a != b
                })
                .count();
        }
        assert_eq!(differing, 0);
    }

    /// blending, color masks and logic ops come out on the GPU like in software,
    /// over draws one after another that each do something else,
    /// like draws sharing a pipeline do when the GPU sets that as it goes
    /// each draw covers a row of its own, so none blends over another's
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_blends_and_masks_like_the_cpu() {
        const REG_BLEND_COLOR: usize = 0x103;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        // a device w/o logic ops draws w/o them
        let logic_ops = hardware.logic_ops();
        let mut seed = 7u32;
        let mut random = move |range: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % range
        };
        let row = |k: u32, color: Vec4| -> Vec<Vertex> {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            let corner = |x: f32, y: f32| Vertex {
                clip: [x, y, -0.5, 1.0],
                color,
                texcoords: [[0.0; 2]; 3],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            };
            vec![corner(-1.0, bottom), corner(1.0, bottom), corner(1.0, top), corner(-1.0, bottom), corner(1.0, top), corner(-1.0, top)]
        };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        for round in 0..40 {
            let start: Vec<u8> = (0..64 * 4).map(|_| random(256) as u8).collect();
            software.write(COLOR, &start);
            gpu.write(COLOR, &start);
            // software blends in floats and truncates, GPUs round, so a blended row can be a step off, a logic op's not at all
            let mut steps = [0u8; 8];
            for (k, steps) in steps.iter_mut().enumerate() {
                let mut registers = target_registers();
                if !logic_ops || random(2) == 0 {
                    let (color, alpha) = (random(6), random(6));
                    let factors = [random(16), random(16), random(16), random(16)];
                    registers[REG_COLOR_OPERATION] = 0x100;
                    registers[REG_BLEND_FUNC] =
                        color | alpha << 8 | factors[0] << 16 | factors[1] << 20 | factors[2] << 24 | factors[3] << 28;
                    registers[REG_BLEND_COLOR] = random(1 << 16) << 16 | random(1 << 16);
                    *steps = 1;
                } else {
                    registers[REG_COLOR_OPERATION] = 0;
                    registers[REG_LOGIC_OP] = random(16);
                }
                registers[REG_DEPTH_COLOR_MASK] = random(16) << 8;
                // a quarter above a byte, software truncates and the GPU rounds to the same byte
                let color = std::array::from_fn(|_| (random(255) as f32 + 0.25) / 255.0);
                rasterize_shaded(&registers, &mut software, &mut Resources::default(), &row(k as u32, color));
                rasterize_shaded(&registers, &mut gpu, &mut resources, &row(k as u32, color));
            }
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            for (y, &steps) in steps.iter().enumerate() {
                for x in 0..8 {
                    let at = COLOR + crate::format::morton_offset(x, 7 - y as u32, 8, 4);
                    let (mut a, mut b) = ([0u8; 4], [0u8; 4]);
                    software.read(at, &mut a);
                    gpu.read(at, &mut b);
                    let off = a.iter().zip(&b).map(|(p, q)| p.abs_diff(*q)).max().unwrap_or(0);
                    assert!(off <= steps, "round {round}, row {y} is off by {off}, {a:?} against {b:?}");
                }
            }
        }
    }

    /// draws in a row in one batch read their own uniforms, whether they're the last draw's or not,
    /// the ones the combiners take when the CPU placed the vertices and the vertex shader's when the GPU shades
    /// them, and so does a draw like the last one in the batch b4
    #[cfg(feature = "vulkan")]
    #[test]
    fn draws_in_a_row_read_their_own_uniforms() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        // the position from v0 and the color from c0
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0x00), mov(1, 0x20), 0x22 << 26]);
        unit.prepare();
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        // the first combiner stage takes the vertex color or its constant, the others hand it on
        for base in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = 0x000F_000F;
        }
        let colors = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]];
        // a row each, w/ the last row's color now and then, the last being the first
        let picks = [1, 0, 1, 0, 2, 2, 1, 1];
        let corners = |k: usize| {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            [(-1.0, bottom), (1.0, bottom), (1.0, top), (-1.0, bottom), (1.0, top), (-1.0, top)]
        };
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        for shaded in [false, false, true, true] {
            let mut software = ConsoleMemory::default();
            let mut gpu = ConsoleMemory::default();
            for memory in [&mut software, &mut gpu] {
                memory.write(COLOR, &[0; 64 * 4]);
            }
            for (k, &pick) in picks.iter().enumerate() {
                let color = colors[pick];
                if shaded {
                    registers[0x0C0] = 0;
                    unit.float_uniforms[0] = color;
                    let inputs: Vec<_> = corners(k)
                        .iter()
                        .map(|&(x, y)| {
                            let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                            input[0] = [x, y, -0.5, 1.0];
                            input
                        })
                        .collect();
                    let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
                    rasterize(&registers, &mut software, &mut Resources::default(), vertices);
                    rasterize(&registers, &mut gpu, &mut resources, vertices);
                } else {
                    registers[0x0C0] = 0x000E_000E;
                    registers[0x0C3] = u32::from_le_bytes(color.map(|c| (c * 255.0) as u8));
                    let vertices: Vec<Vertex> = corners(k)
                        .iter()
                        .map(|&(x, y)| Vertex {
                            clip: [x, y, -0.5, 1.0],
                            color: [1.0; 4],
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect();
                    rasterize_shaded(&registers, &mut software, &mut Resources::default(), &vertices);
                    rasterize_shaded(&registers, &mut gpu, &mut resources, &vertices);
                }
            }
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            let (mut a, mut b) = ([0u8; 64 * 4], [0u8; 64 * 4]);
            software.read(COLOR, &mut a);
            gpu.read(COLOR, &mut b);
            assert!(a.chunks(4).all(|pixel| pixel != [0; 4]), "every pixel drawn, shaded {shaded}");
            assert!(a == b, "shaded {shaded}, {a:?} against {b:?}");
        }
    }

    /// draws big enough that the ring passes RING_FLUSH,
    /// so the batch gets handed over at the start of a draw whose uniform and shading words equal the draw b4's,
    /// still read their own words
    #[cfg(feature = "vulkan")]
    #[test]
    fn uniforms_survive_a_ring_flush_between_draws() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0x00), mov(1, 0x20), 0x22 << 26]);
        // left unprepared, so all 16 input registers are staged, 256 bytes a vertex, and 65536 vertices take 16 MB of the ring each draw
        let mut registers = target_registers();
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        for base in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = 0x000F_000F;
        }
        // the vertex color times a constant, only the uniform block carries it, so a block read from the wrong place shows
        registers[0x0C0] = 0x00E0_00E0;
        registers[0x0C2] = 0x0001_0001;
        registers[0x0C3] = 0xFF80_40C0;
        let colors = [[1.0, 0.5, 0.25, 1.0], [0.5, 1.0, 0.75, 1.0], [0.25, 0.5, 1.0, 1.0]];
        // runs of the same color, so a draw after a flush has the words of the one b4 it
        let picks = [1, 1, 1, 0, 0, 0, 2, 2];
        let corners = |k: usize| {
            let (bottom, top) = (k as f32 / 4.0 - 1.0, (k + 1) as f32 / 4.0 - 1.0);
            [(-1.0, bottom), (1.0, bottom), (1.0, top), (-1.0, bottom), (1.0, top), (-1.0, top)]
        };
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut software = ConsoleMemory::default();
        let mut gpu = ConsoleMemory::default();
        for memory in [&mut software, &mut gpu] {
            memory.write(COLOR, &[0; 64 * 4]);
        }
        let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 65536];
        let order: Vec<usize> = (0..6).collect();
        for (k, &pick) in picks.iter().enumerate() {
            unit.float_uniforms[0] = colors[pick];
            for (input, &(x, y)) in inputs.iter_mut().zip(&corners(k)) {
                input[0] = [x, y, -0.5, 1.0];
            }
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: Some(&order) };
            rasterize(&registers, &mut software, &mut Resources::default(), vertices);
            assert!(rasterize(&registers, &mut gpu, &mut resources, vertices).is_some());
        }
        resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
        let (mut a, mut b) = ([0u8; 64 * 4], [0u8; 64 * 4]);
        software.read(COLOR, &mut a);
        gpu.read(COLOR, &mut b);
        assert!(a.chunks(4).all(|pixel| pixel != [0; 4]), "every pixel drawn");
        assert!(a == b, "{a:?} against {b:?}");
    }

    /// the GPU has the CPU's reads of the depth it draws ask for it first, once till guest memory gets it, and again after
    /// the color buffer the same draws go to is read as memory holds it, writes over either ask the same way
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_guards_what_it_draws() {
        struct Guarded<'a>(&'a mut ConsoleMemory, Vec<(u32, u32)>, Vec<(u32, u32)>);
        impl GpuMemory for Guarded<'_> {
            fn read(&mut self, addr: u32, out: &mut [u8]) {
                self.0.read(addr, out)
            }
            fn write(&mut self, addr: u32, data: &[u8]) {
                self.0.write(addr, data)
            }
            fn guard(&mut self, addr: u32, len: u32) {
                self.1.push((addr, len))
            }
            fn guard_writes(&mut self, addr: u32, len: u32) {
                self.2.push((addr, len))
            }
        }
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        // depth written, w/ no test
        registers[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        let mut memory = ConsoleMemory::default();
        let mut guarded = Guarded(&mut memory, Vec::new(), Vec::new());
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        // the whole 8 by 8 depth buffer, of four bytes a pixel
        assert_eq!(guarded.1, [(DEPTH, 8 * 8 * 4)]);
        assert_eq!(guarded.2, [(COLOR, 8 * 8 * 4), (DEPTH, 8 * 8 * 4)]);
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        assert_eq!((guarded.1.len(), guarded.2.len()), (1, 2));
        resources.hardware.as_mut().unwrap().flush(&mut guarded).unwrap();
        // depth memory the next draw writes over
        guarded.0.write(DEPTH, &[0xFF; 8 * 8 * 4]);
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, GREEN));
        assert_eq!((guarded.1.len(), guarded.2.len()), (2, 4));

        // what the CPU's read brings back is the depth, the color stays as memory had it, red from the flush
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.sync_depth(&mut memory, COLOR, DEPTH + 8 * 8 * 4 - COLOR).unwrap();
        assert!(pixels(&mut memory).iter().all(|&p| p == [255, 0, 0, 255]));
        let mut depth = [0u8; 8 * 8 * 4];
        memory.read(DEPTH, &mut depth);
        // the stencil byte stays, nothing wrote it
        assert!(depth.as_chunks::<4>().0.iter().all(|sample| sample[..3] != [0xFF; 3]), "the depth drawn came back");
    }

    /// fog mixes into what the combiners made by the fragment's depth, on the GPU like the software path does it
    #[test]
    fn fog_mixes_in_by_depth() {
        let mut registers = target_registers();
        // a z buffer, depth 0.5 at clip z -0.5
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_VIEWPORT_DEPTH_NEAR] = float24(0.0);
        registers[crate::fog::REG_MODE] |= 5;
        registers[crate::fog::REG_COLOR] = 0x00_80_40_20;
        let mut resources = Resources::default();
        // a factor falling from 1 to 0 across the table, a half at 0.5
        for entry in 0..crate::fog::ENTRIES as u32 {
            let factor = (2048 - entry * 16).min(2047);
            resources.fog_table.write(&mut registers, (factor << 13) | (0x2000 - 16));
        }
        let mut memory = ConsoleMemory::default();
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        assert!(pixels(&mut memory).iter().all(|&p| p == [143, 32, 64, 255]), "{:?}", pixels(&mut memory)[0]);

        #[cfg(feature = "vulkan")]
        if let Ok(hardware) = hardware::Hardware::new() {
            let mut gpu = ConsoleMemory::default();
            resources.hardware = Some(hardware.into());
            rasterize_shaded(&registers, &mut gpu, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            assert!(pixels(&mut gpu).iter().all(|&p| p == [143, 32, 64, 255]), "{:?}", pixels(&mut gpu)[0]);
        }
    }

    /// gas adds up a density and how much of it the depth behind it lets thru, which a later draw looks up in the fog's
    /// table for its alpha, on the GPU like in software, at every scale
    #[test]
    fn gas_makes_an_alpha_of_the_depth_behind_it() {
        // a pixel's depth, three quarters on the left half of the buffer and a quarter on the right
        let depth_at = |x: u32| if x < 4 { 0xC0_0000u32 } else { 0x40_0000 };
        let run = |mut resources: Resources| {
            let mut memory = ConsoleMemory::default();
            for y in 0..8 {
                for x in 0..8 {
                    // the stencil byte isn't depth
                    let sample = 0x5A00_0000 | depth_at(x);
                    memory.write(DEPTH + crate::format::morton_offset(x, y, 8, 4), &sample.to_le_bytes());
                }
            }
            let mut registers = target_registers();
            registers[REG_DEPTHMAP_ENABLE] = 1;
            registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
            registers[REG_VIEWPORT_DEPTH_NEAR] = float24(0.0);
            // a scale of 1, what lies in front of the surface counts
            registers[REG_COLOR_OPERATION] = 0x101;
            registers[0x126] = 3 << 24 | 0x100;
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.25, [0.5, 0.0, 0.0, 1.0]));
            #[cfg(feature = "vulkan")]
            if let Some(hardware) = resources.hardware.as_mut() {
                hardware.flush(&mut memory).unwrap();
            }
            let sums = pixels(&mut memory);

            // the sums as texture 0, into a table falling from 1 to 0
            const SHADED: u32 = 0x5000;
            registers[REG_COLOR_OPERATION] = 0x100;
            registers[REG_BLEND_FUNC] = 0x0101_0000;
            registers[REG_COLOR_BUFFER_ADDRESS] = SHADED >> 3;
            registers[REG_TEXTURE_CONFIG] = 1;
            registers[REG_TEXTURE0_DIMENSIONS] = 8 << 16 | 8;
            registers[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
            registers[0x0F8] = 0x030E_030E;
            registers[0x0FB] = 0xFFFF_FFFF;
            // times a half, which leaves the alpha between two bytes where the GPU's last bit of precision cannot tell
            registers[0x0E4] = 0x3800;
            registers[crate::fog::REG_MODE] = 0xF;
            for entry in 0..crate::fog::ENTRIES as u32 {
                resources.fog_table.write(&mut registers, ((2048 - entry * 16).min(2047) << 13) | (0x2000 - 16));
            }
            let mut corners = cover(-0.25, RED);
            for vertex in &mut corners {
                vertex.texcoords[0] = [vertex.clip[0] * 0.5 + 0.5, vertex.clip[1] * 0.5 + 0.5];
            }
            rasterize_shaded(&registers, &mut memory, &mut resources, &corners);
            #[cfg(feature = "vulkan")]
            if let Some(hardware) = resources.hardware.as_mut() {
                hardware.flush(&mut memory).unwrap();
            }
            let shaded: Vec<[u8; 4]> = (0..64)
                .map(|i| {
                    let mut raw = [0u8; 4];
                    memory.read(SHADED + i * 4, &mut raw);
                    ColorFormat::Rgba8.decode(&raw)
                })
                .collect();
            (sums, shaded)
        };

        let (sums, shaded) = run(Resources::default());
        for x in 0..8 {
            let at = crate::format::morton_offset(x, 3, 8, 1) as usize;
            // half a density, half of which the surface a half behind it lets thru, one a hair behind it next to nothing
            let expected = if x < 4 { ([0, 63, 0, 127], 223) } else { ([0, 0, 0, 127], 254) };
            assert_eq!((sums[at], shaded[at][3]), expected, "{x}");
        }

        #[cfg(feature = "vulkan")]
        for scale in 1..=3 {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.set_scale(scale);
            let mut resources = Resources::default();
            resources.hardware = Some(hardware.into());
            assert_eq!(run(resources), (sums.clone(), shaded.clone()), "scale {scale}");
        }
    }

    /// the target at another size, the viewport over all of it
    fn sized(registers: &mut [u32], width: u32, height: u32) {
        registers[REG_VIEWPORT_WIDTH] = float24(width as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(height as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = width | ((height - 1) << 12) | 1 << 24;
    }

    /// a fill over every row the GPU drew leaves the buffer as memory holds it,
    /// and the next draw there has the CPU's writes ask first again
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_over_all_that_was_drawn_guards_the_next_draw_again() {
        struct Guarded<'a>(&'a mut ConsoleMemory, Vec<(u32, u32)>);
        impl GpuMemory for Guarded<'_> {
            fn read(&mut self, addr: u32, out: &mut [u8]) {
                self.0.read(addr, out)
            }
            fn write(&mut self, addr: u32, data: &[u8]) {
                self.0.write(addr, data)
            }
            fn guard_writes(&mut self, addr: u32, len: u32) {
                self.1.push((addr, len))
            }
        }
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        // the window's top half, the first rows of memory
        registers[REG_VIEWPORT_XY] = 8 << 16;
        registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
        let mut memory = ConsoleMemory::default();
        let mut guarded = Guarded(&mut memory, Vec::new());
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, RED));
        assert_eq!(guarded.1, [(COLOR, 256)]);
        let fill = [0u8; 256];
        guarded.0.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&registers, &mut guarded, &mut resources, &cover(-0.5, GREEN));
        assert_eq!(guarded.1, [(COLOR, 256), (COLOR, 256)]);
    }

    /// a buffer drawn over rows a fill left of a taller one, which still has other rows drawn, is the one a transfer of those rows reads
    #[cfg(feature = "vulkan")]
    #[test]
    fn rows_drawn_after_a_fill_come_from_the_buffer_that_drew_them() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut tall = target_registers();
        sized(&mut tall, 8, 16);
        tall[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        let mut short = target_registers();
        // a depth buffer of its own keeps it apart from the taller one
        short[REG_DEPTH_COLOR_MASK] |= 1 << 12;
        short[REG_DEPTH_BUFFER_ADDRESS] = 0x5000 >> 3;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&tall, &mut memory, &mut resources, &cover(-0.5, RED));
        let fill = [0u8; 256];
        memory.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&short, &mut memory, &mut resources, &cover(-0.5, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        // a texture of those rows gets copied from the shorter buffer on the GPU, one over both comes from memory
        let texture = |height| DrawnTexture { addr: COLOR, width: 8, height, format: ColorFormat::Rgba8 };
        assert!(hardware.holds(&texture(8)));
        assert!(!hardware.holds(&texture(16)));
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            input_height: 8,
            output_width: 8,
            output_height: 8,
            copy: (8, 8),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
            keep_alpha: false,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        hardware.flush(&mut memory).unwrap();
        let mut out = [0u8; 256];
        memory.read(OUTPUT, &mut out);
        assert!(out.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [0, 255, 0, 255]));
    }

    /// memory written over rows a fill cleared of a buffer still drawn elsewhere (a DMA after the GPU was synced)
    /// is what a texture of those rows shows, and what the buffer holds once used again
    #[cfg(feature = "vulkan")]
    #[test]
    fn rows_written_after_a_fill_reach_textures_and_the_buffer() {
        const OUTPUT: u32 = 0x10_0000;
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut registers = target_registers();
            sized(&mut registers, 8, 16);
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            let fill = [0u8; 256];
            memory.write(COLOR, &fill);
            let hardware = resources.hardware.as_mut().unwrap();
            hardware.filled(COLOR, &fill).unwrap();
            hardware.sync(&mut memory, COLOR, 256).unwrap();
            let mut green = [0u8; 4];
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            memory.write(COLOR, &green.repeat(64));
            let texture = DrawnTexture { addr: COLOR, width: 8, height: 8, format: ColorFormat::Rgba8 };
            assert!(!hardware.holds(&texture), "the texture comes from memory");
            // the rest of the drawing comes down, and the buffer is used again
            hardware.sync(&mut memory, COLOR + 256, 256).unwrap();
            let transfer = hardware::Transfer {
                input: COLOR,
                output: OUTPUT,
                input_width: 8,
                input_height: 16,
                output_width: 8,
                output_height: 16,
                copy: (8, 16),
                scale: (1, 1),
                flip: false,
                input_linear: false,
                output_tiled: false,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
                keep_alpha: false,
            };
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
            hardware.flush(&mut memory).unwrap();
            let mut out = [0u8; 512];
            memory.read(OUTPUT, &mut out);
            let pixels: Vec<[u8; 4]> = out.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)).collect();
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 64, "the rows written are green");
            assert_eq!(pixels.iter().filter(|&&p| p == [255, 0, 0, 255]).count(), 64, "the rows drawn stay red");
        }
    }

    /// a buffer written back for a read that couldn't copy it on the GPU (like a texture of it narrower than it
    /// was drawn) still gets copied on the GPU for a texture of it, at the scale it was drawn,
    /// while memory holds what it wrote, and comes from memory once the CPU writes there
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_written_back_unchanged_is_still_copied_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        sized(&mut registers, 8, 16);
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        let texture = DrawnTexture { addr: COLOR, width: 8, height: 16, format: ColorFormat::Rgba8 };
        assert!(hardware.holds(&texture));
        hardware.sync(&mut memory, COLOR, 512).unwrap();
        assert!(!hardware.holds(&texture), "memory has it");
        assert!(hardware.holds_unchanged(&mut memory, &texture), "the image is still memory's");
        let mut green = [0u8; 4];
        ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
        memory.write(COLOR, &green);
        assert!(!hardware.holds_unchanged(&mut memory, &texture), "the CPU wrote over it");
    }

    /// a buffer written back and unchanged since that a unit reads w/ smaller sizes after it comes from memory,
    /// which has them, not from the GPU's copy of the one size
    /// drawn at half its size, it shows the half size memory holds
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_written_back_read_with_smaller_sizes_comes_from_memory() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const BUFFER: u32 = 0x10000;
        let mut drawing = target_registers();
        sized(&mut drawing, 16, 16);
        drawing[REG_COLOR_BUFFER_ADDRESS] = BUFFER >> 3;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&drawing, &mut memory, &mut resources, &cover(-0.5, RED));
        resources.hardware.as_mut().unwrap().sync(&mut memory, BUFFER, 16 * 16 * 4).unwrap();
        // the half size after it, green
        let mut green = [0u8; 4];
        ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
        memory.write(BUFFER + 16 * 16 * 4, &green.repeat(8 * 8));

        // the 8x8 target, the buffer across it once with both sizes
        let mut sampling = target_registers();
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = 16 | (16 << 16);
        sampling[REG_TEXTURE0_ADDRESS] = BUFFER >> 3;
        sampling[REG_TEXTURE0_LOD] = 1 << 16;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
        resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
        assert!(pixels(&mut memory).iter().all(|&p| p == [0, 255, 0, 255]), "{:?}", pixels(&mut memory)[0]);
    }

    /// a narrower buffer drawn over rows a fill left of a wider one doesn't cost the wider one the rows it drew
    /// elsewhere (memory lacks them) when it's used again
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_used_again_keeps_the_rows_it_drew() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut wide = target_registers();
        sized(&mut wide, 16, 16);
        let narrow = target_registers();
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&wide, &mut memory, &mut resources, &cover(-0.5, RED));
        // its first row of tiles, 8 rows of 16 pixels
        let fill = [0u8; 512];
        memory.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
        rasterize_shaded(&narrow, &mut memory, &mut resources, &cover(-0.5, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 16,
            input_height: 16,
            output_width: 16,
            output_height: 16,
            copy: (16, 16),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
            keep_alpha: false,
        };
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        hardware.sync(&mut memory, COLOR + 512, 512).unwrap();
        let mut rest = [0u8; 512];
        memory.read(COLOR + 512, &mut rest);
        assert!(rest.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rows it drew stay red");
    }

    /// a fill over the first rows of a buffer the GPU drew leaves only the rest of the drawing to come down,
    /// so a buffer of another shape over the filled rows doesn't get it written back first
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_leaves_only_the_rest_of_the_drawing() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        // eight by sixteen, two rows of tiles
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let fill = [0x11u8, 0x22, 0x33, 0x44].repeat(64);
        memory.write(COLOR, &fill);
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.filled(COLOR, &fill).unwrap();
        let mut rest = [0u8; 256];
        hardware.sync(&mut memory, COLOR, 256).unwrap();
        memory.read(COLOR + 256, &mut rest);
        assert_eq!(rest, [0; 256], "nothing over the filled rows had to come down");
        hardware.sync(&mut memory, COLOR + 256, 256).unwrap();
        memory.read(COLOR + 256, &mut rest);
        assert!(rest.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rest of the drawing does");
        let mut first = [0u8; 256];
        memory.read(COLOR, &mut first);
        assert_eq!(first[..], fill[..], "and the fill stays");
    }

    /// a fill over the start of a buffer the GPU drew, in a pattern its pixels can't take,
    /// doesn't make the drawing come down then (that waits for the GPU)
    /// once it does come down, the bytes the fill wrote stay, even the ones the fill left as memory held them
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_fill_over_part_of_a_drawing_leaves_the_rest_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&target_registers(), &mut memory, &mut resources, &cover(-0.5, RED));
        // a three byte pattern of zeros, as memory held them, over 100 bytes
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.before_fill(&mut memory, COLOR, 100, 3).unwrap();
        memory.write(COLOR, &[0; 100]);
        hardware.filled(COLOR, &[0; 100]).unwrap();
        let mut all = [0u8; 256];
        memory.read(COLOR, &mut all);
        assert_eq!(all, [0; 256], "the drawing came down for the fill");
        hardware.sync(&mut memory, COLOR, 256).unwrap();
        memory.read(COLOR, &mut all);
        assert_eq!(all[..100], [0; 100], "the fill stays");
        assert!(all[100..].as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "the rest of the drawing comes down");
    }

    /// point samples on a texel's edge, v = 1 included, take the texel the PICA picks under
    /// OpenGL ES as on the CPU, at each wrap: Etrian Odyssey V's map overlay reads its icon
    /// atlas at v = 1 for the transparent bottom row.
    #[cfg(feature = "gles")]
    #[test]
    fn point_samples_on_texel_edges_match_the_cpu_under_gles() {
        let gles = match gles::Gles::new() {
            Ok(gles) => gles,
            Err(error) => {
                eprintln!("no OpenGL ES here, skipped: {error}");
                return;
            }
        };
        const TEXTURE: u32 = 0x8_0000;
        const SIZE: u32 = 8;
        // REPEAT, CLAMP_TO_EDGE and CLAMP_TO_BORDER, both ways, as GPUREG_TEXUNIT0_PARAM has them
        const WRAPS: [u32; 3] = [2, 0, 1];
        let texels: Vec<u8> = (0..SIZE * SIZE * 4).map(|i| (i * 37 + i / 7) as u8 | 1).collect();
        let mut sampling = target_registers();
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = SIZE | (SIZE << 16);
        sampling[REG_TEXTURE0_ADDRESS] = TEXTURE >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }
        let mut gpu = Resources { hardware: Some(gles.into()), ..Default::default() };
        let mut gpu_memory = ConsoleMemory::default();
        gpu_memory.write(TEXTURE, &texels);
        for wrap in WRAPS {
            // the border color, opaque blue, where the unit clamps to it
            sampling[REG_TEXTURE0_BORDER_COLOR] = 0xFF00_0000 | 0xFF << 16;
            sampling[REG_TEXTURE0_PARAMETERS] = wrap << 8 | wrap << 12;
            for v in [0.0, 0.125, 0.25, 0.5, 0.875, 1.0] {
                let mut quad = cover(-0.5, [1.0; 4]);
                for vertex in &mut quad {
                    vertex.texcoords[0] = [0.3, v];
                }
                let mut cpu_memory = ConsoleMemory::default();
                cpu_memory.write(TEXTURE, &texels);
                rasterize_shaded(&sampling, &mut cpu_memory, &mut Resources::default(), &quad);
                rasterize_shaded(&sampling, &mut gpu_memory, &mut gpu, &quad);
                gpu.hardware.as_mut().unwrap().flush(&mut gpu_memory).unwrap();
                let read = |memory: &mut ConsoleMemory| {
                    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
                    memory.read(COLOR, &mut pixels);
                    pixels
                };
                assert_eq!(read(&mut gpu_memory), read(&mut cpu_memory), "wrap {wrap}, v = {v}");
            }
        }
    }

    /// a texture reaching past the rows of the buffer drawn into it, as its
    /// sides are powers of two, samples the same from a copy the GPU makes,
    /// without the buffer coming down first, as from memory once it has the
    /// buffer, the rows past the buffer as memory holds them either way.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_reaching_past_a_drawing_samples_like_memory() {
        let (Ok(first), Ok(second)) = (hardware::Hardware::new(), hardware::Hardware::new()) else { return };
        const SIZE: u32 = 32;
        const TARGET: u32 = 0x10_0000;
        // a buffer half as tall as the texture drawn into
        let mut drawing = target_registers();
        drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 4.0);
        drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE / 2 - 1) << 12) | 1 << 24;
        let mut sampling = target_registers();
        sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        sampling[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        sampling[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        sampling[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = SIZE | (SIZE << 16);
        sampling[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }

        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let triangles: Vec<Vec<Vertex>> = (0..30)
            .map(|_| {
                let color = [random(), random(), random(), 1.0];
                (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -random(), 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect()
            })
            .collect();
        // the rows past the buffer, whatever memory holds there
        let past: Vec<u8> = (0..SIZE * SIZE / 2 * 4).map(|_| (random() * 256.0) as u8).collect();
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();

        let mut results = Vec::new();
        for (hardware, back_first) in [(first, false), (second, true)] {
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            memory.write(COLOR + SIZE * SIZE / 2 * 4, &past);
            for triangle in &triangles {
                rasterize_shaded(&drawing, &mut memory, &mut resources, triangle);
            }
            if back_first {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            if !back_first {
                let mut drawn = vec![0u8; (SIZE * SIZE / 2 * 4) as usize];
                memory.read(COLOR, &mut drawn);
                assert!(drawn.iter().all(|&b| b == 0), "the drawing came down for the texture");
            }
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut sampled = vec![0u8; (SIZE * SIZE * 4) as usize];
            memory.read(TARGET, &mut sampled);
            results.push(sampled);
        }
        assert!(results[0] == results[1], "the copy samples as memory does");
        let colors: std::collections::HashSet<&[u8]> = results[0].chunks(4).collect();
        assert!(colors.len() > 8, "only {} colors", colors.len());
    }

    /// a transfer out of the last rows of a buffer the GPU drew stays on the GPU when its output lies over the
    /// buffer's first rows, which it doesn't read, like Monster Hunter 3 Ultimate's bottom screen does
    /// over rows it reads, the CPU does it in order
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_transfer_over_rows_it_does_not_read_stays_on_the_gpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        // eight by sixteen, two rows of tiles
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = |input: u32, output: u32| hardware::Transfer {
            input,
            output,
            input_width: 8,
            input_height: 8,
            output_width: 8,
            output_height: 8,
            copy: (8, 8),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
            keep_alpha: false,
        };
        // the second row of tiles to a plain buffer over the first
        assert!(hardware.display_transfer(&mut memory, &transfer(COLOR + 256, COLOR)).unwrap(), "the CPU did it");
        hardware.flush(&mut memory).unwrap();
        let mut out = [0u8; 256];
        memory.read(COLOR, &mut out);
        assert!(out.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]));
        // over the rows it reads
        assert!(!hardware.display_transfer(&mut memory, &transfer(COLOR + 256, COLOR + 384)).unwrap());
    }

    /// a texture copy of whole rows of tiles out of a buffer the GPU drew is
    /// done on the GPU and leaves memory holding the same bytes the CPU's
    /// copy would, as Fire Emblem Awakening copies its scene for depth of
    /// field. a copy of part of a row of tiles goes to the CPU.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_copy_of_a_buffer_the_gpu_drew_stays_on_the_gpu() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        // eight by sixteen, two rows of tiles
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        let size = 8 * 16 * 4;
        assert!(!hardware.texture_copy(&mut memory, COLOR, OUTPUT, 100).unwrap(), "part of a row of tiles");
        assert!(hardware.texture_copy(&mut memory, COLOR, OUTPUT, size).unwrap(), "the CPU did it");
        hardware.flush(&mut memory).unwrap();
        let (mut input, mut output) = (vec![0u8; size as usize], vec![0u8; size as usize]);
        memory.read(COLOR, &mut input);
        memory.read(OUTPUT, &mut output);
        assert_eq!(input, output, "the same bytes as a copy on the CPU");
        assert!(output.as_chunks::<4>().0.iter().any(|p| ColorFormat::Rgba8.decode(p) == [255, 0, 0, 255]), "what was drawn");
    }

    /// B07: a compute pass in the middle of a batch, here the copy of a buffer the GPU drew,
    /// has the next draw push all its bindings again rather than only those that changed. the
    /// Adreno 740's driver lets the compute pass's pushed set disturb the draws', which no
    /// desktop driver shows, so this pins the bookkeeping.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_draw_after_a_compute_pass_pushes_every_binding_again() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        assert!(!hardware.pushes_all(), "the draw pushed its bindings");
        assert!(hardware.texture_copy(&mut memory, COLOR, OUTPUT, 8 * 16 * 4).unwrap(), "the CPU did it");
        assert!(hardware.pushes_all(), "the copy's compute pass left the draw's bindings as pushed");
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.6, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        assert!(!hardware.pushes_all(), "the next draw pushed them again");
        hardware.flush(&mut memory).unwrap();
        let mut output = vec![0u8; 8 * 16 * 4];
        memory.read(COLOR, &mut output);
        assert!(output.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [0, 255, 0, 255]), "the second draw, drawn right");
    }

    /// B04: a buffer the GPU drew at COLOR (8x16), and memory's own row of tiles before it,
    /// a blue one, which reads that start a row of tiles early take in.
    #[cfg(feature = "vulkan")]
    fn drawn_after_memory_rows(scale: u32) -> Option<(ConsoleMemory, Resources)> {
        let mut hardware = hardware::Hardware::new().ok()?;
        assert_eq!(hardware.set_scale(scale), scale, "the GPU draws at the scale");
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut pixel = [0u8; 4];
        ColorFormat::Rgba8.encode([0, 0, 255, 255], &mut pixel);
        let blue: Vec<u8> = (0..64).flat_map(|_| pixel).collect();
        memory.write(COLOR - 256, &blue);
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        Some((memory, resources))
    }

    #[cfg(feature = "vulkan")]
    fn decoded(memory: &mut ConsoleMemory, addr: u32, len: usize) -> Vec<[u8; 4]> {
        let mut bytes = vec![0u8; len];
        memory.read(addr, &mut bytes);
        bytes.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)).collect()
    }

    /// B04 D1: a transfer whose input starts a row of tiles before a buffer the GPU drew
    /// merges the buffer into one around it on the GPU rather than writing it back, and
    /// leaves memory as a transfer on the CPU would.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_transfer_starting_before_a_drawn_buffer_merges_it_on_the_gpu() {
        for scale in [1, 2, 4] {
            const OUTPUT: u32 = 0x10_0000;
            let Some((mut memory, mut resources)) = drawn_after_memory_rows(scale) else { return };
            let hardware = resources.hardware.as_mut().unwrap();
            let transfer = hardware::Transfer {
                input: COLOR - 256,
                output: OUTPUT,
                input_width: 8,
                input_height: 24,
                output_width: 8,
                output_height: 24,
                copy: (8, 24),
                scale: (1, 1),
                flip: false,
                input_linear: false,
                output_tiled: true,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
                keep_alpha: false,
            };
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap(), "the CPU did it");
            // the drawn rows are now rows of the merged buffer, found from either start
            let texture = |addr, height| DrawnTexture { addr, width: 8, height, format: ColorFormat::Rgba8 };
            assert!(hardware.holds(&texture(COLOR - 256, 24)), "the merged buffer holds the drawing");
            assert!(hardware.holds(&texture(COLOR, 16)), "found inside the merged buffer");
            hardware.flush(&mut memory).unwrap();
            let (input, output) = (decoded(&mut memory, COLOR - 256, 768), decoded(&mut memory, OUTPUT, 768));
            assert_eq!(input, output, "an identity transfer");
            assert!(input[..64].iter().all(|&p| p == [0, 0, 255, 255]), "memory's row of tiles stays");
            assert!(input[64..].iter().all(|&p| p == [255, 0, 0, 255]), "the drawing reaches memory");
        }
    }

    /// B04 D1 for a texture: one that starts before a buffer the GPU drew is copied from
    /// the merged buffer, not memory.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_starting_before_a_drawn_buffer_merges_it_on_the_gpu() {
        for scale in [1, 2, 4] {
            let Some((mut memory, mut resources)) = drawn_after_memory_rows(scale) else { return };
            let hardware = resources.hardware.as_mut().unwrap();
            let texture = DrawnTexture { addr: COLOR - 256, width: 8, height: 24, format: ColorFormat::Rgba8 };
            assert!(!hardware.holds(&texture), "nothing holds it before the merge");
            hardware.merge_for_texture(&mut memory, &texture);
            assert!(hardware.holds(&texture));
            hardware.flush(&mut memory).unwrap();
            let rows = decoded(&mut memory, COLOR - 256, 768);
            assert!(rows[..64].iter().all(|&p| p == [0, 0, 255, 255]));
            assert!(rows[64..].iter().all(|&p| p == [255, 0, 0, 255]));
        }
    }

    /// B04 D2: a texture copy into rows of a merged buffer goes into it on the GPU, rather
    /// than into a new buffer over it, which would write it back.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_copy_into_a_merged_buffer_stays_in_it() {
        for scale in [1, 2, 4] {
            const OTHER: u32 = 0x6000;
            let Some((mut memory, mut resources)) = drawn_after_memory_rows(scale) else { return };
            let texture = |addr, height| DrawnTexture { addr, width: 8, height, format: ColorFormat::Rgba8 };
            resources.hardware.as_mut().unwrap().merge_for_texture(&mut memory, &texture(COLOR - 256, 24));
            // another buffer drawn green
            let mut other = target_registers();
            other[REG_VIEWPORT_HEIGHT] = float24(8.0);
            other[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
            other[REG_COLOR_BUFFER_ADDRESS] = OTHER >> 3;
            other[REG_DEPTH_BUFFER_ADDRESS] = 0x8000 >> 3;
            rasterize_shaded(&other, &mut memory, &mut resources, &cover(-0.5, GREEN));
            let hardware = resources.hardware.as_mut().unwrap();
            assert!(hardware.texture_copy(&mut memory, OTHER, COLOR, 8 * 16 * 4).unwrap(), "the CPU did it");
            assert!(hardware.holds(&texture(COLOR - 256, 24)), "the merged buffer still holds its rows");
            hardware.flush(&mut memory).unwrap();
            let rows = decoded(&mut memory, COLOR - 256, 768);
            assert!(rows[..64].iter().all(|&p| p == [0, 0, 255, 255]), "memory's row of tiles stays");
            assert_eq!(rows[64..], decoded(&mut memory, OTHER, 512)[..], "the copied rows");
            assert!(rows[64..].iter().all(|&p| p == [0, 255, 0, 255]));
        }
    }

    /// B04: with nothing the GPU drew that memory lacks, a transfer starting before a
    /// buffer goes the usual way and nothing merges.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_buffer_memory_already_has_is_not_merged() {
        let Some((mut memory, mut resources)) = drawn_after_memory_rows(1) else { return };
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.flush(&mut memory).unwrap();
        let texture = DrawnTexture { addr: COLOR - 256, width: 8, height: 24, format: ColorFormat::Rgba8 };
        hardware.merge_for_texture(&mut memory, &texture);
        assert!(!hardware.holds(&texture), "memory has it all");
    }

    /// B04 D3: a texture copy of whole tiles of each row of tiles of a buffer the GPU drew,
    /// skipping the rest of each row, is a rectangle of the buffer copied on the GPU, and
    /// memory ends up as the CPU's copy would leave it. lines of part of a tile go to the CPU.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_strided_texture_copy_of_whole_tiles_stays_on_the_gpu() {
        const OUTPUT: u32 = 0x10_0000;
        for scale in [1, 2, 4] {
            for column in [0u32, 1] {
                let Ok(mut hardware) = hardware::Hardware::new() else { return };
                assert_eq!(hardware.set_scale(scale), scale);
                // sixteen by sixteen, two tiles across and two rows of tiles down
                let mut registers = target_registers();
                registers[REG_VIEWPORT_WIDTH] = float24(8.0);
                registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
                registers[REG_FRAMEBUFFER_DIMENSIONS] = 16 | (15 << 12) | 1 << 24;
                let mut memory = ConsoleMemory::default();
                let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
                rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
                // green over part of it, so each rectangle differs
                let corner: Vec<Vertex> = cover(-0.6, GREEN)
                    .into_iter()
                    .zip([[-1.0, -1.0], [0.4, -1.0], [-1.0, 0.7]])
                    .map(|(mut v, [x, y])| {
                        v.clip[0] = x;
                        v.clip[1] = y;
                        v
                    })
                    .collect();
                rasterize_shaded(&registers, &mut memory, &mut resources, &corner);
                let hardware = resources.hardware.as_mut().unwrap();
                // one tile of each row of tiles: a line of 256 bytes, skipping the other 256
                let input = COLOR + column * 256;
                assert!(!hardware.strided_texture_copy(&mut memory, input, OUTPUT, 256, (128, 384, 0)).unwrap(), "part of a tile");
                // laid out as the input inside the input's own buffer, a second surface over it
                assert!(!hardware.strided_texture_copy(&mut memory, input, COLOR + 512, 256, (256, 256, 256)).unwrap(), "inside the input's buffer");
                assert!(hardware.strided_texture_copy(&mut memory, input, OUTPUT, 512, (256, 256, 0)).unwrap(), "the CPU did it");
                // into a buffer laid out as the input's, whose skipped tiles keep their bytes
                const LAID_OUT: u32 = 0x20_0000;
                memory.write(LAID_OUT, &[0xAB; 1024]);
                assert!(hardware.strided_texture_copy(&mut memory, input, LAID_OUT, 512, (256, 256, 256)).unwrap(), "laid out as the input");
                hardware.flush(&mut memory).unwrap();
                let mut source = vec![0u8; 1024];
                memory.read(COLOR, &mut source);
                let pick = |column: u32| -> Vec<u8> { (0..2).flat_map(|line| source[(column * 256 + line * 512) as usize..][..256].to_vec()).collect() };
                assert_ne!(pick(0), pick(1), "the two columns differ, so a wrong rectangle shows");
                let expected = pick(column);
                let mut copied = vec![0u8; 512];
                memory.read(OUTPUT, &mut copied);
                assert_eq!(copied, expected, "scale {scale}, column {column}: the bytes a copy on the CPU leaves");
                let mut laid_out = vec![0u8; 1024];
                memory.read(LAID_OUT, &mut laid_out);
                let (lines, skipped): (Vec<_>, Vec<_>) = laid_out.chunks(256).enumerate().partition(|(i, _)| i % 2 == 0);
                assert_eq!(lines.into_iter().flat_map(|(_, l)| l.to_vec()).collect::<Vec<_>>(), expected, "scale {scale}, column {column}: laid out");
                assert!(skipped.iter().all(|(_, l)| l.iter().all(|&b| b == 0xAB)), "scale {scale}, column {column}: the skipped tiles kept");
            }
        }
    }

    /// tiles of a buffer the GPU keeps whole (Hardware::set_held) copied, cleared and halved
    /// in place on the GPU leave memory as the CPU would: the copies and the fill at any
    /// scale, the halving at the console's, as at others the GPU averages scaled pixels.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_held_buffer_is_copied_cleared_and_halved_on_the_gpu_as_the_cpu_would() {
        for scale in [1, 2, 4] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            assert_eq!(hardware.set_scale(scale), scale);
            hardware.set_held(vec![(COLOR, 16 * 16 * 4, 16)]);
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(8.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 16 | (15 << 12) | 1 << 24;
            let mut memory = ConsoleMemory::default();
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            // green over part of it, so the tiles differ
            let corner: Vec<Vertex> = cover(-0.6, GREEN)
                .into_iter()
                .zip([[-1.0, -1.0], [0.4, -1.0], [-1.0, 0.7]])
                .map(|(mut v, [x, y])| {
                    v.clip[0] = x;
                    v.clip[1] = y;
                    v
                })
                .collect();
            rasterize_shaded(&registers, &mut memory, &mut resources, &corner);
            let hardware = resources.hardware.as_mut().unwrap();
            hardware.flush(&mut memory).unwrap();
            let mut before = vec![0u8; 1024];
            memory.read(COLOR, &mut before);
            assert_ne!(before[..256], before[768..], "the tiles differ, so a wrong one shows");
            // tiles 0 and 2 into 1 and 3, a line of a tile skipping one
            assert!(hardware.held_copy(&mut memory, COLOR, COLOR + 256, 512, (256, 256, 256)).unwrap());
            // tiles read that the copy writes, the CPU does in order
            assert!(!hardware.held_copy(&mut memory, COLOR, COLOR + 256, 512, (0, 0, 0)).unwrap());
            // tile 2 filled, memory written as the fill engine does
            assert!(hardware.held_fill(&mut memory, COLOR + 512, 256, &[1, 2, 3, 4]).unwrap());
            memory.write(COLOR + 512, &[1, 2, 3, 4].repeat(64));
            hardware.flush(&mut memory).unwrap();
            let mut expected = before.clone();
            expected.copy_within(0..256, 256);
            expected.copy_within(512..768, 768);
            expected[512..768].copy_from_slice(&[1, 2, 3, 4].repeat(64));
            let mut after = vec![0u8; 1024];
            memory.read(COLOR, &mut after);
            assert_eq!(after, expected, "scale {scale}: copied and filled as the CPU would");
            // halved into its own first tile, 8 wide
            let transfer = hardware::Transfer {
                input: COLOR,
                output: COLOR,
                input_width: 16,
                input_height: 16,
                output_width: 8,
                output_height: 8,
                copy: (8, 8),
                scale: (2, 2),
                flip: false,
                input_linear: false,
                output_tiled: true,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
                keep_alpha: false,
            };
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap(), "scale {scale}: halved on the GPU");
            hardware.flush(&mut memory).unwrap();
            let mut halved = vec![0u8; 1024];
            memory.read(COLOR, &mut halved);
            assert_eq!(halved[256..], after[256..], "scale {scale}: the rest of the buffer kept");
            if scale == 1 {
                let mut cpu = vec![0u8; 256];
                crate::halve_tiles(&after, 16, &mut cpu, 8, (8, 8));
                assert_eq!(halved[..256], cpu[..], "halved as the CPU would");
            }
        }
    }

    /// the tone's bloom spreads a bright spot's light onto the dark around it at any scale,
    /// and without a bloom the tone leaves a black pixel black.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_bloom_spreads_a_bright_spot_and_no_bloom_keeps_black_black() {
        const SIZE: u32 = 32 * 32 * 4;
        for (scale, bloom) in [(1, 0.0), (1, 1.0), (4, 1.0)] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            assert_eq!(hardware.set_scale(scale), scale);
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(16.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(16.0);
            registers[REG_FRAMEBUFFER_DIMENSIONS] = 32 | (31 << 12) | 1 << 24;
            let mut memory = ConsoleMemory::default();
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, [0.0, 0.0, 0.0, 1.0]));
            // a white spot of about 4x4 pixels in the middle
            let spot: Vec<Vertex> = [[-0.125, -0.125], [0.375, -0.125], [-0.125, 0.375]]
                .into_iter()
                .zip(cover(-0.6, [1.0; 4]))
                .map(|([x, y], mut v)| {
                    v.clip[0] = x;
                    v.clip[1] = y;
                    v
                })
                .collect();
            rasterize_shaded(&registers, &mut memory, &mut resources, &spot);
            let lit = |memory: &mut ConsoleMemory| {
                let mut pixels = vec![0u8; SIZE as usize];
                memory.read(COLOR, &mut pixels);
                // RGBA8 in memory goes alpha, blue, green, red
                pixels.chunks(4).filter(|p| p[1..].iter().any(|&c| c > 0)).count()
            };
            let hardware = resources.hardware.as_mut().unwrap();
            hardware.flush(&mut memory).unwrap();
            let before = lit(&mut memory);
            assert!((4..32).contains(&before), "the spot drawn, {before} pixels");
            let tone = crate::ToneCopy { input: COLOR, output: COLOR, size: SIZE, lift: 0.0, gain: 1.0, contrast: 1.0, saturation: 1.0, bloom, threshold: 0.4, faded: false };
            assert!(hardware.tone(&mut memory, COLOR, SIZE, &tone).unwrap());
            hardware.flush(&mut memory).unwrap();
            let after = lit(&mut memory);
            if bloom > 0.0 {
                assert!(after > before + 16, "scale {scale}: light spread from {before} to {after} pixels");
            } else {
                assert_eq!(after, before, "the black around the spot stays black");
            }
        }
    }

    /// B05: a transfer's output nobody reads stops being copied for the host after a few
    /// frames, and memory still gets the newest picture when something does read it.
    #[cfg(feature = "vulkan")]
    #[test]
    fn an_output_left_unread_is_still_right_once_read() {
        const OUTPUT: u32 = 0x10_0000;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_HEIGHT] = float24(8.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = 8 | (15 << 12) | 1 << 24;
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            input_height: 16,
            output_width: 8,
            output_height: 16,
            copy: (8, 16),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: true,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
            keep_alpha: false,
        };
        // red, transferred over and over with nothing reading the output
        for _ in 0..8 {
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &transfer).unwrap());
        }
        // then green, and memory read
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, GREEN));
        let hardware = resources.hardware.as_mut().unwrap();
        assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
        hardware.flush(&mut memory).unwrap();
        let mut out = [0u8; 512];
        memory.read(OUTPUT, &mut out);
        assert!(out.as_chunks::<4>().0.iter().all(|p| ColorFormat::Rgba8.decode(p) == [0, 255, 0, 255]), "the newest picture");
    }

    /// a transfer on the GPU of an 8 pixel wide buffer at COLOR, of rows
    /// pixels, to a plain one at OUTPUT, and the pixels it leaves there.
    #[cfg(feature = "vulkan")]
    fn transferred(memory: &mut ConsoleMemory, resources: &mut Resources, rows: u32) -> Vec<[u8; 4]> {
        const OUTPUT: u32 = 0x10_0000;
        let hardware = resources.hardware.as_mut().unwrap();
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: 8,
            input_height: rows,
            output_width: 8,
            output_height: rows,
            copy: (8, rows),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: ColorFormat::Rgba8,
            output_format: ColorFormat::Rgba8,
            keep_alpha: false,
        };
        assert!(hardware.display_transfer(memory, &transfer).unwrap());
        hardware.flush(memory).unwrap();
        let mut out = vec![0u8; 8 * rows as usize * 4];
        memory.read(OUTPUT, &mut out);
        out.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)).collect()
    }

    /// a pixel written over a buffer a fill cleared, like the CPU writes one,
    /// is in the buffer the next time it's used,
    /// the fill's pixel standing in for its shadow notices it like the bytes would
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_pixel_written_after_a_fill_reaches_the_buffer() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&target_registers(), &mut memory, &mut resources, &cover(-0.5, RED));
            let (mut blue, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([0, 0, 255, 255], &mut blue);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            let fill = blue.repeat(64);
            memory.write(COLOR, &fill);
            resources.hardware.as_mut().unwrap().filled(COLOR, &fill).unwrap();
            memory.write(COLOR + 4 * 37, &green);
            let pixels = transferred(&mut memory, &mut resources, 8);
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 1, "the pixel written");
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 0, 255, 255]).count(), 63, "and the fill");
        }
    }

    /// memory of one pixel except for one past the first few KB isn't kept as that pixel,
    /// the drawing over it reaches memory when written back instead of looking like a write made after it
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_drawing_over_a_pixel_past_the_first_group_reaches_memory() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut registers = target_registers();
            sized(&mut registers, 64, 64);
            registers[REG_DEPTH_BUFFER_ADDRESS] = 0x8_0000 >> 3;
            let (mut gray, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([128, 128, 128, 255], &mut gray);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            let size = 64 * 64 * 4;
            memory.write(COLOR, &gray.repeat(64 * 64));
            let at = size as u32 - 4 * 3;
            memory.write(COLOR + at, &green);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut all = vec![0u8; size];
            memory.read(COLOR, &mut all);
            let red = all.as_chunks::<4>().0.iter().filter(|p| ColorFormat::Rgba8.decode(&p[..]) == [255, 0, 0, 255]).count();
            assert_eq!(red, 64 * 64, "the drawing reached all of memory, the pixel past the first group too");
        }
    }

    /// a buffer over memory all of one pixel, which its shadow keeps as that pixel,
    /// gets a pixel changed there the next time it's used, w/ the rows it drew
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_pixel_changed_in_memory_of_one_pixel_reaches_the_buffer() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let mut registers = target_registers();
            sized(&mut registers, 8, 16);
            // the window's top half, the first rows of memory
            registers[REG_VIEWPORT_XY] = 8 << 16;
            registers[REG_VIEWPORT_HEIGHT] = float24(4.0);
            let (mut gray, mut green) = ([0u8; 4], [0u8; 4]);
            ColorFormat::Rgba8.encode([128, 128, 128, 255], &mut gray);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut green);
            memory.write(COLOR, &gray.repeat(128));
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            // a sync of rows it didn't draw, which makes it look at memory again
            resources.hardware.as_mut().unwrap().sync(&mut memory, COLOR + 256, 256).unwrap();
            memory.write(COLOR + 256 + 4 * 5, &green);
            let pixels = transferred(&mut memory, &mut resources, 16);
            assert_eq!(pixels.iter().filter(|&&p| p == [255, 0, 0, 255]).count(), 64, "the rows drawn");
            assert_eq!(pixels.iter().filter(|&&p| p == [0, 255, 0, 255]).count(), 1, "the pixel written");
            assert_eq!(pixels.iter().filter(|&&p| p == [128, 128, 128, 255]).count(), 63, "and what memory held");
        }
    }

    /// memory written after the GPU drew over it by something that doesn't wait for the drawing stays when the drawing's written back
    #[cfg(feature = "vulkan")]
    #[test]
    fn writes_after_drawing_survive_the_write_back() {
        for mut memory in [ConsoleMemory::default(), ConsoleMemory::scattered()] {
            let Ok(hardware) = hardware::Hardware::new() else { return };
            let registers = target_registers();
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            memory.write(COLOR, &[0x5A; 16]);
            resources.hardware.as_mut().unwrap().sync(&mut memory, COLOR, 8 * 8 * 4).unwrap();
            let mut start = [0u8; 16];
            memory.read(COLOR, &mut start);
            assert_eq!(start, [0x5A; 16], "what was written after the drawing stays");
            assert!(pixels(&mut memory)[4..].iter().all(|&p| p == [255, 0, 0, 255]), "and the drawing is the rest");
        }
    }

    /// a service that has the drawing written back b4 it writes (like a file read does) keeps every byte it wrote,
    /// those equal to what memory held under the drawing too, when a later CPU write asks for the drawing again
    #[cfg(feature = "vulkan")]
    #[test]
    fn writes_after_the_drawing_came_down_stay() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let registers = target_registers();
        let mut memory = ConsoleMemory::default();
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.sync(&mut memory, COLOR, 16).unwrap();
        // zeros, as memory held before the drawing
        memory.write(COLOR, &[0; 16]);
        hardware.sync(&mut memory, COLOR, 8 * 8 * 4).unwrap();
        let mut start = [0xFFu8; 16];
        memory.read(COLOR, &mut start);
        assert_eq!(start, [0; 16], "what the service wrote stays");
        assert!(pixels(&mut memory)[4..].iter().all(|&p| p == [255, 0, 0, 255]), "and the drawing is the rest");
    }

    /// vertices the GPU shades come out like the CPU shades them, clipped and culled the same,
    /// thru a program w/ a loop, a call, both kinds of if, indexed uniforms and an output past a gap in the mask
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_shades_like_the_cpu() {
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        let descriptors = [
            0xF | IDENTITY,
            0x8 | IDENTITY,
            0x4 | IDENTITY,
            0x2 | IDENTITY,
            0x1 | IDENTITY,
            // w, a.w times b.x plus c.y
            0x1 | 0x1B << 5 | 0x55 << 23,
            // x, the first source's z
            0x8 | 0xAA << 5,
            0xE | IDENTITY,
            // the second source's x everywhere
            0xF | 0x1B << 5,
        ];
        unit.descriptors[..descriptors.len()].copy_from_slice(&descriptors);
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32, index: u32, descriptor: u32| {
            opcode << 26 | destination << 21 | index << 19 | src1 << 12 | src2 << 7 | descriptor
        };
        let flow = |opcode: u32, condition: u32, destination: u32, count: u32| {
            opcode << 26 | condition << 22 | destination << 10 | count
        };
        let program = [
            op(0x12, 0, 0x02, 0, 0, 1),
            // the matrix at c1 through a0.x, which v2 sets to one
            op(0x02, 0, 0x20, 0x00, 1, 1),
            op(0x02, 0, 0x21, 0x00, 1, 2),
            op(0x02, 0, 0x22, 0x00, 1, 3),
            op(0x02, 0, 0x23, 0x00, 1, 4),
            op(0x13, 0x10, 0x2A, 0, 0, 0),
            // r0 is c5 + c6 + c7
            flow(0x29, 0, 7, 0),
            op(0x00, 0x10, 0x25, 0x10, 3, 0),
            flow(0x27, 0, 10, 1),
            op(0x08, 2, 0x01, 0x10, 0, 0),
            op(0x13, 2, 0x01, 0, 0, 0),
            // c8.x < v1.x and c8.y > v1.y
            0x2E << 26 | 2 << 24 | 4 << 21 | 0x28 << 12 | 0x01 << 7,
            flow(0x28, 0b1010, 14, 0),
            0x38 << 26 | 2 << 24 | 0x01 << 17 | 0x29 << 10 | 0x10 << 5 | 5,
            flow(0x24, 0, 20, 3),
            0x22 << 26,
        ];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.program[20] = op(0x0E, 0x11, 0x29, 0, 0, 6);
        unit.program[21] = op(0x08, 0x12, 0x01, 0x11, 0, 8);
        unit.program[22] = op(0x0D, 2, 0x12, 0x10, 0, 7);
        let uniforms = [
            [0.0; 4],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.3, 1.0],
            [0.5, 0.1, 0.2, 0.3],
            [0.2, 0.3, 0.1, 0.3],
            [0.1, 0.2, 0.4, 0.4],
            [0.5, 0.5, 0.0, 0.0],
            [0.3, 0.0, 2.0, 0.0],
            [0.0; 4],
        ];
        unit.float_uniforms[..uniforms.len()].copy_from_slice(&uniforms);
        unit.int_uniforms[0] = [2, 0, 1, 0];
        unit.bool_uniforms = 1;
        unit.prepare();

        let mut registers = target_registers();
        registers[REG_VIEWPORT_XY] = 4 | 6 << 16;
        registers[REG_VIEWPORT_WIDTH] = float24(12.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(12.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4 | 1 << 12;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b101;

        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let (mut differing, mut drawn, mut deepest) = (0, 0, 0);
        for case in 0..36 {
            let (topology, cull) = (case % 3, case / 3 % 3);
            // half the cases reach past the near and far planes,
            // where the CPU places the vertices clipping makes on a 16th of a pixel and the GPU the ones it
            // clipped, which moves depth a bit
            let clipped = case >= 18;
            let (near, depth_range) = if clipped { (-1.3, 1.6) } else { (-0.7, 0.6) };
            registers[REG_PRIMITIVE_CONFIG] = topology << 8;
            registers[REG_FACE_CULLING] = cull;
            let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 24];
            for input in &mut inputs {
                input[0] = [random() * 2.6 - 1.3, random() * 2.6 - 1.3, random() * depth_range + near, 1.0];
                input[1] = [random(), random(), random(), random()];
                input[2] = [1.0, 0.0, 0.0, 0.0];
            }
            let order: Vec<usize> = (0..12).map(|_| (random() * 24.0) as usize).collect();
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: Some(&order) };

            let mut software = ConsoleMemory::default();
            let mut gpu = ConsoleMemory::default();
            for memory in [&mut software, &mut gpu] {
                memory.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                memory.write(DEPTH, &vec![0xFFu8; (SIZE * SIZE * 4) as usize]);
            }
            rasterize(&registers, &mut software, &mut Resources::default(), vertices);
            rasterize(&registers, &mut gpu, &mut resources, vertices);
            resources.hardware.as_mut().unwrap().flush(&mut gpu).unwrap();
            for i in 0..SIZE * SIZE {
                let (mut a, mut b, mut da, mut db) = ([0u8; 4], [0u8; 4], [0u8; 4], [0u8; 4]);
                software.read(COLOR + i * 4, &mut a);
                gpu.read(COLOR + i * 4, &mut b);
                software.read(DEPTH + i * 4, &mut da);
                gpu.read(DEPTH + i * 4, &mut db);
                drawn += (a != [0; 4]) as u32;
                if a.iter().zip(&b).any(|(a, b)| a.abs_diff(*b) > 3) {
                    differing += 1;
                } else if !clipped {
                    let depth = |d: [u8; 4]| u32::from_le_bytes(d) & 0xFF_FFFF;
                    deepest = deepest.max(depth(da).abs_diff(depth(db)));
                }
            }
        }
        eprintln!("{differing} of {drawn} drawn pixels differ, depth by up to {deepest}");
        assert!(drawn > 2000);
        assert!(differing * 100 < drawn, "{differing} of {drawn} pixels differ");
        assert!(deepest < 1 << 8, "depth differs by {deepest}");
    }

    /// guest memory w/ a stretch of it in one piece from the linear heap's start,
    /// slice hands it out the way a title's vertex arrays lie, so draws from it go to the GPU as they are
    #[cfg(feature = "vulkan")]
    struct ArrayMemory {
        rest: ConsoleMemory,
        arrays: Vec<u8>,
        /// how long each slice handed out was, a whole array's for the GPU among them, a vertex's when the CPU decodes them
        sliced: Vec<usize>,
        /// the writes so far, and the one each 256 bytes of the arrays last had, watches go by those like the console's pages
        writes: u64,
        written: Vec<u64>,
    }

    #[cfg(feature = "vulkan")]
    impl ArrayMemory {
        const START: u32 = 0x1400_0000;

        fn new() -> ArrayMemory {
            ArrayMemory { rest: ConsoleMemory::default(), arrays: vec![0; 0x1_0000], sliced: Vec::new(), writes: 0, written: vec![0; 0x100] }
        }

        fn at(&self, addr: u32) -> Option<usize> {
            addr.checked_sub(Self::START).map(|at| at as usize).filter(|&at| at < self.arrays.len())
        }
    }

    #[cfg(feature = "vulkan")]
    impl GpuMemory for ArrayMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            for (i, byte) in out.iter_mut().enumerate() {
                let addr = addr + i as u32;
                *byte = match self.at(addr) {
                    Some(at) => self.arrays[at],
                    None => {
                        let mut byte = [0];
                        self.rest.read(addr, &mut byte);
                        byte[0]
                    }
                };
            }
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.writes += 1;
            for (i, &byte) in data.iter().enumerate() {
                let addr = addr + i as u32;
                match self.at(addr) {
                    Some(at) => {
                        self.arrays[at] = byte;
                        self.written[at >> 8] = self.writes;
                    }
                    None => self.rest.write(addr, &[byte]),
                }
            }
        }

        fn translate(&self, paddr: u32) -> u32 {
            self.rest.translate(paddr)
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            let at = self.at(addr)?;
            let end = at.checked_add(len).filter(|&end| end <= self.arrays.len())?;
            self.sliced.push(len);
            Some(&self.arrays[at..end])
        }

        fn watch(&mut self, addr: u32, len: u32) -> Option<u64> {
            let at = self.at(addr)?;
            (at + len as usize <= self.arrays.len()).then_some(self.writes)
        }

        fn unchanged(&mut self, addr: u32, len: u32, watch: u64) -> bool {
            self.at(addr).is_some_and(|at| self.written[at >> 8..(at + len as usize).div_ceil(0x100)].iter().all(|&write| write <= watch))
        }
    }

    /// a draw's arrays, once they stayed the same,
    /// go to the GPU once and get drawn from there in later batches till a title writes over them,
    /// the draws coming out like the ones whose vertices the CPU decodes
    #[cfg(feature = "vulkan")]
    #[test]
    fn arrays_kept_on_the_gpu_draw_what_memory_has() {
        const SIZE: u32 = 32;
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 24;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        // o0 = c0 * v0, o1 = c1 * v1
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x01, 0x21, 0x01), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.float_uniforms[0] = [0.9, 0.9, 1.0, 1.0];
        unit.float_uniforms[1] = [1.0 / 255.0; 4];
        unit.prepare();
        let fixed = [shader::ZERO; 16];
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
        // two floats of position from one array, four bytes of color from another, drawn as a strip
        registers[REG_ATTRIBUTE_FORMAT_LOW] = (1 << 2 | 3) | (3 << 2 | 1) << 4;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
        for (i, (offset, stride, id)) in [(0x100u32, 8u32, 0u32), (0x800, 4, 1)].into_iter().enumerate() {
            let at = REG_ATTRIBUTE_LOADER + i * 3;
            registers[at] = offset;
            registers[at + 1] = id;
            registers[at + 2] = stride << 16 | 1 << 28;
        }
        registers[REG_PRIMITIVE_CONFIG] = 1 << 8;
        registers[REG_VERTEX_COUNT] = VERTICES;
        registers[REG_INDEX_ARRAY] = INDICES | 1 << 31;

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut positions = || -> Vec<u8> {
            (0..VERTICES * 2).flat_map(|_| ((random() & 0xFFFF) as f32 / 65536.0 * 1.8 - 0.9).to_le_bytes()).collect()
        };
        let first = positions();
        let moved = positions();
        let colors: Vec<u8> = (0..VERTICES * 4).map(|i| (i * 37 % 251) as u8).collect();
        let indices: Vec<u8> = (0..VERTICES as u16).flat_map(|i| (i * 7 % VERTICES as u16).to_le_bytes()).collect();
        let (mut decoded, mut raw) = (ConsoleMemory::default(), ArrayMemory::new());
        for (at, bytes) in [(0x100, &first), (0x800, &colors), (INDICES, &indices)] {
            decoded.write(0x1400_0000 + at, bytes);
            raw.write(0x1400_0000 + at, bytes);
        }
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut kept = Vec::new();
        for round in 0..6 {
            // a title moving what it draws writes over the arrays
            if round == 3 {
                decoded.write(0x1400_0000 + 0x100, &moved);
                raw.write(0x1400_0000 + 0x100, &moved);
            }
            decoded.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
            raw.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
            draw(&registers, &unit, &unit, &fixed, &mut decoded, &mut resources, true, None);
            resources.hardware.as_mut().unwrap().flush(&mut decoded).unwrap();
            draw(&registers, &unit, &unit, &fixed, &mut raw, &mut resources, true, None);
            resources.hardware.as_mut().unwrap().flush(&mut raw).unwrap();
            let (mut a, mut b) = (vec![0u8; (SIZE * SIZE * 4) as usize], vec![0u8; (SIZE * SIZE * 4) as usize]);
            decoded.read(COLOR, &mut a);
            raw.read(COLOR, &mut b);
            let drawn = a.chunks(4).filter(|pixel| *pixel != [0; 4]).count();
            assert!(drawn > 50, "round {round}, only {drawn} pixels drawn");
            assert!(a == b, "round {round}: the kept arrays draw differently");
            kept.push(resources.hardware.as_ref().unwrap().heap_used());
        }
        // new, then the same twice and kept, then written over and new, then kept again where the heap goes on
        assert_eq!(kept[0], 0);
        assert!(kept[1] > 0);
        assert_eq!((kept[2], kept[3]), (kept[1], kept[1]));
        assert!(kept[4] > kept[3]);
        assert_eq!(kept[5], kept[4]);
    }

    /// draws from vertex arrays the GPU decodes itself come out like the ones whose vertices the CPU decodes
    /// for each component type, one to four of them, a fixed attribute, padding, one array or several,
    /// strides and offsets off a word, u8 and u16 indices and none, and lists, strips and fans
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_decodes_vertex_arrays_like_the_cpu() {
        for translates in [true, false] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.set_translates(translates, true);
            gpu_decodes_vertex_arrays_like_the_cpu(hardware);
        }
    }

    /// the arrays drawn thru one GPU, translating programs or not
    #[cfg(feature = "vulkan")]
    fn gpu_decodes_vertex_arrays_like_the_cpu(hardware: hardware::Hardware) {
        const SIZE: u32 = 32;
        // the arrays' base, physical FCRAM, at the linear heap's start
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 24;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        // o0 = c0 * v0, o1 = c1 * v1 + c2 + v2, v2 the fixed attribute
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x10, 0x21, 0x01), op(0x00, 0x10, 0x22, 0x10), op(0x00, 0x01, 0x10, 0x02), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.prepare();
        let mut fixed = [shader::ZERO; 16];
        fixed[2] = [0.1, -0.05, 0.02, 0.0];

        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        // three attributes, the third fixed, each to the register of its number
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 2;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x210;

        struct Case {
            /// each array's offset from the base, stride, and attribute ids or padding in order
            loaders: Vec<(u32, u32, Vec<u32>)>,
            /// type and count of the position and of the color
            position: (u32, u32),
            color: (u32, u32),
            /// u16 indices, u8 or none, and the first vertex used
            indices: Option<bool>,
            first: u32,
        }
        let cases = [
            Case { loaders: vec![(0x100, 8, vec![0]), (0x800, 4, vec![1])], position: (3, 2), color: (1, 4), indices: Some(true), first: 0 },
            // a short at odd addresses, and a vertex longer than its stride
            Case { loaders: vec![(0x1001, 9, vec![0, 1, 12])], position: (2, 2), color: (0, 3), indices: Some(false), first: 0 },
            Case { loaders: vec![(0x2003, 3, vec![0]), (0x3002, 10, vec![1])], position: (0, 2), color: (2, 4), indices: None, first: 3 },
            // floats off a word, and one component of color
            Case { loaders: vec![(0x4001, 13, vec![0]), (0x5002, 6, vec![1])], position: (3, 2), color: (3, 1), indices: Some(true), first: 5 },
            // byte indices from well into the arrays, as a strip
            Case { loaders: vec![(0x1001, 9, vec![0, 1, 12])], position: (2, 2), color: (0, 3), indices: Some(false), first: 6 },
            // shorts and signed bytes on whole words
            Case { loaders: vec![(0x1000, 8, vec![0, 1])], position: (2, 2), color: (0, 4), indices: Some(true), first: 2 },
            Case { loaders: vec![(0x2000, 4, vec![0]), (0x3000, 8, vec![1])], position: (0, 2), color: (2, 4), indices: None, first: 0 },
        ];
        let mut seed = 11u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        for (number, case) in cases.iter().enumerate() {
            let nibble = |(ty, count): (u32, u32)| (count - 1) << 2 | ty;
            registers[REG_ATTRIBUTE_FORMAT_LOW] = nibble(case.position) | nibble(case.color) << 4;
            registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 18 | 2 << 28;
            for loader in 0..12 {
                let at = REG_ATTRIBUTE_LOADER + loader * 3;
                registers[at..at + 3].fill(0);
            }
            for (i, (offset, stride, entries)) in case.loaders.iter().enumerate() {
                let at = REG_ATTRIBUTE_LOADER + i * 3;
                let packed = entries.iter().enumerate().fold(0u64, |packed, (k, &id)| packed | (id as u64) << (k * 4));
                registers[at] = *offset;
                registers[at + 1] = packed as u32;
                registers[at + 2] = (packed >> 32) as u32 | stride << 16 | (entries.len() as u32) << 28;
            }
            registers[REG_PRIMITIVE_CONFIG] = (number as u32 % 3) << 8;
            registers[REG_VERTEX_COUNT] = VERTICES;
            registers[REG_VERTEX_OFFSET] = case.first;
            registers[REG_INDEX_ARRAY] = INDICES | if case.indices == Some(true) { 1 << 31 } else { 0 };
            // scales that bring each type to the screen and to colors
            let scale = |ty: u32| match ty {
                0 => 1.0 / 128.0,
                1 => 1.0 / 255.0,
                2 => 1.0 / 32768.0,
                _ => 1.0,
            };
            let ps = scale(case.position.0) * 0.9;
            unit.float_uniforms[0] = [ps, ps, 1.0, 1.0];
            let cs = scale(case.color.0) * if matches!(case.color.0, 0 | 2) { 0.5 } else { 1.0 };
            let offset = if matches!(case.color.0, 0 | 2) { 0.5 } else { 0.0 };
            unit.float_uniforms[1] = [cs; 4];
            unit.float_uniforms[2] = [offset; 4];

            // the arrays' bytes, floats kept to the screen and to colors,
            // and how long each array's vertex is
            let mut bytes = vec![0u8; 0x6000];
            let mut sizes = Vec::new();
            for (offset, stride, entries) in &case.loaders {
                let mut field = 0u32;
                for &id in entries {
                    if id >= 12 {
                        field = field.next_multiple_of(4) + (id - 11) * 4;
                        continue;
                    }
                    let (ty, count) = if id == 0 { case.position } else { case.color };
                    let size: u32 = [1, 1, 2, 4][ty as usize];
                    field = field.next_multiple_of(size);
                    for vertex in 0..case.first + VERTICES + 8 {
                        for component in 0..count {
                            let at = (offset + vertex * stride + field + component * size) as usize;
                            let value = random();
                            let value = if ty == 3 {
                                let float = (value & 0xFFFF) as f32 / 65536.0;
                                (if id == 0 { float * 1.8 - 0.9 } else { float }).to_bits()
                            } else {
                                value
                            };
                            bytes[at..at + size as usize].copy_from_slice(&value.to_le_bytes()[..size as usize]);
                        }
                    }
                    field += size * count;
                }
                sizes.push(field);
            }
            let indices: Vec<u32> = (0..VERTICES).map(|_| case.first + random() % 20).collect();
            let index_bytes: Vec<u8> = match case.indices {
                Some(true) => indices.iter().flat_map(|&index| (index as u16).to_le_bytes()).collect(),
                _ => indices.iter().map(|&index| index as u8).collect(),
            };

            // the buffer right side up and upside down, and culling either way round, which the GPU flips w/ the window
            for (flip, cull) in [(1 << 24, 0), (0, 0), (0, 1), (0, 2), (1 << 24, 1)] {
                registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | flip;
                registers[REG_FACE_CULLING] = cull;
                let mut decoded = ConsoleMemory::default();
                let mut raw = ArrayMemory::new();
                decoded.write(0x1400_0000, &bytes);
                decoded.write(0x1400_0000 + INDICES, &index_bytes);
                raw.write(0x1400_0000, &bytes);
                raw.write(0x1400_0000 + INDICES, &index_bytes);
                decoded.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                raw.write(COLOR, &vec![0u8; (SIZE * SIZE * 4) as usize]);
                let indexed = case.indices.is_some();
                draw(&registers, &unit, &unit, &fixed, &mut decoded, &mut resources, indexed, None);
                resources.hardware.as_mut().unwrap().flush(&mut decoded).unwrap();
                draw(&registers, &unit, &unit, &fixed, &mut raw, &mut resources, indexed, None);
                resources.hardware.as_mut().unwrap().flush(&mut raw).unwrap();
                // the first array whole, from the first vertex used to the last
                let span = match indexed {
                    true => indices.iter().max().unwrap() - indices.iter().min().unwrap() + 1,
                    false => VERTICES,
                };
                let whole = ((span - 1) * case.loaders[0].1 + sizes[0]) as usize;
                assert!(raw.sliced.contains(&whole), "case {number}, the arrays went to the GPU as they are");
                let (mut a, mut b) = (vec![0u8; (SIZE * SIZE * 4) as usize], vec![0u8; (SIZE * SIZE * 4) as usize]);
                decoded.read(COLOR, &mut a);
                raw.read(COLOR, &mut b);
                let drawn = a.chunks(4).filter(|pixel| *pixel != [0; 4]).count();
                if cull == 0 {
                    assert!(drawn > 50, "case {number}, only {drawn} pixels drawn");
                }
                assert!(a == b, "case {number}, flip {flip:X}, cull {cull}: the arrays decode differently");
            }
        }
    }

    /// memory that counts its writes, handing a draw out needs that
    struct Counted(ConsoleMemory, u64);

    impl GpuMemory for Counted {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            self.0.read(addr, out);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.1 += 1;
            self.0.write(addr, data);
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.0.slice(addr, len)
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            self.1 += 1;
            self.0.slice_mut(addr, len)
        }

        fn translate(&self, paddr: u32) -> u32 {
            self.0.translate(paddr)
        }

        fn writes(&self) -> Option<u64> {
            Some(self.1)
        }
    }

    /// a draw whose vertex work another thread did draws what it'd draw on its own,
    /// and work done for a draw that changed since, or w/ memory written since, gets redone by the draw
    #[test]
    fn draws_handed_out_draw_as_they_would() {
        const SIZE: u32 = 32;
        const BASE: u32 = 0x2000_0000;
        const INDICES: u32 = 0x6000;
        const VERTICES: u32 = 96;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let op = |opcode: u32, destination: u32, src1: u32, src2: u32| opcode << 26 | destination << 21 | src1 << 12 | src2 << 7;
        // o0 = c0 * v0, o1 = c1 * v1
        let program = [op(0x08, 0x00, 0x20, 0x00), op(0x08, 0x01, 0x21, 0x01), 0x22 << 26];
        unit.program[..program.len()].copy_from_slice(&program);
        unit.float_uniforms[0] = [0.9, 0.9, 1.0, 1.0];
        unit.float_uniforms[1] = [1.0 / 255.0; 4];
        unit.prepare();
        let fixed = [shader::ZERO; 16];

        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b11;
        registers[REG_ATTRIBUTE_BASE] = BASE >> 3;
        registers[REG_VS_NUM_INPUT_ATTRIBUTES] = 1;
        registers[REG_VS_BLOCK + SHADER_INPUT_MAP_LOW] = 0x10;
        // float positions, two of them, and four byte colors, each in its own array
        registers[REG_ATTRIBUTE_FORMAT_LOW] = (1 << 2 | 3) | (3 << 2 | 1) << 4;
        registers[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
        registers[REG_ATTRIBUTE_LOADER] = 0x100;
        registers[REG_ATTRIBUTE_LOADER + 2] = 8 << 16 | 1 << 28;
        registers[REG_ATTRIBUTE_LOADER + 3] = 0x800;
        registers[REG_ATTRIBUTE_LOADER + 4] = 1;
        registers[REG_ATTRIBUTE_LOADER + 5] = 4 << 16 | 1 << 28;
        registers[REG_VERTEX_COUNT] = VERTICES;
        registers[REG_INDEX_ARRAY] = INDICES | 1 << 31;

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut arrays = vec![0u8; 0x6000 + VERTICES as usize * 2];
        for vertex in 0..40usize {
            for component in 0..2 {
                let position = (random() & 0xFFFF) as f32 / 65536.0 * 1.8 - 0.9;
                arrays[0x100 + vertex * 8 + component * 4..][..4].copy_from_slice(&position.to_le_bytes());
            }
            for component in 0..4 {
                arrays[0x800 + vertex * 4 + component] = random() as u8;
            }
        }
        for index in 0..VERTICES as usize {
            arrays[INDICES as usize + index * 2..][..2].copy_from_slice(&((random() % 40) as u16).to_le_bytes());
        }
        let pixels = |memory: &mut Counted| {
            let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
            memory.read(COLOR, &mut pixels);
            pixels
        };

        // arrays in the part of memory that's in one piece, which go to the thread as bytes, and past it, which get decoded first
        for base in [0x0010_0000, BASE] {
            registers[REG_ATTRIBUTE_BASE] = base >> 3;
            let memory = || {
                let mut memory = Counted(ConsoleMemory::default(), 0);
                let at = memory.translate(base);
                memory.0.write(at, &arrays);
                memory
            };
            let alone = |registers: &[u32]| {
                let mut memory = memory();
                draw(registers, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true, None);
                pixels(&mut memory)
            };
            // the draw as handed out, culled since, and w/ memory written in between
            let mut culled = registers.clone();
            culled[REG_FACE_CULLING] = 1;
            for (drawn, write, holds) in [(&registers, false, true), (&culled, false, false), (&registers, true, false)] {
                let mut memory = memory();
                let handed = hand_out(&registers, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true).expect("handed out");
                if write {
                    memory.write(0x8000, &[1]);
                }
                assert_eq!(handed.holds(drawn, &unit, &unit, &fixed, memory.writes()), holds);
                let mut sample = None;
                draw_with_sample::<_, true>(drawn, &unit, &unit, &fixed, &mut memory, &mut Resources::default(), true, Some(handed), Some(&mut sample));
                let sample = sample.expect("both handed and synchronous CPU draws keep their outputs");
                assert_eq!(sample.indices, arrays[INDICES as usize..]);
                let unique: std::collections::HashSet<_> = sample.indices.as_chunks::<2>().0.iter().copied().collect();
                assert_eq!(sample.shaded.len(), unique.len());
                let order = sample.order.as_ref().unwrap();
                assert_eq!(order.len(), VERTICES as usize);
                let mut sources = HashMap::new();
                for (&compact, bytes) in order.iter().zip(sample.indices.as_chunks::<2>().0) {
                    let source = u16::from_le_bytes(*bytes);
                    if let Some(kept) = sources.insert(compact, source) { assert_eq!(kept, source); }
                }
                let (got, expected) = (pixels(&mut memory), alone(drawn));
                assert!(expected.chunks(4).filter(|pixel| *pixel != [0; 4]).count() > 50, "too little drawn to tell");
                assert!(got == expected, "base 0x{base:08X}, a draw that holds {holds} drew differently");
            }
        }
    }

    /// a random number generator for the translation tests, same numbers every run
    #[cfg(feature = "vulkan")]
    struct Random(u64);

    #[cfg(feature = "vulkan")]
    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        /// an arithmetic instruction of any kind, writing a temporary or the color, o2
        fn arithmetic(&mut self) -> u32 {
            let (wide, narrow, index, descriptor) = (self.next() % 0x80, self.next() % 0x20, self.next() % 4, 1 + self.next() % 127);
            let destination = if self.next().is_multiple_of(4) { 2 } else { 0x10 + self.next() % 16 };
            let ops = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13];
            match self.next() % 12 {
                0..=7 => ops[(self.next() % ops.len() as u32) as usize] << 26 | destination << 21 | index << 19 | wide << 12 | narrow << 7 | descriptor,
                8 => [0x18, 0x19, 0x1A, 0x1B][(self.next() % 4) as usize] << 26 | destination << 21 | index << 19 | narrow << 14 | wide << 7 | descriptor,
                9 => 0x2E << 26 | (self.next() % 8) << 24 | (self.next() % 8) << 21 | index << 19 | wide << 12 | narrow << 7 | descriptor,
                10 => 0b111 << 29 | destination << 24 | index << 22 | (self.next() % 0x20) << 17 | wide << 10 | narrow << 5 | descriptor & 0x1F,
                _ => 0b110 << 29 | destination << 24 | index << 22 | (self.next() % 0x20) << 17 | narrow << 12 | wide << 5 | descriptor & 0x1F,
            }
        }

        /// a condition of any kind for a flow instruction, in its bits
        fn condition(&mut self) -> u32 {
            (self.next() % 16) << 22
        }
    }

    /// the side of the square the translation tests draw into
    #[cfg(feature = "vulkan")]
    const TRANSLATION_SIZE: u32 = 32;

    /// what the translation tests draw w/, the position from o0 and the color from o2
    #[cfg(feature = "vulkan")]
    fn translation_registers() -> Vec<u32> {
        let mut registers = target_registers();
        registers[REG_VIEWPORT_XY] = 4 | 6 << 16;
        registers[REG_VIEWPORT_WIDTH] = float24(12.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(12.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = TRANSLATION_SIZE | ((TRANSLATION_SIZE - 1) << 12) | 1 << 24;
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8 | 1 | 4 << 4 | 1 << 12;
        registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
        registers[REG_DEPTHMAP_ENABLE] = 1;
        registers[REG_SHADER_OUTPUT_TOTAL] = 2;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 1] = 0x0B0A_0908;
        registers[REG_VS_OUTPUT_MASK] = 0b101;
        registers[REG_PRIMITIVE_CONFIG] = 0;
        registers
    }

    /// a unit running the program made some random words in,
    /// its flow moved along w/ it so the entry point matters, w/ random descriptors and uniforms, prepared,
    /// and all its words
    #[cfg(feature = "vulkan")]
    fn random_unit(random: &mut Random, program: impl FnOnce(&mut Random) -> Vec<u32>) -> (ShaderUnit, Vec<u32>) {
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        for descriptor in &mut unit.descriptors[1..] {
            *descriptor = random.next() & 0x7FFF_FFFF;
        }
        for uniform in unit.float_uniforms.iter_mut() {
            *uniform = std::array::from_fn(|_| match random.next() % 30 {
                0 => f32::INFINITY,
                1 => -0.0,
                _ => (random.next() % 2000) as f32 / 1000.0 - 1.0,
            });
        }
        for integer in &mut unit.int_uniforms {
            *integer = [(random.next() % 3) as u8, (random.next() % 8) as u8, (random.next() % 3) as u8, 0];
        }
        unit.bool_uniforms = random.next() as u16;
        // past instructions never run
        let skip = random.next() % 8;
        let mut words: Vec<u32> = (0..skip).map(|_| random.arithmetic()).collect();
        words.extend(program(random).into_iter().map(|word| match word >> 26 {
            0x24..=0x29 | 0x2C | 0x2D => word + (skip << 10),
            _ => word,
        }));
        unit.program[..words.len()].copy_from_slice(&words);
        unit.entry_point = skip;
        unit.prepare();
        (unit, words)
    }

    /// random inputs for a translation test's draw
    #[cfg(feature = "vulkan")]
    fn random_inputs(random: &mut Random) -> Vec<[shader::Vec4; shader::INPUT_REGISTERS]> {
        let mut inputs = vec![[shader::ZERO; shader::INPUT_REGISTERS]; 24];
        for input in &mut inputs {
            let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
            input[0] = [float() * 1.3, float() * 1.3, float() * 0.6 - 0.1, 1.0];
            for register in &mut input[1..] {
                *register = [float(), float(), float(), float()];
            }
        }
        inputs
    }

    /// the color and then the depth a draw leaves on the GPU
    #[cfg(feature = "vulkan")]
    fn draw_on_gpu(registers: &[u32], resources: &mut Resources, unit: &ShaderUnit, inputs: &[[shader::Vec4; shader::INPUT_REGISTERS]]) -> Vec<u8> {
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let mut memory = ConsoleMemory::default();
        memory.write(COLOR, &vec![0u8; bytes]);
        memory.write(DEPTH, &vec![0xFFu8; bytes]);
        let vertices = Vertices::Unshaded { vertex_shader: unit, geometry_shader: unit, inputs, order: None };
        rasterize(registers, &mut memory, resources, vertices);
        resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
        let mut out = vec![0u8; bytes * 2];
        memory.read(COLOR, &mut out[..bytes]);
        memory.read(DEPTH, &mut out[bytes..]);
        out
    }

    /// draws programs made by program w/ the GPU interpreting them and translated, and checks color and depth come out the same to the bit
    /// at least so many programs translated, and any other one only bc it can run on past its end
    #[cfg(feature = "vulkan")]
    fn draws_like_the_interpreter(cases: u32, least: u32, seed: u64, program: impl Fn(&mut Random) -> Vec<u32>) {
        let (Ok(mut translating), Ok(mut interpreting)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        translating.set_translates(true, true);
        interpreting.set_translates(false, true);
        let mut random = Random(seed);
        let registers = translation_registers();
        let mut translators = Resources { hardware: Some(translating.into()), ..Default::default() };
        let mut interpreters = Resources { hardware: Some(interpreting.into()), ..Default::default() };
        let mut drawn = 0;
        for case in 0..cases {
            let (unit, program) = random_unit(&mut random, &program);
            // the only program not translated is one that can run on into
            // the words after it, which the CPU shades, drawing a little
            // differently
            if let Err(error) = unit.translate(&output_semantics(&registers)) {
                assert!(error.contains("reachable instructions"), "case {case} not translated, {error}, program {program:08X?}");
                continue;
            }
            let inputs = random_inputs(&mut random);
            let translated = draw_on_gpu(&registers, &mut translators, &unit, &inputs);
            let interpreted = draw_on_gpu(&registers, &mut interpreters, &unit, &inputs);
            assert!(translated == interpreted, "case {case} draws differently translated, {:?}, program {program:08X?}", unit.translate(&output_semantics(&registers)).map(|glsl| glsl.len()));
            let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
            drawn += translated[..bytes].chunks(4).filter(|pixel| *pixel != [0; 4]).count();
        }
        let translations = translators.hardware.as_ref().unwrap().translations();
        eprintln!("{cases} programs, {translations} translated, {drawn} pixels drawn");
        assert!(drawn as u32 > cases * 40, "only {drawn} pixels drawn");
        assert!(translations as u32 >= least, "only {translations} of {cases} programs translated");
        assert_eq!(interpreters.hardware.as_ref().unwrap().translations(), 0);
    }

    /// 2D drawn on the near or far plane gets drawn when z only misses the plane by rounding, like on the console,
    /// and clipped when it's really outside, the same on the CPU,
    /// on the GPU interpreting the program and translated
    #[cfg(feature = "vulkan")]
    #[test]
    fn geometry_on_the_ends_of_the_z_range_is_drawn() {
        let mut registers = translation_registers();
        // color only, nothing but the clipping keeps a pixel out
        registers[REG_DEPTH_COLOR_MASK] = 0xF << 8;
        const IDENTITY: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
        let mut unit = ShaderUnit::new();
        unit.descriptors[0] = 0xF | IDENTITY;
        let mov = |destination: u32, source: u32| 0x13 << 26 | destination << 21 | source << 12;
        unit.program[..3].copy_from_slice(&[mov(0, 0), mov(2, 1), 0x22 << 26]);
        unit.prepare();
        let hardware = |translates: bool| {
            hardware::Hardware::new().ok().map(|mut hardware| {
                hardware.set_translates(translates, true);
                Resources { hardware: Some(hardware.into()), ..Default::default() }
            })
        };
        let (mut interpreting, mut translating) = (hardware(false), hardware(true));
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        for (z, drawn) in [(-0.5, true), (-1.000005, true), (5e-9, true), (-1.001, false), (1e-6, false)] {
            let inputs: Vec<[shader::Vec4; shader::INPUT_REGISTERS]> = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
                .into_iter()
                .map(|[x, y]| {
                    let mut input = [shader::ZERO; shader::INPUT_REGISTERS];
                    input[0] = [x, y, z, 1.0];
                    input[1] = [1.0, 0.0, 0.0, 1.0];
                    input
                })
                .collect();
            let mut memory = ConsoleMemory::default();
            memory.write(COLOR, &vec![0u8; bytes]);
            let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
            rasterize(&registers, &mut memory, &mut Resources::default(), vertices);
            let mut software = vec![0u8; bytes];
            memory.read(COLOR, &mut software);
            let red = software.chunks(4).filter(|pixel| ColorFormat::Rgba8.decode(pixel) == [255, 0, 0, 255]).count();
            assert_eq!(red > 0, drawn, "z {z} on the CPU, {red} pixels");
            for resources in [&mut interpreting, &mut translating].into_iter().flatten() {
                let gpu = draw_on_gpu(&registers, resources, &unit, &inputs);
                assert!(gpu[..bytes] == software[..], "z {z} on the GPU draws what the CPU does");
            }
        }
    }

    /// a program is shaded on the CPU while the compiler thread translates
    /// it and compiles its pipeline, then runs translated, drawing the same
    /// to the bit as the CPU and then as the interpreter, and the compiler
    /// stops with the GPU while it works.
    #[cfg(feature = "vulkan")]
    #[test]
    fn programs_translate_while_drawing_goes_on() {
        let (Ok(mut translating), Ok(mut interpreting)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        let Ok(mut placing) = hardware::Hardware::new() else { return };
        translating.set_translates(true, false);
        interpreting.set_translates(false, true);
        placing.set_shades(false);
        let mut placers = Resources { hardware: Some(placing.into()), ..Default::default() };
        let mut random = Random(24);
        let registers = translation_registers();
        let mut translators = Resources { hardware: Some(translating.into()), ..Default::default() };
        let mut interpreters = Resources { hardware: Some(interpreting.into()), ..Default::default() };
        // a loop around a call to after the end, then an if
        let (unit, _) = random_unit(&mut random, |random| {
            let mut arithmetic = || random.arithmetic();
            vec![
                0x13 << 26,
                0x29 << 26 | 4 << 10,
                0x24 << 26 | 8 << 10 | 2,
                arithmetic(),
                arithmetic(),
                0x27 << 26 | 1 << 22 | 7 << 10,
                arithmetic(),
                0x22 << 26,
                arithmetic(),
                arithmetic(),
            ]
        });
        let inputs = random_inputs(&mut random);
        let started = std::time::Instant::now();
        let mut draws = 0;
        loop {
            // a pipeline made before the draw is the one it uses
            let translated = translators.hardware.as_ref().unwrap().translated_pipelines() > 0;
            assert!(draws > 0 || !translated, "the first draw waited for its program to be translated");
            // shaded on the CPU until the translation is done, then the
            // interpreter's pipeline until the translated one is made
            let a = draw_on_gpu(&registers, &mut translators, &unit, &inputs);
            let interpreted = draw_on_gpu(&registers, &mut interpreters, &unit, &inputs);
            let alike = a == interpreted || (!translated && a == draw_on_gpu(&registers, &mut placers, &unit, &inputs));
            assert!(alike, "draw {draws} differs, translated {translated}");
            draws += 1;
            if translated {
                break;
            }
            assert!(started.elapsed().as_secs() < 60, "the program was never translated");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        eprintln!("translated after {draws} draws, {:?}", started.elapsed());
        // and one more the compiler is still busy w/ when everything goes
        let (unit, _) = random_unit(&mut random, |random| {
            std::iter::once(0x13 << 26).chain((0..60).map(|_| random.arithmetic())).chain([0x22 << 26]).collect()
        });
        draw_on_gpu(&registers, &mut translators, &unit, &inputs);
    }

    /// random fragment stages, every combiner source, operand, op and scale, buffer updates,
    /// the three texture units over the texels at textures, procedural textures, lighting,
    /// the alpha test and both depth modes
    #[cfg(feature = "vulkan")]
    fn random_fragment_stages(random: &mut Random, registers: &mut [u32], textures: u32) {
        for base in [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            registers[base] = random.next() & 0x0FFF_0FFF;
            registers[base + 1] = random.next() & 0x0077_7FFF;
            registers[base + 2] = (random.next() % 10) | ((random.next() % 10) << 16);
            registers[base + 3] = random.next();
            registers[base + 4] = random.next() & 0x0003_0003;
        }
        // the buffer updates and the buffer's first color
        registers[0x0E0] = random.next() & 0xFF00;
        registers[0x0FD] = random.next();
        // any of the units, unit 2 reading either coords, now and then a procedural texture
        registers[REG_TEXTURE_CONFIG] = random.next() & 0x2307 | (random.next().is_multiple_of(4) as u32) << 10;
        for (unit, base) in TEXTURE_UNIT_BASES.into_iter().enumerate() {
            registers[base] = random.next();
            registers[base + 1] = 8 | 8 << 16;
            // the filters and the wrap modes
            registers[base + 2] = (random.next() % 4) << 1 | (random.next() % 4) << 8 | (random.next() % 4) << 12;
            registers[base + 4] = (textures + unit as u32 * 0x100) >> 3;
            registers[if unit == 0 { base + 13 } else { base + 5 }] = 0;
        }
        registers[crate::lighting::REG_ENABLE] = random.next().is_multiple_of(3) as u32;
        // on or off, a function and a reference
        registers[REG_ALPHA_TEST] = random.next() & 0xFF71;
        registers[REG_DEPTHMAP_ENABLE] = random.next() & 1;
    }

    /// B05: random fragment stages bent so a specialized pipeline takes its shortcuts, the
    /// alpha test before lighting and the combiners (alpha inputs that read neither lighting
    /// nor a color channel of an earlier result, no DOT3_RGBA, the test on), or lighting
    /// left out (no stage reads it), still draw to the bit what the generic shader draws,
    /// which takes neither.
    #[cfg(feature = "vulkan")]
    #[test]
    fn specialized_shortcuts_draw_like_the_generic_shader() {
        let (Ok(mut generic), Ok(specialized)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        generic.set_generic(true);
        const TEXTURES: u32 = 0x8_0000;
        const STAGES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        let lit = |source: u32| source == 1 || source == 2;
        let chained = |source: u32| source > 6 && source != 0xE;
        let mut random = Random(77);
        let mut generics = Resources { hardware: Some(generic.into()), ..Default::default() };
        let mut specializeds = Resources { hardware: Some(specialized.into()), ..Default::default() };
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let (mut early, mut unlit, mut drawn) = (0, 0, 0);
        let (mut differing, mut dump) = (Vec::new(), Vec::new());
        for case in 0..240 {
            let mut registers = translation_registers();
            random_fragment_stages(&mut random, &mut registers, TEXTURES);
            if case % 2 == 0 {
                // the alpha test first: alpha inputs off lighting and off earlier colors
                for base in STAGES {
                    for i in 0..3 {
                        let shift = 16 + 4 * i;
                        let mut source = (registers[base] >> shift) & 0xF;
                        if lit(source) {
                            source = 3 + random.next() % 4;
                            registers[base] = registers[base] & !(0xF << shift) | source << shift;
                        }
                        let operand_shift = 12 + 4 * i;
                        if chained(source) && (registers[base + 1] >> operand_shift) & 7 >= 2 {
                            registers[base + 1] &= !(6 << operand_shift);
                        }
                    }
                    if registers[base + 2] & 0xF == 7 {
                        registers[base + 2] = registers[base + 2] & !0xF | 1;
                    }
                }
                registers[REG_ALPHA_TEST] |= 1;
                registers[crate::lighting::REG_ENABLE] = 1;
                early += 1;
            } else {
                // lighting on, but no stage reads it
                for base in STAGES {
                    for shift in [0, 4, 8, 16, 20, 24] {
                        if lit((registers[base] >> shift) & 0xF) {
                            registers[base] = registers[base] & !(0xF << shift) | (3 + random.next() % 4) << shift;
                        }
                    }
                }
                registers[crate::lighting::REG_ENABLE] = 1;
                unlit += 1;
            }
            // lighting in the inputs the operations leave unread, as Fire Emblem Awakening's
            // pass-through stages have, which must not keep the shortcuts from applying
            for base in STAGES {
                for (sources_shift, op) in [(0, registers[base + 2] & 0xF), (16, (registers[base + 2] >> 16) & 0xF)] {
                    if op == 0 {
                        registers[base] = registers[base] & !(0xF << (sources_shift + 4)) | 1 << (sources_shift + 4);
                    }
                    if !(op == 4 || op >= 8) {
                        registers[base] = registers[base] & !(0xF << (sources_shift + 8)) | 2 << (sources_shift + 8);
                    }
                }
            }
            // the shader's conditions hold, so the shortcuts are what is drawn, worked out
            // the way the pipeline's key holds the registers
            let mut fragment = [0u32; 28];
            for (stage, base) in STAGES.into_iter().enumerate() {
                fragment[stage] = registers[base] & 0x0FFF_0FFF;
                fragment[6 + stage] = registers[base + 1] & 0x0077_7FFF;
                fragment[12 + stage] = registers[base + 2] & 0x000F_000F;
            }
            fragment[27] = registers[REG_ALPHA_TEST] & 0x71;
            let (alpha_first, reads_lighting) = hardware::fragment_shortcuts(&fragment);
            assert!(if case % 2 == 0 { alpha_first } else { !reads_lighting }, "case {case} misses its shortcut");
            let texels: Vec<u8> = (0..0x300).map(|_| random.next() as u8).collect();
            let triangles: Vec<Vec<Vertex>> = (0..4)
                .map(|_| {
                    (0..3)
                        .map(|_| {
                            let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
                            let w = 1.5 + float();
                            Vertex {
                                clip: [float() * w, float() * w, (float() * 0.5 - 0.5) * w, w],
                                color: [float().abs(), float().abs(), float().abs(), float().abs()],
                                texcoords: [[float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0]],
                                quaternion: [float(), float(), float(), float()],
                                view: [float(), float(), float()],
                                texcoord0_w: 1.0,
                            }
                        })
                        .collect()
                })
                .collect();
            let mut results = Vec::new();
            for resources in [&mut generics, &mut specializeds] {
                let mut memory = ConsoleMemory::default();
                memory.write(COLOR, &vec![0u8; bytes]);
                memory.write(DEPTH, &vec![0xFFu8; bytes]);
                memory.write(TEXTURES, &texels);
                for triangle in &triangles {
                    rasterize_shaded(&registers, &mut memory, resources, triangle);
                }
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                let mut out = vec![0u8; bytes * 2];
                memory.read(COLOR, &mut out[..bytes]);
                memory.read(DEPTH, &mut out[bytes..]);
                results.push(out);
            }
            drawn += results[0][..bytes].iter().any(|&b| b != 0) as u32;
            if results[0] != results[1] {
                differing.push(case);
            }
            dump.extend_from_slice(&results[1]);
        }
        // ZAKURO_DUMP_SHORTCUTS=<file> keeps the specialized results, to compare builds of the shader
        if let Some(path) = std::env::var_os("ZAKURO_DUMP_SHORTCUTS") {
            std::fs::write(path, &dump).unwrap();
            eprintln!("differing cases: {differing:?}");
            return;
        }
        // case 183 differs from the generic shader with the shaders from before the shortcuts
        // too (Awakening-Port B06), and the specialized output is the same either way
        assert_eq!(differing, [183], "cases differing from the generic shader");
        assert!(early > 100 && unlit > 100 && drawn > 120, "{early} alpha-first, {unlit} unlit, {drawn} drew something");
    }

    /// random fragment lighting set up in the registers: lights with colors, positions,
    /// spot directions, distance attenuation and flags, any count of them, any lookup
    /// configuration, inputs, abs and scales, bump and shadow from the textures, and random
    /// lookup tables.
    #[cfg(feature = "vulkan")]
    fn random_lighting(random: &mut Random, registers: &mut [u32], tables: &mut crate::lighting::Tables) {
        use crate::lighting::*;
        registers[REG_ENABLE] = 1;
        registers[REG_DISABLE] = 0;
        // a half float (10-bit mantissa, 5-bit exponent) between about 1/32 and 16
        let half = |random: &mut Random| (random.next() & 0x83FF) | ((10 + random.next() % 10) << 10);
        for light in 0..8 {
            let block = REG_LIGHTS + light * 0x10;
            for color in 0..4 {
                registers[block + color] = random.next() & 0x3FFF_FFFF;
            }
            registers[block + 4] = half(random) | half(random) << 16;
            registers[block + 5] = half(random);
            registers[block + 6] = random.next() & 0x1FFF_1FFF;
            registers[block + 7] = random.next() & 0x1FFF;
            registers[block + 9] = random.next() & 0xF;
            // distance bias and scale, 12-bit mantissas with exponents near 1
            let near_one = |random: &mut Random| (random.next() & 0x8_0FFF) | ((60 + random.next() % 6) << 12);
            registers[block + 10] = near_one(random);
            registers[block + 11] = near_one(random);
        }
        registers[REG_GLOBAL_AMBIENT] = random.next() & 0x3FFF_FFFF;
        registers[REG_LIGHT_COUNT] = random.next() & 7;
        let config = [0, 1, 2, 3, 4, 5, 6, 8][(random.next() % 8) as usize];
        let shadow = (random.next() % 4 == 0) as u32;
        registers[REG_CONFIG0] = shadow
            | (random.next() & 0xC)
            | config << 4
            | (random.next() & 0xF_0000)
            | (random.next() & 0xF << 22)
            | (random.next() & 1) << 27
            | (random.next() % 3) << 28
            | (random.next() & 1) << 30;
        registers[REG_CONFIG1] = random.next();
        registers[REG_TABLE_ABSOLUTE] = random.next();
        registers[REG_TABLE_INPUT] = random.next();
        registers[REG_TABLE_SCALE] = random.next();
        registers[REG_LIGHT_SLOTS] = random.next();
        let mut index = vec![0u32; REG_TABLE_INDEX + 1];
        for table in 0..TABLES as u32 {
            index[REG_TABLE_INDEX] = table << 8;
            let entries: Vec<u32> = (0..256).map(|_| random.next() & 0xFF_FFFF).collect();
            tables.write_all(&mut index, [&entries, &[]]);
        }
    }

    /// B05: lit draws, with lighting read by the combiners, draw the same with the
    /// specialized shader as with the generic one, over random lighting set-ups.
    /// ZAKURO_DUMP_LIGHTING=<file> keeps the specialized then the generic results, to compare
    /// builds of the shader byte for byte.
    #[cfg(feature = "vulkan")]
    #[test]
    fn lit_draws_specialized_like_the_generic_shader() {
        let (Ok(mut generic), Ok(specialized)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        generic.set_generic(true);
        const TEXTURES: u32 = 0x8_0000;
        const STAGES: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
        let mut random = Random(91);
        let mut generics = Resources { hardware: Some(generic.into()), ..Default::default() };
        let mut specializeds = Resources { hardware: Some(specialized.into()), ..Default::default() };
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let (mut drawn, mut differing, mut dump) = (0, Vec::new(), [Vec::new(), Vec::new()]);
        for case in 0..200 {
            let mut registers = translation_registers();
            random_fragment_stages(&mut random, &mut registers, TEXTURES);
            // a third of the inputs read the primary or the secondary fragment color
            for base in STAGES {
                for shift in [0, 4, 8, 16, 20, 24] {
                    if random.next() % 3 == 0 {
                        registers[base] = registers[base] & !(0xF << shift) | (1 + random.next() % 2) << shift;
                    }
                }
            }
            let mut tables = crate::lighting::Tables::default();
            random_lighting(&mut random, &mut registers, &mut tables);
            let texels: Vec<u8> = (0..0x300).map(|_| random.next() as u8).collect();
            let triangles: Vec<Vec<Vertex>> = (0..4)
                .map(|_| {
                    (0..3)
                        .map(|_| {
                            let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
                            let w = 1.5 + float();
                            Vertex {
                                clip: [float() * w, float() * w, (float() * 0.5 - 0.5) * w, w],
                                color: [float().abs(), float().abs(), float().abs(), float().abs()],
                                texcoords: [[float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0]],
                                quaternion: [float(), float(), float(), float()],
                                view: [float() * 4.0, float() * 4.0, float() * 4.0],
                                texcoord0_w: 1.0,
                            }
                        })
                        .collect()
                })
                .collect();
            let mut results = Vec::new();
            for resources in [&mut generics, &mut specializeds] {
                resources.light_tables.restore(&tables.saved());
                let mut memory = ConsoleMemory::default();
                memory.write(COLOR, &vec![0u8; bytes]);
                memory.write(DEPTH, &vec![0xFFu8; bytes]);
                memory.write(TEXTURES, &texels);
                for triangle in &triangles {
                    rasterize_shaded(&registers, &mut memory, resources, triangle);
                }
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                let mut out = vec![0u8; bytes];
                memory.read(COLOR, &mut out);
                results.push(out);
            }
            drawn += results[0].iter().any(|&b| b != 0) as u32;
            if results[0] != results[1] {
                differing.push(case);
            }
            dump[0].extend_from_slice(&results[1]);
            dump[1].extend_from_slice(&results[0]);
        }
        if let Some(path) = std::env::var_os("ZAKURO_DUMP_LIGHTING") {
            std::fs::write(path, dump.concat()).unwrap();
            eprintln!("lit cases differing from the generic shader: {differing:?}, {drawn} drew something");
            return;
        }
        // case 104 differs from the generic shader with the shaders from before the lighting
        // shape too (Awakening-Port B06), and the specialized output is the same either way
        assert_eq!(differing, [104], "lit cases differing from the generic shader");
        assert!(drawn > 140, "{drawn} drew something");
    }

    /// the generic fragment shader, which draws while the one made for a
    /// combination compiles, draws what that one draws, to the bit, over
    /// random fragment stages, with the triangles placed by the CPU and with
    /// the vertices shaded on the GPU.
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_generic_fragment_shader_draws_like_the_specialized_ones() {
        let (Ok(mut generic), Ok(specialized)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        generic.set_generic(true);
        const TEXTURES: u32 = 0x8_0000;
        let mut random = Random(25);
        let mut generics = Resources { hardware: Some(generic.into()), ..Default::default() };
        let mut specializeds = Resources { hardware: Some(specialized.into()), ..Default::default() };
        let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
        let (mut drawn, mut differing) = (0, 0);
        for case in 0..180 {
            let mut registers = translation_registers();
            random_fragment_stages(&mut random, &mut registers, TEXTURES);
            let texels: Vec<u8> = (0..0x300).map(|_| random.next() as u8).collect();
            let mut results = Vec::new();
            if case < 120 {
                let triangles: Vec<Vec<Vertex>> = (0..4)
                    .map(|_| {
                        (0..3)
                            .map(|_| {
                                let mut float = || (random.next() % 2000) as f32 / 1000.0 - 1.0;
                                let w = 1.5 + float();
                                Vertex {
                                    clip: [float() * w, float() * w, (float() * 0.5 - 0.5) * w, w],
                                    color: [float().abs(), float().abs(), float().abs(), float().abs()],
                                    texcoords: [[float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0], [float() * 2.0, float() * 2.0]],
                                    quaternion: [float(), float(), float(), float()],
                                    view: [float(), float(), float()],
                                    texcoord0_w: 1.0,
                                }
                            })
                            .collect()
                    })
                    .collect();
                for resources in [&mut generics, &mut specializeds] {
                    let mut memory = ConsoleMemory::default();
                    memory.write(COLOR, &vec![0u8; bytes]);
                    memory.write(DEPTH, &vec![0xFFu8; bytes]);
                    memory.write(TEXTURES, &texels);
                    for triangle in &triangles {
                        rasterize_shaded(&registers, &mut memory, resources, triangle);
                    }
                    resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                    let mut out = vec![0u8; bytes * 2];
                    memory.read(COLOR, &mut out[..bytes]);
                    memory.read(DEPTH, &mut out[bytes..]);
                    results.push(out);
                }
            } else {
                // everything lighting and the units read,
                // each output register moved from the input register of its number, the position, the quaternion,
                // the color, the view and the coords
                registers[REG_SHADER_OUTPUT_TOTAL] = 6;
                let map = [0x0302_0100, 0x0706_0504, 0x0B0A_0908, 0x1F14_1312, 0x0F0E_0D0C, 0x1F1F_1716];
                registers[REG_SHADER_OUTPUT_MAP..REG_SHADER_OUTPUT_MAP + 6].copy_from_slice(&map);
                registers[REG_VS_OUTPUT_MASK] = 0b11_1111;
                let moves = (0..6).map(|register| 0x13 << 26 | register << 21 | register << 12);
                let (unit, _) = random_unit(&mut random, |_| moves.chain([0x22 << 26]).collect());
                let inputs = random_inputs(&mut random);
                for resources in [&mut generics, &mut specializeds] {
                    let vertices = Vertices::Unshaded { vertex_shader: &unit, geometry_shader: &unit, inputs: &inputs, order: None };
                    let mut memory = ConsoleMemory::default();
                    memory.write(COLOR, &vec![0u8; bytes]);
                    memory.write(DEPTH, &vec![0xFFu8; bytes]);
                    memory.write(TEXTURES, &texels);
                    rasterize(&registers, &mut memory, resources, vertices);
                    resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                    let mut out = vec![0u8; bytes * 2];
                    memory.read(COLOR, &mut out[..bytes]);
                    memory.read(DEPTH, &mut out[bytes..]);
                    results.push(out);
                }
            }
            // the coords the units and the procedural texture read get interpolated however the driver likes for
            // each shader, which now and then puts a texel's weight a hair apart and a channel a step off
            // everything else comes out the same to the bit, the combiners, lighting, the tests and depth
            let coordinates = registers[REG_TEXTURE_CONFIG] & 0x407 != 0;
            let stages: Vec<u32> = [0x0C0, 0x0C1, 0x0C2, 0x0C4, 0x0E0, REG_TEXTURE_CONFIG, REG_ALPHA_TEST].map(|r| registers[r]).to_vec();
            for (i, (a, b)) in results[0].chunks(4).zip(results[1].chunks(4)).enumerate() {
                let apart = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                let allowed = if coordinates && i < bytes / 4 { 1 } else { 0 };
                assert!(apart <= allowed, "case {case}, pixel {i} is {a:?} through the generic shader, {b:?} through its own, {stages:08X?}");
                differing += (apart > 0) as usize;
            }
            drawn += results[0][..bytes].chunks(4).filter(|pixel| *pixel != [0; 4]).count();
        }
        eprintln!("{drawn} pixels drawn, {differing} a step off");
        assert!(drawn > 180 * 40, "only {drawn} pixels drawn");
        assert!(differing * 100 < drawn, "{differing} of {drawn} pixels a step off");
    }

    /// programs of every instruction, w/ flow of every kind going forward, draw the same translated as interpreted, to the bit
    #[cfg(feature = "vulkan")]
    #[test]
    fn translated_shaders_draw_like_the_interpreter() {
        draws_like_the_interpreter(200, 200, 21, |random| {
            // the position as it comes, then instructions of every kind,
            // flow only going forward so every program ends, and blocks ending inside the program,
            // past it are words of zero that run to the end of the program memory
            let length = 4 + random.next() % 28;
            let mut program = vec![0x13 << 26];
            for at in 1..length {
                let forward = at + 1 + random.next() % (length - at);
                let (count, condition) = ((random.next() % 4).min(length - forward), random.condition());
                program.push(match random.next() % 16 {
                    0..=11 => random.arithmetic(),
                    12 => [0x24, 0x25, 0x26, 0x27, 0x28][(random.next() % 5) as usize] << 26 | condition | forward << 10 | count,
                    13 => [0x2C, 0x2D][(random.next() % 2) as usize] << 26 | condition | forward << 10 | count,
                    14 => 0x29 << 26 | (random.next() % 4) << 22 | (at + 1 + random.next() % 3).min(length - 1) << 10,
                    _ => [0x20 << 26, 0x23 << 26 | condition][(random.next() % 2) as usize],
                });
            }
            program.push(0x22 << 26);
            program
        });
    }

    /// programs that run on till the interpreter gives up on them (a body writing the color repeated by a jump
    /// back) stop at the same instruction translated however long the body,
    /// so the color comes out the same to the bit
    #[cfg(feature = "vulkan")]
    #[test]
    fn programs_that_never_end_draw_like_the_interpreter() {
        draws_like_the_interpreter(60, 60, 23, |random| {
            let body = 1 + random.next() % 9;
            let mut program = vec![0x13 << 26];
            program.extend((0..body).map(|_| random.arithmetic()));
            // back to the body's start when its boolean says so, which half the time is always
            program.push((0x2D << 26) | ((random.next() % 16) << 22) | (1 << 10) | (random.next() % 2));
            program.push(0x22 << 26);
            program
        });
    }

    /// the programs a saved programs file holds, ZAKURO_PROGRAMS naming it
    /// (local/notes/as-battle-programs.bin has ORAS's battle ones), drawn
    /// translated and interpreted on the GPU with uniforms of every kind,
    /// counting the draws and pixels that differ. GPUs round the two a bit
    /// differently (fused multiplies and the like), so it says rather than
    /// asserts. run with --ignored --nocapture.
    #[cfg(feature = "vulkan")]
    #[test]
    #[ignore]
    fn saved_programs_draw_like_the_interpreter() {
        let Some(path) = std::env::var_os("ZAKURO_PROGRAMS") else { return };
        let (Ok(mut translating), Ok(mut interpreting)) = (hardware::Hardware::new(), hardware::Hardware::new()) else {
            return;
        };
        translating.set_translates(true, true);
        interpreting.set_translates(false, true);
        let mut translators = Resources { hardware: Some(translating.into()), ..Default::default() };
        let mut interpreters = Resources { hardware: Some(interpreting.into()), ..Default::default() };
        let registers = translation_registers();
        let bytes = std::fs::read(path).unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let mut random = Random(31);
        let (mut at, mut drawn, mut programs, mut cases, mut differing, mut pixels) = (12, 0, 0, 0, 0, 0);
        for _ in 0..word(8) {
            let (entry, length, descriptors) = (word(at + 8), word(at + 12) as usize, word(at + 16) as usize);
            at += 20;
            let words: Vec<u32> = (0..length + descriptors).map(|i| word(at + 4 * i)).collect();
            at += 4 * (length + descriptors);
            for case in 0..4 {
                let mut unit = ShaderUnit::new();
                unit.program[..length].copy_from_slice(&words[..length]);
                unit.descriptors[..descriptors].copy_from_slice(&words[length..]);
                for uniform in unit.float_uniforms.iter_mut() {
                    *uniform = std::array::from_fn(|_| (random.next() % 2000) as f32 / 1000.0 - 1.0);
                }
                for integer in &mut unit.int_uniforms {
                    *integer = [(random.next() % 3) as u8, (random.next() % 8) as u8, (random.next() % 3) as u8, 0];
                }
                unit.bool_uniforms = random.next() as u16;
                unit.entry_point = entry;
                unit.prepare();
                unit.translate(&output_semantics(&registers)).unwrap();
                let inputs = random_inputs(&mut random);
                let translated = draw_on_gpu(&registers, &mut translators, &unit, &inputs);
                let interpreted = draw_on_gpu(&registers, &mut interpreters, &unit, &inputs);
                let bytes = (TRANSLATION_SIZE * TRANSLATION_SIZE * 4) as usize;
                let off = translated[..bytes].chunks(4).zip(interpreted[..bytes].chunks(4)).filter(|(a, b)| a != b).count();
                cases += 1;
                differing += usize::from(translated != interpreted);
                pixels += off;
                let _ = case;
                drawn += translated[..bytes].chunks(4).filter(|pixel| *pixel != [0; 4]).count();
            }
            programs += 1;
        }
        let hardware = translators.hardware.as_ref().unwrap();
        eprintln!(
            "{programs} programs, {} translated, {} translated pipelines made, {cases} draws, {differing} differ, {pixels} of {drawn} pixels drawn differ",
            hardware.translations(),
            hardware.translated_pipelines()
        );
    }

    /// programs laid out the way the SDK's compiler lays them out, a main
    /// part calling subroutines after its end, each running into the next
    /// one where its call ends it, with ifs, loops, breaks and calls of
    /// their own, draw the same translated as interpreted, to the bit. a
    /// jump out of a loop leaves the loop's block over the call's, which
    /// then never ends, and execution runs on to the end of the program
    /// memory, so some of them stay interpreted, as they should.
    #[cfg(feature = "vulkan")]
    #[test]
    fn subroutines_draw_like_the_interpreter() {
        draws_like_the_interpreter(150, 100, 22, |random| {
            let routines = 1 + random.next() % 5;
            let main = 3 + random.next() % 8;
            let lengths: Vec<u32> = (0..routines).map(|_| 2 + random.next() % 10).collect();
            let starts: Vec<u32> = lengths
                .iter()
                .scan(main + 1, |at, &length| {
                    let start = *at;
                    *at += length;
                    Some(start)
                })
                .collect();
            let call = |random: &mut Random, after: u32| -> Option<u32> {
                // only routines further on, so nothing calls itself
                let first = starts.iter().position(|&start| start > after)?;
                let routine = first + (random.next() as usize % (starts.len() - first));
                let opcode = [0x24, 0x25, 0x26][(random.next() % 3) as usize];
                Some(opcode << 26 | random.condition() | starts[routine] << 10 | lengths[routine])
            };
            // the position as it comes, then the main part
            let mut program = vec![0x13 << 26];
            for at in 1..main {
                program.push(match random.next() % 4 {
                    0 => call(random, at).unwrap_or_else(|| random.arithmetic()),
                    _ => random.arithmetic(),
                });
            }
            program.push(0x22 << 26);
            // the subroutines, ifs and jumps forward inside themselves, and breaks inside their loops,
            // a break w/ no loop open would close the call too and run on into the next subroutine
            for (&start, &length) in starts.iter().zip(&lengths) {
                let end = start + length;
                let mut looped = 0;
                for at in start..end {
                    let forward = at + 1 + random.next() % (end - at);
                    let count = (random.next() % 3).min(end - forward);
                    let word = match random.next() % 10 {
                        0 if at + 1 < end => {
                            let opcode = [0x27, 0x28][(random.next() % 2) as usize];
                            opcode << 26 | random.condition() | forward << 10 | count
                        }
                        1 if at + 1 < end => [0x2C, 0x2D][(random.next() % 2) as usize] << 26 | random.condition() | forward << 10,
                        2 => call(random, end - 1).unwrap_or_else(|| random.arithmetic()),
                        3 if at + 2 < end && at >= looped => {
                            let last = (at + 1 + random.next() % (end - at - 1)).min(end - 1);
                            looped = last + 1;
                            0x29 << 26 | (random.next() % 4) << 22 | last << 10
                        }
                        4 if at < looped => 0x23 << 26 | random.condition(),
                        _ => random.arithmetic(),
                    };
                    program.push(word);
                }
            }
            program
        });
    }

    /// a texture that's rows of a buffer the GPU just drew samples the same from a copy the GPU makes as from
    /// memory once it has the buffer, whether the buffer holds colors or depth and stencil
    #[cfg(feature = "vulkan")]
    #[test]
    fn textures_drawn_on_the_gpu_sample_like_memory() {
        for depth in [false, true] {
            textures_drawn_on_the_gpu_sample_like_memory_from(depth);
        }
    }

    #[cfg(feature = "vulkan")]
    fn textures_drawn_on_the_gpu_sample_like_memory_from(depth: bool) {
        let (Ok(first), Ok(second)) = (hardware::Hardware::new(), hardware::Hardware::new()) else { return };
        const SIZE: u32 = 32;
        const TARGET: u32 = 0x10_0000;
        let mut drawing = target_registers();
        drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        if depth {
            // depth always written, the stencil as it comes, the depth being -z like titles map it
            drawing[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            drawing[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
            drawing[REG_DEPTHMAP_ENABLE] = 1;
        }
        // the second draw fills a buffer half as tall w/ rows 8 to 23 of the first,
        // or of its depth buffer read as colors, as its texture, straight from the combiners
        let mut sampling = target_registers();
        sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        sampling[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        sampling[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 4.0);
        sampling[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE / 2 - 1) << 12) | 1 << 24;
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = (SIZE / 2) | (SIZE << 16);
        let source = if depth { DEPTH } else { COLOR };
        sampling[REG_TEXTURE0_ADDRESS] = (source + 8 * SIZE * 4) >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }

        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let triangles: Vec<Vec<Vertex>> = (0..30)
            .map(|_| {
                let color = [random(), random(), random(), random()];
                (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -random(), 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect()
            })
            .collect();
        // a triangle over the whole target, the texture spread across it
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [1.0; 4],
                texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();

        // once w/ the texture copied on the GPU, once w/ memory given the drawing back first
        let mut results = Vec::new();
        for (hardware, back_first) in [(first, false), (second, true)] {
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            for triangle in &triangles {
                rasterize_shaded(&drawing, &mut memory, &mut resources, triangle);
            }
            if back_first {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut sampled = vec![0u8; (SIZE * SIZE / 2 * 4) as usize];
            memory.read(TARGET, &mut sampled);
            results.push(sampled);
        }
        assert!(results[0] == results[1], "reading {}", if depth { "depth" } else { "colors" });
        let colors: std::collections::HashSet<&[u8]> = results[0].chunks(4).collect();
        assert!(colors.len() > 8, "only {} colors", colors.len());
    }

    /// a texture read out of a buffer whose rows of tiles never line up with its own has what was drawn there:
    /// the GPU can't move those tiles, and only a draw into the rows may throw them away.
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_texture_of_another_width_keeps_what_was_drawn_with_overwrite_discard() {
        const TARGET: u32 = 0x10_0000;
        let mut results = Vec::new();
        for (discard, back_first) in [(true, false), (false, false), (true, true)] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            (hardware.surface_reuse, hardware.overwrite_discard) = (true, discard);
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let mut drawing = target_registers();
            sized(&mut drawing, 24, 32);
            let mut model = cover(-0.5, RED);
            for (vertex, [x, y]) in model.iter_mut().zip([[-1.0, -1.0], [1.0, -1.0], [-1.0, -0.6]]) {
                vertex.clip = [x, y, -0.5, 1.0];
            }
            rasterize_shaded(&drawing, &mut memory, &mut resources, &model);
            if back_first {
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            }
            let mut sampling = target_registers();
            sized(&mut sampling, 64, 16);
            sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
            sampling[REG_TEXTURE_CONFIG] = 1;
            sampling[REG_TEXTURE0_DIMENSIONS] = 16 | (64 << 16);
            sampling[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
            sampling[0x0C0] = 0x3 | (0x3 << 16);
            for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                sampling[stage] = 0xF | (0xF << 16);
            }
            let mut quad = cover(-0.5, RED);
            for (vertex, [x, y, u, v]) in quad.iter_mut().zip([[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]) {
                vertex.clip = [x, y, -0.5, 1.0];
                vertex.texcoords[0] = [u, v];
            }
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut sampled = vec![0u8; 64 * 16 * 4];
            memory.read(TARGET, &mut sampled);
            results.push(sampled);
        }
        let first = results[2].clone();
        assert!(first.chunks(4).any(|p| p != &first[first.len() - 4..]), "nothing was drawn");
        assert!(results[1] == first, "without the switch");
        assert!(results[0] == first, "with the switch");
    }

    /// models get smooth edges in the buffer they are drawn into also where that isn't the one a screen is transferred
    /// from: made smaller or copied into it, or drawn over it as a picture. one models read, a shadow map, stays exact.
    /// the scene's buffer is cleared by a fill, or by one of half of it and a rectangle drawn over it all.
    #[cfg(feature = "vulkan")]
    #[test]
    fn models_are_smoothed_in_buffers_that_reach_a_screen_by_way_of_another() {
        const SCREEN: u32 = 0x10_0000;
        const LINEAR: u32 = 0x20_0000;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Way {
            Transferred { wide: bool },
            Drawn,
            ReadByModels,
        }
        let ways = [Way::Transferred { wide: true }, Way::Transferred { wide: false }, Way::Drawn, Way::ReadByModels];
        for (way, by_rectangle, reuse) in ways.into_iter().flat_map(|way| [(way, false, true), (way, true, true), (way, true, false)]) {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.samples = 4;
            (hardware.surface_reuse, hardware.overwrite_discard) = (reuse, reuse);
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let width = if way == (Way::Transferred { wide: true }) { 64 } else { 32 };
            let mut scene = target_registers();
            sized(&mut scene, width, 32);
            // depth always written
            scene[REG_DEPTH_COLOR_MASK] |= 1 << 12;
            scene[REG_DEPTH_BUFFER_ADDRESS] = 0x8000 >> 3;
            // depth without a stencil, which the rectangle would leave
            scene[REG_DEPTH_BUFFER_FORMAT] = 2;
            let mut rectangle = scene.clone();
            rectangle[REG_DEPTH_COLOR_MASK] |= 1 | 1 << 4;
            let mut picture = target_registers();
            sized(&mut picture, 32, 32);
            picture[REG_COLOR_BUFFER_ADDRESS] = SCREEN >> 3;
            picture[REG_DEPTH_BUFFER_ADDRESS] = 0xC000 >> 3;
            picture[REG_TEXTURE_CONFIG] = 1;
            picture[REG_TEXTURE0_DIMENSIONS] = 32 | (32 << 16);
            picture[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
            picture[0x0C0] = 0x3 | (0x3 << 16);
            for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                picture[stage] = 0xF | (0xF << 16);
            }
            let mut model = cover(-0.5, RED);
            for (vertex, [x, y, z]) in model.iter_mut().zip([[-0.9, -0.8, -0.3], [0.9, -0.5, -0.5], [-0.2, 0.9, -0.7]]) {
                vertex.clip = [x, y, z, 1.0];
            }
            let mut over = cover(-0.5, RED);
            if way == Way::ReadByModels {
                picture[REG_DEPTH_COLOR_MASK] |= 1 << 12;
                over[1].clip[2] = -0.6;
            }
            let transfer = |input, output, input_width, tiled| hardware::Transfer {
                input,
                output,
                input_width,
                input_height: 32,
                output_width: 32,
                output_height: 32,
                copy: (32, 32),
                scale: (input_width / 32, 1),
                flip: false,
                input_linear: false,
                output_tiled: tiled,
                input_format: ColorFormat::Rgba8,
                output_format: ColorFormat::Rgba8,
                keep_alpha: false,
            };
            for _ in 0..4 {
                for (addr, size) in [(COLOR, width * 32 * 4), (0x8000, width * 32 * 3)] {
                    let size = if by_rectangle { size / 2 } else { size };
                    let fill = vec![0u8; size as usize];
                    memory.write(addr, &fill);
                    resources.hardware.as_mut().unwrap().filled(addr, &fill).unwrap();
                }
                if by_rectangle {
                    let corners = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [-1.0, 1.0], [1.0, -1.0], [1.0, 1.0]];
                    let of = |[x, y]: [f32; 2]| Vertex { clip: [x, y, 0.0, 1.0], ..cover(0.0, [0.0; 4]).remove(0) };
                    rasterize_shaded(&rectangle, &mut memory, &mut resources, &corners.map(of));
                }
                rasterize_shaded(&scene, &mut memory, &mut resources, &model);
                match way {
                    Way::Transferred { .. } => {
                        let down = transfer(COLOR, SCREEN, width, true);
                        assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &down).unwrap());
                    }
                    Way::Drawn | Way::ReadByModels => {
                        rasterize_shaded(&picture, &mut memory, &mut resources, &over);
                    }
                }
                let shown = transfer(SCREEN, LINEAR, 32, false);
                assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &shown).unwrap());
            }
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut drawn = vec![0u8; (width * 32 * 4) as usize];
            memory.read(COLOR, &mut drawn);
            let between = drawn.as_chunks::<4>().0.iter().filter(|&p| !matches!(ColorFormat::Rgba8.decode(p)[0], 0 | 255)).count();
            assert_eq!(between > 10, way != Way::ReadByModels, "{way:?}, by a rectangle {by_rectangle}, reuse {reuse}: {between} pixels between the model's color and none");
        }
    }

    /// the bottom screen's picture drawn into the first rows of the top one's buffer, which a fill of those alone clears,
    /// has smooth edges too, and the rows past them keep what the top one's drew.
    #[cfg(feature = "vulkan")]
    #[test]
    fn models_are_smoothed_in_the_rows_a_fill_cleared_and_the_rest_is_kept() {
        const LINEAR: u32 = 0x20_0000;
        const DEPTHS: u32 = 0x8000;
        let mut results = Vec::new();
        for samples in [1, 4] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.samples = samples;
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let mut model = cover(-0.5, RED);
            for (vertex, [x, y, z]) in model.iter_mut().zip([[-0.9, -0.8, -0.3], [0.9, -0.5, -0.5], [-0.2, 1.0, -0.7]]) {
                vertex.clip = [x, y, z, 1.0];
            }
            for picture in 0..8 {
                let height = if picture % 2 == 0 { 32 } else { 24 };
                let mut scene = target_registers();
                sized(&mut scene, 32, height);
                scene[REG_DEPTH_COLOR_MASK] |= 1 << 12;
                scene[REG_DEPTH_BUFFER_ADDRESS] = DEPTHS >> 3;
                let hardware = resources.hardware.as_mut().unwrap();
                // in two halves, as titles give both of the console's fill units one
                let half = 32 * height * 4 / 2;
                for addr in [COLOR, COLOR + half, DEPTHS, DEPTHS + half] {
                    let fill = vec![0u8; half as usize];
                    memory.write(addr, &fill);
                    hardware.filled(addr, &fill).unwrap();
                }
                rasterize_shaded(&scene, &mut memory, &mut resources, &model);
                let transfer = hardware::Transfer {
                    input: COLOR,
                    output: LINEAR,
                    input_width: 32,
                    input_height: height,
                    output_width: 32,
                    output_height: height,
                    copy: (32, height),
                    scale: (1, 1),
                    flip: false,
                    input_linear: false,
                    output_tiled: false,
                    input_format: ColorFormat::Rgba8,
                    output_format: ColorFormat::Rgba8,
                    keep_alpha: false,
                };
                assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &transfer).unwrap());
            }
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut drawn = vec![0u8; 32 * 32 * 4];
            memory.read(COLOR, &mut drawn);
            results.push(drawn.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)[0]).collect::<Vec<_>>());
        }
        let between = |rows: &[u8]| rows.iter().filter(|&&red| red != 0 && red != 255).count();
        let (bottom, top) = results[1].split_at(32 * 24);
        assert_eq!(between(&results[0]), 0);
        assert!(between(bottom) > 10, "{} pixels between the model's color and none", between(bottom));
        // the top's own edges are there still, and all else is as without
        assert!(between(top) > 2, "{} pixels between left of the top's", between(top));
        assert!(results[0].iter().zip(&results[1]).all(|(off, on)| off == on || (*on != 0 && *on != 255)));
    }

    /// a title that never clears its buffers, and blends each picture's background over the one before, has smooth edges
    /// from the first picture on, the model's own and those an alpha test cuts out of it. Kirby: Triple Deluxe does so.
    #[cfg(feature = "vulkan")]
    #[test]
    fn models_are_smoothed_in_buffers_never_cleared_and_where_the_alpha_test_cuts() {
        const LINEAR: u32 = 0x20_0000;
        for (cut_out, samples) in [(false, 1), (false, 4), (true, 1), (true, 4)] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            hardware.samples = samples;
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let mut scene = target_registers();
            sized(&mut scene, 32, 32);
            scene[REG_DEPTH_BUFFER_ADDRESS] = 0x8000 >> 3;
            let mut background = scene.clone();
            // source alpha, one minus it
            background[REG_COLOR_OPERATION] = 0x100;
            background[REG_BLEND_FUNC] = 0x7676_0000;
            // depth as titles map it, near is 1. the leftmost tiles hold something nearer than the model, from b4
            scene[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
            scene[REG_DEPTHMAP_ENABLE] = 1;
            scene[REG_DEPTH_COLOR_MASK] |= 1 | (6 << 4) | (1 << 12);
            (0..1024).filter(|i| i / 64 % 4 == 0).for_each(|i| memory.write(0x8000 + i * 4, &[0xFF, 0xFF, 0xFF, 0]));
            let mut model = cover(-0.5, RED);
            if cut_out {
                // all of the buffer, of which the test leaves the part right of a slanted line
                scene[REG_ALPHA_TEST] = 1 | 6 << 4 | 128 << 8;
                for (vertex, (z, alpha)) in model.iter_mut().zip([(-0.3, 0.2), (-0.5, 1.7), (-0.7, 0.7)]) {
                    (vertex.clip[2], vertex.color[3]) = (z, alpha);
                }
            } else {
                for (vertex, [x, y, z]) in model.iter_mut().zip([[-0.9, -0.8, -0.3], [0.9, -0.5, -0.5], [-0.2, 0.9, -0.7]]) {
                    vertex.clip = [x, y, z, 1.0];
                }
            }
            for _ in 0..3 {
                rasterize_shaded(&background, &mut memory, &mut resources, &cover(-0.2, [0.0, 0.0, 0.0, 1.0]));
                // nearer than in the picture b4, whose depth is there still
                model.iter_mut().for_each(|vertex| vertex.clip[2] -= 0.05);
                rasterize_shaded(&scene, &mut memory, &mut resources, &model);
                let shown = hardware::Transfer {
                    input: COLOR,
                    output: LINEAR,
                    input_width: 32,
                    input_height: 32,
                    output_width: 32,
                    output_height: 32,
                    copy: (32, 32),
                    scale: (1, 1),
                    flip: false,
                    input_linear: false,
                    output_tiled: false,
                    input_format: ColorFormat::Rgba8,
                    output_format: ColorFormat::Rgba8,
                    keep_alpha: false,
                };
                assert!(resources.hardware.as_mut().unwrap().display_transfer(&mut memory, &shown).unwrap());
            }
            resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
            let mut drawn = vec![0u8; 32 * 32 * 4];
            memory.read(COLOR, &mut drawn);
            let reds: Vec<u8> = drawn.as_chunks::<4>().0.iter().map(|p| ColorFormat::Rgba8.decode(p)[0]).collect();
            let between = reds.iter().filter(|&&red| red != 0 && red != 255).count();
            assert!(reds.contains(&0) && reds.contains(&255));
            assert!(reds.chunks(64).step_by(4).flatten().all(|&red| red == 0), "cut out {cut_out}, {samples} samples: drawn over what is nearer");
            assert_eq!(between > 5, samples > 1, "cut out {cut_out}, {samples} samples: {between} pixels between the model's color and none");
        }
    }

    /// a texture that is the whole of a color buffer the GPU just drew is
    /// sampled straight from the buffer's image, unflipped by the shader, the
    /// same as from a copy of it, clamped, repeated and mirrored.
    #[cfg(feature = "vulkan")]
    #[test]
    fn whole_buffers_sampled_straight_from_the_gpu_sample_like_memory() {
        // clamp to edge, repeat, mirrored repeat, for s and t, nearest and linear
        for (wrap, filter) in [0u32, 2, 3].into_iter().flat_map(|wrap| [(wrap, 0u32), (wrap, 6)]) {
            let (Ok(first), Ok(second)) = (hardware::Hardware::new(), hardware::Hardware::new()) else { return };
            const SIZE: u32 = 32;
            const TARGET: u32 = 0x10_0000;
            let mut drawing = target_registers();
            drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
            drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
            drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
            let mut sampling = drawing.clone();
            sampling[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
            sampling[REG_TEXTURE_CONFIG] = 1;
            sampling[REG_TEXTURE0_DIMENSIONS] = SIZE | (SIZE << 16);
            sampling[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
            sampling[TEXTURE_UNIT_BASES[0] + 2] = (wrap << 8) | (wrap << 12) | filter;
            sampling[0x0C0] = 0x3 | (0x3 << 16);
            for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
                sampling[stage] = 0xF | (0xF << 16);
            }
            let mut seed = 11u32;
            let mut random = move || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32
            };
            let triangles: Vec<Vec<Vertex>> = (0..30)
                .map(|_| {
                    let color = [random(), random(), random(), random()];
                    (0..3)
                        .map(|_| Vertex {
                            clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -random(), 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect()
                })
                .collect();
            // the texture spread over the target from -0.6 to 1.4 of it, so wrapping shows
            let quad: Vec<Vertex> = [[-1.0, -1.0, -0.6, -0.6], [3.0, -1.0, 3.4, -0.6], [-1.0, 3.0, -0.6, 3.4]]
                .into_iter()
                .map(|[x, y, u, v]| Vertex {
                    clip: [x, y, -0.5, 1.0],
                    color: [1.0; 4],
                    texcoords: [[u, v], [0.0; 2], [0.0; 2]],
                    quaternion: [0.0, 0.0, 0.0, 1.0],
                    view: [0.0; 3],
                    texcoord0_w: 1.0,
                })
                .collect();
            let mut results = Vec::new();
            // once straight from the buffer, once from a copy of it as before
            for (mut hardware, copies) in [(first, false), (second, true)] {
                hardware.copies_only = copies;
                let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
                let mut memory = ConsoleMemory::default();
                for triangle in &triangles {
                    rasterize_shaded(&drawing, &mut memory, &mut resources, triangle);
                }
                rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
                let direct = resources.hardware.as_ref().unwrap().direct_samples;
                assert_eq!(direct > 0, !copies, "sampled straight from the buffer");
                resources.hardware.as_mut().unwrap().flush(&mut memory).unwrap();
                let mut sampled = vec![0u8; (SIZE * SIZE * 4) as usize];
                memory.read(TARGET, &mut sampled);
                results.push(sampled);
            }
            assert!(results[0] == results[1], "wrap {wrap}, filter {filter}");
            let colors: std::collections::HashSet<&[u8]> = results[0].chunks(4).collect();
            assert!(colors.len() > 8, "only {} colors", colors.len());
        }
    }

    /// a picture in between that samples a whole buffer straight from the GPU
    /// reads it as it was when the draw came, as a copy taken then would: a
    /// draw in between queued while the buffer's own rendering is open, then a
    /// draw into the buffer, leave the same pictures either way.
    #[cfg(feature = "vulkan")]
    #[test]
    fn pictures_in_between_sample_whole_buffers_as_they_were() {
        use crate::format::ColorFormat::Rgba8;
        const SIZE: u32 = 32;
        const TARGET: u32 = 0x10_0000;
        const OUTPUT: u32 = 0x20_0000;
        let band = |left: f32, color: Vec4| -> Vec<Vertex> {
            [[left, -1.0], [left + 1.0, -1.0], [left, 1.0], [left + 1.0, -1.0], [left + 1.0, 1.0], [left, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex { clip: [x, y, 0.0, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
                .collect()
        };
        let mut drawing = target_registers();
        drawing[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        drawing[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        drawing[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let mut target = drawing.clone();
        target[REG_COLOR_BUFFER_ADDRESS] = TARGET >> 3;
        let mut sampling = target.clone();
        sampling[REG_TEXTURE_CONFIG] = 1;
        sampling[REG_TEXTURE0_DIMENSIONS] = SIZE | (SIZE << 16);
        sampling[REG_TEXTURE0_ADDRESS] = COLOR >> 3;
        sampling[0x0C0] = 0x3 | (0x3 << 16);
        for stage in [0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8] {
            sampling[stage] = 0xF | (0xF << 16);
        }
        let quad: Vec<Vertex> = [[-1.0, -1.0, 0.0, 0.0], [3.0, -1.0, 2.0, 0.0], [-1.0, 3.0, 0.0, 2.0]]
            .into_iter()
            .map(|[x, y, u, v]| Vertex { clip: [x, y, -0.5, 1.0], color: [1.0; 4], texcoords: [[u, v], [0.0; 2], [0.0; 2]], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
            .collect();
        let transfer = hardware::Transfer {
            input: TARGET,
            output: OUTPUT,
            input_width: SIZE,
            input_height: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: Rgba8,
            output_format: Rgba8,
            keep_alpha: false,
        };
        let scene = |copies: bool| -> Option<(Vec<u8>, Vec<u8>, u64)> {
            let device = hardware::own_device().ok()?;
            let mut hardware = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
            hardware.set_twins(true);
            hardware.copies_only = copies;
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let pass = |resources: &mut Resources, pass| resources.hardware.as_mut().unwrap().pass = pass;
            rasterize_shaded(&target, &mut memory, &mut resources, &cover(0.0, GREEN));
            // the target twinned already, so nothing closes the buffer's rendering below
            pass(&mut resources, Pass::Twinned);
            rasterize_shaded(&target, &mut memory, &mut resources, &band(0.5, BLUE));
            pass(&mut resources, Pass::Twin);
            rasterize_shaded(&target, &mut memory, &mut resources, &band(0.0, BLUE));
            pass(&mut resources, Pass::Real);
            rasterize_shaded(&drawing, &mut memory, &mut resources, &cover(0.0, BLUE));
            // the buffer's rendering open, a draw in between samples it
            rasterize_shaded(&drawing, &mut memory, &mut resources, &band(-1.0, RED));
            pass(&mut resources, Pass::Twin);
            rasterize_shaded(&sampling, &mut memory, &mut resources, &quad);
            pass(&mut resources, Pass::Real);
            // then the buffer is drawn over
            rasterize_shaded(&drawing, &mut memory, &mut resources, &band(0.0, GREEN));
            let hardware = resources.hardware.as_mut().unwrap();
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
            let screen = hardware.screen(OUTPUT, (SIZE, SIZE), SIZE, Rgba8, &[]).expect("drawn on the GPU");
            let (own, _) = hardware.upright_pixels(screen, false).unwrap();
            let (between, _) = hardware.upright_pixels(screen, true).unwrap();
            Some((own, between, hardware.direct_samples))
        };
        let Some((own, between, direct)) = scene(false) else { return };
        let (own_copied, between_copied, copied) = scene(true).unwrap();
        assert!(direct > 0 && copied == 0, "sampled straight from the buffer once, from copies the other time");
        assert!(own == own_copied, "the title's own picture");
        assert!(between == between_copied, "the picture in between");
        assert!(own != between, "the picture in between drew the buffer in");
    }

    /// a display transfer out of a buffer drawn on the GPU leaves the same
    /// bytes as the CPU's, whatever the formats, flip, downscale and layout,
    /// and from rows into the buffer as well as its start.
    #[cfg(feature = "vulkan")]
    #[test]
    fn transfers_on_the_gpu_match_the_cpu() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for input_format in [Rgba8, Rgb565] {
            let mut registers = target_registers();
            registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
            registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
            registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
            registers[REG_COLOR_BUFFER_FORMAT] = input_format.color_buffer_raw() << 16;
            // triangles in all sorts of colors over each other
            let mut drawn = ConsoleMemory::default();
            for _ in 0..40 {
                let color = [random(), random(), random(), random()];
                let triangle: Vec<Vertex> = (0..3)
                    .map(|_| Vertex {
                        clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                        color,
                        texcoords: [[0.0; 2]; 3],
                        quaternion: [0.0, 0.0, 0.0, 1.0],
                        view: [0.0; 3],
                        texcoord0_w: 1.0,
                    })
                    .collect();
                rasterize_shaded(&registers, &mut drawn, &mut resources, &triangle);
            }
            // memory gets what the GPU drew, which stays on the GPU too
            resources.hardware.as_mut().unwrap().flush(&mut drawn).unwrap();
            for output_format in [Rgba8, Rgb8, Rgb565, Rgb5A1, Rgba4] {
                let cases = [(false, 0, false, 0), (true, 0, true, 0), (false, 1, false, 0), (true, 2, false, 0), (false, 0, false, 1), (true, 2, false, 2)];
                for (flip, downscale, tiled, tile_rows) in cases {
                    let hardware = resources.hardware.as_mut().unwrap();
                    let (mut gpu, mut cpu) = (drawn.clone(), drawn.clone());
                    let (scale_x, scale_y) = [(1, 1), (2, 1), (2, 2)][downscale];
                    let input = COLOR + tile_rows * 8 * SIZE * input_format.bytes_per_pixel() as u32;
                    let input_height = SIZE - tile_rows * 8;
                    let (width, height) = (SIZE / scale_x, input_height / scale_y);
                    let transfer = hardware::Transfer {
                        input,
                        output: OUTPUT,
                        input_width: SIZE,
                        input_height: height * scale_y,
                        output_width: width,
                        output_height: height,
                        copy: (width, height),
                        scale: (scale_x, scale_y),
                        flip,
                        input_linear: false,
                        output_tiled: tiled,
                        input_format,
                        output_format,
                        keep_alpha: false,
                    };
                    assert!(hardware.display_transfer(&mut gpu, &transfer).unwrap());
                    hardware.flush(&mut gpu).unwrap();
                    let flags = flip as u32
                        | (tiled as u32) << 5
                        | (hardware::format_index(input_format) as u32) << 8
                        | (hardware::format_index(output_format) as u32) << 12
                        | (downscale as u32) << 24;
                    // the output's size in the register counts input pixels
                    let output_size = (width * scale_x) | ((height * scale_y) << 16);
                    let input_size = SIZE | input_height << 16;
                    crate::Gpu::new().display_transfer(&mut cpu, input, OUTPUT, input_size, output_size, flags);
                    let len = (width * height) as usize * output_format.bytes_per_pixel();
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    gpu.read(OUTPUT, &mut b);
                    assert!(a == b, "{input_format:?} to {output_format:?}, flip {flip}, downscale {downscale}, rows {tile_rows}");
                    // something worth comparing
                    let colors: std::collections::HashSet<&[u8]> = a.chunks(output_format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8);
                }
            }
        }
    }

    /// a texture copy of whole tiles out of a buffer drawn on the GPU leaves the same bytes as the CPU's,
    /// cropped, w/ gaps after the lines on either side, in one run and at a scale,
    /// and copies that aren't whole tiles stay the CPU's
    #[cfg(feature = "vulkan")]
    #[test]
    fn texture_copies_on_the_gpu_match_the_cpu() {
        use crate::format::ColorFormat::*;
        const OUTPUT: u32 = 0x10_0000;
        // 8 tiles across, 4 rows of them
        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 32;
        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        for scale in [1, 2] {
            let Ok(mut hardware) = hardware::Hardware::new() else { return };
            let scale = hardware.set_scale(scale);
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            for format in [Rgba8, Rgb565] {
                let mut registers = target_registers();
                registers[REG_VIEWPORT_WIDTH] = float24(WIDTH as f32 / 2.0);
                registers[REG_VIEWPORT_HEIGHT] = float24(HEIGHT as f32 / 2.0);
                registers[REG_FRAMEBUFFER_DIMENSIONS] = WIDTH | ((HEIGHT - 1) << 12) | 1 << 24;
                registers[REG_COLOR_BUFFER_FORMAT] = format.color_buffer_raw() << 16;
                // out of the color buffer's way
                registers[REG_DEPTH_BUFFER_ADDRESS] = 0x8_0000 >> 3;
                let tile = 64 * format.bytes_per_pixel() as u32;
                let row = 8 * tile;
                // where it starts, the size, the input's line and gap, the output's, all in bytes
                let cases = [
                    // 4 tiles from the 3rd, 2 rows of tiles from the 2nd
                    (COLOR + row + 2 * tile, 8 * tile, (4 * tile, 4 * tile), (4 * tile, 0)),
                    // into lines w/ gaps after them
                    (COLOR, 12 * tile, (3 * tile, 5 * tile), (3 * tile, 2 * tile)),
                    // one run
                    (COLOR, 4 * row, (0, 0), (0, 0)),
                    // a zero width on one side skips nothing on either
                    (COLOR + row, 2 * row, (2 * tile, 6 * tile), (0, 0)),
                    // whole rows of tiles into longer lines
                    (COLOR + row, 3 * row, (row, 0), (row, 2 * tile)),
                ];
                let gap = |(line, skip): (u32, u32)| line / 16 | (skip / 16) << 16;
                for (input, size, input_line, output_line) in cases {
                    let lines = if input_line.0 == 0 || output_line.0 == 0 { 1 } else { size / input_line.0 };
                    let len = (size + lines * output_line.1) as usize + 512;
                    let before: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
                    let mut memory = ConsoleMemory::default();
                    memory.write(OUTPUT, &before);
                    // rectangles on the console's pixels, so scaled up each pixel is all one color and comes back the same
                    // from either buffer, edges across them come back as whichever sample the blit lands on
                    for _ in 0..40 {
                        let color = [random(), random(), random(), random()];
                        let (x, y) = ((random() * WIDTH as f32).floor(), (random() * HEIGHT as f32).floor());
                        let (w, h) = ((random() * 24.0).floor() + 1.0, (random() * 16.0).floor() + 1.0);
                        let at = |x: f32, y: f32| Vertex {
                            clip: [x / (WIDTH as f32 / 2.0) - 1.0, y / (HEIGHT as f32 / 2.0) - 1.0, -0.5, 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        };
                        let (x1, y1) = ((x + w).min(WIDTH as f32), (y + h).min(HEIGHT as f32));
                        rasterize_shaded(&registers, &mut memory, &mut resources, &[at(x, y), at(x1, y), at(x, y1)]);
                        rasterize_shaded(&registers, &mut memory, &mut resources, &[at(x1, y), at(x1, y1), at(x, y1)]);
                    }
                    let hardware = resources.hardware.as_mut().unwrap();
                    let copy = hardware::TileCopy { input, output: OUTPUT, size, input_line, output_line };
                    assert!(hardware.tile_copy(&mut memory, &copy).unwrap(), "{format:?} at {input:X}, scale {scale}");
                    hardware.flush(&mut memory).unwrap();
                    // the CPU's from what the GPU drew
                    let mut cpu = memory.clone();
                    cpu.write(OUTPUT, &before);
                    crate::Gpu::new().texture_copy(&mut cpu, input, OUTPUT, size, gap(input_line), gap(output_line));
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    memory.read(OUTPUT, &mut b);
                    assert!(a == b, "{format:?} at {input:X}, lines {input_line:?} into {output_line:?}, scale {scale}");
                    let colors: std::collections::HashSet<&[u8]> = a[..size as usize].chunks(format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8, "only {} colors", colors.len());
                }
                // parts of tiles, lines of another length, and a start inside a tile, out of a buffer just drawn
                let mut memory = ConsoleMemory::default();
                rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
                let hardware = resources.hardware.as_mut().unwrap();
                for (input, input_line, output_line) in [
                    (COLOR, (tile / 2, row - tile / 2), (tile / 2, 0)),
                    (COLOR, (4 * tile, 4 * tile), (2 * tile, 0)),
                    (COLOR + 16, (4 * tile, 4 * tile), (4 * tile, 0)),
                ] {
                    let copy = hardware::TileCopy { input, output: OUTPUT, size: 4 * input_line.0, input_line, output_line };
                    assert!(!hardware.tile_copy(&mut memory, &copy).unwrap(), "{format:?} {input_line:?} into {output_line:?}");
                }
                // which the GPU would've taken whole
                let copy = hardware::TileCopy { input: COLOR, output: OUTPUT, size: 16 * tile, input_line: (4 * tile, 4 * tile), output_line: (4 * tile, 0) };
                assert!(hardware.tile_copy(&mut memory, &copy).unwrap());
                hardware.flush(&mut memory).unwrap();
            }
        }
    }

    /// the triangles assemble_into puts down are assemble's, for a list, a strip and a fan of any length, each thru the vertex it names
    #[test]
    fn both_assemblers_make_the_same_triangles() {
        for topology in 0..4 {
            for count in 0..12 {
                let mut indices = vec![99];
                assemble_into(topology, count, |i| 100 + i as u32, &mut indices);
                let triangles: Vec<u32> =
                    assemble(topology, count).flat_map(|(a, b, c)| [a, b, c].map(|i| 100 + i as u32)).collect();
                assert_eq!(indices, triangles, "topology {topology}, {count} vertices");
            }
        }
    }

    /// the triangles the GPU takes are the ones assemble_into puts down, the same three vertices wound the same way
    /// for lists and strips of raw arrays like Vulkan puts them together from the guest's indices or from vertices
    /// in a row, and as they are for fans, vertices in an order and vertices in a row
    #[cfg(feature = "vulkan")]
    #[test]
    fn the_gpu_takes_the_triangles_the_assembler_makes() {
        use hardware::{Primitives, RawOrder};
        // like Vulkan takes them, a strip's triangle k is the vertices k, k + 1 + k % 2 and k + 2 minus k % 2
        fn taken(primitives: Primitives) -> Vec<[u32; 3]> {
            let Primitives::Raw { strip, order } = primitives else {
                let Primitives::Triangles(indices) = primitives else { unreachable!() };
                return indices.as_chunks::<3>().0.to_vec();
            };
            let vertex = |i: usize| match order {
                RawOrder::InARow(_) => i as u32,
                RawOrder::Indexed { bytes, short: true, first } => u16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]) as u32 - first,
                RawOrder::Indexed { bytes, short: false, first } => bytes[i] as u32 - first,
            };
            match strip {
                true => (0..order.len().saturating_sub(2)).map(|k| [vertex(k), vertex(k + 1 + k % 2), vertex(k + 2 - k % 2)]).collect(),
                false => (0..order.len() / 3).map(|t| [vertex(3 * t), vertex(3 * t + 1), vertex(3 * t + 2)]).collect(),
            }
        }
        let turned = |[a, b, c]: [u32; 3]| [[a, b, c], [b, c, a], [c, a, b]];
        for topology in 0..4 {
            for count in 0..14 {
                let relative: Vec<u32> = (0..count as u32).map(|i| i * 7 % 5).collect();
                let halves: Vec<u8> = relative.iter().flat_map(|&i| (1000 + i as u16).to_le_bytes()).collect();
                let bytes: Vec<u8> = relative.iter().map(|&i| 100 + i as u8).collect();
                let order: Vec<usize> = (0..count).map(|i| (i * 3) % 4).collect();
                let cases = [
                    ("halfwords", Some(RawOrder::Indexed { bytes: &halves, short: true, first: 1000 }), None, &relative),
                    ("bytes", Some(RawOrder::Indexed { bytes: &bytes, short: false, first: 100 }), None, &relative),
                    ("raw in a row", Some(RawOrder::InARow(count)), None, &(0..count as u32).collect()),
                    ("ordered", None, Some(&order[..]), &order.iter().map(|&i| i as u32).collect()),
                    ("in a row", None, None, &(0..count as u32).collect()),
                ];
                for (name, raw, order, vertices) in cases {
                    let mut expected = Vec::new();
                    assemble_into(topology, count, |i| vertices[i], &mut expected);
                    let mut assembled = vec![99];
                    let primitives = primitives(topology, count, raw, order, &mut assembled);
                    let triangles = taken(primitives);
                    let what = format!("{name}, topology {topology}, {count} vertices");
                    assert_eq!(primitives.triangles(), expected.len() / 3, "{what}");
                    assert_eq!(triangles.len(), expected.len() / 3, "{what}");
                    for (&triangle, &wanted) in triangles.iter().zip(expected.as_chunks::<3>().0) {
                        assert!(turned(triangle).contains(&wanted), "{what}, {triangle:?} for {wanted:?}");
                    }
                    // raw lists and strips go as the guest has them
                    let raw_kept = raw.is_some() && topology != 2;
                    assert_eq!(matches!(primitives, Primitives::Raw { .. }), raw_kept, "{what}");
                }
            }
        }
    }

    /// the semantics kept from the last draw are the ones the output map and mask give, thru changes to those registers and to others
    #[cfg(feature = "vulkan")]
    #[test]
    fn kept_semantics_follow_the_output_registers() {
        let mut seed = 11u32;
        // the high bits, the low ones of the sequence repeat soon
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let mut registers = vec![0u32; 0x300];
        let read: Vec<usize> =
            [REG_SHADER_OUTPUT_TOTAL, REG_VS_OUTPUT_MASK].into_iter().chain(REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END).collect();
        // a map naming every semantic, which the changes below take apart
        registers[REG_SHADER_OUTPUT_TOTAL] = 7;
        for (i, register) in (REG_SHADER_OUTPUT_MAP..=REG_SHADER_OUTPUT_MAP_END).enumerate() {
            registers[register] = u32::from_le_bytes(std::array::from_fn(|c| (i * 4 + c) as u8));
        }
        registers[REG_VS_OUTPUT_MASK] = 0x7F;
        let mut kept = LastSemantics::default();
        for step in 0..2000 {
            let register = match random() % 8 {
                0 => (random() % 0x300) as usize,
                _ => read[(random() as usize) % read.len()],
            };
            // the low bits most of the time, which are what the map reads
            registers[register] ^= 1 << (random() % if random() % 4 == 0 { 32 } else { 5 });
            assert_eq!(kept.get(&registers), output_semantics(&registers), "step {step}, register {register:#X}");
        }
    }

    /// a drawing a transfer turned into a linear buffer,
    /// and another transfer turned back into one to sample (titles do that w/ a frame for their effects),
    /// stays on the GPU the whole way and leaves the bytes the CPU's two transfers do
    /// a linear buffer only memory has, the CPU transfers
    #[cfg(feature = "vulkan")]
    #[test]
    fn transfers_out_of_linear_buffers_the_gpu_holds_match_the_cpu() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const LINEAR: u32 = 0x10_0000;
        const OUTPUT: u32 = 0x18_0000;
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut seed = 13u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let mut drawn = ConsoleMemory::default();
        for _ in 0..40 {
            let color = [random(), random(), random(), random()];
            let triangle: Vec<Vertex> = (0..3)
                .map(|_| Vertex {
                    clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                    color,
                    texcoords: [[0.0; 2]; 3],
                    quaternion: [0.0, 0.0, 0.0, 1.0],
                    view: [0.0; 3],
                    texcoord0_w: 1.0,
                })
                .collect();
            rasterize_shaded(&registers, &mut drawn, &mut resources, &triangle);
        }
        resources.hardware.as_mut().unwrap().flush(&mut drawn).unwrap();
        let flags = |flip: bool, input_linear: bool, output_tiled: bool, input: ColorFormat, output: ColorFormat, downscale: u32| {
            flip as u32
                | (input_linear as u32) << 1
                | ((input_linear != output_tiled) as u32) << 5
                | (hardware::format_index(input) as u32) << 8
                | (hardware::format_index(output) as u32) << 12
                | downscale << 24
        };
        for linear_format in [Rgba8, Rgb565] {
            for output_format in [Rgba8, Rgb565, Rgba4] {
                for (flip, downscale, tiled) in [(false, 0, true), (true, 0, true), (false, 2, true), (true, 1, false)] {
                    let hardware = resources.hardware.as_mut().unwrap();
                    let (mut gpu, mut cpu) = (drawn.clone(), drawn.clone());
                    let (scale_x, scale_y) = [(1, 1), (2, 1), (2, 2)][downscale as usize];
                    let (width, height) = (SIZE / scale_x, SIZE / scale_y);
                    let to_linear = hardware::Transfer {
                        input: COLOR,
                        output: LINEAR,
                        input_width: SIZE,
                        input_height: SIZE,
                        output_width: SIZE,
                        output_height: SIZE,
                        copy: (SIZE, SIZE),
                        scale: (1, 1),
                        flip: false,
                        input_linear: false,
                        output_tiled: false,
                        input_format: Rgba8,
                        output_format: linear_format,
                        keep_alpha: false,
                    };
                    let back = hardware::Transfer {
                        input: LINEAR,
                        output: OUTPUT,
                        output_width: width,
                        output_height: height,
                        copy: (width, height),
                        scale: (scale_x, scale_y),
                        flip,
                        input_linear: true,
                        output_tiled: tiled,
                        input_format: linear_format,
                        output_format,
                        ..to_linear
                    };
                    assert!(hardware.display_transfer(&mut gpu, &to_linear).unwrap());
                    assert!(hardware.display_transfer(&mut gpu, &back).unwrap(), "out of the linear buffer on the GPU");
                    hardware.flush(&mut gpu).unwrap();
                    let mut software = crate::Gpu::new();
                    let size = SIZE | SIZE << 16;
                    software.display_transfer(&mut cpu, COLOR, LINEAR, size, size, flags(false, false, false, Rgba8, linear_format, 0));
                    let output_size = (width * scale_x) | ((height * scale_y) << 16);
                    let back_flags = flags(flip, true, tiled, linear_format, output_format, downscale);
                    software.display_transfer(&mut cpu, LINEAR, OUTPUT, size, output_size, back_flags);
                    let len = (width * height) as usize * output_format.bytes_per_pixel();
                    let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
                    cpu.read(OUTPUT, &mut a);
                    gpu.read(OUTPUT, &mut b);
                    assert!(a == b, "{linear_format:?} to {output_format:?}, flip {flip}, downscale {downscale}, tiled {tiled}");
                    let colors: std::collections::HashSet<&[u8]> = a.chunks(output_format.bytes_per_pixel()).collect();
                    assert!(colors.len() > 8);
                }
            }
        }
        // nothing the GPU holds there
        let hardware = resources.hardware.as_mut().unwrap();
        let elsewhere = hardware::Transfer {
            input: 0x0C_0000,
            output: OUTPUT,
            input_width: SIZE,
            input_height: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: true,
            output_tiled: true,
            input_format: Rgb565,
            output_format: Rgb565,
            keep_alpha: false,
        };
        assert!(!hardware.display_transfer(&mut drawn.clone(), &elsewhere).unwrap());
        // an output of part of a tile is the CPU's too
        let partial = hardware::Transfer { input: LINEAR, output_height: SIZE - 4, copy: (SIZE, SIZE - 4), ..elsewhere };
        assert!(!hardware.display_transfer(&mut drawn.clone(), &partial).unwrap());
    }

    /// a fill over a whole linear buffer the GPU wrote, w/ a pattern that doesn't line up w/ its pixels,
    /// is what a transfer out of it reads, also when memory had that pattern already
    #[cfg(feature = "vulkan")]
    #[test]
    fn a_transfer_reads_the_fill_over_a_linear_buffer_the_gpu_wrote() {
        use crate::format::ColorFormat::*;
        let Ok(hardware) = hardware::Hardware::new() else { return };
        const SIZE: u32 = 32;
        const LINEAR: u32 = 0x10_0000;
        const OUTPUT: u32 = 0x18_0000;
        let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let mut gpu = ConsoleMemory::default();
        let triangle: Vec<Vertex> = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
            .into_iter()
            .map(|[x, y]| Vertex {
                clip: [x, y, -0.5, 1.0],
                color: [0.2, 0.6, 0.9, 1.0],
                texcoords: [[0.0; 2]; 3],
                quaternion: [0.0, 0.0, 0.0, 1.0],
                view: [0.0; 3],
                texcoord0_w: 1.0,
            })
            .collect();
        rasterize_shaded(&registers, &mut gpu, &mut resources, &triangle);
        let hardware = resources.hardware.as_mut().unwrap();
        hardware.flush(&mut gpu).unwrap();
        let mut cpu = gpu.clone();
        // halves of a pixel that differ
        let pattern: Vec<u8> = [0xFF, 0xFF, 0x00, 0x00].repeat((SIZE * SIZE / 2) as usize);
        let fill = |hardware: &mut hardware::Hardware, memory: &mut ConsoleMemory| {
            hardware.before_fill(memory, LINEAR, pattern.len() as u32, 4).unwrap();
            memory.write(LINEAR, &pattern);
            hardware.filled(LINEAR, &pattern).unwrap();
        };
        let to_linear = hardware::Transfer {
            input: COLOR,
            output: LINEAR,
            input_width: SIZE,
            input_height: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: Rgba8,
            output_format: Rgb565,
            keep_alpha: false,
        };
        let back = hardware::Transfer { input: LINEAR, output: OUTPUT, input_linear: true, output_tiled: true, input_format: Rgb565, ..to_linear };
        fill(hardware, &mut gpu);
        assert!(hardware.display_transfer(&mut gpu, &to_linear).unwrap());
        fill(hardware, &mut gpu);
        assert!(hardware.display_transfer(&mut gpu, &back).unwrap());
        hardware.flush(&mut gpu).unwrap();
        // the CPU's, the drawing gone under the fill
        let mut software = crate::Gpu::new();
        cpu.write(LINEAR, &pattern);
        let size = SIZE | SIZE << 16;
        software.display_transfer(&mut cpu, LINEAR, OUTPUT, size, size, 1 << 1 | (hardware::format_index(Rgb565) as u32) << 8 | (hardware::format_index(Rgb565) as u32) << 12);
        let len = (SIZE * SIZE * 2) as usize;
        let (mut a, mut b) = (vec![0u8; len], vec![0u8; len]);
        cpu.read(OUTPUT, &mut a);
        gpu.read(OUTPUT, &mut b);
        assert!(a == b, "the transfer read what the GPU drew under the fill");
    }

    /// a screen shown straight from the GPU's image is the picture the host gets a copy of otherwise,
    /// where the image says the screen lies in it,
    /// for a screen some rows into a buffer w/ longer rows than it shows
    #[cfg(feature = "vulkan")]
    #[test]
    fn screens_shown_from_the_gpu_match_the_copies() {
        use crate::format::ColorFormat::Rgba8;
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        for scale in [1, 3] {
            let Ok(copied) = hardware::Hardware::new() else { return };
            let device = hardware::own_device().unwrap();
            let direct = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
            let mut pictures = Vec::new();
            for mut hardware in [copied, direct] {
                let scale = hardware.set_scale(scale);
                let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
                let mut registers = target_registers();
                registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
                registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
                registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
                let mut seed = 11u32;
                let mut random = move || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1 << 24) as f32
                };
                let mut memory = ConsoleMemory::default();
                for _ in 0..40 {
                    let color = [random(), random(), random(), 1.0];
                    let triangle: Vec<Vertex> = (0..3)
                        .map(|_| Vertex {
                            clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, -0.5, 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect();
                    rasterize_shaded(&registers, &mut memory, &mut resources, &triangle);
                }
                let hardware = resources.hardware.as_mut().unwrap();
                let transfer = hardware::Transfer {
                    input: COLOR,
                    output: OUTPUT,
                    input_width: SIZE,
                    input_height: SIZE,
                    output_width: SIZE,
                    output_height: SIZE,
                    copy: (SIZE, SIZE),
                    scale: (1, 1),
                    flip: false,
                    input_linear: false,
                    output_tiled: false,
                    input_format: Rgba8,
                    output_format: Rgba8,
                    keep_alpha: false,
                };
                assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
                // 20 rows from the fourth, of 24 pixels each
                let screen = hardware.screen(OUTPUT + 4 * SIZE * 4, (24, 20), SIZE, Rgba8, &[]).expect("drawn on the GPU");
                let picture = match hardware.screen_image(screen).unwrap() {
                    Some(image) => {
                        let (pixels, width) = hardware.upright_pixels(screen, false).unwrap();
                        let height = pixels.len() as u32 / 4 / width;
                        // drawn straight from the surface, area and bounds are in its coordinates,
                        // the upright picture's (u, v) at the surface's (1 - v, 1 - u)
                        let (area, bounds) = match image.transposed {
                            true => {
                                let ([x, y, w, h], [l, t, r, b]) = (image.area, image.bounds);
                                ([1.0 - y - h, 1.0 - x - w, h, w], [1.0 - b, 1.0 - r, 1.0 - t, 1.0 - l])
                            }
                            false => (image.area, image.bounds),
                        };
                        let [x, y, w, h] = area.map(f64::from);
                        let [left, top] = [(x * width as f64).round() as usize, (y * height as f64).round() as usize];
                        let [right, bottom] = [((x + w) * width as f64).round() as usize, ((y + h) * height as f64).round() as usize];
                        // the bounds half a texel in from the area's edges
                        let [l, t, r, b] = bounds.map(f64::from);
                        let half = [0.5 / width as f64, 0.5 / height as f64];
                        assert!((l - x - half[0]).abs() < 1e-6 && (t - y - half[1]).abs() < 1e-6);
                        assert!((x + w - r - half[0]).abs() < 1e-6 && (y + h - b - half[1]).abs() < 1e-6);
                        let width = width as usize;
                        (top..bottom).flat_map(|row| pixels[(row * width + left) * 4..(row * width + right) * 4].to_vec()).collect()
                    }
                    None => hardware.picture(screen).unwrap().expect("copied").0.to_vec(),
                };
                assert_eq!(picture.len(), (20 * 24 * 4 * scale * scale) as usize);
                pictures.push(picture);
            }
            let colors: std::collections::HashSet<&[u8]> = pictures[0].chunks(4).collect();
            assert!(colors.len() > 8, "something worth comparing");
            assert!(pictures[0] == pictures[1], "at {scale}x");
        }
    }

    /// a draw in between goes into twins of the buffers it draws into,
    /// which start as the buffers were after the title's own draw,
    /// and a transfer turns the twin's picture upright beside the screen's
    /// a draw that didn't move goes into both
    #[cfg(feature = "vulkan")]
    #[test]
    fn pictures_in_between_go_into_twins() {
        use crate::format::ColorFormat::Rgba8;
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        // a band over x from left, half the target wide
        let band = |left: f32, color: Vec4| -> Vec<Vertex> {
            [[left, -1.0], [left + 1.0, -1.0], [left, 1.0], [left + 1.0, -1.0], [left + 1.0, 1.0], [left, 1.0]]
                .into_iter()
                .map(|[x, y]| Vertex { clip: [x, y, 0.0, 1.0], color, texcoords: [[0.0; 2]; 3], quaternion: [0.0, 0.0, 0.0, 1.0], view: [0.0; 3], texcoord0_w: 1.0 })
                .collect()
        };
        let mut registers = target_registers();
        registers[REG_VIEWPORT_WIDTH] = float24(SIZE as f32 / 2.0);
        registers[REG_VIEWPORT_HEIGHT] = float24(SIZE as f32 / 2.0);
        registers[REG_FRAMEBUFFER_DIMENSIONS] = SIZE | ((SIZE - 1) << 12) | 1 << 24;
        let transfer = hardware::Transfer {
            input: COLOR,
            output: OUTPUT,
            input_width: SIZE,
            input_height: SIZE,
            output_width: SIZE,
            output_height: SIZE,
            copy: (SIZE, SIZE),
            scale: (1, 1),
            flip: false,
            input_linear: false,
            output_tiled: false,
            input_format: Rgba8,
            output_format: Rgba8,
            keep_alpha: false,
        };
        // each scene drawn plainly, and with what moved in between
        let scene = |red: f32, between: Option<f32>| -> Option<(Vec<u8>, Option<Vec<u8>>)> {
            let device = hardware::own_device().ok()?;
            let mut hardware = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
            hardware.set_twins(between.is_some());
            let mut resources = Resources { hardware: Some(hardware.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let pass = |resources: &mut Resources, pass| resources.hardware.as_mut().unwrap().pass = pass;
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(0.0, BLUE));
            if let Some(between) = between {
                pass(&mut resources, Pass::Twinned);
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(red, RED));
                pass(&mut resources, Pass::Twin);
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(between, RED));
                pass(&mut resources, Pass::Real);
            } else {
                rasterize_shaded(&registers, &mut memory, &mut resources, &band(red, RED));
            }
            rasterize_shaded(&registers, &mut memory, &mut resources, &band(0.5, GREEN));
            let hardware = resources.hardware.as_mut().unwrap();
            assert!(hardware.display_transfer(&mut memory, &transfer).unwrap());
            let screen = hardware.screen(OUTPUT, (SIZE, SIZE), SIZE, Rgba8, &[]).expect("drawn on the GPU");
            let (own, _) = hardware.upright_pixels(screen, false).unwrap();
            let twin = between.map(|_| hardware.upright_pixels(screen, true).unwrap().0);
            Some((own, twin))
        };
        let Some((own, Some(between))) = scene(-1.0, Some(-0.5)) else { return };
        let (plain, _) = scene(-1.0, None).unwrap();
        let (halfway, _) = scene(-0.5, None).unwrap();
        let colors: std::collections::HashSet<&[u8]> = own.chunks(4).collect();
        assert_eq!(colors.len(), 3, "the background and both bands");
        assert!(own == plain, "the title's own picture");
        assert!(between == halfway, "the picture in between");
        assert!(own != between);
    }

    /// flat memory from address 0 that counts its writes and the one each
    /// 256 bytes last had, for watches.
    struct Watched {
        bytes: Vec<u8>,
        writes: u64,
        written: Vec<u64>,
    }

    impl Watched {
        fn new(len: usize) -> Watched {
            // bytes that decode to something other than one color
            let bytes = (0..len).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]).collect();
            Watched { bytes, writes: 0, written: vec![0; len.div_ceil(0x100)] }
        }
    }

    impl GpuMemory for Watched {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            out.copy_from_slice(&self.bytes[addr as usize..addr as usize + out.len()]);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            self.writes += 1;
            let at = addr as usize;
            self.bytes[at..at + data.len()].copy_from_slice(data);
            for page in at >> 8..(at + data.len()).div_ceil(0x100) {
                self.written[page] = self.writes;
            }
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.bytes.get(addr as usize..addr as usize + len)
        }

        fn watch(&mut self, _addr: u32, _len: u32) -> Option<u64> {
            Some(self.writes)
        }

        fn unchanged(&mut self, addr: u32, len: u32, watch: u64) -> bool {
            let at = addr as usize;
            self.written[at >> 8..(at + len as usize).div_ceil(0x100)].iter().all(|&write| write <= watch)
        }
    }

    /// registers with texture unit 0 on, reading a texture of the format
    /// at addr, 64x64 with three sizes.
    fn texture_registers(addr: u32, format: u32) -> Vec<u32> {
        let mut registers = vec![0u32; 0x300];
        let base = TEXTURE_UNIT_BASES[0];
        registers[REG_TEXTURE_CONFIG] = 1;
        registers[base + 1] = 64 << 16 | 64;
        registers[base + 3] = 2 << 16;
        registers[base + 4] = addr >> 3;
        registers[base + 13] = format;
        registers
    }

    fn texels_of(texture: Option<BoundTexture>) -> Arc<[[u8; 4]]> {
        texture.expect("unit 0 is on").texels
    }

    /// a texture the walk ahead read and the pool decoded draws as the one
    /// a draw decodes itself, for the formats read ahead, and the draw
    /// takes it rather than decoding again.
    #[test]
    fn textures_read_ahead_draw_as_they_would() {
        const ADDR: u32 = 0x1000;
        for format in [12, 13, 7, 11] {
            let registers = texture_registers(ADDR, format);
            let mut memory = Watched::new(0x1_0000);
            let mut own = TextureCache::default();
            let expected = texels_of(bind_texture(&registers, &mut memory, &mut own, 0, None, false));
            let mut ahead = TextureCache::default();
            prefetch_textures(&registers, &mut memory, &mut ahead);
            assert_eq!(ahead.prefetched.len(), 1, "format {format} read ahead");
            let texels = texels_of(bind_texture(&registers, &mut memory, &mut ahead, 0, None, false));
            assert!(ahead.prefetched.is_empty(), "format {format}: the draw took it");
            assert!(*texels == *expected, "format {format}: the same texels");
            // and the cache keeps it as one it decoded: a second draw finds it
            let again = texels_of(bind_texture(&registers, &mut memory, &mut ahead, 0, None, false));
            assert!(Arc::ptr_eq(&again, &texels), "format {format}: kept");
        }
    }

    /// bytes written between the walk ahead's read and the draw are drawn
    /// as memory has them, not as they were read.
    #[test]
    fn textures_written_after_the_read_ahead_draw_as_written() {
        const ADDR: u32 = 0x1000;
        let registers = texture_registers(ADDR, 12);
        let mut memory = Watched::new(0x1_0000);
        let mut ahead = TextureCache::default();
        prefetch_textures(&registers, &mut memory, &mut ahead);
        memory.write(ADDR + 0x200, &[0x5A; 0x100]);
        let texels = texels_of(bind_texture(&registers, &mut memory, &mut ahead, 0, None, false));
        let expected = texels_of(bind_texture(&registers, &mut memory, &mut TextureCache::default(), 0, None, false));
        assert!(*texels == *expected, "drawn as written");
        assert!(ahead.prefetched.is_empty(), "the stale read is let go");
    }

    /// formats a color buffer can have are left to the draw, and a texture
    /// the cache holds is not read again.
    #[test]
    fn textures_not_read_ahead() {
        const ADDR: u32 = 0x1000;
        let mut memory = Watched::new(0x1_0000);
        for format in 0..=4 {
            let mut cache = TextureCache::default();
            prefetch_textures(&texture_registers(ADDR, format), &mut memory, &mut cache);
            assert!(cache.prefetched.is_empty(), "format {format} may be a buffer the GPU drew");
        }
        let registers = texture_registers(ADDR, 12);
        let mut cache = TextureCache::default();
        bind_texture(&registers, &mut memory, &mut cache, 0, None, false);
        prefetch_textures(&registers, &mut memory, &mut cache);
        assert!(cache.prefetched.is_empty(), "already decoded");
    }

    /// a decode is done once, by whichever comes first: the draw takes what
    /// a thread finished, decodes it itself when none started, and a decode
    /// no draw wants is not done.
    #[test]
    fn texture_decodes_run_once() {
        let key = (0, TextureFormat::Etc1, 64, 64, 1);
        let bytes = Watched::new(texture_bytes(TextureFormat::Etc1, 64, 64, 1)).bytes;
        let expected = decode_whole(&bytes, key, true);
        let job = || Arc::new(TextureJob { state: Mutex::new(TextureWork::Waiting(bytes.clone(), key, true)), done: Condvar::new() });
        // a thread finished it
        let done = job();
        let running = done.clone();
        std::thread::spawn(move || running.run()).join().unwrap();
        let (hash, kept, texels) = done.take().expect("decoded");
        assert!(*texels == *expected && kept == bytes && hash == fingerprint(&bytes));
        // a thread still on it: the take waits for it
        let busy = job();
        *busy.state.lock().unwrap() = TextureWork::Running;
        let finisher = busy.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            *finisher.state.lock().unwrap() = TextureWork::Done(1, Vec::new(), expected.clone());
            finisher.done.notify_all();
        });
        assert!(busy.take().is_some_and(|(hash, _, _)| hash == 1), "waited for the thread");
        thread.join().unwrap();
        // none started: the take decodes it, and a thread after finds it gone
        let waiting = job();
        assert!(waiting.take().is_some_and(|(_, _, texels)| *texels == *decode_whole(&bytes, key, true)));
        waiting.run();
        assert!(matches!(*waiting.state.lock().unwrap(), TextureWork::Gone));
        // dropped before any thread started: not decoded
        let dropped = job();
        drop(Prefetched { watch: 0, job: dropped.clone() });
        dropped.run();
        assert!(matches!(*dropped.state.lock().unwrap(), TextureWork::Gone));
    }

    /// Compare the experiment selector without changing global state. Require a device:
    /// silently skipping these comparisons would not validate loadOp CLEAR.
    /// a fill waits for the next drawing into its buffer across batches, as if it had been
    /// cleared at once, but a buffer a screen shows straight from the GPU is cleared as its
    /// batch goes.
    #[cfg(feature = "vulkan")]
    #[test]
    fn fills_wait_across_batches_unless_a_screen_shows_them() {
        use crate::format::ColorFormat::*;
        const OUTPUT: u32 = 0x10_0000;
        let device = std::sync::Arc::new(hardware::own_device().expect("Vulkan device for pending clears"));
        let mut results = Vec::new();
        for immediate in [false, true] {
            let gpu = hardware::Hardware::with_device(device.clone(), true, None).unwrap();
            let mut resources = Resources { hardware: Some(gpu.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let mut registers = target_registers();
            sized(&mut registers, 16, 16);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.9, BLUE));
            let gpu = resources.hardware.as_mut().unwrap();
            let transfer = hardware::Transfer {
                input: COLOR, output: OUTPUT, input_width: 16, input_height: 16, output_width: 16, output_height: 16,
                copy: (16, 16), scale: (1, 1), flip: false, input_linear: false, output_tiled: false,
                input_format: Rgba8, output_format: Rgba8,
                keep_alpha: false,
            };
            assert!(gpu.display_transfer(&mut memory, &transfer).unwrap());
            let mut result = Vec::new();
            let screen = gpu.screen(OUTPUT, (16, 16), 16, Rgba8, &[]).unwrap();
            result.extend(gpu.upright_pixels(screen, false).unwrap().0);
            // the drawn buffer's fill outlives the batch
            let fill = [0xB7, 0x68, 0x93, 0xD2].repeat(16 * 16);
            memory.write(COLOR, &fill);
            gpu.filled_path(COLOR, &fill, immediate).unwrap();
            gpu.submit_batch().unwrap();
            assert_eq!(gpu.pending_clears(), usize::from(!immediate), "the fill waits across the batch");
            // the screen's buffer's does not
            let shown = [0x21, 0x43, 0x65, 0xFF].repeat(16 * 16);
            memory.write(OUTPUT, &shown);
            gpu.filled_path(OUTPUT, &shown, immediate).unwrap();
            assert_eq!(gpu.pending_clears(), 2 * usize::from(!immediate), "the shown buffer's fill waits in its batch");
            gpu.submit_batch().unwrap();
            assert_eq!(gpu.pending_clears(), usize::from(!immediate), "the shown buffer's fill went with its batch");
            // half drawn over in a later batch, the other half as the fill left it
            registers[REG_VIEWPORT_WIDTH] = float24(4.0);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            let gpu = resources.hardware.as_mut().unwrap();
            assert_eq!(gpu.pending_clears(), 0, "the draw took the fill");
            gpu.flush(&mut memory).unwrap();
            let mut bytes = vec![0; 16 * 16 * 4];
            memory.read(COLOR, &mut bytes);
            result.extend(&bytes);
            memory.read(OUTPUT, &mut bytes);
            result.extend(bytes);
            results.push(result);
        }
        assert_eq!(results[0], results[1]);
    }

    /// writing one buffer back leaves another's fill waiting for its next drawing, which takes
    /// it as if it had been cleared at once.
    #[cfg(feature = "vulkan")]
    #[test]
    fn writing_back_one_buffer_leaves_anothers_fill_waiting() {
        use crate::format::ColorFormat::*;
        const OUTPUT: u32 = 0x10_0000;
        let device = std::sync::Arc::new(hardware::own_device().expect("Vulkan device for pending clears"));
        let mut results = Vec::new();
        for immediate in [false, true] {
            let gpu = hardware::Hardware::with_device(device.clone(), false, None).unwrap();
            let mut resources = Resources { hardware: Some(gpu.into()), ..Default::default() };
            let mut memory = ConsoleMemory::default();
            let mut registers = target_registers();
            sized(&mut registers, 16, 16);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.9, BLUE));
            let gpu = resources.hardware.as_mut().unwrap();
            let transfer = hardware::Transfer {
                input: COLOR, output: OUTPUT, input_width: 16, input_height: 16, output_width: 16, output_height: 16,
                copy: (16, 16), scale: (1, 1), flip: false, input_linear: false, output_tiled: false,
                input_format: Rgba8, output_format: Rgba8,
                keep_alpha: false,
            };
            assert!(gpu.display_transfer(&mut memory, &transfer).unwrap());
            let fill = [0xB7, 0x68, 0x93, 0xD2].repeat(16 * 16);
            memory.write(COLOR, &fill);
            gpu.filled_path(COLOR, &fill, immediate).unwrap();
            // the CPU reads the transfer's output, which goes back to memory; the drawn buffer's
            // fill keeps waiting
            gpu.sync(&mut memory, OUTPUT, 16 * 16 * 4).unwrap();
            assert_eq!(gpu.pending_clears(), usize::from(!immediate), "the fill outlives another buffer's write-back");
            registers[REG_VIEWPORT_WIDTH] = float24(4.0);
            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
            let gpu = resources.hardware.as_mut().unwrap();
            assert_eq!(gpu.pending_clears(), 0, "the draw took the fill");
            gpu.flush(&mut memory).unwrap();
            let mut result = vec![0; 16 * 16 * 4];
            memory.read(COLOR, &mut result);
            let mut output = vec![0; 16 * 16 * 4];
            memory.read(OUTPUT, &mut output);
            result.extend(output);
            results.push(result);
        }
        assert_eq!(results[0], results[1]);
    }

    #[cfg(feature = "vulkan")]
    /// the bottom screen drawn at half the scale (half_res_bottom), colour and depth, transfers
    /// and comes back to memory as it would drawn whole at that scale.
    #[test]
    fn the_bottom_screen_halved_comes_out_as_drawn_at_half_the_scale() {
        use crate::format::ColorFormat::*;
        const SIZE: u32 = 32;
        const OUTPUT: u32 = 0x10_0000;
        let Ok(device) = hardware::own_device() else { return };
        let device = std::sync::Arc::new(device);
        for scale in [2, 4] {
            let mut results = Vec::new();
            for (n, half) in [(scale, true), (scale / 2, false)] {
                let mut gpu = hardware::Hardware::with_device(device.clone(), true, None).unwrap();
                assert_eq!(gpu.set_scale(n), n);
                gpu.set_half_bottom(half).unwrap();
                gpu.bottom_draw = true;
                let mut resources = Resources { hardware: Some(gpu.into()), ..Default::default() };
                let mut memory = ConsoleMemory::default();
                let mut registers = target_registers();
                sized(&mut registers, SIZE, SIZE);
                registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
                registers[REG_DEPTHMAP_ENABLE] = 1;
                // depth tested (less) and written
                registers[REG_DEPTH_COLOR_MASK] |= 1 | (4 << 4) | (1 << 12);
                // the buffers are made, then cleared whole, which a halved buffer starts from
                rasterize_shaded(&registers, &mut memory, &mut resources, &cover(0.0, BLUE));
                let gpu = resources.hardware.as_mut().unwrap();
                assert_eq!(gpu.halved(), 0, "nothing to start from before the clear");
                for (addr, pixel) in [(COLOR, [0x21, 0x43, 0x65, 0x87]), (DEPTH, [0xFF, 0xFF, 0xFF, 0x00])] {
                    let fill = pixel.repeat((SIZE * SIZE) as usize);
                    memory.write(addr, &fill);
                    gpu.filled_path(addr, &fill, false).unwrap();
                }
                let mut seed = 7u32;
                let mut random = move || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1 << 24) as f32
                };
                for _ in 0..40 {
                    let color = [random(), random(), random(), random()];
                    let triangle: Vec<Vertex> = (0..3)
                        .map(|_| Vertex {
                            clip: [random() * 2.0 - 1.0, random() * 2.0 - 1.0, random() * 2.0 - 1.0, 1.0],
                            color,
                            texcoords: [[0.0; 2]; 3],
                            quaternion: [0.0, 0.0, 0.0, 1.0],
                            view: [0.0; 3],
                            texcoord0_w: 1.0,
                        })
                        .collect();
                    rasterize_shaded(&registers, &mut memory, &mut resources, &triangle);
                }
                let gpu = resources.hardware.as_mut().unwrap();
                assert_eq!(gpu.halved(), if half { 2 } else { 0 }, "color and depth halved at {n}x");
                let transfer = hardware::Transfer {
                    input: COLOR, output: OUTPUT, input_width: SIZE, input_height: SIZE, output_width: SIZE, output_height: SIZE,
                    copy: (SIZE, SIZE), scale: (1, 1), flip: false, input_linear: false, output_tiled: false,
                    input_format: Rgba8, output_format: Rgba8,
                    keep_alpha: false,
                };
                assert!(gpu.display_transfer(&mut memory, &transfer).unwrap());
                // no copy for the CPU goes along with a screen shown straight from the GPU, so its buffer
                // stays at the scale the picture was drawn at from the first transfer on, which the
                // presenter samples as it is
                assert_eq!(gpu.halved(), if half { 3 } else { 0 }, "the transfer reads the half-scale image into another");
                for _ in 0..6 {
                    assert!(gpu.display_transfer(&mut memory, &transfer).unwrap());
                }
                assert_eq!(gpu.halved(), if half { 3 } else { 0 }, "the screen's buffer halved too");
                let screen = gpu.screen(OUTPUT, (SIZE, SIZE), SIZE, Rgba8, &[]).unwrap();
                let shown = gpu.screen_image(screen).unwrap().expect("the screen straight from the GPU");
                assert_eq!(shown.rect, [0, 0, SIZE * scale / 2, SIZE * scale / 2], "shown at {}x", scale / 2);
                // a fill over the first two rows of tiles, which brings the color back whole first
                let rows = [0x5A, 0x3C, 0x96, 0xFF].repeat((SIZE * 16) as usize);
                memory.write(COLOR, &rows);
                gpu.filled_path(COLOR, &rows, false).unwrap();
                assert_eq!(gpu.halved(), 2 * usize::from(half), "depth and the screen's buffer stay halved");
                // the CPU reading them brings them back whole
                gpu.flush(&mut memory).unwrap();
                assert_eq!(gpu.halved(), 0);
                let mut read = |addr: u32| {
                    let mut bytes = vec![0u8; (SIZE * SIZE * 4) as usize];
                    memory.read(addr, &mut bytes);
                    bytes
                };
                let output = read(OUTPUT);
                let colors: std::collections::HashSet<&[u8]> = output.chunks(4).collect();
                assert!(colors.len() > 8, "something worth comparing");
                results.push([output, read(COLOR), read(DEPTH)]);
            }
            assert!(results[0] == results[1], "halved at {scale}x as drawn whole at {}x", scale / 2);
        }
    }

    /// a buffer, or a buffer's first half-scale image, made while a rendering into another is
    /// open: its layout barrier has to come after that rendering, which image() asserts.
    #[cfg(feature = "vulkan")]
    #[test]
    fn images_made_between_draws_end_the_open_rendering() {
        const SIZE: u32 = 32;
        const OTHER: u32 = 0x10_0000;
        let Ok(device) = hardware::own_device() else { return };
        let mut gpu = hardware::Hardware::with_device(std::sync::Arc::new(device), true, None).unwrap();
        assert_eq!(gpu.set_scale(2), 2);
        gpu.set_half_bottom(true).unwrap();
        let mut resources = Resources { hardware: Some(gpu.into()), ..Default::default() };
        let mut memory = ConsoleMemory::default();
        let mut registers = target_registers();
        sized(&mut registers, SIZE, SIZE);
        let mut other = registers.clone();
        other[REG_COLOR_BUFFER_ADDRESS] = OTHER >> 3;
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(0.0, BLUE));
        // the other buffer is made here, the first one's rendering open
        rasterize_shaded(&other, &mut memory, &mut resources, &cover(0.0, BLUE));
        // a clear waiting on the first buffer, so its next bottom-screen draw halves it
        let fill = [0x21, 0x43, 0x65, 0x87].repeat((SIZE * SIZE) as usize);
        memory.write(COLOR, &fill);
        resources.hardware.as_mut().unwrap().filled_path(COLOR, &fill, false).unwrap();
        rasterize_shaded(&other, &mut memory, &mut resources, &cover(0.0, BLUE));
        // and its half image is made here, the other's rendering open
        resources.hardware.as_mut().unwrap().bottom_draw = true;
        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(0.0, BLUE));
        assert_eq!(resources.hardware.as_ref().unwrap().halved(), 1, "the bottom-screen draw halved its buffer");
    }

    #[cfg(feature = "vulkan")]
    #[test]
    fn pending_attachment_clears_match_immediate_fills() {
        use crate::format::ColorFormat::*;
        const OUTPUT: u32 = 0x10_0000;
        let device = std::sync::Arc::new(hardware::own_device().expect("Vulkan device for pending clears"));
        // draw, depth/stencil test, texture copy, display transfer, CPU write-back,
        // repeated fill, and independent real/twin draws.
        for case in 0..7 {
            let formats: &[ColorFormat] = if case == 0 { &[Rgba8, Rgb8, Rgb565, Rgb5A1, Rgba4] } else { &[Rgba8] };
            for &format in formats {
                let mut results = Vec::new();
                for immediate in [false, true] {
                    let mut gpu = hardware::Hardware::with_device(device.clone(), true, None).unwrap();
                    gpu.set_twins(case == 6);
                    let mut resources = Resources { hardware: Some(gpu.into()), ..Default::default() };
                    let mut memory = ConsoleMemory::default();
                    let mut registers = target_registers();
                    sized(&mut registers, 16, 16);
                    registers[REG_COLOR_BUFFER_FORMAT] = format.color_buffer_raw() << 16;
                    registers[REG_DEPTH_COLOR_MASK] |= 1 << 12;
                    registers[REG_VIEWPORT_DEPTH_RANGE] = float24(-1.0);
                    registers[REG_DEPTHMAP_ENABLE] = 1;
                    rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.9, BLUE));
                    let bpp = format.bytes_per_pixel();
                    let pixel = &([0xB7, 0x68, 0x93, 0xD2][..bpp]);
                    let fill = pixel.repeat(16 * 16);
                    memory.write(COLOR, &fill);
                    let gpu = resources.hardware.as_mut().unwrap();
                    gpu.filled_path(COLOR, &fill, immediate).unwrap();
                    assert_eq!(gpu.pending_clears(), usize::from(!immediate));
                    if case == 1 {
                        let depth = [0xFF, 0xFF, 0xBF, 0xA5].repeat(16 * 16);
                        memory.write(DEPTH, &depth);
                        gpu.filled_path(DEPTH, &depth, immediate).unwrap();
                        assert_eq!(gpu.pending_clears(), 2 * usize::from(!immediate));
                        registers[REG_DEPTH_COLOR_MASK] |= 1 | (4 << 4); // less
                        registers[REG_STENCIL_TEST] = 1 | (2 << 4) | (0xA5 << 16) | (0xFF << 24); // equal
                    }
                    if case == 5 {
                        let fill = [0xE9, 0x15, 0x46, 0x81].repeat(16 * 16);
                        memory.write(COLOR, &fill);
                        gpu.filled_path(COLOR, &fill, immediate).unwrap();
                        assert_eq!(gpu.pending_clears(), usize::from(!immediate));
                    }
                    // the fills outlive the batch, and whatever comes next takes them in the next
                    gpu.submit_batch().unwrap();
                    assert_eq!(gpu.pending_clears(), if immediate { 0 } else if case == 1 { 2 } else { 1 });
                    if matches!(case, 0 | 1 | 5 | 6) {
                        // Leave half the clear visible and test the other half by drawing.
                        registers[REG_VIEWPORT_WIDTH] = float24(4.0);
                        if case == 6 { gpu.pass = Pass::Twinned; }
                        rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, RED));
                        if case == 6 {
                            let gpu = resources.hardware.as_mut().unwrap();
                            assert_eq!(gpu.pending_clears(), usize::from(!immediate), "twin initialization remains independent");
                            gpu.pass = Pass::Twin;
                            registers[REG_VIEWPORT_XY] = 8;
                            rasterize_shaded(&registers, &mut memory, &mut resources, &cover(-0.5, GREEN));
                            resources.hardware.as_mut().unwrap().pass = Pass::Real;
                        } else {
                            assert_eq!(resources.hardware.as_ref().unwrap().pending_clears(), 0, "draw consumed the clear");
                        }
                    }
                    let gpu = resources.hardware.as_mut().unwrap();
                    let mut result = Vec::new();
                    if case == 2 {
                        assert!(gpu.texture_copy(&mut memory, COLOR, OUTPUT, (16 * 16 * bpp) as u32).unwrap());
                    }
                    if case == 3 || case == 6 {
                        let transfer = hardware::Transfer {
                            input: COLOR, output: OUTPUT, input_width: 16, input_height: 16, output_width: 16, output_height: 16,
                            copy: (16, 16), scale: (1, 1), flip: false, input_linear: false, output_tiled: false,
                            input_format: format, output_format: Rgba8,
                            keep_alpha: false,
                        };
                        assert!(gpu.display_transfer(&mut memory, &transfer).unwrap());
                        let screen = gpu.screen(OUTPUT, (16, 16), 16, Rgba8, &[]).unwrap();
                        result.extend(gpu.upright_pixels(screen, false).unwrap().0);
                        if case == 6 { result.extend(gpu.upright_pixels(screen, true).unwrap().0); }
                    }
                    gpu.flush(&mut memory).unwrap();
                    assert_eq!(gpu.pending_clears(), 0, "no clear crosses submission");
                    let mut bytes = vec![0; 16 * 16 * bpp];
                    memory.read(if case == 2 { OUTPUT } else { COLOR }, &mut bytes);
                    result.extend(bytes);
                    if case == 1 {
                        let mut depth = vec![0; 16 * 16 * 4];
                        memory.read(DEPTH, &mut depth);
                        assert!(depth.chunks_exact(4).all(|p| p[3] == 0xA5));
                        result.extend(depth);
                    }
                    results.push(result);
                }
                assert_eq!(results[0], results[1], "case {case}, format {format:?}");
            }
        }
    }

}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: random programs, uploads and vertices against hashes measured in the C++.
//!
//! The files of azahar-rf were built as they are, with nihstro, Boost and xxHash, and driven by the same random
//! numbers. EX2 and LG2 are left out, because they differ from one C library to the next. One thing was changed in the
//! C++: its interpreter keeps the loop counter before it sets a new one, as its JIT does.

use super::*;
use crate::regs::{PackedAttribute, PipelineRegs, RasterizerRegs, RegsInternal};
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;

/// SplitMix64, high half dropped.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
    fn value(&mut self) -> [F24; 4] {
        const INF: f32 = f32::INFINITY;
        const VALUES: [f32; 16] =
            [0.0, -0.0, 1.0, -1.0, 0.5, 2.0, 3.25, -7.0, INF, -INF, f32::NAN, 1e20, 100.0, -40.0, 0.1, 200.0];
        std::array::from_fn(|_| F24::new(VALUES[self.below(16) as usize]))
    }
    fn values(&mut self) -> AttributeBuffer {
        std::array::from_fn(|_| self.value())
    }
    /// Arithmetic, or flow that only goes forward, so that every program ends.
    fn instruction(&mut self, at: u32, emits: bool) -> u32 {
        const ARITHMETIC: [u32; 22] =
            [0, 1, 2, 3, 8, 9, 10, 11, 12, 13, 14, 15, 0x12, 0x13, 0x18, 0x1A, 0x1B, 0x2E, 0x2F, 0x12, 0x2E, 0x13];
        match self.below(16) {
            0..3 => (0x30 + self.below(16)) << 26 | self.next() & 0x3FF_FFFF,
            3..10 => ARITHMETIC[self.below(22) as usize] << 26 | self.next() & 0x3FF_FFFF,
            10..12 if !emits => 0x21 << 26,
            10..12 => {
                let (vertex, flags) = (self.below(3), self.below(4));
                if self.below(2) != 0 { 0x2A << 26 } else { 0x2B << 26 | vertex << 24 | flags << 22 }
            }
            _ => {
                let op = match 0x20 + self.below(14) {
                    0x22 if self.below(3) != 0 => 0x29,
                    0x2A | 0x2B => 0x27,
                    op => op,
                };
                let (condition, target, count) = (self.below(16), at + 1 + self.below(7), self.below(5));
                op << 26 | condition << 22 | target << 10 | count
            }
        }
    }
    fn program(&mut self, number: u32, emits: bool) -> ShaderSetup {
        let mut setup = ShaderSetup::new();
        let filler = if number % 16 == 7 { 0x21 << 26 } else { 0x22 << 26 };
        let code: [u32; 56] = std::array::from_fn(|i| if i < 40 { self.instruction(i as u32, emits) } else { filler });
        setup.write_program(0, &code);
        setup.write_swizzles(0, &std::array::from_fn::<u32, 128, _>(|_| self.next()));
        setup.uniforms.f.fill_with(|| self.value());
        setup.write_bools(self.next());
        for i in 0..4 {
            setup.write_int(i, [self.below(3) as u8, self.next() as u8, self.next() as u8, 0]);
        }
        setup
    }
    fn output_map(&mut self) -> RasterizerRegs {
        let mut regs = RasterizerRegs::default();
        regs.0[0x10..0x17].fill_with(|| self.next());
        regs.0[0xF] = self.below(8);
        regs
    }
}
/// FNV.
struct Hash(u64);
impl Hash {
    fn new() -> Self {
        Self(0xCBF2_9CE4_8422_2325)
    }
    fn add(&mut self, value: u32) {
        self.0 = (self.0 ^ u64::from(value)).wrapping_mul(0x100_0000_01B3);
    }
    fn add64(&mut self, value: u64) {
        self.add(value as u32);
        self.add((value >> 32) as u32);
    }
    /// Hosts differ in the bits of what is not a number.
    fn float(&mut self, value: F24) {
        self.add(if value.get().is_nan() { 0x7FC0_0000 } else { value.get().to_bits() });
    }
    fn values(&mut self, values: &[[F24; 4]]) {
        values.as_flattened().iter().for_each(|&value| self.float(value));
    }
    /// And in the conversion of what no integer can hold. Such an offset does nothing.
    fn address(&mut self, value: i32) {
        self.add(if i8::try_from(value).is_ok() { value as u32 } else { 0 });
    }
    fn unit(&mut self, unit: &ShaderUnit) {
        self.values(&unit.input);
        self.values(&unit.temporary);
        self.values(unit.output.as_flattened());
        self.address(unit.address[0]);
        self.address(unit.address[1]);
        self.add(unit.address[2] as u32);
        self.add(unit.condition[0].into());
        self.add(unit.condition[1].into());
        self.add(unit.output_bank.into());
    }
    fn vertices(&mut self, vertices: &[OutputVertex]) {
        bytemuck::cast_slice::<_, F24>(vertices).iter().for_each(|&value| self.float(value));
    }
}

struct HashEmitter {
    mask: u32,
    at: usize,
    primitive: bool,
    winding: bool,
    buffer: [AttributeBuffer; 3],
    hash: Hash,
}
impl Emitter for HashEmitter {
    fn set(&mut self, vertex: u8, primitive: bool, winding: bool) {
        (self.at, self.primitive, self.winding) = (vertex.into(), primitive, winding);
    }
    fn emit(&mut self, output: &AttributeBuffer) {
        pack_outputs(output, self.mask, &mut self.buffer[self.at]);
        if self.primitive {
            if self.winding {
                self.hash.add(77);
            }
            self.buffer.iter().for_each(|vertex| self.hash.values(vertex));
        }
    }
}

#[test]
fn programs_run_and_hash_like_in_the_cpp() {
    let mut r = Random(1);
    let (mut runs, mut traces, mut reached) = (Hash::new(), Hash::new(), Hash::new());
    let mut engine = Interpreter;
    for number in 0..3000 {
        let emits = number % 2 == 0;
        let mut setup = r.program(number, emits);
        let entry = r.below(4);
        engine.prepare(&mut setup, entry);
        let mask = r.next() & 0xFFFF;
        let buffer = Zeroable::zeroed();
        let mut emitter = HashEmitter { mask, at: 0, primitive: false, winding: false, buffer, hash: Hash::new() };
        let mut unit = ShaderUnit { input: r.values(), ..Default::default() };
        for _ in 0..2 {
            engine.run(&setup, &mut unit, Some(&mut emitter));
            emitter.hash.unit(&unit);
        }
        runs.add64(emitter.hash.0);

        let got = setup.reached(entry);
        reached.add64(got.code_hash);
        reached.add64(got.swizzle_hash);
        reached.add(got.tested_bools.into());
        for _ in 0..40 {
            let (mask, values) = setup.bool_specialization(r.next() as u16, entry);
            reached.add(mask.into());
            reached.add(values.into());
        }
        reached.add64(setup.program_hash());
        reached.add64(setup.swizzle_hash());

        if number % 8 == 1 {
            let mut config = ShaderRegs::default();
            for word in [9, 0xB, 0xC] {
                config.0[word] = r.next();
            }
            let steps = engine.trace(&setup, &config, &r.values());
            for step in &steps {
                traces.add(step.at);
                match Instruction(setup.program[step.at as usize]).op() {
                    Op::Mova => step.address.into_iter().for_each(|address| traces.address(address)),
                    Op::JmpC | Op::CallC | Op::IfC | Op::BreakC => {
                        step.condition.into_iter().for_each(|code| traces.add(code.into()))
                    }
                    _ => {}
                }
            }
            traces.add(steps.len() as u32);
        }
    }
    assert_eq!(runs.0, 0xd692_98d3_dcf8_d4ed);
    assert_eq!(traces.0, 0x73ec_91f6_0886_b060);
    assert_eq!(reached.0, 0x022b_a259_e173_7842);
}

#[test]
fn uploads_hash_like_in_the_cpp() {
    let (mut r, mut h) = (Random(2), Hash::new());
    let mut setup = ShaderSetup::new();
    for number in 0..2000 {
        let count = r.below(130);
        let at = r.below(if number < 1000 { 600 } else { 4096 } - count + 1) as usize;
        let values = 1 + r.below(3);
        let words: Vec<u32> = (0..count).map(|_| r.below(values)).collect();
        if number % 2 != 0 {
            setup.write_swizzles(at, &words);
        } else {
            setup.write_program(at, &words);
        }
        h.add(setup.program_len);
        h.add(setup.swizzle_len);
        h.add64(setup.program_hash());
        h.add64(setup.swizzle_hash());
    }
    assert_eq!(h.0, 0x15c1_ae95_e18d_ff54);
}

#[test]
fn uniform_ports_work_like_in_the_cpp() {
    let (mut r, mut h) = (Random(3), Hash::new());
    let mut setup = ShaderSetup::new();
    let mut config = ShaderRegs::default();
    for _ in 0..4000 {
        if r.below(3) == 0 {
            let index = if r.below(8) != 0 { r.below(100) } else { 0x7F };
            config.0[0x10] = index | r.below(2) << 31;
        }
        setup.uniforms_dirty = false;
        match r.below(8) {
            0 => setup.write_bools(r.below(4)),
            1 => {
                let index = r.below(4);
                setup.write_int(index, [r.below(2) as u8, 0, 1, 2]);
            }
            kind => {
                let count = if kind == 2 { 1 } else { r.below(40) };
                let same = r.below(2) != 0;
                let words: Vec<u32> =
                    (0..count).map(|_| (r.next(), same)).map(|(x, s)| if s { 0x3F00_0000 } else { x }).collect();
                let (first, count) = setup.write_floats(&mut config, &words).unwrap_or((999, 0));
                h.add(first);
                h.add(count);
            }
        }
        h.add(setup.uniforms_dirty.into());
        h.add(setup.uniforms_epoch);
        h.add(config.uniform_setup().index());
        h.add(setup.uniform_queue.index);
    }
    h.values(&setup.uniforms.f);
    setup.uniforms.b.iter().chain(setup.uniforms.i.as_flattened()).for_each(|&byte| h.add(byte.into()));
    assert_eq!(h.0, 0x60ad_90f1_a05f_40d9);
}

/// `save` puts pipeline, setup and assembler through a state before every vertex, which must change nothing.
fn pipeline_hash(save: bool) -> u64 {
    let (mut r, mut h) = (Random(4), Hash::new());
    let mut engine = Interpreter;
    let (mut out, mut triangles) = (Vec::new(), Vec::new());
    for number in 0..900 {
        let mut setup = r.program(number, true);
        let mut regs = RegsInternal::default();
        regs.rasterizer = r.output_map();
        let (mut pipeline, mut assembler) = (GeometryPipeline::new(), PrimitiveAssembler::default());
        assembler.reconfigure(3);
        let mode = number % 4;
        for _ in 0..2 {
            let per_vertex = 1 + r.below(4);
            let mut times = 1 + r.below(4);
            if mode == 1 {
                times = times.min(16 / per_vertex);
            }
            let maps = [r.next(), r.next(), r.next() & 0xFFFF];
            let (main, start, entry) = (r.below(3), r.below(60), r.below(4));
            let words = &mut regs.pipeline.0;
            words[0x29] = [0, 2, 0x8000_0002, 2][mode as usize];
            (words[0x4A], words[0x51], words[0x54]) = (per_vertex - 1, per_vertex - 1, main);
            words[0x52] = [2, 0, 1, 2][mode as usize] | (times - 1) << 8 | (per_vertex - 1) << 12 | start << 16;
            regs.gs.0[9] = (per_vertex * times - 1) & 0xF | u32::from(mode >= 2) << 8 | 0x0800_0000;
            regs.gs.0[0xA] = entry;
            regs.gs.0[0xB..0xE].copy_from_slice(&maps);
            pipeline.reconfigure(&regs);
            pipeline.setup(&regs, &mut setup, &mut engine);
            for _ in 0..3 {
                let mut total = times;
                h.add(pipeline.needs_index_input().into());
                if pipeline.needs_index_input() {
                    total = 1 + r.below(10);
                    pipeline.submit_index(total);
                }
                for _ in 0..total {
                    if save {
                        reload(&mut pipeline, GeometryPipeline::new());
                        reload(&mut assembler, PrimitiveAssembler::default());
                        reload(&mut setup, ShaderSetup::new());
                        pipeline.setup(&regs, &mut setup, &mut engine);
                    }
                    pipeline.submit_vertex(&regs, &mut setup, &mut engine, &r.values(), &mut out);
                    for (winding, vertex) in out.drain(..) {
                        if winding {
                            assembler.set_winding();
                        }
                        assembler.submit(&OutputVertex::new(&regs.rasterizer, &vertex), &mut triangles);
                    }
                    h.vertices(&triangles);
                    triangles.clear();
                    h.add(pipeline.is_empty().into());
                    h.add(assembler.is_empty().into());
                    h.add(pipeline.needs_index_input().into());
                }
            }
        }
        h.unit(pipeline.unit());
        h.values(&setup.uniforms.f);
        setup.uniforms.b.iter().for_each(|&bool| h.add(bool.into()));
    }
    h.0
}
#[test]
fn the_geometry_pipeline_works_like_in_the_cpp() {
    assert_eq!(pipeline_hash(false), 0xd132_e166_0101_c66e);
}
#[test]
fn a_state_can_be_taken_at_every_vertex() {
    assert_eq!(pipeline_hash(true), 0xd132_e166_0101_c66e);
}

#[test]
fn vertices_are_mapped_and_assembled_like_in_the_cpp() {
    let (mut r, mut h) = (Random(5), Hash::new());
    let mut assembler = PrimitiveAssembler::default();
    let mut triangles = Vec::new();
    for _ in 0..5000 {
        let kind = r.below(12);
        match kind {
            0 => assembler.reconfigure(r.below(4)),
            1 => assembler.reset(),
            _ => {}
        }
        if kind < 5 {
            assembler.set_winding();
        }
        let regs = r.output_map();
        assembler.submit(&OutputVertex::new(&regs, &r.values()), &mut triangles);
        h.vertices(&triangles);
        triangles.clear();
        h.add(assembler.is_empty().into());
        h.add(assembler.topology().0);
    }
    assert_eq!(h.0, 0xf37e_7430_95cb_2feb);
}

#[test]
fn vertices_are_loaded_like_in_the_cpp() {
    let (mut r, mut h) = (Random(6), Hash::new());
    let memory = GuestMemory::new(true).unwrap();
    let words: Vec<u32> = (0..0x4000).map(|_| r.next()).collect();
    assert!(memory.write_phys(PAddr(0x2000_0000), bytemuck::cast_slice(&words)));
    for _ in 0..5000 {
        let mut regs = PipelineRegs::default();
        regs.0[1..0x27].fill_with(|| r.next());
        for loader in 0..12 {
            regs.0[3 + loader * 3] &= 0x3FFF;
            if r.below(3) != 0 {
                regs.0[5 + loader * 3] &= 0x3FFF_FFFF;
            }
        }
        let loader = VertexLoader::new(&regs);
        let defaults = r.values();
        h.add(loader.attributes() as u32);
        for _ in 0..4 {
            // At the start of the memory, or over its end.
            let base = if r.below(4) != 0 { 0x2000_0000 } else { 0x3000_0000 - 0x3000 } + r.below(0x4000);
            let index = if r.below(8) != 0 { r.below(100) } else { r.next() };
            h.values(&loader.load(&memory, PAddr(base), index, &defaults));
        }
    }
    assert_eq!(h.0, 0x46a6_38c5_b728_82fa);
}

#[test]
fn bad_states_are_refused() {
    let load = |setup: &dyn State, into: &mut dyn State| {
        let mut bytes = Vec::new();
        setup.save(&mut StateWriter::new(&mut bytes, StateMode::SaveState));
        into.load(&mut StateReader::new(&bytes, StateMode::SaveState))
    };
    let mut setup = ShaderSetup::new();
    setup.uniform_queue = PackedAttribute { words: [0; 4], index: 4 };
    assert!(load(&setup, &mut ShaderSetup::new()).is_err());
    let unit = ShaderUnit { output_bank: 2, ..Default::default() };
    assert!(load(&unit, &mut ShaderUnit::default()).is_err());
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: command lists run against a rasterizer that writes down what it is told.

use super::*;
use crate::accelerated::tests::Random;
use crate::facts::{DrawFacts, DrawPixelCopy, DrawTextureRows, UniformSet};
use crate::list_handover::{LIST_SLACK, Taken, take_called_lists};
use crate::rasterizer::DrawHints;
use crate::regs::{
    AttributeLoader, DisplayTransferConfig, IndexFormat, MemoryFillConfig, RegsInternal, TriangleTopology,
    VertexAttributeFormat, base, shader_id,
};
use crate::shader::FloatUniforms;
use cal3ds_api::StateMode;
use cal3ds_mem::{ArmRequest, GpuUse};
use std::cell::Cell;

/// What a stand-in for `draw_facts` answers, for a test that is about what a draw does with it. A test runs on one
/// thread.
#[derive(Clone, Copy, Default)]
struct Answers {
    colour: bool,
    depth: bool,
    depth_values: bool,
    covers: bool,
    covers_exactly: bool,
    hints: DrawHints,
}
thread_local! {
    /// Without it `draw_facts` itself looks at the draws.
    static ANSWERS: Cell<Option<Answers>> = Cell::default();
    static SETUP: Cell<DrawSetup> = Cell::default();
    /// Vertices of the last immediate draw that the rules were told of.
    static IMMEDIATE: Cell<Option<usize>> = Cell::default();
}
struct Facts<'a>(&'a PicaState, bool, Answers);
impl DrawFacts for Facts<'_> {
    fn regs(&self) -> &RegsInternal {
        &self.0.regs.internal
    }
    fn is_immediate(&self) -> bool {
        self.1
    }
    fn may_overwrite_colour(&mut self) -> bool {
        self.2.colour
    }
    fn may_overwrite_depth(&mut self) -> bool {
        self.2.depth
    }
    fn may_overwrite_depth_values(&mut self) -> bool {
        self.2.depth_values
    }
    fn covers_viewport(&mut self) -> bool {
        self.2.covers
    }
    fn covers_viewport_exactly(&mut self) -> bool {
        self.2.covers_exactly
    }
    fn cover_test_is_costly(&self) -> bool {
        unreachable!()
    }
    fn viewport_spans_target(&mut self) -> bool {
        unreachable!()
    }
    fn texture_rows(&mut self) -> Option<DrawTextureRows> {
        unreachable!()
    }
    fn copies_pixels(&mut self) -> Option<DrawPixelCopy> {
        unreachable!()
    }
    fn state_hash(&mut self, _: bool) -> u64 {
        unreachable!()
    }
    fn state_hash_but_light_vectors(&mut self) -> u64 {
        unreachable!()
    }
    fn for_state_registers(&self, _: bool, _: &mut dyn FnMut(u32, u32)) {
        unreachable!()
    }
    fn uniforms(&self) -> &FloatUniforms {
        unreachable!()
    }
    fn uniforms_read(&mut self) -> UniformSet {
        unreachable!()
    }
    fn uniforms_zero_sign(&mut self) -> UniformSet {
        unreachable!()
    }
    fn output_hash(&mut self) -> Option<u64> {
        unreachable!()
    }
}
pub(super) fn facts<'a>(
    memory: &'a GuestMemory,
    pica: &'a mut PicaState,
    engine: &'a mut dyn ShaderEngine,
    caches: &'a mut FactCaches,
    programs: &'a mut ProgramAnalysis,
    indexed: bool,
    immediate: Option<&'a [OutputVertex]>,
) -> Box<dyn DrawFacts + 'a> {
    if let Some(vertices) = immediate {
        IMMEDIATE.set(Some(vertices.len()));
    }
    match ANSWERS.get() {
        Some(answers) => Box::new(Facts(pica, immediate.is_some(), answers)),
        None => crate::draw_facts::facts(memory, pica, engine, caches, programs, indexed, immediate),
    }
}
pub(super) fn hints(
    memory: &GuestMemory,
    pica: &mut PicaState,
    engine: &mut dyn ShaderEngine,
    caches: &mut FactCaches,
    programs: &mut ProgramAnalysis,
    indexed: bool,
    upscaled: bool,
) -> DrawHints {
    SETUP.set(pica.draw);
    match ANSWERS.get() {
        Some(answers) => answers.hints,
        None => crate::draw_facts::hints(memory, pica, engine, caches, programs, indexed, upscaled),
    }
}

#[derive(Default)]
struct Recorder {
    accelerates: bool,
    wants_depth_resets: bool,
    accelerated: Vec<(bool, DrawHints)>,
    /// Vertices, hints, and register 0x100 at the time.
    triangles: Vec<(Vec<OutputVertex>, DrawHints, u32)>,
    /// Calls without a triangle.
    without: usize,
}
impl Rasterizer for Recorder {
    fn draw_accelerated(&mut self, _: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        self.accelerated.push((indexed, *hints));
        self.accelerates
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints) {
        if triangles.is_empty() {
            self.without += 1;
            return;
        }
        self.triangles.push((triangles.to_vec(), *hints, pica.regs.internal.words()[0x100]));
    }
    fn fill(&mut self, _: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, _: PAddr, _: u32) {}
    fn invalidate(&mut self, _: PAddr, _: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
    fn wants_depth_resets(&self, _: bool) -> bool {
        self.wants_depth_resets
    }
}
struct Judge {
    leaves_out: bool,
    asked: Vec<bool>,
}
impl DrawJudge for Judge {
    fn leaves_out_draw(&mut self, facts: &mut dyn DrawFacts) -> bool {
        self.asked.push(facts.is_immediate());
        self.leaves_out
    }
    fn other_work(&mut self) {}
}

const LIST: PAddr = PAddr(0x2000_0000);
const VERTICES: PAddr = PAddr(0x1800_0000);

struct Bench {
    memory: Arc<GuestMemory>,
    core: PicaCore,
    rasterizer: Recorder,
    judge: Judge,
    interrupts: Vec<u64>,
}
impl Bench {
    fn new() -> Self {
        ANSWERS.set(None);
        let memory = GuestMemory::new(false).unwrap();
        let core = PicaCore::new(memory.clone());
        let judge = Judge { leaves_out: false, asked: Vec::new() };
        Self { memory, core, rasterizer: Recorder::default(), judge, interrupts: Vec::new() }
    }
    fn put(&self, addr: PAddr, words: &[u32]) {
        assert!(self.memory.write_phys(addr, bytemuck::cast_slice(words)));
    }
    fn run(&mut self, list: &[u32]) {
        self.put(LIST, list);
        // Without the word that fills up the last command: it would be taken for half of another one.
        let mut end = 0usize;
        while end.next_multiple_of(2) < list.len() {
            end = end.next_multiple_of(2) + 2;
            end += CommandHeader(list[end - 1]).extra() as usize;
        }
        self.process(end as u32 * 4, None);
    }
    fn process(&mut self, len: u32, taken: Option<(&[u8], &Taken)>) {
        let mut cx = ListContext {
            rasterizer: &mut self.rasterizer,
            judge: &mut self.judge,
            interrupts: &mut self.interrupts,
            list_copy: taken.map(|(list, _)| list),
            called: taken.map_or(&[], |(_, taken)| &taken.lists),
            called_bytes: taken.map_or(&[], |(_, taken)| &taken.bytes),
        };
        self.core.process_list(LIST, len, false, &mut cx);
    }
    fn word(&self, id: u32) -> u32 {
        self.core.state.regs.internal.words()[id as usize]
    }
    fn commands(&self) -> u64 {
        // 22.4 ns each, cut off.
        (self.core.processor.delay.clone().take() as f64 / 22.4).ceil() as u64
    }
    fn saved(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.core.save(&mut StateWriter::new(&mut out, StateMode::RunAhead));
        out
    }
}
fn header(id: u32, mask: u32, extra: usize, sequential: bool) -> u32 {
    assert!(extra < 256);
    id | mask << 16 | (extra as u32) << 20 | u32::from(sequential) << 31
}
fn one(id: u32, value: u32) -> [u32; 2] {
    [value, header(id, 0xF, 0, false)]
}
/// `values` to one register, or to the registers from it on.
fn many(id: u32, mask: u32, values: &[u32], sequential: bool) -> Vec<u32> {
    let mut list = vec![values[0], header(id, mask, values.len() - 1, sequential)];
    list.extend(&values[1..]);
    list.resize(list.len().next_multiple_of(2), 0);
    list
}
fn irq_end() -> [u32; 2] {
    one(id::IRQ_REQUEST, 0x1234_5678)
}

/// Raw float24 of whole numbers and halves.
fn raw(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}
fn attribute(value: [f32; 4]) -> [u32; 3] {
    let [x, y, z, w] = value.map(raw);
    [w << 8 | z >> 16, z << 16 | y >> 8, y << 24 | x]
}
/// Vertex shader that passes its first attribute on as the position.
fn pass_through() -> Vec<u32> {
    let vs = |id| base::VS + id;
    let mut list = Vec::new();
    list.extend(one(vs(shader_id::PROGRAM), 0));
    list.extend(many(vs(shader_id::PROGRAM_WORD), 0xF, &[0x13 << 26, 0x22 << 26], false));
    list.extend(one(vs(shader_id::SWIZZLE_PATTERNS), 0));
    list.extend(one(vs(shader_id::SWIZZLE_WORD), 0x1B << 5 | 0xF));
    list.extend(one(vs(shader_id::OUTPUT_MASK), 1));
    list.extend(one(vs(0x0A), 0));
    list.extend(one(vs(0x0B), 0x7654_3210));
    list.extend(one(0x04F, 1)); // outputs
    list.extend(one(0x050, 0x0302_0100)); // position
    list
}
fn positions(vertices: &[OutputVertex]) -> Vec<f32> {
    vertices.iter().map(|vertex| vertex.position[0].get()).collect()
}
/// Vertices whose x is their number, as one array of four floats, and a triangle list.
fn vertex_array(bench: &Bench, count: u32) -> Vec<u32> {
    let vertices: Vec<u32> = (0..count).flat_map(|n| [n as f32, 0.0, 0.0, 1.0].map(f32::to_bits)).collect();
    bench.put(VERTICES, &vertices);
    let mut pipeline = crate::regs::PipelineRegs::zeroed();
    let arrays = pipeline.vertex_attributes_mut();
    arrays.set_base_address(VERTICES.0 / 16);
    arrays.set_format(0, VertexAttributeFormat::FLOAT, 4);
    let loader: &mut AttributeLoader = &mut arrays.attribute_loaders_mut()[0];
    loader.set_byte_count(16);
    loader.set_component_count(1);
    let mut list = pass_through();
    list.extend(many(base::PIPELINE, 0xF, &pipeline.0[..6], true));
    list.extend(one(id::TRIANGLE_TOPOLOGY, 0));
    list
}
fn draw(first: u32, count: u32) -> Vec<u32> {
    [one(0x228, count), one(0x22A, first), one(id::TRIGGER_DRAW, 1)].concat()
}

#[test]
fn registers_begin_as_gsp_leaves_them() {
    let bench = Bench::new();
    let regs = &bench.core.state.regs;
    assert_eq!((regs.internal.misc.irq_autostop(), regs.internal.misc.irq_compare()), (1, 0x1234_5678));
    assert_eq!((regs.screens[0].address_right2(), regs.screens[0].height()), (PAddr(0x182B_9800), 400));
    assert_eq!((regs.screens[1].address_left2(), regs.screens[1].stride()), (PAddr(0x184C_7800), 720));
    assert_eq!(regs.internal.gs.shader_mode(), ShaderMode::VS);
    assert_eq!(bench.core.state.dirty, DirtyRegs::ALL);
}

#[test]
fn masks_and_interrupts_go_by_bytes() {
    assert_eq!([0, 1, 2, 5, 8, 0xF].map(expand_mask), [0, 0xFF, 0xFF00, 0xFF_00FF, 0xFF00_0000, u32::MAX]);
    assert!(irq_matches(0x1100_0000, 0x1122_3344));
    assert!(irq_matches(0x44, 0x1122_3344));
    assert!(!irq_matches(0x4433_2211, 0x1122_3344));
}

#[test]
fn an_interrupt_ends_the_list_if_it_is_to() {
    let mut bench = Bench::new();
    bench.run(&[one(0x101, 1), irq_end(), one(0x101, 2)].concat());
    assert_eq!((bench.word(0x101), &bench.interrupts[..]), (1, &[44][..])); // two commands of 22.4 ns

    bench.run(&[one(id::IRQ_REQUEST, 0x7856_3412), one(id::IRQ_AUTOSTOP, 0), irq_end(), one(0x101, 3)].concat());
    assert_eq!((bench.word(0x101), &bench.interrupts[..]), (3, &[44, 67][..]));
    // Four of them in a row, of which the second is the first that matches.
    bench.run(&one(id::IRQ_AUTOSTOP, 1));
    bench.interrupts.clear();
    bench.run(&many(id::IRQ_REQUEST, 0xF, &[0x7856_3412, 0x7856_3412, 0x1234_5678, 0x1234_5678], false));
    // The register has the last already, so the first of the burst raises it.
    assert_eq!((bench.interrupts.len(), bench.word(id::IRQ_REQUEST)), (1, 0x1234_5678));
}

#[test]
fn a_list_that_is_ignored_only_raises_its_interrupt() {
    let mut bench = Bench::new();
    bench.put(LIST, &one(0x101, 7));
    let mut cx = ListContext {
        rasterizer: &mut bench.rasterizer,
        judge: &mut bench.judge,
        interrupts: &mut bench.interrupts,
        list_copy: None,
        called: &[],
        called_bytes: &[],
    };
    bench.core.process_list(LIST, 8, true, &mut cx);
    assert_eq!((bench.word(0x101), &bench.interrupts[..]), (0, &[0][..]));
}

#[test]
fn registers_past_the_last_take_nothing() {
    let mut bench = Bench::new();
    bench.run(&[one(0x300, 1), one(0xFFFF, 1)].concat());
    bench.run(&many(0x301, 0xF, &[1, 2, 3], false));
    bench.run(&many(0x301, 0xF, &[1, 2, 3], true));
    assert_eq!(bench.commands(), 0);
    bench.run(&many(0x2FE, 0xF, &[1, 2, 3, 4], true));
    assert_eq!((bench.word(0x2FE), bench.word(0x2FF), bench.commands()), (1, 2, 2));
}

#[test]
fn only_changes_are_dirty() {
    let mut bench = Bench::new();
    bench.core.state.dirty.clear();
    bench.run(&[&one(0x101, 0)[..], &many(0x110, 0xF, &[0; 4], true)].concat());
    assert_eq!(bench.core.state.dirty, DirtyRegs::default());
    assert_eq!(bench.commands(), 5);
    bench.run(&[&[5, header(0x101, 2, 0, false)][..], &many(0x110, 1, &[0x100, 0x100, 1], true)].concat());
    assert!(!bench.core.state.dirty.any(0x101, 1), "the byte that differs is masked");
    assert!(bench.core.state.dirty.any(0x111, 1) && !bench.core.state.dirty.any(0x110, 1));
}

/// Registers whose writes do not draw, jump or end a list.
fn random_burst(random: &mut Random) -> (u32, bool, Vec<u32>, Vec<u32>) {
    let count = 1 + random.next() as usize % 40;
    let mut values: Vec<u32> = (0..count).map(|_| random.next()).collect();
    let ports = [
        (0x1C8, 0x1C5),
        (0x0E8, 0x0E6),
        (0x0B0, 0x0AF),
        (0x291, 0x290),
        (0x2C1, 0x2C0),
        (0x29C, 0x29B),
        (0x2CC, 0x2CB),
        (0x2A6, 0x2A5),
        (0x2D6, 0x2D5),
    ];
    let kind = random.next() as usize % (ports.len() + 4);
    if let Some(&(port, setup)) = ports.get(kind) {
        // Nothing past the end: a burst that does not fit is refused as a whole.
        let first =
            if port == 0x1C8 || port == 0x0B0 { random.next() & 0x17FF & !0x800 } else { random.next() & 0x8000_003F };
        let first = if matches!(port, 0x29C | 0x2CC | 0x2A6 | 0x2D6) { first & 0x3F } else { first };
        return (port + random.next() % 8, false, values, one(setup, first).to_vec());
    }
    loop {
        let register = random.next() % 0x2F0;
        let sequential = kind.is_multiple_of(2);
        let touched = if sequential { register..register + count as u32 } else { register..register + 1 };
        let excluded = [0x10, 0x22E, 0x22F, 0x23C, 0x23D, 0x233, 0x234, 0x235];
        let port = |id: u32| ports.iter().any(|&(port, _)| (port..port + 8).contains(&id));
        if touched.clone().any(|id| excluded.contains(&id) || port(id)) {
            continue;
        }
        if random.next().is_multiple_of(4) {
            values.fill(0);
        }
        return (register, sequential, values, Vec::new());
    }
}

#[test]
fn a_burst_is_as_so_many_single_writes() {
    let mut random = Random(5);
    let (mut bursts, mut singles) = (Bench::new(), Bench::new());
    for _ in 0..3000 {
        let (register, sequential, values, setup) = random_burst(&mut random);
        let mask = if setup.is_empty() { random.next() & 0xF } else { 0xF };
        bursts.run(&[&setup[..], &many(register, mask, &values, sequential)].concat());
        let each = (0..).zip(&values).map(|(i, &value)| (register + if sequential { i } else { 0 }, value));
        let each: Vec<u32> = each.flat_map(|(id, value)| [value, header(id, mask, 0, false)]).collect();
        singles.run(&[&setup[..], &each].concat());

        let (a, b) = (bursts.saved(), singles.saved());
        // Where the lists ended differs.
        assert!(a[..a.len() - 12] == b[..b.len() - 12], "{} words to {register:#X}", values.len());
        assert_eq!(bursts.core.state.luts.dirty, singles.core.state.luts.dirty);
        let hashes = |bench: &mut Bench| {
            let PicaState { vs, gs, .. } = &mut bench.core.state;
            [vs.program_hash(), vs.swizzle_hash(), gs.program_hash(), gs.swizzle_hash()]
        };
        assert_eq!(hashes(&mut bursts), hashes(&mut singles));
    }
}

#[test]
fn tables_fill_from_their_index_on() {
    let mut bench = Bench::new();
    bench.core.state.luts.dirty = 0;
    bench.run(&[&one(0x1C5, 0x3FE)[..], &many(0x1C9, 0xF, &[1, 2, 3], false)].concat());
    let luts = &bench.core.state.luts;
    assert_eq!((luts.lighting[3][254], luts.lighting[3][255], luts.lighting[3][0]), (1, 2, 3));
    assert_eq!((luts.dirty, luts.lighting_writes, bench.word(0x1C5)), (1 << 3, 2, 0x301));
    // The same again is no change. There is no table 25.
    bench.core.state.luts.dirty = 0;
    bench.run(&[&one(0x1C5, 0x3FE)[..], &many(0x1C9, 0xF, &[1, 2, 3], false)].concat());
    bench.run(&[one(0x1C5, 0x1900), one(0x1C8, 9)].concat());
    assert_eq!(bench.core.state.luts.dirty, 0);

    bench.run(&[&one(0x0E6, 0xFFFF)[..], &many(0x0E8, 0xF, &[7, 8], false)].concat());
    assert_eq!((bench.core.state.luts.fog[127], bench.core.state.luts.fog[0], bench.word(0x0E6)), (7, 8, 1));
    for (table, expected) in [(0, 25), (2, 26), (3, 27), (4, 28), (5, 29)] {
        bench.core.state.luts.dirty = 0;
        bench.run(&[one(0x0AF, table << 8 | 0x81), one(0x0B0, 5)].concat());
        assert_eq!(bench.core.state.luts.dirty, 1 << expected);
    }
    assert_eq!((bench.core.state.luts.proctex_noise[1], bench.core.state.luts.proctex_diff[0x81]), (5, 5));
    bench.core.state.luts.dirty = 0;
    bench.run(&[one(0x0AF, 1 << 8), one(0x0B0, 5)].concat());
    assert_eq!((bench.core.state.luts.dirty, bench.word(0x0AF) & 0xFF), (0, 1));
}

#[test]
fn the_vertex_shader_shares_with_unit_3_unless_that_is_on_its_own() {
    let writes = |value: u32| {
        [
            one(0x2C0, 0x8000_0005),
            one(0x2C1, value),
            one(0x2C1, value),
            one(0x2C1, value),
            one(0x2C1, value),
            one(0x2B0, value),
            one(0x2B2, value),
            one(0x2BD, value),
            one(0x2CB, value),
            one(0x2CC, value),
            one(0x2D5, value),
            one(0x2D6, value),
        ]
        .concat()
    };
    let mut bench = Bench::new();
    let seen = |bench: &Bench| {
        let gs = &bench.core.state.gs;
        let at = |words: &[u32]| words.iter().take(8).copied().max().unwrap();
        (
            gs.uniforms.f[5][0].get().to_bits(),
            gs.uniforms.b[0],
            gs.uniforms.i[1][0],
            bench.word(0x28D) & 0xFFFF,
            at(&gs.program[..]),
            at(&gs.swizzles[..]),
        )
    };
    bench.run(&writes(1));
    let shared = seen(&bench);
    assert_eq!((shared.1, shared.2, shared.3, shared.4, shared.5), (1, 1, 1, 1, 1));
    for setting in [one(0x244, 1), one(0x229, 2)] {
        bench.run(&[one(0x244, 0), one(0x229, 0), setting].concat());
        bench.run(&writes(3));
        assert_eq!(seen(&bench), shared);
        assert_eq!(bench.core.state.vs.program[3], 3);
    }
    // The other way round there is nothing to share.
    bench.run(&[one(0x244, 0), one(0x229, 0), one(0x29B, 100), one(0x29C, 9)].concat());
    assert_eq!((bench.core.state.gs.program[100], bench.core.state.vs.program[100]), (9, 0));
}

#[test]
fn programs_that_do_not_fit_are_refused() {
    let mut bench = Bench::new();
    bench.run(&[&one(0x2CB, 510)[..], &many(0x2CC, 0xF, &[1, 2, 3], false)].concat());
    // The first word goes on its own, and the two after it do not fit.
    assert_eq!((bench.word(0x2CB), bench.core.state.vs.program[510], bench.core.state.vs.program[511]), (511, 1, 0));
    bench.run(&[one(0x2CC, 2), one(0x2CC, 3)].concat());
    assert_eq!((bench.word(0x2CB), bench.core.state.vs.program[511]), (512, 2));
    bench.run(&[one(0x29B, 4095), one(0x29C, 1), one(0x29C, 2), one(0x2A5, u32::MAX), one(0x2A6, 2)].concat());
    assert_eq!((bench.word(0x29B), bench.core.state.gs.program[4095]), (4096, 1));
}

fn jump(channel: u32, addr: PAddr, words: usize) -> Vec<u32> {
    assert!(words.is_multiple_of(2));
    [one(0x238 + channel, words as u32 / 2), one(0x23A + channel, addr.0 / 8), one(0x23C + channel, 1)].concat()
}
const SECOND: PAddr = PAddr(0x2010_0000);
const THIRD: PAddr = PAddr(0x2020_0000);

#[test]
fn lists_go_on_where_they_jump_to() {
    let mut bench = Bench::new();
    let third = [one(0x102, 3), irq_end()].concat();
    let second = [&one(0x101, 2)[..], &jump(1, THIRD, third.len()), &one(0x101, 9)].concat();
    bench.put(THIRD, &third);
    bench.put(SECOND, &second);
    bench.run(&[&jump(0, SECOND, second.len())[..], &one(0x101, 9)].concat());
    assert_eq!((bench.word(0x101), bench.word(0x102), bench.interrupts.len()), (2, 3, 1));
    assert_eq!(bench.core.command_site(), u64::from(THIRD.0) << 32 | 4);

    // What the command that jumps has left of parameters comes from the new list.
    bench.put(SECOND, &[0x11, 0x22, 0x33, header(0x103, 0xF, 0, false)]);
    let mut list = jump(1, SECOND, 4);
    let last = list.len() - 1;
    list[last] = header(0x23D, 0xF, 2, true);
    bench.put(LIST, &list);
    bench.process(list.len() as u32 * 4, None);
    assert_eq!((bench.word(0x23E), bench.word(0x23F), bench.word(0x103)), (0x11, 0x22, 0x33));
}

#[test]
fn a_called_list_is_read_from_the_copy_of_the_guard() {
    let mut bench = Bench::new();
    let guard = &bench.memory.guard;
    guard.track_references(true);
    // The last command has a parameter behind the end of the list, where there is no copy.
    let end = SECOND.offset(0x1000 - 8);
    bench.put(end, &[1, header(0x101, 0xF, 1, true), 2]);
    let arm = |serial: u64, done: u64| {
        guard.arm(&ArmRequest {
            serial,
            for_list: true,
            for_transfer: false,
            queued_before: serial - 1,
            done,
            source: None,
            written: &[],
            narrow: false,
        })
    };
    // Read by a list that is not done when the game writes there: copied for the next one.
    guard.note_gpu_read(end, 8, GpuUse::CalledList);
    arm(2, 0);
    guard.want_volatile(end, 8);
    let snapshot = arm(3, 2).snapshot;
    assert!(snapshot.is_some());
    guard.use_snapshot(snapshot);
    bench.put(end, &[7, header(0x101, 0xF, 0, false)]);
    bench.run(&jump(0, end, 2));
    assert_eq!((bench.word(0x101), bench.word(0x102)), (1, 2));
}

#[test]
fn a_jump_to_nothing_ends_the_list() {
    for (addr, words) in [(PAddr(0x3000_0000), 8), (SECOND, 0), (PAddr(0x2FFF_FFF0), 8)] {
        let mut bench = Bench::new();
        let mut list = jump(0, addr, words);
        let last = list.len() - 1;
        // Parameters that are left are zeroes.
        list[last] = header(0x23C, 0xF, 3, true);
        list.extend([1, 1, 1, 0]);
        list.extend(one(0x101, 5));
        bench.run(&[&one(0x23F, 5)[..], &list].concat());
        assert_eq!((bench.word(0x101), bench.word(0x23F)), (0, 0));
    }
    let mut bench = Bench::new();
    let mut cx = ListContext {
        rasterizer: &mut bench.rasterizer,
        judge: &mut bench.judge,
        interrupts: &mut bench.interrupts,
        list_copy: None,
        called: &[],
        called_bytes: &[],
    };
    bench.core.process_list(PAddr(0x10), 64, false, &mut cx);
}

#[test]
fn lists_run_as_they_were_at_hand_over() {
    // Each calls the next. One is called twice, one command reaches past the end of its list, and one writes its trigger
    // several times over.
    let random = &mut Random(9);
    let mut from_copies = 0;
    for _ in 0..200 {
        let (mut live, mut handed) = (Bench::new(), Bench::new());
        let places: Vec<PAddr> = (0..6).map(|n| PAddr(SECOND.0 + n * 0x1000)).collect();
        let mut next: Option<(PAddr, usize)> = None;
        for (n, &place) in places.iter().enumerate() {
            let mut list = Vec::new();
            for _ in 0..random.next() % 4 {
                let count = 1 + random.next() as usize % 9;
                let values: Vec<u32> = (0..count).map(|_| random.next()).collect();
                list.extend(many(0x80 + random.next() % 0x20, 0xF, &values, random.next() & 1 != 0));
            }
            match next {
                Some((addr, words)) => {
                    // Registers one after the other go on from the second channel, or there would be another jump.
                    let sequential = random.next() & 1 != 0;
                    let mut jump = jump(random.next() & 1 | u32::from(sequential), addr, words);
                    let last = jump.len() - 1;
                    if random.next() & 1 != 0 {
                        let extra = random.next() as usize % 40;
                        jump[last] = header(jump[last] & 0xFFFF, 0xF, extra, sequential);
                        // To itself again: only once, or it would run in circles.
                        if extra > 1 && jump[last] >> 31 == 0 {
                            jump[last] = header(jump[last] & 0xFFFF, 0xF, 1, false);
                        }
                    }
                    list.extend(jump);
                }
                None => list.extend(irq_end()),
            }
            let place = if n == places.len() - 1 { LIST } else { place };
            for bench in [&live, &handed] {
                bench.put(place, &list);
            }
            next = Some((place, list.len()));
        }
        let len = next.unwrap().1 as u32 * 4;
        let mut list = vec![0; (len + LIST_SLACK) as usize];
        handed.memory.phys(LIST, len).unwrap().copy_to(0, &mut list[..len as usize]);

        let mut taken = Taken::default();
        let mut state = handed.core.scan_state();
        assert!(take_called_lists(&handed.memory, &list, len, &mut state, false, &mut taken));
        // The game writes its next lists there.
        handed.put(LIST, &[0xFFFF_FFFF; 0x100]);
        places.iter().for_each(|&place| handed.put(place, &[0xFFFF_FFFF; 0x100]));

        live.process(len, None);
        handed.process(len, Some((&list, &taken)));
        assert_eq!(live.saved(), handed.saved());
        assert_eq!(live.interrupts, handed.interrupts);
        // The walk leaves the registers as the decoder does.
        assert_eq!(
            (state.regs, state.framebuffer),
            (handed.core.scan_state().regs, handed.core.scan_state().framebuffer)
        );
        let figures = handed.core.take_called_list_figures();
        assert_eq!((figures.past_the_copies, figures.another_list), (0, 0));
        assert_eq!(figures.rewritten, figures.from_copy);
        from_copies += figures.from_copy;
        assert_eq!(live.core.take_called_list_figures(), CalledListFigures::default());
    }
    assert!(from_copies > 500, "{from_copies}");
}

/// Position with x, three vertices of it to a triangle.
fn immediate(xs: impl IntoIterator<Item = f32>) -> Vec<u32> {
    xs.into_iter().flat_map(|x| many(0x233, 0xF, &attribute([x, 0.0, 0.0, 1.0]), true)).collect()
}

#[test]
fn vertices_come_one_attribute_at_a_time() {
    for (topology, expected) in [
        (TriangleTopology::LIST, vec![vec![0.0, 1.0, 2.0], vec![3.0, 4.0, 5.0]]),
        (
            TriangleTopology::STRIP,
            vec![vec![0.0, 1.0, 2.0], vec![2.0, 1.0, 3.0], vec![2.0, 3.0, 4.0], vec![4.0, 3.0, 5.0]],
        ),
        (
            TriangleTopology::FAN,
            vec![vec![0.0, 1.0, 2.0], vec![0.0, 2.0, 3.0], vec![0.0, 3.0, 4.0], vec![0.0, 4.0, 5.0]],
        ),
    ] {
        let mut bench = Bench::new();
        bench.run(&pass_through());
        bench.run(&[one(id::TRIANGLE_TOPOLOGY, topology.0 << 8), one(0x242, 0), one(0x232, 15)].concat());
        bench.run(&immediate((0..6).map(|x| x as f32)));
        let drawn: Vec<Vec<f32>> = bench.rasterizer.triangles.iter().map(|(all, ..)| positions(all)).collect();
        let sorted = |mut all: Vec<Vec<f32>>| {
            all.iter_mut().for_each(|triangle| triangle.sort_by(f32::total_cmp));
            all
        };
        assert_eq!(sorted(drawn), sorted(expected));
        assert_eq!(bench.judge.asked, [true; 6]);
        assert_eq!(IMMEDIATE.get(), Some(3));
    }
}

#[test]
fn default_attributes_count_up_to_immediate_mode() {
    let mut bench = Bench::new();
    bench.run(&pass_through());
    // Two attributes to a vertex.
    bench.run(&[one(id::TRIANGLE_TOPOLOGY, 0), one(0x242, 1), one(0x232, 14)].concat());
    bench.run(&immediate([9.0, 1.0, -1.0, 2.0, -1.0, 3.0]));
    assert_eq!(bench.core.state.default_attributes[14][0].get(), 9.0);
    assert_eq!((bench.word(0x232), bench.rasterizer.triangles.len()), (15, 0));
    bench.run(&immediate([-1.0]));
    assert_eq!(positions(&bench.rasterizer.triangles[0].0), [1.0, 2.0, 3.0]);
    // An index that does not exist takes nothing, however much comes.
    bench.run(&[&one(0x232, 16)[..], &immediate([1.0; 5]), &one(0x232, 0), &immediate([4.0])].concat());
    assert_eq!(bench.core.state.default_attributes[0][0].get(), 4.0);
}

#[test]
fn draws_that_follow_each_other_go_out_together() {
    let mut bench = Bench::new();
    bench.core.processor.hardware_shaders = false;
    bench.run(&vertex_array(&bench, 12));
    // Registers of the vertex pipeline do not come between, nor one that stays as it is.
    bench.run(&[&draw(0, 3)[..], &one(0x100, 0), &one(0x2B1, 5), &draw(3, 6)].concat());
    assert_eq!(bench.rasterizer.triangles.len(), 1);
    assert_eq!(positions(&bench.rasterizer.triangles[0].0), Vec::from_iter((0..9).map(|x| x as f32)));

    bench.rasterizer.triangles.clear();
    bench.run(&[&draw(0, 3)[..], &one(0x100, 7), &draw(3, 3), &many(0x0FF, 0xF, &[0, 8], true), &draw(6, 3)].concat());
    let drawn: Vec<_> = bench.rasterizer.triangles.iter().map(|(all, _, reg)| (positions(all)[0], *reg)).collect();
    assert_eq!(drawn, [(0.0, 0), (3.0, 7), (6.0, 8)]);

    bench.rasterizer.triangles.clear();
    (0..2).for_each(|_| bench.run(&draw(0, 3).repeat(130)));
    assert_eq!(bench.rasterizer.triangles.iter().map(|(all, ..)| all.len()).collect::<Vec<_>>(), [384, 6, 384, 6]);
}

#[test]
fn a_draw_the_rasterizer_is_told_about_is_on_its_own() {
    let mut bench = Bench::new();
    bench.core.processor.hardware_shaders = false;
    bench.run(&vertex_array(&bench, 12));
    let told = |bench: &mut Bench, answers: Answers| {
        ANSWERS.set(Some(answers));
        bench.rasterizer.triangles.clear();
        // The first two draws get the answers as well, so all are on their own or none is.
        bench.run(&[draw(0, 3), draw(3, 3)].concat());
        bench.rasterizer.triangles.iter().map(|(_, hints, _)| *hints).collect::<Vec<_>>()
    };
    let none = DrawHints::default();
    let covers = Answers { covers: true, covers_exactly: true, ..Answers::default() };
    assert_eq!(told(&mut bench, covers), [none]);
    let both = Answers { colour: true, depth: true, ..covers };
    let hints = DrawHints { overwrites_colour: true, overwrites_depth: true, ..none };
    assert_eq!(told(&mut bench, both), [hints; 2]);
    // Not to the edges: only the depth is new, if the rasterizer wants to know.
    let inside = Answers { covers_exactly: false, ..both };
    assert_eq!(told(&mut bench, inside), [none]);
    bench.rasterizer.wants_depth_resets = true;
    assert_eq!(told(&mut bench, inside), [DrawHints { resets_depth: true, ..none }; 2]);
    let values = Answers { depth: false, depth_values: true, ..both };
    let hints = DrawHints { overwrites_colour: true, resets_depth: true, ..none };
    assert_eq!(told(&mut bench, values), [hints; 2]);
    // Of what is only for draws the host shades nothing arrives.
    let own = DrawHints { own_pixel_units: 2, texel_step_units: 1, native_blur_target: true, ..none };
    let answers = Answers { hints: own, ..Answers::default() };
    assert_eq!(told(&mut bench, answers), [DrawHints { own_pixel_units: 2, ..none }; 2]);
}

#[test]
fn the_host_shades_what_it_can() {
    let mut bench = Bench::new();
    bench.run(&vertex_array(&bench, 12));
    let found =
        DrawHints { texel_step_units: 1, vertex_depth: Some(0.5), subpixel_cull_mask: 3, ..DrawHints::default() };
    ANSWERS.set(Some(Answers { hints: found, ..Answers::default() }));
    bench.rasterizer.accelerates = true;
    bench.run(&draw(0, 3));
    assert_eq!((&bench.rasterizer.accelerated[..], bench.rasterizer.triangles.len()), (&[(false, found)][..], 0));
    assert_eq!(SETUP.get(), DrawSetup { assembler_empty: true, accelerated: true, ..DrawSetup::default() });
    // The rasterizer does not have it.
    bench.rasterizer.accelerates = false;
    bench.run(&draw(3, 3));
    assert_eq!(positions(&bench.rasterizer.triangles[0].0), [3.0, 4.0, 5.0]);

    // Vertices that are left over stay in the assembler, and the next draw goes on from them.
    bench.rasterizer.accelerates = true;
    bench.rasterizer.triangles.clear();
    bench.run(&[draw(0, 4), draw(4, 3)].concat());
    assert_eq!(bench.rasterizer.accelerated.len(), 2);
    assert!(!SETUP.get().assembler_empty);
    assert_eq!(positions(&bench.rasterizer.triangles[0].0), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    bench.run(&[&one(id::RESTART_PRIMITIVE, 1)[..], &draw(0, 3)].concat());
    assert_eq!(bench.rasterizer.accelerated.len(), 3);
    // A strip of any length.
    bench.run(&[&one(id::TRIANGLE_TOPOLOGY, 1 << 8)[..], &draw(0, 4)].concat());
    assert_eq!(bench.rasterizer.accelerated.len(), 4);

    bench.judge.leaves_out = true;
    bench.run(&draw(0, 4));
    assert_eq!(bench.rasterizer.accelerated.len(), 4);
}

#[test]
fn indices_name_the_vertices() {
    let mut bench = Bench::new();
    bench.core.processor.hardware_shaders = false;
    bench.run(&vertex_array(&bench, 200));
    let random = &mut Random(3);
    let indices: Vec<u16> = (0..600).map(|n| if n < 300 { n % 200 } else { (random.next() % 80) as u16 }).collect();
    let indexed = |count: usize, format: IndexFormat| {
        [one(0x227, 0x10_0000 | format.0 << 31), one(0x228, count as u32), one(id::TRIGGER_DRAW_INDEXED, 1)].concat()
    };
    let expected: Vec<f32> = indices.iter().map(|&index| index.into()).collect();
    bench.put(VERTICES.offset(0x10_0000), bytemuck::cast_slice(&indices));
    bench.run(&indexed(600, IndexFormat::SHORT));
    let bytes: Vec<u8> = indices.iter().map(|&index| index as u8).collect();
    bench.put(VERTICES.offset(0x10_0000), bytemuck::cast_slice(&bytes));
    bench.run(&indexed(300, IndexFormat::BYTE));
    let drawn: Vec<_> = bench.rasterizer.triangles.iter().map(|(all, ..)| positions(all)).collect();
    assert_eq!(drawn, [&expected[..], &expected[..300]]);
}

#[test]
fn a_geometry_shader_makes_a_triangle_of_each_point() {
    let mut bench = Bench::new();
    bench.run(&vertex_array(&bench, 12));
    let set_emit = |vertex: u32, last: bool| 0x2B << 26 | vertex << 24 | u32::from(last) * (3 << 22);
    let emit = 0x2A << 26;
    // Outputs have two banks that swap at each vertex, so the second has what the vertex before the first left. The last
    // has the triangle turned round, so that one comes first.
    let program = [0x13 << 26, set_emit(0, false), emit, set_emit(1, false), emit, set_emit(2, true), emit, 0x22 << 26];
    let setup = [
        &one(0x29B, 0)[..],
        &many(0x29C, 0xF, &program, false),
        &one(0x2A5, 0),
        &one(0x2A6, 0x1B << 5 | 0xF),
        &one(0x289, 0x0800_0000),
        &one(0x28A, 0),
        &one(0x28B, 0x7654_3210),
        &one(0x28D, 1),
        &one(0x229, 2),
        &one(0x252, 0),
        &one(id::TRIANGLE_TOPOLOGY, 3 << 8),
    ];
    bench.run(&[&setup.concat()[..], &draw(4, 2)].concat());
    // Never by the host.
    assert!(bench.rasterizer.accelerated.is_empty());
    assert_eq!(positions(&bench.rasterizer.triangles[0].0), [0.0, 4.0, 4.0, 4.0, 5.0, 5.0]);
    assert_eq!(bench.core.state.gs.uniforms.b[15], 1);
}

#[test]
fn draws_without_their_data_are_left_out() {
    let mut bench = Bench::new();
    bench.core.processor.hardware_shaders = false;
    bench.run(&vertex_array(&bench, 12));
    // An address that is not in memory, a semantic and an entry point that do not exist, a geometry shader that is not
    // set up, and more vertices than there is memory.
    for (setting, back) in [
        (one(0x200, 0), one(0x200, VERTICES.0 / 8)),
        (one(0x050, 0x18), one(0x050, 0x0302_0100)),
        (one(0x2BA, 0x1000), one(0x2BA, 0)),
        (one(0x229, 2), one(0x229, 0)),
        (one(0x229, 1), one(0x229, 0)),
    ] {
        bench.run(&[&setting[..], &draw(0, 3), &back].concat());
        assert!(bench.rasterizer.triangles.is_empty(), "{setting:x?}");
    }
    bench.run(&draw(0, u32::MAX));
    assert!(bench.rasterizer.triangles.is_empty());
    // The rasterizer hears of those that it might wait for. Nobody is asked about a shader that cannot run.
    assert_eq!((bench.rasterizer.without, bench.judge.asked.len()), (5, 5));
    bench.run(&draw(0, 3));
    assert_eq!(bench.rasterizer.triangles.len(), 1);
}

#[test]
fn time_goes_by_triangles_and_commands() {
    let mut delay = DelayGenerator::default();
    delay.add_commands(10);
    assert_eq!(delay.take(), 224);
    assert_eq!(delay.take(), 0);
    for (count, topology, triangles) in [
        (9, TriangleTopology::LIST, 3),
        (9, TriangleTopology::STRIP, 7),
        (9, TriangleTopology::FAN, 7),
        (1, TriangleTopology::FAN, 1),
        (9, TriangleTopology::SHADER, 3),
    ] {
        delay.add_vertices(count, topology);
        // 400 ns, of which a culled third takes a fifth.
        let expected = 288.0 * triangles as f64;
        assert!((delay.take() as f64 - expected).abs() <= 1.0);
    }
}

#[test]
fn a_state_comes_back() {
    let mut bench = Bench::new();
    bench.run(&vertex_array(&bench, 12));
    // Half of an attribute, a vertex in the assembler, a table.
    bench.run(&[one(0x242, 1), one(0x232, 15)].concat());
    bench.run(&[&immediate([1.0, 2.0, 3.0])[..], &one(0x233, 77), &one(0x0E8, 5), &one(0x2B0, 0xFF)].concat());
    let saved = bench.saved();
    let mut other = Bench::new();
    other.core.state.dirty.clear();
    other.core.state.luts.dirty = 0;
    let mut reader = StateReader::new(&saved, StateMode::RunAhead);
    other.core.load(&mut reader).unwrap();
    assert_eq!(reader.remaining(), 0);
    assert!(other.saved() == saved);
    let state = &other.core.state;
    assert_eq!((state.dirty, state.luts.dirty), (DirtyRegs::ALL, (1 << 30) - 1));
    assert!(state.vs.uniforms_dirty && state.vs.cached_shader.is_none());
    assert_eq!(other.core.processor.immediate.attribute, 1);
    assert!(other.core.load(&mut StateReader::new(&saved[..saved.len() - 1], StateMode::RunAhead)).is_err());
}

#[test]
fn the_first_target_is_guessed() {
    let bench = Bench::new();
    let guess = |list: &[u32]| {
        bench.put(LIST, list);
        bench.core.guess_render_target(LIST, list.len() as u32 * 4)
    };
    let target = [one(0x043, 0x45_0000), one(0x11D, 0x300_0000)].concat();
    assert_eq!(guess(&target), None);
    assert_eq!(guess(&[&target[..], &draw(0, 3)].concat()), Some((0x45_0000, PAddr(0x1800_0000))));
    // Anything it does not say is as the registers have it.
    assert_eq!(guess(&[&draw(0, 3)[..], &one(0x043, 0x45_0000)].concat()), Some((0x45_0000, PAddr(0))));
    let far = [&[0; 0x202][..], &target, &draw(0, 3)].concat();
    assert_eq!(guess(&far), None);
}

#[test]
fn few_registers_stand_for_a_draw() {
    let mut regs = RegsInternal::zeroed();
    let ranges = |regs: &RegsInternal, clears: bool, vectors: bool| {
        let mut ids = Vec::new();
        for_state_registers(
            regs,
            clears,
            vectors,
            0b10,
            |_| UsedOfLight { vector: true, spot: true, distance: false },
            |first, last| ids.extend(first..last),
        );
        ids
    };
    regs.lighting.set_disable(true);
    let plain = ranges(&regs, false, true);
    assert!([0x40, 0x100, 0x116, 0x1C6, 0x200, 0x2B0, 0x2B2].iter().all(|id| plain.contains(id)));
    assert!(![0x050, 0x081, 0x0E1, 0x140, 0x22E, 0x280, 0x2B1].iter().any(|id| plain.contains(id)));
    assert!(!ranges(&regs, true, true).iter().any(|&id| id >= 0x1C7));
    regs.lighting.set_disable(false);
    regs.texturing.set_fog_mode(crate::regs::FogMode::FOG);
    let lit = ranges(&regs, false, true);
    assert!([0x0E1, 0x140, 0x144, 0x146, 0x149, 0x1C0].iter().all(|id| lit.contains(id)));
    assert!(![0x14A, 0x150, 0x0E6].iter().any(|id| lit.contains(id)));
    assert!(!ranges(&regs, false, false).iter().any(|id| [0x144, 0x146].contains(id)));
}

#[test]
fn what_a_draw_may_overwrite() {
    use crate::regs::{BlendFactor, CompareFunc, DepthFormat, LogicOp, ScissorMode, StencilAction};
    let mut clear = RegsInternal::zeroed();
    clear.pipeline.set_num_vertices(4);
    clear.framebuffer.framebuffer_mut().set_allow_color_write(0xF);
    clear.framebuffer.framebuffer_mut().set_allow_depth_stencil_write(3);
    clear.framebuffer.framebuffer_mut().set_depth_format(DepthFormat::D24);
    let merger = clear.framebuffer.output_merger_mut();
    merger.set_red_enable(true);
    merger.set_green_enable(true);
    merger.set_blue_enable(true);
    merger.set_alpha_enable(true);
    merger.set_depth_write_enable(true);
    merger.set_logic_op(LogicOp::COPY);
    let with = |change: &dyn Fn(&mut RegsInternal)| {
        let mut regs = clear;
        change(&mut regs);
        let Overwrites { colour, depth, depth_values } = may_overwrite(&regs);
        (colour, depth, depth_values)
    };
    assert_eq!(with(&|_| {}), (true, true, true));
    assert_eq!(with(&|r| r.pipeline.set_num_vertices(1025)), (false, false, false));
    assert_eq!(with(&|r| r.framebuffer.output_merger_mut().set_green_enable(false)), (false, true, true));
    assert_eq!(with(&|r| r.framebuffer.output_merger_mut().set_logic_op(LogicOp::AND)), (false, true, true));
    assert_eq!(with(&|r| r.framebuffer.output_merger_mut().set_depth_test_enable(true)), (false, false, false));
    let blend = |r: &mut RegsInternal, dest: BlendFactor| {
        let merger = r.framebuffer.output_merger_mut();
        merger.set_alphablend_enable(true);
        merger.alpha_blending_mut().set_factor_source_rgb(BlendFactor::ONE);
        merger.alpha_blending_mut().set_factor_source_a(BlendFactor::ONE);
        merger.alpha_blending_mut().set_factor_dest_a(dest);
    };
    assert_eq!(with(&|r| blend(r, BlendFactor::ZERO)), (true, true, true));
    assert_eq!(with(&|r| blend(r, BlendFactor::ONE)), (false, true, true));
    // A stencil that stays keeps the buffer from being all new.
    let stencil = |r: &mut RegsInternal, action: StencilAction| {
        r.framebuffer.framebuffer_mut().set_depth_format(DepthFormat::D24S8);
        let stencil = r.framebuffer.output_merger_mut().stencil_test_mut();
        stencil.set_enable(true);
        stencil.set_func(CompareFunc::ALWAYS);
        stencil.set_write_mask(0xFF);
        stencil.set_action_depth_pass(action);
    };
    assert_eq!(with(&|r| r.framebuffer.framebuffer_mut().set_depth_format(DepthFormat::D24S8)), (true, false, true));
    assert_eq!(with(&|r| stencil(r, StencilAction::KEEP)), (true, false, true));
    assert_eq!(with(&|r| stencil(r, StencilAction::ZERO)), (true, true, true));
    let scissor = |r: &mut RegsInternal, x2: u32| {
        r.rasterizer.set_viewport_size_x(raw(120.0));
        r.rasterizer.set_viewport_size_y(raw(100.0));
        let scissor = r.rasterizer.scissor_test_mut();
        scissor.set_mode(ScissorMode::INCLUDE);
        scissor.set_x2(x2);
        scissor.set_y2(199);
    };
    assert_eq!(with(&|r| scissor(r, 239)), (true, true, true));
    assert_eq!(with(&|r| scissor(r, 238)), (false, false, false));
}

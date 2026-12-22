// SPDX-License-Identifier: GPL-3.0-or-later
//! The constants with "C++" in the name come from `rasterizer_accelerated.cpp` itself, compiled and fed with the same
//! random registers.

use super::*;

/// SplitMix64, high half dropped.
pub(crate) struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
    fn chance(&mut self, one_in: u32) -> bool {
        self.next().is_multiple_of(one_in)
    }
}
/// FNV over words. All NaNs count as the same.
pub(crate) struct Hash(pub u64);
impl Hash {
    pub fn new() -> Self {
        Self(0xCBF2_9CE4_8422_2325)
    }
    pub fn word(&mut self, value: u32) {
        let value = if value & 0x7FFF_FFFF > 0x7F80_0000 { 0x7FC0_0000 } else { value };
        self.0 = (self.0 ^ value as u64).wrapping_mul(0x100_0000_01B3);
    }
    fn all<T: Pod>(&mut self, values: &[T]) {
        bytemuck::cast_slice::<T, u32>(values).iter().for_each(|&value| self.word(value));
    }
}

#[test]
fn uniforms_and_shaping_hash_match_the_original() {
    const CPP_UNIFORMS: u64 = 0xF6F7_A1B5_F70F_E2AC;
    const CPP_SHAPING: u64 = 0x60BF_DA38_B1EA_8CA5;
    let (mut uniforms, mut shaping) = (Hash::new(), Hash::new());
    let (mut regs, mut dirty) = (RegsInternal::default(), DirtyRegs::default());
    let mut wide = WideScales::default();
    let mut sync = UniformSync::new();
    for step in 0..2000 {
        let mut random = Random(step);
        for _ in 0..random.next() % 60 {
            let id = random.next() % 0x300;
            let value = random.next();
            regs.words_mut()[id as usize] = if random.chance(4) { 0 } else { value };
            dirty.set(id);
        }
        if random.chance(4) {
            wide.x = (random.next() % 8) as f32 / 4.0;
            wide.flat = (random.next() % 8) as f32 / 4.0;
        }
        wide.snap_flat = !random.chance(2);
        if random.chance(8) {
            sync.vs.wide[3] = (random.next() % 3) as f32;
        }
        sync.shaping.fold(&regs, &dirty);
        shaping.all(&[sync.shaping.hash]);
        sync.sync_registers(&regs, &mut dirty, &wide, 0);
        assert_eq!(dirty, DirtyRegs::default());
        shaping.all(&[sync.shaping.hash]);
        uniforms.all(&[sync.vs]);
        uniforms.all(&[sync.fs]);
        uniforms.word(std::mem::take(&mut sync.vs_dirty).into());
        uniforms.word(std::mem::take(&mut sync.fs_dirty).into());
    }
    assert_eq!((uniforms.0, shaping.0), (CPP_UNIFORMS, CPP_SHAPING));
}
#[test]
fn triangles_match_the_original() {
    const CPP: u64 = 0x1A76_AF64_DCC7_7BA5;
    let mut random = Random(1);
    let triangles: Vec<OutputVertex> = (0..6000)
        .map(|_| bytemuck::cast(std::array::from_fn::<f32, 24, _>(|_| (random.next() % 201) as f32 - 100.0)))
        .collect();
    let mut batch = Vec::new();
    add_triangles(&mut batch, &triangles);
    assert_eq!(batch.len(), triangles.len());
    let mut hash = Hash::new();
    hash.all(&batch);
    assert_eq!(hash.0, CPP);
}
#[test]
fn hardware_vertex_is_packed_by_location() {
    let sizes = HardwareVertex::ATTRIBUTE_SIZES.map(|floats| floats as usize * 4);
    assert_eq!(sizes.iter().sum::<usize>(), size_of::<HardwareVertex>());
    use std::mem::offset_of;
    let offsets = [
        offset_of!(HardwareVertex, position),
        offset_of!(HardwareVertex, colour),
        offset_of!(HardwareVertex, tex_coord0),
        offset_of!(HardwareVertex, tex_coord1),
        offset_of!(HardwareVertex, tex_coord2),
        offset_of!(HardwareVertex, tex_coord0_w),
        offset_of!(HardwareVertex, normquat),
        offset_of!(HardwareVertex, view),
    ];
    for location in 0..8 {
        assert_eq!(offsets[location], sizes[..location].iter().sum::<usize>());
    }
}
#[test]
fn opposite_quaternions_are_flipped() {
    let vertex = |quaternion: [f32; 4]| {
        let mut vertex = OutputVertex::default();
        vertex.quaternion = quaternion.map(F24::new);
        vertex
    };
    let mut batch = Vec::new();
    add_triangles(&mut batch, &[vertex([0., 0., 0., 1.]), vertex([0., 1., 0., -1.]), vertex([1., 0., 0., 0.])]);
    // The third is at a right angle to the first: not opposite.
    assert_eq!(
        batch.iter().map(|v| v.normquat).collect::<Vec<_>>(),
        [[0., 0., 0., 1.], [0., -1., 0., 1.], [1., 0., 0., 0.]]
    );
}

#[test]
fn vertex_arrays_match_the_original() {
    const CPP: u64 = 0xF722_498F_4483_3897;
    let memory = GuestMemory::new(false).unwrap();
    let mut random = Random(2);
    let data: Vec<u8> = (0..0x10000).map(|_| random.next() as u8).collect();
    assert!(memory.write_phys(PAddr(0x2000_0000), &data));
    let mut hash = Hash::new();
    let mut regs = PipelineRegs::default();
    for i in 0..4000 {
        regs.0.fill_with(|| random.next());
        let base = if random.chance(8) { 0xFFF_FFFF } else { 0x200_0000 };
        regs.vertex_attributes_mut().set_base_address(base);
        regs.index_array_mut().set_offset(random.next() % 0x8000);
        regs.set_num_vertices(random.next() % if i % 2 != 0 { 0x3000 } else { 40 });
        let alignment = 1 << (random.next() % 4);
        let indexed = !random.chance(3);
        let mut flushed = None;
        let info = analyze_vertex_array(&memory, &regs, indexed, alignment, |addr, len| flushed = Some((addr, len)));
        // Written back before it is read, but only if it is memory.
        assert_eq!(flushed, (indexed && base == 0x200_0000).then(|| index_range(&regs)));
        let info = info.unwrap_or_default();
        [info.min, info.max, info.input_size].into_iter().for_each(|value| hash.word(value));

        if indexed && base == 0x200_0000 {
            let (start, step) =
                (index_range(&regs).0.0 as usize - 0x2000_0000, 1 + regs.index_array().format().0 as usize);
            let index = |at: usize| (0..step).map(|n| u32::from(data[start + at * step + n]) << (n * 8)).sum::<u32>();
            let indices = || (0..regs.num_vertices() as usize).map(index);
            if let (Some(min), Some(max)) = (indices().min(), indices().max()) {
                assert_eq!((info.min, info.max), (min, max));
            }
        }
    }
    assert_eq!(hash.0, CPP);
}
#[test]
fn vertex_arrays_that_are_nothing() {
    let memory = GuestMemory::new(false).unwrap();
    let mut regs = PipelineRegs::default();
    regs.set_num_vertices(1);
    // The first vertex, without arrays. Any other one counts, as in the C++.
    assert_eq!(vertex_array_info(&memory, &regs, false), None);
    regs.set_vertex_offset(1);
    assert_eq!(vertex_array_info(&memory, &regs, false), Some(VertexArrayInfo { min: 1, max: 1, input_size: 0 }));
    // Far more indices than memory: the size of 16-bit ones would wrap around to 2.
    regs.vertex_attributes_mut().set_base_address(0x200_0000);
    regs.index_array_mut().set_format(IndexFormat::SHORT);
    regs.set_num_vertices(0x8000_0001);
    assert_eq!(vertex_array_info(&memory, &regs, true), None);
}

#[test]
fn shaping_registers() {
    let changes = |id: u32| {
        let mut regs = RegsInternal::default();
        let mut dirty = DirtyRegs::default();
        let mut shaping = ShapingHash { hash: 0, values: Box::new([0; RegsInternal::COUNT]) };
        regs.words_mut()[id as usize] = 1;
        dirty.set(id);
        shaping.fold(&regs, &dirty);
        let changed = shaping.hash != 0;
        // Back to what it was gives the old hash.
        regs.words_mut()[id as usize] = 0;
        shaping.fold(&regs, &dirty);
        assert_eq!(shaping.hash, 0);
        changed
    };
    let left_out: Vec<u32> = (0..RegsInternal::COUNT as u32).filter(|&id| !changes(id)).collect();
    assert_eq!(left_out.len(), 242);
    // The edges of what lights leave out: type, spot and shadow settings of a light shape a draw.
    for light in 0..8 {
        let left_out: Vec<u32> =
            left_out.iter().map(|id| id.wrapping_sub(0x140 + light * 16)).filter(|&id| id < 16).collect();
        assert_eq!(left_out, [0, 1, 2, 3, 4, 5, 6, 7, 10, 11]);
    }
    for id in [0x041, 0x080, 0x0C3, 0x100, 0x1C6, 0x229, 0x25E, 0x2BA, 0x2BD] {
        assert_eq!(left_out.contains(&id), id == 0x1C6, "{id:#x}");
    }
}

#[test]
fn directional_lights_are_normalised() {
    let mut sync = UniformSync::new();
    let mut regs = RegsInternal::default();
    let [half_3, half_4] = [0x4200, 0x4400];
    for light in &mut regs.lighting.light_mut()[..2] {
        light.set_x(half_3);
        light.set_y(half_4);
    }
    regs.lighting.light_mut()[1].config_mut().set_directional(true);
    regs.lighting.light_mut()[2].config_mut().set_directional(true);
    sync.sync_registers(&regs, &mut DirtyRegs::ALL.clone(), &WideScales::default(), 1);
    assert_eq!(sync.fs.lights[0].position, [3.0, 4.0, 0.0, 0.0]);
    assert_eq!(sync.fs.lights[1].position, [3.0 / 5.0, 4.0 / 5.0, 0.0, 5.0]);
    assert_eq!(sync.fs.lights[2].position, [0.0; 4]);
}
#[test]
fn free_camera() {
    let mut sync = UniformSync::new();
    assert_eq!(bytemuck::cast::<_, [f32; 16]>(sync.vs.free_camera).iter().sum::<f32>(), 4.0);
    assert_eq!(sync.vs.free_camera_skip_2d, 1);
    sync.vs_dirty = false;
    sync.set_free_camera(&std::array::from_fn(|n| n as f32), false);
    assert_eq!(sync.vs.free_camera[1], [4.0, 5.0, 6.0, 7.0]);
    assert!(sync.vs_dirty && sync.vs.free_camera_skip_2d == 0);
}

#[test]
fn morton_is_a_bijection() {
    let mut seen = [false; 64];
    for (x, y) in (0..8).flat_map(|y| (0..8).map(move |x| (x, y))) {
        let bits = (0..3).fold(0, |all, bit| all | (x >> bit & 1) << (bit * 2) | (y >> bit & 1) << (bit * 2 + 1));
        assert_eq!(morton(x + 24, y + 8), bits);
        assert!(!std::mem::replace(&mut seen[bits as usize], true));
    }
    assert_eq!([morton_offset(9, 3, 4), morton_offset(0, 9, 3)], [(11 + 64) * 4, 2 * 3]);
}

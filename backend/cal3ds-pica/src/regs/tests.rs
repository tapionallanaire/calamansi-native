// SPDX-License-Identifier: GPL-3.0-or-later
//! Compares the registers with the C++.

use super::*;
use std::collections::BTreeMap;

/// Sets one bit after the other. The accessor must see the bits of its field, in order, and no others.
fn check_layout<T: Pod + Default>(name: &str, get: fn(&T) -> u32, word: usize, pos: u32, len: u32, signed: bool) {
    let mut regs = T::default();
    for w in 0..size_of::<T>() / 4 {
        for bit in 0..32u32 {
            bytemuck::cast_slice_mut::<T, u32>(std::slice::from_mut(&mut regs))[w] = 1 << bit;
            let expected = match bit.wrapping_sub(pos) {
                n if w != word || n >= len => 0,
                n if signed && n == len - 1 => u32::MAX << n,
                n => 1 << n,
            };
            assert_eq!(get(&regs), expected, "{name} with bit {bit} of word {w:#x}");
        }
        bytemuck::cast_slice_mut::<T, u32>(std::slice::from_mut(&mut regs))[w] = 0;
    }
}
macro_rules! signed {
    () => {
        false
    };
    (signed) => {
        true
    };
}
macro_rules! layout_test {
    ($test:ident, $ty:ident: $($field:ident $([$i:literal])? $(($($_0:tt)*))? $(.$part:ident ($($_1:tt)*) $([$n:literal])?)*
        => $word:literal, $pos:literal, $len:literal $(, $signed:ident)?;)*) => {
        #[test]
        fn $test() {
            $(check_layout::<$ty>(
                stringify!($field $([$i])? $(.$part $([$n])?)*),
                |regs| Field::pack(regs.$field $([$i])? $(($($_0)*))? $(.$part() $([$n])?)*),
                $word, $pos, $len, signed!($($signed)?),
            );)*
        }
    };
}
mod layout;

/// SplitMix64, high half dropped.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
}
/// FNV hash per group of functions.
#[derive(Default)]
struct Hashes(BTreeMap<&'static str, u64>);
impl Hashes {
    fn add(&mut self, group: &'static str, value: u32) {
        let hash = self.0.entry(group).or_insert(0xCBF2_9CE4_8422_2325);
        *hash = (*hash ^ value as u64).wrapping_mul(0x100_0000_01B3);
    }
}
fn dirty_checks(dirty: &DirtyRegs) -> [bool; 9] {
    [
        dirty.clipping(),
        dirty.depth(),
        dirty.fog_color(),
        dirty.tex_units(),
        dirty.proctex(),
        dirty.tex_env(),
        dirty.lighting_ambient(),
        dirty.blend(),
        dirty.shadow(),
    ]
}

fn hash_internal(h: &mut Hashes, r: &RegsInternal) {
    r.rasterizer.clip_coefficients().into_iter().for_each(|value| h.add("clip", value.get().to_bits()));
    let view = r.rasterizer.viewport_rect();
    [view.left, view.top, view.right, view.bottom].into_iter().for_each(|edge| h.add("viewport", edge as u32));

    CubeFace::ALL.into_iter().for_each(|face| h.add("cube", r.texturing.cube_physical_address(face).0));
    for texture in r.texturing.textures() {
        h.add("textures", texture.enabled as u32);
        h.add("textures", texture.config.physical_address().0);
        h.add("textures", texture.format.0);
        if texture.format.0 < 12 {
            h.add("nibbles", texture.format.nibbles_per_pixel());
        }
    }
    for stage in r.texturing.tev_stages() {
        [stage.const_color(), stage.color_multiplier(), stage.alpha_multiplier()]
            .into_iter()
            .for_each(|value| h.add("tev", value));
    }
    for stage in 0..6 {
        let input = r.texturing.tev_combiner_buffer_input();
        h.add("combiner", input.stage_updates_color(stage) as u32);
        h.add("combiner", input.stage_updates_alpha(stage) as u32);
    }

    let target = r.framebuffer.framebuffer();
    h.add("target", target.color_buffer_physical_address().0);
    h.add("target", target.depth_buffer_physical_address().0);
    h.add("target", target.width());
    h.add("target", target.height());
    h.add("target", target.is_flipped() as u32);
    h.add("target", r.framebuffer.is_shadow_rendering() as u32);
    h.add("target", r.framebuffer.has_stencil() as u32);
    if target.color_format().0 < 5 {
        h.add("target", target.color_format().bytes_per_pixel());
    }
    if target.depth_format().0 != 1 {
        h.add("target", target.depth_format().bytes_per_pixel());
        h.add("target", target.depth_format().depth_bits());
    }

    let lighting = &r.lighting;
    for light in 0..8 {
        h.add("lights", lighting.is_dist_atten_disabled(light) as u32);
        h.add("lights", lighting.is_spot_atten_disabled(light) as u32);
        h.add("lights", lighting.is_shadow_disabled(light) as u32);
        h.add("lights", lighting.light_enable().num(light));
        lighting.light()[light as usize]
            .diffuse()
            .to_rgb()
            .into_iter()
            .for_each(|value| h.add("lights", value.to_bits()));
    }
    h.add("scale", lighting.lut_scale().d0().factor().to_bits());
    for sampler in [0, 1, 3, 4, 5, 6, 8] {
        h.add("samplers", lighting.config0().config().supports(LightingSampler(sampler)) as u32);
    }

    let attributes = r.pipeline.vertex_attributes();
    h.add("attributes", attributes.physical_base_address().0);
    h.add("attributes", attributes.num_total_attributes());
    for n in 0..12 {
        h.add("attributes", attributes.format(n).0);
        h.add("attributes", attributes.num_elements(n));
        h.add("attributes", attributes.element_size(n));
        h.add("attributes", attributes.stride(n));
        h.add("attributes", attributes.format(n).bytes());
        (0..12).for_each(|c| h.add("attributes", attributes.attribute_loaders()[n].component(c)));
    }
    (0..16).for_each(|n| h.add("attributes", attributes.is_default_attribute(n) as u32));
    for channel in 0..2 {
        h.add("command_buffer", r.pipeline.command_buffer().size(channel));
        h.add("command_buffer", r.pipeline.command_buffer().physical_address(channel).0);
    }
    for unit in [&r.gs, &r.vs] {
        (0..4).flat_map(|n| unit.int_uniform(n)).for_each(|value| h.add("shader", value as u32));
        (0..16).for_each(|n| h.add("shader", unit.register_for_attribute(n) as u32));
        h.add("shader", unit.uniform_setup().is_float32() as u32);
    }
}
fn hash_external(h: &mut Hashes, r: &Regs) {
    let fill = &r.fill[0];
    h.add("external", fill.start_address().0);
    h.add("external", fill.end_address().0);
    h.add("external", fill.is_vram() as u32);
    let transfer = &r.transfer;
    h.add("external", transfer.physical_input_address().0);
    h.add("external", transfer.physical_output_address().0);
    h.add("external", transfer.is_input_vram() as u32);
    h.add("external", transfer.is_output_vram() as u32);
    if transfer.input_format().0 < 5 {
        h.add("external", transfer.input_format().bytes_per_pixel());
    }
    (fill.debug_name() + &transfer.debug_name()).bytes().for_each(|byte| h.add("external", byte as u32));
}
fn hash_queues(h: &mut Hashes, random: &mut Random) {
    let mut dirty = DirtyRegs::default();
    for i in 0..4 {
        let first = random.next() % 0x300;
        let count = random.next() % if i == 0 { 200 } else { 20 };
        dirty.set_range(first, count.min(0x300 - first));
        dirty.set(random.next() % 0x300);
    }
    dirty.0.iter().flat_map(|&word| [word as u32, (word >> 32) as u32]).for_each(|half| h.add("dirty", half));
    for _ in 0..2 {
        dirty_checks(&dirty).into_iter().for_each(|check| h.add("dirty", check as u32));
        (0..8).for_each(|light| h.add("dirty", dirty.light(light) as u32));
        dirty.clear();
        dirty.set(random.next() % 0x300);
    }
    for float32 in [false, true] {
        let mut queue = PackedAttribute::default();
        while !queue.push(random.next(), float32) {}
        queue.take(float32).into_iter().for_each(|value| h.add("packed", value.get().to_bits()));
        assert_eq!(queue.index, 0);
    }
}

/// The same registers went through the functions of the C++ headers, and gave these hashes.
#[test]
fn functions_match_the_original() {
    let mut h = Hashes::default();
    for seed in 0..256 {
        let mut random = Random(seed);
        let mut regs = RegsInternal::default();
        regs.words_mut().fill_with(|| random.next());
        // Keeps the viewport in the range of an int, which the C++ needs.
        for size in [0x41, 0x43] {
            regs.words_mut()[size] = regs.words()[size] & 0x87_FFFF | 0x40_0000;
        }
        hash_internal(&mut h, &regs);
        let mut random = Random(seed);
        let mut regs = Regs::default();
        regs.words_mut().fill_with(|| random.next());
        hash_external(&mut h, &regs);
        hash_queues(&mut h, &mut random);
    }
    for register in 0..0x300 {
        let mut dirty = DirtyRegs::default();
        dirty.set(register);
        let checks = dirty_checks(&dirty).into_iter().chain((0..8).map(|light| dirty.light(light)));
        h.add("dirty_checks", checks.fold(0, |bits, check| bits << 1 | check as u32));
    }
    // 0x030 has no name in the C++, by mistake.
    for register in (0..=0x2DD).filter(|&register| register != 0x30) {
        name(register).bytes().chain([0]).for_each(|byte| h.add("names", byte as u32));
    }
    let original = [
        ("clip", 0xABEC_1776_0FAA_5625),
        ("viewport", 0x60E5_0AA2_D8CA_156E),
        ("cube", 0xE821_5096_C7DD_D515),
        ("textures", 0x72AD_4962_D7EE_41BC),
        ("nibbles", 0x68A3_C870_8AB8_9B59),
        ("tev", 0xFC09_847C_94EF_2975),
        ("combiner", 0x1381_013C_ABBE_EE8D),
        ("target", 0xE5F2_33FF_048E_2C4D),
        ("lights", 0x52D0_8275_4920_255D),
        ("scale", 0x71AF_2970_71EB_B725),
        ("samplers", 0xD459_216A_454D_45FF),
        ("attributes", 0x2068_C276_774C_5D31),
        ("command_buffer", 0xA45C_9320_948C_4A65),
        ("shader", 0x487F_ADA0_D866_EEED),
        ("external", 0xFB85_8575_070A_3BBD),
        ("dirty", 0x063F_2B39_927C_5FF1),
        ("packed", 0xD643_3D78_D18D_ED9D),
        ("dirty_checks", 0x88ED_9D6E_5ED1_7735),
        ("names", 0xDF8C_0199_6D0F_C211),
    ];
    for (group, hash) in original {
        assert_eq!(h.0[group], hash, "{group}");
    }
}

#[test]
fn setters_keep_the_other_bits() {
    let mut regs = RegsInternal::default();
    regs.words_mut().fill(u32::MAX);
    regs.rasterizer.viewport_corner_mut().set_y(-3);
    assert_eq!(regs.words()[0x68], 0xFFFD_FFFF);
    assert_eq!((regs.rasterizer.viewport_corner().x(), regs.rasterizer.viewport_corner().y()), (-1, -3));
    regs.framebuffer.output_merger_mut().alpha_test_mut().set_func(CompareFunc::NOT_EQUAL);
    assert_eq!(regs.words()[id::ALPHA_TEST as usize], 0xFFFF_FFBF);
    regs.texturing.set_fog_lut_offset(0x1_0000);
    assert_eq!(regs.words()[id::FOG_LUT_OFFSET as usize], 0xFFFF_0000, "the index wraps in its field");
    regs.pipeline.command_buffer_mut().set_size(1, 0x100);
    regs.pipeline.command_buffer_mut().set_physical_address(1, PAddr(0x2000_0100));
    assert_eq!(regs.words()[0x239], 0xFFF0_0020);
    assert_eq!(regs.words()[0x23B], 0xF400_0020);
    regs.pipeline.vertex_attributes_mut().set_format(9, VertexAttributeFormat::SHORT, 3);
    assert_eq!(regs.words()[0x202], 0xFFFF_FFAF);
    regs.pipeline.vertex_attributes_mut().attribute_loaders_mut()[1].set_component(8, 2);
    assert_eq!(regs.words()[0x208], 0xFFFF_FFF2);
    regs.lighting.light_enable_mut().set_num(7, 1);
    assert_eq!(regs.words()[0x1D9], 0x9FFF_FFFF);
}

#[test]
fn unknown_values_survive() {
    let mut regs = RegsInternal::default();
    regs.framebuffer.framebuffer_mut().set_color_format(ColorFormat(7));
    assert_eq!(regs.framebuffer.framebuffer().color_format(), ColorFormat(7));
    assert_eq!(format!("{:?} {:?}", ColorFormat(7), ColorFormat::RGB565), "ColorFormat(7) RGB565");
    assert_eq!(ColorFormat(7).bytes_per_pixel(), 0);
}

#[test]
fn register_numbers_have_the_right_names() {
    let same = |number: u32, end: &str| assert_eq!(name(number), format!("GPUREG_{end}"));
    same(id::IRQ_COMPARE, "IRQ_CMP");
    same(id::IRQ_REQUEST, "FINALIZE");
    same(id::IRQ_MASK, "IRQ_MASK");
    same(id::IRQ_AUTOSTOP, "IRQ_AUTOSTOP");
    same(id::VIEWPORT_SIZE_X, "VIEWPORT_WIDTH");
    same(id::VIEWPORT_SIZE_Y, "VIEWPORT_HEIGHT");
    same(id::CLIP_ENABLE, "FRAGOP_CLIP");
    same(id::VIEWPORT_DEPTH_RANGE, "DEPTHMAP_SCALE");
    same(id::VIEWPORT_DEPTH_NEAR_PLANE, "DEPTHMAP_OFFSET");
    for unit in 0..3 {
        same(id::TEXTURES[unit], &format!("TEXUNIT{unit}_BORDER_COLOR"));
        same(id::TEXTURE_FORMATS[unit], &format!("TEXUNIT{unit}_TYPE"));
    }
    same(id::TEXTURE_SHADOW, "TEXUNIT0_SHADOW");
    same(id::PROCTEX, "TEXUNIT3_PROCTEX0");
    same(id::PROCTEX_LUT_CONFIG, "PROCTEX_LUT");
    same(id::PROCTEX_LUT_DATA, "PROCTEX_LUT_DATA0");
    for stage in 0..6 {
        same(id::TEV_STAGES[stage], &format!("TEXENV{stage}_SOURCE"));
        same(id::TEV_STAGES[stage] + 3, &format!("TEXENV{stage}_COLOR"));
    }
    same(id::FOG_COLOR, "FOG_COLOR");
    same(id::FOG_LUT_OFFSET, "FOG_LUT_INDEX");
    same(id::FOG_LUT_DATA, "FOG_LUT_DATA0");
    same(id::TEV_COMBINER_BUFFER_COLOR, "TEXENV_BUFFER_COLOR");
    same(id::BLEND_CONST, "BLEND_COLOR");
    same(id::ALPHA_TEST, "FRAGOP_ALPHA_TEST");
    same(id::DEPTH_FORMAT, "DEPTHBUFFER_FORMAT");
    same(id::COLOR_FORMAT, "COLORBUFFER_FORMAT");
    same(id::DEPTH_BUFFER_ADDRESS, "DEPTHBUFFER_LOC");
    same(id::COLOR_BUFFER_ADDRESS, "COLORBUFFER_LOC");
    same(id::FRAGMENT_SHADOW, "FRAGOP_SHADOW");
    same(id::GLOBAL_AMBIENT, "LIGHTING_AMBIENT");
    same(id::LIGHTING_LUT_CONFIG, "LIGHTING_LUT_INDEX");
    same(id::LIGHTING_DISABLE, "LIGHTING_ENABLE1");
    same(id::LIGHTING_LUT_DATA, "LIGHTING_LUT_DATA0");
    same(id::VERTEX_BASE_ADDRESS, "ATTRIBBUFFERS_LOC");
    same(id::ATTRIBUTE_LOADERS, "ATTRIBBUFFER0_OFFSET");
    same(id::INDEX_ARRAY, "INDEXBUFFER_CONFIG");
    same(id::TRIGGER_DRAW, "DRAWARRAYS");
    same(id::TRIGGER_DRAW_INDEXED, "DRAWELEMENTS");
    same(id::DEFAULT_ATTRIBUTE_INDEX, "FIXEDATTRIB_INDEX");
    same(id::DEFAULT_ATTRIBUTE_VALUE, "FIXEDATTRIB_DATA0");
    for channel in 0..2 {
        same(id::COMMAND_BUFFER_SIZE[channel], &format!("CMDBUF_SIZE{channel}"));
        same(id::COMMAND_BUFFER_ADDR[channel], &format!("CMDBUF_ADDR{channel}"));
        same(id::COMMAND_BUFFER_TRIGGER[channel], &format!("CMDBUF_JUMP{channel}"));
    }
    same(id::GPU_MODE, "START_DRAW_FUNC0");
    same(id::TRIANGLE_TOPOLOGY, "PRIMITIVE_CONFIG");
    same(id::RESTART_PRIMITIVE, "RESTART_PRIMITIVE");
    for (unit, first) in [("GSH", base::GS), ("VSH", base::VS)] {
        same(first + shader_id::BOOL_UNIFORMS, &format!("{unit}_BOOLUNIFORM"));
        same(first + shader_id::INT_UNIFORMS, &format!("{unit}_INTUNIFORM_I0"));
        same(first + shader_id::OUTPUT_MASK, &format!("{unit}_OUTMAP_MASK"));
        same(first + shader_id::UNIFORM_SETUP, &format!("{unit}_FLOATUNIFORM_INDEX"));
        same(first + shader_id::UNIFORM_VALUE, &format!("{unit}_FLOATUNIFORM_DATA0"));
        same(first + shader_id::PROGRAM, &format!("{unit}_CODETRANSFER_INDEX"));
        same(first + shader_id::PROGRAM_WORD, &format!("{unit}_CODETRANSFER_DATA0"));
        same(first + shader_id::SWIZZLE_PATTERNS, &format!("{unit}_OPDESCS_INDEX"));
        same(first + shader_id::SWIZZLE_WORD, &format!("{unit}_OPDESCS_DATA0"));
    }
    assert!(names::NAMES.is_sorted_by_key(|row| row.0));
    assert_eq!((name(0x2DE), name(0xFFFF)), ("", ""));

    let mut regs = Regs::default();
    regs.fill.iter_mut().for_each(|fill| fill.set_trigger(true));
    regs.transfer.set_trigger(true);
    regs.internal.words_mut()[0] = 1;
    let at = [external_id::FILL_TRIGGER[0], external_id::FILL_TRIGGER[1], external_id::TRANSFER_TRIGGER];
    let set = (0..Regs::COUNT as u32).filter(|&n| regs.words()[n as usize] != 0);
    assert!(set.eq(at.into_iter().chain([external_id::INTERNAL])));
}

#[test]
fn a_queue_can_change_its_format_half_way() {
    let mut queue = PackedAttribute::default();
    assert!(!queue.push(1, true) && !queue.push(2, true) && !queue.push(3, true));
    assert!(queue.push(4, false), "a fourth word completes both formats");
    queue.reset();
    assert!(!queue.push(5, false));
    assert_eq!((queue.index, queue.words[0]), (1, 5));
}

#[test]
fn only_outputs_in_use_need_a_valid_semantic() {
    let valid = |total: u32, last: u32| {
        let mut regs = RasterizerRegs::default();
        // The bits between the semantics do not count.
        regs.vs_output_attributes_mut().fill(VsOutputAttributes([0xFFF7_E0FF]));
        regs.vs_output_attributes_mut()[6].set_raw(last << 24);
        regs.set_vs_output_total(total);
        std::panic::catch_unwind(|| regs.validate_semantics()).is_ok()
    };
    assert!(valid(7, 23) && valid(7, 31));
    assert!(!valid(7, 24) && !valid(7, 30));
    assert!(valid(6, 24), "the seventh output is not in use");
}

#[test]
fn memory_is_vram_outside_of_the_first_fcram() {
    let fill = |address: u32| {
        let mut fill = MemoryFillConfig::default();
        fill.set_address_start(address / 8);
        fill.is_vram()
    };
    assert_eq!([0x1FFF_FFF8, 0x2000_0000, 0x27FF_FFF8, 0x2800_0000].map(fill), [true, false, false, true]);
    assert_eq!(ColorFill([0x0133_2211]).to_rgb(), [0x11, 0x22, 0x33]);
}

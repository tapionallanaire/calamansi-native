// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! PICA enums to Vulkan ones (`pica_to_vk`), and which Vulkan format stands for which one of the console.

use ash::vk;
use cal3ds_video::custom_textures::CustomFormat;
use cal3ds_video::surface::PixelFormat;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub transfer: bool,
    pub blit: bool,
    pub attachment: bool,
    pub storage: bool,
    /// Pixels are converted on the CPU at upload and download.
    pub needs_conversion: bool,
    /// Vertex data has another number of components.
    pub needs_emulation: bool,
    pub usage: vk::ImageUsageFlags,
    pub aspect: vk::ImageAspectFlags,
    pub native: vk::Format,
}

// Arguments are the values of the registers. A value that the register's field cannot hold panics.
pub fn filter(filter: u32) -> vk::Filter {
    match filter {
        0 => vk::Filter::NEAREST,
        1 => vk::Filter::LINEAR,
        _ => {
            log::error!(target: "Render.Vulkan", "Unknown texture filtering mode {filter}");
            vk::Filter::LINEAR
        }
    }
}
pub fn mipmap_mode(filter: u32) -> vk::SamplerMipmapMode {
    match filter {
        0 => vk::SamplerMipmapMode::NEAREST,
        1 => vk::SamplerMipmapMode::LINEAR,
        _ => {
            log::error!(target: "Render.Vulkan", "Unknown texture mipmap filtering mode {filter}");
            vk::SamplerMipmapMode::LINEAR
        }
    }
}
pub fn wrap(mode: u32) -> vk::SamplerAddressMode {
    use vk::SamplerAddressMode as Mode;
    const TABLE: [Mode; 8] = [
        Mode::CLAMP_TO_EDGE,
        Mode::CLAMP_TO_BORDER,
        Mode::REPEAT,
        Mode::MIRRORED_REPEAT,
        // ClampToEdge2 and ClampToBorder2 repeat at negative coordinates, which Vulkan cannot do.
        Mode::CLAMP_TO_EDGE,
        Mode::CLAMP_TO_BORDER,
        Mode::REPEAT,
        Mode::REPEAT,
    ];
    TABLE[mode as usize]
}
pub fn blend_equation(equation: u32) -> vk::BlendOp {
    use vk::BlendOp as Op;
    const TABLE: [Op; 5] = [Op::ADD, Op::SUBTRACT, Op::REVERSE_SUBTRACT, Op::MIN, Op::MAX];
    TABLE.get(equation as usize).copied().unwrap_or_else(|| {
        log::error!(target: "Render.Vulkan", "Unknown blend equation {equation}");
        // Tested on the console, not a stub.
        Op::ADD
    })
}
pub fn blend_factor(factor: u32) -> vk::BlendFactor {
    use vk::BlendFactor as Factor;
    const TABLE: [Factor; 15] = [
        Factor::ZERO,
        Factor::ONE,
        Factor::SRC_COLOR,
        Factor::ONE_MINUS_SRC_COLOR,
        Factor::DST_COLOR,
        Factor::ONE_MINUS_DST_COLOR,
        Factor::SRC_ALPHA,
        Factor::ONE_MINUS_SRC_ALPHA,
        Factor::DST_ALPHA,
        Factor::ONE_MINUS_DST_ALPHA,
        Factor::CONSTANT_COLOR,
        Factor::ONE_MINUS_CONSTANT_COLOR,
        Factor::CONSTANT_ALPHA,
        Factor::ONE_MINUS_CONSTANT_ALPHA,
        Factor::SRC_ALPHA_SATURATE,
    ];
    TABLE.get(factor as usize).copied().unwrap_or_else(|| {
        log::error!(target: "Render.Vulkan", "Unknown blend factor {factor}");
        Factor::ONE
    })
}
pub fn logic_op(op: u32) -> vk::LogicOp {
    use vk::LogicOp as Op;
    const TABLE: [Op; 16] = [
        Op::CLEAR,
        Op::AND,
        Op::AND_REVERSE,
        Op::COPY,
        Op::SET,
        Op::COPY_INVERTED,
        Op::NO_OP,
        Op::INVERT,
        Op::NAND,
        Op::OR,
        Op::NOR,
        Op::XOR,
        Op::EQUIVALENT,
        Op::AND_INVERTED,
        Op::OR_REVERSE,
        Op::OR_INVERTED,
    ];
    TABLE[op as usize]
}
pub fn compare(func: u32) -> vk::CompareOp {
    use vk::CompareOp as Op;
    const TABLE: [Op; 8] = [
        Op::NEVER,
        Op::ALWAYS,
        Op::EQUAL,
        Op::NOT_EQUAL,
        Op::LESS,
        Op::LESS_OR_EQUAL,
        Op::GREATER,
        Op::GREATER_OR_EQUAL,
    ];
    TABLE[func as usize]
}
pub fn stencil_op(action: u32) -> vk::StencilOp {
    use vk::StencilOp as Op;
    const TABLE: [Op; 8] = [
        Op::KEEP,
        Op::ZERO,
        Op::REPLACE,
        Op::INCREMENT_AND_CLAMP,
        Op::DECREMENT_AND_CLAMP,
        Op::INVERT,
        Op::INCREMENT_AND_WRAP,
        Op::DECREMENT_AND_WRAP,
    ];
    TABLE[action as usize]
}
pub fn topology(topology: u32) -> vk::PrimitiveTopology {
    use vk::PrimitiveTopology as Topology;
    // The last one is for geometry shaders of the console, which put out lists.
    [Topology::TRIANGLE_LIST, Topology::TRIANGLE_STRIP, Topology::TRIANGLE_FAN, Topology::TRIANGLE_LIST]
        [topology as usize]
}
/// `flip` if the viewport is upside down, which turns the winding around.
pub fn cull(mode: u32, flip: bool) -> (vk::CullModeFlags, vk::FrontFace) {
    let culled = if flip { vk::CullModeFlags::FRONT } else { vk::CullModeFlags::BACK };
    match mode {
        0 | 3 => (vk::CullModeFlags::NONE, vk::FrontFace::COUNTER_CLOCKWISE),
        1 => (culled, vk::FrontFace::COUNTER_CLOCKWISE),
        2 => (culled, vk::FrontFace::CLOCKWISE),
        _ => panic!("unknown cull mode {mode}"),
    }
}
/// Bits 0 to 3 are red, green, blue and alpha in both.
pub fn color_mask(mask: u32) -> vk::ColorComponentFlags {
    vk::ColorComponentFlags::from_raw(mask & 0xF)
}
/// A colour register, red in the lowest byte.
pub fn color_rgba8(color: u32) -> [f32; 4] {
    color.to_le_bytes().map(|part| f32::from(part) / 255.0)
}

/// What the device makes of the formats of the console, of texture packs and of vertex attributes.
#[derive(Debug)]
pub(crate) struct FormatTables {
    /// By [`PixelFormat`]. 15 is not a format.
    pub pixel: [Format; 18],
    /// By [`CustomFormat`].
    pub custom: [Format; 8],
    /// By PICA type times 4, plus components minus 1.
    pub vertex: [Format; 16],
    pub etc: Option<Format>,
}
impl FormatTables {
    /// `properties` asks the device. `etc2` is its feature `textureCompressionETC2`.
    pub fn new(properties: impl Fn(vk::Format) -> vk::FormatProperties, etc2: bool) -> Self {
        let mut pixel = [Format::default(); 18];
        for (format, native) in PIXEL_FORMATS {
            pixel[format as usize] = pixel_format(format, native, &properties);
        }
        let mut custom = [Format::default(); 8];
        for (format, native) in CUSTOM_FORMATS {
            custom[format as usize] = custom_format(native, &properties);
        }
        custom[CustomFormat::Rgba8 as usize] = pixel[PixelFormat::Rgba8 as usize];
        let vertex = std::array::from_fn(|index| vertex_format(index, &properties));
        Self { pixel, custom, vertex, etc: etc_format(&properties).filter(|_| etc2) }
    }
}

/// Textures of the console that Vulkan has no format for are decoded into RGBA8.
const PIXEL_FORMATS: [(PixelFormat, vk::Format); 17] = [
    (PixelFormat::Rgba8, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::Rgb8, vk::Format::B8G8R8_UNORM),
    (PixelFormat::Rgb5A1, vk::Format::R5G5B5A1_UNORM_PACK16),
    (PixelFormat::Rgb565, vk::Format::R5G6B5_UNORM_PACK16),
    (PixelFormat::Rgba4, vk::Format::R4G4B4A4_UNORM_PACK16),
    (PixelFormat::Ia8, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::Rg8, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::I8, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::A8, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::Ia4, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::I4, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::A4, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::Etc1, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::Etc1A4, vk::Format::R8G8B8A8_UNORM),
    (PixelFormat::D16, vk::Format::D16_UNORM),
    (PixelFormat::D24, vk::Format::X8_D24_UNORM_PACK32),
    (PixelFormat::D24S8, vk::Format::D24_UNORM_S8_UINT),
];
const CUSTOM_FORMATS: [(CustomFormat, vk::Format); 7] = [
    (CustomFormat::Bc1, vk::Format::BC1_RGBA_UNORM_BLOCK),
    (CustomFormat::Bc3, vk::Format::BC3_UNORM_BLOCK),
    (CustomFormat::Bc5, vk::Format::BC5_UNORM_BLOCK),
    (CustomFormat::Bc7, vk::Format::BC7_UNORM_BLOCK),
    (CustomFormat::Astc4, vk::Format::ASTC_4X4_UNORM_BLOCK),
    (CustomFormat::Astc6, vk::Format::ASTC_6X6_UNORM_BLOCK),
    // Files called "astc8" have blocks of 8x6 pixels.
    (CustomFormat::Astc8, vk::Format::ASTC_8X6_UNORM_BLOCK),
];
const VERTEX_SCALED: [vk::Format; 16] = [
    vk::Format::R8_SSCALED,
    vk::Format::R8G8_SSCALED,
    vk::Format::R8G8B8_SSCALED,
    vk::Format::R8G8B8A8_SSCALED,
    vk::Format::R8_USCALED,
    vk::Format::R8G8_USCALED,
    vk::Format::R8G8B8_USCALED,
    vk::Format::R8G8B8A8_USCALED,
    vk::Format::R16_SSCALED,
    vk::Format::R16G16_SSCALED,
    vk::Format::R16G16B16_SSCALED,
    vk::Format::R16G16B16A16_SSCALED,
    vk::Format::R32_SFLOAT,
    vk::Format::R32G32_SFLOAT,
    vk::Format::R32G32B32_SFLOAT,
    vk::Format::R32G32B32A32_SFLOAT,
];
const VERTEX_INT: [vk::Format; 16] = [
    vk::Format::R8_SINT,
    vk::Format::R8G8_SINT,
    vk::Format::R8G8B8_SINT,
    vk::Format::R8G8B8A8_SINT,
    vk::Format::R8_UINT,
    vk::Format::R8G8_UINT,
    vk::Format::R8G8B8_UINT,
    vk::Format::R8G8B8A8_UINT,
    vk::Format::R16_SINT,
    vk::Format::R16G16_SINT,
    vk::Format::R16G16B16_SINT,
    vk::Format::R16G16B16A16_SINT,
    vk::Format::R32_SFLOAT,
    vk::Format::R32G32_SFLOAT,
    vk::Format::R32G32B32_SFLOAT,
    vk::Format::R32G32B32A32_SFLOAT,
];

const COPIED: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::SAMPLED.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw()
        | vk::ImageUsageFlags::TRANSFER_SRC.as_raw(),
);

fn pixel_format(
    format: PixelFormat,
    native: vk::Format,
    properties: &impl Fn(vk::Format) -> vk::FormatProperties,
) -> Format {
    let traits = traits(format, native, properties(native).optimal_tiling_features);
    let depth = traits.aspect.contains(vk::ImageAspectFlags::DEPTH);
    if traits.transfer && traits.attachment && (traits.blit || depth) {
        return traits;
    }
    // Always RGBA8 or D32(S8), for convenience.
    let fallback = match format {
        PixelFormat::D24S8 => vk::Format::D32_SFLOAT_S8_UINT,
        _ if depth => vk::Format::D32_SFLOAT,
        _ => vk::Format::R8G8B8A8_UNORM,
    };
    log::warn!(target: "Render.Vulkan", "Format {native:?} unsupported, falling back unconditionally to {fallback:?}");
    // The image does not hold what the console has, so it is always converted.
    Format { needs_conversion: true, ..self::traits(format, fallback, properties(fallback).optimal_tiling_features) }
}

fn traits(format: PixelFormat, native: vk::Format, features: vk::FormatFeatureFlags) -> Format {
    use vk::FormatFeatureFlags as Feature;
    let aspect = match format {
        PixelFormat::D16 | PixelFormat::D24 => vk::ImageAspectFlags::DEPTH,
        PixelFormat::D24S8 => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        _ => vk::ImageAspectFlags::COLOR,
    };
    let depth = aspect.contains(vk::ImageAspectFlags::DEPTH);
    // The others are only ever textures.
    let is_target = depth || format as u32 <= PixelFormat::Rgba4 as u32;

    let transfer = features.contains(Feature::SAMPLED_IMAGE);
    let blit = features.contains(Feature::BLIT_SRC | Feature::BLIT_DST);
    let wanted = if depth { Feature::DEPTH_STENCIL_ATTACHMENT } else { Feature::COLOR_ATTACHMENT_BLEND };
    let attachment = features.contains(wanted) && format != PixelFormat::Rgb8;

    let mut usage = vk::ImageUsageFlags::empty();
    if blit || transfer {
        usage |= COPIED;
    }
    if attachment && is_target {
        usage |=
            if depth { vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT } else { vk::ImageUsageFlags::COLOR_ATTACHMENT };
    }
    // Storage usage is not among them: only a shadow map and the output of a conversion done in a compute
    // shader need it, and an image with it gets no framebuffer compression on some GPUs. Surfaces add it
    // when they need it.
    Format {
        transfer,
        blit,
        attachment,
        storage: features.contains(Feature::STORAGE_IMAGE),
        // RGBA8 has its bytes the other way around, D24S8 has the stencil at the other end.
        needs_conversion: matches!(format, PixelFormat::Rgba8 | PixelFormat::D24S8),
        needs_emulation: false,
        usage,
        aspect,
        native,
    }
}

fn custom_format(native: vk::Format, properties: &impl Fn(vk::Format) -> vk::FormatProperties) -> Format {
    // Compressed formats are no destination of a blit in general, so only sampling is asked for.
    let transfer = properties(native).optimal_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
    Format {
        transfer,
        usage: if transfer { COPIED } else { vk::ImageUsageFlags::empty() },
        aspect: vk::ImageAspectFlags::COLOR,
        native,
        ..Default::default()
    }
}

/// ETC1 is a part of ETC2: an image of the guest's blocks, sampled as they are, copied, and the source of a
/// blit that decodes them into one of pixels (a cube's face).
fn etc_format(properties: &impl Fn(vk::Format) -> vk::FormatProperties) -> Option<Format> {
    use vk::FormatFeatureFlags as Feature;
    let native = vk::Format::ETC2_R8G8B8_UNORM_BLOCK;
    let needed = Feature::SAMPLED_IMAGE
        | Feature::SAMPLED_IMAGE_FILTER_LINEAR
        | Feature::BLIT_SRC
        | Feature::TRANSFER_SRC
        | Feature::TRANSFER_DST;
    properties(native).optimal_tiling_features.contains(needed).then(|| Format {
        transfer: true,
        usage: COPIED,
        aspect: vk::ImageAspectFlags::COLOR,
        native,
        ..Default::default()
    })
}

/// Values of the console arrive in the shader as floats of the same value. If the device has no such format,
/// they arrive as integers and the shader converts them, and three components may have to be read as four.
fn vertex_format(index: usize, properties: &impl Fn(vk::Format) -> vk::FormatProperties) -> Format {
    let usable = |format| properties(format).buffer_features.contains(vk::FormatFeatureFlags::VERTEX_BUFFER);
    let (scaled, int) = (VERTEX_SCALED[index], VERTEX_INT[index]);
    if usable(scaled) {
        return Format { native: scaled, ..Default::default() };
    }
    if usable(int) {
        return Format { needs_conversion: true, native: int, ..Default::default() };
    }
    assert!(index % 4 == 2, "vertex attributes can only be emulated if they have 3 components, not {int:?}");
    Format {
        needs_conversion: !usable(VERTEX_SCALED[index + 1]),
        needs_emulation: true,
        native: int,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vk::FormatFeatureFlags as Feature;

    fn everything(_: vk::Format) -> vk::FormatProperties {
        let all = Feature::from_raw(!0);
        vk::FormatProperties { linear_tiling_features: all, optimal_tiling_features: all, buffer_features: all }
    }
    fn all_but(missing: &[vk::Format]) -> impl Fn(vk::Format) -> vk::FormatProperties {
        move |format| if missing.contains(&format) { Default::default() } else { everything(format) }
    }
    const TARGET: vk::ImageUsageFlags =
        vk::ImageUsageFlags::from_raw(COPIED.as_raw() | vk::ImageUsageFlags::COLOR_ATTACHMENT.as_raw());
    const DEPTH_TARGET: vk::ImageUsageFlags =
        vk::ImageUsageFlags::from_raw(COPIED.as_raw() | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT.as_raw());

    #[test]
    fn a_device_with_everything_keeps_the_formats() {
        let tables = FormatTables::new(everything, true);
        for (format, native) in PIXEL_FORMATS {
            let got = tables.pixel[format as usize];
            // RGB8 is never drawn to, so it is always RGBA8.
            let rgb8 = format == PixelFormat::Rgb8;
            assert_eq!(got.native, if rgb8 { vk::Format::R8G8B8A8_UNORM } else { native }, "{format:?}");
            let converted = matches!(format, PixelFormat::Rgba8 | PixelFormat::Rgb8 | PixelFormat::D24S8);
            assert_eq!(got.needs_conversion, converted, "{format:?}");
            let usage = match format as u32 {
                1 => COPIED,
                0..=4 => TARGET,
                5..=13 => COPIED,
                _ => DEPTH_TARGET,
            };
            assert_eq!(got.usage, usage, "{format:?}");
            assert!(!got.usage.contains(vk::ImageUsageFlags::STORAGE) && got.storage);
        }
        assert_eq!(tables.pixel[15], Format::default());
        assert_eq!(
            tables.pixel[PixelFormat::D24S8 as usize].aspect,
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
        );
        assert_eq!(tables.custom[0], tables.pixel[0]);
        assert_eq!(tables.custom[CustomFormat::Astc8 as usize].native, vk::Format::ASTC_8X6_UNORM_BLOCK);
        assert!(tables.vertex.iter().all(|format| !format.needs_conversion && !format.needs_emulation));
        assert_eq!(tables.etc.unwrap().usage, COPIED);
        assert_eq!(FormatTables::new(everything, false).etc, None);
    }

    #[test]
    fn missing_formats_fall_back() {
        let missing = [
            vk::Format::R4G4B4A4_UNORM_PACK16,
            vk::Format::X8_D24_UNORM_PACK32,
            vk::Format::D24_UNORM_S8_UINT,
            vk::Format::BC7_UNORM_BLOCK,
        ];
        let tables = FormatTables::new(all_but(&missing), true);
        for (format, native, usage) in [
            (PixelFormat::Rgba4, vk::Format::R8G8B8A8_UNORM, TARGET),
            (PixelFormat::D24, vk::Format::D32_SFLOAT, DEPTH_TARGET),
            (PixelFormat::D24S8, vk::Format::D32_SFLOAT_S8_UINT, DEPTH_TARGET),
        ] {
            let got = tables.pixel[format as usize];
            assert_eq!((got.native, got.usage, got.needs_conversion), (native, usage, true));
        }
        let bc7 = tables.custom[CustomFormat::Bc7 as usize];
        assert!(!bc7.transfer && bc7.usage.is_empty() && bc7.native == vk::Format::BC7_UNORM_BLOCK);
    }

    #[test]
    fn depth_needs_no_blit_but_colour_does() {
        let no_blit = |_| vk::FormatProperties {
            optimal_tiling_features: Feature::from_raw(!Feature::BLIT_DST.as_raw()),
            buffer_features: Feature::VERTEX_BUFFER,
            ..Default::default()
        };
        let tables = FormatTables::new(no_blit, true);
        assert_eq!(tables.pixel[PixelFormat::D16 as usize].native, vk::Format::D16_UNORM);
        assert_eq!(tables.pixel[PixelFormat::Rgb565 as usize].native, vk::Format::R8G8B8A8_UNORM);
        // A blit into blocks is not needed.
        assert!(tables.etc.is_some());
    }

    #[test]
    fn vertex_formats() {
        use vk::Format as F;
        // Three bytes neither scaled nor as integers: read as four, and those are there.
        let tables = FormatTables::new(all_but(&[F::R8G8B8_SSCALED, F::R8G8B8_SINT]), true);
        let bytes = tables.vertex[2];
        assert_eq!((bytes.native, bytes.needs_conversion, bytes.needs_emulation), (F::R8G8B8_SINT, false, true));
        // Without those the shader converts too.
        let tables = FormatTables::new(all_but(&VERTEX_SCALED[..12]), true);
        let shorts = tables.vertex[2 * 4 + 1];
        assert_eq!((shorts.native, shorts.needs_conversion, shorts.needs_emulation), (F::R16G16_SINT, true, false));
        let missing = [&VERTEX_SCALED[..12], &[F::R16G16B16_SINT]].concat();
        let shorts = FormatTables::new(all_but(&missing), true).vertex[2 * 4 + 2];
        assert_eq!((shorts.native, shorts.needs_conversion, shorts.needs_emulation), (F::R16G16B16_SINT, true, true));
        assert_eq!(tables.vertex[3 * 4 + 3].native, F::R32G32B32A32_SFLOAT);
    }

    /// The names of Vulkan's formats say the type and the components, so the tables can be checked against them.
    #[test]
    fn vertex_tables_are_in_order() {
        for (index, (scaled, int)) in VERTEX_SCALED.into_iter().zip(VERTEX_INT).enumerate() {
            let (bits, scaled_kind, int_kind) =
                [(8, "SSCALED", "SINT"), (8, "USCALED", "UINT"), (16, "SSCALED", "SINT"), (32, "SFLOAT", "SFLOAT")]
                    [index / 4];
            let parts: String = "RGBA"[..index % 4 + 1].chars().map(|part| format!("{part}{bits}")).collect();
            assert_eq!(format!("{scaled:?}"), format!("{parts}_{scaled_kind}"));
            assert_eq!(format!("{int:?}"), format!("{parts}_{int_kind}"));
        }
    }

    #[test]
    fn registers() {
        assert_eq!((filter(0), filter(1), filter(7)), (vk::Filter::NEAREST, vk::Filter::LINEAR, vk::Filter::LINEAR));
        assert_eq!(mipmap_mode(0), vk::SamplerMipmapMode::NEAREST);
        assert_eq!(wrap(3), vk::SamplerAddressMode::MIRRORED_REPEAT);
        assert_eq!(wrap(5), vk::SamplerAddressMode::CLAMP_TO_BORDER);
        // The first five have the numbers of Vulkan. The others add, as on the console.
        assert!((0..5).all(|op| blend_equation(op).as_raw() == op as i32));
        assert_eq!(blend_equation(6), vk::BlendOp::ADD);
        assert!((0..15).all(|factor| blend_factor(factor).as_raw() == factor as i32));
        assert_eq!(blend_factor(15), vk::BlendFactor::ONE);
        assert_eq!(topology(3), vk::PrimitiveTopology::TRIANGLE_LIST);
        assert_eq!(cull(1, false), (vk::CullModeFlags::BACK, vk::FrontFace::COUNTER_CLOCKWISE));
        assert_eq!(cull(2, true), (vk::CullModeFlags::FRONT, vk::FrontFace::CLOCKWISE));
        assert_eq!(cull(3, true).0, vk::CullModeFlags::NONE);
        assert_eq!(color_mask(0x1B), vk::ColorComponentFlags::from_raw(0xB));
        assert_eq!(color_rgba8(0xFF00_33FF), [1.0, 0.2, 0.0, 1.0]);
    }

    /// Each operation of the console against its truth, not against the name in the table.
    #[test]
    fn logic_and_compare_do_what_the_console_does() {
        let (s, d) = (0b1100u32, 0b1010u32);
        let vulkan = |op: vk::LogicOp| {
            // The number of an operation is its truth table: bit 3 for s = d = 0 down to bit 0 for both set.
            let truth = op.as_raw() as u32;
            (0..4).map(|bit| (truth >> (3 - ((s >> bit & 1) * 2 + (d >> bit & 1))) & 1) << bit).sum::<u32>()
        };
        #[rustfmt::skip]
        let console = [0, s & d, s & !d, s, 0xF, !s, d, !d, !(s & d), s | d, !(s | d), s ^ d, !(s ^ d), !s & d, s | !d, !s | d];
        for (op, expected) in console.into_iter().enumerate() {
            assert_eq!(vulkan(logic_op(op as u32)), expected & 0xF, "{op}");
        }
        // The number of a comparison is a set of outcomes: 1 less, 2 equal, 4 greater.
        for (func, outcomes) in [0, 7, 2, 5, 1, 3, 4, 6].into_iter().enumerate() {
            assert_eq!(compare(func as u32).as_raw(), outcomes);
        }
        use vk::StencilOp as Op;
        assert_eq!(stencil_op(3), Op::INCREMENT_AND_CLAMP);
        assert_eq!([5, 6, 7].map(stencil_op), [Op::INVERT, Op::INCREMENT_AND_WRAP, Op::DECREMENT_AND_WRAP]);
    }
}

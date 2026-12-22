// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-regs`: PICA register file types, LCD/external registers, dirty bits, packed attributes.
//!
//! Register blocks are plain words with typed accessors, because the command processor writes them by number and with
//! a byte mask. A field of the C++ keeps its name. A one-bit field is a `bool`, a signed one is extended, and a named
//! part of a block is a block of its own: `regs.framebuffer.output_merger().alpha_test().func()`.
//!
//! Values with names are not Rust enums, since a game can write any number. They are constants of a type that also
//! holds the others, as in `ash`: match them with `CompareFunc::ALWAYS => ..., _ => ...`.

use crate::F24;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;

/// Defines blocks of registers.
macro_rules! blocks {
    ($($(#[$doc:meta])* $name:ident: $words:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, ::bytemuck::Pod, ::bytemuck::Zeroable)]
        #[repr(transparent)]
        pub struct $name(pub [u32; $words]);
        impl Default for $name {
            fn default() -> Self {
                Self([0; $words])
            }
        }
    )*};
}
/// Defines named register values.
macro_rules! enums {
    ($($(#[$doc:meta])* $name:ident { $($(#[$value_doc:meta])* $value:ident = $number:literal),* $(,)? })*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Default, PartialEq, Eq, Hash, ::bytemuck::Pod, ::bytemuck::Zeroable)]
        #[repr(transparent)]
        pub struct $name(pub u32);
        impl $name {
            $($(#[$value_doc])* pub const $value: Self = Self($number);)*
        }
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match *self {
                    $(Self::$value => f.write_str(stringify!($value)),)*
                    Self(other) => write!(f, concat!(stringify!($name), "({})"), other),
                }
            }
        }
        impl $crate::regs::Field for $name {
            fn unpack(bits: u32, _: u32) -> Self {
                Self(bits)
            }
            fn pack(self) -> u32 {
                self.0
            }
        }
    )*};
}
/// Accessors of fields: `get, set: type = word in the block, first bit, bits;`.
macro_rules! fields {
    ($(impl $block:ident {
        $($(#[$doc:meta])* $get:ident, $set:ident: $ty:ty = $word:literal, $pos:literal, $len:literal;)*
    })*) => {$(
        impl $block {$(
            $(#[$doc])*
            #[inline]
            pub fn $get(&self) -> $ty {
                $crate::regs::Field::unpack($crate::regs::get_bits(self.0[$word], $pos, $len), $len)
            }
            #[inline]
            pub fn $set(&mut self, value: $ty) {
                $crate::regs::set_bits(&mut self.0[$word], $pos, $len, $crate::regs::Field::pack(value));
            }
        )*}
    )*};
}
/// Accessors of blocks and arrays inside of a block: `get, get_mut: type = first word;`.
macro_rules! parts {
    ($(impl $block:ident {
        $($(#[$doc:meta])* $get:ident, $get_mut:ident: $ty:ty = $word:literal;)*
    })*) => {$(
        impl $block {$(
            $(#[$doc])*
            #[inline]
            pub fn $get(&self) -> &$ty {
                ::bytemuck::from_bytes(::bytemuck::cast_slice(&self.0[$word..$word + size_of::<$ty>() / 4]))
            }
            #[inline]
            pub fn $get_mut(&mut self) -> &mut $ty {
                ::bytemuck::from_bytes_mut(::bytemuck::cast_slice_mut(
                    &mut self.0[$word..$word + size_of::<$ty>() / 4],
                ))
            }
        )*}
    )*};
}

mod external;
mod framebuffer;
mod lighting;
mod names;
mod pipeline;
mod rasterizer;
mod shader;
#[cfg(test)]
mod tests;
mod texturing;

pub use external::*;
pub use framebuffer::*;
pub use lighting::*;
pub use pipeline::*;
pub use rasterizer::*;
pub use shader::*;
pub use texturing::*;

/// Type of a field.
trait Field {
    fn unpack(bits: u32, len: u32) -> Self;
    fn pack(self) -> u32;
}
impl Field for u32 {
    fn unpack(bits: u32, _: u32) -> Self {
        bits
    }
    fn pack(self) -> u32 {
        self
    }
}
impl Field for i32 {
    fn unpack(bits: u32, len: u32) -> Self {
        cal3ds_common::base::sign_extend(bits, len)
    }
    fn pack(self) -> u32 {
        self as u32
    }
}
impl Field for bool {
    fn unpack(bits: u32, _: u32) -> Self {
        bits != 0
    }
    fn pack(self) -> u32 {
        self as u32
    }
}
impl Field for PAddr {
    fn unpack(bits: u32, _: u32) -> Self {
        Self(bits)
    }
    fn pack(self) -> u32 {
        self.0
    }
}
const fn get_bits(word: u32, pos: u32, len: u32) -> u32 {
    word >> pos & u32::MAX >> (32 - len)
}
fn set_bits(word: &mut u32, pos: u32, len: u32, value: u32) {
    let mask = u32::MAX >> (32 - len) << pos;
    *word = *word & !mask | value << pos & mask;
}

blocks! {
    RasterizerRegs: 0x40;
    /// Texture units, procedural texture, TEV stages, fog.
    TexturingRegs: 0x80;
    FramebufferRegs: 0x40;
    LightingRegs: 0xC0;
    PipelineRegs: 0x80;
    ShaderRegs: 0x30;
    MemoryFillConfig: 4;
    /// One screen of the LCD controller.
    FramebufferConfig: 0x40;
    DisplayTransferConfig: 11;
    /// The LCD controller. Only backlight and colour fill mean something.
    LcdRegs: 0x400;
    /// Four 8-bit components, red in the lowest byte.
    Rgba8: 1;
}
fields! {
    impl Rgba8 {
        raw, set_raw: u32 = 0, 0, 32;
        r, set_r: u32 = 0, 0, 8;
        g, set_g: u32 = 0, 8, 8;
        b, set_b: u32 = 0, 16, 8;
        a, set_a: u32 = 0, 24, 8;
    }
    impl MiscRegs {
        irq_request, set_irq_request: u32 = 0x10, 0, 32;
        irq_compare, set_irq_compare: u32 = 0x20, 0, 32;
        irq_mask, set_irq_mask: u32 = 0x30, 0, 32;
        irq_autostop, set_irq_autostop: u32 = 0x34, 0, 32;
    }
}

/// GPU registers that command lists write, at 0x400 in [`Regs`].
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct RegsInternal {
    pub misc: MiscRegs,
    pub rasterizer: RasterizerRegs,
    pub texturing: TexturingRegs,
    pub framebuffer: FramebufferRegs,
    pub lighting: LightingRegs,
    pub pipeline: PipelineRegs,
    pub gs: ShaderRegs,
    pub vs: ShaderRegs,
    padding: [u32; 0x20],
}
blocks! {
    /// Interrupt request, compare, mask and autostop.
    MiscRegs: 0x40;
}
impl RegsInternal {
    pub const COUNT: usize = 0x300;
    pub fn words(&self) -> &[u32; Self::COUNT] {
        bytemuck::cast_ref(self)
    }
    pub fn words_mut(&mut self) -> &mut [u32; Self::COUNT] {
        bytemuck::cast_mut(self)
    }
}

/// Word index of a block in [`RegsInternal`].
pub mod base {
    pub const RASTERIZER: u32 = 0x40;
    pub const TEXTURING: u32 = 0x80;
    pub const FRAMEBUFFER: u32 = 0x100;
    pub const LIGHTING: u32 = 0x140;
    pub const PIPELINE: u32 = 0x200;
    pub const GS: u32 = 0x280;
    pub const VS: u32 = 0x2B0;
}
const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<RegsInternal>() == RegsInternal::COUNT * 4);
    assert!(offset_of!(RegsInternal, rasterizer) == base::RASTERIZER as usize * 4);
    assert!(offset_of!(RegsInternal, texturing) == base::TEXTURING as usize * 4);
    assert!(offset_of!(RegsInternal, framebuffer) == base::FRAMEBUFFER as usize * 4);
    assert!(offset_of!(RegsInternal, lighting) == base::LIGHTING as usize * 4);
    assert!(offset_of!(RegsInternal, pipeline) == base::PIPELINE as usize * 4);
    assert!(offset_of!(RegsInternal, gs) == base::GS as usize * 4);
    assert!(offset_of!(RegsInternal, vs) == base::VS as usize * 4);
};

/// Numbers of internal registers that something happens at, or that [`DirtyRegs`] looks for.
pub mod id {
    pub const IRQ_REQUEST: u32 = 0x010;
    pub const IRQ_COMPARE: u32 = 0x020;
    pub const IRQ_MASK: u32 = 0x030;
    pub const IRQ_AUTOSTOP: u32 = 0x034;

    pub const VIEWPORT_SIZE_X: u32 = 0x041;
    pub const VIEWPORT_SIZE_Y: u32 = 0x043;
    pub const CLIP_ENABLE: u32 = 0x047;
    pub const VIEWPORT_DEPTH_RANGE: u32 = 0x04D;
    pub const VIEWPORT_DEPTH_NEAR_PLANE: u32 = 0x04E;

    /// First register of each texture unit.
    pub const TEXTURES: [u32; 3] = [0x081, 0x091, 0x099];
    pub const TEXTURE_FORMATS: [u32; 3] = [0x08E, 0x096, 0x09E];
    pub const TEXTURE_SHADOW: u32 = 0x08B;
    pub const PROCTEX: u32 = 0x0A8;
    pub const PROCTEX_LUT_CONFIG: u32 = 0x0AF;
    /// First of 8.
    pub const PROCTEX_LUT_DATA: u32 = 0x0B0;
    /// First register of each combiner stage. The constant colour is at + 3.
    pub const TEV_STAGES: [u32; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
    pub const FOG_COLOR: u32 = 0x0E1;
    pub const FOG_LUT_OFFSET: u32 = 0x0E6;
    /// First of 8.
    pub const FOG_LUT_DATA: u32 = 0x0E8;
    pub const TEV_COMBINER_BUFFER_COLOR: u32 = 0x0FD;

    pub const BLEND_CONST: u32 = 0x103;
    pub const ALPHA_TEST: u32 = 0x104;
    pub const DEPTH_FORMAT: u32 = 0x116;
    pub const COLOR_FORMAT: u32 = 0x117;
    pub const DEPTH_BUFFER_ADDRESS: u32 = 0x11C;
    pub const COLOR_BUFFER_ADDRESS: u32 = 0x11D;
    pub const FRAGMENT_SHADOW: u32 = 0x130;

    pub const GLOBAL_AMBIENT: u32 = 0x1C0;
    pub const LIGHTING_LUT_CONFIG: u32 = 0x1C5;
    pub const LIGHTING_DISABLE: u32 = 0x1C6;
    /// First of 8.
    pub const LIGHTING_LUT_DATA: u32 = 0x1C8;

    pub const VERTEX_BASE_ADDRESS: u32 = 0x200;
    pub const ATTRIBUTE_LOADERS: u32 = 0x203;
    pub const INDEX_ARRAY: u32 = 0x227;
    pub const TRIGGER_DRAW: u32 = 0x22E;
    pub const TRIGGER_DRAW_INDEXED: u32 = 0x22F;
    pub const DEFAULT_ATTRIBUTE_INDEX: u32 = 0x232;
    /// First of 3.
    pub const DEFAULT_ATTRIBUTE_VALUE: u32 = 0x233;
    pub const COMMAND_BUFFER_SIZE: [u32; 2] = [0x238, 0x239];
    pub const COMMAND_BUFFER_ADDR: [u32; 2] = [0x23A, 0x23B];
    pub const COMMAND_BUFFER_TRIGGER: [u32; 2] = [0x23C, 0x23D];
    pub const GPU_MODE: u32 = 0x245;
    pub const TRIANGLE_TOPOLOGY: u32 = 0x25E;
    pub const RESTART_PRIMITIVE: u32 = 0x25F;
}
/// Numbers of registers in a [`ShaderRegs`]. Add [`base::GS`] or [`base::VS`].
pub mod shader_id {
    pub const BOOL_UNIFORMS: u32 = 0x00;
    /// First of 4.
    pub const INT_UNIFORMS: u32 = 0x01;
    pub const OUTPUT_MASK: u32 = 0x0D;
    pub const UNIFORM_SETUP: u32 = 0x10;
    /// First of 8.
    pub const UNIFORM_VALUE: u32 = 0x11;
    pub const PROGRAM: u32 = 0x1B;
    /// First of 8.
    pub const PROGRAM_WORD: u32 = 0x1C;
    pub const SWIZZLE_PATTERNS: u32 = 0x25;
    /// First of 8.
    pub const SWIZZLE_WORD: u32 = 0x26;
}
/// Numbers of registers in [`Regs`].
pub mod external_id {
    pub const FILL_TRIGGER: [u32; 2] = [0x007, 0x00B];
    pub const TRANSFER_TRIGGER: u32 = 0x306;
    /// First of the internal registers.
    pub const INTERNAL: u32 = 0x400;
}

/// Registers of the GPU as the CPU sees them from 0x1040_0000 on: 0x732 words.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct Regs {
    pub hardware_id: u32,
    padding0: [u32; 3],
    pub fill: [MemoryFillConfig; 2],
    pub vram_bank_control: u32,
    pub gpu_busy: u32,
    padding1: [u32; 0x22],
    pub backlight_control: u32,
    padding2: [u32; 0xCF],
    pub screens: [FramebufferConfig; 2],
    padding3: [u32; 0x180],
    pub transfer: DisplayTransferConfig,
    padding4: [u32; 0xF5],
    pub internal: RegsInternal,
    padding5: [u32; 0x32],
}
const _: () = {
    use std::mem::offset_of;
    assert!(offset_of!(Regs, fill) == 0x10);
    assert!(offset_of!(Regs, screens) == 0x400);
    assert!(offset_of!(Regs, transfer) == 0xC00);
    assert!(offset_of!(Regs, internal) == 0x1000);
    assert!(size_of::<Regs>() == Regs::COUNT * 4);
};
impl Default for Regs {
    fn default() -> Self {
        Self::zeroed()
    }
}
impl Regs {
    pub const COUNT: usize = 0x732;
    pub fn words(&self) -> &[u32; Self::COUNT] {
        bytemuck::cast_ref(self)
    }
    pub fn words_mut(&mut self) -> &mut [u32; Self::COUNT] {
        bytemuck::cast_mut(self)
    }
}

/// Address registers hold the physical address divided by 8.
pub const fn decode_address(value: u32) -> PAddr {
    PAddr(value.wrapping_mul(8))
}

/// Register name for the debugger. Empty if there is none.
pub fn name(index: u32) -> &'static str {
    names::NAMES.binary_search_by_key(&index, |&(number, _)| number as u32).map_or("", |at| names::NAMES[at].1)
}

/// Bit per internal register that was written since the rasterizer looked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(transparent)]
pub struct DirtyRegs(pub [u64; 12]);

impl DirtyRegs {
    pub const ALL: Self = Self([u64::MAX; 12]);
    #[inline]
    pub fn set(&mut self, register: u32) {
        self.0[register as usize >> 6] |= 1 << (register & 63);
    }
    #[inline]
    pub fn set_range(&mut self, first: u32, count: u32) {
        for (word, mask) in Self::masks(first, count) {
            self.0[word] |= mask;
        }
    }
    #[inline]
    pub fn any(&self, first: u32, count: u32) -> bool {
        Self::masks(first, count).any(|(word, mask)| self.0[word] & mask != 0)
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    /// The words that a run of registers touches, with its bits in them.
    #[inline]
    fn masks(first: u32, count: u32) -> impl Iterator<Item = (usize, u64)> {
        let end = first + count;
        (first >> 6..end.div_ceil(64)).filter_map(move |word| {
            let from = first.max(word * 64);
            let bits = end.min(word * 64 + 64).checked_sub(from).filter(|&bits| bits != 0)?;
            Some((word as usize, u64::MAX >> (64 - bits) << (from & 63)))
        })
    }

    /// Clip plane, or whether it is on.
    pub fn clipping(&self) -> bool {
        self.any(id::CLIP_ENABLE, 5)
    }
    /// Scale and offset of the depth.
    pub fn depth(&self) -> bool {
        self.any(id::VIEWPORT_DEPTH_RANGE, 2)
    }
    /// Anything of one of the 8 lights.
    pub fn light(&self, light: u32) -> bool {
        debug_assert!(light < 8);
        self.any(base::LIGHTING + light * 0x10, 0x10)
    }
    pub fn fog_color(&self) -> bool {
        self.any(id::FOG_COLOR, 1)
    }
    /// Border colour or level of detail of a texture unit.
    pub fn tex_units(&self) -> bool {
        id::TEXTURES.iter().any(|&unit| self.any(unit, 1) || self.any(unit + 3, 1))
    }
    pub fn proctex(&self) -> bool {
        self.any(id::PROCTEX, 6)
    }
    /// Constant colour of a combiner stage, or the colour of the combiner buffer.
    pub fn tex_env(&self) -> bool {
        self.any(id::TEV_COMBINER_BUFFER_COLOR, 1) || id::TEV_STAGES.iter().any(|&stage| self.any(stage + 3, 1))
    }
    pub fn lighting_ambient(&self) -> bool {
        self.any(id::GLOBAL_AMBIENT, 1)
    }
    /// Blend colour or alpha test.
    pub fn blend(&self) -> bool {
        self.any(id::BLEND_CONST, 2)
    }
    /// Shadow of the fragment operation or of texture unit 0.
    pub fn shadow(&self) -> bool {
        self.any(id::FRAGMENT_SHADOW, 1) || self.any(id::TEXTURE_SHADOW, 1)
    }
}

/// Queue for one vertex attribute or uniform: four float24 packed in three words, or four float32 in four words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct PackedAttribute {
    pub words: [u32; 4],
    pub index: u32,
}
impl PackedAttribute {
    /// `true` once complete. [`Self::take`] it then.
    #[inline]
    pub fn push(&mut self, word: u32, float32: bool) -> bool {
        self.words[self.index as usize] = word;
        self.index += 1;
        self.index >= if float32 { 4 } else { 3 }
    }
    /// Drops what was pushed so far.
    pub fn reset(&mut self) {
        self.index = 0;
    }
    /// x, y, z, w. The first word has w. Empties the queue.
    #[inline]
    pub fn take(&mut self, float32: bool) -> [F24; 4] {
        self.reset();
        let [a, b, c, d] = self.words;
        if float32 {
            [d, c, b, a].map(|word| F24::new(f32::from_bits(word)))
        } else {
            [c, b << 8 | c >> 24, a << 16 | b >> 16, a >> 8].map(|raw| F24::from_raw(raw & 0xFF_FFFF))
        }
    }
}

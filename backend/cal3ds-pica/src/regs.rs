// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-regs`: PICA register file types, LCD/external registers, dirty bits, packed attributes.
//!
//! Register blocks as plain words with typed accessors. The unit adds the accessors with `bit_fields!`;
//! block sizes and places are fixed here, because everything else relies on them. A field of the C++
//! keeps its name.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;

macro_rules! blocks {
    ($($(#[$doc:meta])* $name:ident: $words:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
        #[repr(transparent)]
        pub struct $name(pub [u32; $words]);
        impl Default for $name {
            fn default() -> Self {
                Self([0; $words])
            }
        }
    )*};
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
    LcdRegs: 0x400;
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
};

/// Address registers hold the physical address divided by 8.
pub const fn decode_address(value: u32) -> PAddr {
    PAddr(value.wrapping_mul(8))
}

/// Register name for the debugger.
pub fn name(index: u32) -> &'static str {
    todo!("pica-regs")
}

/// Bit per internal register that was written since the rasterizer looked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyRegs(pub [u64; 12]);

impl DirtyRegs {
    pub const ALL: Self = Self([u64::MAX; 12]);
    pub fn set(&mut self, register: u32) {
        self.0[register as usize >> 6] |= 1 << (register & 63);
    }
    pub fn set_range(&mut self, first: u32, count: u32) {
        (first..first + count).for_each(|register| self.set(register));
    }
    pub fn any(&self, first: u32, count: u32) -> bool {
        (first..first + count).any(|register| self.0[register as usize >> 6] >> (register & 63) & 1 != 0)
    }
}

/// Four words that make one vertex attribute or uniform, as 24-bit or 32-bit floats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct PackedAttribute {
    pub words: [u32; 4],
    pub index: u32,
}
impl PackedAttribute {
    /// `true` once complete.
    pub fn push(&mut self, word: u32, float32: bool) -> bool {
        todo!("pica-regs")
    }
    pub fn take(&mut self, float32: bool) -> [crate::F24; 4] {
        todo!("pica-regs")
    }
}

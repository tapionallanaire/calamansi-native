//! what the software rasterizer hands the GPU renderer: draws, the vertices
//! it shades and display transfers.
//!
//! From Pocket Native (github.com/whovian64/pocket-native, at 35d84e5),
//! Copyright (c) 2026 fearkov, Copyright (c) 2026 whovian, MIT License;
//! notice in android/app/src/main/assets/licenses/POCKET-NATIVE.txt.

use super::{BoundTexture, DepthMap, Screen};
use crate::format::ColorFormat;
use crate::lighting::{Lighting, Tables};
use crate::proctex;
use crate::shader::{ShaderUnit, Vec4, INPUT_REGISTERS};

/// a semantic no output register carries, which takes its default.
pub(in crate::raster) const MISSING: u32 = u32::MAX;
/// a semantic in an output attribute past the enabled registers, zero.
pub(in crate::raster) const ZERO: u32 = u32::MAX - 1;

/// what a draw needs from the rasterizer.
pub(in crate::raster) struct Draw<'a> {
    pub(in crate::raster) registers: &'a [u32],
    pub(in crate::raster) target: u32,
    pub(in crate::raster) format: ColorFormat,
    pub(in crate::raster) width: u32,
    pub(in crate::raster) height: u32,
    /// the pixels the draw may touch, left, bottom, right and top in window
    /// coordinates, y up.
    pub(in crate::raster) scissor: [i32; 4],
    /// the depth and stencil buffer and its bytes per sample, when the draw
    /// uses one.
    pub(in crate::raster) depth: Option<(u32, u32)>,
    pub(in crate::raster) depth_map: DepthMap,
    pub(in crate::raster) geometry: Geometry<'a>,
    pub(in crate::raster) textures: &'a [Option<BoundTexture>; 3],
    pub(in crate::raster) lighting: Option<&'a Lighting>,
    pub(in crate::raster) tables: &'a Tables,
    /// whether the procedural texture is on, and its tables.
    pub(in crate::raster) proctex: bool,
    pub(in crate::raster) proctex_tables: &'a proctex::Tables,
    /// whether the fog is on, and its table.
    pub(in crate::raster) fog: bool,
    pub(in crate::raster) fog_table: &'a crate::fog::Table,
    /// what the fragment registers' changes number, the same as the last
    /// draw's while none changed.
    pub(in crate::raster) fragment_state: u64,
    /// shaded on the CPU only until its own program is built, which needs
    /// no program of its own for those few frames.
    pub(in crate::raster) stand_in: bool,
    /// into a picture a screen shows, drawn again every frame: left out while
    /// its program builds rather than drawn with the generic one, which a
    /// handheld's GPU runs too slowly.
    pub(in crate::raster) skippable: bool,
    /// a quad or two, a menu's panel, a fade or a piece of the HUD: waits
    /// for its program rather than go missing or stand in, as Azahar has its
    /// draws of 6 vertices or fewer wait. Its programs are small and quick.
    pub(in crate::raster) small: bool,
}

/// the triangles of a draw.
#[derive(Clone, Copy)]
pub(in crate::raster) enum Geometry<'a> {
    /// shaded, clipped and culled on the CPU.
    Triangles(&'a [[Screen; 3]]),
    /// for the GPU to shade.
    Shaded(&'a Shading<'a>),
}

/// vertices the GPU runs the vertex shader over.
pub(in crate::raster) struct Shading<'a> {
    pub(in crate::raster) unit: &'a ShaderUnit,
    /// each vertex's input registers.
    pub(in crate::raster) inputs: &'a [[Vec4; INPUT_REGISTERS]],
    /// three inputs a triangle.
    pub(in crate::raster) indices: &'a [u32],
    /// where each varying is in the output registers.
    pub(in crate::raster) semantics: [u32; 24],
    /// left, bottom, width and height.
    pub(in crate::raster) viewport: (f32, f32, f32, f32),
    /// the face culling register.
    pub(in crate::raster) cull: u32,
    pub(in crate::raster) fetched: Option<&'a Fetched>,
    /// the indices as the bytes a GPU reads and the highest, kept with the
    /// mesh, for a list fetched whole.
    pub(in crate::raster) prepared: Option<(&'a std::sync::Arc<[u8]>, u32)>,
}

#[derive(Clone, Copy)]
pub(in crate::raster) enum Input {
    Constant(Vec4),
    Array { array: usize, offset: u32, ty: u32, count: u32 },
}

pub(in crate::raster) struct FetchedArray {
    pub(in crate::raster) bytes: std::sync::Arc<[u8]>,
    pub(in crate::raster) stride: u32,
    /// rewritten again and again of late, as like as not each frame.
    pub(in crate::raster) changed: bool,
}

pub(in crate::raster) struct Fetched {
    pub(in crate::raster) arrays: Vec<FetchedArray>,
    pub(in crate::raster) inputs: [Input; INPUT_REGISTERS],
    pub(in crate::raster) first: u32,
}

/// a display transfer's registers, taken apart.
#[derive(Clone)]
pub(crate) struct Transfer {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) input_width: u32,
    pub(crate) input_height: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    /// the pixels written, width and height.
    pub(crate) copy: (u32, u32),
    /// the input pixels averaged into each output pixel, across and down.
    pub(crate) scale: (u32, u32),
    pub(crate) flip: bool,
    pub(crate) input_linear: bool,
    pub(crate) output_tiled: bool,
    pub(crate) input_format: ColorFormat,
    pub(crate) output_format: ColorFormat,
    /// the input pixels skipped at the left of each row, a texture copy of
    /// part of a picture's width.
    pub(crate) column: u32,
}

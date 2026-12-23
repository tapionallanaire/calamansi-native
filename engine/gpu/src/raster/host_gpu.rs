//! the host GPU draws go to: Vulkan, or OpenGL ES for GPUs whose Vulkan is
//! slow or missing (gles.rs, from Pocket Native). The rest of the crate calls
//! these by the Vulkan renderer's names; what only Vulkan does (frame
//! interpolation, the half-size bottom screen, the enhancements' held
//! buffers and dead colors, showing straight from the GPU) does
//! nothing with OpenGL ES, and its copies and fills go to the CPU.

use super::hardware::{Draw, Hardware, TileCopy, Transfer};
#[cfg(feature = "gles")]
use super::hardware::Geometry;
use super::{DrawnTexture, Pass};
#[cfg(feature = "gles")]
use super::Screen;
use crate::format::ColorFormat;
use crate::shader::glsl::SEMANTICS;
use crate::shader::ShaderUnit;
use crate::{GpuMemory, Picture, ScreenRef};

#[cfg(feature = "gles")]
use super::gles::{host, Gles};

pub(crate) enum HostGpu {
    Vulkan(Hardware),
    #[cfg(feature = "gles")]
    Gles(GlesGpu),
}

/// the OpenGL ES renderer and what our draws hand it that Pocket Native's
/// rasterizer worked out itself.
#[cfg(feature = "gles")]
pub(crate) struct GlesGpu {
    gles: Gles,
    /// the triangles of the last draw, kept for their room.
    triangles: Vec<[Screen; 3]>,
    /// counts draws, for Gles's fragment_state: it reuses the last draw's
    /// fragment words while this stays the same, and nothing here tells
    /// when the fragment registers changed, so every draw counts as changed.
    draws: u64,
}

impl From<Hardware> for HostGpu {
    fn from(hardware: Hardware) -> HostGpu {
        HostGpu::Vulkan(hardware)
    }
}

#[cfg(feature = "gles")]
impl From<Gles> for HostGpu {
    fn from(gles: Gles) -> HostGpu {
        HostGpu::Gles(GlesGpu { gles, triangles: Vec::new(), draws: 0 })
    }
}

/// the tests drive the Vulkan renderer's own calls.
#[cfg(test)]
impl std::ops::Deref for HostGpu {
    type Target = Hardware;
    fn deref(&self) -> &Hardware {
        match self {
            HostGpu::Vulkan(hardware) => hardware,
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) => panic!("a test asked OpenGL ES for the Vulkan renderer"),
        }
    }
}

#[cfg(test)]
impl std::ops::DerefMut for HostGpu {
    fn deref_mut(&mut self) -> &mut Hardware {
        match self {
            HostGpu::Vulkan(hardware) => hardware,
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) => panic!("a test asked OpenGL ES for the Vulkan renderer"),
        }
    }
}

/// calls only Vulkan answers, and what OpenGL ES gives instead.
macro_rules! vulkan_only {
    ($self:ident, $hardware:ident => $call:expr, gles => $instead:expr) => {
        match $self {
            HostGpu::Vulkan($hardware) => $call,
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) => $instead,
        }
    };
}

/// calls both answer the same way.
macro_rules! both {
    ($self:ident, $gpu:ident => $call:expr) => {
        match $self {
            HostGpu::Vulkan($gpu) => $call,
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => {
                let $gpu = &mut gles.gles;
                $call
            }
        }
    };
}

impl HostGpu {
    /// the renderer's name, which only enable_gles_renderer asks for
    #[cfg(feature = "gles")]
    pub(crate) fn name(&self) -> &str {
        match self {
            HostGpu::Vulkan(hardware) => hardware.name(),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.name(),
        }
    }

    /// the samples a pixel asked for when it was made, see set_multisampling. OpenGL ES never draws so.
    pub(crate) fn multisampling(&self) -> u32 {
        match self {
            HostGpu::Vulkan(hardware) => hardware.multisampling(),
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) => crate::multisampling_wanted(),
        }
    }

    pub(crate) fn scale(&self) -> u32 {
        match self {
            HostGpu::Vulkan(hardware) => hardware.scale(),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.scale(),
        }
    }

    pub(crate) fn set_scale(&mut self, scale: u32) -> u32 {
        match self {
            HostGpu::Vulkan(hardware) => hardware.set_scale(scale),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.set_scale(scale as f32).round() as u32,
        }
    }

    /// whether the GPU runs the titles' vertex shaders. OpenGL ES has the
    /// CPU shade: Pocket Native's shading on the GPU takes its own vertex
    /// fetching, not taken over yet.
    pub(crate) fn shades(&self) -> bool {
        vulkan_only!(self, hardware => hardware.shades(), gles => false)
    }

    pub(crate) fn shades_program(&mut self, unit: &ShaderUnit, semantics: [u32; SEMANTICS]) -> bool {
        vulkan_only!(self, hardware => hardware.shades_program(unit, semantics), gles => false)
    }

    pub(super) fn replaces_if_placed(&self, draw: &Draw) -> bool {
        vulkan_only!(self, hardware => hardware.replaces_if_placed(draw), gles => false)
    }

    pub(super) fn draw<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw) -> Result<(), String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.draw(memory, draw),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.draw(memory, draw),
        }
    }

    /// what the next draws do for frame interpolation, which only Vulkan draws.
    pub(crate) fn set_pass(&mut self, pass: Pass) {
        vulkan_only!(self, hardware => hardware.pass = pass, gles => ())
    }

    pub(crate) fn pass(&self) -> Pass {
        vulkan_only!(self, hardware => hardware.pass, gles => Pass::default())
    }

    pub(crate) fn set_bottom_draw(&mut self, bottom: bool) {
        vulkan_only!(self, hardware => hardware.bottom_draw = bottom, gles => ())
    }

    pub(crate) fn flush<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        both!(self, gpu => gpu.flush(memory))
    }

    pub(crate) fn sync<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        both!(self, gpu => gpu.sync(memory, addr, len))
    }

    /// OpenGL ES writes back color and depth alike.
    pub(crate) fn sync_depth<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.sync_depth(memory, addr, len),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.sync(memory, addr, len),
        }
    }

    pub(crate) fn forget(&mut self) {
        both!(self, gpu => gpu.forget())
    }

    pub(crate) fn prepare_read<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.prepare_read(memory, addr, len),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.prepare_read(memory, addr, len, None),
        }
    }

    pub(crate) fn merge_for_texture<M: GpuMemory>(&mut self, memory: &mut M, texture: &DrawnTexture) {
        vulkan_only!(self, hardware => hardware.merge_for_texture(memory, texture), gles => ())
    }

    pub(crate) fn holds(&self, texture: &DrawnTexture) -> bool {
        match self {
            HostGpu::Vulkan(hardware) => hardware.holds(texture),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.holds(texture),
        }
    }

    pub(crate) fn holds_unchanged<M: GpuMemory>(&self, memory: &mut M, texture: &DrawnTexture) -> bool {
        vulkan_only!(self, hardware => hardware.holds_unchanged(memory, texture), gles => false)
    }

    /// OpenGL ES samples a texture it holds from its surface alone.
    pub(crate) fn covers(&self, texture: &DrawnTexture) -> bool {
        vulkan_only!(self, hardware => hardware.covers(texture), gles => true)
    }

    pub(crate) fn before_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, width: u32) -> Result<(), String> {
        both!(self, gpu => gpu.before_fill(memory, addr, len, width))
    }

    pub(crate) fn filled(&mut self, addr: u32, bytes: &[u8]) -> Result<(), String> {
        both!(self, gpu => gpu.filled(addr, bytes))
    }

    pub(crate) fn watch_filled<M: GpuMemory>(&mut self, memory: &mut M) {
        vulkan_only!(self, hardware => hardware.watch_filled(memory), gles => ())
    }

    /// sends what a command list drew to the GPU, which OpenGL ES holds to
    /// go over together; Vulkan submits on its own.
    pub(crate) fn flush_draws(&self) {
        match self {
            HostGpu::Vulkan(_) => {}
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.flush_draws(),
        }
    }

    pub(crate) fn held_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, pixel: &[u8]) -> Result<bool, String> {
        vulkan_only!(self, hardware => hardware.held_fill(memory, addr, len, pixel), gles => Ok(false))
    }

    pub(crate) fn held_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, lines: (u32, u32, u32)) -> Result<bool, String> {
        vulkan_only!(self, hardware => hardware.held_copy(memory, input, output, size, lines), gles => Ok(false))
    }

    pub(crate) fn tone<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, size: u32, tone: &crate::ToneCopy) -> Result<bool, String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.tone(memory, addr, size, tone),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.tone(memory, addr, size, tone),
        }
    }

    pub(crate) fn display_transfer<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.display_transfer(memory, transfer),
            // the bottom layer's alpha only Vulkan keeps
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) if transfer.keep_alpha => Ok(false),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => {
                let transfer = host::Transfer {
                    input: transfer.input,
                    output: transfer.output,
                    input_width: transfer.input_width,
                    input_height: transfer.input_height,
                    output_width: transfer.output_width,
                    output_height: transfer.output_height,
                    copy: transfer.copy,
                    scale: transfer.scale,
                    flip: transfer.flip,
                    input_linear: transfer.input_linear,
                    output_tiled: transfer.output_tiled,
                    input_format: transfer.input_format,
                    output_format: transfer.output_format,
                    column: 0,
                };
                gles.gles.display_transfer(memory, &transfer)
            }
        }
    }

    /// see Hardware::copied, only Vulkan draws multisampled
    pub(crate) fn copied(&mut self, input: (u32, u32), output: (u32, u32)) {
        match self {
            HostGpu::Vulkan(hardware) => hardware.copied(input, Some(output), None),
            #[cfg(feature = "gles")]
            HostGpu::Gles(_) => {}
        }
    }

    pub(crate) fn texture_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32) -> Result<bool, String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.texture_copy(memory, input, output, size),
            // one run, no gaps either side
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => gles.gles.texture_copy(memory, input, output, size, (size, 0), (size, 0)),
        }
    }

    pub(crate) fn strided_texture_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, lines: (u32, u32, u32)) -> Result<bool, String> {
        match self {
            HostGpu::Vulkan(hardware) => hardware.strided_texture_copy(memory, input, output, size, lines),
            #[cfg(feature = "gles")]
            HostGpu::Gles(gles) => {
                let (line, input_skip, output_skip) = lines;
                gles.gles.texture_copy(memory, input, output, size, (line, input_skip), (line, output_skip))
            }
        }
    }

    /// a texture copy between buffers at the console's tiles, ZAKURO_GPU_TILE_OPS.
    pub(crate) fn tile_copy<M: GpuMemory>(&mut self, memory: &mut M, copy: &TileCopy) -> Result<bool, String> {
        vulkan_only!(self, hardware => hardware.tile_copy(memory, copy), gles => Ok(false))
    }

    /// whether tile_copy goes first, see ZAKURO_GPU_TILE_OPS.
    pub(crate) fn gpu_tile_ops(&self) -> bool {
        vulkan_only!(self, hardware => hardware.gpu_tile_ops(), gles => false)
    }

    pub(crate) fn prewarm_vertex_shaders(&mut self, dir: &std::path::Path) -> usize {
        vulkan_only!(self, hardware => hardware.prewarm_vertex_shaders(dir), gles => 0)
    }

    pub(crate) fn translations(&self) -> usize {
        vulkan_only!(self, hardware => hardware.translations(), gles => 0)
    }

    pub(crate) fn total_pipelines(&self) -> usize {
        vulkan_only!(self, hardware => hardware.total_pipelines(), gles => 0)
    }

    pub(crate) fn flush_pipeline_cache(&self) {
        vulkan_only!(self, hardware => hardware.flush_pipeline_cache(), gles => ())
    }

    pub(crate) fn screen(&mut self, addr: u32, size: (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        both!(self, gpu => gpu.screen(addr, size, stride, format, guest))
    }

    pub(crate) fn picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        both!(self, gpu => gpu.picture(screen))
    }

    /// whether a presenter on the same Vulkan device shows the screens
    /// straight from the GPU.
    pub(crate) fn direct(&self) -> bool {
        vulkan_only!(self, hardware => hardware.direct(), gles => false)
    }

    pub(crate) fn screen_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        vulkan_only!(self, hardware => hardware.screen_image(screen), gles => Ok(None))
    }

    pub(crate) fn between_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        vulkan_only!(self, hardware => hardware.between_image(screen), gles => Ok(None))
    }

    pub(crate) fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        vulkan_only!(self, hardware => hardware.upright_picture(screen, between), gles => None)
    }

    pub(crate) fn set_squeezed(&mut self, buffers: Vec<(u32, u32)>) {
        vulkan_only!(self, hardware => hardware.set_squeezed(buffers), gles => ())
    }

    pub(crate) fn set_held(&mut self, regions: Vec<(u32, u32, u32)>) {
        vulkan_only!(self, hardware => hardware.set_held(regions), gles => ())
    }

    pub(crate) fn set_dead_colors(&mut self, depth_buffers: Vec<u32>) {
        vulkan_only!(self, hardware => hardware.set_dead_colors(depth_buffers), gles => ())
    }

    pub(crate) fn set_half_bottom(&mut self, on: bool) -> Result<(), String> {
        vulkan_only!(self, hardware => hardware.set_half_bottom(on), gles => Ok(()))
    }

    pub(crate) fn set_twins(&mut self, twins: bool) {
        vulkan_only!(self, hardware => hardware.set_twins(twins), gles => ())
    }

    pub(crate) fn twins(&self) -> bool {
        vulkan_only!(self, hardware => hardware.twins(), gles => false)
    }

    pub(crate) fn refresh_done(&mut self) {
        vulkan_only!(self, hardware => hardware.refresh_done(), gles => ())
    }
}

#[cfg(feature = "gles")]
impl GlesGpu {
    /// a draw the CPU placed, as Pocket Native's rasterizer hands it over:
    /// each triangle's three vertices rather than indices into them.
    fn draw<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw) -> Result<(), String> {
        let Geometry::Placed { vertices, indices } = draw.geometry else {
            return Err("OpenGL ES draws only what the CPU shaded".into());
        };
        let mut triangles = std::mem::take(&mut self.triangles);
        triangles.clear();
        triangles.extend(indices.as_chunks::<3>().0.iter().map(|&[a, b, c]| [vertices[a as usize], vertices[b as usize], vertices[c as usize]]));
        self.draws += 1;
        let draw = host::Draw {
            registers: draw.registers,
            target: draw.target,
            format: draw.format,
            width: draw.width,
            height: draw.height,
            scissor: draw.scissor,
            depth: draw.depth,
            depth_map: draw.depth_map,
            geometry: host::Geometry::Triangles(&triangles),
            textures: draw.textures,
            lighting: draw.lighting,
            tables: draw.tables,
            proctex: draw.proctex,
            proctex_tables: draw.proctex_tables,
            fog: draw.fog,
            fog_table: draw.fog_table,
            fragment_state: self.draws,
            // no stand-ins and none left out: a draw waits for its program
            stand_in: false,
            skippable: false,
            small: false,
        };
        let drawn = self.gles.draw(memory, &draw);
        self.triangles = triangles;
        drawn
    }
}

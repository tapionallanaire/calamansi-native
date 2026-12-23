//! PICA200 GPU emulation

pub mod backend;
pub mod blend;
#[cfg(feature = "vulkan")]
mod device;
#[cfg(feature = "vulkan")]
mod instance;
mod pattern;
pub mod proctex;
pub mod fog;
mod gas;
pub mod format;
mod frame_skip;
mod interpolation;
pub mod lighting;
pub mod movie;
pub mod pack;
pub mod raster;
pub mod registers;
mod bottom_layer;
mod right_eye;
pub mod renderer;
pub mod shader;
pub mod state;
pub mod tev;
pub mod texture;

use format::ColorFormat;
pub use bottom_layer::bottom_scale;
pub use interpolation::Matches;
use registers::*;
pub use backend::{Anchor, GpuScreen, Inset, Overlay, Panel, OverlayMesh, OverlayTexture, OverlayVertex, PresentError, Edges, Presenter, Scaling, ScreenFilter, ScreenImage, ScreenLayout, ScreenOrientation, Shown, Stereo, StereoMode, View, Viewport};
pub use renderer::{DrawCall, Renderer, RendererKind, SoftwareRenderer};
#[cfg(feature = "vulkan")]
pub use device::SharedDevice;

/// development A/B switches for measuring the renderer on a device, 0 in normal use. bits:
/// 1 leaves out alpha-tested draws, 2 drops depth at the end of each render pass,
/// 4 leaves out blended draws, 8 leaves out every draw with a depth buffer. render passes,
/// barriers and staging stay as they are, only the draw calls go.
/// bit 20 keeps twin draws on the uniform and shader path.
/// bit 23 forces immediate standalone whole-surface fills instead of attachment clears.
pub static EXPERIMENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "vulkan")]
pub use raster::hardware::{take_caller_stats, take_wait_stats};
#[cfg(feature = "vulkan")]
pub use raster::hardware::precompile;

/// twin draws since last taken: blended CPU outputs, then shader redraws.
static TWIN_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// takes and clears the twin draw counters for the runtime's frame log.
/// why twin draws were not blended since last taken: a changed component held at the frame's value, no sample
/// of the frame before's match, none of this draw, and samples that don't line up.
pub(crate) static TWIN_WHY: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// which check of the samples failed: geometry stage, indexed, vertex count, index bytes, order, first/width,
/// topology, outputs, shaded count, blend (non-finite or degenerate), another pass of the mesh shaded (Interpolation::prepare_twin).
pub(crate) static TWIN_MISMATCH: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];

pub fn take_twin_mismatches() -> [u64; 11] {
    TWIN_MISMATCH.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed))
}

pub fn take_twin_reasons() -> [u64; 4] {
    TWIN_WHY.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed))
}

pub fn take_twin_stats() -> (u64, u64) {
    let [blends, fallbacks] = TWIN_STATS.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed));
    (blends, fallbacks)
}

/// shader work since start, GPU pipelines and CPU vertex programs compiled;
/// the hitch line and the HUD each report the change since they last looked.
pub static PIPELINES_COMPILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static PROGRAMS_COMPILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// textures the walk ahead of a command list read and handed to the pool to
/// decode, those draws took, those memory had written over by the draw, and
/// takes that waited for a thread still decoding, see raster::prefetch_textures.
pub static TEXTURES_AHEAD: [std::sync::atomic::AtomicU32; 4] = [const { std::sync::atomic::AtomicU32::new(0) }; 4];

/// launch warm-up still to do and how much was queued, for CPU vertex programs [0]
/// and GPU pipelines [1]. a program's left count is 1 while its file is still read.
pub static WARM_LEFT: [std::sync::atomic::AtomicUsize; 2] = [std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0)];
pub static WARM_QUEUED: [std::sync::atomic::AtomicUsize; 2] = [std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0)];

/// the samples a pixel the player asked for, see set_multisampling.
#[cfg(feature = "vulkan")]
static MULTISAMPLING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// the samples a pixel renderers made from now on draw a screen's models with, 2 or 4 for smoother edges, 1 for none.
#[cfg(feature = "vulkan")]
pub fn set_multisampling(samples: u32) {
    MULTISAMPLING.store(samples, std::sync::atomic::Ordering::Relaxed);
}

/// what set_multisampling said, or ZAKURO_MSAA in its place.
#[cfg(feature = "vulkan")]
pub(crate) fn multisampling_wanted() -> u32 {
    let asked = std::env::var("ZAKURO_MSAA").ok().and_then(|samples| samples.parse().ok());
    asked.unwrap_or_else(|| MULTISAMPLING.load(std::sync::atomic::Ordering::Relaxed))
}

/// the driver CALAMANSI_VK_DRIVER names did not load and the system's took its place.
pub static CUSTOM_DRIVER_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// emulation-thread time this frame, in ns: GPU command lists, texture
/// decode, vertex processing, texture upload, batch submit, flush, and the
/// HD pack lookup inside decode. The
/// runtime clears them each frame and prints them on a hitch line.
pub static FRAME_NS: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];
pub const FRAME_PARTS: [&str; 7] = ["gpu", "decode", "vertices", "upload", "submit", "flush", "pack"];
/// adds the time until it drops to one `FRAME_NS` slot.
pub struct Timed(usize, std::time::Instant);
pub fn timed(slot: usize) -> Timed { Timed(slot, std::time::Instant::now()) }
impl Drop for Timed {
    fn drop(&mut self) {
        FRAME_NS[self.0].fetch_add(self.1.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// how the GPU reaches guest memory
pub trait GpuMemory {
    fn read(&mut self, addr: u32, out: &mut [u8]);
    fn write(&mut self, addr: u32, data: &[u8]);

    /// the bytes read would find at addr, straight from memory when they sit together there, to look at w/o copying them
    fn slice(&mut self, _addr: u32, _len: usize) -> Option<&[u8]> {
        None
    }

    /// the same bytes to write in place, where slice finds them
    fn slice_mut(&mut self, _addr: u32, _len: usize) -> Option<&mut [u8]> {
        None
    }

    fn read_u32(&mut self, addr: u32) -> u32 {
        let mut buf = [0u8; 4];
        self.read(addr, &mut buf);
        u32::from_le_bytes(buf)
    }

    /// translates a GPU physical addr to whatever addr read/write expect, GX commands and registers all carry physical addrs
    fn translate(&self, paddr: u32) -> u32 {
        paddr
    }

    /// the host GPU drew over a range that memory only gets when something asks for it, so the CPU's reads there have to ask first
    fn guard(&mut self, _addr: u32, _len: u32) {}

    /// the same for the CPU's writes there
    fn guard_writes(&mut self, _addr: u32, _len: u32) {}

    /// how many times something wrote memory thru write or slice_mut so far,
    /// for the walk ahead of a command list to tell if the vertices it read are still there
    /// none where nothing counts, which keeps that walk off
    fn writes(&self) -> Option<u64> {
        None
    }

    /// watches a range for writes of anything from now on (the CPU's,
    /// a service's or the GPU's own) and gives what unchanged takes to tell if one came since,
    /// none where nothing watches
    fn watch(&mut self, _addr: u32, _len: u32) -> Option<u64> {
        None
    }

    /// did nothing write over a range since watch gave watch
    fn unchanged(&mut self, _addr: u32, _len: u32, _watch: u64) -> bool {
        false
    }
}

/// what one LCD controller holds
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct FramebufferConfig {
    pub address_a_left: u32,
    pub address_a_right: u32,
    pub address_b_left: u32,
    pub address_b_right: u32,
    pub stride: u32,
    pub format: u32,
    /// 0 picks the first pair of addrs, 1 the second
    pub active: u32,
}

impl FramebufferConfig {
    /// addr of the buffer being scanned out now
    pub fn address_left(&self) -> u32 {
        if self.active == 0 {
            self.address_a_left
        } else {
            self.address_b_left
        }
    }

    pub fn address_right(&self) -> u32 {
        if self.active == 0 {
            self.address_a_right
        } else {
            self.address_b_right
        }
    }

    /// the low three bits of the format register pick the color format, the
    /// rest configures the controller
    pub fn color_format(&self) -> ColorFormat {
        ColorFormat::from_raw(self.format & 7)
    }

    /// whether an address is one of the two buffers the left eye's picture is shown from.
    pub fn is_left_buffer(&self, addr: u32) -> bool {
        addr != 0 && (addr == self.address_a_left || addr == self.address_b_left)
    }

    /// whether an address is one of the right eye's two buffers, apart from
    /// the left eye's.
    pub fn is_right_buffer(&self, addr: u32) -> bool {
        (addr == self.address_a_right && addr != self.address_a_left) || (addr == self.address_b_right && addr != self.address_b_left)
    }

    /// true when the framebuffer is interleaved for stereoscopic output
    pub fn is_stereo(&self) -> bool {
        let right = self.address_right();
        right != 0 && right != self.address_left()
    }
}

/// vertices a title sends one attribute at a time, by picking fixed attribute 15 and writing to the fixed attribute data registers
#[derive(Default)]
struct Immediate {
    /// the vertex being assembled
    attributes: [shader::Vec4; 16],
    next_attribute: usize,
    /// finished vertices, drawn together b4 the next state change
    vertices: Vec<[shader::Vec4; 16]>,
}

/// a screen's picture, upright RGBA, and the scale it's at
pub type Picture = (std::sync::Arc<Vec<u8>>, u32);

/// the picture a display transfer left for a screen, drawn scaled by the
/// host's GPU, to be shown once the GPU finishes it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRef {
    /// the buffer the transfer drew, its address and size
    pub(crate) addr: u32,
    pub(crate) size: (u32, u32),
    pub(crate) format: ColorFormat,
    pub(crate) batch: u64,
    /// the rows of it the screen shows (the first and how many) and how many pixels of each row,
    /// a buffer can have longer rows than the screen and start the screen a few rows in
    pub(crate) rows: (u32, u32),
    pub(crate) columns: u32,
}

/// a texture copy, by its physical addresses and size, that a title makes of its finished 3D
/// scene, its input, right where it would have laid its glow over it, which an enhancement
/// left out. the scene is brightened and saturated before the copy, as the glow did and
/// without its haze, and before the title draws its 2D over it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneCopy {
    pub input: u32,
    pub output: u32,
    pub size: u32,
    /// how much the scene is lifted, 0 to 1, then its gain, its contrast about middle grey
    /// and its saturation, 1 leaving each as it is, see tone.comp.
    pub lift: f32,
    pub gain: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// how much of a light bloom drawn from the scene's brighter parts is added back over it
    /// before the tone, 0 for none, and the brightness below which nothing glows, 0 to 1.
    /// see tone.comp.
    pub bloom: f32,
    pub threshold: f32,
    /// the copy's line width says how strong the title's own glow would be: its share of the
    /// copy's size, 0 to 1, takes the bloom and the tone that far from the scene as it is. for
    /// a title whose glow fades in and out, which marks a copy that lies in one line anyway
    /// (a width as large as the size, or larger, the whole of it).
    pub faded: bool,
}

impl ToneCopy {
    /// the bloom and the tone taken a strength of the way, 0 to 1, from the scene as it is.
    /// the threshold stays: it says what glows, not how much.
    pub fn at(&self, strength: f32) -> ToneCopy {
        let strength = strength.clamp(0.0, 1.0);
        let from_one = |value: f32| 1.0 + (value - 1.0) * strength;
        ToneCopy {
            lift: self.lift * strength,
            gain: from_one(self.gain),
            contrast: from_one(self.contrast),
            saturation: from_one(self.saturation),
            bloom: self.bloom * strength,
            ..*self
        }
    }
}

pub struct Gpu {
    /// external registers, 0x1EF00000 up, indexed by word
    pub external: Box<[u32]>,
    /// PICA internal registers, written by command lists
    pub internal: Box<[u32]>,
    /// the vertex shader unit, its program, uniforms and upload cursors
    pub vertex_shader: shader::ShaderUnit,
    /// the unit that runs geometry shaders, when the pipeline uses one
    pub geometry_shader: shader::ShaderUnit,
    /// values for attributes no array feeds, set thru the fixed attribute registers
    fixed_attributes: [shader::Vec4; 16],
    fixed_attribute_staging: [u32; 3],
    /// the texture copy a title makes of its 3D scene where it would have drawn the glow it
    /// was made to leave out, which brightens the scene first, see set_tone.
    tone: Option<ToneCopy>,
    /// see set_squeezed, kept for a renderer made later.
    squeezed: Vec<(u32, u32)>,
    /// see set_held, kept for a renderer made later.
    held: Vec<(u32, u32, u32)>,
    /// see set_dead_colors, kept for a renderer made later.
    dead_colors: Vec<u32>,
    fixed_attribute_words: usize,
    /// vertices sent thru the same registers in immediate mode
    immediate: Immediate,
    /// where a command list asked execution to continue, as (physical addr, size in bytes), taken once the current command finishes
    pending_jump: Option<(u32, u32)>,

    /// one config per screen, index 0 is the top screen, 1 the bottom
    pub framebuffers: [FramebufferConfig; 2],
    /// whether anything shows the top screen's right-eye picture. while
    /// nothing does, display transfers into its buffers are left out: titles
    /// copy the left picture there every frame even with the 3D off, a whole
    /// screen at the render scale for nothing.
    pub right_eye_shown: bool,
    /// the right eye's draws are left out too while it is not shown, in the
    /// games found to draw a picture of its own for it (right_eye.rs)
    pub skip_unshown_right_eye: bool,
    right_eye: right_eye::RightEye,

    frame_skip: frame_skip::FrameSkip,

    /// counters for the diagnostics overlay
    pub command_lists: u64,
    pub draw_calls: u64,
    pub fills: u64,
    pub transfers: u64,
    /// vertices actually rasterized, not draw calls issued, a draw call w/ a degenerate vertex count still counts as a call
    pub vertices_drawn: u64,
    /// host time spent running command lists and display transfers
    pub busy: std::time::Duration,
    /// decoded textures and the lighting tables, kept across draws
    resources: raster::Resources,
    /// frame interpolation's record of the draws, none while it's off
    interpolation: Option<interpolation::Interpolation>,
    /// the copy of the registers and shader units that walks each command list ahead of the real walk, see scout
    scout: Option<Box<Gpu>>,
    /// is this that copy
    scouting: bool,
    /// the vertex work of each draw the walk ahead got to, in order, none
    /// for one it handed out nothing for
    ahead: std::collections::VecDeque<Option<raster::Handed>>,
    /// the bottom screen drawn as its buttons alone, see bottom_layer.
    bottom_layer: bottom_layer::BottomLayer,
    /// see set_half_res_bottom, kept for a renderer made later.
    half_res_bottom: bool,
}

/// number of external register words we track (0x1EF00000 to 0x1EF04000)
const EXTERNAL_REGISTER_WORDS: usize = 0x1000;
/// PICA internal register file size
const INTERNAL_REGISTER_WORDS: usize = 0x300;

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Gpu {
    pub fn new() -> Gpu {
        Gpu {
            external: vec![0; EXTERNAL_REGISTER_WORDS].into_boxed_slice(),
            internal: vec![0; INTERNAL_REGISTER_WORDS].into_boxed_slice(),
            vertex_shader: shader::ShaderUnit::new(),
            geometry_shader: shader::ShaderUnit::new(),
            fixed_attributes: [[0.0, 0.0, 0.0, 1.0]; 16],
            fixed_attribute_staging: [0; 3],
            tone: None,
            squeezed: Vec::new(),
            held: Vec::new(),
            dead_colors: Vec::new(),
            fixed_attribute_words: 0,
            immediate: Immediate::default(),
            pending_jump: None,
            framebuffers: [FramebufferConfig::default(); 2],
            right_eye_shown: true,
            skip_unshown_right_eye: true,
            right_eye: right_eye::RightEye::default(),
            frame_skip: frame_skip::FrameSkip::default(),
            command_lists: 0,
            draw_calls: 0,
            fills: 0,
            transfers: 0,
            vertices_drawn: 0,
            busy: std::time::Duration::ZERO,
            resources: raster::Resources::default(),
            interpolation: None,
            scout: None,
            scouting: false,
            ahead: std::collections::VecDeque::new(),
            bottom_layer: bottom_layer::BottomLayer::default(),
            half_res_bottom: false,
        }
    }

    /// draws the bottom screen as its buttons alone on transparency from the next picture on, or
    /// as the title draws it (bottom_layer). only the GPU that shows the screens itself keeps the
    /// transparency; a frontend shows the layer once bottom_layer_ready says a picture has it.
    pub fn set_bottom_layer(&mut self, on: bool) {
        if self.bottom_layer.on != on {
            self.bottom_layer.on = on;
            self.bottom_layer.ready = false;
        }
    }

    /// whether the bottom screen shows a picture drawn as its buttons alone, alpha kept.
    pub fn bottom_layer_ready(&self) -> bool {
        self.bottom_layer.on && self.bottom_layer.ready
    }

    /// readies a draw for the bottom screen's buffer: tells the renderer whether it draws there,
    /// for half_res_bottom, and patches its registers for the bottom layer while the layer is on,
    /// giving back what to restore.
    /// Leaves `skipped_per_drawn` of the game's pictures undrawn after each one drawn (0: all drawn), for fast
    /// forward on a host GPU that can't draw them all. Only state is kept up for those: registers, shaders, tables.
    pub fn set_frame_skip(&mut self, skipped_per_drawn: u32) {
        self.frame_skip.set(skipped_per_drawn);
    }

    /// Whether the draw the registers describe is left out (see set_frame_skip).
    fn skips_draw<M: GpuMemory>(&mut self, memory: &M) -> bool {
        let target = (self.internal[REG_COLOR_BUFFER_ADDRESS] & 0x0FFF_FFFF) << 3;
        let target = memory.translate(target);
        let format = ColorFormat::from_color_buffer((self.internal[REG_COLOR_BUFFER_FORMAT] >> 16) & 7);
        let length = bottom_layer::pixels(self.internal[REG_FRAMEBUFFER_DIMENSIONS]) * format.bytes_per_pixel() as u32;
        let lines = raster::viewport(&self.internal).map_or(0.0, |(_, _, _, height)| height);
        let unshown = self.skip_unshown_right_eye && !self.right_eye_shown;
        let right_eye = self.right_eye.skips_draw(target, lines, unshown);
        // the frame skip keeps its own count of what was left undrawn
        self.frame_skip.skips_draw(target..target.saturating_add(length)) || right_eye
    }

    fn prepare_bottom_draw<M: GpuMemory>(&mut self, memory: &M) -> Option<bottom_layer::Saved> {
        let bottom = (self.half_res_bottom || self.bottom_layer.on) && self.draws_bottom_screen(memory);
        self.resources.set_bottom_draw(bottom && self.half_res_bottom);
        if !(bottom && self.bottom_layer.on) {
            return None;
        }
        let layer = &mut self.bottom_layer;
        layer.patched = true;
        Some(bottom_layer::patch(&mut self.internal, &mut layer.drew_button))
    }

    /// whether the next draw goes into the bottom screen's buffer, by the route the bottom
    /// screen's picture takes rather than by title: its colour buffer holds where the last
    /// transfer to the bottom screen read, and its viewport is the bottom screen's.
    fn draws_bottom_screen<M: GpuMemory>(&self, memory: &M) -> bool {
        let Some(target) = self.bottom_layer.target else { return false };
        let raw = (self.internal[REG_COLOR_BUFFER_ADDRESS] & 0x0FFF_FFFF) << 3;
        // the buffer can hold the top screen's 2D too: only draws shaped like the bottom screen
        bottom_layer::holds(memory.translate(raw), self.internal[REG_FRAMEBUFFER_DIMENSIONS], target)
            && raster::viewport(&self.internal).is_some_and(|(_, _, width, height)| bottom_layer::bottom_shaped(width, height))
    }

    // external registers

    /// offset is the byte offset GSP uses, zero means 0x1EB00000
    pub fn write_external(&mut self, gsp_offset: u32, value: u32) {
        let Some(index) = external_index(gsp_offset) else {
            return;
        };
        if index >= self.external.len() {
            return;
        }
        self.external[index] = value;
        let byte_offset = index * 4;
        if log::log_enabled!(log::Level::Trace)
            && (LCD_TOP_BASE..LCD_BOTTOM_BASE + 0x100).contains(&byte_offset)
        {
            log::trace!("GPU reg 0x1EF00{byte_offset:03X} = 0x{value:08X}");
        }
        self.on_external_write(byte_offset, value);
    }

    pub fn read_external(&self, gsp_offset: u32) -> u32 {
        external_index(gsp_offset)
            .and_then(|index| self.external.get(index).copied())
            .unwrap_or(0)
    }

    /// mirrors the LCD registers into our framebuffer state
    fn on_external_write(&mut self, byte_offset: usize, value: u32) {
        for (screen, base) in [(0usize, LCD_TOP_BASE), (1, LCD_BOTTOM_BASE)] {
            let relative = byte_offset.wrapping_sub(base);
            let config = &mut self.framebuffers[screen];
            match relative {
                LCD_FB_A_LEFT => config.address_a_left = value,
                LCD_FB_A_RIGHT => config.address_a_right = value,
                LCD_FB_B_LEFT => config.address_b_left = value,
                LCD_FB_B_RIGHT => config.address_b_right = value,
                LCD_FB_FORMAT => config.format = value,
                LCD_FB_STRIDE => config.stride = value,
                LCD_FB_SELECT => config.active = value & 1,
                _ => {}
            }
        }
    }

    /// gsp::SetBufferSwap
    pub fn set_framebuffer(
        &mut self,
        screen: u32,
        active: u32,
        left: u32,
        right: u32,
        stride: u32,
        format: u32,
    ) {
        let base = match screen {
            0 => LCD_TOP_BASE,
            1 => LCD_BOTTOM_BASE,
            _ => return,
        };
        self.frame_skip.swapped(screen as usize, left);
        let lines = if screen == 0 { 400 } else { 320 };
        self.right_eye.given(screen == 0, left, right, stride.saturating_mul(lines));
        // the picture meant for this buffer was left undrawn: the screen stays on the one it shows
        if self.frame_skip.holds_no_picture(left) {
            return;
        }
        let (left_offset, right_offset) = if active == 0 {
            (LCD_FB_A_LEFT, LCD_FB_A_RIGHT)
        } else {
            (LCD_FB_B_LEFT, LCD_FB_B_RIGHT)
        };
        for (offset, value) in [
            (left_offset, left),
            (right_offset, right),
            (LCD_FB_STRIDE, stride),
            (LCD_FB_FORMAT, format),
            (LCD_FB_SELECT, active),
        ] {
            let index = (base + offset) / 4;
            if index < self.external.len() {
                self.external[index] = value;
            }
            self.on_external_write(base + offset, value);
        }
    }

    // fill and transfer engines

    /// MemoryFill, writes a repeating pattern over a physical range
    pub fn memory_fill<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        start: u32,
        end: u32,
        value: u32,
        width: u32,
    ) {
        if end <= start {
            return;
        }
        let address = memory.translate(start);
        // a picture left undrawn clears nothing: a screen can show the buffer the last picture was drawn into as
        // it is, with no copy made, and would show the clear
        if self.frame_skip.skips_fill(address..address.saturating_add(end - start)) {
            return;
        }
        let length = (end - start) as usize;
        let bytes = value.to_le_bytes();
        let pattern = &bytes[..if matches!(width, 2 | 3) { width as usize } else { 4 }];
        // tiles of a buffer the GPU keeps whole are cleared on it, see Hardware::set_held
        #[allow(unused_mut)]
        let mut held = false;
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            held = hardware.held_fill(memory, address, length as u32, pattern).unwrap_or_else(|error| {
                log::error!("the GPU could not clear a buffer it keeps, {error}");
                false
            });
            if !held {
                if let Err(error) = hardware.before_fill(memory, address, length as u32, pattern.len() as u32) {
                    log::error!("the GPU could not write back a buffer, {error}");
                }
            }
        }

        log::debug!(
            "memory fill: 0x{start:08X}..0x{end:08X} with 0x{value:08X} ({width}-byte pattern)"
        );
        // in place where memory's in one piece (a frame's fills are megabytes), otherwise over the range in the last fill's buffer
        let mut buffer = std::mem::take(&mut self.resources.fill);
        match memory.slice_mut(address, length) {
            Some(range) => pattern::fill(range, pattern),
            None => {
                buffer.resize(length, 0);
                repeat(pattern, &mut buffer);
                memory.write(address, &buffer);
            }
        }
        self.fills += 1;
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut().filter(|_| !held) {
            let filled = match memory.slice(address, length) {
                Some(range) => range,
                None => &buffer[..],
            };
            if let Err(error) = hardware.filled(address, filled) {
                log::error!("the GPU could not clear a buffer, {error}");
            }
            hardware.watch_filled(memory);
        }
        self.resources.fill = buffer;
    }

    /// DisplayTransfer, copies a rectangle between buffers, converting format
    /// and tiling on the way
    pub fn display_transfer<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        input_paddr: u32,
        output_paddr: u32,
        input_dimensions: u32,
        output_dimensions: u32,
        flags: u32,
    ) {
        let output_bytes = (output_dimensions & 0xFFFF) * (output_dimensions >> 16) * ColorFormat::from_raw((flags >> 12) & 7).bytes_per_pixel() as u32;
        let output = output_paddr..output_paddr.saturating_add(output_bytes);
        if self.right_eye.transferred(memory.translate(input_paddr), output.clone()) {
            // its draws were left out for the right eye's: the screen keeps the picture it has
            log::debug!("display transfer to the left eye of a picture left undrawn for the right eye's left out");
            self.frame_skip.transfer_left_out(output);
            return;
        }
        if !self.right_eye_shown && self.framebuffers[0].is_right_buffer(output_paddr) {
            log::debug!("display transfer into the right eye's buffer 0x{output_paddr:08X} left out, nothing shows it");
            return;
        }
        let input_width = input_dimensions & 0xFFFF;
        let input_height = input_dimensions >> 16;

        // flag layout, from the transfer engine's register
        //   bit 0         flip the input vertically
        //   bit 1         linear to tiled, tiled to linear w/o it
        //   bit 2         crop the input's lines to the output's width
        //   bit 3         raw copy, no format conversion
        //   bit 5         keep the layout, tiled or linear on both sides
        //   bits 8 to 10  input color format
        //   bits 12 to 14 output color format
        //   bits 24 to 25 downscale
        let flip_vertically = flags & 1 != 0;
        let input_linear = flags & (1 << 1) != 0;
        let output_tiled = input_linear != (flags & (1 << 5) != 0);
        let input_format = ColorFormat::from_raw((flags >> 8) & 7);
        let output_format = ColorFormat::from_raw((flags >> 12) & 7);
        let downscale = (flags >> 24) & 3;

        let input_bpp = input_format.bytes_per_pixel();
        let output_bpp = output_format.bytes_per_pixel();

        let (scale_x, scale_y) = match downscale {
            1 => (2u32, 1u32),
            2 => (2, 2),
            _ => (1, 1),
        };
        // the output's size counts input pixels, a downscale shrinks it
        let output_width = (output_dimensions & 0xFFFF) / scale_x;
        let output_height = (output_dimensions >> 16) / scale_y;

        let copy_width = output_width.min(input_width / scale_x);
        let copy_height = output_height.min(input_height / scale_y);

        // flipped and cropped, the console starts the output as many bytes later as the cropped lines take, all but the last one
        // titles count on it, Tales of the Abyss hands it its framebuffers that much earlier
        let crop = flags & (1 << 2) != 0;
        let skew = if flip_vertically && crop {
            input_width.saturating_sub(output_dimensions & 0xFFFF) * output_height.saturating_sub(1) * output_bpp as u32
        } else {
            0
        };
        let output_paddr = output_paddr.wrapping_add(skew);
        let top = self.framebuffers[0].is_left_buffer(output_paddr);
        let filled = output_paddr..output_paddr.saturating_add(output_width.saturating_mul(output_height).saturating_mul(output_bpp as u32));
        if self.frame_skip.skips_transfer(memory.translate(input_paddr), filled, top) {
            return;
        }
        let (input_base, output_base) = (memory.translate(input_paddr), memory.translate(output_paddr));

        log::debug!(
            "display transfer: 0x{input_paddr:08X} {input_width}x{input_height} \
             {input_format:?} {} -> 0x{output_paddr:08X} {output_width}x{output_height} \
             {output_format:?} {} (flags 0x{flags:08X})",
            if input_linear { "linear" } else { "tiled" },
            if output_tiled { "tiled" } else { "linear" },
        );

        // the bottom screen's buffer, and whether this picture of it is the bottom layer's
        let to_bottom = bottom_layer::feeds_bottom_screen(output_width, output_height, output_tiled);
        let layer = &mut self.bottom_layer;
        let keep_alpha = to_bottom && layer.on && layer.patched;
        if to_bottom {
            layer.target = Some(input_base);
            layer.drew_button = false;
            layer.patched = false;
            layer.ready = false;
        }
        // what the host GPU drew it transfers itself, keeping the output
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            let transfer = raster::hardware::Transfer {
                input: input_base,
                output: output_base,
                input_width,
                input_height,
                output_width,
                output_height,
                copy: (copy_width, copy_height),
                scale: (scale_x, scale_y),
                flip: flip_vertically,
                input_linear,
                output_tiled,
                input_format,
                output_format,
                keep_alpha,
            };
            match hardware.display_transfer(memory, &transfer) {
                Ok(true) => {
                    log::debug!("display transfer from 0x{input_paddr:08X} on the GPU");
                    self.transfers += 1;
                    self.bottom_layer.ready = keep_alpha;
                    return;
                }
                Ok(false) => log::debug!("display transfer from 0x{input_paddr:08X} on the CPU"),
                Err(error) => log::error!("the GPU could not transfer a buffer, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = keep_alpha;
        // four bytes a pixel covers every format either side uses
        self.sync_memory(memory, input_base, input_width * input_height * 4);
        self.sync_memory(memory, output_base, output_width * output_height * 4);
        if copy_width == 0 || copy_height == 0 {
            return;
        }

        let mut input = vec![0u8; (input_width * input_height) as usize * input_bpp];
        memory.read(input_base, &mut input);
        let mut output = vec![0u8; (output_width * output_height) as usize * output_bpp];
        // keep whatever was already there outside the copied rectangle
        memory.read(output_base, &mut output);

        // halving a tiled RGBA8 buffer into another (titles do it to a frame every frame for their effects) goes a tile at a time
        let whole_tiles = [copy_width, copy_height, input_width, output_width].iter().all(|n| n % 8 == 0);
        if input_format == ColorFormat::Rgba8
            && output_format == ColorFormat::Rgba8
            && !input_linear
            && output_tiled
            && !flip_vertically
            && (scale_x, scale_y) == (2, 2)
            && whole_tiles
            && copy_width * 2 <= input_width
            && copy_height * 2 <= input_height
        {
            halve_tiles(&input, input_width, &mut output, output_width, (copy_width, copy_height));
            memory.write(output_base, &output);
            self.transfers += 1;
            return;
        }

        let trace_pixels = std::env::var("ZAKURO_TRACE_PIXELS").is_ok();
        let mut distinct = std::collections::HashSet::new();

        // the input's rows get read from the first, a flip writes them from the output's last row up
        for y in 0..copy_height {
            let out_y = if flip_vertically { output_height - 1 - y } else { y };
            for x in 0..copy_width {
                let dst = if output_tiled {
                    morton(x, out_y, output_width, output_bpp)
                } else {
                    (out_y * output_width + x) as usize * output_bpp
                };
                if dst + output_bpp > output.len() {
                    continue;
                }

                // a downscale averages each 2x1 or 2x2 block
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for dy in 0..scale_y {
                    for dx in 0..scale_x {
                        let src_x = x * scale_x + dx;
                        let src_y = y * scale_y + dy;
                        let src = if input_linear {
                            (src_y * input_width + src_x) as usize * input_bpp
                        } else {
                            morton(src_x, src_y, input_width, input_bpp)
                        };
                        if src + input_bpp > input.len() {
                            continue;
                        }
                        let sample = input_format.decode(&input[src..src + input_bpp]);
                        for (total, value) in sum.iter_mut().zip(sample) {
                            *total += value as u32;
                        }
                        count += 1;
                    }
                }
                if count == 0 {
                    continue;
                }
                let pixel = sum.map(|total| ((total + count / 2) / count) as u8);
                if trace_pixels {
                    distinct.insert(pixel);
                }
                output_format.encode(pixel, &mut output[dst..dst + output_bpp]);
            }
        }
        if trace_pixels {
            log::debug!(
                "display transfer input 0x{input_paddr:08X}: {} distinct pixel(s), sample {:?}",
                distinct.len(),
                distinct.iter().take(5).collect::<Vec<_>>()
            );
        }

        memory.write(output_base, &output);
        self.transfers += 1;
    }

    /// TextureCopy, a raw byte copy w/ a stride, no format conversion
    pub fn texture_copy<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        input_paddr: u32,
        output_paddr: u32,
        size: u32,
        input_gap: u32,
        output_gap: u32,
    ) {
        let input_width = (input_gap & 0xFFFF) * 16;
        let input_skip = (input_gap >> 16) * 16;
        // every line and the gaps between them
        let span = |width: u32, skip: u32| if width == 0 { size } else { size + size.div_ceil(width) * skip };
        let (input, output) = (memory.translate(input_paddr), memory.translate(output_paddr));
        let output_width = (output_gap & 0xFFFF) * 16;
        let output_skip = (output_gap >> 16) * 16;

        // tiles of a buffer the GPU keeps whole into others of it, see Hardware::set_held
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.copied((input, span(input_width, input_skip)), (output, span(output_width, output_skip)));
            let lines = match (input_width, output_width) {
                (0, _) | (_, 0) => Some((0, 0, 0)),
                (a, b) if a == b => Some((a, input_skip, output_skip)),
                _ => None,
            };
            if let Some(lines) = lines {
                match hardware.held_copy(memory, input, output, size, lines) {
                    Ok(true) => {
                        self.transfers += 1;
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => log::error!("the GPU could not copy inside a buffer it keeps, {error}"),
                }
            }
        }

        #[cfg(feature = "vulkan")]
        if let Some(tone) = self.tone.filter(|tone| (input_paddr, output_paddr, size) == (tone.input, tone.output, tone.size) && input_skip == 0) {
            // a line is at least 16 bytes, so the least a title can say is a little over 0:
            // below 1/256 of the way no colour channel moves a level
            let strength = if tone.faded && input_width != 0 { (input_width as f32 / size as f32).min(1.0) } else { 1.0 };
            let strength = if strength < 1.0 / 256.0 { 0.0 } else { strength };
            log::debug!("tone at 0x{input_paddr:08X}, strength {strength:.3}");
            let tone = tone.at(strength);
            // nothing to lay over the scene: it stays as it is, and the GPU is spared the work
            let unchanged = tone.lift == 0.0 && tone.bloom == 0.0 && [tone.gain, tone.contrast, tone.saturation] == [1.0; 3];
            let applied = match self.resources.hardware.as_mut().map(|hardware| if unchanged { Ok(true) } else { hardware.tone(memory, input, size, &tone) }) {
                Some(Ok(applied)) => applied,
                Some(Err(error)) => {
                    log::error!("the GPU could not brighten the scene, {error}");
                    false
                }
                None => false,
            };
            // the title's glow is left out all the same, so say once that nothing stands in
            static UNTONED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !applied && !UNTONED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::warn!("no scene on the GPU at 0x{input_paddr:08X} to lay the bloom and tone over, where the title's glow is left out");
            }
        }

        // a copy onto itself, line for line, changes no byte: the marker an enhancement can make
        // for the tone above, and nothing else to do
        if input_paddr == output_paddr && input_gap == output_gap {
            self.transfers += 1;
            return;
        }

        // whole tiles of a color buffer the host GPU drew it copies itself, see Hardware::tile_copy
        // with ZAKURO_GPU_TILE_OPS that goes first, a copy inside one buffer stays in it instead of making a second one over its memory
        #[cfg(feature = "vulkan")]
        let tiles = raster::hardware::TileCopy {
            input,
            output,
            size,
            input_line: (input_width, input_skip),
            output_line: (output_width, output_skip),
        };
        #[cfg(feature = "vulkan")]
        let tiles_first = self.resources.hardware.as_ref().is_some_and(|hardware| hardware.gpu_tile_ops());
        #[cfg(feature = "vulkan")]
        if tiles_first && self.tile_copy(memory, &tiles) {
            return;
        }

        // lines of whole tiles out of a buffer the host GPU drew, into a dense
        // output or one laid out as the input, are a rectangle of it, see
        // Hardware::strided_texture_copy
        #[cfg(feature = "vulkan")]
        // experiment 262144: strided copies are left to tile_copy and the CPU, as before patch 0005 (D3), for A/B
        // (a zero output width is one run whatever the skip, as the CPU copies it)
        if input_skip != 0
            && ((output_skip == 0 && (output_width == 0 || output_width == input_width))
                || (output_skip == input_skip && output_width == input_width))
            && EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed) & 262144 == 0
        {
            if let Some(hardware) = self.resources.hardware.as_mut() {
                match hardware.strided_texture_copy(memory, input, output, size, (input_width, input_skip, output_skip)) {
                    Ok(true) => {
                        log::debug!("texture copy: 0x{input_paddr:08X} -> 0x{output_paddr:08X} size 0x{size:X} line 0x{input_width:X} skip 0x{input_skip:X} strided on the GPU");
                        self.transfers += 1;
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => log::error!("the GPU could not copy a texture, {error}"),
                }
            }
        }

        // one contiguous run out of a buffer the host GPU drew stays on the
        // GPU, at the render scale, see Hardware::texture_copy
        #[cfg(feature = "vulkan")]
        if input_skip == 0 && output_skip == 0 {
            if let Some(hardware) = self.resources.hardware.as_mut() {
                match hardware.texture_copy(memory, input, output, size) {
                    Ok(true) => {
                        log::debug!("texture copy: 0x{input_paddr:08X} -> 0x{output_paddr:08X} size 0x{size:X} on the GPU");
                        self.transfers += 1;
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => log::error!("the GPU could not copy a texture, {error}"),
                }
            }
        }

        #[cfg(feature = "vulkan")]
        if !tiles_first && self.tile_copy(memory, &tiles) {
            return;
        }

        self.sync_memory(memory, input, span(input_width, input_skip));
        self.sync_memory(memory, output, span(output_width, output_skip));

        log::debug!(
            "texture copy: 0x{input_paddr:08X} -> 0x{output_paddr:08X} size 0x{size:X} in {input_width}+{input_skip} out {output_width}+{output_skip}"
        );

        let (mut src, mut dst) = (input, output);

        // a zero width means one contiguous run
        if input_width == 0 || output_width == 0 {
            let mut buffer = vec![0u8; size as usize];
            memory.read(src, &mut buffer);
            memory.write(dst, &buffer);
            self.transfers += 1;
            return;
        }

        let mut remaining = size;
        let chunk = input_width.min(output_width);
        let mut buffer = vec![0u8; chunk as usize];
        while remaining >= chunk && chunk > 0 {
            memory.read(src, &mut buffer);
            memory.write(dst, &buffer);
            src += input_width + input_skip;
            dst += output_width + output_skip;
            remaining -= chunk;
        }
        // and what is left of a line, all of the copy where the line is longer: Echoes pads
        // its glow buffer with 0xF00 bytes copied in lines of 0xF000
        if remaining > 0 {
            let rest = &mut buffer[..remaining as usize];
            memory.read(src, rest);
            memory.write(dst, rest);
        }
        self.transfers += 1;
    }

    /// a texture copy of whole tiles done on the host's GPU, says if it was
    #[cfg(feature = "vulkan")]
    fn tile_copy<M: GpuMemory>(&mut self, memory: &mut M, copy: &raster::hardware::TileCopy) -> bool {
        let Some(hardware) = self.resources.hardware.as_mut() else { return false };
        match hardware.tile_copy(memory, copy) {
            Ok(true) => {
                self.transfers += 1;
                true
            }
            Ok(false) => false,
            Err(error) => {
                log::error!("the GPU could not copy a texture, {error}");
                false
            }
        }
    }

    // command lists

    /// walks a command list, applying its register writes and sending any draw it triggers to the software rasterizer
    pub fn process_command_list<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        paddr: u32,
        size: u32,
    ) {
        let start = std::time::Instant::now();
        self.resources.textures.begin_list();
        // a picture left undrawn takes no vertex work ahead either
        if self.resources.hands_out() && memory.writes().is_some() && !self.frame_skip.skipping() {
            self.scout(memory, paddr, size);
        }
        self.run_command_list(memory, renderer, paddr, size);
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            hardware.flush_draws();
        }
        // work the real walk didn't take is left undone, or finishes on its own where a thread started on it
        self.ahead.clear();
        self.resources.textures.drop_prefetched();
        self.busy += start.elapsed();
    }

    /// walks a command list ahead of the real walk, on a copy of the registers, shader units and fixed attributes,
    /// reading each draw's vertices and handing them to other threads to shade, clip and place on the screen
    /// the real walk takes that work at the same draw when it finds the draw like the walk ahead saw it,
    /// so the threads shade while it goes on thru the list (see raster::hand_out)
    /// the copy draws nothing and writes no memory, the tables it keeps only move their index registers on like the real ones do
    fn scout<M: GpuMemory>(&mut self, memory: &mut M, paddr: u32, size: u32) {
        let mut scout = self.scout.take().unwrap_or_else(|| Box::new(Gpu { scouting: true, ..Gpu::new() }));
        scout.internal.copy_from_slice(&self.internal);
        scout.vertex_shader.clone_from(&self.vertex_shader);
        scout.geometry_shader.clone_from(&self.geometry_shader);
        scout.fixed_attributes = self.fixed_attributes;
        scout.fixed_attribute_staging = self.fixed_attribute_staging;
        scout.fixed_attribute_words = self.fixed_attribute_words;
        scout.immediate.attributes = self.immediate.attributes;
        scout.immediate.next_attribute = self.immediate.next_attribute;
        scout.immediate.vertices.clear();
        // the walk ahead reads textures for the real walk's cache, see
        // raster::prefetch_textures; it draws nothing, so nothing else of
        // the cache changes
        std::mem::swap(&mut scout.resources.textures, &mut self.resources.textures);
        scout.run_command_list(memory, &mut SoftwareRenderer::default(), paddr, size);
        std::mem::swap(&mut scout.resources.textures, &mut self.resources.textures);
        std::mem::swap(&mut self.ahead, &mut scout.ahead);
        self.scout = Some(scout);
    }

    /// draws on the host's GPU from now on instead of in software, and says which GPU that is
    /// scale is how many times the console's res it draws at, for sharper pictures
    /// on the device of a Vulkan presenter (when it gives one) the screens get shown straight from the images drawn
    /// the compiled pipelines are kept for the next time the game w/ the given title id runs
    #[cfg(feature = "vulkan")]
    pub fn enable_hardware_renderer(
        &mut self,
        scale: u32,
        device: Option<std::sync::Arc<SharedDevice>>,
        title: Option<u64>,
    ) -> Result<String, String> {
        let kept = title.and_then(raster::hardware::pipeline_cache);
        let mut hardware = match device {
            Some(device) => raster::hardware::Hardware::with_device(device, true, kept)?,
            None => raster::hardware::Hardware::with_device(std::sync::Arc::new(raster::hardware::own_device()?), false, kept)?,
        };
        hardware.set_squeezed(self.squeezed.clone());
        hardware.set_held(self.held.clone());
        hardware.set_dead_colors(self.dead_colors.clone());
        let scale = hardware.set_scale(scale);
        hardware.set_half_bottom(self.half_res_bottom)?;
        let shaded = if hardware.shades() { "" } else { ", vertices shaded on the CPU," };
        let direct = if hardware.direct() { ", shown straight from the GPU," } else { "" };
        let name = format!("{} at {scale}x{shaded}{direct}", hardware.name());
        self.resources.hardware = Some(hardware.into());
        Ok(name)
    }

    /// draws on the host's GPU through OpenGL ES rather than Vulkan, in a
    /// context of its own, the pictures read back for the presenter to show.
    /// what only the Vulkan renderer does is off, see raster::host_gpu.
    #[cfg(feature = "gles")]
    pub fn enable_gles_renderer(&mut self, scale: u32) -> Result<String, String> {
        let mut gpu = raster::host_gpu::HostGpu::from(raster::gles::Gles::new()?);
        let scale = gpu.set_scale(scale);
        let name = format!("{} at {scale}x, vertices shaded on the CPU", gpu.name());
        self.resources.hardware = Some(gpu);
        Ok(name)
    }

    /// draws at another scale from now on, with the title running on: what
    /// the host's GPU drew comes down into memory, the renderer goes, and one
    /// at the new scale starts on the device given, making its surfaces again
    /// from memory as after a saved state's load. half_bottom: see
    /// set_half_res_bottom. says the new renderer's name. when it can't
    /// start, the old scale starts again and the error says so.
    #[cfg(feature = "vulkan")]
    pub fn restart_hardware_renderer<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        scale: u32,
        half_bottom: bool,
        device: Option<std::sync::Arc<SharedDevice>>,
        title: Option<u64>,
    ) -> Result<String, String> {
        let Some(old_scale) = self.resources.hardware.as_ref().map(|hardware| hardware.scale()) else {
            return Err("the 3D isn't drawn on the GPU, so its resolution can't change".into());
        };
        // its surfaces are made at the scale it started with, and it is the
        // one renderer of the process (Gles::new)
        #[cfg(feature = "gles")]
        if matches!(self.resources.hardware, Some(raster::host_gpu::HostGpu::Gles(_))) {
            return Err("OpenGL ES keeps the resolution the game started with, the new one is used when the game starts again".into());
        }
        self.write_back_all(memory);
        self.forget_drawing();
        // the old renderer goes first: its drop waits for the GPU and saves
        // the pipelines it compiled, which the new one reads
        self.resources.hardware = None;
        self.half_res_bottom = half_bottom;
        self.enable_hardware_renderer(scale, device.clone(), title).map_err(|error| match self.enable_hardware_renderer(old_scale, device, title) {
            Ok(_) => format!("the GPU could not draw at {scale}x ({error}), so it draws at {old_scale}x again"),
            Err(again) => format!("the GPU could not draw at {scale}x ({error}) nor at {old_scale}x again ({again}), so the 3D is drawn on the CPU"),
        })
    }

    /// pre-translate extracted Build vertex shaders (`vertex.txt` + `*.pica`) into SPIR-V modules
    /// and flush `vk::PipelineCache` before gameplay starts.
    #[cfg(feature = "vulkan")]
    pub fn prewarm_vertex_shaders(&mut self, dir: &std::path::Path) -> usize {
        self.resources
            .hardware
            .as_mut()
            .map_or(0, |hw| hw.prewarm_vertex_shaders(dir))
    }

    /// change the hardware renderer's internal resolution scale (1x..=8x) before it draws anything, and say which it draws at.
    /// restart_hardware_renderer changes it w/ the title running.
    #[cfg(feature = "vulkan")]
    pub fn set_resolution_scale(&mut self, scale: u32) -> u32 {
        self.resources
            .hardware
            .as_mut()
            .map_or(1, |hw| hw.set_scale(scale))
    }

    /// return `(translated_vertex_shaders, total_vulkan_pipelines)` for telemetry.
    #[cfg(feature = "vulkan")]
    pub fn vulkan_stats(&self) -> (usize, usize) {
        self.resources
            .hardware
            .as_ref()
            .map_or((0, 0), |hw| (hw.translations(), hw.total_pipelines()))
    }

    /// persist the Vulkan pipeline cache to disk immediately.
    #[cfg(feature = "vulkan")]
    pub fn save_pipeline_cache(&self) {
        if let Some(hw) = self.resources.hardware.as_ref() {
            hw.flush_pipeline_cache();
        }
    }

    /// draws the texture pack's pictures in place of the textures they replace, or no pack's
    /// only the host's GPU draws them, so a pack waits for enable_hardware_renderer, and says if it's drawn
    pub fn set_texture_pack(&mut self, pack: Option<std::sync::Arc<pack::Pack>>) -> bool {
        #[cfg(feature = "vulkan")]
        let pack = pack.filter(|_| self.resources.hardware.is_some());
        #[cfg(not(feature = "vulkan"))]
        let pack = pack.filter(|_| false);
        let drawn = pack.is_some();
        self.resources.textures.set_pack(pack);
        drawn
    }

    /// is the 3D drawn on the host's GPU (enable_hardware_renderer worked) instead of in software
    pub fn draws_on_gpu(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if self.resources.hardware.is_some() {
            return true;
        }
        false
    }

    /// whether set_multisampling asked for other samples since the renderer was made, which only a new one draws with.
    #[cfg(feature = "vulkan")]
    pub fn multisampling_changed(&self) -> bool {
        self.resources.hardware.as_ref().is_some_and(|hardware| hardware.multisampling() != multisampling_wanted())
    }

    /// the copy that marks where a title's 3D scene is brightened, from the next one on,
    /// none to stop.
    /// the buffers, by address and width, a title draws twice as wide as the screen and
    /// halves itself; above 1x the host's GPU draws them at half the scale across, so the
    /// title's halving lands on the screen's own pixels instead of averaging two of them.
    pub fn set_squeezed(&mut self, buffers: Vec<(u32, u32)>) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.set_squeezed(buffers.clone());
        }
        self.squeezed = buffers;
    }

    /// the buffers a title works on a tile at a time, which the host's GPU keeps on itself
    /// whole (address, length in bytes, width in pixels), see enhancements::held.
    pub fn set_held(&mut self, regions: Vec<(u32, u32, u32)>) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.set_held(regions.clone());
        }
        self.held = regions;
    }

    /// the depth buffers, by address, over which color the GPU drew is dead once they are looked
    /// up, see enhancements::dead_colors.
    pub fn set_dead_colors(&mut self, depth_buffers: Vec<u32>) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.set_dead_colors(depth_buffers.clone());
        }
        self.dead_colors = depth_buffers;
    }

    pub fn set_tone(&mut self, tone: Option<ToneCopy>) {
        self.tone = tone;
    }

    /// are the screens the host's GPU draws shown straight from it by a presenter sharing its device, see screen_image
    pub fn shows_directly(&self) -> bool {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            return hardware.direct();
        }
        false
    }

    /// where a screen's picture is on the GPU, for a presenter sharing the device to draw it straight from,
    /// w/ the batch that drew it submitted
    pub fn screen_image(&mut self, screen: ScreenRef) -> Option<GpuScreen> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.screen_image(screen) {
                Ok(image) => return image,
                Err(error) => log::error!("the GPU could not show a screen, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    /// draws a picture in between each two of the title's own from now on (see interpolation) or stops, and says if it does
    /// the in between pictures get shown straight from the host's GPU by a presenter sharing its device
    pub fn set_interpolation(&mut self, on: bool) -> bool {
        let on = on && self.shows_directly();
        if !on {
            self.set_twins(false);
        }
        self.interpolation = on.then(Default::default);
        on
    }

    /// whether frame interpolation is on
    pub fn interpolates(&self) -> bool {
        self.interpolation.is_some()
    }

    /// draws the bottom screen at half the resolution where that is 2x or 4x, see
    /// raster::hardware::bottom_scale, or at the whole one.
    pub fn set_half_res_bottom(&mut self, on: bool) {
        self.half_res_bottom = on;
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.set_half_bottom(on) {
                log::error!("the GPU could not bring the bottom screen back to the whole resolution, {error}");
            }
        }
    }

    /// draws the in between pictures from the next draw on, while the title keeps drawing a picture every other refresh, or stops
    pub fn set_twins(&mut self, twins: bool) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.set_twins(twins && self.interpolation.is_some());
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = twins;
    }

    /// an emulated refresh ended, independently of frame interpolation.
    pub fn refresh_done(&mut self) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            hardware.refresh_done();
        }
    }

    /// the title's frame is done, its draws are the ones the next frame's match, plus how they matched the frame b4's
    pub fn frame_done(&mut self) -> Option<Matches> {
        self.interpolation.as_mut().map(interpolation::Interpolation::frame_done)
    }

    /// where the picture between a screen's picture and the one b4 is, like screen_image has the screen's, none when there's none
    pub fn between_image(&mut self, screen: ScreenRef) -> Option<GpuScreen> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.between_image(screen) {
                Ok(image) => return image,
                Err(error) => log::error!("the GPU could not show a picture in between, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    /// a screen's picture or the in between one, upright RGBA like the screen shows it, plus the scale it's at,
    /// read back from the GPU showing the screens for saving it, it waits for the GPU
    pub fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            return hardware.upright_picture(screen, between);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (screen, between);
        None
    }

    /// how many times the console's res the host's GPU draws at, 1 when drawing in software
    pub fn scale(&self) -> u32 {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_ref() {
            return hardware.scale();
        }
        1
    }

    /// the newest picture the host's GPU drew for a screen's buffer, at the scale it draws at,
    /// while guest memory still holds the same picture
    /// size is the pixels of a row the screen shows and its rows, stride the pixels a row takes in memory
    pub fn scaled_screen(&mut self, addr: u32, size: (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            return hardware.screen(addr, size, stride, format, guest);
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (addr, size, stride, format, guest);
        None
    }

    /// a screen's picture upright, RGBA like the screen shows it, plus the scale it's at, once the GPU finished it
    pub fn scaled_picture(&mut self, screen: ScreenRef) -> Option<Picture> {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            match hardware.picture(screen) {
                Ok(picture) => return picture,
                Err(error) => log::error!("the GPU could not show a screen, {error}"),
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = screen;
        None
    }

    /// makes guest memory right over a range something other than a draw is about to read or write,
    /// the host GPU keeps what it draws till then
    pub fn sync_memory<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.sync(memory, addr, len) {
                log::error!("the GPU could not write back a buffer, {error}");
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (memory, addr, len);
    }

    /// makes guest memory hold what the host GPU drew of the depth buffers over a range, for the CPU reading there
    /// the CPU reads color buffers as memory holds them
    pub fn sync_depth<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) {
        #[cfg(feature = "vulkan")]
        if let Some(hardware) = self.resources.hardware.as_mut() {
            if let Err(error) = hardware.sync_depth(memory, addr, len) {
                log::error!("the GPU could not write back a buffer, {error}");
            }
        }
        #[cfg(not(feature = "vulkan"))]
        let _ = (memory, addr, len);
    }

    fn run_command_list<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        paddr: u32,
        size: u32,
    ) {
        // into the last list's buffer, a list a few times a frame (big when draws upload their uniforms) would get a new block each time
        let mut words = std::mem::take(&mut self.resources.words);
        read_command_buffer(memory, paddr, size, &mut words);
        // buffers jump into each other, and a buffer jumping to itself would never end, real lists stay way below this
        let mut jumps = 0u32;
        self.pending_jump = None;

        let mut index = 0usize;
        while index + 1 < words.len() {
            let data = words[index];
            let header = words[index + 1];
            index += 2;

            let register = (header & 0xFFFF) as usize;
            let mask = (header >> 16) & 0xF;
            let extra = ((header >> 20) & 0xFF) as usize;
            let consecutive = header & 0x8000_0000 != 0;

            // no real PICA register lives anywhere near this index (the whole internal file is 0x300 words),
            // seeing one would mean a desync in the parsing above
            if register >= self.internal.len() {
                log::debug!(
                    "command list stops at word {}/{}: register 0x{register:04X} is out of range",
                    index - 2,
                    words.len()
                );
                break;
            }

            // a list cut short ends with the words it has
            let burst = &words[index..(index + extra).min(words.len())];
            self.run_command(memory, renderer, register, mask, consecutive, data, burst);
            index += burst.len();

            // each command is padded so its total length (the base pair plus extra words) is a multiple of two,
            // an odd extra needs one more word to get there, an even one already is
            if !extra.is_multiple_of(2) {
                index += 1;
            }
            index = index.min(words.len());

            // a jump replaces the list being executed
            if let Some((address, size)) = self.pending_jump.take() {
                jumps += 1;
                if jumps > 0x10000 {
                    log::warn!("command list jumps more than {jumps} times; stopping");
                    break;
                }
                read_command_buffer(memory, address, size, &mut words);
                index = 0;
            }
        }
        self.resources.words = words;

        self.flush_immediate(memory);
        self.command_lists += 1;
    }

    /// one command, its first word and the burst after it, all to one register or on thru the ones after it
    /// what titles send most (runs of state and runs for one of the ports) goes in one go, anything else a write at a time
    /// lists are mostly these, and a write at a time took longer than the rest of the list
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn run_command<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        mask: u32,
        consecutive: bool,
        first: u32,
        burst: &[u32],
    ) {
        // the registers from the first on that only hold state take their words right here
        let plain = PLAIN_UNTIL[register] as usize - register;
        if plain > 0 {
            self.flush_immediate(memory);
            let bits = BYTE_MASKS[mask as usize];
            if !consecutive {
                // each word writes the same bytes, the last one's stay
                let value = burst.last().copied().unwrap_or(first);
                let slot = &mut self.internal[register];
                *slot = (*slot & !bits) | (value & bits);
                return;
            }
            let count = plain.min(burst.len() + 1);
            let slots = &mut self.internal[register..register + count];
            slots[0] = (slots[0] & !bits) | (first & bits);
            for (slot, &value) in slots[1..].iter_mut().zip(burst) {
                *slot = (*slot & !bits) | (value & bits);
            }
            // whatever the burst runs on into goes a write at a time
            for (i, &value) in burst.iter().enumerate().skip(count - 1) {
                self.write_internal(memory, renderer, register + 1 + i, value, mask);
            }
            return;
        }
        if mask == 0xF && self.write_port(memory, renderer, register, consecutive, first, burst) {
            return;
        }
        self.write_internal(memory, renderer, register, first, mask);
        for (i, &value) in burst.iter().enumerate() {
            let target = if consecutive { register + 1 + i } else { register };
            self.write_internal(memory, renderer, target, value, mask);
        }
    }

    /// a command writing whole words that all go to one port (a shader unit's float uniforms,
    /// program or operand descriptors, or one of the tables) taken as one run, false when it isn't one
    /// a float uniform upload can start at the index register and run on into the data registers,
    /// and only the last of several words to the index counts
    fn write_port<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        consecutive: bool,
        first: u32,
        burst: &[u32],
    ) -> bool {
        let last = if consecutive { register + burst.len() } else { register };
        let words = || std::iter::once(&first).chain(burst);
        match register {
            REG_VS_BLOCK..=REG_VS_BLOCK_END | REG_GS_BLOCK..=REG_GS_BLOCK_END => {
                let vertex = register >= REG_VS_BLOCK;
                let block = if vertex { REG_VS_BLOCK } else { REG_GS_BLOCK };
                let (offset, end) = (register - block, last - block);
                match offset {
                    SHADER_UNIFORM_INDEX if !consecutive => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.set_float_uniform_index(burst.last().copied().unwrap_or(first));
                    }
                    SHADER_UNIFORM_INDEX if end <= SHADER_UNIFORM_DATA_END => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.set_float_uniform_index(first);
                        unit.upload_float_uniforms(burst);
                    }
                    SHADER_UNIFORM_DATA..=SHADER_UNIFORM_DATA_END if end <= SHADER_UNIFORM_DATA_END => {
                        self.flush_immediate(memory);
                        let (unit, _) = self.units(vertex);
                        unit.upload_float_uniform(first);
                        unit.upload_float_uniforms(burst);
                    }
                    SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END if end <= SHADER_PROGRAM_DATA_END => {
                        self.flush_immediate(memory);
                        // like in write_internal, the geometry unit takes the vertex shader's program and descriptors too
                        let mirror = vertex && self.internal[REG_VS_COM_MODE] & 1 == 0;
                        let (unit, other) = self.units(vertex);
                        unit.upload_program(first);
                        unit.upload_program_words(burst);
                        if mirror {
                            other.upload_program(first);
                            other.upload_program_words(burst);
                        }
                        if vertex {
                            for &word in words() {
                                renderer.upload_shader_code(word);
                            }
                        }
                    }
                    SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END if end <= SHADER_DESCRIPTOR_DATA_END => {
                        self.flush_immediate(memory);
                        let mirror = vertex && self.internal[REG_VS_COM_MODE] & 1 == 0;
                        let (unit, other) = self.units(vertex);
                        for &word in words() {
                            unit.upload_descriptor(word);
                            if mirror {
                                other.upload_descriptor(word);
                            }
                            if vertex {
                                renderer.upload_shader_operand_descriptor(word);
                            }
                        }
                    }
                    _ => return false,
                }
            }
            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END if last <= lighting::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                self.resources.light_tables.write_all(&mut self.internal, [std::slice::from_ref(&first), burst]);
            }
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END if last <= proctex::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                for &word in words() {
                    self.resources.proctex_tables.write(&mut self.internal, word);
                }
            }
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END if last <= fog::REG_TABLE_DATA_END => {
                self.flush_immediate(memory);
                for &word in words() {
                    self.resources.fog_table.write(&mut self.internal, word);
                }
            }
            _ => return false,
        }
        // the registers keep the last word each took, nothing the ports do reads them
        if consecutive {
            self.internal[register] = first;
            self.internal[register + 1..=last].copy_from_slice(burst);
        } else {
            self.internal[register] = burst.last().copied().unwrap_or(first);
        }
        true
    }

    /// the vertex shader unit and the geometry one, or the other way round
    fn units(&mut self, vertex: bool) -> (&mut shader::ShaderUnit, &mut shader::ShaderUnit) {
        if vertex {
            (&mut self.vertex_shader, &mut self.geometry_shader)
        } else {
            (&mut self.geometry_shader, &mut self.vertex_shader)
        }
    }

    /// decodes the programs a draw runs
    /// the geometry unit gets the vertex shader's uploads too, and decoding hashes a whole program,
    /// so it's left alone while the geometry stage is off
    fn prepare_shaders(&mut self) {
        self.vertex_shader.prepare();
        if self.internal[REG_GEOSTAGE_CONFIG] & 0x3 == 2 {
            self.geometry_shader.prepare();
        }
    }

    /// draws any immediate mode vertices still waiting, every write except the attribute data asks, and there rarely are any
    #[inline]
    fn flush_immediate<M: GpuMemory>(&mut self, memory: &mut M) {
        if !self.immediate.vertices.is_empty() {
            self.draw_immediate(memory);
        }
    }

    /// draws what the registers describe, the vertices of the arrays in order or the ones the index buffer picks
    /// kept out of write_internal, where every write paid for the stack a draw needs
    #[inline(never)]
    fn draw<M: GpuMemory>(&mut self, memory: &mut M, renderer: &mut dyn Renderer, indexed: bool) {
        if self.scouting {
            raster::prefetch_textures(&self.internal, memory, &mut self.resources.textures);
            self.prepare_shaders();
            let handed = raster::hand_out(
                &self.internal,
                &self.vertex_shader,
                &self.geometry_shader,
                &self.fixed_attributes,
                memory,
                &mut self.resources,
                indexed,
            );
            if let Some(handed) = &handed {
                handed.start();
            }
            self.ahead.push_back(handed);
            return;
        }
        if self.skips_draw(memory) {
            self.ahead.pop_front();
            return;
        }
        self.draw_calls += 1;
        renderer.draw(DrawCall {
            indexed,
            registers: &self.internal,
        });
        let layer = self.prepare_bottom_draw(memory);
        self.prepare_shaders();
        let handed = self.ahead.pop_front().flatten();
        if let Some(handed) = &handed {
            raster::help(handed, self.ahead.iter().flatten());
        }
        // frame interpolation draws it again in between, where it moved
        let geometry = self.internal[REG_GEOSTAGE_CONFIG] & 0x3 == 2;
        let twins = self.resources.twins();
        let between = match self.interpolation.as_mut() {
            Some(interpolation) => interpolation.draw(&self.internal, &self.vertex_shader, geometry.then_some(&self.geometry_shader), twins),
            None => None,
        };
        self.resources.set_pass(if between.is_some() { raster::Pass::Twinned } else { raster::Pass::Real });
        let capture = self.interpolation.is_some() && EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed) & (1 << 20) == 0;
        let mut sample = None;
        let vertices = if capture {
            raster::draw_with_sample::<M, true>(
                &self.internal,
                &self.vertex_shader,
                &self.geometry_shader,
                &self.fixed_attributes,
                memory,
                &mut self.resources,
                indexed,
                handed,
                Some(&mut sample),
            )
        } else {
            raster::draw(
                &self.internal,
                &self.vertex_shader,
                &self.geometry_shader,
                &self.fixed_attributes,
                memory,
                &mut self.resources,
                indexed,
                handed,
            )
        };
        if let Some(interpolation) = &mut self.interpolation {
            interpolation.record(sample);
        }
        if let Some(mut between) = between {
            self.resources.set_pass(raster::Pass::Twin);
            let prepared = if capture { self.interpolation.as_mut().and_then(|interpolation| interpolation.prepare_twin(&self.internal)) } else { None };
            if let Some(prepared) = prepared {
                raster::draw_prepared(&self.internal, memory, &mut self.resources, &prepared);
                self.interpolation.as_mut().unwrap().recycle_twin(prepared);
                TWIN_STATS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                self.swap_uniforms(&mut between);
                raster::draw(
                    &self.internal,
                    &self.vertex_shader,
                    &self.geometry_shader,
                    &self.fixed_attributes,
                    memory,
                    &mut self.resources,
                    indexed,
                    None,
                );
                self.swap_uniforms(&mut between);
                TWIN_STATS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if let Some(interpolation) = &mut self.interpolation {
                interpolation.give_back(between);
            }
        }
        self.resources.set_pass(raster::Pass::Real);
        self.vertices_drawn += vertices as u64;
        if let Some(saved) = layer {
            bottom_layer::restore(&mut self.internal, saved);
        }
    }

    /// swaps the vertex shader's float uniforms for the ones given (the in between draw's) and back
    fn swap_uniforms(&mut self, uniforms: &mut interpolation::Uniforms) {
        std::mem::swap(&mut *self.vertex_shader.float_uniforms, uniforms);
    }

    /// draws the immediate mode vertices waiting, see flush_immediate
    #[inline(never)]
    fn draw_immediate<M: GpuMemory>(&mut self, memory: &mut M) {
        let vertices = std::mem::take(&mut self.immediate.vertices);
        if self.scouting {
            // the real walk draws them, nothing is handed out for them
            return;
        }
        if self.skips_draw(memory) {
            return;
        }
        self.draw_calls += 1;
        self.vertices_drawn += vertices.len() as u64;
        self.prepare_shaders();
        let layer = self.prepare_bottom_draw(memory);
        raster::draw_immediate(
            &self.internal,
            &self.vertex_shader,
            &self.geometry_shader,
            memory,
            &mut self.resources,
            &vertices,
        );
        if let Some(saved) = layer {
            bottom_layer::restore(&mut self.internal, saved);
        }
    }

    fn write_internal<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        renderer: &mut dyn Renderer,
        register: usize,
        value: u32,
        mask: u32,
    ) {
        if register >= self.internal.len() {
            return;
        }

        // immediate mode vertices get drawn w/ the state they were sent under, so anything else touching a register draws them first
        if !(REG_FIXED_ATTRIBUTE_DATA..=REG_FIXED_ATTRIBUTE_DATA_END).contains(&register) {
            self.flush_immediate(memory);
        }

        // the mask picks which bytes of the register the write touches, a set bit writes that byte
        let write_mask = BYTE_MASKS[mask as usize & 0xF];
        let old = self.internal[register];
        let new = (old & !write_mask) | (value & write_mask);
        self.internal[register] = new;

        // a register given an effect here has to leave plain() too, or the commands run_command takes in one go skip it
        match register {
            REG_DRAW_ARRAYS | REG_DRAW_ELEMENTS => self.draw(memory, renderer, register == REG_DRAW_ELEMENTS),

            REG_CMDBUF_JUMP0 | REG_CMDBUF_JUMP1 => {
                // every 3D model lives behind one of these jumps, spent way too long wondering why the professor wasn't there, fml
                let channel = register - REG_CMDBUF_JUMP0;
                let size = (self.internal[REG_CMDBUF_SIZE0 + channel] & 0x1F_FFFF) * 8;
                let address = (self.internal[REG_CMDBUF_ADDR0 + channel] & 0x1FFF_FFFF) * 8;
                self.pending_jump = Some((address, size));
            }

            REG_FIXED_ATTRIBUTE_INDEX => {
                self.fixed_attribute_words = 0;
                self.immediate.next_attribute = 0;
            }
            REG_FIXED_ATTRIBUTE_DATA..=REG_FIXED_ATTRIBUTE_DATA_END => {
                self.fixed_attribute_staging[self.fixed_attribute_words] = new;
                self.fixed_attribute_words += 1;
                if self.fixed_attribute_words == 3 {
                    self.fixed_attribute_words = 0;
                    // packed like float uniforms, four 24 bit floats in three words, w first
                    let [a, b, c] = self.fixed_attribute_staging;
                    let attribute = [
                        shader::isa::decode_float24(c & 0x00FF_FFFF),
                        shader::isa::decode_float24(((b & 0xFFFF) << 8) | (c >> 24)),
                        shader::isa::decode_float24(((a & 0xFF) << 16) | (b >> 16)),
                        shader::isa::decode_float24(a >> 8),
                    ];
                    let index = (self.internal[REG_FIXED_ATTRIBUTE_INDEX] & 0xF) as usize;
                    if index < 15 {
                        self.fixed_attributes[index] = attribute;
                        // the index moves on so consecutive attributes can be set in one burst
                        self.internal[REG_FIXED_ATTRIBUTE_INDEX] =
                            (self.internal[REG_FIXED_ATTRIBUTE_INDEX] & !0xF) | (index as u32 + 1);
                    } else {
                        // immediate mode, attributes arrive in order and the last one completes a vertex
                        let immediate = &mut self.immediate;
                        immediate.attributes[immediate.next_attribute] = attribute;
                        let last = (self.internal[REG_VS_ATTRIBUTE_COUNT] & 0xF) as usize;
                        if immediate.next_attribute < last {
                            immediate.next_attribute += 1;
                        } else {
                            immediate.next_attribute = 0;
                            immediate.vertices.push(immediate.attributes);
                        }
                    }
                }
            }

            lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END => {
                self.resources.light_tables.write(&mut self.internal, new);
            }
            proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END => {
                self.resources.proctex_tables.write(&mut self.internal, new);
            }
            fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END => {
                self.resources.fog_table.write(&mut self.internal, new);
            }
            REG_GS_BLOCK..=REG_GS_BLOCK_END => {
                configure_shader(&mut self.geometry_shader, register - REG_GS_BLOCK, new);
            }
            REG_VS_BLOCK..=REG_VS_BLOCK_END => {
                let offset = register - REG_VS_BLOCK;
                configure_shader(&mut self.vertex_shader, offset, new);
                // the geometry shader unit takes the vertex shader's program and descriptors too, unless the title sets it up on its own
                let program = matches!(
                    offset,
                    SHADER_PROGRAM_INDEX..=SHADER_PROGRAM_DATA_END
                        | SHADER_DESCRIPTOR_INDEX..=SHADER_DESCRIPTOR_DATA_END
                );
                if program && self.internal[REG_VS_COM_MODE] & 1 == 0 {
                    configure_shader(&mut self.geometry_shader, offset, new);
                }
                match offset {
                    SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END => renderer.upload_shader_code(new),
                    SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END => {
                        renderer.upload_shader_operand_descriptor(new)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// pattern over bytes, from the start again each time it ends, the copies doubling
fn repeat(pattern: &[u8], bytes: &mut [u8]) {
    let first = pattern.len().min(bytes.len());
    bytes[..first].copy_from_slice(&pattern[..first]);
    let mut done = first;
    while done < bytes.len() {
        let more = done.min(bytes.len() - done);
        bytes.copy_within(..more, done);
        done += more;
    }
}

/// reads a command buffer as words, into words
fn read_command_buffer<M: GpuMemory>(memory: &mut M, paddr: u32, size: u32, words: &mut Vec<u32>) {
    let addr = memory.translate(paddr);
    words.clear();
    match memory.slice(addr, size as usize) {
        Some(bytes) => words.extend(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c))),
        None => {
            let mut bytes = vec![0u8; size as usize];
            memory.read(addr, &mut bytes);
            words.extend(bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)));
        }
    }
}

const REG_GS_BLOCK_END: usize = REG_GS_BLOCK + SHADER_BLOCK_SIZE - 1;
const REG_VS_BLOCK_END: usize = REG_VS_BLOCK + SHADER_BLOCK_SIZE - 1;

/// the bits of a register each of the sixteen byte masks of a command writes, a set mask bit writes that byte
const BYTE_MASKS: [u32; 16] = {
    let mut masks = [0; 16];
    let mut mask = 0;
    while mask < 16 {
        let mut byte = 0;
        while byte < 4 {
            if mask & (1 << byte) != 0 {
                masks[mask] |= 0xFF << (byte * 8);
            }
            byte += 1;
        }
        mask += 1;
    }
    masks
};

/// for each register, the first one from it on that a write does more to than store the value, a command's writes up to there only store
static PLAIN_UNTIL: [u16; INTERNAL_REGISTER_WORDS] = {
    let mut until = [0; INTERNAL_REGISTER_WORDS];
    let mut end = INTERNAL_REGISTER_WORDS;
    let mut register = INTERNAL_REGISTER_WORDS;
    while register > 0 {
        register -= 1;
        if !plain(register) {
            end = register;
        }
        until[register] = end as u16;
    }
    until
};

/// does a write to a register only store the value, the ones that do more are the arms of write_internal and configure_shader
const fn plain(register: usize) -> bool {
    match register {
        REG_DRAW_ARRAYS | REG_DRAW_ELEMENTS | REG_CMDBUF_JUMP0 | REG_CMDBUF_JUMP1 => false,
        REG_FIXED_ATTRIBUTE_INDEX..=REG_FIXED_ATTRIBUTE_DATA_END => false,
        lighting::REG_TABLE_DATA..=lighting::REG_TABLE_DATA_END
        | proctex::REG_TABLE_DATA..=proctex::REG_TABLE_DATA_END
        | fog::REG_TABLE_DATA..=fog::REG_TABLE_DATA_END => false,
        REG_GS_BLOCK..=REG_GS_BLOCK_END => !configures_shader(register - REG_GS_BLOCK),
        REG_VS_BLOCK..=REG_VS_BLOCK_END => !configures_shader(register - REG_VS_BLOCK),
        _ => true,
    }
}

/// does a write to a shader unit's register at an offset change the unit,
/// the vertex unit's program and descriptor ones change the geometry unit too
const fn configures_shader(offset: usize) -> bool {
    matches!(
        offset,
        SHADER_BOOL_UNIFORMS
            | SHADER_INT_UNIFORMS..=SHADER_INT_UNIFORMS_END
            | SHADER_ENTRY_POINT
            | SHADER_UNIFORM_INDEX..=SHADER_UNIFORM_DATA_END
            | SHADER_PROGRAM_INDEX..=SHADER_PROGRAM_DATA_END
            | SHADER_DESCRIPTOR_INDEX..=SHADER_DESCRIPTOR_DATA_END
    )
}

/// applies a write to one of a shader unit's configuration registers
fn configure_shader(unit: &mut shader::ShaderUnit, offset: usize, value: u32) {
    match offset {
        SHADER_BOOL_UNIFORMS => unit.bool_uniforms = (value & 0xFFFF) as u16,
        SHADER_INT_UNIFORMS..=SHADER_INT_UNIFORMS_END => {
            unit.int_uniforms[offset - SHADER_INT_UNIFORMS] = value.to_le_bytes();
        }
        SHADER_ENTRY_POINT => unit.entry_point = value & (shader::PROGRAM_SIZE as u32 - 1),
        SHADER_UNIFORM_INDEX => unit.set_float_uniform_index(value),
        SHADER_UNIFORM_DATA..=SHADER_UNIFORM_DATA_END => unit.upload_float_uniform(value),
        SHADER_PROGRAM_INDEX => {
            unit.program_write_offset = value as usize & (shader::PROGRAM_SIZE - 1);
        }
        SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END => unit.upload_program(value),
        SHADER_DESCRIPTOR_INDEX => {
            unit.descriptor_write_offset = value as usize & (shader::DESCRIPTOR_SIZE - 1);
        }
        SHADER_DESCRIPTOR_DATA..=SHADER_DESCRIPTOR_DATA_END => unit.upload_descriptor(value),
        _ => {}
    }
}

#[inline]
fn morton(x: u32, y: u32, width: u32, bytes_per_pixel: usize) -> usize {
    format::morton_offset(x, y, width, bytes_per_pixel as u32) as usize
}

/// the top left of a tiled RGBA8 buffer halved each way into another, size pixels of the output,
/// each the rounded average of four, like the transfer does it a pixel at a time
/// the four follow one another in their tile, and a tile of the input makes a quarter of one of the output
fn halve_tiles(input: &[u8], input_width: u32, output: &mut [u8], output_width: u32, (width, height): (u32, u32)) {
    for y in (0..height).step_by(8) {
        for x in (0..width).step_by(8) {
            let tile = morton(x, y, output_width, 4);
            for quarter in 0..4 {
                let (dx, dy) = (quarter & 1, quarter >> 1);
                let from = morton(x * 2 + dx * 8, y * 2 + dy * 8, input_width, 4);
                let to = tile + (dx as usize * 16 + dy as usize * 32) * 4;
                let pixels = input[from..from + 256].as_chunks::<16>().0;
                for (four, out) in pixels.iter().zip(output[to..to + 64].as_chunks_mut::<4>().0) {
                    for (channel, value) in out.iter_mut().enumerate() {
                        let sum: u32 = (0..4).map(|pixel| four[pixel * 4 + channel] as u32).sum();
                        *value = ((sum + 2) / 4) as u8;
                    }
                }
            }
        }
    }
}

/// turns a GSP register offset into an index into our external register file
fn external_index(gsp_offset: u32) -> Option<usize> {
    // GSP offsets are relative to 0x1EB00000 but the GPU's registers start at 0x1EF00000, so the first 0x400000 bytes are other hardware
    let byte_offset = gsp_offset.checked_sub(0x0040_0000)?;
    Some(byte_offset as usize / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// guest memory as one flat block starting at addr zero
    #[derive(Clone)]
    struct FlatMemory(Vec<u8>);

    impl GpuMemory for FlatMemory {
        fn read(&mut self, addr: u32, out: &mut [u8]) {
            let start = addr as usize;
            out.copy_from_slice(&self.0[start..start + out.len()]);
        }

        fn write(&mut self, addr: u32, data: &[u8]) {
            let start = addr as usize;
            self.0[start..start + data.len()].copy_from_slice(data);
        }
    }

    /// the inverse of [shader::isa::decode_float24], for normal values
    fn float24(value: f32) -> u32 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits();
        let sign = bits >> 31;
        let exponent = ((bits >> 23) & 0xFF) + 63 - 127;
        (sign << 23) | (exponent << 16) | ((bits >> 7) & 0xFFFF)
    }

    /// packs a vector like the fixed attribute registers take it
    fn pack(v: [f32; 4]) -> [u32; 3] {
        let [x, y, z, w] = v.map(float24);
        [(w << 8) | (z >> 16), ((z & 0xFFFF) << 16) | (y >> 8), ((y & 0xFF) << 24) | x]
    }

    const COLOR_BUFFER: u32 = 0x1000;

    /// a GPU set up to draw an 8x8 RGBA8 target w/ a shader that passes v0 thru as the position and v1 as the color
    fn gpu_for_immediate_draws(memory: &mut FlatMemory, renderer: &mut dyn Renderer) -> Gpu {
        let mut gpu = Gpu::new();
        let mov = 0x13 << 26;
        gpu.vertex_shader.program[..3]
            .copy_from_slice(&[mov, mov | (1 << 21) | (1 << 12), 0x22 << 26]);
        gpu.vertex_shader.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);

        let mut write = |register: usize, value: u32| {
            gpu.write_internal(memory, renderer, register, value, 0xF)
        };
        write(REG_SHADER_OUTPUT_TOTAL, 2);
        write(REG_SHADER_OUTPUT_MAP, 0x0302_0100); // o0 = position
        write(REG_SHADER_OUTPUT_MAP + 1, 0x0B0A_0908); // o1 = color
        write(REG_VS_INPUT_REGISTER_MAP_LOW, 0x10); // attribute n => vn
        write(REG_VS_ATTRIBUTE_COUNT, 1); // two attributes per vertex
        write(REG_VIEWPORT_WIDTH, float24(4.0));
        write(REG_VIEWPORT_HEIGHT, float24(4.0));
        write(REG_COLOR_BUFFER_ADDRESS, COLOR_BUFFER >> 3);
        write(REG_FRAMEBUFFER_DIMENSIONS, 8 | (7 << 12) | 1 << 24);
        // color writes allowed, all four channels
        write(REG_COLOR_BUFFER_WRITE, 0xF);
        write(REG_DEPTH_COLOR_MASK, 0xF << 8);
        write(REG_LOGIC_OP, 3);
        gpu
    }

    fn send_vertex(gpu: &mut Gpu, memory: &mut FlatMemory, renderer: &mut SoftwareRenderer, attributes: &[[f32; 4]]) {
        for attribute in attributes {
            for (i, word) in pack(*attribute).into_iter().enumerate() {
                gpu.write_internal(memory, renderer, REG_FIXED_ATTRIBUTE_DATA + i, word, 0xF);
            }
        }
    }

    /// halving tiled RGBA8 a tile at a time gives what averaging each
    /// pixel's four from their Morton places does
    #[test]
    fn halving_tiles_matches_halving_pixels() {
        let (input_width, input_height, output_width) = (64u32, 32u32, 48u32);
        let mut seed = 7u32;
        let input: Vec<u8> = (0..input_width * input_height * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) as u8
            })
            .collect();
        let size = (32, 16);
        let mut output = vec![0xAB; (output_width * 16 * 4) as usize];
        let mut expected = output.clone();
        for y in 0..size.1 {
            for x in 0..size.0 {
                let at = morton(x, y, output_width, 4);
                for channel in 0..4 {
                    let sum: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .map(|&(dx, dy)| input[morton(x * 2 + dx, y * 2 + dy, input_width, 4) + channel] as u32)
                        .sum();
                    expected[at + channel] = ((sum + 2) / 4) as u8;
                }
            }
        }
        halve_tiles(&input, input_width, &mut output, output_width, size);
        assert_eq!(output, expected);
    }

    /// a texture copy onto itself, line for line, changes nothing and counts as done; one
    /// moving bytes elsewhere still copies.
    #[test]
    fn a_texture_copy_onto_itself_changes_nothing() {
        let mut memory = FlatMemory((0..0x400u32).map(|i| i as u8).collect());
        let before = memory.0.clone();
        let mut gpu = Gpu::new();
        gpu.texture_copy(&mut memory, 0x100, 0x100, 0x100, 0, 0);
        assert_eq!(memory.0, before);
        assert_eq!(gpu.transfers, 1);
        gpu.texture_copy(&mut memory, 0x100, 0x300, 0x40, 0, 0);
        assert_eq!(memory.0[0x300..0x340], before[0x100..0x140]);
        // a line narrower than the copy, the width a faded tone's strength rides on, still
        // copies onto itself as one run and changes nothing
        let mut memory = FlatMemory((0..0x400u32).map(|i| i as u8).collect());
        let mut gpu = Gpu::new();
        gpu.texture_copy(&mut memory, 0x100, 0x100, 0x100, 1, 1);
        assert_eq!(memory.0, before);
        assert_eq!(gpu.transfers, 1);
    }

    /// a tone taken none of the way leaves the scene as it is, all the way is the tone itself,
    /// and the threshold, what glows, stays throughout.
    #[test]
    fn a_tone_at_a_strength_goes_from_the_scene_to_the_whole_tone() {
        let tone = ToneCopy { input: 0, output: 0, size: 0x100, lift: 0.3, gain: 1.2, contrast: 0.9, saturation: 1.1, bloom: 1.0, threshold: 0.4, faded: true };
        let none = tone.at(0.0);
        assert_eq!((none.lift, none.gain, none.contrast, none.saturation, none.bloom, none.threshold), (0.0, 1.0, 1.0, 1.0, 0.0, 0.4));
        assert_eq!(tone.at(1.0), tone);
        assert_eq!(tone.at(2.0), tone);
        let half = tone.at(0.5);
        assert!((half.lift - 0.15).abs() < 1e-6 && (half.gain - 1.1).abs() < 1e-6 && (half.contrast - 0.95).abs() < 1e-6 && (half.bloom - 0.5).abs() < 1e-6);
    }

    /// a texture copy shorter than a line copies all of itself, the rest of a line after
    /// whole ones too: Echoes pads its glow buffer copying 0xF00 bytes in lines of 0xF000.
    #[test]
    fn a_texture_copy_shorter_than_its_line_copies_all_of_it() {
        let mut memory = FlatMemory((0..0x400u32).map(|i| i as u8).collect());
        let before = memory.0.clone();
        let mut gpu = Gpu::new();
        // lines of 0x100 bytes (16 units of 16), 0x60 copied
        gpu.texture_copy(&mut memory, 0x000, 0x200, 0x60, 0x10, 0x10);
        assert_eq!(memory.0[0x200..0x260], before[0x000..0x060]);
        assert_eq!(memory.0[0x260..0x300], before[0x260..0x300], "nothing past it");
        // lines of 0x20 skipping 0x10 (gap 1 unit), 0x50 copied: two lines and half a third
        let before = memory.0.clone();
        gpu.texture_copy(&mut memory, 0x000, 0x300, 0x50, 0x0001_0002, 0x0001_0002);
        assert_eq!(memory.0[0x300..0x320], before[0x000..0x020]);
        assert_eq!(memory.0[0x330..0x350], before[0x030..0x050]);
        assert_eq!(memory.0[0x360..0x370], before[0x060..0x070]);
        assert_eq!(memory.0[0x370..0x380], before[0x370..0x380], "nothing past it");
    }

    #[test]
    fn immediate_mode_vertices_are_drawn() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        gpu.write_internal(&mut memory, &mut renderer, REG_FIXED_ATTRIBUTE_INDEX, 0xF, 0xF);
        let red = [1.0, 0.0, 0.0, 1.0];
        // one triangle big enough to cover the whole target
        for position in [[-1.0, -1.0, 0.0, 1.0], [3.0, -1.0, 0.0, 1.0], [-1.0, 3.0, 0.0, 1.0]] {
            send_vertex(&mut gpu, &mut memory, &mut renderer, &[position, red]);
        }
        assert_eq!(gpu.draw_calls, 0, "nothing is drawn until the state moves on");

        // leaving immediate mode is an ordinary register write
        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);
        assert_eq!(gpu.draw_calls, 1);
        assert_eq!(gpu.vertices_drawn, 3);
        for pixel in memory.0[COLOR_BUFFER as usize..][..8 * 8 * 4].chunks(4) {
            assert_eq!(ColorFormat::Rgba8.decode(pixel), [255, 0, 0, 255]);
        }
    }

    #[test]
    fn fixed_attributes_below_fifteen_are_defaults_not_vertices() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        gpu.write_internal(&mut memory, &mut renderer, REG_FIXED_ATTRIBUTE_INDEX, 2, 0xF);
        send_vertex(&mut gpu, &mut memory, &mut renderer, &[[0.5, 0.25, 0.0, 1.0]]);
        assert_eq!(gpu.fixed_attributes[2], [0.5, 0.25, 0.0, 1.0]);
        // the index moves on to the next attribute
        assert_eq!(gpu.internal[REG_FIXED_ATTRIBUTE_INDEX] & 0xF, 3);
        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);
        assert_eq!(gpu.draw_calls, 0);
    }

    /// a point goes in and the geometry shader emits a triangle covering the whole target from it,
    /// like particle systems expand their points
    #[test]
    fn a_geometry_shader_expands_a_point() {
        let mut memory = FlatMemory(vec![0; 0x2000]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = gpu_for_immediate_draws(&mut memory, &mut renderer);

        let mov = |dest: u32, source: u32| (0x13 << 26) | (dest << 21) | (source << 12);
        let setemit = |slot: u32, primitive: bool| (0x2B << 26) | (slot << 24) | ((primitive as u32) << 23);
        let emit = 0x2A << 26;
        let program = [
            setemit(0, false),
            mov(0, 0x20), // o0 = c0
            mov(1, 1),    // o1 = v1, the point's color
            emit,
            setemit(1, false),
            mov(0, 0x21),
            emit,
            setemit(2, true),
            mov(0, 0x22),
            emit,
            0x22 << 26,
        ];
        gpu.geometry_shader.program[..program.len()].copy_from_slice(&program);
        gpu.geometry_shader.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        gpu.geometry_shader.float_uniforms[0] = [-1.0, -1.0, 0.0, 1.0];
        gpu.geometry_shader.float_uniforms[1] = [3.0, -1.0, 0.0, 1.0];
        gpu.geometry_shader.float_uniforms[2] = [-1.0, 3.0, 0.0, 1.0];

        let mut write = |register: usize, value: u32| {
            gpu.write_internal(&mut memory, &mut renderer, register, value, 0xF)
        };
        write(REG_GEOSTAGE_CONFIG, 2);
        write(REG_VS_COM_MODE, 1);
        write(REG_VS_OUTPUT_TOTAL, 1); // two attributes per vertex
        write(REG_GS_BLOCK + SHADER_INPUT_CONFIG, 1); // one vertex per invocation
        write(REG_GS_BLOCK + SHADER_INPUT_MAP_LOW, 0x10);
        write(REG_PRIMITIVE_CONFIG, 3 << 8);
        write(REG_FIXED_ATTRIBUTE_INDEX, 0xF);

        let green = [0.0, 1.0, 0.0, 1.0];
        send_vertex(&mut gpu, &mut memory, &mut renderer, &[[0.0, 0.0, 0.0, 1.0], green]);
        gpu.write_internal(&mut memory, &mut renderer, 0x245, 1, 0xF);

        for pixel in memory.0[COLOR_BUFFER as usize..][..8 * 8 * 4].chunks(4) {
            assert_eq!(ColorFormat::Rgba8.decode(pixel), [0, 255, 0, 255]);
        }
    }

    /// unless the geometry unit gets set up separately it runs the same program the vertex shader got
    #[test]
    fn the_geometry_unit_mirrors_the_vertex_program_by_default() {
        let mut memory = FlatMemory(vec![0; 0x100]);
        let mut renderer = SoftwareRenderer::default();
        let mut gpu = Gpu::new();
        let mut write = |register: usize, value: u32| {
            gpu.write_internal(&mut memory, &mut renderer, register, value, 0xF)
        };
        write(REG_VS_BLOCK + SHADER_PROGRAM_INDEX, 0);
        write(REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0x1234_5678);
        write(REG_VS_COM_MODE, 1);
        write(REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0x9ABC_DEF0);
        assert_eq!(gpu.vertex_shader.program[..2], [0x1234_5678, 0x9ABC_DEF0]);
        assert_eq!(gpu.geometry_shader.program[..2], [0x1234_5678, 0]);
    }

    /// one register write, as a command list encodes it
    fn command(register: usize, value: u32) -> [u32; 2] {
        [value, register as u32 | (0xF << 16)]
    }

    /// the main list jumps into a sub buffer thru channel 0,
    /// the sub buffer jumps back to the rest of the main list thru channel 1,
    /// and commands on both sides of the jump run
    #[test]
    fn command_buffers_jump_into_each_other() {
        const MAIN: u32 = 0x100;
        const RETURN: u32 = 0x140;
        const SUB: u32 = 0x200;
        let mut memory = FlatMemory(vec![0; 0x400]);
        let mut write_words = |address: u32, words: &[u32]| {
            for (i, word) in words.iter().enumerate() {
                let at = address as usize + i * 4;
                memory.0[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        };
        let main: Vec<u32> = [
            command(REG_CMDBUF_ADDR0, SUB >> 3),
            command(REG_CMDBUF_SIZE0, 32 >> 3),
            command(REG_CMDBUF_ADDR0 + 1, RETURN >> 3),
            command(REG_CMDBUF_SIZE0 + 1, 8 >> 3),
            command(REG_CMDBUF_JUMP0, 1),
            // never reached, the jump leaves this list for good
            command(0x0101, 0xDEAD),
        ]
        .concat();
        write_words(MAIN, &main);
        write_words(RETURN, &command(0x0102, 0x2222));
        let sub: Vec<u32> = [
            command(0x0100, 0x1111),
            command(REG_CMDBUF_JUMP1, 1),
            [0, 0],
            [0, 0],
        ]
        .concat();
        write_words(SUB, &sub);

        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        gpu.process_command_list(&mut memory, &mut renderer, MAIN, main.len() as u32 * 4);
        assert_eq!(gpu.internal[0x0100], 0x1111, "the sub-buffer ran");
        assert_eq!(gpu.internal[0x0102], 0x2222, "the jump back ran");
        assert_eq!(gpu.internal[0x0101], 0, "a jump does not return");
    }

    /// flat memory that hands its bytes out in one piece and nothing else, to see a fill go in place
    struct WholeMemory(Vec<u8>);

    impl GpuMemory for WholeMemory {
        fn read(&mut self, _addr: u32, _out: &mut [u8]) {
            unreachable!("read in one piece")
        }

        fn write(&mut self, _addr: u32, _data: &[u8]) {
            unreachable!("written in one piece")
        }

        fn slice_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            self.0.get_mut(addr as usize..addr as usize + len)
        }

        fn slice(&mut self, addr: u32, len: usize) -> Option<&[u8]> {
            self.0.get(addr as usize..addr as usize + len)
        }
    }

    /// a fill repeats its pattern over the range, two and three byte ones too,
    /// in place where memory's in one piece and thru a copy where it isn't, and leaves the rest alone
    #[test]
    fn fills_repeat_their_pattern() {
        for (width, pattern) in [(2, &[0x11u8, 0x22][..]), (3, &[0x11, 0x22, 0x33]), (4, &[0x11, 0x22, 0x33, 0x44])] {
            let mut expected = vec![0xEE; 0x200];
            for (byte, &value) in expected[0x100..0x100 + 101].iter_mut().zip(pattern.iter().cycle()) {
                *byte = value;
            }
            let mut flat = FlatMemory(vec![0xEE; 0x200]);
            Gpu::new().memory_fill(&mut flat, 0x100, 0x100 + 101, 0x4433_2211, width);
            assert_eq!(flat.0, expected, "{width} bytes through a copy");
            let mut whole = WholeMemory(vec![0xEE; 0x200]);
            Gpu::new().memory_fill(&mut whole, 0x100, 0x100 + 101, 0x4433_2211, width);
            assert_eq!(whole.0, expected, "{width} bytes in place");
        }
    }

    /// float uniforms sent in a burst, to one data register or along all of them, land like the words do one at a time
    #[test]
    fn a_burst_of_uniforms_lands_like_single_writes() {
        let data = REG_VS_BLOCK + SHADER_UNIFORM_DATA;
        let header = |extra: u32, consecutive: bool| data as u32 | (0xF << 16) | (extra << 20) | ((consecutive as u32) << 31);
        let [a, b] = [pack([1.0, 2.0, 3.0, 4.0]), pack([5.0, 6.0, 7.0, 8.0])];
        // single floats go w first
        let wide = [12.0f32, 11.0, 10.0, 9.0].map(f32::to_bits);
        let list: Vec<u32> = [
            &command(REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 5)[..],
            &[a[0], header(5, false), a[1], a[2], b[0], b[1], b[2], 0],
            &command(REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0x8000_0009),
            &[wide[0], header(3, true), wide[1], wide[2], wide[3], 0],
        ]
        .concat();
        let mut memory = FlatMemory(vec![0; 0x200]);
        for (i, word) in list.iter().enumerate() {
            memory.0[0x100 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        gpu.process_command_list(&mut memory, &mut renderer, 0x100, list.len() as u32 * 4);
        assert_eq!(gpu.vertex_shader.float_uniforms[5..7], [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]]);
        assert_eq!(gpu.vertex_shader.float_uniforms[9], [9.0, 10.0, 11.0, 12.0]);
        assert_eq!(gpu.internal[data..data + 4], wide);
    }

    /// a renderer that keeps every call it gets, to hold two runs against each other
    #[derive(Default)]
    struct Recorder(Vec<Call>);

    #[derive(Debug, PartialEq)]
    enum Call {
        Draw(bool, Vec<u32>),
        Code(u32),
        Descriptor(u32),
    }

    impl Renderer for Recorder {
        fn name(&self) -> &'static str {
            "recorder"
        }

        fn draw(&mut self, call: DrawCall<'_>) {
            self.0.push(Call::Draw(call.indexed, call.registers.to_vec()));
        }

        fn upload_shader_code(&mut self, word: u32) {
            self.0.push(Call::Code(word));
        }

        fn upload_shader_operand_descriptor(&mut self, word: u32) {
            self.0.push(Call::Descriptor(word));
        }
    }

    /// the renderer hears if a draw takes its vertices thru the index buffer, the walker below can't tell that apart from a swap
    #[test]
    fn draw_commands_say_whether_they_are_indexed() {
        let list = [command(REG_DRAW_ARRAYS, 1), command(REG_DRAW_ELEMENTS, 1)].concat();
        let mut memory = FlatMemory(vec![0; 0x200]);
        for (i, word) in list.iter().enumerate() {
            memory.0[0x100 + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        let mut gpu = Gpu::new();
        let mut renderer = Recorder::default();
        gpu.process_command_list(&mut memory, &mut renderer, 0x100, list.len() as u32 * 4);
        let indexed: Vec<bool> = renderer
            .0
            .iter()
            .filter_map(|call| match call {
                Call::Draw(indexed, _) => Some(*indexed),
                _ => None,
            })
            .collect();
        assert_eq!(indexed, [false, true]);
    }

    /// a command list run like b4 commands went in one go, a write_internal for every word, to hold run_command_list against
    fn run_word_by_word(gpu: &mut Gpu, memory: &mut FlatMemory, renderer: &mut dyn Renderer, paddr: u32, size: u32) {
        gpu.resources.textures.begin_list();
        let mut words = Vec::new();
        read_command_buffer(memory, paddr, size, &mut words);
        let mut jumps = 0u32;
        gpu.pending_jump = None;
        let mut index = 0usize;
        while index + 1 < words.len() {
            let data = words[index];
            let header = words[index + 1];
            index += 2;
            let register = (header & 0xFFFF) as usize;
            let mask = (header >> 16) & 0xF;
            let extra = ((header >> 20) & 0xFF) as usize;
            let consecutive = header & 0x8000_0000 != 0;
            if register >= gpu.internal.len() {
                break;
            }
            gpu.write_internal(memory, renderer, register, data, mask);
            for i in 0..extra {
                if index >= words.len() {
                    break;
                }
                let value = words[index];
                index += 1;
                let target = if consecutive { register + i + 1 } else { register };
                gpu.write_internal(memory, renderer, target, value, mask);
            }
            if !extra.is_multiple_of(2) {
                index += 1;
            }
            index = index.min(words.len());
            if let Some((address, size)) = gpu.pending_jump.take() {
                jumps += 1;
                if jumps > 0x10000 {
                    break;
                }
                read_command_buffer(memory, address, size, &mut words);
                index = 0;
            }
        }
        gpu.flush_immediate(memory);
        gpu.command_lists += 1;
    }

    /// everything about a GPU a command list can change, and memory, by name, floats as their bits
    fn state(gpu: &Gpu, memory: &FlatMemory) -> Vec<(String, Vec<u64>)> {
        fn floats<'a>(values: impl IntoIterator<Item = &'a f32>) -> Vec<u64> {
            values.into_iter().map(|value| value.to_bits() as u64).collect()
        }
        fn words<'a>(values: impl IntoIterator<Item = &'a u32>) -> Vec<u64> {
            values.into_iter().map(|&value| value as u64).collect()
        }
        let tables = &gpu.resources;
        let (colors, steps) = tables.proctex_tables.colors();
        let mut parts = vec![
            ("registers".to_string(), words(gpu.internal.iter())),
            ("fixed attributes".into(), floats(gpu.fixed_attributes.as_flattened())),
            (
                "fixed attribute words".into(),
                [words(&gpu.fixed_attribute_staging), vec![gpu.fixed_attribute_words as u64]].concat(),
            ),
            (
                "immediate attributes".into(),
                [floats(gpu.immediate.attributes.as_flattened()), vec![gpu.immediate.next_attribute as u64]].concat(),
            ),
            ("immediate vertices".into(), floats(gpu.immediate.vertices.iter().flat_map(|vertex| vertex.as_flattened()))),
            ("pending jump".into(), gpu.pending_jump.map_or(vec![], |(address, size)| vec![address as u64, size as u64])),
            ("counts".into(), vec![gpu.command_lists, gpu.draw_calls, gpu.vertices_drawn]),
            (
                "light tables".into(),
                [floats(tables.light_tables.entries().as_flattened().as_flattened()), vec![tables.light_tables.generation()]].concat(),
            ),
            (
                "procedural texture tables".into(),
                [
                    floats(tables.proctex_tables.maps().as_flattened().as_flattened()),
                    floats(colors.as_flattened()),
                    floats(steps.as_flattened()),
                    vec![tables.proctex_tables.generation()],
                ]
                .concat(),
            ),
            ("fog table".into(), [floats(tables.fog_table.entries().as_flattened()), vec![tables.fog_table.generation()]].concat()),
            ("memory".into(), memory.0.iter().map(|&byte| byte as u64).collect()),
        ];
        for (name, unit) in [("vertex", &gpu.vertex_shader), ("geometry", &gpu.geometry_shader)] {
            let (index, component, wide, staging, decoded, decoded_before) = unit.cursors();
            parts.extend([
                (format!("{name} program"), words(unit.program.iter())),
                (format!("{name} descriptors"), words(unit.descriptors.iter())),
                (format!("{name} float uniforms"), floats(unit.float_uniforms.as_flattened())),
                (
                    format!("{name} other uniforms"),
                    [words(&unit.int_uniforms.map(u32::from_le_bytes)), vec![unit.bool_uniforms as u64, unit.entry_point as u64]].concat(),
                ),
                (
                    format!("{name} cursors"),
                    vec![
                        unit.program_write_offset as u64,
                        unit.descriptor_write_offset as u64,
                        index as u64,
                        component as u64,
                        wide as u64,
                    ],
                ),
                (format!("{name} staged words"), words(&staging)),
                (format!("{name} programs decoded"), [decoded.into_iter().collect(), decoded_before].concat()),
            ]);
        }
        parts
    }

    /// where the lists of these tests go in memory
    const LIST: u32 = 0x2000;

    /// runs a list both ways from GPUs and memory set up the same and asserts they end up the same, the renderer's calls too
    /// the GPU that ran it in one go is left over
    fn run_both(setup: &dyn Fn(&mut FlatMemory, &mut dyn Renderer) -> Gpu, memory: &FlatMemory, list: &[u32], context: &str) -> Gpu {
        let mut ends = Vec::new();
        let mut gpus = Vec::new();
        for word_by_word in [false, true] {
            let mut memory = memory.clone();
            let mut renderer = Recorder::default();
            let mut gpu = setup(&mut memory, &mut renderer);
            for (i, word) in list.iter().enumerate() {
                memory.0[LIST as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
            }
            let size = list.len() as u32 * 4;
            if word_by_word {
                run_word_by_word(&mut gpu, &mut memory, &mut renderer, LIST, size);
            } else {
                gpu.process_command_list(&mut memory, &mut renderer, LIST, size);
            }
            ends.push((state(&gpu, &memory), renderer.0));
            gpus.push(gpu);
        }
        let [(state, calls), (expected, expected_calls)] = &ends[..] else {
            unreachable!()
        };
        for ((name, ours), (_, theirs)) in state.iter().zip(expected) {
            if ours != theirs {
                let at = ours.iter().zip(theirs).position(|(a, b)| a != b).unwrap_or(ours.len().min(theirs.len()));
                panic!("{context}: {name} differ at {at:#X}, {:X?} where a word at a time gives {:X?}", ours.get(at), theirs.get(at));
            }
        }
        assert_eq!(calls, expected_calls, "{context}: the renderer's calls");
        gpus.swap_remove(0)
    }

    /// a command, its words and the padding after them, a word nothing reads
    fn push_command(list: &mut Vec<u32>, register: usize, mask: u32, consecutive: bool, words: &[u32]) {
        let (first, rest) = words.split_first().expect("a command has a word");
        let header = register as u32 | (mask << 16) | ((rest.len() as u32) << 20) | ((consecutive as u32) << 31);
        list.extend([*first, header]);
        list.extend(rest);
        if rest.len() % 2 == 1 {
            list.push(0xA5A5_0000 | rest.len() as u32);
        }
    }

    /// a lil random number generator, same numbers every run
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, n: usize) -> usize {
            self.next() as usize % n
        }

        fn chance(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }

        fn words(&mut self, count: usize) -> Vec<u32> {
            (0..count).map(|_| self.next()).collect()
        }
    }

    /// where a short list for jumps to go to sits, see busy_gpu
    const TARGET: u32 = 0x800;

    /// a value for a register that keeps draws empty,
    /// sends jumps to the short list at TARGET and keeps the fixed attributes out of immediate mode
    fn tame(register: usize, value: u32) -> u32 {
        match register {
            REG_VERTEX_COUNT => 0,
            REG_CMDBUF_SIZE0 | 0x239 => value & 1,
            REG_CMDBUF_ADDR0 | 0x23B => TARGET >> 3,
            REG_FIXED_ATTRIBUTE_INDEX => (value & !0xF) | ((value & 0xF) % 15),
            _ => value,
        }
    }

    /// a GPU holding all sorts of state from a seed, its shader units partway thru uploads, w/ a short list at TARGET for jumps
    fn busy_gpu(seed: u64, memory: &mut FlatMemory) -> Gpu {
        let mut random = Random(seed);
        memory.0[TARGET as usize..][..8].copy_from_slice(&[0x5555_5555u32, 0x000F_0010].map(u32::to_le_bytes).concat());
        let mut gpu = Gpu::new();
        for register in 0..INTERNAL_REGISTER_WORDS {
            gpu.internal[register] = tame(register, random.next());
        }
        for unit in [&mut gpu.vertex_shader, &mut gpu.geometry_shader] {
            for word in unit.program.iter_mut().chain(unit.descriptors.iter_mut()) {
                *word = random.next();
            }
            unit.program_write_offset = random.below(shader::PROGRAM_SIZE + 4);
            unit.descriptor_write_offset = random.below(shader::DESCRIPTOR_SIZE + 4);
            unit.set_float_uniform_index(random.next());
            for _ in 0..random.below(4) {
                unit.upload_float_uniform(random.next());
            }
        }
        gpu
    }

    /// every register, w/ every shape of command (alone, in bursts, in runs on thru the ones after it,
    /// w/ masks) gives what writing each word on its own gives, from a GPU holding state
    #[test]
    fn every_register_takes_commands_as_single_writes() {
        // mask, extra words, consecutive
        let shapes = [
            (0xF, 0, false),
            (0x9, 0, false),
            (0xF, 3, false),
            (0x6, 2, false),
            (0x0, 1, false),
            (0xF, 4, true),
            (0xF, 9, true),
            (0xA, 5, true),
            (0x0, 2, true),
        ];
        let mut random = Random(1);
        for register in 0..INTERNAL_REGISTER_WORDS {
            for (shape, &(mask, extra, consecutive)) in shapes.iter().enumerate() {
                let seed = random.next() as u64;
                let words: Vec<u32> =
                    (0..=extra).map(|i| tame(if consecutive { register + i } else { register }, random.next())).collect();
                let mut list = Vec::new();
                push_command(&mut list, register, mask, consecutive, &words);
                let memory = FlatMemory(vec![0; 0x3000]);
                run_both(&|memory, _| busy_gpu(seed, memory), &memory, &list, &format!("register {register:#05X}, shape {shape}"));
            }
        }
    }

    /// a word for the program port that keeps the program harmless, moves into the first outputs, no ops and ends
    fn instruction(random: &mut Random) -> u32 {
        match random.below(4) {
            0 => 0x21 << 26,
            1 => 0x22 << 26,
            _ => (0x13 << 26) | ((random.below(4) as u32) << 21) | ((random.below(0x80) as u32) << 12),
        }
    }

    /// words for a run of registers in a shader unit's block from an offset, harmless instructions where they land on the program port
    fn block_words(random: &mut Random, offset: usize, count: usize, consecutive: bool) -> Vec<u32> {
        (0..count)
            .map(|i| {
                let offset = if consecutive { offset + i } else { offset };
                if (SHADER_PROGRAM_DATA..=SHADER_PROGRAM_DATA_END).contains(&offset) {
                    instruction(random)
                } else {
                    random.next()
                }
            })
            .collect()
    }

    /// a command list of the shapes titles send, the ones that go in one go and others, w/ immediate mode vertices between them
    fn random_list(random: &mut Random) -> Vec<u32> {
        let mut list = Vec::new();
        for _ in 0..1 + random.below(24) {
            let mask = if random.chance(80) { 0xF } else { random.below(16) as u32 };
            let block = if random.chance(70) { REG_VS_BLOCK } else { REG_GS_BLOCK };
            let consecutive = random.chance(40);
            match random.below(12) {
                // state no draw here reads, alone, in bursts and in runs, some of them past the last register
                0 => {
                    let (start, end) = [(0x000, 0x03F), (0x200, 0x227), (0x2DE, 0x2FF)][random.below(3)];
                    let register = start + random.below(end - start + 1);
                    let room = if consecutive && end != 0x2FF { end - register } else { 40 };
                    let count = 1 + random.below(room + 1);
                    let words = random.words(count);
                    push_command(&mut list, register, mask, consecutive, &words);
                }
                // float uniforms, the index and then the data, it can run on past the data registers
                1 => {
                    let index = random.next() & 0x8000_007F;
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, 0xF, false, &[index]);
                    let offset = SHADER_UNIFORM_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_PROGRAM_DATA_END - offset + 1) } else { 1 + random.below(70) };
                    let words = block_words(random, offset, count, consecutive);
                    push_command(&mut list, block + offset, mask, consecutive, &words);
                }
                // from the index on into the data, and past it
                2 => {
                    let count = 1 + random.below(14);
                    let words = block_words(random, SHADER_UNIFORM_INDEX, count, true);
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, mask, true, &words);
                }
                // several indices in a row, the last one counts
                3 => {
                    let count = 1 + random.below(4);
                    let words = random.words(count);
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, mask, false, &words);
                }
                // a program, mirrored to the geometry unit or not
                4 => {
                    push_command(&mut list, REG_VS_COM_MODE, 0xF, false, &[random.next() & 1]);
                    let start = random.next() & 0xFFF;
                    push_command(&mut list, block + SHADER_PROGRAM_INDEX, 0xF, false, &[start]);
                    let offset = SHADER_PROGRAM_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_PROGRAM_DATA_END - offset + 1) } else { 1 + random.below(90) };
                    let words: Vec<u32> = (0..count).map(|_| instruction(random)).collect();
                    push_command(&mut list, block + offset, mask, consecutive, &words);
                }
                // operand descriptors the same way, running on past them
                5 => {
                    push_command(&mut list, REG_VS_COM_MODE, 0xF, false, &[random.next() & 1]);
                    let start = random.next() & 0x7F;
                    push_command(&mut list, block + SHADER_DESCRIPTOR_INDEX, 0xF, false, &[start]);
                    let offset = SHADER_DESCRIPTOR_DATA + random.below(8);
                    let count = if consecutive { 1 + random.below(SHADER_BLOCK_SIZE + 3 - offset) } else { 1 + random.below(40) };
                    push_command(&mut list, block + offset, mask, consecutive, &random.words(count));
                }
                // one of the tables, its index and then its data
                6 => {
                    let (index, data) = [
                        (lighting::REG_TABLE_INDEX, lighting::REG_TABLE_DATA),
                        (proctex::REG_TABLE_INDEX, proctex::REG_TABLE_DATA),
                        (fog::REG_TABLE_INDEX, fog::REG_TABLE_DATA),
                    ][random.below(3)];
                    push_command(&mut list, index, 0xF, false, &[random.next() & 0x1FFF]);
                    let offset = random.below(8);
                    let count = if consecutive { 1 + random.below(8 - offset) } else { 1 + random.below(130) };
                    push_command(&mut list, data + offset, mask, consecutive, &random.words(count));
                }
                // the boolean and integer uniforms, and the entry point
                7 => {
                    if random.chance(50) {
                        let count = 1 + random.below(5);
                        let words = random.words(count);
                        push_command(&mut list, block + SHADER_BOOL_UNIFORMS, mask, true, &words);
                    } else {
                        push_command(&mut list, block + SHADER_ENTRY_POINT, mask, false, &[random.next()]);
                    }
                }
                // fixed attributes, the index and then three words each
                8 => {
                    let mut words = vec![random.below(15) as u32];
                    for _ in 0..random.below(4) {
                        let value = [0.5, -2.0, 0.25, 1.0].map(|c: f32| c * (1 + random.below(8)) as f32);
                        words.extend(pack(value));
                    }
                    if consecutive && words.len() <= 4 {
                        push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, mask, true, &words);
                    } else {
                        push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &words[..1]);
                        if words.len() > 1 {
                            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, mask, false, &words[1..]);
                        }
                    }
                }
                // draws, of no vertices, the renderer still hears of them
                9 => {
                    let register = if random.chance(50) { REG_DRAW_ARRAYS } else { REG_DRAW_ELEMENTS };
                    push_command(&mut list, register, mask, false, &[random.next()]);
                }
                // state running on into a shader unit's uniforms
                10 => {
                    let count = 1 + random.below(9);
                    let words = random.words(count);
                    push_command(&mut list, REG_VS_BLOCK - 2, mask, true, &words);
                }
                // a uniform upload w/ the data in single commands
                _ => {
                    push_command(&mut list, block + SHADER_UNIFORM_INDEX, 0xF, false, &[random.next() & 0x8000_007F]);
                    for _ in 0..random.below(9) {
                        push_command(&mut list, block + SHADER_UNIFORM_DATA + random.below(8), mask, false, &[random.next()]);
                    }
                }
            }
            // vertices sent one attribute at a time, drawn b4 whatever comes next, now and then a vertex left half sent
            if random.chance(30) {
                let mut words = Vec::new();
                for _ in 0..1 + random.below(6) {
                    let position = [random.below(5) as f32 - 2.0, random.below(5) as f32 - 2.0, 0.5, 1.0];
                    let color = [random.below(2) as f32, random.below(2) as f32, 1.0, 1.0];
                    words.extend(pack(position));
                    words.extend(pack(color));
                }
                words.truncate(words.len() - if random.chance(20) { random.below(6) } else { 0 });
                // w/o the index again they join the vertices b4 unless the command between drew those
                if random.chance(50) {
                    push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &[0xF]);
                }
                push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &words);
            }
        }
        list
    }

    /// lists of random commands of every shape w/ immediate mode vertices between them,
    /// whole and cut short anywhere, give what writing each word on its own gives
    #[test]
    fn random_lists_run_as_single_writes() {
        let mut random = Random(2);
        for case in 0..400 {
            let list = random_list(&mut random);
            let memory = FlatMemory(vec![0; 0x10000]);
            let setup = |memory: &mut FlatMemory, renderer: &mut dyn Renderer| gpu_for_immediate_draws(memory, renderer);
            run_both(&setup, &memory, &list, &format!("list {case}"));
            let cut = random.below(list.len() + 1);
            run_both(&setup, &memory, &list[..cut], &format!("list {case} cut to {cut} words"));
        }
    }

    /// a list w/ every shape that goes in one go, cut after each word, ends like it does a word at a time
    #[test]
    fn a_list_cut_anywhere_runs_as_single_writes() {
        let mut list = Vec::new();
        push_command(&mut list, 0x0010, 0xF, true, &[1, 2, 3, 4]);
        push_command(&mut list, 0x0020, 0x3, false, &[5, 6, 7]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[0x8000_0002, 1, 2, 3, 4, 5]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_UNIFORM_DATA, 0xF, false, &[6, 7, 8, 9, 10, 11, 12]);
        push_command(&mut list, REG_GS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[3, 4]);
        push_command(&mut list, REG_GS_BLOCK + SHADER_UNIFORM_DATA + 2, 0xF, true, &[13, 14, 15, 16]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[0x21 << 26, 0x22 << 26, 0x21 << 26]);
        push_command(&mut list, REG_VS_BLOCK + SHADER_DESCRIPTOR_DATA + 1, 0xF, true, &[17, 18, 19]);
        push_command(&mut list, lighting::REG_TABLE_DATA, 0xF, false, &[20, 21, 22, 23, 24]);
        push_command(&mut list, proctex::REG_TABLE_DATA + 3, 0xF, true, &[25, 26, 27]);
        push_command(&mut list, fog::REG_TABLE_DATA, 0xF, false, &[28, 29]);
        push_command(&mut list, 0x02FE, 0xF, true, &[30, 31, 32, 33]);
        for cut in 0..=list.len() {
            let memory = FlatMemory(vec![0; 0x3000]);
            run_both(&|memory, _| busy_gpu(3, memory), &memory, &list[..cut], &format!("cut to {cut} words"));
        }
    }

    /// vertices sent in immediate mode get drawn b4 each shape of command that goes in one go, not w/ the ones sent after it
    #[test]
    fn every_shape_draws_the_vertices_waiting_first() {
        let mov = 0x13 << 26;
        let identity = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        // register, mask, consecutive and the words of a command that leaves the drawing as it was
        let shapes: [(usize, u32, bool, &[u32]); 17] = [
            (0x0010, 0xF, false, &[1]),
            (0x0010, 0x0, false, &[1]),
            (0x0010, 0x3, false, &[1, 2, 3]),
            (0x0010, 0xF, true, &[1, 2, 3]),
            // state on into a table
            (lighting::REG_TABLE_DATA - 2, 0xF, true, &[1, 2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[2]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, false, &[2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[2, 1, 2, 3]),
            (REG_VS_BLOCK + SHADER_UNIFORM_DATA, 0xF, false, &[1, 2, 3]),
            (REG_GS_BLOCK + SHADER_UNIFORM_DATA + 1, 0xF, true, &[1, 2, 3]),
            (REG_VS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[mov]),
            (REG_GS_BLOCK + SHADER_PROGRAM_DATA, 0xF, false, &[mov, mov]),
            (REG_VS_BLOCK + SHADER_DESCRIPTOR_DATA, 0xF, false, &[identity]),
            (REG_GS_BLOCK + SHADER_DESCRIPTOR_DATA + 2, 0xF, true, &[1, 2]),
            (lighting::REG_TABLE_DATA, 0xF, false, &[1, 2]),
            (proctex::REG_TABLE_DATA + 1, 0xF, true, &[1, 2]),
            (fog::REG_TABLE_DATA, 0xF, false, &[1]),
        ];
        let triangle = |red: f32| {
            let corners = [[-1.0, -1.0, 0.0, 1.0], [3.0, -1.0, 0.0, 1.0], [-1.0, 3.0, 0.0, 1.0]];
            corners.iter().flat_map(|&corner| [pack(corner), pack([red, 0.0, 1.0, 1.0])]).flatten().collect::<Vec<u32>>()
        };
        for (register, mask, consecutive, words) in shapes {
            let mut list = Vec::new();
            push_command(&mut list, REG_FIXED_ATTRIBUTE_INDEX, 0xF, false, &[0xF]);
            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &triangle(1.0));
            push_command(&mut list, register, mask, consecutive, words);
            push_command(&mut list, REG_FIXED_ATTRIBUTE_DATA, 0xF, false, &triangle(0.0));
            let memory = FlatMemory(vec![0; 0x3000]);
            let setup = |memory: &mut FlatMemory, renderer: &mut dyn Renderer| gpu_for_immediate_draws(memory, renderer);
            let context = format!("register {register:#05X}");
            let gpu = run_both(&setup, &memory, &list, &context);
            assert_eq!((gpu.draw_calls, gpu.vertices_drawn), (2, 6), "{context}");
        }
    }

    /// a run of state ending at a jump (how titles call their models) takes the jump, and commands of every shape run on both sides of it
    #[test]
    fn a_run_of_state_ending_in_a_jump_takes_it() {
        const SUB: u32 = 0x2800;
        const RETURN: u32 = 0x2C00;
        let mut sub = Vec::new();
        push_command(&mut sub, REG_VS_BLOCK + SHADER_UNIFORM_INDEX, 0xF, true, &[0x8000_0004, 1, 2, 3, 4]);
        push_command(&mut sub, 0x0030, 0xF, true, &[5, 6, 7]);
        // jumps back thru channel 1, a run of state on the way
        push_command(&mut sub, REG_CMDBUF_SIZE0, 0xF, true, &[0, 1, 0, RETURN >> 3, 0, 1]);
        push_command(&mut sub, 0x0031, 0xF, false, &[0xDEAD]);
        let mut back = Vec::new();
        push_command(&mut back, 0x0032, 0xF, true, &[8]);
        let mut list = Vec::new();
        push_command(&mut list, 0x0020, 0xF, true, &[9, 10, 11]);
        let size = (sub.len() as u32 * 4).div_ceil(8);
        push_command(&mut list, REG_CMDBUF_SIZE0, 0xF, true, &[size, 0, SUB >> 3, 0, 1]);
        push_command(&mut list, 0x0033, 0xF, false, &[0xDEAD]);
        let mut memory = FlatMemory(vec![0; 0x3000]);
        for (address, words) in [(SUB, &sub), (RETURN, &back)] {
            for (i, word) in words.iter().enumerate() {
                memory.0[address as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
            }
        }
        run_both(&|_, _| Gpu::new(), &memory, &list, "jumps");
        let mut gpu = Gpu::new();
        let mut renderer = SoftwareRenderer::default();
        for (i, word) in list.iter().enumerate() {
            memory.0[LIST as usize + i * 4..][..4].copy_from_slice(&word.to_le_bytes());
        }
        gpu.process_command_list(&mut memory, &mut renderer, LIST, list.len() as u32 * 4);
        assert_eq!(gpu.internal[0x20..0x23], [9, 10, 11]);
        // the jumps leave the rest of the lists alone
        assert_eq!(gpu.internal[0x30..0x34], [5, 6, 8, 0], "both lists ran");
        assert_eq!(gpu.vertex_shader.float_uniforms[4].map(f32::to_bits), [4, 3, 2, 1]);
    }

    /// the byte masks a command can carry, a set bit for each byte written
    #[test]
    fn byte_masks_cover_the_bytes_their_bits_name() {
        for (mask, bits) in BYTE_MASKS.iter().enumerate() {
            for byte in 0..4 {
                assert_eq!(bits >> (byte * 8) & 0xFF, if mask & (1 << byte) != 0 { 0xFF } else { 0 }, "mask {mask:X}");
            }
        }
    }

    #[test]
    fn a_downscaling_transfer_averages_each_block() {
        let mut memory = FlatMemory(vec![0; 0x200]);
        let reds = [[0u8, 100, 200, 0], [100, 0, 0, 200]];
        for (y, row) in reds.iter().enumerate() {
            for (x, red) in row.iter().enumerate() {
                let at = 0x100 + (y * 4 + x) * 4;
                ColorFormat::Rgba8.encode([*red, 0, 0, 255], &mut memory.0[at..at + 4]);
            }
        }
        let mut gpu = Gpu::new();
        // linear in and out, RGBA8, 2x2 downscale, the output's size counts input pixels
        let flags = (1 << 1) | (1 << 5) | (2 << 24);
        gpu.display_transfer(&mut memory, 0x100, 0x180, 4 | (2 << 16), 4 | (2 << 16), flags);
        let red_at = |i: usize| ColorFormat::Rgba8.decode(&memory.0[0x180 + i * 4..0x184 + i * 4])[0];
        assert_eq!([red_at(0), red_at(1)], [50, 100]);
    }

    /// a transfer into the top screen's right-eye buffer happens only while
    /// something shows the right eye, one into the left eye's always.
    #[test]
    fn a_transfer_into_an_unshown_right_eye_is_left_out() {
        let transfer = |gpu: &mut Gpu, output: u32| {
            let mut memory = FlatMemory(vec![0; 0x400]);
            ColorFormat::Rgba8.encode([255, 0, 0, 255], &mut memory.0[0x100..0x104]);
            // linear in and out, RGBA8, one pixel
            gpu.display_transfer(&mut memory, 0x100, output, 1 | (1 << 16), 1 | (1 << 16), (1 << 1) | (1 << 5));
            memory.0[output as usize]
        };
        let mut gpu = Gpu::new();
        gpu.framebuffers[0] = FramebufferConfig { address_a_left: 0x200, address_a_right: 0x300, ..Default::default() };
        assert_eq!(transfer(&mut gpu, 0x300), 255, "shown by default");
        gpu.right_eye_shown = false;
        assert_eq!(transfer(&mut gpu, 0x300), 0, "the right eye's buffer left as it was");
        assert_eq!(transfer(&mut gpu, 0x200), 255, "the left eye's still written");
        // a screen without 3D has the same buffer for both eyes
        gpu.framebuffers[0].address_a_right = 0x200;
        assert_eq!(transfer(&mut gpu, 0x200), 255);
    }

    /// a flipped transfer cropping its input's lines writes its output as many bytes later as the cropped lines
    /// take except the last, the addr Tales of the Abyss gives is that far b4 its framebuffer
    #[test]
    fn a_flipped_cropped_transfer_starts_its_output_later() {
        let mut memory = FlatMemory(vec![0; 0x400]);
        // a 4x2 linear RGBA8 input, its first line red, its second green
        for x in 0..4 {
            ColorFormat::Rgba8.encode([255, 0, 0, 255], &mut memory.0[0x100 + x * 4..0x104 + x * 4]);
            ColorFormat::Rgba8.encode([0, 255, 0, 255], &mut memory.0[0x110 + x * 4..0x114 + x * 4]);
        }
        let mut gpu = Gpu::new();
        // linear in and out, cropped to two pixels a line, flipped, RGB8 out
        let flags = 1 | (1 << 1) | (1 << 2) | (1 << 5) | (1 << 12);
        gpu.display_transfer(&mut memory, 0x100, 0x200, 4 | (2 << 16), 2 | (2 << 16), flags);
        // two pixels cropped off one line before the last, three bytes each
        let pixel = |at: usize| ColorFormat::Rgb8.decode(&memory.0[at..at + 3]);
        let start = 0x200 + 2 * 3;
        assert_eq!(pixel(start), [0, 255, 0, 255], "the flipped output begins with the input's last line");
        assert_eq!(pixel(start + 2 * 3), [255, 0, 0, 255]);
        assert_eq!(&memory.0[0x200..start], &[0; 6], "nothing before where it starts");
    }
}

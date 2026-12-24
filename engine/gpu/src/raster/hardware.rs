//! filling triangles on the host's GPU thru Vulkan
//! the GPU runs the title's vertex shader, clips and culls, then does the expensive stuff, the pixels, texturing,
//! lighting, the combiners, the tests and blending
//! a draw w/ a geometry shader has the CPU work out its triangles like the software path does instead
//!
//! guest memory stays where images live between command lists
//! a buffer a list draws into goes up to the GPU the first time the list needs it,
//! unless it's still how the GPU left it,
//! and only comes back down when something else is about to read it (a texture, a fill or the CPU)
//!
//! a display transfer out of such a buffer runs on the GPU too, then its batch goes to the GPU w/o waiting for it,
//! along w/ a copy of the output for the host to read later
//! recording goes on in a second command buffer meanwhile, so the CPU rarely waits for the GPU

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError};
use std::thread;

use ash::vk;

use super::{BoundTexture, DepthMap, DrawnTexture, Pass, Screen, Wrap, TEXTURE_UNIT_BASES};
use crate::blend::LogicOp;
use crate::fog;
use crate::pack::Material;
use crate::proctex;
use crate::{Picture, ScreenRef};

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// process-wide time the emulation thread spent blocked on the GPU, as
// (count, nanoseconds). readbacks include the fence waits inside them
static FENCE_WAITS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));
static READBACKS: (AtomicU32, AtomicU64) = (AtomicU32::new(0), AtomicU64::new(0));

#[derive(Clone, Copy)]
enum Caller {
    Sync,
    Fill,
    Rows,
    Read,
    Flush,
    Picture,
    Room,
}

// per caller, count and nanoseconds. read is prepare_read, which is also
// counted under sync when it has to write back
static CALLERS: [(AtomicU32, AtomicU64); 7] = [const { (AtomicU32::new(0), AtomicU64::new(0)) }; 7];

fn note_caller(caller: Caller, start: std::time::Instant) {
    note_wait(&CALLERS[caller as usize], start);
}

/// returns and resets (count, time) per caller: sync, fill, rows, read,
/// flush, picture, room.
pub fn take_caller_stats() -> [(u32, std::time::Duration); 7] {
    std::array::from_fn(|i| (CALLERS[i].0.swap(0, Ordering::Relaxed), std::time::Duration::from_nanos(CALLERS[i].1.swap(0, Ordering::Relaxed))))
}

fn note_wait(bucket: &(AtomicU32, AtomicU64), start: std::time::Instant) {
    bucket.0.fetch_add(1, Ordering::Relaxed);
    bucket.1.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// returns and resets (fence waits, their time, readbacks, their time).
pub fn take_wait_stats() -> (u32, std::time::Duration, u32, std::time::Duration) {
    let take = |bucket: &(AtomicU32, AtomicU64)| (bucket.0.swap(0, Ordering::Relaxed), std::time::Duration::from_nanos(bucket.1.swap(0, Ordering::Relaxed)));
    let (waits, wait_time) = take(&FENCE_WAITS);
    let (reads, read_time) = take(&READBACKS);
    (waits, wait_time, reads, read_time)
}
use crate::format::{morton_offset, ColorFormat};
use crate::lighting::{self, Lighting, Tables};
use crate::registers::*;
use crate::device::SharedDevice;
use crate::shader::glsl::{self, SEMANTICS};
use crate::shader::{Program, ShaderUnit, Vec4, DESCRIPTOR_SIZE, INPUT_REGISTERS, PROGRAM_SIZE};
use crate::GpuMemory;
use hasher::{QuickMap, QuickSet};

mod hasher;
pub mod precompile;
mod trials;

const SHADE_SPIRV: &[u8] = include_bytes!("../../shaders/shade.vert.spv");
const VERTEX_SPIRV: &[u8] = include_bytes!("../../shaders/raster.vert.spv");
const FRAGMENT_SPIRV: &[u8] = include_bytes!("../../shaders/raster.frag.spv");
/// raster.frag built w/ WRITES_DEPTH, for the draws whose depth the rasterizer can't work out
const FRAGMENT_DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/raster_depth.frag.spv");
const TRANSFER_SPIRV: &[u8] = include_bytes!("../../shaders/transfer.comp.spv");
/// the transfer shaders' push constants, see shaders/transfer.comp.
const TRANSFER_CONSTANTS: usize = 13;
/// the pixels across and down of transfer.comp's groups, its local size.
const TRANSFER_GROUP: (u32, u32) = (32, 4);
const DEPTH_SPIRV: &[u8] = include_bytes!("../../shaders/depth.comp.spv");
const UPRIGHT_SPIRV: &[u8] = include_bytes!("../../shaders/upright.comp.spv");
/// upright.comp built w/ TO_IMAGE, for a presenter sharing the device
const UPRIGHT_IMAGE_SPIRV: &[u8] = include_bytes!("../../shaders/upright_image.comp.spv");
const TONE_SPIRV: &[u8] = include_bytes!("../../shaders/tone.comp.spv");

const COLOR_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const DEPTH_FORMAT: vk::Format = vk::Format::D24_UNORM_S8_UINT;
/// the depth format on GPUs that can't draw into DEPTH_FORMAT (AMD's and Apple's),
/// its floats standing for the console's 24 bits, see float_depth
const FLOAT_DEPTH_FORMAT: vk::Format = vk::Format::D32_SFLOAT_S8_UINT;

/// where a batch keeps its vertices, uniforms and uploads
const RING_SIZE: u64 = 64 << 20;
/// batches the GPU may be running while the next one's recorded, so emulation goes on meanwhile
const IN_FLIGHT: usize = 3;
/// a batch past this much runs b4 the next draw, so a draw always finds room
const RING_FLUSH: u64 = RING_SIZE / 2;
/// where vertex arrays that stay the same go once and stay, instead of into each batch's ring again, see Hardware::kept
const HEAP_SIZE: u64 = 32 << 20;
/// the heap starts over b4 a draw once this much is in it, each draw finding room for the 4 MiB of arrays raw_inputs hands over at most
const HEAP_FLUSH: u64 = HEAP_SIZE - (8 << 20);
/// how many arrays get looked out for, past that the ones seen once go (titles put what they write each frame
/// somewhere else each time), and past half of it in the heap it starts over
const MOST_ARRAYS: usize = 1 << 14;

/// a vertex is six vectors, position, color, texture coords 0 and 1, coord 2 w/ the mapped depth, the quaternion and the view vector
const VERTEX_SIZE: usize = 24 * 4;
/// the words of a draw's uniform block, the combiners, the texture units and the flags, then the lighting
/// the procedural texture's registers, at the end of the uniforms
const PROCTEX_WORDS: usize = 8;
/// the fog's color, and room
const FOG_WORDS: usize = 4;
const UNIFORM_WORDS: usize = 12 * 4 + 4 + 3 * 4 + 4 + 328 + PROCTEX_WORDS + FOG_WORDS;
const UNIFORM_SIZE: u64 = (UNIFORM_WORDS * 4) as u64;
/// 24 lighting tables of 256 entries, each a value and a step
/// the lighting tables, then the procedural texture's (its noise,
/// color map and alpha map as values and steps and its colors and their steps as two pairs each), then the fog's,
/// a value and a step per entry
const TABLES_SIZE: u64 = (24 * 256 + 3 * proctex::MAP_ENTRIES + 4 * proctex::COLOR_ENTRIES + fog::ENTRIES) as u64 * 8;
/// a set of tables as the batch copied it,
/// the hashes of the lighting tables and the generations of the procedural texture's and the fog's,
/// titles rarely change those
#[derive(Clone, Copy, PartialEq, Eq)]
struct TablesKey {
    light: [u64; lighting::TABLES],
    procedural: u64,
    fog: u64,
    read: Read,
}

/// the tables a draw reads, the lighting ones a bit each, and if the procedural texture's and the fog's
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Read {
    light: u32,
    procedural: bool,
    fog: bool,
}

/// a hash of a lighting table's entries
/// every step is one to one, so two tables apart in a single entry never share it, eight lanes so the multiplies overlap
fn table_hash(table: &[[f32; 2]; 256]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mix = |hash: u64, word: u64| {
        let mixed = (hash ^ word).wrapping_mul(K);
        mixed ^ (mixed >> 29)
    };
    let mut lanes: [u64; 8] = std::array::from_fn(|lane| (lane as u64 + 1).wrapping_mul(0xD6E8_FEB8_6659_FD93));
    for chunk in table.as_chunks::<8>().0 {
        for (lane, &[value, step]) in lanes.iter_mut().zip(chunk) {
            *lane = mix(*lane, u64::from(value.to_bits()) | u64::from(step.to_bits()) << 32);
        }
    }
    lanes.into_iter().fold(0, mix)
}

/// a shader program and its operand descriptors
const PROGRAM_BYTES: u64 = ((PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4) as u64;
/// the words of what a vertex shader reads besides its program, the float uniforms, the integer ones,
/// the bools and the entry point, the semantics, the depth map, the viewport,
/// and where each input register finds its attribute and what it reads w/o one
const SHADING_WORDS: usize = 96 * 4 + 4 * 4 + 4 + 24 + 4 + 4 + 16 * 4 + 16 * 4;
const SHADING_SIZE: u64 = (SHADING_WORDS * 4) as u64;
/// a semantic no output register carries, which takes its default
pub(super) const MISSING: u32 = u32::MAX;
/// a semantic in an output attribute past the enabled registers, zero
pub(super) const ZERO: u32 = u32::MAX - 1;

/// where each combiner stage's registers start
const STAGE_REGISTERS: [usize; 6] = [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8];
const REG_UPDATE_BUFFER: usize = 0x0E0;
const REG_BUFFER_COLOR: usize = 0x0FD;
const REG_BLEND_COLOR: usize = 0x103;

/// the PICA's comparisons in its own order
const COMPARES: [vk::CompareOp; 8] = [
    vk::CompareOp::NEVER,
    vk::CompareOp::ALWAYS,
    vk::CompareOp::EQUAL,
    vk::CompareOp::NOT_EQUAL,
    vk::CompareOp::LESS,
    vk::CompareOp::LESS_OR_EQUAL,
    vk::CompareOp::GREATER,
    vk::CompareOp::GREATER_OR_EQUAL,
];

/// what a draw needs from the rasterizer
pub(super) struct Draw<'a> {
    pub(super) registers: &'a [u32],
    pub(super) target: u32,
    pub(super) format: ColorFormat,
    pub(super) width: u32,
    pub(super) height: u32,
    /// the pixels the draw may touch, left, bottom, right and top in window coords, y up
    pub(super) scissor: [i32; 4],
    /// the depth and stencil buffer plus its bytes per sample, when the draw uses one
    pub(super) depth: Option<(u32, u32)>,
    pub(super) depth_map: DepthMap,
    pub(super) geometry: Geometry<'a>,
    pub(super) textures: &'a [Option<BoundTexture>; 3],
    pub(super) lighting: Option<&'a Lighting>,
    pub(super) tables: &'a Tables,
    /// whether the procedural texture is on, and its tables
    pub(super) proctex: bool,
    pub(super) proctex_tables: &'a proctex::Tables,
    /// whether the fog is on, and its table
    pub(super) fog: bool,
    pub(super) gas: Option<crate::gas::Accumulate>,
    pub(super) gas_shade: Option<crate::gas::Shade>,
    pub(super) fog_table: &'a fog::Table,
}

/// where something is staged in the ring, and its bytes
type Staged = (u64, u64);

/// where stage_shading put what the vertex shader reads
#[derive(Clone, Copy)]
struct ShadingStaged {
    /// the program, its uniforms, the inputs and the indices
    ranges: [Staged; 4],
    /// how wide the indices are, none for vertices in a row
    index_type: Option<vk::IndexType>,
    /// are the inputs the heap's instead of the ring's
    kept: bool,
    /// how the inputs lie
    layout: glsl::Layout,
}

/// what the command buffer was last set to draw w/, draws in a row mostly share it,
/// each draw setting only what it changes since a call into the driver for each costs more than comparing
/// a command buffer starts w/ nothing set
#[derive(Clone, Copy, Default)]
struct Set {
    pipeline: Option<vk::Pipeline>,
    viewport: Option<[u32; 6]>,
    cull: Option<vk::CullModeFlags>,
    topology: Option<vk::PrimitiveTopology>,
    scissor: Option<[i32; 4]>,
    depth_test: Option<bool>,
    depth_compare: Option<vk::CompareOp>,
    depth_write: Option<bool>,
    /// is the test on, its register, the op register and if the draw may write
    stencil: Option<(bool, u32, u32, bool)>,
    blend_constants: Option<[u32; 4]>,
    /// the blend's configuration and the color mask
    blend: Option<(Option<u32>, u32)>,
    logic_op: Option<Option<LogicOp>>,
}

/// the bindings of the draws' descriptor set, three textures, the uniforms, the tables, then the program,
/// its uniforms and the inputs of a draw the GPU shades
const BINDINGS: usize = 8;

/// a vertex array a draw read, what memory gave to tell if something wrote over it since,
/// and where the heap has it once it was seen the same twice
struct Seen {
    watch: u64,
    at: Option<u32>,
}

/// a draw as recorded once what it reads is staged, so the same draw can go into the twins of its buffers later
#[derive(Clone, Copy)]
struct Recorded {
    /// the samples a pixel of the rendering it goes into has, as its pipeline.
    samples: u32,
    color: usize,
    depth: Option<usize>,
    pipeline: vk::Pipeline,
    viewport: vk::Viewport,
    scissor: vk::Rect2D,
    cull: vk::CullModeFlags,
    depth_test: bool,
    depth_compare: vk::CompareOp,
    depth_write: bool,
    stencil_test: bool,
    /// the stencil test register and the stencil op one
    stencil: (u32, u32),
    writable: bool,
    blend_constants: [f32; 4],
    blend: Option<u32>,
    color_mask: u32,
    logic_op: Option<LogicOp>,
    views: [vk::ImageView; 3],
    samplers: [vk::Sampler; 3],
    uniforms: u64,
    tables: u64,
    /// what the vertex shader reads, for a draw the GPU shades
    shaded: Option<ShadingStaged>,
    /// where the vertices and the indices are, for one the CPU placed
    placed: (u64, u64),
    count: u32,
    topology: vk::PrimitiveTopology,
    /// left out by crate::EXPERIMENT.
    skip: bool,
}

/// the triangles of a draw
#[derive(Clone, Copy)]
pub(super) enum Geometry<'a> {
    /// shaded, clipped and culled on the CPU, placed vertices and the triangles (three indices each) that share them
    Placed { vertices: &'a [Screen], indices: &'a [u32] },
    /// for the GPU to shade
    Shaded(&'a Shading<'a>),
}

/// vertices the GPU runs the vertex shader over
pub(super) struct Shading<'a> {
    pub(super) unit: &'a ShaderUnit,
    pub(super) inputs: Inputs<'a>,
    /// how the inputs go together into triangles
    pub(super) primitives: Primitives<'a>,
    /// where each varying is in the output registers
    pub(super) semantics: [u32; 24],
    /// left, bottom, width and height
    pub(super) viewport: (f32, f32, f32, f32),
    /// the face culling register
    pub(super) cull: u32,
}

/// the inputs of each triangle of a draw, as the GPU puts them together
#[derive(Clone, Copy)]
pub(super) enum Primitives<'a> {
    /// three inputs a triangle
    Triangles(&'a [u32]),
    /// a list or a strip of the inputs, in a row or in the order the guest's own index buffer has them,
    /// which goes to the GPU nearly as is instead of three indices a triangle
    Raw { strip: bool, order: RawOrder<'a> },
}

/// which input each vertex of a draw from raw arrays is
#[derive(Clone, Copy)]
pub(super) enum RawOrder<'a> {
    /// that many, the first input on
    InARow(usize),
    /// the guest's index buffer, a byte an index or a halfword when short, minus the first index, which the arrays start at
    Indexed { bytes: &'a [u8], short: bool, first: u32 },
}

impl RawOrder<'_> {
    pub(super) fn len(&self) -> usize {
        match *self {
            RawOrder::InARow(count) => count,
            RawOrder::Indexed { bytes, short, .. } => bytes.len() >> short as u32,
        }
    }
}

impl Primitives<'_> {
    /// the vertices the GPU takes, a list's last triangle whole
    fn count(&self) -> usize {
        match *self {
            Primitives::Triangles(indices) => indices.len(),
            Primitives::Raw { strip: true, order } => order.len(),
            Primitives::Raw { strip: false, order } => order.len() / 3 * 3,
        }
    }

    pub(super) fn triangles(&self) -> usize {
        match *self {
            Primitives::Raw { strip: true, order } => order.len().saturating_sub(2),
            _ => self.count() / 3,
        }
    }

    fn topology(&self) -> vk::PrimitiveTopology {
        match *self {
            Primitives::Raw { strip: true, .. } => vk::PrimitiveTopology::TRIANGLE_STRIP,
            _ => vk::PrimitiveTopology::TRIANGLE_LIST,
        }
    }
}

/// a draw's input registers, as the vertex shader gets them
#[derive(Clone, Copy)]
pub(super) enum Inputs<'a> {
    /// each vertex's registers, worked out on the CPU
    Decoded(&'a [[Vec4; INPUT_REGISTERS]]),
    /// the vertex arrays as guest memory holds them, the shader working out each vertex's registers itself
    Raw(&'a RawInputs),
}

/// a draw's vertex arrays for the GPU to decode
#[derive(Default)]
pub(super) struct RawInputs {
    /// each array's bytes from the first vertex the draw uses to the last, as an addr and a length in one piece of host memory
    pub(super) arrays: Vec<(u32, u32)>,
    /// for each input register, the attribute an array gives it
    pub(super) fields: [Option<RawField>; INPUT_REGISTERS],
    /// what each register reads where no attribute gives a component
    pub(super) defaults: [Vec4; INPUT_REGISTERS],
}

/// where an attribute is in its array, and what it is
#[derive(Clone, Copy)]
pub(super) struct RawField {
    pub(super) array: usize,
    /// from one vertex to the next, and from a vertex's start, in bytes
    pub(super) stride: u32,
    pub(super) offset: u32,
    /// signed byte, byte, signed short or float, and how many components
    pub(super) ty: u32,
    pub(super) count: u32,
}

/// a block of words a draw stages (the uniforms or whatever else the vertex shader reads), and the last one of its kind the batch holds
#[derive(Default)]
struct Block {
    /// the words being gathered
    words: Vec<u32>,
    /// the words staged last, and where, till the batch is handed over
    last: Vec<u32>,
    at: Option<u64>,
}

impl Block {
    /// where the batch holds the words gathered, when they're the words the last block of the kind staged
    fn staged(&self) -> Option<u64> {
        self.at.filter(|_| self.words == self.last)
    }

    /// the words gathered went into the batch at offset
    fn staged_at(&mut self, offset: u64) {
        std::mem::swap(&mut self.words, &mut self.last);
        self.at = Some(offset);
    }
}

fn vk_error(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |error| format!("could not {what}, {error}")
}

struct Buffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    mapped: *mut u8,
    /// the host's view needs invalidating b4 it reads what the GPU wrote
    incoherent: bool,
}

#[derive(Clone, Copy)]
struct TransferView {
    image: vk::Image,
    view: vk::ImageView,
    usage: vk::ImageUsageFlags,
}

/// what the samples of a buffer hold of it. what else writes the buffer makes that nothing (transition_image).
#[derive(Clone, Copy)]
enum SamplesHold {
    /// and what took them, for Timing::smoothed
    Nothing(&'static str),
    /// what was drawn last, but it wasn't stored
    Dropped,
    /// the clear the buffer had since, over so much of it
    Clear(PendingClear, vk::Rect2D),
    /// what was drawn, over so much of it
    Drawn(vk::Rect2D),
    /// nothing yet, but they may start as the buffer's pixels, see Hardware::spread
    Pixels,
}

/// whether a rectangle holds all of another.
fn holds(whole: vk::Rect2D, part: vk::Rect2D) -> bool {
    let ends = |r: vk::Rect2D| (r.offset.x + r.extent.width as i32, r.offset.y + r.extent.height as i32);
    let ((x, y), (px, py)) = (ends(whole), ends(part));
    whole.offset.x <= part.offset.x && whole.offset.y <= part.offset.y && px <= x && py <= y
}

/// what two rectangles share, nothing of a size where they are apart.
fn shared(a: vk::Rect2D, b: vk::Rect2D) -> vk::Rect2D {
    let span = |a: i32, a_len: u32, b: i32, b_len: u32| {
        let start = a.max(b);
        (start, (a + a_len as i32).min(b + b_len as i32).max(start) - start)
    };
    let (x, width) = span(a.offset.x, a.extent.width, b.offset.x, b.extent.width);
    let (y, height) = span(a.offset.y, a.extent.height, b.offset.y, b.extent.height);
    vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width: width as u32, height: height as u32 } }
}

impl Image {
    fn transfer_view(&self) -> TransferView {
        TransferView { image: self.image, view: self.view, usage: self.usage }
    }
}

struct Image {
    usage: vk::ImageUsageFlags,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    /// the layout what's recorded so far leaves it in. the one rule for all of them: whatever uses an image names
    /// the layout it needs and goes there with transition_image, which records nothing when it's there already.
    /// GENERAL is only for what a compute shader writes, and for a copy inside one image
    layout: vk::ImageLayout,
    /// the layout the batches handed to the GPU leave a surface's image in, which is what a presenter finds, see hand_over
    submitted: vk::ImageLayout,
    aspect: vk::ImageAspectFlags,
    levels: u32,
    storage: bool,
    /// may be drawn into multisampled, see samples_into, and made so that a rendering's samples can start and end as its
    /// one pixel, see MULTISAMPLED.
    multisampled: bool,
    samples_of_one: bool,
    /// the samples a multisampled rendering left, where they are kept, and what they hold, see samples_for.
    samples: Option<Box<Image>>,
    samples_hold: SamplesHold,
    /// a sampled depth and stencil image's views of its depth and of its
    /// stencil alone, which a shader reads them through, see copy_depth.
    aspect_views: Option<[vk::ImageView; 2]>,
    /// where in a pooled block of memory it lies, and how far that reaches,
    /// none when the memory is its own.
    pooled: Option<(u64, u64)>,
}

/// device memory pictures are carved from, rather than one allocation each.
const POOL_BLOCK: u64 = 64 << 20;

struct HeapBlock {
    memory: vk::DeviceMemory,
    kind: u32,
    size: u64,
    /// the free (offset, length) ranges, by offset, none touching.
    free: Vec<(u64, u64)>,
}

/// takes size bytes at align from the first free range with room.
fn carve(free: &mut Vec<(u64, u64)>, size: u64, align: u64) -> Option<u64> {
    let (index, start) = free.iter().enumerate().find_map(|(i, &(at, len))| {
        let start = at.next_multiple_of(align.max(1));
        (start + size <= at + len).then_some((i, start))
    })?;
    let (at, len) = free.remove(index);
    let mut put = index;
    if start > at {
        free.insert(put, (at, start - at));
        put += 1;
    }
    if start + size < at + len {
        free.insert(put, (start + size, at + len - start - size));
    }
    Some(start)
}

/// gives a range back, joining the ranges it touches.
fn uncarve(free: &mut Vec<(u64, u64)>, at: u64, size: u64) {
    let index = free.partition_point(|&(from, _)| from < at);
    free.insert(index, (at, size));
    if index + 1 < free.len() && free[index].0 + free[index].1 == free[index + 1].0 {
        free[index].1 += free[index + 1].1;
        free.remove(index + 1);
    }
    if index > 0 && free[index - 1].0 + free[index - 1].1 == free[index].0 {
        free[index - 1].1 += free[index].1;
        free.remove(index);
    }
}

/// a picture whose texels are being copied to staging memory on another
/// thread, to be uploaded from there once done.
struct Copying {
    staging: Buffer,
    done: Arc<std::sync::atomic::AtomicBool>,
    picture: Arc<crate::pack::Picture>,
    used: u64,
}

fn layout_stage_access(layout: vk::ImageLayout) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    match layout {
        vk::ImageLayout::UNDEFINED => (vk::PipelineStageFlags2::TOP_OF_PIPE, vk::AccessFlags2::NONE),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        ),
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS,
            vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COMPUTE_SHADER,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
        ),
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags2::TRANSFER,
            vk::AccessFlags2::TRANSFER_READ,
        ),
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::PipelineStageFlags2::TRANSFER,
            vk::AccessFlags2::TRANSFER_WRITE,
        ),
        _ => (
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
        ),
    }
}

fn transition_image(
    device: &ash::Device,
    commands: vk::CommandBuffer,
    barriers: &mut u64,
    img: &mut Image,
    new_layout: vk::ImageLayout,
) {
    if matches!(new_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL | vk::ImageLayout::GENERAL) {
        img.samples_hold = SamplesHold::Nothing("written");
    }
    if img.layout == new_layout {
        return;
    }
    let stage_access = |layout: vk::ImageLayout| {
        let (mut stage, mut access) = layout_stage_access(layout);
        // the samples of a depth buffer become one a pixel where colors are written
        if img.multisampled && layout == vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL {
            stage |= vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
            access |= vk::AccessFlags2::COLOR_ATTACHMENT_WRITE;
        }
        (stage, access)
    };
    let (src_stage, src_access) = stage_access(img.layout);
    let (dst_stage, dst_access) = stage_access(new_layout);
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(img.aspect)
        .level_count(img.levels)
        .layer_count(1);
    let barrier = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .src_access_mask(src_access)
        .dst_stage_mask(dst_stage)
        .dst_access_mask(dst_access)
        .old_layout(img.layout)
        .new_layout(new_layout)
        .image(img.image)
        .subresource_range(range)];
    unsafe {
        device.cmd_pipeline_barrier2(commands, &vk::DependencyInfo::default().image_memory_barriers(&barrier));
    }
    img.layout = new_layout;
    *barriers += 1;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Color(ColorFormat),
    /// bytes per sample, 2 for D16, 3 for D24 and 4 for D24S8
    Depth(u32),
}

impl Kind {
    fn bytes(self) -> u32 {
        match self {
            Kind::Color(format) => format.bytes_per_pixel() as u32,
            Kind::Depth(bytes) => bytes,
        }
    }
}

#[derive(Clone, Copy)]
enum PendingClear {
    Color(vk::ClearColorValue),
    Depth(vk::ClearDepthStencilValue),
}

impl PendingClear {
    fn new(kind: Kind, pixel: &[u8]) -> Self {
        match kind {
            Kind::Color(format) => Self::Color(vk::ClearColorValue { float32: format.decode(pixel).map(|c| c as f32 / 255.0) }),
            Kind::Depth(sample) => {
                let (depth, stencil) = match sample {
                    2 => (((u16::from_le_bytes([pixel[0], pixel[1]]) as u64 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32, 0),
                    3 => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), 0),
                    _ => (u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]), pixel[3] as u32),
                };
                Self::Depth(vk::ClearDepthStencilValue { depth: float_depth(depth), stencil })
            }
        }
    }

    fn same(self, other: Self) -> bool {
        match (self, other) {
            // SAFETY: any bytes are a u32
            (Self::Color(a), Self::Color(b)) => unsafe { a.uint32 == b.uint32 },
            (Self::Depth(a), Self::Depth(b)) => a.depth == b.depth && a.stencil == b.stencil,
            _ => false,
        }
    }

    fn value(self) -> vk::ClearValue {
        match self {
            Self::Color(color) => vk::ClearValue { color },
            Self::Depth(depth_stencil) => vk::ClearValue { depth_stencil },
        }
    }
}

/// a color or depth buffer of the guest's, kept on the GPU w/ its rows bottom first, the other way from memory, see draw
struct Surface {
    /// Pending initialization belongs to these physical images, independently.
    pending_clear: [Option<PendingClear>; 2],
    image: Image,
    addr: u32,
    width: u32,
    height: u32,
    kind: Kind,
    /// tiled like the PICA draws, or in plain rows, like a display transfer can leave its output
    tiled: bool,
    /// the guest's bytes the last time the image matched them
    shadow: Vec<u8>,
    /// the pixel all of those are, when a fill left them like that or memory held nothing else, standing in for them
    /// a frame's fills would copy MBs into shadows, and memory compares faster w/ a pixel
    pixel: Option<[u8; 4]>,
    /// what memory gave to watch the buffer's bytes when they last held what the shadow does
    /// while nothing wrote over them since, a lookup takes them as unchanged instead of comparing them again
    watch: Option<u64>,
    /// the image is known to match guest memory in this batch
    checked: bool,
    /// the rows drawn into since guest memory last got the image, rows of memory from the buffer's start, whole rows of tiles
    dirty: Option<(u32, u32)>,
    /// tile-aligned column span drawn into since guest memory last got the image
    dirty_x: Option<(u32, u32)>,
    /// the rows of those whose reads the CPU was told to ask for first
    guarded: Option<(u32, u32)>,
    /// and those its writes have to wait for, see guard_writes
    write_guarded: Option<(u32, u32)>,
    /// rows a fill cleared while others it drew hadn't come down, another surface over the same memory may have drawn over them since
    cleared: Option<(u32, u32)>,
    /// bytes a fill wrote after the GPU drew there, from the buffer's start,
    /// memory's from then on and none of the image's, what it drew past them still has to come down, around them
    stale: Option<(u32, u32)>,
    capture: Option<Capture>,
    /// when drawing scaled, an image at the console's res the surface goes thru on its way to and from guest
    /// memory, plus a copy of the scaled image for showing it
    native: Option<Image>,
    screen: Option<Capture>,
    /// the picture screen would copy out, kept on the GPU instead when the presenter shares the device
    upright: Option<Upright>,
    /// counts the changes to the image, for the textures copied from it
    generation: u64,
    /// the buffer as frame interpolation's in between picture has it, kept made for next time once it no longer differs
    twin: Option<Image>,
    /// the twin holds the buffer in between, which differs from the image
    twinned: bool,
    /// the buffer at half the scale, kept made once bottom-screen draws went into it, see
    /// halve_for_draw.
    half: Option<Image>,
    /// half holds the buffer in place of the image, which is out of date until unhalve.
    halved: bool,
    /// counts the changes to the twin, as generation does the image's
    twin_generation: u64,
    /// the twin turned upright, as upright has the image
    twin_upright: Option<Upright>,
    /// the screen picture a transfer left, which the presenter draws straight from the surface or, where it
    /// takes upright copies, is turned upright once shown, see Shot, and the same for the picture in between.
    shot: Option<Shot>,
    twin_shot: Option<Shot>,
    /// captures for the host replaced before anything read them, in a row, and whether
    /// the surface is captured no more after so many: buffers in between that only the GPU
    /// reads, a blur's steps, cost a download each frame for nothing (B05). a write-back
    /// that finds it uncaptured downloads it as for any other and turns capturing on again.
    captures_unread: u8,
    uncaptured: bool,
    /// the batch that last drew a model into it, and the one that last transferred it to a
    /// screen, 0 for none, see Hardware::samples_into.
    modelled: u64,
    transferred: u64,
    /// of a depth buffer, the color buffer last drawn with it since it was cleared, 0 for none.
    depth_drawn: u32,
    /// drawn into since its picture was last shown, a depth buffer's with the color buffer's. only noted with
    /// anti-aliasing of models.
    begun: bool,
    /// the batch that last went on drawing multisampled into what it held, see Hardware::lost.
    samples_asked: u64,
    /// the batch being recorded when a screen last asked for the surface's picture, or
    /// when it was made, see UNSHOWN_BATCHES.
    asked: u64,
    /// merged into a surface that contains its memory (see Hardware::merge_into_containing):
    /// it holds nothing of its own any more and no lookup finds it. kept rather than
    /// removed, other code holds surfaces by index.
    retired: bool,
}

impl Surface {
    fn size(&self) -> u32 {
        self.width * self.height * self.kind.bytes()
    }

    /// horizontal image scale factor for this surface: halves 2x1 SSAA tiled render targets
    /// (width >= 480, e.g. 512x400 resolved to 240x400) so `scale`x stays true 1:1 `scale`x instead of 2*scale.
    fn scale_x(&self, scale: u32, gpu_tile_ops: bool) -> u32 {
        surface_scale_x(self.width, self.tiled, scale, gpu_tile_ops)
    }

    fn overlaps(&self, addr: u32, len: u32) -> bool {
        addr < self.addr + self.size() && self.addr < addr + len
    }

    /// the bytes a row of the buffer takes
    fn row_bytes(&self) -> u32 {
        self.width * self.kind.bytes()
    }

    /// does the shadow hold bytes over a range of the buffer's memory (one starting at a pixel), the shadow holds all of the buffer or none
    fn shadows(&self, range: std::ops::Range<usize>, bytes: &[u8]) -> bool {
        match self.pixel {
            Some(pixel) => {
                debug_assert!(range.start.is_multiple_of(self.kind.bytes() as usize));
                range.end <= self.size() as usize
                    && bytes.len() == range.len()
                    && crate::pattern::holds(bytes, &pixel[..self.kind.bytes() as usize])
            }
            None => self.shadow.get(range) == Some(bytes),
        }
    }

    /// has the shadow hold the buffer's bytes as memory does, thru the pixel they all are when they are,
    /// like memory under a buffer the GPU draws often is
    fn keep(&mut self, bytes: &[u8]) {
        self.watch = None;
        let bpp = self.kind.bytes() as usize;
        let size = self.size() as usize;
        match bytes.get(..bpp).filter(|pixel| bytes.len() == size && crate::pattern::holds(bytes, pixel)) {
            Some(pixel) => self.keep_pixel(pixel),
            None => {
                // copied, so each shadow keeps a size of its own
                self.pixel = None;
                self.shadow.clear();
                self.shadow.extend_from_slice(bytes);
            }
        }
    }

    /// has the shadow hold the pixel all over the buffer
    fn keep_pixel(&mut self, pixel: &[u8]) {
        self.watch = None;
        let mut kept = [0; 4];
        kept[..pixel.len()].copy_from_slice(pixel);
        self.pixel = Some(kept);
    }

    /// has the shadow hold the pixel over a range of the buffer's memory (one starting at a pixel) when it holds the buffer at all
    fn keep_rows(&mut self, range: std::ops::Range<usize>, pixel: &[u8]) {
        // a shadow all of the same pixel holds them already
        if self.pixel.is_none_or(|kept| kept[..pixel.len()] != *pixel) {
            if let Some(shadow) = self.shadow().get_mut(range) {
                crate::pattern::fill(shadow, pixel);
            }
        }
    }

    /// the shadow's bytes, written out where a pixel stood in for them
    fn shadow(&mut self) -> &mut Vec<u8> {
        // whatever is done with it, memory is to be compared with it again
        self.watch = None;
        if let Some(pixel) = self.pixel.take() {
            self.shadow.resize(self.size() as usize, 0);
            crate::pattern::fill(&mut self.shadow, &pixel[..self.kind.bytes() as usize]);
        }
        &mut self.shadow
    }

    /// is guest memory over a range behind the image, where the GPU drew
    /// titles pack buffers tightly, one's unused rows can be another's, and only rows really drawn matter
    fn dirty_overlaps(&self, addr: u32, len: u32) -> bool {
        self.dirty.is_some_and(|(start, end)| {
            let (from, to) = (self.addr + start * self.row_bytes(), self.addr + end * self.row_bytes());
            let overlaps = |from: u32, to: u32| from < to && addr < to && from < addr + len;
            match self.stale {
                // what a fill wrote over since is memory's
                Some((stale_from, stale_to)) => {
                    overlaps(from, to.min(self.addr + stale_from)) || overlaps(from.max(self.addr + stale_to), to)
                }
                None => overlaps(from, to),
            }
        })
    }

    /// a fill wrote over some of the bytes it drew, those are memory's now,
    /// the rest of what it drew stays on the GPU till something needs it
    /// false when they don't join the bytes already stale, one span holds them all
    fn supersede(&mut self, addr: u32, len: u32) -> bool {
        let start = addr.max(self.addr) - self.addr;
        let end = ((addr as u64 + len as u64).min(self.addr as u64 + self.size() as u64) - self.addr as u64) as u32;
        let joined = match self.stale {
            None => Some((start, end)),
            Some((from, to)) if start <= to && from <= end => Some((from.min(start), to.max(end))),
            Some(_) => None,
        };
        if let Some(span) = joined {
            self.stale = Some(span);
            // memory is newer than the image there, a draw looks again
            self.checked = false;
        }
        joined.is_some()
    }

    /// whether a fill has since written over every byte the GPU drew, so that memory holds the
    /// newest of all of them and nothing of the image needs to come down.
    fn drawn_is_superseded(&self) -> bool {
        self.dirty.is_some() && self.stale.is_some() && !self.dirty_overlaps(self.addr, self.size())
    }

    /// drops what the GPU drew, which memory has been written over since: what a write-back of
    /// it would leave (see store), without reading the image from the GPU. the image is behind
    /// memory, which it takes again before it is used.
    fn forget_superseded(&mut self) {
        self.dirty = None;
        self.dirty_x = None;
        self.guarded = None;
        self.write_guarded = None;
        self.cleared = None;
        self.stale = None;
        self.shadow.clear();
        self.pixel = None;
        self.watch = None;
        self.checked = false;
    }

    /// the GPU changed rows of the image, rows of memory from the start
    fn drew(&mut self, (start, end): (u32, u32)) {
        self.drew_rect((start, end), (0, self.width));
    }

    /// the GPU changed a tile-aligned rectangle of the image, rows of memory from the start and columns from the left
    fn drew_rect(&mut self, (start, end): (u32, u32), (left, right): (u32, u32)) {
        let rows = ((start / 8 * 8).min(self.height), end.div_ceil(8).saturating_mul(8).min(self.height));
        let cols = ((left / 8 * 8).min(self.width), right.div_ceil(8).saturating_mul(8).min(self.width));
        self.dirty = Some(match self.dirty {
            Some((from, to)) => (from.min(rows.0), to.max(rows.1)),
            None => rows,
        });
        if cols.0 < cols.1 {
            self.dirty_x = Some(match self.dirty_x {
                Some((from, to)) => (from.min(cols.0), to.max(cols.1)),
                None => cols,
            });
        }
        self.replaced();
    }

    /// the GPU changed the whole image
    fn changed(&mut self) {
        self.drew((0, self.height));
    }

    /// has the CPU's reads of the rows drawn ask for them first, till guest memory gets them, draw only does it for depth buffers
    fn guard<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.guarded, self.dirty, self.addr, row) {
            memory.guard(addr, len);
        }
    }

    /// has the rows drawn reach guest memory b4 the CPU writes over them, like on the console where the GPU put its pixels there at once
    /// a title can put something else where a buffer it's done w/ was, which the drawing written back later would break
    fn guard_writes<M: GpuMemory>(&mut self, memory: &mut M) {
        let row = self.row_bytes();
        if let Some((addr, len)) = widen(&mut self.write_guarded, self.dirty, self.addr, row) {
            memory.guard_writes(addr, len);
        }
    }

    /// the image holds something new, the copies of it are old
    fn replaced(&mut self) {
        self.generation += 1;
        for capture in [&mut self.capture, &mut self.screen].into_iter().flatten() {
            capture.current = false;
        }
        if let Some(upright) = &mut self.upright {
            upright.current = false;
        }
    }

    /// what a capture holds, when it still has the image
    fn captured(&self) -> Option<&Capture> {
        self.capture.as_ref().filter(|capture| self.dirty.is_some() && capture.current)
    }

    /// the buffer is the same in between as it is, all of it was cleared or memory gave it
    fn untwin(&mut self) {
        self.twinned = false;
    }

    /// something was drawn into the twin
    fn twin_changed(&mut self) {
        self.twin_generation += 1;
    }
}

/// a compute pass pushed its descriptors, so the draws after it push all of theirs again.
/// the Adreno 740's driver (0676.53) lets a set pushed for compute disturb the one pushed
/// for graphics, and a draw that pushed only the bindings that changed since the last draw
/// read the rest wrong: Fire Emblem Awakening's ground, drawn right after the copy of the
/// shadows it grabbed, lost its lighting, and its glow, drawn from the same copy made again,
/// went missing (B07).
fn compute_pushed(pushed: &mut [Option<[u64; 3]>; BINDINGS]) {
    *pushed = [None; BINDINGS];
}

/// whether descriptors are pushed (VK_KHR_push_descriptor) rather than written into
/// descriptor sets, and never where the GPU has no such extension (Arm's Mali). Qualcomm's own driver (the Adreno 740's 0676.53) frees memory inside
/// vkCmdPushDescriptorSetKHR and writes to it later, about once a push, whole sets or
/// some bindings alike (Android malloc_debug free_track, Fire Emblem Awakening and Echoes),
/// which corrupted the heap until Echoes crashed (B09). DuckStation and yuzu turn push
/// descriptors off on that driver too. ZAKURO_PUSH_DESCRIPTORS=1 or 0 overrides the choice.
fn pushes_descriptors(instance: &ash::Instance, physical: vk::PhysicalDevice) -> bool {
    if !has_push_descriptor(instance, physical) {
        return false;
    }
    if let Ok(value) = std::env::var("ZAKURO_PUSH_DESCRIPTORS") {
        return value != "0";
    }
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
    // SAFETY: the physical device came from this instance, which is Vulkan 1.3
    unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
    driver.driver_id != vk::DriverId::QUALCOMM_PROPRIETARY
}

/// a descriptor set layout's flags: pushed, or for sets from a pool.
fn set_layout_flags(pushes: bool) -> vk::DescriptorSetLayoutCreateFlags {
    if pushes {
        vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR
    } else {
        vk::DescriptorSetLayoutCreateFlags::empty()
    }
}

/// the sets a pool holds, and the descriptors of each kind, enough for that many of the
/// biggest set: a draw's (3 samplers, a uniform buffer, 4 storage buffers) or a dispatch's.
const SETS_PER_POOL: u32 = 1024;

/// the descriptor sets of a batch where descriptors are not pushed: pools, added as the
/// batch needs more, all reset once the GPU is done with it.
#[derive(Default)]
struct SetPools {
    pools: Vec<vk::DescriptorPool>,
    /// the pool sets come from, the ones before it full.
    current: usize,
}

impl SetPools {
    /// a set of the layout, from the current pool or the next, made if there is none.
    fn allocate(&mut self, device: &ash::Device, layout: vk::DescriptorSetLayout) -> Result<vk::DescriptorSet, String> {
        let layouts = [layout];
        loop {
            let fresh = self.current == self.pools.len();
            if fresh {
                let sizes = [
                    (vk::DescriptorType::COMBINED_IMAGE_SAMPLER, 3),
                    (vk::DescriptorType::UNIFORM_BUFFER, 2),
                    (vk::DescriptorType::STORAGE_BUFFER, 3),
                    (vk::DescriptorType::STORAGE_IMAGE, 3),
                    (vk::DescriptorType::SAMPLED_IMAGE, 2),
                ]
                .map(|(kind, count)| vk::DescriptorPoolSize::default().ty(kind).descriptor_count(count * SETS_PER_POOL));
                let info = vk::DescriptorPoolCreateInfo::default().max_sets(SETS_PER_POOL).pool_sizes(&sizes);
                // SAFETY: a valid create info
                let pool = unsafe { device.create_descriptor_pool(&info, None) }.map_err(vk_error("create a descriptor pool"))?;
                self.pools.push(pool);
            }
            let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pools[self.current]).set_layouts(&layouts);
            // SAFETY: the pool is ours and only this thread allocates from it
            match unsafe { device.allocate_descriptor_sets(&info) } {
                Ok(sets) => return Ok(sets[0]),
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) if !fresh => self.current += 1,
                Err(error) => return Err(vk_error("allocate a descriptor set")(error)),
            }
        }
    }

    /// frees every set, once the GPU is done with the batch that used them.
    fn reset(&mut self, device: &ash::Device) -> Result<(), String> {
        for &pool in &self.pools[..(self.current + 1).min(self.pools.len())] {
            // SAFETY: the batch that used the sets is done
            unsafe { device.reset_descriptor_pool(pool, vk::DescriptorPoolResetFlags::empty()) }.map_err(vk_error("reset a descriptor pool"))?;
        }
        self.current = 0;
        Ok(())
    }

    fn destroy(&self, device: &ash::Device) {
        for &pool in &self.pools {
            // SAFETY: the GPU is done with every batch
            unsafe { device.destroy_descriptor_pool(pool, None) };
        }
    }
}

/// what a surface's picture, or its picture in between, is up to: the generation of the image
/// the presenter would draw it from, see Shot.
fn shot_generation(surface: &Surface, twin: bool) -> u64 {
    if twin && surface.twinned { surface.twin_generation } else { surface.generation }
}

/// the format, uses and aspects of the image a surface of a kind draws into, depth buffers in the depth format given
/// color render targets omit STORAGE so mobile TBDR GPUs (e.g. Adreno) keep UBWC tile compression enabled;
/// display_transfer outputs request storage=true
fn surface_image(kind: Kind, depth_format: vk::Format, storage: bool) -> (vk::Format, vk::ImageUsageFlags, vk::ImageAspectFlags) {
    let (format, usage, aspect) = match kind {
        Kind::Color(_) => {
            // sampled too: a presenter sharing the device draws a screen straight from it, see upright_screen
            let mut u = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED;
            if storage {
                u |= vk::ImageUsageFlags::STORAGE;
            }
            (COLOR_FORMAT, u, vk::ImageAspectFlags::COLOR)
        }
        Kind::Depth(_) => (
            depth_format,
            // sampled too: copy_depth reads a texture's depth and stencil straight from it
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        ),
    };
    (format, usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST, aspect)
}

/// how big a game's pipelines get b4 they're thrown away and compiled again, a session of Ocarina of Time 3D makes 1.3 MB of them
const MOST_PIPELINE_BYTES: u64 = 64 << 20;

/// where the pipelines compiled for a game are kept, the system's place for caches
/// each game keeps its own, all of them in one file just grew (every game played and every Zakuro version) to
/// hundreds of MBs read into memory at every start
/// the tests keep none, theirs are no use to anyone playing
pub(crate) fn pipeline_cache(title: u64) -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    if let Some(explicit) = std::env::var_os("ZAKURO_PIPELINE_CACHE").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(explicit));
    }
    let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(std::path::PathBuf::from);
    let dir = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Caches"))
    } else {
        var("XDG_CACHE_HOME").or_else(|| var("HOME").map(|home| home.join(".cache")))
    }?;
    let dir = dir.join("zakuro");
    // the one file every game shared before
    let old = dir.join("pipelines.bin");
    if old.exists() {
        match std::fs::remove_file(&old) {
            Ok(()) => log::info!("removed {}, each game keeps its own pipelines now", old.display()),
            Err(error) => log::warn!("could not remove {}, {error}", old.display()),
        }
    }
    Some(dir.join("pipelines").join(format!("{title:016X}.bin")))
}

/// the pipelines kept for a game, none when there are none or they grew past MOST_PIPELINE_BYTES, which then go
fn read_pipeline_cache(path: &std::path::Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MOST_PIPELINE_BYTES {
        log::info!("the {} MB of pipelines in {} are compiled again", size >> 20, path.display());
        let _ = std::fs::remove_file(path);
        return None;
    }
    std::fs::read(path).ok()
}

/// keeps the pipelines compiled so far for the next run, via a file of its own, so a run killed halfway leaves the last one whole
fn save_pipeline_cache(device: &ash::Device, cache: vk::PipelineCache, path: &std::path::Path) {
    // safe bc the cache is the device's, and taking its data needs nobody else to keep off it
    let data = match unsafe { device.get_pipeline_cache_data(cache) } {
        Ok(data) => data,
        Err(error) => {
            log::warn!("could not read the pipeline cache, {error}");
            return;
        }
    };
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let size = data.len();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, data))
        .and_then(|()| std::fs::rename(&partial, path));
    match written {
        Ok(()) => log::debug!(target: "zakuro_gpu::pipelines", "kept {} KB of pipelines in {}", size / 1024, path.display()),
        Err(error) => {
            log::warn!("could not save the pipeline cache to {}, {error}", path.display());
            let _ = std::fs::remove_file(&partial);
        }
    }
}

/// takes the lock on a game's kept pipelines that the process writing them
/// holds, a game or a shader precompile (precompile.rs), in a file beside
/// them. each writes its whole cache over the file, so the one of two at
/// once that wrote last would drop what the other compiled. Ok(None) where
/// the file system can't lock, which goes on writing as before, Err when
/// another process holds it. the lock goes when the file closes, or with
/// the process.
fn lock_kept(path: &std::path::Path) -> Result<Option<std::fs::File>, ()> {
    let file = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
        std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock"))
    });
    let file = match file {
        Ok(file) => file,
        Err(error) => {
            log::warn!("could not open the lock of {}, {error}", path.display());
            return Ok(None);
        }
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(()),
        Err(std::fs::TryLockError::Error(error)) => {
            log::warn!("could not lock {}, {error}", path.display());
            Ok(None)
        }
    }
}

/// how long the compiler thread waits between keeping what it compiled, a run that ends badly loses no more than that
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// whether the pipelines of earlier runs are made again at the start.
fn warms_pipelines() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_pipelines)
}

/// whether the vertex programs of earlier runs are compiled again at the start.
fn warms_programs() -> bool {
    crate::backend::renderer_options().map_or(true, |options| options.warm_vertex_programs)
}

/// the most pipeline keys kept for a game, and the biggest file read for them.
const MOST_KEYS: usize = 4096;
const MOST_KEY_BYTES: u64 = 16 << 20;
const KEYS_MAGIC: &[u8; 4] = b"ZKPK";
/// 2: the lighting shape, the projected unit 0 and the fog are constants of the fragment stage, which
/// a key of version 1 leaves out or means something else by.
const KEYS_VERSION: u32 = 2;
/// bytes of one key in the file.
const KEY_BYTES: usize = 1 + 1 + 4 + 4 + FRAGMENT_CONSTANTS * 4;

const LOGIC_OPS: [LogicOp; 16] = [
    LogicOp::Clear,
    LogicOp::And,
    LogicOp::AndReverse,
    LogicOp::Copy,
    LogicOp::Set,
    LogicOp::CopyInverted,
    LogicOp::Noop,
    LogicOp::Invert,
    LogicOp::Nand,
    LogicOp::Or,
    LogicOp::Nor,
    LogicOp::Xor,
    LogicOp::Equivalent,
    LogicOp::AndInverted,
    LogicOp::OrReverse,
    LogicOp::OrInverted,
];

/// what a keys file made for another shape of key or blend state is told by.
fn keys_header(dynamic: Dynamic) -> u32 {
    FRAGMENT_CONSTANTS as u32 | (dynamic.blend as u32) << 8 | (dynamic.logic_op as u32) << 9
}

/// the file of keys that goes with a pipeline cache's.
fn keys_path(cache: &std::path::Path) -> std::path::PathBuf {
    cache.with_extension("keys")
}

/// the file of vertex programs that goes with a pipeline cache's: in the programs folder beside
/// pipelines, or beside a cache kept anywhere else (ZAKURO_PIPELINE_CACHE), where the file's name
/// need not tell one game from another.
fn programs_path(cache: &std::path::Path) -> std::path::PathBuf {
    match (cache.parent().filter(|dir| dir.ends_with("pipelines")).and_then(std::path::Path::parent), cache.file_name()) {
        (Some(zakuro), Some(title)) => zakuro.join("programs").join(title),
        _ => cache.with_extension("programs"),
    }
}

/// the driver a GPU runs on, as it names itself.
fn driver_id(instance: &ash::Instance, physical: vk::PhysicalDevice) -> vk::DriverId {
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    // safe bc it's a query on a GPU of the instance, which is of Vulkan 1.3
    unsafe { instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut driver)) };
    driver.driver_id
}

/// whether vertices are shaded on the GPU: as asked, else where the GPU is not integrated.
/// Qualcomm's own driver throws a C++ exception out of making a pipeline of a translated vertex
/// shader, which ends the process, so guarded keeps them off it whatever is asked.
fn shades_on(asked: Option<bool>, device: vk::PhysicalDeviceType, driver: vk::DriverId, guarded: bool) -> bool {
    let shades = asked.unwrap_or(device != vk::PhysicalDeviceType::INTEGRATED_GPU);
    if shades && guarded && driver == vk::DriverId::QUALCOMM_PROPRIETARY {
        log::warn!("vertices are shaded on the CPU: Qualcomm's driver may crash making GPU vertex shaders (CALAMANSI_SAFE_GPU_SHADERS=0 tries anyway)");
        return false;
    }
    shades
}

/// the keys as a file holds them. translated vertex stages hold a module of
/// this run and can't be rebuilt, those keys are left out.
fn encode_keys(keys: &[PipelineKey], dynamic: Dynamic) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(12 + keys.len() * KEY_BYTES);
    bytes.extend_from_slice(KEYS_MAGIC);
    bytes.extend_from_slice(&KEYS_VERSION.to_le_bytes());
    bytes.extend_from_slice(&keys_header(dynamic).to_le_bytes());
    for key in keys.iter().take(MOST_KEYS) {
        let vertex = match key.vertex {
            VertexStage::Placed => 0,
            VertexStage::Interpreted => 1,
            VertexStage::Translated(_) => continue,
        };
        bytes.push(key.blend.is_some() as u8 | (key.depth as u8) << 1 | vertex << 2);
        bytes.push(key.logic_op.map_or(0, |op| LOGIC_OPS.iter().position(|&o| o == op).map_or(0, |i| i as u8 + 1)));
        bytes.extend_from_slice(&key.mask.to_le_bytes());
        bytes.extend_from_slice(&key.blend.unwrap_or(0).to_le_bytes());
        for constant in key.fragment {
            bytes.extend_from_slice(&constant.to_le_bytes());
        }
    }
    bytes
}

/// the keys a file holds, none when it is not one made for this shape of
/// key and blend state, or is cut short or corrupt.
fn decode_keys(bytes: &[u8], dynamic: Dynamic) -> Vec<PipelineKey> {
    let word = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if bytes.get(..4) != Some(KEYS_MAGIC) || word(4) != Some(KEYS_VERSION) || word(8) != Some(keys_header(dynamic)) {
        return Vec::new();
    }
    let body = &bytes[12..];
    if body.len() % KEY_BYTES != 0 {
        return Vec::new();
    }
    let mut keys = Vec::new();
    for record in body.chunks_exact(KEY_BYTES).take(MOST_KEYS) {
        let word = |at: usize| u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]);
        let (flags, logic) = (record[0], record[1]);
        let vertex = match flags >> 2 {
            0 => VertexStage::Placed,
            1 => VertexStage::Interpreted,
            _ => return Vec::new(),
        };
        let logic_op = match logic {
            0 => None,
            1..=16 => Some(LOGIC_OPS[logic as usize - 1]),
            _ => return Vec::new(),
        };
        let mut fragment = [0; FRAGMENT_CONSTANTS];
        for (i, constant) in fragment.iter_mut().enumerate() {
            *constant = word(10 + i * 4);
        }
        keys.push(PipelineKey { blend: (flags & 1 != 0).then(|| word(6)), logic_op, mask: word(2), depth: flags & 2 != 0, samples: 1, vertex, fragment });
    }
    keys
}

/// the keys kept for a game, none when there are none or the file is no use.
fn read_keys(path: &std::path::Path, dynamic: Dynamic) -> Vec<PipelineKey> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() <= MOST_KEY_BYTES => std::fs::read(path).map(|bytes| decode_keys(&bytes, dynamic)).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// keeps the keys for the next run, by way of a file of its own.
fn save_keys(path: &std::path::Path, keys: &[PipelineKey], dynamic: Dynamic) {
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&partial, encode_keys(keys, dynamic)))
        .and_then(|()| std::fs::rename(&partial, path));
    if let Err(error) = written {
        log::warn!("could not save the pipeline keys to {}, {error}", path.display());
        let _ = std::fs::remove_file(&partial);
    }
}

/// how much a surface holds the latest of some of its rows of memory, among those over the same rows,
/// what the GPU drew there and guest memory lacks first,
/// then the taller one (titles draw a shorter buffer into its start)
/// drawn in other rows, it may have older ones there
fn newest(surface: &Surface, (start, end): (u32, u32)) -> (bool, u32) {
    (surface.dirty.is_some_and(|(from, to)| from < end && start < to), surface.height)
}

fn surface_scale_x(width: u32, tiled: bool, scale: u32, gpu_tile_ops: bool) -> u32 {
    if gpu_tile_ops && tiled && width >= 480 && scale >= 2 {
        scale / 2
    } else {
        scale
    }
}

/// the surface a display transfer reads, its address and size, and the row the input starts
/// at, see Hardware::transfer_input.
type TransferInput = (u32, (u32, u32), i32);

/// a buffer the GPU keeps whole, see Hardware::set_held: its address, its length in bytes
/// and its width in pixels, RGBA8 and tiled.
type Held = (u32, u32, u32);

/// a tile of RGBA8, 8x8 pixels, in bytes: what a held buffer's transfers, copies and fills
/// move whole.
const HELD_TILE: u32 = 64 * 4;

/// experiment bit: held buffers go the usual way, through memory, for A/B.
const HELD_OFF: u32 = 1 << 24;

/// a run of whole tiles in a row of tiles of one buffer and of another: (tile across, row of
/// tiles) in each, and how many tiles.
type TileMove = ((u32, u32), (u32, u32), u32);

/// tiles [from, from + count) of a tiled buffer `from_across` tiles wide moved to tiles
/// [to, to + count) of one `to_across` wide, the same bytes read at another width: the
/// rectangles of whole tiles they are, (tile across, row of tiles) in either and how many
/// tiles, none reaching past a row of tiles of either.
fn tile_moves(from: u32, from_across: u32, to: u32, to_across: u32, count: u32) -> Vec<TileMove> {
    let mut moves = Vec::new();
    let mut done = 0;
    while done < count {
        let (a, b) = (from + done, to + done);
        let tiles = (from_across - a % from_across).min(to_across - b % to_across).min(count - done);
        moves.push(((a % from_across, a / from_across), (b % to_across, b / to_across), tiles));
        done += tiles;
    }
    moves
}

/// tiles of one surface that another, cut at a different width over the same memory, takes
/// on the GPU: the first of them in each, how many, the rows of the taker they fill, and the
/// rows of the giver left drawn, see Hardware::retile_plan.
struct Retile {
    from: u32,
    start: u32,
    tiles: u32,
    rows: (u32, u32),
    rest: Option<(u32, u32)>,
}

/// the rows of tiles, as rows of pixels, tiles [first, first + count) of a buffer `across`
/// tiles wide reach.
fn tile_rows(first: u32, count: u32, across: u32) -> (u32, u32) {
    (first / across * 8, (first + count).div_ceil(across) * 8)
}

/// the rows of memory of a tiled surface a fill covers, when it covers some of its rows of tiles whole but not all of them
fn rows_filled(surface: &Surface, addr: u32, len: u32) -> Option<(u32, u32)> {
    let row = surface.row_bytes() as u64;
    let start = (addr as u64).max(surface.addr as u64) - surface.addr as u64;
    let end = (addr as u64 + len as u64).min(surface.addr as u64 + surface.size() as u64);
    let end = end.checked_sub(surface.addr as u64)?;
    let whole = |offset: u64| offset.is_multiple_of(row * 8);
    let partial = start > 0 || end < surface.size() as u64;
    (surface.tiled && end > start && partial && whole(start) && whole(end)).then(|| ((start / row) as u32, (end / row) as u32))
}

/// which of a draw's buffers it replaces every sample of over all the rows
/// it may touch, whatever they held, the way a fill does.
#[derive(Clone, Copy, Default)]
struct Replaces {
    color: bool,
    depth: bool,
}

/// the experiment bits (see crate::EXPERIMENT) that leave pixels of a draw unwritten: skipping
/// alpha-tested (1), depth-dropping (2), blended (4) or depth-tested (8) draws, no depth write
/// for alpha-tested ones (64), and the one-pixel and left-half scissors (4096, 8192).
const EXPERIMENTS_SKIPPING_WRITES: u32 = 0b1111 | 64 | 4096 | 8192;

/// works out what a draw replaces: one placed on the CPU as a single
/// rectangle over every row, as wide as its scissor, that may_replace them.
fn replaces(draw: &Draw) -> Replaces {
    let Geometry::Placed { vertices, indices } = draw.geometry else { return Replaces::default() };
    let [_, _, right, top] = draw.scissor;
    match may_replace(draw) {
        may if (may.color || may.depth) && covers(vertices, indices, (right as f32, top as f32)) => may,
        _ => Replaces::default(),
    }
}

/// what a draw replaces if its triangles cover its scissor, from its state
/// alone: a scissor over every row with nothing that keeps a pixel of what
/// was there or lets a fragment fail. the scissor has to leave out no more
/// than a sixteenth of the columns, the padding of a screen's width rounded
/// up for the buffer (240 of 256, 480 of 512), which is never drawn: the
/// bytes there keep what memory held rather than what a buffer of another
/// shape drew over them.
fn may_replace(draw: &Draw) -> Replaces {
    let r = draw.registers;
    let none = Replaces::default();
    let [left, bottom, right, top] = draw.scissor;
    let (width, height) = (draw.width as i32, draw.height as i32);
    if left != 0 || bottom != 0 || top != height || right <= 0 || width - right > width / 16 {
        return none;
    }
    // the output merger in its usual mode, no fragment dropped for its
    // alpha, and the experiments that skip draws, drop depth or narrow the scissor off (the
    // shading ones still write every pixel)
    let usual = r[REG_COLOR_OPERATION] & 3 == 0 && r[REG_ALPHA_TEST] & 1 == 0;
    if !usual || crate::EXPERIMENT.load(Ordering::Relaxed) & EXPERIMENTS_SKIPPING_WRITES != 0 {
        return none;
    }
    let mask = r[REG_DEPTH_COLOR_MASK];
    // the depth test passes always or is off, the stencil test is off
    let depth_passes = draw.depth.is_none() || mask & 1 == 0 || (mask >> 4) & 7 == 1;
    let stencil_passes = draw.depth.is_none_or(|(_, bytes)| bytes != 4) || r[REG_STENCIL_TEST] & 1 == 0;
    // every channel written, from the fragment alone: blending ONE, ZERO
    // and adding, or the logic op copying
    let blend = r[REG_BLEND_FUNC];
    let copies = match r[REG_COLOR_OPERATION] & 0x100 != 0 {
        true => blend & 0x0707 == 0 && (blend >> 16) & 0xF == 1 && (blend >> 20) & 0xF == 0 && (blend >> 24) & 0xF == 1 && blend >> 28 == 0,
        false => LogicOp::read(r).is_none(),
    };
    let color = r[REG_COLOR_BUFFER_WRITE] != 0 && (mask >> 8) & 0xF == 0xF && copies && depth_passes && stencil_passes;
    // the test on and passing always, depth written, a buffer with no
    // stencil the draw would have to replace as well
    let writes_depth = r[REG_DEPTH_STENCIL_WRITE] != 0 && mask & (1 << 12) != 0;
    let depth = draw.depth.is_some_and(|(_, bytes)| bytes != 4) && mask & 1 != 0 && (mask >> 4) & 7 == 1 && writes_depth;
    Replaces { color, depth }
}

/// whether two triangles are the halves of one rectangle, split along a
/// diagonal, that holds the window from its corner to (right, top).
fn covers(vertices: &[Screen], indices: &[u32], (right, top): (f32, f32)) -> bool {
    let Some(points) = (indices.len() == 6)
        .then(|| indices.iter().map(|&i| vertices.get(i as usize).map(|v| (v.x, v.y))).collect::<Option<Vec<_>>>())
        .flatten()
    else {
        return false;
    };
    let (x0, x1) = points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
    let (y0, y1) = points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.1), hi.max(p.1)));
    if x0 > 1e-3 || y0 > 1e-3 || x1 < right - 1e-3 || y1 < top - 1e-3 {
        return false;
    }
    // each point a corner, as a bit each for right and top. what a title's matrix is off by leaves no pixel's
    // middle out, as long as the halves share the very same points
    let near = |a: f32, b: f32| (a - b).abs() <= 1e-3;
    let corner = |&(x, y): &(f32, f32)| {
        ((near(x, x0) || near(x, x1)) && (near(y, y0) || near(y, y1))).then_some(near(x, x1) as u8 | (near(y, y1) as u8) << 1)
    };
    let Some(corners) = points.iter().map(corner).collect::<Option<Vec<u8>>>() else { return false };
    let set = |t: &[u8]| t.iter().fold(0u8, |set, &c| set | 1 << c);
    let (a, b) = (set(&corners[..3]), set(&corners[3..]));
    let same = (0..3).all(|i| (3..6).all(|j| corners[i] != corners[j] || points[i] == points[j]));
    // three corners each, two of them shared and across from each other
    let shared = a & b;
    same && a.count_ones() == 3 && b.count_ones() == 3 && a != b && (shared == 0b1001 || shared == 0b0110)
}

/// the rows of a span left once other rows get taken out of it, which can only shorten it at either end, rows in its middle leave all of it
fn without((start, end): (u32, u32), (from, to): (u32, u32)) -> Option<(u32, u32)> {
    if from <= start && end <= to {
        None
    } else if from <= start && start < to {
        Some((to, end))
    } else if from < end && end <= to {
        Some((start, from))
    } else {
        Some((start, end))
    }
}

/// where a pixel's bytes are in a buffer of guest memory, from its start
fn pixel_offset(tiled: bool, x: u32, y: u32, width: u32, bpp: u32) -> usize {
    if tiled {
        morton_offset(x, y, width, bpp) as usize
    } else {
        ((y * width + x) * bpp) as usize
    }
}

/// a screen's newest picture turned upright into an image that a presenter sharing the device draws straight from,
/// plus the batch that drew it
/// one is enough, every batch starts w/ a barrier that waits for the presents submitted b4 it,
/// so no picture gets drawn over while one shows it
struct Upright {
    image: Image,
    batch: u64,
    /// nothing changed the surface since
    current: bool,
}

/// a screen's newest picture, left in its surface for a presenter sharing the device to draw
/// straight from, turned upright as it draws, or to be copied upright once a screen shows it
/// (the right eye's never is while 3D is off): the batch whose transfer left it and the surface's
/// generation then (its twin's, when twin), so a later change to the surface shows it gone.
/// it saves the upright copy, a full pass per picture at the drawing scale.
#[derive(Clone, Copy)]
struct Shot {
    batch: u64,
    generation: u64,
    twin: bool,
}

/// a copy of a surface on its way to the host, recorded along w/ what changed the surface so reading it back needs no batch of its own
struct Capture {
    buffer: Buffer,
    /// the batch that fills it
    batch: u64,
    /// nothing changed the surface since
    current: bool,
    /// a screen shows the surface, so each picture gets read out of the buffer as its batch finishes, b4 a later one fills it again
    watched: bool,
    /// the last pictures read out, and the batches that drew them
    pictures: VecDeque<(u64, Arc<Vec<u8>>)>,
    /// a write-back took what it holds, see Surface::captures_unread.
    read: bool,
}

/// kinds of work the GPU does, to tell where its time goes
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Work {
    Other,
    Draw,
    Upload,
    Clear,
    Transfer,
    Capture,
    Copy,
    Download,
    Barrier,
    /// draws into twins, see draw_twins
    TwinDraw,
    /// a scaled screen turned upright for the presenter, see upright_image
    Upright,
    /// a twin made from its surface, see make_twin
    TwinCopy,
    /// a rectangle copied between surfaces, see copy_rect
    Rect,
    /// a title's glow, see tone
    Tone,
    /// a whole buffer filled, see filled
    Fill,
}

const WORK_NAMES: [&str; 15] = [
    "other", "draw", "upload", "clear", "transfer", "capture", "copy", "download", "barrier", "twin_draw", "upright", "twin_copy", "rect",
    "tone", "fill",
];

/// what the pipeline statistics count, in the order the results come
const STATISTICS: vk::QueryPipelineStatisticFlags = vk::QueryPipelineStatisticFlags::from_raw(
    vk::QueryPipelineStatisticFlags::VERTEX_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::CLIPPING_PRIMITIVES.as_raw()
        | vk::QueryPipelineStatisticFlags::FRAGMENT_SHADER_INVOCATIONS.as_raw()
        | vk::QueryPipelineStatisticFlags::COMPUTE_SHADER_INVOCATIONS.as_raw(),
);
/// timestamps a batch can take
const TIMESTAMPS: u32 = 4096;
/// renderings into twins since the timing line last said, and the draws in them, see draw_twins.
static TWIN_RENDERINGS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
/// fills cleared on their own and fills cleared as a rendering began (load_op CLEAR), and their
/// pixels at the drawing scale, since the timing line last said.
static CLEARS: [[std::sync::atomic::AtomicU64; 2]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2];

/// draws the GPU shaded since the timing line last said, by the pipeline they went through: their translated
/// program's, the interpreter's (a program not translated, yet or at all), the interpreter's in place of a
/// translated one's not made yet or turned down, the generic one's.
static SHADE_PATHS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn count_clear(kind: usize, surface: &Surface, scale: u32) {
    CLEARS[kind][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    CLEARS[kind][1].fetch_add(u64::from(surface.width * surface.height * scale * scale), std::sync::atomic::Ordering::Relaxed);
}

/// images made and pooled memory blocks allocated since the timing line last said.
static MADE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];
static COPY_KINDS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// transfers since the timing line last said, and their pixels at the drawing scale: display transfers and
/// their twins', texture copies and their twins', and the texture copies in RGBA8 among them.
static TRANSFERS: [[std::sync::atomic::AtomicU64; 2]; 5] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 5];

/// counts a transfer for the timing line, see TRANSFERS.
fn count_transfer(kind: usize, (width, height): (u32, u32)) {
    TRANSFERS[kind][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    TRANSFERS[kind][1].fetch_add(u64::from(width) * u64::from(height), std::sync::atomic::Ordering::Relaxed);
}
/// batches the times get added up over b4 they're logged
const TIMED_BATCHES: u32 = 600;

/// the GPU's time per kind of work, from timestamps written whenever the work changes kind, ZAKURO_GPU_TIMES=1 turns it on
struct Timing {
    /// nanoseconds a tick of the GPU's clock lasts
    period: f64,
    /// each command buffer's timestamps, and the work between them
    pools: HashMap<vk::CommandBuffer, (vk::QueryPool, Vec<Work>)>,
    current: Work,
    /// work that began while a rendering was open, stamped once it ends: a timestamp inside
    /// a render pass lands wherever a tiler runs the pass, giving its draws to the work after
    deferred: Option<Work>,
    /// the render pass target each mark's segment drew into, by command buffer, and the
    /// one being recorded: (address, width, height, depth attached).
    targets: HashMap<vk::CommandBuffer, Vec<Option<PassTarget>>>,
    /// with anti-aliasing of models, their draws by buffer and what kept their edges from being smoothed, "smoothed"
    /// for nothing; and the draws reading a buffer by the one they go into, flat pictures apart
    smoothed: HashMap<(u32, u32, u32, &'static str), u32>,
    reads: HashMap<(u32, u32, bool), u32>,
    current_target: Option<PassTarget>,
    /// milliseconds, render passes and draws per target, see add_times.
    per_target: HashMap<PassTarget, (f64, u32, u32)>,
    /// vertices (or indices) drawn per target, as the host asked for them.
    vertices: HashMap<PassTarget, u64>,
    /// what work came between a target's render passes, the reason each one began again.
    since_pass: Option<Work>,
    breaks: HashMap<(PassTarget, Work), u32>,
    /// per class of draw (alpha test, blend, texture units + procedural, lighting): draws,
    /// triangles and the area of its triangles in pixels at the render scale, an upper
    /// bound of the fragments rasterized, for draws the CPU placed.
    areas: HashMap<(bool, bool, u32, bool), (u32, u64, f64)>,
    /// per class (alpha test, lighting on, the alpha test can come first, the combiners
    /// read lighting, texture units): draws, and the first one's sources, operands and
    /// combiners, to see which shortcuts of raster.frag apply (B05).
    shortcuts: HashMap<(bool, bool, bool, bool, u32), (u32, [u32; 18])>,
    /// lit draws by what their lighting does, see Lighting::summary.
    lightings: HashMap<String, u32>,
    /// milliseconds per kind of work
    totals: [f64; WORK_NAMES.len()],
    batches: u32,
    barriers: u64,
    renderings: u64,
    draws: u64,
    /// each command buffer's pipeline statistics, when the device keeps them, and the vertices,
    /// primitives past clipping, fragments and compute invocations they added up to
    statistics: Option<HashMap<vk::CommandBuffer, vk::QueryPool>>,
    counts: [u64; 4],
    /// ms the host waited for the GPU and how many times, for a batch to record the next in, then for what it needed done
    waited: [(f64, u32); 2],
}

/// whether a pipeline's fragment constants let raster.frag test alpha before lighting and
/// the combiners, and whether its combiners read fragment lighting at all: the conditions
/// the shader works out from the same constants (B05). only the inputs an operation reads
/// count.
pub(crate) fn fragment_shortcuts(fragment: &[u32]) -> (bool, bool) {
    let lit = |source: u32| source == 1 || source == 2;
    let chained = |source: u32| source > 6 && source != 0xE;
    let reads = |op: u32, input: u32| match input {
        0 => true,
        1 => op & 0xF != 0,
        _ => op & 0xF == 4 || op & 0xF >= 8,
    };
    let early = fragment[27] & 1 != 0
        && (0..6).all(|stage| {
            (0..3).all(|i| {
                let source = (fragment[stage] >> (16 + 4 * i)) & 0xF;
                !reads(fragment[12 + stage] >> 16, i)
                    || (!lit(source) && (!chained(source) || (fragment[6 + stage] >> (12 + 4 * i)) & 7 < 2))
            }) && fragment[12 + stage] & 0xF != 7
        });
    let lighting = (0..6).any(|stage| {
        (0..3).any(|i| {
            (reads(fragment[12 + stage], i) && lit((fragment[stage] >> (4 * i)) & 0xF))
                || (reads(fragment[12 + stage] >> 16, i) && lit((fragment[stage] >> (16 + 4 * i)) & 0xF))
        })
    });
    (early, lighting)
}

/// a render pass's color target for GPU timing: address, width, height, depth attached.
type PassTarget = (u32, u32, u32, bool);

/// what the host waited for the GPU for
#[derive(Clone, Copy)]
enum Wait {
    /// a batch to record in, all of them in flight
    Room,
    /// work done, to read what it wrote or reuse what it read
    Done,
}

/// a batch's command buffer, the fence the GPU signals once done w/ it, and the ring it stages in
struct Frame {
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    ring: Buffer,
    sets: SetPools,
    /// the batch it holds while the GPU may still be running it
    pending: Option<u64>,
}

/// a TextureCopy, its bytes in lines w/ gaps between them (see Gpu::texture_copy)
pub(crate) struct TileCopy {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) size: u32,
    /// the bytes of each line and the gap after it, a zero line one run of them all
    pub(crate) input_line: (u32, u32),
    pub(crate) output_line: (u32, u32),
}

/// captures of a surface replaced unread, in a row, before it is captured no more.
const UNREAD_CAPTURES: u8 = 4;

/// how many batches a display transfer's output goes without a screen asking for its
/// picture before the transfers into it stop turning it upright for the presenter, a pass
/// over the whole scaled picture each. a title keeps transferring the top screen's
/// picture for the right eye with 3D off, Fire Emblem Awakening every frame, which nothing
/// shows. the first screen to ask again gets none for that picture, as for one the GPU
/// did not draw, and the next transfer makes it one.
const UNSHOWN_BATCHES: u64 = 120;

/// the batches a buffer keeps its samples for after the last model or screen, see samples_into.
const MODELS_KEPT: u64 = 240;

/// what an image drawn into multisampled is made with.
const MULTISAMPLED: vk::ImageCreateFlags = vk::ImageCreateFlags::MULTISAMPLED_RENDER_TO_SINGLE_SAMPLED_EXT;

/// whether a draw is one of a model rather than a flat picture: its first triangles have depth or perspective.
/// where the GPU places the vertices that isn't known, and it counts as one.
fn draws_model(draw: &Draw) -> bool {
    let Geometry::Placed { vertices, .. } = draw.geometry else { return true };
    let Some(first) = vertices.first() else { return false };
    vertices.iter().take(12).any(|v| v.z != first.z || v.inv_w != first.inv_w)
}

/// whether a draw is of one rectangle at most, as a picture laid over a buffer is.
fn draws_picture(draw: &Draw) -> bool {
    match draw.geometry {
        Geometry::Placed { indices, .. } => indices.len() <= 6,
        Geometry::Shaded(shading) => shading.primitives.triangles() <= 2,
    }
}

/// a display transfer's registers, taken apart
pub(crate) struct Transfer {
    pub(crate) input: u32,
    pub(crate) output: u32,
    pub(crate) input_width: u32,
    /// the input's rows, of which the copy reads scale.1 for each it writes.
    /// Only OpenGL ES's transfers read it.
    #[cfg_attr(not(feature = "gles"), allow(dead_code))]
    pub(crate) input_height: u32,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    /// the pixels written, width and height
    pub(crate) copy: (u32, u32),
    /// the input pixels averaged into each output pixel, across and down
    pub(crate) scale: (u32, u32),
    pub(crate) flip: bool,
    pub(crate) input_linear: bool,
    pub(crate) output_tiled: bool,
    pub(crate) input_format: ColorFormat,
    pub(crate) output_format: ColorFormat,
    /// the output keeps the input's alpha whatever its format, for the bottom layer
    /// (bottom_layer); memory still gets the format's bytes when it is read back.
    pub(crate) keep_alpha: bool,
}

/// a compute pipeline, the shader and what it takes
struct Compute {
    shader: vk::ShaderModule,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

/// a texture copied from a surface the GPU drew
struct Copied {
    image: Image,
    surface: usize,
    /// the surface's generation when it was copied
    generation: u64,
    /// the texture as memory held it, for the rows past the surface when it reaches past its last row
    memory: Option<Arc<[[u8; 4]]>>,
    used: u64,
}

struct Texture {
    image: Image,
    /// holds the decoded texels the key points at, so the key stays theirs
    _texels: Arc<[[u8; 4]]>,
    used: u64,
}

/// a texture pack's picture, drawn w/ for every texture it replaces
struct Replaced {
    image: Image,
    bytes: u64,
    used: u64,
    width: u32,
    height: u32,
    levels: u32,
}

impl Replaced {
    /// the smallest of its sizes a texture of this size gets drawn w/,
    /// the one nearest the texture's own and no smaller, so what a game shows at a distance stays as it was,
    /// and alpha tested leaves and fences don't thin out as smaller sizes average them away
    fn smallest(&self, (width, height): (u32, u32)) -> u32 {
        let times = (self.width / width.max(1)).min(self.height / height.max(1));
        times.max(1).ilog2().min(self.levels - 1)
    }
}

/// how a sampler filters and wraps, and goes between an image's sizes
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Filtering {
    /// bilinear instead of point sampling, magnifying and minifying
    magnify: bool,
    minify: bool,
    /// blends the two sizes about the level of detail instead of taking the nearer
    between: bool,
    s: Wrap,
    t: Wrap,
    /// the levels of detail it's kept between (see Lod), and its bias in 256ths
    levels: (u8, u8),
    bias: i16,
}

impl Filtering {
    /// a unit's, for its texture's sizes
    fn of(bound: &BoundTexture) -> Filtering {
        let lod = bound.lod;
        match bound.levels {
            // one size is only ever magnified
            1 => Filtering { minify: bound.linear, between: false, levels: (0, 0), bias: 0, ..Filtering::wrapping(bound) },
            _ => Filtering { minify: lod.linear, between: lod.between, levels: (lod.min, lod.max), bias: lod.bias, ..Filtering::wrapping(bound) },
        }
    }

    /// for a texture pack's picture, going between its sizes down to smallest,
    /// a bit sharper than the rate the coords change gives,
    /// so one drawn a bit smaller than its own size (like at 3x the console's res) stays as sharp as it is
    fn picture(bound: &BoundTexture, smallest: u32) -> Filtering {
        Filtering {
            minify: bound.linear,
            between: smallest > 0 && bound.linear,
            levels: (0, smallest as u8),
            bias: if smallest > 0 { -128 } else { 0 },
            ..Filtering::wrapping(bound)
        }
    }

    /// the unit's magnifying filter and wrapping, one size of its texture
    fn wrapping(bound: &BoundTexture) -> Filtering {
        Filtering { s: bound.wrap_s, t: bound.wrap_t, magnify: bound.linear, ..Filtering::OFF }
    }

    /// what a unit that's off samples w/
    const OFF: Filtering =
        Filtering { magnify: false, minify: false, between: false, s: Wrap::ClampToEdge, t: Wrap::ClampToEdge, levels: (0, 0), bias: 0 };
}

/// how long a refresh spends uploading texture pack pictures and how many bytes of them it uploads past the first
/// picture, so a scene's pictures coming in at once get spread over a few frames instead of holding one up,
/// each costs most of a ms however small
const REPLACING_TIME: std::time::Duration = std::time::Duration::from_millis(2);
const REPLACING_BYTES: u64 = 64 << 20;
/// the bytes a refresh uploads with the size budget on, more only for one
/// picture alone that has been put off once.
const UPLOAD_BYTES: u64 = 8 << 20;

fn replacement_fits(spent: std::time::Duration, uploaded: u64, bytes: u64) -> bool {
    // One oversized picture must fit an empty budget or it can never upload.
    spent < REPLACING_TIME && (uploaded == 0 || bytes <= REPLACING_BYTES.saturating_sub(uploaded))
}

/// whether a picture of bytes may upload with the size budget on: when it
/// fits what is left, or is on its own in a refresh and has waited a turn.
fn upload_fits(spent: std::time::Duration, uploaded: u64, bytes: u64, deferred: bool) -> bool {
    spent < REPLACING_TIME && (bytes <= UPLOAD_BYTES.saturating_sub(uploaded) || (uploaded == 0 && deferred))
}

/// pictures up to this size get staged in the ring instead of a buffer of their own, which takes a while to make
const RING_PICTURE: u64 = 4 << 20;

/// batches a picture goes unused b4 it goes to make room for others when they take most of the room they may, otherwise they stay
const REPLACED_IDLE: u64 = 60;
/// HD movie pictures go into a few images the size of a movie's canvas,
/// reused in turn, through a few staging buffers, each reused once no batch
/// in flight can still be reading it: making an image and a staging buffer
/// for every picture, 30 a second, cost the frame that did it 12-17 ms on
/// an Adreno 740. both go once no movie has been drawn for a while.
const MOVIE_IMAGES: usize = 6;
const MOVIE_STAGING: usize = 4;
const MOVIE_REUSE: u64 = IN_FLIGHT as u64 + 2;
const MOVIE_IDLE: u64 = 600;

/// an image holding an HD movie picture in its top-left.
struct MovieImage {
    /// the frame it holds, none while it holds none.
    id: Option<u64>,
    image: Image,
    size: (u32, u32),
    used: u64,
}

/// batches a picture read for a texture no longer drawn waits to be uploaded b4 the memory it takes goes
const WAITING_IDLE: u64 = 120;

/// batches pictures wait to be read and uploaded after the GPU had no memory for one
const REPLACING_PAUSE: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    /// the blend function register, when blending
    blend: Option<u32>,
    /// the logic op, when one other than copy is in use
    logic_op: Option<LogicOp>,
    /// red, green, blue and alpha writes, one bit each
    mask: u32,
    depth: bool,
    /// the samples a pixel has, 1 but in a multisampled rendering. never kept on disk, see Compiler::record
    samples: u32,
    vertex: VertexStage,
    /// the fragment shader's specialization constants, what decides its shape, the combiners, the units, lighting, the alpha test, depth
    fragment: [u32; FRAGMENT_CONSTANTS],
}

/// the fragment shader's specialization constants, as raster.frag numbers
/// them: 29 makes it the generic shader, 30 is the lighting lookups' shape.
const FRAGMENT_CONSTANTS: usize = 31;

/// raster.frag's DYNAMIC constant, which makes the generic shader.
const DYNAMIC_CONSTANT: usize = 29;

/// the generic fragment shader's specialization, it reads what the others have as constants from the draw's registers
const GENERIC: [u32; FRAGMENT_CONSTANTS] = {
    let mut constants = [0; FRAGMENT_CONSTANTS];
    constants[DYNAMIC_CONSTANT] = 1;
    constants
};

/// the generic fragment shader for a draw's constants
/// it keeps if lighting and the procedural texture are on as constants (lots of code it skips when they're off,
/// which costs a lot on a small GPU), plus which build of the shader it is
fn generic(fragment: &[u32; FRAGMENT_CONSTANTS]) -> [u32; FRAGMENT_CONSTANTS] {
    let mut generic = GENERIC;
    generic[25] = fragment[25] & 0x400;
    // lighting on or off; its shape the generic shader reads from the uniforms
    generic[26] = fragment[26] & 1;
    generic[28] = fragment[28] & WRITES_DEPTH;
    generic
}

/// the depth mode constant's bit for the build of raster.frag that works depth out itself
const WRITES_DEPTH: u32 = 4;

/// the state draws set as they go instead of their pipelines holding it, when the device can,
/// so draws differing only in it share a pipeline
/// the generic pipelines are then few enough to make them all at the start,
/// instead of each on the draw that first needs it, which stalled the game for as long as the driver took,
/// up to a third of a second
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Dynamic {
    /// blending on or off, its equation, and the color write mask
    pub(crate) blend: bool,
    /// the logic op on or off, and which
    pub(crate) logic_op: bool,
    /// not dynamic, but whether the GPU can shade each sample, which smooths what an alpha test cuts out
    pub(crate) each_sample: bool,
}

/// every generic pipeline a draw can need when the blend state is dynamic, w/ the vertex stages draws have
fn generic_keys(shades: bool) -> Vec<PipelineKey> {
    let vertices: &[VertexStage] = if shades { &[VertexStage::Interpreted, VertexStage::Placed] } else { &[VertexStage::Placed] };
    let mut keys = Vec::new();
    for &vertex in vertices {
        for depth in [true, false] {
            for lighting in [0, 1] {
                for procedural in [0, 0x400] {
                    for writes in [0, WRITES_DEPTH] {
                        let mut fragment = GENERIC;
                        fragment[25] = procedural;
                        fragment[26] = lighting;
                        fragment[28] = writes;
                        keys.push(PipelineKey { blend: None, logic_op: None, mask: 0xF, depth, samples: 1, vertex, fragment });
                    }
                }
            }
        }
    }
    keys
}

/// the keys, then those a multisampled rendering needs beside them
fn with_samples(mut keys: Vec<PipelineKey>, samples: u32) -> Vec<PipelineKey> {
    if samples > 1 {
        let more: Vec<_> = keys.iter().map(|&key| PipelineKey { samples, ..key }).collect();
        keys.extend(more);
    }
    keys
}

/// the blend, color mask and logic op a draw goes in with. Qualcomm's own driver (the Adreno 740's
/// 0676.53) keeps no depth from a draw whose mask leaves out every color, so there it writes colors
/// blended to what they were. Kid Icarus draws Pit's depth alone b4 fading him out near the camera,
/// w/o it every layer of him showed thru
fn kept_colors(blend: Option<u32>, mask: u32, logic_op: Option<LogicOp>, loses_depth: bool) -> (Option<u32>, u32, Option<LogicOp>) {
    // nothing times the source plus one times the target
    const KEEP: u32 = 0x1010_0000;
    // a logic op would go b4 the blend
    if mask == 0 && loses_depth { (Some(KEEP), 0xF, None) } else { (blend, mask, logic_op) }
}

/// what the PICA's blend function register asks for
fn blend_equation(config: u32) -> vk::ColorBlendEquationEXT {
    let factor = |raw: u32| {
        if raw & 0xF == 15 {
            vk::BlendFactor::ONE
        } else {
            // the PICA numbers its factors like Vulkan does
            vk::BlendFactor::from_raw((raw & 0xF) as i32)
        }
    };
    let equation = |raw: u32| {
        if raw & 7 > 4 {
            vk::BlendOp::ADD
        } else {
            vk::BlendOp::from_raw((raw & 7) as i32)
        }
    };
    vk::ColorBlendEquationEXT::default()
        .color_blend_op(equation(config))
        .alpha_blend_op(equation(config >> 8))
        .src_color_blend_factor(factor(config >> 16))
        .dst_color_blend_factor(factor(config >> 20))
        .src_alpha_blend_factor(factor(config >> 24))
        .dst_alpha_blend_factor(factor(config >> 28))
}

/// a fragment shader with its inputs taken inside the part of a pixel a triangle covers. at the pixel's middle, which
/// may lie outside, a texture's coordinates run over its border and bring a line of the other side of it.
fn centroid_inputs(spirv: &[u32]) -> Vec<u32> {
    const DECORATE: u32 = 71;
    const VARIABLE: u32 = 59;
    const LOCATION: u32 = 30;
    const CENTROID: u32 = 16;
    const INPUT: u32 = 1;
    let instructions = || {
        let mut at = 5; // the header
        std::iter::from_fn(move || {
            let length = (*spirv.get(at)? >> 16) as usize;
            let instruction = spirv.get(at..at + length.max(1))?;
            at += length.max(1);
            Some(instruction)
        })
    };
    let inputs: Vec<u32> = instructions().filter(|i| i[0] & 0xFFFF == VARIABLE && i[3] == INPUT).map(|i| i[2]).collect();
    let mut out = spirv[..5].to_vec();
    for i in instructions() {
        out.extend_from_slice(i);
        if i[0] & 0xFFFF == DECORATE && i[2] == LOCATION && inputs.contains(&i[1]) {
            out.extend([3 << 16 | DECORATE, i[1], CENTROID]);
        }
    }
    out
}

/// the build of raster.frag a pipeline runs, the one leaving depth to the rasterizer or the one working it out
fn fragment_module([plain, writing]: [vk::ShaderModule; 2], key: &PipelineKey) -> vk::ShaderModule {
    if key.fragment[28] & WRITES_DEPTH != 0 {
        writing
    } else {
        plain
    }
}

/// what a draw's vertices go thru on the GPU
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum VertexStage {
    /// triangles the CPU shaded and placed, raster.vert passing them on
    Placed,
    /// the title's program interpreted, shade.vert
    Interpreted,
    /// the title's program translated into a module of its own
    Translated(vk::ShaderModule),
}

/// a program translated, by its fingerprint, its entry point and where its outputs go, what the translation's made from
/// and the layout of what it reads, any until a draw says
type ProgramKey = (u64, u32, [u32; SEMANTICS], glsl::Layout);

/// why a draw of a translated program is shaded on the CPU while its
/// pipeline is made, where the driver turns down the interpreter's.
pub(crate) const NOT_MADE_YET: &str = "the translated pipeline is not made yet";

/// how far a program's translation got
#[derive(Debug, Clone, Copy, PartialEq)]
enum Translation {
    /// the compiler is on it
    Pending,
    /// it is shaded on the CPU, see shades_program.
    Failed,
    Done(vk::ShaderModule),
}

/// work for the compiler thread
enum Job {
    /// a program to translate
    Translate(ProgramKey, Arc<Program>),
    /// a pipeline to compile, w/ its vertex shader's module
    Compile(PipelineKey, vk::ShaderModule),
}

/// what the compiler thread made of a job
enum Made {
    /// the SPIR-V and the source it came from, programs that run the same share a module by it
    Translated(ProgramKey, Result<(Vec<u32>, String), String>),
    Compiled(PipelineKey, Result<vk::Pipeline, String>),
}

/// the jobs waiting for the compiler threads, translations first (they're quick and pipelines wait for them),
/// then the generic pipelines made at the start, which draws fall back on,
/// then the pipelines asked for last (those are what's being drawn now), and if the threads should stop
struct Queue {
    translations: VecDeque<Job>,
    generic: VecDeque<Job>,
    compiles: Vec<Job>,
    /// the pipelines of earlier runs, made when nothing else waits, and by
    /// no more of the threads than leaves one for what is asked for.
    warm: VecDeque<Job>,
    warm_running: usize,
    warm_limit: usize,
    warm_left: usize,
    warm_started: Option<std::time::Instant>,
    /// the keys of the pipelines asked for, those of earlier runs too, and
    /// how many were kept on disk. none when they are not kept.
    keys: Option<Vec<PipelineKey>>,
    keys_saved: usize,
    stopped: bool,
    /// pipelines compiled since the cache was last kept on disk, and when that was, a thread w/ nothing else to do sees to it
    compiled: usize,
    saved: std::time::Instant,
    /// a pipeline was compiled on a draw, which stalled it: the cache is kept
    /// at once rather than at the next SAVE_EVERY, as a run killed before then
    /// (Android stops apps without warning) would stall on it again.
    save_now: bool,
}

/// threads translating programs and compiling pipelines, which takes the driver up to seconds for one,
/// draws go on meanwhile thru pipelines that draw the same instead of stalling
struct Compiler {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    made: mpsc::Receiver<Made>,
    /// the jobs queued and not made yet
    outstanding: usize,
    /// the pipelines asked for, each only once
    asked: QuickSet<PipelineKey>,
    /// the pipelines of translated programs queued and not made yet.
    compiling: usize,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Compiler {
    /// the threads, compiling w/ a cache, a layout and a fragment shader that outlive them
    /// a slow driver takes a long while over a scene's pipelines, drawn thru the slower generic shader till then,
    /// so there's one per core the emulation and the driver leave, up to three
    fn start(
        device: ash::Device,
        cache: vk::PipelineCache,
        kept: Option<Arc<std::path::Path>>,
        layout: vk::PipelineLayout,
        fragments: [vk::ShaderModule; 2],
        dynamic: Dynamic,
        depth_format: vk::Format,
    ) -> Compiler {
        let waiting = Queue {
            translations: VecDeque::new(),
            generic: VecDeque::new(),
            compiles: Vec::new(),
            warm: VecDeque::new(),
            warm_running: 0,
            warm_limit: 1,
            warm_left: 0,
            warm_started: None,
            keys: (kept.is_some() && warms_pipelines()).then(Vec::new),
            keys_saved: 0,
            stopped: false,
            compiled: 0,
            saved: std::time::Instant::now(),
            save_now: false,
        };
        let queue = Arc::new((Mutex::new(waiting), Condvar::new()));
        let (sent, made) = mpsc::channel();
        let count = thread::available_parallelism().map_or(1, |cores| cores.get().saturating_sub(2).clamp(1, 3));
        queue.0.lock().unwrap_or_else(PoisonError::into_inner).warm_limit = count.saturating_sub(1).max(1);
        let threads = (0..count)
            .map_while(|_| {
                let (jobs, sent, device, kept) = (queue.clone(), sent.clone(), device.clone(), kept.clone());
                thread::Builder::new()
                    .name("shader compiler".into())
                    .spawn(move || compile(&jobs, &sent, &device, cache, kept.as_deref(), layout, fragments, dynamic, depth_format))
                    .ok()
            })
            .collect();
        Compiler { queue, made, outstanding: 0, asked: QuickSet::default(), compiling: 0, threads }
    }

    /// queues a generic pipeline ahead of the pipelines asked for, unless there are no threads, then it's not made till a draw needs it
    fn send_generic(&mut self, job: Job) {
        if self.threads.is_empty() {
            return;
        }
        let (queue, ready) = &*self.queue;
        queue.lock().unwrap_or_else(PoisonError::into_inner).generic.push_back(job);
        ready.notify_one();
        self.outstanding += 1;
    }

    /// queues the pipelines of earlier runs behind everything else, and
    /// has the keys kept from now on. their pipelines land in the map as
    /// the others do, before the game asks for them.
    fn warm(&mut self, keys: Vec<PipelineKey>, samples: u32, mut job: impl FnMut(PipelineKey) -> Job) {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(kept) = waiting.keys.as_mut() else {
            return;
        };
        *kept = keys.clone();
        waiting.keys_saved = keys.len();
        if self.threads.is_empty() || keys.is_empty() {
            return;
        }
        let keys = with_samples(keys, samples);
        log::info!("{} pipelines of earlier runs are made in the background", keys.len());
        let count = keys.len();
        crate::WARM_QUEUED[1].store(count, std::sync::atomic::Ordering::Relaxed);
        crate::WARM_LEFT[1].fetch_add(count, std::sync::atomic::Ordering::Relaxed);
        waiting.warm_left = count;
        waiting.warm_started = Some(std::time::Instant::now());
        waiting.warm.extend(keys.into_iter().map(&mut job));
        ready.notify_all();
        self.outstanding += count;
    }

    /// notes a pipeline compiled on a draw: its key is kept, so the next run
    /// makes it in the background before a draw asks, and the cache is kept
    /// on disk soon. neither happened before, and a stand-in pipeline compiled
    /// on a draw stalled every run that ended within SAVE_EVERY of it.
    fn compiled_on_draw(&self, key: PipelineKey) {
        self.record(key);
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.compiled += 1;
        waiting.save_now = true;
        ready.notify_one();
    }

    /// notes a pipeline the game asked for, to be kept for the next run. its samples aren't, so the file is
    /// the same with anti-aliasing and without, and serves both.
    fn record(&self, key: PipelineKey) {
        let key = PipelineKey { samples: 1, ..key };
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = waiting.keys.as_mut() {
            if keys.len() < MOST_KEYS && !matches!(key.vertex, VertexStage::Translated(_)) && !keys.contains(&key) {
                keys.push(key);
                ready.notify_one();
            }
        }
    }

    /// queues a job for the threads, or gives it back when there are none
    fn send(&mut self, job: Job) -> Option<Job> {
        if self.threads.is_empty() {
            return Some(job);
        }
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if let Job::Compile(PipelineKey { vertex: VertexStage::Translated(_), .. }, _) = job {
            self.compiling += 1;
        }
        match job {
            Job::Translate(..) => waiting.translations.push_back(job),
            Job::Compile(..) => waiting.compiles.push(job),
        }
        ready.notify_one();
        self.outstanding += 1;
        None
    }

    /// a pipeline came back, made or turned down: one send queued, unless
    /// it was made without the threads.
    fn compiled(&mut self, key: &PipelineKey) {
        if let VertexStage::Translated(_) = key.vertex {
            self.compiling = self.compiling.saturating_sub(1);
        }
    }

    /// waits for the jobs the threads are on and drops the rest, giving back the pipelines they made that nobody took
    fn finish(&mut self) -> Vec<vk::Pipeline> {
        let (queue, ready) = &*self.queue;
        let mut waiting = queue.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.stopped = true;
        waiting.translations.clear();
        waiting.generic.clear();
        waiting.compiles.clear();
        // one a thread is on counts itself down
        let dropped = waiting.warm.len();
        waiting.warm.clear();
        waiting.warm_left -= dropped;
        crate::WARM_LEFT[1].fetch_sub(dropped, std::sync::atomic::Ordering::Relaxed);
        ready.notify_all();
        drop(waiting);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let made = self.made.try_iter().filter_map(|made| match made {
            Made::Compiled(_, Ok(pipeline)) => Some(pipeline),
            _ => None,
        });
        made.collect()
    }
}

/// what a compiler thread does till it's told to stop, jobs as they come, and keeping the cache on disk now and then when there are none
#[allow(clippy::too_many_arguments)]
fn compile(
    jobs: &(Mutex<Queue>, Condvar),
    sent: &mpsc::Sender<Made>,
    device: &ash::Device,
    cache: vk::PipelineCache,
    kept: Option<&std::path::Path>,
    layout: vk::PipelineLayout,
    fragments: [vk::ShaderModule; 2],
    dynamic: Dynamic,
    depth_format: vk::Format,
) {
    let (queue, ready) = jobs;
    let lock = || queue.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let mut waiting = lock();
        let mut warmed = false;
        let job = loop {
            if waiting.stopped {
                return;
            }
            if let Some(job) =
                waiting.translations.pop_front().or_else(|| waiting.generic.pop_front()).or_else(|| waiting.compiles.pop())
            {
                break job;
            }
            if waiting.warm_running < waiting.warm_limit {
                if let Some(job) = waiting.warm.pop_front() {
                    waiting.warm_running += 1;
                    warmed = true;
                    break job;
                }
            }
            if waiting.compiled == 0 && waiting.keys.as_ref().map_or(0, Vec::len) == waiting.keys_saved {
                waiting = ready.wait(waiting).unwrap_or_else(PoisonError::into_inner);
            } else if let Some(left) = SAVE_EVERY.checked_sub(waiting.saved.elapsed()).filter(|left| !left.is_zero() && !waiting.save_now) {
                waiting = ready.wait_timeout(waiting, left).unwrap_or_else(PoisonError::into_inner).0;
            } else {
                // the others find nothing to keep meanwhile
                (waiting.compiled, waiting.saved, waiting.save_now) = (0, std::time::Instant::now(), false);
                let keys = waiting.keys.clone();
                waiting.keys_saved = keys.as_ref().map_or(0, Vec::len);
                drop(waiting);
                if let Some(path) = kept {
                    save_pipeline_cache(device, cache, path);
                    if let Some(keys) = keys {
                        save_keys(&keys_path(path), &keys, dynamic);
                    }
                }
                waiting = lock();
            }
        };
        drop(waiting);
        let compiles = matches!(job, Job::Compile(..));
        let made = work(job, device, cache, layout, fragments, dynamic, depth_format);
        let mut waiting = lock();
        waiting.compiled += compiles as usize;
        if warmed {
            waiting.warm_running -= 1;
            waiting.warm_left -= 1;
            crate::WARM_LEFT[1].fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            if waiting.warm_left == 0 {
                if let Some(started) = waiting.warm_started.take() {
                    log::info!("the pipelines of earlier runs are made, in {:.1} s", started.elapsed().as_secs_f64());
                }
            }
        }
        drop(waiting);
        if sent.send(made).is_err() {
            return;
        }
    }
}

/// a job done, on the compiler thread or, when waiting for it, on the caller's
fn work(
    job: Job,
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    fragments: [vk::ShaderModule; 2],
    dynamic: Dynamic,
    depth_format: vk::Format,
) -> Made {
    let started = std::time::Instant::now();
    match job {
        Job::Translate(key, program) => {
            // a panic is a bug in the translation, which the CPU covers for
            let source = std::panic::catch_unwind(|| glsl::translate(&program, key.1, &key.2, &key.3))
                .unwrap_or_else(|_| Err("the translation panicked".to_owned()));
            let made = source.and_then(|source| match trials::refused(&source) {
                true => Err("the driver died on it before".to_owned()),
                false => Ok((glsl::compile(&source)?, source)),
            });
            match &made {
                Ok((_, source)) => log::debug!(
                    target: "zakuro_gpu::programs",
                    "translated program {:016X} from {} in {:.1} ms, {} bytes of GLSL{}",
                    key.0,
                    key.1,
                    started.elapsed().as_secs_f64() * 1000.0,
                    source.len(),
                    if source.contains("switch (pc)") { ", dispatched" } else { "" }
                ),
                Err(error) => log::debug!(
                    target: "zakuro_gpu::programs",
                    "program {:016X} from {} is shaded on the CPU, {error}",
                    key.0,
                    key.1
                ),
            }
            Made::Translated(key, made)
        }
        Job::Compile(key, module) => {
            let modules = [module, fragment_module(fragments, &key)];
            let made = compile_pipeline(device, cache, layout, modules, &key, vk::PipelineCreateFlags::empty(), dynamic, depth_format);
            log::debug!(
                target: "zakuro_gpu::pipelines",
                "compiled a pipeline while drawing went on, in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            Made::Compiled(key, made)
        }
    }
}

/// a draw pipeline for a key, w/ its vertex and fragment shader modules, drawing depth in the depth format given
#[allow(clippy::too_many_arguments)]
fn compile_pipeline(
    device: &ash::Device,
    cache: vk::PipelineCache,
    layout: vk::PipelineLayout,
    [vertex, fragment]: [vk::ShaderModule; 2],
    key: &PipelineKey,
    flags: vk::PipelineCreateFlags,
    dynamic: Dynamic,
    depth_format: vk::Format,
) -> Result<vk::Pipeline, String> {
    crate::PIPELINES_COMPILED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let entries: Vec<vk::SpecializationMapEntry> = (0..FRAGMENT_CONSTANTS as u32)
        .map(|id| vk::SpecializationMapEntry::default().constant_id(id).offset(id * 4).size(4))
        .collect();
    let constants: Vec<u8> = key.fragment.iter().flat_map(|value| value.to_le_bytes()).collect();
    let specialization = vk::SpecializationInfo::default().map_entries(&entries).data(&constants);
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex)
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment)
            .name(c"main")
            .specialization_info(&specialization),
    ];
    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(VERTEX_SIZE as u32)
        .input_rate(vk::VertexInputRate::VERTEX)];
    let attributes: Vec<_> = (0..6)
        .map(|location| {
            vk::VertexInputAttributeDescription::default()
                .location(location)
                .binding(0)
                .format(vk::Format::R32G32B32A32_SFLOAT)
                .offset(location * 16)
        })
        .collect();
    // the shaded pipelines read their vertices out of a storage buffer
    let vertex_input = match key.vertex {
        VertexStage::Placed => vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes),
        _ => vk::PipelineVertexInputStateCreateInfo::default(),
    };
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    // depth comes from the fragment shader, what the CPU sends it was clipped already, what the GPU shades has z clipped to 0..w
    // the images run bottom up, so a triangle wound counterclockwise w/ y up is wound clockwise to Vulkan, which culls per draw
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(key.vertex == VertexStage::Placed)
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);
    // what an alpha test cuts out of a texture has edges inside triangles, which more samples alone leave as they are.
    // the generic pipelines, drawn with until a draw's own is compiled, don't know of the test
    let cut_out = key.fragment[27] & 1 != 0;
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::from_raw(key.samples))
        .sample_shading_enable(key.samples > 1 && cut_out && dynamic.each_sample)
        .min_sample_shading(1.0);
    let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default();
    let mut attachment = vk::PipelineColorBlendAttachmentState::default()
        .color_write_mask(vk::ColorComponentFlags::from_raw(key.mask));
    if let Some(config) = key.blend {
        let equation = blend_equation(config);
        attachment = attachment
            .blend_enable(true)
            .color_blend_op(equation.color_blend_op)
            .alpha_blend_op(equation.alpha_blend_op)
            .src_color_blend_factor(equation.src_color_blend_factor)
            .dst_color_blend_factor(equation.dst_color_blend_factor)
            .src_alpha_blend_factor(equation.src_alpha_blend_factor)
            .dst_alpha_blend_factor(equation.dst_alpha_blend_factor);
    }
    let attachments = [attachment];
    let mut blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
    if let Some(op) = key.logic_op {
        blend = blend.logic_op_enable(true).logic_op(logic_op(op));
    }
    let mut dynamic_states = vec![
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::DEPTH_TEST_ENABLE,
        vk::DynamicState::DEPTH_WRITE_ENABLE,
        vk::DynamicState::DEPTH_COMPARE_OP,
        vk::DynamicState::STENCIL_TEST_ENABLE,
        vk::DynamicState::STENCIL_OP,
        vk::DynamicState::STENCIL_COMPARE_MASK,
        vk::DynamicState::STENCIL_WRITE_MASK,
        vk::DynamicState::STENCIL_REFERENCE,
        vk::DynamicState::BLEND_CONSTANTS,
        vk::DynamicState::CULL_MODE,
        vk::DynamicState::PRIMITIVE_TOPOLOGY,
    ];
    if dynamic.blend {
        dynamic_states.extend([
            vk::DynamicState::COLOR_BLEND_ENABLE_EXT,
            vk::DynamicState::COLOR_BLEND_EQUATION_EXT,
            vk::DynamicState::COLOR_WRITE_MASK_EXT,
        ]);
    }
    if dynamic.logic_op {
        dynamic_states.extend([vk::DynamicState::LOGIC_OP_ENABLE_EXT, vk::DynamicState::LOGIC_OP_EXT]);
    }
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let color_formats = [COLOR_FORMAT];
    let depth_format = if key.depth { depth_format } else { vk::Format::UNDEFINED };
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&color_formats)
        .depth_attachment_format(depth_format)
        .stencil_attachment_format(depth_format);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .flags(flags)
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth_stencil)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    let _trial = match key.vertex {
        VertexStage::Translated(module) => trials::trying(module),
        _ => None,
    };
    // safe bc every state the create info points at lives till it returns
    unsafe { device.create_graphics_pipelines(cache, &[info], None) }
        .map(|pipelines| pipelines[0])
        .map_err(|(_, error)| format!("could not create a pipeline, {error}"))
}

pub struct Hardware {
    /// the device (maybe the presenter's too), kept till this lets go
    _shared: Arc<SharedDevice>,
    /// does the presenter share the device and show screens straight from the images the GPU turns them upright into
    direct: bool,
    device: ash::Device,
    push: ash::khr::push_descriptor::Device,
    /// whether descriptors are pushed or written into sets, see pushes_descriptors.
    pushes: bool,
    /// the batch's descriptor sets where they are not pushed.
    sets: SetPools,
    /// why a draw could not get its descriptor set, its batch then failing to submit: the
    /// draws are recorded where nothing can return an error.
    unbound: Option<String>,
    queue: vk::Queue,
    memory_types: vk::PhysicalDeviceMemoryProperties,
    uniform_alignment: u64,
    storage_alignment: u64,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    /// the batches handed to the GPU that it may still be running, oldest first
    in_flight: VecDeque<Frame>,
    /// command buffers, fences and rings free for the next batch
    free: Vec<Frame>,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    vertex_shader: vk::ShaderModule,
    fragment_shader: vk::ShaderModule,
    depth_fragment_shader: vk::ShaderModule,
    shade_shader: vk::ShaderModule,
    /// do draws go to shade_shader
    shades: bool,
    /// do programs get translated instead of interpreted
    translates: bool,
    /// what a surface's memory was read into last, the next read's buffer
    scratch: Vec<u8>,
    /// the programs seen and how far their translation got
    translated: QuickMap<ProgramKey, Translation>,
    /// the last draw's program and how far its translation got, the next draw mostly shares it till the compiler brings anything in
    /// for any layout, and for a draw's own
    last_translation: [Option<(ProgramKey, Translation)>; 2],
    /// the translated modules some pipeline is made with, to say when the
    /// driver first takes one.
    built: HashSet<vk::ShaderModule>,
    /// the batch a translation or a translated program's pipeline last
    /// came in during, see pipeline_path.
    settled: u64,
    /// the modules made, by their source, programs differing only in words they never run share them, and so their pipelines
    modules: HashMap<String, vk::ShaderModule>,
    /// do draws wait for their translations and pipelines instead of drawing the same thru others meanwhile
    waits: bool,
    /// do draws always go thru the generic fragment shader, to compare the two
    generic: bool,
    compiler: Compiler,
    /// does the device do logic ops
    logic_ops: bool,
    /// the state draws set as they go, and what sets it
    dynamic: Dynamic,
    /// does a draw that writes no color lose its depth too, see kept_colors
    loses_depth: bool,
    blend_state: Option<ash::ext::extended_dynamic_state3::Device>,
    logic_op_state: Option<ash::ext::extended_dynamic_state2::Device>,
    /// where the batch copied programs, by their fingerprints
    programs: QuickMap<u64, u64>,
    /// the blocks the last draw staged, its uniforms and whatever else its vertex shader read
    uniforms: Block,
    shading: Block,
    pipelines: QuickMap<PipelineKey, vk::Pipeline>,
    /// the last pipeline a draw found made for its own key, the next draw mostly shares it, a pipeline stays in the map for good
    last_pipeline: Option<(PipelineKey, vk::Pipeline)>,
    /// made the first time a display transfer runs here
    transfer: Option<Compute>,
    fragment_transfer: Option<Compute>,
    /// what gives a color and a depth buffer's samples its pixels, made the first time, see spread
    spread: [Option<Compute>; 2],
    /// made the first time a texture gets read out of a depth buffer
    depth: Option<Compute>,
    /// made the first time a scaled screen is captured
    upright: Option<Compute>,
    /// the same writing an image, made the first time it is needed
    upright_image: Option<Compute>,
    tone: Option<Compute>,
    samplers: QuickMap<Filtering, vk::Sampler>,
    /// the furthest a sampler's bias reaches, past which a unit's is cut
    max_bias: f32,
    ring: Buffer,
    used: u64,
    /// vertex arrays kept across batches, how much of it they take, and the arrays draws read, by addr and length, see kept
    heap: Buffer,
    heap_used: u64,
    arrays: QuickMap<u64, Seen>,
    /// what the command buffer was last set to draw with
    set: Set,
    /// what each binding of the draws' descriptor set was last pushed w/ in the command buffer,
    /// a view and a sampler or a buffer, where in it and how much
    /// the rest keep theirs when a draw pushes some, the layout's the same for every draw
    pushed: [Option<[u64; 3]>; BINDINGS],
    /// push all active graphics bindings whenever descriptors are pushed (workaround for Qualcomm Adreno VK_KHR_push_descriptor)
    push_all: bool,
    /// skip readback/upload of overlapping surfaces when a full-surface opaque quad provably overwrites every pixel
    pub(super) overwrite_discard: bool,
    /// keep tiled render targets on the GPU when read/transferred as the trailing rows of a taller power-of-two texture
    leading_surface: bool,
    /// keep tiled surface row copies, in-surface tile copies, in-place tiled downscales, and undrawn margin copies on the GPU
    gpu_tile_ops: bool,
    /// what the GPU drew moves between surfaces over the same memory without a trip through it, off with ZAKURO_SURFACE_REUSE=0
    pub(super) surface_reuse: bool,
    /// draws sample a whole RGBA8 surface where it was drawn, see direct_source, off with ZAKURO_DIRECT_TEXTURES=0
    direct_textures: bool,
    /// the presenter draws screens straight from their surfaces, see samples_screens, off with ZAKURO_DIRECT_SCREENS=0
    direct_screens: bool,
    /// transfers are drawn where they can be, see draw_transfer, off with ZAKURO_FRAGMENT_TRANSFERS=0
    fragment_transfers: bool,
    readback: Option<Buffer>,
    surfaces: Vec<Surface>,
    /// by the addr of the decoded texels
    textures: QuickMap<usize, Texture>,
    /// textures copied from surfaces, by what they are
    copies: QuickMap<DrawnTexture, Copied>,
    /// texture pack pictures, by the hash of the textures they replace
    replaced: HashMap<u64, Replaced>,
    /// HD movie pictures, see movie.rs and MOVIE_IMAGES: the images, the
    /// staging buffers with the batch that last used each, and how long the
    /// uploads took on this thread, how many, in all and the longest.
    movie_images: Vec<MovieImage>,
    movie_staging: Vec<(Buffer, u64)>,
    movie_uploads: (u32, std::time::Duration, std::time::Duration),
    /// the bytes those take, and how many they may, half the GPU's memory
    replaced_bytes: u64,
    replaced_budget: u64,
    /// how many of them may stay, each being memory of its own, some drivers only give out 4096 in all
    replaced_most: usize,
    /// how long the refresh spent uploading them, and how many
    /// bytes it uploaded
    replacing: (std::time::Duration, u64),
    /// the buffers they were uploaded from, by batch, freed once it's done
    staged: Vec<(u64, Buffer)>,
    /// the switches for pooled memory, the size budget and copying
    /// pictures on another thread.
    pooled_uploads: bool,
    upload_size_budget: bool,
    threaded_picture_copy: bool,
    /// device memory blocks pictures are carved from.
    image_pool: std::cell::RefCell<Vec<HeapBlock>>,
    /// staging buffers the GPU is done with, kept for the next big picture.
    spare: Vec<Buffer>,
    /// pictures being copied to staging memory, by hash.
    copying: HashMap<u64, Copying>,
    /// pictures put off for their size, by hash.
    deferred: std::collections::HashSet<u64>,
    /// pictures asked for and not uploaded yet, by hash, w/ the batch they were last asked for in
    waiting: HashMap<u64, (Arc<Material>, u64)>,
    /// the batch pictures are read and uploaded again from, after the GPU
    /// had no memory for one
    replacing_from: u64,
    /// the widest or tallest image the GPU makes
    max_image_size: u32,
    /// what unused texture units sample
    blank: Image,
    /// the tables' generation and where the batch copied them
    tables: Option<((u64, u64, u64, Read), u64)>,
    /// a hash of each lighting table, w/ the generation it was taken at, and which tables those were
    light_hashes: (u64, [(u64, u64); lighting::TABLES]),
    /// the sets of tables the batch copied and where, by the hashes of
    /// the lighting tables and the generations of the others
    copied_tables: Vec<(TablesKey, u64)>,
    recording: bool,
    /// uploads waiting for a barrier before anything reads them
    uploads: bool,
    /// the color and depth surfaces being rendered into
    rendering: Option<(usize, Option<usize>)>,
    /// the samples a pixel of that has.
    rendering_samples: u32,
    /// what of its buffers one with more than one covers, and the next draw's would, see samples_into.
    rendering_area: vk::Rect2D,
    draw_area: vk::Rect2D,
    /// what kept that from having more than one, for Timing::smoothed
    rendering_why: &'static str,
    /// the samples a pixel of a screen's models gets, 1 with anti-aliasing off, see samples_into.
    pub(super) samples: u32,
    /// which images the driver makes w/ MULTISAMPLED, those a compute shader writes second
    samples_of_one: [bool; 2],
    /// the samples asked for when it was made
    samples_asked: u32,
    /// what the draws do for frame interpolation
    pub(crate) pass: Pass,
    /// do draws go into twins at all, frame interpolation turns that on for a title drawing a picture every other refresh
    twins: bool,
    /// the setting drawing the bottom screen at half the scale, see bottom_scale.
    half_bottom: bool,
    /// the next draws go into the bottom screen's buffer, see halve_for_draw.
    pub(crate) bottom_draw: bool,
    /// the color and depth buffers, by address and width, that the title draws twice as wide
    /// as the screen and halves itself, a supersampling of its own. above the console's
    /// resolution they are drawn at half the scale across, into the left half of their
    /// images, so the title's halving meets the screen's own pixels, see set_squeezed.
    squeezed: Vec<(u32, u32)>,
    /// buffers a title works on a tile at a time, the GPU keeping them whole, see set_held.
    held: Vec<Held>,
    /// depth buffers whose lookup finds the color the GPU drew over the same memory dead, see
    /// set_dead_colors.
    dead_colors: Vec<u32>,
    /// the images a held buffer is read or written through at another width, by size.
    held_images: Vec<((u32, u32), Image)>,
    /// the tone's glow and spread images, a quarter of a scene's size at 1x either way, by
    /// that size and which, kept as long as the rasterizer: work recorded earlier may still
    /// read them, and a title has a size or two. see tone.comp.
    tone_images: Vec<((u32, u32), usize, Image)>,
    /// draws waiting to go into twins after the rendering they follow ends,
    /// so each run of draws into the same buffers renders into their twins once instead of once a draw
    twin_draws: Vec<Recorded>,
    /// the color surface the draw being recorded draws into, for the profiler (see COPY_KINDS).
    draw_target: Option<usize>,
    /// surfaces that draws waiting in twin_draws sample straight from (see direct_source) while
    /// the surface itself is untwinned: a real draw into one has to wait until those are recorded.
    twin_reads: Vec<usize>,
    /// textures sampled straight from their surfaces so far, see direct_source.
    pub(crate) direct_samples: u64,
    /// always copies textures out of surfaces, for comparing in tests, as experiment 1 << 24 does.
    pub(crate) copies_only: bool,
    /// textures copied from twins, as copies has those from surfaces
    twin_copies: QuickMap<DrawnTexture, Copied>,
    /// the batch the draw a draw in between follows staged its vertices and indices in, and where, the one in between reads them too
    twinned_inputs: Option<(u64, Staged, Staged, bool)>,
    batch: u64,
    name: String,
    /// how many times the console's res surfaces are drawn at
    scale: u32,
    /// what depth buffers get drawn into, DEPTH_FORMAT, or where the GPU can't, FLOAT_DEPTH_FORMAT
    depth_format: vk::Format,
    /// can the GPU blit the color format, scaling needs it
    blits: bool,
    /// can it blit the depth format too
    /// Intel's Windows drivers can't blit into it,
    /// so there a depth buffer gets scaled on the CPU on its way to and from memory (that's rare),
    /// and it has no image at the console's res
    depth_blits: bool,
    timing: Option<Timing>,
    barriers: u64,
    /// was anything that writes memory recorded since the last barrier, w/o that another one adds nothing
    unfenced: bool,
    renderings: u64,
    draws: u64,
    /// the pipelines compiled b4, kept on disk between runs, so a combination of fragment stages seen once doesn't stall again
    pipeline_cache: vk::PipelineCache,
    /// the file they are kept in, none for nowhere
    kept_pipelines: Option<Arc<std::path::Path>>,
    /// whether this run writes them, holding their lock, see lock_kept.
    /// one that can't take it reads them and keeps nothing.
    saves_pipelines: bool,
    _kept_lock: Option<std::fs::File>,
    /// surfaces a memory fill just covered whole, whose shadow holds what
    /// memory does exactly, for watch_filled.
    filled_whole: Vec<usize>,
}

impl Hardware {
    /// on a device of its own, keeping no pipelines, like the tests draw
    #[cfg(test)]
    pub fn new() -> Result<Hardware, String> {
        Hardware::with_device(Arc::new(own_device()?), false, None)
    }

    /// draws w/ a device made by render_device, the presenter may share it, and then shows screens straight from the GPU when direct
    /// the pipelines it compiles are kept in the file given
    pub fn with_device(shared: Arc<SharedDevice>, direct: bool, kept_pipelines: Option<std::path::PathBuf>) -> Result<Hardware, String> {
        // development switch: ZAKURO_FRESH_PIPELINES (debug.zakuro.fresh_pipelines on Android) neither reads
        // nor writes the kept pipelines, so every pipeline is compiled as on a first run
        let fresh = std::env::var_os("ZAKURO_FRESH_PIPELINES").is_some();
        let kept_pipelines: Option<Arc<std::path::Path>> = kept_pipelines.filter(|_| !fresh).map(Into::into);
        let (instance, device, physical, family) = (shared.instance.clone(), shared.device.clone(), shared.physical, shared.family);
        let (logic_ops, statistics, dynamic) = (shared.logic_ops, shared.statistics, shared.dynamic);
        // safe bc the physical device came from this instance
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        let name = properties.device_name_as_c_str().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let push = ash::khr::push_descriptor::Device::new(&instance, &device);
        let pushes = pushes_descriptors(&instance, physical);
        if !pushes {
            log::info!("descriptors are written into sets, not pushed: this driver mishandles pushes (B09)");
        }

        // safe bc everything below is made from the device just created, w/ create infos that live as long as each call
        unsafe {
            let queue = shared.queue;
            let memory_types = instance.get_physical_device_memory_properties(physical);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                        .queue_family_index(family),
                    None,
                )
                .map_err(vk_error("create a command pool"))?;
            let buffers = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(IN_FLIGHT as u32 + 1),
                )
                .map_err(vk_error("allocate a command buffer"))?;
            let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(vk_error("create a fence"))?;
            let mut spares = Vec::with_capacity(IN_FLIGHT);
            for &commands in &buffers[1..] {
                let fence = device.create_fence(&vk::FenceCreateInfo::default(), None).map_err(vk_error("create a fence"))?;
                spares.push((commands, fence));
            }

            // the fragment stages', then the program, whatever else it reads and the vertex shader's inputs
            let bindings: Vec<_> = (0..8)
                .map(|binding| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(match binding {
                            0..=2 => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                            3 | 6 => vk::DescriptorType::UNIFORM_BUFFER,
                            _ => vk::DescriptorType::STORAGE_BUFFER,
                        })
                        .descriptor_count(1)
                        .stage_flags(if binding < 5 { vk::ShaderStageFlags::FRAGMENT } else { vk::ShaderStageFlags::VERTEX })
                })
                .collect();
            let set_layout = device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().flags(set_layout_flags(pushes)).bindings(&bindings),
                    None,
                )
                .map_err(vk_error("create a descriptor set layout"))?;
            let set_layouts = [set_layout];
            let layout = device
                .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts), None)
                .map_err(vk_error("create a pipeline layout"))?;
            let multisampling_asked = crate::multisampling_wanted();
            let module = |spirv: &[u8]| -> Result<vk::ShaderModule, String> {
                let mut words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
                if multisampling_asked > 1 && [FRAGMENT_SPIRV, FRAGMENT_DEPTH_SPIRV].contains(&spirv) {
                    words = centroid_inputs(&words);
                }
                device
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(vk_error("create a shader module"))
            };
            let vertex_shader = module(VERTEX_SPIRV)?;
            let fragment_shader = module(FRAGMENT_SPIRV)?;
            let depth_fragment_shader = module(FRAGMENT_DEPTH_SPIRV)?;
            let shade_shader = module(SHADE_SPIRV)?;

            let unmade = || Buffer {
                buffer: vk::Buffer::null(),
                memory: vk::DeviceMemory::null(),
                size: 0,
                mapped: std::ptr::null_mut(),
                incoherent: false,
            };
            let depth_format = depth_format(&instance, physical).ok_or("the GPU can't draw into a depth and stencil format")?;
            if depth_format == FLOAT_DEPTH_FORMAT {
                log::info!("depth buffers are drawn in 32-bit floats standing for the console's 24 bits");
            }
            let blits_into = |format| {
                let features = instance.get_physical_device_format_properties(physical, format).optimal_tiling_features;
                features.contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::BLIT_DST)
            };
            let blits = blits_into(COLOR_FORMAT);
            // ZAKURO_DEPTH_BLITS=0 scales depth buffers the other way anyway, to tell the two apart
            let depth_blits = blits_into(depth_format) && crate::backend::renderer_options().map_or_else(|| std::env::var("ZAKURO_DEPTH_BLITS").map_or(true, |v| v != "0"), |options| options.depth_blits);
            if !depth_blits {
                log::info!("the GPU can't blit depth buffers, they are scaled on the CPU on their way to and from memory");
            }
            let (samples, samples_of_one) = multisampling(&instance, physical, shared.multisampled, depth_format, &properties.limits, multisampling_asked);
            let timestamps = instance.get_physical_device_queue_family_properties(physical)[family as usize].timestamp_valid_bits > 0;
            // the driver checks the data is for this GPU and ignores it if not
            let saved = kept_pipelines.as_deref().and_then(read_pipeline_cache).unwrap_or_default();
            let pipeline_cache = device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&saved), None)
                .or_else(|_| device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None))
                .map_err(vk_error("create a pipeline cache"))?;
            let (kept_lock, saves_pipelines) = match kept_pipelines.as_deref().map(lock_kept) {
                Some(Err(())) => {
                    log::warn!("another process is writing this game's pipelines, a shader precompile: this run reads them and keeps nothing");
                    (None, false)
                }
                Some(Ok(lock)) => (lock, true),
                None => (None, true),
            };
            let saving = kept_pipelines.clone().filter(|_| saves_pipelines);
            let deadly = driver_id(&instance, physical) == vk::DriverId::QUALCOMM_PROPRIETARY;
            if !cfg!(test) {
                trials::start(saving.as_deref().filter(|_| deadly));
            }
            let compiler = Compiler::start(device.clone(), pipeline_cache, saving, layout, [fragment_shader, depth_fragment_shader], dynamic, depth_format);
            let blend_state = dynamic.blend.then(|| ash::ext::extended_dynamic_state3::Device::new(&instance, &device));
            let logic_op_state = dynamic.logic_op.then(|| ash::ext::extended_dynamic_state2::Device::new(&instance, &device));
            let mut hardware = Hardware {
                ring: unmade(),
                sets: SetPools::default(),
                in_flight: VecDeque::with_capacity(IN_FLIGHT),
                free: spares.into_iter().map(|(commands, fence)| Frame { commands, fence, ring: unmade(), sets: SetPools::default(), pending: None }).collect(),
                blank: Image {
                    image: vk::Image::null(),
                    memory: vk::DeviceMemory::null(),
                    view: vk::ImageView::null(),
                    layout: vk::ImageLayout::UNDEFINED,
                    submitted: vk::ImageLayout::UNDEFINED,
                    aspect: vk::ImageAspectFlags::COLOR,
                    levels: 1,
                    storage: false,
                    multisampled: false,
                    samples_of_one: false,
                    samples: None,
                    samples_hold: SamplesHold::Nothing("new"),
                    usage: vk::ImageUsageFlags::empty(),
                    aspect_views: None,
                    pooled: None,
                },
                _shared: shared,
                direct,
                device,
                push,
                pushes,
                unbound: None,
                queue,
                memory_types,
                uniform_alignment: properties.limits.min_uniform_buffer_offset_alignment.max(16),
                storage_alignment: properties.limits.min_storage_buffer_offset_alignment.max(16),
                pool,
                commands: buffers[0],
                fence,
                set_layout,
                layout,
                vertex_shader,
                fragment_shader,
                depth_fragment_shader,
                shade_shader,
                // shading on the CPU instead, to tell the two apart
                // an integrated GPU does worse at it than the CPU,
                // its draws read each vertex's inputs and uniforms out of storage buffers, one load after another
                // ZAKURO_GPU_SHADERS=1 makes it shade anyway
                shades: shades_on(
                    crate::backend::renderer_options().map_or_else(crate::backend::gpu_shaders_asked, |options| options.gpu_shaders),
                    properties.device_type,
                    driver_id(&instance, physical),
                    std::env::var("CALAMANSI_SAFE_GPU_SHADERS").map_or(true, |v| v != "0"),
                ),
                // interpreting them all instead, to tell the two apart
                translates: crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_INTERPRET_SHADERS").is_none(), |options| options.translate_shaders),
                scratch: Vec::new(),
                translated: QuickMap::default(),
                last_translation: [None; 2],
                built: HashSet::new(),
                settled: 0,
                modules: HashMap::new(),
                // to draw thru the pipeline made for each draw from the first on, like the tests do
                waits: cfg!(test) || crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_WAIT_FOR_SHADERS").is_some(), |options| options.wait_for_shaders),
                generic: crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_GENERIC_SHADERS").is_some(), |options| options.generic_shaders),
                compiler,
                logic_ops,
                dynamic,
                loses_depth: driver_id(&instance, physical) == vk::DriverId::QUALCOMM_PROPRIETARY,
                blend_state,
                logic_op_state,
                programs: QuickMap::default(),
                uniforms: Block::default(),
                shading: Block::default(),
                pipelines: QuickMap::default(),
                last_pipeline: None,
                transfer: None,
                fragment_transfer: None,
                spread: [None, None],
                depth: None,
                upright: None,
                upright_image: None,
                tone: None,
                samplers: QuickMap::default(),
                max_bias: properties.limits.max_sampler_lod_bias,
                used: 0,
                heap: unmade(),
                heap_used: 0,
                arrays: QuickMap::default(),
                set: Set::default(),
                pushed: [None; BINDINGS],
                push_all: match std::env::var("ZAKURO_PUSH_ALL").as_deref() {
                    Ok("1") => true,
                    Ok("0") => false,
                    _ => properties.vendor_id == 0x5143,
                },
                overwrite_discard: std::env::var("ZAKURO_OVERWRITE_DISCARD").is_ok_and(|v| v == "1"),
                leading_surface: std::env::var("ZAKURO_LEADING_SURFACE").is_ok_and(|v| v == "1"),
                gpu_tile_ops: std::env::var("ZAKURO_GPU_TILE_OPS").is_ok_and(|v| v == "1"),
                surface_reuse: std::env::var("ZAKURO_SURFACE_REUSE").map_or(true, |v| v != "0"),
                direct_textures: std::env::var("ZAKURO_DIRECT_TEXTURES").map_or(true, |v| v != "0"),
                direct_screens: std::env::var("ZAKURO_DIRECT_SCREENS").map_or(true, |v| v != "0"),
                fragment_transfers: std::env::var("ZAKURO_FRAGMENT_TRANSFERS").map_or(true, |v| v != "0"),
                readback: None,
                surfaces: Vec::new(),
                textures: QuickMap::default(),
                copies: QuickMap::default(),
                replaced: HashMap::new(),
                movie_images: Vec::new(),
                movie_staging: Vec::new(),
                movie_uploads: Default::default(),
                replaced_bytes: 0,
                // half the GPU's own memory, up to 4 GiB, and a quarter (up to 2) of an integrated one's, which is the computer's
                replaced_budget: {
                    let heaps = &memory_types.memory_heaps[..memory_types.memory_heap_count as usize];
                    let local = heaps.iter().filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL)).map(|heap| heap.size);
                    let local = local.max().unwrap_or(1 << 30);
                    match properties.device_type {
                        vk::PhysicalDeviceType::INTEGRATED_GPU => (local / 4).min(2 << 30),
                        _ => (local / 2).min(4 << 30),
                    }
                },
                replaced_most: (properties.limits.max_memory_allocation_count / 2).min(4096) as usize,
                replacing: (std::time::Duration::ZERO, 0),
                staged: Vec::new(),
                pooled_uploads: crate::backend::renderer_options().map_or(true, |options| options.pooled_uploads),
                upload_size_budget: crate::backend::renderer_options().map_or(true, |options| options.upload_size_budget),
                threaded_picture_copy: crate::backend::renderer_options().map_or(true, |options| options.threaded_picture_copy),
                image_pool: std::cell::RefCell::new(Vec::new()),
                spare: Vec::new(),
                copying: HashMap::new(),
                deferred: std::collections::HashSet::new(),
                waiting: HashMap::new(),
                replacing_from: 0,
                max_image_size: properties.limits.max_image_dimension2_d,
                tables: None,
                light_hashes: (u64::MAX, [(0, 0); lighting::TABLES]),
                copied_tables: Vec::new(),
                recording: false,
                uploads: false,
                rendering: None,
                rendering_samples: 1,
                rendering_area: vk::Rect2D::default(),
                draw_area: vk::Rect2D::default(),
                rendering_why: "",
                samples,
                samples_of_one,
                samples_asked: multisampling_asked,
                pass: Pass::Real,
                twins: false,
                half_bottom: false,
                bottom_draw: false,
                squeezed: Vec::new(),
                held: Vec::new(),
                dead_colors: Vec::new(),
                held_images: Vec::new(),
                tone_images: Vec::new(),
                twin_draws: Vec::new(),
                draw_target: None,
                twin_reads: Vec::new(),
                direct_samples: 0,
                copies_only: false,
                twin_copies: QuickMap::default(),
                twinned_inputs: None,
                batch: 0,
                name,
                scale: 1,
                depth_format,
                blits,
                depth_blits,
                // the queue has to count time for timestamps to mean anything
                timing: (std::env::var_os("ZAKURO_GPU_TIMES").is_some() && timestamps).then(|| Timing {
                        period: properties.limits.timestamp_period as f64,
                        pools: HashMap::new(),
                        current: Work::Other,
                        deferred: None,
                        targets: HashMap::new(),
                        smoothed: HashMap::new(),
                        reads: HashMap::new(),
                        current_target: None,
                        per_target: HashMap::new(),
                        vertices: HashMap::new(),
                        since_pass: None,
                        breaks: HashMap::new(),
                        areas: HashMap::new(),
                        shortcuts: HashMap::new(),
                        lightings: HashMap::new(),
                        totals: [0.0; WORK_NAMES.len()],
                        batches: 0,
                        barriers: 0,
                        renderings: 0,
                        draws: 0,
                        statistics: statistics.then(HashMap::new),
                        counts: [0; 4],
                        waited: [(0.0, 0); 2],
                    }),
                barriers: 0,
                unfenced: true,
                renderings: 0,
                draws: 0,
                pipeline_cache,
                kept_pipelines,
                saves_pipelines,
                _kept_lock: kept_lock,
                filled_whole: Vec::new(),
            };
            let ring_usage = vk::BufferUsageFlags::VERTEX_BUFFER
                | vk::BufferUsageFlags::INDEX_BUFFER
                | vk::BufferUsageFlags::UNIFORM_BUFFER
                | vk::BufferUsageFlags::STORAGE_BUFFER
                | vk::BufferUsageFlags::TRANSFER_SRC;
            hardware.ring = hardware.buffer(RING_SIZE, ring_usage, false)?;
            for i in 0..hardware.free.len() {
                hardware.free[i].ring = hardware.buffer(RING_SIZE, ring_usage, false)?;
            }
            hardware.heap = hardware.buffer(HEAP_SIZE, vk::BufferUsageFlags::STORAGE_BUFFER, false)?;
            log::debug!(
                target: "zakuro_gpu::programs",
                "storage buffers bind up to {} bytes at offsets of {}, the heap's {} and the ring's {} bytes, vertex fetch robust {}",
                properties.limits.max_storage_buffer_range,
                properties.limits.min_storage_buffer_offset_alignment,
                HEAP_SIZE,
                RING_SIZE,
                std::env::var_os("ZAKURO_ROBUST").is_some()
            );
            hardware.begin()?;
            hardware.blank = hardware.image(
                1,
                1,
                COLOR_FORMAT,
                vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                vk::ImageAspectFlags::COLOR,
            )?;
            transition_image(
                &hardware.device,
                hardware.commands,
                &mut hardware.barriers,
                &mut hardware.blank,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
            // the generic pipelines, while the title starts, a draw that needs one b4 it's made makes it itself, like b4
            if dynamic.blend && !hardware.waits {
                for key in with_samples(generic_keys(hardware.shades), hardware.samples) {
                    let module = hardware.vertex_module(key.vertex);
                    hardware.compiler.send_generic(Job::Compile(key, module));
                }
            }
            if let Some(path) = hardware.kept_pipelines.clone().filter(|_| !hardware.waits) {
                if warms_pipelines() {
                    let keys = read_keys(&keys_path(&path), dynamic);
                    let modules = [hardware.vertex_shader, hardware.shade_shader];
                    let shades = hardware.shades;
                    // an interpreted key is of no use to a run that does not shade
                    let keys = keys.into_iter().filter(|key| shades || key.vertex == VertexStage::Placed).collect();
                    hardware.compiler.warm(keys, hardware.samples, |key| Job::Compile(key, if key.vertex == VertexStage::Placed { modules[0] } else { modules[1] }));
                }
                if warms_programs() {
                    crate::shader::jit::start_title(Some(programs_path(&path)));
                }
            }
            Ok(hardware)
        }
    }

    /// the GPU it draws with
    pub fn name(&self) -> &str {
        &self.name
    }

    /// does it run vertex shaders
    pub(crate) fn shades(&self) -> bool {
        self.shades
    }

    /// whether a draw would replace rows that another buffer over the same
    /// memory drew and memory lacks, were its triangles placed on the CPU,
    /// where replaces can see them cover its scissor. a draw the GPU shades
    /// has that buffer brought down first, a wait for the GPU. or whether it would replace what a buffer multisampled
    /// for a screen holds, so its samples can start anew, see samples_into.
    pub(super) fn replaces_if_placed(&self, draw: &Draw) -> bool {
        let multisampled = self.samples > 1
            && self.surfaces.iter().any(|s| !s.retired && s.addr == draw.target && s.width == draw.width && self.lately(s.modelled) && self.lately(s.transferred));
        if !self.surface_reuse && !self.overwrite_discard && !multisampled {
            return false;
        }
        let may = may_replace(draw);
        if multisampled && (may.color || may.depth) {
            return true;
        }
        let drawn_over = |addr: u32, kind: Kind| {
            let len = draw.width * draw.height * kind.bytes();
            self.surfaces.iter().any(|s| {
                let same = s.addr == addr && s.width == draw.width && s.height == draw.height && s.kind == kind;
                !s.retired && !same && s.dirty_overlaps(addr, len)
            })
        };
        (may.color && drawn_over(draw.target, Kind::Color(draw.format)))
            || (may.depth && draw.depth.is_some_and(|(addr, bytes)| drawn_over(addr, Kind::Depth(bytes))))
    }

    /// how many times the console's res it draws at
    pub fn scale(&self) -> u32 {
        self.scale
    }

    /// the samples a pixel asked for when it was made, see crate::set_multisampling.
    pub(crate) fn multisampling(&self) -> u32 {
        self.samples_asked
    }

    /// whether copies and fills between buffers at the console's tiles stay on the GPU, ZAKURO_GPU_TILE_OPS
    pub(crate) fn gpu_tile_ops(&self) -> bool {
        self.gpu_tile_ops
    }

    /// draws the bottom screen at half the scale, see bottom_scale. turned off, the buffers
    /// drawn so come back to the whole scale.
    pub fn set_half_bottom(&mut self, on: bool) -> Result<(), String> {
        self.half_bottom = on;
        if !on {
            for index in 0..self.surfaces.len() {
                self.unhalve(index)?;
            }
        }
        Ok(())
    }

    /// the scale bottom-screen draws go in at, when not the whole one.
    fn half_scale(&self) -> Option<u32> {
        crate::bottom_scale(self.scale, self.half_bottom)
    }

    /// draws at a multiple of the console's res, b4 anything's drawn, when the GPU can scale surfaces, and says the one it took
    pub fn set_scale(&mut self, scale: u32) -> u32 {
        self.materialize_clears();
        if self.surfaces.is_empty() && self.blits {
            // up to 8, and no more than keeps the biggest buffers (1024 pixels across) inside what the GPU makes
            self.scale = scale.clamp(1, 8).min((self.max_image_size / 1024).max(1));
        }
        self.scale
    }

    /// a host visible buffer, mapped for as long as it lives, one the host reads back from is cached since reading uncached memory is slow
    fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, readback: bool) -> Result<Buffer, String> {
        // safe bc it's plain object creation on our device
        unsafe {
            let buffer = self
                .device
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(usage).sharing_mode(vk::SharingMode::EXCLUSIVE),
                    None,
                )
                .map_err(vk_error("create a buffer"))?;
            let requirements = self.device.get_buffer_memory_requirements(buffer);
            let visible = vk::MemoryPropertyFlags::HOST_VISIBLE;
            let allocated = if readback {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_CACHED)
                    .or_else(|_| self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT))
            } else {
                self.allocate(requirements, visible | vk::MemoryPropertyFlags::HOST_COHERENT)
            };
            // what was made goes again when a later step fails
            let (memory, flags) = match allocated {
                Ok(allocated) => allocated,
                Err(error) => {
                    self.device.destroy_buffer(buffer, None);
                    return Err(error);
                }
            };
            let mapped = self.device.bind_buffer_memory(buffer, memory, 0).map_err(vk_error("bind buffer memory")).and_then(|()| {
                self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vk_error("map memory"))
            });
            let mapped = match mapped {
                Ok(mapped) => mapped as *mut u8,
                Err(error) => {
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                    return Err(error);
                }
            };
            let incoherent = !flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            Ok(Buffer { buffer, memory, size, mapped, incoherent })
        }
    }

    /// memory with at least flags, and the flags it really has
    fn allocate(
        &self,
        requirements: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<(vk::DeviceMemory, vk::MemoryPropertyFlags), String> {
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types
            .iter()
            .enumerate()
            .position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags))
            .ok_or("no memory type fits")?;
        // safe bc it's an allocation of a type the device reported
        let memory = unsafe {
            self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index as u32),
                None,
            )
        }
        .map_err(vk_error("allocate memory"))?;
        Ok((memory, types[index].property_flags))
    }

    /// an image in device memory, in no layout till transition_image gives it one
    fn image(&self, width: u32, height: u32, format: vk::Format, usage: vk::ImageUsageFlags, aspect: vk::ImageAspectFlags) -> Result<Image, String> {
        self.image_levels(width, height, 1, format, usage, aspect)
    }

    /// same w/ levels sizes, each half the last
    fn image_levels(
        &self,
        width: u32,
        height: u32,
        levels: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image, String> {
        self.image_in(width, height, levels, format, usage, aspect, false)
    }

    /// memory for an image carved from a pooled block, with the offset in
    /// it and whether it is pooled, otherwise memory of its own.
    fn image_memory(&self, requirements: vk::MemoryRequirements) -> Result<(vk::DeviceMemory, u64, bool), String> {
        let flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let types = &self.memory_types.memory_types[..self.memory_types.memory_type_count as usize];
        let index = types.iter().enumerate().position(|(i, t)| requirements.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(flags));
        let (Some(index), true) = (index, requirements.size <= POOL_BLOCK) else {
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        let mut heap = self.image_pool.borrow_mut();
        for block in heap.iter_mut().filter(|block| block.kind == index as u32) {
            if let Some(at) = carve(&mut block.free, requirements.size, requirements.alignment) {
                return Ok((block.memory, at, true));
            }
        }
        // SAFETY: an allocation of a type the device reported
        let made = unsafe {
            self.device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(POOL_BLOCK).memory_type_index(index as u32), None)
        };
        let Ok(memory) = made else {
            drop(heap);
            return self.allocate(requirements, flags).map(|(memory, _)| (memory, 0, false));
        };
        MADE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut block = HeapBlock { memory, kind: index as u32, size: POOL_BLOCK, free: vec![(0, POOL_BLOCK)] };
        let at = carve(&mut block.free, requirements.size, requirements.alignment).unwrap_or(0);
        heap.push(block);
        Ok((memory, at, true))
    }

    /// gives pooled memory back, and a block wholly free goes unless it is
    /// the only one. ponytail: that one stays, 64 MB held for good.
    fn pool_free(&self, memory: vk::DeviceMemory, at: u64, size: u64) {
        let mut heap = self.image_pool.borrow_mut();
        let Some(index) = heap.iter().position(|block| block.memory == memory) else { return };
        uncarve(&mut heap[index].free, at, size);
        if heap.len() > 1 && heap[index].free == [(0, heap[index].size)] {
            // SAFETY: nothing is carved from it, and the GPU is done with what was
            unsafe { self.device.free_memory(memory, None) };
            heap.remove(index);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn image_in(
        &self,
        width: u32,
        height: u32,
        levels: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        pooled: bool,
    ) -> Result<Image, String> {
        self.image_of(width, height, levels, format, usage, aspect, pooled, 1)
    }

    /// image_in with more than one sample a pixel
    #[allow(clippy::too_many_arguments)]
    fn image_of(
        &self,
        width: u32,
        height: u32,
        levels: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        pooled: bool,
        samples: u32,
    ) -> Result<Image, String> {
        MADE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let storage = usage.contains(vk::ImageUsageFlags::STORAGE);
        let multisampled = self.samples > 1
            && samples == 1
            && usage.intersects(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT);
        let samples_of_one = multisampled && self.samples_of_one[usize::from(storage)];
        // safe bc it's plain object creation on our device
        unsafe {
            let image = self
                .device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .flags(if samples_of_one { MULTISAMPLED } else { vk::ImageCreateFlags::empty() })
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D { width, height, depth: 1 })
                        .mip_levels(levels)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::from_raw(samples))
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(vk_error("create an image"))?;
            let requirements = self.device.get_image_memory_requirements(image);
            // what was made goes again when a later step fails
            let made = if pooled {
                self.image_memory(requirements)
            } else {
                self.allocate(requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL).map(|(memory, _)| (memory, 0, false))
            };
            let (memory, at, carved) = match made {
                Ok(made) => made,
                Err(error) => {
                    self.device.destroy_image(image, None);
                    return Err(error);
                }
            };
            let pooled = carved.then_some((at, requirements.size));
            let range = vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(levels).layer_count(1);
            let make_view = |aspect: vk::ImageAspectFlags| {
                self.device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(range.aspect_mask(aspect)),
                        None,
                    )
                    .map_err(vk_error("create an image view"))
            };
            let views = self.device.bind_image_memory(image, memory, at).map_err(vk_error("bind image memory")).and_then(|()| {
                let view = make_view(aspect)?;
                // a sampled view has one aspect, a depth and stencil image has a view of each
                let both = vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL;
                if aspect != both || !usage.contains(vk::ImageUsageFlags::SAMPLED) {
                    return Ok((view, None));
                }
                let depth = make_view(vk::ImageAspectFlags::DEPTH).inspect_err(|_| self.device.destroy_image_view(view, None))?;
                let stencil = make_view(vk::ImageAspectFlags::STENCIL).inspect_err(|_| {
                    self.device.destroy_image_view(view, None);
                    self.device.destroy_image_view(depth, None);
                })?;
                Ok((view, Some([depth, stencil])))
            });
            let (view, aspect_views) = match views {
                Ok(views) => views,
                Err(error) => {
                    self.device.destroy_image(image, None);
                    match pooled {
                        Some((at, size)) => self.pool_free(memory, at, size),
                        None => self.device.free_memory(memory, None),
                    }
                    return Err(error);
                }
            };
            Ok(Image {
                image,
                memory,
                view,
                layout: vk::ImageLayout::UNDEFINED,
                submitted: vk::ImageLayout::UNDEFINED,
                aspect,
                levels,
                storage,
                multisampled,
                samples_of_one,
                samples: None,
                samples_hold: SamplesHold::Nothing("new"),
                usage,
                aspect_views,
                pooled,
            })
        }
    }

    fn destroy_image(&self, image: &Image) {
        // safe bc it's only called once the GPU is done w/ the image
        unsafe {
            self.device.destroy_image_view(image.view, None);
            for &view in image.aspect_views.iter().flatten() {
                self.device.destroy_image_view(view, None);
            }
            self.device.destroy_image(image.image, None);
            match image.pooled {
                Some((at, size)) => self.pool_free(image.memory, at, size),
                None => self.device.free_memory(image.memory, None),
            }
        }
        if let Some(samples) = &image.samples {
            self.destroy_image(samples);
        }
    }

    fn begin(&mut self) -> Result<(), String> {
        if !self.recording {
            // safe bc the command buffer isn't in use, the last batch was waited for
            unsafe {
                self.device
                    .begin_command_buffer(
                        self.commands,
                        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(vk_error("begin a command buffer"))?;
            }
            self.recording = true;
            self.set = Set::default();
            self.pushed = [None; BINDINGS];
            self.start_timing()?;
            // the batch b4 may still be running
            self.unfenced = true;
            self.barrier();
        }
        Ok(())
    }

    /// stamps the start of a batch, when its time is being measured
    fn start_timing(&mut self) -> Result<(), String> {
        let commands = self.commands;
        let Some(timing) = &mut self.timing else { return Ok(()) };
        let pool = match timing.pools.get_mut(&commands) {
            Some((pool, marks)) => {
                marks.clear();
                *pool
            }
            None => {
                let info = vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(TIMESTAMPS);
                // safe bc it's a pool of ours, made once per command buffer
                let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                timing.pools.insert(commands, (pool, Vec::new()));
                pool
            }
        };
        timing.current = Work::Other;
        timing.deferred = None;
        // safe bc we're recording, outside rendering
        unsafe {
            self.device.cmd_reset_query_pool(commands, pool, 0, TIMESTAMPS);
            self.device.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, pool, 0);
        }
        if let Some(statistics) = &mut timing.statistics {
            let pool = match statistics.get(&commands) {
                Some(&pool) => pool,
                None => {
                    let info = vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::PIPELINE_STATISTICS)
                        .query_count(1)
                        .pipeline_statistics(STATISTICS);
                    // safe bc it's a pool of ours, made once per command buffer
                    let pool = unsafe { self.device.create_query_pool(&info, None) }.map_err(vk_error("create a query pool"))?;
                    statistics.insert(commands, pool);
                    pool
                }
            };
            // safe bc we're recording outside rendering, ended b4 submitting
            unsafe {
                self.device.cmd_reset_query_pool(commands, pool, 0, 1);
                self.device.cmd_begin_query(commands, pool, 0, vk::QueryControlFlags::empty());
            }
        }
        Ok(())
    }

    /// the GPU starts on another kind of work, the time since the last stamp goes to the kind b4, ended stamps the end of the batch
    fn mark(&mut self, work: Work, ended: bool) {
        let commands = self.commands;
        let open = self.rendering.is_some();
        let Some(timing) = &mut self.timing else { return };
        if open && !ended && work != Work::Draw {
            timing.deferred = Some(work);
            return;
        }
        timing.deferred = None;
        if !self.recording || (timing.current == work && !ended) {
            return;
        }
        if let Some((pool, marks)) = timing.pools.get_mut(&commands) {
            if (marks.len() as u32) + 1 < TIMESTAMPS {
                // safe bc we're recording, the query was reset when the batch began
                unsafe { self.device.cmd_write_timestamp2(commands, vk::PipelineStageFlags2::ALL_COMMANDS, *pool, marks.len() as u32 + 1) };
                marks.push(timing.current);
                timing.targets.entry(commands).or_default().push(timing.current_target);
            }
        }
        if work != Work::Draw {
            timing.since_pass = Some(work);
        }
        timing.current = work;
        timing.current_target = None;
    }

    /// starts a timed segment of draws into a render pass target, for the per-target times.
    fn mark_pass(&mut self, color: usize, depth: bool) {
        if self.timing.is_none() {
            return;
        }
        self.mark(Work::Draw, true);
        let s = &self.surfaces[color];
        let target = (s.addr, s.width, s.height, depth);
        if let Some(timing) = &mut self.timing {
            timing.current_target = Some(target);
            timing.per_target.entry(target).or_default().1 += 1;
            let reason = timing.since_pass.take().unwrap_or(Work::Draw);
            *timing.breaks.entry((target, reason)).or_default() += 1;
        }
    }

    /// adds up a finished batch's times and logs them every so many
    fn add_times(&mut self, commands: vk::CommandBuffer) -> Result<(), String> {
        let barriers = std::mem::take(&mut self.barriers);
        let renderings = std::mem::take(&mut self.renderings);
        let draws = std::mem::take(&mut self.draws);
        let surface_count = self.surfaces.len();
        let Some(timing) = &mut self.timing else { return Ok(()) };
        let Some((pool, marks)) = timing.pools.get_mut(&commands) else { return Ok(()) };
        if !marks.is_empty() {
            let mut stamps = vec![0u64; marks.len() + 1];
            // safe bc the batch finished, its fence was waited for
            unsafe {
                self.device
                    .get_query_pool_results(*pool, 0, &mut stamps, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
                    .map_err(vk_error("read timestamps"))?;
            }
            let targets = timing.targets.remove(&commands).unwrap_or_default();
            for (i, &work) in marks.iter().enumerate() {
                let ms = stamps[i + 1].wrapping_sub(stamps[i]) as f64 * timing.period / 1e6;
                timing.totals[work as usize] += ms;
                if let Some(Some(target)) = targets.get(i) {
                    timing.per_target.entry(*target).or_default().0 += ms;
                }
            }
            marks.clear();
        }
        if let Some(&pool) = timing.statistics.as_ref().and_then(|statistics| statistics.get(&commands)) {
            let mut values = [[0u64; 4]];
            // safe bc the batch finished, its fence was waited for
            unsafe {
                self.device
                    .get_query_pool_results(pool, 0, &mut values, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
                    .map_err(vk_error("read pipeline statistics"))?;
            }
            for (count, value) in timing.counts.iter_mut().zip(values[0]) {
                *count += value;
            }
        }
        timing.barriers += barriers;
        timing.renderings += renderings;
        timing.draws += draws;
        timing.batches += 1;
        if timing.batches == TIMED_BATCHES {
            let total: f64 = timing.totals.iter().sum();
            let parts: Vec<String> = WORK_NAMES
                .iter()
                .zip(timing.totals)
                .filter(|&(_, ms)| ms > 0.0)
                .map(|(name, ms)| format!("{name} {ms:.1}"))
                .collect();
            let shaded = match timing.statistics {
                Some(_) => {
                    let millions = timing.counts.map(|count| count as f64 / 1e6);
                    format!(
                        ", shaded {:.2}M vertices, {:.2}M primitives, {:.2}M fragments, {:.2}M compute",
                        millions[0], millions[1], millions[2], millions[3]
                    )
                }
                None => String::new(),
            };
            let [(room, rooms), (done, dones)] = timing.waited;
            let surfaces = surface_count;
            log::info!(
                target: "zakuro_gpu::times",
                "GPU over {TIMED_BATCHES} batches: {total:.1} ms, {}, {} barriers, {} render passes, {} draws{shaded}, \
                 the host waited {room:.1} ms for room {rooms} times and {done:.1} ms for work done {dones} times, \
                 twins: {} render passes, {} draws, transfers (count/Mpixels): {}, texture copies partial/own target/whole/sampled directly: {:?},                  images made {}, memory blocks allocated {}, surfaces made {} twins made {} copies made {}, surfaces {},                  fills cleared alone {}/{:.0}M, as renderings began {}/{:.0}M, GPU-shaded draws translated/interpreted/interpreted in place/generic {:?}",
                parts.join(", "),
                timing.barriers,
                timing.renderings,
                timing.draws,
                TWIN_RENDERINGS[0].swap(0, std::sync::atomic::Ordering::Relaxed),
                TWIN_RENDERINGS[1].swap(0, std::sync::atomic::Ordering::Relaxed),
                ["display", "display_twin", "texture", "texture_twin", "texture_rgba8"]
                    .iter()
                    .zip(&TRANSFERS)
                    .map(|(name, [count, pixels])| {
                        let (count, pixels) = (count.swap(0, std::sync::atomic::Ordering::Relaxed), pixels.swap(0, std::sync::atomic::Ordering::Relaxed));
                        format!("{name} {count}/{:.0}", pixels as f64 / 1e6)
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                COPY_KINDS.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed)),
                MADE[0].swap(0, std::sync::atomic::Ordering::Relaxed),
                MADE[1].swap(0, std::sync::atomic::Ordering::Relaxed),
                MADE[2].swap(0, std::sync::atomic::Ordering::Relaxed),
                MADE[3].swap(0, std::sync::atomic::Ordering::Relaxed),
                MADE[4].swap(0, std::sync::atomic::Ordering::Relaxed),
                surfaces,
                CLEARS[0][0].swap(0, std::sync::atomic::Ordering::Relaxed),
                CLEARS[0][1].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6,
                CLEARS[1][0].swap(0, std::sync::atomic::Ordering::Relaxed),
                CLEARS[1][1].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6,
                SHADE_PATHS.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed)),
            );
            timing.waited = [(0.0, 0); 2];
            let mut targets: Vec<(PassTarget, (f64, u32, u32))> = timing.per_target.drain().collect();
            targets.sort_by(|a, b| b.1 .0.total_cmp(&a.1 .0));
            let top: Vec<String> = targets
                .iter()
                .take(8)
                .map(|(target, (ms, passes, draws))| {
                    let (addr, width, height, depth) = target;
                    let vertices = timing.vertices.get(target).copied().unwrap_or(0) as f64 / 1e6;
                    let mut reasons: Vec<(String, u32)> = timing
                        .breaks
                        .iter()
                        .filter(|((t, _), _)| t == target)
                        .map(|((_, work), n)| (WORK_NAMES[*work as usize].to_owned(), *n))
                        .collect();
                    reasons.sort_by(|a, b| b.1.cmp(&a.1));
                    let reasons: Vec<String> = reasons.iter().map(|(name, n)| format!("{name} {n}")).collect();
                    format!(
                        "0x{addr:08X} {width}x{height}{} {ms:.1} ms {passes} passes {draws} draws {vertices:.2}M vertices asked, after [{}]",
                        if *depth { "+depth" } else { "" },
                        reasons.join(", ")
                    )
                })
                .collect();
            timing.vertices.clear();
            timing.breaks.clear();
            let mut areas: Vec<_> = timing.areas.drain().collect();
            areas.sort_by(|a, b| b.1 .2.total_cmp(&a.1 .2));
            let classes: Vec<String> = areas
                .iter()
                .take(8)
                .map(|((alpha, blend, textures, lighting), (draws, triangles, area))| {
                    format!(
                        "{}{}tex 0x{textures:X}{} {draws} draws {:.2}M tris {:.1}M px",
                        if *alpha { "alpha " } else { "" },
                        if *blend { "blend " } else { "" },
                        if *lighting { " lit" } else { "" },
                        *triangles as f64 / 1e6,
                        area / 1e6
                    )
                })
                .collect();
            let _ = classes;
            let mut lightings: Vec<_> = timing.lightings.drain().collect();
            lightings.sort_by(|a, b| b.1.cmp(&a.1));
            for (summary, draws) in lightings.iter().take(4) {
                log::info!(target: "zakuro_gpu::times", "lit draws: {draws} {summary}");
            }
            let mut shortcuts: Vec<_> = timing.shortcuts.drain().collect();
            shortcuts.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
            for ((alpha, lighting, early, reads, textures), (draws, sample)) in shortcuts.iter().take(6) {
                log::info!(
                    target: "zakuro_gpu::times",
                    "draws by class: {draws} alpha_test={alpha} lighting={lighting} early_alpha={early} reads_lighting={reads} tex=0x{textures:X} sources={:08X?} operands={:08X?} combiners={:08X?}",
                    &sample[..6], &sample[6..12], &sample[12..18]
                );
            }
            if !timing.smoothed.is_empty() {
                let mut smoothed: Vec<_> = timing.smoothed.drain().collect();
                smoothed.sort_unstable();
                let mut reads: Vec<_> = timing.reads.drain().collect();
                reads.sort_unstable_by_key(|&(_, draws)| std::cmp::Reverse(draws));
                log::info!(
                    target: "zakuro_gpu::times",
                    "model draws: {}; buffers read: {}",
                    smoothed.iter().map(|((addr, width, height, why), draws)| format!("0x{addr:08X} {width}x{height} {why} {draws}")).collect::<Vec<_>>().join(", "),
                    reads.iter().take(16).map(|((from, into, flat), draws)| format!("0x{from:08X} into 0x{into:08X}{} {draws}", if *flat { " flat" } else { "" })).collect::<Vec<_>>().join(", ")
                );
            }
            log::info!(target: "zakuro_gpu::times", "GPU draw time by target over {TIMED_BATCHES} batches: {}", top.join("; "));
            timing.totals = [0.0; WORK_NAMES.len()];
            timing.batches = 0;
            timing.barriers = 0;
            timing.renderings = 0;
            timing.draws = 0;
            timing.counts = [0; 4];
        }
        Ok(())
    }

    /// makes everything recorded so far visible to everything after it, unless nothing got recorded since last time
    fn barrier(&mut self) {
        if !std::mem::take(&mut self.unfenced) {
            return;
        }
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        self.barriers += 1;
        // what it takes gets timed on its own, then the work b4 goes on
        let work = self.timing.as_ref().map(|timing| timing.current);
        self.mark(Work::Barrier, false);
        // safe bc recording is on whenever this gets called
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&barrier)) };
        if let Some(work) = work {
            self.mark(work, false);
        }
    }

    /// ends the rendering and draws what waits to go into twins, b4 anything else reads or writes them
    fn end_rendering(&mut self) {
        let deferred = self.timing.as_mut().and_then(|timing| timing.deferred.take());
        if self.rendering.take().is_some() {
            // safe bc rendering was begun in this command buffer
            unsafe { self.device.cmd_end_rendering(self.commands) };
        }
        if !self.twin_draws.is_empty() {
            self.draw_twins();
        }
        if let Some(work) = deferred {
            self.mark(work, false);
        }
    }

    /// records the draws waiting to go into twins, each run of them into the same buffers in a rendering of its own
    /// what they read was made b4 the rendering they follow, behind its barrier, and nothing else wrote the twins since
    fn draw_twins(&mut self) {
        self.mark(Work::TwinDraw, false);
        let draws = std::mem::take(&mut self.twin_draws);
        self.twin_reads.clear();
        let mut into = None;
        for recorded in &draws {
            let buffers = (recorded.color, recorded.depth, recorded.samples);
            if into != Some(buffers) {
                if into.take().is_some() {
                    // safe bc it's begun below in this command buffer
                    unsafe { self.device.cmd_end_rendering(self.commands) };
                    self.unfenced = true;
                    self.barrier();
                }
                if self.surfaces[recorded.color].twin.is_none() {
                    continue;
                }
                if let Some(depth_idx) = recorded.depth {
                    if self.surfaces[depth_idx].twin.is_none() {
                        continue;
                    }
                }
                self.begin_rendering_into(recorded.color, recorded.depth, true, self.scale, recorded.samples);
                TWIN_RENDERINGS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                into = Some(buffers);
            }
            TWIN_RENDERINGS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.record(recorded);
        }
        if into.is_some() {
            // safe bc it's begun above in this command buffer
            unsafe { self.device.cmd_end_rendering(self.commands) };
        }
        self.unfenced = true;
        self.twin_draws = draws;
        self.twin_draws.clear();
    }

    /// room for size bytes in the ring, where it starts
    fn stage(&mut self, size: u64, align: u64) -> Result<u64, String> {
        let offset = self.used.next_multiple_of(align);
        if offset + size > self.ring.size {
            return Err(format!("a draw needs {size} more bytes than a batch has"));
        }
        self.used = offset + size;
        Ok(offset)
    }

    /// where the batch holds a block's words,
    /// staged here unless they're the words of the last block of its kind (draws in a row mostly share those,
    /// the GPU reads them again)
    /// the ring is memory the CPU writes past its caches, slower than gathering the words and comparing them,
    /// and it likes a run of whole lines best, so the words go in at once
    fn stage_block(&mut self, block: &mut Block, size: u64, align: u64) -> Result<u64, String> {
        debug_assert_eq!(block.words.len() as u64 * 4, size);
        if let Some(at) = block.staged() {
            return Ok(at);
        }
        let offset = self.stage(size, align)?;
        for (out, word) in self.ring(offset, size).as_chunks_mut::<4>().0.iter_mut().zip(&block.words) {
            *out = word.to_le_bytes();
        }
        block.staged_at(offset);
        Ok(offset)
    }

    fn ring(&mut self, offset: u64, size: u64) -> &mut [u8] {
        // safe bc the ring is mapped for its whole size and stage kept the range inside it,
        // the GPU isn't reading it while this batch is being recorded
        unsafe { std::slice::from_raw_parts_mut(self.ring.mapped.add(offset as usize), size as usize) }
    }

    /// the surface for a guest buffer, matching guest memory
    fn surface<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        size: (u32, u32),
        kind: Kind,
        tiled: bool,
    ) -> Result<usize, String> {
        self.surface_rows(memory, addr, size, kind, tiled, None, false, false, false)
    }

    /// ensures a color surface's image (and twin if requested) was created with STORAGE usage so compute shaders can write to it,
    /// what it held copied into the one made in its place
    fn ensure_storage(&mut self, index: usize, twin: bool) -> Result<(), String> {
        let needs = match twin {
            false => !self.surfaces[index].image.storage,
            true => self.surfaces[index].twin.as_ref().is_some_and(|t| !t.storage),
        };
        if !needs {
            return Ok(());
        }
        self.begin()?;
        self.end_rendering();
        self.barrier();
        let (width, height, kind) = {
            let s = &self.surfaces[index];
            (s.width * s.scale_x(self.scale, self.gpu_tile_ops), s.height * self.scale, s.kind)
        };
        let (format, usage, aspect) = surface_image(kind, self.depth_format, true);
        let mut made = self.image(width, height, format, usage, aspect)?;
        let s = &mut self.surfaces[index];
        let kept = match &mut s.twin {
            Some(t) if twin => t,
            _ => &mut s.image,
        };
        transition_image(&self.device, self.commands, &mut self.barriers, kept, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        transition_image(&self.device, self.commands, &mut self.barriers, &mut made, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let old = std::mem::replace(kept, made);
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let region = [vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .extent(vk::Extent3D { width, height, depth: 1 })];
        // safe bc we're recording, outside rendering, between two images of the same size and format in transfer layouts
        unsafe {
            self.device.cmd_copy_image(
                self.commands,
                old.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                kept.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &region,
            );
        }
        self.unfenced = true;
        self.uploads = true;
        self.submit()?;
        self.wait()?;
        self.destroy_image(&old);
        self.begin()
    }

    /// clears rows of memory of a surface to one pixel, on the GPU
    fn clear_rows(&mut self, index: usize, rows: (u32, u32), pixel: &[u8]) -> Result<(), String> {
        // rows of the whole image, the rest of a halved one brought back first
        self.unhalve(index)?;
        self.begin()?;
        self.mark(Work::Clear, false);
        self.end_rendering();
        self.barrier();
        self.clear_rows_of(index, false, rows, pixel);
        // and in between, where it has a twin
        if self.surfaces[index].twinned {
            self.clear_rows_of(index, true, rows, pixel);
        }
        self.uploads = true;
        Ok(())
    }

    /// records clearing rows of a surface's image or its twin's
    fn clear_rows_of(&mut self, index: usize, twin: bool, rows: (u32, u32), pixel: &[u8]) {
        let width = self.surfaces[index].width;
        self.clear_rects_of(index, twin, &[(0, rows.0, width, rows.1 - rows.0)], pixel);
    }

    /// records clearing rectangles of a surface's image or its twin's, each a column, a row
    /// of memory, a width and a number of rows, in the surface's pixels.
    fn clear_rects_of(&mut self, index: usize, twin: bool, rects: &[(u32, u32, u32, u32)], pixel: &[u8]) {
        let twin = twin && self.surfaces[index].twinned;
        // a clear of all of it still waiting goes first, it would wipe these out later
        self.materialize_clear(index, twin);
        self.barrier();
        let (width, height, kind, sx) = {
            let surface = &self.surfaces[index];
            (surface.width, surface.height, surface.kind, surface.scale_x(self.scale, self.gpu_tile_ops))
        };
        let target_layout = match kind {
            Kind::Color(_) => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            Kind::Depth(_) => vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
        };
        let view = {
            let surface = &mut self.surfaces[index];
            let img = match &mut surface.twin {
                Some(t) if twin => t,
                _ => &mut surface.image,
            };
            transition_image(&self.device, self.commands, &mut self.barriers, img, target_layout);
            img.view
        };
        let scale = self.scale;
        self.renderings += 1;
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(view)
            .image_layout(target_layout)
            .load_op(vk::AttachmentLoadOp::LOAD)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let area = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: vk::Extent2D { width: width * sx, height: height * scale } };
        let info = vk::RenderingInfo::default().render_area(area).layer_count(1);
        let value = PendingClear::new(kind, pixel).value();
        let (info, aspect) = match kind {
            Kind::Color(_) => (info.color_attachments(&attachment), vk::ImageAspectFlags::COLOR),
            Kind::Depth(_) => (info.depth_attachment(&attachment[0]).stencil_attachment(&attachment[0]), vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL),
        };
        let clear = vk::ClearAttachment::default().aspect_mask(aspect).color_attachment(0).clear_value(value);
        // rows of memory run down from the window's top, which is the image's last row
        let rect: Vec<vk::ClearRect> = rects
            .iter()
            .map(|&(x, row, columns, rows)| {
                vk::ClearRect::default()
                    .rect(vk::Rect2D {
                        offset: vk::Offset2D { x: (x * sx) as i32, y: ((height - row - rows) * scale) as i32 },
                        extent: vk::Extent2D { width: columns * sx, height: rows * scale },
                    })
                    .layer_count(1)
            })
            .collect();
        // the samples can start with the rows cleared, titles draw the bottom screen's picture into part of the top one's
        // buffer. a fill in two halves is one clear
        let before = self.drawn_image_ref(index, twin).samples_hold;
        self.drawn_image_mut(index, twin).samples_hold = match (rect.as_slice(), before) {
            ([cleared], SamplesHold::Clear(clear, held)) if cleared.rect.extent.width == area.extent.width && clear.same(PendingClear::new(kind, pixel)) => {
                let (a, b) = (cleared.rect, held);
                let (start, end) = (a.offset.y.min(b.offset.y), (a.offset.y + a.extent.height as i32).max(b.offset.y + b.extent.height as i32));
                let apart = (end - start) as u32 > a.extent.height + b.extent.height || b.extent.width != a.extent.width;
                let both = vk::Rect2D { offset: vk::Offset2D { x: 0, y: start }, extent: vk::Extent2D { width: area.extent.width, height: (end - start) as u32 } };
                SamplesHold::Clear(clear, if apart { a } else { both })
            }
            ([cleared], _) => SamplesHold::Clear(PendingClear::new(kind, pixel), cleared.rect),
            _ => SamplesHold::Nothing("cleared in part"),
        };
        // safe bc we're recording, outside rendering, on an image in the attachment layout, made to be rendered into, the rectangles inside it
        unsafe {
            self.unfenced = true;
            self.device.cmd_begin_rendering(self.commands, &info);
            self.device.cmd_clear_attachments(self.commands, &[clear], &rect);
            self.device.cmd_end_rendering(self.commands);
        }
    }

    /// the height of the tallest surface of a kind at an addr and width, at least height, the one a draw of that height goes into
    fn taller(&self, addr: u32, kind: Kind, width: u32, height: u32) -> u32 {
        self.surfaces
            .iter()
            .filter(|s| !s.retired && s.addr == addr && s.kind == kind && s.tiled && s.width == width)
            .map(|s| s.height)
            .fold(height, u32::max)
    }

    /// a new surface for a guest buffer, matching nothing yet.
    fn new_surface(&mut self, addr: u32, (width, height): (u32, u32), kind: Kind, tiled: bool) -> Result<usize, String> {
        MADE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        log::debug!(target: "zakuro_gpu::surfaces", "new surface 0x{addr:08X} {width}x{height} {kind:?} tiled={tiled}, {} in all", self.surfaces.len() + 1);
        // draws only go into tiled ones, a plain one is what a display transfer's compute pass writes
        let (format, usage, aspect) = surface_image(kind, self.depth_format, !tiled);
        let sx = surface_scale_x(width, tiled, self.scale, self.gpu_tile_ops);
        let image = self.image(width * sx, height * self.scale, format, usage, aspect)?;
        let native = match self.scale {
            1 => None,
            // scaled on the CPU on its way to and from memory
            _ if matches!(kind, Kind::Depth(_)) && !self.depth_blits => None,
            _ => {
                let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
                Some(self.image(width, height, format, usage, aspect)?)
            }
        };
        self.uploads = true;
        self.surfaces.push(Surface {
            pending_clear: [None; 2],
            image,
            addr,
            width,
            height,
            kind,
            tiled,
            shadow: Vec::new(),
            pixel: None,
            watch: None,
            checked: false,
            dirty: None,
            dirty_x: None,
            guarded: None,
            write_guarded: None,
            cleared: None,
            stale: None,
            capture: None,
            native,
            screen: None,
            upright: None,
            generation: 0,
            twin: None,
            twinned: false,
            half: None,
            halved: false,
            twin_generation: 0,
            twin_upright: None,
            shot: None,
            twin_shot: None,
            retired: false,
            captures_unread: 0,
            uncaptured: false,
            asked: self.batch,
            modelled: 0,
            depth_drawn: 0,
            samples_asked: 0,
            transferred: 0,
            begun: false,
        });
        Ok(self.surfaces.len() - 1)
    }

    // the buffer's own description, the rows used and whether the draw
    // replaces them, which the lookups in draw pass apart for color and depth
    #[allow(clippy::too_many_arguments)]
    fn surface_rows<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        (width, height): (u32, u32),
        kind: Kind,
        tiled: bool,
        rows: Option<(u32, u32)>,
        overwrite: bool,
        // the draw about to go into the rows replaces what they hold
        replaced: bool,
        // a draw or transfer that takes a halved surface as it is, see halve_for_draw;
        // anything else brings it back first
        keeps_half: bool,
    ) -> Result<usize, String> {
        self.surface_rows_ex(memory, addr, (width, height), kind, tiled, rows, overwrite, &[], replaced, keeps_half, false)
    }

    /// the surface for a guest buffer, matching guest memory over the rows of memory given, or all of them
    /// but for the surfaces to skip, whose rows over the same memory are left on the GPU
    #[allow(clippy::too_many_arguments)]
    fn surface_rows_ex<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        (width, height): (u32, u32),
        kind: Kind,
        tiled: bool,
        rows: Option<(u32, u32)>,
        overwrite: bool,
        skip_others: &[usize],
        // the draw about to go into the rows replaces what they hold
        replaced: bool,
        // a draw or transfer that takes a halved surface as it is, see halve_for_draw;
        // anything else brings it back first
        keeps_half: bool,
        // a draw goes into the rows. anything else reads them, or writes a part of them, and
        // needs what the others drew there
        drawn_into: bool,
    ) -> Result<usize, String> {
        let index = match self
            .surfaces
            .iter()
            .position(|s| !s.retired && s.addr == addr && s.width == width && s.height == height && s.kind == kind && s.tiled == tiled)
        {
            Some(index) => index,
            None => self.new_surface(addr, (width, height), kind, tiled)?,
        };
        if !keeps_half {
            self.unhalve(index)?;
        }
        if self.surfaces[index].checked {
            return Ok(index);
        }
        // what another surface over the same memory drew has to reach guest memory b4 this one reads it, where this one is used
        let size = self.surfaces[index].size();
        let row = self.surfaces[index].row_bytes();
        let (from, to) = rows.map_or((addr, size), |(start, end)| (addr + start * row, (end - start) * row));
        let mut others: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| i != index && !skip_others.contains(&i) && self.surfaces[i].dirty_overlaps(from, to))
            .collect();
        if overwrite || (self.overwrite_discard && tiled && drawn_into) {
            let span_end = from as u64 + to as u64;
            let mut deferred_fail = Vec::new();
            for i in others {
                // what the GPU can move over is kept, see copy_retiled_tiles
                let moves = !overwrite && self.surface_reuse && self.retile_plan(i, index).is_some();
                let s = &mut self.surfaces[i];
                let incompatible_vram = s.tiled
                    && (s.width != width || std::mem::discriminant(&s.kind) != std::mem::discriminant(&kind));
                if !overwrite && (!incompatible_vram || moves) {
                    deferred_fail.push(i);
                    continue;
                }
                if (s.addr >= from && s.addr as u64 + s.size() as u64 <= span_end)
                    || (self.gpu_tile_ops && incompatible_vram && s.addr == addr)
                {
                    s.untwin();
                    s.forget_superseded();
                } else if !s.supersede(from, to) {
                    deferred_fail.push(i);
                }
            }
            others = deferred_fail;
        }
        if matches!(kind, Kind::Depth(_)) && self.dead_colors.contains(&addr) {
            // the title clears this depth buffer over a color buffer it has shown already
            others.retain(|&i| !(matches!(self.surfaces[i].kind, Kind::Color(_)) && self.surfaces[i].supersede(from, to)));
        }
        if replaced && self.surface_reuse {
            // the draw about to go into these rows replaces what they hold,
            // so what the others drew there is gone as a fill would leave
            // it, and needs no trip through memory, which waits for the GPU.
            // Echoes draws its scene into buffers twice as wide as the
            // screens and copies it down over the same memory every frame
            others.retain(|&i| !self.surfaces[i].supersede(from, to));
            if rows.is_some_and(|(start, end)| start == 0 && end == self.surfaces[index].height) {
                // and what this one drew before, and what memory has newer
                // than it, the padding columns keeping whichever the image
                // holds
                let surface = &mut self.surfaces[index];
                surface.dirty = None;
                surface.dirty_x = None;
                surface.stale = None;
                surface.guarded = None;
                surface.write_guarded = None;
                surface.cleared = None;
            }
        }
        // the others whose tiles go into this one after memory is taken again, see retile_plan
        let mut retiled: Vec<usize> = Vec::new();
        if !others.is_empty() {
            // their rows come into this one's whole image, from theirs
            for &surface in others.iter().chain([&index]) {
                self.unhalve(surface)?;
            }
            self.begin()?;
            others.retain(|&other| {
                if self.surfaces[other].width == self.surfaces[index].width {
                    return !((self.surface_reuse || self.gpu_tile_ops) && self.copy_held_rows(other, index));
                }
                // at another width its tiles go in after this one's memory is taken, which one
                // about to be overwritten skips: what is left there comes down instead
                if !overwrite && self.surface_reuse && self.retile_plan(other, index).is_some() {
                    retiled.push(other);
                    return false;
                }
                true
            });
            let s = &mut self.surfaces[index];
            if self.gpu_tile_ops
                && !self.twins
                && !overwrite
                && others.is_empty()
                && retiled.is_empty()
                && s.dirty == Some((0, s.height))
                && s.stale.is_none()
            {
                // every row of it is the GPU's now, memory has nothing it needs
                if matches!(kind, Kind::Depth(_)) {
                    s.guard(memory);
                }
                s.guard_writes(memory);
                s.checked = true;
                return Ok(index);
            }
        }
        if !others.is_empty() {
            self.log_write_back(format_args!("{}x{} {kind:?} at 0x{addr:08X} rows {rows:?}", width, height), &others);
            let t = std::time::Instant::now();
            let done = self.write_back(memory, others);
            note_caller(Caller::Rows, t);
            done?;
            self.begin()?;
        }
        if overwrite {
            let s = &mut self.surfaces[index];
            s.untwin();
            s.shadow.clear();
            s.pixel = None;
            s.watch = None;
            s.cleared = None;
            s.stale = None;
            s.checked = true;
            return Ok(index);
        }
        // into the last lookup's buffer, allocating a surface's worth of bytes for each costs more than reading them
        // compared in place where memory is in one piece, most lookups find nothing changed
        let mut bytes = std::mem::take(&mut self.scratch);
        let whole = 0..size as usize;
        // bytes a fill wrote can hold what the shadow does and still be newer than the image
        let stale = self.surfaces[index].stale.is_some();
        // and none at all where nothing wrote over them since memory last held what the shadow does, a frame's buffers are MBs
        let unchanged = !stale && self.surfaces[index].watch.is_some_and(|watch| memory.unchanged(addr, size, watch));
        let same = unchanged
            || (!stale && memory.slice(addr, size as usize).is_some_and(|now| self.surfaces[index].shadows(whole.clone(), now)));
        if !same {
            bytes.resize(size as usize, 0);
            memory.read(addr, &mut bytes);
        }
        if !same && (stale || !self.surfaces[index].shadows(whole, &bytes)) {
            let mut retaken = false;
            if self.surfaces[index].drawn_is_superseded() {
                // a fill wrote over all that the GPU drew, memory has the newest, and the
                // GPU has nothing to wait for to bring it down
                self.surfaces[index].forget_superseded();
            } else if self.surfaces[index].dirty.is_some() {
                retaken = self.retake_undrawn_rows(index, &bytes)?;
                if !retaken {
                    // memory changed beside rows the GPU drew and it lacks, which
                    // an upload alone would lose. they come down first, along
                    // with what changed
                    self.log_write_back(format_args!("memory changed under 0x{addr:08X}, which"), &[index]);
                    let t = std::time::Instant::now();
                    let done = self.write_back(memory, vec![index]);
                    note_caller(Caller::Rows, t);
                    done?;
                    self.begin()?;
                    memory.read(addr, &mut bytes);
                }
            }
            if !retaken {
                // memory's bytes replace the whole buffer, its half-scale picture too
                self.surfaces[index].halved = false;
                self.upload(index, &bytes)?;
            }
            self.surfaces[index].keep(&bytes);
        }
        for other in retiled {
            if self.copy_retiled_tiles(other, index) {
                continue;
            }
            // the plan did not hold once memory was taken again: it comes down the old way
            self.log_write_back(format_args!("retile into 0x{addr:08X} fell back, which"), &[other]);
            self.write_back(memory, vec![other])?;
            self.begin()?;
            bytes.resize(size as usize, 0);
            memory.read(addr, &mut bytes);
            self.surfaces[index].halved = false;
            self.upload(index, &bytes)?;
            self.surfaces[index].keep(&bytes);
        }
        self.scratch = bytes;
        if !unchanged {
            // memory holds what the shadow does now, till something writes over it
            self.surfaces[index].watch = memory.watch(addr, size);
        }
        self.surfaces[index].checked = true;
        Ok(index)
    }

    /// a depth buffer the GPU drew rows of, whose memory changed only over rows it did not draw
    /// (another buffer over the same memory wrote them), takes those rows from memory and keeps
    /// what it drew where it is, instead of coming down whole and going back up. false when it
    /// has to be done the old way. Smash 3DS cuts from the match to the winner with a color buffer
    /// over the start of the depth buffer, redrawn every frame.
    fn retake_undrawn_rows(&mut self, index: usize, bytes: &[u8]) -> Result<bool, String> {
        let s = &self.surfaces[index];
        let (Some((from, to)), Kind::Depth(_)) = (s.dirty, s.kind) else { return Ok(false) };
        // an image at the console's resolution is taken whole (see upload_rows), the others hold
        // bytes the shadow does not, or are not where the rows are
        if !self.surface_reuse || s.native.is_some() || s.halved || s.twinned || !s.tiled || s.stale.is_some() {
            return Ok(false);
        }
        let row = s.row_bytes() as usize;
        let drawn = from as usize * row..to as usize * row;
        if !s.shadows(drawn.clone(), &bytes[drawn]) {
            return Ok(false);
        }
        let height = s.height;
        for rows in [(0, from), (to, height)].into_iter().filter(|(start, end)| start < end) {
            self.upload_rows(index, bytes, rows)?;
        }
        // memory is the image's again over the rows it took, which a fill cleared or another buffer drew
        self.surfaces[index].cleared = None;
        Ok(true)
    }

    /// the GPU drew rows of a surface that other surfaces over the same memory hold older,
    /// the next use of one looks at memory again after what this one drew gets written back
    /// the other buffer of the same draw is left alone, titles pack color and depth next to each other
    fn overdrawn(&mut self, index: usize, (start, end): (u32, u32), pair: Option<usize>) {
        let s = &self.surfaces[index];
        let row = s.row_bytes();
        // whole rows of tiles, since a draw changes tiled memory
        let (start, end) = (start / 8 * 8, end.div_ceil(8).saturating_mul(8).min(s.height));
        let (addr, len) = (s.addr + start * row, end.saturating_sub(start) * row);
        for i in 0..self.surfaces.len() {
            if i != index && Some(i) != pair && self.surfaces[i].overlaps(addr, len) {
                self.surfaces[i].checked = false;
            }
        }
    }

    /// starts the next emulated refresh's texture upload budget.
    pub(crate) fn refresh_done(&mut self) {
        self.replacing = (std::time::Duration::ZERO, 0);
    }

    /// do draws go into twins
    pub(crate) fn twins(&self) -> bool {
        self.twins
    }

    /// the buffers drawn at half the scale across from now on, see squeezed. set before the
    /// title draws into them, a buffer drawn already keeps what it holds as it was drawn.
    pub(crate) fn set_squeezed(&mut self, buffers: Vec<(u32, u32)>) {
        self.squeezed = buffers;
    }

    /// whether a surface is drawn at half the scale across, see squeezed. one whose image is made
    /// half as wide already (scale_x) is not halved again.
    fn squeezed(&self, index: usize) -> bool {
        let s = &self.surfaces[index];
        self.scale > 1 && s.scale_x(self.scale, self.gpu_tile_ops) == self.scale && self.squeezed.contains(&(s.addr, s.width))
    }

    /// the columns of a surface's scaled image its pixels take, all of them but where it is
    /// squeezed, the left half.
    fn columns(&self, index: usize) -> u32 {
        let s = &self.surfaces[index];
        let columns = s.width * s.scale_x(self.scale, self.gpu_tile_ops);
        if self.squeezed(index) { columns / 2 } else { columns }
    }

    /// draws in between pictures into twins of the surfaces from now on, for frame interpolation, or stops, the twins no longer different
    pub(crate) fn set_twins(&mut self, twins: bool) {
        // fills waiting on the surfaces keep waiting
        if !twins {
            // what waits for them goes first, it may draw into them
            if self.recording {
                self.end_rendering();
            }
            self.twin_draws.clear();
            self.twin_reads.clear();
            for surface in &mut self.surfaces {
                surface.untwin();
                // a twin no longer different is made again from the surface (make_twin)
                surface.pending_clear[1] = None;
            }
        }
        self.twins = twins;
    }

    /// is a texture rows of a surface w/ a twin
    fn reads_twin(&self, texture: &DrawnTexture) -> bool {
        self.texture_source(texture).is_some_and(|(index, _)| self.surfaces[index].twinned)
    }

    /// whether a draw goes into the half-scale images of its buffers, the bottom screen drawn
    /// at half the scale (see bottom_scale). lib.rs tells a draw into the buffer the bottom
    /// screen is transferred from (bottom_draw), and such a draw goes there once a clear waits
    /// on its buffers, the half images starting from the clear with nothing to convert. any
    /// other draw into them brings them back first. twins and squeezed buffers stay whole.
    fn halve_for_draw(&mut self, color: usize, depth: Option<usize>) -> Result<bool, String> {
        let starts = |s: &Surface| s.halved || s.pending_clear[0].is_some();
        let halves = self.bottom_draw
            && self.half_scale().is_some()
            && !self.twins
            && !self.squeezed(color)
            // a half image is half the scale both ways, one made half as wide already stays whole
            && self.surfaces[color].scale_x(self.scale, self.gpu_tile_ops) == self.scale
            && starts(&self.surfaces[color])
            // brought back by a blit, which a depth format may not take
            && depth.is_none_or(|depth| self.depth_blits && starts(&self.surfaces[depth]));
        for index in std::iter::once(color).chain(depth) {
            if halves {
                self.halve(index)?;
            } else {
                self.unhalve(index)?;
            }
        }
        Ok(halves)
    }

    /// the scale a surface's picture is at, half the whole one while halved.
    fn surface_scale(&self, index: usize) -> u32 {
        if self.surfaces[index].halved { self.scale / 2 } else { self.scale }
    }

    /// puts a surface in its half-scale image, which the clear waiting on it goes to, as
    /// the draw's LOAD_OP_CLEAR or materialize_clear.
    fn halve(&mut self, index: usize) -> Result<(), String> {
        if self.surfaces[index].halved {
            return Ok(());
        }
        self.make_half(index)?;
        if self.surfaces[index].pending_clear[0].is_none() {
            return Err(format!("the buffer at 0x{:08X} halved with no clear waiting on it", self.surfaces[index].addr));
        }
        // a pass already into its whole image ends, the next draw going into the half one
        if self.rendering.is_some_and(|(color, depth)| color == index || depth == Some(index)) {
            self.end_rendering();
        }
        self.surfaces[index].halved = true;
        Ok(())
    }

    /// gives a surface its half-scale image, once, one a display transfer writes (never tiled) with STORAGE usage.
    fn make_half(&mut self, index: usize) -> Result<(), String> {
        if self.surfaces[index].half.is_some() {
            return Ok(());
        }
        let scale = self.scale / 2;
        let s = &self.surfaces[index];
        let (format, usage, aspect) = surface_image(s.kind, self.depth_format, !s.tiled);
        let (width, height) = (s.width * scale, s.height * scale);
        let image = self.image(width, height, format, usage, aspect)?;
        self.surfaces[index].half = Some(image);
        Ok(())
    }

    /// brings a halved surface back into its image, blown up from the half one, before
    /// anything but a bottom-screen draw or a display transfer uses it.
    fn unhalve(&mut self, index: usize) -> Result<(), String> {
        if !self.surfaces[index].halved {
            return Ok(());
        }
        // nothing drawn yet over the clear, which waits on the whole image just as well
        if self.surfaces[index].pending_clear[0].is_some() {
            self.surfaces[index].halved = false;
            return Ok(());
        }
        self.begin()?;
        self.end_rendering();
        self.barrier();
        let (kind, width, height) = {
            let s = &self.surfaces[index];
            (s.kind, s.width * self.scale, s.height * self.scale)
        };
        let (from, to) = {
            let s = &mut self.surfaces[index];
            let half = s.half.as_mut().expect("a halved surface's half image");
            transition_image(&self.device, self.commands, &mut self.barriers, half, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            transition_image(&self.device, self.commands, &mut self.barriers, &mut s.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            (half.image, s.image.image)
        };
        self.record_blit(kind, (from, (width / 2, height / 2)), (to, (width, height)));
        self.surfaces[index].halved = false;
        self.uploads = true;
        Ok(())
    }

    /// gives a surface a twin holding what the surface does, b4 a draw in between goes into it
    fn make_twin(&mut self, index: usize) -> Result<(), String> {
        if self.surfaces[index].twinned {
            return Ok(());
        }
        self.begin()?;
        self.end_rendering();
        let (width, height, kind, storage) = {
            let s = &self.surfaces[index];
            (s.width * s.scale_x(self.scale, self.gpu_tile_ops), s.height * self.scale, s.kind, s.image.storage)
        };
        if self.surfaces[index].twin.is_none() {
            MADE[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (format, usage, aspect) = surface_image(kind, self.depth_format, storage);
            let image = self.image(width, height, format, usage, aspect)?;
            self.surfaces[index].twin = Some(image);
        }
        self.materialize_clear(index, true);
        if let Some(clear) = self.surfaces[index].pending_clear[0] {
            let s = &mut self.surfaces[index];
            s.pending_clear[1] = Some(clear);
            s.twinned = true;
            s.twin_changed();
            return Ok(());
        }
        self.mark(Work::TwinCopy, false);
        self.barrier();
        {
            let s = &mut self.surfaces[index];
            transition_image(&self.device, self.commands, &mut self.barriers, &mut s.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            if let Some(twin) = &mut s.twin {
                transition_image(&self.device, self.commands, &mut self.barriers, twin, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            }
        }
        let s = &self.surfaces[index];
        let Some(twin) = &s.twin else { unreachable!("made above") };
        let aspect = match kind {
            Kind::Color(_) => vk::ImageAspectFlags::COLOR,
            Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let region = [vk::ImageCopy::default()
            .src_subresource(layers)
            .dst_subresource(layers)
            .extent(vk::Extent3D { width, height, depth: 1 })];
        // safe bc we're recording, outside rendering,
        // between two images of the same size and format in transfer layouts
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image(
                self.commands,
                s.image.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                twin.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &region,
            );
        }
        self.uploads = true;
        let s = &mut self.surfaces[index];
        s.twinned = true;
        s.twin_changed();
        Ok(())
    }

    /// copies a guest buffer's bytes into its surface
    fn upload(&mut self, index: usize, bytes: &[u8]) -> Result<(), String> {
        let height = self.surfaces[index].height;
        self.upload_rows(index, bytes, (0, height))
    }

    /// takes rows of a surface from memory into its image, the rows of memory from the start, which
    /// are the image's from the bottom. a depth buffer scaled on the CPU can take some rows alone,
    /// any other surface all of them.
    fn upload_rows(&mut self, index: usize, bytes: &[u8], (first, last): (u32, u32)) -> Result<(), String> {
        let whole = (first, last) == (0, self.surfaces[index].height);
        if !whole && (self.surfaces[index].native.is_some() || matches!(self.surfaces[index].kind, Kind::Color(_))) {
            return Err(format!("rows {first}..{last} of a surface that takes all of its rows at once"));
        }
        self.end_rendering();
        if whole {
            // all of it is about to be memory's, a clear still waiting has nothing left to do
            self.surfaces[index].pending_clear = [None; 2];
        } else {
            self.materialize_clear(index, false);
        }
        // what drew into or cleared the surface's image in this batch comes first, the copy can go straight into the image it draws in
        self.barrier();
        self.mark(Work::Upload, false);
        let (width, height, kind, tiled) = {
            let s = &self.surfaces[index];
            (s.width, s.height, s.kind, s.tiled)
        };
        let pixels = (width * height) as u64;
        let image = {
            let s = &mut self.surfaces[index];
            let target = s.native.as_mut().unwrap_or(&mut s.image);
            transition_image(&self.device, self.commands, &mut self.barriers, target, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            target.image
        };
        let extent = vk::Extent3D { width, height, depth: 1 };
        let region = |offset: u64, aspect: vk::ImageAspectFlags| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(extent)
        };
        match kind {
            Kind::Color(format) => {
                let offset = self.stage(pixels * 4, 16)?;
                let bpp = format.bytes_per_pixel();
                let staging = self.ring(offset, pixels * 4);
                for y in 0..height {
                    for x in 0..width {
                        let at = pixel_offset(tiled, x, y, width, bpp as u32);
                        let rgba = format.decode(&bytes[at..at + bpp]);
                        let out = (((height - 1 - y) * width + x) * 4) as usize;
                        staging[out..out + 4].copy_from_slice(&rgba);
                    }
                }
                let regions = [region(offset, vk::ImageAspectFlags::COLOR)];
                // safe bc we're recording, and the regions lie inside the ring
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_copy_buffer_to_image(self.commands, self.ring.buffer, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions)
                };
            }
            Kind::Depth(sample) => {
                let rows = last - first;
                let mut values = vec![0u32; (width * rows) as usize];
                let mut stencil = vec![0u8; (width * rows) as usize];
                for y in first..last {
                    for x in 0..width {
                        let at = morton_offset(x, y, width, sample) as usize;
                        let i = ((last - 1 - y) * width + x) as usize;
                        match sample {
                            2 => {
                                let d16 = u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u64;
                                values[i] = ((d16 * 0xFF_FFFF + 0x7FFF) / 0xFFFF) as u32;
                            }
                            3 => values[i] = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0]),
                            _ => {
                                let word = u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                                values[i] = word & 0xFF_FFFF;
                                stencil[i] = (word >> 24) as u8;
                            }
                        }
                    }
                }
                // a depth buffer w/ no image at the console's res goes straight to its scaled one,
                // scaled here like a blit up scales, thru a buffer of its own when that's more than the ring takes
                let n = if self.surfaces[index].native.is_some() { 1 } else { self.scale };
                let columns = if n > 1 { self.columns(index) } else { width };
                if n > 1 {
                    values = scale_up(&values, width, rows, columns, n);
                    stencil = scale_up(&stencil, width, rows, columns, n);
                }
                let texels = values.len() as u64;
                let in_ring = n == 1 || (texels * 5 <= RING_PICTURE && self.used + texels * 5 + 16 <= RING_FLUSH);
                let (buffer, depths, staging) = if in_ring {
                    (self.ring.buffer, self.stage(texels * 5, 16)?, None)
                } else {
                    let staging = self.buffer(texels * 5, vk::BufferUsageFlags::TRANSFER_SRC, false)?;
                    (staging.buffer, 0, Some(staging))
                };
                let stencils = depths + texels * 4;
                let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
                let out = match &staging {
                    Some(staging) => {
                        // safe bc the buffer is mapped for its whole size (texels * 5 bytes) and the GPU hasn't seen it yet
                        unsafe { std::slice::from_raw_parts_mut(staging.mapped, (texels * 5) as usize) }
                    }
                    None => self.ring(depths, texels * 5),
                };
                let (words, bytes) = out.split_at_mut((texels * 4) as usize);
                for (word, &value) in words.as_chunks_mut::<4>().0.iter_mut().zip(&values) {
                    *word = if floats { float_depth(value).to_bits() } else { value }.to_le_bytes();
                }
                bytes.copy_from_slice(&stencil);
                let extent = vk::Extent3D { width: columns, height: rows * n, depth: 1 };
                let offset = vk::Offset3D { x: 0, y: ((height - last) * n) as i32, z: 0 };
                let regions = [
                    region(depths, vk::ImageAspectFlags::DEPTH).image_extent(extent).image_offset(offset),
                    region(stencils, vk::ImageAspectFlags::STENCIL).image_extent(extent).image_offset(offset),
                ];
                // safe for the same reason, the regions lie inside the ring or the buffer made for them
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_copy_buffer_to_image(self.commands, buffer, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions)
                };
                if let Some(staging) = staging {
                    self.staged.push((self.batch, staging));
                }
            }
        }
        if self.scale > 1 {
            self.barrier();
            self.blit(index, true);
        }
        self.uploads = true;
        // what memory holds is the same in between
        self.surfaces[index].replaced();
        self.surfaces[index].untwin();
        Ok(())
    }

    /// records a blit between a scaled surface and its image at the console's res, up or down, taking the nearest pixel either way
    /// a surface w/ no such image (a depth buffer on a GPU that can't blit them) gets scaled on the CPU instead,
    /// see scale_up and scale_down_depth
    fn blit(&mut self, index: usize, up: bool) {
        self.materialize_clears();
        let big = (self.columns(index), self.surfaces[index].height * self.scale);
        let s = &mut self.surfaces[index];
        let Some(native) = s.native.as_mut() else { return };
        let (small, big) = ((native.image, (s.width, s.height)), (s.image.image, big));
        let kind = s.kind;
        let (reads, writes) = if up { (native, &mut s.image) } else { (&mut s.image, native) };
        transition_image(&self.device, self.commands, &mut self.barriers, reads, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        transition_image(&self.device, self.commands, &mut self.barriers, writes, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let (from, to) = if up { (small, big) } else { (big, small) };
        self.record_blit(kind, from, to);
    }

    /// records blitting the whole of one image of a surface's over the whole of another,
    /// nearest, each given with its size, the one read in TRANSFER_SRC_OPTIMAL and the other in TRANSFER_DST_OPTIMAL
    fn record_blit(&mut self, kind: Kind, (from, from_size): (vk::Image, (u32, u32)), (to, to_size): (vk::Image, (u32, u32))) {
        let aspect = match kind {
            Kind::Color(_) => vk::ImageAspectFlags::COLOR,
            Kind::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        let corner = |(width, height): (u32, u32)| [vk::Offset3D::default(), vk::Offset3D { x: width as i32, y: height as i32, z: 1 }];
        let region = [vk::ImageBlit::default()
            .src_subresource(layers)
            .src_offsets(corner(from_size))
            .dst_subresource(layers)
            .dst_offsets(corner(to_size))];
        // safe bc we're recording, outside rendering, between two images of the surface's format in transfer layouts
        unsafe {
            self.unfenced = true;
            self.device.cmd_blit_image(
                self.commands,
                from,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                to,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &region,
                vk::Filter::NEAREST,
            )
        };
    }

    /// the texture's image, uploaded the first time it's drawn w/, all its sizes,
    /// or a texture pack's picture in its place once it's been read,
    /// w/ the smallest of the picture's sizes to draw w/
    fn texture(&mut self, bound: &BoundTexture) -> Result<(vk::ImageView, Option<u32>), String> {
        let _timed = crate::timed(3);
        let size = (bound.width, bound.height);
        if let Some(frame) = &bound.movie {
            if let Some(view) = self.movie_image(frame) {
                return Ok((view, Some(0)));
            }
        }
        if let Some((view, smallest)) = bound.replacement.as_ref().and_then(|material| self.replacement(material, size)) {
            return Ok((view, Some(smallest)));
        }
        let key = Arc::as_ptr(&bound.texels) as *const u8 as usize;
        if let Some(texture) = self.textures.get_mut(&key) {
            texture.used = self.batch;
            return Ok((texture.image.view, None));
        }
        self.mark(Work::Upload, false);
        self.end_rendering();
        // carved from the pooled blocks when pooled uploads are on: a battle's first frame makes
        // dozens of textures, and memory of their own each cost a driver allocation
        let mut image = self.image_in(
            bound.width,
            bound.height,
            bound.levels,
            COLOR_FORMAT,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
            self.pooled_uploads,
        )?;
        let size = bound.texels.len() as u64 * 4;
        let offset = self.stage(size, 16)?;
        self.ring(offset, size).copy_from_slice(bound.texels.as_flattened());
        // the sizes one after the other, each half the last
        let regions: Vec<vk::BufferImageCopy> = (0..bound.levels)
            .scan(offset, |start, level| {
                let (width, height) = (bound.width >> level, bound.height >> level);
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(*start)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(level).layer_count(1),
                    )
                    .image_extent(vk::Extent3D { width, height, depth: 1 });
                *start += (width * height) as u64 * 4;
                Some(region)
            })
            .collect();
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // safe bc we're recording, the regions lie inside the ring and the image
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, self.ring.buffer, image.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions)
        };
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.uploads = true;
        let view = image.view;
        self.textures.insert(key, Texture { image, _texels: bound.texels.clone(), used: self.batch });
        Ok((view, None))
    }

    /// the image of an HD movie picture, uploaded the first time it is drawn,
    /// at once, as a movie frame is on screen for a frame or two, into the
    /// top-left of an image the size of the movie's canvas. none when it
    /// can't be, and the frame the title decoded is drawn.
    fn movie_image(&mut self, frame: &crate::movie::Frame) -> Option<vk::ImageView> {
        let batch = self.batch;
        if let Some(held) = self.movie_images.iter_mut().find(|held| held.id == Some(frame.id)) {
            held.used = batch;
            return Some(held.image.view);
        }
        let started = std::time::Instant::now();
        let picture = &frame.picture;
        let ((width, height), canvas) = ((picture.width, picture.height), frame.canvas);
        if canvas.0 > self.max_image_size || canvas.1 > self.max_image_size || width > canvas.0 || height > canvas.1 {
            return None;
        }
        self.mark(Work::Upload, false);
        self.end_rendering();
        // an image no batch in flight still draws, or a new one
        let free = |used: u64| batch - used > MOVIE_REUSE;
        let image = match self.movie_images.iter().position(|held| held.size == canvas && free(held.used)) {
            Some(at) => at,
            None if self.movie_images.len() < MOVIE_IMAGES => match self.movie_canvas(canvas) {
                Ok(image) => {
                    self.movie_images.push(MovieImage { id: None, image, size: canvas, used: batch });
                    self.movie_images.len() - 1
                }
                Err(error) => {
                    log::warn!("HD movies: no image for a picture, {error}");
                    return None;
                }
            },
            None => return None,
        };
        // and a staging buffer the same way
        let bytes = picture.texels.len() as u64;
        let staging = match self.movie_staging.iter().position(|(buffer, used)| buffer.size >= bytes && free(*used)) {
            Some(at) => at,
            None if self.movie_staging.len() < MOVIE_STAGING => match self.buffer(bytes, vk::BufferUsageFlags::TRANSFER_SRC, false) {
                Ok(buffer) => {
                    self.movie_staging.push((buffer, batch));
                    self.movie_staging.len() - 1
                }
                Err(error) => {
                    log::warn!("HD movies: no staging buffer for a picture, {error}");
                    return None;
                }
            },
            None => return None,
        };
        let (buffer, used) = &mut self.movie_staging[staging];
        *used = batch;
        // SAFETY: the buffer is mapped for at least the picture's size, and no
        // batch in flight reads it
        unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), buffer.mapped, picture.texels.len()) };
        let source = buffer.buffer;
        let held = &mut self.movie_images[image];
        (held.id, held.used) = (Some(frame.id), batch);
        transition_image(&self.device, self.commands, &mut self.barriers, &mut held.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let (target, view) = (held.image.image, held.image.view);
        let region = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width, height, depth: 1 })];
        // SAFETY: recording, outside rendering, the region inside the buffer
        // and the image, which no batch in flight reads
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, source, target, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region)
        };
        transition_image(&self.device, self.commands, &mut self.barriers, &mut held.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.uploads = true;
        let spent = started.elapsed();
        let (count, total, worst) = &mut self.movie_uploads;
        (*count, *total, *worst) = (*count + 1, *total + spent, (*worst).max(spent));
        if *count == 120 {
            log::info!(
                "HD movies: 120 pictures uploaded, {:.2} ms each, {:.2} ms at most, {} images, {} staging buffers",
                total.as_secs_f64() * 1000.0 / 120.0,
                worst.as_secs_f64() * 1000.0,
                self.movie_images.len(),
                self.movie_staging.len()
            );
            self.movie_uploads = Default::default();
        }
        Some(view)
    }

    /// an image for HD movie pictures, black, as only the picture's corner
    /// of it is ever written.
    fn movie_canvas(&mut self, (width, height): (u32, u32)) -> Result<Image, String> {
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let mut image = self.image_in(width, height, 1, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR, false)?;
        let range = [vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)];
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // SAFETY: recording, outside rendering, an image of ours made for transfers
        unsafe {
            self.unfenced = true;
            self.device.cmd_clear_color_image(self.commands, image.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] }, &range);
        }
        // the picture goes over the black
        self.barrier();
        Ok(image)
    }

    /// the image of a texture pack's picture for a texture of size, and the smallest of its sizes to draw w/,
    /// uploaded once it's been read, none till then, or while the pictures take most of the room they may,
    /// the texture drawing as is meanwhile
    fn replacement(&mut self, material: &Arc<Material>, size: (u32, u32)) -> Option<(vk::ImageView, u32)> {
        let (hash, batch) = (material.hash(), self.batch);
        if let Some(replaced) = self.replaced.get_mut(&hash) {
            replaced.used = batch;
            return Some((replaced.image.view, replaced.smallest(size)));
        }
        if self.crowded() || batch < self.replacing_from {
            return None;
        }
        // read meanwhile, uploaded in a batch w/ room for it
        self.waiting.entry(hash).or_insert_with(|| (material.clone(), batch)).1 = batch;
        // as fine as the GPU draws the biggest textures, 1024 texels across
        let kept = (1024 * self.scale).next_power_of_two().max(4096).min(self.max_image_size);
        let picture = material.picture(kept)?;
        let bytes = picture.texels.len() as u64;
        let (width, height) = (picture.width, picture.height);
        if width > self.max_image_size || height > self.max_image_size || bytes > self.replaced_budget {
            log::warn!("a texture pack picture, {width}x{height}, is more than the GPU takes");
            material.refuse();
            self.waiting.remove(&hash);
            return None;
        }
        let (spent, uploaded) = self.replacing;
        // copied on another thread, uploaded once that is done
        let mut copied = None;
        if let Some(copy) = self.copying.get_mut(&hash) {
            copy.used = batch;
            if !copy.done.load(Ordering::Acquire) {
                return None;
            }
            copied = self.copying.remove(&hash);
        }
        // the picture the copy was made from is the one uploaded
        let picture = copied.as_ref().map_or(picture, |copy| copy.picture.clone());
        if copied.is_none() {
            let fits = if self.upload_size_budget {
                upload_fits(spent, uploaded, bytes, self.deferred.contains(&hash))
            } else {
                replacement_fits(spent, uploaded, bytes)
            };
            if !fits {
                if self.upload_size_budget && spent < REPLACING_TIME {
                    self.deferred.insert(hash);
                }
                return None;
            }
            if self.replaced_bytes + bytes > self.replaced_budget {
                return None;
            }
            if self.threaded_picture_copy && bytes > RING_PICTURE {
                match self.start_copy(&picture) {
                    Ok((staging, done)) => {
                        self.copying.insert(hash, Copying { staging, done, picture: picture.clone(), used: batch });
                        self.replacing = (spent, uploaded + bytes);
                    }
                    Err(error) => {
                        log::warn!("a texture pack picture can't go on the GPU yet, {error}");
                        self.replacing_from = batch + REPLACING_PAUSE;
                    }
                }
                return None;
            }
        }
        self.deferred.remove(&hash);
        // a finished copy was charged when it began
        let charged = if copied.is_some() { 0 } else { bytes };
        let start = std::time::Instant::now();
        let image = self.upload_picture(&picture, copied.map(|copy| copy.staging));
        self.replacing = (spent + start.elapsed(), uploaded + charged);
        match image {
            Ok(image) => {
                // the GPU's copy is the one kept, read again if it goes
                material.release();
                self.waiting.remove(&hash);
                self.replaced_bytes += bytes;
                let replaced = Replaced { image, bytes, used: batch, width, height, levels: picture.levels.len() as u32 };
                let found = (replaced.image.view, replaced.smallest(size));
                self.replaced.insert(hash, replaced);
                Some(found)
            }
            Err(error) => {
                // memory may well come free, the picture waits till then
                log::warn!("a texture pack picture can't go on the GPU yet, {error}");
                self.replacing_from = batch + REPLACING_PAUSE;
                None
            }
        }
    }

    /// uploads a picture and its smaller sizes, thru the ring when there's room,
    /// otherwise thru a buffer of its own, since one can be bigger than the ring
    fn upload_picture(&mut self, picture: &crate::pack::Picture, copied: Option<Buffer>) -> Result<Image, String> {
        let (width, height) = (picture.width, picture.height);
        self.mark(Work::Upload, false);
        self.end_rendering();
        let size = picture.texels.len() as u64;
        let (source, start, staging) = if let Some(copied) = copied {
            // its texels are in already, from another thread
            (copied.buffer, 0, Some(copied))
        } else if size <= RING_PICTURE && self.used + size <= RING_FLUSH {
            let offset = self.stage(size, 16)?;
            self.ring(offset, size).copy_from_slice(&picture.texels);
            (self.ring.buffer, offset, None)
        } else {
            let staging = self.staging(size)?;
            // safe bc the buffer is mapped for its whole size, the picture's
            unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), staging.mapped, picture.texels.len()) };
            (staging.buffer, 0, Some(staging))
        };
        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let levels = picture.levels.len() as u32;
        let mut image = match self.image_in(width, height, levels, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR, self.pooled_uploads) {
            Ok(image) => image,
            Err(error) => {
                if let Some(staging) = staging {
                    self.keep_staging(staging);
                }
                return Err(error);
            }
        };
        let regions: Vec<vk::BufferImageCopy> = picture
            .levels
            .iter()
            .enumerate()
            .map(|(index, level)| {
                vk::BufferImageCopy::default()
                    .buffer_offset(start + level.offset as u64)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(index as u32).layer_count(1),
                    )
                    .image_extent(vk::Extent3D { width: level.width, height: level.height, depth: 1 })
            })
            .collect();
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // safe bc we're recording, the regions lie inside the buffer and the image
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_buffer_to_image(self.commands, source, image.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions)
        };
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.uploads = true;
        if let Some(staging) = staging {
            self.staged.push((self.batch, staging));
        }
        Ok(image)
    }

    /// a mapped staging buffer of size bytes, one the GPU is done with when
    /// pooled uploads are on, otherwise a new one.
    fn staging(&mut self, size: u64) -> Result<Buffer, String> {
        if !self.pooled_uploads {
            return self.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC, false);
        }
        let best = self.spare.iter().enumerate().filter(|(_, spare)| spare.size >= size).min_by_key(|(_, spare)| spare.size).map(|(i, _)| i);
        if let Some(best) = best {
            return Ok(self.spare.swap_remove(best));
        }
        // grown on demand, a bigger picture may follow
        self.buffer(size.next_power_of_two().max(8 << 20), vk::BufferUsageFlags::TRANSFER_SRC, false)
    }

    /// a staging buffer nothing reads any more goes to the spares, a few of
    /// them, otherwise it goes. ponytail: 3 of them, each as big as the
    /// biggest picture rounded up, stay held.
    fn keep_staging(&mut self, buffer: Buffer) {
        if self.pooled_uploads && buffer.size >= RING_PICTURE && self.spare.len() < 3 {
            self.spare.push(buffer);
        } else {
            self.destroy_buffer(&buffer);
        }
    }

    /// starts copying a picture's texels into staging memory on another
    /// thread, and the flag that is set once it is done.
    /// ponytail: one task per picture on rayon's pool, and the picture is
    /// uploaded when it is next asked for, a frame or more later.
    fn start_copy(&mut self, picture: &Arc<crate::pack::Picture>) -> Result<(Buffer, Arc<std::sync::atomic::AtomicBool>), String> {
        let staging = self.staging(picture.texels.len() as u64)?;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (picture, flag, to) = (picture.clone(), done.clone(), staging.mapped as usize);
        // SAFETY: the buffer is mapped for at least the picture's size, and
        // is no one else's until the flag is set, the Drop waits for it
        rayon::spawn(move || {
            unsafe { std::ptr::copy_nonoverlapping(picture.texels.as_ptr(), to as *mut u8, picture.texels.len()) };
            flag.store(true, Ordering::Release);
        });
        Ok((staging, done))
    }

    fn destroy_buffer(&self, buffer: &Buffer) {
        // safe bc it's only called once the GPU is done w/ the buffer
        unsafe {
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
        }
    }

    /// a sampler for a unit
    fn sampler(&mut self, filtering: Filtering) -> Result<vk::Sampler, String> {
        if let Some(&sampler) = self.samplers.get(&filtering) {
            return Ok(sampler);
        }
        // the border is the shader's to draw, past the edge it clamps
        let mode = |wrap: Wrap| match wrap {
            Wrap::Repeat => vk::SamplerAddressMode::REPEAT,
            Wrap::MirroredRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
            _ => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        };
        let filter = |linear: bool| if linear { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let between = if filtering.between { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST };
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter(filtering.magnify))
            .min_filter(filter(filtering.minify))
            .mipmap_mode(between)
            .mip_lod_bias((filtering.bias as f32 / 256.0).clamp(-self.max_bias, self.max_bias))
            .address_mode_u(mode(filtering.s))
            .address_mode_v(mode(filtering.t))
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(filtering.levels.0 as f32)
            .max_lod(filtering.levels.1 as f32);
        // safe bc it's plain object creation on our device
        let sampler = unsafe { self.device.create_sampler(&info, None) }.map_err(vk_error("create a sampler"))?;
        self.samplers.insert(filtering, sampler);
        Ok(sampler)
    }

    /// where the batch holds the current lighting tables (the ones a draw reads), the rest of what's staged for it lacks them
    fn tables(&mut self, tables: &Tables, procedural: &proctex::Tables, fog: &fog::Table, read: Read) -> Result<u64, String> {
        let generation = (tables.generation(), procedural.generation(), fog.generation(), read);
        if let Some((staged, offset)) = self.tables {
            if staged == generation {
                return Ok(offset);
            }
        }
        // titles switch between a few sets of lighting tables, sending a set again each time it comes back
        // a set the batch already copied gets found by the hashes of its tables, each taken again only once its table changed
        // copying is what costs, the ring is memory the CPU writes past its caches
        let (id, hashes) = &mut self.light_hashes;
        let other = *id != tables.id();
        *id = tables.id();
        for ((taken, hash), (&changed, table)) in hashes.iter_mut().zip(tables.changed().iter().zip(tables.entries())) {
            if other || *taken != changed {
                *taken = changed;
                *hash = table_hash(table);
            }
        }
        let mut light = [0; lighting::TABLES];
        for (number, (out, &(_, hash))) in light.iter_mut().zip(hashes.iter()).enumerate() {
            if read.light & (1 << number) != 0 {
                *out = hash;
            }
        }
        let key = TablesKey {
            light,
            procedural: if read.procedural { procedural.generation() } else { 0 },
            fog: if read.fog { fog.generation() } else { 0 },
            read,
        };
        if let Some(&(_, offset)) = self.copied_tables.iter().find(|(copied, _)| *copied == key) {
            self.tables = Some((generation, offset));
            return Ok(offset);
        }
        let offset = self.stage(TABLES_SIZE, self.storage_alignment)?;
        let staging = self.ring(offset, TABLES_SIZE);
        let (colors, steps) = procedural.colors();
        // each lighting table, then the others, in the places the shader reads them from,
        // only copying the ones the draw reads (a draw reads a few of the 24)
        // a plain loop over each goes as fast as copying, a chain of flattened iterators took a quarter of a frame
        let lights = tables.entries().iter().enumerate().map(|(number, table)| (table.as_flattened(), read.light & (1 << number) != 0));
        let parts = [
            (procedural.maps().as_flattened().as_flattened(), read.procedural),
            (colors.as_flattened(), read.procedural),
            (steps.as_flattened(), read.procedural),
            (fog.entries().as_flattened(), read.fog),
        ];
        let mut out = staging.as_chunks_mut::<4>().0;
        for (part, wanted) in lights.chain(parts) {
            let (here, rest) = out.split_at_mut(part.len());
            if wanted {
                for (bytes, value) in here.iter_mut().zip(part) {
                    *bytes = value.to_le_bytes();
                }
            }
            out = rest;
        }
        self.copied_tables.push((key, offset));
        self.tables = Some((generation, offset));
        Ok(offset)
    }

    fn pipeline(&mut self, key: PipelineKey) -> Result<vk::Pipeline, String> {
        if let Some(&pipeline) = self.pipelines.get(&key) {
            return Ok(pipeline);
        }
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
        let pipeline = compile_pipeline(
            &self.device,
            self.pipeline_cache,
            self.layout,
            modules,
            &key,
            vk::PipelineCreateFlags::empty(),
            self.dynamic,
            self.depth_format,
        )?;
        log::debug!(
            target: "zakuro_gpu::pipelines",
            "compiled pipeline {} on the draw in {:.1} ms",
            self.pipelines.len() + 1,
            started.elapsed().as_secs_f64() * 1000.0
        );
        self.compiler.compiled_on_draw(key);
        self.keep(key, pipeline);
        Ok(pipeline)
    }

    /// the pipeline for a key when the disk cache has it, made w/o compiling anything
    fn cached(&mut self, key: PipelineKey) -> Option<vk::Pipeline> {
        let modules = [self.vertex_module(key.vertex), fragment_module(self.fragment_modules(), &key)];
        let started = std::time::Instant::now();
        let flags = vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED;
        let pipeline = match compile_pipeline(&self.device, self.pipeline_cache, self.layout, modules, &key, flags, self.dynamic, self.depth_format) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                // expected on a cache miss (VK_PIPELINE_COMPILE_REQUIRED); some drivers log it as a failure
                log::debug!(target: "zakuro_gpu::pipelines", "pipeline {} not in the cache ({error}), compiling it", self.pipelines.len() + 1);
                return None;
            }
        };
        log::debug!(
            target: "zakuro_gpu::pipelines",
            "took pipeline {} from the cache in {:.1} ms",
            self.pipelines.len() + 1,
            started.elapsed().as_secs_f64() * 1000.0
        );
        self.keep(key, pipeline);
        Some(pipeline)
    }

    /// a pipeline made, noting the translated module it is made with.
    fn keep(&mut self, key: PipelineKey, pipeline: vk::Pipeline) {
        self.note_built(key);
        self.pipelines.insert(key, pipeline);
    }

    /// says when the driver first takes a pipeline of a translated module.
    fn note_built(&mut self, key: PipelineKey) {
        if let VertexStage::Translated(module) = key.vertex {
            if self.built.insert(module) {
                log::debug!(target: "zakuro_gpu::programs", "the first pipeline of translated module {} is made", self.built.len());
            }
        }
    }

    /// the pipeline a draw goes thru
    /// till the one made for its key is ready the compiler makes it,
    /// and the draw goes thru one that draws the same,
    /// the interpreter's w/ the same fragment stages when there's one, otherwise the generic fragment shader's,
    /// made right away once per blend function and such
    /// a program still being translated doesn't get its interpreted pipeline asked for, it wouldn't be used for long
    fn pipeline_for(&mut self, key: PipelineKey, translating: bool) -> Result<vk::Pipeline, String> {
        let (pipeline, path) = self.pipeline_path(key, translating)?;
        if key.vertex != VertexStage::Placed {
            SHADE_PATHS[path].fetch_add(1, Ordering::Relaxed);
        }
        Ok(pipeline)
    }

    /// pipeline_for's pipeline and which it was, see SHADE_PATHS.
    fn pipeline_path(&mut self, key: PipelineKey, translating: bool) -> Result<(vk::Pipeline, usize), String> {
        let own = match key.vertex { VertexStage::Translated(_) => 0, _ => 1 };
        let vertex = match key.vertex {
            VertexStage::Placed => VertexStage::Placed,
            _ => VertexStage::Interpreted,
        };
        let generic = PipelineKey { vertex, fragment: generic(&key.fragment), ..key };
        if self.generic {
            return Ok((self.pipeline(generic)?, 3));
        }
        let made = self.made_pipeline(key, translating);
        // meanwhile, or for good when the driver turned it down, the CPU
        // shades the draw. the interpreter's pipeline, the one other way, is
        // turned down by Qualcomm's driver on an Adreno 740 but taken on an
        // Adreno 722, by Turnip too, where it runs so long the GPU hangs. it
        // stands in only where the translation's own was waited for and
        // turned down.
        if let VertexStage::Translated(_) = key.vertex {
            // the CPU goes on shading every translated program's draws
            // while a pipeline of any of them is being made, those whose
            // own is ready too, and until the batch one came in during is
            // over. a model is drawn in passes, each with a pipeline and
            // some with another program, and a pass the GPU shades lands a
            // rounding apart in depth from one the CPU shades, which
            // speckles the model where a later pass tests against an
            // earlier one's depth. so all of them change over together,
            // between two batches
            let settling = self.compiler.compiling > 0 || self.settled == self.batch;
            if !self.waits && (made.is_none() || settling) {
                return Err(NOT_MADE_YET.to_owned());
            }
        }
        if let Some(pipeline) = made {
            return Ok((pipeline, own));
        }
        if let VertexStage::Translated(_) = key.vertex {
            let interpreted = PipelineKey { vertex: VertexStage::Interpreted, ..key };
            return Ok((self.pipeline(interpreted)?, 2));
        }
        Ok((self.pipeline(generic)?, 3))
    }

    /// the pipeline made for a key, if it is: the first time the key is
    /// seen it is taken from the cache on disk, or the compiler starts on it.
    fn made_pipeline(&mut self, key: PipelineKey, translating: bool) -> Option<vk::Pipeline> {
        if let Some((last, pipeline)) = self.last_pipeline {
            if last == key {
                return Some(pipeline);
            }
        }
        if let Some(&pipeline) = self.pipelines.get(&key) {
            self.last_pipeline = Some((key, pipeline));
            return Some(pipeline);
        }
        if !translating && self.compiler.asked.insert(key) {
            self.compiler.record(key);
            if let Some(pipeline) = self.cached(key) {
                return Some(pipeline);
            }
            // made right here when waiting for it
            self.hand(Job::Compile(key, self.vertex_module(key.vertex)));
            return self.pipelines.get(&key).copied();
        }
        None
    }

    /// raster.frag leaving depth to the rasterizer, and working it out
    fn fragment_modules(&self) -> [vk::ShaderModule; 2] {
        [self.fragment_shader, self.depth_fragment_shader]
    }

    /// the module a vertex stage runs
    fn vertex_module(&self, vertex: VertexStage) -> vk::ShaderModule {
        match vertex {
            VertexStage::Placed => self.vertex_shader,
            VertexStage::Interpreted => self.shade_shader,
            VertexStage::Translated(module) => module,
        }
    }

    /// a memory fill wrote bytes at addr, a pattern of up to four bytes over and over
    /// a surface it covered w/ one value gets cleared to it on the GPU too, instead of uploaded again the next time it's drawn into
    pub(crate) fn filled(&mut self, addr: u32, bytes: &[u8]) -> Result<(), String> {
        // Experiment bit 23 restores standalone whole-image clears for device A/B.
        let immediate = crate::EXPERIMENT.load(Ordering::Relaxed) & (1 << 23) != 0;
        self.filled_path(addr, bytes, immediate)
    }

    #[cfg(test)]
    pub(super) fn submit_batch(&mut self) -> Result<(), String> {
        self.submit()
    }

    /// the surfaces in their half-scale images, see halve_for_draw.
    #[cfg(test)]
    pub(super) fn halved(&self) -> usize {
        self.surfaces.iter().filter(|s| s.halved).count()
    }

    #[cfg(test)]
    pub(super) fn pending_clears(&self) -> usize {
        self.surfaces.iter().flat_map(|s| &s.pending_clear).filter(|v| v.is_some()).count()
    }

    pub(super) fn filled_path(&mut self, addr: u32, bytes: &[u8], immediate: bool) -> Result<(), String> {
        let end = addr as u64 + bytes.len() as u64;
        for index in 0..self.surfaces.len() {
            let surface = &self.surfaces[index];
            let size = surface.size() as usize;
            let whole = rows_filled(surface, addr, bytes.len() as u32);
            let rows_opt = whole.or_else(|| {
                if !self.gpu_tile_ops || !surface.tiled {
                    return None;
                }
                let row = surface.row_bytes() as u64;
                let tile_row = row * 8;
                let start = (addr as u64).max(surface.addr as u64) - surface.addr as u64;
                let end_in = (addr as u64 + bytes.len() as u64)
                    .min(surface.addr as u64 + surface.size() as u64)
                    .checked_sub(surface.addr as u64)?;
                if end_in <= start || (start == 0 && end_in == surface.size() as u64) {
                    return None;
                }
                let r0 = (start.div_ceil(tile_row) * 8) as u32;
                let r1 = ((end_in / tile_row) * 8).min(surface.height as u64) as u32;
                (r0 < r1).then_some((r0, r1))
            });
            if let Some(rows) = rows_opt {
                // whole rows of tiles of it, cleared on the GPU, the rest of what it drew stays there
                let row = surface.row_bytes() as usize;
                let at = (surface.addr as usize + rows.0 as usize * row) - addr as usize;
                let filled = &bytes[at..at + (rows.1 - rows.0) as usize * row];
                let bpp = surface.kind.bytes() as usize;
                if filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                    let pixel = filled[..bpp].to_vec();
                    self.clear_rows(index, rows, &pixel)?;
                    let surface = &mut self.surfaces[index];
                    surface.keep_rows(rows.0 as usize * row..rows.1 as usize * row, &pixel);
                    if rows == (0, surface.height) {
                        self.filled_whole.push(index);
                    }
                    let surface = &mut self.surfaces[index];
                    // memory holds those rows like the image does now, what the GPU drew that hasn't come down is the rest
                    // a buffer of another shape drawn over the filled rows doesn't get this one written back
                    // first, Inazuma Eleven GO draws both screens thru one every frame
                    let left = surface.dirty.and_then(|dirty| without(dirty, rows));
                    if left != surface.dirty {
                        surface.dirty = left;
                        // the next draw guards what it draws again
                        surface.guarded = None;
                        surface.write_guarded = None;
                    }
                    if left.is_none() {
                        // nothing it drew is left to come down around them
                        surface.stale = None;
                        surface.dirty_x = None;
                    } else {
                        // the image holds what memory does over the rows
                        // cleared, none of them stale any more
                        let bytes = (rows.0 * row as u32, rows.1 * row as u32);
                        surface.stale = surface.stale.and_then(|stale| without(stale, bytes));
                    }
                    if left.is_some() {
                        surface.cleared = Some(surface.cleared.map_or(rows, |(from, to)| (from.min(rows.0), to.max(rows.1))));
                    }
                    surface.replaced();
                    if whole.is_none() {
                        // the fill wrote part of a row of tiles past those too, memory's now, the next use looks again
                        surface.checked = false;
                    }
                } else {
                    self.surfaces[index].checked = false;
                }
                continue;
            }
            if surface.addr < addr || surface.addr as u64 + size as u64 > end {
                // part of one the GPU holds no drawing of (before_fill saw to the rest):
                // its image no longer matches memory there, the next use looks again
                if surface.overlaps(addr, bytes.len() as u32) && surface.dirty.is_none() {
                    self.surfaces[index].checked = false;
                }
                continue;
            }
            let offset = (surface.addr - addr) as usize;
            let filled = &bytes[offset..offset + size];
            let bpp = surface.kind.bytes() as usize;
            // a pattern that doesn't line up w/ the pixels leaves them different from each other and uploading
            // handles that, what the GPU drew is gone
            if !filled.iter().enumerate().take(12).all(|(i, &b)| b == filled[i % bpp]) {
                self.materialize_clears();
                let surface = &mut self.surfaces[index];
                // the image isn't what memory holds, even when the fill left memory as the shadow had it, which is the same in between
                surface.untwin();
                surface.halved = false;
                surface.shadow.clear();
                surface.pixel = None;
                surface.watch = None;
                surface.dirty = None;
                surface.dirty_x = None;
                surface.guarded = None;
                surface.write_guarded = None;
                surface.cleared = None;
                surface.stale = None;
                surface.checked = false;
                continue;
            }
            let pixel = filled[..bpp].to_vec();
            let clear = PendingClear::new(surface.kind, &pixel);
            // a rendering into other buffers goes on, unless what it holds back has to be drawn b4 the clear
            let drawing = self.rendering.is_some_and(|(c, d)| c == index || d == Some(index));
            if immediate || drawing || !self.twin_draws.is_empty() || surface.pending_clear[1].is_some() {
                self.end_rendering();
            }
            // Resolve an old twin before its identity is invalidated below.
            self.materialize_clear(index, true);
            self.surfaces[index].halved = false;
            // Defer full-surface clears to LOAD_OP_CLEAR on the next render pass (or materialize_clear on non-render read)
            // so Adreno/mobile TBDR GPUs skip extra clear passes and GMEM DRAM loads.
            self.surfaces[index].pending_clear[0] = Some(clear);
            self.surfaces[index].depth_drawn = 0;
            if immediate {
                self.materialize_clear(index, false);
            }
            let surface = &mut self.surfaces[index];
            // the pixel stands in for the bytes instead of a copy of them, and is all of it in between too
            surface.untwin();
            surface.keep_pixel(&pixel);
            surface.dirty = None;
            surface.dirty_x = None;
            surface.guarded = None;
            surface.write_guarded = None;
            surface.cleared = None;
            surface.stale = None;
            surface.checked = false;
            surface.replaced();
            self.filled_whole.push(index);
        }
        Ok(())
    }

    /// watches the memory of the surfaces the last fill covered whole, once
    /// it is written: memory holds what their shadows do, so the next draw
    /// into one need not compare them. dropped, the watch had it compare a
    /// whole cleared buffer with its pixel (Echoes' battle clears its buffers
    /// every frame, 0.3 ms a frame at 3x on the Duo).
    pub(crate) fn watch_filled<M: GpuMemory>(&mut self, memory: &mut M) {
        for index in std::mem::take(&mut self.filled_whole) {
            let surface = &self.surfaces[index];
            let (addr, size) = (surface.addr, surface.size());
            // nothing since the fill made it compare again
            if surface.stale.is_none() && (surface.pixel.is_some() || !surface.shadow.is_empty()) {
                self.surfaces[index].watch = memory.watch(addr, size);
            }
        }
    }

    /// makes sure guest memory holds what the GPU drew over a range b4 something reads it
    pub(crate) fn prepare_read<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        if self.surfaces.iter().any(|s| s.dirty_overlaps(addr, len)) {
            let t = std::time::Instant::now();
            let done = self.sync(memory, addr, len);
            note_caller(Caller::Read, t);
            done?;
        }
        Ok(())
    }

    /// a fill is about to write a range, whatever the GPU drew over the part of a buffer it leaves alone has to come down first
    pub(crate) fn before_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, width: u32) -> Result<(), String> {
        let end = addr as u64 + len as u64;
        // whole rows of tiles get cleared on the GPU, when the pattern lines up w/ the pixels
        let cleared = |s: &Surface| s.kind.bytes().is_multiple_of(width) && rows_filled(s, addr, len).is_some();
        let partial: Vec<usize> = (0..self.surfaces.len())
            .filter(|&i| {
                let s = &self.surfaces[i];
                s.dirty_overlaps(addr, len) && (s.addr < addr || s.addr as u64 + s.size() as u64 > end) && !cleared(s)
            })
            .collect();
        // instead of coming down now (that waits for the GPU), what it drew past the fill can come down when something needs it
        // Inazuma Eleven GO clears a depth buffer over the start of another every frame, which it clears whole b4 drawing into it again
        let written: Vec<usize> = partial.into_iter().filter(|&i| !self.surfaces[i].supersede(addr, len)).collect();
        if !written.is_empty() {
            let t = std::time::Instant::now();
            let done = self.write_back(memory, written);
            note_caller(Caller::Fill, t);
            done?;
        }
        Ok(())
    }

    /// copies the vertices the CPU shaded and placed into the batch,
    /// w/ the target's pixels as clip space and w kept for perspective, then the triangles' indices,
    /// and says where both start
    fn place(&mut self, vertices: &[Screen], indices: &[u32], (width, height): (f32, f32), depth_map: DepthMap) -> Result<(u64, u64), String> {
        let index_bytes = (indices.len() * 4) as u64;
        let index_offset = self.stage(index_bytes, 4)?;
        let staging = self.ring(index_offset, index_bytes);
        for (out, index) in staging.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
            *out = index.to_le_bytes();
        }
        let vertex_bytes = (vertices.len() * VERTEX_SIZE) as u64;
        let vertex_offset = self.stage(vertex_bytes, 16)?;
        // a pixel whose center sits exactly on an edge goes to the triangle on its right (or above it for a flat
        // edge) on the PICA, and in Vulkan to the one on its right or further down the image,
        // so the images run bottom up
        let staging = self.ring(vertex_offset, vertex_bytes);
        for (out, v) in staging.as_chunks_mut::<VERTEX_SIZE>().0.iter_mut().zip(vertices) {
            let w = 1.0 / v.inv_w;
            let x = v.x / width * 2.0 - 1.0;
            let y = v.y / height * 2.0 - 1.0;
            let depth = v.z * depth_map.scale + depth_map.offset;
            let (c, t, q, view) = (v.color_over_w, v.texcoords_over_w, v.quaternion_over_w, v.view_over_w);
            let values: [f32; 24] = [
                x * w,
                y * w,
                0.0,
                w,
                c[0] * w,
                c[1] * w,
                c[2] * w,
                c[3] * w,
                t[0][0] * w,
                t[0][1] * w,
                t[1][0] * w,
                t[1][1] * w,
                t[2][0] * w,
                t[2][1] * w,
                depth,
                0.0,
                q[0] * w,
                q[1] * w,
                q[2] * w,
                q[3] * w,
                view[0] * w,
                view[1] * w,
                view[2] * w,
                v.texcoord0_w_over_w * w,
            ];
            for (bytes, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                *bytes = value.to_le_bytes();
            }
        }
        Ok((vertex_offset, index_offset))
    }

    /// do programs get translated (for comparing the two), and do draws wait for that
    #[cfg(test)]
    pub(super) fn set_translates(&mut self, translates: bool, waits: bool) {
        self.translates = translates;
        self.waits = waits;
    }

    /// whether it runs vertex shaders, or the CPU shades every draw.
    #[cfg(test)]
    pub(super) fn set_shades(&mut self, shades: bool) {
        self.shades = shades;
    }

    /// how much of the heap kept arrays take
    #[cfg(test)]
    pub(super) fn heap_used(&self) -> u64 {
        self.heap_used
    }

    /// do draws always go thru the generic fragment shader
    #[cfg(test)]
    pub(super) fn set_generic(&mut self, generic: bool) {
        self.generic = generic;
    }

    /// does the device do logic ops, w/o them draws leave them out
    #[cfg(test)]
    pub(super) fn logic_ops(&self) -> bool {
        self.logic_ops
    }

    /// the programs that run translated so far
    pub(crate) fn translations(&self) -> usize {
        self.translated.values().filter(|translation| matches!(translation, Translation::Done(_))).count()
    }

    /// the pipelines made for translated programs so far
    #[allow(dead_code)]
    pub(crate) fn translated_pipelines(&self) -> usize {
        self.pipelines.keys().filter(|key| matches!(key.vertex, VertexStage::Translated(_))).count()
    }

    /// total pipelines currently cached in memory
    pub(crate) fn total_pipelines(&self) -> usize {
        self.pipelines.len()
    }

    /// persist the Vulkan pipeline cache immediately (e.g. after pre-warm or on session stop)
    pub(crate) fn flush_pipeline_cache(&self) {
        if let Some(path) = self.kept_pipelines.as_ref().filter(|_| self.saves_pipelines) {
            save_pipeline_cache(&self.device, self.pipeline_cache, path);
        }
    }

    /// pre-translate vertex shaders extracted during Build (`vertex.txt` + `*.pica`) across all
    /// background compiler threads before gameplay starts, eliminating first-frame shader hitching.
    pub(crate) fn prewarm_vertex_shaders(&mut self, dir: &std::path::Path) -> usize {
        if !self.translates {
            return 0;
        }
        let list_path = dir.join("vertex.txt");
        let Ok(list) = std::fs::read_to_string(&list_path) else {
            return 0;
        };
        let mut pica_cache: HashMap<usize, (u64, Arc<Program>)> = HashMap::new();
        let mut queued = 0usize;
        for line in list.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 11 {
                continue;
            }
            let Ok(idx) = parts[0].parse::<usize>() else { continue };
            let Ok(entry_point) = u32::from_str_radix(parts[1], 16) else { continue };
            let Ok(mask) = u32::from_str_radix(parts[2], 16) else { continue };
            let Ok(total) = parts[3].parse::<u32>() else { continue };
            let mut map = [0x1F1F_1F1Fu32; 7];
            let mut ok = true;
            for i in 0..7 {
                match u32::from_str_radix(parts[4 + i], 16) {
                    Ok(v) => map[i] = v,
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                continue;
            }
            let (fingerprint, program) = match pica_cache.get(&idx) {
                Some(pair) => pair.clone(),
                None => {
                    let Ok(bytes) = std::fs::read(dir.join(format!("{idx}.pica"))) else { continue };
                    if bytes.len() < (PROGRAM_SIZE + DESCRIPTOR_SIZE) * 4 {
                        continue;
                    }
                    let mut unit = ShaderUnit::new();
                    for i in 0..PROGRAM_SIZE {
                        let o = i * 4;
                        unit.program[i] = u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
                    }
                    for i in 0..DESCRIPTOR_SIZE {
                        let o = (PROGRAM_SIZE + i) * 4;
                        unit.descriptors[i] = u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
                    }
                    unit.prepare();
                    let Some(prog) = unit.prepared() else { continue };
                    let fp = unit.fingerprint();
                    pica_cache.insert(idx, (fp, prog.clone()));
                    (fp, prog)
                }
            };
            let mut regs = vec![0u32; 0x300];
            regs[REG_SHADER_OUTPUT_TOTAL] = total.saturating_sub(1);
            for i in 0..7 {
                regs[REG_SHADER_OUTPUT_MAP + i] = map[i];
            }
            regs[REG_VS_OUTPUT_MASK] = mask;
            let semantics = super::output_semantics(&regs);
            let key: ProgramKey = (fingerprint, entry_point, semantics, glsl::ANY_LAYOUT);
            if self.translated.contains_key(&key) {
                continue;
            }
            self.translated.insert(key, Translation::Pending);
            self.hand(Job::Translate(key, program));
            queued += 1;
        }
        // Drain all outstanding translation + initial generic pipeline jobs before frame 1,
        // the pipelines of earlier runs still to be made go on in the background
        while self.compiler.outstanding > self.compiler.queue.0.lock().unwrap_or_else(PoisonError::into_inner).warm_left {
            match self.compiler.made.recv() {
                Ok(made) => {
                    self.compiler.outstanding -= 1;
                    self.take(made);
                }
                Err(_) => break,
            }
        }
        self.flush_pipeline_cache();
        log::info!(
            "pre-warmed {queued} vertex shaders ({} translated modules, {} pipelines cached)",
            self.translations(),
            self.pipelines.len()
        );
        self.translations()
    }

    /// whether the GPU shades a draw of this program: once it is
    /// translated, or always when programs are interpreted rather than
    /// translated. until then, and for good when it cannot be translated or
    /// the driver turns its translation down, the CPU shades it, drivers
    /// such as Qualcomm's turning down the interpreter too. the first time
    /// the program is seen the compiler starts translating it.
    pub(crate) fn shades_program(&mut self, unit: &ShaderUnit, semantics: [u32; SEMANTICS]) -> bool {
        if !self.translates {
            return true;
        }
        self.collect();
        let key = (unit.fingerprint(), unit.entry_point, semantics, glsl::ANY_LAYOUT);
        // development switch: ZAKURO_CPU_PROGRAMS (debug.zakuro.cpu_programs on Android), fingerprints'
        // leading hex digits, comma separated, whose programs the CPU shades
        static CPU_PROGRAMS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let cpu = CPU_PROGRAMS.get_or_init(|| {
            std::env::var("ZAKURO_CPU_PROGRAMS").map_or_else(|_| Vec::new(), |list| list.split(',').map(|p| p.trim().to_uppercase()).filter(|p| !p.is_empty()).collect())
        });
        if !cpu.is_empty() && cpu.iter().any(|prefix| format!("{:016X}", key.0).starts_with(prefix.as_str())) {
            return false;
        }
        let translation = self.translation_of(unit, key);
        // until the translation's own pipeline for a draw is made, the draw
        // gives NOT_MADE_YET back and is shaded on the CPU
        matches!(translation, Translation::Done(_))
    }

    /// the stage a draw's program runs in, and if it's still being translated
    /// the first time it's seen the compiler starts translating it, and it's interpreted till that's done, and for good if it can't be
    /// the program's translation for the draw's own layout once there is one, till then the draw waits for it, see pipeline_path
    fn vertex_stage(&mut self, shading: &Shading, layout: &glsl::Layout) -> (VertexStage, bool) {
        if !self.translates {
            return (VertexStage::Interpreted, false);
        }
        let unit = shading.unit;
        let any = (unit.fingerprint(), unit.entry_point, shading.semantics, glsl::ANY_LAYOUT);
        let own = self.translation_of(unit, (any.0, any.1, any.2, *layout));
        if let Translation::Done(module) = own {
            return (VertexStage::Translated(module), false);
        }
        let pending = own == Translation::Pending;
        match self.translation_of(unit, any) {
            Translation::Pending => (VertexStage::Interpreted, true),
            Translation::Failed => (VertexStage::Interpreted, false),
            Translation::Done(module) => (VertexStage::Translated(module), pending),
        }
    }

    /// translation's, or what it said of the last draw
    fn translation_of(&mut self, unit: &ShaderUnit, key: ProgramKey) -> Translation {
        let last = (key.3 != glsl::ANY_LAYOUT) as usize;
        match self.last_translation[last] {
            Some((of, translation)) if of == key => translation,
            _ => {
                let translation = self.translation(unit, key);
                self.last_translation[last] = Some((key, translation));
                translation
            }
        }
    }

    /// how far a program's translation got, the compiler starting on it the first time the program is seen
    fn translation(&mut self, unit: &ShaderUnit, key: ProgramKey) -> Translation {
        if let Some(&translation) = self.translated.get(&key) {
            return translation;
        }
        match unit.prepared() {
            Some(program) => {
                // the words, to translate the program again off the device:
                // debug.zakuro.log=zakuro_gpu::program_words
                if log::log_enabled!(target: "zakuro_gpu::program_words", log::Level::Debug) {
                    let trimmed = |words: &[u32]| words[..words.iter().rposition(|&word| word != 0).map_or(0, |last| last + 1)].to_vec();
                    let (words, descriptors) = (trimmed(&unit.program[..]), trimmed(&unit.descriptors[..]));
                    for (part, chunk) in words.chunks(64).chain(descriptors.chunks(64)).enumerate() {
                        let hex: Vec<String> = chunk.iter().map(|word| format!("{word:08X}")).collect();
                        log::debug!(
                            target: "zakuro_gpu::program_words",
                            "program {:016X} from {} words {} descriptors {} part {part}: {}",
                            key.0,
                            key.1,
                            words.len(),
                            descriptors.len(),
                            hex.join(" ")
                        );
                    }
                }
                self.translated.insert(key, Translation::Pending);
                self.hand(Job::Translate(key, program));
            }
            None => {
                self.translated.insert(key, Translation::Failed);
                log::debug!(
                    target: "zakuro_gpu::programs",
                    "program {:016X} from {} stays interpreted, it was not prepared",
                    key.0,
                    key.1
                );
            }
        }
        self.translated[&key]
    }

    /// has the compiler do a job, or does it here when waiting for it or when there's no compiler
    fn hand(&mut self, job: Job) {
        let job = match self.waits {
            true => job,
            false => match self.compiler.send(job) {
                Some(job) => job,
                None => return,
            },
        };
        let made = work(job, &self.device, self.pipeline_cache, self.layout, self.fragment_modules(), self.dynamic, self.depth_format);
        self.take(made);
    }

    /// takes in what the compiler made since last time
    fn collect(&mut self) {
        while self.compiler.outstanding > 0 {
            let Ok(made) = self.compiler.made.try_recv() else {
                break;
            };
            self.compiler.outstanding -= 1;
            self.take(made);
        }
    }

    fn take(&mut self, made: Made) {
        // a translation may have come in or gone back to the interpreter
        self.last_translation = [None; 2];
        if let Made::Compiled(key, _) = &made {
            self.compiler.compiled(key);
        }
        match made {
            Made::Translated(key, Ok((words, source))) => {
                let module = match self.modules.get(&source) {
                    Some(&module) => module,
                    None => {
                        let info = vk::ShaderModuleCreateInfo::default().code(&words);
                        // safe bc the words are SPIR-V naga made and validated
                        match unsafe { self.device.create_shader_module(&info, None) } {
                            Ok(module) => {
                                trials::made(module, &source);
                                self.modules.insert(source, module);
                                module
                            }
                            Err(error) => {
                                log::warn!("could not create a translated program's module, {error}, shading it on the CPU");
                                self.translated.insert(key, Translation::Failed);
                                return;
                            }
                        }
                    }
                };
                self.translated.insert(key, Translation::Done(module));
                self.settled = self.batch;
            }
            // the compiler said why
            Made::Translated(key, Err(_)) => {
                self.translated.insert(key, Translation::Failed);
            }
            Made::Compiled(key, Ok(pipeline)) => match self.pipelines.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(pipeline);
                    self.note_built(key);
                    if let VertexStage::Translated(_) = key.vertex {
                        self.settled = self.batch;
                    }
                }
                // a draw made it meanwhile
                // safe bc nothing recorded uses the one just made
                Entry::Occupied(_) => unsafe { self.device.destroy_pipeline(pipeline, None) },
            },
            Made::Compiled(key, Err(error)) => match key.vertex {
                // a translated program the driver turns down is shaded on the CPU
                VertexStage::Translated(failed) => {
                    log::warn!("a translated vertex shader could not be used, {error}, shading it on the CPU");
                    for translation in self.translated.values_mut() {
                        if *translation == Translation::Done(failed) {
                            *translation = Translation::Failed;
                        }
                    }
                }
                // the generic fragment shader goes on drawing it
                _ => log::warn!("could not compile a pipeline, {error}, drawing through the generic one"),
            },
        }
    }

    /// copies what the vertex shader reads into the batch, and says where the program, the rest of what it reads,
    /// the inputs and the indices went
    fn stage_shading<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        shading: &Shading,
        depth_map: DepthMap,
    ) -> Result<ShadingStaged, String> {
        let unit = shading.unit;
        let fingerprint = unit.fingerprint();
        let program = match self.programs.get(&fingerprint) {
            Some(&offset) => offset,
            None => {
                let offset = self.stage(PROGRAM_BYTES, self.storage_alignment)?;
                // the program, then its descriptors, each a run as fast as copying, a chain of the two goes a word at a time
                let (program, descriptors) = self.ring(offset, PROGRAM_BYTES).as_chunks_mut::<4>().0.split_at_mut(unit.program.len());
                for (out, word) in program.iter_mut().zip(unit.program.iter()) {
                    *out = word.to_le_bytes();
                }
                for (out, word) in descriptors.iter_mut().zip(unit.descriptors.iter()) {
                    *out = word.to_le_bytes();
                }
                self.programs.insert(fingerprint, offset);
                offset
            }
        };

        // only the input registers the program reads get worked out, the others read zero
        // for each, the byte its attribute starts at in the first vertex, the bytes from one vertex to the next,
        // and offset | type << 8 | count << 16, no count reading the default
        let read = unit.inputs_read();
        let mut reads = [0usize; INPUT_REGISTERS];
        let mut count = 0;
        for register in (0..INPUT_REGISTERS).filter(|r| read & (1 << r) != 0) {
            reads[count] = register;
            count += 1;
        }
        let registers = &reads[..count];
        let mut attributes = [[0u32; 4]; INPUT_REGISTERS];
        let mut defaults = [crate::shader::ZERO; INPUT_REGISTERS];
        let mut starts = [0u32; 12];
        // are the arrays read from the heap
        let mut kept = false;
        let input_bytes = match shading.inputs {
            Inputs::Decoded(decoded) => {
                // the registers a vertex reads in turn, four floats each
                let stride = registers.len() as u32 * 16;
                for (slot, &register) in registers.iter().enumerate() {
                    attributes[register] = [0, stride, (slot as u32 * 16) | 3 << 8 | 4 << 16, 0];
                }
                ((decoded.len() * registers.len()).max(1) * 16) as u64
            }
            Inputs::Raw(raw) => {
                let bytes = match self.kept(memory, raw) {
                    Some(at) => {
                        (starts, kept) = (at, true);
                        HEAP_SIZE
                    }
                    None => {
                        // each array from a word on, plus a word after the last, a value can run into the word after its own
                        let mut total = 0;
                        for (start, &(_, len)) in starts.iter_mut().zip(&raw.arrays) {
                            *start = total;
                            total += len.div_ceil(4) * 4;
                        }
                        total as u64 + 4
                    }
                };
                for &register in registers {
                    defaults[register] = raw.defaults[register];
                    if let Some(field) = raw.fields[register] {
                        let format = field.offset | field.ty << 8 | field.count << 16;
                        attributes[register] = [starts[field.array], field.stride, format, 0];
                    }
                }
                bytes
            }
        };
        let layout = attributes.map(|[start, stride, format, _]| glsl::layout_of(format >> 16, format >> 8 & 0xFF, start + (format & 0xFF), stride));
        // the arrays go in as slices, a flattened iterator has no length to reserve by and pushes a word at a time
        let mut block = std::mem::take(&mut self.shading);
        let words = &mut block.words;
        words.clear();
        words.extend(unit.float_uniforms.as_flattened().iter().map(|value| value.to_bits()));
        for [count, start, step, _] in unit.int_uniforms {
            words.extend([count as u32, start as u32, step as i8 as u32, 0]);
        }
        words.extend([unit.bool_uniforms as u32, unit.entry_point, 0, 0]);
        words.extend(shading.semantics);
        words.extend([depth_map.scale.to_bits(), depth_map.offset.to_bits(), 0, 0]);
        let (x, y, width, height) = shading.viewport;
        words.extend([x, y, width, height].map(f32::to_bits));
        words.extend_from_slice(attributes.as_flattened());
        words.extend(defaults.as_flattened().iter().map(|value| value.to_bits()));
        let uniforms = self.stage_block(&mut block, SHADING_SIZE, self.uniform_alignment);
        self.shading = block;
        let uniforms = uniforms?;

        // indices from the guest's arrays have 8 or 16 bits and draws rarely have more vertices,
        // so they mostly go in at half the size, the ring being memory the CPU writes past its caches
        // vertices in a row need none
        let count = shading.primitives.count();
        let index_type = match shading.primitives {
            Primitives::Triangles(indices) if indices.iter().fold(0, |all, &index| all | index) > 0xFFFF => {
                Some(vk::IndexType::UINT32)
            }
            Primitives::Raw { order: RawOrder::InARow(_), .. } => None,
            _ => Some(vk::IndexType::UINT16),
        };
        let index_size = match index_type {
            Some(vk::IndexType::UINT32) => 4,
            Some(_) => 2,
            None => 0,
        };
        // the draw in between reads the vertices its own draw staged just b4, only its uniforms differ
        let index_bytes = (count * index_size) as u64;
        if let Some((batch, inputs, indices, were_kept)) = self.twinned_inputs.filter(|_| self.pass == Pass::Twin) {
            if batch == self.batch && inputs.1 == input_bytes && indices.1 == index_bytes && were_kept == kept {
                let ranges = [(program, PROGRAM_BYTES), (uniforms, SHADING_SIZE), inputs, indices];
                return Ok(ShadingStaged { ranges, index_type, kept, layout });
            }
        }

        let inputs = match kept {
            true => 0,
            false => self.stage(input_bytes, self.storage_alignment)?,
        };
        match shading.inputs {
            _ if kept => {}
            Inputs::Decoded(decoded) => {
                let staging = self.ring(inputs, input_bytes);
                // the inner loop copies a register at a time, simple enough to run at memory speed, a vertex can have thousands of them
                let mut out = staging.as_chunks_mut::<16>().0.iter_mut();
                for input in decoded {
                    for &register in registers {
                        let Some(slot) = out.next() else { break };
                        let [x, y, z, w] = input[register].map(f32::to_le_bytes);
                        *slot = [x[0], x[1], x[2], x[3], y[0], y[1], y[2], y[3], z[0], z[1], z[2], z[3], w[0], w[1], w[2], w[3]];
                    }
                }
            }
            Inputs::Raw(raw) => {
                for (&(addr, len), &start) in raw.arrays.iter().zip(&starts) {
                    let bytes = memory.slice(addr, len as usize).ok_or("a vertex array is not in one piece")?;
                    self.ring(inputs + start as u64, len as u64).copy_from_slice(bytes);
                }
            }
        }

        let indices = self.stage(index_bytes, 4)?;
        let staging = self.ring(indices, index_bytes);
        match shading.primitives {
            Primitives::Triangles(triangles) if index_size == 4 => {
                for (out, index) in staging.as_chunks_mut::<4>().0.iter_mut().zip(triangles) {
                    *out = index.to_le_bytes();
                }
            }
            Primitives::Triangles(triangles) => {
                for (out, &index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(triangles) {
                    *out = (index as u16).to_le_bytes();
                }
            }
            // the guest's indices minus the first, none is below it
            Primitives::Raw { order: RawOrder::Indexed { bytes, short: true, first }, .. } => {
                for (out, index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *out = u16::from_le_bytes(*index).wrapping_sub(first as u16).to_le_bytes();
                }
            }
            Primitives::Raw { order: RawOrder::Indexed { bytes, short: false, first }, .. } => {
                for (out, &index) in staging.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
                    *out = (index as u16).wrapping_sub(first as u16).to_le_bytes();
                }
            }
            Primitives::Raw { order: RawOrder::InARow(_), .. } => {}
        }
        if self.pass == Pass::Twinned {
            self.twinned_inputs = Some((self.batch, (inputs, input_bytes), (indices, index_bytes), kept));
        }
        let ranges = [(program, PROGRAM_BYTES), (uniforms, SHADING_SIZE), (inputs, input_bytes), (indices, index_bytes)];
        Ok(ShadingStaged { ranges, index_type, kept, layout })
    }

    /// where the heap has each of a draw's arrays,
    /// none when one of them is new or something wrote over it since it was last seen,
    /// then the draw stages them all in the ring
    /// an array seen twice the same goes to the heap,
    /// which later batches read it from while memory has nothing written over it (like most of a title's models),
    /// and the ring takes the ones a title writes each frame
    fn kept<M: GpuMemory>(&mut self, memory: &mut M, raw: &RawInputs) -> Option<[u32; 12]> {
        // development switch: ZAKURO_NO_HEAP (debug.zakuro.no_heap on Android) stages every array in the ring
        static NO_HEAP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *NO_HEAP.get_or_init(|| std::env::var_os("ZAKURO_NO_HEAP").is_some()) {
            return None;
        }
        let mut starts = [0u32; 12];
        let mut kept = true;
        for (start, &(addr, len)) in starts.iter_mut().zip(&raw.arrays) {
            let key = (addr as u64) << 32 | len as u64;
            match self.arrays.get_mut(&key) {
                Some(seen) if memory.unchanged(addr, len, seen.watch) => match seen.at {
                    Some(at) => *start = at,
                    None => {
                        // from a word on and w/ a word after it, like in the ring
                        let (at, room) = (self.heap_used, (len.div_ceil(4) * 4 + 4) as u64);
                        let bytes = memory.slice(addr, len as usize).filter(|_| at + room <= HEAP_SIZE);
                        let Some(bytes) = bytes else {
                            kept = false;
                            continue;
                        };
                        // safe bc the heap is mapped for its whole size and the range is inside it, past what any batch reads
                        unsafe { std::slice::from_raw_parts_mut(self.heap.mapped.add(at as usize), len as usize) }.copy_from_slice(bytes);
                        self.heap_used = at + room;
                        seen.at = Some(at as u32);
                        *start = at as u32;
                    }
                },
                _ => {
                    // new or written over, watched from now on
                    match memory.watch(addr, len) {
                        Some(watch) => {
                            self.arrays.insert(key, Seen { watch, at: None });
                        }
                        None => {
                            self.arrays.remove(&key);
                        }
                    }
                    kept = false;
                }
            }
        }
        kept.then_some(starts)
    }

    /// the surface with fewer rows than a texture (512x400 in 512x512) that a draw can sample straight from
    /// all the same, w/ ZAKURO_GPU_TILE_OPS, when every vertex samples inside the surface's rows, see direct_source
    fn partial_source(&self, draw: &Draw, unit: usize, texture: &DrawnTexture, color: usize) -> Option<usize> {
        let projected = unit == 0 && (draw.registers[TEXTURE_UNIT_BASES[0] + 2] >> 28) & 7 == 3;
        let copies = self.copies_only || crate::EXPERIMENT.load(Ordering::Relaxed) & (1 << 24) != 0;
        if !self.gpu_tile_ops || copies || projected || texture.format != ColorFormat::Rgba8 {
            return None;
        }
        let Geometry::Placed { vertices, .. } = draw.geometry else { return None };
        if vertices.is_empty() || vertices.len() > 64 {
            return None;
        }
        let (source, row) = self.texture_source(texture)?;
        let s = &self.surfaces[source];
        if source == color || row != 0 || texture.height <= s.height || s.kind != Kind::Color(ColorFormat::Rgba8) {
            return None;
        }
        // unit 2 can read coord set 1 instead of its own
        let coord = if unit == 2 && draw.registers[REG_TEXTURE_CONFIG] & (1 << 13) != 0 { 1 } else { unit };
        let min_v = 1.0 - (s.height as f32 / texture.height as f32) - 1e-4;
        let inside = vertices.iter().all(|v| {
            if !v.inv_w.is_finite() || v.inv_w == 0.0 {
                return false;
            }
            let tv = v.texcoords_over_w[coord][1] / v.inv_w;
            tv.is_finite() && tv >= min_v && tv <= 1.0 + 1e-4
        });
        inside.then_some(source)
    }

    /// has a surface's image, and its twin where that differs, in the layout draws sample them in
    /// a fill still waiting clears it first, and draws waiting to go into the twin go into it first
    fn ready_to_sample(&mut self, source: usize) {
        let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let s = &self.surfaces[source];
        let twin = s.twin.as_ref().filter(|_| s.twinned);
        let waits = twin.is_some() && self.twin_draws.iter().any(|draw| draw.color == source);
        if !waits && s.pending_clear.iter().all(Option::is_none) && s.image.layout == layout && twin.is_none_or(|twin| twin.layout == layout) {
            return;
        }
        self.end_rendering();
        self.materialize_clear(source, false);
        self.materialize_clear(source, true);
        let s = &mut self.surfaces[source];
        transition_image(&self.device, self.commands, &mut self.barriers, &mut s.image, layout);
        if let Some(twin) = s.twin.as_mut().filter(|_| s.twinned) {
            transition_image(&self.device, self.commands, &mut self.barriers, twin, layout);
        }
        self.uploads = true;
    }

    pub(super) fn draw<M: GpuMemory>(&mut self, memory: &mut M, draw: &Draw) -> Result<(), String> {
        let pass = self.pass;
        if pass == Pass::Twin && !self.twins {
            return Ok(());
        }
        if pass != Pass::Twin {
            self.twinned_inputs = None;
        }
        let [left, bottom, right, top] = draw.scissor;
        let (left, bottom) = (left.max(0), bottom.max(0));
        let (right, top) = (right.min(draw.width as i32), top.min(draw.height as i32));
        let empty = match draw.geometry {
            Geometry::Placed { indices, .. } => indices.is_empty(),
            Geometry::Shaded(shading) => shading.primitives.triangles() == 0,
        };
        if empty || right <= left || top <= bottom {
            return Ok(());
        }
        // blocks used again add nothing to the ring, so a batch can run on past where it used to get handed over,
        // which moves when that happens but not what's drawn
        if self.used > RING_FLUSH {
            self.submit()?;
        }
        if self.arrays.len() > MOST_ARRAYS {
            self.arrays.retain(|_, seen| seen.at.is_some());
        }
        // the batches reading the heap finish b4 it starts over, which takes way more frames than are in flight
        if self.heap_used > HEAP_FLUSH || self.arrays.len() > MOST_ARRAYS / 2 {
            self.submit()?;
            self.wait()?;
            self.heap_used = 0;
            self.arrays.clear();
        }
        self.begin()?;

        let (dirty_left, dirty_bottom, dirty_right, dirty_top) = if self.gpu_tile_ops {
            if let Geometry::Placed { vertices, .. } = draw.geometry {
                if !vertices.is_empty() && vertices.len() <= 64 {
                    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
                    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
                    for v in vertices {
                        if v.x.is_finite() && v.y.is_finite() {
                            min_x = min_x.min(v.x);
                            max_x = max_x.max(v.x);
                            min_y = min_y.min(v.y);
                            max_y = max_y.max(v.y);
                        }
                    }
                    if min_x <= max_x && min_y <= max_y {
                        let vx0 = (min_x.floor() as i32).max(left);
                        let vx1 = (max_x.ceil() as i32).min(right);
                        let vy0 = (min_y.floor() as i32).max(bottom);
                        let vy1 = (max_y.ceil() as i32).min(top);
                        if vx0 < vx1 && vy0 < vy1 {
                            (vx0, vy0, vx1, vy1)
                        } else {
                            (left, bottom, right, top)
                        }
                    } else {
                        (left, bottom, right, top)
                    }
                } else {
                    (left, bottom, right, top)
                }
            } else {
                (left, bottom, right, top)
            }
        } else {
            (left, bottom, right, top)
        };
        // the rows of memory the draw can touch, window rows run up from the bottom of the buffer
        let rows = ((draw.height as i32 - dirty_top) as u32, (draw.height as i32 - dirty_bottom) as u32);
        // titles draw both screens into one buffer, the bottom one into the start of the top one's memory
        // a taller buffer over the same memory takes the draw, its first rows of memory are the window's top rows,
        // so the window goes up by the rows it lacks
        let height = self.taller(draw.target, Kind::Color(draw.format), draw.width, draw.height);
        let height = match draw.depth {
            Some((addr, bytes)) if self.taller(addr, Kind::Depth(bytes), draw.width, draw.height) != height => draw.height,
            _ => height,
        };
        let raise = (height - draw.height) as i32;
        // what the draw replaces, in a buffer of its own height alone, where
        // its rows are the window's. a draw only into the twins leaves the
        // buffers themselves as they were
        let replaces = if raise == 0 && pass != Pass::Twin { replaces(draw) } else { Replaces::default() };
        // w/ ZAKURO_OVERWRITE_DISCARD what it replaces isn't compared w/ memory or uploaded either,
        // when no padding column is left to keep and the draw reads none of those bytes
        let overwrites = self.overwrite_discard && !self.twins && right == draw.width as i32;
        let reads_range = |target: u32, bytes: u32| {
            let target_end = target as u64 + (draw.width * height * bytes) as u64;
            draw.textures.iter().flatten().filter_map(|bound| bound.drawn).any(|d| {
                let d_end = d.addr as u64 + (d.width * d.height * Kind::Color(d.format).bytes()) as u64;
                (d.addr as u64) < target_end && (target as u64) < d_end
            })
        };
        let overwrite_color = overwrites && replaces.color && !reads_range(draw.target, Kind::Color(draw.format).bytes());
        let overwrite_depth = overwrites && replaces.depth && draw.depth.is_some_and(|(addr, bytes)| !reads_range(addr, bytes));
        // buffers the draw samples stay on the GPU, looking its own up doesn't write them back
        let mut sampled_surfaces = Vec::new();
        if self.gpu_tile_ops {
            for drawn in draw.textures.iter().flatten().filter_map(|bound| bound.drawn) {
                if let Some((source, _)) = self.texture_source(&drawn) {
                    if !sampled_surfaces.contains(&source) {
                        sampled_surfaces.push(source);
                    }
                }
            }
        }
        // a flush looking one of them up drops what the other had checked
        let (color, depth) = loop {
            let size = (draw.width, height);
            let color = self.surface_rows_ex(memory, draw.target, size, Kind::Color(draw.format), true, Some(rows), overwrite_color, &sampled_surfaces, replaces.color, true, true)?;
            let depth = match draw.depth {
                Some((addr, bytes)) => Some(self.surface_rows_ex(memory, addr, size, Kind::Depth(bytes), true, Some(rows), overwrite_depth, &sampled_surfaces, replaces.depth, true, true)?),
                None => None,
            };
            if self.surfaces[color].checked && depth.is_none_or(|d| self.surfaces[d].checked) {
                break (color, depth);
            }
        };
        let (bottom, top) = (bottom + raise, top + raise);
        // buffers it samples are read whole, then its own go whole or halved (none is halved
        // with the setting off)
        if self.half_bottom {
            for drawn in draw.textures.iter().flatten().filter_map(|bound| bound.drawn) {
                if let Some((source, _)) = self.texture_source(&drawn) {
                    self.unhalve(source)?;
                }
            }
        }
        self.halve_for_draw(color, depth)?;

        // frame interpolation draws it into the twins of its buffers too, the draw in between where it moved,
        // as is where its buffers or what it reads have twins, which hold the in between picture
        let twinned = self.twins
            && match pass {
                Pass::Real => {
                    self.surfaces[color].twinned
                        || depth.is_some_and(|depth| self.surfaces[depth].twinned)
                        || draw.textures.iter().flatten().filter_map(|bound| bound.drawn).any(|drawn| self.reads_twin(&drawn))
                }
                Pass::Twinned | Pass::Twin => true,
            };
        if twinned {
            // what the buffers hold b4 the draw, the title's own goes into them first
            let made = self.make_twin(color).and_then(|()| depth.map_or(Ok(()), |depth| self.make_twin(depth)));
            if let Err(error) = made {
                log::error!("the GPU could not draw the pictures in between, {error}");
                self.set_twins(false);
                if pass == Pass::Twin {
                    return Ok(());
                }
            }
        }
        let twinned = twinned && self.twins;
        // drawn here like the title made it, and into the twins here or in the draw in between that follows
        let real = pass != Pass::Twin;
        let twin = twinned && pass != Pass::Twinned;

        self.draw_target = Some(color);
        let mut views = [self.blank.view; 3];
        let mut twin_views = [self.blank.view; 3];
        let mut samplers = [vk::Sampler::null(); 3];
        let mut enabled = 0;
        // for each unit sampling a surface where it was drawn, the texture's height over the surface's as a float's bits, 0 for the rest
        let mut direct = [0u32; 3];
        let mut direct_sources = [None; 3];
        for (unit, bound) in draw.textures.iter().enumerate() {
            match bound {
                Some(bound) => {
                    let filtering = match bound.drawn {
                        Some(drawn) => {
                            let partial = || self.partial_source(draw, unit, &drawn, color).filter(|_| !twin);
                            match self.direct_source(&drawn, color).or_else(partial) {
                                Some(source) => {
                                    // sampled where it was drawn, as the copy would have been taken here
                                    direct_sources[unit] = Some(source);
                                    views[unit] = self.surface_view(source, false);
                                    twin_views[unit] = self.surface_view(source, true);
                                    if twin && !self.surfaces[source].twinned && !self.twin_reads.contains(&source) {
                                        self.twin_reads.push(source);
                                    }
                                    direct[unit] = (drawn.height as f32 / self.surfaces[source].height as f32).to_bits();
                                    self.direct_samples += 1;
                                    if self.timing.is_some() {
                                        COPY_KINDS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    }
                                }
                                None => {
                                    if real {
                                        views[unit] = self.copy_texture(&drawn, bound, false)?;
                                    }
                                    if twin {
                                        twin_views[unit] = self.copy_texture(&drawn, bound, true)?;
                                    }
                                }
                            }
                            Filtering::of(bound)
                        }
                        None => {
                            let (view, picture) = self.texture(bound)?;
                            (views[unit], twin_views[unit]) = (view, view);
                            match picture {
                                Some(smallest) => Filtering::picture(bound, smallest),
                                None => Filtering::of(bound),
                            }
                        }
                    };
                    samplers[unit] = self.sampler(filtering)?;
                    enabled |= 1 << unit;
                }
                None => samplers[unit] = self.sampler(Filtering::OFF)?,
            }
        }
        // after the copies the other units take, which can read the same surface in another layout
        for source in direct_sources.into_iter().flatten() {
            self.ready_to_sample(source);
        }
        let read = Read { light: draw.lighting.map_or(0, Lighting::tables_read), procedural: draw.proctex, fog: draw.fog || draw.gas_shade.is_some() };
        let tables = match draw.lighting.is_some() || draw.proctex || read.fog {
            true => self.tables(draw.tables, draw.proctex_tables, draw.fog_table, read)?,
            false => 0,
        };

        let (width, height) = (draw.width as f32, draw.height as f32);
        let depth_map = draw.depth_map;
        self.collect();
        let (vertex_count, (vertex_offset, index_offset), shaded, (vertex, translating)) = match draw.geometry {
            Geometry::Placed { vertices, indices } => {
                let offsets = self.place(vertices, indices, (width, height), depth_map)?;
                (indices.len(), offsets, None, (VertexStage::Placed, false))
            }
            Geometry::Shaded(shading) => {
                let staged = self.stage_shading(memory, shading, depth_map)?;
                (shading.primitives.count(), (0, 0), Some(staged), self.vertex_stage(shading, &staged.layout))
            }
        };
        let topology = match draw.geometry {
            Geometry::Shaded(shading) => shading.primitives.topology(),
            Geometry::Placed { .. } => vk::PrimitiveTopology::TRIANGLE_LIST,
        };


        let r = draw.registers;
        let mut block = std::mem::take(&mut self.uniforms);
        let words = &mut block.words;
        words.clear();
        for base in STAGE_REGISTERS {
            words.extend([r[base], r[base + 1], r[base + 2], r[base + 3], r[base + 4], 0, 0, 0]);
        }
        let texture_config = (r[REG_TEXTURE_CONFIG] & !7) | enabled;
        words.extend([r[REG_UPDATE_BUFFER], r[REG_BUFFER_COLOR], r[REG_ALPHA_TEST], texture_config]);
        // a texture drawn into a squeezed buffer is read at half its u, where the left half
        // holds it, 0 standing for 1
        let u_scales: [u32; 3] = std::array::from_fn(|unit| {
            let source = draw.textures[unit].as_ref().and_then(|bound| bound.drawn).and_then(|drawn| self.texture_source(&drawn));
            if source.is_some_and(|(i, _)| self.squeezed(i)) { 0.5f32.to_bits() } else { 0 }
        });
        for (unit, base) in TEXTURE_UNIT_BASES.into_iter().enumerate() {
            words.extend([r[base + 2], r[base], u_scales[unit], direct[unit]]);
        }
        // gas, see GAS_* in raster.frag
        let gas_flags = draw.gas.map_or(0, |gas| 16 | gas.function << 8 | (enabled >> 2 & 1) << 7)
            | draw.gas_shade.map_or(0, |shade| 32 | (shade.cut as u32) << 6 | (shade.unit as u32) << 10);
        let depth_flags = depth_map.w_buffer as u32 | (shaded.is_some() as u32) << 1 | gas_flags;
        // the depth map goes thru the viewport where it fits,
        // and what the CPU placed carries its depth in its position,
        // so the fragment shader leaves depth alone and the GPU skips what's hidden b4 shading it
        // a w buffer isn't linear on the screen, the fragment shader works that out like b4
        let mapped = (depth_map.offset, depth_map.offset - depth_map.scale);
        let (writes_depth, depth_range) = match draw.geometry {
            _ if depth_map.w_buffer => (true, (0.0, 1.0)),
            Geometry::Placed { .. } => (false, (0.0, 1.0)),
            Geometry::Shaded(_) if [mapped.0, mapped.1].iter().all(|d| (0.0..=1.0).contains(d)) => (false, mapped),
            Geometry::Shaded(_) => (true, (0.0, 1.0)),
        };
        words.extend([depth_flags, draw.lighting.is_some() as u32, depth_map.scale.to_bits(), depth_map.offset.to_bits()]);
        match draw.lighting {
            Some(lighting) => lighting.pack(words),
            None => words.resize(UNIFORM_WORDS - PROCTEX_WORDS - FOG_WORDS, 0),
        }
        let procedural = [
            proctex::REG_CONFIG,
            proctex::REG_CONFIG + 1,
            proctex::REG_CONFIG + 2,
            proctex::REG_CONFIG + 3,
            proctex::REG_CONFIG + 4,
            proctex::REG_CONFIG + 5,
        ];
        words.extend(procedural.map(|register| r[register]));
        words.extend([0, 0]);
        let gas_factor = draw.gas.map(|gas| gas.scale).or(draw.gas_shade.map(|shade| shade.attenuation)).unwrap_or(0.0);
        // how big the target is, for a gas draw to find its pixel in the depth buffer's copy, and how much of it lies above that
        let across = draw.width * self.surfaces[color].scale_x(self.surface_scale(color), self.gpu_tile_ops);
        let down = draw.height * self.surface_scale(color);
        words.extend([r[fog::REG_COLOR], gas_factor.to_bits(), across | down << 16, raise as u32 * self.surface_scale(color)]);
        let uniform_offset = self.stage_block(&mut block, UNIFORM_SIZE, self.uniform_alignment);
        self.uniforms = block;
        let uniform_offset = uniform_offset?;

        // what the draw may change
        let color_mask = if r[REG_COLOR_BUFFER_WRITE] != 0 { (r[REG_DEPTH_COLOR_MASK] >> 8) & 0xF } else { 0 };
        let mask = r[REG_DEPTH_COLOR_MASK];
        let writable = r[REG_DEPTH_STENCIL_WRITE] != 0;
        let depth_test = mask & 1 != 0;
        let depth_write = writable && mask & (1 << 12) != 0;
        // the stencil's ops apply w/ its test's bit clear too, the test then always passing, see Stencil::read
        let stencil_test = draw.depth.is_some_and(|(_, bytes)| bytes == 4) && super::Stencil::read(r, writable).is_some();
        let stencil_compare = match r[REG_STENCIL_TEST] & 1 {
            0 => r[REG_STENCIL_TEST] & !0x70 | 0x10,
            _ => r[REG_STENCIL_TEST],
        };
        // only the bits compile_pipeline reads, so draws that differ elsewhere share a pipeline
        let blend = (r[REG_COLOR_OPERATION] & 0x100 != 0).then_some(r[REG_BLEND_FUNC] & 0xFFFF_0707);
        let mut logic_op = LogicOp::read(r);
        let mut color_mask = color_mask;
        if !self.logic_ops {
            // w/o logic ops a draw that keeps the colors can still just not write them
            if logic_op == Some(LogicOp::Noop) {
                color_mask = 0;
            }
            logic_op = None;
        }
        let (blend, drawn_mask, logic_op) = kept_colors(blend, color_mask, logic_op, self.loses_depth);
        // only the bits the shader reads, so draws that differ elsewhere share a pipeline
        let mut fragment = [0u32; FRAGMENT_CONSTANTS];
        for (i, base) in STAGE_REGISTERS.into_iter().enumerate() {
            fragment[i] = r[base] & 0x0FFF_0FFF;
            fragment[6 + i] = r[base + 1] & 0x0077_7FFF;
            fragment[12 + i] = r[base + 2] & 0x000F_000F;
            fragment[18 + i] = r[base + 4] & 0x0003_0003;
        }
        fragment[24] = r[REG_UPDATE_BUFFER] & 0xFF00;
        // experiments 512 (no texture sampling) and 1024 (no fragment lighting), for measuring
        let shading_experiment = crate::EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed);
        let projected0 = (((r[TEXTURE_UNIT_BASES[0] + 2] >> 28) & 7) == 3) as u32;
        fragment[25] = if shading_experiment & 512 != 0 { 0 } else { (texture_config & 0x2707) | (projected0 << 14) };
        // lighting on, and its shape (B05), so the light loop and the lookups compile away.
        // experiment 131072 leaves the shape out (on alone, as before), for A/B measurements
        if let Some(lighting) = draw.lighting.filter(|_| shading_experiment & 1024 == 0) {
            (fragment[26], fragment[30]) = if shading_experiment & 131072 != 0 { (1, 0) } else { lighting.shape() };
        }
        // experiment 256: alpha-tested draws compiled without the test (no discard)
        fragment[27] = if shading_experiment & 256 != 0 { 0 } else { r[REG_ALPHA_TEST] & 0x71 };
        fragment[28] = depth_flags | ((writes_depth as u32) * WRITES_DEPTH) | ((draw.fog as u32) << 3);
        // Keep the active depth attachment open when drawing without depth/stencil into the same color surface
        // so mobile TBDR GPUs do not split the render pass and flush/reload GMEM tiles mid-frame.
        let render_depth = match (depth, self.rendering) {
            (None, Some((active_color, Some(active_depth)))) if real && !twin && !self.uploads && active_color == color => {
                Some(active_depth)
            }
            _ => depth,
        };
        let samples = if self.samples == 1 { 1 } else { self.samples_into(color, render_depth, draw, depth_write, replaces, (left, bottom, right, top)) };
        // what stands in for a translated program's pipeline (the interpreter) has the program staged and bound anyway
        // what's dynamic gets set below instead of held by the pipeline
        let dynamic = self.dynamic;
        let key = PipelineKey {
            blend: blend.filter(|_| !dynamic.blend),
            logic_op: logic_op.filter(|_| !dynamic.logic_op),
            mask: if dynamic.blend { 0xF } else { drawn_mask },
            depth: render_depth.is_some(),
            samples,
            vertex,
            fragment,
        };
        let pipeline = self.pipeline_for(key, translating)?;

        self.mark(Work::Draw, false);
        if self.uploads {
            self.end_rendering();
            self.barrier();
            self.uploads = false;
        }
        if real && (self.twin_reads.contains(&color) || depth.is_some_and(|depth| self.twin_reads.contains(&depth))) {
            // a twin draw waiting samples this surface as it is now
            self.end_rendering();
        }
        if real {
            let needs_clear = self.surfaces[color].pending_clear[0].is_some()
                || render_depth.is_some_and(|d| self.surfaces[d].pending_clear[0].is_some());
            let elsewhere = samples > 1 && self.draw_area != self.rendering_area;
            if self.rendering != Some((color, render_depth)) || self.rendering_samples != samples || elsewhere || needs_clear {
                self.end_rendering();
                self.barrier();
                self.begin_rendering(color, render_depth, samples);
            }
            if color_mask != 0 {
                self.surfaces[color].drew_rect(rows, (dirty_left as u32, dirty_right as u32));
                self.surfaces[color].guard_writes(memory);
                self.overdrawn(color, rows, depth);
            }
            if let Some(depth) = depth {
                if depth_write || (stencil_test && writable) {
                    self.surfaces[depth].drew_rect(rows, (dirty_left as u32, dirty_right as u32));
                    self.overdrawn(depth, rows, Some(color));
                    // only depth, titles read it to tell what's in view
                    // Super Mario 3D Land reads small color buffers back on loading a course and stalls on what
                    // the GPU drew there, it goes on w/ them as memory holds them
                    self.surfaces[depth].guard(memory);
                    self.surfaces[depth].guard_writes(memory);
                }
            }
        }
        if twin {
            if color_mask != 0 {
                self.surfaces[color].twin_changed();
            }
            if let Some(depth) = depth.filter(|_| depth_write || (stencil_test && writable)) {
                self.surfaces[depth].twin_changed();
            }
        }

        // an upside down buffer has the window's rows run from its top,
        // a viewport of negative height flipping clip space,
        // and the triangles that flips cull like they would right side up
        // the CPU placed its vertices that way already
        let flip = super::upside_down(draw.registers) && matches!(draw.geometry, Geometry::Shaded(_));
        // where the PICA's viewport puts clip space for what the GPU shades, the whole target for what the CPU placed on it
        let (x, y, viewport_width, viewport_height) = match draw.geometry {
            Geometry::Shaded(shading) if flip => {
                let (x, y, width, viewport_height) = shading.viewport;
                (x, height - y, width, -viewport_height)
            }
            Geometry::Shaded(shading) => shading.viewport,
            Geometry::Placed { .. } => (0.0, 0.0, width, height),
        };
        let y = y + raise as f32;
        let cull = match draw.geometry {
            Geometry::Shaded(shading) if shading.cull == 1 && !flip => vk::CullModeFlags::FRONT,
            Geometry::Shaded(shading) if shading.cull != 0 && !flip => vk::CullModeFlags::BACK,
            Geometry::Shaded(shading) if shading.cull == 1 => vk::CullModeFlags::BACK,
            Geometry::Shaded(shading) if shading.cull != 0 => vk::CullModeFlags::FRONT,
            _ => vk::CullModeFlags::NONE,
        };
        let scale = self.surface_scale(color);
        let sx = self.surfaces[color].scale_x(scale, self.gpu_tile_ops);
        let experiment = crate::EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed);
        let skip = experiment != 0
            && ((experiment & 1 != 0 && r[REG_ALPHA_TEST] & 1 != 0)
                || (experiment & 4 != 0 && r[REG_COLOR_OPERATION] & 0x100 != 0)
                || (experiment & 8 != 0 && depth.is_some()));
        if let Some(timing) = self.timing.as_mut() {
            let (early, reads) = fragment_shortcuts(&fragment);
            let class = (fragment[27] & 1 != 0, fragment[26] != 0, early, reads, fragment[25] & 0x407);
            let sample: [u32; 18] = std::array::from_fn(|i| fragment[i]);
            timing.shortcuts.entry(class).or_insert((0, sample)).0 += 1;
            if let Some(lighting) = draw.lighting {
                *timing.lightings.entry(lighting.summary()).or_default() += 1;
            }
        }
        if let (Some(timing), Geometry::Placed { vertices, indices }) = (self.timing.as_mut(), draw.geometry) {
            let area: f64 = indices
                .chunks_exact(3)
                .map(|t| {
                    let (a, b, c) = (&vertices[t[0] as usize], &vertices[t[1] as usize], &vertices[t[2] as usize]);
                    (((b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y)) as f64).abs() * 0.5
                })
                .sum::<f64>()
                * sx as f64
                * scale as f64;
            let class = (r[REG_ALPHA_TEST] & 1 != 0, blend.is_some(), fragment[25] & 0x407, fragment[26] != 0);
            let entry = timing.areas.entry(class).or_default();
            entry.0 += 1;
            entry.1 += (indices.len() / 3) as u64;
            entry.2 += area;
        }
        // a draw into a squeezed buffer goes into its left half, see squeezed
        let squeeze = if self.squeezed(color) { 2 } else { 1 };
        let recorded = Recorded {
            samples,
            skip,
            color,
            depth,
            pipeline,
            viewport: vk::Viewport {
                x: x * sx as f32 / squeeze as f32,
                y: y * scale as f32,
                width: viewport_width * sx as f32 / squeeze as f32,
                height: viewport_height * scale as f32,
                min_depth: depth_range.0,
                max_depth: depth_range.1,
            },
            // experiments 4096 (every draw to one pixel) and 8192 (to its left half): what is
            // left without the fragments, and whether the time follows them
            scissor: match experiment & (4096 | 8192) {
                0 => vk::Rect2D {
                    offset: vk::Offset2D { x: left * sx as i32 / squeeze, y: bottom * scale as i32 },
                    extent: vk::Extent2D { width: (right - left) as u32 * sx / squeeze as u32, height: (top - bottom) as u32 * scale },
                },
                e if e & 4096 != 0 => vk::Rect2D { offset: vk::Offset2D { x: left * sx as i32, y: bottom * scale as i32 }, extent: vk::Extent2D { width: 1, height: 1 } },
                _ => vk::Rect2D {
                    offset: vk::Offset2D { x: left * sx as i32, y: bottom * scale as i32 },
                    extent: vk::Extent2D { width: ((right - left) as u32 * sx / 2).max(1), height: (top - bottom) as u32 * scale },
                },
            },
            cull,
            // w/ the test off the PICA still writes depth, Vulkan only does that while testing
            depth_test: depth.is_some() && (depth_test || depth_write),
            depth_compare: if depth_test { COMPARES[((mask >> 4) & 7) as usize] } else { vk::CompareOp::ALWAYS },
            // experiment 64: alpha-tested draws keep their depth test but write no depth
            depth_write: depth.is_some() && depth_write && !(experiment & 64 != 0 && r[REG_ALPHA_TEST] & 1 != 0),
            stencil_test,
            stencil: (stencil_compare, r[REG_STENCIL_OP]),
            writable,
            blend_constants: r[REG_BLEND_COLOR].to_le_bytes().map(|c| c as f32 / 255.0),
            blend,
            color_mask: drawn_mask,
            logic_op,
            views,
            samplers,
            uniforms: uniform_offset,
            tables,
            shaded,
            placed: (vertex_offset, index_offset),
            count: vertex_count as u32,
            topology,
        };
        if real {
            self.record(&recorded);
        }
        if twin {
            self.twin_draws.push(Recorded { views: twin_views, ..recorded });
        }
        Ok(())
    }

    /// records a draw inside the rendering into its buffers or their twins
    fn record(&mut self, recorded: &Recorded) {
        let r = recorded;
        let image_infos: [[vk::DescriptorImageInfo; 1]; 3] = std::array::from_fn(|unit| {
            [vk::DescriptorImageInfo::default()
                .sampler(r.samplers[unit])
                .image_view(r.views[unit])
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
        });
        let uniform_info = [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(r.uniforms).range(UNIFORM_SIZE)];
        let tables_info = [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(r.tables).range(TABLES_SIZE)];
        let vertex_infos = r.shaded.map(|staged| {
            let mut infos = staged
                .ranges
                .map(|(offset, range)| [vk::DescriptorBufferInfo::default().buffer(self.ring.buffer).offset(offset).range(range)]);
            // the inputs, the heap's or the ring's
            if staged.kept {
                infos[2][0] = infos[2][0].buffer(self.heap.buffer);
            }
            infos
        });
        // what each binding takes, the ones a draw the CPU placed lacks left as they were
        let mut bound: [Option<[u64; 3]>; BINDINGS] = [None; BINDINGS];
        for (slot, (&view, &sampler)) in bound.iter_mut().zip(r.views.iter().zip(&r.samplers)) {
            *slot = Some([vk::Handle::as_raw(view), vk::Handle::as_raw(sampler), 0]);
        }
        bound[3] = Some([vk::Handle::as_raw(self.ring.buffer), r.uniforms, UNIFORM_SIZE]);
        bound[4] = Some([vk::Handle::as_raw(self.ring.buffer), r.tables, TABLES_SIZE]);
        if let Some(infos) = &vertex_infos {
            for (slot, [info]) in bound[5..].iter_mut().zip(&infos[..3]) {
                *slot = Some([vk::Handle::as_raw(info.buffer), info.offset, info.range]);
            }
        }
        // a set holds only what it was written, so without pushes a change writes every binding
        // the draw has, and forgets the ones it lacks
        if !self.pushes && bound.iter().zip(&self.pushed).any(|(key, pushed)| key.is_some() && key != pushed) {
            self.pushed = [None; BINDINGS];
        }
        let mut writes = [vk::WriteDescriptorSet::default(); BINDINGS];
        let mut count = 0;
        let push_all = self.push_all;
        for (binding, (key, pushed)) in bound.into_iter().zip(self.pushed.iter_mut()).enumerate() {
            if key.is_none() || (!push_all && key == *pushed) {
                continue;
            }
            *pushed = key;
            let write = vk::WriteDescriptorSet::default().dst_binding(binding as u32);
            writes[count] = match (binding, &vertex_infos) {
                (0..=2, _) => write.descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&image_infos[binding]),
                (3, _) => write.descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&uniform_info),
                (4, _) => write.descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&tables_info),
                (6, Some(infos)) => write.descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&infos[1]),
                (_, Some(infos)) => write.descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&infos[binding - 5]),
                (_, None) => unreachable!("bound only for a draw the GPU shades"),
            };
            count += 1;
        }
        let writes = &writes[..count];
        let commands = self.commands;
        let face = vk::StencilFaceFlags::FRONT_AND_BACK;
        let (test, op) = r.stencil;
        let stencil_op = |raw: u32| vk::StencilOp::from_raw((raw & 7) as i32);
        let v = r.viewport;
        let (offset, extent) = (r.scissor.offset, r.scissor.extent);
        let set = Set {
            pipeline: Some(r.pipeline),
            viewport: Some([v.x, v.y, v.width, v.height, v.min_depth, v.max_depth].map(f32::to_bits)),
            cull: Some(r.cull),
            topology: Some(r.topology),
            scissor: Some([offset.x, offset.y, extent.width as i32, extent.height as i32]),
            depth_test: Some(r.depth_test),
            depth_compare: Some(r.depth_compare),
            depth_write: Some(r.depth_write),
            stencil: Some((r.stencil_test, test, op, r.writable)),
            blend_constants: Some(r.blend_constants.map(f32::to_bits)),
            blend: Some((r.blend, r.color_mask)),
            logic_op: Some(r.logic_op),
        };
        let last = std::mem::replace(&mut self.set, set);
        // safe bc we're recording inside rendering, w/ everything the draw reads staged in the ring and every image in the layout it's sampled in
        unsafe {
            let device = &self.device;
            if last.pipeline != set.pipeline {
                device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::GRAPHICS, r.pipeline);
            }
            if last.viewport != set.viewport {
                device.cmd_set_viewport(commands, 0, &[r.viewport]);
            }
            if last.cull != set.cull {
                device.cmd_set_cull_mode(commands, r.cull);
            }
            if last.topology != set.topology {
                device.cmd_set_primitive_topology(commands, r.topology);
            }
            if last.scissor != set.scissor {
                device.cmd_set_scissor(commands, 0, &[r.scissor]);
            }
            if last.depth_test != set.depth_test {
                device.cmd_set_depth_test_enable(commands, r.depth_test);
            }
            if last.depth_compare != set.depth_compare {
                device.cmd_set_depth_compare_op(commands, r.depth_compare);
            }
            if last.depth_write != set.depth_write {
                device.cmd_set_depth_write_enable(commands, r.depth_write);
            }
            if last.stencil != set.stencil {
                device.cmd_set_stencil_test_enable(commands, r.stencil_test);
                device.cmd_set_stencil_op(
                    commands,
                    face,
                    stencil_op(op),
                    stencil_op(op >> 8),
                    stencil_op(op >> 4),
                    COMPARES[((test >> 4) & 7) as usize],
                );
                device.cmd_set_stencil_compare_mask(commands, face, (test >> 24) & 0xFF);
                device.cmd_set_stencil_write_mask(commands, face, if r.writable { (test >> 8) & 0xFF } else { 0 });
                device.cmd_set_stencil_reference(commands, face, (test >> 16) & 0xFF);
            }
            if last.blend_constants != set.blend_constants {
                device.cmd_set_blend_constants(commands, &r.blend_constants);
            }
            if let Some(state) = &self.blend_state {
                if last.blend != set.blend {
                    state.cmd_set_color_blend_enable(commands, 0, &[r.blend.is_some().into()]);
                    state.cmd_set_color_blend_equation(commands, 0, &[blend_equation(r.blend.unwrap_or(0))]);
                    state.cmd_set_color_write_mask(commands, 0, &[vk::ColorComponentFlags::from_raw(r.color_mask)]);
                }
                if let Some(ops) = self.logic_op_state.as_ref().filter(|_| last.logic_op != set.logic_op) {
                    state.cmd_set_logic_op_enable(commands, r.logic_op.is_some());
                    ops.cmd_set_logic_op(commands, r.logic_op.map_or(vk::LogicOp::COPY, self::logic_op));
                }
            }
            if !writes.is_empty() {
                if let Err(error) = self.bind_descriptors(commands, vk::PipelineBindPoint::GRAPHICS, self.layout, writes) {
                    // drawn with another draw's descriptors would be wrong: left out, and the
                    // batch fails
                    self.unbound.get_or_insert(error);
                    return;
                }
            }
            let device = &self.device;
            self.draws += 1;
            if let Some(target) = self.timing.as_ref().and_then(|timing| timing.current_target) {
                if let Some(timing) = &mut self.timing {
                    timing.per_target.entry(target).or_default().2 += 1;
                    *timing.vertices.entry(target).or_default() += r.count as u64;
                }
            }
            match vertex_infos {
                _ if r.skip => {}
                Some(infos) => match r.shaded.and_then(|staged| staged.index_type) {
                    Some(index_type) => {
                        device.cmd_bind_index_buffer(commands, self.ring.buffer, infos[3][0].offset, index_type);
                        device.cmd_draw_indexed(commands, r.count, 1, 0, 0, 0);
                    }
                    None => device.cmd_draw(commands, r.count, 1, 0, 0),
                },
                None => {
                    device.cmd_bind_vertex_buffers(commands, 0, &[self.ring.buffer], &[r.placed.0]);
                    device.cmd_bind_index_buffer(commands, self.ring.buffer, r.placed.1, vk::IndexType::UINT32);
                    device.cmd_draw_indexed(commands, r.count, 1, 0, 0, 0);
                }
            }
        }
    }

    /// Record the original standalone clear, with ordering before and after it.
    /// Callers close rendering first. A clear can outlive the batch it was asked in (see
    /// submit), so this begins one when none is recording.
    fn materialize_clear(&mut self, index: usize, twin: bool) {
        if self.surfaces[index].pending_clear[usize::from(twin)].is_none() {
            return;
        }
        if let Err(error) = self.begin() {
            log::error!("the GPU could not clear a buffer, {error}");
            return;
        }
        let Some(clear) = self.surfaces[index].pending_clear[usize::from(twin)].take() else { return };
        count_clear(0, &self.surfaces[index], self.surface_scale(index));
        self.barrier();
        self.mark(Work::Fill, false);
        let s = &mut self.surfaces[index];
        let halved = s.halved;
        let image = match twin {
            true => s.twin.as_mut().expect("pending twin image"),
            false => s.half.as_mut().filter(|_| halved).unwrap_or(&mut s.image),
        };
        transition_image(&self.device, self.commands, &mut self.barriers, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let image = image.image;
        let aspect = match clear {
            PendingClear::Color(_) => vk::ImageAspectFlags::COLOR,
            PendingClear::Depth(_) => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        };
        let range = [vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(1).layer_count(1)];
        // SAFETY: recording outside rendering; this physical image is in TRANSFER_DST_OPTIMAL.
        unsafe {
            match clear {
                PendingClear::Color(value) => self.device.cmd_clear_color_image(self.commands, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &value, &range),
                PendingClear::Depth(value) => self.device.cmd_clear_depth_stencil_image(self.commands, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &value, &range),
            }
        }
        self.drawn_image_mut(index, twin).samples_hold = SamplesHold::Clear(clear, self.drawn_size(index, twin).into());
        self.unfenced = true;
        self.uploads = true;
    }

    /// clears waiting on the surfaces (or twins) whose images are these, as materialize_clears does
    /// for all of them.
    fn materialize_clears_of(&mut self, images: &[vk::Image]) {
        let waiting: Vec<(usize, bool)> = self
            .surfaces
            .iter()
            .enumerate()
            .flat_map(|(i, s)| {
                let real = (s.pending_clear[0].is_some() && images.contains(&s.image.image)).then_some((i, false));
                let twin = (s.pending_clear[1].is_some() && s.twin.as_ref().is_some_and(|t| images.contains(&t.image))).then_some((i, true));
                [real, twin]
            })
            .flatten()
            .collect();
        if waiting.is_empty() {
            return;
        }
        self.end_rendering();
        for (index, twin) in waiting {
            self.materialize_clear(index, twin);
        }
    }

    fn materialize_clears(&mut self) {
        if !self.surfaces.iter().any(|s| s.pending_clear.iter().any(Option::is_some)) { return; }
        self.end_rendering();
        for index in 0..self.surfaces.len() {
            self.materialize_clear(index, false);
            self.materialize_clear(index, true);
        }
    }

    fn attachment_clear(&mut self, view: vk::ImageView, extent: vk::Extent2D) -> Option<PendingClear> {
        let (index, twin) = self.surfaces.iter().enumerate().find_map(|(i, s)| {
            if s.image.view == view || s.half.as_ref().is_some_and(|h| s.halved && h.view == view) { Some((i, false)) }
            else if s.twin.as_ref().is_some_and(|t| t.view == view) { Some((i, true)) }
            else { None }
        })?;
        let (s, scale) = (&self.surfaces[index], self.surface_scale(index));
        if extent.width != s.width * s.scale_x(scale, self.gpu_tile_ops) || extent.height != s.height * scale {
            self.materialize_clear(index, twin);
            self.barrier();
            return None;
        }
        let clear = self.surfaces[index].pending_clear[usize::from(twin)].take();
        if clear.is_some() {
            count_clear(1, &self.surfaces[index], scale);
        }
        clear
    }

    /// the samples a pixel of the rendering a draw goes into has. more than one only for a buffer that a screen is
    /// transferred from, itself or by way of another, and models are drawn into, so what titles draw to read again
    /// (shadow maps, reflections, buffers of numbers) stays as exact as with anti-aliasing off. both are known from
    /// the pictures before, as a rendering can't change its samples: the first picture of a scene has the edges it
    /// would have without.
    /// it covers what of the buffers the samples can start with, and has to hold the rectangle of the window drawn into.
    fn samples_into(
        &mut self,
        color: usize,
        depth: Option<usize>,
        draw: &Draw,
        depth_write: bool,
        replaces: Replaces,
        (left, bottom, right, top): (i32, i32, i32, i32),
    ) -> u32 {
        if draw.depth.is_some() && depth_write && draws_model(draw) {
            self.surfaces[color].modelled = self.batch;
        }
        // or as a picture over all of it, drawn with two triangles. a shadow map is read by models
        if !depth_write && draws_picture(draw) && self.lately(self.surfaces[color].transferred) {
            for drawn in draw.textures.iter().flatten().filter_map(|bound| bound.drawn) {
                if let Some((source, _)) = self.texture_source(&drawn) {
                    let (from, into) = (&self.surfaces[source], &self.surfaces[color]);
                    if source != color && from.width >= into.width && from.height >= into.height {
                        self.surfaces[source].transferred = self.batch;
                    }
                }
            }
        }
        let whole = vk::Rect2D::from(self.drawn_size(color, false));
        let scale = self.surface_scale(color);
        let sx = self.surfaces[color].scale_x(scale, self.gpu_tile_ops);
        let drawn = vk::Rect2D {
            offset: vk::Offset2D { x: left * sx as i32, y: bottom * scale as i32 },
            extent: vk::Extent2D { width: (right - left) as u32 * sx, height: (top - bottom) as u32 * scale },
        };
        let clearing = [Some(color), depth].into_iter().flatten().any(|index| self.surfaces[index].pending_clear[0].is_some());
        let goes_on = self.rendering == Some((color, depth)) && !clearing && (self.rendering_samples == 1 || holds(self.rendering_area, drawn));
        let samples = if goes_on {
            self.draw_area = self.rendering_area;
            self.rendering_samples
        } else {
            // samples can start anew where the draw leaves nothing of what a buffer held. Echoes fills half of its scene's
            // buffer, then draws a rectangle over all of it
            for (index, replaced) in [(Some(color), replaces.color), (depth, replaces.depth)] {
                if let Some(index) = index.filter(|&index| replaced && self.surfaces[index].pending_clear[0].is_none()) {
                    let clear = PendingClear::new(self.surfaces[index].kind, &[0; 4]);
                    self.drawn_image_mut(index, false).samples_hold = SamplesHold::Clear(clear, whole);
                }
            }
            // or at the start of a picture as what the buffers' pixels hold. Kirby: Triple Deluxe never clears its
            // buffers, it draws each picture's background over the one before. within a picture a depth of one sample
            // would keep a model drawn again over itself from its edges
            for index in [Some(color), depth].into_iter().flatten() {
                let s = &self.surfaces[index];
                let hold = self.drawn_image_ref(index, false).samples_hold;
                let own = index == color && s.image.samples_of_one;
                if !own && !s.begun && s.pending_clear[0].is_none() && matches!(hold, SamplesHold::Nothing(_) | SamplesHold::Dropped) {
                    self.surfaces[index].samples_asked = self.batch;
                    self.drawn_image_mut(index, false).samples_hold = SamplesHold::Pixels;
                }
            }
            self.draw_area = whole;
            let mut why = self.unsmoothed(color, depth, drawn);
            for index in [Some(color), depth].into_iter().flatten() {
                if matches!(self.drawn_image_ref(index, false).samples_hold, SamplesHold::Pixels) {
                    if why.is_none() {
                        why = self.spread(index).inspect_err(|error| log::warn!("a buffer is drawn without its edges smoothed, {error}")).err().map(|_| "not spread");
                    }
                    if why.is_some() {
                        self.drawn_image_mut(index, false).samples_hold = SamplesHold::Nothing("drawn without");
                    }
                }
            }
            self.rendering_why = why.unwrap_or("smoothed");
            if self.rendering_why == "smoothed" { self.samples } else { 1 }
        };
        if let Some(timing) = &mut self.timing {
            let s = &self.surfaces[color];
            if draw.depth.is_some() && draws_model(draw) {
                *timing.smoothed.entry((s.addr, s.width, s.height, self.rendering_why)).or_default() += 1;
            }
            for drawn in draw.textures.iter().flatten().filter_map(|bound| bound.drawn) {
                *timing.reads.entry((drawn.addr, s.addr, !draws_model(draw))).or_default() += 1;
            }
        }
        if let Some(depth) = depth.filter(|_| draw.depth.is_some() && depth_write) {
            self.surfaces[depth].depth_drawn = self.surfaces[color].addr;
        }
        [Some(color), depth].into_iter().flatten().for_each(|index| self.surfaces[index].begun = true);
        samples
    }

    /// starts the samples of a buffer as what its pixels hold, in a rendering of their own.
    // ponytail: the stencils start as 0, a title that goes on with the picture before's would need stencil export
    fn spread(&mut self, index: usize) -> Result<(), String> {
        let depth = matches!(self.surfaces[index].kind, Kind::Depth(_));
        if self.spread[usize::from(depth)].is_none() {
            let (spirv, format): (&[u8], _) = match depth {
                false => (include_bytes!("../../shaders/spread.frag.spv"), COLOR_FORMAT),
                true => (include_bytes!("../../shaders/spread_depth.frag.spv"), self.depth_format),
            };
            self.spread[usize::from(depth)] = Some(self.full_screen(spirv, 0, format, self.samples)?);
        }
        let Some(&Compute { layout, pipeline, .. }) = self.spread[usize::from(depth)].as_ref() else { unreachable!("made above") };
        let sampler = self.sampler(Filtering::OFF)?;
        self.end_rendering();
        self.barrier();
        let extent = self.drawn_size(index, false);
        let attached = if depth { vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL } else { vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL };
        let (device, commands, mut barriers) = (self.device.clone(), self.commands, 0);
        let image = self.drawn_image_mut(index, false);
        transition_image(&device, commands, &mut barriers, image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        let pixels = image.aspect_views.map_or(image.view, |[depth, _]| depth);
        let samples = image.samples.as_mut().ok_or("a buffer without its samples")?;
        transition_image(&device, commands, &mut barriers, samples, attached);
        let into = samples.view;
        self.barriers += barriers;
        let infos = [vk::DescriptorImageInfo::default().sampler(sampler).image_view(pixels).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let writes = [vk::WriteDescriptorSet::default().dst_binding(0).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&infos)];
        self.bind_descriptors(self.commands, vk::PipelineBindPoint::GRAPHICS, layout, &writes)?;
        let area = vk::Rect2D::from(extent);
        let attachment = [vk::RenderingAttachmentInfo::default().image_view(into).image_layout(attached).load_op(vk::AttachmentLoadOp::CLEAR).store_op(vk::AttachmentStoreOp::STORE)];
        let mut rendering = vk::RenderingInfo::default().render_area(area).layer_count(1);
        rendering = match depth {
            false => rendering.color_attachments(&attachment),
            true => rendering.depth_attachment(&attachment[0]).stencil_attachment(&attachment[0]),
        };
        let viewport = vk::Viewport { x: 0.0, y: 0.0, width: extent.width as f32, height: extent.height as f32, min_depth: 0.0, max_depth: 1.0 };
        // SAFETY: recording, outside rendering, with the image in the layout to sample it and its samples in theirs
        unsafe {
            self.device.cmd_begin_rendering(self.commands, &rendering);
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.device.cmd_set_viewport(self.commands, 0, &[viewport]);
            self.device.cmd_set_scissor(self.commands, 0, &[area]);
            self.device.cmd_draw(self.commands, 3, 1, 0, 0);
            self.device.cmd_end_rendering(self.commands);
        }
        self.unfenced = true;
        self.renderings += 1;
        self.set = Set::default();
        compute_pushed(&mut self.pushed);
        self.drawn_image_mut(index, false).samples_hold = SamplesHold::Drawn(area);
        Ok(())
    }

    /// notes the buffers a copy brings to a screen, for samples_into: out of the tiled rows it reads, into tiled ones a
    /// screen's picture comes from, or none for the screen's own. the scene can be drawn in a buffer apart, Echoes draws
    /// its twice as wide and has it made smaller over the start of itself. noted whether the GPU or the CPU copies it.
    /// takes the address and length of both, and their widths where the copy has them.
    pub(crate) fn copied(&mut self, input: (u32, u32), output: Option<(u32, u32)>, widths: Option<(u32, u32)>) {
        if self.samples == 1 {
            return;
        }
        let within = |s: &Surface, (addr, len): (u32, u32), width: Option<u32>| {
            !s.retired && s.tiled && matches!(s.kind, Kind::Color(_)) && s.overlaps(addr, len) && width.is_none_or(|width| width == s.width)
        };
        if output.is_none_or(|output| self.surfaces.iter().any(|s| self.lately(s.transferred) && within(s, output, widths.map(|w| w.1)))) {
            let batch = self.batch;
            let mut shown = Vec::new();
            for s in self.surfaces.iter_mut().filter(|s| within(s, input, widths.map(|w| w.0))) {
                (s.transferred, s.begun) = (batch, false);
                shown.push(s.addr);
            }
            self.surfaces.iter_mut().filter(|s| matches!(s.kind, Kind::Depth(_)) && shown.contains(&s.depth_drawn)).for_each(|s| s.begun = false);
        }
    }

    /// what keeps a rendering about to begin from more than one sample a pixel, see samples_into
    /// draw_area comes down to what the samples can start with
    fn unsmoothed(&mut self, color: usize, depth: Option<usize>, drawn: vk::Rect2D) -> Option<&'static str> {
        let lately = |batch: u64| self.lately(batch);
        let s = &self.surfaces[color];
        // the driver starts and ends the samples as the buffer's one pixel, else they are kept beside it
        let own = s.image.samples_of_one;
        let never = [
            (!lately(s.modelled), "no models"),
            (!lately(s.transferred), "not shown"),
            (!s.image.multisampled, "too large"),
            (own && depth.is_none(), "no depth"),
            (!own && self.twins, "in between"),
        ];
        if let Some((_, why)) = never.into_iter().find(|(is, _)| *is) {
            return Some(why);
        }
        let addr = s.addr;
        let color_lost = if own { None } else { self.lost(color, drawn) };
        let mut depth_lost = None;
        if let Some(depth) = depth {
            // a model drawn again over itself passes the test only where the depth is the same, for each sample. Pokemon
            // draws its normals into another buffer first, for the outlines, so that one counts as a screen's too. from
            // the next picture on this one is multisampled then
            let first = self.surfaces[depth].depth_drawn;
            if first != 0 && first != addr {
                let batch = self.batch;
                if let Some(first) = self.surfaces.iter_mut().find(|o| !o.retired && o.addr == first && matches!(o.kind, Kind::Color(_))) {
                    first.transferred = batch;
                }
            }
            depth_lost = self.lost(depth, drawn);
        }
        color_lost.or(depth_lost)
    }

    /// what keeps a multisampled rendering of a rectangle from going on with what a buffer holds, which it can with a clear or
    /// with the samples of one before. those are stored from now on, which they are only where a title lately went on with them
    fn lost(&mut self, index: usize, drawn: vk::Rect2D) -> Option<&'static str> {
        if self.surfaces[index].pending_clear[0].is_none() {
            let hold = self.drawn_image_ref(index, false).samples_hold;
            if matches!(hold, SamplesHold::Dropped | SamplesHold::Drawn(_)) {
                self.surfaces[index].samples_asked = self.batch;
            }
            let why = match hold {
                SamplesHold::Nothing(why) => Some(why),
                SamplesHold::Dropped => Some("not stored"),
                SamplesHold::Pixels => None,
                SamplesHold::Clear(_, held) | SamplesHold::Drawn(held) => {
                    self.draw_area = shared(self.draw_area, held);
                    (!holds(held, drawn)).then_some("smaller")
                }
            };
            if why.is_some() {
                return why;
            }
        }
        (!self.made_samples(index, false)).then_some("no memory")
    }

    /// whether a batch is one of the last few pictures'
    fn lately(&self, batch: u64) -> bool {
        batch != 0 && self.batch - batch < MODELS_KEPT
    }

    /// the size of the image draws go into, see drawn_image
    fn drawn_size(&self, index: usize, twin: bool) -> vk::Extent2D {
        let s = &self.surfaces[index];
        let scale = if twin { self.scale } else { self.surface_scale(index) };
        vk::Extent2D { width: s.width * s.scale_x(scale, self.gpu_tile_ops), height: s.height * scale }
    }

    /// makes the image for a buffer's samples when there is none yet, false without the memory for it
    fn made_samples(&mut self, index: usize, twin: bool) -> bool {
        if self.drawn_image_ref(index, twin).samples.is_some() {
            return true;
        }
        let kind = self.surfaces[index].kind;
        let (format, _, aspect) = surface_image(kind, self.depth_format, false);
        let usage = match kind {
            Kind::Color(_) => vk::ImageUsageFlags::COLOR_ATTACHMENT,
            Kind::Depth(_) => vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
        };
        let size = self.drawn_size(index, twin);
        match self.image_of(size.width, size.height, 1, format, usage, aspect, false, self.samples) {
            Ok(made) => {
                self.drawn_image_mut(index, twin).samples = Some(Box::new(made));
                true
            }
            Err(error) => {
                log::warn!("a buffer is drawn without its edges smoothed, {error}");
                false
            }
        }
    }

    /// the image a rendering into a buffer keeps its samples in, the clear it starts them with, none for what they held,
    /// and whether they are stored. none at all for the driver to start and end them as the buffer's one pixel
    fn samples_for(&mut self, index: usize, twin: bool, clear: Option<PendingClear>, area: vk::Rect2D) -> Option<(vk::ImageView, Option<PendingClear>, bool)> {
        let clear = match (clear, std::mem::replace(&mut self.drawn_image_mut(index, twin).samples_hold, SamplesHold::Nothing("drawn without"))) {
            (Some(clear), _) => Some(clear),
            (None, SamplesHold::Clear(clear, held)) if holds(held, area) => Some(clear),
            (None, SamplesHold::Drawn(held)) if holds(held, area) => None,
            _ => return None,
        };
        if !self.made_samples(index, twin) {
            return None;
        }
        let store = self.lately(self.surfaces[index].samples_asked);
        let layout = match self.surfaces[index].kind {
            Kind::Color(_) => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            Kind::Depth(_) => vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
        };
        let (device, commands, mut barriers) = (self.device.clone(), self.commands, 0);
        let image = self.drawn_image_mut(index, twin);
        image.samples_hold = if store { SamplesHold::Drawn(area) } else { SamplesHold::Dropped };
        let samples = image.samples.as_mut()?;
        transition_image(&device, commands, &mut barriers, samples, layout);
        let view = samples.view;
        self.barriers += barriers;
        Some((view, clear, store))
    }

    fn begin_rendering(&mut self, color: usize, depth: Option<usize>, samples: u32) {
        self.mark_pass(color, depth.is_some());
        self.rendering_area = self.draw_area;
        self.begin_rendering_into(color, depth, false, self.surface_scale(color), samples);
        self.rendering = Some((color, depth));
        self.rendering_samples = samples;
    }

    /// the image draws go into: a surface's own, its half-scale one while halved, or its twin
    fn drawn_image(&self, index: usize, twin: bool) -> TransferView {
        self.drawn_image_ref(index, twin).transfer_view()
    }

    fn drawn_image_ref(&self, index: usize, twin: bool) -> &Image {
        let surface = &self.surfaces[index];
        match (&surface.twin, &surface.half) {
            (Some(image), _) if twin => image,
            (_, Some(image)) if surface.halved && !twin => image,
            _ => &surface.image,
        }
    }

    fn drawn_image_mut(&mut self, index: usize, twin: bool) -> &mut Image {
        let surface = &mut self.surfaces[index];
        match (&mut surface.twin, &mut surface.half) {
            (Some(image), _) if twin => image,
            (_, Some(image)) if surface.halved && !twin => image,
            _ => &mut surface.image,
        }
    }

    /// puts an image of a surface's, a texture copied from one or a held buffer in a layout, called outside rendering
    /// false for any other image, which stays in the layout its owner has it in. draws into it follow in a layout for
    /// them, so the samples it kept are its no longer, but in begin_rendering_into, which sees to them
    fn transition_view(&mut self, image: vk::Image, layout: vk::ImageLayout) -> bool {
        let found = self
            .surfaces
            .iter_mut()
            .flat_map(|s| [Some(&mut s.image), s.half.as_mut(), s.twin.as_mut()])
            .flatten()
            .chain(self.copies.values_mut().map(|copy| &mut copy.image))
            .chain(self.twin_copies.values_mut().map(|copy| &mut copy.image))
            .chain(self.held_images.iter_mut().map(|(_, image)| image))
            .find(|kept| kept.image == image);
        let Some(kept) = found else { return false };
        if layout == vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL {
            kept.samples_hold = SamplesHold::Nothing("drawn without");
        }
        transition_image(&self.device, self.commands, &mut self.barriers, kept, layout);
        true
    }

    /// begins rendering into the images of a color surface and its depth surface at a scale: their own,
    /// their twins, or their half-scale images
    /// with more than one sample a pixel the images hold one again once it ends, the mean of a pixel's colors, and
    /// of its depths and stencils the first: that was drawn, which the mean of two surfaces' depths was not. the
    /// samples are kept beside that when a rendering goes on with them, see samples_for
    fn begin_rendering_into(&mut self, color: usize, depth: Option<usize>, twin: bool, scale: u32, samples: u32) {
        self.renderings += 1;
        let surface = &self.surfaces[color];
        let sx = surface.scale_x(scale, self.gpu_tile_ops);
        let whole = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width: surface.width * sx, height: surface.height * scale },
        };
        let area = if samples > 1 && !twin { self.rendering_area } else { whole };
        if area != whole {
            // a clear of all of it still waiting is more than the rendering's
            self.materialize_clear(color, twin);
            depth.into_iter().for_each(|depth| self.materialize_clear(depth, twin));
            self.barrier();
        }
        let color_image = self.drawn_image(color, twin);
        let depth_image = depth.map(|d| self.drawn_image(d, twin));
        // b4 the layouts, a clear the rendering can't start with gets recorded on its own, in another
        let color_clear = self.attachment_clear(color_image.view, whole.extent);
        let depth_clear = depth_image.and_then(|image| self.attachment_clear(image.view, whole.extent));
        let color_samples = match samples > 1 && !self.surfaces[color].image.samples_of_one {
            true => self.samples_for(color, twin, color_clear, area),
            false => None,
        };
        let color_hold = self.drawn_image_ref(color, twin).samples_hold;
        self.transition_view(color_image.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        if color_samples.is_some() {
            self.drawn_image_mut(color, twin).samples_hold = color_hold;
        }
        if let Some(image) = depth_image {
            self.transition_view(image.image, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        }
        let attachment = |view: vk::ImageView, layout: vk::ImageLayout, clear: Option<PendingClear>| {
            let resolve = match layout {
                _ if samples == 1 => vk::ResolveModeFlags::NONE,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => vk::ResolveModeFlags::AVERAGE,
                _ => vk::ResolveModeFlags::SAMPLE_ZERO,
            };
            vk::RenderingAttachmentInfo::default()
                .resolve_mode(resolve)
                .image_view(view)
                .image_layout(layout)
                .load_op(if clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD })
                .clear_value(clear.map_or_else(vk::ClearValue::default, PendingClear::value))
                .store_op(vk::AttachmentStoreOp::STORE)
        };
        let kept = |(samples, clear, store): (vk::ImageView, Option<PendingClear>, bool), layout: vk::ImageLayout, into: vk::ImageView| {
            attachment(samples, layout, clear)
                .resolve_image_view(into)
                .resolve_image_layout(layout)
                .store_op(if store { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::DONT_CARE })
        };
        let layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        let colors = [match color_samples {
            Some(samples) => kept(samples, layout, color_image.view),
            None => attachment(color_image.view, layout, color_clear),
        }];
        let depth_samples = match depth {
            Some(depth) if samples > 1 => self.samples_for(depth, twin, depth_clear, area),
            Some(depth) => {
                self.drawn_image_mut(depth, twin).samples_hold = SamplesHold::Nothing("drawn without");
                None
            }
            None => None,
        };
        let drop_depth = crate::EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed) & 2 != 0;
        let depth_attachment = depth_image.map(|image| {
            let layout = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
            let info = match depth_samples {
                Some(samples) => kept(samples, layout, image.view),
                None => attachment(image.view, layout, depth_clear),
            };
            if drop_depth { info.store_op(vk::AttachmentStoreOp::DONT_CARE) } else { info }
        });
        let mut info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&colors);
        if let Some(depth_attachment) = &depth_attachment {
            info = info.depth_attachment(depth_attachment).stencil_attachment(depth_attachment);
        }
        let mut multisampled = vk::MultisampledRenderToSingleSampledInfoEXT::default()
            .multisampled_render_to_single_sampled_enable(true)
            .rasterization_samples(vk::SampleCountFlags::from_raw(samples));
        if samples > 1 && (color_samples.is_none() || (depth.is_some() && depth_samples.is_none())) {
            info = info.push_next(&mut multisampled);
        }
        // safe bc we're recording, outside rendering, w/ images in optimal attachment layouts
        self.unfenced = true;
        unsafe { self.device.cmd_begin_rendering(self.commands, &info) };
    }

    /// runs what the batch recorded and writes everything it drew back to guest memory
    pub(crate) fn flush<M: GpuMemory>(&mut self, memory: &mut M) -> Result<(), String> {
        self.materialize_clears();
        let _timed = crate::timed(5);
        let dirty = (0..self.surfaces.len()).filter(|&i| self.surfaces[i].dirty.is_some()).collect();
        let t = std::time::Instant::now();
        let done = self.write_back(memory, dirty);
        note_caller(Caller::Flush, t);
        done?;
        self.submit()?;
        self.wait()
    }

    /// drops what the GPU drew that guest memory lacks, memory having been put back like a save state had it,
    /// each buffer takes memory's bytes at its next use
    pub(crate) fn forget(&mut self) {
        // the heap starts over b4 the next draw
        self.arrays.clear();
        self.heap_used = HEAP_SIZE;
        for surface in &mut self.surfaces {
            surface.untwin();
            surface.halved = false;
            surface.shadow.clear();
            surface.pixel = None;
            surface.watch = None;
            surface.dirty = None;
            surface.dirty_x = None;
            surface.guarded = None;
            surface.write_guarded = None;
            surface.cleared = None;
            surface.stale = None;
            surface.checked = false;
            surface.pending_clear = [None; 2];
            surface.replaced();
        }
    }

    /// makes guest memory right over a range something other than a draw is about to read or write,
    /// what the GPU drew there comes down, and the next draw looks at the memory again
    pub(crate) fn sync<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        self.sync_where(memory, addr, len, |_| true)
    }

    /// same over the depth buffers alone, for the CPU reading where a depth buffer was drawn
    /// the color buffers there it reads as memory holds them (see draw), even over memory a depth buffer had b4
    pub(crate) fn sync_depth<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32) -> Result<(), String> {
        self.sync_where(memory, addr, len, |surface| matches!(surface.kind, Kind::Depth(_)))
    }

    fn sync_where<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        addr: u32,
        len: u32,
        kept: impl Fn(&Surface) -> bool,
    ) -> Result<(), String> {
        let overlapping: Vec<usize> =
            (0..self.surfaces.len()).filter(|&i| kept(&self.surfaces[i]) && self.surfaces[i].overlaps(addr, len)).collect();
        let dirty: Vec<usize> = overlapping.iter().copied().filter(|&i| self.surfaces[i].dirty_overlaps(addr, len)).collect();
        self.log_write_back(format_args!("sync 0x{addr:08X}+0x{len:X}"), &dirty);
        let t = std::time::Instant::now();
        let done = self.write_back(memory, dirty);
        note_caller(Caller::Sync, t);
        done?;
        for i in overlapping {
            self.surfaces[i].checked = false;
        }
        Ok(())
    }

    /// records copying memory rows [from, from + rows) of one surface's scaled image into
    /// rows [to, to + rows) of another's, both tiled color surfaces of the same width and
    /// format. images hold rows bottom first, so memory row r is image row height - 1 - r.
    fn copy_rows(&mut self, source: usize, from: u32, target: usize, to: u32, rows: u32) {
        let width = self.surfaces[source].width;
        self.copy_rect(source, (0, from), target, (0, to), (width, rows), false);
    }

    /// records copying a rectangle of one surface's scaled image, or its twin's, `size` pixels at
    /// column and memory row `from`, to `to` in another's or its own, apart from what is read,
    /// both of the same kind, color or depth.
    fn copy_rect(&mut self, source: usize, from: (u32, u32), target: usize, to: (u32, u32), size: (u32, u32), twin: bool) {
        let (read, written) = (self.surface_transfer_view(source, twin), self.surface_transfer_view(target, twin));
        if source != target && size == (self.surfaces[target].width, self.surfaces[target].height) {
            // all of it gets written, what was waiting to clear it goes w/ it
            self.surfaces[target].pending_clear[usize::from(twin)] = None;
        }
        self.end_rendering();
        self.materialize_clears_of(&[read.image, written.image]);
        self.barrier();
        self.mark(Work::Rect, false);
        let (src_layout, dst_layout) = match read.image == written.image {
            true => (vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL),
            false => (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL),
        };
        self.transition_view(read.image, src_layout);
        self.transition_view(written.image, dst_layout);
        let scale = self.scale;
        // a squeezed surface's columns are half as many, see columns
        let (src_columns, dst_columns) = (self.columns(source), self.columns(target));
        let (src, dst) = (&self.surfaces[source], &self.surfaces[target]);
        let across = |x: u32, columns: u32, width: u32| (x * columns / width) as i32;
        let (src_x, dst_x) = (across(from.0, src_columns, src.width), across(to.0, dst_columns, dst.width));
        let (src_w, dst_w) = (across(size.0, src_columns, src.width), across(size.0, dst_columns, dst.width));
        let (src_y, dst_y) = (((src.height - from.1 - size.1) * scale) as i32, ((dst.height - to.1 - size.1) * scale) as i32);
        let rows = (size.1 * scale) as i32;
        let aspect = src.image.aspect;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1);
        // SAFETY: recording, outside rendering, between two images of the same format in
        // layouts for transfers, the rows inside both (callers check)
        unsafe {
            self.unfenced = true;
            if src_w == dst_w {
                let region = [vk::ImageCopy::default()
                    .src_subresource(layers)
                    .dst_subresource(layers)
                    .src_offset(vk::Offset3D { x: src_x, y: src_y, z: 0 })
                    .dst_offset(vk::Offset3D { x: dst_x, y: dst_y, z: 0 })
                    .extent(vk::Extent3D { width: src_w as u32, height: rows as u32, depth: 1 })];
                self.device.cmd_copy_image(self.commands, read.image, src_layout, written.image, dst_layout, &region);
            } else {
                // one squeezed and the other not, the columns stretched or halved
                let corners = |x: i32, y: i32, w: i32| [vk::Offset3D { x, y, z: 0 }, vk::Offset3D { x: x + w, y: y + rows, z: 1 }];
                let region = [vk::ImageBlit::default()
                    .src_subresource(layers)
                    .src_offsets(corners(src_x, src_y, src_w))
                    .dst_subresource(layers)
                    .dst_offsets(corners(dst_x, dst_y, dst_w))];
                self.device.cmd_blit_image(self.commands, read.image, src_layout, written.image, dst_layout, &region, vk::Filter::NEAREST);
            }
        }
        self.uploads = true;
    }

    /// B04 D1 (docs/design/b04-surface-containment.md): a read of `height` rows of a tiled
    /// color buffer at `addr` that starts before a surface the GPU drew into, which lies
    /// inside the range a whole row of tiles or more in, makes the surface for the whole
    /// range on the GPU: memory's rows where memory has them, the inner surface's scaled
    /// image over its own rows, and what the inner surface drew that memory lacks moves
    /// along. the inner surface is retired. true when it merged; false leaves everything
    /// as it was, for the usual path, which writes the inner surface back.
    fn merge_into_containing<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, width: u32, height: u32, kind: Kind) -> Result<bool, String> {
        if !self.surface_reuse || !matches!(kind, Kind::Color(_)) || width == 0 || height == 0 {
            return Ok(false);
        }
        let row = width * kind.bytes();
        let tile_row = row * 8;
        let compatible = |s: &Surface| !s.retired && s.kind == kind && s.tiled && s.width == width;
        // already one the range starts at or in
        if self.surfaces.iter().any(|s| compatible(s) && addr >= s.addr && (addr - s.addr).is_multiple_of(tile_row) && addr < s.addr + s.size()) {
            return Ok(false);
        }
        let end = addr as u64 + (height * row) as u64;
        let Some(inner) = (0..self.surfaces.len()).find(|&i| {
            let s = &self.surfaces[i];
            compatible(s) && s.addr > addr && (s.addr - addr).is_multiple_of(tile_row) && (s.addr as u64) < end && s.dirty.is_some()
        }) else {
            return Ok(false);
        };
        let k = (self.surfaces[inner].addr - addr) / row;
        let inner_height = self.surfaces[inner].height;
        let merged_height = height.max(k + inner_height);
        // what this does not carry over goes the usual way
        {
            let s = &self.surfaces[inner];
            if s.twinned || s.cleared.is_some() || s.stale.is_some() || s.guarded.is_some() {
                return Ok(false);
            }
        }
        let size = merged_height * row;
        // no other surface holds rows of the range memory lacks
        if (0..self.surfaces.len()).any(|i| i != inner && !self.surfaces[i].retired && self.surfaces[i].dirty_overlaps(addr, size)) {
            return Ok(false);
        }
        let mut bytes = vec![0u8; size as usize];
        memory.read(addr, &mut bytes);
        // the CPU wrote nothing under the inner surface since it last matched memory
        let (at, inner_size) = ((k * row) as usize, self.surfaces[inner].size() as usize);
        if !self.surfaces[inner].shadows(0..inner_size, &bytes[at..at + inner_size]) {
            return Ok(false);
        }
        self.begin()?;
        self.unhalve(inner)?;
        let merged = self.new_surface(addr, (width, merged_height), kind, true)?;
        self.upload(merged, &bytes)?;
        self.copy_rows(inner, 0, merged, k, inner_height);
        let (dirty, dirty_x, write_guarded) = {
            let s = &self.surfaces[inner];
            (s.dirty.map(|(a, b)| (a + k, b + k)), s.dirty_x, s.write_guarded.map(|(a, b)| (a + k, b + k)))
        };
        {
            let g = &mut self.surfaces[merged];
            g.keep(&bytes);
            g.checked = true;
            g.dirty = dirty;
            g.dirty_x = dirty_x;
            g.write_guarded = write_guarded;
            g.replaced();
        }
        // the inner surface's copy for the host is laid out for it alone
        let old = {
            let s = &mut self.surfaces[inner];
            s.dirty = None;
            s.dirty_x = None;
            s.write_guarded = None;
            s.checked = false;
            s.retired = true;
            s.capture.take()
        };
        if let Some(capture) = old {
            self.staged.push((capture.batch.max(self.batch), capture.buffer));
        }
        self.capture(merged)?;
        log::debug!(
            target: "zakuro_gpu::writeback",
            "merged 0x{:08X} {}x{} into 0x{addr:08X} {width}x{merged_height} at row {k} on the GPU",
            self.surfaces[inner].addr, width, inner_height
        );
        Ok(true)
    }

    /// rows another surface of the same kind and width drew over this one's memory and
    /// memory lacks, copied into this one on the GPU rather than written back and uploaded,
    /// a wait for the GPU and, for depth on a GPU that can't blit it, scaling on the CPU
    /// both ways. Echoes draws a 256x256 picture over the depth of its 256x400 battle
    /// scene, and the rows went back and forth between the two that way every frame. false
    /// where the write-back has to do it: a start not a whole number of tile rows from this
    /// one's, rows that would leave either surface's drawn rows in two spans, squeezed
    /// columns differing, twins, or a fill either holds that its image lacks.
    fn copy_held_rows(&mut self, other: usize, index: usize) -> bool {
        let (o, s) = (&self.surfaces[other], &self.surfaces[index]);
        let plain = |s: &Surface| s.tiled && !s.retired && !s.twinned && s.stale.is_none() && s.cleared.is_none();
        if o.kind != s.kind || o.width != s.width || !plain(o) || !plain(s) || self.columns(other) != self.columns(index) {
            return false;
        }
        let Some((first, last)) = o.dirty else { return false };
        let row = s.row_bytes() as i64;
        let offset = s.addr as i64 - o.addr as i64;
        if offset % (row * 8) != 0 {
            return false;
        }
        // this one's first row among the other's, and the other's drawn rows it holds
        let k = offset / row;
        let (from, to) = ((first as i64).max(k), (last as i64).min(k + s.height as i64));
        if from >= to {
            return false;
        }
        let rest = match (from == first as i64, to == last as i64) {
            (true, true) => None,
            (true, false) => Some((to as u32, last)),
            (false, true) => Some((first, from as u32)),
            (false, false) => return false,
        };
        let (start, end) = ((from - k) as u32, (to - k) as u32);
        if s.dirty.is_some_and(|(a, b)| b < start || end < a) {
            return false;
        }
        let (width, rows) = (o.width, (to - from) as u32);
        self.copy_rect(other, (0, from as u32), index, (0, start), (width, rows), false);
        let columns = self.surfaces[other].dirty_x.unwrap_or((0, width));
        self.surfaces[index].drew_rect((start, end), columns);
        self.keep_drawn(other, rest);
        log::debug!(
            target: "zakuro_gpu::writeback",
            "copied rows {from}..{to} of 0x{:08X} {}x{} into 0x{:08X} {}x{} on the GPU",
            self.surfaces[other].addr, width, self.surfaces[other].height,
            self.surfaces[index].addr, width, self.surfaces[index].height
        );
        true
    }

    /// has a surface hold only these of the rows it drew, another having taken the others
    fn keep_drawn(&mut self, index: usize, rows: Option<(u32, u32)>) {
        let surface = &mut self.surfaces[index];
        surface.dirty = rows;
        if rows.is_none() {
            surface.dirty_x = None;
            surface.guarded = None;
            surface.write_guarded = None;
        }
    }

    /// whether a surface's image holds its columns at the whole scale, neither squeezed nor made
    /// half as wide (see scale_x), as moving its tiles takes.
    fn whole_columns(&self, index: usize) -> bool {
        self.columns(index) == self.surfaces[index].width * self.scale
    }

    /// how copy_retiled_tiles would move what another surface drew into this one, for two
    /// surfaces cut at different widths over the same memory: the tiles another drew, in the
    /// order this one's width puts them, rather than the CPU waiting for them to come down
    /// and go back up. a title that draws a blur chain into one buffer at 256, 128 and 64 wide
    /// reads each step as the same bytes in another tile order (Smash's Final Destination
    /// background). none for anything it cannot move whole: tiles that are not whole rows of
    /// either surface, or that leave the other's drawn rows in two pieces, which the CPU does.
    fn retile_plan(&self, other: usize, index: usize) -> Option<Retile> {
        let (o, s) = (&self.surfaces[other], &self.surfaces[index]);
        // this one's memory a fill wrote over (stale) is taken again before the tiles go in
        let plain_other = o.tiled && !o.retired && !o.twinned && o.stale.is_none() && o.cleared.is_none();
        let plain_index = s.tiled && !s.retired && !s.twinned && s.cleared.is_none();
        if o.kind != s.kind || !matches!(o.kind, Kind::Color(_)) || !plain_other || !plain_index || !self.whole_columns(other) || !self.whole_columns(index) {
            return None;
        }
        if !o.height.is_multiple_of(8) || !s.height.is_multiple_of(8) {
            return None;
        }
        let (first, last) = o.dirty?;
        let tile_bytes = 64 * o.kind.bytes() as i64;
        let offset = o.addr as i64 - s.addr as i64;
        if offset % tile_bytes != 0 {
            return None;
        }
        // other's tile t is this one's tile t + shift, both counted across their own widths
        let (across_o, across_s) = ((o.width / 8) as i64, (s.width / 8) as i64);
        let shift = offset / tile_bytes;
        let drawn = (first as i64 / 8 * across_o, last as i64 / 8 * across_o);
        let (from, to) = (drawn.0.max(-shift), drawn.1.min(across_s * (s.height as i64 / 8) - shift));
        if from >= to {
            return None;
        }
        let (start, end) = (from + shift, to + shift);
        // whole rows of tiles of both, for the rows each keeps as drawn to be rows
        if [(from, across_o), (to, across_o), (start, across_s), (end, across_s)].iter().any(|&(tile, across)| tile % across != 0) {
            return None;
        }
        let rest = match (from == drawn.0, to == drawn.1) {
            (true, true) => None,
            (true, false) => Some(((to / across_o * 8) as u32, last)),
            (false, true) => Some((first, (from / across_o * 8) as u32)),
            (false, false) => return None,
        };
        let rows = ((start / across_s * 8) as u32, (end / across_s * 8) as u32);
        if s.dirty.is_some_and(|(a, b)| b < rows.0 || rows.1 < a) {
            return None;
        }
        Some(Retile { from: from as u32, start: start as u32, tiles: (to - from) as u32, rows, rest })
    }

    /// copies what retile_plan finds on the GPU, false when there is no plan. called once memory
    /// has been taken again for this surface, which is what a fill's stale bytes wait for: the
    /// tiles come after, and are the newest there is.
    fn copy_retiled_tiles(&mut self, other: usize, index: usize) -> bool {
        let Some(plan) = self.retile_plan(other, index) else { return false };
        let (source, target) = (self.held_tiles(other), self.held_tiles(index));
        self.copy_tiles(source, target, &[(plan.from, plan.start, plan.tiles)]);
        self.surfaces[index].stale = None;
        self.surfaces[index].drew(plan.rows);
        self.keep_drawn(other, plan.rest);
        log::debug!(
            target: "zakuro_gpu::writeback",
            "copied tiles {}..{} of 0x{:08X} {}x{} into 0x{:08X} {}x{} on the GPU",
            plan.from, plan.from + plan.tiles,
            self.surfaces[other].addr, self.surfaces[other].width, self.surfaces[other].height,
            self.surfaces[index].addr, self.surfaces[index].width, self.surfaces[index].height
        );
        true
    }

    /// the buffers a title works on a tile at a time through the transfer engine, the fill
    /// engine and draws alike (enhancements::held), each an address, a length in bytes and
    /// a width. every transfer, copy and fill inside one moves whole tiles, so what reads it
    /// at another width finds the same tiles in another order: the GPU keeps it whole as one
    /// surface and moves tiles between images, at any scale, rather than the CPU waiting for
    /// it to come down for each step. Echoes' battle glow is one, halved, padded and halved
    /// twice more inside its buffer and read back at three widths every frame of a swirl.
    pub(crate) fn set_held(&mut self, regions: Vec<Held>) {
        self.held = regions;
    }

    /// the depth buffers, by address, that a title clears over memory a color buffer was shown
    /// from, see enhancements::dead_colors: looking one up drops what the GPU drew as color over
    /// its rows instead of writing it back.
    pub(crate) fn set_dead_colors(&mut self, depth_buffers: Vec<u32>) {
        self.dead_colors = depth_buffers;
    }

    /// the held buffer bytes [addr, addr + len) lie in, whole tiles from its start.
    fn held_at(&self, addr: u32, len: u32) -> Option<Held> {
        // twins would need every step twice; frame interpolation takes the usual way
        if crate::EXPERIMENT.load(Ordering::Relaxed) & HELD_OFF != 0 || self.twins || len == 0 {
            return None;
        }
        self.held.iter().copied().find(|&(base, size, width)| {
            // its tiles at the whole scale, see whole_columns
            surface_scale_x(width, true, self.scale, self.gpu_tile_ops) == self.scale
                && addr >= base
                && (addr - base).is_multiple_of(HELD_TILE)
                && len.is_multiple_of(HELD_TILE)
                && (addr - base) as u64 + len as u64 <= size as u64
        })
    }

    /// the surface holding a held buffer, all of it, looked up as any other.
    fn held_surface<M: GpuMemory>(&mut self, memory: &mut M, (base, size, width): Held) -> Result<usize, String> {
        self.surface(memory, base, (width, size / (width * 4)), Kind::Color(ColorFormat::Rgba8), true)
    }

    /// the held surface, when one was made already.
    fn held_surface_made(&self, (base, size, width): Held) -> Option<usize> {
        let height = size / (width * 4);
        self.surfaces.iter().position(|s| {
            !s.retired && s.addr == base && s.width == width && s.height == height && s.kind == Kind::Color(ColorFormat::Rgba8) && s.tiled
        })
    }

    /// an image a held buffer is read or written through at another width, width by height
    /// pixels at the render scale, rows bottom first as a surface's, made once for each size.
    fn held_image(&mut self, (width, height): (u32, u32)) -> Result<(vk::Image, TransferView), String> {
        if let Some((_, image)) = self.held_images.iter().find(|(size, _)| *size == (width, height)) {
            return Ok((image.image, image.transfer_view()));
        }
        self.end_rendering();
        let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
        let image = self.image(width * self.scale, height * self.scale, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
        let made = (image.image, image.transfer_view());
        self.held_images.push(((width, height), image));
        Ok(made)
    }

    /// records moving tiles between images of tiled RGBA8 buffers at the render scale, each
    /// image given with its buffer's width and height in pixels, rows bottom first, see
    /// tile_moves: (first tile read, first tile written, tiles) each. what is read and what
    /// is written within one image are apart (callers check).
    fn copy_tiles(&mut self, (from, from_width, from_height): (vk::Image, u32, u32), (to, to_width, to_height): (vk::Image, u32, u32), moves: &[(u32, u32, u32)]) {
        let n = self.scale;
        let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
        let offset = |(x, row): (u32, u32), height: u32| vk::Offset3D { x: (x * 8 * n) as i32, y: ((height - row * 8 - 8) * n) as i32, z: 0 };
        let regions: Vec<vk::ImageCopy> = moves
            .iter()
            .flat_map(|&(first, to_first, count)| tile_moves(first, from_width / 8, to_first, to_width / 8, count))
            .map(|(a, b, tiles)| {
                vk::ImageCopy::default()
                    .src_subresource(layers)
                    .dst_subresource(layers)
                    .src_offset(offset(a, from_height))
                    .dst_offset(offset(b, to_height))
                    .extent(vk::Extent3D { width: tiles * 8 * n, height: 8 * n, depth: 1 })
            })
            .collect();
        if regions.is_empty() {
            return;
        }
        self.end_rendering();
        self.materialize_clears_of(&[from, to]);
        self.barrier();
        self.mark(Work::Copy, false);
        let (src_layout, dst_layout) = match from == to {
            true => (vk::ImageLayout::GENERAL, vk::ImageLayout::GENERAL),
            false => (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL),
        };
        self.transition_view(from, src_layout);
        self.transition_view(to, dst_layout);
        // SAFETY: recording, outside rendering, between color images of the same format in
        // layouts for transfers, the tiles inside both and those read apart from those written
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image(self.commands, from, src_layout, to, dst_layout, &regions);
        }
        self.uploads = true;
    }

    /// the held surface's image, width and height, for copy_tiles.
    fn held_tiles(&self, index: usize) -> (vk::Image, u32, u32) {
        let s = &self.surfaces[index];
        (s.image.image, s.width, s.height)
    }

    /// rows of tiles of a held surface the GPU changed: what it drew, for the CPU to get
    /// before it reads or writes them, and the other surfaces over them to look again.
    fn held_changed<M: GpuMemory>(&mut self, memory: &mut M, index: usize, rows: (u32, u32)) {
        self.surfaces[index].drew(rows);
        self.surfaces[index].guard_writes(memory);
        self.overdrawn(index, rows, None);
    }

    /// a texture copy inside a held buffer, lines of whole tiles of it into others of it,
    /// done on the GPU. false for anything else, and for lines read that others write,
    /// which the CPU does in order. a line of 0 is one run of size bytes.
    pub(crate) fn held_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, (line, input_skip, output_skip): (u32, u32, u32)) -> Result<bool, String> {
        // no line, or one longer than the copy, is one run of it
        let (line, input_skip, output_skip) = if line == 0 || line >= size { (size, 0, 0) } else { (line, input_skip, output_skip) };
        if size == 0 || !size.is_multiple_of(line) || ![line, input_skip, output_skip].iter().all(|n| n.is_multiple_of(HELD_TILE)) {
            return Ok(false);
        }
        let lines = size / line;
        let span = |skip: u32| lines * line + (lines - 1) * skip;
        let Some(held) = self.held_at(input, span(input_skip)) else { return Ok(false) };
        if self.held_at(output, span(output_skip)) != Some(held) {
            return Ok(false);
        }
        let (base, _, width) = held;
        let tiles = line / HELD_TILE;
        let moves: Vec<(u32, u32, u32)> = (0..lines)
            .map(|i| ((input - base + i * (line + input_skip)) / HELD_TILE, (output - base + i * (line + output_skip)) / HELD_TILE, tiles))
            .collect();
        let apart = moves.iter().all(|&(_, to, _)| moves.iter().all(|&(from, ..)| from + tiles <= to || to + tiles <= from));
        if !apart {
            return Ok(false);
        }
        self.begin()?;
        let index = self.held_surface(memory, held)?;
        let image = self.held_tiles(index);
        self.copy_tiles(image, image, &moves);
        let across = width / 8;
        let first = moves.iter().map(|&(_, to, _)| to).min().unwrap_or(0);
        let last = moves.iter().map(|&(_, to, _)| to + tiles).max().unwrap_or(0);
        self.held_changed(memory, index, tile_rows(first, last - first, across));
        log::debug!(target: "zakuro_gpu::writeback", "held copy 0x{input:08X} -> 0x{output:08X}, {lines} line(s) of {tiles} tile(s), on the GPU");
        Ok(true)
    }

    /// a fill of whole tiles of a held buffer with one RGBA8 pixel, cleared on the GPU, the
    /// surface's shadow holding what memory will once the fill writes it. called before the
    /// fill writes memory. false for anything else.
    pub(crate) fn held_fill<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, len: u32, pixel: &[u8]) -> Result<bool, String> {
        if pixel.len() != 4 {
            return Ok(false);
        }
        let Some(held) = self.held_at(addr, len) else { return Ok(false) };
        let (base, _, width) = held;
        self.begin()?;
        let index = self.held_surface(memory, held)?;
        let (first, count, across) = ((addr - base) / HELD_TILE, len / HELD_TILE, width / 8);
        let rects: Vec<(u32, u32, u32, u32)> =
            tile_moves(first, across, first, across, count).into_iter().map(|((x, row), _, tiles)| (x * 8, row * 8, tiles * 8, 8)).collect();
        self.end_rendering();
        self.barrier();
        self.mark(Work::Clear, false);
        self.clear_rects_of(index, false, &rects, pixel);
        self.uploads = true;
        let start = (addr - base) as usize;
        let surface = &mut self.surfaces[index];
        surface.keep_rows(start..start + len as usize, pixel);
        // the image and memory alike hold the pixel there, what was drawn around it stays
        surface.replaced();
        self.overdrawn(index, tile_rows(first, count, across), None);
        log::debug!(target: "zakuro_gpu::writeback", "held fill 0x{addr:08X}+0x{len:X} on the GPU");
        Ok(true)
    }

    /// a texture inside a held buffer read at another width than the buffer's, which a draw
    /// gets from the held surface's tiles: the buffer and the surface, when one was made.
    fn held_texture(&self, texture: &DrawnTexture) -> Option<(Held, usize)> {
        if texture.format != ColorFormat::Rgba8 || !texture.width.is_multiple_of(8) || !texture.height.is_multiple_of(8) {
            return None;
        }
        let held = self.held_at(texture.addr, texture.width * texture.height * 4)?;
        // at its own width it is rows of the surface, the usual way
        if texture.width == held.2 {
            return None;
        }
        Some((held, self.held_surface_made(held)?))
    }

    /// B04 D1 for a draw's texture: rows of a buffer the texture starts before, see
    /// merge_into_containing. called before holds() decides where the texture comes from.
    pub(crate) fn merge_for_texture<M: GpuMemory>(&mut self, memory: &mut M, texture: &DrawnTexture) {
        // read at another width out of a buffer the GPU keeps whole, the surface holding it
        // matches memory first, as a lookup has it
        if let Some((held, _)) = self.held_texture(texture) {
            if let Err(error) = self.begin().and_then(|()| self.held_surface(memory, held)) {
                log::error!("the GPU could not look up a buffer it keeps, {error}");
            }
            return;
        }
        // tiles of a buffer the GPU drew at another width (a blur chain's steps sample what the
        // last one drew as an image of its own size): taking the range as a surface of the
        // texture's width copies them on the GPU, where reading them as memory has the whole
        // buffer come down first, also when a surface of that width is there, left
        // empty by a fill, that holds none of them
        let kind = Kind::Color(texture.format);
        let bytes = texture.width * texture.height * kind.bytes();
        if self.surface_reuse && !self.holds(texture) && self.surfaces.iter().any(|s| !s.retired && s.kind == kind && s.tiled && s.width != texture.width && s.dirty_overlaps(texture.addr, bytes)) {
            if let Err(error) = self.begin().and_then(|()| self.surface(memory, texture.addr, (texture.width, texture.height), kind, true)) {
                log::error!("the GPU could not take a texture's tiles from a buffer of another width, {error}");
            }
            return;
        }
        // one that starts before the buffer (ZAKURO_LEADING_SURFACE) lacks memory's rows ahead of it, merging has them
        if self.texture_source(texture).is_some_and(|(_, row)| row >= 0) {
            return;
        }
        if let Err(error) = self.merge_into_containing(memory, texture.addr, texture.width, texture.height, Kind::Color(texture.format)) {
            log::error!("the GPU could not merge a buffer into a texture, {error}");
        }
    }

    /// B04 D2: an identity copy of `size` bytes, whole rows of tiles, from a tiled color
    /// surface the GPU holds into rows of another one that contains the output range, on
    /// the GPU. false when no held surface contains the output, for the usual path.
    fn copy_into_containing<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32, format: ColorFormat, width: u32) -> Result<bool, String> {
        self.materialize_clears();
        let kind = Kind::Color(format);
        let row = width * kind.bytes();
        if row == 0 || !size.is_multiple_of(row * 8) {
            return Ok(false);
        }
        let rows = size / row;
        let inside = |s: &Surface, at: u32| -> Option<u32> {
            let offset = at.checked_sub(s.addr).filter(|offset| offset.is_multiple_of(row * 8))?;
            let first = offset / row;
            (first + rows <= s.height).then_some(first)
        };
        let find = |surfaces: &[Surface], at: u32| {
            (0..surfaces.len())
                .filter(|&i| !surfaces[i].retired && surfaces[i].kind == kind && surfaces[i].tiled && surfaces[i].width == width)
                .filter_map(|i| Some((i, inside(&surfaces[i], at)?)))
                .max_by_key(|&(i, first)| newest(&surfaces[i], (first, first + rows)))
        };
        let Some((target, to)) = find(&self.surfaces, output) else { return Ok(false) };
        let Some((source, from)) = find(&self.surfaces, input) else { return Ok(false) };
        // a copy within one surface, or over rows it reads, the CPU does in order
        if source == target || (input < output + size && output < input + size) {
            return Ok(false);
        }
        self.begin()?;
        // both match memory over the rows used, as the transfer path makes them
        loop {
            let (sa, sw, sh) = { let s = &self.surfaces[source]; (s.addr, s.width, s.height) };
            let (ta, tw, th) = { let t = &self.surfaces[target]; (t.addr, t.width, t.height) };
            let source_again = self.surface_rows(memory, sa, (sw, sh), kind, true, Some((from, from + rows)), false, false, false)?;
            let target_again = self.surface_rows(memory, ta, (tw, th), kind, true, Some((to, to + rows)), false, false, false)?;
            if source_again != source || target_again != target {
                return Ok(false);
            }
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break;
            }
        }
        self.copy_rows(source, from, target, to, rows);
        self.surfaces[target].drew((to, to + rows));
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (to, to + rows), Some(source));
        // the copy for the host rides in this batch, wait_for submits it if the CPU asks first
        self.capture(target)?;
        Ok(true)
    }

    /// B04 D3: a texture copy whose input lines are a run of whole tiles of one row of
    /// tiles each, skipping the rest of the row (input line + skip = the row of tiles of a
    /// tiled color surface the GPU holds), into a dense output, is the rectangle of those
    /// tiles copied into a tiled buffer as wide as a line, on the GPU at the render scale.
    /// an output skipping as much as the input (output_skip = skip) is a buffer as wide as
    /// the input's, the rectangle copied into its first columns and the rest left as they
    /// are: Echoes copies its battle scene's 240 shown columns of 256 into a buffer of its
    /// own each frame of a swirl, for the next frame to draw over. false for anything
    /// else, for the CPU.
    pub(crate) fn strided_texture_copy<M: GpuMemory>(
        &mut self,
        memory: &mut M,
        input: u32,
        output: u32,
        size: u32,
        (line, skip, output_skip): (u32, u32, u32),
    ) -> Result<bool, String> {
        self.materialize_clears();
        if !self.surface_reuse || line == 0 || skip == 0 || !size.is_multiple_of(line) || (output_skip != 0 && output_skip != skip) {
            return Ok(false);
        }
        let lines = size / line;
        // the bytes either side spans
        if input < output + lines * (line + output_skip) && output < input + lines * (line + skip) {
            return Ok(false);
        }
        let found = (0..self.surfaces.len()).find_map(|i| {
            let s = &self.surfaces[i];
            let Kind::Color(format) = s.kind else { return None };
            if s.retired || !s.tiled || input < s.addr {
                return None;
            }
            let bpp = format.bytes_per_pixel() as u32;
            let (tile, tile_row) = (64 * bpp, s.width * 8 * bpp);
            if line + skip != tile_row || !line.is_multiple_of(tile) {
                return None;
            }
            let offset = input - s.addr;
            let across = offset % tile_row;
            if !across.is_multiple_of(tile) {
                return None;
            }
            let (x, y, width, height) = (across / tile * 8, offset / tile_row * 8, line / (8 * bpp), lines * 8);
            (x + width <= s.width && y + height <= s.height).then_some((i, format, x, y, width, height))
        });
        let Some((source, format, x, y, width, height)) = found else { return Ok(false) };
        let kind = Kind::Color(format);
        let (sa, sw, sh) = {
            let s = &self.surfaces[source];
            (s.addr, s.width, s.height)
        };
        // laid out as the input, the output buffer is the input's width: one inside the
        // input's own buffer would be a second surface over its memory, which the CPU has
        // to sort out
        if output_skip != 0 && (output as u64) < sa as u64 + self.surfaces[source].size() as u64 && sa < output + lines * (line + output_skip) {
            return Ok(false);
        }
        self.begin()?;
        let target = loop {
            let source_again = self.surface_rows(memory, sa, (sw, sh), kind, true, Some((y, y + height)), false, false, false)?;
            let target = self.surface(memory, output, (if output_skip == 0 { width } else { sw }, height), kind, true)?;
            if source_again != source || target == source {
                return Ok(false);
            }
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break target;
            }
        };
        // the picture in between would need copying too, which the CPU path takes care of
        if self.surfaces[source].twinned || self.surfaces[target].twinned {
            return Ok(false);
        }
        self.copy_rect(source, (x, y), target, (0, 0), (width, height), false);
        self.surfaces[target].changed();
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, height), Some(source));
        self.capture(target)?;
        Ok(true)
    }

    /// a contiguous texture copy out of a color buffer the GPU holds, done on
    /// the GPU as the identity display transfer it amounts to (same format and
    /// tiling, no scaling or flip), so the copy keeps the render scale rather
    /// than coming down to the host at the console's resolution and back up.
    /// titles copy what they drew into a texture this way, Fire Emblem
    /// Awakening for its depth of field. false when no held buffer lines up
    /// with the copy, for the CPU to do.
    pub(crate) fn texture_copy<M: GpuMemory>(&mut self, memory: &mut M, input: u32, output: u32, size: u32) -> Result<bool, String> {
        if !self.surface_reuse {
            return Ok(false);
        }
        self.materialize_clears();
        // the buffers the copy could be reading whole rows of tiles out of
        let mut candidates: Vec<(ColorFormat, u32)> = self
            .surfaces
            .iter()
            .filter(|s| !s.retired && s.tiled && s.overlaps(input, size))
            .filter_map(|s| match s.kind {
                Kind::Color(format) => Some((format, s.width)),
                Kind::Depth(_) => None,
            })
            .filter(|&(format, width)| {
                let tile_row = width * 8 * format.bytes_per_pixel() as u32;
                tile_row != 0 && size.is_multiple_of(tile_row)
            })
            .collect();
        candidates.dedup();
        for (format, width) in candidates {
            // into a surface already holding the output's rows (B04 D2)
            if self.copy_into_containing(memory, input, output, size, format, width)? {
                return Ok(true);
            }
            let height = size / (width * format.bytes_per_pixel() as u32);
            let transfer = Transfer {
                input,
                output,
                input_width: width,
                input_height: height,
                output_width: width,
                output_height: height,
                copy: (width, height),
                scale: (1, 1),
                flip: false,
                input_linear: false,
                output_tiled: true,
                input_format: format,
                output_format: format,
                keep_alpha: false,
            };
            // a display transfer can read rows before or past the buffer the GPU holds and leaves
            // them out (see transfer_input), a copy has bytes there: one that isn't all in a
            // buffer, or in one made around it (B04 D1), is the CPU's
            if self.held_at(input, size).is_none() {
                let whole = self.transfer_input(memory, &transfer)?.is_some_and(|(_, (_, rows), row)| row >= 0 && row as u32 + height <= rows);
                if !whole && !self.merge_into_containing(memory, input, width, height, Kind::Color(format))? {
                    continue;
                }
            }
            if self.display_transfer(memory, &transfer)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// a display transfer out of a buffer the GPU holds (one it drew or an earlier transfer wrote) done on the
    /// GPU, false when the input is anything else, for the CPU to do
    /// the output stays on the GPU, and a copy of it heads for the host in the same batch,
    /// which goes to the GPU right away w/o waiting for it
    pub(crate) fn display_transfer<M: GpuMemory>(&mut self, memory: &mut M, transfer: &Transfer) -> Result<bool, String> {
        // what it reads or writes is cleared as it records (dispatch_transfer, capture,
        // upload), the rest's fills keep waiting
        let t = transfer;
        let input_kind = Kind::Color(t.input_format);
        let output_kind = Kind::Color(t.output_format);
        // a tiled output of part of a tile goes to the CPU, which leaves out the pixels the layout puts past its end, like draws do
        let whole = t.output_width.is_multiple_of(8) && t.output_height.is_multiple_of(8);
        // flipped, an input shorter than the output fills the output's last rows, the CPU puts those where they go
        let short = t.flip && t.copy.1 < t.output_height;
        if t.copy.0 == 0 || t.copy.1 == 0 || (t.output_tiled && !whole) || short {
            return Ok(false);
        }
        let tiled = !t.input_linear;
        let rows = t.copy.1 * t.scale.1;
        if tiled {
            let output = (t.output, t.output_width * t.output_height * output_kind.bytes());
            self.copied((t.input, t.input_width * rows * input_kind.bytes()), t.output_tiled.then_some(output), Some((t.input_width, t.output_width)));
        }
        // into or out of a buffer the GPU keeps whole, see set_held
        let held_input = if tiled { self.held_at(t.input, t.input_width * rows * input_kind.bytes()) } else { None };
        let held_output = if t.output_tiled { self.held_at(t.output, t.output_width * t.output_height * output_kind.bytes()) } else { None };
        if held_input.is_some() || held_output.is_some() {
            return self.held_transfer(memory, t, held_input, held_output);
        }
        let Some((addr, input_size, row)) = self.transfer_input(memory, t)? else {
            return Ok(false);
        };
        // rows read where the output goes, the CPU does in order
        // the rest of the input's buffer can be under the output,
        // Monster Hunter 3 Ultimate puts the bottom screen right b4 the rows it reads,
        // and the output drawn over them is the overdrawn below
        let row_bytes = (input_size.0 * input_kind.bytes()) as u64;
        let read_start = if row >= 0 { addr as u64 + row as u64 * row_bytes } else { t.input as u64 };
        let read_end = read_start + rows as u64 * row_bytes;
        let output_end = t.output as u64 + (t.output_width * t.output_height * output_kind.bytes()) as u64;
        let overlaps_in_place = read_start < output_end && (t.output as u64) < read_end;
        let distinct_images = t.output_tiled
            && !t.flip
            && (t.input_width != t.output_width || input_kind != output_kind || t.input_linear);
        if overlaps_in_place && !(self.gpu_tile_ops && !self.twins && distinct_images) {
            return Ok(false);
        }
        let target_height = if self.gpu_tile_ops && t.output_tiled && !t.flip {
            self.taller(t.output, output_kind, t.output_width, t.output_height)
        } else {
            t.output_height
        };
        let target_size = (t.output_width, target_height);
        let src_sx = surface_scale_x(input_size.0, tiled, self.scale, self.gpu_tile_ops);
        let dst_sx = surface_scale_x(t.output_width, t.output_tiled, self.scale, self.gpu_tile_ops);
        // a tiled output made smaller is a texture to be blurred (Ultra Moon's bloom), its texels come out as the console's,
        // drawn scaled the bloom would keep all the detail and show copies of what glows instead of a glow
        let footprint = match self.scale > 1 && t.output_tiled && (t.scale.0 > 1 || t.scale.1 > 1) {
            true => self.scale as i32,
            false => 0,
        };
        if src_sx != dst_sx && (footprint > 0 || !(t.scale.0 * src_sx).is_multiple_of(dst_sx)) {
            return Ok(false);
        }
        // a squeezed buffer goes thru memory below, so nothing is dropped for it
        let squeezed = [(addr, input_size.0), (t.output, t.output_width)].iter().any(|buffer| self.squeezed.contains(buffer));
        let target_overwrite = self.gpu_tile_ops && !self.twins && !squeezed && t.copy == target_size;
        self.begin()?;
        // a flush looking one of them up drops what the other had checked
        let (source, target) = loop {
            // the rows it reads, what's drawn over the rest stays on the GPU, at half the scale where the bottom
            // screen was drawn so (a twin of the picture in between reads the whole image, see surface_transfer_view)
            let read = Some(Self::rows_within(row, rows, input_size.1));
            let source = self.surface_rows(memory, addr, input_size, input_kind, tiled, read, false, false, !self.twins)?;
            let skip_arr = [source];
            let skip: &[usize] = if overlaps_in_place { &skip_arr } else { &[] };
            let target = self.surface_rows_ex(
                memory,
                t.output,
                target_size,
                output_kind,
                t.output_tiled,
                if target_height > t.output_height { Some((0, t.output_height)) } else { None },
                target_overwrite,
                skip,
                false,
                false,
                false,
            )?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        // the transfer shader works in whole scaled pixels; a squeezed buffer on either side
        // goes through memory, its blits taking care of the columns
        if self.squeezed(source) || self.squeezed(target) {
            return Ok(false);
        }
        // a halved picture going 1:1 over the whole of a screen's buffer stays at half the scale
        // there, for a presenter that samples it as it is (see upright_screen); upright copies
        // and anything else write the whole-scale image
        let output_halves = self.surfaces[source].halved
            && self.samples_screens()
            && !self.twins
            && !t.output_tiled
            && t.scale == (1, 1)
            && t.copy == target_size;
        // drawn scaled, every size and row is that many times more, and the pixels averaged stay as many,
        // between two halved images at half the scale
        let (nx, ny) = if output_halves { (dst_sx / 2, self.scale / 2) } else { (dst_sx, self.scale) };
        let n = ny as i32;
        let eff_scale_x = (t.scale.0 * src_sx) / dst_sx;
        let constants: [i32; TRANSFER_CONSTANTS] = [
            (t.copy.0 * nx) as i32,
            t.copy.1 as i32 * n,
            // a flip turns the rows read over, not the whole input
            rows as i32 * n,
            target_height as i32 * n,
            eff_scale_x as i32,
            t.scale.1 as i32,
            t.flip as i32,
            format_index(t.input_format),
            // RGBA8's quantizing keeps everything, alpha too
            if t.keep_alpha { format_index(ColorFormat::Rgba8) } else { format_index(t.output_format) },
            row * n,
            input_size.1 as i32 * n,
            i32::from(self.surfaces[source].halved && !output_halves),
            footprint,
        ];
        // and in between, from the input's twin into the output's, which holds what the output did b4
        let twinned = self.twins && (self.surfaces[source].twinned || self.surfaces[target].twinned);
        let twinned = twinned
            && match self.make_twin(target) {
                Ok(()) => true,
                Err(error) => {
                    log::error!("the GPU could not transfer the picture in between, {error}");
                    self.set_twins(false);
                    false
                }
            };
        if t.copy == target_size {
            // all of it gets written, what was waiting to clear it goes w/ it
            self.surfaces[target].pending_clear = [None; 2];
        }
        let can_fast_copy = self.gpu_tile_ops
            && source != target
            && !twinned
            && !self.surfaces[source].halved
            && eff_scale_x == 1
            && t.scale.1 == 1
            && !t.flip
            && row >= 0
            && (row as u32) + t.copy.1 <= input_size.1
            && t.copy.0 * dst_sx <= input_size.0 * src_sx
            && t.copy.0 <= t.output_width
            && t.copy.1 <= target_height
            && ((t.input_format == ColorFormat::Rgba8 && t.output_format == ColorFormat::Rgba8)
                || (!t.output_tiled
                    && self.direct
                    && matches!(t.input_format, ColorFormat::Rgba8 | ColorFormat::Rgb8)
                    && matches!(t.output_format, ColorFormat::Rgba8 | ColorFormat::Rgb8)));
        if can_fast_copy {
            let sy = self.scale;
            let (from, to) = (self.surface_transfer_view(source, false).image, self.surface_transfer_view(target, false).image);
            self.end_rendering();
            self.materialize_clears_of(&[from, to]);
            self.mark(Work::Transfer, false);
            self.barrier();
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let region = [vk::ImageCopy::default()
                .src_subresource(layers)
                .dst_subresource(layers)
                .src_offset(vk::Offset3D { x: 0, y: ((input_size.1 - row as u32 - t.copy.1) * sy) as i32, z: 0 })
                .dst_offset(vk::Offset3D { x: 0, y: ((target_height - t.copy.1) * sy) as i32, z: 0 })
                .extent(vk::Extent3D { width: t.copy.0 * dst_sx, height: t.copy.1 * sy, depth: 1 })];
            self.transition_view(from, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            self.transition_view(to, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            // safe bc we're recording, outside rendering, between two color images in transfer layouts, the region inside both
            unsafe {
                self.unfenced = true;
                self.device.cmd_copy_image(
                    self.commands,
                    from,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    to,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &region,
                );
            }
        } else {
            if output_halves {
                self.make_half(target)?;
            } else {
                self.unhalve(target)?;
            }
            if self.surfaces[source].halved {
                // a clear waiting on the half-scale image, which dispatch_transfer only knows whole ones of
                self.end_rendering();
                self.materialize_clear(source, false);
            }
            let from = self.drawn_image(source, false);
            let to = match &self.surfaces[target] {
                Surface { half: Some(half), .. } if output_halves => half.transfer_view(),
                s => s.image.transfer_view(),
            };
            let size = (t.copy.0 * nx, t.copy.1 * ny);
            count_transfer(0, size);
            self.dispatch_transfer((from, to), constants, size)?;
            self.surfaces[target].halved = output_halves;
            if twinned {
                count_transfer(1, size);
                self.dispatch_transfer((self.surface_transfer_view(source, true), self.surface_transfer_view(target, true)), constants, size)?;
                self.surfaces[target].twin_changed();
            }
        }
        if target_height > t.output_height {
            self.surfaces[target].drew_rect((0, t.copy.1), (0, t.copy.0));
        } else {
            self.surfaces[target].changed();
        }
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, t.copy.1), None);
        if overlaps_in_place && self.gpu_tile_ops {
            let src = &mut self.surfaces[source];
            if src.addr == t.output && (src.width != t.output_width || src.kind != output_kind) {
                src.untwin();
                src.forget_superseded();
            }
        }
        if self.leading_surface && t.output_tiled {
            // Tiled display transfer targets are offscreen textures (e.g. bloom mips), never linear LCD screens:
            // avoid per-mip host readback blits, upright screen rotations, and mid-frame queue submits.
            self.uploads = true;
            return Ok(true);
        }
        if self.direct && !twinned {
            // In GPU-direct mode, skip eager 1x host readback (capture) and defer upright rotation until
            // upright_screen() actually presents this surface (skips unused right eye when 3D is off).
            let surface = &mut self.surfaces[target];
            surface.shot = Some(Shot { batch: self.batch, generation: surface.generation, twin: false });
            self.uploads = true;
            return Ok(true);
        }
        self.capture(target)?;
        // turned upright for showing at any scale, at the console's own too, that beats the CPU waiting for the GPU and
        // decoding the buffer. screens show linear buffers alone (see screen), a tiled one in between needs none
        if !t.output_tiled && (!self.direct || self.batch - self.surfaces[target].asked <= UNSHOWN_BATCHES) {
            self.capture_screen(target)?;
        }
        if twinned && self.direct {
            self.upright_image(target, true)?;
        }
        // a screen's picture goes to the GPU at once; a tiled buffer in between (a blur
        // chain's steps) rides in this batch, which wait_for submits if the CPU asks first,
        // as each batch more takes one of the few in flight
        if !t.output_tiled {
            self.submit()?;
        }
        Ok(true)
    }

    /// the rows of a surface of some height that rows from row on are, row being below 0 when they start b4 its first
    fn rows_within(row: i32, rows: u32, height: u32) -> (u32, u32) {
        (row.max(0) as u32, (row + rows as i32).clamp(0, height as i32) as u32)
    }

    /// the surface a display transfer reads, by its address and size, and the row the input
    /// starts at, when the GPU holds one. the input can start some rows into a buffer the GPU
    /// holds, titles draw both screens into one, a tiled buffer a row of tiles at a time,
    /// or some rows before one, the row below 0 then (ZAKURO_LEADING_SURFACE).
    fn transfer_input<M: GpuMemory>(&mut self, memory: &mut M, t: &Transfer) -> Result<Option<TransferInput>, String> {
        let input_kind = Kind::Color(t.input_format);
        let tiled = !t.input_linear;
        let rows = t.copy.1 * t.scale.1;
        let step = if tiled { 8 } else { 1 };
        let step_bytes = step * t.input_width * input_kind.bytes();
        let (tile_ops, leading) = (self.gpu_tile_ops, self.leading_surface);
        let row_in = |s: &Surface| -> Option<i32> {
            if let Some(offset) = t.input.checked_sub(s.addr) {
                if offset % step_bytes == 0 {
                    let row = offset / step_bytes * step;
                    if row + rows <= s.height {
                        return Some(row as i32);
                    }
                    if tile_ops && t.output_tiled && !t.flip && row < s.height {
                        return Some(row as i32);
                    }
                }
            } else if leading && tiled {
                let lead_bytes = s.addr - t.input;
                if lead_bytes % step_bytes == 0 {
                    let lead = lead_bytes / step_bytes * step;
                    if lead < rows && lead + s.height >= rows {
                        return Some(-(lead as i32));
                    }
                }
            }
            None
        };
        let search = |surfaces: &[Surface]| {
            surfaces
                .iter()
                .filter(|s| !s.retired && s.kind == input_kind && s.tiled == tiled && s.width == t.input_width)
                .filter_map(|s| Some((s, row_in(s)?)))
                .max_by_key(|&(s, row)| {
                    let full = row >= 0 && (row as u32) + rows <= s.height;
                    (full, row >= 0, newest(s, Self::rows_within(row, rows, s.height)))
                })
                .map(|(s, row)| (s.addr, (s.width, s.height), row))
        };
        let found = search(&self.surfaces);
        // an input that starts before a buffer the GPU drew, around it (B04 D1), which has memory's rows ahead of it
        // too: ZAKURO_LEADING_SURFACE leaves those out, so it takes only what this doesn't
        if found.is_none_or(|(_, _, row)| row < 0) && tiled && self.merge_into_containing(memory, t.input, t.input_width, rows, input_kind)? {
            return Ok(search(&self.surfaces));
        }
        Ok(found)
    }

    /// a display transfer into or out of a buffer the GPU keeps whole (see set_held), on
    /// the GPU: rows of the held surface where the buffer's width is read or written, else
    /// its tiles laid out at the transfer's width in an image of their own, the output's
    /// put back among the surface's tiles once all of the input was read, as the CPU reads
    /// all of it first. false for what this does not do, for the usual way.
    fn held_transfer<M: GpuMemory>(&mut self, memory: &mut M, t: &Transfer, held_input: Option<Held>, held_output: Option<Held>) -> Result<bool, String> {
        let rows = t.copy.1 * t.scale.1;
        let rgba = ColorFormat::Rgba8;
        if t.flip || !t.output_tiled {
            return Ok(false);
        }
        let found = match held_input {
            Some(_) => None,
            None => match self.transfer_input(memory, t)? {
                Some(found) => Some(found),
                None => return Ok(false),
            },
        };
        self.begin()?;
        // a flush looking one of them up drops what the other had checked
        let (source, target) = loop {
            let source = match (held_input, found) {
                (Some(held), _) => self.held_surface(memory, held)?,
                (None, Some((addr, size, row))) => self.surface_rows(memory, addr, size, Kind::Color(t.input_format), true, Some(Self::rows_within(row, rows, size.1)), false, false, false)?,
                (None, None) => return Ok(false),
            };
            let target = match held_output {
                Some(held) => self.held_surface(memory, held)?,
                None => self.surface(memory, t.output, (t.output_width, t.output_height), Kind::Color(t.output_format), true)?,
            };
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        if [source, target].iter().any(|&i| !self.whole_columns(i) || self.surfaces[i].twinned) {
            return Ok(false);
        }
        let tile_row = |width: u32| width * 4 * 8;
        // the input: rows of the surface, or its tiles at the input's width
        let (from, from_row, from_height) = match (held_input, found) {
            (Some((base, _, width)), _) if t.input_width == width && (t.input - base).is_multiple_of(tile_row(width)) => {
                (self.surfaces[source].image.transfer_view(), ((t.input - base) / (width * 4)) as i32, self.surfaces[source].height)
            }
            (Some((base, ..)), _) => {
                if t.input_format != rgba || !t.input_width.is_multiple_of(8) || !rows.is_multiple_of(8) {
                    return Ok(false);
                }
                let (image, view) = self.held_image((t.input_width, rows))?;
                let held = self.held_tiles(source);
                self.copy_tiles(held, (image, t.input_width, rows), &[((t.input - base) / HELD_TILE, 0, t.input_width * rows / 64)]);
                (view, 0, rows)
            }
            (None, Some((_, (_, height), row))) => (self.surfaces[source].image.transfer_view(), row, height),
            (None, None) => return Ok(false),
        };
        // the output: rows of the surface, or an image of its own put back after
        let mut through = None;
        let (to, to_height) = match held_output {
            Some((base, _, width)) if t.output_width == width && (t.output - base).is_multiple_of(tile_row(width)) => {
                let first = (t.output - base) / (width * 4);
                // the same rows read and written, the CPU does in order
                if source == target && held_input.is_some() && from_row < (first + t.output_height) as i32 && (first as i32) < from_row + rows as i32 {
                    return Ok(false);
                }
                (self.surfaces[target].image.transfer_view(), self.surfaces[target].height - first)
            }
            Some((base, ..)) => {
                let size = (t.output_width, t.output_height);
                if t.output_format != rgba || (held_input.is_some() && size == (t.input_width, rows)) {
                    return Ok(false);
                }
                let (image, view) = self.held_image(size)?;
                let (first, tiles) = ((t.output - base) / HELD_TILE, size.0 * size.1 / 64);
                // what the transfer leaves of the output, the buffer holds
                if t.copy != size {
                    let held = self.held_tiles(target);
                    self.copy_tiles(held, (image, size.0, size.1), &[(first, 0, tiles)]);
                }
                through = Some((image, first, tiles));
                (view, size.1)
            }
            None => (self.surfaces[target].image.transfer_view(), t.output_height),
        };
        let n = self.scale as i32;
        let constants: [i32; TRANSFER_CONSTANTS] = [
            t.copy.0 as i32 * n,
            t.copy.1 as i32 * n,
            rows as i32 * n,
            to_height as i32 * n,
            t.scale.0 as i32,
            t.scale.1 as i32,
            0,
            format_index(t.input_format),
            // RGBA8's quantizing keeps everything, alpha too
            if t.keep_alpha { format_index(ColorFormat::Rgba8) } else { format_index(t.output_format) },
            from_row * n,
            from_height as i32 * n,
            0,
            0,
        ];
        self.dispatch_transfer((from, to), constants, (t.copy.0 * self.scale, t.copy.1 * self.scale))?;
        if let Some((image, first, tiles)) = through {
            let held = self.held_tiles(target);
            self.copy_tiles((image, t.output_width, t.output_height), held, &[(0, first, tiles)]);
        }
        match held_output {
            Some((base, _, width)) => {
                let tiles = t.output_width * t.output_height / 64;
                self.held_changed(memory, target, tile_rows((t.output - base) / HELD_TILE, tiles, width / 8));
            }
            None => {
                self.surfaces[target].changed();
                self.surfaces[target].guard_writes(memory);
                self.overdrawn(target, (0, self.surfaces[target].height), None);
                self.capture(target)?;
            }
        }
        log::debug!(
            target: "zakuro_gpu::writeback",
            "held transfer 0x{:08X} {}x{rows} -> 0x{:08X} {}x{} on the GPU",
            t.input, t.input_width, t.output, t.output_width, t.output_height
        );
        Ok(true)
    }

    /// a TextureCopy out of a color buffer the GPU holds, done on the GPU, false for anything else, which the CPU does
    /// whole tiles of the buffer laid out as tiles again, a bit of the picture turned into a texture (Final Fantasy Explorers does 6 a frame)
    /// on the CPU each one waited on the GPU, wrote the buffer back and sent the texture up again, ouch
    /// see texture_copy for whole rows of tiles, strided_texture_copy for lines out into a buffer laid out like the input
    pub(crate) fn tile_copy<M: GpuMemory>(&mut self, memory: &mut M, copy: &TileCopy) -> Result<bool, String> {
        let c = copy;
        // where in a buffer it reads, when it's whole tiles from the same place in each row of tiles into lines of tiles
        // as wide, x and the width in pixels, y and the rows in rows of memory from the buffer's start, then the output's width
        let place_surface = |s: &Surface, allow_depth: bool| -> Option<(u32, u32, u32, u32, u32)> {
            if s.retired || (!allow_depth && !matches!(s.kind, Kind::Color(_))) || !s.tiled || c.input < s.addr || c.size == 0 {
                return None;
            }
            let tile = 64 * s.kind.bytes();
            let tile_row = s.width / 8 * tile;
            let offset = c.input - s.addr;
            if !offset.is_multiple_of(tile) {
                return None;
            }
            // a zero width on either side copies one run, skipping nothing on both
            let ((line, skip), (out_line, out_skip)) = match (c.input_line, c.output_line) {
                ((0, _), _) | (_, (0, _)) => ((tile_row, 0), (tile_row, 0)),
                lines => lines,
            };
            // Single contiguous tile-row run (e.g. bloom top/bottom border clamp where c.size <= line and skip == 0)
            if self.gpu_tile_ops
                && !allow_depth
                && line > 0
                && out_line > 0
                && c.size <= line
                && c.size <= out_line
                && c.size.is_multiple_of(tile)
                && offset % tile_row + c.size <= tile_row
            {
                let (x, y) = (offset % tile_row / tile * 8, offset / tile_row * 8);
                let copy_width = c.size / tile * 8;
                if y + 8 <= s.height && copy_width <= 1024 {
                    return Some((x, y, copy_width, 8, copy_width));
                }
            }
            let whole = line > 0
                && line.is_multiple_of(tile)
                && line + skip == tile_row
                && out_line == line
                && out_skip.is_multiple_of(tile)
                && c.size.is_multiple_of(line)
                && offset % tile_row + line <= tile_row;
            if !whole {
                return None;
            }
            let (x, y, rows) = (offset % tile_row / tile * 8, offset / tile_row * 8, c.size / line * 8);
            let out_width = (out_line + out_skip) / tile * 8;
            // textures go up to 1024
            (y + rows <= s.height && out_width <= 1024).then_some((x, y, line / tile * 8, rows, out_width))
        };
        let place = |s: &Surface| place_surface(s, false);
        // the buffer that drew those rows last
        let Some((found, (x, y, copy_width, rows, out_width))) = (0..self.surfaces.len())
            .filter_map(|i| Some((i, place(&self.surfaces[i])?)))
            .max_by_key(|&(i, (_, y, _, rows, _))| newest(&self.surfaces[i], (y, y + rows)))
        else {
            // Undrawn depth margin copy (e.g. Fire Emblem Echoes PICA depth-cache flush copying x=480..512 outside scissor):
            // if the copied tiles lie strictly outside every column the GPU drew into the depth surface, guest memory already holds them.
            if self.gpu_tile_ops {
                let in_span = if c.input_line.0 == 0 { c.size } else { c.size + c.size.div_ceil(c.input_line.0) * c.input_line.1 };
                let out_span = if c.output_line.0 == 0 { c.size } else { c.size + c.size.div_ceil(c.output_line.0) * c.output_line.1 };
                let depth_match = (0..self.surfaces.len())
                    .filter(|&i| matches!(self.surfaces[i].kind, Kind::Depth(_)))
                    .filter_map(|i| Some((i, place_surface(&self.surfaces[i], true)?)))
                    .max_by_key(|&(i, (_, y, _, rows, _))| newest(&self.surfaces[i], (y, y + rows)));
                if let Some((di, (dx, dy, dw, drows, _))) = depth_match {
                    let s = &self.surfaces[di];
                    let cols_untouched = s.dirty_x.is_none_or(|(lx, rx)| dx + dw <= lx || dx >= rx);
                    let no_other_dirty = (0..self.surfaces.len())
                        .all(|i| i == di || !self.surfaces[i].dirty_overlaps(c.input, in_span));
                    if cols_untouched && no_other_dirty && s.stale.is_none() && dy + drows <= s.height {
                        if self.surfaces.iter().any(|s| s.dirty_overlaps(c.output, out_span)) {
                            self.sync(memory, c.output, out_span)?;
                        }
                        let (mut src, mut dst) = (c.input, c.output);
                        let (iw, iskip) = c.input_line;
                        let (ow, oskip) = c.output_line;
                        if iw == 0 || ow == 0 {
                            let mut buf = vec![0u8; c.size as usize];
                            memory.read(src, &mut buf);
                            memory.write(dst, &buf);
                        } else {
                            let mut rem = c.size;
                            let chunk = iw.min(ow);
                            let mut buf = vec![0u8; chunk as usize];
                            while rem >= chunk && chunk > 0 {
                                memory.read(src, &mut buf);
                                memory.write(dst, &buf);
                                src += iw + iskip;
                                dst += ow + oskip;
                                rem -= chunk;
                            }
                        }
                        return Ok(true);
                    }
                }
            }
            return Ok(false);
        };
        // rows memory has already are the CPU's
        if !newest(&self.surfaces[found], (y, y + rows)).0 {
            return Ok(false);
        }
        let (addr, width, height, kind) = {
            let s = &self.surfaces[found];
            (s.addr, s.width, s.height, s.kind)
        };
        // In-surface GPU tile copy (e.g. bloom edge border clamp within the same tiled color surface)
        let surface_size = self.surfaces[found].size();
        if self.gpu_tile_ops && !self.twins && c.output >= addr && c.output < addr + surface_size {
            let tile = 64 * kind.bytes();
            let tile_row = width / 8 * tile;
            let dst_off = c.output - addr;
            if dst_off.is_multiple_of(tile) {
                let (dst_x, dst_y) = (dst_off % tile_row / tile * 8, dst_off / tile_row * 8);
                let out_fits = dst_x + copy_width <= width && dst_y + rows <= height;
                let stride_ok = rows == 8
                    || (c.output_line.0 == copy_width / 8 * tile && c.output_line.0 + c.output_line.1 == tile_row);
                let rects_disjoint = x + copy_width <= dst_x
                    || dst_x + copy_width <= x
                    || y + rows <= dst_y
                    || dst_y + rows <= y;
                if out_fits && stride_ok && rects_disjoint {
                    self.begin()?;
                    let source = self.surface_rows(memory, addr, (width, height), kind, true, Some((y, y + rows)), false, false, false)?;
                    self.copy_rect(source, (x, y), source, (dst_x, dst_y), (copy_width, rows), false);
                    self.surfaces[source].drew_rect((dst_y, dst_y + rows), (dst_x, dst_x + copy_width));
                    self.surfaces[source].guard_writes(memory);
                    self.overdrawn(source, (dst_y, dst_y + rows), None);
                    return Ok(true);
                }
            }
        }
        // an output over the rows read is the CPU's too, which goes in order
        let row_bytes = (width * kind.bytes()) as u64;
        let (read, read_end) = (addr as u64 + y as u64 * row_bytes, addr as u64 + (y + rows) as u64 * row_bytes);
        let output_end = c.output as u64 + (out_width * rows * kind.bytes()) as u64;
        if read < output_end && (c.output as u64) < read_end {
            return Ok(false);
        }
        self.begin()?;
        // a flush looking one of them up drops what the other had checked
        let (source, target) = loop {
            let source = self.surface_rows(memory, addr, (width, height), kind, true, Some((y, y + rows)), false, false, false)?;
            let target = self.surface(memory, c.output, (out_width, rows), kind, true)?;
            if self.surfaces[source].checked && self.surfaces[target].checked {
                break (source, target);
            }
        };
        // and in between, from the input's twin into the output's, which holds what the output did b4
        let twinned = self.twins && (self.surfaces[source].twinned || self.surfaces[target].twinned);
        let twinned = twinned
            && match self.make_twin(target) {
                Ok(()) => true,
                Err(error) => {
                    log::error!("the GPU could not copy the picture in between, {error}");
                    self.set_twins(false);
                    false
                }
            };
        self.copy_rect(source, (x, y), target, (0, 0), (copy_width, rows), false);
        if twinned {
            self.copy_rect(source, (x, y), target, (0, 0), (copy_width, rows), true);
            self.surfaces[target].twin_changed();
        }
        self.surfaces[target].drew((0, rows));
        self.surfaces[target].guard_writes(memory);
        self.overdrawn(target, (0, rows), None);
        log::debug!("texture copy of {copy_width}x{rows} at {x},{y} of 0x{addr:08X} on the GPU");
        Ok(true)
    }

    /// a surface's image, or its twin's, that a compute shader can write, made again w/ STORAGE where it lacks it
    /// (see surface_image), any other image as it is
    fn storage_view(&mut self, view: TransferView) -> Result<TransferView, String> {
        if view.usage.contains(vk::ImageUsageFlags::STORAGE) {
            return Ok(view);
        }
        let found = self.surfaces.iter().enumerate().find_map(|(i, s)| match &s.twin {
            _ if s.image.image == view.image => Some((i, false)),
            Some(twin) if twin.image == view.image => Some((i, true)),
            _ => None,
        });
        let Some((index, twin)) = found else { return Ok(view) };
        self.ensure_storage(index, twin)?;
        Ok(self.surface_transfer_view(index, twin))
    }

    /// records the transfer going over size pixels, from one image to another, like the constants say
    /// an image that isn't a surface's, a copy's or a held buffer's is in SHADER_READ_ONLY_OPTIMAL to be read,
    /// in GENERAL to be written
    fn dispatch_transfer(&mut self, views: (TransferView, TransferView), constants: [i32; TRANSFER_CONSTANTS], size: (u32, u32)) -> Result<(), String> {
        // Experiment bit 22 forces compute transfers for on-device A/B measurements.
        let compute = !self.fragment_transfers || crate::EXPERIMENT.load(Ordering::Relaxed) & (1 << 22) != 0;
        self.dispatch_transfer_path(views, constants, size, compute)
    }

    fn dispatch_transfer_path(&mut self, (source, target): (TransferView, TransferView), constants: [i32; TRANSFER_CONSTANTS], size: (u32, u32), compute: bool) -> Result<(), String> {
        self.materialize_clears_of(&[source.image, target.image]);
        let within = source.image == target.image;
        // the console's texels of a shrunk texture (the footprint) are worked out once for a group, in memory it shares,
        // and rows b4 the input's first or past its last are left out, both by the compute shader alone
        let footprint = constants[12];
        let inside = constants[9] >= 0 && constants[9] + constants[2] <= constants[10];
        if !compute && !within && footprint <= 1 && inside
            && source.usage.contains(vk::ImageUsageFlags::SAMPLED)
            && target.usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
        {
            return self.draw_transfer(source, target, constants, size);
        }
        let target = self.storage_view(target)?;
        let source = if within { target } else { source };
        self.mark(Work::Transfer, false);
        let (layout, pipeline) = self.transfer_pipeline()?;
        let sampler = self.sampler(Filtering::OFF)?;
        self.end_rendering();
        self.barrier();
        // rows of one image into others of it are read in the layout they're written in
        let read_layout = if within { vk::ImageLayout::GENERAL } else { vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL };
        self.transition_view(source.image, read_layout);
        self.transition_view(target.image, vk::ImageLayout::GENERAL);
        let src_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(source.view)
            .image_layout(read_layout)];
        let dst_info = [vk::DescriptorImageInfo::default()
            .image_view(target.view)
            .image_layout(vk::ImageLayout::GENERAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&src_info),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&dst_info),
        ];
        let mut bytes = [0u8; TRANSFER_CONSTANTS * 4];
        for (bytes, constant) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(constants) {
            *bytes = constant.to_le_bytes();
        }
        // safe bc we're recording, outside rendering, w/ source in the layout it is read in and target in GENERAL
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind_descriptors(self.commands, vk::PipelineBindPoint::COMPUTE, layout, &writes)?;
            compute_pushed(&mut self.pushed);
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, size.0.div_ceil(TRANSFER_GROUP.0), size.1.div_ceil(TRANSFER_GROUP.1), 1);
        }
        Ok(())
    }

    /// the transfer drawn as a triangle over the target's rows, which keeps images without STORAGE usage and
    /// their compression, see dispatch_transfer_path
    fn draw_transfer(&mut self, source: TransferView, target: TransferView, constants: [i32; TRANSFER_CONSTANTS], size: (u32, u32)) -> Result<(), String> {
        self.mark(Work::Transfer, false);
        let (layout, pipeline) = self.fragment_transfer_pipeline()?;
        // texels are fetched whole, whatever the sampler
        let sampler = self.sampler(Filtering::OFF)?;
        self.end_rendering();
        self.barrier();
        self.transition_view(source.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        let target_layout = match self.transition_view(target.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL) {
            true => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            false => vk::ImageLayout::GENERAL,
        };
        let rect = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: constants[3] - size.1 as i32 },
            extent: vk::Extent2D { width: size.0, height: size.1 },
        };
        let viewport = vk::Viewport {
            x: 0.0, y: rect.offset.y as f32, width: size.0 as f32, height: size.1 as f32,
            min_depth: 0.0, max_depth: 1.0,
        };
        let attachments = [vk::RenderingAttachmentInfo::default().image_view(target.view)
            .image_layout(target_layout).load_op(vk::AttachmentLoadOp::LOAD).store_op(vk::AttachmentStoreOp::STORE)];
        let rendering = vk::RenderingInfo::default().render_area(rect).layer_count(1).color_attachments(&attachments);
        let infos = [vk::DescriptorImageInfo::default().sampler(sampler).image_view(source.view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let writes = [vk::WriteDescriptorSet::default().dst_binding(0).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&infos)];
        let mut bytes = [0u8; TRANSFER_CONSTANTS * 4];
        for (bytes, constant) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(constants) {
            *bytes = constant.to_le_bytes();
        }
        // bound before rendering begins, so a failed set allocation leaves no rendering open
        self.bind_descriptors(self.commands, vk::PipelineBindPoint::GRAPHICS, layout, &writes)?;
        // SAFETY: recording with distinct images in the layouts to sample and to draw into,
        // and a render area restricted to the target rows covered by the transfer.
        unsafe {
            self.device.cmd_begin_rendering(self.commands, &rendering);
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::FRAGMENT, 0, &bytes);
            self.device.cmd_set_viewport(self.commands, 0, &[viewport]);
            self.device.cmd_set_scissor(self.commands, 0, &[rect]);
            self.device.cmd_draw(self.commands, 3, 1, 0, 0);
            self.device.cmd_end_rendering(self.commands);
        }
        self.unfenced = true;
        self.renderings += 1;
        // The transfer replaced the graphics pipeline and pushed set. Its static state
        // also invalidates dynamic state used by record(), including viewport/scissor.
        self.set = Set::default();
        compute_pushed(&mut self.pushed);
        Ok(())
    }

    /// the surface a draw can sample a texture straight from rather than from a copy: the whole
    /// of an RGBA8 color buffer the GPU drew, not the one the draw draws into. the copy's flip is
    /// left to the shader (units[unit].w), its quantization is none in RGBA8, and record order
    /// already has the draw read the surface where the copy would have been made. experiment
    /// 16777216 (1 << 24) always copies, for measuring.
    fn direct_source(&self, texture: &DrawnTexture, color: usize) -> Option<usize> {
        // ZAKURO_GPU_TILE_OPS samples them so whatever ZAKURO_DIRECT_TEXTURES says, as it did before that
        let copies = self.copies_only || !(self.direct_textures || self.gpu_tile_ops);
        if copies || crate::EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed) & (1 << 24) != 0 || texture.format != ColorFormat::Rgba8 {
            return None;
        }
        let (source, row) = self.texture_source(texture)?;
        let s = &self.surfaces[source];
        (s.kind == Kind::Color(ColorFormat::Rgba8) && row == 0 && texture.height == s.height && source != color).then_some(source)
    }

    /// the surface a texture is rows of, and the row it starts at, when they line up like the PICA lays both out
    /// a color buffer in its own format, or a depth buffer whose samples are as wide as the texture's pixels,
    /// d24s8 read as rgba8 or d24 as rgb8
    /// a texture can reach past a color buffer's last row,
    /// since a texture's sides are powers of two and the buffer drawn into it needn't be,
    /// Inazuma Eleven GO reads 800 rows drawn as 1024, one holding all of it goes first
    fn texture_source(&self, texture: &DrawnTexture) -> Option<(usize, i32)> {
        let depth = match texture.format {
            ColorFormat::Rgba8 => Some(Kind::Depth(4)),
            ColorFormat::Rgb8 => Some(Kind::Depth(3)),
            _ => None,
        };
        let kinds = [Some(Kind::Color(texture.format)), depth];
        let tile_rows = 8 * texture.width * Kind::Color(texture.format).bytes();
        let surface_rows = |s: &Surface, row: i32| -> (u32, u32) {
            if row >= 0 {
                let start = row as u32;
                (start, (start + texture.height).min(s.height))
            } else {
                let lead = (-row) as u32;
                (0, (texture.height - lead).min(s.height))
            }
        };
        (0..self.surfaces.len())
            .filter_map(|i| {
                let s = &self.surfaces[i];
                if s.retired || !(kinds.contains(&Some(s.kind)) && s.tiled && s.width == texture.width) {
                    return None;
                }
                if let Some(offset) = texture.addr.checked_sub(s.addr) {
                    if offset % tile_rows != 0 {
                        return None;
                    }
                    let row = offset / tile_rows * 8;
                    let past = row + texture.height > s.height;
                    (row < s.height && (!past || matches!(s.kind, Kind::Color(_)))).then_some((i, row as i32))
                } else if self.leading_surface && matches!(s.kind, Kind::Color(_)) {
                    let lead_bytes = s.addr - texture.addr;
                    if lead_bytes % tile_rows != 0 {
                        return None;
                    }
                    let lead = lead_bytes / tile_rows * 8;
                    (lead < texture.height).then_some((i, -(lead as i32)))
                } else {
                    None
                }
            })
            .max_by_key(|&(i, row)| {
                let s = &self.surfaces[i];
                let full = row >= 0 && (row as u32) + texture.height <= s.height;
                (full, newest(s, surface_rows(s, row)))
            })
    }

    /// does the surface a texture is rows of hold all of its rows
    pub(crate) fn covers(&self, texture: &DrawnTexture) -> bool {
        self.held_texture(texture).is_some()
            || self
                .texture_source(texture)
                .is_some_and(|(index, row)| row >= 0 && (row as u32) + texture.height <= self.surfaces[index].height)
    }

    /// is a texture rows of a surface the GPU drew and guest memory didn't get back, draw then copies it on the GPU
    /// rows a fill cleared of it hold what memory held then,
    /// when memory may have changed there since or another surface drew over them,
    /// the texture comes from memory once what was drawn is written back
    pub(crate) fn holds(&self, texture: &DrawnTexture) -> bool {
        // read at another width out of a buffer the GPU keeps whole, see set_held
        if self.held_texture(texture).is_some() {
            return true;
        }
        let Some((index, row)) = self.texture_source(texture) else { return false };
        let surface = &self.surfaces[index];
        let (src_from, src_to) = if row >= 0 {
            let start = row as u32;
            (start, (start + texture.height).min(surface.height))
        } else {
            let lead = (-row) as u32;
            (0, (texture.height - lead).min(surface.height))
        };
        let changed = surface.cleared.is_some_and(|(from, to)| {
            let (from, to) = (from.max(src_from), to.min(src_to));
            let at = surface.addr + from * surface.row_bytes();
            from < to
                && (!surface.checked
                    || (0..self.surfaces.len()).any(|i| i != index && self.surfaces[i].dirty_overlaps(at, (to - from) * surface.row_bytes())))
        });
        // nor where a fill wrote over what it drew
        let row_bytes = surface.row_bytes();
        let stale = surface.stale.is_some_and(|(from, to)| from < src_to * row_bytes && src_from * row_bytes < to);
        surface.dirty.is_some() && !changed && !stale
    }

    /// is a texture rows of a color surface guest memory got back and that hasn't changed since,
    /// draw then copies it on the GPU like one memory lacks, at the scale it was drawn
    /// a game that reads its frame as a texture narrower than it was drawn (which writes the frame back) then
    /// draws the frame over itself as a texture its own width would otherwise have the console's res in memory
    /// replace the scaled frame
    pub(crate) fn holds_unchanged<M: GpuMemory>(&self, memory: &mut M, texture: &DrawnTexture) -> bool {
        let Some((index, row)) = self.texture_source(texture) else { return false };
        let surface = &self.surfaces[index];
        if !matches!(surface.kind, Kind::Color(_)) || surface.dirty.is_some() || surface.stale.is_some() {
            return false;
        }
        let row_bytes = surface.row_bytes();
        let (src_from, rows) = if row >= 0 {
            let start = row as u32;
            (start, (surface.height - start).min(texture.height))
        } else {
            let lead = (-row) as u32;
            (0, (texture.height - lead).min(surface.height))
        };
        let (at, len) = (surface.addr + src_from * row_bytes, rows * row_bytes);
        // memory behind another surface drawn over it says nothing about this one
        if (0..self.surfaces.len()).any(|i| i != index && self.surfaces[i].dirty_overlaps(at, len)) {
            return false;
        }
        let range = (src_from * row_bytes) as usize..((src_from + rows) * row_bytes) as usize;
        if let Some(now) = memory.slice(at, len as usize) {
            return surface.shadows(range, now);
        }
        let mut now = vec![0u8; len as usize];
        memory.read(at, &mut now);
        surface.shadows(range, &now)
    }

    /// the image of a texture copied from the surface it's part of, copied again whenever the surface changed
    /// a texture reaching past the surface's last row (or starting before its first row) has the rows outside it as memory holds them,
    /// a twin one gets copied from the surface's twin when it has one
    fn copy_texture(&mut self, texture: &DrawnTexture, bound: &BoundTexture, twin: bool) -> Result<vk::ImageView, String> {
        if let Some((held, source)) = self.held_texture(texture) {
            return self.copy_held_texture(texture, held, source);
        }
        self.mark(Work::Copy, false);
        let (source, row) = self.texture_source(texture).ok_or("the buffer a texture was drawn into is gone")?;
        let twin = twin && self.surfaces[source].twinned;
        let generation = match twin {
            true => self.surfaces[source].twin_generation,
            false => self.surfaces[source].generation,
        };
        let lead = if row < 0 { (-row) as u32 } else { 0 };
        let src_row = if row >= 0 { row as u32 } else { 0 };
        let rows = (self.surfaces[source].height - src_row).min(texture.height - lead);
        let partial = lead > 0 || lead + rows < texture.height;
        let memory = if partial {
            if bound.texels.len() != (texture.width * texture.height) as usize {
                return Err("a texture reaching past the buffer drawn into it came without its texels".to_owned());
            }
            Some(bound.texels.clone())
        } else {
            None
        };
        let batch = self.batch;
        if let Some(copy) = self.copies(twin).get_mut(texture) {
            let same_memory = match (&copy.memory, &memory) {
                (Some(kept), Some(now)) => Arc::ptr_eq(kept, now),
                (kept, now) => kept.is_none() && now.is_none(),
            };
            if copy.surface == source && copy.generation == generation && same_memory {
                copy.used = batch;
                return Ok(copy.image.view);
            }
        }
        let sx = self.surfaces[source].scale_x(self.scale, self.gpu_tile_ops);
        // what the copy reads: a fill still waiting to clear the surface clears it first
        self.end_rendering();
        self.materialize_clear(source, twin);
        if self.timing.is_some() {
            // which copies a draw could sample straight from the surface: the whole of an RGBA8
            // buffer, not the draw's own target (2), the draw's own (1), part or other formats (0)
            let s = &self.surfaces[source];
            let whole = row == 0 && memory.is_none() && rows == s.height && texture.format == ColorFormat::Rgba8 && s.kind == Kind::Color(ColorFormat::Rgba8);
            let kind = if !whole { 0 } else if self.draw_target == Some(source) { 1 } else { 2 };
            COPY_KINDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if !self.copies(twin).contains_key(texture) {
            MADE[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::COLOR_ATTACHMENT;
            self.end_rendering();
            let image = self.image(texture.width * sx, texture.height * self.scale, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            self.copies(twin).insert(*texture, Copied { image, surface: source, generation, memory: None, used: batch });
        }
        let target = self.copies(twin)[texture].image.transfer_view();
        if let Kind::Depth(bytes) = self.surfaces[source].kind {
            self.copy_depth(source, src_row, bytes, target, texture, twin)?;
        } else {
            // the texture's rows run top first, the surface's bottom first, so the copy flips them,
            // and its pixels round to the format like memory would have them
            let format = format_index(texture.format);
            let n = self.scale;
            let copy_height = lead + rows;
            let (width, height) = ((texture.width * sx) as i32, (copy_height * n) as i32);
            let (src_row_scaled, source_height) = (row * n as i32, (self.surfaces[source].height * n) as i32);
            let constants = [width, height, height, height, 1, 1, 1, format, format, src_row_scaled, source_height, 0, 0];
            let from = self.surface_transfer_view(source, twin);
            let size = (texture.width * sx, copy_height * n);
            count_transfer(2 + usize::from(twin), size);
            if format == 0 {
                count_transfer(4, size);
            }
            self.dispatch_transfer((from, target), constants, size)?;
        }
        if memory.is_some() {
            // the rows outside the surface as memory has them, scaled up, the copy's rows run like memory's do
            self.texture(bound)?;
            let key = Arc::as_ptr(&bound.texels) as *const u8 as usize;
            self.end_rendering();
            self.barrier();
            let from = {
                let tex = self.textures.get_mut(&key).ok_or("a texture reaching past the buffer drawn into it was not uploaded")?;
                transition_image(&self.device, self.commands, &mut self.barriers, &mut tex.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
                tex.image.image
            };
            self.transition_view(target.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            let n = self.scale;
            // into the left half of a squeezed surface's copy, as the rows drawn are
            let across = if self.squeezed(source) { 2 } else { 1 };
            let layers = vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1);
            let make_blit = |top_row: u32, bot_row: u32| {
                let src_rect = [
                    vk::Offset3D { x: 0, y: top_row as i32, z: 0 },
                    vk::Offset3D { x: texture.width as i32, y: bot_row as i32, z: 1 },
                ];
                let dst_rect = [
                    vk::Offset3D { x: 0, y: (top_row * n) as i32, z: 0 },
                    vk::Offset3D { x: (texture.width * sx / across) as i32, y: (bot_row * n) as i32, z: 1 },
                ];
                vk::ImageBlit::default().src_subresource(layers).src_offsets(src_rect).dst_subresource(layers).dst_offsets(dst_rect)
            };
            let mut regions = Vec::new();
            if lead > 0 {
                regions.push(make_blit(0, lead));
            }
            if lead + rows < texture.height {
                regions.push(make_blit(lead + rows, texture.height));
            }
            if !regions.is_empty() {
                // safe bc we're recording, outside rendering,
                // between two color images in transfer layouts, both their size
                unsafe {
                    self.unfenced = true;
                    self.device.cmd_blit_image(
                        self.commands,
                        from,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        target.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &regions,
                        vk::Filter::NEAREST,
                    )
                };
            }
            if let Some(tex) = self.textures.get_mut(&key) {
                transition_image(&self.device, self.commands, &mut self.barriers, &mut tex.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            }
        }
        self.transition_view(target.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        if let Some(copy) = self.copies(twin).get_mut(texture) {
            copy.surface = source;
            copy.generation = generation;
            copy.memory = memory;
            copy.used = batch;
        }
        self.uploads = true;
        Ok(target.view)
    }

    /// the image of a texture read at another width out of a buffer the GPU keeps whole (see
    /// set_held): the held surface's tiles laid out at the texture's width, then turned top
    /// first as copy_texture turns a surface's rows, copied again whenever the surface
    /// changed. Echoes' glow draws read what the draw before drew over the same bytes.
    fn copy_held_texture(&mut self, texture: &DrawnTexture, (base, ..): Held, source: usize) -> Result<vk::ImageView, String> {
        self.unhalve(source)?;
        self.mark(Work::Copy, false);
        let generation = self.surfaces[source].generation;
        let batch = self.batch;
        if let Some(copy) = self.copies.get_mut(texture) {
            if copy.surface == source && copy.generation == generation && copy.memory.is_none() {
                copy.used = batch;
                return Ok(copy.image.view);
            }
        }
        if !self.copies.contains_key(texture) {
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST;
            self.end_rendering();
            let image = self.image(texture.width * self.scale, texture.height * self.scale, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            self.copies.insert(*texture, Copied { image, surface: source, generation, memory: None, used: batch });
        }
        let (image, laid_out) = self.held_image((texture.width, texture.height))?;
        let held = self.held_tiles(source);
        self.copy_tiles(held, (image, texture.width, texture.height), &[((texture.addr - base) / HELD_TILE, 0, texture.width * texture.height / 64)]);
        let n = self.scale;
        let format = format_index(texture.format);
        let (width, height) = ((texture.width * n) as i32, (texture.height * n) as i32);
        let constants = [width, height, height, height, 1, 1, 1, format, format, 0, height, 0, 0];
        let copy = self.copies[texture].image.transfer_view();
        self.dispatch_transfer((laid_out, copy), constants, (texture.width * n, texture.height * n))?;
        self.transition_view(copy.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.uploads = true;
        if let Some(kept) = self.copies.get_mut(texture) {
            kept.surface = source;
            kept.generation = generation;
            kept.memory = None;
            kept.used = batch;
        }
        Ok(copy.view)
    }

    /// whether the next draw pushes every binding again, whatever the last one pushed.
    #[cfg(test)]
    pub(crate) fn pushes_all(&self) -> bool {
        self.recording && self.pushed.iter().all(Option::is_none)
    }

    /// the textures copied from surfaces, or from their twins
    fn copies(&mut self, twin: bool) -> &mut QuickMap<DrawnTexture, Copied> {
        match twin {
            true => &mut self.twin_copies,
            false => &mut self.copies,
        }
    }

    /// a surface's image, or its twin's
    fn surface_transfer_view(&self, index: usize, twin: bool) -> TransferView {
        let surface = &self.surfaces[index];
        match &surface.twin {
            Some(image) if twin && surface.twinned => image.transfer_view(),
            _ => surface.image.transfer_view(),
        }
    }

    /// a surface's image, or its twin's.
    fn surface_view(&self, index: usize, twin: bool) -> vk::ImageView {
        let surface = &self.surfaces[index];
        match &surface.twin {
            Some(image) if twin && surface.twinned => image.view,
            _ => surface.image.view,
        }
    }

    /// records a texture read out of a depth surface, its depth and stencil
    /// read straight from the image, or its twin, and made into the colors
    /// their bytes read as.
    #[allow(clippy::too_many_arguments)]
    fn copy_depth(&mut self, source: usize, row: u32, bytes: u32, target: TransferView, texture: &DrawnTexture, twin: bool) -> Result<(), String> {
        self.end_rendering();
        self.materialize_clear(source, false);
        self.materialize_clear(source, true);
        let n = self.scale;
        let sx = self.surfaces[source].scale_x(self.scale, self.gpu_tile_ops);
        let height = self.surfaces[source].height * n;
        // made before the barrier, so that its first use doesn't record it in between
        self.depth_pipeline()?;
        self.end_rendering();
        self.barrier();
        let read = self.surface_transfer_view(source, twin);
        self.transition_view(read.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.transition_view(target.image, vk::ImageLayout::GENERAL);
        let surface = &self.surfaces[source];
        let image = match &surface.twin {
            Some(image) if twin && surface.twinned => image,
            _ => &surface.image,
        };
        let aspects = image.aspect_views.ok_or("a depth surface's image without views of its depth and stencil")?;
        let size = (texture.width * sx, texture.height * n);
        let constants = [size.0 as i32, size.1 as i32, height as i32, (row * n) as i32, (bytes == 4) as i32];
        self.dispatch_depth(aspects, target.view, size, constants)
    }

    /// records depth.comp making a texture of size into the view target from
    /// a depth image's views of its depth and stencil, with its push constants. the depth image is in
    /// SHADER_READ_ONLY_OPTIMAL, the target in GENERAL.
    fn dispatch_depth(&mut self, [depth, stencil]: [vk::ImageView; 2], target: vk::ImageView, (width, height): (u32, u32), constants: [i32; 5]) -> Result<(), String> {
        let (layout, pipeline) = self.depth_pipeline()?;
        let read = |view, layout| [vk::DescriptorImageInfo::default().image_view(view).image_layout(layout)];
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let (depths, stencils, target) = (read(depth, sampled), read(stencil, sampled), read(target, vk::ImageLayout::GENERAL));
        let writes = [
            vk::WriteDescriptorSet::default().dst_binding(0).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&depths),
            vk::WriteDescriptorSet::default().dst_binding(1).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&stencils),
            vk::WriteDescriptorSet::default().dst_binding(2).descriptor_type(vk::DescriptorType::STORAGE_IMAGE).image_info(&target),
        ];
        let constants: Vec<u8> = constants.iter().flat_map(|c| c.to_le_bytes()).collect();
        // SAFETY: recording, outside rendering, after a barrier, reading a
        // depth image in the layout to sample it through views of its aspects
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind_descriptors(self.commands, vk::PipelineBindPoint::COMPUTE, layout, &writes)?;
            compute_pushed(&mut self.pushed);
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
        }
        Ok(())
    }

    /// records a copy of a surface for the host to read later
    fn capture(&mut self, index: usize) -> Result<(), String> {
        self.end_rendering();
        self.materialize_clear(index, false);
        {
            let s = &mut self.surfaces[index];
            let watched = s.capture.as_ref().is_some_and(|capture| capture.watched);
            if let Some(capture) = &s.capture {
                if capture.read || watched {
                    s.captures_unread = 0;
                } else if capture.batch != 0 {
                    s.captures_unread = s.captures_unread.saturating_add(1);
                }
            }
            if !watched && s.captures_unread >= UNREAD_CAPTURES {
                // what it held went stale as the surface changed, see Surface::replaced
                s.uncaptured = true;
                return Ok(());
            }
        }
        // the CPU's copy comes down from the whole-scale image
        self.unhalve(index)?;
        self.mark(Work::Capture, false);
        let (width, height) = (self.surfaces[index].width, self.surfaces[index].height);
        let size = (width * height * 4) as u64;
        if self.surfaces[index].capture.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::TRANSFER_DST, true)?;
            self.surfaces[index].capture = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new(), read: false });
        }
        self.end_rendering();
        self.barrier();
        if self.scale > 1 {
            self.blit(index, false);
            self.barrier();
        }
        let batch = self.batch;
        let source = {
            let surface = &mut self.surfaces[index];
            let img = surface.native.as_mut().unwrap_or(&mut surface.image);
            transition_image(&self.device, self.commands, &mut self.barriers, img, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            img.image
        };
        let surface = &mut self.surfaces[index];
        let Some(capture) = surface.capture.as_mut() else { unreachable!("made above") };
        capture.read = false;
        let region = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width, height, depth: 1 })];
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // safe bc we're recording, outside rendering, into a buffer the size of the image, the host only reads it once this batch is done
        unsafe {
            self.unfenced = true;
            self.device.cmd_copy_image_to_buffer(self.commands, source, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, capture.buffer.buffer, &region);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        capture.batch = batch;
        capture.current = true;
        Ok(())
    }

    /// records a copy of a scaled surface turned upright, for showing it
    fn capture_screen(&mut self, index: usize) -> Result<(), String> {
        self.end_rendering();
        self.materialize_clear(index, false);
        self.materialize_clear(index, true);
        if self.direct {
            return self.upright_image(index, false);
        }
        self.mark(Work::Capture, false);
        // a row of the surface is a column of the screen
        let (width, height) = (self.surfaces[index].height * self.scale, self.surfaces[index].width * self.scale);
        let size = (width * height * 4) as u64;
        if self.surfaces[index].screen.is_none() {
            let buffer = self.buffer(size, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
            self.surfaces[index].screen = Some(Capture { buffer, batch: 0, current: false, watched: false, pictures: VecDeque::new(), read: false });
        }
        let (layout, pipeline) = self.upright_pipeline()?;
        let sampler = self.sampler(Filtering::OFF)?;
        self.end_rendering();
        self.barrier();
        let batch = self.batch;
        let src_view = {
            let surface = &mut self.surfaces[index];
            transition_image(&self.device, self.commands, &mut self.barriers, &mut surface.image, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            surface.image.view
        };
        let surface = &mut self.surfaces[index];
        let Some(screen) = surface.screen.as_mut() else { unreachable!("made above") };
        let source = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(src_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let pixels = [vk::DescriptorBufferInfo::default().buffer(screen.buffer.buffer).offset(0).range(size)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&source),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&pixels),
        ];
        let constants: Vec<u8> = [width as i32, height as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // safe bc we're recording, outside rendering,
        // from an image in SHADER_READ_ONLY_OPTIMAL into a buffer the size of the screen,
        // the host only reads it once this batch is done
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind_descriptors(self.commands, vk::PipelineBindPoint::COMPUTE, layout, &writes)?;
            compute_pushed(&mut self.pushed);
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        let Some(screen) = self.surfaces[index].screen.as_mut() else { unreachable!("made above") };
        screen.batch = batch;
        screen.current = true;
        Ok(())
    }

    /// records a surface turned upright into the image a presenter sharing the device draws it from, or its twin into the twin's
    /// the batch's first barrier waits for the presents submitted b4, which may still read the image
    fn upright_image(&mut self, index: usize, twin: bool) -> Result<(), String> {
        if self.samples_screens() {
            let batch = self.batch;
            let surface = &mut self.surfaces[index];
            let shot = Some(Shot { batch, generation: shot_generation(surface, twin), twin: twin && surface.twinned });
            match twin {
                true => surface.twin_shot = shot,
                false => surface.shot = shot,
            }
            return Ok(());
        }
        self.record_upright(index, twin)
    }

    /// whether a presenter sharing the device draws screens straight from their surfaces (see
    /// Shot), rather than from upright copies: frame generation copies the upright pictures.
    fn samples_screens(&self) -> bool {
        self.direct
            && self.direct_screens
            && crate::EXPERIMENT.load(std::sync::atomic::Ordering::Relaxed) & (1 << 21) == 0
            && !crate::backend::frame_generation_wanted()
    }

    /// the surface's picture that Shot left, while nothing changed it since.
    fn shot(&self, index: usize, twin: bool, batch: u64) -> bool {
        let surface = &self.surfaces[index];
        let shot = if twin { surface.twin_shot } else { surface.shot };
        shot.is_some_and(|shot| {
            shot.batch == batch && shot.twin == (twin && surface.twinned) && shot.generation == shot_generation(surface, twin)
        })
    }

    /// records a surface turned upright into its upright image, see upright_image.
    fn record_upright(&mut self, index: usize, twin: bool) -> Result<(), String> {
        // upright copies are at the whole scale
        self.unhalve(index)?;
        self.materialize_clears();
        self.mark(Work::Upright, false);
        // a row of the surface is a column of the screen
        let (width, height) = (self.surfaces[index].height * self.scale, self.surfaces[index].width * self.scale);
        let made = match twin {
            true => self.surfaces[index].twin_upright.is_some(),
            false => self.surfaces[index].upright.is_some(),
        };
        if !made {
            let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
            self.end_rendering();
            let image = self.image(width, height, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR)?;
            let upright = Some(Upright { image, batch: 0, current: false });
            match twin {
                true => self.surfaces[index].twin_upright = upright,
                false => self.surfaces[index].upright = upright,
            }
        }
        let (layout, pipeline) = self.upright_image_pipeline()?;
        let sampler = self.sampler(Filtering::OFF)?;
        self.end_rendering();
        self.barrier();
        let batch = self.batch;
        let (from_view, dst_view) = {
            let surface = &mut self.surfaces[index];
            let src_img = match &mut surface.twin {
                Some(t) if twin && surface.twinned => t,
                _ => &mut surface.image,
            };
            transition_image(&self.device, self.commands, &mut self.barriers, src_img, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            let from_view = src_img.view;
            let upright = match twin {
                true => surface.twin_upright.as_mut(),
                false => surface.upright.as_mut(),
            };
            let Some(upright) = upright else { unreachable!("made above") };
            transition_image(&self.device, self.commands, &mut self.barriers, &mut upright.image, vk::ImageLayout::GENERAL);
            upright.batch = batch;
            upright.current = true;
            (from_view, upright.image.view)
        };
        let source = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(from_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let target = [vk::DescriptorImageInfo::default().image_view(dst_view).image_layout(vk::ImageLayout::GENERAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&source),
            vk::WriteDescriptorSet::default()
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&target),
        ];
        let constants: Vec<u8> = [width as i32, height as i32].iter().flat_map(|c| c.to_le_bytes()).collect();
        // safe bc we're recording, outside rendering, then transitioning target to SHADER_READ_ONLY_OPTIMAL for presenter
        unsafe {
            self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
            self.bind_descriptors(self.commands, vk::PipelineBindPoint::COMPUTE, layout, &writes)?;
            compute_pushed(&mut self.pushed);
            self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &constants);
            self.unfenced = true;
            self.device.cmd_dispatch(self.commands, width.div_ceil(8), height.div_ceil(8), 1);
        }
        {
            let surface = &mut self.surfaces[index];
            let upright = match twin {
                true => surface.twin_upright.as_mut(),
                false => surface.upright.as_mut(),
            };
            if let Some(upright) = upright {
                transition_image(
                    &self.device,
                    self.commands,
                    &mut self.barriers,
                    &mut upright.image,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
            }
        }
        Ok(())
    }

    /// lays a light bloom over the color buffer the GPU holds at addr, size bytes of it, and
    /// brightens and saturates it, in place, see tone.comp: a title's 3D scene, where it would
    /// have laid its glow over it. false when the GPU holds no such buffer.
    pub(crate) fn tone<M: GpuMemory>(&mut self, memory: &mut M, addr: u32, size: u32, tone: &crate::ToneCopy) -> Result<bool, String> {
        self.materialize_clears();
        let kind = Kind::Color(ColorFormat::Rgba8);
        let found = self.surfaces.iter().position(|s| !s.retired && s.tiled && s.addr == addr && s.size() == size && s.kind == kind);
        let Some(index) = found else { return Ok(false) };
        let (width, height) = (self.surfaces[index].width, self.surfaces[index].height);
        self.begin()?;
        if self.surface(memory, addr, (width, height), kind, true)? != index {
            return Ok(false);
        }
        self.ensure_storage(index, false)?;
        let (layout, pipeline) = self.tone_pipeline()?;
        self.mark(Work::Tone, false);
        self.end_rendering();
        // the bloom's images, a quarter of the scene at 1x whatever the scale, so the bloom
        // costs the same at any scale
        let small = (width.div_ceil(4), height.div_ceil(4));
        let views = (self.tone_image(small, 0)?, self.tone_image(small, 1)?);
        let size = (self.columns(index), height * self.scale);
        self.barrier();
        let picture = &mut self.surfaces[index].image;
        transition_image(&self.device, self.commands, &mut self.barriers, picture, vk::ImageLayout::GENERAL);
        let infos = [picture.view, views.0, views.1].map(|view| [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)]);
        let writes: Vec<_> = infos
            .iter()
            .enumerate()
            .map(|(binding, info)| vk::WriteDescriptorSet::default().dst_binding(binding as u32).descriptor_type(vk::DescriptorType::STORAGE_IMAGE).image_info(info))
            .collect();
        // without a bloom only the last stage, the tone, runs
        let stages = if tone.bloom > 0.0 { 0..4 } else { 3..4 };
        for stage in stages {
            let mut bytes = Vec::with_capacity(44);
            for value in [size.0, size.1, small.0, small.1, stage] {
                bytes.extend((value as i32).to_le_bytes());
            }
            for value in [tone.lift, tone.gain, tone.contrast, tone.saturation, tone.bloom, tone.threshold] {
                bytes.extend(value.to_le_bytes());
            }
            // stage 0 runs a group of 8 by 8 for each pixel of the glow image
            let groups = match stage {
                0 => (small.0 * 8, small.1 * 8),
                3 => size,
                _ => small,
            };
            self.barrier();
            // SAFETY: recording, outside rendering, on images in the general layout made for
            // storage, each stage after a barrier on what the last wrote
            unsafe {
                self.device.cmd_bind_pipeline(self.commands, vk::PipelineBindPoint::COMPUTE, pipeline);
                self.bind_descriptors(self.commands, vk::PipelineBindPoint::COMPUTE, layout, &writes)?;
                compute_pushed(&mut self.pushed);
                self.device.cmd_push_constants(self.commands, layout, vk::ShaderStageFlags::COMPUTE, 0, &bytes);
                self.unfenced = true;
                self.device.cmd_dispatch(self.commands, groups.0.div_ceil(8), groups.1.div_ceil(8), 1);
            }
        }
        self.surfaces[index].changed();
        self.surfaces[index].guard_writes(memory);
        self.overdrawn(index, (0, height), None);
        Ok(true)
    }

    /// the view of the tone's image which (0 the glow, 1 the spread) of the size given, made
    /// the first time and kept in the general layout, see tone_images. called outside rendering.
    fn tone_image(&mut self, size: (u32, u32), which: usize) -> Result<vk::ImageView, String> {
        if let Some((_, _, image)) = self.tone_images.iter().find(|(made, kind, _)| (*made, *kind) == (size, which)) {
            return Ok(image.view);
        }
        let mut image = self.image(size.0, size.1, vk::Format::R16G16B16A16_SFLOAT, vk::ImageUsageFlags::STORAGE, vk::ImageAspectFlags::COLOR)?;
        transition_image(&self.device, self.commands, &mut self.barriers, &mut image, vk::ImageLayout::GENERAL);
        let view = image.view;
        self.tone_images.push((size, which, image));
        Ok(view)
    }

    /// are screens shown straight from images on the GPU
    pub(crate) fn direct(&self) -> bool {
        self.direct
    }

    /// the image a screen's picture (or the in between one) is upright in, read back, and its width, it waits for the GPU
    pub(crate) fn upright_pixels(&mut self, screen: ScreenRef, twin: bool) -> Result<(Vec<u8>, u32), String> {
        self.materialize_clears();
        let (row_pixels, rows) = screen.size;
        let index = self.surfaces.iter().position(|s| !s.retired && s.addr == screen.addr && s.width == row_pixels && s.height == rows).ok_or("no surface")?;
        if self.samples_screens() {
            // no upright copy was made, the surface still holds the picture
            if !self.shot(index, twin, screen.batch) {
                return Err("the picture is gone".into());
            }
            self.begin()?;
            self.record_upright(index, twin)?;
            let surface = &mut self.surfaces[index];
            let made = if twin { surface.twin_upright.as_mut() } else { surface.upright.as_mut() };
            if let Some(upright) = made {
                upright.batch = screen.batch;
            }
        } else if !twin {
            self.upright_deferred(index, screen.batch)?;
        }
        let (width, height) = (rows * self.scale, row_pixels * self.scale);
        let buffer = self.buffer(u64::from(width * height * 4), vk::BufferUsageFlags::TRANSFER_DST, true)?;
        self.begin()?;
        self.end_rendering();
        self.unfenced = true;
        self.barrier();
        let image = {
            let surface = &mut self.surfaces[index];
            let upright = match twin {
                true => surface.twin_upright.as_mut().filter(|u| u.batch == screen.batch),
                false => surface.upright.as_mut(),
            };
            let upright = upright.ok_or("nothing upright")?;
            transition_image(&self.device, self.commands, &mut self.barriers, &mut upright.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            upright.image.image
        };
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width, height, depth: 1 });
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // safe bc we're recording, outside rendering, into a buffer the image fits
        unsafe {
            self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buffer.buffer, &[region]);
            self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host));
        }
        {
            let surface = &mut self.surfaces[index];
            let upright = match twin {
                true => surface.twin_upright.as_mut(),
                false => surface.upright.as_mut(),
            };
            if let Some(upright) = upright {
                transition_image(
                    &self.device,
                    self.commands,
                    &mut self.barriers,
                    &mut upright.image,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
            }
        }
        self.submit()?;
        self.wait()?;
        // safe bc the GPU is done w/ the buffer, which is mapped and goes right after
        unsafe {
            if buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                self.device.invalidate_mapped_memory_ranges(&range).map_err(vk_error("invalidate memory"))?;
            }
            let pixels = std::slice::from_raw_parts(buffer.mapped, (width * height * 4) as usize).to_vec();
            self.device.destroy_buffer(buffer.buffer, None);
            self.device.free_memory(buffer.memory, None);
            Ok((pixels, width))
        }
    }

    /// the image a screen's picture is upright in, for a presenter sharing the device,
    /// and where the screen's pixels lie in it, none once a later picture took its image
    /// the batch that drew it goes to the GPU first, so it runs b4 whatever the presenter submits next
    pub(crate) fn screen_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        self.upright_screen(screen, false)
    }

    /// a screen's picture or the in between one, upright RGBA like the screen shows it, plus the scale it's at,
    /// read back from the GPU, which it waits for
    pub(crate) fn upright_picture(&mut self, screen: ScreenRef, between: bool) -> Option<Picture> {
        let (pixels, _) = self.upright_pixels(screen, between).ok()?;
        Some((crop(Arc::new(pixels), screen, self.scale), self.scale))
    }

    /// the image the picture between a screen's picture and the one b4 is upright in,
    /// like screen_image has the screen's own, none when the transfer that left it left none
    pub(crate) fn between_image(&mut self, screen: ScreenRef) -> Result<Option<crate::GpuScreen>, String> {
        self.upright_screen(screen, true)
    }

    /// turns a picture upright that its transfer left for when a screen shows it, see Shot
    fn upright_deferred(&mut self, index: usize, batch: u64) -> Result<(), String> {
        let surface = &self.surfaces[index];
        let made = surface.upright.as_ref().is_some_and(|upright| upright.current && upright.batch >= batch);
        if made || !self.shot(index, false, batch) {
            return Ok(());
        }
        self.begin()?;
        self.record_upright(index, false)
    }

    /// puts an image of a surface's in the layout a presenter reads it in, and hands the GPU what the presenter's own
    /// submission has to come after, the batch that drew it and the change of layout, gives its view and the image
    fn hand_over(
        &mut self,
        index: usize,
        layout: vk::ImageLayout,
        batch: u64,
        pick: impl Fn(&mut Surface) -> &mut Image,
    ) -> Result<(vk::ImageView, vk::Image), String> {
        let moves = pick(&mut self.surfaces[index]).layout != layout;
        if moves {
            self.begin()?;
            self.end_rendering();
        }
        let image = pick(&mut self.surfaces[index]);
        transition_image(&self.device, self.commands, &mut self.barriers, image, layout);
        let handles = (image.view, image.image);
        // the batch being recorded can have moved it there before this, for a transfer that read it
        if moves || image.submitted != layout || batch >= self.batch {
            self.submit()?;
        }
        Ok(handles)
    }

    fn upright_screen(&mut self, screen: ScreenRef, twin: bool) -> Result<Option<crate::GpuScreen>, String> {
        if !self.direct {
            return Ok(None);
        }
        let (row_pixels, rows) = screen.size;
        let found = self.surfaces.iter().position(|s| {
            !s.retired && s.addr == screen.addr && s.width == row_pixels && s.height == rows && s.kind == Kind::Color(screen.format) && !s.tiled
        });
        let Some(index) = found else { return Ok(None) };
        // the presenter reads the surface in a submission of its own: a fill waiting on it
        // goes to the GPU first, the other surfaces' keep waiting
        if self.surfaces[index].pending_clear.iter().any(Option::is_some) {
            self.end_rendering();
            self.materialize_clear(index, false);
            self.materialize_clear(index, true);
            self.submit()?;
        }
        let (first, count) = screen.rows;
        if self.samples_screens() {
            // a screen's buffer a halved picture went to is shown from its half-scale image
            let scale = self.surface_scale(index);
            let rect = [first * scale, (row_pixels - screen.columns) * scale, count * scale, screen.columns * scale];
            if !self.shot(index, twin, screen.batch) {
                return Ok(None);
            }
            let layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            let (view, image) = self.hand_over(index, layout, screen.batch, |surface| shown_image(surface, twin))?;
            // the surface has a row per column of the screen, rows bottom first and each running up
            // the screen, as upright.comp reads it: the upright picture's (x, y) is the surface's
            // (height - y, width - x), here in pixels of the surface, which the presenter's
            // transposed texture coordinates (1 - v, 1 - u) land on
            let (width, height) = ((row_pixels * scale) as f32, (rows * scale) as f32);
            let (left, right) = ((first * scale) as f32, ((first + count) * scale) as f32);
            let (top, bottom) = (((row_pixels - screen.columns) * scale) as f32, (row_pixels * scale) as f32);
            let (x0, x1) = (width - bottom, width - top);
            let (y0, y1) = (height - right, height - left);
            return Ok(Some(crate::GpuScreen {
                view,
                image,
                layout,
                rect,
                batch: screen.batch,
                area: [x0 / width, y0 / height, (x1 - x0) / width, (y1 - y0) / height],
                bounds: [(x0 + 0.5) / width, (y0 + 0.5) / height, (x1 - 0.5) / width, (y1 - 0.5) / height],
                transposed: true,
            }));
        }
        if !twin {
            self.upright_deferred(index, screen.batch)?;
        }
        // upright copies are at the whole scale, see record_upright
        let scale = self.scale;
        let rect = [first * scale, (row_pixels - screen.columns) * scale, count * scale, screen.columns * scale];
        let upright = match twin {
            true => self.surfaces[index].twin_upright.as_ref(),
            false => self.surfaces[index].upright.as_ref(),
        };
        // the picture in between is drawn along with the screen's own, a later one is no part of this picture
        let shows = |upright: &&Upright| if twin { upright.batch == screen.batch } else { upright.current && upright.batch >= screen.batch };
        let Some(upright) = upright.filter(shows) else {
            return Ok(None);
        };
        let ready_batch = upright.batch;
        // frame generation copies the picture out of the general layout, a presenter samples it in the one made for that
        let layout = match crate::backend::frame_generation_wanted() {
            true => vk::ImageLayout::GENERAL,
            false => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        };
        let (view, image) = self.hand_over(index, layout, ready_batch, |surface| {
            let upright = if twin { &mut surface.twin_upright } else { &mut surface.upright };
            &mut upright.as_mut().expect("found above").image
        })?;
        // the rows of the surface the screen shows are columns of the upright picture,
        // the pixels of each run down it from the bottom of a row
        let (width, height) = ((rows * scale) as f32, (row_pixels * scale) as f32);
        let (left, right) = ((first * scale) as f32, ((first + count) * scale) as f32);
        let (top, bottom) = (((row_pixels - screen.columns) * scale) as f32, (row_pixels * scale) as f32);
        Ok(Some(crate::GpuScreen {
            view,
            image,
            layout,
            rect,
            batch: screen.batch,
            area: [left / width, top / height, (right - left) / width, (bottom - top) / height],
            bounds: [(left + 0.5) / width, (top + 0.5) / height, (right - 0.5) / width, (bottom - 0.5) / height],
            transposed: false,
        }))
    }

    /// the newest picture a display transfer left in a buffer for a screen,
    /// while guest memory still holds what the transfer wrote there or the GPU hasn't written it back yet
    /// from now on each picture it gets is kept as its batch finishes
    pub(crate) fn screen(&mut self, addr: u32, (width, height): (u32, u32), stride: u32, format: ColorFormat, guest: &[u8]) -> Option<ScreenRef> {
        // the buffer the screen is rows of, maybe some rows into it
        let row_bytes = stride * Kind::Color(format).bytes();
        let found = self.surfaces.iter().position(|s| {
            !s.retired
                && s.kind == Kind::Color(format)
                && !s.tiled
                && s.width == stride
                && stride >= width
                && addr >= s.addr
                && (addr - s.addr).is_multiple_of(row_bytes)
                && (addr - s.addr) / row_bytes + height <= s.height
        })?;
        let batch = self.batch;
        let sampling = self.samples_screens();
        let s = &mut self.surfaces[found];
        s.asked = batch;
        let first = (addr - s.addr) / row_bytes;
        let shown = (first * row_bytes) as usize..((first + height) * row_bytes) as usize;
        if s.dirty.is_none() && !s.shadows(shown, guest) {
            return None;
        }
        let (surface, size) = (s.addr, (s.width, s.height));
        // the picture a transfer left in the surface while nothing changed it, see Shot
        let left = s.shot.filter(|shot| shot.generation == s.generation).map(|shot| shot.batch);
        let batch = if sampling {
            left?
        } else if self.direct {
            left.or_else(|| s.upright.as_ref().filter(|upright| upright.current).map(|upright| upright.batch))?
        } else {
            let screen = s.screen.as_mut().filter(|screen| screen.current)?;
            screen.watched = true;
            screen.batch
        };
        Some(ScreenRef { addr: surface, size, format, batch, rows: (first, height), columns: width })
    }

    /// a screen's picture upright, RGBA like the screen shows it, plus the scale it's at,
    /// waiting for the GPU to finish it when it hasn't yet, none once a later picture took its buffer
    pub(crate) fn picture(&mut self, screen: ScreenRef) -> Result<Option<Picture>, String> {
        self.materialize_clears();
        // a presenter sharing the device has the pictures, the host none
        if self.direct {
            return Ok(None);
        }
        let (width, height) = screen.size;
        let find = |surfaces: &[Surface]| {
            surfaces.iter().position(|s| {
                s.addr == screen.addr && s.width == width && s.height == height && s.kind == Kind::Color(screen.format) && !s.tiled
            })
        };
        let picture = |surfaces: &[Surface], index: usize| {
            let capture = surfaces[index].screen.as_ref()?;
            capture.pictures.iter().find(|(batch, _)| *batch == screen.batch).map(|(_, image)| image.clone())
        };
        let Some(index) = find(&self.surfaces) else { return Ok(None) };
        let scale = self.scale;
        let crop = |image: Arc<Vec<u8>>| Some((crop(image, screen, scale), scale));
        if let Some(image) = picture(&self.surfaces, index) {
            return Ok(crop(image));
        }
        // the buffer holds it till a later picture gets drawn over it
        if self.surfaces[index].screen.as_ref().is_none_or(|capture| capture.batch != screen.batch) {
            return Ok(None);
        }
        let t = std::time::Instant::now();
        let done = self.wait_for(screen.batch);
        note_caller(Caller::Picture, t);
        done?;
        if let Some(image) = picture(&self.surfaces, index) {
            return Ok(crop(image));
        }
        // its batch finished b4 a screen showed the surface
        self.read_picture(index)?;
        Ok(picture(&self.surfaces, index).and_then(crop))
    }

    /// reads the picture a finished batch left in a surface's screen buffer
    fn read_picture(&mut self, index: usize) -> Result<(), String> {
        self.materialize_clears();
        let Some(capture) = self.surfaces[index].screen.as_mut() else { return Ok(()) };
        let buffer = &capture.buffer;
        if buffer.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
            // safe bc the memory is mapped and the GPU is done w/ it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        // safe bc the batch that filled the buffer is done, and nothing writes it again b4 this returns
        let data = unsafe { std::slice::from_raw_parts(buffer.mapped, buffer.size as usize) };
        capture.pictures.push_back((capture.batch, Arc::new(data.to_vec())));
        while capture.pictures.len() > 2 {
            capture.pictures.pop_front();
        }
        Ok(())
    }

    /// Dynamic-rendering transfer pipeline, created only when a fragment transfer is used.
    fn fragment_transfer_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.fragment_transfer.is_none() {
            let spirv = include_bytes!("../../shaders/transfer.frag.spv");
            self.fragment_transfer = Some(self.full_screen(spirv, TRANSFER_CONSTANTS as u32 * 4, COLOR_FORMAT, 1)?);
        }
        let pass = self.fragment_transfer.as_ref().expect("made above");
        Ok((pass.layout, pass.pipeline))
    }

    /// a pipeline that draws one triangle over all of an image of the format, reading one other, with so many bytes of
    /// push constants.
    fn full_screen(&self, spirv: &[u8], constants: u32, format: vk::Format, samples: u32) -> Result<Compute, String> {
        // SAFETY: device object creation with create infos alive for each call. On
        // failure all objects created here are released; modules are no longer needed
        // once the pipeline is compiled (the fragment module follows Compute's lifetime).
        unsafe {
            let module = |spirv: &[u8]| -> Result<vk::ShaderModule, String> {
                let words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
                self.device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(vk_error("create a transfer shader"))
            };
            let vertex = module(include_bytes!("../../shaders/transfer.vert.spv"))?;
            let mut shader = vk::ShaderModule::null();
            let mut set_layout = vk::DescriptorSetLayout::null();
            let mut layout = vk::PipelineLayout::null();
            let result = (|| -> Result<vk::Pipeline, String> {
                shader = module(spirv)?;
                let bindings = [vk::DescriptorSetLayoutBinding::default().binding(0).descriptor_count(1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).stage_flags(vk::ShaderStageFlags::FRAGMENT)];
                set_layout = self.device.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default()
                    .flags(set_layout_flags(self.pushes)).bindings(&bindings), None)
                    .map_err(vk_error("create transfer descriptors"))?;
                let sets = [set_layout];
                let ranges = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::FRAGMENT).size(constants)];
                let ranges = if constants == 0 { &[][..] } else { &ranges[..] };
                layout = self.device.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&sets).push_constant_ranges(ranges), None).map_err(vk_error("create transfer layout"))?;
                let stages = [
                    vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vertex).name(c"main"),
                    vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(shader).name(c"main"),
                ];
                let input = vk::PipelineVertexInputStateCreateInfo::default();
                let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
                let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
                let raster = vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL)
                    .cull_mode(vk::CullModeFlags::NONE).line_width(1.0);
                let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::from_raw(samples));
                let attachments = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
                let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
                let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
                let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
                let formats = [format];
                let mut rendering = vk::PipelineRenderingCreateInfo::default();
                let tests = vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_write_enable(true).depth_compare_op(vk::CompareOp::ALWAYS);
                rendering = match format == COLOR_FORMAT {
                    true => rendering.color_attachment_formats(&formats),
                    false => rendering.depth_attachment_format(format).stencil_attachment_format(format),
                };
                let blend = if format == COLOR_FORMAT { blend } else { vk::PipelineColorBlendStateCreateInfo::default() };
                let info = vk::GraphicsPipelineCreateInfo::default().stages(&stages).vertex_input_state(&input)
                    .input_assembly_state(&assembly).viewport_state(&viewport).rasterization_state(&raster)
                    .multisample_state(&samples).depth_stencil_state(&tests).color_blend_state(&blend).dynamic_state(&dynamic)
                    .layout(layout).push_next(&mut rendering);
                self.device.create_graphics_pipelines(self.pipeline_cache, &[info], None).map(|pipelines| pipelines[0])
                    .map_err(|(pipelines, error)| {
                        for pipeline in pipelines { self.device.destroy_pipeline(pipeline, None); }
                        format!("could not create transfer pipeline, {error}")
                    })
            })();
            self.device.destroy_shader_module(vertex, None);
            match result {
                Ok(pipeline) => Ok(Compute { shader, set_layout, layout, pipeline }),
                Err(error) => {
                    self.device.destroy_pipeline_layout(layout, None);
                    self.device.destroy_descriptor_set_layout(set_layout, None);
                    self.device.destroy_shader_module(shader, None);
                    Err(error)
                }
            }
        }
    }

    /// the pipeline display transfers run on, made the first time
    fn transfer_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.transfer.is_none() {
            let images = [vk::DescriptorType::COMBINED_IMAGE_SAMPLER, vk::DescriptorType::STORAGE_IMAGE];
            self.transfer = Some(self.compute(TRANSFER_SPIRV, &images, TRANSFER_CONSTANTS as u32 * 4)?);
        }
        let transfer = self.transfer.as_ref().expect("made above");
        Ok((transfer.layout, transfer.pipeline))
    }

    /// the pipeline screens get turned upright into an image w/, for a presenter sharing the device, made the first time
    fn upright_image_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.upright_image.is_none() {
            let bindings = [vk::DescriptorType::COMBINED_IMAGE_SAMPLER, vk::DescriptorType::STORAGE_IMAGE];
            self.upright_image = Some(self.compute(UPRIGHT_IMAGE_SPIRV, &bindings, 2 * 4)?);
        }
        let upright = self.upright_image.as_ref().expect("made above");
        Ok((upright.layout, upright.pipeline))
    }

    /// the pipeline scaled screens get turned upright w/, made the first time
    fn upright_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.upright.is_none() {
            let bindings = [vk::DescriptorType::COMBINED_IMAGE_SAMPLER, vk::DescriptorType::STORAGE_BUFFER];
            self.upright = Some(self.compute(UPRIGHT_SPIRV, &bindings, 2 * 4)?);
        }
        let upright = self.upright.as_ref().expect("made above");
        Ok((upright.layout, upright.pipeline))
    }

    /// the pipeline the bloom and brightening run on, see tone, made the
    /// first time.
    fn tone_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.tone.is_none() {
            self.tone = Some(self.compute(TONE_SPIRV, &[vk::DescriptorType::STORAGE_IMAGE; 3], 11 * 4)?);
        }
        let tone = self.tone.as_ref().expect("made above");
        Ok((tone.layout, tone.pipeline))
    }

    /// makes the pipelines of the transfers, the upright screens, depth
    /// reads and tone, which are otherwise made on first use, and says how
    /// many there are.
    pub(crate) fn make_fixed_pipelines(&mut self) -> Result<usize, String> {
        let made = [
            self.transfer_pipeline()?,
            self.fragment_transfer_pipeline()?,
            self.upright_pipeline()?,
            self.upright_image_pipeline()?,
            self.depth_pipeline()?,
            self.tone_pipeline()?,
        ];
        Ok(made.len())
    }

    /// whether this run writes the kept pipelines, see lock_kept.
    pub(crate) fn saves_pipelines(&self) -> bool {
        self.saves_pipelines && self.kept_pipelines.is_some()
    }

    /// the pipelines queued and not made yet, after waiting up to wait for
    /// one to come in.
    pub(crate) fn pipelines_left(&mut self, wait: std::time::Duration) -> usize {
        if self.compiler.outstanding > 0 {
            if let Ok(made) = self.compiler.made.recv_timeout(wait) {
                self.compiler.outstanding -= 1;
                self.take(made);
            }
        }
        self.collect();
        self.compiler.outstanding
    }

    /// the pipeline textures get read out of depth buffers w/, made the first time
    fn depth_pipeline(&mut self) -> Result<(vk::PipelineLayout, vk::Pipeline), String> {
        if self.depth.is_none() {
            let bindings = [vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::STORAGE_IMAGE];
            self.depth = Some(self.compute(DEPTH_SPIRV, &bindings, 5 * 4)?);
        }
        let depth = self.depth.as_ref().expect("made above");
        Ok((depth.layout, depth.pipeline))
    }

    /// a compute pipeline running spirv, w/ a pushed descriptor per binding and push constants of push bytes
    fn compute(&self, spirv: &[u8], bindings: &[vk::DescriptorType], push: u32) -> Result<Compute, String> {
        // safe bc it's plain object creation on our device, w/ create infos that live as long as each call
        unsafe {
            let words = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|e| e.to_string())?;
            let shader = self
                .device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                .map_err(vk_error("create a shader module"))?;
            let bindings: Vec<_> = bindings
                .iter()
                .enumerate()
                .map(|(binding, &kind)| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding as u32)
                        .descriptor_type(kind)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            let set_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().flags(set_layout_flags(self.pushes)).bindings(&bindings),
                    None,
                )
                .map_err(vk_error("create a descriptor set layout"))?;
            let set_layouts = [set_layout];
            let ranges = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(push)];
            let layout = self
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&ranges),
                    None,
                )
                .map_err(vk_error("create a pipeline layout"))?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(shader)
                .name(c"main");
            let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
            let pipeline = self
                .device
                .create_compute_pipelines(self.pipeline_cache, &[info], None)
                .map_err(|(_, error)| format!("could not create a pipeline, {error}"))?[0];
            Ok(Compute { shader, set_layout, layout, pipeline })
        }
    }

    /// hands the batch being recorded to the GPU w/o waiting for it
    /// recording goes on in another command buffer, once the GPU's done w/ the batch that used it last
    fn submit(&mut self) -> Result<(), String> {
        // a fill waits for the next rendering into its buffer across batches: everything that
        // reads or writes the image some other way clears it first. what a screen may show
        // straight from the GPU, read in a submission of the presenter's, is cleared now.
        let shown: Vec<vk::Image> = self
            .surfaces
            .iter()
            .filter(|s| s.pending_clear.iter().any(Option::is_some))
            .filter(|s| s.screen.is_some() || s.upright.is_some() || s.twin_upright.is_some() || s.shot.is_some() || s.twin_shot.is_some())
            .flat_map(|s| [Some(s.image.image), s.twin.as_ref().map(|t| t.image)])
            .flatten()
            .collect();
        if !shown.is_empty() {
            self.materialize_clears_of(&shown);
        }
        let _timed = crate::timed(4);
        if !self.recording {
            return Ok(());
        }
        self.end_rendering();
        if let Some(error) = self.unbound.take() {
            return Err(error);
        }
        self.mark(Work::Other, true);
        if let Some(&pool) = self.timing.as_ref().and_then(|timing| timing.statistics.as_ref()?.get(&self.commands)) {
            // safe bc it was begun when the batch began, outside rendering
            unsafe { self.device.cmd_end_query(self.commands, pool, 0) };
        }
        self.retire_finished()?;
        if self.free.is_empty() {
            let t = std::time::Instant::now();
            let done = self.block(Wait::Room);
            note_caller(Caller::Room, t);
            done?;
        }
        // SAFETY: the command buffer is recording and gets submitted once
        let submitted = unsafe {
            self.device.end_command_buffer(self.commands).map_err(vk_error("end a command buffer")).and_then(|()| {
                let buffers = [self.commands];
                let submit = [vk::SubmitInfo::default().command_buffers(&buffers)];
                self.device.queue_submit(self.queue, &submit, self.fence).map_err(vk_error("submit"))
            })
        };
        // the buffer records no more either way: a barrier recorded into it
        // after a failed end or submit, a lost device's, crashes the driver
        self.recording = false;
        submitted?;
        let next = self.free.pop().expect("a frame was freed above");
        let submitted = Frame {
            commands: std::mem::replace(&mut self.commands, next.commands),
            fence: std::mem::replace(&mut self.fence, next.fence),
            ring: std::mem::replace(&mut self.ring, next.ring),
            sets: std::mem::replace(&mut self.sets, next.sets),
            pending: Some(self.batch),
        };
        self.in_flight.push_back(submitted);
        for surface in &mut self.surfaces {
            surface.checked = false;
            let uprights = [&mut surface.upright, &mut surface.twin_upright].into_iter().flatten().map(|upright| &mut upright.image);
            for image in [Some(&mut surface.image), surface.half.as_mut(), surface.twin.as_mut()].into_iter().flatten().chain(uprights) {
                image.submitted = image.layout;
            }
        }
        self.used = 0;
        self.tables = None;
        self.copied_tables.clear();
        self.programs.clear();
        self.uniforms.at = None;
        self.shading.at = None;
        self.batch += 1;

        // textures nobody drew w/ for a while go, long after the GPU last used them
        let batch = self.batch;
        let stale: Vec<usize> = self.textures.iter().filter(|(_, t)| batch - t.used > 600).map(|(&k, _)| k).collect();
        for key in stale {
            if let Some(texture) = self.textures.remove(&key) {
                self.destroy_image(&texture.image);
            }
        }
        // HD movie images and staging go once no movie has been drawn for a while
        if self.movie_images.iter().all(|held| batch - held.used > MOVIE_IDLE) && self.movie_staging.iter().all(|(_, used)| batch - used > MOVIE_IDLE) {
            for held in std::mem::take(&mut self.movie_images) {
                self.destroy_image(&held.image);
            }
            for (buffer, _) in std::mem::take(&mut self.movie_staging) {
                self.destroy_buffer(&buffer);
            }
        }
        for twin in [false, true] {
            let stale: Vec<DrawnTexture> = self.copies(twin).iter().filter(|(_, c)| batch - c.used > 600).map(|(&k, _)| k).collect();
            for key in stale {
                if let Some(copy) = self.copies(twin).remove(&key) {
                    self.destroy_image(&copy.image);
                }
            }
        }
        self.let_go_of_pictures();
        Ok(())
    }

    /// do the pictures take most of the room they may, in bytes or in how many there are
    fn crowded(&self) -> bool {
        self.replaced_bytes > self.replaced_budget / 8 * 7 || self.replaced.len() > self.replaced_most / 8 * 7
    }

    /// pictures read for textures no longer drawn go instead of waiting in memory to be uploaded
    /// uploaded ones stay, unless they take most of the room they may, then the ones unused for a second or so go,
    /// longest unused first, none a batch in flight may still read
    fn let_go_of_pictures(&mut self) {
        let batch = self.batch;
        self.waiting.retain(|_, (material, asked)| {
            let wanted = batch - *asked <= WAITING_IDLE;
            if !wanted {
                material.release();
            }
            wanted
        });
        // copies done for textures no longer drawn, their buffers are free
        let idle: Vec<u64> = self.copying.iter().filter(|(_, copy)| batch - copy.used > WAITING_IDLE && copy.done.load(Ordering::Acquire)).map(|(&hash, _)| hash).collect();
        for hash in idle {
            if let Some(copy) = self.copying.remove(&hash) {
                self.keep_staging(copy.staging);
            }
        }
        if !self.crowded() {
            return;
        }
        let mut idle: Vec<(u64, u64)> = self
            .replaced
            .iter()
            .filter(|(_, replaced)| batch - replaced.used > REPLACED_IDLE)
            .map(|(&hash, replaced)| (replaced.used, hash))
            .collect();
        idle.sort_unstable();
        for (_, hash) in idle {
            if self.replaced_bytes <= self.replaced_budget / 4 * 3 && self.replaced.len() <= self.replaced_most / 4 * 3 {
                break;
            }
            if let Some(replaced) = self.replaced.remove(&hash) {
                self.destroy_image(&replaced.image);
                self.replaced_bytes -= replaced.bytes;
            }
        }
    }

    /// waits for the GPU to finish everything handed to it
    fn wait(&mut self) -> Result<(), String> {
        while !self.in_flight.is_empty() {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    /// waits for a batch, handing it to the GPU first if it's the one being recorded
    fn wait_for(&mut self, batch: u64) -> Result<(), String> {
        if batch == self.batch {
            self.submit()?;
        }
        while self.in_flight.front().is_some_and(|frame| frame.pending.is_some_and(|pending| pending <= batch)) {
            self.block(Wait::Done)?;
        }
        Ok(())
    }

    /// retires the oldest batch in flight, timing the wait for it when the GPU's times are being measured
    fn block(&mut self, why: Wait) -> Result<(), String> {
        let start = self.timing.is_some().then(std::time::Instant::now);
        self.retire_oldest()?;
        if let (Some(start), Some(timing)) = (start, self.timing.as_mut()) {
            let waited = &mut timing.waited[why as usize];
            waited.0 += start.elapsed().as_secs_f64() * 1e3;
            waited.1 += 1;
        }
        Ok(())
    }

    /// frees the batches the GPU already finished, oldest first
    fn retire_finished(&mut self) -> Result<(), String> {
        while let Some(frame) = self.in_flight.front() {
            // safe bc it's a fence of ours, submitted w/ its batch
            let done = unsafe { self.device.get_fence_status(frame.fence) }.map_err(vk_error("ask the GPU"))?;
            if !done {
                break;
            }
            self.retire_oldest()?;
        }
        Ok(())
    }

    /// binds the descriptors the writes describe for the dispatches or draws recorded next:
    /// pushed, or written into a new set of the batch's where pushes are off. a set gets only
    /// what the writes hold, so draws then write every binding they use.
    fn bind_descriptors(
        &mut self,
        commands: vk::CommandBuffer,
        point: vk::PipelineBindPoint,
        layout: vk::PipelineLayout,
        writes: &[vk::WriteDescriptorSet],
    ) -> Result<(), String> {
        if self.pushes {
            // SAFETY: recording, the writes match the layout's pushed set
            unsafe { self.push.cmd_push_descriptor_set(commands, point, layout, 0, writes) };
            return Ok(());
        }
        let set_layout = if layout == self.layout {
            self.set_layout
        } else {
            [&self.transfer, &self.fragment_transfer, &self.spread[0], &self.spread[1], &self.depth, &self.upright, &self.upright_image, &self.tone]
                .into_iter()
                .flatten()
                .find(|compute| compute.layout == layout)
                .map(|compute| compute.set_layout)
                .ok_or("descriptors for a pipeline layout that isn't ours")?
        };
        let set = self.sets.allocate(&self.device, set_layout)?;
        let mut into = [vk::WriteDescriptorSet::default(); BINDINGS];
        assert!(writes.len() <= BINDINGS, "{} descriptor writes, at most {BINDINGS}", writes.len());
        for (into, write) in into.iter_mut().zip(writes) {
            *into = write.dst_set(set);
        }
        // SAFETY: a new set of this batch, recording, the writes match its layout
        unsafe {
            self.device.update_descriptor_sets(&into[..writes.len()], &[]);
            self.device.cmd_bind_descriptor_sets(commands, point, layout, 0, &[set], &[]);
        }
        Ok(())
    }

    /// waits for the oldest batch in flight and frees what it used
    fn retire_oldest(&mut self) -> Result<(), String> {
        let Some(mut frame) = self.in_flight.pop_front() else { return Ok(()) };
        // safe bc the fence belongs to the batch, and the command buffer only gets reset once the GPU is done w/ it
        unsafe {
            let start = std::time::Instant::now();
            let waited = self.device.wait_for_fences(&[frame.fence], true, u64::MAX);
            note_wait(&FENCE_WAITS, start);
            waited.map_err(vk_error("wait for the GPU"))?;
            self.device.reset_fences(&[frame.fence]).map_err(vk_error("reset a fence"))?;
            self.device
                .reset_command_buffer(frame.commands, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error("reset a command buffer"))?;
        }
        frame.sets.reset(&self.device)?;
        let batch = frame.pending.take();
        self.add_times(frame.commands)?;
        self.free.push(frame);
        // the buffers pictures were uploaded from in it
        if let Some(batch) = batch {
            let (done, waiting) = std::mem::take(&mut self.staged).into_iter().partition(|&(staged, _)| staged <= batch);
            self.staged = waiting;
            for (_, buffer) in done {
                self.keep_staging(buffer);
            }
        }
        // pictures for screens get read out b4 a later batch can draw over them
        for index in 0..self.surfaces.len() {
            let finished = self.surfaces[index].screen.as_ref().is_some_and(|capture| capture.watched && Some(capture.batch) == batch);
            if finished {
                self.read_picture(index)?;
            }
        }
        Ok(())
    }

    /// at debug level for zakuro_gpu::writeback, the surfaces a write-back is about to bring down
    /// and what asked for it
    fn log_write_back(&self, why: std::fmt::Arguments, dirty: &[usize]) {
        if dirty.is_empty() || !log::log_enabled!(target: "zakuro_gpu::writeback", log::Level::Debug) {
            return;
        }
        let what: Vec<String> = dirty
            .iter()
            .map(|&i| {
                let s = &self.surfaces[i];
                format!("0x{:08X} {}x{} {:?}{}", s.addr, s.width, s.height, s.kind, if s.tiled { "" } else { " linear" })
            })
            .collect();
        log::debug!(target: "zakuro_gpu::writeback", "{why} writes back {}", what.join(", "));
    }

    /// writes the given surfaces back to guest memory, from their captures when those still hold them,
    /// otherwise running the batch and reading them back
    fn write_back<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        // only what is read back needs its clear on the GPU first: the other buffers' clears
        // keep waiting for the passes that begin with them (LOAD_OP_CLEAR), as memory holds
        // the fills already
        for &index in &dirty {
            self.unhalve(index)?;
            if self.surfaces[index].pending_clear.iter().any(Option::is_some) {
                self.end_rendering();
                self.materialize_clear(index, false);
                self.materialize_clear(index, true);
            }
        }
        let start = std::time::Instant::now();
        let result = self.write_back_inner(memory, dirty);
        note_wait(&READBACKS, start);
        result
    }

    fn write_back_inner<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        self.mark(Work::Download, false);
        let (captured, others): (Vec<usize>, Vec<usize>) =
            dirty.into_iter().partition(|&i| self.surfaces[i].captured().is_some());
        for &i in &others {
            // the CPU does read it after all
            let s = &mut self.surfaces[i];
            s.uncaptured = false;
            s.captures_unread = 0;
        }
        if !others.is_empty() {
            self.run(memory, others)?;
        }
        for i in captured {
            // running the others may have finished it already
            let Some(capture) = self.surfaces[i].captured() else { continue };
            let batch = capture.batch;
            self.wait_for(batch)?;
            let Some(capture) = self.surfaces[i].captured() else { continue };
            let buffer = &capture.buffer;
            let buffer_size = buffer.size;
            let _ = buffer_size;
            if buffer.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(buffer.memory).offset(0).size(vk::WHOLE_SIZE)];
                // safe bc the memory is mapped and the GPU is done w/ it
                unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
            }
            // safe bc the batch that filled the buffer is done, and nothing writes it again b4 this returns
            let data = unsafe { std::slice::from_raw_parts(buffer.mapped, buffer.size as usize) };
            self.store(memory, i, data);
            if let Some(capture) = self.surfaces[i].capture.as_mut() {
                capture.read = true;
            }
        }
        Ok(())
    }

    /// runs what the batch recorded, then reads the given surfaces back and writes them to guest memory
    fn run<M: GpuMemory>(&mut self, memory: &mut M, dirty: Vec<usize>) -> Result<(), String> {
        self.materialize_clears();
        self.begin()?;
        self.end_rendering();

        // room for every surface to write back, colors as RGBA, depth as a word and stencil as a byte per sample
        // one w/ no image at the console's res (a depth buffer on a GPU that can't blit them) comes back at its
        // scaled size and gets scaled down here
        let scale = self.scale;
        let factor = move |s: &Surface| if scale > 1 && s.native.is_none() && matches!(s.kind, Kind::Depth(_)) { scale } else { 1 };
        // the columns each comes back with, its scaled image's left half where it is squeezed
        let columns: Vec<u32> = (0..self.surfaces.len()).map(|i| if factor(&self.surfaces[i]) > 1 { self.columns(i) } else { self.surfaces[i].width }).collect();
        let sizes: Vec<u64> = (0..self.surfaces.len())
            .map(|i| {
                let s = &self.surfaces[i];
                let pixels = (columns[i] * s.height * factor(s)) as u64;
                match s.kind {
                    Kind::Color(_) => pixels * 4,
                    Kind::Depth(_) => pixels * 5,
                }
            })
            .collect();
        let size_of = |i: usize| sizes[i];
        let total: u64 = dirty.iter().map(|&i| size_of(i)).sum();
        if total > self.readback.as_ref().map_or(0, |b| b.size) {
            if let Some(old) = self.readback.take() {
                // safe bc the old buffer was last used by a batch already waited for
                unsafe {
                    self.device.destroy_buffer(old.buffer, None);
                    self.device.free_memory(old.memory, None);
                }
            }
            self.readback = Some(self.buffer(total.next_power_of_two(), vk::BufferUsageFlags::TRANSFER_DST, true)?);
        }

        let mut offsets = Vec::with_capacity(dirty.len());
        self.barrier();
        if self.scale > 1 {
            for &i in &dirty {
                self.blit(i, false);
            }
            self.barrier();
        }
        let readback = self.readback.as_ref().map_or(vk::Buffer::null(), |b| b.buffer);
        let mut offset = 0;
        for &i in &dirty {
            let s = &self.surfaces[i];
            let n = factor(s);
            let extent = vk::Extent3D { width: columns[i], height: s.height * n, depth: 1 };
            let region = |at: u64, aspect: vk::ImageAspectFlags| {
                vk::BufferImageCopy::default()
                    .buffer_offset(at)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                    .image_extent(extent)
            };
            let pixels = (columns[i] * s.height * n) as u64;
            let regions: Vec<_> = match s.kind {
                Kind::Color(_) => vec![region(offset, vk::ImageAspectFlags::COLOR)],
                Kind::Depth(_) => vec![
                    region(offset, vk::ImageAspectFlags::DEPTH),
                    region(offset + pixels * 4, vk::ImageAspectFlags::STENCIL),
                ],
            };
            let image = {
                let s = &mut self.surfaces[i];
                let img = s.native.as_mut().unwrap_or(&mut s.image);
                transition_image(&self.device, self.commands, &mut self.barriers, img, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
                img.image
            };
            // safe bc we're recording, outside rendering, into a buffer big enough for every region
            self.unfenced = true;
            unsafe { self.device.cmd_copy_image_to_buffer(self.commands, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback, &regions) };
            offsets.push(offset);
            offset += size_of(i);
        }
        let to_host = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)];
        // safe bc we're recording
        unsafe { self.device.cmd_pipeline_barrier2(self.commands, &vk::DependencyInfo::default().memory_barriers(&to_host)) };

        self.submit()?;
        self.wait()?;
        let Some(readback) = self.readback.as_ref() else { return Ok(()) };
        if readback.incoherent {
            let range = [vk::MappedMemoryRange::default().memory(readback.memory).offset(0).size(vk::WHOLE_SIZE)];
            // safe bc the memory is mapped and the GPU is done w/ it
            unsafe { self.device.invalidate_mapped_memory_ranges(&range) }.map_err(vk_error("invalidate memory"))?;
        }
        let mapped = readback.mapped;
        for (&i, &offset) in dirty.iter().zip(&offsets) {
            // SAFETY: the GPU finished writing the buffer, and the range was
            // sized for this surface
            let data = unsafe { std::slice::from_raw_parts(mapped.add(offset as usize), size_of(i) as usize) };
            match factor(&self.surfaces[i]) {
                1 => self.store(memory, i, data),
                n => {
                    let (width, height) = (self.surfaces[i].width, self.surfaces[i].height);
                    let data = scale_down_depth(data, width, height, columns[i], n);
                    self.store(memory, i, &data);
                }
            }
        }
        Ok(())
    }

    /// writes what the GPU read back of a surface to guest memory
    fn store<M: GpuMemory>(&mut self, memory: &mut M, index: usize, data: &[u8]) {
        // the drawing goes over some rows of a shadow a pixel stood in for
        self.surfaces[index].shadow();
        let s = &self.surfaces[index];
        let (width, height, kind, tiled) = (s.width, s.height, s.kind, s.tiled);
        let pixels = (width * height) as usize;
        // only the rows drawn, the others can be another buffer's by now
        let (first, last) = s.dirty.unwrap_or((0, height));
        let mut bytes = vec![0u8; pixels * kind.bytes() as usize];
        match kind {
            Kind::Color(format) => {
                let bpp = format.bytes_per_pixel();
                for y in first..last {
                    for x in 0..width {
                        let at = (((height - 1 - y) * width + x) * 4) as usize;
                        let rgba = [data[at], data[at + 1], data[at + 2], data[at + 3]];
                        let out = pixel_offset(tiled, x, y, width, bpp as u32);
                        format.encode(rgba, &mut bytes[out..out + bpp]);
                    }
                }
            }
            Kind::Depth(sample) => {
                let (depths, stencils) = data.split_at(pixels * 4);
                let floats = self.depth_format == FLOAT_DEPTH_FORMAT;
                for y in first..last {
                    for x in 0..width {
                        let i = ((height - 1 - y) * width + x) as usize;
                        let word = u32::from_le_bytes(depths[i * 4..i * 4 + 4].try_into().unwrap());
                        let d24 = if floats { d24_from_float(f32::from_bits(word)) } else { word & 0xFF_FFFF };
                        let out = morton_offset(x, y, width, sample) as usize;
                        match sample {
                            2 => {
                                let d16 = ((d24 as u64 * 0xFFFF + 0x7F_FFFF) / 0xFF_FFFF) as u16;
                                bytes[out..out + 2].copy_from_slice(&d16.to_le_bytes());
                            }
                            3 => bytes[out..out + 3].copy_from_slice(&d24.to_le_bytes()[..3]),
                            _ => {
                                let word = d24 | (stencils[i] as u32) << 24;
                                bytes[out..out + 4].copy_from_slice(&word.to_le_bytes());
                            }
                        }
                    }
                }
            }
        }
        let row = s.row_bytes() as usize;
        let addr = s.addr;
        let rows = first as usize * row..last as usize * row;
        let drawn = bytes[rows.clone()].to_vec();
        // what got written over the buffer since the image last matched it came after the drawing and stays,
        // the console's GPU had put its pixels in memory first
        // the CPU's writes and the files services read get them written back first (see guard_writes),
        // this keeps what anything else wrote, except bytes it left as they were
        if s.shadow.len() == bytes.len() {
            let mut now = vec![0u8; rows.len()];
            memory.read(addr + rows.start as u32, &mut now);
            for ((out, &held), &was) in bytes[rows.clone()].iter_mut().zip(&now).zip(&s.shadow[rows.clone()]) {
                if held != was {
                    *out = held;
                }
            }
        }
        // and the bytes a fill wrote over since are memory's whatever they hold
        if let Some((from, to)) = s.stale {
            let (from, to) = ((from as usize).max(rows.start), (to as usize).min(rows.end));
            if from < to {
                let mut now = vec![0u8; to - from];
                memory.read(addr + from as u32, &mut now);
                bytes[from..to].copy_from_slice(&now);
            }
        }
        memory.write(addr + rows.start as u32, &bytes[rows.clone()]);
        let surface = &mut self.surfaces[index];
        if surface.shadow.len() == bytes.len() {
            // the image still matches what memory held where it did b4, and the rows written hold what it drew,
            // what memory kept instead shows as a change the next time it's looked up
            surface.shadow[rows].copy_from_slice(&drawn);
        } else {
            // what memory holds now, the rows drawn and the others as they were
            memory.read(addr, &mut bytes);
            surface.shadow = bytes;
        }
        surface.dirty = None;
        surface.dirty_x = None;
        surface.guarded = None;
        surface.write_guarded = None;
        surface.cleared = None;
        // where a fill wrote, the image is behind memory, it takes that again b4 it's used, whatever the shadow came to hold
        if surface.stale.take().is_some() {
            surface.shadow.clear();
            surface.pixel = None;
            surface.watch = None;
            surface.checked = false;
        }
    }
}

/// the range of memory to guard for the rows drawn, which joins the rows guarded b4, none when they all were
fn widen(guarded: &mut Option<(u32, u32)>, dirty: Option<(u32, u32)>, addr: u32, row: u32) -> Option<(u32, u32)> {
    let (start, end) = dirty?;
    if guarded.is_some_and(|(from, to)| from <= start && end <= to) {
        return None;
    }
    // all of it, which overlaps what was guarded b4 and joins it
    let (start, end) = guarded.map_or((start, end), |(from, to)| (from.min(start), to.max(end)));
    *guarded = Some((start, end));
    Some((addr + start * row, (end - start) * row))
}

/// a color format as the transfer shader numbers it, the register's value
pub(crate) fn format_index(format: ColorFormat) -> i32 {
    match format {
        ColorFormat::Rgba8 => 0,
        ColorFormat::Rgb8 => 1,
        ColorFormat::Rgb565 => 2,
        ColorFormat::Rgb5A1 => 3,
        ColorFormat::Rgba4 => 4,
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        // the compiler first, it uses the cache, the layout and the modules
        let unclaimed = self.compiler.finish();
        // safe bc this waits for the GPU b4 anything it uses goes
        unsafe {
            let _ = self.device.device_wait_idle();
            // threads still copying write into staging buffers
            for copy in self.copying.values() {
                while !copy.done.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                self.destroy_buffer(&copy.staging);
            }
            for buffer in &self.spare {
                self.destroy_buffer(buffer);
            }
            if let Some(path) = self.kept_pipelines.as_ref().filter(|_| self.saves_pipelines) {
                save_pipeline_cache(&self.device, self.pipeline_cache, path);
                if let Some(keys) = self.compiler.queue.0.lock().unwrap_or_else(PoisonError::into_inner).keys.take().filter(|keys| !keys.is_empty()) {
                    save_keys(&keys_path(path), &keys, self.dynamic);
                }
            }
            self.device.destroy_pipeline_cache(self.pipeline_cache, None);
            for texture in self.textures.values() {
                self.destroy_image(&texture.image);
            }
            for copy in self.copies.values().chain(self.twin_copies.values()) {
                self.destroy_image(&copy.image);
            }
            for replaced in self.replaced.values() {
                self.destroy_image(&replaced.image);
            }
            for held in &self.movie_images {
                self.destroy_image(&held.image);
            }
            for (_, image) in &self.held_images {
                self.destroy_image(image);
            }
            for (_, _, image) in &self.tone_images {
                self.destroy_image(image);
            }
            for (buffer, _) in &self.movie_staging {
                self.destroy_buffer(buffer);
            }
            for (_, buffer) in &self.staged {
                self.destroy_buffer(buffer);
            }
            for surface in &self.surfaces {
                self.destroy_image(&surface.image);
                let uprights = [&surface.upright, &surface.twin_upright].into_iter().flatten().map(|upright| &upright.image);
                for image in [&surface.native, &surface.twin, &surface.half].into_iter().flatten().chain(uprights) {
                    self.destroy_image(image);
                }
            }
            self.destroy_image(&self.blank);
            for block in self.image_pool.borrow().iter() {
                self.device.free_memory(block.memory, None);
            }
            let captures = self.surfaces.iter().flat_map(|s| [&s.capture, &s.screen]).filter_map(|c| c.as_ref().map(|c| &c.buffer));
            let rings = self.free.iter().chain(&self.in_flight).map(|frame| &frame.ring);
            let buffers = [Some(&self.ring), Some(&self.heap), self.readback.as_ref()].into_iter().flatten().chain(rings);
            for buffer in buffers.chain(captures) {
                self.device.destroy_buffer(buffer.buffer, None);
                self.device.free_memory(buffer.memory, None);
            }
            for compute in [&self.transfer, &self.fragment_transfer, &self.spread[0], &self.spread[1], &self.depth, &self.upright, &self.upright_image, &self.tone].into_iter().flatten() {
                self.device.destroy_pipeline(compute.pipeline, None);
                self.device.destroy_pipeline_layout(compute.layout, None);
                self.device.destroy_descriptor_set_layout(compute.set_layout, None);
                self.device.destroy_shader_module(compute.shader, None);
            }
            for &pipeline in self.pipelines.values().chain(&unclaimed) {
                self.device.destroy_pipeline(pipeline, None);
            }
            for &sampler in self.samplers.values() {
                self.device.destroy_sampler(sampler, None);
            }
            self.device.destroy_shader_module(self.vertex_shader, None);
            self.device.destroy_shader_module(self.fragment_shader, None);
            self.device.destroy_shader_module(self.depth_fragment_shader, None);
            self.device.destroy_shader_module(self.shade_shader, None);
            for &module in self.modules.values() {
                self.device.destroy_shader_module(module, None);
            }
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_set_layout(self.set_layout, None);
            self.device.destroy_fence(self.fence, None);
            self.sets.destroy(&self.device);
            for frame in self.free.iter().chain(&self.in_flight) {
                self.device.destroy_fence(frame.fence, None);
                frame.sets.destroy(&self.device);
            }
            self.device.destroy_command_pool(self.pool, None);
            // the device goes w/ the last of the presenter and this
        }
    }
}

// safe bc the mapped ptrs belong to buffers only this value uses, and Vulkan handles may move between threads
unsafe impl Send for Hardware {}

/// the image a surface's picture (or the in between one) is in, the half-scale one while halved
fn shown_image(surface: &mut Surface, twin: bool) -> &mut Image {
    match &mut surface.twin {
        Some(image) if twin && surface.twinned => image,
        _ => match &mut surface.half {
            Some(half) if surface.halved => half,
            _ => &mut surface.image,
        },
    }
}

/// the part of a buffer's upright picture a screen shows
/// a row of the buffer is a column of the picture, and a row's first pixels are the bottom of the screen, a longer row reaches past its top
fn crop(image: Arc<Vec<u8>>, screen: ScreenRef, scale: u32) -> Arc<Vec<u8>> {
    let (row_pixels, rows) = screen.size;
    let (first, count) = screen.rows;
    if first == 0 && count == rows && screen.columns == row_pixels {
        return image;
    }
    let width = (rows * scale) as usize;
    let (left, right) = ((first * scale) as usize, ((first + count) * scale) as usize);
    let (top, bottom) = (((row_pixels - screen.columns) * scale) as usize, (row_pixels * scale) as usize);
    let mut out = Vec::with_capacity((right - left) * (bottom - top) * 4);
    for y in top..bottom {
        out.extend_from_slice(&image[(y * width + left) * 4..(y * width + right) * 4]);
    }
    Arc::new(out)
}

/// the Vulkan logic op for one of the PICA's
fn logic_op(op: LogicOp) -> vk::LogicOp {
    match op {
        LogicOp::Clear => vk::LogicOp::CLEAR,
        LogicOp::And => vk::LogicOp::AND,
        LogicOp::AndReverse => vk::LogicOp::AND_REVERSE,
        LogicOp::Copy => vk::LogicOp::COPY,
        LogicOp::Set => vk::LogicOp::SET,
        LogicOp::CopyInverted => vk::LogicOp::COPY_INVERTED,
        LogicOp::Noop => vk::LogicOp::NO_OP,
        LogicOp::Invert => vk::LogicOp::INVERT,
        LogicOp::Nand => vk::LogicOp::NAND,
        LogicOp::Or => vk::LogicOp::OR,
        LogicOp::Nor => vk::LogicOp::NOR,
        LogicOp::Xor => vk::LogicOp::XOR,
        LogicOp::Equivalent => vk::LogicOp::EQUIVALENT,
        LogicOp::AndInverted => vk::LogicOp::AND_INVERTED,
        LogicOp::OrReverse => vk::LogicOp::OR_REVERSE,
        LogicOp::OrInverted => vk::LogicOp::OR_INVERTED,
    }
}

/// texels, rows of width, at n times their size each way, each the square
/// of them that a nearest blit up makes of it.
fn scale_up<T: Copy>(texels: &[T], width: u32, height: u32, columns: u32, n: u32) -> Vec<T> {
    let (width, height, columns, n) = (width as usize, height as usize, columns as usize, n as usize);
    let mut scaled = Vec::with_capacity(columns * height * n);
    for row in texels.chunks(width).take(height) {
        let start = scaled.len();
        // each column the texel it falls in, n of them a texel at the full scale
        scaled.extend((0..columns).map(|x| row[x * width / columns]));
        for _ in 1..n {
            scaled.extend_from_within(start..start + columns);
        }
    }
    scaled
}

/// a depth buffer read back at n times its size, its words then its
/// stencil bytes, at its own size, each pixel the one a nearest blit down
/// takes, the one at the middle of the square it was scaled to. at an even
/// n the middle falls between two texels, where GPUs' blits pick either
/// one as their rounding goes, and this takes the one the spec's floor does.
fn scale_down_depth(data: &[u8], width: u32, height: u32, columns: u32, n: u32) -> Vec<u8> {
    let (width, height, n) = (width as usize, height as usize, n as usize);
    let scaled = columns as usize;
    let (words, stencil) = data.split_at(scaled * height * n * 4);
    let mut out = vec![0u8; width * height * 5];
    let (out_words, out_stencil) = out.split_at_mut(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            // the middle of the columns it was scaled to, x * n + n / 2 at the full scale
            let from = (y * n + n / 2) * scaled + (2 * x + 1) * scaled / (2 * width);
            let to = y * width + x;
            out_words[to * 4..to * 4 + 4].copy_from_slice(&words[from * 4..from * 4 + 4]);
            out_stencil[to] = stencil[from];
        }
    }
    out
}

/// the float FLOAT_DEPTH_FORMAT holds a 24 bit depth as, the one nearest what it stands for,
/// which clearing a depth buffer to it gives in either format, d24_from_float gives the 24 bits back
fn float_depth(d24: u32) -> f32 {
    d24 as f32 / 16_777_215.0
}

/// the 24 bit depth nearest a float one, a half going up, like depth.comp works it out too,
/// and like DEPTH_FORMAT would hold what was drawn, give or take how the GPU rounds halves
fn d24_from_float(depth: f32) -> u32 {
    (depth as f64 * 16_777_215.0 + 0.5).floor().clamp(0.0, 16_777_215.0) as u32
}

/// whether the renderer can draw on a GPU, Vulkan 1.3, depth clamping and a
/// depth format, see depth_format. Push descriptors are not needed: where the
/// GPU lacks them (Arm's Mali) descriptors are written into sets, see pushes_descriptors.
fn renders_on(instance: &ash::Instance, device: vk::PhysicalDevice) -> bool {
    // SAFETY: queries on a GPU of the instance
    let (properties, features) =
        unsafe { (instance.get_physical_device_properties(device), instance.get_physical_device_features(device)) };
    properties.api_version >= vk::API_VERSION_1_3 && features.depth_clamp == vk::TRUE && depth_format(instance, device).is_some()
}

/// whether the GPU has VK_KHR_push_descriptor, which render_device then enables.
fn has_push_descriptor(instance: &ash::Instance, physical: vk::PhysicalDevice) -> bool {
    // SAFETY: a query on a GPU of the instance
    let extensions = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::khr::push_descriptor::NAME))
}

/// the format a GPU draws depth buffers into, DEPTH_FORMAT (the console's 24 bits) or where it can't, FLOAT_DEPTH_FORMAT
/// Vulkan makes every GPU do one of the two, AMD's and Apple's only the floats
/// ZAKURO_FLOAT_DEPTH set has the floats wherever the GPU does them, to tell the two apart
fn depth_format(instance: &ash::Instance, device: vk::PhysicalDevice) -> Option<vk::Format> {
    let draws_into = |format| {
        // safe bc it's a query on a GPU of the instance
        let features = unsafe { instance.get_physical_device_format_properties(device, format) }.optimal_tiling_features;
        // sampled too, for copy_depth
        features.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE)
    };
    let mut formats = [DEPTH_FORMAT, FLOAT_DEPTH_FORMAT];
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_FLOAT_DEPTH").is_some(), |options| options.float_depth) {
        formats.reverse();
    }
    formats.into_iter().find(|&format| draws_into(format))
}

/// can the renderer draw on a GPU thru a family of its queues, which has to do compute too, for display transfers
pub(crate) fn can_render(instance: &ash::Instance, device: vk::PhysicalDevice, family: u32) -> bool {
    // safe for the same reason
    let families = unsafe { instance.get_physical_device_queue_family_properties(device) };
    let both = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    families.get(family as usize).is_some_and(|f| f.queue_flags.contains(both)) && renders_on(instance, device)
}

/// a device the renderer draws w/, on a GPU can_render or pick chose, w/ the extensions given besides its own
/// it owns the instance from then on and destroys it when it goes, the instance stays the caller's when it fails
pub(crate) fn render_device(
    entry: &ash::Entry,
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    family: u32,
    extra: &[*const std::ffi::c_char],
) -> Result<SharedDevice, String> {
    let priorities = [1.0];
    let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&priorities)];
    let mut extensions = Vec::new();
    if has_push_descriptor(instance, physical) {
        extensions.push(ash::khr::push_descriptor::NAME.as_ptr());
    }
    extensions.extend_from_slice(extra);
    extensions.extend(crate::instance::portability_subset(instance, physical).map(std::ffi::CStr::as_ptr));
    // safe bc the physical device came from this instance
    let supported = unsafe { instance.get_physical_device_features(physical) };
    let logic_ops = supported.logic_op == vk::TRUE;
    let dynamic = Dynamic { each_sample: supported.sample_rate_shading == vk::TRUE, ..dynamic_state(instance, physical, logic_ops) };
    if dynamic.blend {
        extensions.push(ash::ext::extended_dynamic_state3::NAME.as_ptr());
    }
    if dynamic.logic_op {
        extensions.push(ash::ext::extended_dynamic_state2::NAME.as_ptr());
    }
    // nothing uses it until anti-aliasing asks, which a player can while a game runs
    let multisampled = renders_multisampled(instance, physical);
    if multisampled {
        extensions.push(ash::ext::multisampled_render_to_single_sampled::NAME.as_ptr());
    }
    let mut multisample_state =
        vk::PhysicalDeviceMultisampledRenderToSingleSampledFeaturesEXT::default().multisampled_render_to_single_sampled(true);
    let mut blend_state = vk::PhysicalDeviceExtendedDynamicState3FeaturesEXT::default()
        .extended_dynamic_state3_color_blend_enable(true)
        .extended_dynamic_state3_color_blend_equation(true)
        .extended_dynamic_state3_color_write_mask(true)
        .extended_dynamic_state3_logic_op_enable(dynamic.logic_op);
    let mut logic_op_state = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default().extended_dynamic_state2_logic_op(true);
    // what the GPU shades counted along w/ its times
    let statistics = std::env::var_os("ZAKURO_GPU_TIMES").is_some() && supported.pipeline_statistics_query == vk::TRUE;
    // development switch: ZAKURO_ROBUST (debug.zakuro.robust on Android) makes reads past a bound buffer
    // range give zero rather than fault the GPU, to tell an out-of-range read from other device losses
    let robust = std::env::var_os("ZAKURO_ROBUST").is_some() && supported.robust_buffer_access == vk::TRUE;
    if robust {
        log::warn!("robust buffer access on (ZAKURO_ROBUST)");
    }
    let features = vk::PhysicalDeviceFeatures::default()
        .robust_buffer_access(robust)
        .depth_clamp(true)
        .logic_op(logic_ops)
        .sample_rate_shading(dynamic.each_sample)
        .pipeline_statistics_query(statistics)
        // what frame generation writes its images with, which a player can turn on while a game runs
        .shader_storage_image_extended_formats(supported.shader_storage_image_extended_formats == vk::TRUE);
    // the cache control, to make a pipeline only when the disk cache has it, every Vulkan 1.3 device does
    let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
        .dynamic_rendering(true)
        .synchronization2(true)
        .pipeline_creation_cache_control(true);
    let mut info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&extensions)
        .enabled_features(&features)
        .push_next(&mut features13);
    if dynamic.blend {
        info = info.push_next(&mut blend_state);
    }
    if dynamic.logic_op {
        info = info.push_next(&mut logic_op_state);
    }
    if multisampled {
        info = info.push_next(&mut multisample_state);
    }
    // safe bc the caller checked the device has all of this
    let device = unsafe { instance.create_device(physical, &info, None) }.map_err(vk_error("create a device"))?;
    // safe bc it's a queue the device was made w/
    let queue = unsafe { device.get_device_queue(family, 0) };
    let (_entry, instance) = (entry.clone(), instance.clone());
    Ok(SharedDevice { _entry, instance, physical, family, device, queue, logic_ops, statistics, dynamic, multisampled })
}

/// whether the GPU draws multisampled into images of one sample a pixel, so that a tile GPU never writes the
/// samples to memory: VK_EXT_multisampled_render_to_single_sampled.
fn renders_multisampled(instance: &ash::Instance, physical: vk::PhysicalDevice) -> bool {
    // SAFETY: a query on a GPU of the instance
    let extensions = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    if !extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::multisampled_render_to_single_sampled::NAME)) {
        return false;
    }
    let mut supported = vk::PhysicalDeviceMultisampledRenderToSingleSampledFeaturesEXT::default();
    // SAFETY: the same, with a struct that lives as long
    unsafe { instance.get_physical_device_features2(physical, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut supported)) };
    supported.multisampled_render_to_single_sampled == vk::TRUE
}

/// the samples a pixel to draw models with, of 2 and 4 the nearest to those asked for (crate::set_multisampling)
/// that the GPU can, and every one can 4, or 1 when none are asked for; and Hardware::samples_of_one.
fn multisampling(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    enabled: bool,
    depth_format: vk::Format,
    limits: &vk::PhysicalDeviceLimits,
    asked: u32,
) -> (u32, [bool; 2]) {
    if asked < 2 {
        return (1, [false; 2]);
    }
    let counts = limits.framebuffer_color_sample_counts & limits.framebuffer_depth_sample_counts & limits.framebuffer_stencil_sample_counts;
    let two = asked < 4 && counts.contains(vk::SampleCountFlags::TYPE_2);
    let makes = |kind: Kind, storage: bool| {
        let (format, usage, _) = surface_image(kind, depth_format, storage);
        // SAFETY: a query on a GPU of the instance, asked only where it has the flag's extension
        unsafe {
            instance.get_physical_device_image_format_properties(physical, format, vk::ImageType::TYPE_2D, vk::ImageTiling::OPTIMAL, usage, MULTISAMPLED)
        }
        .is_ok()
    };
    // ZAKURO_MSAA_KEPT=1 keeps the samples of colors too where the driver could do without, to compare the two
    let enabled = enabled && std::env::var("ZAKURO_MSAA_KEPT").map_or(true, |v| v != "1") && makes(Kind::Depth(4), false);
    let color = Kind::Color(ColorFormat::Rgba8);
    let samples_of_one = [false, true].map(|storage| enabled && makes(color, storage));
    let samples = if two { 2 } else { 4 };
    log::info!("models are drawn with {samples} samples a pixel, those of colors {}", if samples_of_one[0] { "the driver's" } else { "kept" });
    (samples, samples_of_one)
}

/// which of the blend state the device lets draws set as they go, none w/ ZAKURO_STATIC_BLEND set, to compare the two
fn dynamic_state(instance: &ash::Instance, physical: vk::PhysicalDevice, logic_ops: bool) -> Dynamic {
    if crate::backend::renderer_options().map_or_else(|| std::env::var_os("ZAKURO_STATIC_BLEND").is_some(), |options| options.static_blend) {
        return Dynamic::default();
    }
    // safe bc the physical device came from this instance
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }.unwrap_or_default();
    let has = |name: &std::ffi::CStr| available.iter().any(|e| e.extension_name_as_c_str() == Ok(name));
    let (three, two) = (has(ash::ext::extended_dynamic_state3::NAME), has(ash::ext::extended_dynamic_state2::NAME));
    let mut supported3 = vk::PhysicalDeviceExtendedDynamicState3FeaturesEXT::default();
    let mut supported2 = vk::PhysicalDeviceExtendedDynamicState2FeaturesEXT::default();
    {
        let mut features = vk::PhysicalDeviceFeatures2::default();
        if three {
            features = features.push_next(&mut supported3);
        }
        if two {
            features = features.push_next(&mut supported2);
        }
        // safe for the same reason, w/ a chain of structs that live as long
        unsafe { instance.get_physical_device_features2(physical, &mut features) };
    }
    let blend = three
        && supported3.extended_dynamic_state3_color_blend_enable == vk::TRUE
        && supported3.extended_dynamic_state3_color_blend_equation == vk::TRUE
        && supported3.extended_dynamic_state3_color_write_mask == vk::TRUE;
    let logic_op = blend
        && logic_ops
        && two
        && supported2.extended_dynamic_state2_logic_op == vk::TRUE
        && supported3.extended_dynamic_state3_logic_op_enable == vk::TRUE;
    Dynamic { blend, logic_op, each_sample: false }
}

/// a device of the renderer's own, on the GPU pick chooses
pub(crate) fn own_device() -> Result<SharedDevice, String> {
    let entry = crate::instance::entry().map_err(|e| format!("no Vulkan loader, {e}"))?;
    own_device_on(entry, &[], &[])
}

/// own_device, on the Vulkan library given, with the instance and device
/// extensions given too.
pub(crate) fn own_device_on(entry: ash::Entry, instance_extensions: &[*const std::ffi::c_char], device_extensions: &[*const std::ffi::c_char]) -> Result<SharedDevice, String> {
    let app = vk::ApplicationInfo::default().application_name(c"zakuro").api_version(vk::API_VERSION_1_3);
    let instance = crate::instance::new(&entry, &app, instance_extensions).map_err(vk_error("create an instance"))?;
    let made = pick(&instance).and_then(|(physical, family)| render_device(&entry, &instance, physical, family, device_extensions));
    if made.is_err() {
        // safe bc nothing made from the instance is left
        unsafe { instance.destroy_instance(None) };
    }
    made
}

/// the device to draw w/ and its graphics queue family, a discrete GPU when there's one
fn pick(instance: &ash::Instance) -> Result<(vk::PhysicalDevice, u32), String> {
    // safe bc these are queries on an instance we own
    let devices = unsafe { instance.enumerate_physical_devices() }.map_err(vk_error("list the GPUs"))?;
    let mut best: Option<(u32, vk::PhysicalDevice, u32)> = None;
    for device in devices {
        // safe for the same reason
        let (properties, families) =
            unsafe { (instance.get_physical_device_properties(device), instance.get_physical_device_queue_family_properties(device)) };
        let Some(family) = families.iter().position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS)) else { continue };
        if !renders_on(instance, device) {
            continue;
        }
        let rank = match properties.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 0,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
            _ => 2,
        };
        if best.is_none_or(|(best, ..)| rank < best) {
            best = Some((rank, device, family as u32));
        }
    }
    best.map(|(_, device, family)| (device, family))
        .ok_or_else(|| "no GPU with Vulkan 1.3, depth clamping and a depth format".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualcomms_driver_is_kept_from_gpu_vertex_shaders() {
        use vk::{DriverId, PhysicalDeviceType as Device};
        let (stock, turnip) = (DriverId::QUALCOMM_PROPRIETARY, DriverId::MESA_TURNIP);
        assert!(!shades_on(Some(true), Device::INTEGRATED_GPU, stock, true));
        assert!(shades_on(Some(true), Device::INTEGRATED_GPU, stock, false));
        assert!(shades_on(Some(true), Device::INTEGRATED_GPU, turnip, true));
        assert!(!shades_on(None, Device::INTEGRATED_GPU, turnip, true));
        assert!(shades_on(None, Device::DISCRETE_GPU, DriverId::NVIDIA_PROPRIETARY, true));
        assert!(!shades_on(Some(false), Device::DISCRETE_GPU, DriverId::NVIDIA_PROPRIETARY, true));
    }

    #[test]
    fn a_draw_of_depth_alone_keeps_the_colors_where_the_driver_needs_them_written() {
        let clear = Some(LogicOp::Clear);
        assert_eq!(kept_colors(Some(0x0176_0000), 0, clear, false), (Some(0x0176_0000), 0, clear));
        assert_eq!(kept_colors(Some(0x0176_0000), 7, clear, true), (Some(0x0176_0000), 7, clear));
        let (blend, mask, logic_op) = kept_colors(None, 0, clear, true);
        assert_eq!((mask, logic_op), (0xF, None));
        let kept = blend_equation(blend.unwrap());
        assert!(kept.color_blend_op == vk::BlendOp::ADD && kept.alpha_blend_op == vk::BlendOp::ADD);
        assert!(kept.src_color_blend_factor == vk::BlendFactor::ZERO && kept.src_alpha_blend_factor == vk::BlendFactor::ZERO);
        assert!(kept.dst_color_blend_factor == vk::BlendFactor::ONE && kept.dst_alpha_blend_factor == vk::BlendFactor::ONE);
    }

    #[test]
    fn each_game_keeps_vertex_programs_of_its_own() {
        let path = std::path::Path::new;
        assert_eq!(programs_path(path("/c/zakuro/pipelines/0004.bin")), path("/c/zakuro/programs/0004.bin"));
        assert_eq!(programs_path(path("/builds/0004/vk_pipeline_cache.bin")), path("/builds/0004/vk_pipeline_cache.programs"));
    }

    #[test]
    fn tiles_read_at_another_width_move_in_runs_within_rows_of_both() {
        // tiles 6..14 of a buffer 8 tiles wide are tiles 6..8 of its first row and 0..6 of
        // its second; at 4 wide, tiles 2..4 of the second row and the third and fourth
        assert_eq!(tile_moves(6, 8, 6, 4, 8), vec![((6, 0), (2, 1), 2), ((0, 1), (0, 2), 4), ((4, 1), (0, 3), 2)]);
        // the same width, a whole row and part of the next
        assert_eq!(tile_moves(0, 4, 8, 4, 6), vec![((0, 0), (0, 2), 4), ((0, 1), (0, 3), 2)]);
        assert!(tile_moves(3, 4, 0, 2, 0).is_empty());
        assert_eq!(tile_rows(6, 8, 8), (0, 16));
        assert_eq!(tile_rows(16, 8, 8), (16, 24));
    }

    #[test]
    fn only_a_rectangle_split_on_a_diagonal_covers_the_window() {
        let at = |x: f32, y: f32| Screen {
            x,
            y,
            z: 0.0,
            inv_w: 1.0,
            color_over_w: [0.0; 4],
            texcoords_over_w: [[0.0; 2]; 3],
            quaternion_over_w: [0.0; 4],
            view_over_w: [0.0; 3],
            texcoord0_w_over_w: 1.0,
        };
        // Echoes' copy down of its scene, 240 of a 256-wide buffer
        let quad = [at(0.0, 400.0), at(0.0, 0.0), at(240.0, 400.0), at(240.0, 0.0)];
        assert!(covers(&quad, &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
        // past the window is fine, short of it is not
        let wide = [at(-8.0, 410.0), at(-8.0, -2.0), at(250.0, 410.0), at(250.0, -2.0)];
        assert!(covers(&wide, &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
        let short = [at(1.0, 400.0), at(1.0, 0.0), at(240.0, 400.0), at(240.0, 0.0)];
        assert!(!covers(&short, &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
        // the same half twice, halves along different diagonals, one triangle
        assert!(!covers(&quad, &[0, 1, 2, 2, 1, 0], (240.0, 400.0)));
        assert!(!covers(&quad, &[0, 1, 2, 0, 1, 3], (240.0, 400.0)));
        assert!(!covers(&quad, &[0, 1, 2], (240.0, 400.0)));
        // a point inside the rectangle
        let inner = [at(0.0, 400.0), at(0.0, 0.0), at(240.0, 400.0), at(120.0, 200.0)];
        assert!(!covers(&inner, &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
        // corners a matrix put a little off, unless the halves part along the diagonal
        let off = [at(0.0004, 400.0), at(0.0, 0.0002), at(240.0, 399.9995), at(239.9996, 0.0), at(0.0, 0.0)];
        assert!(covers(&off, &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
        assert!(!covers(&off, &[0, 1, 2, 2, 4, 3], (240.0, 400.0)));
        assert!(!covers(&[at(f32::NAN, 400.0), quad[1], quad[2], quad[3]], &[0, 1, 2, 2, 1, 3], (240.0, 400.0)));
    }

    #[test]
    fn the_state_of_echoes_copy_downs_lets_them_replace_their_buffers() {
        let (lighting, procedural, fog) = (Tables::default(), proctex::Tables::default(), fog::Table::default());
        let textures = [None, None, None];
        // the registers of Echoes' battle draws into its 256x400 buffers
        let state = |blend: u32, mask: u32, scissor: [i32; 4], depth: Option<(u32, u32)>| {
            let mut registers = vec![0u32; 0x300];
            registers[REG_COLOR_OPERATION] = 0x00E4_0100;
            registers[REG_ALPHA_TEST] = 0x10;
            registers[REG_STENCIL_TEST] = 0xFF00_FF10;
            registers[REG_BLEND_FUNC] = blend;
            registers[REG_DEPTH_COLOR_MASK] = mask;
            registers[REG_COLOR_BUFFER_WRITE] = 15;
            registers[REG_DEPTH_STENCIL_WRITE] = if depth.is_some() { 2 } else { 0 };
            let draw = Draw {
                registers: &registers,
                target: 0x1F00_0000,
                format: ColorFormat::Rgba8,
                width: 256,
                height: 400,
                scissor,
                depth,
                depth_map: DepthMap::read(&registers),
                geometry: Geometry::Placed { vertices: &[], indices: &[] },
                textures: &textures,
                lighting: None,
                tables: &lighting,
                proctex: false,
                proctex_tables: &procedural,
                fog: false,
                gas: None,
                gas_shade: None,
                fog_table: &fog,
            };
            let may = may_replace(&draw);
            (may.color, may.depth)
        };
        let whole = [0, 0, 240, 400];
        let depth = Some((0x1F30_0000, 3));
        // the scene copied down, blending ONE and ZERO
        assert_eq!(state(0x0101_0000, 0xF10, whole, None), (true, false));
        // its depth copied down, the test passing always and written, the color kept (ZERO and ONE)
        assert_eq!(state(0x1010_0000, 0x1F11, whole, depth), (false, true));
        // the depth tested, less or equal
        assert_eq!(state(0x0101_0000, 0x1F51, whole, depth), (false, false));
        // the UI blended over it, and a scissor short of the rows
        assert_eq!(state(0x7676_0000, 0xF10, whole, None), (false, false));
        assert_eq!(state(0x0101_0000, 0xF10, [0, 0, 240, 320], None), (false, false));
    }

    #[test]
    fn pooled_ranges_are_carved_and_joined() {
        let mut free = vec![(0, 100)];
        assert_eq!(carve(&mut free, 10, 16), Some(0));
        assert_eq!(carve(&mut free, 10, 16), Some(16));
        assert_eq!(free, [(10, 6), (26, 74)]);
        assert_eq!(carve(&mut free, 80, 1), None);
        uncarve(&mut free, 16, 10);
        assert_eq!(free, [(10, 90)]);
        uncarve(&mut free, 0, 10);
        assert_eq!(free, [(0, 100)]);
    }

    #[test]
    fn fragment_and_compute_transfers_have_identical_bytes() {
        let mut hardware = Hardware::new().expect("Vulkan device for transfer comparison");
        // (render scale, downscale, flip, output format, source row, output rows).
        // The third case starts writing eight rows into the target image; untouched
        // pixels on both sides must retain their sentinel bytes.
        for (n, scale, flip, format, row, rows) in [
            (1, (2, 1), 1, 2, 0, 32),
            (2, (1, 1), 0, 0, 0, 32),
            (1, (1, 1), 0, 0, 4, 24),
        ] {
            assert_eq!(hardware.set_scale(n), n);
            hardware.begin().unwrap();
            let side = 32 * n;
            let bytes = u64::from(side * side * 4);
            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
            let mut source = hardware.image(side, side, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR).unwrap();
            let mut targets: [_; 2] = std::array::from_fn(|_| hardware.image(side, side, COLOR_FORMAT, usage, vk::ImageAspectFlags::COLOR).unwrap());
            let readback = hardware.buffer(bytes * 2, vk::BufferUsageFlags::TRANSFER_DST, true).unwrap();
            let offset = hardware.stage(bytes * 2, 16).unwrap();
            let staging = hardware.ring(offset, bytes * 2);
            for (i, pixel) in staging[..bytes as usize].chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&[(i * 17) as u8, (i / side as usize * 29) as u8, (i * 53 + 11) as u8, (i * 7) as u8]);
            }
            staging[bytes as usize..].fill(73);
            let region = |offset| vk::BufferImageCopy::default().buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                .image_extent(vk::Extent3D { width: side, height: side, depth: 1 });
            // the source sampled and the targets written, as dispatch_transfer takes them
            let uploads = [(offset, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL), (offset + bytes, vk::ImageLayout::GENERAL), (offset + bytes, vk::ImageLayout::GENERAL)];
            for (image, (at, layout)) in std::iter::once(&mut source).chain(&mut targets).zip(uploads) {
                transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
                // SAFETY: all regions cover allocated images/buffers, recording outside rendering.
                unsafe {
                    hardware.device.cmd_copy_buffer_to_image(hardware.commands, hardware.ring.buffer, image.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region(at)]);
                }
                transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, image, layout);
            }
            let width = side / scale.0;
            let height = rows * n;
            let constants = [width as i32, height as i32, height as i32, side as i32,
                scale.0 as i32, scale.1, flip, 0, format, (row * n) as i32, side as i32, 0, 0];
            for (i, target) in targets.iter_mut().enumerate() {
                // The same selector as experiment bit 22, without modifying global state.
                hardware.dispatch_transfer_path((source.transfer_view(), target.transfer_view()), constants, (width, height), i == 1).unwrap();
                assert!(hardware.rendering.is_none());
                assert!(hardware.set.pipeline.is_none());
                assert!(hardware.pushed.iter().all(Option::is_none));
                hardware.barrier();
                transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, target, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
                // SAFETY: the destination region is within the mapped readback allocation.
                unsafe {
                    hardware.device.cmd_copy_image_to_buffer(hardware.commands, target.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback.buffer, &[region(i as u64 * bytes)]);
                }
            }
            assert!(hardware.fragment_transfer.is_some());
            assert!(hardware.transfer.is_some());
            hardware.submit().unwrap();
            hardware.wait().unwrap();
            // SAFETY: GPU work has completed and the buffer is mapped for its full size.
            unsafe {
                if readback.incoherent {
                    let range = [vk::MappedMemoryRange::default().memory(readback.memory).size(vk::WHOLE_SIZE)];
                    hardware.device.invalidate_mapped_memory_ranges(&range).unwrap();
                }
                let data = std::slice::from_raw_parts(readback.mapped, (bytes * 2) as usize);
                let (fragment, compute) = data.split_at(bytes as usize);
                assert_eq!(fragment, compute, "scale {n}, downscale {scale:?}, flip {flip}, format {format}, row {row}");
                assert!(fragment.iter().any(|&byte| byte != 73));
                for y in 0..side {
                    for x in 0..side {
                        if y < side - height || x >= width {
                            let at = ((y * side + x) * 4) as usize;
                            assert_eq!(&fragment[at..at + 4], &[73; 4], "outside transfer at {x},{y}");
                        }
                    }
                }
            }
            hardware.destroy_buffer(&readback);
            hardware.destroy_image(&source);
            for target in &targets { hardware.destroy_image(target); }
        }
    }

    fn sample_keys() -> Vec<PipelineKey> {
        let mut fragment = GENERIC;
        fragment[3] = 0xDEAD_BEEF;
        vec![
            PipelineKey { blend: Some(0x1234_5678), logic_op: None, mask: 0xA, depth: true, samples: 1, vertex: VertexStage::Interpreted, fragment },
            PipelineKey { blend: None, logic_op: Some(LogicOp::OrInverted), mask: 0xF, depth: false, samples: 1, vertex: VertexStage::Placed, fragment: GENERIC },
        ]
    }

    #[test]
    fn multisampling_adds_pipelines_without_touching_the_rest() {
        let keys = generic_keys(true);
        assert_eq!(with_samples(keys.clone(), 1), keys, "off");
        let both = with_samples(keys.clone(), 4);
        assert_eq!(both[..keys.len()], keys);
        assert_eq!(both.len(), 2 * keys.len());
        assert!(both[keys.len()..].iter().all(|key| key.samples == 4));
        // raster.frag reads in_depth only where it works depth out
        for (spirv, inputs) in [(FRAGMENT_SPIRV, 5), (FRAGMENT_DEPTH_SPIRV, 6)] {
            let words = ash::util::read_spv(&mut Cursor::new(spirv)).unwrap();
            assert_eq!(centroid_inputs(&words).len(), words.len() + 3 * inputs);
        }
        // the file of keys has no samples in it, so it is the same with the setting on
        let dynamic = Dynamic { blend: true, logic_op: true, each_sample: false };
        let single: Vec<_> = both.iter().map(|&key| PipelineKey { samples: 1, ..key }).collect();
        assert_eq!(encode_keys(&both, dynamic), encode_keys(&single, dynamic));
    }

    #[test]
    fn pipeline_keys_round_trip_and_bad_files_are_ignored() {
        let dynamic = Dynamic { blend: true, logic_op: false, each_sample: false };
        let keys = sample_keys();
        let bytes = encode_keys(&keys, dynamic);
        assert_eq!(decode_keys(&bytes, dynamic), keys);
        assert!(decode_keys(&bytes, Dynamic::default()).is_empty(), "another blend state");
        for cut in [0, 3, 11, 12 + KEY_BYTES / 2, bytes.len() - 1] {
            assert!(decode_keys(&bytes[..cut], dynamic).is_empty(), "cut at {cut}");
        }
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(decode_keys(&bad, dynamic).is_empty());
        let mut bad = bytes.clone();
        bad[13] = 200;
        assert!(decode_keys(&bad, dynamic).is_empty(), "unknown logic op");
        let path = std::env::temp_dir().join(format!("zakuro-keys-{}.keys", std::process::id()));
        save_keys(&path, &keys, dynamic);
        assert_eq!(read_keys(&path, dynamic), keys);
        std::fs::write(&path, b"junk").unwrap();
        assert!(read_keys(&path, dynamic).is_empty());
        let _ = std::fs::remove_file(&path);
        assert!(read_keys(&path, dynamic).is_empty(), "missing");
    }

    #[test]
    fn size_budget_defers_a_big_picture_once() {
        let spent = std::time::Duration::ZERO;
        assert!(upload_fits(spent, 0, UPLOAD_BYTES, false));
        assert!(!upload_fits(spent, 1, UPLOAD_BYTES, true), "not after another upload");
        assert!(!upload_fits(spent, 0, UPLOAD_BYTES + 1, false), "put off the first time");
        assert!(upload_fits(spent, 0, UPLOAD_BYTES + 1, true), "alone on the next");
        assert!(!upload_fits(REPLACING_TIME, 0, 1, true));
    }

    #[test]
    fn replacement_upload_respects_remaining_bytes() {
        let spent = std::time::Duration::ZERO;
        assert!(replacement_fits(spent, REPLACING_BYTES - 16, 16));
        assert!(!replacement_fits(spent, REPLACING_BYTES - 16, 17));
        assert!(!replacement_fits(spent, REPLACING_BYTES, 1));
        assert!(!replacement_fits(REPLACING_TIME, 0, 1));
    }

    #[test]
    fn oversized_replacement_can_upload_only_to_an_empty_budget() {
        let spent = std::time::Duration::ZERO;
        let oversized = REPLACING_BYTES + 1;
        assert!(!replacement_fits(spent, 1, oversized));
        assert!(replacement_fits(spent, 0, oversized), "a fresh budget must allow progress");
        assert!(!replacement_fits(spent, oversized, 1));
        assert!(!replacement_fits(spent, oversized, oversized));
    }

    /// tables apart in any one entry, in its value or its step, by any one bit, never share a hash, and the same entries always do
    #[test]
    fn tables_apart_in_an_entry_hash_apart() {
        let table: [[f32; 2]; 256] = std::array::from_fn(|i| [i as f32 / 4095.0, -(i as f32) / 2047.0]);
        let hash = table_hash(&table);
        assert_eq!(table_hash(&table.clone()), hash);
        let mut seen = std::collections::HashSet::from([hash]);
        for entry in 0..256 {
            for half in 0..2 {
                for bit in [0, 1, 11, 22, 23, 31] {
                    let mut other = table;
                    other[entry][half] = f32::from_bits(other[entry][half].to_bits() ^ 1 << bit);
                    assert!(seen.insert(table_hash(&other)), "entry {entry}, half {half}, bit {bit}");
                }
            }
        }
    }

    /// a block gathered w/ the words of the last one staged gets read from where that went,
    /// any other gets staged fresh, and nothing gets read from a batch handed over
    #[test]
    fn a_block_is_staged_again_only_when_its_words_change() {
        let mut block = Block::default();
        let gather = |block: &mut Block, words: &[u32]| {
            block.words.clear();
            block.words.extend_from_slice(words);
        };
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), None, "nothing staged yet");
        block.staged_at(64);
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), Some(64));
        gather(&mut block, &[1, 2, 4]);
        assert_eq!(block.staged(), None, "a word changed");
        block.staged_at(128);
        gather(&mut block, &[1, 2, 4]);
        assert_eq!(block.staged(), Some(128));
        gather(&mut block, &[1, 2, 3]);
        assert_eq!(block.staged(), None, "only the last block is kept");
        gather(&mut block, &[1, 2, 4]);
        block.at = None;
        assert_eq!(block.staged(), None, "the batch was handed over");
    }

    /// what a surface keeps of guest memory, thru a pixel standing in for its shadow or not,
    /// is what the plain bytes would be, after uploads of memory of one pixel or not,
    /// fills over all of it or rows of it, and write backs that have the bytes written out
    #[test]
    fn a_pixel_standing_in_for_the_shadow_keeps_what_the_bytes_would() {
        let mut seed = 3u32;
        let mut random = move |range: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % range
        };
        let kinds = [Kind::Color(ColorFormat::Rgba8), Kind::Color(ColorFormat::Rgb8), Kind::Color(ColorFormat::Rgb565), Kind::Depth(2), Kind::Depth(3), Kind::Depth(4)];
        for kind in kinds {
            let (width, height) = (16, 24);
            let nothing = Image {
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                view: vk::ImageView::null(),
                layout: vk::ImageLayout::UNDEFINED,
                submitted: vk::ImageLayout::UNDEFINED,
                aspect: vk::ImageAspectFlags::COLOR,
                levels: 1,
                storage: false,
                multisampled: false,
                samples_of_one: false,
                samples: None,
                samples_hold: SamplesHold::Nothing("new"),
                usage: vk::ImageUsageFlags::empty(),
                aspect_views: None,
                pooled: None,
            };
            let mut surface = Surface {
                pending_clear: [None; 2],
                image: nothing,
                addr: 0,
                width,
                height,
                kind,
                tiled: true,
                shadow: Vec::new(),
                pixel: None,
                watch: None,
                checked: false,
                dirty: None,
                dirty_x: None,
                guarded: None,
                write_guarded: None,
                cleared: None,
                stale: None,
                capture: None,
                native: None,
                screen: None,
                upright: None,
                generation: 0,
                twin: None,
                twinned: false,
                half: None,
                halved: false,
                twin_generation: 0,
                twin_upright: None,
                    shot: None,
                twin_shot: None,
                retired: false,
                captures_unread: 0,
                uncaptured: false,
                asked: 0,
                modelled: 0,
                depth_drawn: 0,
                samples_asked: 0,
                transferred: 0,
            begun: false,
            };
            let (size, bpp, row) = (surface.size() as usize, kind.bytes() as usize, surface.row_bytes() as usize);
            // the bytes the shadow stands for, none before the first upload
            let mut bytes: Option<Vec<u8>> = None;
            let mut pixel: Vec<u8> = vec![0; bpp];
            for step in 0..300 {
                // a pixel of its own, or the last one again
                if random(2) == 0 {
                    pixel = (0..bpp).map(|_| random(256) as u8).collect();
                }
                match random(5) {
                    0 | 1 => {
                        // an upload of memory, of one pixel or not
                        let mut uploaded = pixel.repeat(size / bpp);
                        if random(2) == 0 {
                            uploaded[random(size)] ^= 1 + random(255) as u8;
                        }
                        surface.keep(&uploaded);
                        bytes = Some(uploaded);
                    }
                    2 => {
                        // a fill over all of it
                        surface.keep_pixel(&pixel);
                        bytes = Some(pixel.repeat(size / bpp));
                    }
                    3 => {
                        // a fill over rows of tiles
                        let from = random(height as usize / 8) * 8;
                        let to = from + 8 * (1 + random((height as usize - from) / 8));
                        surface.keep_rows(from * row..to * row, &pixel);
                        if let Some(bytes) = &mut bytes {
                            bytes[from * row..to * row].copy_from_slice(&pixel.repeat((to - from) * row / bpp));
                        }
                    }
                    _ => {
                        // a write back, which reads the bytes and changes rows
                        assert_eq!(*surface.shadow(), bytes.clone().unwrap_or_default(), "{kind:?} at step {step}");
                        if let Some(bytes) = &mut bytes {
                            let at = random(height as usize) * row;
                            let drawn: Vec<u8> = (0..row).map(|_| random(256) as u8).collect();
                            surface.shadow()[at..at + row].copy_from_slice(&drawn);
                            bytes[at..at + row].copy_from_slice(&drawn);
                        }
                    }
                }
                match &bytes {
                    Some(bytes) => {
                        assert!(surface.shadows(0..size, bytes), "{kind:?} at step {step}");
                        let mut changed = bytes.clone();
                        changed[random(size)] ^= 0x10;
                        assert!(!surface.shadows(0..size, &changed), "{kind:?} at step {step}");
                        // rows of it, as a screen shows them
                        let (first, rows) = (random(height as usize), random(4) + 1);
                        let rows = first * row..((first + rows) * row).min(size);
                        assert!(surface.shadows(rows.clone(), &bytes[rows.clone()]), "{kind:?} at step {step}");
                        let past = [&bytes[rows.start..], &bytes[..row]].concat();
                        assert!(!surface.shadows(rows.start..size + row, &past), "{kind:?} past the end");
                    }
                    None => assert!(!surface.shadows(0..size, &vec![0; size]), "{kind:?} before an upload"),
                }
            }
        }
    }

    /// the generic pipelines made at the start are every one a draw can ask for while the blend state is dynamic
    #[test]
    fn the_generic_pipelines_made_at_the_start_are_all_a_draw_needs() {
        let made: QuickSet<PipelineKey> = generic_keys(true).into_iter().collect();
        let mut seed = 5u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed
        };
        for _ in 0..1000 {
            let mut fragment: [u32; FRAGMENT_CONSTANTS] = std::array::from_fn(|_| random());
            // is the draw lit
            fragment[26] &= 1;
            for vertex in [VertexStage::Placed, VertexStage::Interpreted] {
                let key = PipelineKey { blend: None, logic_op: None, mask: 0xF, depth: random() & 1 != 0, samples: 1, vertex, fragment };
                // like pipeline_for asks for it
                assert!(made.contains(&PipelineKey { fragment: generic(&key.fragment), ..key }));
            }
        }
    }

    /// a depth buffer scaled up and then down the way blits would comes back the same,
    /// and going down takes the middle of each square, the pixel a nearest blit takes
    #[test]
    fn depth_scaled_up_and_down_comes_back_the_same() {
        let (width, height) = (5u32, 3u32);
        let words: Vec<u32> = (0..width * height).map(|i| 0x0100_0000 * (i % 3) + i * 0x1111).collect();
        let stencil: Vec<u8> = (0..width * height).map(|i| (i * 7) as u8).collect();
        for n in 1..=8 {
            let (up_words, up_stencil) = (scale_up(&words, width, height, width * n, n), scale_up(&stencil, width, height, width * n, n));
            assert_eq!(up_words.len(), (width * height * n * n) as usize);
            // each texel fills its square of n by n
            let scaled = (width * n) as usize;
            for (i, &word) in up_words.iter().enumerate() {
                let (x, y) = ((i % scaled) / n as usize, (i / scaled) / n as usize);
                assert_eq!(word, words[y * width as usize + x], "n {n}, texel {i}");
            }
            let mut data: Vec<u8> = up_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            data.extend_from_slice(&up_stencil);
            let mut expected: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            expected.extend_from_slice(&stencil);
            assert_eq!(scale_down_depth(&data, width, height, width * n, n), expected, "n {n}");
        }
        // down, the middle of each square, x * n + n / 2, 4 * 3 + 2 at 4x
        let n = 4;
        let mut data = vec![0u8; (width * height * n * n * 5) as usize];
        let scaled = width * n;
        let at = (2 * n + n / 2) * scaled + 3 * n + n / 2;
        data[(at * 4) as usize..(at * 4 + 4) as usize].copy_from_slice(&0xABCDEFu32.to_le_bytes());
        data[(width * height * n * n * 4 + at) as usize] = 0x5A;
        let down = scale_down_depth(&data, width, height, width * n, n);
        let to = (2 * width + 3) as usize;
        assert_eq!(&down[to * 4..to * 4 + 4], &0xABCDEFu32.to_le_bytes());
        assert_eq!(down[(width * height) as usize * 4 + to], 0x5A);
    }

    /// a squeezed depth buffer, half as many columns as the scale gives, scales up into the
    /// left half and back down to the same, at the even scales and the odd ones.
    #[test]
    fn a_squeezed_depth_buffer_scales_up_and_down_the_same() {
        let (width, height) = (8u32, 3u32);
        let words: Vec<u32> = (0..width * height).map(|i| 0x0100_0000 * (i % 3) + i * 0x1111).collect();
        let stencil: Vec<u8> = (0..width * height).map(|i| (i * 7) as u8).collect();
        for n in 2..=8 {
            let columns = width * n / 2;
            let (up_words, up_stencil) = (scale_up(&words, width, height, columns, n), scale_up(&stencil, width, height, columns, n));
            assert_eq!(up_words.len(), (columns * height * n) as usize);
            for (i, &word) in up_words.iter().enumerate() {
                let (x, y) = (i % columns as usize, (i / columns as usize) / n as usize);
                assert_eq!(word, words[y * width as usize + x * width as usize / columns as usize], "n {n}, texel {i}");
            }
            let mut data: Vec<u8> = up_words.iter().flat_map(|w| w.to_le_bytes()).collect();
            data.extend_from_slice(&up_stencil);
            let mut expected: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            expected.extend_from_slice(&stencil);
            assert_eq!(scale_down_depth(&data, width, height, columns, n), expected, "n {n}");
        }
    }

    /// every 24 bit depth held as a float comes back the same, and the floats go up as the depths do,
    /// so depth tests against them pass and fail like against the 24 bits
    #[test]
    fn a_depth_held_as_a_float_comes_back_the_same() {
        let mut last = -1.0;
        for d24 in 0..=0xFF_FFFF {
            let float = float_depth(d24);
            assert!(float > last, "{d24:06X}");
            assert_eq!(d24_from_float(float), d24, "{d24:06X}");
            last = float;
        }
        assert_eq!(float_depth(0xFF_FFFF), 1.0);
    }

    /// depth.comp's way of making a float into 24 bits, in floats like the GPU works them,
    /// gives what d24_from_float does, for every float from a half to one (where the two ways part the most),
    /// a spread of those below, and those past either end
    #[test]
    fn the_depth_shader_rounds_floats_as_the_cpu_does() {
        // like depth.comp has it
        let shader = |depth: f32| -> u32 {
            // !(depth > 0.0)
            if depth.is_nan() || depth <= 0.0 {
                return 0;
            }
            if depth >= 1.0 {
                return 0xFF_FFFF;
            }
            let scaled = depth * 16_777_216.0;
            let whole = scaled.floor();
            if depth >= 0.5 {
                return whole as u32 - (depth > 0.5) as u32;
            }
            whole as u32 + (scaled - whole > 0.5) as u32
        };
        let (half, one) = (0.5f32.to_bits(), 1.0f32.to_bits());
        let past = [-1.0, -0.0, f32::MIN_POSITIVE / 2.0, 1.0 + f32::EPSILON, 2.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        for bits in (0..half).step_by(13).chain(half..=one).chain(past.map(f32::to_bits)) {
            let depth = f32::from_bits(bits);
            assert_eq!(shader(depth), d24_from_float(depth), "{depth:e}");
        }
    }

    /// every 24-bit depth, with a stencil, read straight from a depth image
    /// of the format this GPU draws into, by depth.comp as copy_depth runs it,
    /// gives the stencil and the depth's three bytes, top row first: the GPU
    /// reads a 24-bit depth as the float d24 turns back into the same bits.
    #[test]
    fn a_sampled_depth_reads_back_every_24_bit_value() {
        let mut hardware = Hardware::new().expect("Vulkan device for the depth read");
        hardware.begin().unwrap();
        let side = 4096u32;
        let texels = u64::from(side * side);
        let floats = hardware.depth_format == FLOAT_DEPTH_FORMAT;
        let (format, usage, aspect) = surface_image(Kind::Depth(4), hardware.depth_format, false);
        let mut depth = hardware.image(side, side, format, usage, aspect).unwrap();
        let color = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC;
        let mut target = hardware.image(side, side, COLOR_FORMAT, color, vk::ImageAspectFlags::COLOR).unwrap();
        let upload = hardware.buffer(texels * 5, vk::BufferUsageFlags::TRANSFER_SRC, false).unwrap();
        let readback = hardware.buffer(texels * 4, vk::BufferUsageFlags::TRANSFER_DST, true).unwrap();
        let stencil_of = |n: u32| (n.wrapping_mul(7) >> 3) as u8;
        // SAFETY: the buffer is mapped and coherent for its whole size, which nothing else uses
        let data = unsafe { std::slice::from_raw_parts_mut(upload.mapped, (texels * 5) as usize) };
        let (words, stencils) = data.split_at_mut((texels * 4) as usize);
        for n in 0..side * side {
            let word = if floats { float_depth(n).to_bits() } else { n };
            words[n as usize * 4..n as usize * 4 + 4].copy_from_slice(&word.to_le_bytes());
            stencils[n as usize] = stencil_of(n);
        }
        let region = |offset, aspect| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1))
                .image_extent(vk::Extent3D { width: side, height: side, depth: 1 })
        };
        transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, &mut depth, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        // SAFETY: recording outside rendering, the regions within the buffer and the image
        unsafe {
            let regions = [region(0, vk::ImageAspectFlags::DEPTH), region(texels * 4, vk::ImageAspectFlags::STENCIL)];
            hardware.device.cmd_copy_buffer_to_image(hardware.commands, upload.buffer, depth.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions);
        }
        // the depth sampled and the target written, as dispatch_depth takes them
        transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, &mut depth, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, &mut target, vk::ImageLayout::GENERAL);
        let aspects = depth.aspect_views.expect("a sampled depth image's views");
        hardware.dispatch_depth(aspects, target.view, (side, side), [side as i32, side as i32, side as i32, 0, 1]).unwrap();
        hardware.barrier();
        transition_image(&hardware.device, hardware.commands, &mut hardware.barriers, &mut target, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        // SAFETY: as above, into the readback buffer of the target's size
        unsafe {
            let colors = [region(0, vk::ImageAspectFlags::COLOR)];
            hardware.device.cmd_copy_image_to_buffer(hardware.commands, target.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, readback.buffer, &colors);
        }
        hardware.submit().unwrap();
        hardware.wait().unwrap();
        // SAFETY: the GPU is done and the buffer is mapped for its whole size
        let read = unsafe {
            if readback.incoherent {
                let range = [vk::MappedMemoryRange::default().memory(readback.memory).size(vk::WHOLE_SIZE)];
                hardware.device.invalidate_mapped_memory_ranges(&range).unwrap();
            }
            std::slice::from_raw_parts(readback.mapped, (texels * 4) as usize)
        };
        let mut wrong = 0u64;
        for y in 0..side {
            for x in 0..side {
                // the texture's row y is the image's row side - 1 - y
                let n = (side - 1 - y) * side + x;
                let at = ((y * side + x) * 4) as usize;
                let expected = [stencil_of(n), (n >> 16) as u8, (n >> 8) as u8, n as u8];
                if read[at..at + 4] != expected {
                    if wrong < 8 {
                        eprintln!("depth {n:06X} read as {:02X?}, not {expected:02X?}", &read[at..at + 4]);
                    }
                    wrong += 1;
                }
            }
        }
        assert_eq!(wrong, 0, "of {texels} depths, floats {floats}");
        hardware.destroy_buffer(&upload);
        hardware.destroy_buffer(&readback);
        hardware.destroy_image(&depth);
        hardware.destroy_image(&target);
    }
}

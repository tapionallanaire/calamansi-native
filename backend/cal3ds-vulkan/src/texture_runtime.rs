// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: Texture runtime: images, surfaces, framebuffers, samplers, uploads, copies and blits.
//!
//! Images of cached surfaces, and the copies and blits between them. Implements the cache's `Runtime`.
//!
//! # What waits
//!
//! Some copies and blits are not recorded when they are asked for (`waiting`), and what a surface holds may in part still
//! be in an image it left (`hand_over`). [`Surface::image`] and [`Surface::view`] give what is there and know nothing of
//! that. So whoever wants to read or write a surface with commands of its own asks the runtime for its image
//! ([`TextureRuntime::image_of`], [`TextureRuntime::view_of`]) and says what it writes ([`TextureRuntime::note_written`]).
//! The blit helper need not: the runtime has seen to all that when it calls it.

mod copies;
mod geometry;
mod hand_over;
mod image;
mod record;
mod surfaces;
#[cfg(test)]
mod tests;
mod waiting;

use crate::blit_helper::{BlitHelper, Conversion};
use crate::buffers::{StreamBuffer, StreamKind};
use crate::formats::Format;
use crate::render_pass::PassKey;
use crate::scheduler::fatal;
use crate::{Device, Gfx, formats};
use ash::{ext, vk};
use cal3ds_api::settings::TextureFilter;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_video::custom_textures::{CustomFormat, Material};
use cal3ds_video::runtime::{CachedSurface, Runtime, Staging};
use cal3ds_video::surface::{
    BufferTextureCopy, FramebufferParams, PixelFormat, SamplerParams, SurfaceBase, SurfaceParams, SurfaceType,
    TextureBlit, TextureClear, TextureCopy, TextureRelayout,
};
use geometry::{Area, Differs};
use hand_over::{HeldImage, LazyPart};
use image::{Handle, Kind, block_bytes};
use record::Side;
use std::collections::HashSet;
use std::ffi::CString;
use std::sync::Arc;

const LOG: &str = "Render.Vulkan";
/// In the offset of a [`Staging`], above what an offset in a buffer comes to: it is in the buffer for downloads.
const DOWNLOAD: u64 = 1 << 32;

/// Which image of a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Slot {
    /// The scaled one if there is one, else the base.
    Current,
    Base,
    Scaled,
    MultiSampled,
    Custom,
    /// A copy of the render target, for draws that read it.
    Copy,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum View {
    Sample,
    Mip0,
    /// As R32, for a shadow map.
    Storage,
    Depth,
    Stencil,
    /// Alpha reads as 1.
    Opaque,
}

/// It has to go through [`Runtime::retire`]: its images are destroyed with it, and the GPU may still use them.
pub struct Surface {
    base: SurfaceBase,
    format: Format,
    /// What its images are made with, for others of the same kind.
    kind: Kind,
    /// Whether they can be made anew with more uses. Not those of a texture pack.
    can_remake: bool,
    /// By [`Slot`], without `Current`.
    handles: [Option<Handle>; 5],
    current: Slot,
    is_framebuffer: bool,
    is_storage: bool,
    /// A shader wanted the stencil of images that were not made for it.
    wants_stencil: bool,
    /// The multisampled image holds writes that the current one does not have yet.
    msaa_dirty: bool,

    /// The second image (see `TextureRuntime::swap_for_overwrite` and `copy_view`) is brought up to date only where it
    /// may differ from the image the surface is in. For that, everything that writes to that image has to say so
    /// ([`TextureRuntime::note_written`]).
    differs: Differs,
    /// A bit for each of the last eight times that the two changed places, the latest lowest: whether it cost.
    swap_history: u8,
    second_slot: u8,

    /// The images it left and those it has taken back and is free to go on in.
    held: Vec<Arc<HeldImage>>,
    /// Parts of it that are in an image it left, and not in the one it is in yet.
    parts: Vec<LazyPart>,
    next_slot: u8,
}
impl Surface {
    fn new(base: SurfaceBase, format: Format, kind: Kind, can_remake: bool) -> Self {
        Self {
            base,
            format,
            kind,
            can_remake,
            handles: Default::default(),
            current: Slot::Base,
            is_framebuffer: false,
            is_storage: false,
            wants_stencil: false,
            msaa_dirty: false,
            differs: Differs::Everywhere,
            swap_history: 0,
            second_slot: 255,
            held: Vec::new(),
            parts: Vec::new(),
            next_slot: 1,
        }
    }
    fn index(&self, slot: Slot) -> usize {
        (if slot == Slot::Current { self.current } else { slot }) as usize - 1
    }
    fn handle(&self, slot: Slot) -> Option<&Handle> {
        self.handles[self.index(slot)].as_ref()
    }
    fn handle_mut(&mut self, slot: Slot) -> &mut Option<Handle> {
        &mut self.handles[self.index(slot)]
    }
    /// Null if there is none. As it is: see the notes of the module.
    pub fn image(&self, slot: Slot) -> vk::Image {
        self.handle(slot).map_or(vk::Image::null(), Handle::image)
    }
    /// Size of the first level of an image.
    pub fn image_extent(&self, slot: Slot) -> vk::Extent2D {
        self.handle(slot)
            .map_or_else(Default::default, |handle| vk::Extent2D { width: handle.width, height: handle.height })
    }
    /// Made when it is first asked for. As it is: see the notes of the module.
    ///
    /// `Storage` is for images that [`TextureRuntime::make_storage_capable`] gave the surface for R32, and `Stencil` for
    /// those of [`TextureRuntime::make_stencil_sampleable`]. The runtime sees to the second before it calls the blit
    /// helper, where that cannot copy the stencil into its buffer: with several samples, or more pixels than half of it
    /// holds.
    pub fn view(&mut self, _: &Device, view: View, slot: Slot) -> vk::ImageView {
        self.view_in(view, slot)
    }
    fn view_in(&mut self, view: View, slot: Slot) -> vk::ImageView {
        match view {
            View::Storage => self.is_storage = true,
            View::Stencil => self.note_stencil_use(),
            _ => {}
        }
        self.handle_mut(slot).as_mut().map_or(vk::ImageView::null(), |handle| handle.view(view))
    }
    /// Of the surface alone, for passes of its format. With the multisampled image as well if there is one.
    pub fn framebuffer(&mut self, gfx: &mut Gfx) -> vk::Framebuffer {
        self.framebuffer_in(gfx, Slot::Current)
    }
    fn framebuffer_in(&mut self, gfx: &mut Gfx, slot: Slot) -> vk::Framebuffer {
        let Some(handle) = self.handle(slot) else { return vk::Framebuffer::null() };
        if handle.framebuffer != vk::Framebuffer::null() {
            return handle.framebuffer;
        }
        let (width, height, layers) = (handle.width, handle.height, handle.layers);
        let views = if self.base.params.samples > 1 {
            vec![self.view_in(View::Mip0, Slot::Current), self.view_in(View::Mip0, Slot::MultiSampled)]
        } else {
            vec![self.view_in(View::Mip0, slot)]
        };
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(gfx.passes.get(&self.pass_key()))
            .attachments(&views)
            .width(width)
            .height(height)
            .layers(layers);
        // SAFETY: of views that are destroyed together with it.
        let made = unsafe { gfx.device.raw.create_framebuffer(&info, None) }
            .unwrap_or_else(|error| fatal("A framebuffer cannot be created", error));
        if let Some(handle) = self.handle_mut(slot) {
            handle.framebuffer = made;
        }
        made
    }
    fn pass_key(&self) -> PassKey {
        let SurfaceParams { format, kind, samples, .. } = self.base.params;
        match kind {
            SurfaceType::Depth | SurfaceType::DepthStencil => PassKey::new(PixelFormat::Invalid, format, samples),
            _ => PassKey::new(format, PixelFormat::Invalid, samples),
        }
    }
    pub fn format(&self) -> &Format {
        &self.format
    }
    pub fn aspect(&self) -> vk::ImageAspectFlags {
        self.format.aspect
    }
    fn is_colour(&self) -> bool {
        self.aspect() == vk::ImageAspectFlags::COLOR
    }
    /// Everything that is done with its images.
    pub fn access(&self) -> vk::AccessFlags {
        use vk::AccessFlags as Access;
        let mut access = Access::SHADER_READ | Access::TRANSFER_READ | Access::TRANSFER_WRITE;
        if self.is_framebuffer {
            access |= if self.aspect().contains(vk::ImageAspectFlags::COLOR) {
                Access::COLOR_ATTACHMENT_READ | Access::COLOR_ATTACHMENT_WRITE
            } else {
                Access::DEPTH_STENCIL_ATTACHMENT_READ | Access::DEPTH_STENCIL_ATTACHMENT_WRITE
            };
        }
        if self.is_storage {
            access |= Access::SHADER_WRITE;
        }
        access
    }
    pub fn stages(&self) -> vk::PipelineStageFlags {
        use vk::PipelineStageFlags as Stages;
        let mut stages = Stages::TRANSFER | Stages::FRAGMENT_SHADER;
        if self.is_framebuffer {
            stages |= if self.aspect().contains(vk::ImageAspectFlags::COLOR) {
                Stages::COLOR_ATTACHMENT_OUTPUT
            } else {
                Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS
            };
        }
        if self.is_storage {
            stages |= Stages::COMPUTE_SHADER;
        }
        stages
    }
    /// Shaders write its images from here on: barriers wait for that as well.
    pub fn note_storage_use(&mut self) {
        self.is_storage = true;
    }
    /// A shader samples its stencil. If its images were not made for that, the runtime gives it such ones before the blit
    /// helper gets it again.
    pub fn note_stencil_use(&mut self) {
        self.wants_stencil |= self.can_remake && !self.kind.stencil_sampled;
    }

    /// Something wrote to the multisampled image without the current one having it.
    pub fn mark_msaa_dirty(&mut self) {
        self.msaa_dirty = self.base.params.samples > 1;
    }
    pub fn clear_msaa_dirty(&mut self) {
        self.msaa_dirty = false;
    }
    pub fn needs_msaa_resolve(&self) -> bool {
        self.base.params.samples > 1 && self.msaa_dirty
    }

    /// Whether its images can be bound as storage images.
    pub fn has_storage_usage(&self) -> bool {
        self.can_remake && self.kind.usage.contains(vk::ImageUsageFlags::STORAGE)
    }
    /// Whether they can be viewed as R32 as well.
    pub fn has_r32_view(&self) -> bool {
        self.has_storage_usage() && self.kind.flags.contains(vk::ImageCreateFlags::MUTABLE_FORMAT)
    }
    /// Whether it can change places with its second image, see [`TextureRuntime::swap_for_overwrite`].
    pub fn can_swap_for_overwrite(&self) -> bool {
        let params = &self.base.params;
        self.can_remake
            && params.levels == 1
            && params.samples == 1
            && !params.is_cube
            && self.is_colour()
            && self.current == if params.is_scaled() { Slot::Scaled } else { Slot::Base }
    }
    /// Whether parts of it are still in an image it left, see [`TextureRuntime::note_overwritten`](Runtime).
    pub fn has_parts_left_behind(&self) -> bool {
        !self.parts.is_empty()
    }
    /// Whether it makes a difference how small the rectangle given to [`TextureRuntime::note_written`] is: not while the
    /// second image differs everywhere, or is not there.
    pub fn tracks_written(&self) -> bool {
        self.differs != Differs::Everywhere
    }

    fn side(&self, slot: Slot) -> Side {
        Side { image: self.image(slot), access: self.access(), stages: self.stages() }
    }
    fn scaled_size(&self) -> (u32, u32) {
        (self.base.params.scaled_width(), self.base.params.scaled_height())
    }
    fn guest(&self) -> GuestPixels {
        (self.base.params.addr, self.base.params.width, self.base.params.height)
    }
}
impl CachedSurface for Surface {
    fn base(&self) -> &SurfaceBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut SurfaceBase {
        &mut self.base
    }
    fn internal_bytes_per_pixel(&self) -> u32 {
        match self.format.native {
            // The one byte more is for the stencil when an upload takes the two apart.
            vk::Format::D24_UNORM_S8_UINT => 5,
            format => block_bytes(format),
        }
    }
}

pub struct Sampler {
    pub handle: vk::Sampler,
    device: Arc<Device>,
}
impl Drop for Sampler {
    fn drop(&mut self) {
        // SAFETY: the cache keeps samplers for as long as it lives, and the runtime waits for the GPU before that.
        unsafe { self.device.raw.destroy_sampler(self.handle, None) };
    }
}
/// The runtime destroys `handle`: after `retire_framebuffer`, or with itself.
pub struct Framebuffer {
    pub params: FramebufferParams,
    pub handle: vk::Framebuffer,
    pub pass: PassKey,
    pub images: [vk::Image; 2],
    pub views: [vk::ImageView; 2],
    pub width: u32,
    pub height: u32,
    pub scale: ResolutionScale,
}

/// A surface that a blit waits to fill is shown from where the blit would read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShownSource {
    pub view: vk::ImageView,
    pub image: vk::Image,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub rect: Rect<u32>,
}

/// Address, width and height of a surface in guest memory.
type GuestPixels = (PAddr, u32, u32);
/// Guest pixels whose surface needed something of its images, oldest first.
///
/// Games overwrite such a surface every frame (a shadow map is cleared with a memory fill, a depth buffer that is sampled
/// as colour is rendered again), which makes the cache drop it and create it anew: a surface of pixels noted here is
/// created with what it needed, so that it is not given new images every frame. A game has a handful of these at a time.
/// What is noted and no longer true costs one surface its framebuffer compression until it leaves the list.
#[derive(Default)]
struct UseList(Vec<GuestPixels>);
impl UseList {
    const MOST: usize = 64;

    /// Gives the one that had to go for it.
    fn note(&mut self, pixels: GuestPixels) -> Option<GuestPixels> {
        if self.has(pixels) {
            return None;
        }
        let gone = (self.0.len() == Self::MOST).then(|| self.0.remove(0));
        self.0.push(pixels);
        gone
    }
    fn has(&self, pixels: GuestPixels) -> bool {
        self.0.contains(&pixels)
    }
}
#[derive(Default)]
struct Uses {
    storage: UseList,
    /// Those of them that needed a view as R32 too, in no order.
    r32_view: Vec<GuestPixels>,
    stencil: UseList,
    /// Changing places with the second image has cost, see [`TextureRuntime::swaps_cost`].
    costly_swaps: UseList,
}
impl Uses {
    fn note_storage(&mut self, pixels: GuestPixels, r32_view: bool) {
        if r32_view && !self.r32_view.contains(&pixels) {
            self.r32_view.push(pixels);
        }
        if let Some(gone) = self.storage.note(pixels) {
            self.r32_view.retain(|other| *other != gone);
        }
    }
}

/// What the GPU may still be using. Dropping it destroys it.
enum Retired {
    Images {
        _images: Handle,
    },
    Surface {
        _surface: Box<Surface>,
    },
    /// Views are destroyed after the framebuffer they are of.
    Loose {
        device: Arc<Device>,
        framebuffer: vk::Framebuffer,
        view: vk::ImageView,
    },
}
impl Drop for Retired {
    fn drop(&mut self) {
        if let Self::Loose { device, framebuffer, view } = self {
            // SAFETY: the GPU is done with them, and nobody else has them. Null handles are ignored.
            unsafe {
                device.raw.destroy_framebuffer(*framebuffer, None);
                device.raw.destroy_image_view(*view, None);
            }
        }
    }
}
/// The framebuffers that the cache has. They cannot destroy themselves.
struct Framebuffers {
    device: Arc<Device>,
    made: HashSet<vk::Framebuffer>,
}
impl Drop for Framebuffers {
    fn drop(&mut self) {
        for framebuffer in self.made.drain() {
            // SAFETY: the runtime drops this after `Gfx`, which waits for the GPU.
            unsafe { self.device.raw.destroy_framebuffer(framebuffer, None) };
        }
    }
}

/// Owns `Gfx`; see the crate's documentation.
pub struct TextureRuntime {
    /// First, because it waits for the GPU when it is dropped, and the GPU may be using the rest.
    pub gfx: Gfx,
    pub blits: BlitHelper,
    uploads: StreamBuffer,
    downloads: StreamBuffer,
    filter: TextureFilter,
    /// Labels for groups of commands. Only with a debugging tool.
    labels: Option<Arc<ext::debug_utils::Device>>,
    /// With the tick that each was last used in.
    retired: Vec<(Retired, u64)>,
    framebuffers: Framebuffers,
    uses: Uses,
    waiting: waiting::Waiting,
    averages: copies::Averages,
    /// Guest memory of the surface that last had parts left behind in an image it left, while it has some.
    parts_left: Option<(PAddr, PAddr)>,
    last_serial: u64,
}
impl TextureRuntime {
    pub fn new(mut gfx: Gfx, settings: &Arc<Settings>, _frames: u32) -> Self {
        let blits = BlitHelper::new(&mut gfx);
        Self::with(gfx, blits, settings)
    }
    fn with(gfx: Gfx, blits: BlitHelper, settings: &Arc<Settings>) -> Self {
        use vk::BufferUsageFlags as Usage;
        let device = gfx.device.clone();
        let label = c"vkCmdBeginDebugUtilsLabelEXT";
        // SAFETY: a query.
        let has_labels = device.features.debug_tool
            && unsafe { device.instance.get_device_proc_addr(device.raw.handle(), label.as_ptr()) }.is_some();
        let labels = has_labels.then(|| Arc::new(ext::debug_utils::Device::new(&device.instance, &device.raw)));
        let to_cpu = Usage::TRANSFER_DST | Usage::STORAGE_BUFFER;
        Self {
            blits,
            uploads: StreamBuffer::new(&device, Usage::TRANSFER_SRC, device.budget.upload, StreamKind::Upload),
            downloads: StreamBuffer::new(&device, to_cpu, device.budget.download, StreamKind::Download),
            filter: settings.texture_filter,
            labels,
            retired: Vec::new(),
            framebuffers: Framebuffers { device, made: HashSet::new() },
            uses: Uses::default(),
            waiting: Default::default(),
            averages: Default::default(),
            parts_left: None,
            last_serial: 0,
            gfx,
        }
    }
    pub fn apply_settings(&mut self, settings: &Arc<Settings>) {
        self.filter = settings.texture_filter;
    }

    /// The screen can sample the source of a held blit instead of its result. Gives the view and the part.
    /// [`Self::shown_source`] tells more of it.
    pub fn shown_through_blit(&mut self, surface: &Surface, rect: &Rect<u32>) -> Option<(vk::ImageView, Rect<u32>)> {
        self.shown_source(surface, rect).map(|shown| (shown.view, shown.rect))
    }
    /// A view of a surface that is drawn at a higher scale, averaged for a draw at the console's. `None` for a surface
    /// that is not, or that cannot be averaged.
    pub fn averaged_view(&mut self, surface: &mut Surface) -> Option<vk::ImageView> {
        self.averaged_sample(surface).map(|(view, _)| view)
    }

    // What the C++ has as methods of a surface, which knows its runtime there.

    /// An image of the surface, for any use: what waits to be put into the surface is there.
    pub fn image_of(&mut self, surface: &mut Surface, slot: Slot) -> vk::Image {
        self.settle(surface);
        surface.image(slot)
    }
    /// A view of the surface. `sampled_within`: for a draw that samples it and can take texels only within that rectangle
    /// (in pixels of the image). Of what is still in an image the surface left only the parts that reach into it are
    /// fetched, where all of them are otherwise.
    ///
    /// The surface's images can change here, if they are not of the kind that has such a view.
    pub fn view_of(
        &mut self,
        surface: &mut Surface,
        view: View,
        slot: Slot,
        sampled_within: Option<&Rect<u32>>,
    ) -> vk::ImageView {
        self.carry_out_into(surface.base.serial);
        // What is sampled may be any of the surface, unless the draw has said where its texels lie. Not for the view it
        // is drawn to through: a draw says where it writes (`note_written`).
        if view != View::Mip0 {
            self.take_parts(surface, sampled_within);
        }
        match view {
            View::Storage => {
                self.make_storage_capable(surface, true);
            }
            // A stencil view is asked for only where the stencil cannot be copied into a buffer for a shader to read
            // instead. Images that can have it are not compressed on GPUs that sample it from depth and stencil as one
            // (the Adreno 610). The depth alone can always be sampled.
            View::Stencil => {
                self.make_stencil_sampleable(surface);
            }
            _ => {}
        }
        surface.view_in(view, slot)
    }
    /// The view to draw to it through. It is a render target from here on.
    pub fn framebuffer_view(&mut self, surface: &mut Surface) -> vk::ImageView {
        surface.is_framebuffer = true;
        self.view_of(surface, View::Mip0, Slot::Current, None)
    }
    /// The R32 view for atomic access. Shaders write it from here on.
    pub fn storage_view(&mut self, surface: &mut Surface) -> vk::ImageView {
        surface.is_storage = true;
        self.view_of(surface, View::Storage, Slot::Current, None)
    }
    fn settle(&mut self, surface: &mut Surface) {
        self.carry_out_into(surface.base.serial);
        // Whoever asks for the image may read any of it.
        self.take_parts(surface, None);
    }
    /// For a shader of the blit helper that reads the surface.
    fn settle_for_shader(&mut self, surface: &mut Surface) {
        /// Bytes that the blit helper has for the stencil of a surface. One copy takes half of it at most, so that it
        /// never waits for the one before it.
        const STENCIL_BUFFER: u64 = 32 << 20;
        if surface.base.params.kind == SurfaceType::DepthStencil {
            let room = STENCIL_BUFFER.min(self.gfx.device.features.max_texel_buffer) / 2;
            let extent = surface.image_extent(Slot::Current);
            let pixels = u64::from(extent.width) * u64::from(extent.height);
            if surface.wants_stencil || surface.base.params.samples > 1 || pixels > room {
                self.make_stencil_sampleable(surface);
            }
        }
        self.settle(surface);
    }

    /// Something writes to the surface within a rectangle of its image.
    pub fn note_written(&mut self, surface: &mut Surface, rect: &Rect<u32>) {
        // What waits to be read from the image is read before it changes. What waits to be put there goes there first, as
        // the write covers only a part.
        self.carry_out_both(surface.base.serial);
        // What is written in part is there in full first.
        self.take_parts(surface, Some(rect));
        surface.differs.note(Area::of(rect));
    }
    /// The same where the rectangle is not known.
    pub fn note_all_written(&mut self, surface: &mut Surface) {
        self.carry_out_both(surface.base.serial);
        self.take_parts(surface, None);
        surface.differs = Differs::Everywhere;
    }

    /// The number that names a surface for what the runtime keeps about it: the cache moves surfaces about.
    fn serial_of(&mut self, surface: &mut Surface) -> u64 {
        if surface.base.serial == 0 {
            self.last_serial += 1;
            surface.base.serial = self.last_serial;
        }
        surface.base.serial
    }
    /// Takes images that were replaced while commands that use them may still be on their way to the GPU.
    fn retire_images(&mut self, images: Option<Handle>) {
        if let Some(images) = images {
            self.retire_late(Retired::Images { _images: images });
        }
    }
    fn retire_late(&mut self, what: Retired) {
        let tick = self.resource_tick();
        self.retired.push((what, tick));
    }
    fn retire_framebuffer_handle(&mut self, framebuffer: vk::Framebuffer, view: vk::ImageView) {
        if (framebuffer, view) != (vk::Framebuffer::null(), vk::ImageView::null()) {
            self.retire_late(Retired::Loose { device: self.gfx.device.clone(), framebuffer, view });
        }
    }

    /// What the image of the surface holds is about to be read otherwise than by a render pass that draws into it: depth
    /// and stencil that a pass did not store is then missed.
    fn note_read_by(&mut self, surface: &Surface, within: Option<&Rect<u32>>, by: Option<&str>) {
        if surface.base.params.kind == SurfaceType::DepthStencil {
            let area = within.map(record::area_of);
            self.gfx.passes.note_depth_read_by(surface.image(Slot::Current), area, by);
        }
    }
}
impl Runtime for TextureRuntime {
    type Surface = Surface;
    type Sampler = Sampler;
    type Framebuffer = Framebuffer;

    fn create_surface(&mut self, params: &SurfaceParams, flags: u32) -> Self::Surface {
        self.make_surface(params, flags)
    }
    fn create_custom_surface(&mut self, like: &SurfaceBase, material: &Arc<Material>) -> Self::Surface {
        self.make_custom_surface(like, material)
    }
    fn retire(&mut self, mut surface: Self::Surface) {
        self.note_removed(&mut surface);
        // One that is let go of too early: what waits to read it is done now, while it can be.
        self.carry_out_from(surface.base.serial);
        // The images it left belong to the blits that wait to read them. They may do so later than this.
        for held in std::mem::take(&mut surface.held) {
            self.let_go(held);
        }
        self.retire_late(Retired::Surface { _surface: Box::new(surface) });
    }
    fn retire_framebuffer(&mut self, framebuffer: Self::Framebuffer) {
        if self.framebuffers.made.remove(&framebuffer.handle) {
            self.retire_framebuffer_handle(framebuffer.handle, vk::ImageView::null());
        }
    }
    fn free_retired(&mut self) {
        if !self.retired.is_empty() {
            let free_tick = self.resource_free_tick();
            self.retired.retain(|(_, last_used)| free_tick <= *last_used);
        }
    }
    fn create_sampler(&mut self, params: &SamplerParams) -> Self::Sampler {
        const CLAMP_TO_BORDER: u32 = 1;
        let device = &self.gfx.device;
        let has_border = params.wrap_s == CLAMP_TO_BORDER || params.wrap_t == CLAMP_TO_BORDER;
        let has_own_border = has_border && device.features.custom_border_color;
        let (mag, min) = (formats::filter(params.mag_filter), formats::filter(params.min_filter));
        // Not if nearest filtering is used at all, as drivers are only recommended (not enforced) to follow the filters
        // in such cases. Adreno drivers are an example of this, as they force linear filtering when using anisotropic
        // filtering.
        let is_anisotropic = device.features.anisotropy && mag == vk::Filter::LINEAR && min == vk::Filter::LINEAR;
        let mut border = vk::SamplerCustomBorderColorCreateInfoEXT::default()
            .custom_border_color(vk::ClearColorValue { float32: formats::color_rgba8(params.border_color) })
            .format(vk::Format::UNDEFINED);
        // SAFETY: a query, and a complete description of a sampler.
        let made = unsafe {
            let most = || device.instance.get_physical_device_properties(device.physical).limits.max_sampler_anisotropy;
            let mut info = vk::SamplerCreateInfo::default()
                .mag_filter(mag)
                .min_filter(min)
                .mipmap_mode(formats::mipmap_mode(params.mip_filter))
                .address_mode_u(formats::wrap(params.wrap_s))
                .address_mode_v(formats::wrap(params.wrap_t))
                .anisotropy_enable(is_anisotropic)
                .max_anisotropy(if is_anisotropic { most() } else { 1.0 })
                .compare_op(vk::CompareOp::ALWAYS)
                .min_lod(params.lod_min as f32)
                .max_lod(params.lod_max as f32)
                .border_color(vk::BorderColor::INT_OPAQUE_BLACK);
            if has_own_border {
                info = info.border_color(vk::BorderColor::FLOAT_CUSTOM_EXT).push_next(&mut border);
            }
            device.raw.create_sampler(&info, None)
        };
        let handle = made.unwrap_or_else(|error| fatal("A sampler cannot be created", error));
        Sampler { handle, device: device.clone() }
    }
    fn create_framebuffer(
        &mut self,
        params: &FramebufferParams,
        colour: Option<&mut Self::Surface>,
        depth: Option<&mut Self::Surface>,
    ) -> Self::Framebuffer {
        self.make_framebuffer(params, colour, depth)
    }
    fn framebuffer_params<'a>(&self, framebuffer: &'a Self::Framebuffer) -> &'a FramebufferParams {
        &framebuffer.params
    }
    fn resource_tick(&self) -> u64 {
        self.gfx.scheduler.ticks().current()
    }
    /// Asks the driver, so that what is no longer used goes at once.
    fn resource_free_tick(&self) -> u64 {
        self.gfx.scheduler.ticks().refresh()
    }
    fn submit(&mut self) {
        self.gfx.flush(None, None);
    }

    fn find_staging(&mut self, size: u32, upload: bool) -> Staging {
        let buffer = if upload { &mut self.uploads } else { &mut self.downloads };
        let (offset, _) = buffer.map(&mut self.gfx, size, 16);
        Staging { offset: u64::from(offset) | if upload { 0 } else { DOWNLOAD }, size }
    }
    fn staging(&mut self, staging: Staging) -> &mut [u8] {
        let buffer = if staging.offset & DOWNLOAD == 0 { &mut self.uploads } else { &mut self.downloads };
        buffer.data(staging.offset as u32, staging.size)
    }
    fn invalidate_staging(&mut self, staging: Staging) {
        self.downloads.invalidate(staging.offset as u32, staging.size);
    }
    fn upload(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, from: Staging) {
        self.upload_pixels(surface, copy, from);
    }
    fn upload_custom(&mut self, surface: &mut Self::Surface, material: &Material, level: u32) {
        self.upload_picture(surface, material, level);
    }
    fn download(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, to: Staging, wait: bool) {
        self.download_pixels(surface, copy);
        if wait {
            self.gfx.finish();
        }
        self.downloads.commit(&self.gfx.scheduler, to.size);
    }
    fn scale_up(&mut self, surface: &mut Self::Surface, scale: ResolutionScale, samples: u8) {
        self.enlarge(surface, scale, samples);
    }

    fn clear(&mut self, surface: &mut Self::Surface, clear: &TextureClear) -> bool {
        self.clear_texture(surface, clear)
    }
    fn copy(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copies: &[TextureCopy]) -> bool {
        self.copy_textures(from, to, copies)
    }
    fn copy_within(&mut self, surface: &mut Self::Surface, copies: &[TextureCopy]) -> bool {
        self.copy_inside(surface, copies)
    }
    fn blit(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, blit: &TextureBlit) -> bool {
        self.blit_textures(from, to, blit)
    }
    fn blit_within(&mut self, surface: &mut Self::Surface, blit: &TextureBlit) -> bool {
        self.blit_inside(surface, blit)
    }
    fn reinterpret(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy) -> bool {
        use PixelFormat::*;
        if from.base.keeps_etc_blocks || to.base.keeps_etc_blocks {
            return false;
        }
        self.note_read_by(from, None, Some("a conversion to another format"));
        let (src, dst) = (from.base.params.format, to.base.params.format);
        assert_ne!(src, dst, "a conversion to the same format");
        self.note_all_written(to);

        if !from.format.needs_conversion && !to.format.needs_conversion && from.base.params.kind == to.base.params.kind
        {
            return self.copy_textures(from, to, &[*copy]);
        }
        let of_one_sample = from.base.params.samples == 1 && to.base.params.samples == 1;
        let conversion = match (src, dst) {
            (D24S8, Rgba8) => Conversion::D24S8ToRgba8,
            // A game copies its 16-bit depth buffer into a texture and samples it as two bytes a texel, for a blur by
            // distance or a fog. Without this the depth image was read back from the GPU, which waits for all the GPU has
            // queued, laid out again on the CPU and loaded into the texture at the console's resolution, every time the
            // game drew with it (Dead or Alive: Dimensions, once a frame in the scenes it tells its story in).
            (D16, Rg8) if of_one_sample => Conversion::D16ToRg8,
            (Rg8, D16) if of_one_sample => Conversion::Rg8ToD16,
            (Rgba8, D24S8) if of_one_sample => Conversion::Rgba8ToD24S8,
            (Rgba4, Rgb5A1) if of_one_sample => Conversion::Rgba4ToRgb5A1,
            _ => {
                log::warn!(
                    target: LOG,
                    "Unimplemented reinterpretation {}({:?}) -> {}({:?})",
                    src.name(),
                    from.format.native,
                    dst.name(),
                    to.format.native
                );
                return false;
            }
        };
        if matches!(conversion, Conversion::D24S8ToRgba8 | Conversion::D16ToRg8) {
            // These write the destination as a storage image, in its own format.
            self.make_storage_capable(to, false);
            if !to.has_storage_usage() {
                return false;
            }
        }
        self.settle_for_shader(from);
        self.blits.convert(&mut self.gfx, conversion, from, to, copy)
    }
    fn relayout(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, relayout: &TextureRelayout) -> bool {
        // It writes the destination as a storage image, in its own format.
        self.make_storage_capable(to, false);
        self.note_all_written(to);
        copies::note_moved(copies::PixelMove::Relayout, (relayout.dst_rect.width(), relayout.dst_rect.height()));
        self.settle_for_shader(from);
        self.blits.relayout(&mut self.gfx, from, to, relayout)
    }
    fn can_relayout(&self, from: &Self::Surface, to: &Self::Surface) -> bool {
        use PixelFormat::*;
        let (src, dst) = (&from.base.params, &to.base.params);
        dst.format == Rgba8
            && self.gfx.device.format(Rgba8).storage
            && matches!(src.format, Rgba8 | Rgb8 | D24S8)
            && (src.samples, dst.samples) == (1, 1)
            && !from.base.is_custom()
            && !to.base.is_custom()
    }
    fn copy_when_used(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy) {
        self.copy_later(from, to, copy);
    }
    fn generate_mipmaps(&mut self, surface: &mut Self::Surface) {
        self.make_smaller_levels(surface);
    }

    fn needs_conversion(&self, surface: &Self::Surface) -> bool {
        // Depth with stencil is seen to elsewhere, as the two are taken apart.
        surface.format.needs_conversion
            && surface.format.aspect != vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL
    }
    fn supports_half_scale_targets(&self) -> bool {
        true
    }
    fn supports_custom_format(&self, format: CustomFormat) -> bool {
        self.gfx.device.custom_format(format).transfer
    }

    fn has_pending_blits(&self) -> bool {
        !self.waiting.is_empty()
    }
    fn carry_out_blits_into(&mut self, surface: &mut Self::Surface) {
        self.carry_out_into(surface.base.serial);
    }
    fn carry_out_blits_from(&mut self, surface: &mut Self::Surface) {
        self.carry_out_from(surface.base.serial);
    }
    fn note_overwritten(&mut self, surface: &mut Self::Surface, area: &Rect<u32>) {
        self.drop_copies_within(surface.base.serial, area);
        if surface.is_colour() {
            self.overwrite(surface, area);
        }
    }
    fn note_removed(&mut self, surface: &mut Self::Surface) {
        self.drop_blit_into(surface.base.serial);
        // What it held of these pixels is of no use to whoever has the surface next: nothing of it is fetched any more.
        for part in std::mem::take(&mut surface.parts) {
            self.let_go(part.from);
        }
        self.parts_changed(surface);
    }
    fn still_needed(&mut self, surface: &mut Self::Surface) -> bool {
        self.is_still_read(surface.base.serial)
    }
    fn may_take_over_now(&self, surface: &Self::Surface) -> bool {
        surface.base.params.kind != SurfaceType::Texture
            && !surface.base.is_custom()
            && !self.waiting.reads(surface.base.serial)
    }
    fn note_read(&mut self, surface: &Self::Surface, within: Option<&Rect<u32>>) {
        self.note_read_by(surface, within, None);
    }

    fn begin_scope(&mut self, name: impl FnOnce() -> String) {
        let Some(labels) = self.labels.clone() else { return };
        let name = CString::new(name().replace('\0', "")).unwrap_or_default();
        self.gfx.scheduler.record(move |_, commands| {
            let label = vk::DebugUtilsLabelEXT::default().label_name(&name);
            // SAFETY: a command buffer that is being recorded.
            unsafe { labels.cmd_begin_debug_utils_label(commands, &label) };
        });
    }
    fn end_scope(&mut self) {
        let Some(labels) = self.labels.clone() else { return };
        // SAFETY: as above.
        self.gfx.scheduler.record(move |_, commands| unsafe { labels.cmd_end_debug_utils_label(commands) });
    }
}

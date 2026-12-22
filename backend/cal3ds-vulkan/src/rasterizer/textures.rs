// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! What a draw samples.

use super::VulkanRasterizer;
use crate::pipelines::SetKind;
use crate::texture_runtime::{Slot, View};
use ash::vk;
use cal3ds_common::hitch_tracker;
use cal3ds_common::host::SlotId;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::Rect;
use cal3ds_pica::draw_facts::sampled_units;
use cal3ds_pica::frame_state;
use cal3ds_pica::regs::{CubeFace, FullTextureConfig, RegsInternal, TextureFilter, TextureType};
use cal3ds_pica::texture::TextureInfo;
use cal3ds_video::cache::DrawTarget;
use cal3ds_video::runtime::CachedSurface;
use cal3ds_video::surface::{
    NULL_SAMPLER, NULL_SURFACE, NULL_SURFACE_CUBE, PixelFormat, SurfaceParams, SurfaceType, TextureCubeConfig, flag,
};

type Bound = (vk::ImageView, vk::Sampler);
/// What the set of the last draw holds. Most draws ask for what the draw before them had, and then that draw's set is used
/// again instead of a new one being taken and written; the writing alone was 2% of the emulation thread in one game.
#[derive(PartialEq)]
pub(super) struct LastSet {
    bindings: [Bound; 4],
    tick: u64,
}
#[cfg(test)]
impl LastSet {
    pub fn tick(&self) -> u64 {
        self.tick
    }
}

/// What [`VulkanRasterizer::sync_textures`] does with the units that take the target of the draw.
#[derive(Clone, Copy, Default)]
pub(super) struct OwnTarget {
    /// The draw replaces all of the colour in its rectangle.
    pub overwritten: bool,
    /// Units that take it at the pixel each fragment is written to, for which the shader reads the framebuffer (which is
    /// one for that then): nothing is bound for them, and the target stays in its image.
    pub own_pixel_units: u32,
}

pub(super) fn is_cube(regs: &RegsInternal) -> bool {
    matches!(regs.texturing.texture0().texture_type(), TextureType::TEXTURE_CUBE | TextureType::SHADOW_CUBE)
}

impl VulkanRasterizer {
    /// What is bound where nothing is sampled.
    pub(super) fn null_view(&mut self, id: SlotId) -> vk::ImageView {
        if self.runtime.gfx.device.features.null_descriptor {
            return vk::ImageView::null();
        }
        self.surface_view(id)
    }
    pub(super) fn null_storage_view(&mut self) -> vk::ImageView {
        if self.runtime.gfx.device.features.null_descriptor {
            return vk::ImageView::null();
        }
        self.runtime.storage_view(&mut self.cache.surfaces[NULL_SURFACE])
    }
    fn surface_view(&mut self, id: SlotId) -> vk::ImageView {
        self.runtime.view_of(&mut self.cache.surfaces[id], View::Sample, Slot::Current, None)
    }
    fn sampler(&mut self, texture: &FullTextureConfig<'_>, nearest: bool) -> vk::Sampler {
        let id = self.cache.sampler_of(&mut self.runtime, texture.config, nearest);
        self.cache.samplers[id].handle
    }
    fn set_texture_size(&mut self, unit: usize, size: [f32; 4]) {
        let old = &mut self.uniforms.fs.texture_size[unit];
        if *old != size {
            *old = size;
            self.uniforms.fs_dirty = true;
        }
    }
    /// The image a surface is in when the draw samples it.
    fn note_read(&mut self, image: vk::Image) {
        self.draw.reads.push(image);
    }
    fn image_size(&self, id: SlotId) -> [f32; 2] {
        let extent = self.cache.surfaces[id].image_extent(Slot::Current);
        [extent.width as f32, extent.height as f32]
    }

    /// Binds the textures of all units that are on.
    ///
    /// The surfaces of the target can change images: the colour surface moves to its other one for a draw that samples it
    /// and overwrites all of the rectangle it is confined to, and either is given new ones when a texture is made from it
    /// that its own do not do for. So the target is to be looked up again after this.
    pub(super) fn sync_textures(
        &mut self,
        regs: &RegsInternal,
        target: &DrawTarget,
        own: OwnTarget,
        texel_bounds: &[Option<[f32; 4]>; 3],
    ) {
        let framebuffer = &self.cache.framebuffers[target.framebuffer].params;
        let (colour, level) = (framebuffer.colour, framebuffer.colour_level);
        let samples = self.draw.state.samples;
        let blend = self.draw.state.blend();
        let blends_in_shader = blend.color_emulated() | blend.alpha_emulated() != 0;
        let may_swap = own.overwritten && samples <= 1 && level == 0 && !blends_in_shader;
        // The draw is a blur that is kept at the console's scale.
        let averages = colour.is_some() && {
            let params = &self.cache.surfaces[colour].base().params;
            params.scale.scale.is_native() && self.cache.is_native_blur_target(params)
        };
        let units = sampled_units(regs);
        // Fills its binding itself, and its faces are not gathered.
        let cube = units & 1 != 0 && is_cube(regs);
        let null_sampler = self.cache.samplers[NULL_SAMPLER].handle;

        self.draw.rows_from_top = 0;
        self.draw.own_pixel = 0;
        self.draw.reads.clear();
        self.draw.reads_known = !cube;
        let mut wanted = [Bound::default(); 4];
        let mut faces = Vec::new();
        let mut reusable = !cube;
        // The view of the target's image before it moved to the other one.
        let mut swapped = None;

        for (unit, texture) in regs.texturing.textures().iter().enumerate() {
            let kind = texture.config.texture_type();
            // A unit that is off, or that no stage, bump map or shadow reads, has nothing, and the cache is not asked. With
            // the null sampler: the number of a surface is no number of a sampler. The cube's named a sampler that a fresh
            // cache had not made yet, right after a state was loaded: Fire Emblem Awakening, which leaves a cube in a unit
            // it switches off.
            if units >> unit & 1 == 0 {
                let is_cube = matches!(kind, TextureType::TEXTURE_CUBE | TextureType::SHADOW_CUBE);
                let view = self.null_view(if is_cube { NULL_SURFACE_CUBE } else { NULL_SURFACE });
                wanted[unit] = (view, null_sampler);
                continue;
            }
            match kind {
                TextureType::SHADOW_2D if unit == 0 => {
                    let id = self.texture_of(regs, unit);
                    // The shader looks the shadow map up by texel, and is told its size.
                    let [width, height] = self.image_size(id);
                    self.set_texture_size(unit, [width, height, 1.0 / width, 1.0 / height]);
                    // It gathers the texels, which hold depths as integers: a sampler that filters has no business with
                    // those.
                    let sampler = self.sampler(texture, true);
                    let surface = &mut self.cache.surfaces[id];
                    surface.base_mut().flags |= flag::SHADOW_SOURCE;
                    wanted[unit] = (self.runtime.storage_view(surface), sampler);
                    let image = surface.image(Slot::Current);
                    self.note_read(image);
                    continue;
                }
                TextureType::SHADOW_CUBE if unit == 0 => {
                    faces = self.shadow_cube(regs);
                    continue;
                }
                TextureType::TEXTURE_CUBE if unit == 0 => {
                    faces = self.texture_cube(regs);
                    continue;
                }
                _ => {}
            }

            let id = self.texture_of(regs, unit);
            let sampler = self.sampler(texture, false);
            self.count_texture(id);
            // The fragment shader works the level of detail out from the size of the host texture, which it is told instead
            // of asking the texture for it at every fragment.
            let [width, height] = self.image_size(id);
            self.set_texture_size(unit, [width, height, 0.0, 0.0]);
            let surface = &mut self.cache.surfaces[id];
            let format = surface.base().params.format;
            if is_skipped(format) {
                wanted[unit] = (self.surface_view(NULL_SURFACE), sampler);
                continue;
            }
            if surface.base().keeps_etc_blocks {
                // The fragment shader chosen for the draw turns t over for this unit.
                self.draw.rows_from_top |= 1 << unit;
            }

            let is_target = id == colour && level == 0;
            let view = if !is_target {
                if averages && self.is_averaged(id, texture) {
                    // First whatever waits to be put there.
                    self.surface_view(id);
                    let surface = &mut self.cache.surfaces[id];
                    let (width, height) = (surface.base().params.width, surface.base().params.height);
                    if let Some((view, image)) = self.runtime.averaged_sample(surface) {
                        self.set_texture_size(unit, [width as f32, height as f32, 0.0, 0.0]);
                        wanted[unit] = (view, sampler);
                        self.note_read(image);
                        continue;
                    }
                }
                let surface = &mut self.cache.surfaces[id];
                // A target that left its image to whoever shows the picture and has not fetched what was beside the
                // picture: the draw has said where its texels lie, and only the parts they can be in are fetched. Monster
                // Hunter 4 Ultimate copies the scene out of its target with such a draw, which reads the picture and none
                // of the rows and columns beside it: 1.56 million pixels a frame at 7x.
                let within = texel_bounds[unit]
                    .filter(|_| surface.has_parts_left_behind())
                    .and_then(|bounds| sampled_within(&surface.base().params, texture, bounds));
                self.runtime.view_of(surface, View::Sample, Slot::Current, within.as_ref())
            } else if let Some(view) = swapped {
                // Another unit samples the target as well.
                view
            } else if own.own_pixel_units >> unit & 1 != 0 {
                frame_state::line(|| {
                    format!(
                        "  vk tex{unit} is the colour target at the fragment's own pixel: read from the framebuffer"
                    )
                });
                self.draw.own_pixel |= 1 << unit;
                wanted[unit] = (self.null_view(NULL_SURFACE), sampler);
                continue;
            } else if may_swap && surface.can_swap_for_overwrite() {
                // The draw samples what it draws to and leaves nothing of it in the rectangle it is confined to: a
                // full-screen effect done in place. Instead of copying all of the target for it to sample, it draws to the
                // target's second image.
                frame_state::line(|| {
                    format!("  vk tex{unit} is the colour target, all overwritten: the target moves to its other image")
                });
                reusable = false;
                *swapped.insert(self.runtime.swap_for_overwrite(surface, &target.areas.draw))
            } else {
                frame_state::line(|| format!("  vk tex{unit} is the colour target: sampling a copy"));
                reusable = false;
                self.runtime.copy_view(surface)
            };
            wanted[unit] = (view, sampler);
            let image = self.cache.surfaces[id].image(Slot::Current);
            self.note_read(image);
        }

        if blends_in_shader && colour.is_some() {
            reusable = false;
            frame_state::line(|| "  vk blend emulation: shader reads a copy of the colour target".into());
            wanted[3] = (self.runtime.copy_view(&mut self.cache.surfaces[colour]), null_sampler);
        }

        let set = LastSet { bindings: wanted, tick: self.runtime.gfx.scheduler.ticks().current() };
        if reusable && self.last_textures.as_ref() == Some(&set) {
            return;
        }
        let descriptors = self.pipelines.acquire_set(SetKind::Texture);
        let updates = &mut self.runtime.gfx.updates;
        for (index, (view, sampler)) in (0..).zip(faces) {
            updates.image(descriptors, 0, index, view, sampler);
        }
        for (binding, (view, sampler)) in (0..).zip(wanted) {
            let is_unused = binding == 3 && sampler == vk::Sampler::null();
            if !(cube && binding == 0 || is_unused) {
                updates.image(descriptors, binding, 0, view, sampler);
            }
        }
        self.last_textures = reusable.then_some(set);
    }

    fn texture_of(&mut self, regs: &RegsInternal, unit: usize) -> SlotId {
        let levels = regs.texturing.textures()[unit].config.lod().max_level();
        self.cache.texture(&mut self.runtime, &TextureInfo::of_unit(&regs.texturing, unit), levels)
    }
    fn count_texture(&mut self, id: SlotId) {
        if !hitch_tracker::is_enabled() {
            return;
        }
        let surface = &mut self.cache.surfaces[id];
        let bytes = u64::from(surface.internal_bytes_per_pixel());
        let base = surface.base_mut();
        let params = &base.params;
        let pixels = u64::from(params.width) * u64::from(params.height);
        let on_host = match base.keeps_etc_blocks {
            true => pixels / 2,
            false => u64::from(params.scaled_width()) * u64::from(params.scaled_height()) * bytes,
        };
        let format = params.format;
        let on_guest = pixels * u64::from(format.bits()) / 8;
        let last = &mut base.sampled_in_summary;
        hitch_tracker::note_texture_sampled(format as usize, format.name(), on_host, on_guest, last);
    }
    /// Whether a blur at the console's scale samples an average of the host's pixels: filtered between four of them only, it
    /// would leave the others out.
    fn is_averaged(&self, id: SlotId, texture: &FullTextureConfig<'_>) -> bool {
        let base = self.cache.surfaces[id].base();
        let params = &base.params;
        !params.scale.scale.is_native()
            && params.levels == 1
            && params.kind == SurfaceType::Colour
            && params.samples <= 1
            && !base.keeps_etc_blocks
            && texture.config.min_filter() == TextureFilter::LINEAR
            && self.runtime.gfx.device.format(params.format).blit
    }

    /// Views of the six faces, each a surface of its own.
    fn shadow_cube(&mut self, regs: &RegsInternal) -> Vec<Bound> {
        let texture = &regs.texturing.textures()[0];
        let sampler = self.sampler(texture, false);
        let mut info = TextureInfo::of_unit(&regs.texturing, 0);
        let face = |face| {
            info.addr = regs.texturing.cube_physical_address(face);
            let id = self.cache.texture(&mut self.runtime, &info, 0);
            let surface = &mut self.cache.surfaces[id];
            surface.base_mut().flags |= flag::SHADOW_SOURCE;
            (self.runtime.storage_view(surface), sampler)
        };
        CubeFace::ALL.into_iter().map(face).collect()
    }
    fn texture_cube(&mut self, regs: &RegsInternal) -> Vec<Bound> {
        let texture = &regs.texturing.textures()[0];
        let config = TextureCubeConfig {
            faces: CubeFace::ALL.map(|face| regs.texturing.cube_physical_address(face)),
            width: texture.config.width(),
            levels: texture.config.lod().max_level() + 1,
            format: texture.format.0,
        };
        let id = self.cache.texture_cube(&mut self.runtime, &config);
        let sampler = self.sampler(texture, false);
        vec![(self.surface_view(id), sampler)]
    }

    /// The images of the target that the fragment shader takes itself.
    pub(super) fn sync_utility_images(&mut self, regs: &RegsInternal, target: &DrawTarget) {
        let colour = self.cache.framebuffers[target.framebuffer].views[0];
        // Only a shader that renders a shadow map declares this image. Lighting that reads a shadow samples the texture
        // unit the selector names, which is bound with the others: a storage view of that texture would give its images
        // storage usage for nothing (an Adreno compresses none with it), and an ETC1 texture kept in its blocks has none
        // to give (Luigi's Mansion: Dark Moon's lighting reads its shadow from one).
        let storage = if regs.framebuffer.is_shadow_rendering() { colour } else { self.null_storage_view() };
        let set = self.pipelines.acquire_set(SetKind::Utility);
        let updates = &mut self.runtime.gfx.updates;
        updates.storage_image(set, 0, storage);
        if self.draw.own_pixel != 0 {
            updates.input_attachment(set, 2, colour);
        }
    }
}

/// Experiments that leave textures out, to see what they cost.
fn is_skipped(format: PixelFormat) -> bool {
    use PixelFormat::*;
    Experiment::SkipEtcTextures.on() && matches!(format, Etc1 | Etc1A4)
        || Experiment::SkipNarrowTextures.on() && matches!(format, Ia8 | Rg8 | I8 | A8 | Ia4 | I4 | A4)
}

/// The pixels of the image that a draw can take, if it samples all of the surface as its texture and only texels within
/// `bounds`: x0, y0, x1, y1. A filtered sample takes in the texel next to it as well.
fn sampled_within(
    params: &SurfaceParams,
    texture: &FullTextureConfig<'_>,
    [x0, y0, x1, y1]: [f32; 4],
) -> Option<Rect<u32>> {
    let config = texture.config;
    if (params.addr, params.width, params.height) != (config.physical_address(), config.width(), config.height()) {
        return None;
    }
    let is_filtered = [config.mag_filter(), config.min_filter()] != [TextureFilter::NEAREST; 2];
    let margin = f32::from(u8::from(is_filtered));
    let scale_x = params.scaled_width() as f32 / params.width as f32;
    let scale_y = params.scaled_height() as f32 / params.height as f32;
    let low = |texel: f32, scale: f32| ((texel * scale).floor() - margin).max(0.0) as u32;
    let high = |texel: f32, scale: f32| ((texel * scale).ceil() + margin).max(0.0) as u32;
    Some(Rect { left: low(x0, scale_x), top: high(y1, scale_y), right: high(x1, scale_x), bottom: low(y0, scale_y) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;
    use cal3ds_common::math::ResolutionScale;
    use cal3ds_pica::regs::TextureConfig;
    use cal3ds_video::surface::SurfaceScale;

    #[test]
    fn pixels_a_draw_can_sample() {
        let mut config = TextureConfig::zeroed();
        config.set_width(256);
        config.set_height(128);
        let scale = SurfaceScale { scale: ResolutionScale::whole(2), ..Default::default() };
        let mut params = SurfaceParams { width: 256, height: 128, scale, ..Default::default() };
        params.addr = config.physical_address();
        let within = |params: &SurfaceParams, config: &TextureConfig| {
            let texture = FullTextureConfig { enabled: true, config, format: Zeroable::zeroed() };
            sampled_within(params, &texture, [0.0, 10.25, 100.0, 20.25])
        };
        assert_eq!(within(&params, &config), Some(Rect { left: 0, top: 41, right: 200, bottom: 20 }));
        config.set_mag_filter(TextureFilter::LINEAR);
        assert_eq!(within(&params, &config), Some(Rect { left: 0, top: 42, right: 201, bottom: 19 }));
        params.width = 128;
        assert_eq!(within(&params, &config), None, "another texture");
    }
}

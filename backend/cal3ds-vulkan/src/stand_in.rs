// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: Stand-in uber-shader drawn while the real pipeline builds.
//!
//! One large fragment shader that draws any configuration it knows from uniforms, while the draw's own is compiled: an
//! option (`Settings::stand_in_shaders`), in use as it comes where the GPU can shade it coarsely. Without it such a draw is
//! left out, to turn up some frames later, when the driver has compiled its shader (tens of milliseconds for one of a scene
//! with many lights: Luigi's Mansion: Dark Moon on an Adreno 722, 29 ms each for the 120 a new room brings). With it the
//! draw is there from the first frame: the stand-in is compiled once, and a pipeline is put together of it and the draw's
//! vertex stage in no time where the driver builds the stages of a pipeline one by one. The draw's own pipeline is built as
//! before and takes over when it is there.
//!
//! The price is the GPU's time: the stand-in takes several times as long for a pixel (ten times in that game). So a
//! pipeline with it shades one fragment for a square of pixels where the GPU can ([`STAND_IN_STRIDE`]), for the frames it is
//! in use, which then cost what the game's own shaders do. Where the GPU cannot, the variants for that do less: lighting
//! without tables, and textures sampled as the GPU does it.
//!
//! It does not know every configuration ([`configure`]): a draw it cannot stand in for is left out as before. Who asks for
//! it, and the draws whose vertices the CPU shades meanwhile (`vk_rasterizer_stand_in.cpp`), is in `rasterizer/waiting.rs`.
//!
//! Where it differs from the C++: the shaders are compiled before the build (`stand_in/compile.py`), so there is no file
//! that keeps their SPIR-V and nothing to compile when a game starts. And the procedural texture is worked out before the
//! lighting, which can have its normals or shadow from it: the C++ does it after, so that such a light reads nothing.

mod config;
#[cfg(test)]
mod tests;

pub use config::configure;

use crate::Gfx;
use crate::device::Device;
use crate::pipelines::{Builds, STAND_IN_SHADER, STAND_IN_STRIDE, Shader};
use ash::vk;
use bytemuck::{Pod, Zeroable, bytes_of, pod_collect_to_vec, pod_read_unaligned};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::math::{hash_combine, hash64};
use cal3ds_pica::shader_gen::FsUniforms;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Weak};

const LOG: &str = "Render.Vulkan";

/// One combiner stage. What the numbers mean is said in the shader, `stand_in/fragment.glsl`.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInStage {
    /// Red, green, blue and alpha.
    pub inputs: [[i32; 4]; 4],
    pub color_sign: [f32; 4],
    pub color_add: [f32; 4],
    pub alpha_sign: [f32; 4],
    pub alpha_add: [f32; 4],
}
/// Uniform block after [`FsUniforms`]. The layout is that of `stand_in/fragment.glsl`.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInConfig {
    pub frame: [i32; 4],
    pub units: [[i32; 4]; 3],
    pub lighting: [i32; 4],
    pub shadow: [i32; 4],
    pub luts: [[i32; 4]; 7],
    pub lut_values: [[f32; 4]; 7],
    pub lights: [[i32; 4]; 8],
    pub stage_count: [i32; 4],
    pub stages: [StandInStage; 6],
    pub proctex0: [i32; 4],
    pub proctex1: [i32; 4],
    pub proctex2: [f32; 4],
    pub blend: [i32; 4],
}
const _: () = assert!(size_of::<StandInConfig>() == 1296);

#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInUniforms {
    pub fs: FsUniforms,
    pub config: StandInConfig,
}

const _: () = assert!(size_of::<StandInUniforms>() < 16384, "every device takes a block of that size");

pub const VARIANTS: u32 = 26;
/// The first of each kind of variant. Those by the kind of texture in unit 0 have three: 2D, shadow map, cube map.
mod variant {
    /// The hot plain forms, 0 to 11: twice six, with lighting and without. Each six are three kinds of texture times two
    /// ways of depth, the rasterizer's and one that the shader writes.
    pub const LIT: u32 = 6;
    /// With procedural texture and lighting, by the kind of texture.
    pub const PROCTEX_LIT: u32 = 12;
    pub const PROCTEX_UNLIT: u32 = 15;
    pub const CUSTOM_NORMAL: u32 = 16;
    /// Those before this one can shade coarsely, the others are for each pixel.
    pub const COARSE: u32 = 17;
    /// What goes into a shadow map, by the kind of texture.
    pub const SHADOW: u32 = COARSE;
    /// Reads the pixel that is drawn to.
    pub const OWN_PIXEL_FAST: u32 = 20;
    pub const OWN_PIXEL_FULL: u32 = 21;
    /// Blends with minimum or maximum itself.
    pub const BLEND_FAST: u32 = 22;
    /// By the kind of texture.
    pub const BLEND_FULL: u32 = 23;
}

/// What a pipeline has in `StaticPipelineState::shaders` for a variant that shades as coarsely as is asked for, if it can.
/// The others shade each pixel, whatever is asked for: no pipeline may have a coarser rate with them.
pub fn shader_number(variant: u32, rate_log2: u32) -> u64 {
    let rate = if variant < variant::COARSE { rate_log2 } else { 0 };
    STAND_IN_SHADER + u64::from(variant) + u64::from(rate) * STAND_IN_STRIDE
}

/// The SPIR-V of all variants for one kind of device. `barycentric`: the shader gets the quaternions of the three vertices.
/// `tangents`: normal and tangent instead. `fast`: for a GPU that cannot shade coarsely.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pack {
    barycentric: bool,
    tangents: bool,
    fast: bool,
}
impl Pack {
    fn of(device: &Device, fast: bool) -> Self {
        let barycentric = device.features.fragment_shader_barycentric;
        Self { barycentric, tangents: !device.features.geometry_shader && !barycentric, fast }
    }
    fn packed(self) -> &'static [u8] {
        match (self.barycentric, self.tangents, self.fast) {
            (true, _, false) => include_bytes!("stand_in/corners.zst"),
            (true, _, true) => include_bytes!("stand_in/corners_fast.zst"),
            (false, true, false) => include_bytes!("stand_in/tangents.zst"),
            (false, true, true) => include_bytes!("stand_in/tangents_fast.zst"),
            (false, false, false) => include_bytes!("stand_in/quaternion.zst"),
            (false, false, true) => include_bytes!("stand_in/quaternion_fast.zst"),
        }
    }
    /// The hash of the shader's text, and the variants. `stand_in/compile.py` writes it.
    fn unpack(self) -> (u64, Vec<Vec<u32>>) {
        let data = cal3ds_common::container::decompress(self.packed(), 16 << 20).expect("part of the program");
        let (text, rest) = data.split_at(8);
        let (lengths, mut code) = rest.split_at(4 * VARIANTS as usize);
        let lengths: Vec<u32> = pod_collect_to_vec(lengths);
        let shaders = lengths.into_iter().map(|words| {
            let (shader, rest) = code.split_at(4 * words as usize);
            code = rest;
            pod_collect_to_vec(shader)
        });
        (pod_read_unaligned(text), shaders.collect())
    }
}

/// What the driver made of the shaders, apart from the caches of the titles: from a file for this driver and these shaders,
/// so that they are there at once in every title and not compiled again for each.
struct DriverData {
    device: Arc<Device>,
    cache: vk::PipelineCache,
    path: PathBuf,
    /// The size of the driver's data that the file holds.
    stored: AtomicUsize,
}
impl DriverData {
    fn load(device: &Arc<Device>, dirs: &UserDirs, pack: Pack) -> Self {
        let features = &device.features;
        let key = [
            features.vendor.into(),
            features.device.into(),
            features.driver_version.into(),
            features.own_driver_version.into(),
            // Which of the packs it is, too.
            hash64(pack.packed()),
        ];
        let key = key.into_iter().fold(hash64(&features.pipeline_cache_uuid), hash_combine);
        let folder = dirs.path(UserPath::Shader).join("vulkan").join("pipeline");
        let path = folder.join(format!("stand_in-{key:016X}.bin"));
        let mut data = if files::exists(&path) {
            let failed = |error: &std::io::Error| log::error!(target: LOG, "{} is not read: {error}", path.display());
            files::read(&path).inspect_err(failed).unwrap_or_default()
        } else {
            Vec::new()
        };
        if !is_of_driver(&data, device) {
            data.clear();
        }
        let make = |data: &[u8]| {
            let info = vk::PipelineCacheCreateInfo::default().initial_data(data);
            // SAFETY: the data lives through the call and was the driver's own.
            unsafe { device.raw.create_pipeline_cache(&info, None) }
        };
        // An empty one if it does not take the data. None at all is the cache of the title for the stand-in as well.
        let cache = make(&data).or_else(|_| make(&[])).unwrap_or_else(|error| {
            log::error!(target: LOG, "No pipeline cache for the stand-in fragment shader: {error}");
            vk::PipelineCache::null()
        });
        log::info!(
            target: LOG,
            "Stand-in fragment shader: {} bytes of the driver's from {}",
            data.len(),
            path.display()
        );
        let new = Self { device: device.clone(), cache, path, stored: AtomicUsize::new(0) };
        new.stored.store(new.data().map_or(0, |data| data.len()), Relaxed);
        new
    }
    fn data(&self) -> Option<Vec<u8>> {
        if self.cache == vk::PipelineCache::null() {
            return None;
        }
        // SAFETY: the driver sees to it that others use the cache meanwhile.
        let data = unsafe { self.device.raw.get_pipeline_cache_data(self.cache) };
        data.inspect_err(|error| log::error!(target: LOG, "No data of the stand-in's pipeline cache: {error}")).ok()
    }
    /// Writes what the driver made of the shaders to the file if there is more of it than the file has.
    fn store_when_grown(&self) {
        let stored = self.stored.load(Relaxed);
        let Some(data) = self.data().filter(|data| data.len() > stored) else { return };
        // Being killed while writing leaves the file as it was.
        if let Err(error) = files::write_atomic(&self.path, &data) {
            return log::error!(target: LOG, "The stand-in's pipeline cache could not be written: {error}");
        }
        log::info!(
            target: LOG,
            "Stand-in fragment shader: {} bytes of the driver's stored (were {stored})",
            data.len()
        );
        self.stored.store(data.len(), Relaxed);
    }
}
impl Drop for DriverData {
    fn drop(&mut self) {
        // SAFETY: the pipelines are built by now, see `StandIn`.
        unsafe { self.device.raw.destroy_pipeline_cache(self.cache, None) };
    }
}
/// By the header that every such data begins with, `VkPipelineCacheHeaderVersionOne`.
fn is_of_driver(data: &[u8], device: &Device) -> bool {
    let features = &device.features;
    data.get(8..32).is_some_and(|header| {
        header[..8] == *bytes_of(&[features.vendor, features.device]) && header[8..] == features.pipeline_cache_uuid
    })
}

/// The shaders, for as long as this lives. It has to outlive the building of pipelines with them, so the rasterizer drops
/// its `PipelineCache` first.
pub struct StandIn {
    /// Waited for before the driver's data goes.
    worker: ThreadWorker,
    driver: Arc<DriverData>,
    /// Those that shade each pixel, by variant. Then the same for coarser rates, each a shader of its own to
    /// [`Builds::find_shader`].
    shaders: Vec<Arc<Shader>>,
    builds: Weak<Builds>,
    frame: u32,
}
impl StandIn {
    /// It cannot be made from this: see [`Self::with_builds`], which the rasterizer has to call instead.
    pub fn new(_: &mut Gfx, _: bool) -> Self {
        unimplemented!("the stand-in's shaders have to be known to `Builds`: call `StandIn::with_builds`")
    }
    /// `fast`: for a GPU that cannot shade coarsely. All shaders are there when this returns. The driver compiles them with
    /// the first pipelines.
    pub fn with_builds(builds: &Arc<Builds>, dirs: &UserDirs, fast: bool) -> Self {
        let device = builds.device();
        let pack = Pack::of(device, fast);
        let driver = Arc::new(DriverData::load(device, dirs, pack));
        builds.set_stand_in_driver_cache(driver.cache);

        let (_, code) = pack.unpack();
        let coarsest = device.features.shading_rate_log2.min(2);
        let mut shaders = Vec::new();
        for rate in 0..=coarsest {
            let count = if rate == 0 { VARIANTS } else { variant::COARSE };
            for (number, code) in (0..count).zip(&code) {
                let shader = builds.shader(shader_number(number, rate), vk::ShaderStageFlags::FRAGMENT, code.clone());
                shaders.push(shader);
            }
        }
        Self {
            worker: ThreadWorker::new(1, "Stand-in shaders"),
            driver,
            shaders,
            builds: Arc::downgrade(builds),
            frame: 0,
        }
    }
    pub fn shader(&self, variant: u32) -> Arc<Shader> {
        self.shaders[variant as usize].clone()
    }
    /// Every frame. The cache of the driver is stored only now and then, on the worker, if it has grown.
    pub fn end_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        if self.frame.is_multiple_of(512) {
            let driver = self.driver.clone();
            self.worker.queue(move || driver.store_when_grown());
        }
    }
}
impl Drop for StandIn {
    fn drop(&mut self) {
        self.worker.wait_idle();
        // Gone already if the rasterizer goes.
        if let Some(builds) = self.builds.upgrade() {
            builds.set_stand_in_driver_cache(vk::PipelineCache::null());
        }
    }
}

//! The performance graph of Lossless Scaling's frame generation 3.1: which shader runs on which images,
//! ported from lsfg-vk 1.0 (MIT, see THIRD_PARTY_LICENSES.txt). The shaders are the player's own, see
//! lossless.rs. Two pictures go in, and one comes out for each moment between them asked for.
//!
//! It is recorded into the caller's command buffer: one queue, every image in the general layout, and
//! every step after a barrier on what the one before wrote.

use std::path::Path;

use ash::vk;

use super::framegen::{make_image, OwnImage};
use super::lossless::{spirv, SHADERS};
use super::vulkan::find_memory_type;

type Result<T> = std::result::Result<T, String>;

/// an image of the graph, by its place in Graph::images.
type Id = usize;
const IN: [Id; 2] = [0, 1];

struct Pipeline {
    sets: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

/// one dispatch. a step that reads the last pictures' images has a set per picture in turn.
struct Step {
    shader: usize,
    sets: Vec<vk::DescriptorSet>,
    groups: [u32; 2],
}

pub(super) struct Graph {
    device: ash::Device,
    /// all but the pictures in and out, which are the caller's.
    images: Vec<OwnImage>,
    views: Vec<vk::ImageView>,
    sizes: Vec<[u32; 2]>,
    pipelines: Vec<Pipeline>,
    samplers: Vec<vk::Sampler>,
    constants: vk::Buffer,
    constants_memory: vk::DeviceMemory,
    pool: vk::DescriptorPool,
    steps: Vec<Step>,
    frame: u64,
}

/// the samplers: clamped to transparent black, to white, and to the edge.
const BLACK: usize = 0;
const WHITE: usize = 1;
const EDGE: usize = 2;

/// how far apart the constants of the passes are, the most a device may ask for.
const STRIDE: u64 = 256;
/// the constants of the steps before the generated pictures, then FIRST_FLOW and its like per picture.
const STILL: usize = 0;
const MIDDLE: usize = 1;
/// where the coarsest gamma, the coarsest delta and the rest have theirs in a picture's.
const FIRST_FLOW: usize = 0;
const FIRST_DETAIL: usize = 1;
const REST: usize = 2;

fn of_picture(picture: usize, which: usize) -> usize {
    2 + 3 * picture + which
}

/// the constants as the shaders read them.
fn constants(time: f32, first_flow: bool, first_detail: bool, inverse_flow: f32) -> [u32; 12] {
    // the input's offset, the two first passes, the colour kind, HDR, the scale, the time and the
    // threshold of what counts as interface
    [0, 0, first_flow.into(), first_detail.into(), 0, 0, inverse_flow.to_bits(), time.to_bits(), 0.5f32.to_bits(), 0, 0, 0]
}

fn vk_error(what: &'static str) -> impl Fn(vk::Result) -> String {
    move |error| format!("{what}: {error}")
}

/// sides at a coarser level, never none.
fn coarser([width, height]: [u32; 2], by: u32) -> [u32; 2] {
    [(width >> by).max(1), (height >> by).max(1)]
}

fn halved([width, height]: [u32; 2]) -> [u32; 2] {
    [width.div_ceil(2), height.div_ceil(2)]
}

pub(super) struct On<'a> {
    pub device: &'a ash::Device,
    pub memory: &'a vk::PhysicalDeviceMemoryProperties,
}

impl Graph {
    /// a graph on the caller's images: two pictures in, and the pictures out, all of one size.
    pub(super) fn new(on: &On<'_>, dir: &Path, inputs: [vk::ImageView; 2], outputs: &[vk::ImageView], size: [u32; 2], flow_percent: u32) -> Result<Graph> {
        let inverse_flow = 100.0 / flow_percent.clamp(25, 100) as f32;
        let mut graph = Graph {
            device: on.device.clone(),
            images: Vec::new(),
            views: inputs.iter().chain(outputs).copied().collect(),
            sizes: vec![size; 2 + outputs.len()],
            pipelines: Vec::new(),
            samplers: Vec::new(),
            constants: vk::Buffer::null(),
            constants_memory: vk::DeviceMemory::null(),
            pool: vk::DescriptorPool::null(),
            steps: Vec::new(),
            frame: 0,
        };
        // what was made goes with graph when a step of this fails
        graph.make_pipelines(dir)?;
        graph.make_samplers()?;
        graph.make_constants(on, outputs.len(), inverse_flow)?;
        graph.make_pool(outputs.len() as u32)?;
        graph.wire(on, outputs.len(), size, inverse_flow)?;
        Ok(graph)
    }

    fn make_pipelines(&mut self, dir: &Path) -> Result<()> {
        for shader in &SHADERS {
            let code = spirv(dir, shader.name)?;
            let binds = shader.binds;
            let kinds = [
                (binds.buffers, vk::DescriptorType::UNIFORM_BUFFER),
                (binds.samplers, vk::DescriptorType::SAMPLER),
                (binds.sampled, vk::DescriptorType::SAMPLED_IMAGE),
                (binds.storage, vk::DescriptorType::STORAGE_IMAGE),
            ];
            let bindings: Vec<_> = kinds
                .iter()
                .flat_map(|&(count, kind)| (0..count).map(move |_| kind))
                .zip(0..)
                .map(|(kind, binding)| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(binding)
                        .descriptor_type(kind)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::COMPUTE)
                })
                .collect();
            // SAFETY: plain object creation on a live device; what exists when one fails is in self,
            // or destroyed here
            unsafe {
                let device = &self.device;
                let sets = device
                    .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                    .map_err(vk_error("set layout"))?;
                self.pipelines.push(Pipeline { sets, layout: vk::PipelineLayout::null(), pipeline: vk::Pipeline::null() });
                let made = self.pipelines.last_mut().expect("pushed above");
                let set_layouts = [sets];
                made.layout = device
                    .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts), None)
                    .map_err(vk_error("pipeline layout"))?;
                let module = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(vk_error("shader"))?;
                let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
                let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(made.layout);
                let pipelines = device.create_compute_pipelines(vk::PipelineCache::null(), &[info], None);
                device.destroy_shader_module(module, None);
                made.pipeline = pipelines.map_err(|(_, error)| format!("pipeline {}: {error}", shader.name))?[0];
            }
        }
        Ok(())
    }

    fn make_samplers(&mut self) -> Result<()> {
        for (address, border, compare) in [
            (vk::SamplerAddressMode::CLAMP_TO_BORDER, vk::BorderColor::FLOAT_TRANSPARENT_BLACK, vk::CompareOp::NEVER),
            (vk::SamplerAddressMode::CLAMP_TO_BORDER, vk::BorderColor::FLOAT_OPAQUE_WHITE, vk::CompareOp::NEVER),
            (vk::SamplerAddressMode::CLAMP_TO_EDGE, vk::BorderColor::FLOAT_TRANSPARENT_BLACK, vk::CompareOp::ALWAYS),
        ] {
            let info = vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                .address_mode_u(address)
                .address_mode_v(address)
                .address_mode_w(address)
                .compare_op(compare)
                .max_lod(vk::LOD_CLAMP_NONE)
                .border_color(border);
            // SAFETY: plain object creation on a live device
            self.samplers.push(unsafe { self.device.create_sampler(&info, None) }.map_err(vk_error("sampler"))?);
        }
        Ok(())
    }

    fn make_constants(&mut self, on: &On<'_>, generated: usize, inverse_flow: f32) -> Result<()> {
        let mut all = vec![constants(0.0, false, false, inverse_flow), constants(0.5, false, false, inverse_flow)];
        for picture in 0..generated {
            let time = (picture + 1) as f32 / (generated + 1) as f32;
            all.extend([(true, false), (false, true), (false, false)].map(|(flow, detail)| constants(time, flow, detail, inverse_flow)));
        }
        // SAFETY: plain object creation on a live device, and writes inside the memory mapped
        unsafe {
            let size = STRIDE * all.len() as u64;
            let info = vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::UNIFORM_BUFFER);
            self.constants = self.device.create_buffer(&info, None).map_err(vk_error("constants"))?;
            let needs = self.device.get_buffer_memory_requirements(self.constants);
            let visible = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let kind = find_memory_type(on.memory, needs.memory_type_bits, visible).ok_or("no memory for the constants")?;
            let info = vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(kind);
            self.constants_memory = self.device.allocate_memory(&info, None).map_err(vk_error("constants"))?;
            self.device.bind_buffer_memory(self.constants, self.constants_memory, 0).map_err(vk_error("constants"))?;
            let mapped = self
                .device
                .map_memory(self.constants_memory, 0, size, vk::MemoryMapFlags::empty())
                .map_err(vk_error("constants"))?
                .cast::<u8>();
            for (i, values) in all.iter().enumerate() {
                std::ptr::copy_nonoverlapping(values.as_ptr().cast::<u8>(), mapped.add(i * STRIDE as usize), size_of_val(values));
            }
            self.device.unmap_memory(self.constants_memory);
        }
        Ok(())
    }

    fn make_pool(&mut self, generated: u32) -> Result<()> {
        // more than the graph has: 7 levels of 6 sets and a few before the pictures, 93 for each picture
        let sets = 64 + 96 * generated;
        let size = |ty, each| vk::DescriptorPoolSize { ty, descriptor_count: sets * each };
        let sizes = [
            size(vk::DescriptorType::UNIFORM_BUFFER, 1),
            size(vk::DescriptorType::SAMPLER, 2),
            size(vk::DescriptorType::SAMPLED_IMAGE, 6),
            size(vk::DescriptorType::STORAGE_IMAGE, 7),
        ];
        let info = vk::DescriptorPoolCreateInfo::default().max_sets(sets).pool_sizes(&sizes);
        // SAFETY: plain object creation on a live device
        self.pool = unsafe { self.device.create_descriptor_pool(&info, None) }.map_err(vk_error("descriptor pool"))?;
        Ok(())
    }

    fn image(&mut self, on: &On<'_>, size: [u32; 2], format: vk::Format) -> Result<Id> {
        let image = make_image(on.device, on.memory, format, size[0], size[1])?;
        self.views.push(image.view);
        self.sizes.push(size);
        self.images.push(image);
        Ok(self.views.len() - 1)
    }

    /// adds a step: a shader with its constants and samplers, on the images each turn reads and those it
    /// writes, a group for every `side` pixels of `over`.
    fn step(&mut self, name: &str, constants: usize, samplers: &[usize], turns: &[Vec<Id>], writes: &[Id], over: [u32; 2], side: u32) -> Result<()> {
        let shader = SHADERS.iter().position(|shader| shader.name == name).ok_or("a shader the graph has no name for")?;
        let binds = SHADERS[shader].binds;
        let fits = samplers.len() == binds.samplers as usize
            && writes.len() == binds.storage as usize
            && turns.iter().all(|reads| reads.len() == binds.sampled as usize);
        if !fits {
            return Err(format!("shader {name} is wired to the wrong images"));
        }
        let layouts = vec![self.pipelines[shader].sets; turns.len()];
        let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pool).set_layouts(&layouts);
        // SAFETY: the pool and the layouts are live
        let sets = unsafe { self.device.allocate_descriptor_sets(&info) }.map_err(vk_error("descriptor sets"))?;
        for (&set, reads) in sets.iter().zip(turns) {
            let buffer =
                [vk::DescriptorBufferInfo::default().buffer(self.constants).offset(STRIDE * constants as u64).range(size_of::<[u32; 12]>() as u64)];
            let image = |&id: &Id| [vk::DescriptorImageInfo::default().image_view(self.views[id]).image_layout(vk::ImageLayout::GENERAL)];
            let with: Vec<_> = samplers.iter().map(|&i| [vk::DescriptorImageInfo::default().sampler(self.samplers[i])]).collect();
            let (reads, writes): (Vec<_>, Vec<_>) = (reads.iter().map(image).collect(), writes.iter().map(image).collect());
            let mut updates = Vec::new();
            if binds.buffers > 0 {
                updates.push(vk::WriteDescriptorSet::default().descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&buffer));
            }
            for (kind, infos) in
                [(vk::DescriptorType::SAMPLER, &with), (vk::DescriptorType::SAMPLED_IMAGE, &reads), (vk::DescriptorType::STORAGE_IMAGE, &writes)]
            {
                updates.extend(infos.iter().map(|info| vk::WriteDescriptorSet::default().descriptor_type(kind).image_info(info)));
            }
            let updates: Vec<_> = updates.into_iter().zip(0..).map(|(update, binding)| update.dst_set(set).dst_binding(binding)).collect();
            // SAFETY: the set is new, and everything it points at lives as long as the graph
            unsafe { self.device.update_descriptor_sets(&updates, &[]) };
        }
        self.steps.push(Step { shader, sets, groups: over.map(|pixels| pixels.div_ceil(side)) });
        Ok(())
    }

    fn wire(&mut self, on: &On<'_>, generated: usize, size: [u32; 2], inverse_flow: f32) -> Result<()> {
        const COLOR: vk::Format = vk::Format::R8G8B8A8_UNORM;
        const GRAY: vk::Format = vk::Format::R8_UNORM;
        const FLOW: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
        // what a coarser level would have given, for the coarsest
        let nothing = self.image(on, [1, 1], COLOR)?;

        // the picture's brightness at seven sizes
        let flow_size = size.map(|side| ((side as f32 / inverse_flow) as u32).max(1));
        let levels = (0..7).map(|i| self.image(on, coarser(flow_size, i), GRAY)).collect::<Result<Vec<_>>>()?;
        self.step("mipmaps", STILL, &[BLACK], &IN.map(|picture| vec![picture]), &levels, flow_size, 64)?;

        // the features of each, kept for the last three pictures
        let mut features: Vec<[[Id; 2]; 3]> = vec![[[0; 2]; 3]; 7];
        for (level, &from) in levels.iter().enumerate().rev() {
            let half = halved(self.sizes[from]);
            let quarter = halved(half);
            let (a, b) = (self.image(on, half, COLOR)?, self.image(on, half, COLOR)?);
            let c = [self.image(on, quarter, COLOR)?, self.image(on, quarter, COLOR)?];
            for kept in &mut features[level] {
                *kept = [self.image(on, quarter, COLOR)?, self.image(on, quarter, COLOR)?];
            }
            self.step("alpha0", STILL, &[BLACK], &[vec![from]], &[a], half, 8)?;
            self.step("alpha1", STILL, &[BLACK], &[vec![a]], &[b], half, 8)?;
            self.step("alpha2", STILL, &[BLACK], &[vec![b]], &c, quarter, 8)?;
            // this one writes in turns where the others read in turns
            let at = self.steps.len();
            for kept in features[level] {
                self.step("alpha3", STILL, &[BLACK], &[c.to_vec()], &kept, quarter, 8)?;
            }
            let turns = self.steps.drain(at..).collect::<Vec<_>>();
            let sets = turns.iter().flat_map(|step| step.sets.clone()).collect();
            self.steps.push(Step { sets, ..turns.into_iter().next().ok_or("no turns")? });
        }

        // what changed over the three, at six sizes
        let finest = features[0];
        let area = self.sizes[finest[0][0]];
        let a = [self.image(on, area, COLOR)?, self.image(on, area, COLOR)?];
        let b = [self.image(on, area, COLOR)?, self.image(on, area, COLOR)?];
        let changes = (0..6).map(|i| self.image(on, coarser(area, i), GRAY)).collect::<Result<Vec<_>>>()?;
        let three = [0, 1, 2].map(|turn| [finest[(turn + 1) % 3], finest[(turn + 2) % 3], finest[turn]].concat());
        self.step("beta0", STILL, &[WHITE], &three, &a, area, 8)?;
        self.step("beta1", STILL, &[BLACK], &[a.to_vec()], &b, area, 8)?;
        self.step("beta2", STILL, &[BLACK], &[b.to_vec()], &a, area, 8)?;
        self.step("beta3", STILL, &[BLACK], &[a.to_vec()], &b, area, 8)?;
        self.step("beta4", MIDDLE, &[BLACK], &[b.to_vec()], &changes, area, 32)?;

        // the motion from coarse to fine, and the detail of the three finest, once for each picture out:
        // its images are used again for the next
        struct Level {
            size: [u32; 2],
            a: [Id; 3],
            b: [Id; 2],
            out: Id,
            detail: Option<([Id; 3], [Id; 2], [Id; 2])>,
        }
        let mut flows = Vec::new();
        for level in 0..7 {
            let size = self.sizes[features[6 - level][0][0]];
            let mut color = || self.image(on, size, COLOR);
            let (a, b) = ([color()?, color()?, color()?], [color()?, color()?]);
            let detail = match level {
                4.. => Some(([color()?, color()?, color()?], [color()?, color()?])),
                _ => None,
            };
            let out = self.image(on, size, FLOW)?;
            let detail = match detail {
                Some((a, b)) => Some((a, b, [self.image(on, size, FLOW)?, self.image(on, size, FLOW)?])),
                None => None,
            };
            flows.push(Level { size, a, b, out, detail });
        }
        for picture in 0..generated {
            let rest = of_picture(picture, REST);
            for (level, flow) in flows.iter().enumerate() {
                let kept = features[6 - level];
                let changed = changes[(6 - level).min(5)];
                let two = |more: &[Id]| [0, 1, 2].map(|turn| [&kept[(turn + 2) % 3][..], &kept[turn][..], more].concat());
                let size = flow.size;
                let coarser = level.checked_sub(1).map(|below| flows[below].out);
                let first = if coarser.is_none() { of_picture(picture, FIRST_FLOW) } else { rest };
                let (a, b, below) = (flow.a, flow.b, coarser.unwrap_or(nothing));
                self.step("gamma0", first, &[WHITE, EDGE], &two(&[below]), &a, size, 8)?;
                self.step("gamma1", first, &[BLACK], &[a.to_vec()], &b, size, 8)?;
                self.step("gamma2", first, &[BLACK], &[b.to_vec()], &a[..2], size, 8)?;
                self.step("gamma3", first, &[BLACK], &[a[..2].to_vec()], &b, size, 8)?;
                self.step("gamma4", first, &[BLACK, EDGE], &[vec![b[0], b[1], below, changed]], &[flow.out], size, 8)?;
                let Some((a, b, out)) = flow.detail else { continue };
                let coarser = flows[level - 1].detail.map(|(_, _, out)| (flows[level - 1].out, out));
                let first = if coarser.is_none() { of_picture(picture, FIRST_DETAIL) } else { rest };
                let (motion, below) = coarser.unwrap_or((nothing, [nothing; 2]));
                self.step("delta0", first, &[WHITE, EDGE], &two(&[motion]), &a, size, 8)?;
                self.step("delta1", first, &[BLACK], &[a.to_vec()], &b, size, 8)?;
                self.step("delta2", first, &[BLACK], &[b.to_vec()], &a[..2], size, 8)?;
                self.step("delta3", first, &[BLACK], &[a[..2].to_vec()], &b, size, 8)?;
                self.step("delta4", first, &[BLACK, EDGE], &[vec![b[0], b[1], motion, changed]], &out[..1], size, 8)?;
                self.step("delta5", first, &[WHITE, EDGE], &two(&[motion, below[0]]), &b[..1], size, 8)?;
                self.step("delta6", first, &[BLACK], &[vec![b[0]]], &a[..1], size, 8)?;
                self.step("delta7", first, &[BLACK], &[vec![a[0]]], &b[..1], size, 8)?;
                self.step("delta8", first, &[BLACK], &[vec![b[0]]], &a[..1], size, 8)?;
                self.step("delta9", first, &[BLACK, EDGE], &[vec![a[0], below[1]]], &out[1..], size, 8)?;
            }
            let finest = &flows[6];
            let detail = finest.detail.map(|(_, _, out)| out).ok_or("no detail")?;
            let last = [finest.out, detail[0], detail[1]];
            let turns = [[IN[1], IN[0]], [IN[0], IN[1]]].map(|pictures| [&pictures[..], &last[..]].concat());
            self.step("generate", rest, &[BLACK, EDGE], &turns, &[2 + picture], size, 16)?;
        }
        Ok(())
    }

    /// records the graph for the next picture, which the caller has put into input `frame % 2`.
    pub(super) fn record(&mut self, commands: vk::CommandBuffer) {
        let device = &self.device;
        let write = vk::AccessFlags::SHADER_WRITE;
        // SAFETY: the buffer is recording, everything recorded lives until the caller's wait for the
        // device in its drop, and each step waits for what the ones before it wrote
        unsafe {
            if self.frame == 0 {
                // the history starts black, not as whatever the memory held
                let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
                let (all, transfer, compute) = (vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::COMPUTE_SHADER);
                let barriers: Vec<_> = self
                    .images
                    .iter()
                    .map(|own| {
                        vk::ImageMemoryBarrier::default()
                            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .image(own.image)
                            .subresource_range(range)
                    })
                    .collect();
                device.cmd_pipeline_barrier(commands, all, transfer, vk::DependencyFlags::empty(), &[], &[], &barriers);
                for own in &self.images {
                    device.cmd_clear_color_image(commands, own.image, vk::ImageLayout::GENERAL, &vk::ClearColorValue::default(), &[range]);
                }
                let cleared = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::SHADER_READ | write);
                device.cmd_pipeline_barrier(commands, transfer, compute, vk::DependencyFlags::empty(), &[cleared], &[], &[]);
            }
            let compute = vk::PipelineStageFlags::COMPUTE_SHADER;
            let between = [vk::MemoryBarrier::default().src_access_mask(write).dst_access_mask(vk::AccessFlags::SHADER_READ | write)];
            for step in &self.steps {
                let made = &self.pipelines[step.shader];
                let set = step.sets[(self.frame % step.sets.len() as u64) as usize];
                device.cmd_pipeline_barrier(commands, compute, compute, vk::DependencyFlags::empty(), &between, &[], &[]);
                device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::COMPUTE, made.pipeline);
                device.cmd_bind_descriptor_sets(commands, vk::PipelineBindPoint::COMPUTE, made.layout, 0, &[set], &[]);
                device.cmd_dispatch(commands, step.groups[0], step.groups[1], 1);
            }
        }
        self.frame += 1;
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        // SAFETY: the owner waited for the device, and destroying a null handle does nothing
        unsafe {
            self.device.destroy_descriptor_pool(self.pool, None);
            self.device.destroy_buffer(self.constants, None);
            self.device.free_memory(self.constants_memory, None);
            for sampler in self.samplers.drain(..) {
                self.device.destroy_sampler(sampler, None);
            }
            for made in self.pipelines.drain(..) {
                self.device.destroy_pipeline(made.pipeline, None);
                self.device.destroy_pipeline_layout(made.layout, None);
                self.device.destroy_descriptor_set_layout(made.sets, None);
            }
            for own in self.images.drain(..) {
                own.destroy(&self.device);
            }
        }
    }
}

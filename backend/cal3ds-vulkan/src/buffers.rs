// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Ring buffers for streaming, and guest memory used as a buffer without a copy.

mod data_watch;
mod in_place;
mod ring;

pub use data_watch::GuestDataWatch;
pub use in_place::{InPlaceData, Mark, Settle};

use crate::Device;
use crate::device::find_memory_type;
use crate::scheduler::{Scheduler, Ticks, WaitForTick, fatal};
use ash::{ext, vk};
use cal3ds_api::PAddr;
use cal3ds_common::host::write_out_data_cache;
use cal3ds_common::logging::Experiment;
use cal3ds_mem::{GuestMemory, PageMark};
use ring::Ring;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOG: &str = "Render.Vulkan";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Upload,
    Download,
    Stream,
}
/// The GPU must be done with it before it is dropped.
pub struct StreamBuffer {
    device: Arc<Device>,
    handle: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
    /// Of the mapped memory, at least that of the buffer.
    memory_size: u64,
    kind: StreamKind,
    coherent: bool,
    ring: Ring,
}
// SAFETY: `mapped` belongs to this alone.
unsafe impl Send for StreamBuffer {}
unsafe impl Sync for StreamBuffer {}

impl StreamBuffer {
    /// Smaller than `size` if there is not that much memory: see [`Self::size`].
    pub fn new(device: &Arc<Device>, usage: vk::BufferUsageFlags, size: u64, kind: StreamKind) -> Self {
        let mut attempt = size;
        // What the memory is chosen for. A PC may have only 256 MiB that both the processor and the card see at once, for
        // all programs together: when that is full, memory of the processor does as well, only slower.
        let mut memory_for = kind;
        loop {
            match Self::try_new(device, usage, attempt, kind, memory_for) {
                Ok(buffer) => return buffer,
                Err(Failure::Shrink(to)) => attempt = to,
                Err(Failure::Vulkan(_)) if memory_for == StreamKind::Stream => memory_for = StreamKind::Upload,
                Err(Failure::Vulkan(_)) if attempt / 2 >= (8 << 10) => attempt /= 2,
                Err(Failure::Vulkan(error)) => {
                    log::error!(target: LOG, "Failed to allocate {kind:?} buffer of preferred size {} KiB", size >> 10);
                    fatal("No stream buffer", error);
                }
            }
        }
    }
    fn try_new(
        device: &Arc<Device>,
        usage: vk::BufferUsageFlags,
        size: u64,
        kind: StreamKind,
        memory_for: StreamKind,
    ) -> Result<Self, Failure> {
        let raw = &device.raw;
        let info = vk::BufferCreateInfo::default().size(size).usage(usage);
        // SAFETY: what is made is given back on each way out. `Undo` has it until it is complete.
        unsafe {
            let mut made = Undo { device, buffer: raw.create_buffer(&info, None)?, memory: vk::DeviceMemory::null() };
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
            let of_buffer = vk::BufferMemoryRequirementsInfo2::default().buffer(made.buffer);
            raw.get_buffer_memory_requirements2(&of_buffer, &mut requirements);
            let needs = requirements.memory_requirements;

            let Some(index) = memory_type(&device.memory, needs.memory_type_bits, memory_for) else {
                fatal("No kind of memory for a stream buffer", vk::Result::ERROR_FEATURE_NOT_PRESENT);
            };
            let memory_type = device.memory.memory_types[index as usize];
            // Half of the heap at most, so as not to run out of memory. DXVK does the same.
            let most = device.memory.memory_heaps[memory_type.heap_index as usize].size / 2;
            if size > most {
                return Err(Failure::Shrink(most));
            }
            let mut alone = vk::MemoryDedicatedAllocateInfo::default().buffer(made.buffer);
            let mut info = vk::MemoryAllocateInfo::default().allocation_size(needs.size).memory_type_index(index);
            if dedicated.prefers_dedicated_allocation != vk::FALSE {
                info = info.push_next(&mut alone);
            }
            made.memory = raw.allocate_memory(&info, None)?;
            raw.bind_buffer_memory(made.buffer, made.memory, 0)?;
            let mapped = raw.map_memory(made.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;

            let flags = memory_type.property_flags;
            let what = format!("{kind:?} buffer with size {} KiB (flags {flags:?})", size >> 10);
            log::info!(target: LOG, "Created {what}");
            device.set_name(made.buffer, &format!("StreamBuffer: {what}"));
            device.set_name(made.memory, &format!("StreamBufferMemory: {what}"));
            let (handle, memory) = (made.buffer, made.memory);
            std::mem::forget(made);
            Ok(Self {
                device: device.clone(),
                handle,
                memory,
                mapped: NonNull::new(mapped.cast()).expect("mapped memory"),
                memory_size: needs.size,
                kind,
                coherent: flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT),
                ring: Ring::new(size),
            })
        }
    }
    pub fn handle(&self) -> vk::Buffer {
        self.handle
    }
    /// The most that can be mapped at a time.
    pub fn size(&self) -> u64 {
        self.ring.size
    }
    /// Offset, and whether the buffer began again at 0 so that bound offsets are stale. Waits for the
    /// GPU if it still reads there. Write through `data`, then `commit` what was used.
    ///
    /// Waiting may submit first, which ends the open render pass: pass the `Gfx`, and the scheduler alone only where no
    /// pass can be open.
    pub fn map(&mut self, scheduler: &mut impl WaitForTick, size: u32, alignment: u64) -> (u32, bool) {
        let size = self.whole_atoms(size);
        let (offset, again) = self.ring.map(size, alignment, |tick| scheduler.wait_for_tick(tick));
        (offset as u32, again)
    }
    /// So that the next stretch does not begin in an atom that the GPU already reads.
    fn whole_atoms(&self, size: u32) -> u64 {
        let atom = if self.coherent || self.kind != StreamKind::Stream { 1 } else { self.atom() };
        u64::from(size).next_multiple_of(atom)
    }
    fn atom(&self) -> u64 {
        self.device.features.non_coherent_atom.max(1)
    }
    pub fn data(&mut self, offset: u32, size: u32) -> &mut [u8] {
        assert!(u64::from(offset) + u64::from(size) <= self.memory_size, "{offset} + {size} is past the buffer");
        // SAFETY: inside the mapping, which lives as long as this. The GPU is done with what `map` returned.
        unsafe { std::slice::from_raw_parts_mut(self.mapped.as_ptr().add(offset as usize), size as usize) }
    }
    pub fn commit(&mut self, scheduler: &Scheduler, size: u32) {
        self.commit_in(scheduler.ticks().current(), size);
    }
    fn commit_in(&mut self, tick: u64, size: u32) {
        let (offset, size) = (self.ring.offset, self.whole_atoms(size));
        self.ring.commit(size, tick);
        // A download's range is invalidated when it is read, after the GPU wrote it.
        if self.kind != StreamKind::Download
            && let Some(range) = self.range(offset, size)
        {
            // SAFETY: a range of whole atoms in mapped memory.
            let flushed = unsafe { self.device.raw.flush_mapped_memory_ranges(&[range]) };
            flushed.unwrap_or_else(|error| fatal("Written memory cannot be flushed", error));
        }
    }
    /// Before the CPU reads a download, once the GPU is done with it.
    pub fn invalidate(&mut self, offset: u32, size: u32) {
        if self.kind == StreamKind::Download
            && let Some(range) = self.range(offset.into(), size.into())
        {
            // SAFETY: as in `commit_in`. The CPU writes nothing to a download.
            let invalidated = unsafe { self.device.raw.invalidate_mapped_memory_ranges(&[range]) };
            invalidated.unwrap_or_else(|error| fatal("Memory of the GPU cannot be read", error));
        }
    }
    /// `None` if there is nothing to do for it.
    fn range(&self, offset: u64, size: u64) -> Option<vk::MappedMemoryRange<'static>> {
        let (offset, size) = whole_atoms_of(offset, size, self.atom(), self.memory_size)?;
        let range = vk::MappedMemoryRange::default().memory(self.memory).offset(offset).size(size);
        (!self.coherent).then_some(range)
    }
}
impl Drop for StreamBuffer {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU. Freeing the memory also ends the mapping.
        unsafe {
            self.device.raw.destroy_buffer(self.handle, None);
            self.device.raw.free_memory(self.memory, None);
        }
    }
}

enum Failure {
    /// The heap is too small for this size.
    Shrink(u64),
    Vulkan(vk::Result),
}
impl From<vk::Result> for Failure {
    fn from(error: vk::Result) -> Self {
        Self::Vulkan(error)
    }
}
/// Destroys what was made if the rest fails.
struct Undo<'a> {
    device: &'a Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
}
impl Drop for Undo<'_> {
    fn drop(&mut self) {
        // SAFETY: nobody else has seen them. Null handles are ignored.
        unsafe {
            self.device.raw.destroy_buffer(self.buffer, None);
            self.device.raw.free_memory(self.memory, None);
        }
    }
}

/// Offset and size of the atoms that a range touches. The last one may reach past the buffer into the rest of its memory.
fn whole_atoms_of(offset: u64, size: u64, atom: u64, memory_size: u64) -> Option<(u64, u64)> {
    if size == 0 || offset >= memory_size {
        return None;
    }
    let first = offset / atom * atom;
    let end = (offset + size).next_multiple_of(atom).min(memory_size);
    // The size of the memory itself need not be a multiple.
    Some((first, if end == memory_size { vk::WHOLE_SIZE } else { end - first }))
}

/// The preferred kind of memory among `bits`.
fn memory_type(memory: &vk::PhysicalDeviceMemoryProperties, bits: u32, kind: StreamKind) -> Option<u32> {
    use vk::MemoryPropertyFlags as Kind;
    let (mut wanted, give_up): (_, &[Kind]) = match kind {
        StreamKind::Upload => (Kind::HOST_VISIBLE | Kind::HOST_COHERENT, &[Kind::HOST_COHERENT]),
        // What the processor reads back goes before coherence: uncached memory reads it a word at a time (the Adreno
        // 610 has cached memory only non-coherent, and a download buffer there was uncached), while non-coherent memory
        // only needs the range invalidated once the GPU has written it.
        StreamKind::Download => {
            (Kind::HOST_VISIBLE | Kind::HOST_COHERENT | Kind::HOST_CACHED, &[Kind::HOST_COHERENT, Kind::HOST_CACHED])
        }
        StreamKind::Stream => {
            (Kind::DEVICE_LOCAL | Kind::HOST_VISIBLE | Kind::HOST_COHERENT, &[Kind::DEVICE_LOCAL, Kind::HOST_COHERENT])
        }
    };
    let find = |wanted| find_memory_type(memory, wanted, bits, Kind::PROTECTED);
    find(wanted).or_else(|| {
        give_up.iter().find_map(|&less| {
            wanted &= !less;
            find(wanted)
        })
    })
}

/// The host pool of guest memory as a buffer (`VK_EXT_external_memory_host`). The console has one memory for its
/// processor and its GPU. This gives the host the same: the driver takes the pages that guest memory is kept in as memory
/// of its own, and what the game wrote there the GPU reads there, with no copy in between.
///
/// What the game writes anew before the GPU gets to a command, the GPU sees as it is then: [`InPlaceWatch`] says what may
/// be read this way.
///
/// It has to go before the guest memory does, and the GPU must be done with it then.
pub struct GuestBuffer {
    device: Arc<Device>,
    handle: vk::Buffer,
    memory: vk::DeviceMemory,
    coherent: bool,
    /// Address, size and offset in the buffer.
    regions: Vec<(u32, u32, u32)>,
}
impl GuestBuffer {
    /// Vertex and index data for now. The transfer and storage uses are for what is to follow: textures decoded from it
    /// and results written back into it by the GPU.
    const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
        vk::BufferUsageFlags::VERTEX_BUFFER.as_raw()
            | vk::BufferUsageFlags::INDEX_BUFFER.as_raw()
            | vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
            | vk::BufferUsageFlags::TRANSFER_DST.as_raw()
            | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw(),
    );

    /// `None` if the driver cannot import it; vertices are copied then.
    ///
    /// `GuestMemory::close_backing_descriptor` has to come first: the Adreno driver takes no memory whose file is open.
    pub fn new(device: &Arc<Device>, memory: &GuestMemory) -> Option<Self> {
        let start = Instant::now();
        let mut buffer = match Self::import(device, memory.host_pool()) {
            Ok(buffer) => buffer,
            Err(why) => {
                log::warn!(target: LOG, "The emulated memory is not a buffer of the host GPU: {why}");
                return None;
            }
        };
        let base = memory.host_pool().0.as_ptr() as usize;
        let place = |(addr, slice): (PAddr, cal3ds_mem::GuestSlice<'_>)| {
            (addr.0, slice.len() as u32, (slice.as_ptr() as usize - base) as u32)
        };
        buffer.regions = memory.regions().into_iter().map(place).collect();
        log::info!(
            target: LOG,
            "The emulated memory, {} MiB, is a buffer of the host GPU as well (taken in {:.1} ms){}",
            memory.host_pool().1 >> 20,
            start.elapsed().as_secs_f64() * 1000.0,
            if buffer.coherent {
                ""
            } else {
                "; the GPU does not see through the processor's cache here, which is written out for each page before it \
                 is read in place"
            }
        );
        Some(buffer)
    }
    /// Without the regions. The error says why not.
    fn import(device: &Arc<Device>, (base, size): (NonNull<u8>, usize)) -> Result<Self, String> {
        use vk::MemoryPropertyFlags as Kind;
        const FROM: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::HOST_ALLOCATION_EXT;
        if !device.features.external_memory_host {
            return Err("the device takes no memory by its address".into());
        }
        let piece = device.features.host_pointer_alignment;
        if piece == 0 || !(base.as_ptr() as u64).is_multiple_of(piece) || !(size as u64).is_multiple_of(piece) {
            return Err(format!(
                "the device takes memory in pieces of {piece} bytes, which it does not start or end on"
            ));
        }
        let raw = &device.raw;
        let refused = |error: vk::Result| format!("the device refused it ({error})");

        let mut properties = vk::MemoryHostPointerPropertiesEXT::default();
        let api = ext::external_memory_host::Device::new(&device.instance, raw);
        // SAFETY: the range is mapped, and starts and ends where the device wants it to.
        let asked = unsafe {
            (api.fp().get_memory_host_pointer_properties_ext)(raw.handle(), FROM, base.as_ptr().cast(), &mut properties)
        };
        asked.result().map_err(refused)?;
        let find = |wanted| find_memory_type(&device.memory, wanted, properties.memory_type_bits, Kind::PROTECTED);
        // A device whose view of the memory is not kept coherent with the processor's cache names a kind of memory that is
        // cached and not coherent. It is taken all the same: whoever lets the GPU read a page writes the cache out first.
        let coherent = find(Kind::HOST_VISIBLE | Kind::HOST_COHERENT);
        let index = coherent
            .or_else(|| find(Kind::HOST_VISIBLE | Kind::HOST_CACHED))
            .ok_or("the device has no memory type for it")?;

        // SAFETY: the caller keeps the memory mapped for as long as this lives.
        let take = |pointer: *mut u8, size: u64| unsafe {
            let mut from = vk::ImportMemoryHostPointerInfoEXT::default().handle_type(FROM).host_pointer(pointer.cast());
            let info = vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(index);
            raw.allocate_memory(&info.push_next(&mut from), None)
        };
        // SAFETY: as above. What is made is destroyed if the rest fails.
        let result = unsafe {
            let mut made = Undo { device, buffer: vk::Buffer::null(), memory: vk::DeviceMemory::null() };
            let mut make = || {
                made.memory = take(base.as_ptr(), size as u64)?;
                let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(FROM);
                let info = vk::BufferCreateInfo::default().size(size as u64).usage(Self::USAGE);
                made.buffer = raw.create_buffer(&info.push_next(&mut external), None)?;
                raw.bind_buffer_memory(made.buffer, made.memory, 0)
            };
            make().map(|()| {
                let handles = (made.buffer, made.memory);
                std::mem::forget(made);
                handles
            })
        };
        let (handle, memory) = result.map_err(|error| {
            // What it objects to: the size, or the kind of memory.
            const PROBE: usize = 1 << 20;
            let mut own = vec![0_u8; PROBE + piece as usize];
            let own = &mut own[..];
            let aligned = own.as_mut_ptr().wrapping_add(own.as_ptr().align_offset(piece as usize));
            let takes = |pointer: *mut u8| {
                // SAFETY: made just now.
                take(pointer, PROBE as u64).map(|memory| unsafe { raw.free_memory(memory, None) }).is_ok()
            };
            log::warn!(
                target: LOG,
                "Of the emulated memory the device takes the first MiB: {}; a MiB of the emulator's own memory: {}",
                size >= PROBE && takes(base.as_ptr()),
                takes(aligned)
            );
            refused(error)
        })?;
        device.set_name(handle, "GuestMemory");
        Ok(Self { device: device.clone(), handle, memory, coherent: coherent.is_some(), regions: Vec::new() })
    }
    pub fn handle(&self) -> vk::Buffer {
        self.handle
    }
    /// Where the range is in the buffer, if it is all in one of the console's memories.
    pub fn offset(&self, addr: PAddr, len: u32) -> Option<u32> {
        self.regions.iter().find_map(|&(start, size, offset)| {
            let into = addr.0.checked_sub(start)?;
            (into < size && len <= size - into).then_some(offset + into)
        })
    }
    /// Whether the GPU sees what the processor has written as soon as it is written. Where it does not (a system on a
    /// chip whose memory bus does not keep the two coherent, an Adreno 610's), it sees what is in memory itself: what the
    /// processor's cache still holds of a page has to be written out before the GPU reads the page. [`InPlaceWatch`] does.
    pub fn is_coherent(&self) -> bool {
        self.coherent
    }
}
impl Drop for GuestBuffer {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU.
        unsafe {
            self.device.raw.destroy_buffer(self.handle, None);
            self.device.raw.free_memory(self.memory, None);
        }
    }
}

/// Finds data that the game changes while the GPU still reads it in place (`vk_in_place_policy`).
///
/// It has to hear of what the emulation does with the memory: [`Self::on_write`] before each write that is announced to
/// the rasterizer, also of what the surface cache writes back, and [`Self::on_read`] at each such read.
pub struct InPlaceWatch {
    ticks: Arc<Ticks>,
    /// `None` until there is memory that can be watched.
    data: Option<InPlaceData>,
}
impl InPlaceWatch {
    /// Until [`Self::bind`], nothing may be read in place: nobody would tell of writes.
    pub fn new(ticks: Arc<Ticks>) -> Self {
        Self { ticks, data: None }
    }
    /// Watches pages of `memory`, which `buffer` was made from.
    pub fn bind(&mut self, memory: &Arc<GuestMemory>, buffer: &GuestBuffer) {
        let (marked, settled, coherent) = (memory.clone(), memory.clone(), buffer.coherent);
        let mark = move |addr, len, on| marked.mark(addr, len, PageMark::Watched, on);
        let settle = move |addr, len| {
            // A page is read in place from now on. Where the GPU does not see through the processor's cache, what the
            // cache holds of the page goes to memory first.
            if !coherent && let Some(page) = settled.phys(addr, len) {
                // SAFETY: a page of guest memory, which is mapped.
                unsafe { write_out_data_cache(page.as_ptr(), page.len()) };
            }
        };
        let log = Experiment::MeasureVertexData.on();
        self.data = Some(InPlaceData::new(Box::new(mark), Box::new(settle), log));
    }
    /// Whether this draw may read the range in place.
    pub fn may_use(&mut self, addr: PAddr, data: &[u8], tick: u64) -> bool {
        self.may_use_range(addr, data.len() as u32, tick)
    }
    /// The same for who has only the address.
    pub fn may_use_range(&mut self, addr: PAddr, len: u32, tick: u64) -> bool {
        !Experiment::CopiedVertexData.on() && self.data.as_mut().is_some_and(|data| data.may_use(addr, len, tick))
    }
    /// Before the emulation writes the range. If there is a tick, wait for it first (`Gfx::wait`) and tell `note_wait`: a
    /// draw that the GPU is not through with reads what is about to be written, where it is.
    #[must_use]
    pub fn on_write(&mut self, addr: PAddr, len: u32) -> Option<u64> {
        let tick = self.data.as_mut()?.on_write(addr, len, self.ticks.known());
        (tick != 0).then_some(tick)
    }
    /// The emulation reads the range the long way.
    pub fn on_read(&mut self, addr: PAddr, len: u32) {
        if let Some(data) = &mut self.data {
            data.on_read(addr, len);
        }
    }
    /// A write waited this long for the GPU.
    pub fn note_wait(&mut self, time: Duration) {
        if let Some(data) = &mut self.data {
            data.note_wait(time);
        }
    }
    pub fn end_frame(&mut self) {
        if let Some(data) = &mut self.data {
            data.end_frame();
        }
    }
    /// Gives up every page and starts over, when the caches are dropped.
    pub fn reset(&mut self) {
        if let Some(data) = &mut self.data {
            data.reset();
        }
    }
    /// See [`InPlaceData::generation`].
    pub fn generation(&self) -> u64 {
        self.data.as_ref().map_or(0, InPlaceData::generation)
    }
}

#[cfg(test)]
mod tests;

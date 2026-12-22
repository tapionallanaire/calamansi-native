// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: who has the newest of each byte, how it gets to guest memory, and what the CPU is told.

use super::*;
use crate::codec;
use crate::policies::ReadTiming;
use crate::runtime::Staging;
use crate::surface::{BufferTextureCopy, Regions, length, overlap};
use cal3ds_api::regions::{PAGE_BITS, PAGE_SIZE};
use cal3ds_common::hitch_tracker::{Category, HitchScope, ScopeMode, hitch_scope};
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count, trace_with};
use cal3ds_mem::PageMark;
use cal3ds_pica::frame_state;

/// Pages that are cached but may be read without a word, by page number: nothing on them is newer than guest memory.
/// Most of what a game reads on cached pages only shares the page with a texture (measured: all of 37,000 reads a frame).
#[derive(Default)]
pub(super) struct ReadablePages {
    words: Vec<u64>,
    count: u32,
}
impl ReadablePages {
    pub fn has(&self, page: u32) -> bool {
        self.words.get(page as usize / 64).is_some_and(|word| word >> (page % 64) & 1 != 0)
    }
    pub fn insert(&mut self, page: u32) {
        let word = page as usize / 64;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1 << (page % 64);
        self.count += 1;
    }
    /// Takes all of them out and hands out which they were.
    pub fn remove(&mut self, pages: std::ops::RangeInclusive<u32>, mut removed: impl FnMut(u32)) {
        if self.count == 0 {
            return;
        }
        let (mut page, last) = (u64::from(*pages.start()), u64::from(*pages.end()));
        while page <= last {
            let Some(word) = self.words.get_mut(page as usize / 64) else { return };
            // Nothing in what is left of these 64 pages?
            let rest = *word >> (page % 64);
            if rest == 0 {
                page = (page / 64 + 1) * 64;
                continue;
            }
            page += u64::from(rest.trailing_zeros());
            if page > last {
                return;
            }
            *word &= !(1 << (page % 64));
            self.count -= 1;
            removed(page as u32);
            page += 1;
        }
    }
}

/// A readback of a small surface that is on its way.
#[derive(Default)]
pub(super) struct LateState {
    pending: Option<LateDownload>,
    /// What was copied last, and what it held then.
    copied: Option<(SlotId, u64)>,
}
struct LateDownload {
    tick: u64,
    staging: Staging,
    params: SurfaceParams,
    convert: bool,
}

/// Accounts a stall. Not in tests, which do without the tracker.
pub(super) fn stalled(category: Category, mode: ScopeMode) -> Option<HitchScope> {
    (!cfg!(test)).then(|| hitch_scope(category, mode))
}

fn pages_of(addr: PAddr, size: u32) -> std::ops::RangeInclusive<u32> {
    let last = (u64::from(addr.0) + u64::from(size) - 1) >> PAGE_BITS;
    addr.0 >> PAGE_BITS..=last.min((u32::MAX >> PAGE_BITS).into()) as u32
}
fn is_drawn_to(kind: SurfaceType) -> bool {
    matches!(kind, SurfaceType::Colour | SurfaceType::Depth | SurfaceType::DepthStencil)
}

impl<R: Runtime> RasterizerCache<R> {
    /// Guest memory as the GPU reads it, zeros past its end: a texture can go past the end of VRAM. `None` where there is
    /// no memory.
    pub(super) fn read_guest(
        &self,
        range: &Interval,
        read: impl Fn(&GuestMemory, PAddr, u32) -> Option<cal3ds_mem::GuestSlice<'_>>,
    ) -> Option<Vec<u8>> {
        let size = length(range);
        let there = size.min(self.memory.phys_len_from(range.start));
        if there == 0 {
            return None;
        }
        let mut bytes = vec![0; size as usize];
        read(&self.memory, range.start, there)?.copy_to(0, &mut bytes[..there as usize]);
        Some(bytes)
    }
    /// As much of it as there is memory for.
    fn write_guest(&self, addr: PAddr, bytes: &[u8]) {
        let there = bytes.len().min(self.memory.phys_len_from(addr) as usize);
        self.memory.write_phys_from_gpu(addr, &bytes[..there]);
    }

    /// Writes back what the range has newer. With `only` only what that surface has.
    pub(super) fn write_back_of(&mut self, runtime: &mut R, addr: PAddr, size: u32, only: SlotId) {
        if size == 0 {
            return;
        }
        let range = addr..PAddr(addr.0.saturating_add(size));
        let newer: Vec<_> =
            self.dirty.overlapping(&range).filter(|&(_, owner)| !only.is_some() || owner == only).collect();
        for (region, owner) in newer {
            // A small size most likely comes from the CPU, which will go on: all of the region goes back, not thousands of
            // small pieces every frame. Anything above 8 bytes comes from a service.
            let part = if size <= 8 { region } else { overlap(&region, &range) };
            debug_assert!(self.base(owner).is_valid(&part), "the owner of a region has invalid parts there");

            runtime.begin_scope("RasterizerCache::write_back");
            if let Some(callback) = &mut self.on_guest_write {
                callback(part.start, length(&part));
            }
            let params = self.params(owner);
            if params.kind == SurfaceType::Fill {
                self.download_fill(owner, &part);
            } else {
                for level in params.level_of(part.start)..=params.level_of(part.end) {
                    let part = overlap(&part, &self.params(owner).level_interval(level));
                    if !part.is_empty() {
                        self.download(runtime, owner, &part);
                    }
                }
            }
            runtime.end_scope();
            self.dirty.remove(part);
        }
    }

    /// Waits for the GPU and puts pixels back to guest memory.
    fn download(&mut self, runtime: &mut R, id: SlotId, range: &Interval) {
        let _trace = trace("Surface::Download");
        let _stall = stalled(Category::GpuReadback, ScopeMode::Absorb);
        trace_count(Counter::SurfaceDownloads, 1);

        let params = self.params(id).clone();
        debug_assert!(range.start >= params.addr && range.end <= params.end);
        let part = params.from_interval(range.clone());

        // A target drawn at half the scale has, below 2x, fewer host pixels than the game's image has: read back, every
        // second column or row of it would come twice. A game that reads its target is not only shrinking it for display,
        // and has it at the full scale from the next frame on. From 2x up the halved image still has every pixel.
        if (params.scale.half_x || params.scale.half_y) && params.scale.scale < ResolutionScale::whole(2) {
            self.note_full_size_use(&params);
        }

        let text = || {
            format!(
                "{} {}x{} scale {} type {} @{:08X}",
                part.format.name(),
                part.width,
                part.height,
                params.scale.scale,
                part.kind as u32,
                part.addr.0
            )
        };
        let _what = trace_with(|| format!("download {}", text()));
        frame_state::line(|| {
            format!(
                "cache DOWNLOAD (waits for GPU) {} tiled {} stride {} levels {} (surface {}x{} @{:08X})",
                text(),
                params.is_tiled,
                params.stride,
                params.levels,
                params.width,
                params.height,
                params.addr.0
            )
        });

        let (staging, copy) = self.staging_for(runtime, id, &part, false);
        let surface = &mut self.surfaces[id];
        runtime.download(surface, &copy, staging, true);
        runtime.invalidate_staging(staging);
        let convert = runtime.needs_conversion(surface);

        // What the encoder leaves out stays as it is.
        let Some(mut bytes) = self.read_guest(range, GuestMemory::phys) else { return };
        codec::encode(&part, range.clone(), runtime.staging(staging), &mut bytes, convert);
        self.write_guest(range.start, &bytes);
    }
    fn download_fill(&self, id: SlotId, range: &Interval) {
        let base = self.base(id);
        let Some((pattern, size)) = base.fill else { return };
        let first = range.start.0 - base.params.addr.0;
        let there = length(range).min(self.memory.phys_len_from(range.start));
        let bytes: Vec<u8> = (first..first + there).map(|at| pattern[(at % size) as usize]).collect();
        self.write_guest(range.start, &bytes);
    }
    /// Host memory for the pixels of `part`, and where they are in it and in the surface.
    pub(super) fn staging_for(
        &self,
        runtime: &mut R,
        id: SlotId,
        part: &SurfaceParams,
        upload: bool,
    ) -> (Staging, BufferTextureCopy) {
        let surface = &self.surfaces[id];
        let pixels = part.width * part.height;
        // An ETC1 texture that keeps its blocks takes half a byte a pixel.
        let size = match surface.base().keeps_etc_blocks {
            true if upload => pixels / 2,
            _ => pixels * surface.internal_bytes_per_pixel(),
        };
        let staging = runtime.find_staging(size, upload);
        let params = self.params(id);
        let copy = BufferTextureCopy {
            buffer_offset: staging.offset as u32,
            buffer_size: staging.size,
            rect: params.sub_rect(part),
            level: params.level_of(part.addr),
        };
        (staging, copy)
    }

    pub(super) fn invalidate_range(&mut self, runtime: &mut R, addr: PAddr, size: u32, owner: SlotId) {
        if size == 0 {
            return;
        }
        let range = addr..PAddr(addr.0.saturating_add(size));
        let by_cpu = !owner.is_some();
        if !by_cpu {
            self.assert_can_own(owner, &range);
            if self.base(owner).is_valid(&range) {
                // A draw into what the draw before drew into.
                self.surfaces[owner].base_mut().modification_tick += 1;
            } else {
                self.mark_valid(owner, range.clone());
            }
        }

        let mut gone = Vec::new();
        for id in self.surfaces_in(addr, size) {
            if id == owner {
                continue;
            }
            let whole = self.params(id).interval();
            if by_cpu && size <= 8 {
                // The CPU will go on. Without the surface the pages are likely not cached any more.
                self.write_back_of(runtime, whole.start, length(&whole), id);
                gone.push(id);
                continue;
            }
            let part = overlap(&whole, &range);
            if self.base(id).invalid.covers(&part) {
                // As it was, and not gone, so not invalid throughout.
                continue;
            }
            self.mark_invalid(id, part);
            if self.base(id).is_fully_invalid() {
                gone.push(id);
            }
        }

        if by_cpu {
            self.dirty.remove(range);
            // What a fill or a list left is no longer known to be there.
            self.memory.guard.note_cpu_written(addr, size);
        } else {
            self.drop_readable(addr, size);
            self.memory.note_gpu_written(addr, size);
            self.dirty.set(range, owner);
        }
        for id in gone {
            self.unregister(runtime, id);
        }
    }
    /// The same for rows of `row_size` bytes that start every `row_stride` bytes. What lies between them keeps its owner
    /// and stays as valid as it is.
    ///
    /// A copy like this comes every frame, to the same rows. All rows go into each set at once, and not each on its own
    /// with a search and a split, which for the 416 rows of Luigi's Mansion 2 was a tenth of the decoder thread's time.
    pub(super) fn invalidate_rows(
        &mut self,
        runtime: &mut R,
        addr: PAddr,
        (row_size, row_stride, rows): (u32, u32, u32),
        owner: SlotId,
    ) {
        if row_size == 0 || rows == 0 {
            return;
        }
        let size = (rows - 1) * row_stride + row_size;
        let span = addr..addr.offset(size);
        self.assert_can_own(owner, &span);
        self.drop_readable(addr, size);
        self.memory.note_gpu_written(addr, size);

        let written = Regions::of_rows(addr, row_size, row_stride, rows);
        self.dirty.set_all(&written, owner);
        let base = self.surfaces[owner].base_mut();
        if base.invalid.remove_all(&written) {
            // What was valid before was given before.
            base.given.insert_all(&written);
            self.validity_epoch += 1;
        }
        // What the rows hold is new in any case.
        base.modification_tick += 1;
        frame_state::line(|| format!("  texcopy rows: the newest of {rows} rows is this surface's"));

        let mut gone = Vec::new();
        for id in self.surfaces_in(addr, size) {
            if id == owner {
                continue;
            }
            let base = self.surfaces[id].base_mut();
            if !base.invalid.insert_all(&written.clipped(&base.params.interval())) {
                continue;
            }
            self.validity_epoch += 1;
            base.modification_tick += 1;
            if base.is_fully_invalid() {
                gone.push(id);
            }
        }
        for id in gone {
            self.unregister(runtime, id);
        }
    }
    fn assert_can_own(&self, owner: SlotId, range: &Interval) {
        let params = self.params(owner);
        debug_assert!(params.kind != SurfaceType::Texture, "nothing is drawn into a texture");
        debug_assert!(range.start >= params.addr && range.end <= params.end, "{range:x?} is not all in the surface");
        debug_assert!(params.width == params.stride);
    }

    /// Forgets who has what. For when all surfaces are gone.
    pub(super) fn forget_memory(&mut self) {
        for (pages, _) in self.cached_pages.iter() {
            self.memory.mark(
                PAddr(pages.start << PAGE_BITS),
                (pages.end - pages.start) << PAGE_BITS,
                PageMark::Cached,
                false,
            );
        }
        self.memory.guard.clear_surface_cells();
        self.readable = ReadablePages::default();
        self.cached_pages.clear();
        self.dirty.clear();
    }

    /// The game reads the range: pages of it with nothing newer on them may be read without a word from now on.
    pub(super) fn make_readable(&mut self, addr: PAddr, size: u32) {
        if size == 0 {
            return;
        }
        for page in pages_of(addr, size) {
            if self.readable.has(page) || !self.cached_pages.covers(&(page..page + 1)) {
                continue;
            }
            let start = PAddr(page << PAGE_BITS);
            if self.holds_newer(start, PAGE_SIZE) {
                // Reads of what merely shares the page with the surface need not come here again.
                self.memory.guard.note_holds_newer(start, PAGE_SIZE, true);
                continue;
            }
            self.readable.insert(page);
            self.memory.mark(start, PAGE_SIZE, PageMark::Readable, true);
        }
    }
    /// A surface is about to have something newer there.
    fn drop_readable(&mut self, addr: PAddr, size: u32) {
        let memory = &self.memory;
        self.readable.remove(pages_of(addr, size), |page| {
            memory.mark(PAddr(page << PAGE_BITS), PAGE_SIZE, PageMark::Readable, false)
        });
    }
    /// A surface comes to these pages, or goes.
    pub(super) fn count_cached_pages(&mut self, addr: PAddr, size: u32, delta: i32) {
        if size == 0 {
            return;
        }
        let pages = pages_of(addr, size);
        let pages = *pages.start()..*pages.end() + 1;
        // The first surface to come, or the last to go?
        let mut changed = Vec::new();
        if delta > 0 {
            self.cached_pages.add(pages.clone(), delta);
        }
        for (piece, count) in self.cached_pages.overlapping(&pages) {
            if count == delta.abs() {
                changed.push(overlap(&piece, &pages));
            }
        }
        if delta < 0 {
            self.cached_pages.add(pages, delta);
        }
        for pages in changed {
            if delta < 0 {
                // The memory system drops its own mark with the other.
                self.readable.remove(pages.start..=pages.end - 1, |_| ());
            }
            let size = (pages.end - pages.start) << PAGE_BITS;
            self.memory.mark(PAddr(pages.start << PAGE_BITS), size, PageMark::Cached, delta > 0);
        }
    }

    /// The game is about to read the range, which may mean a wait for the GPU. A small target that is read back frame
    /// after frame (the screen shrunk to 8x8, to tell how bright it is) is given to it late from then on.
    pub(super) fn note_readback(&mut self, addr: PAddr, size: u32) {
        for (_, owner) in self.dirty.overlapping(&(addr..addr.offset(size))) {
            let params = &self.surfaces[owner].base().params;
            if !is_drawn_to(params.kind) || !LateReadback::is_eligible(params.width, params.height, params.levels) {
                continue;
            }
            match self.late.note_read(params.addr, params.size, self.frame) {
                ReadTiming::Waits => continue,
                ReadTiming::BecomesLate => log::info!(
                    target: "HW.GPU",
                    "The game reads a {}x{} image back every frame (at {:08X}): it gets it a frame late from here on, \
                     without the wait for the GPU",
                    params.width,
                    params.height,
                    params.addr.0
                ),
                ReadTiming::Late => (),
            }
            // This read still waits, and leaves memory as the surface is. The next ones do not.
            self.memory.guard.exempt_reads(params.addr, params.size);
        }
    }
    pub(super) fn do_late_readbacks(&mut self, runtime: &mut R) {
        let late: Vec<_> = self.late.late().collect();
        for (slot, addr, size) in late {
            if let Some(pending) = &self.late_states[slot].pending {
                if runtime.resource_free_tick() < pending.tick {
                    continue;
                }
                runtime.invalidate_staging(pending.staging);
                let mut bytes = vec![0; pending.params.size as usize];
                let pixels = runtime.staging(pending.staging);
                codec::encode(&pending.params, pending.params.interval(), pixels, &mut bytes, pending.convert);
                self.memory.guard.post_late_write(pending.params.addr, bytes);
                self.late_states[slot].pending = None;
            }

            // What the GPU has newer of it now, if anything.
            let whole = addr..addr.offset(size);
            let owner = self.dirty.overlapping(&whole).map(|(_, owner)| owner).find(|&owner| {
                let base = self.base(owner);
                (base.params.addr, base.params.size) == (addr, size)
                    && is_drawn_to(base.params.kind)
                    && base.is_valid(&whole)
            });
            let Some(owner) = owner else { continue };
            let held = Some((owner, self.base(owner).modification_tick));
            if self.late_states[slot].copied == held {
                continue;
            }
            if let Some(liveness) = &self.liveness {
                liveness.note_guest_read(addr, size);
            }
            let params = self.params(owner).from_interval(whole);
            let (staging, copy) = self.staging_for(runtime, owner, &params, false);
            let tick = runtime.resource_tick();
            let surface = &mut self.surfaces[owner];
            runtime.download(surface, &copy, staging, false);
            let convert = runtime.needs_conversion(surface);
            self.late_states[slot] =
                LateState { pending: Some(LateDownload { tick, staging, params, convert }), copied: held };
            // On its way to the GPU now, not with the next frame's work.
            runtime.finish();
        }
    }
}

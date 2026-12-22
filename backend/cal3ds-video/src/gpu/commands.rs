// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: GX commands carried out: lists, fills, transfers and swaps, on whichever thread has the core.

use super::borrow::{borrowed, lend};
use super::ranges::{copy_delay, copy_extent, pixel_bytes, rows_extent, translate, translate_or_null};
use super::report::ListRepeats;
use super::{GpuCore, RightEyeDisabler};
use crate::frame_output::EmulationTimes;
use crate::layout::{FramebufferLayout, is_top_screen_wide};
use crate::policies::RenderPacing;
use crate::renderer::FrameSource;
use cal3ds_api::gpu::{FramebufferInfo, GspInterrupt, GxCommand};
use cal3ds_api::result::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary};
use cal3ds_api::{KResult, PAddr, ResultCode, VAddr};
use cal3ds_common::hitch_tracker::{self, Category, ListWords, ScopeMode, hitch_scope};
use cal3ds_common::logging::trace_markers::{Counter, trace_count, trace_with};
use cal3ds_common::logging::{Experiment, trace, trace_counter};
use cal3ds_mem::GuestMemory;
use cal3ds_pica::core::ListContext;
use cal3ds_pica::facts::{DrawPixelCopy, FillFacts, FrameFacts, TransferFacts};
use cal3ds_pica::frame_state::{self, line};
use cal3ds_pica::list_handover::Taken;
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, id};
use cal3ds_pica::software::Blitter;
use parking_lot::Mutex;

/// 0xE0E02BF5
pub(super) const INVALID_GPU_BUFFER: ResultCode = ResultCode::new(
    ErrorDescription::InvalidAddress as u32,
    ErrorModule::GX,
    ErrorSummary::InvalidArgument,
    ErrorLevel::Usage,
);

/// The registers as the CPU sees them.
const LCD_REGISTERS: u32 = 0x1ED0_2000;
const GPU_REGISTERS: u32 = 0x1EF0_0000;
const FILL_TRIGGERS: [usize; 2] = [7, 11];
const TRANSFER_TRIGGER: usize = 0x306;
const LIST_TRIGGERS: [usize; 2] =
    [0x400 + id::COMMAND_BUFFER_TRIGGER[0] as usize, 0x400 + id::COMMAND_BUFFER_TRIGGER[1] as usize];

/// A command list as it was at hand-over, and the lists it jumps to.
#[derive(Default)]
pub(super) struct ListCopy {
    /// With what follows the list in memory, as far as its last command may read.
    pub bytes: Vec<u8>,
    /// How much of `bytes` is from memory.
    pub readable: usize,
    pub called: Taken,
}

/// What a command works with besides the core.
pub(super) struct Work<'a> {
    pub pace: &'a Mutex<RenderPacing>,
    /// The game was told at hand-over, and the pacing was done there.
    pub told_at_hand_over: bool,
    pub list: Option<&'a ListCopy>,
    /// What it raised, with the delays.
    pub raised: Vec<(GspInterrupt, u64)>,
}

/// Whether a range of memory lies in one of the buffers on display.
fn is_on_display(screens: &[FramebufferConfig; 2], start: PAddr, end: PAddr) -> bool {
    screens.iter().any(|screen| {
        let size = screen.stride().wrapping_mul(screen.height());
        let shown = if screen.active_fb() == 0 {
            [screen.address_left1(), screen.address_right1()]
        } else {
            [screen.address_left2(), screen.address_right2()]
        };
        shown.iter().any(|buffer| !buffer.is_null() && start < buffer.offset(size) && *buffer < end)
    })
}

impl GpuCore {
    pub(super) fn note_screen_changed(&mut self) {
        if let Some(state) = self.renderer.frame_state() {
            state.note_screen_changed();
        }
    }
    fn note_screens(&self) {
        self.liveness.note_screens(&self.pica.state.regs.screens);
    }

    /// `Err` is what the GSP module answers; what comes before the fault is done all the same. The copy of a
    /// [`GxCommand::Dma`] is not: see [`Gpu`](super::Gpu).
    pub(super) fn execute(&mut self, work: &mut Work<'_>, command: &GxCommand) -> KResult {
        match *command {
            GxCommand::CommandList { addr, len, .. } => {
                let list = translate_or_null(&self.memory, addr, len);
                let buffer = self.pica.state.regs.internal.pipeline.command_buffer_mut();
                buffer.set_physical_address(0, list);
                buffer.set_size(0, len);
                self.pica.state.regs.words_mut()[LIST_TRIGGERS[0]] = 1;
                if Experiment::MeasureCommandLists.on() {
                    self.measured.list(&self.memory, list, len);
                }
                self.submit_list(work, 0);
            }
            GxCommand::Fill(units) => {
                // If both are used the GSP module tells of PSC0 only, when both are done.
                let both = units.iter().all(|unit| !unit.start.is_null());
                let interrupts = if both {
                    [None, Some(GspInterrupt::Psc0)]
                } else {
                    [Some(GspInterrupt::Psc0), Some(GspInterrupt::Psc1)]
                };
                for (index, unit) in units.iter().enumerate().filter(|(_, unit)| !unit.start.is_null()) {
                    let len = unit.end.0.checked_sub(unit.start.0).filter(|&len| len != 0).ok_or(INVALID_GPU_BUFFER)?;
                    let start = translate(&self.memory, unit.start, len).ok_or(INVALID_GPU_BUFFER)?;
                    let config = &mut self.pica.state.regs.fill[index];
                    config.set_address_start(start.0 >> 3);
                    config.set_address_end(start.offset(len).0 >> 3);
                    config.set_value_32bit(unit.value);
                    config.set_control(unit.control.into());
                    self.fill(work, index, interrupts[index]);
                }
            }
            GxCommand::DisplayTransfer { src, dst, src_dim, dst_dim, flags } => {
                // Only the first byte is looked at.
                let [src, dst] = [src, dst].map(|addr| translate_or_null(&self.memory, addr, 1).0 >> 3);
                let config = &mut self.pica.state.regs.transfer;
                config.set_input_address(src);
                config.set_output_address(dst);
                config.set_input_size(src_dim);
                config.set_output_size(dst_dim);
                config.set_flags(flags);
                config.set_trigger(true);
                self.transfer(work);
            }
            GxCommand::TextureCopy { src, dst, len, src_gap, dst_gap, flags } => {
                let [src, dst] = [src, dst].map(|addr| translate_or_null(&self.memory, addr, len).0 >> 3);
                let config = &mut self.pica.state.regs.transfer;
                config.set_input_address(src);
                config.set_output_address(dst);
                config.texture_copy_mut().set_size(len);
                config.texture_copy_mut().set_input_size(src_gap);
                config.texture_copy_mut().set_output_size(dst_gap);
                config.set_flags(flags);
                config.set_trigger(true);
                self.transfer(work);
            }
            // The accesses of the CPU and the other commands see to what is cached.
            GxCommand::Dma { .. } | GxCommand::CacheFlush(_) => {}
        }
        Ok(())
    }

    fn submit_list(&mut self, work: &mut Work<'_>, index: usize) {
        if self.pica.state.regs.words()[LIST_TRIGGERS[index]] == 0 {
            return;
        }
        let _trace = trace("GPU::CommandList");
        let _hitch = hitch_scope(Category::GpuEmulation, ScopeMode::Exclusive);
        trace_count(Counter::CommandLists, 1);

        let buffer = self.pica.state.regs.internal.pipeline.command_buffer();
        let (list, len) = (buffer.physical_address(index), buffer.size(index));
        if self.memory.phys(list, len).is_none() {
            log::error!(target: "HW.GPU", "Invalid command list address {:#010X} (size {len:#X})", list.0);
            work.raised.push((GspInterrupt::P3d, 0));
        } else {
            line(|| format!("cmdlist @{:08X} size {len}", list.0));
            let ignore = !self.right_eye.allows_list(&self.pica, list, len);
            let mut delays = Vec::new();
            lend(self.renderer.rasterizer(), |rasterizer| {
                let mut context = ListContext {
                    rasterizer,
                    judge: &mut self.rules,
                    interrupts: &mut delays,
                    list_copy: work.list.map(|list| &list.bytes[..]),
                    called: work.list.map_or(&[], |list| &list.called.lists),
                    called_bytes: work.list.map_or(&[], |list| &list.called.bytes),
                };
                self.pica.process_list(list, len, ignore, &mut context);
            });
            work.raised.extend(delays.into_iter().map(|delay| (GspInterrupt::P3d, delay)));
            line(|| "cmdlist end".into());
        }
        self.pica.state.regs.words_mut()[LIST_TRIGGERS[index]] = 0;
    }

    fn fill(&mut self, work: &mut Work<'_>, index: usize, interrupt: Option<GspInterrupt>) {
        let config = self.pica.state.regs.fill[index];
        if !config.trigger() {
            return;
        }
        let _trace = trace("GPU::MemoryFill");
        let _hitch = hitch_scope(Category::GpuEmulation, ScopeMode::Exclusive);
        let (start, end) = (config.start_address(), config.end_address());
        let len = end.0.wrapping_sub(start.0);
        if is_on_display(&self.pica.state.regs.screens, start, end) {
            self.note_screen_changed();
        }

        line(|| format!("fill {}", config.debug_name()));
        lend(self.renderer.rasterizer(), |rasterizer| {
            if self.rules.leaves_out_fill(&FillFacts { start, end, config: &config }) {
                line(|| format!("  fill left out: {}", self.rules.last_why()));
                return;
            }
            if !rasterizer.fill(&config) {
                let _trace = trace("GPU::MemoryFill (software fallback)");
                line(|| "  fill: SOFTWARE fallback".into());
                self.memory.note_gpu_written(start, len);
                self.blitter.fill(&config, rasterizer);
            }
            // What it made over holds its value until the GPU writes there again: a list drawn over it can be put back.
            self.pica.note_fill(start, end, config.value_32bit(), config.control() & 0x300);
        });

        // It seems that there is no interrupt if the start is zero. TODO: hwtest this
        if let Some(interrupt) = interrupt.filter(|_| !start.is_null()) {
            // As a texture copy from VRAM.
            work.raised.push((interrupt, copy_delay(true, config.is_vram(), len)));
        }
        // Confirmed to happen on hardware even if the start is zero.
        let config = &mut self.pica.state.regs.fill[index];
        config.set_trigger(false);
        config.set_finished(true);
    }

    fn transfer(&mut self, work: &mut Work<'_>) {
        let config = self.pica.state.regs.transfer;
        if !config.trigger() {
            return;
        }
        let is_copy = config.is_texture_copy();
        let _trace = trace(if is_copy { "GPU::TextureCopy" } else { "GPU::DisplayTransfer" });
        let _hitch = hitch_scope(Category::GpuEmulation, ScopeMode::Exclusive);
        // Lists drawn after it are counted anew by where they draw.
        self.pica.note_transfer();

        let copy = *config.texture_copy();
        let (source, dest) = (config.physical_input_address(), config.physical_output_address());
        let (input_bytes, output_bytes) = (pixel_bytes(config.input_format()), pixel_bytes(config.output_format()));
        let output_size = if is_copy {
            copy.size()
        } else {
            config.output_width().wrapping_mul(config.output_height()).wrapping_mul(output_bytes)
        };
        // A game without a second buffer transfers into the one on display, without a swap after.
        if is_on_display(&self.pica.state.regs.screens, dest, dest.offset(output_size)) {
            self.note_screen_changed();
        }

        // What it reads and writes as memory: a transfer reads as many rows as it puts out, each as long as the rows of
        // its source are; a copy reads and writes rows with gaps between them.
        let (read, written) = if is_copy {
            (
                rows_extent(copy.size(), copy.input_width(), copy.input_gap()),
                rows_extent(copy.size(), copy.output_width(), copy.output_gap()),
            )
        } else {
            let last_row = config.output_width().min(config.input_width());
            let rows_before = config.output_height().checked_sub(1);
            let read = rows_before.map_or(0, |rows| {
                rows.wrapping_mul(config.input_width()).wrapping_add(last_row).wrapping_mul(input_bytes)
            });
            (read, output_size)
        };
        let facts = TransferFacts {
            source,
            source_end: source.offset(read),
            dest,
            dest_end: dest.offset(written),
            config: &config,
        };
        let name = || {
            if is_copy {
                format!(
                    "texcopy {:08X}->{:08X} size {} in {}+{} out {}+{}",
                    source.0,
                    dest.0,
                    copy.size(),
                    copy.input_width() * 16,
                    copy.input_gap() * 16,
                    copy.output_width() * 16,
                    copy.output_gap() * 16
                )
            } else {
                format!(
                    "transfer {} in {}x{} fmt {} out {}x{} fmt {} flags {:08X}",
                    config.debug_name(),
                    config.input_width(),
                    config.input_height(),
                    config.input_format().0,
                    config.output_width(),
                    config.output_height(),
                    config.output_format().0,
                    config.flags()
                )
            }
        };
        line(name);
        lend(self.renderer.rasterizer(), |rasterizer| {
            if self.rules.leaves_out_transfer(&facts) {
                line(|| format!("  left out: {}", self.rules.last_why()));
            } else if is_copy {
                let _trace = trace_with(name);
                if !rasterizer.texture_copy(&config) {
                    let _trace = trace("GPU::TextureCopy (software fallback)");
                    line(|| "  texcopy: SOFTWARE fallback".into());
                    self.memory.note_gpu_written(dest, output_size);
                    self.blitter.texture_copy(&config, rasterizer);
                }
            } else if self.right_eye.allows_transfer(source, config.input_height())
                && !rasterizer.display_transfer(&config)
            {
                let _trace = trace("GPU::DisplayTransfer (software fallback)");
                line(|| "  transfer: SOFTWARE fallback".into());
                self.memory.note_gpu_written(dest, output_size);
                self.blitter.display_transfer(&config, rasterizer);
            }
        });
        let size = if is_copy {
            copy.size()
        } else {
            config.input_width().wrapping_mul(config.input_height()).wrapping_mul(input_bytes)
        };
        let delay = copy_delay(config.is_input_vram(), config.is_output_vram(), size);
        self.pica.state.regs.transfer.set_trigger(false);

        if work.told_at_hand_over {
            work.raised.push((GspInterrupt::Ppf, delay));
            return;
        }
        // Some games do not wait for the display: they render into one of several buffers as fast as the GPU finishes
        // their work and show the newest at each VBlank. How fast that is here comes from a rough model of the console's
        // GPU, made twice as fast as the console, and a game then finishes more images than there are VBlanks (Luigi's
        // Mansion: Dark Moon, four for every three). The extra ones are rendered in full by the host and never shown, and
        // what is shown advances unevenly. A real GPU would not have finished: so the copy that completes a second image
        // for the top screen within one VBlank period is not reported as done until the VBlank. The game, which waits for
        // that, renders one image a VBlank.
        let top = &self.pica.state.regs.screens[0];
        // What the copy covers. A game may show a buffer from some rows in (Luigi's Mansion copies 416 rows and shows 400
        // of them), so the start of the copy need not be inside of what is shown.
        let extent =
            if is_copy { copy_extent(output_size, copy.output_width(), copy.output_gap()) } else { output_size };
        let mut pace = work.pace.lock();
        let target = pace.shown_target(dest, extent, top.stride().wrapping_mul(top.height()));
        if !hold(&mut pace, target, delay) {
            work.raised.push((GspInterrupt::Ppf, delay));
        }
    }

    /// The registers of a screen, from what the game put in shared memory. `None` if nothing was done.
    pub(super) fn swap(&mut self, screen: u32, info: &FramebufferInfo, game_frame: i64) -> Option<PAddr> {
        // The GSP module does not apply a framebuffer outside of the memory the GPU sees.
        let left = translate(&self.memory, info.left, info.stride)?;
        let config = &mut self.pica.state.regs.screens[screen as usize];
        if screen == 0 {
            // The right one is used only for the top screen in stereoscopic mode and when it is not zero. Otherwise the
            // left one is for both eyes.
            let stereoscopic = info.format & 0x70 == 0x20;
            let right = if !stereoscopic || info.right.is_null() {
                left
            } else {
                translate_or_null(&self.memory, info.right, info.stride)
            };
            if info.active == 0 { config.set_address_right1(right) } else { config.set_address_right2(right) }
        }
        if info.active == 0 {
            config.set_address_left1(left)
        } else {
            config.set_address_left2(left)
        }
        config.set_stride(info.stride);
        config.set_format(config.format() & 0xFFFF_0000 | info.format & 0xFFFF);
        config.set_active_fb(info.shown & 0xFF);
        self.note_screen_changed();
        self.note_screens();

        if screen == 0 {
            // Steps once per guest frame.
            trace_counter("azahar.game_frame", game_frame);
            let top_screen = &self.pica.state.regs.screens[0];
            line(|| {
                let (stride, height) = (info.stride, top_screen.height());
                format!("bufferswap top (guest frame end) to {:08X}, {stride} bytes a row, {height} rows", left.0)
            });
            self.right_eye.end_frame();
            let facts = FrameFacts { top_screen, second_eye_rules: self.second_eye_rules };
            lend(self.renderer.rasterizer(), |_| self.rules.end_frame(&facts));
        }
        Some(left)
    }
    pub(super) fn color_fill(&mut self, fill: u32) {
        self.pica.state.lcd.color_fill_top_mut().set_raw(fill);
        self.pica.state.lcd.color_fill_bottom_mut().set_raw(fill);
        self.note_screen_changed();
    }

    /// `None` where there is no register.
    fn register(&mut self, addr: VAddr) -> Option<(&mut u32, bool)> {
        let word = |base: u32| (addr.0.is_multiple_of(4)).then(|| (addr.0 - base) as usize / 4);
        match addr.0 & 0xFFFF_F000 {
            LCD_REGISTERS => {
                let words: &mut [u32] = bytemuck::cast_slice_mut(std::slice::from_mut(&mut self.pica.state.lcd));
                words.get_mut(word(LCD_REGISTERS)?).map(|word| (word, false))
            }
            0x1EF0_0000 | 0x1EF0_1000 => {
                self.pica.state.regs.words_mut().get_mut(word(GPU_REGISTERS)?).map(|word| (word, true))
            }
            _ => None,
        }
    }
    pub(super) fn read_reg(&mut self, addr: VAddr) -> u32 {
        self.register(addr).map(|(word, _)| *word).unwrap_or_else(|| {
            log::error!(target: "HW.GPU", "Read from unknown GPU address {:#010X}", addr.0);
            0
        })
    }
    pub(super) fn write_reg(&mut self, work: &mut Work<'_>, addr: VAddr, value: u32) {
        // Registers written this way include the ones that select and configure what is displayed.
        self.note_screen_changed();
        let Some((word, is_gpu)) = self.register(addr) else {
            log::error!(target: "HW.GPU", "Write of {value:#010X} to unknown GPU address {:#010X}", addr.0);
            return;
        };
        *word = value;
        if !is_gpu {
            return;
        }
        self.note_screens();
        match (addr.0 - GPU_REGISTERS) as usize / 4 {
            index if index == FILL_TRIGGERS[0] => self.fill(work, 0, Some(GspInterrupt::Psc0)),
            index if index == FILL_TRIGGERS[1] => self.fill(work, 1, Some(GspInterrupt::Psc1)),
            TRANSFER_TRIGGER => self.transfer(work),
            index if index == LIST_TRIGGERS[0] => self.submit_list(work, 0),
            index if index == LIST_TRIGGERS[1] => self.submit_list(work, 1),
            _ => {}
        }
    }

    /// The image of a VBlank.
    pub(super) fn present(&mut self, vblank: u64) {
        let screens = self.pica.state.regs.screens;
        self.liveness.note_display(&screens);
        let _trace = trace("VBlank::SwapBuffers");
        let _hitch = hitch_scope(Category::Compose, ScopeMode::Exclusive);
        self.memory.guard.set_reader_is_transfer(true);
        self.update_wide_factor();
        let source = FrameSource { screens, lcd: self.pica.state.lcd, vblank };
        self.renderer.present(&self.memory, &self.pica.state, &source);

        let measured = self.pica.take_measures();
        if measured.lists != 0 {
            hitch_tracker::note_called_lists(ListWords {
                words: measured.words,
                same_words: measured.same_words,
                lists: measured.lists,
                identical_lists: measured.identical_lists,
            });
        }
        if measured.draws != 0 {
            hitch_tracker::note_draw_sites(measured.draws, measured.same, measured.fresh, measured.differ);
        }
    }
    pub(super) fn end_image(&mut self, vblank: u64, times: &EmulationTimes) {
        self.renderer.end_frame(vblank, times);
        frame_state::on_vblank();
    }
    fn update_wide_factor(&mut self) {
        let Some(layouts) = self.renderer.frame_state().map(|state| state.layouts) else { return };
        let [main, second] = layouts;
        let shown = [main, second.filter(|_| self.second_window_visible)];
        let (factor, layout) = wide_factor(is_top_screen_wide(&self.settings), &shown);
        self.pica.set_wide_factor(factor);
        if factor != self.wide_factor {
            self.wide_factor = factor;
            log::info!(
                target: "HW.GPU",
                "The top screen is shown at {:?} of {:?}: the picture is drawn for that shape with the factor {factor:.4}",
                layout.and_then(|layout| layout.top),
                layout.map(|layout| (layout.width, layout.height))
            );
        }
    }

    pub(super) fn take_repeats(&mut self) -> ListRepeats {
        ListRepeats {
            called: self.pica.take_called_list_figures(),
            repeats: self.pica.take_repeat_figures(),
            left_out: self.rules.take_statistics(super::report::VBLANKS),
        }
    }
}

/// How much wider the picture for the top screen is to be drawn than the console draws it, by the place it is shown in:
/// in the main window, or on the second display alone. With both showing it, each in another shape, the one picture there
/// is is drawn for the main one.
pub(super) fn wide_factor(wide: bool, layouts: &[Option<FramebufferLayout>; 2]) -> (f32, Option<FramebufferLayout>) {
    let shown = layouts.iter().flatten().find(|layout| wide && layout.top.is_some());
    let Some((layout, top)) = shown.and_then(|layout| Some((*layout, layout.top?))) else { return (1.0, layouts[0]) };
    let (width, height) = ((top.right - top.left) as f32, (top.bottom - top.top) as f32);
    if width < 1.0 || height < 1.0 {
        return (1.0, Some(layout));
    }
    let shape = if layout.is_rotated { width / height } else { height / width };
    let wanted = (5.0 / 3.0) / shape;
    // Not for a difference that a rounded layout makes.
    (if (wanted - 1.0).abs() >= 0.004 { wanted.clamp(0.5, 1.5) } else { 1.0 }, Some(layout))
}

/// Whether the end of a transfer is held for the VBlank: see [`GpuCore::transfer`].
pub(super) fn hold(pace: &mut RenderPacing, target: Option<PAddr>, delay: u64) -> bool {
    if let Some(target) = target
        && pace.should_hold(Some(target))
    {
        line(|| "  the game is ahead of the display: this copy completes at the VBlank".into());
        if pace.mark_reported() {
            log::info!(
                target: "HW.GPU",
                "The game renders faster than the display shows: its images for the top screen are paced to the VBlank"
            );
        }
        pace.hold(target, delay);
        return true;
    }
    if let Some(target) = target {
        line(|| format!("  an image for the top screen, in the buffer at {:08X}", target.0));
    }
    pace.note_filled(target);
    false
}

/// A copy of pixels that a rule had put off (`GPU::CarryOutPixelCopy`). Called from inside of a rule, so it must not ask
/// the rules anything.
pub(super) fn carry_out_pixel_copy(memory: &GuestMemory, blitter: &Blitter, copy: &DrawPixelCopy) {
    let DrawPixelCopy { source, dest, row_bytes, stride_bytes, rows } = *copy;
    if rows == 0
        || row_bytes == 0
        || row_bytes > stride_bytes
        || !(row_bytes | stride_bytes | source.0 | dest.0).is_multiple_of(16)
    {
        log::error!(
            target: "HW.GPU",
            "A copy of pixels put off cannot be carried out: {rows} rows of {row_bytes} in {stride_bytes}"
        );
        return;
    }
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(source.0 / 8);
    config.set_output_address(dest.0 / 8);
    config.set_is_texture_copy(true);
    let (width, gap) = (row_bytes / 16, (stride_bytes - row_bytes) / 16);
    let sizes = config.texture_copy_mut();
    sizes.set_size(rows * row_bytes);
    sizes.set_input_width(width);
    sizes.set_input_gap(gap);
    sizes.set_output_width(width);
    sizes.set_output_gap(gap);
    line(|| {
        let (size, gap) = (rows * row_bytes, stride_bytes - row_bytes);
        format!("texcopy for a draw put off {:08X}->{:08X} size {size} rows of {row_bytes}+{gap}", source.0, dest.0)
    });
    let done = borrowed(|rasterizer| {
        if !rasterizer.texture_copy(&config) {
            line(|| "  texcopy: SOFTWARE fallback".into());
            memory.note_gpu_written(dest, (rows - 1) * stride_bytes + row_bytes);
            blitter.texture_copy(&config, rasterizer);
        }
    });
    debug_assert!(done.is_some(), "a rule was called without the rasterizer");
}

/// The C++ lists what it decides on here, and never turns it on: `enable_for_frame` stays `false`. The rules
/// (`FrameLiveness`, `eye_rules`) find what serves the right eye only.
impl RightEyeDisabler {
    pub fn allows_list(&mut self, _: &cal3ds_pica::PicaCore, _: PAddr, _: u32) -> bool {
        true
    }
    pub fn allows_transfer(&mut self, _: PAddr, _: u32) -> bool {
        true
    }
    pub fn end_frame(&mut self) {}
}

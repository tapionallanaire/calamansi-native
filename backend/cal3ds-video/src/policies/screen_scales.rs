// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: which screen a render target is for, where each has a scale of its own.

use crate::surface::{Interval, contains, length, overlap};
use cal3ds_api::PAddr;
use cal3ds_common::logging::PROFILING;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_pica::regs::{FramebufferConfig, ScissorMode};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Screen {
    Top = 0,
    Bottom = 1,
}

/// One use of a render target. Only good until the next use is noted or the next frame begins.
#[derive(Clone, Copy, Debug)]
pub struct TargetUseId(usize);

/// What tells one use of a buffer from another.
#[derive(Clone, Copy, Debug, PartialEq)]
struct UseKey {
    addr: PAddr,
    width: u32,
    height: u32,
    format: u32,
    area: Rect<i32>,
    /// The screen that the buffer was copied to last, before the draw.
    after: Option<Screen>,
}
impl UseKey {
    fn same_buffer(&self, other: &Self) -> bool {
        Self { area: other.area, ..*self } == *other
    }
}

#[derive(Clone, Debug)]
struct TargetUse {
    key: UseKey,
    rows: Interval,
    /// Drawn to since it was copied to a screen.
    pending: bool,
    used: u64,
    /// Frame of the last copy to each screen, or 0.
    marked: [u64; 2],
    /// For the report.
    draws: u32,
    /// Number of the last draw, over all uses.
    drawn: u64,
}

#[derive(Clone, Copy, Debug)]
struct ShownBuffer {
    addr: PAddr,
    bytes: u32,
    screen: Screen,
    /// 0 for a free place.
    seen: u64,
}
#[derive(Clone, Copy, Debug)]
struct BufferOut {
    addr: PAddr,
    screen: Screen,
    /// 0 for a free place.
    frame: u64,
}

/// For the report of a profiling build.
#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    pixels_between_scales: u64,
    bottom_copies: u32,
    reinterprets_between_scales: u32,
}

/// Which scale a render target gets: that of the bottom screen if its picture goes there and not to the top one, else
/// that of the top screen.
///
/// Games draw both screens into one buffer in turn and copy each out. So what is followed is not a buffer but a use of
/// one: the buffer, the area drawn to, and the screen that the buffer was copied to before.
#[derive(Clone, Debug)]
pub struct ScreenScales {
    uses: Vec<TargetUse>,
    /// The use of the last draw, which the next one most likely has as well.
    last_use: usize,
    frame: u64,
    draws: u64,
    outs: [BufferOut; 16],
    shown: [ShownBuffer; 16],
    stats: Stats,
}
impl Default for ScreenScales {
    fn default() -> Self {
        Self {
            uses: Vec::new(),
            last_use: 0,
            // 0 stands for "never".
            frame: 1,
            draws: 0,
            outs: [BufferOut { addr: PAddr(0), screen: Screen::Top, frame: 0 }; 16],
            shown: [ShownBuffer { addr: PAddr(0), bytes: 0, screen: Screen::Top, seen: 0 }; 16],
            stats: Stats::default(),
        }
    }
}

/// The entry of an address, or else the oldest one.
fn entry_of<T>(entries: &mut [T], addr: PAddr, key: impl Fn(&T) -> (PAddr, u64)) -> &mut T {
    let known = entries.iter().position(|entry| key(entry).0 == addr);
    let oldest = || (0..entries.len()).min_by_key(|&index| key(&entries[index]).1).unwrap_or(0);
    let index = known.unwrap_or_else(oldest);
    &mut entries[index]
}

impl ScreenScales {
    /// Frames after a copy to a screen during which a use counts as that screen's.
    const MARK_FRAMES: u64 = 30;
    /// Frames without a draw after which a use is forgotten.
    const KEPT_FRAMES: u64 = 600;
    const MAX_USES: usize = 32;
    /// Frames after a buffer was in the registers of a screen during which it counts as that screen's. A Link Between
    /// Worlds has three buffers per screen.
    const SHOWN_FRAMES: u64 = 600;
    const REPORT_EVERY_FRAMES: u64 = 300;

    /// The part of the viewport that the scissor lets through, or all of it if that is nothing. Super Mario 3D Land draws
    /// the stored item through a viewport of the top screen that is cut to the rows of the bottom one.
    ///
    /// `scissor` has `x1`, `y1`, `x2` and `y2` of the registers; the last two are part of the box.
    pub fn drawn_area(viewport: Rect<i32>, mode: ScissorMode, scissor: [i32; 4]) -> Rect<i32> {
        if mode != ScissorMode::INCLUDE {
            return viewport;
        }
        let [x1, y1, x2, y2] = scissor;
        let area = Rect {
            left: viewport.left.max(x1),
            top: viewport.top.min(y2 + 1),
            right: viewport.right.min(x2 + 1),
            bottom: viewport.bottom.max(y1),
        };
        if area.right > area.left && area.top > area.bottom { area } else { viewport }
    }

    /// Notes the buffers in the registers of the top and the bottom screen.
    pub fn note_screens(&mut self, screens: &[FramebufferConfig; 2]) {
        for (config, screen) in screens.iter().zip([Screen::Top, Screen::Bottom]) {
            let bytes = config.stride().wrapping_mul(config.height());
            self.note_shown(config.address_left1(), bytes, screen);
            self.note_shown(config.address_left2(), bytes, screen);
            if screen == Screen::Top {
                self.note_shown(config.address_right1(), bytes, screen);
                self.note_shown(config.address_right2(), bytes, screen);
            }
        }
    }
    pub fn note_shown(&mut self, addr: PAddr, bytes: u32, screen: Screen) {
        if !addr.is_null() && bytes != 0 {
            *entry_of(&mut self.shown, addr, |buffer| (buffer.addr, buffer.seen)) =
                ShownBuffer { addr, bytes, screen, seen: self.frame };
        }
    }

    /// The screen whose buffer a copy goes to. Call [`Self::note_screens`] first.
    ///
    /// Any overlap counts. A copy may start before the rows on display (New Super Mario Bros. 2 and Luigi's Mansion 2 copy
    /// 416 rows, of which the screen shows the last 400) or go to the middle of a buffer.
    pub fn screen_of(&self, dest: &Interval) -> Option<Screen> {
        self.shown
            .iter()
            .filter(|buffer| buffer.seen != 0 && self.frame.wrapping_sub(buffer.seen) <= Self::SHOWN_FRAMES)
            .map(|buffer| (buffer, length(&overlap(dest, &(buffer.addr..buffer.addr.offset(buffer.bytes))))))
            .filter(|&(_, bytes)| bytes != 0)
            .max_by_key(|&(buffer, bytes)| (buffer.seen, bytes, std::cmp::Reverse(buffer.screen)))
            .map(|(buffer, _)| buffer.screen)
    }

    /// Notes a draw. `rows` gives the memory of the area, and is only asked for a new use.
    pub fn note_use(
        &mut self,
        (addr, width, height, format): (PAddr, u32, u32, u32),
        area: Rect<i32>,
        viewport: Rect<i32>,
        rows: impl FnOnce() -> Interval,
    ) -> TargetUseId {
        let after = self.outs.iter().find(|out| out.addr == addr && out.frame != 0).map(|out| out.screen);
        let key = UseKey { addr, width, height, format, area, after };
        if self.uses.get(self.last_use).is_none_or(|last| last.key != key) {
            let known = self.uses.iter().position(|target| target.key == key);
            self.last_use = known.unwrap_or_else(|| self.add_use(key, area != viewport, rows()));
        }
        self.draws += 1;
        let target = &mut self.uses[self.last_use];
        target.used = self.frame;
        target.pending = true;
        target.draws = target.draws.wrapping_add(1);
        target.drawn = self.draws;
        TargetUseId(self.last_use)
    }
    fn add_use(&mut self, key: UseKey, scissored: bool, rows: Interval) -> usize {
        // The place of the one that was not used for longest.
        let place = if self.uses.len() < Self::MAX_USES {
            self.uses.len()
        } else {
            (0..self.uses.len()).min_by_key(|&index| self.uses[index].used).unwrap_or(0)
        };
        // What is drawn to a part of a picture is for the same screen as the picture, from the first draw on.
        let around = self
            .uses
            .iter()
            .enumerate()
            .filter(|&(index, other)| {
                scissored && index != place && other.key.same_buffer(&key) && contains(&other.rows, &rows)
            })
            .min_by_key(|(_, other)| length(&other.rows));
        let marked = around.map_or([0; 2], |(_, other)| other.marked);
        let new = TargetUse { key, rows, pending: false, used: 0, marked, draws: 0, drawn: 0 };
        match self.uses.get_mut(place) {
            Some(old) => *old = new,
            None => self.uses.push(new),
        }
        place
    }

    pub fn scale_of(&self, target: TargetUseId, top: ResolutionScale, bottom: ResolutionScale) -> ResolutionScale {
        self.scale(&self.uses[target.0], top, bottom)
    }
    fn scale(&self, target: &TargetUse, top: ResolutionScale, bottom: ResolutionScale) -> ResolutionScale {
        let [for_top, for_bottom] =
            target.marked.map(|frame| frame != 0 && self.frame.wrapping_sub(frame) <= Self::MARK_FRAMES);
        if for_bottom && !for_top { bottom } else { top }
    }

    /// Memory was copied to a buffer of a screen, see [`Self::screen_of`].
    pub fn note_copied_out(&mut self, source: &Interval, screen: Screen) {
        /// Nine tenths of it at the least.
        fn most_of(part: u32, whole: u32) -> bool {
            u64::from(part) * 10 >= u64::from(whole) * 9
        }
        if screen == Screen::Bottom {
            self.stats.bottom_copies += 1;
        }
        let read = length(source);
        // The use that made the picture, if there is one that holds about all of what is read.
        let mut last: Option<usize> = None;
        for index in 0..self.uses.len() {
            let target = &self.uses[index];
            let inside = length(&overlap(&target.rows, source));
            if inside == 0 {
                continue;
            }
            let addr = target.key.addr;
            *entry_of(&mut self.outs, addr, |out| (out.addr, out.frame)) =
                BufferOut { addr, screen, frame: self.frame };
            if !target.pending {
                continue;
            }
            if most_of(inside, read) && last.is_none_or(|last| target.drawn > self.uses[last].drawn) {
                last = Some(index);
            }
            if most_of(inside, length(&target.rows)) {
                self.mark(index, screen);
            }
        }
        if let Some(last) = last.filter(|&last| self.uses[last].pending) {
            self.mark(last, screen);
        }
    }
    fn mark(&mut self, index: usize, screen: Screen) {
        self.uses[index].marked[screen as usize] = self.frame;
        self.uses[index].pending = false;
    }

    /// Once per VBlank. The scales are for the report.
    pub fn tick(&mut self, screens: Option<&[FramebufferConfig; 2]>, top: ResolutionScale, bottom: ResolutionScale) {
        self.frame += 1;
        if let Some(screens) = screens {
            self.note_screens(screens);
        }
        if self.frame.is_multiple_of(Self::REPORT_EVERY_FRAMES) {
            let frame = self.frame;
            self.uses.retain(|target| frame.wrapping_sub(target.used) <= Self::KEPT_FRAMES);
            self.last_use = self.uses.len();
            if PROFILING {
                log::info!(target: "HW.GPU", "{}", self.report(top, bottom));
            }
        }
    }

    /// Host pixels were brought from an image of one scale to one of another. For the report.
    pub fn note_pixels_between_scales(&mut self, pixels: u64) {
        self.stats.pixels_between_scales += pixels;
    }
    /// The bits of another format were not taken because the scales differ. For the report.
    pub fn note_reinterpret_between_scales(&mut self) {
        self.stats.reinterprets_between_scales += 1;
    }

    /// Says what happened since the last report and counts anew.
    pub(super) fn report(&mut self, top: ResolutionScale, bottom: ResolutionScale) -> String {
        let stats = std::mem::take(&mut self.stats);
        let mut text = format!(
            "Target uses in {} VBlanks (top screen at {top}x, bottom screen at {bottom}x; {} pictures copied to the bottom \
             screen's buffers, {:.2} M host pixels brought from an image of one scale into one of another, {} times \
             another format's bits were not taken across scales)",
            Self::REPORT_EVERY_FRAMES,
            stats.bottom_copies,
            stats.pixels_between_scales as f64 / 1e6,
            stats.reinterprets_between_scales,
        );
        for target in &self.uses {
            let UseKey { addr, width, height, area, after, .. } = target.key;
            let [to_top, to_bottom] = target.marked.map(|frame| match frame {
                0 => "never".to_owned(),
                _ => (self.frame - frame).to_string(),
            });
            let _ = write!(
                text,
                "; {:08X} {width}x{height} area {},{}-{},{}: {} draws, at {}x, copied to the top screen {to_top} and to \
                 the bottom screen {to_bottom} frames ago, drawn after a copy to {}",
                addr.0,
                area.left,
                area.bottom,
                area.right,
                area.top,
                target.draws,
                self.scale(target, top, bottom),
                match after {
                    Some(Screen::Top) => "the top screen",
                    Some(Screen::Bottom) => "the bottom screen",
                    None => "neither",
                },
            );
        }
        self.uses.iter_mut().for_each(|target| target.draws = 0);
        text
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: render targets that the guest shrinks when it shows them.

use crate::surface::{SurfaceParams, contains};
use cal3ds_common::math::Rect;

/// Distinct viewports followed per target.
const MAX_VIEWPORTS: usize = 4;

/// How many pictures in a row were only shrunk, along x and along y.
#[derive(Clone, Copy, Debug, Default)]
struct Streak(u32, u32);
impl Streak {
    fn after(self, (x, y): (bool, bool)) -> Self {
        let next = |count: u32, is_shrunk| if is_shrunk { count.saturating_add(1) } else { 0 };
        Self(next(self.0, x), next(self.1, y))
    }
}

#[derive(Clone, Debug)]
struct Target {
    rows: SurfaceParams,
    /// For a viewport without an outcome of its own.
    streak: Streak,
    // What was seen since the last outcome.
    shrunk_x: bool,
    shrunk_xy: bool,
    used_at_full_size: bool,
    drawn: Vec<Rect<u32>>,
    /// How the picture drawn in a viewport was used, oldest first.
    outcomes: Vec<(Rect<u32>, Streak)>,
}
impl Target {
    /// What became of the picture before is known now, so the next one starts.
    fn settle(&mut self) {
        if !(self.shrunk_x || self.shrunk_xy || self.used_at_full_size) {
            return;
        }
        let shrunk = (!self.used_at_full_size, !self.used_at_full_size && !self.shrunk_x);
        self.streak = self.streak.after(shrunk);
        for viewport in self.drawn.drain(..) {
            if let Some((_, streak)) = self.outcomes.iter_mut().find(|(known, _)| *known == viewport) {
                *streak = streak.after(shrunk);
                continue;
            }
            if self.outcomes.len() == MAX_VIEWPORTS {
                self.outcomes.remove(0);
            }
            // It was drawn by the target's streak so far, and goes on with that.
            self.outcomes.push((viewport, self.streak));
        }
        (self.shrunk_x, self.shrunk_xy, self.used_at_full_size) = (false, false, false);
    }
    fn note_drawn(&mut self, viewport: &Rect<u32>) {
        if self.drawn.len() < MAX_VIEWPORTS && !self.drawn.contains(viewport) {
            self.drawn.push(*viewport);
        }
    }
}

/// Render targets that a display transfer halves along x, or along both axes, are drawn at half the scale along these.
///
/// A target can be a part of a buffer that holds more. A use at full size ends the halving, but only one with the same
/// stride: Luigi's Mansion 2 keeps something else at the same place. Majora's Mask 3D and Dragon Quest VIII use one
/// buffer for pictures of both kinds, which is why each viewport is followed on its own.
///
/// That a picture was shrunk does not say that the game is done with it. Fire Emblem Fates shrinks its scene for a blur,
/// draws the blur and its menus over the scene, and shows that in full size. The C++ takes the shrinking for the end of a
/// picture, and halves what is drawn from there on. So a viewport is halved after several pictures in a row that were only
/// shrunk, which never happens there: every second one is shown.
#[derive(Clone, Debug)]
pub struct DownscaledTargets {
    targets: Vec<Target>,
    /// How many pictures in a row it takes. 1 is the rule of the C++.
    pictures: u32,
}
impl Default for DownscaledTargets {
    fn default() -> Self {
        Self::new(2)
    }
}
impl DownscaledTargets {
    const MAX: usize = 8;

    pub fn new(pictures: u32) -> Self {
        Self { targets: Vec::new(), pictures }
    }

    /// Nothing was ever halved, so that draws need not be looked at.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// A display transfer reads the surface and halves these axes. `true` if targets that were looked up before have to
    /// be looked up again.
    pub fn note_transfer(&mut self, source: &SurfaceParams, halved: (bool, bool)) -> bool {
        if halved == (false, false) {
            return self.note_full_size_use(source);
        }
        let key = |rows: &SurfaceParams| (rows.addr, rows.width, rows.height, rows.stride, rows.format);
        let known = self.targets.iter().position(|target| key(&target.rows) == key(source));
        let index = known.unwrap_or_else(|| {
            if self.targets.len() == Self::MAX {
                self.targets.remove(0);
            }
            self.targets.push(Target {
                rows: source.clone(),
                streak: Streak::default(),
                shrunk_x: false,
                shrunk_xy: false,
                used_at_full_size: false,
                drawn: Vec::new(),
                outcomes: Vec::new(),
            });
            self.targets.len() - 1
        });
        let target = &mut self.targets[index];
        let shrunk = if halved.1 { &mut target.shrunk_xy } else { &mut target.shrunk_x };
        !std::mem::replace(shrunk, true) || known.is_none()
    }

    /// The surface is read or shown in full size. `true` as in [`Self::note_transfer`].
    pub fn note_full_size_use(&mut self, params: &SurfaceParams) -> bool {
        let mut changed = false;
        for target in &mut self.targets {
            let rows = &target.rows;
            if !target.used_at_full_size
                && (rows.format, rows.stride) == (params.format, params.stride)
                && rows.addr < params.end
                && params.addr < rows.end
            {
                target.used_at_full_size = true;
                changed = true;
            }
        }
        changed
    }

    /// Axes to halve for draws in a viewport. `None` if the target is not one that was ever halved.
    ///
    /// This is also where the marks since the last draw are put together, so that a target only changes its size between
    /// two pictures.
    pub fn halves(&mut self, colour: &SurfaceParams, viewport: &Rect<u32>) -> Option<(bool, bool)> {
        if self.targets.is_empty() {
            return None;
        }
        let reach = colour.interval_of_rect(viewport, 0);
        if reach.is_empty() {
            return None;
        }
        let mut found = None;
        for target in &mut self.targets {
            if !colour.can_sub_rect(&target.rows) {
                continue;
            }
            let rows = Rect { left: 0, right: colour.width, ..colour.sub_rect(&target.rows) };
            if !contains(&colour.interval_of_rect(&rows, 0), &reach) {
                continue;
            }
            target.settle();
            target.note_drawn(viewport);
            let own = target.outcomes.iter().find(|(known, _)| known == viewport);
            let Streak(shrunk_x, shrunk_y) = own.map_or(target.streak, |known| known.1);
            // All targets that hold the viewport have to agree.
            let (x, y) = found.unwrap_or((true, true));
            found = Some((x && shrunk_x >= self.pictures, y && shrunk_y >= self.pictures));
        }
        found
    }
}

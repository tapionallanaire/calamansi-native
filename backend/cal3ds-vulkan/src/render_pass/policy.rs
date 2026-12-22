// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-render-pass`: when a pass need not store its depth, and when it pays to put a pass aside.
//!
//! Both only watch and guess, without a device. Time is counted in passes begun.

use ash::vk;
use std::collections::HashMap;

/// The far edges: right and top.
pub(super) fn ends(rect: &vk::Rect2D) -> (i64, i64) {
    (rect.offset.x as i64 + rect.extent.width as i64, rect.offset.y as i64 + rect.extent.height as i64)
}
pub fn contains(outer: &vk::Rect2D, inner: &vk::Rect2D) -> bool {
    let (outer_end, inner_end) = (ends(outer), ends(inner));
    outer.offset.x <= inner.offset.x
        && outer.offset.y <= inner.offset.y
        && outer_end.0 >= inner_end.0
        && outer_end.1 >= inner_end.1
}
pub fn intersects(a: &vk::Rect2D, b: &vk::Rect2D) -> bool {
    let (a_end, b_end) = (ends(a), ends(b));
    (a.offset.x as i64) < b_end.0
        && (b.offset.x as i64) < a_end.0
        && (a.offset.y as i64) < b_end.1
        && (b.offset.y as i64) < a_end.1
}
/// The smallest rectangle that holds both.
pub(super) fn union(a: &vk::Rect2D, b: &vk::Rect2D) -> vk::Rect2D {
    let (a_end, b_end) = (ends(a), ends(b));
    let offset = vk::Offset2D { x: a.offset.x.min(b.offset.x), y: a.offset.y.min(b.offset.y) };
    let extent = vk::Extent2D {
        width: (a_end.0.max(b_end.0) - offset.x as i64) as u32,
        height: (a_end.1.max(b_end.1) - offset.y as i64) as u32,
    };
    vk::Rect2D { offset, extent }
}
/// Takes `cut` off, if a single rectangle is left: it has to span one axis and trim one end of the other.
fn cut_off(rect: &mut vk::Rect2D, cut: &vk::Rect2D) -> bool {
    /// What is left of a stretch, as its start and length.
    fn trim((start, end): (i64, i64), (cut_start, cut_end): (i64, i64)) -> Option<(i32, u32)> {
        if cut_start <= start && cut_end < end {
            Some((cut_end as i32, (end - cut_end) as u32))
        } else if cut_end >= end && cut_start > start {
            Some((start as i32, (cut_start - start) as u32))
        } else {
            None
        }
    }
    let (end, cut_end) = (ends(rect), ends(cut));
    let (x, y) = ((rect.offset.x as i64, end.0), (rect.offset.y as i64, end.1));
    let (cut_x, cut_y) = ((cut.offset.x as i64, cut_end.0), (cut.offset.y as i64, cut_end.1));
    if cut_x.0 <= x.0
        && cut_x.1 >= x.1
        && let Some(left) = trim(y, cut_y)
    {
        (rect.offset.y, rect.extent.height) = left;
        return true;
    }
    if cut_y.0 <= y.0
        && cut_y.1 >= y.1
        && let Some(left) = trim(x, cut_x)
    {
        (rect.offset.x, rect.extent.width) = left;
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeginsOnDepth {
    /// Which of the areas that are followed in this image it draws to, for [`DepthStorePolicy::end_pass`].
    pub area: Option<usize>,
    pub may_omit_store: bool,
    /// It loads depth that nobody stored. That does no harm until a draw tests against it.
    pub loads_dropped: bool,
}

#[derive(Clone, Copy, Default)]
struct DepthArea {
    rect: vk::Rect2D,
    /// Passes in a row whose depth was overwritten before anything read it.
    unread: u8,
}
/// What a pass left behind and nothing has overwritten or read since.
struct DepthLeft {
    rect: vk::Rect2D,
    area: Option<usize>,
    dropped: bool,
    ended_by: &'static str,
}
#[derive(Default)]
struct DepthUse {
    areas: [DepthArea; DepthStorePolicy::MAX_AREAS],
    known_areas: usize,
    left: Vec<DepthLeft>,
    trusted_from: u64,
    misses: u8,
}
impl DepthUse {
    /// Takes out what `gone` picks: overwritten before anybody read it.
    fn overwritten(&mut self, mut gone: impl FnMut(&mut DepthLeft) -> bool) {
        let areas = &mut self.areas;
        self.left.retain_mut(|left| {
            let gone = gone(left);
            if let (true, Some(area)) = (gone, left.area) {
                areas[area].unread = areas[area].unread.saturating_add(1);
            }
            !gone
        });
    }
    /// Something needs what was left there. If it was not stored, that was a mistake.
    fn read(&mut self, left: &DepthLeft, by: &str, now: u64) {
        if let Some(area) = left.area {
            self.areas[area].unread = 0;
        }
        if !left.dropped {
            return;
        }
        let for_good = self.misses != 0;
        let vk::Rect2D { offset, extent } = left.rect;
        log::warn!(
            target: "Render.Vulkan",
            "Depth of a pass over {}x{} at {},{} was left unstored and is read ({by}; the pass was ended by {}): none of \
             this image is left out {}",
            extent.width,
            extent.height,
            offset.x,
            offset.y,
            left.ended_by,
            if for_good {
                "any more".to_string()
            } else {
                format!("for the next {} passes", DepthStorePolicy::PASSES_AFTER_MISS)
            },
        );
        for area in &mut self.areas {
            area.unread = 0;
        }
        self.trusted_from = if for_good { u64::MAX } else { now + DepthStorePolicy::PASSES_AFTER_MISS };
        self.misses = self.misses.saturating_add(1);
    }
    fn read_where(&mut self, read: impl Fn(&DepthLeft) -> bool, by: &str, now: u64) {
        while let Some(at) = self.left.iter().position(&read) {
            let left = self.left.remove(at);
            self.read(&left, by, now);
        }
    }
}

/// Tells which passes may end without storing their depth.
///
/// Follows, for each depth image, the areas that passes drew to and whether what they left was overwritten or cleared
/// before anything read it. After [`Self::UNREAD_TO_TRUST`] such passes in a row over the same area the next ones may
/// leave their depth unstored. If something does read it (a draw that tests depth in a pass that loaded it, or a copy)
/// the image stores everything for [`Self::PASSES_AFTER_MISS`] passes, and for good after the second time.
#[derive(Default)]
pub struct DepthStorePolicy {
    images: HashMap<vk::Image, DepthUse>,
}
impl DepthStorePolicy {
    /// About a second of frames.
    pub const UNREAD_TO_TRUST: u8 = 60;
    /// About a minute at 1000 a second.
    pub const PASSES_AFTER_MISS: u64 = 60_000;
    /// With more than this all are forgotten: images come and go.
    pub const MAX_IMAGES: usize = 64;
    pub const MAX_AREAS: usize = 4;
    pub const MAX_LEFT: usize = 8;

    /// `loads`: the pass begins with what the image holds, and does not clear it or leave it undefined.
    pub fn begin_pass(&mut self, image: vk::Image, rect: &vk::Rect2D, loads: bool, now: u64) -> BeginsOnDepth {
        if self.images.len() > Self::MAX_IMAGES {
            self.images.clear();
        }
        let of_image = self.images.entry(image).or_default();
        let mut loads_dropped = false;
        if loads {
            loads_dropped = of_image.left.iter().any(|left| left.dropped && intersects(&left.rect, rect));
            of_image.read_where(|left| !left.dropped && intersects(&left.rect, rect), "a pass loads it", now);
        } else {
            let DepthUse { left, areas, .. } = of_image;
            left.retain_mut(|left| {
                if !intersects(&left.rect, rect) {
                    return true;
                }
                let unread = left.area.map(|area| &mut areas[area].unread);
                if contains(rect, &left.rect) {
                    if let Some(unread) = unread {
                        *unread = unread.saturating_add(1);
                    }
                    return false;
                }
                // Unstored depth that is overwritten in a part that leaves no rectangle is followed as it was: it is not
                // read before a draw tests against it.
                if cut_off(&mut left.rect, rect) || left.dropped {
                    return true;
                }
                if let Some(unread) = unread {
                    *unread = 0;
                }
                false
            });
        }

        let known = of_image.known_areas;
        let area = of_image.areas[..known].iter().position(|area| area.rect == *rect).or_else(|| {
            let free = of_image.areas.get_mut(known)?;
            *free = DepthArea { rect: *rect, unread: 0 };
            of_image.known_areas += 1;
            Some(known)
        });
        let may_omit_store = area.is_some_and(|area| of_image.areas[area].unread >= Self::UNREAD_TO_TRUST)
            && now >= of_image.trusted_from;
        BeginsOnDepth { area, may_omit_store, loads_dropped }
    }

    /// `area` is what [`Self::begin_pass`] gave.
    pub fn end_pass(
        &mut self,
        image: vk::Image,
        area: Option<usize>,
        rect: &vk::Rect2D,
        stored: bool,
        ended_by: &'static str,
        now: u64,
    ) {
        let of_image = self.images.entry(image).or_default();
        // Unstored depth in this area that was still not read is now what this pass leaves.
        of_image.overwritten(|left| left.dropped && contains(rect, &left.rect));
        if of_image.left.len() == Self::MAX_LEFT {
            // One that was stored if there is one: to forget the others is to give up on the image.
            let out = of_image.left.iter().position(|left| !left.dropped).unwrap_or(0);
            let out = of_image.left.remove(out);
            of_image.read(&out, "not read, but there is no room to follow it", now);
        }
        of_image.left.push(DepthLeft { rect: *rect, area, dropped: !stored, ended_by });
    }

    /// A draw to `drawn` tests depth or stencil, in a pass over `pass` that loaded unstored depth. Gives whether there is
    /// more of that in the pass which no draw has tested against.
    pub fn note_tested(&mut self, image: vk::Image, pass: &vk::Rect2D, drawn: &vk::Rect2D, now: u64) -> bool {
        let Some(of_image) = self.images.get_mut(&image) else { return false };
        let loaded = |left: &DepthLeft| left.dropped && intersects(&left.rect, pass);
        let by = "a draw of a pass that loaded it tests against it";
        of_image.read_where(|left| loaded(left) && intersects(&left.rect, drawn), by, now);
        of_image.left.iter().any(loaded)
    }

    /// A copy, a blit or a read back, of all of the image if `within` is not given.
    pub fn note_read(&mut self, image: vk::Image, within: Option<&vk::Rect2D>, by: Option<&str>, now: u64) {
        if let Some(of_image) = self.images.get_mut(&image) {
            let inside = |left: &DepthLeft| within.is_none_or(|within| intersects(&left.rect, within));
            of_image.read_where(inside, by.unwrap_or("a copy, a blit or a read back"), now);
        }
    }

    /// A clear that is not how a pass begins.
    pub fn note_cleared(&mut self, image: vk::Image, rect: &vk::Rect2D) {
        if let Some(of_image) = self.images.get_mut(&image) {
            of_image.overwritten(|left| {
                contains(rect, &left.rect) || {
                    if intersects(&left.rect, rect) {
                        cut_off(&mut left.rect, rect);
                    }
                    false
                }
            });
        }
    }

    /// Gives whether that is new.
    pub fn always_store(&mut self, image: vk::Image) -> bool {
        let of_image = self.images.entry(image).or_default();
        std::mem::replace(&mut of_image.trusted_from, u64::MAX) != u64::MAX
    }

    /// Whether some of the image is missing because it was not stored.
    pub fn has_left_unstored(&self, image: vk::Image, within: Option<&vk::Rect2D>) -> bool {
        self.images.get(&image).is_some_and(|of_image| {
            let inside = |left: &DepthLeft| within.is_none_or(|within| intersects(&left.rect, within));
            of_image.left.iter().any(|left| left.dropped && inside(left))
        })
    }

    /// How often unstored depth of the image was read.
    pub fn misses(&self, image: vk::Image) -> u8 {
        self.images.get(&image).map_or(0, |of_image| of_image.misses)
    }

    pub fn reset(&mut self) {
        self.images.clear();
    }
}

#[derive(Clone, Copy, Default)]
struct Target {
    key: u64,
    /// When the game left it, and [`PassSuspendPolicy::other_work`] at that time.
    left: Option<(u64, u64)>,
    came_back_at: Option<u64>,
    blocked_until: u64,
    failures: u8,
}
/// Tells which targets the game comes back to.
///
/// It does if a pass was left for another target and soon after the same target was loaded again, with nothing but draws
/// in between. Then it pays to put the pass aside rather than to store and load its tiles. After
/// [`Self::MAX_FAILURES`] passes in a row that were put aside for nothing, the target is not tried for
/// [`Self::BLOCKED_FOR`] passes.
#[derive(Default)]
pub struct PassSuspendPolicy {
    /// The oldest makes room.
    targets: [Target; 16],
    next: usize,
    /// Counts what was recorded that is not a draw.
    other_work: u64,
}
impl PassSuspendPolicy {
    /// The most passes between leaving a target and loading it again.
    pub const COMES_BACK_WITHIN: u64 = 64;
    /// How long it is believed after it was last seen.
    pub const COMES_BACK_FOR: u64 = 2000;
    pub const BLOCKED_FOR: u64 = 4000;
    pub const MAX_FAILURES: u8 = 3;

    fn find(&mut self, key: u64) -> Option<&mut Target> {
        self.targets.iter_mut().find(|target| target.key == key)
    }
    pub fn note_left(&mut self, key: u64, now: u64) {
        let left = Some((now, self.other_work));
        if let Some(target) = self.find(key) {
            target.left = left;
        } else {
            self.targets[self.next] = Target { key, left, ..Default::default() };
            self.next = (self.next + 1) % self.targets.len();
        }
    }
    pub fn note_loads(&mut self, key: u64, now: u64) {
        let other_work = self.other_work;
        let Some(target) = self.find(key).filter(|target| now >= target.blocked_until) else { return };
        if let Some((left_at, work)) = target.left.take()
            && now - left_at <= Self::COMES_BACK_WITHIN
            && work == other_work
        {
            target.came_back_at = Some(now);
        }
    }
    /// A pass that was put aside went on, or had to be ended without.
    pub fn note_went_on(&mut self, key: u64, went_on: bool, now: u64) {
        let Some(target) = self.find(key) else { return };
        if went_on {
            target.came_back_at = Some(now);
            target.failures = 0;
            return;
        }
        target.failures += 1;
        if target.failures >= Self::MAX_FAILURES {
            target.failures = 0;
            target.came_back_at = None;
            target.blocked_until = now + Self::BLOCKED_FOR;
        }
    }
    pub fn comes_back_to(&self, key: u64, now: u64) -> bool {
        let target = self.targets.iter().find(|target| target.key == key);
        target.and_then(|target| target.came_back_at).is_some_and(|at| now - at <= Self::COMES_BACK_FOR)
    }
    pub fn note_other_work(&mut self) {
        self.other_work += 1;
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

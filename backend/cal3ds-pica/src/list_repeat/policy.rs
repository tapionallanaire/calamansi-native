// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: how many lists are followed and kept, and for how long one is left alone (`list_repeat_policy.h`).

use cal3ds_common::math::Rect;

/// Lists that are remembered. Monster Hunter 4 Ultimate and Metal Gear Solid send more than 10 between two that repeat.
pub const RECORDS: usize = 64;
/// Most kept pictures at once. The renderer has as many images.
pub const MOST_KEPT: usize = 8;
/// While [`VerifyListRepeat`](cal3ds_common::logging::Experiment::VerifyListRepeat) is on, every so many-th list that
/// repeats is drawn and compared.
pub const VERIFY_EVERY: u32 = 4;
/// Lists after which a kept picture may give way to a new one, so that lists that take turns do not push each other out.
pub const RECENT: u64 = 2 * RECORDS as u64;
/// Lists within which a kept picture counts as in use when memory runs short.
pub const IN_USE: u64 = 16;
/// Fewest draws at the beginning that are worth a picture of their own when those after them change.
pub const MIN_PREFIX: usize = 16;
/// Fewest draws that are worth a picture at all: to put it back costs about as much as one draw over the area.
pub const MIN_KEPT_DRAWS: usize = 4;
/// Farthest that a list may have moved in memory. Metal Gear Solid's move by some hundred bytes.
pub const MOST_MOVED: u32 = 64 * 1024;
/// With more vertices than this a list is cheaper to draw than to look at.
pub const MOST_VERTICES: u32 = 65536;
pub const MOST_TEXTURE_BYTES: u32 = 4 * 1024 * 1024;
/// Differing runs in a row that are counted.
pub const MAX_CHANGED_STREAK: u32 = 8;

/// The bottom screen is 240x320, and the top one 240x400. Some panels are a little larger, such as Monster Hunter 4's of
/// 248x328.
pub fn is_bottom_screen(view: &Rect<i32>) -> bool {
    let size = [view.width(), view.height()];
    let near = |expected: [u32; 2]| size.iter().zip(expected).all(|(size, least)| (least..=least + 16).contains(size));
    near([240, 320]) || near([320, 240])
}
/// Whether a list that draws to the same place, but lies elsewhere, may be the same.
pub fn may_have_moved(distance: u32, old_size: u32, new_size: u32) -> bool {
    distance <= MOST_MOVED && old_size.abs_diff(new_size) <= new_size / 4
}
/// `clock` counts lists. `None` if the next run may be recorded.
pub fn record_after_change(clock: u64, changed: u32) -> Option<u64> {
    (changed >= 2).then(|| clock + (1 << changed.min(MAX_CHANGED_STREAK)))
}
/// After a check that found a kept list different. `failures` in a row, up to 5.
pub fn record_after_failure(clock: u64, failures: u32) -> u64 {
    clock + (4 << (2 * failures))
}

/// The case "ListRepeatPolicy bottom-screen, role-move, prefix, and backoff helpers" of `pica_policies.cpp`.
#[cfg(test)]
#[test]
fn screens_moves_and_waits() {
    let size = |right, top| is_bottom_screen(&Rect { left: 0, top, right, bottom: 0 });
    assert_eq!(
        [size(240, 320), size(248, 328), size(320, 240), size(240, 400), size(240, 340)],
        [true, true, true, false, false]
    );
    assert!(may_have_moved(512, 4096, 4096) && may_have_moved(MOST_MOVED, 4000, 4000));
    assert!(!may_have_moved(MOST_MOVED + 1, 4000, 4000) && !may_have_moved(128, 2000, 4000));
    assert_eq!(
        [1, 2, 5, 20].map(|changed| record_after_change(100, changed)),
        [None, Some(104), Some(132), Some(100 + (1 << MAX_CHANGED_STREAK))]
    );
    assert_eq!([record_after_failure(100, 1), record_after_failure(100, 2)], [116, 164]);
}

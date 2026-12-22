//! Pictures of the game left undrawn while fast forward outruns the host GPU.

use std::ops::Range;

/// Leaves whole pictures of the game undrawn. A picture is what the game asks for between two display transfers to
/// the top screen: a place in its own run of commands, so each buffer's clear, draws and transfer fall on one side
/// of it. (The swap of the top screen comes with the display's refresh, which can fall between a buffer's draws; it
/// ends the picture only for a game that shows the top screen without such a transfer.) A buffer that missed a draw or a clear is not copied to a screen either, so a screen keeps the last picture that
/// was drawn in full and never shows a cleared or half-drawn one. The game swaps a screen to the buffer it meant that
/// picture for all the same; that buffer still holds an older picture, so the swap is not made (holds_no_picture). Its buffers are not cleared (Gpu::memory_fill).
#[derive(Default)]
pub(crate) struct FrameSkip {
    /// pictures left undrawn after each one drawn
    skipped_per_drawn: u32,
    /// pictures left undrawn since the last one drawn
    run: u32,
    /// the picture being made now is left undrawn
    skipping: bool,
    /// the memory of the buffers that missed a draw or a clear since their last display transfer. Whole ranges: a
    /// game can draw both screens into one buffer in turn, and transfer each from some rows into it
    undrawn: Vec<Range<u32>>,
    /// a display transfer to the top screen ended a picture since the top screen's last swap
    transfer_ended_picture: bool,
    /// where the display transfers left out were to go: buffers still holding an older picture. Whole ranges: a
    /// game can show a screen from some way into the buffer it transferred to
    unfilled: Vec<Range<u32>>,
    /// the buffers the game last asked the top and the bottom screen to be swapped to, held swaps included: the
    /// display's own registers don't have those, so a transfer to one would not be known for that screen's
    asked: [Vec<u32>; 2],
    /// the last transfer to the bottom screen was left out
    bottom_owed: bool,
    /// pictures drawn past the one that was due, for the bottom screen's sake
    waited: u32,
    /// pictures drawn since the last one left out
    drawn_in_a_row: u32,
}

impl FrameSkip {
    /// pictures drawn in a row after which no buffer counts as missing its picture any more
    const UNFILLED_PICTURES: u32 = 8;
    /// buffers remembered per screen: a game shows one from up to three in turn
    const BUFFERS: usize = 3;
    /// pictures drawn at most to catch one that has the bottom screen in it
    const BOTTOM_WAIT: u32 = 3;

    /// How many pictures go undrawn after each one drawn, from the next picture on; 0 draws them all.
    pub(crate) fn set(&mut self, skipped_per_drawn: u32) {
        self.skipped_per_drawn = skipped_per_drawn;
    }

    fn next_picture(&mut self) {
        // a game can make the bottom screen's picture only every other picture (Mario Kart 7 in a race), and always
        // in the ones left out: pictures are drawn until one has it
        if !self.skipping && self.bottom_owed && self.waited < Self::BOTTOM_WAIT {
            self.waited += 1;
        } else {
            self.bottom_owed &= self.skipping;
            self.waited = 0;
            self.skipping = self.run < self.skipped_per_drawn;
        }
        self.run = if self.skipping { self.run + 1 } else { 0 };
        // pictures are all drawn again: no swap stays held back for a buffer the game no longer fills by a
        // transfer. Not at once, the swap of the last picture left out comes with a later refresh
        self.drawn_in_a_row = if self.skipping { 0 } else { self.drawn_in_a_row + 1 };
        if self.drawn_in_a_row == Self::UNFILLED_PICTURES {
            self.unfilled.clear();
        }
    }

    /// The game asks for `screen` (0 top, 1 bottom) to be swapped to `buffer`. The top screen's swap begins the next
    /// picture, unless the game's transfers to that screen say where.
    pub(crate) fn swapped(&mut self, screen: usize, buffer: u32) {
        for asked in &mut self.asked {
            asked.retain(|known| *known != buffer);
        }
        let asked = &mut self.asked[screen];
        asked.push(buffer);
        if asked.len() > Self::BUFFERS {
            asked.remove(0);
        }
        if screen == 0 && !std::mem::take(&mut self.transfer_ended_picture) {
            self.next_picture();
        }
    }

    pub(crate) fn skipping(&self) -> bool {
        self.skipping
    }

    /// Whether a draw into the colour buffer at `target` is left out.
    pub(crate) fn skips_draw(&mut self, target: Range<u32>) -> bool {
        if self.skipping {
            self.miss(target);
        }
        self.skipping
    }

    /// Whether a clear of `range` is left out. A screen can be cleared and nothing drawn on it, so a buffer misses
    /// its picture by its clear alone; one that is cleared starts its picture afresh.
    pub(crate) fn skips_fill(&mut self, range: Range<u32>) -> bool {
        if self.skipping {
            self.miss(range);
        } else {
            self.undrawn.retain(|undrawn| !covers(&range, undrawn));
        }
        self.skipping
    }

    fn miss(&mut self, range: Range<u32>) {
        if !self.undrawn.iter().any(|undrawn| covers(undrawn, &range)) {
            self.undrawn.retain(|undrawn| !covers(&range, undrawn));
            self.undrawn.push(range);
        }
    }

    /// Whether a display transfer from `source` is left out: the buffer it reads missed a draw or a clear, so what it holds is not a
    /// picture, and `output` keeps the picture it had. The transfer ends that buffer's picture either way, and one
    /// to the top screen (`top`: to a buffer that screen's registers hold) ends the game's picture.
    pub(crate) fn skips_transfer(&mut self, source: u32, output: Range<u32>, top: bool) -> bool {
        let top = top || self.asked[0].contains(&output.start);
        let before = self.undrawn.len();
        self.undrawn.retain(|undrawn| !undrawn.contains(&source));
        let skipped = self.undrawn.len() != before;
        if self.asked[1].iter().any(|buffer| output.contains(buffer)) {
            self.bottom_owed = skipped;
        }
        self.unfilled.retain(|unfilled| !overlap(unfilled, &output));
        if skipped {
            self.unfilled.push(output);
        }
        if top {
            self.transfer_ended_picture = true;
            self.next_picture();
        }
        skipped
    }

    /// A display transfer into `output` was left out by another part (the right eye's draws, right_eye.rs): the screen
    /// is not swapped to it while it holds an older picture.
    pub(crate) fn transfer_left_out(&mut self, output: Range<u32>) {
        self.unfilled.retain(|unfilled| !overlap(unfilled, &output));
        self.unfilled.push(output);
    }

    /// Whether the buffer a screen is being swapped to missed its picture: the transfer into it was left out.
    pub(crate) fn holds_no_picture(&self, buffer: u32) -> bool {
        self.unfilled.iter().any(|unfilled| unfilled.contains(&buffer))
    }
}

fn covers(outer: &Range<u32>, inner: &Range<u32>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

fn overlap(a: &Range<u32>, b: &Range<u32>) -> bool {
    a.start < b.end && b.start < a.end
}

#[cfg(test)]
mod tests {
    use super::FrameSkip;
    use std::ops::Range;

    /// the buffers drawn into, and the two each screen is shown from in turn
    const TOP: u32 = 0x1800_0000;
    const BOTTOM: u32 = 0x1810_0000;
    const TOP_SHOWN: [u32; 2] = [0x1820_0000, 0x1830_0000];
    const BOTTOM_SHOWN: [u32; 2] = [0x1840_0000, 0x1850_0000];

    fn buffer(start: u32) -> Range<u32> {
        start..start + 0x8_0000
    }

    /// what a transfer to a screen fills, 240 by 400 pixels of RGB8
    fn shown(start: u32) -> Range<u32> {
        start..start + 0x4_6500
    }

    /// The two screens as the game and the display see them.
    #[derive(Default)]
    struct Screens {
        /// the picture each shown buffer holds (top's two, bottom's two), and the buffer each screen is on
        holds: [[u32; 2]; 2],
        on: [usize; 2],
        /// the buffers the game asked both screens to be swapped to, at the display's next refresh
        asked: Option<usize>,
        /// the pictures the top and bottom screens showed after each refresh
        seen: Vec<[u32; 2]>,
    }

    /// Picture `number` as Pokemon X and Y make it: the bottom screen's buffer, then the top's, whose transfer ends
    /// it, into each screen's buffers in turn, and then asks for the swap. The swap comes with the display's
    /// refresh, which falls after `swap_after` of the next picture's four steps.
    fn picture(skip: &mut FrameSkip, screens: &mut Screens, number: u32, swap_after: usize) {
        let back = number as usize % 2;
        let mut drawn = [false; 2];
        for step in 0..4 {
            match step {
                0 => drawn[1] = !skip.skips_draw(buffer(BOTTOM)),
                1 => {
                    let copied = !skip.skips_transfer(BOTTOM, shown(BOTTOM_SHOWN[back]), false);
                    assert_eq!(copied, drawn[1], "the bottom is copied exactly when drawn");
                    if copied {
                        screens.holds[1][back] = number;
                    }
                }
                2 => drawn[0] = !skip.skips_draw(buffer(TOP)),
                _ => {
                    let copied = !skip.skips_transfer(TOP, shown(TOP_SHOWN[back]), true);
                    assert_eq!(copied, drawn[0], "the top is copied exactly when drawn");
                    if copied {
                        screens.holds[0][back] = number;
                    }
                }
            }
            if step == swap_after {
                if let Some(asked) = screens.asked.take() {
                    for (screen, shown) in [TOP_SHOWN, BOTTOM_SHOWN].into_iter().enumerate() {
                        skip.swapped(screen, shown[asked]);
                        if !skip.holds_no_picture(shown[asked]) {
                            screens.on[screen] = asked;
                        }
                    }
                    screens.seen.push([screens.holds[0][screens.on[0]], screens.holds[1][screens.on[1]]]);
                }
            }
        }
        assert_eq!(drawn[0], drawn[1], "a picture is drawn whole or not at all");
        screens.asked = Some(back);
    }

    #[test]
    fn draws_one_picture_then_leaves_out_as_many_as_set_and_screens_never_go_back() {
        for swap_after in 0..4 {
            let (mut skip, mut screens) = (FrameSkip::default(), Screens::default());
            for number in 1..=14 {
                // two left out for each one drawn from picture 3 on (the one under way when it is set is drawn),
                // all drawn again from 10 on
                match number {
                    3 => skip.set(2),
                    10 => skip.set(0),
                    _ => {}
                }
                picture(&mut skip, &mut screens, number, swap_after);
            }
            // each screen shows only pictures that were drawn, never an older one than before, and all of them
            // once none is left out. (A held swap leaves a screen on a buffer the game then draws the next
            // picture into, so one screen can show it a refresh before the other.)
            const DRAWN: [u32; 8] = [1, 2, 3, 6, 9, 11, 12, 13];
            for screen in 0..2 {
                let seen: Vec<u32> = screens.seen.iter().map(|seen| seen[screen]).collect();
                assert!(seen.iter().all(|shown| DRAWN.contains(shown)), "swap after step {swap_after}: {seen:?}");
                assert!(seen.is_sorted(), "swap after step {swap_after}: {seen:?}");
                assert_eq!(seen[seen.len() - 3..], [11, 12, 13], "swap after step {swap_after}");
            }
        }
    }

    #[test]
    fn the_swap_ends_the_picture_of_a_game_with_no_transfer_to_the_top_screen() {
        let mut skip = FrameSkip::default();
        skip.set(1);
        let mut drawn = Vec::new();
        for _ in 0..4 {
            drawn.push(!skip.skips_draw(buffer(TOP)));
            // a transfer to somewhere else, not from the buffer drawn into
            assert!(!skip.skips_transfer(BOTTOM, shown(BOTTOM_SHOWN[0]), false));
            skip.swapped(0, TOP_SHOWN[0]);
        }
        assert_eq!(drawn, [true, false, true, false]);
    }

    #[test]
    fn a_buffer_that_missed_a_draw_is_not_shown_even_if_drawn_into_later() {
        let mut skip = FrameSkip::default();
        skip.set(1);
        skip.swapped(0, TOP_SHOWN[0]);
        assert!(skip.skipping() && skip.skips_draw(buffer(TOP)));
        skip.swapped(0, TOP_SHOWN[0]);
        assert!(!skip.skips_draw(buffer(TOP)));
        assert!(skip.skips_transfer(TOP, shown(BOTTOM_SHOWN[0]), false) && skip.holds_no_picture(BOTTOM_SHOWN[0]));
        // once drawn whole it is shown
        assert!(!skip.skips_draw(buffer(TOP)) && !skip.skips_transfer(TOP, shown(BOTTOM_SHOWN[0]), false) && !skip.holds_no_picture(BOTTOM_SHOWN[0]));
    }

    /// Pokemon X/Y and Sun/Moon clear one buffer and draw each screen into it in turn, and transfer each from some
    /// rows into it; a screen with nothing on it is only cleared.
    #[test]
    fn a_screen_never_gets_the_other_ones_picture_from_a_buffer_they_share() {
        const SHARED: u32 = 0x1F00_0000;
        const TOP_FROM: u32 = 0x1F01_C000;
        const BOTTOM_FROM: u32 = 0x1F03_0000;
        for blank_bottom in [false, true] {
            let mut skip = FrameSkip::default();
            skip.set(3);
            // which screen's picture the shared buffer holds
            let mut holds = None;
            let mut copies = [0; 2];
            for picture in 0..12 {
                for (screen, from, to) in [(1, BOTTOM_FROM, BOTTOM_SHOWN), (0, TOP_FROM, TOP_SHOWN)] {
                    if !skip.skips_fill(buffer(SHARED)) {
                        holds = Some(screen);
                    }
                    if !(blank_bottom && screen == 1) && !skip.skips_draw(buffer(SHARED)) {
                        holds = Some(screen);
                    }
                    if !skip.skips_transfer(from, shown(to[picture % 2]), screen == 0) {
                        assert_eq!(holds, Some(screen), "picture {picture}, blank bottom {blank_bottom}");
                        copies[screen] += 1;
                    }
                }
            }
            // the first is drawn, then one in four
            assert_eq!(copies, [3, 3], "blank bottom {blank_bottom}");
        }
    }

    #[test]
    fn a_buffer_cleared_again_starts_its_picture_afresh() {
        let mut skip = FrameSkip::default();
        skip.set(1);
        skip.swapped(0, TOP_SHOWN[0]);
        assert!(skip.skips_fill(buffer(BOTTOM)) && skip.skips_draw(buffer(BOTTOM)));
        skip.swapped(0, TOP_SHOWN[0]);
        assert!(!skip.skips_fill(buffer(BOTTOM)) && !skip.skips_draw(buffer(BOTTOM)));
        assert!(!skip.skips_transfer(BOTTOM, shown(BOTTOM_SHOWN[0]), false));
    }

    /// Ultra Moon's title: the display's registers only ever name the top buffer whose swap was made, so the game's
    /// other one has to be known from the swap held back, or pictures end between the two screens.
    #[test]
    fn a_buffer_whose_swap_was_held_back_is_still_known_for_the_top_screens() {
        for skipped in [1, 3, 5] {
            let mut skip = FrameSkip::default();
            // the top buffers in the display's registers
            let mut registers = TOP_SHOWN;
            let mut copies = [0; 2];
            for picture in 0..60 {
                if picture == 2 {
                    skip.set(skipped);
                }
                let back = picture % 2;
                for (screen, from, to) in [(1, BOTTOM, BOTTOM_SHOWN[back]), (0, TOP, TOP_SHOWN[back])] {
                    skip.skips_fill(buffer(from));
                    if !skip.skips_transfer(from, shown(to), screen == 0 && registers.contains(&to)) {
                        copies[screen] += 1;
                    }
                }
                for (screen, to) in [(0, TOP_SHOWN[back]), (1, BOTTOM_SHOWN[back])] {
                    skip.swapped(screen, to);
                    if screen == 0 && !skip.holds_no_picture(to) {
                        registers = [to; 2];
                    }
                }
            }
            assert_eq!(copies[0], copies[1], "{skipped} left out: both screens are in every picture");
            assert!(copies[0] < 40, "{skipped} left out: {copies:?}");
        }
    }

    /// Mario Kart 7 in a race: a bottom picture for every second top one, and the top screen shown from some way
    /// into the buffer transferred to.
    #[test]
    fn a_bottom_screen_made_every_other_picture_is_still_drawn() {
        const INTO: u32 = 0x2000;
        for skipped in 1..=5 {
            let mut skip = FrameSkip::default();
            skip.set(skipped);
            let (mut drawn, mut bottoms) = (0, 0);
            for picture in 0..120 {
                let back = picture % 2;
                if back == 0 {
                    skip.skips_draw(buffer(BOTTOM));
                    let to = BOTTOM_SHOWN[picture / 2 % 2];
                    bottoms += u32::from(!skip.skips_transfer(BOTTOM, shown(to), false));
                    skip.swapped(1, to);
                }
                skip.skips_draw(buffer(TOP));
                let left_out = skip.skips_transfer(TOP, shown(TOP_SHOWN[back]), false);
                assert_eq!(skip.holds_no_picture(TOP_SHOWN[back] + INTO), left_out);
                drawn += u32::from(!left_out);
                skip.swapped(0, TOP_SHOWN[back] + INTO);
            }
            assert!(bottoms >= 120 / (skipped + 3), "{skipped} left out: {bottoms} bottom pictures");
            assert!(drawn <= 80, "{skipped} left out: {drawn} of 120 drawn");
        }
    }

    #[test]
    fn a_bottom_screen_no_longer_made_does_not_stop_the_skipping() {
        let mut skip = FrameSkip::default();
        skip.swapped(1, BOTTOM_SHOWN[0]);
        skip.set(1);
        skip.swapped(0, TOP_SHOWN[0]);
        assert!(skip.skips_draw(buffer(BOTTOM)) && skip.skips_transfer(BOTTOM, shown(BOTTOM_SHOWN[0]), false));
        let left_out = (0..20).filter(|_| { skip.swapped(0, TOP_SHOWN[0]); skip.skipping() }).count();
        assert!(left_out >= 8, "{left_out} of 20 left out");
    }
}

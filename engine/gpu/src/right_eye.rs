//! The right eye's draws left out while nothing shows the right eye.
//!
//! Some games draw a whole second picture for the right eye every frame even with the 3D slider at 0 (Animal
//! Crossing: New Leaf, Mario Kart 7, New Super Mario Bros. 2: half of their top screen's draws). With the right eye
//! not shown its display transfer is already left out (Gpu::display_transfer), so its draws only cost time.
//!
//! A picture is what the game draws between two display transfers. The right eye's is told apart by the way such a
//! game makes it: the picture starts with a draw sized for the top screen, into the same colour buffer the last left
//! eye's picture was drawn into, and its transfer goes to a buffer the top screen was given for its right eye. That
//! is learnt over a few pictures before any draw is left out. A picture taken for the right eye's that goes to the
//! left eye, or that draws the bottom screen too, pauses the skipping until the pattern comes back; when it keeps
//! breaking soon after, it stays off for the run. Games that send the left picture again to the right eye (Kirby
//! Triple Deluxe and Planet Robobot, Fire Emblem Echoes) draw nothing for it and are untouched. The approach is Pocket
//! Native's (github.com/whovian64/pocket-native, MIT, engine/gpu/src/lib.rs `skips`, `right_eye_off`).

use std::ops::Range;

/// a screen's buffer, by what the game gave it to
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shown {
    Left,
    Right,
    Bottom,
}

/// what a picture's draws were sized for, from the viewport: the screens are 400 and 320 lines tall
const TOP: u8 = 1;
const BOTTOM: u8 = 2;
const TOP_LINES: f32 = 400.0;
const BOTTOM_LINES: f32 = 320.0;

#[derive(Default)]
pub(crate) struct RightEye {
    /// the buffers the screens were given lately, newest last: a game cycles up to three per eye and screen
    given: Vec<(Shown, Range<u32>)>,
    /// a draw came since the last display transfer
    drawing: bool,
    /// TOP and BOTTOM, by the draws of the picture being made
    drawn: u8,
    /// the colour buffer of the picture being made: its first draw's, or its first one sized for the top screen
    target: u32,
    /// a picture went to a right eye's buffer since the start
    stereo: bool,
    /// the colour buffer the last left eye's picture was drawn into
    left_eye: Option<u32>,
    /// the picture being made looks like the right eye's
    candidate: bool,
    /// right eye's pictures seen in a row as expected
    seen: u32,
    /// times the pattern broke before it had held for long
    short: u32,
    /// the pattern kept breaking: off for the run
    wrong: bool,
    /// the picture being made is the right eye's and left undrawn
    skipping: bool,
    /// a draw into `target` was left out since its last transfer: the buffer holds no whole picture
    left_out: bool,
}

impl RightEye {
    /// pictures that must go to the right eye as expected before its draws are left out
    const LEARN: u32 = 4;
    /// a pattern that held this many pictures before it broke does not count towards turning it off
    const LONG: u32 = 60;
    /// breaks after short runs that turn it off for the run
    const BREAKS: u32 = 3;
    /// buffers remembered across both screens
    const GIVEN: usize = 16;

    /// The game gave a screen a buffer (gsp::SetBufferSwap): `left` and `right` for the top screen (`top`), the
    /// bottom screen's in `left`. `bytes` is how much of memory the screen shows from it.
    pub(crate) fn given(&mut self, top: bool, left: u32, right: u32, bytes: u32) {
        let mut give = |shown: Shown, start: u32| {
            if start == 0 {
                return;
            }
            self.given.retain(|(_, range)| range.start != start);
            self.given.push((shown, start..start.saturating_add(bytes)));
            if self.given.len() > Self::GIVEN {
                self.given.remove(0);
            }
        };
        if top {
            give(Shown::Left, left);
            // a game without a picture for the right eye gives it the left one's buffer
            if right != left {
                give(Shown::Right, right);
            }
        } else {
            give(Shown::Bottom, left);
        }
    }

    /// Whether a draw into the colour buffer at `target` (translated) with a viewport `lines` tall is left out.
    /// `unshown`: nothing shows the right eye now, so its pictures can go undrawn.
    pub(crate) fn skips_draw(&mut self, target: u32, lines: f32, unshown: bool) -> bool {
        let sized = if lines == TOP_LINES {
            TOP
        } else if lines == BOTTOM_LINES {
            BOTTOM
        } else {
            0
        };
        if !self.drawing {
            self.drawing = true;
            self.left_out = false;
            self.drawn = sized;
            self.target = target;
            self.candidate = sized == TOP && self.stereo && !self.wrong && self.left_eye == Some(target);
            self.skipping = self.candidate && self.seen >= Self::LEARN;
            if sized == TOP {
                self.left_eye = None;
            }
        } else if self.drawn | sized != self.drawn {
            // a game can draw passes of other sizes first (shadows): the picture's buffer is its top screen's
            if self.drawn == 0 && sized == TOP {
                self.target = target;
            }
            self.drawn |= sized;
            if self.drawn == TOP | BOTTOM {
                if self.candidate {
                    self.break_pattern("a picture taken for the right eye's drew the bottom screen too");
                }
                self.skipping = false;
            }
        }
        let skip = self.skipping && unshown;
        self.left_out |= skip;
        skip
    }

    /// A display transfer from `input` (translated) into `output` (untranslated) ends the picture. True when draws of
    /// the buffer it reads were left out and it turned out to go to the left eye: the transfer must be left out too,
    /// the buffer holds no whole picture.
    pub(crate) fn transferred(&mut self, input: u32, output: Range<u32>) -> bool {
        self.drawing = false;
        self.skipping = false;
        let drawn_here = self.target == input;
        let shown = self.shown_on(&output);
        if !matches!(shown, Some(Shown::Left | Shown::Right)) {
            return false;
        }
        let right = shown == Some(Shown::Right);
        let left_undrawn = drawn_here && std::mem::take(&mut self.left_out);
        if self.candidate && drawn_here {
            if !right {
                self.break_pattern("a picture taken for the right eye's went to the left eye");
            } else if self.drawn == TOP {
                self.seen = self.seen.saturating_add(1);
                if self.seen == Self::LEARN {
                    log::info!("right eye: drawn into the left eye's buffer and sent to its own, its draws are left out while it is not shown");
                }
            }
        }
        if right {
            self.stereo = true;
        } else if drawn_here {
            self.left_eye = Some(self.target);
        }
        left_undrawn && !right
    }

    /// the screen buffer `output` overlaps most, of those given lately, the newest of those that tie: a game can
    /// start a transfer a few lines before the buffer (Animal Crossing: New Leaf, 16)
    fn shown_on(&self, output: &Range<u32>) -> Option<Shown> {
        let mut best: Option<(u32, Shown)> = None;
        for (shown, range) in &self.given {
            let overlap = range.end.min(output.end).saturating_sub(range.start.max(output.start));
            if overlap > 0 && best.is_none_or(|(most, _)| overlap >= most) {
                best = Some((overlap, *shown));
            }
        }
        best.map(|(_, shown)| shown)
    }

    fn break_pattern(&mut self, why: &str) {
        self.candidate = false;
        if self.wrong {
            return;
        }
        if self.seen < Self::LONG {
            self.short += 1;
        }
        if self.short < Self::BREAKS {
            log::info!("right eye: skipping paused after {} pictures, {why}", self.seen);
            self.seen = 0;
        } else {
            log::info!("right eye: skipping off for this run, {why}");
            self.wrong = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RightEye, BOTTOM_LINES, TOP_LINES};
    use std::ops::Range;

    const DRAWN: u32 = 0x1800_0000;
    const LEFT: u32 = 0x2000_0000;
    const RIGHT: u32 = 0x2010_0000;
    const BOTTOM: u32 = 0x2020_0000;
    const SIZE: u32 = 0x3_2000;

    fn output(start: u32) -> Range<u32> {
        // as Animal Crossing sends it, 16 lines of 512 bytes before the buffer
        start - 0x2000..start - 0x2000 + SIZE
    }

    fn eye() -> RightEye {
        let mut eye = RightEye::default();
        eye.given(true, LEFT, RIGHT, SIZE);
        eye.given(false, BOTTOM, 0, SIZE);
        eye
    }

    /// one picture: `draws` draws sized `lines` into DRAWN, then its transfer; how many were left out
    fn picture(eye: &mut RightEye, draws: u32, lines: f32, to: u32, unshown: bool) -> u32 {
        let skipped = (0..draws).filter(|_| eye.skips_draw(DRAWN, lines, unshown)).count() as u32;
        let left_out = eye.transferred(DRAWN, output(to));
        // only a picture left undrawn that went to the left eye has its transfer left out
        assert_eq!(left_out, skipped > 0 && to == LEFT);
        skipped
    }

    /// a frame of a game that draws both eyes into one buffer, and the bottom screen
    fn frame(eye: &mut RightEye, unshown: bool) -> u32 {
        picture(eye, 10, TOP_LINES, LEFT, unshown);
        let right = picture(eye, 10, TOP_LINES, RIGHT, unshown);
        picture(eye, 3, BOTTOM_LINES, BOTTOM, unshown);
        right
    }

    #[test]
    fn the_right_eyes_draws_are_left_out_once_learnt_and_never_the_left_eyes() {
        let mut eye = eye();
        let skipped: Vec<u32> = (0..8).map(|_| frame(&mut eye, true)).collect();
        // the first frame finds the stereo pictures, four more learn the pattern
        assert_eq!(skipped, [0, 0, 0, 0, 0, 10, 10, 10]);
    }

    #[test]
    fn nothing_is_left_out_while_the_right_eye_is_shown() {
        let mut eye = eye();
        assert!((0..8).all(|_| frame(&mut eye, false) == 0));
        // and it is left out at once when the 3D goes off
        assert_eq!(frame(&mut eye, true), 10);
    }

    #[test]
    fn a_game_that_sends_the_left_picture_again_is_untouched() {
        let mut eye = eye();
        for _ in 0..8 {
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
            assert!(!eye.transferred(DRAWN, output(RIGHT)));
        }
    }

    #[test]
    fn a_game_without_a_right_eye_buffer_is_untouched() {
        let mut eye = RightEye::default();
        eye.given(true, LEFT, LEFT, SIZE);
        for _ in 0..8 {
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
            assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 0);
        }
    }

    #[test]
    fn a_miss_pauses_the_skipping_until_the_pattern_holds_again() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        // a second picture that goes to the left eye instead: undrawn, so its transfer is left out
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        assert_eq!(picture(&mut eye, 10, TOP_LINES, LEFT, true), 10);
        assert!(!eye.wrong);
        let skipped: Vec<u32> = (0..6).map(|_| frame(&mut eye, true)).collect();
        assert_eq!(skipped, [0, 0, 0, 0, 10, 10]);
    }

    #[test]
    fn misses_soon_after_each_other_turn_it_off_and_long_runs_do_not_count() {
        let mut eye = eye();
        for _ in 0..3 {
            (0..RightEye::LEARN + 1).for_each(|_| _ = frame(&mut eye, true));
            picture(&mut eye, 10, TOP_LINES, LEFT, true);
            picture(&mut eye, 10, TOP_LINES, LEFT, true);
        }
        assert!(eye.wrong);
        assert!((0..70).all(|_| frame(&mut eye, true) == 0));

        let mut long = self::eye();
        for _ in 0..3 {
            (0..RightEye::LONG + 5).for_each(|_| _ = frame(&mut long, true));
            picture(&mut long, 10, TOP_LINES, LEFT, true);
            picture(&mut long, 10, TOP_LINES, LEFT, true);
        }
        assert!(!long.wrong);
    }

    #[test]
    fn a_right_eye_picture_that_draws_the_bottom_screen_too_is_drawn_from_there() {
        let mut eye = eye();
        (0..8).for_each(|_| _ = frame(&mut eye, true));
        picture(&mut eye, 10, TOP_LINES, LEFT, true);
        let skipped_top = (0..10).filter(|_| eye.skips_draw(DRAWN, TOP_LINES, true)).count();
        let skipped_bottom = (0..3).filter(|_| eye.skips_draw(DRAWN, BOTTOM_LINES, true)).count();
        assert_eq!((skipped_top, skipped_bottom), (10, 0));
        // the bottom screen's own buffer goes first, then the top's, half drawn, to the left eye: left out
        assert!(!eye.transferred(0x1810_0000, output(BOTTOM)));
        assert!(eye.transferred(DRAWN, output(LEFT)));
    }

    #[test]
    fn a_right_eye_picture_that_starts_with_another_pass_is_drawn() {
        // known limit, as in Pocket Native: the picture is judged at its first draw
        let mut eye = eye();
        let mut pass_then = |eye: &mut RightEye, to: u32| {
            let pass = eye.skips_draw(0x1900_0000, 256.0, true);
            picture(eye, 10, TOP_LINES, to, true) + pass as u32
        };
        let skipped: Vec<u32> = (0..8).map(|_| pass_then(&mut eye, LEFT) + pass_then(&mut eye, RIGHT)).collect();
        assert!(skipped.iter().all(|&count| count == 0));
    }
}

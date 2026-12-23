//! The bottom screen drawn as its buttons alone, on transparency, for a frontend that shows pieces
//! of it over the top screen (ORAS's one-screen battle buttons). Nothing new is drawn: the
//! title's own draws make the picture, with three changes while the layer is on, to the draws into
//! the buffer the bottom screen's picture comes from:
//!
//! - a background draw (an opaque texture, ETC1 or RGB, or a pattern repeated across the screen)
//!   clears what it covers to transparent black when it comes before any button, and draws nothing
//!   after one, so a background laid over part of the screen later does not wipe a button;
//! - a button's draw that blends its colour by its alpha (the usual SRC_ALPHA, 1 - SRC_ALPHA) also
//!   adds up its alpha the way "over" does (ONE, 1 - SRC_ALPHA), so the buffer ends up holding the
//!   buttons premultiplied by their coverage, which is what the presenter blends;
//! - the display transfer of that buffer to the screen keeps the alpha it would drop for an RGB
//!   screen buffer (the GPU's copy alone; the console's memory gets the usual bytes).
//!
//! Which buffer is the bottom screen's: the input of the last display transfer to a 240x320
//! linear output, the bottom screen's own shape (the top one's is 240x400). The layer is for one
//! title's screens a frontend knows; it is never on unless asked.

use crate::registers::*;

/// a draw's part in the bottom screen's picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// behind the buttons: an opaque texture or a repeated pattern.
    Background,
    /// a button, a letter, an icon: anything else.
    Button,
}

/// PICA texture formats with no alpha: RGB8, RGB565, ETC1.
const OPAQUE_FORMATS: [u32; 3] = [0x1, 0x3, 0xC];
/// the wrap mode that repeats a texture, in each of the parameter register's wrap fields.
const WRAP_REPEAT: u32 = 2;
/// blend factors (a clear writes all four as zero, ZERO).
const ONE: u32 = 1;
const SRC_ALPHA: u32 = 6;
const ONE_MINUS_SRC_ALPHA: u32 = 7;
/// the colour operation register's blend mode, bits 8-15: 1 blends, 0 uses the logic op.
const BLEND_MODE: u32 = 0x0000_FF00;
const BLENDING: u32 = 0x0000_0100;
/// the depth and colour mask register's colour write bits (RGBA, 8-11) and depth write bit (12).
const WRITES: u32 = 0x0000_1F00;

/// what a draw is to the bottom screen's picture, from the texture unit 0 it samples.
pub(crate) fn role(registers: &[u32]) -> Role {
    let textured = registers[REG_TEXTURE_CONFIG] & 1 != 0;
    if !textured {
        return Role::Button;
    }
    let format = registers[REG_TEXTURE0_FORMAT] & 0xF;
    let parameters = registers[REG_TEXTURE0_PARAMETERS];
    let repeated = (parameters >> 8) & 7 == WRAP_REPEAT || (parameters >> 12) & 7 == WRAP_REPEAT;
    if OPAQUE_FORMATS.contains(&format) || repeated {
        Role::Background
    } else {
        Role::Button
    }
}

/// the registers a patch changes, to put back after the draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Saved {
    blend: u32,
    operation: u32,
    mask: u32,
}

/// changes the registers for a draw into the bottom screen's buffer while the layer is on, as the
/// module says, and gives back what to restore. drew_button says whether a button came before it
/// in this picture, and is set when this one is a button.
pub(crate) fn patch(registers: &mut [u32], drew_button: &mut bool) -> Saved {
    let saved = Saved {
        blend: registers[REG_BLEND_FUNC],
        operation: registers[REG_COLOR_OPERATION],
        mask: registers[REG_DEPTH_COLOR_MASK],
    };
    let blending = saved.operation & BLEND_MODE == BLENDING;
    match role(registers) {
        Role::Background if !*drew_button => {
            // ZERO for all four factors, added: transparent black where it covers
            registers[REG_COLOR_OPERATION] = (saved.operation & !BLEND_MODE) | BLENDING;
            registers[REG_BLEND_FUNC] = 0;
        }
        Role::Background => registers[REG_DEPTH_COLOR_MASK] = saved.mask & !WRITES,
        Role::Button => {
            *drew_button = true;
            let factor = |shift: u32| (saved.blend >> shift) & 0xF;
            if blending && factor(16) == SRC_ALPHA && factor(20) == ONE_MINUS_SRC_ALPHA {
                // alpha added up as "over" does, its equation an addition
                // the colour's equation and factors kept (bits 0-2, 16-23), the alpha's replaced
                registers[REG_BLEND_FUNC] = (saved.blend & 0x00FF_F8FF) | (ONE << 24) | (ONE_MINUS_SRC_ALPHA << 28);
            }
        }
    }
    saved
}

/// puts back what patch changed.
pub(crate) fn restore(registers: &mut [u32], saved: Saved) {
    registers[REG_BLEND_FUNC] = saved.blend;
    registers[REG_COLOR_OPERATION] = saved.operation;
    registers[REG_DEPTH_COLOR_MASK] = saved.mask;
}

/// whether a colour buffer drawn at buffer with GPUREG_FRAMEBUFFER_DIMENSIONS dimensions holds
/// target, where a transfer read the bottom screen from: Omega Ruby draws the bottom screen into a
/// buffer taller than it and transfers it from some rows in.
pub(crate) fn holds(buffer: u32, dimensions: u32, target: u32) -> bool {
    // RGBA8, the widest colour format, four bytes a pixel
    let bytes = pixels(dimensions) * 4;
    target.wrapping_sub(buffer) < bytes
}

/// the pixels of a buffer with GPUREG_FRAMEBUFFER_DIMENSIONS dimensions.
pub(crate) fn pixels(dimensions: u32) -> u32 {
    let (width, height) = (dimensions & 0x7FF, ((dimensions >> 12) & 0x3FF) + 1);
    width * height
}

/// whether a draw's viewport is the bottom screen's, 240 by 320 as the buffer lies (turned a
/// quarter); Omega Ruby draws some of the top screen's 2D into the same buffer, 240 by 400.
pub(crate) fn bottom_shaped(width: f32, height: f32) -> bool {
    (width - 240.0).abs() < 0.5 && (height - 320.0).abs() < 0.5
}

/// the scale the bottom screen is drawn at with the half_res_bottom setting on, half the whole
/// scale, where that is whole and smaller: at 2x, 4x, 6x and 8x. at the odd ones the setting does nothing.
pub fn bottom_scale(scale: u32, half_res_bottom: bool) -> Option<u32> {
    (half_res_bottom && scale.is_multiple_of(2)).then_some(scale / 2)
}

/// whether a display transfer's output is shaped like the bottom screen's buffer.
pub(crate) fn feeds_bottom_screen(output_width: u32, output_height: u32, output_tiled: bool) -> bool {
    !output_tiled && output_width == 240 && output_height == 320
}

/// the layer's state, kept by the GPU.
#[derive(Debug, Default)]
pub(crate) struct BottomLayer {
    /// asked for by the frontend.
    pub(crate) on: bool,
    /// where the last transfer to the bottom screen read from, inside the buffer its draws name.
    pub(crate) target: Option<u32>,
    /// a button was drawn into it since its last transfer.
    pub(crate) drew_button: bool,
    /// a draw into it was patched since its last transfer.
    pub(crate) patched: bool,
    /// its last transfer showed a picture drawn wholly as the layer, alpha kept.
    pub(crate) ready: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(format: u32, parameters: u32) -> Vec<u32> {
        let mut registers = vec![0u32; 0x300];
        registers[REG_TEXTURE_CONFIG] = 1;
        registers[REG_TEXTURE0_FORMAT] = format;
        registers[REG_TEXTURE0_PARAMETERS] = parameters;
        registers[REG_COLOR_OPERATION] = 0x00E4_0100;
        registers[REG_BLEND_FUNC] = 0x7676_0000;
        registers[REG_DEPTH_COLOR_MASK] = 0x1F41;
        registers
    }

    /// the draws seen into Omega Ruby's bottom screen at the battle's command menu and move list
    /// (2026-12-02): ETC1 pictures and a repeated RGBA4 halftone behind; RGBA8 buttons, the FIGHT
    /// burst mirrored, A4 letters, RGBA4 type icons, ETC1A4 bars in front.
    #[test]
    fn backgrounds_are_opaque_or_repeated_and_the_rest_are_buttons() {
        assert_eq!(role(&draw(0xC, 0)), Role::Background);
        assert_eq!(role(&draw(0x4, 0x2200)), Role::Background);
        assert_eq!(role(&draw(0x0, 0)), Role::Button);
        assert_eq!(role(&draw(0x0, 0x3000)), Role::Button); // mirrored
        assert_eq!(role(&draw(0x0, 0x3300)), Role::Button);
        assert_eq!(role(&draw(0xB, 0)), Role::Button);
        assert_eq!(role(&draw(0xD, 0)), Role::Button);
        let mut untextured = draw(0xC, 0);
        untextured[REG_TEXTURE_CONFIG] = 0;
        assert_eq!(role(&untextured), Role::Button);
    }

    #[test]
    fn a_background_clears_before_any_button_and_is_left_out_after_one() {
        let mut drew = false;
        let mut first = draw(0xC, 0);
        let saved = patch(&mut first, &mut drew);
        assert_eq!(first[REG_BLEND_FUNC], 0);
        assert_eq!(first[REG_COLOR_OPERATION] & BLEND_MODE, BLENDING);
        assert!(!drew);
        let mut button = draw(0x0, 0);
        patch(&mut button, &mut drew);
        assert!(drew);
        // colour as the title blends it, alpha added up
        assert_eq!(button[REG_BLEND_FUNC], 0x7176_0000);
        let mut late = draw(0x4, 0x2200);
        patch(&mut late, &mut drew);
        assert_eq!(late[REG_DEPTH_COLOR_MASK] & WRITES, 0);
        assert_eq!(late[REG_BLEND_FUNC], 0x7676_0000);
        restore(&mut first, saved);
        assert_eq!(first, draw(0xC, 0));
    }

    #[test]
    fn other_blends_and_logic_ops_are_left_as_they_are() {
        let mut drew = false;
        let mut additive = draw(0x0, 0);
        additive[REG_BLEND_FUNC] = 0x7616_0000; // SRC_ALPHA, ONE
        patch(&mut additive, &mut drew);
        assert_eq!(additive[REG_BLEND_FUNC], 0x7616_0000);
        let mut logic = draw(0x0, 0);
        logic[REG_COLOR_OPERATION] = 0x00E4_0000;
        patch(&mut logic, &mut drew);
        assert_eq!(logic[REG_BLEND_FUNC], 0x7676_0000);
    }

    /// Omega Ruby's command menu: drawn into 0x18070800, transferred from 0x180A0800, 192 rows in.
    #[test]
    fn a_buffer_holds_the_rows_a_transfer_reads_from_it() {
        let dimensions = 256 | (511 << 12);
        assert!(holds(0x1F07_0800, dimensions, 0x1F0A_0800));
        assert!(holds(0x1F07_0800, dimensions, 0x1F07_0800));
        assert!(!holds(0x1F07_0800, dimensions, 0x1F07_0800 + 256 * 512 * 4));
        assert!(!holds(0x1F07_0800, dimensions, 0x1F07_0000));
    }

    #[test]
    fn the_bottom_screens_buffer_is_240_by_320_and_linear() {
        assert!(bottom_shaped(240.0, 320.0));
        assert!(!bottom_shaped(240.0, 400.0));
        assert!(feeds_bottom_screen(240, 320, false));
        assert!(!feeds_bottom_screen(240, 400, false));
        assert!(!feeds_bottom_screen(240, 320, true));
    }

    #[test]
    fn the_bottom_screen_halves_at_the_even_scales_alone() {
        for scale in [2, 4, 6, 8] {
            assert_eq!(bottom_scale(scale, true), Some(scale / 2));
        }
        for scale in [1, 3, 5, 7] {
            assert_eq!(bottom_scale(scale, true), None, "{scale}x stays whole");
        }
        for scale in 1..=8 {
            assert_eq!(bottom_scale(scale, false), None, "off at {scale}x");
        }
    }
}

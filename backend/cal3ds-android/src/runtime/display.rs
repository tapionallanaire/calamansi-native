// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-android-runtime`: refresh rates of the displays (`RefreshRateUtil`).
//!
//! The activity asks for the mode (`preferredDisplayModeId`), from Android 11 on, and passes the rates of the modes that
//! have the resolution of the current one.

use cal3ds_api::host::Display;
use cal3ds_vulkan::front_buffer::set_display_rates;

/// The display mode to ask for while a game shows: 60 Hz, or a multiple for a mod that draws more. At 60 Hz a 120 Hz
/// screen would show only every other image of those. It is the rate nearest to that, one at or above it if there is one.
pub fn pick_refresh_rate(modes: &[f32], refresh_multiplier: u32) -> Option<f32> {
    let wanted = 60.0 * refresh_multiplier.max(1) as f32;
    let nearest = |lowest: f32| {
        let modes = modes.iter().copied().filter(|&rate| rate >= lowest);
        modes.min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
    };
    nearest(wanted - 0.5).or_else(|| nearest(f32::MIN))
}

/// The mode for the other screens of the app: the highest the user allows, or 60 Hz where a game is about to start.
///
/// Since Android 15 the system runs apps that count as games at 60 Hz, whatever rate the user has set. The highest here
/// is not always the highest that the display can do, but the one chosen in the system settings.
pub fn menu_refresh_rate(modes: &[f32], sixty: bool) -> Option<f32> {
    if sixty { modes.iter().copied().find(|&rate| rate == 60.0) } else { highest(modes) }
}
fn highest(modes: &[f32]) -> Option<f32> {
    modes.iter().copied().max_by(f32::total_cmp)
}

/// Tells the frame pacer what the display does. Again after each change of the mode, and when the activity comes back.
/// `active` is `None` for a second display that is gone, or a hidden one that only stands in for it.
pub fn report_display(display: Display, active: Option<f32>, modes: &[f32]) {
    let (active, most) = rates(active, modes);
    set_display_rates(active, most, display == Display::Secondary);
}
fn rates(active: Option<f32>, modes: &[f32]) -> (f32, f32) {
    active.map_or((0.0, 0.0), |active| (active, highest(modes).unwrap_or(active)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_for_a_game() {
        let modes = [60.0, 90.0, 120.0, 144.0];
        assert_eq!(pick_refresh_rate(&modes, 1), Some(60.0));
        assert_eq!(pick_refresh_rate(&modes, 0), Some(60.0));
        assert_eq!(pick_refresh_rate(&modes, 2), Some(120.0));
        // One above comes before a nearer one below.
        assert_eq!(pick_refresh_rate(&[50.0, 90.0], 1), Some(90.0));
        // A little less than asked for is what displays call 60 Hz.
        assert_eq!(pick_refresh_rate(&[59.94, 72.0], 1), Some(59.94));
        // The panel of the AYN Thor.
        assert_eq!(pick_refresh_rate(&[117.86, 60.0], 2), Some(117.86));
        assert_eq!(pick_refresh_rate(&[117.86, 60.0], 1), Some(60.0));
        assert_eq!(pick_refresh_rate(&[30.0, 48.0], 2), Some(48.0));
        assert_eq!(pick_refresh_rate(&[], 1), None);
    }

    #[test]
    fn mode_for_the_menus() {
        assert_eq!(menu_refresh_rate(&[60.0, 120.0, 90.0], false), Some(120.0));
        assert_eq!(menu_refresh_rate(&[120.0, 60.0], true), Some(60.0));
        assert_eq!(menu_refresh_rate(&[59.94, 120.0], true), None, "the mode stays as it is then");
        assert_eq!(menu_refresh_rate(&[], false), None);
    }

    #[test]
    fn what_the_pacer_hears() {
        assert_eq!(rates(Some(60.0), &[60.0, 120.0]), (60.0, 120.0));
        assert_eq!(rates(Some(60.0), &[]), (60.0, 60.0));
        assert_eq!(rates(None, &[60.0]), (0.0, 0.0));
    }
}

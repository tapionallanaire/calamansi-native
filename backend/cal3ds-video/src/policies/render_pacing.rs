// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: games that render ahead of the display.

use cal3ds_api::PAddr;

/// Paces games that do not wait for the VBlank to one picture per VBlank.
///
/// Luigi's Mansion 2 renders into one of several buffers as fast as the modelled GPU gets done and shows the newest at
/// each VBlank: 4 pictures per 3 VBlanks. The end of a second picture for the top screen within a period is held until
/// the VBlank, but only once the game has kept doing it. A Link Between Worlds has a short burst after the dream at its
/// start, which must not be slowed down.
#[derive(Clone, Debug, Default)]
pub struct RenderPacing {
    /// Buffers that the top screen showed.
    shown: [PAddr; 4],
    next_shown: usize,
    /// Buffer that got a picture in this period.
    filled: Option<PAddr>,
    /// Buffer whose picture is held, and the delay of the interrupt that tells the game about it.
    held: Option<(PAddr, u64)>,
    /// Bit per period, newest lowest: a second picture was done in it.
    ahead: u32,
    ahead_now: bool,
    reported: bool,
    /// Bytes per row of the top screen, as the game set it last.
    pub stride: u32,
}
impl RenderPacing {
    /// Periods of the last 32 with a second picture, from which on the game is held.
    pub const PERIODS_AHEAD: u32 = 4;

    /// The top screen shows this buffer (left eye).
    pub fn note_shown(&mut self, left: PAddr) {
        if !left.is_null() && !self.shown.contains(&left) {
            self.shown[self.next_shown % self.shown.len()] = left;
            self.next_shown += 1;
        }
    }
    /// The buffer of the top screen that a transfer writes to. `buffer_size` is the size of each of them.
    pub fn shown_target(&self, output: PAddr, extent: u32, buffer_size: u32) -> Option<PAddr> {
        if output.is_null() {
            return None;
        }
        let hit = |buffer: &PAddr| {
            !buffer.is_null() && output < buffer.offset(buffer_size) && *buffer < output.offset(extent)
        };
        self.shown.into_iter().rfind(hit)
    }

    /// Whether the transfer that is done is to be told to the game at the VBlank only: [`Self::hold`] follows, else
    /// [`Self::note_filled`].
    pub fn should_hold(&mut self, target: Option<PAddr>) -> bool {
        if target.is_none() || self.filled.is_none() || self.filled == target || self.held.is_some() {
            return false;
        }
        self.ahead_now = true;
        self.ahead.count_ones() >= Self::PERIODS_AHEAD
    }
    pub fn hold(&mut self, target: PAddr, delay: u64) {
        self.held = Some((target, delay));
    }
    pub fn note_filled(&mut self, target: Option<PAddr>) {
        self.filled = target.or(self.filled);
    }
    /// `true` the first time, for the log.
    pub fn mark_reported(&mut self) -> bool {
        !std::mem::replace(&mut self.reported, true)
    }

    /// At the VBlank. Then comes [`Self::release_held`], or [`Self::clear_filled`] if nothing was held: the picture that
    /// was held is the first one of the new period.
    pub fn end_period(&mut self) {
        self.ahead = self.ahead << 1 | u32::from(std::mem::take(&mut self.ahead_now));
    }
    pub fn has_held(&self) -> bool {
        self.held.is_some()
    }
    /// Lets the held transfer go. The caller raises its interrupt with this delay.
    pub fn release_held(&mut self) -> Option<u64> {
        let (target, delay) = self.held.take()?;
        self.filled = Some(target);
        Some(delay)
    }
    pub fn clear_filled(&mut self) {
        self.filled = None;
    }

    /// After a change of the settings or of the state, if no transfer is held.
    pub fn reset_transient(&mut self) {
        if self.held.is_none() {
            (self.filled, self.ahead, self.ahead_now) = (None, 0, false);
        }
    }
}

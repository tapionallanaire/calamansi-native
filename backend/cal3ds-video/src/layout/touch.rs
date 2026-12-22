// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-frontend-surface`: the touch screen as the windows of both displays set it and `hid` reads it.

use super::FramebufferLayout;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Default)]
struct Touch {
    now: Option<[u16; 2]>,
    /// Touches that have started.
    presses: u64,
    /// Where the last one was before its end.
    last: [u16; 2],
}

/// One finger, for all windows of the app.
#[derive(Default)]
pub struct TouchState(Mutex<Touch>);

impl TouchState {
    /// A finger comes down at a pixel of the window. `false` if that is not on the touch screen.
    pub fn pressed(&self, layout: &FramebufferLayout, x: u32, y: u32) -> bool {
        let at = layout.touch(x, y, false);
        if at.is_some() {
            self.set(at);
        }
        at.is_some()
    }
    /// The finger moves. It stays on the touch screen, and one that came down elsewhere does nothing.
    pub fn moved(&self, layout: &FramebufferLayout, x: u32, y: u32) {
        let mut touch = self.0.lock();
        if touch.now.is_some()
            && let Some(at) = layout.touch(x, y, true)
        {
            touch.now = Some(at);
        }
    }
    pub fn released(&self) {
        self.set(None);
    }
    /// The touch screen's pixel under the finger, for a caller that has it already, or the end of the touch.
    pub fn set(&self, at: Option<[u16; 2]>) {
        let mut touch = self.0.lock();
        match (touch.now, at) {
            (None, Some(_)) => touch.presses += 1,
            (Some(last), None) => touch.last = last,
            _ => {}
        }
        touch.now = at;
    }
}

/// Reads the state for one consumer. Every read of `hid` has to go through the same reader.
pub struct TouchReader {
    state: Arc<TouchState>,
    seen: u64,
}

impl TouchReader {
    pub fn new(state: Arc<TouchState>) -> Self {
        Self { state, seen: 0 }
    }
    /// The pixel that is touched. A touch that came and went since the last read is seen once.
    pub fn read(&mut self) -> Option<[u16; 2]> {
        let touch = self.state.0.lock();
        let missed = std::mem::replace(&mut self.seen, touch.presses) != touch.presses;
        touch.now.or(missed.then_some(touch.last))
    }
}

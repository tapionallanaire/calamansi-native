//! Standalone 3DS HID input snapshot (buttons, Circle Pad, C-Stick, touchscreen).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CtrButton {
    A = 0,
    B = 1,
    Select = 2,
    Start = 3,
    Right = 4,
    Left = 5,
    Up = 6,
    Down = 7,
    R = 8,
    L = 9,
    X = 10,
    Y = 11,
    Zl = 14,
    Zr = 15,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CtrInputState {
    /// Bitmask indexed by `CtrButton as u32` (matches 3DS HID pad bit layout!).
    pub buttons_mask: u32,
    /// Circle Pad X in `-1.0..=1.0` (left negative, right positive).
    pub stick_x: f32,
    /// Circle Pad Y in `-1.0..=1.0` (down negative, up positive).
    pub stick_y: f32,
    /// C-Stick X/Y in `-1.0..=1.0`.
    pub cstick_x: f32,
    pub cstick_y: f32,
    /// Touchscreen pressed flag + bottom-screen coordinates (`0..320`, `0..240`).
    pub touch_pressed: bool,
    pub touch_x: u16,
    pub touch_y: u16,
}

impl CtrInputState {
    #[inline]
    pub fn pressed(&self, b: CtrButton) -> bool {
        (self.buttons_mask & (1u32 << (b as u32))) != 0
    }
}

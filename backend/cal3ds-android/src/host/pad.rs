// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/input_manager.cpp and features/input/StickDpadSwap.kt. Copyright
// Citra / Azahar Emulator Project contributors.
//! Unit `rf-delta-host-devices`: buttons and sticks as the app sends them, and the swap of the left stick and the D-pad.

use cal3ds_api::host::{InputState, button};

/// The codes of the app (`ButtonType`). The app maps its keys, axes and on-screen controls to them. Those of the single
/// directions of a stick, 714 to 717, 719, 720, 771 and 772, exist in its own settings only, and nothing is bound to
/// them here.
pub mod code {
    pub const A: i32 = 700;
    pub const B: i32 = 701;
    pub const X: i32 = 702;
    pub const Y: i32 = 703;
    pub const START: i32 = 704;
    pub const SELECT: i32 = 705;
    pub const HOME: i32 = 706;
    pub const ZL: i32 = 707;
    pub const ZR: i32 = 708;
    pub const UP: i32 = 709;
    pub const DOWN: i32 = 710;
    pub const LEFT: i32 = 711;
    pub const RIGHT: i32 = 712;
    pub const CIRCLE_PAD: i32 = 713;
    pub const C_STICK: i32 = 718;
    pub const L: i32 = 773;
    pub const R: i32 = 774;
    pub const DEBUG: i32 = 781;
    pub const GPIO14: i32 = 782;
}

fn button_of(code: i32) -> Option<u32> {
    Some(match code {
        code::A => button::A,
        code::B => button::B,
        code::X => button::X,
        code::Y => button::Y,
        code::START => button::START,
        code::SELECT => button::SELECT,
        code::HOME => button::HOME,
        code::ZL => button::ZL,
        code::ZR => button::ZR,
        code::UP => button::UP,
        code::DOWN => button::DOWN,
        code::LEFT => button::LEFT,
        code::RIGHT => button::RIGHT,
        code::L => button::L,
        code::R => button::R,
        code::DEBUG => button::DEBUG,
        code::GPIO14 => button::GPIO14,
        _ => return None,
    })
}

/// How far the stick has to be tilted to press a direction, and to go on holding it.
const PRESS_TILT: f32 = 0.5;
const RELEASE_TILT: f32 = 0.4;
/// Each direction of the D-pad, and where it moves a stick.
const DIRECTIONS: [(u32, [f32; 2]); 4] =
    [(button::UP, [0.0, 1.0]), (button::DOWN, [0.0, -1.0]), (button::LEFT, [-1.0, 0.0]), (button::RIGHT, [1.0, 0.0])];
const DPAD: u32 = button::UP | button::DOWN | button::LEFT | button::RIGHT;

/// D-pad presses from the stick and back, with a gap between press and release. For devices whose left stick is in an
/// uncomfortable place.
#[derive(Default)]
pub struct StickDpadSwap {
    pub on: bool,
    /// Directions that the stick holds down.
    pressed: u32,
}

impl StickDpadSwap {
    /// `input` is what the controller has, without the on-screen controls, which are not swapped. Call it at each change
    /// of the controller: a stick that passed the edge between two calls is not seen.
    pub fn apply(&mut self, input: &mut InputState) {
        if !self.on {
            self.pressed = 0;
            return;
        }
        let stick = input.circle;
        // A diagonal is brought into the circle, so that it is not faster.
        input.circle = into_circle(
            DIRECTIONS
                .iter()
                .filter(|(bit, _)| input.buttons & bit != 0)
                .fold([0.0; 2], |[x, y], (_, [right, up])| [x + right, y + up]),
        );
        let mut pressed = 0;
        for (bit, [right, up]) in DIRECTIONS {
            // Let go of later than pressed, or a stick held at the edge would press over and over.
            let edge = if self.pressed & bit != 0 { RELEASE_TILT } else { PRESS_TILT };
            if stick[0] * right + stick[1] * up > edge {
                pressed |= bit;
            }
        }
        self.pressed = pressed;
        input.buttons = input.buttons & !DPAD | pressed;
    }
    /// The controller went away.
    pub fn reset(&mut self) {
        self.pressed = 0;
    }
}

/// Values from outside: no number is the centre, and nothing is further than the edge.
fn into_circle([x, y]: [f32; 2]) -> [f32; 2] {
    let [x, y] = [x, y].map(|v| if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) });
    let length = (x * x + y * y).sqrt().max(1.0);
    [x / length, y / length]
}

/// One source of buttons and sticks.
#[derive(Default)]
struct Source {
    /// As they were sent. The sticks are not yet in the circle, which the swap would notice in the corners.
    held: InputState,
    /// What the game gets of it.
    shown: InputState,
    /// Pressed since the last read. Presses that are shorter than the time between two reads are seen, too.
    pressed: u32,
}

impl Source {
    fn button(&mut self, code: i32, pressed: bool) -> bool {
        let Some(bit) = button_of(code) else { return false };
        if pressed {
            self.held.buttons |= bit;
        } else {
            self.held.buttons &= !bit;
        }
        true
    }
    fn axis(&mut self, code: i32, x: f32, y: f32) -> bool {
        match code {
            code::CIRCLE_PAD => self.held.circle = [x, y],
            code::C_STICK => self.held.c_stick = [x, y],
            _ => return false,
        }
        true
    }
    fn update(&mut self, swap: Option<&mut StickDpadSwap>) {
        let mut next = self.held;
        if let Some(swap) = swap {
            swap.apply(&mut next);
        }
        next.circle = into_circle(next.circle);
        next.c_stick = into_circle(next.c_stick);
        self.pressed |= next.buttons & !self.shown.buttons;
        self.shown = next;
    }
    fn read(&mut self) -> InputState {
        InputState { buttons: self.shown.buttons | std::mem::take(&mut self.pressed), ..self.shown }
    }
}

/// The controls on the screen and the controller.
///
/// In the C++ both write to the same button, and the one that changed last wins. Here a button is held as long as one of
/// them holds it.
#[derive(Default)]
pub struct Pad {
    screen: Source,
    controller: Source,
    swap: StickDpadSwap,
}

impl Pad {
    pub fn button(&mut self, code: i32, pressed: bool) -> bool {
        let bound = self.screen.button(code, pressed);
        self.screen.update(None);
        bound
    }
    pub fn axis(&mut self, code: i32, x: f32, y: f32) -> bool {
        let bound = self.screen.axis(code, x, y);
        self.screen.update(None);
        bound
    }
    pub fn controller_button(&mut self, code: i32, pressed: bool) -> bool {
        let bound = self.controller.button(code, pressed);
        self.controller.update(Some(&mut self.swap));
        bound
    }
    pub fn controller_axis(&mut self, code: i32, x: f32, y: f32) -> bool {
        let bound = self.controller.axis(code, x, y);
        self.controller.update(Some(&mut self.swap));
        bound
    }
    /// What is held is let go of there and held here instead.
    pub fn set_swapped(&mut self, on: bool) {
        self.swap.on = on;
        self.controller.update(Some(&mut self.swap));
    }
    pub fn controller_gone(&mut self) {
        self.controller.held = InputState::default();
        self.swap.reset();
        self.controller.update(Some(&mut self.swap));
    }

    /// Adds both to `input`, and forgets the short presses.
    pub fn read_into(&mut self, input: &mut InputState) {
        for source in [self.screen.read(), self.controller.read()] {
            input.buttons |= source.buttons;
            input.circle = further(input.circle, source.circle);
            input.c_stick = further(input.c_stick, source.c_stick);
        }
    }
}

/// The stick that is tilted more: one at rest does not hold the other back.
fn further(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    let length = |[x, y]: [f32; 2]| x * x + y * y;
    if length(b) > length(a) { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pad: &mut Pad) -> InputState {
        let mut input = InputState::default();
        pad.read_into(&mut input);
        input
    }

    #[test]
    fn codes_of_the_app() {
        // `ButtonType` and `default_buttons` of the C++, in the order of the bits.
        let codes = [700, 701, 702, 703, 709, 710, 711, 712, 773, 774, 704, 705, 781, 782, 707, 708, 706];
        for (bit, code) in codes.into_iter().enumerate() {
            let mut pad = Pad::default();
            assert!(pad.button(code, true));
            assert_eq!(read(&mut pad).buttons, 1 << bit, "{code}");
            assert!(pad.button(code, false));
            assert_eq!(read(&mut pad).buttons, 0);
        }
        let mut pad = Pad::default();
        for code in (0..1000).filter(|code| !codes.contains(code)) {
            assert!(!pad.button(code, true) && !pad.controller_button(code, true), "{code}");
            assert_eq!(pad.axis(code, 1.0, 0.0), code == 713 || code == 718);
        }
        assert_eq!(read(&mut pad).buttons, 0);
    }

    #[test]
    fn a_short_press_is_seen_once() {
        let mut pad = Pad::default();
        pad.button(code::A, true);
        pad.button(code::A, false);
        pad.controller_button(code::B, true);
        pad.controller_button(code::B, false);
        assert_eq!(read(&mut pad).buttons, button::A | button::B);
        assert_eq!(read(&mut pad).buttons, 0);
        pad.button(code::A, true);
        assert_eq!([read(&mut pad).buttons, read(&mut pad).buttons], [button::A; 2]);
        pad.button(code::A, false);
        assert_eq!(read(&mut pad).buttons, 0);
    }

    #[test]
    fn sticks_stay_in_the_circle() {
        let mut pad = Pad::default();
        pad.axis(code::CIRCLE_PAD, 3.0, -4.0);
        pad.axis(code::C_STICK, f32::NAN, 0.25);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let input = read(&mut pad);
        assert!((input.circle[0] - half).abs() < 1e-6 && (input.circle[1] + half).abs() < 1e-6);
        assert_eq!(input.c_stick, [0.0, 0.25]);
        // The controller at rest does not hold the screen back, nor the other way round.
        pad.controller_axis(code::CIRCLE_PAD, 0.0, 0.0);
        assert_eq!(read(&mut pad).circle, input.circle);
        pad.axis(code::CIRCLE_PAD, 0.0, 0.0);
        pad.controller_axis(code::CIRCLE_PAD, 0.5, 0.0);
        assert_eq!(read(&mut pad).circle, [0.5, 0.0]);
    }

    #[test]
    fn swapped_stick_presses_with_a_gap() {
        let mut pad = Pad::default();
        pad.set_swapped(true);
        for (tilt, pressed) in
            [(0.5, false), (0.51, true), (0.45, true), (0.41, true), (0.4, false), (0.45, false), (0.6, true)]
        {
            pad.controller_axis(code::CIRCLE_PAD, 0.0, tilt);
            read(&mut pad);
            let input = read(&mut pad);
            assert_eq!((input.buttons, input.circle), (if pressed { button::UP } else { 0 }, [0.0; 2]), "{tilt}");
        }
        pad.controller_axis(code::CIRCLE_PAD, -1.0, -0.56); // The corner of a square gate, not the circle's 0.49.
        assert_eq!(read(&mut pad).buttons & (button::LEFT | button::DOWN), button::LEFT | button::DOWN);
        // The other stick stays what it is.
        pad.controller_axis(code::C_STICK, 0.0, 1.0);
        assert_eq!(read(&mut pad).c_stick, [0.0, 1.0]);
    }

    #[test]
    fn swapped_dpad_moves_the_circle_pad() {
        let mut pad = Pad::default();
        pad.set_swapped(true);
        pad.controller_button(code::RIGHT, true);
        assert_eq!((read(&mut pad).buttons, pad.controller.shown.circle), (0, [1.0, 0.0]));
        pad.controller_button(code::DOWN, true);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(read(&mut pad).circle, [half, -half]);
        pad.controller_button(code::LEFT, true);
        assert_eq!(read(&mut pad).circle, [0.0, -1.0]);
        pad.controller_button(code::A, true);
        assert_eq!(read(&mut pad).buttons, button::A);
        // The controls on the screen are not swapped.
        pad.button(code::UP, true);
        pad.axis(code::CIRCLE_PAD, 1.0, 0.0);
        pad.controller_gone();
        read(&mut pad);
        let input = read(&mut pad);
        assert_eq!((input.buttons, input.circle), (button::UP, [1.0, 0.0]));
    }

    #[test]
    fn what_is_held_changes_sides() {
        let mut pad = Pad::default();
        pad.controller_button(code::UP, true);
        pad.controller_axis(code::CIRCLE_PAD, 0.45, -0.9);
        read(&mut pad);
        pad.set_swapped(true);
        let input = read(&mut pad);
        assert_eq!((input.buttons, input.circle), (button::DOWN, [0.0, 1.0]));
        pad.set_swapped(false);
        let input = read(&mut pad);
        assert_eq!(input.buttons, button::UP);
        assert!(input.circle[1] < -0.8);
        // The gap does not outlive the swap.
        pad.controller_axis(code::CIRCLE_PAD, 0.0, -0.45);
        pad.set_swapped(true);
        assert_eq!(read(&mut pad).buttons, 0);
        pad.controller_axis(code::CIRCLE_PAD, 0.0, -0.9);
        pad.controller_gone();
        read(&mut pad);
        assert_eq!(read(&mut pad), InputState::default());
    }
}

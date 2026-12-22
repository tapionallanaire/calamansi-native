// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: button and stick bindings, and their texts.

use super::gc_adapter::{GcPads, gc_button};
use super::{BOTTOM_HEIGHT, BOTTOM_WIDTH, engine, touch_pixel};
use cal3ds_api::host::InputState;
use cal3ds_common::math::ParamPackage;
use std::collections::HashMap;

/// What a binding in the settings names, for example a key code or an axis with a direction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Key(i32),
    /// One half of an axis. A stick of the engine `gamepad` is the axes 0 and 1 of the device with its code; an axis
    /// that acts as a button, such as a trigger, is one of device 0.
    Axis {
        device: i32,
        axis: i32,
        positive: bool,
    },
}

/// What is held now, and how far: 1.0 for a key, 0.0 to 1.0 for half an axis. A source that is not there is at rest.
pub type Held = HashMap<Source, f32>;

/// Puts an axis with a sign into both of its halves.
pub fn hold_axis(held: &mut Held, device: i32, axis: i32, value: f32) {
    held.insert(Source::Axis { device, axis, positive: true }, value.max(0.0));
    held.insert(Source::Axis { device, axis, positive: false }, (-value).max(0.0));
}
fn held_axis(held: &Held, device: i32, axis: i32) -> f32 {
    let half = |positive| held.get(&Source::Axis { device, axis, positive }).copied().unwrap_or_default();
    half(true) - half(false)
}

/// The keys of the buttons in the settings, in the order of `cal3ds_api::host::button`.
const BUTTON_KEYS: [&str; 18] = [
    "button_a",
    "button_b",
    "button_x",
    "button_y",
    "button_up",
    "button_down",
    "button_left",
    "button_right",
    "button_l",
    "button_r",
    "button_start",
    "button_select",
    "button_debug",
    "button_gpio14",
    "button_zl",
    "button_zr",
    "button_home",
    "button_power",
];

/// Something that is pressed or not.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum ButtonBinding {
    #[default]
    None,
    /// Engines `keyboard` and `gamepad`.
    Key(i32),
    /// Engine `gamepad`. Pressed above the threshold, or below it if `above` is not set; it has a sign.
    Axis { device: i32, axis: i32, threshold: f32, above: bool },
    /// Engine `gcpad`: any button of the mask.
    GcButton { port: u32, mask: i32 },
    /// Pressed above the threshold, or below its negative.
    GcAxis { port: u32, axis: u32, threshold: f32, above: bool },
}

fn direction_is_above(params: &ParamPackage) -> bool {
    match params.get("direction").unwrap_or_default() {
        "+" => true,
        "-" => false,
        name => {
            log::error!("Unknown direction {name}");
            true
        }
    }
}

impl ButtonBinding {
    pub fn from_params(params: &ParamPackage) -> Self {
        let int = |key| params.get_int(key).unwrap_or(0);
        match engine(params) {
            None => Self::None,
            Some("gamepad") if params.has("axis") => Self::Axis {
                device: int("device"),
                axis: int("axis"),
                threshold: params.get_float("threshold").unwrap_or(0.5),
                above: direction_is_above(params),
            },
            Some("keyboard" | "gamepad") => Self::Key(int("code")),
            Some("gcpad") if int("button") == i32::from(gc_button::STICK) => Self::GcAxis {
                port: int("port") as u32,
                axis: int("axis") as u32,
                threshold: params.get_float("threshold").unwrap_or(0.25),
                above: direction_is_above(params),
            },
            Some("gcpad") => Self::GcButton { port: int("port") as u32, mask: int("button") },
            Some(name) => {
                log::error!("Unknown engine name: {name}");
                Self::None
            }
        }
    }

    pub fn is_pressed(&self, held: &Held, gc: &GcPads) -> bool {
        match *self {
            Self::None => false,
            Self::Key(code) => held.get(&Source::Key(code)).is_some_and(|&value| value != 0.0),
            Self::Axis { device, axis, threshold, above } => {
                let value = held_axis(held, device, axis);
                if above { value > threshold } else { value < threshold }
            }
            Self::GcButton { port, mask } => gc.buttons(port).is_some_and(|buttons| i32::from(buttons) & mask != 0),
            Self::GcAxis { port, axis, threshold, above } => gc.axis(port, axis).is_some_and(|value| {
                let value = f32::from(value) / 128.0;
                if above { value > threshold } else { value < -threshold }
            }),
        }
    }
}

/// The buttons that make a stick, and where each one pushes it.
const DIRECTIONS: [(&str, i32, i32); 8] = [
    ("up", 0, 1),
    ("down", 0, -1),
    ("left", -1, 0),
    ("right", 1, 0),
    ("up_left", -1, 1),
    ("up_right", 1, 1),
    ("down_left", -1, -1),
    ("down_right", 1, -1),
];

/// Something with a position in the unit circle, right and up positive.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum StickBinding {
    #[default]
    None,
    /// Engine `gamepad`: the axes 0 and 1 of a device.
    Stick { device: i32 },
    /// Engine `gcpad`.
    Gc { port: u32, axis_x: u32, axis_y: u32, deadzone: f32 },
    /// Engine `analog_from_button`. The modifier shortens the way by its scale.
    Buttons { directions: [ButtonBinding; 8], modifier: ButtonBinding, modifier_scale: f32 },
}

impl StickBinding {
    pub fn from_params(params: &ParamPackage) -> Self {
        let int = |key, default| params.get_int(key).unwrap_or(default);
        match engine(params) {
            None => Self::None,
            Some("gamepad") => Self::Stick { device: int("code", 0) },
            Some("gcpad") => Self::Gc {
                port: int("port", 0) as u32,
                axis_x: int("axis_x", 0) as u32,
                axis_y: int("axis_y", 1) as u32,
                deadzone: params.get_float("deadzone").unwrap_or(0.0).clamp(0.0, 1.0),
            },
            Some("analog_from_button") => {
                let button = |key| match params.get(key) {
                    Some(text) => ButtonBinding::from_params(&ParamPackage::parse(text)),
                    None => ButtonBinding::None,
                };
                Self::Buttons {
                    directions: DIRECTIONS.map(|(key, _, _)| button(key)),
                    modifier: button("modifier"),
                    modifier_scale: params.get_float("modifier_scale").unwrap_or(0.5),
                }
            }
            Some(name) => {
                log::error!("Unknown engine name: {name}");
                Self::None
            }
        }
    }

    pub fn position(&self, held: &Held, gc: &GcPads) -> [f32; 2] {
        match self {
            Self::None => [0.0; 2],
            Self::Stick { device } => [held_axis(held, *device, 0), held_axis(held, *device, 1)],
            Self::Gc { port, axis_x, axis_y, deadzone } => {
                // 50 is less than any stick reaches, so that the whole circle can be reached.
                let axis = |axis: &u32| f32::from(gc.axis(*port, *axis).unwrap_or(0)) / 50.0;
                let [mut x, mut y] = [axis(axis_x), axis(axis_y)];
                let length = x * x + y * y;
                if length > 1.0 {
                    (x, y) = (x / length.sqrt(), y / length.sqrt());
                }
                // Rounding can make it more than 1.0, which a dead zone of 1.0 would divide by zero.
                let length = (x * x + y * y).sqrt().min(1.0);
                if length > *deadzone {
                    [x, y].map(|v| v / length * (length - deadzone) / (1.0 - deadzone))
                } else {
                    [0.0; 2]
                }
            }
            Self::Buttons { directions, modifier, modifier_scale } => {
                let (mut x, mut y) = (0, 0);
                for (button, (_, right, up)) in directions.iter().zip(DIRECTIONS) {
                    if button.is_pressed(held, gc) {
                        x += right;
                        y += up;
                    }
                }
                let scale = if modifier.is_pressed(held, gc) { *modifier_scale } else { 1.0 };
                let diagonal = |other: i32| if other == 0 { 1.0 } else { std::f32::consts::FRAC_1_SQRT_2 };
                [x as f32 * scale * diagonal(y), y as f32 * scale * diagonal(x)]
            }
        }
    }
}

/// The buttons, sticks and touch buttons of a profile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bindings {
    /// In the order of `cal3ds_api::host::button`.
    pub buttons: [ButtonBinding; 18],
    pub circle: StickBinding,
    pub c_stick: StickBinding,
    /// Hold the touch screen at a pixel.
    pub touch: Vec<(ButtonBinding, [u16; 2])>,
}

impl Bindings {
    /// From the lines of the settings: `button_a` and so on, `circle_pad`, `c_stick`, and one `touch_from_button`
    /// (with `x` and `y`) for each touch button. Values are parameter packages. Other lines are passed over.
    pub fn parse(lines: &[(String, String)]) -> Self {
        let mut bindings = Self::default();
        for (key, value) in lines {
            let params = || ParamPackage::parse(value);
            match key.as_str() {
                "circle_pad" => bindings.circle = StickBinding::from_params(&params()),
                "c_stick" => bindings.c_stick = StickBinding::from_params(&params()),
                "touch_from_button" => {
                    let params = params();
                    let pixel =
                        |key, end: u16| params.get_int(key).unwrap_or(0).clamp(0, end.into()) as f32 / f32::from(end);
                    let position = touch_pixel([pixel("x", BOTTOM_WIDTH), pixel("y", BOTTOM_HEIGHT)]);
                    bindings.touch.push((ButtonBinding::from_params(&params), position));
                }
                key => {
                    if let Some(index) = BUTTON_KEYS.iter().position(|name| *name == key) {
                        bindings.buttons[index] = ButtonBinding::from_params(&params());
                    }
                }
            }
        }
        bindings
    }

    /// The value of a line that binds a button to `source`.
    pub fn describe(source: Source) -> String {
        let mut params = ParamPackage::default();
        match source {
            Source::Key(code) => {
                params.set("engine", "keyboard");
                params.set_int("code", code);
            }
            Source::Axis { device, axis, positive } => {
                params.set("engine", "gamepad");
                params.set_int("axis", axis);
                if device != 0 {
                    params.set_int("device", device);
                }
                params.set("direction", if positive { "+" } else { "-" });
                params.set("threshold", if positive { "0.5" } else { "-0.5" });
            }
        }
        params.serialize()
    }

    /// Without a GameCube adapter and without motion.
    pub fn state(&self, held: &Held) -> InputState {
        let (mut input, touch) = self.evaluate(held, &GcPads::default());
        input.touch = touch;
        input
    }

    /// Buttons and sticks, and where the touch buttons touch: the first one that is pressed decides.
    pub fn evaluate(&self, held: &Held, gc: &GcPads) -> (InputState, Option<[u16; 2]>) {
        let pressed = |(index, button): (usize, &ButtonBinding)| u32::from(button.is_pressed(held, gc)) << index;
        let input = InputState {
            buttons: self.buttons.iter().enumerate().map(pressed).sum(),
            circle: self.circle.position(held, gc),
            c_stick: self.c_stick.position(held, gc),
            ..Default::default()
        };
        let touch = self.touch.iter().find(|(button, _)| button.is_pressed(held, gc)).map(|(_, position)| *position);
        (input, touch)
    }
}

/// The value of a line that makes a stick of keys.
pub fn stick_from_keys(up: i32, down: i32, left: i32, right: i32, modifier: i32, modifier_scale: f32) -> String {
    let mut params = ParamPackage::default();
    params.set("engine", "analog_from_button");
    for (name, code) in [("up", up), ("down", down), ("left", left), ("right", right), ("modifier", modifier)] {
        params.set(name, Bindings::describe(Source::Key(code)));
    }
    params.set_float("modifier_scale", modifier_scale);
    params.serialize()
}

/// What a button is bound to, for the user. A key comes back as its parameters: only the frontend knows its name.
pub fn button_text(params: &ParamPackage) -> String {
    let get = |key| params.get(key).unwrap_or_default();
    let Some(engine) = params.get("engine") else { return "[not set]".into() };
    match engine {
        "keyboard" => params.serialize(),
        "sdl" => {
            if params.has("hat") {
                format!("Hat {} {}", get("hat"), get("direction"))
            } else if params.has("button") {
                match get("name") {
                    "" => format!("Button {}", get("button")),
                    name => name.into(),
                }
            } else if params.has("axis") {
                match get("name") {
                    name @ ("LT" | "RT") => name.into(),
                    "" => format!("Axis {}{}", get("axis"), get("direction")),
                    name => format!("{name}{}", get("direction")),
                }
            } else {
                String::new()
            }
        }
        // The C++ adds the numbers to the address of the text instead of the text.
        "gcpad" => {
            if params.has("axis") {
                format!("GC Axis {}{}", get("axis"), get("direction"))
            } else if params.has("button") {
                let button = params.get_int("button").unwrap_or(0);
                format!("GC Button {}", button.checked_ilog2().unwrap_or(0))
            } else {
                format!("keyboard code {}", params.get_int("code").unwrap_or(0))
            }
        }
        _ => "[unknown]".into(),
    }
}

/// What a direction (`up`, `down`, `left`, `right`) or the `modifier` of a stick is bound to, for the user.
pub fn analog_text(params: &ParamPackage, direction: &str) -> String {
    let get = |key| params.get(key).unwrap_or_default();
    let Some(engine) = params.get("engine") else { return "[not set]".into() };
    match engine {
        "analog_from_button" => button_text(&ParamPackage::parse(get(direction))),
        "sdl" | "gcpad" => {
            let (name, axis, sign) = match direction {
                "modifier" => return "[unused]".into(),
                "left" => ("name_x", "axis_x", '-'),
                "right" => ("name_x", "axis_x", '+'),
                "up" => ("name_y", "axis_y", '-'),
                "down" => ("name_y", "axis_y", '+'),
                _ => return String::new(),
            };
            match get(name) {
                "" => format!("Axis {}{sign}", get(axis)),
                name => format!("{name}{sign}"),
            }
        }
        _ => "[unknown]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::host::button;

    fn package(text: &str) -> ParamPackage {
        ParamPackage::parse(text)
    }
    fn line(key: &str, value: impl Into<String>) -> (String, String) {
        (key.to_owned(), value.into())
    }
    fn keys(codes: &[i32]) -> Held {
        codes.iter().map(|&code| (Source::Key(code), 1.0)).collect()
    }

    #[test]
    fn buttons_have_the_bits_of_their_names() {
        let lines: Vec<_> =
            BUTTON_KEYS.iter().zip(1..).map(|(key, code)| line(key, Bindings::describe(Source::Key(code)))).collect();
        let bindings = Bindings::parse(&lines);
        for (code, bit) in [(1, button::A), (5, button::UP), (9, button::L), (12, button::SELECT), (15, button::ZL)] {
            assert_eq!(bindings.state(&keys(&[code])).buttons, bit);
        }
        assert_eq!(bindings.state(&keys(&[17, 18])).buttons, button::HOME | button::POWER);
        assert_eq!(bindings.state(&keys(&[99])), InputState::default());
    }

    #[test]
    fn stick_of_keys() {
        let text = stick_from_keys(1, 2, 3, 4, 5, 0.25);
        let bindings = Bindings::parse(&[line("circle_pad", text)]);
        let half = 0.707_106_77;
        for (held, circle) in [
            (&[1][..], [0.0, 1.0]),
            (&[2], [0.0, -1.0]),
            (&[3], [-1.0, 0.0]),
            (&[4], [1.0, 0.0]),
            (&[1, 4], [half, half]),
            (&[2, 3], [-half, -half]),
            (&[1, 2], [0.0, 0.0]),
            (&[1, 2, 3], [-1.0, 0.0]),
            (&[4, 5], [0.25, 0.0]),
            (&[1, 4, 5], [0.25 * half, 0.25 * half]),
        ] {
            assert_eq!(bindings.state(&keys(held)).circle, circle, "{held:?}");
        }
    }

    #[test]
    fn stick_of_diagonal_keys() {
        let mut params = package("engine:analog_from_button");
        for (code, name) in ["up_left", "up_right", "down_left", "down_right", "up", "modifier"].iter().enumerate() {
            params.set(name, Bindings::describe(Source::Key(code as i32)));
        }
        let bindings = Bindings::parse(&[line("c_stick", params.serialize())]);
        let half = 0.707_106_77;
        assert_eq!(bindings.state(&keys(&[0])).c_stick, [-half, half]);
        assert_eq!(bindings.state(&keys(&[1])).c_stick, [half, half]);
        assert_eq!(bindings.state(&keys(&[2])).c_stick, [-half, -half]);
        assert_eq!(bindings.state(&keys(&[3])).c_stick, [half, -half]);
        // Two buttons for one direction add up, as in the C++.
        assert_eq!(bindings.state(&keys(&[1, 4])).c_stick, [half, 2.0 * half]);
        assert_eq!(bindings.state(&keys(&[0, 5])).c_stick, [-half * 0.5, half * 0.5]); // Scale by default.
    }

    #[test]
    fn gamepad() {
        let trigger = |positive| Bindings::describe(Source::Axis { device: 0, axis: 6, positive });
        assert_eq!(trigger(false), "axis:6,direction:-,engine:gamepad,threshold:-0.5");
        let bindings = Bindings::parse(&[
            line("button_l", trigger(true)),
            line("button_r", trigger(false)),
            line("button_a", "engine:gamepad,code:700"),
            line("circle_pad", "engine:gamepad,code:713"),
        ]);
        let mut held = keys(&[700]);
        let mut state = |axis: f32| {
            hold_axis(&mut held, 0, 6, axis);
            hold_axis(&mut held, 713, 0, -0.25);
            hold_axis(&mut held, 713, 1, 0.75);
            bindings.state(&held)
        };
        assert_eq!((state(0.5).buttons, state(0.5).circle), (button::A, [-0.25, 0.75]));
        assert_eq!(state(0.6).buttons, button::A | button::L);
        assert_eq!(state(-0.6).buttons, button::A | button::R);
    }

    #[test]
    fn touch_buttons_are_clamped_and_the_first_wins() {
        let bindings = Bindings::parse(&[
            line("touch_from_button", "engine:keyboard,code:1,x:-5,y:999"),
            line("touch_from_button", "engine:keyboard,code:2,x:160,y:120"),
        ]);
        assert_eq!(bindings.state(&keys(&[1, 2])).touch, Some([0, 240]));
        assert_eq!(bindings.state(&keys(&[2])).touch, Some([160, 120]));
        assert_eq!(bindings.state(&keys(&[])).touch, None);
    }

    #[test]
    fn button_texts() {
        for (params, text) in [
            ("[empty]", "[not set]"),
            ("code:65,engine:keyboard", "code:65,engine:keyboard"),
            ("engine:sdl,hat:0,direction:up", "Hat 0 up"),
            ("engine:sdl,button:3", "Button 3"),
            ("engine:sdl,button:3,name:Cross", "Cross"),
            ("engine:sdl,axis:2,direction:+", "Axis 2+"),
            ("engine:sdl,axis:2,direction:+,name:LT", "LT"),
            ("engine:sdl,axis:2,direction:-,name:LX", "LX-"),
            ("engine:sdl", ""),
            ("engine:gcpad,axis:1,button:8192,direction:-", "GC Axis 1-"),
            ("engine:gcpad,button:4096", "GC Button 12"),
            ("engine:gcpad,code:9", "keyboard code 9"),
            ("engine:gamepad,code:9", "[unknown]"),
        ] {
            assert_eq!(button_text(&package(params)), text, "{params}");
        }
    }

    #[test]
    fn analog_texts() {
        let keys = package(&stick_from_keys(1, 2, 3, 4, 5, 0.5));
        assert_eq!(keys.get("modifier_scale"), Some("0.500000"));
        assert_eq!(analog_text(&keys, "left"), "code:3,engine:keyboard");
        assert_eq!(analog_text(&package("engine:analog_from_button"), "left"), "[not set]");
        let axes = package("engine:gcpad,axis_x:2,axis_y:3");
        let named = package("engine:sdl,axis_x:0,axis_y:1,name_x:LX,name_y:LY");
        for (direction, axis, name) in [
            ("up", "Axis 3-", "LY-"),
            ("down", "Axis 3+", "LY+"),
            ("left", "Axis 2-", "LX-"),
            ("right", "Axis 2+", "LX+"),
            ("modifier", "[unused]", "[unused]"),
            ("up_left", "", ""),
        ] {
            assert_eq!(analog_text(&axes, direction), axis);
            assert_eq!(analog_text(&named, direction), name);
        }
        assert_eq!(analog_text(&package("engine:null"), "up"), "[unknown]");
        assert_eq!(analog_text(&package("[empty]"), "up"), "[not set]");
    }
}

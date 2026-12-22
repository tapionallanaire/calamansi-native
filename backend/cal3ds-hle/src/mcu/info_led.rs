// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/mcu/mcu_rtc. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! The notification LED as the firmware of the MCU runs it.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::{State, StateError, StateReader, StateWriter};

const COLORS: usize = 32;
/// A step of the firmware.
const STEP_NS: i64 = 1_000_000_000 / 512;
/// Steps for each bit of the pattern for an empty battery.
const EMPTY_BATTERY_STEPS: u8 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Header {
    /// Steps that each colour stays.
    pub ticks: u8,
    /// Steps to get from one colour to the next: 0 to change at once, or the same as `ticks` to fade. Any other number
    /// makes the fading come out wrong.
    pub fade_ticks: u8,
    /// How often the last colour comes again before the pattern starts over. 0xFF is for ever.
    pub last_repeats: u8,
    pub padding: u8,
}
/// Each colour is how much of the time the LED is on, 0 to 255.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Pattern {
    pub header: Header,
    pub r: [u8; COLORS],
    pub g: [u8; COLORS],
    pub b: [u8; COLORS],
}
const _: () = assert!(size_of::<Pattern>() == 0x64);

/// One colour of the LED on its way, times 128.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct Fade {
    target: i16,
    increment: i16,
    current: i16,
}
impl Fade {
    /// The function at 0x2F44 of the firmware.
    fn set(&mut self, color: u8, ticks: u8) {
        self.target = i16::from(color) * 128;
        // The console makes sure of the 1 when the pattern is set.
        self.increment = (self.target - self.current) / i16::from(ticks.max(1));
    }
    /// The function at 0x2DC0.
    fn step(&mut self) -> u8 {
        if (self.target - self.current).abs() > self.increment.abs() {
            self.current += self.increment;
        } else {
            self.current = self.target;
        }
        (self.current / 128) as u8
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InfoLed {
    pattern: Pattern,
    changed: bool,
    finished: bool,
    /// Steps until the next colour.
    ticks_left: u8,
    index: u8,
    /// How often the last colour came again.
    repeats: u8,
    /// While the battery is critical this blinks red in place of `pattern`, a bit at a time from the lowest.
    empty_battery_pattern: u32,
    empty_battery_index: u8,
    empty_battery_ticks: u8,
    fades: [Fade; 3],
    color: [u8; 3],
    /// Time that has passed and makes no whole step yet.
    time_ns: i64,
}
impl Default for InfoLed {
    fn default() -> Self {
        Self {
            pattern: Pattern::default(),
            changed: false,
            finished: false,
            ticks_left: 0,
            index: 0,
            repeats: 0,
            empty_battery_pattern: 0x5555_5555,
            empty_battery_index: 0,
            empty_battery_ticks: 0,
            fades: [Fade::default(); 3],
            color: [0; 3],
            time_ns: 0,
        }
    }
}
impl State for InfoLed {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.pattern);
        w.flag(self.changed);
        w.flag(self.finished);
        w.pod(&[self.ticks_left, self.index, self.repeats, self.empty_battery_index, self.empty_battery_ticks]);
        w.pod(&self.empty_battery_pattern);
        w.pod(&self.fades);
        w.pod(&self.color);
        w.pod(&self.time_ns);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let (pattern, changed, finished) = (r.pod()?, r.flag()?, r.flag()?);
        let [ticks_left, index, repeats, empty_battery_index, empty_battery_ticks]: [u8; 5] = r.pod()?;
        if index.max(empty_battery_index) as usize >= COLORS {
            return Err(StateError::Invalid("the LED is past the end of its pattern"));
        }
        *self = Self {
            pattern,
            changed,
            finished,
            ticks_left,
            index,
            repeats,
            empty_battery_index,
            empty_battery_ticks,
            empty_battery_pattern: r.pod()?,
            fades: r.pod()?,
            color: r.pod()?,
            time_ns: r.pod()?,
        };
        Ok(())
    }
}

impl InfoLed {
    pub fn set_pattern(&mut self, pattern: Pattern) {
        self.pattern = pattern;
        self.changed = true;
    }
    pub fn set_header(&mut self, header: Header) {
        self.pattern.header = header;
        self.changed = true;
    }
    pub fn set_empty_battery_pattern(&mut self, pattern: u32) {
        self.empty_battery_pattern = pattern;
    }
    pub fn color(&self) -> [u8; 3] {
        self.color
    }
    pub fn is_finished(&self) -> bool {
        self.finished
    }
    /// Does the steps that belong to the time that has passed.
    pub fn advance(&mut self, ns: i64, battery_critical: bool) {
        self.time_ns += ns;
        while self.time_ns >= STEP_NS {
            self.time_ns -= STEP_NS;
            self.step(battery_critical);
        }
    }
    /// The function at 0x2F6B, which the firmware runs 512 times a second. Three of its paths are not here:
    /// - 0xFF904 is 2: the LED is cleared.
    /// - Bit 0 of 0xFFE98: nothing happens.
    /// - Bit 7 of 0xFFE97: 0x2F1D takes the place of [`Fade::set`]. It seems to fade the LED out.
    ///
    /// TODO of the C++: what those mean. Perhaps it is turning on and off.
    fn step(&mut self, battery_critical: bool) {
        if battery_critical {
            self.empty_battery_ticks += 1;
            if self.empty_battery_ticks >= EMPTY_BATTERY_STEPS {
                self.empty_battery_index = (self.empty_battery_index + 1) % 32;
                self.empty_battery_ticks = 0;
            }
            let red = self.empty_battery_pattern >> self.empty_battery_index & 1 != 0;
            self.color = [if red { 0xFF } else { 0 }, 0, 0];
            return;
        }
        (self.empty_battery_index, self.empty_battery_ticks) = (0, 0);

        if self.changed {
            self.changed = false;
            self.finished = false;
            self.ticks_left = 0;
            self.index = 0;
        } else {
            if self.ticks_left == 0 {
                self.next_color();
            }
            // 0 steps are 256.
            self.ticks_left = self.ticks_left.wrapping_sub(1);
        }
        self.color = self.fades.each_mut().map(Fade::step);
    }
    fn next_color(&mut self) {
        let Header { ticks, fade_ticks, last_repeats, .. } = self.pattern.header;
        self.ticks_left = ticks;
        if usize::from(self.index) < COLORS - 1 {
            self.finished = false;
            self.index += 1;
            self.repeats = 0;
        } else {
            self.finished = true;
            if last_repeats != 0xFF {
                self.repeats = self.repeats.wrapping_add(1);
                if self.repeats > last_repeats {
                    self.index = 0;
                }
            }
        }
        let index = usize::from(self.index);
        let Pattern { r, g, b, .. } = &self.pattern;
        for (fade, colors) in self.fades.iter_mut().zip([r, g, b]) {
            fade.set(colors[index], fade_ticks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::StateMode;

    fn led(ticks: u8, fade_ticks: u8, last_repeats: u8, r: impl Fn(u8) -> u8) -> InfoLed {
        let mut led = InfoLed::default();
        let r = std::array::from_fn(|index| r(index as u8));
        let header = Header { ticks, fade_ticks, last_repeats, padding: 0 };
        led.set_pattern(Pattern { header, r, g: [0xFF; COLORS], b: [0; COLORS] });
        led
    }
    fn red(led: &mut InfoLed, steps: usize) -> Vec<u8> {
        let mut step = || {
            led.advance(STEP_NS, false);
            led.color()[0]
        };
        (0..steps).map(|_| step()).collect()
    }

    #[test]
    fn colors_come_in_order_and_the_last_one_again() {
        let mut led = led(2, 0, 1, |index| index * 8 + 1);
        // The first step only starts the pattern, and it starts with the second colour, as on the console.
        let expected: Vec<u8> = [0].into_iter().chain((1..32).flat_map(|index| [index * 8 + 1; 2])).collect();
        assert_eq!(red(&mut led, 63), expected);
        assert!(!led.is_finished());
        // The last one comes once more, then the first.
        assert_eq!(red(&mut led, 2), [249; 2]);
        assert!(led.is_finished());
        assert_eq!(red(&mut led, 4), [1, 1, 9, 9]);
        assert!(!led.is_finished());
        assert_eq!(led.color(), [9, 0xFF, 0]);
    }

    #[test]
    fn the_last_color_can_stay() {
        let mut led = led(1, 1, 0xFF, |index| index);
        red(&mut led, 32);
        assert!(!led.is_finished());
        assert_eq!(red(&mut led, 1000), [31; 1000]);
        assert!(led.is_finished());
        // A new header starts it again.
        led.set_header(Header { ticks: 1, fade_ticks: 1, last_repeats: 0, padding: 0 });
        assert_eq!(red(&mut led, 3), [31, 1, 2]);
    }

    #[test]
    fn colors_fade() {
        let mut led = led(4, 4, 0xFF, |index| if index % 2 == 1 { 255 } else { 0 });
        // 255 * 128 / 4 = 8160 a step, of which a colour is the 128th part.
        assert_eq!(red(&mut led, 13), [0, 63, 127, 191, 255, 191, 127, 63, 0, 63, 127, 191, 255]);
        // An increment that is cut off leaves the rest to the last step.
        let mut fade = Fade::default();
        fade.set(1, 200);
        assert_eq!((fade.target, fade.increment), (128, 0));
        assert_eq!((0..300).map(|_| fade.step()).max(), Some(0));
        fade.set(255, 7);
        assert_eq!(
            std::iter::repeat_with(|| fade.step()).take(8).collect::<Vec<_>>(),
            [36, 72, 109, 145, 182, 218, 254, 255]
        );
        fade.set(0, 0);
        assert_eq!(fade.step(), 0);
    }

    #[test]
    fn no_time_for_a_color_is_all_of_it() {
        let mut led = led(0, 0, 0xFF, |index| index);
        let colors = red(&mut led, 1 + 256 + 1);
        assert_eq!((colors[0], colors[1], colors[256], colors[257]), (0, 1, 1, 2));
    }

    #[test]
    fn an_empty_battery_blinks() {
        let mut led = led(1, 0, 0xFF, |_| 7);
        let mut blink = |steps: i64| {
            led.advance(STEP_NS * steps, true);
            led.color()
        };
        assert_eq!([blink(63), blink(1), blink(63), blink(1)], [[255, 0, 0], [0; 3], [0; 3], [255, 0, 0]]);
        // 32 bits, then the first again.
        assert_eq!([blink(28 * 64), blink(64), blink(64)], [[255, 0, 0], [0; 3], [255, 0, 0]]);
        // The pattern waited, and the blinking starts from the beginning the next time.
        assert_eq!(red(&mut led, 2), [0, 7]);
        assert_eq!((led.empty_battery_index, led.empty_battery_ticks), (0, 0));
        led.set_empty_battery_pattern(1 << 31);
        led.advance(STEP_NS * (31 * 64 - 1), true);
        assert_eq!(led.color(), [0; 3]);
        led.advance(STEP_NS, true);
        assert_eq!(led.color(), [255, 0, 0]);
    }

    #[test]
    fn whole_steps_only_and_states() {
        let mut led = led(3, 3, 5, |index| index * 3);
        led.advance(STEP_NS * 40 + 17, false);
        assert_eq!(led.time_ns, 17);
        let mut state = Vec::new();
        led.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let mut loaded = InfoLed::default();
        loaded.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        assert_eq!(loaded, led);
        assert_eq!(red(&mut loaded, 500), red(&mut led, 500));
        // Pattern and two flags come before the index.
        state[0x64 + 2 + 1] = 32;
        assert!(loaded.load(&mut StateReader::new(&state, StateMode::SaveState)).is_err());
    }
}

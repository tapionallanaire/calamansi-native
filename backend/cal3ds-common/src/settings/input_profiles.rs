// SPDX-License-Identifier: GPL-3.0-or-later
//! Named sets of button mappings.
// Ported from azahar-rf src/common/settings.h and settings.cpp. Copyright Citra / Azahar Emulator Project contributors.

use cal3ds_api::settings::InputMappingType;

/// The keys of the buttons, in the order of `cal3ds_api::host::button`.
pub const BUTTON_KEYS: [&str; 18] = [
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
pub const ANALOG_KEYS: [&str; 2] = ["circle_pad", "c_stick"];

/// Devices are parameter packages (`engine:gamepad,...`).
#[derive(Clone, Debug, PartialEq)]
pub struct InputProfile {
    pub name: String,
    pub buttons: [String; BUTTON_KEYS.len()],
    pub analogs: [String; ANALOG_KEYS.len()],
    pub motion_device: String,
    pub touch_device: String,
    pub controller_touch_device: String,
    pub use_touchpad: bool,
    pub use_touch_from_button: bool,
    pub touch_from_button_map_index: usize,
    pub udp_input_address: String,
    pub udp_input_port: u16,
    pub udp_pad_index: u8,
    pub maptype: InputMappingType,
}

impl Default for InputProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            buttons: Default::default(),
            analogs: Default::default(),
            motion_device: String::new(),
            touch_device: String::new(),
            controller_touch_device: String::new(),
            use_touchpad: false,
            use_touch_from_button: false,
            touch_from_button_map_index: 0,
            udp_input_address: String::new(),
            udp_input_port: 0,
            udp_pad_index: 0,
            maptype: InputMappingType::GuidPort,
        }
    }
}

/// Buttons that hold the touch screen at a pixel. Several profiles can use one map.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TouchFromButtonMap {
    pub name: String,
    pub buttons: Vec<String>,
}

impl InputProfile {
    /// The lines from which `Bindings::parse` (`cal3ds-core`) makes the mapping in use.
    pub fn lines(&self, touch_maps: &[TouchFromButtonMap]) -> Vec<(String, String)> {
        let keys = BUTTON_KEYS.iter().chain(&ANALOG_KEYS).copied();
        let touch = touch_maps.get(self.touch_from_button_map_index).filter(|_| self.use_touch_from_button);
        let touch = touch.into_iter().flat_map(|map| &map.buttons).map(|button| ("touch_from_button", button));
        let lines = keys.zip(self.buttons.iter().chain(&self.analogs)).chain(touch);
        lines.map(|(key, value)| (key.into(), value.clone())).collect()
    }
}

/// The stored profiles and a copy of one of them, which is the one in use. Changes go to the copy and are lost at the
/// next `load` unless [`InputProfiles::save`] was called.
#[derive(Clone, Debug, PartialEq)]
pub struct InputProfiles {
    pub current: InputProfile,
    stored: Vec<InputProfile>,
    index: usize,
}

impl InputProfiles {
    pub fn new(first: InputProfile) -> Self {
        Self { current: first.clone(), stored: vec![first], index: 0 }
    }
    /// The profiles of a file. `None` without any.
    pub fn from_stored(stored: Vec<InputProfile>, index: usize) -> Option<Self> {
        let index = if index < stored.len() { index } else { 0 };
        Some(Self { current: stored.get(index)?.clone(), stored, index })
    }
    pub fn stored(&self) -> &[InputProfile] {
        &self.stored
    }
    pub fn index(&self) -> usize {
        self.index
    }

    /// `false` if there is no such profile, here and below.
    pub fn load(&mut self, index: usize) -> bool {
        let Some(profile) = self.stored.get(index) else { return false };
        self.current = profile.clone();
        self.index = index;
        true
    }
    pub fn save(&mut self, index: usize) -> bool {
        let Some(profile) = self.stored.get_mut(index) else { return false };
        profile.clone_from(&self.current);
        true
    }
    /// Stores the mapping in use under a new name and goes on with it.
    pub fn create(&mut self, name: String) {
        self.current.name = name;
        self.index = self.stored.len();
        self.stored.push(self.current.clone());
    }
    /// Goes back to the first profile. The last one stays.
    pub fn delete(&mut self, index: usize) -> bool {
        if index >= self.stored.len() || self.stored.len() == 1 {
            return false;
        }
        self.stored.remove(index);
        self.load(0)
    }
    /// Like every change, it is stored by `save`.
    pub fn rename_current(&mut self, name: String) {
        self.current.name = name;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(profiles: &InputProfiles) -> Vec<&str> {
        profiles.stored().iter().map(|profile| profile.name.as_str()).collect()
    }

    #[test]
    fn profiles_are_copied_in_and_out() {
        let mut profiles = InputProfiles::new(InputProfile { name: "default".into(), ..Default::default() });
        profiles.current.buttons[0] = "engine:keyboard,code:65".into();
        profiles.create("second".into());
        assert_eq!((names(&profiles), profiles.index()), (vec!["default", "second"], 1));
        // The change was not stored in the first one.
        assert_eq!(
            [&profiles.stored()[0].buttons[0], &profiles.stored()[1].buttons[0]],
            ["", "engine:keyboard,code:65"]
        );
        profiles.rename_current("renamed".into());
        assert_eq!(names(&profiles), ["default", "second"]);
        assert!(profiles.save(1) && !profiles.save(2) && !profiles.load(2));
        assert_eq!(names(&profiles), ["default", "renamed"]);
        assert!(profiles.delete(0));
        assert_eq!((profiles.current.name.as_str(), profiles.index()), ("renamed", 0));
        assert!(!profiles.delete(0));
        assert_eq!(InputProfiles::from_stored(profiles.stored().to_vec(), 9), Some(profiles));
        assert_eq!(InputProfiles::from_stored(vec![], 0), None);
    }

    #[test]
    fn touch_buttons_are_there_only_if_they_are_on() {
        let maps = [TouchFromButtonMap { name: "a".into(), buttons: vec!["code:1,x:5,y:6".into()] }];
        let mut profile = InputProfile::default();
        profile.analogs[1] = "engine:gamepad".into();
        let lines = profile.lines(&maps);
        assert_eq!((lines.len(), &lines[19]), (20, &("c_stick".into(), "engine:gamepad".into())));
        profile.use_touch_from_button = true;
        assert_eq!(profile.lines(&maps)[20], ("touch_from_button".into(), "code:1,x:5,y:6".into()));
        profile.touch_from_button_map_index = 1;
        assert_eq!(profile.lines(&maps).len(), 20);
    }
}

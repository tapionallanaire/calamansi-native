// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/mcu. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `mcu::HWC` and `mcu::RTC`.

mod info_led;

use cal3ds_api::host::{Host, HostEvent};
use cal3ds_api::settings::BatteryLevelSource;
use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_common::speculation;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::timing::{EventId, cycles_to_ns, ns_to_cycles};
pub use info_led::{Header, InfoLed, Pattern};
use std::sync::Arc;

/// The LED moves on once per frame. On the console it does so 512 times a second, for which the slices of the processor
/// would have to be shorter; see [`InfoLed::advance`].
const LED_PERIOD_NS: i64 = 1_000_000_000 / 60;
const LED_CORE: usize = 1;

pub struct Mcu {
    /// `ptm:sysm` has the same commands for it as `mcu::RTC`.
    pub led: InfoLed,
    led_event: EventId,
    /// The colour that the host shows. Not part of a state: the host does not go back with it.
    shown: [u8; 3],
    host: Arc<dyn Host>,
}
/// The LED goes off with the console.
impl Drop for Mcu {
    fn drop(&mut self) {
        self.show([0; 3]);
    }
}
impl Module for Mcu {
    const NAME: &'static str = "MCU";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "mcu::HWC", kind: PortKind::Service, max_sessions: 1, commands: MCU_HWC },
        Port { name: "mcu::RTC", kind: PortKind::Service, max_sessions: 1, commands: MCU_RTC },
    ];
    // The LED also moves in a frame that is thrown away, so each checkpoint has it, whoever uses the service.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        let led_event = m.register_event("MCUTickInfoLED", |m, _, late| {
            m.with::<Self, _>(|mcu, m| mcu.advance_led(m, late));
        });
        m.timing.schedule(0, led_event, 0, Some(LED_CORE));
        Self { led: InfoLed::default(), led_event, shown: [0; 3], host: m.host.clone() }
    }
}
impl State for Mcu {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"MCU ", 1, |w| self.led.save(w));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"MCU ", |r, version| match version {
            1 => self.led.load(r),
            found => Err(StateError::Version { found, want: 1 }),
        })
    }
}
impl Mcu {
    fn advance_led(&mut self, m: &mut Machine, late: i64) {
        let (_, _, level) = m.kernel.battery();
        // The event comes `late` after its time, and the next one a period after now. So a period and `late` have passed
        // since the last one, and taking `late` off here as well would make the LED too fast.
        self.led.advance(LED_PERIOD_NS + cycles_to_ns(late) as i64, level <= 1);
        m.timing.schedule(ns_to_cycles(LED_PERIOD_NS), self.led_event, 0, Some(LED_CORE));

        if !speculation::is_active() {
            self.show(self.led.color());
        }
    }
    fn show(&mut self, color: [u8; 3]) {
        if color != self.shown {
            self.shown = color;
            let [r, g, b] = color;
            self.host.event(HostEvent::InfoLed([r, g, b, 0xFF]));
        }
    }
}

static MCU_HWC: &[Command<Mcu>] = &[
    Command { id: 0x0001, name: "ReadRegister", run: None },
    Command { id: 0x0002, name: "WriteRegister", run: None },
    Command { id: 0x0003, name: "GetInfoRegisters", run: None },
    Command { id: 0x0004, name: "GetBatteryVoltage", run: Some(Mcu::get_battery_voltage) },
    Command { id: 0x0005, name: "GetBatteryLevel", run: Some(Mcu::get_battery_level) },
    Command { id: 0x0006, name: "SetPowerLEDPattern", run: None },
    Command { id: 0x0007, name: "SetWifiLEDState", run: None },
    Command { id: 0x0008, name: "SetCameraLEDPattern", run: None },
    Command { id: 0x0009, name: "Set3DLEDState", run: None },
    Command { id: 0x000A, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern) },
    Command { id: 0x000B, name: "GetSoundVolume", run: None },
    Command { id: 0x000C, name: "SetTopScreenFlicker", run: None },
    Command { id: 0x000D, name: "SetBottomScreenFlicker", run: None },
    Command { id: 0x000F, name: "GetRtcTime", run: None },
    Command { id: 0x0010, name: "GetMcuFwVerHigh", run: None },
    Command { id: 0x0011, name: "GetMcuFwVerLow", run: None },
];

static MCU_RTC: &[Command<Mcu>] = &[
    Command { id: 0x003B, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern) },
    Command { id: 0x003C, name: "SetInfoLEDPattern", run: Some(Mcu::set_info_led_pattern_header) },
    Command { id: 0x003D, name: "SetInfoLEDPattern", run: Some(Mcu::get_info_led_status) },
    Command { id: 0x0042, name: "SetBatteryEmptyLEDPattern", run: Some(Mcu::set_battery_empty_led_pattern) },
];

// Handlers of the tables above.
impl Mcu {
    /// Worked out from what 3DBrew says and the level in the shared page; the console asks the MCU. The unit is 5/256 V.
    fn get_battery_voltage(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const MOST: f32 = 3.9;
        const LEAST: f32 = 3.4;
        const CHARGING: f32 = 0.2;
        const REFERENCE: f32 = 5.0;
        let (charging, _, level) = m.kernel.battery();
        let volts = f32::from(level) / 5.0 * (MOST - LEAST) + LEAST + if charging { CHARGING } else { 0.0 };
        r.reply(ResultCode::SUCCESS, 2, 0).raw((volts / REFERENCE * 256.0) as u8);
        Ok(())
    }
    /// In percent, so not from the five levels of the shared page.
    fn get_battery_level(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let percent = match m.settings.battery_state_source {
            BatteryLevelSource::System => m.host.battery().map_or(100, |(percent, _)| percent),
            BatteryLevelSource::Fixed => [5, 10, 25, 50, 100][usize::from(m.settings.battery_level.min(4))],
        };
        r.reply(ResultCode::SUCCESS, 2, 0).raw(percent);
        Ok(())
    }
    fn set_info_led_pattern(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.led.set_pattern(r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    fn set_info_led_pattern_header(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.led.set_header(r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
    /// Whether the pattern has come to its last colour.
    fn get_info_led_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.led.is_finished());
        Ok(())
    }
    fn set_battery_empty_led_pattern(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.led.set_empty_battery_pattern(r.args().raw()?);
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::host::InputState;
    use cal3ds_api::{KRef, Settings};
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::header;
    use cal3ds_kernel::timing::MAX_SLICE;
    use parking_lot::Mutex;

    struct Phone {
        battery: Option<(u8, bool)>,
        colors: Mutex<Vec<[u8; 4]>>,
    }
    impl Host for Phone {
        fn input(&self) -> InputState {
            InputState::default()
        }
        fn event(&self, event: HostEvent) {
            let HostEvent::InfoLed(color) = event else { panic!("{event:?}") };
            self.colors.lock().push(color);
        }
        fn battery(&self) -> Option<(u8, bool)> {
            self.battery
        }
    }
    fn mcu(battery: Option<(u8, bool)>) -> (Rig, Arc<Phone>) {
        let mut rig = Rig::new();
        let phone = Arc::new(Phone { battery, colors: Mutex::default() });
        rig.m.host = phone.clone();
        install::<Mcu>(&mut rig.m);
        (rig, phone)
    }
    fn get(rig: &mut Rig, session: &KRef, id: u16) -> u32 {
        let words = rig.call(session, &[header(id, 0, 0)]);
        assert_eq!(words[..2], [header(id, 2, 0), 0]);
        words[2]
    }
    /// Runs the second core for so many cycles, `over` too far in each slice.
    fn run(m: &mut Machine, cycles: i64, over: i64) {
        let end = m.timing.ticks_of(LED_CORE) + cycles;
        while m.timing.ticks_of(LED_CORE) < end {
            m.timing.set_current_core(LED_CORE);
            m.timing.begin_slice(LED_CORE, MAX_SLICE);
            m.timing.add_instructions((m.timing.downcount() + over) as u64);
            m.run_events(LED_CORE);
        }
        m.timing.set_current_core(0);
    }

    #[test]
    fn battery() {
        let (mut rig, _) = mcu(Some((37, false)));
        let session = rig.connect("mcu::HWC").unwrap();
        // (level / 5 * 0.5 + 3.4 + 0.2 if it charges) / 5 * 256, worked out by hand and cut off.
        let volts =
            [(0, false, 174), (1, false, 179), (3, false, 189), (5, false, 199), (1, true, 189), (5, true, 209)];
        for (level, charging, expected) in volts {
            rig.m.kernel.set_battery(charging, false, level);
            assert_eq!(get(&mut rig, &session, 4), expected, "{level} {charging}");
        }
        assert_eq!(get(&mut rig, &session, 5), 37);
        for (level, expected) in [(0, 5), (1, 10), (2, 25), (3, 50), (4, 100), (9, 100)] {
            let settings = Settings {
                battery_state_source: BatteryLevelSource::Fixed,
                battery_level: level,
                ..Settings::default()
            };
            rig.m.settings = settings.into();
            assert_eq!(get(&mut rig, &session, 5), expected);
        }
        let (mut rig, _) = mcu(None);
        let session = rig.connect("mcu::HWC").unwrap();
        assert_eq!(get(&mut rig, &session, 5), 100);
    }

    #[test]
    fn a_pattern_from_either_service_is_shown_by_the_host() {
        for (service, id) in [("mcu::HWC", 0x0A), ("mcu::RTC", 0x3B)] {
            let (mut rig, phone) = mcu(None);
            let session = rig.connect(service).unwrap();
            // Red, then blue for good, each for 64 of 512 steps a second.
            let mut pattern = Pattern {
                header: Header { ticks: 64, fade_ticks: 0, last_repeats: 0xFF, padding: 0 },
                ..Pattern::default()
            };
            pattern.r[..3].fill(0xFF);
            pattern.b[3..].fill(0x80);
            let mut command = vec![header(id, 25, 0)];
            command.extend_from_slice(bytemuck::cast_slice(bytemuck::bytes_of(&pattern)));
            assert_eq!(rig.call(&session, &command)[..2], [header(id, 1, 0), 0]);
            run(&mut rig.m, ns_to_cycles(1_000_000_000), 0);
            assert_eq!(*phone.colors.lock(), [[0xFF, 0, 0, 0xFF], [0, 0, 0x80, 0xFF]], "{service}");
        }
    }

    #[test]
    fn status_and_header() {
        let (mut rig, phone) = mcu(None);
        let session = rig.connect("mcu::RTC").unwrap();
        let set = |rig: &mut Rig, id, argument| {
            assert_eq!(rig.call(&session, &[header(id, 1, 0), argument])[..2], [header(id, 1, 0), 0]);
        };
        // One step for each of the 32 colours, and the last for ever.
        set(&mut rig, 0x3C, 0x00FF_0001);
        run(&mut rig.m, ns_to_cycles(30_000_000), 0);
        assert_eq!(get(&mut rig, &session, 0x3D), 0);
        run(&mut rig.m, ns_to_cycles(60_000_000), 0);
        assert_eq!(get(&mut rig, &session, 0x3D), 1);
        // An empty battery that blinks with no bit set stays dark.
        set(&mut rig, 0x42, 0);
        rig.m.kernel.set_battery(false, false, 1);
        run(&mut rig.m, ns_to_cycles(1_000_000_000), 0);
        assert!(phone.colors.lock().is_empty());
        set(&mut rig, 0x42, u32::MAX);
        run(&mut rig.m, ns_to_cycles(50_000_000), 0);
        assert_eq!(*phone.colors.lock(), [[0xFF, 0, 0, 0xFF]]);
    }

    /// The critical pattern changes every 64 steps: 8 times a second, however late the events are.
    #[test]
    fn late_events_do_not_change_the_speed() {
        for over in [0, 100_000, 3_000_000] {
            let (mut rig, phone) = mcu(None);
            rig.m.kernel.set_battery(false, false, 1);
            run(&mut rig.m, ns_to_cycles(10_000_000_000), over);
            let changes = phone.colors.lock().len();
            assert!((79..=81).contains(&changes), "{changes} at {over}");
        }
    }

    #[test]
    fn the_host_hears_nothing_of_a_frame_that_is_thrown_away() {
        let (mut rig, phone) = mcu(None);
        rig.m.kernel.set_battery(false, false, 0);
        speculation::set_active(true);
        run(&mut rig.m, ns_to_cycles(50_000_000), 0);
        assert!(phone.colors.lock().is_empty());
        speculation::set_active(false);
        run(&mut rig.m, ns_to_cycles(20_000_000), 0);
        assert_eq!(*phone.colors.lock(), [[0xFF, 0, 0, 0xFF]]);
    }

    #[test]
    fn the_led_goes_off_with_the_console() {
        let (mut rig, phone) = mcu(None);
        rig.m.kernel.set_battery(false, false, 0);
        run(&mut rig.m, ns_to_cycles(20_000_000), 0);
        drop(rig);
        assert_eq!(*phone.colors.lock(), [[0xFF, 0, 0, 0xFF], [0, 0, 0, 0xFF]]);
        // One that is dark already says nothing.
        let (rig, phone) = mcu(None);
        drop(rig);
        assert!(phone.colors.lock().is_empty());
    }
}

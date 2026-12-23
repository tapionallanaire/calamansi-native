// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.

use super::*;
use crate::mcu::Pattern;
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent, InputState};
use cal3ds_api::{KRef, Settings, StateMode};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{header, mapped_buffer};
use cal3ds_kernel::process::perm;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;

/// Counts how often it is asked.
struct Phone(Mutex<(Option<(u8, bool)>, u32)>);
impl Host for Phone {
    fn input(&self) -> InputState {
        InputState::default()
    }
    fn event(&self, _: HostEvent) {}
    fn battery(&self) -> Option<(u8, bool)> {
        let mut state = self.0.lock();
        state.1 += 1;
        state.0
    }
}

/// A folder for a user. It goes with the test.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-ptm-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
    fn coins(&self) -> PathBuf {
        self.0.join(format!("nand/data/{}/extdata/00048000/F000000B/user/gamecoin.dat", "0".repeat(32)))
    }
    fn start(&self, battery: Option<(u8, bool)>) -> (Rig, Arc<Phone>) {
        let mut rig = Rig::new();
        let phone = Arc::new(Phone(Mutex::new((battery, 0))));
        rig.m.host = phone.clone();
        rig.m.dirs = self.dirs();
        install::<Ptm>(&mut rig.m);
        (rig, phone)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn get(rig: &mut Rig, session: &KRef, id: u16) -> u32 {
    let words = rig.call(session, &[header(id, 0, 0)]);
    assert_eq!(words[..2], [header(id, 2, 0), 0], "{id:#X}");
    words[2]
}

const SECOND: i64 = 1_000_000_000;

#[test]
fn the_battery_of_the_host_is_read_once_a_second() {
    let folder = Folder::new("battery");
    let (mut rig, phone) = folder.start(Some((0, false)));
    let session = rig.connect("ptm:u").unwrap();
    // Until the first event: full, and not charging.
    let ptm = |m: &mut Machine| m.with::<Ptm, _>(|ptm, _| (ptm.level, ptm.charging)).unwrap();
    assert_eq!(ptm(&mut rig.m), (5, false));
    rig.reply_after(1000);
    let steps = [(0, 1), (24, 1), (25, 2), (49, 2), (50, 3), (74, 3), (75, 4), (99, 4), (100, 5), (255, 5)];
    for charging in [false, true] {
        for (percent, level) in steps {
            phone.0.lock().0 = Some((percent, charging));
            rig.reply_after(SECOND);
            assert_eq!(rig.m.kernel.battery(), (charging, charging, level), "{percent} %");
            assert_eq!(get(&mut rig, &session, 7), u32::from(level));
            assert_eq!([5, 8].map(|id| get(&mut rig, &session, id)), [u32::from(charging); 2]);
        }
    }
    phone.0.lock().0 = None;
    rig.reply_after(SECOND);
    assert_eq!(rig.m.kernel.battery(), (true, true, 5));

    phone.0.lock().1 = 0;
    for (setting, level) in [(0, 1), (2, 3), (4, 5), (5, 5), (255, 5)] {
        let settings = Settings {
            battery_state_source: BatteryLevelSource::Fixed,
            battery_level: setting,
            battery_charging: setting == 2,
            ..Settings::default()
        };
        rig.m.settings = settings.into();
        rig.reply_after(SECOND);
        assert_eq!(rig.m.kernel.battery(), (setting == 2, setting == 2, level));
    }
    assert_eq!(phone.0.lock().1, 0, "the host was asked");
}

#[test]
fn every_service_answers_what_all_know() {
    let folder = Folder::new("values");
    let (mut rig, _) = folder.start(Some((60, true)));
    rig.reply_after(1000);
    for service in ["ptm:gets", "ptm:play", "ptm:s", "ptm:sysm", "ptm:u"] {
        let session = rig.connect(service).unwrap();
        let values = [5, 6, 7, 8, 0xC].map(|id| get(&mut rig, &session, id));
        assert_eq!(values, [1, 1, 3, 1, 0], "{service}");
    }
    let session = rig.connect("ptm:u").unwrap();
    assert_eq!(get(&mut rig, &session, 9), 0);

    for service in ["ptm:s", "ptm:sysm"] {
        let session = rig.connect(service).unwrap();
        assert_eq!([0x80F, 0x811].map(|id| get(&mut rig, &session, id)), [0, 1]);
        for is_new_3ds in [false, true] {
            rig.m.settings = Settings { is_new_3ds, ..Settings::default() }.into();
            assert_eq!(get(&mut rig, &session, 0x40A), u32::from(is_new_3ds));
        }
    }

    // Only one program at a time may set the clock, and none gets anywhere with it.
    let session = rig.connect("ptm:sets").unwrap();
    assert!(rig.connect("ptm:sets").is_err());
    assert_eq!(rig.call(&session, &[header(1, 2, 0), 0, 0])[..2], [header(1, 1, 0), 0]);
}

#[test]
fn system_time_counts_from_2000() {
    let folder = Folder::new("time");
    let (mut rig, _) = folder.start(None);
    let session = rig.connect("ptm:gets").unwrap();
    let mut time = || {
        let expected = rig.m.kernel.console_time_since_2000_ms(&rig.m.timing);
        let words = rig.call(&session, &[header(0x401, 0, 0)]);
        assert_eq!(words[..2], [0x0401_00C0, 0]);
        let time = u64::from(words[2]) | u64::from(words[3]) << 32;
        assert!((expected..expected + 2).contains(&time));
        rig.reply_after(3 * SECOND);
        time
    };
    // The clock of the test starts 1000 s after 2000.
    let first = time();
    assert!((1_000_000..1_000_100).contains(&first), "{first}");
    assert!((3000..3010).contains(&(time() - first)));
}

#[test]
fn each_hour_has_the_steps_of_the_settings() {
    let folder = Folder::new("steps");
    let (mut rig, _) = folder.start(None);
    rig.m.settings = Settings { steps_per_hour: 0x1234, ..Settings::default() }.into();
    let session = rig.connect("ptm:play").unwrap();
    let memory = rig.memory();
    let mut call = |hours, size| {
        rig.space().write(memory, [0xFFu8; 8]);
        let buffer = [mapped_buffer(size, perm::WRITE), memory.0];
        let reply = rig.call(&session, &[header(0xB, 3, 2), hours, 0, 0, buffer[0], buffer[1]]);
        (reply[0], reply[1], reply[2..4] == buffer, rig.space().read::<[u16; 4]>(memory))
    };
    assert_eq!(call(3, 6), (0x000B_0042, 0, true, [0x1234, 0x1234, 0x1234, 0xFFFF]));
    assert_eq!(call(0, 0), (0x000B_0042, 0, true, [0xFFFF; 4]));
    // The last is 6 in 32 bits.
    for (hours, size) in [(3, 8), (3, 4), (0x8000_0003, 6)] {
        assert_eq!(call(hours, size), (0x000B_0040, INVALID_BUFFER_DESCRIPTOR.0, false, [0xFFFF; 4]));
    }
}

#[test]
fn the_led_is_that_of_the_mcu() {
    let folder = Folder::new("led");
    let (mut rig, _) = folder.start(None);
    let session = rig.connect("ptm:sysm").unwrap();
    let mut pattern = vec![header(0x801, 25, 0), 0x00FF_0001];
    pattern.extend([0x8080_8080; 24]);
    let calls = [pattern, vec![header(0x802, 1, 0), 0x00FF_0002], vec![header(0x804, 1, 0), 0xF0F0]];

    // The console's own MCU module runs.
    for call in &calls {
        assert_eq!(rig.call(&session, call)[..2], [header((call[0] >> 16) as u16, 1, 0), u32::MAX]);
    }
    assert_eq!(rig.call(&session, &[header(0x803, 0, 0)])[..3], [header(0x803, 2, 0), u32::MAX, 0]);

    install::<Mcu>(&mut rig.m);
    let mut expected = crate::mcu::InfoLed::default();
    let header_of = |word: u32| bytemuck::cast(word);
    expected.set_pattern(Pattern { header: header_of(0x00FF_0001), r: [0x80; 32], g: [0x80; 32], b: [0x80; 32] });
    let led = |m: &mut Machine| m.with::<Mcu, _>(|mcu, _| mcu.led.clone()).unwrap();
    // The LED does not go on here: that is an event of the other core, which does not run.
    for (index, call) in calls.iter().enumerate() {
        assert_eq!(rig.call(&session, call)[..2], [header((call[0] >> 16) as u16, 1, 0), 0]);
        match index {
            0 => {}
            1 => expected.set_header(header_of(0x00FF_0002)),
            _ => expected.set_empty_battery_pattern(0xF0F0),
        }
        assert_eq!(led(&mut rig.m), expected);
    }
    assert_eq!(get(&mut rig, &session, 0x803), 0);
    rig.m.with::<Mcu, _>(|mcu, _| mcu.led.advance(SECOND, false));
    assert_eq!(get(&mut rig, &session, 0x803), 1);
}

#[test]
fn coins_are_made_once_and_kept() {
    let folder = Folder::new("coins");
    let dirs = folder.dirs();
    // Without the file it is the default, and asking makes none.
    assert_eq!(play_coins(&dirs), 42);
    assert!(!folder.coins().exists());

    drop(folder.start(None));
    // 2014-12-29, 0x7DE.
    let default = [0, 0x4F, 0, 0, 42, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xDE, 0x07, 12, 29];
    assert_eq!(std::fs::read(folder.coins()).unwrap(), default);

    // Only the total changes, and a start of the console keeps it.
    let mut file = default;
    file[8] = 0x77;
    std::fs::write(folder.coins(), file).unwrap();
    set_play_coins(&dirs, 300);
    file[4..6].copy_from_slice(&[0x2C, 0x01]);
    assert_eq!(std::fs::read(folder.coins()).unwrap(), file);
    drop(folder.start(None));
    assert_eq!((std::fs::read(folder.coins()).unwrap(), play_coins(&dirs)), (file.to_vec(), 300));

    // An archive that lost its file does not get another, as in the C++.
    std::fs::remove_file(folder.coins()).unwrap();
    set_play_coins(&dirs, 7);
    drop(folder.start(None));
    assert!(!folder.coins().exists());
    assert_eq!(play_coins(&dirs), 42);
}

#[test]
fn coins_can_be_set_before_the_first_start() {
    let folder = Folder::new("first");
    set_play_coins(&folder.dirs(), 7);
    assert_eq!(play_coins(&folder.dirs()), 7);
    drop(folder.start(None));
    assert_eq!(play_coins(&folder.dirs()), 7);
}

#[test]
fn a_loaded_state_has_one_timer_and_leaves_the_files_alone() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let folder = Folder::new(&format!("state-{mode:?}"));
        let (mut rig, _) = folder.start(Some((30, true)));
        rig.reply_after(SECOND / 2);
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, mode);
        rig.m.timing.save(&mut w);
        rig.m.with::<Ptm, _>(|ptm, _| ptm.save(&mut w));

        let (mut rig, phone) = folder.start(Some((100, false)));
        std::fs::write(folder.coins(), "changed since").unwrap();
        let mut r = StateReader::new(&state, mode);
        rig.m.timing.load(&mut r).unwrap();
        let ptm = |ptm: &mut Ptm, _: &mut Machine| {
            ptm.load(&mut r).unwrap();
            (ptm.level, ptm.charging, ptm.shell_open, ptm.pedometer_is_counting)
        };
        assert_eq!(rig.m.with(ptm), Some((2, true, true, false)));
        assert_eq!(std::fs::read(folder.coins()).unwrap(), b"changed since");
        // The next is due in half a second.
        rig.reply_after(SECOND * 10);
        assert_eq!(phone.0.lock().1, 10);
        assert_eq!(rig.m.kernel.battery(), (false, false, 5));
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ptm. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ptm:*`: battery, steps, play coins, power.

use crate::mcu::Mcu;
use bytemuck::{Pod, Zeroable, bytes_of, bytes_of_mut};
use cal3ds_api::settings::BatteryLevelSource;
use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter, code_of};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::archive::{Archive, ArchiveId, ArchivePath, FormatInfo, MediaType, Mode};
use cal3ds_fs::{errors, ext_save};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::timing::{EventId, ns_to_cycles};

/// Shared ext save data of the console's PTM.
const SHARED_DATA_ID: u64 = 0xF000_000B;
const COINS_FILE: &str = "/gamecoin.dat";
const UPDATE_NS: i64 = 1_000_000_000;

/// `gamecoin.dat`, <http://www.3dbrew.org/wiki/Extdata#Shared_Extdata_0xf000000b_gamecoin.dat>
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
struct GameCoins {
    magic: u32,
    total: u16,
    /// Of the date below.
    total_on_date: u16,
    /// All steps up to the last new coin, and those of its day.
    steps: u32,
    last_steps: u32,
    year: u16,
    month: u8,
    day: u8,
}
const DEFAULT_COINS: GameCoins =
    GameCoins { magic: 0x4F00, total: 42, total_on_date: 0, steps: 0, last_steps: 0, year: 2014, month: 12, day: 29 };

fn open_archive(dirs: &UserDirs) -> KResult<Box<dyn Archive>> {
    let path = ext_save::binary_path(MediaType::Nand, SHARED_DATA_ID);
    ext_save::factory(dirs, ArchiveId::SharedExtSaveData, None).open(&path, 0)
}
fn coins_path() -> ArchivePath {
    ArchivePath::Char(COINS_FILE.into())
}
impl GameCoins {
    /// The default for what cannot be read.
    fn read(dirs: &UserDirs) -> Self {
        let mut coins = DEFAULT_COINS;
        let result = open_archive(dirs)
            .and_then(|archive| archive.open_file(&coins_path(), Mode::READ_ONLY, 0))
            .and_then(|file| file.read(0, bytes_of_mut(&mut coins)));
        if let Err(error) = result {
            log::error!(target: "Service.PTM", "Could not read the game coin data: {error:?}");
        }
        coins
    }
    /// The archive is made if there is none. One without the file stays without, as in the C++.
    fn write(&self, dirs: &UserDirs) -> KResult {
        let archive = match open_archive(dirs) {
            Err(errors::NOT_FORMATTED) => {
                let path = ext_save::binary_path(MediaType::Nand, SHARED_DATA_ID);
                ext_save::create(dirs, None, &path, &FormatInfo::default(), 0, 0, None)?;
                let archive = open_archive(dirs)?;
                archive.create_file(&coins_path(), size_of::<Self>() as u64, 0)?;
                archive
            }
            archive => archive?,
        };
        let file = archive.open_file(&coins_path(), Mode(2), 0)?;
        file.write(0, bytes_of(self), true, false)?;
        file.close();
        Ok(())
    }
    fn store(&self, dirs: &UserDirs) {
        if let Err(error) = self.write(dirs) {
            log::error!(target: "Service.PTM", "Could not write the game coin data: {error:?}");
        }
    }
}

/// For the settings screen, which may ask without a game.
pub fn play_coins(dirs: &UserDirs) -> u16 {
    GameCoins::read(dirs).total
}
/// A game that reads the file at the same time may see half of it, as in the C++.
pub fn set_play_coins(dirs: &UserDirs, coins: u16) {
    GameCoins { total: coins, ..GameCoins::read(dirs) }.store(dirs);
}

/// `CheckNew3DS` with its whole reply, also for `apt`.
pub fn check_new_3ds(m: &Machine, r: &mut Request) {
    r.reply(ResultCode::SUCCESS, 2, 0).flag(m.settings.is_new_3ds);
}

pub struct Ptm {
    shell_open: bool,
    /// The charger counts as connected exactly while it charges. When the two differ is not known.
    charging: bool,
    /// From 1, critical, over 2, low, 3, half, and 4, mostly full, to 5.
    level: u8,
    pedometer_is_counting: bool,
    update_event: EventId,
}
impl Module for Ptm {
    const NAME: &'static str = "PTM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ptm:gets", kind: PortKind::Service, max_sessions: 26, commands: PTM_GETS },
        Port { name: "ptm:play", kind: PortKind::Service, max_sessions: 26, commands: PTM_PLAY },
        Port { name: "ptm:s", kind: PortKind::Service, max_sessions: 26, commands: PTM_SYSM },
        Port { name: "ptm:sysm", kind: PortKind::Service, max_sessions: 26, commands: PTM_SYSM },
        Port { name: "ptm:sets", kind: PortKind::Service, max_sessions: 1, commands: PTM_SETS },
        Port { name: "ptm:u", kind: PortKind::Service, max_sessions: 26, commands: PTM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        if matches!(open_archive(&m.dirs), Err(errors::NOT_FORMATTED)) {
            DEFAULT_COINS.store(&m.dirs);
        }
        let update_event = m.register_event("PTM::UpdateSharedPage", |m, _, late| {
            m.with::<Self, _>(|ptm, m| {
                ptm.update_shared_page(m);
                m.timing.schedule(ns_to_cycles(UPDATE_NS) - late, ptm.update_event, 0, None);
            });
        });
        // A state that is loaded after this has the event in its own queue, which takes the place of this one.
        m.timing.schedule(0, update_event, 0, None);
        Self { shell_open: true, charging: false, level: 5, pedometer_is_counting: false, update_event }
    }
}
impl State for Ptm {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"PTM ", 1, |w| {
            w.flag(self.shell_open);
            w.flag(self.charging);
            w.pod(&self.level);
            w.flag(self.pedometer_is_counting);
        });
    }
    /// Without the files: a rollback must not touch them.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"PTM ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.shell_open = r.flag()?;
            self.charging = r.flag()?;
            self.level = r.pod()?;
            self.pedometer_is_counting = r.flag()?;
            Ok(())
        })
    }
}
impl Ptm {
    fn update_shared_page(&mut self, m: &mut Machine) {
        (self.level, self.charging) = match m.settings.battery_state_source {
            // The levels of a 3DS are not linear: 1 is 1 to 5 %, 2 to 10 %, 3 to 30 %, 4 to 60 %, 5 the rest. That is not
            // practical for a phone, so these are, on purpose.
            BatteryLevelSource::System => {
                let (percent, charging) = m.host.battery().unwrap_or((100, true));
                (percent.min(100) / 25 + 1, charging)
            }
            BatteryLevelSource::Fixed => (m.settings.battery_level.min(4) + 1, m.settings.battery_charging),
        };
        m.kernel.set_battery(self.charging, self.charging, self.level);
    }
}

static PTM_GETS: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0401, name: "GetSystemTime", run: Some(Ptm::get_system_time) },
];

static PTM_PLAY: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0807, name: "GetPlayHistory", run: None },
    Command { id: 0x0808, name: "GetPlayHistoryStart", run: None },
    Command { id: 0x0809, name: "GetPlayHistoryLength", run: None },
    Command { id: 0x080B, name: "CalcPlayHistoryStart", run: None },
];

static PTM_SYSM: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: None },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
    Command { id: 0x0401, name: "SetRtcAlarmEx", run: None },
    Command { id: 0x0402, name: "ReplySleepQuery", run: None },
    Command { id: 0x0403, name: "NotifySleepPreparationComplete", run: None },
    Command { id: 0x0404, name: "SetWakeupTrigger", run: None },
    Command { id: 0x0405, name: "GetAwakeReason", run: None },
    Command { id: 0x0406, name: "RequestSleep", run: None },
    Command { id: 0x0407, name: "ShutdownAsync", run: None },
    Command { id: 0x0408, name: "Awake", run: None },
    Command { id: 0x0409, name: "RebootAsync", run: None },
    Command { id: 0x040A, name: "CheckNew3DS", run: Some(Ptm::check_new3_ds) },
    Command { id: 0x0801, name: "SetInfoLEDPattern", run: Some(Ptm::set_info_led_pattern) },
    Command { id: 0x0802, name: "SetInfoLEDPatternHeader", run: Some(Ptm::set_info_led_pattern_header) },
    Command { id: 0x0803, name: "GetInfoLEDStatus", run: Some(Ptm::get_info_led_status) },
    Command { id: 0x0804, name: "SetBatteryEmptyLEDPattern", run: Some(Ptm::set_battery_empty_led_pattern) },
    Command { id: 0x0805, name: "ClearStepHistory", run: None },
    Command { id: 0x0806, name: "SetStepHistory", run: None },
    Command { id: 0x0807, name: "GetPlayHistory", run: None },
    Command { id: 0x0808, name: "GetPlayHistoryStart", run: None },
    Command { id: 0x0809, name: "GetPlayHistoryLength", run: None },
    Command { id: 0x080A, name: "ClearPlayHistory", run: None },
    Command { id: 0x080B, name: "CalcPlayHistoryStart", run: None },
    Command { id: 0x080C, name: "SetUserTime", run: None },
    Command { id: 0x080D, name: "InvalidateSystemTime", run: None },
    Command { id: 0x080E, name: "NotifyPlayEvent", run: None },
    Command { id: 0x080F, name: "GetSoftwareClosedFlag", run: Some(Ptm::get_software_closed_flag) },
    Command { id: 0x0810, name: "ClearSoftwareClosedFlag", run: None },
    Command { id: 0x0811, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0812, name: "IsShutdownByBatteryEmpty", run: None },
    Command { id: 0x0813, name: "FormatSavedata", run: None },
    Command { id: 0x0814, name: "GetLegacyJumpProhibitedFlag", run: None },
    Command { id: 0x0818, name: "ConfigureNew3DSCPU", run: None },
];

static PTM_SETS: &[Command<Ptm>] = &[Command { id: 0x0001, name: "SetSystemTime", run: None }];

static PTM_U: &[Command<Ptm>] = &[
    Command { id: 0x0001, name: "RegisterAlarmClient", run: None },
    Command { id: 0x0002, name: "SetRtcAlarm", run: None },
    Command { id: 0x0003, name: "GetRtcAlarm", run: None },
    Command { id: 0x0004, name: "CancelRtcAlarm", run: None },
    Command { id: 0x0005, name: "GetAdapterState", run: Some(Ptm::get_adapter_state) },
    Command { id: 0x0006, name: "GetShellState", run: Some(Ptm::get_shell_state) },
    Command { id: 0x0007, name: "GetBatteryLevel", run: Some(Ptm::get_battery_level) },
    Command { id: 0x0008, name: "GetBatteryChargeState", run: Some(Ptm::get_battery_charge_state) },
    Command { id: 0x0009, name: "GetPedometerState", run: Some(Ptm::get_pedometer_state) },
    Command { id: 0x000A, name: "GetStepHistoryEntry", run: None },
    Command { id: 0x000B, name: "GetStepHistory", run: Some(Ptm::get_step_history) },
    Command { id: 0x000C, name: "GetTotalStepCount", run: Some(Ptm::get_total_step_count) },
    Command { id: 0x000D, name: "SetPedometerRecordingMode", run: None },
    Command { id: 0x000E, name: "GetPedometerRecordingMode", run: None },
    Command { id: 0x000F, name: "GetStepHistoryAll", run: None },
];

/// `ptm:sysm` sets the LED through `mcu::RTC`. Fails if the console's own module runs in its place.
fn with_mcu<R>(m: &mut Machine, f: impl FnOnce(&mut Mcu) -> R) -> KResult<R> {
    m.with::<Mcu, _>(|mcu, _| f(mcu)).ok_or(ResultCode::UNKNOWN)
}
fn reply_flag(r: &mut Request, value: bool) -> KResult {
    r.reply(ResultCode::SUCCESS, 2, 0).flag(value);
    Ok(())
}

// Handlers of the tables above.
impl Ptm {
    /// Whether this is the same as [`Self::get_battery_charge_state`] on the console is not known. It may be another part
    /// of the hardware.
    fn get_adapter_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        reply_flag(r, self.charging)
    }
    fn get_shell_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        reply_flag(r, self.shell_open)
    }
    fn get_battery_level(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.level);
        Ok(())
    }
    fn get_battery_charge_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        reply_flag(r, self.charging)
    }
    fn get_pedometer_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        reply_flag(r, self.pedometer_is_counting)
    }
    /// As many steps in each hour as the settings say.
    fn get_step_history(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (hours, start_time, buffer) = (args.raw::<u32>()?, args.raw::<u64>()?, args.mapped()?);
        log::warn!(
            target: "Service.PTM",
            "(STUBBED) called, from time(raw): {start_time:#x}, for {hours} hours"
        );
        // The C++ ends the program.
        if u64::from(hours) * 2 != u64::from(buffer.len()) {
            log::error!(target: "Service.PTM", "Buffer for steps count has incorrect size {:#X}", buffer.len());
            return Err(INVALID_BUFFER_DESCRIPTOR);
        }
        buffer.write(0, &m.settings.steps_per_hour.to_le_bytes().repeat(hours as usize))?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }
    fn get_total_step_count(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.PTM", "(STUBBED) called");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
    /// Milliseconds since 2000.
    fn get_system_time(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let time = m.kernel.console_time_since_2000_ms(&m.timing);
        r.reply(ResultCode::SUCCESS, 3, 0).raw(time);
        Ok(())
    }
    fn check_new3_ds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        check_new_3ds(m, r);
        Ok(())
    }
    fn set_info_led_pattern(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let pattern = r.args().raw()?;
        with_mcu(m, |mcu| mcu.led.set_pattern(pattern))?;
        r.reply_ok();
        Ok(())
    }
    fn set_info_led_pattern_header(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let header = r.args().raw()?;
        with_mcu(m, |mcu| mcu.led.set_header(header))?;
        r.reply_ok();
        Ok(())
    }
    /// Whether the pattern has come to its last colour.
    fn get_info_led_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let finished = with_mcu(m, |mcu| mcu.led.is_finished());
        // An error has the value as well.
        r.reply(code_of(&finished), 2, 0).flag(finished.unwrap_or(false));
        Ok(())
    }
    fn set_battery_empty_led_pattern(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let pattern = r.args().raw()?;
        with_mcu(m, |mcu| mcu.led.set_empty_battery_pattern(pattern))?;
        r.reply_ok();
        Ok(())
    }
    /// Whether the last FIRM wants the dialog that says a program was closed.
    fn get_software_closed_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.PTM", "(STUBBED) called");
        reply_flag(r, false)
    }
}

#[cfg(test)]
mod tests;

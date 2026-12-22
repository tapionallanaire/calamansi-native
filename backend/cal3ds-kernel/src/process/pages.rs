// SPDX-License-Identifier: GPL-3.0-or-later
//! The two pages that the kernel shows to every process: configuration (`config_mem.cpp`) and shared page
//! (`shared_page.cpp`). Both live in guest memory, so a state has them.
//!
//! <http://3dbrew.org/wiki/Configuration_Memory>

use crate::Machine;
use crate::kernel::Kernel;
use crate::timing::{CLOCK_HZ, Timing, cycles_to_us, ms_to_cycles};
use cal3ds_api::regions::{AXI_WRAM_PADDR, CONFIG_MEMORY_SIZE, PAGE_SIZE};
use cal3ds_api::settings::InitClock;
use cal3ds_api::{PAddr, Pod, Settings};
use cal3ds_common::math::local_unix_seconds;

/// Offsets in the configuration page.
mod config {
    pub const KERNEL_VERSION_MIN: u32 = 0x02;
    pub const KERNEL_VERSION_MAJ: u32 = 0x03;
    pub const NS_TID: u32 = 0x08;
    pub const SYS_CORE_VER: u32 = 0x10;
    pub const UNIT_INFO: u32 = 0x14;
    pub const PREV_FIRM: u32 = 0x16;
    pub const CTR_SDK_VER: u32 = 0x18;
    pub const APP_MEM_TYPE: u32 = 0x30;
    /// Sizes of the application, system and base region.
    pub const APP_MEM_ALLOC: u32 = 0x40;
    pub const FIRM_VERSION_MIN: u32 = 0x62;
    pub const FIRM_VERSION_MAJ: u32 = 0x63;
    pub const FIRM_SYS_CORE_VER: u32 = 0x64;
    pub const FIRM_CTR_SDK_VER: u32 = 0x68;
}
/// Offsets in the shared page.
mod shared {
    pub const DATE_TIME_COUNTER: u32 = 0x00;
    pub const RUNNING_HW: u32 = 0x04;
    /// Time, tick when it was that time, ticks per second, offset: 64 bits each.
    pub const DATE_TIME: [u32; 2] = [0x20, 0x40];
    pub const WIFI_MAC: u32 = 0x60;
    pub const WIFI_LINK_LEVEL: u32 = 0x66;
    pub const WIFI_STATE: u32 = 0x67;
    pub const SLIDER_3D: u32 = 0x80;
    pub const LED_3D: u32 = 0x84;
    pub const BATTERY: u32 = 0x85;
    pub const UNKNOWN: u32 = 0x86;
}

/// 1900, the console's own start of time, to 2000, before which its clock cannot be set.
const MS_FROM_1900_TO_2000: u64 = 3_155_673_600_000;
const UNIX_2000: i64 = 946_684_800;

const UPDATE_TIME_EVENT: &str = "SharedPage::UpdateTimeCallback";
const UPDATE_TIME_MS: i64 = 60 * 60 * 1000;

const WIFI_BEST: u8 = 3;
const WIFI_INTERNET: u8 = 2;
/// Completely full.
const BATTERY_FULL: u8 = 5;

/// What the console's clock shows at boot, in seconds since 2000, for [`Kernel::init_memory`]. `movie` is the time in a
/// movie's header, in seconds since 1970. A time before 2000 counts as 2000.
pub fn initial_time(settings: &Settings, movie: Option<u64>) -> u64 {
    let since = |time: u64| i64::try_from(time).unwrap_or(i64::MAX).saturating_sub(local_2000());
    let since_2000 = match (movie.filter(|time| *time != 0), settings.init_clock) {
        (Some(time), _) => since(time),
        (None, InitClock::FixedTime) => since(settings.init_time),
        (None, InitClock::SystemTime) => local_unix_seconds() - UNIX_2000 + clock_offset(settings.init_time_offset),
    };
    // The movie's header is a file's: its milliseconds have to fit too.
    since_2000.clamp(0, i64::MAX / 1000) as u64
}
/// The settings screen stores days with their sign, and the time of day behind them always goes forward.
fn clock_offset(setting: i64) -> i64 {
    const DAY: i64 = 86_400;
    setting / DAY * DAY + (setting % DAY).abs()
}
/// Start of 2000 on a clock of the user, in seconds since 1970 in UTC. A fixed time is stored as UTC and was typed in as
/// local time.
fn local_2000() -> i64 {
    /// `struct tm`: seconds, minutes, hours, day, month, years since 1900, weekday, day of the year, daylight saving
    /// time. Other fields that a system has behind these are not read.
    #[repr(C, align(8))]
    struct Tm([i32; 16]);
    unsafe extern "C" {
        #[cfg_attr(windows, link_name = "_mktime64")]
        fn mktime(tm: *mut Tm) -> i64;
    }
    let mut tm = Tm([0; 16]);
    (tm.0[3], tm.0[5]) = (1, 100);
    // SAFETY: large enough for the `struct tm` of the 64-bit systems this runs on, whose `time_t` has 64 bits.
    let time = unsafe { mktime(&mut tm) };
    if time == -1 { UNIX_2000 } else { time }
}

/// The configuration page.
impl Kernel {
    fn put<T: Pod>(&self, page: PAddr, offset: u32, value: T) {
        self.mem.write_phys(page.offset(offset), bytemuck::bytes_of(&value));
    }
    fn peek<T: Pod>(&self, page: PAddr, offset: u32) -> T {
        let field = self.mem.phys(page.offset(offset), size_of::<T>() as u32);
        field.and_then(|field| field.read(0)).unwrap_or_else(T::zeroed)
    }

    pub(super) fn init_config_page(&mut self, layout: u8, sizes: [u32; 3]) {
        let page = PAddr(AXI_WRAM_PADDR);
        self.memory.config_page = page;
        self.put(page, 0, [0u8; PAGE_SIZE as usize]);
        // Values of firmware 11.17.0-50E.
        self.put(page, config::KERNEL_VERSION_MIN, 0x3A_u8);
        self.put(page, config::KERNEL_VERSION_MAJ, 2u8);
        self.put(page, config::NS_TID, 0x0004_0130_0000_8002_u64);
        self.put(page, config::SYS_CORE_VER, 2u32);
        // Bit 0: sold in shops.
        self.put(page, config::UNIT_INFO, 1u8);
        self.put(page, config::PREV_FIRM, 1u8);
        self.put(page, config::CTR_SDK_VER, 0xF450_u32);
        self.put(page, config::FIRM_VERSION_MIN, 0x3A_u8);
        self.put(page, config::FIRM_VERSION_MAJ, 2u8);
        self.put(page, config::FIRM_SYS_CORE_VER, 2u32);
        self.put(page, config::FIRM_CTR_SDK_VER, 0xF450_u32);
        self.put(page, config::APP_MEM_TYPE, u32::from(layout));
        self.put(page, config::APP_MEM_ALLOC, sizes);
    }
    /// Memory of the application as the configuration page says it. The process manager changes it with
    /// `svcSetResourceLimitLimitValues`, and the plugin loader takes its own part off.
    pub fn reported_app_memory(&self) -> u32 {
        self.peek(self.memory.config_page, config::APP_MEM_ALLOC)
    }
    pub fn set_reported_app_memory(&mut self, size: u32) {
        self.put(self.memory.config_page, config::APP_MEM_ALLOC, size);
    }
}

/// The shared page.
impl Kernel {
    pub(super) fn init_shared_page(&mut self, init_time: Option<u64>) {
        let page = PAddr(AXI_WRAM_PADDR + CONFIG_MEMORY_SIZE);
        self.memory.shared_page = page;
        self.put(page, 0, [0u8; PAGE_SIZE as usize]);
        // A product.
        self.put(page, shared::RUNNING_HW, 1u8);
        // Some games wait until this is 1 before they ask for the one above.
        self.put(page, shared::UNKNOWN, 1u8);
        // Until PTM says otherwise.
        self.set_battery(false, false, BATTERY_FULL);
        // As if NDM had connected. To be removed once it is known how it does that at boot with the help of AC.
        self.set_wifi_link_level(WIFI_BEST);
        self.set_wifi_state(WIFI_INTERNET);
        // The time at tick 0, from which the first update works out the time it is.
        let seconds = init_time.unwrap_or_else(|| initial_time(&Settings::default(), None));
        let time = MS_FROM_1900_TO_2000 + seconds * 1000;
        self.put(page, shared::DATE_TIME[1], [time, 0]);
    }
    fn shared_page_put<T: Pod>(&self, offset: u32, value: T) {
        self.put(self.memory.shared_page, offset, value);
    }

    pub fn set_mac_address(&mut self, mac: [u8; 6]) {
        self.shared_page_put(shared::WIFI_MAC, mac);
    }
    /// 0 is off, 3 the best.
    pub fn set_wifi_link_level(&mut self, level: u8) {
        self.shared_page_put(shared::WIFI_LINK_LEVEL, level);
    }
    /// 0 is invalid, 1 on, 2 internet, 3, 4 and 6 local, 7 off.
    pub fn set_wifi_state(&mut self, state: u8) {
        self.shared_page_put(shared::WIFI_STATE, state);
    }
    /// `level` goes from 1, critical, to 5, full.
    pub fn set_battery(&mut self, charging: bool, connected: bool, level: u8) {
        let state = u8::from(connected) | u8::from(charging) << 1 | (level & 7) << 2;
        self.shared_page_put(shared::BATTERY, state);
    }
    /// Charging, connected and level, as [`Self::set_battery`] got them.
    pub fn battery(&self) -> (bool, bool, u8) {
        let state: u8 = self.peek(self.memory.shared_page, shared::BATTERY);
        (state & 2 != 0, state & 1 != 0, state >> 2 & 7)
    }
    /// The slider from 0 to 1, and its light. HID knows only the one and GSP only the other: see
    /// [`Self::set_3d_slider_value`] and [`Self::set_3d_led`].
    pub fn set_3d_slider(&mut self, value: f32, led: bool) {
        self.set_3d_slider_value(value);
        self.set_3d_led(led.into());
    }
    pub fn set_3d_slider_value(&mut self, value: f32) {
        self.shared_page_put(shared::SLIDER_3D, value);
    }
    pub fn set_3d_led(&mut self, state: u8) {
        self.shared_page_put(shared::LED_3D, state);
    }

    /// Milliseconds since 1900, from the emulated clock.
    pub fn console_time_ms(&self, timing: &Timing) -> u64 {
        self.time_at(timing.global_ticks())
    }
    /// Milliseconds since 2000, for PTM and News.
    pub fn console_time_since_2000_ms(&self, timing: &Timing) -> u64 {
        self.console_time_ms(timing) - MS_FROM_1900_TO_2000
    }
    /// The way a program does it: the time in the page and what has passed since. So the page is all that a state needs
    /// to keep of the clock.
    fn time_at(&self, ticks: i64) -> u64 {
        let page = self.memory.shared_page;
        let counter: u32 = self.peek(page, shared::DATE_TIME_COUNTER);
        // The first update goes to the second place, and so does the time at the start.
        let last = shared::DATE_TIME[usize::from(counter == 0 || counter % 2 == 1)];
        let [time, updated] = self.peek::<[u64; 2]>(page, last);
        let passed = cycles_to_us(ticks - updated as i64) / 1000;
        time.saturating_add_signed(passed).max(MS_FROM_1900_TO_2000)
    }
    /// The C++ timing event "SharedPage::UpdateTimeCallback". [`Machine::start_shared_page`] has it called.
    pub fn update_time_page(&mut self, timing: &Timing) {
        let page = self.memory.shared_page;
        let counter: u32 = self.peek(page, shared::DATE_TIME_COUNTER);
        let next = shared::DATE_TIME[usize::from(counter.is_multiple_of(2))];
        let ticks = timing.ticks();
        self.put(page, next, [self.time_at(ticks), ticks as u64, CLOCK_HZ, 0]);
        self.put(page, shared::DATE_TIME_COUNTER, counter.wrapping_add(1));
    }
}

impl Machine {
    /// Once at boot, after [`Machine::register_kernel_events`]: the hourly update of the time, the first at once, and
    /// the 3D slider from the settings.
    pub fn start_shared_page(&mut self) {
        let event = self.register_event(UPDATE_TIME_EVENT, |m, _, late| {
            m.kernel.update_time_page(&m.timing);
            let event = m.timing.register(UPDATE_TIME_EVENT);
            m.timing.schedule(ms_to_cycles(UPDATE_TIME_MS) - late, event, 0, None);
        });
        self.timing.schedule(0, event, 0, Some(0));
        self.kernel.set_3d_slider_value(self.settings.factor_3d as f32 / 100.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_starts_as_the_settings_say() {
        let mut settings = Settings { init_clock: InitClock::FixedTime, ..Settings::default() };
        settings.init_time = (local_2000() + 86_400) as u64;
        assert_eq!(initial_time(&settings, None), 86_400);
        assert_eq!(initial_time(&settings, Some(0)), 86_400);
        assert_eq!(initial_time(&settings, Some(settings.init_time + 5)), 86_405);
        for broken in [1 << 63, u64::MAX] {
            assert!(initial_time(&settings, Some(broken)).checked_mul(1000).is_some_and(|ms| ms < u64::MAX / 2));
        }
        settings.init_time = 1000;
        assert_eq!(initial_time(&settings, None), 0);
        assert!((local_2000() - UNIX_2000).abs() <= 14 * 3600);

        settings.init_clock = InitClock::SystemTime;
        let now = initial_time(&settings, None) as i64;
        assert!((now + UNIX_2000 - local_unix_seconds()).abs() <= 1);
        // The same moment as a fixed time, which knows nothing of daylight saving time or of a zone that changed.
        let unix = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let ahead = now - initial_time(&settings, Some(unix)) as i64;
        assert!(ahead.abs() <= 3 * 3600 + 1 && (ahead + 1).rem_euclid(900) <= 2, "{ahead}");
        assert_eq!([90_061, -86_400, -90_061].map(clock_offset), [90_061, -86_400, -86_400 + 3661]);
        settings.init_time_offset = -90_061;
        assert!((initial_time(&settings, None) as i64 - now + 82_739).abs() <= 1);
    }
}

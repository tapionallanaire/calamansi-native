// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/apt.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! `ns:s` and `ns:c`: title launches asked for by the system. The launch is in `title_launch`.

use crate::apt::Apt;
use crate::{applet_manager, title_launch};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_fs::archive::MediaType;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::process::MemoryMode;

/// What it knows is `Apt`'s.
pub struct Ns;
impl Module for Ns {
    const NAME: &'static str = "NS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ns:s", kind: PortKind::Service, max_sessions: 3, commands: NS_S },
        Port { name: "ns:c", kind: PortKind::Service, max_sessions: 1, commands: NS_C },
    ];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Ns {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

static NS_S: &[Command<Ns>] = &[
    Command { id: 0x0001, name: "LaunchFIRM", run: None },
    Command { id: 0x0002, name: "LaunchTitle", run: None },
    Command { id: 0x0003, name: "TerminateApplication", run: None },
    Command { id: 0x0004, name: "TerminateProcess", run: None },
    Command { id: 0x0005, name: "LaunchApplicationFIRM", run: None },
    Command { id: 0x0006, name: "SetWirelessRebootInfo", run: Some(Ns::set_wireless_reboot_info) },
    Command { id: 0x0007, name: "CardUpdateInitialize", run: Some(Ns::card_update_initialize) },
    Command { id: 0x0008, name: "CardUpdateShutdown", run: None },
    Command { id: 0x000D, name: "SetTWLBannerHMAC", run: None },
    Command { id: 0x000E, name: "ShutdownAsync", run: Some(Ns::shutdown_async) },
    Command { id: 0x0010, name: "RebootSystem", run: Some(Ns::reboot_system) },
    Command { id: 0x0011, name: "TerminateTitle", run: None },
    Command { id: 0x0012, name: "SetApplicationCpuTimeLimit", run: None },
    Command { id: 0x0015, name: "LaunchApplication", run: None },
    Command { id: 0x0016, name: "RebootSystemClean", run: Some(Ns::reboot_system_clean) },
];

static NS_C: &[Command<Ns>] = &[
    Command { id: 0x0001, name: "LockSpecialContent", run: None },
    Command { id: 0x0002, name: "UnlockSpecialContent", run: None },
];

// Handlers of the tables above.
impl Ns {
    fn set_wireless_reboot_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let info = args.static_buffer()?;
        m.with::<Apt, _>(|apt, _| apt.set_wireless_reboot_info(info));
        r.reply_ok();
        Ok(())
    }
    fn card_update_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        // No card has an update.
        const NOT_NEEDED: ResultCode =
            ResultCode::new(11, ErrorModule::CUP, ErrorSummary::NothingHappened, ErrorLevel::Status);
        Err(NOT_NEEDED)
    }
    fn shutdown_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        applet_manager::request_shutdown(m);
        r.reply_ok();
        Ok(())
    }
    fn reboot_system(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (launches_title, title_id, media) = (args.flag()?, args.raw::<u64>()?, args.raw::<u8>()?);
        args.skip(1);
        let mode = MemoryMode::from_raw(args.raw()?);
        if launches_title {
            let media = match media {
                0 => MediaType::Nand,
                1 => MediaType::Sdmc,
                _ => MediaType::GameCard,
            };
            title_launch::reboot(m, media, title_id, mode);
        } else {
            title_launch::reset(m);
        }
        r.reply_ok();
        Ok(())
    }
    fn reboot_system_clean(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        title_launch::reset(m);
        r.reply_ok();
        Ok(())
    }
}

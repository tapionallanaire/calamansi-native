// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-ipc`: APT:A/S/U and NS:C/S commands, shared font, BCFNT.
//!
//! `ns:s` and `ns:c`: title launches asked for by the system. The launch is in `title_launch`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Ns {
    _private: (),
}
impl Module for Ns {
    const NAME: &'static str = "NS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ns:s", kind: PortKind::Service, max_sessions: 3, commands: NS_S },
        Port { name: "ns:c", kind: PortKind::Service, max_sessions: 1, commands: NS_C },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-apt-ipc")
    }
}
impl State for Ns {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-apt-ipc")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-apt-ipc")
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
        todo!("svc-a-apt-ipc")
    }
    fn card_update_initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn shutdown_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn reboot_system(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
    fn reboot_system_clean(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-apt-ipc")
    }
}

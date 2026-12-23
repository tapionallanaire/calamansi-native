// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ac. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! `ac:i` and `ac:u`: the internet connection.

use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Event;

/// Bytes of an `ACConfig`. The default one is all zeroes, and nothing changes it.
const CONFIG_SIZE: usize = 0x200;
/// `Status`: the internet can be reached.
const STATUS_INTERNET: u32 = 3;
/// `WifiStatus`: connected with the first of the three connection settings.
const WIFI_CONNECTED_SLOT1: u32 = 1;

/// Results of `CancelConnectAsync`, with a connection and without.
const ALREADY_CONNECTED: ResultCode =
    ResultCode::new(301, ErrorModule::AC, ErrorSummary::InvalidState, ErrorLevel::Usage);
const NOT_CONNECTED: ResultCode = ResultCode::new(302, ErrorModule::AC, ErrorSummary::InvalidState, ErrorLevel::Usage);

#[derive(Default)]
pub struct Ac {
    connected: bool,
    close_event: Option<KRef>,
    connect_event: Option<KRef>,
    disconnect_event: Option<KRef>,
    beacon_not_found_event: Option<KRef>,
}
impl Module for Ac {
    const NAME: &'static str = "AC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ac:i", kind: PortKind::Service, max_sessions: 10, commands: AC_I },
        Port { name: "ac:u", kind: PortKind::Service, max_sessions: 10, commands: AC_U },
    ];

    fn create(_: &mut Machine) -> Self {
        Self::default()
    }
}
impl State for Ac {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"AC  ", 1, |w| {
            w.flag(self.connected);
            for event in [&self.close_event, &self.connect_event, &self.disconnect_event, &self.beacon_not_found_event]
            {
                w.object(event.as_ref());
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(*b"AC  ", |r, version| match version {
            1 => Ok(Self {
                connected: r.flag()?,
                close_event: r.object()?,
                connect_event: r.object()?,
                disconnect_event: r.object()?,
                beacon_not_found_event: r.object()?,
            }),
            found => Err(StateError::Version { found, want: 1 }),
        })?;
        Ok(())
    }
}

static AC_I: &[Command<Ac>] = &[
    Command { id: 0x0001, name: "CreateDefaultConfig", run: Some(Ac::create_default_config) },
    Command { id: 0x0004, name: "ConnectAsync", run: Some(Ac::connect_async) },
    Command { id: 0x0005, name: "GetConnectResult", run: Some(Ac::get_connect_result) },
    Command { id: 0x0007, name: "CancelConnectAsync", run: Some(Ac::cancel_connect_async) },
    Command { id: 0x0008, name: "CloseAsync", run: Some(Ac::close_async) },
    Command { id: 0x0009, name: "GetCloseResult", run: Some(Ac::get_close_result) },
    Command { id: 0x000A, name: "GetLastErrorCode", run: None },
    Command { id: 0x000C, name: "GetStatus", run: Some(Ac::get_status) },
    Command { id: 0x000D, name: "GetWifiStatus", run: Some(Ac::get_wifi_status) },
    Command { id: 0x000E, name: "GetCurrentAPInfo", run: None },
    Command { id: 0x0010, name: "GetCurrentNZoneInfo", run: None },
    Command { id: 0x0011, name: "GetNZoneApNumService", run: None },
    Command { id: 0x001D, name: "ScanAPs", run: None },
    Command { id: 0x0024, name: "AddDenyApType", run: None },
    Command { id: 0x0027, name: "GetInfraPriority", run: Some(Ac::get_infra_priority) },
    Command { id: 0x002D, name: "SetRequestEulaVersion", run: Some(Ac::set_request_eula_version) },
    Command { id: 0x002F, name: "GetNZoneBeaconNotFoundEvent", run: Some(Ac::get_n_zone_beacon_not_found_event) },
    Command { id: 0x0030, name: "RegisterDisconnectEvent", run: Some(Ac::register_disconnect_event) },
    Command { id: 0x0036, name: "GetConnectingProxyEnable", run: Some(Ac::get_connecting_proxy_enable) },
    Command { id: 0x003C, name: "GetAPSSIDList", run: None },
    Command { id: 0x003E, name: "IsConnected", run: Some(Ac::is_connected) },
    Command { id: 0x0040, name: "SetClientVersion", run: Some(Ac::set_client_version) },
];

static AC_U: &[Command<Ac>] = &[
    Command { id: 0x0001, name: "CreateDefaultConfig", run: Some(Ac::create_default_config) },
    Command { id: 0x0004, name: "ConnectAsync", run: Some(Ac::connect_async) },
    Command { id: 0x0005, name: "GetConnectResult", run: Some(Ac::get_connect_result) },
    Command { id: 0x0007, name: "CancelConnectAsync", run: Some(Ac::cancel_connect_async) },
    Command { id: 0x0008, name: "CloseAsync", run: Some(Ac::close_async) },
    Command { id: 0x0009, name: "GetCloseResult", run: Some(Ac::get_close_result) },
    Command { id: 0x000A, name: "GetLastErrorCode", run: None },
    Command { id: 0x000C, name: "GetStatus", run: Some(Ac::get_status) },
    Command { id: 0x000D, name: "GetWifiStatus", run: Some(Ac::get_wifi_status) },
    Command { id: 0x000E, name: "GetCurrentAPInfo", run: None },
    Command { id: 0x0010, name: "GetCurrentNZoneInfo", run: None },
    Command { id: 0x0011, name: "GetNZoneApNumService", run: None },
    Command { id: 0x001D, name: "ScanAPs", run: None },
    Command { id: 0x0024, name: "AddDenyApType", run: None },
    Command { id: 0x0027, name: "GetInfraPriority", run: Some(Ac::get_infra_priority) },
    Command { id: 0x002D, name: "SetRequestEulaVersion", run: Some(Ac::set_request_eula_version) },
    Command { id: 0x002F, name: "GetNZoneBeaconNotFoundEvent", run: Some(Ac::get_n_zone_beacon_not_found_event) },
    Command { id: 0x0030, name: "RegisterDisconnectEvent", run: Some(Ac::register_disconnect_event) },
    Command { id: 0x0036, name: "GetConnectingProxyEnable", run: Some(Ac::get_connecting_proxy_enable) },
    Command { id: 0x003C, name: "GetAPSSIDList", run: None },
    Command { id: 0x003E, name: "IsConnected", run: Some(Ac::is_connected) },
    Command { id: 0x0040, name: "SetClientVersion", run: Some(Ac::set_client_version) },
];

/// The event that a command has after its process id. `None` for a null handle, and for an object of another kind.
fn event_argument(m: &Machine, r: &mut Request) -> KResult<Option<KRef>> {
    let mut args = r.args();
    args.skip(2); // Process id
    Ok(args.object()?.filter(|object| m.kernel.get::<Event>(object.id()).is_some()))
}
fn set_name(m: &mut Machine, event: &KRef, name: &str) {
    if let Some(event) = m.kernel.get_mut::<Event>(event.id()) {
        event.name = name.into();
    }
}

// Handlers of the tables above. Most are stubs: the console is always connected.
impl Ac {
    fn create_default_config(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, vec![0; CONFIG_SIZE]);
        log::warn!(target: "Service.AC", "(STUBBED) CreateDefaultConfig");
        Ok(())
    }
    /// Connects at once.
    fn connect_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.connect_event = event_argument(m, r)?;
        if let Some(event) = &self.connect_event {
            set_name(m, event, "AC:connect_event");
            m.signal(event.id());
            self.connected = true;
        }
        r.reply_ok();
        log::warn!(target: "Service.AC", "(STUBBED) ConnectAsync");
        Ok(())
    }
    fn get_connect_result(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        log::warn!(target: "Service.AC", "(STUBBED) GetConnectResult");
        Ok(())
    }
    fn cancel_connect_async(&mut self, _: &mut Machine, _: &mut Request) -> KResult {
        log::warn!(target: "Service.AC", "(STUBBED) CancelConnectAsync");
        Err(if self.connected { ALREADY_CONNECTED } else { NOT_CONNECTED })
    }
    fn close_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.close_event = event_argument(m, r)?;
        if let Some(event) = self.disconnect_event.as_ref().filter(|_| self.connected) {
            m.signal(event.id());
        }
        if let Some(event) = &self.close_event {
            set_name(m, event, "AC:close_event");
            m.signal(event.id());
        }
        self.connected = false;
        r.reply_ok();
        Ok(())
    }
    fn get_close_result(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        log::warn!(target: "Service.AC", "(STUBBED) GetCloseResult");
        Ok(())
    }
    fn get_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(STATUS_INTERNET);
        Ok(())
    }
    fn get_wifi_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(WIFI_CONNECTED_SLOT1);
        Ok(())
    }
    /// The priority is 0 whatever the `ACConfig` of the command says.
    fn get_infra_priority(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        log::warn!(target: "Service.AC", "(STUBBED) GetInfraPriority");
        Ok(())
    }
    /// Gives the `ACConfig` back as it came.
    // TODO of the C++: keep it.
    fn set_request_eula_version(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (major, minor) = (args.raw::<u8>()?, args.raw::<u8>()?);
        let config = args.static_buffer()?;
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, config);
        log::warn!(target: "Service.AC", "(STUBBED) SetRequestEulaVersion major={major}, minor={minor}");
        Ok(())
    }
    /// There is no Nintendo Zone, so the event comes at once. The C++ ends the program if there is none.
    fn get_n_zone_beacon_not_found_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.beacon_not_found_event = event_argument(m, r)?;
        if let Some(event) = &self.beacon_not_found_event {
            m.signal(event.id());
        }
        r.reply_ok();
        log::warn!(target: "Service.AC", "(STUBBED) GetNZoneBeaconNotFoundEvent");
        Ok(())
    }
    fn register_disconnect_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.disconnect_event = event_argument(m, r)?;
        if let Some(event) = &self.disconnect_event {
            set_name(m, event, "AC:disconnect_event");
        }
        r.reply_ok();
        log::warn!(target: "Service.AC", "(STUBBED) RegisterDisconnectEvent");
        Ok(())
    }
    fn get_connecting_proxy_enable(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(false);
        log::warn!(target: "Service.AC", "(STUBBED) GetConnectingProxyEnable");
        Ok(())
    }
    fn is_connected(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [unknown, descriptor, param] = r.args().raw::<[u32; 3]>()?;
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.connected);
        log::debug!(target: "Service.AC", "(STUBBED) IsConnected unk={unknown:#010X} descriptor={descriptor:#010X} param={param:#010X}");
        Ok(())
    }
    fn set_client_version(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let version = r.args().raw::<u32>()?;
        log::warn!(target: "Service.AC", "(STUBBED) SetClientVersion {version:#010X}");
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::StateMode;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{CALLING_PID, copy_handles, header, static_buffer};
    use cal3ds_kernel::objects::Reset;

    const CONFIG: u32 = CONFIG_SIZE as u32;

    fn event(rig: &mut Rig) -> (KRef, u32) {
        let event = rig.m.kernel.create_event(Reset::OneShot, "");
        let handle = rig.give(&event);
        (event, handle)
    }
    /// Whether it is signalled, which it no longer is after this, and its name.
    fn take(rig: &mut Rig, event: &KRef) -> (bool, String) {
        let event = rig.m.kernel.get_mut::<Event>(event.id()).unwrap();
        (std::mem::take(&mut event.signalled), event.name.clone())
    }
    fn with_event(id: u16, handle: u32) -> [u32; 5] {
        [header(id, 0, 4), CALLING_PID, 0, copy_handles(1), handle]
    }

    #[test]
    fn connects_and_closes() {
        let mut rig = Rig::new();
        install::<Ac>(&mut rig.m);
        let (user, system) = (rig.connect("ac:u").unwrap(), rig.connect("ac:i").unwrap());
        let is_connected = [header(0x3E, 1, 2), 0, CALLING_PID, 0];
        let cancel = [header(7, 0, 2), CALLING_PID, 0];
        assert_eq!(rig.call(&user, &is_connected)[..3], [header(0x3E, 2, 0), 0, 0]);
        assert_eq!(rig.call(&user, &cancel)[..2], [header(7, 1, 0), 0xE0A0_9D2E]);
        // Without an event there is no connection.
        assert_eq!(rig.call(&user, &with_event(4, 0))[1], 0);
        assert_eq!(rig.call(&user, &is_connected)[2], 0);

        let (connect, handle) = event(&mut rig);
        assert_eq!(rig.call(&user, &with_event(4, handle))[..2], [header(4, 1, 0), 0]);
        assert_eq!(take(&mut rig, &connect), (true, "AC:connect_event".into()));
        // Both services share the module.
        assert_eq!(rig.call(&system, &is_connected)[2], 1);
        assert_eq!(rig.call(&system, &cancel)[1], 0xE0A0_9D2D);

        let (disconnect, handle) = event(&mut rig);
        assert_eq!(rig.call(&user, &with_event(0x30, handle))[1], 0);
        assert_eq!(take(&mut rig, &disconnect), (false, "AC:disconnect_event".into()));
        let (close, handle) = event(&mut rig);
        assert_eq!(rig.call(&user, &with_event(8, handle))[1], 0);
        assert!(take(&mut rig, &disconnect).0);
        assert_eq!(take(&mut rig, &close), (true, "AC:close_event".into()));
        assert_eq!(rig.call(&user, &is_connected)[2], 0);
        // Closed already, so nothing disconnects.
        assert_eq!(rig.call(&user, &with_event(8, handle))[1], 0);
        assert_eq!((take(&mut rig, &disconnect).0, take(&mut rig, &close).0), (false, true));

        let (beacon, handle) = event(&mut rig);
        assert_eq!(rig.call(&user, &with_event(0x2F, handle))[1], 0);
        assert_eq!(take(&mut rig, &beacon), (true, String::new()));
        assert_eq!(rig.call(&user, &with_event(0x2F, 0))[1], 0);
    }

    #[test]
    fn answers_what_never_changes() {
        let mut rig = Rig::new();
        install::<Ac>(&mut rig.m);
        let session = rig.connect("ac:u").unwrap();
        for (id, value) in [(0xC, 3), (0xD, 1), (0x27, 0), (0x36, 0)] {
            assert_eq!(rig.call(&session, &[header(id, 0, 0)])[..3], [header(id, 2, 0), 0, value], "{id:#X}");
        }
        for id in [5, 9, 0x40] {
            assert_eq!(rig.call(&session, &[header(id, 0, 2), CALLING_PID, 0])[..2], [header(id, 1, 0), 0], "{id:#X}");
        }
    }

    #[test]
    fn configurations_are_passed_on() {
        let mut rig = Rig::new();
        install::<Ac>(&mut rig.m);
        let session = rig.connect("ac:u").unwrap();
        let (from, to) = (rig.memory(), rig.memory().offset(CONFIG));
        let config: Vec<u8> = (0..CONFIG).map(|i| (i * 7) as u8).collect();
        let read = |rig: &Rig| {
            let mut out = vec![0; CONFIG_SIZE];
            rig.space().read_block(to, &mut out);
            out
        };
        rig.receive_static(0, CONFIG, to);
        rig.space().write_block(from, &config);
        // From static buffer 1 to 0.
        let command = [header(0x2D, 2, 2), 3, 4, static_buffer(CONFIG, 1), from.0];
        let reply = [header(0x2D, 1, 2), 0, static_buffer(CONFIG, 0), to.0];
        assert_eq!(rig.call(&session, &command)[..4], reply);
        assert_eq!(read(&rig), config);
        let reply = [header(1, 1, 2), 0, static_buffer(CONFIG, 0), to.0];
        assert_eq!(rig.call(&session, &[header(1, 0, 0)])[..4], reply);
        assert_eq!(read(&rig), vec![0; CONFIG_SIZE]);
    }

    #[test]
    fn state_round_trip() {
        let mut rig = Rig::new();
        let events: Vec<KRef> = (0..3).map(|_| event(&mut rig).0).collect();
        let [close, connect, beacon] = [0, 1, 2].map(|index| Some(events[index].clone()));
        let ac = Ac {
            connected: true,
            close_event: close,
            connect_event: connect,
            disconnect_event: None,
            beacon_not_found_event: beacon,
        };
        let mut data = Vec::new();
        ac.save(&mut StateWriter::new(&mut data, StateMode::SaveState));
        let mut r = StateReader::new(&data, StateMode::SaveState);
        let mut objects = vec![None; 1 + events.iter().map(|event| event.id().index as usize).max().unwrap()];
        events.iter().for_each(|event| objects[event.id().index as usize] = Some(event.clone()));
        r.set_objects(objects);
        let mut loaded = Ac::default();
        loaded.load(&mut r).unwrap();
        assert!(loaded.connected && r.remaining() == 0);
        assert_eq!(loaded.close_event, ac.close_event);
        assert_eq!(loaded.connect_event, ac.connect_event);
        assert_eq!(loaded.disconnect_event, None);
        assert_eq!(loaded.beacon_not_found_event, ac.beacon_not_found_event);
    }
}

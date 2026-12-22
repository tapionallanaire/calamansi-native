// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-soc`: soc:U BSD sockets service.
//!
//! `soc:U`: BSD sockets, on `socket2`. A call that would block runs through `Request::run_async`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Soc {
    _private: (),
}
impl Module for Soc {
    const NAME: &'static str = "SOC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "soc:U", kind: PortKind::Service, max_sessions: 18, commands: SOC_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-soc")
    }
}
impl State for Soc {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-soc")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-soc")
    }
}

static SOC_U: &[Command<Soc>] = &[
    Command { id: 0x0001, name: "InitializeSockets", run: Some(Soc::initialize_sockets) },
    Command { id: 0x0002, name: "Socket", run: Some(Soc::socket) },
    Command { id: 0x0003, name: "Listen", run: Some(Soc::listen) },
    Command { id: 0x0004, name: "Accept", run: Some(Soc::accept) },
    Command { id: 0x0005, name: "Bind", run: Some(Soc::bind) },
    Command { id: 0x0006, name: "Connect", run: Some(Soc::connect) },
    Command { id: 0x0007, name: "recvfrom_other", run: Some(Soc::recv_from_other) },
    Command { id: 0x0008, name: "RecvFrom", run: Some(Soc::recv_from) },
    Command { id: 0x0009, name: "SendToOther", run: Some(Soc::send_to_other) },
    Command { id: 0x000A, name: "SendToSingle", run: Some(Soc::send_to_single) },
    Command { id: 0x000B, name: "Close", run: Some(Soc::close) },
    Command { id: 0x000C, name: "Shutdown", run: Some(Soc::shutdown) },
    Command { id: 0x000D, name: "GetHostByName", run: Some(Soc::get_host_by_name) },
    Command { id: 0x000E, name: "GetHostByAddr", run: Some(Soc::get_host_by_addr) },
    Command { id: 0x000F, name: "GetAddrInfo", run: Some(Soc::get_addr_info_impl) },
    Command { id: 0x0010, name: "GetNameInfo", run: Some(Soc::get_name_info_impl) },
    Command { id: 0x0011, name: "GetSockOpt", run: Some(Soc::get_sock_opt) },
    Command { id: 0x0012, name: "SetSockOpt", run: Some(Soc::set_sock_opt) },
    Command { id: 0x0013, name: "Fcntl", run: Some(Soc::fcntl) },
    Command { id: 0x0014, name: "Poll", run: Some(Soc::poll) },
    Command { id: 0x0015, name: "SockAtMark", run: Some(Soc::sock_at_mark) },
    Command { id: 0x0016, name: "GetHostId", run: Some(Soc::get_host_id) },
    Command { id: 0x0017, name: "GetSockName", run: Some(Soc::get_sock_name) },
    Command { id: 0x0018, name: "GetPeerName", run: Some(Soc::get_peer_name) },
    Command { id: 0x0019, name: "ShutdownSockets", run: Some(Soc::shutdown_sockets) },
    Command { id: 0x001A, name: "GetNetworkOpt", run: Some(Soc::get_network_opt) },
    Command { id: 0x001B, name: "ICMPSocket", run: None },
    Command { id: 0x001C, name: "ICMPPing", run: None },
    Command { id: 0x001D, name: "ICMPCancel", run: None },
    Command { id: 0x001E, name: "ICMPClose", run: None },
    Command { id: 0x001F, name: "GetResolverInfo", run: None },
    Command { id: 0x0020, name: "SendToMultiple", run: Some(Soc::send_to_multiple) },
    Command { id: 0x0021, name: "CloseSockets", run: Some(Soc::close_sockets) },
    Command { id: 0x0023, name: "AddGlobalSocket", run: Some(Soc::add_global_socket) },
];

// Handlers of the tables above.
impl Soc {
    fn initialize_sockets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn socket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn listen(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn accept(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn bind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn connect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn recv_from_other(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn recv_from(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn send_to_other(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn send_to_single(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_host_by_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_host_by_addr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_addr_info_impl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_name_info_impl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_sock_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn set_sock_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn fcntl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn poll(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn sock_at_mark(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_host_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_sock_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_peer_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn shutdown_sockets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn get_network_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn send_to_multiple(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn close_sockets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
    fn add_global_socket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-soc")
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/soc. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-soc`: soc:U BSD sockets service.
//!
//! `soc:U`: BSD sockets, on `socket2`. A call that would block runs through `Request::run_async`.
//!
//! Most commands succeed for IPC and have the result of the call as their first value: 0 or more, or a negative error
//! number of the console ([`host::error_to_guest`]).
//!
//! What differs from the C++:
//!
//! - An address of the wrong length or family is `EINVAL`, a length that is larger than its buffer is cut, and
//!   `SendToMultiple` without an address length is `EINVAL`. The C++ crashes or reads beside the buffer.
//! - A socket lives until the last thread that waits on it is through, and closing it ends the wait.
//! - A `recv` of urgent data does not wait for other data first, which may never come.
//! - Names are looked up on a worker, so that only the thread that asks waits for the network. A name that is not found is
//!   the error of `getaddrinfo` there too, for `GetHostByName` and `GetHostByAddr`.
//! - The own address is found without a connection to the internet: a UDP socket gets it from the routes at once.
//! - In a frame of Run-Ahead that may be thrown away nothing reaches the network, see [`put_off`]. A rollback keeps the
//!   sockets; only a state from a file loses them.

mod host;
#[cfg(test)]
mod tests;

use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateMode, StateReader, StateWriter,
};
use cal3ds_common::speculation;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::{Lane, Request, Wake};
use cal3ds_kernel::process::Process;
use host::{Hints, PollFd, SockOpt, error_to_guest, guest_poll};
use socket2::{Domain, SockAddr, Socket, Type};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const WRONG_PROCESS: ResultCode = ResultCode::new(4, ErrorModule::SOC, ErrorSummary::InvalidState, ErrorLevel::Status);
const NOT_INITIALIZED: ResultCode =
    ResultCode::new(6, ErrorModule::SOC, ErrorSummary::InvalidArgument, ErrorLevel::Permanent);
const INVALID_SOCKET: ResultCode =
    ResultCode::new(7, ErrorModule::SOC, ErrorSummary::InvalidArgument, ErrorLevel::Permanent);
const ALREADY_INITIALIZED: ResultCode =
    ResultCode::new(11, ErrorModule::SOC, ErrorSummary::InvalidState, ErrorLevel::Status);

/// For `GetNetworkOpt`.
const INVALID_ENUM_VALUE: u32 = 0xFFFF_8025;
const LEVEL_CONFIG: u32 = 0xFFFE;
const OPTION_MAC_ADDRESS: u32 = 0x1004;
const OPTION_IP_INFO: u32 = 0x4003;

const FIRST_SOCKET: u32 = 3;
/// `O_NONBLOCK`.
const NON_BLOCKING: u32 = 4;
/// The same on the console, Linux and Windows.
const MSG_OOB: i32 = 1;
const MSG_PEEK: i32 = 2;
/// Bytes of the longest address, `sockaddr_in6`. A `sockaddr_in` has [`ADDR_IPV4`].
const ADDR_MAX: usize = 28;
const ADDR_IPV4: usize = 8;
/// Bytes of an `addrinfo` with name and address inside of it.
const ADDR_INFO: usize = 0x130;
const CANONICAL_NAME: usize = 256;
/// The longest static buffer that a descriptor can name.
const STATIC_MAX: usize = 0x3_FFFF;

/// A socket of the host, which threads that wait on it share.
struct Link {
    socket: Socket,
    /// Shut down for reading. That does not wake a `recv` everywhere.
    read_shut: AtomicBool,
    closed: AtomicBool,
}
impl Link {
    fn new(socket: Socket) -> Arc<Self> {
        Arc::new(Self { socket, read_shut: AtomicBool::new(false), closed: AtomicBool::new(false) })
    }
    /// Until something can be read, there is an error, or it is shut down or closed.
    ///
    /// A `recv` that blocks does not return when its socket is shut down, and then some games hang.
    fn wait_readable(&self) -> io::Result<()> {
        const SLICE_MS: i32 = 100;
        loop {
            let ready = host::poll(&mut [PollFd::new(&self.socket, host::POLL_IN)], SLICE_MS);
            if self.closed.load(Ordering::Acquire) {
                return Err(io::Error::from_raw_os_error(host::BAD_FD));
            }
            if !matches!(ready, Ok(0)) || self.read_shut.load(Ordering::Acquire) {
                return Ok(());
            }
        }
    }
    fn receive(&self, how: &Transfer) -> io::Result<(Vec<u8>, SockAddr)> {
        // Urgent data does not make a socket readable, and asking for it does not block.
        if how.waits && how.flags & MSG_OOB == 0 {
            self.wait_readable()?;
        }
        host::transfer(&self.socket, how.flags, how.no_wait, |socket, flags| {
            let mut data = Vec::with_capacity(how.len);
            let (len, from) = socket.recv_from_with_flags(&mut data.spare_capacity_mut()[..how.len], flags)?;
            // SAFETY: the host has written `len` bytes, and there was room for no more than `how.len`.
            unsafe { data.set_len(len.min(how.len)) };
            Ok((data, from))
        })
    }
}

/// The flags of a `send` or `recv`.
struct Transfer {
    flags: i32,
    /// `MSG_DONTWAIT` on a socket that would wait.
    no_wait: bool,
    /// It waits for the other side.
    waits: bool,
    len: usize,
}

struct Holder {
    /// `None` if a state was loaded since: calls fail with `EBADF`.
    link: Option<Arc<Link>>,
    blocking: bool,
    /// Every process may use it.
    global: bool,
    owner: u32,
}
impl Holder {
    fn new(socket: Socket, owner: u32) -> Self {
        Self { link: Some(Link::new(socket)), blocking: true, global: false, owner }
    }
    fn link(&self) -> io::Result<&Arc<Link>> {
        self.link.as_ref().ok_or_else(|| io::Error::from_raw_os_error(host::BAD_FD))
    }
    fn transfer(&self, guest_flags: u32, len: usize) -> Transfer {
        let dont_wait = guest_flags & 4 != 0;
        let flags = guest_flags as i32 & (MSG_OOB | MSG_PEEK);
        Transfer { flags, no_wait: dont_wait && self.blocking, waits: self.blocking && !dont_wait, len }
    }
    /// A send that waits holds up the emulation, as in the C++.
    fn send(&self, data: &[u8], flags: u32, to: Option<&[u8]>) -> io::Result<i32> {
        let to = to.map(addr_to_host).transpose()?;
        let how = self.transfer(flags, data.len());
        let sent = host::transfer(&self.link()?.socket, how.flags, how.no_wait, |socket, flags| match &to {
            Some(to) => socket.send_to_with_flags(data, to, flags),
            None => socket.send_with_flags(data, flags),
        });
        sent.map(|sent| sent as i32)
    }
    fn set_blocking(&mut self, blocking: bool) -> io::Result<i32> {
        self.link()?.socket.set_nonblocking(!blocking)?;
        self.blocking = blocking;
        Ok(0)
    }
    fn shut_down(&self, how: u32) -> io::Result<i32> {
        let link = self.link()?;
        let how = match how {
            0 => Shutdown::Read,
            1 => Shutdown::Write,
            2 => Shutdown::Both,
            _ => return Err(invalid()),
        };
        link.socket.shutdown(how)?;
        if how != Shutdown::Write {
            link.read_shut.store(true, Ordering::Release);
        }
        Ok(0)
    }
}
impl Drop for Holder {
    fn drop(&mut self) {
        // The socket closes with its last user. Whoever waits on it still has to hear of it.
        if let Some(link) = self.link.take()
            && Arc::strong_count(&link) > 1
        {
            link.closed.store(true, Ordering::Release);
            let _ = link.socket.shutdown(Shutdown::Both);
        }
    }
}

fn invalid() -> io::Error {
    io::Error::from_raw_os_error(host::INVALID)
}
/// The value of a reply.
fn posix(result: io::Result<i32>) -> i32 {
    result.unwrap_or_else(|error| error_to_guest(&error))
}
/// The reply of commands that have nothing but the value of the call.
fn answer(r: &mut Request, result: io::Result<i32>) {
    let value = posix(result);
    log::debug!("soc:U command {:#04X} returns {value}", r.command_id());
    r.reply(ResultCode::SUCCESS, 2, 0).raw(value);
}
/// The start of `data` that the program says it has filled.
fn part(data: &[u8], len: u32) -> &[u8] {
    &data[..data.len().min(len as usize)]
}
fn room(len: u32) -> usize {
    STATIC_MAX.min(len as usize)
}
/// Up to the first 0.
fn text(bytes: &[u8]) -> CString {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).expect("there is no 0 in it")
}
/// Copies as much as fits, with a 0 behind it.
fn put_text(out: &mut [u8], text: &CStr) {
    let text = text.to_bytes();
    let len = text.len().min(out.len() - 1);
    out[..len].copy_from_slice(&text[..len]);
}

/// From `sockaddr_in` or `sockaddr_in6` of the console: length, family (one byte each), port, address, flow and scope.
fn addr_to_host(guest: &[u8]) -> io::Result<SockAddr> {
    let mut raw = [0; ADDR_MAX];
    let len = guest.len().min(ADDR_MAX);
    raw[..len].copy_from_slice(&guest[..len]);
    if !matches!(usize::from(raw[0]), ADDR_IPV4 | ADDR_MAX) {
        log::error!("An address on soc:U has {} bytes", raw[0]);
        return Err(invalid());
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    let word = |at: usize| u32::from_ne_bytes(raw[at..at + 4].try_into().expect("4 bytes"));
    match raw[1] {
        2 => Ok(SocketAddrV4::new(Ipv4Addr::from(word(4).to_ne_bytes()), port).into()),
        23 => {
            let ip: [u8; 16] = raw[4..20].try_into().expect("16 bytes");
            Ok(SocketAddrV6::new(Ipv6Addr::from(ip), port, word(20), word(24)).into())
        }
        family => {
            log::error!("An address on soc:U has the family {family}");
            Err(invalid())
        }
    }
}
/// All zeroes if there is no address.
fn addr_to_guest(host: &SockAddr) -> [u8; ADDR_MAX] {
    let mut raw = [0; ADDR_MAX];
    match host.as_socket() {
        Some(SocketAddr::V4(addr)) => {
            raw[..2].copy_from_slice(&[ADDR_IPV4 as u8, 2]);
            raw[4..8].copy_from_slice(&addr.ip().octets());
        }
        Some(SocketAddr::V6(addr)) => {
            raw[..2].copy_from_slice(&[ADDR_MAX as u8, 23]);
            raw[4..20].copy_from_slice(&addr.ip().octets());
            raw[20..24].copy_from_slice(&addr.flowinfo().to_ne_bytes());
            raw[24..].copy_from_slice(&addr.scope_id().to_ne_bytes());
        }
        None => return raw,
    }
    raw[2..4].copy_from_slice(&host.as_socket().map_or(0, |addr| addr.port()).to_be_bytes());
    raw
}
/// What a program gets that has room for `len` bytes.
fn addr_reply(addr: io::Result<&SockAddr>, len: u32) -> Vec<u8> {
    let raw = addr.map_or([0; ADDR_MAX], addr_to_guest);
    part(&raw, len).to_vec()
}

/// `hostent` in the 0x1A88 bytes of the console: type and length of the addresses, how many there are, how many other
/// names, the name, 24 other names with 256 bytes each, and 24 addresses with 16.
fn host_entry(name: &CStr, alias: Option<&CStr>, addresses: &[IpAddr]) -> Vec<u8> {
    const MAX: usize = 24;
    let mut out = vec![0; 8 + CANONICAL_NAME * (1 + MAX) + 16 * MAX];
    let addresses = &addresses[..addresses.len().min(MAX)];
    let (family, len) = if matches!(addresses.first(), Some(IpAddr::V6(_))) { (23, 16) } else { (2, 4) };
    let head = [family, len, addresses.len() as u16, alias.is_some().into()];
    out[..8].copy_from_slice(bytemuck::cast_slice(&head));
    put_text(&mut out[8..][..CANONICAL_NAME], name);
    if let Some(alias) = alias {
        put_text(&mut out[8 + CANONICAL_NAME..][..CANONICAL_NAME], alias);
    }
    for (out, address) in out[8 + CANONICAL_NAME * (1 + MAX)..].as_chunks_mut::<16>().0.iter_mut().zip(addresses) {
        match address {
            IpAddr::V4(address) => out[..4].copy_from_slice(&address.octets()),
            IpAddr::V6(address) => out.copy_from_slice(&address.octets()),
        }
    }
    out
}
fn host_by_name(name: &CStr) -> Result<Vec<u8>, i32> {
    const CANONICAL: u32 = 2;
    let hints = Hints { flags: CANONICAL, family: 2, kind: 1, protocol: 0 };
    let found = host::look_up(Some(name), None, Some(hints))?;
    let addresses: Vec<IpAddr> = found.iter().filter_map(|entry| Some(entry.addr.as_socket()?.ip())).collect();
    let canonical = found.iter().find_map(|entry| entry.canonical.as_deref()).unwrap_or(name);
    Ok(host_entry(canonical, (canonical != name).then_some(name), &addresses))
}
/// The address is a bare one, as `gethostbyaddr` takes it, or a `sockaddr`, as the C++ reads it.
fn host_by_addr(addr: &[u8], family: u32) -> Result<Vec<u8>, i32> {
    const NAME_REQUIRED: u32 = 4;
    let ip = match (addr.len(), family) {
        (4, 2) => <[u8; 4]>::try_from(addr).ok().map(IpAddr::from),
        (16, 23) => <[u8; 16]>::try_from(addr).ok().map(IpAddr::from),
        _ => addr_to_host(addr).ok().and_then(|addr| Some(addr.as_socket()?.ip())),
    };
    let ip = ip.ok_or_else(|| error_to_guest(&invalid()))?;
    let mut name = [0; 1025];
    host::name_of(&SocketAddr::new(ip, 0).into(), &mut name, &mut [], NAME_REQUIRED)?;
    Ok(host_entry(&text(&name), None, &[ip]))
}
fn answer_host_entry(r: &mut Request, entry: Result<Vec<u8>, i32>, room: u32) {
    // Every error has to look like one: the C++ gives the last `errno`, which may be 0.
    let (value, mut data) = entry.map_or_else(|error| (if error < 0 { error } else { -305 }, Vec::new()), |e| (0, e));
    data.truncate(room as usize);
    r.reply(ResultCode::SUCCESS, 2, 2).raw(value).static_buffer(0, data);
}

/// For commands that change something outside of the console, or wait for it. If Run-Ahead may throw this frame away it is
/// told to, and the thread sleeps for the rest of it: it is back before the call when the frame is emulated for real.
fn put_off(m: &mut Machine, r: &mut Request) -> bool {
    let is_active = speculation::is_active();
    if is_active {
        speculation::note_abort();
        r.sleep(m, "soc:U in Run-Ahead", None, Wake::default());
    }
    is_active
}
fn own_pid(m: &Machine, r: &Request) -> u32 {
    m.kernel.get::<Process>(r.process).map_or(0, |process| process.id)
}

pub struct Soc {
    sockets: BTreeMap<u32, Holder>,
    /// Processes that called `InitializeSockets`.
    initialized: BTreeSet<u32>,
    next_id: u32,
    /// Address, netmask and broadcast address. Not in a state, as the network may be another one then.
    interface: Option<[Ipv4Addr; 3]>,
}
impl Module for Soc {
    const NAME: &'static str = "SOC";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "soc:U", kind: PortKind::Service, max_sessions: 18, commands: SOC_U }];

    fn create(_: &mut Machine) -> Self {
        host::start();
        Self { sockets: BTreeMap::new(), initialized: BTreeSet::new(), next_id: FIRST_SOCKET, interface: None }
    }
}
impl State for Soc {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"SOC ", 1, |w| {
            w.pod(&self.next_id);
            w.slice(&self.initialized.iter().copied().collect::<Vec<u32>>());
            w.pod(&(self.sockets.len() as u32));
            for (id, holder) in &self.sockets {
                w.pod(&[*id, holder.owner]);
                w.flag(holder.blocking);
                w.flag(holder.global);
            }
        });
    }
    /// The sockets of the host are lost. Run-Ahead goes back to a moment at which they were there already: nothing that
    /// was put off since has touched them.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let keeps = r.mode() == StateMode::RunAhead;
        r.section(*b"SOC ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let next_id = r.pod()?;
            let initialized = r.vec::<u32>()?.into_iter().collect();
            let mut rows = Vec::new();
            for _ in 0..r.pod::<u32>()? {
                rows.push((r.pod::<[u32; 2]>()?, r.flag()?, r.flag()?));
            }
            // Only now, so that a damaged state closes nothing.
            let mut old = std::mem::take(&mut self.sockets);
            self.sockets.extend(rows.into_iter().map(|([id, owner], blocking, global)| {
                let link = old.get_mut(&id).filter(|_| keeps).and_then(|holder| holder.link.take());
                (id, Holder { link, blocking, global, owner })
            }));
            (self.next_id, self.initialized) = (next_id, initialized);
            Ok(())
        })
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

impl Soc {
    /// A socket that the process may use.
    fn holder(&mut self, id: u32, pid: u32) -> KResult<&mut Holder> {
        self.check_initialized(pid)?;
        let holder = self.sockets.get_mut(&id).ok_or_else(|| {
            log::debug!("Process {pid} has no socket {id}");
            INVALID_SOCKET
        })?;
        if holder.owner != pid && !holder.global {
            log::debug!("Socket {id} is of process {}, not of {pid}", holder.owner);
            return Err(WRONG_PROCESS);
        }
        Ok(holder)
    }
    fn check_initialized(&self, pid: u32) -> KResult {
        if self.initialized.contains(&pid) {
            return Ok(());
        }
        log::debug!("Process {pid} did not call InitializeSockets");
        Err(NOT_INITIALIZED)
    }
    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1);
        id
    }
    fn close_all_of(&mut self, pid: u32) {
        self.sockets.retain(|_, holder| holder.owner != pid);
    }
    /// The address with which this device reaches the internet, its netmask and its broadcast address.
    fn default_interface(&mut self) -> Option<[Ipv4Addr; 3]> {
        if self.interface.is_none() {
            let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
                // Sends nothing.
                socket.connect((Ipv4Addr::new(8, 8, 8, 8), 53))?;
                socket.local_addr()
            });
            if let Ok(SocketAddr::V4(own)) = route {
                self.interface = host::interface(*own.ip()).map(|[mask, broadcast]| [*own.ip(), mask, broadcast]);
            }
            log::debug!("Found interface: {:?}", self.interface);
        }
        self.interface
    }
}

// Handlers of the tables above.
impl Soc {
    fn initialize_sockets(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        // The size of the shared memory. That itself comes last, and is not used.
        args.skip(1);
        let pid = args.pid()?;
        if !self.initialized.insert(pid) {
            return Err(ALREADY_INITIALIZED);
        }
        r.reply_ok();
        Ok(())
    }
    fn socket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [family, kind, protocol] = args.raw::<[u32; 3]>()?;
        let pid = args.pid()?;
        // The host chooses the protocol. According to 3dbrew nothing but 0 is allowed.
        if protocol != 0 || family != 2 || !matches!(kind, 1 | 2) {
            // TODO of the C++: the correct error.
            r.reply(ResultCode::unimplemented(ErrorModule::SOC), 2, 0).skip(1);
            return Ok(());
        }
        if put_off(m, r) {
            return Ok(());
        }
        let socket = Socket::new(Domain::IPV4, if kind == 1 { Type::STREAM } else { Type::DGRAM }, None);
        let id = self.new_id();
        let result = socket.map(|socket| {
            host::after_create(&socket);
            self.sockets.insert(id, Holder::new(socket, pid));
            id as i32
        });
        answer(r, result);
        Ok(())
    }
    fn listen(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, backlog) = (args.raw()?, args.raw()?);
        let holder = self.holder(id, args.pid()?)?;
        if !put_off(m, r) {
            answer(r, holder.link().and_then(|link| link.socket.listen(backlog)).map(|()| 0));
        }
        Ok(())
    }
    fn accept(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, room) = (args.raw()?, args.raw()?);
        let pid = args.pid()?;
        let holder = self.holder(id, pid)?;
        let (link, waits) = (holder.link().cloned(), holder.blocking);
        if put_off(m, r) {
            return Ok(());
        }
        let work = move || {
            let link = link?;
            if waits {
                link.wait_readable()?;
            }
            let (socket, from) = link.socket.accept()?;
            host::after_accept(&socket)?;
            Ok((socket, from))
        };
        let reply = move |soc: &mut Self, r: &mut Request, accepted: io::Result<(Socket, SockAddr)>| {
            let (result, from) = match accepted {
                Ok((socket, from)) => {
                    let id = soc.new_id();
                    soc.sockets.insert(id, Holder::new(socket, pid));
                    (Ok(id as i32), Ok(from))
                }
                Err(error) => (Err(error), Err(invalid())),
            };
            let value = posix(result);
            log::debug!("Accept on socket {id} returns {value}");
            let from = addr_reply(from.as_ref().map_err(|_| invalid()), room);
            r.reply(ResultCode::SUCCESS, 2, 2).raw(value).static_buffer(0, from);
        };
        if m.settings.deterministic_async_operations {
            // `run_async` would finish while this module is on the stack.
            reply(self, r, work());
        } else {
            r.run_async(
                m,
                Lane::Net,
                false,
                move |_| (work(), Duration::ZERO),
                move |m, r, accepted| m.with(|soc: &mut Self, _| reply(soc, r, accepted)).ok_or(ResultCode::UNKNOWN),
            );
        }
        Ok(())
    }
    fn bind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, len) = (args.raw()?, args.raw()?);
        let (pid, addr) = (args.pid()?, args.static_buffer()?);
        let holder = self.holder(id, pid)?;
        if !put_off(m, r) {
            let addr = addr_to_host(part(&addr, len));
            answer(r, addr.and_then(|addr| holder.link()?.socket.bind(&addr)).map(|()| 0));
        }
        Ok(())
    }
    fn connect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, len) = (args.raw()?, args.raw()?);
        let (pid, addr) = (args.pid()?, args.static_buffer()?);
        let link = self.holder(id, pid)?.link().cloned();
        if put_off(m, r) {
            return Ok(());
        }
        let work = move || link?.socket.connect(&addr_to_host(part(&addr, len))?);
        r.run_async(
            m,
            Lane::Net,
            false,
            move |_| (work(), Duration::ZERO),
            |_, r, result| {
                answer(r, result.map(|()| 0));
                Ok(())
            },
        );
        Ok(())
    }
    fn recv_from_other(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, len, flags, addr_len] = args.raw::<[u32; 4]>()?;
        let (pid, buffer) = (args.pid()?, args.mapped()?);
        let holder = self.holder(id, pid)?;
        let how = holder.transfer(flags, len.min(buffer.len()) as usize);
        let link = holder.link().cloned();
        if put_off(m, r) {
            return Ok(());
        }
        r.run_async(
            m,
            Lane::Net,
            !how.waits,
            move |_| (link.and_then(|link| link.receive(&how)), Duration::ZERO),
            move |_, r, received| {
                let (value, from) = match received {
                    Ok((data, from)) => {
                        buffer.write(0, &data)?;
                        (data.len() as i32, from_reply(Some(&from), addr_len))
                    }
                    Err(error) => (error_to_guest(&error), from_reply(None, addr_len)),
                };
                let mut reply = r.reply(ResultCode::SUCCESS, 2, 4);
                reply.raw(value).static_buffer(0, from).mapped(&buffer);
                Ok(())
            },
        );
        Ok(())
    }
    fn recv_from(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, len, flags, addr_len] = args.raw::<[u32; 4]>()?;
        let holder = self.holder(id, args.pid()?)?;
        let how = holder.transfer(flags, room(len));
        let link = holder.link().cloned();
        if put_off(m, r) {
            return Ok(());
        }
        r.run_async(
            m,
            Lane::Net,
            !how.waits,
            move |_| (link.and_then(|link| link.receive(&how)), Duration::ZERO),
            move |_, r, received| {
                // Only what came, so that the rest of the program's buffer stays as it is.
                let (value, data, from) = match received {
                    Ok((data, from)) => (data.len() as i32, data, from_reply(Some(&from), addr_len)),
                    Err(error) => (error_to_guest(&error), Vec::new(), from_reply(None, addr_len)),
                };
                let mut reply = r.reply(ResultCode::SUCCESS, 3, 4);
                reply.raw(value).raw(data.len() as u32).static_buffer(0, data).static_buffer(1, from);
                Ok(())
            },
        );
        Ok(())
    }
    fn send_to_other(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, len, flags, addr_len] = args.raw::<[u32; 4]>()?;
        let (pid, to, buffer) = (args.pid()?, args.static_buffer()?, args.mapped()?);
        let holder = self.holder(id, pid)?;
        if put_off(m, r) {
            return Ok(());
        }
        let mut data = vec![0; len.min(buffer.len()) as usize];
        buffer.read(0, &mut data)?;
        let value = posix(holder.send(&data, flags, (addr_len > 0).then(|| part(&to, addr_len))));
        r.reply(ResultCode::SUCCESS, 2, 2).raw(value).mapped(&buffer);
        Ok(())
    }
    fn send_to_single(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, len, flags, addr_len] = args.raw::<[u32; 4]>()?;
        let (pid, data, to) = (args.pid()?, args.static_buffer()?, args.static_buffer()?);
        let holder = self.holder(id, pid)?;
        if !put_off(m, r) {
            answer(r, holder.send(part(&data, len), flags, (addr_len > 0).then(|| part(&to, addr_len))));
        }
        Ok(())
    }
    fn close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let id = args.raw()?;
        self.holder(id, args.pid()?)?;
        if !put_off(m, r) {
            self.sockets.remove(&id);
            answer(r, Ok(0));
        }
        Ok(())
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, how) = (args.raw()?, args.raw()?);
        let holder = self.holder(id, args.pid()?)?;
        if !put_off(m, r) {
            answer(r, holder.shut_down(how));
        }
        Ok(())
    }
    fn get_host_by_name(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        // The length of the name, which ends with 0.
        args.skip(1);
        let (room, name) = (args.raw()?, text(&args.static_buffer()?));
        if put_off(m, r) {
            return Ok(());
        }
        r.run_async(
            m,
            Lane::Net,
            false,
            move |_| (host_by_name(&name), Duration::ZERO),
            move |_, r, entry| {
                answer_host_entry(r, entry, room);
                Ok(())
            },
        );
        Ok(())
    }
    fn get_host_by_addr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [len, family, room] = args.raw::<[u32; 3]>()?;
        let addr = args.static_buffer()?;
        if put_off(m, r) {
            return Ok(());
        }
        r.run_async(
            m,
            Lane::Net,
            false,
            move |_| (host_by_addr(part(&addr, len), family), Duration::ZERO),
            move |_, r, entry| {
                answer_host_entry(r, entry, room);
                Ok(())
            },
        );
        Ok(())
    }
    fn get_addr_info_impl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [node_len, service_len, hints_len, out_len] = args.raw::<[u32; 4]>()?;
        let mut buffers = [(); 3].map(|()| args.static_buffer()).into_iter();
        let mut next = || buffers.next().expect("there are three");
        let (node, service, hints) = (next()?, next()?, next()?);
        if put_off(m, r) {
            return Ok(());
        }
        let node = (node_len > 0).then(|| text(&node));
        let service = (service_len > 0).then(|| text(&service));
        let hints = (hints_len > 0).then(|| {
            let mut words = [0; 4];
            let hints = part(&hints, hints_len.min(16));
            bytemuck::cast_slice_mut(&mut words)[..hints.len()].copy_from_slice(hints);
            let [flags, family, kind, protocol] = words;
            Hints { flags: flags as u32, family, kind, protocol }
        });
        r.run_async(
            m,
            Lane::Net,
            false,
            move |_| (host::look_up(node.as_deref(), service.as_deref(), hints), Duration::ZERO),
            move |_, r, found| {
                let (value, count, data) = match found {
                    Ok(found) => (0, found.len() as u32, addr_infos(&found, room(out_len))),
                    Err(error) => (error, 0, Vec::new()),
                };
                r.reply(ResultCode::SUCCESS, 3, 2).raw(value).raw(count).static_buffer(0, data);
                Ok(())
            },
        );
        Ok(())
    }
    fn get_name_info_impl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [addr_len, host_len, service_len, flags] = args.raw::<[u32; 4]>()?;
        let addr = args.static_buffer()?;
        if put_off(m, r) {
            return Ok(());
        }
        let mut names = [vec![0; room(host_len)], vec![0; room(service_len)]];
        r.run_async(
            m,
            Lane::Net,
            false,
            move |_| {
                let [host, service] = &mut names;
                let result = addr_to_host(part(&addr, addr_len))
                    .map_err(|error| error_to_guest(&error))
                    .and_then(|addr| host::name_of(&addr, host, service, flags));
                ((result.err().unwrap_or(0), names), Duration::ZERO)
            },
            |_, r, (value, [host, service])| {
                r.reply(ResultCode::SUCCESS, 2, 4).raw(value).static_buffer(0, host).static_buffer(1, service);
                Ok(())
            },
        );
        Ok(())
    }
    fn get_sock_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, level, option) = (args.raw()?, args.raw()?, args.raw::<i32>()?);
        let mut value = vec![0; room(args.raw()?)];
        let holder = self.holder(id, args.pid()?)?;
        // It may take an error off the socket.
        if put_off(m, r) {
            return Ok(());
        }
        let result = if option < 0 {
            Err(invalid())
        } else {
            holder.link().and_then(|link| SockOpt::from_guest(level, option).get(&link.socket, &mut value))
        };
        let mut reply = r.reply(ResultCode::SUCCESS, 3, 2);
        reply.raw(posix(result.map(|()| 0))).raw(value.len() as u32).static_buffer(0, value);
        Ok(())
    }
    fn set_sock_opt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, level, option) = (args.raw()?, args.raw()?, args.raw::<i32>()?);
        let len = args.raw()?;
        let (pid, mut value) = (args.pid()?, args.static_buffer()?);
        value.resize(room(len), 0);
        let holder = self.holder(id, pid)?;
        if put_off(m, r) {
            return Ok(());
        }
        let result = if option < 0 {
            Err(invalid())
        } else {
            holder.link().and_then(|link| SockOpt::from_guest(level, option).set(&link.socket, &value))
        };
        answer(r, result.map(|()| 0));
        Ok(())
    }
    fn fcntl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, command, value] = args.raw::<[u32; 3]>()?;
        let holder = self.holder(id, args.pid()?)?;
        let result = match command {
            // F_GETFL
            3 => Ok(if holder.blocking { 0 } else { NON_BLOCKING as i32 }),
            // F_SETFL. TODO of the C++: what the console returns.
            4 => {
                if put_off(m, r) {
                    return Ok(());
                }
                holder.set_blocking(value & NON_BLOCKING == 0)
            }
            _ => {
                log::error!("Unsupported command {command} in an fcntl call");
                Err(invalid())
            }
        };
        answer(r, result);
        Ok(())
    }
    fn poll(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, timeout) = (args.raw::<u32>()?, args.raw::<i32>()?);
        let (pid, input) = (args.pid()?, args.static_buffer()?);
        // Socket, events, and events that happened.
        let mut fds: Vec<[u32; 3]> = input.as_chunks::<12>().0.iter().map(|fd| bytemuck::cast(*fd)).collect();
        let reply = |r: &mut Request, value: i32, fds: &[[u32; 3]]| {
            let data = bytemuck::cast_slice(fds).to_vec();
            r.reply(ResultCode::SUCCESS, 2, 2).raw(value).static_buffer(0, data);
        };
        if count as usize > fds.len() {
            reply(r, posix(Err(invalid())), &[]);
            return Ok(());
        }
        fds.truncate(count as usize);
        let mut links = Vec::with_capacity(fds.len());
        for [id, ..] in &fds {
            links.push(self.holder(*id, pid)?.link.clone());
        }
        let lost = links.iter().filter(|link| link.is_none()).count();
        if lost != 0 {
            // At once, or the program would wait for something that cannot happen.
            for ([.., happened], link) in fds.iter_mut().zip(&links) {
                *happened = if link.is_none() { guest_poll::INVALID } else { 0 };
            }
            reply(r, lost as i32, &fds);
            return Ok(());
        }
        // Without a timeout it only looks.
        if timeout != 0 && put_off(m, r) {
            return Ok(());
        }
        let work = move || {
            let wanted: Vec<_> = fds.iter().map(|[_, events, _]| host::poll_to_host(*events)).collect();
            let sockets = links.iter().flatten();
            let mut host: Vec<_> =
                sockets.zip(&wanted).map(|(link, (events, _))| PollFd::new(&link.socket, *events)).collect();
            let value = posix(host::poll(&mut host, timeout));
            for (([_, events, happened], host), (_, has_bug)) in fds.iter_mut().zip(&host).zip(&wanted) {
                *events = host::poll_to_guest(host.events, *has_bug);
                *happened = host::poll_to_guest(host.revents, *has_bug);
            }
            (value, fds)
        };
        r.run_async(
            m,
            Lane::Net,
            timeout == 0,
            move |_| (work(), Duration::ZERO),
            move |_, r, (value, fds)| {
                reply(r, value, &fds);
                Ok(())
            },
        );
        Ok(())
    }
    /// The C++ always says no on Android.
    fn sock_at_mark(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let id = args.raw()?;
        let holder = self.holder(id, args.pid()?)?;
        answer(r, holder.link().and_then(|link| host::at_mark(&link.socket)).map(i32::from));
        Ok(())
    }
    fn get_host_id(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let own = self.default_interface().map_or([0; 4], |[own, ..]| own.octets());
        r.reply(ResultCode::SUCCESS, 2, 0).raw(own);
        Ok(())
    }
    fn get_sock_name(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_name(r, Socket::local_addr)
    }
    fn get_peer_name(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_name(r, Socket::peer_addr)
    }
    fn reply_name(&mut self, r: &mut Request, name: fn(&Socket) -> io::Result<SockAddr>) -> KResult {
        let mut args = r.args();
        let (id, room) = (args.raw()?, args.raw()?);
        let addr = self.holder(id, args.pid()?)?.link().and_then(|link| name(&link.socket));
        let data = addr_reply(addr.as_ref().map_err(|_| invalid()), room);
        r.reply(ResultCode::SUCCESS, 2, 2).raw(posix(addr.map(|_| 0))).static_buffer(0, data);
        Ok(())
    }
    /// The command has no process id, so the console takes that of the session.
    fn shutdown_sockets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let pid = own_pid(m, r);
        self.check_initialized(pid)?;
        if !put_off(m, r) {
            self.close_all_of(pid);
            self.initialized.remove(&pid);
            r.reply_ok();
        }
        Ok(())
    }
    fn get_network_opt(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [level, option, len] = r.args().raw::<[u32; 3]>()?;
        let mut data = vec![0; room(len)];
        let value = match (level, option) {
            (LEVEL_CONFIG, OPTION_MAC_ADDRESS) => {
                log::warn!("(STUBBED) GetNetworkOpt: the MAC address is 0");
                0
            }
            (LEVEL_CONFIG, OPTION_IP_INFO) => {
                if let (Some(out), Some(info)) = (data.first_chunk_mut::<12>(), self.default_interface()) {
                    *out = bytemuck::cast(info.map(|address| address.octets()));
                }
                // 12 more bytes, which are not used normally.
                if len >= 24 {
                    log::error!("(STUBBED) GetNetworkOpt: IP info with {len} bytes");
                }
                0
            }
            _ => {
                log::error!("(STUBBED) GetNetworkOpt: level {level:#X}, option {option:#X}");
                data.clear();
                INVALID_ENUM_VALUE
            }
        };
        r.reply(ResultCode::SUCCESS, 3, 2).raw(value).raw(data.len() as u32).static_buffer(0, data);
        Ok(())
    }
    fn send_to_multiple(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, len, flags, addr_len, total_len] = args.raw::<[u32; 5]>()?;
        let (pid, data, to) = (args.pid()?, args.static_buffer()?, args.static_buffer()?);
        let holder = self.holder(id, pid)?;
        if put_off(m, r) {
            return Ok(());
        }
        let mut result = Err(invalid());
        // Once even if there is room for no address. The first that fails is the last.
        for index in 0..total_len.checked_div(addr_len).map_or(0, |count| count.max(1)) {
            let to = to.get(index as usize * addr_len as usize..).unwrap_or_default();
            result = holder.send(part(&data, len), flags, Some(part(to, addr_len)));
            if result.is_err() {
                break;
            }
        }
        answer(r, result);
        Ok(())
    }
    fn close_sockets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let pid = r.args().pid()?;
        self.check_initialized(pid)?;
        if !put_off(m, r) {
            self.close_all_of(pid);
            r.reply_ok();
        }
        Ok(())
    }
    /// As for `ShutdownSockets`, the process is that of the session.
    fn add_global_socket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw()?;
        self.holder(id, own_pid(m, r))?.global = true;
        r.reply_ok();
        Ok(())
    }
}

/// Where data came from, in as many bytes as the program has room for. Without room for it nothing is written.
fn from_reply(from: Option<&SockAddr>, len: u32) -> Vec<u8> {
    let mut out = vec![0; room(len)];
    let raw = from.map_or([0; ADDR_MAX], addr_to_guest);
    let len = out.len().min(ADDR_MAX);
    out[..len].copy_from_slice(&raw[..len]);
    out
}

/// As many as fit. According to 3dbrew it is no error if some do not, and the count is always that of all.
fn addr_infos(found: &[host::Found], room: usize) -> Vec<u8> {
    let mut out = vec![0; room];
    for (out, found) in out.chunks_exact_mut(ADDR_INFO).zip(found) {
        let addr = addr_to_guest(&found.addr);
        let Hints { flags, family, kind, protocol } = found.hints;
        let head = [flags as i32, family, kind, protocol, i32::from(addr[0])];
        out[..20].copy_from_slice(bytemuck::cast_slice(&head));
        if let Some(name) = &found.canonical {
            put_text(&mut out[20..][..CANONICAL_NAME], name);
        }
        out[20 + CANONICAL_NAME..].copy_from_slice(&addr);
    }
    out
}

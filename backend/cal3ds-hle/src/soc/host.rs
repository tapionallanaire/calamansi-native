// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-soc`: what `soc:U` needs of the host beyond `socket2`: waiting for sockets, socket options by number, names
//! and addresses, network interfaces. With the numbers of the host and what they are on the console.
//!
//! The functions are declared here because this crate does not depend on `libc` or `windows-sys`.

use socket2::{SockAddr, Socket};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::net::Ipv4Addr;
use std::ptr::{null, null_mut};

pub use os::{BAD_FD, INVALID, POLL_IN, PollFd, SO_LINGER, SOL_SOCKET};

#[cfg(windows)]
type AddrLen = usize;
#[cfg(not(windows))]
type AddrLen = u32;
/// What the lengths of `getnameinfo` are in bionic and Windows. glibc takes 32 bits, which are the lower half of this.
#[cfg(windows)]
type NameLen = u32;
#[cfg(not(windows))]
type NameLen = usize;

/// `addrinfo`.
#[repr(C)]
struct AddrInfo {
    flags: c_int,
    family: c_int,
    kind: c_int,
    protocol: c_int,
    addr_len: AddrLen,
    #[cfg(any(windows, target_os = "android"))]
    canonical: *mut c_char,
    addr: *mut c_void,
    #[cfg(not(any(windows, target_os = "android")))]
    canonical: *mut c_char,
    next: *mut AddrInfo,
}

#[cfg_attr(windows, link(name = "ws2_32"))]
unsafe extern "system" {
    fn getaddrinfo(
        node: *const c_char,
        service: *const c_char,
        hints: *const AddrInfo,
        out: *mut *mut AddrInfo,
    ) -> c_int;
    fn freeaddrinfo(list: *mut AddrInfo);
    fn getnameinfo(
        addr: *const c_void,
        addr_len: u32,
        host: *mut c_char,
        host_len: NameLen,
        service: *mut c_char,
        service_len: NameLen,
        flags: c_int,
    ) -> c_int;
    fn getsockopt(socket: os::Fd, level: c_int, option: c_int, value: *mut c_void, len: *mut u32) -> c_int;
    fn setsockopt(socket: os::Fd, level: c_int, option: c_int, value: *const c_void, len: u32) -> c_int;
}

#[cfg(not(windows))]
mod os {
    use super::*;
    use std::os::fd::AsRawFd;

    pub type Fd = c_int;
    /// `pollfd`.
    #[repr(C)]
    pub struct PollFd {
        fd: Fd,
        pub events: i16,
        pub revents: i16,
    }

    pub const BAD_FD: i32 = 9;
    pub const INVALID: i32 = 22;
    /// Host numbers of the console's errors 1 to 76. Of two with the same number the first counts, as in the C++.
    #[rustfmt::skip]
    pub const ERRORS: [i32; 76] = [
        // E2BIG EACCES EADDRINUSE EADDRNOTAVAIL EAFNOSUPPORT EAGAIN EALREADY EBADF EBADMSG EBUSY
        7, 13, 98, 99, 97, 11, 114, 9, 74, 16,
        // ECANCELED ECHILD ECONNABORTED ECONNREFUSED ECONNRESET EDEADLK EDESTADDRREQ EDOM EDQUOT EEXIST
        125, 10, 103, 111, 104, 35, 89, 33, 122, 17,
        // EFAULT EFBIG EHOSTUNREACH EIDRM EILSEQ EINPROGRESS EINTR EINVAL EIO EISCONN
        14, 27, 113, 43, 84, 115, 4, 22, 5, 106,
        // EISDIR ELOOP EMFILE EMLINK EMSGSIZE EMULTIHOP ENAMETOOLONG ENETDOWN ENETRESET ENETUNREACH
        21, 40, 24, 31, 90, 72, 36, 100, 102, 101,
        // ENFILE ENOBUFS ENODATA ENODEV ENOENT ENOEXEC ENOLCK ENOLINK ENOMEM ENOMSG
        23, 105, 61, 19, 2, 8, 37, 67, 12, 42,
        // ENOPROTOOPT ENOSPC ENOSR ENOSTR ENOSYS ENOTCONN ENOTDIR ENOTEMPTY ENOTSOCK ENOTSUP
        92, 28, 63, 60, 38, 107, 20, 39, 88, 95,
        // ENOTTY ENXIO EOPNOTSUPP EOVERFLOW EPERM EPIPE EPROTO EPROTONOSUPPORT EPROTOTYPE ERANGE
        25, 6, 95, 75, 1, 32, 71, 93, 91, 34,
        // EROFS ESPIPE ESRCH ESTALE ETIME ETIMEDOUT
        30, 29, 3, 116, 62, 110,
    ];
    pub const ALIASES: [(i32, i32); 0] = [];

    /// `EAI_AGAIN`, `EAI_FAMILY`, `EAI_MEMORY`, `EAI_NONAME`, `EAI_NODATA`, `EAI_SOCKTYPE`.
    #[cfg(target_os = "android")]
    pub const NAME_ERRORS: [i32; 6] = [2, 5, 6, 8, 7, 10];
    #[cfg(not(target_os = "android"))]
    pub const NAME_ERRORS: [i32; 6] = [-3, -6, -10, -2, -5, -7];
    /// `EAI_SYSTEM`: the error is in `errno`.
    pub const NAME_ERROR_OF_SYSTEM: Option<i32> = Some(if cfg!(target_os = "android") { 11 } else { -11 });
    /// `AI_PASSIVE`, `AI_CANONNAME`, `AI_NUMERICHOST`, `AI_NUMERICSERV`.
    pub const LOOKUP_FLAGS: [i32; 4] = [1, 2, 4, if cfg!(target_os = "android") { 8 } else { 0x400 }];
    /// `NI_NOFQDN`, `NI_NUMERICHOST`, `NI_NAMEREQD`, `NI_NUMERICSERV`, `NI_DGRAM`.
    pub const NAME_FLAGS: [i32; 5] = if cfg!(target_os = "android") { [1, 2, 4, 8, 16] } else { [4, 1, 8, 2, 16] };

    pub const SOL_SOCKET: i32 = 1;
    pub const SO_LINGER: i32 = 13;
    /// `IP_TOS`, `IP_TTL`, `IP_MULTICAST_LOOP`, `IP_MULTICAST_TTL`, `IP_ADD_MEMBERSHIP`, `IP_DROP_MEMBERSHIP`.
    pub const IP_OPTIONS: [i32; 6] = [1, 2, 34, 33, 35, 36];
    /// `SO_REUSEADDR`, `SO_OOBINLINE`, `SO_SNDBUF`, `SO_RCVBUF`, `SO_SNDLOWAT`, `SO_RCVLOWAT`, `SO_TYPE`, `SO_ERROR`.
    pub const SOCKET_OPTIONS: [i32; 8] = [2, 10, 7, 8, 19, 18, 3, 4];
    /// The parts of `linger`.
    pub type LingerPart = i32;

    pub const POLL_IN: i16 = 0x001;
    /// `POLLRDNORM`, `POLLRDBAND`, `POLLPRI`, `POLLWRNORM`, `POLLWRBAND`, `POLLERR`, `POLLHUP`, `POLLNVAL`.
    pub const POLL: [i16; 8] = [0x040, 0x080, 0x002, 0x100, 0x200, 0x008, 0x010, 0x020];

    pub const AF_INET6: i32 = 10;
    /// Not to wait, and no signal for a connection that is gone.
    const MSG_DONTWAIT: i32 = 0x40;
    const MSG_NOSIGNAL: i32 = 0x4000;

    #[repr(C)]
    struct IfAddrs {
        next: *mut IfAddrs,
        name: *const c_char,
        flags: u32,
        addr: *const c_void,
        netmask: *const c_void,
        broadcast: *const c_void,
        data: *const c_void,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: usize, timeout: c_int) -> c_int;
        fn ioctl(fd: c_int, request: c_int, ...) -> c_int;
        fn getifaddrs(list: *mut *mut IfAddrs) -> c_int;
        fn freeifaddrs(list: *mut IfAddrs);
    }

    pub fn start() {}
    pub fn fd(socket: &Socket) -> Fd {
        socket.as_raw_fd()
    }
    impl PollFd {
        pub fn new(socket: &Socket, events: i16) -> Self {
            Self { fd: fd(socket), events, revents: 0 }
        }
    }
    pub fn poll_raw(fds: &mut [PollFd], timeout: i32) -> i32 {
        // SAFETY: `fds` is as long as it says.
        unsafe { poll(fds.as_mut_ptr(), fds.len(), timeout) }
    }
    pub fn at_mark(socket: &Socket) -> io::Result<bool> {
        const SIOCATMARK: c_int = 0x8905;
        let mut at_mark: c_int = 0;
        // SAFETY: the request writes one `int`.
        check(unsafe { ioctl(fd(socket), SIOCATMARK, &raw mut at_mark) })?;
        Ok(at_mark != 0)
    }
    /// Runs a send or receive with the flags of the host, which does not wait if `no_wait`.
    pub fn transfer<T>(
        socket: &Socket,
        flags: i32,
        no_wait: bool,
        run: impl FnOnce(&Socket, i32) -> io::Result<T>,
    ) -> io::Result<T> {
        run(socket, flags | MSG_NOSIGNAL | if no_wait { MSG_DONTWAIT } else { 0 })
    }
    pub fn after_create(_: &Socket) {}
    pub fn after_accept(_: &Socket) -> io::Result<()> {
        Ok(())
    }

    /// Netmask and broadcast address of the interface with this address.
    pub fn interface(address: Ipv4Addr) -> Option<[Ipv4Addr; 2]> {
        // SAFETY: addresses in the list are null or a whole `sockaddr` of their family.
        let ipv4 = |addr: *const c_void| unsafe {
            (!addr.is_null() && addr.cast::<u16>().read_unaligned() == 2)
                .then(|| Ipv4Addr::from(addr.cast::<[u8; 4]>().add(1).read_unaligned()))
        };
        let mut list = null_mut();
        // SAFETY: the list is only used until it is freed.
        unsafe {
            check(getifaddrs(&mut list)).ok()?;
            let mut found = None;
            let mut at = list;
            while let Some(entry) = at.as_ref().filter(|_| found.is_none()) {
                if ipv4(entry.addr) == Some(address) {
                    let mask = ipv4(entry.netmask).unwrap_or(Ipv4Addr::BROADCAST);
                    // A connection from point to point has none, on which the C++ crashes.
                    found = Some([mask, ipv4(entry.broadcast).unwrap_or(address | !mask)]);
                }
                at = entry.next;
            }
            freeifaddrs(list);
            found
        }
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::io::AsRawSocket;

    pub type Fd = usize;
    /// `WSAPOLLFD`.
    #[repr(C)]
    pub struct PollFd {
        fd: Fd,
        pub events: i16,
        pub revents: i16,
    }

    pub const BAD_FD: i32 = 10009;
    pub const INVALID: i32 = 10022;
    /// As for Linux. 0 stands for those that Winsock does not give.
    #[rustfmt::skip]
    pub const ERRORS: [i32; 76] = [
        // E2BIG EACCES EADDRINUSE EADDRNOTAVAIL EAFNOSUPPORT EWOULDBLOCK EALREADY EBADF EBADMSG EBUSY
        0, 10013, 10048, 10049, 10047, 10035, 10037, 10009, 0, 0,
        // ECANCELED ECHILD ECONNABORTED ECONNREFUSED ECONNRESET EDEADLK EDESTADDRREQ EDOM EDQUOT EEXIST
        0, 0, 10053, 10061, 10054, 0, 10039, 0, 10069, 0,
        // EFAULT EFBIG EHOSTUNREACH EIDRM EILSEQ EINPROGRESS EINTR EINVAL EIO EISCONN
        10014, 0, 10065, 0, 0, 10036, 10004, 10022, 0, 10056,
        // EISDIR ELOOP EMFILE EMLINK EMSGSIZE EMULTIHOP ENAMETOOLONG ENETDOWN ENETRESET ENETUNREACH
        0, 10062, 10024, 0, 10040, 0, 10063, 10050, 10052, 10051,
        // ENFILE ENOBUFS ENODATA ENODEV ENOENT ENOEXEC ENOLCK ENOLINK ENOMEM ENOMSG
        0, 10055, 0, 0, 0, 0, 0, 0, 0, 0,
        // ENOPROTOOPT ENOSPC ENOSR ENOSTR ENOSYS ENOTCONN ENOTDIR ENOTEMPTY ENOTSOCK ENOTSUP
        10042, 0, 0, 0, 0, 10057, 0, 10066, 0, 0,
        // ENOTTY ENXIO EOPNOTSUPP EOVERFLOW EPERM EPIPE EPROTO EPROTONOSUPPORT EPROTOTYPE ERANGE
        0, 0, 10045, 0, 0, 0, 0, 10043, 10041, 0,
        // EROFS ESPIPE ESRCH ESTALE ETIME ETIMEDOUT
        0, 0, 0, 10070, 0, 10060,
    ];
    /// `WSAENOTSOCK` is a closed socket (8), `WSAESHUTDOWN` one without a connection (56).
    pub const ALIASES: [(i32, i32); 2] = [(10038, 8), (10058, 56)];

    pub const NAME_ERRORS: [i32; 6] = [11002, 10047, 8, 11001, 11004, 10044];
    pub const NAME_ERROR_OF_SYSTEM: Option<i32> = None;
    pub const LOOKUP_FLAGS: [i32; 4] = [1, 2, 4, 8];
    pub const NAME_FLAGS: [i32; 5] = [1, 2, 4, 8, 16];

    pub const SOL_SOCKET: i32 = 0xFFFF;
    pub const SO_LINGER: i32 = 0x80;
    pub const IP_OPTIONS: [i32; 6] = [3, 4, 11, 10, 12, 13];
    pub const SOCKET_OPTIONS: [i32; 8] = [0x4, 0x100, 0x1001, 0x1002, 0x1003, 0x1004, 0x1008, 0x1007];
    pub type LingerPart = u16;

    pub const POLL_IN: i16 = 0x300;
    pub const POLL: [i16; 8] = [0x100, 0x200, 0x400, 0x010, 0x020, 0x001, 0x002, 0x004];

    pub const AF_INET6: i32 = 23;

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAPoll(fds: *mut PollFd, count: u32, timeout: c_int) -> c_int;
        fn ioctlsocket(socket: Fd, request: c_int, value: *mut u32) -> c_int;
        fn WSAIoctl(
            socket: Fd,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            written: *mut u32,
            overlapped: *mut c_void,
            completion: *const c_void,
        ) -> c_int;
    }

    /// The standard library starts Winsock with its first socket.
    pub fn start() {
        drop(std::net::UdpSocket::bind("127.0.0.1:0"));
    }
    pub fn fd(socket: &Socket) -> Fd {
        socket.as_raw_socket() as Fd
    }
    impl PollFd {
        pub fn new(socket: &Socket, events: i16) -> Self {
            Self { fd: fd(socket), events, revents: 0 }
        }
    }
    pub fn poll_raw(fds: &mut [PollFd], timeout: i32) -> i32 {
        // SAFETY: `fds` is as long as it says.
        unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout) }
    }
    pub fn at_mark(socket: &Socket) -> io::Result<bool> {
        const SIOCATMARK: c_int = 0x4004_7307;
        let mut at_mark = 0;
        // SAFETY: the request writes one `u_long`.
        check(unsafe { ioctlsocket(fd(socket), SIOCATMARK, &mut at_mark) })?;
        Ok(at_mark != 0)
    }
    /// There is no flag for `no_wait`, so the socket itself changes for the call.
    pub fn transfer<T>(
        socket: &Socket,
        flags: i32,
        no_wait: bool,
        run: impl FnOnce(&Socket, i32) -> io::Result<T>,
    ) -> io::Result<T> {
        if no_wait {
            socket.set_nonblocking(true)?;
        }
        let result = run(socket, flags);
        if no_wait {
            let _ = socket.set_nonblocking(false);
        }
        result
    }
    fn control(socket: &Socket, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        // SAFETY: both buffers are as long as they say, and nothing goes on after the call.
        check(unsafe {
            WSAIoctl(
                fd(socket),
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut written,
                null_mut(),
                null(),
            )
        })?;
        Ok(written as usize)
    }
    /// Turns off that a UDP socket fails because somebody did not take what it sent.
    pub fn after_create(socket: &Socket) {
        const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
        let _ = control(socket, SIO_UDP_CONNRESET, &[0; 4], &mut []);
    }
    /// The new socket would take after the one that listens. On the console and on Linux it waits.
    pub fn after_accept(socket: &Socket) -> io::Result<()> {
        socket.set_nonblocking(false)
    }

    pub fn interface(address: Ipv4Addr) -> Option<[Ipv4Addr; 2]> {
        const SIO_GET_INTERFACE_LIST: u32 = 0x4004_747F;
        /// `INTERFACE_INFO`: flags, then address, broadcast address and netmask with 24 bytes each.
        const ENTRY: usize = 76;
        let socket = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).ok()?;
        let mut list = vec![0; 100 * ENTRY];
        let len = control(&socket, SIO_GET_INTERFACE_LIST, &[], &mut list).ok()?;
        let mut entries = list[..len].as_chunks::<ENTRY>().0.iter().map(|entry| {
            [4, 28, 52].map(|at| {
                let bytes: [u8; 4] = entry[at + 4..at + 8].try_into().expect("4 bytes");
                Ipv4Addr::from(bytes)
            })
        });
        entries.find(|entry| entry[0] == address).map(|[_, broadcast, mask]| [mask, broadcast])
    }
}

pub use os::{after_accept, after_create, at_mark, interface, start, transfer};

fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

/// What the console says for an error of the host: a negative number. One that it does not have stays as it is.
pub fn error_to_guest(error: &io::Error) -> i32 {
    let code = error.raw_os_error().unwrap_or(INVALID);
    let alias = os::ALIASES.iter().find(|(host, _)| *host == code).map(|(_, guest)| *guest);
    let known = || os::ERRORS.iter().position(|host| *host == code).map(|at| at as i32 + 1);
    alias.or_else(known).map_or(code, |guest| -guest)
}
/// The same for `getaddrinfo` and `getnameinfo`.
fn name_error_to_guest(code: i32) -> i32 {
    if Some(code) == os::NAME_ERROR_OF_SYSTEM {
        return error_to_guest(&io::Error::last_os_error());
    }
    // `EAI_NODATA` is what Android says for most names that do not exist. The C++ passes it on as a positive number.
    const GUEST: [i32; 6] = [302, 303, 304, 305, 305, 307];
    os::NAME_ERRORS.iter().position(|host| *host == code).map_or(code, |at| -GUEST[at])
}

fn bits_to_host(guest: u32, host: &[i32]) -> i32 {
    host.iter().enumerate().filter(|(bit, _)| guest >> bit & 1 != 0).fold(0, |bits, (_, flag)| bits | flag)
}
fn bits_to_guest(bits: i32, host: &[i32]) -> u32 {
    host.iter().enumerate().filter(|(_, flag)| bits & **flag != 0).fold(0, |bits, (bit, _)| bits | 1 << bit)
}

/// -1 for a family that is not known.
fn family_to_host(guest: i32) -> i32 {
    match guest {
        0 | 2 => guest,
        23 => os::AF_INET6,
        _ => -1,
    }
}
fn family_to_guest(host: i32) -> i32 {
    match host {
        0 | 2 => host,
        os::AF_INET6 => 23,
        _ => -1,
    }
}
/// Types and protocols have the same numbers everywhere.
fn if_known(value: i32, known: [i32; 3]) -> i32 {
    if known.contains(&value) { value } else { -1 }
}
const TYPES: [i32; 3] = [0, 1, 2];
const PROTOCOLS: [i32; 3] = [0, 6, 17];

const IPPROTO_IP: i32 = 0;
const IPPROTO_TCP: i32 = 6;
const IP_TTL: i32 = os::IP_OPTIONS[1];
const DEFAULT_TTL: i32 = 64;

/// A socket option of the host: level and number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SockOpt(pub i32, pub i32);
impl SockOpt {
    pub fn from_guest(level: u32, option: i32) -> Self {
        let socket = |at: usize| Self(SOL_SOCKET, os::SOCKET_OPTIONS[at]);
        match (level, option) {
            (0, 7..=12) => Self(IPPROTO_IP, os::IP_OPTIONS[option as usize - 7]),
            (0xFFFF, 0x0004) => socket(0),
            (0xFFFF, 0x0080) => Self(SOL_SOCKET, SO_LINGER),
            (0xFFFF, 0x0100) => socket(1),
            // Winsock does not have 0x1003 and 0x1004.
            (0xFFFF, 0x1001..=0x1004) => socket(option as usize - 0x1001 + 2),
            (0xFFFF, 0x1008) => socket(6),
            (0xFFFF, 0x1009) => socket(7),
            (6, 0x2001) => Self(IPPROTO_TCP, 1),
            // TCP_MAXSEG and TCP_STDURG, which nobody seems to use.
            (6, 0x2002 | 0x2003) => Self(IPPROTO_TCP, -1),
            _ => Self(SOL_SOCKET, option),
        }
    }
    fn is_linger(self) -> bool {
        self == Self(SOL_SOCKET, SO_LINGER)
    }

    /// The value as the console wants it: `out` keeps its length, or gets that of a value that does not fit it.
    pub fn get(self, socket: &Socket, out: &mut Vec<u8>) -> io::Result<()> {
        // Everything but `linger` is an `int`, truth values too.
        // Numbers that are not in the table reach the host, and for `SO_GET_FILTER` Linux counts the length in instructions
        // of 8 bytes: 4 of them are 32 bytes.
        let mut value = [0u8; 64];
        let mut len = if self.is_linger() { 2 * size_of::<os::LingerPart>() as u32 } else { 4 };
        // SAFETY: `value` has room for `len` bytes, and for as many instructions.
        check(unsafe { getsockopt(os::fd(socket), self.0, self.1, value.as_mut_ptr().cast(), &mut len) })?;
        // Winsock has truth values of one byte.
        let value = &value[..len.max(4) as usize];
        if self.is_linger() && len as usize == 2 * size_of::<os::LingerPart>() {
            let [on, seconds]: [os::LingerPart; 2] = bytemuck::pod_read_unaligned(value);
            #[allow(clippy::unnecessary_cast)] // Not on Windows.
            let value = [on as u32, seconds as u32];
            for (out, byte) in out.iter_mut().zip(bytemuck::bytes_of(&value)) {
                *out = *byte;
            }
        } else {
            if !matches!(out.len(), 1 | 2 | 4) || value.len() != 4 {
                log::error!("Socket option {self:?} has {} bytes, and the program wants {}", value.len(), out.len());
                out.truncate(value.len());
            }
            let len = out.len();
            out.copy_from_slice(&value[..len]);
        }
        Ok(())
    }
    pub fn set(self, socket: &Socket, value: &[u8]) -> io::Result<()> {
        let mut int = match *value {
            [a] => i32::from(a),
            [a, b] => i32::from(u16::from_le_bytes([a, b])),
            [a, b, c, d] => i32::from_le_bytes([a, b, c, d]),
            _ => 0,
        };
        // Setting it to 0 means the default.
        if self == Self(IPPROTO_IP, IP_TTL) && int == 0 {
            int = DEFAULT_TTL;
        }
        let linger = (self.is_linger() && value.len() == 8).then(|| {
            let [on, seconds]: [u32; 2] = bytemuck::pod_read_unaligned(value);
            [on as os::LingerPart, seconds as os::LingerPart]
        });
        let host: &[u8] = match (&linger, value.len()) {
            (Some(linger), _) => bytemuck::bytes_of(linger),
            (None, 1 | 2 | 4) => bytemuck::bytes_of(&int),
            (None, len) => {
                log::error!("Socket option {self:?} is set with {len} bytes");
                value
            }
        };
        // SAFETY: `host` is as long as it says.
        check(unsafe { setsockopt(os::fd(socket), self.0, self.1, host.as_ptr().cast(), host.len() as u32) })?;
        Ok(())
    }
}

/// The bits of `events` and `revents` on the console, in the order of [`os::POLL`].
///
/// It takes its second bit (`POLLRDBAND`) for `POLLPRI`, so what the host says of `POLLRDBAND` is in the third.
pub mod guest_poll {
    pub const WRITE: u32 = 1 << 3;
    pub const WRITE_BAND: u32 = 1 << 4;
    pub const INVALID: u32 = 1 << 7;
}
/// What to wait for, and whether the program has the wrong value for `POLLOUT` that is in libctru and in some homebrew
/// with libcurl.
pub fn poll_to_host(mut guest: u32) -> (i16, bool) {
    use guest_poll::*;
    let has_bug = guest & (WRITE | WRITE_BAND) == WRITE_BAND;
    if has_bug {
        guest ^= WRITE | WRITE_BAND;
    }
    let [read, _, priority, write, write_band, ..] = os::POLL;
    // Winsock refuses the other two.
    let host = if cfg!(windows) { [read, 0, 0, write, 0] } else { [read, priority, 0, write, write_band] };
    let bits = host.iter().enumerate().filter(|(bit, _)| guest >> bit & 1 != 0);
    (bits.fold(0, |bits, (_, flag)| bits | flag), has_bug)
}
pub fn poll_to_guest(host: i16, has_bug: bool) -> u32 {
    let [read, read_band, _, write, write_band, error, hang_up, invalid] = os::POLL;
    let mut guest = 0;
    for (flag, bit) in [(read, 0), (read_band, 2), (write, 3), (write_band, 4), (error, 5), (hang_up, 6), (invalid, 7)]
    {
        if host & flag != 0 {
            guest |= if bit == 3 && has_bug { guest_poll::WRITE_BAND } else { 1 << bit };
        }
    }
    guest
}

/// Waits until something happens on one of them, and says on how many. `timeout` is in milliseconds, and below 0 there is
/// none.
pub fn poll(fds: &mut [PollFd], timeout: i32) -> io::Result<i32> {
    check(os::poll_raw(fds, timeout))
}

/// `hints` of `getaddrinfo`, as the console has them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hints {
    pub flags: u32,
    pub family: i32,
    pub kind: i32,
    pub protocol: i32,
}
pub struct Found {
    pub hints: Hints,
    pub addr: SockAddr,
    /// Only in the first one, if asked for.
    pub canonical: Option<CString>,
}

/// `getaddrinfo`, with the error of the console.
pub fn look_up(node: Option<&CStr>, service: Option<&CStr>, hints: Option<Hints>) -> Result<Vec<Found>, i32> {
    let hints = hints.map(|guest| {
        let mut kind = if_known(guest.kind, TYPES);
        let mut protocol = if_known(guest.protocol, PROTOCOLS);
        // The console does this too.
        match (kind, protocol) {
            (1, 0) => protocol = 6,
            (kind, 0) if kind != 0 => protocol = 17,
            (0, 6) => kind = 1,
            (0, protocol) if protocol != 0 => kind = 2,
            _ => {}
        }
        AddrInfo {
            flags: bits_to_host(guest.flags, &os::LOOKUP_FLAGS),
            family: family_to_host(guest.family),
            kind,
            protocol,
            addr_len: 0,
            canonical: null_mut(),
            addr: null_mut(),
            next: null_mut(),
        }
    });
    let text = |text: Option<&CStr>| text.map_or(null(), CStr::as_ptr);
    let mut list = null_mut();
    // SAFETY: the texts end with 0, and the list is only used until it is freed.
    unsafe {
        let error = getaddrinfo(text(node), text(service), hints.as_ref().map_or(null(), |hints| hints), &mut list);
        if error != 0 {
            return Err(name_error_to_guest(error));
        }
        let mut found = Vec::new();
        let mut at = list;
        while let Some(entry) = at.as_ref() {
            let addr = SockAddr::try_init(|storage, len| {
                #[allow(clippy::unnecessary_cast)] // Not on Linux.
                let size = (entry.addr_len as usize).min(*len as usize);
                storage.cast::<u8>().copy_from_nonoverlapping(entry.addr.cast(), size);
                *len = size as _;
                Ok(())
            });
            found.push(Found {
                hints: Hints {
                    flags: bits_to_guest(entry.flags, &os::LOOKUP_FLAGS),
                    family: family_to_guest(entry.family),
                    kind: if_known(entry.kind, TYPES),
                    protocol: if_known(entry.protocol, PROTOCOLS),
                },
                addr: addr.expect("nothing in it fails").1,
                canonical: (!entry.canonical.is_null()).then(|| CStr::from_ptr(entry.canonical).to_owned()),
            });
            at = entry.next;
        }
        freeaddrinfo(list);
        Ok(found)
    }
}

/// `getnameinfo`, with the flags and the error of the console. Fills `host` and `service`, whose text ends with 0; an
/// empty one is not asked for.
pub fn name_of(addr: &SockAddr, host: &mut [u8], service: &mut [u8], flags: u32) -> Result<(), i32> {
    let pointer = |buffer: &mut [u8]| if buffer.is_empty() { null_mut() } else { buffer.as_mut_ptr().cast() };
    // SAFETY: the address and both buffers are as long as they say.
    let error = unsafe {
        getnameinfo(
            addr.as_ptr().cast(),
            addr.len() as u32,
            pointer(host),
            host.len() as NameLen,
            pointer(service),
            service.len() as NameLen,
            bits_to_host(flags, &os::NAME_FLAGS),
        )
    };
    if error == 0 { Ok(()) } else { Err(name_error_to_guest(error)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The standard library knows the numbers of the host as well.
    #[test]
    fn errors_have_the_numbers_of_the_console() {
        use io::ErrorKind::*;
        let kinds = [
            (3, AddrInUse),
            (4, AddrNotAvailable),
            (6, WouldBlock),
            (13, ConnectionAborted),
            (14, ConnectionRefused),
            (15, ConnectionReset),
            (23, HostUnreachable),
            (27, Interrupted),
            (28, InvalidInput),
            (38, NetworkDown),
            (40, NetworkUnreachable),
            (56, NotConnected),
            (76, TimedOut),
        ];
        for (guest, kind) in kinds {
            let error = io::Error::from_raw_os_error(os::ERRORS[guest - 1]);
            // The library does not name this one on Windows.
            if !(cfg!(windows) && kind == Interrupted) {
                assert_eq!(error.kind(), kind, "{guest}");
            }
            assert_eq!(error_to_guest(&error), -(guest as i32));
        }
        assert_eq!(error_to_guest(&io::Error::from_raw_os_error(BAD_FD)), -8);
        // No number is in there twice, but for those that Linux has twice itself.
        for (at, code) in os::ERRORS.iter().enumerate().filter(|(_, code)| **code != 0) {
            let first = os::ERRORS.iter().position(|other| other == code).unwrap();
            assert!(first == at || (first, at) == (59, 62), "{code}");
        }
        assert_eq!(error_to_guest(&io::Error::from_raw_os_error(54_321)), 54_321);
    }

    #[test]
    fn poll_bits_go_both_ways() {
        let same = [1, 8, 9];
        for guest in same {
            let (host, has_bug) = poll_to_host(guest);
            assert!(!has_bug);
            assert_eq!(poll_to_guest(host, has_bug), guest);
        }
        // `POLLOUT` of libctru comes back as it was.
        assert_eq!(poll_to_host(0x10), (poll_to_host(8).0, true));
        assert_eq!(poll_to_guest(poll_to_host(0x10).0, true), 0x10);
        // Both bits are both bits, and what only the host sets is not asked for.
        assert!(!poll_to_host(0x18).1);
        assert_eq!(poll_to_host(0xE4), (0, false));
        let [.., error, hang_up, invalid] = os::POLL;
        assert_eq!(poll_to_guest(error | hang_up | invalid, false), 0xE0);
        // Data that is ready is seen under both of its names.
        assert_ne!(POLL_IN & if cfg!(windows) { os::POLL[0] } else { 1 }, 0);
    }

    #[test]
    fn flags_and_numbers_of_names() {
        assert_eq!(bits_to_guest(bits_to_host(0xFFFF_FFFF, &os::LOOKUP_FLAGS), &os::LOOKUP_FLAGS), 0xF);
        assert_eq!(bits_to_guest(bits_to_host(0b10101, &os::NAME_FLAGS), &os::NAME_FLAGS), 0b10101);
        for family in [0, 2, 23, -1] {
            assert_eq!(family_to_guest(family_to_host(family)), family);
        }
        assert_eq!(family_to_host(1), -1);
        assert_eq!(os::NAME_ERRORS.map(name_error_to_guest), [-302, -303, -304, -305, -305, -307]);
    }
}

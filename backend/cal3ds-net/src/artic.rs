// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-artic-client`: Artic Base client.
//!
//! Protocol of `artic_base_common.h`: a control socket and a pool of handler sockets that the server
//! assigns. Requests block, so services call them from `Request::run_async`.
//!
//! All numbers are little endian. The client writes a request of 0x28 bytes and 0x20 bytes per parameter to the control
//! socket. Methods that start with `$` are answered there, the others on any handler socket: a packet of 0x20 bytes,
//! then the buffers. A server that needs a big buffer asks for it on the handler socket first.

use log::{error, info, warn};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 5543;

const SERVER_VERSION: i32 = 2;

/// Seconds, ten times as fast in tests.
const fn seconds(count: u64) -> Duration {
    Duration::from_millis(count * if cfg!(test) { 100 } else { 1000 })
}
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For an answer on the control socket. A write there gets the same time: with the socket stuck no ping could be sent
/// either, and nothing would ever end the wait.
/// In tests longer than a busy PC keeps a thread waiting.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 10 });
/// A ping is sent after this silence, looked for at each `PING_POLL`.
const PING_IDLE: Duration = seconds(7);
const PING_POLL: Duration = seconds(3);
const READY_TRIES: u32 = 100;
const READY_INTERVAL: Duration = seconds(1).checked_div(10).unwrap();
/// How long the end of a [`UdpStream`] may go unnoticed.
const UDP_POLL: Duration = Duration::from_millis(50);

const METHOD_SIZE: usize = 0x20;
const INLINE_SIZE: usize = 0x1C;
const PACKET_SIZE: usize = 0x20;

/// `ArticResult`.
mod outcome {
    pub const SUCCESS: u32 = 0;
    pub const METHOD_NOT_FOUND: u32 = 1;
    pub const METHOD_ERROR: u32 = 2;
    pub const PROVIDE_INPUT: u32 = 3;
}

/// Told about errors and traffic, from any thread. `cal3ds-core` puts them in the statistics.
#[derive(Default)]
pub struct Callbacks {
    /// Called once, when the connection is lost and nobody called [`Client::stop`], or when it could not be made. The text
    /// is for the player and often empty.
    pub error: Option<Box<dyn Fn(&str) + Send + Sync>>,
    pub traffic: Option<Box<dyn Fn(u32) + Send + Sync>>,
    /// The low 32 bits are of `PerfArticEventBits`. Bit 32 is set when they turn on, clear when they turn off.
    pub event: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

/// A connection to a console. Ends with [`Client::stop`] or when dropped.
pub struct Client {
    shared: Arc<Shared>,
    /// The ping and one thread per handler socket.
    threads: Vec<JoinHandle<()>>,
}

/// Method name and parameters in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub parameters: Vec<Parameter>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parameter {
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    Buffer(Vec<u8>),
}

impl Request {
    pub fn new(method: &str) -> Self {
        Self { method: method.into(), parameters: Vec::new() }
    }
    pub fn i8(mut self, value: i8) -> Self {
        self.parameters.push(Parameter::I8(value));
        self
    }
    pub fn i16(mut self, value: i16) -> Self {
        self.parameters.push(Parameter::I16(value));
        self
    }
    pub fn i32(mut self, value: i32) -> Self {
        self.parameters.push(Parameter::I32(value));
        self
    }
    pub fn i64(mut self, value: i64) -> Self {
        self.parameters.push(Parameter::I64(value));
        self
    }
    pub fn buffer(mut self, value: impl Into<Vec<u8>>) -> Self {
        self.parameters.push(Parameter::Buffer(value.into()));
        self
    }

    /// Buffers that do not fit into their parameter. Their position here is their id.
    fn big_buffers(&self) -> impl Iterator<Item = &[u8]> {
        self.parameters.iter().filter_map(|parameter| match parameter {
            Parameter::Buffer(data) if data.len() > INLINE_SIZE => Some(&data[..]),
            _ => None,
        })
    }

    /// `RequestPacket` and its `RequestParameter`s. A name that is too long is cut.
    fn encode(&self, id: u32) -> Vec<u8> {
        let mut method = [0; METHOD_SIZE];
        let length = self.method.len().min(METHOD_SIZE);
        method[..length].copy_from_slice(&self.method.as_bytes()[..length]);

        let mut out = Vec::with_capacity(METHOD_SIZE + 8 + self.parameters.len() * (INLINE_SIZE + 4));
        out.extend(id.to_le_bytes());
        out.extend(method);
        out.extend((self.parameters.len() as u32).to_le_bytes());
        let mut big_buffers = 0u16;
        for parameter in &self.parameters {
            // The second number is the size of an inline buffer, the id of a big one, and 0 for integers.
            let (kind, number, data) = match parameter {
                Parameter::I8(value) => (0u16, 0, &value.to_le_bytes()[..]),
                Parameter::I16(value) => (1, 0, &value.to_le_bytes()[..]),
                Parameter::I32(value) => (2, 0, &value.to_le_bytes()[..]),
                Parameter::I64(value) => (3, 0, &value.to_le_bytes()[..]),
                Parameter::Buffer(data) if data.len() <= INLINE_SIZE => (4, data.len() as u16, &data[..]),
                Parameter::Buffer(data) => {
                    big_buffers += 1;
                    (5, big_buffers - 1, &(data.len() as i32).to_le_bytes()[..])
                }
            };
            let mut inline = [0; INLINE_SIZE];
            inline[..data.len()].copy_from_slice(data);
            out.extend(kind.to_le_bytes());
            out.extend(number.to_le_bytes());
            out.extend(inline);
        }
        out
    }
}

/// Answer of a method that was found and ran.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    /// Often a console result code.
    pub result: i32,
    /// By buffer id.
    pub buffers: Vec<(u32, Vec<u8>)>,
}
impl Response {
    /// The buffers follow each other as id, size and data. As in the C++, an empty one at the very end does not count, and
    /// one that is longer than the answer ends the list.
    fn parse(result: i32, mut data: &[u8]) -> Self {
        let mut buffers = Vec::new();
        while data.len() > 8 {
            let (header, rest) = data.split_at(8);
            let [id, size] = words(header);
            let Some((buffer, rest)) = rest.split_at_checked(size as usize) else { break };
            buffers.push((id, buffer.to_vec()));
            data = rest;
        }
        Self { result, buffers }
    }

    pub fn buffer(&self, id: u32) -> Option<&[u8]> {
        self.buffers.iter().find(|(found, _)| *found == id).map(|(_, data)| &data[..])
    }
    /// A buffer that holds exactly one `T`.
    pub fn value<T: bytemuck::Pod>(&self, id: u32) -> Option<T> {
        bytemuck::try_pod_read_unaligned(self.buffer(id)?).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ServerLog {
    Debug = 0,
    Info = 1,
    Warning = 2,
    Error = 3,
}

/// Little-endian words at the start of `bytes`, which holds that many.
fn words<const N: usize>(bytes: &[u8]) -> [u32; N] {
    std::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap()))
}

struct Waiting {
    request: Arc<Request>,
    reply: mpsc::Sender<Option<Response>>,
}

struct Shared {
    server: Ipv4Addr,
    callbacks: Callbacks,
    max_request_size: usize,
    max_parameters: usize,

    control: TcpStream,
    /// Held for a request on `control`, with its answer if that comes there.
    control_use: Mutex<()>,
    last_sent: Mutex<Instant>,
    next_id: AtomicU32,
    ping: AtomicBool,

    /// Set before the sockets are closed. No error is reported after that.
    stopped: AtomicBool,
    handlers: Mutex<Vec<Arc<TcpStream>>>,
    handlers_running: AtomicUsize,
    /// `None` once no handler is left that could answer.
    waiting: Mutex<Option<HashMap<u32, Waiting>>>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stopped.load(SeqCst)
    }

    /// `SignalCommunicationError`. Of several errors only the first is reported: the others follow from it.
    fn fail(&self, message: &str) {
        if self.stopped.swap(true, SeqCst) {
            return;
        }
        self.close();
        error!("Artic: communication error");
        if let Some(error) = &self.callbacks.error {
            error(message);
        }
    }

    /// Wakes every thread that reads or writes.
    fn close(&self) {
        for handler in self.handlers.lock().iter() {
            let _ = handler.shutdown(Shutdown::Both);
        }
        let _ = self.control.shutdown(Shutdown::Both);
    }

    fn traffic(&self, bytes: usize) {
        if let Some(traffic) = &self.callbacks.traffic {
            traffic(bytes as u32);
        }
    }

    /// Fills `buffer`. A server that closed the connection is an error; the C++ waits for it forever.
    fn read(&self, mut socket: &TcpStream, buffer: &mut [u8], deadline: Option<Instant>) -> io::Result<()> {
        let mut done = 0;
        while done < buffer.len() {
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(ErrorKind::TimedOut.into());
                }
                socket.set_read_timeout(Some(left))?;
            }
            match socket.read(&mut buffer[done..]) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => {
                    self.traffic(count);
                    done += count;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn write(&self, mut socket: &TcpStream, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            match socket.write(data) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(count) => {
                    self.traffic(count);
                    data = &data[count..];
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn new_id(&self) -> u32 {
        self.next_id.fetch_add(1, SeqCst)
    }

    /// `SendSimpleRequest`: a method of the server itself, answered with text on the control socket.
    fn ask(&self, method: &str) -> io::Result<String> {
        let id = self.new_id();
        let mut packet = [0; PACKET_SIZE];
        {
            let _use = self.control_use.lock();
            self.write(&self.control, &Request::new(method).encode(id))?;
            self.read(&self.control, &mut packet, Some(Instant::now() + CONTROL_TIMEOUT))?;
            if words(&packet) != [id] {
                return Err(io::Error::new(ErrorKind::InvalidData, "answer to another request"));
            }
            *self.last_sent.lock() = Instant::now();
        }
        let text = packet[4..].split(|&byte| byte == 0).next().unwrap_or_default();
        Ok(String::from_utf8_lossy(text).into_owned())
    }

    fn ask_number(&self, method: &str) -> io::Result<i32> {
        let text = self.ask(method)?;
        match text.trim_start().parse() {
            Ok(number) if number >= 0 => Ok(number),
            _ => Err(io::Error::new(ErrorKind::InvalidData, format!("{text:?} is not a number"))),
        }
    }

    /// Reads the limits of the server and waits until it is ready. Returns the ports of its handlers.
    fn handshake(&mut self) -> io::Result<Vec<u16>> {
        // Not a number is another version, too.
        let version = self.ask("$VERSION")?;
        if version.trim_start().parse() != Ok(SERVER_VERSION) {
            self.fail("\nIncompatible Artic Server version.\nCheck for updates to the Artic Server or Pomelo Native.");
            return Err(io::Error::new(ErrorKind::InvalidData, format!("incompatible server version: {version}")));
        }
        self.max_request_size = self.ask_number("$MAXSIZE")? as usize;
        self.max_parameters = self.ask_number("$MAXPARAM")? as usize;

        let list = self.ask("$PORTS")?;
        let ports: Result<Vec<u16>, _> =
            list.strip_suffix(',').unwrap_or(&list).split(',').map(|port| port.trim_start().parse()).collect();
        let ports =
            ports.map_err(|_| io::Error::new(ErrorKind::InvalidData, format!("bad list of ports: {list:?}")))?;

        for _ in 0..READY_TRIES {
            if self.ask("$READY")? == "1" {
                return Ok(ports);
            }
            thread::sleep(READY_INTERVAL);
        }
        Err(io::Error::new(ErrorKind::TimedOut, "the server does not get ready"))
    }

    /// Most silence before a dead server is noticed: 7 seconds, 3 until the next look, 10 for the answer.
    fn run_ping(&self) {
        while !self.stopped() {
            let silence = self.last_sent.lock().elapsed();
            if silence > PING_IDLE {
                if !self.ping.load(SeqCst) {
                    *self.last_sent.lock() = Instant::now();
                } else if let Err(e) = self.ask("$PING") {
                    if !self.stopped() {
                        warn!("Artic: no answer to a ping: {e}");
                    }
                    self.fail("");
                }
            }
            thread::park_timeout(PING_POLL);
        }
    }

    fn run_handler(&self, port: u16) {
        // The C++ tries a failed read again for 30 seconds. A stream socket does not recover from an error, and after
        // part of a packet the next read would start in the middle.
        if let Err(e) = self.handle(port) {
            if !self.stopped() {
                warn!("Artic: handler socket {port}: {e}");
            }
            self.fail("");
        }
        if self.handlers_running.fetch_sub(1, SeqCst) == 1 {
            // Drops the senders, so that nobody waits forever.
            *self.waiting.lock() = None;
        }
    }

    fn handle(&self, port: u16) -> io::Result<()> {
        let socket = Arc::new(open_socket(SocketAddrV4::new(self.server, port))?);
        {
            let mut handlers = self.handlers.lock();
            if self.stopped() {
                return Ok(());
            }
            handlers.push(socket.clone());
        }

        loop {
            let mut packet = [0; PACKET_SIZE];
            self.read(&socket, &mut packet, None)?;
            let [id, outcome, value, size] = words(&packet);
            let request =
                self.waiting.lock().as_ref().and_then(|waiting| waiting.get(&id)).map(|found| found.request.clone());
            let method = request.as_ref().map_or("(unknown)", |request| &request.method);

            let response = match outcome {
                outcome::SUCCESS => {
                    let size =
                        i32::try_from(size).map_err(|_| io::Error::new(ErrorKind::InvalidData, "negative size"))?;
                    let mut data = vec![0; size as usize];
                    self.read(&socket, &mut data, None)?;
                    Some(Response::parse(value as i32, &data))
                }
                outcome::PROVIDE_INPUT => {
                    let buffer = request.as_ref().and_then(|request| request.big_buffers().nth(value as usize));
                    match buffer {
                        Some(buffer) if buffer.len() == size as usize => {
                            self.write(&socket, &packet)?;
                            self.write(&socket, buffer)?;
                        }
                        _ => {
                            error!("Artic: method {method}: the server asks for a wrong buffer {value}");
                            packet[4..8].copy_from_slice(&outcome::METHOD_ERROR.to_le_bytes());
                            self.write(&socket, &packet)?;
                        }
                    }
                    continue; // The answer is still to come.
                }
                outcome::METHOD_NOT_FOUND => {
                    error!("Artic: method {method} not found by the server");
                    None
                }
                _ => {
                    // A `MethodState`: 1 to 5 bad parameters, 7 and 8 bad output, 9 the method itself.
                    error!("Artic: method {method} error {}", value as i32);
                    None
                }
            };
            let waiting = self.waiting.lock().as_mut().and_then(|waiting| waiting.remove(&id));
            if let Some(waiting) = waiting {
                let _ = waiting.reply.send(response);
            }
        }
    }
}

fn open_socket(address: SocketAddrV4) -> io::Result<TcpStream> {
    let socket = TcpStream::connect_timeout(&address.into(), CONNECT_TIMEOUT)?;
    // Every write is a whole message that the server waits for.
    socket.set_nodelay(true)?;
    Ok(socket)
}

fn open_control(address: &str) -> io::Result<(TcpStream, Ipv4Addr)> {
    let (host, port) = address
        .split_once(':')
        .and_then(|(host, port)| Some((host, port.parse().ok()?)))
        .unwrap_or((address, DEFAULT_PORT));
    let address = (host, port)
        .to_socket_addrs()?
        .find_map(|found| match found {
            SocketAddr::V4(found) => Some(found),
            SocketAddr::V6(_) => None,
        })
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no IPv4 address"))?;
    let socket = open_socket(address)?;
    socket.set_write_timeout(Some(CONTROL_TIMEOUT))?;
    Ok((socket, *address.ip()))
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new().name(name.into()).spawn(run).expect("cannot start a thread")
}

impl Client {
    /// Connects and checks the version. `address` may hold a port. An error goes to `Callbacks::error` as well.
    pub fn connect(address: &str, callbacks: Callbacks) -> io::Result<Arc<Self>> {
        info!("Artic: starting the client");
        let (control, server) = match open_control(address) {
            Ok(opened) => opened,
            Err(e) => {
                error!("Artic: cannot connect: {e}");
                if let Some(error) = &callbacks.error {
                    error("");
                }
                return Err(e);
            }
        };
        let mut shared = Shared {
            server,
            callbacks,
            max_request_size: 0,
            max_parameters: 0,
            control,
            control_use: Mutex::new(()),
            last_sent: Mutex::new(Instant::now()),
            next_id: AtomicU32::new(0),
            ping: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
            handlers: Mutex::default(),
            handlers_running: AtomicUsize::new(0),
            waiting: Mutex::new(Some(HashMap::new())),
        };
        let ports = shared.handshake().inspect_err(|e| {
            error!("Artic: cannot set up the connection: {e}");
            shared.fail("");
        })?;
        shared.handlers_running = AtomicUsize::new(ports.len());

        let shared = Arc::new(shared);
        let ping = shared.clone();
        let mut threads = vec![spawn("ArticPing", move || ping.run_ping())];
        for port in ports {
            let handler = shared.clone();
            threads.push(spawn("ArticHandler", move || handler.run_handler(port)));
        }
        Ok(Arc::new(Self { shared, threads }))
    }

    /// `None` after a communication error, which `Callbacks::error` was told about, and when the server does not know the
    /// method or could not run it, which is only logged. Waits as long as the method takes.
    pub fn send(&self, mut request: Request) -> Option<Response> {
        let shared = &self.shared;
        if shared.stopped() {
            return None;
        }
        if request.parameters.len() > shared.max_parameters {
            error!("Artic: too many parameters added to method: {}", request.method);
            request.parameters.truncate(shared.max_parameters);
        }
        let id = shared.new_id();
        let packet = request.encode(id);
        let (reply, answer) = mpsc::channel();
        shared.waiting.lock().as_mut()?.insert(id, Waiting { request: Arc::new(request), reply });

        let sent = {
            let _use = shared.control_use.lock();
            shared.write(&shared.control, &packet).inspect(|()| *shared.last_sent.lock() = Instant::now())
        };
        if let Err(e) = sent {
            if let Some(waiting) = shared.waiting.lock().as_mut() {
                waiting.remove(&id);
            }
            if !shared.stopped() {
                warn!("Artic: cannot send a request: {e}");
            }
            shared.fail("");
            return None;
        }
        answer.recv().ok().flatten()
    }

    /// Most bytes the server can take or give in one request, overhead included.
    pub fn max_request_size(&self) -> usize {
        self.shared.max_request_size
    }
    pub fn server_address(&self) -> Ipv4Addr {
        self.shared.server
    }
    pub fn report_event(&self, bits: u64) {
        if let Some(event) = &self.shared.callbacks.event {
            event(bits);
        }
    }
    /// Off while the console cannot answer for longer than a ping waits.
    pub fn set_ping(&self, on: bool) {
        self.shared.ping.store(on, SeqCst);
    }
    pub fn log_on_server(&self, level: ServerLog, message: &str) {
        self.send(Request::new("__log").i8(level as i8).buffer(message));
    }

    /// `NewUDPStream`: asks the server for the stream `name`. It is not started yet.
    pub fn open_udp_stream(self: &Arc<Self>, name: &str, buffer: usize, interval: Duration) -> Option<UdpStream> {
        let port = self.send(Request::new(&format!("#{name}")))?.value::<i32>(0)?;
        Some(self.udp_stream(port as u16, buffer, interval))
    }
    /// Latest packet of a stream the server sends (HID and circle pad pro state). `port` is the server's answer to a
    /// request for the stream, see [`Client::open_udp_stream`]. At most one packet per `interval` is read.
    pub fn udp_stream(self: &Arc<Self>, port: u16, buffer: usize, interval: Duration) -> UdpStream {
        let state = UdpState {
            client: self.shared.clone(),
            port,
            buffer,
            interval,
            run: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            latest: Mutex::default(),
        };
        UdpStream { state: Arc::new(state), thread: Mutex::new(None) }
    }

    /// Says goodbye to the server and closes the connection. Requests in flight return `None`, streams end.
    pub fn stop(&self) {
        if self.shared.stopped.swap(true, SeqCst) {
            return;
        }
        if let Err(e) = self.shared.ask("$STOP") {
            warn!("Artic: the server did not confirm the end: {e}");
        }
        self.shared.close();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
        for thread in self.threads.drain(..) {
            thread.thread().unpark();
            // A callback may drop the last client.
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

struct UdpState {
    client: Arc<Shared>,
    port: u16,
    buffer: usize,
    interval: Duration,
    run: AtomicBool,
    ready: AtomicBool,
    latest: Mutex<Vec<u8>>,
}

impl UdpState {
    fn running(&self) -> bool {
        self.run.load(SeqCst) && !self.client.stopped()
    }

    fn open(&self) -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.set_read_timeout(Some(UDP_POLL))?;
        // A small receive buffer, so that packets are dropped instead of queued.
        let options = socket2::SockRef::from(&socket);
        options.set_recv_buffer_size(self.buffer)?;
        match options.recv_buffer_size() {
            Ok(size) => info!("Artic: UDP buffer size {size}, asked for {}", self.buffer),
            Err(e) => warn!("Artic: cannot check the UDP buffer size: {e}"),
        }
        // Tells the server our address.
        socket.send_to(&[0], (self.client.server, self.port))?;
        Ok(socket)
    }

    fn receive(&self) {
        let socket = match self.open() {
            Ok(socket) => socket,
            Err(e) => return error!("Artic: cannot open a UDP stream: {e}"),
        };
        self.ready.store(self.running(), SeqCst);
        // Stays this long. The C++ shrinks it to the last packet and then cuts longer ones.
        let mut buffer = vec![0; self.buffer];
        while self.running() {
            let before = Instant::now();
            // Errors include the timeout, and on Windows a packet that is too long.
            if let Ok((size @ 1.., _)) = socket.recv_from(&mut buffer) {
                self.client.traffic(size);
                *self.latest.lock() = buffer[..size].to_vec();
            }
            thread::park_timeout(self.interval.saturating_sub(before.elapsed()).max(Duration::from_micros(50)));
        }
        self.ready.store(false, SeqCst);
    }
}

/// Ends its thread when dropped, and with the client.
pub struct UdpStream {
    state: Arc<UdpState>,
    thread: Mutex<Option<JoinHandle<()>>>,
}
impl UdpStream {
    /// The server was told where to send.
    pub fn is_ready(&self) -> bool {
        self.state.ready.load(SeqCst)
    }
    pub fn start(&self) {
        let mut thread = self.thread.lock();
        if thread.as_ref().is_some_and(|thread| !thread.is_finished()) {
            return;
        }
        self.state.run.store(true, SeqCst);
        let state = self.state.clone();
        *thread = Some(spawn("ArticUdp", move || state.receive()));
    }
    pub fn stop(&self) {
        // Locked first: a start in between would make this wait for a thread that goes on.
        let mut thread = self.thread.lock();
        self.state.run.store(false, SeqCst);
        if let Some(thread) = thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
    /// Empty before the first one.
    pub fn last_packet(&self) -> Vec<u8> {
        self.state.latest.lock().clone()
    }
}
impl Drop for UdpStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// What the server does that is not usual.
    #[derive(Clone, Copy, Default)]
    struct Quirks {
        version: Option<&'static str>,
        ports: Option<&'static str>,
        /// Answers to `$READY` before it is.
        busy: u32,
        no_ping: bool,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Call {
        id: u32,
        method: String,
        /// Type, second number, data.
        parameters: Vec<(u16, u16, Vec<u8>)>,
    }

    /// A console, written from the packet layouts of `artic_base_common.h`. It has two handlers that take turns.
    struct Server {
        address: String,
        control: JoinHandle<Vec<String>>,
        udp: UdpSocket,
        streams: mpsc::Receiver<SocketAddr>,
    }

    fn take<const N: usize>(mut socket: &TcpStream) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        socket.read_exact(&mut bytes).ok()?;
        Some(bytes)
    }
    fn packet(id: u32, outcome: u32, value: i32, size: i32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(id.to_le_bytes());
        out.extend(outcome.to_le_bytes());
        out.extend(value.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.resize(0x20, 0xEE); // The padding means nothing.
        out
    }

    impl Server {
        fn start(quirks: Quirks) -> Self {
            let control = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = control.local_addr().unwrap().to_string();
            let handlers = [0; 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
            let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
            let udp_port = udp.local_addr().unwrap().port();
            let (stream, streams) = mpsc::channel();
            let hello = udp.try_clone().unwrap();
            thread::spawn(move || {
                let mut byte = [9; 4];
                while let Ok((size, from)) = hello.recv_from(&mut byte) {
                    assert_eq!((size, byte[0]), (1, 0));
                    if stream.send(from).is_err() {
                        break;
                    }
                }
            });
            let ports = quirks.ports.map_or_else(
                || handlers.each_ref().map(|h| h.local_addr().unwrap().port().to_string()).join(","),
                str::to_string,
            );
            let control = thread::spawn(move || {
                Self::run_control(control.accept().unwrap().0, handlers, quirks, ports, udp_port)
            });
            Self { address, control, udp, streams }
        }

        /// Returns the methods in the order they came.
        fn run_control(
            socket: TcpStream,
            handlers: [TcpListener; 2],
            quirks: Quirks,
            ports: String,
            udp_port: u16,
        ) -> Vec<String> {
            let calls = handlers.map(|listener| {
                let (send, calls) = mpsc::channel::<Call>();
                thread::spawn(move || {
                    let socket = listener.accept().unwrap().0;
                    while let Ok(call) = calls.recv() {
                        if Self::answer(&socket, call, udp_port).is_none() {
                            return;
                        }
                    }
                    // The console keeps the socket open until the client goes.
                    let _ = take::<1>(&socket);
                });
                send
            });
            let mut seen = Vec::new();
            let mut busy = quirks.busy;
            while let Some(header) = take::<0x28>(&socket) {
                let [id] = words(&header);
                let name = header[4..0x24].split(|&b| b == 0).next().unwrap();
                let method = String::from_utf8(name.to_vec()).unwrap();
                let [count] = words(&header[0x24..]);
                let parameters = (0..count)
                    .map(|_| {
                        let p = take::<0x20>(&socket).unwrap();
                        let half = |at: usize| u16::from_le_bytes([p[at], p[at + 1]]);
                        (half(0), half(2), p[4..].to_vec())
                    })
                    .collect();
                seen.push(method.clone());
                let text = match &method[..] {
                    "$VERSION" => quirks.version.unwrap_or("2").to_string(),
                    "$MAXSIZE" => "262144".into(),
                    "$MAXPARAM" => "6".into(),
                    "$PORTS" => ports.clone(),
                    "$READY" if busy > 0 => {
                        busy -= 1;
                        "0".into()
                    }
                    "$READY" => "1".into(),
                    "$PING" if quirks.no_ping => continue,
                    "$PING" | "$STOP" => String::new(),
                    _ => {
                        let _ = calls[seen.len() % 2].send(Call { id, method, parameters });
                        continue;
                    }
                };
                let mut reply = id.to_le_bytes().to_vec();
                reply.extend(text.as_bytes());
                reply.resize(0x20, 0);
                (&socket).write_all(&reply).unwrap();
            }
            seen
        }

        fn input(mut socket: &TcpStream, id: u32, buffer: i32, size: i32) -> Option<Vec<u8>> {
            socket.write_all(&packet(id, 3, buffer, size)).ok()?;
            let echo = take::<0x20>(socket)?;
            let [_, outcome, value, same_size] = words(&echo);
            assert_eq!((value as i32, same_size as i32), (buffer, size));
            if outcome == 2 {
                return Some(b"refused".to_vec());
            }
            let mut data = vec![0; size as usize];
            socket.read_exact(&mut data).ok()?;
            Some(data)
        }

        fn answer(mut socket: &TcpStream, call: Call, udp_port: u16) -> Option<()> {
            let mut buffers: Vec<(u32, Vec<u8>)> = Vec::new();
            match &call.method[..] {
                // Every parameter as it was meant, last first.
                "Echo" => {
                    for (i, (kind, number, data)) in call.parameters.iter().enumerate().rev() {
                        let data = match kind {
                            0..=3 => {
                                assert_eq!(*number, 0);
                                data[..1 << kind].to_vec()
                            }
                            4 => data[..*number as usize].to_vec(),
                            5 => Self::input(socket, call.id, (*number).into(), words::<1>(data)[0] as i32)?,
                            _ => panic!("type {kind}"),
                        };
                        buffers.push((i as u32, data));
                    }
                }
                "Greedy" => {
                    for (buffer, size) in [(1, 100), (0, 99), (-1, 100)] {
                        buffers.push((buffers.len() as u32, Self::input(socket, call.id, buffer, size)?));
                    }
                }
                "Slow" => thread::sleep(Duration::from_millis(150)),
                "#Pad" => buffers.push((0, i32::from(udp_port).to_le_bytes().to_vec())),
                "__log" => assert_eq!(call.parameters[0].2[0], 2),
                "Missing" => return socket.write_all(&packet(call.id, 1, 0, 0)).ok(),
                "Broken" => return socket.write_all(&packet(call.id, 2, 9, 0)).ok(),
                "Stray" => {
                    // An answer nobody waits for, with data that must not be taken for a packet.
                    socket.write_all(&packet(call.id + 1000, 0, 0, 40)).ok()?;
                    socket.write_all(&[7; 40]).ok()?;
                }
                "Negative" => return socket.write_all(&packet(call.id, 0, 0, -1)).ok(),
                "HangUp" => return None,
                "Half" => {
                    socket.write_all(&packet(call.id, 0, 0, 100)).ok()?;
                    socket.write_all(&[1; 50]).ok()?;
                    return None;
                }
                "Never" => return Some(()),
                method => panic!("{method}"),
            }
            let mut data = Vec::new();
            for (id, buffer) in &buffers {
                data.extend(id.to_le_bytes());
                data.extend((buffer.len() as u32).to_le_bytes());
                data.extend(buffer);
            }
            socket.write_all(&packet(call.id, 0, -5, data.len() as i32)).ok()?;
            socket.write_all(&data).ok()
        }
    }

    /// Callbacks that note the errors and count the bytes.
    fn noted() -> (Callbacks, mpsc::Receiver<String>, Arc<AtomicU32>) {
        let (send, errors) = mpsc::channel();
        let traffic = Arc::new(AtomicU32::new(0));
        let count = traffic.clone();
        let callbacks = Callbacks {
            error: Some(Box::new(move |text| send.send(text.into()).unwrap())),
            traffic: Some(Box::new(move |bytes| {
                count.fetch_add(bytes, SeqCst);
            })),
            event: None,
        };
        (callbacks, errors, traffic)
    }
    const SOON: Duration = Duration::from_secs(30);

    #[test]
    fn request_bytes() {
        let bytes = Request::new("FS_Do")
            .i8(-2)
            .i16(0x1234)
            .buffer(vec![3; 0x1D])
            .buffer(vec![4; 0x1C])
            .i64(-3)
            .buffer(vec![5; 0x200])
            .encode(0x0102_0304);
        assert_eq!(bytes.len(), 0x28 + 6 * 0x20);
        assert_eq!(bytes[..10], *b"\x04\x03\x02\x01FS_Do\0");
        assert_eq!(bytes[0x24..0x28], [6, 0, 0, 0]);
        let parameter = |i: usize| &bytes[0x28 + i * 0x20..][..0x20];
        assert_eq!(parameter(0)[..6], [0, 0, 0, 0, 0xFE, 0]);
        assert_eq!(parameter(1)[..7], [1, 0, 0, 0, 0x34, 0x12, 0]);
        assert_eq!(parameter(2)[..9], [5, 0, 0, 0, 0x1D, 0, 0, 0, 0]);
        assert_eq!(parameter(3)[..5], [4, 0, 0x1C, 0, 4]);
        assert_eq!(parameter(3)[0x1F], 4);
        assert_eq!(parameter(4)[..13], [3, 0, 0, 0, 0xFD, 255, 255, 255, 255, 255, 255, 255, 0]);
        assert_eq!(parameter(5)[..9], [5, 0, 1, 0, 0, 2, 0, 0, 0]);

        let long = Request::new(&"x".repeat(50)).encode(0);
        assert_eq!((long.len(), &long[0x23..]), (0x28, &b"x\0\0\0\0"[..]));
    }

    #[test]
    fn response_buffers() {
        let mut data = vec![7, 0, 0, 0, 0, 0, 0, 0]; // empty, but not last
        data.extend([1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0x80, 0x3F]);
        data.extend([1, 0, 0, 0, 1, 0, 0, 0, 9]);
        let r = Response::parse(-1, &[&data[..], &[2, 0, 0, 0, 0, 0, 0, 0]].concat());
        assert_eq!(r.buffer(7), Some(&[][..]));
        assert_eq!(r.value::<f32>(1), Some(1.0)); // the first of an id
        assert_eq!((r.value::<u64>(1), r.value::<u8>(1)), (None, None));
        assert_eq!((r.result, r.buffer(2)), (-1, None)); // empty and last

        let r = Response::parse(0, &[&data[..], &[3, 0, 0, 0, 2, 0, 0, 0, 1]].concat());
        assert_eq!((r.buffer(3), r.buffers.len()), (None, 3)); // longer than the answer
        assert!(Response::parse(0, &[1; 8]).buffers.is_empty());
        assert!(Response::parse(0, &[0xFF; 20]).buffers.is_empty());
    }

    #[test]
    fn talks_to_a_server() {
        let server = Server::start(Quirks { busy: 3, ..Quirks::default() });
        let (callbacks, errors, traffic) = noted();
        let client = Client::connect(&server.address, callbacks).unwrap();
        assert_eq!((client.max_request_size(), client.server_address()), (262144, Ipv4Addr::LOCALHOST));

        let big: Vec<u8> = (0..300_000u32).map(|i| (i ^ (i >> 8)) as u8).collect();
        client.set_ping(false); // Its bytes would count, too.
        let before = traffic.load(SeqCst);
        let echo = Request::new("Echo").i32(-77).buffer(&big[..]).buffer("small").i64(1 << 40).buffer(&big[1..]).i8(3);
        // One parameter too many: dropped, the rest is sent.
        let r = client.send(echo.i8(4)).unwrap();
        assert_eq!((r.result, r.buffers.len()), (-5, 6));
        assert_eq!((r.value(0), r.value(3), r.value(5)), (Some(-77i32), Some(1i64 << 40), Some(3i8)));
        assert_eq!((r.buffer(1), r.buffer(2), r.buffer(4)), (Some(&big[..]), Some(&b"small"[..]), Some(&big[1..])));
        let sent = 0x28 + 6 * 0x20 + 2 * 0x20 + 599_999;
        let received = 3 * 0x20 + 6 * 8 + 4 + 300_000 + 5 + 8 + 299_999 + 1;
        assert_eq!(traffic.load(SeqCst) - before, sent + received);

        let r = client.send(Request::new("Greedy").buffer(vec![1; 100])).unwrap();
        assert!((0..3).all(|i| r.buffer(i) == Some(b"refused")));

        assert_eq!(client.send(Request::new("Missing")), None);
        assert_eq!(client.send(Request::new("Broken")), None);
        assert_eq!(client.send(Request::new("Stray")).unwrap().result, -5);
        client.log_on_server(ServerLog::Warning, "hello");

        // Answers come in another order than the requests, and each finds its own.
        thread::scope(|scope| {
            for i in 0..16i32 {
                let client = &client;
                scope.spawn(move || {
                    if i % 4 == 0 {
                        assert!(client.send(Request::new("Slow")).unwrap().buffers.is_empty());
                    }
                    let data = vec![i as u8; 1000 + i as usize];
                    let r = client.send(Request::new("Echo").i32(i).buffer(data.clone())).unwrap();
                    assert_eq!((r.value(0), r.buffer(1)), (Some(i), Some(&data[..])));
                });
            }
        });

        drop(client);
        let seen = server.control.join().unwrap();
        assert_eq!(seen[..4], ["$VERSION", "$MAXSIZE", "$MAXPARAM", "$PORTS"]);
        assert_eq!(seen.iter().filter(|m| *m == "$READY").count(), 4);
        assert_eq!(seen.last().unwrap(), "$STOP");
        assert!(errors.try_recv().is_err());
    }

    #[test]
    fn refuses_a_server() {
        for (quirks, text) in [
            (Quirks { version: Some("3"), ..Quirks::default() }, "Incompatible"),
            (Quirks { version: Some(""), ..Quirks::default() }, "Incompatible"),
            (Quirks { ports: Some(""), ..Quirks::default() }, ""),
            (Quirks { ports: Some("5544,70000"), ..Quirks::default() }, ""),
            (Quirks { busy: u32::MAX, ..Quirks::default() }, ""),
        ] {
            let server = Server::start(quirks);
            let (callbacks, errors, _) = noted();
            assert!(Client::connect(&server.address, callbacks).is_err());
            let told = errors.recv().unwrap();
            assert!(told.contains(text) && told.is_empty() == text.is_empty(), "{told}");
            assert!(errors.recv().is_err()); // once
        }
        // Nobody listens, and an address that is none.
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
        for address in [&free[..], "127.0.0.1:x"] {
            let (callbacks, errors, _) = noted();
            assert!(Client::connect(address, callbacks).is_err());
            assert_eq!(errors.iter().count(), 1);
        }
    }

    #[test]
    fn a_lost_server_ends_every_request() {
        for method in ["HangUp", "Half", "Negative"] {
            let server = Server::start(Quirks::default());
            let (callbacks, errors, _) = noted();
            let client = Client::connect(&server.address, callbacks).unwrap();
            thread::scope(|scope| {
                scope.spawn(|| assert_eq!(client.send(Request::new("Never")), None));
                thread::sleep(Duration::from_millis(50));
                assert_eq!(client.send(Request::new(method)), None);
            });
            assert_eq!(errors.recv_timeout(SOON).unwrap(), "", "{method}");
            assert_eq!(client.send(Request::new("Echo")), None);
            drop(client);
            assert!(errors.recv().is_err());
        }
    }

    #[test]
    fn stop_wakes_a_request_and_is_no_error() {
        let server = Server::start(Quirks::default());
        let (callbacks, errors, _) = noted();
        let client = Client::connect(&server.address, callbacks).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| assert_eq!(client.send(Request::new("Never")), None));
            thread::sleep(Duration::from_millis(50));
            client.stop();
            client.stop();
        });
        drop(client);
        assert!(errors.recv().is_err());
    }

    #[test]
    fn pings_when_idle() {
        let server = Server::start(Quirks::default());
        let (callbacks, errors, _) = noted();
        let client = Client::connect(&server.address, callbacks).unwrap();
        thread::sleep(PING_IDLE + 2 * PING_POLL + Duration::from_secs(1));
        drop(client);
        assert!(server.control.join().unwrap().contains(&"$PING".to_string()));
        assert!(errors.recv().is_err());

        let server = Server::start(Quirks { no_ping: true, ..Quirks::default() });
        let (callbacks, errors, _) = noted();
        let client = Client::connect(&server.address, callbacks).unwrap();
        client.set_ping(false);
        assert!(errors.recv_timeout(PING_IDLE + 2 * PING_POLL + CONTROL_TIMEOUT).is_err());
        client.set_ping(true);
        assert_eq!(errors.recv_timeout(SOON).unwrap(), "");
        assert_eq!(client.send(Request::new("Echo")), None);
    }

    #[test]
    fn udp_keeps_the_latest_packet() {
        let server = Server::start(Quirks::default());
        let (callbacks, _errors, _) = noted();
        let client = Client::connect(&server.address, callbacks).unwrap();
        let stream = client.open_udp_stream("Pad", 44, Duration::from_millis(2)).unwrap();
        assert!(!stream.is_ready() && stream.last_packet().is_empty());
        stream.start();
        stream.start();
        let to = server.streams.recv_timeout(SOON).unwrap();
        // A short packet must not make the next one short; an empty one is none.
        for packet in [vec![1; 44], vec![2; 8], vec![3; 44]] {
            let until = Instant::now() + SOON;
            while stream.last_packet() != packet {
                assert!(Instant::now() < until, "{packet:?}");
                server.udp.send_to(&packet, to).unwrap();
                thread::sleep(Duration::from_millis(5));
            }
        }
        server.udp.send_to(&[], to).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert_eq!(stream.last_packet(), [3; 44]);
        assert!(stream.is_ready());

        stream.stop();
        assert!(!stream.is_ready());
        stream.start();
        server.streams.recv_timeout(SOON).unwrap();
        client.stop();
        let until = Instant::now() + SOON;
        while stream.is_ready() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn events_reach_their_callback() {
        let server = Server::start(Quirks::default());
        let (send, events) = mpsc::channel();
        let event: Box<dyn Fn(u64) + Send + Sync> = Box::new(move |bits| send.send(bits).unwrap());
        let client =
            Client::connect(&server.address, Callbacks { event: Some(event), ..Callbacks::default() }).unwrap();
        client.report_event(1 << 32 | 2);
        assert_eq!(events.recv(), Ok(1 << 32 | 2));
    }
}

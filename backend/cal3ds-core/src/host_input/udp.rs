// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-host-input`: client of Cemuhook motion servers (`udp/`).
//!
//! A message is a header of 20 bytes and its data, all little endian: magic, version (`u16`), length of the data and
//! of the type (`u16`), CRC-32 of the message with this field zero, id of the sender, type.

use super::touch_pixel;
use cal3ds_common::host::{Event, StopThread, StopToken};
use cal3ds_common::math::ParamPackage;
use parking_lot::Mutex;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_ADDRESS: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 26760;

const CLIENT_ID: u32 = 24872;
const PROTOCOL_VERSION: u16 = 1001;
const CLIENT_MAGIC: &[u8; 4] = b"DSUC";
const SERVER_MAGIC: &[u8; 4] = b"DSUS";
const HEADER_SIZE: usize = 20;
const CRC_OFFSET: usize = 8;
const TYPE_SIZE: usize = 4;

const TYPE_VERSION: u32 = 0x0010_0000;
const TYPE_PORT_INFO: u32 = 0x0010_0001;
const TYPE_PAD_DATA: u32 = 0x0010_0002;

/// Servers stop sending about 5 seconds after the last request.
const REQUEST_INTERVAL: Duration = Duration::from_secs(3);

fn bytes<const N: usize>(data: &[u8], at: usize) -> [u8; N] {
    data[at..at + N].try_into().expect("N bytes")
}
fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes(data, at))
}
fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes(data, at))
}

/// Both requests have 8 bytes of data.
fn request(kind: u32, client_id: u32, data: [u8; 8]) -> [u8; HEADER_SIZE + 8] {
    let mut message = [0; HEADER_SIZE + 8];
    message[..4].copy_from_slice(CLIENT_MAGIC);
    message[4..6].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    message[6..8].copy_from_slice(&((data.len() + TYPE_SIZE) as u16).to_le_bytes());
    message[12..16].copy_from_slice(&client_id.to_le_bytes());
    message[16..20].copy_from_slice(&kind.to_le_bytes());
    message[HEADER_SIZE..].copy_from_slice(&data);
    let crc = crc32fast::hash(&message);
    message[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
    message
}
/// About the one pad we use, so one port.
fn port_info_request(pad: u8) -> [u8; HEADER_SIZE + 8] {
    request(TYPE_PORT_INFO, CLIENT_ID, [1, 0, 0, 0, pad, 0, 0, 0])
}
/// Found by its number (1), not by its address.
fn pad_data_request(pad: u8) -> [u8; HEADER_SIZE + 8] {
    request(TYPE_PAD_DATA, CLIENT_ID, [1, pad, 0, 0, 0, 0, 0, 0])
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PadData {
    /// A server draws a new id each time it starts.
    server: u32,
    counter: u32,
    /// The first of two fingers.
    touch: Option<[u16; 2]>,
    accel: [f32; 3],
    /// Pitch, yaw, roll.
    gyro: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Response {
    Version(u16),
    PortInfo { model: u8 },
    PadData(PadData),
}

/// `None` if it is no valid message of a server.
fn parse_response(message: &[u8]) -> Option<Response> {
    if message.len() < HEADER_SIZE {
        return None;
    }
    if &message[..4] != SERVER_MAGIC {
        log::error!("UDP Packet has an unexpected magic value");
        return None;
    }
    if u16_at(message, 4) != PROTOCOL_VERSION {
        log::error!("UDP Packet protocol mismatch");
        return None;
    }
    let kind = u32_at(message, 16);
    let data_size = match kind {
        TYPE_VERSION => 2,
        TYPE_PORT_INFO => 12,
        TYPE_PAD_DATA => 80,
        _ => {
            log::error!("UDP Packet is an unknown type");
            return None;
        }
    };
    // The protocol counts the type as data. What comes after the data is ignored.
    let length = usize::from(u16_at(message, 6));
    if length != data_size + TYPE_SIZE || message.len() < HEADER_SIZE + data_size {
        log::error!(
            "UDP Packet payload length doesn't match. Received: {} PayloadLength: {length} Expected: {}",
            message.len(),
            data_size + TYPE_SIZE
        );
        return None;
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&message[..CRC_OFFSET]);
    crc.update(&[0; 4]);
    crc.update(&message[CRC_OFFSET + 4..HEADER_SIZE + data_size]);
    if crc.finalize() != u32_at(message, CRC_OFFSET) {
        log::error!("UDP Packet CRC check failed. Offset: {CRC_OFFSET}");
        return None;
    }

    let data = &message[HEADER_SIZE..];
    Some(match kind {
        TYPE_VERSION => Response::Version(u16_at(data, 0)),
        TYPE_PORT_INFO => Response::PortInfo { model: data[2] },
        // 0 port info, 12 counter, 16 buttons, 20 sticks, 24 pressure of 12 buttons, 36 and 42 a finger each
        // (active, id, x, y), 48 time stamp, 56 acceleration, 68 rotation.
        _ => {
            let vector = |at: usize| [0, 4, 8].map(|i| f32::from_le_bytes(bytes(data, at + i)));
            Response::PadData(PadData {
                server: u32_at(message, 12),
                counter: u32_at(data, 12),
                touch: (data[36] != 0).then(|| [u16_at(data, 38), u16_at(data, 40)]),
                accel: vector(56),
                gyro: vector(68),
            })
        }
    })
}

/// Asks the server and hands on what the pad sends, until a stop request or until `on_data` returns `false`.
struct Client {
    socket: UdpSocket,
    server: SocketAddr,
    pad: u8,
    interval: Duration,
}

impl Client {
    fn new(server: SocketAddr, pad: u8) -> io::Result<Self> {
        let any = if server.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
        let socket = UdpSocket::bind(SocketAddr::new(any, 0))?;
        log::info!("Starting communication with UDP input server on {server}");
        Ok(Self { socket, server, pad, interval: REQUEST_INTERVAL })
    }

    fn run(&self, stop: &StopToken, mut on_data: impl FnMut(PadData) -> bool) {
        // How long a stop request may have to wait.
        const POLL: Duration = Duration::from_millis(100);
        // More than the longest message: Windows gives an error for one that does not fit.
        let mut buffer = [0; 1024];
        let mut next_request = Instant::now() + self.interval;
        while !stop.is_stopped() {
            let left = next_request.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // The server may start later, so an error is not the end.
                let _ = self.socket.send_to(&port_info_request(self.pad), self.server);
                let _ = self.socket.send_to(&pad_data_request(self.pad), self.server);
                next_request += self.interval;
                continue;
            }
            let _ = self.socket.set_read_timeout(Some(left.min(POLL)));
            match self.socket.recv_from(&mut buffer) {
                Ok((size, _)) => match parse_response(&buffer[..size]) {
                    Some(Response::Version(version)) => log::trace!("Version packet received: {version}"),
                    Some(Response::PortInfo { model }) => log::trace!("PortInfo packet received: {model}"),
                    Some(Response::PadData(data)) if !on_data(data) => return,
                    Some(Response::PadData(_)) | None => {}
                },
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                // Windows reports here that nobody listens at the server's port.
                Err(_) => drop(stop.sleep(Duration::from_millis(10))),
            }
        }
    }

    fn spawn(self, on_data: impl FnMut(PadData) -> bool + Send + 'static) -> StopThread {
        StopThread::spawn("UdpInput", move |stop| self.run(&stop, on_data))
    }
}

/// The part of the touch pad that becomes the bottom screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchCalibration {
    pub min: [u16; 2],
    pub max: [u16; 2],
}

/// Fits the DualShock 4, but probably no other pad.
impl Default for TouchCalibration {
    fn default() -> Self {
        Self { min: [100, 50], max: [1800, 850] }
    }
}

impl TouchCalibration {
    /// `min_x`, `min_y`, `max_x`, `max_y`
    pub fn from_params(params: &ParamPackage) -> Self {
        let default = Self::default();
        let get = |key, default| params.get_int(key).map_or(default, |value| value as u16);
        Self {
            min: [get("min_x", default.min[0]), get("min_y", default.min[1])],
            max: [get("max_x", default.max[0]), get("max_y", default.max[1])],
        }
    }
    /// 0.0 to 1.0 on each axis.
    fn apply(&self, position: [u16; 2]) -> [f32; 2] {
        [0, 1].map(|i| {
            let (min, max) = (self.min[i], self.max[i]);
            // Not `clamp`, which panics if the settings have them the wrong way round.
            let value = i32::from(position[i].min(max).max(min));
            (value - i32::from(min)) as f32 / (i32::from(max) - i32::from(min)) as f32
        })
    }
}

/// Acceleration, rotation rate, touch.
pub type PadState = ([f32; 3], [f32; 3], Option<[u16; 2]>);

#[derive(Default)]
struct Status {
    last: Option<PadData>,
    calibration: TouchCalibration,
}

impl Status {
    fn receive(&mut self, data: PadData) {
        // The C++ drops everything from a server that was started again, until its counter gets past the old one.
        let sequence = self.last.filter(|last| last.server == data.server).map_or(0, |last| last.counter);
        if data.counter <= sequence {
            log::warn!(
                "PadData packet dropped because its stale info. Current count: {sequence} Packet count: {}",
                data.counter
            );
            return;
        }
        self.last = Some(data);
    }
    fn state(&self) -> Option<PadState> {
        let data = self.last?;
        // The axes of the protocol and of the console differ: x and z of the acceleration, pitch and yaw are
        // inverted. https://github.com/citra-emu/citra/pull/4049 has more on this.
        let [x, y, z] = data.accel;
        let [pitch, yaw, roll] = data.gyro;
        let touch = data.touch.map(|position| touch_pixel(self.calibration.apply(position)));
        Some(([-x, y, -z], [-pitch, -yaw, roll], touch))
    }
}

/// Cemuhook client.
pub struct UdpMotion {
    status: Arc<Mutex<Status>>,
    _thread: StopThread,
}

impl UdpMotion {
    pub fn connect(server: SocketAddr, pad: u8) -> io::Result<Self> {
        Ok(Self::start(Client::new(server, pad)?))
    }
    fn start(client: Client) -> Self {
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        let thread = client.spawn(move |data| {
            shared.lock().receive(data);
            true
        });
        Self { status, _thread: thread }
    }
    pub fn set_calibration(&self, calibration: TouchCalibration) {
        self.status.lock().calibration = calibration;
    }
    /// Acceleration, rotation rate, touch. `None` until the server has sent something.
    pub fn state(&self) -> Option<PadState> {
        self.status.lock().state()
    }
}

/// Whether the server sends data of the pad within 8 seconds. Blocks that long.
pub fn test_connection(server: SocketAddr, pad: u8) -> bool {
    Client::new(server, pad).is_ok_and(|client| test_client(client, Duration::from_secs(8)))
}
fn test_client(client: Client, time: Duration) -> bool {
    let success = Arc::new(Event::new());
    let event = success.clone();
    let _thread = client.spawn(move |_| {
        event.set();
        false
    });
    success.wait_for(time)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationStatus {
    /// Data arrives. The user should touch the top left corner now.
    Ready,
    /// The top left corner is known. The finger should go to the bottom right one.
    Stage1Completed,
    Completed(TouchCalibration),
}

struct Calibration {
    ready: bool,
    min: Option<[u16; 2]>,
}

impl Calibration {
    fn receive(&mut self, data: PadData, on_status: &mut impl FnMut(CalibrationStatus)) -> bool {
        const THRESHOLD: i32 = 100;
        if !std::mem::replace(&mut self.ready, true) {
            on_status(CalibrationStatus::Ready);
        }
        let Some(touch) = data.touch else { return true };
        if self.min.is_none() {
            on_status(CalibrationStatus::Stage1Completed);
        }
        let old = self.min.unwrap_or(touch);
        let min = [old[0].min(touch[0]), old[1].min(touch[1])];
        self.min = Some(min);
        if (0..2).all(|i| i32::from(touch[i]) - i32::from(min[i]) > THRESHOLD) {
            on_status(CalibrationStatus::Completed(TouchCalibration { min, max: touch }));
            return false;
        }
        true
    }
}

/// Lets the user show the corners of a touch pad. Stops when it is dropped, which `on_status` must not do itself.
pub struct CalibrationJob {
    _thread: StopThread,
}

impl CalibrationJob {
    pub fn start(
        server: SocketAddr,
        pad: u8,
        on_status: impl FnMut(CalibrationStatus) + Send + 'static,
    ) -> io::Result<Self> {
        Ok(Self::run(Client::new(server, pad)?, on_status))
    }
    fn run(client: Client, mut on_status: impl FnMut(CalibrationStatus) + Send + 'static) -> Self {
        let mut calibration = Calibration { ready: false, min: None };
        Self { _thread: client.spawn(move |data| calibration.receive(data, &mut on_status)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn response(kind: u32, server: u32, data: &[u8]) -> Vec<u8> {
        let mut message = Vec::from(SERVER_MAGIC);
        message.extend(PROTOCOL_VERSION.to_le_bytes());
        message.extend((data.len() as u16 + 4).to_le_bytes());
        message.extend([0; 4]);
        message.extend(server.to_le_bytes());
        message.extend(kind.to_le_bytes());
        message.extend(data);
        let crc = crc32fast::hash(&message);
        message[8..12].copy_from_slice(&crc.to_le_bytes());
        message
    }
    fn pad_message(pad: PadData) -> Vec<u8> {
        let mut data = [0xA5; 80]; // What is not read must not matter.
        data[12..16].copy_from_slice(&pad.counter.to_le_bytes());
        data[36] = pad.touch.is_some().into();
        for (i, value) in pad.touch.unwrap_or_default().into_iter().enumerate() {
            data[38 + i * 2..40 + i * 2].copy_from_slice(&value.to_le_bytes());
        }
        for (i, value) in pad.accel.into_iter().chain(pad.gyro).enumerate() {
            data[56 + i * 4..60 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        response(TYPE_PAD_DATA, pad.server, &data)
    }
    const PAD: PadData =
        PadData { server: 7, counter: 1, touch: Some([950, 450]), accel: [0.25, -1.0, 0.5], gyro: [1.0, 2.0, 3.0] };
    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    /// Made with `struct` and `zlib` of Python.
    #[test]
    fn requests() {
        assert_eq!(port_info_request(2).to_vec(), hex("44535543e9030c004c93879928610000010010000100000002000000"));
        assert_eq!(pad_data_request(3).to_vec(), hex("44535543e9030c00aa93f87528610000020010000103000000000000"));
    }

    #[test]
    fn responses() {
        // Also from Python: version 1001 from server 0x12345678.
        assert_eq!(parse_response(&hex("44535553e90306005231611b7856341200001000e903")), Some(Response::Version(1001)));
        let info = response(TYPE_PORT_INFO, 1, &[0, 2, 9, 1, 0, 0, 0, 0, 0, 0, 5, 1]);
        assert_eq!(parse_response(&info), Some(Response::PortInfo { model: 9 }));
        let good = pad_message(PAD);
        assert_eq!(good.len(), 100);
        assert_eq!(parse_response(&good), Some(Response::PadData(PAD)));
        // More than the data is allowed, less is not.
        assert!(parse_response(&[good.as_slice(), &[1, 2, 3]].concat()).is_some());
        assert_eq!(parse_response(&good[..99]), None);
        assert_eq!(parse_response(&good[..19]), None);
        for flip in 0..good.len() {
            let mut bad = good.clone();
            bad[flip] ^= 0x10;
            assert_eq!(parse_response(&bad), None, "byte {flip}");
        }
    }

    #[test]
    fn axes_and_touch() {
        let mut status = Status::default();
        assert_eq!(status.state(), None);
        status.receive(PAD);
        assert_eq!(status.state(), Some(([-0.25, -1.0, -0.5], [-1.0, -2.0, 3.0], Some([160, 120]))));
        let mut touch = |position| {
            status.last.as_mut().unwrap().touch = position;
            status.state().unwrap().2
        };
        assert_eq!(touch(Some([0, 0])), Some([0, 0]));
        assert_eq!(touch(Some([1920, 942])), Some([320, 240]));
        assert_eq!(touch(None), None);
        // Settings that make no sense must not panic.
        status.calibration = TouchCalibration { min: [500, 5], max: [100, 5] };
        status.last.as_mut().unwrap().touch = Some([200, 5]);
        assert!(status.state().is_some());
    }

    #[test]
    fn stale_data_is_dropped_but_not_that_of_a_new_server() {
        let mut status = Status::default();
        let count = |status: &Status| status.last.map(|last| last.counter);
        status.receive(PadData { counter: 0, ..PAD });
        assert_eq!(count(&status), None);
        status.receive(PadData { counter: 500, ..PAD });
        status.receive(PadData { counter: 499, ..PAD });
        status.receive(PadData { counter: 500, accel: [9.0; 3], ..PAD });
        assert_eq!((count(&status), status.last.unwrap().accel), (Some(500), PAD.accel));
        status.receive(PadData { counter: 1, server: 8, ..PAD });
        assert_eq!(count(&status), Some(1));
    }

    #[test]
    fn calibration_params() {
        let calibration = TouchCalibration::from_params(&ParamPackage::parse("engine:cemuhookudp,min_x:7,max_y:900"));
        assert_eq!(calibration, TouchCalibration { min: [7, 50], max: [1800, 900] });
    }

    #[test]
    fn calibration_steps() {
        let mut seen = Vec::new();
        let mut calibration = Calibration { ready: false, min: None };
        let mut goes_on = |touch| calibration.receive(PadData { touch, ..PAD }, &mut |status| seen.push(status));
        assert!(goes_on(None));
        assert!(goes_on(None));
        assert!(goes_on(Some([120, 90])));
        assert!(goes_on(Some([110, 95])));
        assert!(goes_on(Some([211, 190]))); // Exactly 100 is not enough.
        assert!(!goes_on(Some([211, 191])));
        let result = TouchCalibration { min: [110, 90], max: [211, 191] };
        use CalibrationStatus::*;
        assert_eq!(seen, [Ready, Stage1Completed, Completed(result)]);
    }

    /// A server on this computer that answers each request for data with one message.
    fn server(count: u32) -> (Client, std::thread::JoinHandle<()>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut client = Client::new(socket.local_addr().unwrap(), 3).unwrap();
        client.interval = Duration::from_millis(20);
        let thread = std::thread::spawn(move || {
            let mut buffer = [0; 100];
            for counter in 1..=count {
                let (size, _) = socket.recv_from(&mut buffer).unwrap();
                assert_eq!(buffer[..size], port_info_request(3));
                let (size, from) = socket.recv_from(&mut buffer).unwrap();
                assert_eq!(buffer[..size], pad_data_request(3));
                socket.send_to(b"noise", from).unwrap();
                let touch = Some([counter as u16 * 200, counter as u16 * 200]);
                socket.send_to(&pad_message(PadData { counter, touch, ..PAD }), from).unwrap();
            }
        });
        (client, thread)
    }

    #[test]
    fn talks_to_a_server() {
        let (client, thread) = server(2);
        let motion = UdpMotion::start(client);
        thread.join().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while motion.status.lock().last.is_none_or(|last| last.counter != 2) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(motion.state().unwrap().0, [-0.25, -1.0, -0.5]);
    }

    #[test]
    fn jobs() {
        let (client, thread) = server(1);
        assert!(test_client(client, Duration::from_secs(10)));
        thread.join().unwrap();

        // Nobody answers here, and the port of the closed socket gives errors on Windows.
        let closed = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let mut client = Client::new(closed, 0).unwrap();
        client.interval = Duration::from_millis(20);
        assert!(!test_client(client, Duration::from_millis(150)));

        let (client, thread) = server(2);
        let (send, receive) = mpsc::channel();
        let _job = CalibrationJob::run(client, move |status| send.send(status).unwrap());
        thread.join().unwrap();
        let result = TouchCalibration { min: [200, 200], max: [400, 400] };
        use CalibrationStatus::*;
        assert_eq!(receive.iter().collect::<Vec<_>>(), [Ready, Stage1Completed, Completed(result)]);
    }
}

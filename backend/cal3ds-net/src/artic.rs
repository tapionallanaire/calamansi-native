// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-artic-client`: Artic Base client.
//!
//! Protocol of `artic_base_common.h`: a control socket and a pool of handler sockets that the server
//! assigns. Requests block, so services call them from `Request::run_async`.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 5543;

/// Told about errors and traffic. `cal3ds-core` puts them in the statistics.
#[derive(Default)]
pub struct Callbacks {
    pub error: Option<Box<dyn Fn(&str) + Send + Sync>>,
    pub traffic: Option<Box<dyn Fn(u32) + Send + Sync>>,
    /// Bits of `PerfArticEventBits`; the top bit says on or off.
    pub event: Option<Box<dyn Fn(u64) + Send + Sync>>,
}

pub struct Client {
    _private: (),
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

impl Client {
    /// Connects and checks the version. `address` may hold a port.
    pub fn connect(address: &str, callbacks: Callbacks) -> std::io::Result<Arc<Self>> {
        todo!("applets-misc-artic-client")
    }
    /// `None` after a communication error, which `Callbacks::error` was told about.
    pub fn send(&self, request: Request) -> Option<Response> {
        todo!("applets-misc-artic-client")
    }
    pub fn max_request_size(&self) -> usize {
        todo!("applets-misc-artic-client")
    }
    pub fn server_address(&self) -> Ipv4Addr {
        todo!("applets-misc-artic-client")
    }
    pub fn report_event(&self, bits: u64) {
        todo!("applets-misc-artic-client")
    }
    pub fn set_ping(&self, on: bool) {
        todo!("applets-misc-artic-client")
    }
    pub fn log_on_server(&self, level: ServerLog, message: &str) {
        todo!("applets-misc-artic-client")
    }
    /// Latest packet of a stream the server sends (HID and circle pad pro state).
    pub fn udp_stream(self: &Arc<Self>, port: u16, buffer: usize, interval: Duration) -> UdpStream {
        todo!("applets-misc-artic-client")
    }
    pub fn stop(&self) {
        todo!("applets-misc-artic-client")
    }
}

/// Ends its thread when dropped.
pub struct UdpStream {
    _private: (),
}
impl UdpStream {
    pub fn is_ready(&self) -> bool {
        todo!("applets-misc-artic-client")
    }
    pub fn start(&self) {
        todo!("applets-misc-artic-client")
    }
    pub fn last_packet(&self) -> Vec<u8> {
        todo!("applets-misc-artic-client")
    }
}

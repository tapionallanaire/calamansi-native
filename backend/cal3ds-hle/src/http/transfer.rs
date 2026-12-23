// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-http`: one request on a thread of its own, and what the emulation thread sees of it.
//!
//! HTTP/1.1 is written here, on `rustls` for HTTPS: servers of the console look at the order of the headers, which no
//! client library leaves to its user. Each request has a connection of its own.

use super::rules::List;
use cal3ds_common::math::SplitUrl;
use parking_lot::{Condvar, Mutex};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ClientConnection, ResolvesClientCert};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, DigitallySignedStruct, InconsistentKeys, SignatureScheme, StreamOwned};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::Duration;

/// Bytes of a body that wait for the program. If it asks for more at once, there may be more.
pub const MAX_BUFFERED: usize = 16 << 20;
/// Of one line of a response.
const MAX_LINE: u64 = 8192;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
/// For each read and write.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Status of a response that did not come.
const NO_STATUS: i32 = -1;

/// `RequestState` of the C++, as the program sees it.
pub mod state {
    pub const NOT_STARTED: u8 = 1;
    /// `ConnectingToServer` is 5, but nobody sets it.
    pub const SENDING_REQUEST: u8 = 6;
    pub const RECEIVING_RESPONSE: u8 = 7;
    /// Also when all of it is here, until the program has taken it.
    pub const RECEIVING_BODY: u8 = 8;
    /// `Received` is 9, and nobody sets it either.
    pub const COMPLETED: u8 = 10;
}

pub type Header = (Vec<u8>, Vec<u8>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub version: Vec<u8>,
    pub status: i32,
    pub reason: Vec<u8>,
    /// In the order in which they came. The C++ sorts them, for its library does not keep the order.
    pub headers: Vec<Header>,
}
impl Default for Response {
    fn default() -> Self {
        Self { version: Vec::new(), status: NO_STATUS, reason: Vec::new(), headers: Vec::new() }
    }
}
impl Response {
    /// The first of this name, in any case.
    pub fn header(&self, name: &[u8]) -> Option<&[u8]> {
        self.headers.iter().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| &value[..])
    }
    /// The start of the response as text.
    pub fn head(&self) -> Vec<u8> {
        let status = format!(" {} ", self.status);
        let mut head = [&self.version[..], status.as_bytes(), &self.reason, b"\r\n"].concat();
        for (name, value) in &self.headers {
            head.extend([&name[..], b": ", value, b"\r\n"].concat());
        }
        head.extend(b"\r\n");
        head
    }
}

/// A certificate with its private key, both in DER.
#[derive(Default)]
pub struct Certificate {
    pub certificate: Vec<u8>,
    pub key: Vec<u8>,
}
pub enum Body {
    /// Its length is known, but not every method says it.
    Whole {
        data: Vec<u8>,
        says_length: bool,
    },
    Chunks(Vec<Vec<u8>>),
}
/// Everything that the thread of a request needs.
pub struct Job {
    pub method: &'static str,
    pub url: SplitUrl,
    /// Applied to the host.
    pub rules: List,
    /// Those of the program and `Content-Type`.
    pub headers: Vec<Header>,
    pub body: Body,
    pub certificate: Option<Arc<Certificate>>,
}

#[derive(Default)]
struct Shared {
    started: bool,
    headers_received: bool,
    finished: bool,
    cancelled: bool,
    /// Bytes that a `ReceiveData` waits for.
    wanted: usize,
    body: VecDeque<u8>,
    response: Response,
}
/// A request from outside. The emulation thread and the workers that wait for it share it with its thread.
pub struct Transfer {
    state: AtomicU8,
    /// Bytes of the body that the program has.
    pub copied: AtomicU32,
    shared: Mutex<Shared>,
    changed: Condvar,
}
impl Default for Transfer {
    fn default() -> Self {
        let (state, copied) = (AtomicU8::new(state::NOT_STARTED), AtomicU32::new(0));
        Self { state, copied, shared: Mutex::default(), changed: Condvar::new() }
    }
}

impl Transfer {
    pub fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }
    pub fn set_state(&self, state: u8) {
        self.state.store(state, Ordering::Release);
    }
    /// Once, from [`state::NOT_STARTED`]. Without a job, which is for a URL without a host, the request fails.
    pub fn start(self: &Arc<Self>, job: Option<Job>) {
        self.set_state(state::SENDING_REQUEST);
        self.shared.lock().started = true;
        let Some(job) = job else { return self.finish(false, Response::default()) };
        let transfer = self.clone();
        let work = move || {
            let mut response = Response::default();
            // A panic would leave the program waiting for ever. The hook has reported it.
            let result = catch_unwind(AssertUnwindSafe(|| job.run(&transfer, &mut response)));
            if let Ok(Err(error)) = &result {
                log::error!("Request failed: {error}");
            }
            transfer.finish(matches!(result, Ok(Ok(()))), response);
        };
        let thread = std::thread::Builder::new().name("HTTP request".into()).stack_size(super::pattern::STACK);
        if let Err(error) = thread.spawn(work) {
            log::error!("A request has no thread: {error}");
            self.finish(false, Response::default());
        }
    }
    fn finish(&self, complete: bool, response: Response) {
        self.set_state(if complete { state::RECEIVING_BODY } else { state::COMPLETED });
        let mut shared = self.shared.lock();
        shared.response = response;
        (shared.headers_received, shared.finished) = (true, true);
        drop(shared);
        self.changed.notify_all();
    }
    /// Ends every wait. The thread goes on until it notices.
    pub fn cancel(&self) {
        let mut shared = self.shared.lock();
        shared.cancelled = true;
        // Nothing comes into it any more.
        shared.body = VecDeque::new();
        drop(shared);
        self.changed.notify_all();
    }
    /// Until the thread is gone, if there ever was one.
    pub fn wait_for_end(&self) {
        self.changed.wait_while(&mut self.shared.lock(), |shared| shared.started && !shared.finished);
    }
    fn on_headers(&self, response: &Response) {
        let mut shared = self.shared.lock();
        shared.response = response.clone();
        shared.headers_received = true;
        drop(shared);
        self.changed.notify_all();
        self.set_state(state::RECEIVING_BODY);
    }
    /// Waits while the buffer is full.
    fn on_body(&self, data: &[u8]) -> io::Result<()> {
        let mut shared = self.shared.lock();
        self.changed.wait_while(&mut shared, |shared| {
            !shared.cancelled && shared.body.len() >= MAX_BUFFERED.max(shared.wanted + 1)
        });
        if shared.cancelled {
            return Err(io::Error::other("cancelled"));
        }
        shared.body.extend(data);
        drop(shared);
        // Always, for a `ReceiveData` of 0 bytes waits as well. It costs next to nothing if nobody does.
        self.changed.notify_all();
        Ok(())
    }

    /// Waits for `ready`. `false` if the time was over first.
    fn wait(
        &self,
        shared: &mut parking_lot::MutexGuard<'_, Shared>,
        timeout: Option<Duration>,
        ready: impl Fn(&Shared) -> bool,
    ) -> bool {
        match timeout {
            Some(timeout) => {
                self.changed.wait_while_for(shared, |shared| !ready(shared), timeout);
            }
            None => self.changed.wait_while(shared, |shared| !ready(shared)),
        }
        // Not whether the time is over: it may have become ready in the same moment.
        ready(shared)
    }
    /// The response, or what there is of it if the request failed or was cancelled. `None` if the time is over.
    pub fn wait_for_response(&self, timeout: Option<Duration>) -> Option<Response> {
        let mut shared = self.shared.lock();
        let is_there = self.wait(&mut shared, timeout, |shared| shared.headers_received || shared.cancelled);
        is_there.then(|| shared.response.clone())
    }
    /// 0 before it is known.
    pub fn content_length(&self) -> u32 {
        let shared = self.shared.lock();
        shared
            .response
            .header(b"Content-Length")
            .map_or(0, |value| leading_number(value, 10).try_into().unwrap_or(u32::MAX))
    }
    /// Up to `size` bytes, and whether those were the last ones. `None` if the time is over.
    ///
    /// Whether they are the last is only known when there is one more or the body has ended, so it waits for that.
    pub fn receive(&self, size: usize, timeout: Option<Duration>) -> Option<(Vec<u8>, bool)> {
        let mut shared = self.shared.lock();
        shared.wanted = size;
        self.changed.notify_all();
        let is_there =
            self.wait(&mut shared, timeout, |shared| shared.cancelled || shared.finished || shared.body.len() > size);
        shared.wanted = 0;
        let result = is_there.then(|| {
            let len = size.min(shared.body.len());
            let data = shared.body.drain(..len).collect();
            let is_last = shared.cancelled || (shared.finished && shared.body.is_empty());
            if is_last {
                shared.body = VecDeque::new();
            }
            (data, is_last)
        });
        drop(shared);
        self.changed.notify_all();
        result
    }
}

/// As `strtoull`, without a sign. 0 if there is none, the largest one if it is too large.
fn leading_number(text: &[u8], radix: u32) -> u64 {
    let digits = text.trim_ascii_start().iter().map_while(|byte| char::from(*byte).to_digit(radix));
    digits.fold(0u64, |value, digit| value.saturating_mul(radix.into()).saturating_add(digit.into()))
}

trait Connection: Read + Write {}
impl<T: Read + Write> Connection for T {}

impl Job {
    fn run(mut self, transfer: &Transfer, response: &mut Response) -> io::Result<()> {
        self.url.host = self.rules.apply(std::mem::take(&mut self.url.host));
        // A server may close the connection for a reason that is over now. Only one with TLS is asked again, as in the C++.
        if self.exchange(transfer, response)? || (self.url.https && self.exchange(transfer, response)?) {
            Ok(())
        } else {
            Err(io::Error::new(ErrorKind::ConnectionReset, "the server has closed the connection"))
        }
    }
    /// `false` if the server ends the connection in order, but without a word.
    fn exchange(&self, transfer: &Transfer, response: &mut Response) -> io::Result<bool> {
        let mut stream = self.connect()?;
        stream.write_all(&self.head())?;
        match &self.body {
            Body::Whole { data, .. } if data.is_empty() => {}
            Body::Whole { data, .. } => {
                stream.write_all(data)?;
                transfer.set_state(state::RECEIVING_RESPONSE);
            }
            Body::Chunks(chunks) => {
                for chunk in chunks.iter().filter(|chunk| !chunk.is_empty()) {
                    write!(stream, "{:x}\r\n", chunk.len())?;
                    stream.write_all(chunk)?;
                    stream.write_all(b"\r\n")?;
                }
                stream.write_all(b"0\r\n\r\n")?;
                transfer.set_state(state::RECEIVING_RESPONSE);
            }
        }
        stream.flush()?;

        let mut stream = BufReader::with_capacity(16 << 10, stream);
        if fill(&mut stream)?.is_empty() {
            return Ok(false);
        }
        read_status(&mut stream, response)?;
        while let Some(header) = read_header(&mut stream)? {
            response.headers.extend(header);
        }
        if response.status == 204 || self.method == "HEAD" {
            return Ok(true);
        }
        transfer.on_headers(response);
        if response.header(b"Transfer-Encoding").is_some_and(|value| value.eq_ignore_ascii_case(b"chunked")) {
            read_chunks(&mut stream, transfer, response)?;
        } else if let Some(len) = response.header(b"Content-Length") {
            read_body(&mut stream, transfer, leading_number(len, 10))?;
        } else {
            loop {
                let data = fill(&mut stream)?;
                if data.is_empty() {
                    break;
                }
                transfer.on_body(data)?;
                let len = data.len();
                stream.consume(len);
            }
        }
        Ok(true)
    }

    /// The servers look at this order: `Host`, the headers of the program, `Content-Type`, which is behind them already,
    /// `Content-Length`, `Transfer-Encoding`. The names are compared with their case.
    fn head(&self) -> Vec<u8> {
        let SplitUrl { https, host, port, path } = &self.url;
        let mut head = format!("{} ", self.method).into_bytes();
        for byte in path.chars().map(|char| char as u8) {
            match byte {
                b' ' | b'+' | b'\r' | b'\n' | b'\'' | b',' | b';' | 0x80.. => {
                    head.extend(format!("%{byte:02X}").bytes())
                }
                byte => head.push(byte),
            }
        }
        head.extend(b" HTTP/1.1\r\n");
        let mut put = |name: &[u8], value: &[u8]| head.extend([name, b": ", value, b"\r\n"].concat());

        let own_host = self.headers.iter().position(|(name, _)| name == b"Host");
        match own_host {
            Some(at) => put(b"Host", &self.headers[at].1),
            None => {
                let mut value: Vec<u8> = host.chars().map(|char| char as u8).collect();
                if *port != if *https { 443 } else { 80 } {
                    value.extend(format!(":{port}").bytes());
                }
                put(b"Host", &value);
            }
        }
        for (_, (name, value)) in self.headers.iter().enumerate().filter(|(at, _)| Some(*at) != own_host) {
            put(name, value);
        }
        match &self.body {
            Body::Whole { data, says_length: true }
                if !self.headers.iter().any(|(name, _)| name == b"Content-Length") =>
            {
                put(b"Content-Length", data.len().to_string().as_bytes());
            }
            Body::Whole { .. } => {}
            Body::Chunks(_) => put(b"Transfer-Encoding", b"chunked"),
        }
        head.extend(b"\r\n");
        head
    }

    fn connect(&self) -> io::Result<Box<dyn Connection>> {
        let host = &self.url.host;
        let mut result = Err(io::Error::new(ErrorKind::NotFound, "the host has no address"));
        for address in (host.as_str(), self.url.port).to_socket_addrs()? {
            result = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT);
            if result.is_ok() {
                break;
            }
        }
        let mut socket = result?;
        // Head and body are two writes, and the second one is not to wait for the answer to the first.
        socket.set_nodelay(true)?;
        let set_timeout = |socket: &TcpStream, timeout| {
            socket.set_read_timeout(Some(timeout)).and_then(|()| socket.set_write_timeout(Some(timeout)))
        };
        if !self.url.https {
            set_timeout(&socket, TIMEOUT)?;
            return Ok(Box::new(socket));
        }
        let name = ServerName::try_from(host.clone()).map_err(io::Error::other)?;
        let config = tls_config(self.certificate.as_deref())?;
        let mut connection = ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
        set_timeout(&socket, CONNECT_TIMEOUT)?;
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        set_timeout(&socket, TIMEOUT)?;
        Ok(Box::new(Tls { stream: StreamOwned::new(connection, socket), has_answered: false }))
    }
}

/// What is there, or else what comes next. Empty at the end.
fn fill(stream: &mut impl BufRead) -> io::Result<&[u8]> {
    loop {
        match stream.fill_buf() {
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    // Again, for a borrow that is returned from the loop would last for all of it. What was read is in the buffer.
    stream.fill_buf()
}
fn invalid(what: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, format!("the response has {what}"))
}
/// With its line end, which is `\r\n` or `\n`.
fn read_line(stream: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    stream.take(MAX_LINE).read_until(b'\n', &mut line)?;
    if line.ends_with(b"\n") { Ok(line) } else { Err(invalid("a line that is too long or does not end")) }
}
fn read_status(stream: &mut impl BufRead, response: &mut Response) -> io::Result<()> {
    loop {
        let line = read_line(stream)?;
        let parts = line.strip_suffix(b"\r\n").and_then(|line| {
            let (version, rest) = line.split_at_checked(8)?;
            let (status, rest) = rest.strip_prefix(b" ")?.split_at_checked(3)?;
            let is_known = matches!(version, b"HTTP/1.0" | b"HTTP/1.1") && status.iter().all(u8::is_ascii_digit);
            let reason = if rest.is_empty() { rest } else { rest.strip_prefix(b" ")? };
            is_known.then(|| (version.to_vec(), leading_number(status, 10) as i32, reason.to_vec()))
        });
        (response.version, response.status, response.reason) = parts.ok_or_else(|| invalid("no status"))?;
        if response.status != 100 {
            return Ok(());
        }
        // `100 Continue` has an empty line and then the response.
        read_line(stream)?;
    }
}
/// `None` at the empty line, `Some(None)` for a line that is no header or has no value.
fn read_header(stream: &mut impl BufRead) -> io::Result<Option<Option<Header>>> {
    let line = read_line(stream)?;
    let Some(line) = line.strip_suffix(b"\r\n") else { return Ok(Some(None)) };
    if line.is_empty() {
        return Ok(None);
    }
    let colon = line.iter().position(|byte| *byte == b':');
    let header = colon.map(|colon| (line[..colon].to_vec(), line[colon + 1..].trim_ascii().to_vec()));
    Ok(Some(header.filter(|(_, value)| !value.is_empty())))
}
fn read_body(stream: &mut impl BufRead, transfer: &Transfer, mut left: u64) -> io::Result<()> {
    while left != 0 {
        let data = fill(stream)?;
        if data.is_empty() {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let len = data.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        transfer.on_body(&data[..len])?;
        stream.consume(len);
        left -= len as u64;
    }
    Ok(())
}
fn read_chunks(stream: &mut impl BufRead, transfer: &Transfer, response: &mut Response) -> io::Result<()> {
    loop {
        let line = read_line(stream)?;
        if !line.first().is_some_and(u8::is_ascii_hexdigit) {
            return Err(invalid("a chunk without a length"));
        }
        match leading_number(&line, 16) {
            0 => break,
            len => read_body(stream, transfer, len)?,
        }
        if read_line(stream)? != b"\r\n" {
            return Err(invalid("a chunk that is longer than it says"));
        }
    }
    while let Some(header) = read_header(stream)? {
        response.headers.extend(header);
    }
    Ok(())
}

/// Some servers do not say goodbye. What came is good all the same. If nothing came it is an error: only after a goodbye
/// is a request sent again, for otherwise the server may have done already what it asks for.
struct Tls {
    stream: StreamOwned<ClientConnection, TcpStream>,
    has_answered: bool,
}
impl Read for Tls {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self.stream.read(out) {
            Err(error) if error.kind() == ErrorKind::UnexpectedEof && self.has_answered => Ok(0),
            result => {
                self.has_answered |= result.as_ref().is_ok_and(|len| *len != 0);
                result
            }
        }
    }
}
impl Write for Tls {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.stream.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
impl Drop for Tls {
    fn drop(&mut self) {
        self.stream.conn.send_close_notify();
        let _ = self.stream.flush();
    }
}

/// TODO of the C++: the root certificates that a program adds, and `SSLOpt`. Until then no server is checked. The
/// certificates of the console's servers are not signed by anybody whom a device knows.
#[derive(Debug)]
struct AnyServer(CryptoProvider);
impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        let known = self.0.signature_verification_algorithms.supported_schemes();
        [known, vec![SignatureScheme::RSA_PKCS1_SHA1, SignatureScheme::ECDSA_SHA1_Legacy]].concat()
    }
}
/// Given to every server that asks, whichever authorities it names.
#[derive(Debug)]
struct Always(Arc<CertifiedKey>);
impl ResolvesClientCert for Always {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
    fn has_certs(&self) -> bool {
        true
    }
}
fn tls_config(certificate: Option<&Certificate>) -> io::Result<ClientConfig> {
    // Deprecated for having no post-quantum key exchange. The other provider needs a C build, see `cal3ds_net::http_config`.
    #[allow(deprecated)]
    let provider = ring::default_provider();
    let builder = ClientConfig::builder_with_provider(Arc::new(provider.clone()))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer(provider.clone())));
    let identity = certificate.and_then(|certificate| identity(certificate, &provider));
    Ok(match identity {
        // The C++ makes no connection either.
        Some(identity) if identity.keys_match() == Err(InconsistentKeys::KeyMismatch.into()) => {
            return Err(io::Error::other("the client certificate has another key"));
        }
        Some(identity) => builder.with_client_cert_resolver(Arc::new(Always(Arc::new(identity)))),
        None => builder.with_no_client_auth(),
    })
}
/// `None` if one of the two cannot be read: then the server gets no certificate.
fn identity(certificate: &Certificate, provider: &CryptoProvider) -> Option<CertifiedKey> {
    let der = der(&certificate.certificate)?;
    let key = PrivateKeyDer::try_from(self::der(&certificate.key)?.to_vec()).ok()?;
    let key = provider.key_provider.load_private_key(key);
    let key = key.inspect_err(|error| log::error!("The key of a client certificate cannot be used: {error}")).ok()?;
    Some(CertifiedKey::new(vec![der.to_vec().into()], key))
}
/// The first element of `data`. Files of the console are filled up to whole AES blocks.
fn der(data: &[u8]) -> Option<&[u8]> {
    let (head, len) = match *data {
        [0x30, len @ ..=0x7F, ..] => (2, usize::from(len)),
        [0x30, 0x81, len, ..] => (3, usize::from(len)),
        [0x30, 0x82, high, low, ..] => (4, usize::from(u16::from_be_bytes([high, low]))),
        _ => return None,
    };
    data.get(..head + len)
}

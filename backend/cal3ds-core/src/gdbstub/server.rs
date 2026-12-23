// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/gdbstub/gdbstub.cpp. Copyright Citra / Azahar Emulator Project contributors, and
// Dolphin Emulator Project. Originally written by Sven Peter for anergistic.
//! Unit `applets-misc-gdbstub`: the connection. A thread takes in the client and cuts what it sends into packets, which
//! the emulation thread handles.

use cal3ds_common::host::Event as Signal;
use parking_lot::Mutex;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Of a packet, without `$`, `#` and the checksum.
pub(super) const MAX_PAYLOAD: usize = 10_000 - 4;
/// How long the thread waits before it looks whether it has to stop.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) enum Event {
    /// What follows is from this client, up to its `Disconnected`.
    Connected(Arc<Client>),
    /// A whole packet; never empty.
    Command(Vec<u8>),
    /// Ctrl-C: the byte 3 between packets.
    Interrupt,
    Disconnected,
}

/// The sending half. The thread acknowledges packets and the emulation answers them, and the two must not mix.
pub(super) struct Client(Mutex<Outgoing>);
struct Outgoing {
    stream: TcpStream,
    /// With frame and checksum, in case the client did not get it.
    last_reply: Vec<u8>,
}

impl Client {
    pub fn reply(&self, payload: &str) {
        let payload = if payload.len() > MAX_PAYLOAD {
            log::error!("GDB stub: a reply of {} bytes is too long", payload.len());
            "E01"
        } else {
            payload
        };
        let out = &mut *self.0.lock();
        out.last_reply = format!("${payload}#{:02x}", checksum(payload.as_bytes())).into_bytes();
        if let Err(error) = out.stream.write_all(&out.last_reply) {
            log::error!("GDB stub: send failed: {error}");
            // The thread notices and says so.
            _ = out.stream.shutdown(Shutdown::Both);
        }
    }
    pub fn close(&self) {
        _ = self.0.lock().stream.shutdown(Shutdown::Both);
    }
    fn answer(&self, fed: &Fed) {
        let out = &mut *self.0.lock();
        let bytes: &[u8] = match fed {
            Fed::Nothing | Fed::Interrupt => return,
            Fed::Packet(_) => b"+",
            Fed::Damaged => b"-",
            Fed::Resend => &out.last_reply,
        };
        if let Err(error) = out.stream.write_all(bytes) {
            log::error!("GDB stub: send failed: {error}");
        }
    }
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, byte| sum.wrapping_add(*byte))
}

/// The value of a hex digit. Anything else counts as 0.
pub(super) fn nibble(digit: u8) -> u8 {
    (digit as char).to_digit(16).map_or_else(
        || {
            log::error!("GDB stub: {digit:#04x} is no hex digit");
            0
        },
        |value| value as u8,
    )
}

/// What a byte from the client completed.
#[derive(Debug, PartialEq)]
enum Fed {
    Nothing,
    Interrupt,
    Resend,
    Damaged,
    Packet(Vec<u8>),
}

#[derive(Default)]
struct Parser {
    state: ParserState,
    payload: Vec<u8>,
}
#[derive(Default)]
enum ParserState {
    #[default]
    Idle,
    Payload,
    ChecksumHigh,
    ChecksumLow(u8),
}

impl Parser {
    fn feed(&mut self, byte: u8) -> Fed {
        match self.state {
            ParserState::Idle => match byte {
                b'+' => {}
                b'-' => return Fed::Resend,
                3 => return Fed::Interrupt,
                b'$' => {
                    self.payload.clear();
                    self.state = ParserState::Payload;
                }
                _ => log::debug!("GDB stub: {byte:#04x} between packets"),
            },
            ParserState::Payload if byte == b'#' => self.state = ParserState::ChecksumHigh,
            ParserState::Payload if self.payload.len() >= MAX_PAYLOAD => {
                log::error!("GDB stub: a packet is too long");
                self.state = ParserState::Idle;
                return Fed::Damaged;
            }
            ParserState::Payload => self.payload.push(byte),
            ParserState::ChecksumHigh => self.state = ParserState::ChecksumLow(nibble(byte) << 4),
            ParserState::ChecksumLow(high) => {
                self.state = ParserState::Idle;
                let (told, found) = (high | nibble(byte), checksum(&self.payload));
                if told != found {
                    let payload = String::from_utf8_lossy(&self.payload);
                    log::error!("GDB stub: checksum {told:02x} of a packet with {found:02x}: ${payload}#");
                    return Fed::Damaged;
                }
                return Fed::Packet(std::mem::take(&mut self.payload));
            }
        }
        Fed::Nothing
    }
}

/// Serves one client after the other. (The C++ stops listening while it has one, and listens anew after it.)
pub(super) struct Server {
    pub events: Receiver<Event>,
    /// Set with each event, to wake an emulation that waits for its next frame.
    pub work: Arc<Signal>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    pub port: u16,
}

impl Server {
    pub fn listen(port: u16) -> io::Result<Self> {
        // A game on a handheld is debugged from a PC. (Tests stay on this one, or the firewall asks.)
        let address = if cfg!(test) { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let listener = TcpListener::bind((address, port))?;
        // `accept` cannot be stopped.
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (sender, events) = channel();
        let (work, stop) = (Arc::new(Signal::new()), Arc::new(AtomicBool::new(false)));
        let reader = Reader { listener, sender, work: work.clone(), stop: stop.clone() };
        let thread = thread::Builder::new().name("GDBStub".into()).spawn(move || reader.run())?;
        log::info!("GDB stub: listening on port {port}");
        Ok(Self {
            events,
            work,
            stop,
            thread: Some(thread),
            #[cfg(test)]
            port,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            _ = thread.join();
        }
        log::info!("GDB stub: stopped");
    }
}

struct Reader {
    listener: TcpListener,
    sender: Sender<Event>,
    work: Arc<Signal>,
    stop: Arc<AtomicBool>,
}

impl Reader {
    fn run(self) {
        while !self.stop.load(Relaxed) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Err(error) = self.serve(stream) {
                        log::error!("GDB stub: {error}");
                    }
                }
                Err(error) => {
                    if !is_timeout(&error) {
                        log::error!("GDB stub: no client: {error}");
                    }
                    thread::sleep(POLL_INTERVAL);
                }
            }
        }
    }
    /// If the emulation is gone, `stop` is set as well.
    fn send(&self, event: Event) {
        _ = self.sender.send(event);
        self.work.set();
    }
    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        // On some systems it has this from the listener.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(POLL_INTERVAL))?;
        // Acknowledgements and replies are small writes in a row, which would be held back.
        stream.set_nodelay(true)?;
        let client = Outgoing { stream: stream.try_clone()?, last_reply: Vec::new() };
        let client = Arc::new(Client(Mutex::new(client)));
        log::info!("GDB stub: a client is there");
        self.send(Event::Connected(client.clone()));
        let mut parser = Parser::default();
        let mut buffer = [0; 4096];
        while !self.stop.load(Relaxed) {
            let received = match stream.read(&mut buffer) {
                Ok(0) => {
                    log::info!("GDB stub: the client is gone");
                    break;
                }
                Ok(received) => received,
                Err(error) if is_timeout(&error) => continue,
                Err(error) => {
                    log::error!("GDB stub: receive failed: {error}");
                    break;
                }
            };
            for byte in &buffer[..received] {
                let fed = parser.feed(*byte);
                // At once, so that the client never waits for the emulation to acknowledge.
                client.answer(&fed);
                match fed {
                    Fed::Interrupt => self.send(Event::Interrupt),
                    Fed::Packet(payload) if !payload.is_empty() => self.send(Event::Command(payload)),
                    _ => {}
                }
            }
        }
        self.send(Event::Disconnected);
        Ok(())
    }
}

/// Both names are in use for it.
fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Fed> {
        bytes.iter().map(|byte| parser.feed(*byte)).filter(|fed| *fed != Fed::Nothing).collect()
    }

    #[test]
    fn packets_are_cut_from_the_stream() {
        let parser = &mut Parser::default();
        let packet = |text: &str| Fed::Packet(text.into());
        // The checksum of the manual of GDB, with an acknowledgement before it and a Ctrl-C after it.
        assert_eq!(feed(parser, b"+$OK#9a\x03-"), [packet("OK"), Fed::Interrupt, Fed::Resend]);
        assert_eq!(feed(parser, b"$OK#9A$g#67"), [packet("OK"), packet("g")]);
        assert_eq!(feed(parser, b"$OK#9b$g#67"), [Fed::Damaged, packet("g")]);
        assert_eq!(feed(parser, b"$#00"), [packet("")]);
        // A 3 in a packet is data.
        assert_eq!(feed(parser, b"$\x03#03"), [packet("\x03")]);
        // In parts.
        assert_eq!(feed(parser, b"$O"), []);
        assert_eq!(feed(parser, b"K#9"), []);
        assert_eq!(feed(parser, b"a"), [packet("OK")]);
    }

    #[test]
    fn a_packet_has_an_end() {
        let parser = &mut Parser::default();
        let longest = vec![b'0'; MAX_PAYLOAD];
        let sum = format!("{:02x}", checksum(&longest));
        let bytes = [b"$", &longest[..], b"#", sum.as_bytes()].concat();
        assert_eq!(feed(parser, &bytes), [Fed::Packet(longest.clone())]);
        // The rest of a longer one is noise.
        let bytes = [b"$", &longest[..], b"00#00$OK#9a"].concat();
        assert_eq!(feed(parser, &bytes), [Fed::Damaged, Fed::Packet(b"OK".into())]);
    }
}

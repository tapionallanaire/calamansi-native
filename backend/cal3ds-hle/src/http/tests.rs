// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-http`: a program that sends requests to servers of this device through `http:C`.
//!
//! The certificate in `testdata` and its key were made with OpenSSL for these tests.

use super::*;
use crate::services::testing::Rig;
use aes::cipher::BlockEncryptMut;
use cal3ds_api::VAddr;
use cal3ds_common::files::UserPath;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, COMMAND_WORDS, header, mapped_buffer, static_buffer};
use cal3ds_kernel::objects::{Thread, ThreadStatus};
use parking_lot::Mutex;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::Instant;

const CERT: &[u8] = include_bytes!("testdata/self_made_cert.der");
const KEY: &[u8] = include_bytes!("testdata/self_made_key.der");

type Words = [u32; COMMAND_WORDS];
/// Buffers of a command in the program's memory.
const NAME: u32 = 0;
const VALUE: u32 = 0x1000;
const OUT: u32 = 0x2000;
const READ: u32 = 1;
const WRITE: u32 = 2;

struct Net {
    rig: Rig,
    main: KRef,
    folder: PathBuf,
}
/// A context and the session that is bound to it.
struct Open {
    handle: u32,
    session: KRef,
}
impl Net {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-http-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(folder.clone());
        install::<Http>(&mut rig.m);
        let main = rig.connect("http:C").unwrap();
        let mut net = Self { rig, main, folder };
        assert_eq!(net.initialize(&net.main.clone()), 0);
        net
    }
    fn initialize(&mut self, session: &KRef) -> u32 {
        self.call(session, 1, &[0x1000], &[CALLING_PID, 0, 0, 0])[1]
    }
    fn at(&self, offset: u32) -> VAddr {
        self.rig.memory().offset(offset)
    }
    fn start(&mut self, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) {
        let mut words = vec![header(id, normal.len() as u32, translate.len() as u32)];
        words.extend(normal.iter().chain(translate));
        self.rig.send(session, &words);
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().status == ThreadStatus::WaitHle
    }
    fn finish(&mut self) -> Words {
        let start = Instant::now();
        loop {
            // A worker's reply comes 9 ms later. In small steps a test took so long that the request gave up waiting for
            // its server.
            let reply = self.rig.reply_after(2_000_000);
            if !self.sleeps() {
                return reply;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the call does not return");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn call(&mut self, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) -> Words {
        self.start(session, id, normal, translate);
        self.finish()
    }
    fn mapped(&self, offset: u32, data: &[u8]) -> [u32; 2] {
        self.rig.space().write_block(self.at(offset), data);
        [mapped_buffer(data.len() as u32, READ), self.at(offset).0]
    }
    fn out(&self, len: u32) -> [u32; 2] {
        self.rig.space().write_block(self.at(OUT), &vec![0xEE; len as usize]);
        [mapped_buffer(len, WRITE), self.at(OUT).0]
    }
    fn output(&self, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.at(OUT), &mut data);
        data
    }
    fn create(&mut self, method: u32, url: &str) -> Words {
        let url = [url.as_bytes(), &[0]].concat();
        let buffer = self.mapped(VALUE, &url);
        self.call(&self.main.clone(), 2, &[url.len() as u32, method], &buffer)
    }
    fn open(&mut self, method: u32, url: &str) -> Open {
        let reply = self.create(method, url);
        assert_eq!(reply[..2], [header(2, 2, 2), 0]);
        self.bind(reply[2])
    }
    fn bind(&mut self, handle: u32) -> Open {
        let session = self.rig.connect("http:C").unwrap();
        assert_eq!(self.call(&session, 8, &[handle], &[CALLING_PID, 0])[..2], [header(8, 1, 0), 0]);
        Open { handle, session }
    }
    /// A command with a context, numbers and no buffers.
    fn simple(&mut self, open: &Open, id: u16, args: &[u32]) -> Words {
        self.call(&open.session, id, &[&[open.handle], args].concat(), &[])
    }
    /// `add`, `send` and headers: name and value. Text has its 0 already.
    fn pair(&mut self, open: &Open, id: u16, name: &str, value: &[u8]) -> u32 {
        let name = [name.as_bytes(), &[0]].concat();
        self.rig.space().write_block(self.at(NAME), &name);
        let mut translate = vec![static_buffer(name.len() as u32, 1), self.at(NAME).0];
        translate.extend(self.mapped(VALUE, value));
        let mut normal = vec![open.handle, name.len() as u32, value.len() as u32];
        if matches!(id, 0x17 | 0x19) {
            normal.extend([1000, 0]);
        }
        let reply = self.call(&open.session, id, &normal, &translate);
        assert_eq!(reply[0], header(id, 1, 2));
        assert_eq!(reply[2..4], translate[2..]);
        reply[1]
    }
    fn raw(&mut self, open: &Open, id: u16, value: &[u8]) -> u32 {
        let buffer = self.mapped(VALUE, value);
        let mut normal = vec![open.handle, value.len() as u32];
        if id == 0x1B {
            normal.extend([1000, 0]);
        }
        self.call(&open.session, id, &normal, &buffer)[1]
    }
    fn begin(&mut self, open: &Open) {
        assert_eq!(self.simple(open, 9, &[])[..2], [header(9, 1, 0), 0]);
    }
    fn state(&mut self, open: &Open) -> u32 {
        let reply = self.call(&self.main.clone(), 5, &[open.handle], &[]);
        assert_eq!(reply[..2], [header(5, 2, 0), 0]);
        reply[2]
    }
    fn wait_for_state(&mut self, open: &Open, state: u32) {
        let start = Instant::now();
        while self.state(open) != state {
            assert!(start.elapsed() < Duration::from_secs(20), "it stays in state {}", self.state(open));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn receive(&mut self, open: &Open, size: u32) -> u32 {
        let buffer = self.out(size);
        let reply = self.call(&open.session, 0xB, &[open.handle, size], &buffer);
        assert_eq!(reply[0], header(0xB, 1, 0));
        reply[1]
    }
    fn receive_timeout(&mut self, open: &Open, size: u32, ns: u64) -> u32 {
        let buffer = self.out(size);
        self.call(&open.session, 0xC, &[open.handle, size, ns as u32, (ns >> 32) as u32], &buffer)[1]
    }
    fn status(&mut self, open: &Open) -> u32 {
        let reply = self.simple(open, 0x22, &[]);
        assert_eq!(reply[..2], [header(0x22, 2, 0), 0]);
        reply[2]
    }
    fn header(&mut self, open: &Open, name: &str, room: u32) -> (u32, u32, Vec<u8>) {
        self.rig.space().write_block(self.at(NAME), &[name.as_bytes(), &[0]].concat());
        let len = name.len() as u32 + 1;
        let mut translate = vec![static_buffer(len, 0), self.at(NAME).0];
        translate.extend(self.out(room));
        let reply = self.call(&open.session, 0x1E, &[open.handle, len, room], &translate);
        assert_eq!(reply[0], header(0x1E, 2, 2));
        (reply[1], reply[2], self.output(room as usize))
    }
    fn close(&mut self, handle: u32) -> u32 {
        self.call(&self.main.clone(), 3, &[handle], &[])[1]
    }
    fn http<R>(&mut self, f: impl FnOnce(&mut Http) -> R) -> R {
        self.rig.m.with(|http: &mut Http, _| f(http)).unwrap()
    }
    fn save(&mut self, mode: StateMode) -> Vec<u8> {
        let mut state = Vec::new();
        self.http(|http| http.save(&mut StateWriter::new(&mut state, mode)));
        state
    }
    fn load(&mut self, state: &[u8], mode: StateMode) -> Result<(), StateError> {
        self.http(|http| http.load(&mut StateReader::new(state, mode)))
    }
    fn rule(&mut self, id: u16, pattern: &str, replacement: Option<&str>) -> u32 {
        let texts: Vec<&str> = [pattern].into_iter().chain(replacement).collect();
        let (mut normal, mut translate) = (Vec::new(), Vec::new());
        for (index, text) in texts.iter().enumerate() {
            let at = self.at(0x100 * index as u32);
            self.rig.space().write_block(at, text.as_bytes());
            normal.push(text.len() as u32);
            translate.extend([static_buffer(text.len() as u32, index as u8), at.0]);
        }
        self.call(&self.main.clone(), id, &normal, &translate)[1]
    }
}
impl Drop for Net {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Of [`Net::main`].
fn first_session(http: &Http) -> &Session {
    http.sessions.values().find(|session| session.id == 1).unwrap()
}
fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    (listener, address)
}
/// A server for one connection. Its thread returns what `answer` does.
fn serve<R: Send + 'static>(answer: impl FnOnce(TcpStream) -> R + Send + 'static) -> (String, JoinHandle<R>) {
    let (listener, address) = listen();
    (address, std::thread::spawn(move || answer(listener.accept().unwrap().0)))
}
/// Up to the end of the headers.
fn read_head(stream: &mut impl Read) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}
/// Answers a request at once, and returns head and body of it. The body has to end with `end`.
fn answer(mut stream: TcpStream, end: &[u8], response: &[u8]) -> (String, Vec<u8>) {
    let head = read_head(&mut stream);
    let mut body = Vec::new();
    while !body.ends_with(end) {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        body.push(byte[0]);
    }
    stream.write_all(response).unwrap();
    (head, body)
}
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

#[test]
fn result_codes() {
    let codes = [
        (STATE_ERROR, 0xD8A0_A066),
        (NOT_IMPLEMENTED, 0xD960_A3F4),
        (TOO_MANY_CLIENT_CERTS, 0xD8A0_A0CB),
        (HEADER_NOT_FOUND, 0xD8A0_A028),
        (BUFFER_TOO_SMALL, 0xD840_A02B),
        (WRONG_CERT_ID, 0xD8E0_B839),
        (WRONG_CERT_HANDLE, 0xD8A0_A0C9),
        (CERT_ALREADY_SET, 0xD8A0_A03D),
        (INCOMPATIBLE_ADD_POST_DATA, 0xD8A0_A032),
        (CONTEXT_NOT_FOUND, 0xD8A0_A064),
        (TIMEOUT, 0xD820_A069),
        (TOO_MANY_CONTEXTS, 0xD8A0_A01A),
        (INVALID_REQUEST_METHOD, 0xD8A0_A020),
        (INVALID_REQUEST_STATE, 0xD8A0_A016),
        (INVALID_POST_DATA_ENCODING, 0xD8A0_A035),
        (INCOMPATIBLE_SEND_POST_DATA, 0xD8A0_A036),
    ];
    for (code, expected) in codes {
        assert_eq!(code.0, expected);
    }
}

#[test]
fn sessions_and_contexts() {
    let mut net = Net::new("sessions");
    let main = net.main.clone();
    assert_eq!(net.initialize(&main), STATE_ERROR.0);
    let other = net.rig.connect("http:C").unwrap();
    // Not initialized, no such context, and then a session that is not bound.
    assert_eq!(net.call(&other, 5, &[1], &[])[1], STATE_ERROR.0);
    assert_eq!(net.call(&other, 8, &[1], &[CALLING_PID, 0])[1], CONTEXT_NOT_FOUND.0);
    assert_eq!(net.call(&main, 9, &[1], &[])[1], NOT_IMPLEMENTED.0);

    let buffer = [mapped_buffer(4, READ), net.at(VALUE).0];
    for method in [0, 8] {
        let reply = net.create(method, "a.b");
        assert_eq!(reply[..4], [header(2, 1, 2), INVALID_REQUEST_METHOD.0, buffer[0], buffer[1]]);
    }
    let first = net.open(1, "a.b");
    assert_eq!(first.handle, 1);
    for handle in 2..=8 {
        assert_eq!(net.create(1, "a.b")[1..3], [0, handle]);
    }
    assert_eq!(net.create(1, "a.b")[..2], [header(2, 1, 2), TOO_MANY_CONTEXTS.0]);
    // One that is not there does not free a place, one that is does, and its number is not used again.
    assert_eq!([net.close(99), net.create(1, "a.b")[1]], [0, TOO_MANY_CONTEXTS.0]);
    assert_eq!(net.close(8), 0);
    assert_eq!(net.create(1, "a.b")[1..3], [0, 9]);

    // The bound session: only its own context, and no new ones.
    assert_eq!(net.simple(&first, 0xE, &[])[1], 0);
    assert_eq!(net.call(&first.session, 9, &[2], &[])[1], STATE_ERROR.0);
    assert_eq!(net.call(&first.session, 3, &[1], &[])[1], NOT_IMPLEMENTED.0);
    let url = net.mapped(VALUE, b"a\0");
    assert_eq!(net.call(&first.session, 2, &[2, 1], &url)[1], NOT_IMPLEMENTED.0);
    assert_eq!(net.state(&first), 1);
    assert_eq!(net.simple(&first, 0x2A, &[0])[..3], [header(0x2A, 2, 0), 0, 0]);
    net.close(1);
    assert_eq!(net.simple(&first, 9, &[])[1], CONTEXT_NOT_FOUND.0);
    assert_eq!(net.simple(&first, 0x2A, &[0])[1], CONTEXT_NOT_FOUND.0);
    assert_eq!(net.call(&main, 0x39, &[], &[])[1], 0);
}

#[test]
fn a_get_goes_through_its_states() {
    let mut net = Net::new("get");
    let (go, wait) = channel::<()>();
    let (address, server) = serve(move |mut stream| {
        let head = read_head(&mut stream);
        wait.recv().unwrap();
        stream
            .write_all(b"HTTP/1.1 200 Very good\r\nX-B: 1%41 \r\nx-a:2\r\nbad\r\nNone:\r\nContent-Length: 10\r\n\r\n")
            .unwrap();
        wait.recv().unwrap();
        stream.write_all(b"0123456789").unwrap();
        head
    });
    let open = net.open(1, &format!("http://{address}/a b?c=d'\u{e9}"));
    assert_eq!(net.pair(&open, 0x11, "User-Agent", b"test\0"), 0);
    assert_eq!(net.pair(&open, 0x11, "Zoo", b"1\0"), 0);
    net.begin(&open);
    // Again is fine.
    net.begin(&open);
    assert_eq!(net.state(&open), 6);
    assert_eq!(net.pair(&open, 0x11, "Late", b"1\0"), INVALID_REQUEST_STATE.0);
    // Nothing is there yet.
    assert_eq!(net.simple(&open, 0x23, &[1_000_000, 0])[..2], [header(0x23, 1, 0), TIMEOUT.0]);
    let buffer = net.out(8);
    assert_eq!(
        net.call(&open.session, 0x21, &[open.handle, 8, 1, 0], &buffer)[..3],
        [header(0x21, 2, 0), TIMEOUT.0, 0]
    );
    let mut translate = vec![static_buffer(1, 0), net.at(NAME).0];
    translate.extend(net.out(8));
    let reply = net.call(&open.session, 0x1F, &[open.handle, 1, 8, 1, 0], &translate);
    assert_eq!(reply[..5], [header(0x1F, 2, 2), TIMEOUT.0, 0, mapped_buffer(8, WRITE), net.at(OUT).0]);
    assert_eq!(net.receive_timeout(&open, 4, 1_000_000), TIMEOUT.0);
    assert_eq!(net.simple(&open, 6, &[])[..4], [header(6, 3, 0), 0, 0, 0]);

    go.send(()).unwrap();
    assert_eq!(net.status(&open), 200);
    net.wait_for_state(&open, 8);
    assert_eq!(net.header(&open, "x-b", 8), (0, 4, b"1%41\0\xEE\xEE\xEE".to_vec()));
    // The length is that of the whole value.
    assert_eq!(net.header(&open, "X-B", 3), (0, 4, b"1%\0".to_vec()));
    assert_eq!(net.header(&open, "None", 2).0, HEADER_NOT_FOUND.0);
    let head = b"HTTP/1.1 200 Very good\r\nX-B: 1%41\r\nx-a: 2\r\nContent-Length: 10\r\n\r\n";
    for room in [100, 7] {
        let buffer = net.out(room);
        let reply = net.call(&open.session, 0x20, &[open.handle, room], &buffer);
        let len = head.len().min(room as usize);
        assert_eq!(reply[..3], [header(0x20, 2, 0), 0, len as u32]);
        assert_eq!(net.output(len), head[..len]);
    }
    assert_eq!(net.simple(&open, 6, &[])[1..4], [0, 0, 10]);

    go.send(()).unwrap();
    assert_eq!(net.receive(&open, 4), BUFFER_TOO_SMALL.0);
    assert_eq!(net.output(4), b"0123");
    assert_eq!(net.simple(&open, 6, &[])[1..4], [0, 4, 10]);
    assert_eq!(net.state(&open), 8);
    // Exactly the rest: it waits until it knows that this is the end.
    assert_eq!(net.receive(&open, 6), 0);
    assert_eq!(net.output(6), b"456789");
    assert_eq!(net.state(&open), 10);
    assert_eq!(net.receive(&open, 6), 0);
    assert_eq!(net.close(open.handle), 0);
    let head = server.join().unwrap();
    assert_eq!(
        head,
        format!("GET /a%20b?c=d%27%C3%A9 HTTP/1.1\r\nHost: {address}\r\nUser-Agent: test\r\nZoo: 1\r\n\r\n")
    );
}

/// Method, what the program does before it begins, and what the server gets.
#[test]
fn bodies_that_are_known_before() {
    type Setup = fn(&mut Net, &Open);
    let form = "application/x-www-form-urlencoded";
    let cases: [(u32, Setup, &str, String); 8] = [
        (
            2,
            |net, open| {
                assert_eq!(net.pair(open, 0x12, "b*", b"x y*(1)\xFF\0"), 0);
                assert_eq!(net.pair(open, 0x12, "a", b"2\0"), 0);
                assert_eq!(net.pair(open, 0x12, "a", b"1\0"), 0);
                assert_eq!(net.raw(open, 0x14, b"raw"), INCOMPATIBLE_ADD_POST_DATA.0);
                assert_eq!(net.simple(open, 0x15, &[0])[1], INCOMPATIBLE_SEND_POST_DATA.0);
                assert_eq!(net.pair(open, 0x16, "a", b"1\0"), INVALID_REQUEST_STATE.0);
            },
            "a=2&a=1&b%2A=x%20y%2A(1)%FF",
            format!("Content-Type: {form}\r\nContent-Length: 27\r\n"),
        ),
        (
            2,
            |net, open| {
                assert_eq!(net.pair(open, 0x11, "Host", b"other\0"), 0);
                assert_eq!(net.raw(open, 0x14, b"raw\0*"), 0);
                assert_eq!(net.pair(open, 0x12, "a", b"1\0"), INCOMPATIBLE_ADD_POST_DATA.0);
                assert_eq!(net.simple(open, 0x1C, &[1])[1], INCOMPATIBLE_ADD_POST_DATA.0);
                assert_eq!(net.simple(open, 0x1C, &[3])[1], INVALID_POST_DATA_ENCODING.0);
                assert_eq!(net.simple(open, 0x1C, &[0])[1], 0);
            },
            "raw\0*",
            "Content-Length: 5\r\n".into(),
        ),
        // A PUT does not wait for data.
        (4, |_, _| {}, "", "Content-Length: 0\r\n".into()),
        (
            4,
            |net, open| assert_eq!(net.simple(open, 0x1C, &[1])[1], 0),
            "",
            format!("Content-Type: {form}\r\nContent-Length: 0\r\n"),
        ),
        // The length that the program gives stays.
        (
            4,
            |net, open| assert_eq!(net.pair(open, 0x11, "Content-Length", b"0\0"), 0),
            "",
            "Content-Length: 0\r\n".into(),
        ),
        (6, |_, _| {}, "", String::new()),
        (5, |_, _| {}, "", String::new()),
        (7, |net, open| assert_eq!(net.pair(open, 0x12, "a", b"1\0"), 0), "", String::new()),
    ];
    let methods = ["POST", "POST", "PUT", "PUT", "PUT", "POST", "DELETE", "PUT"];
    let mut net = Net::new("bodies");
    for ((method, setup, body, headers), name) in cases.into_iter().zip(methods) {
        let (address, server) = serve(move |stream| answer(stream, body.as_bytes(), OK));
        let open = net.open(method, &address);
        setup(&mut net, &open);
        net.begin(&open);
        assert_eq!(net.status(&open), 200);
        assert_eq!(net.receive(&open, 1), 0);
        let host = if body.starts_with("raw") { "other" } else { &address };
        let (head, sent) = server.join().unwrap();
        assert_eq!(head, format!("{name} / HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n"));
        assert_eq!(sent, body.as_bytes());
        net.close(open.handle);
    }
}

#[test]
fn a_form_in_parts() {
    let mut net = Net::new("parts");
    // Binary data makes one of every form, and the program can ask for it.
    for binary in [true, false] {
        let (address, server) = serve(|stream| answer(stream, b"--\r\n", OK));
        let open = net.open(2, &address);
        assert_eq!(net.pair(&open, 0x12, "z", b"text\0"), 0);
        if binary {
            assert_eq!(net.pair(&open, 0x13, "b", b"\0\xFF"), 0);
        } else {
            assert_eq!(net.simple(&open, 0x1C, &[2])[1], 0);
        }
        net.begin(&open);
        assert_eq!(net.status(&open), 200);
        let (head, body) = server.join().unwrap();
        let boundary = head.split("multipart/form-data; boundary=").nth(1).unwrap().lines().next().unwrap();
        let part = |name: &str, kind: &str, value: &[u8]| {
            let start = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n{kind}\r\n");
            [start.as_bytes(), value, b"\r\n"].concat()
        };
        let data = part("b", "Content-Type: application/octet-stream\r\n", b"\0\xFF");
        let end = format!("--{boundary}--\r\n");
        let expected = [if binary { data } else { Vec::new() }, part("z", "", b"text"), end.into_bytes()].concat();
        assert_eq!(body, expected);
        let headers =
            format!("Content-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}", body.len());
        assert!(head.ends_with(&format!("Host: {address}\r\n{headers}\r\n\r\n")), "{head}");
    }
}

#[test]
fn a_post_waits_for_its_data() {
    let mut net = Net::new("waits");
    let (address, server) = serve(|stream| answer(stream, b"a=1", OK));
    let open = net.open(2, &address);
    assert_eq!(net.simple(&open, 0x1D, &[])[1], INVALID_REQUEST_STATE.0);
    net.begin(&open);
    assert_eq!(net.state(&open), 6);
    assert_eq!(net.simple(&open, 0x1D, &[])[1], INVALID_REQUEST_STATE.0);
    assert_eq!(net.pair(&open, 0x12, "a", b"1\0"), 0);
    assert_eq!(net.simple(&open, 0x1D, &[])[1], 0);
    assert_eq!(net.status(&open), 200);
    assert_eq!(net.simple(&open, 0x1D, &[])[1], INVALID_REQUEST_STATE.0);
    assert_eq!(server.join().unwrap().1, b"a=1");
}

#[test]
fn bodies_in_chunks() {
    let mut net = Net::new("chunks");
    for kind in [0, 2] {
        let (address, server) = serve(|stream| answer(stream, b"0\r\n\r\n", OK));
        let open = net.open(2, &address);
        let raw = kind == 2;
        // With a length, which is only sent for raw data.
        assert_eq!(net.simple(&open, 0x38, &[kind, 20])[1], 0);
        assert_eq!(net.pair(&open, 0x12, "a", b"1\0"), INCOMPATIBLE_ADD_POST_DATA.0);
        assert_eq!(net.raw(&open, 0x14, b"a"), INCOMPATIBLE_ADD_POST_DATA.0);
        if raw {
            // Data before it begins is as good, and the parts are not sorted.
            assert_eq!(net.raw(&open, 0x1A, b"zzzzzzzzzzzzzzzzz"), 0);
            net.begin(&open);
            assert_eq!(net.raw(&open, 0x1B, b"abc"), 0);
        } else {
            net.begin(&open);
            assert_eq!(net.raw(&open, 0x1A, b"abc"), INCOMPATIBLE_SEND_POST_DATA.0);
            assert_eq!(net.pair(&open, 0x16, "b", b"*\0"), 0);
            assert_eq!(net.pair(&open, 0x17, "c", b"\0"), 0);
            assert_eq!(net.pair(&open, 0x18, "a", b"\0"), 0);
            assert_eq!(net.pair(&open, 0x19, "d", b"1"), 0);
        }
        assert_eq!(net.state(&open), 6);
        assert_eq!(net.simple(&open, 0x1D, &[])[1], 0);
        assert_eq!(net.status(&open), 200);
        let (head, body) = server.join().unwrap();
        let length = if raw { "Content-Length: 20\r\n" } else { "" };
        assert_eq!(head, format!("POST / HTTP/1.1\r\nHost: {address}\r\n{length}Transfer-Encoding: chunked\r\n\r\n"));
        let expected: &[u8] = if raw {
            b"11\r\nzzzzzzzzzzzzzzzzz\r\n3\r\nabc\r\n0\r\n\r\n"
        } else {
            b"5\r\na=%00\r\n1\r\n&\r\n5\r\nb=%2A\r\n1\r\n&\r\n2\r\nc=\r\n1\r\n&\r\n3\r\nd=1\r\n0\r\n\r\n"
        };
        assert_eq!(String::from_utf8_lossy(&body), String::from_utf8_lossy(expected));
        net.close(open.handle);
    }
}

/// What the server sends, and what the program gets: status, body, whether the request was complete.
#[test]
fn kinds_of_responses() {
    let mut net = Net::new("responses");
    for (method, response, status, body) in [
        (
            1,
            &b"HTTP/1.1 200\r\nTransfer-Encoding: Chunked\r\n\r\n3;x=y\r\nabc\r\nA\r\n0123456789\r\n0\r\nT: 1\r\n\r\n"
                [..],
            200,
            &b"abc0123456789"[..],
        ),
        (1, b"HTTP/1.0 404 No\r\n\r\nto the end", 404, b"to the end"),
        (1, b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Made\r\nContent-Length: 1\r\n\r\nab", 201, b"a"),
        (1, b"HTTP/1.1 204 No\r\nContent-Length: 5\r\n\r\n", 204, b""),
        (3, b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", 200, b""),
        // Not decompressed.
        (1, b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\n\x1F\x8B", 200, b"\x1F\x8B"),
        // Where they are followed the request goes on at the new address. Here that is for the program to do.
        (1, b"HTTP/1.1 302 Found\r\nLocation: http://a.b/%41\r\nContent-Length: 1\r\n\r\nx", 302, b"x"),
        // It ends too early: what came is there.
        (1, b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc", 200, b"abc"),
        (1, b"SSH-2.0-x\r\n", -1, b""),
        (1, b"HTTP/1.1 500 \r\nX: 1\r\n", 500, b""),
        (1, b"", -1, b""),
    ] {
        let (address, server) = serve(move |stream| answer(stream, b"", response));
        let open = net.open(method, &address);
        net.begin(&open);
        assert_eq!(net.status(&open) as i32, status);
        assert_eq!(net.receive(&open, 32), 0, "{}", String::from_utf8_lossy(response));
        assert_eq!(net.output(body.len() + 1), [body, b"\xEE"].concat());
        if body.starts_with(b"abc0") {
            assert_eq!(net.header(&open, "t", 2), (0, 1, b"1\0".to_vec()));
        }
        server.join().unwrap();
        net.close(open.handle);
    }
    // Nobody listens there, and an URL without a host.
    let (listener, address) = listen();
    drop(listener);
    for url in [&address, "http:///x"] {
        let open = net.open(1, url);
        net.begin(&open);
        assert_eq!(net.status(&open) as i32, -1);
        net.wait_for_state(&open, 10);
        assert_eq!(net.receive(&open, 4), 0);
    }
}

#[test]
fn a_full_buffer_stops_the_server() {
    let transfer = Arc::new(Transfer::default());
    let (listener, address) = listen();
    let total = MAX + (64 << 20);
    const MAX: usize = transfer::MAX_BUFFERED;
    let server = std::thread::spawn(move || {
        let mut stream = listener.accept().unwrap().0;
        read_head(&mut stream);
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n\r\n").unwrap();
        let block: Vec<u8> = (0..1 << 16).map(|at| (at % 251) as u8).collect();
        let mut sent = 0;
        while sent < total && stream.write_all(&block).is_ok() {
            sent += block.len();
        }
        sent
    });
    let mut context = Context { url: address, method: 1, ..Context::default() };
    transfer.start(context.job(rules::List::default(), None));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(transfer.state(), state::RECEIVING_BODY);
    assert!(!server.is_finished());
    // More at once than the buffer holds.
    let (data, is_last) = transfer.receive(MAX + 5, None).unwrap();
    assert_eq!((data.len(), is_last), (MAX + 5, false));
    assert!(data.iter().enumerate().all(|(at, byte)| usize::from(*byte) == at % (1 << 16) % 251));
    let mut left = total - data.len();
    while left != 0 {
        let (data, is_last) = transfer.receive(10 << 20, None).unwrap();
        left -= data.len();
        assert_eq!(is_last, left == 0);
    }
    assert_eq!(server.join().unwrap(), total);
}

/// The body is not complete, and that something of it is there has to wake the program.
#[test]
fn a_wait_for_no_bytes_ends_with_the_first_one() {
    let (address, server, go) = stuck();
    let transfer = Arc::new(Transfer::default());
    let waiting = transfer.clone();
    let result = std::thread::spawn(move || waiting.receive(0, Some(Duration::from_secs(4))));
    std::thread::sleep(Duration::from_millis(100));
    let mut context = Context { url: address, method: 1, ..Context::default() };
    transfer.start(context.job(rules::List::default(), None));
    assert_eq!(result.join().unwrap(), Some((Vec::new(), false)));
    go.send(()).unwrap();
    server.join().unwrap();
}

/// A server that starts a body and waits.
fn stuck() -> (String, JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let (go, wait): (_, Receiver<()>) = channel();
    let (address, server) = serve(move |mut stream| {
        read_head(&mut stream);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab").unwrap();
        let _ = wait.recv();
        let _ = stream.write_all(b"cde");
    });
    (address, server, go)
}

#[test]
fn a_cancelled_request_ends_every_wait() {
    let mut net = Net::new("cancel");
    let (address, server, go) = stuck();
    let open = net.open(1, &address);
    net.begin(&open);
    assert_eq!(net.status(&open), 200);
    let main = net.main.clone();
    assert_eq!(net.call(&main, 4, &[open.handle], &[])[1], 0);
    assert_eq!(net.receive(&open, 4), 0);
    assert_eq!(net.output(1), b"\xEE");
    assert_eq!(net.state(&open), 10);
    // The place is free only when the thread of the request is gone.
    net.start(&main, 3, &[open.handle], &[]);
    std::thread::sleep(Duration::from_millis(50));
    net.rig.reply_after(40_000);
    assert!(net.sleeps());
    go.send(()).unwrap();
    assert_eq!(net.finish()[..2], [header(3, 1, 0), 0]);
    server.join().unwrap();

    // One that waits for its data has no thread.
    let open = net.open(2, "a.b");
    net.begin(&open);
    assert_eq!(net.call(&main, 4, &[open.handle], &[])[1], 0);
    assert_eq!(net.status(&open) as i32, -1);
    assert_eq!(net.close(open.handle), 0);
}

#[test]
fn a_state_loses_requests_and_run_ahead_keeps_them() {
    let mut net = Net::new("states");
    let (address, server, go) = stuck();
    let open = net.open(1, &address);
    net.begin(&open);
    assert_eq!(net.status(&open), 200);
    let cert = [net.mapped(NAME, b"cert"), net.mapped(VALUE, b"key")].concat();
    let main = net.main.clone();
    assert_eq!(net.call(&main, 0x32, &[4, 3], &cert)[..2], [header(0x32, 1, 4), 0]);
    let state = net.save(StateMode::RunAhead);

    // What was made since goes, what was there goes on.
    net.create(1, "a.b");
    net.load(&state, StateMode::RunAhead).unwrap();
    assert_eq!(net.http(|http| (http.contexts.len(), http.last_context, http.lost_contexts.len())), (1, 1, 0));
    assert_eq!(net.save(StateMode::RunAhead), state);
    assert_eq!(net.create(1, "a.b")[2], 2);
    go.send(()).unwrap();
    assert_eq!(net.receive(&open, 5), 0);
    assert_eq!(net.output(5), b"abcde");
    server.join().unwrap();

    // A damaged state changes nothing.
    assert!(net.load(&state[..state.len() - 1], StateMode::SaveState).is_err());
    assert_eq!(net.http(|http| http.contexts.len()), 2);
    let state = net.save(StateMode::SaveState);
    net.load(&state, StateMode::SaveState).unwrap();
    assert_eq!(net.http(|http| http.client_certs[&1].data.key.clone()), b"key");
    // The session is bound still, but its context is gone. That is no reason to stop.
    assert_eq!(net.simple(&open, 9, &[])[1], CONTEXT_NOT_FOUND.0);
    assert_eq!(net.http(|http| first_session(http).contexts), 2);
    // Those that were lost are remembered over a second state, and closing one frees its place once.
    let state = net.save(StateMode::SaveState);
    net.load(&state, StateMode::SaveState).unwrap();
    for left in [1, 1] {
        assert_eq!(net.close(1), 0);
        assert_eq!(net.http(|http| first_session(http).contexts), left);
    }
}

#[test]
fn a_frame_that_may_be_thrown_away_sends_nothing() {
    let mut net = Net::new("speculation");
    let (listener, address) = listen();
    listener.set_nonblocking(true).unwrap();
    let open = net.open(1, &address);
    speculation::set_active(true);
    assert_eq!(net.state(&open), 1);
    assert!(!speculation::take_abort());
    net.start(&open.session.clone(), 9, &[open.handle], &[]);
    let (sleeps, aborted) = (net.sleeps(), speculation::take_abort());
    speculation::set_active(false);
    assert!(sleeps && aborted);
    assert_eq!(net.http(|http| http.contexts[&1].transfer.state()), state::NOT_STARTED);
    assert!(listener.accept().is_err());
}

#[test]
fn rules_send_requests_elsewhere() {
    let mut net = Net::new("rules");
    let file = net.rig.m.dirs.get(UserPath::SysData).join("http_hle_replace_rules.txt");
    std::fs::write(&file, "(bad\nx\r\n^no\\.where$\r\n127.0.0.2\r\n(.*)\\.test\n(?{1}127.0.0.1:x)\nodd").unwrap();
    // The first one that matches counts, and only for the host.
    let (listener, address) = listen();
    let port = address.split(':').nth(1).unwrap().to_owned();
    let server = std::thread::spawn(move || answer(listener.accept().unwrap().0, b"", OK).0);
    let open = net.open(1, &format!("http://a.test:{port}/a.test"));
    net.begin(&open);
    assert_eq!(net.status(&open), 200);
    assert_eq!(server.join().unwrap(), format!("GET /a.test HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));

    let result =
        |why: ErrorDescription, summary, level| ResultCode::new(why as u32, ErrorModule::HTTP, summary, level).0;
    let exists = result(ErrorDescription::AlreadyExists, ErrorSummary::InvalidArgument, ErrorLevel::Status);
    let bad = result(ErrorDescription::InvalidCombination, ErrorSummary::InvalidArgument, ErrorLevel::Status);
    let missing = result(ErrorDescription::NotFound, ErrorSummary::NotFound, ErrorLevel::Info);
    assert_eq!(net.rule(0xC00, r"^no\.where$", Some("x")), exists);
    assert_eq!(net.rule(0xC00, "a(", Some("x")), bad);
    assert_eq!(net.rule(0xC00, "new", Some("$&er")), 0);
    let written = "^no\\.where$\n127.0.0.2\n(.*)\\.test\n(?{1}127.0.0.1:x)\nnew\n$&er\n";
    assert_eq!(std::fs::read_to_string(&file).unwrap(), written);
    assert_eq!(net.rule(0xC01, r"(.*)\.test", None), 0);
    assert_eq!(net.rule(0xC01, r"(.*)\.test", None), missing);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "^no\\.where$\n127.0.0.2\nnew\n$&er\n");
    let dirs = net.rig.m.dirs.clone();
    let list = Rules::default().list(&dirs).clone();
    assert_eq!(list.apply("a.new.b.new".into()), "a.newer.b.newer");
    assert_eq!(list.apply("no.where".into()), "127.0.0.2");
    assert_eq!(list.apply("other".into()), "other");
}

#[test]
fn client_certificates_and_their_handles() {
    let mut net = Net::new("certs");
    let main = net.main.clone();
    net.http(|http| http.own_cert = None);
    let default = |net: &mut Net, id| net.call(&main, 0x33, &[id], &[]);
    assert_eq!(default(&mut net, 0x41)[1], WRONG_CERT_ID.0);
    assert_eq!(default(&mut net, 0x40)[..3], [header(0x33, 2, 0), 0, 1]);
    // The same again, which takes no second place.
    assert_eq!(default(&mut net, 0x40)[1..3], [0, 1]);
    let buffers = [net.mapped(NAME, b"cert!"), net.mapped(VALUE, b"the key")].concat();
    let reply = net.call(&main, 0x32, &[5, 7], &buffers);
    assert_eq!((&reply[..2], &reply[2..6]), (&[header(0x32, 1, 4), 0][..], &buffers[..]));
    let data = net.http(|http| http.client_certs[&2].data.clone());
    assert_eq!((&data.certificate[..], &data.key[..]), (&b"cert!"[..], &b"the key"[..]));
    let buffers = [net.mapped(NAME, b"c"), net.mapped(VALUE, b"k")].concat();
    assert_eq!(net.call(&main, 0x32, &[1, 1], &buffers)[..2], [header(0x32, 1, 4), TOO_MANY_CLIENT_CERTS.0]);
    assert_eq!(default(&mut net, 0x40)[1], TOO_MANY_CLIENT_CERTS.0);

    let open = net.open(1, "a.b");
    assert_eq!(net.simple(&open, 0x33, &[])[1], NOT_IMPLEMENTED.0);
    assert_eq!(net.simple(&open, 0x29, &[9])[1], WRONG_CERT_HANDLE.0);
    assert_eq!(net.simple(&open, 0x29, &[2])[1], 0);
    assert_eq!(net.simple(&open, 0x29, &[1])[1], CERT_ALREADY_SET.0);
    // Another session cannot close it. Once it is closed there is room for another.
    assert_eq!(net.simple(&open, 0x28, &[1])[1], WRONG_CERT_ID.0);
    assert_eq!(net.call(&open.session, 0x34, &[2], &[])[1], 0);
    assert_eq!(net.http(|http| http.client_certs.len()), 2);
    assert_eq!(net.call(&main, 0x34, &[2], &[])[1], 0);
    assert_eq!(net.simple(&open, 0x29, &[1])[1], 0);
    assert_eq!(net.http(|http| first_session(http).client_certs), 1);
    // Without the files of the console there is no request with its certificate.
    assert_eq!(net.simple(&open, 0x28, &[0x40])[1], 0);
    assert_eq!(net.simple(&open, 9, &[])[1], STATE_ERROR.0);
    assert_eq!(net.state(&open), 1);
}

/// Notes the certificate of the client, and checks that it has the key.
#[derive(Debug)]
struct Asks(Arc<Mutex<Option<Vec<u8>>>>);
impl ClientCertVerifier for Asks {
    fn client_auth_mandatory(&self) -> bool {
        false
    }
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        *self.0.lock() = Some(cert.to_vec());
        Ok(ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let known = provider().signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, signature, &known)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let known = provider().signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, signature, &known)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider().signature_verification_algorithms.supported_schemes()
    }
}
#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}
/// A TLS server that hangs up `hang_ups` times before it answers. Returns the certificate of the client and the head.
fn secure_server(
    version: &'static rustls::SupportedProtocolVersion,
    hang_ups: usize,
    goodbye: bool,
) -> (String, JoinHandle<(Option<Vec<u8>>, String)>) {
    let (listener, address) = listen();
    let seen = Arc::new(Mutex::new(None));
    let config = ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_protocol_versions(&[version])
        .unwrap()
        .with_client_cert_verifier(Arc::new(Asks(seen.clone())))
        .with_single_cert(vec![CERT.into()], PrivateKeyDer::try_from(KEY).unwrap())
        .unwrap();
    let config = Arc::new(config);
    let server = std::thread::spawn(move || {
        let accept = || {
            let connection = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut stream = rustls::StreamOwned::new(connection, listener.accept().unwrap().0);
            let head = read_head(&mut stream);
            (stream, head)
        };
        for _ in 0..hang_ups {
            let (mut stream, _) = accept();
            if goodbye {
                stream.conn.send_close_notify();
            }
            stream.flush().unwrap();
        }
        let (mut stream, head) = accept();
        // The end of the connection is the end of the body.
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nsecret").unwrap();
        if goodbye {
            stream.conn.send_close_notify();
        }
        stream.flush().unwrap();
        (seen.lock().take(), head)
    });
    (address, server)
}

#[test]
fn https_with_and_without_a_certificate() {
    let mut net = Net::new("https");
    let main = net.main.clone();
    // As decrypted: filled up to whole blocks.
    let filled = |data: &[u8]| [data, &[7; 7]].concat();
    let own = Certificate { certificate: filled(CERT), key: filled(KEY) };
    net.http(|http| http.own_cert = Some(own.into()));
    assert_eq!(
        net.http(|http| http.client_certificate().map(|(cert, key)| (cert.len(), key.len()))),
        Some((CERT.len() + 7, KEY.len() + 7))
    );
    for (version, kind, goodbye) in
        [(&rustls::version::TLS12, 0, true), (&rustls::version::TLS12, 1, false), (&rustls::version::TLS13, 2, true)]
    {
        let (address, server) = secure_server(version, 0, goodbye);
        let open = net.open(1, &format!("https://{address}/x"));
        match kind {
            0 => {}
            1 => assert_eq!(net.simple(&open, 0x28, &[0x40])[1], 0),
            _ => {
                let cert = net.call(&main, 0x33, &[0x40], &[])[2];
                assert_eq!(net.simple(&open, 0x29, &[cert])[1], 0);
            }
        }
        net.begin(&open);
        assert_eq!(net.status(&open), 200);
        assert_eq!(net.receive(&open, 32), 0);
        assert_eq!(net.output(7), b"secret\xEE");
        let (seen, head) = server.join().unwrap();
        assert_eq!(seen.as_deref(), (kind != 0).then_some(CERT));
        assert_eq!(head, format!("GET /x HTTP/1.1\r\nHost: {address}\r\n\r\n"));
    }
}

#[test]
fn https_is_tried_twice() {
    let request_to = |(address, server): (String, JoinHandle<_>), certificate| {
        let mut context = Context { url: format!("https://{address}"), method: 1, ..Context::default() };
        let transfer = Arc::new(Transfer::default());
        transfer.start(context.job(rules::List::default(), certificate));
        (transfer.wait_for_response(None).unwrap().status, server)
    };
    let request =
        |hang_ups, certificate| request_to(secure_server(&rustls::version::TLS12, hang_ups, true), certificate);
    let (status, server) = request(1, None);
    assert_eq!(status, 200);
    server.join().unwrap();
    assert_eq!(request(2, None).0, -1);
    // A connection that breaks is not a goodbye: the server may have done what it was asked for.
    assert_eq!(request_to(secure_server(&rustls::version::TLS12, 1, false), None).0, -1);
    // A key that is not the one of the certificate: no connection. One that is no key: no certificate.
    let mut other = CERT.to_vec();
    let modulus = CERT.windows(16).position(|part| part == &KEY[20..36]).unwrap();
    other[modulus] ^= 1;
    let certificate = |certificate: &[u8], key: &[u8]| {
        Some(Arc::new(Certificate { certificate: certificate.into(), key: key.into() }))
    };
    assert_eq!(request(0, certificate(&other, KEY)).0, -1);
    let (status, server) = request(0, certificate(CERT, b"nothing"));
    assert_eq!((status, server.join().unwrap().0), (200, None));
}

/// A RomFS with these files in its root.
fn romfs(files: &[(&str, &[u8])]) -> Vec<u8> {
    const NONE: u32 = u32::MAX;
    const DIRS: u32 = 0x28;
    const FILES: u32 = DIRS + 0x18;
    let (mut table, mut data) = (Vec::new(), Vec::new());
    for (index, (name, content)) in files.iter().enumerate() {
        let start = table.len() as u32;
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let next = start + 0x20 + name.len().next_multiple_of(4) as u32;
        let next = if index + 1 == files.len() { NONE } else { next };
        let words = [0, next, data.len() as u32, 0, content.len() as u32, 0, NONE, name.len() as u32];
        table.extend(words.iter().flat_map(|word| word.to_le_bytes()));
        table.extend(name);
        table.resize(table.len().next_multiple_of(4), 0);
        data.extend(*content);
    }
    let words = [0x28, NONE, 0, DIRS, 0x18, NONE, 0, FILES, table.len() as u32, FILES + table.len() as u32];
    let root = [0, NONE, NONE, 0, NONE, 0];
    let head: Vec<u8> = words.iter().chain(&root).flat_map(|word| word.to_le_bytes()).collect();
    [head, table, data].concat()
}
#[test]
fn the_certificate_of_the_console_is_decrypted() {
    let key = *b"not a real key..";
    let encrypt = |iv: [u8; 16], data: &[u8]| {
        let cipher = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into());
        let mut data = data.to_vec();
        let len = data.len();
        cipher.encrypt_padded_mut::<NoPadding>(&mut data, len).unwrap();
        [&iv[..], &data].concat()
    };
    let (cert, secret) = ([1; 48], [2; 32]);
    let files =
        [("ctr-common-1-cert.bin", encrypt([3; 16], &cert)), ("ctr-common-1-key.bin", encrypt([4; 16], &secret))];
    let image =
        |files: &[(&str, Vec<u8>)]| romfs(&files.iter().map(|(name, data)| (*name, &data[..])).collect::<Vec<_>>());
    let found = certificate_in(&image(&files), &key).unwrap();
    assert_eq!((&found.certificate[..], &found.key[..]), (&cert[..], &secret[..]));
    assert!(certificate_in(&image(&files[..1]), &key).is_none());
    // Nothing behind the vector, and half a block.
    for len in [16, 40] {
        let mut files = files.clone();
        files[1].1.truncate(len);
        assert!(certificate_in(&image(&files), &key).is_none(), "{len}");
    }
    let dirs = UserDirs::new(std::env::temp_dir().join("cal3ds-http-no-such-folder"));
    assert!(console_certificate(&dirs, Some(key)).is_none() && console_certificate(&dirs, None).is_none());
}

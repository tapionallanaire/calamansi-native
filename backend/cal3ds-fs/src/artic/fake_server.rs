// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-artic`: an Artic Base server for tests, also those of the loader in `cal3ds-core`. A closure plays the
//! console. The bytes are those of `artic_base_common.h`; the tests of `cal3ds-net` are about them.

use cal3ds_net::artic::{Parameter, Request};
use parking_lot::Mutex;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;

pub enum Reply {
    /// The result, and the buffers 0, 1 and so on.
    Done(i32, Vec<Vec<u8>>),
    /// The server could not run the method.
    Failed,
    /// It is gone.
    HangUp,
}
impl Reply {
    pub fn value(value: impl bytemuck::Pod) -> Self {
        Self::Done(0, vec![bytemuck::bytes_of(&value).to_vec()])
    }
}

pub struct FakeServer {
    pub address: String,
    seen: Arc<Mutex<Vec<Request>>>,
}

fn take(mut socket: &TcpStream, size: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![0; size];
    socket.read_exact(&mut bytes).ok()?;
    Some(bytes)
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn packet(words: [u32; 4]) -> Vec<u8> {
    let mut out = bytemuck::bytes_of(&words).to_vec();
    out.resize(0x20, 0);
    out
}

impl FakeServer {
    /// For one client. `max_size` is what one request may take, overhead included.
    pub fn start(max_size: usize, mut console: impl FnMut(&Request) -> Reply + Send + 'static) -> Self {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let handler = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = control.local_addr().unwrap().to_string();
        let port = handler.local_addr().unwrap().port();
        let seen = Arc::<Mutex<Vec<Request>>>::default();
        let (send, calls) = mpsc::channel::<(u32, Request, Vec<(usize, u32)>)>();
        let log = seen.clone();
        thread::spawn(move || {
            let Ok((socket, _)) = handler.accept() else { return };
            while let Ok((id, mut request, big)) = calls.recv() {
                for (number, (index, size)) in big.into_iter().enumerate() {
                    if (&socket).write_all(&packet([id, 3, number as u32, size])).is_err() {
                        return;
                    }
                    let data = take(&socket, 0x20).and_then(|_| take(&socket, size as usize));
                    let Some(data) = data else { return };
                    request.parameters[index] = Parameter::Buffer(data);
                }
                log.lock().push(request.clone());
                let answer = match console(&request) {
                    Reply::HangUp => return,
                    Reply::Failed => packet([id, 2, 9, 0]),
                    Reply::Done(result, buffers) => {
                        let mut data = Vec::new();
                        for (number, buffer) in buffers.iter().enumerate() {
                            data.extend(bytemuck::bytes_of(&[number as u32, buffer.len() as u32]));
                            data.extend(buffer);
                        }
                        [packet([id, 0, result as u32, data.len() as u32]), data].concat()
                    }
                };
                if (&socket).write_all(&answer).is_err() {
                    return;
                }
            }
        });
        thread::spawn(move || {
            let Ok((socket, _)) = control.accept() else { return };
            while let Some(header) = take(&socket, 0x28) {
                let name = header[4..0x24].split(|&byte| byte == 0).next().unwrap();
                let mut request = Request::new(std::str::from_utf8(name).unwrap());
                let mut big = Vec::new();
                for index in 0..word(&header, 0x24) as usize {
                    let Some(raw) = take(&socket, 0x20) else { return };
                    let small = usize::from(u16::from_le_bytes([raw[2], raw[3]]));
                    let data = &raw[4..];
                    request.parameters.push(match raw[0] {
                        0 => Parameter::I8(data[0] as i8),
                        1 => Parameter::I16(i16::from_le_bytes([data[0], data[1]])),
                        2 => Parameter::I32(word(data, 0) as i32),
                        3 => Parameter::I64(i64::from_le_bytes(data[..8].try_into().unwrap())),
                        4 => Parameter::Buffer(data[..small].to_vec()),
                        _ => {
                            big.push((index, word(data, 0)));
                            Parameter::Buffer(Vec::new())
                        }
                    });
                }
                let id = word(&header, 0);
                let text = match &request.method[..] {
                    "$VERSION" => "2".to_owned(),
                    "$MAXSIZE" => max_size.to_string(),
                    "$MAXPARAM" => "10".into(),
                    "$PORTS" => port.to_string(),
                    "$READY" => "1".into(),
                    "$PING" | "$STOP" => String::new(),
                    _ => {
                        let _ = send.send((id, request, big));
                        continue;
                    }
                };
                let mut reply = [&id.to_le_bytes()[..], text.as_bytes()].concat();
                reply.resize(0x20, 0);
                if (&socket).write_all(&reply).is_err() {
                    return;
                }
            }
        });
        Self { address, seen }
    }

    /// What came since the last call.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut *self.seen.lock())
    }
    pub fn take_methods(&self) -> Vec<String> {
        self.take_requests().into_iter().map(|request| request.method).collect()
    }
}

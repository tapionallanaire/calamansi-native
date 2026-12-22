// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-rpc`: the packets. All numbers are little endian.
// Ported from azahar-rf src/core/rpc/packet.h and rpc_server.cpp. Copyright Citra / Azahar Emulator Project contributors.
//!
//! A request and its reply start with version, id, type and size of the data, 32 bits each. What is wrong with a request
//! is not told: the reply has no data then.

use cal3ds_kernel::perf::PerfResults;
use std::net::SocketAddr;

pub const VERSION: u32 = 2;
pub const HEADER_SIZE: usize = 16;
pub const MAX_DATA: usize = 32 * 1024;

/// The header of a request, and who sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub version: u32,
    pub id: u32,
    pub kind: u32,
    pub from: SocketAddr,
}

/// What a client can ask for.
#[derive(Clone, Debug, PartialEq)]
pub enum Packet {
    ReadMemory {
        addr: u32,
        len: u32,
    },
    WriteMemory {
        addr: u32,
        data: Vec<u8>,
    },
    ProcessList {
        start: u32,
        max: u32,
    },
    GetProcess,
    SetProcess(u32),
    /// Scale 0 is the resolution that is drawn in. For the flags see [`screenshot_flag`].
    TakeScreenshot {
        scale: u32,
        flags: u32,
    },
    ReadScreenshot {
        offset: u32,
        len: u32,
    },
    /// 0: the figures the host asked for last. 1: those since then.
    PerfStats {
        mode: u32,
    },
    FreeCamera {
        matrix: [f32; 16],
        skip_2d: bool,
    },
    State {
        load: bool,
        slot: u32,
    },
    SetInput(InputInfo),
}

/// Held besides what the player does, until the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputInfo {
    /// As in the pad state of the console: A is bit 0, ZR bit 15.
    pub buttons: u32,
    pub home: bool,
    pub power: bool,
    /// Pixel of the bottom screen.
    pub touch: Option<[u16; 2]>,
    /// In units of the console, -0x9A to 0x9A.
    pub circle_pad: Option<[i16; 2]>,
}

pub mod screenshot_flag {
    pub const SECONDARY_WINDOW: u32 = 1 << 0;
    /// Pixels of three bytes instead of a PNG file.
    pub const RAW_RGB: u32 = 1 << 1;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ScreenshotResult {
    Success = 0,
    /// The renderer cannot take such a picture.
    Unsupported = 1,
    Busy = 2,
    /// No frame came in time.
    Timeout = 3,
    EncodeFailed = 4,
    InvalidArgument = 5,
}

impl ScreenshotResult {
    /// The reply to [`Packet::TakeScreenshot`].
    pub fn info(self, width: u32, height: u32, data_size: u32) -> Vec<u8> {
        [self as u32, width, height, data_size].map(u32::to_le_bytes).concat()
    }
}

impl Envelope {
    /// `None` if the size in the header is not that of the data.
    pub fn read(datagram: &[u8], from: SocketAddr) -> Option<(Self, &[u8])> {
        let (header, data) = datagram.split_at_checked(HEADER_SIZE)?;
        let [version, id, kind, size] = [0, 1, 2, 3].map(|index| word(header, index));
        (size as usize == data.len()).then_some((Self { version, id, kind, from }, data))
    }

    pub fn reply(&self, data: &[u8]) -> Vec<u8> {
        let header = [self.version, self.id, self.kind, data.len() as u32].map(u32::to_le_bytes);
        [header.as_flattened(), data].concat()
    }

    /// `None` if it is nothing that can be asked for.
    pub fn packet(&self, data: &[u8]) -> Option<Packet> {
        if self.version != VERSION || data.len() < 8 {
            return None;
        }
        let (first, second) = (word(data, 0), word(data, 1));
        let is_size = |len: u32| (1..=MAX_DATA as u32).contains(&len);
        Some(match self.kind {
            1 if is_size(second) => Packet::ReadMemory { addr: first, len: second },
            2 if second > 0 => Packet::WriteMemory { addr: first, data: data[8..].get(..second as usize)?.to_vec() },
            3 => Packet::ProcessList { start: first, max: second },
            4 if first == 0 => Packet::GetProcess,
            4 => Packet::SetProcess(second),
            5 => Packet::TakeScreenshot { scale: first, flags: second },
            6 if is_size(second) => Packet::ReadScreenshot { offset: first, len: second },
            7 => Packet::PerfStats { mode: first },
            // The second word is reserved.
            8 if data.len() >= 8 + 64 => Packet::FreeCamera {
                matrix: std::array::from_fn(|index| f32::from_bits(word(data, 2 + index))),
                skip_2d: first & 1 != 0,
            },
            9 | 10 => Packet::State { load: self.kind == 10, slot: first },
            11 if data.len() >= 16 => {
                let half = |index: usize| u16::from_le_bytes([data[index * 2], data[index * 2 + 1]]);
                let flag = |bit: u32| second & 1 << bit != 0;
                Packet::SetInput(InputInfo {
                    buttons: first,
                    home: flag(0),
                    power: flag(1),
                    touch: flag(2).then(|| [half(4), half(5)]),
                    circle_pad: flag(3).then(|| [half(6) as i16, half(7) as i16]),
                })
            }
            _ => return None,
        })
    }
}

fn word(data: &[u8], index: usize) -> u32 {
    u32::from_le_bytes(data.as_chunks().0[index])
}

/// The reply to [`Packet::PerfStats`]: seconds, and rates per second.
pub fn perf_info(results: &PerfResults) -> Vec<u8> {
    let numbers = [
        results.system_fps,
        results.game_fps,
        results.time_vblank_interval,
        results.time_svc,
        results.time_ipc,
        results.time_gpu,
        results.time_swap,
        results.time_remaining,
        results.emulation_speed,
        results.artic_transmitted,
    ];
    [numbers.map(f64::to_le_bytes).as_flattened(), &results.artic_events.to_le_bytes()].concat()
}

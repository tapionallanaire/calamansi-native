// SPDX-License-Identifier: GPL-3.0-or-later
//! Offsets and numbers are written out here, not taken from the module.

use super::user::{PacketBuffer, crc8, wrap};
use super::*;
use crate::services::testing::Rig;
use cal3ds_api::StateMode;
use cal3ds_api::host::{Host, HostEvent};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{copy_handles, header, move_handles, static_buffer};
use cal3ds_kernel::objects::Event;
use cal3ds_net::artic::{Callbacks, Client};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::time::{Duration, Instant};

const MS: i64 = 1_000_000;

#[derive(Default)]
struct TestHost(Mutex<InputState>);
impl Host for TestHost {
    fn input(&self) -> InputState {
        *self.0.lock()
    }
    fn event(&self, _: HostEvent) {}
}

struct Console {
    rig: Rig,
    host: Arc<TestHost>,
    session: KRef,
}

impl Console {
    fn new(service: &str) -> Self {
        let mut rig = Rig::new();
        let host = Arc::new(TestHost::default());
        rig.m.host = host.clone();
        install::<Hid>(&mut rig.m);
        install::<Ir>(&mut rig.m);
        let session = rig.connect(service).unwrap();
        Self { rig, host, session }
    }
    fn hold(&self, buttons: u32, c_stick: [f32; 2]) {
        *self.host.0.lock() = InputState { buttons, c_stick, ..InputState::default() };
    }
    fn ir<R>(&mut self, f: impl FnOnce(&mut Ir, &mut Machine) -> R) -> R {
        self.rig.m.with::<Ir, _>(f).unwrap()
    }
    /// The result of a command that answers with nothing else.
    fn call(&mut self, id: u16, command: &[u32]) -> u32 {
        let reply = self.rig.call(&self.session, command);
        assert_eq!(reply[0], header(id, 1, 0));
        reply[1]
    }
    fn read(&self, memory: &KRef) -> Vec<u8> {
        let mut out = vec![0; 0x1000];
        self.rig.m.kernel.read_shared(memory.id(), 0, &mut out);
        out
    }
    fn signalled(&mut self, which: impl Fn(&Ir) -> &KRef) -> bool {
        self.ir(|ir, m| {
            let id = which(ir).id();
            let on = m.kernel.get::<Event>(id).unwrap().signalled;
            m.kernel.clear(id);
            on
        })
    }
    /// `InitializeIrNopShared` with `count` packets in `size` bytes.
    fn share(&mut self, size: u32, count: u32) -> KRef {
        let rw = perm::READ | perm::WRITE;
        let kernel = &mut self.rig.m.kernel;
        let memory = kernel.create_shared_memory(None, 0x1000, rw, rw, VAddr(0), RegionId::Base, "test").unwrap();
        kernel.write_shared(memory.id(), 0, &[0xEE; 0x40]);
        let handle = self.rig.give(&memory);
        let command = [header(0x18, 6, 2), 0x1000, size, count, 0x100, 4, 4, copy_handles(1), handle];
        assert_eq!(self.call(0x18, &command), 0);
        memory
    }
    fn send(&mut self, data: &[u8]) -> u32 {
        let (space, at) = (self.rig.space(), self.rig.memory());
        space.write_block(at, data);
        let size = data.len() as u32;
        self.call(0x0D, &[header(0x0D, 1, 2), size, static_buffer(size, 0), at.0])
    }
    /// Kernel, time and `ir`, as a checkpoint has them.
    fn save(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        let mut w = StateWriter::new(&mut state, StateMode::RunAhead);
        self.rig.m.kernel.save(&mut w);
        self.rig.m.timing.save(&mut w);
        self.ir(|ir, _| ir.save(&mut w));
        state
    }
    fn load(&mut self, state: &[u8]) -> Result<(), StateError> {
        let mut r = StateReader::new(state, StateMode::RunAhead);
        self.rig.m.kernel.load(&mut r)?;
        self.rig.m.timing.load(&mut r)?;
        self.ir(|ir, _| ir.load(&mut r))
    }
}

fn u32_at(memory: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(memory[at..at + 4].try_into().unwrap())
}
fn i64_at(memory: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(memory[at..at + 8].try_into().unwrap())
}
/// Position of the C-stick in entry `index`.
fn stick_at(memory: &[u8], index: usize) -> [i16; 2] {
    [0, 2].map(|at| i16::from_le_bytes(memory[0x18 + 16 * index + 12 + at..][..2].try_into().unwrap()))
}
/// The same as [`user::PacketBuffer`] from the side of the game: takes the packets out.
fn take_packets(memory: &[u8], max_count: usize, size: usize) -> Vec<Vec<u8>> {
    let [begin, _, count] = [0x10, 0x14, 0x18].map(|at| u32_at(memory, at) as usize);
    let data = 0x20 + 8 * max_count;
    let packet = |index: usize| {
        let entry = 0x20 + 8 * ((begin + index) % max_count);
        let (at, len) = (u32_at(memory, entry) as usize, u32_at(memory, entry + 4) as usize);
        (0..len).map(|byte| memory[data + (at + byte) % (size - 8 * max_count)]).collect()
    };
    (0..count).map(packet).collect()
}

#[test]
fn checksums() {
    assert_eq!(crc8(b"123456789"), 0xF4);
    // The calibration has one for each 15 bytes.
    let Some(extra_hid::Command::Answer(answer)) = extra_hid::understand(&[2, 0, 0, 0, 0x40, 0]) else { panic!() };
    for part in answer[5..].chunks(16) {
        assert_eq!(crc8(&part[..15]), part[15]);
    }
    // Over a packet with its checksum it is 0.
    for size in [0, 1, 0x3F, 0x40, 0x1234] {
        let packet = wrap(&vec![0x5A; size], 7);
        assert_eq!(crc8(&packet), 0);
        let head =
            if size < 0x40 { vec![0xA5, 7, size as u8] } else { vec![0xA5, 7, 0x40 | (size >> 8) as u8, size as u8] };
        assert_eq!((&packet[..head.len()], packet.len()), (&head[..], head.len() + size + 1));
    }
}

#[test]
fn state_of_the_circle_pad_pro() {
    // Two fields of 12 bits, then the battery and buttons that are not held.
    assert_eq!(extra_hid::state([0.0, 0.0], false, false), [0x10, 0x00, 0x08, 0x80, 0xFF, 0]);
    assert_eq!(extra_hid::state([1.0, -1.0], true, false), [0x10, 0xFF, 0x1F, 0x00, 0xDF, 0]);
    assert_eq!(extra_hid::state([-0.5, 0.25], false, true), [0x10, 0x00, 0xF4, 0x9F, 0xBF, 0]);
    // More than there is stays at the end.
    assert_eq!(extra_hid::state([1.1, -1.1], true, true), [0x10, 0xFF, 0x0F, 0x00, 0x9F, 0]);
}

#[test]
fn calibration_by_parts() {
    use extra_hid::{Command, understand};
    let Some(Command::Answer(all)) = understand(&[2, 9, 0, 0, 0x40, 0]) else { panic!() };
    assert_eq!((all.len(), &all[..5]), (69, &[0x11, 0, 0, 0x40, 0][..]));
    // Goes by 16 bytes, but repeats the request.
    let Some(Command::Answer(part)) = understand(&[2, 0, 0x1F, 0, 0x2F, 0]) else { panic!() };
    assert_eq!((&part[..5], &part[5..]), (&[0x11, 0x1F, 0, 0x2F, 0][..], &all[5 + 0x10..5 + 0x30]));
    assert_eq!(understand(&[2, 0, 0x40, 0, 0x0F, 0]), Some(Command::Answer(vec![0x11, 0x40, 0, 0x0F, 0])));
    assert_eq!(understand(&[2, 0, 0x10, 0, 0x40, 0]), None);
    assert_eq!(understand(&[2, 0, 0xF0, 0xFF, 0xF0, 0xFF]), None);
    assert_eq!(understand(&[1, 8, 3]), Some(Command::Poll { period: 8 }));
    for wrong in [&[][..], &[1], &[1, 2], &[1, 2, 3, 4], &[2, 0, 0, 0, 0], &[3, 0, 0], &[0x10]] {
        assert_eq!(understand(wrong), None);
    }
}

#[test]
fn packets_go_round_as_in_a_plain_queue() {
    let mut console = Console::new("ir:USER");
    for (max_count, size) in [(4, 32 + 50), (7, 56 + 33), (1, 8 + 10)] {
        let memory = console.share(size, max_count);
        let kernel = &console.rig.m.kernel;
        let mut buffer = PacketBuffer::new(size, max_count);
        let mut queue = VecDeque::<Vec<u8>>::new();
        let (mut random, mut full) = (1u32, 0);
        for step in 0..2000 {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let value = random >> 16;
            if value & 1 == 0 {
                let packet: Vec<u8> = (0..value / 2 % 20 + 1).map(|byte| (byte + step) as u8).collect();
                let used: usize = queue.iter().map(Vec::len).sum();
                let room = (size - 8 * max_count) as usize;
                // It never fills up to the last byte, except with the only packet.
                let fits = queue.len() < max_count as usize
                    && if queue.is_empty() {
                        packet.len() <= room
                    } else {
                        used + packet.len() <= room && used != room
                    };
                assert_eq!(buffer.put(kernel, memory.id(), &packet), fits);
                if fits {
                    queue.push_back(packet);
                } else {
                    full += 1;
                }
            } else {
                let count = value / 2 % 3;
                let enough = count as usize <= queue.len();
                assert_eq!(buffer.release(kernel, memory.id(), count), enough);
                if enough {
                    queue.drain(..count as usize);
                }
            }
            let taken = take_packets(&console.read(&memory), max_count as usize, size as usize);
            assert_eq!(taken, Vec::from(queue.clone()));
        }
        assert!(full > 50, "{full}");
        // Behind the buffer nothing was written.
        assert!(console.read(&memory)[0x40.max(0x20 + size as usize)..].iter().all(|byte| *byte == 0));
    }
}

#[test]
fn a_buffer_that_makes_no_sense() {
    let mut console = Console::new("ir:USER");
    for (size, count) in [(0, 0), (0x100, 0), (0, 4), (0x10, 0x4000_0000), (u32::MAX, u32::MAX), (8, 1)] {
        console.share(size, count);
        assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
        for _ in 0..3 {
            assert_eq!(console.send(&[2, 0, 0, 0, 0x40, 0]), 0);
        }
        assert_eq!(console.call(0x19, &[header(0x19, 1, 0), 0]), 0);
    }
    // A handle that is none.
    let command = [header(0x18, 6, 2), 0x1000, 0x100, 4, 0x100, 4, 4, copy_handles(1), 0];
    assert_ne!(console.call(0x18, &command), 0);
}

#[test]
fn a_game_with_a_circle_pad_pro() {
    let mut console = Console::new("ir:USER");
    let events = [0x0A, 0x0B, 0x0C].map(|id| {
        let reply = console.rig.call(&console.session, &[header(id, 0, 0)]);
        assert_eq!(reply[..3], [header(id, 1, 2), 0, copy_handles(1)]);
        console.rig.m.kernel.resolve(console.rig.process, reply[3]).unwrap().id()
    });
    let own = console.ir(|ir, _| {
        let user = &ir.user;
        [&user.receive_signal, &user.send_signal, &user.status_signal].map(KRef::id)
    });
    assert_eq!(events, own);

    let (count, size) = (6, 0x100);
    let memory = console.share(size, count);
    let header_of = |console: &Console| console.read(&memory)[..0x20].to_vec();
    let mut expected = vec![0; 0x20];
    expected[14] = 1;
    assert_eq!(header_of(&console), expected);

    // Nothing goes out before there is a connection: 13, module 67, invalid state, status.
    assert_eq!(console.send(&[1, 10, 0]), 13 | 67 << 10 | 5 << 21 | 25 << 27);
    assert!(!console.signalled(|ir| &ir.user.send_signal));

    assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
    (expected[8], expected[10], expected[12]) = (2, 2, 1);
    assert_eq!(header_of(&console), expected);
    assert!(console.signalled(|ir| &ir.user.status_signal));

    // The game may give the network a number.
    console.rig.m.kernel.write_shared(memory.id(), 13, &[0x42]);
    assert_eq!(console.send(&[2, 1, 0, 0, 0x40, 0]), 0);
    assert!(console.signalled(|ir| &ir.user.send_signal) && console.signalled(|ir| &ir.user.receive_signal));
    let packets = |console: &Console| take_packets(&console.read(&memory), count as usize, size as usize);
    let calibration = packets(&console).remove(0);
    assert_eq!((&calibration[..5], calibration.len()), (&[0xA5, 0x42, 0x40, 69, 0x11][..], 4 + 69 + 1));
    assert_eq!(console.call(0x19, &[header(0x19, 1, 0), 1]), 0);
    // No data: 1007, not found.
    assert_eq!(console.call(0x19, &[header(0x19, 1, 0), 1]), 1007 | 67 << 10 | 4 << 21 | 25 << 27);

    // Three reports in 35 ms, and a new period counts at once.
    console.hold(button::ZL, [1.0, -1.0]);
    assert_eq!(console.send(&[1, 10, 0]), 0);
    console.rig.reply_after(35 * MS);
    let report = wrap(&[0x10, 0xFF, 0x1F, 0x00, 0xDF, 0], 0x42);
    assert_eq!(packets(&console), vec![report.clone(); 3]);
    assert!(console.signalled(|ir| &ir.user.receive_signal));
    assert_eq!(console.call(0x19, &[header(0x19, 1, 0), 3]), 0);
    assert_eq!(console.send(&[1, 2, 0]), 0);
    console.rig.reply_after(11 * MS);
    assert_eq!(packets(&console).len(), 5);
    // The list is full after one more.
    console.rig.reply_after(9 * MS);
    assert_eq!(packets(&console).len(), 6);
    assert_eq!(console.call(0x19, &[header(0x19, 1, 0), 6]), 0);

    assert_eq!(console.call(0x09, &[header(0x09, 0, 0)]), 0);
    let after = console.read(&memory);
    assert_eq!((after[8], after[10], after[12]), (0, 2, 0));
    assert!(console.signalled(|ir| &ir.user.status_signal));
    console.signalled(|ir| &ir.user.receive_signal);
    console.rig.reply_after(20 * MS);
    assert!(packets(&console).is_empty() && !console.signalled(|ir| &ir.user.receive_signal));
    // Without a connection there is nothing to tell.
    assert_eq!(console.call(0x09, &[header(0x09, 0, 0)]), 0);
    assert!(!console.signalled(|ir| &ir.user.status_signal));
}

/// `hid` keeps a short press of ZL or ZR until `ir` asks for it, which may be never before the game looks for the device.
#[test]
fn an_old_press_is_not_in_the_first_report() {
    let mut console = Console::new("ir:USER");
    let press = |console: &mut Console| {
        console.hold(button::ZL, [0.0, 0.0]);
        console.rig.m.with::<Hid, _>(|hid, m| hid.read_host(m, 0));
        console.hold(0, [0.0, 0.0]);
    };
    press(&mut console);
    let memory = console.share(0x100, 6);
    assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
    assert_eq!(console.send(&[1, 5, 0]), 0);
    console.rig.reply_after(6 * MS);
    // From now on it counts, also if only the period changes.
    press(&mut console);
    assert_eq!(console.send(&[1, 5, 0]), 0);
    console.rig.reply_after(11 * MS);
    let reports = take_packets(&console.read(&memory), 6, 0x100);
    let buttons: Vec<u8> = reports.iter().map(|report| report[7]).collect();
    assert_eq!(buttons, [0xFF, 0xDF, 0xFF]);
}

#[test]
fn finalize_ends_the_reports() {
    let mut console = Console::new("ir:USER");
    let memory = console.share(0x100, 6);
    assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
    // With a period of 0 the C++ hangs.
    assert_eq!(console.send(&[1, 0, 0]), 0);
    console.rig.reply_after(2 * MS + MS / 2);
    assert_eq!(u32_at(&console.read(&memory), 0x18), 2);
    assert_eq!(console.call(0x02, &[header(0x02, 0, 0)]), 0);
    let before = console.read(&memory);
    console.rig.reply_after(5 * MS);
    assert_eq!(console.read(&memory), before);
    // Commands out of order do nothing to the memory.
    for (id, arguments) in [(0x06, &[1][..]), (0x09, &[]), (0x02, &[])] {
        assert_eq!(console.call(id, &[&[header(id, arguments.len() as u32, 0)], arguments].concat()), 0);
    }
    assert_eq!(console.read(&memory), before);
}

/// One Piece Unlimited World Red and Dragon Quest VIII try again for ever if the event says each time that something
/// changed.
#[test]
fn no_device_is_told_without_an_event() {
    let mut console = Console::new("ir:USER");
    let memory = console.share(0x100, 6);
    for _ in 0..5 {
        assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 2]), 0);
        let header = console.read(&memory);
        assert_eq!((header[8], header[9], header[10], header[12]), (1, 2, 0, 0));
        assert!(!console.signalled(|ir| &ir.user.status_signal));
    }
    assert_ne!(console.send(&[1, 10, 0]), 0);
}

#[test]
fn ir_u_answers_without_doing_anything() {
    let mut console = Console::new("ir:u");
    for id in 1..=0x12 {
        assert_eq!(console.call(id, &[header(id, 0, 0)]), 0);
    }
}

#[test]
fn zl_zr_and_c_stick() {
    let mut console = Console::new("ir:rst");
    let reply = console.rig.call(&console.session, &[header(1, 0, 0)]);
    assert_eq!(reply[..3], [header(1, 1, 3), 0, move_handles(2)]);
    let [memory, signal] =
        [3, 4].map(|at| console.rig.m.kernel.resolve(console.rig.process, reply[at]).unwrap().clone());
    assert_eq!(console.ir(|ir, _| [ir.memory.id(), ir.update_signal.id()]), [memory.id(), signal.id()]);

    // Held before `Initialize`, then let go: not seen.
    console.hold(button::ZR, [0.0, 0.0]);
    console.rig.m.with::<Hid, _>(|hid, m| hid.read_host(m, 0));
    console.hold(0, [0.0, 0.0]);
    assert_eq!(console.call(2, &[header(2, 2, 0), 10, 0]), 0);
    console.rig.reply_after(10 * MS);
    let block = console.read(&memory);
    assert_eq!((u32_at(&block, 0x10), &block[0x18..0x28]), (0, &[0; 16][..]));
    assert!(i64_at(&block, 0) > 0 && i64_at(&block, 8) == 0);
    assert!(console.signalled(|ir| &ir.update_signal));

    // Cut off, not rounded: 0.7 of 156 is 109.2, 0.9 of it 140.4.
    let steps = [
        (button::ZL | button::A, [0.7, -0.9], 1 << 14 | 1 << 24 | 1 << 27, [109, -140]),
        (button::ZR, [-1.0, 0.0], 1 << 15 | 1 << 25, [-156, 0]),
        (0, [0.0, 0.999], 1 << 26, [0, 155]),
        // In the middle there is no direction.
        (0, [0.25, 0.0], 0, [39, 0]),
    ];
    let mut old = 0;
    for (step, (buttons, c_stick, state, position)) in steps.into_iter().enumerate() {
        console.hold(buttons, c_stick);
        console.rig.reply_after(10 * MS);
        let (block, index) = (console.read(&memory), step + 1);
        let entry = [0, 4, 8].map(|at| u32_at(&block, 0x18 + 16 * index + at));
        assert_eq!((u32_at(&block, 0x10), entry), (index as u32, [state, state & !old, old & !state]));
        assert_eq!(stick_at(&block, index), position);
        old = state;
    }
    let first = i64_at(&console.read(&memory), 0);
    console.rig.reply_after(40 * MS);
    let block = console.read(&memory);
    assert_eq!((u32_at(&block, 0x10), i64_at(&block, 8)), (0, first));
    // Eight periods of 10 ms.
    assert_eq!(i64_at(&block, 0) - first, 8 * (268_111_856 / 100));

    assert_eq!(console.call(3, &[header(3, 0, 0)]), 0);
    let block = console.read(&memory);
    console.rig.reply_after(30 * MS);
    assert_eq!(console.read(&memory), block);

    // Raw: no directions. The ring starts at 0 again, and the changes are those since the newest entry.
    console.hold(button::ZL, [1.0, 1.0]);
    assert_eq!(console.call(2, &[header(2, 2, 0), 4, 1]), 0);
    console.hold(button::ZL, [1.0, 1.0]);
    console.rig.reply_after(4 * MS);
    let block = console.read(&memory);
    assert_eq!((u32_at(&block, 0x10), u32_at(&block, 0x18), stick_at(&block, 0)), (0, 1 << 14, [156, 156]));
    assert!(block[0x98..].iter().all(|byte| *byte == 0));
}

#[test]
fn a_rollback_gives_the_same_again() {
    for service in ["ir:rst", "ir:USER"] {
        let mut console = Console::new(service);
        let memory = if service == "ir:rst" {
            assert_eq!(console.call(2, &[header(2, 2, 0), 5, 0]), 0);
            console.ir(|ir, _| ir.memory.clone())
        } else {
            let memory = console.share(0x200, 20);
            assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
            assert_eq!(console.send(&[1, 5, 0]), 0);
            memory
        };
        console.hold(button::ZR, [0.1, 0.2]);
        console.rig.reply_after(12 * MS);

        console.hold(button::ZL | button::A, [0.6, -0.3]);
        let sample = console.ir(|ir, m| ir.sample(m));
        assert_eq!((sample.buttons, sample.c_stick), (button::ZL, [0.6, -0.3]));
        let (state, before) = (console.save(), console.read(&memory));
        let mut runs = Vec::new();
        for noise in [button::ZR, 0] {
            console.load(&state).unwrap();
            console.rig.m.kernel.write_shared(memory.id(), 0, &before);
            console.ir(|ir, _| ir.freeze(Some(sample)));
            console.hold(noise, [-1.0, 1.0]);
            console.rig.reply_after(33 * MS);
            runs.push(console.read(&memory));
        }
        // As if the player had held it.
        console.load(&state).unwrap();
        console.rig.m.kernel.write_shared(memory.id(), 0, &before);
        console.ir(|ir, m| {
            ir.freeze(None);
            read_host(m);
        });
        console.hold(sample.buttons, sample.c_stick);
        console.rig.reply_after(33 * MS);
        runs.push(console.read(&memory));
        assert_ne!(runs[0], before);
        assert!(runs[0] == runs[1] && runs[0] == runs[2], "{service}");
    }
}

#[test]
fn a_damaged_state_is_refused() {
    let mut console = Console::new("ir:rst");
    console.ir(|ir, _| ir.next = 8);
    let state = console.save();
    assert!(matches!(console.load(&state), Err(StateError::Invalid(_))));
    assert_eq!(console.load(&state[..state.len() - 1]), Err(StateError::Truncated));
}

/// A console at the other end that only knows the controller. Gives its address and the socket for the packets.
fn artic_console() -> (String, UdpSocket) {
    let [control, handler] = [0; 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = control.local_addr().unwrap().to_string();
    let (port, udp_port) = (handler.local_addr().unwrap().port(), i32::from(udp.local_addr().unwrap().port()));
    std::thread::spawn(move || {
        let (mut control, mut calls) = (control.accept().unwrap().0, None);
        let mut request = [0; 0x28];
        while control.read_exact(&mut request).is_ok() {
            let mut reply = request[..4].to_vec();
            let text = match &request[4..14] {
                b"$VERSION\0\0" => "2",
                b"$MAXSIZE\0\0" => "4096",
                b"$MAXPARAM\0" => "6",
                b"$PORTS\0\0\0\0" => &port.to_string(),
                b"$READY\0\0\0\0" => "1",
                name if name[0] == b'$' => "",
                _ => {
                    // No error, and one buffer of four bytes.
                    [0i32, 0, 12].iter().for_each(|word| reply.extend(word.to_le_bytes()));
                    reply.resize(0x20, 0);
                    [0, 4, udp_port].iter().for_each(|word| reply.extend(word.to_le_bytes()));
                    calls.get_or_insert_with(|| handler.accept().unwrap().0).write_all(&reply).unwrap();
                    continue;
                }
            };
            reply.extend(text.as_bytes());
            reply.resize(0x20, 0);
            control.write_all(&reply).unwrap();
        }
    });
    (address, udp)
}

#[test]
fn a_console_as_controller() {
    let (address, udp) = artic_console();
    let client = Client::connect(&address, Callbacks::default()).unwrap();
    let mut console = Console::new("ir:rst");
    // Without a packet the host counts.
    console.rig.m.with::<Hid, _>(|hid, m| hid.use_artic_client(m, &client)).unwrap();
    let controller = console.ir(|ir, _| ir.controller.clone()).unwrap();
    let (_, to) = udp.recv_from(&mut [0; 4]).unwrap();
    // ZL, C-stick left (which does not fit the position), and bits of `hid`.
    let data =
        ControllerData { index: 1, pad: 1 | 1 << 14 | 1 << 25 | 1 << 28, c_stick: [90, -7], ..Zeroable::zeroed() };
    udp.send_to(bytemuck::bytes_of(&data), to).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while controller.stream.last_packet() != bytemuck::bytes_of(&data) || controller.data().is_none() {
        assert!(Instant::now() < end, "the packet does not arrive");
        std::thread::sleep(Duration::from_millis(1));
    }

    console.hold(button::ZR, [-1.0, 1.0]);
    assert_eq!(console.call(2, &[header(2, 2, 0), 5, 0]), 0);
    console.rig.reply_after(5 * MS);
    let memory = console.ir(|ir, _| ir.memory.clone());
    let block = console.read(&memory);
    assert_eq!((u32_at(&block, 0x18), stick_at(&block, 0)), (1 << 14 | 1 << 25, [90, -7]));

    let sample = console.ir(|ir, m| ir.sample(m));
    assert_eq!(sample.buttons, button::ZL);
    // What Run-Ahead keeps gives the same position. The direction follows it then, as in the C++.
    console.ir(|ir, _| ir.freeze(Some(sample)));
    console.rig.reply_after(5 * MS);
    let block = console.read(&memory);
    assert_eq!((u32_at(&block, 0x28), stick_at(&block, 1)), (1 << 14 | 1 << 24, [90, -7]));
    console.ir(|ir, _| ir.freeze(None));

    console.session = console.rig.connect("ir:USER").unwrap();
    let memory = console.share(0x100, 6);
    assert_eq!(console.call(0x06, &[header(0x06, 1, 0), 1]), 0);
    assert_eq!(console.send(&[1, 5, 0]), 0);
    console.rig.reply_after(5 * MS);
    // 90 / 156 * 2047 + 2048 is 3228.96, and with -7 it is 1956.15.
    let report = &take_packets(&console.read(&memory), 6, 0x100)[0][3..9];
    assert_eq!(report, [0x10, 0x9C, 0x4C, 0x7A, 0xDF, 0]);
    client.stop();
}

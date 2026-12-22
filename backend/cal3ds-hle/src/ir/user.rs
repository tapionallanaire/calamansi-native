// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ir-mic`: `ir:USER`, over which a game talks to the Circle Pad Pro.
//!
//! What the device sends lies in memory that the game shares. It has a header, then where the packets are, then the
//! packets. The game reads them there and says how many it is through with. Behind that is a buffer for what the game
//! sends; games do not look into it, so nothing writes it.

use super::extra_hid::{self, Command};
use super::{C_STICK_MAX, Ir, ZL, ZR, period, read_host};
use crate::movie::Movie;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::host::button;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, StateError, StateReader,
    StateWriter,
};
use cal3ds_kernel::errors::INVALID_HANDLE;
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::SharedMemory;
use cal3ds_kernel::timing::EventId;
use cal3ds_kernel::{Kernel, Machine};

const NOT_CONNECTED: ResultCode = ResultCode::new(13, ErrorModule::IR, ErrorSummary::InvalidState, ErrorLevel::Status);
const NO_DATA: ResultCode =
    ResultCode::new(ErrorDescription::NoData as u32, ErrorModule::IR, ErrorSummary::NotFound, ErrorLevel::Status);

// The header of the shared memory: the results of the last receiving and sending, then these bytes. What the values
// mean is not known.
const HEADER_SIZE: usize = 16;
const CONNECTION_STATUS: u32 = 8;
const TRYING_TO_CONNECT: u32 = 9;
const CONNECTION_ROLE: u32 = 10;
const CONNECTED: u32 = 12;
const NETWORK_ID: u32 = 13;
const INITIALIZED: u32 = 14;
/// Behind it: first and next free entry of the list of packets, how many there are, and an unknown word.
const PACKET_COUNTS: u32 = 0x10;
/// The list of packets. Their data is behind it.
const PACKETS: u32 = 0x20;

/// Packets that the game has not released yet. Both the list and the data go round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub(super) struct PacketBuffer {
    begin: u32,
    end: u32,
    count: u32,
    max_count: u32,
    max_data: u32,
}

impl PacketBuffer {
    /// `size` is that of the list and the data. A game can say anything here: the numbers wrap as in the C++, and what is
    /// past the end of the memory is not written.
    pub(super) fn new(size: u32, max_count: u32) -> Self {
        Self { max_count, max_data: size.wrapping_sub(max_count.wrapping_mul(8)), ..Self::default() }
    }
    fn write_counts(&self, kernel: &Kernel, memory: ObjId) {
        kernel.write_shared(memory, PACKET_COUNTS, bytemuck::bytes_of(&[self.begin, self.end, self.count, 0]));
    }
    fn entry(index: u32) -> u32 {
        PACKETS.wrapping_add(index.wrapping_mul(8))
    }
    /// Offset and size of a packet.
    fn packet(kernel: &Kernel, memory: ObjId, index: u32) -> [u32; 2] {
        let mut entry = [0; 2];
        kernel.read_shared(memory, Self::entry(index), bytemuck::bytes_of_mut(&mut entry));
        entry
    }
    /// `false` if there is no room.
    pub(super) fn put(&mut self, kernel: &Kernel, memory: ObjId, packet: &[u8]) -> bool {
        let len = packet.len() as u32;
        if self.count >= self.max_count || len > self.max_data {
            return false;
        }
        let mut start = 0;
        if self.count != 0 {
            // The game can write there too, so the numbers need not make sense.
            let [first, _] = Self::packet(kernel, memory, self.begin);
            let last = self.end.wrapping_add(self.max_count).wrapping_sub(1) % self.max_count;
            let [offset, size] = Self::packet(kernel, memory, last);
            start = offset.wrapping_add(size) % self.max_data;
            // Data that ends where the first packet starts looks like no room at all, so the buffer never gets full.
            let free = first.wrapping_add(self.max_data).wrapping_sub(start) % self.max_data;
            if len > free {
                return false;
            }
        }
        kernel.write_shared(memory, Self::entry(self.end), bytemuck::bytes_of(&[start, len]));
        let data = Self::entry(self.max_count);
        let (head, tail) = packet.split_at(packet.len().min((self.max_data - start) as usize));
        kernel.write_shared(memory, data.wrapping_add(start), head);
        kernel.write_shared(memory, data, tail);

        self.end = self.end.wrapping_add(1) % self.max_count;
        self.count += 1;
        self.write_counts(kernel, memory);
        true
    }
    /// Takes the oldest packets out. `false` if there are not so many.
    pub(super) fn release(&mut self, kernel: &Kernel, memory: ObjId, count: u32) -> bool {
        if self.count < count {
            return false;
        }
        self.count -= count;
        self.begin = self.begin.wrapping_add(count).checked_rem(self.max_count).unwrap_or(0);
        self.write_counts(kernel, memory);
        true
    }
}

/// CRC-8 with the polynomial 0x07.
pub(super) fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ byte, |crc: u8, _| if crc & 0x80 != 0 { crc << 1 ^ 0x07 } else { crc << 1 })
    })
}

/// `payload` as it goes over infrared. <https://www.3dbrew.org/wiki/IRUSER_Shared_Memory#Packet_structure>
pub(super) fn wrap(payload: &[u8], network_id: u8) -> Vec<u8> {
    let size = payload.len();
    assert!(size < 0x4000, "the size of a packet has 14 bits");
    let mut packet = vec![0xA5, network_id];
    // Bit 6 says that the size has a second byte. Bit 7 is unknown.
    if size < 0x40 {
        packet.push(size as u8);
    } else {
        packet.extend([(size >> 8) as u8 | 0x40, size as u8]);
    }
    packet.extend(payload);
    packet.push(crc8(&packet));
    packet
}

pub(super) struct User {
    pub(super) status_signal: KRef,
    pub(super) send_signal: KRef,
    pub(super) receive_signal: KRef,
    /// The memory that the game shares, from `InitializeIrNopShared` to `FinalizeIrNop`.
    pub(super) shared: Option<(KRef, PacketBuffer)>,
    connected: bool,
    /// The Circle Pad Pro sends its state then.
    report: EventId,
    /// Milliseconds between two of these.
    report_period: u8,
}

impl User {
    pub(super) fn create(m: &mut Machine) -> Self {
        let mut signal = |name| m.kernel.create_event(Reset::OneShot, name);
        let status_signal = signal("IR:ConnectionStatusEvent");
        let send_signal = signal("IR:SendEvent");
        let receive_signal = signal("IR:ReceiveEvent");
        let report = m.register_event("ExtraHID::SendHIDStatus", |m, _, late| {
            m.with::<Ir, _>(|ir, m| ir.report(m, late));
        });
        Self { status_signal, send_signal, receive_signal, shared: None, connected: false, report, report_period: 0 }
    }
    pub(super) fn save(&self, w: &mut StateWriter<'_>) {
        for signal in [&self.status_signal, &self.send_signal, &self.receive_signal] {
            w.object(Some(signal));
        }
        w.object(self.shared.as_ref().map(|(memory, _)| memory));
        w.pod(&self.shared.as_ref().map_or_else(PacketBuffer::default, |(_, buffer)| *buffer));
        w.flag(self.connected);
        w.pod(&self.report_period);
    }
    pub(super) fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        for signal in [&mut self.status_signal, &mut self.send_signal, &mut self.receive_signal] {
            *signal = r.object()?.ok_or(StateError::Invalid("ir:USER without one of its events"))?;
        }
        let memory = r.object()?;
        let buffer: PacketBuffer = r.pod()?;
        let max = buffer.max_count;
        if buffer.count > max || [buffer.begin, buffer.end].iter().any(|index| *index >= max.max(1)) {
            return Err(StateError::Invalid("ir:USER with packets past the end of its list"));
        }
        self.shared = memory.map(|memory| (memory, buffer));
        self.connected = r.flag()?;
        self.report_period = r.pod()?;
        Ok(())
    }

    /// Bytes of the header. Without shared memory the C++ writes to a null pointer.
    fn write_header(&self, m: &Machine, bytes: &[(u32, u8)]) {
        let Some((memory, _)) = &self.shared else {
            return log::error!(target: "Service.IR", "the game has not shared its memory");
        };
        for (offset, byte) in bytes {
            m.kernel.write_shared(memory.id(), *offset, &[*byte]);
        }
    }
    /// The device sends `payload` to the game.
    fn receive(&mut self, m: &mut Machine, payload: &[u8]) {
        log::trace!(target: "Service.IR", "received {payload:02x?}");
        let Some((memory, buffer)) = &mut self.shared else { return };
        let mut network_id = [0];
        m.kernel.read_shared(memory.id(), NETWORK_ID, &mut network_id);
        if buffer.put(&m.kernel, memory.id(), &wrap(payload, network_id[0])) {
            m.signal(self.receive_signal.id());
        } else {
            log::error!(target: "Service.IR", "receive buffer is full!");
        }
    }
    /// Whether there was a connection.
    fn drop_connection(&mut self, m: &mut Machine) -> bool {
        if self.connected {
            m.timing.unschedule(self.report, 0);
        }
        std::mem::take(&mut self.connected)
    }
}

impl Ir {
    /// The Circle Pad Pro sends its state.
    fn report(&mut self, m: &mut Machine, late: i64) {
        let mut state = match self.artic_data() {
            Some(data) => {
                let c_stick = data.c_stick.map(|axis| f32::from(axis) / C_STICK_MAX);
                extra_hid::state(c_stick, data.pad & ZL != 0, data.pad & ZR != 0)
            }
            None => {
                let input = self.frozen.unwrap_or_else(|| read_host(m));
                extra_hid::state(input.c_stick, input.buttons & button::ZL != 0, input.buttons & button::ZR != 0)
            }
        };
        if let Some(movie) = m.ext.get_mut::<Movie>() {
            movie.handle_extra_hid(&mut state);
        }
        self.user.receive(m, &state);
        m.timing.schedule(period(self.user.report_period.into()) - late, self.user.report, 0, None);
    }
}

// Handlers of `ir:USER`.
impl Ir {
    pub(super) fn finalize_ir_nop(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.user.drop_connection(m);
        self.user.shared = None;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn require_connection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let device: u8 = r.args().raw()?;
        if device == 1 {
            // Seen on a New 3DS.
            // TODO of the C++: a network id, perhaps a random one.
            self.user.write_header(m, &[(CONNECTION_STATUS, 2), (CONNECTION_ROLE, 2), (CONNECTED, 1)]);
            self.user.connected = true;
            m.signal(self.user.status_signal.id());
        } else {
            log::warn!(target: "Service.IR", "unknown device id {device}. Won't connect.");
            self.user.write_header(m, &[(CONNECTION_STATUS, 1), (TRYING_TO_CONNECT, 2)]);
        }
        r.reply_ok();
        Ok(())
    }
    pub(super) fn disconnect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if self.user.drop_connection(m) {
            m.signal(self.user.status_signal.id());
        }
        self.user.write_header(m, &[(CONNECTION_STATUS, 0), (CONNECTED, 0)]);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_receive_event(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.user.receive_signal);
        Ok(())
    }
    pub(super) fn get_send_event(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.user.send_signal);
        Ok(())
    }
    pub(super) fn get_connection_status_event(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.user.status_signal);
        Ok(())
    }
    pub(super) fn send_ir_nop(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size: u32 = args.raw()?;
        let data = args.static_buffer()?;
        log::trace!(target: "Service.IR", "sent {data:02x?}");
        if size as usize != data.len() {
            log::error!(target: "Service.IR", "{size} bytes to send, in a buffer of {}", data.len());
        }
        if !self.user.connected {
            log::error!(target: "Service.IR", "not connected");
            return Err(NOT_CONNECTED);
        }
        match extra_hid::understand(&data) {
            Some(Command::Poll { period: ms }) => {
                let user = &mut self.user;
                user.report_period = ms;
                if m.timing.time_left(user.report, 0).is_none() {
                    // The first one. What was pressed before does not count, as in `Initialize` of `ir:rst`.
                    read_host(m);
                }
                m.timing.unschedule(user.report, 0);
                m.timing.schedule(period(ms.into()), user.report, 0, None);
            }
            Some(Command::Answer(answer)) => self.user.receive(m, &answer),
            None => {}
        }
        m.signal(self.user.send_signal.id());
        r.reply_ok();
        Ok(())
    }
    pub(super) fn initialize_ir_nop_shared(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [shared_size, receive_size, receive_count, send_size, send_count]: [u32; 5] = args.raw()?;
        let baud_rate: u8 = args.raw()?;
        // The C++ takes the null pointer and ends with it.
        let memory = args.object()?.filter(|memory| m.kernel.get::<SharedMemory>(memory.id()).is_some());
        let memory = memory.ok_or(INVALID_HANDLE)?;
        log::info!(
            target: "Service.IR",
            "InitializeIrNopShared: shared_buff_size={shared_size}, recv_buff_size={receive_size}, \
             recv_buff_packet_count={receive_count}, send_buff_size={send_size}, \
             send_buff_packet_count={send_count}, baud_rate={baud_rate}"
        );
        let buffer = PacketBuffer::new(receive_size, receive_count);
        buffer.write_counts(&m.kernel, memory.id());
        m.kernel.write_shared(memory.id(), 0, &[0; HEADER_SIZE]);
        self.user.shared = Some((memory, buffer));
        self.user.write_header(m, &[(INITIALIZED, 1)]);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn release_received_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let count: u32 = r.args().raw()?;
        let released =
            self.user.shared.as_mut().is_some_and(|(memory, buffer)| buffer.release(&m.kernel, memory.id(), count));
        if !released {
            log::error!(target: "Service.IR", "failed to release {count} packets");
            return Err(NO_DATA);
        }
        r.reply_ok();
        Ok(())
    }
}

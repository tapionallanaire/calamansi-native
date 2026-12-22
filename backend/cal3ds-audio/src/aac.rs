// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/{aac_decoder,decoder}.{h,cpp} and the replay cache of hle.cpp. Copyright
// Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! The AAC decoder behind the binary pipe. symphonia decodes; faad2's source is the reference for the
//! replies that games see.

#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_mem::GuestMemory;
use std::collections::VecDeque;
use symphonia_codec_aac::AacDecoder as Symphonia;
use symphonia_core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

pub(crate) const CODEC_DECODE_AAC: u16 = 1;

/// Values of [`Message::command`].
mod command {
    pub const INIT: u16 = 0;
    pub const DECODE: u16 = 1;
    pub const SHUTDOWN: u16 = 2;
    /// When the DSP wakes.
    pub const LOAD_STATE: u16 = 3;
    /// When the DSP goes to sleep.
    pub const SAVE_STATE: u16 = 4;
}

const SUCCESS: u32 = 0;
const ERROR: u32 = 1;

/// The rates of a reply, by the number they have there.
const REPLY_RATES: [u32; 9] = [48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];
/// The rates of a stream, by the number they have there.
const STREAM_RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];
/// Of a stream without headers: 44100 Hz, the default of faad2.
const DEFAULT_RATE: u8 = 4;
/// Bytes that faad2 skips to find the next header.
const MOST_SKIPPED: usize = 768;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct Message {
    codec: u16,
    command: u16,
    /// Of a request: 3 was seen.
    result: u32,
    /// To decode: address and size of the source, the addresses for the two channels, two unknown. The reply to that:
    /// sample rate, channels, size of the source, two unknown, samples per channel.
    words: [u32; 6],
}

#[derive(Default)]
pub struct AacDecoder {
    /// `None` until something was decoded.
    stream: Option<Stream>,
    replays: VecDeque<Replay>,
}

/// What a request in Run-Ahead gave, so that the replay after a rollback gets the same without decoding twice: each frame
/// overlaps the one before it.
struct Replay {
    source: Vec<u8>,
    reply: Message,
    channels: [Vec<u8>; 2],
}
const MOST_REPLAYS: usize = 4;

impl AacDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Request and reply are 32-byte messages of the pipe. Samples go to guest memory.
    pub fn request(&mut self, memory: &GuestMemory, request: &[u8; 32]) -> [u8; 32] {
        self.replays.clear();
        bytemuck::cast(self.answer(memory, &bytemuck::pod_read_unaligned(request)))
    }

    /// The same while Run-Ahead is on: a source that was decoded lately gives what it gave then.
    pub fn request_in_run_ahead(&mut self, memory: &GuestMemory, request: &[u8; 32]) -> [u8; 32] {
        let request: Message = bytemuck::pod_read_unaligned(request);
        if matches!(request.command, command::INIT | command::SHUTDOWN) {
            self.replays.clear();
        }
        let [source, size, targets @ .., _, _] = request.words;
        let source = (request.command == command::DECODE).then(|| read_fcram(memory, source, size)).flatten();
        let Some(source) = source.filter(|source| !source.is_empty()) else {
            return bytemuck::cast(self.answer(memory, &request));
        };
        if let Some(known) = self.replays.iter().find(|known| known.source == source) {
            for (&target, samples) in targets.iter().zip(&known.channels) {
                write_fcram(memory, target, samples);
            }
            return bytemuck::cast(known.reply);
        }
        let reply = self.answer(memory, &request);
        let [_, channels, .., samples] = reply.words;
        // The empty reply to the first frame is not kept: a game that sends the same frame again would get it for ever.
        if samples != 0 {
            let written = |channel: usize| {
                let present = channel < channels as usize;
                present.then(|| read_fcram(memory, targets[channel], samples * 2)).flatten().unwrap_or_default()
            };
            let channels = [written(0), written(1)];
            if self.replays.len() == MOST_REPLAYS {
                self.replays.pop_front();
            }
            self.replays.push_back(Replay { source, reply, channels });
        }
        bytemuck::cast(reply)
    }

    fn answer(&mut self, memory: &GuestMemory, request: &Message) -> Message {
        let refused = Message { result: ERROR, ..Message::zeroed() };
        if request.codec != CODEC_DECODE_AAC {
            log::error!("the AAC decoder was asked for codec {}", request.codec);
            return refused;
        }
        match request.command {
            command::INIT => self.stream = None,
            command::DECODE => return self.decode(memory, request),
            command::SHUTDOWN | command::LOAD_STATE | command::SAVE_STATE => {
                log::warn!("AAC request {} does nothing", request.command);
            }
            unknown => {
                log::error!("unknown AAC request {unknown}");
                return refused;
            }
        }
        Message { result: SUCCESS, ..*request }
    }

    fn decode(&mut self, memory: &GuestMemory, request: &Message) -> Message {
        let [source, size, targets @ .., _, _] = request.words;
        // The rate, two channels and 1024 samples keep a game going when nothing could be decoded. The C++ leaves the
        // result at 1 whether it worked or not, and games do not mind.
        let mut reply = Message { result: ERROR, words: [0, 2, size, 0, 0, 1024], ..*request };
        let Some(data) = read_fcram(memory, source, size) else {
            log::error!("AAC data at {source:#010X}, {size:#X} bytes, is outside of FCRAM");
            return reply;
        };
        let mut channels = [const { Vec::new() }; 2];
        if let Err(why) = self.decode_all(&data, &mut channels, &mut reply) {
            log::error!("cannot decode AAC: {why}");
            return reply;
        }
        for (samples, target) in channels.iter().zip(targets) {
            if !samples.is_empty() && !write_fcram(memory, target, bytemuck::cast_slice(samples)) {
                log::error!("the target {target:#010X} for AAC is outside of FCRAM");
                return reply;
            }
        }
        reply.words[5] = channels[0].len() as u32;
        reply
    }

    /// Appends to `channels`, and puts rate and channels of each frame into the reply.
    fn decode_all(&mut self, mut data: &[u8], channels: &mut [Vec<i16>; 2], reply: &mut Message) -> Result<(), String> {
        if self.stream.is_none() {
            self.stream = Some(Stream::open(data).ok_or("this is no stream of low complexity")?);
        }
        let stream = self.stream.as_mut().expect("it was opened above");
        while !data.is_empty() {
            let (used, count) = stream.decode(data, channels)?;
            let rate = STREAM_RATES[usize::from(stream.rate)];
            reply.words[0] = REPLY_RATES.iter().position(|known| *known == rate).unwrap_or_else(|| {
                log::warn!("a reply cannot say {rate} Hz");
                0
            }) as u32;
            reply.words[1] = count as u32;
            data = &data[used..];
        }
        Ok(())
    }
}

/// What faad2 keeps between frames. The first header counts for the whole stream.
struct Stream {
    /// Frames have ADTS headers. Otherwise a request is one raw data block.
    adts: bool,
    /// Index in [`STREAM_RATES`].
    rate: u8,
    /// Made for the first block, which says whether it is mono or stereo.
    decoder: Option<Symphonia>,
    /// A frame was decoded. faad2 gives no samples for the first one, since it has nothing to overlap with.
    begun: bool,
}

impl Stream {
    fn open(data: &[u8]) -> Option<Self> {
        let adts = is_header(data);
        let mut rate = DEFAULT_RATE;
        if adts {
            let flags = *data.get(2)?;
            rate = flags >> 2 & 15;
            if flags >> 6 != 1 || usize::from(rate) >= STREAM_RATES.len() {
                return None;
            }
        }
        (!data.is_empty()).then_some(Self { adts, rate, decoder: None, begun: false })
    }

    /// Bytes used and channels of the next frame.
    fn decode(&mut self, data: &[u8], channels: &mut [Vec<i16>; 2]) -> Result<(usize, usize), String> {
        let result = self.decode_block(data, channels);
        if result.is_err()
            && let Some(decoder) = &mut self.decoder
        {
            // No overlap with what came before.
            decoder.reset();
        }
        result
    }
    fn decode_block(&mut self, data: &[u8], channels: &mut [Vec<i16>; 2]) -> Result<(usize, usize), String> {
        if data.len() >= 128 && data.starts_with(b"TAG") {
            return Err("an ID3 tag".into());
        }
        // ponytail: without headers a request is taken for one block, because symphonia does not tell where a block
        // ends. A game that sends several raw blocks at once would need a decoder that does.
        let (block, end) = if self.adts { split_frame(data).ok_or("no ADTS header")? } else { (data, data.len()) };
        let block = skip_program_config(block).ok_or("the program configuration has no end")?;
        // Not what the header says: faad2 goes by the elements.
        let layout = layout(block).ok_or("a block without channels")?;
        if self.decoder.is_none() {
            // Low complexity, rate, layout: an audio specific config
            let config = 2 << 11 | u16::from(self.rate) << 7 | layout << 3;
            let mut params = AudioCodecParameters::new();
            params.for_codec(CODEC_ID_AAC).with_extra_data(config.to_be_bytes().into());
            let decoder = Symphonia::try_new(&params, &AudioDecoderOptions::default());
            self.decoder = Some(decoder.map_err(|error| error.to_string())?);
        }
        let decoder = self.decoder.as_mut().expect("it was made above");
        let packet = PacketRef::new(0, Timestamp::ZERO, Duration::new(1024), block);
        // This refuses more than two channels. The C++ writes past its two buffers then.
        let decoded = decoder.decode_ref(&packet).map_err(|error| error.to_string())?;
        let mut planes = Vec::<Vec<f32>>::new();
        decoded.copy_to_vecs_planar(&mut planes);
        if self.begun {
            for (channel, plane) in channels.iter_mut().zip(&planes) {
                channel.extend(plane.iter().map(|sample| (sample * 32768.0).round_ties_even() as i16));
            }
        }
        self.begun = true;
        Ok((end, planes.len()))
    }
}

fn is_header(data: &[u8]) -> bool {
    matches!(data, [0xFF, second, ..] if second >> 4 == 0xF)
}

/// The raw data after the next ADTS header, up to the end of `data`, and where the frame ends.
fn split_frame(data: &[u8]) -> Option<(&[u8], usize)> {
    let start = (0..MOST_SKIPPED.min(data.len())).find(|&start| is_header(&data[start..]))?;
    let frame = &data[start..];
    let header = frame.get(..7)?;
    // Without protection there is no checksum. faad2 does not look at it.
    let header_len = if header[1] & 1 != 0 { 7 } else { 9 };
    let block = frame.get(header_len..).filter(|block| !block.is_empty())?;
    // faad2 goes by what it read, not by this length, which may be wrong.
    let len = usize::from(header[3] & 3) << 11 | usize::from(header[4]) << 3 | usize::from(header[5] >> 5);
    let end = if len > header_len { (start + len).min(data.len()) } else { data.len() };
    Some((block, end))
}

/// Reads bits of a raw data block, and zeros past its end, as faad2 does.
struct Bits<'a> {
    block: &'a [u8],
    at: usize,
}
impl Bits<'_> {
    fn take(&mut self, count: usize) -> usize {
        let bit = |at: usize| usize::from(self.block.get(at / 8).copied().unwrap_or(0) >> (7 - at % 8) & 1);
        let value = (self.at..self.at + count).fold(0, |value, at| value << 1 | bit(at));
        self.at += count;
        value
    }
}

/// A block may begin with a description of the channels, which faad2 reads over and symphonia does not know. It ends at
/// a whole byte.
fn skip_program_config(block: &[u8]) -> Option<&[u8]> {
    let mut bits = Bits { block, at: 0 };
    if bits.take(3) != 5 {
        return Some(block);
    }
    bits.at += 4 + 2 + 4; // Tag, profile, rate
    let [front, side, back] = [4; 3].map(|count| bits.take(count));
    let [low_frequency, data, coupling] = [2, 3, 4].map(|count| bits.take(count));
    // Mixes down to mono, to stereo, and from surround
    for detail in [4, 4, 3] {
        bits.at += bits.take(1) * detail;
    }
    bits.at += 5 * (front + side + back + coupling) + 4 * (low_frequency + data);
    let comment = bits.at.div_ceil(8);
    let len = usize::from(*block.get(comment)?);
    block.get(comment + 1 + len..)
}

/// Channels of the first element that has some: 1 or 2.
fn layout(block: &[u8]) -> Option<u16> {
    let mut bits = Bits { block, at: 0 };
    loop {
        match bits.take(3) {
            // A single channel, or one for low frequencies
            0 | 3 => return Some(1),
            1 => return Some(2),
            // Data that is not sound
            4 => {
                bits.at += 4;
                let aligned = bits.take(1) != 0;
                let mut len = bits.take(8);
                if len == 255 {
                    len += bits.take(8);
                }
                if aligned {
                    bits.at = bits.at.next_multiple_of(8);
                }
                bits.at += 8 * len;
            }
            // Filling
            6 => {
                let mut len = bits.take(4);
                if len == 15 {
                    len += bits.take(8);
                    len -= 1;
                }
                bits.at += 8 * len;
            }
            _ => return None,
        }
    }
}

/// `None` if it is not all in FCRAM.
fn read_fcram(memory: &GuestMemory, address: u32, size: u32) -> Option<Vec<u8>> {
    if address < FCRAM_PADDR {
        return None;
    }
    let source = memory.phys(PAddr(address), size)?;
    let mut data = vec![0; size as usize];
    source.copy_to(0, &mut data);
    Some(data)
}
/// `false` if it is not all in FCRAM. Then nothing is written.
fn write_fcram(memory: &GuestMemory, address: u32, data: &[u8]) -> bool {
    address >= FCRAM_PADDR && memory.write_phys(PAddr(address), data)
}

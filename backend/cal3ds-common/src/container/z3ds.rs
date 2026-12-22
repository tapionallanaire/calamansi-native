// SPDX-License-Identifier: GPL-3.0-or-later
//! Z3DS: a header of 0x20 bytes, metadata, and independent zstd frames with the seek table of zstd's
//! `contrib/seekable_format`. All numbers are little endian.
//!
//! | offset | header |
//! |---|---|
//! | 0x00 | `Z3DS` |
//! | 0x04 | magic of the content |
//! | 0x08 | version (u8), 1 |
//! | 0x0A | size of the header (u16) |
//! | 0x0C | size of the metadata (u32), filled up to 0x10 bytes |
//! | 0x10 | size of the frames and the seek table (u64). 0 if the writer did not get to the end |
//! | 0x18 | size of the content (u64) |

use super::xxh64::Xxh64;
use super::{around, copy_all, invalid, program_name, utc_now, write_whole};
use crate::files::{FileLayer, RandomRead};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use zstd::stream::raw::{Decoder, Encoder, InBuffer, Operation, OutBuffer};
use zstd::zstd_safe::CParameter;

const MAGIC: &[u8; 4] = b"Z3DS";
const VERSION: u8 = 1;
const HEADER_SIZE: usize = 0x20;

/// A frame that zstd skips, with 0xE as the number that is free to choose.
const TABLE_MAGIC: u32 = 0x184D_2A5E;
const TABLE_END_MAGIC: u32 = 0x8F92_EAB1;
const TABLE_HEAD_SIZE: usize = 8;
/// Number of frames (u32), flags (u8), `TABLE_END_MAGIC`.
const TABLE_FOOTER_SIZE: usize = 9;
const MAX_FRAMES: usize = 0x800_0000;
/// Of the content.
const MAX_FRAME_SIZE: usize = 0x4000_0000;

/// zstd never makes a block larger than this.
const BLOCK_SIZE: usize = 128 * 1024;

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| data[at + i]))
}
fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(std::array::from_fn(|i| data[at + i]))
}

struct Header {
    inner_magic: [u8; 4],
    header_size: u16,
    metadata_size: u32,
    compressed_size: u64,
    size: u64,
}
impl Header {
    /// `None` if the file is not a Z3DS file.
    fn read(file: &dyn RandomRead) -> io::Result<Option<Self>> {
        let mut raw = [0; HEADER_SIZE];
        if file.read_at(0, &mut raw)? < HEADER_SIZE || !raw.starts_with(MAGIC) || raw[8] != VERSION {
            return Ok(None);
        }
        Ok(Some(Self {
            inner_magic: std::array::from_fn(|i| raw[4 + i]),
            header_size: u16::from_le_bytes([raw[0xA], raw[0xB]]),
            metadata_size: u32_at(&raw, 0xC),
            compressed_size: u64_at(&raw, 0x10),
            size: u64_at(&raw, 0x18),
        }))
    }
    fn bytes(&self) -> [u8; HEADER_SIZE] {
        let mut raw = [0; HEADER_SIZE];
        raw[..4].copy_from_slice(MAGIC);
        raw[4..8].copy_from_slice(&self.inner_magic);
        raw[8] = VERSION;
        raw[0xA..0xC].copy_from_slice(&self.header_size.to_le_bytes());
        raw[0xC..0x10].copy_from_slice(&self.metadata_size.to_le_bytes());
        raw[0x10..0x18].copy_from_slice(&self.compressed_size.to_le_bytes());
        raw[0x18..].copy_from_slice(&self.size.to_le_bytes());
        raw
    }
    /// Where the frames start.
    fn data_offset(&self) -> u64 {
        u64::from(self.header_size) + u64::from(self.metadata_size)
    }
}

/// The magic of the content inside a Z3DS file (`NCSD`, `CIA\0`, `3DSX`...).
pub fn z3ds_inner_magic(file: &dyn RandomRead) -> io::Result<Option<[u8; 4]>> {
    Ok(Header::read(file)?.map(|header| header.inner_magic))
}

/// What a container says about itself. `None` if the file is not a Z3DS file. A bundle has the same in its file
/// `metadata`, see [`Z3dsMetadata::parse`].
pub fn z3ds_metadata(file: &dyn RandomRead) -> io::Result<Option<Z3dsMetadata>> {
    /// Far more than the few values of a title.
    const LIMIT: u32 = 16 << 20;
    let Some(header) = Header::read(file)? else { return Ok(None) };
    if header.metadata_size > LIMIT {
        return Err(invalid("Z3DS file with too much metadata"));
    }
    let mut raw = vec![0; header.metadata_size as usize];
    file.read_exact_at(header.header_size.into(), &mut raw)?;
    Ok(Some(Z3dsMetadata::parse(&raw)))
}

/// Named values: a version (u8, 1), then items of type (u8), length of the name (u8), length of the value (u16), name
/// and value. Type 1 is a value, type 0 the end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Z3dsMetadata(BTreeMap<String, Vec<u8>>);

impl Z3dsMetadata {
    const VERSION: u8 = 1;
    const END: u8 = 0;
    const BINARY: u8 = 1;

    /// Ends where the data does, or where it stops making sense.
    pub fn parse(data: &[u8]) -> Self {
        let mut items = Self::default();
        let Some((&Self::VERSION, mut rest)) = data.split_first() else { return items };
        while let Some((&[kind, name_len, low, high], tail)) = rest.split_first_chunk() {
            if kind == Self::END {
                break;
            }
            let value_len = usize::from(u16::from_le_bytes([low, high]));
            let Some((name, tail)) = tail.split_at_checked(name_len.into()) else { break };
            let Some((value, tail)) = tail.split_at_checked(value_len) else { break };
            if kind == Self::BINARY {
                items.add(&String::from_utf8_lossy(name), value);
            }
            rest = tail;
        }
        items
    }
    /// Nothing at all without values. Names are cut after 255 bytes and values after 65535.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let mut out = vec![Self::VERSION];
        for (name, value) in &self.0 {
            let name = &name.as_bytes()[..name.len().min(u8::MAX.into())];
            let value = &value[..value.len().min(u16::MAX.into())];
            out.extend([Self::BINARY, name.len() as u8]);
            out.extend((value.len() as u16).to_le_bytes());
            out.extend(name);
            out.extend(value);
        }
        out.extend([Self::END, 0, 0, 0]);
        out
    }
    /// A value that is there already stays.
    pub fn add(&mut self, name: &str, value: impl AsRef<[u8]>) {
        self.0.entry(name.to_owned()).or_insert_with(|| value.as_ref().to_vec());
    }
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.0.get(name).map(Vec::as_slice)
    }
    pub fn remove(&mut self, name: &str) -> Option<Vec<u8>> {
        self.0.remove(name)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_slice()))
    }
}

/// `None` if the file is not a Z3DS file. An error if it is one and damaged.
///
/// Threads that read at once do not wait for each other.
pub fn open_z3ds(file: Arc<dyn RandomRead>) -> io::Result<Option<Arc<dyn RandomRead>>> {
    let Some(header) = Header::read(&*file)? else { return Ok(None) };
    // The C++ ends the program here.
    if file.layers().contains(&FileLayer::Z3ds) {
        return Err(invalid("Z3DS file inside a Z3DS file"));
    }
    let start = header.data_offset();
    let file_len = file.len();
    if file_len < start {
        return Err(invalid("Z3DS file that ends before its data"));
    }
    // Something may follow the frames.
    let end = start.checked_add(header.compressed_size).filter(|end| *end > start && *end <= file_len);
    let table = SeekTable::read(&*file, start, end.unwrap_or(file_len))?;
    Ok(Some(Arc::new(Reader { file, len: header.size, table, idle: Mutex::default() })))
}

struct SeekTable {
    /// One more than there are frames: the last one says where the frames end.
    frames: Vec<Frame>,
    has_checksums: bool,
}
struct Frame {
    /// In the file.
    offset: u64,
    /// In the content.
    start: u64,
    /// The low half of the XXH64 of the content.
    checksum: u32,
}
impl SeekTable {
    /// The frames and the table are from `start` to `end`.
    fn read(file: &dyn RandomRead, start: u64, end: u64) -> io::Result<Self> {
        let space = end - start;
        if space < (TABLE_HEAD_SIZE + TABLE_FOOTER_SIZE) as u64 {
            return Err(invalid("Z3DS file without a seek table"));
        }
        let mut footer = [0; TABLE_FOOTER_SIZE];
        file.read_exact_at(end - TABLE_FOOTER_SIZE as u64, &mut footer)?;
        let flags = footer[4];
        if u32_at(&footer, 5) != TABLE_END_MAGIC || flags & 0x7C != 0 {
            return Err(invalid("Z3DS file without a seek table"));
        }
        let count = u32_at(&footer, 0);
        let has_checksums = flags & 0x80 != 0;
        let entry_size = if has_checksums { 12 } else { 8 };
        let entries_size = u64::from(count) * entry_size as u64;
        // Before memory is taken for it.
        let table_size = entries_size + (TABLE_HEAD_SIZE + TABLE_FOOTER_SIZE) as u64;
        if table_size > space {
            return Err(invalid("Z3DS file with a seek table that is larger than itself"));
        }
        let mut table = vec![0; (table_size - TABLE_FOOTER_SIZE as u64) as usize];
        file.read_exact_at(end - table_size, &mut table)?;
        let (head, entries) = table.split_at(TABLE_HEAD_SIZE);
        if u32_at(head, 0) != TABLE_MAGIC || u64::from(u32_at(head, 4)) != table_size - TABLE_HEAD_SIZE as u64 {
            return Err(invalid("Z3DS file with a damaged seek table"));
        }

        let mut frames = Vec::with_capacity(count as usize + 1);
        let mut next = Frame { offset: start, start: 0, checksum: 0 };
        for entry in entries.chunks_exact(entry_size) {
            let after = Frame {
                offset: next.offset + u64::from(u32_at(entry, 0)),
                start: next.start + u64::from(u32_at(entry, 4)),
                checksum: 0,
            };
            next.checksum = if has_checksums { u32_at(entry, 8) } else { 0 };
            frames.push(std::mem::replace(&mut next, after));
        }
        if next.offset > end - table_size {
            return Err(invalid("Z3DS file with frames that reach into the seek table"));
        }
        frames.push(next);
        Ok(Self { frames, has_checksums })
    }
    /// Size of the content.
    fn end(&self) -> u64 {
        self.frames.last().map_or(0, |end| end.start)
    }
    /// The frame that has this byte, which must be before [`end`](Self::end). Never one without content.
    fn frame_at(&self, position: u64) -> usize {
        self.frames.partition_point(|frame| frame.start <= position) - 1
    }
}

struct Reader {
    file: Arc<dyn RandomRead>,
    len: u64,
    table: SeekTable,
    /// Streams that nobody uses now, the one that was used last at the end. Those that are through with their frame come
    /// first: there is nothing to go on with.
    idle: Mutex<Vec<Stream>>,
}
impl Reader {
    /// A stream has up to 2.5 MiB. The C++ has one for each copy of the file: game, RomFS, music.
    const MAX_IDLE: usize = 4;

    /// The one that has to skip least. Frames have to be decompressed from their start, and those of a CIA are 32 MiB.
    fn take_stream(&self, position: u64) -> io::Result<Stream> {
        let frame = self.table.frame_at(position);
        let mut idle = self.idle.lock();
        let fitting =
            idle.iter().enumerate().filter(|(_, stream)| stream.frame == frame && stream.position <= position);
        if let Some((best, _)) = fitting.max_by_key(|(_, stream)| stream.position) {
            return Ok(idle.remove(best));
        }
        if idle.len() >= Self::MAX_IDLE || idle.first().is_some_and(|stream| stream.ended) {
            return Ok(idle.remove(0));
        }
        drop(idle);
        Stream::new()
    }
    fn give_back(&self, stream: Stream) {
        let mut idle = self.idle.lock();
        let at = if stream.ended { 0 } else { idle.len() };
        idle.insert(at, stream);
        if idle.len() > Self::MAX_IDLE {
            idle.remove(0);
        }
    }
}
impl RandomRead for Reader {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let rest = self.table.end().saturating_sub(offset);
        let len = out.len().min(usize::try_from(rest).unwrap_or(usize::MAX));
        if len == 0 {
            return Ok(0);
        }
        let mut stream = self.take_stream(offset)?;
        // After an error the stream is of no use.
        stream.read(self, offset, &mut out[..len])?;
        self.give_back(stream);
        Ok(len)
    }
    fn layers(&self) -> Vec<FileLayer> {
        around(FileLayer::Z3ds, &*self.file)
    }
}

/// Decompresses one frame after the other.
struct Stream {
    decoder: Decoder<'static>,
    frame: usize,
    /// In the content.
    position: u64,
    /// In the file, of what comes after `input`.
    offset: u64,
    input: Vec<u8>,
    /// How much of `input` zstd has taken.
    used: usize,
    /// For what is decompressed only to get past it.
    skipped: Vec<u8>,
    hash: Xxh64,
    /// zstd is through with the frame.
    ended: bool,
}
impl Stream {
    fn new() -> io::Result<Self> {
        Ok(Self {
            decoder: Decoder::new()?,
            frame: usize::MAX,
            position: 0,
            offset: 0,
            input: Vec::with_capacity(BLOCK_SIZE),
            used: 0,
            skipped: Vec::new(),
            hash: Xxh64::new(),
            ended: false,
        })
    }
    fn start(&mut self, table: &SeekTable, frame: usize) -> io::Result<()> {
        self.decoder.reinit()?;
        self.frame = frame;
        self.position = table.frames[frame].start;
        self.offset = table.frames[frame].offset;
        self.input.clear();
        self.used = 0;
        self.hash = Xxh64::new();
        self.ended = false;
        Ok(())
    }
    /// All of `out`, which the content must have.
    fn read(&mut self, reader: &Reader, offset: u64, mut out: &mut [u8]) -> io::Result<()> {
        let mut target = offset;
        while !out.is_empty() {
            let frame = reader.table.frame_at(target);
            if self.frame != frame || self.position > target {
                self.start(&reader.table, frame)?;
            }
            let end = reader.table.frames[frame + 1].start;
            if self.position < target {
                let mut skipped = std::mem::take(&mut self.skipped);
                skipped.resize(BLOCK_SIZE, 0);
                while self.position < target {
                    let len = (target - self.position).min(BLOCK_SIZE as u64) as usize;
                    self.step(reader, &mut skipped[..len])?;
                }
                self.skipped = skipped;
            }
            let (mut part, rest) = out.split_at_mut(out.len().min((end - target) as usize));
            target += part.len() as u64;
            out = rest;
            while !part.is_empty() {
                let done = self.step(reader, part)?;
                part = &mut part[done..];
            }
            if self.position == end {
                self.finish_frame(reader)?;
            }
        }
        Ok(())
    }
    /// Decompresses at least one byte. `out` must not reach past the frame.
    fn step(&mut self, reader: &Reader, out: &mut [u8]) -> io::Result<usize> {
        loop {
            let done = self.run(out)?;
            self.position += done as u64;
            if self.ended && self.position != reader.table.frames[self.frame + 1].start {
                return Err(invalid("Z3DS file with a frame that is shorter than the seek table says"));
            }
            if done > 0 {
                if reader.table.has_checksums {
                    self.hash.update(&out[..done]);
                }
                return Ok(done);
            }
            self.refill(reader)?;
        }
    }
    /// Lets zstd see the end of the frame, where its checksum is.
    fn finish_frame(&mut self, reader: &Reader) -> io::Result<()> {
        while !self.ended {
            self.run(&mut [])?;
            if !self.ended {
                self.refill(reader)?;
            }
        }
        let table = &reader.table;
        if table.has_checksums && self.hash.digest() as u32 != table.frames[self.frame].checksum {
            return Err(invalid("Z3DS file with a damaged frame"));
        }
        Ok(())
    }
    fn run(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut input = InBuffer::around(&self.input[self.used..]);
        let mut output = OutBuffer::around(out);
        self.ended = self.decoder.run(&mut input, &mut output)? == 0;
        self.used += input.pos();
        Ok(output.pos())
    }
    /// zstd wants more, although it had all of `input` and space to write to.
    fn refill(&mut self, reader: &Reader) -> io::Result<()> {
        let left = reader.table.frames[self.frame + 1].offset - self.offset;
        // With `input` left over zstd only has no space, so there is more in the frame than its size.
        if left == 0 || self.used < self.input.len() {
            return Err(invalid("Z3DS file with a frame of another size than the seek table says"));
        }
        self.input.resize(left.min(BLOCK_SIZE as u64) as usize, 0);
        self.used = 0;
        reader.file.read_exact_at(self.offset, &mut self.input)?;
        self.offset += self.input.len() as u64;
        Ok(())
    }
}

/// Compresses what is written to it (`Z3DSWriteIOFile`). A title that is installed compressed is written through it into
/// a file that may be encrypted for the console. The size in the header comes last, so `W` has to seek back for it.
///
/// After an error the file is of no use, and every later call fails.
pub struct Z3dsWriter<W: Write + Seek> {
    file: W,
    header: Header,
    metadata: Z3dsMetadata,
    started: bool,
    failed: bool,
    encoder: Encoder<'static>,
    frame_size: usize,
    /// Of the frame that is being written: compressed, and of its content.
    current: (u32, u32),
    /// The same of those that are complete.
    frames: Vec<(u32, u32)>,
    output: Vec<u8>,
}
impl<W: Write + Seek> Z3dsWriter<W> {
    pub const DEFAULT_FRAME_SIZE: usize = 256 * 1024;
    /// For CIA files.
    pub const CIA_FRAME_SIZE: usize = 32 * 1024 * 1024;

    /// `magic` is that of the content. A frame has `frame_size` bytes of the content, or 1 GiB if that is 0.
    pub fn new(mut file: W, magic: [u8; 4], frame_size: usize) -> io::Result<Self> {
        let frame_size = if frame_size == 0 { MAX_FRAME_SIZE } else { frame_size };
        if frame_size > MAX_FRAME_SIZE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Z3DS frames have 1 GiB at most"));
        }
        let mut encoder = Encoder::new(zstd::DEFAULT_COMPRESSION_LEVEL)?;
        // What zstd makes of `ZSTD_c_srcSizeHint`, which the C++ sets and the `zstd` crate has only as an experiment: a
        // window no larger than a frame, and for up to 256 KiB the default level of another table (`clevels.h`). The
        // window of that level has 2 MiB otherwise. 1 KiB is the smallest there is.
        if frame_size < 2 << 20 {
            encoder.set_parameter(CParameter::WindowLog(frame_size.next_power_of_two().ilog2().max(10)))?;
        }
        if frame_size <= 256 << 10 {
            encoder.set_parameter(CParameter::MinMatch(4))?;
            encoder.set_parameter(CParameter::HashLog(16))?;
        }
        let mut metadata = Z3dsMetadata::default();
        metadata.add("compressor", program_name());
        metadata.add("date", utc_now());
        metadata.add("maxframesize", frame_size.to_string());
        let header = Header {
            inner_magic: magic,
            header_size: HEADER_SIZE as u16,
            metadata_size: 0,
            compressed_size: 0,
            size: 0,
        };
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header.bytes())?;
        Ok(Self {
            file,
            header,
            metadata,
            started: false,
            failed: false,
            encoder,
            frame_size,
            current: (0, 0),
            frames: Vec::new(),
            output: Vec::with_capacity(zstd::zstd_safe::CCtx::out_size()),
        })
    }
    /// To add to it. Has no effect after the first write.
    pub fn metadata(&mut self) -> &mut Z3dsMetadata {
        &mut self.metadata
    }
    /// Bytes of the content so far.
    pub fn written(&self) -> u64 {
        self.header.size
    }
    /// Ends the last frame and writes seek table and header. Without this the file is of no use.
    pub fn finish(mut self) -> io::Result<W> {
        self.guard(|this| {
            // Also if it has no content, as zstd's own writer does.
            this.end_frame()?;
            let table = this.seek_table();
            this.file.write_all(&table)?;
            this.header.compressed_size += table.len() as u64;
            this.file.seek(SeekFrom::Start(0))?;
            this.file.write_all(&this.header.bytes())?;
            this.file.flush()
        })?;
        Ok(self.file)
    }

    fn guard(&mut self, body: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("an earlier write to the Z3DS file has failed"));
        }
        let result = body(self);
        self.failed = result.is_err();
        result
    }
    fn write_metadata(&mut self) -> io::Result<()> {
        let mut raw = self.metadata.to_bytes();
        raw.resize(raw.len().next_multiple_of(0x10), 0);
        self.header.metadata_size = u32::try_from(raw.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        self.file.write_all(&raw)
    }
    /// Runs zstd once and passes on what it made. Returns what zstd returns.
    fn run(
        &mut self,
        step: impl FnOnce(&mut Encoder<'static>, &mut OutBuffer<'_, Vec<u8>>) -> io::Result<usize>,
    ) -> io::Result<usize> {
        self.output.clear();
        let left = step(&mut self.encoder, &mut OutBuffer::around(&mut self.output))?;
        self.file.write_all(&self.output)?;
        self.current.0 += self.output.len() as u32;
        self.header.compressed_size += self.output.len() as u64;
        Ok(left)
    }
    fn compress(&mut self, mut data: &[u8]) -> io::Result<()> {
        if !self.started {
            self.started = true;
            self.write_metadata()?;
        }
        while !data.is_empty() {
            let space = self.frame_size - self.current.1 as usize;
            let mut input = InBuffer::around(&data[..data.len().min(space)]);
            self.run(|encoder, output| encoder.run(&mut input, output))?;
            let used = input.pos();
            data = &data[used..];
            self.current.1 += used as u32;
            self.header.size += used as u64;
            if self.current.1 as usize == self.frame_size {
                self.end_frame()?;
            }
        }
        Ok(())
    }
    fn end_frame(&mut self) -> io::Result<()> {
        if self.frames.len() == MAX_FRAMES {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "too many frames for a Z3DS file"));
        }
        while self.run(|encoder, output| encoder.finish(output, false))? != 0 {}
        self.encoder.reinit()?;
        self.frames.push(std::mem::take(&mut self.current));
        Ok(())
    }
    fn seek_table(&self) -> Vec<u8> {
        let entries_size = self.frames.len() * 8;
        let mut table = Vec::with_capacity(TABLE_HEAD_SIZE + entries_size + TABLE_FOOTER_SIZE);
        table.extend(TABLE_MAGIC.to_le_bytes());
        table.extend(((entries_size + TABLE_FOOTER_SIZE) as u32).to_le_bytes());
        for (compressed, size) in &self.frames {
            table.extend(compressed.to_le_bytes());
            table.extend(size.to_le_bytes());
        }
        table.extend((self.frames.len() as u32).to_le_bytes());
        // No checksums.
        table.push(0);
        table.extend(TABLE_END_MAGIC.to_le_bytes());
        table
    }
}
impl<W: Write + Seek> Write for Z3dsWriter<W> {
    /// Takes all of it.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.guard(|this| this.compress(data))?;
        Ok(data.len())
    }
    /// Only what zstd has given out already: to end a frame early would make the file larger.
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// `progress` gets bytes done and total, and returns `false` to cancel. The size of the frames is the one for this magic.
///
/// If it fails or is cancelled ([`io::ErrorKind::Interrupted`]), an old file at `to` stays, and there is no new one.
/// Where the storage of Android has the file there is none at all then.
pub fn compress_z3ds(
    from: &dyn RandomRead,
    to: &Path,
    magic: [u8; 4],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    compress_z3ds_with(from, to, magic, &Z3dsMetadata::default(), progress)
}
/// [`compress_z3ds`] with values for the metadata, which come after those that [`Z3dsWriter`] adds itself.
pub fn compress_z3ds_with(
    from: &dyn RandomRead,
    to: &Path,
    magic: [u8; 4],
    metadata: &Z3dsMetadata,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    if Header::read(from)?.is_some() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the file is compressed already"));
    }
    // A CIA is only read from front to back.
    let frame_size = if magic == *b"CIA\0" {
        Z3dsWriter::<io::Empty>::CIA_FRAME_SIZE
    } else {
        Z3dsWriter::<io::Empty>::DEFAULT_FRAME_SIZE
    };
    let total = from.len();
    write_whole(to, |file| {
        let mut writer = Z3dsWriter::new(file, magic, frame_size)?;
        for (name, value) in metadata.iter() {
            writer.metadata().add(name, value);
        }
        copy_all(from, &mut |data| writer.write_all(data), &mut |done| progress(done, total))?;
        writer.finish().map(drop)
    })
}

/// The content of a Z3DS file as a file of its own. For the rest see [`compress_z3ds`].
pub fn decompress_z3ds(
    from: Arc<dyn RandomRead>,
    to: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> io::Result<()> {
    let Some(from) = open_z3ds(from)? else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the file is not compressed"));
    };
    let total = from.len();
    write_whole(to, |file| copy_all(&*from, &mut |data| file.write_all(data), &mut |done| progress(done, total)))
}

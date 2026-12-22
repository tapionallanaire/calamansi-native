// SPDX-License-Identifier: GPL-3.0-or-later
//! `zstd_compression.cpp`: zstd in memory, and as a stream for data that is too big to be held twice.

use super::invalid;
use std::io::{self, BufReader, BufWriter, Read, Write};
use zstd::stream::{read::Decoder, write::Encoder};
use zstd::zstd_safe::{CParameter, get_frame_content_size};

const BUFFER_SIZE: usize = 128 * 1024;

/// With a checksum. `level` is brought into the range that zstd has; 0 is its default. Empty only if zstd fails, which
/// is logged: a frame has at least a header.
pub fn compress(data: &[u8], level: i32) -> Vec<u8> {
    let range = zstd::compression_level_range();
    let result = zstd::bulk::Compressor::new(level.clamp(*range.start(), *range.end())).and_then(|mut compressor| {
        compressor.set_parameter(CParameter::ChecksumFlag(true))?;
        compressor.compress(data)
    });
    result.unwrap_or_else(|error| {
        log::error!("zstd could not compress {} bytes: {error}", data.len());
        Vec::new()
    })
}

/// `limit` bounds the output, because the data may come from an untrusted file.
///
/// The data must say its size, as that of [`compress`] does. That of a [`ZstdWriter`] does not.
pub fn decompress(data: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let size = get_frame_content_size(data).map_err(|_| invalid("not zstd data"))?;
    let size = size.ok_or_else(|| invalid("zstd data that does not say its size"))?;
    let size = usize::try_from(size).ok().filter(|size| *size <= limit);
    let size = size.ok_or_else(|| invalid("zstd data that is larger than allowed"))?;
    let out = zstd::bulk::decompress(data, size)?;
    if out.len() != size {
        return Err(invalid("zstd data of another size than it says"));
    }
    Ok(out)
}

/// Reads what a [`ZstdWriter`] wrote. Large reads go straight into the memory of the caller.
///
/// Data that is cut off or damaged is an error. The checksum is at the very end, so only a read that finds the end
/// has checked it: read once more after the last byte.
pub type ZstdReader<R> = BufReader<Decoder<'static, BufReader<R>>>;

pub fn zstd_reader<R: Read>(source: R) -> io::Result<ZstdReader<R>> {
    let decoder = Decoder::with_buffer(BufReader::with_capacity(BUFFER_SIZE, source))?;
    Ok(BufReader::with_capacity(BUFFER_SIZE, decoder))
}

/// Compresses what is written to it, with the default level and a checksum, and passes it on in small pieces.
///
/// Once the sink has failed it is not called again, and every later call fails.
pub struct ZstdWriter<W: Write> {
    encoder: BufWriter<Encoder<'static, Sink<W>>>,
}
impl<W: Write> ZstdWriter<W> {
    pub fn new(sink: W) -> io::Result<Self> {
        let mut encoder = Encoder::new(Sink { sink, failed: false }, zstd::DEFAULT_COMPRESSION_LEVEL)?;
        encoder.include_checksum(true)?;
        Ok(Self { encoder: BufWriter::with_capacity(BUFFER_SIZE, encoder) })
    }
    /// Writes the end with the checksum. Without this the data counts as cut off.
    pub fn finish(self) -> io::Result<W> {
        let encoder = self.encoder.into_inner().map_err(|error| error.into_error())?;
        Ok(encoder.finish()?.sink)
    }
}
impl<W: Write> Write for ZstdWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.encoder.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.encoder.flush()
    }
}

/// The encoder would offer the same bytes again after an error.
struct Sink<W> {
    sink: W,
    failed: bool,
}
impl<W> Sink<W> {
    fn call<T>(&mut self, call: impl FnOnce(&mut W) -> io::Result<T>) -> io::Result<T> {
        if self.failed {
            return Err(io::Error::other("an earlier write has failed"));
        }
        let result = call(&mut self.sink);
        self.failed = result.as_ref().is_err_and(|error| error.kind() != io::ErrorKind::Interrupted);
        result
    }
}
impl<W: Write> Write for Sink<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.call(|sink| match sink.write(data)? {
            0 if !data.is_empty() => Err(io::ErrorKind::WriteZero.into()),
            written => Ok(written),
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.call(W::flush)
    }
}

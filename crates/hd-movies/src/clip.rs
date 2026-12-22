//! A movie's clip as zakuro_gpu::movie plays it: `<name>.h264`, Annex B with a key frame (its SPS and PPS before it)
//! now and then, and `<name>.units`, a little-endian u64 for where each picture's access unit starts, shifted left
//! by one with the low bit set on key frames, then one for the end.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub struct ClipWriter {
    base: PathBuf,
    file: BufWriter<File>,
    written: u64,
    config: Vec<u8>,
    units: Vec<u64>,
}

impl ClipWriter {
    /// `base` is the clip's path without an extension.
    pub fn create(base: &Path) -> Result<ClipWriter, String> {
        let path = base.with_extension("h264");
        let file = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(ClipWriter { base: base.to_owned(), file: BufWriter::new(file), written: 0, config: Vec::new(), units: Vec::new() })
    }

    /// the SPS and PPS, written before every key frame from now on so that any of them can be played from.
    pub fn config(&mut self, data: &[u8]) {
        self.config = data.to_vec();
    }

    /// the next picture's access unit.
    pub fn unit(&mut self, data: &[u8], key: bool) -> Result<(), String> {
        self.units.push(self.written << 1 | key as u64);
        let config = if key { self.config.as_slice() } else { &[] };
        for part in [config, data] {
            self.file.write_all(part).map_err(|e| format!("writing the video: {e}"))?;
            self.written += part.len() as u64;
        }
        Ok(())
    }

    /// writes the units; how many pictures there are.
    pub fn finish(mut self) -> Result<usize, String> {
        if self.units.first().is_none_or(|unit| unit & 1 == 0) {
            return Err("the encoder's first picture is not a key frame".into());
        }
        let count = self.units.len();
        self.units.push(self.written << 1);
        let words: Vec<u8> = self.units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
        self.file.flush().and_then(|()| std::fs::write(self.base.with_extension("units"), words)).map_err(|e| format!("writing the video: {e}"))?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_say_where_each_picture_starts_and_which_are_key_frames() {
        let dir = std::env::temp_dir().join(format!("hd-movies-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("s01");
        let mut clip = ClipWriter::create(&base).unwrap();
        clip.config(b"spspps");
        clip.unit(b"key", true).unwrap();
        clip.unit(b"more", false).unwrap();
        clip.unit(b"key", true).unwrap();
        assert_eq!(clip.finish().unwrap(), 3);
        assert_eq!(std::fs::read(base.with_extension("h264")).unwrap(), b"spsppskeymorespsppskey");
        let units = std::fs::read(base.with_extension("units")).unwrap();
        let words: Vec<u64> = units.chunks(8).map(|word| u64::from_le_bytes(word.try_into().unwrap())).collect();
        assert_eq!(words, [1, 9 << 1, 13 << 1 | 1, 22 << 1]);

        let mut clip = ClipWriter::create(&base).unwrap();
        clip.unit(b"more", false).unwrap();
        assert!(clip.finish().is_err(), "a clip that can't be played from its start");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

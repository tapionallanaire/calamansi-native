//! Recall Fate's checkpoint memory: a whole copy at the start of each turn (a key), then for each
//! action only the 4 KiB pages that changed since the checkpoint before it (a delta), both LZ4
//! compressed. Which pages changed is told by a 64-bit hash of each page, kept for the newest
//! checkpoint, so no second copy of the console's memory is needed. Going back to a checkpoint
//! decompresses its turn's key and lays the deltas up to it over that, in order.
//!
//! (Keeping changed pages XORed with their old contents was tried on the Thor, 2026-11-16: no
//! smaller, as the pages an action changes are rewritten whole, frame and audio buffers mostly,
//! and it needs a plain copy of the memory. On the first map an action keeps about 4.6 MB, the
//! first of a turn about 9.5 MB, a key about 24 MB.)

/// the four memories a save state holds: FCRAM, VRAM, DSP RAM, AXI WRAM
pub const MEMORIES: usize = 4;
pub const PAGE: usize = 4096;

pub type Hashes = [Vec<u64>; MEMORIES];
pub type Memories = [Vec<u8>; MEMORIES];

pub enum Pages {
    /// each memory whole, compressed
    Key([Vec<u8>; MEMORIES]),
    /// (memory, page) for each page that changed, and those pages one after another, compressed
    Delta { pages: Vec<(u8, u32)>, data: Vec<u8> },
}

impl Pages {
    pub fn is_key(&self) -> bool {
        matches!(self, Pages::Key(_))
    }

    /// what it keeps in memory
    pub fn bytes(&self) -> usize {
        match self {
            Pages::Key(memories) => memories.iter().map(Vec::len).sum(),
            Pages::Delta { pages, data } => pages.len() * 8 + data.len(),
        }
    }

    /// pages that changed in each memory (a key: none)
    pub fn changed(&self) -> [usize; MEMORIES] {
        let mut out = [0; MEMORIES];
        if let Pages::Delta { pages, .. } = self {
            for &(m, _) in pages {
                out[m as usize] += 1;
            }
        }
        out
    }
}

/// a checkpoint's console but its memories (System::save_core) and its memories (whole, or the
/// pages that changed since the checkpoint before it), both LZ4. They are compressed on a thread of
/// their own after the emulation thread copied them, while the game goes on (an action's took
/// ~100 ms of one frame on the Duo before, a turn's key ~165 ms, 2026-12-04); a restore waits.
pub enum Packed {
    Ready { state: Vec<u8>, pages: Pages },
    Packing(std::thread::JoinHandle<Packing>),
    /// the compressing thread died: the checkpoint cannot be gone back to
    Failed,
}

/// what a checkpoint's thread gives back: the compressed console and memories, and for a key, the
/// hashes the next delta is taken against and the copy of memory it was made from, for the next key
pub struct Packing {
    pub state: Vec<u8>,
    pub pages: Pages,
    pub key: Option<(Hashes, Memories)>,
}

impl Packed {
    /// the bytes kept, none counted while still compressing
    pub fn bytes(&self) -> usize {
        match self {
            Packed::Ready { state, pages } => state.len() + pages.bytes(),
            Packed::Packing(_) | Packed::Failed => 0,
        }
    }

    pub fn is_key(&self) -> bool {
        matches!(self, Packed::Ready { pages, .. } if pages.is_key())
    }

    /// waits for the compressing thread, if it still runs, and gives a key's hashes and copy of
    /// memory back; an error when it died, which leaves the checkpoint lost
    pub fn settle(&mut self) -> Result<Option<(Hashes, Memories)>, String> {
        if !matches!(self, Packed::Packing(_)) {
            return Ok(None);
        }
        let Packed::Packing(thread) = std::mem::replace(self, Packed::Failed) else { unreachable!("packing") };
        let Packing { state, pages, key } = thread.join().map_err(|_| "the thread compressing it died".to_string())?;
        *self = Packed::Ready { state, pages };
        Ok(key)
    }

    pub fn ready(&self) -> Result<(&[u8], &Pages), String> {
        match self {
            Packed::Ready { state, pages } => Ok((state, pages)),
            Packed::Packing(_) => Err("A checkpoint is still being kept".into()),
            Packed::Failed => Err("A checkpoint was lost".into()),
        }
    }
}

/// a page's hash (word-wise multiply-rotate; a collision would keep a stale page, at odds of about
/// one in 2^64 per page). four running hashes side by side, which the CPU works on at once, as
/// hashing all of memory is most of what a checkpoint does on the emulation thread. hashes are
/// only ever compared with others this build made (never saved).
fn hash(page: &[u8]) -> u64 {
    const K: u64 = 0xA076_1D64_78BD_642F;
    let step = |h: u64, word: u64| (h.rotate_left(23) ^ word).wrapping_mul(K);
    let mut lanes = [0x9E37_79B9_7F4A_7C15u64 ^ page.len() as u64, 1, 2, 3];
    let (blocks, rest) = page.as_chunks::<32>();
    for block in blocks {
        for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = step(*lane, u64::from_le_bytes(*word));
        }
    }
    let h = rest.iter().fold(lanes.into_iter().fold(0, step), |h, &b| step(h, b as u64));
    h ^ (h >> 29)
}

/// each page's hash, on the pool's threads
pub fn hashes(memory: &[u8]) -> Vec<u64> {
    use rayon::prelude::*;
    memory.par_chunks(PAGE).map(hash).collect()
}

/// copies the memories into `into` (its buffers kept from the last copy, so no new memory is
/// touched), on the pool's threads: what a key takes at its moment, compressed later
pub fn copy(memories: [&[u8]; MEMORIES], into: &mut Memories) {
    use rayon::prelude::*;
    const PIECE: usize = 1 << 20;
    for (memory, copy) in memories.iter().zip(into.iter_mut()) {
        copy.resize(memory.len(), 0);
        copy.par_chunks_mut(PIECE).zip(memory.par_chunks(PIECE)).for_each(|(to, from)| to.copy_from_slice(from));
    }
}

/// the memories as slices
pub fn refs(memories: &Memories) -> [&[u8]; MEMORIES] {
    [&memories[0], &memories[1], &memories[2], &memories[3]]
}

/// a key of the memories, and their hashes
pub fn key(memories: [&[u8]; MEMORIES]) -> (Pages, Hashes) {
    (Pages::Key(memories.map(lz4_flex::compress_prepend_size)), memories.map(hashes))
}

/// the pages that changed since a checkpoint, copied out of memory but not yet compressed, which
/// can wait for another thread: the copy is what has to be taken at the moment itself
pub struct Changed {
    pages: Vec<(u8, u32)>,
    raw: Vec<u8>,
}

impl Changed {
    /// the bytes copied
    pub fn bytes(&self) -> usize {
        self.raw.len()
    }

    pub fn compress(self) -> Pages {
        Pages::Delta { pages: self.pages, data: lz4_flex::compress_prepend_size(&self.raw) }
    }
}

/// the pages that changed since `last` (the newest checkpoint's hashes, which become these
/// memories' own)
pub fn delta(memories: [&[u8]; MEMORIES], last: &mut Hashes) -> Changed {
    let mut pages = Vec::new();
    let mut raw = Vec::new();
    for (m, memory) in memories.iter().enumerate() {
        let now = hashes(memory);
        if last[m].len() != now.len() {
            last[m] = vec![!0; now.len()];
        }
        for (p, (h, page)) in now.iter().zip(memory.chunks(PAGE)).enumerate() {
            if last[m][p] != *h {
                pages.push((m as u8, p as u32));
                raw.extend_from_slice(page);
            }
        }
        last[m] = now;
    }
    Changed { pages, raw }
}

/// a checkpoint as Recall Fate's trim sees it (recall.rs keeps the policy's limits)
#[derive(Clone, Copy, Debug)]
pub struct Held {
    pub turn: u16,
    pub bytes: usize,
    /// compressed and readable, so it can be merged
    pub ready: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Trim {
    /// the oldest turn goes whole
    OldestTurn,
    /// the checkpoint at this index (an action's, in the only turn left) goes, merged into the
    /// next, which keeps the chain from the turn's key whole
    MergeAction(usize),
    /// over the bytes, but nothing more can go: the turn's key and the newest checkpoint stay
    Over,
}

/// what to drop next so the checkpoints (oldest first) keep to `max_turns` turns and, with
/// `scratch` (the copy of memory and hashes kept beside them), to `max_bytes`; None when they do
pub fn next_trim(held: &[Held], scratch: usize, max_turns: usize, max_bytes: usize) -> Option<Trim> {
    let mut turns: Vec<u16> = held.iter().map(|h| h.turn).collect();
    turns.dedup();
    if turns.len() > max_turns {
        return Some(Trim::OldestTurn);
    }
    if held.iter().map(|h| h.bytes).sum::<usize>() + scratch <= max_bytes {
        return None;
    }
    if turns.len() > 1 {
        return Some(Trim::OldestTurn);
    }
    // the only turn: index 0 is its key, the last the newest; an action's checkpoint between them
    // goes into the next, both compressed (only the newest can still be compressing)
    match held {
        [_, older, newer, _, ..] if older.ready && newer.ready => Some(Trim::MergeAction(1)),
        _ => Some(Trim::Over),
    }
}

/// one delta for two following each other (the newer's pages winning), so the checkpoint between
/// them can go while the chain still rebuilds the newer one. `sizes` are the memories' lengths,
/// which tell how long each memory's last page is
pub fn merge(older: &Pages, newer: &Pages, sizes: [usize; MEMORIES]) -> Result<Pages, String> {
    let mut merged = std::collections::BTreeMap::new();
    for pages in [older, newer] {
        let Pages::Delta { pages, data } = pages else { return Err("only deltas can be merged, not a key".into()) };
        let raw = lz4_flex::decompress_size_prepended(data).map_err(|e| format!("a checkpoint is damaged, {e}"))?;
        let mut at = 0;
        for &(m, p) in pages {
            let size = *sizes.get(m as usize).ok_or("a checkpoint names a memory that is not there")?;
            let start = p as usize * PAGE;
            let len = size.min(start + PAGE).checked_sub(start).ok_or("a checkpoint names a page that is not there")?;
            merged.insert((m, p), raw.get(at..at + len).ok_or("a checkpoint is short")?.to_vec());
            at += len;
        }
    }
    let pages: Vec<(u8, u32)> = merged.keys().copied().collect();
    let raw: Vec<u8> = merged.into_values().flatten().collect();
    Ok(Pages::Delta { pages, data: lz4_flex::compress_prepend_size(&raw) })
}

/// the memories at the end of a chain: a key, then the deltas after it, oldest first
pub fn rebuild(chain: &[&Pages]) -> Result<Memories, String> {
    let Some(Pages::Key(key)) = chain.first() else { return Err("the checkpoint's turn has no key".into()) };
    let mut out: Memories = Default::default();
    for (m, compressed) in key.iter().enumerate() {
        out[m] = lz4_flex::decompress_size_prepended(compressed).map_err(|e| format!("a checkpoint is damaged, {e}"))?;
    }
    for pages in &chain[1..] {
        let Pages::Delta { pages, data } = pages else { return Err("a key inside a turn's chain".into()) };
        let raw = lz4_flex::decompress_size_prepended(data).map_err(|e| format!("a checkpoint is damaged, {e}"))?;
        let mut at = 0;
        for &(m, p) in pages {
            let memory = out.get_mut(m as usize).ok_or("a checkpoint names a memory that is not there")?;
            let start = p as usize * PAGE;
            let end = (start + PAGE).min(memory.len());
            let len = end.checked_sub(start).ok_or("a checkpoint names a page that is not there")?;
            memory[start..end].copy_from_slice(raw.get(at..at + len).ok_or("a checkpoint is short")?);
            at += len;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_deltas_rebuilds_each_checkpoint() {
        let mut now: Memories = [vec![0u8; 10 * PAGE], vec![7u8; 3 * PAGE + 100], vec![1u8; PAGE], vec![2u8; 50]];
        let (k, mut last) = key(refs(&now));
        let first = now.clone();
        now[0][5 * PAGE + 3] = 9;
        now[1][3 * PAGE + 99] = 4; // the short last page
        let second = now.clone();
        let d1 = delta(refs(&now), &mut last).compress();
        assert_eq!(d1.changed(), [1, 1, 0, 0]);
        now[0][5 * PAGE + 3] = 0; // back as it was in the key
        now[3][10] = 8;
        let d2 = delta(refs(&now), &mut last).compress();
        assert_eq!(d2.changed(), [1, 0, 0, 1]);
        let d3 = delta(refs(&now), &mut last).compress();
        assert_eq!(d3.changed(), [0; MEMORIES]);
        assert_eq!(rebuild(&[&k]).unwrap(), first);
        assert_eq!(rebuild(&[&k, &d1]).unwrap(), second);
        assert_eq!(rebuild(&[&k, &d1, &d2, &d3]).unwrap(), now);
        assert!(rebuild(&[&d1]).is_err());
        assert!(k.bytes() < now.iter().map(Vec::len).sum::<usize>());
    }

    const MB: usize = 1 << 20;

    fn held(turn: u16, mb: usize) -> Held {
        Held { turn, bytes: mb * MB, ready: true }
    }

    #[test]
    fn the_oldest_turn_goes_past_the_turns() {
        let kept = [held(1, 24), held(1, 5), held(2, 24), held(3, 24)];
        assert_eq!(next_trim(&kept, 0, 3, 512 * MB), None);
        assert_eq!(next_trim(&kept, 0, 2, 512 * MB), Some(Trim::OldestTurn));
    }

    /// checkpoints still compressing and the copy of memory beside them count against the bytes
    #[test]
    fn compressing_checkpoints_and_scratch_count() {
        let mut kept = vec![held(1, 200), held(2, 200)];
        assert_eq!(next_trim(&kept, 0, 5, 512 * MB), None);
        assert_eq!(next_trim(&kept, 135 * MB, 5, 512 * MB), Some(Trim::OldestTurn), "the copy of memory kept for the next key");
        kept.push(Held { turn: 3, bytes: 135 * MB, ready: false });
        assert_eq!(next_trim(&kept, 0, 5, 512 * MB), Some(Trim::OldestTurn), "a key still compressing");
    }

    /// one turn over the bytes loses its oldest action, never its key or newest checkpoint
    #[test]
    fn one_turn_over_the_bytes_loses_its_oldest_action() {
        let kept = [held(4, 24), held(4, 100), held(4, 100), held(4, 100)];
        assert_eq!(next_trim(&kept, 0, 5, 300 * MB), Some(Trim::MergeAction(1)));
        assert_eq!(next_trim(&kept, 0, 5, 400 * MB), None);
        // only the key, one action and the newest (still compressing): nothing can go
        let few = [held(4, 24), held(4, 100), Held { turn: 4, bytes: 200 * MB, ready: false }];
        assert_eq!(next_trim(&few, 0, 5, 300 * MB), Some(Trim::Over));
        assert_eq!(next_trim(&few[..2], 0, 5, 100 * MB), Some(Trim::Over));
        // a lost checkpoint cannot be merged
        let lost = [held(4, 24), Held { turn: 4, bytes: 0, ready: false }, held(4, 300), held(4, 1)];
        assert_eq!(next_trim(&lost, 0, 5, 300 * MB), Some(Trim::Over));
    }

    /// two deltas merged rebuild the newer checkpoint as the two did, the short last page too;
    /// a key cannot be merged
    #[test]
    fn merged_deltas_rebuild_the_newer_checkpoint() {
        let mut now: Memories = [vec![0u8; 10 * PAGE], vec![7u8; 3 * PAGE + 100], vec![1u8; PAGE], vec![2u8; 50]];
        let sizes = now.each_ref().map(Vec::len);
        let (k, mut last) = key(refs(&now));
        now[0][5 * PAGE + 3] = 9;
        now[1][3 * PAGE + 99] = 4;
        let d1 = delta(refs(&now), &mut last).compress();
        now[0][5 * PAGE + 3] = 6; // the same page again: the newer wins
        now[3][10] = 8;
        let d2 = delta(refs(&now), &mut last).compress();
        let merged = merge(&d1, &d2, sizes).unwrap();
        assert_eq!(merged.changed(), [1, 1, 0, 1]);
        assert_eq!(rebuild(&[&k, &merged]).unwrap(), now);
        now[2][0] = 3;
        let d3 = delta(refs(&now), &mut last).compress();
        assert_eq!(rebuild(&[&k, &merged, &d3]).unwrap(), now);
        assert!(merge(&k, &d2, sizes).is_err());
        assert!(merge(&d1, &d2, [0; MEMORIES]).is_err(), "pages past the memories");
    }

    /// the pool's hashes are each page's own, the short last page's too, and differ where one
    /// byte does, in each lane and the tail
    #[test]
    fn hashes_are_each_pages_own() {
        let memory: Vec<u8> = (0..3 * PAGE + 100).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]).collect();
        let pooled = hashes(&memory);
        let own: Vec<u64> = memory.chunks(PAGE).map(hash).collect();
        assert_eq!(pooled, own);
        assert_eq!(pooled.len(), 4);
        for at in [0, 8, 16, 24, 33, PAGE - 1] {
            let mut changed = memory[..PAGE].to_vec();
            changed[at] ^= 1;
            assert_ne!(hash(&changed), own[0], "byte {at}");
        }
        let mut tail = memory[3 * PAGE..].to_vec();
        tail[99] ^= 1;
        assert_ne!(hash(&tail), own[3], "the short page's last byte");
    }

    fn packed(memories: &Memories, last: &mut Hashes) -> Packed {
        let changed = delta(refs(memories), last);
        Packed::Packing(std::thread::spawn(move || Packing { state: vec![1, 2, 3], pages: changed.compress(), key: None }))
    }

    /// a key made on a thread from a copy of memory rebuilds the memories as they were at the
    /// copy, whatever is written after it, and gives back hashes the next delta goes by and the
    /// copy, which the next copy reuses
    #[test]
    fn keys_from_a_copy_are_the_moment_copied() {
        let mut now: Memories = [vec![3u8; 10 * PAGE], vec![7u8; 3 * PAGE + 100], vec![1u8; PAGE], vec![2u8; 50]];
        let mut taken: Memories = Default::default();
        copy(refs(&now), &mut taken);
        let moment = now.clone();
        let mut packed = Packed::Packing(std::thread::spawn(move || {
            let (pages, hashes) = key(refs(&taken));
            Packing { state: vec![9], pages, key: Some((hashes, taken)) }
        }));
        now[0][4 * PAGE] = 1; // written while the thread compresses
        let (mut hashes, mut kept) = packed.settle().unwrap().expect("a key's hashes and copy");
        let (_, pages) = packed.ready().unwrap();
        assert!(packed.is_key());
        assert_eq!(rebuild(&[pages]).unwrap(), moment);
        let d = delta(refs(&now), &mut hashes).compress();
        assert_eq!(d.changed(), [1, 0, 0, 0], "the write after the copy");
        let buffer = kept[0].as_ptr();
        now[2][0] = 4;
        copy(refs(&now), &mut kept);
        assert_eq!(kept, now);
        assert_eq!(kept[0].as_ptr(), buffer, "the copy's memory reused");
    }

    /// an action's pages compressed on their own thread are ready once settled, the same as
    /// compressed at once; while compressing they count no bytes and cannot be read; a thread
    /// that died leaves the checkpoint lost, which a restore reports
    #[test]
    fn checkpoints_compressed_on_a_thread_settle() {
        let mut now: Memories = [vec![0u8; 10 * PAGE], vec![7u8; 3 * PAGE + 100], vec![1u8; PAGE], vec![2u8; 50]];
        let (k, mut last) = key(refs(&now));
        now[0][2 * PAGE] = 5;
        let mut later = packed(&now, &mut last);
        assert!(!later.is_key());
        assert!(later.settle().unwrap().is_none());
        let (state, pages) = later.ready().expect("settled");
        assert_eq!(state, &[1, 2, 3]);
        assert_eq!(pages.changed(), [1, 0, 0, 0]);
        assert_eq!(rebuild(&[&k, pages]).unwrap(), now);
        assert!(later.bytes() > 3);
        // still compressing: nothing counted, nothing read
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let mut pending = Packed::Packing(std::thread::spawn(move || {
            wait.recv().unwrap();
            Packing { state: Vec::new(), pages: Pages::Delta { pages: Vec::new(), data: Vec::new() }, key: None }
        }));
        assert_eq!(pending.bytes(), 0);
        assert!(pending.ready().is_err());
        gate.send(()).unwrap();
        pending.settle().unwrap();
        assert!(pending.ready().is_ok());
        // a thread that died
        let mut lost = Packed::Packing(std::thread::spawn(|| -> Packing { panic!("compressing failed") }));
        assert!(lost.settle().is_err());
        assert!(matches!(lost, Packed::Failed));
        assert!(lost.ready().is_err());
    }
}


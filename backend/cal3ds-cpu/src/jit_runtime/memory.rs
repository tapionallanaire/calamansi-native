// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: memory for code, and the table of code by guest address.

#[cfg(unix)]
use libc::{MAP_ANONYMOUS, MAP_FAILED, MAP_NORESERVE, MAP_PRIVATE, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
use parking_lot::Mutex;

/// Whether translated code runs here.
pub const RUNS: bool = cfg!(all(target_arch = "aarch64", any(target_os = "linux", target_os = "android")));

/// Memory for code, if possible in the first 4 GiB: an address in it is 32 bits then, which is what an [`EntryTable`]
/// holds. Where code does not run it is memory like any other, for tests of what is written there.
pub struct CodeMemory {
    start: usize,
    len: usize,
    #[cfg(not(unix))]
    _memory: Box<[u128]>,
}

impl CodeMemory {
    /// How far a branch reaches.
    pub const MOST: usize = 128 << 20;

    #[cfg(unix)]
    pub fn new(len: usize) -> Option<Self> {
        const STEP: usize = 32 << 20;
        let protection = PROT_READ | PROT_WRITE | if RUNS { PROT_EXEC } else { 0 };
        // SAFETY: without MAP_FIXED a mapping takes no place that is in use; only what was mapped here is unmapped.
        unsafe {
            let map = |at: usize| libc::mmap(at as *mut _, len, protection, MAP_ANONYMOUS | MAP_PRIVATE, -1, 0);
            let mut at = ((1usize << 32) - len) & !(STEP - 1);
            while at >= 0x4000_0000 {
                // Asked for as a wish: where it is not granted the memory is somewhere else.
                let memory = map(at);
                if memory == MAP_FAILED {
                    return None;
                }
                if memory as usize == at {
                    return Some(Self { start: at, len });
                }
                libc::munmap(memory, len);
                at -= STEP;
            }
            let memory = map(0);
            (memory != MAP_FAILED).then_some(Self { start: memory as usize, len })
        }
    }
    #[cfg(not(unix))]
    pub fn new(len: usize) -> Option<Self> {
        let mut memory = vec![0u128; len.div_ceil(16)].into_boxed_slice();
        Some(Self { start: memory.as_mut_ptr() as usize, len, _memory: memory })
    }

    pub fn is_low(&self) -> bool {
        self.start + self.len <= 1 << 32
    }
    pub fn start(&self) -> usize {
        self.start
    }
    pub fn end(&self) -> usize {
        self.start + self.len
    }

    fn check(&self, at: usize, words: usize) {
        assert!(at.is_multiple_of(4) && at >= self.start && at + words * 4 <= self.end(), "{at:#x} is not in the code");
    }
    pub fn read(&self, at: usize) -> u32 {
        self.check(at, 1);
        // SAFETY: checked.
        unsafe { (at as *const u32).read() }
    }
    pub fn words(&self, at: usize, count: usize) -> &[u32] {
        self.check(at, count);
        // SAFETY: checked, and written only through `&mut self`.
        unsafe { std::slice::from_raw_parts(at as *const u32, count) }
    }
    /// The processor has to be told of it: [`sync_words`] or `sync_instruction_cache`.
    pub fn write(&mut self, at: usize, words: &[u32]) {
        self.check(at, words.len());
        // SAFETY: checked.
        unsafe { (at as *mut u32).copy_from_nonoverlapping(words.as_ptr(), words.len()) };
    }
    /// Tells the processor of new code.
    pub fn sync(&self, at: usize, bytes: usize) {
        self.check(at, bytes / 4);
        // SAFETY: checked.
        unsafe { cal3ds_common::host::sync_instruction_cache(at as *const u8, bytes) };
    }
    /// Tells it of single words. As [`Self::sync`], but with the waiting done once for all of them.
    pub fn sync_words(&self, words: &[usize]) {
        if words.is_empty() {
            return;
        }
        words.iter().for_each(|&at| self.check(at, 1));
        #[cfg(all(target_arch = "aarch64", unix))]
        // SAFETY: the words are mapped. The instructions change no memory.
        unsafe {
            use std::arch::asm;
            let cache_type: u64;
            asm!("mrs {}, ctr_el0", out(reg) cache_type, options(nomem, nostack, preserves_flags));
            let (clean, invalidate) = (cache_type >> 28 & 1 == 0, cache_type >> 29 & 1 == 0);
            if clean {
                for at in words {
                    asm!("dc cvau, {}", in(reg) *at, options(nostack, preserves_flags));
                }
            }
            asm!("dsb ish", options(nostack, preserves_flags));
            if invalidate {
                for at in words {
                    asm!("ic ivau, {}", in(reg) *at, options(nostack, preserves_flags));
                }
                asm!("dsb ish", options(nostack, preserves_flags));
            }
            asm!("isb", options(nostack, preserves_flags));
        }
    }
}

#[cfg(unix)]
impl Drop for CodeMemory {
    fn drop(&mut self) {
        // SAFETY: mapped by `new`, and nothing runs in it any more.
        unsafe { libc::munmap(self.start as *mut _, self.len) };
    }
}

/// Code by guest address: 32 bits for every address there is, so that whatever a program jumps to, also Thumb code or
/// nothing that makes sense, is told apart without being looked at. The table is 16 GiB of the host's address space, of
/// which only what is looked at gets memory, 64 KiB at a time: the rest faults, and whoever handles the fault calls
/// [`Self::populate`] and has the load made again. What has no code yet holds the place of the code that sees to it.
pub struct EntryTable {
    memory: usize,
    state: Mutex<TableState>,
}

struct TableState {
    closed: bool,
    missing: u32,
    populated: Box<[bool]>,
}

impl EntryTable {
    const LEN: usize = 1 << 34;
    /// Of the guest's addresses.
    const CHUNK_BITS: u32 = 14;
    const CHUNK_BYTES: usize = 4 << Self::CHUNK_BITS;

    /// `None` where the host has no room for it.
    #[cfg(unix)]
    pub fn new() -> Option<Self> {
        let flags = MAP_ANONYMOUS | MAP_PRIVATE | MAP_NORESERVE;
        // SAFETY: a new mapping, away from all others.
        let memory = unsafe { libc::mmap(std::ptr::null_mut(), Self::LEN, PROT_NONE, flags, -1, 0) };
        let populated = vec![false; 1 << (32 - Self::CHUNK_BITS)].into_boxed_slice();
        let state = Mutex::new(TableState { closed: false, missing: 0, populated });
        (memory != MAP_FAILED).then_some(Self { memory: memory as usize, state })
    }
    #[cfg(not(unix))]
    pub fn new() -> Option<Self> {
        None
    }

    pub fn base(&self) -> *const u32 {
        self.memory as *const u32
    }

    /// `false` where the host has no memory left. (The C++ does not look, and would fault for ever.)
    fn protect(&self, first: usize, chunks: usize, open: bool) -> bool {
        #[cfg(unix)]
        // SAFETY: within the mapping.
        return unsafe {
            let at = (self.memory + first * Self::CHUNK_BYTES) as *mut _;
            libc::mprotect(at, chunks * Self::CHUNK_BYTES, if open { PROT_READ | PROT_WRITE } else { PROT_NONE }) == 0
        };
        #[cfg(not(unix))]
        unreachable!("there is no table on this host")
    }
    fn chunk(address: u32) -> usize {
        (address >> Self::CHUNK_BITS) as usize
    }
    fn write(&self, address: u32, entry: u32) {
        // SAFETY: the caller has seen to it that the chunk is populated, and holds the lock.
        unsafe { ((self.memory + address as usize * 4) as *mut u32).write(entry) };
    }
    fn fill(&self, chunk: usize, missing: u32) {
        // SAFETY: as in `write`.
        unsafe {
            let entries = (self.memory + chunk * Self::CHUNK_BYTES) as *mut u32;
            std::slice::from_raw_parts_mut(entries, 1 << Self::CHUNK_BITS).fill(missing);
        }
    }

    fn open_locked(&self, state: &mut TableState) -> bool {
        if !std::mem::take(&mut state.closed) {
            return false;
        }
        let mut first = 0;
        for run in state.populated.chunk_by(|a, b| a == b) {
            if run[0] {
                assert!(self.protect(first, run.len(), true), "no memory for a table of code");
            }
            first += run.len();
        }
        true
    }
    fn populate_locked(&self, state: &mut TableState, address: u32) {
        self.open_locked(state);
        let chunk = Self::chunk(address);
        if !state.populated[chunk] {
            assert!(self.protect(chunk, 1, true), "no memory for a table of code");
            state.populated[chunk] = true;
            self.fill(chunk, state.missing);
        }
    }

    /// To be said before anything is looked up.
    pub fn set_missing(&self, entry: u32) {
        self.state.lock().missing = entry;
    }
    pub fn populate(&self, address: u32) {
        self.populate_locked(&mut self.state.lock(), address);
    }
    pub fn set(&self, address: u32, entry: u32) {
        self.populate_locked(&mut self.state.lock(), address);
        self.write(address, entry);
    }
    pub fn reset(&self, address: u32) {
        let state = &mut *self.state.lock();
        self.open_locked(state);
        if state.populated[Self::chunk(address)] {
            self.write(address, state.missing);
        }
    }
    pub fn clear(&self) {
        let state = &mut *self.state.lock();
        self.open_locked(state);
        for chunk in 0..state.populated.len() {
            if state.populated[chunk] {
                self.fill(chunk, state.missing);
            }
        }
    }
    /// From any thread: every look into it faults until it is opened again, which anything that is done to it does too.
    pub fn close(&self) {
        let state = &mut *self.state.lock();
        if !state.closed {
            state.closed = self.protect(0, state.populated.len(), false);
        }
    }
    /// Whether it was closed.
    pub fn open(&self) -> bool {
        self.open_locked(&mut self.state.lock())
    }
}

#[cfg(unix)]
impl Drop for EntryTable {
    fn drop(&mut self) {
        // SAFETY: mapped by `new`, and no code runs that looks into it.
        unsafe { libc::munmap(self.memory as *mut _, Self::LEN) };
    }
}

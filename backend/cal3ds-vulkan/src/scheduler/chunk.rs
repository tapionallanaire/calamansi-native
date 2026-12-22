// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: recorded commands, one after the other in a block of memory that is used again.
//!
//! Thousands are recorded for a frame, so none of them gets an allocation of its own.

use ash::vk;
use std::mem::MaybeUninit;

const SIZE: usize = 0x8000;
const ALIGN: usize = 16;

#[derive(Clone, Copy)]
#[repr(align(16))]
struct Block(#[allow(dead_code)] [u8; ALIGN]);

/// Takes the closure out of its entry, and calls it if there is something to call it with.
type Run = unsafe fn(*mut Header, Option<(&ash::Device, vk::CommandBuffer)>);

struct Header {
    run: Run,
    /// Bytes to the next entry.
    size: usize,
}
#[repr(C)]
struct Entry<F> {
    header: Header,
    command: F,
}

pub(super) struct Chunk {
    data: Box<[MaybeUninit<Block>]>,
    /// Bytes of `data` with entries that were not run yet: always whole ones.
    start: usize,
    end: usize,
}

impl Chunk {
    pub fn new() -> Self {
        Self { data: Box::new_uninit_slice(SIZE / ALIGN), start: 0, end: 0 }
    }
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
    /// Gives the command back if there is no room for it. There is for any in an empty chunk.
    pub fn record<F>(&mut self, command: F) -> Result<(), F>
    where
        F: FnOnce(&ash::Device, vk::CommandBuffer) + Send + 'static,
    {
        const {
            assert!(size_of::<Entry<F>>() <= SIZE && align_of::<Entry<F>>() <= ALIGN, "the closure is too large");
        }
        unsafe fn run<F: FnOnce(&ash::Device, vk::CommandBuffer)>(
            at: *mut Header,
            target: Option<(&ash::Device, vk::CommandBuffer)>,
        ) {
            // SAFETY: `record` wrote an `Entry<F>` there, and nobody reads it a second time.
            let command = unsafe { (&raw const (*at.cast::<Entry<F>>()).command).read() };
            if let Some((device, commands)) = target {
                command(device, commands);
            }
        }
        let size = size_of::<Entry<F>>().next_multiple_of(ALIGN);
        if self.end + size > SIZE {
            return Err(command);
        }
        let entry = Entry { header: Header { run: run::<F>, size }, command };
        // SAFETY: `end` is a multiple of `ALIGN`, and there is room for the entry behind it.
        unsafe { self.data.as_mut_ptr().byte_add(self.end).cast::<Entry<F>>().write(entry) };
        self.end += size;
        Ok(())
    }
    /// Runs the commands in order. The chunk is empty then.
    pub fn execute(&mut self, device: &ash::Device, commands: vk::CommandBuffer) {
        self.take_all(Some((device, commands)));
    }
    fn take_all(&mut self, target: Option<(&ash::Device, vk::CommandBuffer)>) {
        while !self.is_empty() {
            // SAFETY: an entry is at `start`. It counts as taken before it runs, so a panic does not run it again.
            unsafe {
                let header = self.data.as_mut_ptr().byte_add(self.start).cast::<Header>();
                let Header { run, size } = header.read();
                self.start += size;
                run(header, target);
            }
        }
        (self.start, self.end) = (0, 0);
    }
}
impl Drop for Chunk {
    fn drop(&mut self) {
        self.take_all(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    fn no_device() -> ash::Device {
        // SAFETY: its functions panic, and nothing calls them.
        unsafe { ash::Device::load_with(|_| std::ptr::null(), vk::Device::null()) }
    }

    /// Commands of different sizes and alignments, over several uses of the chunk.
    #[test]
    fn runs_in_order_and_once() {
        let device = no_device();
        let (send, receive) = std::sync::mpsc::channel();
        let mut chunk = Chunk::new();
        for round in 0..3_usize {
            let mut count = 0;
            loop {
                let (to, large, wide) = (send.clone(), [count as u8; 61], u128::MAX - count as u128);
                let recorded = if count % 3 == 0 {
                    let send = move |_: &ash::Device, _| {
                        to.send(usize::from(large[60]) + (u128::MAX - wide) as usize).unwrap();
                    };
                    chunk.record(send).is_ok()
                } else {
                    let both = count % 256 + count;
                    chunk.record(move |_, _| to.send(both).unwrap()).is_ok()
                };
                if !recorded {
                    break;
                }
                count += 1;
            }
            assert!(count > 200, "{round}: {count}");
            assert!(!chunk.is_empty());
            chunk.execute(&device, vk::CommandBuffer::null());
            assert!(chunk.is_empty());
            let expected: Vec<_> = (0..count).map(|at| at % 256 + at).collect();
            assert_eq!(receive.try_iter().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn gives_back_what_does_not_fit() {
        let (mut chunk, large) = (Chunk::new(), [7_u8; SIZE / 2]);
        assert!(chunk.record(move |_, _| _ = std::hint::black_box(large)).is_ok());
        let kept = Arc::new(());
        let own = kept.clone();
        let Err(back) = chunk.record(move |_, _| drop((std::hint::black_box(large), own))) else { panic!("no room") };
        assert_eq!(Arc::strong_count(&kept), 2);
        chunk.execute(&no_device(), vk::CommandBuffer::null());
        assert!(chunk.record(back).is_ok());
    }

    /// What was never run is dropped with the chunk, and what ran is not dropped again.
    #[test]
    fn drops_each_command_once() {
        struct Counts(Arc<AtomicUsize>);
        impl Drop for Counts {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut chunk = Chunk::new();
        for _ in 0..5 {
            let counts = Counts(dropped.clone());
            assert!(chunk.record(move |_, _| drop(counts)).is_ok());
        }
        chunk.execute(&no_device(), vk::CommandBuffer::null());
        assert_eq!(dropped.load(Relaxed), 5);
        for _ in 0..3 {
            let counts = Counts(dropped.clone());
            assert!(chunk.record(move |_, _| drop(counts)).is_ok());
        }
        drop(chunk);
        assert_eq!(dropped.load(Relaxed), 8);
    }
}

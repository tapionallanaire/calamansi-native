// SPDX-License-Identifier: GPL-3.0-or-later
//! Handle tables (`handle_table.cpp`).

use crate::errors::{INVALID_HANDLE, OUT_OF_HANDLES};
use crate::kernel::{Kernel, Kind};
use crate::process::Process;
use cal3ds_api::{Handle, KRef, KResult, ObjId, State, StateError, StateReader, StateWriter};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `CURRENT_THREAD` and `CURRENT_PROCESS` pseudo handles are resolved by `resolve`.
pub const CURRENT_THREAD: Handle = 0xFFFF_8000;
pub const CURRENT_PROCESS: Handle = 0xFFFF_8001;

/// Most handles of a process. The program's header may ask for fewer, which is not emulated.
pub const MAX_HANDLES: usize = 4096;

/// Handles of a process: a slot (from bit 15), a generation (bits 0 to 14) and the object.
///
/// The generation is a counter that goes up with every handle made, so that a closed handle does not name what
/// took its slot. A free slot has the number of the next free one in place of the generation.
pub struct HandleTable {
    entries: Vec<(u16, Option<KRef>)>,
    next_generation: u16,
    next_free: u16,
    epoch: u64,
}

fn new_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

/// Bits above the 16 of the slot are dropped, as in the C++.
fn slot_of(handle: Handle) -> usize {
    usize::from((handle >> 15) as u16)
}

impl HandleTable {
    pub fn new(size: usize) -> Self {
        assert!(size <= MAX_HANDLES);
        let mut table = Self { entries: vec![(0, None); size], next_generation: 1, next_free: 0, epoch: 0 };
        table.clear();
        table
    }
    pub fn create(&mut self, object: KRef) -> KResult<Handle> {
        let slot = self.next_free;
        let entry = self.entries.get_mut(usize::from(slot)).ok_or(OUT_OF_HANDLES)?;
        self.next_free = entry.0;
        let generation = self.next_generation;
        // 15 bits, and the console does not use 0.
        self.next_generation = if generation == 0x7FFF { 1 } else { generation + 1 };
        *entry = (generation, Some(object));
        Ok(u32::from(generation) | (u32::from(slot) << 15))
    }
    /// Not for pseudo handles: [`Kernel::resolve`] is.
    pub fn get(&self, handle: Handle) -> Option<&KRef> {
        let (generation, object) = self.entries.get(slot_of(handle))?;
        object.as_ref().filter(|_| u32::from(*generation) == handle & 0x7FFF)
    }
    pub fn close(&mut self, handle: Handle) -> KResult {
        self.get(handle).ok_or(INVALID_HANDLE)?;
        let slot = slot_of(handle);
        self.entries[slot] = (self.next_free, None);
        self.next_free = slot as u16;
        self.epoch = new_epoch();
        Ok(())
    }
    /// Closes all.
    pub fn clear(&mut self) {
        for (index, entry) in self.entries.iter_mut().enumerate() {
            *entry = (index as u16 + 1, None);
        }
        self.next_free = 0;
        self.epoch = new_epoch();
    }
    /// A number no table had before, new whenever a handle stops meaning what it did: closed, all closed, a state
    /// loaded. What was learnt of a handle holds while this stays the same.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    /// All open handles with their objects.
    pub fn iter(&self) -> impl Iterator<Item = (Handle, &KRef)> {
        self.entries.iter().enumerate().filter_map(|(slot, (generation, object))| {
            Some((u32::from(*generation) | ((slot as u32) << 15), object.as_ref()?))
        })
    }
}

/// Only the open handles have an object in the state.
impl State for HandleTable {
    fn save(&self, w: &mut StateWriter<'_>) {
        let generations: Vec<u16> = self.entries.iter().map(|entry| entry.0).collect();
        w.slice(&generations);
        w.pod(&[self.next_generation, self.next_free]);
        w.pod(&(self.iter().count() as u16));
        for (handle, object) in self.iter() {
            w.pod(&(slot_of(handle) as u16));
            w.object(Some(object));
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let mut entries: Vec<_> = r.vec::<u16>()?.into_iter().map(|generation| (generation, None)).collect();
        if entries.len() > MAX_HANDLES {
            return Err(StateError::Invalid("handle table is too large"));
        }
        let [next_generation, next_free] = r.pod()?;
        for _ in 0..r.pod::<u16>()? {
            let slot = usize::from(r.pod::<u16>()?);
            entries.get_mut(slot).ok_or(StateError::Invalid("handle outside its table"))?.1 = r.object()?;
        }
        *self = Self { entries, next_generation, next_free, epoch: new_epoch() };
        Ok(())
    }
}

impl Kernel {
    fn handles(&mut self, process: ObjId) -> KResult<&mut HandleTable> {
        self.get_mut::<Process>(process).map(|process| &mut process.handles).ok_or(INVALID_HANDLE)
    }
    pub fn open_handle(&mut self, process: ObjId, object: KRef) -> KResult<Handle> {
        self.handles(process)?.create(object)
    }
    /// A pseudo handle becomes a real one.
    pub fn duplicate_handle(&mut self, process: ObjId, handle: Handle) -> KResult<Handle> {
        let object = self.resolve(process, handle)?;
        self.open_handle(process, object)
    }
    /// The pseudo handles mean what runs on the current core, whatever `process` is.
    pub fn resolve(&self, process: ObjId, handle: Handle) -> KResult<KRef> {
        let object = match handle {
            CURRENT_THREAD => self.current_thread().and_then(|thread| self.strong(thread)),
            CURRENT_PROCESS => self.process_on(self.running_core()).and_then(|process| self.strong(process)),
            _ => self.get::<Process>(process).and_then(|process| process.handles.get(handle).cloned()),
        };
        object.ok_or(INVALID_HANDLE)
    }
    /// The object if the handle is good and of type `T`.
    pub fn resolve_as<T: Kind>(&self, process: ObjId, handle: Handle) -> KResult<KRef> {
        self.resolve(process, handle).and_then(|object| match self.get::<T>(object.id()) {
            Some(_) => Ok(object),
            None => Err(INVALID_HANDLE),
        })
    }
    /// The object if the handle is good and a thread can wait on it.
    pub fn resolve_waitable(&self, process: ObjId, handle: Handle) -> KResult<KRef> {
        self.resolve(process, handle).and_then(|object| match self.is_waitable(object.id()) {
            true => Ok(object),
            false => Err(INVALID_HANDLE),
        })
    }
    pub fn close_handle(&mut self, process: ObjId, handle: Handle) -> KResult {
        self.handles(process)?.close(handle)
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! The kernel's state. Contract of wave 0: each part belongs to the unit whose module defines it, and
//! the methods are in `objects`, `process`, `ipc` and `svc`.

use crate::framework::ServiceRegistry;
use crate::ipc::{ClientPort, ClientSession, IpcState, ServerPort, ServerSession};
use crate::objects::{
    AddressArbiter, Event, Mutex, ObjectTable, ResourceLimit, ResourceLimits, Scheduler, Semaphore, Thread, Timer,
    WakeReason,
};
use crate::process::{CodeSet, MemoryState, Process, SharedMemory};
use cal3ds_api::{ObjId, VAddr};
use cal3ds_mem::GuestMemory;
use std::collections::VecDeque;
use std::sync::Arc;

/// Any kernel object, by value in the object table.
pub enum KObject {
    Event(Event),
    Mutex(Mutex),
    Semaphore(Semaphore),
    Timer(Timer),
    Arbiter(AddressArbiter),
    SharedMemory(SharedMemory),
    Thread(Box<Thread>),
    Process(Box<Process>),
    ResourceLimit(ResourceLimit),
    CodeSet(Box<CodeSet>),
    ClientPort(ClientPort),
    ServerPort(ServerPort),
    ClientSession(ClientSession),
    ServerSession(ServerSession),
}

/// Implemented by each object type, so that `Kernel::get::<Event>(id)` works.
pub trait Kind: Sized {
    fn wrap(self) -> KObject;
    fn of(object: &KObject) -> Option<&Self>;
    fn of_mut(object: &mut KObject) -> Option<&mut Self>;
}

macro_rules! kinds {
    ($($variant:ident($ty:ty);)*) => {$(
        impl Kind for $ty {
            fn wrap(self) -> KObject {
                KObject::$variant(self.into())
            }
            fn of(object: &KObject) -> Option<&Self> {
                match object {
                    KObject::$variant(value) => Some(value),
                    _ => None,
                }
            }
            fn of_mut(object: &mut KObject) -> Option<&mut Self> {
                match object {
                    KObject::$variant(value) => Some(value),
                    _ => None,
                }
            }
        }
    )*};
}
kinds! {
    Event(Event);
    Mutex(Mutex);
    Semaphore(Semaphore);
    Timer(Timer);
    Arbiter(AddressArbiter);
    SharedMemory(SharedMemory);
    Thread(Thread);
    Process(Process);
    ResourceLimit(ResourceLimit);
    CodeSet(CodeSet);
    ClientPort(ClientPort);
    ServerPort(ServerPort);
    ClientSession(ClientSession);
    ServerSession(ServerSession);
}

/// Objects by name.
pub type KRefMap = std::collections::BTreeMap<String, cal3ds_api::KRef>;

/// Only the emulation thread touches it, so it has no lock. Other threads use `TimingRemote` or
/// `HostCommand`.
pub struct Kernel {
    pub mem: Arc<GuestMemory>,
    pub objects: ObjectTable,
    pub scheduler: Scheduler,
    pub limits: ResourceLimits,
    pub memory: MemoryState,
    pub ipc: IpcState,
    pub services: ServiceRegistry,
    /// Code that changed since the cores last ran. The run loop passes it to every core before it runs
    /// one. Here and not in `Machine`, because unmapping and protection changes cause most entries.
    pub code_changes: Vec<(VAddr, u32)>,
    /// Threads that sleep in an HLE request and may go on. `Machine::deliver_wakes` empties it.
    pub wakes: VecDeque<(ObjId, WakeReason)>,
    /// Async work that has not finished. A save state waits until it is 0.
    pub async_pending: u32,
    /// A thread changed state: the current slice should end.
    pub reschedule: bool,
}

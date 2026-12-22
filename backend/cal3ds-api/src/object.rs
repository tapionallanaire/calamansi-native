// SPDX-License-Identifier: GPL-3.0-or-later
//! References to kernel objects. The objects live in `cal3ds_kernel::Kernel`.

use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

/// What a guest process holds.
pub type Handle = u32;

/// Weak reference: valid while the slot's generation matches. Wait lists, owners and sessions store
/// this, so there are no reference cycles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Pod, Zeroable)]
#[repr(C)]
pub struct ObjId {
    pub index: u32,
    pub generation: u32,
}

/// Strong reference, the `shared_ptr` of the C++. The kernel frees an object at `Kernel::collect` once
/// no `KRef` to it is left. It can be sent to another thread, but only used through the kernel.
#[derive(Clone, Debug)]
pub struct KRef {
    id: ObjId,
    alive: Arc<()>,
}

impl KRef {
    /// Only `Kernel::insert` and its state loading call this; the kernel keeps the first copy.
    pub fn new(id: ObjId) -> Self {
        Self { id, alive: Arc::new(()) }
    }
    pub fn id(&self) -> ObjId {
        self.id
    }
    /// References that exist, the kernel's own copy included.
    pub fn count(&self) -> usize {
        Arc::strong_count(&self.alive)
    }
}

impl PartialEq for KRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for KRef {}

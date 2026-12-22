// SPDX-License-Identifier: GPL-3.0-or-later
//! Guest addresses. Two types, so a physical address cannot be passed where a virtual one belongs.

use bytemuck::{Pod, Zeroable};

macro_rules! address {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
        #[repr(transparent)]
        pub struct $name(pub u32);

        impl $name {
            pub const fn offset(self, bytes: u32) -> Self {
                Self(self.0.wrapping_add(bytes))
            }
            pub const fn is_null(self) -> bool {
                self.0 == 0
            }
        }
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($name), "({:#010X})"), self.0)
            }
        }
    };
}

address! {
    /// Address in a process's address space.
    VAddr
}
address! {
    /// Address on the physical bus: FCRAM, VRAM, DSP RAM.
    PAddr
}

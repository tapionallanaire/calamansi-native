// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-base-types`: Base types, bit fields, byte order, MemoryRef and the save-state serialization trait.
//!
//! Most of these C++ headers are the standard library in Rust (`Option`, `Result`, `size_of`,
//! `atomic`, `Drop`), so the unit ports what is left and marks the others as covered.

use bytemuck::{Pod, Zeroable};

/// Accessors for bit fields of a register word, the `BitField` of the C++.
///
/// ```
/// cal3ds_common::bit_fields! {
///     /// Alpha test register.
///     pub struct AlphaTest: u32 {
///         enable, set_enable: 0, 1;
///         func, set_func: 4, 3;
///     }
/// }
/// let mut test = AlphaTest(0x51);
/// assert_eq!((test.enable(), test.func()), (1, 5));
/// test.set_func(2);
/// assert_eq!(test.0, 0x21);
/// ```
#[macro_export]
macro_rules! bit_fields {
    ($(#[$meta:meta])* $vis:vis struct $name:ident: $raw:ty {
        $($(#[$field_meta:meta])* $get:ident, $set:ident: $pos:expr, $len:expr;)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
        #[repr(transparent)]
        $vis struct $name(pub $raw);
        // SAFETY: transparent over an unsigned integer.
        unsafe impl $crate::bytemuck::Zeroable for $name {}
        unsafe impl $crate::bytemuck::Pod for $name {}
        #[allow(dead_code)]
        impl $name {
            $($(#[$field_meta])*
            #[inline]
            pub const fn $get(self) -> $raw {
                (self.0 >> $pos) & (<$raw>::MAX >> (<$raw>::BITS - $len))
            }
            #[inline]
            pub const fn $set(&mut self, value: $raw) {
                let mask: $raw = (<$raw>::MAX >> (<$raw>::BITS - $len)) << $pos;
                self.0 = (self.0 & !mask) | ((value << $pos) & mask);
            })*
        }
    };
}
pub use bit_fields;

macro_rules! big_endian {
    ($($name:ident: $int:ty;)*) => {$(
        /// Big-endian integer in a file or packet header.
        #[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
        #[repr(transparent)]
        pub struct $name([u8; size_of::<$int>()]);
        impl $name {
            pub const fn new(value: $int) -> Self {
                Self(value.to_be_bytes())
            }
            pub const fn get(self) -> $int {
                <$int>::from_be_bytes(self.0)
            }
        }
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{:#x}", self.get())
            }
        }
    )*};
}
big_endian! { Be16: u16; Be32: u32; Be64: u64; }

/// Sign-extends the low `bits` of `value`.
pub const fn sign_extend(value: u32, bits: u32) -> i32 {
    ((value << (32 - bits)) as i32) >> (32 - bits)
}

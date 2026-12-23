// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: guest memory shown at more than one place of the host's address space.
//!
//! Only for hosts with pages of 4 KiB, the size of the guest's: Linux and Android. Elsewhere the constructors
//! return `None`, and memory goes through the page tables.

pub use imp::{AddressSpaceView, SharedBacking};

/// Bits of [`AddressSpaceView::access`].
pub const ACCESS_READ: u8 = 1;
pub const ACCESS_WRITE: u8 = 2;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    use super::{ACCESS_READ, ACCESS_WRITE};
    use std::ptr::{self, NonNull};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};

    const PAGE: usize = 4096;
    /// `libc` has neither this nor `mremap` for Android.
    const MREMAP_MAYMOVE_FIXED: libc::c_long = 1 | 2;

    fn map_memory(at: *mut u8, len: usize, protection: i32, flags: i32, fd: i32) -> Option<NonNull<u8>> {
        // SAFETY: callers pass null, or with `MAP_FIXED` a range of their own reservation.
        let memory = unsafe { libc::mmap(at.cast(), len, protection, flags, fd, 0) };
        if memory == libc::MAP_FAILED { None } else { NonNull::new(memory.cast()) }
    }

    /// Shared memory of which any part can be mapped again, see [`AddressSpaceView`]. It starts as zeroes.
    ///
    /// It has no name and no file descriptor. That is on purpose: a GPU driver that is handed this memory by
    /// its address looks at what it is a mapping of, and the Adreno kernel driver takes any mapping whose
    /// file has a descriptor open for one of its own kind of buffers, and refuses it when it is not.
    pub struct SharedBacking {
        base: NonNull<u8>,
        size: usize,
        descriptor: AtomicI32,
    }

    // SAFETY: it only hands out raw pointers.
    unsafe impl Send for SharedBacking {}
    // SAFETY: as above, and the descriptor is atomic.
    unsafe impl Sync for SharedBacking {}

    impl SharedBacking {
        /// `size` is a multiple of 4 KiB.
        ///
        /// `with_descriptor` asks for memory made from a descriptor, for the process that runs guest code. For
        /// the reason above it has to be closed before a GPU driver is handed the memory. There may be none
        /// even so, on a host that does not offer it.
        pub fn new(size: usize, with_descriptor: bool) -> Option<Self> {
            // SAFETY: no pointers.
            if unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize != PAGE || size == 0 || !size.is_multiple_of(PAGE)
            {
                return None;
            }
            if with_descriptor && let Some(backing) = Self::with_descriptor(size) {
                return Some(backing);
            }
            // Shared, so that it can be mapped a second time, and of nothing that has a descriptor.
            let flags = libc::MAP_SHARED | libc::MAP_ANONYMOUS;
            let base = map_memory(ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, flags, -1)?;
            Some(Self { base, size, descriptor: AtomicI32::new(-1) })
        }

        fn with_descriptor(size: usize) -> Option<Self> {
            // By number: the C library has the function only from Android 11 on.
            // SAFETY: the name is a C string.
            let fd = unsafe { libc::syscall(libc::SYS_memfd_create, c"cal3ds-memory".as_ptr(), libc::MFD_CLOEXEC) };
            let fd = i32::try_from(fd).ok().filter(|fd| *fd >= 0)?;
            // SAFETY: `fd` is ours.
            let sized = unsafe { libc::ftruncate(fd, size as _) } == 0;
            let protection = libc::PROT_READ | libc::PROT_WRITE;
            match sized.then(|| map_memory(ptr::null_mut(), size, protection, libc::MAP_SHARED, fd)).flatten() {
                Some(base) => Some(Self { base, size, descriptor: AtomicI32::new(fd) }),
                None => {
                    // SAFETY: `fd` is ours and not used again.
                    unsafe { libc::close(fd) };
                    None
                }
            }
        }

        /// What the memory is made from, for another process. It stays owned by this.
        pub fn descriptor(&self) -> Option<i32> {
            Some(self.descriptor.load(Ordering::Acquire)).filter(|fd| *fd >= 0)
        }
        /// The memory stays.
        pub fn close_descriptor(&self) {
            let fd = self.descriptor.swap(-1, Ordering::AcqRel);
            if fd >= 0 {
                // SAFETY: the swap took it out, so nobody else closes it.
                unsafe { libc::close(fd) };
            }
        }

        pub fn base(&self) -> NonNull<u8> {
            self.base
        }
        pub fn size(&self) -> usize {
            self.size
        }
        pub fn contains(&self, pointer: *const u8) -> bool {
            (pointer as usize).wrapping_sub(self.base.as_ptr() as usize) < self.size
        }
    }

    impl Drop for SharedBacking {
        fn drop(&mut self) {
            self.close_descriptor();
            // SAFETY: mapped by `new`. Views have mappings of their own.
            unsafe { libc::munmap(self.base.as_ptr().cast(), self.size) };
        }
    }

    /// A reserved stretch of the host's address space. An access anywhere in it faults until parts of a
    /// [`SharedBacking`] are shown there, page by page. That lays the guest's address space out in the host's
    /// own, so the host's MMU translates guest addresses instead of code.
    pub struct AddressSpaceView {
        backing: Arc<SharedBacking>,
        base: NonNull<u8>,
        size: usize,
        guard: usize,
        access: Box<[AtomicU8]>,
    }

    // SAFETY: it only hands out raw pointers, and the kernel orders changes of the mappings.
    unsafe impl Send for AddressSpaceView {}
    // SAFETY: as above.
    unsafe impl Sync for AddressSpaceView {}

    impl AddressSpaceView {
        /// `size` and `guard` are multiples of 4 KiB. `guard` bytes before the stretch and after it are reserved
        /// with it and stay empty. It begins at a multiple of `alignment`, a power of two of at least 4 KiB.
        pub fn new(backing: &Arc<SharedBacking>, size: usize, guard: usize, alignment: usize) -> Option<Self> {
            if size == 0
                || !size.is_multiple_of(PAGE)
                || !guard.is_multiple_of(PAGE)
                || !alignment.is_power_of_two()
                || alignment < PAGE
            {
                return None;
            }
            let wanted = guard.checked_mul(2)?.checked_add(size)?;
            let asked = wanted.checked_add(alignment - PAGE)?;
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
            let start = map_memory(ptr::null_mut(), asked, libc::PROT_NONE, flags, -1)?;

            let address = start.as_ptr() as usize;
            let before = (address + guard).next_multiple_of(alignment) - guard - address;
            let after = asked - before - wanted;
            // SAFETY: both ends are inside what was reserved just now, and what is too much on either side goes back.
            let base = unsafe {
                let reserved = start.add(before);
                if before != 0 {
                    libc::munmap(start.as_ptr().cast(), before);
                }
                if after != 0 {
                    libc::munmap(reserved.add(wanted).as_ptr().cast(), after);
                }
                reserved.add(guard)
            };
            let access = (0..size / PAGE).map(|_| AtomicU8::new(0)).collect();
            Some(Self { backing: backing.clone(), base, size, guard, access })
        }

        pub fn base(&self) -> NonNull<u8> {
            self.base
        }
        pub fn size(&self) -> usize {
            self.size
        }
        pub fn guard(&self) -> usize {
            self.guard
        }
        pub fn backing(&self) -> &Arc<SharedBacking> {
            &self.backing
        }
        /// For each page what an access may do: [`ACCESS_READ`], [`ACCESS_WRITE`]. In step with `map` and
        /// `unmap`, for code that would rather ask than fault.
        pub fn access(&self) -> &[AtomicU8] {
            &self.access
        }

        fn set_access(&self, offset: usize, len: usize, access: u8) {
            self.access[offset / PAGE..][..len / PAGE].iter().for_each(|page| page.store(access, Ordering::Release));
        }

        /// Shows `len` bytes of the backing from `backing_offset` on at `offset`. All three are multiples of
        /// 4 KiB. A write where it is not `writable` faults like an access to an empty part.
        ///
        /// `false` if the arguments are wrong, or if the host refused, after which that part is empty.
        #[must_use]
        pub fn map(&self, offset: usize, backing_offset: usize, len: usize, writable: bool) -> bool {
            if !valid(offset, len, self.size) || !valid(backing_offset, len, self.backing.size) {
                return false;
            }
            // SAFETY: both ranges were checked, and the destination is our reservation. Asked to move a mapping of
            // no length, the kernel makes another mapping of the same shared pages and leaves the first where it is.
            let shown = unsafe {
                let source = self.backing.base.add(backing_offset).as_ptr();
                let target = self.base.add(offset).as_ptr().cast::<libc::c_void>();
                // The new mapping is like the one it was made from, writable.
                libc::syscall(libc::SYS_mremap, source, 0usize, len, MREMAP_MAYMOVE_FIXED, target) != -1
                    && (writable || libc::mprotect(target, len, libc::PROT_READ) == 0)
            };
            if !shown {
                // What was there may be gone in part: leave nothing.
                self.unmap(offset, len);
                return false;
            }
            self.set_access(offset, len, if writable { ACCESS_READ | ACCESS_WRITE } else { ACCESS_READ });
            true
        }

        /// Leaves `len` bytes at `offset` empty again.
        pub fn unmap(&self, offset: usize, len: usize) {
            if !valid(offset, len, self.size) {
                return;
            }
            self.set_access(offset, len, 0);
            // A mapping of nothing in place of what was there, not `munmap`: the stretch stays reserved.
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED;
            let target = self.base.as_ptr().wrapping_add(offset);
            if map_memory(target, len, libc::PROT_NONE, flags, -1).is_none() {
                log::error!("could not empty {len:#x} bytes at {offset:#x} of a memory view");
            }
        }
    }

    /// Whole pages inside `size`, and not nothing.
    fn valid(offset: usize, len: usize, size: usize) -> bool {
        len != 0 && offset.is_multiple_of(PAGE) && len.is_multiple_of(PAGE) && offset <= size && len <= size - offset
    }

    impl Drop for AddressSpaceView {
        fn drop(&mut self) {
            // SAFETY: `new` kept exactly this range.
            unsafe { libc::munmap(self.base.as_ptr().sub(self.guard).cast(), self.size + 2 * self.guard) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn read(view: &AddressSpaceView, offset: usize) -> u8 {
            // SAFETY: the tests read only what they have mapped.
            unsafe { view.base().add(offset).read_volatile() }
        }

        /// Whether an access faults, tried in a child process.
        fn faults(address: *mut u8, write: bool) -> bool {
            // SAFETY: the child does one access and leaves without running anything else.
            unsafe {
                let child = libc::fork();
                assert!(child >= 0);
                if child == 0 {
                    libc::signal(libc::SIGSEGV, libc::SIG_DFL);
                    if write {
                        address.write_volatile(1);
                    } else {
                        address.read_volatile();
                    }
                    libc::_exit(0);
                }
                let mut status = 0;
                assert_eq!(libc::waitpid(child, &mut status, 0), child);
                assert!(libc::WIFEXITED(status) || libc::WTERMSIG(status) == libc::SIGSEGV);
                libc::WIFSIGNALED(status)
            }
        }

        #[test]
        fn a_page_is_the_same_memory_at_every_place() {
            for with_descriptor in [false, true] {
                let backing = Arc::new(SharedBacking::new(8 * PAGE, with_descriptor).unwrap());
                assert_eq!(backing.descriptor().is_some(), with_descriptor);
                let view = AddressSpaceView::new(&backing, 1 << 32, 1 << 24, 1 << 32).unwrap();
                assert_eq!(view.base().as_ptr() as usize % (1 << 32), 0);
                backing.close_descriptor();
                backing.close_descriptor();
                assert_eq!(backing.descriptor(), None);

                let last = (1 << 32) - PAGE;
                assert!(view.map(0, 2 * PAGE, 2 * PAGE, true));
                assert!(view.map(last, 3 * PAGE, PAGE, false));
                // SAFETY: both pages were mapped above.
                unsafe {
                    view.base().add(PAGE + 5).write_volatile(77);
                    backing.base().add(2 * PAGE).write_volatile(88);
                }
                assert_eq!((read(&view, last + 5), read(&view, PAGE + 5), read(&view, 0)), (77, 77, 88));
                let access = |page: usize| view.access()[page].load(Ordering::Relaxed);
                assert_eq!((access(0), access(1), access(2), access(last / PAGE)), (3, 3, 0, 1));

                // The memory outlives the first owner.
                drop(backing);
                assert!(view.backing().contains(view.backing().base().as_ptr()));
                assert_eq!(read(&view, last + 5), 77);
            }
        }

        #[test]
        fn empty_and_read_only_parts_fault() {
            let backing = Arc::new(SharedBacking::new(4 * PAGE, false).unwrap());
            let view = AddressSpaceView::new(&backing, 16 * PAGE, 4 * PAGE, PAGE).unwrap();
            let at = |offset: isize| view.base().as_ptr().wrapping_offset(offset);
            assert!(view.map(0, 0, 2 * PAGE, true));
            assert!(!faults(at(0), true));
            assert!(faults(at(-1), false));
            assert!(faults(at(2 * PAGE as isize), false));
            assert!(faults(at(16 * PAGE as isize), false));
            assert!(view.map(PAGE, PAGE, PAGE, false));
            assert!(!faults(at(PAGE as isize), false));
            assert!(faults(at(PAGE as isize), true));
            assert!(!faults(backing.base().as_ptr().wrapping_add(PAGE), true));
            view.unmap(0, PAGE);
            assert!(faults(at(0), false));
            assert_eq!(view.access()[0].load(Ordering::Relaxed), 0);
        }

        #[test]
        fn wrong_arguments_are_refused() {
            assert!(SharedBacking::new(0, false).is_none());
            assert!(SharedBacking::new(PAGE + 1, false).is_none());
            let backing = Arc::new(SharedBacking::new(4 * PAGE, false).unwrap());
            assert!(!backing.contains(backing.base().as_ptr().wrapping_sub(1)));
            assert!(!backing.contains(backing.base().as_ptr().wrapping_add(4 * PAGE)));
            for (size, guard, alignment) in
                [(0, 0, PAGE), (5, 0, PAGE), (PAGE, 5, PAGE), (PAGE, 0, 0), (PAGE, 0, 3 * PAGE)]
            {
                assert!(AddressSpaceView::new(&backing, size, guard, alignment).is_none());
            }
            let view = AddressSpaceView::new(&backing, 2 * PAGE, 0, PAGE).unwrap();
            assert!(!view.map(0, 0, 0, true));
            assert!(!view.map(PAGE, 0, 2 * PAGE, true));
            assert!(!view.map(0, 3 * PAGE, 2 * PAGE, true));
            assert!(!view.map(usize::MAX - PAGE + 1, 0, PAGE, true));
            assert!(!view.map(1, 0, PAGE, true));
            assert!(view.map(PAGE, 3 * PAGE, PAGE, true));
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod imp {
    use std::convert::Infallible;
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU8;

    /// Not on this host: `new` returns `None`.
    pub struct SharedBacking(Infallible);

    impl SharedBacking {
        pub fn new(_size: usize, _with_descriptor: bool) -> Option<Self> {
            None
        }
        pub fn descriptor(&self) -> Option<i32> {
            match self.0 {}
        }
        pub fn close_descriptor(&self) {
            match self.0 {}
        }
        pub fn base(&self) -> NonNull<u8> {
            match self.0 {}
        }
        pub fn size(&self) -> usize {
            match self.0 {}
        }
        pub fn contains(&self, _pointer: *const u8) -> bool {
            match self.0 {}
        }
    }

    /// Not on this host: `new` returns `None`.
    pub struct AddressSpaceView(Infallible);

    impl AddressSpaceView {
        pub fn new(_backing: &Arc<SharedBacking>, _size: usize, _guard: usize, _alignment: usize) -> Option<Self> {
            None
        }
        pub fn base(&self) -> NonNull<u8> {
            match self.0 {}
        }
        pub fn size(&self) -> usize {
            match self.0 {}
        }
        pub fn guard(&self) -> usize {
            match self.0 {}
        }
        pub fn backing(&self) -> &Arc<SharedBacking> {
            match self.0 {}
        }
        pub fn access(&self) -> &[AtomicU8] {
            match self.0 {}
        }
        #[must_use]
        pub fn map(&self, _offset: usize, _backing_offset: usize, _len: usize, _writable: bool) -> bool {
            match self.0 {}
        }
        pub fn unmap(&self, _offset: usize, _len: usize) {
            match self.0 {}
        }
    }
}

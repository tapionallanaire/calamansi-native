// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: blocks of `jit_ops` as bytes, to be kept from one session to the next.
//!
//! The bytes are words in little endian: the header, the location, the guest ranges, the addresses of the constants, the
//! guest's memory all of these were made from, calls, links, accesses, and the code. Whoever keeps them does so by
//! location, and there may be several of one: code that was there at different times. Direct regions are kept by the
//! glue, which knows how they were made.

use super::{Block, Callout, FastmemAccess, Link, TranslateContext};
use crate::jit_asm::Location;
use crate::jit_direct::{Config, Guest};
use cal3ds_api::VAddr;

/// "CJB1". Changes with what a stored block looks like and with what the code of a block relies on: the layout of
/// `State` and `StackFrame`, the registers, the numbers of the callouts.
const MAGIC: u32 = 0x3142_4A43;
/// More constants than this in one block and it is not stored.
const MOST_CONSTANTS: usize = 64;

/// How the code expects the guest's state to be kept, as far as that is not always the same.
fn kind(config: &Config) -> u32 {
    config.entry_table as u32
}

/// What is in the guest's memory at all of these. `None` if some of it is not there.
fn guest_words(guest: &dyn Guest, ranges: &[(VAddr, u32)], constants: &[VAddr]) -> Option<Vec<u32>> {
    let mut words = Vec::new();
    for &(addr, len) in ranges {
        // (Not over the top of the address space.)
        let end = addr.0.checked_add(len)?;
        for at in (addr.0 & !3..end).step_by(4) {
            words.push(guest.read_code(VAddr(at))?);
        }
    }
    for &addr in constants {
        words.push(guest.read_code(addr)?);
    }
    Some(words)
}

/// `None` if the block is not to be kept.
pub fn store(location: Location, block: &Block, config: &Config, guest: &dyn Guest) -> Option<Vec<u8>> {
    if !block.storable || block.guest.iter().all(|(_, len)| *len == 0) || block.constants.len() > MOST_CONSTANTS {
        return None;
    }
    // As it is now: it was read a moment ago.
    let guest = guest_words(guest, &block.guest, &block.constants)?;
    let mut words = vec![
        MAGIC,
        kind(config),
        location.0 as u32,
        (location.0 >> 32) as u32,
        block.guest.len() as u32,
        block.constants.len() as u32,
        guest.len() as u32,
        block.calls.len() as u32,
        block.links.len() as u32,
        block.fastmem.len() as u32,
        block.code.len() as u32,
    ];
    words.extend(block.guest.iter().flat_map(|(addr, len)| [addr.0, *len]));
    words.extend(block.constants.iter().map(|addr| addr.0));
    words.extend(guest);
    words.extend(block.calls.iter().flat_map(|(offset, callout)| [*offset, callout.index() as u32]));
    for link in &block.links {
        words.extend([link.offset, link.target.0 as u32, (link.target.0 >> 32) as u32]);
    }
    words.extend(block.fastmem.iter().flat_map(|access| [access.offset, access.slow_path, access.number]));
    words.extend(&block.code);
    Some(words.into_iter().flat_map(u32::to_le_bytes).collect())
}

fn list<T>(count: u32, mut one: impl FnMut() -> Option<T>) -> Option<Vec<T>> {
    (0..count).map(|_| one()).collect()
}

/// `None` if it is of no use now: made from something else than what is in the guest's memory, for another way of
/// running, or with an access through the view that is not to be made so any more. Nor if it is damaged.
pub fn restore(location: Location, bytes: &[u8], cx: &TranslateContext<'_>) -> Option<Block> {
    let (words, []) = bytes.as_chunks::<4>() else { return None };
    let mut words = words.iter().map(|word| u32::from_le_bytes(*word));
    let mut next = || words.next();

    let header = [next()?, next()?, next()?, next()?];
    if header != [MAGIC, kind(cx.config), location.0 as u32, (location.0 >> 32) as u32] {
        return None;
    }
    let [ranges, constants, guest, calls, links, accesses, code_len] =
        [next()?, next()?, next()?, next()?, next()?, next()?, next()?];
    if constants as usize > MOST_CONSTANTS {
        return None;
    }
    let ranges = list(ranges, || Some((VAddr(next()?), next()?)))?;
    let constants = list(constants, || next().filter(|addr| addr.is_multiple_of(4)).map(VAddr))?;

    // Only code made from what is in the guest's memory now is of use. The number is looked at first: damaged ranges
    // could be all of it.
    let made_of: u64 = ranges.iter().map(|(addr, len)| ((addr.0 & 3) as u64 + *len as u64).div_ceil(4)).sum();
    if made_of + constants.len() as u64 != guest as u64 || guest as usize > bytes.len() / 4 {
        return None;
    }
    if guest_words(cx.guest, &ranges, &constants)? != list(guest, &mut next)? {
        return None;
    }

    let within = |offset: &u32| offset.is_multiple_of(4) && offset / 4 < code_len;
    let block = Block {
        guest: ranges,
        constants,
        calls: list(calls, || Some((next().filter(within)?, *Callout::ALL.get(next()? as usize)?)))?,
        links: list(links, || {
            let offset = next().filter(within)?;
            Some(Link { offset, target: Location(next()? as u64 | (next()? as u64) << 32) })
        })?,
        fastmem: list(accesses, || {
            let (offset, slow_path) = (next().filter(within)?, next().filter(within)?);
            // Not if it has faulted since: the block is then made anew without it.
            let number = next().filter(|&number| cx.goes_direct(location, number))?;
            Some(FastmemAccess { offset, slow_path, number })
        })?,
        code: list(code_len, &mut next)?,
        storable: true,
    };
    (code_len != 0 && next().is_none()).then_some(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jit_runtime::SlowAccesses;
    use cal3ds_mem::{GuestMemory, PageTable};
    use std::cell::RefCell;

    struct Words(RefCell<Vec<u32>>);
    impl Guest for Words {
        fn read_code(&self, addr: VAddr) -> Option<u32> {
            self.0.borrow().get(addr.0 as usize / 4).copied()
        }
        fn read_only_word(&self, _: VAddr) -> Option<u32> {
            None
        }
        fn is_known(&self, _: Location) -> bool {
            false
        }
        fn is_checked(&self, _: VAddr) -> bool {
            false
        }
    }

    #[test]
    fn a_block_comes_back_only_where_it_belongs() {
        let guest = Words(RefCell::new((0..100).map(|n| n * 3).collect()));
        let at = Location(0x3_0000_0042);
        let block = Block {
            code: vec![1, 2, 3, 4, 5],
            links: vec![Link { offset: 4, target: Location(0x7_0000_0010) }],
            calls: Callout::ALL.iter().map(|&callout| (8, callout)).collect(),
            fastmem: vec![FastmemAccess { offset: 0, slow_path: 16, number: 9 }],
            guest: vec![(VAddr(0x42), 6), (VAddr(0x80), 4)],
            constants: vec![VAddr(0x100)],
            storable: true,
        };
        let memory = GuestMemory::new(false).unwrap();
        let space = memory.space(&PageTable::new());
        let config = Config::default();
        let slow_accesses = SlowAccesses::default();
        let cx = TranslateContext {
            config: &config,
            guest: &guest,
            space: &space,
            fastmem: true,
            slow_accesses: &slow_accesses,
        };
        let bytes = store(at, &block, &config, &guest).unwrap();
        assert_eq!(restore(at, &bytes, &cx), Some(block.clone()));

        // Each word matters, or is one of the code's, the links' and the like.
        for changed in 0..bytes.len() {
            let mut bytes = bytes.clone();
            bytes[changed] ^= 0x80;
            assert_ne!(restore(at, &bytes, &cx), Some(block.clone()), "byte {changed}");
        }
        for len in 0..bytes.len() {
            assert_eq!(restore(at, &bytes[..len], &cx), None);
        }
        assert_eq!(restore(Location(0x42), &bytes, &cx), None);
        assert_eq!(restore(at, &bytes, &TranslateContext { fastmem: false, ..cx }), None);
        let slow = SlowAccesses::from_iter([(at, 9)]);
        let cx = |slow_accesses| TranslateContext {
            config: &config,
            guest: &guest,
            space: &space,
            fastmem: true,
            slow_accesses,
        };
        assert_eq!(restore(at, &bytes, &cx(&slow)), None);
        let other = Config { entry_table: false, ..config.clone() };
        assert_eq!(restore(at, &bytes, &TranslateContext { config: &other, ..cx(&slow_accesses) }), None);

        // The halfword in front of the block is looked at as well, as in the C++; what is between its parts is not.
        for (word, matters) in [(0x40, true), (0x44, true), (0x48, false), (0x80, true), (0x84, false), (0x100, true)] {
            guest.0.borrow_mut()[word / 4] ^= 1;
            assert_eq!(restore(at, &bytes, &cx(&slow_accesses)).is_none(), matters, "{word:#x}");
            guest.0.borrow_mut()[word / 4] ^= 1;
        }

        let store = |block: Block| store(at, &block, &config, &guest);
        assert_eq!(store(Block { storable: false, ..block.clone() }), None);
        assert_eq!(store(Block { guest: vec![(VAddr(0x1000), 4)], ..block.clone() }), None, "not mapped");
        assert_eq!(store(Block { constants: vec![VAddr(0); 65], ..block.clone() }), None);
        assert_eq!(store(Block { guest: vec![], ..block }), None);
    }
}

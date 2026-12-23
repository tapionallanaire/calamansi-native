// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: carries out an access of direct code that the host refused, or that must not be tried.

use super::state::HostRegisters;
use crate::jit_asm::{abi, host_reg};
use crate::jit_direct::ACCESS_BASE_SCRATCH;
use cal3ds_api::VAddr;
use cal3ds_mem::AddressSpace;

/// One of the loads and stores that the direct translator makes of the guest's memory by one host register, perhaps
/// with another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Access {
    load: bool,
    /// Of what is loaded, to 32 bits.
    sign: bool,
    fp: bool,
    /// Bytes of one register.
    size: u32,
    registers: [u8; 2],
    pair: bool,
    base: u8,
    way: Way,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// The base is a register of the guest as a host address.
    Offset(i64),
    /// The same, and it is moved. `post`: after the access.
    Moved { by: i64, post: bool },
    /// By an index register, times `scale`. If `guest_address`, the base is the guest's address space, perhaps with a
    /// distance, and the index is a guest address; otherwise the base is a host address and the index has a sign.
    Index { register: u8, guest_address: bool, scale: u64 },
}

fn field(word: u32, at: u32, bits: u32) -> u32 {
    word >> at & ((1 << bits) - 1)
}
fn signed_field(word: u32, at: u32, bits: u32) -> i64 {
    ((word << (32 - at - bits)) as i32 >> (32 - bits)) as i64
}

fn decode(word: u32) -> Option<Access> {
    let fp = word >> 26 & 1 != 0;
    let (rt, base) = (field(word, 0, 5) as u8, field(word, 5, 5) as u8);
    if word & 0x3A00_0000 == 0x2800_0000 {
        let by = signed_field(word, 15, 7) * 4;
        let way = match field(word, 23, 2) {
            1 => Way::Moved { by, post: true },
            2 => Way::Offset(by),
            3 => Way::Moved { by, post: false },
            _ => return None,
        };
        let registers = [rt, field(word, 10, 5) as u8];
        let load = word >> 22 & 1 != 0;
        return (word >> 30 == 0).then_some(Access {
            load,
            sign: false,
            fp,
            size: 4,
            registers,
            pair: true,
            base,
            way,
        });
    }
    let (log2, opc) = (word >> 30, field(word, 22, 2));
    if word & 0x3A00_0000 != 0x3800_0000 || log2 == 3 || opc == 2 || fp && (log2 != 2 || opc == 3) {
        return None;
    }
    let mode = field(word, 10, 2);
    let way = if word & 0x0100_0000 != 0 {
        Way::Offset((field(word, 10, 12) << log2) as i64)
    } else if word & 0x0020_0000 != 0 {
        let guest_address = match field(word, 13, 3) {
            2 => true,
            6 => false,
            _ => return None,
        };
        if mode != 2 {
            return None;
        }
        let scale = if word >> 12 & 1 != 0 { 1 << log2 } else { 1 };
        Way::Index { register: field(word, 16, 5) as u8, guest_address, scale }
    } else {
        let by = signed_field(word, 12, 9);
        match mode {
            0 => Way::Offset(by),
            1 => Way::Moved { by, post: true },
            3 => Way::Moved { by, post: false },
            _ => return None,
        }
    };
    let registers = [rt, 0];
    Some(Access { load: opc != 0, sign: opc == 3, fp, size: 1 << log2, registers, pair: false, base, way })
}

impl HostRegisters {
    fn general(&self, r: u8) -> u64 {
        if r == 31 { 0 } else { self.x[r as usize] }
    }
    fn set_loaded(&mut self, fp: bool, r: u8, value: u32) {
        if fp {
            self.q[r as usize] = [value as u64, 0];
        } else if r != 31 {
            self.x[r as usize] = value as u64;
        }
    }
    fn stored(&self, fp: bool, r: u8) -> u32 {
        if fp { self.q[r as usize][0] as u32 } else { self.general(r) as u32 }
    }
}

fn emulate(registers: &mut HostRegisters, access: Access, space: &AddressSpace, view: u64) {
    let Access { load, sign, fp, size, registers: [rt, rt2], pair, base: rn, way } = access;
    let base = registers.general(rn);
    let (address, after) = match way {
        Way::Offset(by) => (base.wrapping_add_signed(by), Some(base)),
        Way::Moved { by, post } => {
            let after = base.wrapping_add_signed(by);
            (if post { base } else { after }, Some(after))
        }
        Way::Index { register, guest_address, scale } => {
            let index = registers.general(register) as u32;
            let index = if guest_address { index as u64 } else { index as i32 as u64 };
            (base.wrapping_add(index.wrapping_mul(scale)), (!guest_address).then_some(base))
        }
    };
    // The guest's address space is at a multiple of 4 GiB.
    let addr = address as u32;
    if let Some(after) = after
        && rn != 31
    {
        // Moved out of the guest's address space it is not a host address of it any more, and is made one again.
        registers.x[rn as usize] = view + (after as u32) as u64;
    }

    if pair {
        // Within a page, whoever is asked has one thing to say about both.
        if addr & 0xFFF <= 0xFF8 && addr < 0x8000_0000 {
            if load {
                let value: u64 = space.read(VAddr(addr));
                registers.set_loaded(fp, rt, value as u32);
                registers.set_loaded(fp, rt2, (value >> 32) as u32);
            } else {
                let value = registers.stored(fp, rt) as u64 | (registers.stored(fp, rt2) as u64) << 32;
                space.write(VAddr(addr), value);
            }
            return;
        }
        for (addr, r) in [(addr, rt), (addr.wrapping_add(4), rt2)] {
            if load {
                let value = space.read(VAddr(addr));
                registers.set_loaded(fp, r, value);
            } else {
                space.write(VAddr(addr), registers.stored(fp, r));
            }
        }
        return;
    }
    let addr = VAddr(addr);
    if load {
        let value = match (size, sign) {
            (1, false) => space.read::<u8>(addr) as u32,
            (1, true) => space.read::<i8>(addr) as u32,
            (2, false) => space.read::<u16>(addr) as u32,
            (2, true) => space.read::<i16>(addr) as u32,
            _ => space.read(addr),
        };
        registers.set_loaded(fp, rt, value);
    } else {
        let value = registers.stored(fp, rt);
        match size {
            1 => space.write(addr, value as u8),
            2 => space.write(addr, value as u16),
            _ => space.write(addr, value),
        }
    }
}

/// The access of the first instruction. What is next to it and by the same register is of the same instruction of the
/// guest, as a rule (of one that moves several registers), and would fault too: it is carried out along with it.
/// Returns how many instructions that were. `None` if the first is no access of direct code.
pub fn carry_out(
    registers: &mut HostRegisters,
    code: impl Fn(usize) -> u32,
    space: &AddressSpace,
    view: u64,
) -> Option<usize> {
    const MOST: usize = 16;
    let first = decode(code(0))?;
    emulate(registers, first, space, view);
    let is_kept = first.base == ACCESS_BASE_SCRATCH || abi::GUEST_GPR.contains(&first.base);
    let mut count = 1;
    while is_kept && count < MOST {
        match decode(code(count)) {
            Some(next) if next.base == first.base && next.load == first.load => emulate(registers, next, space, view),
            _ => break,
        }
        count += 1;
    }
    Some(count)
}

/// Where a load from the entry table looks, by its register. `None` if it is another load.
pub fn table_index(word: u32) -> Option<u8> {
    (field(word, 5, 5) == host_reg::ENTRY_TABLE as u32).then_some(index_of(word))
}
/// The index register of a load.
pub fn index_of(word: u32) -> u8 {
    field(word, 16, 5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jit_asm::assembler::{Access as Kind, Assembler, HostExtend, Indexing, PairOf};
    use cal3ds_api::PAddr;
    use cal3ds_api::regions::*;
    use cal3ds_mem::{GuestMemory, PageTable};
    use std::sync::Arc;

    const VIEW: u64 = 0x77_0000_0000;
    const AT: u32 = HEAP_VADDR;

    fn space() -> (Arc<GuestMemory>, AddressSpace) {
        let memory = GuestMemory::new(true).unwrap();
        let space = memory.space(&PageTable::new());
        space.map(VAddr(AT), 2 * PAGE_SIZE, PAddr(FCRAM_PADDR));
        for at in (0..2 * PAGE_SIZE).step_by(4) {
            space.write(VAddr(AT + at), 0x8000_0080u32 | at << 12);
        }
        (memory, space)
    }
    fn run(registers: &mut HostRegisters, space: &AddressSpace, write: impl FnOnce(&mut Assembler)) -> usize {
        let mut code = Assembler::default();
        write(&mut code);
        code.ret(30);
        carry_out(registers, |n| code.code[n], space, VIEW).unwrap()
    }

    #[test]
    fn loads_of_each_kind() {
        let (_memory, space) = space();
        let mut r = HostRegisters::zeroed();
        r.x[7] = VIEW + AT as u64 + 0x100;
        let word = 0x8010_0080u32;
        let kind = |size, sign| Kind { load: true, size, sign, fp: false };
        for (access, want) in [
            (kind(2, false), word),
            (kind(1, false), word & 0xFFFF),
            (kind(0, false), 0x80),
            (kind(0, true), 0xFFFF_FF80),
            (kind(1, true), 0x80),
        ] {
            r.x[8] = !0;
            assert_eq!(run(&mut r, &space, |c| c.mem_unsigned(access, 8, 7, 0)), 1);
            assert_eq!(r.x[8], want as u64);
        }
        r.q[9] = [!0; 2];
        run(&mut r, &space, |c| c.mem_unscaled(Kind::LOAD_S, 9, 7, -4));
        assert_eq!(r.q[9], [0x800F_C080, 0]);
        assert_eq!(r.x[7], VIEW + AT as u64 + 0x100);
        // To the zero register: only the address matters.
        run(&mut r, &space, |c| c.mem_indexed(Kind::LOAD_W, 31, 7, 8, true));
        assert_eq!(r.x[7], VIEW + AT as u64 + 0x108);
        run(&mut r, &space, |c| c.mem_indexed(Kind::LOAD_W, 8, 7, -8, false));
        assert_eq!((r.x[7], r.x[8]), (VIEW + AT as u64 + 0x100, 0x8010_8080));
        // The base itself.
        run(&mut r, &space, |c| c.mem_unsigned(Kind::LOAD_W, 7, 7, 0));
        assert_eq!(r.x[7], word as u64);
    }

    #[test]
    fn indexes_with_and_without_a_sign() {
        let (_memory, space) = space();
        let mut r = HostRegisters::zeroed();
        // A guest address, whatever is above it, from a base with a distance.
        (r.x[0], r.x[9]) = (VIEW + 4, 0xDEAD_0000_0000 | (AT + 0x10) as u64);
        run(&mut r, &space, |c| c.mem_register(Kind::LOAD_W, 8, 0, 9, HostExtend::Uxtw, false));
        assert_eq!((r.x[8], r.x[0]), (0x8001_4080, VIEW + 4));
        // Behind a register of the guest, backwards and scaled. The address is made one of the guest's again.
        (r.x[7], r.x[9]) = (VIEW + (1 << 32) + AT as u64 + 0x20, -4i32 as u32 as u64);
        run(&mut r, &space, |c| c.mem_register(Kind::LOAD_W, 8, 7, 9, HostExtend::Sxtw, true));
        assert_eq!((r.x[8], r.x[7]), (0x8001_0080, VIEW + AT as u64 + 0x20));
    }

    #[test]
    fn neighbours_go_along() {
        let (_memory, space) = space();
        let mut r = HostRegisters::zeroed();
        let end = AT as u64 + PAGE_SIZE as u64;
        r.x[4] = VIEW + end - 12;
        for n in 10..16 {
            r.x[n] = 0x1111_1111 * n as u64;
        }
        r.q[20] = [0xF0F0, 1];
        // The second pair is on two pages. The load behind them is another matter.
        let count = run(&mut r, &space, |c| {
            c.pair(false, PairOf::W, [10, 11], 4, 0, Indexing::Offset);
            c.pair(false, PairOf::W, [12, 13], 4, 8, Indexing::Pre);
            c.mem_unsigned(Kind { size: 1, ..Kind::STORE_W }, 14, 4, 4); // (times 2)
            c.mem_unsigned(Kind { size: 0, ..Kind::STORE_W }, 15, 4, 12);
            c.pair(false, PairOf::S, [20, 20], 4, 16, Indexing::Pre);
            c.mem_unsigned(Kind::LOAD_W, 10, 4, 0);
        });
        assert_eq!(count, 5);
        assert_eq!(r.x[4], VIEW + end + 12);
        let read = |at: u64| space.read::<u32>(VAddr(at as u32));
        assert_eq!([read(end - 12), read(end - 8)], [0xAAAA_AAAA, 0xBBBB_BBBB]);
        assert_eq!([read(end - 4), read(end)], [0xCCCC_CCCC, 0xDDDD_DDDD]);
        assert_eq!([read(end + 4), read(end + 8)], [0x8100_EEEE, 0x8100_80FF]);
        assert_eq!([read(end + 12), read(end + 16), read(end + 20)], [0xF0F0, 0xF0F0, 0x8101_4080]);
    }

    #[test]
    fn a_pair_after_the_move_is_at_the_old_place() {
        let (_memory, space) = space();
        let mut r = HostRegisters::zeroed();
        r.x[4] = VIEW + AT as u64;
        run(&mut r, &space, |c| c.pair(true, PairOf::S, [16, 17], 4, 8, Indexing::Post));
        assert_eq!((r.q[16][0], r.q[17][0], r.x[4]), (0x8000_0080, 0x8000_4080, VIEW + AT as u64 + 8));
    }

    #[test]
    fn other_instructions_are_none() {
        let mut code = Assembler::default();
        code.ldr_x(1, 7, 0);
        code.pair(true, PairOf::X, [1, 2], 7, 0, Indexing::Offset);
        code.pair(true, PairOf::D, [1, 2], 7, 0, Indexing::Offset);
        code.ldar_w(1, 7);
        code.mem_register(Kind::LOAD_W, 1, 7, 2, HostExtend::Uxtx, false);
        code.mem_q(true, 1, 7, 0);
        code.mov(1, 2);
        code.ret(30);
        for word in code.code {
            assert_eq!(decode(word), None, "{word:08x}");
        }
    }
}

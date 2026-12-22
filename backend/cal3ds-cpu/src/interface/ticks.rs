// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-interface-state`: how many cycles an instruction takes on the console (`arm_tick_counts.cpp`).
//!
//! An estimate per instruction, without memory, cache or dependency stalls. A core counts it once when it decodes, so
//! the tables are searched row by row and need no index. The first row that matches wins, so their order matters.

use Cycles::{Fixed, Of};

/// Refill of the 8-stage pipeline after a PC write that program flow prediction cannot handle. ARM DDI 0211 says 5 to 7.
const PIPELINE_FLUSH: u32 = 7;
/// Indirect branches through a register other than `lr` hit the branch target cache only while the target is stable:
/// the average of a fold and a flush.
const INDIRECT_BRANCH: u32 = 4;

#[derive(Clone, Copy)]
enum Cycles {
    Fixed(u32),
    Of(fn(u32) -> u32),
}

#[derive(Clone, Copy)]
struct Row {
    mask: u32,
    expect: u32,
    cycles: Cycles,
}

/// `pattern` is the encoding from the highest bit down. Only `0` and `1` have to match, the rest names the fields.
const fn row(pattern: &str, cycles: Cycles) -> Row {
    let bits = pattern.as_bytes();
    assert!(bits.len() == 32 || bits.len() == 16);
    let (mut mask, mut expect, mut i) = (0, 0, 0);
    while i < bits.len() {
        mask = mask << 1 | (bits[i] == b'0' || bits[i] == b'1') as u32;
        expect = expect << 1 | (bits[i] == b'1') as u32;
        i += 1;
    }
    Row { mask, expect, cycles }
}

/// The tables are `static`, so that a lookup does not build them on the stack.
fn lookup(table: &[Row], instruction: u32) -> u32 {
    match table.iter().find(|row| instruction & row.mask == row.expect).map(|row| row.cycles) {
        Some(Fixed(cycles)) => cycles,
        Some(Of(cycles)) => cycles(instruction),
        None => 1,
    }
}

/// Cycles that an ARM instruction takes on the console, for all cores. Never more than 255.
pub fn ticks_of_arm(instruction: u32) -> u32 {
    lookup(&ARM, instruction)
}

/// The same for Thumb. A 32-bit instruction has its first halfword in the high 16 bits.
pub fn ticks_of_thumb(instruction: u32) -> u32 {
    // The only 32-bit encodings of ARMv6 are the BL and BLX pairs, which are predicted: 1, like all that is unknown.
    if instruction >> 16 != 0 { 1 } else { lookup(&THUMB16, instruction) }
}

fn bit(i: u32, n: u32) -> bool {
    i >> n & 1 != 0
}
/// The register in bits 12 to 15 is the PC.
fn writes_pc(i: u32) -> bool {
    i >> 12 & 15 == 15
}
fn unshifted(i: u32) -> bool {
    i & 0xFE0 == 0
}

fn alu(i: u32) -> u32 {
    if writes_pc(i) { PIPELINE_FLUSH } else { 1 }
}
fn alu_shift_by_register(i: u32) -> u32 {
    alu(i) + 1
}
/// A plain `mov pc, lr` is a procedure return, predicted by the return stack.
fn mov_register(i: u32) -> u32 {
    if i & 15 == 14 && unshifted(i) { 1 } else { alu(i) }
}
/// Loads issue in one cycle. One into the PC is a branch, as in a jump table, and flushes.
fn load(i: u32) -> u32 {
    if writes_pc(i) { PIPELINE_FLUSH - 1 } else { 1 }
}
/// `ldr pc, [sp...]` is a procedure return, predicted by the return stack.
fn load_immediate(i: u32) -> u32 {
    if i >> 16 & 15 == 13 { 1 } else { load(i) }
}
/// The shift of a scaled register offset takes one more cycle.
fn load_register(i: u32) -> u32 {
    if writes_pc(i) || unshifted(i) { load(i) } else { 2 }
}
fn store_register(i: u32) -> u32 {
    if unshifted(i) { 1 } else { 2 }
}
/// Two registers per cycle over the 64-bit data path. A pop with the PC is a procedure return, predicted by the return
/// stack, so it costs nothing on top. The register list is the low `bits` bits.
fn multiple(i: u32, bits: u32) -> u32 {
    1 + (i & ((1 << bits) - 1)).count_ones() / 2
}
/// `bx lr` is a procedure return, predicted by the return stack. The register is the low 4 bits.
fn indirect_branch(i: u32) -> u32 {
    if i & 15 == 14 { 1 } else { INDIRECT_BRANCH }
}
/// Only the flags: 1. Any other field of the status register: 4.
fn msr(i: u32) -> u32 {
    if i >> 16 & 15 == 0b1000 { 1 } else { 4 }
}
fn vfp_load_store(i: u32) -> u32 {
    let (p, u, w) = (bit(i, 24), bit(i, 23), bit(i, 21));
    if !p && !u {
        // MCRR and MRRC to the VFP (VMOV to or from a pair of core registers) share this encoding space: P=U=0 is not a
        // valid addressing mode of a VFP load or store.
        2
    } else if p && !w {
        // VLDR and VSTR
        1
    } else {
        // VLDM, VSTM, VPUSH and VPOP: the immediate counts words, and two words transfer per cycle.
        1 + (i & 0xFF) / 2
    }
}

#[rustfmt::skip]
static ARM: [Row; 224] = [
    // branch instructions
    // direct branches and calls are BTAC/statically predicted (folded when
    // predicted; we charge the issue slot), BX lr is a return-stack-predicted
    // return; indirect branches through other registers depend on target
    // stability
    row("1111101hvvvvvvvvvvvvvvvvvvvvvvvv", Fixed(1)), // BLX (imm) - v5
    row("cccc000100101111111111110011mmmm", Fixed(2)), // BLX (reg) - v5
    row("cccc1010vvvvvvvvvvvvvvvvvvvvvvvv", Fixed(1)), // B - v1
    row("cccc1011vvvvvvvvvvvvvvvvvvvvvvvv", Fixed(1)), // BL - v1
    row("cccc000100101111111111110001mmmm", Of(indirect_branch)), // BX - v4T
    row("cccc000100101111111111110010mmmm", Fixed(1)), // BXJ - v5J
    // floating-point (VFP11) instructions
    // must precede the generic coprocessor entries below, Bit 8 selects double
    // precision. Divide/sqrt block the non-pipelined DS unit for their full
    // throughput; other data-processing operations are pipelined
    row("cccc11101-00--------101z-0-0----", Of(|i| if bit(i, 8) { 29 } else { 15 })), // VDIV - VFPv2
    row("cccc11101-110001----101z11-0----", Of(|i| if bit(i, 8) { 29 } else { 15 })), // VSQRT - VFPv2
    row("cccc1110------------101z---0----", Of(|i| if bit(i, 8) { 2 } else { 1 })), // VFP DP op - VFPv2
    row("cccc110pu-w---------101-vvvvvvvv", Of(vfp_load_store)), // VFP load/store - VFPv2
    // Coprocessor instructions
    row("cccc1110ooooNNNNDDDDppppooo0MMMM", Fixed(1)), // CDP - v2  (CDP2:  v5)
    row("cccc110pudw1nnnnDDDDppppvvvvvvvv", Fixed(1)), // LDC - v2  (LDC2:  v5)
    row("cccc1110ooo0NNNNttttppppooo1MMMM", Fixed(2)), // MCR - v2  (MCR2:  v5)
    row("cccc11000100uuuuttttppppooooMMMM", Fixed(2)), // MCRR - v5E (MCRR2: v6)
    row("cccc1110ooo1NNNNttttppppooo1MMMM", Fixed(2)), // MRC - v2  (MRC2:  v5)
    row("cccc11000101uuuuttttppppooooMMMM", Fixed(2)), // MRRC - v5E (MRRC2: v6)
    row("cccc110pudw0nnnnDDDDppppvvvvvvvv", Fixed(1)), // STC - v2  (STC2:  v5)
    // Data Processing instructions
    row("cccc0010101Snnnnddddrrrrvvvvvvvv", Of(alu)), // ADC (imm) - v1
    row("cccc0000101Snnnnddddvvvvvrr0mmmm", Of(alu)), // ADC (reg) - v1
    row("cccc0000101Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // ADC (rsr) - v1
    row("cccc0010100Snnnnddddrrrrvvvvvvvv", Of(alu)), // ADD (imm) - v1
    row("cccc0000100Snnnnddddvvvvvrr0mmmm", Of(alu)), // ADD (reg) - v1
    row("cccc0000100Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // ADD (rsr) - v1
    row("cccc0010000Snnnnddddrrrrvvvvvvvv", Of(alu)), // AND (imm) - v1
    row("cccc0000000Snnnnddddvvvvvrr0mmmm", Of(alu)), // AND (reg) - v1
    row("cccc0000000Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // AND (rsr) - v1
    row("cccc0011110Snnnnddddrrrrvvvvvvvv", Of(alu)), // BIC (imm) - v1
    row("cccc0001110Snnnnddddvvvvvrr0mmmm", Of(alu)), // BIC (reg) - v1
    row("cccc0001110Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // BIC (rsr) - v1
    row("cccc00110111nnnn0000rrrrvvvvvvvv", Of(alu)), // CMN (imm) - v1
    row("cccc00010111nnnn0000vvvvvrr0mmmm", Of(alu)), // CMN (reg) - v1
    row("cccc00010111nnnn0000ssss0rr1mmmm", Of(alu_shift_by_register)), // CMN (rsr) - v1
    row("cccc00110101nnnn0000rrrrvvvvvvvv", Of(alu)), // CMP (imm) - v1
    row("cccc00010101nnnn0000vvvvvrr0mmmm", Of(alu)), // CMP (reg) - v1
    row("cccc00010101nnnn0000ssss0rr1mmmm", Of(alu_shift_by_register)), // CMP (rsr) - v1
    row("cccc0010001Snnnnddddrrrrvvvvvvvv", Of(alu)), // EOR (imm) - v1
    row("cccc0000001Snnnnddddvvvvvrr0mmmm", Of(alu)), // EOR (reg) - v1
    row("cccc0000001Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // EOR (rsr) - v1
    row("cccc0011101S0000ddddrrrrvvvvvvvv", Of(alu)), // MOV (imm) - v1
    row("cccc0001101S0000ddddvvvvvrr0mmmm", Of(mov_register)), // MOV (reg) - v1
    row("cccc0001101S0000ddddssss0rr1mmmm", Of(alu_shift_by_register)), // MOV (rsr) - v1
    row("cccc0011111S0000ddddrrrrvvvvvvvv", Of(alu)), // MVN (imm) - v1
    row("cccc0001111S0000ddddvvvvvrr0mmmm", Of(alu)), // MVN (reg) - v1
    row("cccc0001111S0000ddddssss0rr1mmmm", Of(alu_shift_by_register)), // MVN (rsr) - v1
    row("cccc0011100Snnnnddddrrrrvvvvvvvv", Of(alu)), // ORR (imm) - v1
    row("cccc0001100Snnnnddddvvvvvrr0mmmm", Of(alu)), // ORR (reg) - v1
    row("cccc0001100Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // ORR (rsr) - v1
    row("cccc0010011Snnnnddddrrrrvvvvvvvv", Of(alu)), // RSB (imm) - v1
    row("cccc0000011Snnnnddddvvvvvrr0mmmm", Of(alu)), // RSB (reg) - v1
    row("cccc0000011Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // RSB (rsr) - v1
    row("cccc0010111Snnnnddddrrrrvvvvvvvv", Of(alu)), // RSC (imm) - v1
    row("cccc0000111Snnnnddddvvvvvrr0mmmm", Of(alu)), // RSC (reg) - v1
    row("cccc0000111Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // RSC (rsr) - v1
    row("cccc0010110Snnnnddddrrrrvvvvvvvv", Of(alu)), // SBC (imm) - v1
    row("cccc0000110Snnnnddddvvvvvrr0mmmm", Of(alu)), // SBC (reg) - v1
    row("cccc0000110Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // SBC (rsr) - v1
    row("cccc0010010Snnnnddddrrrrvvvvvvvv", Of(alu)), // SUB (imm) - v1
    row("cccc0000010Snnnnddddvvvvvrr0mmmm", Of(alu)), // SUB (reg) - v1
    row("cccc0000010Snnnnddddssss0rr1mmmm", Of(alu_shift_by_register)), // SUB (rsr) - v1
    row("cccc00110011nnnn0000rrrrvvvvvvvv", Of(alu)), // TEQ (imm) - v1
    row("cccc00010011nnnn0000vvvvvrr0mmmm", Of(alu)), // TEQ (reg) - v1
    row("cccc00010011nnnn0000ssss0rr1mmmm", Of(alu_shift_by_register)), // TEQ (rsr) - v1
    row("cccc00110001nnnn0000rrrrvvvvvvvv", Of(alu)), // TST (imm) - v1
    row("cccc00010001nnnn0000vvvvvrr0mmmm", Of(alu)), // TST (reg) - v1
    row("cccc00010001nnnn0000ssss0rr1mmmm", Of(alu_shift_by_register)), // TST (rsr) - v1
    // Exception Generating instructions
    row("cccc00010010vvvvvvvvvvvv0111vvvv", Fixed(8)), // BKPT - v5
    row("cccc1111vvvvvvvvvvvvvvvvvvvvvvvv", Fixed(8)), // SVC - v1
    row("111001111111------------1111----", Fixed(8)), // UDF
    // Extension instructions
    row("cccc011010101111ddddrr000111mmmm", Fixed(1)), // SXTB - v6
    row("cccc011010001111ddddrr000111mmmm", Fixed(1)), // SXTB16 - v6
    row("cccc011010111111ddddrr000111mmmm", Fixed(1)), // SXTH - v6
    row("cccc01101010nnnnddddrr000111mmmm", Fixed(1)), // SXTAB - v6
    row("cccc01101000nnnnddddrr000111mmmm", Fixed(1)), // SXTAB16 - v6
    row("cccc01101011nnnnddddrr000111mmmm", Fixed(1)), // SXTAH - v6
    row("cccc011011101111ddddrr000111mmmm", Fixed(1)), // UXTB - v6
    row("cccc011011001111ddddrr000111mmmm", Fixed(1)), // UXTB16 - v6
    row("cccc011011111111ddddrr000111mmmm", Fixed(1)), // UXTH - v6
    row("cccc01101110nnnnddddrr000111mmmm", Fixed(1)), // UXTAB - v6
    row("cccc01101100nnnnddddrr000111mmmm", Fixed(1)), // UXTAB16 - v6
    row("cccc01101111nnnnddddrr000111mmmm", Fixed(1)), // UXTAH - v6
    // Hint instructions
    row("11110101uz01nnnn1111iiiiiiiiiiii", Fixed(1)), // PLD (imm) - v5E for PLD; v7 for PLDW
    row("11110111uz01nnnn1111iiiiitt0mmmm", Fixed(1)), // PLD (reg) - v5E for PLD; v7 for PLDW
    row("----0011001000001111000000000100", Fixed(1)), // SEV - v6K
    row("----0011001000001111000000000010", Fixed(1)), // WFE - v6K
    row("----0011001000001111000000000011", Fixed(1)), // WFI - v6K
    row("----0011001000001111000000000001", Fixed(1)), // YIELD - v6K
    // Synchronization Primitive instructions
    row("11110101011111111111000000011111", Fixed(1)), // CLREX - v6K
    row("cccc00010000nnnntttt00001001uuuu", Fixed(4)), // SWP - v2S (v6: Deprecated)
    row("cccc00010100nnnntttt00001001uuuu", Fixed(4)), // SWPB - v2S (v6: Deprecated)
    row("cccc00011000nnnndddd11111001mmmm", Fixed(2)), // STREX - v6
    row("cccc00011001nnnndddd111110011111", Fixed(2)), // LDREX - v6
    row("cccc00011010nnnndddd11111001mmmm", Fixed(2)), // STREXD - v6K
    row("cccc00011011nnnndddd111110011111", Fixed(2)), // LDREXD - v6K
    row("cccc00011100nnnndddd11111001mmmm", Fixed(2)), // STREXB - v6K
    row("cccc00011101nnnndddd111110011111", Fixed(2)), // LDREXB - v6K
    row("cccc00011110nnnndddd11111001mmmm", Fixed(2)), // STREXH - v6K
    row("cccc00011111nnnndddd111110011111", Fixed(2)), // LDREXH - v6K
    // Load/Store instructions
    row("----0100-111--------------------", Fixed(1)), // LDRBT (A1) - v1
    row("----0110-111---------------0----", Fixed(1)), // LDRBT (A2) - v1
    row("----0100-011--------------------", Fixed(1)), // LDRT (A1) - v1
    row("----0110-011---------------0----", Fixed(1)), // LDRT (A2) - v1
    row("----0100-110--------------------", Fixed(1)), // STRBT (A1) - v1
    row("----0110-110---------------0----", Fixed(1)), // STRBT (A2) - v1
    row("----0100-010--------------------", Fixed(1)), // STRT (A1) - v1
    row("----0110-010---------------0----", Fixed(1)), // STRT (A2) - v1
    row("cccc0101u0011111ttttvvvvvvvvvvvv", Of(load)), // LDR (lit) - v1
    row("cccc010pu0w1nnnnttttvvvvvvvvvvvv", Of(load_immediate)), // LDR (imm) - v1
    row("cccc011pu0w1nnnnttttvvvvvrr0mmmm", Of(load_register)), // LDR (reg) - v1
    row("cccc0101u1011111ttttvvvvvvvvvvvv", Of(load)), // LDRB (lit) - v1
    row("cccc010pu1w1nnnnttttvvvvvvvvvvvv", Of(load_immediate)), // LDRB (imm) - v1
    row("cccc011pu1w1nnnnttttvvvvvrr0mmmm", Of(load_register)), // LDRB (reg) - v1
    row("cccc0001u1001111ttttvvvv1101vvvv", Fixed(1)), // LDRD (lit) - v5E
    row("cccc000pu1w0nnnnttttvvvv1101vvvv", Fixed(1)), // LDRD (imm) - v5E
    row("cccc000pu0w0nnnntttt00001101mmmm", Fixed(1)), // LDRD (reg) - v5E
    row("cccc000pu1w11111ttttvvvv1011vvvv", Of(load)), // LDRH (lit) - v4
    row("cccc000pu1w1nnnnttttvvvv1011vvvv", Of(load)), // LDRH (imm) - v4
    row("cccc000pu0w1nnnntttt00001011mmmm", Of(load)), // LDRH (reg) - v4
    row("cccc0001u1011111ttttvvvv1101vvvv", Of(load)), // LDRSB (lit) - v4
    row("cccc000pu1w1nnnnttttvvvv1101vvvv", Of(load)), // LDRSB (imm) - v4
    row("cccc000pu0w1nnnntttt00001101mmmm", Of(load)), // LDRSB (reg) - v4
    row("cccc0001u1011111ttttvvvv1111vvvv", Of(load)), // LDRSH (lit) - v4
    row("cccc000pu1w1nnnnttttvvvv1111vvvv", Of(load)), // LDRSH (imm) - v4
    row("cccc000pu0w1nnnntttt00001111mmmm", Of(load)), // LDRSH (reg) - v4
    row("cccc010pu0w0nnnnttttvvvvvvvvvvvv", Fixed(1)), // STR (imm) - v1
    row("cccc011pu0w0nnnnttttvvvvvrr0mmmm", Of(store_register)), // STR (reg) - v1
    row("cccc010pu1w0nnnnttttvvvvvvvvvvvv", Fixed(1)), // STRB (imm) - v1
    row("cccc011pu1w0nnnnttttvvvvvrr0mmmm", Of(store_register)), // STRB (reg) - v1
    row("cccc000pu1w0nnnnttttvvvv1111vvvv", Fixed(1)), // STRD (imm) - v5E
    row("cccc000pu0w0nnnntttt00001111mmmm", Fixed(1)), // STRD (reg) - v5E
    row("cccc000pu1w0nnnnttttvvvv1011vvvv", Fixed(1)), // STRH (imm) - v4
    row("cccc000pu0w0nnnntttt00001011mmmm", Fixed(1)), // STRH (reg) - v4
    // Load/Store Multiple instructions
    row("cccc100010w1nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // LDM - v1
    row("cccc100000w1nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // LDMDA - v1
    row("cccc100100w1nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // LDMDB - v1
    row("cccc100110w1nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // LDMIB - v1
    row("----100--101--------------------", Fixed(1)), // LDM (usr reg) - v1
    row("----100--1-1----1---------------", Fixed(1)), // LDM (exce ret) - v1
    row("cccc100010w0nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // STM - v1
    row("cccc100000w0nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // STMDA - v1
    row("cccc100100w0nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // STMDB - v1
    row("cccc100110w0nnnnxxxxxxxxxxxxxxxx", Of(|i| multiple(i, 16))), // STMIB - v1
    row("----100--100--------------------", Fixed(1)), // STM (usr reg) - v1
    // Miscellaneous instructions
    row("cccc000101101111dddd11110001mmmm", Fixed(1)), // CLZ - v5
    row("----0011001000001111000000000000", Fixed(1)), // NOP - v6K
    row("cccc01101000nnnndddd11111011mmmm", Fixed(1)), // SEL - v6
    // Unsigned Sum of Absolute Differences instructions
    row("cccc01111000dddd1111mmmm0001nnnn", Fixed(1)), // USAD8 - v6
    row("cccc01111000ddddaaaammmm0001nnnn", Fixed(1)), // USADA8 - v6
    // Packing instructions
    row("cccc01101000nnnnddddvvvvv001mmmm", Fixed(1)), // PKHBT - v6K
    row("cccc01101000nnnnddddvvvvv101mmmm", Fixed(1)), // PKHTB - v6K
    // Reversal instructions
    row("cccc011010111111dddd11110011mmmm", Fixed(1)), // REV - v6
    row("cccc011010111111dddd11111011mmmm", Fixed(1)), // REV16 - v6
    row("cccc011011111111dddd11111011mmmm", Fixed(1)), // REVSH - v6
    // Saturation instructions
    row("cccc0110101vvvvvddddvvvvvr01nnnn", Fixed(1)), // SSAT - v6
    row("cccc01101010vvvvdddd11110011nnnn", Fixed(1)), // SSAT16 - v6
    row("cccc0110111vvvvvddddvvvvvr01nnnn", Fixed(1)), // USAT - v6
    row("cccc01101110vvvvdddd11110011nnnn", Fixed(1)), // USAT16 - v6
    // Multiply (Normal) instructions
    row("cccc0000001Sddddaaaammmm1001nnnn", Of(|i| if bit(i, 20) { 5 } else { 2 })), // MLA - v2
    row("cccc0000000Sdddd0000mmmm1001nnnn", Of(|i| if bit(i, 20) { 5 } else { 2 })), // MUL - v2
    // Multiply (Long) instructions
    row("cccc0000111Sddddaaaammmm1001nnnn", Of(|i| if bit(i, 20) { 6 } else { 3 })), // SMLAL - v3M
    row("cccc0000110Sddddaaaammmm1001nnnn", Of(|i| if bit(i, 20) { 6 } else { 3 })), // SMULL - v3M
    row("cccc00000100ddddaaaammmm1001nnnn", Fixed(3)), // UMAAL - v6
    row("cccc0000101Sddddaaaammmm1001nnnn", Of(|i| if bit(i, 20) { 6 } else { 3 })), // UMLAL - v3M
    row("cccc0000100Sddddaaaammmm1001nnnn", Of(|i| if bit(i, 20) { 6 } else { 3 })), // UMULL - v3M
    // Multiply (Halfword) instructions
    row("cccc00010100ddddaaaammmm1xy0nnnn", Fixed(2)), // SMLALXY - v5xP
    row("cccc00010000ddddaaaammmm1xy0nnnn", Fixed(1)), // SMLAXY - v5xP
    row("cccc00010110dddd0000mmmm1xy0nnnn", Fixed(1)), // SMULXY - v5xP
    // Multiply (Word by Halfword) instructions
    row("cccc00010010ddddaaaammmm1y00nnnn", Fixed(1)), // SMLAWY - v5xP
    row("cccc00010010dddd0000mmmm1y10nnnn", Fixed(1)), // SMULWY - v5xP
    // Multiply (Most Significant Word) instructions
    row("cccc01110101dddd1111mmmm00R1nnnn", Fixed(2)), // SMMUL - v6
    row("cccc01110101ddddaaaammmm00R1nnnn", Fixed(2)), // SMMLA - v6
    row("cccc01110101ddddaaaammmm11R1nnnn", Fixed(2)), // SMMLS - v6
    // Multiply (Dual) instructions
    row("cccc01110000ddddaaaammmm00M1nnnn", Fixed(2)), // SMLAD - v6
    row("cccc01110100ddddaaaammmm00M1nnnn", Fixed(2)), // SMLALD - v6
    row("cccc01110000ddddaaaammmm01M1nnnn", Fixed(2)), // SMLSD - v6
    row("cccc01110100ddddaaaammmm01M1nnnn", Fixed(2)), // SMLSLD - v6
    row("cccc01110000dddd1111mmmm00M1nnnn", Fixed(2)), // SMUAD - v6
    row("cccc01110000dddd1111mmmm01M1nnnn", Fixed(2)), // SMUSD - v6
    // Parallel Add/Subtract (Modulo) instructions
    row("cccc01100001nnnndddd11111001mmmm", Fixed(1)), // SADD8 - v6
    row("cccc01100001nnnndddd11110001mmmm", Fixed(1)), // SADD16 - v6
    row("cccc01100001nnnndddd11110011mmmm", Fixed(1)), // SASX - v6
    row("cccc01100001nnnndddd11110101mmmm", Fixed(1)), // SSAX - v6
    row("cccc01100001nnnndddd11111111mmmm", Fixed(1)), // SSUB8 - v6
    row("cccc01100001nnnndddd11110111mmmm", Fixed(1)), // SSUB16 - v6
    row("cccc01100101nnnndddd11111001mmmm", Fixed(1)), // UADD8 - v6
    row("cccc01100101nnnndddd11110001mmmm", Fixed(1)), // UADD16 - v6
    row("cccc01100101nnnndddd11110011mmmm", Fixed(1)), // UASX - v6
    row("cccc01100101nnnndddd11110101mmmm", Fixed(1)), // USAX - v6
    row("cccc01100101nnnndddd11111111mmmm", Fixed(1)), // USUB8 - v6
    row("cccc01100101nnnndddd11110111mmmm", Fixed(1)), // USUB16 - v6
    // Parallel Add/Subtract (Saturating) instructions
    row("cccc01100010nnnndddd11111001mmmm", Fixed(1)), // QADD8 - v6
    row("cccc01100010nnnndddd11110001mmmm", Fixed(1)), // QADD16 - v6
    row("cccc01100010nnnndddd11110011mmmm", Fixed(1)), // QASX - v6
    row("cccc01100010nnnndddd11110101mmmm", Fixed(1)), // QSAX - v6
    row("cccc01100010nnnndddd11111111mmmm", Fixed(1)), // QSUB8 - v6
    row("cccc01100010nnnndddd11110111mmmm", Fixed(1)), // QSUB16 - v6
    row("cccc01100110nnnndddd11111001mmmm", Fixed(1)), // UQADD8 - v6
    row("cccc01100110nnnndddd11110001mmmm", Fixed(1)), // UQADD16 - v6
    row("cccc01100110nnnndddd11110011mmmm", Fixed(1)), // UQASX - v6
    row("cccc01100110nnnndddd11110101mmmm", Fixed(1)), // UQSAX - v6
    row("cccc01100110nnnndddd11111111mmmm", Fixed(1)), // UQSUB8 - v6
    row("cccc01100110nnnndddd11110111mmmm", Fixed(1)), // UQSUB16 - v6
    // Parallel Add/Subtract (Halving) instructions
    row("cccc01100011nnnndddd11111001mmmm", Fixed(1)), // SHADD8 - v6
    row("cccc01100011nnnndddd11110001mmmm", Fixed(1)), // SHADD16 - v6
    row("cccc01100011nnnndddd11110011mmmm", Fixed(1)), // SHASX - v6
    row("cccc01100011nnnndddd11110101mmmm", Fixed(1)), // SHSAX - v6
    row("cccc01100011nnnndddd11111111mmmm", Fixed(1)), // SHSUB8 - v6
    row("cccc01100011nnnndddd11110111mmmm", Fixed(1)), // SHSUB16 - v6
    row("cccc01100111nnnndddd11111001mmmm", Fixed(1)), // UHADD8 - v6
    row("cccc01100111nnnndddd11110001mmmm", Fixed(1)), // UHADD16 - v6
    row("cccc01100111nnnndddd11110011mmmm", Fixed(1)), // UHASX - v6
    row("cccc01100111nnnndddd11110101mmmm", Fixed(1)), // UHSAX - v6
    row("cccc01100111nnnndddd11111111mmmm", Fixed(1)), // UHSUB8 - v6
    row("cccc01100111nnnndddd11110111mmmm", Fixed(1)), // UHSUB16 - v6
    // Saturated Add/Subtract instructions
    row("cccc00010000nnnndddd00000101mmmm", Fixed(1)), // QADD - v5xP
    row("cccc00010010nnnndddd00000101mmmm", Fixed(1)), // QSUB - v5xP
    row("cccc00010100nnnndddd00000101mmmm", Fixed(1)), // QDADD - v5xP
    row("cccc00010110nnnndddd00000101mmmm", Fixed(1)), // QDSUB - v5xP
    // Status Register Access instructions
    row("111100010000---00000000---0-----", Fixed(1)), // CPS - v6
    row("1111000100000001000000e000000000", Fixed(1)), // SETEND - v6
    row("cccc000100001111dddd000000000000", Fixed(1)), // MRS - v3
    row("cccc00110010mmmm1111rrrrvvvvvvvv", Of(msr)), // MSR (imm) - v3
    row("cccc00010010mmmm111100000000nnnn", Of(msr)), // MSR (reg) - v3
    row("1111100--0-1----0000101000000000", Fixed(9)), // RFE - v6
    row("1111100--1-0110100000101000-----", Fixed(1)), // SRS - v6
];

#[rustfmt::skip]
static THUMB16: [Row; 72] = [
    // Shift (immediate) add, subtract, move and compare instructions
    row("00000vvvvvmmmddd", Fixed(1)), // LSL (imm)
    row("00001vvvvvmmmddd", Fixed(1)), // LSR (imm)
    row("00010vvvvvmmmddd", Fixed(1)), // ASR (imm)
    row("0001100mmmnnnddd", Fixed(1)), // ADD (reg, T1)
    row("0001101mmmnnnddd", Fixed(1)), // SUB (reg)
    row("0001110vvvnnnddd", Fixed(1)), // ADD (imm, T1)
    row("0001111vvvnnnddd", Fixed(1)), // SUB (imm, T1)
    row("00100dddvvvvvvvv", Fixed(1)), // MOV (imm)
    row("00101nnnvvvvvvvv", Fixed(1)), // CMP (imm)
    row("00110dddvvvvvvvv", Fixed(1)), // ADD (imm, T2)
    row("00111dddvvvvvvvv", Fixed(1)), // SUB (imm, T2)
    // Data-processing instructions
    row("0100000000mmmddd", Fixed(1)), // AND (reg)
    row("0100000001mmmddd", Fixed(1)), // EOR (reg)
    row("0100000010mmmddd", Fixed(1)), // LSL (reg)
    row("0100000011mmmddd", Fixed(1)), // LSR (reg)
    row("0100000100mmmddd", Fixed(1)), // ASR (reg)
    row("0100000101mmmddd", Fixed(1)), // ADC (reg)
    row("0100000110mmmddd", Fixed(1)), // SBC (reg)
    row("0100000111sssddd", Fixed(1)), // ROR (reg)
    row("0100001000mmmnnn", Fixed(1)), // TST (reg)
    row("0100001001nnnddd", Fixed(1)), // RSB (imm)
    row("0100001010mmmnnn", Fixed(1)), // CMP (reg, T1)
    row("0100001011mmmnnn", Fixed(1)), // CMN (reg)
    row("0100001100mmmddd", Fixed(1)), // ORR (reg)
    row("0100001101nnnddd", Fixed(2)), // MUL (reg)
    row("0100001110mmmddd", Fixed(1)), // BIC (reg)
    row("0100001111mmmddd", Fixed(1)), // MVN (reg)
    // Special data instructions
    row("01000100Dmmmmddd", Fixed(1)), // ADD (reg, T2) - v4T, Low regs: v6T2
    row("01000101Nmmmmnnn", Fixed(1)), // CMP (reg, T2) - v4T
    row("01000110Dmmmmddd", Fixed(1)), // MOV (reg) - v4T, Low regs: v6
    // Store/Load single data item instructions
    row("01001tttvvvvvvvv", Fixed(1)), // LDR (literal)
    row("0101000mmmnnnttt", Fixed(1)), // STR (reg)
    row("0101001mmmnnnttt", Fixed(1)), // STRH (reg)
    row("0101010mmmnnnttt", Fixed(1)), // STRB (reg)
    row("0101011mmmnnnttt", Fixed(1)), // LDRSB (reg)
    row("0101100mmmnnnttt", Fixed(1)), // LDR (reg)
    row("0101101mmmnnnttt", Fixed(1)), // LDRH (reg)
    row("0101110mmmnnnttt", Fixed(1)), // LDRB (reg)
    row("0101111mmmnnnttt", Fixed(1)), // LDRSH (reg)
    row("01100vvvvvnnnttt", Fixed(1)), // STR (imm, T1)
    row("01101vvvvvnnnttt", Fixed(1)), // LDR (imm, T1)
    row("01110vvvvvnnnttt", Fixed(1)), // STRB (imm)
    row("01111vvvvvnnnttt", Fixed(1)), // LDRB (imm)
    row("10000vvvvvnnnttt", Fixed(1)), // STRH (imm)
    row("10001vvvvvnnnttt", Fixed(1)), // LDRH (imm)
    row("10010tttvvvvvvvv", Fixed(1)), // STR (imm, T2)
    row("10011tttvvvvvvvv", Fixed(1)), // LDR (imm, T2)
    // Generate relative address instructions
    row("10100dddvvvvvvvv", Fixed(1)), // ADR
    row("10101dddvvvvvvvv", Fixed(1)), // ADD (SP plus imm, T1)
    row("101100000vvvvvvv", Fixed(1)), // ADD (SP plus imm, T2) - v4T
    row("101100001vvvvvvv", Fixed(1)), // SUB (SP minus imm) - v4T
    // Hint instructions
    row("10111111--------", Fixed(1)), // NOP - IT on v7
    // Miscellaneous 16-bit instructions
    row("1011001000mmmddd", Fixed(1)), // SXTH - v6
    row("1011001001mmmddd", Fixed(1)), // SXTB - v6
    row("1011001010mmmddd", Fixed(1)), // UXTH - v6
    row("1011001011mmmddd", Fixed(1)), // UXTB - v6
    row("1011010xxxxxxxxx", Of(|i| multiple(i, 9))), // PUSH - v4T
    row("1011110xxxxxxxxx", Of(|i| multiple(i, 9))), // POP - v4T
    row("101101100101x000", Fixed(1)), // SETEND - v6
    row("10110110011m0aif", Fixed(1)), // CPS - v6
    row("1011101000mmmddd", Fixed(1)), // REV - v6
    row("1011101001mmmddd", Fixed(1)), // REV16 - v6
    row("1011101011mmmddd", Fixed(1)), // REVSH - v6
    row("10111110xxxxxxxx", Fixed(8)), // BKPT - v5
    // Store/Load multiple registers
    row("11000nnnxxxxxxxx", Of(|i| multiple(i, 8))), // STMIA
    row("11001nnnxxxxxxxx", Of(|i| multiple(i, 8))), // LDMIA
    // Branch instructions
    row("010001110mmmm000", Of(|i| indirect_branch(i >> 3))), // BX - v4T
    row("010001111mmmm000", Fixed(2)), // BLX (reg) - v5T
    row("11011110--------", Fixed(8)), // UDF
    row("11011111xxxxxxxx", Fixed(8)), // SVC
    row("1101ccccvvvvvvvv", Fixed(1)), // B (T1)
    row("11100vvvvvvvvvvv", Fixed(1)), // B (T2)
];

#[cfg(test)]
mod tests {
    //! The expected values are what `Core::TicksForInstruction` of the C++ returned, compiled and run on the PC.
    use super::*;

    /// FNV-1a over the ticks.
    fn digest(ticks: impl Iterator<Item = u32>) -> u64 {
        ticks.fold(0xCBF2_9CE4_8422_2325, |hash, t| (hash ^ u64::from(t)).wrapping_mul(0x100_0000_01B3))
    }

    #[test]
    fn each_row_costs_what_the_cpp_says() {
        for (vectors, ticks) in [
            (&ARM_VECTORS[..], ticks_of_arm as fn(u32) -> u32),
            (&THUMB16_VECTORS, ticks_of_thumb),
            (&THUMB32_VECTORS, ticks_of_thumb),
        ] {
            for &(instruction, expected) in vectors {
                assert_eq!(ticks(instruction), expected, "{instruction:08X}");
            }
        }
    }

    #[test]
    fn all_thumb_instructions_match_the_cpp() {
        assert_eq!(digest((0..0x1_0000).map(ticks_of_thumb)), 0x6BAF_0C2E_FB18_CA30);
    }

    #[test]
    fn arm_instructions_match_the_cpp() {
        // Bits 20 to 27 and 4 to 11 decide what an instruction is; every value of them, with four fillings of the rest.
        let grid = [0xE000_0000u32, 0xE00F_F00F, 0xE00D_000E, 0xF00F_0000].into_iter().flat_map(|rest| {
            (0..256u32).flat_map(move |high| (0..256u32).map(move |low| ticks_of_arm(rest | high << 20 | low << 4)))
        });
        assert_eq!(digest(grid), 0xAEA1_CAE8_A49C_B976);

        let mut x = 1u32;
        let random = (0..1 << 21).map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            ticks_of_arm(x)
        });
        assert_eq!(digest(random), 0xC0DB_3CDA_FA06_0C13);
    }

    #[rustfmt::skip]
    const ARM_VECTORS: [(u32, u32); 448] = [
        (0xFAF9CDC0, 1), (0xFBFFFFFF, 1), (0xE12FFF3B, 2), (0xE12FFF3F, 2), (0xEAEB0A8D, 1), (0xEAFFFFFF, 1),
        (0xEB49F4A3, 1), (0xEBFFFFFF, 1), (0xE12FFF11, 4), (0xE12FFF1F, 4), (0xE12FFF23, 1), (0xE12FFF2F, 1),
        (0xEEC1BA01, 15), (0xEECFFBAF, 29), (0xEEB14AC9, 15), (0xEEF1FBEF, 29), (0xEE721A2F, 1), (0xEEFFFBEF, 2),
        (0xEC3E4A34, 2), (0xEDFFFBFF, 128), (0xEEC93689, 1), (0xEEFFFFEF, 1), (0xED3ED40C, 1), (0xEDFFFFFF, 1),
        (0xEE6970FC, 2), (0xEEEFFFFF, 2), (0xEC4800E1, 2), (0xEC4FFFFF, 2), (0xEEFD4A9C, 2), (0xEEFFFFFF, 2),
        (0xEC5457DC, 1), (0xEC5FFFFF, 1), (0xECCD5945, 1), (0xEDEFFFFF, 1), (0xE2A78DC8, 1), (0xE2BFFFFF, 7),
        (0xE0AF21A6, 1), (0xE0BFFFEF, 7), (0xE0B12F31, 2), (0xE0BFFF7F, 8), (0xE283AD05, 1), (0xE29FFFFF, 7),
        (0xE08BE266, 1), (0xE09FFFEF, 7), (0xE09A0C5B, 2), (0xE09FFF7F, 8), (0xE21EA456, 1), (0xE21FFFFF, 7),
        (0xE00FF3C3, 7), (0xE01FFFEF, 7), (0xE0073F71, 2), (0xE01FFF7F, 8), (0xE3DF8ABC, 1), (0xE3DFFFFF, 7),
        (0xE1C85262, 1), (0xE1DFFFEF, 7), (0xE1D8FF3B, 8), (0xE1DFFF7F, 8), (0xE3760F7C, 1), (0xE37F0FFF, 1),
        (0xE17E05C8, 1), (0xE17F0FEF, 1), (0xE1790B3E, 2), (0xE17F0F7F, 2), (0xE3560780, 1), (0xE35F0FFF, 1),
        (0xE15D00A3, 1), (0xE15F0FEF, 1), (0xE1510231, 2), (0xE15F0F7F, 2), (0xE235C5D7, 1), (0xE23FFFFF, 7),
        (0xE03F3D26, 1), (0xE03FFFEF, 7), (0xE032415E, 2), (0xE03FFF7F, 8), (0xE3B01B9E, 1), (0xE3B0FFFF, 7),
        (0xE1A083E8, 1), (0xE1B0FFEF, 7), (0xE1B05A39, 2), (0xE1B0FF7F, 8), (0xE3E089A0, 1), (0xE3F0FFFF, 7),
        (0xE1E0996F, 1), (0xE1F0FFEF, 7), (0xE1F07637, 2), (0xE1F0FF7F, 8), (0xE38BA890, 1), (0xE39FFFFF, 7),
        (0xE19C7149, 1), (0xE19FFFEF, 7), (0xE195941A, 2), (0xE19FFF7F, 8), (0xE262EFAD, 1), (0xE27FFFFF, 7),
        (0xE0662B88, 1), (0xE07FFFEF, 7), (0xE0696E1A, 2), (0xE07FFF7F, 8), (0xE2F29E64, 1), (0xE2FFFFFF, 7),
        (0xE0F79D88, 1), (0xE0FFFFEF, 7), (0xE0F04B57, 2), (0xE0FFFF7F, 8), (0xE2C86F1F, 1), (0xE2DFFFFF, 7),
        (0xE0D2F680, 7), (0xE0DFFFEF, 7), (0xE0D2D610, 2), (0xE0DFFF7F, 8), (0xE254FC48, 7), (0xE25FFFFF, 7),
        (0xE047CA44, 1), (0xE05FFFEF, 7), (0xE0530E57, 2), (0xE05FFF7F, 8), (0xE333025F, 1), (0xE33F0FFF, 1),
        (0xE13E00EC, 1), (0xE13F0FEF, 1), (0xE135055A, 2), (0xE13F0F7F, 2), (0xE3120D2A, 1), (0xE31F0FFF, 1),
        (0xE1190B05, 1), (0xE11F0FEF, 1), (0xE1190C57, 2), (0xE11F0F7F, 2), (0xE1234777, 8), (0xE12FFF7F, 8),
        (0xEFD55D52, 8), (0xEFFFFFFF, 8), (0xE7F968F2, 8), (0xE7FFFFFF, 8), (0xE6AF2476, 1), (0xE6AFFC7F, 1),
        (0xE68F5870, 1), (0xE68FFC7F, 1), (0xE6BFD872, 1), (0xE6BFFC7F, 1), (0xE6ABE875, 1), (0xE6AFFC7F, 1),
        (0xE68C8476, 1), (0xE68FFC7F, 1), (0xE6BB687A, 1), (0xE6BFFC7F, 1), (0xE6EF6078, 1), (0xE6EFFC7F, 1),
        (0xE6CF787C, 1), (0xE6CFFC7F, 1), (0xE6FF7470, 1), (0xE6FFFC7F, 1), (0xE6EA7C79, 1), (0xE6EFFC7F, 1),
        (0xE6CB1473, 1), (0xE6CFFC7F, 1), (0xE6F2B074, 1), (0xE6FFFC7F, 1), (0xF59BFD2C, 1), (0xF5DFFFFF, 1),
        (0xF752FFA9, 1), (0xF7DFFFEF, 1), (0x7320F004, 1), (0xF320F004, 1), (0x5320F002, 1), (0xF320F002, 1),
        (0x6320F003, 1), (0xF320F003, 1), (0x0320F001, 1), (0xF320F001, 1), (0xF57FF01F, 1), (0xF57FF01F, 1),
        (0xE10AC098, 4), (0xE10FF09F, 4), (0xE14E009B, 4), (0xE14FF09F, 4), (0xE1844F9D, 2), (0xE18FFF9F, 2),
        (0xE19B1F9F, 2), (0xE19FFF9F, 2), (0xE1A6EF9F, 2), (0xE1AFFF9F, 2), (0xE1B24F9F, 2), (0xE1BFFF9F, 2),
        (0xE1CB3F9A, 2), (0xE1CFFF9F, 2), (0xE1D6FF9F, 2), (0xE1DFFF9F, 2), (0xE1E6DF90, 2), (0xE1EFFF9F, 2),
        (0xE1F31F9F, 2), (0xE1FFFF9F, 2), (0x3477D9F4, 1), (0xF4FFFFFF, 1), (0xC6F9A703, 1), (0xF6FFFFEF, 1),
        (0xF437DF01, 1), (0xF4BFFFFF, 1), (0x263466E2, 1), (0xF6BFFFEF, 1), (0x846FD37A, 1), (0xF4EFFFFF, 1),
        (0x56EB24E5, 1), (0xF6EFFFEF, 1), (0x64AC4D2D, 1), (0xF4AFFFFF, 1), (0x562BF6C6, 1), (0xF6AFFFEF, 1),
        (0xE51FCF08, 1), (0xE59FFFFF, 6), (0xE4B1820F, 1), (0xE5BFFFFF, 6), (0xE6BC68ED, 1), (0xE7BFFFEF, 6),
        (0xE5DFA6D6, 1), (0xE5DFFFFF, 6), (0xE5513169, 1), (0xE5FFFFFF, 6), (0xE7DB4646, 2), (0xE7FFFFEF, 6),
        (0xE1CFA6D3, 1), (0xE1CFFFDF, 1), (0xE1C6D7D3, 1), (0xE1EFFFDF, 1), (0xE1A950D7, 1), (0xE1AFF0DF, 1),
        (0xE1FF72B5, 1), (0xE1FFFFBF, 6), (0xE1D2E1BD, 1), (0xE1FFFFBF, 6), (0xE03550B6, 1), (0xE1BFF0BF, 6),
        (0xE1DFFAD0, 6), (0xE1DFFFDF, 6), (0xE1F670D3, 1), (0xE1FFFFDF, 6), (0xE012E0D3, 1), (0xE1BFF0DF, 6),
        (0xE1DF70FC, 1), (0xE1DFFFFF, 6), (0xE0DBF8F6, 6), (0xE1FFFFFF, 6), (0xE01780F7, 1), (0xE1BFF0FF, 6),
        (0xE5AF2C40, 1), (0xE5AFFFFF, 1), (0xE6050E88, 2), (0xE7AFFFEF, 2), (0xE5655E07, 1), (0xE5EFFFFF, 1),
        (0xE7E28C6C, 2), (0xE7EFFFEF, 2), (0xE04C06FE, 1), (0xE1EFFFFF, 1), (0xE02580F6, 1), (0xE1AFF0FF, 1),
        (0xE0C2D7BB, 1), (0xE1EFFFBF, 1), (0xE18B90B9, 1), (0xE1AFF0BF, 1), (0xE8922226, 3), (0xE8BFFFFF, 9),
        (0xE834BB45, 5), (0xE83FFFFF, 9), (0xE91CA053, 4), (0xE93FFFFF, 9), (0xE99B3AB4, 5), (0xE9BFFFFF, 9),
        (0x29565824, 1), (0xF9DFFFFF, 1), (0x28DE97BF, 1), (0xF9FFFFFF, 1), (0xE884D546, 5), (0xE8AFFFFF, 9),
        (0xE8039175, 5), (0xE82FFFFF, 9), (0xE922E341, 4), (0xE92FFFFF, 9), (0xE98CC6ED, 6), (0xE9AFFFFF, 9),
        (0xB948653F, 1), (0xF9CFFFFF, 1), (0xE16F3F13, 1), (0xE16FFF1F, 1), (0x8320F000, 1), (0xF320F000, 1),
        (0xE680FFB1, 1), (0xE68FFFBF, 1), (0xE780F31C, 1), (0xE78FFF1F, 1), (0xE78B6B11, 1), (0xE78FFF1F, 1),
        (0xE6841314, 1), (0xE68FFF9F, 1), (0xE68286D0, 1), (0xE68FFFDF, 1), (0xE6BF6F30, 1), (0xE6BFFF3F, 1),
        (0xE6BF3FBE, 1), (0xE6BFFFBF, 1), (0xE6FFBFB7, 1), (0xE6FFFFBF, 1), (0xE6AA8652, 1), (0xE6BFFFDF, 1),
        (0xE6AD7F31, 1), (0xE6AFFF3F, 1), (0xE6FD99D2, 1), (0xE6FFFFDF, 1), (0xE6E6DF38, 1), (0xE6EFFF3F, 1),
        (0xE0284594, 2), (0xE03FFF9F, 5), (0xE0000291, 2), (0xE01F0F9F, 5), (0xE0E46C96, 3), (0xE0FFFF9F, 6),
        (0xE0D4B596, 6), (0xE0DFFF9F, 6), (0xE0466B9B, 3), (0xE04FFF9F, 3), (0xE0BE4A97, 6), (0xE0BFFF9F, 6),
        (0xE098A992, 6), (0xE09FFF9F, 6), (0xE14B3783, 2), (0xE14FFFEF, 2), (0xE10AA2C6, 1), (0xE10FFFEF, 1),
        (0xE168068B, 1), (0xE16F0FEF, 1), (0xE12AFB88, 1), (0xE12FFFCF, 1), (0xE12D00E3, 1), (0xE12F0FEF, 1),
        (0xE753F63E, 2), (0xE75FFF3F, 2), (0xE752BB19, 2), (0xE75FFF3F, 2), (0xE7502CD5, 2), (0xE75FFFFF, 2),
        (0xE70A1130, 2), (0xE70FFF3F, 2), (0xE746231D, 2), (0xE74FFF3F, 2), (0xE7014855, 2), (0xE70FFF7F, 2),
        (0xE74B0750, 2), (0xE74FFF7F, 2), (0xE70DF914, 2), (0xE70FFF3F, 2), (0xE70DFF5C, 2), (0xE70FFF7F, 2),
        (0xE619DF95, 1), (0xE61FFF9F, 1), (0xE6174F1A, 1), (0xE61FFF1F, 1), (0xE61E2F39, 1), (0xE61FFF3F, 1),
        (0xE61FEF5F, 1), (0xE61FFF5F, 1), (0xE6105FFE, 1), (0xE61FFFFF, 1), (0xE61ECF7E, 1), (0xE61FFF7F, 1),
        (0xE65B1F92, 1), (0xE65FFF9F, 1), (0xE6591F1B, 1), (0xE65FFF1F, 1), (0xE65CFF3C, 1), (0xE65FFF3F, 1),
        (0xE65DCF56, 1), (0xE65FFF5F, 1), (0xE65FEFF0, 1), (0xE65FFFFF, 1), (0xE65C9F7F, 1), (0xE65FFF7F, 1),
        (0xE62C9F98, 1), (0xE62FFF9F, 1), (0xE6220F16, 1), (0xE62FFF1F, 1), (0xE622AF30, 1), (0xE62FFF3F, 1),
        (0xE62A3F53, 1), (0xE62FFF5F, 1), (0xE62E9FFC, 1), (0xE62FFFFF, 1), (0xE62C8F7B, 1), (0xE62FFF7F, 1),
        (0xE660CF95, 1), (0xE66FFF9F, 1), (0xE6654F1C, 1), (0xE66FFF1F, 1), (0xE665BF3D, 1), (0xE66FFF3F, 1),
        (0xE661FF59, 1), (0xE66FFF5F, 1), (0xE662AFF3, 1), (0xE66FFFFF, 1), (0xE66DEF78, 1), (0xE66FFF7F, 1),
        (0xE6361F96, 1), (0xE63FFF9F, 1), (0xE6329F1C, 1), (0xE63FFF1F, 1), (0xE63CEF3C, 1), (0xE63FFF3F, 1),
        (0xE639EF57, 1), (0xE63FFF5F, 1), (0xE6331FF2, 1), (0xE63FFFFF, 1), (0xE632CF74, 1), (0xE63FFF7F, 1),
        (0xE6758F91, 1), (0xE67FFF9F, 1), (0xE67CDF14, 1), (0xE67FFF1F, 1), (0xE67D1F32, 1), (0xE67FFF3F, 1),
        (0xE6715F5D, 1), (0xE67FFF5F, 1), (0xE67EFFF8, 1), (0xE67FFFFF, 1), (0xE67A2F70, 1), (0xE67FFF7F, 1),
        (0xE10D305D, 1), (0xE10FF05F, 1), (0xE127F058, 1), (0xE12FF05F, 1), (0xE14E2055, 1), (0xE14FF05F, 1),
        (0xE16A605F, 1), (0xE16FF05F, 1), (0xF108011C, 1), (0xF10E01DF, 1), (0xF1010200, 1), (0xF1010200, 1),
        (0xE10F3000, 1), (0xE10FF000, 1), (0xE325FFF9, 4), (0xE32FFFFF, 4), (0xE12AF00B, 4), (0xE12FF00F, 4),
        (0xF8110A00, 2), (0xF9BF0A00, 2), (0xF86D051E, 1), (0xF9ED051F, 1),
    ];
    #[rustfmt::skip]
    const THUMB16_VECTORS: [(u32, u32); 144] = [
        (0x00000215, 1), (0x000007FF, 1), (0x00000FAD, 1), (0x00000FFF, 1), (0x000013FD, 1), (0x000017FF, 1),
        (0x0000186C, 1), (0x000019FF, 1), (0x00001A58, 1), (0x00001BFF, 1), (0x00001CBF, 1), (0x00001DFF, 1),
        (0x00001FC3, 1), (0x00001FFF, 1), (0x00002280, 1), (0x000027FF, 1), (0x00002B16, 1), (0x00002FFF, 1),
        (0x00003658, 1), (0x000037FF, 1), (0x00003818, 1), (0x00003FFF, 1), (0x0000403B, 1), (0x0000403F, 1),
        (0x0000406C, 1), (0x0000407F, 1), (0x00004082, 1), (0x000040BF, 1), (0x000040F5, 1), (0x000040FF, 1),
        (0x00004113, 1), (0x0000413F, 1), (0x00004160, 1), (0x0000417F, 1), (0x000041B2, 1), (0x000041BF, 1),
        (0x000041D6, 1), (0x000041FF, 1), (0x00004227, 1), (0x0000423F, 1), (0x0000424C, 1), (0x0000427F, 1),
        (0x000042AF, 1), (0x000042BF, 1), (0x000042CE, 1), (0x000042FF, 1), (0x00004302, 1), (0x0000433F, 1),
        (0x00004350, 2), (0x0000437F, 2), (0x00004395, 1), (0x000043BF, 1), (0x000043C4, 1), (0x000043FF, 1),
        (0x000044D0, 1), (0x000044FF, 1), (0x000045DF, 1), (0x000045FF, 1), (0x0000468A, 1), (0x000046FF, 1),
        (0x00004B54, 1), (0x00004FFF, 1), (0x00005027, 1), (0x000051FF, 1), (0x000053BA, 1), (0x000053FF, 1),
        (0x0000548B, 1), (0x000055FF, 1), (0x000057E5, 1), (0x000057FF, 1), (0x0000591E, 1), (0x000059FF, 1),
        (0x00005AE0, 1), (0x00005BFF, 1), (0x00005D66, 1), (0x00005DFF, 1), (0x00005F03, 1), (0x00005FFF, 1),
        (0x0000621B, 1), (0x000067FF, 1), (0x00006804, 1), (0x00006FFF, 1), (0x000073A6, 1), (0x000077FF, 1),
        (0x000078F3, 1), (0x00007FFF, 1), (0x000080CF, 1), (0x000087FF, 1), (0x00008F3D, 1), (0x00008FFF, 1),
        (0x00009333, 1), (0x000097FF, 1), (0x00009962, 1), (0x00009FFF, 1), (0x0000A3EA, 1), (0x0000A7FF, 1),
        (0x0000A8F0, 1), (0x0000AFFF, 1), (0x0000B025, 1), (0x0000B07F, 1), (0x0000B090, 1), (0x0000B0FF, 1),
        (0x0000BF9A, 1), (0x0000BFFF, 1), (0x0000B20E, 1), (0x0000B23F, 1), (0x0000B24A, 1), (0x0000B27F, 1),
        (0x0000B290, 1), (0x0000B2BF, 1), (0x0000B2FD, 1), (0x0000B2FF, 1), (0x0000B4B5, 3), (0x0000B5FF, 5),
        (0x0000BDAE, 4), (0x0000BDFF, 5), (0x0000B658, 1), (0x0000B658, 1), (0x0000B666, 1), (0x0000B677, 1),
        (0x0000BA12, 1), (0x0000BA3F, 1), (0x0000BA5B, 1), (0x0000BA7F, 1), (0x0000BAE7, 1), (0x0000BAFF, 1),
        (0x0000BEDE, 8), (0x0000BEFF, 8), (0x0000C628, 2), (0x0000C7FF, 5), (0x0000CBDE, 4), (0x0000CFFF, 5),
        (0x00004770, 1), (0x00004778, 4), (0x000047A8, 2), (0x000047F8, 2), (0x0000DE75, 8), (0x0000DEFF, 8),
        (0x0000DF62, 8), (0x0000DFFF, 8), (0x0000D267, 1), (0x0000DFFF, 8), (0x0000E284, 1), (0x0000E7FF, 1),
    ];
    #[rustfmt::skip]
    const THUMB32_VECTORS: [(u32, u32); 4] = [
        (0xF5C5D7A8, 1), (0xF7FFFFFF, 1), (0xF187C718, 1), (0xF7FFEFFF, 1),
    ];
}

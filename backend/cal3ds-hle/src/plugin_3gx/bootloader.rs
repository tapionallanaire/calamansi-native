// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
// Ported from azahar-rf src/core/file_sys/plugin_3gx_bootloader.h. Copyright Citra / Azahar Emulator Project contributors.
//
// Copyright 2022 The Pixellizer Group
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
// associated documentation files (the "Software"), to deal in the Software without restriction,
// including without limitation the rights to use, copy, modify, merge, publish, distribute,
// sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all copies or
// substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
// NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
//! Unit `fs-boot-mods-plugins`: the program that starts a plugin and then the game. Converted by a script.
//!
//! ```text
//! ; Backup registers
//!
//!     stmfd   sp!, {r0-r12}
//!     mrs     r0, cpsr
//!     stmfd   sp!, {r0}
//!
//! ; Check plugin validity and exit if invalid (also set a flag)
//!
//!     adr     r0, g_plgstartendptr
//!     ldr     r1, [r0, #4]
//!     ldr     r0, [r0]
//!     adr     r2, g_plgloadexeargs
//!     mov     lr, pc
//!     adr     pc, g_loadexefunc
//!     adr     r1, g_loadexechecksum
//!     ldr     r1, [r1]
//!     cmp     r0, r1
//!     adr     r0, g_plgldrlaunchstatus
//!     ldr     r0, [r0]
//!     moveq   r1, #1
//!     movne   r1, #0
//!     str     r1, [r0]
//!     svcne   0x3
//!
//! ; Flash top screen light blue
//!
//!     adr     r0, g_plgnoflash
//!     ldrb    r0, [r0]
//!     cmp     r0, #1
//!     beq     skipflash
//!     ldr     r4, =0x90202204
//!     ldr     r5, =0x01FF9933
//!     mov     r6, #64
//!     flashloop:
//!     str     r5, [r4]
//!     ldr     r0, =0xFF4B40
//!     mov     r1, #0
//!     svc     0xA
//!     subs    r6, r6, #1
//!     bne     flashloop
//!     str     r6, [r4]
//!     skipflash:
//!
//! ; Set all memory regions to RWX
//!
//!     ldr     r0, =0xFFFF8001
//!     mov     r1, #1
//!     svc     0xB3
//!
//! ; Restore instructions at entrypoint
//!
//!     adr     r0, g_savedGameInstr
//!     adr     r1, g_gameentrypoint
//!     ldr     r1, [r1]
//!     ldr     r2, [r0]
//!     str     r2, [r1]
//!     ldr     r2, [r0, #4]
//!     str     r2, [r1, #4]
//!     svc     0x94
//!
//! ; Launch the plugin
//!
//!     adr     r0, g_savedGameInstr
//!     push    {r0}
//!     adr     r5, g_plgentrypoint
//!     ldr     r5, [r5]
//!     blx     r5
//!     add     sp, sp, #4
//!
//! ; Restore registers and return to the game
//!
//!     ldmfd   sp!, {r0}
//!     msr     cpsr, r0
//!     ldmfd   sp!, {r0-r12}
//!     adr     lr, g_gameentrypoint
//!     ldr     pc, [lr]
//!
//! .pool
//!
//! g_savedGameInstr:
//!     .word 0xDEAD0000, 0xDEAD0001
//! g_gameentrypoint:
//!     .word 0xDEAD0002
//! g_plgloadexeargs:
//!     .word 0xDEAD0003, 0, 0, 0
//! g_plgstartendptr:
//!     .word 0xDEAD0004, 0xDEAD0005
//! g_loadexechecksum:
//!     .word 0xDEAD0006
//! g_plgldrlaunchstatus:
//!     .word 0xDEAD0007
//! g_plgentrypoint:
//!     .word 0xDEAD0008
//! g_plgnoflash:
//!     .word 0xDEAD0009
//! g_loadexefunc:
//!     .word 0xDEAD000A
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     nop
//!     bx lr
//! ```

/// `0xDEAD0000` to `0xDEAD000A` stand for what [`super::bootloader`] puts in.
#[rustfmt::skip]
pub(super) const BOOTLOADER: [u32; 103] = [
    0xE92D_1FFF, 0xE10F_0000, 0xE92D_0001, 0xE28F_00F0, 0xE590_1004, 0xE590_0000, 0xE28F_20D4, 0xE1A0_E00F,
    0xE28F_F0F4, 0xE28F_10E0, 0xE591_1000, 0xE150_0001, 0xE28F_00D8, 0xE590_0000, 0x03A0_1001, 0x13A0_1000,
    0xE580_1000, 0x1F00_0003, 0xE28F_00C8, 0xE5D0_0000, 0xE350_0001, 0x0A00_0009, 0xE59F_4078, 0xE59F_5078,
    0xE3A0_6040, 0xE584_5000, 0xE59F_0070, 0xE3A0_1000, 0xEF00_000A, 0xE256_6001, 0x1AFF_FFF9, 0xE584_6000,
    0xE59F_005C, 0xE3A0_1001, 0xEF00_00B3, 0xE28F_0054, 0xE28F_1058, 0xE591_1000, 0xE590_2000, 0xE581_2000,
    0xE590_2004, 0xE581_2004, 0xEF00_0094, 0xE28F_0034, 0xE52D_0004, 0xE28F_5058, 0xE595_5000, 0xE12F_FF35,
    0xE28D_D004, 0xE8BD_0001, 0xE129_F000, 0xE8BD_1FFF, 0xE28F_E018, 0xE59E_F000, 0x9020_2204, 0x01FF_9933,
    0x00FF_4B40, 0xFFFF_8001, 0xDEAD_0000, 0xDEAD_0001, 0xDEAD_0002, 0xDEAD_0003, 0x0000_0000, 0x0000_0000,
    0x0000_0000, 0xDEAD_0004, 0xDEAD_0005, 0xDEAD_0006, 0xDEAD_0007, 0xDEAD_0008, 0xDEAD_0009, 0xDEAD_000A,
    0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000,
    0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000,
    0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000,
    0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE320_F000, 0xE12F_FF1E,
];

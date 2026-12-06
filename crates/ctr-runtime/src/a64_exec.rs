//! Native AArch64 AOT image loader (`mmap(PROT_READ | PROT_EXEC)`) and slice executor.
//!
//! Loads the pre-built `recomp.a64` binary and `jump_table.bin` once at session start —
//! zero runtime JIT compilation, zero `mprotect` toggles, and zero I-cache flushes during play.

#![allow(dead_code)]

#[cfg(target_arch = "aarch64")]
use crate::cpu_ctx::CPSR_T;
use crate::cpu_ctx::CpuContext;
use crate::mem::Memory3ds;
use anyhow::{Context, Result, anyhow};
use std::fs;
use std::path::Path;

#[cfg(target_arch = "aarch64")]
type AotEnterFn = unsafe extern "C" fn(*mut CpuContext, *const *mut u8, u32, u32) -> u32;

pub struct AotImage {
    pub text_vaddr: u32,
    pub text_size: u32,
    pub jump_table: Vec<u32>,
    #[cfg(target_arch = "aarch64")]
    code_ptr: *mut u8,
    #[cfg(target_arch = "aarch64")]
    code_len: usize,
    #[cfg(not(target_arch = "aarch64"))]
    _code_len: usize,
    pub aot_insns_executed: u64,
    pub fallback_insns_executed: u64,
}

unsafe impl Send for AotImage {}

impl AotImage {
    /// Load `recomp.a64` and `jump_table.bin` from a built title package directory.
    pub fn load_from_dir(build_dir: &Path, text_vaddr: u32, text_size: u32) -> Result<Self> {
        let code_bytes = fs::read(build_dir.join("recomp.a64"))
            .with_context(|| format!("read recomp.a64 in {}", build_dir.display()))?;
        let jt_bytes = fs::read(build_dir.join("jump_table.bin"))
            .with_context(|| format!("read jump_table.bin in {}", build_dir.display()))?;
        if jt_bytes.len() % 4 != 0 {
            return Err(anyhow!("corrupt jump_table.bin length {}", jt_bytes.len()));
        }
        let mut jump_table = Vec::with_capacity(jt_bytes.len() / 4);
        for chunk in jt_bytes.chunks_exact(4) {
            jump_table.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
        Self::from_bytes(&code_bytes, jump_table, text_vaddr, text_size)
    }

    /// Map compiled AArch64 bytes into executable memory (`PROT_READ | PROT_EXEC`).
    pub fn from_bytes(
        code_bytes: &[u8],
        jump_table: Vec<u32>,
        text_vaddr: u32,
        text_size: u32,
    ) -> Result<Self> {
        if code_bytes.is_empty() {
            return Err(anyhow!("empty recomp.a64 image"));
        }

        #[cfg(target_arch = "aarch64")]
        {
            let page_sz = 4096usize;
            let map_len = (code_bytes.len() + page_sz - 1) & !(page_sz - 1);
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    map_len,
                    PROT_READ | PROT_WRITE,
                    MAP_PRIVATE | MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if ptr as isize == -1 || ptr.is_null() {
                return Err(anyhow!("mmap({map_len}) for recomp.a64 failed"));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(code_bytes.as_ptr(), ptr as *mut u8, code_bytes.len());
                if mprotect(ptr, map_len, PROT_READ | PROT_EXEC) != 0 {
                    munmap(ptr, map_len);
                    return Err(anyhow!("mprotect(PROT_READ|PROT_EXEC) for recomp.a64 failed"));
                }
            }
            flush_icache_a64(ptr as *const u8, code_bytes.len());
            Ok(Self {
                text_vaddr,
                text_size,
                jump_table,
                code_ptr: ptr as *mut u8,
                code_len: map_len,
                aot_insns_executed: 0,
                fallback_insns_executed: 0,
            })
        }

        #[cfg(not(target_arch = "aarch64"))]
        {
            Ok(Self {
                text_vaddr,
                text_size,
                jump_table,
                _code_len: code_bytes.len(),
                aot_insns_executed: 0,
                fallback_insns_executed: 0,
            })
        }
    }

    /// Execute up to `max_steps` guest instructions natively inside `recomp.a64`.
    /// Returns `0` if `pc` is outside `.text`, Thumb-mode, or an unlifted rare instruction (`SVC`, etc.).
    #[inline]
    pub fn run_slice(&mut self, cpu: &mut CpuContext, mem: &mut Memory3ds, max_steps: u32) -> u32 {
        #[cfg(target_arch = "aarch64")]
        {
            if max_steps == 0 || (cpu.cpsr & CPSR_T) != 0 || cpu.halted || self.code_ptr.is_null() {
                return 0;
            }
            let pc = cpu.r[15];
            if (pc & 3) != 0 || pc < self.text_vaddr {
                return 0;
            }
            let rel = pc - self.text_vaddr;
            if rel >= self.text_size {
                return 0;
            }
            let idx = (rel >> 2) as usize;
            if idx >= self.jump_table.len() || self.jump_table[idx] == 0 {
                return 0;
            }
            cpu.aot_text_base = self.text_vaddr;
            cpu.aot_text_size = self.text_size;
            cpu.aot_code_ptr = self.code_ptr as *const u8;
            cpu.jump_table_ptr = self.jump_table.as_ptr();

            let enter: AotEnterFn = unsafe { std::mem::transmute(self.code_ptr) };
            let ran = unsafe { enter(cpu as *mut CpuContext, mem.page_table.as_ptr(), max_steps, pc) };
            if ran > 0 {
                cpu.instructions = cpu.instructions.wrapping_add(u64::from(ran));
                cpu.cycles = cpu.cycles.wrapping_add(u64::from(ran));
                self.aot_insns_executed = self.aot_insns_executed.wrapping_add(u64::from(ran));
            }
            ran
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = (cpu, mem, max_steps);
            0
        }
    }

    pub fn aot_ratio_pct(&self) -> f64 {
        let total = self.aot_insns_executed + self.fallback_insns_executed;
        if total == 0 {
            0.0
        } else {
            (self.aot_insns_executed as f64) * 100.0 / (total as f64)
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for AotImage {
    fn drop(&mut self) {
        if !self.code_ptr.is_null() && self.code_len > 0 {
            unsafe {
                munmap(self.code_ptr as *mut std::ffi::c_void, self.code_len);
            }
            self.code_ptr = std::ptr::null_mut();
        }
    }
}

#[cfg(target_arch = "aarch64")]
const PROT_READ: i32 = 1;
#[cfg(target_arch = "aarch64")]
const PROT_WRITE: i32 = 2;
#[cfg(target_arch = "aarch64")]
const PROT_EXEC: i32 = 4;
#[cfg(target_arch = "aarch64")]
const MAP_PRIVATE: i32 = 0x02;
#[cfg(target_arch = "aarch64")]
const MAP_ANONYMOUS: i32 = 0x20;

#[cfg(target_arch = "aarch64")]
unsafe extern "C" {
    fn mmap(
        addr: *mut std::ffi::c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: isize,
    ) -> *mut std::ffi::c_void;
    fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut std::ffi::c_void, length: usize) -> i32;
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn flush_icache_a64(ptr: *const u8, len: usize) {
    let start = (ptr as usize) & !31;
    let end = (ptr as usize).saturating_add(len).saturating_add(31) & !31;
    let mut addr = start;
    while addr < end {
        unsafe {
            std::arch::asm!("dc cvau, {0}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr += 32;
    }
    unsafe {
        std::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
    addr = start;
    while addr < end {
        unsafe {
            std::arch::asm!("ic ivau, {0}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr += 32;
    }
    unsafe {
        std::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_arch = "aarch64")]
    use super::*;
    use crate::mem::CODE_BASE;
    use ctr_recomp::arm_lift::compile_text_aot;

    #[test]
    fn aot_executes_arm32_and_vfpv2_bit_exact() {
        // ARM32 + VFPv2 test program:
        //   0x100000: BL 0x100014              (0xEB000003)
        //   0x100004: VMOV s0, r0              (0xEE000A10)
        //   0x100008: VCVT.F32.S32 s0, s0      (0xEEB80AC0)
        //   0x10000C: VADD.F32 s2, s0, s0      (0xEE301A00)
        //   0x100010: SVC #0                   (0xEF000000) -> exits AOT cleanly
        //   0x100014: ADD r0, r0, r1           (0xE0800001)
        //   0x100018: SUBS r1, r1, #1          (0xE2511001)
        //   0x10001C: BNE 0x100014             (0x1AFFFFFC)
        //   0x100020: BX lr                    (0xE12FFF1E)
        let insns: [u32; 9] = [
            0xEB00_0003,
            0xEE00_0A10,
            0xEEB8_0AC0,
            0xEE30_1A00,
            0xEF00_0000,
            0xE080_0001,
            0xE251_1001,
            0x1AFF_FFFC,
            0xE12F_FF1E,
        ];
        let mut text = Vec::new();
        for w in insns {
            text.extend_from_slice(&w.to_le_bytes());
        }
        let art = compile_text_aot(&text, CODE_BASE);
        assert_eq!(art.stats.lifted_arm_insns, 8);
        assert_eq!(art.stats.lifted_vfp_insns, 3);
        assert_eq!(art.stats.fallback_insns, 1);

        #[cfg(target_arch = "aarch64")]
        {
            let mut mem = Memory3ds::new();
            mem.code = vec![0u8; 0x2000];
            mem.code[..text.len()].copy_from_slice(&text);
            mem.rebuild_page_table();

            let mut img = AotImage::from_bytes(&art.code_a64, art.jump_table, CODE_BASE, text.len() as u32)
                .expect("mmap recomp.a64");
            let mut cpu_aot = CpuContext::new(CODE_BASE);
            cpu_aot.r[0] = 0;
            cpu_aot.r[1] = 100;
            let mut cpu_ref = cpu_aot.clone();

            let ran = img.run_slice(&mut cpu_aot, &mut mem, 1000);
            assert!(ran > 300, "expected entire BL + 100-iter loop + BX lr + VFPv2 in 1 AOT slice, got {ran}");
            assert_eq!(cpu_aot.r[15], CODE_BASE + 0x10);

            while cpu_ref.r[15] != CODE_BASE + 0x10 {
                cpu_ref.step(&mut mem);
            }
            assert_eq!(cpu_aot.r[0], 5050);
            assert_eq!(f32::from_bits(cpu_aot.vfp_s[2]), 10100.0);
            assert_eq!(cpu_aot.r, cpu_ref.r);
            assert_eq!(cpu_aot.cpsr, cpu_ref.cpsr);
            assert_eq!(cpu_aot.vfp_s, cpu_ref.vfp_s);
        }
    }
}

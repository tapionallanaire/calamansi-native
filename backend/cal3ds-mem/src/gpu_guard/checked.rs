// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from the AZAHAR_CHECKED part of azahar-rf src/core/memory/gpu_guard.cpp.
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: finds writes to armed pages that nobody announced.
//!
//! Whoever writes guest memory has to say so first. A place that forgets it shows as a wrong picture now and
//! then, long after. So a page gets a checksum when it is armed, and is compared before the next announced
//! write and, a few at a time, at hand-overs.

use super::page_cells::{GPU_CELL_PAGES, cell_page_address, page_parts};
use super::{ARMED, EmulationSide, GPU_WRITES, GpuGuard, PageHost, hash_page, zeroed};
use cal3ds_api::PAddr;
use std::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Acquire, Relaxed, Release},
};

const SWEEP_PER_HANDOVER: usize = 16;

/// Of the pages armed now.
pub(super) struct ArmedChecksums {
    /// By page; `None` if it is not compared.
    hash: Box<[Option<u64>]>,
    /// The pages to go through at hand-overs. Some may be over.
    pages: Vec<u32>,
    cursor: usize,
}

impl Default for ArmedChecksums {
    fn default() -> Self {
        Self { hash: zeroed(GPU_CELL_PAGES), pages: Vec::new(), cursor: 0 }
    }
}

impl ArmedChecksums {
    pub fn forget(&mut self, page: usize) {
        self.hash[page] = None;
    }
    pub fn clear(&mut self) {
        self.hash.fill(None);
        self.pages.clear();
        self.cursor = 0;
    }
}

pub(super) struct Checks {
    /// By page: the GPU wrote there, so its content changes without a word of the game.
    gpu_touched: Box<[AtomicBool]>,
    pub broken: AtomicU32,
}

impl Checks {
    pub fn new() -> Self {
        Self { gpu_touched: zeroed(GPU_CELL_PAGES), broken: AtomicU32::new(0) }
    }
    pub fn note_gpu_written(&self, addr: PAddr, len: u32) {
        page_parts(addr, len).for_each(|part| self.gpu_touched[part.page].store(true, Release));
    }
    pub fn reset(&self) {
        self.gpu_touched.iter().for_each(|touched| touched.store(false, Relaxed));
    }
}

impl GpuGuard {
    fn is_gpus(&self, emu: &EmulationSide, page: usize) -> bool {
        emu.is(page, GPU_WRITES) || self.checks.gpu_touched[page].load(Acquire)
    }

    /// The page was armed, or (not `arms`) shut.
    pub(super) fn check_from_now_on(&self, emu: &mut EmulationSide, host: &dyn PageHost, page: usize, arms: bool) {
        if !arms || self.is_gpus(emu, page) {
            emu.checked.forget(page);
        } else if let Some(hash) = hash_page(host, page)
            && emu.checked.hash[page].replace(hash).is_none()
        {
            emu.checked.pages.push(page as u32);
        }
    }

    pub(super) fn check_before_access(&self, emu: &mut EmulationSide, host: &dyn PageHost, page: usize, write: bool) {
        if write {
            self.verify(emu, host, page, "before an announced write");
        }
        emu.checked.forget(page);
    }

    fn verify(&self, emu: &mut EmulationSide, host: &dyn PageHost, page: usize, when: &str) {
        let Some(armed) = emu.checked.hash[page] else {
            return;
        };
        let now = if self.is_gpus(emu, page) { None } else { hash_page(host, page) };
        if now == Some(armed) {
            return;
        }
        emu.checked.forget(page);
        if now.is_some() {
            // Each time would fill the log: the 1st, 2nd, 4th, 8th.
            let times = self.checks.broken.fetch_add(1, Relaxed) + 1;
            if times.is_power_of_two() {
                log::error!(
                    "an armed page {:08X} changed without an announcement ({when}, read as {:?}, cells {:016X}), {times} times now",
                    cell_page_address(page).0,
                    self.read_as(page),
                    self.read_cells[page].load(Relaxed),
                );
            }
        }
    }

    pub(super) fn sweep_checked(&self, emu: &mut EmulationSide, host: &dyn PageHost) {
        let mut compared = 0;
        while compared < SWEEP_PER_HANDOVER && !emu.checked.pages.is_empty() {
            if emu.checked.cursor >= emu.checked.pages.len() {
                emu.checked.cursor = 0;
            }
            let cursor = emu.checked.cursor;
            let page = emu.checked.pages[cursor] as usize;
            if emu.checked.hash[page].is_none() || !emu.is(page, ARMED) {
                emu.checked.pages.swap_remove(cursor);
                continue;
            }
            self.verify(emu, host, page, "between hand-overs");
            emu.checked.cursor += 1;
            compared += 1;
        }
    }
}

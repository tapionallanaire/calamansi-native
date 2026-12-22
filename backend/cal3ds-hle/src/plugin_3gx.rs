// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/plugin_3gx.cpp. Copyright Citra / Azahar Emulator Project contributors, and
// 2022 The Pixellizer Group. The notice of the latter is in `plugin_3gx/bootloader.rs` and goes for this file too.
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! Loads a 3GX plugin into a process that is about to run, for `plgldr`. A block of memory holds, one after the other, the
//! plugin, a page with a program that starts it, and its heap. That program gets control from a jump in place of the
//! first two instructions of the game. It checks the plugin, puts the instructions back, calls the plugin and then
//! starts the game.

mod bootloader;

use cal3ds_api::regions::{FCRAM_PADDR, PAGE_SIZE};
use cal3ds_api::{ObjId, VAddr};
use cal3ds_common::files;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{CodeSet, MemoryMode, Process, RegionId, VmaState, perm};
use std::path::Path;

use crate::plgldr::{MemoryStrategy, PluginContext};
use bootloader::BOOTLOADER;

pub const EXE_ADDRESS: u32 = 0x0700_0000;
pub const HEAP_ADDRESS: u32 = 0x0600_0000;
const BOOTLOADER_ADDRESS: u32 = EXE_ADDRESS - PAGE_SIZE;
/// A word that the bootloader sets to 1 if the plugin is as its checksum says. `plgldr` reads it.
pub const LAUNCH_STATUS_ADDRESS: u32 = EXE_ADDRESS - 0xC;

const MAGIC: &[u8] = b"3GX$0002";
/// In the file.
const HEADER_WORDS: usize = 0x94 / 4;
/// In memory, before the code.
const PLUGIN_HEADER_SIZE: u32 = 0x100;
const NOP: u32 = 0xE320_F000;
/// Most instructions of the checksum function. As many as the bootloader has room for.
const MAX_FUNCTION: usize = 32;
/// The most that is read as one section. Three of them stay far below what 32 bits hold.
const MAX_SECTION: u32 = 0x500_0000;

/// What the file has.
struct Plugin {
    version: u32,
    private_memory: bool,
    block_size: u32,
    /// Code, read-only data and data. They follow each other in memory.
    sections: Vec<u8>,
    bss_size: u32,
    checksum: u32,
    /// Empty if the plugin has none of its own.
    function: Vec<u32>,
    function_args: [u32; 4],
}

/// Maps the plugin and its bootloader, and has the process start with the bootloader.
///
/// Nothing is changed if it fails. The C++ ends the program if the addresses are taken, and does not notice a plugin that
/// is larger than its block. `memory_block` in the context is an offset in FCRAM; the region it came from is the one it
/// lies in.
pub fn load(m: &mut Machine, context: &mut PluginContext, process: ObjId) -> LoadResult<()> {
    let refuse = |why: &str| {
        log::error!("Failed to load 3GX plugin. {why}: {}", context.path);
        LoadError::Error
    };
    let Some(target) = m.kernel.get::<Process>(process) else { return Err(refuse("No process")) };
    let (process_id, space) = (target.id, target.vm.space.clone());
    let Some(code) = m.kernel.get::<CodeSet>(target.code_set.id()) else { return Err(refuse("No program")) };
    let (program_id, entry) = (code.program_id, code.segments[0].addr);

    let file = files::read(Path::new(&context.path)).map_err(|_| refuse("Not found"))?;
    // "B #0x20" and "MOV R4, LR", as the original loader checks it.
    let is_homebrew =
        [entry, entry.offset(32)].map(|at| space.try_read(at)) == [Some(0xEA00_0006_u32), Some(0xE1A0_400E)];
    let plugin = Plugin::parse(&file, program_id as u32, is_homebrew).map_err(refuse)?;

    let (function, args) = match &context.exe_load_function {
        Some(function) if !function.is_empty() => (function, context.exe_load_args),
        _ => (&plugin.function, plugin.function_args),
    };
    if function.is_empty() {
        return Err(refuse("Missing checksum function"));
    }
    let user = context.user.as_ref();
    let section_size = plugin.sections.len() as u32;
    let game_start: [u32; 2] = space.read(entry);
    let no_flash = user.is_some_and(|user| user.no_flash);
    let bootloader = bootloader(game_start, entry, function, args, section_size, plugin.checksum, no_flash)
        .ok_or_else(|| refuse("The checksum function is too long"))?;

    let exe_size = u64::from(PLUGIN_HEADER_SIZE) + u64::from(section_size) + u64::from(plugin.bss_size);
    let exe_size = (exe_size + u64::from(PAGE_SIZE)) & !u64::from(PAGE_SIZE - 1);
    let heap_offset = exe_size + u64::from(PAGE_SIZE);
    if heap_offset >= u64::from(plugin.block_size) {
        return Err(refuse("Plugin is too big for its memory region"));
    }
    let (exe_size, heap_offset) = (exe_size as u32, heap_offset as u32);
    let heap_size = plugin.block_size - heap_offset;

    let from_application =
        m.kernel.memory.mode == MemoryMode::NewProd || user.is_some_and(|user| user.strategy == MemoryStrategy::Mode3);
    let region_id = if from_application { RegionId::Application } else { RegionId::System };
    let region = m.kernel.region_mut(region_id);
    let block = if from_application {
        region.allocate_linear_top(plugin.block_size)
    } else {
        region.allocate_linear_any(plugin.block_size)
    };
    let region_size = region.size;
    let Some(block) = block else {
        refuse("Not enough memory");
        return Err(LoadError::MemoryAllocationFailed);
    };

    let state = if plugin.private_memory { VmaState::Private } else { VmaState::Shared };
    let parts = [
        (VAddr(EXE_ADDRESS), block, exe_size, state),
        (VAddr(BOOTLOADER_ADDRESS), block.offset(exe_size), PAGE_SIZE, VmaState::Private),
        (VAddr(HEAP_ADDRESS), block.offset(heap_offset), heap_size, state),
    ];
    let Some(target) = m.kernel.get_mut::<Process>(process) else { return Err(refuse("No process")) };
    let mapped = parts.iter().take_while(|&&(at, from, size, state)| {
        let result = target.vm.map(at, from, size, perm::ALL, state);
        result.inspect_err(|code| log::error!("{size:#X} bytes cannot be mapped at {at:?}: {code:?}")).is_ok()
    });
    let mapped = mapped.count();
    if mapped != parts.len() {
        for &(at, _, size, _) in &parts[..mapped] {
            // It was mapped just now.
            let _ = target.vm.unmap(at, size);
        }
        m.kernel.region_mut(region_id).free(block, plugin.block_size);
        return Err(refuse("Its memory cannot be mapped"));
    }
    // If the size that is reported is that of the region, the title must not count on the plugin's part.
    if from_application && m.kernel.reported_app_memory() == region_size {
        m.kernel.set_reported_app_memory(region_size - plugin.block_size);
    }

    m.mem.write_phys(block, &vec![0; plugin.block_size as usize]);
    context.event = EXE_ADDRESS - 0x4;
    context.reply = EXE_ADDRESS - 0x8;
    let mut header = [0; PLUGIN_HEADER_SIZE as usize / 4];
    header[1..8].copy_from_slice(&[
        plugin.version,
        HEAP_ADDRESS,
        heap_size,
        exe_size,
        context.is_default_path.into(),
        context.event,
        context.reply,
    ]);
    if let Some(user) = user {
        header[32..].copy_from_slice(&user.config);
    }
    space.write(VAddr(EXE_ADDRESS), header);
    space.write_block(VAddr(EXE_ADDRESS + PLUGIN_HEADER_SIZE), &plugin.sections);
    space.write_block(VAddr(BOOTLOADER_ADDRESS), bytemuck::cast_slice(&bootloader));
    // ldr pc, [pc, #-4]
    space.write(entry, [0xE51F_F004, BOOTLOADER_ADDRESS]);

    m.mem.set_plugin_framebuffer(Some(block.offset(heap_offset)));
    context.loaded = true;
    context.process_id = process_id;
    context.user = None;
    context.memory_block = (block.0 - FCRAM_PADDR, plugin.block_size);
    Ok(())
}

impl Plugin {
    /// The error says why the plugin is refused. `title` is the lower half of the title's id.
    fn parse(file: &[u8], title: u32, is_homebrew: bool) -> Result<Self, &'static str> {
        const CORRUPTED: &str = "File corrupted";
        let words = |at: u32, count: usize| {
            let bytes = section(file, at, u32::try_from(count).ok()?.checked_mul(4)?)?;
            Some(bytes.as_chunks().0.iter().map(|word| u32::from_le_bytes(*word)).collect::<Vec<_>>())
        };
        let header = words(0, HEADER_WORDS).ok_or(CORRUPTED)?;
        if !file.starts_with(MAGIC) {
            return Err("Outdated or invalid 3GX plugin");
        }
        let flags = header[12];
        // 0 is the console only, 1 Citra only, 2 both.
        if flags >> 4 & 3 == 0 {
            return Err("Not compatible with this emulator");
        }
        let allows_homebrew = flags >> 9 & 1 != 0;
        if is_homebrew && !allows_homebrew {
            return Err("Not compatible with homebrew apps");
        }
        let (author, name) = (text(file, header[5], header[4]), text(file, header[7], header[6]));
        log::info!("Trying to load plugin - Title: {name} - Author: {author}");

        let titles = words(header[33], header[32] as usize).ok_or(CORRUPTED)?;
        if !titles.is_empty() && !titles.contains(&title) {
            return Err("Not compatible with loaded process");
        }
        let mut function = Vec::new();
        if flags & 1 != 0 && header[29] != 0 {
            // A NOP ends it. The end of the file does too; the C++ repeats the last instruction from there.
            let code = (0..MAX_FUNCTION as u32).map_while(|i| words(header[29].checked_add(4 * i)?, 1));
            function = code.flatten().take_while(|word| *word != NOP).collect();
        }
        let mut sections = Vec::new();
        for i in 0..3 {
            sections.extend_from_slice(section(file, header[22 + i], header[25 + i]).ok_or(CORRUPTED)?);
        }
        Ok(Self {
            version: header[2],
            private_memory: flags >> 8 & 1 != 0,
            // The last one is reserved.
            block_size: [5, 2, 10, 5][(flags >> 2 & 3) as usize] << 20,
            sections,
            bss_size: header[28],
            checksum: header[13],
            function,
            function_args: [header[14], header[15], header[16], header[17]],
        })
    }
}

/// An empty one may be anywhere.
fn section(file: &[u8], offset: u32, size: u32) -> Option<&[u8]> {
    match size {
        0 => Some(&[]),
        1..=MAX_SECTION => file.get(offset as usize..)?.get(..size as usize),
        _ => None,
    }
}
/// Without what comes after a NUL. The last byte is meant to be one.
fn text(file: &[u8], offset: u32, size: u32) -> String {
    if offset == 0 || size > 0x400 {
        return String::new();
    }
    let bytes = section(file, offset, size).and_then(|bytes| Some(bytes.split_last()?.1)).unwrap_or_default();
    String::from_utf8_lossy(bytes.split(|byte| *byte == 0).next().unwrap_or_default()).into_owned()
}

/// The program with everything put in. `None` if the function is too long.
fn bootloader(
    game_start: [u32; 2],
    entry: VAddr,
    function: &[u32],
    function_args: [u32; 4],
    section_size: u32,
    checksum: u32,
    no_flash: bool,
) -> Option<[u32; BOOTLOADER.len()]> {
    let code = EXE_ADDRESS + PLUGIN_HEADER_SIZE;
    let values: [&[u32]; 11] = [
        &game_start[..1],
        &game_start[1..],
        &[entry.0],
        &function_args,
        &[code],
        &[code + section_size],
        &[checksum],
        &[LAUNCH_STATUS_ADDRESS],
        &[code],
        &[no_flash.into()],
        function,
    ];
    let mut words = BOOTLOADER;
    for (at, marker) in BOOTLOADER.into_iter().enumerate() {
        if let Some(value) = values.get(marker.wrapping_sub(0xDEAD_0000) as usize) {
            words.get_mut(at..at + value.len())?.copy_from_slice(value);
        }
    }
    Some(words)
}

#[cfg(test)]
mod tests;

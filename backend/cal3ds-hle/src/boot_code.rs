// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/loader/boot_code.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-boot-mods-plugins`: Bundled game mods, boot-code restore after state load, 3GX plugin loader.
//!
//! A state holds the code of the title as it was patched then. After a load this puts the patches of now into it.
//!
//! Without that, a mod did nothing in a session that began with a state, or ran without the memory it needs. So the
//! loader keeps the code as it made it at boot, next to that of the cartridge. After a load the process gets
//!
//! - of code and read-only data, the places that a patch writes as this boot made them, and those that only the patch of
//!   the state's boot wrote as they were before it;
//! - the memory that a mod needs beyond the .bss of the title;
//! - of the data, what the patches set, where the game has not changed it since;
//! - the values of [`crate::bundled_mods::ValueChange`].
//!
//! Only for a state of the same version of the title: its code may differ from the cartridge's by what patches write and
//! by no more. All else stays as the state has it. A game writes its own code as it runs (one that links modules into
//! itself has hundreds of its branches set to where they landed), and that is part of its state like its other memory.

use crate::bundled_mods::{BundledMods, Place};
use cal3ds_api::{KRef, ObjId, VAddr};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{CodeSet, Process, VmaState, perm};
use cal3ds_mem::AddressSpace;

/// Where a segment is in the code file and in the address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub offset: usize,
    pub address: u32,
    pub size: u32,
}

/// What the loader kept from the start of the title. An extension of the machine.
pub struct BootCode {
    pub program_id: u64,
    /// Text, read-only data, data. The last with the .bss, as mapped.
    pub segments: [Segment; 3],
    /// The code as mapped, with patches and .bss.
    pub patched: Vec<u8>,
    /// The same without the patches.
    pub original: Vec<u8>,
    /// Size of the data segment with only the .bss of the title itself.
    pub own_data_size: u32,
    /// What patched it, for the user and the log. Empty: nothing.
    pub patch: String,
    /// Offset and length of what the patches wrote. Empty if that is not known: then it is found by comparing.
    pub written: Vec<(u32, u32)>,
}

/// The most that the code of a state may differ from the cartridge's and still be the same version with other patches.
/// The patches that come with the app write a few kilobytes; an update changes most of the code.
const MAX_PATCHED_BYTES: usize = 256 * 1024;
/// The most zeroes of the cartridge between two places a patch changed that count as the patch's too, where the
/// stretches it wrote are not known.
const MAX_PATCH_GAP: usize = 1024;
/// Of how many places that the game wrote in its own code the log has the address.
const MAX_PLACES_TOLD: usize = 8;

const OTHER_VERSION: &str = "it was saved with another version of the game";

/// Offset and length of each record of an IPS patch.
pub fn ips_stretches(ips: &[u8]) -> Vec<(u32, u32)> {
    cal3ds_fs::patch::ips_ranges(ips)
}

/// After a state was loaded: replaces the code, and changes the values that a mod had written at runtime.
///
/// Before a core runs again. What changed is in `Kernel::code_changes`.
pub fn restore(m: &mut Machine) {
    m.with_ext(|kept: &mut BootCode, m| {
        let Err(why) = kept.put_back(m) else { return };
        log::warn!("Save state: the game's code left as the state has it: {why}");
        if !kept.patch.is_empty()
            && let Some(mods) = m.ext.get_mut::<BundledMods>()
        {
            mods.add_notice(format!(
                "{} is not in use after loading this save state: {why}. Start the game anew to use it.",
                kept.patch
            ));
        }
    });
}

/// Images end before the .bss does.
fn byte(image: &[u8], at: usize) -> u8 {
    image.get(at).copied().unwrap_or(0)
}

impl BootCode {
    /// The error says why the state is left as it is.
    fn put_back(&self, m: &mut Machine) -> Result<(), &'static str> {
        let Some((process, code_id)) = self.find_process(m) else { return Ok(()) };
        let Some(state) = m.kernel.get::<CodeSet>(code_id).cloned() else { return Ok(()) };
        if !self.is_same_version(&state) {
            return Err(OTHER_VERSION);
        }
        let [_, _, data] = self.segments;

        // The memory where a mod keeps its own state, behind the .bss, if the state has less.
        let state_data_size = state.segments[2].size;
        let mapped = data.size.saturating_sub(state_data_size);
        if mapped != 0 {
            let at = VAddr(data.address).offset(state_data_size);
            let permissions = perm::READ | perm::WRITE;
            m.kernel
                .heap_allocate(process, at, mapped, permissions, VmaState::Private, true)
                .map_err(|_| "the memory it needs is not free in it")?;
        }
        let Some(space) = m.kernel.get::<Process>(process).map(|process| process.vm.space.clone()) else {
            return Ok(());
        };

        let (mut rewritten, own_note) = self.rewrite_code(&space, &state);
        let places = rewritten.len();
        let code_bytes: u32 = rewritten.iter().map(|(_, len)| len).sum();
        let data_bytes = self.rewrite_data(&space, &state, data.size.min(state_data_size));

        // Where the code changed, or its memory is new, the mod's memory starts as this boot made it: what another mod
        // or version left there would be read the wrong way. That is not empty. A patch puts code there if the title has
        // no room for it, and calls into it ran through zeroes to the end (Fire Emblem: Awakening, with a mod chosen
        // after the state was saved).
        if (code_bytes != 0 || mapped != 0) && data.size > self.own_data_size {
            let from = data.offset + self.own_data_size as usize;
            let len = data.size - self.own_data_size;
            let mut own = self.patched.get(from..).unwrap_or_default().to_vec();
            own.resize(len as usize, 0);
            let at = VAddr(data.address).offset(self.own_data_size);
            space.write_block(at, &own);
            rewritten.push((at, len));
        }
        let values = change_values(m, &space, &state.memory);

        // For states saved from here on.
        if let Some(code) = m.kernel.get_mut::<CodeSet>(code_id) {
            code.memory.clone_from(&self.patched);
            code.memory.resize(self.patched.len().max(state.memory.len()), 0);
            code.segments[2].size = state_data_size.max(data.size);
        }
        m.kernel.code_changes.extend(rewritten);

        let patch = if self.patch.is_empty() { "no patch" } else { &self.patch };
        if code_bytes == 0 && data_bytes == 0 && mapped == 0 && values == 0 {
            log::info!("Save state: the game's code is this boot's ({patch}){own_note}");
        } else {
            log::info!(
                "Save state: the game's code made as this boot made it ({patch}): {code_bytes} bytes of code in \
                 {places} places rewritten, {data_bytes} bytes of data, {mapped} bytes of memory mapped for the \
                 mod{own_note}"
            );
        }
        Ok(())
    }

    /// The process of the title, and its image.
    fn find_process(&self, m: &Machine) -> Option<(ObjId, ObjId)> {
        m.kernel.memory.processes.iter().map(KRef::id).find_map(|process| {
            let code = m.kernel.get::<Process>(process)?.code_set.id();
            let program_id = m.kernel.get::<CodeSet>(code)?.program_id;
            (self.program_id != 0 && program_id == self.program_id).then_some((process, code))
        })
    }

    /// Whether the code is laid out as that of this boot, and the same but for what patches write.
    fn is_same_version(&self, state: &CodeSet) -> bool {
        let place = |i: usize| (state.segments[i].offset, state.segments[i].addr.0);
        let same_place = (0..3).all(|i| place(i) == (self.segments[i].offset, self.segments[i].address));
        let same_size = (0..2).all(|i| state.segments[i].size == self.segments[i].size);
        same_place && same_size && {
            // Each image as far as it reaches.
            let differing = |segment: &Segment| {
                let range = segment.offset..segment.offset + segment.size as usize;
                range.filter(|&at| state.memory.get(at) != self.original.get(at)).count()
            };
            self.segments[..2].iter().map(differing).sum::<usize>() <= MAX_PATCHED_BYTES
        }
    }

    /// For each byte up to the end of the read-only data, whether it belongs to the patches of this boot.
    fn patched_places(&self) -> Vec<bool> {
        let end = self.segments[..2].iter().map(|segment| segment.offset + segment.size as usize).max();
        let end = end.unwrap_or(0).min(self.patched.len());
        let mut ours = vec![false; end];
        for &(at, len) in &self.written {
            let (at, to) = (at as usize, (at as usize + len as usize).min(end));
            if at < to {
                ours[at..to].fill(true);
            }
        }
        if self.written.is_empty() {
            // The words that differ from the cartridge's, and zeroes of the cartridge between two of them: a patch's own
            // code amid the emptiness it was put in.
            let mut last = None;
            for at in 0..end {
                if self.patched[at] == byte(&self.original, at) {
                    continue;
                }
                let word = at & !3;
                if let Some(last) = last
                    && word > last
                    && word - last <= MAX_PATCH_GAP
                    && (last..word).all(|at| byte(&self.original, at) == 0)
                {
                    ours[last..word].fill(true);
                }
                let to = (word + 4).min(end);
                ours[word..to].fill(true);
                last = Some(to);
            }
        }
        ours
    }

    /// Text and read-only data. Returns what it wrote, and a note for the log on what it left alone.
    ///
    /// All of what this boot's patches write is made as they made it: a patch keeps code of its own in the empty end of a
    /// segment, and among it values that it changes as it runs. With only some of the bytes set, the code of one version
    /// is mixed with what another left there. Outside of that, what the patch of the state's boot wrote is taken out if
    /// the game left it so. With all of this boot's code put over the state's, Pokemon Omega Ruby and Ultra Moon stopped
    /// with a panic right after any load.
    fn rewrite_code(&self, space: &AddressSpace, state: &CodeSet) -> (Vec<(VAddr, u32)>, String) {
        let ours = self.patched_places();
        let mut rewritten = Vec::new();
        let (mut own_bytes, mut own_places, mut own_where) = (0, 0, String::new());
        for segment in &self.segments[..2] {
            let mut current = vec![0; segment.size as usize];
            space.read_block(VAddr(segment.address), &mut current);
            let is_ours = |i: usize| ours.get(segment.offset + i) == Some(&true);
            let want = |i: usize| byte(&self.patched, segment.offset + i);
            let started = |i: usize| byte(&state.memory, segment.offset + i);
            let to_write = |i: &usize| {
                let (i, now) = (*i, current[*i]);
                if is_ours(i) { now != want(i) } else { want(i) != started(i) && now == started(i) }
            };
            let mut in_own_place = false;
            let mut i = 0;
            while i < current.len() {
                let at = VAddr(segment.address).offset(i as u32);
                let bytes: Vec<u8> = (i..current.len()).take_while(to_write).map(want).collect();
                if !bytes.is_empty() {
                    space.write_block(at, &bytes);
                    rewritten.push((at, bytes.len() as u32));
                    i += bytes.len();
                    in_own_place = false;
                    continue;
                }
                let own = !is_ours(i) && current[i] != started(i);
                if own {
                    own_bytes += 1;
                    if !in_own_place {
                        if own_places < MAX_PLACES_TOLD {
                            own_where += &format!(" {:08X}", at.0);
                        }
                        own_places += 1;
                    }
                }
                in_own_place = own;
                i += 1;
            }
        }
        if own_bytes != 0 {
            own_where = format!(
                "; {own_bytes} bytes of code in {own_places} places outside the patch that the game wrote itself are left \
                 as they are (the first at{own_where})"
            );
        }
        (rewritten, own_where)
    }

    /// The first `size` bytes of the data: what the patches of either boot set, where the game still has the value it
    /// started with. Returns how many it changed.
    fn rewrite_data(&self, space: &AddressSpace, state: &CodeSet, size: u32) -> usize {
        let data = self.segments[2];
        let mut current = vec![0; size as usize];
        space.read_block(VAddr(data.address), &mut current);
        let mut count = 0;
        for (i, now) in current.into_iter().enumerate() {
            let (want, started) = (byte(&self.patched, data.offset + i), byte(&state.memory, data.offset + i));
            if want != started && now == started {
                space.write_block(VAddr(data.address).offset(i as u32), &[want]);
                count += 1;
            }
        }
        count
    }
}

/// Values that a mod keeps otherwise than the game where the game sets them once, and does not again after a load. Fire
/// Emblem: Awakening stayed at 60 frames per second with its 120 FPS mod after a state from without it. Returns how many
/// it changed.
fn change_values(m: &Machine, space: &AddressSpace, state_code: &[u8]) -> usize {
    let Some(mods) = m.ext.get::<BundledMods>() else { return 0 };
    let mut count = 0;
    for change in mods.state_value_changes(state_code) {
        let Some(address) = locate(space, change.place) else { continue };
        let holds = change.when.iter().all(|condition| {
            let place = locate(space, condition.place);
            place.is_some_and(|at| (read_value(space, at, condition.place.size) == condition.value) == condition.equal)
        });
        if !holds {
            continue;
        }
        let value = read_value(space, address, change.place.size);
        let (name, at) = (&change.mod_name, address.0);
        let what = if change.put_in { "put in" } else { "taken out" };
        if change.absolute {
            if value == change.to {
                log::info!("Save state: {name}: {at:08X} is {value:X} already, as this scene has it");
                continue;
            }
        } else if !change.from.contains(&value) {
            log::info!("Save state: {name} {what}: {at:08X} left at {value:X}, which it does not keep");
            continue;
        }
        space.write_block(address, &change.to.to_le_bytes()[..change.place.size as usize]);
        count += 1;
        log::info!("Save state: {name} {what}: {at:08X} from {value:X} to {:X}", change.to);
    }
    count
}
/// `None` if the value or the pointer to it is not mapped.
fn locate(space: &AddressSpace, place: Place) -> Option<VAddr> {
    let mut address = VAddr(place.address);
    if place.through_pointer {
        if !space.is_mapped(address, 4) {
            return None;
        }
        let pointer = VAddr(read_value(space, address, 4));
        if pointer.is_null() {
            return None;
        }
        address = pointer.offset(place.offset);
    }
    space.is_mapped(address, place.size).then_some(address)
}
fn read_value(space: &AddressSpace, address: VAddr, size: u32) -> u32 {
    let mut value = [0; 4];
    space.read_block(address, &mut value[..size as usize]);
    u32::from_le_bytes(value)
}

#[cfg(test)]
mod tests;

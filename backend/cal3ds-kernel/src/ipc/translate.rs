// SPDX-License-Identifier: GPL-3.0-or-later
//! Commands between two processes (`Kernel::TranslateCommandBuffer`).

use super::{Descriptor, End, MOVE_ONE, ServerSession, Words, extent, translate};
use crate::Machine;
use crate::errors::{INVALID_ADDRESS_STATE, INVALID_BUFFER_DESCRIPTOR, INVALID_HANDLE, OUT_OF_MEMORY};
use crate::kernel::Kernel;
use crate::objects::{CURRENT_PROCESS, CURRENT_THREAD};
use crate::process::{Process, RegionId, VmaState, perm};
use cal3ds_api::regions::{IPC_MAPPING_SIZE, IPC_MAPPING_VADDR, PAGE_MASK, PAGE_SIZE};
use cal3ds_api::{KResult, ObjId, PAddr, VAddr};

/// Buffer that the kernel mapped into a server process for the time of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MappedContext {
    pub permissions: u32,
    pub size: u32,
    pub source: VAddr,
    pub target: VAddr,
}

const RW: u32 = perm::READ | perm::WRITE;

/// The pages of a buffer and the guard pages around it: start and size.
fn pages_around(address: VAddr, size: u32) -> (VAddr, u32) {
    let offset = address.0 & PAGE_MASK;
    let pages = (offset + size).next_multiple_of(PAGE_SIZE);
    (VAddr((address.0 - offset).wrapping_sub(PAGE_SIZE)), pages + 2 * PAGE_SIZE)
}

impl Machine {
    /// Copies a command between two processes and moves handles and buffers with it.
    pub fn translate_command_buffer(&mut self, from: ObjId, to: ObjId, session: ObjId, reply: bool) -> KResult {
        let kernel = &mut self.kernel;
        let (source, target) = (kernel.end_of(from)?, kernel.end_of(to)?);
        let mut cmd: Words = [0; super::COMMAND_WORDS];
        cmd[0] = source.space.read(source.buffer);
        let (_, end) = extent(cmd[0])?;
        source.space.read_block(source.buffer, bytemuck::cast_slice_mut(&mut cmd[..end]));
        let original = cmd;

        translate(&mut cmd, |descriptor, raw, words| {
            match descriptor {
                Descriptor::Handles { .. } => {
                    for word in words {
                        let handle = *word;
                        // The pseudo handles mean the sender, and that is not what runs now.
                        let object = match handle {
                            CURRENT_THREAD => kernel.strong(from),
                            CURRENT_PROCESS => kernel.strong(source.process),
                            _ => {
                                let handles =
                                    &mut kernel.get_mut::<Process>(source.process).ok_or(INVALID_HANDLE)?.handles;
                                let object = handles.get(handle).cloned();
                                // As the C++ compares the whole word, several handles under one descriptor stay open.
                                if raw == MOVE_ONE && object.is_some() {
                                    let _ = handles.close(handle);
                                }
                                object
                            }
                        };
                        // The console, too, makes a bad handle a null handle.
                        *word = match object {
                            Some(object) => kernel.open_handle(target.process, object)?,
                            None => 0,
                        };
                    }
                }
                Descriptor::CallingPid => {
                    words[0] = kernel.get::<Process>(source.process).map_or(0, |process| process.id)
                }
                Descriptor::Static { id, size } => {
                    let mut data = vec![0; size];
                    source.space.read_block(VAddr(words[0]), &mut data);
                    words[0] = target.receive_static(id, &data)?.0;
                }
                Descriptor::Mapped { size: 0, .. } => words[0] = 0,
                // The client gets the server's address back. The C++ leaves it so.
                Descriptor::Mapped { size, permissions } if reply => {
                    kernel.unmap_buffer(session, &source, &target, VAddr(words[0]), size, permissions)?;
                }
                Descriptor::Mapped { size, permissions } => {
                    // TODO of the C++: check whether the client may do that with its memory.
                    let address = VAddr(words[0]);
                    let mapped = kernel.map_buffer(&source, &target, address, size)?;
                    let context = MappedContext { permissions, size, source: address, target: mapped };
                    let server = kernel.get_mut::<ServerSession>(session).ok_or(INVALID_HANDLE)?;
                    server.mapped.push(context);
                    words[0] = mapped.0;
                }
                Descriptor::Other => {}
            }
            Ok(())
        })?;
        target.space.write_block(target.buffer, bytemuck::cast_slice(&cmd[..end]));
        if reply {
            kernel.record_reply(to, &original, &cmd);
        } else {
            kernel.record_request(from, Some(to), &original, &cmd);
        }
        Ok(())
    }
}

/// The copies are in the base region, as the pages that the console's kernel makes for such buffers. In the C++ they
/// are memory of the host, but here all that is mapped has a physical address. They are booked with the thread-local
/// storage of the server, which comes from the same region, so that they go with it if it never replies.
// ponytail: a buffer needs a hole in the base region (20 MB, or 32 on a New 3DS) as large as it is. Take the server's
// own region if a title with a system module of the console ever sends more.
impl Kernel {
    /// Copies a buffer into the server's IPC area, with a page before and after it that cannot be used.
    fn map_buffer(&mut self, client: &End, server: &End, address: VAddr, size: u32) -> KResult<VAddr> {
        let (_, len) = pages_around(address, size);
        let Some(memory) = self.region_mut(RegionId::Base).allocate_linear_any(len) else {
            log::error!("Not enough space in the base region for a buffer of {size:#X} bytes");
            return Err(OUT_OF_MEMORY);
        };
        // The rest of its pages is empty, and does not show what was there before.
        let start = (PAGE_SIZE + (address.0 & PAGE_MASK)) as usize;
        let mut data = vec![0; len as usize];
        client.space.read_block(address, &mut data[start..][..size as usize]);
        self.mem.write_phys(memory, &data);

        let result = self.map_guarded(server, memory, len);
        match result {
            Ok(base) => Ok(base.offset(start as u32)),
            Err(code) => {
                log::error!("A buffer of {size:#X} bytes cannot be mapped: {code:?}");
                self.region_mut(RegionId::Base).free(memory, len);
                Err(code)
            }
        }
    }
    fn map_guarded(&mut self, server: &End, memory: PAddr, len: u32) -> KResult<VAddr> {
        let process = self.get_mut::<Process>(server.process).ok_or(INVALID_HANDLE)?;
        let area = VAddr(IPC_MAPPING_VADDR);
        let base = process.vm.map_to_free(area, IPC_MAPPING_SIZE, memory, len, VmaState::Shared)?;
        for guard in [base, base.offset(len - PAGE_SIZE)] {
            process.vm.change_state(guard, PAGE_SIZE, (VmaState::Shared, RW), (VmaState::Reserved, perm::NONE))?;
        }
        process.holding_tls.push((memory, len));
        process.holding_tls.sort_unstable();
        process.memory_used = process.memory_used.wrapping_add(len);
        Ok(base)
    }
    /// Copies what the server wrote back to the client and takes the buffer away. The console panics if the server
    /// returns a buffer that it did not get, and the C++ ends the program.
    fn unmap_buffer(
        &mut self,
        session: ObjId,
        server: &End,
        client: &End,
        address: VAddr,
        size: u32,
        permissions: u32,
    ) -> KResult {
        let mapped = &mut self.get_mut::<ServerSession>(session).ok_or(INVALID_HANDLE)?.mapped;
        let is_it = |m: &MappedContext| (m.permissions, m.size, m.target) == (permissions, size, address);
        let Some(at) = mapped.iter().position(is_it) else {
            log::error!("The server returns a buffer at {address:?}, {size:#X} bytes, that it did not get");
            return Err(INVALID_BUFFER_DESCRIPTOR);
        };
        let context = mapped.remove(at);
        if permissions != perm::READ {
            server.space.copy_block(&client.space, context.source, context.target, size);
        }

        let (base, len) = pages_around(address, size);
        let process = self.get_mut::<Process>(server.process).ok_or(INVALID_HANDLE)?;
        let is_guard = |page| process.vm.find(page).is_some_and(|area| area.state == VmaState::Reserved);
        if !is_guard(base) || !is_guard(base.offset(len - PAGE_SIZE)) {
            log::error!("The pages around the buffer at {address:?} are not as they were");
            return Err(INVALID_ADDRESS_STATE);
        }
        let memory = process.vm.backing_blocks(base, len)?;
        process.vm.unmap(base, len)?;
        for &(addr, len) in &memory {
            carve(&mut process.holding_tls, addr, len);
        }
        process.memory_used = process.memory_used.wrapping_sub(len);
        for (addr, len) in memory {
            self.region_mut(RegionId::Base).free(addr, len);
        }
        Ok(())
    }
}

/// Takes a range out of the block that has it.
fn carve(blocks: &mut Vec<(PAddr, u32)>, addr: PAddr, len: u32) {
    let Some(at) = blocks.iter().position(|(start, size)| addr.0.wrapping_sub(start.0) < *size) else { return };
    let (start, size) = blocks.swap_remove(at);
    let (below, end) = (addr.0 - start.0, addr.0 + len);
    let parts = [(start, below), (PAddr(end), start.0 + size - end)];
    blocks.extend(parts.into_iter().filter(|(_, size)| *size != 0));
    blocks.sort_unstable();
}

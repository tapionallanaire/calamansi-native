// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: what is taken along. That lists run the same from the copies is in `core/tests.rs`.

use super::*;

const LIST: PAddr = PAddr(0x2000_0000);
fn one(id: u32, value: u32) -> [u32; 2] {
    [value, id | 0xF_0000]
}
fn jump(addr: PAddr, words: u32) -> Vec<u32> {
    [one(0x238, words / 2), one(0x23A, addr.0 / 8), one(0x23C, 1)].concat()
}
fn state() -> ListScanState {
    ListScanState::of(&crate::core::PicaCore::new(GuestMemory::new(false).unwrap()).state.regs.internal)
}
fn take(memory: &GuestMemory, list: &[u32], state: &mut ListScanState) -> (bool, Taken) {
    let mut taken = Taken::default();
    let list: &[u8] = bytemuck::cast_slice(list);
    (take_called_lists(memory, list, list.len() as u32, state, true, &mut taken), taken)
}

#[test]
fn a_list_that_calls_itself_is_not_followed_for_ever() {
    let memory = GuestMemory::new(false).unwrap();
    let list = jump(LIST, 6);
    memory.write_phys(LIST, bytemuck::cast_slice(&list));
    let (all, taken) = take(&memory, &list, &mut state());
    assert!(!all);
    assert_eq!(taken.lists.len(), MOST_LISTS);
    let big = jump(LIST, (2 << 20) - 2);
    memory.write_phys(LIST, bytemuck::cast_slice(&big));
    let (all, taken) = take(&memory, &big, &mut state());
    assert_eq!((all, taken.lists.len()), (false, 2));
}

#[test]
fn what_follows_a_list_comes_along_as_far_as_it_is_read() {
    let memory = GuestMemory::new(false).unwrap();
    let addr = PAddr(LIST.0 + 0x1000);
    let words: Vec<u32> = (0..64).collect();
    memory.write_phys(addr, bytemuck::cast_slice(&words));
    let (all, taken) = take(&memory, &jump(addr, 2), &mut state());
    assert_eq!((all, &taken.lists[..]), (true, &[CalledList { addr, len: 8, offset: 0 }][..]));
    assert_eq!(taken.bytes.len(), 16 + LIST_SLACK as usize);
    assert_eq!(taken.bytes[..16], bytemuck::cast_slice::<u32, u8>(&words)[..16]);
    // 40 parameters.
    memory.write_phys(addr.offset(4), &(0x80 | 0xF_0000 | 40u32 << 20).to_le_bytes());
    let (_, taken) = take(&memory, &jump(addr, 2), &mut state());
    assert_eq!(taken.bytes.len(), (2 + 40) * 4 + 8 + LIST_SLACK as usize);
    assert_eq!(taken.bytes[8..176], bytemuck::cast_slice::<u32, u8>(&words)[8..176]);
    // At the end of the memory there is nothing more.
    let (all, taken) = take(&memory, &jump(PAddr(0x2FFF_FFF8), 2), &mut state());
    assert_eq!((all, taken.bytes.len()), (true, 8 + LIST_SLACK as usize));
    let (all, taken) = take(&memory, &jump(PAddr(0x2FFF_FFF8), 4), &mut state());
    assert_eq!((all, taken.bytes.len()), (true, 0));
}

#[test]
fn an_interrupt_ends_the_walk() {
    let memory = GuestMemory::new(false).unwrap();
    let ends = [&one(id::IRQ_REQUEST, 0x1234_5678)[..], &jump(LIST, 2)].concat();
    assert!(take(&memory, &ends, &mut state()).1.lists.is_empty());
    let goes_on = [&one(id::IRQ_AUTOSTOP, 0)[..], &ends].concat();
    assert_eq!(take(&memory, &goes_on, &mut state()).1.lists.len(), 1);
}

#[test]
fn targets_are_told_once() {
    let memory = GuestMemory::new(false).unwrap();
    let dimensions = 240 | 399 << 12;
    let list = [
        one(0x11C, 0x1820_0000 / 8),
        one(0x11D, 0x1800_0000 / 8),
        one(0x116, 3),
        one(0x11E, dimensions),
        one(0x11D, 0x1800_0000 / 8),
        one(0x11E, 120 | 199 << 12),
        one(0x11E, 2000),
        one(0x11D, 0x1810_0000 / 8),
    ]
    .concat();
    let (_, taken) = take(&memory, &list, &mut state());
    let size = 240 * 400 * 4;
    assert_eq!(taken.targets, [(PAddr(0x1800_0000), size), (PAddr(0x1820_0000), size)]);
}

#[test]
fn draws_are_counted_and_their_registers_followed() {
    let memory = GuestMemory::new(false).unwrap();
    let mut scan = state();
    let list = [one(0x200, 0x300_0000), one(0x228, 3), one(id::TRIGGER_DRAW, 1), one(id::TRIGGER_DRAW_INDEXED, 1)];
    take(&memory, &list.concat(), &mut scan);
    assert_eq!((scan.draws_followed, scan.vertex[0], scan.vertex[0x28]), (2, 0x300_0000, 3));
}

#[test]
fn a_draw_reads_its_indices_and_the_vertices_they_name() {
    let memory = GuestMemory::new(false).unwrap();
    let mut pipeline = PipelineRegs::zeroed();
    let arrays = pipeline.vertex_attributes_mut();
    arrays.set_base_address(LIST.0 / 16);
    for (at, offset, bytes, components) in [(0, 0x100, 16, 1), (3, 0x8000, 12, 2), (4, 0x9000, 0, 1), (5, 0xA000, 4, 0)]
    {
        let loader = &mut arrays.attribute_loaders_mut()[at];
        loader.set_data_offset(offset);
        loader.set_byte_count(bytes);
        loader.set_component_count(components);
    }
    pipeline.set_vertex_offset(10);
    pipeline.set_num_vertices(3);
    pipeline.index_array_mut().set_offset(0x4_0000);
    pipeline.index_array_mut().set_format(IndexFormat::SHORT);
    memory.write_phys(LIST.offset(0x4_0000), bytemuck::cast_slice(&[7u16, 300, 5]));

    let reads = |pipeline: &PipelineRegs, indexed: bool, volatile: bool| {
        let mut all = Vec::new();
        let vertex = pipeline.0[..0x30].try_into().unwrap();
        draw_reads(&memory, vertex, indexed, |_, _| volatile, |addr, len| all.push((addr.0 - LIST.0, len)));
        all
    };
    assert_eq!(reads(&pipeline, false, false), [(0x100 + 160, 48), (0x8000 + 120, 36)]);
    let indices = (0x4_0000, 6);
    assert_eq!(reads(&pipeline, true, false), [indices]);
    assert_eq!(reads(&pipeline, true, true), [indices, (0x100 + 80, 296 * 16), (0x8000 + 60, 296 * 12)]);
    // As bytes: 7, 0, 44.
    pipeline.index_array_mut().set_format(IndexFormat::BYTE);
    assert_eq!(reads(&pipeline, true, true), [(0x4_0000, 3), (0x100, 45 * 16), (0x8000, 45 * 12)]);
    // Indices that run out of memory could name any vertex. Without any there is no draw.
    pipeline.index_array_mut().set_offset(0xFFF_FFFE);
    let all = reads(&pipeline, true, true);
    assert_eq!(all[1..], [(0x100, 0x10_0000), (0x8000, 0xC_0000)]);
    pipeline.set_num_vertices(0);
    assert!(reads(&pipeline, true, true).is_empty());
}

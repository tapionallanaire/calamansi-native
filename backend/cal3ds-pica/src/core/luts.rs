// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: the tables that registers fill through a port.

use crate::regs::ProcTexLutTable;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

/// Tables that registers fill through a port.
#[derive(Clone, Debug, Default)]
pub struct Luts {
    /// 24 tables of 256 raw entries.
    pub lighting: Vec<[u32; 256]>,
    pub fog: Vec<u32>,
    pub proctex_noise: Vec<u32>,
    pub proctex_color_map: Vec<u32>,
    pub proctex_alpha_map: Vec<u32>,
    pub proctex_color: Vec<u32>,
    pub proctex_diff: Vec<u32>,
    /// Bit per table that changed: 0 to 23 lighting, then in the order above.
    pub dirty: u32,
    /// Counts writes to the lighting tables. Unlike `dirty` nobody clears it, so a hash of them can go by it.
    pub lighting_writes: u32,
}
const FOG: u32 = 24;
const ALL_DIRTY: u32 = (1 << 30) - 1;

impl Luts {
    /// All zero and dirty. The default has no tables at all.
    pub fn new() -> Self {
        Self {
            lighting: vec![[0; 256]; 24],
            fog: vec![0; 128],
            proctex_noise: vec![0; 128],
            proctex_color_map: vec![0; 128],
            proctex_alpha_map: vec![0; 128],
            proctex_color: vec![0; 256],
            proctex_diff: vec![0; 256],
            dirty: ALL_DIRTY,
            lighting_writes: 0,
        }
    }
    fn write(table: &mut [u32], bit: u32, dirty: &mut u32, first: u32, values: &[u32]) {
        for (at, &value) in values.iter().enumerate() {
            let len = table.len();
            let entry = &mut table[(first as usize + at) % len];
            *dirty |= u32::from(*entry != value) << bit;
            *entry = value;
        }
    }
    /// `sampler` has five bits. There is nothing behind the last table: the C++ writes over what follows it.
    pub(super) fn write_lighting(&mut self, sampler: u32, first: u32, values: &[u32]) {
        self.lighting_writes = self.lighting_writes.wrapping_add(1);
        match self.lighting.get_mut(sampler as usize) {
            Some(table) => Self::write(table, sampler, &mut self.dirty, first, values),
            None => log::error!(target: "HW.GPU", "There is no lighting table {sampler}"),
        }
    }
    pub(super) fn write_fog(&mut self, first: u32, values: &[u32]) {
        Self::write(&mut self.fog, FOG, &mut self.dirty, first, values);
    }
    /// A table that does not exist takes nothing.
    pub(super) fn write_proctex(&mut self, table: ProcTexLutTable, first: u32, values: &[u32]) {
        let (table, bit) = match table {
            ProcTexLutTable::NOISE => (&mut self.proctex_noise, 1),
            ProcTexLutTable::COLOR_MAP => (&mut self.proctex_color_map, 2),
            ProcTexLutTable::ALPHA_MAP => (&mut self.proctex_alpha_map, 3),
            ProcTexLutTable::COLOR => (&mut self.proctex_color, 4),
            ProcTexLutTable::COLOR_DIFF => (&mut self.proctex_diff, 5),
            _ => return,
        };
        Self::write(table, FOG + bit, &mut self.dirty, first, values);
    }
    fn tables(&mut self) -> impl Iterator<Item = &mut [u32]> {
        let lighting = self.lighting.iter_mut().map(|table| table.as_mut_slice());
        lighting.chain(
            [
                &mut self.fog,
                &mut self.proctex_noise,
                &mut self.proctex_color_map,
                &mut self.proctex_alpha_map,
                &mut self.proctex_color,
                &mut self.proctex_diff,
            ]
            .map(Vec::as_mut_slice),
        )
    }
}
impl State for Luts {
    fn save(&self, w: &mut StateWriter<'_>) {
        for table in &self.lighting {
            w.pod(table);
        }
        for table in [
            &self.fog,
            &self.proctex_noise,
            &self.proctex_color_map,
            &self.proctex_alpha_map,
            &self.proctex_color,
            &self.proctex_diff,
        ] {
            w.bytes(bytemuck::cast_slice(table));
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = Self { lighting_writes: self.lighting_writes.wrapping_add(1), ..Self::new() };
        for table in self.tables() {
            let bytes = r.bytes(size_of_val(table))?;
            bytemuck::cast_slice_mut(table).copy_from_slice(bytes);
        }
        Ok(())
    }
}

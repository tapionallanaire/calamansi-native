// SPDX-License-Identifier: GPL-3.0-or-later
//! Save states and Run-Ahead checkpoints. One [`State`] impl serves both.
//!
//! Save states are read by a later build, so they use tagged, versioned sections. A Run-Ahead checkpoint
//! lives for a few frames in the same process: code may look at `mode()` and leave out what the replay
//! cannot change. States of the C++ emulator do not load.

use crate::{KRef, ObjId};
use bytemuck::Pod;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateMode {
    SaveState,
    RunAhead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    #[error("the state ends too early")]
    Truncated,
    #[error("unexpected section {0:?}")]
    BadSection([u8; 4]),
    #[error("section version {found}, this build reads {want}")]
    Version { found: u16, want: u16 },
    #[error("{0}")]
    Invalid(&'static str),
}

/// Loads into the live object, so host resources that are not part of the state stay as they are.
pub trait State {
    fn save(&self, w: &mut StateWriter<'_>);
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError>;
}

pub struct StateWriter<'a> {
    out: &'a mut Vec<u8>,
    mode: StateMode,
}

impl<'a> StateWriter<'a> {
    /// Appends to `out`, so a checkpoint buffer can be used again without a new allocation.
    pub fn new(out: &'a mut Vec<u8>, mode: StateMode) -> Self {
        Self { out, mode }
    }
    pub fn mode(&self) -> StateMode {
        self.mode
    }
    pub fn bytes(&mut self, data: &[u8]) {
        self.out.extend_from_slice(data);
    }
    pub fn pod<T: Pod>(&mut self, value: &T) {
        self.bytes(bytemuck::bytes_of(value));
    }
    pub fn flag(&mut self, value: bool) {
        self.pod(&(value as u8));
    }
    /// A length and the elements.
    pub fn slice<T: Pod>(&mut self, values: &[T]) {
        self.pod(&(values.len() as u64));
        self.bytes(bytemuck::cast_slice(values));
    }
    pub fn text(&mut self, value: &str) {
        self.slice(value.as_bytes());
    }
    /// A reference to a kernel object. The kernel's own section comes first in a state.
    pub fn object(&mut self, object: Option<&KRef>) {
        self.pod(&object.map_or(ObjId { index: u32::MAX, generation: 0 }, KRef::id));
    }
    pub fn section(&mut self, tag: [u8; 4], version: u16, body: impl FnOnce(&mut Self)) {
        self.bytes(&tag);
        self.pod(&version);
        let start = self.out.len();
        self.pod(&0u64);
        body(self);
        let len = (self.out.len() - start - 8) as u64;
        self.out[start..start + 8].copy_from_slice(&len.to_le_bytes());
    }
}

pub struct StateReader<'a> {
    data: &'a [u8],
    mode: StateMode,
    /// By slot index. `Kernel::load` fills it before anything else is read.
    objects: Vec<Option<KRef>>,
}

impl<'a> StateReader<'a> {
    pub fn new(data: &'a [u8], mode: StateMode) -> Self {
        Self { data, mode, objects: Vec::new() }
    }
    pub fn mode(&self) -> StateMode {
        self.mode
    }
    /// Bytes left in the current section.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }
    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8], StateError> {
        let (head, tail) = self.data.split_at_checked(len).ok_or(StateError::Truncated)?;
        self.data = tail;
        Ok(head)
    }
    pub fn pod<T: Pod>(&mut self) -> Result<T, StateError> {
        Ok(bytemuck::pod_read_unaligned(self.bytes(size_of::<T>())?))
    }
    pub fn flag(&mut self) -> Result<bool, StateError> {
        Ok(self.pod::<u8>()? != 0)
    }
    pub fn vec<T: Pod>(&mut self) -> Result<Vec<T>, StateError> {
        let len = usize::try_from(self.pod::<u64>()?).map_err(|_| StateError::Truncated)?;
        let bytes = self.bytes(len.checked_mul(size_of::<T>()).ok_or(StateError::Truncated)?)?;
        Ok(bytemuck::pod_collect_to_vec(bytes))
    }
    pub fn text(&mut self) -> Result<String, StateError> {
        String::from_utf8(self.vec()?).map_err(|_| StateError::Invalid("text is not UTF-8"))
    }
    /// The objects that references are linked to, by slot index.
    pub fn set_objects(&mut self, objects: Vec<Option<KRef>>) {
        self.objects = objects;
    }
    /// Links a saved reference to the loaded object.
    pub fn object(&mut self) -> Result<Option<KRef>, StateError> {
        let id: ObjId = self.pod()?;
        if id.index == u32::MAX {
            return Ok(None);
        }
        match self.objects.get(id.index as usize) {
            Some(Some(object)) if object.id() == id => Ok(Some(object.clone())),
            _ => Err(StateError::Invalid("reference to a missing kernel object")),
        }
    }
    /// `body` gets the version and sees this section only. What it leaves unread is skipped.
    pub fn section<R>(
        &mut self,
        tag: [u8; 4],
        body: impl FnOnce(&mut Self, u16) -> Result<R, StateError>,
    ) -> Result<R, StateError> {
        let found: [u8; 4] = self.pod()?;
        if found != tag {
            return Err(StateError::BadSection(found));
        }
        let version = self.pod()?;
        let len = usize::try_from(self.pod::<u64>()?).map_err(|_| StateError::Truncated)?;
        let section = self.bytes(len)?;
        let rest = std::mem::replace(&mut self.data, section);
        let result = body(self, version);
        self.data = rest;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_skips_unread_data_and_links_objects() {
        let object = KRef::new(ObjId { index: 1, generation: 7 });
        let mut out = Vec::new();
        let mut w = StateWriter::new(&mut out, StateMode::SaveState);
        w.section(*b"ONE ", 3, |w| {
            w.slice(&[1u32, 2, 3]);
            w.object(Some(&object));
            w.object(None);
            w.text("left unread");
        });
        w.pod(&0xABCDu16);

        let mut r = StateReader::new(&out, StateMode::SaveState);
        r.set_objects(vec![None, Some(object.clone())]);
        let values = r.section(*b"ONE ", |r, version| {
            assert_eq!(version, 3);
            let values = r.vec::<u32>()?;
            assert_eq!(r.object()?, Some(object.clone()));
            assert_eq!(r.object()?, None);
            Ok(values)
        });
        assert_eq!(values, Ok(vec![1, 2, 3]));
        assert_eq!(r.pod::<u16>(), Ok(0xABCD));
        assert_eq!(r.pod::<u8>(), Err(StateError::Truncated));
    }

    #[test]
    fn bad_input_is_an_error() {
        let mut out = Vec::new();
        StateWriter::new(&mut out, StateMode::RunAhead).pod(&u64::MAX);
        assert_eq!(StateReader::new(&out, StateMode::RunAhead).vec::<u32>(), Err(StateError::Truncated));
        let mut r = StateReader::new(b"TWO \0\0\0\0\0\0\0\0\0\0", StateMode::RunAhead);
        assert_eq!(r.section(*b"ONE ", |_, _| Ok(())), Err(StateError::BadSection(*b"TWO ")));
    }
}

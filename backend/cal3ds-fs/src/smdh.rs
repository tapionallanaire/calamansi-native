// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! Title, publisher, icon and region lock of a program.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Smdh {
    raw: Vec<u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Region {
    Japan = 0,
    NorthAmerica = 1,
    Europe = 2,
    Australia = 3,
    China = 4,
    Korea = 5,
    Taiwan = 6,
}
impl Smdh {
    pub const SIZE: usize = 0x36C0;
    pub fn new(data: &[u8]) -> Option<Self> {
        todo!("fs-ncch-container")
    }
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
    /// 24x24 or, if `large`, 48x48 pixels in RGB565, row by row.
    pub fn icon(&self, large: bool) -> Vec<u16> {
        todo!("fs-ncch-container")
    }
    pub fn short_title(&self, language: u8) -> String {
        todo!("fs-ncch-container")
    }
    pub fn long_title(&self, language: u8) -> String {
        todo!("fs-ncch-container")
    }
    pub fn publisher(&self, language: u8) -> String {
        todo!("fs-ncch-container")
    }
    pub fn regions(&self) -> Vec<Region> {
        todo!("fs-ncch-container")
    }
    pub fn flags(&self) -> u32 {
        todo!("fs-ncch-container")
    }
}

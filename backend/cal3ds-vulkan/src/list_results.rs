// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Keeps what a command list drew, for `cal3ds_pica::list_repeat`.

use crate::rasterizer::VulkanRasterizer;
use crate::texture_runtime::Surface;
use cal3ds_common::math::Rect;
use cal3ds_pica::PicaState;
use cal3ds_pica::rasterizer::ListResults;

/// Colour and depth copies per slot.
#[derive(Default)]
pub struct KeptResults {
    slots: Vec<[Option<Surface>; 2]>,
}
impl ListResults for VulkanRasterizer {
    fn capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        todo!("vulkan-rasterizer-policies")
    }
    fn restore(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        todo!("vulkan-rasterizer-policies")
    }
    fn release(&mut self, slot: u32) {
        todo!("vulkan-rasterizer-policies")
    }
    fn fits(&self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        todo!("vulkan-rasterizer-policies")
    }
    fn verify(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>) -> Option<u32> {
        todo!("vulkan-rasterizer-policies")
    }
}

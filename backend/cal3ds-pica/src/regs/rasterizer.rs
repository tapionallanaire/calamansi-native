// SPDX-License-Identifier: GPL-3.0-or-later
//! Culling, viewport, clip plane, shader output map, scissor (`regs_rasterizer.h`).

use super::RasterizerRegs;
use crate::F24;
use cal3ds_common::math::Rect;

enums! {
    /// Which polygons are considered to be front facing.
    CullMode { KEEP_ALL = 0, KEEP_CLOCKWISE = 1, KEEP_COUNTER_CLOCKWISE = 2, KEEP_ALL2 = 3 }
    ScissorMode {
        DISABLED = 0,
        /// Drops pixels inside the box.
        EXCLUDE = 1,
        /// Drops pixels outside the box.
        INCLUDE = 3,
    }
    DepthBuffering { W_BUFFERING = 0, Z_BUFFERING = 1 }
    /// What a component of a vertex shader output means.
    Semantic {
        POSITION_X = 0, POSITION_Y = 1, POSITION_Z = 2, POSITION_W = 3,
        QUATERNION_X = 4, QUATERNION_Y = 5, QUATERNION_Z = 6, QUATERNION_W = 7,
        COLOR_R = 8, COLOR_G = 9, COLOR_B = 10, COLOR_A = 11,
        TEXCOORD0_U = 12, TEXCOORD0_V = 13, TEXCOORD1_U = 14, TEXCOORD1_V = 15,
        TEXCOORD0_W = 16,
        VIEW_X = 18, VIEW_Y = 19, VIEW_Z = 20,
        TEXCOORD2_U = 22, TEXCOORD2_V = 23,
        INVALID = 31,
    }
}

blocks! {
    /// Maps the components of one output register to semantics.
    VsOutputAttributes: 1;
    ScissorTest: 3;
    ViewportCorner: 1;
}

fields! {
    impl RasterizerRegs {
        cull_mode, set_cull_mode: CullMode = 0x00, 0, 2;
        /// Half the width, float24.
        viewport_size_x, set_viewport_size_x: u32 = 0x01, 0, 24;
        viewport_size_x_inv, set_viewport_size_x_inv: u32 = 0x02, 1, 31;
        /// Half the height, float24.
        viewport_size_y, set_viewport_size_y: u32 = 0x03, 0, 24;
        viewport_size_y_inv, set_viewport_size_y_inv: u32 = 0x04, 1, 31;
        clip_enable, set_clip_enable: bool = 0x07, 0, 1;
        /// float24.
        viewport_depth_range, set_viewport_depth_range: u32 = 0x0D, 0, 24;
        /// float24.
        viewport_depth_near_plane, set_viewport_depth_near_plane: u32 = 0x0E, 0, 24;
        /// How many of `vs_output_attributes` are in use.
        vs_output_total, set_vs_output_total: u32 = 0x0F, 0, 3;
        depthmap_enable, set_depthmap_enable: DepthBuffering = 0x2D, 0, 1;
    }
    impl VsOutputAttributes {
        raw, set_raw: u32 = 0, 0, 32;
        map_x, set_map_x: Semantic = 0, 0, 5;
        map_y, set_map_y: Semantic = 0, 8, 5;
        map_z, set_map_z: Semantic = 0, 16, 5;
        map_w, set_map_w: Semantic = 0, 24, 5;
    }
    impl ScissorTest {
        mode, set_mode: ScissorMode = 0, 0, 2;
        x1, set_x1: u32 = 1, 0, 10;
        y1, set_y1: u32 = 1, 16, 10;
        x2, set_x2: u32 = 2, 0, 10;
        y2, set_y2: u32 = 2, 16, 10;
    }
    impl ViewportCorner {
        x, set_x: i32 = 0, 0, 10;
        y, set_y: i32 = 0, 16, 10;
    }
}
parts! {
    impl RasterizerRegs {
        /// Raw words, float24 in the low 24 bits. [`Self::clip_coefficients`] decodes them.
        clip_coef, clip_coef_mut: [u32; 4] = 0x08;
        vs_output_attributes, vs_output_attributes_mut: [VsOutputAttributes; 7] = 0x10;
        scissor_test, scissor_test_mut: ScissorTest = 0x25;
        viewport_corner, viewport_corner_mut: ViewportCorner = 0x28;
    }
}

impl RasterizerRegs {
    pub fn clip_coefficients(&self) -> [F24; 4] {
        self.clip_coef().map(F24::from_raw)
    }
    /// The registers hold half the width and height.
    pub fn viewport_rect(&self) -> Rect<i32> {
        let size = |raw| (F24::from_raw(raw).get() * 2.0) as i32;
        let (left, bottom) = (self.viewport_corner().x(), self.viewport_corner().y());
        Rect {
            left,
            top: bottom.wrapping_add(size(self.viewport_size_y())),
            right: left.wrapping_add(size(self.viewport_size_x())),
            bottom,
        }
    }
    /// Panics if an output in use has a semantic that does not exist, as the C++ does.
    pub fn validate_semantics(&self) {
        // The count has three bits, but there are only seven outputs, so 7 is the most it can be.
        for output in &self.vs_output_attributes()[..self.vs_output_total() as usize] {
            for semantic in output.semantics() {
                assert!(
                    semantic.0 < 24 || semantic == Semantic::INVALID,
                    "Invalid/unknown semantic id: {}",
                    semantic.0
                );
            }
        }
    }
}
impl VsOutputAttributes {
    /// x, y, z, w.
    pub fn semantics(&self) -> [Semantic; 4] {
        [self.map_x(), self.map_y(), self.map_z(), self.map_w()]
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: the tests of the C++ for `WideScreenPolicy`.

use super::*;
use crate::core::PicaCore;
use crate::draw_facts::tests::raw;
use crate::regs::{LogicOp, TevOperation, TevSource, TevStageConfig};
use crate::shader::Interpreter;
use bytemuck::Zeroable;

/// 16:9.
const FACTOR: f32 = 15.0 / 16.0;
const UNCHANGED: WideScales = WideScales { x: 1.0, y: 1.0, flat: 1.0, snap_flat: false };

/// What is found out of a draw, and what was asked.
#[derive(Default)]
struct Told {
    gpu_picture: bool,
    bounds: Option<DrawBox>,
    full_screen_quads: bool,
    asked_for_quads: bool,
}
impl Look for Told {
    fn takes_gpu_picture(&mut self, _: &RegsInternal) -> bool {
        self.gpu_picture
    }
    fn small_draw_box(&mut self, _: &mut PicaState) -> Option<DrawBox> {
        self.bounds
    }
    fn is_full_screen_quads(&mut self, _: &mut PicaState) -> bool {
        self.asked_for_quads = true;
        self.full_screen_quads
    }
}

struct Bench {
    core: PicaCore,
    wide: WideScreen,
}
impl Bench {
    /// The whole top screen, on its side, with a projection for it in the uniforms.
    fn new(vertices: u32) -> Self {
        let mut core = PicaCore::new(GuestMemory::new(false).unwrap());
        core.state.vs.uniforms.f = projection(0, [0.0, 2.0, 1.2, 0.0], -1.0);
        let mut bench = Self { core, wide: WideScreen { factor: FACTOR, ..WideScreen::default() } };
        bench.viewport(240.0, 400.0);
        bench.regs().pipeline.set_num_vertices(vertices);
        bench.regs().lighting.set_disable(true);
        bench
    }
    fn regs(&mut self) -> &mut RegsInternal {
        &mut self.core.state.regs.internal
    }
    fn viewport(&mut self, width: f32, height: f32) {
        self.regs().rasterizer.set_viewport_size_x(raw(width / 2.0));
        self.regs().rasterizer.set_viewport_size_y(raw(height / 2.0));
    }
    fn decide(&mut self, mut told: Told) -> WideScales {
        self.wide.decide(&mut self.core.state, &mut told)
    }
    fn plain(&mut self) -> WideScales {
        self.decide(Told::default())
    }
    fn on_gpu_picture(&mut self) -> WideScales {
        self.decide(Told { gpu_picture: true, ..Told::default() })
    }
    fn boxed(&mut self, bounds: DrawBox) -> WideScales {
        self.decide(Told { bounds: Some(bounds), ..Told::default() })
    }
    fn lit_stage(&mut self, second: TevSource) {
        let stage: &mut TevStageConfig = self.regs().texturing.tev_stage0_mut();
        stage.set_color_op(TevOperation::MODULATE);
        stage.set_color_source1(TevSource::TEXTURE0);
        stage.set_color_source2(second);
    }
    fn depth(&mut self, test: bool, write: bool) {
        let merger = self.regs().framebuffer.output_merger_mut();
        merger.set_depth_test_enable(test);
        merger.set_depth_write_enable(write);
    }
}
/// The upper left 2x2 of a projection at a uniform, and the z of its last row.
fn projection(at: usize, [xx, xy, yx, yy]: [f32; 4], z: f32) -> FloatUniforms {
    let mut uniforms = FloatUniforms::zeroed();
    uniforms[at][..2].copy_from_slice(&[xx, xy].map(F24::new));
    uniforms[at + 1][..2].copy_from_slice(&[yx, yy].map(F24::new));
    uniforms[at + 3][2] = F24::new(z);
    uniforms
}
fn bounds(edges: [f32; 4], max_abs_ndc: f32, w: f32, z: f32) -> DrawBox {
    let [left, right, bottom, top] = edges;
    DrawBox { left, right, bottom, top, max_abs_ndc, min_w: w, max_w: w, min_z: z, max_z: z }
}
const ALL: [f32; 4] = [-1.0, 1.0, -1.0, 1.0];

#[test]
fn projections_are_told_by_their_shape() {
    let plain = WideScreen::default().ratios;
    let axis = |at, matrix, z, ratios| projection_axis(&projection(at, matrix, z), &ratios);
    let turned = [0.0, 2.0, 1.2, 0.0];
    assert_eq!(axis(4, turned, -1.0, plain), Some(Axis::Y));
    assert_eq!(axis(92, turned, 1.0, plain), Some(Axis::Y));
    assert_eq!(axis(0, [1.2, 0.0, 0.0, 2.0], -1.0, plain), Some(Axis::X));
    assert_eq!(axis(0, [1.2, 0.0, 0.0, -2.0], -1.0, plain), Some(Axis::X));
    // The square one of a shadow map, one without perspective, and one that is neither upright nor turned.
    assert_eq!(axis(0, [2.0, 0.0, 0.0, 2.0], -1.0, plain), None);
    assert_eq!(axis(0, turned, 0.5, plain), None);
    assert_eq!(axis(0, [1.2, 0.1, 0.0, 2.0], -1.0, plain), None);
    assert_eq!(axis(0, [f32::NAN, 0.0, 0.0, 2.0], -1.0, plain), None);
    // A game's own shape.
    let tall = [0.0, 4.0, 1.2, 0.0];
    assert_eq!(axis(0, tall, -1.0, plain), None);
    assert_eq!(axis(0, tall, -1.0, [5.0 / 3.0, 10.0 / 3.0, 0.0, 0.0]), Some(Axis::Y));
}

#[test]
fn files_change_what_is_widened() {
    let mut wide = WideScreen::default();
    wide.parse("# Luigi-style override\n  ratio = 3.3333 # comment\r\nHUD = stretch\nwiden = off\n");
    assert!(!wide.enabled && !wide.keeps_flat_shape);
    assert_eq!(wide.ratios, [5.0 / 3.0, 3.3333, 0.0, 0.0]);
    wide.parse("ratio=0.5\nratio=x\nratio=1.5abc\nratio=2\nratio=3\nwiden=offf\n#hud=stretch");
    assert_eq!(wide.ratios, [5.0 / 3.0, 3.3333, 1.5, 2.0]);
    assert_eq!(["1e2x", "2.5.1", "", "-3", "é"].map(leading_float), [100.0, 2.5, 0.0, -3.0, 0.0]);

    let folder = std::env::temp_dir().join(format!("cal3ds-wide-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("widescreen.txt");
    std::fs::write(&file, "hud=stretch").unwrap();
    wide.factor = FACTOR;
    wide.load_patch(0x0004_0000_0005_5F00, &file);
    assert_eq!((wide.factor, wide.enabled, wide.keeps_flat_shape), (FACTOR, true, false));
    assert_eq!(wide.ratios, [5.0 / 3.0, 10.0 / 3.0, 0.0, 0.0]);
    std::fs::remove_dir_all(&folder).unwrap();
    wide.load_patch(1, &file);
    assert_eq!((wide.keeps_flat_shape, wide.ratios), (true, WideScreen::default().ratios));
}

#[test]
fn screens_fades_and_filters_keep_their_shape() {
    let mut bench = Bench::new(24);
    bench.wide.factor = 1.0;
    assert_eq!(bench.plain(), UNCHANGED);
    bench.wide.factor = FACTOR;
    assert_eq!(bench.plain(), WideScales { x: 1.0, y: FACTOR, flat: FACTOR, snap_flat: true });
    bench.wide.enabled = false;
    assert_eq!(bench.plain(), UNCHANGED);
    bench.wide.enabled = true;
    // A filter of a picture that the GPU made, and a fade.
    assert_eq!(bench.on_gpu_picture(), WideScales { y: FACTOR, ..UNCHANGED });
    bench.regs().pipeline.set_num_vertices(4);
    let [left, right, bottom, top] = ALL;
    let fade = DrawBox { left, right, bottom, top, ..DrawBox::default() };
    assert_eq!(bench.boxed(fade), WideScales { y: FACTOR, ..UNCHANGED });
    // The bottom screen, with the projection of the top one left in the uniforms.
    for (width, height) in [(240.0, 320.0), (320.0, 240.0)] {
        bench.viewport(width, height);
        assert_eq!(bench.plain(), UNCHANGED);
    }
}

#[test]
fn the_projection_is_looked_for_when_the_uniforms_change() {
    let mut bench = Bench::new(24);
    assert_eq!(bench.plain().y, FACTOR);
    bench.core.state.vs.uniforms.f = projection(0, [1.2, 0.0, 0.0, 2.0], -1.0);
    assert_eq!(bench.plain().y, FACTOR);
    bench.core.state.vs.uniforms_epoch += 1;
    assert_eq!((bench.plain().x, bench.plain().y), (FACTOR, 1.0));
}

#[test]
fn overlays_in_the_scene_fill_the_screen() {
    let mut bench = Bench::new(6);
    let overlay = bounds(ALL, 1.033, 600.0, -0.4167);
    assert_eq!(bench.boxed(overlay), UNCHANGED);
    bench.regs().lighting.set_disable(false);
    assert_eq!(bench.boxed(overlay).y, FACTOR);
    bench.regs().lighting.set_disable(true);
    // Mario Kart 7 leaves depth writes on with the test off, which writes none.
    bench.depth(false, true);
    assert_eq!(bench.boxed(overlay), UNCHANGED);
    bench.depth(true, true);
    assert_eq!(bench.boxed(overlay).y, FACTOR);
    bench.depth(false, false);
    for other in [
        DrawBox { min_w: 590.0, max_w: 610.0, ..overlay },
        DrawBox { max_z: -0.40, ..overlay },
        DrawBox { max_abs_ndc: 3.5, ..overlay },
        DrawBox { left: -0.5, ..overlay },
        DrawBox { min_w: 0.0, max_w: 0.0, ..overlay },
    ] {
        assert_eq!(bench.boxed(other).y, FACTOR, "{other:?}");
    }
}

#[test]
fn a_corner_that_is_cleared_keeps_its_place() {
    let mut bench = Bench::new(6);
    bench.depth(false, true);
    let merger = bench.regs().framebuffer.output_merger_mut();
    merger.set_red_enable(true);
    merger.set_green_enable(true);
    merger.set_blue_enable(true);
    merger.set_alphablend_enable(true);
    merger.alpha_blending_mut().set_blend_equation_rgb(BlendEquation::ADD);
    merger.alpha_blending_mut().set_factor_source_rgb(BlendFactor::ONE);
    merger.alpha_blending_mut().set_factor_dest_rgb(BlendFactor::ZERO);
    // Fire Emblem Awakening, 114x102 pixels for its bloom.
    let corner = bounds([-1.0, -0.05, -1.0, -0.49], 1.0, 1.0, 0.0);
    assert_eq!(bench.boxed(corner).flat, 1.0);
    assert_eq!(bench.boxed(DrawBox { bottom: -0.8, ..corner }).flat, FACTOR);
    assert_eq!(bench.boxed(DrawBox { min_w: 10.0, max_w: 10.0, ..corner }).flat, FACTOR);
    type Change = fn(&mut RegsInternal);
    let changes: [Change; 8] = [
        |regs| regs.framebuffer.output_merger_mut().set_depth_test_enable(true),
        |regs| regs.framebuffer.output_merger_mut().set_depth_write_enable(false),
        |regs| {
            let blending = regs.framebuffer.output_merger_mut().alpha_blending_mut();
            blending.set_factor_source_rgb(BlendFactor::SOURCE_ALPHA);
            blending.set_factor_dest_rgb(BlendFactor::ONE_MINUS_SOURCE_ALPHA);
        },
        |regs| regs.texturing.main_config_mut().set_texture0_enable(true),
        |regs| regs.framebuffer.output_merger_mut().set_blue_enable(false),
        |regs| regs.framebuffer.output_merger_mut().alpha_test_mut().set_enable(true),
        |regs| regs.framebuffer.output_merger_mut().stencil_test_mut().set_enable(true),
        |regs| {
            regs.framebuffer.output_merger_mut().set_alphablend_enable(false);
            regs.framebuffer.output_merger_mut().set_logic_op(LogicOp::NO_OP);
        },
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let before = *bench.regs().words();
        change(bench.regs());
        assert_eq!(bench.boxed(corner).flat, FACTOR, "change {n}");
        *bench.regs().words_mut() = before;
    }
    bench.regs().framebuffer.output_merger_mut().set_alphablend_enable(false);
    bench.regs().framebuffer.output_merger_mut().set_logic_op(LogicOp::COPY);
    assert_eq!(bench.boxed(corner).flat, 1.0);
}

#[test]
fn lit_meshes_have_one_scale_on_both_sides_of_w_1() {
    let mut bench = Bench::new(1896);
    bench.regs().lighting.set_disable(false);
    bench.lit_stage(TevSource::PRIMARY_FRAGMENT_COLOR);
    bench.depth(true, true);
    bench.viewport(480.0, 400.0);
    let toad = bench.plain();
    assert_eq!(toad, WideScales { x: 1.0, y: FACTOR, flat: FACTOR, snap_flat: false });
    for w in [0.999, 1.0, 1.001] {
        let mut vertex = OutputVertex::zeroed();
        vertex.position = [0.25, -0.85, -0.9, w].map(F24::new);
        widen(&toad, &mut vertex, 0.0);
        assert!((vertex.position[1].get() + 0.85 * FACTOR).abs() < 1e-3);
    }
    // With a shadow map of the GPU's, and where flat draws are stretched.
    bench.viewport(240.0, 400.0);
    assert_eq!((bench.on_gpu_picture().y, bench.on_gpu_picture().flat), (FACTOR, FACTOR));
    bench.wide.parse("hud = stretch\n");
    assert_eq!((bench.plain().y, bench.plain().flat), (FACTOR, FACTOR));
    bench.regs().lighting.set_disable(true);
    assert_eq!(bench.plain().flat, 1.0);
    bench.regs().lighting.set_disable(false);
    // Lighting left on, but no stage takes it.
    bench.lit_stage(TevSource::PRIMARY_COLOR);
    bench.depth(true, false);
    assert_eq!((bench.on_gpu_picture().y, bench.on_gpu_picture().flat), (FACTOR, 1.0));
    bench.lit_stage(TevSource::PRIMARY_FRAGMENT_COLOR);
    bench.depth(false, false);
    assert_eq!(bench.on_gpu_picture().flat, 1.0);
    bench.depth(true, false);
    bench.core.state.vs.uniforms.f = projection(0, [1.2, 0.0, 0.0, 2.0], -1.0);
    bench.core.state.vs.uniforms_epoch += 1;
    assert_eq!(bench.plain(), WideScales { x: FACTOR, ..UNCHANGED });
}

#[test]
fn backgrounds_and_blurs_fill_the_screen_with_lighting_left_on() {
    // Persona Q2 leaves the lighting, the depth test and the projection of its scene on.
    let mut bench = Bench::new(6);
    bench.core.state.vs.uniforms.f = projection(86, [0.0, 2.0, 1.2, 0.0], -1.0);
    bench.regs().lighting.set_disable(false);
    bench.depth(true, false);
    let background = bounds(ALL, 1.0, 1.0, -0.5);
    assert_eq!(bench.boxed(background), WideScales { y: FACTOR, ..UNCHANGED });
    bench.lit_stage(TevSource::PRIMARY_FRAGMENT_COLOR);
    assert_eq!(bench.boxed(background).flat, 1.0);
    // A wall of the scene over all of the screen.
    let wall = bench.boxed(bounds(ALL, 1.0, 600.0, -0.5));
    assert_eq!((wall.y, wall.flat), (FACTOR, FACTOR));

    bench.regs().pipeline.set_num_vertices(120);
    bench.lit_stage(TevSource::PRIMARY_COLOR);
    assert!(may_be_multi_quad(bench.regs()));
    let blur = bench.decide(Told { full_screen_quads: true, ..Told::default() });
    assert_eq!((blur.y, blur.flat), (FACTOR, 1.0));
    bench.depth(true, true);
    let mut told = Told { full_screen_quads: true, ..Told::default() };
    assert_eq!(bench.wide.decide(&mut bench.core.state, &mut told).flat, FACTOR);
    assert!(!told.asked_for_quads);
    bench.depth(true, false);
    for count in [6, 57, 198, 498] {
        bench.regs().pipeline.set_num_vertices(count);
        assert!(!may_be_multi_quad(bench.regs()), "{count}");
    }
    bench.regs().pipeline.set_num_vertices(192);
    assert!(may_be_multi_quad(bench.regs()));
    bench.regs().pipeline.set_triangle_topology(TriangleTopology::STRIP);
    assert!(!may_be_multi_quad(bench.regs()));
}

#[test]
fn quads_of_a_blur_are_told_from_sprites() {
    let add = |quads: &mut MultiQuad, [x0, x1]: [f32; 2], [y0, y1]: [f32; 2], w: f32| {
        quads.add([[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]].map(|[x, y]| [x * w, y * w, 0.0, w]))
    };
    let one = |x, y, w| add(&mut MultiQuad::default(), x, y, w);
    const FULL: [f32; 2] = [-1.0, 1.0];
    let mut blur = MultiQuad::default();
    for n in 0..20 {
        let (dx, dy) = (if n % 2 == 0 { 0.12 } else { -0.12 }, if n % 3 == 0 { 0.08 } else { -0.08 });
        assert!(add(&mut blur, [dx - 1.0, dx + 1.0], [dy - 1.0, dy + 1.0], 1.0));
    }
    assert!(blur.covers_viewport());
    // A sprite in a corner, a strip, a quad at some distance, one far too large.
    assert!(!one([-1.0, -0.6], [-1.0, -0.8], 1.0));
    assert!(!one([-1.0, -0.9], FULL, 1.0));
    assert!(!one(FULL, FULL, 10.0));
    assert!(!one([-2.0, 2.0], [-2.0, 2.0], 1.0));
    assert!(!one([f32::NAN, 1.0], FULL, 1.0));
    // One quad is no blur.
    let mut mixed = MultiQuad::default();
    assert!(add(&mut mixed, FULL, FULL, 1.0));
    assert!(!mixed.covers_viewport());
    assert!(!add(&mut mixed, [-0.8, -0.5], [0.7, 0.9], 1.0));

    // Persona Q2 frames each of its quads with four strips beside the viewport.
    let mut framed = MultiQuad::default();
    for [dx, dy] in [[0.02, 0.0125], [0.02, -0.0075], [-0.0125, -0.0075], [-0.0125, 0.0125]] {
        let ([x0, x1], [y0, y1]) = ([dx - 1.025, dx + 1.025], [dy - 1.015, dy + 1.015]);
        assert!(add(&mut framed, [x0, x1], [y0, y1], 1.0));
        assert!(add(&mut framed, [x1, x1 + 0.083], [y0 - 0.05, y1 + 0.05], 1.0));
        assert!(add(&mut framed, [x0 - 0.083, x1 + 0.083], [y0 - 0.05, y0], 1.0));
        assert!(add(&mut framed, [x0 - 0.083, x0], [y0 - 0.05, y1 + 0.05], 1.0));
        assert!(add(&mut framed, [x0 - 0.083, x1 + 0.083], [y1, y1 + 0.05], 1.0));
    }
    assert!(framed.covers_viewport());
    // Strips alone.
    let mut strips = MultiQuad::default();
    assert!(add(&mut strips, [1.01, 1.10], [-1.05, 1.05], 1.0));
    assert!(add(&mut strips, [-1.10, -1.01], [-1.05, 1.05], 1.0));
    assert!(!strips.covers_viewport());
    assert!(!one([1.01, 1.10], [-1.05, 1.05], 5.0));
    assert!(!one([1.01, 1.50], [-1.05, 1.05], 1.0));
    // All to one side.
    let mut shifted = MultiQuad::default();
    assert!(add(&mut shifted, [-0.85, 1.15], FULL, 1.0));
    assert!(add(&mut shifted, [-0.82, 1.18], FULL, 1.0));
    assert!(!shifted.covers_viewport());
}

#[test]
fn flat_vertices_go_to_the_edges_of_host_pixels() {
    let mut bench = Bench::new(24);
    let hud = bench.plain();
    assert!(hud.snap_flat && hud.flat == FACTOR);
    assert!(!bench.on_gpu_picture().snap_flat);
    bench.regs().pipeline.set_num_vertices(6);
    assert_eq!(bench.boxed(bounds(ALL, 1.0, 1.0, 0.0)), UNCHANGED);
    bench.regs().pipeline.set_num_vertices(120);
    bench.wide.parse("hud=stretch");
    assert!(!bench.plain().snap_flat);

    let half = |y, height| flat_snap_half_height(&hud, y, height);
    assert_eq!([half(0.0, 1600.0), half(0.0, 1800.0)], [800.0, 900.0]);
    for (y, height) in [(0.0, 1601.0), (0.5, 1600.0), (0.0, 0.0), (0.0, -1600.0), (0.0, f32::NAN), (0.0, f32::INFINITY)]
    {
        assert_eq!(half(y, height), 0.0, "{y} {height}");
    }
    assert_eq!(flat_snap_half_height(&WideScales { snap_flat: false, ..hud }, 0.0, 1600.0), 0.0);
    assert_eq!(flat_snap_half_height(&WideScales { flat: 1.0, ..hud }, 0.0, 1600.0), 0.0);

    // Edges of a dialogue box of Fire Emblem Awakening, which would land on 1437.5 and 702.5.
    let widened = |y: f32, w: f32| {
        let mut vertex = OutputVertex::zeroed();
        vertex.position = [0.0, y * w, 0.0, w].map(F24::new);
        widen(&hud, &mut vertex, 800.0);
        vertex.position[1].get() / w
    };
    assert!(((widened(0.85, 1.0) + 1.0) * 800.0 - 1438.0).abs() < 1e-2);
    assert!(((widened(-0.13, 1.0) + 1.0) * 800.0 - 703.0).abs() < 1e-2);
    assert!((widened(0.85, 10.0) - 0.85 * FACTOR).abs() < 1e-3);
}

/// Told by the registers and the rasterizer.
#[test]
fn pictures_of_the_gpu_are_asked_for_by_their_memory() {
    struct Newer(std::cell::Cell<Option<(u32, u32)>>);
    impl Rasterizer for Newer {
        fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &crate::rasterizer::DrawHints) -> bool {
            false
        }
        fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &crate::rasterizer::DrawHints) {}
        fn fill(&mut self, _: &crate::regs::MemoryFillConfig) -> bool {
            false
        }
        fn display_transfer(&mut self, _: &crate::regs::DisplayTransferConfig) -> bool {
            false
        }
        fn texture_copy(&mut self, _: &crate::regs::DisplayTransferConfig) -> bool {
            false
        }
        fn flush(&mut self, _: cal3ds_api::PAddr, _: u32) {}
        fn invalidate(&mut self, _: cal3ds_api::PAddr, _: u32) {}
        fn flush_all(&mut self) {}
        fn clear_all(&mut self, _: bool) {}
        fn holds_newer(&self, addr: cal3ds_api::PAddr, len: u32) -> bool {
            self.0.set(Some((addr.0, len)));
            true
        }
    }
    let mut bench = Bench::new(24);
    let memory = GuestMemory::new(false).unwrap();
    let rasterizer = Newer(Default::default());
    let scales = |bench: &mut Bench| {
        rasterizer.0.set(None);
        let flat = bench.wide.scales(&memory, &mut bench.core.state, &rasterizer, &mut Interpreter, false).flat;
        (flat, rasterizer.0.get())
    };
    assert_eq!(scales(&mut bench), (FACTOR, None));
    let texturing = &mut bench.regs().texturing;
    texturing.main_config_mut().set_texture1_enable(true);
    texturing.set_texture1_format(TextureFormat::RGB565);
    texturing.texture1_mut().set_address(0x1800_0000 / 8);
    assert_eq!(scales(&mut bench), (FACTOR, None));
    bench.regs().texturing.texture1_mut().set_width(64);
    bench.regs().texturing.texture1_mut().set_height(32);
    assert_eq!(scales(&mut bench), (1.0, Some((0x1800_0000, 4096))));
    // The GPU makes no such picture.
    bench.regs().texturing.set_texture1_format(TextureFormat::ETC1);
    assert_eq!(scales(&mut bench), (FACTOR, None));
}

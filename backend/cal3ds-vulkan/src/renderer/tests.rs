// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: pictures from the GPU of this computer, against what they have to be by the console's memory and
//! against the software renderer. Computers without Vulkan pass. What the console shows is written to its memory here; games
//! draw it.

use super::*;
use crate::scheduler::tests::{ONE_BLIT_HELPER, assert_no_misuse, kept_device};
use cal3ds_api::PAddr;
use cal3ds_api::settings::{ScreenUpscaling, StandInShaders, StereoWhichDisplay};
use cal3ds_pica::PicaCore;
use cal3ds_pica::regs::LcdRegs;
use cal3ds_video::frame_output::software_renderer;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc;

/// Left eye, right eye and bottom screen.
const PICTURES: [PAddr; 3] = [PAddr(0x1800_0000), PAddr(0x1808_0000), PAddr(0x1810_0000)];
const LENGTHS: [u32; 3] = [400, 400, 320];
type Rgb = [u8; 3];

/// A folder, gone at the end.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// The fields go in this order.
struct Bench {
    renderer: VulkanRenderer,
    memory: Arc<GuestMemory>,
    source: FrameSource,
    folder: Folder,
    _alone: parking_lot::MutexGuard<'static, ()>,
}
/// Something else at each pixel, and more blue on each screen.
fn detailed(screen: usize, x: u32, y: u32) -> Rgb {
    [(x * 7 + y * 3) as u8, ((y * 5) ^ x) as u8, 40 + 80 * screen as u8]
}
/// Without edges.
fn smooth(screen: usize, x: u32, y: u32) -> Rgb {
    [(x / 2) as u8, y as u8, 40 + 80 * screen as u8]
}
fn quiet(settings: Settings) -> Arc<Settings> {
    Arc::new(Settings { stand_in_shaders: StandInShaders::Off, use_disk_shader_cache: false, ..settings })
}
fn sharp() -> Settings {
    Settings { filter_mode: false, ..Default::default() }
}
impl Bench {
    fn new(settings: Settings) -> Option<Self> {
        Self::with_window(settings, None)
    }
    fn with_window(settings: Settings, window: Option<NativeWindow>) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let alone = ONE_BLIT_HELPER.lock();
        let device = kept_device()?;
        let name = format!("cal3ds-renderer-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let folder = Folder(std::env::temp_dir().join(name));
        std::fs::create_dir_all(&folder.0).unwrap();
        let memory = GuestMemory::new(false).unwrap();
        let parts = VulkanParts {
            memory: memory.clone(),
            settings: quiet(settings),
            pacing: Arc::default(),
            liveness: Arc::default(),
            dirs: Arc::new(UserDirs::new(folder.0.clone())),
            title_id: 1,
            window,
            driver: None,
        };
        // Only one of its own can show anything in a window.
        let renderer = match parts.window {
            Some(_) => VulkanRenderer::new(parts),
            None => VulkanRenderer::with_device(device, parts),
        };
        let renderer = renderer.unwrap();
        let mut screens = [FramebufferConfig::default(); 2];
        for (config, length) in screens.iter_mut().zip([400, 320]) {
            config.set_width(240);
            config.set_height(length);
            config.set_stride(240 * 4);
        }
        screens[0].set_address_left1(PICTURES[0]);
        screens[1].set_address_left1(PICTURES[2]);
        let source = FrameSource { screens, lcd: LcdRegs::default(), vblank: 1 };
        let mut bench = Self { renderer, memory, source, folder, _alone: alone };
        bench.put(detailed);
        Some(bench)
    }
    /// The console keeps its pictures turned: a row of memory goes up the screen.
    fn put(&mut self, picture: impl Fn(usize, u32, u32) -> Rgb) {
        for (screen, (addr, length)) in PICTURES.into_iter().zip(LENGTHS).enumerate() {
            let pixel = |at: u32| {
                let [r, g, b] = picture(screen, at / 240, 239 - at % 240);
                [255, b, g, r]
            };
            let bytes: Vec<u8> = (0..length * 240).flat_map(pixel).collect();
            self.renderer.rasterizer().invalidate(addr, bytes.len() as u32);
            assert!(self.memory.write_phys(addr, &bytes));
        }
    }
    fn two_eyes(&mut self) {
        self.source.screens[0].set_address_right1(PICTURES[1]);
        self.source.screens[0].set_address_right2(PICTURES[1]);
    }
    fn set(&mut self, settings: Settings) {
        self.renderer.apply_settings(&quiet(settings));
    }
    fn layout(&self, width: u32, height: u32) -> FramebufferLayout {
        FramebufferLayout::from_settings(Display::Primary, width, height, false, &self.renderer.settings)
    }
    fn shot_of(&mut self, layout: &FramebufferLayout) -> Screenshot {
        let source = self.source;
        self.renderer.prepare_screens(&source);
        self.renderer.capture(layout).unwrap()
    }
    fn shot(&mut self, width: u32, height: u32) -> Screenshot {
        self.shot_of(&self.layout(width, height))
    }
    /// The painter for a GPU that indexes arrays of samplers by a value, or for one that does not.
    fn use_variant(&mut self, indexed: bool) -> bool {
        let gfx = &mut self.renderer.rasterizer.runtime.gfx;
        if indexed && !gfx.device.features.dynamic_image_index {
            return false;
        }
        gfx.finish();
        self.renderer.painter = Painter::new(gfx, vk::Format::R8G8B8A8_UNORM, indexed);
        self.renderer.load_shaders();
        true
    }
    fn add_shader(&self, name: &str, text: &str) {
        let path = self.renderer.dirs.path(UserPath::Shader).join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        assert!(self.folder.0.exists());
    }
    fn finish(self) {
        drop(self);
        assert_no_misuse();
    }
}
fn at(shot: &Screenshot, x: u32, y: u32) -> Rgb {
    let at = (y * shot.width + x) as usize * 4;
    assert_eq!(shot.rgba[at + 3], 255);
    shot.rgba[at..at + 3].try_into().unwrap()
}
fn near(found: Rgb, wanted: Rgb, by: u8) -> bool {
    found.iter().zip(wanted).all(|(found, wanted)| found.abs_diff(wanted) <= by)
}
/// 400x480 of the usual layout.
fn both_screens(x: u32, y: u32, picture: impl Fn(usize, u32, u32) -> Rgb) -> Rgb {
    match (x, y) {
        (_, 0..240) => picture(0, x, y),
        (40..360, _) => picture(2, x - 40, y - 240),
        _ => [0; 3],
    }
}
fn check(shot: &Screenshot, by: u8, wanted: impl Fn(u32, u32) -> Rgb) {
    for (x, y) in (0..shot.height).flat_map(|y| (0..shot.width).map(move |x| (x, y))) {
        let (found, wanted) = (at(shot, x, y), wanted(x, y));
        assert!(near(found, wanted, by), "{x} {y}: {found:?} for {wanted:?}");
    }
}

#[test]
fn screens_at_their_own_size() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    for indexed in [false, true] {
        if !bench.use_variant(indexed) {
            continue;
        }
        bench.set(sharp());
        let shot = bench.shot(400, 480);
        assert_eq!((shot.width, shot.height), (400, 480));
        check(&shot, 0, |x, y| both_screens(x, y, detailed));

        bench.set(Settings { upright_screen: true, ..sharp() });
        let upright = bench.shot(480, 400);
        check(&upright, 0, |x, y| at(&shot, 399 - y, x));
    }

    // The second implementation. As in the C++ it reads one pixel past where the picture is, so each screen is a row lower.
    bench.set(sharp());
    let mut software = software_renderer(bench.memory.clone(), &quiet(sharp()));
    let pica = PicaCore::new(bench.memory.clone());
    software.present(&bench.memory, &pica.state, &bench.source);
    let (send, shot) = mpsc::channel();
    software.screenshot(400, 480, Box::new(move |shot| send.send(shot).unwrap()));
    let (software, shot) = (shot.recv().unwrap(), bench.shot(400, 480));
    for (x, y) in (0..480).filter(|y| y % 240 != 0).flat_map(|y| (0..400).map(move |x| (x, y))) {
        assert_eq!(at(&software, x, y), at(&shot, x, y - 1), "{x} {y}");
    }
    bench.finish();
}

#[test]
fn frames_for_a_turned_display() {
    let Some(mut bench) = Bench::new(Settings { bg_red: 1.0, ..sharp() }) else { return };
    bench.renderer.set_cursor(Some([100.0, 50.0]));
    let upright = bench.shot(400, 480);
    assert_eq!(at(&upright, 10, 300), [255, 0, 0]);
    let layout = bench.layout(400, 480);
    for rotation in 1..4 {
        let (width, height) = if rotation == 2 { (400, 480) } else { (480, 400) };
        let turned = bench.renderer.capture_turned(&layout, width, height, rotation).unwrap();
        check(&turned, 0, |x, y| match rotation {
            1 => at(&upright, y, 479 - x),
            2 => at(&upright, 399 - x, 479 - y),
            _ => at(&upright, 399 - y, x),
        });
    }
    bench.finish();
}

#[test]
fn the_cursor_inverts_what_is_below() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    let plain = bench.shot(400, 480);
    bench.renderer.set_cursor(Some([160.0, 120.0]));
    let shot = bench.shot(400, 480);
    // 8 pixels long and 1.6 wide, and twice inverted where the bars meet.
    for (x, y) in [(202, 360), (197, 359), (200, 363), (199, 356)] {
        assert!(near(at(&shot, x, y), at(&plain, x, y).map(|value| 255 - value), 1), "{x} {y}");
    }
    let changed = (0..480 * 400).filter(|at| plain.rgba[at * 4..][..4] != shot.rgba[at * 4..][..4]).count();
    assert!((8..=32).contains(&changed), "{changed}");
    bench.finish();
}

#[test]
fn larger_screens() {
    use ScreenUpscaling::*;
    let base = Settings { screen_upscaling_bottom: true, ..Default::default() };
    let Some(mut bench) = Bench::new(base.clone()) else { return };
    let bars = |screen: usize, x: u32, y: u32| {
        if (x / 8 + y / 8).is_multiple_of(2) { [220; 3] } else { [30, 30, screen as u8] }
    };
    let mut shots: Vec<Vec<Screenshot>> = Vec::new();
    for indexed in [false, true] {
        if !bench.use_variant(indexed) {
            continue;
        }
        let mut of_variant = Vec::new();
        for screen_upscaling in [Filter, Sgsr1, Sgsr1Edge, Light, Cubic] {
            bench.set(Settings { screen_upscaling, ..base.clone() });
            // Every way to enlarge keeps what has no edges as it is, and in its place.
            bench.put(smooth);
            let shot = bench.shot(1200, 1440);
            for (x, y) in (6..714).step_by(5).flat_map(|y| (6..1194).step_by(7).map(move |x| (x, y))) {
                let wanted = smooth(0, x / 3, y / 3);
                assert!(
                    near(at(&shot, x, y), wanted, 3),
                    "{screen_upscaling:?} {x} {y}: {:?} for {wanted:?}",
                    at(&shot, x, y)
                );
            }
            bench.put(bars);
            of_variant.push(bench.shot(1200, 1440));
        }
        // And each has its own way with edges, on both screens.
        for (k, a) in of_variant.iter().enumerate() {
            for b in &of_variant[..k] {
                let half = a.rgba.len() / 2;
                assert!(a.rgba[..half] != b.rgba[..half] && a.rgba[half..] != b.rgba[half..], "{k}");
            }
        }
        shots.push(of_variant);
    }
    if let [plain, indexed] = &shots[..] {
        assert!(plain == indexed);
    }
    bench.finish();
}

#[test]
fn smaller_screens_are_averaged() {
    let Some(mut bench) = Bench::new(Settings { screen_supersampling: true, ..sharp() }) else { return };
    for indexed in [false, true] {
        if !bench.use_variant(indexed) {
            continue;
        }
        let mut layout = bench.layout(400, 480);
        (layout.width, layout.height) = (200, 240);
        layout.top = Some(Rect { left: 0, top: 0, right: 200, bottom: 120 });
        layout.bottom = Some(Rect { left: 20, top: 120, right: 180, bottom: 240 });
        let shot = bench.shot_of(&layout);
        check(&shot, 2, |x, y| {
            let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| both_screens(2 * x + i, 2 * y + j, detailed));
            std::array::from_fn(|k| (four.iter().map(|pixel| u32::from(pixel[k])).sum::<u32>() / 4) as u8)
        });
    }
    bench.finish();
}

#[test]
fn a_screen_in_two_sizes() {
    let Some(mut bench) = Bench::new(Settings { screen_supersampling: true, ..sharp() }) else { return };
    // Larger and unfiltered, and at half its size below: only that one is averaged.
    let mut layout = bench.layout(400, 480);
    (layout.width, layout.height) = (800, 600);
    layout.top = Some(Rect { left: 0, top: 0, right: 800, bottom: 480 });
    layout.bottom = None;
    layout.additional = Some((Rect { left: 0, top: 480, right: 200, bottom: 600 }, false));
    let shot = bench.shot_of(&layout);
    check(&shot, 2, |x, y| match (x, y) {
        (_, 0..480) => detailed(0, x / 2, y / 2),
        (0..200, _) => {
            let (x, y) = (2 * x, 2 * (y - 480));
            let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| detailed(0, x + i, y + j));
            std::array::from_fn(|k| (four.iter().map(|pixel| u32::from(pixel[k])).sum::<u32>() / 4) as u8)
        }
        _ => [0; 3],
    });
    bench.finish();
}

#[test]
fn a_screen_that_lets_the_other_through() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    let mut layout = bench.layout(400, 480);
    layout.bottom = Some(Rect { left: 0, top: 0, right: 320, bottom: 240 });
    layout.bottom_opacity = 0.25;
    let shot = bench.shot_of(&layout);
    check(&shot, 1, |x, y| match (x, y) {
        (_, 240..) => [0; 3],
        (320.., _) => detailed(0, x, y),
        _ => {
            let (top, bottom) = (detailed(0, x, y), detailed(2, x, y));
            std::array::from_fn(|k| (f32::from(top[k]) * 0.75 + f32::from(bottom[k]) * 0.25).round() as u8)
        }
    });
    bench.finish();
}

#[test]
fn pictures_for_two_eyes() {
    use StereoRenderOption::*;
    let Some(mut bench) = Bench::new(sharp()) else { return };
    let mode = |render_3d| Settings { render_3d, render_3d_which_display: StereoWhichDisplay::Both, ..sharp() };
    let blue = |screen: usize| detailed(screen, 0, 0)[2];
    for indexed in [false, true] {
        if !bench.use_variant(indexed) {
            continue;
        }
        bench.source.screens[0].set_address_right1(PAddr(0));
        // A game without 3D has one picture for both.
        bench.set(mode(SideBySide));
        let shot = bench.shot(800, 480);
        assert_eq!([at(&shot, 200, 100)[2], at(&shot, 600, 100)[2]], [blue(0); 2]);

        bench.two_eyes();
        let shot = bench.shot(800, 480);
        assert_eq!([at(&shot, 200, 100)[2], at(&shot, 600, 100)[2]], [blue(0), blue(1)]);
        bench.set(Settings { swap_eyes_3d: true, ..mode(SideBySideFull) });
        let layout = bench.layout(1600, 480);
        let shot = bench.shot_of(&layout);
        let middle = layout.top.map(|top| (top.left + top.right) / 2).unwrap();
        assert_eq!([at(&shot, middle, 100)[2], at(&shot, middle + layout.width / 2, 100)[2]], [blue(1), blue(0)]);

        // Rows count from the lower edge, as the console's picture does.
        for (which, odd) in [(Interlaced, 0), (ReverseInterlaced, 1)] {
            bench.set(mode(which));
            let shot = bench.shot(400, 480);
            check(&shot, 0, |x, y| {
                both_screens(x, y, |screen, x, y| {
                    let right = screen == 0 && (239 - y) % 2 != odd;
                    detailed(screen + usize::from(right), x, y)
                })
            });
        }

        // The columns of the matrices of Dubois.
        bench.set(mode(Anaglyph));
        let shot = bench.shot(400, 480);
        let left = [[0.437, 0.449, 0.164], [-0.062, -0.062, -0.024], [-0.048, -0.050, -0.017]];
        let right = [[-0.011, -0.032, -0.007], [0.377, 0.761, 0.009], [-0.026, -0.093, 1.234]];
        check(&shot, 1, |x, y| {
            let mix = |l: Rgb, r: Rgb| {
                let dot = |row: [f32; 3], of: Rgb| row.iter().zip(of).map(|(k, v)| k * f32::from(v)).sum::<f32>();
                std::array::from_fn(|k| (dot(left[k], l) + dot(right[k], r)).round().clamp(0.0, 255.0) as u8)
            };
            match (x, y) {
                (_, 0..240) => mix(detailed(0, x, y), detailed(1, x, y)),
                (40..360, _) => mix(detailed(2, x - 40, y - 240), detailed(2, x - 40, y - 240)),
                _ => [0; 3],
            }
        });

        // One eye for a display without 3D.
        bench.set(Settings { mono_render_option: cal3ds_api::settings::MonoRenderOption::RightEye, ..sharp() });
        assert_eq!(at(&bench.shot(400, 480), 100, 100), detailed(1, 100, 100));
    }
    bench.finish();
}

#[test]
fn shaders_of_the_user() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    let inverts = "void main() { SetOutput(float4(1.0 - Sample().rgb, 1.0)); }";
    bench.add_shader("inverts.glsl", inverts);
    bench.add_shader("faulty.glsl", "void main() { SetOutput(nothing); }");
    // Uses all of the interface.
    let all = "
        float4 Shifted() { return SampleOffset(int2(0, 1)); }
        void main() {
            float2 sizes = GetResolution() * GetInvResolution() + GetIResolution() * GetIInvResolution()
                + GetWindowResolution() * GetInvWindowResolution() + GetOResolution() * GetOInvResolution();
            float3 one = lerp(float3(0.0), float3(sizes.x / 4.0), frac(1.5) * 2.0);
            SetOutput(float4(Shifted().r, SampleLocation(GetCoordinates()).g, SampleLayer(layer).b, 1.0) * float4(one, 1.0));
        }";
    bench.add_shader("all.glsl", all);
    bench.add_shader(
        "anaglyph/second.glsl",
        "void main() { SetOutput(float4(SampleLayer(1).b, Sample().b, 0.0, 1.0)); }",
    );
    for indexed in [false, true] {
        if !bench.use_variant(indexed) {
            continue;
        }
        let mut with = |name: &str| {
            bench.set(Settings { pp_shader_name: name.into(), ..sharp() });
            bench.renderer.load_shaders();
            let shot = bench.shot(400, 480);
            (bench.renderer.painter.custom(), shot)
        };
        let (custom, shot) = with("inverts");
        assert_eq!(custom, [true, false]);
        // The part beside the screens is the background still.
        check(&shot, 0, |x, y| match (x, y) {
            (0..40 | 360.., 240..) => [0; 3],
            _ => both_screens(x, y, detailed).map(|value| 255 - value),
        });
        for name in ["faulty", "there is none", "None (builtin)", ""] {
            let (custom, shot) = with(name);
            assert_eq!(custom, [false; 2], "{name}");
            check(&shot, 0, |x, y| both_screens(x, y, detailed));
        }
        let (custom, shot) = with("all");
        assert_eq!(custom, [true, false]);
        for (x, y) in [(5, 5), (200, 100), (100, 300)] {
            let ([_, g, b], [r, ..]) = (both_screens(x, y, detailed), both_screens(x + 1, y, detailed));
            assert!(near(at(&shot, x, y), [r, g, b], 1), "{x} {y}: {:?} for {:?}", at(&shot, x, y), [r, g, b]);
        }

        bench.two_eyes();
        bench.set(Settings {
            anaglyph_shader_name: "second".into(),
            render_3d: StereoRenderOption::Anaglyph,
            render_3d_which_display: StereoWhichDisplay::Both,
            ..sharp()
        });
        bench.renderer.load_shaders();
        assert_eq!(at(&bench.shot(400, 480), 50, 50), [detailed(1, 0, 0)[2], detailed(0, 0, 0)[2], 0]);
    }

    // One that is being written is taken anew when it is asked for.
    bench.set(Settings { pp_shader_name: "inverts".into(), ..sharp() });
    bench.renderer.load_shaders();
    bench.add_shader("inverts.glsl", "void main() { SetOutput(float4(0.0, 1.0, 0.0, 1.0)); }");
    bench.renderer.load_shaders();
    assert_eq!(at(&bench.shot(400, 480), 50, 50), [0, 255, 0]);
    bench.finish();
}

#[test]
fn colours_and_pictures_that_nobody_has() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    bench.source.lcd.color_fill_bottom_mut().set_raw(0x100_0000 | 0x33_2211);
    // Before there was a picture there is nothing to fill, as in the C++.
    bench.source.lcd.color_fill_top_mut().set_raw(0x100_0000 | 0x00_00FF);
    let _ = bench.shot(400, 480);
    bench.source.lcd = LcdRegs::default();
    let _ = bench.shot(400, 480);
    bench.source.lcd.color_fill_bottom_mut().set_raw(0x100_0000 | 0x33_2211);
    let shot = bench.shot(400, 480);
    assert_eq!((at(&shot, 41, 241), at(&shot, 7, 9)), ([0x11, 0x22, 0x33], detailed(0, 7, 9)));

    // An address without memory, a format that there is not, and no size.
    bench.source.lcd = LcdRegs::default();
    bench.source.screens[0].set_address_left1(PAddr(0x0100_0000));
    bench.source.screens[1].set_color_format(cal3ds_pica::regs::PixelFormat(7));
    check(&bench.shot(400, 480), 0, |_, _| [0; 3]);
    bench.source.screens = Default::default();
    check(&bench.shot(400, 480), 0, |_, _| [0; 3]);
    bench.finish();
}

#[test]
fn frames_screenshots_and_videos() {
    let Some(mut bench) = Bench::new(sharp()) else { return };
    let pica = PicaCore::new(bench.memory.clone());
    let (send, frames) = mpsc::channel();
    bench.renderer.set_frame_sink(Some(Box::new(move |frame| send.send(frame).unwrap())));
    let times = EmulationTimes::default();
    for vblank in 1..=3 {
        bench.source.vblank = vblank;
        bench.renderer.present(&bench.memory, &pica.state, &bench.source);
        bench.renderer.end_frame(vblank, &times);
        let frame = frames.try_recv().unwrap();
        assert_eq!((frame.width, frame.height), (400, 480));
        check(&frame, 0, |x, y| both_screens(x, y, detailed));
    }
    // A frame that is only shown again, as for a screenshot, is not one more of the video.
    bench.renderer.redraw(Display::Primary);
    assert!(frames.try_recv().is_err());
    bench.renderer.set_frame_sink(None);
    bench.renderer.present(&bench.memory, &pica.state, &bench.source);
    assert!(frames.try_recv().is_err());

    // With the frame that is shown, once.
    let (send, shots) = mpsc::channel();
    bench.renderer.screenshot(800, 960, Box::new(move |shot| send.send(shot).unwrap()));
    assert!(shots.try_recv().is_err());
    bench.renderer.redraw(Display::Primary);
    let shot = shots.try_recv().unwrap();
    assert_eq!((shot.width, shot.height), (800, 960));
    check(&shot, 0, |x, y| both_screens(x / 2, y / 2, detailed));
    bench.renderer.redraw(Display::Primary);
    assert!(shots.try_recv().is_err());
    bench.renderer.wait_idle();
    bench.finish();
}

#[cfg(windows)]
#[test]
fn windows_show_the_screens() {
    use std::ffi::{c_char, c_void};
    use std::ptr::{NonNull, null, null_mut};
    #[link(name = "user32")]
    unsafe extern "system" {
        #[rustfmt::skip]
        fn CreateWindowExA(
            extended: u32,
            class: *const c_char,
            title: *const c_char,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            data: *const c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
    }
    let window = || {
        // SAFETY: a hidden window of a class that Windows brings along, used and destroyed on this thread.
        unsafe {
            let (class, none) = (c"STATIC".as_ptr(), null_mut());
            let handle = CreateWindowExA(0, class, class, 0x8000_0000, 0, 0, 400, 480, none, none, none, null());
            NativeWindow::new(NonNull::new(handle).unwrap(), |handle| {
                DestroyWindow(handle.as_ptr());
            })
        }
    };
    let settings = Settings { renderer_debug: true, use_skip_duplicate_frames: true, ..sharp() };
    let Some(mut bench) = Bench::with_window(settings.clone(), Some(window())) else { return };
    let pica = PicaCore::new(bench.memory.clone());
    let mut show = |renderer: &mut VulkanRenderer, vblanks: std::ops::Range<u64>| {
        for vblank in vblanks {
            bench.source.vblank = vblank;
            renderer.pacing.game_frames.store(vblank as _, Relaxed);
            renderer.present(&bench.memory, &pica.state, &bench.source);
            renderer.end_frame(vblank, &EmulationTimes::default());
        }
    };
    let renderer = &mut bench.renderer;
    renderer.resize(Display::Primary, 400, 480, false);
    show(renderer, 1..20);
    assert_eq!(renderer.shown_game_frame, Some(19));

    // The same frame of the game again is left out, unless the window asks.
    let source = renderer.source.unwrap();
    assert!(!renderer.compose(&source, &[Display::Primary], false));
    assert!(renderer.compose(&source, &[Display::Primary], true));

    // A second window, which then hides, and one in the place of the first.
    renderer.set_window(Display::Secondary, Some(window()));
    renderer.resize(Display::Secondary, 400, 480, false);
    show(renderer, 20..40);
    assert!(renderer.windows[1].is_some());
    renderer.set_visible(Display::Secondary, false);
    renderer.set_window(Display::Primary, Some(window()));
    show(renderer, 40..60);
    renderer.set_window(Display::Primary, None);
    show(renderer, 60..70);
    renderer.set_window(Display::Primary, Some(window()));
    renderer.apply_settings(&quiet(Settings { use_vsync: false, swap_screen: true, ..settings }));
    show(renderer, 70..90);
    // Long enough for a report in the log.
    show(renderer, 90..400);
    let (send, shots) = mpsc::channel();
    renderer.screenshot(400, 480, Box::new(move |shot| send.send(shot).unwrap()));
    renderer.redraw(Display::Primary);
    // Whatever the format of the windows is.
    assert_eq!(at(&shots.try_recv().unwrap(), 60, 20), detailed(2, 20, 20));
    renderer.wait_idle();
    bench.finish();
}

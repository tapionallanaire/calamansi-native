//! presentation backends

/// Startup overrides for the upstream renderer's environment switches. None
/// installed keeps the desktop environment behavior; Android supplies a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RendererOptions {
    /// None lets the renderer choose for the device, true forces GPU, false CPU.
    pub gpu_shaders: Option<bool>,
    pub translate_shaders: bool,
    pub cpu_shader_jit: bool,
    pub wait_for_shaders: bool,
    pub generic_shaders: bool,
    pub depth_blits: bool,
    pub float_depth: bool,
    pub static_blend: bool,
    /// Sub-allocate HD picture memory from pooled blocks and a persistent staging buffer.
    pub pooled_uploads: bool,
    /// Defer an HD picture that would exceed the per-frame upload byte budget.
    pub upload_size_budget: bool,
    /// Copy HD pictures into staging memory on the pack worker threads.
    pub threaded_picture_copy: bool,
    /// Block-wise ETC1 decode and pack lookups that skip work when the pack cannot match.
    pub fast_texture_decode: bool,
    /// Look textures up in the HD pack on a thread of its own.
    pub async_pack_lookup: bool,
    /// Compile the CPU vertex programs earlier sessions used at launch.
    pub warm_vertex_programs: bool,
    /// Create the GPU pipelines earlier sessions used at launch.
    pub warm_pipelines: bool,
    /// Shade a command list's draws on other threads, ahead of the walk that draws them.
    pub shade_ahead: bool,
    /// Hand the presenter pictures frame generation can copy.
    pub frame_generation: bool,
}
impl RendererOptions {
    /// What a renderer with no options installed takes from the environment, so
    /// that a shader precompile makes the pipelines of a run set up by it.
    pub fn from_environment() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some();
        let on = |name: &str| std::env::var_os(name).is_none_or(|value| value != "0");
        Self {
            gpu_shaders: gpu_shaders_asked(),
            translate_shaders: !set("ZAKURO_INTERPRET_SHADERS"),
            cpu_shader_jit: on("ZAKURO_SHADER_JIT"),
            wait_for_shaders: set("ZAKURO_WAIT_FOR_SHADERS"),
            generic_shaders: set("ZAKURO_GENERIC_SHADERS"),
            depth_blits: on("ZAKURO_DEPTH_BLITS"),
            float_depth: set("ZAKURO_FLOAT_DEPTH"),
            static_blend: set("ZAKURO_STATIC_BLEND"),
            pooled_uploads: true,
            upload_size_budget: true,
            threaded_picture_copy: true,
            fast_texture_decode: true,
            async_pack_lookup: true,
            warm_vertex_programs: true,
            warm_pipelines: true,
            shade_ahead: on("ZAKURO_SHADE_AHEAD"),
            frame_generation: false,
        }
    }
    fn encode(self) -> u32 {
        let placement = match self.gpu_shaders { None => 0, Some(false) => 1, Some(true) => 2 };
        (1 << 31) | placement | ((self.translate_shaders as u32) << 2)
            | ((self.cpu_shader_jit as u32) << 3) | ((self.wait_for_shaders as u32) << 4)
            | ((self.generic_shaders as u32) << 5) | ((self.depth_blits as u32) << 6)
            | ((self.float_depth as u32) << 7) | ((self.static_blend as u32) << 8)
            | ((self.pooled_uploads as u32) << 9) | ((self.upload_size_budget as u32) << 10)
            | ((self.threaded_picture_copy as u32) << 11) | ((self.fast_texture_decode as u32) << 12)
            | ((self.async_pack_lookup as u32) << 13) | ((self.warm_vertex_programs as u32) << 14)
            | ((self.warm_pipelines as u32) << 15) | ((self.shade_ahead as u32) << 16)
            | ((self.frame_generation as u32) << 17)
    }
    fn decode(bits: u32) -> Option<Self> {
        if bits & (1 << 31) == 0 { return None; }
        Some(Self {
            gpu_shaders: match bits & 3 { 1 => Some(false), 2 => Some(true), _ => None },
            translate_shaders: bits & (1 << 2) != 0, cpu_shader_jit: bits & (1 << 3) != 0,
            wait_for_shaders: bits & (1 << 4) != 0, generic_shaders: bits & (1 << 5) != 0,
            depth_blits: bits & (1 << 6) != 0, float_depth: bits & (1 << 7) != 0,
            static_blend: bits & (1 << 8) != 0,
            pooled_uploads: bits & (1 << 9) != 0, upload_size_budget: bits & (1 << 10) != 0,
            threaded_picture_copy: bits & (1 << 11) != 0, fast_texture_decode: bits & (1 << 12) != 0,
            async_pack_lookup: bits & (1 << 13) != 0, warm_vertex_programs: bits & (1 << 14) != 0,
            warm_pipelines: bits & (1 << 15) != 0, shade_ahead: bits & (1 << 16) != 0,
            frame_generation: bits & (1 << 17) != 0,
        })
    }
}
static RENDERER_OPTIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Install before constructing devices/renderers and after destroying the old session.
pub fn set_renderer_options(options: RendererOptions) {
    RENDERER_OPTIONS.store(options.encode(), std::sync::atomic::Ordering::Release);
}
pub(crate) fn renderer_options() -> Option<RendererOptions> {
    RendererOptions::decode(RENDERER_OPTIONS.load(std::sync::atomic::Ordering::Acquire))
}

/// Where the environment has vertices shaded: ZAKURO_CPU_SHADERS on the CPU,
/// ZAKURO_GPU_SHADERS on the GPU unless it is 0, neither what suits the device.
pub(crate) fn gpu_shaders_asked() -> Option<bool> {
    if std::env::var_os("ZAKURO_CPU_SHADERS").is_some() {
        return Some(false);
    }
    std::env::var_os("ZAKURO_GPU_SHADERS").filter(|value| value != "0").map(|_| true)
}

static FRAME_GENERATION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Has the renderer hand the presenter upright pictures frame generation can copy, from the next one on.
pub fn set_frame_generation_wanted(wanted: bool) {
    FRAME_GENERATION.store(wanted, std::sync::atomic::Ordering::Relaxed);
}
pub(crate) fn frame_generation_wanted() -> bool {
    FRAME_GENERATION.load(std::sync::atomic::Ordering::Relaxed) || renderer_options().is_some_and(|options| options.frame_generation)
}

#[cfg(feature = "opengl")]
pub mod gl;
#[cfg(feature = "vulkan")]
pub mod vulkan;
#[cfg(feature = "vulkan")]
mod vulkan_overlay;
#[cfg(feature = "vulkan")]
pub mod framegen;
#[cfg(feature = "vulkan")]
mod dxbc;
#[cfg(feature = "vulkan")]
mod lossless;
#[cfg(feature = "vulkan")]
mod lsfg;

/// one screen's pixels, already converted to straight RGBA8, or where they are on the GPU, for a presenter sharing the renderer's device
pub struct ScreenImage<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a [u8],
    pub gpu: Option<GpuScreen>,
}

impl ScreenImage<'_> {
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || (self.pixels.is_empty() && self.gpu.is_none())
    }
}

/// a screen's picture upright in one of the renderer's images,
/// the Vulkan presenter draws straight from it when both share a device
#[derive(Clone, Copy)]
pub struct GpuScreen {
    #[cfg(feature = "vulkan")]
    pub(crate) view: ash::vk::ImageView,
    #[cfg(feature = "vulkan")]
    pub(crate) image: ash::vk::Image,
    /// the layout the image is in while the presenter has it.
    #[cfg(feature = "vulkan")]
    pub(crate) layout: ash::vk::ImageLayout,
    /// the same place as `area`, in pixels, and the batch that drew the picture.
    pub(crate) rect: [u32; 4],
    pub(crate) batch: u64,
    /// where the screen's pixels lie in the image as texture coords, the corner and the size,
    /// then the corners inset by half a texel, filtering stays inside those
    pub(crate) area: [f32; 4],
    pub(crate) bounds: [f32; 4],
    /// the image holds the screen turned a quarter and flipped, the way a surface holds it, and
    /// area and bounds are in its coordinates: the presenter turns its texture coordinates
    /// (u, v) into (1 - v, 1 - u), see present.vert.
    pub(crate) transposed: bool,
}

impl GpuScreen {
    /// which picture this is: the same image, rect and batch mean the same pixels, so a present
    /// showing nothing else new only repeats the last one.
    pub fn picture_key(&self) -> (u64, [u32; 4], u64) {
        #[cfg(feature = "vulkan")]
        let image = ash::vk::Handle::as_raw(self.view);
        #[cfg(not(feature = "vulkan"))]
        let image = 0;
        (image, self.rect, self.batch)
    }
}

/// what's drawn over the screens, a UI, as textured triangles in window pixels
#[derive(Default)]
pub struct Overlay {
    /// textures to make or change before drawing
    pub textures: Vec<OverlayTexture>,
    pub meshes: Vec<OverlayMesh>,
    /// textures that go away once this frame is drawn
    pub free: Vec<u64>,
}

impl Overlay {
    /// the same drawing for one of several frames in a row: the first makes the textures, the last frees.
    #[cfg(feature = "vulkan")]
    fn part(&self, first: bool, last: bool) -> Overlay {
        Overlay {
            textures: if first { self.textures.clone() } else { Vec::new() },
            meshes: self.meshes.clone(),
            free: if last { self.free.clone() } else { Vec::new() },
        }
    }
}

/// pixels for a texture of the overlay
#[derive(Clone)]
pub struct OverlayTexture {
    pub id: u64,
    /// where the pixels go in a texture that exists, none to make it fresh at this size
    pub offset: Option<[u32; 2]>,
    pub size: [u32; 2],
    /// RGBA, premultiplied by alpha, in sRGB
    pub pixels: Vec<u8>,
    /// filtered when scaled, instead of nearest
    pub linear: bool,
}

/// one corner of an overlay triangle
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct OverlayVertex {
    /// window pixels from the top left
    pub position: [f32; 2],
    pub uv: [f32; 2],
    /// premultiplied sRGB
    pub color: [u8; 4],
}

/// triangles of the overlay sharing a texture and a clip
#[derive(Clone)]
pub struct OverlayMesh {
    pub texture: u64,
    /// the part of the window they may draw in, left, top, right, bottom
    pub clip: [u32; 4],
    pub vertices: Vec<OverlayVertex>,
    pub indices: Vec<u32>,
}

/// where a screen goes in the window, in pixels from the top left
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// how the screens are arranged in the window
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenLayout {
    /// the top screen over the bottom one, like on the console
    #[default]
    Stacked,
    /// next to each other, the top screen on the left
    SideBySide,
    /// the top screen alone
    TopOnly,
    /// the bottom screen alone
    BottomOnly,
    /// the top screen big and the bottom one small beside it, where inset puts it: on the left or the right, or under it
    LargeTop { inset: Inset },
    /// the top screen big, and both of them small in a column on its right
    LargeBoth,
    /// the top screen alone, filling the window, with the bottom screen shown
    /// over it where inset puts it while bottom is set (a popup the player
    /// opens to touch it). the bottom screen takes touch only while it shows.
    OneScreen { bottom: bool, inset: Inset },
    /// the top screen filling the window and the bottom screen always over it,
    /// small, where inset puts it, with no veil: both stay in play.
    PictureInPicture { inset: Inset },
    /// each screen as large as it fits in a rectangle of the window: left, top, width and height in ten-thousandths of it
    Custom { top: [u16; 4], bottom: [u16; 4] },
}

/// where the bottom screen goes when it is drawn over the top one, and how big.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inset {
    /// its height as a percentage of the top screen's (its width keeps the
    /// bottom screen's 4:3).
    pub percent: u8,
    pub anchor: Anchor,
}

/// the edge or corner of the top screen the inset touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    /// centred on the lower edge.
    #[default]
    Bottom,
    BottomLeft,
    BottomRight,
    TopLeft,
    TopRight,
}

impl Inset {
    /// the one-screen popup until the player picks another place: big enough
    /// to touch comfortably on a phone, leaving the top screen's edges in view.
    pub const POPUP: Inset = Inset { percent: 75, anchor: Anchor::Bottom };
    /// picture in picture until the player picks another place: a corner,
    /// small enough to leave most of the top screen in view.
    pub const PICTURE: Inset = Inset { percent: 35, anchor: Anchor::BottomRight };
    /// the small screen beside the big one until the player picks another place.
    pub const BESIDE: Inset = Inset { percent: 50, anchor: Anchor::BottomRight };

    /// the bottom screen's size at it, at the console's res
    fn size(self) -> (f32, f32) {
        let share = f32::from(self.percent) / 100.0;
        (320.0 * share, 240.0 * share)
    }

    /// where it goes over a top screen top_w by 240 at the console's
    /// resolution scaled by scale, in that scaled space; a whole number of
    /// the console's pixels when integer is set.
    fn place(self, top_w: f32, scale: f32, integer: bool) -> Viewport {
        let share = f32::from(self.percent) / 100.0 * scale;
        let small = if integer && share >= 1.0 { share.floor() } else { share };
        let (width, height) = (320.0 * small, 240.0 * small);
        let (top_width, top_height) = (top_w * scale, 240.0 * scale);
        let x = match self.anchor {
            Anchor::Bottom => (top_width - width) / 2.0,
            Anchor::BottomLeft | Anchor::TopLeft => 0.0,
            Anchor::BottomRight | Anchor::TopRight => top_width - width,
        };
        let y = match self.anchor {
            Anchor::TopLeft | Anchor::TopRight => 0.0,
            Anchor::Bottom | Anchor::BottomLeft | Anchor::BottomRight => top_height - height,
        };
        Viewport { x: if integer { x.floor() } else { x }, y, width, height }
    }
}

/// the orientation of both screens, north is up
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenOrientation {
    #[default]
    North,
    East,
    South,
    West,
}

impl ScreenOrientation {
    pub fn is_portrait(&self) -> bool {
        *self == Self::East || *self == Self::West
    }

    /// clockwise rotation in degrees
    pub(crate) fn clockwise_angle(&self) -> i32 {
        match self {
            ScreenOrientation::North => 0,
            ScreenOrientation::East => 90,
            ScreenOrientation::South => 180,
            ScreenOrientation::West => 270,
        }
    }
}

/// how the screens' pixels are drawn when scaled to the window
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scaling {
    /// blended between pixels
    #[default]
    Smooth,
    /// every pixel a square of the nearest one
    Pixels,
    /// whole pixels kept sharp and blended only where two meet, so a screen scaled by an odd amount stays crisp w/o stairs
    Sharp,
}

/// how jagged edges in the screens' pictures are smoothed before they are scaled (FXAA)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Edges {
    #[default]
    AsDrawn,
    Fxaa,
    FxaaHigh,
}

/// what the present shaders do with a screen's pixels
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenFilter {
    pub edges: Edges,
    pub scaling: Scaling,
}

impl ScreenFilter {
    /// the number the present shaders know it by: the scaling, and three times the edges
    pub(crate) fn mode(self) -> i32 {
        self.edges as i32 * 3 + self.scaling as i32
    }
}

impl ScreenLayout {
    /// the one-screen layout with its popup at the usual place, open while
    /// bottom is set.
    pub const fn one_screen(bottom: bool) -> Self {
        ScreenLayout::OneScreen { bottom, inset: Inset::POPUP }
    }

    /// the big top screen with the small one where it is until the player picks another place.
    pub const LARGE_TOP: Self = ScreenLayout::LargeTop { inset: Inset::BESIDE };

    /// whether the bottom screen floats over the top one as a popup, which
    /// veils the top screen and goes away at a touch beside it.
    pub fn floats_bottom(self) -> bool {
        matches!(self, ScreenLayout::OneScreen { bottom: true, .. })
    }

    /// the size the screens take up together at the console's res, w/ the top screen top_width wide and gap between them
    fn size(self, top_width: f32, gap: f32) -> (f32, f32) {
        match self {
            ScreenLayout::Stacked => (top_width.max(320.0), 480.0 + gap),
            ScreenLayout::SideBySide => (top_width + gap + 320.0, 240.0),
            ScreenLayout::TopOnly | ScreenLayout::OneScreen { .. } | ScreenLayout::PictureInPicture { .. } => (top_width, 240.0),
            ScreenLayout::BottomOnly => (320.0, 240.0),
            ScreenLayout::LargeTop { inset } => {
                let (width, height) = inset.size();
                match inset.anchor {
                    Anchor::Bottom => (top_width.max(width), 240.0 + gap + height),
                    _ => (top_width + gap + width, 240.0),
                }
            }
            ScreenLayout::LargeBoth => (top_width + gap + COLUMN, 240.0),
            ScreenLayout::Custom { .. } => (top_width, 240.0),
        }
    }
}

/// the top screen's width at the console's res, its own shape
/// a wider one shows a game that a widescreen code makes draw a wider scene into the same 400x240
pub const TOP_WIDTH: f32 = 400.0;

/// how wide the column of small screens is, half the console's bottom screen
const COLUMN: f32 = 160.0;

/// how dark the top screen goes under the one-screen popup, as a black veil's
/// alpha: the popup reads as a window over it (PokeDaisy's dim, 0x99 of 0xFF).
pub(crate) const FLOAT_VEIL: f32 = 0.6;

/// figures out where the screens go in a window, keeping the 3DS's aspect ratio (or the top screen top_w wide),
/// rotating and centering them, scaled by a whole number when integer asks and the window has room, in the order they are drawn
/// a screen that doesn't show has no place
fn arrange((window_width, window_height): (u32, u32), arrangement: ScreenLayout, orientation: ScreenOrientation, top_w: f32, integer: bool, gap: f32) -> Vec<(Viewport, Shown)> {
    if let ScreenLayout::Custom { top, bottom } = arrangement {
        let part = |[x, y, width, height]: [u16; 4]| {
            let of = |share: u16, whole: u32| f32::from(share) / 10_000.0 * whole as f32;
            Viewport { x: of(x, window_width), y: of(y, window_height), width: of(width, window_width), height: of(height, window_height) }
        };
        return vec![(part(top), Shown::Top), (part(bottom), Shown::Bottom)];
    }
    let (layout_width, layout_height) = arrangement.size(top_w, gap);
    let (total_width, total_height) = if matches!(orientation, ScreenOrientation::East | ScreenOrientation::West) {
        (layout_height, layout_width)
    } else {
        (layout_width, layout_height)
    };

    let mut scale = (window_width as f32 / total_width).min(window_height as f32 / total_height);
    if integer && scale >= 1.0 {
        scale = scale.floor();
    }

    // a screen width by 240 at the console's res, at x, y there and at share of the big one's scale,
    // a whole number of it when the screens are scaled by whole numbers. what that leaves over goes where (right, down) say
    let small = |width: f32, x: f32, y: f32, share: f32, (right, down): (f32, f32)| {
        let exact = share * scale;
        let kept = if integer && exact >= 1.0 { exact.floor() } else { exact };
        let place = |at: f32, room: f32, side: f32| {
            let at = at * scale + room * (exact - kept) * side;
            if integer { at.floor() } else { at }
        };
        Viewport { x: place(x, width, right), y: place(y, 240.0, down), width: width * kept, height: 240.0 * kept }
    };
    let whole = |width: f32, x: f32, y: f32| Viewport { x: x * scale, y: y * scale, width: width * scale, height: 240.0 * scale };
    let places = match arrangement {
        // the narrower screen is centered over or under the other one
        ScreenLayout::Stacked => vec![
            (whole(top_w, 0.0, 0.0), Shown::Top),
            (whole(320.0, (layout_width - 320.0) / 2.0, 240.0 + gap), Shown::Bottom),
        ],
        ScreenLayout::SideBySide => vec![(whole(top_w, 0.0, 0.0), Shown::Top), (whole(320.0, top_w + gap, 0.0), Shown::Bottom)],
        ScreenLayout::LargeTop { inset } => {
            let share = f32::from(inset.percent) / 100.0;
            let (width, height) = inset.size();
            let (left, below) = (matches!(inset.anchor, Anchor::BottomLeft | Anchor::TopLeft), inset.anchor == Anchor::Bottom);
            let (top_x, x) = match (left, below) {
                (true, _) => (width + gap, 0.0),
                (_, true) => ((layout_width - top_w) / 2.0, (layout_width - width) / 2.0),
                _ => (0.0, top_w + gap),
            };
            let (y, down) = match inset.anchor {
                Anchor::Bottom => (240.0 + gap, 0.0),
                Anchor::TopLeft | Anchor::TopRight => (0.0, 0.0),
                Anchor::BottomLeft | Anchor::BottomRight => (240.0 - height, 1.0),
            };
            let right = if left { 1.0 } else if below { 0.5 } else { 0.0 };
            vec![(whole(top_w, top_x, 0.0), Shown::Top), (small(320.0, x, y, share, (right, down)), Shown::Bottom)]
        }
        ScreenLayout::LargeBoth => {
            let half = COLUMN / 320.0;
            vec![
                (whole(top_w, 0.0, 0.0), Shown::Top),
                (small(top_w, top_w + gap, 0.0, COLUMN / top_w, (0.0, 0.0)), Shown::Top),
                (small(320.0, top_w + gap, 240.0 - 240.0 * half, half, (0.0, 1.0)), Shown::Bottom),
            ]
        }
        ScreenLayout::OneScreen { bottom: true, inset } | ScreenLayout::PictureInPicture { inset } => {
            vec![(whole(top_w, 0.0, 0.0), Shown::Top), (inset.place(top_w, scale, integer), Shown::Bottom)]
        }
        ScreenLayout::TopOnly | ScreenLayout::OneScreen { bottom: false, .. } => vec![(whole(top_w, 0.0, 0.0), Shown::Top)],
        ScreenLayout::BottomOnly => vec![(whole(320.0, 0.0, 0.0), Shown::Bottom)],
        ScreenLayout::Custom { .. } => unreachable!("placed above"),
    };

    let canvas_width = layout_width * scale;
    let canvas_height = layout_height * scale;
    let rotate = |viewport: Viewport| {
        let Viewport { x, y, width, height } = viewport;
        let (x, y, width, height) = match orientation {
            ScreenOrientation::North => (x, y, width, height),
            ScreenOrientation::East => (canvas_height - y - height, x, height, width),
            ScreenOrientation::South => (canvas_width - x - width, canvas_height - y - height, width, height),
            ScreenOrientation::West => (y, canvas_width - x - width, height, width),
        };
        Viewport { x, y, width, height }
    };
    let mut offset_x = (window_width as f32 - total_width * scale) / 2.0;
    let mut offset_y = (window_height as f32 - total_height * scale) / 2.0;
    if integer {
        // whole pixels, or every texel wouldn't get the same size
        offset_x = offset_x.floor();
        offset_y = offset_y.floor();
    }
    let offset = |viewport: Viewport| Viewport {
        x: offset_x + viewport.x,
        y: offset_y + viewport.y,
        ..viewport
    };
    places.into_iter().map(|(viewport, shown)| (offset(rotate(viewport)), shown)).collect()
}

/// how the top screen's two pictures (one per eye) get shown when the title draws in 3D
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StereoMode {
    /// the left eye's picture alone, like w/ the 3D slider down
    #[default]
    Off,
    /// the eyes mixed into red for the left one and cyan for the right, for
    /// glasses of those colors
    Anaglyph,
    /// each eye in its half of the window, for 3D TVs and headsets
    SideBySide,
    /// the same squeezed to half width, a 3D TV stretches it back
    HalfSideBySide,
    /// the eyes on alternate rows of the window, for passive 3D monitors
    Interlaced,
}

/// the 3D a presenter shows
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stereo {
    pub mode: StereoMode,
    /// the right eye's picture where the left one's goes, for cross eyed viewing, glasses worn backwards or rows counted the other way
    pub swap: bool,
}

/// which picture a place in the window shows
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// the top screen, as the left eye sees it
    Top,
    /// the top screen as the right eye sees it
    Right,
    Bottom,
    /// the top screen's two pictures mixed like the stereo mode does
    Both,
}

/// Everything that decides where one display shows the screens. Drawing and the frontend's touch take the places of
/// the same view, so a touch always lands on the picture under it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub arrangement: ScreenLayout,
    /// the orientation of both screens
    pub orientation: ScreenOrientation,
    /// how wide the top screen shows, TOP_WIDTH for the console's shape
    pub top_width: f32,
    /// the screens are scaled by whole numbers
    pub integer: bool,
    pub stereo: Stereo,
    /// the picture fills the display, whatever its shape
    pub stretch: bool,
    /// the screens trade places
    pub swap: bool,
    /// the space between two screens beside each other, in the console's pixels
    pub gap: f32,
    /// in a portrait window the screens go up to its top edge, so that the space left over is in one piece at the
    /// bottom (the touch controls go there)
    pub dock_top: bool,
    /// how solid the screen that lies over the other one is, 0 to 1
    pub opacity: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            arrangement: ScreenLayout::default(),
            orientation: ScreenOrientation::default(),
            top_width: TOP_WIDTH,
            integer: false,
            stereo: Stereo::default(),
            stretch: false,
            swap: false,
            gap: 0.0,
            dock_top: false,
            opacity: 1.0,
        }
    }
}

impl View {
    /// how solid the place at index of those `places` gives is
    pub fn opacity_of(&self, index: usize) -> f32 {
        let over = matches!(self.arrangement, ScreenLayout::PictureInPicture { .. } | ScreenLayout::Custom { .. });
        if over && index % 2 == 1 { self.opacity } else { 1.0 }
    }

    /// the screens a frame draws, where and from which picture, in the order they are drawn. right: the title drew a
    /// picture for the right eye
    pub fn places(&self, window: (u32, u32), right: bool) -> Vec<(Viewport, Shown)> {
        let custom = matches!(self.arrangement, ScreenLayout::Custom { .. });
        let mut places = self.eyes(window, right);
        if self.swap {
            for (viewport, shown) in &mut places {
                *shown = self.traded(viewport, *shown, window.0, right);
            }
        }
        if !self.stretch && (self.swap || custom) {
            for (viewport, shown) in &mut places {
                self.fit(viewport, *shown);
            }
        }
        if self.stretch && !custom {
            fill(&mut places, window);
        }
        if self.dock_top && !custom {
            dock_top(&mut places, window.0, window.1);
        }
        places
    }

    /// the 3D shows when the title drew a picture for the right eye,
    /// side by side shows the left one's twice otherwise so a 3D TV keeps its halves
    fn eyes(&self, (width, height): (u32, u32), right: bool) -> Vec<(Viewport, Shown)> {
        let screens = |window: (u32, u32), eye: Shown| {
            arrange(window, self.arrangement, self.orientation, self.top_width, self.integer && !self.stretch, self.gap)
                .into_iter()
                .map(move |(viewport, shown)| (viewport, if shown == Shown::Top { eye } else { shown }))
        };
        let (first, second) = match (right, self.stereo.swap) {
            (false, _) => (Shown::Top, Shown::Top),
            (true, false) => (Shown::Top, Shown::Right),
            (true, true) => (Shown::Right, Shown::Top),
        };
        match self.stereo.mode {
            StereoMode::Off => screens((width, height), Shown::Top).collect(),
            StereoMode::Anaglyph | StereoMode::Interlaced => screens((width, height), if right { Shown::Both } else { Shown::Top }).collect(),
            StereoMode::SideBySide => {
                // each half a window of its own
                let half = width / 2;
                let moved = |(viewport, shown): (Viewport, Shown)| (Viewport { x: viewport.x + half as f32, ..viewport }, shown);
                screens((half, height), first).chain(screens((half, height), second).map(moved)).collect()
            }
            StereoMode::HalfSideBySide => {
                // the whole window's places, squeezed into each half
                let half = width as f32 / 2.0;
                let squeezed = |by: f32| move |(viewport, shown): (Viewport, Shown)| {
                    (Viewport { x: viewport.x / 2.0 + by, width: viewport.width / 2.0, ..viewport }, shown)
                };
                screens((width, height), first).map(squeezed(0.0)).chain(screens((width, height), second).map(squeezed(half))).collect()
            }
        }
    }

    /// what shows at a place once the screens traded theirs
    fn traded(&self, viewport: &Viewport, shown: Shown, window_width: u32, right: bool) -> Shown {
        match (shown, self.stereo.mode) {
            (Shown::Top | Shown::Right | Shown::Both, _) => Shown::Bottom,
            (Shown::Bottom, StereoMode::Anaglyph | StereoMode::Interlaced) if right => Shown::Both,
            (Shown::Bottom, StereoMode::SideBySide | StereoMode::HalfSideBySide) if right => {
                let second = viewport.x + viewport.width / 2.0 >= window_width as f32 / 2.0;
                if second ^ self.stereo.swap { Shown::Right } else { Shown::Top }
            }
            (Shown::Bottom, _) => Shown::Top,
        }
    }

    /// makes a place as large as the screen it shows fits in it, in the middle
    fn fit(&self, viewport: &mut Viewport, shown: Shown) {
        let source_width = if shown == Shown::Bottom { 320.0 } else { self.top_width }
            * if self.stereo.mode == StereoMode::HalfSideBySide { 0.5 } else { 1.0 };
        let mut scale = (viewport.width / source_width).min(viewport.height / 240.0);
        if self.integer && scale >= 1.0 { scale = scale.floor(); }
        let (width, height) = (source_width * scale, 240.0 * scale);
        viewport.x += (viewport.width - width) / 2.0;
        viewport.y += (viewport.height - height) / 2.0;
        if self.integer { viewport.x = viewport.x.floor(); viewport.y = viewport.y.floor(); }
        viewport.width = width;
        viewport.height = height;
    }
}

/// stretches the rectangle around all places over the window
fn fill(places: &mut [(Viewport, Shown)], (window_width, window_height): (u32, u32)) {
    let left = places.iter().map(|(v, _)| v.x).fold(f32::INFINITY, f32::min);
    let top = places.iter().map(|(v, _)| v.y).fold(f32::INFINITY, f32::min);
    let right = places.iter().map(|(v, _)| v.x + v.width).fold(0.0, f32::max);
    let bottom = places.iter().map(|(v, _)| v.y + v.height).fold(0.0, f32::max);
    let span_x = (right - left).max(1.0);
    let span_y = (bottom - top).max(1.0);
    for (viewport, _) in places {
        let end_x = (viewport.x + viewport.width - left) / span_x * window_width as f32;
        let end_y = (viewport.y + viewport.height - top) / span_y * window_height as f32;
        viewport.x = (viewport.x - left) / span_x * window_width as f32;
        viewport.y = (viewport.y - top) / span_y * window_height as f32;
        viewport.width = end_x - viewport.x;
        viewport.height = end_y - viewport.y;
    }
}

/// in a portrait window, moves the screens up to the window's top edge. a landscape window is left as it is
fn dock_top(places: &mut [(Viewport, Shown)], window_width: u32, window_height: u32) {
    if window_height <= window_width {
        return;
    }
    let top = places.iter().map(|(v, _)| v.y).fold(f32::INFINITY, f32::min);
    if top.is_finite() && top > 0.0 {
        for (v, _) in places {
            v.y -= top;
        }
    }
}

/// a piece of the bottom screen drawn over the top one, as a button of its
/// own: where it is cut from, in the bottom screen's pixels (x, y, width,
/// height of its 320x240), and where it goes, as shares of the top screen's
/// place (x, y, width, height). touching it touches the same spot of the piece
/// on the bottom screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    pub source: [f32; 4],
    pub place: [f32; 4],
}

impl Panel {
    /// where it goes in the window, over a top screen placed at top.
    pub fn viewport(&self, top: Viewport) -> Viewport {
        let [x, y, width, height] = self.place;
        Viewport { x: top.x + x * top.width, y: top.y + y * top.height, width: width * top.width, height: height * top.height }
    }

    /// the piece as shares of the bottom screen, left, top, right, bottom.
    pub fn source_rect(&self) -> [f32; 4] {
        let [x, y, width, height] = self.source;
        [x / 320.0, y / 240.0, (x + width) / 320.0, (y + height) / 240.0]
    }
}

/// the bottom screen's pixel a window point over one of the panels touches,
/// the last drawn (the topmost) first. top is where the top screen is drawn.
pub fn panel_touch(top: Viewport, panels: &[Panel], x: f32, y: f32) -> Option<(u16, u16)> {
    panels.iter().rev().find_map(|panel| {
        let place = panel.viewport(top);
        let (u, v) = ((x - place.x) / place.width, (y - place.y) / place.height);
        ((0.0..1.0).contains(&u) && (0.0..1.0).contains(&v)).then(|| {
            let [left, up, width, height] = panel.source;
            (((left + u * width) as u16).min(319), ((up + v * height) as u16).min(239))
        })
    })
}

/// the texture coordinates of part of a screen whose whole lies at area
/// (corner, size, then the inset bounds samples keep within), part given as
/// shares of the upright screen, left, top, right, bottom. a transposed
/// image holds the screen at (1 - v, 1 - u), as the present shader reads it.
#[cfg(any(feature = "vulkan", test))]
pub(crate) fn part_of(area: [f32; 8], transposed: bool, part: [f32; 4]) -> [f32; 8] {
    let [u0, v0, u1, v1] = part;
    let (a0, b0, a1, b1) = if transposed { (1.0 - v1, 1.0 - u1, 1.0 - v0, 1.0 - u0) } else { (u0, v0, u1, v1) };
    let x = area[0] + a0 * area[2];
    let y = area[1] + b0 * area[3];
    let (width, height) = ((a1 - a0) * area[2], (b1 - b0) * area[3]);
    [x, y, width, height, area[4].max(x), area[5].max(y), area[6].min(x + width), area[7].min(y + height)]
}

#[derive(Debug, thiserror::Error)]
pub enum PresentError {
    #[error("{0}")]
    Backend(String),
    #[error("the swapchain is out of date and was recreated")]
    OutOfDate,
}

pub trait Presenter {
    fn name(&self) -> &'static str;

    /// draws both screens into the window, and the overlay over them
    /// right is the top screen's picture for the right eye, empty when the title draws no 3D or none is shown
    fn present(
        &mut self,
        top: ScreenImage<'_>,
        bottom: ScreenImage<'_>,
        right: ScreenImage<'_>,
        overlay: &Overlay,
    ) -> Result<(), PresentError>;

    /// the window changed size
    fn resize(&mut self, width: u32, height: u32);

    /// how the window shows the screens from the next frame on
    fn set_view(&mut self, view: View);

    /// what is done with the screens' pixels from the next frame on
    fn set_filter(&mut self, filter: ScreenFilter);

    /// pieces of the bottom screen drawn over the top one from the next
    /// frame on, none for nothing. drawn only with the screens upright.
    fn set_panels(&mut self, panels: &[Panel]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(width: u32, height: u32, arrangement: ScreenLayout, orientation: ScreenOrientation, top_w: f32, integer: bool) -> (Option<Viewport>, Option<Viewport>) {
        let places = arrange((width, height), arrangement, orientation, top_w, integer, 0.0);
        let at = |which| places.iter().find(|(_, shown)| *shown == which).map(|(viewport, _)| *viewport);
        (at(Shown::Top), at(Shown::Bottom))
    }

    #[allow(clippy::too_many_arguments)]
    fn place(width: u32, height: u32, arrangement: ScreenLayout, orientation: ScreenOrientation, top_width: f32, integer: bool, stereo: Stereo, right: bool) -> Vec<(Viewport, Shown)> {
        View { arrangement, orientation, top_width, integer, stereo, ..View::default() }.places((width, height), right)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_configured(width: u32, height: u32, arrangement: ScreenLayout, orientation: ScreenOrientation, top_width: f32, integer: bool, stereo: Stereo, right: bool, stretch: bool, swap: bool) -> Vec<(Viewport, Shown)> {
        View { arrangement, orientation, top_width, integer, stereo, stretch, swap, ..View::default() }.places((width, height), right)
    }

    fn bounds(viewport: Viewport) -> (f32, f32, f32, f32) {
        (viewport.x, viewport.y, viewport.width, viewport.height)
    }

    #[test]
    fn renderer_overrides_round_trip_all_flags_without_global_test_state() {
        assert_eq!(RendererOptions::decode(0), None);
        for gpu_shaders in [None, Some(false), Some(true)] {
            for flags in 0u32..65536 {
                let options = RendererOptions {
                    gpu_shaders, translate_shaders: flags & 1 != 0,
                    cpu_shader_jit: flags & 2 != 0, wait_for_shaders: flags & 4 != 0,
                    generic_shaders: flags & 8 != 0, depth_blits: flags & 16 != 0,
                    float_depth: flags & 32 != 0, static_blend: flags & 64 != 0,
                    pooled_uploads: flags & 128 != 0, upload_size_budget: flags & 256 != 0,
                    threaded_picture_copy: flags & 512 != 0, fast_texture_decode: flags & 1024 != 0,
                    async_pack_lookup: flags & 2048 != 0, warm_vertex_programs: flags & 4096 != 0,
                    warm_pipelines: flags & 8192 != 0, shade_ahead: flags & 16384 != 0,
                    frame_generation: flags & 32768 != 0,
                };
                assert_eq!(RendererOptions::decode(options.encode()), Some(options));
            }
        }
    }

    #[test]
    fn layout_keeps_the_aspect_ratio_and_centers() {
        // a window exactly 400x480 needs no scaling or offset
        let (top, bottom) = layout(400, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert_eq!(top.x, 0.0);
        assert_eq!(top.y, 0.0);
        assert_eq!(top.width, 400.0);
        assert_eq!(bottom.y, 240.0);
        assert_eq!(bottom.x, 40.0);
        assert_eq!(bottom.width, 320.0);

        // doubling both dimensions doubles the scale
        let top = layout(800, 960, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false).0.unwrap();
        assert_eq!(top.width, 800.0);
        assert_eq!(top.height, 480.0);

        // a window that's too wide letterboxes horizontally
        let top = layout(1000, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false).0.unwrap();
        assert_eq!(top.width, 400.0);
        assert_eq!(top.x, 300.0);
    }

    #[test]
    fn the_other_layouts_place_the_screens_their_way() {
        // side by side, the bottom screen starts where the top one ends
        let (top, bottom) = layout(1440, 480, ScreenLayout::SideBySide, ScreenOrientation::North, TOP_WIDTH, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert_eq!((top.x, top.y, top.width), (0.0, 0.0, 800.0));
        assert_eq!((bottom.x, bottom.y, bottom.width, bottom.height), (800.0, 0.0, 640.0, 480.0));

        // the top screen alone fills a window of its shape, and a taller
        // one centers it
        let (top, bottom) = layout(800, 960, ScreenLayout::TopOnly, ScreenOrientation::North, TOP_WIDTH, false);
        assert!(bottom.is_none());
        let top = top.unwrap();
        assert_eq!((top.x, top.y, top.width, top.height), (0.0, 240.0, 800.0, 480.0));

        // and so does the bottom screen alone, a wider window centering it
        let (top, bottom) = layout(800, 480, ScreenLayout::BottomOnly, ScreenOrientation::North, TOP_WIDTH, false);
        assert!(top.is_none());
        let bottom = bottom.unwrap();
        assert_eq!((bottom.x, bottom.y, bottom.width, bottom.height), (80.0, 0.0, 640.0, 480.0));
    }

    #[test]
    fn all_layouts_center_the_visible_screens() {
        for (arrangement, expected) in [
            (ScreenLayout::Stacked, (Some((100.0, 20.0, 800.0, 480.0)), Some((180.0, 500.0, 640.0, 480.0)))),
            (ScreenLayout::SideBySide, (Some((140.0, 380.0, 400.0, 240.0)), Some((540.0, 380.0, 320.0, 240.0)))),
            (ScreenLayout::LARGE_TOP, (Some((220.0, 380.0, 400.0, 240.0)), Some((620.0, 500.0, 160.0, 120.0)))),
            (ScreenLayout::TopOnly, (Some((100.0, 260.0, 800.0, 480.0)), None)),
            (ScreenLayout::BottomOnly, (None, Some((20.0, 140.0, 960.0, 720.0)))),
            (ScreenLayout::one_screen(false), (Some((100.0, 260.0, 800.0, 480.0)), None)),
            (ScreenLayout::one_screen(true), (Some((100.0, 260.0, 800.0, 480.0)), Some((340.0, 500.0, 320.0, 240.0)))),
            (ScreenLayout::PictureInPicture { inset: Inset { percent: 50, anchor: Anchor::BottomRight } }, (Some((100.0, 260.0, 800.0, 480.0)), Some((580.0, 500.0, 320.0, 240.0)))),
        ] {
            let (top, bottom) = layout(1000, 1000, arrangement, ScreenOrientation::North, TOP_WIDTH, true);
            assert_eq!((top.map(bounds), bottom.map(bounds)), expected, "{arrangement:?}");
        }
    }

    #[test]
    fn the_large_top_screen_takes_most_of_the_window() {
        // the bottom screen at half size sits at the top one's lower right
        let (top, bottom) = layout(1120, 480, ScreenLayout::LARGE_TOP, ScreenOrientation::North, TOP_WIDTH, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert_eq!((top.x, top.y, top.width, top.height), (0.0, 0.0, 800.0, 480.0));
        assert_eq!((bottom.x, bottom.y, bottom.width, bottom.height), (800.0, 240.0, 320.0, 240.0));
    }

    /// one screen fills the window like the top screen alone, and its popup
    /// sits over the top screen's lower middle, inside it.
    #[test]
    fn the_one_screen_popup_sits_inside_the_top_screen() {
        let (top, bottom) = layout(1920, 1080, ScreenLayout::one_screen(true), ScreenOrientation::North, TOP_WIDTH, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert_eq!(bounds(top), (60.0, 0.0, 1800.0, 1080.0));
        assert_eq!(bounds(bottom), (420.0, 270.0, 1080.0, 810.0));
        assert_eq!(layout(1920, 1080, ScreenLayout::one_screen(false), ScreenOrientation::North, TOP_WIDTH, false), (Some(top), None));
        // drawn after the top screen, so it shows over it
        let places = place(1920, 1080, ScreenLayout::one_screen(true), ScreenOrientation::North, TOP_WIDTH, false, Stereo::default(), false);
        assert_eq!(places.iter().map(|(_, shown)| *shown).collect::<Vec<_>>(), [Shown::Top, Shown::Bottom]);
        // a 16:9 top screen keeps the popup centred over it
        let wide = 240.0 * 16.0 / 9.0;
        let (top, bottom) = layout(1920, 1080, ScreenLayout::one_screen(true), ScreenOrientation::North, wide, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert!(((top.x + top.width / 2.0) - (bottom.x + bottom.width / 2.0)).abs() < 0.01);
        assert!(bottom.y + bottom.height <= top.y + top.height + 0.01);
    }

    /// an inset's anchor puts it at that edge or corner of the top screen, at
    /// its size, for the popup and picture in picture alike; drawn after the
    /// top screen, so it shows over it.
    #[test]
    fn insets_go_where_their_anchor_puts_them() {
        let at = |arrangement| {
            let (top, bottom) = layout(1000, 600, arrangement, ScreenOrientation::North, TOP_WIDTH, false);
            assert_eq!(top.map(bounds), Some((0.0, 0.0, 1000.0, 600.0)));
            bottom.map(bounds)
        };
        let picture = |percent, anchor| ScreenLayout::PictureInPicture { inset: Inset { percent, anchor } };
        assert_eq!(at(picture(50, Anchor::TopRight)), Some((600.0, 0.0, 400.0, 300.0)));
        assert_eq!(at(picture(50, Anchor::TopLeft)), Some((0.0, 0.0, 400.0, 300.0)));
        assert_eq!(at(picture(50, Anchor::BottomLeft)), Some((0.0, 300.0, 400.0, 300.0)));
        assert_eq!(at(picture(50, Anchor::BottomRight)), Some((600.0, 300.0, 400.0, 300.0)));
        assert_eq!(at(picture(50, Anchor::Bottom)), Some((300.0, 300.0, 400.0, 300.0)));
        // a popup as tall as the top screen, at its left edge
        let popup = ScreenLayout::OneScreen { bottom: true, inset: Inset { percent: 100, anchor: Anchor::BottomLeft } };
        assert_eq!(at(popup), Some((0.0, 0.0, 800.0, 600.0)));
        assert_eq!(at(ScreenLayout::OneScreen { bottom: false, inset: Inset { percent: 100, anchor: Anchor::BottomLeft } }), None);
        let places = place(1000, 600, picture(35, Anchor::BottomRight), ScreenOrientation::North, TOP_WIDTH, false, Stereo::default(), false);
        assert_eq!(places.iter().map(|(_, shown)| *shown).collect::<Vec<_>>(), [Shown::Top, Shown::Bottom]);
        // only the popup veils the top screen and goes away at a touch beside it
        assert!(popup.floats_bottom() && !picture(35, Anchor::BottomRight).floats_bottom());
    }

    #[test]
    fn panels_take_their_share_of_the_top_screen_and_touch_their_piece() {
        let top = Viewport { x: 100.0, y: 0.0, width: 800.0, height: 480.0 };
        let panels = [
            Panel { source: [110.0, 88.0, 100.0, 24.0], place: [0.5, 0.5, 0.25, 0.1] },
            // a later panel over the first is touched first
            Panel { source: [0.0, 200.0, 60.0, 30.0], place: [0.5, 0.5, 0.05, 0.05] },
        ];
        assert_eq!(bounds(panels[0].viewport(top)), (500.0, 240.0, 200.0, 48.0));
        // the middle of the first panel is the middle of its piece
        assert_eq!(panel_touch(top, &panels[..1], 600.0, 264.0), Some((160, 100)));
        assert_eq!(panel_touch(top, &panels, 501.0, 241.0), Some((1, 201)));
        assert_eq!(panel_touch(top, &panels, 499.0, 264.0), None);
        assert_eq!(panel_touch(top, &panels, 600.0, 288.0), None);
    }

    #[test]
    fn a_part_of_a_screen_maps_into_its_area_upright_or_transposed() {
        // the whole image, a quarter of the screen at its lower right
        let whole = [0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        assert_eq!(part_of(whole, false, [0.5, 0.5, 1.0, 1.0]), [0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 1.0, 1.0]);
        // transposed, the screen's (u, v) is the image's (1 - v, 1 - u): its lower right is the image's top left
        assert_eq!(part_of(whole, true, [0.5, 0.5, 1.0, 1.0]), [0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 0.5, 0.5]);
        // a screen in part of a bigger image, its bounds kept
        let area = [0.25, 0.0, 0.5, 0.5, 0.26, 0.01, 0.74, 0.49];
        let part = part_of(area, false, [0.0, 0.0, 0.5, 1.0]);
        assert_eq!(part, [0.25, 0.0, 0.25, 0.5, 0.26, 0.01, 0.5, 0.49]);
        // the shader's at = area.xy + uv * area.zw, with the vertex shader's transposed uv = (1 - y, 1 - x):
        // the part's top left (x, y) = (0, 0) samples the screen's (u0, v0)
        let transposed = part_of(whole, true, [0.25, 0.5, 0.75, 1.0]);
        let at = |x: f32, y: f32| (transposed[0] + (1.0 - y) * transposed[2], transposed[1] + (1.0 - x) * transposed[3]);
        assert_eq!(at(0.0, 0.0), (1.0 - 0.5, 1.0 - 0.25));
        assert_eq!(at(1.0, 1.0), (1.0 - 1.0, 1.0 - 0.75));
    }

    /// a wider top screen fills a window of its shape, and the screens
    /// around it move over to make room
    #[test]
    fn a_wider_top_screen_takes_its_shape() {
        let wide = 240.0 * 16.0 / 9.0;
        let (top, _) = layout(1920, 1080, ScreenLayout::TopOnly, ScreenOrientation::North, wide, false);
        let top = top.unwrap();
        assert_eq!((top.x, top.y, top.width.round(), top.height), (0.0, 0.0, 1920.0, 1080.0));

        // stacked, the bottom screen stays centered under it
        let (top, bottom) = layout(560, 480, ScreenLayout::Stacked, ScreenOrientation::North, 560.0, false);
        let (top, bottom) = (top.unwrap(), bottom.unwrap());
        assert_eq!((top.x, top.width), (0.0, 560.0));
        assert_eq!((bottom.x, bottom.width), (120.0, 320.0));

        // side by side, it starts where the top screen ends
        let (_, bottom) = layout(880, 240, ScreenLayout::SideBySide, ScreenOrientation::North, 560.0, false);
        assert_eq!(bottom.unwrap().x, 560.0);
        assert_eq!(ScreenLayout::TopOnly.size(wide, 0.0), (wide, 240.0));
    }

    /// the screens each stereo mode draws, from which picture and where
    #[test]
    fn the_stereo_modes_place_the_eyes() {
        let on = |mode| Stereo { mode, swap: false };
        let shown = |places: &[(Viewport, Shown)]| places.iter().map(|(_, shown)| *shown).collect::<Vec<_>>();
        let at = |places: &[(Viewport, Shown)], index: usize| {
            let viewport = places[index].0;
            (viewport.x, viewport.y, viewport.width, viewport.height)
        };

        // off, or a title drawing no 3D, the screens as ever
        let off = place(400, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::Off), true);
        assert_eq!(shown(&off), [Shown::Top, Shown::Bottom]);
        let flat = place(400, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::Anaglyph), false);
        assert_eq!(shown(&flat), [Shown::Top, Shown::Bottom]);

        // red and cyan or rows, both pictures where the top screen goes
        let mixed = place(400, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::Interlaced), true);
        assert_eq!(shown(&mixed), [Shown::Both, Shown::Bottom]);
        assert_eq!(at(&mixed, 0), (0.0, 0.0, 400.0, 240.0));

        // side by side, each half a window of its own
        let halves = place(800, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::SideBySide), true);
        assert_eq!(shown(&halves), [Shown::Top, Shown::Bottom, Shown::Right, Shown::Bottom]);
        assert_eq!(at(&halves, 0), (0.0, 0.0, 400.0, 240.0));
        assert_eq!(at(&halves, 2), (400.0, 0.0, 400.0, 240.0));
        assert_eq!(at(&halves, 3), (440.0, 240.0, 320.0, 240.0));

        // squeezed, the whole window's places at half width in each half
        let squeezed = place(800, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::HalfSideBySide), true);
        assert_eq!(shown(&squeezed), [Shown::Top, Shown::Bottom, Shown::Right, Shown::Bottom]);
        assert_eq!(at(&squeezed, 0), (100.0, 0.0, 200.0, 240.0));
        assert_eq!(at(&squeezed, 1), (120.0, 240.0, 160.0, 240.0));
        assert_eq!(at(&squeezed, 2), (500.0, 0.0, 200.0, 240.0));

        // swapped, the right eye on the left, and w/ no 3D drawn both halves are the left eye's
        let swapped = place(800, 480, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, false, Stereo { mode: StereoMode::SideBySide, swap: true }, true);
        assert_eq!(shown(&swapped), [Shown::Right, Shown::Bottom, Shown::Top, Shown::Bottom]);
        let flat = place(800, 480, ScreenLayout::TopOnly, ScreenOrientation::North, TOP_WIDTH, false, on(StereoMode::SideBySide), false);
        assert_eq!(shown(&flat), [Shown::Top, Shown::Top]);
    }

    #[test]
    fn the_screens_rotate_together() {
        use ScreenOrientation::{East, South, West};

        for (orientation, width, height, expected) in [
            (East, 240, 560, ((0.0, 0.0, 240.0, 400.0), (0.0, 400.0, 120.0, 160.0))),
            (South, 560, 240, ((160.0, 0.0, 400.0, 240.0), (0.0, 0.0, 160.0, 120.0))),
            (West, 240, 560, ((0.0, 160.0, 240.0, 400.0), (120.0, 0.0, 120.0, 160.0))),
        ] {
            let (top, bottom) = layout(width, height, ScreenLayout::LARGE_TOP, orientation, TOP_WIDTH, false);
            assert_eq!((bounds(top.unwrap()), bounds(bottom.unwrap())), expected, "{orientation:?}");
        }
    }

    #[test]
    fn rotated_layouts_keep_integer_scaling() {
        let (top, bottom) = layout(1001, 1201, ScreenLayout::Stacked, ScreenOrientation::East, 560.0, true);
        assert_eq!(bounds(top.unwrap()), (500.0, 40.0, 480.0, 1120.0));
        assert_eq!(bounds(bottom.unwrap()), (20.0, 280.0, 480.0, 640.0));
    }

    #[test]
    fn stereo_places_rotate_within_each_eye() {
        for (mode, width, expected) in [
            (StereoMode::SideBySide, 960, [
                (240.0, 0.0, 240.0, 400.0), (0.0, 40.0, 240.0, 320.0),
                (720.0, 0.0, 240.0, 400.0), (480.0, 40.0, 240.0, 320.0),
            ]),
            (StereoMode::HalfSideBySide, 480, [
                (120.0, 0.0, 120.0, 400.0), (0.0, 40.0, 120.0, 320.0),
                (360.0, 0.0, 120.0, 400.0), (240.0, 40.0, 120.0, 320.0),
            ]),
        ] {
            let places = place(width, 400, ScreenLayout::Stacked, ScreenOrientation::East,
                TOP_WIDTH, false, Stereo { mode, swap: false }, true);
            let actual: Vec<_> = places.iter().map(|(viewport, _)| bounds(*viewport)).collect();
            assert_eq!(actual, expected, "{mode:?}");
        }
    }

    #[test]
    fn integer_scaling_keeps_whole_multiples() {
        // 2.5 times fits, 2 is used and the rest is border
        let top = layout(1000, 1200, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, true).0.unwrap();
        assert_eq!((top.width, top.height), (800.0, 480.0));
        assert_eq!((top.x, top.y), (100.0, 120.0));
        // a window smaller than the console's screens still shows them whole
        let top = layout(200, 240, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, true).0.unwrap();
        assert_eq!(top.width, 200.0);
        // an odd window puts the screens on whole pixels
        let (top, bottom) = layout(1001, 961, ScreenLayout::Stacked, ScreenOrientation::North, TOP_WIDTH, true);
        assert_eq!((top.unwrap().x, top.unwrap().y), (100.0, 0.0));
        assert_eq!(bottom.unwrap().x, 180.0);
        // the small bottom screen of the big top layout keeps a whole scale
        let (top, bottom) = layout(1680, 720, ScreenLayout::LARGE_TOP, ScreenOrientation::North, TOP_WIDTH, true);
        assert_eq!(top.unwrap().width, 1200.0);
        assert_eq!((bottom.unwrap().width, bottom.unwrap().height), (320.0, 240.0));
    }

    #[test]
    fn swapping_squeezed_stereo_keeps_eye_order_and_half_width_aspects() {
        let stereo = Stereo { mode: StereoMode::HalfSideBySide, swap: true };
        let places = place_configured(1600, 960, ScreenLayout::Stacked, ScreenOrientation::North, 400.0, false, stereo, true, false, true);
        assert_eq!(places.iter().map(|(_, s)| *s).collect::<Vec<_>>(), [Shown::Bottom, Shown::Right, Shown::Bottom, Shown::Top]);
        for (v, shown) in places {
            let expected = if shown == Shown::Bottom { 320.0 / 240.0 / 2.0 } else { 400.0 / 240.0 / 2.0 };
            assert!((v.width / v.height - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn swapping_preserves_whole_pixel_scaling_when_there_is_room() {
        for (v, shown) in place_configured(1600, 960, ScreenLayout::Stacked, ScreenOrientation::North, 400.0, true, Stereo::default(), false, false, true) {
            let source_width = if shown == Shown::Bottom { 320.0 } else { 400.0 };
            assert_eq!((v.width / source_width).fract(), 0.0);
            assert_eq!((v.height / 240.0).fract(), 0.0);
            assert_eq!((v.x.fract(), v.y.fract()), (0.0, 0.0));
        }
    }

    #[test]
    fn configured_geometry_stays_inside_the_window_for_all_arrangements() {
        for arrangement in [ScreenLayout::Stacked, ScreenLayout::SideBySide, ScreenLayout::LARGE_TOP, ScreenLayout::TopOnly, ScreenLayout::BottomOnly, ScreenLayout::one_screen(false), ScreenLayout::one_screen(true), ScreenLayout::PictureInPicture { inset: Inset::PICTURE }, ScreenLayout::LargeBoth, ScreenLayout::LargeTop { inset: Inset { percent: 35, anchor: Anchor::Bottom } }, ScreenLayout::LargeTop { inset: Inset { percent: 100, anchor: Anchor::TopLeft } }, CUSTOM] {
            for mode in [StereoMode::Off, StereoMode::Anaglyph, StereoMode::SideBySide, StereoMode::HalfSideBySide, StereoMode::Interlaced] {
                for swap in [false, true] { for stretch in [false, true] {
                    let places = place_configured(1280, 720, arrangement, ScreenOrientation::North, 560.0, true, Stereo { mode, swap: true }, true, stretch, swap);
                    for (v, _) in &places {
                        assert!(v.width > 0.0 && v.height > 0.0);
                        assert!(v.x >= -0.01 && v.y >= -0.01 && v.x + v.width <= 1280.01 && v.y + v.height <= 720.01, "{arrangement:?} {mode:?} {v:?}");
                    }
                    if stretch && arrangement != CUSTOM {
                        let right = places.iter().map(|(v, _)| v.x + v.width).fold(0.0, f32::max);
                        let bottom = places.iter().map(|(v, _)| v.y + v.height).fold(0.0, f32::max);
                        assert!((right - 1280.0).abs() < 0.01 && (bottom - 720.0).abs() < 0.01);
                    }
                } }
            }
        }
    }

    const CUSTOM: ScreenLayout = ScreenLayout::Custom { top: [0, 0, 6000, 10_000], bottom: [5000, 5000, 5000, 5000] };

    fn all(view: View, window: (u32, u32)) -> Vec<((f32, f32, f32, f32), Shown)> {
        view.places(window, false).into_iter().map(|(viewport, shown)| (bounds(viewport), shown)).collect()
    }

    #[test]
    fn a_gap_parts_the_screens_that_stand_beside_each_other() {
        let apart = |arrangement| View { arrangement, gap: 40.0, ..View::default() };
        assert_eq!(all(apart(ScreenLayout::Stacked), (400, 520)), [((0.0, 0.0, 400.0, 240.0), Shown::Top), ((40.0, 280.0, 320.0, 240.0), Shown::Bottom)]);
        assert_eq!(all(apart(ScreenLayout::SideBySide), (1520, 480))[1].0, (880.0, 0.0, 640.0, 480.0));
        assert_eq!(all(apart(ScreenLayout::LARGE_TOP), (600, 240))[1].0, (440.0, 120.0, 160.0, 120.0));
        // one over the other has none
        let inside = ScreenLayout::PictureInPicture { inset: Inset::PICTURE };
        assert_eq!(all(apart(inside), (400, 240)), all(View { arrangement: inside, ..View::default() }, (400, 240)));
    }

    #[test]
    fn the_small_screen_goes_to_any_side_of_the_large_one() {
        let at = |percent, anchor, window| all(View { arrangement: ScreenLayout::LargeTop { inset: Inset { percent, anchor } }, ..View::default() }, window);
        assert_eq!(at(50, Anchor::TopRight, (560, 240)), [((0.0, 0.0, 400.0, 240.0), Shown::Top), ((400.0, 0.0, 160.0, 120.0), Shown::Bottom)]);
        assert_eq!(at(25, Anchor::BottomLeft, (480, 240)), [((80.0, 0.0, 400.0, 240.0), Shown::Top), ((0.0, 180.0, 80.0, 60.0), Shown::Bottom)]);
        assert_eq!(at(50, Anchor::Bottom, (400, 360)), [((0.0, 0.0, 400.0, 240.0), Shown::Top), ((120.0, 240.0, 160.0, 120.0), Shown::Bottom)]);
    }

    #[test]
    fn large_with_both_has_the_large_screen_twice() {
        let view = View { arrangement: ScreenLayout::LargeBoth, ..View::default() };
        assert_eq!(all(view, (560, 240)), [
            ((0.0, 0.0, 400.0, 240.0), Shown::Top), ((400.0, 0.0, 160.0, 96.0), Shown::Top), ((400.0, 120.0, 160.0, 120.0), Shown::Bottom),
        ]);
        let swapped: Vec<_> = all(View { swap: true, ..view }, (560, 240)).into_iter().map(|(_, shown)| shown).collect();
        assert_eq!(swapped, [Shown::Bottom, Shown::Bottom, Shown::Top]);
    }

    #[test]
    fn a_custom_layout_keeps_the_screens_shape_unless_they_fill_the_display() {
        let view = View { arrangement: CUSTOM, opacity: 0.5, dock_top: true, ..View::default() };
        // 600x1000 and 500x500 of a window 1000x1000
        assert_eq!(all(view, (1000, 1000)), [((0.0, 320.0, 600.0, 360.0), Shown::Top), ((500.0, 562.5, 500.0, 375.0), Shown::Bottom)]);
        assert_eq!(all(View { stretch: true, ..view }, (1000, 1000))[1].0, (500.0, 500.0, 500.0, 500.0));
        assert_eq!([view.opacity_of(0), view.opacity_of(1)], [1.0, 0.5]);
        assert_eq!(View { arrangement: ScreenLayout::Stacked, ..view }.opacity_of(1), 1.0);
    }

    #[test]
    fn edges_and_scaling_are_apart_in_the_shaders_number() {
        let mode = |edges, scaling| ScreenFilter { edges, scaling }.mode();
        assert_eq!([mode(Edges::AsDrawn, Scaling::Smooth), mode(Edges::AsDrawn, Scaling::Sharp), mode(Edges::Fxaa, Scaling::Smooth), mode(Edges::FxaaHigh, Scaling::Pixels)], [0, 2, 3, 7]);
    }
}

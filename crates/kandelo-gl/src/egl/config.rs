//! The displays' EGLConfigs and EGL 1.5 §3.4 config selection.
//!
//! Ownership: the config tables are fixed. Each entry describes what the
//! kgpu executor really allocates for a surface: a color buffer, a 24-bit
//! depth buffer or none, an 8-bit stencil buffer or none, and for a
//! multisampled window config a multisample buffer of 4 samples per pixel
//! (`limits::MAX_SAMPLES`) holding the color, depth and stencil samples.
//!
//! - The surfaceless display has three, IDs 1-3 (depth and stencil 0/0,
//!   24/0, 24/8), RGBA8, pbuffers only, each with
//!   `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` (ruling S9): a pbuffer swap changes
//!   nothing, so its contents are always preserved.
//! - A GBM display has six (slice 5 Task 9): IDs 1-3 are RGBA8 with
//!   `EGL_NATIVE_VISUAL_ID` `DRM_FORMAT_ARGB8888`, and IDs 4-6 are RGB8,
//!   alpha 0, with `DRM_FORMAT_XRGB8888`, in the same three depth and
//!   stencil pairs. All six make windows and pbuffers, and none has the
//!   preserved bit (ruling G11): each frame renders into another BO.
//! - A Wayland display has the same six IDs (Task 10), but libwayland-egl's
//!   frames are `DRM_FORMAT_XBGR8888`, which has no alpha. So IDs 1-3 make
//!   pbuffers only (no `EGL_WINDOW_BIT`, native visual 0), and IDs 4-6
//!   make windows and pbuffers with `DRM_FORMAT_XBGR8888` as their visual.
//!   A chooser asking for alpha in a window therefore gets no config,
//!   truthfully, and one that scores configs (GLFW) falls back to an
//!   alpha-less one (Task 10 review M1).
//! - Each window config has a multisampled twin, `EGL_SAMPLE_BUFFERS` 1 and
//!   `EGL_SAMPLES` 4, after the single-sampled ones so their IDs stay: a
//!   GBM display's IDs 7-12 twin IDs 1-6, and a Wayland display's IDs 7-9
//!   twin its window configs, IDs 4-6. A twin makes windows only: the
//!   executor keeps a window's samples beside its frames, keyed by its
//!   anchor, and resolves them into the frame before a read, a copy or a
//!   swap (`window`), but a pbuffer's storage has no samples. None has the
//!   preserved bit either: a window's frames never had it. The
//!   §3.4.1.2 sort puts a twin after its single-sampled config wherever
//!   buffer size and the requested color sizes tie, so a chooser that asks
//!   for no samples gets a single-sampled config first among equals.
//!
//! A config's handle carries its key, unique across the tables (1-3
//! surfaceless, 101-112 GBM, 201-209 Wayland), so a handle names one
//! display's config;
//! `EGL_CONFIG_ID` is the attribute. Matching and sorting follow Table 3.4
//! for every attribute, so a request the configs cannot satisfy gets zero
//! configs rather than a near miss.

use super::*;
use core::cmp::Ordering;

/// The largest pbuffer side; the executor's `MAX_SURFACE_DIM`.
pub const MAX_PBUFFER_DIM: EGLint = kgpu_stream::MAX_SURFACE_DIM as EGLint;

const ATTRIBUTE_COUNT: usize = 32;

/// `DRM_FORMAT_ARGB8888` and `DRM_FORMAT_XRGB8888`: the native visuals of
/// the window configs, which a GBM surface's format must equal.
pub const DRM_FORMAT_ARGB8888: EGLint = 0x3432_5241;
pub const DRM_FORMAT_XRGB8888: EGLint = 0x3432_5258;
/// `DRM_FORMAT_XBGR8888`: libwayland-egl's frames.
pub const DRM_FORMAT_XBGR8888: EGLint = 0x3432_4258;

/// Which display a config table serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Surfaceless,
    /// `EGL_PLATFORM_GBM_KHR`.
    Gbm,
    /// `EGL_PLATFORM_WAYLAND_KHR`.
    Wayland,
}

pub struct Config {
    /// The internal key its handle carries, unique across the tables.
    key: EGLint,
    attribs: [(EGLint, EGLint); ATTRIBUTE_COUNT],
}

impl Config {
    /// Every attribute of Tables 3.1 and 3.4 except
    /// `EGL_MATCH_NATIVE_PIXMAP`, which is a selection-only criterion.
    pub fn get(&self, attribute: EGLint) -> Option<EGLint> {
        self.attribs.iter().find(|&&(a, _)| a == attribute).map(|&(_, v)| v)
    }

    /// `get` on a display whose contexts can be made for the client APIs
    /// `apis` (`Driver::apis`) only: `EGL_RENDERABLE_TYPE` names no other.
    pub fn get_for(&self, attribute: EGLint, apis: EGLint) -> Option<EGLint> {
        let v = self.get(attribute)?;
        Some(if attribute == EGL_RENDERABLE_TYPE { v & apis } else { v })
    }

    fn value(&self, attribute: EGLint) -> EGLint {
        self.get(attribute).expect("every config defines every Table 3.1 attribute")
    }

    pub fn id(&self) -> EGLint {
        self.value(EGL_CONFIG_ID)
    }

    /// The key its handle carries (`config_handle`).
    pub fn key(&self) -> EGLint {
        self.key
    }

    /// The display table it belongs to.
    pub fn platform(&self) -> Platform {
        match self.key {
            201.. => Platform::Wayland,
            101.. => Platform::Gbm,
            _ => Platform::Surfaceless,
        }
    }

    /// Its color bits: (red, green, blue, alpha).
    pub fn color_bits(&self) -> [i32; 4] {
        [EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE, EGL_ALPHA_SIZE].map(|a| self.value(a))
    }

    /// The depth and stencil bits its surfaces have.
    pub fn depth_stencil(&self) -> (u8, u8) {
        (self.value(EGL_DEPTH_SIZE) as u8, self.value(EGL_STENCIL_SIZE) as u8)
    }

    /// The samples per pixel of its windows' multisample buffer
    /// (`EGL_SAMPLES`), 0 for a single-sampled config.
    pub fn samples(&self) -> u8 {
        self.value(EGL_SAMPLES) as u8
    }

    /// The color storage its pbuffers have (`SurfaceCreate`'s format,
    /// stream version 18): RGB8 for a config without alpha.
    pub fn surface_format(&self) -> u8 {
        if self.value(EGL_ALPHA_SIZE) == 0 { kgpu_stream::SURFACE_RGB8 } else { kgpu_stream::SURFACE_RGBA8 }
    }
}

/// An ES 2.0 config of `platform` with `depth` and `stencil` bits; its
/// pair is one of the executor's `kgpu_stream::SURFACE_DEPTH_STENCIL`. A
/// surfaceless config is RGBA8 and pbuffer-only, with the preserved bit.
/// A GBM config is RGBA8 or RGB8 (`alpha`) with its DRM format as native
/// visual, makes windows and pbuffers, and lacks the bit (G11). A Wayland
/// config is the same, except that frames are XBGR8888, so an RGBA8 one
/// makes pbuffers only and has no visual.
const fn config(key: EGLint, id: EGLint, platform: Platform, alpha: bool, depth: EGLint, stencil: EGLint) -> Config {
    config_samples(key, id, platform, alpha, depth, stencil, 0)
}

/// `config` with `samples` samples per pixel (`EGL_SAMPLES`): a window
/// config's multisampled twin when nonzero, which makes windows only.
const fn config_samples(
    key: EGLint,
    id: EGLint,
    platform: Platform,
    alpha: bool,
    depth: EGLint,
    stencil: EGLint,
    samples: EGLint,
) -> Config {
    let alpha_bits = if alpha { 8 } else { 0 };
    let (visual, surface_type) = match (platform, alpha) {
        (Platform::Surfaceless, _) => (0, EGL_PBUFFER_BIT | EGL_SWAP_BEHAVIOR_PRESERVED_BIT),
        (Platform::Gbm, true) => (DRM_FORMAT_ARGB8888, EGL_WINDOW_BIT | EGL_PBUFFER_BIT),
        (Platform::Gbm, false) => (DRM_FORMAT_XRGB8888, EGL_WINDOW_BIT | EGL_PBUFFER_BIT),
        (Platform::Wayland, true) => (0, EGL_PBUFFER_BIT),
        (Platform::Wayland, false) => (DRM_FORMAT_XBGR8888, EGL_WINDOW_BIT | EGL_PBUFFER_BIT),
    };
    // A pbuffer's executor storage has no samples (module docs).
    let surface_type = if samples > 0 { surface_type & !EGL_PBUFFER_BIT } else { surface_type };
    Config {
        key,
        attribs: [
            (EGL_BUFFER_SIZE, 24 + alpha_bits),
            (EGL_RED_SIZE, 8),
            (EGL_GREEN_SIZE, 8),
            (EGL_BLUE_SIZE, 8),
            (EGL_LUMINANCE_SIZE, 0),
            (EGL_ALPHA_SIZE, alpha_bits),
            (EGL_ALPHA_MASK_SIZE, 0),
            (EGL_BIND_TO_TEXTURE_RGB, EGL_FALSE),
            (EGL_BIND_TO_TEXTURE_RGBA, EGL_FALSE),
            (EGL_COLOR_BUFFER_TYPE, EGL_RGB_BUFFER),
            // EGL 1.3 made the non-conformant caveat obsolete: the
            // conformance answer is `EGL_CONFORMANT`'s, per API. The
            // configs are not slow either, so none has a caveat, and a
            // program that asks for caveat-free configs (SDL does,
            // first) finds them.
            (EGL_CONFIG_CAVEAT, EGL_NONE),
            (EGL_CONFIG_ID, id),
            // ES 2.0 and ES 3.0 contexts are offered (ES 3.0 where the
            // renderer meets its limits, `get_for`), but neither passes
            // its required conformance tests, which is what this bit
            // claims (EGL 1.5 §3.4): WebGL 2 refuses or computes
            // differently cases both dEQP suites require on every engine
            // (docs/graphics/kgpu-conformance.md), so no config claims
            // either API.
            (EGL_CONFORMANT, 0),
            (EGL_DEPTH_SIZE, depth),
            (EGL_LEVEL, 0),
            (EGL_MAX_PBUFFER_WIDTH, MAX_PBUFFER_DIM),
            (EGL_MAX_PBUFFER_HEIGHT, MAX_PBUFFER_DIM),
            (EGL_MAX_PBUFFER_PIXELS, MAX_PBUFFER_DIM * MAX_PBUFFER_DIM),
            // eglSwapInterval clamps to these (G11); a pbuffer swap has no
            // effect, and GBM ignores the interval, as Mesa does.
            (EGL_MAX_SWAP_INTERVAL, 1),
            (EGL_MIN_SWAP_INTERVAL, 0),
            (EGL_NATIVE_RENDERABLE, EGL_FALSE),
            // The DRM format a GBM surface must have, or a Wayland window's
            // frames are; none surfaceless.
            (EGL_NATIVE_VISUAL_ID, visual),
            (EGL_NATIVE_VISUAL_TYPE, EGL_NONE),
            (EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT | EGL_OPENGL_ES3_BIT),
            (EGL_SAMPLE_BUFFERS, if samples > 0 { 1 } else { 0 }),
            (EGL_SAMPLES, samples),
            (EGL_STENCIL_SIZE, stencil),
            (EGL_SURFACE_TYPE, surface_type),
            (EGL_TRANSPARENT_TYPE, EGL_NONE),
            // Undefined when EGL_TRANSPARENT_TYPE is EGL_NONE; reported as 0.
            (EGL_TRANSPARENT_RED_VALUE, 0),
            (EGL_TRANSPARENT_GREEN_VALUE, 0),
            (EGL_TRANSPARENT_BLUE_VALUE, 0),
        ],
    }
}

/// The surfaceless display's configs; their keys are their IDs.
pub static CONFIGS: [Config; 3] = [
    config(1, 1, Platform::Surfaceless, true, 0, 0),
    config(2, 2, Platform::Surfaceless, true, 24, 0),
    config(3, 3, Platform::Surfaceless, true, 24, 8),
];

/// The samples per pixel of a multisampled window config.
const WINDOW_SAMPLES: EGLint = kgpu_stream::limits::MAX_SAMPLES;

/// A GBM display's configs, keys 101-106, then their
/// multisampled twins, keys 107-112.
pub static WINDOW_CONFIGS: [Config; 12] = [
    config(101, 1, Platform::Gbm, true, 0, 0),
    config(102, 2, Platform::Gbm, true, 24, 0),
    config(103, 3, Platform::Gbm, true, 24, 8),
    config(104, 4, Platform::Gbm, false, 0, 0),
    config(105, 5, Platform::Gbm, false, 24, 0),
    config(106, 6, Platform::Gbm, false, 24, 8),
    config_samples(107, 7, Platform::Gbm, true, 0, 0, WINDOW_SAMPLES),
    config_samples(108, 8, Platform::Gbm, true, 24, 0, WINDOW_SAMPLES),
    config_samples(109, 9, Platform::Gbm, true, 24, 8, WINDOW_SAMPLES),
    config_samples(110, 10, Platform::Gbm, false, 0, 0, WINDOW_SAMPLES),
    config_samples(111, 11, Platform::Gbm, false, 24, 0, WINDOW_SAMPLES),
    config_samples(112, 12, Platform::Gbm, false, 24, 8, WINDOW_SAMPLES),
];

/// A Wayland display's configs, keys 201-206, then
/// the multisampled twins of its window configs, keys 207-209. An RGBA8
/// twin would make no surface at all: a Wayland window has no alpha, and
/// a twin no pbuffer.
pub static WAYLAND_CONFIGS: [Config; 9] = [
    config(201, 1, Platform::Wayland, true, 0, 0),
    config(202, 2, Platform::Wayland, true, 24, 0),
    config(203, 3, Platform::Wayland, true, 24, 8),
    config(204, 4, Platform::Wayland, false, 0, 0),
    config(205, 5, Platform::Wayland, false, 24, 0),
    config(206, 6, Platform::Wayland, false, 24, 8),
    config_samples(207, 7, Platform::Wayland, false, 0, 0, WINDOW_SAMPLES),
    config_samples(208, 8, Platform::Wayland, false, 24, 0, WINDOW_SAMPLES),
    config_samples(209, 9, Platform::Wayland, false, 24, 8, WINDOW_SAMPLES),
];

/// The configs of a display of `platform`.
pub fn table(platform: Platform) -> &'static [Config] {
    match platform {
        Platform::Surfaceless => &CONFIGS,
        Platform::Gbm => &WINDOW_CONFIGS,
        Platform::Wayland => &WAYLAND_CONFIGS,
    }
}

/// The config whose key is `key` (a surfaceless config's key is its ID).
pub fn by_key(key: EGLint) -> Option<&'static Config> {
    all().find(|c| c.key == key)
}

/// The config `handle` names, on any display.
pub fn by_handle(handle: usize) -> Option<&'static Config> {
    all().find(|c| config_handle(c.key) == handle)
}

fn all() -> impl Iterator<Item = &'static Config> {
    CONFIGS.iter().chain(WINDOW_CONFIGS.iter()).chain(WAYLAND_CONFIGS.iter())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Criterion {
    AtLeast,
    Exact,
    Mask,
    /// `EGL_CONFIG_ID` and `EGL_MATCH_NATIVE_PIXMAP`.
    Special,
    /// Accepted with a value and never matched (§3.4.1.1).
    Ignored,
}

/// Which values an attribute accepts in an `eglChooseConfig` list.
#[derive(Clone, Copy)]
enum Values {
    /// A buffer size: non-negative.
    Size,
    Boolean,
    /// Any integer.
    Integer,
    Enum(&'static [EGLint]),
    Bits(EGLint),
    /// `EGL_LEVEL`: any integer, but not `EGL_DONT_CARE`.
    Level,
    /// `EGL_MATCH_NATIVE_PIXMAP`: the surfaceless platform has no native
    /// pixmaps, so only `EGL_NONE` names one (none).
    NoPixmap,
}

struct Rule {
    attribute: EGLint,
    default: EGLint,
    criterion: Criterion,
    values: Values,
}

const SURFACE_BITS: EGLint = EGL_WINDOW_BIT
    | EGL_PIXMAP_BIT
    | EGL_PBUFFER_BIT
    | EGL_MULTISAMPLE_RESOLVE_BOX_BIT
    | EGL_SWAP_BEHAVIOR_PRESERVED_BIT
    | EGL_VG_COLORSPACE_LINEAR_BIT
    | EGL_VG_ALPHA_FORMAT_PRE_BIT;
const API_BITS: EGLint = EGL_OPENGL_ES_BIT | EGL_OPENVG_BIT | EGL_OPENGL_ES2_BIT | EGL_OPENGL_BIT | EGL_OPENGL_ES3_BIT;

const fn rule(attribute: EGLint, default: EGLint, criterion: Criterion, values: Values) -> Rule {
    Rule { attribute, default, criterion, values }
}

/// EGL 1.5 Table 3.4, plus the attributes §3.4.1.1 says are ignored.
static RULES: &[Rule] = {
    use Criterion::*;
    use Values::*;
    &[
        rule(EGL_BUFFER_SIZE, 0, AtLeast, Size),
        rule(EGL_RED_SIZE, 0, AtLeast, Size),
        rule(EGL_GREEN_SIZE, 0, AtLeast, Size),
        rule(EGL_BLUE_SIZE, 0, AtLeast, Size),
        rule(EGL_LUMINANCE_SIZE, 0, AtLeast, Size),
        rule(EGL_ALPHA_SIZE, 0, AtLeast, Size),
        rule(EGL_ALPHA_MASK_SIZE, 0, AtLeast, Size),
        rule(EGL_BIND_TO_TEXTURE_RGB, EGL_DONT_CARE, Exact, Boolean),
        rule(EGL_BIND_TO_TEXTURE_RGBA, EGL_DONT_CARE, Exact, Boolean),
        rule(EGL_COLOR_BUFFER_TYPE, EGL_RGB_BUFFER, Exact, Enum(&[EGL_RGB_BUFFER, EGL_LUMINANCE_BUFFER])),
        rule(EGL_CONFIG_CAVEAT, EGL_DONT_CARE, Exact, Enum(&[EGL_NONE, EGL_SLOW_CONFIG, EGL_NON_CONFORMANT_CONFIG])),
        rule(EGL_CONFIG_ID, EGL_DONT_CARE, Special, Integer),
        rule(EGL_CONFORMANT, 0, Mask, Bits(API_BITS)),
        rule(EGL_DEPTH_SIZE, 0, AtLeast, Size),
        rule(EGL_LEVEL, 0, Exact, Level),
        rule(EGL_MATCH_NATIVE_PIXMAP, EGL_NONE, Special, NoPixmap),
        rule(EGL_MAX_SWAP_INTERVAL, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_MIN_SWAP_INTERVAL, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_NATIVE_RENDERABLE, EGL_DONT_CARE, Exact, Boolean),
        rule(EGL_NATIVE_VISUAL_TYPE, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_RENDERABLE_TYPE, EGL_OPENGL_ES_BIT, Mask, Bits(API_BITS)),
        rule(EGL_SAMPLE_BUFFERS, 0, AtLeast, Size),
        rule(EGL_SAMPLES, 0, AtLeast, Size),
        rule(EGL_STENCIL_SIZE, 0, AtLeast, Size),
        rule(EGL_SURFACE_TYPE, EGL_WINDOW_BIT, Mask, Bits(SURFACE_BITS)),
        rule(EGL_TRANSPARENT_TYPE, EGL_NONE, Exact, Enum(&[EGL_NONE, EGL_TRANSPARENT_RGB])),
        rule(EGL_TRANSPARENT_RED_VALUE, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_TRANSPARENT_GREEN_VALUE, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_TRANSPARENT_BLUE_VALUE, EGL_DONT_CARE, Exact, Integer),
        rule(EGL_MAX_PBUFFER_WIDTH, EGL_DONT_CARE, Ignored, Integer),
        rule(EGL_MAX_PBUFFER_HEIGHT, EGL_DONT_CARE, Ignored, Integer),
        rule(EGL_MAX_PBUFFER_PIXELS, EGL_DONT_CARE, Ignored, Integer),
        rule(EGL_NATIVE_VISUAL_ID, EGL_DONT_CARE, Ignored, Integer),
    ]
};

fn valid(values: Values, value: EGLint) -> bool {
    if value == EGL_DONT_CARE {
        return !matches!(values, Values::Level | Values::NoPixmap);
    }
    match values {
        Values::Size => value >= 0,
        Values::Boolean => value == EGL_TRUE || value == EGL_FALSE,
        Values::Integer | Values::Level => true,
        Values::Enum(allowed) => allowed.contains(&value),
        Values::Bits(known) => value & !known == 0,
        Values::NoPixmap => value == EGL_NONE,
    }
}

/// The requested value of every Table 3.4 attribute: the list's, or the
/// default.
struct Request {
    values: [EGLint; RULE_COUNT],
}

const RULE_COUNT: usize = 33;
const _: () = assert!(RULES.len() == RULE_COUNT);

impl Request {
    fn parse(list: &[EGLint]) -> Result<Self> {
        let mut values = [0; RULE_COUNT];
        for (slot, rule) in values.iter_mut().zip(RULES) {
            *slot = rule.default;
        }
        for pair in attrib_pairs(list) {
            let (attribute, value) = pair?;
            let i = RULES.iter().position(|r| r.attribute == attribute).ok_or(EGL_BAD_ATTRIBUTE)?;
            // §3.4.1.1: the value is a native pixmap handle, and the
            // surfaceless platform has none, so any handle is invalid
            // (§3.1.2: EGL_BAD_NATIVE_PIXMAP where it can tell). §3.4.1
            // forbids EGL_DONT_CARE for it, an out-of-range value.
            if matches!(RULES[i].values, Values::NoPixmap) && value != EGL_NONE && value != EGL_DONT_CARE {
                return Err(EGL_BAD_NATIVE_PIXMAP);
            }
            if !valid(RULES[i].values, value) {
                return Err(EGL_BAD_ATTRIBUTE);
            }
            values[i] = value;
        }
        Ok(Self { values })
    }

    fn get(&self, attribute: EGLint) -> EGLint {
        self.values[RULES.iter().position(|r| r.attribute == attribute).expect("a Table 3.4 attribute")]
    }

    fn matches(&self, config: &Config, apis: EGLint) -> bool {
        let id = self.get(EGL_CONFIG_ID);
        if id != EGL_DONT_CARE {
            // §3.4.1.1: EGL_CONFIG_ID overrides every other attribute.
            return config.id() == id;
        }
        let ignore_transparent_values = self.get(EGL_TRANSPARENT_TYPE) == EGL_NONE;
        RULES.iter().zip(self.values).all(|(rule, wanted)| {
            if wanted == EGL_DONT_CARE {
                return true;
            }
            match rule.attribute {
                // §3.4.1.1: ignored when the platform has no native visual
                // types, and the surfaceless platform has none.
                EGL_NATIVE_VISUAL_TYPE => return true,
                EGL_TRANSPARENT_RED_VALUE | EGL_TRANSPARENT_GREEN_VALUE | EGL_TRANSPARENT_BLUE_VALUE
                    if ignore_transparent_values =>
                {
                    return true;
                }
                // Only EGL_NONE is accepted, and it names no pixmap.
                EGL_MATCH_NATIVE_PIXMAP => return true,
                _ => {}
            }
            let have = config.get_for(rule.attribute, apis).expect("every config defines every Table 3.1 attribute");
            match rule.criterion {
                Criterion::AtLeast => have >= wanted,
                Criterion::Exact => have == wanted,
                Criterion::Mask => have & wanted == wanted,
                Criterion::Special | Criterion::Ignored => true,
            }
        })
    }

    /// The §3.4.1.2 sort: caveat, color buffer type, larger requested color
    /// depth, then smaller buffer size, sample buffers, samples, depth,
    /// stencil and alpha mask, native visual type, and config ID last.
    fn order(&self, a: &Config, b: &Config) -> Ordering {
        let caveat = |c: &Config| match c.value(EGL_CONFIG_CAVEAT) {
            EGL_NONE => 0,
            EGL_SLOW_CONFIG => 1,
            _ => 2,
        };
        let buffer_type = |c: &Config| (c.value(EGL_COLOR_BUFFER_TYPE) != EGL_RGB_BUFFER) as u8;
        // Only components requested with a nonzero, cared-about size count.
        let color_bits = |c: &Config| {
            [EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE, EGL_LUMINANCE_SIZE, EGL_ALPHA_SIZE]
                .iter()
                .filter(|&&attr| !matches!(self.get(attr), 0 | EGL_DONT_CARE))
                .map(|&attr| c.value(attr))
                .sum::<EGLint>()
        };
        let smaller = |attr: EGLint| a.value(attr).cmp(&b.value(attr));
        caveat(a)
            .cmp(&caveat(b))
            .then(buffer_type(a).cmp(&buffer_type(b)))
            .then(color_bits(b).cmp(&color_bits(a)))
            .then_with(|| smaller(EGL_BUFFER_SIZE))
            .then_with(|| smaller(EGL_SAMPLE_BUFFERS))
            .then_with(|| smaller(EGL_SAMPLES))
            .then_with(|| smaller(EGL_DEPTH_SIZE))
            .then_with(|| smaller(EGL_STENCIL_SIZE))
            .then_with(|| smaller(EGL_ALPHA_MASK_SIZE))
            // Native visual types have no meaning here; they never order.
            .then_with(|| smaller(EGL_CONFIG_ID))
    }
}

/// Writes the configs into `out` (when given) and their count into `num`.
fn deliver<'a>(
    configs: impl Iterator<Item = &'a Config>,
    out: Option<&mut [usize]>,
    num: Option<&mut EGLint>,
) -> Result<()> {
    let num = num.ok_or(EGL_BAD_PARAMETER)?;
    let mut count = 0;
    match out {
        None => count = configs.count(),
        Some(out) => {
            for (slot, config) in out.iter_mut().zip(configs) {
                *slot = config_handle(config.key);
                count += 1;
            }
        }
    }
    *num = count as EGLint;
    Ok(())
}

impl Driver {
    /// The config `handle` names on display `dpy` (`EGL_BAD_CONFIG`
    /// otherwise, including another display's config).
    pub(crate) fn config_on(&self, dpy: usize, handle: usize) -> Result<&'static Config> {
        by_handle(handle).filter(|c| c.platform() == self.platform(dpy)).ok_or(EGL_BAD_CONFIG)
    }

    /// `eglGetConfigs`.
    pub fn get_configs(&mut self, dpy: usize, configs: Option<&mut [usize]>, num: Option<&mut EGLint>) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| deliver(table(self.platform(dpy)).iter(), configs, num));
        thread::report(result.map(|()| EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
    }

    /// `eglChooseConfig`.
    pub fn choose_config(
        &mut self,
        dpy: usize,
        attribs: &[EGLint],
        configs: Option<&mut [usize]>,
        num: Option<&mut EGLint>,
    ) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let request = Request::parse(attribs)?;
            let apis = self.apis();
            let mut chosen: alloc::vec::Vec<&Config> =
                table(self.platform(dpy)).iter().filter(|c| request.matches(c, apis)).collect();
            chosen.sort_unstable_by(|a, b| request.order(a, b));
            deliver(chosen.into_iter(), configs, num)
        });
        thread::report(result.map(|()| EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
    }

    /// `eglGetConfigAttrib`.
    pub fn get_config_attrib(
        &mut self,
        dpy: usize,
        config: usize,
        attribute: EGLint,
        value: Option<&mut EGLint>,
    ) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let config = self.config_on(dpy, config)?;
            let v = config.get_for(attribute, self.apis()).ok_or(EGL_BAD_ATTRIBUTE)?;
            *value.ok_or(EGL_BAD_PARAMETER)? = v;
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }
}

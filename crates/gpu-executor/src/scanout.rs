//! How the presenter reads a CPU scanout (Rust GPU slice 5 Task 8b, review
//! I7): for each ADDFB2 format the primary plane accepts
//! (`dri::kms::PRIMARY_PLANE_FORMATS`), the WebGL 2 texture the shell
//! uploads the plane's raw bytes to, and the present shader's variant that
//! unpacks a texel to 8-bit RGB.
//!
//! WHY in the shader rather than on the CPU: the bytes are uploaded as they
//! are, read once by the shell from the BO's extents in the group backing,
//! so a 4K plane never passes through executor memory (whose ceiling is 16
//! MiB, `host/src/kgpu/protocol.ts`) and costs no per-pixel JavaScript.
//!
//! Each variant matches `host/src/dri/scanout-format.ts` bit for bit, as
//! the kernel worker's presenters do: every presenter shows 8 bits per
//! channel, a 10-bit channel is `round(v * 255 / 1023)` (`reduce10`), a
//! half float is clamped to [0, 1], NaN as 0, and `floor(x * 255 + 0.5)`
//! (`reduceHalf`, computed from the half's bits in integer arithmetic,
//! `reduce_half_bits`), RGB565 expands by bit replication, and R8 and GR88 show
//! the channels they lack as 0. The scanout is opaque: alpha is ignored.

/// One scanout format's upload and unpack, chosen by the executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanoutDecode {
    /// `XRGB8888` and `ARGB8888`: bytes B, G, R, X/A, as `RGBA8UI`.
    Xrgb8888,
    Argb8888,
    /// `XBGR8888` and `ABGR8888`: bytes R, G, B, X/A, as `RGBA8UI`.
    Xbgr8888,
    Abgr8888,
    /// `RGB565`: one little-endian u16 (R in bits 11-15), as `R16UI`.
    Rgb565,
    /// `R8`: one unsigned normalized byte, as `R8`.
    R8,
    /// `GR88`: bytes R, G, as `RG8`.
    Gr88,
    /// The 2101010 orders: one little-endian u32, as `R32UI`; the `XRGB`
    /// and `ARGB` orders hold blue in bits 0-9, the `XBGR` and `ABGR`
    /// orders red.
    Xrgb2101010,
    Argb2101010,
    Xbgr2101010,
    Abgr2101010,
    /// `XBGR16161616F` and `ABGR16161616F`: four little-endian halfs R, G,
    /// B, X/A, as their bits in `RGBA16UI` (Task 8b review M5). WHY not
    /// `RGBA16F`: a shader cannot rely on NaN there (GLSL ES 3.00 §4.5.1
    /// lets `isnan` always be false, and ES 3.0 need not keep NaN or Inf
    /// through a float texture), so a NaN channel could show as 255 where
    /// `reduceHalf` gives 0. The bits decode exactly in integers.
    Xbgr16161616f,
    Abgr16161616f,
}

/// The WebGL 2 texture a plane is uploaded to (`texImage2D`'s internal
/// format, format and type).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upload {
    pub internal_format: u32,
    pub format: u32,
    pub type_: u32,
}

/// The present shader's unpack variants (`PresentShader` in
/// `host/src/kgpu/webgl2-backend.ts` switches on these values).
pub mod shader {
    /// An `RGBA8UI` texel holding bytes B, G, R, X.
    pub const BGRX8: u32 = 1;
    /// An `RGBA8UI` texel holding bytes R, G, B, X.
    pub const RGBX8: u32 = 2;
    /// An `R16UI` RGB565 word.
    pub const RGB565: u32 = 3;
    /// An `R8` or `RG8` unorm texel: red (and green) as they are.
    pub const UNORM: u32 = 4;
    /// An `R32UI` word with blue in bits 0-9.
    pub const BGR10: u32 = 5;
    /// An `R32UI` word with red in bits 0-9.
    pub const RGB10: u32 = 6;
    /// An `RGBA16UI` texel of half-float bits, reduced to 8 bits
    /// (`reduce_half_bits`).
    pub const HALF: u32 = 7;
    /// A kgpu BO: an `RGBA8` or `RGB8` texture sampled as unorm (its
    /// storage has no byte layout, ruling G9).
    pub const KGPU: u32 = 8;
}

// WebGL 2 enumerants (the WebGL 2 specification's values).
const RGBA8UI: u32 = 0x8d7c;
const RGBA_INTEGER: u32 = 0x8d99;
const R16UI: u32 = 0x8234;
const R32UI: u32 = 0x8236;
const RED_INTEGER: u32 = 0x8d94;
const R8: u32 = 0x8229;
const RED: u32 = 0x1903;
const RG8: u32 = 0x822b;
const RG: u32 = 0x8227;
const RGBA16UI: u32 = 0x8d76;
const UNSIGNED_BYTE: u32 = 0x1401;
const UNSIGNED_SHORT: u32 = 0x1403;
const UNSIGNED_INT: u32 = 0x1405;

/// DRM fourccs (`drm_fourcc.h`).
pub mod fourcc {
    pub const XRGB8888: u32 = 0x3432_5258;
    pub const ARGB8888: u32 = 0x3432_5241;
    pub const XBGR8888: u32 = 0x3432_4258;
    pub const ABGR8888: u32 = 0x3432_4241;
    pub const RGB565: u32 = 0x3631_4752;
    pub const R8: u32 = 0x2020_3852;
    pub const GR88: u32 = 0x3838_5247;
    pub const XRGB2101010: u32 = 0x3033_5258;
    pub const ARGB2101010: u32 = 0x3033_5241;
    pub const XBGR2101010: u32 = 0x3033_4258;
    pub const ABGR2101010: u32 = 0x3033_4241;
    pub const XBGR16161616F: u32 = 0x4834_4258;
    pub const ABGR16161616F: u32 = 0x4834_4241;
}

impl ScanoutDecode {
    /// Every variant, in fourcc table order.
    pub const ALL: [ScanoutDecode; 13] = [
        Self::Xrgb8888, Self::Argb8888, Self::Xbgr8888, Self::Abgr8888, Self::Rgb565, Self::R8, Self::Gr88,
        Self::Xrgb2101010, Self::Argb2101010, Self::Xbgr2101010, Self::Abgr2101010, Self::Xbgr16161616f,
        Self::Abgr16161616f,
    ];

    /// The decode of an ADDFB2 fourcc the primary plane accepts; `None`
    /// for any other (the kernel never queues one).
    pub fn from_fourcc(code: u32) -> Option<Self> {
        Some(match code {
            fourcc::XRGB8888 => Self::Xrgb8888,
            fourcc::ARGB8888 => Self::Argb8888,
            fourcc::XBGR8888 => Self::Xbgr8888,
            fourcc::ABGR8888 => Self::Abgr8888,
            fourcc::RGB565 => Self::Rgb565,
            fourcc::R8 => Self::R8,
            fourcc::GR88 => Self::Gr88,
            fourcc::XRGB2101010 => Self::Xrgb2101010,
            fourcc::ARGB2101010 => Self::Argb2101010,
            fourcc::XBGR2101010 => Self::Xbgr2101010,
            fourcc::ABGR2101010 => Self::Abgr2101010,
            fourcc::XBGR16161616F => Self::Xbgr16161616f,
            fourcc::ABGR16161616F => Self::Abgr16161616f,
            _ => return None,
        })
    }

    pub fn fourcc(self) -> u32 {
        match self {
            Self::Xrgb8888 => fourcc::XRGB8888,
            Self::Argb8888 => fourcc::ARGB8888,
            Self::Xbgr8888 => fourcc::XBGR8888,
            Self::Abgr8888 => fourcc::ABGR8888,
            Self::Rgb565 => fourcc::RGB565,
            Self::R8 => fourcc::R8,
            Self::Gr88 => fourcc::GR88,
            Self::Xrgb2101010 => fourcc::XRGB2101010,
            Self::Argb2101010 => fourcc::ARGB2101010,
            Self::Xbgr2101010 => fourcc::XBGR2101010,
            Self::Abgr2101010 => fourcc::ABGR2101010,
            Self::Xbgr16161616f => fourcc::XBGR16161616F,
            Self::Abgr16161616f => fourcc::ABGR16161616F,
        }
    }

    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::R8 => 1,
            Self::Rgb565 | Self::Gr88 => 2,
            Self::Xbgr16161616f | Self::Abgr16161616f => 8,
            _ => 4,
        }
    }

    pub fn upload(self) -> Upload {
        let (internal_format, format, type_) = match self {
            Self::Xrgb8888 | Self::Argb8888 | Self::Xbgr8888 | Self::Abgr8888 => (RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE),
            Self::Rgb565 => (R16UI, RED_INTEGER, UNSIGNED_SHORT),
            Self::R8 => (R8, RED, UNSIGNED_BYTE),
            Self::Gr88 => (RG8, RG, UNSIGNED_BYTE),
            Self::Xrgb2101010 | Self::Argb2101010 | Self::Xbgr2101010 | Self::Abgr2101010 => {
                (R32UI, RED_INTEGER, UNSIGNED_INT)
            }
            Self::Xbgr16161616f | Self::Abgr16161616f => (RGBA16UI, RGBA_INTEGER, UNSIGNED_SHORT),
        };
        Upload { internal_format, format, type_ }
    }

    /// The present shader's unpack variant (`shader`).
    pub fn shader(self) -> u32 {
        match self {
            Self::Xrgb8888 | Self::Argb8888 => shader::BGRX8,
            Self::Xbgr8888 | Self::Abgr8888 => shader::RGBX8,
            Self::Rgb565 => shader::RGB565,
            Self::R8 | Self::Gr88 => shader::UNORM,
            Self::Xrgb2101010 | Self::Argb2101010 => shader::BGR10,
            Self::Xbgr2101010 | Self::Abgr2101010 => shader::RGB10,
            Self::Xbgr16161616f | Self::Abgr16161616f => shader::HALF,
        }
    }

    /// Whether the variant reads an integer texture (`usampler2D`).
    pub fn integer(self) -> bool {
        matches!(
            self.shader(),
            shader::BGRX8 | shader::RGBX8 | shader::RGB565 | shader::BGR10 | shader::RGB10 | shader::HALF
        )
    }

    /// The 8-bit RGB the present shader shows for one pixel's `bytes` (the
    /// plane's little-endian bytes): the reference the shader is held to,
    /// and the one `host/src/dri/scanout-format.ts` `scanoutRgba` gives.
    pub fn rgb(self, bytes: &[u8]) -> [u8; 3] {
        let word = |n: usize| -> u32 { (0..n).map(|i| u32::from(bytes[i]) << (8 * i)).sum() };
        match self.shader() {
            shader::BGRX8 => [bytes[2], bytes[1], bytes[0]],
            shader::RGBX8 => [bytes[0], bytes[1], bytes[2]],
            shader::RGB565 => {
                let w = word(2);
                let (r, g, b) = (w >> 11, (w >> 5) & 63, w & 31);
                [((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8]
            }
            shader::UNORM => [bytes[0], if self == Self::Gr88 { bytes[1] } else { 0 }, 0],
            shader::BGR10 | shader::RGB10 => {
                let w = word(4);
                let (low, mid, high) = (reduce10(w & 1023), reduce10((w >> 10) & 1023), reduce10((w >> 20) & 1023));
                if self.shader() == shader::BGR10 { [high, mid, low] } else { [low, mid, high] }
            }
            _ => {
                let half = |c: usize| u16::from_le_bytes([bytes[c * 2], bytes[c * 2 + 1]]);
                [reduce_half_bits(half(0)), reduce_half_bits(half(1)), reduce_half_bits(half(2))]
            }
        }
    }
}

/// A 10-bit channel at 8 bits: `round(v * 255 / 1023)`, which no value
/// ties (`scanout-format.ts` `reduce10`).
pub fn reduce10(value: u32) -> u8 {
    ((value * 510 + 1023) / 2046) as u8
}

/// A half-float channel at 8 bits: clamped to [0, 1], NaN as 0,
/// `floor(x * 255 + 0.5)` (`scanout-format.ts` `reduceHalf`).
pub fn reduce_half(bits: u16) -> u8 {
    let exponent = (bits >> 10) & 31;
    let mantissa = f64::from(bits & 1023);
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let value = if exponent == 31 {
        if mantissa != 0.0 { f64::NAN } else { sign * f64::INFINITY }
    } else if exponent == 0 {
        sign * mantissa * libm_pow2(-24)
    } else {
        sign * (1.0 + mantissa / 1024.0) * libm_pow2(i32::from(exponent) - 15)
    };
    if value.is_nan() {
        return 0;
    }
    let clamped = if value < 0.0 { 0.0 } else if value > 1.0 { 1.0 } else { value };
    // floor(x * 255 + 0.5) for x in [0, 1]: the sum is non-negative, so a
    // truncating cast is the floor.
    (clamped * 255.0 + 0.5) as u8
}

/// `reduce_half` in integer arithmetic on the half's bits, as the present
/// shader computes it (Task 8b review M5): negative values and NaN give 0,
/// +Inf and values from 1.0 give 255, and otherwise the value is
/// `M * 2^-k` exactly (M the significand with its implicit bit, k = 24
/// for a subnormal, else 25 - exponent), so `floor(x * 255 + 0.5)` is
/// `(M * 510 + 2^k) >> (k + 1)`, which stays below 2^25.
/// `reduce_half_bits_matches_reduce_half` checks all 65,536 halfs.
pub fn reduce_half_bits(bits: u16) -> u8 {
    let (exponent, mantissa) = (u32::from((bits >> 10) & 31), u32::from(bits & 1023));
    if bits & 0x8000 != 0 {
        return 0;
    }
    if exponent == 31 {
        return if mantissa != 0 { 0 } else { 255 };
    }
    if exponent >= 15 {
        return 255;
    }
    let (m, k) = if exponent == 0 { (mantissa, 24) } else { (mantissa | 1024, 25 - exponent) };
    ((m * 510 + (1 << k)) >> (k + 1)) as u8
}

/// 2^`e` for the small exponents a half has, exactly (no `std` here).
fn libm_pow2(e: i32) -> f64 {
    let mut v = 1.0;
    if e >= 0 {
        for _ in 0..e {
            v *= 2.0;
        }
    } else {
        for _ in 0..-e {
            v /= 2.0;
        }
    }
    v
}

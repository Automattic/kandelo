//! The ETC2 and EAC compressed texture formats (OpenGL ES 3.0.6 §3.8.6,
//! Table 3.19, Annex C), which every ES 3.0 implementation supports, and
//! their decoder.
//!
//! WebGL 2 guarantees none of them: `WEBGL_compressed_texture_etc` is an
//! extension not every browser exposes. The driver therefore decodes
//! each 4x4 block to texels here, on every host alike, and gives the
//! executor an uncompressed image of a sized format WebGL 2 holds and
//! filters in its core (`Format::decoded`). The texture model keeps the compressed
//! internal format as the image's, so every error and query answers as
//! for the compressed image; only the executor sees the decoded one.
//!
//! The decoded formats lose nothing the compressed ones hold, except
//! where noted: ETC2 colors and EAC alpha are 8-bit values, which RGB8,
//! RGBA8 and their sRGB forms hold exactly. The 11-bit EAC channels are
//! held as half floats (R16F, RG16F; WebGL 2 has no core 16-bit
//! normalized format, and R32F does not filter without an extension).
//! An 11-bit unsigned value v is v / 2047 and a signed one v / 1023
//! (Annex C's normalized conversion); a half float has an 11-bit
//! significand, so each value is held within half a unit of the half
//! float's last place: at most 2^-12 (0.000244) in [0.5, 1], half of one
//! 11-bit step, and less below. Distinct 11-bit values stay distinct.

use super::GLenum;
use super::es3;
use alloc::vec::Vec;
use kgpu_stream::tex;

/// How a format's 4x4 block is laid out (Annex C).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// One 64-bit ETC2 color block (C.1).
    Rgb,
    /// One 64-bit ETC2 color block whose bit 33 says whether the block is
    /// opaque, with punchthrough alpha (C.1.5).
    Punchthrough,
    /// A 64-bit EAC alpha block, then an ETC2 color block (C.1.4).
    Rgba,
    /// One 64-bit EAC 11-bit block (C.1.6, C.1.8).
    R11 { signed: bool },
    /// Two 64-bit EAC 11-bit blocks, red then green (C.1.7, C.1.9).
    Rg11 { signed: bool },
}

/// One of Table 3.19's formats, and the image the executor holds for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub internalformat: GLenum,
    /// The bytes of one 4x4 block.
    pub block_bytes: usize,
    /// The sized internal format of the executor's image.
    pub decoded: GLenum,
    /// The format and type of the decoded texels, one of `decoded`'s
    /// Table 3.2 rows.
    pub format: GLenum,
    pub type_: GLenum,
    /// The bytes of one decoded texel.
    pub texel_bytes: usize,
    layout: Layout,
}

const fn format(
    internalformat: GLenum,
    layout: Layout,
    decoded: GLenum,
    (format, type_, texel_bytes): (GLenum, GLenum, usize),
) -> Format {
    let block_bytes = match layout {
        Layout::Rgb | Layout::Punchthrough | Layout::R11 { .. } => 8,
        Layout::Rgba | Layout::Rg11 { .. } => 16,
    };
    Format { internalformat, block_bytes, decoded, format, type_, texel_bytes, layout }
}

const RGB_BYTES: (GLenum, GLenum, usize) = (tex::RGB, tex::UNSIGNED_BYTE, 3);
const RGBA_BYTES: (GLenum, GLenum, usize) = (tex::RGBA, tex::UNSIGNED_BYTE, 4);
const RED_HALVES: (GLenum, GLenum, usize) = (tex::RED, tex::HALF_FLOAT, 2);
const RG_HALVES: (GLenum, GLenum, usize) = (tex::RG, tex::HALF_FLOAT, 4);

/// Table 3.19, in enum order: what `GL_COMPRESSED_TEXTURE_FORMATS`
/// lists in an ES 3.0 context.
pub const FORMATS: [Format; 10] = [
    format(es3::GL_COMPRESSED_R11_EAC, Layout::R11 { signed: false }, tex::R16F, RED_HALVES),
    format(es3::GL_COMPRESSED_SIGNED_R11_EAC, Layout::R11 { signed: true }, tex::R16F, RED_HALVES),
    format(es3::GL_COMPRESSED_RG11_EAC, Layout::Rg11 { signed: false }, tex::RG16F, RG_HALVES),
    format(es3::GL_COMPRESSED_SIGNED_RG11_EAC, Layout::Rg11 { signed: true }, tex::RG16F, RG_HALVES),
    format(es3::GL_COMPRESSED_RGB8_ETC2, Layout::Rgb, tex::RGB8, RGB_BYTES),
    format(es3::GL_COMPRESSED_SRGB8_ETC2, Layout::Rgb, tex::SRGB8, RGB_BYTES),
    format(es3::GL_COMPRESSED_RGB8_PUNCHTHROUGH_ALPHA1_ETC2, Layout::Punchthrough, tex::RGBA8, RGBA_BYTES),
    format(es3::GL_COMPRESSED_SRGB8_PUNCHTHROUGH_ALPHA1_ETC2, Layout::Punchthrough, tex::SRGB8_ALPHA8, RGBA_BYTES),
    format(es3::GL_COMPRESSED_RGBA8_ETC2_EAC, Layout::Rgba, tex::RGBA8, RGBA_BYTES),
    format(es3::GL_COMPRESSED_SRGB8_ALPHA8_ETC2_EAC, Layout::Rgba, tex::SRGB8_ALPHA8, RGBA_BYTES),
];

/// The compressed format `internalformat`, `None` for any other value.
pub fn lookup(internalformat: GLenum) -> Option<&'static Format> {
    FORMATS.iter().find(|f| f.internalformat == internalformat)
}

/// The most bytes one decoded block holds: 16 RGBA8 texels.
pub const MAX_BLOCK_TEXEL_BYTES: usize = 16 * 4;

impl Format {
    /// The bytes of a `width`x`height`x`depth` image in this format (ES
    /// 3.0.6 §3.8.6: whole 4x4 blocks, each layer's in turn), `None` for
    /// a negative size.
    pub fn image_bytes(&self, width: i32, height: i32, depth: i32) -> Option<u64> {
        if width < 0 || height < 0 || depth < 0 {
            return None;
        }
        let blocks = |v: i32| (v as u64).div_ceil(4);
        Some(blocks(width) * blocks(height) * depth as u64 * self.block_bytes as u64)
    }

    /// Decodes one block's `block_bytes` into its 16 texels, row by row
    /// (texel (x, y) at `(4 * y + x) * texel_bytes`), in `format` and
    /// `type_`.
    pub fn decode_block(&self, block: &[u8], out: &mut [u8; MAX_BLOCK_TEXEL_BYTES]) {
        let word = |i: usize| u64::from_be_bytes(block[8 * i..8 * i + 8].try_into().expect("an 8-byte word"));
        match self.layout {
            Layout::Rgb | Layout::Punchthrough => {
                let texels = etc2(word(0), self.layout == Layout::Punchthrough);
                let n = self.texel_bytes;
                for (i, t) in texels.iter().enumerate() {
                    out[i * n..i * n + n].copy_from_slice(&t[..n]);
                }
            }
            Layout::Rgba => {
                let alpha = eac8(word(0));
                for (i, t) in etc2(word(1), false).iter().enumerate() {
                    out[i * 4..i * 4 + 4].copy_from_slice(&[t[0], t[1], t[2], alpha[i]]);
                }
            }
            Layout::R11 { signed } => {
                for (i, v) in eac11(word(0), signed).into_iter().enumerate() {
                    out[i * 2..i * 2 + 2].copy_from_slice(&half(v, signed));
                }
            }
            Layout::Rg11 { signed } => {
                let (r, g) = (eac11(word(0), signed), eac11(word(1), signed));
                for i in 0..16 {
                    out[i * 4..i * 4 + 2].copy_from_slice(&half(r[i], signed));
                    out[i * 4 + 2..i * 4 + 4].copy_from_slice(&half(g[i], signed));
                }
            }
        }
    }

    /// The decoded texels of part of a compressed region `width` x
    /// `height` x `depth` texels in size whose blocks `src` holds (whole
    /// blocks, row by row, layer by layer, as §3.8.6 lays them out):
    /// layers `layers` and texel rows `rows` of each, in tight rows of
    /// `width` texels, layer after layer. Texels of a block past the
    /// region's width or height are dropped. `None` if the copy cannot
    /// be allocated.
    pub fn decode_region(
        &self,
        src: &[u8],
        (width, height): (usize, usize),
        layers: core::ops::Range<usize>,
        rows: core::ops::Range<usize>,
    ) -> Option<Vec<u8>> {
        let (wide, high) = (width.div_ceil(4), height.div_ceil(4));
        let n = self.texel_bytes;
        let row = width * n;
        let len = layers.len() * rows.len() * row;
        let mut out = super::format::staging(len)?;
        out.resize(len, 0);
        let mut block = [0u8; MAX_BLOCK_TEXEL_BYTES];
        for (l, z) in layers.enumerate() {
            for by in rows.start / 4..rows.end.div_ceil(4) {
                for bx in 0..wide {
                    let at = ((z * high + by) * wide + bx) * self.block_bytes;
                    self.decode_block(&src[at..at + self.block_bytes], &mut block);
                    let x = bx * 4;
                    let span = (width - x).min(4) * n;
                    for y in (by * 4).max(rows.start)..(by * 4 + 4).min(rows.end) {
                        let from = (y - by * 4) * 4 * n;
                        let to = (l * rows.len() + y - rows.start) * row + x * n;
                        out[to..to + span].copy_from_slice(&block[from..from + span]);
                    }
                }
            }
        }
        Some(out)
    }
}

/// Bits `hi` down to `lo` of `v`.
fn bits(v: u64, hi: u32, lo: u32) -> i32 {
    ((v >> lo) & ((1 << (hi - lo + 1)) - 1)) as i32
}

fn bit(v: u64, n: u32) -> i32 {
    bits(v, n, n)
}

/// A 4-, 5-, 6- or 7-bit component widened to 8 bits by repeating its
/// high bits below it (Annex C).
fn widen(c: i32, width: u32) -> i32 {
    (c << (8 - width)) | (c >> (2 * width - 8))
}

fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// The ETC1 intensity modifier tables (Table C.5): each codeword's small
/// and large modifier.
const MODIFIERS: [[i32; 2]; 8] = [[2, 8], [5, 17], [9, 29], [13, 42], [18, 60], [24, 80], [33, 106], [47, 183]];

/// The T and H modes' distances (Table C.6).
const DISTANCES: [i32; 8] = [3, 6, 11, 16, 23, 32, 41, 64];

/// A transparent punchthrough texel: every component 0 (C.1.5).
const TRANSPARENT: [u8; 4] = [0; 4];

/// The 2-bit index of texel (x, y): its high bit at 16 + 4x + y, its low
/// bit at 4x + y (texels are numbered down each column).
fn index(block: u64, x: usize, y: usize) -> usize {
    let i = (4 * x + y) as u32;
    (bit(block, 16 + i) << 1 | bit(block, i)) as usize
}

/// `base` moved by `d` in each component, clamped (C.1.1).
fn offset(base: [i32; 3], d: i32) -> [u8; 4] {
    [clamp8(base[0] + d), clamp8(base[1] + d), clamp8(base[2] + d), 255]
}

/// The 16 RGBA texels, row by row, of ETC2 color block `block` (C.1.1
/// to C.1.3, and C.1.5 for `punchthrough`). Bit 33 is the differential
/// bit, or with punchthrough alpha the opaque bit, which also makes every
/// block differential.
fn etc2(block: u64, punchthrough: bool) -> [[u8; 4]; 16] {
    let flag = bit(block, 33) == 1;
    let opaque = !punchthrough || flag;
    let mut out = [[0u8; 4]; 16];
    let paint = |out: &mut [[u8; 4]; 16], colors: [[u8; 4]; 4]| {
        for (i, texel) in out.iter_mut().enumerate() {
            let k = index(block, i % 4, i / 4);
            *texel = if !opaque && k == 2 { TRANSPARENT } else { colors[k] };
        }
    };
    if !punchthrough && !flag {
        // Individual mode: two 4-bit base colors.
        let c1 = [bits(block, 63, 60), bits(block, 55, 52), bits(block, 47, 44)].map(|c| widen(c, 4));
        let c2 = [bits(block, 59, 56), bits(block, 51, 48), bits(block, 43, 40)].map(|c| widen(c, 4));
        subblocks(block, [c1, c2], true, &mut out);
        return out;
    }
    let signed3 = |v: i32| (v << 29) >> 29;
    let base = [bits(block, 63, 59), bits(block, 55, 51), bits(block, 47, 43)];
    let delta = [bits(block, 58, 56), bits(block, 50, 48), bits(block, 42, 40)].map(signed3);
    let overflows = |i: usize| !(0..32).contains(&(base[i] + delta[i]));
    if overflows(0) {
        // T mode (C.1.2).
        let r1 = bits(block, 60, 59) << 2 | bits(block, 57, 56);
        let c1 = [r1, bits(block, 55, 52), bits(block, 51, 48)].map(|c| widen(c, 4));
        let c2 = [bits(block, 47, 44), bits(block, 43, 40), bits(block, 39, 36)].map(|c| widen(c, 4));
        let d = DISTANCES[(bits(block, 35, 34) << 1 | bit(block, 32)) as usize];
        paint(&mut out, [offset(c1, 0), offset(c2, d), offset(c2, 0), offset(c2, -d)]);
    } else if overflows(1) {
        // H mode (C.1.3): the order of the two colors gives the distance
        // index its low bit.
        let c1 = [
            bits(block, 62, 59),
            bits(block, 58, 56) << 1 | bit(block, 52),
            bit(block, 51) << 3 | bits(block, 49, 47),
        ];
        let c2 = [bits(block, 46, 43), bits(block, 42, 39), bits(block, 38, 35)];
        let value = |c: [i32; 3]| c[0] << 8 | c[1] << 4 | c[2];
        let low = (value(c1) >= value(c2)) as i32;
        let d = DISTANCES[(bit(block, 34) << 2 | bit(block, 32) << 1 | low) as usize];
        let (c1, c2) = (c1.map(|c| widen(c, 4)), c2.map(|c| widen(c, 4)));
        paint(&mut out, [offset(c1, d), offset(c1, -d), offset(c2, d), offset(c2, -d)]);
    } else if overflows(2) {
        // Planar mode (C.1.4): three colors, interpolated; always opaque.
        let o = [
            widen(bits(block, 62, 57), 6),
            widen(bit(block, 56) << 6 | bits(block, 54, 49), 7),
            widen(bit(block, 48) << 5 | bits(block, 44, 43) << 3 | bits(block, 41, 39), 6),
        ];
        let h = [
            widen(bits(block, 38, 34) << 1 | bit(block, 32), 6),
            widen(bits(block, 31, 25), 7),
            widen(bits(block, 24, 19), 6),
        ];
        let v = [widen(bits(block, 18, 13), 6), widen(bits(block, 12, 6), 7), widen(bits(block, 5, 0), 6)];
        for (i, texel) in out.iter_mut().enumerate() {
            let (x, y) = ((i % 4) as i32, (i / 4) as i32);
            let c = |k: usize| clamp8((x * (h[k] - o[k]) + y * (v[k] - o[k]) + 4 * o[k] + 2) >> 2);
            *texel = [c(0), c(1), c(2), 255];
        }
    } else {
        // Differential mode: a 5-bit base color and a 3-bit signed
        // difference to the second.
        let c1 = base.map(|c| widen(c, 5));
        let c2 = [0, 1, 2].map(|i| widen(base[i] + delta[i], 5));
        subblocks(block, [c1, c2], opaque, &mut out);
    }
    out
}

/// The individual and differential modes' texels (C.1.1): two 2x4 or
/// 4x2 subblocks (the flip bit, 32, says which), each a base color moved
/// by one of its table's modifiers. A non-opaque punchthrough block has
/// no small modifier and makes index 2 transparent (C.1.5).
fn subblocks(block: u64, base: [[i32; 3]; 2], opaque: bool, out: &mut [[u8; 4]; 16]) {
    let flip = bit(block, 32) == 1;
    let tables = [bits(block, 39, 37), bits(block, 36, 34)].map(|t| MODIFIERS[t as usize]);
    for (i, texel) in out.iter_mut().enumerate() {
        let (x, y) = (i % 4, i / 4);
        let second = if flip { y >= 2 } else { x >= 2 } as usize;
        let [small, large] = tables[second];
        let modifier = match index(block, x, y) {
            0 if opaque => small,
            0 => 0,
            1 => large,
            2 if opaque => -small,
            2 => {
                *texel = TRANSPARENT;
                continue;
            }
            _ => -large,
        };
        *texel = offset(base[second], modifier);
    }
}

/// The EAC modifier tables (Table C.10).
const EAC_MODIFIERS: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];

/// An EAC block's base codeword (bits 63-56), multiplier (55-52) and
/// each texel's modifier, row by row: its table (51-48) at the texel's
/// 3-bit index, which texel i of a column-major numbering holds at bits
/// 47 - 3i to 45 - 3i.
fn eac(block: u64) -> (i32, i32, [i32; 16]) {
    let table = EAC_MODIFIERS[bits(block, 51, 48) as usize];
    let mut modifiers = [0; 16];
    for (i, m) in modifiers.iter_mut().enumerate() {
        let n = (4 * (i % 4) + i / 4) as u32;
        *m = table[bits(block, 47 - 3 * n, 45 - 3 * n) as usize];
    }
    (bits(block, 63, 56), bits(block, 55, 52), modifiers)
}

/// The 16 alpha values, row by row, of EAC alpha block `block` (C.1.4).
fn eac8(block: u64) -> [u8; 16] {
    let (base, multiplier, modifiers) = eac(block);
    modifiers.map(|m| clamp8(base + m * multiplier))
}

/// The 16 11-bit values, row by row, of EAC block `block` (C.1.6 to
/// C.1.9): unsigned in 0..=2047, or signed in -1023..=1023, with a base
/// codeword of -128 taken as -127. A multiplier of 0 scales the modifier
/// by 1/8 instead of by 8.
fn eac11(block: u64, signed: bool) -> [i32; 16] {
    let (base, multiplier, modifiers) = eac(block);
    let scale = |m: i32| if multiplier == 0 { m } else { m * multiplier * 8 };
    if signed {
        let base = ((base << 24) >> 24).max(-127);
        modifiers.map(|m| (base * 8 + scale(m)).clamp(-1023, 1023))
    } else {
        modifiers.map(|m| (base * 8 + 4 + scale(m)).clamp(0, 2047))
    }
}

/// The half float little-endian bytes of normalized 11-bit value `v`.
fn half(v: i32, signed: bool) -> [u8; 2] {
    let f = if signed { v as f32 / 1023.0 } else { v as f32 / 2047.0 };
    tex::f32_to_half(f).to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widening_repeats_the_high_bits() {
        assert_eq!([widen(0xF, 4), widen(0x8, 4), widen(0x1F, 5), widen(0x10, 5)], [255, 136, 255, 132]);
        assert_eq!([widen(0x3F, 6), widen(0x20, 6), widen(0x7F, 7), widen(0x40, 7)], [255, 130, 255, 129]);
    }

    #[test]
    fn image_bytes_count_whole_blocks() {
        let rgb = lookup(es3::GL_COMPRESSED_RGB8_ETC2).unwrap();
        let rgba = lookup(es3::GL_COMPRESSED_RGBA8_ETC2_EAC).unwrap();
        assert_eq!(rgb.image_bytes(16, 16, 1), Some(128));
        assert_eq!(rgba.image_bytes(18, 18, 1), Some(400));
        assert_eq!(rgba.image_bytes(1, 1, 3), Some(48));
        assert_eq!(rgb.image_bytes(0, 5, 1), Some(0));
        assert_eq!(rgb.image_bytes(-1, 0, 1), None);
    }

    // Each table's blocks were decoded by dEQP's ETC2/EAC reference
    // decoder (VK-GL-CTS a119e62de3, tcuCompressedTexture.cpp), and its
    // texels, row by row, are what these tables hold: one block per ETC2
    // mode (individual, individual flipped, differential, T, H with each
    // order of its colors, planar, and T and H at the largest distance), punchthrough alpha opaque and not in
    // each mode, and EAC blocks with multiplier 0 and values clamped at
    // both ends.
    const RGB_VECTORS: [(u64, [[u8; 4]; 16]); 9] = [
        (0xA35CF0789C3A5E17, [
            [212, 127, 255, 255], [128, 43, 213, 255], [84, 237, 33, 255], [0, 98, 0, 255],
            [128, 43, 213, 255], [157, 72, 242, 255], [157, 255, 106, 255], [84, 237, 33, 255],
            [212, 127, 255, 255], [183, 98, 255, 255], [0, 98, 0, 255], [157, 255, 106, 255],
            [157, 72, 242, 255], [183, 98, 255, 255], [0, 98, 0, 255], [18, 171, 0, 255],
        ]),
        (0xA35CF0799C3A5E17, [
            [212, 127, 255, 255], [128, 43, 213, 255], [183, 98, 255, 255], [128, 43, 213, 255],
            [128, 43, 213, 255], [157, 72, 242, 255], [212, 127, 255, 255], [183, 98, 255, 255],
            [157, 255, 106, 255], [84, 237, 33, 255], [0, 98, 0, 255], [157, 255, 106, 255],
            [18, 171, 0, 255], [84, 237, 33, 255], [0, 98, 0, 255], [18, 171, 0, 255],
        ]),
        (0x52A5295F0F0F33CC, [
            [73, 156, 32, 255], [91, 174, 50, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [73, 156, 32, 255], [91, 174, 50, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [52, 93, 2, 255], [146, 187, 96, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [52, 93, 2, 255], [146, 187, 96, 255],
        ]),
        (0xF97A3C9BA5A50FF0, [
            [51, 204, 153, 255], [83, 236, 185, 255], [19, 172, 121, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [19, 172, 121, 255], [83, 236, 185, 255], [51, 204, 153, 255],
            [51, 204, 153, 255], [83, 236, 185, 255], [19, 172, 121, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [19, 172, 121, 255], [83, 236, 185, 255], [51, 204, 153, 255],
        ]),
        (0x33F9AECE6C39E1D2, [
            [117, 253, 185, 255], [53, 189, 121, 255], [70, 87, 155, 255], [134, 151, 219, 255],
            [70, 87, 155, 255], [117, 253, 185, 255], [134, 151, 219, 255], [53, 189, 121, 255],
            [134, 151, 219, 255], [70, 87, 155, 255], [117, 253, 185, 255], [53, 189, 121, 255],
            [117, 253, 185, 255], [70, 87, 155, 255], [117, 253, 185, 255], [70, 87, 155, 255],
        ]),
        (0x33F9BECE6C39E1D2, [
            [142, 244, 176, 255], [96, 198, 130, 255], [79, 96, 164, 255], [125, 142, 210, 255],
            [79, 96, 164, 255], [142, 244, 176, 255], [125, 142, 210, 255], [96, 198, 130, 255],
            [125, 142, 210, 255], [79, 96, 164, 255], [142, 244, 176, 255], [96, 198, 130, 255],
            [142, 244, 176, 255], [79, 96, 164, 255], [142, 244, 176, 255], [79, 96, 164, 255],
        ]),
        (0x2B35F9DA9E3779B9, [
            [85, 181, 239, 255], [108, 176, 185, 255], [132, 170, 132, 255], [155, 165, 78, 255],
            [124, 187, 237, 255], [147, 182, 183, 255], [170, 176, 130, 255], [193, 171, 76, 255],
            [162, 193, 235, 255], [185, 188, 181, 255], [209, 182, 128, 255], [232, 177, 74, 255],
            [201, 199, 233, 255], [224, 194, 179, 255], [247, 188, 126, 255], [255, 183, 72, 255],
        ]),
        (0xF97A3C9FA5A50FF0, [
            [51, 204, 153, 255], [115, 255, 217, 255], [0, 140, 89, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [0, 140, 89, 255], [115, 255, 217, 255], [51, 204, 153, 255],
            [51, 204, 153, 255], [115, 255, 217, 255], [0, 140, 89, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [0, 140, 89, 255], [115, 255, 217, 255], [51, 204, 153, 255],
        ]),
        (0x33F9AECF6C39E1D2, [
            [149, 255, 217, 255], [21, 157, 89, 255], [38, 55, 123, 255], [166, 183, 251, 255],
            [38, 55, 123, 255], [149, 255, 217, 255], [166, 183, 251, 255], [21, 157, 89, 255],
            [166, 183, 251, 255], [38, 55, 123, 255], [149, 255, 217, 255], [21, 157, 89, 255],
            [149, 255, 217, 255], [38, 55, 123, 255], [149, 255, 217, 255], [38, 55, 123, 255],
        ]),
    ];
    const PUNCHTHROUGH_VECTORS: [(u64, [[u8; 4]; 16]); 5] = [
        (0x52A5295F0F0F33CC, [
            [73, 156, 32, 255], [91, 174, 50, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [73, 156, 32, 255], [91, 174, 50, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [52, 93, 2, 255], [146, 187, 96, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [52, 93, 2, 255], [146, 187, 96, 255],
        ]),
        (0x52A5295D0F0F33CC, [
            [0, 0, 0, 0], [82, 165, 41, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [0, 0, 0, 0], [82, 165, 41, 255], [53, 136, 12, 255], [111, 194, 70, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [0, 0, 0, 0], [99, 140, 49, 255],
            [0, 0, 0, 255], [255, 255, 232, 255], [0, 0, 0, 0], [99, 140, 49, 255],
        ]),
        (0xF97A3C99A5A50FF0, [
            [0, 0, 0, 0], [83, 236, 185, 255], [19, 172, 121, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [19, 172, 121, 255], [83, 236, 185, 255], [0, 0, 0, 0],
            [0, 0, 0, 0], [83, 236, 185, 255], [19, 172, 121, 255], [221, 119, 170, 255],
            [221, 119, 170, 255], [19, 172, 121, 255], [83, 236, 185, 255], [0, 0, 0, 0],
        ]),
        (0x33F9AECC6C39E1D2, [
            [0, 0, 0, 0], [53, 189, 121, 255], [70, 87, 155, 255], [134, 151, 219, 255],
            [70, 87, 155, 255], [0, 0, 0, 0], [134, 151, 219, 255], [53, 189, 121, 255],
            [134, 151, 219, 255], [70, 87, 155, 255], [0, 0, 0, 0], [53, 189, 121, 255],
            [0, 0, 0, 0], [70, 87, 155, 255], [0, 0, 0, 0], [70, 87, 155, 255],
        ]),
        (0x2B35F9D89E3779B9, [
            [85, 181, 239, 255], [108, 176, 185, 255], [132, 170, 132, 255], [155, 165, 78, 255],
            [124, 187, 237, 255], [147, 182, 183, 255], [170, 176, 130, 255], [193, 171, 76, 255],
            [162, 193, 235, 255], [185, 188, 181, 255], [209, 182, 128, 255], [232, 177, 74, 255],
            [201, 199, 233, 255], [224, 194, 179, 255], [247, 188, 126, 255], [255, 183, 72, 255],
        ]),
    ];
    const ALPHA_VECTORS: [(u64, [u8; 16]); 2] = [
        (0x8035123456789ABC, [119, 101, 95, 146, 134, 107, 152, 101, 134, 101, 107, 158, 95, 152, 107, 134]),
        (0xF0F0FEDCBA987654, [255, 255, 255, 15, 255, 105, 255, 150, 255, 255, 195, 105, 255, 105, 255, 255]),
    ];
    const R11_VECTORS: [(u64, [i32; 16]); 4] = [
        (0x8035123456789ABC, [
            956, 812, 764, 1172, 1076, 860, 1220, 812,
            1076, 812, 860, 1268, 764, 1220, 860, 1076,
        ]),
        (0x8005123456789ABC, [
            1025, 1019, 1017, 1034, 1030, 1021, 1036, 1019,
            1030, 1019, 1021, 1038, 1017, 1036, 1021, 1030,
        ]),
        (0xFFF0FEDCBA987654, [
            2047, 2047, 2047, 244, 2047, 964, 2047, 1324,
            2047, 2047, 1684, 964, 2047, 964, 2047, 2047,
        ]),
        (0x00F0FEDCBA987654, [
            1684, 964, 244, 0, 1684, 0, 964, 0,
            604, 1684, 0, 0, 604, 0, 1684, 244,
        ]),
    ];
    const SIGNED_R11_VECTORS: [(u64, [i32; 16]); 4] = [
        (0x80F0123456789ABC, [
            -1023, -1023, -1023, -416, -776, -1023, -56, -1023,
            -776, -1023, -1023, 664, -1023, -56, -1023, -776,
        ]),
        (0x7FF0FEDCBA987654, [
            1023, 1023, 1023, -784, 1023, -64, 1023, 296,
            1023, 1023, 656, -64, 1023, -64, 1023, 1023,
        ]),
        (0xC005123456789ABC, [
            -515, -521, -523, -506, -510, -519, -504, -521,
            -510, -521, -519, -502, -523, -504, -519, -510,
        ]),
        (0x8035123456789ABC, [
            -1023, -1023, -1023, -872, -968, -1023, -824, -1023,
            -968, -1023, -1023, -776, -1023, -824, -1023, -968,
        ]),
    ];

    fn decoded(f: GLenum, block: &[u8]) -> [u8; MAX_BLOCK_TEXEL_BYTES] {
        let mut out = [0; MAX_BLOCK_TEXEL_BYTES];
        lookup(f).unwrap().decode_block(block, &mut out);
        out
    }

    #[test]
    fn etc2_color_blocks_decode_as_the_reference_does() {
        for (block, want) in RGB_VECTORS {
            for f in [es3::GL_COMPRESSED_RGB8_ETC2, es3::GL_COMPRESSED_SRGB8_ETC2] {
                let got = decoded(f, &block.to_be_bytes());
                let want: Vec<u8> = want.iter().flat_map(|t| t[..3].iter().copied()).collect();
                assert_eq!(got[..48], want[..], "{block:#018x}");
            }
        }
    }

    #[test]
    fn punchthrough_blocks_decode_as_the_reference_does() {
        for (block, want) in PUNCHTHROUGH_VECTORS {
            for f in [
                es3::GL_COMPRESSED_RGB8_PUNCHTHROUGH_ALPHA1_ETC2,
                es3::GL_COMPRESSED_SRGB8_PUNCHTHROUGH_ALPHA1_ETC2,
            ] {
                assert_eq!(decoded(f, &block.to_be_bytes()), *want.as_flattened(), "{block:#018x}");
            }
        }
        // Bit 33 set: an opaque block decodes as plain ETC2 does.
        assert_eq!(PUNCHTHROUGH_VECTORS[0].1, RGB_VECTORS[2].1);
    }

    #[test]
    fn eac_alpha_blocks_decode_as_the_reference_does() {
        // An RGBA8 block is the alpha block, then a color block.
        let color = RGB_VECTORS[6];
        for (alpha, want) in ALPHA_VECTORS {
            let block = [alpha.to_be_bytes(), color.0.to_be_bytes()].concat();
            let got = decoded(es3::GL_COMPRESSED_RGBA8_ETC2_EAC, &block);
            assert_eq!(got, decoded(es3::GL_COMPRESSED_SRGB8_ALPHA8_ETC2_EAC, &block));
            for i in 0..16 {
                assert_eq!(got[4 * i..4 * i + 4], [color.1[i][0], color.1[i][1], color.1[i][2], want[i]], "{i}");
            }
        }
    }

    #[test]
    fn eac_11_bit_values_are_the_references() {
        for (block, want) in R11_VECTORS {
            assert_eq!(eac11(block, false), want, "{block:#018x}");
        }
        for (block, want) in SIGNED_R11_VECTORS {
            assert_eq!(eac11(block, true), want, "{block:#018x}");
        }
    }

    /// The half float that `v` of `max` reaches the executor as.
    fn half_of(v: i32, max: f32) -> [u8; 2] {
        tex::f32_to_half(v as f32 / max).to_le_bytes()
    }

    #[test]
    fn eac_11_bit_blocks_decode_to_half_floats() {
        for (signed, vectors, max, f) in [
            (false, R11_VECTORS, 2047.0, es3::GL_COMPRESSED_R11_EAC),
            (true, SIGNED_R11_VECTORS, 1023.0, es3::GL_COMPRESSED_SIGNED_R11_EAC),
        ] {
            for (block, want) in vectors {
                let got = decoded(f, &block.to_be_bytes());
                let want: Vec<u8> = want.iter().flat_map(|&v| half_of(v, max)).collect();
                assert_eq!(got[..32], want[..], "{signed} {block:#018x}");
            }
            // Red, then green: two blocks.
            let rg = if signed { es3::GL_COMPRESSED_SIGNED_RG11_EAC } else { es3::GL_COMPRESSED_RG11_EAC };
            let (r, g) = (vectors[0], vectors[2]);
            let got = decoded(rg, &[r.0.to_be_bytes(), g.0.to_be_bytes()].concat());
            for i in 0..16 {
                assert_eq!(got[4 * i..4 * i + 4], [half_of(r.1[i], max), half_of(g.1[i], max)].concat(), "{i}");
            }
        }
        // The clamped ends are exactly 0, 1 and -1.
        let h = |f: f32| tex::f32_to_half(f).to_le_bytes();
        assert_eq!([half_of(0, 2047.0), half_of(2047, 2047.0), half_of(-1023, 1023.0)], [h(0.0), h(1.0), h(-1.0)]);
    }

    #[test]
    fn half_floats_hold_every_11_bit_value_within_half_a_step() {
        // The precision the module docs state: within 2^-12 of v / 2047
        // and v / 1023, and distinct values stay distinct.
        let value = |bytes: [u8; 2]| {
            let h = u16::from_le_bytes(bytes);
            let (sign, exp, mant) = (h >> 15, (h >> 10) & 0x1f, h & 0x3ff);
            let m = if exp == 0 { f64::from(mant) / 1024.0 * 2f64.powi(-14) } else {
                (1.0 + f64::from(mant) / 1024.0) * 2f64.powi(i32::from(exp) - 15)
            };
            if sign == 1 { -m } else { m }
        };
        for (range, max) in [(0..=2047, 2047.0), (-1023..=1023, 1023.0)] {
            let mut last = None;
            for v in range {
                let held = value(half_of(v, max as f32));
                assert!((held - f64::from(v) / max).abs() <= 2f64.powi(-12), "{v} / {max}");
                assert!(last.is_none_or(|l| l < held), "{v} / {max}");
                last = Some(held);
            }
        }
    }

    #[test]
    fn regions_crop_partial_blocks_and_select_rows_and_layers() {
        // A 6x5x2 RGB8 region: 2x2 blocks per layer, each block one color
        // (an individual block whose indices all choose the small
        // positive modifier). Texels past 6x5 are dropped.
        let f = lookup(es3::GL_COMPRESSED_RGB8_ETC2).unwrap();
        let solid = |c: u8| [c << 4 | c, c << 4 | c, c << 4 | c, 0, 0, 0, 0, 0];
        let src: Vec<u8> = (1..=8).flat_map(solid).collect();
        let color = |c: u8| clamp8(widen(i32::from(c), 4) + 2);
        let texel = |z: usize, x: usize, y: usize| color((z * 4 + (y / 4) * 2 + x / 4 + 1) as u8);
        let all = f.decode_region(&src, (6, 5), 0..2, 0..5).unwrap();
        assert_eq!(all.len(), 6 * 5 * 2 * 3);
        for z in 0..2 {
            for y in 0..5 {
                for x in 0..6 {
                    let at = ((z * 5 + y) * 6 + x) * 3;
                    assert_eq!(all[at..at + 3], [texel(z, x, y); 3], "{z} {x} {y}");
                }
            }
        }
        // Rows 4..5 of layer 1 alone.
        let part = f.decode_region(&src, (6, 5), 1..2, 4..5).unwrap();
        assert_eq!(part[..], all[(5 + 4) * 18..(5 + 5) * 18]);
    }
}

//! Pixel formats and the client-memory layout of pixel rectangles
//! (GLES 2.0.25 §3.6.2, Tables 3.2-3.7).
//!
//! Ownership: the GL calls that take a format and type (`texture`) validate
//! them here, and lower client rows to what the stream carries: every
//! upload is repacked to tight rows (`kgpu_stream::tex`), so the executor
//! always uploads with `UNPACK_ALIGNMENT` 1 and never learns the client's
//! alignment. A sub-image whose type differs from its image's is converted
//! to the image's type here, since WebGL 2 accepts only the image's own
//! (GLES 2.0 allows any type that matches the format, §3.7.2).
//!
//! The table of valid pairs is `kgpu_stream::tex::PIXEL_FORMATS`, which the
//! executor checks against too.

use super::*;
use alloc::vec::Vec;
use kgpu_stream::tex;

/// The bytes per pixel of `format` and `type_`, or the error a pixel
/// command records (§2.5, §3.6.2): `GL_INVALID_ENUM` for a format or type
/// that is not one of Tables 3.2 and 3.3, `GL_INVALID_OPERATION` for a
/// pair Table 3.4 does not list (a packed type of the wrong format).
pub fn pixel_size(format: GLenum, type_: GLenum) -> Result<usize, GLenum> {
    if !tex::FORMATS.contains(&format) || !tex::TYPES.contains(&type_) {
        return Err(GL_INVALID_ENUM);
    }
    tex::bytes_per_pixel(format, type_).map(|b| b as usize).ok_or(GL_INVALID_OPERATION)
}

/// The distance in bytes between rows of `row` bytes in client memory
/// under `alignment` (§3.6.2, equation 3.10). Elements are 1 or 2 bytes
/// and alignments 1, 2, 4 or 8, so the row is padded up to a multiple of
/// the alignment whenever the element is smaller than it, and is one
/// already otherwise.
pub fn client_stride(row: usize, alignment: i32) -> usize {
    row.next_multiple_of(alignment as usize)
}

/// Copies a `width`x`height` rectangle of `bpp`-byte pixels from client
/// memory laid out under `alignment` into tight rows, or `None` if the
/// staging buffer cannot be allocated.
///
/// # Safety
/// `pixels` is readable for `height` rows of `width * bpp` bytes, each but
/// the last padded to `alignment`, as GLES requires of the caller.
pub unsafe fn repack(pixels: *const u8, width: usize, height: usize, bpp: usize, alignment: i32) -> Option<Vec<u8>> {
    let row = width * bpp;
    let stride = client_stride(row, alignment);
    let mut tight = staging(row * height)?;
    for r in 0..height {
        // SAFETY: row r starts r strides in, and holds `row` bytes.
        let src = unsafe { core::slice::from_raw_parts(pixels.add(r * stride), row) };
        tight.extend_from_slice(src);
    }
    Some(tight)
}

/// An empty staging buffer with room for `len` bytes, or `None` if the
/// heap cannot supply it.
pub fn staging(len: usize) -> Option<Vec<u8>> {
    #[cfg(test)]
    if FAIL_STAGING.with(|n| n.replace(n.get().saturating_sub(1))) > 0 {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    Some(bytes)
}

#[cfg(test)]
std::thread_local! {
    /// How many of this thread's next staging allocations fail, so tests
    /// can reach the out-of-memory paths.
    static FAIL_STAGING: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// Makes this thread's next `n` staging allocations fail.
#[cfg(test)]
pub(crate) fn fail_staging(n: usize) {
    FAIL_STAGING.with(|f| f.set(n));
}

/// The components of one pixel of an RGB or RGBA `type_`, each as
/// (value, bits), from its little-endian bytes. A packed type's first
/// component is in the most significant bits (Table 3.6).
fn unpack(type_: GLenum, components: usize, p: &[u8]) -> [(u32, u32); 4] {
    let mut out = [(0, 8); 4];
    let fields: &[u32] = match type_ {
        GL_UNSIGNED_SHORT_5_6_5 => &[5, 6, 5],
        GL_UNSIGNED_SHORT_4_4_4_4 => &[4, 4, 4, 4],
        GL_UNSIGNED_SHORT_5_5_5_1 => &[5, 5, 5, 1],
        _ => {
            for (i, slot) in out.iter_mut().enumerate().take(components) {
                *slot = (u32::from(p[i]), 8);
            }
            return out;
        }
    };
    let packed = u32::from(u16::from_le_bytes([p[0], p[1]]));
    let mut shift = 16;
    for (slot, &bits) in out.iter_mut().zip(fields) {
        shift -= bits;
        *slot = ((packed >> shift) & ((1 << bits) - 1), bits);
    }
    out
}

/// `value` of `from` bits as the nearest value of `to` bits, both unsigned
/// normalized (§2.1.2 to float, then §3.7.1's round to nearest).
fn rescale(value: u32, from: u32, to: u32) -> u32 {
    let (max_from, max_to) = ((1u32 << from) - 1, (1u32 << to) - 1);
    (value * max_to * 2 + max_from) / (max_from * 2)
}

/// The components a pixel of `format` holds (Table 3.3).
pub fn component_count(format: GLenum) -> usize {
    match format {
        GL_RGBA => 4,
        GL_RGB => 3,
        GL_LUMINANCE_ALPHA | GL_RG_EXT => 2,
        _ => 1,
    }
}

/// Converts tight `format` pixels of type `from` to type `to`, both valid
/// for `format`. A sub-image's type need not be its image's (§3.7.2), and
/// with `GL_OES_texture_half_float` every format has two types: a half
/// float to or from a fixed-point type goes through floating point
/// (§2.1.2, clamped to [0, 1] and rounded to nearest into fixed point,
/// rounded to nearest even into a half). Between fixed-point types (RGB
/// and RGBA only) the components are rescaled directly.
pub fn convert(tight: &[u8], format: GLenum, from: GLenum, to: GLenum) -> Option<Vec<u8>> {
    if from == GL_HALF_FLOAT_OES || to == GL_HALF_FLOAT_OES {
        return convert_through_float(tight, format, from, to);
    }
    let components = if format == GL_RGBA { 4 } else { 3 };
    let (src_bpp, dst_bpp) = (pixel_size(format, from).ok()?, pixel_size(format, to).ok()?);
    let fields: &[u32] = match to {
        GL_UNSIGNED_SHORT_5_6_5 => &[5, 6, 5],
        GL_UNSIGNED_SHORT_4_4_4_4 => &[4, 4, 4, 4],
        GL_UNSIGNED_SHORT_5_5_5_1 => &[5, 5, 5, 1],
        _ => &[8, 8, 8, 8],
    };
    let pixels = tight.len() / src_bpp;
    let mut out = staging(pixels * dst_bpp)?;
    for p in tight.chunks_exact(src_bpp) {
        let c = unpack(from, components, p);
        if to == GL_UNSIGNED_BYTE {
            for &(v, bits) in &c[..components] {
                out.push(rescale(v, bits, 8) as u8);
            }
        } else {
            let mut packed = 0u32;
            let mut shift = 16;
            for (&(v, bits), &to_bits) in c.iter().zip(fields) {
                shift -= to_bits;
                packed |= rescale(v, bits, to_bits) << shift;
            }
            out.extend_from_slice(&(packed as u16).to_le_bytes());
        }
    }
    Some(out)
}

/// Tight half-float pixels of `format` as RGBA half floats, as a texture
/// samples them (§3.7.13 Table 3.12): RGB with alpha 1, luminance in red,
/// green and blue, alpha with zero color. WebGL 2 has no unsized
/// half-float formats and no luminance or alpha float formats at all, so
/// every half-float image reaches the executor as RGBA (its RGBA16F); the
/// driver keeps the image's own format for every query and rule. `None`
/// if the staging buffer cannot be allocated.
pub fn expand_half_to_rgba(tight: &[u8], format: GLenum) -> Option<Vec<u8>> {
    let components = component_count(format);
    let one = tex::f32_to_half(1.0).to_le_bytes();
    let mut out = staging(tight.len() / components * 4)?;
    for p in tight.chunks_exact(2 * components) {
        let c = |i: usize| [p[2 * i], p[2 * i + 1]];
        let rgba = match format {
            GL_RGB => [c(0), c(1), c(2), one],
            GL_LUMINANCE => [c(0), c(0), c(0), one],
            GL_LUMINANCE_ALPHA => [c(0), c(0), c(0), c(1)],
            GL_ALPHA => [[0, 0], [0, 0], [0, 0], c(0)],
            _ => [c(0), c(1), c(2), c(3)],
        };
        for h in rgba {
            out.extend_from_slice(&h);
        }
    }
    Some(out)
}

/// `convert` where one side is `GL_HALF_FLOAT_OES`.
fn convert_through_float(tight: &[u8], format: GLenum, from: GLenum, to: GLenum) -> Option<Vec<u8>> {
    let components = component_count(format);
    let (src_bpp, dst_bpp) = (pixel_size(format, from).ok()?, pixel_size(format, to).ok()?);
    let mut out = staging(tight.len() / src_bpp * dst_bpp)?;
    for p in tight.chunks_exact(src_bpp) {
        let mut v = [0f32; 4];
        if from == GL_HALF_FLOAT_OES {
            for (i, slot) in v.iter_mut().enumerate().take(components) {
                *slot = tex::half_to_f32(u16::from_le_bytes([p[2 * i], p[2 * i + 1]]));
            }
        } else {
            for (slot, (value, bits)) in v.iter_mut().zip(unpack(from, components, p)).take(components) {
                *slot = value as f32 / ((1u32 << bits) - 1) as f32;
            }
        }
        if to == GL_HALF_FLOAT_OES {
            for &c in &v[..components] {
                out.extend_from_slice(&tex::f32_to_half(c).to_le_bytes());
            }
            continue;
        }
        let fields: &[u32] = match to {
            GL_UNSIGNED_SHORT_5_6_5 => &[5, 6, 5],
            GL_UNSIGNED_SHORT_4_4_4_4 => &[4, 4, 4, 4],
            GL_UNSIGNED_SHORT_5_5_5_1 => &[5, 5, 5, 1],
            _ => &[8, 8, 8, 8],
        };
        let fixed = |c: f32, bits: u32| {
            let max = ((1u32 << bits) - 1) as f32;
            // NaN clamps to 0.
            let c = if c > 0.0 { if c < 1.0 { c } else { 1.0 } } else { 0.0 };
            (c * max + 0.5) as u32
        };
        if to == GL_UNSIGNED_BYTE {
            for &c in &v[..components] {
                out.push(fixed(c, 8) as u8);
            }
        } else {
            let mut packed = 0u32;
            let mut shift = 16;
            for (&c, &bits) in v.iter().zip(fields) {
                shift -= bits;
                packed |= fixed(c, bits) << shift;
            }
            out.extend_from_slice(&(packed as u16).to_le_bytes());
        }
    }
    Some(out)
}

/// Packs one RGBA8 pixel, as the executor reads every color buffer, into
/// `out` as `format`/`type_`: one of the pairs ReadPixels accepts (RGBA or
/// RGB bytes, RGBA 4444 or 5551, RGB 565). The rule is the executor's too
/// (`kgpu_stream::tex::pack_rgba8`): round to nearest (Table 4.4).
pub fn pack_rgba8(rgba: &[u8], format: GLenum, type_: GLenum, out: &mut [u8]) {
    tex::pack_rgba8(&[rgba[0], rgba[1], rgba[2], rgba[3]], format, type_, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_float_images_expand_to_rgba() {
        let h = |v: f32| tex::f32_to_half(v).to_le_bytes();
        let one = h(1.0);
        let (a, b, c) = (h(0.25), h(0.5), h(0.75));
        let rgba = |px: [[u8; 2]; 4]| px.concat();
        assert_eq!(expand_half_to_rgba(&[a, b, c].concat(), GL_RGB).unwrap(), rgba([a, b, c, one]));
        assert_eq!(expand_half_to_rgba(&a, GL_LUMINANCE).unwrap(), rgba([a, a, a, one]));
        assert_eq!(expand_half_to_rgba(&[a, b].concat(), GL_LUMINANCE_ALPHA).unwrap(), rgba([a, a, a, b]));
        assert_eq!(expand_half_to_rgba(&a, GL_ALPHA).unwrap(), rgba([[0, 0], [0, 0], [0, 0], a]));
        let two = [a, b, c, one, b, b, b, b].concat();
        assert_eq!(expand_half_to_rgba(&two, GL_RGBA).unwrap(), two);
    }

    #[test]
    fn half_float_sub_images_convert_through_float() {
        // OES_texture_half_float: an unsigned-byte sub-image of a
        // half-float image (§3.7.2 allows another type) and the reverse.
        let bytes = [0u8, 51, 255, 128];
        let halves = convert(&bytes, GL_RGBA, GL_UNSIGNED_BYTE, GL_HALF_FLOAT_OES).unwrap();
        let back: Vec<f32> =
            halves.chunks(2).map(|h| tex::half_to_f32(u16::from_le_bytes([h[0], h[1]]))).collect();
        // 51/255 = 0.2, whose nearest half is 0.199951171875 (0x3266).
        assert_eq!(back[..3], [0.0, 0.199951171875, 1.0]);
        assert_eq!(convert(&halves, GL_RGBA, GL_HALF_FLOAT_OES, GL_UNSIGNED_BYTE).unwrap(), bytes);
        // Luminance and alpha have two types now; values clamp into fixed
        // point.
        let l = [tex::f32_to_half(2.0).to_le_bytes(), tex::f32_to_half(-1.0).to_le_bytes()].concat();
        assert_eq!(convert(&l, GL_LUMINANCE, GL_HALF_FLOAT_OES, GL_UNSIGNED_BYTE).unwrap(), [255, 0]);
        // A packed type: 5/6/5 white to half floats.
        let white = 0xffffu16.to_le_bytes();
        let rgb = convert(&white, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, GL_HALF_FLOAT_OES).unwrap();
        assert!(rgb.chunks(2).all(|h| u16::from_le_bytes([h[0], h[1]]) == 0x3c00));
        assert_eq!(convert(&rgb, GL_RGB, GL_HALF_FLOAT_OES, GL_UNSIGNED_SHORT_5_6_5).unwrap(), white);
    }

    #[test]
    fn pixel_size_follows_tables_3_2_to_3_4() {
        assert_eq!(pixel_size(GL_RGB, GL_UNSIGNED_BYTE), Ok(3));
        assert_eq!(pixel_size(GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1), Ok(2));
        assert_eq!(pixel_size(GL_RGB, GL_UNSIGNED_SHORT_4_4_4_4), Err(GL_INVALID_OPERATION));
        assert_eq!(pixel_size(GL_ALPHA, GL_UNSIGNED_SHORT_5_6_5), Err(GL_INVALID_OPERATION));
        assert_eq!(pixel_size(0, GL_UNSIGNED_BYTE), Err(GL_INVALID_ENUM));
        assert_eq!(pixel_size(GL_RGB, GL_FLOAT), Err(GL_INVALID_ENUM));
    }

    #[test]
    fn strides_follow_equation_3_10() {
        // RGB bytes: 3 per pixel.
        assert_eq!([1, 2, 4, 8].map(|a| client_stride(3, a)), [3, 4, 4, 8]);
        assert_eq!([1, 2, 4, 8].map(|a| client_stride(15, a)), [15, 16, 16, 16]);
        // A packed type's 2-byte elements: a 3-wide row is 6 bytes.
        assert_eq!([1, 2, 4, 8].map(|a| client_stride(6, a)), [6, 6, 8, 8]);
    }

    #[test]
    fn rgba8_packs_into_each_read_pair() {
        let mut out = [0u8; 4];
        pack_rgba8(&[255, 0, 255, 128], GL_RGB, GL_UNSIGNED_SHORT_5_6_5, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0xF81F);
        pack_rgba8(&[51, 102, 153, 255], GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0x369F);
        pack_rgba8(&[255, 255, 0, 127], GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0xFFC0);
        pack_rgba8(&[1, 2, 3, 4], GL_RGBA, GL_UNSIGNED_BYTE, &mut out);
        assert_eq!(out, [1, 2, 3, 4]);
    }

    #[test]
    fn conversions_round_to_nearest() {
        // Every 4-bit value through bytes and back is itself.
        for v in 0..16u16 {
            let packed = (v << 12 | v << 8 | v << 4 | v).to_le_bytes();
            let bytes = convert(&packed, GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, GL_UNSIGNED_BYTE).unwrap();
            assert_eq!(bytes, [v as u8 * 17; 4]);
            let back = convert(&bytes, GL_RGBA, GL_UNSIGNED_BYTE, GL_UNSIGNED_SHORT_4_4_4_4).unwrap();
            assert_eq!(back, packed);
        }
        // 5551's one-bit alpha.
        let px = convert(&[0, 0, 0, 127, 0, 0, 0, 128], GL_RGBA, GL_UNSIGNED_BYTE, GL_UNSIGNED_SHORT_5_5_5_1).unwrap();
        assert_eq!(px, [0, 0, 1, 0]);
        // 565 to bytes: 31 -> 255, 32 of 63 -> 130, 0 -> 0.
        let rgb = ((31u16 << 11) | (32 << 5)).to_le_bytes();
        assert_eq!(convert(&rgb, GL_RGB, GL_UNSIGNED_SHORT_5_6_5, GL_UNSIGNED_BYTE).unwrap(), [255, 130, 0]);
    }
}

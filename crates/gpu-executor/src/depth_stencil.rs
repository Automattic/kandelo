//! OpenGL ES 3.0 uploads of `FLOAT_32_UNSIGNED_INT_24_8_REV` texels into
//! a `DEPTH32F_STENCIL8` image (ES 3.0.6 §3.8.3, Table 3.2).
//!
//! WebGL 2 takes no data of that type (`tex::webgl_takes_data`), so a
//! `TexImage` or `TexSubImage` carrying some cannot be handed to the
//! platform as an upload. The executor decides what the texels mean
//! instead: it reads them from the submission's buffer table, splits each
//! 8-byte texel into its depth and stencil (Table 3.5: the first word is
//! the 32-bit float depth, the second holds 24 unused bits above the
//! 8-bit stencil index), clamps the depth to [0, 1] as a depth texture's
//! components are (§3.8.3), and has the backend write both
//! (`Backend::depth_stencil_sub_image`), which on WebGL 2 is a draw into
//! the image. `COPY_CHUNK_BYTES` of texels are split at a time, so a large
//! image holds a few rows of executor memory, not the whole image.
//!
//! A machine checkpoint keeps the depth and the stencil of a pixel as one
//! texel of an upload too (`join_texel`), of the type that `crate::carry`
//! names for the format of the pixel.

use alloc::vec::Vec;

use kgpu_stream::{TexSubImage, tex};
use wasm_posix_shared::kgpu::{Extent, SubmissionView};

use crate::backend::{Backend, DepthStencilRegion};
use crate::{COPY_CHUNK_BYTES, EINVAL, ENOMEM, Executor, covering_at, errno};

/// The bytes of one `FLOAT_32_UNSIGNED_INT_24_8_REV` texel (Table 3.4).
const TEXEL: usize = 8;

/// Split tight `FLOAT_32_UNSIGNED_INT_24_8_REV` texels into their depth,
/// clamped to [0, 1], and their stencil index, one of each per texel.
/// A NaN depth, which ES 3.0 gives no value (§2.1.1), is written as 0.
pub(crate) fn split_texels(texels: &[u8], depth: &mut [f32], stencil: &mut [u8]) {
    for ((texel, d), s) in texels.chunks_exact(TEXEL).zip(depth.iter_mut()).zip(stencil.iter_mut()) {
        let value = f32::from_le_bytes([texel[0], texel[1], texel[2], texel[3]]);
        // `!(value >= 0.0)` holds for a NaN too.
        *d = if !(value >= 0.0) { 0.0 } else { value.min(1.0) };
        // The second word's low byte, little-endian.
        *s = texel[4];
    }
}

/// Write the texel of `type_` that holds `depth`, clamped to [0, 1], and
/// `stencil` into `out`: the type of a row of ES 3.0.6 Table 3.2 for a
/// depth or a depth-stencil format. An unsigned normalized depth is rounded
/// to the nearest of its 16 or 24 bits. `UNSIGNED_INT` holds 24 bits of
/// depth and their top 8 bits again below them, so a renderer that takes
/// the top 24 bits and one that scales all 32 store the same depth.
pub(crate) fn join_texel(depth: f32, stencil: u8, type_: u32, out: &mut [u8]) {
    let unorm = |bits: u32| (f64::from(depth.clamp(0.0, 1.0)) * f64::from((1u32 << bits) - 1) + 0.5) as u32;
    match type_ {
        tex::UNSIGNED_SHORT => out[..2].copy_from_slice(&(unorm(16) as u16).to_le_bytes()),
        tex::UNSIGNED_INT => out[..4].copy_from_slice(&(unorm(24) << 8 | unorm(24) >> 16).to_le_bytes()),
        tex::UNSIGNED_INT_24_8 => out[..4].copy_from_slice(&(unorm(24) << 8 | u32::from(stencil)).to_le_bytes()),
        tex::FLOAT => out[..4].copy_from_slice(&depth.clamp(0.0, 1.0).to_le_bytes()),
        _ => {
            out[..4].copy_from_slice(&depth.clamp(0.0, 1.0).to_le_bytes());
            out[4..TEXEL].copy_from_slice(&u32::from(stencil).to_le_bytes());
        }
    }
}

impl<B: Backend> Executor<B> {
    /// Write the texels of `t`, a region of a `DEPTH32F_STENCIL8` image
    /// whose `FLOAT_32_UNSIGNED_INT_24_8_REV` texels lie in tight rows in
    /// entry `t.buffer` from `t.buffer_offset`, each image of its z range
    /// in turn, bottom row first. `check` has found the entry holds them.
    pub(crate) fn depth_stencil_upload(&mut self, view: &SubmissionView<'_>, t: &TexSubImage) -> Result<(), i32> {
        let context = view.header.context;
        let [width, height, layers] = [t.width, t.height, t.depth].map(|v| usize::try_from(v).unwrap_or(0));
        if width == 0 || height == 0 || layers == 0 {
            return Ok(());
        }
        let row = width * TEXEL;
        let rows_per_chunk = (COPY_CHUNK_BYTES / row).clamp(1, height);
        let mut texels: Vec<u8> = Vec::new();
        let mut depth: Vec<f32> = Vec::new();
        let mut stencil: Vec<u8> = Vec::new();
        texels.try_reserve_exact(rows_per_chunk * row).map_err(|_| ENOMEM)?;
        depth.try_reserve_exact(rows_per_chunk * width).map_err(|_| ENOMEM)?;
        stencil.try_reserve_exact(rows_per_chunk * width).map_err(|_| ENOMEM)?;
        texels.resize(rows_per_chunk * row, 0);
        depth.resize(rows_per_chunk * width, 0.0);
        stencil.resize(rows_per_chunk * width, 0);
        let mut src: Vec<Extent> = Vec::new();
        for layer in 0..layers {
            let mut y = 0;
            while y < height {
                let rows = rows_per_chunk.min(height - y);
                // Within the entry, which `check` found holds the region.
                let at = u64::from(t.buffer_offset) + ((layer * height + y) * row) as u64;
                let at = u32::try_from(at).map_err(|_| EINVAL)?;
                let n = rows * width;
                covering_at(view, t.buffer, at, (n * TEXEL) as u64, &mut src)?;
                self.backend.read_guest(&src, &mut texels[..n * TEXEL]).map_err(errno)?;
                split_texels(&texels[..n * TEXEL], &mut depth[..n], &mut stencil[..n]);
                // `y` and `layer` lie inside the region, whose sizes are
                // i32s.
                let region = DepthStencilRegion {
                    texture: t.texture,
                    target: t.target,
                    level: t.level,
                    x: t.x,
                    y: t.y + y as i32,
                    layer: t.z + layer as i32,
                    width: t.width,
                    height: rows as i32,
                };
                self.backend.depth_stencil_sub_image(context, &region, &depth[..n], &stencil[..n]).map_err(errno)?;
                y += rows;
            }
        }
        Ok(())
    }
}

/// Whether a record of `type_` with data is written by
/// `Executor::depth_stencil_upload` rather than uploaded.
pub(crate) fn drawn(type_: u32) -> bool {
    !tex::webgl_takes_data(type_)
}

#[cfg(test)]
mod tests {
    use super::{join_texel, split_texels};
    use kgpu_stream::tex;

    #[test]
    fn texels_split_into_clamped_depth_and_the_low_stencil_byte() {
        // Table 3.5: a float, then 24 unused bits above the stencil index.
        let words: [(f32, u32); 6] =
            [(0.5, 0x0000_0001), (-0.0, 0xFFFF_FF80), (1.5, 0x12_34_56_FE), (-3.0, 0), (f32::NAN, 7), (1e-30, 0xFF)];
        let texels: std::vec::Vec<u8> = words
            .iter()
            .flat_map(|&(d, w)| d.to_le_bytes().into_iter().chain(w.to_le_bytes()))
            .collect();
        let (mut depth, mut stencil) = ([9.0f32; 6], [9u8; 6]);
        split_texels(&texels, &mut depth, &mut stencil);
        assert_eq!(depth.map(f32::to_bits), [0.5, -0.0, 1.0, 0.0, 0.0, 1e-30].map(f32::to_bits));
        assert_eq!(stencil, [1, 0x80, 0xFE, 0, 7, 0xFF]);
    }

    #[test]
    fn a_texel_of_each_type_holds_the_depth_and_the_stencil_of_a_pixel() {
        let texel = |depth: f32, type_| {
            let mut out = [0xAAu8; 8];
            join_texel(depth, 0x5A, type_, &mut out);
            out
        };
        assert_eq!(texel(1.0, tex::UNSIGNED_SHORT), [0xFF, 0xFF, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA]);
        assert_eq!(texel(0.5, tex::UNSIGNED_SHORT)[..2], 0x8000u16.to_le_bytes());
        assert_eq!(texel(1.0, tex::UNSIGNED_INT)[..4], u32::MAX.to_le_bytes());
        assert_eq!(texel(0.5, tex::UNSIGNED_INT)[..4], 0x8000_0080u32.to_le_bytes());
        assert_eq!(texel(0.5, tex::UNSIGNED_INT_24_8)[..4], 0x8000_005Au32.to_le_bytes());
        assert_eq!(texel(2.0, tex::UNSIGNED_INT_24_8)[..4], 0xFFFF_FF5Au32.to_le_bytes());
        assert_eq!(texel(0.3, tex::FLOAT)[..4], 0.3f32.to_le_bytes());
        let both: std::vec::Vec<u8> = 0.3f32.to_le_bytes().into_iter().chain(0x5Au32.to_le_bytes()).collect();
        assert_eq!(texel(0.3, tex::FLOAT_32_UNSIGNED_INT_24_8_REV)[..], both[..]);
        // Each depth of 24 bits, as a renderer gives it to a shader, comes
        // back as the same 24 bits.
        for bits in [0u32, 1, 2, 0x7F_FFFF, 0x80_0000, 0x80_0001, 0xAB_CDEF, 0xFF_FFFE, 0xFF_FFFF] {
            let depth = (f64::from(bits) / f64::from(0xFF_FFFFu32)) as f32;
            assert_eq!(texel(depth, tex::UNSIGNED_INT_24_8)[..4], (bits << 8 | 0x5A).to_le_bytes());
        }
    }
}

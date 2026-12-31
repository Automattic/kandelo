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
//!
//! A `FramebufferTexels` record carries texels for every sample of the
//! pixels of a framebuffer. The executor splits those of depth and of
//! stencil in the same way, whatever their type, and the backend writes them
//! (`Backend::framebuffer_depth_stencil`); texels of color go to the
//! backend as they are (`Backend::framebuffer_color`).

use alloc::vec::Vec;

use kgpu_stream::{FramebufferTexels, TexSubImage, tex};
use wasm_posix_shared::kgpu::{Extent, SubmissionView};

use crate::backend::{Backend, DepthStencilRegion};
use crate::{COPY_CHUNK_BYTES, EINVAL, ENOMEM, Executor, covering_at, errno};

/// The bytes of one `FLOAT_32_UNSIGNED_INT_24_8_REV` texel (Table 3.4).
const TEXEL: usize = 8;

/// The bytes of one texel of `type_`, a type that `join_texel` writes.
pub(crate) fn texel_bytes(type_: u32) -> usize {
    match type_ {
        tex::UNSIGNED_BYTE => 1,
        tex::UNSIGNED_SHORT => 2,
        tex::UNSIGNED_INT | tex::UNSIGNED_INT_24_8 | tex::FLOAT => 4,
        _ => TEXEL,
    }
}

/// Split tight texels of `type_`, a type that `join_texel` writes, into
/// their depth in [0, 1] and their stencil index, one of each per texel:
/// 0 for a type that has no stencil or no depth. A float depth is clamped, and a NaN
/// depth, which ES 3.0 gives no value (§2.1.1), is written as 0. An
/// unsigned normalized depth is the float nearest to its 16 bits or to its
/// top 24 bits.
pub(crate) fn split_texels(texels: &[u8], type_: u32, depth: &mut [f32], stencil: &mut [u8]) {
    let unorm = |value: u32, bits: u32| (f64::from(value) / f64::from((1u32 << bits) - 1)) as f32;
    for ((texel, d), s) in texels.chunks_exact(texel_bytes(type_)).zip(depth.iter_mut()).zip(stencil.iter_mut()) {
        let word = || u32::from_le_bytes([texel[0], texel[1], texel[2], texel[3]]);
        let float = || {
            let value = f32::from_bits(word());
            // `!(value >= 0.0)` holds for a NaN too.
            if !(value >= 0.0) { 0.0 } else { value.min(1.0) }
        };
        (*d, *s) = match type_ {
            tex::UNSIGNED_BYTE => (0.0, texel[0]),
            tex::UNSIGNED_SHORT => (unorm(u32::from(u16::from_le_bytes([texel[0], texel[1]])), 16), 0),
            tex::UNSIGNED_INT => (unorm(word() >> 8, 24), 0),
            tex::UNSIGNED_INT_24_8 => (unorm(word() >> 8, 24), texel[0]),
            tex::FLOAT => (float(), 0),
            // The second word's low byte, little-endian.
            _ => (float(), texel[4]),
        };
    }
}

/// Write the texel of `type_` that holds `depth`, clamped to [0, 1], and
/// `stencil` into `out`: the type of a row of ES 3.0.6 Table 3.2 for a
/// depth or a depth-stencil format, or `UNSIGNED_BYTE`, which holds the
/// stencil alone. An unsigned normalized depth is rounded
/// to the nearest of its 16 or 24 bits. `UNSIGNED_INT` holds 24 bits of
/// depth and their top 8 bits again below them, so a renderer that takes
/// the top 24 bits and one that scales all 32 store the same depth.
pub(crate) fn join_texel(depth: f32, stencil: u8, type_: u32, out: &mut [u8]) {
    let unorm = |bits: u32| (f64::from(depth.clamp(0.0, 1.0)) * f64::from((1u32 << bits) - 1) + 0.5) as u32;
    match type_ {
        tex::UNSIGNED_BYTE => out[0] = stencil,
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
        let source = (t.buffer, t.buffer_offset, t.type_);
        self.depth_stencil_rows(view, source, [t.width, t.height, t.depth], |backend, layer, y, rows, depth, stencil| {
            // `y` and `layer` lie inside the region, whose sizes are i32s.
            let region = DepthStencilRegion {
                texture: t.texture,
                target: t.target,
                level: t.level,
                x: t.x,
                y: t.y + y,
                layer: t.z + layer,
                width: t.width,
                height: rows,
            };
            backend.depth_stencil_sub_image(context, &region, depth, stencil)
        })
    }

    /// Give the texels of `t` to every sample of the pixels of its
    /// framebuffer. They lie in tight rows in entry `t.buffer` from
    /// `t.buffer_offset`, bottom row first. `check` has found the record
    /// valid and that the entry holds them.
    pub(crate) fn framebuffer_texels(&mut self, view: &SubmissionView<'_>, t: &FramebufferTexels) -> Result<(), i32> {
        let context = view.header.context;
        if t.format == tex::RGBA {
            let need = tex::es3_tight_bytes(t.width, t.height, 1, t.format, t.type_).ok_or(EINVAL)?;
            let mut src: Vec<Extent> = Vec::new();
            covering_at(view, t.buffer, t.buffer_offset, need, &mut src)?;
            return self.backend.framebuffer_color(context, t.framebuffer, [t.width, t.height], &src).map_err(errno);
        }
        let (depths, stencils) = (t.format != tex::STENCIL_INDEX, t.format != tex::DEPTH_COMPONENT);
        let source = (t.buffer, t.buffer_offset, t.type_);
        self.depth_stencil_rows(view, source, [t.width, t.height, 1], |backend, _, y, rows, depth, stencil| {
            let rect = [0, y, t.width, rows];
            let (depth, stencil) = (depths.then_some(depth), stencils.then_some(stencil));
            backend.framebuffer_depth_stencil(context, t.framebuffer, rect, depth, stencil)
        })
    }

    /// Read the texels of type `type_` of `layers` images of `width` by
    /// `height` from `offset` of entry `buffer`, and give `write` the depth
    /// and the stencil of each run of rows: its image, its first row and
    /// its count of rows. `COPY_CHUNK_BYTES` of texels are split at a time.
    fn depth_stencil_rows(
        &mut self,
        view: &SubmissionView<'_>,
        (buffer, offset, type_): (u32, u32, u32),
        size: [i32; 3],
        mut write: impl FnMut(&mut B, i32, i32, i32, &[f32], &[u8]) -> Result<(), i32>,
    ) -> Result<(), i32> {
        let [width, height, layers] = size.map(|v| usize::try_from(v).unwrap_or(0));
        if width == 0 || height == 0 || layers == 0 {
            return Ok(());
        }
        let texel = texel_bytes(type_);
        let row = width * texel;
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
                let at = u64::from(offset) + ((layer * height + y) * row) as u64;
                let at = u32::try_from(at).map_err(|_| EINVAL)?;
                let n = rows * width;
                covering_at(view, buffer, at, (n * texel) as u64, &mut src)?;
                self.backend.read_guest(&src, &mut texels[..n * texel]).map_err(errno)?;
                split_texels(&texels[..n * texel], type_, &mut depth[..n], &mut stencil[..n]);
                write(&mut self.backend, layer as i32, y as i32, rows as i32, &depth[..n], &stencil[..n]).map_err(errno)?;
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
        split_texels(&texels, tex::FLOAT_32_UNSIGNED_INT_24_8_REV, &mut depth, &mut stencil);
        assert_eq!(depth.map(f32::to_bits), [0.5, -0.0, 1.0, 0.0, 0.0, 1e-30].map(f32::to_bits));
        assert_eq!(stencil, [1, 0x80, 0xFE, 0, 7, 0xFF]);
    }

    #[test]
    fn texels_of_stencil_alone_split_into_their_bytes_and_no_depth() {
        let (mut depth, mut stencil) = ([9.0f32; 3], [9u8; 3]);
        split_texels(&[0, 0x5A, 0xFF], tex::UNSIGNED_BYTE, &mut depth, &mut stencil);
        assert_eq!((depth, stencil), ([0.0; 3], [0, 0x5A, 0xFF]));
    }

    #[test]
    fn texels_of_each_type_split_into_the_depth_and_the_stencil_that_made_them() {
        for type_ in [tex::UNSIGNED_SHORT, tex::UNSIGNED_INT, tex::UNSIGNED_INT_24_8, tex::FLOAT] {
            let stencil = if type_ == tex::UNSIGNED_INT_24_8 { 0x5A } else { 0 };
            for bits in [0u32, 1, 0x7F_FFFF, 0x80_0000, 0xAB_CDEF, 0xFF_FFFE, 0xFF_FFFF] {
                let bits = if type_ == tex::UNSIGNED_SHORT { bits >> 8 } else { bits };
                let max = if type_ == tex::UNSIGNED_SHORT { 0xFFFFu32 } else { 0xFF_FFFF };
                let mut texel = [0u8; 4];
                join_texel((f64::from(bits) / f64::from(max)) as f32, stencil, type_, &mut texel);
                let (mut depth, mut index) = ([9.0f32], [9u8]);
                split_texels(&texel[..super::texel_bytes(type_)], type_, &mut depth, &mut index);
                let mut again = [0u8; 4];
                join_texel(depth[0], index[0], type_, &mut again);
                assert_eq!((again, index), (texel, [stencil]), "{type_:#x} {bits:#x}");
            }
        }
    }

    #[test]
    fn a_texel_of_each_type_holds_the_depth_and_the_stencil_of_a_pixel() {
        let texel = |depth: f32, type_| {
            let mut out = [0xAAu8; 8];
            join_texel(depth, 0x5A, type_, &mut out);
            out
        };
        assert_eq!(texel(1.0, tex::UNSIGNED_BYTE), [0x5A, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA]);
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

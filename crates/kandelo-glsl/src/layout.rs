//! The `std140` uniform block layout (OpenGL ES 3.0.6, "Standard
//! Uniform Block Layout").
//!
//! Every uniform block is laid out `std140`, whatever its declared
//! packing: `shared` and `packed` leave the layout to the implementation,
//! and `std140` is one the implementation may choose. The emitted shader
//! declares every block `std140`, so WebGL 2 lays it out the same way and
//! the offsets the driver reports are the ones the GPU reads.
//!
//! A structure's alignment and size are computed once per structure, in
//! declaration order (a structure's fields name only earlier ones), so
//! nested structures cost no recursion. Sizes saturate: a block too large
//! to lay out is past `MAX_UNIFORM_BLOCK_SIZE` either way.

use alloc::vec::Vec;

use crate::types::{Base, StructId, Type, TypeTable};

/// A type's base alignment and size in bytes (rules 1 to 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub align: u64,
    pub size: u64,
}

/// One basic-typed leaf of a block member, as `glGetActiveUniformsiv`
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeafLayout {
    pub offset: u64,
    /// The stride between array elements; 0 for a non-array.
    pub array_stride: u64,
    /// The stride between a matrix's columns (rows, if row-major); 0 for
    /// a non-matrix.
    pub matrix_stride: u64,
    pub row_major: bool,
}

fn round_up(n: u64, to: u64) -> u64 {
    n.div_ceil(to).saturating_mul(to)
}

/// The `std140` extents of one shader's types.
pub struct Std140<'a> {
    types: &'a TypeTable,
    /// Each structure's extent, column-major and row-major matrices.
    structs: [Vec<Extent>; 2],
}

impl<'a> Std140<'a> {
    pub fn new(types: &'a TypeTable) -> Self {
        let mut s = Std140 {
            types,
            structs: [Vec::new(), Vec::new()],
        };
        for i in 0..types.structs.len() {
            for row_major in [false, true] {
                let e = s.fields(StructId(i as u32), row_major, |_, _, _| {});
                s.structs[usize::from(row_major)].push(e);
            }
        }
        s
    }

    /// A non-array type's extent: rules 1, 2, 5, 7 and 9.
    fn element(&self, ty: Type, row_major: bool) -> Extent {
        const N: u64 = 4;
        match ty.base {
            Base::Scalar(_) => Extent { align: N, size: N },
            Base::Vector(_, 2) => Extent {
                align: 2 * N,
                size: 2 * N,
            },
            Base::Vector(_, n) => Extent {
                align: 4 * N,
                size: u64::from(n) * N,
            },
            Base::Matrix(cols, rows) => {
                // An array of column (row-major: row) vectors, each
                // padded to a vec4 (rules 4, 5, 7).
                let count = if row_major { rows } else { cols };
                Extent {
                    align: 4 * N,
                    size: u64::from(count) * 4 * N,
                }
            }
            Base::Struct(id) => self.structs[usize::from(row_major)][id.0 as usize],
            _ => Extent { align: N, size: 0 },
        }
    }

    /// The stride between elements of an array of `ty`'s element type:
    /// rules 4, 6, 8 and 10 round it up to a vec4's alignment.
    fn stride(&self, ty: Type, row_major: bool) -> u64 {
        let e = self.element(ty.element(), row_major);
        round_up(e.size, e.align.max(16))
    }

    /// A type's extent, arrays included.
    pub fn extent(&self, ty: Type, row_major: bool) -> Extent {
        match ty.array {
            Some(n) => {
                let e = self.element(ty.element(), row_major);
                Extent {
                    align: e.align.max(16),
                    size: self.stride(ty, row_major).saturating_mul(u64::from(n)),
                }
            }
            None => self.element(ty, row_major),
        }
    }

    /// A structure's extent, calling `field(index, offset, extent)` for
    /// each field: rule 9, its alignment the largest field's rounded up
    /// to a vec4's, its size padded to that.
    fn fields(
        &self,
        id: StructId,
        row_major: bool,
        mut field: impl FnMut(usize, u64, Extent),
    ) -> Extent {
        let def = self.types.get_struct(id);
        let mut offset = 0u64;
        let mut align = 16u64;
        for (i, f) in def.fields.iter().enumerate() {
            let e = self.extent(f.ty, row_major);
            offset = round_up(offset, e.align);
            field(i, offset, e);
            offset = offset.saturating_add(e.size);
            align = align.max(e.align);
        }
        Extent {
            align,
            size: round_up(offset, align),
        }
    }

    /// The members of a block (each with its own matrix order) laid out
    /// in order: their offsets, and the block's size, padded to a vec4's
    /// alignment as a structure's is.
    pub fn block(&self, members: impl Iterator<Item = (Type, bool)>) -> (Vec<u64>, u64) {
        let mut offsets = Vec::new();
        let mut offset = 0u64;
        for (ty, row_major) in members {
            let e = self.extent(ty, row_major);
            offset = round_up(offset, e.align);
            offsets.push(offset);
            offset = offset.saturating_add(e.size);
        }
        (offsets, round_up(offset, 16))
    }

    /// The basic-typed leaves of a member of type `ty` at `offset`, depth
    /// first in field order: an array of basic types is one leaf, an
    /// array of structures one set of leaves per element. `leaf(path,
    /// type, layout)` receives the path of field indices and element
    /// numbers below the member. Stops early, returning false, when
    /// `leaf` does.
    pub fn leaves(
        &self,
        ty: Type,
        offset: u64,
        row_major: bool,
        leaf: &mut dyn FnMut(&[Step], Type, LeafLayout) -> bool,
    ) -> bool {
        let mut path = Vec::new();
        let mut stack: Vec<(Type, u64, Option<Step>, usize)> = Vec::from([(ty, offset, None, 0)]);
        while let Some((ty, offset, step, depth)) = stack.pop() {
            path.truncate(depth);
            if let Some(step) = step {
                path.push(step);
            }
            let depth = path.len();
            match (ty.base, ty.array) {
                (Base::Struct(_), Some(n)) => {
                    let stride = self.stride(ty, row_major);
                    for i in (0..n).rev() {
                        let at = offset.saturating_add(stride.saturating_mul(u64::from(i)));
                        stack.push((ty.element(), at, Some(Step::Element(i)), depth));
                    }
                }
                (Base::Struct(id), None) => {
                    let mut fields = Vec::new();
                    self.fields(id, row_major, |i, at, _| fields.push((i, at)));
                    let def = self.types.get_struct(id);
                    for &(i, at) in fields.iter().rev() {
                        let f = &def.fields[i];
                        stack.push((f.ty, offset.saturating_add(at), Some(Step::Field(i)), depth));
                    }
                }
                (base, array) => {
                    let matrix = matches!(base, Base::Matrix(..));
                    let layout = LeafLayout {
                        offset,
                        array_stride: if array.is_some() {
                            self.stride(ty, row_major)
                        } else {
                            0
                        },
                        matrix_stride: if matrix { 16 } else { 0 },
                        row_major: matrix && row_major,
                    };
                    if !leaf(&path, ty, layout) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// One step of a path into a block member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Field(usize),
    Element(u32),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Scalar;

    #[test]
    fn std140_basic_rules() {
        let types = TypeTable::default();
        let s = Std140::new(&types);
        let vec3 = Type::vector(Scalar::Float, 3);
        let (offsets, size) = s.block(
            [
                (Type::FLOAT, false),
                (vec3, false),
                (Type::FLOAT, false),
                (Type::FLOAT.array_of(3), false),
                (Type::matrix_of(2, 3), false),
                (Type::matrix_of(2, 3), true),
                (Type::vector(Scalar::Float, 2), false),
            ]
            .into_iter(),
        );
        // float at 0; vec3 aligned to 16; a float fits after the vec3; a
        // float[3] has a 16-byte stride; a column-major mat2x3 is two
        // padded columns, a row-major one three padded rows.
        assert_eq!(offsets, [0, 16, 28, 32, 80, 112, 160]);
        assert_eq!(size, 176);
    }
}

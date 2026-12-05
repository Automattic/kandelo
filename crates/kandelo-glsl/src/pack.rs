//! The packing algorithm of GLSL ES 1.00.17 Appendix A §7, which decides
//! whether a set of varyings or uniforms fits the vector limits.

use alloc::vec;
use alloc::vec::Vec;

/// The shape a variable takes in the grid of 4-component registers. The
/// declaration order is the packing order of §A.7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    Mat4,
    /// "mat2 occupies 2 complete rows".
    Mat2,
    Vec4,
    Mat3,
    Vec3,
    Vec2,
    Float,
}

impl Shape {
    /// The columns an element takes, and its rows.
    fn size(self) -> (u32, u32) {
        match self {
            Shape::Mat4 => (4, 4),
            Shape::Mat2 => (4, 2),
            Shape::Vec4 => (4, 1),
            Shape::Mat3 => (3, 3),
            Shape::Vec3 => (3, 1),
            Shape::Vec2 => (2, 1),
            Shape::Float => (1, 1),
        }
    }
}

/// One variable to pack: its shape and its array size (1 for none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub shape: Shape,
    pub count: u32,
}

/// Where an item went: its first row and column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub row: u32,
    pub col: u32,
}

/// Packs `items` into `rows` rows of 4 columns by the algorithm of §A.7.
/// Returns each item's placement in input order, or the index of the first
/// item, in packing order, that does not fit.
///
/// - Items pack by [`Shape`] order, and within one shape by array size,
///   largest first (an array of 1 and a plain variable are equal).
/// - An item is one rectangle: an element's columns wide and its rows
///   times the array size high. Nothing is split.
/// - 4- and 3-column items, and 2-column items while there are spare
///   rows, take the next rows from the top, at column 0.
/// - A 2-column item with no spare rows left takes the highest rows and
///   then the lowest column (0 or 2) where it fits.
/// - A 1-column item takes the column whose free space it leaves least
///   of, at the lowest free rows there; ties go to the lower column.
///
/// The cost is O(items × rows), and the grid is `rows` × 4 cells.
pub fn pack(rows: u32, items: &[Item]) -> Result<Vec<Placement>, usize> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (items[i].shape, core::cmp::Reverse(items[i].count)));
    let mut used: Vec<[bool; 4]> = vec![[false; 4]; rows as usize];
    let mut placed = vec![Placement { row: 0, col: 0 }; items.len()];
    // The next row from the top that no item has touched.
    let mut top: u32 = 0;
    for i in order {
        let (cols, elem_rows) = items[i].shape.size();
        let height = u64::from(elem_rows) * u64::from(items[i].count);
        if height > u64::from(rows) {
            return Err(i);
        }
        let height = height as u32;
        let fits = |used: &[[bool; 4]], row: u32, col: u32| {
            (row..row + height).all(|r| (col..col + cols).all(|c| !used[r as usize][c as usize]))
        };
        let at = if cols >= 2 && rows - top >= height {
            let at = Placement { row: top, col: 0 };
            top += height;
            Some(at)
        } else if cols == 2 {
            (0..=rows - height)
                .rev()
                .flat_map(|row| [0, 2].map(|col| Placement { row, col }))
                .find(|p| fits(&used, p.row, p.col))
        } else if cols == 1 {
            // Each column's free runs; the best is the one with the least
            // space left over.
            let mut best: Option<(u32, Placement)> = None;
            for col in 0..4 {
                let mut row = 0;
                while row < rows {
                    if used[row as usize][col as usize] {
                        row += 1;
                        continue;
                    }
                    let start = row;
                    while row < rows && !used[row as usize][col as usize] {
                        row += 1;
                    }
                    let free = row - start;
                    if free >= height && best.is_none_or(|(left, _)| free - height < left) {
                        best = Some((free - height, Placement { row: start, col }));
                    }
                }
            }
            best.map(|(_, p)| p)
        } else {
            None
        };
        let Some(at) = at else {
            return Err(i);
        };
        for r in at.row..at.row + height {
            for c in at.col..at.col + cols {
                used[r as usize][c as usize] = true;
            }
        }
        placed[i] = at;
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Shape::*;

    fn item(shape: Shape, count: u32) -> Item {
        Item { shape, count }
    }

    /// The worked example of Appendix A §7, on its 8-row varying grid.
    #[test]
    fn appendix_a7_example() {
        let items = [
            item(Vec4, 1),  // a
            item(Mat3, 1),  // b
            item(Vec2, 3),  // c
            item(Vec2, 2),  // d
            item(Vec2, 1),  // e
            item(Float, 3), // f
            item(Float, 2), // g
            item(Float, 1), // h
        ];
        let at = |row, col| Placement { row, col };
        let expected = [
            at(0, 0),
            at(1, 0),
            at(4, 0),
            at(6, 2),
            at(7, 0),
            at(1, 3),
            at(4, 2),
            at(4, 3),
        ];
        assert_eq!(pack(8, &items), Ok(expected.to_vec()));
        // "Packing is independent of the order of declaration."
        let mut reversed = items;
        reversed.reverse();
        let mut want = expected;
        want.reverse();
        assert_eq!(pack(8, &reversed), Ok(want.to_vec()));
    }

    #[test]
    fn packing_limits() {
        // Rows: 15 vec4 fit 15 rows, 16 do not; mat2 takes 2 full rows.
        assert!(pack(15, &[item(Vec4, 15)]).is_ok());
        assert_eq!(pack(15, &[item(Vec4, 16)]), Err(0));
        // The mat2 packs first, so the vec4 array is the item that fails.
        assert_eq!(pack(15, &[item(Vec4, 14), item(Mat2, 1)]), Err(0));
        assert!(pack(15, &[item(Vec4, 13), item(Mat2, 1)]).is_ok());
        // An array is never split: float[16] does not fit 15 rows, though
        // 16 floats would.
        assert_eq!(pack(15, &[item(Float, 16)]), Err(0));
        assert!(pack(15, &[item(Float, 15), item(Float, 1)]).is_ok());
        // A vec3 leaves its row's w for floats; 60 cells hold 15 vec3 and
        // float[15].
        assert!(pack(15, &[item(Vec3, 15), item(Float, 15)]).is_ok());
        assert!(pack(15, &[item(Vec3, 15), item(Float, 15), item(Float, 1)]).is_err());
        // vec2s fill the left half, then the right half from the bottom.
        assert!(pack(15, &[item(Vec2, 30)]).is_err());
        assert!(pack(15, &[item(Vec2, 15), item(Vec2, 15)]).is_ok());
        let p = pack(4, &[item(Vec2, 4), item(Vec2, 1), item(Vec2, 2)]).unwrap();
        // vec2[2] packs before vec2 (largest first): rows 2-3, then row 1.
        assert_eq!(p[2], Placement { row: 2, col: 2 });
        assert_eq!(p[1], Placement { row: 1, col: 2 });
        // Huge arrays fail without walking the grid.
        assert_eq!(pack(256, &[item(Mat4, u32::MAX)]), Err(0));
        assert!(pack(256, &[item(Mat4, 64)]).is_ok());
        assert_eq!(pack(256, &[item(Mat4, 64), item(Float, 1)]), Err(1));
        assert_eq!(pack(0, &[]), Ok(Vec::new()));
    }
}

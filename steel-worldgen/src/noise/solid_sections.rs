//! Prove that the generated Overworld density is positive throughout cells and sections.

use std::array::from_fn;

use glam::IVec3;

use super::Beardifier;
use super::noise_chunk::{MAX_INTERP, MAX_SLICE_LEN};

const CORNER_COLUMNS: usize = 5;
const CELL_COLUMNS: usize = CORNER_COLUMNS - 1;
pub(super) const MAX_Y_CORNERS: usize = 49;
const SECTION_STARTS: u64 = 0x5555_5555_5555_5555;
pub(super) const LIMIT: f32 = 4.0;
pub(super) const MARGIN: f32 = 1.0 / 4096.0;
const WITNESS_LIMIT: f32 = 4.0 * MARGIN;

type Slice = [f32; MAX_INTERP * MAX_SLICE_LEN];
type Witnesses = [u64; 6];

/// Each set bit is a completely solid section counted from `min_y`. The
/// caller checks that the generated combine matches the proved graph and that
/// the grid has five columns per horizontal axis and 4×4×8 block cells.
pub(super) fn certified_sections(
    slices: &[Box<Slice>],
    corners_y: usize,
    [main, toggle, thickness, ridge_a, ridge_b]: [usize; 5],
    min_y: i32,
    min_x: i32,
    min_z: i32,
    beardifier: Option<&Beardifier>,
) -> u32 {
    debug_assert!((3..=MAX_Y_CORNERS).contains(&corners_y) && corners_y % 2 == 1);
    debug_assert_eq!(slices.len(), CORNER_COLUMNS);
    let column_size = corners_y * MAX_INTERP;

    // The main proof requires a positive bound at every corner. If any corner
    // fails, neither of the sections using that corner can be certified.
    // Restrict later reads to planes that still belong to a candidate section.
    let mut needed_y = (1_u64 << corners_y) - 1;
    let mut starts = section_starts(needed_y);
    for slice in slices {
        for column in slice[..column_size * CORNER_COLUMNS].chunks_exact(column_size) {
            let mut candidates = needed_y;
            while candidates != 0 {
                let y = candidates.trailing_zeros() as usize;
                let value = column[y * MAX_INTERP + main];
                if !(value > MARGIN && value <= LIMIT) {
                    needed_y &= !(1 << y);
                }
                candidates &= candidates - 1;
            }
            starts = section_starts(needed_y);
            if starts == 0 {
                return 0;
            }
            needed_y = starts | (starts << 1) | (starts << 2);
        }
    }

    let plane = |slice: &Slice| {
        from_fn::<_, CORNER_COLUMNS, _>(|z| {
            noodle_witnesses(
                &slice[z * column_size..(z + 1) * column_size],
                needed_y,
                [toggle, thickness, ridge_a, ridge_b],
            )
        })
    };

    let mut left = plane(&slices[0]);
    for slice in &slices[1..] {
        let right = plane(slice);
        for z in 0..CORNER_COLUMNS - 1 {
            let positive_cells = positive_cells([&left[z], &left[z + 1], &right[z], &right[z + 1]]);
            // Each pair of vertical cells covers a complete 16-block section.
            starts &= positive_cells & (positive_cells >> 1);
            if starts == 0 {
                return 0;
            }
        }
        left = right;
    }

    let mut sections = 0;
    while starts != 0 {
        let section = starts.trailing_zeros() / 2;
        let y = min_y + section as i32 * 16;
        if !beardifier.is_some_and(|beard| {
            beard.may_affect(
                IVec3::new(min_x, y, min_z),
                IVec3::new(min_x + 15, y + 15, min_z + 15),
            )
        }) {
            sections |= 1 << section;
        }
        starts &= starts - 1;
    }
    sections
}

/// Each set bit is a completely solid 4×4×8 cell counted from `min_y`.
/// Horizontal columns are indexed by `cell_x * 4 + cell_z`. The caller
/// checks the generated graph and cell geometry as for `certified_sections`.
pub(super) fn certified_cells(
    slices: &[Box<Slice>],
    corners_y: usize,
    [main, toggle, thickness, ridge_a, ridge_b]: [usize; 5],
    min_y: i32,
    min_x: i32,
    min_z: i32,
    beardifier: Option<&Beardifier>,
) -> [u64; CELL_COLUMNS * CELL_COLUMNS] {
    debug_assert!((2..=MAX_Y_CORNERS).contains(&corners_y));
    debug_assert_eq!(slices.len(), CORNER_COLUMNS);
    let column_size = corners_y * MAX_INTERP;
    let plane = |slice: &Slice| {
        from_fn::<_, CORNER_COLUMNS, _>(|z| {
            let column = &slice[z * column_size..(z + 1) * column_size];
            let mut positive_corners = 0;
            for (y, corner) in column.as_chunks::<MAX_INTERP>().0.iter().enumerate() {
                let value = corner[main];
                if value > MARGIN && value <= LIMIT {
                    positive_corners |= 1_u64 << y;
                }
            }
            // A witness is useful only at a positive main corner that has a
            // positive vertical neighbor. Complete cells still require all
            // eight corners to share the same witness.
            let needed_y = positive_corners & ((positive_corners >> 1) | (positive_corners << 1));
            noodle_witnesses(column, needed_y, [toggle, thickness, ridge_a, ridge_b])
        })
    };

    let mut cells = [0; CELL_COLUMNS * CELL_COLUMNS];
    let mut left = plane(&slices[0]);
    for (x, slice) in slices[1..].iter().enumerate() {
        let right = plane(slice);
        for z in 0..CELL_COLUMNS {
            cells[x * CELL_COLUMNS + z] =
                positive_cells([&left[z], &left[z + 1], &right[z], &right[z + 1]]);
        }
        left = right;
    }

    if let Some(beardifier) = beardifier {
        exclude_affected_cells(&mut cells, min_y, min_x, min_z, beardifier);
    }
    cells
}

fn exclude_affected_cells(
    cells: &mut [u64; CELL_COLUMNS * CELL_COLUMNS],
    min_y: i32,
    min_x: i32,
    min_z: i32,
    beardifier: &Beardifier,
) {
    let mut used_y = cells.iter().fold(0, |used, &column| used | column);
    if used_y == 0 {
        return;
    }

    let bottom = min_y + used_y.trailing_zeros() as i32 * 8;
    let top = min_y + used_y.bit_width() as i32 * 8 - 1;
    if !beardifier.may_affect(
        IVec3::new(min_x, bottom, min_z),
        IVec3::new(min_x + 15, top, min_z + 15),
    ) {
        return;
    }

    // The Beardifier uses one axis-aligned affected box. Compute overlap for
    // each Y interval across the whole chunk once, then intersect that with
    // each 4×4 quad across the relevant Y span. This is equivalent to querying
    // the inclusive block bounds of every individual cell.
    let mut affected_y = 0;
    while used_y != 0 {
        let cy = used_y.trailing_zeros();
        let y = min_y + cy as i32 * 8;
        if beardifier.may_affect(
            IVec3::new(min_x, y, min_z),
            IVec3::new(min_x + 15, y + 7, min_z + 15),
        ) {
            affected_y |= 1 << cy;
        }
        used_y &= used_y - 1;
    }

    for (column, mask) in cells.iter_mut().enumerate() {
        if *mask & affected_y == 0 {
            continue;
        }
        let x = min_x + (column / CELL_COLUMNS) as i32 * 4;
        let z = min_z + (column % CELL_COLUMNS) as i32 * 4;
        if beardifier.may_affect(IVec3::new(x, bottom, z), IVec3::new(x + 3, top, z + 3)) {
            *mask &= !affected_y;
        }
    }
}

const fn section_starts(corners: u64) -> u64 {
    corners & (corners >> 1) & (corners >> 2) & SECTION_STARTS
}

#[inline]
fn positive_cells([a, b, c, d]: [&Witnesses; 4]) -> u64 {
    let mut cells = 0;
    for witness in 0..a.len() {
        let horizontal = a[witness] & b[witness] & c[witness] & d[witness];
        cells |= horizontal & (horizontal >> 1);
    }
    cells
}

fn noodle_witnesses(
    column: &[f32],
    mut needed_y: u64,
    [toggle, thickness, ridge_a, ridge_b]: [usize; 4],
) -> Witnesses {
    let mut witnesses = [0; 6];
    while needed_y != 0 {
        let y = needed_y.trailing_zeros() as usize;
        let bit = 1 << y;
        needed_y &= needed_y - 1;
        let base = y * MAX_INTERP;
        let toggle = column[base + toggle];
        if (-LIMIT..-MARGIN).contains(&toggle) {
            witnesses[0] |= bit;
        }

        let t = column[base + thickness];
        let a = column[base + ridge_a];
        let b = column[base + ridge_b];
        if !(t.abs() <= LIMIT && a.abs() <= LIMIT && b.abs() <= LIMIT) {
            continue;
        }

        // The active noodle value dominates each affine expression below.
        // A single witness at all eight corners stays positive under real
        // trilinear interpolation. The existing f32 lerps and seven Y adds
        // accumulate less than 32 * 2^-20 absolute error per channel
        // for samples bounded by four. Scaling the ridge by 1.5 and rounding
        // the witness and active expression still fit within 4 * MARGIN.
        // The other noodle branch returns 64, so its toggle needs no bound
        // for these witnesses. Ore handling is independent of this proof.
        let a = a * 1.5;
        let b = b * 1.5;
        for (mask, value) in witnesses[1..]
            .iter_mut()
            .zip([t, t + a, t - a, t + b, t - b])
        {
            if value > WITNESS_LIMIT {
                *mask |= bit;
            }
        }
    }
    witnesses
}

#[cfg(test)]
mod tests {
    use super::{CORNER_COLUMNS, MAX_INTERP, MAX_SLICE_LEN, certified_cells, certified_sections};

    #[test]
    fn adjacent_cells_can_use_different_affine_witnesses() {
        let mut slices = vec![Box::new([0.0; MAX_INTERP * MAX_SLICE_LEN]); CORNER_COLUMNS];
        let corners_y = 5;
        for slice in &mut slices {
            for z in 0..CORNER_COLUMNS {
                for (y, (thickness, ridge)) in [
                    (-0.06, 0.1),
                    (0.03, 0.0),
                    (-0.06, -0.1),
                    (0.03, 0.0),
                    (-0.06, 0.1),
                ]
                .into_iter()
                .enumerate()
                {
                    let base = (z * corners_y + y) * MAX_INTERP;
                    slice[base..base + 5].copy_from_slice(&[0.1, 0.1, thickness, ridge, 0.0]);
                }
            }
        }
        let mask = |slices: &[_]| {
            certified_sections(slices, corners_y, [0, 1, 2, 3, 4], -64, -16, 0, None)
        };
        let cells =
            |slices: &[_]| certified_cells(slices, corners_y, [0, 1, 2, 3, 4], -64, -16, 0, None);
        assert_eq!(mask(&slices), 0b11);
        assert_eq!(cells(&slices), [0b1111; 16]);

        // The top corner belongs only to the upper section.
        slices[4][(4 * corners_y + 4) * MAX_INTERP + 4] = f32::NAN;
        assert_eq!(mask(&slices), 0b01);
        let mut expected = [0b1111; 16];
        expected[15] = 0b0111;
        assert_eq!(cells(&slices), expected);

        // The middle main corner is required by both sections.
        slices[0][2 * MAX_INTERP] = f32::NAN;
        assert_eq!(mask(&slices), 0);
        expected[0] = 0b1001;
        assert_eq!(cells(&slices), expected);
    }
}

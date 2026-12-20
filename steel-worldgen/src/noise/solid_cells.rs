//! Certify positive Overworld terrain density from cell corners.

use std::array::from_fn;

use glam::IVec3;

use super::Beardifier;
use super::noise_chunk::{CHUNK_WIDTH, MAX_INTERP, MAX_SLICE_LEN, NOODLE_RIDGE_SCALE};

pub(super) const CELL_WIDTH: i32 = 4;
pub(super) const CELL_HEIGHT: i32 = 8;
pub(super) const CELL_COLUMNS: usize = (CHUNK_WIDTH / CELL_WIDTH) as usize;
pub(super) const MAX_Y_CORNERS: usize = 49;
const CORNER_COLUMNS: usize = CELL_COLUMNS + 1;
const MAX_CORNER_MAGNITUDE: f32 = 4.0;
const INTERPOLATION_MARGIN: f32 = 1.0 / 4096.0;
const WITNESS_MARGIN: f32 = 4.0 * INTERPOLATION_MARGIN;

type Slice = [f32; MAX_INTERP * MAX_SLICE_LEN];
type Witnesses = [u64; 6];

/// Each set bit denotes a solid cell counted from `min_y`.
/// The caller checks the graph and cell geometry. Columns are stored in X/Z order.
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
                if value > INTERPOLATION_MARGIN && value <= MAX_CORNER_MAGNITUDE {
                    positive_corners |= 1_u64 << y;
                }
            }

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

    let bottom = min_y + used_y.trailing_zeros() as i32 * CELL_HEIGHT;
    let top = min_y + used_y.bit_width() as i32 * CELL_HEIGHT - 1;
    let max_x = min_x + (CHUNK_WIDTH - 1);
    let max_z = min_z + (CHUNK_WIDTH - 1);
    if !beardifier.may_affect(
        IVec3::new(min_x, bottom, min_z),
        IVec3::new(max_x, top, max_z),
    ) {
        return;
    }

    let mut affected_y = 0;
    while used_y != 0 {
        let cy = used_y.trailing_zeros();
        let y = min_y + cy as i32 * CELL_HEIGHT;
        if beardifier.may_affect(
            IVec3::new(min_x, y, min_z),
            IVec3::new(max_x, y + (CELL_HEIGHT - 1), max_z),
        ) {
            affected_y |= 1 << cy;
        }
        used_y &= used_y - 1;
    }

    for (column, mask) in cells.iter_mut().enumerate() {
        if *mask & affected_y == 0 {
            continue;
        }
        let x = min_x + (column / CELL_COLUMNS) as i32 * CELL_WIDTH;
        let z = min_z + (column % CELL_COLUMNS) as i32 * CELL_WIDTH;
        if beardifier.may_affect(
            IVec3::new(x, bottom, z),
            IVec3::new(x + (CELL_WIDTH - 1), top, z + (CELL_WIDTH - 1)),
        ) {
            *mask &= !affected_y;
        }
    }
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
    let mut witnesses = Witnesses::default();
    while needed_y != 0 {
        let y = needed_y.trailing_zeros() as usize;
        let bit = 1 << y;
        needed_y &= needed_y - 1;
        let base = y * MAX_INTERP;
        let toggle = column[base + toggle];
        if (-MAX_CORNER_MAGNITUDE..-INTERPOLATION_MARGIN).contains(&toggle) {
            witnesses[0] |= bit;
        }

        let t = column[base + thickness];
        let a = column[base + ridge_a];
        let b = column[base + ridge_b];
        if !(t.abs() <= MAX_CORNER_MAGNITUDE
            && a.abs() <= MAX_CORNER_MAGNITUDE
            && b.abs() <= MAX_CORNER_MAGNITUDE)
        {
            continue;
        }

        let a = a * NOODLE_RIDGE_SCALE;
        let b = b * NOODLE_RIDGE_SCALE;
        for (mask, value) in witnesses[1..]
            .iter_mut()
            .zip([t, t + a, t - a, t + b, t - b])
        {
            if value > WITNESS_MARGIN {
                *mask |= bit;
            }
        }
    }
    witnesses
}

#[cfg(test)]
mod tests {
    use super::{CORNER_COLUMNS, MAX_INTERP, MAX_SLICE_LEN, certified_cells};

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
        let cells =
            |slices: &[_]| certified_cells(slices, corners_y, [0, 1, 2, 3, 4], -64, -16, 0, None);
        assert_eq!(cells(&slices), [0b1111; 16]);

        // The top corner belongs only to the upper section.
        slices[4][(4 * corners_y + 4) * MAX_INTERP + 4] = f32::NAN;
        let mut expected = [0b1111; 16];
        expected[15] = 0b0111;
        assert_eq!(cells(&slices), expected);

        // The middle main corner is required by both sections.
        slices[0][2 * MAX_INTERP] = f32::NAN;
        expected[0] = 0b1001;
        assert_eq!(cells(&slices), expected);
    }
}

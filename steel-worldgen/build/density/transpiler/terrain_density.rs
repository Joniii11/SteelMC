//! matches the finaldensity graph handled by the SIMD terrain kernel

use std::collections::BTreeMap;

use super::TranspilerInput;
use crate::density::{DensityFunction, MappedType, MarkerType, TwoArgType};

pub(super) const TERRAIN_DENSITY_CHANNEL_COUNT: usize = 5;

/// A match has five interpolation markers in the normal combine traversal:
/// main, noodle toggle, noodle thickness, and the two noodle ridges.
pub(super) fn has_terrain_density_shape(df: &DensityFunction, input: &TranspilerInput) -> bool {
    const NOODLE_DISABLED_TOGGLE_MIN: f32 = -1_000_000.0;
    const NOODLE_DISABLED_DENSITY: f32 = 64.0;
    const NOODLE_RIDGE_SCALE: f32 = 1.5;

    let node = |df| resolve(df, &input.registry);

    let Some(DensityFunction::TwoArgumentSimple(outer)) = node(df) else {
        return false;
    };
    if outer.op != TwoArgType::Add || !is_constant(node(&outer.argument2), 0.0) {
        return false;
    }

    let Some(DensityFunction::TwoArgumentSimple(minimum)) = node(&outer.argument1) else {
        return false;
    };
    if minimum.op != TwoArgType::Min {
        return false;
    }

    let Some(DensityFunction::Mapped(main)) = node(&minimum.argument1) else {
        return false;
    };
    let Some(DensityFunction::RangeChoice(noodle)) = node(&minimum.argument2) else {
        return false;
    };
    if main.op != MappedType::Squeeze
        || (noodle.min_inclusive as f32).to_bits() != NOODLE_DISABLED_TOGGLE_MIN.to_bits()
        || (noodle.max_exclusive as f32).to_bits() != 0.0_f32.to_bits()
        || !is_constant(node(&noodle.when_in_range), NOODLE_DISABLED_DENSITY)
    {
        return false;
    }

    let Some(DensityFunction::TwoArgumentSimple(add)) = node(&noodle.when_out_of_range) else {
        return false;
    };
    let Some(DensityFunction::TwoArgumentSimple(scale)) = node(&add.argument2) else {
        return false;
    };
    if add.op != TwoArgType::Add
        || scale.op != TwoArgType::Mul
        || !is_constant(node(&scale.argument2), NOODLE_RIDGE_SCALE)
    {
        return false;
    }

    let Some(DensityFunction::TwoArgumentSimple(max)) = node(&scale.argument1) else {
        return false;
    };
    let Some(DensityFunction::Mapped(ridge_a)) = node(&max.argument1) else {
        return false;
    };
    let Some(DensityFunction::Mapped(ridge_b)) = node(&max.argument2) else {
        return false;
    };
    if max.op != TwoArgType::Max || ridge_a.op != MappedType::Abs || ridge_b.op != MappedType::Abs {
        return false;
    }

    [
        &main.input,
        &noodle.input,
        &add.argument1,
        &ridge_a.input,
        &ridge_b.input,
    ]
    .into_iter()
    .all(|df| {
        matches!(node(df), Some(DensityFunction::Marker(marker))
            if marker.kind == MarkerType::Interpolated
                && marker.cell_size_xz == input.cell_width
                && marker.cell_size_y == input.cell_height)
    })
}

const fn is_constant(df: Option<&DensityFunction>, expected: f32) -> bool {
    matches!(df, Some(DensityFunction::Constant(value))
        if (value.value as f32).to_bits() == expected.to_bits())
}

fn resolve<'a>(
    mut df: &'a DensityFunction,
    registry: &'a BTreeMap<String, DensityFunction>,
) -> Option<&'a DensityFunction> {
    let mut references = 0;
    loop {
        df = match df {
            DensityFunction::Reference(reference) => {
                references += 1;
                if references > registry.len() {
                    return None;
                }
                registry.get(&reference.id)?
            }
            DensityFunction::BlendDensity(blend) => &blend.input,
            DensityFunction::Marker(marker)
                if matches!(
                    marker.kind,
                    MarkerType::CacheOnce | MarkerType::CacheAllInCell
                ) =>
            {
                &marker.wrapped
            }
            _ => return Some(df),
        };
    }
}

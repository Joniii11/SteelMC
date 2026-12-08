//! Conservative certificate for an unread upper-Y raw Blended corner suffix.
//!
//! This is a codegen/read-domain proof, not a density simplifier. In particular,
//! mixed SIMD Lerp batches still evaluate both operands. The caller must retain
//! original batches and start omission at a complete consumer-batch boundary.

use std::collections::{BTreeMap, BTreeSet};

use crate::density::{CubicSpline, DensityFunction, SplineValue, YClampedGradient};

#[derive(Clone, Copy)]
enum ReadDomain {
    Absent,
    UnreadFrom(i32),
}

impl ReadDomain {
    fn both(self, other: Self) -> Self {
        match (self, other) {
            (Self::Absent, domain) | (domain, Self::Absent) => domain,
            (Self::UnreadFrom(a), Self::UnreadFrom(b)) => Self::UnreadFrom(a.max(b)),
        }
    }
}

/// Examines the actual interned channel list. No proof is emitted when any
/// channel is unsupported, has a missing/cyclic reference, or may read raw
/// Blended above an unproved bound. A completely Blended-free set stays None.
pub(super) fn unread_blended_from_y<'a>(
    inners: impl IntoIterator<Item = &'a DensityFunction>,
    registry: &BTreeMap<String, DensityFunction>,
) -> Option<i32> {
    let mut combined = ReadDomain::Absent;
    for inner in inners {
        combined = combined.both(read_domain(inner, registry, &mut BTreeSet::new())?);
    }
    match combined {
        ReadDomain::Absent => None,
        ReadDomain::UnreadFrom(y) => Some(y),
    }
}

fn read_domain<'a>(
    df: &'a DensityFunction,
    registry: &'a BTreeMap<String, DensityFunction>,
    active: &mut BTreeSet<&'a str>,
) -> Option<ReadDomain> {
    // Do not reuse graph::has_blended_noise: its supported grammar is narrower.
    if !contains_blended(df, registry, &mut BTreeSet::new())? {
        return Some(ReadDomain::Absent);
    }
    match df {
        DensityFunction::Reference(reference) => {
            if !active.insert(&reference.id) {
                return None;
            }
            let result = registry
                .get(&reference.id)
                .and_then(|target| read_domain(target, registry, active));
            active.remove(reference.id.as_str());
            result
        }
        DensityFunction::Marker(marker) => read_domain(&marker.wrapped, registry, active),
        DensityFunction::BlendDensity(blend) => read_domain(&blend.input, registry, active),
        DensityFunction::TwoArgumentSimple(binary) => {
            // With a literal operand there can be no expensive common subtree
            // to hoist ahead of the other operand's Lerp guard. Do not extend
            // this to arbitrary raw-free operands without a CSE-scope proof.
            if matches!(&*binary.argument1, DensityFunction::Constant(_)) {
                read_domain(&binary.argument2, registry, active)
            } else if matches!(&*binary.argument2, DensityFunction::Constant(_)) {
                read_domain(&binary.argument1, registry, active)
            } else {
                None
            }
        }
        DensityFunction::Lerp(lerp) => {
            if contains_blended(&lerp.alpha, registry, &mut BTreeSet::new())? {
                return None;
            }
            if let DensityFunction::YClampedGradient(gradient) = &*lerp.alpha
                && exact_zero_upper_endpoint(gradient)
                && !contains_blended(&lerp.first, registry, &mut BTreeSet::new())?
            {
                // The complete tree was validated above, including the second
                // branch. Scalar alpha==0 and all-zero SIMD masks omit it.
                return Some(ReadDomain::UnreadFrom(gradient.to_y));
            }
            let first = read_domain(&lerp.first, registry, active)?;
            let second = read_domain(&lerp.second, registry, active)?;
            Some(first.both(second))
        }
        _ => None,
    }
}

fn exact_zero_upper_endpoint(gradient: &YClampedGradient) -> bool {
    let Some(width) = gradient.to_y.checked_sub(gradient.from_y) else {
        return false;
    };
    // Positive i32 powers of two are exactly representable in f32. With the
    // emitter's casts, coefficient=-1/width, width*coefficient=-1, and 1+-1=0
    // exactly. No f64 sampler, arbitrary Y scan, or approximate bound is used.
    width > 0
        && (width as u32).is_power_of_two()
        && (gradient.from_value as f32).to_bits() == 1.0_f32.to_bits()
        && (gradient.to_value as f32).to_bits() == 0.0_f32.to_bits()
}

/// Complete absence check for the explicitly supported grammar. Boolean OR is
/// deliberately non-short-circuiting: a raw leaf cannot hide a missing or
/// cyclic reference elsewhere in the tree. Coordinate-changing forms decline.
fn contains_blended<'a>(
    df: &'a DensityFunction,
    registry: &'a BTreeMap<String, DensityFunction>,
    active: &mut BTreeSet<&'a str>,
) -> Option<bool> {
    match df {
        DensityFunction::BlendedNoise(_) => Some(true),
        DensityFunction::Constant(_)
        | DensityFunction::YClampedGradient(_)
        | DensityFunction::Noise(_)
        | DensityFunction::ShiftA(_)
        | DensityFunction::ShiftB(_)
        | DensityFunction::Shift(_)
        | DensityFunction::EndIslands
        | DensityFunction::BlendAlpha(_)
        | DensityFunction::BlendOffset(_)
        | DensityFunction::DistanceToPoint(_) => Some(false),
        DensityFunction::Reference(reference) => {
            if !active.insert(&reference.id) {
                return None;
            }
            let result = registry
                .get(&reference.id)
                .and_then(|target| contains_blended(target, registry, active));
            active.remove(reference.id.as_str());
            result
        }
        DensityFunction::ShiftedNoise(noise) => Some(
            contains_blended(&noise.shift_x, registry, active)?
                | contains_blended(&noise.shift_y, registry, active)?
                | contains_blended(&noise.shift_z, registry, active)?,
        ),
        DensityFunction::TwoArgumentSimple(binary) => Some(
            contains_blended(&binary.argument1, registry, active)?
                | contains_blended(&binary.argument2, registry, active)?,
        ),
        DensityFunction::Mapped(mapped) => contains_blended(&mapped.input, registry, active),
        DensityFunction::Clamp(clamp) => contains_blended(&clamp.input, registry, active),
        DensityFunction::Lerp(lerp) => Some(
            contains_blended(&lerp.alpha, registry, active)?
                | contains_blended(&lerp.first, registry, active)?
                | contains_blended(&lerp.second, registry, active)?,
        ),
        DensityFunction::RangeChoice(choice) => Some(
            contains_blended(&choice.input, registry, active)?
                | contains_blended(&choice.when_in_range, registry, active)?
                | contains_blended(&choice.when_out_of_range, registry, active)?,
        ),
        DensityFunction::IntervalSelect(select) => {
            let mut present = contains_blended(&select.input, registry, active)?;
            for branch in &select.functions {
                present |= contains_blended(branch, registry, active)?;
            }
            Some(present)
        }
        DensityFunction::Spline(spline) => {
            spline_contains_blended(&spline.spline, registry, active)
        }
        DensityFunction::WeirdScaledSampler(sampler) => {
            contains_blended(&sampler.input, registry, active)
        }
        DensityFunction::BlendDensity(blend) => contains_blended(&blend.input, registry, active),
        DensityFunction::Marker(marker) => contains_blended(&marker.wrapped, registry, active),
        DensityFunction::FindTopSurface(_) | DensityFunction::Slice(_) => None,
    }
}

fn spline_contains_blended<'a>(
    spline: &'a CubicSpline,
    registry: &'a BTreeMap<String, DensityFunction>,
    active: &mut BTreeSet<&'a str>,
) -> Option<bool> {
    let mut present = contains_blended(&spline.coordinate, registry, active)?;
    for point in &spline.points {
        if let SplineValue::Spline(nested) = &point.value {
            present |= spline_contains_blended(nested, registry, active)?;
        }
    }
    Some(present)
}

#[cfg(test)]
#[path = "blended_corner_prefix_tests.rs"]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::density::{
    Axis, BlendedNoise, DensityFunction, Lerp, Noise, Reference, Slice, TwoArgType,
    TwoArgumentSimple, YClampedGradient,
};

use super::unread_blended_from_y;

fn raw() -> DensityFunction {
    DensityFunction::BlendedNoise(BlendedNoise {
        xz_scale: 0.25,
        y_scale: 0.125,
        xz_factor: 80.0,
        y_factor: 160.0,
        smear_scale_multiplier: 8.0,
        noise: None,
    })
}

fn reference(id: &str) -> DensityFunction {
    DensityFunction::Reference(Reference {
        id: id.into(),
        resolved: None,
    })
}

fn slide(second: DensityFunction, from_y: i32, to_y: i32) -> DensityFunction {
    DensityFunction::Lerp(Lerp {
        alpha: Arc::new(DensityFunction::YClampedGradient(YClampedGradient {
            from_y,
            to_y,
            from_value: 1.0,
            to_value: 0.0,
        })),
        first: Arc::new(DensityFunction::constant(-0.078125)),
        second: Arc::new(second),
    })
}

fn binary(a: DensityFunction, b: DensityFunction) -> DensityFunction {
    DensityFunction::TwoArgumentSimple(TwoArgumentSimple {
        op: TwoArgType::Add,
        argument1: Arc::new(a),
        argument2: Arc::new(b),
    })
}

#[test]
fn upper_endpoint_is_symbolic_and_reference_aware() {
    // Deliberately beyond the rejected old +/-4096 scan: no global-Y bound.
    let registry = BTreeMap::from([("noise".into(), raw())]);
    let inner = slide(reference("noise"), 50_000, 50_016);
    assert_eq!(unread_blended_from_y(&[inner], &registry), Some(50_016));
}

#[test]
fn every_physical_inner_must_be_proved() {
    let registry = BTreeMap::new();
    assert_eq!(
        unread_blended_from_y(&[slide(raw(), 240, 256), raw()], &registry),
        None
    );
    assert_eq!(
        unread_blended_from_y(&[DensityFunction::constant(0.0)], &registry),
        None
    );
    assert_eq!(
        unread_blended_from_y(&[slide(raw(), 240, 256), slide(raw(), 288, 320)], &registry),
        Some(320),
    );
}

#[test]
fn missing_and_cyclic_references_do_not_hide_behind_raw_leaves() {
    let missing = slide(binary(raw(), reference("missing")), 240, 256);
    assert_eq!(unread_blended_from_y(&[missing], &BTreeMap::new()), None);
    let cyclic = BTreeMap::from([("a".into(), reference("b")), ("b".into(), reference("a"))]);
    assert_eq!(
        unread_blended_from_y(&[slide(binary(raw(), reference("a")), 240, 256)], &cyclic),
        None
    );
}

#[test]
fn transformed_y_and_alpha_raw_reads_decline() {
    let slice = DensityFunction::Slice(Slice {
        axis: Axis::Y,
        coordinate: 0,
        input: Arc::new(raw()),
    });
    assert_eq!(
        unread_blended_from_y(&[slide(slice, 240, 256)], &BTreeMap::new()),
        None
    );
    let alpha_raw = DensityFunction::Lerp(Lerp {
        alpha: Arc::new(raw()),
        first: Arc::new(DensityFunction::constant(0.0)),
        second: Arc::new(slide(raw(), 240, 256)),
    });
    assert_eq!(unread_blended_from_y(&[alpha_raw], &BTreeMap::new()), None);
}

#[test]
fn unsupported_fp_and_overflow_cannot_be_certificates() {
    for (from_y, to_y) in [(232, 256), (256, 256), (257, 256), (i32::MIN, i32::MAX)] {
        assert_eq!(
            unread_blended_from_y(&[slide(raw(), from_y, to_y)], &BTreeMap::new()),
            None
        );
    }
    for endpoint in [-0.0, f64::NAN, f64::INFINITY, 0.001] {
        let mut inner = slide(raw(), 240, 256);
        if let DensityFunction::Lerp(lerp) = &mut inner {
            lerp.alpha = Arc::new(DensityFunction::YClampedGradient(YClampedGradient {
                from_y: 240,
                to_y: 256,
                from_value: 1.0,
                to_value: endpoint,
            }));
        }
        assert_eq!(unread_blended_from_y(&[inner], &BTreeMap::new()), None);
    }
}

#[test]
fn only_literal_binary_siblings_allow_bound_propagation() {
    let literal = binary(slide(raw(), 240, 256), DensityFunction::constant(0.0));
    assert_eq!(
        unread_blended_from_y(&[literal], &BTreeMap::new()),
        Some(256)
    );
    let other = DensityFunction::Noise(Noise {
        noise_id: "test".into(),
        xz_scale: 1.0,
        y_scale: 1.0,
        noise: None,
    });
    let nonliteral = binary(slide(raw(), 240, 256), other);
    assert_eq!(unread_blended_from_y(&[nonliteral], &BTreeMap::new()), None);
}

//! resolve surface rules below the preliminary surface from y and biome sets
//! anything undecidable stays opaque and falls back to the full rule

/// A surface rule tree reduced to what is decidable below the preliminary surface.
#[derive(Debug)]
pub enum PartialSurfaceRule {
    /// Place the rule's block state at this index.
    Block(usize),
    /// A material ore rule, indexed in the original depth-first evaluation order.
    OreVein(usize),
    /// Children in order; the first that places a block wins.
    Sequence(&'static [Self]),
    /// Run the rule when the condition holds.
    Condition(PartialSurfaceCondition, &'static Self),
    /// A result that depends on more than Y and biome (e.g. badlands bands).
    Opaque,
}

/// A surface condition reduced to what is decidable below the preliminary surface.
#[derive(Debug)]
pub enum PartialSurfaceCondition {
    /// `block_y >= min_surface_level`: false for every block resolved here.
    AbovePreliminarySurface,
    /// Membership in the rule's `biome_is` set at this index.
    BiomeSet(usize),
    /// `vertical_gradient`: true at and below the first Y, false at and above
    /// the second, a positional random draw in between.
    VerticalGradient {
        /// Highest Y where the condition always holds.
        true_at_and_below: i32,
        /// Lowest Y where the condition never holds.
        false_at_and_above: i32,
    },
    /// `y_above` without stone depth or surface-depth scaling.
    YAtLeast(i32),
    /// Logical negation.
    Not(&'static Self),
    /// Depends on more than Y and biome (noise, stone depth, water, ...).
    Opaque,
}

/// What a surface rule does to a default block, when decidable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartialSurfaceOutcome {
    /// The rule places nothing.
    Keep,
    /// The rule places the block state at this index.
    Place(usize),
    /// The full rule must run for this block.
    Evaluate,
}

/// Ordered material ore returns that can precede a known block, no change, or a full evaluation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PartialSurfacePlan {
    /// Each set bit tests a prefilled ore result. Lower indices occur earlier in the rule tree.
    pub ore_mask: u64,
    /// The action when none of the selected material ore rules places a block.
    pub fallback: PartialSurfaceOutcome,
}

impl PartialSurfacePlan {
    /// A plan whose remaining decision requires the normal generated surface rule.
    pub const EVALUATE: Self = Self::plain(PartialSurfaceOutcome::Evaluate);
    const fn plain(fallback: PartialSurfaceOutcome) -> Self {
        Self {
            ore_mask: 0,
            fallback,
        }
    }

    /// First applicable material result in the original rule order.
    #[must_use]
    pub fn first_ore(self, results: &[Option<crate::BlockStateId>]) -> Option<crate::BlockStateId> {
        let mut mask = self.ore_mask;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            if let Some(Some(state)) = results.get(index) {
                return Some(*state);
            }
            mask &= mask - 1;
        }
        None
    }
}

impl PartialSurfaceRule {
    /// Resolve below the preliminary surface when no material values are known.
    #[must_use]
    pub fn resolve(&self, block_y: i32, biome_set_mask: u64) -> PartialSurfaceOutcome {
        let plan = self.plan(block_y, biome_set_mask);
        if plan.ore_mask == 0 {
            plan.fallback
        } else {
            PartialSurfaceOutcome::Evaluate
        }
    }

    /// Precompute a decision from height and biome, retaining earlier material returns.
    #[must_use]
    pub fn plan(&self, block_y: i32, biome_set_mask: u64) -> PartialSurfacePlan {
        use PartialSurfaceOutcome::{Keep, Place};
        match self {
            Self::Block(index) => PartialSurfacePlan::plain(Place(*index)),
            Self::OreVein(index) if *index < u64::BITS as usize => PartialSurfacePlan {
                ore_mask: 1 << index,
                fallback: Keep,
            },
            Self::OreVein(_) | Self::Opaque => PartialSurfacePlan::EVALUATE,
            Self::Sequence(rules) => {
                let mut plan = PartialSurfacePlan::plain(Keep);
                for rule in *rules {
                    let child = rule.plan(block_y, biome_set_mask);
                    plan.ore_mask |= child.ore_mask;
                    plan.fallback = child.fallback;
                    if plan.fallback != Keep {
                        break;
                    }
                }
                plan
            }
            Self::Condition(condition, then_run) => {
                match condition.resolve(block_y, biome_set_mask) {
                    Some(false) => PartialSurfacePlan::plain(Keep),
                    Some(true) => then_run.plan(block_y, biome_set_mask),
                    None => {
                        let child = then_run.plan(block_y, biome_set_mask);
                        if child == PartialSurfacePlan::plain(Keep) {
                            child
                        } else {
                            PartialSurfacePlan::EVALUATE
                        }
                    }
                }
            }
        }
    }
}

impl PartialSurfaceCondition {
    /// `Some` when the condition is decided by `block_y` and the biome sets.
    #[must_use]
    pub fn resolve(&self, block_y: i32, biome_set_mask: u64) -> Option<bool> {
        match self {
            Self::AbovePreliminarySurface => Some(false),
            Self::BiomeSet(index) => Some(biome_set_mask & 1 << index != 0),
            Self::VerticalGradient {
                true_at_and_below,
                false_at_and_above,
            } => {
                if block_y <= *true_at_and_below {
                    Some(true)
                } else if block_y >= *false_at_and_above {
                    Some(false)
                } else {
                    None
                }
            }
            Self::YAtLeast(anchor) => Some(block_y >= *anchor),
            Self::Not(condition) => condition
                .resolve(block_y, biome_set_mask)
                .map(|value| !value),
            Self::Opaque => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PartialSurfaceCondition as C, PartialSurfaceOutcome as O, PartialSurfaceRule as R,
    };

    /// Shaped like the 26.x overworld rule's top level.
    static RULE: R = R::Sequence(&[
        R::Condition(
            C::VerticalGradient {
                true_at_and_below: -64,
                false_at_and_above: -59,
            },
            &R::Block(0),
        ),
        R::Condition(C::AbovePreliminarySurface, &R::Block(1)),
        R::Condition(
            C::BiomeSet(3),
            &R::Sequence(&[R::Condition(C::Opaque, &R::Block(2))]),
        ),
        R::Condition(
            C::VerticalGradient {
                true_at_and_below: 0,
                false_at_and_above: 8,
            },
            &R::Block(4),
        ),
    ]);

    #[test]
    fn undecidable_branches_force_evaluation_only_when_they_could_place() {
        let sulfur = 1 << 3;
        assert_eq!(RULE.resolve(-64, 0), O::Place(0));
        assert_eq!(RULE.resolve(-62, 0), O::Evaluate); // bedrock gradient draw
        assert_eq!(RULE.resolve(-30, 0), O::Place(4));
        assert_eq!(RULE.resolve(4, 0), O::Evaluate); // deepslate gradient draw
        assert_eq!(RULE.resolve(40, 0), O::Keep);
        assert_eq!(RULE.resolve(40, sulfur), O::Evaluate); // sulfur noise
        assert_eq!(RULE.resolve(-64, sulfur), O::Place(0)); // bedrock comes first
    }

    #[test]
    fn material_returns_respect_earlier_rules_and_dynamic_conditions() {
        static RULE: R = R::Sequence(&[
            R::Condition(C::YAtLeast(0), &R::Block(0)),
            R::Condition(C::BiomeSet(0), &R::OreVein(0)),
            R::OreVein(1),
            R::Condition(C::Opaque, &R::OreVein(2)),
            R::OreVein(3),
            R::Block(1),
        ]);
        let results = [
            Some(crate::BlockStateId(10)),
            Some(crate::BlockStateId(11)),
            Some(crate::BlockStateId(12)),
            Some(crate::BlockStateId(13)),
        ];

        let bedrock = RULE.plan(0, 1);
        assert_eq!(bedrock.first_ore(&results), None);
        assert_eq!(bedrock.fallback, O::Place(0));
        assert_eq!(RULE.plan(-1, 1).first_ore(&results), results[0]);
        let plan = RULE.plan(-1, 0);
        assert_eq!(plan.first_ore(&results), results[1]);
        assert_eq!(plan.first_ore(&[None, None, results[2], results[3]]), None);
        assert_eq!(plan.fallback, O::Evaluate);
    }
}

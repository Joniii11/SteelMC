//! Shared results for the same seeded aquifer centers in overlapping chunks.

use std::sync::atomic::{AtomicU64, Ordering};

use steel_utils::BlockStateId;

use super::FluidStatus;

const SLOT_AXIS_BITS: u32 = 6;
const SLOT_AXIS_MASK: i32 = (1 << SLOT_AXIS_BITS) - 1;
const SLOT_COUNT: usize = 1 << (3 * SLOT_AXIS_BITS);

const LEVEL_BITS: u32 = i16::BITS;
const VALUE_BITS: u32 = LEVEL_BITS + 1;
const LEVEL_MASK: u64 = (1 << LEVEL_BITS) - 1;
const VALUE_MASK: u64 = (1 << VALUE_BITS) - 1;
const LAVA_BIT: u64 = 1 << LEVEL_BITS;
const OCCUPIED_BIT: u64 = 1 << (u64::BITS - 1);

/// Memoizes fluid status for overlapping aquifers built by one world generator.
/// Each entry is one atomic word, so simultaneous misses can compute the same
/// pure result and tag collisions only trigger recomputation.
pub struct AquiferFluidStatusCache {
    slots: Box<[AtomicU64]>,
}

impl Default for AquiferFluidStatusCache {
    fn default() -> Self {
        Self {
            slots: (0..SLOT_COUNT).map(|_| AtomicU64::new(0)).collect(),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct FluidCacheSlot {
    index: usize,
    tag: u64,
}

impl FluidCacheSlot {
    /// Keep the high coordinate bits as a tag to distinguish cells sharing a slot.
    pub(super) fn new(x: i32, y: i32, z: i32) -> Option<Self> {
        let high_x = i16::try_from(x >> SLOT_AXIS_BITS).ok()? as u16;
        let high_z = i16::try_from(z >> SLOT_AXIS_BITS).ok()? as u16;
        let high_y = i8::try_from(y >> SLOT_AXIS_BITS).ok()? as u8;

        let index = (((x & SLOT_AXIS_MASK) << (2 * SLOT_AXIS_BITS))
            | ((z & SLOT_AXIS_MASK) << SLOT_AXIS_BITS)
            | (y & SLOT_AXIS_MASK)) as usize;
        let tag = OCCUPIED_BIT
            | (u64::from(high_x) << (VALUE_BITS + u8::BITS + u16::BITS))
            | (u64::from(high_z) << (VALUE_BITS + u8::BITS))
            | (u64::from(high_y) << VALUE_BITS);
        Some(Self { index, tag })
    }
}

impl AquiferFluidStatusCache {
    #[inline]
    pub(super) fn get(
        &self,
        key: FluidCacheSlot,
        lava: BlockStateId,
        default: BlockStateId,
    ) -> Option<FluidStatus> {
        let packed = self.slots[key.index].load(Ordering::Relaxed);
        (packed & !VALUE_MASK == key.tag).then(|| FluidStatus {
            fluid_type: if packed & LAVA_BIT == 0 {
                default
            } else {
                lava
            },
            fluid_level: i32::from((packed & LEVEL_MASK) as i16),
        })
    }

    pub(super) fn store(
        &self,
        key: FluidCacheSlot,
        status: FluidStatus,
        lava: BlockStateId,
        default: BlockStateId,
    ) {
        let Ok(level) = i16::try_from(status.fluid_level) else {
            return;
        };

        if status.fluid_type == lava || status.fluid_type == default {
            let is_lava = u64::from(status.fluid_type == lava) << LEVEL_BITS;
            let packed = key.tag | is_lava | u64::from(level as u16);
            self.slots[key.index].store(packed, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::BlockStateId;

    use super::{AquiferFluidStatusCache, FluidCacheSlot, FluidStatus, SLOT_AXIS_BITS};
    use crate::noise::aquifer::WAY_BELOW_MIN_Y;

    #[test]
    fn colliding_cells_keep_their_full_coordinates_and_fluid_status() {
        let cache = AquiferFluidStatusCache::default();
        let first = FluidCacheSlot::new(-1, -3, -9).expect("valid cell");
        let second = FluidCacheSlot::new(-1 + (1 << SLOT_AXIS_BITS), -3, -9).expect("valid cell");
        let (lava, default) = (BlockStateId(1), BlockStateId(2));
        let status = FluidStatus {
            fluid_level: WAY_BELOW_MIN_Y,
            fluid_type: lava,
        };
        cache.store(first, status, lava, default);
        assert_eq!(
            cache
                .get(first, lava, default)
                .map(|value| value.fluid_level),
            Some(status.fluid_level)
        );
        assert_eq!(
            cache
                .get(first, lava, default)
                .map(|value| value.fluid_type),
            Some(lava)
        );
        assert!(cache.get(second, lava, default).is_none());
        let status = FluidStatus {
            fluid_level: 0,
            fluid_type: default,
        };
        cache.store(second, status, lava, default);
        assert!(cache.get(first, lava, default).is_none());
        assert_eq!(
            cache
                .get(second, lava, default)
                .map(|value| value.fluid_type),
            Some(default)
        );
    }
}

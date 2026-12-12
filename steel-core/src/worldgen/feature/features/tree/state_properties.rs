use std::sync::LazyLock;

use steel_registry::REGISTRY;
use steel_registry::blocks::{
    block_state_ext::BlockStateExt as _, properties::BlockStateProperties,
};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::BlockStateId;

/// Immutable tag and property results used while placing and updating leaves.
#[derive(Clone, Copy)]
pub(super) struct TreeStateProperties {
    pub(super) distance: Option<u8>,
    pub(super) neighbor_distance: Option<u8>,
    pub(super) is_leaf: bool,
    pub(super) waterlogged: bool,
    pub(super) accepts_foliage: bool,
}

impl TreeStateProperties {
    pub(super) fn for_state(state: BlockStateId) -> Self {
        // The global registry is frozen before world generation can read block states.
        static PROPERTIES: LazyLock<Box<[TreeStateProperties]>> = LazyLock::new(|| {
            (0..REGISTRY.blocks.next_state_id)
                .map(BlockStateId)
                .map(TreeStateProperties::read)
                .collect()
        });
        PROPERTIES[usize::from(state.0)]
    }

    fn read(state: BlockStateId) -> Self {
        let block = state.get_block();
        let distance = state.try_get_value(&BlockStateProperties::DISTANCE);
        Self {
            distance,
            neighbor_distance: if block.has_tag(BlockTag::PREVENTS_NEARBY_LEAF_DECAY) {
                Some(0)
            } else {
                distance
            },
            is_leaf: block.has_tag(BlockTag::LEAVES),
            waterlogged: state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(true),
            accepts_foliage: state.try_get_value(&BlockStateProperties::PERSISTENT) != Some(true)
                && (state.is_air() || block.has_tag(BlockTag::REPLACEABLE_BY_TREES)),
        }
    }
}

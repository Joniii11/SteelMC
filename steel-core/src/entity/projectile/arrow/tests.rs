use std::sync::Arc;

use glam::DVec3;
use simdnbt::owned::NbtCompound;
use steel_registry::{
    init_vanilla_registry, item_stack::ItemStack, vanilla_blocks, vanilla_entities, vanilla_items,
};
use steel_utils::{BlockPos, ChunkPos, WorldAabb, types::UpdateFlags};

use super::{AbstractArrow, ArrowPickup, flight};
use crate::behavior::init_behaviors;
use crate::entity::create_entity_instance;
use crate::entity::entities::ArrowEntity;
use crate::entity::{
    Entity, EntitySpawnReason, SharedEntity, init_entities, load_entity_recursive_owned,
};
use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

#[test]
fn arrow_stops_at_wall_survives_reload_and_can_be_picked_up_once_after_shaking() {
    init_vanilla_registry();
    init_entities();
    init_behaviors();
    let fixture = fresh_test_world("arrow_embedded_pickup");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let wall = BlockPos::new(8, 65, 8);
    assert!(world.set_block(
        wall,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let start = DVec3::new(6.5, 65.5, 8.5);
    let player = TestPlayerBuilder::new(Arc::clone(world), "Archer", 27).build();
    let owner = Arc::clone(&player) as SharedEntity;
    let arrow = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        28,
        start,
        Arc::downgrade(world),
    ));
    arrow.configure_shot(
        &owner,
        ItemStack::new(&vanilla_items::ARROW),
        Some(&ItemStack::new(&vanilla_items::BOW)),
        true,
    );
    arrow.set_velocity(DVec3::X * 3.0);
    world
        .try_add_entity(Arc::clone(&arrow) as SharedEntity)
        .expect("arrow joins loaded world");
    Arc::clone(&arrow).tick();
    assert!(arrow.in_ground());
    assert_eq!(
        arrow.position(),
        DVec3::new(8.0 - f64::from(flight::IMPACT_OFFSET), 65.5, 8.5)
    );
    assert!(!arrow.is_crit_arrow());
    assert_eq!(arrow.velocity(), DVec3::ZERO);

    let mut saved = NbtCompound::new();
    arrow.save_additional(&mut saved);
    saved.insert("id", "minecraft:arrow");
    let loaded = load_entity_recursive_owned(world, &saved, EntitySpawnReason::Load, |_| {})
        .expect("vanilla arrow factory loads projectile");
    let restored = loaded.root;
    restored.set_position_local(arrow.position());
    assert_eq!(restored.projectile_owner_uuid(), Some(owner.uuid()));
    let mut data = NbtCompound::new();
    restored.save_additional(&mut data);
    assert_eq!(data.compound("item"), saved.compound("item"));
    assert_eq!(data.compound("weapon"), saved.compound("weapon"));
    assert_eq!(
        data.compound("inBlockState"),
        saved.compound("inBlockState")
    );
    assert_eq!(data.byte("pickup"), Some(ArrowPickup::Allowed as i8));
    let arrow_count = || {
        player
            .inventory
            .lock()
            .get_items()
            .iter()
            .filter(|item| item.is(&vanilla_items::ARROW))
            .map(ItemStack::count)
            .sum::<i32>()
    };
    for _ in 0..super::SHAKE_TICKS {
        Arc::clone(&restored).player_touch(&player);
        assert_eq!(arrow_count(), 0);
        Arc::clone(&restored).tick();
    }
    Arc::clone(&restored).player_touch(&player);
    assert!(restored.is_removed());
    Arc::clone(&restored).player_touch(&player);
    assert_eq!(arrow_count(), 1);
}

#[test]
fn arrow_resumes_flight_if_embedded_block_is_removed() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("arrow_wall_release");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let wall = BlockPos::new(9, 65, 5);
    assert!(world.set_block(
        wall,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let arrow = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        17,
        DVec3::new(8.5, 65.5, 5.5),
        Arc::downgrade(world),
    ));
    arrow.set_velocity(DVec3::X);
    Arc::clone(&arrow).tick();
    assert!(arrow.in_ground());
    assert!(world.set_block(
        wall,
        vanilla_blocks::AIR.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    Arc::clone(&arrow).tick();
    assert!(!arrow.in_ground());
    Arc::clone(&arrow).tick();
    assert_eq!(arrow.velocity(), DVec3::NEG_Y * flight::GRAVITY);
    let old_position = arrow.position();
    Arc::clone(&arrow).tick();
    assert_eq!(
        arrow.position(),
        old_position + DVec3::NEG_Y * flight::GRAVITY
    );
}

#[test]
fn arrow_ray_uses_entry_faces_for_exact_and_expanded_entity_boxes() {
    let bounds = WorldAabb::new(1.0, 0.0, 0.0, 2.0, 1.0, 1.0);
    let direction = DVec3::X * 2.0;
    for start in [DVec3::new(1.5, 0.5, 0.5), DVec3::new(1.0, 0.5, 0.5)] {
        assert!(flight::entry_point(bounds, start, start + direction).is_none());
    }
    let from = DVec3::new(0.0, 0.5, 0.5);
    assert_eq!(
        flight::entry_point(bounds, from, from + direction),
        Some(DVec3::new(1.0, 0.5, 0.5))
    );
    assert!(flight::entry_point(bounds, from, from + DVec3::X).is_none());
}

#[test]
fn arrow_collides_with_scaffolding_top_from_above_but_flies_underneath_from_the_side() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("arrow_scaffolding_collider");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let block = BlockPos::new(8, 65, 8);
    assert!(world.set_block(
        block,
        vanilla_blocks::SCAFFOLDING.default_state(),
        UpdateFlags::UPDATE_NONE
    ));

    let side = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        17,
        DVec3::new(7.5, 65.95, 8.5),
        Arc::downgrade(world),
    ));
    side.set_velocity(DVec3::X * 2.0);
    Arc::clone(&side).tick();
    assert_eq!(side.position().x, 9.5);
    assert!(!side.in_ground());

    let above = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        18,
        DVec3::new(8.5, 66.5, 8.5),
        Arc::downgrade(world),
    ));
    above.set_velocity(DVec3::NEG_Y);
    Arc::clone(&above).tick();
    assert!(above.in_ground());
}

#[test]
fn piercing_arrow_hits_entities_in_distance_order_and_stops_before_third_target() {
    init_vanilla_registry();
    init_entities();
    init_behaviors();
    let fixture = fresh_test_world("arrow_pierce_order");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    // Register the furthest cow first to exercise sorting independent of world insertion order.
    let cows = [11.0, 9.0, 7.0].map(|x| {
        let cow = create_entity_instance(world, &vanilla_entities::COW, DVec3::new(x, 65.0, 8.5))
            .expect("registered cow");
        world
            .try_add_entity(Arc::clone(&cow))
            .expect("loaded cow chunk");
        cow
    });
    let health = || {
        cows.each_ref()
            .map(|cow| cow.as_living_entity().expect("living cow").get_health())
    };
    let before = health();
    let arrow = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        0,
        DVec3::new(5.5, 65.75, 8.5),
        Arc::downgrade(world),
    ));
    arrow.arrow_base().state.lock().base_damage = 0.5;
    arrow.with_arrow_data(|data| data.pierce_level.set(1));
    arrow.set_velocity(DVec3::X * 6.0);
    world
        .try_add_entity(Arc::clone(&arrow) as SharedEntity)
        .expect("arrow joins loaded world");
    Arc::clone(&arrow).tick();
    assert!(arrow.is_removed());
    assert_eq!(health(), [before[0], before[1] - 3.0, before[2] - 3.0]);
}

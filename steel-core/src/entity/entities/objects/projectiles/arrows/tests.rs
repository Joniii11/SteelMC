use std::io::Cursor;
use std::sync::Arc;

use simdnbt::borrow::read_compound;
use steel_registry::{
    MobEffectInstance as PotionEffect, init_vanilla_registry, vanilla_blocks, vanilla_entities,
    vanilla_potions,
};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, ChunkPos};

use super::*;
use crate::behavior::init_behaviors;
use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

#[test]
fn tipped_hits_apply_base_and_custom_effects_with_the_pickup_stacks_scale_and_flags() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("tipped_arrow_effects");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let target = TestPlayerBuilder::new(Arc::clone(world), "Target", 1).build();
    let arrow = ArrowEntity::new(
        &vanilla_entities::ARROW,
        2,
        DVec3::ZERO,
        Arc::downgrade(world),
    );
    let mut stack = ItemStack::new(&vanilla_items::TIPPED_ARROW);
    let duration_scale = stack.get_or_default(vanilla_components::POTION_DURATION_SCALE, 1.0);
    let contents = PotionContents::new(
        None,
        None,
        vec![PotionEffect::new(
            vanilla_mob_effects::LUCK,
            19,
            2,
            true,
            false,
            true,
            None,
        )],
        None,
    )
    .with_potion(&vanilla_potions::SWIFTNESS);
    let color = contents.get_color();
    let speed = contents
        .all_effects()
        .into_iter()
        .find(|effect| effect.effect() == vanilla_mob_effects::SPEED)
        .expect("swiftness has a speed effect");
    stack.set(vanilla_components::POTION_CONTENTS, contents);
    arrow.set_pickup_item(stack);
    assert_eq!(*arrow.entity_data.lock().id_effect_color.get(), color);
    arrow.do_post_hurt_effects(target.as_ref());
    let applied = target
        .mob_effect(vanilla_mob_effects::LUCK)
        .expect("custom tipped effect");
    assert_eq!((applied.duration(), applied.amplifier()), (2, 2));
    assert!(applied.is_ambient() && !applied.is_visible() && applied.show_icon());
    assert_eq!(
        target
            .mob_effect(vanilla_mob_effects::SPEED)
            .expect("base potion effect")
            .duration(),
        speed.with_scaled_duration(duration_scale).duration()
    );
}

#[test]
fn embedded_potion_bearing_arrow_decays_on_its_six_hundredth_ground_tick() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("tipped_arrow_decay");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    assert!(world.set_block(
        BlockPos::new(8, 63, 8),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let arrow = Arc::new(ArrowEntity::new(
        &vanilla_entities::ARROW,
        1,
        DVec3::new(8.5, 63.5, 8.5),
        Arc::downgrade(world),
    ));
    let mut stack = ItemStack::new(&vanilla_items::TIPPED_ARROW);
    // White and a plain arrow have the same encoded color, but only one has potion contents.
    stack.set(
        vanilla_components::POTION_CONTENTS,
        PotionContents::new(None, Some(-1), Vec::new(), None),
    );
    arrow.set_pickup_item(stack);
    for _ in 1..EXPOSED_POTION_DECAY_TICKS {
        Arc::clone(&arrow).tick();
    }
    assert!(arrow.pickup_item().is(&vanilla_items::TIPPED_ARROW));
    assert_eq!(arrow.in_ground_ticks(), EXPOSED_POTION_DECAY_TICKS - 1);
    Arc::clone(&arrow).tick();
    assert!(arrow.pickup_item().is(&vanilla_items::ARROW));
    assert!(
        arrow
            .pickup_item()
            .get(vanilla_components::POTION_CONTENTS)
            .is_none()
    );
    assert_eq!(
        *arrow.entity_data.lock().id_effect_color.get(),
        NO_EFFECT_COLOR
    );
}

#[test]
fn loaded_spectral_duration_controls_hits_and_survives_resaving() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("spectral_arrow_duration");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let target = TestPlayerBuilder::new(Arc::clone(world), "Target", 1).build();
    let arrow = SpectralArrowEntity::new(
        &vanilla_entities::SPECTRAL_ARROW,
        2,
        DVec3::ZERO,
        Arc::downgrade(world),
    );
    let mut saved = NbtCompound::new();
    saved.insert("Duration", 37_i32);
    let mut bytes = Vec::new();
    saved.write(&mut bytes);
    let borrowed = read_compound(&mut Cursor::new(&bytes)).expect("spectral arrow NBT");
    arrow.load_additional((&borrowed).into());
    arrow.do_post_hurt_effects(target.as_ref());
    let glowing = target
        .mob_effect(vanilla_mob_effects::GLOWING)
        .expect("spectral arrows apply Glowing");
    assert_eq!((glowing.duration(), glowing.amplifier()), (37, 0));
    assert!(arrow.pickup_item().is(&vanilla_items::SPECTRAL_ARROW));
    let mut roundtrip = NbtCompound::new();
    arrow.save_additional(&mut roundtrip);
    assert_eq!(roundtrip.int("Duration"), Some(37));
}

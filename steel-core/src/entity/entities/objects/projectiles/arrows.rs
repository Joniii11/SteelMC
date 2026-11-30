//! Regular, tipped and spectral arrows share flight and pickup behavior.

use std::sync::Weak;
use std::sync::atomic::{AtomicI32, Ordering};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_registry::data_components::{PotionContents, vanilla_components};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::vanilla_entity_data::{
    AbstractArrowEntityData, ArrowEntityData, SpectralArrowEntityData,
};
use steel_registry::{vanilla_items, vanilla_mob_effects};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::potion_contents::to_runtime_instance;
use crate::entity::projectile::arrow::impl_arrow_entity;
use crate::entity::{
    AbstractArrow, AbstractArrowBase, Entity, EntityBase, EntityBaseLoad, LivingEntity,
    MobEffectInstance, Projectile, ProjectileBase,
};
use crate::world::World;

const EXPOSED_POTION_DECAY_TICKS: i32 = 600;
const NO_EFFECT_COLOR: i32 = -1;
const DEFAULT_GLOWING_TICKS: i32 = 200;

/// The same entity carries a regular or tipped arrow, according to its pickup stack.
#[entity_behavior(class = "Arrow")]
pub struct ArrowEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<ArrowEntityData>,
    projectile_base: ProjectileBase,
    arrow_base: AbstractArrowBase,
}

// SAFETY: This Steel-owned key uniquely identifies ArrowEntity.
unsafe impl DowncastType for ArrowEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/arrow");
}

impl ArrowEntity {
    /// Creates an ordinary arrow at its launch position.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::from_base(
            entity_type,
            EntityBase::new(id, position, entity_type.dimensions, world),
        )
    }

    /// Constructs an arrow with its restored identity and position.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self::from_base(
            entity_type,
            EntityBase::from_load(load, entity_type.dimensions),
        )
    }

    fn from_base(entity_type: EntityTypeRef, base: EntityBase) -> Self {
        Self {
            base,
            entity_type,
            entity_data: SyncMutex::new(ArrowEntityData::new()),
            projectile_base: ProjectileBase::new(),
            arrow_base: AbstractArrowBase::new(&vanilla_items::ARROW),
        }
    }

    fn potion_contents(stack: &ItemStack) -> Option<&PotionContents> {
        stack
            .get(vanilla_components::POTION_CONTENTS)
            .filter(|contents| **contents != PotionContents::empty())
    }
}

impl_arrow_entity!(ArrowEntity);

impl AbstractArrow for ArrowEntity {
    fn arrow_base(&self) -> &AbstractArrowBase {
        &self.arrow_base
    }

    fn with_arrow_data<T>(&self, f: impl FnOnce(&mut AbstractArrowEntityData) -> T) -> T {
        f(&mut self.entity_data.lock().abstract_arrow)
    }

    fn default_pickup_item(&self) -> ItemRef {
        &vanilla_items::ARROW
    }

    fn pickup_item_changed(&self, item: &ItemStack) {
        let color = Self::potion_contents(item).map_or(NO_EFFECT_COLOR, PotionContents::get_color);
        self.entity_data.lock().id_effect_color.set(color);
    }

    fn after_arrow_tick(&self) {
        if self.in_ground()
            && self.in_ground_ticks() >= EXPOSED_POTION_DECAY_TICKS
            && Self::potion_contents(&self.pickup_item()).is_some()
        {
            self.broadcast_entity_event(EntityStatus::TippedArrow);
            self.set_pickup_item(ItemStack::new(&vanilla_items::ARROW));
        }
    }

    fn do_post_hurt_effects(&self, target: &dyn LivingEntity) {
        let item = self.pickup_item();
        let Some(contents) = Self::potion_contents(&item) else {
            return;
        };
        let scale = item.get_or_default(vanilla_components::POTION_DURATION_SCALE, 1.0);
        let owner = self.get_owner();
        let source: &dyn Entity = owner.as_deref().unwrap_or(self);
        for effect in contents.all_effects() {
            let effect = effect.with_scaled_duration(scale);
            target.add_mob_effect_with_source(
                to_runtime_instance(&effect, effect.duration()),
                Some(source),
            );
        }
    }
}

/// A spectral arrow inflicts Glowing for its saved duration after a hit.
#[entity_behavior(class = "SpectralArrow")]
pub struct SpectralArrowEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<SpectralArrowEntityData>,
    projectile_base: ProjectileBase,
    arrow_base: AbstractArrowBase,
    duration: AtomicI32,
}

// SAFETY: This Steel-owned key uniquely identifies SpectralArrowEntity.
unsafe impl DowncastType for SpectralArrowEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/spectral_arrow");
}

impl SpectralArrowEntity {
    /// Creates a spectral arrow at its launch position.
    #[must_use]
    pub fn new(entity_type: EntityTypeRef, id: i32, position: DVec3, world: Weak<World>) -> Self {
        Self::from_base(
            entity_type,
            EntityBase::new(id, position, entity_type.dimensions, world),
        )
    }

    /// Constructs a spectral arrow with its restored identity and position.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Self {
        Self::from_base(
            entity_type,
            EntityBase::from_load(load, entity_type.dimensions),
        )
    }

    fn from_base(entity_type: EntityTypeRef, base: EntityBase) -> Self {
        Self {
            base,
            entity_type,
            entity_data: SyncMutex::new(SpectralArrowEntityData::new()),
            projectile_base: ProjectileBase::new(),
            arrow_base: AbstractArrowBase::new(&vanilla_items::SPECTRAL_ARROW),
            duration: AtomicI32::new(DEFAULT_GLOWING_TICKS),
        }
    }
}

impl_arrow_entity!(SpectralArrowEntity);

impl AbstractArrow for SpectralArrowEntity {
    fn arrow_base(&self) -> &AbstractArrowBase {
        &self.arrow_base
    }

    fn with_arrow_data<T>(&self, f: impl FnOnce(&mut AbstractArrowEntityData) -> T) -> T {
        f(&mut self.entity_data.lock().abstract_arrow)
    }

    fn default_pickup_item(&self) -> ItemRef {
        &vanilla_items::SPECTRAL_ARROW
    }

    fn do_post_hurt_effects(&self, target: &dyn LivingEntity) {
        let duration = self.duration.load(Ordering::Relaxed);
        let owner = self.get_owner();
        let source: &dyn Entity = owner.as_deref().unwrap_or(self);
        target.add_mob_effect_with_source(
            MobEffectInstance::with_duration(vanilla_mob_effects::GLOWING, duration, 0),
            Some(source),
        );
    }

    fn save_variant(&self, nbt: &mut NbtCompound) {
        nbt.insert("Duration", self.duration.load(Ordering::Relaxed));
    }

    fn load_variant(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.duration.store(
            nbt.int_value("Duration").unwrap_or(DEFAULT_GLOWING_TICKS),
            Ordering::Relaxed,
        );
    }
}

#[cfg(test)]
mod tests;

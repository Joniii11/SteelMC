//! Shared flight, collision, pickup and persisted state of arrows.

mod entity_impl;
pub(crate) mod flight;
mod impact;
pub(crate) mod persistence;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use glam::DVec3;
use rustc_hash::FxHashSet;
use simdnbt::{borrow::NbtCompound as BorrowedNbtCompoundView, owned::NbtCompound};
use steel_protocol::packets::game::CTakeItemEntity;
use steel_registry::data_components::vanilla_components::{CAN_BREAK, INTANGIBLE_PROJECTILE};
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::AbstractArrowEntityData;
use steel_registry::{sound_events, vanilla_entities};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockStateId, ChunkPos};

use crate::enchantment_helper;
use crate::entity::{
    Entity, LivingEntity, Projectile, RemovalReason, SharedEntity,
    apply_implicit_item_stack_components,
};
use crate::inventory::container::Container;
use crate::player::Player;
use crate::world::World;

pub(crate) use entity_impl::impl_arrow_entity;

const BASE_DAMAGE: f64 = 2.0;
const CRITICAL_FLAG: i8 = 1;
pub(crate) const NO_PHYSICS_FLAG: i8 = 2;
const SHAKE_TICKS: i32 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i8)]
/// Whether a player may collect an embedded arrow.
pub enum ArrowPickup {
    /// Arrows shot by mobs cannot be collected.
    Disallowed,
    /// Collect the actual projectile item and its components.
    Allowed,
    /// Only players with infinite materials can remove this arrow.
    CreativeOnly,
}

struct ArrowState {
    life: i32,
    last_state: Option<BlockStateId>,
    shake: i32,
    ground_ticks: i32,
    pickup: ArrowPickup,
    item: ItemStack,
    weapon: Option<ItemStack>,
    base_damage: f64,
    sound: SoundEventRef,
    pierced: FxHashSet<i32>,
}

/// Runtime fields shared by normal, tipped and spectral arrows.
pub struct AbstractArrowBase {
    state: SyncMutex<ArrowState>,
}

impl AbstractArrowBase {
    /// Initializes the arrow with its variant's default pickup stack.
    #[must_use]
    pub fn new(item: ItemRef) -> Self {
        Self {
            state: SyncMutex::new(ArrowState {
                life: 0,
                last_state: None,
                shake: 0,
                ground_ticks: 0,
                pickup: ArrowPickup::Disallowed,
                item: ItemStack::new(item),
                weapon: None,
                base_damage: BASE_DAMAGE,
                sound: &sound_events::ENTITY_ARROW_HIT,
                pierced: FxHashSet::default(),
            }),
        }
    }
}

/// Vanilla arrow behavior shared by both native arrow entity types.
pub trait AbstractArrow: Projectile + Sized + 'static {
    /// Accesses the shared runtime data.
    fn arrow_base(&self) -> &AbstractArrowBase;
    /// Edits metadata within the concrete entity's generated data hierarchy.
    fn with_arrow_data<T>(&self, f: impl FnOnce(&mut AbstractArrowEntityData) -> T) -> T;
    /// Default item for a summoned arrow and for recovery of missing stack data.
    fn default_pickup_item(&self) -> ItemRef;
    /// Applies this variant's effect following a successful hit.
    fn do_post_hurt_effects(&self, target: &dyn LivingEntity);
    /// Updates the concrete entity's metadata after the stored item changes.
    fn pickup_item_changed(&self, _item: &ItemStack) {}
    /// Runs variant behavior after the arrow tick.
    fn after_arrow_tick(&self) {}
    /// Writes fields unique to the concrete variant.
    fn save_variant(&self, _nbt: &mut NbtCompound) {}
    /// Restores fields unique to the concrete variant.
    fn load_variant(&self, _nbt: BorrowedNbtCompoundView<'_, '_>) {}

    /// Returns an independent copy of the projectile's pickup stack.
    fn pickup_item(&self) -> ItemStack {
        self.arrow_base().state.lock().item.clone()
    }

    /// Replaces ammunition and updates the variant's client-visible metadata.
    fn set_pickup_item(&self, item: ItemStack) {
        let item = if item.is_empty() {
            ItemStack::new(self.default_pickup_item())
        } else {
            item
        };
        self.pickup_item_changed(&item);
        self.arrow_base().state.lock().item = item;
    }

    /// Configures the ammo, projectile owner and charge-dependent critical flag.
    fn configure_shot(
        &self,
        owner: &SharedEntity,
        ammo: ItemStack,
        weapon: Option<&ItemStack>,
        critical: bool,
    ) {
        self.configure_ammo(ammo, weapon);
        self.set_owner_entity(Some(owner));
        self.set_crit_arrow(critical);
    }

    /// Applies the projectile item and a separate snapshot of the firing weapon.
    fn configure_ammo(&self, ammo: ItemStack, weapon: Option<&ItemStack>) {
        apply_implicit_item_stack_components(self, &ammo);
        if ammo.has(INTANGIBLE_PROJECTILE) {
            self.set_pickup(ArrowPickup::CreativeOnly);
        }
        let weapon = weapon.filter(|weapon| !weapon.is_empty());
        if let Some(weapon) = weapon {
            let count = enchantment_helper::get_piercing_count(weapon, &ammo);
            if count > 0 {
                self.with_arrow_data(|data| data.pierce_level.set(count as i8));
            }
        }
        self.arrow_base().state.lock().weapon = weapon.cloned();
        self.set_pickup_item(ammo);
    }

    /// Applies ammunition and firing-weapon enchantments after world registration.
    fn apply_on_projectile_spawned(
        &self,
        world: &World,
        ammo: &mut ItemStack,
        owner: Option<&SharedEntity>,
    ) {
        enchantment_helper::on_projectile_spawned(world, ammo, self, owner);
        let mut weapon = self.arrow_base().state.lock().weapon.take();
        if let Some(stack) = weapon.as_mut()
            && stack.item != ammo.item
            && !stack.is_empty()
        {
            enchantment_helper::on_projectile_spawned(world, stack, self, owner);
        }
        self.arrow_base().state.lock().weapon = weapon.filter(|stack| !stack.is_empty());
    }

    /// Chooses the pickup policy, including for ownerless projectile creation.
    fn set_pickup(&self, pickup: ArrowPickup) {
        self.arrow_base().state.lock().pickup = pickup;
    }

    /// Number of ticks the arrow has spent lodged at its current position.
    fn in_ground_ticks(&self) -> i32 {
        self.arrow_base().state.lock().ground_ticks
    }

    /// Whether this arrow is embedded.
    fn in_ground(&self) -> bool {
        self.with_arrow_data(|data| *data.in_ground.get())
    }

    /// Changes the synced embedding state and starts the shake animation.
    fn set_in_ground(&self, value: bool) {
        let changed = self.with_arrow_data(|data| {
            let changed = *data.in_ground.get() != value;
            data.in_ground.set(value);
            changed
        });
        if changed && value && !self.is_first_tick() {
            let mut state = self.arrow_base().state.lock();
            if state.shake <= 0 {
                state.shake = SHAKE_TICKS;
            }
        }
    }

    /// Returns the piercing level stored in synced metadata.
    fn pierce_level(&self) -> i8 {
        self.with_arrow_data(|data| *data.pierce_level.get())
    }

    /// Whether the shot was fully drawn.
    fn is_crit_arrow(&self) -> bool {
        self.with_arrow_data(|data| *data.id_flags.get() & CRITICAL_FLAG != 0)
    }

    /// Sets the critical particle and damage flag.
    fn set_crit_arrow(&self, value: bool) {
        self.set_arrow_flag(CRITICAL_FLAG, value);
    }

    /// Sets one flag in the arrow metadata without overwriting the others.
    fn set_arrow_flag(&self, flag: i8, value: bool) {
        self.with_arrow_data(|data| {
            let flags = *data.id_flags.get();
            data.id_flags
                .set(if value { flags | flag } else { flags & !flag });
        });
    }
}

pub(crate) fn set_owner<A: AbstractArrow>(arrow: &A, owner: Option<&SharedEntity>) {
    arrow.set_base_owner_entity(owner);
    if let Some(owner) = owner {
        let mut state = arrow.arrow_base().state.lock();
        if owner.as_player().is_some() && state.pickup == ArrowPickup::Disallowed {
            state.pickup = ArrowPickup::Allowed;
        } else if owner.entity_type() == &vanilla_entities::OMINOUS_ITEM_SPAWNER {
            state.pickup = ArrowPickup::Disallowed;
        }
    }
}

pub(crate) fn touch<A: AbstractArrow>(arrow: &A, player: &Arc<Player>) {
    if arrow.is_removed() || !(arrow.in_ground() || arrow.no_physics()) {
        return;
    }
    let mut state = arrow.arrow_base().state.lock();
    if state.shake > 0 {
        return;
    }
    match state.pickup {
        ArrowPickup::Disallowed => return,
        ArrowPickup::Allowed if !player.inventory.lock().add(&mut state.item.clone()) => return,
        ArrowPickup::CreativeOnly if !player.has_infinite_materials() => return,
        _ => {}
    }
    state.pickup = ArrowPickup::Disallowed;
    drop(state);
    if let Some(world) = arrow.level() {
        world.broadcast_to_nearby(
            ChunkPos::from_entity_pos(arrow.position()),
            CTakeItemEntity::new(arrow.id(), player.id(), 1),
            None,
        );
    }
    arrow.set_removed(RemovalReason::Discarded);
}

fn move_to<A: AbstractArrow>(arrow: &A, position: DVec3) -> bool {
    if let Err(error) = arrow.try_set_position(position) {
        log::debug!("failed to advance arrow {}: {error}", arrow.id());
        arrow.set_removed(RemovalReason::Discarded);
        return false;
    }
    true
}

pub(crate) fn reset_life<A: AbstractArrow>(arrow: &A) {
    arrow.arrow_base().state.lock().life = 0;
}

pub(crate) fn on_entity_hit<A: AbstractArrow>(arrow: Arc<A>, target: &SharedEntity) {
    impact::hit_entity(arrow, target);
}

pub(crate) fn apply_components<A: AbstractArrow>(arrow: &A, item: &ItemStack) {
    if let Some(predicate) = item.get(CAN_BREAK) {
        arrow.projectile_base().state.lock().can_break = Some(predicate.clone());
    }
}

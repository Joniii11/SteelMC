//! Bow drawing, ammunition selection and shooting.

use std::sync::Arc;

use glam::DVec3;
use steel_macros::item_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::data_components::vanilla_components::INTANGIBLE_PROJECTILE;
use steel_registry::item_stack::ItemStack;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{sound_events, vanilla_items};
use steel_utils::types::InteractionHand;

use super::{ArrowItem, ArrowShot};
use crate::behavior::{
    ITEM_BEHAVIORS, InteractionResult, ItemBehavior, ItemUseAnimation, UseItemContext,
};
use crate::enchantment_helper::{
    process_ammo_use, process_projectile_count, process_projectile_spread,
};
use crate::entity::{Entity, LivingEntity, SharedEntity};
use crate::inventory::container::Container;
use crate::inventory::equipment::EquipmentSlot;
use crate::player::{Player, player_inventory::PlayerInventory};
use crate::world::World;

const USE_DURATION: i32 = 72_000;
const MAX_DRAW_DURATION: i32 = 20;
const MIN_DRAW_POWER: f32 = 0.1;
const MAX_SHOT_SPEED: f32 = 3.0;
const SHOT_UNCERTAINTY: f32 = 1.0;
const SPAWN_BELOW_EYE: f32 = 0.1;

/// Draws arrows from the player's inventory and shoots them on release.
#[item_behavior]
pub struct BowItem;

impl BowItem {
    fn power_for_time(ticks: i32) -> f32 {
        let draw = ticks as f32 / MAX_DRAW_DURATION as f32;
        ((draw * draw + 2.0 * draw) / 3.0).min(1.0)
    }

    fn projectile_slot(inventory: &PlayerInventory) -> Option<usize> {
        let hands = [
            PlayerInventory::SLOT_OFFHAND,
            usize::from(inventory.get_selected_slot()),
        ];
        hands
            .into_iter()
            .chain(0..inventory.get_container_size())
            .find(|&slot| {
                let item = inventory.get_item(slot);
                !item.is_empty() && item.item().has_tag(&ItemTag::ARROWS)
            })
    }

    fn draw(weapon: &ItemStack, player: &Player) -> Option<Vec<ItemStack>> {
        let infinite = player.has_infinite_materials();
        let count = process_projectile_count(weapon, player, 1);
        let mut inventory = player.inventory.lock();
        let slot = Self::projectile_slot(&inventory);
        let creative_arrow = ItemStack::new(&vanilla_items::ARROW);
        let source = match slot {
            Some(slot) => inventory.get_item(slot),
            None if infinite => &creative_arrow,
            None => return None,
        };
        if count == 0 {
            return Some(Vec::new());
        }
        let amount = if infinite {
            0
        } else {
            process_ammo_use(weapon, source, 1)
        };
        let free_count = count - i32::from(amount != 0);
        let mut drawn = if free_count > 0 {
            let mut free = source.copy_with_count(1);
            free.set(INTANGIBLE_PROJECTILE, ());
            vec![free; free_count as usize]
        } else {
            Vec::new()
        };
        if amount > 0
            && amount <= source.count()
            && let Some(slot) = slot
        {
            let paid = inventory.remove_item(slot, amount);
            if inventory.get_item(slot).is_empty() {
                inventory.set_item(slot, ItemStack::empty());
            } else {
                inventory.set_changed();
            }
            drawn.insert(0, paid);
        }
        Some(drawn)
    }

    fn shoot(
        world: &Arc<World>,
        player: &Player,
        owner: &SharedEntity,
        weapon: &mut ItemStack,
        arrows: Vec<ItemStack>,
        power: f32,
    ) {
        let spread = process_projectile_spread(weapon, player, 0.0);
        let intervals = arrows.len() - 1;
        let step = if intervals == 0 {
            0.0
        } else {
            2.0 * spread / intervals as f32
        };
        let offset = (intervals % 2) as f32 * step / 2.0;
        let mut direction = 1.0;
        let bow_slot = match player.active_item_use_hand() {
            Some(InteractionHand::OffHand) => EquipmentSlot::OffHand,
            _ => EquipmentSlot::MainHand,
        };
        let pos = player.position();
        let origin = DVec3::new(
            pos.x,
            player.get_eye_y() - f64::from(SPAWN_BELOW_EYE),
            pos.z,
        );
        for (index, mut ammo) in arrows.into_iter().enumerate() {
            let angle = offset + direction * index.div_ceil(2) as f32 * step;
            direction = -direction;
            let arrow_item = ITEM_BEHAVIORS
                .get_behavior(ammo.item())
                .as_arrow_item()
                .unwrap_or(&ArrowItem);
            let (yaw, pitch) = player.rotation();
            let shot = ArrowShot {
                world,
                owner,
                weapon,
                position: origin,
                pitch,
                yaw: yaw + angle,
                speed: power * MAX_SHOT_SPEED,
                uncertainty: SHOT_UNCERTAINTY,
                critical: power >= 1.0,
            };
            arrow_item.shoot_arrow(&shot, &mut ammo);
            let bow_item = weapon.item();
            if weapon.hurt_and_break(1, player.has_infinite_materials()) {
                player.on_equipped_item_broken(bow_item, bow_slot);
            }
            if weapon.is_empty() {
                break;
            }
        }
    }
}

impl ItemBehavior for BowItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let player = context.player;
        if !player.has_infinite_materials()
            && Self::projectile_slot(&player.inventory.lock()).is_none()
        {
            return InteractionResult::Fail;
        }
        player.start_using_item(context.hand);
        InteractionResult::Consume
    }

    fn release_using(
        &self,
        weapon: &mut ItemStack,
        world: &Arc<World>,
        user: &dyn LivingEntity,
        time_left: i32,
    ) -> bool {
        let Some(player) = user.as_player() else {
            return false;
        };
        let power = Self::power_for_time(USE_DURATION - time_left);
        if power < MIN_DRAW_POWER {
            return false;
        }
        let Some(owner) = player.shared() else {
            return false;
        };
        let Some(arrows) = Self::draw(weapon, player) else {
            return false;
        };
        let bow_item = weapon.item();
        if !arrows.is_empty() {
            let owner: SharedEntity = owner;
            Self::shoot(world, player, &owner, weapon, arrows, power);
        }
        let pitch = 1.0 / (rand::random::<f32>() * 0.4 + 1.2) + power * 0.5;
        world.play_sound_at(
            &sound_events::ENTITY_ARROW_SHOOT,
            SoundSource::Players,
            player.position(),
            1.0,
            pitch,
            None,
        );
        player.award_stat(&vanilla_stat_types::ITEM_USED, bow_item);
        true
    }

    fn get_use_duration(&self, _stack: &ItemStack, _user: &dyn LivingEntity) -> i32 {
        USE_DURATION
    }

    fn get_use_animation(&self, _stack: &ItemStack) -> ItemUseAnimation {
        ItemUseAnimation::Bow
    }
}

#[cfg(test)]
mod tests;

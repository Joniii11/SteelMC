use std::sync::Arc;

use glam::DVec3;
use steel_math::vector::normalize;
use steel_protocol::packets::game::{CGameEvent, GameEventType};
use steel_registry::{item_stack::ItemStack, vanilla_damage_types};
use steel_utils::TICKS_PER_SECOND;

use super::{AbstractArrow, ArrowPickup};
use crate::enchantment_helper::{self, EnchantmentDamageContext, EnchantmentPostAttackContext};
use crate::entity::damage::DamageSource;
use crate::entity::{Entity, LivingEntity, ProjectileDeflection, RemovalReason, SharedEntity};

const BURN_SECONDS: i32 = 5;
const REBOUND_POWER: f64 = 0.2;
const MIN_REBOUND_SPEED_SQUARED: f64 = 1.0e-7;
const PUNCH_HORIZONTAL_SCALE: f64 = 0.6;
const PUNCH_LIFT: f64 = 0.1;

pub(super) fn hit_entity<A: AbstractArrow + 'static>(arrow: Arc<A>, target: &SharedEntity) {
    let Some(world) = arrow.level() else { return };
    let direct = Arc::clone(&arrow).into_shared_entity();
    let owner = arrow.get_owner();
    let mut source = DamageSource::direct(&vanilla_damage_types::ARROW, direct);
    if let Some(owner) = &owner {
        source = source.with_causing_entity(Arc::clone(owner));
    }

    let piercing = arrow.pierce_level();
    let (base_damage, weapon, hit_sound) = {
        let mut state = arrow.arrow_base().state.lock();
        if piercing > 0 {
            if state.pierced.len() > piercing as usize {
                drop(state);
                arrow.set_removed(RemovalReason::Discarded);
                return;
            }
            state.pierced.insert(target.id());
        }
        let weapon = state
            .weapon
            .as_ref()
            .map(|item| item.copy_with_count(item.count()));
        (state.base_damage, weapon, state.sound)
    };

    let context = EnchantmentDamageContext::from_damage_source(target.entity_type(), &source);
    let base_damage = weapon.as_ref().map_or(base_damage, |item| {
        f64::from(enchantment_helper::modify_damage(
            item,
            &context,
            base_damage as f32,
        ))
    });
    let speed = arrow.velocity().length() as f32;
    let damage = damage_from_speed(speed, base_damage, arrow.is_crit_arrow());
    if let Some(shooter) = owner.as_ref().and_then(|owner| owner.as_living_entity()) {
        shooter.set_last_hurt_mob(Some(target));
    }

    let saved_fire_ticks = target.remaining_fire_ticks();
    if arrow.is_on_fire() {
        target.ignite_for_ticks(BURN_SECONDS * TICKS_PER_SECOND);
    }
    if !target.hurt(&world, &source, damage as f32) {
        if target.projectile_receives_side_effects_on_hit(false) {
            target.set_remaining_fire_ticks(saved_fire_ticks);
            rebound(arrow.as_ref(), target);
        }
        return;
    }

    if let Some(mob) = target.as_living_entity() {
        if piercing <= 0
            && let Some(data) = mob.living_synced_data()
        {
            data.set_arrow_count(data.arrow_count() + 1);
        }
        if let Some(item) = &weapon {
            let punch = enchantment_helper::modify_knockback(item, &context, 0.0);
            apply_knockback(mob, arrow.velocity(), punch);
        }
        enchantment_helper::do_post_attack_effects_with_item_source(
            &world,
            target.as_ref(),
            weapon.unwrap_or_else(ItemStack::empty),
            &EnchantmentPostAttackContext::new(target, &source),
        );
        arrow.do_post_hurt_effects(mob);
        if target.as_player().is_some()
            && let Some(shooter) = owner.as_ref().and_then(|owner| owner.as_player())
            && shooter.id() != target.id()
            && !arrow.is_silent()
        {
            shooter.send_packet(CGameEvent {
                event: GameEventType::PlayArrowHitSound,
                data: 0.0,
            });
        }
    }

    let pitch = 1.2 / (rand::random::<f32>() * 0.2 + 0.9);
    arrow.play_sound(hit_sound, 1.0, pitch);
    if piercing <= 0 {
        arrow.set_removed(RemovalReason::Discarded);
    }
}

fn damage_from_speed(speed: f32, base_damage: f64, critical: bool) -> i32 {
    let damage = (f64::from(speed) * base_damage)
        .clamp(0.0, f64::from(i32::MAX))
        .ceil() as i32;
    if critical {
        damage.saturating_add(rand::random_range(0..damage / 2 + 2))
    } else {
        damage
    }
}

fn apply_knockback(target: &dyn LivingEntity, velocity: DVec3, punch: f32) {
    if punch <= 0.0 {
        return;
    }
    let horizontal = DVec3::new(velocity.x, 0.0, velocity.z);
    let resistance_factor = (1.0 - target.knockback_resistance()).max(0.0);
    let movement =
        normalize(horizontal) * (f64::from(punch) * PUNCH_HORIZONTAL_SCALE * resistance_factor);
    if movement.length_squared() > 0.0 {
        target.push_impulse(DVec3::new(movement.x, PUNCH_LIFT, movement.z));
    }
}

fn rebound(arrow: &impl AbstractArrow, target: &SharedEntity) {
    let owner = arrow.projectile_base().state.lock().owner.clone();
    arrow.deflect_with_power(
        ProjectileDeflection::Reverse,
        Some(target.as_ref()),
        owner,
        false,
        DVec3::splat(REBOUND_POWER),
    );
    if arrow.velocity().length_squared() >= MIN_REBOUND_SPEED_SQUARED {
        return;
    }
    if arrow.arrow_base().state.lock().pickup == ArrowPickup::Allowed {
        arrow.spawn_at_location(arrow.pickup_item(), f64::from(0.1_f32));
    }
    arrow.set_removed(RemovalReason::Discarded);
}

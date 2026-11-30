use std::f32::consts::PI;
use std::sync::Arc;

use glam::DVec3;
use steel_math::trig;
use steel_registry::{blocks::block_state_ext::BlockStateExt as _, sound_events};
use steel_utils::WorldAabb;

use super::{AbstractArrow, SHAKE_TICKS, move_to};
use crate::behavior::BlockCollisionContext;
use crate::entity::projectile::{compute_margin, lerp_rotation};
use crate::entity::{Entity, EntityHitResult, ProjectileDeflection, ProjectileHit, RemovalReason};
use crate::physics::collision::{CollisionWorld, WorldCollisionProvider};
use crate::portal::PortalProcessor;
use crate::world::{ClipHitResult, World};

pub(crate) const GRAVITY: f64 = 0.05;
const WATER_INERTIA: f32 = 0.6;
const AIR_DRAG: f32 = 0.99;
const DESPAWN_TICKS: i32 = 1200;
const EMBED_MARGIN: f64 = 0.06;
const RELEASE_SPEED_FACTOR: f32 = 0.2;
pub(super) const IMPACT_OFFSET: f32 = 0.05;

pub(crate) fn tick<A: AbstractArrow>(arrow: &Arc<A>) {
    let Some(world) = arrow.level() else { return };
    arrow.set_old_position_to_current();
    arrow.base().set_old_rotation_to_current();
    let physics = !arrow.no_physics();
    let movement = arrow.velocity();
    let pos = arrow.block_position();
    let state = world.get_block_state(pos);
    if physics && !state.is_air() {
        let shape = world.collider_shape(state, pos, BlockCollisionContext::empty());
        if shape
            .iter()
            .any(|bounds| bounds.at_block(pos).contains(arrow.position()))
        {
            arrow.set_velocity(DVec3::ZERO);
            arrow.set_in_ground(true);
        }
    }
    {
        let mut runtime = arrow.arrow_base().state.lock();
        if runtime.shake > 0 {
            runtime.shake -= 1;
        }
    }
    if arrow.is_in_water_or_rain() {
        arrow.clear_fire();
    }

    if physics && arrow.in_ground() {
        if arrow.arrow_base().state.lock().last_state != Some(state) && should_fall(arrow.as_ref())
        {
            start_falling(arrow.as_ref());
        } else {
            let expired = {
                let mut runtime = arrow.arrow_base().state.lock();
                runtime.life += 1;
                runtime.life >= DESPAWN_TICKS
            };
            if expired {
                arrow.set_removed(RemovalReason::Discarded);
            }
        }
        arrow.arrow_base().state.lock().ground_ticks += 1;
        if arrow.is_alive() {
            arrow.apply_effects_from_blocks();
        }
        if let Some(data) = arrow.synced_data() {
            data.set_base_on_fire_flag(arrow.remaining_fire_ticks() > 0);
        }
        return;
    }

    arrow.arrow_base().state.lock().ground_ticks = 0;
    let from = arrow.position();
    if arrow.is_in_water() {
        arrow.set_velocity(arrow.velocity() * f64::from(WATER_INERTIA));
    }
    let facing = if physics { movement } else { -movement };
    let angle = |y, x| (trig::atan2(y, x) * 180.0 / f64::from(PI)) as f32;
    let (yaw, pitch) = arrow.rotation();
    arrow.set_rotation((
        lerp_rotation(yaw, angle(facing.x, facing.z)),
        lerp_rotation(
            pitch,
            angle(
                movement.y,
                (movement.x * movement.x + movement.z * movement.z).sqrt(),
            ),
        ),
    ));
    arrow.check_left_owner();
    if physics {
        let context = WorldCollisionProvider::for_entity(&world, arrow.as_ref())
            .entity_collision_context(from.y, arrow.is_descending(), false);
        let block = world.clip_collider_including_border(from, from + movement, context);
        step_move_and_hit(arrow, &world, block, context);
    } else if move_to(arrow.as_ref(), from + movement) {
        arrow.apply_effects_from_blocks();
    }
    if !arrow.is_in_water() {
        arrow.set_velocity(arrow.velocity() * f64::from(AIR_DRAG));
    }
    if physics && !arrow.in_ground() {
        arrow.apply_gravity();
    }
    arrow.projectile_base_tick();
}

pub(crate) fn should_fall<A: AbstractArrow>(arrow: &A) -> bool {
    if !arrow.in_ground() {
        return false;
    }
    let Some(world) = arrow.level() else {
        return false;
    };
    let box_at_position = WorldAabb::of_size(arrow.position(), 0.0, 0.0, 0.0).inflate(EMBED_MARGIN);
    let collision = WorldCollisionProvider::new(&world);
    !collision.has_block_collision(&box_at_position)
        && !collision.has_entity_collision(&box_at_position)
}

pub(crate) fn start_falling<A: AbstractArrow>(arrow: &A) {
    arrow.set_in_ground(false);
    let axis = || f64::from(rand::random::<f32>() * RELEASE_SPEED_FACTOR);
    arrow.set_velocity(arrow.velocity() * DVec3::new(axis(), axis(), axis()));
    arrow.arrow_base().state.lock().life = 0;
}

pub(crate) fn can_hit<A: AbstractArrow>(arrow: &A, target: &dyn Entity) -> bool {
    if let Some(player) = target.as_player()
        && let Some(owner) = arrow.get_owner()
        && owner
            .as_player()
            .is_some_and(|owner| !owner.can_harm_player(player))
    {
        return false;
    }
    arrow.base_can_hit_entity(target)
        && !arrow
            .arrow_base()
            .state
            .lock()
            .pierced
            .contains(&target.id())
}

pub(super) fn entry_point(bounds: WorldAabb, from: DVec3, to: DVec3) -> Option<DVec3> {
    let (scale, _) =
        World::intersects_aabb_with_t(from, to, bounds.min_corner(), bounds.max_corner())?;
    Some(from + (to - from) * scale)
}

fn find_hits<A: AbstractArrow>(
    arrow: &A,
    world: &World,
    from: DVec3,
    to: DVec3,
    context: BlockCollisionContext,
) -> Vec<EntityHitResult> {
    let search = arrow
        .bounding_box()
        .expand_towards(arrow.velocity())
        .inflate(1.0);
    let margin = compute_margin(arrow.tick_count());
    let mut hits = Vec::new();
    for entity in world.get_entities_in_aabb(&search) {
        if entity.id() == arrow.id() || !arrow.can_hit_entity(entity.as_ref()) {
            continue;
        }
        let bounds = entity.bounding_box();
        let location = entry_point(bounds, from, to).or_else(|| {
            if margin <= 0.0 {
                return None;
            }
            let outside = entry_point(bounds.inflate(margin), from, to)?;
            let block = world.clip_collider_including_border(outside, bounds.center(), context);
            entry_point(bounds, outside, block.location).map(|_| outside)
        });
        if let Some(location) = location {
            hits.push(EntityHitResult { entity, location });
        }
    }
    hits.sort_by(|a, b| {
        from.distance_squared(a.entity.position())
            .total_cmp(&from.distance_squared(b.entity.position()))
    });
    hits
}

fn step_move_and_hit<A: AbstractArrow>(
    arrow: &Arc<A>,
    world: &World,
    block: ClipHitResult,
    context: BlockCollisionContext,
) {
    while arrow.is_alive() {
        let from = arrow.position();
        let hits = find_hits(arrow.as_ref(), world, from, block.location, context);
        let next = hits.first().map_or(block.location, |hit| hit.location);
        if !move_to(arrow.as_ref(), next) {
            break;
        }
        arrow.apply_effects_from_blocks_between(from, next);
        if arrow
            .base()
            .portal_process()
            .is_some_and(PortalProcessor::is_inside_portal_this_tick)
        {
            arrow.handle_portal();
        }
        if !arrow.is_alive() || arrow.is_world_change_pending() {
            break;
        }
        if hits.is_empty() {
            if !block.is_miss() {
                Arc::clone(arrow).hit_target_or_deflect_self(&ProjectileHit::Block {
                    location: block.location,
                    hit: block,
                });
                arrow.mark_velocity_sync();
            }
            break;
        }
        if arrow.no_physics() {
            break;
        }
        let mut deflection = ProjectileDeflection::None;
        for hit in hits {
            deflection = Arc::clone(arrow).hit_target_or_deflect_self(&ProjectileHit::Entity(hit));
            if !arrow.is_alive() || deflection != ProjectileDeflection::None {
                break;
            }
        }
        arrow.mark_velocity_sync();
        if arrow.pierce_level() <= 0 || deflection != ProjectileDeflection::None {
            break;
        }
    }
}

pub(crate) fn hit_block<A: AbstractArrow>(arrow: &A, hit: &ClipHitResult) {
    let Some(world) = arrow.level() else {
        return;
    };
    arrow.arrow_base().state.lock().last_state = Some(world.get_block_state(hit.block_pos));
    arrow.projectile_on_hit_block(hit);
    // In 26.3 the only hit_block enchantment is Channeling, conditioned on a trident.
    let movement = arrow.velocity();
    let sign = |v: f64| if v == 0.0 { v } else { v.signum() };
    let offset =
        DVec3::new(sign(movement.x), sign(movement.y), sign(movement.z)) * f64::from(IMPACT_OFFSET);
    if !move_to(arrow, arrow.position() - offset) {
        return;
    }
    arrow.set_velocity(DVec3::ZERO);
    let sound = arrow.arrow_base().state.lock().sound;
    arrow.play_sound(sound, 1.0, 1.2 / (rand::random::<f32>() * 0.2 + 0.9));
    arrow.set_in_ground(true);
    arrow.set_crit_arrow(false);
    arrow.with_arrow_data(|data| data.pierce_level.set(0));
    let mut state = arrow.arrow_base().state.lock();
    state.shake = SHAKE_TICKS;
    state.sound = &sound_events::ENTITY_ARROW_HIT;
    state.pierced.clear();
}

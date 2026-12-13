//! Custom thrown projectiles use vanilla throwable collision and movement, rendered
//! as an item-carrying snowball. Only the impact and lifetime are extension-defined.
//!
//! Not annotated with `#[entity_behavior]`: extensions create instances directly and
//! they are never serialized, so no factory is registered for a vanilla type.

use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

use glam::DVec3;

use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::SnowballEntityData;
use steel_registry::{vanilla_entities, vanilla_items};
use steel_utils::locks::SyncMutex;

use crate::entity::prelude::*;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{
    self, ProjectileBase, ProjectileProps, ProjectileTable, throwable,
};
use crate::entity::{
    Entity, EntityBase, EntityProps, EntityTable, ProjectileHit, RemovalReason, WeakSelf,
};
use crate::world::World;

/// Receives one synchronous impact on the world's normal tick thread.
pub trait ImpactHandler: Send + Sync {
    /// Runs after native block impact behavior, with no projectile-state lock held.
    fn on_hit(&self, projectile: &ExtensionProjectile, world: &Arc<World>, hit: &ProjectileHit);
}

/// An ephemeral extension projectile; callbacks are never serialized as vanilla entities.
#[derive(Entity)]
#[entity(entity_type = &vanilla_entities::SNOWBALL)]
pub struct ExtensionProjectile {
    base: EntityBase,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<SnowballEntityData>,
    gravity: f64,
    remaining: SyncMutex<u32>,
    impacted: AtomicBool,
    handler: Box<dyn ImpactHandler>,
}

impl ExtensionProjectile {
    /// Builds a custom projectile with validated gravity and a finite lifetime in ticks.
    ///
    /// # Errors
    /// Returns an error if `gravity` is negative or not finite, or `lifetime` is zero.
    pub fn new(
        id: i32,
        position: DVec3,
        world: Weak<World>,
        gravity: f64,
        lifetime: u32,
        handler: Box<dyn ImpactHandler>,
    ) -> Result<Arc<Self>, String> {
        if !gravity.is_finite() || gravity < 0.0 || lifetime == 0 {
            return Err(
                "projectile gravity must be finite and nonnegative, and lifetime positive".into(),
            );
        }
        let entity_type: EntityTypeRef = &vanilla_entities::SNOWBALL;
        let projectile = WeakSelf::build(|this| {
            let mut entity_data = SnowballEntityData::new();
            let thrown_item = ThrownItem::new(&vanilla_items::SNOWBALL, &mut entity_data);
            Self {
                base: EntityBase::new(id, position, entity_type.dimensions, world, this),
                projectile: ProjectileBase::new(),
                thrown_item,
                entity_data: SyncMutex::new(entity_data),
                gravity,
                remaining: SyncMutex::new(lifetime),
                impacted: AtomicBool::new(false),
                handler,
            }
        });
        // Snowball clients predict gravity locally between movement updates.
        projectile.set_no_gravity(gravity == 0.0);
        Ok(projectile)
    }

    fn entity_tick(&self) {
        if self.is_removed() {
            return;
        }
        throwable::tick(self);
        let expired = {
            let mut remaining = self.remaining.lock();
            *remaining = remaining.saturating_sub(1);
            *remaining == 0
        };
        if expired {
            self.set_removed(RemovalReason::Discarded);
        }
    }

    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        if self.impacted.swap(true, Ordering::AcqRel) {
            return;
        }
        projectile::on_hit(self, hit);
        self.set_removed(RemovalReason::Discarded);
        if let Some(world) = self.level() {
            self.handler.on_hit(self, &world, hit);
        }
    }
}

impl EntityTable for ExtensionProjectile {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        is_persistent: |_| false,
        // The callback has no serialized representation in a recreated destination entity.
        can_use_portal: |_, _| false,
        default_gravity: |this| this.gravity,
        sound_source: |_| SoundSource::Neutral,
        ..throwable::entity_props()
    };
}

impl ProjectileTable for ExtensionProjectile {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        ..throwable::projectile_props()
    };
}

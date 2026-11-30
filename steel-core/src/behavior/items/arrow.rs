//! Arrow ammunition determines which projectile a bow creates.

use std::sync::Arc;

use glam::DVec3;
use steel_macros::item_behavior;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entities;

use crate::behavior::ItemBehavior;
use crate::entity::entities::{ArrowEntity, SpectralArrowEntity};
use crate::entity::{AbstractArrow, SharedEntity, next_entity_id};
use crate::world::World;

/// Launch information shared by regular, tipped and spectral bow shots.
pub struct ArrowShot<'a> {
    /// World receiving the projectile.
    pub world: &'a Arc<World>,
    /// Shooter whose velocity is added to the arrow.
    pub owner: &'a SharedEntity,
    /// Bow whose enchantments apply to the projectile.
    pub weapon: &'a ItemStack,
    /// Launch point below the shooter's eyes.
    pub position: DVec3,
    /// Shooter pitch, in degrees.
    pub pitch: f32,
    /// Firing yaw including the spread offset, in degrees.
    pub yaw: f32,
    /// Initial speed in blocks per tick.
    pub speed: f32,
    /// Inaccuracy passed to the projectile's launch calculation.
    pub uncertainty: f32,
    /// Whether the bow was fully drawn.
    pub critical: bool,
}

impl ArrowShot<'_> {
    /// Configures the concrete arrow, launches it and applies spawn enchantments.
    pub fn launch(&self, arrow: impl AbstractArrow, ammo: &mut ItemStack) {
        arrow.configure_shot(
            self.owner,
            ammo.copy_with_count(1),
            Some(self.weapon),
            self.critical,
        );
        arrow.shoot_from_rotation(
            self.owner.as_ref(),
            self.pitch,
            self.yaw,
            0.0,
            self.speed,
            self.uncertainty,
        );
        let arrow = Arc::new(arrow);
        let entity = Arc::clone(&arrow);
        match self.world.try_add_entity(entity) {
            Ok(()) => arrow.apply_on_projectile_spawned(self.world, ammo, Some(self.owner)),
            Err(err) => log::debug!("World rejected a fired arrow: {err}"),
        }
    }
}

/// Arrow item dispatch. Regular and tipped arrows use the same entity.
pub trait ArrowItemBehavior: Send + Sync {
    /// Creates and fires the projectile associated with this ammunition.
    fn shoot_arrow(&self, shot: &ArrowShot<'_>, ammo: &mut ItemStack) {
        shot.launch(
            ArrowEntity::new(
                &vanilla_entities::ARROW,
                next_entity_id(),
                shot.position,
                Arc::downgrade(shot.world),
            ),
            ammo,
        );
    }
}

/// Ordinary arrow ammunition.
#[item_behavior]
pub struct ArrowItem;

impl ArrowItemBehavior for ArrowItem {}

impl ItemBehavior for ArrowItem {
    fn as_arrow_item(&self) -> Option<&dyn ArrowItemBehavior> {
        Some(self)
    }
}

/// Ammunition that shoots a spectral arrow.
#[item_behavior]
pub struct SpectralArrowItem;

impl ArrowItemBehavior for SpectralArrowItem {
    fn shoot_arrow(&self, shot: &ArrowShot<'_>, ammo: &mut ItemStack) {
        shot.launch(
            SpectralArrowEntity::new(
                &vanilla_entities::SPECTRAL_ARROW,
                next_entity_id(),
                shot.position,
                Arc::downgrade(shot.world),
            ),
            ammo,
        );
    }
}

impl ItemBehavior for SpectralArrowItem {
    fn as_arrow_item(&self) -> Option<&dyn ArrowItemBehavior> {
        Some(self)
    }
}

/// Dispatches concrete arrows into the shared class while preserving their
/// distinct generated entity-data types and construction/persistence factories.
macro_rules! impl_arrow_entity {
    ($arrow:ident) => {
        const _: () = {
            use glam::DVec3;
            use simdnbt::{borrow::NbtCompound as BorrowedNbtCompoundView, owned::NbtCompound};
            use std::sync::Arc;
            use steel_registry::{
                REGISTRY, TaggedRegistryExt as _, entity_type::EntityTypeRef,
                vanilla_entity_type_tags::EntityTypeTag,
            };
            use $crate::entity::projectile::arrow;
            use $crate::entity::{
                AbstractArrow, Entity, EntityBase, EntityMovementEmission, EntitySyncedData,
                Projectile, ProjectileBase, SharedEntity,
            };
            use $crate::physics::{MoveResult, MoverType};
            use $crate::player::Player;
            use $crate::world::ClipHitResult;

            impl Entity for $arrow {
                fn base(&self) -> &EntityBase {
                    &self.base
                }
                fn entity_type(&self) -> EntityTypeRef {
                    self.entity_type
                }
                fn tick(self: Arc<Self>) {
                    arrow::flight::tick(&self);
                    self.after_arrow_tick();
                }
                fn may_interact(
                    &self,
                    world: &$crate::world::World,
                    pos: steel_utils::BlockPos,
                ) -> bool {
                    self.projectile_may_interact(world, pos)
                }
                fn movement_emission(&self) -> EntityMovementEmission {
                    EntityMovementEmission::None
                }
                fn get_default_gravity(&self) -> f64 {
                    arrow::flight::GRAVITY
                }
                fn spawn_data(&self) -> i32 {
                    self.get_owner().map_or(0, |owner| owner.id())
                }
                fn restore_owner_reference(&self, owner: &SharedEntity) {
                    self.cache_owner_entity(owner);
                }
                fn projectile_owner_uuid(&self) -> Option<uuid::Uuid> {
                    self.owner_uuid()
                }
                fn projectile_owner(&self) -> Option<SharedEntity> {
                    self.get_owner()
                }
                fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
                    Some(&self.entity_data)
                }
                fn is_pushed_by_fluid(&self) -> bool {
                    !self.in_ground()
                }
                fn attackable(&self) -> bool {
                    REGISTRY
                        .entity_types
                        .is_in_tag(self.entity_type(), &EntityTypeTag::REDIRECTABLE_PROJECTILE)
                }
                fn is_pickable(&self) -> bool {
                    self.attackable() && !self.in_ground()
                }
                fn set_no_physics(&self, enabled: bool) {
                    self.base.set_no_physics(enabled);
                    self.set_arrow_flag(arrow::NO_PHYSICS_FLAG, enabled);
                }
                fn player_touch(self: Arc<Self>, player: &Arc<Player>) {
                    arrow::touch(self.as_ref(), player);
                }
                fn move_entity(
                    self: Arc<Self>,
                    mover: MoverType,
                    delta: DVec3,
                ) -> Option<MoveResult> {
                    let result = Arc::clone(&self).default_move_entity(mover, delta);
                    if mover != MoverType::SelfMovement && arrow::flight::should_fall(self.as_ref())
                    {
                        arrow::flight::start_falling(self.as_ref());
                    }
                    result
                }
                fn apply_implicit_item_components(
                    &self,
                    item: &steel_registry::item_stack::ItemStack,
                ) {
                    arrow::apply_components(self, item);
                }
                fn save_additional(&self, nbt: &mut NbtCompound) {
                    self.save_projectile(nbt);
                    arrow::persistence::save(self, nbt);
                    self.save_variant(nbt);
                }
                fn load_additional(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
                    self.load_projectile(nbt);
                    arrow::persistence::load(self, nbt);
                    self.load_variant(nbt);
                }
            }

            impl Projectile for $arrow {
                fn projectile_base(&self) -> &ProjectileBase {
                    &self.projectile_base
                }
                fn shoot(&self, direction: DVec3, power: f32, uncertainty: f32) {
                    self.base_shoot(direction, power, uncertainty);
                    arrow::reset_life(self);
                }
                fn should_bounce_on_world_border(&self) -> bool {
                    true
                }
                fn set_owner_entity(&self, owner: Option<&SharedEntity>) {
                    arrow::set_owner(self, owner);
                }
                fn can_hit_entity(&self, target: &dyn Entity) -> bool {
                    arrow::flight::can_hit(self, target)
                }
                fn on_hit_block(self: Arc<Self>, hit: &ClipHitResult) {
                    arrow::flight::hit_block(self.as_ref(), hit);
                }
                fn on_hit_entity(self: Arc<Self>, target: &SharedEntity, _: DVec3) {
                    arrow::on_entity_hit(self, target);
                }
            }
        };
    };
}

pub(crate) use impl_arrow_entity;

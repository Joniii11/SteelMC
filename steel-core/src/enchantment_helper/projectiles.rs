use steel_registry::enchantment_effect::{
    EnchantmentEffectComponent, EnchantmentEffectRequirements,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::{REGISTRY, RegistryExt};
use steel_utils::random::xoroshiro::Xoroshiro;

use super::entity_requirements_match;
use crate::entity::Entity;

fn apply_projectile_effects(
    weapon: &ItemStack,
    component: EnchantmentEffectComponent,
    input: f32,
    matches: impl Fn(Option<&'static EnchantmentEffectRequirements>, i32) -> bool,
) -> f32 {
    let Some(enchantments) = weapon.get_enchantments() else {
        return input;
    };
    let mut value = input;
    let mut random = None;
    for (key, &level) in enchantments.iter() {
        let Some(enchantment) = REGISTRY.enchantments.by_key(key) else {
            continue;
        };
        let level = level as i32;
        for effect in enchantment.effects.value_effects(component) {
            if level > 0 && matches(effect.requirements, level) {
                value = effect
                    .effect
                    .process_without_random(level, value)
                    .unwrap_or_else(|| {
                        let random = random
                            .get_or_insert_with(|| Xoroshiro::from_seed_unmixed(rand::random()));
                        effect.effect.process_with_random(level, random, value)
                    });
            }
        }
    }
    value
}

fn apply_ammo_effects(
    weapon: &ItemStack,
    projectile: &ItemStack,
    component: EnchantmentEffectComponent,
    input: i32,
) -> i32 {
    apply_projectile_effects(weapon, component, input as f32, |requirement, _| {
        requirement.is_none_or(|rule| rule.matches_item_context(projectile.item()) == Some(true))
    }) as i32
}

pub(crate) fn process_ammo_use(weapon: &ItemStack, ammo: &ItemStack, amount: i32) -> i32 {
    apply_ammo_effects(weapon, ammo, EnchantmentEffectComponent::AmmoUse, amount)
}

pub(crate) fn get_piercing_count(weapon: &ItemStack, ammo: &ItemStack) -> i32 {
    apply_ammo_effects(
        weapon,
        ammo,
        EnchantmentEffectComponent::ProjectilePiercing,
        0,
    )
    .max(0)
}

pub(crate) fn process_projectile_count(
    weapon: &ItemStack,
    shooter: &dyn Entity,
    count: i32,
) -> i32 {
    let count = apply_projectile_effects(
        weapon,
        EnchantmentEffectComponent::ProjectileCount,
        count as f32,
        |requirement, level| entity_requirements_match(requirement, shooter, level),
    );
    (count as i32).max(0)
}

pub(crate) fn process_projectile_spread(
    weapon: &ItemStack,
    shooter: &dyn Entity,
    angle: f32,
) -> f32 {
    apply_projectile_effects(
        weapon,
        EnchantmentEffectComponent::ProjectileSpread,
        angle,
        |requirement, level| entity_requirements_match(requirement, shooter, level),
    )
    .max(0.0)
}

use simdnbt::{borrow::NbtCompound as BorrowedNbtCompoundView, owned::NbtCompound};
use steel_registry::{REGISTRY, RegistryExt as _, item_stack::ItemStack, sound_events};
use steel_utils::{Identifier, nbt::NbtValueInput as _};

use super::{AbstractArrow, ArrowPickup, BASE_DAMAGE};
use crate::block_entity::block_state_nbt;

pub(crate) fn save<A: AbstractArrow>(arrow: &A, nbt: &mut NbtCompound) {
    nbt.insert("inGround", i8::from(arrow.in_ground()));
    nbt.insert("crit", i8::from(arrow.is_crit_arrow()));
    nbt.insert("PierceLevel", arrow.pierce_level());
    let state = arrow.arrow_base().state.lock();
    nbt.insert("life", state.life as i16);
    nbt.insert("shake", state.shake as i8);
    nbt.insert("pickup", state.pickup as i8);
    nbt.insert("damage", state.base_damage);
    nbt.insert("SoundEvent", state.sound.key.to_string());
    nbt.insert("item", state.item.to_nbt_tag_ref());
    if let Some(block) = state.last_state {
        nbt.insert("inBlockState", block_state_nbt::save(block));
    }
    if let Some(weapon) = &state.weapon {
        nbt.insert("weapon", weapon.to_nbt_tag_ref());
    }
}

pub(crate) fn load<A: AbstractArrow>(arrow: &A, nbt: BorrowedNbtCompoundView<'_, '_>) {
    arrow.set_in_ground(nbt.byte_value("inGround").is_some_and(|v| v != 0));
    arrow.set_crit_arrow(nbt.byte_value("crit").is_some_and(|v| v != 0));
    arrow.with_arrow_data(|data| {
        data.pierce_level
            .set(nbt.byte_value("PierceLevel").unwrap_or(0));
    });
    let item = |key| {
        nbt.compound(key)
            .and_then(|tag| ItemStack::from_borrowed_compound(&tag))
    };
    arrow.set_pickup_item(
        item("item").unwrap_or_else(|| ItemStack::new(arrow.default_pickup_item())),
    );
    let mut state = arrow.arrow_base().state.lock();
    state.life = i32::from(nbt.short_value("life").unwrap_or(0));
    state.last_state = nbt.compound("inBlockState").and_then(block_state_nbt::load);
    state.shake = i32::from(nbt.byte_value("shake").unwrap_or(0) as u8);
    state.base_damage = nbt.double_value("damage").unwrap_or(BASE_DAMAGE);
    state.pickup = match nbt.byte_value("pickup") {
        Some(1) => ArrowPickup::Allowed,
        Some(2) => ArrowPickup::CreativeOnly,
        _ => ArrowPickup::Disallowed,
    };
    state.sound = nbt
        .string("SoundEvent")
        .and_then(|sound| sound.to_string().parse::<Identifier>().ok())
        .and_then(|id| REGISTRY.sound_events.by_key(&id))
        .unwrap_or(&sound_events::ENTITY_ARROW_HIT);
    state.weapon = item("weapon");
}

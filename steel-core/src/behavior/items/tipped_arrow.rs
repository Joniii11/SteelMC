use std::borrow::Cow;

use steel_macros::item_behavior;
use steel_registry::data_components::PotionContents;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::vanilla_potions;
use text_components::TextComponent;

use crate::behavior::ItemBehavior;

use super::arrow::ArrowItemBehavior;
use super::dynamic_name::potion_name;

/// Potion-bearing arrow with a contents-dependent name and a poison default.
#[item_behavior]
pub struct TippedArrowItem;

impl ArrowItemBehavior for TippedArrowItem {}

impl ItemBehavior for TippedArrowItem {
    fn as_arrow_item(&self) -> Option<&dyn ArrowItemBehavior> {
        Some(self)
    }

    fn get_name<'a>(&self, stack: &'a ItemStack) -> Cow<'a, TextComponent> {
        potion_name(stack)
    }

    fn get_default_instance(&self, item: ItemRef) -> ItemStack {
        PotionContents::create_item_stack(item, &vanilla_potions::POISON)
    }
}

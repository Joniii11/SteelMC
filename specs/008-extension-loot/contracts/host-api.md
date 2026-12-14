# Contract: host bindings (`steel-extension-api`)

New module `steel-extension-api/src/loot.rs` (types, `ContentRegistry` and `World<'_>` methods in the
existing `host_api` blocks), adapter in `host/loot.rs`. Existing bindings keep their layout and behavior
(FR-010).

Status: **approved 2026-12-14**, not yet published. A published contract changes only with the user's approval. New kinds are added as new
enum variants at the end (phase 2, O1); existing variants never change.

## Types

All `#[stabby::stabby]`, `#[derive(Debug, Clone, PartialEq)]`. Keys are `ApiString` identifiers
(`namespace:path`). Recursive values use `stabby::boxed::Box`.

```rust
pub struct LootTableSpec {
    pub key: ApiString,                       // own namespace only (D11)
    pub param_set: ApiString,                 // e.g. "minecraft:chest"
    pub random_sequence: ApiOption<ApiString>,// None: seed 0 uses the world's live random (D9)
    pub pools: ApiVec<LootPoolSpec>,
    pub modifiers: ApiVec<LootModifierSpec>,  // table-level, applied to every pool's output
}

pub struct LootPoolSpec {
    pub rolls: NumberSpec,
    pub bonus_rolls: NumberSpec,              // Constant(0.0) for none
    pub entries: ApiVec<LootEntrySpec>,
    pub conditions: ApiVec<LootConditionSpec>,// all must pass
    pub modifiers: ApiVec<LootModifierSpec>,
}

pub struct LootEntrySpec {
    pub kind: LootEntryKind,
    pub weight: i32,                          // vanilla default 1
    pub quality: i32,                         // vanilla default 0
    pub conditions: ApiVec<LootConditionSpec>,
    pub modifiers: ApiVec<LootModifierSpec>,
}

pub enum LootEntryKind {
    Item(ItemSpec),                           // count is 1; use SetCount
    Empty,
    Table(ApiString),                         // any registered key, vanilla or extension
}

pub enum NumberSpec {
    Constant(f32),
    Uniform { min: f32, max: f32 },
}

pub enum LootModifierSpec {
    SetCount { count: NumberSpec, add: bool },
    SetDamage { damage: NumberSpec, add: bool },
    EnchantRandomly { options: ApiOption<KeySet>, only_compatible: bool /* default true */,
                      include_additional_cost_component: bool },
    EnchantWithLevels { levels: NumberSpec, options: ApiOption<KeySet>,
                        include_additional_cost_component: bool },
    SetEnchantments { enchantments: ApiVec<EnchantmentAmount>, add: bool },   // add default false
    SetPotion { potion: ApiString },
    SetStewEffect { effects: ApiVec<StewEffect> },
    SetInstrument { options: KeySet },
    SetName { name: ApiOption<ApiString> /* JSON text */, target: NameTarget /* default CustomName */ },
    SetOminousBottleAmplifier { amplifier: NumberSpec },
    ExplorationMap { destination: ApiString /* structure tag */,
                     decoration: ApiString /* default minecraft:mansion */, zoom: u8 /* default 2 */,
                     search_radius: i32 /* default 50 */, skip_existing_chunks: bool /* default true */ },
    Filtered { item_filter: ItemFilter, on_pass: ApiOption<Box<LootModifierSpec>>,
               on_fail: ApiOption<Box<LootModifierSpec>> },
    Discard,
}

pub struct EnchantmentAmount { pub enchantment: ApiString, pub levels: NumberSpec }
pub struct StewEffect { pub effect: ApiString, pub duration: NumberSpec }
pub enum NameTarget { CustomName, ItemName }
pub enum ItemFilter { HasMapId }              // phase 1: the only filter chest tables use (R4)
pub enum KeySet { Tag(ApiString), Keys(ApiVec<ApiString>) }   // vanilla HolderSet: a tag or a list

pub enum LootConditionSpec {
    RandomChance { chance: NumberSpec },
    Inverted(Box<LootConditionSpec>),
    LocationCheck { biomes: KeySet, offset_x: i32, offset_y: i32, offset_z: i32 /* default 0 */ },
}

pub struct ContainerLoot { pub table: ApiString, pub seed: i64 }
```

Field names and defaults were checked against the 26.3 codecs (`storage/loot/functions/*.java`,
`storage/loot/predicates/*.java`). Deliberately narrower than vanilla in phase 1: `SetName` has no `entity`
source (chests have no entity context), `ItemFilter` and `LocationCheck` carry only what chest tables use
(R4). The `minecraft:mansion` decoration default is vanilla's `MapDecorationTypes.WOODLAND_MANSION`; its
key is confirmed from the registry when implementing.

## Methods on `ContentRegistry<'_>` (pre-init only)

| Method | Result | Behavior |
| --- | --- | --- |
| `register_loot_table(spec: LootTableSpec)` | `ApiResult<()>` | Queues a new table. Validated with all other registrations before freeze (D8); errors fail startup naming extension, table and path. Fails at once on a duplicate key or a foreign namespace. |
| `add_loot_pools(table: Str<'_>, pools: ApiVec<LootPoolSpec>)` | `ApiResult<()>` | Appends pools to any table, vanilla or extension (D7). The key is checked at freeze, so it may name a table another extension registers later in the same phase. |

## Methods on `World<'_>`

| Method | Result | Behavior |
| --- | --- | --- |
| `container_loot(pos: BlockPos)` | `ApiResult<ApiOption<ContainerLoot>>` | Pending loot of the randomizable container at `pos`; `None` when it has none. Errors: chunk not loaded, no block entity, not a randomizable container. |
| `set_container_loot(pos: BlockPos, loot: ApiOption<ContainerLoot>)` | `ApiResult<()>` | Sets or clears the pending loot and marks the block entity changed. Errors as above, plus unknown table. On error nothing changes. |

## Example (hunger games)

```rust
hooks.on_content(|registry| {
    registry.register_loot_table(LootTableSpec {
        key: "hungergames:random".into(),
        param_set: "minecraft:chest".into(),
        random_sequence: ApiOption::None(),
        pools: vec![LootPoolSpec {
            rolls: NumberSpec::Constant(1.0),
            bonus_rolls: NumberSpec::Constant(0.0),
            entries: vec![
                LootEntrySpec::table("hungergames:normal", 60),
                LootEntrySpec::table("hungergames:rare", 10),
            ].into(),
            conditions: ApiVec::new(),
            modifiers: ApiVec::new(),
        }].into(),
        modifiers: ApiVec::new(),
    }).into_result()
})?;
```

Small constructors such as `LootEntrySpec::table(key, weight)` and `LootEntrySpec::item(spec, weight)` live
in the guest-side module; they only fill defaults.

//! An item with a value of every data component, for the tests that go
//! through each kind of [`DataComponentUnion`]: reading, writing, cloning,
//! comparing and dropping, for the components that the union keeps inline and
//! for the ones that it boxes.
//!
//! [`DataComponentUnion`]: azalea_inventory::components::DataComponentUnion

use azalea_auth::game_profile::{GameProfileProperties, ProfilePropertyValue};
use azalea_core::{
    attribute_modifier_operation::AttributeModifierOperation,
    filterable::Filterable,
    position::{BlockPos, GlobalPos},
    sound::CustomSound,
};
use azalea_inventory::{ItemStack, components::*, item::consume_effect::ConsumeEffect};
use azalea_registry::{
    DataRegistry, Holder, Registry,
    builtin::{
        Attribute, BlockKind, DataComponentKind, EntityKind, ItemKind, MobEffect, Potion,
        SoundEvent,
    },
    data::{Enchantment, TrimPattern},
};
use indexmap::IndexMap;
use simdnbt::owned::{BaseNbt, Nbt, NbtCompound, NbtTag};
use uuid::Uuid;

fn compound(key: &str) -> NbtCompound {
    NbtCompound::from_values(vec![
        (key.into(), NbtTag::Int(7)),
        ("a string".into(), NbtTag::String("of some length".into())),
    ])
}

fn effect() -> MobEffectInstance {
    MobEffectInstance {
        id: MobEffect::Speed,
        details: MobEffectDetails {
            amplifier: 2,
            duration: 600,
            hidden_effect: Some(Box::new(MobEffectDetails::new())),
            ..MobEffectDetails::new()
        },
    }
}

fn predicate() -> AdventureModePredicate {
    AdventureModePredicate {
        predicates: vec![BlockPredicate {
            blocks: Some(vec![BlockKind::Stone, BlockKind::Dirt].into()),
            properties: Some(vec![BlockStatePropertyMatcher {
                name: "facing".to_owned(),
                value_matcher: BlockStateValueMatcher::Range {
                    min: None,
                    max: Some("north".to_owned()),
                },
            }]),
            nbt: Some(compound("predicate")),
        }],
        show_in_tooltip: false,
    }
}

fn custom_sound() -> Holder<SoundEvent, CustomSound> {
    Holder::Direct(CustomSound {
        sound_id: "example:a_sound_with_a_long_name".into(),
        range: Some(16.),
    })
}

fn consume_effects() -> Vec<ConsumeEffect> {
    vec![
        ConsumeEffect::ApplyEffects {
            effects: vec![effect()],
            probability: 0.5,
        },
        ConsumeEffect::RemoveEffects {
            effects: vec![MobEffect::Speed].into(),
        },
        ConsumeEffect::ClearAllEffects,
        ConsumeEffect::TeleportRandomly { diameter: 8. },
        ConsumeEffect::PlaySound {
            sound: custom_sound(),
        },
    ]
}

fn enchantments() -> IndexMap<Enchantment, i32> {
    IndexMap::from([
        (Enchantment::new_raw(9), 2),
        (Enchantment::new_raw(3), 5),
        (Enchantment::new_raw(20), 1),
    ])
}

/// A stack with a few components, as the items inside other items.
pub fn nested_item() -> ItemStack {
    ItemStack::new(ItemKind::Arrow, 3)
        .with_component(CustomName {
            name: "an arrow with a name".into(),
        })
        .with_component(Damage { amount: 1 })
}

/// A stack whose patch sets every data component, in the order of their
/// kinds. See [`component_kind_count`].
pub fn every_component() -> ItemStack {
    ItemStack::new(ItemKind::DiamondSword, 1)
        .with_component(CustomData {
            nbt: Nbt::Some(BaseNbt::new("", compound("custom"))),
        })
        .with_component(MaxStackSize { count: 16 })
        .with_component(MaxDamage { amount: 2000 })
        .with_component(Damage { amount: 12 })
        .with_component(Unbreakable {
            show_in_tooltip: false,
        })
        .with_component(CustomName {
            name: "a custom name of some length".into(),
        })
        .with_component(ItemName {
            name: "an item name of some length".into(),
        })
        .with_component(ItemModel {
            resource_location: "example:an_item_model_of_some_length".into(),
        })
        .with_component(Lore {
            lines: vec!["the first line".into(), "the second line".into()],
        })
        .with_component(Rarity::Epic)
        .with_component(Enchantments {
            levels: enchantments(),
            show_in_tooltip: false,
        })
        .with_component(CanPlaceOn {
            predicate: predicate(),
        })
        .with_component(CanBreak {
            predicate: predicate(),
        })
        .with_component(AttributeModifiers {
            modifiers: vec![AttributeModifiersEntry {
                kind: Attribute::Scale,
                modifier: AttributeModifier {
                    id: "example:a_modifier_of_some_length".into(),
                    amount: 4.,
                    operation: AttributeModifierOperation::AddMultipliedBase,
                },
                slot: EquipmentSlotGroup::Hand,
            }],
            show_in_tooltip: false,
        })
        .with_component(CustomModelData {
            floats: vec![1.5, 2.5],
            flags: vec![true, false],
            strings: vec!["a string of some length".to_owned()],
            colors: vec![0x123456],
        })
        .with_component(HideAdditionalTooltip)
        .with_component(HideTooltip)
        .with_component(RepairCost { cost: 3 })
        .with_component(CreativeSlotLock)
        .with_component(EnchantmentGlintOverride { show_glint: true })
        .with_component(IntangibleProjectile)
        .with_component(Food {
            nutrition: 4,
            saturation: 2.5,
            can_always_eat: true,
        })
        .with_component(Consumable {
            consume_seconds: 3.,
            animation: ItemUseAnimation::Drink,
            sound: custom_sound(),
            has_consume_particles: false,
            on_consume_effects: consume_effects(),
        })
        .with_component(UseRemainder {
            convert_into: nested_item(),
        })
        .with_component(UseCooldown {
            seconds: 1.5,
            cooldown_group: Some("example:a_cooldown_group_of_some_length".into()),
        })
        .with_component(DamageResistant {
            types: "example:a_damage_type_tag_of_some_length".into(),
        })
        .with_component(Tool {
            rules: vec![ToolRule {
                blocks: vec![BlockKind::Stone].into(),
                speed: Some(6.),
                correct_for_drops: Some(true),
            }],
            default_mining_speed: 2.,
            damage_per_block: 2,
        })
        .with_component(Enchantable { value: 10 })
        .with_component(Equippable {
            slot: EquipmentSlot::Head,
            equip_sound: custom_sound(),
            asset_id: Some("example:an_asset_of_some_length".into()),
            camera_overlay: Some("example:an_overlay_of_some_length".into()),
            allowed_entities: Some(vec![EntityKind::Player, EntityKind::Zombie].into()),
            dispensable: false,
            swappable: true,
            damage_on_hurt: false,
        })
        .with_component(Repairable {
            items: vec![ItemKind::Diamond, ItemKind::Stick].into(),
        })
        .with_component(Glider)
        .with_component(TooltipStyle {
            resource_location: "example:a_tooltip_style_of_some_length".into(),
        })
        .with_component(DeathProtection {
            death_effects: consume_effects(),
        })
        .with_component(StoredEnchantments {
            enchantments: enchantments(),
            show_in_tooltip: true,
        })
        .with_component(DyedColor {
            rgb: 0x123456,
            show_in_tooltip: false,
        })
        .with_component(MapColor { color: 0x654321 })
        .with_component(MapId { id: 300 })
        .with_component(MapDecorations {
            decorations: compound("decorations"),
        })
        .with_component(MapPostProcessing::Scale)
        .with_component(ChargedProjectiles {
            items: vec![nested_item()],
        })
        .with_component(BundleContents {
            items: vec![nested_item(), ItemStack::new(ItemKind::Stone, 7)],
        })
        .with_component(PotionContents {
            potion: Some(Potion::Swiftness),
            custom_color: Some(0xabcdef),
            custom_effects: vec![effect()],
            custom_name: Some("a potion name of some length".to_owned()),
        })
        .with_component(SuspiciousStewEffects {
            effects: vec![SuspiciousStewEffect {
                effect: MobEffect::Speed,
                duration: 160,
            }],
        })
        .with_component(WritableBookContent {
            pages: vec![Filterable {
                raw: "a page of a book that's being written".to_owned(),
                filtered: Some("the same page, filtered".to_owned()),
            }],
        })
        .with_component(WrittenBookContent {
            title: Filterable {
                raw: "a title".to_owned(),
                filtered: None,
            },
            author: "an author with a long name".to_owned(),
            generation: 2,
            pages: vec![Filterable {
                raw: "a page of a written book".into(),
                filtered: Some("the same page, filtered".into()),
            }],
            resolved: true,
        })
        .with_component(Trim {
            material: Holder::Direct(DirectTrimMaterial {
                asset_name: "a_trim_material_of_some_length".to_owned(),
                ingredient: ItemKind::Diamond,
                override_armor_assets: IndexMap::from([(
                    "example:an_equipment_asset".into(),
                    "an_override_of_some_length".to_owned(),
                )]),
                description: "a trim material".into(),
            }),
            pattern: Holder::Direct(DirectTrimPattern {
                asset_id: "example:a_trim_pattern_of_some_length".into(),
                template_item: ItemKind::Stick,
                description: "a trim pattern".into(),
                decal: true,
            }),
            show_in_tooltip: false,
        })
        .with_component(DebugStickState {
            properties: compound("debug"),
        })
        .with_component(EntityData {
            data: compound("entity"),
        })
        .with_component(BucketEntityData {
            entity: compound("bucket"),
        })
        .with_component(BlockEntityData {
            data: compound("block entity"),
        })
        .with_component(Instrument {
            value: Holder::Direct(InstrumentData {
                sound_event: custom_sound(),
                use_duration: 7.,
                range: 256.,
                description: "an instrument".into(),
            }),
        })
        .with_component(OminousBottleAmplifier { amplifier: 3 })
        .with_component(JukeboxPlayable {
            song: JukeboxSongHolder::Holder(Holder::Direct(JukeboxSongData {
                sound_event: custom_sound(),
                description: "a song".into(),
                length_in_seconds: 120.,
                comparator_output: 7,
            })),
            show_in_tooltip: false,
        })
        .with_component(Recipes {
            recipes: vec!["minecraft:stick".into(), "example:a_recipe".into()],
        })
        .with_component(LodestoneTracker {
            target: Some(GlobalPos {
                dimension: "example:a_dimension_of_some_length".into(),
                pos: BlockPos::new(1, -2, 3),
            }),
            tracked: false,
        })
        .with_component(firework_explosion())
        .with_component(Fireworks {
            flight_duration: 2,
            explosions: vec![firework_explosion()],
        })
        .with_component(Profile {
            name: Some("a_player".to_owned()),
            id: Some(Uuid::from_u128(0x1234_5678_9abc_def0)),
            properties: GameProfileProperties {
                map: IndexMap::from([(
                    "textures".to_owned(),
                    ProfilePropertyValue {
                        value: "a texture value of some length".to_owned(),
                        signature: Some("a signature of some length".to_owned()),
                    },
                )]),
            },
        })
        .with_component(NoteBlockSound {
            sound: "example:a_note_block_sound_of_some_length".into(),
        })
        .with_component(BannerPatterns {
            patterns: vec![BannerPatternLayer {
                pattern: Holder::Direct(BannerPatternData {
                    asset_id: "example:a_banner_pattern_of_some_length".into(),
                    translation_key: "a.translation.key.of.some.length".to_owned(),
                }),
                color: DyeColor::Cyan,
            }],
        })
        .with_component(BaseColor {
            color: DyeColor::Lime,
        })
        .with_component(PotDecorations {
            items: vec![ItemKind::Brick, ItemKind::Brick],
        })
        .with_component(Container {
            items: vec![nested_item(), ItemStack::Empty, nested_item()],
        })
        .with_component(BlockState {
            properties: IndexMap::from([(
                "a_block_state_property".to_owned(),
                "and_its_value_of_some_length".to_owned(),
            )]),
        })
        .with_component(Bees {
            occupants: vec![BeehiveOccupant {
                entity_data: compound("bee"),
                ticks_in_hive: 10,
                min_ticks_in_hive: 20,
            }],
        })
        .with_component(Lock {
            predicate: compound("lock"),
        })
        .with_component(ContainerLoot {
            loot_table: compound("loot"),
        })
}

fn firework_explosion() -> FireworkExplosion {
    FireworkExplosion {
        shape: FireworkExplosionShape::Star,
        colors: vec![1, 2, 3],
        fade_colors: vec![4, 5],
        has_trail: true,
        has_twinkle: false,
    }
}

/// A second value for some of the components of [`every_component`], boxed
/// and inline ones, to replace theirs with.
pub fn with_other_values(stack: ItemStack) -> ItemStack {
    stack
        .with_component(CustomName {
            name: "another custom name of some length".into(),
        })
        .with_component(Enchantments {
            levels: IndexMap::from([(Enchantment::new_raw(1), 1)]),
            show_in_tooltip: true,
        })
        .with_component(Trim {
            material: Holder::Direct(DirectTrimMaterial {
                asset_name: "another_trim_material".to_owned(),
                ingredient: ItemKind::Emerald,
                override_armor_assets: IndexMap::new(),
                description: "another trim material".into(),
            }),
            pattern: Holder::Reference(TrimPattern::new_raw(2)),
            show_in_tooltip: true,
        })
        .with_component(Lore {
            lines: vec!["another line".into()],
        })
        .with_component(Damage { amount: 13 })
}

/// How many kinds of data components the registry has.
pub fn component_kind_count() -> usize {
    (0..)
        .take_while(|&id| DataComponentKind::from_u32(id).is_some())
        .count()
}

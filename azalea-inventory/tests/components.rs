//! Wire format tests for data components, checked by hand against the
//! 1.21.4 stream codecs.

use std::io::Cursor;

use azalea_buf::{AzBuf, AzBufVar};
use azalea_core::attribute_modifier_operation::AttributeModifierOperation;
use azalea_inventory::{
    ItemStack,
    components::{
        AdventureModePredicate, AttributeModifier, AttributeModifiers, AttributeModifiersEntry,
        BlockPredicate, BlockStatePropertyMatcher, BlockStateValueMatcher, DyedColor, Enchantments,
        EquipmentSlot, EquipmentSlotGroup, Equippable, IntangibleProjectile, JukeboxPlayable,
        JukeboxSongHolder, Recipes, Unbreakable,
    },
};
use azalea_registry::{
    DataRegistry, Holder,
    builtin::{Attribute, BlockKind, ItemKind, SoundEvent},
    data::{Enchantment, JukeboxSong},
};

mod common;

fn encode<T: AzBuf>(value: &T) -> Vec<u8> {
    let mut buf = Vec::new();
    value.azalea_write(&mut buf).unwrap();
    buf
}

fn roundtrip<T: AzBuf + PartialEq + std::fmt::Debug>(value: &T) {
    let buf = encode(value);
    let mut cursor = Cursor::new(buf.as_slice());
    let decoded = T::azalea_read(&mut cursor).unwrap();
    assert_eq!(&decoded, value);
    assert_eq!(cursor.position() as usize, buf.len(), "trailing bytes");
}

#[test]
fn test_unbreakable_has_show_in_tooltip() {
    assert_eq!(encode(&Unbreakable::new()), [1]);
    roundtrip(&Unbreakable {
        show_in_tooltip: false,
    });
}

#[test]
fn test_dyed_color() {
    let c = DyedColor {
        rgb: 0x123456,
        show_in_tooltip: false,
    };
    assert_eq!(encode(&c), [0x00, 0x12, 0x34, 0x56, 0]);
}

#[test]
fn test_enchantments() {
    let mut c = Enchantments::new();
    c.levels.insert(Enchantment::new_raw(3), 5);
    // map size, enchantment id, level, show_in_tooltip
    assert_eq!(encode(&c), [1, 3, 5, 1]);
    roundtrip(&c);
}

#[test]
fn test_enchantments_keep_wire_order() {
    // vanilla's ItemEnchantments is a hash map, so the server's entry order is
    // arbitrary; a decoded component must write it back in the same order
    for wire in [[2, 9, 2, 3, 5, 1], [2, 3, 5, 9, 2, 1]] {
        let c = Enchantments::azalea_read(&mut Cursor::new(&wire[..])).unwrap();
        assert_eq!(encode(&c), wire);
    }
}

#[test]
fn test_block_state_value_matcher_either() {
    // ByteBufCodecs.either writes true for the left side (exact)
    let exact = BlockStateValueMatcher::Exact {
        value: "a".to_owned(),
    };
    assert_eq!(encode(&exact), [1, 1, b'a']);
    let range = BlockStateValueMatcher::Range {
        min: None,
        max: Some("b".to_owned()),
    };
    assert_eq!(encode(&range), [0, 0, 1, 1, b'b']);
    roundtrip(&exact);
    roundtrip(&range);
}

#[test]
fn test_adventure_mode_predicate() {
    let c = AdventureModePredicate {
        predicates: vec![BlockPredicate {
            blocks: Some(vec![BlockKind::Stone].into()),
            properties: Some(vec![BlockStatePropertyMatcher {
                name: "x".to_owned(),
                value_matcher: BlockStateValueMatcher::Exact {
                    value: "y".to_owned(),
                },
            }]),
            nbt: None,
        }],
        show_in_tooltip: true,
    };
    let stone = BlockKind::Stone as u8;
    assert_eq!(
        encode(&c),
        // list len, Some(holder set of 1: stone), Some([x = exact y]), None,
        // show_in_tooltip
        [1, 1, 2, stone, 1, 1, 1, b'x', 1, 1, b'y', 0, 1]
    );
    roundtrip(&c);
}

#[test]
fn test_attribute_modifiers() {
    let c = AttributeModifiers {
        modifiers: vec![AttributeModifiersEntry {
            kind: Attribute::Scale,
            modifier: AttributeModifier {
                id: "a:b".into(),
                amount: 4.0,
                operation: AttributeModifierOperation::AddMultipliedBase,
            },
            slot: EquipmentSlotGroup::Hand,
        }],
        show_in_tooltip: false,
    };
    let mut expected = vec![1, Attribute::Scale as u8, 3, b'a', b':', b'b'];
    expected.extend(4.0f64.to_be_bytes());
    // operation, slot group, show_in_tooltip
    expected.extend([1, 3, 0]);
    assert_eq!(encode(&c), expected);
    roundtrip(&c);
}

#[test]
fn test_equippable_uses_slot_ids() {
    let c = Equippable {
        slot: EquipmentSlot::Offhand,
        ..Equippable::new()
    };
    let buf = encode(&c);
    // EquipmentSlot.OFFHAND has id 5 (its ordinal is 1)
    assert_eq!(buf[0], 5);
    // equip_sound is a holder, so it's the registry id + 1
    let mut sound = Vec::new();
    (SoundEvent::ItemArmorEquipGeneric as u32 + 1)
        .azalea_write_var(&mut sound)
        .unwrap();
    assert_eq!(&buf[1..1 + sound.len()], &sound);
    roundtrip(&c);

    for slot in EquipmentSlot::values() {
        roundtrip(&Equippable {
            slot,
            ..Equippable::new()
        });
    }
}

#[test]
fn test_jukebox_playable_either_holder() {
    let c = JukeboxPlayable {
        song: JukeboxSongHolder::Holder(Holder::Reference(JukeboxSong::new_raw(2))),
        show_in_tooltip: true,
    };
    assert_eq!(encode(&c), [1, 3, 1]);
    roundtrip(&c);
    let c = JukeboxPlayable {
        song: JukeboxSongHolder::Key("a:b".into()),
        show_in_tooltip: false,
    };
    assert_eq!(encode(&c), [0, 3, b'a', b':', b'b', 0]);
    roundtrip(&c);
}

#[test]
fn test_nbt_only_components() {
    // empty compound, as Unit.CODEC encodes it
    assert_eq!(encode(&IntangibleProjectile), [0x0a, 0x00]);
    roundtrip(&IntangibleProjectile);

    let c = Recipes {
        recipes: vec!["minecraft:stick".into()],
    };
    roundtrip(&c);
    // list tag of strings
    assert_eq!(&encode(&c)[..2], [0x09, 0x08]);
}

#[test]
fn test_item_stack_with_components() {
    let item = ItemStack::from(ItemKind::LeatherHelmet)
        .with_component(DyedColor {
            rgb: 1,
            show_in_tooltip: true,
        })
        .with_component::<Unbreakable>(None);
    roundtrip(&item);
}

#[test]
fn test_default_components() {
    use azalea_inventory::components::{Food, MaxDamage, MaxStackSize};

    let sword = ItemStack::from(ItemKind::DiamondSword);
    assert_eq!(sword.get_component::<MaxDamage>().unwrap().amount, 1561);
    assert_eq!(sword.get_component::<MaxStackSize>().unwrap().count, 1);
    let apple = ItemStack::from(ItemKind::Apple);
    assert_eq!(apple.get_component::<Food>().unwrap().nutrition, 4);
    assert!(
        ItemStack::from(ItemKind::Stone)
            .get_component::<Food>()
            .is_none()
    );
}

// 1.21.4 EquipmentSlotGroup: ANY is every slot, HAND is the two hands, ARMOR
// is EquipmentSlot.isArmor (humanoid armor and the animal armor slot), and the
// rest are one slot each
#[test]
fn equipment_slot_group_matches_like_vanilla() {
    use EquipmentSlot as S;
    use EquipmentSlotGroup as G;

    let expected: [(G, &[S]); 10] = [
        (
            G::Any,
            &[
                S::Mainhand,
                S::Offhand,
                S::Feet,
                S::Legs,
                S::Chest,
                S::Head,
                S::Body,
            ],
        ),
        (G::Mainhand, &[S::Mainhand]),
        (G::Offhand, &[S::Offhand]),
        (G::Hand, &[S::Mainhand, S::Offhand]),
        (G::Feet, &[S::Feet]),
        (G::Legs, &[S::Legs]),
        (G::Chest, &[S::Chest]),
        (G::Head, &[S::Head]),
        (G::Armor, &[S::Feet, S::Legs, S::Chest, S::Head, S::Body]),
        (G::Body, &[S::Body]),
    ];
    for (group, slots) in expected {
        for slot in EquipmentSlot::values() {
            assert_eq!(
                group.matches(slot),
                slots.contains(&slot),
                "{group:?} and {slot:?}"
            );
        }
    }
}

// the names are the ones in vanilla's enchantment definitions
#[test]
fn equipment_slot_groups_have_vanillas_names() {
    use EquipmentSlotGroup as G;
    let names = [
        ("any", G::Any),
        ("mainhand", G::Mainhand),
        ("offhand", G::Offhand),
        ("hand", G::Hand),
        ("feet", G::Feet),
        ("legs", G::Legs),
        ("chest", G::Chest),
        ("head", G::Head),
        ("armor", G::Armor),
        ("body", G::Body),
    ];
    for (name, group) in names {
        assert_eq!(G::from_name(name), Some(group), "{name}");
    }
    assert_eq!(G::from_name("minecraft:mainhand"), None);
    assert_eq!(G::from_name(""), None);
}

/// The union is as large as its largest field and a patch has one for every
/// entry, so the large components are boxed (`in Box` in
/// `define_data_components`). Before that the union was 368 bytes, the size
/// of `Trim`.
#[test]
fn union_and_patch_entry_are_small() {
    use azalea_inventory::{DataComponentPatch, components::DataComponentUnion};

    // three words: a `Vec`, a `String`, or less
    assert!(
        size_of::<DataComponentUnion>() <= 24,
        "the union is {} bytes: a component over 24 bytes isn't `in Box`",
        size_of::<DataComponentUnion>()
    );
    // the value of an entry of a patch: a component, or none for a removed one
    assert!(size_of::<Option<DataComponentUnion>>() <= 32);
    // a patch is a pointer to its entries, or nothing
    assert!(size_of::<DataComponentPatch>() <= size_of::<usize>());
    assert!(size_of::<ItemStack>() <= 16);
}

/// What `stack` is on the wire, with every component written into a buffer
/// of its own first (`EncodableDataComponent::encode`), which is how the
/// patch was written before it wrote them straight into the packet.
fn encode_components_one_by_one(stack: &ItemStack) -> Vec<u8> {
    let data = stack.as_present().unwrap();
    let patch = &data.component_patch;
    let mut buf = Vec::new();
    data.count.azalea_write_var(&mut buf).unwrap();
    data.kind.azalea_write(&mut buf).unwrap();

    let set = patch.iter().filter(|(_, c)| c.is_some()).count();
    let removed = patch.iter().count() - set;
    (set as u32).azalea_write_var(&mut buf).unwrap();
    (removed as u32).azalea_write_var(&mut buf).unwrap();
    for (kind, component) in patch.iter() {
        if let Some(component) = component {
            kind.azalea_write(&mut buf).unwrap();
            let mut component_buf = Vec::new();
            component.encode(&mut component_buf).unwrap();
            buf.extend(component_buf);
        }
    }
    for (kind, component) in patch.iter() {
        if component.is_none() {
            kind.azalea_write(&mut buf).unwrap();
        }
    }
    buf
}

/// A stack with every component, some of them removed, is written with the
/// same bytes as before and read back as the same stack.
#[test]
fn test_every_component_keeps_its_wire_bytes() {
    use azalea_inventory::components::{Food, Lore, Trim};

    let every = common::every_component();
    assert_eq!(
        every.component_patch().iter().count(),
        common::component_kind_count()
    );
    let some_removed = every
        .clone()
        .with_component::<Food>(None)
        .with_component::<Trim>(None)
        .with_component::<Lore>(None);
    let changed = common::with_other_values(every.clone());

    for stack in [&every, &some_removed, &changed, &common::nested_item()] {
        let bytes = encode(stack);
        assert_eq!(bytes, encode_components_one_by_one(stack));
        roundtrip(stack);

        // the same bytes again from what was read, and from a clone of it
        let mut cursor = Cursor::new(bytes.as_slice());
        let decoded = ItemStack::azalea_read(&mut cursor).unwrap();
        assert_eq!(encode(&decoded), bytes);
        assert_eq!(encode(&decoded.clone()), bytes);
        // the kinds are in the order that they're in on the wire: the ones
        // that are set, in the order that they were set in, then the
        // removed ones
        let patch = stack.component_patch();
        let set = patch.iter().filter(|(_, c)| c.is_some());
        let removed = patch.iter().filter(|(_, c)| c.is_none());
        let wire_order = set.chain(removed).map(|(kind, _)| kind);
        let decoded_order = decoded.component_patch().iter().map(|(kind, _)| kind);
        assert!(decoded_order.eq(wire_order));
    }
    assert_ne!(encode(&every), encode(&some_removed));
    assert_ne!(every, some_removed);
    assert_ne!(every, changed);
}

/// The bytes that the code from before the patch was shared between clones
/// and written without a buffer per component wrote for this stack.
#[test]
fn test_item_stack_wire_bytes_are_pinned() {
    use azalea_inventory::components::{MaxDamage, RepairCost};

    let mut enchantments = Enchantments::new();
    for (id, level) in [(3, 5), (9, 2), (20, 1)] {
        enchantments.levels.insert(Enchantment::new_raw(id), level);
    }
    let sword = ItemStack::new(ItemKind::DiamondSword, 1)
        .with_component(azalea_inventory::components::Damage { amount: 12 })
        .with_component(enchantments)
        .with_component(RepairCost { cost: 3 })
        .with_component(Unbreakable::new())
        .with_component(MaxDamage { amount: 2000 })
        .with_component(AttributeModifiers::new());
    assert_eq!(
        encode(&sword),
        [
            1, 229, 6, 6, 0, 3, 12, 10, 3, 3, 5, 9, 2, 20, 1, 1, 17, 3, 4, 1, 2, 208, 15, 13, 0, 1
        ]
    );
    assert_eq!(encode(&sword.clone()), encode(&sword));
    roundtrip(&sword);
}

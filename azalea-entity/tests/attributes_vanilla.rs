//! Attribute values match vanilla 1.21.4's `AttributeInstance.calculateValue`,
//! whatever order the modifiers arrive in:
//!
//! 1. the base plus every `add_value`,
//! 2. plus that sum times every `add_multiplied_base`,
//! 3. times every `add_multiplied_total`,
//! 4. then `RangedAttribute.sanitizeValue`: NaN becomes the minimum, and
//!    anything else is clamped to the range the attribute is registered with in
//!    `Attributes`.

use azalea_core::attribute_modifier_operation::AttributeModifierOperation;
use azalea_entity::{Attributes, attributes::AttributeInstance};
use azalea_inventory::components::AttributeModifier;
use azalea_registry::{builtin::EntityKind, identifier::Identifier};

fn modifier(id: &str, amount: f64, operation: AttributeModifierOperation) -> AttributeModifier {
    AttributeModifier {
        id: Identifier::new(id),
        amount,
        operation,
    }
}

/// Each implemented attribute with vanilla's (min, max).
fn ranged(a: &mut Attributes) -> Vec<(&'static str, &mut AttributeInstance, f64, f64)> {
    vec![
        ("movement_speed", &mut a.movement_speed, 0.0, 1024.0),
        ("sneaking_speed", &mut a.sneaking_speed, 0.0, 1.0),
        ("attack_speed", &mut a.attack_speed, 0.0, 1024.0),
        (
            "water_movement_efficiency",
            &mut a.water_movement_efficiency,
            0.0,
            1.0,
        ),
        ("movement_efficiency", &mut a.movement_efficiency, 0.0, 1.0),
        ("mining_efficiency", &mut a.mining_efficiency, 0.0, 1024.0),
        ("block_break_speed", &mut a.block_break_speed, 0.0, 1024.0),
        (
            "block_interaction_range",
            &mut a.block_interaction_range,
            0.0,
            64.0,
        ),
        (
            "entity_interaction_range",
            &mut a.entity_interaction_range,
            0.0,
            64.0,
        ),
        ("step_height", &mut a.step_height, 0.0, 10.0),
    ]
}

#[test]
fn a_value_is_sanitized_to_its_range_and_nan_is_the_minimum() {
    let mut a = Attributes::new(EntityKind::Player);
    for (name, inst, min, max) in ranged(&mut a) {
        for (base, want) in [
            (f64::NAN, min),
            (f64::INFINITY, max),
            (f64::NEG_INFINITY, min),
            (1e9, max),
            (-5.0, min),
        ] {
            inst.base = base;
            assert_eq!(inst.calculate(), want, "{name}: base {base}");
        }
        // a modifier from the server that makes the value NaN
        inst.base = max / 2.0;
        inst.insert(modifier(
            "hostile",
            f64::NAN,
            AttributeModifierOperation::AddValue,
        ));
        assert_eq!(inst.calculate(), min, "{name}: a NaN modifier");
    }
}

#[test]
fn modifiers_apply_by_operation_whatever_their_order() {
    use AttributeModifierOperation::*;
    // vanilla: d = base + adds; e = d + d * each base multiplier; e *= 1 + each
    // total multiplier
    let base = 0.1f32 as f64;
    let d: f64 = base + 0.02 + 0.03;
    let e: f64 = (d + d * 0.5 + d * 0.25) * 1.3 * 0.9;
    let mods = [
        ("t1", 0.3, AddMultipliedTotal),
        ("a1", 0.02, AddValue),
        ("b1", 0.5, AddMultipliedBase),
        ("t2", -0.1, AddMultipliedTotal),
        ("a2", 0.03, AddValue),
        ("b2", 0.25, AddMultipliedBase),
    ];
    for rot in 0..mods.len() {
        for prefix in ["", "z", "m"] {
            let mut a = Attributes::new(EntityKind::Player);
            for k in 0..mods.len() {
                let (id, amount, op) = mods[(k + rot) % mods.len()];
                a.movement_speed
                    .insert(modifier(&format!("{prefix}{id}"), amount, op));
            }
            let got = a.movement_speed.calculate();
            assert!(
                (got - e).abs() < 1e-12,
                "rotation {rot}, prefix {prefix:?}: {got} not vanilla's {e}"
            );
        }
    }
}

/// The modifiers are a map by id that keeps the order they were first added
/// in, so the same modifiers always give the same bits. Without any, an
/// attribute holds no allocation.
#[test]
fn modifiers_are_kept_by_id_in_the_order_they_were_added() {
    use AttributeModifierOperation::*;
    let mut inst = AttributeInstance::new(1.);
    let id = |name: &str| Identifier::new(name);

    assert!(inst.insert(modifier("a", 0.1, AddValue)).is_none());
    assert!(inst.insert(modifier("b", 0.2, AddValue)).is_none());
    assert!(inst.insert(modifier("c", 0.7, AddValue)).is_none());
    // in the order of the inserts, as vanilla's loop adds them
    assert_eq!(
        inst.calculate().to_bits(),
        (1. + 0.1 + 0.2 + 0.7f64).to_bits()
    );

    // the same id again replaces the modifier, where it was
    let old = inst.insert(modifier("a", 0.3, AddValue)).unwrap();
    assert_eq!(old.amount, 0.1);
    assert_eq!(
        inst.calculate().to_bits(),
        (1. + 0.3 + 0.2 + 0.7f64).to_bits()
    );
    assert!(inst.try_insert(modifier("b", 9., AddValue)).is_err());
    assert_eq!(
        inst.calculate().to_bits(),
        (1. + 0.3 + 0.2 + 0.7f64).to_bits()
    );
    assert!(inst.has_modifier(&id("b")) && !inst.has_modifier(&id("d")));

    assert_eq!(inst.remove(&id("b")).unwrap().amount, 0.2);
    assert!(inst.remove(&id("b")).is_none());
    assert_eq!(inst.calculate().to_bits(), (1. + 0.3 + 0.7f64).to_bits());
    assert!(inst.try_insert(modifier("b", 0.5, AddValue)).is_ok());
    assert_eq!(
        inst.calculate().to_bits(),
        (1. + 0.3 + 0.7 + 0.5f64).to_bits()
    );

    inst.clear_modifiers();
    assert_eq!(inst.calculate(), 1.);
    assert!(inst.remove(&id("a")).is_none());
    assert!(size_of::<AttributeInstance>() <= 32);
}

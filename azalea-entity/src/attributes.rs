//! Attributes and modifiers for entities.
//!
//! Also see <https://minecraft.wiki/w/Attribute>.

use std::collections::{HashMap, hash_map};

use azalea_core::attribute_modifier_operation::AttributeModifierOperation;
use azalea_inventory::components::AttributeModifier;
use azalea_registry::{builtin::Attribute, identifier::Identifier};
use thiserror::Error;

/// The current attribute values for an entity.
///
/// Each attribute can have multiple modifiers, and these modifiers are the
/// result of things like sprinting or enchantments.
#[cfg_attr(feature = "bevy_ecs", derive(bevy_ecs::component::Component))]
#[derive(Clone, Debug)]
pub struct Attributes {
    pub movement_speed: AttributeInstance,
    pub sneaking_speed: AttributeInstance,
    pub attack_speed: AttributeInstance,
    pub water_movement_efficiency: AttributeInstance,
    /// Vanilla's `movement_efficiency` (Soul Speed sets it): how much of a
    /// block's speed factor is ignored (0 none, 1 all).
    pub movement_efficiency: AttributeInstance,
    pub mining_efficiency: AttributeInstance,
    pub block_break_speed: AttributeInstance,

    pub block_interaction_range: AttributeInstance,
    pub entity_interaction_range: AttributeInstance,

    pub step_height: AttributeInstance,
}

impl Attributes {
    /// Returns a mutable reference to the [`AttributeInstance`] for the given
    /// attribute, or `None` if the attribute isn't implemented.
    pub fn get_mut(&mut self, attribute: Attribute) -> Option<&mut AttributeInstance> {
        let value = match attribute {
            Attribute::MovementSpeed => &mut self.movement_speed,
            Attribute::SneakingSpeed => &mut self.sneaking_speed,
            Attribute::AttackSpeed => &mut self.attack_speed,
            Attribute::WaterMovementEfficiency => &mut self.water_movement_efficiency,
            Attribute::MovementEfficiency => &mut self.movement_efficiency,
            Attribute::MiningEfficiency => &mut self.mining_efficiency,
            Attribute::BlockInteractionRange => &mut self.block_interaction_range,
            Attribute::EntityInteractionRange => &mut self.entity_interaction_range,
            Attribute::StepHeight => &mut self.step_height,
            Attribute::BlockBreakSpeed => &mut self.block_break_speed,
            _ => return None,
        };
        Some(value)
    }
}

/// An individual attribute for an entity, which may have any number of
/// modifiers attached to it.
#[derive(Clone, Debug)]
#[allow(clippy::box_collection)]
pub struct AttributeInstance {
    pub base: f64,
    modifiers_by_id: Option<Box<HashMap<Identifier, AttributeModifier>>>,
    /// The attribute's range (vanilla's `RangedAttribute`), see
    /// [`AttributeInstance::calculate`].
    min: f64,
    max: f64,
    // TODO: add cache
}

/// An error for when we try to call [`AttributeInstance::try_insert`] when the
/// modifier is already present.
#[derive(Clone, Debug, Error)]
#[error("A modifier with this ID is already present.")]
pub struct AlreadyPresentError;

impl AttributeInstance {
    /// An attribute with no range of its own (any finite value; NaN reads as
    /// `-f64::MAX`). The player's attributes use [`AttributeInstance::ranged`].
    pub fn new(base: f64) -> Self {
        Self::ranged(base, -f64::MAX, f64::MAX)
    }

    /// An attribute with vanilla's range (the min and max of
    /// `RangedAttribute`). `min` must be at most `max`, because
    /// [`AttributeInstance::calculate`] uses [`f64::clamp`]. The ranges are
    /// constants.
    pub fn ranged(base: f64, min: f64, max: f64) -> Self {
        Self {
            base,
            modifiers_by_id: None,
            min,
            max,
        }
    }

    /// The value, computed like vanilla 1.21.4's
    /// `AttributeInstance.calculateValue`, whatever order the modifiers came
    /// in:
    ///
    /// 1. the base plus every `add_value`,
    /// 2. plus that sum times every `add_multiplied_base`,
    /// 3. times every `add_multiplied_total`,
    /// 4. then `RangedAttribute.sanitizeValue`: NaN becomes the minimum, and
    ///    anything else is clamped to the range.
    ///
    /// Sanitizing keeps a NaN from the server (in the base or a modifier) out
    /// of the physics.
    pub fn calculate(&self) -> f64 {
        use AttributeModifierOperation::*;
        let Some(modifiers_by_id) = self.modifiers_by_id.as_deref() else {
            return if self.base.is_nan() {
                self.min
            } else {
                self.base.clamp(self.min, self.max)
            };
        };
        let of = |op: AttributeModifierOperation| {
            modifiers_by_id
                .values()
                .filter(move |m| m.operation == op)
                .map(|m| m.amount)
        };
        // add one at a time from the base, like vanilla's loop. The order is
        // the hash order, while vanilla keeps insertion order, so with several
        // add_value modifiers the last bit can differ.
        let d = of(AddValue).fold(self.base, |d, amount| d + amount);
        let mut e = d;
        for amount in of(AddMultipliedBase) {
            e += d * amount;
        }
        for amount in of(AddMultipliedTotal) {
            e *= 1. + amount;
        }
        if e.is_nan() {
            self.min
        } else {
            e.clamp(self.min, self.max)
        }
    }

    /// Add a new modifier to this attribute and return the previous value, if
    /// present.
    pub fn insert(&mut self, modifier: AttributeModifier) -> Option<AttributeModifier> {
        self.modifiers_by_id
            .get_or_insert_with(|| Box::new(HashMap::new()))
            .insert(modifier.id.clone(), modifier)
    }

    /// Insert the given modifier if it's not already present, otherwise returns
    /// [`AlreadyPresentError`].
    pub fn try_insert(&mut self, modifier: AttributeModifier) -> Result<(), AlreadyPresentError> {
        match self
            .modifiers_by_id
            .get_or_insert_with(|| Box::new(HashMap::new()))
            .entry(modifier.id.clone())
        {
            hash_map::Entry::Occupied(_) => Err(AlreadyPresentError),
            hash_map::Entry::Vacant(entry) => {
                entry.insert(modifier);
                Ok(())
            }
        }
    }

    /// Remove the modifier with the given ID from this attribute, returning
    /// the previous modifier is present.
    pub fn remove(&mut self, id: &Identifier) -> Option<AttributeModifier> {
        // network-safe: HashMap::remove by key, not an index
        self.modifiers_by_id.as_deref_mut()?.remove(id)
    }

    pub fn clear_modifiers(&mut self) {
        self.modifiers_by_id = None;
    }
}

pub fn sprinting_modifier() -> AttributeModifier {
    AttributeModifier {
        id: Identifier::new("sprinting"),
        amount: 0.3f32 as f64,
        operation: AttributeModifierOperation::AddMultipliedTotal,
    }
}
pub fn base_attack_speed_modifier(amount: f64) -> AttributeModifier {
    AttributeModifier {
        id: Identifier::new("base_attack_speed"),
        amount,
        operation: AttributeModifierOperation::AddValue,
    }
}
pub fn creative_block_interaction_range_modifier() -> AttributeModifier {
    AttributeModifier {
        id: Identifier::new("creative_mode_block_range"),
        amount: 0.5,
        operation: AttributeModifierOperation::AddValue,
    }
}

pub fn creative_entity_interaction_range_modifier() -> AttributeModifier {
    AttributeModifier {
        id: Identifier::new("creative_mode_entity_range"),
        amount: 2.0,
        operation: AttributeModifierOperation::AddValue,
    }
}

//! Attributes and modifiers for entities.
//!
//! Also see <https://minecraft.wiki/w/Attribute>.

use std::sync::LazyLock;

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

    /// Vanilla's `submerged_mining_speed`: the mining speed factor while
    /// the eyes are in water (0.2 by default, 1 with Aqua Affinity).
    pub submerged_mining_speed: AttributeInstance,

    pub block_interaction_range: AttributeInstance,
    pub entity_interaction_range: AttributeInstance,

    pub step_height: AttributeInstance,
    /// The downwards acceleration, in blocks per tick squared.
    pub gravity: AttributeInstance,
    /// The upwards velocity of a jump, before Jump Boost.
    pub jump_strength: AttributeInstance,
    /// The entity's size factor. The server syncs it, but the physics here
    /// don't scale the bounding box by it yet.
    pub scale: AttributeInstance,
    /// How far the entity can fall without taking damage.
    pub safe_fall_distance: AttributeInstance,

    /// The melee damage. The server doesn't sync this attribute; it changes
    /// with the held item's modifiers.
    pub attack_damage: AttributeInstance,
    /// The extra melee knockback. Like [`Self::attack_damage`], it isn't
    /// synced by the server.
    pub attack_knockback: AttributeInstance,

    pub max_health: AttributeInstance,
    pub max_absorption: AttributeInstance,
    pub luck: AttributeInstance,
}

impl Attributes {
    /// Drop every modifier and keep the base values (1.21.4
    /// `AttributeMap.assignBaseValues`): what a respawn leaves of the
    /// attributes when the server doesn't ask to keep them.
    pub fn clear_modifiers(&mut self) {
        for instance in [
            &mut self.movement_speed,
            &mut self.sneaking_speed,
            &mut self.attack_speed,
            &mut self.water_movement_efficiency,
            &mut self.movement_efficiency,
            &mut self.mining_efficiency,
            &mut self.block_break_speed,
            &mut self.submerged_mining_speed,
            &mut self.block_interaction_range,
            &mut self.entity_interaction_range,
            &mut self.step_height,
            &mut self.gravity,
            &mut self.jump_strength,
            &mut self.scale,
            &mut self.safe_fall_distance,
            &mut self.attack_damage,
            &mut self.attack_knockback,
            &mut self.max_health,
            &mut self.max_absorption,
            &mut self.luck,
        ] {
            instance.clear_modifiers();
        }
    }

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
            Attribute::SubmergedMiningSpeed => &mut self.submerged_mining_speed,
            Attribute::Gravity => &mut self.gravity,
            Attribute::JumpStrength => &mut self.jump_strength,
            Attribute::Scale => &mut self.scale,
            Attribute::SafeFallDistance => &mut self.safe_fall_distance,
            Attribute::AttackDamage => &mut self.attack_damage,
            Attribute::AttackKnockback => &mut self.attack_knockback,
            Attribute::MaxHealth => &mut self.max_health,
            Attribute::MaxAbsorption => &mut self.max_absorption,
            Attribute::Luck => &mut self.luck,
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
    /// The modifiers, each with an id of its own, in the order they were
    /// first added. `None` without any, which is most attributes of most
    /// entities: an entity has twenty of these. There are a handful at
    /// most, so finding one by its id is a short walk, and a list has no
    /// hasher state and no table to allocate.
    modifiers: Option<Box<Vec<AttributeModifier>>>,
    /// The attribute's range (vanilla's `RangedAttribute`), see
    /// [`AttributeInstance::calculate`].
    min: f64,
    max: f64,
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
            modifiers: None,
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
        let Some(modifiers) = self.modifiers.as_deref() else {
            return if self.base.is_nan() {
                self.min
            } else {
                self.base.clamp(self.min, self.max)
            };
        };
        let of = |op: AttributeModifierOperation| {
            modifiers
                .iter()
                .filter(move |m| m.operation == op)
                .map(|m| m.amount)
        };
        // add one at a time from the base, like vanilla's loop, in the order
        // the modifiers were added: the same modifiers give the same bits
        // in every run. Vanilla walks a hash map of its own here, so with
        // several add_value modifiers the last bit can still differ from it.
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
        let modifiers = self.modifiers.get_or_insert_default();
        match modifiers.iter_mut().find(|m| m.id == modifier.id) {
            // the modifier keeps the place of the one it replaces
            Some(old) => Some(std::mem::replace(old, modifier)),
            None => {
                modifiers.push(modifier);
                None
            }
        }
    }

    /// Insert the given modifier if it's not already present, otherwise returns
    /// [`AlreadyPresentError`].
    pub fn try_insert(&mut self, modifier: AttributeModifier) -> Result<(), AlreadyPresentError> {
        if self.has_modifier(&modifier.id) {
            return Err(AlreadyPresentError);
        }
        self.modifiers.get_or_insert_default().push(modifier);
        Ok(())
    }

    /// Whether a modifier with the given ID is on this attribute.
    pub fn has_modifier(&self, id: &Identifier) -> bool {
        self.modifiers
            .as_deref()
            .is_some_and(|modifiers| modifiers.iter().any(|m| m.id == *id))
    }

    /// Remove the modifier with the given ID from this attribute, returning
    /// the previous modifier is present.
    pub fn remove(&mut self, id: &Identifier) -> Option<AttributeModifier> {
        let modifiers = self.modifiers.as_deref_mut()?;
        let index = modifiers.iter().position(|m| m.id == *id)?;
        // network-safe: `index` is a position `iter()` just returned
        let removed = modifiers.remove(index);
        if modifiers.is_empty() {
            self.modifiers = None;
        }
        Some(removed)
    }

    pub fn clear_modifiers(&mut self) {
        self.modifiers = None;
    }
}

/// The id of [`sprinting_modifier`], built once: removing the modifier (which
/// the player's tick does often) doesn't allocate.
pub fn sprinting_modifier_id() -> &'static Identifier {
    static ID: LazyLock<Identifier> = LazyLock::new(|| Identifier::new("sprinting"));
    &ID
}

pub fn sprinting_modifier() -> AttributeModifier {
    AttributeModifier {
        id: sprinting_modifier_id().clone(),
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

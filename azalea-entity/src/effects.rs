use std::io::{self, Cursor, Write};

use azalea_buf::{AzBuf, BufReadError};
use azalea_core::{attribute_modifier_operation::AttributeModifierOperation, bitset::FixedBitSet};
use azalea_inventory::components::AttributeModifier;
use azalea_registry::{
    builtin::{Attribute, MobEffect},
    identifier::Identifier,
};

/// Data about an active mob effect.
#[derive(AzBuf, Clone, Debug, Default, PartialEq)]
pub struct MobEffectData {
    /// The effect's amplifier level, starting at 0 if present.
    #[var]
    pub amplifier: i32,
    /// The effect's duration in ticks.
    #[var]
    pub duration: i32,

    pub flags: MobEffectFlags,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MobEffectFlags {
    pub ambient: bool,
    pub show_particles: bool,
    pub show_icon: bool,
    pub blend: bool,
}

impl AzBuf for MobEffectFlags {
    const MIN_ENCODED_SIZE: usize = 1; // a byte of flags

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let bitset = FixedBitSet::<8>::azalea_read(buf)?;
        let ambient = bitset.index(0);
        let show_particles = bitset.index(1);
        let show_icon = bitset.index(2);
        let blend = bitset.index(3);
        Ok(Self {
            ambient,
            show_particles,
            show_icon,
            blend,
        })
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        let mut bitset = FixedBitSet::<8>::new();
        if self.ambient {
            bitset.set(0);
        }
        if self.show_particles {
            bitset.set(1);
        }
        if self.show_icon {
            bitset.set(2);
        }
        if self.blend {
            bitset.set(3);
        }
        bitset.azalea_write(buf)
    }
}

impl MobEffectData {
    /// The highest amplifier vanilla keeps.
    pub const MAX_AMPLIFIER: i32 = 255;

    /// The amplifier clamped to `0..=255`, as vanilla 1.21.4's
    /// `MobEffectInstance` constructor (`Mth.clamp(amplifier, 0, 255)`) does
    /// with the network's value, before anything adds one
    /// to it (`AttributeTemplate::create`, the haste sum, jump boost).
    pub fn clamped(mut self) -> Self {
        self.amplifier = self.amplifier.clamp(0, Self::MAX_AMPLIFIER);
        self
    }
}

/// The active mob effects on an entity.
///
/// [`ActiveEffects::insert`] clamps the amplifier ([`MobEffectData::clamped`]).
///
/// Nearly every entity has none, and then this is a null pointer: every
/// entity has the component. The few effects of one that has some are a
/// list, in the order they were added.
#[cfg_attr(feature = "bevy_ecs", derive(bevy_ecs::component::Component))]
#[derive(Clone, Debug, Default)]
#[allow(clippy::box_collection)]
pub struct ActiveEffects(Option<Box<Vec<(MobEffect, MobEffectData)>>>);
impl ActiveEffects {
    pub fn insert(&mut self, effect: MobEffect, data: MobEffectData) -> Option<MobEffectData> {
        let data = data.clamped();
        let effects = self.0.get_or_insert_default();
        match effects.iter_mut().find(|(e, _)| *e == effect) {
            Some((_, old)) => Some(std::mem::replace(old, data)),
            None => {
                effects.push((effect, data));
                None
            }
        }
    }

    pub fn remove(&mut self, effect: MobEffect) -> Option<MobEffectData> {
        let effects = self.0.as_deref_mut()?;
        let index = effects.iter().position(|(e, _)| *e == effect)?;
        // network-safe: `index` is a position `iter()` just returned
        let (_, data) = effects.remove(index);
        if effects.is_empty() {
            self.0 = None;
        }
        Some(data)
    }

    /// Get the amplifier level for the effect, starting at 0.
    pub fn get_level(&self, effect: MobEffect) -> Option<i32> {
        self.get(effect).map(|data| data.amplifier)
    }

    pub fn get(&self, effect: MobEffect) -> Option<&MobEffectData> {
        self.iter()
            .find(|(e, _)| *e == effect)
            .map(|(_, data)| data)
    }

    /// Whether the entity has the effect.
    pub fn contains(&self, effect: MobEffect) -> bool {
        self.get(effect).is_some()
    }

    /// The effects and their data, in the order they were added.
    pub fn iter(&self) -> impl Iterator<Item = (MobEffect, &MobEffectData)> {
        self.0
            .iter()
            .flat_map(|effects| effects.iter())
            .map(|(e, data)| (*e, data))
    }

    /// The number of effects.
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |effects| effects.len())
    }

    /// Whether the entity has no effect.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Take every effect away.
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// Returns the amplifier for dig speed (haste / conduit power), if present.
    pub fn get_dig_speed_amplifier(&self) -> Option<i32> {
        let haste_level = self
            .get_level(MobEffect::Haste)
            .map(|level| level + 1)
            .unwrap_or_default();
        let conduit_power_level = self
            .get_level(MobEffect::ConduitPower)
            .map(|level| level + 1)
            .unwrap_or_default();

        let effect_plus_one = i32::max(haste_level, conduit_power_level);
        if effect_plus_one > 0 {
            Some(effect_plus_one - 1)
        } else {
            None
        }
    }
}

pub fn attribute_modifier_for_effect(id: MobEffect) -> Option<(Attribute, AttributeTemplate)> {
    Some(match id {
        MobEffect::Speed => (
            Attribute::MovementSpeed,
            AttributeTemplate::new(
                "effect.speed",
                0.2f32 as f64,
                AttributeModifierOperation::AddMultipliedTotal,
            ),
        ),
        MobEffect::Slowness => (
            Attribute::MovementSpeed,
            AttributeTemplate::new(
                "effect.slowness",
                -0.15f32 as f64,
                AttributeModifierOperation::AddMultipliedTotal,
            ),
        ),
        MobEffect::Haste => (
            Attribute::AttackSpeed,
            AttributeTemplate::new(
                "effect.haste",
                0.1f32 as f64,
                AttributeModifierOperation::AddMultipliedTotal,
            ),
        ),
        MobEffect::MiningFatigue => (
            Attribute::AttackSpeed,
            AttributeTemplate::new(
                "effect.mining_fatigue",
                -0.1f32 as f64,
                AttributeModifierOperation::AddMultipliedTotal,
            ),
        ),
        MobEffect::Strength => (
            Attribute::AttackDamage,
            AttributeTemplate::new("effect.strength", 3.0, AttributeModifierOperation::AddValue),
        ),
        MobEffect::JumpBoost => (
            Attribute::SafeFallDistance,
            AttributeTemplate::new(
                "effect.jump_boost",
                1.0,
                AttributeModifierOperation::AddValue,
            ),
        ),
        MobEffect::Weakness => (
            Attribute::AttackDamage,
            AttributeTemplate::new(
                "effect.weakness",
                -4.0,
                AttributeModifierOperation::AddValue,
            ),
        ),
        MobEffect::HealthBoost => (
            Attribute::MaxHealth,
            AttributeTemplate::new(
                "effect.health_boost",
                4.0,
                AttributeModifierOperation::AddValue,
            ),
        ),
        MobEffect::Absorption => (
            Attribute::MaxAbsorption,
            AttributeTemplate::new(
                "effect.absorption",
                4.0,
                AttributeModifierOperation::AddValue,
            ),
        ),
        MobEffect::Luck => (
            Attribute::Luck,
            AttributeTemplate::new("effect.luck", 1.0, AttributeModifierOperation::AddValue),
        ),
        MobEffect::Unluck => (
            Attribute::Luck,
            AttributeTemplate::new("effect.unluck", -1.0, AttributeModifierOperation::AddValue),
        ),
        _ => return None,
    })
}

pub struct AttributeTemplate(AttributeModifier);
impl AttributeTemplate {
    pub fn new(id: &str, amount: f64, operation: AttributeModifierOperation) -> Self {
        Self(AttributeModifier {
            id: Identifier::from(id),
            amount,
            operation,
        })
    }
    pub fn create(self, amplifier: i32) -> AttributeModifier {
        AttributeModifier {
            id: self.0.id,
            amount: self.0.amount * (amplifier + 1) as f64,
            operation: self.0.operation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(amplifier: i32) -> MobEffectData {
        MobEffectData {
            amplifier,
            duration: 200,
            flags: Default::default(),
        }
    }

    /// The effects are a map by effect, in the order they were added, and an
    /// entity without any holds no allocation: the component is a pointer.
    #[test]
    fn active_effects_are_a_small_map() {
        assert_eq!(size_of::<ActiveEffects>(), size_of::<usize>());
        let mut effects = ActiveEffects::default();
        assert!(effects.is_empty() && effects.0.is_none());
        assert_eq!(effects.remove(MobEffect::Speed), None);

        assert_eq!(effects.insert(MobEffect::Speed, data(1)), None);
        assert_eq!(effects.insert(MobEffect::Haste, data(300)), None);
        assert_eq!(effects.get_level(MobEffect::Haste), Some(255), "clamped");
        // the same effect again replaces its data and keeps its place
        assert_eq!(effects.insert(MobEffect::Speed, data(4)), Some(data(1)));
        assert_eq!(effects.len(), 2);
        let order: Vec<_> = effects.iter().map(|(e, d)| (e, d.amplifier)).collect();
        assert_eq!(order, [(MobEffect::Speed, 4), (MobEffect::Haste, 255)]);
        assert!(effects.contains(MobEffect::Speed));
        assert!(!effects.contains(MobEffect::Levitation));
        assert_eq!(effects.get_dig_speed_amplifier(), Some(255));

        assert_eq!(effects.remove(MobEffect::Speed), Some(data(4)));
        assert_eq!(effects.remove(MobEffect::Speed), None);
        assert_eq!(effects.remove(MobEffect::Haste), Some(data(255)));
        assert!(
            effects.is_empty() && effects.0.is_none(),
            "the list is freed"
        );

        effects.insert(MobEffect::Speed, data(0));
        effects.clear();
        assert!(effects.is_empty());
    }
}

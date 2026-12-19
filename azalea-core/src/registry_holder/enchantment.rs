use std::{fmt::Debug, str::FromStr};

use azalea_registry::builtin::EnchantmentEffectComponentKind;
use indexmap::IndexMap;
use simdnbt::{DeserializeError, borrow::NbtCompound};

use crate::registry_holder::components::{
    EffectComponent, EffectComponentTrait, EffectNbtTag, ResolvedEffectComponent,
};

#[derive(Clone, PartialEq)]
pub struct EnchantmentData {
    // TODO: make these two deserializable
    // pub description: TextComponent,
    // pub exclusive_set: HolderSet<Enchantment, ResourceLocation>,
    effects: IndexMap<EnchantmentEffectComponentKind, Vec<EffectComponent>>,
    /// The names of the equipment slot groups (`mainhand`, `armor`, ...) that
    /// the enchantment works in.
    slots: Box<[Box<str>]>,
}

impl EnchantmentData {
    /// The names of the equipment slot groups in which an item with this
    /// enchantment has its effects (the definition's `slots`), as vanilla
    /// names them: `any`, `mainhand`, `offhand`, `hand`, `feet`, `legs`,
    /// `chest`, `head`, `armor` or `body`.
    pub fn slots(&self) -> impl Iterator<Item = &str> {
        self.slots.iter().map(|slot| &**slot)
    }

    /// The components of `T`'s kind, or `None` if the enchantment has none
    /// of that kind.
    pub fn get<T: EffectComponentTrait>(&self) -> Option<Vec<&T>> {
        self.effects
            .get(&T::KIND)?
            .iter()
            .map(EffectComponent::downcast_ref)
            .collect()
    }

    /// Whether the enchantment's definition names `kind`, which is when
    /// [`Self::get_kind`] returns `Some`. A kind without data (like
    /// `prevent_armor_change`) is named with an empty value, so it has no
    /// components and still counts. This allocates nothing.
    pub fn has_kind(&self, kind: EnchantmentEffectComponentKind) -> bool {
        self.effects.contains_key(&kind)
    }

    pub fn get_kind(
        &self,
        kind: EnchantmentEffectComponentKind,
    ) -> Option<Vec<&dyn ResolvedEffectComponent>> {
        self.effects
            .get(&kind)
            .map(|c| c.iter().map(|c| c.as_resolved()).collect())
    }
}

impl simdnbt::Deserialize for EnchantmentData {
    fn from_compound(nbt: NbtCompound) -> Result<Self, DeserializeError> {
        let mut effects: IndexMap<EnchantmentEffectComponentKind, Vec<EffectComponent>> =
            IndexMap::new();

        if let Some(effects_tag) = nbt.compound("effects") {
            for (key, list) in effects_tag.iter() {
                let kind = EnchantmentEffectComponentKind::from_str(&key.to_str())
                    .map_err(|_| DeserializeError::UnknownField(key.to_string()))?;

                let mut components = Vec::new();
                if let Some(tag) = list.compound() {
                    if !tag.is_empty() {
                        let value = EffectComponent::from_effect_nbt_tag_as(
                            kind,
                            EffectNbtTag::Compound(tag),
                        )?;
                        components.push(value);
                    }
                } else {
                    let list = list.list().ok_or_else(|| {
                        DeserializeError::MismatchedFieldType("effects".to_owned())
                    })?;

                    if let Some(tags) = list.compounds() {
                        for tag in tags {
                            let value = EffectComponent::from_effect_nbt_tag_as(
                                kind,
                                EffectNbtTag::Compound(tag),
                            )?;
                            components.push(value);
                        }
                    } else {
                        let value = EffectComponent::from_effect_nbt_tag_as(
                            kind,
                            EffectNbtTag::List(list),
                        )?;
                        components.push(value);
                    }
                }

                effects.insert(kind, components);
            }
        }

        // one name or a list of them
        let slots = match nbt.get("slots") {
            Some(tag) => match (tag.string(), tag.list().and_then(|list| list.strings())) {
                (Some(name), _) => Box::from([name.to_str().into()]),
                (None, Some(names)) => names.iter().map(|name| name.to_str().into()).collect(),
                (None, None) => Box::default(),
            },
            None => Box::default(),
        };

        let value = Self { effects, slots };
        Ok(value)
    }
}

impl Debug for EnchantmentData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnchantmentData")
            .field("effects", &self.effects.keys())
            .field("slots", &self.slots)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_registry::builtin::EnchantmentEffectComponentKind;
    use simdnbt::owned;

    use super::*;
    use crate::registry_holder::components::{PreventArmorChange, TridentSpinAttackStrength};

    fn parse(definition: &owned::NbtCompound) -> EnchantmentData {
        let mut bytes = Vec::new();
        definition.write(&mut bytes);
        let nbt = simdnbt::borrow::read_compound(&mut Cursor::new(&bytes)).unwrap();
        simdnbt::Deserialize::from_compound((&nbt).into()).unwrap()
    }

    fn definition(effects: Vec<(&str, owned::NbtTag)>) -> owned::NbtCompound {
        let mut effects_tag = owned::NbtCompound::new();
        for (name, value) in effects {
            effects_tag.insert(name, value);
        }
        let mut definition = owned::NbtCompound::new();
        definition.insert("effects", effects_tag);
        definition.insert("slots", "armor");
        definition
    }

    /// An effect list entry is two words whatever the kind.
    #[test]
    fn an_effect_component_is_a_tag_and_a_pointer() {
        assert_eq!(
            size_of::<EffectComponent>(),
            2 * size_of::<usize>(),
            "each kind is boxed"
        );
    }

    #[test]
    fn components_are_found_by_their_kind_and_type() {
        let mut spin = owned::NbtCompound::new();
        spin.insert("type", "minecraft:add");
        spin.insert("value", 1.5_f32);
        let riptide = parse(&definition(vec![
            ("minecraft:trident_spin_attack_strength", spin.into()),
            // a kind without data is named with an empty value
            (
                "minecraft:prevent_armor_change",
                owned::NbtCompound::new().into(),
            ),
        ]));

        assert_eq!(
            riptide.get::<TridentSpinAttackStrength>().map(|c| c.len()),
            Some(1)
        );
        assert_eq!(
            riptide
                .get_kind(EnchantmentEffectComponentKind::TridentSpinAttackStrength)
                .map(|c| c.len()),
            Some(1)
        );
        // named, with no component
        assert!(riptide.has_kind(EnchantmentEffectComponentKind::PreventArmorChange));
        assert_eq!(
            riptide.get::<PreventArmorChange>().map(|c| c.len()),
            Some(0)
        );
        // not named
        assert!(!riptide.has_kind(EnchantmentEffectComponentKind::Damage));
        assert!(
            riptide
                .get_kind(EnchantmentEffectComponentKind::Damage)
                .is_none()
        );
        assert_eq!(riptide.slots().collect::<Vec<_>>(), ["armor"]);

        // a copy is equal and owns its components
        let copy = riptide.clone();
        drop(riptide);
        assert_eq!(copy, copy.clone());
        assert_eq!(
            copy.get::<TridentSpinAttackStrength>().map(|c| c.len()),
            Some(1)
        );
    }
}

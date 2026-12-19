//! The data sent to the client in the `ClientboundRegistryDataPacket`.
//!
//! This module contains the structures used to represent the registry
//! sent to the client upon login. This contains a lot of information about
//! the game, including the types of chat messages, dimensions, and
//! biomes.

pub mod block_predicate;
pub mod block_state_provider;
pub mod components;
pub mod dimension_type;
pub mod enchantment;
pub mod entity_effect;
pub mod float_provider;
pub mod value;

use std::{collections::HashMap, io::Cursor, sync::Arc};

use azalea_registry::identifier::Identifier;
use indexmap::IndexMap;
use simdnbt::{DeserializeError, FromNbtTag, borrow, owned::NbtCompound};
use thiserror::Error;
use tracing::error;

use crate::decode_errors::{DecodeErrorKind, record_decode_error};

/// The base of the registry.
///
/// This is the registry that is sent to the client upon login.
///
/// Note that `azalea-client` stores registries per-world rather than
/// per-client like you might expect. This is an optimization for swarms to
/// reduce memory usage, since registries are expected to be the same for every
/// client in a world.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegistryHolder {
    // if you add new fields here, don't forget to also update
    // `RegistryHolder::append`, `protocol_id_to_identifier`, and
    // `define_default_deserializes_to!` in `data_registry.rs`.
    #[rustfmt::skip] // allow empty line

    /// Attributes about the dimension.
    pub dimension_type: RegistryType<dimension_type::DimensionKindElement>,

    pub enchantment: RegistryType<enchantment::EnchantmentData>,

    /// Registries that we haven't implemented deserializable types for.
    ///
    /// You can still access these just fine, but they'll be NBT instead of
    /// nicer structs.
    pub extra: HashMap<Identifier, RegistryType<NbtCompound>>,
}

macro_rules! registry_holder {
    ($($registry:ident),* $(,)?) => {
        impl RegistryHolder {
            /// Add the entries of one registry data packet to the registry
            /// `id`, in the order they were sent.
            pub fn append(
                &mut self,
                id: &Identifier,
                entries: &[(Identifier, Option<NbtCompound>)],
            ) {

                if id.namespace() == "minecraft" {
                    match id.path() {
                        $(
                            stringify!($registry) => {
                                return self.$registry.append_nbt(id, entries);
                            }
                        )*
                        _ => {}
                    }
                }

                // kept as NBT, so the entries are taken as they are
                self.extra
                    .entry(id.clone())
                    .or_default()
                    .append_compounds(id, entries);
            }

            /// Take the registries of `other`. A registry that `other` has
            /// replaces the one here whole (the place of an entry is its
            /// protocol id, so entries of two registries can't be mixed).
            /// A registry that `other` doesn't have is kept.
            pub fn extend(&mut self, other: RegistryHolder) {
                $(
                    // a typed registry is always there: empty means `other`
                    // never got it, and taking that would drop ours
                    if !other.$registry.map.is_empty() {
                        self.$registry = other.$registry;
                    }
                )*
                self.extra.extend(other.extra);
            }

            /// Give the registries `this` (a world's) what `other` (a
            /// client's, from its configuration) has: [`Self::extend`],
            /// without a copy when there is nothing to take.
            ///
            /// The clients of one server get the same registries. A world
            /// that already has them keeps its own `Arc`, so every world
            /// and client of the server ends up sharing one copy.
            pub fn adopt(this: &mut Arc<Self>, other: &Arc<Self>) {
                if Arc::ptr_eq(this, other) || **this == **other {
                    return;
                }
                Arc::make_mut(this).extend(RegistryHolder::clone(other));
            }

            /// Convert a protocol ID for a registry key (like the protocol_id for
            /// something that implements `DataRegistry`) and convert it to its string
            /// name.
            pub fn protocol_id_to_identifier(
                &self,
                registry: Identifier,
                protocol_id: u32,
            ) -> Option<&Identifier> {
                let index = protocol_id as usize;

                if registry.namespace() == "minecraft" {
                    match registry.path() {
                        $(
                            stringify!($registry) => {
                                return self.$registry.map.get_index(index).map(|(k, _)| k);
                            }
                        )*
                        _ => {}
                    }
                }

                self.extra
                    .get(&registry)
                    .and_then(|r| r.map.get_index(index))
                    .map(|(k, _)| k)
            }
        }
    };
}

registry_holder!(dimension_type, enchantment);

fn nbt_to_serializable_type<T: simdnbt::Deserialize>(
    value: &NbtCompound,
) -> Result<T, NbtToSerializableTypeError> {
    // convert the value to T
    let mut nbt_bytes = Vec::new();
    value.write(&mut nbt_bytes);
    let nbt_borrow_compound = simdnbt::borrow::read_compound(&mut Cursor::new(&nbt_bytes))?;
    T::from_compound((&nbt_borrow_compound).into()).map_err(Into::into)
}

#[derive(Debug, Error)]
enum NbtToSerializableTypeError {
    #[error(transparent)]
    NbtError(#[from] simdnbt::Error),
    #[error(transparent)]
    DeserializeError(#[from] simdnbt::DeserializeError),
}

/// A collection of values for a certain type of registry data.
///
/// The protocol id of an entry is its index in `map`, so every entry the
/// server sent has a place here, in the order it was sent. An entry that
/// can't be used is kept as `None` (a placeholder, counted as a decode
/// error): leaving it out would give every later entry the protocol id of the
/// one before it. That is an entry whose data couldn't be parsed, was outside
/// its bounds ([`RegistryEntryBounds`]), or wasn't sent.
#[derive(Clone, Debug)]
pub struct RegistryType<T: simdnbt::Deserialize> {
    pub map: IndexMap<Identifier, Option<T>>,
}

impl<T: simdnbt::Deserialize + PartialEq> PartialEq for RegistryType<T> {
    /// The same entries in the same order. The order is the protocol ids,
    /// so it counts (an `IndexMap` alone compares without it).
    fn eq(&self, other: &Self) -> bool {
        self.map.len() == other.map.len() && self.map.iter().eq(other.map.iter())
    }
}

impl<T: simdnbt::Deserialize> RegistryType<T> {
    /// The parsed entry with this key, or `None` if there's no such entry or
    /// it's a placeholder for data that couldn't be parsed.
    pub fn get(&self, key: &Identifier) -> Option<&T> {
        self.map.get(key).and_then(Option::as_ref)
    }

    /// The key and parsed entry at this protocol id, or `None` if there's no
    /// such entry or it's a placeholder for data that couldn't be parsed.
    pub fn get_index(&self, protocol_id: usize) -> Option<(&Identifier, &T)> {
        self.map
            .get_index(protocol_id)
            .and_then(|(k, v)| v.as_ref().map(|v| (k, v)))
    }
}

impl<T: simdnbt::Deserialize> Default for RegistryType<T> {
    fn default() -> Self {
        Self {
            map: IndexMap::new(),
        }
    }
}

/// Bounds a registry entry must be within before it's used, as vanilla's
/// codec for it checks them. An entry outside them is stored as a placeholder
/// (so later entries keep their protocol ids) and no lookup resolves it.
pub trait RegistryEntryBounds {
    /// Why the entry is outside its bounds, or `None` if it's within them.
    fn out_of_bounds(&self) -> Option<String> {
        None
    }
    /// The decode error counter kind for an entry outside its bounds.
    fn out_of_bounds_kind() -> DecodeErrorKind {
        DecodeErrorKind::Registry
    }
}
impl RegistryEntryBounds for NbtCompound {}
impl RegistryEntryBounds for enchantment::EnchantmentData {}

impl<T: simdnbt::Deserialize> RegistryType<T> {
    /// An entry the server sent no data for: it expects us to read the
    /// entry from a data pack we both know, and we never tell it that we
    /// know one. The entry keeps its place, so the entries after it keep
    /// their protocol ids, and the data we may already have. It is counted
    /// as a decode error.
    fn append_without_data(&mut self, id: &Identifier, key: &Identifier) {
        error!("No data for {id} entry {key}");
        record_decode_error(DecodeErrorKind::Registry);
        self.map.entry(key.clone()).or_insert(None);
    }
}

impl<T: simdnbt::Deserialize + RegistryEntryBounds> RegistryType<T> {
    fn append_nbt(&mut self, id: &Identifier, entries: &[(Identifier, Option<NbtCompound>)]) {
        for (key, value) in entries {
            let Some(value) = value else {
                self.append_without_data(id, key);
                continue;
            };
            // an entry that can't be used is a placeholder: it has its
            // protocol id (and key) but no lookup resolves it
            let entry = match nbt_to_serializable_type::<T>(value) {
                Ok(parsed) => {
                    if let Some(reason) = parsed.out_of_bounds() {
                        error!("Rejecting {id} entry {key}: {reason}");
                        // decode error hook: nothing may be sized from an
                        // entry outside vanilla's bounds
                        record_decode_error(T::out_of_bounds_kind());
                        None
                    } else {
                        Some(parsed)
                    }
                }
                Err(err) => {
                    error!("Error deserializing {id} entry {key}: {err:?}\n{value:?}");
                    // decode error hook: the entry failed to parse
                    record_decode_error(DecodeErrorKind::Registry);
                    None
                }
            };
            self.map.insert(key.clone(), entry);
        }
    }
}

impl RegistryType<NbtCompound> {
    /// [`Self::append_nbt`] for a registry that is kept as NBT. The entry is
    /// the compound that was sent, so it isn't written out and parsed again.
    fn append_compounds(&mut self, id: &Identifier, entries: &[(Identifier, Option<NbtCompound>)]) {
        for (key, value) in entries {
            match value {
                Some(value) => {
                    self.map.insert(key.clone(), Some(value.clone()));
                }
                None => self.append_without_data(id, key),
            }
        }
    }
}

pub trait RegistryDeserializesTo: simdnbt::Deserialize {
    fn get_for_registry<'a>(
        registries: &'a RegistryHolder,
        registry_name: &'static str,
        protocol_id: u32,
    ) -> Option<(&'a Identifier, &'a Self)>;
}

impl RegistryDeserializesTo for NbtCompound {
    fn get_for_registry<'a>(
        registries: &'a RegistryHolder,
        registry_name: &'static str,
        protocol_id: u32,
    ) -> Option<(&'a Identifier, &'a Self)> {
        registries
            .extra
            .get(&Identifier::new(registry_name))?
            .get_index(protocol_id as usize)
    }
}
impl RegistryDeserializesTo for dimension_type::DimensionKindElement {
    fn get_for_registry<'a>(
        registries: &'a RegistryHolder,
        registry_name: &'static str,
        protocol_id: u32,
    ) -> Option<(&'a Identifier, &'a Self)> {
        // it would return an entry from the wrong registry
        debug_assert!(
            registry_name == "dimension_type",
            "called RegistryDeserializesTo::get_for_registry with the wrong registry: {registry_name}"
        );
        registries
            .dimension_type
            .get_index(protocol_id as usize)
            // `append_nbt` stores a dimension type outside vanilla's bounds
            // as a placeholder. `map` is public though, and nothing may be
            // sized from one that was put there directly.
            .filter(|(_, d)| d.out_of_bounds().is_none())
    }
}
impl RegistryDeserializesTo for enchantment::EnchantmentData {
    fn get_for_registry<'a>(
        registries: &'a RegistryHolder,
        registry_name: &'static str,
        protocol_id: u32,
    ) -> Option<(&'a Identifier, &'a Self)> {
        // it would return an entry from the wrong registry
        debug_assert!(
            registry_name == "enchantment",
            "called RegistryDeserializesTo::get_for_registry with the wrong registry: {registry_name}"
        );
        registries.enchantment.get_index(protocol_id as usize)
    }
}

pub fn get_in_compound<T: FromNbtTag>(
    compound: &borrow::NbtCompound,
    key: &str,
) -> Result<T, DeserializeError> {
    let value = compound.get(key).ok_or(DeserializeError::MissingField)?;
    T::from_nbt_tag(value).ok_or(DeserializeError::MissingField)
}

// strict registries need every field of a dimension type, which these
// tests leave out
#[cfg(all(test, not(feature = "strict_registry")))]
mod tests {
    use simdnbt::owned::NbtCompound;

    use super::*;
    use crate::decode_errors::decode_errors;

    fn dimension(height: i32, min_y: i32, logical_height: i32) -> NbtCompound {
        let mut c = NbtCompound::new();
        c.insert("height", height);
        c.insert("min_y", min_y);
        c.insert("logical_height", logical_height);
        c
    }

    #[test]
    fn out_of_bounds_dimension_type_is_counted_and_never_resolved() {
        let mut registries = RegistryHolder::default();
        let before = decode_errors();
        registries.append(
            &Identifier::new("minecraft:dimension_type"),
            &[
                (Identifier::new("a:ok"), Some(dimension(384, -64, 384))),
                // 4080 is over the 4064 maximum
                (Identifier::new("a:tall"), Some(dimension(4080, -2032, 0))),
                (Identifier::new("a:also_ok"), Some(dimension(256, 0, 128))),
            ],
        );
        assert!(decode_errors().dimension_type > before.dimension_type);
        let get = |id| {
            <dimension_type::DimensionKindElement as RegistryDeserializesTo>::get_for_registry(
                &registries,
                "dimension_type",
                id,
            )
            .map(|(k, _)| k.to_string())
        };
        assert_eq!(get(0).as_deref(), Some("a:ok"));
        assert_eq!(get(1), None);
        // the entry after the rejected one keeps its protocol id
        assert_eq!(get(2).as_deref(), Some("a:also_ok"));
        // it is a placeholder: the lookups that don't go through
        // `get_for_registry` don't resolve it either
        let tall = Identifier::new("a:tall");
        assert_eq!(registries.dimension_type.map.len(), 3);
        assert!(registries.dimension_type.get(&tall).is_none());
        assert!(registries.dimension_type.get_index(1).is_none());
        assert_eq!(
            registries.protocol_id_to_identifier(Identifier::new("minecraft:dimension_type"), 1),
            Some(&tall)
        );
    }

    /// An entry sent without data used to be removed (`shift_remove`), which
    /// gave every entry after it the protocol id of the one before.
    #[test]
    fn entry_without_data_keeps_its_place_and_the_data_we_have() {
        let dimension_type = || Identifier::new("minecraft:dimension_type");
        let mut registries = RegistryHolder::default();
        let before = decode_errors();
        registries.append(
            &dimension_type(),
            &[
                (Identifier::new("a:first"), Some(dimension(384, -64, 384))),
                (Identifier::new("a:no_data"), None),
                (Identifier::new("a:last"), Some(dimension(256, 0, 128))),
            ],
        );
        assert!(decode_errors().registry > before.registry);
        let keys = |registries: &RegistryHolder| {
            (0..4)
                .map(|id| {
                    registries
                        .protocol_id_to_identifier(dimension_type(), id)
                        .map(|k| k.to_string())
                })
                .collect::<Vec<_>>()
        };
        let all = [Some("a:first"), Some("a:no_data"), Some("a:last"), None]
            .map(|k| k.map(str::to_owned));
        assert_eq!(keys(&registries), all);
        assert!(registries.dimension_type.get_index(1).is_none());
        assert_eq!(
            registries
                .dimension_type
                .get_index(2)
                .map(|(_, d)| d.height),
            Some(256)
        );

        // sent again without data: the entries we have stay, where they are
        registries.append(
            &dimension_type(),
            &[
                (Identifier::new("a:first"), None),
                (Identifier::new("a:last"), None),
            ],
        );
        assert_eq!(keys(&registries), all);
        assert_eq!(
            registries
                .dimension_type
                .get_index(0)
                .map(|(_, d)| d.height),
            Some(384)
        );
        assert_eq!(
            registries
                .dimension_type
                .get_index(2)
                .map(|(_, d)| d.height),
            Some(256)
        );

        // a registry without a typed form does the same
        let chat_type = || Identifier::new("minecraft:chat_type");
        registries.append(
            &chat_type(),
            &[
                (Identifier::new("a:x"), None),
                (Identifier::new("a:y"), Some(NbtCompound::new())),
            ],
        );
        assert_eq!(
            registries.protocol_id_to_identifier(chat_type(), 1),
            Some(&Identifier::new("a:y"))
        );
        assert_eq!(registries.extra[&chat_type()].map.len(), 2);
    }

    /// `extend` used to assign the typed registries, so a holder that never
    /// got one emptied ours.
    #[test]
    fn extend_keeps_the_registries_the_other_holder_does_not_have() {
        let dimension_type = || Identifier::new("minecraft:dimension_type");
        let chat_type = || Identifier::new("minecraft:chat_type");
        let banner = || Identifier::new("minecraft:banner_pattern");
        let mut ours = RegistryHolder::default();
        ours.append(
            &dimension_type(),
            &[
                (Identifier::new("a:old_0"), Some(dimension(384, -64, 384))),
                (Identifier::new("a:old_1"), Some(dimension(256, 0, 256))),
            ],
        );
        ours.append(
            &chat_type(),
            &[(Identifier::new("a:chat"), Some(NbtCompound::new()))],
        );

        // only an untyped registry
        let mut other = RegistryHolder::default();
        other.append(
            &banner(),
            &[(Identifier::new("a:banner"), Some(NbtCompound::new()))],
        );
        ours.extend(other);
        assert_eq!(ours.dimension_type.map.len(), 2);
        assert_eq!(
            ours.protocol_id_to_identifier(dimension_type(), 1),
            Some(&Identifier::new("a:old_1"))
        );
        assert_eq!(ours.extra.len(), 2);
        assert!(ours.extra.contains_key(&chat_type()));
        assert!(ours.extra.contains_key(&banner()));

        // a registry the other holder has replaces ours whole: its order is
        // its protocol ids
        let mut other = RegistryHolder::default();
        other.append(
            &dimension_type(),
            &[
                (Identifier::new("a:old_1"), Some(dimension(128, 0, 128))),
                (Identifier::new("a:new"), Some(dimension(64, 0, 64))),
            ],
        );
        ours.extend(other);
        let heights = (0..3)
            .map(|id| {
                ours.dimension_type
                    .get_index(id)
                    .map(|(k, d)| (k.to_string(), d.height))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            heights,
            [
                Some(("a:old_1".to_owned(), 128)),
                Some(("a:new".to_owned(), 64)),
                None
            ]
        );
        assert_eq!(ours.extra.len(), 2);
    }

    // a dimension type without `min_y` fails to parse in either mode
    #[test]
    fn unparsable_entry_keeps_a_placeholder_so_later_ids_stay_aligned() {
        let mut broken = NbtCompound::new();
        broken.insert("height", 384);
        let mut registries = RegistryHolder::default();
        let before = decode_errors();
        registries.append(
            &Identifier::new("minecraft:dimension_type"),
            &[
                (Identifier::new("a:ok"), Some(dimension(384, -64, 384))),
                (Identifier::new("a:broken"), Some(broken)),
                (Identifier::new("a:also_ok"), Some(dimension(256, 0, 128))),
            ],
        );
        assert!(decode_errors().registry > before.registry);
        assert_eq!(registries.dimension_type.map.len(), 3);
        let get = |id| {
            <dimension_type::DimensionKindElement as RegistryDeserializesTo>::get_for_registry(
                &registries,
                "dimension_type",
                id,
            )
            .map(|(k, d)| (k.to_string(), d.height))
        };
        assert_eq!(get(0), Some(("a:ok".to_owned(), 384)));
        // the placeholder has its id (and key) but never resolves
        assert_eq!(get(1), None);
        assert_eq!(
            registries
                .protocol_id_to_identifier(Identifier::new("minecraft:dimension_type"), 1)
                .map(|k| k.to_string())
                .as_deref(),
            Some("a:broken")
        );
        // without the placeholder this would be None and id 1 would be
        // a:also_ok
        assert_eq!(get(2), Some(("a:also_ok".to_owned(), 256)));
    }

    /// A registry that is kept as NBT holds the compounds as they were
    /// sent, the same as writing them out and reading them back gave.
    #[test]
    fn an_untyped_registry_keeps_the_compounds_as_sent() {
        let mut nested = NbtCompound::new();
        nested.insert("asset_id", "minecraft:creeper");
        nested.insert("weight", 3_i32);
        nested.insert("scale", 0.5_f32);
        nested.insert("ids", simdnbt::owned::NbtTag::LongArray(vec![1, 2, 3]));
        let mut value = NbtCompound::new();
        value.insert("pattern", nested);
        value.insert("translation_key", "block.minecraft.banner.creeper");

        let id = Identifier::new("minecraft:banner_pattern");
        let mut registries = RegistryHolder::default();
        let before = decode_errors();
        registries.append(
            &id,
            &[
                (Identifier::new("a:creeper"), Some(value.clone())),
                (Identifier::new("a:no_data"), None),
                (Identifier::new("a:empty"), Some(NbtCompound::new())),
            ],
        );
        assert!(
            decode_errors().registry > before.registry,
            "the missing one"
        );
        let registry = &registries.extra[&id];
        assert_eq!(registry.get_index(0).map(|(_, v)| v), Some(&value));
        assert_eq!(
            Some(&nbt_to_serializable_type::<NbtCompound>(&value).unwrap()),
            registry.get_index(0).map(|(_, v)| v)
        );
        // the placeholder keeps its place
        assert_eq!(registry.map.len(), 3);
        assert!(registry.get_index(1).is_none());
        assert_eq!(
            registry.get_index(2).map(|(k, v)| (k.to_string(), v)),
            Some(("a:empty".to_owned(), &NbtCompound::new()))
        );
    }

    /// The order of a registry is its protocol ids, so two registries with
    /// the same entries in another order are not the same.
    #[test]
    fn registries_compare_with_their_order() {
        let id = Identifier::new("minecraft:dimension_type");
        let a = (Identifier::new("a:a"), Some(dimension(384, -64, 384)));
        let b = (Identifier::new("a:b"), Some(dimension(256, 0, 256)));
        let holder = |entries: &[_]| {
            let mut registries = RegistryHolder::default();
            registries.append(&id, entries);
            registries
        };
        assert_eq!(
            holder(&[a.clone(), b.clone()]),
            holder(&[a.clone(), b.clone()])
        );
        assert_ne!(
            holder(&[a.clone(), b.clone()]),
            holder(&[b.clone(), a.clone()])
        );
        assert_ne!(holder(&[a.clone(), b]), holder(&[a]));
    }

    /// A world takes a client's registries without a copy when it has them
    /// already, and keeps its own `Arc` then, so the worlds and clients of
    /// one server share one copy.
    #[test]
    fn adopting_the_same_registries_copies_nothing() {
        let id = Identifier::new("minecraft:dimension_type");
        let made = |height| {
            let mut registries = RegistryHolder::default();
            registries.append(
                &id,
                &[(Identifier::new("a:a"), Some(dimension(height, 0, height)))],
            );
            Arc::new(registries)
        };
        let world_before = made(384);
        let mut world = Arc::clone(&world_before);

        // the same `Arc`, and the same content from another client
        RegistryHolder::adopt(&mut world, &Arc::clone(&world_before));
        assert!(Arc::ptr_eq(&world, &world_before));
        RegistryHolder::adopt(&mut world, &made(384));
        assert!(Arc::ptr_eq(&world, &world_before));

        // other content is taken, and the registries that another world
        // still shares are left as they were
        let other = made(256);
        RegistryHolder::adopt(&mut world, &other);
        assert!(!Arc::ptr_eq(&world, &world_before));
        assert_eq!(world, other);
        assert_eq!(world_before, made(384));
    }
}

#![doc = include_str!("../README.md")]

mod behavior;
pub mod block_state;
pub mod fluid_state;
mod generated;
mod range;

use core::fmt::Debug;
use std::{any::Any, collections::HashMap, str::FromStr};

use azalea_registry::builtin::BlockKind;
pub use behavior::BlockBehavior;
// re-exported for convenience
pub use block_state::BlockState;
pub use generated::{blocks, properties};
pub use range::BlockStates;

/// A trait that's implemented on block structs.
///
/// See the [azalea_block documentation](crate) for details.
pub trait BlockTrait: Debug + Any + Send + Sync {
    /// Convert the block struct to a boxed trait object.
    #[must_use]
    fn boxed(&self) -> Box<dyn BlockTrait>;

    /// Get the [`BlockBehavior`] of this block.
    #[must_use]
    fn behavior(&self) -> BlockBehavior;

    /// Get the Minecraft string ID for this block.
    ///
    /// For example, `stone` or `grass_block`.
    #[must_use]
    fn id(&self) -> &'static str;

    /// Convert the block struct to a [`BlockState`].
    ///
    /// This is a lossless conversion, as [`BlockState`] also contains state
    /// data.
    #[must_use]
    fn as_block_state(&self) -> BlockState;

    /// Convert the block struct to a [`BlockKind`].
    ///
    /// This is a lossy conversion, as [`BlockKind`] doesn't contain any state
    /// data.
    #[must_use]
    fn as_block_kind(&self) -> BlockKind;

    #[deprecated = "renamed to as_block_kind"]
    #[doc(hidden)]
    fn as_registry_block(&self) -> BlockKind {
        self.as_block_kind()
    }

    /// Returns a map of property names on this block to their values as
    /// strings.
    ///
    /// Consider using [`Self::get_property`] if you only need a single
    /// property.
    #[must_use]
    fn property_map(&self) -> HashMap<&'static str, &'static str>;

    /// Get a property's value as a string by its name, or `None` if the block
    /// has no property with that name.
    ///
    /// To get all properties, you may use [`Self::property_map`].
    ///
    /// To set a property, use [`Self::set_property`].
    #[must_use]
    fn get_property(&self, name: &str) -> Option<&'static str>;

    /// Update a property on this block, with the name and value being strings.
    ///
    /// Returns `Ok(())`, if the property name and value are valid, otherwise it
    /// returns `Err(InvalidPropertyError)`.
    ///
    /// To get a property, use [`Self::get_property`].
    fn set_property(&mut self, name: &str, new_value: &str) -> Result<(), InvalidPropertyError>;
}

#[derive(Debug)]
pub struct InvalidPropertyError;

impl dyn BlockTrait {
    pub fn downcast_ref<T: BlockTrait>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref::<T>()
    }
}

pub trait Property: FromStr {
    type Value;

    fn try_from_block_state(state: BlockState) -> Option<Self::Value>;

    /// Convert the value of the property to a string, like "x" or "true".
    fn to_static_str(&self) -> &'static str;
}

#[cfg(test)]
mod tests {
    use azalea_registry::{Registry, builtin::BlockKind};

    use crate::{BlockBehavior, BlockState, BlockStates, BlockTrait};

    /// 64-bit FNV-1a, so that the snapshot checksums below don't depend on
    /// the hasher of the standard library.
    struct Fnv1a(u64);
    impl Fnv1a {
        fn new() -> Self {
            Self(0xcbf2_9ce4_8422_2325)
        }
        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 ^= u64::from(byte);
                self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }

    /// Every field of a behavior, with the bits of the floats so that the
    /// comparisons are exact.
    fn behavior_bytes(behavior: BlockBehavior) -> [u8; 18] {
        let mut bytes = [0; 18];
        bytes[..4].copy_from_slice(&behavior.friction.to_bits().to_le_bytes());
        bytes[4..8].copy_from_slice(&behavior.jump_factor.to_bits().to_le_bytes());
        bytes[8..12].copy_from_slice(&behavior.destroy_time.to_bits().to_le_bytes());
        bytes[12..16].copy_from_slice(&behavior.explosion_resistance.to_bits().to_le_bytes());
        bytes[16] = u8::from(behavior.requires_correct_tool_for_drops);
        bytes[17] = behavior.force_solid.map_or(2, u8::from);
        bytes
    }

    fn all_states() -> impl Iterator<Item = BlockState> {
        (0..=BlockState::MAX_STATE).map(|id| BlockState::try_from(id).unwrap())
    }

    fn all_kinds() -> impl Iterator<Item = BlockKind> {
        (0..).map_while(BlockKind::from_u32)
    }

    /// Compares the lookups with checksums of what they returned for every
    /// block state and block kind of 1.21.4 before they were changed to use
    /// compact tables.
    ///
    /// The tests below compare the tables with the block structs instead,
    /// but they can't tell which property a value belongs to, and they
    /// wouldn't notice a mistake that the tables and the structs share.
    ///
    /// The checksums have to be replaced if the blocks are ever regenerated
    /// for another version of the game.
    #[test]
    fn lookups_match_snapshot() {
        let mut kinds = Fnv1a::new();
        let mut behaviors = Fnv1a::new();
        let mut properties = Fnv1a::new();
        for state in all_states() {
            kinds.write(&(state.as_block_kind() as u32).to_le_bytes());

            behaviors.write(&behavior_bytes(state.to_trait().behavior()));

            crate::properties::for_each_property(state, |name, value| {
                properties.write(name.as_bytes());
                properties.write(&[u8::from(value.is_some())]);
                properties.write(value.unwrap_or_default().as_bytes());
                properties.write(&[0xff]);
            });
        }
        let mut kind_states = Fnv1a::new();
        for kind in all_kinds() {
            kind_states.write(&BlockState::from(kind).id().to_le_bytes());
            for state in BlockStates::from(kind) {
                kind_states.write(&state.id().to_le_bytes());
            }
            kind_states.write(&[0xff, 0xff]);
        }

        assert_eq!(BlockState::MAX_STATE, 27865);
        assert_eq!(all_kinds().count(), 1095);
        assert_eq!(kinds.0, 0xbab7_4891_3a83_b8dd, "{:#x}", kinds.0);
        assert_eq!(behaviors.0, 0x86ab_a998_8c3d_657c, "{:#x}", behaviors.0);
        assert_eq!(properties.0, 0x829b_b2a9_100a_9aa4, "{:#x}", properties.0);
        assert_eq!(kind_states.0, 0x076f_f0a4_f981_2039, "{:#x}", kind_states.0);
    }

    #[test]
    fn block_kind_matches_block_struct() {
        for state in all_states() {
            assert_eq!(state.as_block_kind(), state.to_trait().as_block_kind());
        }
    }

    /// The table of behaviors has what the block structs build when they're
    /// asked for their behavior.
    #[test]
    fn behavior_matches_block_struct() {
        for state in all_states() {
            assert_eq!(
                behavior_bytes(state.behavior()),
                behavior_bytes(state.to_trait().behavior()),
                "{state:?}"
            );
        }
        for kind in all_kinds() {
            assert_eq!(
                behavior_bytes(BlockBehavior::for_kind(kind)),
                behavior_bytes(Box::<dyn BlockTrait>::from(kind).behavior()),
                "{kind:?}"
            );
        }
    }

    /// The properties that the typed getters find in a block state are the
    /// ones in the fields of its block struct.
    #[test]
    fn properties_match_block_struct() {
        for state in all_states() {
            let mut from_getters = Vec::new();
            crate::properties::for_each_property(state, |_, value| from_getters.extend(value));
            from_getters.sort_unstable();

            let mut from_struct = state
                .to_trait()
                .property_map()
                .into_values()
                .collect::<Vec<_>>();
            from_struct.sort_unstable();

            assert_eq!(from_getters, from_struct, "{state:?}");
        }
    }

    #[test]
    fn states_of_kind_match_block_structs() {
        let mut states_by_kind = vec![Vec::new(); all_kinds().count()];
        for state in all_states() {
            states_by_kind[state.to_trait().as_block_kind() as usize].push(state);
        }

        for kind in all_kinds() {
            let states = &states_by_kind[kind as usize];
            assert_eq!(
                &BlockStates::from(kind).into_iter().collect::<Vec<_>>(),
                states,
                "{kind:?}"
            );
            // the set of a list of kinds is built without the set of each
            assert_eq!(
                &BlockStates::from([kind]).into_iter().collect::<Vec<_>>(),
                states,
                "{kind:?}"
            );
        }

        let every_kind = all_kinds().collect::<Vec<_>>();
        assert!(
            BlockStates::from(&every_kind[..])
                .into_iter()
                .eq(all_states())
        );
    }

    #[test]
    fn counts_as_air_matches_block_kind() {
        for state in all_states() {
            assert_eq!(
                state.counts_as_air(),
                matches!(
                    state.to_trait().as_block_kind(),
                    BlockKind::Air | BlockKind::CaveAir | BlockKind::VoidAir
                ),
                "{state:?}"
            );
        }
    }

    #[test]
    pub fn roundtrip_block_state() {
        let block = crate::blocks::OakTrapdoor {
            facing: crate::properties::FacingCardinal::East,
            half: crate::properties::TopBottom::Bottom,
            open: true,
            powered: false,
            waterlogged: false,
        };
        let block_state = block.as_block_state();
        let block_from_state = *block_state
            .downcast_ref::<crate::blocks::OakTrapdoor>()
            .unwrap();
        assert_eq!(block, block_from_state);
    }

    #[test]
    pub fn test_property_map() {
        let block = crate::blocks::OakTrapdoor {
            facing: crate::properties::FacingCardinal::East,
            half: crate::properties::TopBottom::Bottom,
            open: true,
            powered: false,
            waterlogged: false,
        };

        let property_map = block.property_map();

        assert_eq!(property_map.len(), 5);
        assert_eq!(property_map.get("facing"), Some(&"east"));
        assert_eq!(property_map.get("half"), Some(&"bottom"));
        assert_eq!(property_map.get("open"), Some(&"true"));
        assert_eq!(property_map.get("powered"), Some(&"false"));
        assert_eq!(property_map.get("waterlogged"), Some(&"false"));
    }

    #[test]
    pub fn test_integer_properties() {
        // Test with oak sapling that has an integer-like stage property
        let sapling_stage_0 = crate::blocks::OakSapling {
            stage: crate::properties::Stage::_0,
        };

        let sapling_stage_1 = crate::blocks::OakSapling {
            stage: crate::properties::Stage::_1,
        };

        // Test stage 0
        let properties_0 = sapling_stage_0.property_map();
        assert_eq!(properties_0.len(), 1);
        assert_eq!(properties_0.get("stage"), Some(&"0"));
        assert_eq!(sapling_stage_0.get_property("stage"), Some("0"));

        // Test stage 1
        let properties_1 = sapling_stage_1.property_map();
        assert_eq!(properties_1.len(), 1);
        assert_eq!(properties_1.get("stage"), Some(&"1"));
        assert_eq!(sapling_stage_1.get_property("stage"), Some("1"));

        // Test non-existent property
        assert_eq!(sapling_stage_0.get_property("nonexistent"), None);
    }
}

use azalea_registry::builtin::BlockKind;

use crate::block_state::{BlockState, BlockStateIntegerRepr};

#[derive(Clone, Debug)]
pub struct FluidState {
    pub kind: FluidKind,
    /// 0 = empty, 8 = full, 9 = max.
    ///
    /// 9 is meant to be used when there's another fluid block of the same type
    /// above it, but it's usually unused by this struct.
    ///
    /// This is different from [`crate::blocks::Water::level`], which is
    /// basically the opposite (0 = full, 8 = empty). You can convert between
    /// the two representations with [`to_or_from_legacy_fluid_level`].
    pub amount: u8,

    /// Whether this fluid is at the max level and there's another fluid of the
    /// same type above it.
    pub falling: bool,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FluidKind {
    #[default]
    Empty,
    Water,
    Lava,
}
impl FluidState {
    pub fn new_source_block(kind: FluidKind, falling: bool) -> Self {
        Self {
            kind,
            amount: 8,
            falling,
        }
    }

    /// A floating point number in between 0 and 1 representing the height (as a
    /// percentage of a full block) of the fluid.
    pub fn height(&self) -> f32 {
        self.amount as f32 / 9.
    }
    /// The height of this fluid in a block that has `above` in the block over
    /// it (vanilla's `FluidState.getHeight(level, pos)`): under more of the
    /// same fluid it fills its block, otherwise it's [`Self::height`].
    pub fn height_below(&self, above: &FluidState) -> f32 {
        if !self.is_empty() && self.kind == above.kind && !above.is_empty() {
            1.
        } else {
            self.height()
        }
    }
    pub fn is_empty(&self) -> bool {
        self.amount == 0
    }

    pub fn affects_flow(&self, other: &FluidState) -> bool {
        other.amount == 0 || self.is_same_kind(other)
    }

    pub fn is_same_kind(&self, other: &FluidState) -> bool {
        (other.kind == self.kind) || (self.amount == 0 && other.amount == 0)
    }
}

impl Default for FluidState {
    fn default() -> Self {
        Self {
            kind: FluidKind::Empty,
            amount: 0,
            falling: false,
        }
    }
}

impl From<BlockState> for FluidState {
    fn from(state: BlockState) -> Self {
        // note that 8 here might be treated as 9 in some cases if there's
        // another fluid block of the same type above it

        if state
            .property::<crate::properties::Waterlogged>()
            .unwrap_or_default()
        {
            return Self {
                kind: FluidKind::Water,
                amount: 8,
                falling: false,
            };
        }

        let registry_block = BlockKind::from(state);
        match registry_block {
            BlockKind::Water => {
                let level = state
                    .property::<crate::properties::WaterLevel>()
                    .expect("water block should always have WaterLevel");
                let (amount, falling) = fluid_amount_and_falling(level as u8);
                return Self {
                    kind: FluidKind::Water,
                    amount,
                    falling,
                };
            }
            BlockKind::Lava => {
                let level = state
                    .property::<crate::properties::LavaLevel>()
                    .expect("lava block should always have LavaLevel");
                let (amount, falling) = fluid_amount_and_falling(level as u8);
                return Self {
                    kind: FluidKind::Lava,
                    amount,
                    falling,
                };
            }
            BlockKind::BubbleColumn
            | BlockKind::Seagrass
            | BlockKind::TallSeagrass
            | BlockKind::Kelp
            | BlockKind::KelpPlant => {
                return Self::new_source_block(FluidKind::Water, false);
            }
            _ => {}
        }

        Self::default()
    }
}

/// Convert between Minecraft's two fluid level representations.
///
/// This exists because sometimes Minecraft represents fluids with 0 being empty
/// and 8 being full, and sometimes it's the opposite.
///
/// You usually don't need to call this yourself, see [`FluidState`].
pub fn to_or_from_legacy_fluid_level(level: u8) -> u8 {
    // see FlowingFluid.getLegacyLevel
    8_u8.saturating_sub(level)
}

fn fluid_amount_and_falling(level: u8) -> (u8, bool) {
    if level >= 8 {
        (8, true)
    } else {
        (to_or_from_legacy_fluid_level(level), false)
    }
}

/// The block of a fluid, as vanilla's `FluidState.createLegacyBlock`. No
/// fluid (an `amount` of 0, whatever the kind) is air.
impl From<FluidState> for BlockState {
    fn from(state: FluidState) -> Self {
        if state.is_empty() {
            // the legacy level of amount 0 is 8, which is falling water or
            // lava, not no fluid
            return BlockState::AIR;
        }
        let legacy_level = to_or_from_legacy_fluid_level(state.amount);
        let level = if state.falling {
            legacy_level.saturating_add(8).min(15)
        } else {
            legacy_level
        };
        match state.kind {
            FluidKind::Empty => BlockState::AIR,
            FluidKind::Water => BlockState::from(crate::blocks::Water {
                level: crate::properties::WaterLevel::from(level as BlockStateIntegerRepr),
            }),
            FluidKind::Lava => BlockState::from(crate::blocks::Lava {
                level: crate::properties::LavaLevel::from(level as BlockStateIntegerRepr),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fluid_block_state_roundtrip() {
        for kind in [FluidKind::Water, FluidKind::Lava] {
            for amount in 1..=8u8 {
                let fluid = FluidState {
                    kind,
                    amount,
                    falling: false,
                };
                let roundtripped = FluidState::from(BlockState::from(fluid));
                assert_eq!(roundtripped.kind, kind);
                assert_eq!(roundtripped.amount, amount);
                assert!(!roundtripped.falling);
            }
            let falling = FluidState {
                kind,
                amount: 8,
                falling: true,
            };
            let roundtripped = FluidState::from(BlockState::from(falling));
            assert_eq!(roundtripped.kind, kind);
            assert_eq!(roundtripped.amount, 8);
            assert!(roundtripped.falling);
        }
    }

    /// An empty fluid state of a kind used to become that kind's falling
    /// block (legacy level 8, or 15 with `falling`).
    #[test]
    fn empty_fluid_state_is_air_whatever_its_kind() {
        for kind in [FluidKind::Empty, FluidKind::Water, FluidKind::Lava] {
            for falling in [false, true] {
                let empty = FluidState {
                    kind,
                    amount: 0,
                    falling,
                };
                assert!(empty.is_empty());
                assert_eq!(BlockState::from(empty), BlockState::AIR, "{kind:?}");
            }
        }
        assert_eq!(BlockState::from(FluidState::default()), BlockState::AIR);
        // and air has no fluid
        assert!(FluidState::from(BlockState::AIR).is_empty());
    }

    #[test]
    fn falling_block_levels_map_to_amount_eight() {
        for level in 8..=15 {
            let water = FluidState::from(BlockState::from(crate::blocks::Water {
                level: crate::properties::WaterLevel::from(level),
            }));
            assert_eq!(water.kind, FluidKind::Water);
            assert_eq!(water.amount, 8);
            assert!(water.falling);
        }
    }
}

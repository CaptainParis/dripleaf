use azalea_registry::builtin::BlockKind;

use crate::generated::BLOCK_BEHAVIORS;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockBehavior {
    pub friction: f32,
    pub jump_factor: f32,
    pub destroy_time: f32,
    pub explosion_resistance: f32,
    pub requires_correct_tool_for_drops: bool,

    pub force_solid: Option<bool>,
}

impl Default for BlockBehavior {
    fn default() -> Self {
        Self::new()
    }
}

// The functions that build a behavior are const so that the behaviors of all
// blocks can be in a static table.
impl BlockBehavior {
    pub const fn new() -> Self {
        Self {
            friction: 0.6,
            jump_factor: 1.0,
            destroy_time: 0.,
            explosion_resistance: 0.,
            requires_correct_tool_for_drops: false,
            force_solid: None,
        }
    }

    /// The behavior of a block, which is the same in all of its states.
    ///
    /// This is a lookup in a table of what
    /// [`BlockTrait::behavior`](crate::BlockTrait::behavior) returns for
    /// every block, so it needs no block struct or trait object.
    #[inline]
    pub fn for_kind(kind: BlockKind) -> Self {
        BLOCK_BEHAVIORS[kind as usize]
    }

    pub const fn friction(mut self, friction: f32) -> Self {
        self.friction = friction;
        self
    }

    pub const fn jump_factor(mut self, jump_factor: f32) -> Self {
        self.jump_factor = jump_factor;
        self
    }

    pub const fn destroy_time(mut self, destroy_time: f32) -> Self {
        self.destroy_time = destroy_time;
        self
    }

    pub const fn explosion_resistance(mut self, explosion_resistance: f32) -> Self {
        self.explosion_resistance = f32::max(0., explosion_resistance);
        self
    }

    pub const fn strength(self, destroy_time: f32, explosion_resistance: f32) -> Self {
        self.destroy_time(destroy_time)
            .explosion_resistance(explosion_resistance)
    }

    pub const fn requires_correct_tool_for_drops(mut self) -> Self {
        self.requires_correct_tool_for_drops = true;
        self
    }

    pub const fn force_solid(mut self, force_solid: bool) -> Self {
        self.force_solid = Some(force_solid);
        self
    }
}

pub mod basic;
pub mod parkour;
#[cfg(test)]
mod tests;
pub mod uncommon;

use std::{
    fmt::{self, Debug},
    ptr,
    sync::Arc,
};

use azalea_block::BlockState;
use azalea_client::{
    ClientMovementState, SprintDirection, StartSprintEvent, StartWalkEvent, WalkDirection,
    interact::pick::{HitResultComponent, pick_block},
    inventory::SetSelectedHotbarSlotEvent,
    mining::StartMiningBlockEvent,
    movement::LastSentLookDirection,
};
use azalea_core::position::{BlockPos, Vec3};
use azalea_entity::{LookDirection, dimensions::EntityDimensions};
use azalea_inventory::Menu;
use azalea_world::{ChunkStorage, World};
use bevy_ecs::{entity::Entity, message::MessageWriter, system::Commands};
use parking_lot::RwLock;
use tracing::trace;

use super::{
    astar,
    custom_state::CustomPathfinderStateRef,
    execute::ExecutionProgress,
    mining::MiningCache,
    positions::RelBlockPos,
    world::{CachedWorld, is_block_state_passable, is_block_state_water},
};
use crate::{
    auto_tool::best_tool_in_hotbar_for_block,
    bot::{JumpEvent, LookAtEvent, direction_looking_at},
    pathfinder::player_pos_to_block_pos,
};

type Edge = astar::Edge<RelBlockPos, MoveData>;

pub type SuccessorsFn = fn(&mut MovesCtx, RelBlockPos);

/// Re-implement certain bugs and quirks that Baritone has, and disable
/// movements that Baritone doesn't have.
///
/// Meant to help with debugging when directly comparing against Baritone.
pub const BARITONE_COMPAT: bool = false;

pub fn default_move(ctx: &mut MovesCtx, node: RelBlockPos) {
    basic::basic_move(ctx, node);
    parkour::parkour_move(ctx, node);
    uncommon::uncommon_move(ctx, node);
}

/// Whether `successors_fn` is one of the move sets of this module, whose
/// edges depend on nothing but what they read from [`MovesCtx::world`] and
/// [`MovesCtx::mining_cache`]: no custom state, no clock, nothing else that
/// can change between two calls.
///
/// The check for obstructions of the path being executed relies on this to
/// skip a check that would read what the last one read.
pub(crate) fn is_built_in(successors_fn: SuccessorsFn) -> bool {
    let built_in: [SuccessorsFn; 4] = [
        default_move,
        basic::basic_move,
        parkour::parkour_move,
        uncommon::uncommon_move,
    ];
    // Two functions with one address run the same code, so this is never
    // true for a function that behaves differently. It can be false for a
    // built-in one that has a second address, and then nothing is skipped.
    built_in
        .into_iter()
        .any(|built_in| ptr::fn_addr_eq(built_in, successors_fn))
}

#[derive(Clone)]
pub struct MoveData {
    /// Use the context to determine what events should be sent to complete this
    /// movement.
    pub execute: &'static (dyn Fn(ExecuteCtx) + Send + Sync),
    /// Whether we've reached the target.
    pub is_reached: &'static (dyn Fn(IsReachedCtx) -> bool + Send + Sync),
}
impl astar::Interchangeable for MoveData {
    /// The same functions: both references point to the same value of the
    /// same type (address and vtable).
    fn is_same(&self, other: &Self) -> bool {
        #[allow(ambiguous_wide_pointer_comparisons)]
        {
            ptr::eq(self.execute, other.execute) && ptr::eq(self.is_reached, other.is_reached)
        }
    }
}
impl Debug for MoveData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MoveData")
            // .field("move_kind", &self.move_kind)
            .finish()
    }
}

pub struct ExecuteCtx<'s, 'w1, 'w2, 'w3, 'w4, 'w5, 'w6, 'a> {
    pub entity: Entity,
    /// The node that we're trying to reach.
    pub target: BlockPos,
    /// The last node that we reached.
    pub start: BlockPos,
    pub position: Vec3,
    pub physics: &'a azalea_entity::Physics,
    pub is_currently_mining: bool,
    pub can_mine: bool,
    pub world: Arc<RwLock<World>>,
    pub menu: &'a Menu,
    /// The bot's movement inputs. [`Self::sneak`] writes to them.
    pub movement: &'a mut ClientMovementState,
    /// Where the bot looks, and what the server knows of it.
    pub aim: Aim,
    /// What the execution keeps count of (see [`ExecutionProgress`]).
    pub(crate) progress: &'a mut ExecutionProgress,

    pub commands: &'a mut Commands<'w1, 's>,
    pub look_at_events: &'a mut MessageWriter<'w2, LookAtEvent>,
    pub sprint_events: &'a mut MessageWriter<'w3, StartSprintEvent>,
    pub walk_events: &'a mut MessageWriter<'w4, StartWalkEvent>,
    pub jump_events: &'a mut MessageWriter<'w5, JumpEvent>,
    pub start_mining_events: &'a mut MessageWriter<'w6, StartMiningBlockEvent>,
}

/// Where a bot looks and what the server knows of it: what a move needs to
/// act on a block the way a vanilla client does, with the block under the
/// crosshair and the rotation already sent.
#[derive(Clone, Copy, Debug)]
pub struct Aim {
    /// The height of the eyes above the feet.
    pub eye_height: f64,
    /// The rotation that the server was last sent. `None` for a player that
    /// sends none (a simulated one): nothing has to wait for it then.
    pub sent_look_direction: Option<LookDirection>,
    /// The block under the crosshair, as of the last update.
    pub looking_at: Option<BlockPos>,
}
impl Aim {
    pub fn new(
        dimensions: &EntityDimensions,
        sent_look_direction: Option<&LastSentLookDirection>,
        hit_result: Option<&HitResultComponent>,
    ) -> Self {
        Self {
            eye_height: dimensions.eye_height.into(),
            sent_look_direction: sent_look_direction
                .map(|sent| LookDirection::new(sent.y_rot, sent.x_rot)),
            looking_at: hit_result
                .and_then(|hit| hit.as_block_hit_result_if_not_miss())
                .map(|hit| hit.block_pos),
        }
    }
}

/// How far a survival player reaches a block from (1.21.4
/// `Attributes.BLOCK_INTERACTION_RANGE`). The blocks a move mines are next
/// to the bot, so a longer reach (creative) changes nothing.
const BLOCK_REACH: f64 = 4.5;

/// Ticks a block may take past twice its break time before the bot gives it
/// up: the turn to face it, the delay after the block before it, and the
/// server's answer.
const MINING_SLACK_TICKS: u32 = 40;

/// The block under the crosshair of a player that looks along
/// `look_direction` from `eye`, if one is in reach.
fn block_looked_at(
    chunks: &ChunkStorage,
    eye: Vec3,
    look_direction: LookDirection,
) -> Option<BlockPos> {
    let hit = pick_block(look_direction, eye, chunks, BLOCK_REACH);
    (!hit.miss).then_some(hit.block_pos)
}

/// Where a player with its eyes at `eye` looks to break `block`, and the
/// block that is under its crosshair then.
///
/// That is `block` itself, at its center or else near the middle of a face.
/// If another block is in the way of all of those, it's that block, with the
/// player facing the center: a vanilla player has to break what is in the
/// way first (a vine or a sculk vein over the block, say). `None` if the
/// block is out of reach.
fn aim_to_break(chunks: &ChunkStorage, eye: Vec3, block: BlockPos) -> Option<(Vec3, BlockPos)> {
    let center = block.center();
    let looked_at_through =
        |point: Vec3| block_looked_at(chunks, eye, direction_looking_at(eye, point));
    // 0.4 from the center: inside the block, clear of its edges
    let toward_face = [
        Vec3::ZERO,
        Vec3::new(0., 0.4, 0.),
        Vec3::new(0., -0.4, 0.),
        Vec3::new(0.4, 0., 0.),
        Vec3::new(-0.4, 0., 0.),
        Vec3::new(0., 0., 0.4),
        Vec3::new(0., 0., -0.4),
    ];
    toward_face
        .into_iter()
        .map(|offset| center + offset)
        .find(|&point| looked_at_through(point) == Some(block))
        .map(|point| (point, block))
        .or_else(|| Some((center, looked_at_through(center)?)))
}

impl ExecuteCtx<'_, '_, '_, '_, '_, '_, '_, '_> {
    pub fn on_tick_start(&mut self) {
        self.set_sneaking(false);
    }

    /// Face `position` without looking up or down.
    pub fn look_at(&mut self, position: Vec3) {
        self.look_at_exact(Vec3 {
            // level with the eyes. (This was a fixed 1.53 above the feet,
            // under a standing player's eyes, so the bot looked further down
            // the closer it got: straight down at the middle of a node.)
            y: self.position.y + self.aim.eye_height,
            ..position
        });
    }

    pub fn look_at_exact(&mut self, position: Vec3) {
        self.look_at_events.write(LookAtEvent {
            entity: self.entity,
            position,
        });
    }

    pub fn sprint(&mut self, direction: SprintDirection) {
        self.sprint_events.write(StartSprintEvent {
            entity: self.entity,
            direction,
        });
    }

    pub fn walk(&mut self, direction: WalkDirection) {
        self.walk_events.write(StartWalkEvent {
            entity: self.entity,
            direction,
        });
    }

    pub fn jump(&mut self) {
        self.jump_events.write(JumpEvent {
            entity: self.entity,
        });
    }

    fn set_sneaking(&mut self, sneaking: bool) {
        self.movement.trying_to_crouch = sneaking;
    }
    pub fn sneak(&mut self) {
        self.set_sneaking(true);
    }

    /// Swim: in water, hold jump to stay at the surface or to rise to the
    /// target. A bot that is already as high as a target that is under water
    /// lets go, so that it doesn't float up past it.
    pub fn jump_if_in_water(&mut self) {
        if !self.physics.is_in_water() {
            return;
        }
        let target_is_under_water = is_block_state_water(self.get_block_state(self.target.up(1)));
        if !target_is_under_water || self.position.y < self.target.y as f64 {
            self.jump();
        }
    }

    /// Returns whether this block could be mined.
    pub fn should_mine(&mut self, block: BlockPos) -> bool {
        let block_state = self.world.read().get_block_state(block).unwrap_or_default();
        should_mine_block_state(block_state)
    }

    /// Mine the block at the given position.
    ///
    /// Returns whether the block is being mined.
    pub fn mine(&mut self, block: BlockPos) -> bool {
        let block_state = self.world.read().get_block_state(block).unwrap_or_default();
        self.mine_with_state(block, block_state)
    }

    /// Stand still, face `block`, and break it.
    ///
    /// As a vanilla client would: the break starts once the block is under
    /// the crosshair and the server has been sent a rotation that faces it,
    /// which is a tick after the bot turned (the mining systems run before
    /// the rotation is sent, so a break that started on the tick of the turn
    /// would reach the server ahead of it). It never breaks a block through
    /// another (`force: false`): what is in the way is broken first.
    fn mine_with_state(&mut self, block: BlockPos, block_state: BlockState) -> bool {
        if !self.can_mine {
            return false;
        }

        if !should_mine_block_state(block_state) {
            // block is already passable, no need to mine it
            return false;
        }

        let best_tool_result = best_tool_in_hotbar_for_block(block_state, self.menu);
        trace!("best tool for {block_state:?}: {best_tool_result:?}");

        self.commands.trigger(SetSelectedHotbarSlotEvent {
            entity: self.entity,
            slot: best_tool_result.index as u8,
        });

        self.is_currently_mining = true;
        self.progress.note_mining_attempt(
            self.start,
            block,
            self.mining_allowance(best_tool_result.percentage_per_tick),
        );

        self.walk(WalkDirection::None);

        let eye = self.position.up(self.aim.eye_height);
        let (aim, server_looks_at) = {
            let world = self.world.read();
            (
                aim_to_break(&world.chunks, eye, block),
                self.aim
                    .sent_look_direction
                    .and_then(|sent| block_looked_at(&world.chunks, eye, sent)),
            )
        };
        let Some((point, block_to_break)) = aim else {
            // out of reach: face it and wait. It's given up when its
            // allowance runs out.
            self.look_at_exact(block.center());
            return true;
        };
        self.look_at_exact(point);

        // a player that sends no rotation has no server to wait for
        let server_knows =
            self.aim.sent_look_direction.is_none() || server_looks_at == Some(block_to_break);
        if self.aim.looking_at == Some(block_to_break) && server_knows {
            self.start_mining_events.write(StartMiningBlockEvent {
                entity: self.entity,
                position: block_to_break,
                force: false,
            });
        }

        true
    }

    /// How many ticks the bot may spend on a block that it breaks a
    /// `percentage_per_tick` of per tick (standing on the ground, out of
    /// water) before it gives the block up.
    fn mining_allowance(&self, percentage_per_tick: f32) -> u32 {
        // 1.21.4 Player.getDestroySpeed: a fifth of the speed in the air,
        // and a fifth under water
        let mut slowdown = 1.;
        if !self.physics.on_ground() {
            slowdown *= 5.;
        }
        if self.physics.is_in_water() {
            slowdown *= 5.;
        }
        // a block that can't be broken (0 per tick) gets the slack only.
        // The cast saturates.
        let break_ticks = if percentage_per_tick > 0. {
            (slowdown / percentage_per_tick).ceil() as u32
        } else {
            0
        };
        break_ticks
            .saturating_mul(2)
            .saturating_add(MINING_SLACK_TICKS)
    }

    /// Mine the given block, but make sure the player is standing at the start
    /// of the current node first.
    pub fn mine_while_at_start(&mut self, block: BlockPos) -> bool {
        if !self.can_mine {
            return false;
        }
        let horizontal_distance_from_start = (self.start.center() - self.position)
            .horizontal_distance_squared()
            .sqrt();
        let at_start_position = player_pos_to_block_pos(self.position) == self.start
            && horizontal_distance_from_start < 0.25;

        let block_state = self.world.read().get_block_state(block).unwrap_or_default();
        if should_mine_block_state(block_state) {
            if at_start_position {
                self.mine_with_state(block, block_state);
            } else {
                self.look_at(self.start.center());
                self.walk(WalkDirection::Forward);
            }
            true
        } else {
            false
        }
    }

    pub fn get_block_state(&self, block: BlockPos) -> BlockState {
        self.world.read().get_block_state(block).unwrap_or_default()
    }
}

/// Whether a move has to break this block to get through it. Water and the
/// plants that grow in it are swum through.
pub fn should_mine_block_state(block_state: BlockState) -> bool {
    !is_block_state_passable(block_state) && !is_block_state_water(block_state)
}

pub struct IsReachedCtx<'a> {
    /// The node that we're trying to reach.
    pub target: BlockPos,
    /// The last node that we reached.
    pub start: BlockPos,
    pub position: Vec3,
    pub physics: &'a azalea_entity::Physics,
}

/// Returns whether the entity is at the node and should start going to the
/// next node.
#[must_use]
pub fn default_is_reached(
    IsReachedCtx {
        position,
        target,
        physics,
        ..
    }: IsReachedCtx,
) -> bool {
    let block_pos = player_pos_to_block_pos(position);
    if block_pos == target {
        return true;
    }
    // it's fine if we go over the target while swimming
    if physics.is_in_water() && block_pos.down(1) == target {
        return true;
    }

    false
}

pub struct MovesCtx<'a> {
    pub edges: &'a mut Vec<Edge>,
    pub world: &'a CachedWorld,
    pub mining_cache: &'a MiningCache,
    pub custom_state: &'a CustomPathfinderStateRef,
}

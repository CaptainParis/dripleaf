//! The forward model: one local player tick as a pure function.
//!
//! [`step`] runs the same functions, in the same order, as the `GameTick`
//! systems that move a local player, so there is one implementation and not
//! two. The order is:
//!
//! 1. from `azalea-client`'s movement plugin: `tick_controls`,
//!    `local_player_ai_step`, `process_fall_flying_activation`;
//! 2. this crate's chain: fluid state and pushing, old position, `ai_step`,
//!    `travel`, `apply_effects_from_blocks`;
//! 3. `update_pose`, `update_dimensions`, `update_bounding_box`, the sent
//!    input, and the boost of attached firework rockets.
//!
//! The systems are thin adapters over these functions, so a state taken from
//! the ECS and stepped here ends bit for bit where the client's own tick
//! ends. `azalea-client`'s `predict_step` simulation test checks this against
//! the client, and recorded traces check it too.
//!
//! The block source is an Azalea [`World`]. It is either the live one under
//! its read lock, or a snapshot of the columns near the player
//! ([`snapshot_for`], checked with [`Snapshot::take_read_outside`]). Entity
//! collisions (boats, shulkers) come through [`EntityColliders`].

use azalea_core::{
    game_type::GameMode,
    position::{BlockPos, Vec3},
};
use azalea_entity::{
    ActiveEffects, Attributes, Jumping, LookDirection, OnClimbable, Physics, PlayerAbilities, Pose,
    Position,
    dimensions::{EntityDimensions, calculate_dimensions},
    metadata::Sprinting,
    on_climbable_at,
};
use azalea_registry::builtin::EntityKind;
use azalea_world::{World, snapshot::Snapshot};

pub use crate::collision::entity_collisions::{EntityColliders, NoEntityColliders};
use crate::{
    client_movement::{ClientMovementState, WalkDirection},
    collision::{MoveCtx, MoverType},
    player::{self, AiStepEnv, PoseEnv},
};

/// The input keys the player sent last (`LastSentInput` in the client): the
/// crouch rule reads the shift key, the glide start the jump key.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SentInput {
    pub shift: bool,
    pub jump: bool,
}

/// Everything one tick of a local player's movement reads and writes.
///
/// `movement`'s `was_sprinting`, `last_horizontal_collision` and
/// `position_remainder` belong to the position and sprint packets, which
/// [`step`] does not run: after several steps in a row they are stale (no
/// step reads them).
#[derive(Clone, Debug)]
pub struct PhysState {
    pub position: Vec3,
    pub physics: Physics,
    pub look: LookDirection,
    pub jumping: bool,
    pub sprinting: bool,
    pub crouching: bool,
    pub pose: Pose,
    pub dimensions: EntityDimensions,
    pub fall_flying: bool,
    /// Set from the feet block at the start of each step (the client sets it
    /// in the `Update` before each tick), kept for a spectator.
    pub on_climbable: bool,
    pub attributes: Attributes,
    pub movement: ClientMovementState,
    /// `None` until the first input was sent (the client then reads all
    /// keys up).
    pub last_sent: Option<SentInput>,
}

/// What the tick reads and never writes.
#[derive(Clone, Copy, Debug)]
pub struct Env<'a> {
    pub abilities: &'a PlayerAbilities,
    pub effects: &'a ActiveEffects,
    /// An equipped glider that the next damage won't break (the inventory
    /// half of `Player.tryToStartFallFlying`).
    pub has_glider: bool,
    pub enough_food_to_sprint: bool,
    pub game_mode: GameMode,
    pub sleeping: bool,
    /// The server's swimming flag (entity metadata).
    pub swimming: bool,
    /// The dimension is ultrawarm (lava pushes harder).
    pub ultrawarm: bool,
    /// Firework rockets attached to the player (each boosts once a tick
    /// while gliding).
    pub rockets: u32,
}

/// [`Env`] with owned parts, for callers that keep it across ticks.
#[derive(Clone, Debug, Default)]
pub struct OwnedEnv {
    pub abilities: PlayerAbilities,
    pub effects: ActiveEffects,
    pub has_glider: bool,
    pub enough_food_to_sprint: bool,
    pub game_mode: GameMode,
    pub sleeping: bool,
    pub swimming: bool,
    pub ultrawarm: bool,
    pub rockets: u32,
}

impl OwnedEnv {
    pub fn env(&self) -> Env<'_> {
        Env {
            abilities: &self.abilities,
            effects: &self.effects,
            has_glider: self.has_glider,
            enough_food_to_sprint: self.enough_food_to_sprint,
            game_mode: self.game_mode,
            sleeping: self.sleeping,
            swimming: self.swimming,
            ultrawarm: self.ultrawarm,
            rockets: self.rockets,
        }
    }
}

/// One tick's inputs, as the bot's control code writes them before physics.
/// The look is used as given. The client clamps a look only when it was
/// written before `Update`, and the control code writes it in `GameTick`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Inputs {
    pub walk: WalkDirection,
    pub jump: bool,
    pub sneak: bool,
    pub sprint: bool,
    pub look: LookDirection,
}

/// The largest chunk radius [`snapshot_for`] copies (9x9 columns); a faster
/// player gets `None`: step it on the live world.
pub const SNAPSHOT_MAX_RADIUS: u32 = 4;

/// A snapshot ([`World::snapshot`], whole columns) around the feet for one
/// [`step`] of `state`. Its radius comes from the horizontal velocity:
/// `ceil((reach + 6) / 16)`, at least 1.
///
/// The radius is a guess. The tick can add to the velocity before it moves,
/// and some checks probe past the move. So after stepping on the snapshot,
/// call [`Snapshot::take_read_outside`]. If the step read a column outside
/// the copy, step again on the live world. If not, the step read only the
/// source world's blocks and its result equals the live step, bit for bit.
///
/// Returns `None` if the guess needs more than [`SNAPSHOT_MAX_RADIUS`] or the
/// state is not finite.
///
/// The copy has no entities. Its entity index is empty, which reads as "no
/// entity" and sets no flag. Pass colliders that don't read the world, such
/// as the box list from `capture_colliders`, not `EcsColliders`.
pub fn snapshot_for(world: &World, state: &PhysState) -> Option<Snapshot> {
    const MARGIN: f64 = 6.;
    let v = state.physics.velocity;
    let p = state.position;
    if ![v.x, v.y, v.z, p.x, p.y, p.z].iter().all(|c| c.is_finite()) {
        return None;
    }
    let chunks = ((v.x.abs().max(v.z.abs()) + MARGIN) / 16.).ceil().max(1.);
    if chunks > SNAPSHOT_MAX_RADIUS as f64 {
        return None;
    }
    Some(world.snapshot(BlockPos::from(p), chunks as u32))
}

/// Run one tick of the local player's movement on `state`. `inputs` are the
/// keys and look that the control code writes before physics.
pub fn step(
    state: &mut PhysState,
    inputs: &Inputs,
    env: &Env,
    world: &World,
    colliders: &dyn EntityColliders,
) {
    // the control code's writes before `PhysicsSystems`
    state.movement.move_direction = inputs.walk;
    state.movement.trying_to_sprint = inputs.sprint;
    state.movement.trying_to_crouch = inputs.sneak;
    state.jumping = inputs.jump;
    state.look = inputs.look;

    // `Update` before the tick: `update_on_climbable`
    if env.game_mode != GameMode::Spectator {
        state.on_climbable = on_climbable_at(world, BlockPos::from(state.position));
    }

    // azalea-client's movement chain: `tick_controls`,
    // `local_player_ai_step`, `process_fall_flying_activation`
    player::tick_controls(&mut state.movement);
    player::local_player_ai_step(
        &AiStepEnv {
            world,
            colliders,
            position: state.position,
            abilities: env.abilities,
            swimming: env.swimming,
            sleeping: env.sleeping,
            enough_food_to_sprint: env.enough_food_to_sprint,
            last_sent: state.last_sent,
            fall_flying: state.fall_flying,
            pose: state.pose,
        },
        &mut state.movement,
        &mut state.physics,
        &mut state.sprinting,
        &mut state.crouching,
        &mut state.attributes,
    );
    player::process_fall_flying_activation(
        state.jumping,
        state.last_sent,
        state.on_climbable,
        &mut state.fall_flying,
        env.abilities,
        env.has_glider,
        &state.physics,
        env.effects,
    );

    // `PhysicsSystems`
    crate::fluids::update_in_water_state_and_do_fluid_pushing_one(
        &mut state.physics,
        world,
        env.ultrawarm,
    );
    state.physics.set_old_pos(Position::new(state.position));
    crate::ai_step_one(
        &mut state.physics,
        state.jumping,
        Position::new(state.position),
        state.look,
        Sprinting(state.sprinting),
        env.effects,
        Some(world),
        state.movement.trying_to_crouch,
    );
    {
        let mut ctx = MoveCtx {
            mover_type: MoverType::Own,
            world,
            position: &mut state.position,
            physics: &mut state.physics,
            colliders,
            physics_state: Some(&state.movement),
            attributes: &state.attributes,
            abilities: Some(env.abilities),
            dimensions: &state.dimensions,
            fall_flying: state.fall_flying,
            direction: state.look,
            sprinting: Sprinting(state.sprinting),
            on_climbable: OnClimbable(state.on_climbable),
            pose: Some(state.pose),
            jumping: Jumping(state.jumping),
        };
        crate::travel::travel_one(&mut ctx, state.fall_flying);
    }
    crate::apply_effects_from_blocks_one(
        &mut state.physics,
        state.position,
        &state.dimensions,
        world,
        env.abilities.flying,
    );

    // after physics: `update_pose`, the sent shift key and input,
    // `update_dimensions`, `update_bounding_box`, the rockets
    if let Some(pose) = player::update_pose(&PoseEnv {
        world,
        colliders,
        physics: &state.physics,
        position: state.position,
        fall_flying: state.fall_flying,
        sleeping: env.sleeping,
        swimming: env.swimming,
        trying_to_crouch: state.movement.trying_to_crouch,
        flying: env.abilities.flying,
        game_mode: env.game_mode,
    }) {
        state.pose = pose;
    }
    state.movement.was_shift_key_down = state.movement.trying_to_crouch;
    // `send_player_input_packet` stores the input when it differs from the
    // last one sent, or from all keys up when none was sent yet
    let dir = state.movement.move_direction;
    let any_key = dir.forward()
        || dir.backward()
        || dir.left()
        || dir.right()
        || state.jumping
        || state.movement.trying_to_crouch
        || state.movement.trying_to_sprint;
    if state.last_sent.is_some() || any_key {
        state.last_sent = Some(SentInput {
            shift: state.movement.trying_to_crouch,
            jump: state.jumping,
        });
    }
    state.dimensions = calculate_dimensions(EntityKind::Player, state.pose);
    state.physics.bounding_box = state.dimensions.make_bounding_box(state.position);
    if state.fall_flying {
        for _ in 0..env.rockets {
            crate::fireworks::firework_boost(&mut state.physics, state.look);
        }
    }
}

/// Every value of `state` that a [`step`] moves, floats as their shortest
/// exact form (one string per bit pattern), for comparing two states bit for
/// bit. Leaves out `last_on_ground` (the position packet's) and the fields
/// [`PhysState`] names as stale.
pub fn state_bits(state: &PhysState) -> String {
    let s = state;
    let mut p = s.physics.clone();
    p.set_last_on_ground(false);
    format!(
        "pos {:?} {:?} look {:?} jump {} sprint {} crouch {} pose {:?} dims {:?} glide {} climb {} speed {:?} input {:?} {:?} {} {} shift {} sent {:?}",
        [
            s.position.x.to_bits(),
            s.position.y.to_bits(),
            s.position.z.to_bits()
        ],
        p,
        s.look,
        s.jumping,
        s.sprinting,
        s.crouching,
        s.pose,
        s.dimensions,
        s.fall_flying,
        s.on_climbable,
        s.attributes.movement_speed.calculate().to_bits(),
        s.movement.move_direction,
        s.movement.move_vector,
        s.movement.trying_to_sprint,
        s.movement.trying_to_crouch,
        s.movement.was_shift_key_down,
        s.last_sent,
    )
}

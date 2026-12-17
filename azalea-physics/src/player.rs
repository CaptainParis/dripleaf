//! The local player's part of a tick (`LocalPlayer.aiStep`, the pose and the
//! glide start), as plain functions. `azalea-client`'s movement systems call
//! them, and so does the forward model ([`crate::predict`]).

use azalea_core::{game_type::GameMode, position::Vec3};
use azalea_entity::{
    ActiveEffects, Attributes, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions,
};
use azalea_registry::builtin::{EntityKind, MobEffect};
use azalea_world::World;

use crate::{
    client_movement::ClientMovementState,
    collision::{
        entity_collision_context, entity_collisions::EntityColliders,
        world_collisions::EntityCollisionContext,
    },
    predict::SentInput,
    travel::no_collision,
};

/// `KeyboardInput.tick`: the impulses are -1, 0 or 1 on each axis and are not
/// normalized.
pub fn tick_controls(state: &mut ClientMovementState) {
    let mut forward_impulse: f32 = 0.;
    let mut left_impulse: f32 = 0.;
    let move_direction = state.move_direction;

    if move_direction.forward() {
        forward_impulse += 1.;
    } else if move_direction.backward() {
        forward_impulse -= 1.;
    }

    if move_direction.left() {
        left_impulse += 1.;
    } else if move_direction.right() {
        left_impulse -= 1.;
    }

    state.move_vector = azalea_core::position::Vec2::new(left_impulse, forward_impulse);
}

/// Whether a player with this pose would fit at `position`
/// (`Player.canPlayerFitWithinBlocksAndEntitiesWhen`).
pub fn can_player_fit(
    world: &World,
    colliders: &dyn EntityColliders,
    _physics: &Physics,
    position: Vec3,
    pose: Pose,
    context: &EntityCollisionContext,
) -> bool {
    no_collision(
        world,
        colliders,
        &calculate_dimensions(EntityKind::Player, pose)
            .make_bounding_box(position)
            .deflate_all(1.0e-7),
        context,
    )
}

/// What [`local_player_ai_step`] reads besides the player's own state.
pub struct AiStepEnv<'a> {
    pub world: &'a World,
    pub colliders: &'a dyn EntityColliders,
    pub position: Vec3,
    pub abilities: &'a PlayerAbilities,
    pub swimming: bool,
    pub sleeping: bool,
    pub enough_food_to_sprint: bool,
    pub last_sent: Option<SentInput>,
    pub fall_flying: bool,
    pub pose: Pose,
}

/// `LocalPlayer.aiStep` up to `serverAiStep`: the crouch state, the sprint
/// rules and the acceleration from the impulses.
pub fn local_player_ai_step(
    env: &AiStepEnv,
    state: &mut ClientMovementState,
    physics: &mut Physics,
    sprinting: &mut bool,
    crouching: &mut bool,
    attributes: &mut Attributes,
) {
    // server ai step

    let is_swimming = env.swimming;
    // TODO: implement passengers
    let is_passenger = false;
    let is_sleeping = env.sleeping;

    let context = entity_collision_context(
        physics.bounding_box.min.y,
        state.trying_to_crouch,
        false,
        physics.fall_distance,
    );
    let fits = |pose| {
        can_player_fit(
            env.world,
            env.colliders,
            physics,
            env.position,
            pose,
            &context,
        )
    };
    let new_crouching = !env.abilities.flying
        && !is_swimming
        && !is_passenger
        && (env.last_sent.is_some_and(|i| i.shift) || !is_sleeping && !fits(Pose::Standing))
        && fits(Pose::Crouching);
    if *crouching != new_crouching {
        *crouching = new_crouching;
    }

    // TODO: food data and abilities
    let has_enough_food_to_sprint = env.enough_food_to_sprint;

    // TODO: double tapping w to sprint i think

    let trying_to_sprint = state.trying_to_sprint;

    // TODO: swimming
    let is_underwater = false;
    let is_in_water = physics.is_in_water();

    let is_fall_flying = env.fall_flying;
    // TODO: passenger
    let is_passenger = false;
    // TODO: using items
    let using_item = false;
    // TODO: status effects
    let has_blindness = false;

    let moving_slowly = is_moving_slowly(*crouching, env.fall_flying, env.pose, is_in_water);

    // 1.21.4 LocalPlayer.shouldStopSprinting (checked before the impulses
    // are scaled). sneaking, gliding or using an item cancels the sprint.
    let is_riding_camel = false;
    let should_stop_sprinting = is_fall_flying
        || has_blindness
        || moving_slowly
        || (is_passenger && !is_riding_camel)
        || (using_item && !is_passenger && !is_underwater);
    if should_stop_sprinting && *sprinting {
        set_sprinting(false, sprinting, attributes);
    }

    // 1.21.4 LocalPlayer.aiStep scales the impulses in place, before
    // checking whether we can start sprinting
    if using_item && !is_passenger {
        state.move_vector *= 0.2;
    }
    if moving_slowly {
        let sneaking_speed = attributes.sneaking_speed.calculate() as f32;
        state.move_vector *= sneaking_speed;
    }

    let has_enough_impulse = has_enough_impulse_to_start_sprinting(state);

    // TODO: passengers
    let vehicle_can_sprint = false;
    // LocalPlayer.canStartSprinting
    let can_start_sprinting = !*sprinting
        && has_enough_impulse
        && has_enough_food_to_sprint
        && !using_item
        && !has_blindness
        && (!is_passenger || vehicle_can_sprint)
        && !is_fall_flying
        && (!moving_slowly || is_underwater);
    // the sprint key is down. vanilla's double-tap-forward sprint isn't
    // implemented.
    if trying_to_sprint && (!is_in_water || is_underwater) && can_start_sprinting {
        set_sprinting(true, sprinting, attributes);
    }

    if *sprinting {
        let has_forward_impulse = state.move_vector.y > 1.0e-5;
        let stop_from_input = !has_forward_impulse || !has_enough_food_to_sprint;
        let should_stop_sprinting = stop_from_input
            || (physics.horizontal_collision && !physics.minor_horizontal_collision)
            || (is_in_water && !is_underwater);
        if is_swimming {
            if (!physics.on_ground() && !state.trying_to_crouch && stop_from_input) || !is_in_water
            {
                set_sprinting(false, sprinting, attributes);
            }
        } else if should_stop_sprinting {
            set_sprinting(false, sprinting, attributes);
        }
    }

    // LocalPlayer.serverAiStep. the 0.98 multiplier is applied in
    // LivingEntity.aiStep (`azalea_physics::ai_step`) for every entity.
    physics.x_acceleration = state.move_vector.x;
    physics.z_acceleration = state.move_vector.y;
}

/// Sets the sprinting flag and the sprint speed modifier; returns whether
/// the modifier changed.
pub fn set_sprinting(
    sprinting: bool,
    currently_sprinting: &mut bool,
    attributes: &mut Attributes,
) -> bool {
    *currently_sprinting = sprinting;
    if sprinting {
        attributes
            .movement_speed
            .try_insert(azalea_entity::attributes::sprinting_modifier())
            .is_ok()
    } else {
        attributes
            .movement_speed
            .remove(&azalea_entity::attributes::sprinting_modifier().id)
            .is_none()
    }
}

// LocalPlayer.hasEnoughImpulseToStartSprinting. this uses the raw (but
// scaled) forward impulse, so diagonal input can start sprinting.
fn has_enough_impulse_to_start_sprinting(state: &ClientMovementState) -> bool {
    // if self.underwater() {
    //     self.has_forward_impulse()
    // } else {
    state.move_vector.y >= 0.8
    // }
}

// LocalPlayer.isMovingSlowly
pub fn is_moving_slowly(crouching: bool, fall_flying: bool, pose: Pose, is_in_water: bool) -> bool {
    if crouching {
        return true;
    }

    // Entity.isVisuallyCrawling
    if is_in_water {
        return false;
    }

    // LivingEntity.isVisuallySwimming override
    match pose {
        Pose::Swimming => true,
        Pose::FallFlying => !fall_flying,
        // There is going to be a slowdown for a tick when the server sets the
        // Fallflying shared flag while the client is still in the FallFlying
        // Pose And that is totally intended
        _ => false,
    }
}

/// `Player.tryToStartFallFlying`'s condition, given whether an equipped glider
/// can be used (`has_glider`, the inventory half).
pub fn can_start_fall_flying(
    already_fall_flying: bool,
    abilities: &PlayerAbilities,
    has_glider: bool,
    physics: &Physics,
    active_effects: &ActiveEffects,
) -> bool {
    (!already_fall_flying)
        && (!abilities.flying)
        // LivingEntity.canGlide()
        && !physics.on_ground()
        // TODO: && !isPassenger()
        && !active_effects.0.contains_key(&MobEffect::Levitation)
        && has_glider
        && !physics.is_in_water()
}

/// The glide start of `LocalPlayer.aiStep`: the jump key pressed this tick
/// (down now, up in the last sent input) off a climbable, and the glide
/// possible. Sets `fall_flying` and returns true when it starts (the client
/// then tells the server).
#[allow(clippy::too_many_arguments)]
pub fn process_fall_flying_activation(
    jumping: bool,
    last_sent: Option<SentInput>,
    on_climbable: bool,
    fall_flying: &mut bool,
    abilities: &PlayerAbilities,
    has_glider: bool,
    physics: &Physics,
    active_effects: &ActiveEffects,
) -> bool {
    // TODO: creative fly toggle
    let creative_flight_toggled = false;

    if jumping
        && !creative_flight_toggled
        && last_sent.is_some_and(|input| !input.jump)
        && !on_climbable
        && can_start_fall_flying(*fall_flying, abilities, has_glider, physics, active_effects)
    {
        // split `tryToStartFallFlying` into condition check
        *fall_flying = true; // Player.startFallFlying()
        return true;
    }
    false
}

/// What [`update_pose`] reads.
pub struct PoseEnv<'a> {
    pub world: &'a World,
    pub colliders: &'a dyn EntityColliders,
    pub physics: &'a Physics,
    pub position: Vec3,
    pub fall_flying: bool,
    pub sleeping: bool,
    pub swimming: bool,
    pub trying_to_crouch: bool,
    pub flying: bool,
    pub game_mode: GameMode,
}

/// 1.21.4 `Player.updatePlayerPose`: the new pose, or `None` to keep the
/// current one (no room even to swim).
pub fn update_pose(env: &PoseEnv) -> Option<Pose> {
    let context = entity_collision_context(
        env.physics.bounding_box.min.y,
        env.trying_to_crouch,
        false,
        env.physics.fall_distance,
    );
    let fits = |pose| {
        can_player_fit(
            env.world,
            env.colliders,
            env.physics,
            env.position,
            pose,
            &context,
        )
    };

    let swimming_fits = fits(Pose::Swimming);
    if !swimming_fits {
        return None;
    }

    // TODO: spin attack (riptide)
    let desired_pose = if env.fall_flying {
        Pose::FallFlying
    } else if env.sleeping {
        Pose::Sleeping
    } else if env.swimming {
        Pose::Swimming
    } else if env.trying_to_crouch && !env.flying {
        Pose::Crouching
    } else {
        Pose::Standing
    };

    // TODO: passengers
    let is_passenger = false;

    // canPlayerFitWithinBlocksAndEntitiesWhen
    if env.game_mode == GameMode::Spectator || is_passenger {
        return Some(desired_pose);
    }
    let mut crouching_fits = None;
    let desired_fits = match desired_pose {
        Pose::Swimming => swimming_fits,
        Pose::Crouching => {
            let f = fits(Pose::Crouching);
            crouching_fits = Some(f);
            f
        }
        pose => fits(pose),
    };
    if desired_fits {
        Some(desired_pose)
    } else if crouching_fits.unwrap_or_else(|| fits(Pose::Crouching)) {
        Some(Pose::Crouching)
    } else {
        Some(Pose::Swimming)
    }
}

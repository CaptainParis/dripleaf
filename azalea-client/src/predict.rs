//! The forward model's state taken from a local player in the ECS
//! ([`azalea_physics::predict`]).

use azalea_core::{aabb::Aabb, entity_id::MinecraftEntityId, game_type::GameMode};
use azalea_entity::{
    ActiveEffects, Attributes, Crouching, FluidOnEyes, Frozen, HasClientLoaded, Jumping,
    LocalEntity, LookDirection, OnClimbable, Physics, PlayerAbilities, Pose, Position,
    dimensions::EntityDimensions,
    inventory::Inventory,
    metadata::{
        AbstractLivingUsingItem, AttachedToTarget, FallFlying, FireworkRocket, SleepingPos,
        Sprinting, Swimming,
    },
};
use azalea_physics::{
    client_movement::ClientMovementState,
    collision::entity_collisions::{CollidableEntityFilter, LastBoundingBox},
    predict::{OwnedEnv, PhysState},
};
use azalea_world::{WorldName, Worlds};
use bevy_ecs::{entity::Entity, world::World};

use crate::{local_player::Hunger, movement::LastSentInput};

/// The state and the read-only part of a local player's movement, as the
/// next `GameTick` would see them.
///
/// Returns `None` when the client would not move the player in that tick:
/// - a component is missing (not a local player),
/// - the player has not loaded yet (`HasClientLoaded`),
/// - it has no `ActiveEffects` (the physics systems need them),
/// - its world is not in `Worlds`,
/// - or it is frozen (the movement systems skip a [`Frozen`] player).
pub fn capture(ecs: &World, entity: Entity) -> Option<(PhysState, OwnedEnv)> {
    let e = ecs.get_entity(entity).ok()?;
    // only this player's own freeze counts: another frozen player of the
    // swarm doesn't stop it
    if !e.contains::<LocalEntity>() || !e.contains::<HasClientLoaded>() || e.contains::<Frozen>() {
        return None;
    }
    let state = PhysState {
        position: **e.get::<Position>()?,
        physics: e.get::<Physics>()?.clone(),
        look: *e.get::<LookDirection>()?,
        jumping: **e.get::<Jumping>()?,
        sprinting: **e.get::<Sprinting>()?,
        crouching: **e.get::<Crouching>()?,
        pose: *e.get::<Pose>()?,
        dimensions: e.get::<EntityDimensions>()?.clone(),
        fall_flying: **e.get::<FallFlying>()?,
        swimming: e.get::<Swimming>().is_some_and(|s| **s),
        fluid_on_eyes: **e.get::<FluidOnEyes>()?,
        on_climbable: **e.get::<OnClimbable>()?,
        attributes: e.get::<Attributes>()?.clone(),
        movement: e.get::<ClientMovementState>()?.clone(),
        last_sent: e.get::<LastSentInput>().map(LastSentInput::sent),
    };

    let world_name = e.get::<WorldName>()?;
    // `travel` skips a player whose world isn't in `Worlds`
    let world = ecs.get_resource::<Worlds>()?.get(world_name)?;
    let ultrawarm = world
        .read()
        .registries
        .dimension_type
        .get(world_name)
        .and_then(|d| d.ultrawarm);
    let id = e.get::<MinecraftEntityId>().map(|id| id.0 as u32);
    let rockets = match (
        id,
        ecs.try_query::<(&AttachedToTarget, &WorldName, &FireworkRocket)>(),
    ) {
        (Some(id), Some(mut q)) => q
            .iter(ecs)
            .filter(|(a, w, _)| (a.0).0 == Some(id) && *w == world_name)
            .count() as u32,
        _ => 0,
    };
    let env = OwnedEnv {
        abilities: e.get::<PlayerAbilities>()?.clone(),
        effects: e.get::<ActiveEffects>()?.clone(),
        has_glider: e
            .get::<Inventory>()
            .is_some_and(crate::movement::has_usable_glider),
        leather_boots: e
            .get::<Inventory>()
            .is_some_and(Inventory::has_leather_boots),
        enough_food_to_sprint: e.get::<Hunger>().is_none_or(Hunger::is_enough_to_sprint),
        game_mode: e.get::<GameMode>().copied().unwrap_or_default(),
        sleeping: e.get::<SleepingPos>().is_some_and(|s| s.is_some()),
        using_item: e.get::<AbstractLivingUsingItem>().is_some_and(|u| **u),
        ultrawarm: ultrawarm.unwrap_or_default(),
        rockets,
    };
    Some((state, env))
}

/// The collidable entities (boats, shulkers) that the client's own tick would
/// collide `entity` with, as boxes (`LastBoundingBox`), for
/// [`azalea_physics::predict::step`].
///
/// These are the entities of its world other than itself, selected with the
/// same filter the `GameTick` systems use (`CollidableEntityFilter`). A box
/// that doesn't reach the player's move is never hit, so taking all of them is
/// exact.
pub fn capture_colliders(ecs: &World, entity: Entity) -> Vec<Aabb> {
    let Some(world_name) = ecs.get::<WorldName>(entity) else {
        return Vec::new();
    };
    let Some(mut q) =
        ecs.try_query_filtered::<(Entity, &LastBoundingBox, &WorldName), CollidableEntityFilter>()
    else {
        return Vec::new();
    };
    q.iter(ecs)
        .filter(|(e, _, w)| *e != entity && *w == world_name)
        .map(|(_, b, _)| b.0)
        .collect()
}

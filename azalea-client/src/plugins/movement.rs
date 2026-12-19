use azalea_core::{
    entity_id::MinecraftEntityId, game_type::GameMode, position::Vec3, tick::GameTick,
};
use azalea_entity::{
    ActiveEffects, Attributes, Crouching, EntityGeometryUpdateSystems, Frozen, HasClientLoaded,
    Jumping, LastSentPosition, LocalEntity, LookDirection, OnClimbable, Physics, PlayerAbilities,
    Pose, Position,
    inventory::Inventory,
    metadata::{self, FallFlying, Sprinting},
    update_bounding_box,
};
use azalea_inventory::{
    ItemStack,
    components::{self, EquipmentSlot},
};
use azalea_physics::{
    TickPhase,
    client_movement::{ClientMovementState, SprintDirection, WalkDirection},
    collision::entity_collisions::{
        AabbQuery, CollidableEntityQuery, EcsColliders, update_last_bounding_box,
    },
    player::{AiStepEnv, PoseEnv},
    predict::SentInput,
};
use azalea_protocol::{
    common::movements::MoveFlags,
    packets::{
        Packet,
        game::{
            ServerboundPlayerCommand, ServerboundPlayerInput,
            s_move_player_pos::ServerboundMovePlayerPos,
            s_move_player_pos_rot::ServerboundMovePlayerPosRot,
            s_move_player_rot::ServerboundMovePlayerRot,
            s_move_player_status_only::ServerboundMovePlayerStatusOnly, s_player_command,
        },
    },
};
use azalea_registry::builtin::MobEffect;
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;

use crate::{
    local_player::{Hunger, WorldHolder},
    packet::game::{Origin, SendGamePacketEvent},
};

pub struct MovementPlugin;

impl Plugin for MovementPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartWalkEvent>()
            .add_message::<StartSprintEvent>()
            .add_systems(
                Update,
                (handle_sprint, handle_walk)
                    .chain()
                    .in_set(MoveEventsSystems)
                    .after(update_bounding_box)
                    .after(update_last_bounding_box),
            )
            // attach hook: a frozen player's own movement doesn't run and
            // isn't sent. Each of these systems skips it with
            // `Without<Frozen>`. A run condition would stop them for every
            // player of a swarm.
            .add_systems(
                GameTick,
                (
                    (
                        tick_controls,
                        local_player_ai_step,
                        process_fall_flying_activation,
                    )
                        .chain()
                        .in_set(TickPhase::LocalAiStep),
                    update_pose
                        .in_set(TickPhase::PoseAndGeometry)
                        .before(EntityGeometryUpdateSystems),
                    (
                        send_shift_key_state,
                        send_player_input_packet,
                        send_sprinting_if_needed,
                        send_position,
                    )
                        .chain()
                        .in_set(TickPhase::SendMovement),
                    // rockets tick after the local player in the client level
                    azalea_physics::fireworks::boost_from_attached_fireworks
                        .in_set(TickPhase::PostMovement),
                ),
            )
            .add_observer(handle_knockback);
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct MoveEventsSystems;

/// A component that contains the look direction that was last sent over the
/// network.
#[derive(Clone, Component, Debug, Default)]
pub struct LastSentLookDirection {
    pub x_rot: f32,
    pub y_rot: f32,
}

#[allow(clippy::type_complexity)]
pub fn send_position(
    mut query: Query<
        (
            Entity,
            &Position,
            &LookDirection,
            &mut ClientMovementState,
            &mut LastSentPosition,
            &mut Physics,
            &mut LastSentLookDirection,
        ),
        (With<HasClientLoaded>, Without<Frozen>),
    >,
    mut commands: Commands,
) {
    for (
        entity,
        position,
        direction,
        mut physics_state,
        mut last_sent_position,
        mut physics,
        mut last_direction,
    ) in query.iter_mut()
    {
        let packet = {
            // TODO: the camera being able to be controlled by other entities
            // isn't implemented yet

            // if !self.is_controlled_camera() { return };

            let x_delta = position.x - last_sent_position.x;
            let y_delta = position.y - last_sent_position.y;
            let z_delta = position.z - last_sent_position.z;
            let y_rot_delta = (direction.y_rot() - last_direction.y_rot) as f64;
            let x_rot_delta = (direction.x_rot() - last_direction.x_rot) as f64;

            physics_state.position_remainder += 1;

            // ```
            // boolean sendingPosition = Mth.lengthSquared(xDelta, yDelta, zDelta) > Mth.square(2.0E-4D) || this.positionReminder >= 20;
            // ```
            let is_delta_large_enough =
                (x_delta.powi(2) + y_delta.powi(2) + z_delta.powi(2)) > 2.0e-4f64.powi(2);
            let sending_position = is_delta_large_enough || physics_state.position_remainder >= 20;
            let sending_direction = y_rot_delta != 0.0 || x_rot_delta != 0.0;

            // if self.is_passenger() {
            //   TODO: posrot packet for being a passenger
            // }
            let flags = MoveFlags {
                on_ground: physics.on_ground(),
                horizontal_collision: physics.horizontal_collision,
            };
            let packet = if sending_position && sending_direction {
                Some(
                    ServerboundMovePlayerPosRot {
                        pos: **position,
                        look_direction: *direction,
                        flags,
                    }
                    .into_variant(),
                )
            } else if sending_position {
                Some(
                    ServerboundMovePlayerPos {
                        pos: **position,
                        flags,
                    }
                    .into_variant(),
                )
            } else if sending_direction {
                Some(
                    ServerboundMovePlayerRot {
                        look_direction: *direction,
                        flags,
                    }
                    .into_variant(),
                )
            } else if physics.last_on_ground() != physics.on_ground()
                || physics_state.last_horizontal_collision != physics.horizontal_collision
            {
                Some(ServerboundMovePlayerStatusOnly { flags }.into_variant())
            } else {
                None
            };

            if sending_position {
                **last_sent_position = **position;
                physics_state.position_remainder = 0;
            }
            if sending_direction {
                last_direction.y_rot = direction.y_rot();
                last_direction.x_rot = direction.x_rot();
            }

            let on_ground = physics.on_ground();
            physics.set_last_on_ground(on_ground);
            physics_state.last_horizontal_collision = physics.horizontal_collision;
            // minecraft checks for autojump here, but also autojump is bad so

            packet
        };

        if let Some(packet) = packet {
            commands.trigger(SendGamePacketEvent {
                sent_by: entity,
                packet,
                origin: Origin::Bot,
            });
        }
    }
}

/// Tell the server when we start or stop pressing the shift key.
///
/// The 1.21.4 server only learns that we're sneaking from this packet
/// (`ServerGamePacketListenerImpl.handlePlayerCommand` -> `setShiftKeyDown`),
/// not from [`ServerboundPlayerInput`]. Like `LocalPlayer.sendShiftKeyState`,
/// this runs every tick before the player input and position are sent.
pub fn send_shift_key_state(
    mut query: Query<
        (Entity, &MinecraftEntityId, &mut ClientMovementState),
        (With<HasClientLoaded>, Without<Frozen>),
    >,
    mut commands: Commands,
) {
    for (entity, minecraft_entity_id, mut physics_state) in query.iter_mut() {
        // LocalPlayer.isShiftKeyDown is the current input's shift key
        let shift_key_down = physics_state.trying_to_crouch;
        if shift_key_down != physics_state.was_shift_key_down {
            let action = if shift_key_down {
                s_player_command::Action::PressShiftKey
            } else {
                s_player_command::Action::ReleaseShiftKey
            };
            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundPlayerCommand {
                    id: *minecraft_entity_id,
                    action,
                    data: 0,
                },
            ));
            physics_state.was_shift_key_down = shift_key_down;
        }
    }
}

#[derive(Clone, Component, Debug, Default, Eq, PartialEq)]
pub struct LastSentInput(pub ServerboundPlayerInput);
impl LastSentInput {
    /// The keys movement reads back (the crouch rule, the glide start).
    pub fn sent(&self) -> SentInput {
        SentInput {
            shift: self.0.shift,
            jump: self.0.jump,
        }
    }
}
pub fn send_player_input_packet(
    mut query: Query<
        (
            Entity,
            &ClientMovementState,
            &Jumping,
            Option<&LastSentInput>,
        ),
        // `LocalPlayer.tick` sends nothing before the level around the
        // player has loaded
        (With<HasClientLoaded>, Without<Frozen>),
    >,
    mut commands: Commands,
) {
    for (entity, physics_state, jumping, last_sent_input) in query.iter_mut() {
        let dir = physics_state.move_direction;
        let input = ServerboundPlayerInput {
            forward: dir.forward(),
            backward: dir.backward(),
            left: dir.left(),
            right: dir.right(),
            jump: **jumping,
            shift: physics_state.trying_to_crouch,
            sprint: physics_state.trying_to_sprint,
        };

        // if LastSentInput isn't present, we default to assuming we're not
        // pressing any keys and insert it anyways every time it changes
        let last_sent_input = last_sent_input.cloned().unwrap_or_default();

        if input != last_sent_input.0 {
            commands.trigger(SendGamePacketEvent {
                sent_by: entity,
                packet: input.clone().into_variant(),
                origin: Origin::Bot,
            });
            commands.entity(entity).insert(LastSentInput(input));
        }
    }
}

pub fn send_sprinting_if_needed(
    mut query: Query<
        (
            Entity,
            &MinecraftEntityId,
            &Sprinting,
            &mut ClientMovementState,
        ),
        (With<HasClientLoaded>, Without<Frozen>),
    >,
    mut commands: Commands,
) {
    for (entity, minecraft_entity_id, sprinting, mut physics_state) in query.iter_mut() {
        let was_sprinting = physics_state.was_sprinting;
        if **sprinting != was_sprinting {
            let sprinting_action = if **sprinting {
                s_player_command::Action::StartSprinting
            } else {
                s_player_command::Action::StopSprinting
            };
            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundPlayerCommand {
                    id: *minecraft_entity_id,
                    action: sprinting_action,
                    data: 0,
                },
            ));
            physics_state.was_sprinting = **sprinting;
        }
    }
}

/// Updates the [`ClientMovementState::move_vector`] based on the
/// [`ClientMovementState::move_direction`].
///
/// Like 1.21.4 `KeyboardInput.tick`, the impulses are -1, 0 or 1 on each axis
/// and are not normalized.
pub(crate) fn tick_controls(mut query: Query<&mut ClientMovementState, Without<Frozen>>) {
    for mut physics_state in query.iter_mut() {
        azalea_physics::player::tick_controls(&mut physics_state);
    }
}

/// Makes the bot do one physics tick.
///
/// This is handled automatically by the client.
#[allow(clippy::type_complexity)]
pub fn local_player_ai_step(
    mut query: Query<
        (
            Entity,
            &mut ClientMovementState,
            &PlayerAbilities,
            &metadata::Swimming,
            &metadata::SleepingPos,
            &WorldHolder,
            &Position,
            Option<&Hunger>,
            Option<&LastSentInput>,
            &mut Physics,
            &mut Sprinting,
            &mut Crouching,
            &mut Attributes,
            // nested: a query takes at most 15 items
            (
                &FallFlying,
                &Pose,
                &ActiveEffects,
                &metadata::AbstractLivingUsingItem,
                &Inventory,
            ),
        ),
        (With<HasClientLoaded>, With<LocalEntity>, Without<Frozen>),
    >,
    aabb_query: AabbQuery,
    collidable_entity_query: CollidableEntityQuery,
) {
    for (
        entity,
        mut physics_state,
        abilities,
        swimming,
        sleeping_pos,
        world_holder,
        position,
        hunger,
        last_sent_input,
        mut physics,
        mut sprinting,
        mut crouching,
        mut attributes,
        (fall_flying, pose, active_effects, using_item, inventory),
    ) in query.iter_mut()
    {
        let world = world_holder.shared.read();
        let colliders = EcsColliders {
            source_entity: Some(entity),
            aabb_query: &aabb_query,
            collidable_entity_query: &collidable_entity_query,
        };
        let env = AiStepEnv {
            world: &world,
            colliders: &colliders,
            position: **position,
            abilities,
            swimming: **swimming,
            sleeping: sleeping_pos.is_some(),
            enough_food_to_sprint: hunger.is_none_or(Hunger::is_enough_to_sprint),
            last_sent: last_sent_input.map(LastSentInput::sent),
            fall_flying: **fall_flying,
            pose: *pose,
            using_item: **using_item,
            has_blindness: active_effects.get_level(MobEffect::Blindness).is_some(),
            leather_boots: inventory.has_leather_boots(),
        };
        // the copies are written back only on a change, so change detection
        // still works
        let mut new_sprinting = **sprinting;
        let mut new_crouching = **crouching;
        let modifier_changed = azalea_physics::player::local_player_ai_step(
            &env,
            &mut physics_state,
            &mut physics,
            &mut new_sprinting,
            &mut new_crouching,
            attributes.bypass_change_detection(),
        );
        if new_crouching != **crouching {
            **crouching = new_crouching;
        }
        if new_sprinting != **sprinting {
            **sprinting = new_sprinting;
        }
        if modifier_changed {
            attributes.set_changed();
        }
    }
}

// this should technically be a step within local_player_ai_step, but
// 1. adds too much new query parameters if not extracted
// 2. is very local to interact with the elytra shared flag
// therefore I think it's safe to isolate into a separate system
pub fn process_fall_flying_activation(
    mut query: Query<
        (
            Entity,
            &MinecraftEntityId,
            &PlayerAbilities,
            Option<&LastSentInput>,
            &Jumping,
            &Inventory,
            &Physics,
            &ActiveEffects,
            &OnClimbable,
            &mut FallFlying,
        ),
        (With<HasClientLoaded>, With<LocalEntity>, Without<Frozen>),
    >,
    mut commands: Commands,
) {
    for (
        entity,
        minecraft_entity_id,
        abilities,
        last_sent_input,
        jumping,
        inv,
        physics,
        active_effects,
        onclimbable,
        mut fall_flying,
    ) in query.iter_mut()
    {
        let last_sent = last_sent_input.map(LastSentInput::sent);
        // the inventory is read only when the rest could start a glide
        let has_glider = **jumping && last_sent.is_none_or(|i| !i.jump) && has_usable_glider(inv);
        let mut new_fall_flying = **fall_flying;
        if azalea_physics::player::process_fall_flying_activation(
            **jumping,
            last_sent,
            **onclimbable,
            &mut new_fall_flying,
            abilities,
            has_glider,
            physics,
            active_effects,
        ) {
            **fall_flying = new_fall_flying;
            commands.trigger(SendGamePacketEvent::new(
                entity,
                s_player_command::ServerboundPlayerCommand {
                    id: *minecraft_entity_id,
                    action: s_player_command::Action::StartFallFlying,
                    data: 0,
                },
            ));
        }
    }
}

/// An equipped glider that the next damage won't break (the inventory half
/// of `Player.tryToStartFallFlying`).
pub fn has_usable_glider(inv: &Inventory) -> bool {
    EquipmentSlot::values().iter().any(|slot| {
        inv.get_equipment(*slot).is_some_and(|stack| {
            // LivingEntity.canGlideUsing()
            stack.get_component::<components::Glider>().is_some()
                && stack
                    .get_component::<components::Equippable>()
                    .is_some_and(|equippable| equippable.slot == *slot)
                && !next_damage_will_break(stack)
        })
    })
}

// ItemStack.nextDamageWillBreak()
fn next_damage_will_break(stack: &ItemStack) -> bool {
    let Some(max_damage) = stack.get_component::<components::MaxDamage>() else {
        return false;
    };
    let Some(damage) = stack.get_component::<components::Damage>() else {
        return false;
    };
    // ItemStack.isDamageableItem()
    if stack.get_component::<components::Unbreakable>().is_some() {
        return false;
    }
    damage.amount >= max_damage.amount - 1
}

/// An event sent when the client starts walking.
///
/// This does not get sent for non-local entities.
///
/// To stop walking or sprinting, send this event with `WalkDirection::None`.
#[derive(Debug, Message)]
pub struct StartWalkEvent {
    pub entity: Entity,
    pub direction: WalkDirection,
}

/// The system that makes the player start walking when they receive a
/// [`StartWalkEvent`].
pub fn handle_walk(
    mut events: MessageReader<StartWalkEvent>,
    // a walk requested for a frozen player does nothing
    mut query: Query<(&mut ClientMovementState, &mut Sprinting, &mut Attributes), Without<Frozen>>,
) {
    for event in events.read() {
        if let Ok((mut physics_state, mut sprinting, mut attributes)) = query.get_mut(event.entity)
        {
            physics_state.move_direction = event.direction;
            physics_state.trying_to_sprint = false;
            set_sprinting(false, &mut sprinting, &mut attributes);
        }
    }
}

/// An event sent when the client starts sprinting.
///
/// This does not get sent for non-local entities.
#[derive(Message)]
pub struct StartSprintEvent {
    pub entity: Entity,
    pub direction: SprintDirection,
}
/// The system that makes the player start sprinting when they receive a
/// [`StartSprintEvent`].
pub fn handle_sprint(
    // a sprint requested for a frozen player does nothing
    mut query: Query<&mut ClientMovementState, Without<Frozen>>,
    mut events: MessageReader<StartSprintEvent>,
) {
    for event in events.read() {
        if let Ok(mut physics_state) = query.get_mut(event.entity) {
            physics_state.move_direction = WalkDirection::from(event.direction);
            physics_state.trying_to_sprint = true;
        }
    }
}

/// Change whether we're sprinting by adding an attribute modifier to the
/// player.
///
/// You should use the [`Client::walk`] and [`Client::sprint`] functions
/// instead.
///
/// Returns true if the operation was successful.
/// An event sent by the server that sets or adds to our velocity.
///
/// Usually `KnockbackKind::Set` is used for normal knockback and
/// `KnockbackKind::Add` is used for explosions, but some servers (notably
/// Hypixel) use explosions for knockback.
#[derive(EntityEvent, Debug, Clone)]
pub struct KnockbackEvent {
    pub entity: Entity,
    pub data: KnockbackData,
}

#[derive(Debug, Clone)]
pub enum KnockbackData {
    Set(Vec3),
    Add(Vec3),
}

pub fn handle_knockback(knockback: On<KnockbackEvent>, mut query: Query<&mut Physics>) {
    if let Ok(mut physics) = query.get_mut(knockback.entity) {
        match knockback.data {
            KnockbackData::Set(velocity) => {
                physics.velocity = velocity;
            }
            KnockbackData::Add(velocity) => {
                physics.velocity += velocity;
            }
        }
    }
}

#[allow(clippy::type_complexity)]
pub fn update_pose(
    mut query: Query<
        (
            Entity,
            &mut Pose,
            &Physics,
            &ClientMovementState,
            &FallFlying,
            &GameMode,
            &WorldHolder,
            &Position,
            &PlayerAbilities,
            &metadata::Swimming,
            &metadata::SleepingPos,
            Option<&Inventory>,
        ),
        Without<Frozen>,
    >,
    aabb_query: AabbQuery,
    collidable_entity_query: CollidableEntityQuery,
) {
    for (
        entity,
        mut pose,
        physics,
        physics_state,
        fall_flying,
        &game_mode,
        world_holder,
        position,
        abilities,
        swimming,
        sleeping_pos,
        inventory,
    ) in query.iter_mut()
    {
        let world = world_holder.shared.read();
        let colliders = EcsColliders {
            source_entity: Some(entity),
            aabb_query: &aabb_query,
            collidable_entity_query: &collidable_entity_query,
        };
        let new_pose = azalea_physics::player::update_pose(&PoseEnv {
            world: &world,
            colliders: &colliders,
            physics,
            position: **position,
            fall_flying: **fall_flying,
            sleeping: sleeping_pos.is_some(),
            swimming: **swimming,
            trying_to_crouch: physics_state.trying_to_crouch,
            flying: abilities.flying,
            game_mode,
            leather_boots: inventory.is_some_and(Inventory::has_leather_boots),
        });

        // avoid triggering change detection
        if let Some(new_pose) = new_pose
            && new_pose != *pose
        {
            *pose = new_pose;
        }
    }
}

fn set_sprinting(
    sprinting: bool,
    currently_sprinting: &mut Sprinting,
    attributes: &mut Attributes,
) -> bool {
    azalea_physics::player::set_sprinting(sprinting, &mut currently_sprinting.0, attributes)
}

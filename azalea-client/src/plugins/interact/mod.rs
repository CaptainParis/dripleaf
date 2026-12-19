pub mod pick;
pub mod swing;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use azalea_block::BlockState;
use azalea_core::{
    direction::Direction,
    game_type::GameMode,
    hit_result::{BlockHitResult, HitResult},
    position::{BlockPos, Vec3, Vec3f32},
    tick::GameTick,
};
use azalea_entity::{
    Attributes, EntityKindComponent, Frozen, LocalEntity, LookDirection, PlayerAbilities, Position,
    attributes::{
        creative_block_interaction_range_modifier, creative_entity_interaction_range_modifier,
    },
    clamp_look_direction,
    indexing::EntityIdIndex,
    inventory::Inventory,
    metadata::ItemFrameItem,
};
use azalea_inventory::{ItemStack, ItemStackData};
use azalea_physics::{
    PhysicsSystems, client_movement::ClientMovementState,
    collision::entity_collisions::update_last_bounding_box,
};
use azalea_protocol::packets::game::{
    ServerboundInteract, ServerboundUseItem,
    s_interact::{self, InteractionHand},
    s_swing::ServerboundSwing,
    s_use_item_on::ServerboundUseItemOn,
};
use azalea_world::World;
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use tracing::warn;

use super::mining::Mining;
use crate::{
    attack::handle_attack_event,
    interact::{
        pick::{
            HitResultComponent, HitResultOnInputs, PickTick, PickWorldGen, mark_pick_tick,
            track_pick_world, update_hit_result_component,
        },
        swing::Clicker,
    },
    inventory::InventorySystems,
    local_player::{PermissionLevel, WorldHolder},
    movement::MoveEventsSystems,
    packet::game::SendGamePacketEvent,
    respawn::perform_respawn,
};

/// A plugin that allows clients to interact with blocks in the world.
pub struct InteractPlugin;
impl Plugin for InteractPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartUseItemEvent>()
            // the hit result check reads these. Adding a message twice is
            // harmless, so whichever plugin builds first adds them.
            .add_message::<crate::packet::game::ReceiveGamePacketEvent>()
            .add_message::<crate::packet::config::ReceiveConfigPacketEvent>()
            .add_message::<crate::bad_packet::BadPacketEvent>()
            .add_message::<crate::disconnect::DisconnectEvent>()
            .init_resource::<PickTick>()
            .init_resource::<PickWorldGen>()
            .add_systems(GameTick, mark_pick_tick)
            .add_systems(
                bevy_app::Last,
                track_pick_world.run_if(resource_exists::<HitResultOnInputs>),
            )
            .add_systems(
                Update,
                (
                    update_attributes_for_gamemode,
                    handle_start_use_item_event,
                    update_hit_result_component
                        .run_if(not(resource_exists::<HitResultOnInputs>))
                        .after(clamp_look_direction)
                        .after(update_last_bounding_box)
                        // the pick sees the blocks that this frame's packets
                        // set (the order used to be left to the scheduler)
                        .after(crate::block_update::handle_block_update_event),
                )
                    .after(InventorySystems)
                    .after(MoveEventsSystems)
                    .after(perform_respawn)
                    .after(handle_attack_event)
                    .chain(),
            )
            .add_systems(
                GameTick,
                handle_start_use_item_queued.before(PhysicsSystems),
            )
            .add_observer(handle_entity_interact)
            .add_observer(handle_swing_arm_trigger);
    }
}

/// A component that contains information about our local block state
/// predictions.
///
/// Cloning it copies the sequence into a new counter (clones don't share
/// it); [`Self::sequence_counter`] shares it.
#[derive(Component, Debug, Default)]
pub struct BlockStatePredictionHandler {
    /// The total number of changes that this client has made to blocks.
    ///
    /// Writers outside the ECS share it through [`SequenceCounter`], so both
    /// draw from one counter.
    seq: SequenceCounter,
    server_state: HashMap<BlockPos, ServerVerifiedState>,
}
impl Clone for BlockStatePredictionHandler {
    fn clone(&self) -> Self {
        Self {
            seq: SequenceCounter(Arc::new(AtomicU32::new(self.seq.get()))),
            server_state: self.server_state.clone(),
        }
    }
}

/// The block-prediction sequence of one client
/// ([`BlockStatePredictionHandler::sequence_counter`]): a shared counter,
/// usable from any thread. Every user draws the next number with
/// [`Self::next`], so no number is used twice.
#[derive(Clone, Debug, Default)]
pub struct SequenceCounter(Arc<AtomicU32>);
impl SequenceCounter {
    /// Increment the sequence and return the new value (the number to send).
    pub fn next(&self) -> u32 {
        self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }
    /// The last number drawn.
    pub fn get(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }
    /// Continue above `seq`; never lowers it.
    pub fn set_at_least(&self, seq: u32) {
        self.0.fetch_max(seq, Ordering::AcqRel);
    }
}
#[derive(Clone, Debug)]
struct ServerVerifiedState {
    seq: u32,
    block_state: BlockState,
    /// Used for teleporting the player back if we're colliding with the block
    /// that got placed back.
    #[allow(unused)]
    player_pos: Vec3,
}

impl BlockStatePredictionHandler {
    /// Get the next sequence number that we're going to use and increment the
    /// value.
    pub fn start_predicting(&mut self) -> u32 {
        self.seq.next()
    }

    /// The last sequence number used.
    pub fn seq(&self) -> u32 {
        self.seq.get()
    }

    /// The shared counter behind [`Self::start_predicting`], for writers
    /// outside the ECS. The component is made again on every entry into the
    /// game state (with the sequence back at 0, as before), so fetch the
    /// counter again then.
    pub fn sequence_counter(&self) -> SequenceCounter {
        self.seq.clone()
    }

    /// Continue above `seq`, the highest sequence an attached client sent
    /// through the proxy. The server's acks for the client's sequences then
    /// can't end the bot's own predictions. Never lowers it.
    pub fn set_seq_at_least(&mut self, seq: u32) {
        self.seq.set_at_least(seq);
    }

    /// Start over, as the handler of a new level does (1.21.4 makes one with
    /// every `ClientLevel`, so with every change of dimension): no prediction
    /// is pending, and the sequence is back at 0. The counter is the same one,
    /// so a [`SequenceCounter`] that was handed out follows.
    pub fn reset(&mut self) {
        self.server_state.clear();
        self.seq.0.store(0, Ordering::Release);
    }

    /// Forget the pending predictions and keep the sequence, for a respawn
    /// into the same dimension.
    ///
    /// 1.21.4 keeps the level then, and its handler with it. Here the
    /// client's chunks are dropped on every respawn, so a state kept from
    /// before it would be written over a chunk that the server sent again
    /// after it, when the ack arrives. The sequence goes on as vanilla's
    /// does: the server sees no difference.
    pub fn clear_predictions(&mut self) {
        // a new map: the capacity of a busy session's predictions goes too
        self.server_state = HashMap::new();
    }

    /// How many predictions wait for the server's ack.
    pub fn pending_predictions(&self) -> usize {
        self.server_state.len()
    }

    /// Should be called right before the client updates a block with its
    /// prediction.
    ///
    /// This is used to make sure that we can rollback to this state if the
    /// server acknowledges the sequence number (with
    /// [`ClientboundBlockChangedAck`]) without having sent a block update.
    ///
    /// [`ClientboundBlockChangedAck`]: azalea_protocol::packets::game::ClientboundBlockChangedAck
    pub fn retain_known_server_state(
        &mut self,
        pos: BlockPos,
        old_state: BlockState,
        player_pos: Vec3,
    ) {
        // Use the number last drawn. If a writer outside the ECS drew one
        // after this client's `start_predicting`, the state is kept until that
        // later ack instead of being rolled back early.
        let seq = self.seq.get();
        self.server_state
            .entry(pos)
            .and_modify(|s| s.seq = seq)
            .or_insert(ServerVerifiedState {
                seq,
                block_state: old_state,
                player_pos,
            });
    }

    /// Save this update as the correct server state so when the server sends a
    /// [`ClientboundBlockChangedAck`] we don't roll back this new update.
    ///
    /// This should be used when we receive a block update from the server.
    ///
    /// [`ClientboundBlockChangedAck`]: azalea_protocol::packets::game::ClientboundBlockChangedAck
    pub fn update_known_server_state(&mut self, pos: BlockPos, state: BlockState) -> bool {
        if let Some(s) = self.server_state.get_mut(&pos) {
            s.block_state = state;
            true
        } else {
            false
        }
    }

    pub fn end_prediction_up_to(&mut self, seq: u32, world: &World) {
        self.server_state.retain(|pos, state| {
            if state.seq > seq {
                return true;
            }

            // syncBlockState
            let client_block_state = world.get_block_state(*pos).unwrap_or_default();
            let server_block_state = state.block_state;
            if client_block_state != server_block_state {
                world.set_block_state(*pos, server_block_state);
                // TODO: implement these two functions
                // if is_colliding(player, *pos, server_block_state) {
                //     abs_snap_to(state.player_pos);
                // }
            }
            false
        });
    }
}

/// An event that makes one of our clients simulate a right-click.
///
/// This event just inserts the [`StartUseItemQueued`] component on the given
/// entity.
#[doc(alias("right click"))]
#[derive(Message)]
pub struct StartUseItemEvent {
    pub entity: Entity,
    pub hand: InteractionHand,
    /// See [`StartUseItemQueued::force_block`].
    pub force_block: Option<BlockPos>,
}
pub fn handle_start_use_item_event(
    mut commands: Commands,
    mut events: MessageReader<StartUseItemEvent>,
    frozen: Query<(), With<Frozen>>,
) {
    for event in events.read() {
        // attach hook: a frozen player uses nothing
        if frozen.contains(event.entity) {
            continue;
        }
        commands.entity(event.entity).insert(StartUseItemQueued {
            hand: event.hand,
            force_block: event.force_block,
        });
    }
}

/// A component that makes our client simulate a right-click on the next
/// [`GameTick`]. It's removed after that tick.
///
/// You may find it more convenient to use [`StartUseItemEvent`] instead, which
/// just inserts this component for you.
///
/// [`GameTick`]: azalea_core::tick::GameTick
#[derive(Component, Debug)]
pub struct StartUseItemQueued {
    pub hand: InteractionHand,
    /// Optionally force us to send a [`ServerboundUseItemOn`] on the given
    /// block.
    ///
    /// This is useful if you want to interact with a block without looking at
    /// it, but should be avoided to stay compatible with anticheats.
    pub force_block: Option<BlockPos>,
}
#[allow(clippy::type_complexity)]
pub fn handle_start_use_item_queued(
    mut commands: Commands,
    // attach hook: a frozen player uses nothing (per player: the rest of a
    // swarm does)
    query: Query<
        (
            Entity,
            &StartUseItemQueued,
            &mut BlockStatePredictionHandler,
            &HitResultComponent,
            &LookDirection,
            Option<&Mining>,
            (&WorldHolder, &GameMode, &Inventory, &ClientMovementState),
        ),
        Without<Frozen>,
    >,
) {
    for (
        entity,
        start_use_item,
        mut prediction_handler,
        hit_result,
        look_direction,
        mining,
        (world_holder, &game_mode, inventory, movement_state),
    ) in query
    {
        commands.entity(entity).remove::<StartUseItemQueued>();

        if mining.is_some() {
            warn!("Got a StartUseItemEvent for a client that was mining");
        }

        // TODO: this also skips if LocalPlayer.handsBusy is true, which is used
        // when rowing a boat

        let mut hit_result = (**hit_result).clone();

        if let Some(force_block) = start_use_item.force_block {
            let hit_result_matches = if let HitResult::Block(block_hit_result) = &hit_result {
                block_hit_result.block_pos == force_block
            } else {
                false
            };

            if !hit_result_matches {
                // we're not looking at the block, so make up some numbers
                hit_result = HitResult::Block(BlockHitResult {
                    location: force_block.center(),
                    direction: Direction::Up,
                    block_pos: force_block,
                    inside: false,
                    world_border: false,
                    miss: false,
                });
            }
        }

        match &hit_result {
            HitResult::Block(r) => {
                let seq = prediction_handler.start_predicting();
                if r.miss {
                    commands.trigger(SendGamePacketEvent::new(
                        entity,
                        ServerboundUseItem {
                            hand: start_use_item.hand,
                            seq,
                            x_rot: look_direction.x_rot(),
                            y_rot: look_direction.y_rot(),
                        },
                    ));
                } else {
                    commands.trigger(SendGamePacketEvent::new(
                        entity,
                        ServerboundUseItemOn {
                            hand: start_use_item.hand,
                            block_hit: r.into(),
                            seq,
                        },
                    ));
                    // the click isn't simulated here (no block is placed
                    // or opened on this side), but the swing that a vanilla
                    // client sends after a successful one is predicted
                    let clicker = Clicker::new(
                        game_mode,
                        movement_state.trying_to_crouch,
                        start_use_item.hand,
                        inventory,
                    );
                    if swing::use_item_on_swings(&world_holder.shared.read(), r, &clicker) {
                        send_swing(&mut commands, entity, start_use_item.hand);
                    }
                }
            }
            HitResult::Entity(r) => {
                commands.trigger(EntityInteractEvent {
                    client: entity,
                    target: r.entity,
                    location: Some(r.location),
                    hand: start_use_item.hand,
                });
            }
        }
    }
}

/// An ECS `Event` that makes the client tell the server that we right-clicked
/// an entity.
#[derive(Clone, Debug, EntityEvent)]
pub struct EntityInteractEvent {
    #[event_target]
    pub client: Entity,
    pub target: Entity,
    /// The position on the entity that we'll tell the server that we clicked
    /// on.
    ///
    /// This doesn't matter for most entities. If it's set to `None` but we're
    /// looking at the target, it'll use the correct value. If it's `None` and
    /// we're not looking at the entity, then it'll arbitrary send the target's
    /// exact position.
    pub location: Option<Vec3>,
    /// The hand that clicks. A vanilla client tries the main hand first, and
    /// the off hand only if the main hand's click did nothing.
    pub hand: InteractionHand,
}

pub fn handle_entity_interact(
    trigger: On<EntityInteractEvent>,
    mut commands: Commands,
    client_query: Query<(
        &ClientMovementState,
        &EntityIdIndex,
        &HitResultComponent,
        &GameMode,
        &Inventory,
    )>,
    target_query: Query<(
        &Position,
        Option<&EntityKindComponent>,
        Option<&ItemFrameItem>,
    )>,
) {
    let Some((physics_state, entity_id_index, hit_result, &game_mode, inventory)) =
        client_query.get(trigger.client).ok()
    else {
        warn!(
            "tried to interact with an entity but the client didn't have the required components"
        );
        return;
    };

    // TODO: worldborder check

    let Some(entity_id) = entity_id_index.get_by_ecs_entity(trigger.target) else {
        warn!("tried to interact with an entity that isn't known by the client");
        return;
    };

    let Ok((target_position, target_kind, frame_item)) = target_query.get(trigger.target) else {
        warn!("tried to interact with an entity without the entity having a position");
        return;
    };

    let location = if let Some(l) = trigger.location {
        l
    } else {
        // if we're looking at the entity, use that
        if let Some(entity_hit_result) = hit_result.as_entity_hit_result()
            && entity_hit_result.entity == trigger.target
        {
            entity_hit_result.location
        } else {
            // if we're not looking at the entity, make up a value that's good
            // enough by using the entity's position
            **target_position
        }
    };

    let using_secondary_action = physics_state.trying_to_crouch;
    let hand = trigger.hand;

    // 1.21.4 Minecraft.startUseItem calls MultiPlayerGameMode.interactAt, which
    // sends the hit location relative to the entity...
    commands.trigger(SendGamePacketEvent::new(
        trigger.client,
        ServerboundInteract {
            entity_id,
            action: s_interact::ActionType::InteractAt {
                location: Vec3f32::from(location - **target_position),
                hand,
            },
            using_secondary_action,
        },
    ));

    // TODO: this is true if the interaction failed, which i think can only
    // happen in certain cases when interacting with armor stands
    let consumes_action = false;
    if !consumes_action {
        // ...and then MultiPlayerGameMode.interact if that didn't consume the
        // action
        commands.trigger(SendGamePacketEvent::new(
            trigger.client,
            ServerboundInteract {
                entity_id,
                action: s_interact::ActionType::Interact { hand },
                using_secondary_action,
            },
        ));
    }

    // the entity's answer isn't simulated, but the swing after a successful
    // one is predicted
    let clicker = Clicker::new(game_mode, using_secondary_action, hand, inventory);
    if let Some(kind) = target_kind
        && swing::entity_interact_swings(**kind, frame_item.map(|item| &item.0), &clicker)
    {
        send_swing(&mut commands, trigger.client, hand);
    }
}

/// Whether we can't interact with the block, based on your gamemode.
///
/// If this is false, then we can interact with the block.
///
/// The world, block position, and inventory are used for the adventure mode
/// check.
pub fn check_is_interaction_restricted(
    world: &World,
    block_pos: BlockPos,
    game_mode: &GameMode,
    inventory: &Inventory,
) -> bool {
    match game_mode {
        GameMode::Adventure => {
            // vanilla checks for abilities.mayBuild here but servers have no
            // way of modifying that

            let held_item = inventory.held_item();
            match &held_item {
                ItemStack::Present(item) => {
                    let block = world.chunks.get_block_state(block_pos);
                    let Some(block) = block else {
                        // block isn't loaded so just say that it is restricted
                        return true;
                    };
                    !check_block_can_be_broken_by_item_in_adventure_mode(item, &block)
                }
                _ => true,
            }
        }
        GameMode::Spectator => true,
        _ => false,
    }
}

/// Check if the item's `can_break` component allows the block. Not parsed yet,
/// so always false.
pub fn check_block_can_be_broken_by_item_in_adventure_mode(
    _item: &ItemStackData,
    _block: &BlockState,
) -> bool {
    false
}

pub fn can_use_game_master_blocks(
    abilities: &PlayerAbilities,
    permission_level: &PermissionLevel,
) -> bool {
    abilities.instant_break && **permission_level >= 2
}

/// Swing your arm.
///
/// This is purely a visual effect and won't interact with anything in the
/// world.
#[derive(Clone, Debug, EntityEvent)]
pub struct SwingArmEvent {
    pub entity: Entity,
}
pub fn handle_swing_arm_trigger(swing_arm: On<SwingArmEvent>, mut commands: Commands) {
    send_swing(&mut commands, swing_arm.entity, InteractionHand::MainHand);
}

fn send_swing(commands: &mut Commands, entity: Entity, hand: InteractionHand) {
    commands.trigger(SendGamePacketEvent::new(entity, ServerboundSwing { hand }));
}

#[allow(clippy::type_complexity)]
fn update_attributes_for_gamemode(
    query: Query<(&mut Attributes, &GameMode), (With<LocalEntity>, Changed<GameMode>)>,
) {
    for (mut attributes, &game_mode) in query {
        if game_mode == GameMode::Creative {
            attributes
                .block_interaction_range
                .insert(creative_block_interaction_range_modifier());
            attributes
                .entity_interaction_range
                .insert(creative_entity_interaction_range_modifier());
        } else {
            attributes
                .block_interaction_range
                .remove(&creative_block_interaction_range_modifier().id);
            attributes
                .entity_interaction_range
                .remove(&creative_entity_interaction_range_modifier().id);
        }
    }
}

#[cfg(test)]
mod sequence_tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_ecs_and_an_outside_writer_never_draw_the_same_number() {
        let mut handler = BlockStatePredictionHandler::default();
        let counter = handler.sequence_counter();
        let outside =
            std::thread::spawn(move || (0..20_000).map(|_| counter.next()).collect::<Vec<_>>());
        let mine: Vec<u32> = (0..20_000).map(|_| handler.start_predicting()).collect();
        let theirs = outside.join().unwrap();
        let all: HashSet<u32> = mine.iter().chain(&theirs).copied().collect();
        assert_eq!(all.len(), 40_000, "a number was drawn twice");
        assert_eq!(handler.seq(), 40_000);
        assert!(mine.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn set_at_least_never_lowers_and_clones_do_not_share() {
        let mut handler = BlockStatePredictionHandler::default();
        handler.set_seq_at_least(10);
        assert_eq!(handler.seq(), 10);
        handler.set_seq_at_least(3);
        assert_eq!(handler.seq(), 10);
        let counter = handler.sequence_counter();
        assert_eq!(counter.next(), 11);
        assert_eq!(handler.start_predicting(), 12);
        let mut copy = handler.clone();
        assert_eq!(copy.start_predicting(), 13);
        assert_eq!(handler.seq(), 12, "the clone has its own counter");
        assert_eq!(counter.get(), 12);
    }
}

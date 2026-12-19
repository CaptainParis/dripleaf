use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::{direction::Direction, game_type::GameMode, position::BlockPos, tick::GameTick};
use azalea_entity::{
    ActiveEffects, Attributes, FluidOnEyes, Frozen, Physics, PlayerAbilities, Position,
    inventory::Inventory, mining::get_mine_progress,
};
use azalea_inventory::ItemStack;
use azalea_physics::{PhysicsSystems, collision::BlockWithShape};
use azalea_protocol::packets::game::s_player_action::{self, ServerboundPlayerAction};
use azalea_registry::builtin::{BlockKind, ItemKind};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use derive_more::{Deref, DerefMut};
use tracing::{debug, trace, warn};

use crate::{
    attack::TicksSinceLastAttack,
    interact::{
        BlockStatePredictionHandler, SwingArmEvent, can_use_game_master_blocks,
        check_is_interaction_restricted, pick::HitResultComponent,
    },
    inventory::InventorySystems,
    local_player::{PermissionLevel, WorldHolder},
    movement::MoveEventsSystems,
    packet::game::SendGamePacketEvent,
};

/// A plugin that allows clients to break blocks in the world.
pub struct MiningPlugin;
impl Plugin for MiningPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartMiningBlockEvent>()
            .add_message::<StopMiningBlockEvent>()
            .add_message::<MineBlockProgressEvent>()
            .add_message::<AttackBlockEvent>()
            .add_systems(
                GameTick,
                (
                    update_mining_component,
                    handle_auto_mine,
                    handle_mining_queued,
                    decrement_mine_delay,
                    continue_mining_block,
                )
                    .chain()
                    .before(PhysicsSystems)
                    .before(super::movement::send_position)
                    .before(super::interact::handle_start_use_item_queued)
                    // 1.21.4 Minecraft.handleKeybinds: a click hits an entity
                    // (`startAttack`) before a held button goes on breaking a
                    // block (`continueAttack`). An aborted break restarts the
                    // attack cooldown, and `Player.tick` counts it up after
                    // the clicks of the tick.
                    .after(crate::attack::handle_attack_queued)
                    .before(crate::attack::increment_ticks_since_last_attack)
                    .in_set(MiningSystems),
            )
            .add_systems(
                Update,
                (
                    handle_start_mining_block_event,
                    handle_stop_mining_block_event,
                )
                    .chain()
                    .in_set(MiningSystems)
                    .after(InventorySystems)
                    .after(MoveEventsSystems)
                    .after(crate::interact::pick::update_hit_result_component)
                    .after(crate::attack::handle_attack_event),
            )
            // attach hook: a frozen player doesn't mine. The systems of
            // `MiningSystems` skip it (`Without<Frozen>`, or a check of the
            // event's entity). A run condition on the set would stop the
            // mining of every player of a swarm.
            .add_observer(handle_finish_mining_block_observer);
    }
}

/// The Bevy system set for things related to mining.
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct MiningSystems;

/// A component that simulates the client holding down left click to mine the
/// block that it's facing, but this only interacts with blocks and not
/// entities.
#[derive(Component)]
pub struct LeftClickMine;

#[allow(clippy::type_complexity)]
fn handle_auto_mine(
    mut query: Query<
        (
            &HitResultComponent,
            Entity,
            Option<&Mining>,
            &Inventory,
            &MineBlockPos,
            &MineItem,
        ),
        (With<LeftClickMine>, Without<Frozen>),
    >,
    mut start_mining_block_event: MessageWriter<StartMiningBlockEvent>,
    mut stop_mining_block_event: MessageWriter<StopMiningBlockEvent>,
) {
    for (
        hit_result_component,
        entity,
        mining,
        inventory,
        current_mining_pos,
        current_mining_item,
    ) in &mut query.iter_mut()
    {
        let block_pos = hit_result_component
            .as_block_hit_result_if_not_miss()
            .map(|b| b.block_pos);

        // start mining if we're looking at a block and we're not already mining
        // it
        if let Some(block_pos) = block_pos
            && (mining.is_none()
                || !is_same_mining_target(
                    block_pos,
                    inventory,
                    current_mining_pos,
                    current_mining_item,
                ))
        {
            start_mining_block_event.write(StartMiningBlockEvent {
                entity,
                position: block_pos,
                force: true,
            });
        } else if mining.is_some() && hit_result_component.miss() {
            stop_mining_block_event.write(StopMiningBlockEvent { entity });
        }
    }
}

/// Information about the block we're currently mining.
///
/// This is only present if we're currently mining a block.
#[derive(Clone, Component, Debug)]
#[component(storage = "SparseSet")]
pub struct Mining {
    pub pos: BlockPos,
    pub dir: Direction,
    /// See [`MiningQueued::force`].
    pub force: bool,
}

/// Start mining the block at the given position.
///
/// If we're looking at the block then the correct direction will be used,
/// otherwise it'll be [`Direction::Down`].
#[derive(Debug, Message)]
pub struct StartMiningBlockEvent {
    pub entity: Entity,
    pub position: BlockPos,
    /// Whether we should ignore blocks that are blocking the view of this
    /// block.
    ///
    /// Most of the time, you'll want to set this to true as it'll make the
    /// behavior more predictable. If it's set to false, then it might fail or
    /// it might mine blocks other than the one at `position` (which may be
    /// preferable if you're trying to act like vanilla).
    pub force: bool,
}
fn handle_start_mining_block_event(
    mut commands: Commands,
    mut events: MessageReader<StartMiningBlockEvent>,
    mut query: Query<&HitResultComponent>,
    frozen: Query<(), With<Frozen>>,
) {
    for event in events.read() {
        trace!("{event:?}");
        // a frozen player doesn't mine
        if frozen.contains(event.entity) {
            continue;
        }
        let Ok(hit_result) = query.get_mut(event.entity) else {
            warn!("StartMiningBlockEvent for an entity without a HitResultComponent");
            continue;
        };
        if event.force {
            let direction = if let Some(block_hit_result) =
                hit_result.as_block_hit_result_if_not_miss()
                && block_hit_result.block_pos == event.position
            {
                // we're looking at the block
                block_hit_result.direction
            } else {
                debug!(
                    "Got StartMiningBlockEvent but we're not looking at the block ({hit_result:?}.block_pos != {:?}). Picking an arbitrary direction instead.",
                    event.position
                );
                // we're not looking at the block, arbitrary direction
                Direction::Down
            };
            commands.entity(event.entity).insert(MiningQueued {
                position: event.position,
                direction,
                force: true,
            });
        } else {
            // ```
            // let block_hit_result = hit_result.as_block_hit_result_if_not_miss();
            // let direction = block_hit_result.map_or(Direction::Down, |b| b.direction);
            // ```
            if let Some(block_hit_result) = hit_result.as_block_hit_result_if_not_miss()
                && block_hit_result.block_pos == event.position
            {
                commands.entity(event.entity).insert(MiningQueued {
                    position: event.position,
                    direction: block_hit_result.direction,
                    force: false,
                });
            } else {
                warn!(
                    "Got StartMiningBlockEvent with force=false but we're not looking at the block ({hit_result:?}.block_pos != {:?}). You should've looked at the block before trying to mine with force=false.",
                    event.position
                );
            };
        }
    }
}

/// Present on entities when they're going to start mining a block next tick.
#[derive(Clone, Component, Debug)]
pub struct MiningQueued {
    pub position: BlockPos,
    pub direction: Direction,
    /// Whether we should mine the block regardless of whether it's reachable.
    pub force: bool,
}
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_mining_queued(
    mut commands: Commands,
    mut attack_block_events: MessageWriter<AttackBlockEvent>,
    mut mine_block_progress_events: MessageWriter<MineBlockProgressEvent>,
    query: Query<
        (
            Entity,
            &MiningQueued,
            &WorldHolder,
            &GameMode,
            &Inventory,
            &ActiveEffects,
            &FluidOnEyes,
            &Physics,
            &Attributes,
            Option<&mut Mining>,
            &mut BlockStatePredictionHandler,
            (
                &mut MineDelay,
                &mut MineProgress,
                &mut MineTicks,
                &mut MineItem,
                &mut MineBlockPos,
            ),
        ),
        Without<Frozen>,
    >,
) {
    for (
        entity,
        mining_queued,
        world_holder,
        &game_mode,
        inventory,
        active_effects,
        fluid_on_eyes,
        physics,
        attributes,
        mut mining,
        mut sequence_number,
        (
            mut mine_delay,
            mut mine_progress,
            mut mine_ticks,
            mut current_mining_item,
            mut current_mining_pos,
        ),
    ) in query
    {
        trace!("handle_mining_queued {mining_queued:?}");
        // 1.21.4 continueDestroyBlock: nothing is broken while the delay
        // after a broken block runs. The request waits for it here instead of
        // being dropped. (A vanilla player can start sooner with a new click,
        // but a bot that does so for every block is what Grim's FastBreak
        // counts: a start less than 6 ticks after a finished block.)
        if **mine_delay > 0 {
            continue;
        }
        commands.entity(entity).remove::<MiningQueued>();

        let world = world_holder.shared.read();
        if check_is_interaction_restricted(&world, mining_queued.position, &game_mode, inventory) {
            continue;
        }
        // TODO (when world border is implemented): vanilla ignores if the block
        // is outside of the worldborder

        if let Some(mining) = &mut mining {
            // this matters if we were previously mining a block without force
            if mining_queued.force {
                mining.force = true;
            }
        }

        if game_mode == GameMode::Creative {
            // In creative mode, first send START_DESTROY_BLOCK packet then
            // immediately finish mining
            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundPlayerAction {
                    action: s_player_action::Action::StartDestroyBlock,
                    pos: mining_queued.position,
                    direction: mining_queued.direction,
                    seq: sequence_number.start_predicting(),
                },
            ));
            commands.trigger(FinishMiningBlockEvent {
                entity,
                position: mining_queued.position,
            });
            **mine_delay = 5;
            commands.trigger(SwingArmEvent { entity });
        } else if mining.is_none()
            || !is_same_mining_target(
                mining_queued.position,
                inventory,
                &current_mining_pos,
                &current_mining_item,
            )
        {
            if mining.is_some()
                && let Some(current_mining_pos) = **current_mining_pos
            {
                // send a packet to stop mining since we just changed target
                commands.trigger(SendGamePacketEvent::new(
                    entity,
                    ServerboundPlayerAction {
                        action: s_player_action::Action::AbortDestroyBlock,
                        pos: current_mining_pos,
                        direction: mining_queued.direction,
                        seq: 0,
                    },
                ));
            }

            let target_block_state = world
                .get_block_state(mining_queued.position)
                .unwrap_or_default();

            // we can't break blocks if they don't have a bounding box
            let block_is_solid = !target_block_state
                .outline_shape(mining_queued.position)
                .is_empty();

            if block_is_solid && **mine_progress == 0. {
                // interact with the block (like note block left click) here
                attack_block_events.write(AttackBlockEvent {
                    entity,
                    position: mining_queued.position,
                });
            }

            let held_item = inventory.held_item();

            if block_is_solid
                && get_mine_progress(
                    &*target_block_state,
                    held_item,
                    fluid_on_eyes,
                    physics,
                    attributes,
                    active_effects,
                ) >= 1.
            {
                // block was broken instantly (instamined)
                commands.trigger(FinishMiningBlockEvent {
                    entity,
                    position: mining_queued.position,
                });
                if mining.is_some() {
                    // the block that was being mined before got its abort
                    // above. Vanilla keeps `isDestroying` here, and goes on
                    // with that block (without a new start) if the crosshair
                    // returns to it; a forced target never leaves it, so it's
                    // dropped instead.
                    commands.entity(entity).remove::<Mining>();
                    **current_mining_pos = None;
                    **current_mining_item = ItemStack::Empty;
                    **mine_progress = 0.;
                }
            } else {
                let mining = Mining {
                    pos: mining_queued.position,
                    dir: mining_queued.direction,
                    force: mining_queued.force,
                };
                trace!("inserting mining component {mining:?} for entity {entity:?}");
                commands.entity(entity).insert(mining);
                **current_mining_pos = Some(mining_queued.position);
                **current_mining_item = held_item.clone();
                **mine_progress = 0.;
                **mine_ticks = 0.;
                mine_block_progress_events.write(MineBlockProgressEvent {
                    entity,
                    position: mining_queued.position,
                    destroy_stage: mine_progress.destroy_stage(),
                });
            }

            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundPlayerAction {
                    action: s_player_action::Action::StartDestroyBlock,
                    pos: mining_queued.position,
                    direction: mining_queued.direction,
                    seq: sequence_number.start_predicting(),
                },
            ));
            commands.trigger(SwingArmEvent { entity });
            // another swing packet gets sent in the same tick in
            // continue_mining_block, vanilla does this too
        }
    }
}

#[derive(Message)]
pub struct MineBlockProgressEvent {
    pub entity: Entity,
    pub position: BlockPos,
    pub destroy_stage: Option<u32>,
}

/// A player left clicked on a block, used for stuff like interacting with note
/// blocks.
#[derive(Message)]
pub struct AttackBlockEvent {
    pub entity: Entity,
    pub position: BlockPos,
}

/// Returns whether the block and item are still the same as when we started
/// mining.
fn is_same_mining_target(
    target_block: BlockPos,
    inventory: &Inventory,
    current_mining_pos: &MineBlockPos,
    current_mining_item: &MineItem,
) -> bool {
    Some(target_block) == current_mining_pos.0
        && is_same_item_same_components(inventory.held_item(), &current_mining_item.0)
}

/// 1.21.4 `ItemStack.isSameItemSameComponents`: the count doesn't matter, and
/// two empty stacks are the same.
fn is_same_item_same_components(a: &ItemStack, b: &ItemStack) -> bool {
    match (a.as_present(), b.as_present()) {
        (None, None) => true,
        (Some(a), Some(b)) => a.is_same_item_and_components(b),
        _ => false,
    }
}

/// The components that say what's being mined, for [`MineTarget::clear`].
#[derive(bevy_ecs::query::QueryData)]
#[query_data(mutable)]
pub struct MineTarget {
    progress: &'static mut MineProgress,
    pos: &'static mut MineBlockPos,
    item: &'static mut MineItem,
}
impl MineTargetItem<'_, '_> {
    /// Forget the block that was being mined, after it broke or the mining
    /// was aborted: [`MineBlockPos`] is `None` whenever nothing is being
    /// mined, so a second stop has nothing to abort.
    fn clear(&mut self) {
        **self.progress = 0.;
        **self.pos = None;
        **self.item = ItemStack::Empty;
    }
}

/// 1.21.4 `MultiPlayerGameMode.stopDestroyBlock`: tell the server that the
/// block at `pos` isn't being mined anymore, and forget it.
fn abort_mining(
    commands: &mut Commands,
    mine_block_progress_events: &mut MessageWriter<MineBlockProgressEvent>,
    entity: Entity,
    pos: BlockPos,
    target: &mut MineTargetItem,
    ticks_since_last_attack: &mut TicksSinceLastAttack,
) {
    commands.trigger(SendGamePacketEvent::new(
        entity,
        ServerboundPlayerAction {
            action: s_player_action::Action::AbortDestroyBlock,
            pos,
            direction: Direction::Down,
            seq: 0,
        },
    ));
    commands.entity(entity).remove::<Mining>();
    target.clear();
    mine_block_progress_events.write(MineBlockProgressEvent {
        entity,
        position: pos,
        destroy_stage: None,
    });
    // `player.resetAttackStrengthTicker()`: the attack cooldown starts over
    **ticks_since_last_attack = 0;
}

/// A component bundle for players that can mine blocks.
#[derive(Bundle, Clone, Default)]
pub struct MineBundle {
    pub delay: MineDelay,
    pub progress: MineProgress,
    pub ticks: MineTicks,
    pub mining_pos: MineBlockPos,
    pub mine_item: MineItem,
}

/// A component that counts down until we start mining the next block.
#[derive(Clone, Component, Debug, Default, Deref, DerefMut)]
pub struct MineDelay(pub u32);

/// A component that stores the progress of the current mining operation.
///
/// This is a value between 0 and 1.
#[derive(Clone, Component, Debug, Default, Deref, DerefMut)]
pub struct MineProgress(pub f32);

impl MineProgress {
    pub fn destroy_stage(&self) -> Option<u32> {
        if self.0 > 0. {
            Some((self.0 * 10.) as u32)
        } else {
            None
        }
    }
}

/// A component that stores the number of ticks that we've been mining the same
/// block for.
///
/// This is a float despite the fact that it should only ever be a round number.
#[derive(Clone, Component, Debug, Default, Deref, DerefMut)]
pub struct MineTicks(pub f32);

/// A component that stores the position of the block we're currently mining.
#[derive(Clone, Component, Debug, Default, Deref, DerefMut)]
pub struct MineBlockPos(pub Option<BlockPos>);

/// A component that contains the item we're currently using to mine, or
/// [`ItemStack::Empty`] if nothing is being mined.
#[derive(Clone, Component, Debug, Default, Deref, DerefMut)]
pub struct MineItem(pub ItemStack);

/// A trigger that's sent when we completed mining a block.
#[derive(EntityEvent)]
pub struct FinishMiningBlockEvent {
    pub entity: Entity,
    pub position: BlockPos,
}

pub fn handle_finish_mining_block_observer(
    finish_mining_block: On<FinishMiningBlockEvent>,
    mut query: Query<(
        &WorldHolder,
        &GameMode,
        &Inventory,
        &PlayerAbilities,
        &PermissionLevel,
        &Position,
        &mut BlockStatePredictionHandler,
    )>,
) {
    let event = finish_mining_block.event();

    let Ok((
        world_holder,
        &game_mode,
        inventory,
        abilities,
        permission_level,
        player_pos,
        mut prediction_handler,
    )) = query.get_mut(finish_mining_block.entity)
    else {
        warn!("FinishMiningBlockEvent for an entity without the mining components");
        return;
    };
    let world = world_holder.shared.read();
    if check_is_interaction_restricted(&world, event.position, &game_mode, inventory) {
        return;
    }

    if game_mode == GameMode::Creative {
        let held_item = inventory.held_item().kind();
        if matches!(held_item, ItemKind::Trident | ItemKind::DebugStick)
            || azalea_registry::tags::items::SWORDS.contains(&held_item)
        {
            return;
        }
    }

    let Some(block_state) = world.get_block_state(event.position) else {
        return;
    };

    let registry_block = block_state.as_block_kind();
    if !can_use_game_master_blocks(abilities, permission_level)
        && matches!(
            registry_block,
            BlockKind::CommandBlock | BlockKind::StructureBlock
        )
    {
        return;
    }
    if block_state == BlockState::AIR {
        return;
    }

    // when we break a waterlogged block we want to keep the water there
    let fluid_state = FluidState::from(block_state);
    let block_state_for_fluid = BlockState::from(fluid_state);
    let old_state = world
        .set_block_state(event.position, block_state_for_fluid)
        .unwrap_or_default();
    prediction_handler.retain_known_server_state(event.position, old_state, **player_pos);
}

/// Abort mining a block.
#[derive(Message)]
pub struct StopMiningBlockEvent {
    pub entity: Entity,
}
pub fn handle_stop_mining_block_event(
    mut events: MessageReader<StopMiningBlockEvent>,
    mut commands: Commands,
    mut mine_block_progress_events: MessageWriter<MineBlockProgressEvent>,
    mut query: Query<(MineTarget, &mut TicksSinceLastAttack, Has<Mining>)>,
    frozen: Query<(), With<Frozen>>,
) {
    for event in events.read() {
        // a frozen player sends no mining packets
        if frozen.contains(event.entity) {
            continue;
        }
        let Ok((mut target, mut ticks_since_last_attack, is_mining)) = query.get_mut(event.entity)
        else {
            warn!("StopMiningBlockEvent for an entity without the mining components");
            continue;
        };
        // a start that's still waiting (for the delay after the last block)
        // is given up too
        commands.entity(event.entity).remove::<MiningQueued>();
        // not mining: nothing to stop (vanilla's `if (this.isDestroying)`)
        let Some(mine_block_pos) = **target.pos else {
            continue;
        };
        if !is_mining {
            // the block is gone or the player looked away without an abort
            // having been sent; there's nothing left for the server to stop
            target.clear();
            continue;
        }
        abort_mining(
            &mut commands,
            &mut mine_block_progress_events,
            event.entity,
            mine_block_pos,
            &mut target,
            &mut ticks_since_last_attack,
        );
    }
}

pub fn decrement_mine_delay(mut query: Query<&mut MineDelay, Without<Frozen>>) {
    for mut mine_delay in &mut query {
        if **mine_delay > 0 {
            **mine_delay -= 1;
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn continue_mining_block(
    mut query: Query<
        (
            Entity,
            &WorldHolder,
            &GameMode,
            &Inventory,
            MineTarget,
            &ActiveEffects,
            &FluidOnEyes,
            &Physics,
            &Attributes,
            &Mining,
            &mut MineDelay,
            &mut MineTicks,
            &mut BlockStatePredictionHandler,
        ),
        Without<Frozen>,
    >,
    mut commands: Commands,
    mut mine_block_progress_events: MessageWriter<MineBlockProgressEvent>,
) {
    for (
        entity,
        world_holder,
        &game_mode,
        inventory,
        mut target,
        active_effects,
        fluid_on_eyes,
        physics,
        attributes,
        mining,
        mut mine_delay,
        mut mine_ticks,
        mut prediction_handler,
    ) in query.iter_mut()
    {
        if **mine_delay > 0 {
            // 1.21.4 continueDestroyBlock: the delay after a broken block
            // (counted down by `decrement_mine_delay`) passes with the arm
            // swinging and nothing else
            commands.trigger(SwingArmEvent { entity });
        } else if game_mode == GameMode::Creative {
            // TODO: worldborder check
            **mine_delay = 5;
            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundPlayerAction {
                    action: s_player_action::Action::StartDestroyBlock,
                    pos: mining.pos,
                    direction: mining.dir,
                    seq: prediction_handler.start_predicting(),
                },
            ));
            commands.trigger(FinishMiningBlockEvent {
                entity,
                position: mining.pos,
            });
            commands.trigger(SwingArmEvent { entity });
        } else if is_same_mining_target(mining.pos, inventory, &target.pos, &target.item) {
            trace!("continue mining block at {:?}", mining.pos);
            let world = world_holder.shared.read();
            let target_block_state = world.get_block_state(mining.pos).unwrap_or_default();

            trace!("target_block_state: {target_block_state:?}");

            if target_block_state.is_air() {
                // vanilla only sets `isDestroying = false` here: no packet
                commands.entity(entity).remove::<Mining>();
                target.clear();
                continue;
            }
            let block = target_block_state.to_trait();
            **target.progress += get_mine_progress(
                block,
                &target.item,
                fluid_on_eyes,
                physics,
                attributes,
                active_effects,
            );

            if **mine_ticks % 4. == 0. {
                // vanilla makes a mining sound here
            }
            **mine_ticks += 1.;

            if **target.progress >= 1. {
                // MiningQueued is removed in case we were doing an infinite
                // loop that repeatedly inserts MiningQueued
                commands.entity(entity).remove::<(Mining, MiningQueued)>();
                trace!("finished mining block at {:?}", mining.pos);
                commands.trigger(FinishMiningBlockEvent {
                    entity,
                    position: mining.pos,
                });
                commands.trigger(SendGamePacketEvent::new(
                    entity,
                    ServerboundPlayerAction {
                        action: s_player_action::Action::StopDestroyBlock,
                        pos: mining.pos,
                        direction: mining.dir,
                        seq: prediction_handler.start_predicting(),
                    },
                ));
                target.clear();
                **mine_ticks = 0.;
                **mine_delay = 5;
            }

            mine_block_progress_events.write(MineBlockProgressEvent {
                entity,
                position: mining.pos,
                destroy_stage: target.progress.destroy_stage(),
            });
            commands.trigger(SwingArmEvent { entity });
        } else {
            // another block, or another item in the hand (also when the block
            // was forced: the server works out its own progress from the item
            // that's held, so going on at the old item's speed would finish
            // too early for it). `handle_mining_queued` aborts and starts
            // over on the next tick, as vanilla's startDestroyBlock does.
            trace!("switching mining target to {:?}", mining.pos);
            commands.entity(entity).insert(MiningQueued {
                position: mining.pos,
                direction: mining.dir,
                force: mining.force,
            });
        }
    }
}

pub fn update_mining_component(
    mut commands: Commands,
    mut mine_block_progress_events: MessageWriter<MineBlockProgressEvent>,
    mut query: Query<
        (
            Entity,
            &mut Mining,
            &HitResultComponent,
            MineTarget,
            &mut TicksSinceLastAttack,
        ),
        Without<Frozen>,
    >,
) {
    for (entity, mut mining, hit_result_component, mut target, mut ticks_since_last_attack) in
        &mut query.iter_mut()
    {
        if let Some(block_hit_result) = hit_result_component.as_block_hit_result_if_not_miss() {
            if mining.force && block_hit_result.block_pos != mining.pos {
                continue;
            }

            if mining.pos != block_hit_result.block_pos {
                debug!(
                    "Updating Mining::pos from {:?} to {:?}",
                    mining.pos, block_hit_result.block_pos
                );
                mining.pos = block_hit_result.block_pos;
            }
            mining.dir = block_hit_result.direction;
        } else {
            if mining.force {
                continue;
            }

            // 1.21.4 Minecraft.continueAttack: with no block under the
            // crosshair, `stopDestroyBlock` tells the server
            debug!("Aborting mining because we're no longer looking at a block");
            match **target.pos {
                Some(pos) => abort_mining(
                    &mut commands,
                    &mut mine_block_progress_events,
                    entity,
                    pos,
                    &mut target,
                    &mut ticks_since_last_attack,
                ),
                None => {
                    commands.entity(entity).remove::<Mining>();
                }
            }
        }
    }
}

//! The handover and the detach.

use azalea::{core::direction::Direction, entity::metadata::AbstractLivingUsingItem};

use super::*;

impl Proxy {
    pub(super) fn handover(&mut self, world: &mut World, bot: Entity, now: Instant) {
        if let Some(a) = self.attach.as_mut().filter(|a| a.spectator_only) {
            a.end = Some(DetachReason::from("spectator only"));
            return;
        }
        // tick H-1: the bot still owns input; neutral input and stop
        // sprinting, so the server's input state is neutral
        // The bot's own senders compare with what they last sent, so that
        // is set to what the server now has: after a detach they send
        // whatever differs from it (the mirror keeps it up to date while the
        // human plays).
        // Like a vanilla client, the bot says only what differs from what
        // the server has: a `PlayerInput` that repeats the last one, or a
        // `StopSprinting` from a player that isn't sprinting, is a packet no
        // vanilla client sends.
        self.set_phase(AttachPhase::PreHandover);
        let neutral = ServerboundPlayerInput::default();
        if world
            .get::<azalea::movement::LastSentInput>(bot)
            .is_some_and(|sent| sent.0 != neutral)
        {
            world.trigger(SendGamePacketEvent::new(bot, neutral.clone()));
            world
                .entity_mut(bot)
                .insert(azalea::movement::LastSentInput(neutral));
        }
        let (was_sprinting, was_shift) = world
            .get::<ClientMovementState>(bot)
            .map_or((false, false), |m| (m.was_sprinting, m.was_shift_key_down));
        if let Some(spawn) = &self.spawn {
            let id = spawn.entity_id();
            let command = |action| ServerboundPlayerCommand {
                id,
                action,
                data: 0,
            };
            if was_sprinting {
                world.trigger(SendGamePacketEvent::new(
                    bot,
                    command(s_player_command::Action::StopSprinting),
                ));
            }
            if was_shift {
                // the 1.21.4 server learns sneaking only from this command
                world.trigger(SendGamePacketEvent::new(
                    bot,
                    command(s_player_command::Action::ReleaseShiftKey),
                ));
            }
            if let Some(mut m) = world.get_mut::<ClientMovementState>(bot) {
                m.was_sprinting = false;
                m.was_shift_key_down = false;
            }
        }
        // what the bot was doing with its hands ends here: the client knows
        // of no block being broken, no item in use and no open container
        let let_go = bot_lets_go(world, bot);
        for packet in let_go {
            world.trigger(SendGamePacketEvent::new(bot, packet));
        }
        if self.armed_now(AttachPhase::PreHandover) {
            self.plugin.port.disarm_for(self.generation);
            self.detach(world, DetachReason::Requested(AttachPhase::PreHandover));
            return;
        }
        // the bot's pathfinder lets go: its goal, path and walk key would
        // survive the attach (a stop sent while the bot is frozen is
        // dropped) and walk the bot on after the detach
        if azalea::pathfinder::force_stop(world, bot) {
            info!(
                "[attach] {}: the bot's pathfinding stopped for the handover",
                self.plugin.port.status_name()
            );
        }
        // tick H: frozen, muted, gated
        let mut replies = world.get::<AutoReplies>(bot).cloned().unwrap_or_default();
        replies.set_all(true);
        world
            .entity_mut(bot)
            .insert((azalea::entity::Frozen, replies, GameplayGate::default()));
        self.exported_gate = 0;
        self.set_controller(world, bot, Controller::Handover);
        self.set_phase(AttachPhase::Handover);
        // block sequence offset K
        let k = world
            .get::<azalea::interact::BlockStatePredictionHandler>(bot)
            .map_or(0, |h| h.seq());
        let own = self.spawn.as_ref().map(SpawnInfo::entity_id);
        let mut sync: Vec<Arc<[u8]>> = Vec::new();
        if let Some(inv) = world.get::<Inventory>(bot) {
            sync.push(game(ClientboundContainerSetContent {
                container_id: 0,
                state_id: inv.inventory_menu_state_id,
                items: inv.inventory_menu.slots(),
                carried_item: inv.carried.clone(),
            }));
            sync.push(game(ClientboundSetHeldSlot {
                slot: u32::from(inv.selected_hotbar_slot),
            }));
        }
        if let Some(p) = self.shadow.one(One::Abilities) {
            sync.push(raw_of(&**p));
        }
        if let Some(p) = self.shadow.one(One::Health) {
            sync.push(raw_of(&**p));
        }
        if let (Some(id), Some(s)) = (own, world.get::<ReplayEntityState>(bot))
            && !s.metadata.is_empty()
        {
            sync.push(game(encode::entity_data(id, &s.metadata)));
        }
        let pos = world
            .get::<LastSentPosition>(bot)
            .map_or(azalea::Vec3::ZERO, |p| **p);
        let look = world
            .get::<azalea::movement::LastSentLookDirection>(bot)
            .map_or_else(
                || world.get::<LookDirection>(bot).copied().unwrap_or_default(),
                |l| LookDirection::new(l.y_rot, l.x_rot),
            );
        let delta = world
            .get::<Physics>(bot)
            .map_or(azalea::Vec3::ZERO, |p| p.velocity);
        sync.push(game(ClientboundPlayerPosition {
            id: self.marks.last_teleport,
            change: PositionMoveRotation {
                pos,
                delta,
                look_direction: look,
            },
            relative: RelativeMovements::all_absolute(),
        }));
        let Some(a) = &mut self.attach else { return };
        a.seq_k = k;
        a.seq_max = k;
        for s in sync {
            a.link.send_raw(s);
        }
        a.ledger.delivered(Kind::Teleport, None);
        a.teleports_delivered += 1;
        a.handover_slot = Some(a.teleports_delivered);
        a.handover_at = Some(now);
        a.moves.clear();
        info!(account = %self.plugin.port.account, "attach: handover at H");
    }

    pub(super) fn confirm_handover(&mut self, world: &mut World, bot: Entity) {
        self.set_controller(world, bot, Controller::Human);
        self.set_phase(AttachPhase::Human);
        let Some(a) = &mut self.attach else { return };
        a.handover_at = None;
        let text = format!("[attach] you control {}", self.plugin.port.status_name());
        a.home = world.get::<Position>(bot).map(|p| (p.x, p.z));
        for f in self
            .plugin
            .port
            .chat_history_frames_before(Instant::now(), false, a.chat_cutoff)
        {
            a.link.send_raw(f);
        }
        a.link.send_raw(game(ClientboundSystemChat {
            content: text.as_str().into(),
            overlay: false,
        }));
        // what the replay lacked: the refresh's result, then the near
        // zone's synthesized data
        let mut notes: Vec<String> = a
            .refresh
            .outcome
            .and_then(refresh::Outcome::notice)
            .into_iter()
            .collect();
        if a.degraded_core {
            let mut t = "[attach] near the bot: entities show only their basic state and equipment (no variants), and block entities the bot keeps no data of are empty".to_owned();
            if self.riding.is_some() {
                t.push_str("; your vehicle shows only its basic state too");
            }
            notes.push(t);
        }
        for t in notes {
            a.link.send_raw(game(ClientboundSystemChat {
                content: t.as_str().into(),
                overlay: false,
            }));
        }
        let reason = format!("attach by {}", a.name);
        let Some(a) = self.attach.as_ref() else {
            return;
        };
        self.intervention(a, InterventionKind::Attach, reason, None);
    }

    fn end_attach(&mut self, a: &mut Attach, text: &str, reason: DetachReason, count: bool) {
        disconnect_client(a, text);
        if count {
            self.plugin.port.count(ctr::DETACHES, 1);
        }
        self.intervention(
            a,
            InterventionKind::Detach,
            reason.to_string(),
            Some(reason),
        );
        if self.watchers.is_empty() {
            let _ = self.plugin.port.take_notices();
            let _ = self.plugin.port.take_client_packets();
            let _ = self.plugin.port.take_commands();
        }
        self.spectate_wanted = false;
        self.plugin.port.release_for(self.generation);
        self.plugin.port.disarm_for(self.generation);
    }

    pub(super) fn detach(&mut self, world: &mut World, reason: DetachReason) {
        let Some(mut a) = self.attach.take() else {
            return;
        };
        a.refresh.abort(&self.plugin.port, Instant::now());
        let bot = self.bot;
        info!(account = %self.plugin.port.account, phase = ?a.phase, "detach: {reason}");
        self.plugin.port.count(ctr::DETACHES, 1);
        if let Some(bot) = bot {
            #[cfg(feature = "fault-injection")]
            if world
                .get_entity_mut(bot)
                .is_ok_and(|mut e| e.take::<PanicInDetach>().is_some())
            {
                panic!("injected panic in the detach");
            }
            let keep = !self.watchers.is_empty();
            self.give_back(world, bot, &mut a, keep);
        }
        let text = format!("[attach] detached: {reason}");
        self.end_attach(&mut a, &text, reason, false);
    }

    /// The detach's steps 1 to 5: the bot answers what the client owed,
    /// owns its actuators again and its body, containers, client
    /// information and block sequence follow what the client left. With
    /// `keep_storage` (spectators watch, or the client becomes one) the
    /// tap, replay storage and reply switches stay on (all unmuted); else
    /// storage goes off.
    pub(super) fn give_back(
        &mut self,
        world: &mut World,
        bot: Entity,
        a: &mut Attach,
        keep_storage: bool,
    ) {
        let in_play = self.bot_state == ConnectionProtocol::Game;
        let mut answered_teleport = false;
        // 1. the bot answers every open Client half, in stream order
        if in_play {
            for (kind, v) in a.ledger.detach() {
                self.plugin
                    .port
                    .count(&format!("{}{{{kind:?}}}", ctr::DETACH_ANSWERED), 1);
                // network-safe: request values came from u32 fields
                let v32 = v as u32;
                match kind {
                    Kind::Teleport => {
                        answered_teleport = true;
                        world.trigger(SendGamePacketEvent::from_proxy(
                            bot,
                            ServerboundAcceptTeleportation { id: v32 },
                        ));
                        let pos = world
                            .get::<Position>(bot)
                            .map_or(azalea::Vec3::ZERO, |p| **p);
                        let look = world.get::<LookDirection>(bot).copied().unwrap_or_default();
                        world.trigger(SendGamePacketEvent::from_proxy(
                            bot,
                            ServerboundMovePlayerPosRot {
                                pos,
                                look_direction: look,
                                flags: Default::default(),
                            },
                        ));
                        // the bot's senders compare with these
                        if let Some(mut l) = world.get_mut::<LastSentPosition>(bot) {
                            **l = pos;
                        }
                        if let Some(mut l) =
                            world.get_mut::<azalea::movement::LastSentLookDirection>(bot)
                        {
                            l.y_rot = look.y_rot();
                            l.x_rot = look.x_rot();
                        }
                    }
                    Kind::Ping => world.trigger(SendGamePacketEvent::from_proxy(
                        bot,
                        ServerboundPong { id: v32 },
                    )),
                    Kind::ChunkBatch => {
                        // what the bot's own reply would say (its batch
                        // timing ran on under the human, only muted)
                        let desired_chunks_per_tick = world
                            .get::<azalea::chunks::ChunkBatchInfo>(bot)
                            .map_or(20., |c| c.desired_chunks_per_tick());
                        world.trigger(SendGamePacketEvent::from_proxy(
                            bot,
                            ServerboundChunkBatchReceived {
                                desired_chunks_per_tick,
                            },
                        ));
                    }
                }
            }
        }
        // 2. the bot owns again; storage off (unless spectators watch), the
        // hook counters exported first
        let was_human = matches!(a.controller, Controller::Human | Controller::Handover);
        // after a complete refresh the storage stays on for a while: a
        // quick attach again replays complete data without one
        let warm_for = self.times.warm_for;
        let complete = in_play
            && !warm_for.is_zero()
            && self.world_changes == a.refresh.world_changes_at_r0
            && matches!(
                a.refresh.outcome,
                Some(refresh::Outcome::Done | refresh::Outcome::Skipped(refresh::Skip::Warm))
            );
        if keep_storage {
            // the spectators keep the tap and the replay storage on
            self.export_hook_counters(world, bot);
            if let Ok(mut e) = world.get_entity_mut(bot) {
                hooks_off(&mut e);
                e.insert(Controller::Bot);
            }
            a.controller = Controller::Bot;
            self.warm = None;
        } else if complete {
            self.storage_off_with(world, bot, true);
            self.warm = Some(Warm {
                until: Instant::now() + warm_for,
                world_changes: self.world_changes,
            });
        } else {
            self.storage_off_now(world, bot);
        }
        if was_human && in_play {
            // 3. body: velocity from the mirror, unless a teleport set
            // it, or the server did (knockback) and the client hasn't
            // moved since: that velocity is still the body's to take
            let last_move = a.moves.back().map(|(_, at)| *at);
            if !answered_teleport && !knockback_is_pending(a.knockback_at, last_move) {
                let v = match (a.moves.front(), a.moves.back()) {
                    (Some((p0, t0)), Some((p1, t1))) if t1 > t0 && t1 - t0 <= 2 => {
                        // network-safe: tick counts are small
                        (*p1 - *p0) * (1. / (t1 - t0) as f64)
                    }
                    _ => azalea::Vec3::ZERO,
                };
                if let Some(mut ph) = world.get_mut::<Physics>(bot) {
                    ph.velocity = v;
                }
            }
            // a bot left dead by the human: Azalea's auto-respawn sends
            // the respawn once Frozen is off
            // 4. what the client was doing with its hands ends here, as
            // it would when its player closes the game: the block being
            // broken, the item in use and the open container. The
            // inventory itself needs nothing: the mirror kept it.
            for packet in client_lets_go(world, bot, a) {
                world.trigger(SendGamePacketEvent::from_proxy(bot, packet));
            }
            // 5. own client information; block sequence above the highest sent
            if let Some(ci) = world.get::<ClientInformation>(bot).cloned() {
                world.trigger(SendGamePacketEvent::from_proxy(
                    bot,
                    ServerboundClientInformation {
                        client_information: ci,
                    },
                ));
            }
            if let Some(mut h) = world.get_mut::<azalea::interact::BlockStatePredictionHandler>(bot)
            {
                h.set_seq_at_least(a.seq_max);
            }
        } else if was_human {
            // the bot is between two play phases: the server has no
            // container of the old one left to close, and the model
            // mustn't keep one open into the next
            if let Some(mut inv) = world.get_mut::<Inventory>(bot)
                && inv.id != 0
            {
                inv.close_container();
            }
        }
    }

    /// The bot's session ended while attached (the client is disconnected;
    /// reconnecting the bot is up to its owner).
    pub(super) fn session_ended(&mut self, reason: Option<String>) {
        self.ended = true;
        self.warm = None;
        self.end_watchers(DetachReason::SessionEnded);
        // the engine's disconnect cleanup takes the lazy components off; the
        // next session's login sends the real client information
        self.lazy_off();
        self.guard.session_ended();
        let Some(mut a) = self.attach.take() else {
            return;
        };
        a.refresh.abort(&self.plugin.port, Instant::now());
        let server = reason.unwrap_or_else(|| "connection closed".into());
        let text = format!(
            "[attach] {} lost its session: {server}. Attach again when the server list shows it in play.",
            self.plugin.port.status_name()
        );
        self.end_attach(&mut a, &text, DetachReason::SessionEnded, true);
    }
}

/// Whether a velocity the server set (at client tick `knockback_at`) is
/// still the body's to take: the client hasn't sent a position since
/// (`last_move`, the tick of its latest one), so no move of its own has
/// that push in it yet.
fn knockback_is_pending(knockback_at: Option<u64>, last_move: Option<u64>) -> bool {
    knockback_at.is_some_and(|knocked| last_move.is_none_or(|moved| knocked >= moved))
}

/// `ReleaseUseItem` as 1.21.4 `MultiPlayerGameMode.releaseUsingItem` sends
/// it.
fn release_use_item() -> ServerboundGamePacket {
    ServerboundPlayerAction {
        action: s_player_action::Action::ReleaseUseItem,
        pos: azalea::BlockPos::new(0, 0, 0),
        direction: Direction::Down,
        seq: 0,
    }
    .into_variant()
}

/// `AbortDestroyBlock` as 1.21.4 `MultiPlayerGameMode.stopDestroyBlock`
/// sends it.
fn abort_destroy_block(pos: azalea::BlockPos) -> ServerboundGamePacket {
    ServerboundPlayerAction {
        action: s_player_action::Action::AbortDestroyBlock,
        pos,
        direction: Direction::Down,
        seq: 0,
    }
    .into_variant()
}

/// Close the container the model has open, if any. On detach (`from_client`),
/// also close window 0 if the human left items on the cursor or in the 2x2
/// crafting grid, so the server drops/returns them cleanly.
fn close_open_container(
    world: &mut World,
    bot: Entity,
    from_client: bool,
) -> Option<ServerboundGamePacket> {
    let mut inv = world.get_mut::<Inventory>(bot)?;
    if inv.id == 0 {
        let player = inv.inventory_menu.as_player();
        let has_crafting = from_client
            && (inv.carried.is_present() || player.craft.iter().any(|s| s.is_present()));
        if !has_crafting {
            return None;
        }
        inv.carried = azalea::inventory::ItemStack::Empty;
        let player_mut = inv.inventory_menu.as_player_mut();
        player_mut.craft_result = azalea::inventory::ItemStack::Empty;
        player_mut.craft.fill(azalea::inventory::ItemStack::Empty);
        inv.close_container();
        return Some(ServerboundContainerClose { container_id: 0 }.into_variant());
    }
    let close = ServerboundContainerClose {
        container_id: inv.id,
    };
    inv.close_container();
    Some(close.into_variant())
}

/// The handover's last packets from the bot itself (H-1): it stops breaking
/// its block, lets go of the item it uses and closes its container, each
/// only if there is one. The attached client starts with free hands and no
/// screen, and the server must agree.
///
/// The bot's own stop (`StopMiningBlockEvent`) would run in a later
/// schedule, when the bot is frozen and sends nothing; so the mining
/// components are cleared here.
fn bot_lets_go(world: &mut World, bot: Entity) -> Vec<ServerboundGamePacket> {
    use azalea::mining::{MineBlockPos, MineItem, MineProgress, Mining, MiningQueued};
    let mut out = Vec::new();
    let mut e = world.entity_mut(bot);
    let mining = e.take::<Mining>();
    e.remove::<MiningQueued>();
    if let Some(mining) = mining {
        out.push(abort_destroy_block(mining.pos));
    }
    if let Some(mut p) = e.get_mut::<MineProgress>() {
        **p = 0.;
    }
    if let Some(mut p) = e.get_mut::<MineBlockPos>() {
        **p = None;
    }
    if let Some(mut i) = e.get_mut::<MineItem>() {
        **i = azalea::inventory::ItemStack::Empty;
    }
    if e.get::<AbstractLivingUsingItem>().is_some_and(|u| **u) {
        out.push(release_use_item());
    }
    out.extend(close_open_container(world, bot, false));
    out
}

/// How long after the client's `UseItem` the server's flag for it may still
/// be on its way to the bot, in client ticks.
const USE_ITEM_FLAG_TICKS: u64 = 2;

/// The detach's packets for what the client left open (step 4): the block it
/// was breaking, if that block is still as it was (a block that broke at
/// once was never "being broken" for the server); the item it uses, if the
/// server says so or hasn't had the time to; its container.
fn client_lets_go(world: &mut World, bot: Entity, a: &Attach) -> Vec<ServerboundGamePacket> {
    let mut out = Vec::new();
    if let Some((pos, state)) = a.mining
        && block_state_at(world, bot, pos) == Some(state)
    {
        out.push(abort_destroy_block(pos));
    }
    let server_says_using = world
        .get::<AbstractLivingUsingItem>(bot)
        .is_some_and(|u| **u);
    if a.use_item_at.is_some_and(|at| {
        server_says_using || a.tick_ends.saturating_sub(at) <= USE_ITEM_FLAG_TICKS
    }) {
        out.push(release_use_item());
    }
    out.extend(close_open_container(world, bot, true));
    out
}

/// The block at `pos` in the bot's world.
pub(super) fn block_state_at(
    world: &World,
    bot: Entity,
    pos: azalea::BlockPos,
) -> Option<azalea::block::BlockState> {
    world
        .get::<WorldHolder>(bot)?
        .shared
        .read()
        .get_block_state(pos)
}

#[cfg(test)]
mod tests {
    use azalea::{
        inventory::{ItemStack, Menu},
        mining::{MineBlockPos, MineItem, MineProgress, Mining, MiningQueued},
        registry::builtin::{ItemKind, MenuKind},
    };

    use super::*;

    /// At H-1 the bot went on breaking its block, using its item and
    /// holding its container open as far as the server knew, while the
    /// client took over with free hands. The bot ends each of them first,
    /// with the packets a vanilla client sends, and none for what it wasn't
    /// doing.
    #[test]
    fn the_bot_lets_go_of_what_its_hands_were_doing() {
        let mut world = World::new();
        let pos = azalea::BlockPos::new(3, 64, -2);
        let mut inventory = Inventory::default();
        inventory.open_container(5, Menu::from_kind(MenuKind::Generic9x3), Default::default());
        let busy = world
            .spawn((
                Mining {
                    pos,
                    dir: Direction::North,
                    force: false,
                },
                MiningQueued {
                    position: pos,
                    direction: Direction::North,
                    force: false,
                },
                MineProgress(0.4),
                MineBlockPos(Some(pos)),
                MineItem(ItemStack::new(ItemKind::IronPickaxe, 1)),
                AbstractLivingUsingItem(true),
                inventory,
            ))
            .id();
        let sent = bot_lets_go(&mut world, busy);
        assert_eq!(
            sent,
            [
                abort_destroy_block(pos),
                release_use_item(),
                ServerboundContainerClose { container_id: 5 }.into_variant(),
            ]
        );
        let e = world.entity(busy);
        assert!(!e.contains::<Mining>() && !e.contains::<MiningQueued>());
        assert_eq!(**e.get::<MineProgress>().unwrap(), 0.);
        assert_eq!(**e.get::<MineBlockPos>().unwrap(), None);
        assert_eq!(**e.get::<MineItem>().unwrap(), ItemStack::Empty);
        let inventory = e.get::<Inventory>().unwrap();
        assert_eq!(inventory.id, 0);
        assert!(inventory.container_menu.is_none());

        // idle hands: nothing is sent (the inventory menu is not "open")
        let idle = world
            .spawn((
                MineProgress(0.),
                // a block the bot finished or lost: not being broken
                MineBlockPos(Some(pos)),
                AbstractLivingUsingItem(false),
                Inventory::default(),
            ))
            .id();
        assert!(bot_lets_go(&mut world, idle).is_empty());
    }

    /// The detach set the body's velocity from the client's last two
    /// moves, or to zero, also right after the server had pushed the player
    /// (knockback): the bot went on as if it was never hit.
    #[test]
    fn a_knockback_the_client_hasnt_moved_with_is_kept() {
        // no knockback: the mirror's velocity
        assert!(!knockback_is_pending(None, None));
        assert!(!knockback_is_pending(None, Some(7)));
        // a knockback and no move at all, or none since
        assert!(knockback_is_pending(Some(3), None));
        assert!(knockback_is_pending(Some(9), Some(7)));
        assert!(knockback_is_pending(Some(7), Some(7)), "the same tick");
        // the client moved after it: its moves have it
        assert!(!knockback_is_pending(Some(3), Some(7)));
    }

    #[test]
    fn detach_closes_inventory_when_cursor_or_crafting_has_items() {
        let mut world = World::new();
        let mut inv = Inventory::default();
        inv.carried = ItemStack::new(ItemKind::Diamond, 1);
        inv.inventory_menu.as_player_mut().craft[0] = ItemStack::new(ItemKind::OakPlanks, 2);
        let bot = world.spawn(inv).id();
        // Handover (from_client = false) leaves window 0 alone; detach closes
        // it.
        assert_eq!(close_open_container(&mut world, bot, false), None);
        assert_eq!(
            close_open_container(&mut world, bot, true),
            Some(ServerboundContainerClose { container_id: 0 }.into_variant())
        );
        let inv = world.entity(bot).get::<Inventory>().unwrap();
        assert!(!inv.carried.is_present());
        assert!(
            inv.inventory_menu
                .as_player()
                .craft
                .iter()
                .all(|s| !s.is_present())
        );
    }

    #[test]
    fn the_hand_packets_are_vanillas() {
        let ServerboundGamePacket::PlayerAction(release) = release_use_item() else {
            panic!()
        };
        // 1.21.4 `releaseUsingItem`: BlockPos.ZERO, Direction.DOWN, no
        // sequence
        assert_eq!(
            (release.pos, release.direction, release.seq),
            (azalea::BlockPos::new(0, 0, 0), Direction::Down, 0)
        );
        let pos = azalea::BlockPos::new(1, 2, 3);
        let ServerboundGamePacket::PlayerAction(abort) = abort_destroy_block(pos) else {
            panic!()
        };
        assert_eq!(
            (abort.action, abort.pos, abort.direction, abort.seq),
            (
                s_player_action::Action::AbortDestroyBlock,
                pos,
                Direction::Down,
                0
            )
        );
    }
}

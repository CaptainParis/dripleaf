//! The handover and the detach.

use super::*;

impl Proxy {
    pub(super) fn handover(&mut self, world: &mut World, bot: Entity, now: Instant) {
        // tick H-1: the bot still owns input; neutral input and stop
        // sprinting, so the server's input state is neutral
        // The bot's own senders compare with what they last sent, so that
        // is set to what the server now has: after a detach they send
        // whatever differs from it (the mirror keeps it up to date while the
        // human plays).
        self.set_phase(AttachPhase::PreHandover);
        world.trigger(SendGamePacketEvent::new(
            bot,
            ServerboundPlayerInput::default(),
        ));
        world
            .entity_mut(bot)
            .insert(azalea::movement::LastSentInput(
                ServerboundPlayerInput::default(),
            ));
        let was_shift = world
            .get::<ClientMovementState>(bot)
            .is_some_and(|m| m.was_shift_key_down);
        if let Some(spawn) = &self.spawn {
            let id = spawn.entity_id();
            let command = |action| ServerboundPlayerCommand {
                id,
                action,
                data: 0,
            };
            world.trigger(SendGamePacketEvent::new(
                bot,
                command(s_player_command::Action::StopSprinting),
            ));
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
        if self.armed_now(AttachPhase::PreHandover) {
            self.plugin.port.disarm_for(self.generation);
            self.detach(world, "detach requested at PreHandover".into());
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
            sync.push(game(ClientboundSetEntityData {
                id,
                packed_items: azalea::entity::EntityMetadataItems(
                    s.metadata
                        .iter()
                        .map(|(i, v)| azalea::entity::EntityDataItem {
                            index: *i,
                            value: v.clone(),
                        })
                        .collect(),
                ),
            }));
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
            let mut t = "[attach] near the bot: item frames and paintings are not shown, entities show no equipment or metadata, campfires and pots are empty".to_owned();
            if self.riding.is_some() {
                t.push_str("; your vehicle shows no metadata");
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
        let i = Intervention {
            account: self.plugin.port.account.clone(),
            kind: InterventionKind::Attach,
            uuid: a.uuid,
            name: a.name.clone(),
            reason,
            phase: AttachPhase::Human,
            at: now_ms(),
        };
        info!(account = %i.account, "intervention: {} ({})", "attach", i.reason);
        self.plugin.port.intervention(i);
    }

    pub(super) fn detach(&mut self, world: &mut World, reason: String) {
        let Some(mut a) = self.attach.take() else {
            return;
        };
        a.refresh.abort(&self.plugin.port, Instant::now());
        let bot = self.bot;
        info!(account = %self.plugin.port.account, phase = ?a.phase, "detach: {reason}");
        self.plugin.port.count(ctr::DETACHES, 1);
        let in_play = self.bot_state == ConnectionProtocol::Game;
        let mut answered_teleport = false;
        if let Some(bot) = bot {
            #[cfg(feature = "fault-injection")]
            if world
                .get_entity_mut(bot)
                .is_ok_and(|mut e| e.take::<PanicInDetach>().is_some())
            {
                panic!("injected panic in the detach");
            }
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
                            if let Some(mut l) = world.get_mut::<LastSentPosition>(bot) {
                                **l = pos;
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
            // 2. the bot owns again; storage off, the hook counters
            // exported first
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
            if complete {
                self.storage_off_with(world, bot, true);
                self.warm = Some(Warm {
                    until: Instant::now() + warm_for,
                    world_changes: self.world_changes,
                });
            } else {
                self.storage_off_now(world, bot);
            }
            if was_human && in_play {
                // 3. body: velocity from the mirror unless a teleport set it
                if !answered_teleport {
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
                // 4. containers and the cursor
                if a.inventory_touched {
                    resync_inventory(world, bot);
                }
                // 5. own client information; block sequence above the highest
                //    sent
                if let Some(ci) = world.get::<ClientInformation>(bot).cloned() {
                    world.trigger(SendGamePacketEvent::from_proxy(
                        bot,
                        ServerboundClientInformation {
                            client_information: ci,
                        },
                    ));
                }
                if let Some(mut h) =
                    world.get_mut::<azalea::interact::BlockStatePredictionHandler>(bot)
                {
                    h.set_seq_at_least(a.seq_max);
                }
            } else if was_human {
                self.deferred_resync = a.inventory_touched;
            }
        }
        let text = format!("[attach] detached: {reason}");
        disconnect_client(&mut a, &text);
        self.intervention(&a, InterventionKind::Detach, reason);
        // notices raised for this pilot don't reach the next one
        let _ = self.plugin.port.take_notices();
        self.plugin.port.release_for(self.generation);
        self.plugin.port.disarm_for(self.generation);
    }

    /// The bot's session ended while attached (the client is disconnected;
    /// reconnecting the bot is up to its owner).
    pub(super) fn session_ended(&mut self, reason: Option<String>) {
        self.ended = true;
        self.warm = None;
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
        disconnect_client(&mut a, &text);
        self.plugin.port.count(ctr::DETACHES, 1);
        self.intervention(&a, InterventionKind::Detach, "session ended".into());
        // notices raised for this pilot don't reach the next one
        let _ = self.plugin.port.take_notices();
        self.plugin.port.release_for(self.generation);
        self.plugin.port.disarm_for(self.generation);
    }
}

/// A resync click (fresh contents, carried item and state id from the
/// server), then a close: the server puts a carried stack back into the
/// inventory (detach step 4).
pub(super) fn resync_inventory(world: &mut World, bot: Entity) {
    let Some(inv) = world.get::<Inventory>(bot) else {
        return;
    };
    let click = ServerboundContainerClick {
        container_id: inv.id,
        state_id: inv.state_id.wrapping_add(32767) & 32767,
        slot_num: -1,
        button_num: 0,
        click_type: azalea::inventory::operations::ClickType::Pickup,
        changed_slots: Default::default(),
        carried_item: inv.carried.clone(),
    };
    let close = ServerboundContainerClose {
        container_id: inv.id,
    };
    world.trigger(SendGamePacketEvent::from_proxy(bot, click));
    world.trigger(SendGamePacketEvent::from_proxy(bot, close));
    if let Some(mut inv) = world.get_mut::<Inventory>(bot) {
        inv.container_menu = None;
        inv.container_menu_title = None;
        inv.id = 0;
        inv.state_id = inv.inventory_menu_state_id;
    }
}

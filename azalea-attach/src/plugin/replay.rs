//! The replay's progress and the T0 snapshot.

use super::*;

impl Proxy {
    /// Replay and handover progress.
    pub(super) fn advance(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let bot_in_play = self.bot_state == ConnectionProtocol::Game && self.spawn.is_some();
        let epoch = self.marks.epoch;
        if self
            .attach
            .as_ref()
            .is_some_and(|a| a.replay.stage == Stage::Refresh)
        {
            self.refresh_step(world, bot, now);
        }
        let login_complete = self.shadow.login().complete;
        let Some(a) = &mut self.attach else { return };
        match a.replay.stage {
            Stage::Refresh => {
                // the client waits in the hold meanwhile; its cap names
                // what it waited for
                if now.duration_since(a.since) >= self.times.hold_cap {
                    let secs = self.times.hold_cap.as_secs();
                    a.end = Some(DetachReason::from(if bot_in_play {
                        format!("the world refresh didn't end within {secs} s")
                    } else {
                        format!("bot still not in play after {secs} s")
                    }));
                } else if now >= a.hold_ka {
                    a.hold_ka = now + HOLD_KEEPALIVE;
                    a.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                        azalea::protocol::packets::config::ClientboundKeepAlive { id: now_ms() },
                    )));
                }
            }
            Stage::Hold if bot_in_play && !login_complete => {
                // the incomplete login set refusal: in play without a
                // finished configuration phase, nothing complete to replay
                // (a new phase in progress keeps the bot out of play: that
                // is the hold below)
                self.plugin.port.count(ctr::LOGIN_INCOMPLETE, 1);
                a.end = Some(DetachReason::from(LOGIN_INCOMPLETE_TEXT));
            }
            Stage::Hold => {
                if bot_in_play && !self.shadow.config_replay().is_empty() {
                    // first the configuration replay
                    for p in self.shadow.config_replay() {
                        a.link.send_raw(p.raw.clone());
                    }
                    a.link
                        .send_raw(raw_of(&ClientboundConfigPacket::FinishConfiguration(
                            ClientboundFinishConfiguration,
                        )));
                    a.finish_pending = true;
                    a.replay.config_sent = true;
                    a.replay.stage = Stage::Config;
                    a.replay.last_progress = now;
                } else if now.duration_since(a.since) >= self.times.hold_cap {
                    a.end = Some(DetachReason::from(format!(
                        "bot still not in play after {} s",
                        self.times.hold_cap.as_secs()
                    )));
                } else if now >= a.hold_ka {
                    a.hold_ka = now + HOLD_KEEPALIVE;
                    a.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                        azalea::protocol::packets::config::ClientboundKeepAlive { id: now_ms() },
                    )));
                }
            }
            Stage::Config | Stage::RestartAck => {
                if now.duration_since(a.replay.last_progress) >= STALL_CAP {
                    a.end = Some(DetachReason::from("no replay progress for 10 s"));
                }
                if a.replay.stage == Stage::RestartAck
                    && a.link_state == LinkState::Play
                    && a.replay.restarts > RESTARTS_CAP
                {
                    a.end = Some(DetachReason::from(
                        "bot changed world 3 times during the attach",
                    ));
                } else if a.replay.stage == Stage::RestartAck
                    && a.link_state == LinkState::Play
                    && !a.replay.config_sent
                {
                    // send the proxy's own StartConfiguration once
                    a.link.drop_unsent();
                    a.live.clear();
                    a.link.send_raw(game(ClientboundStartConfiguration));
                    a.ledger.commit_start_configuration();
                    a.teleports_consumed = a.teleports_delivered;
                    a.replay.config_sent = true;
                    a.phase = AttachPhase::Config;
                    self.plugin
                        .port
                        .set_phase_for(self.generation, AttachPhase::Config);
                }
            }
            Stage::Chunks => {
                #[cfg(feature = "fault-injection")]
                {
                    let until = world.get_mut::<HoldReplay>(bot).map(|mut h| {
                        let hold = h.hold;
                        *h.until.get_or_insert(now + hold)
                    });
                    if until.is_some_and(|u| now < u) {
                        return;
                    }
                    if until.is_some() {
                        world.entity_mut(bot).remove::<HoldReplay>();
                    }
                }
                let holder = world.get::<WorldHolder>(bot).map(|h| {
                    let w = h.shared.read();
                    (h.partial.clone(), w.replay, w.chunks.min_y())
                });
                let mut degraded = crate::degraded::ChunkDegraded::default();
                let mut degraded_chunks = 0u64;
                let encoded = match holder {
                    Some((partial, counts, min_y)) => {
                        let mut sink = LinkSink {
                            link: &mut a.link,
                            t0: Instant::now(),
                        };
                        chunk_slice(
                            a.replay.epoch,
                            epoch,
                            &mut a.replay.chunks,
                            &mut sink,
                            |pos| {
                                let partial = partial.read();
                                partial.chunks.limited_get(&pos).map(|c| {
                                    let c = c.read();
                                    let (p, d) = encode::chunk_packet_at(
                                        pos,
                                        &c,
                                        min_y,
                                        counts.storage_epoch,
                                        counts.sign_epoch,
                                        &self.shadow,
                                    );
                                    if d.degraded {
                                        degraded_chunks += 1;
                                        degraded.without_data += d.without_data;
                                        degraded.signs_blank += d.signs_blank;
                                    }
                                    game(p)
                                })
                            },
                        )
                    }
                    None if a.replay.epoch != epoch => None,
                    None => Some(0),
                };
                self.plugin
                    .port
                    .count(ctr::DEGRADED_CHUNKS, degraded_chunks);
                if degraded.without_data > 0 || degraded.signs_blank > 0 {
                    a.degraded_core = true;
                    self.plugin.port.count(
                        "proxy_degraded_block_entities_total",
                        u64::from(degraded.without_data),
                    );
                    self.plugin.port.count(
                        "proxy_degraded_signs_blank_total",
                        u64::from(degraded.signs_blank),
                    );
                }
                match encoded {
                    // never read the new world's chunks for an old replay
                    None => return,
                    Some(0) => {}
                    Some(_) => a.replay.last_progress = now,
                }
                if a.replay.chunks.is_empty() {
                    for t in std::mem::take(&mut a.replay.tail) {
                        a.link.send_raw(t);
                    }
                    a.replay.stage = Stage::Rest;
                    a.phase = AttachPhase::Rest;
                    self.plugin
                        .port
                        .set_phase_for(self.generation, AttachPhase::Rest);
                } else if now.duration_since(a.replay.last_progress) >= STALL_CAP {
                    a.end = Some(DetachReason::from("no replay progress for 10 s"));
                }
            }
            Stage::Rest => {
                if a.link.queued_frames() == 0 {
                    a.replay.stage = Stage::Done;
                }
            }
            Stage::Replaced => {
                if a.link_state == LinkState::Play && a.replay.login_delivered {
                    a.replay.stage = Stage::Done;
                }
            }
            Stage::Done => {}
        }
        // handover
        let Some(a) = &mut self.attach else { return };
        if a.replay.stage == Stage::Done
            && a.controller == Controller::Replay
            && a.link_state == LinkState::Play
            && bot_in_play
            && a.live.bytes() < HANDOVER_QUEUE
            && a.link.unsent() < HANDOVER_QUEUE
        {
            self.handover(world, bot, now);
        }
        if let Some(a) = &mut self.attach
            && a.controller == Controller::Handover
            && a.handover_at
                .is_some_and(|h| now.duration_since(h) >= CONFIRM_CAP)
        {
            a.end = Some(DetachReason::from("no handover confirm within 2 s"));
        }
        // the handover wait: bounded however the client reads
        if let Some(a) = &mut self.attach
            && a.controller == Controller::Replay
        {
            if matches!(a.replay.stage, Stage::Rest | Stage::Replaced | Stage::Done) {
                let (unsent, live) = (a.link.unsent(), a.live.bytes());
                let queued = unsent + live;
                // a server reconfiguration (`Replaced`) keeps the start: a
                // reconfiguration loop must not extend the wait
                let since = *a.replay.handover_wait.get_or_insert(now);
                let window = self.times.handover_cap;
                let s = &mut a.replay.handover_samples;
                if s.back()
                    .is_none_or(|&(t, _)| now.duration_since(t) >= window / 20)
                {
                    s.push_back((now, queued));
                }
                // keep the newest sample at least one window old, and later
                // ones
                while s.len() >= 2 && now.duration_since(s[1].0) >= window {
                    s.pop_front();
                }
                let then = s
                    .front()
                    .filter(|&&(t, _)| now.duration_since(t) >= window)
                    .map(|&(_, q)| q);
                // the queue blocks the handover in `Rest` (its frames not all
                // out) or while unsent or live is over the handover bound
                // (as the handover tests them); else the wait is for the
                // bot's world or the client link's state
                let queue_blocks = a.replay.stage == Stage::Rest
                    || unsent >= HANDOVER_QUEUE
                    || live >= HANDOVER_QUEUE;
                let stage = a.replay.stage;
                if now.duration_since(since) >= self.times.handover_total {
                    a.end = Some(DetachReason::from(format!(
                        "no handover within {} s ({stage:?}; {} KiB still to send to the client); attach again",
                        self.times.handover_total.as_secs(),
                        queued >> 10
                    )));
                } else if let Some(then) = then
                    && queued + HANDOVER_PROGRESS > then
                {
                    a.end = Some(DetachReason::from(if queue_blocks {
                        format!(
                            "the handover is not converging: {} KiB to send to the client now, {} KiB {} s ago ({stage:?}); attach again",
                            queued >> 10,
                            then >> 10,
                            window.as_secs()
                        )
                    } else {
                        format!(
                            "no handover progress for {} s ({stage:?}; the bot's world or the client not yet in play)",
                            window.as_secs()
                        )
                    }));
                }
            } else {
                a.replay.handover_samples.clear();
            }
        }
    }

    /// T0: every non-idempotent piece of state encoded in this one run;
    /// chunks listed for the lazy encoder.
    pub(super) fn snapshot(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let Some(spawn) = self.spawn.clone() else {
            return;
        };
        if self.attach.as_ref().is_some_and(|a| a.spectator_only) {
            self.anchor_to_watcher(world, bot, now);
            return;
        }
        let cutoff = self.plugin.port.chat_seq();
        let Some(a) = &mut self.attach else { return };
        a.chat_cutoff = cutoff;
        a.link.drop_unsent();
        a.live.clear();
        let mut early: Vec<Arc<[u8]>> = Vec::new();
        let one = |k: One| self.shadow.one(k).map(|p| raw_of(&**p));
        for p in spawn.login_packets() {
            early.push(raw_of(&p));
        }
        early.extend(one(One::Difficulty));
        early.extend(one(One::Abilities));
        let inv = world.get::<Inventory>(bot);
        let held = inv.map_or(0, |i| i.selected_hotbar_slot);
        early.push(game(ClientboundSetHeldSlot {
            slot: u32::from(held),
        }));
        // a reload's tags before its recipes, as the server sent them
        // (1.21.4 `PlayerList.reloadResources`)
        early.extend(self.shadow.login().tags.as_ref().map(|e| e.raw.clone()));
        early.extend(self.shadow.login().recipes.as_ref().map(|e| e.raw.clone()));
        for p in spawn.own_events() {
            early.push(raw_of(&p));
        }
        // the replay's early position (a Proxy ledger entry): the client
        // places its player and loads the chunks around it
        let pos = world.get::<LastSentPosition>(bot).map_or_else(
            || {
                world
                    .get::<Position>(bot)
                    .map_or(azalea::Vec3::ZERO, |p| **p)
            },
            |p| **p,
        );
        let look = world.get::<LookDirection>(bot).copied().unwrap_or_default();
        let delta = world
            .get::<Physics>(bot)
            .map_or(azalea::Vec3::ZERO, |p| p.velocity);
        early.push(game(ClientboundPlayerPosition {
            id: self.marks.last_teleport,
            change: PositionMoveRotation {
                pos,
                delta,
                look_direction: look,
            },
            relative: RelativeMovements::all_absolute(),
        }));
        a.ledger.delivered(Kind::Teleport, None);
        a.teleports_delivered += 1;
        early.extend(
            self.shadow
                .login()
                .server_data
                .as_ref()
                .map(|e| e.raw.clone()),
        );
        for part in encode::tab_list(tab_entries(world, bot), TAB_LIST_PART) {
            early.push(game(part));
        }
        // the radius recorded at R0, before L, when this attach lowered it in
        // this world (a restoring frame after T0 goes live)
        let radius = a.refresh.replay_radius(self.marks.epoch);
        let (state, center) = world_state(&self.shadow, &spawn, radius, world, bot, now);
        early.extend(state);
        if let Some(inv) = world.get::<Inventory>(bot) {
            early.push(game(ClientboundContainerSetContent {
                container_id: 0,
                state_id: inv.inventory_menu_state_id,
                items: inv.inventory_menu.slots(),
                carried_item: inv.carried.clone(),
            }));
        }
        let own_id = spawn.entity_id();
        if let Some(s) = world.get::<ReplayEntityState>(bot)
            && !s.metadata.is_empty()
        {
            early.push(game(encode::entity_data(own_id, &s.metadata)));
        }
        early.extend(one(One::Health));
        early.extend(one(One::Experience));
        // commands from the engine's tree, which the bot keeps for signing
        // (not kept by the proxy)
        // (only a tree received after the bot's latest Login: the engine's
        // outlives a transfer to another backend)
        if self.commands_since_login {
            early.extend(
                world
                    .get::<azalea::secure_chat::CommandTree>(bot)
                    .map(|t| game(ClientboundGamePacket::Commands((*t.0).clone()))),
            );
        }
        if let Some(s) = world.get::<ReplayEntityState>(bot)
            && !s.attributes.is_empty()
        {
            early.push(game(
                azalea::protocol::packets::game::ClientboundUpdateAttributes {
                    entity_id: own_id,
                    values: s.attributes.clone(),
                },
            ));
        }
        for e in early {
            a.link.send_raw(e);
        }

        // the chunk set: loaded at T0, nearest first
        a.replay.chunks = chunk_set(world, bot, center);

        // the tail: entities, links, maps, own effects and cooldowns, HUD
        let found = replay_entities(world, bot, &self.shadow, self.riding.as_ref(), own_id);
        let mut tail: Vec<Arc<[u8]>> = found.entities.iter().map(raw_of).collect();
        let mut links = found.links;
        let (degraded_entities, vehicle_spawned, mounted) =
            (found.degraded, found.vehicle_spawned, found.mounted);
        self.plugin
            .port
            .count(ctr::DEGRADED_ENTITIES, degraded_entities);
        if let Some(s) = world.get::<ReplayEntityState>(bot) {
            links.extend(encode::entity_links(own_id, s));
        }
        // the bot rides a vehicle whose own state didn't say so (it wasn't
        // re-tracked): the client is mounted from what the proxy saw, or it
        // would stand inside its vehicle and send its own moves
        if let Some(r) = self.riding.as_ref()
            && vehicle_spawned
            && !mounted
        {
            links.push(ClientboundGamePacket::SetPassengers(
                ClientboundSetPassengers {
                    vehicle: r.vehicle,
                    passengers: r.passengers.clone(),
                },
            ));
        }
        tail.extend(links.iter().map(raw_of));
        tail.extend(self.shadow.maps().iter().map(raw_of));
        tail.extend(self.shadow.own_player(now).iter().map(raw_of));
        tail.extend(self.shadow.hud(now).iter().map(raw_of));
        let a = self.attach.as_mut().expect("attach");
        a.degraded_core |= degraded_entities > 0;
        // S0 is freed at T0
        a.refresh.s0 = Vec::new();
        a.replay.tail = tail;
        a.replay.epoch = self.marks.epoch;
        // the client loads the replay's level and says so; the bot said it
        // for this one long ago
        a.expect_player_loaded_swallow = true;
        a.replay.stage = Stage::Chunks;
        a.replay.last_progress = now;
        a.replay.handover_wait = None;
        a.replay.handover_samples.clear();
        a.phase = AttachPhase::Chunks;
        self.plugin
            .port
            .set_phase_for(self.generation, AttachPhase::Chunks);
    }
}

/// The world around the bot after the tab list, as a direct join has it:
/// view and simulation distance, the chunk cache centre (returned too),
/// the border, time, spawn, weather, the wait for chunks, the tick rate.
pub(super) fn world_state(
    shadow: &Shadow,
    spawn: &SpawnInfo,
    radius: Option<u32>,
    world: &World,
    bot: Entity,
    now: Instant,
) -> (Vec<Arc<[u8]>>, ChunkPos) {
    let one = |k: One| shadow.one(k).map(|p| raw_of(&**p));
    let mut early: Vec<Arc<[u8]>> = Vec::new();
    for p in spawn.view_packets_with(radius) {
        early.push(raw_of(&p));
    }
    let center = world
        .get::<WorldHolder>(bot)
        .map(|h| h.partial.read().chunks.view_center())
        .unwrap_or(ChunkPos::new(0, 0));
    early.push(game(ClientboundSetChunkCacheCenter {
        x: center.x,
        z: center.z,
    }));
    if let Some(b) = shadow.border(now) {
        early.push(game(b));
    }
    early.extend(one(One::Time));
    early.extend(one(One::SpawnPosition));
    early.extend(one(One::Rain));
    early.extend(one(One::RainLevel));
    early.extend(one(One::ThunderLevel));
    early.push(game(ClientboundGameEvent {
        event: EventType::WaitForLevelChunks,
        param: 0.,
    }));
    early.extend(one(One::TickingState));
    early.extend(one(One::TickingStep));
    (early, center)
}

/// The chunks loaded at T0, nearest to `center` first.
pub(super) fn chunk_set(world: &World, bot: Entity, center: ChunkPos) -> VecDeque<ChunkPos> {
    let mut chunks: Vec<ChunkPos> = world
        .get::<WorldHolder>(bot)
        .map(|h| h.partial.read().chunks.loaded_positions().collect())
        .unwrap_or_default();
    chunks.sort_by_key(|c| {
        let dx = i64::from(c.x - center.x);
        let dz = i64::from(c.z - center.z);
        dx * dx + dz * dz
    });
    chunks.into()
}

/// What the replay shows of the bot's surroundings.
pub(super) struct ReplayEntities {
    /// Every entity the bot sees but itself, as spawn bundles.
    pub entities: Vec<ClientboundGamePacket>,
    /// Their passengers and leashes (after every spawn).
    pub links: Vec<ClientboundGamePacket>,
    /// How many came from the model alone.
    pub degraded: u64,
    /// The bot's vehicle is among them, and its own state mounts the bot.
    pub vehicle_spawned: bool,
    pub mounted: bool,
}

pub(super) fn replay_entities(
    world: &mut World,
    bot: Entity,
    shadow: &Shadow,
    riding: Option<&Riding>,
    own_id: MinecraftEntityId,
) -> ReplayEntities {
    let mut out = ReplayEntities {
        entities: Vec::new(),
        links: Vec::new(),
        degraded: 0,
        vehicle_spawned: false,
        mounted: false,
    };
    let storage_epoch = world
        .get::<WorldHolder>(bot)
        .map_or(0, |h| h.shared.read().replay.storage_epoch);
    use azalea::entity::metadata as m;
    let mut q = world.query_filtered::<(
        &azalea::entity::EntityKindComponent,
        &azalea::entity::EntityUuid,
        &azalea::core::entity_id::MinecraftEntityId,
        &Position,
        &LookDirection,
        &Physics,
        Option<&ReplayEntityState>,
        &LoadedBy,
        Option<&azalea::attach_hooks::SpawnData>,
        // the base metadata, for an entity without replay state
        (
            Option<&m::OnFire>,
            Option<&m::AbstractEntityShiftKeyDown>,
            Option<&m::Sprinting>,
            Option<&m::Swimming>,
            Option<&m::Invisible>,
            Option<&m::CurrentlyGlowing>,
            Option<&m::FallFlying>,
            Option<&m::CustomName>,
            Option<&m::CustomNameVisible>,
            Option<&m::Silent>,
            Option<&m::NoGravity>,
            Option<&azalea::entity::Pose>,
        ),
    ), Without<LocalEntity>>();
    for (kind, uuid, id, p, l, ph, s, by, spawn_data, base) in q.iter(world) {
        if !by.contains(&bot) {
            continue;
        }
        let is_vehicle = riding.is_some_and(|r| r.vehicle == *id);
        // current state from storage (re-tracked since R0, the
        // storage epoch), else the model
        match s
            .filter(|s| s.current(storage_epoch))
            .and_then(|s| s.spawn.as_ref().map(|sp| (s, sp)))
        {
            Some((s, spawn)) => {
                out.entities
                    .extend(encode::entity_packets(&encode::EntityNow {
                        state: s,
                        position: **p,
                        y_rot: l.y_rot(),
                        x_rot: l.x_rot(),
                        velocity: ph.velocity,
                    }));
                out.links.extend(encode::entity_links(spawn.id, s));
                out.vehicle_spawned |= is_vehicle;
                out.mounted |= is_vehicle && s.passengers.contains(&own_id);
            }
            None => {
                out.degraded += 1;
                let (
                    on_fire,
                    shift,
                    sprinting,
                    swimming,
                    invisible,
                    glowing,
                    fall_flying,
                    name,
                    name_visible,
                    silent,
                    no_gravity,
                    pose,
                ) = base;
                let packets = crate::degraded::entity_packets(&crate::degraded::ModelEntity {
                    id: *id,
                    uuid: **uuid,
                    kind: kind.0,
                    position: **p,
                    y_rot: l.y_rot(),
                    x_rot: l.x_rot(),
                    velocity: ph.velocity,
                    data: spawn_data.map(|d| d.0),
                    base: crate::degraded::BaseState {
                        on_fire: on_fire.is_some_and(|c| c.0),
                        shift_key_down: shift.is_some_and(|c| c.0),
                        sprinting: sprinting.is_some_and(|c| c.0),
                        swimming: swimming.is_some_and(|c| c.0),
                        invisible: invisible.is_some_and(|c| c.0),
                        glowing: glowing.is_some_and(|c| c.0),
                        fall_flying: fall_flying.is_some_and(|c| c.0),
                        custom_name: name.and_then(|c| c.0.as_deref()),
                        custom_name_visible: name_visible.is_some_and(|c| c.0),
                        silent: silent.is_some_and(|c| c.0),
                        no_gravity: no_gravity.is_some_and(|c| c.0),
                        pose: pose.copied().unwrap_or_default(),
                    },
                    equipment: shadow.equipment(*id),
                    hanging: shadow.hanging(*id),
                });
                out.vehicle_spawned |= is_vehicle && !packets.is_empty();
                out.entities.extend(packets);
            }
        }
    }
    out
}

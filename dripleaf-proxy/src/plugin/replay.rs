//! The replay's progress and the snapshot.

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
                    a.end = Some(if bot_in_play {
                        format!("the world refresh didn't end within {secs} s")
                    } else {
                        format!("bot still not in play after {secs} s")
                    });
                } else if now >= a.hold_ka {
                    a.hold_ka = now + HOLD_KEEPALIVE;
                    a.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                        azalea::protocol::packets::config::ClientboundKeepAlive { id: now_ms() },
                    )));
                }
            }
            Stage::Hold if bot_in_play && !login_complete => {
                // refused: in play without a finished configuration
                // phase, nothing complete to replay (a new phase in progress
                // keeps the bot out of play: that is the hold below)
                self.plugin.port.count(ctr::LOGIN_INCOMPLETE, 1);
                a.end = Some(LOGIN_INCOMPLETE_TEXT.into());
            }
            Stage::Hold => {
                if bot_in_play && !self.shadow.config_replay().is_empty() {
                    // the configuration replay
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
                    a.end = Some(format!(
                        "bot still not in play after {} s",
                        self.times.hold_cap.as_secs()
                    ));
                } else if now >= a.hold_ka {
                    a.hold_ka = now + HOLD_KEEPALIVE;
                    a.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                        azalea::protocol::packets::config::ClientboundKeepAlive { id: now_ms() },
                    )));
                }
            }
            Stage::Config | Stage::RestartAck => {
                if now.duration_since(a.replay.last_progress) >= STALL_CAP {
                    a.end = Some("no replay progress for 10 s".into());
                }
                if a.replay.stage == Stage::RestartAck
                    && a.link_state == LinkState::Play
                    && a.replay.restarts > RESTARTS_CAP
                {
                    a.end = Some("bot changed world 3 times during the attach".into());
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
                    a.end = Some("no replay progress for 10 s".into());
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
            a.end = Some("no handover confirm within 2 s".into());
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
                    a.end = Some(format!(
                        "no handover within {} s ({stage:?}; {} KiB still to send to the client); attach again",
                        self.times.handover_total.as_secs(),
                        queued >> 10
                    ));
                } else if let Some(then) = then
                    && queued + HANDOVER_PROGRESS > then
                {
                    a.end = Some(if queue_blocks {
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
                    });
                }
            } else {
                a.replay.handover_samples.clear();
            }
        }
    }

    /// The snapshot: every non-idempotent piece of state encoded in this one
    /// run; chunks listed for the lazy encoder.
    pub(super) fn snapshot(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let Some(spawn) = self.spawn.clone() else {
            return;
        };
        let Some(a) = &mut self.attach else { return };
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
        early.push(game(encode::tab_list(tab_entries(world, bot))));
        // the radius recorded at attach start, before L, when this attach
        // lowered it in this world (a restoring frame after the snapshot goes
        // live)
        let radius = a.refresh.replay_radius(self.marks.epoch);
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
        if let Some(b) = self.shadow.border(now) {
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
            early.push(game(ClientboundSetEntityData {
                id: own_id,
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
        early.extend(one(One::Health));
        early.extend(one(One::Experience));
        // commands from the engine's tree, which the bot keeps for signing
        // (the proxy keeps no copy)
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

        // the chunk set: loaded at the snapshot, nearest first
        let mut chunks: Vec<ChunkPos> = world
            .get::<WorldHolder>(bot)
            .map(|h| h.partial.read().chunks.loaded_positions().collect())
            .unwrap_or_default();
        chunks.sort_by_key(|c| {
            let dx = i64::from(c.x - center.x);
            let dz = i64::from(c.z - center.z);
            dx * dx + dz * dz
        });
        a.replay.chunks = chunks.into();

        // the tail: entities, links, maps, own effects and cooldowns, HUD
        let mut tail: Vec<Arc<[u8]>> = Vec::new();
        let mut links = Vec::new();
        let storage_epoch = world
            .get::<WorldHolder>(bot)
            .map_or(0, |h| h.shared.read().replay.storage_epoch);
        let mut degraded_entities = 0u64;
        {
            let mut q = world.query_filtered::<(
                &azalea::entity::EntityKindComponent,
                &azalea::entity::EntityUuid,
                &azalea::core::entity_id::MinecraftEntityId,
                &Position,
                &LookDirection,
                &Physics,
                Option<&ReplayEntityState>,
                &LoadedBy,
            ), Without<LocalEntity>>();
            for (kind, uuid, id, p, l, ph, s, by) in q.iter(world) {
                if !by.contains(&bot) {
                    continue;
                }
                // current state from storage (re-tracked since attach start,
                // in the storage epoch), else the model
                match s
                    .filter(|s| s.current(storage_epoch))
                    .and_then(|s| s.spawn.as_ref().map(|sp| (s, sp)))
                {
                    Some((s, spawn)) => {
                        for pk in encode::entity_packets(&encode::EntityNow {
                            state: s,
                            position: **p,
                            y_rot: l.y_rot(),
                            x_rot: l.x_rot(),
                            velocity: ph.velocity,
                        }) {
                            tail.push(raw_of(&pk));
                        }
                        links.extend(encode::entity_links(spawn.id, s));
                    }
                    None => {
                        degraded_entities += 1;
                        for pk in crate::degraded::entity_packets(&crate::degraded::ModelEntity {
                            id: *id,
                            uuid: **uuid,
                            kind: kind.0,
                            position: **p,
                            y_rot: l.y_rot(),
                            x_rot: l.x_rot(),
                            velocity: ph.velocity,
                        }) {
                            tail.push(raw_of(&pk));
                        }
                    }
                }
            }
        }
        self.plugin
            .port
            .count(ctr::DEGRADED_ENTITIES, degraded_entities);
        if let Some(s) = world.get::<ReplayEntityState>(bot) {
            links.extend(encode::entity_links(own_id, s));
        }
        tail.extend(links.iter().map(raw_of));
        tail.extend(self.shadow.maps().iter().map(raw_of));
        tail.extend(self.shadow.own_player(now).iter().map(raw_of));
        tail.extend(self.shadow.hud(now).iter().map(raw_of));
        let a = self.attach.as_mut().expect("attach");
        a.degraded_core |= degraded_entities > 0;
        // the start chunks are freed at the snapshot
        a.refresh.start_chunks = Vec::new();
        a.replay.tail = tail;
        a.replay.epoch = self.marks.epoch;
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

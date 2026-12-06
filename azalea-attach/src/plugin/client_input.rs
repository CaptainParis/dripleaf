//! Client to server: frames from the client, the ledger replies, chat and
//! the mirror.

use super::*;

impl Proxy {
    pub(super) fn client_input(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let Some(a) = &mut self.attach else { return };
        let polled = match a.link.poll_read() {
            Ok(p) => p,
            Err(e) => {
                a.end = Some(format!("client frame error: {e}"));
                return;
            }
        };
        if !polled.frames.is_empty() {
            a.last_client = now;
        }
        // flood caps
        if now.duration_since(a.window) >= Duration::from_secs(1) {
            a.window = now;
            a.window_packets = 0;
            a.window_bytes = 0;
        }
        a.window_packets += u32::try_from(polled.frames.len()).unwrap_or(u32::MAX);
        // wire bytes or inflated ones, whichever is more (a bomb is small on
        // the wire)
        a.window_bytes += polled.bytes.max(polled.inflated);
        if a.window_packets > CLIENT_PACKETS_PER_S || a.window_bytes > CLIENT_BYTES_PER_S {
            a.end = Some("client flood (packets or bytes per second)".into());
            return;
        }
        let closed = polled.closed.clone();
        for raw in polled.frames {
            if self.attach.as_ref().is_none_or(|a| a.end.is_some()) {
                break;
            }
            let state = self.attach.as_ref().map(|a| a.link_state);
            match state {
                Some(LinkState::Config) => self.client_config_frame(world, bot, &raw, now),
                Some(LinkState::Play) => self.client_play_frame(world, bot, &raw, now),
                None => break,
            }
        }
        if let (Some(c), Some(a)) = (closed, &mut self.attach) {
            a.end.get_or_insert(c);
        }
    }

    pub(super) fn client_config_frame(
        &mut self,
        world: &mut World,
        bot: Entity,
        raw: &[u8],
        now: Instant,
    ) {
        let Some(a) = &mut self.attach else { return };
        let p = match codec::decode::<ServerboundConfigPacket>(raw) {
            Ok(p) => p,
            Err(e) => {
                a.end = Some(format!("client protocol error (configuration): {e}"));
                return;
            }
        };
        match p {
            ServerboundConfigPacket::FinishConfiguration(_) => {
                a.link_state = LinkState::Play;
                a.finish_pending = false;
                a.replay.last_progress = now;
                match a.replay.stage {
                    Stage::Config | Stage::RestartAck if a.replay.config_sent => {
                        // T0
                        self.snapshot(world, bot, now);
                        if let Some(a) = &mut self.attach {
                            a.replay.config_sent = false;
                        }
                    }
                    _ => {}
                }
            }
            // the answer to the proxy's own configuration keep-alive
            ServerboundConfigPacket::KeepAlive(k) if a.ka_sent == Some(k.id) => a.ka_sent = None,
            // everything else is the bot's to answer, or ours: swallowed
            _ => self.plugin.port.count(ctr::SWALLOWED, 1),
        }
    }

    pub(super) fn client_play_frame(
        &mut self,
        world: &mut World,
        bot: Entity,
        raw: &[u8],
        now: Instant,
    ) {
        let Some(a) = &mut self.attach else { return };
        let p = match codec::decode::<ServerboundGamePacket>(raw) {
            Ok(p) => p,
            Err(e) => {
                a.end = Some(format!("client protocol error: {e}"));
                return;
            }
        };
        let human = a.controller == Controller::Human;
        use ServerboundGamePacket as S;
        let kind = match &p {
            S::AcceptTeleportation(_) => Some(Kind::Teleport),
            S::Pong(_) => Some(Kind::Ping),
            S::ChunkBatchReceived(_) => Some(Kind::ChunkBatch),
            _ => None,
        };
        if let Some(kind) = kind {
            let reply = a.ledger.client_reply(kind);
            let mut handover_confirm = false;
            if kind == Kind::Teleport
                && !matches!(reply, ClientReply::Stale | ClientReply::ProtocolError)
            {
                a.teleports_consumed += 1;
                handover_confirm = a.controller == Controller::Handover
                    && a.handover_slot == Some(a.teleports_consumed);
            }
            match reply {
                ClientReply::Forward { .. } => self.forward(world, bot, raw),
                ClientReply::Swallow { .. } => {
                    if handover_confirm {
                        self.confirm_handover(world, bot);
                    }
                }
                ClientReply::Stale => {
                    self.plugin
                        .port
                        .count(&format!("{}{{{kind:?}}}", ctr::LEDGER_STALE), 1);
                }
                ClientReply::ProtocolError => {
                    a.end = Some(format!(
                        "client protocol error: {kind:?} reply with no request"
                    ));
                }
            }
            return;
        }
        match p {
            S::KeepAlive(k) => {
                if a.ka_sent == Some(k.id) {
                    a.ka_sent = None;
                }
            }
            S::ConfigurationAcknowledged(_) => {
                if a.ledger.e_client >= a.ledger.e_sent {
                    a.end = Some("client protocol error: unrequested configuration ack".into());
                    return;
                }
                a.ledger.client_configuration_ack();
                a.link_state = LinkState::Config;
                if a.replay.stage == Stage::RestartAck {
                    // the proxy's own restart: replay the configuration
                    for c in self.shadow.config_replay() {
                        a.link.send_raw(c.raw.clone());
                    }
                    a.link
                        .send_raw(raw_of(&ClientboundConfigPacket::FinishConfiguration(
                            ClientboundFinishConfiguration,
                        )));
                    a.finish_pending = true;
                    a.replay.config_sent = true;
                    a.replay.last_progress = now;
                }
            }
            S::ChatSessionUpdate(_)
            | S::ChatAck(_)
            | S::CustomPayload(_)
            | S::CookieResponse(_)
            | S::ResourcePack(_) => {
                self.plugin.port.count(ctr::SWALLOWED, 1);
            }
            S::ClientTickEnd(_) | S::PlayerLoaded(_) if !human => {}
            S::Chat(c) if human => self.chat(
                world,
                bot,
                c.message,
                azalea::client_chat::ChatKind::Message,
                now,
            ),
            S::ChatCommand(c) if human => self.chat(
                world,
                bot,
                c.command,
                azalea::client_chat::ChatKind::Command,
                now,
            ),
            S::ChatCommandSigned(c) if human => self.chat(
                world,
                bot,
                c.command,
                azalea::client_chat::ChatKind::Command,
                now,
            ),
            S::Chat(_) | S::ChatCommand(_) | S::ChatCommandSigned(_) => {}
            S::ClientInformation(mut ci) if human => {
                ci.client_information.language = "en_us".into();
                if let Some(own) = world.get::<ClientInformation>(bot) {
                    ci.client_information.view_distance = own.view_distance;
                }
                self.forward(
                    world,
                    bot,
                    &serialize_packet(&S::ClientInformation(ci)).unwrap_or_default(),
                );
            }
            S::UseItemOn(mut u) if human => {
                u.seq = self.rewrite_seq(u.seq);
                self.forward(
                    world,
                    bot,
                    &serialize_packet(&S::UseItemOn(u)).unwrap_or_default(),
                );
            }
            S::UseItem(mut u) if human => {
                u.seq = self.rewrite_seq(u.seq);
                self.forward(
                    world,
                    bot,
                    &serialize_packet(&S::UseItem(u)).unwrap_or_default(),
                );
            }
            S::PlayerAction(mut u) if human => {
                u.seq = self.rewrite_seq(u.seq);
                self.forward(
                    world,
                    bot,
                    &serialize_packet(&S::PlayerAction(u)).unwrap_or_default(),
                );
            }
            other if human => {
                if !self.mirror(world, bot, &other) {
                    return;
                }
                self.forward(world, bot, raw);
            }
            // before Human: the client's gameplay is swallowed
            _ => {}
        }
    }

    pub(super) fn rewrite_seq(&mut self, c: u32) -> u32 {
        let Some(a) = &mut self.attach else { return c };
        let s = c.saturating_add(a.seq_k);
        a.seq_max = a.seq_max.max(s);
        self.plugin
            .port
            .count(&format!("{}{{sequence}}", ctr::REWRITTEN), 1);
        s
    }

    pub(super) fn forward(&mut self, world: &mut World, bot: Entity, raw: &[u8]) {
        let Some(mut conn) = world.get_mut::<RawConnection>(bot) else {
            return;
        };
        match conn.write_forwarded(ConnectionProtocol::Game, raw) {
            Ok(()) => {}
            Err(azalea::connection::WritePacketError::WrongState { .. }) => {
                // legal for the client link, not for the bot connection
                self.plugin.port.count(ctr::STATE_WINDOW, 1);
            }
            Err(e) => warn!("forwarding a client packet: {e}"),
        }
    }

    /// The human's chat through the bot's chat path (with the proxy's origin
    /// for the gameplay gate).
    pub(super) fn chat(
        &mut self,
        world: &mut World,
        bot: Entity,
        text: String,
        kind: azalea::client_chat::ChatKind,
        now: Instant,
    ) {
        let Some(a) = &mut self.attach else { return };
        let refill =
            u32::try_from(now.duration_since(a.chat_refill).as_millis() / CHAT_EVERY.as_millis())
                .unwrap_or(u32::MAX);
        if refill > 0 {
            a.chat_tokens = (a.chat_tokens.saturating_add(refill)).min(CHAT_BURST);
            a.chat_refill = now;
        }
        if a.chat_tokens == 0 {
            self.plugin.port.count(ctr::CHAT_DROPPED, 1);
            // the notice only in the client's settled play state
            if settled(a) {
                a.link.send_raw(game(ClientboundSystemChat {
                    content: "[attach] chat dropped: at most one message per 500 ms".into(),
                    overlay: false,
                }));
            }
            return;
        }
        a.chat_tokens -= 1;
        #[cfg(feature = "fault-injection")]
        let origin = if world.get::<ChatFault>(bot).is_some_and(|c| c.bot_origin) {
            Origin::Bot
        } else {
            Origin::Proxy
        };
        #[cfg(not(feature = "fault-injection"))]
        let origin = Origin::Proxy;
        world.write_message(azalea::client_chat::handler::SendChatKindEvent {
            entity: bot,
            content: text,
            kind,
            origin,
        });
    }

    /// The client's packet into the bot's body model. `false`:
    /// absurd values, the client is detached and nothing is forwarded.
    pub(super) fn mirror(
        &mut self,
        world: &mut World,
        bot: Entity,
        p: &ServerboundGamePacket,
    ) -> bool {
        use ServerboundGamePacket as S;
        let Some(a) = &mut self.attach else {
            return false;
        };
        let teleport_open = a.ledger.slots(Kind::Teleport) > 0;
        let (pos, look, on_ground) = match p {
            S::MovePlayerPos(m) => (Some(m.pos), None, Some(m.flags.on_ground)),
            S::MovePlayerPosRot(m) => {
                (Some(m.pos), Some(m.look_direction), Some(m.flags.on_ground))
            }
            S::MovePlayerRot(m) => (None, Some(m.look_direction), Some(m.flags.on_ground)),
            S::MovePlayerStatusOnly(m) => (None, None, Some(m.flags.on_ground)),
            S::ClientTickEnd(_) => {
                a.tick_ends += 1;
                return true;
            }
            S::PlayerInput(i) => {
                world
                    .entity_mut(bot)
                    .insert(azalea::movement::LastSentInput(i.clone()));
                return true;
            }
            S::PlayerCommand(c) => {
                // what the server now believes, for the bot's senders after
                // the detach (sprint and shift go by these commands)
                use s_player_command::Action as A;
                if let Some(mut m) = world.get_mut::<ClientMovementState>(bot) {
                    match c.action {
                        A::StartSprinting => m.was_sprinting = true,
                        A::StopSprinting => m.was_sprinting = false,
                        A::PressShiftKey => m.was_shift_key_down = true,
                        A::ReleaseShiftKey => m.was_shift_key_down = false,
                        _ => {}
                    }
                }
                return true;
            }
            S::SetCarriedItem(c) => {
                if c.slot > 8 {
                    a.end = Some("client sent a held slot over 8".into());
                    return false;
                }
                if let Some(mut inv) = world.get_mut::<Inventory>(bot) {
                    // network-safe: checked above
                    inv.selected_hotbar_slot = c.slot as u8;
                }
                // the server got the client's own packet: the bot's sender
                // must not send it again
                world
                    .entity_mut(bot)
                    .insert(azalea::inventory::LastSentSelectedHotbarSlot {
                        // network-safe: checked above
                        slot: c.slot as u8,
                    });
                return true;
            }
            S::ContainerClick(_) => {
                a.inventory_touched = true;
                return true;
            }
            S::ContainerClose(_) => {
                a.inventory_touched = true;
                if let Some(mut inv) = world.get_mut::<Inventory>(bot) {
                    inv.container_menu = None;
                    inv.container_menu_title = None;
                    inv.id = 0;
                    inv.state_id = inv.inventory_menu_state_id;
                }
                return true;
            }
            _ => return true,
        };
        if let Some(p) = pos {
            let bad = !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite());
            let cur = world.get::<Position>(bot).map_or(p, |q| **q);
            if bad || cur.distance_to(p) > MAX_MOVE {
                a.end = Some("client sent an absurd move (NaN or over 100 blocks)".into());
                return false;
            }
        }
        if let Some(l) = look
            && !(l.y_rot().is_finite() && l.x_rot().is_finite())
        {
            a.end = Some("client sent a NaN rotation".into());
            return false;
        }
        if teleport_open {
            // the server ignores movement until the client confirms; so does
            // the mirror (the model keeps the teleport target)
            return true;
        }
        if let Some(p) = pos {
            a.moves.push_back((p, a.tick_ends));
            while a.moves.len() > 2 {
                a.moves.pop_front();
            }
            if let Some(mut q) = world.get_mut::<Position>(bot) {
                *q = Position::new(p);
            }
            if let Some(mut q) = world.get_mut::<LastSentPosition>(bot) {
                **q = p;
            }
        }
        if let Some(l) = look {
            if let Some(mut q) = world.get_mut::<LookDirection>(bot) {
                *q = l;
            }
            if let Some(mut q) = world.get_mut::<azalea::movement::LastSentLookDirection>(bot) {
                q.y_rot = l.y_rot();
                q.x_rot = l.x_rot();
            }
        }
        if let (Some(g), Some(mut ph)) = (on_ground, world.get_mut::<Physics>(bot)) {
            ph.set_on_ground(g);
        }
        true
    }
}

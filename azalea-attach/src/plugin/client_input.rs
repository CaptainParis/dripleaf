//! Client to server: frames from the client, the ledger replies, chat and
//! the mirror.

use azalea::{
    core::position::Vec3,
    entity::{PlayerAbilities, Pose, indexing::EntityIdIndex},
    protocol::packets::game::ServerboundContainerClick,
};

use super::*;

impl Proxy {
    pub(super) fn client_input(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let Some(a) = &mut self.attach else { return };
        let polled = match a.link.poll_read() {
            Ok(p) => p,
            Err(e) => {
                a.end = Some(DetachReason::from(format!("client frame error: {e}")));
                return;
            }
        };
        if !polled.frames.is_empty() {
            a.last_client = now;
        }
        let dropped = a.link.obf_dropped();
        if dropped > a.obf_counted {
            self.plugin
                .port
                .count(ctr::OBF_DROPPED, dropped - a.obf_counted);
            a.obf_counted = dropped;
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
            a.end = Some(DetachReason::from(
                "client flood (packets or bytes per second)",
            ));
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
            a.end.get_or_insert(DetachReason::from(c));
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
                a.end = Some(DetachReason::from(format!(
                    "client protocol error (configuration): {e}"
                )));
                return;
            }
        };
        match p {
            ServerboundConfigPacket::FinishConfiguration(_) => {
                if !a.finish_pending {
                    a.end = Some(DetachReason::from(
                        "client protocol error: unrequested finish configuration",
                    ));
                    return;
                }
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
                a.end = Some(DetachReason::from(format!("client protocol error: {e}")));
                return;
            }
        };
        // what the pilot sends is in the coordinates it was shown: back to
        // the real ones before anything else looks at it
        let mut p = p;
        let unshifted: Box<[u8]>;
        let mut raw = raw;
        if let Some(back) = a.link.obf_inverse()
            && back.apply_serverbound(&mut p)
        {
            unshifted = serialize_packet(&p).unwrap_or_default();
            raw = &unshifted;
        }
        let human = a.controller == Controller::Human;
        // only the frame right behind a swallowed teleport accept
        let teleport_move = std::mem::take(&mut a.swallow_teleport_move);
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
                    a.swallow_teleport_move = kind == Kind::Teleport;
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
                    a.end = Some(DetachReason::from(format!(
                        "client protocol error: {kind:?} reply with no request"
                    )));
                }
            }
            return;
        }
        // the echo of a swallowed teleport is not a move to judge: refusing
        // it would correct the client again, and again
        if teleport_move
            && matches!(&p, S::MovePlayerPosRot(m) if !m.flags.on_ground && !m.flags.horizontal_collision)
        {
            self.plugin.port.count(ctr::SWALLOWED, 1);
            return;
        }
        if human && self.limits_refuse(world, bot, &p, now) {
            return;
        }
        let Some(a) = &mut self.attach else { return };
        match p {
            S::KeepAlive(k) => {
                if a.ka_sent == Some(k.id) {
                    a.ka_sent = None;
                }
            }
            S::ConfigurationAcknowledged(_) => {
                if a.ledger.e_client >= a.ledger.e_sent {
                    a.end = Some(DetachReason::from(
                        "client protocol error: unrequested configuration ack",
                    ));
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
            // the client loaded a level whose `PlayerLoaded` the bot sent
            S::PlayerLoaded(_) if a.expect_player_loaded_swallow => {
                a.expect_player_loaded_swallow = false;
                self.plugin.port.count(ctr::SWALLOWED, 1);
            }
            S::ClientTickEnd(_) | S::PlayerLoaded(_) if !human => {}
            // one read of the prefix: a change between two would send "" on
            S::Chat(c) if human => {
                let app = self.plugin.port.app_chat(&c.message).map(str::to_owned);
                match app {
                    Some(text) => {
                        self.plugin.port.count(ctr::APP_COMMANDS, 1);
                        self.plugin
                            .port
                            .push_command_from(a.uuid, &a.name, false, text);
                    }
                    None => self.chat(
                        world,
                        bot,
                        c.message,
                        azalea::client_chat::ChatKind::Message,
                        now,
                    ),
                }
            }
            S::ChatCommand(c) if human && self.plugin.port.is_app_command(&c.command) => {
                self.plugin.port.count(ctr::APP_COMMANDS, 1);
                self.plugin
                    .port
                    .push_command_from(a.uuid, &a.name, false, c.command);
            }
            S::ChatCommandSigned(c) if human && self.plugin.port.is_app_command(&c.command) => {
                self.plugin.port.count(ctr::APP_COMMANDS, 1);
                self.plugin
                    .port
                    .push_command_from(a.uuid, &a.name, false, c.command);
            }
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
                self.forward_packet(world, bot, &S::ClientInformation(ci));
            }
            S::UseItemOn(mut u) if human => {
                u.seq = self.rewrite_seq(u.seq);
                self.forward_packet(world, bot, &S::UseItemOn(u));
            }
            S::UseItem(mut u) if human => {
                a.use_item_at = Some(a.tick_ends);
                u.seq = self.rewrite_seq(u.seq);
                self.forward_packet(world, bot, &S::UseItem(u));
            }
            S::PlayerAction(mut u) if human => {
                use s_player_action::Action as A;
                match u.action {
                    A::StartDestroyBlock => {
                        a.mining = handover::block_state_at(world, bot, u.pos).map(|s| (u.pos, s));
                    }
                    A::AbortDestroyBlock | A::StopDestroyBlock => a.mining = None,
                    A::ReleaseUseItem => a.use_item_at = None,
                    A::DropAllItems | A::DropItem | A::SwapItemWithOffhand => {}
                }
                // 0 is "no sequence" (a drop, a release, a hand swap; block
                // sequences start at 1): a vanilla client sends it as 0
                if u.seq != 0 {
                    u.seq = self.rewrite_seq(u.seq);
                }
                self.forward_packet(world, bot, &S::PlayerAction(u));
            }
            S::CommandSuggestion(c)
                if human
                    && self
                        .plugin
                        .port
                        .is_app_command(c.command.strip_prefix('/').unwrap_or(&c.command)) => {}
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
            .count_labeled(ctr::REWRITTEN, "sequence", 1);
        s
    }

    pub(super) fn forward_packet(
        &mut self,
        world: &mut World,
        bot: Entity,
        p: &ServerboundGamePacket,
    ) {
        let raw = serialize_packet(p).unwrap_or_default();
        self.forward(world, bot, &raw);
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
        let (pos, look, flags) = match p {
            S::MovePlayerPos(m) => (Some(m.pos), None, m.flags),
            S::MovePlayerPosRot(m) => (Some(m.pos), Some(m.look_direction), m.flags),
            S::MovePlayerRot(m) => (None, Some(m.look_direction), m.flags),
            S::MovePlayerStatusOnly(m) => (None, None, m.flags),
            S::ClientTickEnd(_) => {
                a.tick_ends += 1;
                // vanilla's `positionReminder`: ticks since the position
                // last went out (the bot's sender sends it at 20)
                if !std::mem::take(&mut a.position_this_tick)
                    && let Some(mut m) = world.get_mut::<ClientMovementState>(bot)
                {
                    m.position_remainder = m.position_remainder.saturating_add(1).min(20);
                }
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
                // the body's pose with the key (its height and eyes until
                // the bot's own pose rule runs again)
                let pose = match c.action {
                    A::PressShiftKey => Some((Pose::Standing, Pose::Crouching)),
                    A::ReleaseShiftKey => Some((Pose::Crouching, Pose::Standing)),
                    _ => None,
                };
                if let Some((from, to)) = pose
                    && let Some(mut p) = world.get_mut::<Pose>(bot)
                    && *p == from
                {
                    *p = to;
                }
                return true;
            }
            S::PlayerAbilities(p) => {
                // 1.21.4 handlePlayerAbilities: flying only if it may fly
                if let Some(mut abilities) = world.get_mut::<PlayerAbilities>(bot) {
                    let flying = p.is_flying && abilities.can_fly;
                    if abilities.flying != flying {
                        abilities.flying = flying;
                    }
                }
                return true;
            }
            S::MoveVehicle(m) => {
                // 1.21.4 handleMoveVehicle: only the vehicle the player rides
                let Some(vehicle) = self.riding.as_ref().map(|r| r.vehicle) else {
                    return true;
                };
                let vehicle = world
                    .get::<EntityIdIndex>(bot)
                    .and_then(|i| i.get_by_minecraft_entity(vehicle));
                let model = vehicle.and_then(|v| world.get::<Position>(v)).map(|p| **p);
                match judge_move(Some(m.pos), Some(m.look_direction), model, teleport_open) {
                    MoveVerdict::Detach(why) => {
                        a.end = Some(DetachReason::from(why));
                        return false;
                    }
                    MoveVerdict::Ignore => return true,
                    MoveVerdict::Mirror => {}
                }
                if let (Some(vehicle), Some(old)) = (vehicle, model) {
                    world
                        .entity_mut(vehicle)
                        .insert((Position::new(m.pos), m.look_direction));
                    // the rider keeps its seat
                    if let Some(mut q) = world.get_mut::<Position>(bot) {
                        let seated = **q + (m.pos - old);
                        *q = Position::new(seated);
                    }
                }
                return true;
            }
            S::SetCarriedItem(c) => {
                if c.slot > 8 {
                    a.end = Some(DetachReason::from("client sent a held slot over 8"));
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
            S::ContainerClick(c) => {
                if let Some(mut inv) = world.get_mut::<Inventory>(bot) {
                    mirror_click(&mut inv, c);
                }
                return true;
            }
            S::SetCreativeModeSlot(c) => {
                // 1.21.4 handleSetCreativeModeSlot: a creative player, and a
                // slot of the inventory menu (a negative one drops the item)
                let creative = world
                    .get::<PlayerAbilities>(bot)
                    .is_some_and(|a| a.instant_break);
                if creative
                    && (1..=45).contains(&c.slot_num)
                    && let Some(mut inv) = world.get_mut::<Inventory>(bot)
                {
                    inv.set_inventory_menu_slot(usize::from(c.slot_num), c.item_stack.clone());
                }
                return true;
            }
            S::BundleItemSelected(b) => {
                // -1 (no item) comes as the largest u32
                let index = usize::try_from(b.selected_item_index)
                    .ok()
                    .filter(|_| b.selected_item_index != u32::MAX);
                if let (Ok(slot), Some(mut inv)) =
                    (usize::try_from(b.slot_id), world.get_mut::<Inventory>(bot))
                {
                    inv.select_bundle_item(slot, index);
                }
                return true;
            }
            S::ContainerClose(_) => {
                if let Some(mut inv) = world.get_mut::<Inventory>(bot) {
                    inv.close_container();
                }
                return true;
            }
            _ => return true,
        };
        let model = world.get::<Position>(bot).map(|q| **q);
        match judge_move(pos, look, model, teleport_open) {
            MoveVerdict::Detach(why) => {
                a.end = Some(DetachReason::from(why));
                return false;
            }
            // the server ignores movement until the client confirms; so does
            // the mirror (the model keeps the teleport target)
            MoveVerdict::Ignore => return true,
            MoveVerdict::Mirror => {}
        }
        if let Some(p) = pos {
            a.position_this_tick = true;
            if let Some(mut m) = world.get_mut::<ClientMovementState>(bot) {
                m.position_remainder = 0;
            }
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
        // the flags as the server now has them: the bot's sender sends a
        // status packet only when its own differ from these
        if let Some(mut ph) = world.get_mut::<Physics>(bot) {
            ph.set_on_ground(flags.on_ground);
            ph.set_last_on_ground(flags.on_ground);
            ph.horizontal_collision = flags.horizontal_collision;
        }
        if let Some(mut m) = world.get_mut::<ClientMovementState>(bot) {
            m.last_horizontal_collision = flags.horizontal_collision;
        }
        true
    }
}

/// The client's click into the bot's inventory model, as the client itself
/// worked it out: a vanilla client sends the slots its click changed and the
/// stack left on its cursor. The server runs the click too and sends back
/// every slot where it disagrees (or the whole menu, for a stale state id),
/// which the bot's handlers apply; so the model ends as the server has it,
/// with no resync at the detach.
///
/// A click for a menu that isn't the open one changes nothing, as on the
/// server (1.21.4 `handleContainerClick`).
fn mirror_click(inv: &mut Inventory, click: &ServerboundContainerClick) {
    if click.container_id != inv.id {
        return;
    }
    let menu = inv.menu_mut();
    for (slot, item) in &click.changed_slots {
        // a slot the menu doesn't have is skipped
        if let Some(to) = menu.slot_mut(usize::from(*slot)) {
            *to = item.clone();
        }
    }
    inv.carried = click.carried_item.clone();
    inv.mirror_container_player_slots();
}

/// What the mirror does with a movement packet from the client.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MoveVerdict {
    /// Absurd values: the client is detached with this reason and nothing is
    /// forwarded.
    Detach(&'static str),
    /// A teleport is open: forwarded, but the model keeps the teleport
    /// target.
    Ignore,
    /// The model takes the move.
    Mirror,
}

/// Judge the position and rotation of a movement packet against the bot's
/// model position.
///
/// The order matters. Values that aren't finite are refused first, always.
/// Then, while a server teleport waits for the client's confirmation, the
/// model already holds the teleport target, and the client still moves from
/// where it was before the teleport. Such a move can be any distance from the
/// model (a teleport of more than [`MAX_MOVE`] blocks is ordinary), and the
/// server ignores it, so it is not measured. Only a move the model takes is
/// held to [`MAX_MOVE`].
fn judge_move(
    pos: Option<Vec3>,
    look: Option<LookDirection>,
    model: Option<Vec3>,
    teleport_open: bool,
) -> MoveVerdict {
    const ABSURD_MOVE: &str = "client sent an absurd move (NaN or over 100 blocks)";
    if pos.is_some_and(|p| !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite())) {
        return MoveVerdict::Detach(ABSURD_MOVE);
    }
    if look.is_some_and(|l| !(l.y_rot().is_finite() && l.x_rot().is_finite())) {
        return MoveVerdict::Detach("client sent a NaN rotation");
    }
    if teleport_open {
        return MoveVerdict::Ignore;
    }
    if let (Some(p), Some(model)) = (pos, model)
        && model.distance_to(p) > MAX_MOVE
    {
        return MoveVerdict::Detach(ABSURD_MOVE);
    }
    MoveVerdict::Mirror
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: Vec3 = Vec3::new(0., 64., 0.);

    fn far() -> Vec3 {
        Vec3::new(MAX_MOVE * 50., 64., 0.)
    }

    /// The server teleported the bot far away and the client hasn't
    /// confirmed yet: its moves still come from the old place. This used to
    /// be measured against the teleport target and detached the client.
    #[test]
    fn a_far_move_while_a_teleport_is_open_is_ignored_not_a_detach() {
        assert_eq!(
            judge_move(Some(far()), None, Some(MODEL), true),
            MoveVerdict::Ignore
        );
        assert_eq!(
            judge_move(
                Some(far()),
                Some(LookDirection::default()),
                Some(MODEL),
                true
            ),
            MoveVerdict::Ignore
        );
    }

    #[test]
    fn a_far_move_without_an_open_teleport_detaches() {
        assert!(matches!(
            judge_move(Some(far()), None, Some(MODEL), false),
            MoveVerdict::Detach(_)
        ));
        // exactly at the limit is a move
        let at_limit = Vec3::new(MAX_MOVE, 64., 0.);
        assert_eq!(
            judge_move(Some(at_limit), None, Some(MODEL), false),
            MoveVerdict::Mirror
        );
        // no model position: nothing to measure against
        assert_eq!(
            judge_move(Some(far()), None, None, false),
            MoveVerdict::Mirror
        );
    }

    /// Non-finite values are refused before anything else, an open teleport
    /// included.
    #[test]
    fn non_finite_values_detach_even_while_a_teleport_is_open() {
        for teleport_open in [false, true] {
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                for p in [
                    Vec3::new(bad, 64., 0.),
                    Vec3::new(0., bad, 0.),
                    Vec3::new(0., 64., bad),
                ] {
                    assert!(
                        matches!(
                            judge_move(Some(p), None, Some(MODEL), teleport_open),
                            MoveVerdict::Detach(_)
                        ),
                        "{p:?} teleport_open={teleport_open}"
                    );
                }
            }
            for (y_rot, x_rot) in [(f32::NAN, 0.), (0., f32::NAN), (f32::INFINITY, 0.)] {
                let look = LookDirection::from((y_rot, x_rot));
                assert_eq!(
                    judge_move(None, Some(look), Some(MODEL), teleport_open),
                    MoveVerdict::Detach("client sent a NaN rotation")
                );
            }
        }
    }

    /// The client's clicks weren't mirrored at all (the detach asked the
    /// server for everything with a click on slot -1 and a stale state id,
    /// which no vanilla client sends). The click's own result goes into the
    /// model: the slots it changed and the stack on the cursor, in the menu
    /// it was made in, and the inventory menu follows an open container's
    /// player slots.
    #[test]
    fn a_click_is_mirrored_as_the_client_worked_it_out() {
        use azalea::{
            inventory::{ItemStack, Menu, operations::ClickType},
            registry::builtin::{ItemKind, MenuKind},
        };
        let dirt = ItemStack::new(ItemKind::Dirt, 32);
        let click = |container_id, slots: &[(u16, ItemStack)], carried: ItemStack| {
            ServerboundContainerClick {
                container_id,
                state_id: 4,
                slot_num: 9,
                button_num: 0,
                click_type: ClickType::Pickup,
                changed_slots: slots.iter().cloned().collect(),
                carried_item: carried,
            }
        };
        let mut inv = Inventory::default();
        inv.set_inventory_menu_slot(9, dirt.clone());
        // picked up from the inventory menu
        mirror_click(&mut inv, &click(0, &[(9, ItemStack::Empty)], dirt.clone()));
        assert_eq!(inv.inventory_menu.slot(9), Some(&ItemStack::Empty));
        assert_eq!(inv.carried, dirt);
        // put down in a chest's player slots: the inventory menu has it too
        inv.open_container(3, Menu::from_kind(MenuKind::Generic9x3), Default::default());
        mirror_click(&mut inv, &click(3, &[(28, dirt.clone())], ItemStack::Empty));
        assert_eq!(inv.menu().slot(28), Some(&dirt));
        assert_eq!(inv.inventory_menu.slot(10), Some(&dirt));
        assert_eq!(inv.carried, ItemStack::Empty);
        // a click for a menu that isn't open, and a slot the menu doesn't
        // have, change nothing
        let before = (inv.menu().slots(), inv.carried.clone());
        mirror_click(&mut inv, &click(7, &[(0, dirt.clone())], dirt.clone()));
        assert_eq!((inv.menu().slots(), inv.carried.clone()), before);
        mirror_click(
            &mut inv,
            &click(3, &[(4000, dirt.clone())], ItemStack::Empty),
        );
        assert_eq!(inv.menu().slots(), before.0);
    }

    #[test]
    fn an_ordinary_move_is_mirrored() {
        assert_eq!(
            judge_move(
                Some(Vec3::new(0.2, 64., 0.1)),
                Some(LookDirection::default()),
                Some(MODEL),
                false
            ),
            MoveVerdict::Mirror
        );
        // rotation or on-ground only
        assert_eq!(
            judge_move(None, None, Some(MODEL), false),
            MoveVerdict::Mirror
        );
    }
}

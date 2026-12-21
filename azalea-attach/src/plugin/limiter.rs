//! The action limiter: the pilot's packets held to its policy. A refused
//! packet never reaches the server; the client is put back in step (its
//! position, the block it touched, its inventory) and told, at most once a
//! second. App commands and app chat are never limited.

use azalea::{
    core::position::Vec3,
    entity::indexing::EntityIdIndex,
    protocol::packets::game::{
        ClientboundBlockChangedAck, ClientboundBlockUpdate, ClientboundMoveVehicle,
        s_client_command::Action as ClientAction, s_interact::InteractionHand,
    },
    registry::builtin::{BlockKind, ItemKind},
};

use super::*;
use crate::action_limits::Limits;

const NOTICE_EVERY: Duration = Duration::from_secs(1);
/// Position changes under this are not movement (a stationary client sends
/// its position again).
const STILL: f64 = 1e-3;
/// Float noise of a position that went through an offset and back.
const NOISE: f64 = 1e-6;

/// What puts the client back in step after a refusal.
enum Resync {
    Nothing,
    /// The bot's position, as a teleport.
    Position(Vec3),
    /// The vehicle's position.
    Vehicle(Vec3),
    /// The open menu and the cursor.
    Inventory,
    /// The blocks the packet touched, and the sequence it carried.
    Blocks(Vec<azalea::BlockPos>, u32),
    /// A sequence only.
    Ack(u32),
}

/// Why a move is refused, if it is.
fn move_violation(
    l: &Limits,
    home: Option<(f64, f64)>,
    anchor: Option<Vec3>,
    model: Option<Vec3>,
    pos: Vec3,
) -> Option<&'static str> {
    if !l.allow_movement {
        // pinned to where the bot stood, not to the last accepted move
        let moved = anchor.or(model).is_some_and(|m| {
            (m.x - pos.x).abs() > STILL
                || (m.y - pos.y).abs() > STILL
                || (m.z - pos.z).abs() > STILL
        });
        return moved.then_some("movement is not allowed");
    }
    if let (Some(max), Some((hx, hz))) = (l.movement_distance, l.movement_home.or(home)) {
        let from_home = |x: f64, z: f64| (x - hx).hypot(z - hz);
        let d = from_home(pos.x, pos.z);
        // a move back toward home is always allowed
        if d > max && model.is_none_or(|m| d > from_home(m.x, m.z) + NOISE) {
            return Some("you are too far from home");
        }
    }
    if let Some(min_y) = l.movement_min_y
        && pos.y < min_y
        && model.is_none_or(|m| pos.y < m.y)
    {
        return Some("you are too low");
    }
    None
}

fn held_item(world: &World, bot: Entity, hand: InteractionHand) -> ItemKind {
    let Some(inv) = world.get::<Inventory>(bot) else {
        return ItemKind::Air;
    };
    match hand {
        InteractionHand::MainHand => inv.held_item().kind(),
        InteractionHand::OffHand => inv
            .inventory_menu
            .slot(45)
            .map_or(ItemKind::Air, |s| s.kind()),
    }
}

/// What a serverbound play packet needs from the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    /// Nothing that acts on the world or the inventory.
    Free,
    /// A position (the movement limits judge it).
    Position,
    /// Steering, flight, riding jumps, teleporting to an entity.
    Motion,
    Inventory,
    Interact,
    Break,
    UseItem,
    Book,
    Chat,
    Command,
    Respawn,
    /// Command blocks and structure edits.
    Admin,
}

/// Every serverbound play packet is placed here: no catch-all, so a new
/// packet in the protocol does not compile until it is classified.
pub(super) fn class(p: &ServerboundGamePacket) -> Class {
    use ServerboundGamePacket as S;
    use s_player_action::Action as A;
    use s_player_command::Action as C;
    match p {
        S::AcceptTeleportation(_)
        | S::ChatAck(_)
        | S::ChatSessionUpdate(_)
        | S::ChunkBatchReceived(_)
        | S::ClientTickEnd(_)
        | S::ClientInformation(_)
        | S::CommandSuggestion(_)
        | S::ConfigurationAcknowledged(_)
        | S::ContainerClose(_)
        | S::CookieResponse(_)
        | S::CustomPayload(_)
        | S::DebugSampleSubscription(_)
        | S::KeepAlive(_)
        | S::MovePlayerRot(_)
        | S::MovePlayerStatusOnly(_)
        | S::PingRequest(_)
        | S::PlayerLoaded(_)
        | S::Pong(_)
        | S::RecipeBookChangeSettings(_)
        | S::RecipeBookSeenRecipe(_)
        | S::ResourcePack(_)
        | S::SeenAdvancements(_)
        | S::SetCarriedItem(_)
        | S::Swing(_) => Class::Free,
        S::MovePlayerPos(_) | S::MovePlayerPosRot(_) | S::MoveVehicle(_) => Class::Position,
        S::PaddleBoat(_) | S::PlayerAbilities(_) | S::PlayerInput(_) | S::TeleportToEntity(_) => {
            Class::Motion
        }
        S::PlayerCommand(c) => match c.action {
            C::OpenInventory => Class::Inventory,
            C::StartRidingJump | C::StopRidingJump | C::StartFallFlying | C::StopSleeping => {
                Class::Motion
            }
            C::PressShiftKey | C::ReleaseShiftKey | C::StartSprinting | C::StopSprinting => {
                Class::Free
            }
        },
        S::BundleItemSelected(_)
        | S::ContainerButtonClick(_)
        | S::ContainerClick(_)
        | S::ContainerSlotStateChanged(_)
        | S::PickItemFromBlock(_)
        | S::PickItemFromEntity(_)
        | S::PlaceRecipe(_)
        | S::RenameItem(_)
        | S::SelectTrade(_)
        | S::SetBeacon(_)
        | S::SetCreativeModeSlot(_) => Class::Inventory,
        S::PlayerAction(a) => match a.action {
            A::StartDestroyBlock | A::AbortDestroyBlock | A::StopDestroyBlock => Class::Break,
            A::DropAllItems | A::DropItem | A::SwapItemWithOffhand => Class::Inventory,
            A::ReleaseUseItem => Class::Free,
        },
        S::Interact(_) | S::SignUpdate(_) | S::UseItemOn(_) => Class::Interact,
        S::UseItem(_) => Class::UseItem,
        S::EditBook(b) if b.title.is_some() => Class::Book,
        S::EditBook(_) => Class::Free,
        S::Chat(_) => Class::Chat,
        S::BlockEntityTagQuery(_)
        | S::ChangeDifficulty(_)
        | S::ChatCommand(_)
        | S::ChatCommandSigned(_)
        | S::EntityTagQuery(_)
        | S::LockDifficulty(_) => Class::Command,
        S::ClientCommand(c) => match c.action {
            ClientAction::PerformRespawn => Class::Respawn,
            _ => Class::Free,
        },
        S::JigsawGenerate(_)
        | S::SetCommandBlock(_)
        | S::SetCommandMinecart(_)
        | S::SetJigsawBlock(_)
        | S::SetStructureBlock(_) => Class::Admin,
    }
}

/// Why the policy refuses a packet of this class, if it does.
pub(super) fn denied(l: &Limits, c: Class) -> Option<&'static str> {
    match c {
        Class::Free | Class::Position => None,
        Class::Motion => (!l.allow_movement).then_some("movement"),
        Class::Inventory => (!l.allow_inventory).then_some("inventory"),
        Class::Interact => (!l.allow_interact).then_some("interaction"),
        Class::Break => (!l.allow_block_breaking).then_some("block breaking"),
        Class::UseItem => (!l.allow_use_item).then_some("item use"),
        Class::Book => (!l.allow_book_signing).then_some("book signing"),
        Class::Chat => (!l.allow_chat).then_some("chat"),
        Class::Command => (!l.allow_server_commands).then_some("server command"),
        Class::Respawn => (!l.allow_respawn).then_some("respawn"),
        Class::Admin => (!l.allow_interact || !l.allow_server_commands).then_some("server command"),
    }
}

/// Whether an inventory packet touches a blacklisted item, in the model's
/// own slots or in what the client claims (the model is not changed by a
/// click that touches one, so a claim can't hide an item from the checks).
fn click_blocked(
    inv: &Inventory,
    l: &Limits,
    c: &azalea::protocol::packets::game::ServerboundContainerClick,
) -> bool {
    use azalea::inventory::operations::ClickType;
    if l.items_blacklist.is_empty() || c.container_id != inv.id {
        return false;
    }
    let menu = inv.menu();
    let at = |n: usize| menu.slot(n).is_some_and(|s| l.blocks_item(s.kind()));
    if l.blocks_item(inv.carried.kind()) || l.blocks_item(c.carried_item.kind()) {
        return true;
    }
    if usize::try_from(c.slot_num).is_ok_and(at) {
        return true;
    }
    if c.click_type == ClickType::Swap {
        let slot = match c.button_num {
            n @ 0..=8 => 36 + usize::from(n),
            _ => 45,
        };
        if inv
            .inventory_menu
            .slot(slot)
            .is_some_and(|s| l.blocks_item(s.kind()))
        {
            return true;
        }
    }
    c.changed_slots
        .iter()
        .any(|(n, item)| at(usize::from(*n)) || l.blocks_item(item.kind()))
}

impl Proxy {
    /// `true`: the packet is refused and was dealt with. Only for the pilot
    /// in control.
    pub(super) fn limits_refuse(
        &mut self,
        world: &mut World,
        bot: Entity,
        p: &ServerboundGamePacket,
        now: Instant,
    ) -> bool {
        let port = self.plugin.port.clone();
        let Some(a) = &mut self.attach else {
            return false;
        };
        let g = port.limits_gen();
        if a.limits_gen != g {
            a.limits = port.limits_for(a.uuid);
            a.limits_gen = g;
            a.limited = !a.limits.is_unrestricted();
        }
        if !a.limited {
            return false;
        }
        let l = a.limits.clone();
        use ServerboundGamePacket as S;
        let blocked = |k: ItemKind| l.blocks_item(k);
        let (what, resync): (&'static str, Resync) = match p {
            S::MovePlayerPos(m) => {
                let pos = m.pos;
                return self.limit_move(world, bot, &l, pos, false, now);
            }
            S::MovePlayerPosRot(m) => {
                let pos = m.pos;
                return self.limit_move(world, bot, &l, pos, false, now);
            }
            S::MoveVehicle(m) => {
                let pos = m.pos;
                return self.limit_move(world, bot, &l, pos, true, now);
            }
            S::PlayerAction(u) => {
                use s_player_action::Action as A;
                match u.action {
                    A::StartDestroyBlock | A::AbortDestroyBlock | A::StopDestroyBlock
                        if !l.allow_block_breaking =>
                    {
                        ("block breaking", Resync::Blocks(vec![u.pos], u.seq))
                    }
                    A::DropItem | A::DropAllItems | A::SwapItemWithOffhand
                        if !l.allow_inventory =>
                    {
                        ("inventory", Resync::Inventory)
                    }
                    A::DropItem | A::DropAllItems
                        if blocked(held_item(world, bot, InteractionHand::MainHand)) =>
                    {
                        ("blacklisted item", Resync::Inventory)
                    }
                    A::SwapItemWithOffhand
                        if blocked(held_item(world, bot, InteractionHand::MainHand))
                            || blocked(held_item(world, bot, InteractionHand::OffHand)) =>
                    {
                        ("blacklisted item", Resync::Inventory)
                    }
                    _ => return false,
                }
            }
            S::UseItemOn(u) => {
                let pos = u.block_hit.block_pos;
                let at = pos.offset_with_direction(u.block_hit.direction);
                let blocks = || Resync::Blocks(vec![pos, at], u.seq);
                let ender = handover::block_state_at(world, bot, pos)
                    .is_some_and(|s| s.as_block_kind() == BlockKind::EnderChest);
                if ender && !l.allow_ender_chest {
                    ("ender chest", blocks())
                } else if !l.allow_interact {
                    ("interaction", blocks())
                } else if blocked(held_item(world, bot, u.hand)) {
                    ("blacklisted item", blocks())
                } else {
                    return false;
                }
            }
            S::UseItem(u) => {
                if !l.allow_use_item {
                    ("item use", Resync::Ack(u.seq))
                } else if blocked(held_item(world, bot, u.hand)) {
                    ("blacklisted item", Resync::Ack(u.seq))
                } else {
                    return false;
                }
            }
            S::Interact(i) => {
                use azalea::protocol::packets::game::s_interact::ActionType as T;
                let hand = match i.action {
                    T::Interact { hand } | T::InteractAt { hand, .. } => Some(hand),
                    T::Attack => Some(InteractionHand::MainHand),
                };
                if !l.allow_interact {
                    ("interaction", Resync::Nothing)
                } else if hand.is_some_and(|h| blocked(held_item(world, bot, h))) {
                    ("blacklisted item", Resync::Nothing)
                } else {
                    return false;
                }
            }
            S::ContainerClick(c)
                if world
                    .get::<Inventory>(bot)
                    .is_some_and(|inv| click_blocked(inv, &l, c)) =>
            {
                ("blacklisted item", Resync::Inventory)
            }
            S::SetCreativeModeSlot(c)
                if blocked(c.item_stack.kind())
                    || world.get::<Inventory>(bot).is_some_and(|inv| {
                        inv.inventory_menu
                            .slot(usize::from(c.slot_num))
                            .is_some_and(|s| blocked(s.kind()))
                    }) =>
            {
                ("blacklisted item", Resync::Inventory)
            }
            S::Chat(c) if port.app_chat(&c.message).is_some() => return false,
            S::ChatCommand(c) if port.is_app_command(&c.command) => return false,
            S::ChatCommandSigned(c) if port.is_app_command(&c.command) => return false,
            _ => match denied(&l, class(p)) {
                Some(what) if class(p) == Class::Inventory => (what, Resync::Inventory),
                Some(what) => (what, Resync::Nothing),
                None => return false,
            },
        };
        self.refuse(world, bot, what, resync, now);
        true
    }

    /// A movement packet's position against the policy.
    fn limit_move(
        &mut self,
        world: &mut World,
        bot: Entity,
        l: &Limits,
        pos: Vec3,
        vehicle: bool,
        now: Instant,
    ) -> bool {
        let model = if vehicle {
            self.vehicle_position(world, bot)
        } else {
            world.get::<Position>(bot).map(|p| **p)
        };
        let Some(a) = &mut self.attach else {
            return false;
        };
        // a correction the client hasn't accepted yet: it still moves from
        // where it was, and the server never saw those moves
        if a.correction_slot.is_some_and(|s| a.teleports_consumed < s) {
            self.plugin
                .port
                .count_labeled(ctr::LIMIT_REFUSED, "movement", 1);
            return true;
        }
        let anchor = if l.allow_movement || vehicle {
            None
        } else {
            // a teleport since (the server's or the proxy's own) moves it
            match a.anchor {
                Some((p, seen)) if seen == a.teleports_delivered => Some(p),
                _ => {
                    a.anchor = model.map(|m| (m, a.teleports_delivered));
                    model
                }
            }
        };
        let Some(why) = move_violation(l, a.home, anchor, model, pos) else {
            return false;
        };
        let resync = match (model, vehicle) {
            (Some(m), false) => Resync::Position(m),
            (Some(m), true) => Resync::Vehicle(m),
            (None, _) => Resync::Nothing,
        };
        self.refuse(world, bot, why, resync, now);
        true
    }

    fn vehicle_position(&self, world: &World, bot: Entity) -> Option<Vec3> {
        let vehicle = self.riding.as_ref()?.vehicle;
        let e = world
            .get::<EntityIdIndex>(bot)?
            .get_by_minecraft_entity(vehicle)?;
        world.get::<Position>(e).map(|p| **p)
    }

    /// Count the refusal, put the client back in step, tell it (rate
    /// limited).
    fn refuse(
        &mut self,
        world: &World,
        bot: Entity,
        what: &'static str,
        resync: Resync,
        now: Instant,
    ) {
        self.plugin.port.count_labeled(ctr::LIMIT_REFUSED, what, 1);
        let Some(a) = &mut self.attach else { return };
        // nothing goes to a client that isn't settled in play
        if a.link_state != LinkState::Play || !settled(a) {
            return;
        }
        let mut out: Vec<Arc<[u8]>> = Vec::new();
        match resync {
            Resync::Nothing => {}
            Resync::Position(pos) => {
                a.teleports_delivered += 1;
                a.correction_slot = Some(a.teleports_delivered);
                a.ledger.delivered(Kind::Teleport, None);
                out.push(game(ClientboundPlayerPosition {
                    // the id only has to come back in the accept
                    id: a.teleports_delivered as u32,
                    change: PositionMoveRotation {
                        pos,
                        delta: azalea::Vec3::ZERO,
                        look_direction: LookDirection::default(),
                    },
                    // the rotation stays the client's own
                    relative: RelativeMovements {
                        y_rot: true,
                        x_rot: true,
                        ..RelativeMovements::all_absolute()
                    },
                }));
            }
            Resync::Vehicle(pos) => out.push(game(ClientboundMoveVehicle {
                pos,
                look_direction: LookDirection::default(),
            })),
            Resync::Inventory => {
                if let Some(inv) = world.get::<Inventory>(bot) {
                    let (container_id, state_id) = if inv.container_menu.is_some() {
                        (inv.id, inv.state_id)
                    } else {
                        (0, inv.inventory_menu_state_id)
                    };
                    out.push(game(ClientboundContainerSetContent {
                        container_id,
                        state_id,
                        items: inv.menu().slots(),
                        carried_item: inv.carried.clone(),
                    }));
                }
            }
            Resync::Blocks(positions, seq) => {
                for pos in positions {
                    if let Some(block_state) = handover::block_state_at(world, bot, pos) {
                        out.push(game(ClientboundBlockUpdate { pos, block_state }));
                    }
                }
                if seq != 0 {
                    out.push(game(ClientboundBlockChangedAck { seq }));
                }
                if let Some(inv) = world.get::<Inventory>(bot) {
                    out.push(game(ClientboundContainerSetContent {
                        container_id: 0,
                        state_id: inv.inventory_menu_state_id,
                        items: inv.inventory_menu.slots(),
                        carried_item: inv.carried.clone(),
                    }));
                }
            }
            Resync::Ack(seq) => {
                if seq != 0 {
                    out.push(game(ClientboundBlockChangedAck { seq }));
                }
                if let Some(inv) = world.get::<Inventory>(bot) {
                    out.push(game(ClientboundContainerSetContent {
                        container_id: 0,
                        state_id: inv.inventory_menu_state_id,
                        items: inv.inventory_menu.slots(),
                        carried_item: inv.carried.clone(),
                    }));
                }
            }
        }
        for f in out {
            a.link.send_raw(f);
        }
        if a.limit_notice_at
            .is_none_or(|t| now.duration_since(t) >= NOTICE_EVERY)
        {
            a.limit_notice_at = Some(now);
            a.link.send_raw(game(ClientboundSystemChat {
                content: format!("[attach] refused: {what} is limited for you")
                    .as_str()
                    .into(),
                overlay: false,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }

    #[test]
    fn no_movement_refuses_any_change_but_a_stationary_resend() {
        let l = Limits {
            allow_movement: false,
            ..Limits::default()
        };
        let m = Some(at(0.5, 64., 0.5));
        assert_eq!(move_violation(&l, None, None, m, at(0.5, 64., 0.5)), None);
        assert!(move_violation(&l, None, None, m, at(0.9, 64., 0.5)).is_some());
        assert!(move_violation(&l, None, None, m, at(0.5, 63., 0.5)).is_some());
    }

    #[test]
    fn distance_is_from_home_and_a_way_back_is_allowed() {
        let l = Limits {
            movement_distance: Some(10.),
            ..Limits::default()
        };
        let home = Some((0., 0.));
        let m = Some(at(9.5, 64., 0.));
        assert_eq!(move_violation(&l, home, None, m, at(10., 64., 0.)), None);
        assert!(move_violation(&l, home, None, m, at(10.5, 64., 0.)).is_some());
        // outside already: coming closer is fine, going farther is not
        let out = Some(at(20., 64., 0.));
        assert_eq!(move_violation(&l, home, None, out, at(19., 64., 0.)), None);
        assert!(move_violation(&l, home, None, out, at(21., 64., 0.)).is_some());
        // y does not count toward the distance
        assert_eq!(move_violation(&l, home, None, m, at(9.5, 200., 0.)), None);
        // an own home point wins over the attach point
        let own = Limits {
            movement_home: Some((100., 100.)),
            ..l
        };
        assert!(move_violation(&own, home, None, m, at(9., 64., -1.)).is_some());
    }

    #[test]
    fn min_y_stops_going_lower_only() {
        let l = Limits {
            movement_min_y: Some(60.),
            ..Limits::default()
        };
        assert!(move_violation(&l, None, None, Some(at(0., 62., 0.)), at(0., 59., 0.)).is_some());
        assert_eq!(
            move_violation(&l, None, None, Some(at(0., 50., 0.)), at(0., 51., 0.)),
            None
        );
    }

    #[test]
    fn no_movement_is_pinned_to_the_anchor() {
        let l = Limits {
            allow_movement: false,
            ..Limits::default()
        };
        let anchor = Some(at(0.5, 64., 0.5));
        // each step is small, but the model creeps: the anchor does not
        let creeping = Some(at(0.5 + 0.0009, 64., 0.5));
        assert!(move_violation(&l, None, anchor, creeping, at(0.5 + 0.0018, 64., 0.5)).is_some());
        assert_eq!(
            move_violation(&l, None, anchor, creeping, at(0.5005, 64., 0.5)),
            None
        );
    }

    #[test]
    fn standing_outside_the_distance_does_not_loop() {
        let l = Limits {
            movement_distance: Some(10.),
            ..Limits::default()
        };
        let home = Some((0., 0.));
        let out = Some(at(20., 64., 0.));
        // a resend, a jump and the echo of a correction are all at the
        // model's distance
        assert_eq!(move_violation(&l, home, None, out, at(20., 64., 0.)), None);
        assert_eq!(move_violation(&l, home, None, out, at(20., 70., 0.)), None);
        assert_eq!(
            move_violation(&l, home, None, out, at(20.0000001, 64., 0.)),
            None
        );
        assert!(move_violation(&l, home, None, out, at(20.01, 64., 0.)).is_some());
    }

    /// The packet with this id from an all-zero body, if one decodes.
    fn zeros(id: u32) -> Option<ServerboundGamePacket> {
        (0..64).find_map(|n| {
            let mut f = vec![id as u8];
            f.extend(vec![0u8; n]);
            codec::decode::<ServerboundGamePacket>(&f).ok()
        })
    }

    /// Every serverbound play packet is classified, and what is not free is
    /// refused when its limit is off.
    #[test]
    fn every_serverbound_packet_is_classified_and_gated() {
        let none = Limits {
            allow_movement: false,
            allow_inventory: false,
            allow_block_breaking: false,
            allow_interact: false,
            allow_ender_chest: false,
            allow_use_item: false,
            allow_book_signing: false,
            allow_chat: false,
            allow_server_commands: false,
            allow_respawn: false,
            ..Limits::default()
        };
        let mut free = Vec::new();
        for id in 0..=crate::ids::game_sb::USE_ITEM {
            let p =
                zeros(id).unwrap_or_else(|| panic!("packet {id:#x} does not decode from zeros"));
            let c = class(&p);
            assert_eq!(
                denied(&none, c).is_none(),
                matches!(c, Class::Free | Class::Position),
                "{} is {c:?}",
                p.name()
            );
            assert_eq!(denied(&Limits::default(), c), None, "{}", p.name());
            if c == Class::Free {
                free.push(p.name());
            }
        }
        // a new protocol packet must be placed in `class`
        assert!(zeros(crate::ids::game_sb::USE_ITEM + 1).is_none());
        // what is left free is a deliberate list
        free.sort_unstable();
        assert_eq!(
            free,
            [
                "accept_teleportation",
                "chat_ack",
                "chat_session_update",
                "chunk_batch_received",
                "client_information",
                "client_tick_end",
                "command_suggestion",
                "configuration_acknowledged",
                "container_close",
                "cookie_response",
                "custom_payload",
                "debug_sample_subscription",
                "edit_book",
                "keep_alive",
                "move_player_rot",
                "move_player_status_only",
                "ping_request",
                "player_command",
                "player_loaded",
                "pong",
                "recipe_book_change_settings",
                "recipe_book_seen_recipe",
                "resource_pack",
                "seen_advancements",
                "set_carried_item",
                "swing",
            ]
        );
    }

    #[test]
    fn dangerous_actions_of_multi_action_packets_are_classified() {
        use s_player_command::Action as C;
        let cmd = |action| {
            class(&ServerboundGamePacket::PlayerCommand(
                ServerboundPlayerCommand {
                    id: azalea::core::entity_id::MinecraftEntityId(1),
                    action,
                    data: 0,
                },
            ))
        };
        assert_eq!(cmd(C::OpenInventory), Class::Inventory);
        assert_eq!(cmd(C::StartFallFlying), Class::Motion);
        assert_eq!(cmd(C::StartRidingJump), Class::Motion);
        assert_eq!(cmd(C::StopSleeping), Class::Motion);
        assert_eq!(cmd(C::StartSprinting), Class::Free);
    }

    #[test]
    fn blacklisted_items_are_found_in_clicks() {
        use azalea::{
            inventory::{ItemStack, operations::ClickType},
            registry::builtin::ItemKind,
        };
        let l = Limits {
            items_blacklist: vec![ItemKind::EnderPearl],
            ..Limits::default()
        };
        let pearl = ItemStack::new(ItemKind::EnderPearl, 16);
        let mut inv = Inventory::default();
        inv.set_inventory_menu_slot(36, pearl.clone());
        let click = |slot_num, click_type, button_num, changed: &[(u16, ItemStack)]| {
            azalea::protocol::packets::game::ServerboundContainerClick {
                container_id: 0,
                state_id: 0,
                slot_num,
                button_num,
                click_type,
                changed_slots: changed.iter().cloned().collect(),
                carried_item: ItemStack::Empty,
            }
        };
        // a throw from the pearl's slot
        assert!(click_blocked(
            &inv,
            &l,
            &click(36, ClickType::Throw, 0, &[])
        ));
        // a no-op click that claims the pearl's slot is empty
        assert!(click_blocked(
            &inv,
            &l,
            &click(10, ClickType::Pickup, 0, &[(36, ItemStack::Empty)])
        ));
        // a swap with the hotbar slot that holds it
        assert!(click_blocked(&inv, &l, &click(10, ClickType::Swap, 0, &[])));
        // an unrelated click
        assert!(!click_blocked(
            &inv,
            &l,
            &click(10, ClickType::Pickup, 0, &[])
        ));
        // a click for another menu does nothing on the server
        let mut other = click(36, ClickType::Throw, 0, &[]);
        other.container_id = 5;
        assert!(!click_blocked(&inv, &l, &other));
    }
}

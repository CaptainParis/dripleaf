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
    model: Option<Vec3>,
    pos: Vec3,
) -> Option<&'static str> {
    if !l.allow_movement {
        let moved = model.is_some_and(|m| {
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
        if d > max && model.is_none_or(|m| d >= from_home(m.x, m.z)) {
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
                    T::Attack => None,
                };
                if !l.allow_interact {
                    ("interaction", Resync::Nothing)
                } else if hand.is_some_and(|h| blocked(held_item(world, bot, h))) {
                    ("blacklisted item", Resync::Nothing)
                } else {
                    return false;
                }
            }
            S::ContainerClick(_)
            | S::ContainerButtonClick(_)
            | S::SetCreativeModeSlot(_)
            | S::PlaceRecipe(_)
            | S::SelectTrade(_)
            | S::RenameItem(_)
            | S::ContainerSlotStateChanged(_)
                if !l.allow_inventory =>
            {
                ("inventory", Resync::Inventory)
            }
            S::EditBook(b) if b.title.is_some() && !l.allow_book_signing => {
                ("book signing", Resync::Nothing)
            }
            S::Chat(c) if !l.allow_chat && port.app_chat(&c.message).is_none() => {
                ("chat", Resync::Nothing)
            }
            S::ChatCommand(c) if !l.allow_server_commands && !port.is_app_command(&c.command) => {
                ("server command", Resync::Nothing)
            }
            S::ChatCommandSigned(c)
                if !l.allow_server_commands && !port.is_app_command(&c.command) =>
            {
                ("server command", Resync::Nothing)
            }
            S::ClientCommand(c)
                if !l.allow_respawn && matches!(c.action, ClientAction::PerformRespawn) =>
            {
                ("respawn", Resync::Nothing)
            }
            _ => return false,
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
        let Some(why) = move_violation(l, a.home, model, pos) else {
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
        assert_eq!(move_violation(&l, None, m, at(0.5, 64., 0.5)), None);
        assert!(move_violation(&l, None, m, at(0.9, 64., 0.5)).is_some());
        assert!(move_violation(&l, None, m, at(0.5, 63., 0.5)).is_some());
    }

    #[test]
    fn distance_is_from_home_and_a_way_back_is_allowed() {
        let l = Limits {
            movement_distance: Some(10.),
            ..Limits::default()
        };
        let home = Some((0., 0.));
        let m = Some(at(9.5, 64., 0.));
        assert_eq!(move_violation(&l, home, m, at(10., 64., 0.)), None);
        assert!(move_violation(&l, home, m, at(10.5, 64., 0.)).is_some());
        // outside already: coming closer is fine, going farther is not
        let out = Some(at(20., 64., 0.));
        assert_eq!(move_violation(&l, home, out, at(19., 64., 0.)), None);
        assert!(move_violation(&l, home, out, at(21., 64., 0.)).is_some());
        // y does not count toward the distance
        assert_eq!(move_violation(&l, home, m, at(9.5, 200., 0.)), None);
        // an own home point wins over the attach point
        let own = Limits {
            movement_home: Some((100., 100.)),
            ..l
        };
        assert!(move_violation(&own, home, m, at(9.5, 64., 0.)).is_some());
    }

    #[test]
    fn min_y_stops_going_lower_only() {
        let l = Limits {
            movement_min_y: Some(60.),
            ..Limits::default()
        };
        assert!(move_violation(&l, None, Some(at(0., 62., 0.)), at(0., 59., 0.)).is_some());
        assert_eq!(
            move_violation(&l, None, Some(at(0., 50., 0.)), at(0., 51., 0.)),
            None
        );
    }
}

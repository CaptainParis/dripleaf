//! The spectator view's rules, as pure functions: what of the server's
//! stream reaches a client that watches the bot (and how it is rewritten),
//! what of the client's packets is taken, and the packets that make its
//! view (its own spectator-mode player, the bot as another player).
//!
//! The client logged in as the bot's player (the bot's UUID), so in its own
//! view it gets an entity id of its own ([`SPECTATOR_ID`]), and the bot is
//! shown as a separate player: [`FAKE_BOT_ID`] with [`fake_uuid`] and an
//! unlisted tab entry with the bot's name and skin (a 1.21.4 client shows
//! no player entity whose UUID isn't in its tab list, or is its own).
//! Everything the server addresses to the bot's entity id goes to that
//! player; what is about the client's own player (position, health,
//! inventory, game mode, death screen, camera, ...) is dropped.

use std::{collections::BTreeMap, sync::Arc};

use azalea::{
    core::{
        delta::QuantizedVelocity,
        entity_id::{MinecraftEntityId, OptionalEntityId},
        game_type::{GameMode, OptionalGameType},
    },
    entity::{EntityDataItem, EntityDataValue, EntityMetadataItems, inventory::Inventory},
    inventory::{ItemStack, components::EquipmentSlot},
    protocol::{
        common::movements::PositionMoveRotation,
        packets::game::{
            ClientboundAddEntity, ClientboundEntityPositionSync, ClientboundGamePacket,
            ClientboundLogin, ClientboundPlayerAbilities, ClientboundPlayerInfoUpdate,
            ClientboundRemoveEntities, ClientboundRotateHead, ClientboundSetCamera,
            ClientboundSetEntityData, ClientboundSetEquipment, ClientboundUpdateAttributes,
            ServerboundGamePacket,
            c_game_event::EventType,
            c_player_abilities::PlayerAbilitiesFlags,
            c_player_info_update::{ActionEnumSet, PlayerInfoEntry},
            c_set_equipment::EquipmentSlots,
            c_update_attributes::AttributeSnapshot,
        },
    },
    registry::builtin::EntityKind,
};
use uuid::Uuid;

use crate::{codec, encode::pack_degrees, ids::game_cb};

/// The spectator's own entity id in its view. Far above anything a server
/// hands out, and under the ids a bot app's overlay uses (pearl_puller's
/// start at `0x7EAD_0000`).
pub const SPECTATOR_ID: i32 = 0x7EAC_0001;
/// The bot's player in the spectator's view.
pub const FAKE_BOT_ID: i32 = 0x7EAC_0002;

/// The UUID of the bot's player in the spectator's view: the bot's with
/// some bits flipped (never the bot's own, which is the client's own).
pub fn fake_uuid(bot: Uuid) -> Uuid {
    Uuid::from_u128(bot.as_u128() ^ 0x5bec_7a70_0000_0000_0000_0000_0000_0001)
}

/// The ids the rewrite works with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ids {
    /// The bot's entity id on the server.
    pub bot: MinecraftEntityId,
    /// The bot's (and the client's) UUID.
    pub own_uuid: Uuid,
}

impl Ids {
    fn map(&self, id: &mut MinecraftEntityId) -> bool {
        if *id == self.bot {
            *id = MinecraftEntityId(FAKE_BOT_ID);
            true
        } else {
            false
        }
    }
}

/// What to do with one server packet toward the spectator.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// As the server sent it.
    Keep,
    /// About the client's own player, or a request the bot answers.
    Drop,
    /// Rewritten.
    Replace(Box<ClientboundGamePacket>),
}

/// Where a packet's only entity id sits, for a check without decoding.
enum IdAt {
    /// A varint right after the packet id.
    Var,
    /// A big-endian int right after the packet id.
    Int,
}

/// What a packet id needs while spectating, before any decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Keep,
    Drop,
    /// Decode it and apply [`packet`].
    Decode,
}

/// Packets about the client's own player, and requests the bot answers
/// (the ledger kinds are dropped too: the bot's to answer).
pub fn rule(id: u32) -> Rule {
    use game_cb as g;
    match id {
        g::PLAYER_POSITION
        | g::PLAYER_ROTATION
        | g::PLAYER_LOOK_AT
        | g::PLAYER_ABILITIES
        | g::SET_HEALTH
        | g::SET_EXPERIENCE
        | g::CONTAINER_CLOSE
        | g::CONTAINER_SET_CONTENT
        | g::CONTAINER_SET_DATA
        | g::CONTAINER_SET_SLOT
        | g::OPEN_SCREEN
        | g::HORSE_SCREEN_OPEN
        | g::MERCHANT_OFFERS
        | g::OPEN_BOOK
        | g::OPEN_SIGN_EDITOR
        | g::SET_CURSOR_ITEM
        | g::SET_PLAYER_INVENTORY
        | g::SET_HELD_SLOT
        | g::COOLDOWN
        | g::PLAYER_COMBAT_KILL
        | g::PLAYER_COMBAT_ENTER
        | g::PLAYER_COMBAT_END
        | g::SET_CAMERA
        | g::MOVE_VEHICLE
        | g::BLOCK_CHANGED_ACK
        | g::PLACE_GHOST_RECIPE
        | g::RECIPE_BOOK_ADD
        | g::RECIPE_BOOK_REMOVE
        | g::RECIPE_BOOK_SETTINGS
        | g::AWARD_STATS
        | g::UPDATE_ADVANCEMENTS
        | g::SELECT_ADVANCEMENTS_TAB
        | g::COMMAND_SUGGESTIONS
        | g::TAG_QUERY
        | g::DEBUG_SAMPLE
        | g::PONG_RESPONSE
        | g::PING
        | g::CHUNK_BATCH_START
        | g::CHUNK_BATCH_FINISHED => Rule::Drop,
        g::LOGIN
        | g::RESPAWN
        | g::GAME_EVENT
        | g::PLAYER_INFO_UPDATE
        | g::ADD_ENTITY
        | g::ANIMATE
        | g::ENTITY_EVENT
        | g::SET_ENTITY_DATA
        | g::SET_ENTITY_MOTION
        | g::SET_EQUIPMENT
        | g::UPDATE_ATTRIBUTES
        | g::UPDATE_MOB_EFFECT
        | g::REMOVE_MOB_EFFECT
        | g::HURT_ANIMATION
        | g::DAMAGE_EVENT
        | g::TAKE_ITEM_ENTITY
        | g::SET_PASSENGERS
        | g::SET_ENTITY_LINK
        | g::PROJECTILE_POWER
        | g::SOUND_ENTITY
        | g::BLOCK_DESTRUCTION
        | g::ROTATE_HEAD
        | g::TELEPORT_ENTITY
        | g::ENTITY_POSITION_SYNC
        | g::REMOVE_ENTITIES => Rule::Decode,
        _ => Rule::Keep,
    }
}

/// Packets whose only entity id comes first: not the bot's means kept as
/// is, without decoding.
fn single_id(id: u32) -> Option<IdAt> {
    use game_cb as g;
    match id {
        g::ANIMATE
        | g::SET_ENTITY_DATA
        | g::SET_ENTITY_MOTION
        | g::SET_EQUIPMENT
        | g::UPDATE_ATTRIBUTES
        | g::UPDATE_MOB_EFFECT
        | g::REMOVE_MOB_EFFECT
        | g::HURT_ANIMATION
        | g::PROJECTILE_POWER
        | g::BLOCK_DESTRUCTION
        | g::ROTATE_HEAD
        | g::TELEPORT_ENTITY
        | g::ENTITY_POSITION_SYNC => Some(IdAt::Var),
        g::ENTITY_EVENT => Some(IdAt::Int),
        _ => None,
    }
}

fn read_var(b: &[u8]) -> Option<(i32, usize)> {
    let mut v: u32 = 0;
    for (i, byte) in b.iter().take(5).enumerate() {
        v |= u32::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            // network-safe: a varint is the bits of an i32
            return Some((v as i32, i + 1));
        }
    }
    None
}

/// Entity kinds whose spawn data is their owner's entity id.
fn owner_in_data(k: EntityKind) -> bool {
    matches!(
        k,
        EntityKind::Arrow
            | EntityKind::SpectralArrow
            | EntityKind::Trident
            | EntityKind::Snowball
            | EntityKind::Egg
            | EntityKind::EnderPearl
            | EntityKind::Potion
            | EntityKind::ExperienceBottle
            | EntityKind::FishingBobber
            | EntityKind::Fireball
            | EntityKind::SmallFireball
            | EntityKind::DragonFireball
            | EntityKind::WitherSkull
            | EntityKind::LlamaSpit
            | EntityKind::ShulkerBullet
            | EntityKind::WindCharge
            | EntityKind::BreezeWindCharge
            | EntityKind::FireworkRocket
    )
}

/// One server frame toward the spectator: kept, dropped or rewritten
/// (`Some` bytes). An undecodable frame that may concern the bot is
/// dropped; one that can't is kept.
pub fn frame(id: u32, raw: &[u8], ids: &Ids) -> FrameVerdict {
    match rule(id) {
        Rule::Keep => return FrameVerdict::Keep,
        Rule::Drop => return FrameVerdict::Drop,
        Rule::Decode => {}
    }
    if let Some(at) = single_id(id)
        && let Some((_, n)) = read_var(raw)
    {
        let rest = &raw[n..];
        let first = match at {
            IdAt::Var => read_var(rest).map(|(v, _)| v),
            IdAt::Int => rest
                .get(..4)
                .map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        };
        if first.is_some_and(|f| f != ids.bot.0) {
            return FrameVerdict::Keep;
        }
    }
    match codec::decode::<ClientboundGamePacket>(raw) {
        Ok(p) => match packet(p, ids) {
            Verdict::Keep => FrameVerdict::Keep,
            Verdict::Drop => FrameVerdict::Drop,
            Verdict::Replace(p) => FrameVerdict::Replace(crate::plugin::raw_of(&*p)),
        },
        // the world changes can't go through unrewritten
        Err(_) if matches!(id, game_cb::LOGIN | game_cb::RESPAWN) => FrameVerdict::Drop,
        Err(_) => FrameVerdict::Keep,
    }
}

/// [`frame`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameVerdict {
    Keep,
    Drop,
    Replace(Arc<[u8]>),
}

/// One decoded server packet toward the spectator, of a kind [`rule`]
/// gives [`Rule::Decode`] (the snapshot's entities go through it too).
pub fn packet(mut p: ClientboundGamePacket, ids: &Ids) -> Verdict {
    match apply(&mut p, ids) {
        None => Verdict::Drop,
        Some(true) => Verdict::Replace(Box::new(p)),
        Some(false) => Verdict::Keep,
    }
}

/// [`packet`] on an owned packet: `None` if dropped, else the packet as
/// the spectator gets it.
pub fn owned(mut p: ClientboundGamePacket, ids: &Ids) -> Option<ClientboundGamePacket> {
    apply(&mut p, ids).map(|_| p)
}

/// The rewrite in place: `None` to drop it, else whether it changed.
fn apply(p: &mut ClientboundGamePacket, ids: &Ids) -> Option<bool> {
    use ClientboundGamePacket as P;
    let changed = match p {
        P::Login(l) => {
            **l = login(l);
            true
        }
        P::Respawn(r) => {
            r.common.previous_game_type = OptionalGameType(Some(r.common.game_type));
            r.common.game_type = GameMode::Spectator;
            true
        }
        P::GameEvent(g) => {
            if matches!(
                g.event,
                EventType::ChangeGameMode | EventType::WinGame | EventType::DemoEvent
            ) {
                return None;
            }
            false
        }
        P::PlayerInfoUpdate(u) => {
            let mut changed = false;
            for e in &mut u.entries {
                if e.profile.uuid == ids.own_uuid && e.game_mode != GameMode::Spectator {
                    e.game_mode = GameMode::Spectator;
                    changed = true;
                }
            }
            changed
        }
        P::AddEntity(a) => {
            if owner_in_data(a.entity_type) && a.data == ids.bot.0 {
                a.data = FAKE_BOT_ID;
                true
            } else {
                false
            }
        }
        P::EntityEvent(e) => {
            if e.entity_id == ids.bot && (22..=28).contains(&e.event_id) {
                // debug info and permission level: the client's own
                return None;
            }
            ids.map(&mut e.entity_id)
        }
        P::Animate(a) => ids.map(&mut a.id),
        P::SetEntityData(d) => ids.map(&mut d.id),
        P::SetEntityMotion(m) => ids.map(&mut m.id),
        P::SetEquipment(e) => ids.map(&mut e.entity_id),
        P::UpdateAttributes(a) => ids.map(&mut a.entity_id),
        P::UpdateMobEffect(e) => ids.map(&mut e.entity_id),
        P::RemoveMobEffect(e) => ids.map(&mut e.entity_id),
        P::HurtAnimation(h) => ids.map(&mut h.id),
        P::DamageEvent(d) => {
            let a = ids.map(&mut d.entity_id);
            let b = map_opt(ids, &mut d.source_cause_id);
            let c = map_opt(ids, &mut d.source_direct_id);
            a | b | c
        }
        P::TakeItemEntity(t) => ids.map(&mut t.player_id),
        P::SetPassengers(s) => {
            let mut c = ids.map(&mut s.vehicle);
            for e in &mut s.passengers {
                c |= ids.map(e);
            }
            c
        }
        P::SetEntityLink(l) => {
            let a = ids.map(&mut l.source_id);
            let b = ids.map(&mut l.dest_id);
            a | b
        }
        P::ProjectilePower(p) => ids.map(&mut p.id),
        P::SoundEntity(s) => ids.map(&mut s.id),
        P::BlockDestruction(b) => ids.map(&mut b.id),
        P::RotateHead(r) => ids.map(&mut r.entity_id),
        P::TeleportEntity(t) => ids.map(&mut t.id),
        P::EntityPositionSync(s) => ids.map(&mut s.id),
        P::RemoveEntities(r) => {
            let mut c = false;
            for e in &mut r.entity_ids {
                c |= ids.map(e);
            }
            c
        }
        _ => false,
    };
    Some(changed)
}

fn map_opt(ids: &Ids, id: &mut OptionalEntityId) -> bool {
    id.0.as_mut().is_some_and(|i| ids.map(i))
}

/// The bot's `Login` as the spectator's: its own entity id, spectator mode.
pub fn login(bot: &ClientboundLogin) -> ClientboundLogin {
    let mut l = bot.clone();
    l.player_id = MinecraftEntityId(SPECTATOR_ID);
    l.common.previous_game_type = OptionalGameType(Some(l.common.game_type));
    l.common.game_type = GameMode::Spectator;
    l
}

/// Vanilla's abilities for spectator mode.
pub fn abilities() -> ClientboundPlayerAbilities {
    ClientboundPlayerAbilities {
        flags: PlayerAbilitiesFlags {
            invulnerable: true,
            flying: true,
            can_fly: true,
            instant_break: false,
        },
        flying_speed: 0.05,
        walking_speed: 0.1,
    }
}

/// The client's own entry in the bot's tab list: spectator mode (a 1.21.4
/// client takes its own spectator mode, noclip included, from it).
pub fn own_entry_spectator(entries: &mut [PlayerInfoEntry], own: Uuid) {
    for e in entries.iter_mut().filter(|e| e.profile.uuid == own) {
        e.game_mode = GameMode::Spectator;
    }
}

/// The bot as the spectator sees it.
#[derive(Clone, Debug)]
pub struct FakeBot<'a> {
    /// The bot's profile (name and skin properties).
    pub profile: &'a azalea::auth::game_profile::GameProfile,
    pub game_mode: GameMode,
    pub position: azalea::Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub metadata: Option<&'a BTreeMap<u8, EntityDataValue>>,
    pub equipment: Vec<(EquipmentSlot, ItemStack)>,
    pub attributes: &'a [AttributeSnapshot],
}

impl FakeBot<'_> {
    /// Its unlisted tab entry: the bot's name and skin under
    /// [`fake_uuid`].
    pub fn tab_entry(&self) -> ClientboundPlayerInfoUpdate {
        let mut profile = self.profile.clone();
        profile.uuid = fake_uuid(self.profile.uuid);
        ClientboundPlayerInfoUpdate {
            actions: ActionEnumSet {
                add_player: true,
                initialize_chat: false,
                update_game_mode: true,
                update_listed: true,
                update_latency: false,
                update_display_name: false,
                update_list_order: false,
                update_hat: true,
            },
            entries: vec![PlayerInfoEntry {
                profile,
                game_mode: self.game_mode,
                listed: false,
                update_hat: true,
                ..PlayerInfoEntry::default()
            }],
        }
    }

    /// The packets that (re)spawn it: a removal first (a dead one stays on
    /// a client that keeps its level through a respawn), then the player,
    /// its metadata, equipment and attributes.
    pub fn spawn(&self) -> Vec<ClientboundGamePacket> {
        let id = MinecraftEntityId(FAKE_BOT_ID);
        let mut out = vec![
            ClientboundGamePacket::RemoveEntities(ClientboundRemoveEntities {
                entity_ids: vec![id],
            }),
            ClientboundGamePacket::AddEntity(ClientboundAddEntity {
                id,
                uuid: fake_uuid(self.profile.uuid),
                entity_type: EntityKind::Player,
                position: self.position,
                x_rot: pack_degrees(self.x_rot),
                y_rot: pack_degrees(self.y_rot),
                y_head_rot: pack_degrees(self.y_rot),
                data: 0,
                movement: QuantizedVelocity::default(),
            }),
        ];
        if let Some(m) = self.metadata.filter(|m| !m.is_empty()) {
            out.push(ClientboundGamePacket::SetEntityData(
                ClientboundSetEntityData {
                    id,
                    packed_items: EntityMetadataItems(
                        m.iter()
                            .map(|(i, v)| EntityDataItem {
                                index: *i,
                                value: v.clone(),
                            })
                            .collect(),
                    ),
                },
            ));
        }
        if !self.equipment.is_empty() {
            out.push(self.equipment_packet());
        }
        if !self.attributes.is_empty() {
            out.push(ClientboundGamePacket::UpdateAttributes(
                ClientboundUpdateAttributes {
                    entity_id: id,
                    values: self.attributes.to_vec(),
                },
            ));
        }
        out
    }

    pub fn equipment_packet(&self) -> ClientboundGamePacket {
        ClientboundGamePacket::SetEquipment(ClientboundSetEquipment {
            entity_id: MinecraftEntityId(FAKE_BOT_ID),
            slots: EquipmentSlots {
                slots: self.equipment.clone(),
            },
        })
    }

    /// Where it is now: position, rotation and head yaw.
    pub fn moved(&self) -> [ClientboundGamePacket; 2] {
        let id = MinecraftEntityId(FAKE_BOT_ID);
        [
            ClientboundGamePacket::EntityPositionSync(ClientboundEntityPositionSync {
                id,
                values: PositionMoveRotation {
                    pos: self.position,
                    delta: azalea::Vec3::ZERO,
                    look_direction: azalea::entity::LookDirection::new(self.y_rot, self.x_rot),
                },
                on_ground: self.on_ground,
            }),
            ClientboundGamePacket::RotateHead(ClientboundRotateHead {
                entity_id: id,
                y_head_rot: pack_degrees(self.y_rot),
            }),
        ]
    }
}

/// What the bot wears and holds, from its inventory menu (armour 5..=8,
/// hotbar 36..=44, offhand 45).
pub fn equipment(inv: &Inventory) -> Vec<(EquipmentSlot, ItemStack)> {
    let slot = |i: usize| {
        inv.inventory_menu
            .slot(i)
            .cloned()
            .unwrap_or(ItemStack::Empty)
    };
    vec![
        (
            EquipmentSlot::Mainhand,
            slot(36 + usize::from(inv.selected_hotbar_slot.min(8))),
        ),
        (EquipmentSlot::Offhand, slot(45)),
        (EquipmentSlot::Head, slot(5)),
        (EquipmentSlot::Chest, slot(6)),
        (EquipmentSlot::Legs, slot(7)),
        (EquipmentSlot::Feet, slot(8)),
    ]
}

/// What the proxy does with a packet from a spectating client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientVerdict {
    /// A command (or chat) for the bot app.
    AppCommand(String),
    /// Chat or a server command: not sent (the client is told).
    Chat,
    /// The client's keep-alive, or the acknowledgement of the proxy's own
    /// `StartConfiguration`: the proxy's own handling.
    Proxy,
    /// Everything else: dropped.
    Drop,
}

/// Nothing a spectator sends reaches the server: only commands and chat
/// for the bot app are taken (`app_chat` gives the text after the app's
/// chat prefix).
pub fn client(
    p: &ServerboundGamePacket,
    is_app: impl Fn(&str) -> bool,
    app_chat: impl Fn(&str) -> Option<String>,
) -> ClientVerdict {
    use ServerboundGamePacket as S;
    match p {
        S::KeepAlive(_) | S::ConfigurationAcknowledged(_) => ClientVerdict::Proxy,
        S::ChatCommand(c) if is_app(&c.command) => ClientVerdict::AppCommand(c.command.clone()),
        S::ChatCommandSigned(c) if is_app(&c.command) => {
            ClientVerdict::AppCommand(c.command.clone())
        }
        S::Chat(c) => match app_chat(&c.message) {
            Some(text) => ClientVerdict::AppCommand(text),
            None => ClientVerdict::Chat,
        },
        S::ChatCommand(_) | S::ChatCommandSigned(_) => ClientVerdict::Chat,
        _ => ClientVerdict::Drop,
    }
}

/// Lock the spectator's camera to the bot's player (`true`), or give it
/// back to its own (free flight).
pub fn camera(follow: bool) -> ClientboundGamePacket {
    ClientboundGamePacket::SetCamera(ClientboundSetCamera {
        camera_id: MinecraftEntityId(if follow { FAKE_BOT_ID } else { SPECTATOR_ID }),
    })
}

#[cfg(test)]
mod tests {
    use azalea::protocol::packets::game::{
        ClientboundAnimate, ClientboundEntityEvent, ClientboundGameEvent, ClientboundRespawn,
        ClientboundSetEntityMotion, ClientboundSetHealth, ClientboundSetPassengers,
        ServerboundAcceptTeleportation, ServerboundChat, ServerboundChatCommand,
        ServerboundMovePlayerPos, ServerboundPong, c_animate::AnimationAction,
    };

    use super::*;
    use crate::{plugin::raw_of, testutil::login as test_login};

    fn test_login_packet() -> ClientboundGamePacket {
        ClientboundGamePacket::Login(Box::new(test_login()))
    }

    const BOT: i32 = 42;

    fn ids() -> Ids {
        Ids {
            bot: MinecraftEntityId(BOT),
            own_uuid: Uuid::from_u128(1234),
        }
    }

    fn verdict_raw(p: &ClientboundGamePacket) -> FrameVerdict {
        let raw = raw_of(p);
        let (id, _) = read_var(&raw).unwrap();
        frame(id.cast_unsigned(), &raw, &ids())
    }

    fn replaced(v: FrameVerdict) -> ClientboundGamePacket {
        match v {
            FrameVerdict::Replace(raw) => codec::decode(&raw).unwrap(),
            v => panic!("not rewritten: {v:?}"),
        }
    }

    /// Everything addressed to the bot's entity id goes to the fake bot;
    /// other entities' packets are kept byte for byte.
    #[test]
    fn the_bots_entity_id_maps_to_the_fake_bot() {
        let animate = |id| {
            ClientboundGamePacket::Animate(ClientboundAnimate {
                id: MinecraftEntityId(id),
                action: AnimationAction::SwingMainHand,
            })
        };
        assert_eq!(verdict_raw(&animate(7)), FrameVerdict::Keep);
        assert_eq!(replaced(verdict_raw(&animate(BOT))), animate(FAKE_BOT_ID));
        let motion = ClientboundGamePacket::SetEntityMotion(ClientboundSetEntityMotion {
            id: MinecraftEntityId(BOT),
            delta: QuantizedVelocity::default(),
        });
        assert!(matches!(
            replaced(verdict_raw(&motion)),
            ClientboundGamePacket::SetEntityMotion(m) if m.id.0 == FAKE_BOT_ID
        ));
        // the bot rides something: the fake bot does
        let ride = ClientboundGamePacket::SetPassengers(ClientboundSetPassengers {
            vehicle: MinecraftEntityId(9),
            passengers: vec![MinecraftEntityId(8), MinecraftEntityId(BOT)],
        });
        assert!(matches!(
            replaced(verdict_raw(&ride)),
            ClientboundGamePacket::SetPassengers(s)
                if s.vehicle.0 == 9 && s.passengers == [MinecraftEntityId(8), MinecraftEntityId(FAKE_BOT_ID)]
        ));
        // an entity event (an int id): the totem goes to the fake bot, the
        // permission level is the client's own and dropped
        let ev = |id, event_id| {
            ClientboundGamePacket::EntityEvent(ClientboundEntityEvent {
                entity_id: MinecraftEntityId(id),
                event_id,
            })
        };
        assert_eq!(verdict_raw(&ev(3, 35)), FrameVerdict::Keep);
        assert_eq!(replaced(verdict_raw(&ev(BOT, 35))), ev(FAKE_BOT_ID, 35));
        assert_eq!(verdict_raw(&ev(BOT, 28)), FrameVerdict::Drop);
        // the bot's own pearl: its owner is the fake bot
        let pearl = |kind, data| {
            ClientboundGamePacket::AddEntity(ClientboundAddEntity {
                id: MinecraftEntityId(100),
                uuid: Uuid::from_u128(5),
                entity_type: kind,
                position: azalea::Vec3::ZERO,
                x_rot: 0,
                y_rot: 0,
                y_head_rot: 0,
                data,
                movement: QuantizedVelocity::default(),
            })
        };
        assert_eq!(
            replaced(verdict_raw(&pearl(EntityKind::EnderPearl, BOT))),
            pearl(EntityKind::EnderPearl, FAKE_BOT_ID)
        );
        assert_eq!(
            verdict_raw(&pearl(EntityKind::FallingBlock, BOT)),
            FrameVerdict::Keep,
            "a block state, not an owner"
        );
    }

    /// The client's own player's packets never reach it.
    #[test]
    fn own_player_packets_are_dropped() {
        for p in [
            ClientboundGamePacket::SetHealth(ClientboundSetHealth {
                health: 0.,
                food: 0,
                saturation: 0.,
            }),
            ClientboundGamePacket::PlayerAbilities(abilities()),
            ClientboundGamePacket::GameEvent(ClientboundGameEvent {
                event: EventType::ChangeGameMode,
                param: 0.,
            }),
        ] {
            assert_eq!(verdict_raw(&p), FrameVerdict::Drop, "{p:?}");
        }
        for id in [
            game_cb::PLAYER_POSITION,
            game_cb::CONTAINER_SET_CONTENT,
            game_cb::SET_HELD_SLOT,
            game_cb::PLAYER_COMBAT_KILL,
            game_cb::SET_CAMERA,
            game_cb::COOLDOWN,
            game_cb::SET_EXPERIENCE,
            game_cb::PING,
            game_cb::CHUNK_BATCH_FINISHED,
        ] {
            assert_eq!(rule(id), Rule::Drop, "{}", game_cb::NAMES[id as usize]);
        }
        // the weather is the world's
        let rain = ClientboundGamePacket::GameEvent(ClientboundGameEvent {
            event: EventType::StartRaining,
            param: 0.,
        });
        assert_eq!(verdict_raw(&rain), FrameVerdict::Keep);
    }

    /// A world change keeps the client in spectator mode, and a login
    /// gives it its own entity id.
    #[test]
    fn world_changes_force_spectator_mode() {
        let l = test_login_packet();
        let ClientboundGamePacket::Login(bot) = &l else {
            unreachable!()
        };
        let r = ClientboundGamePacket::Respawn(Box::new(ClientboundRespawn {
            common: bot.common.clone(),
            data_to_keep: 0,
        }));
        let ClientboundGamePacket::Respawn(got) = replaced(verdict_raw(&r)) else {
            panic!()
        };
        assert_eq!(got.common.game_type, GameMode::Spectator);
        assert_eq!(got.common.dimension, bot.common.dimension);
        let ClientboundGamePacket::Login(got) = replaced(verdict_raw(&l)) else {
            panic!()
        };
        assert_eq!(got.player_id.0, SPECTATOR_ID);
        assert_ne!(got.player_id, bot.player_id);
        assert_eq!(got.common.game_type, GameMode::Spectator);
        // the own tab entry follows; others don't
        let mut entries = vec![
            PlayerInfoEntry {
                profile: azalea::auth::game_profile::GameProfile::new(
                    Uuid::from_u128(1234),
                    "bot".into(),
                ),
                ..PlayerInfoEntry::default()
            },
            PlayerInfoEntry {
                profile: azalea::auth::game_profile::GameProfile::new(
                    Uuid::from_u128(9),
                    "other".into(),
                ),
                ..PlayerInfoEntry::default()
            },
        ];
        let update = ClientboundGamePacket::PlayerInfoUpdate(
            crate::encode::tab_list(entries.clone(), 128).remove(0),
        );
        let ClientboundGamePacket::PlayerInfoUpdate(got) = replaced(verdict_raw(&update)) else {
            panic!()
        };
        own_entry_spectator(&mut entries, Uuid::from_u128(1234));
        assert_eq!(got.entries, entries);
        assert_eq!(got.entries[0].game_mode, GameMode::Spectator);
        assert_eq!(got.entries[1].game_mode, GameMode::Survival);
    }

    #[test]
    fn the_fake_bot_is_another_player_with_the_bots_skin() {
        let mut profile =
            azalea::auth::game_profile::GameProfile::new(Uuid::from_u128(1234), "bot".into());
        Arc::make_mut(&mut profile.properties).map.insert(
            "textures".into(),
            azalea::auth::game_profile::ProfilePropertyValue {
                value: "skin".into(),
                signature: Some("sig".into()),
            },
        );
        let f = FakeBot {
            profile: &profile,
            game_mode: GameMode::Survival,
            position: azalea::Vec3::new(1., 2., 3.),
            y_rot: 90.,
            x_rot: 0.,
            on_ground: true,
            metadata: None,
            equipment: Vec::new(),
            attributes: &[],
        };
        let tab = f.tab_entry();
        let e = &tab.entries[0];
        assert_ne!(e.profile.uuid, profile.uuid);
        assert_eq!(e.profile.uuid, fake_uuid(profile.uuid));
        assert_eq!(e.profile.name, "bot");
        assert_eq!(e.profile.properties, profile.properties);
        assert!(!e.listed);
        let spawn = f.spawn();
        assert!(matches!(
            &spawn[1],
            ClientboundGamePacket::AddEntity(a)
                if a.id.0 == FAKE_BOT_ID && a.uuid == e.profile.uuid && a.entity_type == EntityKind::Player
        ));
        const {
            assert!(FAKE_BOT_ID != SPECTATOR_ID);
            // under the overlay ids a bot app uses
            assert!(FAKE_BOT_ID < 0x7EAD_0000 && SPECTATOR_ID < 0x7EAD_0000);
        }
    }

    /// Nothing the spectator sends is forwarded: commands and chat for the
    /// bot app are taken, the rest is dropped.
    #[test]
    fn client_packets_are_dropped_except_app_commands() {
        let app = |c: &str| c == "pp" || c.starts_with("pp ");
        let prefix = |m: &str| m.strip_prefix('!').map(str::to_owned);
        let cmd = |c: &str| {
            ServerboundGamePacket::ChatCommand(ServerboundChatCommand { command: c.into() })
        };
        let chat = |m: &str| {
            ServerboundGamePacket::Chat(ServerboundChat {
                message: m.into(),
                timestamp: 0,
                salt: 0,
                signature: None,
                last_seen_messages: Default::default(),
            })
        };
        assert_eq!(
            client(&cmd("pp help"), app, prefix),
            ClientVerdict::AppCommand("pp help".into())
        );
        assert_eq!(client(&cmd("tp 0 0 0"), app, prefix), ClientVerdict::Chat);
        assert_eq!(client(&chat("hi"), app, prefix), ClientVerdict::Chat);
        assert_eq!(
            client(&chat("!status"), app, prefix),
            ClientVerdict::AppCommand("status".into())
        );
        for p in [
            ServerboundGamePacket::AcceptTeleportation(ServerboundAcceptTeleportation { id: 1 }),
            ServerboundGamePacket::Pong(ServerboundPong { id: 1 }),
            ServerboundGamePacket::MovePlayerPos(ServerboundMovePlayerPos {
                pos: azalea::Vec3::ZERO,
                flags: Default::default(),
            }),
        ] {
            assert_eq!(client(&p, app, prefix), ClientVerdict::Drop, "{p:?}");
        }
    }

    #[test]
    fn the_camera_locks_to_the_fake_bot_or_back() {
        let id = |p: ClientboundGamePacket| match p {
            ClientboundGamePacket::SetCamera(c) => c.camera_id.0,
            p => panic!("{p:?}"),
        };
        assert_eq!(id(camera(true)), FAKE_BOT_ID);
        assert_eq!(id(camera(false)), SPECTATOR_ID);
    }
}

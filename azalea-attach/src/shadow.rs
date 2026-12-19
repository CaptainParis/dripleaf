//! The shadow store: server state Azalea doesn't model,
//! kept for the replay, fed from the packets the bot already decoded
//! (`ReceiveGamePacketEvent`, `ReceiveConfigPacketEvent`), so nothing is
//! decoded twice. It is kept from connect on whether a client is attached
//! or not (attach is on from connect), bounded per map, and dropped with
//! the bot app.
//!
//! Each kind is kept as the latest packet, or merged into one packet that
//! sets the whole state (boss bars, teams, the border, maps), so a replay
//! sends each piece of state once.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use azalea::{
    BlockPos,
    core::{entity_id::MinecraftEntityId, position::ChunkPos},
    entity::EntityDataValue,
    inventory::{ItemStack, components::EquipmentSlot},
    protocol::packets::{
        config::ClientboundConfigPacket,
        game::{
            ClientboundAddEntity, ClientboundBossEvent, ClientboundCooldown, ClientboundGamePacket,
            ClientboundInitializeBorder, ClientboundMapItemData, ClientboundSetDisplayObjective,
            ClientboundSetObjective, ClientboundSetPlayerTeam, ClientboundSetScore,
            ClientboundSetTitlesAnimation, ClientboundUpdateMobEffect,
            c_boss_event::{AddOperation, Operation},
            c_game_event::EventType,
            c_map_item_data::{MapPatch, OptionalMapPatch},
            c_set_objective,
            c_set_player_team::{self, Parameters},
        },
    },
    registry::{
        builtin::{BlockEntityKind, EntityKind},
        identifier::Identifier,
    },
};
use uuid::Uuid;

use crate::store::{Entry, SharedStore};

/// Caps of the store; past one, new keys are not kept and are counted.
pub const BOSS_BARS_CAP: usize = 64;
pub const OBJECTIVES_CAP: usize = 256;
pub const SCORES_CAP: usize = 4096;
pub const TEAMS_CAP: usize = 1024;
/// Team members over every team, and their names' bytes (a member name is
/// a string of up to 32 767 characters): every attach-enabled bot keeps
/// these, attached or not.
pub const TEAM_MEMBERS_CAP: usize = 8192;
pub const TEAM_MEMBER_BYTES_CAP: usize = 256 << 10;
pub const MAPS_CAP: usize = 64;
pub const EFFECTS_CAP: usize = 128;
pub const COOLDOWNS_CAP: usize = 256;
/// Configuration frames of one phase (a large public server sends about 20).
pub const CONFIG_FRAMES_CAP: usize = 256;
/// Entities whose equipment is kept (those that wear or hold something).
pub const EQUIPMENT_CAP: usize = 512;
/// Hanging entities (item frames, paintings) kept with their spawn packet
/// and metadata.
pub const HANGING_CAP: usize = 256;
/// Block entities of the kinds in [`keeps_block_entity`], and the bytes of
/// their data over all of them and for one (the engine's replay storage has
/// the same bound per block entity).
pub const BLOCK_ENTITIES_CAP: usize = 512;
pub const BLOCK_ENTITY_BYTES_CAP: usize = 256 << 10;
pub const BLOCK_ENTITY_NBT_CAP: usize = 8 << 10;

/// The vanilla title times (fade in, stay, fade out), in ticks.
const TITLE_TIMES: (u32, u32, u32) = (10, 70, 20);

/// Whether a block entity of this kind is kept for a replay without replay
/// storage (the degraded replay): the kinds that are rare in a world and
/// that a client draws from their data (a head's skin, a banner's patterns,
/// what lies on a campfire or in a spawner). Signs have the engine's own
/// store; containers show nothing of their data.
pub fn keeps_block_entity(kind: BlockEntityKind) -> bool {
    use BlockEntityKind as K;
    matches!(
        kind,
        K::Skull
            | K::Banner
            | K::Campfire
            | K::DecoratedPot
            | K::BrushableBlock
            | K::MobSpawner
            | K::TrialSpawner
            | K::Vault
            | K::Beacon
            | K::Conduit
            | K::EndGateway
    )
}

/// Whether this is a hanging entity: it spawns at its block with its facing
/// in the spawn data, which Azalea's model doesn't keep.
pub fn is_hanging(kind: EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::ItemFrame | EntityKind::GlowItemFrame | EntityKind::Painting
    )
}

/// A hanging entity as the server spawned it, with its metadata merged (an
/// item frame's item and rotation, a painting's variant).
#[derive(Clone, Debug)]
pub struct Hanging {
    pub spawn: ClientboundAddEntity,
    pub metadata: BTreeMap<u8, EntityDataValue>,
}

/// One kept block entity: its kind and its data as the server sent it.
#[derive(Clone, Debug)]
struct KeptBlockEntity {
    kind: BlockEntityKind,
    nbt: Box<[u8]>,
}

/// A block's place in the kept block entities: by chunk first, so a chunk's
/// entries are one range.
type BlockKey = (i32, i32, i32, i32, i32);

fn block_key(pos: BlockPos) -> BlockKey {
    (pos.x >> 4, pos.z >> 4, pos.y, pos.x, pos.z)
}

fn chunk_keys(chunk: ChunkPos) -> std::ops::RangeInclusive<BlockKey> {
    (chunk.x, chunk.z, i32::MIN, i32::MIN, i32::MIN)
        ..=(chunk.x, chunk.z, i32::MAX, i32::MAX, i32::MAX)
}

/// Singleton play packets, replayed as the latest one received.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum One {
    Difficulty,
    Abilities,
    Time,
    SpawnPosition,
    TickingState,
    TickingStep,
    Health,
    Experience,
    TabList,
    /// `GameEvent` 1 or 2 (start or stop rain).
    Rain,
    RainLevel,
    ThunderLevel,
}

#[derive(Clone, Debug)]
struct Team {
    /// The team's name, shared with [`Shadow::team_of`].
    name: Arc<str>,
    params: Parameters,
    players: BTreeSet<Arc<str>>,
}

#[derive(Clone, Debug)]
struct Map {
    data: ClientboundMapItemData,
    colors: Option<Box<[u8; 128 * 128]>>,
    used: u64,
}

#[derive(Clone, Debug)]
struct Border {
    packet: ClientboundInitializeBorder,
    /// When the lerp in `packet` started.
    at: Instant,
}

#[derive(Clone, Debug)]
struct Titles {
    title: Option<Arc<ClientboundGamePacket>>,
    subtitle: Option<Arc<ClientboundGamePacket>>,
    /// fade in, stay, fade out in ticks (vanilla defaults 10, 70, 20).
    times: (u32, u32, u32),
    at: Instant,
}

/// What is left of a title that has been up for `elapsed` ticks, as the
/// times a client starts it with now: the rest of the fade in, of the stay
/// and of the fade out. `None` once it is gone.
fn title_times_left(
    (fade_in, stay, fade_out): (u32, u32, u32),
    elapsed: u64,
) -> Option<(u32, u32, u32)> {
    let left = |phase: u32, before: u64| {
        // network-safe: at most `phase`, which is a u32
        u64::from(phase).saturating_sub(elapsed.saturating_sub(before)) as u32
    };
    let fade_in_left = left(fade_in, 0);
    let stay_left = left(stay, u64::from(fade_in));
    let fade_out_left = left(fade_out, u64::from(fade_in) + u64::from(stay));
    (fade_in_left > 0 || stay_left > 0 || fade_out_left > 0).then_some((
        fade_in_left,
        stay_left,
        fade_out_left,
    ))
}

/// One bot's login data: handles into the per-process store, for the
/// configuration replay and the T0 replay.
#[derive(Debug, Default)]
pub struct LoginSet {
    /// +1 at the first frame of each configuration phase.
    pub generation: u64,
    /// The allow-listed frames of the latest configuration phase, in stream
    /// order (`FinishConfiguration` is the replay's to add).
    pub frames: Vec<Arc<Entry>>,
    /// The latest play `UpdateTags` (a server sends one on a data pack
    /// reload; it replaces the configuration phase's tags on the client).
    pub tags: Option<Arc<Entry>>,
    /// The latest `UpdateRecipes` and `ServerData` (play; sent at join and on
    /// reload, the same across bots).
    pub recipes: Option<Arc<Entry>>,
    pub server_data: Option<Arc<Entry>>,
    /// The phase's `FinishConfiguration` came.
    pub complete: bool,
    /// The server's brand (`minecraft:brand`), for the refresh's server key.
    pub brand: Option<String>,
}

#[derive(Debug, Default)]
pub struct Shadow {
    /// Where login data goes (the process's; a private one by default).
    store: Arc<SharedStore>,
    login: LoginSet,
    /// A configuration phase is being received: its first frame starts a
    /// new generation.
    config_open: bool,
    ones: BTreeMap<One, Arc<ClientboundGamePacket>>,
    bars: BTreeMap<Uuid, AddOperation>,
    bar_order: Vec<Uuid>,
    objectives: BTreeMap<String, ClientboundSetObjective>,
    objective_order: Vec<String>,
    display: BTreeMap<u8, ClientboundSetDisplayObjective>,
    scores: BTreeMap<(String, String), ClientboundSetScore>,
    teams: BTreeMap<String, Team>,
    team_order: Vec<String>,
    /// Members over every team, and their names' bytes.
    team_members: usize,
    team_member_bytes: usize,
    /// The team each member is on (a name is on one team at a time).
    team_of: HashMap<Arc<str>, Arc<str>>,
    /// Own effects, with when each came (its duration runs from then).
    effects: BTreeMap<u32, (ClientboundUpdateMobEffect, Instant)>,
    /// What entities wear and hold, by entity id (only those with
    /// something).
    equipment: HashMap<MinecraftEntityId, Vec<(EquipmentSlot, ItemStack)>>,
    hanging: HashMap<MinecraftEntityId, Hanging>,
    block_entities: BTreeMap<BlockKey, KeptBlockEntity>,
    block_entity_bytes: usize,
    cooldowns: HashMap<Identifier, (u32, Instant)>,
    maps: BTreeMap<u32, Map>,
    map_clock: u64,
    border: Option<Border>,
    titles: Option<Titles>,
    /// Keys not kept because a cap was reached.
    pub capped: u64,
    /// Login frames kept unshared because the process store was full.
    pub unshared: u64,
}

fn tick_ms(t: Duration) -> u64 {
    u64::try_from(t.as_millis() / 50).unwrap_or(u64::MAX)
}

impl Shadow {
    /// A shadow whose login data goes into the process's `store`.
    pub fn with_store(store: Arc<SharedStore>) -> Self {
        Self {
            store,
            ..Self::default()
        }
    }

    /// Drop the login set, as if no configuration phase was seen (the
    /// proxy's fault injection).
    pub fn forget_login(&mut self) {
        self.login = LoginSet::default();
    }

    /// The bot's login data.
    pub fn login(&self) -> &LoginSet {
        &self.login
    }

    /// `p` encoded once (as the replay sends it) and kept in the store.
    fn keep(
        &mut self,
        state: azalea::protocol::packets::ConnectionProtocol,
        raw: Arc<[u8]>,
    ) -> Arc<Entry> {
        let s = self.store.insert(state, raw);
        if !s.shared {
            self.unshared += 1;
        }
        s.entry
    }

    /// A frame of a configuration phase, as the bot decoded it.
    pub fn config_packet(&mut self, p: &Arc<ClientboundConfigPacket>) {
        if !self.config_open {
            // a new phase: a new generation
            self.config_open = true;
            self.login = LoginSet {
                generation: self.login.generation + 1,
                ..LoginSet::default()
            };
        }
        let keep = match &**p {
            ClientboundConfigPacket::SelectKnownPacks(_)
            | ClientboundConfigPacket::RegistryData(_)
            | ClientboundConfigPacket::UpdateTags(_)
            | ClientboundConfigPacket::UpdateEnabledFeatures(_)
            | ClientboundConfigPacket::ServerLinks(_)
            | ClientboundConfigPacket::CustomReportDetails(_) => true,
            ClientboundConfigPacket::CustomPayload(c) => {
                let brand = c.identifier == Identifier::new("minecraft:brand");
                if brand {
                    self.login.brand =
                        azalea::buf::AzBuf::azalea_read(&mut std::io::Cursor::new(&c.data[..]))
                            .ok();
                }
                brand
            }
            ClientboundConfigPacket::FinishConfiguration(_) => {
                self.config_open = false;
                self.login.complete = true;
                false
            }
            _ => false,
        };
        if keep {
            if self.login.frames.len() >= CONFIG_FRAMES_CAP {
                self.capped += 1;
            } else {
                let raw = crate::plugin::raw_of(&**p);
                let e = self.keep(
                    azalea::protocol::packets::ConnectionProtocol::Configuration,
                    raw,
                );
                self.login.frames.push(e);
            }
        }
    }

    /// The configuration replay: the allow-listed frames in stream order
    /// (`FinishConfiguration` is the replay's to add).
    pub fn config_replay(&self) -> &[Arc<Entry>] {
        &self.login.frames
    }

    /// A play packet as the bot decoded it. `own` is the bot's entity id.
    pub fn game_packet(&mut self, p: &Arc<ClientboundGamePacket>, own: Option<i32>, now: Instant) {
        use ClientboundGamePacket as P;
        let one = match &**p {
            P::Login(_) => {
                // a new play phase: the client resets its level and HUD
                self.reset_play();
                return;
            }
            P::Respawn(_) => {
                // a new player entity: effects and cooldowns are the old one's
                self.effects.clear();
                self.cooldowns.clear();
                // and a new level: its entities and blocks are gone
                self.clear_level();
                return;
            }
            P::ChangeDifficulty(_) => One::Difficulty,
            P::PlayerAbilities(_) => One::Abilities,
            // login data: handles into the process store; commands
            // replay from the engine's CommandTree
            P::UpdateRecipes(_) | P::ServerData(_) | P::UpdateTags(_) => {
                let raw = crate::plugin::raw_of(&**p);
                let e = self.keep(azalea::protocol::packets::ConnectionProtocol::Game, raw);
                match &**p {
                    P::UpdateRecipes(_) => self.login.recipes = Some(e),
                    P::ServerData(_) => self.login.server_data = Some(e),
                    _ => self.login.tags = Some(e),
                }
                return;
            }
            P::SetTime(_) => One::Time,
            P::SetDefaultSpawnPosition(_) => One::SpawnPosition,
            P::TickingState(_) => One::TickingState,
            P::TickingStep(_) => One::TickingStep,
            P::SetHealth(_) => One::Health,
            P::SetExperience(_) => One::Experience,
            P::TabList(_) => One::TabList,
            P::GameEvent(g) => match g.event {
                EventType::StartRaining | EventType::StopRaining => One::Rain,
                EventType::RainLevelChange => One::RainLevel,
                EventType::ThunderLevelChange => One::ThunderLevel,
                _ => return,
            },
            P::BossEvent(b) => return self.boss(b),
            P::SetObjective(o) => return self.objective(o),
            P::SetDisplayObjective(d) => {
                self.display.insert(d.slot as u8, d.clone());
                return;
            }
            P::SetScore(s) => {
                use std::collections::btree_map::Entry;
                let key = (s.owner.clone(), s.objective_name.clone());
                let full = self.scores.len() >= SCORES_CAP;
                match self.scores.entry(key) {
                    Entry::Occupied(mut e) => {
                        let v = e.get_mut();
                        v.score = s.score;
                        v.display.clone_from(&s.display);
                        v.number_format.clone_from(&s.number_format);
                    }
                    Entry::Vacant(e) => {
                        if full {
                            self.capped += 1;
                        } else {
                            e.insert((**s).clone());
                        }
                    }
                }
                return;
            }
            P::ResetScore(r) => {
                match &r.objective_name {
                    Some(o) => {
                        self.scores.remove(&(r.owner.clone(), o.clone()));
                    }
                    None => self.scores.retain(|(owner, _), _| owner != &r.owner),
                }
                return;
            }
            P::SetPlayerTeam(t) => return self.team(t),
            P::UpdateMobEffect(e) if Some(e.entity_id.0) == own => {
                let k = e.mob_effect as u32;
                if self.effects.len() >= EFFECTS_CAP && !self.effects.contains_key(&k) {
                    self.capped += 1;
                } else {
                    self.effects.insert(k, (e.clone(), now));
                }
                return;
            }
            P::RemoveMobEffect(e) if Some(e.entity_id.0) == own => {
                self.effects.remove(&(e.effect as u32));
                return;
            }
            P::Cooldown(c) => {
                if c.duration == 0 {
                    self.cooldowns.remove(&c.cooldown_group);
                } else if self.cooldowns.len() >= COOLDOWNS_CAP
                    && !self.cooldowns.contains_key(&c.cooldown_group)
                {
                    self.capped += 1;
                } else {
                    self.cooldowns
                        .insert(c.cooldown_group.clone(), (c.duration, now));
                }
                return;
            }
            P::MapItemData(m) => return self.map(m),
            P::InitializeBorder(b) => {
                self.border = Some(Border {
                    packet: b.clone(),
                    at: now,
                });
                return;
            }
            P::SetBorderCenter(c) => {
                if let Some(b) = &mut self.border {
                    b.packet.new_center_x = c.new_center_x;
                    b.packet.new_center_z = c.new_center_z;
                }
                return;
            }
            P::SetBorderSize(s) => {
                if let Some(b) = &mut self.border {
                    b.packet.old_size = s.size;
                    b.packet.new_size = s.size;
                    b.packet.lerp_time = 0;
                }
                return;
            }
            P::SetBorderLerpSize(l) => {
                if let Some(b) = &mut self.border {
                    b.packet.old_size = l.old_size;
                    b.packet.new_size = l.new_size;
                    b.packet.lerp_time = l.lerp_time;
                    b.at = now;
                }
                return;
            }
            P::SetBorderWarningDelay(d) => {
                if let Some(b) = &mut self.border {
                    b.packet.warning_time = d.warning_delay;
                }
                return;
            }
            P::SetBorderWarningDistance(d) => {
                if let Some(b) = &mut self.border {
                    b.packet.warning_blocks = d.warning_blocks;
                }
                return;
            }
            P::SetTitleText(_) | P::SetSubtitleText(_) | P::SetTitlesAnimation(_) => {
                let t = self.titles.get_or_insert(Titles {
                    title: None,
                    subtitle: None,
                    times: TITLE_TIMES,
                    at: now,
                });
                match &**p {
                    P::SetTitleText(_) => {
                        t.title = Some(p.clone());
                        t.at = now;
                    }
                    P::SetSubtitleText(_) => t.subtitle = Some(p.clone()),
                    P::SetTitlesAnimation(a) => {
                        // 1.21.4 `Gui.setTimes`: a title that is up starts
                        // again with the new times; negative values keep the
                        // previous component.
                        if t.title.is_some()
                            && title_times_left(
                                t.times,
                                tick_ms(now.saturating_duration_since(t.at)),
                            )
                            .is_some()
                        {
                            t.at = now;
                        }
                        let keep = |new: u32, old: u32| if (new as i32) >= 0 { new } else { old };
                        t.times = (
                            keep(a.fade_in, t.times.0),
                            keep(a.stay, t.times.1),
                            keep(a.fade_out, t.times.2),
                        );
                    }
                    _ => {}
                }
                return;
            }
            P::ClearTitles(c) => {
                if c.reset_times {
                    self.titles = None;
                } else if let Some(t) = &mut self.titles {
                    t.title = None;
                    t.subtitle = None;
                }
                return;
            }
            P::SetEquipment(e) => return self.equip(e.entity_id, &e.slots.slots),
            P::AddEntity(a) if is_hanging(a.entity_type) => {
                if self.hanging.len() >= HANGING_CAP && !self.hanging.contains_key(&a.id) {
                    self.capped += 1;
                } else {
                    self.hanging.insert(
                        a.id,
                        Hanging {
                            spawn: a.clone(),
                            metadata: BTreeMap::new(),
                        },
                    );
                }
                return;
            }
            P::SetEntityData(d) => {
                if let Some(h) = self.hanging.get_mut(&d.id) {
                    for item in d.packed_items.0.iter() {
                        h.metadata.insert(item.index, item.value.clone());
                    }
                }
                return;
            }
            P::RemoveEntities(r) => {
                if !(self.equipment.is_empty() && self.hanging.is_empty()) {
                    for id in &r.entity_ids {
                        self.equipment.remove(id);
                        self.hanging.remove(id);
                    }
                }
                return;
            }
            P::LevelChunkWithLight(c) => {
                let chunk = ChunkPos::new(c.x, c.z);
                self.forget_chunk(chunk);
                for b in &c.chunk_data.block_entities {
                    if keeps_block_entity(b.kind) {
                        let pos = BlockPos::new(
                            (c.x << 4) | i32::from(b.packed_xz >> 4),
                            i32::from(b.y),
                            (c.z << 4) | i32::from(b.packed_xz & 15),
                        );
                        self.keep_block_entity(pos, b.kind, &b.data);
                    }
                }
                return;
            }
            P::ForgetLevelChunk(f) => return self.forget_chunk(f.pos),
            P::BlockEntityData(b) => {
                if keeps_block_entity(b.block_entity_type) {
                    self.keep_block_entity(b.pos, b.block_entity_type, &b.tag);
                }
                return;
            }
            P::BlockUpdate(b) => return self.block_changed(b.pos, b.block_state),
            P::SectionBlocksUpdate(u) => {
                if !self.block_entities.is_empty() {
                    for s in &u.states {
                        let pos = BlockPos::new(
                            (u.section_pos.x << 4) | i32::from(s.pos.x),
                            (u.section_pos.y << 4) | i32::from(s.pos.y),
                            (u.section_pos.z << 4) | i32::from(s.pos.z),
                        );
                        self.block_changed(pos, s.state);
                    }
                }
                return;
            }
            _ => return,
        };
        self.ones.insert(one, p.clone());
    }

    /// Merge a `SetEquipment` into what the entity wears; an entity with
    /// nothing left is not kept.
    fn equip(&mut self, id: MinecraftEntityId, slots: &[(EquipmentSlot, ItemStack)]) {
        let Some(worn) = self.equipment.get_mut(&id) else {
            let worn: Vec<_> = slots
                .iter()
                .filter(|(_, item)| item.is_present())
                .cloned()
                .collect();
            if worn.is_empty() {
                return;
            }
            if self.equipment.len() >= EQUIPMENT_CAP {
                self.capped += 1;
            } else {
                self.equipment.insert(id, worn);
            }
            return;
        };
        for (slot, item) in slots {
            worn.retain(|(s, _)| s != slot);
            if item.is_present() {
                worn.push((*slot, item.clone()));
            }
        }
        if worn.is_empty() {
            self.equipment.remove(&id);
        }
    }

    /// What an entity wears and holds, if anything.
    pub fn equipment(&self, id: MinecraftEntityId) -> &[(EquipmentSlot, ItemStack)] {
        self.equipment.get(&id).map_or(&[], Vec::as_slice)
    }

    /// A hanging entity as it was spawned, with its metadata.
    pub fn hanging(&self, id: MinecraftEntityId) -> Option<&Hanging> {
        self.hanging.get(&id)
    }

    /// The data of a kept block entity of `kind` at `pos`.
    pub fn block_entity(
        &self,
        pos: BlockPos,
        kind: BlockEntityKind,
    ) -> Option<azalea_protocol::simdnbt::owned::Nbt> {
        let kept = self.block_entities.get(&block_key(pos))?;
        if kept.kind != kind {
            return None;
        }
        azalea::buf::AzBuf::azalea_read(&mut std::io::Cursor::new(&kept.nbt[..])).ok()
    }

    fn keep_block_entity(
        &mut self,
        pos: BlockPos,
        kind: BlockEntityKind,
        nbt: &azalea_protocol::simdnbt::owned::Nbt,
    ) {
        let key = block_key(pos);
        self.forget_block_entity(key);
        let mut raw = Vec::new();
        // network-safe: writing into a Vec has no IO to fail
        let _ = azalea::buf::AzBuf::azalea_write(nbt, &mut raw);
        if raw.len() > BLOCK_ENTITY_NBT_CAP
            || self.block_entities.len() >= BLOCK_ENTITIES_CAP
            || self.block_entity_bytes + raw.len() > BLOCK_ENTITY_BYTES_CAP
        {
            self.capped += 1;
            return;
        }
        self.block_entity_bytes += raw.len();
        self.block_entities.insert(
            key,
            KeptBlockEntity {
                kind,
                nbt: raw.into(),
            },
        );
    }

    fn forget_block_entity(&mut self, key: BlockKey) {
        if let Some(old) = self.block_entities.remove(&key) {
            self.block_entity_bytes -= old.nbt.len();
        }
    }

    fn forget_chunk(&mut self, chunk: ChunkPos) {
        if self.block_entities.is_empty() {
            return;
        }
        let keys: Vec<BlockKey> = self
            .block_entities
            .range(chunk_keys(chunk))
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            self.forget_block_entity(key);
        }
    }

    /// A block changed: a kept block entity there goes unless the new block
    /// has one of the same kind.
    fn block_changed(&mut self, pos: BlockPos, state: azalea::block::BlockState) {
        if self.block_entities.is_empty() {
            return;
        }
        let key = block_key(pos);
        if self
            .block_entities
            .get(&key)
            .is_some_and(|kept| crate::degraded::state_block_entity_kind(state) != Some(kept.kind))
        {
            self.forget_block_entity(key);
        }
    }

    /// The level is replaced (a respawn): what was kept of its entities and
    /// blocks is gone with it.
    fn clear_level(&mut self) {
        self.equipment.clear();
        self.hanging.clear();
        self.block_entities.clear();
        self.block_entity_bytes = 0;
    }

    /// A server `StartConfiguration` was handled: the next configuration
    /// frames start a new phase.
    pub fn start_configuration(&mut self) {
        self.config_open = false;
    }

    fn reset_play(&mut self) {
        // the login data belongs to the configuration phase, not the play one
        let store = std::mem::take(&mut self.store);
        let login = std::mem::take(&mut self.login);
        let (capped, unshared, config_open) = (self.capped, self.unshared, self.config_open);
        *self = Self {
            store,
            login,
            config_open,
            capped,
            unshared,
            ..Self::default()
        };
    }

    fn boss(&mut self, b: &ClientboundBossEvent) {
        match &b.operation {
            Operation::Add(a) => {
                if !self.bars.contains_key(&b.id) {
                    if self.bars.len() >= BOSS_BARS_CAP {
                        self.capped += 1;
                        return;
                    }
                    self.bar_order.push(b.id);
                }
                self.bars.insert(b.id, a.clone());
            }
            Operation::Remove => {
                self.bars.remove(&b.id);
                self.bar_order.retain(|u| u != &b.id);
            }
            op => {
                let Some(a) = self.bars.get_mut(&b.id) else {
                    return;
                };
                match op {
                    Operation::UpdateProgress(p) => a.progress = *p,
                    Operation::UpdateName(n) => a.name = n.clone(),
                    Operation::UpdateStyle(s) => a.style = s.clone(),
                    Operation::UpdateProperties(p) => a.properties = p.clone(),
                    _ => {}
                }
            }
        }
    }

    fn objective(&mut self, o: &ClientboundSetObjective) {
        let name = &o.objective_name;
        match &o.method {
            c_set_objective::Method::Remove => {
                self.objectives.remove(name);
                self.objective_order.retain(|n| n != name);
                self.scores.retain(|(_, obj), _| obj != name);
                self.display.retain(|_, d| &d.objective_name != name);
            }
            c_set_objective::Method::Add {
                display_name,
                render_type,
                number_format,
            }
            | c_set_objective::Method::Change {
                display_name,
                render_type,
                number_format,
            } => {
                if !self.objectives.contains_key(name) {
                    if matches!(o.method, c_set_objective::Method::Change { .. }) {
                        return;
                    }
                    if self.objectives.len() >= OBJECTIVES_CAP {
                        self.capped += 1;
                        return;
                    }
                    self.objective_order.push(name.clone());
                }
                self.objectives.insert(
                    name.clone(),
                    ClientboundSetObjective {
                        objective_name: name.clone(),
                        method: c_set_objective::Method::Add {
                            display_name: display_name.clone(),
                            render_type: *render_type,
                            number_format: number_format.clone(),
                        },
                    },
                );
            }
        }
    }

    fn team(&mut self, t: &ClientboundSetPlayerTeam) {
        use c_set_player_team::Method as M;
        match &t.method {
            M::Add((params, players)) => {
                if let Some(old) = self.teams.remove(&t.name) {
                    self.forget_members(&old);
                } else {
                    if self.teams.len() >= TEAMS_CAP {
                        self.capped += 1;
                        return;
                    }
                    self.team_order.push(t.name.clone());
                }
                let mut team = Team {
                    name: Arc::from(t.name.as_str()),
                    params: params.clone(),
                    players: BTreeSet::new(),
                };
                self.join(&mut team, players);
                self.teams.insert(t.name.clone(), team);
            }
            M::Remove => {
                if let Some(old) = self.teams.remove(&t.name) {
                    self.forget_members(&old);
                }
                self.team_order.retain(|n| n != &t.name);
            }
            M::Change(params) => {
                if let Some(team) = self.teams.get_mut(&t.name) {
                    team.params = params.clone();
                }
            }
            M::Join(players) => {
                if let Some(mut team) = self.teams.remove(&t.name) {
                    self.join(&mut team, players);
                    self.teams.insert(t.name.clone(), team);
                }
            }
            M::Leave(players) => {
                if let Some(team) = self.teams.get_mut(&t.name) {
                    for p in players {
                        if team.players.remove(p.as_str()) {
                            self.team_of.remove(p.as_str());
                            self.team_members -= 1;
                            self.team_member_bytes -= p.len();
                        }
                    }
                }
            }
        }
    }

    fn forget_members(&mut self, team: &Team) {
        for p in &team.players {
            self.team_of.remove(p);
        }
        self.team_members -= team.players.len();
        self.team_member_bytes -= team.players.iter().map(|p| p.len()).sum::<usize>();
    }

    /// `players` join `team`, which is out of [`Self::teams`] meanwhile. As
    /// on a vanilla scoreboard (1.21.4 `Scoreboard.addPlayerToTeam`), a name
    /// that is on another team leaves that one first: replayed on two
    /// teams, the client would put it on whichever came last in the replay,
    /// not on the one the server has it on.
    fn join(&mut self, team: &mut Team, players: &[String]) {
        for p in players {
            if team.players.contains(p.as_str()) {
                continue;
            }
            if let Some((name, old)) = self.team_of.remove_entry(p.as_str()) {
                // moving costs no room: the name is counted already
                if let Some(old) = self.teams.get_mut(&*old) {
                    old.players.remove(&name);
                }
                self.team_of.insert(name.clone(), team.name.clone());
                team.players.insert(name);
                continue;
            }
            if self.team_members >= TEAM_MEMBERS_CAP
                || self.team_member_bytes + p.len() > TEAM_MEMBER_BYTES_CAP
            {
                self.capped += 1;
                continue;
            }
            self.team_members += 1;
            self.team_member_bytes += p.len();
            let name: Arc<str> = Arc::from(p.as_str());
            self.team_of.insert(name.clone(), team.name.clone());
            team.players.insert(name);
        }
    }

    fn map(&mut self, m: &ClientboundMapItemData) {
        self.map_clock += 1;
        let clock = self.map_clock;
        if !self.maps.contains_key(&m.map_id) && self.maps.len() >= MAPS_CAP {
            // least recently updated goes
            if let Some((&old, _)) = self.maps.iter().min_by_key(|(_, v)| v.used) {
                self.maps.remove(&old);
            }
        }
        let e = self.maps.entry(m.map_id).or_insert_with(|| Map {
            data: ClientboundMapItemData {
                map_id: m.map_id,
                scale: m.scale,
                locked: m.locked,
                decorations: None,
                color_patch: OptionalMapPatch(None),
            },
            colors: None,
            used: clock,
        });
        e.used = clock;
        e.data.scale = m.scale;
        e.data.locked = m.locked;
        if m.decorations.is_some() {
            e.data.decorations.clone_from(&m.decorations);
        }
        if let Some(p) = &m.color_patch.0 {
            let colors = e.colors.get_or_insert_with(|| Box::new([0; 128 * 128]));
            for row in 0..usize::from(p.height) {
                for col in 0..usize::from(p.width) {
                    let x = usize::from(p.start_x) + col;
                    let y = usize::from(p.start_y) + row;
                    if let (true, Some(c)) = (
                        x < 128 && y < 128,
                        p.map_colors.get(row * usize::from(p.width) + col),
                    ) {
                        colors[y * 128 + x] = *c;
                    }
                }
            }
        }
    }

    /// The latest singleton of `kind`.
    pub fn one(&self, kind: One) -> Option<&Arc<ClientboundGamePacket>> {
        self.ones.get(&kind)
    }

    /// Own effects and cooldowns, both with what is left of them (an effect
    /// that has run out by now is not replayed: the server's removal may
    /// still be on its way).
    pub fn own_player(&self, now: Instant) -> Vec<ClientboundGamePacket> {
        let mut out: Vec<ClientboundGamePacket> = self
            .effects
            .values()
            .filter_map(|(effect, at)| {
                let mut effect = effect.clone();
                // 1.21.4 `MobEffectInstance.INFINITE_DURATION`
                if effect.data.duration != -1 {
                    let left = i64::from(effect.data.duration).saturating_sub(
                        i64::try_from(tick_ms(now.saturating_duration_since(*at)))
                            .unwrap_or(i64::MAX),
                    );
                    effect.data.duration = i32::try_from(left).ok().filter(|left| *left > 0)?;
                }
                Some(ClientboundGamePacket::UpdateMobEffect(effect))
            })
            .collect();
        for (group, (duration, at)) in &self.cooldowns {
            let left =
                u64::from(*duration).saturating_sub(tick_ms(now.saturating_duration_since(*at)));
            if left > 0 {
                out.push(ClientboundGamePacket::Cooldown(ClientboundCooldown {
                    cooldown_group: group.clone(),
                    duration: u32::try_from(left).unwrap_or(u32::MAX),
                }));
            }
        }
        out
    }

    /// The world border with its lerp's remaining time.
    pub fn border(&self, now: Instant) -> Option<ClientboundInitializeBorder> {
        let b = self.border.as_ref()?;
        let mut p = b.packet.clone();
        if p.lerp_time > 0 {
            let done =
                u64::try_from(now.saturating_duration_since(b.at).as_millis()).unwrap_or(u64::MAX);
            if done >= p.lerp_time {
                p.old_size = p.new_size;
                p.lerp_time = 0;
            } else {
                // network-safe: ratios of finite sizes
                let f = done as f64 / p.lerp_time as f64;
                p.old_size += (p.new_size - p.old_size) * f;
                p.lerp_time -= done;
            }
        }
        Some(p)
    }

    /// Maps in the order they were last updated.
    pub fn maps(&self) -> Vec<ClientboundGamePacket> {
        let mut maps: Vec<&Map> = self.maps.values().collect();
        maps.sort_by_key(|m| m.used);
        maps.into_iter()
            .map(|m| {
                let mut d = m.data.clone();
                if let Some(colors) = &m.colors {
                    d.color_patch = OptionalMapPatch(Some(MapPatch {
                        width: 128,
                        height: 128,
                        start_x: 0,
                        start_y: 0,
                        map_colors: colors.to_vec(),
                    }));
                }
                ClientboundGamePacket::MapItemData(d)
            })
            .collect()
    }

    /// The HUD: tab header and footer, boss bars, objectives,
    /// display slots, scores, teams, an active title.
    pub fn hud(&self, now: Instant) -> Vec<ClientboundGamePacket> {
        use ClientboundGamePacket as P;
        let mut out = Vec::new();
        if let Some(t) = self.one(One::TabList) {
            out.push((**t).clone());
        }
        for id in &self.bar_order {
            if let Some(a) = self.bars.get(id) {
                out.push(P::BossEvent(Box::new(ClientboundBossEvent {
                    id: *id,
                    operation: Operation::Add(a.clone()),
                })));
            }
        }
        for n in &self.objective_order {
            if let Some(o) = self.objectives.get(n) {
                out.push(P::SetObjective(Box::new(o.clone())));
            }
        }
        out.extend(self.display.values().cloned().map(P::SetDisplayObjective));
        out.extend(
            self.scores
                .values()
                .map(|s| P::SetScore(Box::new(s.clone()))),
        );
        for n in &self.team_order {
            if let Some(t) = self.teams.get(n) {
                out.push(P::SetPlayerTeam(Box::new(ClientboundSetPlayerTeam {
                    name: n.clone(),
                    method: c_set_player_team::Method::Add((
                        t.params.clone(),
                        t.players.iter().map(|p| p.to_string()).collect(),
                    )),
                })));
            }
        }
        if let Some(t) = &self.titles {
            let animation = |(fade_in, stay, fade_out)| {
                P::SetTitlesAnimation(ClientboundSetTitlesAnimation {
                    fade_in,
                    stay,
                    fade_out,
                })
            };
            let left = t.title.as_ref().and_then(|_| {
                title_times_left(t.times, tick_ms(now.saturating_duration_since(t.at)))
            });
            match (left, &t.title) {
                // a title that is still up: with what is left of each of its
                // phases (the client starts it now). The client keeps these
                // times for its next title, as it would the server's; they
                // can't be set back while this one shows (`Gui.setTimes`
                // would start it again).
                (Some(left), Some(title)) => {
                    out.push(animation(left));
                    if let Some(st) = &t.subtitle {
                        out.push((**st).clone());
                    }
                    out.push((**title).clone());
                }
                // no title up: the times the server set, for the next one
                _ if t.times != TITLE_TIMES => out.push(animation(t.times)),
                _ => {}
            }
        }
        out
    }

    /// Kept entries, for the bounds and leak checks.
    pub fn entries(&self) -> usize {
        self.login.frames.len()
            + self.ones.len()
            + self.bars.len()
            + self.objectives.len()
            + self.display.len()
            + self.scores.len()
            + self.teams.len()
            + self.effects.len()
            + self.cooldowns.len()
            + self.maps.len()
            + self.equipment.len()
            + self.hanging.len()
            + self.block_entities.len()
    }
}

/// A bounded FIFO of pending items with a byte count (the live queue).
#[derive(Debug)]
pub struct ByteQueue<T> {
    items: VecDeque<(T, usize)>,
    bytes: usize,
}

impl<T> Default for ByteQueue<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
        }
    }
}

impl<T> ByteQueue<T> {
    pub fn push(&mut self, t: T, bytes: usize) {
        self.bytes += bytes;
        self.items.push_back((t, bytes));
    }
    pub fn pop(&mut self) -> Option<T> {
        let (t, b) = self.items.pop_front()?;
        self.bytes -= b;
        Some(t)
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn front(&self) -> Option<&T> {
        self.items.front().map(|(t, _)| t)
    }
    pub fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use azalea::{
        FormattedText,
        protocol::packets::game::{
            ClientboundResetScore, ClientboundSetBorderLerpSize, ClientboundTabList,
            c_boss_event::{BossBarColor, BossBarOverlay, Properties, Style},
            c_set_display_objective::DisplaySlot,
        },
    };

    use super::*;

    fn arc(p: ClientboundGamePacket) -> Arc<ClientboundGamePacket> {
        Arc::new(p)
    }

    fn add_bar() -> AddOperation {
        AddOperation {
            name: FormattedText::from("queue"),
            progress: 0.5,
            style: Style {
                color: BossBarColor::Pink,
                overlay: BossBarOverlay::Progress,
            },
            properties: Properties {
                darken_screen: false,
                play_music: false,
                create_world_fog: false,
            },
        }
    }

    #[test]
    fn hud_state_is_merged_and_bounded() {
        use ClientboundGamePacket as P;
        let now = Instant::now();
        let mut s = Shadow::default();
        let bar = Uuid::from_u128(1);
        for p in [
            P::TabList(Box::new(ClientboundTabList {
                header: "h1".into(),
                footer: "f".into(),
            })),
            P::TabList(Box::new(ClientboundTabList {
                header: "h2".into(),
                footer: "f".into(),
            })),
            P::BossEvent(Box::new(ClientboundBossEvent {
                id: bar,
                operation: Operation::Add(add_bar()),
            })),
            P::BossEvent(Box::new(ClientboundBossEvent {
                id: bar,
                operation: Operation::UpdateProgress(0.9),
            })),
            P::SetScore(Box::new(ClientboundSetScore {
                owner: "a".into(),
                objective_name: "o".into(),
                score: 1,
                display: None,
                number_format: None,
            })),
            P::SetScore(Box::new(ClientboundSetScore {
                owner: "a".into(),
                objective_name: "o".into(),
                score: 2,
                display: None,
                number_format: None,
            })),
            P::SetDisplayObjective(ClientboundSetDisplayObjective {
                slot: DisplaySlot::Sidebar,
                objective_name: "o".into(),
            }),
        ] {
            s.game_packet(&arc(p), Some(1), now);
        }
        let hud = s.hud(now);
        assert_eq!(hud.len(), 4, "{hud:?}");
        assert!(matches!(&hud[0], P::TabList(t) if t.header.to_string() == "h2"));
        assert!(
            matches!(&hud[1], P::BossEvent(b) if matches!(&b.operation, Operation::Add(a) if a.progress == 0.9))
        );
        assert!(matches!(&hud[3], P::SetScore(x) if x.score == 2));
        s.game_packet(
            &arc(P::ResetScore(ClientboundResetScore {
                owner: "a".into(),
                objective_name: None,
            })),
            Some(1),
            now,
        );
        s.game_packet(
            &arc(P::BossEvent(Box::new(ClientboundBossEvent {
                id: bar,
                operation: Operation::Remove,
            }))),
            Some(1),
            now,
        );
        assert_eq!(s.hud(now).len(), 2);
        // caps
        for i in 0..BOSS_BARS_CAP as u128 + 3 {
            s.game_packet(
                &arc(P::BossEvent(Box::new(ClientboundBossEvent {
                    id: Uuid::from_u128(100 + i),
                    operation: Operation::Add(add_bar()),
                }))),
                Some(1),
                now,
            );
        }
        assert_eq!(s.bars.len(), BOSS_BARS_CAP);
        assert_eq!(s.capped, 3);
    }

    fn team_packet(name: &str, method: c_set_player_team::Method) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::SetPlayerTeam(Box::new(
            ClientboundSetPlayerTeam {
                name: name.into(),
                method,
            },
        )))
    }

    fn params() -> Parameters {
        Parameters {
            display_name: "t".into(),
            options: 0,
            nametag_visibility: Default::default(),
            collision_rule: Default::default(),
            color: azalea::chat::style::ChatFormatting::Reset,
            player_prefix: "".into(),
            player_suffix: "".into(),
        }
    }

    /// The member cap was once per team (1 024
    /// teams x 4 096 names, no byte cap) and a join scanned the team's list.
    /// Now the members of all teams together are capped by count and by
    /// their names' bytes, joins are set lookups, and leaving or removing
    /// gives the room back.
    #[test]
    fn team_members_are_capped_over_all_teams_by_count_and_bytes() {
        use c_set_player_team::Method as M;
        let now = Instant::now();
        let mut s = Shadow::default();
        // many teams with many members each: the total stops at the cap
        for t in 0..64 {
            let players: Vec<String> = (0..1024).map(|i| format!("p{t}_{i}")).collect();
            s.game_packet(
                &team_packet(&format!("team{t}"), M::Add((params(), players))),
                None,
                now,
            );
        }
        let members: usize = s.teams.values().map(|t| t.players.len()).sum();
        assert_eq!(members, TEAM_MEMBERS_CAP);
        assert_eq!(s.team_members, TEAM_MEMBERS_CAP);
        assert_eq!(s.capped, (64 * 1024 - TEAM_MEMBERS_CAP) as u64);
        // a duplicate join costs nothing and isn't capped
        let capped = s.capped;
        s.game_packet(
            &team_packet("team0", M::Join(vec!["p0_0".into(); 1000])),
            None,
            now,
        );
        assert_eq!(s.capped, capped);
        // removing a team frees its members
        s.game_packet(&team_packet("team0", M::Remove), None, now);
        assert_eq!(s.team_members, TEAM_MEMBERS_CAP - 1024);
        s.game_packet(
            &team_packet("team1", M::Leave(vec!["p1_0".into(), "p1_0".into()])),
            None,
            now,
        );
        assert_eq!(s.team_members, TEAM_MEMBERS_CAP - 1025);
        // long names: the byte cap
        let mut s = Shadow::default();
        let long: Vec<String> = (0..64)
            .map(|i| format!("{i:05}{}", "x".repeat(32_000)))
            .collect();
        s.game_packet(&team_packet("t", M::Add((params(), long))), None, now);
        assert!(s.team_member_bytes <= TEAM_MEMBER_BYTES_CAP);
        let kept: usize = s.teams["t"].players.iter().map(|p| p.len()).sum();
        assert_eq!(kept, s.team_member_bytes);
        assert_eq!(s.teams["t"].players.len(), TEAM_MEMBER_BYTES_CAP / 32_005);
        // an Add over an existing team replaces its members
        s.game_packet(
            &team_packet("t", M::Add((params(), vec!["a".into()]))),
            None,
            now,
        );
        assert_eq!((s.team_members, s.team_member_bytes), (1, 1));
        let hud = s.hud(now);
        assert!(
            hud.iter()
                .any(|p| matches!(p, ClientboundGamePacket::SetPlayerTeam(t)
            if matches!(&t.method, M::Add((_, pl)) if pl == &vec!["a".to_owned()])))
        );
    }

    #[test]
    fn border_lerp_and_cooldowns_age() {
        use ClientboundGamePacket as P;
        let t0 = Instant::now();
        let mut s = Shadow::default();
        s.game_packet(
            &arc(P::InitializeBorder(ClientboundInitializeBorder {
                new_center_x: 0.,
                new_center_z: 0.,
                old_size: 100.,
                new_size: 100.,
                lerp_time: 0,
                new_absolute_max_size: 29_999_984,
                warning_blocks: 5,
                warning_time: 15,
            })),
            None,
            t0,
        );
        s.game_packet(
            &arc(P::SetBorderLerpSize(ClientboundSetBorderLerpSize {
                old_size: 100.,
                new_size: 200.,
                lerp_time: 10_000,
            })),
            None,
            t0,
        );
        let b = s.border(t0 + Duration::from_secs(5)).unwrap();
        assert!((b.old_size - 150.).abs() < 1e-9);
        assert_eq!(b.lerp_time, 5_000);
        assert_eq!(
            s.border(t0 + Duration::from_secs(11)).unwrap().old_size,
            200.
        );
        s.game_packet(
            &arc(P::Cooldown(ClientboundCooldown {
                cooldown_group: Identifier::new("minecraft:ender_pearl"),
                duration: 20,
            })),
            None,
            t0,
        );
        assert!(matches!(
            &s.own_player(t0 + Duration::from_millis(500))[..],
            [P::Cooldown(c)] if c.duration == 10
        ));
        assert!(s.own_player(t0 + Duration::from_secs(2)).is_empty());
        // a Login resets the play state, not the configuration
        s.game_packet(&arc(P::Login(Box::new(crate::testutil::login()))), None, t0);
        assert!(s.border(t0).is_none());
    }

    /// A name joined a second team and stayed on the first (a vanilla
    /// scoreboard moves it): the replay's two `Add`s put it on whichever
    /// came last, not where the server has it.
    #[test]
    fn a_name_joining_a_team_leaves_its_old_one() {
        use c_set_player_team::Method as M;
        let now = Instant::now();
        let mut s = Shadow::default();
        let names = |s: &Shadow, team: &str| -> Vec<String> {
            s.teams[team]
                .players
                .iter()
                .map(|p| p.to_string())
                .collect()
        };
        s.game_packet(
            &team_packet("red", M::Add((params(), vec!["ann".into(), "bob".into()]))),
            None,
            now,
        );
        s.game_packet(&team_packet("blue", M::Add((params(), vec![]))), None, now);
        // by Join
        s.game_packet(&team_packet("blue", M::Join(vec!["ann".into()])), None, now);
        assert_eq!(names(&s, "red"), ["bob"]);
        assert_eq!(names(&s, "blue"), ["ann"]);
        // by another team's Add
        s.game_packet(
            &team_packet("green", M::Add((params(), vec!["bob".into()]))),
            None,
            now,
        );
        assert!(names(&s, "red").is_empty());
        assert_eq!(names(&s, "green"), ["bob"]);
        // a move takes no room: two names, counted once each
        assert_eq!((s.team_members, s.team_member_bytes), (2, 6));
        assert_eq!(s.team_of.len(), 2);
        // leaving and removing forget where the names were
        s.game_packet(
            &team_packet("blue", M::Leave(vec!["ann".into()])),
            None,
            now,
        );
        s.game_packet(&team_packet("green", M::Remove), None, now);
        assert_eq!((s.team_members, s.team_member_bytes), (0, 0));
        assert!(s.team_of.is_empty());
        // and the names can join again
        s.game_packet(&team_packet("red", M::Join(vec!["ann".into()])), None, now);
        assert_eq!(names(&s, "red"), ["ann"]);
        // each name is on one team in the replay
        let mut seen = BTreeSet::new();
        for p in s.hud(now) {
            if let ClientboundGamePacket::SetPlayerTeam(t) = p
                && let M::Add((_, players)) = t.method
            {
                for name in players {
                    assert!(seen.insert(name.clone()), "{name} on two teams");
                }
            }
        }
    }

    fn effect(duration: i32) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::UpdateMobEffect(
            ClientboundUpdateMobEffect {
                entity_id: MinecraftEntityId(1),
                mob_effect: azalea::registry::builtin::MobEffect::Speed,
                data: azalea::entity::MobEffectData {
                    amplifier: 1,
                    duration,
                    flags: Default::default(),
                },
            },
        ))
    }

    /// An effect was replayed with the duration it had when the server sent
    /// it, however long ago: the client showed (and predicted with) a speed
    /// effect that had long run out.
    #[test]
    fn own_effects_are_replayed_with_what_is_left() {
        use ClientboundGamePacket as P;
        let t0 = Instant::now();
        let left = |s: &Shadow, at: Instant| -> Vec<i32> {
            s.own_player(at)
                .iter()
                .map(|p| match p {
                    P::UpdateMobEffect(e) => e.data.duration,
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        let mut s = Shadow::default();
        s.game_packet(&effect(200), Some(1), t0);
        assert_eq!(left(&s, t0), [200]);
        assert_eq!(left(&s, t0 + Duration::from_secs(4)), [120]);
        // run out: not replayed
        assert!(left(&s, t0 + Duration::from_secs(10)).is_empty());
        assert!(left(&s, t0 + Duration::from_secs(3600)).is_empty());
        // an infinite effect stays infinite
        s.game_packet(&effect(-1), Some(1), t0);
        assert_eq!(left(&s, t0 + Duration::from_secs(3600)), [-1]);
        // a new packet for the same effect starts its time again
        s.game_packet(&effect(100), Some(1), t0 + Duration::from_secs(60));
        assert_eq!(left(&s, t0 + Duration::from_secs(62)), [60]);
    }

    /// The replayed title's times were `fade_in: 0`, `stay`: everything
    /// left of the whole title (fade out included), `fade_out`: the whole
    /// fade out. A title that had 1 tick of its fade out left stayed up
    /// for 1 tick and then faded for the whole fade out again.
    #[test]
    fn a_title_is_replayed_with_what_is_left_of_each_phase() {
        use ClientboundGamePacket as P;
        assert_eq!(title_times_left((10, 70, 20), 0), Some((10, 70, 20)));
        assert_eq!(title_times_left((10, 70, 20), 4), Some((6, 70, 20)));
        assert_eq!(title_times_left((10, 70, 20), 10), Some((0, 70, 20)));
        assert_eq!(title_times_left((10, 70, 20), 50), Some((0, 30, 20)));
        assert_eq!(title_times_left((10, 70, 20), 80), Some((0, 0, 20)));
        assert_eq!(title_times_left((10, 70, 20), 99), Some((0, 0, 1)));
        assert_eq!(title_times_left((10, 70, 20), 100), None);
        assert_eq!(
            title_times_left((u32::MAX, u32::MAX, u32::MAX), u64::MAX),
            None
        );

        let t0 = Instant::now();
        let ticks = |n: u64| Duration::from_millis(50 * n);
        let times = |s: &Shadow, at: Instant| -> Vec<(u32, u32, u32)> {
            s.hud(at)
                .iter()
                .filter_map(|p| match p {
                    P::SetTitlesAnimation(a) => Some((a.fade_in, a.stay, a.fade_out)),
                    _ => None,
                })
                .collect()
        };
        let mut s = Shadow::default();
        s.game_packet(
            &arc(P::SetTitlesAnimation(ClientboundSetTitlesAnimation {
                fade_in: 20,
                stay: 100,
                fade_out: 40,
            })),
            None,
            t0,
        );
        // times set, no title yet: the times alone, for the next title
        assert_eq!(times(&s, t0), [(20, 100, 40)]);
        assert_eq!(s.hud(t0).len(), 1);
        s.game_packet(
            &arc(P::SetTitleText(Box::new(
                azalea::protocol::packets::game::ClientboundSetTitleText {
                    text: "hello".into(),
                },
            ))),
            None,
            t0,
        );
        assert_eq!(times(&s, t0 + ticks(130)), [(0, 0, 30)]);
        assert_eq!(s.hud(t0 + ticks(130)).len(), 2, "times, then the title");
        // gone: the server's times again
        assert_eq!(times(&s, t0 + ticks(160)), [(20, 100, 40)]);
        assert_eq!(s.hud(t0 + ticks(160)).len(), 1);
        // new times while the title is up start it again (`Gui.setTimes`)
        s.game_packet(
            &arc(P::SetTitlesAnimation(ClientboundSetTitlesAnimation {
                fade_in: 0,
                stay: 60,
                fade_out: 0,
            })),
            None,
            t0 + ticks(100),
        );
        // negative (-1) times keep the previous values (`Gui.setTimes`),
        // instead of overflowing to `u32::MAX`
        s.game_packet(
            &arc(P::SetTitlesAnimation(ClientboundSetTitlesAnimation {
                fade_in: u32::MAX,
                stay: 20,
                fade_out: u32::MAX,
            })),
            None,
            t0 + ticks(100),
        );
        assert_eq!(times(&s, t0 + ticks(130)), [(0, 20, 0)]);

        // a clock earlier than `at` never panics in replay
        assert_eq!(times(&s, t0), [(0, 20, 0)]);
    }

    /// A reload's `UpdateTags` in play wasn't kept: the replayed client
    /// had the configuration phase's tags, the server and the bot the new
    /// ones. It is login data like the recipes: kept through a respawn,
    /// replaced with the next configuration phase.
    #[test]
    fn a_play_update_tags_is_kept_with_the_login_set() {
        use ClientboundGamePacket as P;
        let now = Instant::now();
        let mut s = Shadow::default();
        s.config_packet(&brand("paper"));
        s.config_packet(&finish());
        assert!(s.login().tags.is_none());
        let tags = arc(P::UpdateTags(Box::new(
            azalea::protocol::packets::game::ClientboundUpdateTags {
                tags: azalea::protocol::common::tags::TagMap(Default::default()),
            },
        )));
        s.game_packet(&tags, None, now);
        let kept = s.login().tags.clone().expect("kept");
        assert_eq!(&*kept.raw, &*crate::plugin::raw_of(&*tags));
        s.start_configuration();
        s.config_packet(&brand("velocity"));
        assert!(s.login().tags.is_none());
    }

    fn add_entity(id: i32, kind: EntityKind) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::AddEntity(ClientboundAddEntity {
            id: MinecraftEntityId(id),
            uuid: Uuid::from_u128(id as u128),
            entity_type: kind,
            position: azalea::Vec3::new(1., 64., 1.),
            x_rot: 0,
            y_rot: 0,
            y_head_rot: 0,
            data: 3,
            movement: Default::default(),
        }))
    }

    fn equipment(id: i32, slot: EquipmentSlot, item: ItemStack) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::SetEquipment(
            azalea::protocol::packets::game::ClientboundSetEquipment {
                entity_id: MinecraftEntityId(id),
                slots: azalea::protocol::packets::game::c_set_equipment::EquipmentSlots {
                    slots: vec![(slot, item)],
                },
            },
        ))
    }

    /// What the degraded replay lacked and no refresh brings back when it
    /// is skipped: what entities wear, hanging entities, and the data of the
    /// block entities a client draws from. Kept from connect, merged as a
    /// client applies them, gone with their entity, chunk, block or level,
    /// and bounded.
    #[test]
    fn equipment_hanging_entities_and_drawn_block_entities_are_kept_bounded() {
        use ClientboundGamePacket as P;
        use azalea::registry::builtin::ItemKind;
        let now = Instant::now();
        let mut s = Shadow::default();
        let id = MinecraftEntityId;
        let helmet = ItemStack::new(ItemKind::IronHelmet, 1);
        let sword = ItemStack::new(ItemKind::IronSword, 1);

        // equipment merges by slot; an entity with nothing isn't kept
        s.game_packet(
            &equipment(5, EquipmentSlot::Head, helmet.clone()),
            None,
            now,
        );
        s.game_packet(
            &equipment(5, EquipmentSlot::Mainhand, sword.clone()),
            None,
            now,
        );
        s.game_packet(
            &equipment(6, EquipmentSlot::Head, ItemStack::Empty),
            None,
            now,
        );
        assert_eq!(
            s.equipment(id(5)),
            [
                (EquipmentSlot::Head, helmet.clone()),
                (EquipmentSlot::Mainhand, sword.clone())
            ]
        );
        assert!(s.equipment(id(6)).is_empty());
        assert_eq!(s.equipment.len(), 1);
        s.game_packet(
            &equipment(5, EquipmentSlot::Head, ItemStack::Empty),
            None,
            now,
        );
        assert_eq!(
            s.equipment(id(5)),
            [(EquipmentSlot::Mainhand, sword.clone())]
        );
        s.game_packet(
            &equipment(5, EquipmentSlot::Mainhand, ItemStack::Empty),
            None,
            now,
        );
        assert!(s.equipment.is_empty());

        // a hanging entity with its metadata; other kinds aren't kept
        s.game_packet(&add_entity(7, EntityKind::ItemFrame), None, now);
        s.game_packet(&add_entity(8, EntityKind::Cow), None, now);
        let data = |id: i32, index: u8, value: i32| {
            arc(P::SetEntityData(
                azalea::protocol::packets::game::ClientboundSetEntityData {
                    id: MinecraftEntityId(id),
                    packed_items: azalea::entity::EntityMetadataItems(vec![
                        azalea::entity::EntityDataItem {
                            index,
                            value: EntityDataValue::Int(value),
                        },
                    ]),
                },
            ))
        };
        s.game_packet(&data(7, 9, 1), None, now);
        s.game_packet(&data(7, 9, 2), None, now);
        s.game_packet(&data(8, 9, 2), None, now);
        let frame = s.hanging(id(7)).expect("kept");
        assert_eq!(frame.spawn.data, 3);
        assert_eq!(frame.metadata, [(9, EntityDataValue::Int(2))].into());
        assert!(s.hanging(id(8)).is_none());

        // gone with the entity
        s.game_packet(
            &equipment(7, EquipmentSlot::Head, helmet.clone()),
            None,
            now,
        );
        s.game_packet(
            &arc(P::RemoveEntities(
                azalea::protocol::packets::game::ClientboundRemoveEntities {
                    entity_ids: vec![id(7)],
                },
            )),
            None,
            now,
        );
        assert!(s.hanging(id(7)).is_none() && s.equipment(id(7)).is_empty());

        // block entities: only the kinds a client draws from their data
        let nbt = |text: &str| {
            azalea_protocol::simdnbt::owned::Nbt::Some(
                azalea_protocol::simdnbt::owned::BaseNbt::new(
                    "",
                    azalea_protocol::simdnbt::owned::NbtCompound::from_values(vec![(
                        "note".into(),
                        azalea_protocol::simdnbt::owned::NbtTag::String(text.into()),
                    )]),
                ),
            )
        };
        let block_entity = |pos: BlockPos, kind, tag: &azalea_protocol::simdnbt::owned::Nbt| {
            arc(P::BlockEntityData(
                azalea::protocol::packets::game::ClientboundBlockEntityData {
                    pos,
                    block_entity_type: kind,
                    tag: tag.clone(),
                },
            ))
        };
        let skull = BlockPos::new(-3, 70, 21);
        let chest = BlockPos::new(-4, 70, 21);
        s.game_packet(
            &block_entity(skull, BlockEntityKind::Skull, &nbt("steve")),
            None,
            now,
        );
        s.game_packet(
            &block_entity(chest, BlockEntityKind::Chest, &nbt("loot")),
            None,
            now,
        );
        assert_eq!(
            s.block_entity(skull, BlockEntityKind::Skull),
            Some(nbt("steve"))
        );
        assert_eq!(s.block_entity(skull, BlockEntityKind::Banner), None);
        assert_eq!(s.block_entity(chest, BlockEntityKind::Chest), None);
        // an update replaces it, and its bytes
        let before = s.block_entity_bytes;
        s.game_packet(
            &block_entity(skull, BlockEntityKind::Skull, &nbt("alex!")),
            None,
            now,
        );
        assert_eq!(
            s.block_entity(skull, BlockEntityKind::Skull),
            Some(nbt("alex!"))
        );
        assert_eq!(s.block_entity_bytes, before);
        // the block changes to one without that block entity: gone
        let air = azalea::block::BlockState::AIR;
        let head = azalea::block::BlockState::from(azalea::block::blocks::PlayerHead::default());
        s.game_packet(
            &arc(P::BlockUpdate(
                azalea::protocol::packets::game::ClientboundBlockUpdate {
                    pos: skull,
                    block_state: head,
                },
            )),
            None,
            now,
        );
        assert!(
            s.block_entity(skull, BlockEntityKind::Skull).is_some(),
            "still a head"
        );
        s.game_packet(
            &arc(P::BlockUpdate(
                azalea::protocol::packets::game::ClientboundBlockUpdate {
                    pos: skull,
                    block_state: air,
                },
            )),
            None,
            now,
        );
        assert!(s.block_entity(skull, BlockEntityKind::Skull).is_none());
        assert_eq!(s.block_entity_bytes, 0);
        // gone with its chunk, and only with its own
        let far = BlockPos::new(40, 70, 40);
        s.game_packet(
            &block_entity(skull, BlockEntityKind::Skull, &nbt("a")),
            None,
            now,
        );
        s.game_packet(
            &block_entity(far, BlockEntityKind::Banner, &nbt("b")),
            None,
            now,
        );
        s.game_packet(
            &arc(P::ForgetLevelChunk(
                azalea::protocol::packets::game::ClientboundForgetLevelChunk {
                    pos: ChunkPos::new(-1, 1),
                },
            )),
            None,
            now,
        );
        assert!(s.block_entity(skull, BlockEntityKind::Skull).is_none());
        assert!(s.block_entity(far, BlockEntityKind::Banner).is_some());

        // the caps: count for each, bytes for the block entities
        let capped = s.capped;
        for i in 0..(EQUIPMENT_CAP as i32 + 5) {
            s.game_packet(
                &equipment(1000 + i, EquipmentSlot::Head, helmet.clone()),
                None,
                now,
            );
        }
        for i in 0..(HANGING_CAP as i32 + 5) {
            s.game_packet(&add_entity(5000 + i, EntityKind::Painting), None, now);
        }
        assert_eq!(s.equipment.len(), EQUIPMENT_CAP);
        assert_eq!(s.hanging.len(), HANGING_CAP);
        assert_eq!(s.capped, capped + 10);
        let big = nbt(&"x".repeat(BLOCK_ENTITY_NBT_CAP));
        s.game_packet(
            &block_entity(skull, BlockEntityKind::Skull, &big),
            None,
            now,
        );
        assert!(
            s.block_entity(skull, BlockEntityKind::Skull).is_none(),
            "over 8 KiB"
        );
        let chunky = nbt(&"x".repeat(BLOCK_ENTITY_NBT_CAP - 64));
        for i in 0..64 {
            let at = BlockPos::new(i, 80, 0);
            s.game_packet(
                &block_entity(at, BlockEntityKind::Skull, &chunky),
                None,
                now,
            );
        }
        assert!(s.block_entity_bytes <= BLOCK_ENTITY_BYTES_CAP);
        assert!(s.block_entities.len() < 64);
        let kept: usize = s.block_entities.values().map(|b| b.nbt.len()).sum();
        assert_eq!(kept, s.block_entity_bytes);

        // a respawn is a new level: nothing of the old one is left
        s.game_packet(
            &arc(P::Respawn(Box::new(
                azalea::protocol::packets::game::ClientboundRespawn {
                    common: crate::testutil::common(
                        "minecraft:the_nether",
                        azalea::core::game_type::GameMode::Survival,
                    ),
                    data_to_keep: 0,
                },
            ))),
            None,
            now,
        );
        assert!(s.equipment.is_empty() && s.hanging.is_empty() && s.block_entities.is_empty());
        assert_eq!(s.block_entity_bytes, 0);
    }

    /// A chunk packet's block entities of the kept kinds are kept at their
    /// world position (also in negative chunks), replacing what the chunk
    /// had before.
    #[test]
    fn a_chunks_drawn_block_entities_are_kept_at_their_world_position() {
        use azalea::protocol::packets::game::c_level_chunk_with_light::BlockEntity;
        let now = Instant::now();
        let mut s = Shadow::default();
        let chunk = |entities: Vec<BlockEntity>| {
            let mut p = crate::encode::chunk_packet(ChunkPos::new(-2, 3), &Default::default());
            p.chunk_data.block_entities = entities;
            arc(ClientboundGamePacket::LevelChunkWithLight(Box::new(p)))
        };
        let entity = |x: u8, y: i16, z: u8, kind| BlockEntity {
            packed_xz: (x << 4) | z,
            y,
            kind,
            data: crate::degraded::empty_nbt(),
        };
        s.game_packet(
            &chunk(vec![
                entity(5, -60, 9, BlockEntityKind::Banner),
                entity(6, -60, 9, BlockEntityKind::Chest),
            ]),
            None,
            now,
        );
        let banner = BlockPos::new(-32 + 5, -60, 48 + 9);
        assert!(s.block_entity(banner, BlockEntityKind::Banner).is_some());
        assert_eq!(s.block_entities.len(), 1, "the chest isn't kept");
        // the chunk again, without it
        s.game_packet(
            &chunk(vec![entity(1, 0, 1, BlockEntityKind::Skull)]),
            None,
            now,
        );
        assert!(s.block_entity(banner, BlockEntityKind::Banner).is_none());
        assert_eq!(s.block_entities.len(), 1);
    }

    fn cfg(p: ClientboundConfigPacket) -> Arc<ClientboundConfigPacket> {
        Arc::new(p)
    }

    fn brand(name: &str) -> Arc<ClientboundConfigPacket> {
        cfg(ClientboundConfigPacket::CustomPayload(
            azalea::protocol::packets::config::ClientboundCustomPayload {
                identifier: Identifier::new("minecraft:brand"),
                data: azalea::buf::UnsizedByteArray(name.as_bytes().to_vec()),
            },
        ))
    }

    fn finish() -> Arc<ClientboundConfigPacket> {
        cfg(ClientboundConfigPacket::FinishConfiguration(
            azalea::protocol::packets::config::ClientboundFinishConfiguration,
        ))
    }

    fn server_data(motd: &str) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::ServerData(Box::new(
            azalea::protocol::packets::game::ClientboundServerData {
                motd: FormattedText::from(motd),
                icon_bytes: None,
            },
        )))
    }

    #[test]
    fn a_new_configuration_phase_replaces_the_login_set_and_a_respawn_doesnt() {
        use ClientboundGamePacket as P;
        let now = Instant::now();
        let store = Arc::new(SharedStore::default());
        let mut s = Shadow::with_store(store.clone());
        s.config_packet(&brand("paper"));
        assert!(!s.login().complete);
        s.config_packet(&finish());
        assert_eq!(s.login().generation, 1);
        assert!(s.login().complete);
        assert_eq!(s.config_replay().len(), 1);
        s.game_packet(
            &arc(P::Login(Box::new(crate::testutil::login()))),
            None,
            now,
        );
        s.game_packet(&server_data("hello"), None, now);
        let frame = s.config_replay()[0].clone();
        assert!(s.login().server_data.is_some());
        // a Respawn: the same login set
        s.game_packet(
            &arc(P::Respawn(Box::new(
                azalea::protocol::packets::game::ClientboundRespawn {
                    common: crate::testutil::common(
                        "minecraft:the_nether",
                        azalea::core::game_type::GameMode::Survival,
                    ),
                    data_to_keep: 0,
                },
            ))),
            None,
            now,
        );
        assert_eq!(s.login().generation, 1);
        assert!(Arc::ptr_eq(&s.config_replay()[0], &frame));
        assert!(s.login().server_data.is_some());
        // a new configuration phase (a transfer): a new set
        s.start_configuration();
        s.config_packet(&brand("velocity"));
        assert_eq!(s.login().generation, 2);
        assert!(!s.login().complete);
        assert!(s.login().server_data.is_none());
        assert_eq!(s.config_replay().len(), 1);
        assert!(!Arc::ptr_eq(&s.config_replay()[0], &frame));
        // the old phase's frame went with its last holder
        drop(frame);
        assert_eq!(store.entries(), 1);
    }

    #[test]
    fn two_bots_shadows_share_their_login_data_through_the_store() {
        let now = Instant::now();
        let store = Arc::new(SharedStore::default());
        let mut a = Shadow::with_store(store.clone());
        let mut b = Shadow::with_store(store.clone());
        for s in [&mut a, &mut b] {
            s.config_packet(&brand("paper"));
            s.config_packet(&finish());
            s.game_packet(&server_data("hello"), None, now);
        }
        assert!(Arc::ptr_eq(&a.config_replay()[0], &b.config_replay()[0]));
        assert!(Arc::ptr_eq(
            a.login().server_data.as_ref().unwrap(),
            b.login().server_data.as_ref().unwrap()
        ));
        assert_eq!(store.entries(), 2);
        // a full store: kept unshared and counted
        let full = Arc::new(SharedStore::new(1 << 20, 0));
        let mut c = Shadow::with_store(full);
        c.config_packet(&brand("paper"));
        assert_eq!(c.config_replay().len(), 1);
        assert_eq!(c.unshared, 1);
    }
}

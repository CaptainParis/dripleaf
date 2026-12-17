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
    protocol::packets::{
        config::ClientboundConfigPacket,
        game::{
            ClientboundBossEvent, ClientboundCooldown, ClientboundGamePacket,
            ClientboundInitializeBorder, ClientboundMapItemData, ClientboundSetDisplayObjective,
            ClientboundSetObjective, ClientboundSetPlayerTeam, ClientboundSetScore,
            ClientboundUpdateMobEffect,
            c_boss_event::{AddOperation, Operation},
            c_game_event::EventType,
            c_map_item_data::{MapPatch, OptionalMapPatch},
            c_set_objective,
            c_set_player_team::{self, Parameters},
        },
    },
    registry::identifier::Identifier,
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
    params: Parameters,
    players: BTreeSet<String>,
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

/// One bot's login data: handles into the per-process store, for the
/// configuration replay and the T0 replay.
#[derive(Debug, Default)]
pub struct LoginSet {
    /// +1 at the first frame of each configuration phase.
    pub generation: u64,
    /// The allow-listed frames of the latest configuration phase, in stream
    /// order (`FinishConfiguration` is the replay's to add).
    pub frames: Vec<Arc<Entry>>,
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
    effects: BTreeMap<u32, ClientboundUpdateMobEffect>,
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
                return;
            }
            P::ChangeDifficulty(_) => One::Difficulty,
            P::PlayerAbilities(_) => One::Abilities,
            // login data: handles into the process store; commands
            // replay from the engine's CommandTree
            P::UpdateRecipes(_) | P::ServerData(_) => {
                let raw = crate::plugin::raw_of(&**p);
                let e = self.keep(azalea::protocol::packets::ConnectionProtocol::Game, raw);
                if matches!(&**p, P::UpdateRecipes(_)) {
                    self.login.recipes = Some(e);
                } else {
                    self.login.server_data = Some(e);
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
                            e.insert(s.clone());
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
                    self.effects.insert(k, e.clone());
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
                    times: (10, 70, 20),
                    at: now,
                });
                match &**p {
                    P::SetTitleText(_) => {
                        t.title = Some(p.clone());
                        t.at = now;
                    }
                    P::SetSubtitleText(_) => t.subtitle = Some(p.clone()),
                    P::SetTitlesAnimation(a) => t.times = (a.fade_in, a.stay, a.fade_out),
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
            _ => return,
        };
        self.ones.insert(one, p.clone());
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
                        if team.players.remove(p) {
                            self.team_members -= 1;
                            self.team_member_bytes -= p.len();
                        }
                    }
                }
            }
        }
    }

    fn forget_members(&mut self, team: &Team) {
        self.team_members -= team.players.len();
        self.team_member_bytes -= team.players.iter().map(String::len).sum::<usize>();
    }

    fn join(&mut self, team: &mut Team, players: &[String]) {
        for p in players {
            if team.players.contains(p) {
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
            team.players.insert(p.clone());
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

    /// Own effects and cooldowns, cooldowns with what is left.
    pub fn own_player(&self, now: Instant) -> Vec<ClientboundGamePacket> {
        let mut out: Vec<ClientboundGamePacket> = self
            .effects
            .values()
            .cloned()
            .map(ClientboundGamePacket::UpdateMobEffect)
            .collect();
        for (group, (duration, at)) in &self.cooldowns {
            let left = u64::from(*duration).saturating_sub(tick_ms(now - *at));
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
            let done = u64::try_from((now - b.at).as_millis()).unwrap_or(u64::MAX);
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
                out.push(P::BossEvent(ClientboundBossEvent {
                    id: *id,
                    operation: Operation::Add(a.clone()),
                }));
            }
        }
        for n in &self.objective_order {
            if let Some(o) = self.objectives.get(n) {
                out.push(P::SetObjective(o.clone()));
            }
        }
        out.extend(self.display.values().cloned().map(P::SetDisplayObjective));
        out.extend(self.scores.values().cloned().map(P::SetScore));
        for n in &self.team_order {
            if let Some(t) = self.teams.get(n) {
                out.push(P::SetPlayerTeam(ClientboundSetPlayerTeam {
                    name: n.clone(),
                    method: c_set_player_team::Method::Add((
                        t.params.clone(),
                        t.players.iter().cloned().collect(),
                    )),
                }));
            }
        }
        if let Some(t) = &self.titles {
            let (i, s, o) = t.times;
            let life = u64::from(i) + u64::from(s) + u64::from(o);
            if t.title.is_some() && tick_ms(now - t.at) < life {
                out.push(P::SetTitlesAnimation(
                    azalea::protocol::packets::game::ClientboundSetTitlesAnimation {
                        fade_in: 0,
                        stay: u32::try_from(life - tick_ms(now - t.at)).unwrap_or(0),
                        fade_out: o,
                    },
                ));
                if let Some(st) = &t.subtitle {
                    out.push((**st).clone());
                }
                if let Some(tt) = &t.title {
                    out.push((**tt).clone());
                }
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
            P::TabList(ClientboundTabList {
                header: "h1".into(),
                footer: "f".into(),
            }),
            P::TabList(ClientboundTabList {
                header: "h2".into(),
                footer: "f".into(),
            }),
            P::BossEvent(ClientboundBossEvent {
                id: bar,
                operation: Operation::Add(add_bar()),
            }),
            P::BossEvent(ClientboundBossEvent {
                id: bar,
                operation: Operation::UpdateProgress(0.9),
            }),
            P::SetScore(ClientboundSetScore {
                owner: "a".into(),
                objective_name: "o".into(),
                score: 1,
                display: None,
                number_format: None,
            }),
            P::SetScore(ClientboundSetScore {
                owner: "a".into(),
                objective_name: "o".into(),
                score: 2,
                display: None,
                number_format: None,
            }),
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
            &arc(P::BossEvent(ClientboundBossEvent {
                id: bar,
                operation: Operation::Remove,
            })),
            Some(1),
            now,
        );
        assert_eq!(s.hud(now).len(), 2);
        // caps
        for i in 0..BOSS_BARS_CAP as u128 + 3 {
            s.game_packet(
                &arc(P::BossEvent(ClientboundBossEvent {
                    id: Uuid::from_u128(100 + i),
                    operation: Operation::Add(add_bar()),
                })),
                Some(1),
                now,
            );
        }
        assert_eq!(s.bars.len(), BOSS_BARS_CAP);
        assert_eq!(s.capped, 3);
    }

    fn team_packet(name: &str, method: c_set_player_team::Method) -> Arc<ClientboundGamePacket> {
        arc(ClientboundGamePacket::SetPlayerTeam(
            ClientboundSetPlayerTeam {
                name: name.into(),
                method,
            },
        ))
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
        let kept: usize = s.teams["t"].players.iter().map(String::len).sum();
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
        s.game_packet(&arc(P::Login(crate::testutil::login())), None, t0);
        assert!(s.border(t0).is_none());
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
        arc(ClientboundGamePacket::ServerData(
            azalea::protocol::packets::game::ClientboundServerData {
                motd: FormattedText::from(motd),
                icon_bytes: None,
            },
        ))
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
        s.game_packet(&arc(P::Login(crate::testutil::login())), None, now);
        s.game_packet(&server_data("hello"), None, now);
        let frame = s.config_replay()[0].clone();
        assert!(s.login().server_data.is_some());
        // a Respawn: the same login set
        s.game_packet(
            &arc(P::Respawn(
                azalea::protocol::packets::game::ClientboundRespawn {
                    common: crate::testutil::common(
                        "minecraft:the_nether",
                        azalea::core::game_type::GameMode::Survival,
                    ),
                    data_to_keep: 0,
                },
            )),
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

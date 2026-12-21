//! Spectators: clients that watch the bot with a view of their own while
//! the bot (or another client) has control. Each is a spectator-mode player
//! next to the bot, which it sees as another player; the server's stream
//! reaches it through [`crate::spectator`]'s rules and nothing it sends
//! reaches the server except commands and chat for the bot app.
//!
//! A spectator joins through the proxy's own configuration phase and a
//! replay of the bot's world, from the replay storage the attach (or the
//! spectators before it) keeps on. A controller that spectates is moved
//! into the same state; a spectator that takes control gets the normal
//! attach replay and handover.

use azalea::{
    auth::game_profile::GameProfile,
    inventory::{ItemStack, components::EquipmentSlot},
};
use uuid::Uuid;

use super::{
    replay::{chunk_set, replay_entities, world_state},
    *,
};
use crate::spectator::{self, FrameVerdict};

/// The bot's player in the spectator's view moves at most this often.
pub const SPECTATOR_EVERY: Duration = Duration::from_millis(100);
/// A move of the bot this far between two updates (a teleport) places the
/// spectator at the bot again.
pub const FAR_MOVE: f64 = 64.;
/// After a world change the spectator is placed at the bot's next
/// position, or where the bot is after this long.
pub const PLACE_WAIT: Duration = Duration::from_secs(2);

/// Where a spectator is in joining.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WStage {
    /// Waiting for the bot to be in play with a complete login set (a new
    /// client waits in configuration, one that was playing in play).
    Hold,
    /// The proxy's own `StartConfiguration` went to the client; its
    /// acknowledgement is awaited.
    RestartAck,
    /// The configuration is replayed; the client's finish is awaited.
    Config,
    /// Play replay: chunks.
    Chunks,
    /// The rest is queued.
    Rest,
    /// In place: the live stream flows.
    Done,
}

/// One spectator view's state.
#[derive(Debug, Default)]
pub(super) struct SpecView {
    /// A world change went to the spectator: it is placed at the bot's
    /// position and the bot's player spawned again, once the bot's position
    /// is known (`teleported`) or after [`PLACE_WAIT`].
    pub need_place: Option<Instant>,
    /// The server moved the bot since the world change.
    pub teleported: bool,
    /// A `Login` gave the client a new tab list: the bot's entry again.
    pub need_tab: bool,
    /// The spectator was told it spectates.
    pub announced: bool,
    /// The chat history's length at the view's T0.
    pub chat_cutoff: u64,
    pub next_update: Option<Instant>,
    /// What the spectator last got of the bot's player: position, yaw,
    /// pitch, on ground; and its equipment.
    pub last: Option<(azalea::Vec3, f32, f32, bool)>,
    pub equipment: Vec<(EquipmentSlot, ItemStack)>,
    /// The proxy's own teleport ids toward the spectator.
    pub teleport_id: u32,
    /// The camera the spectator was last given: locked to the bot's player
    /// (`true`) or its own.
    pub camera: Option<bool>,
}

impl SpecView {
    fn next_teleport(&mut self) -> u32 {
        self.teleport_id = self.teleport_id.wrapping_add(1);
        self.teleport_id
    }
}

/// One spectating client.
pub(super) struct Watcher {
    /// Keeps the app's frames at 60 a second while a client is connected.
    full_rate: Option<azalea::FullRate>,
    link: Link,
    uuid: Uuid,
    name: String,
    link_state: LinkState,
    stage: WStage,
    /// A `FinishConfiguration` went toward the client and its own has not
    /// come back, or a `StartConfiguration` it has not acknowledged: the
    /// proxy makes no frame of its own meanwhile.
    pending: bool,
    epoch: u64,
    restarts: u32,
    chunks: VecDeque<ChunkPos>,
    tail: Vec<Arc<[u8]>>,
    /// Live frames after the replay's T0, until the replay is out.
    live: ByteQueue<Arc<[u8]>>,
    last_progress: Instant,
    ka_next: Instant,
    ka_sent: Option<u64>,
    last_client: Instant,
    allow_checked: Instant,
    obf_counted: u64,
    hold_ka: Instant,
    window: Instant,
    window_packets: u32,
    window_bytes: usize,
    chat_tokens: u32,
    chat_refill: Instant,
    spec: SpecView,
    pub(super) end: Option<DetachReason>,
}

impl Watcher {
    fn new(link: Link, uuid: Uuid, name: String, now: Instant) -> Self {
        Self {
            full_rate: None,
            link,
            uuid,
            name,
            link_state: LinkState::Config,
            stage: WStage::Hold,
            pending: false,
            epoch: 0,
            restarts: 0,
            chunks: VecDeque::new(),
            tail: Vec::new(),
            live: ByteQueue::default(),
            last_progress: now,
            ka_next: now + KEEPALIVE_EVERY,
            ka_sent: None,
            last_client: now,
            allow_checked: now,
            obf_counted: 0,
            hold_ka: now + HOLD_KEEPALIVE,
            window: now,
            window_packets: 0,
            window_bytes: 0,
            chat_tokens: CHAT_BURST,
            chat_refill: now,
            spec: SpecView::default(),
            end: None,
        }
    }

    /// A restart of the view: the client plays and is reconfigured into a
    /// new one.
    fn restart(&mut self, now: Instant) {
        self.link.drop_unsent();
        self.live.clear();
        self.chunks.clear();
        self.tail.clear();
        self.stage = WStage::Hold;
        self.last_progress = now;
        self.spec.last = None;
        self.spec.camera = None;
    }

    /// The live stream is queued for it (its replay is under way or done).
    fn takes_live(&self) -> bool {
        matches!(self.stage, WStage::Chunks | WStage::Rest | WStage::Done)
    }

    fn ready_for_app(&self) -> bool {
        self.stage == WStage::Done && self.link_state == LinkState::Play && !self.pending
    }
}

/// The bot's profile with its skin (its own tab entry's), else its login
/// profile.
fn bot_profile(world: &World, bot: Entity) -> Option<GameProfile> {
    let own = world.get::<azalea::player::GameProfileComponent>(bot)?;
    Some(
        world
            .get::<TabList>(bot)
            .and_then(|t| t.get(&own.0.uuid).map(|i| i.profile.clone()))
            .unwrap_or_else(|| own.0.clone()),
    )
}

/// The bot as the spectator sees it, from the model.
fn fake_bot<'w>(
    world: &'w World,
    bot: Entity,
    spawn: &SpawnInfo,
    profile: &'w GameProfile,
) -> spectator::FakeBot<'w> {
    let look = world.get::<LookDirection>(bot).copied().unwrap_or_default();
    let state = world.get::<ReplayEntityState>(bot);
    spectator::FakeBot {
        profile,
        game_mode: spawn.login.common.game_type,
        position: world
            .get::<Position>(bot)
            .map_or(azalea::Vec3::ZERO, |p| **p),
        y_rot: look.y_rot(),
        x_rot: look.x_rot(),
        on_ground: world.get::<Physics>(bot).is_some_and(Physics::on_ground),
        metadata: state.map(|s| &s.metadata),
        equipment: world
            .get::<Inventory>(bot)
            .map(spectator::equipment)
            .unwrap_or_default(),
        attributes: state.map_or(&[], |s| &s.attributes[..]),
    }
}

/// A moved position or rotation the spectator should see.
fn moved(
    last: Option<(azalea::Vec3, f32, f32, bool)>,
    now: (azalea::Vec3, f32, f32, bool),
) -> bool {
    last.is_none_or(|(p, y, x, g)| {
        p.distance_to(now.0) > 1e-3
            || (y - now.1).abs() > 0.5
            || (x - now.2).abs() > 0.5
            || g != now.3
    })
}

/// What a spectator is shown while it is taken out of its view: nothing but
/// the terminal frame.
fn disconnect_watcher(w: &mut Watcher, text: &str) {
    use azalea::protocol::packets::{
        config::ClientboundDisconnect as CD, game::ClientboundDisconnect as GD,
    };
    // the state the client reads after what is queued: configuration after
    // a `StartConfiguration` it hasn't acknowledged, play after a
    // `FinishConfiguration` it hasn't answered
    let config = match w.link_state {
        LinkState::Config => !w.pending,
        LinkState::Play => w.pending && w.stage == WStage::RestartAck,
    };
    let raw = if config {
        raw_of(&ClientboundConfigPacket::Disconnect(CD {
            reason: text.into(),
        }))
    } else {
        raw_of(&ClientboundGamePacket::Disconnect(Box::new(GD {
            reason: text.into(),
        })))
    };
    if !w.pending {
        w.link.drop_unsent();
    }
    w.link.send_raw(raw);
    w.link.close(crate::link::CLOSE_CAP);
}

impl Proxy {
    /// Whether a spectator can be replayed the bot's world now: replay
    /// storage is complete (the attach has taken T0, or spectators already
    /// keep it on).
    fn spectator_ready(&self) -> bool {
        !self.watchers.is_empty()
            || self.attach.as_ref().is_some_and(|a| {
                matches!(a.replay.stage, Stage::Chunks | Stage::Rest | Stage::Done)
            })
    }

    /// The spectators' run: new ones taken, the owner's requests, each
    /// spectator's input, timers, replay and output.
    pub(super) fn step_watchers(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let port = &self.plugin.port;
        let generation = self.generation;
        if port.watchers_waiting() {
            if self.spectator_ready() {
                for link in port.take_watcher_links_for(generation) {
                    self.add_watcher(world, link, now);
                }
            } else if self.attach.is_none() {
                // the attach went before the client was taken: nothing
                // keeps the bot's state for it
                for link in port.take_watcher_links_for(generation) {
                    let uuid = link.uuid;
                    crate::link::refuse(
                        link,
                        "Nobody is attached to the bot any more; connect again.",
                    );
                    port.watcher_gone_for(generation, uuid);
                }
            }
        }
        let req = self.plugin.port.take_spectator_requests_for(generation);
        if req.spectate {
            self.spectate_wanted = true;
        }
        if req.control.is_some() {
            self.control_wanted = req.control;
        }
        for uuid in req.kicks {
            if let Some(w) = self.watchers.iter_mut().find(|w| w.uuid == uuid) {
                w.end
                    .get_or_insert(DetachReason::Requested(AttachPhase::Spectator));
            }
        }
        if self.spectate_wanted {
            self.try_spectate(world, bot, now);
        }
        if let Some(uuid) = self.control_wanted {
            self.try_control(world, bot, uuid, now);
        }
        if self.watchers.is_empty() {
            return;
        }
        let mut ws = std::mem::take(&mut self.watchers);
        for w in &mut ws {
            self.watcher_step(world, bot, w, now);
        }
        self.flush_app_watchers(&mut ws);
        let mut keep = Vec::with_capacity(ws.len());
        for mut w in ws {
            if let Some(reason) = w.end.clone() {
                self.end_watcher(&mut w, reason);
            } else {
                keep.push(w);
            }
        }
        // spectators that joined while this ran stay
        keep.append(&mut self.watchers);
        self.watchers = keep;
        if self.watchers.is_empty() && self.attach.is_none() {
            self.storage_off_now(world, bot);
        }
    }

    fn add_watcher(&mut self, world: &World, link: crate::port::ClientLink, now: Instant) {
        info!(account = %self.plugin.port.account, client = %link.name, "spectator taken");
        self.plugin.port.count(ctr::SPECTATORS, 1);
        let (uuid, name) = (link.uuid, link.name.clone());
        let mut link = Link::new(link);
        link.set_obf(self.plugin.port.obf_for(uuid));
        let mut w = Watcher::new(link, uuid, name, now);
        w.full_rate = world
            .get_resource::<azalea::FrameWake>()
            .map(|f| f.full_rate());
        self.intervention_for(
            w.uuid,
            &w.name,
            AttachPhase::Spectator,
            InterventionKind::Spectate,
            "spectating".into(),
            None,
        );
        self.watchers.push(w);
    }

    /// A spectator ends: disconnected with the reason, its place freed.
    fn end_watcher(&mut self, w: &mut Watcher, reason: DetachReason) {
        info!(account = %self.plugin.port.account, client = %w.name, "spectator ends: {reason}");
        let text = format!("[attach] disconnected: {reason}");
        disconnect_watcher(w, &text);
        self.plugin.port.count(ctr::DETACHES, 1);
        self.intervention_for(
            w.uuid,
            &w.name,
            AttachPhase::Spectator,
            InterventionKind::Detach,
            reason.to_string(),
            Some(reason),
        );
        self.plugin.port.watcher_gone_for(self.generation, w.uuid);
    }

    /// Every spectator goes (the session ended, the app is going, a panic).
    pub(super) fn end_watchers(&mut self, reason: DetachReason) {
        let ws = std::mem::take(&mut self.watchers);
        for mut w in ws {
            self.end_watcher(&mut w, reason.clone());
        }
        self.spectate_wanted = false;
        self.control_wanted = None;
        self.plugin.port.clear_watchers_for(self.generation);
    }

    /// A controller that asked to spectate: carried out once it has
    /// control and is settled in play.
    fn try_spectate(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let in_play = self.bot_state == ConnectionProtocol::Game && self.spawn.is_some();
        let Some(a) = &self.attach else {
            self.spectate_wanted = false;
            return;
        };
        let ready = in_play
            && a.end.is_none()
            && a.link_state == LinkState::Play
            && settled(a)
            && a.controller == Controller::Human
            && a.handover_at.is_none();
        if !ready {
            return;
        }
        self.spectate_wanted = false;
        let Some(mut a) = self.attach.take() else {
            return;
        };
        let since = self.plugin.port.attached().map_or(0, |i| i.since);
        info!(account = %self.plugin.port.account, "attach: {} spectates; the bot has control", a.name);
        a.refresh.abort(&self.plugin.port, now);
        self.give_back(world, bot, &mut a, true);
        let moved = self
            .plugin
            .port
            .convert_to_spectator_for(self.generation, a.uuid, since);
        self.plugin.port.disarm_for(self.generation);
        self.plugin.port.count(ctr::SPECTATES, 1);
        if !moved {
            // the slot was taken from under it (an abandon) or the places
            // are full: it goes
            let mut w = self.watcher_of(a, now);
            disconnect_watcher(&mut w, "[attach] detached");
            if self.watchers.is_empty() {
                self.storage_off_now(world, bot);
            }
            return;
        }
        let mut w = self.watcher_of(a, now);
        w.link_state = LinkState::Play;
        // reconfigured into its own view once the bot is in play
        w.stage = WStage::Hold;
        self.intervention_for(
            w.uuid,
            &w.name,
            AttachPhase::Spectator,
            InterventionKind::Spectate,
            "spectating".into(),
            None,
        );
        self.watchers.push(w);
    }

    /// The spectator view of a client that was attached: its link, already
    /// in play.
    fn watcher_of(&self, a: Attach, now: Instant) -> Watcher {
        let mut w = Watcher::new(a.link, a.uuid, a.name, now);
        w.full_rate = a.full_rate;
        w.last_client = a.last_client;
        w.link_state = a.link_state;
        w.obf_counted = a.obf_counted;
        w
    }

    /// A client that may only spectate reached T0 as an attach: the bot
    /// gets its actuators back (nothing was handed over), the slot is freed
    /// and the client's replay is the spectator's.
    pub(super) fn anchor_to_watcher(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let Some(mut a) = self.attach.take() else {
            return;
        };
        let since = self.plugin.port.attached().map_or(0, |i| i.since);
        info!(account = %self.plugin.port.account, "attach: {} spectates (spectator only)", a.name);
        a.refresh.abort(&self.plugin.port, now);
        self.give_back(world, bot, &mut a, true);
        let moved = self
            .plugin
            .port
            .convert_to_spectator_for(self.generation, a.uuid, since);
        self.plugin.port.disarm_for(self.generation);
        let mut w = self.watcher_of(a, now);
        if !moved {
            disconnect_watcher(&mut w, "[attach] detached");
            if self.watchers.is_empty() {
                self.storage_off_now(world, bot);
            }
            return;
        }
        self.plugin.port.count(ctr::SPECTATORS, 1);
        self.intervention_for(
            w.uuid,
            &w.name,
            AttachPhase::Spectator,
            InterventionKind::Spectate,
            "spectating".into(),
            None,
        );
        // the client acknowledged the configuration: T0 of its view
        w.link_state = LinkState::Play;
        w.stage = WStage::Config;
        self.watcher_snapshot(world, bot, &mut w, now);
        self.watchers.push(w);
    }

    /// A spectator that takes control: a replay restart into the bot's own
    /// player, then the handover, as an attach. Only a client on the
    /// control list, with the slot free, and in place.
    fn try_control(&mut self, world: &mut World, bot: Entity, uuid: Uuid, now: Instant) {
        let in_play = self.bot_state == ConnectionProtocol::Game && self.spawn.is_some();
        let Some(i) = self.watchers.iter().position(|w| w.uuid == uuid) else {
            self.control_wanted = None;
            return;
        };
        if !crate::allow::allowed(&self.plugin.cfg.allow, uuid) {
            self.control_wanted = None;
            self.notice_to(i, "[attach] you may only spectate");
            return;
        }
        if self.attach.is_some() {
            // somebody controls: not now (the request goes, so it doesn't
            // take control later by itself)
            self.control_wanted = None;
            self.notice_to(i, "[attach] somebody controls the bot");
            return;
        }
        let w = &self.watchers[i];
        if !(in_play && w.ready_for_app()) {
            return;
        }
        if !self
            .plugin
            .port
            .promote_spectator_for(self.generation, uuid)
        {
            self.control_wanted = None;
            self.notice_to(i, "[attach] control is not available");
            return;
        }
        self.control_wanted = None;
        let w = self.watchers.remove(i);
        info!(account = %self.plugin.port.account, "attach: spectator {} takes control", w.name);
        self.plugin.port.count(ctr::CONTROLS, 1);
        self.plugin.port.count(ctr::ATTACHES, 1);
        let mut a = self.new_attach(w.link, w.uuid, w.name, now);
        a.full_rate = w.full_rate;
        a.last_client = w.last_client;
        a.link_state = LinkState::Play;
        a.replay.stage = Stage::RestartAck;
        a.obf_counted = w.obf_counted;
        a.link.drop_unsent();
        a.link.send_raw(game(ClientboundStartConfiguration));
        a.ledger.commit_start_configuration();
        a.teleports_consumed = a.teleports_delivered;
        a.replay.config_sent = true;
        a.refresh.skipped();
        a.phase = AttachPhase::Config;
        self.attach = Some(a);
        self.plugin
            .port
            .set_phase_for(self.generation, AttachPhase::Config);
        self.set_controller(world, bot, Controller::Replay);
    }

    /// A line of chat for one spectator (the notice of a refusal).
    fn notice_to(&mut self, i: usize, text: &str) {
        let Some(w) = self.watchers.get_mut(i) else {
            return;
        };
        if w.ready_for_app() {
            w.link.send_raw(game(ClientboundSystemChat {
                content: text.into(),
                overlay: false,
            }));
        }
    }

    /// The server asked the bot to reconfigure: every spectator starts its
    /// view again once the bot is back in play.
    pub(super) fn watchers_reconfigured(&mut self, now: Instant) {
        for w in &mut self.watchers {
            match w.stage {
                WStage::Hold => {}
                // the proxy's own restart is under way: the configuration
                // is replayed when the client acknowledges it, if the bot
                // is in play by then
                WStage::RestartAck => {}
                WStage::Config => {
                    w.end = Some(DetachReason::from("server reconfigured during the join"));
                }
                WStage::Chunks | WStage::Rest | WStage::Done => {
                    w.restarts += 1;
                    if w.restarts > RESTARTS_CAP + 1 && w.stage != WStage::Done {
                        w.end = Some(DetachReason::from(
                            "bot changed world 3 times while joining",
                        ));
                    }
                    w.restart(now);
                }
            }
        }
    }

    /// One server frame toward every spectator: rewritten once, then queued
    /// for each (the replay's frames wait for T0; a slow one is dropped).
    pub(super) fn feed_watchers(&mut self, id: u32, raw: Arc<[u8]>, now: Instant) {
        use game_cb as g;
        if self.watchers.is_empty() {
            return;
        }
        match id {
            g::KEEP_ALIVE
            | g::RESOURCE_PACK_PUSH
            | g::RESOURCE_PACK_POP
            | g::COOKIE_REQUEST
            | g::STORE_COOKIE
            | g::DISCONNECT
            | g::TRANSFER => return,
            g::START_CONFIGURATION => {
                self.watchers_reconfigured(now);
                return;
            }
            g::PLAYER_POSITION => {
                for w in &mut self.watchers {
                    w.spec.teleported = true;
                }
            }
            _ => {}
        }
        let Some(spawn) = &self.spawn else { return };
        let ids = spectator::Ids {
            bot: spawn.entity_id(),
            own_uuid: self.bot_uuid,
        };
        let port = &self.plugin.port;
        let name = game_cb::NAMES
            .get(id as usize)
            .copied()
            .unwrap_or("unknown");
        let raw = match spectator::frame(id, &raw, &ids) {
            FrameVerdict::Keep => raw,
            FrameVerdict::Drop => {
                port.count_labeled(ctr::SPECTATOR_DROPPED, name, 1);
                return;
            }
            FrameVerdict::Replace(r) => {
                port.count_labeled(ctr::SPECTATOR_REWRITTEN, name, 1);
                r
            }
        };
        let world_change = matches!(id, g::LOGIN | g::RESPAWN);
        let cap = self.plugin.cfg.spectator_queue_cap;
        for w in &mut self.watchers {
            if world_change {
                match w.stage {
                    // the replay is of the old world: again from the start
                    WStage::Chunks | WStage::Rest => {
                        w.restarts += 1;
                        if w.restarts > RESTARTS_CAP {
                            w.end = Some(DetachReason::from(
                                "bot changed world 3 times while joining",
                            ));
                        }
                        w.restart(now);
                        continue;
                    }
                    WStage::Done => {
                        // a new world for the spectator: placed at the bot's
                        // next position, with the bot's player spawned again
                        // (and its tab entry, after a login's new tab list)
                        w.spec.need_place = Some(now);
                        w.spec.teleported = false;
                        w.spec.need_tab |= id == g::LOGIN;
                        w.spec.camera = None;
                    }
                    _ => {}
                }
            }
            if !w.takes_live() {
                continue;
            }
            w.live.push(raw.clone(), raw.len());
            if w.link.unsent() + w.live.bytes() > cap && w.end.is_none() {
                w.end = Some(DetachReason::from(format!(
                    "spectator too slow: more than {} KiB unsent",
                    cap >> 10
                )));
            }
        }
    }

    fn watcher_step(&mut self, world: &mut World, bot: Entity, w: &mut Watcher, now: Instant) {
        self.watcher_input(world, bot, w, now);
        if w.end.is_none() {
            self.watcher_timers(w, now);
        }
        if w.end.is_none() {
            self.watcher_advance(world, bot, w, now);
        }
        if w.end.is_none() {
            watcher_flush_live(w);
            self.watcher_write(w, now);
        }
    }

    fn watcher_timers(&mut self, w: &mut Watcher, now: Instant) {
        if now.duration_since(w.last_client) >= CLIENT_SILENCE {
            w.end = Some(DetachReason::from("client keep-alive silent 30 s"));
            return;
        }
        if now >= w.ka_next && !w.pending && w.link_state == LinkState::Play {
            let id = now_ms();
            w.link.send_raw(game(
                azalea::protocol::packets::game::ClientboundKeepAlive { id },
            ));
            w.ka_sent = Some(id);
            w.ka_next = now + self.times.keepalive_every;
        }
        if now.duration_since(w.allow_checked) >= ALLOW_RECHECK {
            w.allow_checked = now;
            let cfg = &self.plugin.cfg;
            if !crate::allow::allowed(&cfg.allow, w.uuid)
                && !crate::allow::allowed(&cfg.spectator_allow, w.uuid)
            {
                w.end = Some(DetachReason::AllowListRemoved);
            }
        }
    }

    fn watcher_write(&mut self, w: &mut Watcher, now: Instant) {
        let cap = self.plugin.cfg.spectator_queue_cap;
        if w.link.obf_broken() {
            w.end
                .get_or_insert_with(|| "obfuscation dropped a frame the client needs".into());
            return;
        }
        if let Err(e) = w.link.poll_write() {
            w.end = Some(DetachReason::from(e));
        } else if w.link.unsent() + w.live.bytes() > cap {
            w.end = Some(DetachReason::from(format!(
                "spectator too slow: more than {} KiB unsent",
                cap >> 10
            )));
        } else if w.link.unsent() > 0 && now.duration_since(w.link.last_progress) >= STALL_CAP {
            w.end = Some(DetachReason::from("client not reading for 10 s"));
        }
    }

    fn watcher_advance(&mut self, world: &mut World, bot: Entity, w: &mut Watcher, now: Instant) {
        let bot_in_play = self.bot_state == ConnectionProtocol::Game && self.spawn.is_some();
        let epoch = self.marks.epoch;
        match w.stage {
            WStage::Hold => {
                if bot_in_play && !self.shadow.login().complete {
                    self.plugin.port.count(ctr::LOGIN_INCOMPLETE, 1);
                    w.end = Some(DetachReason::from(LOGIN_INCOMPLETE_TEXT));
                } else if bot_in_play
                    && !self.shadow.config_replay().is_empty()
                    && !w.pending
                    && w.link_state == LinkState::Config
                {
                    for p in self.shadow.config_replay() {
                        w.link.send_raw(p.raw.clone());
                    }
                    w.link
                        .send_raw(raw_of(&ClientboundConfigPacket::FinishConfiguration(
                            ClientboundFinishConfiguration,
                        )));
                    w.pending = true;
                    w.stage = WStage::Config;
                    w.last_progress = now;
                } else if bot_in_play
                    && !self.shadow.config_replay().is_empty()
                    && !w.pending
                    && w.link_state == LinkState::Play
                {
                    // a client that was playing: the proxy's own
                    // configuration phase
                    w.link.drop_unsent();
                    w.live.clear();
                    w.link.send_raw(game(ClientboundStartConfiguration));
                    w.pending = true;
                    w.stage = WStage::RestartAck;
                    w.last_progress = now;
                } else if now.duration_since(w.last_progress) >= self.times.hold_cap {
                    w.end = Some(DetachReason::from(format!(
                        "bot still not in play after {} s",
                        self.times.hold_cap.as_secs()
                    )));
                } else if w.link_state == LinkState::Config && now >= w.hold_ka {
                    w.hold_ka = now + HOLD_KEEPALIVE;
                    w.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                        azalea::protocol::packets::config::ClientboundKeepAlive { id: now_ms() },
                    )));
                }
            }
            WStage::RestartAck | WStage::Config => {
                if now.duration_since(w.last_progress) >= STALL_CAP {
                    w.end = Some(DetachReason::from("no replay progress for 10 s"));
                }
            }
            WStage::Chunks => {
                let holder = world.get::<WorldHolder>(bot).map(|h| {
                    let wd = h.shared.read();
                    (h.partial.clone(), wd.replay, wd.chunks.min_y())
                });
                let mut degraded_chunks = 0u64;
                let encoded = match holder {
                    Some((partial, counts, min_y)) => {
                        let mut sink = LinkSink {
                            link: &mut w.link,
                            t0: Instant::now(),
                        };
                        chunk_slice(w.epoch, epoch, &mut w.chunks, &mut sink, |pos| {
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
                                }
                                game(p)
                            })
                        })
                    }
                    None if w.epoch != epoch => None,
                    None => Some(0),
                };
                self.plugin
                    .port
                    .count(ctr::DEGRADED_CHUNKS, degraded_chunks);
                match encoded {
                    // the world changed: the restart is on its way
                    None => return,
                    Some(0) => {}
                    Some(_) => w.last_progress = now,
                }
                if w.chunks.is_empty() {
                    for t in std::mem::take(&mut w.tail) {
                        w.link.send_raw(t);
                    }
                    w.stage = WStage::Rest;
                } else if now.duration_since(w.last_progress) >= STALL_CAP {
                    w.end = Some(DetachReason::from("no replay progress for 10 s"));
                }
            }
            WStage::Rest => {
                if w.link.queued_frames() == 0 {
                    w.stage = WStage::Done;
                    w.restarts = 0;
                }
            }
            WStage::Done => {
                if bot_in_play {
                    self.watcher_tick(world, bot, w, now);
                }
            }
        }
    }

    pub(super) fn watcher_input(
        &mut self,
        world: &mut World,
        bot: Entity,
        w: &mut Watcher,
        now: Instant,
    ) {
        let polled = match w.link.poll_read() {
            Ok(p) => p,
            Err(e) => {
                w.end = Some(DetachReason::from(format!("client frame error: {e}")));
                return;
            }
        };
        if !polled.frames.is_empty() {
            w.last_client = now;
        }
        let dropped = w.link.obf_dropped();
        if dropped > w.obf_counted {
            self.plugin
                .port
                .count(ctr::OBF_DROPPED, dropped - w.obf_counted);
            w.obf_counted = dropped;
        }
        if now.duration_since(w.window) >= Duration::from_secs(1) {
            w.window = now;
            w.window_packets = 0;
            w.window_bytes = 0;
        }
        w.window_packets += u32::try_from(polled.frames.len()).unwrap_or(u32::MAX);
        w.window_bytes += polled.bytes.max(polled.inflated);
        if w.window_packets > CLIENT_PACKETS_PER_S || w.window_bytes > CLIENT_BYTES_PER_S {
            w.end = Some(DetachReason::from(
                "client flood (packets or bytes per second)",
            ));
            return;
        }
        let closed = polled.closed.clone();
        for raw in polled.frames {
            if w.end.is_some() {
                break;
            }
            match w.link_state {
                LinkState::Config => self.watcher_config_frame(world, bot, w, &raw, now),
                LinkState::Play => self.watcher_play_frame(w, &raw, now),
            }
        }
        if let Some(c) = closed {
            w.end.get_or_insert(DetachReason::from(c));
        }
    }

    fn watcher_config_frame(
        &mut self,
        world: &mut World,
        bot: Entity,
        w: &mut Watcher,
        raw: &[u8],
        now: Instant,
    ) {
        let p = match codec::decode::<ServerboundConfigPacket>(raw) {
            Ok(p) => p,
            Err(e) => {
                w.end = Some(DetachReason::from(format!(
                    "client protocol error (configuration): {e}"
                )));
                return;
            }
        };
        match p {
            ServerboundConfigPacket::FinishConfiguration(_) if w.stage == WStage::Config => {
                w.link_state = LinkState::Play;
                w.pending = false;
                w.last_progress = now;
                self.watcher_snapshot(world, bot, w, now);
            }
            ServerboundConfigPacket::FinishConfiguration(_) => {
                w.end = Some(DetachReason::from(
                    "client protocol error: unrequested finish configuration",
                ));
            }
            ServerboundConfigPacket::KeepAlive(k) if w.ka_sent == Some(k.id) => w.ka_sent = None,
            _ => self.plugin.port.count(ctr::SWALLOWED, 1),
        }
    }

    fn watcher_play_frame(&mut self, w: &mut Watcher, raw: &[u8], now: Instant) {
        let p = match codec::decode::<ServerboundGamePacket>(raw) {
            Ok(p) => p,
            Err(e) => {
                w.end = Some(DetachReason::from(format!("client protocol error: {e}")));
                return;
            }
        };
        let port = &self.plugin.port;
        match spectator::client(
            &p,
            |c| port.is_app_command(c),
            |m| port.app_chat(m).map(str::to_owned),
        ) {
            spectator::ClientVerdict::AppCommand(c) => {
                port.count(ctr::APP_COMMANDS, 1);
                port.push_command_from(w.uuid, &w.name, true, c);
            }
            spectator::ClientVerdict::Chat => {
                port.count(&format!("{}{{chat}}", ctr::SPECTATOR_CLIENT_DROPPED), 1);
                // told, at most once per chat token
                let refill = u32::try_from(
                    now.duration_since(w.chat_refill).as_millis() / CHAT_EVERY.as_millis(),
                )
                .unwrap_or(u32::MAX);
                if refill > 0 {
                    w.chat_tokens = w.chat_tokens.saturating_add(refill).min(CHAT_BURST);
                    w.chat_refill = now;
                }
                if w.chat_tokens > 0 {
                    w.chat_tokens -= 1;
                    if w.ready_for_app() {
                        w.link.send_raw(game(ClientboundSystemChat {
                            content:
                                "[attach] you are spectating: chat and commands don't reach the server"
                                    .into(),
                            overlay: false,
                        }));
                    }
                }
            }
            spectator::ClientVerdict::Proxy => match p {
                ServerboundGamePacket::KeepAlive(k) => {
                    if w.ka_sent == Some(k.id) {
                        w.ka_sent = None;
                    }
                }
                ServerboundGamePacket::ConfigurationAcknowledged(_) => {
                    if w.stage != WStage::RestartAck || !w.pending {
                        w.end = Some(DetachReason::from(
                            "client protocol error: unrequested configuration ack",
                        ));
                        return;
                    }
                    w.link_state = LinkState::Config;
                    w.pending = false;
                    w.stage = WStage::Hold;
                    w.last_progress = now;
                }
                _ => {}
            },
            spectator::ClientVerdict::Drop => port.count(ctr::SPECTATOR_CLIENT_DROPPED, 1),
        }
    }

    /// T0 of the spectator's view: its own spectator-mode player at the
    /// bot's position, the bot's world (chunks, entities, the tab list, the
    /// HUD) and the bot as another player.
    pub(super) fn watcher_snapshot(
        &mut self,
        world: &mut World,
        bot: Entity,
        w: &mut Watcher,
        now: Instant,
    ) {
        let Some(spawn) = self.spawn.clone() else {
            w.end = Some(DetachReason::from("the bot is not in play"));
            return;
        };
        let Some(profile) = bot_profile(world, bot) else {
            w.end = Some(DetachReason::from(
                "the bot has no profile for the spectator view",
            ));
            return;
        };
        let own_uuid = profile.uuid;
        let ids = spectator::Ids {
            bot: spawn.entity_id(),
            own_uuid,
        };
        let follow = self.plugin.port.follow();
        let (fake_tab, fake_spawn, last, equipment) = {
            let f = fake_bot(world, bot, &spawn, &profile);
            (
                f.tab_entry(),
                f.spawn(),
                (f.position, f.y_rot, f.x_rot, f.on_ground),
                f.equipment.clone(),
            )
        };
        let mut tab = tab_entries(world, bot);
        spectator::own_entry_spectator(&mut tab, own_uuid);
        let commands = self
            .commands_since_login
            .then(|| {
                world
                    .get::<azalea::secure_chat::CommandTree>(bot)
                    .map(|t| game(ClientboundGamePacket::Commands((*t.0).clone())))
            })
            .flatten();
        w.link.drop_unsent();
        w.live.clear();
        w.spec = SpecView {
            announced: w.spec.announced,
            teleport_id: w.spec.teleport_id,
            chat_cutoff: self.plugin.port.chat_seq(),
            ..SpecView::default()
        };
        let one = |k: One| self.shadow.one(k).map(|p| raw_of(&**p));
        let mut early: Vec<Arc<[u8]>> = vec![game(ClientboundGamePacket::Login(Box::new(
            spectator::login(&spawn.login),
        )))];
        early.extend(one(One::Difficulty));
        early.push(game(spectator::abilities()));
        // the spectator's place
        early.push(game(ClientboundPlayerPosition {
            id: w.spec.next_teleport(),
            change: PositionMoveRotation {
                pos: last.0,
                delta: azalea::Vec3::ZERO,
                look_direction: LookDirection::new(last.1, last.2),
            },
            relative: RelativeMovements::all_absolute(),
        }));
        early.extend(
            self.shadow
                .login()
                .server_data
                .as_ref()
                .map(|e| e.raw.clone()),
        );
        for part in encode::tab_list(tab, TAB_LIST_PART) {
            early.push(game(part));
        }
        early.push(game(fake_tab));
        let (state, center) = world_state(&self.shadow, &spawn, None, world, bot, now);
        early.extend(state);
        early.extend(commands);
        for e in early {
            w.link.send_raw(e);
        }
        w.chunks = chunk_set(world, bot, center);
        w.spec.last = Some(last);
        w.spec.equipment = equipment;

        // the tail: entities, the bot's player, links, maps, HUD (the bot's
        // own effects and cooldowns are the client's own: not sent)
        let found = replay_entities(world, bot, &self.shadow, None, spawn.entity_id());
        let mut links = found.links;
        if let Some(s) = world.get::<ReplayEntityState>(bot) {
            links.extend(encode::entity_links(
                MinecraftEntityId(spectator::FAKE_BOT_ID),
                s,
            ));
        }
        let mut tail: Vec<Arc<[u8]>> = Vec::new();
        let rewrite = |p| spectator::owned(p, &ids).map(|p| raw_of(&p));
        tail.extend(found.entities.into_iter().filter_map(rewrite));
        tail.extend(fake_spawn.iter().map(raw_of));
        tail.extend(links.into_iter().filter_map(rewrite));
        tail.extend(self.shadow.maps().iter().map(raw_of));
        tail.extend(self.shadow.hud(now).iter().map(raw_of));
        if follow {
            tail.push(raw_of(&spectator::camera(true)));
            w.spec.camera = Some(true);
        } else {
            w.spec.camera = Some(false);
        }
        self.plugin
            .port
            .count(ctr::DEGRADED_ENTITIES, found.degraded);
        w.tail = tail;
        w.epoch = self.marks.epoch;
        w.stage = WStage::Chunks;
        w.last_progress = now;
    }

    /// The spectator's view once its replay is done: told once, placed
    /// again after a world change, the bot's player moved and re-equipped,
    /// the camera as asked.
    fn watcher_tick(&mut self, world: &mut World, bot: Entity, w: &mut Watcher, now: Instant) {
        let port = &self.plugin.port;
        let Some(spawn) = self.spawn.as_ref() else {
            return;
        };
        if w.link_state != LinkState::Play || w.pending {
            return;
        }
        if !w.spec.announced {
            w.spec.announced = true;
            let name = port.status_name();
            let text = format!("[attach] you are spectating {name}");
            w.link.send_raw(game(ClientboundSystemChat {
                content: text.as_str().into(),
                overlay: false,
            }));
            for f in port.chat_history_frames_before(now, true, w.spec.chat_cutoff) {
                w.link.send_raw(f);
            }
        }
        if w.spec.next_update.is_some_and(|t| now < t) {
            return;
        }
        w.spec.next_update = Some(now + SPECTATOR_EVERY);
        let place = match w.spec.need_place {
            None => false,
            Some(t) if w.spec.teleported || now.duration_since(t) >= PLACE_WAIT => true,
            Some(_) => return,
        };
        let Some(profile) = bot_profile(world, bot) else {
            return;
        };
        let follow = port.follow();
        let f = fake_bot(world, bot, spawn, &profile);
        let state = (f.position, f.y_rot, f.x_rot, f.on_ground);
        let mut out: Vec<Arc<[u8]>> = Vec::new();
        let place_at = |spec: &mut SpecView| {
            game(ClientboundPlayerPosition {
                id: spec.next_teleport(),
                change: PositionMoveRotation {
                    pos: f.position,
                    delta: azalea::Vec3::ZERO,
                    look_direction: LookDirection::new(f.y_rot, f.x_rot),
                },
                relative: RelativeMovements::all_absolute(),
            })
        };
        if place {
            if w.spec.need_tab {
                out.push(game(f.tab_entry()));
            }
            out.push(place_at(&mut w.spec));
            out.extend(f.spawn().iter().map(raw_of));
            w.spec.need_place = None;
            w.spec.need_tab = false;
            w.spec.last = Some(state);
            w.spec.equipment.clone_from(&f.equipment);
            w.spec.camera = None;
        } else {
            if w.spec
                .last
                .is_some_and(|l| l.0.distance_to(state.0) > FAR_MOVE)
            {
                // the bot went far (a teleport): the spectator follows, or
                // it is left outside the chunks the server sends
                out.push(place_at(&mut w.spec));
            }
            if moved(w.spec.last, state) {
                out.extend(f.moved().iter().map(raw_of));
                w.spec.last = Some(state);
            }
            if f.equipment != w.spec.equipment {
                out.push(raw_of(&f.equipment_packet()));
                w.spec.equipment.clone_from(&f.equipment);
            }
        }
        if w.spec.camera != Some(follow) {
            if !follow {
                // free flight starts where the bot is
                out.push(raw_of(&spectator::camera(false)));
                out.push(place_at(&mut w.spec));
            } else {
                out.push(raw_of(&spectator::camera(true)));
            }
            w.spec.camera = Some(follow);
        }
        for raw in out {
            w.live.push(raw.clone(), raw.len());
        }
    }

    /// The app's notices and packets for the spectators in place, after
    /// the live packets. They wait in the port while a controller is not
    /// settled (the controller takes them first).
    pub(super) fn flush_app_watchers(&mut self, ws: &mut [Watcher]) {
        if !ws.iter().any(Watcher::ready_for_app) {
            return;
        }
        if self.attach.is_some() {
            // the controller's `flush_app` takes them, and gives them on
            return;
        }
        let notices = self.plugin.port.take_notices();
        let packets = self.plugin.port.take_client_packets();
        give_app(ws, &notices, &packets);
    }
}

/// The notices and the packets to every spectator in place.
pub(super) fn give_app(
    ws: &mut [Watcher],
    notices: &[String],
    packets: &[azalea::protocol::packets::game::ClientboundGamePacket],
) {
    for w in ws.iter_mut().filter(|w| w.ready_for_app()) {
        for text in notices {
            w.link.send_raw(game(ClientboundSystemChat {
                content: text.as_str().into(),
                overlay: false,
            }));
        }
        if w.live.front().is_none() {
            for p in packets {
                w.link.send_raw(raw_of(p));
            }
        }
    }
}

/// Live frames to the client, in order, once the replay is out.
fn watcher_flush_live(w: &mut Watcher) {
    if w.stage != WStage::Done || w.link_state != LinkState::Play || w.pending {
        return;
    }
    while let Some(raw) = w.live.pop() {
        w.link.send_raw(raw);
    }
}

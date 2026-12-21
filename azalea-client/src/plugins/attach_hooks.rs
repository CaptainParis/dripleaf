//! Hooks for an attach proxy that runs in the bot's process and lets a human
//! client take over the bot's connection.
//!
//! Each hook is off unless its component is on the client entity, so a
//! client without them behaves as upstream Azalea.
//!
//! None of them can change or drop a packet the server sent. The inbound tap
//! gets a clone of each frame's bytes after Azalea read it.

use std::sync::Arc;

use azalea_protocol::packets::ConnectionProtocol;
use bevy_ecs::prelude::*;

/// Every frame read from the network, in order, before it is decoded.
///
/// Frames that fail to decode are included. Injected packets
/// ([`RawConnection::injected_clientbound_packets`]) are not network frames
/// and are not tapped.
///
/// The tap only observes. It holds `Arc` clones of the bytes the reader
/// returned, and the packet is handled from the same bytes whatever the owner
/// does with them. The owner drains it with [`Self::take`] every `Update`.
/// Past [`FRAME_TAP_CAP`] undrained frames or [`FRAME_TAP_BYTES_CAP`]
/// undrained bytes, new frames are dropped and counted in
/// [`Self::overflowed`]. Their indexes are still used, so the owner sees the
/// gap. The proxy detaches its client when that happens.
///
/// [`RawConnection::injected_clientbound_packets`]: crate::connection::RawConnection::injected_clientbound_packets
#[derive(Component, Debug, Default)]
pub struct InboundFrameTap {
    /// Frames not yet taken, oldest first.
    frames: Vec<TappedFrame>,
    /// Sum of `raw.len()` over `frames`.
    bytes: usize,
    next_index: u64,
    /// Frames not kept because the tap was full.
    pub overflowed: u64,
}

/// The most undrained frames an [`InboundFrameTap`] holds.
pub const FRAME_TAP_CAP: usize = 65_536;

/// The most undrained frame bytes an [`InboundFrameTap`] holds.
///
/// Decoded chunk frames are tens of KiB each, so the frame cap alone would
/// allow gigabytes. The proxy's own queue toward a client is also capped at
/// 16 MiB.
pub const FRAME_TAP_BYTES_CAP: usize = 16 << 20;

/// One network frame: packet id and body, decrypted and decompressed.
#[derive(Clone, Debug)]
pub struct TappedFrame {
    /// 0 for the first frame read on this tap, then +1 per frame.
    pub index: u64,
    /// The connection's state when the frame was read, which is the state it
    /// is decoded in.
    pub state: ConnectionProtocol,
    pub raw: Arc<[u8]>,
}

impl InboundFrameTap {
    pub(crate) fn push(&mut self, state: ConnectionProtocol, raw: Arc<[u8]>) {
        let index = self.next_index;
        self.next_index += 1;
        if self.frames.len() >= FRAME_TAP_CAP
            || self.bytes.saturating_add(raw.len()) > FRAME_TAP_BYTES_CAP
        {
            self.overflowed += 1;
            return;
        }
        self.bytes += raw.len();
        self.frames.push(TappedFrame { index, state, raw });
    }

    /// [`Self::push`] for tests outside the crate.
    #[doc(hidden)]
    pub fn push_for_test(&mut self, state: ConnectionProtocol, raw: Arc<[u8]>) {
        self.push(state, raw);
    }

    /// The index the next frame will get (the number of frames tapped).
    pub fn next_index(&self) -> u64 {
        self.next_index
    }

    /// Take every frame not taken yet.
    pub fn take(&mut self) -> Vec<TappedFrame> {
        self.bytes = 0;
        std::mem::take(&mut self.frames)
    }

    /// Frames held, not taken yet.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Bytes held (summed over the frames' `raw`).
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// The gameplay gate.
///
/// While it is on the client entity (while a human takes over or controls
/// the bot), game packets the bot itself sends ([`Origin::Bot`]) are dropped
/// and counted, unless [`gate_passes`] says they are protocol upkeep that the
/// bot keeps owning. Packets sent with [`Origin::Proxy`] always pass.
///
/// This is a second line of defence behind [`azalea_entity::Frozen`]. While
/// the freeze works, the gate drops nothing.
///
/// [`Origin::Bot`]: crate::packet::game::Origin::Bot
/// [`Origin::Proxy`]: crate::packet::game::Origin::Proxy
#[derive(Component, Debug, Default)]
pub struct GameplayGate {
    /// Dropped packets by packet name.
    pub dropped: std::collections::BTreeMap<&'static str, u64>,
}

impl GameplayGate {
    pub fn dropped_total(&self) -> u64 {
        self.dropped.values().sum()
    }
}

/// Game packets the bot keeps sending through the gate: keep-alive, chat
/// acknowledgement and session (it signs for the human), the configuration
/// acknowledgement, the replies a proxy's reply ledger closes (teleport
/// accept, pong, chunk batch received), and the answers it owns while a
/// human controls (resource pack, cookie, custom payload).
pub fn gate_passes(packet: &azalea_protocol::packets::game::ServerboundGamePacket) -> bool {
    use azalea_protocol::packets::game::ServerboundGamePacket as P;
    matches!(
        packet,
        P::KeepAlive(_)
            | P::ChatAck(_)
            | P::ChatSessionUpdate(_)
            | P::ConfigurationAcknowledged(_)
            | P::AcceptTeleportation(_)
            | P::Pong(_)
            | P::ChunkBatchReceived(_)
            | P::ResourcePack(_)
            | P::CookieResponse(_)
            | P::CustomPayload(_)
    )
}

/// Every game packet the send observer wrote to a network connection, in
/// order, with its origin.
///
/// Only writes that returned `Ok` are listed, so without a network nothing
/// is listed. Gated packets aren't written and aren't listed. The owner
/// drains it every `Update`. Past [`WRITTEN_CAP`] undrained entries, the rest
/// are counted in `overflowed`.
#[derive(Component, Debug, Default)]
pub struct WrittenGamePackets {
    pub packets: Vec<WrittenGamePacket>,
    pub overflowed: u64,
}

/// The most undrained entries a [`WrittenGamePackets`] holds.
pub const WRITTEN_CAP: usize = 4096;

impl WrittenGamePackets {
    pub(crate) fn push(&mut self, p: WrittenGamePacket) {
        if self.packets.len() >= WRITTEN_CAP {
            self.overflowed += 1;
        } else {
            self.packets.push(p);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WrittenGamePacket {
    /// The packet's name (`ProtocolPacket::name`), e.g. `accept_teleportation`.
    pub name: &'static str,
    pub origin: crate::packet::game::Origin,
}

/// Switches for the replies Azalea sends by itself, which an attached human
/// client sends instead while it controls the bot.
///
/// A muted reply is not sent and is counted. The proxy's reply ledger knows
/// the request and answers it later if the client doesn't. Without the
/// component every reply is sent, as upstream.
///
/// Keep-alive and the configuration replies have no switch: the bot always
/// owns them.
#[derive(Component, Clone, Debug, Default)]
pub struct AutoReplies {
    /// `accept_teleportation` and the move after it, on a player position.
    pub teleport_accept: ReplySwitch,
    /// `chunk_batch_received` on a chunk batch finished.
    pub chunk_batch_received: ReplySwitch,
    /// `client_tick_end` every tick.
    pub client_tick_end: ReplySwitch,
    /// `pong` on a game-state ping.
    pub pong: ReplySwitch,
    /// `player_loaded` once the player's chunk is loaded.
    pub player_loaded: ReplySwitch,
    /// `client_information` when the client leaves the login state.
    pub client_information: ReplySwitch,
    /// `client_command` `PERFORM_RESPAWN` after the end credits (`WIN_GAME`),
    /// sent at once or delayed ([`crate::respawn::PendingCreditsRespawn`]).
    ///
    /// A muted respawn is owed ([`crate::respawn::MutedCreditsRespawn`]). It
    /// is sent when the switch is unmuted, unless the server respawned the
    /// player first.
    pub credits_respawn: ReplySwitch,
}

impl AutoReplies {
    /// Mute (`true`) or unmute every switch.
    pub fn set_all(&mut self, muted: bool) {
        for s in self.switches_mut() {
            s.muted = muted;
        }
    }

    fn switches_mut(&mut self) -> [&mut ReplySwitch; 7] {
        [
            &mut self.teleport_accept,
            &mut self.chunk_batch_received,
            &mut self.client_tick_end,
            &mut self.pong,
            &mut self.player_loaded,
            &mut self.client_information,
            &mut self.credits_respawn,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReplySwitch {
    pub muted: bool,
    /// Replies not sent because the switch was muted.
    pub muted_count: u64,
}

impl ReplySwitch {
    /// Returns `true` if the reply may be sent. A muted switch counts the
    /// reply instead.
    pub fn allow(&mut self) -> bool {
        if self.muted {
            self.muted_count += 1;
            false
        } else {
            true
        }
    }
}

/// Whether the reply that `switch` picks may be sent. With no `replies`
/// component, every reply may be sent.
pub(crate) fn reply_allowed(
    replies: Option<Mut<AutoReplies>>,
    switch: impl FnOnce(&mut AutoReplies) -> &mut ReplySwitch,
) -> bool {
    match replies {
        Some(mut r) => switch(&mut r).allow(),
        None => true,
    }
}

/// [`reply_allowed`] for `entity`'s switches in `replies`.
pub(crate) fn reply_allowed_for(
    replies: &mut Query<&mut AutoReplies>,
    entity: Entity,
    switch: impl FnOnce(&mut AutoReplies) -> &mut ReplySwitch,
) -> bool {
    reply_allowed(replies.get_mut(entity).ok(), switch)
}

/// Marker: while it is on a client entity, the client keeps the model data
/// that an attach proxy replays and that Azalea's handlers drop otherwise.
///
/// This covers block entities per chunk, biome updates, [`ReplayEntityState`]
/// on entities and [`ReplayTabExtras`]. Without the marker the handlers
/// behave as upstream and keep none of this.
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct ReplayStorage;

/// The object data of an entity's spawn (a projectile's owner, a falling
/// block's state). Always kept, with or without [`ReplayStorage`]: an
/// attach that starts after the spawn can't get it back from the server
/// for an entity that stays tracked (a pearl in a stasis chamber next to
/// the bot), and without it such entities can't be replayed at all. Four
/// bytes per entity.
#[derive(Clone, Component, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpawnData(pub i32);

/// Marker: while it is on a client entity, the handlers keep the client's
/// own [`ReplayEntityState`] (its metadata, attributes, passengers and
/// leash), with or without [`ReplayStorage`].
///
/// A server never re-tracks a player to itself, so no refresh brings this
/// state back. Other entities' state still needs [`ReplayStorage`]. An attach
/// proxy inserts the marker at connect. It outlives a disconnect, so the
/// next session keeps its own state again.
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct KeepOwnState;

/// The most passengers kept per vehicle.
pub const PASSENGERS_CAP: usize = 64;

static REPLAY_STORAGE_CAPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Entries that replay storage didn't keep because they were over a cap:
/// block entity NBT over 8 KiB, or passengers past [`PASSENGERS_CAP`].
///
/// The counter is process-wide. With several bot apps in one process it sums
/// over all of them, so it tells you that some bot hit a soft cap, not which
/// one. Use it for alerts, not to measure per-bot memory.
pub fn replay_storage_capped() -> u64 {
    REPLAY_STORAGE_CAPPED.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn count_replay_capped() {
    REPLAY_STORAGE_CAPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// What an entity's spawn and later packets said that Azalea's model doesn't
/// keep, merged the way vanilla's client applies them.
///
/// It holds:
/// - the spawn packet (rotation, head yaw, object data, velocity at spawn)
/// - the latest head yaw
/// - metadata items by index
/// - equipment by slot
/// - attributes by attribute
/// - passengers
/// - the leash holder
///
/// It lives on the entity, so it goes away with the entity and is bounded by
/// the entity cap.
#[derive(Clone, Component, Debug, Default)]
pub struct ReplayEntityState {
    pub spawn: Option<azalea_protocol::packets::game::ClientboundAddEntity>,
    /// From `rotate_head`, after the spawn.
    pub head_yaw: Option<i8>,
    pub metadata: std::collections::BTreeMap<u8, azalea_entity::EntityDataValue>,
    pub equipment: Vec<(
        azalea_inventory::components::EquipmentSlot,
        azalea_inventory::ItemStack,
    )>,
    pub attributes: Vec<azalea_protocol::packets::game::c_update_attributes::AttributeSnapshot>,
    pub passengers: Vec<azalea_core::entity_id::MinecraftEntityId>,
    /// The destination of the latest `set_entity_link`. `None` after an
    /// unleash (destination 0).
    pub leash_holder: Option<azalea_core::entity_id::MinecraftEntityId>,
    /// The world's storage epoch this was stored under.
    ///
    /// `None` for a client's own entity (kept under [`KeepOwnState`]) or the
    /// local player of another client in the world. That state is always
    /// current and is never cleared, because a server never resends it.
    pub epoch: Option<u64>,
}

impl ReplayEntityState {
    /// Whether this may be used under the world's current storage epoch.
    pub fn current(&self, world_epoch: u64) -> bool {
        self.epoch.is_none_or(|e| e == world_epoch)
    }

    /// Prepares for a write under `epoch`. A state from an older epoch is
    /// emptied first, then stamped with the new one.
    pub(crate) fn prepare(&mut self, epoch: Option<u64>) {
        if let Some(e) = epoch
            && self.epoch != Some(e)
        {
            *self = Self::default();
        }
        self.epoch = epoch;
    }

    /// What is left of a client's own state after a `Respawn`, as 1.21.4
    /// `handleRespawn` makes the new `LocalPlayer` from the old one.
    ///
    /// - The entity data is the new player's, unless `keep_entity_data`.
    /// - The attributes keep their base values (`assignBaseValues`), and their
    ///   modifiers only if `keep_attribute_modifiers`.
    /// - The new player rides nothing, carries nobody and isn't leashed.
    ///
    /// The server sends none of this again when it is unchanged on its
    /// side, so what stayed here would be replayed to an attaching client
    /// as the state of a player that no longer has it.
    pub(crate) fn respawned(&mut self, keep_entity_data: bool, keep_attribute_modifiers: bool) {
        if !keep_entity_data {
            self.metadata.clear();
        }
        if !keep_attribute_modifiers {
            for attribute in &mut self.attributes {
                attribute.modifiers = Vec::new();
            }
        }
        self.head_yaw = None;
        self.equipment = Vec::new();
        self.passengers = Vec::new();
        self.leash_holder = None;
    }

    pub(crate) fn merge_metadata(&mut self, items: &[azalea_entity::EntityDataItem]) {
        for item in items.iter() {
            self.metadata.insert(item.index, item.value.clone());
        }
    }

    pub(crate) fn merge_equipment(
        &mut self,
        slots: &[(
            azalea_inventory::components::EquipmentSlot,
            azalea_inventory::ItemStack,
        )],
    ) {
        for (slot, item) in slots {
            match self.equipment.iter_mut().find(|(s, _)| s == slot) {
                Some(e) => e.1 = item.clone(),
                None => self.equipment.push((*slot, item.clone())),
            }
        }
    }

    pub(crate) fn merge_attributes(
        &mut self,
        values: &[azalea_protocol::packets::game::c_update_attributes::AttributeSnapshot],
    ) {
        for v in values {
            match self
                .attributes
                .iter_mut()
                .find(|a| a.attribute == v.attribute)
            {
                Some(a) => *a = v.clone(),
                None => self.attributes.push(v.clone()),
            }
        }
    }
}

/// Change the [`ReplayEntityState`] of `entity` under `epoch` (see
/// [`epoch_for`]), inserting it if absent.
pub(crate) fn store_entity(
    commands: &mut Commands,
    entity: Entity,
    epoch: Option<u64>,
    f: impl FnOnce(&mut ReplayEntityState) + Send + 'static,
) {
    commands.entity(entity).queue(move |mut e: EntityWorldMut| {
        if let Some(mut s) = e.get_mut::<ReplayEntityState>() {
            s.prepare(epoch);
            f(&mut s);
        } else {
            let mut s = ReplayEntityState::default();
            s.prepare(epoch);
            f(&mut s);
            e.insert(s);
        }
    });
}

/// The epoch an entity state is stored under: `None` for a local player (a
/// client's own entity), otherwise the world's storage epoch.
pub(crate) fn epoch_for(is_local: bool, world_epoch: u64) -> Option<u64> {
    (!is_local).then_some(world_epoch)
}

/// The tab list fields that Azalea's `PlayerInfo` doesn't keep, by player.
///
/// Values are as the player info actions set them, with vanilla's
/// `PlayerInfo` defaults otherwise. There are entries only for players in
/// the tab list, and they go when the players leave it. Kept under
/// [`KeepTabSessions`], because a server sends them once per player session
/// and no refresh brings them back.
#[derive(Clone, Component, Debug, Default)]
pub struct ReplayTabExtras(pub std::collections::HashMap<uuid::Uuid, TabExtras>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabExtras {
    /// From the process-wide interner ([`intern_tab_session`]), so bots that
    /// see the same player share one copy.
    pub chat_session: Option<Arc<RemoteChatSessionData>>,
    pub listed: bool,
    pub list_order: i32,
    pub show_hat: bool,
}

use azalea_protocol::packets::game::s_chat_session_update::RemoteChatSessionData;

/// Marker: while it is on a client entity, the client keeps
/// [`ReplayTabExtras`] (chat sessions, listed, list order, hat), with or
/// without [`ReplayStorage`].
///
/// An attach proxy inserts it at connect when attach is enabled. It outlives
/// a disconnect.
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct KeepTabSessions;

/// The interner's default entry cap.
pub const TAB_SESSION_INTERNER_ENTRIES: usize = 16_384;
/// The interner's default byte cap (keys, signatures and entries).
pub const TAB_SESSION_INTERNER_BYTES: usize = 4 << 20;

/// Keeps one copy of each distinct chat session in the process.
///
/// Keyed by session id and a hash of the key bytes, with a full compare on
/// lookup. A hash collision only costs a compare and never hands one
/// player's session to another. The index holds `Weak`s, so a session is
/// freed when the last bot drops it.
struct SessionInterner {
    /// Each entry with the bytes it was counted for, so dropping a dead one
    /// gives its share back.
    map: std::collections::HashMap<
        (uuid::Uuid, u64),
        Vec<(std::sync::Weak<RemoteChatSessionData>, usize)>,
    >,
    /// Index entries, dead ones not yet swept included.
    entries: usize,
    /// Bytes of the index entries (as `entries`).
    bytes: usize,
    cap_entries: usize,
    cap_bytes: usize,
    /// Live entries found by the last full sweep.
    live_at_sweep: usize,
    /// Inserts that missed the index since the last full sweep.
    misses_since_sweep: usize,
}

/// The fewest misses between two full sweeps of a full interner.
const SESSION_SWEEP_MIN_MISSES: usize = 1024;

static SESSION_INTERNER: std::sync::LazyLock<parking_lot::Mutex<SessionInterner>> =
    std::sync::LazyLock::new(|| {
        parking_lot::Mutex::new(SessionInterner {
            map: Default::default(),
            entries: 0,
            bytes: 0,
            cap_entries: TAB_SESSION_INTERNER_ENTRIES,
            cap_bytes: TAB_SESSION_INTERNER_BYTES,
            live_at_sweep: 0,
            misses_since_sweep: 0,
        })
    });

static SESSION_INTERNER_FULL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SESSION_INTERNER_SWEEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Full sweeps of the interner's index so far. Tests use it to check that
/// inserts don't each pay for a full sweep.
#[doc(hidden)]
pub fn tab_session_interner_sweeps() -> u64 {
    SESSION_INTERNER_SWEEPS.load(std::sync::atomic::Ordering::Relaxed)
}

fn session_bytes(s: &RemoteChatSessionData) -> usize {
    size_of::<RemoteChatSessionData>()
        + s.profile_public_key.key.len()
        + s.profile_public_key.key_signature.len()
}

fn session_key(s: &RemoteChatSessionData) -> (uuid::Uuid, u64) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let k = &s.profile_public_key;
    (k.expires_at, &k.key, &k.key_signature).hash(&mut h);
    (s.session_id, h.finish())
}

impl SessionInterner {
    /// Drop dead entries and recount.
    fn sweep(&mut self) {
        SESSION_INTERNER_SWEEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut entries = 0;
        let mut bytes = 0;
        self.map.retain(|_, list| {
            list.retain(|(w, _)| match w.upgrade() {
                Some(s) => {
                    entries += 1;
                    bytes += session_bytes(&s);
                    true
                }
                None => false,
            });
            !list.is_empty()
        });
        self.entries = entries;
        self.bytes = bytes;
        self.live_at_sweep = entries;
        self.misses_since_sweep = 0;
    }

    fn full_for(&self, size: usize) -> bool {
        self.entries + 1 > self.cap_entries || self.bytes.saturating_add(size) > self.cap_bytes
    }
}

/// The process's shared copy of `s`, inserted if new.
///
/// Past the caps ([`TAB_SESSION_INTERNER_ENTRIES`],
/// [`TAB_SESSION_INTERNER_BYTES`]) the session is not interned. The caller
/// gets its own copy, and the miss is counted in
/// [`tab_session_interner_full_total`].
pub fn intern_tab_session(s: &RemoteChatSessionData) -> Arc<RemoteChatSessionData> {
    let key = session_key(s);
    let mut interner = SESSION_INTERNER.lock();
    if let Some(list) = interner.map.get_mut(&key) {
        // drop the dead entries in this bucket, and their share of the counts
        let mut freed = (0, 0);
        list.retain(|(w, size)| {
            let live = w.strong_count() > 0;
            if !live {
                freed.0 += 1;
                freed.1 += size;
            }
            live
        });
        let found = list
            .iter()
            .filter_map(|(w, _)| w.upgrade())
            .find(|x| **x == *s);
        interner.entries -= freed.0.min(interner.entries);
        interner.bytes -= freed.1.min(interner.bytes);
        if let Some(found) = found {
            return found;
        }
    }
    let size = session_bytes(s);
    interner.misses_since_sweep += 1;
    // A full index is swept only after as many misses as it had live entries
    // (at least SESSION_SWEEP_MIN_MISSES). This keeps inserts amortized O(1)
    // under the mutex. Dead entries, each a small `ArcInner` kept alive by
    // its `Weak`, stay bounded by the caps.
    if interner.full_for(size)
        && interner.misses_since_sweep >= interner.live_at_sweep.max(SESSION_SWEEP_MIN_MISSES)
    {
        interner.sweep();
    }
    let new = Arc::new(s.clone());
    if interner.full_for(size) {
        SESSION_INTERNER_FULL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return new;
    }
    interner.entries += 1;
    interner.bytes += size;
    interner
        .map
        .entry(key)
        .or_default()
        .push((Arc::downgrade(&new), size));
    new
}

/// Sessions not interned because the interner was full. This is a
/// process-wide counter for alerts.
pub fn tab_session_interner_full_total() -> u64 {
    SESSION_INTERNER_FULL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Live sessions in the interner (sweeps the dead ones first).
pub fn tab_session_interner_live() -> usize {
    let mut interner = SESSION_INTERNER.lock();
    interner.sweep();
    interner.entries
}

/// Bytes the interner's live sessions hold (sweeps the dead ones first).
pub fn tab_session_interner_bytes() -> usize {
    let mut interner = SESSION_INTERNER.lock();
    interner.sweep();
    interner.bytes
}

/// Set the interner's caps. The defaults are [`TAB_SESSION_INTERNER_ENTRIES`]
/// and [`TAB_SESSION_INTERNER_BYTES`].
pub fn set_tab_session_interner_cap(entries: usize, bytes: usize) {
    let mut interner = SESSION_INTERNER.lock();
    interner.cap_entries = entries;
    interner.cap_bytes = bytes;
}

fn stores_replay(ecs: &World, player: Entity) -> bool {
    ecs.get::<ReplayStorage>(player).is_some()
}

/// Whether `player` keeps the replay state of `entity`. With
/// [`ReplayStorage`] it keeps every entity's state, and with
/// [`KeepOwnState`] it keeps its own.
pub(crate) fn keeps_state_of(ecs: &World, player: Entity, entity: Entity) -> bool {
    stores_replay(ecs, player) || (entity == player && ecs.get::<KeepOwnState>(player).is_some())
}

/// Change the replay state of the entity with `id` in `player`'s index.
///
/// `f` runs only if the client knows the entity and keeps its state (see
/// [`keeps_state_of`]), so a packet nobody keeps is not copied.
pub(crate) fn store_for_entity(
    ecs: &mut World,
    player: Entity,
    id: azalea_core::entity_id::MinecraftEntityId,
    f: impl FnOnce(&mut ReplayEntityState),
) {
    if ecs.get::<ReplayStorage>(player).is_none() && ecs.get::<KeepOwnState>(player).is_none() {
        return;
    }
    let entity = ecs
        .get::<azalea_entity::indexing::EntityIdIndex>(player)
        .and_then(|index| index.get_by_minecraft_entity(id));
    let Some(entity) = entity.filter(|e| keeps_state_of(ecs, player, *e)) else {
        return;
    };
    let Some(world) = ecs
        .get::<crate::local_player::WorldHolder>(player)
        .map(|h| h.shared.clone())
    else {
        return;
    };
    let is_local = ecs.get::<azalea_entity::LocalEntity>(entity).is_some();
    let epoch = epoch_for(is_local, world.read().replay.storage_epoch);
    let Ok(mut e) = ecs.get_entity_mut(entity) else {
        return;
    };
    if let Some(mut s) = e.get_mut::<ReplayEntityState>() {
        s.prepare(epoch);
        f(&mut s);
    } else {
        let mut s = ReplayEntityState::default();
        s.prepare(epoch);
        f(&mut s);
        e.insert(s);
    }
}

/// Store the tab list fields that `PlayerInfo` doesn't keep, for the entries
/// now in `player`'s tab list. Does nothing without [`KeepTabSessions`].
pub(crate) fn store_tab_extras(
    ecs: &mut World,
    player: Entity,
    p: &azalea_protocol::packets::game::ClientboundPlayerInfoUpdate,
) {
    if ecs.get::<KeepTabSessions>(player).is_none() {
        return;
    }
    // Most updates are of the latency alone, for every player at once. They
    // (and the game mode and the display name, which `PlayerInfo` keeps) set
    // none of the fields here: an entry that was never made reads as the
    // defaults it would be made with.
    let a = &p.actions;
    if !(a.add_player
        || a.initialize_chat
        || a.update_listed
        || a.update_list_order
        || a.update_hat)
    {
        return;
    }
    let Ok(mut e) = ecs.get_entity_mut(player) else {
        return;
    };
    let in_tab: Vec<bool> = {
        let tab = e.get::<crate::local_player::TabList>();
        p.entries
            .iter()
            .map(|x| tab.is_some_and(|t| t.contains_key(&x.profile.uuid)))
            .collect()
    };
    if e.get::<ReplayTabExtras>().is_none() {
        e.insert(ReplayTabExtras::default());
    }
    let Some(mut extras) = e.get_mut::<ReplayTabExtras>() else {
        return;
    };
    for (entry, known) in p.entries.iter().zip(in_tab) {
        if !known {
            continue;
        }
        let x = extras.0.entry(entry.profile.uuid).or_default();
        if p.actions.add_player {
            // a new PlayerInfo: vanilla's defaults
            *x = Default::default();
        }
        if p.actions.initialize_chat {
            x.chat_session = entry.chat_session.as_ref().map(intern_tab_session);
        }
        if p.actions.update_listed {
            x.listed = entry.listed;
        }
        if p.actions.update_list_order {
            x.list_order = entry.list_order;
        }
        if p.actions.update_hat {
            x.show_hat = entry.update_hat;
        }
    }
}

/// Apply a `chunks_biomes` packet to `player`'s chunks if it stores replay
/// data. Upstream drops this packet.
///
/// A buffer that can't be read leaves its chunk's biomes as they were and is
/// counted as a decode error.
pub(crate) fn store_biomes(
    ecs: &mut World,
    player: Entity,
    p: &azalea_protocol::packets::game::ClientboundChunksBiomes,
) {
    if !stores_replay(ecs, player) {
        return;
    }
    let Some(holder) = ecs.get::<crate::local_player::WorldHolder>(player) else {
        return;
    };
    let biome_registry_size = holder
        .shared
        .read()
        .registries
        .extra
        .get(&*crate::plugins::chunks::BIOME_REGISTRY_ID)
        .map(|r| r.map.len());
    let partial = holder.partial.read();
    for data in &p.chunk_biome_data {
        let Some(chunk) = partial.chunks.limited_get(&data.pos) else {
            continue;
        };
        let mut buf = std::io::Cursor::new(data.buffer.as_slice());
        if let Err(e) = chunk.write().replace_biomes(&mut buf, biome_registry_size) {
            tracing::warn!("chunks_biomes for {:?} couldn't be read: {e}", data.pos);
            azalea_core::decode_errors::record_decode_error(
                azalea_core::decode_errors::DecodeErrorKind::PacketHandler,
            );
        }
    }
}

/// Queue a `block_entity_data` packet with the block updates of its read
/// batch, if `player`'s world has storage clients.
///
/// The world decides, not the client that received the packet.
/// [`apply_block_entity_data`] later stores it in its chunk, in order with
/// the block updates (`handle_block_update_event`, in `Update`).
pub(crate) fn queue_block_entity_data(
    ecs: &mut World,
    player: Entity,
    p: &azalea_protocol::packets::game::ClientboundBlockEntityData,
) {
    // no client in the process keeps anything, so skip the lock and lookup
    if !any_replay_counts() {
        return;
    }
    // the world it arrived in. A Respawn into another world later in the
    // frame drops it with that world's block updates.
    let Some(world) = ecs
        .get::<crate::local_player::WorldHolder>(player)
        .map(|h| h.shared.clone())
    else {
        return;
    };
    // sign kinds are also kept when the world keeps signs
    let counts = world.read().replay;
    let sign = azalea_world::chunk::block_entities::is_sign_kind(p.block_entity_type);
    if counts.storage_clients == 0 && !(sign && counts.sign_keepers > 0) {
        return;
    }
    let mut nbt = Vec::new();
    if azalea_buf::AzBuf::azalea_write(&p.tag, &mut nbt).is_err() {
        return;
    }
    let Some(mut queued) = ecs.get_mut::<crate::block_update::QueuedServerBlockUpdates>(player)
    else {
        return;
    };
    queued.push_block_entity(&world, p.pos, p.block_entity_type, nbt.into());
}

/// Store a queued `block_entity_data` in its chunk. Like vanilla, it is
/// ignored if the chunk isn't loaded.
///
/// `counts` are the world's counts, read by the caller from the guard it
/// already holds. Taking the world's read lock again here could deadlock
/// behind a queued writer, because parking_lot locks are task-fair.
pub(crate) fn apply_block_entity_data(
    holder: &crate::local_player::WorldHolder,
    counts: azalea_world::ReplayCounts,
    be: crate::block_update::QueuedBlockEntity,
) {
    let sign = azalea_world::chunk::block_entities::is_sign_kind(be.kind);
    if counts.storage_clients == 0 && !(sign && counts.sign_keepers > 0) {
        // storage was turned off after this was queued
        return;
    }
    let partial = holder.partial.read();
    let Some(chunk) = partial
        .chunks
        .limited_get(&azalea_core::position::ChunkPos::from(be.pos))
    else {
        return;
    };
    let mut chunk = chunk.write();
    if counts.storage_clients > 0 {
        // a set from an older epoch loses its lazy entries first
        chunk.block_entities.reset_to(counts.storage_epoch);
    }
    let over = be.nbt.len() > azalea_world::chunk::block_entities::BLOCK_ENTITY_NBT_CAP;
    // a sign kind over the process's sign store is counted there
    if !chunk.block_entities.set(
        azalea_core::position::ChunkBlockPos::from(be.pos),
        be.kind,
        be.nbt,
    ) && over
    {
        count_replay_capped();
    }
}

/// Marker: while it is on a client entity, the client's world keeps
/// sign-type block entities (sign, hanging sign, banner, skull) in its
/// chunks.
///
/// An attach proxy inserts it at connect when attach is enabled. It outlives
/// a disconnect. It is counted per world ([`CountedIn`]), because the world
/// decides what a chunk parse stores, not the client that parses.
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct KeepSignBlockEntities;

/// Marker: while it is on a client entity, the client's world keeps the
/// light of its chunks as the server sent it, for an attach proxy to replay.
///
/// Without it in a world, chunk packets leave
/// [`Chunk::light`](azalea_world::Chunk::light) empty and light updates are
/// dropped unread, since nothing else in a bot uses light. An attach proxy
/// inserts it at connect when attach is enabled. A chunk that arrived before
/// its world had a keeper has no light until the server sends it again. Like
/// [`KeepSignBlockEntities`], it outlives a disconnect and is counted per
/// world ([`CountedIn`]).
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct KeepLight;

/// What one client keeps in its world: one flag for each count in
/// [`ReplayCounts`](azalea_world::ReplayCounts).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Kept {
    sign: bool,
    storage: bool,
    light: bool,
}

impl Kept {
    /// No flag set.
    const NONE: Self = Self {
        sign: false,
        storage: false,
        light: false,
    };

    /// The number of flags set.
    fn count(self) -> usize {
        usize::from(self.sign) + usize::from(self.storage) + usize::from(self.light)
    }

    /// The flags set here and not in `other`.
    fn without(self, other: Self) -> Self {
        Self {
            sign: self.sign && !other.sign,
            storage: self.storage && !other.storage,
            light: self.light && !other.light,
        }
    }
}

/// What a client is counted for in a world's
/// [`ReplayCounts`](azalea_world::ReplayCounts), and in which world.
///
/// Two functions keep it up to date by comparing it with the client's
/// [`WorldHolder`] and markers:
/// - [`reconcile_one`], inline after every [`WorldHolder`] write and when an
///   attach starts
/// - [`reconcile_counts`], the catch-all, every `Update` and after the
///   disconnect cleanup
///
/// Its discard hook subtracts what it holds when the client entity goes or
/// the component is replaced from outside, so a count never outlives its
/// client. It stays on the entity across a disconnect.
///
/// [`WorldHolder`]: crate::local_player::WorldHolder
#[derive(Component, Debug, Default)]
// on_discard (bevy 0.20's on_replace) runs on removal, on despawn and on an
// insert over an existing value, before the old value goes. So an outside
// insert can't lose the counts it held. reconcile_one changes an existing
// CountedIn in place, which runs no hook, and inserts only when there is
// none.
#[component(on_discard = counted_in_removed)]
pub struct CountedIn {
    world: std::sync::Weak<parking_lot::RwLock<azalea_world::World>>,
    kept: Kept,
}

impl CountedIn {
    /// The world the client is counted in, if any and still alive.
    pub fn world(&self) -> Option<Arc<parking_lot::RwLock<azalea_world::World>>> {
        self.world.upgrade()
    }
    /// Counted as a sign keeper.
    pub fn sign(&self) -> bool {
        self.kept.sign
    }
    /// Counted as a storage client.
    pub fn storage(&self) -> bool {
        self.kept.storage
    }
    /// Counted as a light keeper.
    pub fn light(&self) -> bool {
        self.kept.light
    }
}

fn counted_in_removed(
    mut world: bevy_ecs::world::DeferredWorld,
    ctx: bevy_ecs::lifecycle::HookContext,
) {
    let Some(c) = world.get::<CountedIn>(ctx.entity) else {
        return;
    };
    let (kept, old_world) = (c.kept, c.world.upgrade());
    if let Some(mut share) = world.get_resource_mut::<ReplayCountsShare>() {
        share.note(kept.count(), 0);
    }
    if let Some(w) = old_world {
        let ended = change_counts(&w, kept, false);
        if ended && let Some(mut clears) = world.get_resource_mut::<ReplayClears>() {
            clears.start(&w);
        }
    }
}

static REPLAY_COUNT_UNDERFLOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Subtractions from a world's replay counts that would have gone below 0
/// and saturated at 0 instead.
///
/// This is a process-wide counter for alerts. A nonzero value means the
/// counting has a bug.
pub fn replay_count_underflow_total() -> u64 {
    REPLAY_COUNT_UNDERFLOW.load(std::sync::atomic::Ordering::Relaxed)
}

/// Subtract one from a replay count.
///
/// Going below 0 is a bug. Debug builds assert. Release builds keep the
/// count at 0 and count the underflow in [`replay_count_underflow_total`].
pub fn sub_count(c: &mut u32) {
    let under = sub_count_saturating(c);
    debug_assert!(!under, "attach replay count would go below 0");
}

/// [`sub_count`] without the debug assert, which is its release behaviour.
/// Returns `true` if the count would have gone below 0.
#[doc(hidden)]
pub fn sub_count_saturating(c: &mut u32) -> bool {
    if *c == 0 {
        REPLAY_COUNT_UNDERFLOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    } else {
        *c -= 1;
        false
    }
}

/// The number of flags set over every [`CountedIn`] in the process. A client
/// counted as a sign keeper, a storage client and a light keeper counts 3.
///
/// [`reconcile_one`] and the remove hook keep it through each app's
/// [`ReplayCountsShare`], whatever happened to the worlds. When it is 0, the
/// hot paths of clients without markers skip the world lock.
static REPLAY_COUNTS_IN_PROCESS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Whether any client in the process is counted as a sign keeper, a storage
/// client or a light keeper.
pub fn any_replay_counts() -> bool {
    REPLAY_COUNTS_IN_PROCESS.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// The process-wide flag count behind [`any_replay_counts`], for tests.
#[doc(hidden)]
pub fn replay_counts_in_process() -> usize {
    REPLAY_COUNTS_IN_PROCESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// One app's share of the process-wide flag count.
///
/// bevy runs no remove hooks when a `World` drops, so this resource's `Drop`
/// gives the share back. An app rebuilt while a client was counted leaves
/// nothing behind. The share and the process count always move together.
#[derive(Debug, Default, Resource)]
pub struct ReplayCountsShare(usize);

impl ReplayCountsShare {
    fn note(&mut self, before: usize, after: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        if after > before {
            self.0 += after - before;
            REPLAY_COUNTS_IN_PROCESS.fetch_add(after - before, Relaxed);
        } else if before > after {
            let n = (before - after).min(self.0);
            self.0 -= n;
            REPLAY_COUNTS_IN_PROCESS.fetch_sub(n, Relaxed);
        }
    }
}

impl Drop for ReplayCountsShare {
    fn drop(&mut self) {
        if self.0 > 0 {
            REPLAY_COUNTS_IN_PROCESS.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Add (if `add`) or subtract what one client keeps in the counts of `w`.
/// Returns `true` if the storage count went from above 0 to 0.
fn change_counts(w: &parking_lot::RwLock<azalea_world::World>, kept: Kept, add: bool) -> bool {
    let Kept {
        sign,
        storage,
        light,
    } = kept;
    let mut w = w.write();
    let c = &mut w.replay;
    if add {
        if sign && c.sign_keepers == 0 {
            // signs known before may have missed updates nobody kept
            c.sign_epoch += 1;
        }
        c.sign_keepers += u32::from(sign);
        if storage && c.storage_clients == 0 {
            // entries a pending clear hasn't reached yet are never used under
            // the new epoch
            c.storage_epoch += 1;
        }
        c.storage_clients += u32::from(storage);
        if light && c.light_keepers == 0 {
            // light stored before may have missed updates nobody read
            c.light_epoch += 1;
        }
        c.light_keepers += u32::from(light);
        false
    } else {
        if sign {
            sub_count(&mut c.sign_keepers);
        }
        if light {
            sub_count(&mut c.light_keepers);
        }
        let before = c.storage_clients;
        if storage {
            sub_count(&mut c.storage_clients);
        }
        before > 0 && c.storage_clients == 0
    }
}

/// What the markers on a client entity ask its world to keep. A client
/// without a world keeps nothing.
fn kept_by_markers(in_world: bool, storage: bool, sign: bool, light: bool) -> Kept {
    Kept {
        sign: in_world && sign,
        storage: in_world && storage,
        light: in_world && light,
    }
}

/// Bring the [`CountedIn`] of `entity` in line with its [`WorldHolder`] and
/// markers.
///
/// The old counts come off the old world, if it is still alive, and the new
/// ones go on the new world. A disconnected client (no `WorldHolder`) is
/// counted nowhere.
///
/// This is called inline right after every `WorldHolder` write (join,
/// `Login`, `Respawn`, `reset()` on `StartConfiguration`), so the counts are
/// right before the next packet of the same read batch is decoded. An attach
/// proxy also calls it right after it inserts or removes `ReplayStorage`.
///
/// [`WorldHolder`]: crate::local_player::WorldHolder
pub fn reconcile_one(ecs: &mut World, entity: Entity) {
    let Ok(e) = ecs.get_entity(entity) else {
        return;
    };
    let holder = e.get::<crate::local_player::WorldHolder>();
    let kept = kept_by_markers(
        holder.is_some(),
        e.contains::<ReplayStorage>(),
        e.contains::<KeepSignBlockEntities>(),
        e.contains::<KeepLight>(),
    );
    if !needs_reconcile(holder, kept, e.get::<CountedIn>()) {
        return;
    }
    let target = holder.map(|h| h.shared.clone());
    let (old_world, old) = match e.get::<CountedIn>() {
        Some(c) => (c.world.clone(), c.kept),
        None => (std::sync::Weak::new(), Kept::NONE),
    };
    let same_world = target
        .as_ref()
        .is_some_and(|w| std::ptr::eq(old_world.as_ptr(), Arc::as_ptr(w)));
    // In the same world, only the flags that changed move. A marker added
    // while storage is on must not take storage through 0, because a clear
    // and a new epoch would make the live attach's sets stale.
    let (sub, add) = if same_world {
        (old.without(kept), kept.without(old))
    } else {
        (old, kept)
    };
    // Update the process count first. If the world counts below panic (a
    // debug assert), the process count still matches this app's share, and
    // the share's Drop gives it back.
    ecs.get_resource_or_insert_with(ReplayCountsShare::default)
        .note(old.count(), kept.count());
    if sub != Kept::NONE
        && let Some(w) = old_world.upgrade()
        && change_counts(&w, sub, false)
        && let Some(mut clears) = ecs.get_resource_mut::<ReplayClears>()
    {
        clears.start(&w);
    }
    if let Some(w) = &target
        && add != Kept::NONE
    {
        change_counts(w, add, true);
    }
    let counted = CountedIn {
        world: target.as_ref().map(Arc::downgrade).unwrap_or_default(),
        kept,
    };
    let Ok(mut e) = ecs.get_entity_mut(entity) else {
        return;
    };
    match e.get_mut::<CountedIn>() {
        Some(mut c) => *c = counted,
        None => {
            e.insert(counted);
        }
    }
}

/// Whether a client's [`CountedIn`] differs from its [`WorldHolder`] and
/// from `kept`, which is what its markers say ([`kept_by_markers`]). It
/// doesn't allocate or lock.
///
/// [`WorldHolder`]: crate::local_player::WorldHolder
fn needs_reconcile(
    holder: Option<&crate::local_player::WorldHolder>,
    kept: Kept,
    counted: Option<&CountedIn>,
) -> bool {
    let old = counted.map_or(Kept::NONE, |c| c.kept);
    if kept == Kept::NONE && old == Kept::NONE {
        return false;
    }
    let same_world = match (holder, counted) {
        (Some(h), Some(c)) => std::ptr::eq(c.world.as_ptr(), Arc::as_ptr(&h.shared)),
        (None, _) => true,
        (Some(_), None) => false,
    };
    !same_world || kept != old
}

/// The clients [`reconcile_counts`] looks at.
pub type ReconcileQuery = QueryState<
    (
        Entity,
        Option<&'static crate::local_player::WorldHolder>,
        Has<ReplayStorage>,
        Has<KeepSignBlockEntities>,
        Has<KeepLight>,
        Option<&'static CountedIn>,
    ),
    Or<(
        With<CountedIn>,
        With<ReplayStorage>,
        With<KeepSignBlockEntities>,
        With<KeepLight>,
    )>,
>;

/// The catch-all for replay counts: [`reconcile_one`] for every client that
/// has a marker or is counted somewhere and whose counts are out of date.
///
/// Runs every `Update` before the chunk handler, and in `PostUpdate` after
/// the disconnect cleanup. Its query state is kept between runs, and it
/// allocates nothing while every count is up to date.
#[allow(clippy::type_complexity)]
pub fn reconcile_counts(
    query: Query<
        (
            Entity,
            Option<&crate::local_player::WorldHolder>,
            Has<ReplayStorage>,
            Has<KeepSignBlockEntities>,
            Has<KeepLight>,
            Option<&CountedIn>,
        ),
        Or<(
            With<CountedIn>,
            With<ReplayStorage>,
            With<KeepSignBlockEntities>,
            With<KeepLight>,
        )>,
    >,
    mut commands: Commands,
) {
    for (e, holder, storage, sign, light, counted) in &query {
        let kept = kept_by_markers(holder.is_some(), storage, sign, light);
        if needs_reconcile(holder, kept, counted) {
            commands.queue(move |ecs: &mut World| reconcile_one(ecs, e));
        }
    }
}

/// Worlds whose storage count reached 0, waiting to have their replay data
/// cleared.
///
/// [`run_replay_clears`] clears them in slices of at most [`Self::budget`]
/// per `Update`. It removes every chunk's block entities and the
/// [`ReplayEntityState`] of every entity that is not a local player, if they
/// were stored under the epoch the world had when its count reached 0 or an
/// older one. What a new storage client stores under the next epoch is not
/// touched.
#[derive(Debug, Resource)]
pub struct ReplayClears {
    pending: Vec<ClearJob>,
    /// The time one `Update` may spend clearing. At least one entry is
    /// cleared per run, so a clear always ends.
    pub budget: std::time::Duration,
}

impl Default for ReplayClears {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            budget: REPLAY_CLEAR_BUDGET,
        }
    }
}

/// The default [`ReplayClears::budget`]: 2 ms per run.
pub const REPLAY_CLEAR_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);

#[derive(Debug)]
struct ClearJob {
    world: std::sync::Weak<parking_lot::RwLock<azalea_world::World>>,
    /// Entries stored under this epoch or an older one are removed.
    upto: u64,
    /// `upto` when the snapshot in `todo` was taken. A job that reaches its
    /// end with a higher `upto` takes one more snapshot, for what was stored
    /// in between.
    snap_upto: u64,
    /// The chunk positions and entities still to do, taken at the first
    /// slice.
    todo: Option<(Vec<azalea_core::position::ChunkPos>, Vec<Entity>)>,
}

impl ReplayClears {
    /// Queue a clear of `w` up to its current epoch.
    ///
    /// A job already pending for the same world keeps its snapshot and takes
    /// the higher epoch. It snapshots again only when it reaches its end with
    /// an epoch higher than its snapshot's. So storage turning off and on
    /// faster than one clear can't keep the clear from progressing.
    fn start(&mut self, w: &Arc<parking_lot::RwLock<azalea_world::World>>) {
        let upto = w.read().replay.storage_epoch;
        if let Some(job) = self
            .pending
            .iter_mut()
            .find(|j| std::ptr::eq(j.world.as_ptr(), Arc::as_ptr(w)))
        {
            job.upto = job.upto.max(upto);
            return;
        }
        self.pending.push(ClearJob {
            world: Arc::downgrade(w),
            upto,
            snap_upto: upto,
            todo: None,
        });
    }

    /// The number of worlds waiting for their clear to start or finish.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
}

/// Run one slice of the pending [`ReplayClears`], at most `budget` long and
/// at least one entry. Returns `true` when no clear is left.
pub fn run_replay_clears(ecs: &mut World, budget: std::time::Duration) -> bool {
    let Some(mut clears) = ecs.remove_resource::<ReplayClears>() else {
        return true;
    };
    let start = std::time::Instant::now();
    'jobs: while let Some(job) = clears.pending.first_mut() {
        let Some(world) = job.world.upgrade() else {
            // the world is gone, and its chunks and entities with it
            // network-safe: index 0 of a list first_mut just found non-empty
            clears.pending.remove(0);
            continue;
        };
        if job.todo.is_none() {
            job.snap_upto = job.upto;
        }
        let (chunks, entities) = job.todo.get_or_insert_with(|| {
            let w = world.read();
            let chunks = w.chunks.chunks().into_iter().copied().collect();
            let entities = w.entity_by_id.values().copied().collect();
            (chunks, entities)
        });
        while let Some(pos) = chunks.pop() {
            let chunk = world.read().chunks.get(&pos);
            if let Some(chunk) = chunk {
                chunk.write().block_entities.clear_up_to(job.upto);
            }
            if start.elapsed() >= budget {
                break 'jobs;
            }
        }
        while let Some(entity) = entities.pop() {
            if let Ok(mut e) = ecs.get_entity_mut(entity)
                && !e.contains::<azalea_entity::LocalEntity>()
                && e.get::<ReplayEntityState>()
                    .and_then(|s| s.epoch)
                    .is_some_and(|epoch| epoch <= job.upto)
            {
                e.remove::<ReplayEntityState>();
            }
            if start.elapsed() >= budget {
                break 'jobs;
            }
        }
        if job.upto > job.snap_upto {
            // `upto` was raised while this pass ran, so do one more pass for
            // what was stored in between
            job.todo = None;
            continue;
        }
        // network-safe: index 0 of a list first_mut just found non-empty
        clears.pending.remove(0);
    }
    let done = clears.pending.is_empty();
    ecs.insert_resource(clears);
    done
}

/// [`run_replay_clears`] with [`ReplayClears::budget`]. Leaves the resource
/// untouched when no clear is pending.
pub fn replay_clear_system(ecs: &mut World) {
    let Some(budget) = ecs
        .get_resource::<ReplayClears>()
        .filter(|c| !c.pending.is_empty())
        .map(|c| c.budget)
    else {
        return;
    };
    run_replay_clears(ecs, budget);
}

/// Systems of the attach hooks.
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub enum AttachHooksSystems {
    /// [`reconcile_counts`].
    Reconcile,
    /// [`run_replay_clears`], after [`Self::Reconcile`] in `Update`.
    Clear,
}

/// Adds the attach hook systems: the replay count catch-all and the clear
/// that runs when storage turns off.
pub struct AttachHooksPlugin;

impl bevy_app::Plugin for AttachHooksPlugin {
    fn build(&self, app: &mut bevy_app::App) {
        app.init_resource::<ReplayClears>()
            .init_resource::<ReplayCountsShare>()
            .add_systems(
                bevy_app::Update,
                reconcile_counts
                    .in_set(AttachHooksSystems::Reconcile)
                    .before(crate::chunks::handle_receive_chunk_event)
                    // exclusive, and its order against the rest doesn't
                    // matter because the inline reconcile keeps the counts
                    // right
                    .ambiguous_with_all(),
            )
            .add_systems(
                bevy_app::Update,
                replay_clear_system
                    .run_if(|c: Res<ReplayClears>| !c.pending.is_empty())
                    .in_set(AttachHooksSystems::Clear)
                    .after(AttachHooksSystems::Reconcile)
                    .ambiguous_with_all(),
            )
            .add_systems(
                bevy_app::PostUpdate,
                reconcile_counts
                    .in_set(AttachHooksSystems::Reconcile)
                    .after(crate::disconnect::remove_components_from_disconnected_players)
                    .ambiguous_with_all(),
            );
    }
}

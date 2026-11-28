use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos};
use azalea_registry::builtin::BlockEntityKind;
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use parking_lot::RwLock;

use crate::{
    chunks::handle_receive_chunk_event, interact::BlockStatePredictionHandler,
    local_player::WorldHolder,
};

#[cfg(test)]
thread_local! {
    /// Queued block updates looked at by `drop_queued_for_chunk`, for tests.
    static SCANNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Queued block entity data applied, for tests.
    static APPLIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A queue whose capacity grew past this, for example in one frame's burst,
/// gives it back after it is applied.
pub const QUEUE_KEPT_CAPACITY: usize = 4096;
/// The same for the per-chunk counts.
pub const QUEUE_KEPT_CHUNKS: usize = 1024;

pub struct BlockUpdatePlugin;
impl Plugin for BlockUpdatePlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            // has to be after ReceiveChunkEvent is handled so if we get
            // chunk+blockupdate in one Update then the block update actually
            // gets applied
            handle_block_update_event.after(handle_receive_chunk_event),
        );
    }
}

/// A component that holds the list of block updates that need to be handled.
///
/// This is updated by `read_packets` (in `PreUpdate`) and handled/cleared by
/// [`handle_block_update_event`] (`Update`).
///
/// This is a component instead of an ECS event for performance reasons.
#[derive(Clone, Component, Debug, Default)]
pub struct QueuedServerBlockUpdates {
    /// The block updates in arrival order. An entry that a chunk packet
    /// dropped stays in place, marked dead in `links`, until the queue is
    /// applied. Queue through [`Self::push`].
    pub list: Vec<(BlockPos, BlockState)>,
    /// `block_entity_data` packets, queued only while the client keeps
    /// replay data.
    ///
    /// They are applied in their place among `list`, because vanilla handles
    /// both one packet at a time. If they were applied at once, a sign placed
    /// and given its text in one batch would lose the text to its own queued
    /// block update. Queue through [`Self::push_block_entity`].
    pub block_entities: Vec<QueuedBlockEntity>,
    /// The world the queued updates and block entity data arrived in.
    ///
    /// Packets are handled in order but applied after the frame's packets.
    /// What was queued for a world the client has since left (through a
    /// `Respawn` or `Login` into another world) is dropped, since vanilla
    /// applies it to the old level. A respawn into the same world keeps it.
    pub world: Weak<RwLock<azalea_world::World>>,
    /// Each chunk's live entries, chained through `links` and `be_links`.
    ///
    /// A chunk packet visits only its own chunk's entries. Walking the whole
    /// queue per chunk packet is quadratic, even with a per-chunk count, when
    /// one update is queued before each chunk packet.
    per_chunk: HashMap<ChunkPos, Chain>,
    /// One per entry of `list`: the next entry of its chunk, and whether a
    /// chunk packet dropped it.
    links: Vec<Link>,
    /// The same for `block_entities`.
    be_links: Vec<Link>,
}

/// The end of a chain.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Link {
    next: u32,
    dead: bool,
}

/// The first and last live entry of a chunk in `list` and in
/// `block_entities`, or `NONE` if there is none.
#[derive(Clone, Copy, Debug)]
struct Chain {
    head: u32,
    tail: u32,
    be_head: u32,
    be_tail: u32,
}

impl Default for Chain {
    fn default() -> Self {
        Chain {
            head: NONE,
            tail: NONE,
            be_head: NONE,
            be_tail: NONE,
        }
    }
}

/// Appends entry `idx` to the chain `head`..`tail` in `links`.
fn link(links: &mut Vec<Link>, head: &mut u32, tail: &mut u32, idx: u32) {
    links.push(Link {
        next: NONE,
        dead: false,
    });
    if let Some(t) = links.get_mut(*tail as usize) {
        t.next = idx;
    } else {
        *head = idx;
    }
    *tail = idx;
}

impl QueuedServerBlockUpdates {
    /// Forget everything queued. Block updates and block entity data are
    /// always cleared together.
    pub fn clear(&mut self) {
        self.list.clear();
        self.block_entities.clear();
        self.per_chunk.clear();
        self.links.clear();
        self.be_links.clear();
    }

    /// The live (not dropped) block updates, in order.
    pub fn live(&self) -> impl Iterator<Item = &(BlockPos, BlockState)> {
        self.list
            .iter()
            .zip(&self.links)
            .filter(|(_, l)| !l.dead)
            .map(|(e, _)| e)
    }

    /// Give back a burst's memory after the queue is applied or dropped.
    ///
    /// Below the bound the capacity stays, so a steady frame does not
    /// allocate, and a frame a little over it does not shrink and regrow.
    pub fn shrink(&mut self) {
        fn shrink<T>(v: &mut Vec<T>) {
            if v.capacity() > 4 * QUEUE_KEPT_CAPACITY {
                v.shrink_to(QUEUE_KEPT_CAPACITY);
            }
        }
        shrink(&mut self.list);
        shrink(&mut self.links);
        shrink(&mut self.block_entities);
        shrink(&mut self.be_links);
        if self.per_chunk.capacity() > 4 * QUEUE_KEPT_CHUNKS {
            self.per_chunk.shrink_to(QUEUE_KEPT_CHUNKS);
        }
    }

    /// Called before something is queued while the client is in `world`. A
    /// queue from another world is cleared first.
    pub fn enter(&mut self, world: &Arc<RwLock<azalea_world::World>>) {
        if !std::ptr::eq(self.world.as_ptr(), Arc::as_ptr(world)) {
            self.clear();
            self.world = Arc::downgrade(world);
        }
    }

    /// Queue a block update that arrived while the client was in `world`.
    pub fn push(
        &mut self,
        world: &Arc<RwLock<azalea_world::World>>,
        pos: BlockPos,
        state: BlockState,
    ) {
        self.enter(world);
        let idx = self.list.len() as u32;
        self.list.push((pos, state));
        let c = self.per_chunk.entry(ChunkPos::from(pos)).or_default();
        link(&mut self.links, &mut c.head, &mut c.tail, idx);
    }

    /// Queue block entity data that arrived while the client was in
    /// `world`, after the block updates queued so far.
    pub fn push_block_entity(
        &mut self,
        world: &Arc<RwLock<azalea_world::World>>,
        pos: BlockPos,
        kind: BlockEntityKind,
        nbt: Box<[u8]>,
    ) {
        self.enter(world);
        let after = self.list.len();
        let idx = self.block_entities.len() as u32;
        self.block_entities.push(QueuedBlockEntity {
            after,
            pos,
            kind,
            nbt,
        });
        let c = self.per_chunk.entry(ChunkPos::from(pos)).or_default();
        link(&mut self.be_links, &mut c.be_head, &mut c.be_tail, idx);
    }
}

/// A `block_entity_data` packet waiting in [`QueuedServerBlockUpdates`].
#[derive(Clone, Debug)]
pub struct QueuedBlockEntity {
    /// How many entries of [`QueuedServerBlockUpdates::list`] came before
    /// it.
    pub after: usize,
    pub pos: BlockPos,
    pub kind: BlockEntityKind,
    /// The NBT as network bytes.
    pub nbt: Box<[u8]>,
}

/// Drop what was queued for a chunk before a chunk packet replaced it.
///
/// The block updates and block entity data queued for that chunk earlier in
/// the same read batch would otherwise land on the new chunk. Vanilla
/// applies them to the old chunk, which the packet then replaces. Dropped
/// entries stay in place, marked dead, so the others keep their order.
///
/// A dropped block update for a position with a pending prediction still
/// becomes that prediction's server state, as vanilla's
/// `setServerVerifiedBlockState` on the old chunk does, so the later ack
/// restores it. The chunk packet's handler calls this in arrival order, and
/// it visits only the chunk's own entries.
///
/// Everything queued in a world the client has since left (through a
/// `Respawn` or `Login` earlier in the batch) is dropped first. It belongs
/// to the old level, and none of it may reach the prediction handler, which
/// outlives the world change.
pub(crate) fn drop_queued_for_chunk(ecs: &mut World, player: Entity, pos: ChunkPos) {
    let Some(queued) = ecs.get::<QueuedServerBlockUpdates>(player) else {
        return;
    };
    let left = ecs
        .get::<WorldHolder>(player)
        .is_some_and(|holder| !std::ptr::eq(queued.world.as_ptr(), Arc::as_ptr(&holder.shared)));
    let Some(mut queued) = ecs.get_mut::<QueuedServerBlockUpdates>(player) else {
        return;
    };
    if left {
        queued.clear();
        return;
    }
    let Some(chain) = queued.per_chunk.remove(&pos) else {
        return;
    };
    // the chunk's block entity data: dead in place
    let queued = &mut *queued;
    let mut i = chain.be_head;
    while let Some(l) = queued.be_links.get_mut(i as usize) {
        l.dead = true;
        i = l.next;
    }
    // its block updates: dead in place, each passed to the prediction
    // handler. The list is moved out and back in (no allocation) to reach the
    // handler on the same entity.
    let list = std::mem::take(&mut queued.list);
    let mut links = std::mem::take(&mut queued.links);
    if let Some(mut prediction_handler) = ecs.get_mut::<BlockStatePredictionHandler>(player) {
        let mut i = chain.head;
        while let (Some(l), Some((p, state))) = (links.get_mut(i as usize), list.get(i as usize)) {
            #[cfg(test)]
            SCANNED.with(|s| s.set(s.get() + 1));
            prediction_handler.update_known_server_state(*p, *state);
            l.dead = true;
            i = l.next;
        }
    } else {
        let mut i = chain.head;
        while let Some(l) = links.get_mut(i as usize) {
            l.dead = true;
            i = l.next;
        }
    }
    if let Some(mut queued) = ecs.get_mut::<QueuedServerBlockUpdates>(player) {
        queued.list = list;
        queued.links = links;
    }
}

pub fn handle_block_update_event(
    mut query: Query<(
        &mut QueuedServerBlockUpdates,
        &WorldHolder,
        &mut BlockStatePredictionHandler,
    )>,
) {
    for (mut queued, world_holder, mut prediction_handler) in query.iter_mut() {
        let queued = &mut *queued;
        if !std::ptr::eq(queued.world.as_ptr(), Arc::as_ptr(&world_holder.shared)) {
            // a world the client has left: its updates and block entity data
            queued.clear();
            queued.shrink();
            continue;
        }
        let world = world_holder.shared.read();
        // the replay counts, read once from this guard
        let counts = world.replay;
        // the private links match the public lists, because entries are
        // queued only through `push` and `push_block_entity`
        debug_assert_eq!(queued.list.len(), queued.links.len());
        debug_assert_eq!(queued.block_entities.len(), queued.be_links.len());
        let mut block_entities = queued
            .block_entities
            .drain(..)
            .zip(queued.be_links.drain(..))
            .peekable();
        for (i, ((pos, block_state), l)) in queued
            .list
            .drain(..)
            .zip(queued.links.drain(..))
            .enumerate()
        {
            while let Some((be, bl)) = block_entities.next_if(|(be, _)| be.after <= i) {
                if !bl.dead {
                    #[cfg(test)]
                    APPLIED.with(|a| a.set(a.get() + 1));
                    crate::attach_hooks::apply_block_entity_data(world_holder, counts, be);
                }
            }
            if l.dead {
                continue;
            }
            if !prediction_handler.update_known_server_state(pos, block_state) {
                world.chunks.set_block_state(pos, block_state);
            }
        }
        for (be, bl) in block_entities {
            if !bl.dead {
                #[cfg(test)]
                APPLIED.with(|a| a.set(a.get() + 1));
                crate::attach_hooks::apply_block_entity_data(world_holder, counts, be);
            }
        }
        drop(world);
        queued.per_chunk.clear();
        queued.shrink();
    }
}

#[cfg(test)]
mod tests {
    use azalea_world::World as AzWorld;
    use bevy_ecs::system::RunSystemOnce;

    use super::*;

    fn player(ecs: &mut World) -> (Entity, Arc<RwLock<AzWorld>>) {
        let shared = Arc::new(RwLock::new(AzWorld::default()));
        let e = ecs.spawn_empty().id();
        ecs.entity_mut(e).insert((
            QueuedServerBlockUpdates::default(),
            WorldHolder::new(e, shared.clone()),
            BlockStatePredictionHandler::default(),
        ));
        (e, shared)
    }

    /// A chunk packet checks the frame's queue for its chunk without walking
    /// it. With a full walk, 200 chunk packets behind 10 000 queued updates
    /// of another chunk look at 2 million entries.
    #[test]
    fn a_chunk_packet_does_not_scan_the_whole_queue() {
        let mut ecs = World::new();
        let (e, shared) = player(&mut ecs);
        {
            let mut q = ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap();
            for i in 0..10_000 {
                q.push(
                    &shared,
                    BlockPos::new(i % 16, 64, (i / 16) % 16),
                    BlockState::AIR,
                );
            }
        }
        SCANNED.with(|s| s.set(0));
        for x in 1..=200 {
            drop_queued_for_chunk(&mut ecs, e, ChunkPos::new(x, 0));
        }
        assert_eq!(
            ecs.get::<QueuedServerBlockUpdates>(e).unwrap().list.len(),
            10_000
        );
        let scanned = SCANNED.with(|s| s.get());
        assert!(scanned < 10_000, "{scanned} queued updates looked at");
        // the chunk of the queued updates still drops them
        drop_queued_for_chunk(&mut ecs, e, ChunkPos::new(0, 0));
        assert_eq!(
            ecs.get::<QueuedServerBlockUpdates>(e)
                .unwrap()
                .live()
                .count(),
            0
        );
    }

    /// One update is queued just before each chunk packet for its chunk,
    /// behind 10 000 queued in another chunk. A per-chunk count would still
    /// walk the whole queue per packet (2 000 200 entries looked at). The
    /// chunk's chain visits only its own entry. What comes after a chunk
    /// packet for the same chunk stays.
    #[test]
    fn one_update_before_each_chunk_packet_visits_only_its_chunk() {
        let mut ecs = World::new();
        let (e, shared) = player(&mut ecs);
        {
            let mut q = ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap();
            for i in 0..10_000 {
                q.push(
                    &shared,
                    BlockPos::new(i % 16, 64, (i / 16) % 16),
                    BlockState::AIR,
                );
            }
        }
        SCANNED.with(|s| s.set(0));
        for x in 1..=200 {
            ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap().push(
                &shared,
                BlockPos::new(x * 16, 64, 0),
                BlockState::AIR,
            );
            drop_queued_for_chunk(&mut ecs, e, ChunkPos::new(x, 0));
        }
        let scanned = SCANNED.with(|s| s.get());
        assert_eq!(scanned, 200, "queued updates looked at");
        ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap().push(
            &shared,
            BlockPos::new(16, 65, 0),
            BlockState::AIR,
        );
        let q = ecs.get::<QueuedServerBlockUpdates>(e).unwrap();
        assert_eq!(
            q.live().count(),
            10_001,
            "the other chunk's and the update after the packet stay"
        );
        assert_eq!(
            q.live().last(),
            Some(&(BlockPos::new(16, 65, 0), BlockState::AIR))
        );
    }

    /// A frame's burst of block updates does not keep its memory once
    /// applied.
    #[test]
    fn a_burst_gives_its_capacity_back() {
        let mut ecs = World::new();
        let (e, shared) = player(&mut ecs);
        {
            let mut q = ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap();
            for i in 0..100_000 {
                q.push(&shared, BlockPos::new(i % 16, 64, 0), BlockState::AIR);
            }
        }
        ecs.run_system_once(handle_block_update_event).unwrap();
        let q = ecs.get::<QueuedServerBlockUpdates>(e).unwrap();
        assert!(q.list.is_empty());
        assert!(
            q.list.capacity() <= QUEUE_KEPT_CAPACITY,
            "capacity {}",
            q.list.capacity()
        );
    }

    /// Block entity data for chunk A, a block update for chunk B, then a
    /// chunk packet for A, all in one batch. The data is dropped even though
    /// a block update follows it. This checks the dead flag inside the loop
    /// over the updates, not only for the trailing entries.
    #[test]
    fn dropped_block_entity_data_before_a_later_update_is_not_applied() {
        let mut ecs = World::new();
        let (e, shared) = player(&mut ecs);
        let a = BlockPos::new(1, 64, 1);
        {
            let mut q = ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap();
            q.push_block_entity(&shared, a, BlockEntityKind::Sign, Box::new([]));
            q.push(&shared, BlockPos::new(17, 64, 1), BlockState::AIR);
        }
        drop_queued_for_chunk(&mut ecs, e, ChunkPos::from(a));
        APPLIED.with(|c| c.set(0));
        ecs.run_system_once(handle_block_update_event).unwrap();
        assert_eq!(APPLIED.with(|c| c.get()), 0, "the dropped data was applied");
        // control: not dropped, it is applied
        {
            let mut q = ecs.get_mut::<QueuedServerBlockUpdates>(e).unwrap();
            q.push_block_entity(&shared, a, BlockEntityKind::Sign, Box::new([]));
            q.push(&shared, BlockPos::new(17, 64, 1), BlockState::AIR);
        }
        ecs.run_system_once(handle_block_update_event).unwrap();
        assert_eq!(APPLIED.with(|c| c.get()), 1);
    }
}

//! Used for Minecraft's chunk batching introduced in 23w31a (1.20.2). It's used
//! for making the server spread out how often it sends us chunk packets
//! depending on our receiving speed.

use std::{
    io::Cursor,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};

use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    position::ChunkPos,
};
use azalea_protocol::packets::game::{
    c_level_chunk_with_light::ClientboundLevelChunkWithLight,
    c_light_update::ClientboundLightUpdatePacketData,
    s_chunk_batch_received::ServerboundChunkBatchReceived,
};
use azalea_registry::identifier::Identifier;
use azalea_world::{
    Chunk, World,
    chunk::{
        block_entities::{BLOCK_ENTITY_NBT_CAP, is_sign_kind},
        light::{LayerUpdate, LightDataError},
    },
};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use parking_lot::RwLock;
use tracing::{error, trace, warn};

use crate::{
    ClientInformation,
    attach_hooks::{AutoReplies, reply_allowed},
    bad_packet::UnknownChunks,
    inventory::InventorySystems,
    local_player::WorldHolder,
    packet::game::SendGamePacketEvent,
    respawn::perform_respawn,
};

pub(crate) static BIOME_REGISTRY_ID: LazyLock<Identifier> =
    LazyLock::new(|| Identifier::new("minecraft:worldgen/biome"));

pub struct ChunksPlugin;
impl Plugin for ChunksPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (
                handle_chunk_batch_start_event,
                handle_receive_chunk_event,
                handle_chunk_batch_finished_event,
            )
                .chain()
                .before(InventorySystems)
                .before(perform_respawn),
        )
        .add_systems(
            Update,
            resize_chunk_storage_for_view_distance.before(handle_receive_chunk_event),
        )
        .add_message::<ReceiveChunkEvent>()
        .add_message::<ChunkBatchStartEvent>()
        .add_message::<ChunkBatchFinishedEvent>();
    }
}

/// Make the ring of chunks that a client keeps as large as `view_distance`
/// needs (1.21.4 `ClientChunkCache.updateViewRadius`). The chunks outside of
/// the new ring are dropped.
pub fn resize_chunk_storage(world_holder: &WorldHolder, view_distance: u32) {
    let chunk_radius = azalea_world::chunk::calculate_chunk_storage_range(view_distance);
    // the shared world first, as everywhere that takes both locks
    let mut world = world_holder.shared.write();
    let mut partial_world = world_holder.partial.write();
    partial_world
        .chunks
        .update_view_radius(chunk_radius, &mut world.chunks);
}

/// The ring of chunks is made for the view distance in
/// [`ClientInformation`] when the client enters a world. When the view
/// distance changes later (`Client::set_client_information`), the server
/// sends chunks for the new one, and a ring that was made for a smaller
/// one would drop them.
pub fn resize_chunk_storage_for_view_distance(
    mut commands: Commands,
    query: Query<(Entity, &ClientInformation, &WorldHolder), Changed<ClientInformation>>,
) {
    for (entity, client_information, world_holder) in &query {
        let wanted = azalea_world::chunk::calculate_chunk_storage_range(
            client_information.view_distance.into(),
        );
        if world_holder.partial.read().chunks.chunk_radius() == wanted {
            continue;
        }
        resize_chunk_storage(world_holder, client_information.view_distance.into());
        // attach hook: the counts follow the chunks that the new ring dropped
        commands.queue(move |ecs: &mut bevy_ecs::world::World| {
            crate::attach_hooks::reconcile_one(ecs, entity)
        });
    }
}

#[derive(Message)]
pub struct ReceiveChunkEvent {
    pub entity: Entity,
    pub packet: ClientboundLevelChunkWithLight,
    /// The client's world when the packet arrived. A chunk whose world was
    /// replaced by a `Respawn` or play `Login` later in the same frame is
    /// dropped, since vanilla applies it to the old level, which then goes
    /// away.
    pub world: Weak<RwLock<World>>,
}

#[derive(Clone, Component, Debug)]
pub struct ChunkBatchInfo {
    pub start_time: Instant,
    pub aggregated_duration_per_chunk: Duration,
    pub old_samples_weight: u32,
}

#[derive(Message)]
pub struct ChunkBatchStartEvent {
    pub entity: Entity,
}
#[derive(Message)]
pub struct ChunkBatchFinishedEvent {
    pub entity: Entity,
    pub batch_size: u32,
}

pub fn handle_receive_chunk_event(
    mut commands: Commands,
    mut events: MessageReader<ReceiveChunkEvent>,
    mut query: Query<(&WorldHolder, Option<&mut UnknownChunks>)>,
) {
    for event in events.read() {
        let pos = ChunkPos::new(event.packet.x, event.packet.z);

        let Ok((local_player, mut unknown)) = query.get_mut(event.entity) else {
            warn!("Got a chunk but our player is missing components");
            // decode error hook: our own player's components are missing
            record_decode_error(DecodeErrorKind::HandlerState);
            continue;
        };
        // A chunk of a world the client left in this frame, because a
        // Respawn or Login came after it. Vanilla applies it to the old
        // level, which is then dropped. This is not a decode error.
        if !std::ptr::eq(event.world.as_ptr(), Arc::as_ptr(&local_player.shared)) {
            continue;
        }
        // sent again: known
        crate::bad_packet::chunk_known(unknown.as_mut().map(|u| u.reborrow()), &pos);

        // Check range and reuse under brief read locks so we never hold
        // World::write() across section/light/block-entity parsing.
        let (in_range, this_client_has_chunk, shared_chunk, chunk_meta) = {
            let world = local_player.shared.read();
            let partial_world = local_player.partial.read();
            if !partial_world.chunks.in_range(&pos) {
                warn!(
                    "Refused chunk {pos:?} out of the chunk ring (centre {:?}, radius {})",
                    partial_world.chunks.view_center(),
                    partial_world.chunks.chunk_radius()
                );
                // decode error hook: a chunk past the per-client cap
                record_decode_error(DecodeErrorKind::ChunkCap);
                continue;
            }
            let shared_chunk = world.chunks.get(&pos);
            let this_client_has_chunk = partial_world.chunks.limited_get(&pos).is_some();
            let biome_registry_size = world
                .registries
                .extra
                .get(&*BIOME_REGISTRY_ID)
                .map(|r| r.map.len());
            (
                true,
                this_client_has_chunk,
                shared_chunk,
                (
                    world.chunks.height(),
                    world.chunks.min_y(),
                    biome_registry_size,
                    world.replay,
                ),
            )
        };
        let _ = in_range;
        let (chunk_height, min_y, biome_registry_size, initial_counts) = chunk_meta;

        // OPTIMIZATION: if we already know about the chunk from the shared
        // world (and not ourselves), then we don't need to parse it
        // again. This is only used when we have a shared world, since
        // we check that the chunk isn't currently owned by this client.
        if !this_client_has_chunk && let Some(shared_chunk) = shared_chunk {
            trace!("Skipping parsing chunk {pos:?} because we already know about it");
            // A chunk that another client parsed while the world had no
            // storage client gets this packet's block entities, without a
            // section parse. Sign-type entries are filled the same way when
            // the world keeps signs, and so is the light when it keeps light.
            if initial_counts.any_keeper() {
                let mut chunk = shared_chunk.write();
                let entries = &event.packet.chunk_data.block_entities;
                if initial_counts.storage_clients > 0 {
                    if !chunk.block_entities.known_at(initial_counts.storage_epoch) {
                        store_block_entities(&mut chunk, entries, initial_counts);
                    }
                } else if initial_counts.sign_keepers > 0
                    && !chunk
                        .block_entities
                        .signs_known_at(initial_counts.sign_epoch)
                {
                    store_sign_block_entities(&mut chunk, entries, initial_counts.sign_epoch);
                }
                if initial_counts.light_keepers > 0
                    && !chunk.light.known_at(initial_counts.light_epoch)
                {
                    store_light(
                        &mut chunk,
                        &event.packet.light_data,
                        initial_counts.light_epoch,
                    );
                }
            }
            let mut world = local_player.shared.write();
            let mut partial_world = local_player.partial.write();
            partial_world
                .chunks
                .limited_set_and_prune(&pos, Some(shared_chunk), &mut world.chunks);
            continue;
        }

        let heightmaps = &event.packet.chunk_data.heightmaps;
        let parsed = Chunk::read_with_dimension(
            &mut Cursor::new(&event.packet.chunk_data.data),
            chunk_height,
            min_y,
            heightmaps,
            biome_registry_size,
        );

        let mut parsed_chunk = match parsed {
            Ok(c) => c,
            Err(e) => {
                error!("Couldn't set chunk data: {e}. World height: {chunk_height}");
                // decode error hook: chunks that fail to parse are unknown
                // (treated as unloaded, bad packet policy)
                record_decode_error(DecodeErrorKind::Chunk);
                record_decode_error(DecodeErrorKind::ChunkUnknown);
                let mut world = local_player.shared.write();
                let mut partial_world = local_player.partial.write();
                partial_world
                    .chunks
                    .limited_set_and_prune(&pos, None, &mut world.chunks);
                match unknown {
                    Some(mut u) => {
                        u.chunks.insert(pos);
                    }
                    None => {
                        commands.entity(event.entity).insert(UnknownChunks {
                            chunks: [pos].into(),
                            ..Default::default()
                        });
                    }
                }
                continue;
            }
        };

        // Populate light and block entities into the newly parsed chunk before
        // taking the shared world write lock.
        if initial_counts.any_keeper() {
            if initial_counts.light_keepers > 0 {
                store_light(
                    &mut parsed_chunk,
                    &event.packet.light_data,
                    initial_counts.light_epoch,
                );
            }
            let entries = &event.packet.chunk_data.block_entities;
            if initial_counts.storage_clients > 0 {
                store_block_entities(&mut parsed_chunk, entries, initial_counts);
            } else if initial_counts.sign_keepers > 0 {
                store_sign_block_entities(&mut parsed_chunk, entries, initial_counts.sign_epoch);
            }
        }

        let mut world = local_player.shared.write();
        let mut partial_world = local_player.partial.write();
        partial_world
            .chunks
            .set(&pos, Some(parsed_chunk), &mut world.chunks);
    }
}

/// Replace the chunk's block entities with a chunk packet's.
///
/// The set is marked known under the world's storage epoch, and its
/// sign-type entries under the world's sign epoch.
pub fn store_block_entities(
    chunk: &mut Chunk,
    block_entities: &[azalea_protocol::packets::game::c_level_chunk_with_light::BlockEntity],
    counts: azalea_world::ReplayCounts,
) {
    chunk.block_entities.clear();
    for be in block_entities {
        store_one(chunk, be);
    }
    chunk.block_entities.set_known(counts.storage_epoch);
    chunk.block_entities.set_signs_known(counts.sign_epoch);
}

/// Replace the chunk's sign-type block entities (sign, hanging sign, banner,
/// skull) with a chunk packet's, marked known under the world's
/// `sign_epoch`. Other kinds are not copied.
pub fn store_sign_block_entities(
    chunk: &mut Chunk,
    block_entities: &[azalea_protocol::packets::game::c_level_chunk_with_light::BlockEntity],
    sign_epoch: u64,
) {
    let old: Vec<_> = chunk
        .block_entities
        .iter()
        .filter(|(_, e)| is_sign_kind(e.kind))
        .map(|(pos, _)| *pos)
        .collect();
    for pos in old {
        chunk.block_entities.remove(&pos);
    }
    for be in block_entities.iter().filter(|be| is_sign_kind(be.kind)) {
        store_one(chunk, be);
    }
    chunk.block_entities.set_signs_known(sign_epoch);
}

fn store_one(
    chunk: &mut Chunk,
    be: &azalea_protocol::packets::game::c_level_chunk_with_light::BlockEntity,
) {
    let pos = azalea_core::position::ChunkBlockPos {
        x: be.packed_xz >> 4,
        y: i32::from(be.y),
        z: be.packed_xz & 15,
    };
    let mut nbt = Vec::new();
    if azalea_buf::AzBuf::azalea_write(&be.data, &mut nbt).is_err() {
        return;
    }
    let over = nbt.len() > BLOCK_ENTITY_NBT_CAP;
    // a sign kind over the process's sign store is counted there
    if !chunk.block_entities.set(pos, be.kind, nbt.into()) && over {
        crate::attach_hooks::count_replay_capped();
    }
}

/// Replace the chunk's light with a chunk packet's. It is marked known
/// under `light_epoch`, the world's light epoch.
///
/// Callers store light only in a world that has light keepers
/// ([`ReplayCounts::light_keepers`](azalea_world::ReplayCounts::light_keepers)).
pub fn store_light(chunk: &mut Chunk, data: &ClientboundLightUpdatePacketData, light_epoch: u64) {
    chunk.light.clear();
    apply_light(chunk, data);
    chunk.light.set_known(light_epoch);
}

/// Store a light packet's data in its chunk, both layers, as vanilla's
/// `applyLightData` reads it. Arrays that aren't 2048 bytes (vanilla would
/// fail the packet) leave their sections unchanged and are counted, once for
/// the packet.
pub fn apply_light(chunk: &mut Chunk, data: &ClientboundLightUpdatePacketData) {
    let result = chunk.light.apply_both(
        LayerUpdate {
            mask: &data.sky_y_mask,
            empty: &data.empty_sky_y_mask,
            arrays: &data.sky_updates,
        },
        LayerUpdate {
            mask: &data.block_y_mask,
            empty: &data.empty_block_y_mask,
            arrays: &data.block_updates,
        },
    );
    if let Err(LightDataError { bad_sections }) = result {
        warn!("{bad_sections} light sections without a 2048 byte array; left unchanged");
        // decode error hook: light data we couldn't store
        record_decode_error(DecodeErrorKind::Chunk);
    }
}

impl ChunkBatchInfo {
    pub fn batch_finished(&mut self, batch_size: u32) {
        if batch_size == 0 {
            return;
        }
        let batch_duration = self.start_time.elapsed();
        // network-safe: batch_size is checked != 0 above
        let duration_per_chunk = batch_duration / batch_size;
        let clamped_duration = Duration::clamp(
            duration_per_chunk,
            self.aggregated_duration_per_chunk / 3,
            self.aggregated_duration_per_chunk * 3,
        );
        self.aggregated_duration_per_chunk =
            ((self.aggregated_duration_per_chunk * self.old_samples_weight) + clamped_duration)
                / (self.old_samples_weight + 1);
        self.old_samples_weight = u32::min(49, self.old_samples_weight + 1);
    }

    pub fn desired_chunks_per_tick(&self) -> f32 {
        (7000000. / self.aggregated_duration_per_chunk.as_nanos() as f64) as f32
    }
}

pub fn handle_chunk_batch_start_event(
    mut query: Query<&mut ChunkBatchInfo>,
    mut events: MessageReader<ChunkBatchStartEvent>,
) {
    for event in events.read() {
        let Ok(mut chunk_batch_info) = query.get_mut(event.entity) else {
            error!("Got chunk batch start but our player doesn't have ChunkBatchInfo");
            // decode error hook: the batch is not timed
            record_decode_error(DecodeErrorKind::HandlerState);
            continue;
        };
        chunk_batch_info.start_time = Instant::now();
    }
}

pub fn handle_chunk_batch_finished_event(
    mut query: Query<(&mut ChunkBatchInfo, Option<&mut AutoReplies>)>,
    mut events: MessageReader<ChunkBatchFinishedEvent>,
    mut commands: Commands,
) {
    for event in events.read() {
        let Ok((mut chunk_batch_info, replies)) = query.get_mut(event.entity) else {
            error!("Got chunk batch finished but our player doesn't have ChunkBatchInfo");
            // decode error hook: no chunk_batch_received is sent, so the server
            // stops sending chunks
            record_decode_error(DecodeErrorKind::HandlerState);
            continue;
        };
        chunk_batch_info.batch_finished(event.batch_size);
        let desired_chunks_per_tick = chunk_batch_info.desired_chunks_per_tick();
        if !reply_allowed(replies, |r| &mut r.chunk_batch_received) {
            continue;
        }
        commands.trigger(SendGamePacketEvent::new(
            event.entity,
            ServerboundChunkBatchReceived {
                desired_chunks_per_tick,
            },
        ));
    }
}

impl Default for ChunkBatchInfo {
    fn default() -> Self {
        Self {
            start_time: Instant::now(),
            aggregated_duration_per_chunk: Duration::from_millis(2),
            old_samples_weight: 1,
        }
    }
}

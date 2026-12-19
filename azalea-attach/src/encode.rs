//! Replay encoders: chunks from the live model (sections, heightmaps,
//! block entities from the attach hooks, light from `ChunkLight`), entities
//! from the model plus the hooks' `ReplayEntityState`, the tab list with the
//! hooks' extras, and the own player.

use std::io::Cursor;

use azalea::{
    buf::AzBuf,
    core::{delta::QuantizedVelocity, entity_id::MinecraftEntityId, position::ChunkPos},
    entity::{EntityDataItem, EntityMetadataItems},
    protocol::packets::game::{
        ClientboundAddEntity, ClientboundBundleDelimiter, ClientboundGamePacket,
        ClientboundLevelChunkWithLight, ClientboundPlayerInfoUpdate, ClientboundSetEntityData,
        ClientboundSetEntityLink, ClientboundSetEquipment, ClientboundSetPassengers,
        ClientboundUpdateAttributes,
        c_level_chunk_with_light::{BlockEntity, ClientboundLevelChunkPacketData, Heightmaps},
        c_light_update::ClientboundLightUpdatePacketData,
        c_player_info_update::{ActionEnumSet, PlayerInfoEntry},
        c_set_equipment::EquipmentSlots,
    },
    world::{
        Chunk,
        chunk::light::{ChunkLight, LightLayer},
    },
};

/// Vanilla's `Mth.packDegrees`.
pub fn pack_degrees(d: f32) -> i8 {
    // network-safe: a finite angle, wrapped into a byte as vanilla
    ((d * 256. / 360.).floor() as i32) as i8
}

/// The light part of a chunk packet, as received.
///
/// Each layer comes from [`ChunkLight::packet_layer`]: a mask bit for every
/// section whose bytes read back, with that array; masks sized to their
/// highest set bit, as vanilla's `BitSet.toLongArray` (no trailing zero
/// words).
pub fn light_data(light: &ChunkLight) -> ClientboundLightUpdatePacketData {
    let (sky_y_mask, empty_sky_y_mask, sky) = light.packet_layer(LightLayer::Sky);
    let (block_y_mask, empty_block_y_mask, block) = light.packet_layer(LightLayer::Block);
    ClientboundLightUpdatePacketData {
        sky_y_mask,
        block_y_mask,
        empty_sky_y_mask,
        empty_block_y_mask,
        sky_updates: std::sync::Arc::new(sky.into_boxed_slice()),
        block_updates: std::sync::Arc::new(block.into_boxed_slice()),
    }
}

/// [`chunk_packet`] for the replay: the stored block entities when
/// the chunk's set is known under the world's storage epoch, else entries
/// synthesized from its block states ([`crate::degraded`]), sign-type ones
/// from the always-kept store when they are current under the sign epoch,
/// and the kinds the bot's `shadow` store keeps from there.
pub fn chunk_packet_at(
    pos: ChunkPos,
    chunk: &Chunk,
    min_y: i32,
    storage_epoch: u64,
    sign_epoch: u64,
    shadow: &crate::shadow::Shadow,
) -> (
    ClientboundLevelChunkWithLight,
    crate::degraded::ChunkDegraded,
) {
    if chunk.block_entities.known_at(storage_epoch) {
        return (
            chunk_packet(pos, chunk),
            crate::degraded::ChunkDegraded::default(),
        );
    }
    let signs_current = chunk.block_entities.signs_known_at(sign_epoch);
    let (entries, d) =
        crate::degraded::synthesized_block_entities(chunk, min_y, signs_current, |at, kind| {
            let at = azalea::BlockPos::new(
                (pos.x << 4) | i32::from(at.x),
                at.y,
                (pos.z << 4) | i32::from(at.z),
            );
            shadow.block_entity(at, kind)
        });
    (chunk_packet_with(pos, chunk, entries), d)
}

/// A full chunk packet from the model: a full replace on the client.
pub fn chunk_packet(pos: ChunkPos, chunk: &Chunk) -> ClientboundLevelChunkWithLight {
    let mut block_entities: Vec<BlockEntity> = chunk
        .block_entities
        .iter()
        .filter_map(|(p, e)| {
            let nbt = AzBuf::azalea_read(&mut Cursor::new(&e.nbt[..])).ok()?;
            Some(BlockEntity {
                packed_xz: (p.x << 4) | (p.z & 15),
                // network-safe: a 16-bit y as the protocol carries it
                y: p.y as i16,
                kind: e.kind,
                data: nbt,
            })
        })
        .collect();
    sort_block_entities(&mut block_entities);
    chunk_packet_with(pos, chunk, block_entities)
}

/// Puts a chunk's block entities in the replay's order: bottom up, then by
/// column. The server sends them in its map's order, which means nothing to
/// the client; a fixed one makes the same chunk encode to the same bytes.
pub(crate) fn sort_block_entities(block_entities: &mut [BlockEntity]) {
    block_entities.sort_by_key(|b| (b.y, b.packed_xz));
}

fn chunk_packet_with(
    pos: ChunkPos,
    chunk: &Chunk,
    block_entities: Vec<BlockEntity>,
) -> ClientboundLevelChunkWithLight {
    let mut data = Vec::new();
    for s in chunk.sections.iter() {
        // network-safe: writing into a Vec has no IO to fail
        let _ = s.azalea_write(&mut data);
    }
    let mut heightmaps: Vec<_> = chunk
        .heightmaps
        .iter()
        .map(|(k, h)| (*k, h.data.data.clone()))
        .collect();
    heightmaps.sort_by_key(|(k, _)| *k as u8);
    ClientboundLevelChunkWithLight {
        x: pos.x,
        z: pos.z,
        chunk_data: ClientboundLevelChunkPacketData {
            heightmaps: Heightmaps(heightmaps),
            data: data.into(),
            block_entities,
        },
        light_data: light_data(&chunk.light),
    }
}

/// What the model says about one entity now, with the hooks' replay state.
pub struct EntityNow<'a> {
    pub state: &'a azalea::attach_hooks::ReplayEntityState,
    pub position: azalea::Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub velocity: azalea::Vec3,
}

pub(crate) fn entity_data(
    id: MinecraftEntityId,
    metadata: &std::collections::BTreeMap<u8, azalea::entity::EntityDataValue>,
) -> ClientboundSetEntityData {
    ClientboundSetEntityData {
        id,
        packed_items: EntityMetadataItems(
            metadata
                .iter()
                .map(|(i, v)| EntityDataItem {
                    index: *i,
                    value: v.clone(),
                })
                .collect(),
        ),
    }
}

/// The packets that spawn an entity as it is now (position, rotation,
/// head yaw, velocity as of the snapshot; merged metadata, equipment,
/// attributes) as one bundle, as Paper's pairing, without passengers and
/// links (they refer to other entities: [`entity_links`] after every
/// spawn).
pub fn entity_packets(e: &EntityNow) -> Vec<ClientboundGamePacket> {
    let Some(spawn) = &e.state.spawn else {
        return Vec::new();
    };
    let id = spawn.id;
    let mut add: ClientboundAddEntity = spawn.clone();
    // hanging entities spawn at their block position, as vanilla's
    // `HangingEntity` sends it (the model has the centre); they don't move
    if !matches!(
        add.entity_type,
        azalea::registry::builtin::EntityKind::ItemFrame
            | azalea::registry::builtin::EntityKind::GlowItemFrame
            | azalea::registry::builtin::EntityKind::Painting
            | azalea::registry::builtin::EntityKind::LeashKnot
    ) {
        add.position = e.position;
    }
    add.y_rot = pack_degrees(e.y_rot);
    add.x_rot = pack_degrees(e.x_rot);
    if let Some(h) = e.state.head_yaw {
        add.y_head_rot = h;
    }
    add.movement = QuantizedVelocity::from_vec3(e.velocity);
    // one bundle, as Paper's pairing: the client applies it in one tick
    let mut out = vec![
        ClientboundGamePacket::BundleDelimiter(ClientboundBundleDelimiter),
        ClientboundGamePacket::AddEntity(add),
    ];
    if !e.state.metadata.is_empty() {
        out.push(ClientboundGamePacket::SetEntityData(entity_data(
            id,
            &e.state.metadata,
        )));
    }
    if !e.state.equipment.is_empty() {
        out.push(ClientboundGamePacket::SetEquipment(
            ClientboundSetEquipment {
                entity_id: id,
                slots: EquipmentSlots {
                    slots: e.state.equipment.clone(),
                },
            },
        ));
    }
    if !e.state.attributes.is_empty() {
        out.push(ClientboundGamePacket::UpdateAttributes(
            ClientboundUpdateAttributes {
                entity_id: id,
                values: e.state.attributes.clone(),
            },
        ));
    }
    out.push(ClientboundGamePacket::BundleDelimiter(
        ClientboundBundleDelimiter,
    ));
    out
}

/// Passengers and the leash of an entity (after every entity is spawned).
pub fn entity_links(
    id: MinecraftEntityId,
    state: &azalea::attach_hooks::ReplayEntityState,
) -> Vec<ClientboundGamePacket> {
    let mut out = Vec::new();
    if !state.passengers.is_empty() {
        out.push(ClientboundGamePacket::SetPassengers(
            ClientboundSetPassengers {
                vehicle: id,
                passengers: state.passengers.clone(),
            },
        ));
    }
    if let Some(h) = state.leash_holder {
        out.push(ClientboundGamePacket::SetEntityLink(
            ClientboundSetEntityLink {
                source_id: id,
                dest_id: h,
            },
        ));
    }
    out
}

/// Player info updates with every entry and every field, the own entry
/// first, at most `part` entries in each (at least one): a client adds the
/// players of several updates as it does those of one, and no packet grows
/// with the server's player count.
pub fn tab_list(entries: Vec<PlayerInfoEntry>, part: usize) -> Vec<ClientboundPlayerInfoUpdate> {
    let actions = ActionEnumSet {
        add_player: true,
        initialize_chat: true,
        update_game_mode: true,
        update_listed: true,
        update_latency: true,
        update_display_name: true,
        update_list_order: true,
        update_hat: true,
    };
    let part = part.max(1);
    // network-safe: `part` is at least 1
    let mut out = Vec::with_capacity(entries.len().div_ceil(part).max(1));
    let mut entries = entries.into_iter().peekable();
    // an empty list is still one update
    while out.is_empty() || entries.peek().is_some() {
        out.push(ClientboundPlayerInfoUpdate {
            actions: actions.clone(),
            entries: entries.by_ref().take(part).collect(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use azalea::core::bitset::BitSet;

    /// Vanilla's `BitSet.toLongArray` drops trailing zero words: a mask
    /// with no section set is an empty long array, one with sections only
    /// in the first 64 is one word (Paper's block light mask `[]`, the
    /// replay's was `[0]`).
    #[test]
    fn light_masks_have_no_trailing_zero_words() {
        use super::{AzBuf, ChunkLight, LightLayer};
        let enc = |b: &BitSet| {
            let mut v = Vec::new();
            b.azalea_write(&mut v).unwrap();
            v
        };
        let none = ChunkLight::new(24);
        let l = super::light_data(&none);
        let (mask, empty, arrays) = (l.sky_y_mask, l.empty_sky_y_mask, l.sky_updates);
        assert_eq!(
            (enc(&mask), enc(&empty), arrays.len()),
            (vec![0], vec![0], 0)
        );
        let mut some = ChunkLight::new(24);
        let mut first_three = BitSet::new(26);
        for k in 0..3 {
            first_three.set(k);
        }
        some.apply(LightLayer::Sky, &BitSet::new(0), &first_three, &[])
            .unwrap();
        let l = super::light_data(&some);
        let (mask, empty) = (l.sky_y_mask, l.empty_sky_y_mask);
        assert_eq!(enc(&mask), vec![0], "no array: an empty long array");
        assert_eq!(enc(&empty), {
            let mut v = vec![1];
            v.extend(7u64.to_be_bytes());
            v
        });
    }

    use azalea::{
        core::position::ChunkBlockPos, protocol::packets::game::ClientboundGamePacket,
        registry::builtin::BlockEntityKind, world::chunk::light::LightLayer,
    };

    use super::*;

    /// Paper sends an entity's pairing packets as one bundle (a direct
    /// join: `[add_entity, set_entity_data]` between two delimiters); the
    /// replay does the same, so the client applies them in one tick.
    #[test]
    fn an_entity_comes_as_one_bundle() {
        let state = azalea::attach_hooks::ReplayEntityState {
            spawn: Some(ClientboundAddEntity {
                id: MinecraftEntityId(7),
                uuid: Default::default(),
                entity_type: azalea::registry::builtin::EntityKind::Cow,
                position: azalea::Vec3::ZERO,
                x_rot: 0,
                y_rot: 0,
                y_head_rot: 0,
                data: 0,
                movement: Default::default(),
            }),
            ..Default::default()
        };
        use azalea::protocol::packets::ProtocolPacket;
        let names = |e: &EntityNow| {
            entity_packets(e)
                .iter()
                .map(|p| p.name())
                .collect::<Vec<_>>()
        };
        let now = EntityNow {
            state: &state,
            position: azalea::Vec3::ZERO,
            y_rot: 0.,
            x_rot: 0.,
            velocity: azalea::Vec3::ZERO,
        };
        assert_eq!(
            names(&now),
            ["bundle_delimiter", "add_entity", "bundle_delimiter"]
        );
        let mut with_meta = state.clone();
        with_meta
            .metadata
            .insert(0, azalea::entity::EntityDataValue::Byte(0));
        let now = EntityNow {
            state: &with_meta,
            ..now
        };
        assert_eq!(
            names(&now),
            [
                "bundle_delimiter",
                "add_entity",
                "set_entity_data",
                "bundle_delimiter"
            ]
        );
        let empty = azalea::attach_hooks::ReplayEntityState::default();
        assert!(
            entity_packets(&EntityNow {
                state: &empty,
                ..now
            })
            .is_empty()
        );
    }

    /// Hanging entities spawn at their block position (vanilla's
    /// `HangingEntity`); the model's centre would move them (seen: an item
    /// frame at 57,-59,2 replayed at 57.5,-58.5,2.03).
    #[test]
    fn a_hanging_entity_keeps_its_spawn_position() {
        let at = azalea::Vec3::new(57., -59., 2.);
        let state = azalea::attach_hooks::ReplayEntityState {
            spawn: Some(ClientboundAddEntity {
                id: MinecraftEntityId(9),
                uuid: Default::default(),
                entity_type: azalea::registry::builtin::EntityKind::ItemFrame,
                position: at,
                x_rot: 0,
                y_rot: 0,
                y_head_rot: 0,
                data: 3,
                movement: Default::default(),
            }),
            ..Default::default()
        };
        let now = EntityNow {
            state: &state,
            position: azalea::Vec3::new(57.5, -58.5, 2.03125),
            y_rot: 0.,
            x_rot: 0.,
            velocity: azalea::Vec3::ZERO,
        };
        let add = entity_packets(&now)
            .into_iter()
            .find_map(|p| match p {
                ClientboundGamePacket::AddEntity(a) => Some(a),
                _ => None,
            })
            .unwrap();
        assert_eq!(add.position, at);
        // a mob takes the model's position
        let mut cow = state.clone();
        if let Some(s) = &mut cow.spawn {
            s.entity_type = azalea::registry::builtin::EntityKind::Cow;
        }
        let add = entity_packets(&EntityNow { state: &cow, ..now })
            .into_iter()
            .find_map(|p| match p {
                ClientboundGamePacket::AddEntity(a) => Some(a),
                _ => None,
            })
            .unwrap();
        assert_eq!(add.position, azalea::Vec3::new(57.5, -58.5, 2.03125));
    }

    /// The whole tab list went out as one `PlayerInfoUpdate`, however many
    /// players the server had. It goes in parts now, in the same order (the
    /// own entry first), each with every action.
    #[test]
    fn the_tab_list_is_replayed_in_parts() {
        let entry = |n: u128| PlayerInfoEntry {
            profile: azalea::auth::game_profile::GameProfile::new(
                uuid::Uuid::from_u128(n),
                format!("p{n}"),
            ),
            chat_session: None,
            game_mode: azalea::core::game_type::GameMode::Survival,
            listed: true,
            latency: 0,
            display_name: None,
            list_order: 0,
            update_hat: true,
        };
        let entries: Vec<_> = (0..300).map(entry).collect();
        let parts = tab_list(entries.clone(), 128);
        assert_eq!(
            parts.iter().map(|p| p.entries.len()).collect::<Vec<_>>(),
            [128, 128, 44]
        );
        assert!(
            parts
                .iter()
                .all(|p| p.actions.add_player && p.actions.initialize_chat)
        );
        let again: Vec<_> = parts.into_iter().flat_map(|p| p.entries).collect();
        assert_eq!(again, entries);
        // a full part is not followed by an empty one
        assert_eq!(tab_list(entries[..128].to_vec(), 128).len(), 1);
        // no players (a bot before its own entry came): one empty update,
        // and a part size of 0 is 1
        assert_eq!(tab_list(Vec::new(), 128).len(), 1);
        assert_eq!(tab_list(entries[..3].to_vec(), 0).len(), 3);
    }

    #[test]
    fn degrees_pack_as_vanilla() {
        assert_eq!(pack_degrees(0.), 0);
        assert_eq!(pack_degrees(90.), 64);
        assert_eq!(pack_degrees(-90.), -64);
        assert_eq!(pack_degrees(180.), -128);
        assert_eq!(pack_degrees(359.), -1);
    }

    #[test]
    fn a_chunk_round_trips_through_its_packet() {
        // sections of a 384-high world, with blocks, light and a block entity
        let sections = 24;
        let mut chunk = Chunk::default();
        chunk.set_block_state(
            &ChunkBlockPos { x: 3, y: 5, z: 7 },
            azalea::block::BlockState::try_from(1u32).unwrap(),
            -64,
        );
        chunk.light = ChunkLight::new(sections);
        let mut mask = BitSet::new(sections + 2);
        mask.set(0);
        mask.set(4);
        let mut empty = BitSet::new(sections + 2);
        empty.set(1);
        let mut varied = vec![0u8; 2048];
        varied[17] = 0x5a;
        chunk
            .light
            .apply(
                LightLayer::Sky,
                &mask,
                &empty,
                &[vec![0xff; 2048].into(), varied.into()],
            )
            .unwrap();
        let mut nbt = Vec::new();
        let tag = simdnbt::owned::Nbt::Some(simdnbt::owned::BaseNbt::new(
            "",
            simdnbt::owned::NbtCompound::from_values(vec![(
                "text".into(),
                simdnbt::owned::NbtTag::String("hi".into()),
            )]),
        ));
        tag.azalea_write(&mut nbt).unwrap();
        assert!(chunk.block_entities.set(
            ChunkBlockPos { x: 1, y: -60, z: 2 },
            BlockEntityKind::Sign,
            nbt.into()
        ));
        let p = chunk_packet(ChunkPos::new(4, -3), &chunk);
        // through the wire encoding
        let raw = azalea::protocol::write::serialize_packet(
            &ClientboundGamePacket::LevelChunkWithLight(Box::new(p.clone())),
        )
        .unwrap();
        let back: ClientboundGamePacket = crate::codec::decode(&raw).unwrap();
        let ClientboundGamePacket::LevelChunkWithLight(back) = back else {
            panic!()
        };
        assert_eq!(back, Box::new(p));
        assert_eq!((back.x, back.z), (4, -3));
        let again = Chunk::read_with_dimension_height(
            &mut Cursor::new(&back.chunk_data.data[..]),
            384,
            -64,
            &back.chunk_data.heightmaps,
        )
        .unwrap();
        assert_eq!(
            again.get_block_state(&ChunkBlockPos { x: 3, y: 5, z: 7 }, -64),
            chunk.get_block_state(&ChunkBlockPos { x: 3, y: 5, z: 7 }, -64)
        );
        let mut light = ChunkLight::new(sections);
        let l = &back.light_data;
        light
            .apply(
                LightLayer::Sky,
                &l.sky_y_mask,
                &l.empty_sky_y_mask,
                &l.sky_updates,
            )
            .unwrap();
        assert_eq!(light, chunk.light);
        assert_eq!(back.chunk_data.block_entities.len(), 1);
        let be = &back.chunk_data.block_entities[0];
        assert_eq!(
            (be.packed_xz, be.y, be.kind),
            ((1 << 4) | 2, -60, BlockEntityKind::Sign)
        );
    }
}

//! Replay encoders: chunks from the live model (sections, heightmaps, block
//! entities from replay storage, light from `ChunkLight`), entities from the
//! model plus replay storage's `ReplayEntityState`, the tab list with replay
//! storage's extras, and the own player.

use std::io::Cursor;

use azalea::{
    buf::AzBuf,
    core::{
        bitset::BitSet, delta::QuantizedVelocity, entity_id::MinecraftEntityId, position::ChunkPos,
    },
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
        chunk::light::{ChunkLight, LightSection},
    },
};

/// Vanilla's `Mth.packDegrees`.
pub fn pack_degrees(d: f32) -> i8 {
    // network-safe: a finite angle, wrapped into a byte as vanilla
    ((d * 256. / 360.).floor() as i32) as i8
}

fn light_layer(sections: &[LightSection]) -> (BitSet, BitSet, Vec<Box<[u8]>>) {
    // sized to the highest set bit, as vanilla's `BitSet.toLongArray` (no
    // trailing zero words)
    let bits =
        |want: &dyn Fn(&LightSection) -> bool| sections.iter().rposition(want).map_or(0, |i| i + 1);
    let mut mask = BitSet::new(bits(&|s| {
        !matches!(s, LightSection::Missing | LightSection::Empty) && s.bytes().is_some()
    }));
    let mut empty = BitSet::new(bits(&|s| matches!(s, LightSection::Empty)));
    let mut arrays = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        match s {
            LightSection::Missing => {}
            LightSection::Empty => empty.set(i),
            _ => {
                if let Some(b) = s.bytes() {
                    mask.set(i);
                    arrays.push(b.to_vec().into_boxed_slice());
                }
            }
        }
    }
    (mask, empty, arrays)
}

/// The light part of a chunk packet, as received.
pub fn light_data(light: &ChunkLight) -> ClientboundLightUpdatePacketData {
    let (sky_y_mask, empty_sky_y_mask, sky) = light_layer(&light.sky);
    let (block_y_mask, empty_block_y_mask, block) = light_layer(&light.block);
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
/// from the always-kept store when they are current under the sign epoch.
pub fn chunk_packet_at(
    pos: ChunkPos,
    chunk: &Chunk,
    min_y: i32,
    storage_epoch: u64,
    sign_epoch: u64,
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
    let (entries, d) = crate::degraded::synthesized_block_entities(chunk, min_y, signs_current);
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
                y: p.y as u16,
                kind: e.kind,
                data: nbt,
            })
        })
        .collect();
    block_entities.sort_by_key(|b| (b.y, b.packed_xz));
    chunk_packet_with(pos, chunk, block_entities)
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
            data: std::sync::Arc::new(data.into_boxed_slice()),
            block_entities,
        },
        light_data: light_data(&chunk.light),
    }
}

/// What the model says about one entity now, with its replay state.
pub struct EntityNow<'a> {
    pub state: &'a azalea::attach_hooks::ReplayEntityState,
    pub position: azalea::Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub velocity: azalea::Vec3,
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
        out.push(ClientboundGamePacket::SetEntityData(
            ClientboundSetEntityData {
                id,
                packed_items: EntityMetadataItems(
                    e.state
                        .metadata
                        .iter()
                        .map(|(i, v)| EntityDataItem {
                            index: *i,
                            value: v.clone(),
                        })
                        .collect(),
                ),
            },
        ));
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

/// One player info update with every entry and every field,
/// the own entry first.
pub fn tab_list(entries: Vec<PlayerInfoEntry>) -> ClientboundPlayerInfoUpdate {
    ClientboundPlayerInfoUpdate {
        actions: ActionEnumSet {
            add_player: true,
            initialize_chat: true,
            update_game_mode: true,
            update_listed: true,
            update_latency: true,
            update_display_name: true,
            update_list_order: true,
            update_hat: true,
        },
        entries,
    }
}

#[cfg(test)]
mod tests {
    /// Vanilla's `BitSet.toLongArray` drops trailing zero words: a mask
    /// with no section set is an empty long array, one with sections only
    /// in the first 64 is one word (seen on Paper: its block light mask was
    /// `[]` where the replay's was `[0]`).
    #[test]
    fn light_masks_have_no_trailing_zero_words() {
        use super::{AzBuf, BitSet, LightSection};
        let enc = |b: &BitSet| {
            let mut v = Vec::new();
            b.azalea_write(&mut v).unwrap();
            v
        };
        let none = vec![LightSection::Missing; 26];
        let (mask, empty, arrays) = super::light_layer(&none);
        assert_eq!(
            (enc(&mask), enc(&empty), arrays.len()),
            (vec![0], vec![0], 0)
        );
        let mut some = vec![LightSection::Missing; 26];
        some[0] = LightSection::Empty;
        some[1] = LightSection::Empty;
        some[2] = LightSection::Empty;
        let (mask, empty, _) = super::light_layer(&some);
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

    /// Paper sends an entity's pairing packets as one bundle (on a direct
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
    /// `HangingEntity`); the model's centre would move them (an item frame
    /// at 57,-59,2 was replayed at 57.5,-58.5,2.03).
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
            &ClientboundGamePacket::LevelChunkWithLight(p.clone()),
        )
        .unwrap();
        let back: ClientboundGamePacket = crate::codec::decode(&raw).unwrap();
        let ClientboundGamePacket::LevelChunkWithLight(back) = back else {
            panic!()
        };
        assert_eq!(back, p);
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
        assert_eq!(light.sky, chunk.light.sky);
        assert_eq!(back.chunk_data.block_entities.len(), 1);
        let be = &back.chunk_data.block_entities[0];
        assert_eq!(
            (be.packed_xz, be.y as i16, be.kind),
            ((1 << 4) | 2, -60, BlockEntityKind::Sign)
        );
    }
}

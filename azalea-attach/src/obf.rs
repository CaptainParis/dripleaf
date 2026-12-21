//! Coordinate obfuscation (experimental): a constant x/z offset applied to
//! the world coordinates of everything sent to a client, and taken off again
//! from what the pilot sends. The offset is a multiple of 16, so chunks and
//! sections stay aligned and chunk data itself (block and light arrays,
//! heightmaps, block entities with their chunk-local positions) is not
//! touched. Only the packets in [`COVERED`] are rewritten; [`LEAKS`] lists
//! what still carries real coordinates. No dimension scaling (nether rule),
//! no Bedrock pattern or biome obfuscation.

use std::sync::Arc;

use azalea::{
    buf::AzBufVar,
    core::position::{BlockPos, ChunkPos, Vec3},
    entity::{
        EntityDataValue,
        particle::{Particle, PositionSource},
    },
    protocol::{
        common::movements::PositionMoveRotation,
        packets::game::{ClientboundGamePacket, ServerboundGamePacket},
        write::serialize_packet,
    },
};

use crate::{
    codec,
    ids::{frame_id, game_cb},
};

/// How a client's coordinates are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoordObf {
    /// The real coordinates.
    #[default]
    Off,
    /// Everything shifted by a constant. Both offsets are multiples of 16.
    Constant { offset_x: i32, offset_z: i32 },
}

/// A refused obfuscation setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObfError {
    /// An offset that isn't a multiple of 16 (chunks wouldn't align).
    NotChunkAligned,
    /// An offset so large that world coordinates would overflow the
    /// protocol's range.
    TooLarge,
}

impl std::fmt::Display for ObfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotChunkAligned => f.write_str("offsets must be multiples of 16"),
            Self::TooLarge => f.write_str("offsets must be within 3554416 blocks"),
        }
    }
}

impl std::error::Error for ObfError {}

/// A block position packs x and z into 26 bits (±33554432), a section
/// position into 22 bits of sections. A world reaches ±30 million, so an
/// offset above this could push a shifted position out of the packed range.
pub const MAX_OFFSET: i32 = 33_554_432 - 30_000_000 - 16;

const BLOCK_LIMIT: i64 = 33_554_432;
const SECTION_LIMIT: i64 = 2_097_152;

thread_local! {
    static OUT_OF_RANGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn shifted(v: i32, d: i32, limit: i64) -> i32 {
    let r = i64::from(v) + i64::from(d);
    if !(-limit..limit).contains(&r) {
        OUT_OF_RANGE.set(true);
    }
    r as i32
}

impl CoordObf {
    /// A constant offset, in blocks. Both must be multiples of 16.
    pub fn constant(offset_x: i32, offset_z: i32) -> Result<Self, ObfError> {
        if offset_x % 16 != 0 || offset_z % 16 != 0 {
            return Err(ObfError::NotChunkAligned);
        }
        if offset_x.unsigned_abs() > MAX_OFFSET as u32
            || offset_z.unsigned_abs() > MAX_OFFSET as u32
        {
            return Err(ObfError::TooLarge);
        }
        Ok(Self::Constant { offset_x, offset_z })
    }

    /// The shift this mode applies, `None` when off (or a zero offset).
    pub fn shift(self) -> Option<Shift> {
        match self {
            Self::Off => None,
            Self::Constant { offset_x, offset_z } => {
                (offset_x != 0 || offset_z != 0).then_some(Shift {
                    dx: offset_x,
                    dz: offset_z,
                })
            }
        }
    }
}

/// A constant shift of x and z, in blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shift {
    pub dx: i32,
    pub dz: i32,
}

/// Clientbound frames that are rewritten, by name.
pub const COVERED: &[&str] = &[
    "add_entity",
    "add_experience_orb",
    "block_destruction",
    "block_entity_data",
    "block_event",
    "block_update",
    "chunks_biomes",
    "damage_event",
    "entity_position_sync",
    "explode",
    "forget_level_chunk",
    "initialize_border",
    "level_chunk_with_light",
    "level_event",
    "level_particles",
    "light_update",
    "login",
    "move_minecart_along_track",
    "move_vehicle",
    "open_sign_editor",
    "player_look_at",
    "player_position",
    "respawn",
    "section_blocks_update",
    "set_border_center",
    "set_chunk_cache_center",
    "set_default_spawn_position",
    "set_entity_data",
    "sound",
    "teleport_entity",
];

/// Clientbound packets that can still carry real coordinates, not
/// rewritten: items with coordinates in their components (a lodestone
/// compass's target), NBT payloads (block entities such as an end gateway's
/// exit portal or a structure block), and text (chat, titles and action
/// bar, death messages).
pub const LEAKS: &[&str] = &[
    "container_set_content",
    "container_set_slot",
    "set_cursor_item",
    "set_equipment",
    "set_player_inventory",
    "merchant_offers",
    "tag_query",
    "system_chat",
    "player_chat",
    "disguised_chat",
    "set_action_bar_text",
    "set_title_text",
    "set_subtitle_text",
    "boss_event",
    "player_combat_kill",
    "update_advancements",
];

/// Serverbound packets that are mapped back.
pub const COVERED_SERVERBOUND: &[&str] = &[
    "move_player_pos",
    "move_player_pos_rot",
    "move_vehicle",
    "player_action",
    "use_item_on",
    "sign_update",
    "jigsaw_generate",
    "pick_item_from_block",
    "set_command_block",
    "set_jigsaw_block",
    "set_structure_block",
    "block_entity_tag_query",
];

/// A clientbound frame that couldn't be rewritten: it is dropped, never sent
/// with real coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Undecodable;

impl Shift {
    pub fn inverse(self) -> Self {
        Self {
            dx: self.dx.wrapping_neg(),
            dz: self.dz.wrapping_neg(),
        }
    }

    fn block(self, p: &mut BlockPos) {
        p.x = shifted(p.x, self.dx, BLOCK_LIMIT);
        p.z = shifted(p.z, self.dz, BLOCK_LIMIT);
    }

    fn vec(self, v: &mut Vec3) {
        v.x += f64::from(self.dx);
        v.z += f64::from(self.dz);
    }

    fn chunk_x(self, x: i32) -> i32 {
        shifted(x, self.dx / 16, SECTION_LIMIT)
    }

    fn chunk_z(self, z: i32) -> i32 {
        shifted(z, self.dz / 16, SECTION_LIMIT)
    }

    fn chunk(self, p: &mut ChunkPos) {
        p.x = self.chunk_x(p.x);
        p.z = self.chunk_z(p.z);
    }

    fn change(self, c: &mut PositionMoveRotation, relative: Option<(bool, bool)>) {
        let (rx, rz) = relative.unwrap_or((false, false));
        if !rx {
            c.pos.x += f64::from(self.dx);
        }
        if !rz {
            c.pos.z += f64::from(self.dz);
        }
    }

    fn particle(self, p: &mut Particle) {
        match p {
            Particle::Vibration(v) => {
                if let PositionSource::Block(b) = &mut v.position {
                    self.block(b);
                }
            }
            Particle::Trail(t) => self.vec(&mut t.target),
            _ => {}
        }
    }

    /// Rewrite one clientbound frame. `Ok(None)`: nothing in it to change.
    /// A position that would leave the packed range is an error too.
    pub fn clientbound(self, raw: &[u8]) -> Result<Option<Arc<[u8]>>, Undecodable> {
        OUT_OF_RANGE.set(false);
        let out = self.clientbound_inner(raw)?;
        if OUT_OF_RANGE.replace(false) {
            return Err(Undecodable);
        }
        Ok(out)
    }

    fn clientbound_inner(self, raw: &[u8]) -> Result<Option<Arc<[u8]>>, Undecodable> {
        let Some((id, body)) = frame_id(raw) else {
            return Ok(None);
        };
        match id {
            // the position leads the chunk data: patch it in place
            game_cb::LEVEL_CHUNK_WITH_LIGHT => {
                let Some(head) = raw.get(body..body + 8) else {
                    return Err(Undecodable);
                };
                let x = i32::from_be_bytes([head[0], head[1], head[2], head[3]]);
                let z = i32::from_be_bytes([head[4], head[5], head[6], head[7]]);
                let mut out = raw.to_vec();
                out[body..body + 4].copy_from_slice(&self.chunk_x(x).to_be_bytes());
                out[body + 4..body + 8].copy_from_slice(&self.chunk_z(z).to_be_bytes());
                return Ok(Some(out.into()));
            }
            // two varints lead the light data
            game_cb::LIGHT_UPDATE | game_cb::SET_CHUNK_CACHE_CENTER => {
                let mut c = std::io::Cursor::new(&raw[body..]);
                let (Ok(x), Ok(z)) = (i32::azalea_read_var(&mut c), i32::azalea_read_var(&mut c))
                else {
                    return Err(Undecodable);
                };
                let rest = &raw[body + c.position() as usize..];
                let mut out = raw[..body].to_vec();
                if self.chunk_x(x).azalea_write_var(&mut out).is_err()
                    || self.chunk_z(z).azalea_write_var(&mut out).is_err()
                {
                    return Err(Undecodable);
                }
                out.extend_from_slice(rest);
                return Ok(Some(out.into()));
            }
            _ if !covered_id(id) => return Ok(None),
            _ => {}
        }
        let mut p = codec::decode::<ClientboundGamePacket>(raw).map_err(|_| Undecodable)?;
        self.apply_clientbound(&mut p);
        let out = serialize_packet(&p).map_err(|_| Undecodable)?;
        Ok(Some(Arc::from(out)))
    }

    pub fn apply_clientbound(self, p: &mut ClientboundGamePacket) {
        use ClientboundGamePacket as C;
        match p {
            C::AddEntity(p) => self.vec(&mut p.position),
            C::AddExperienceOrb(p) => self.vec(&mut p.pos),
            C::BlockDestruction(p) => self.block(&mut p.pos),
            C::BlockEntityData(p) => self.block(&mut p.pos),
            C::BlockEvent(p) => self.block(&mut p.pos),
            C::BlockUpdate(p) => self.block(&mut p.pos),
            C::ChunksBiomes(p) => {
                for d in &mut p.chunk_biome_data {
                    self.chunk(&mut d.pos);
                }
            }
            C::DamageEvent(p) => {
                if let Some(v) = &mut p.source_position {
                    self.vec(v);
                }
            }
            C::EntityPositionSync(p) => self.change(&mut p.values, None),
            C::Explode(p) => {
                self.vec(&mut p.center);
                self.particle(&mut p.explosion_particle);
            }
            C::ForgetLevelChunk(p) => self.chunk(&mut p.pos),
            C::InitializeBorder(p) => {
                p.new_center_x += f64::from(self.dx);
                p.new_center_z += f64::from(self.dz);
            }
            C::LevelChunkWithLight(p) => {
                p.x = self.chunk_x(p.x);
                p.z = self.chunk_z(p.z);
            }
            C::LevelEvent(p) => self.block(&mut p.pos),
            C::LevelParticles(p) => {
                self.vec(&mut p.pos);
                self.particle(&mut p.particle);
            }
            C::LightUpdate(p) => {
                p.x = self.chunk_x(p.x);
                p.z = self.chunk_z(p.z);
            }
            C::Login(p) => {
                if let Some(g) = &mut p.common.last_death_location {
                    self.block(&mut g.pos);
                }
            }
            C::Respawn(p) => {
                if let Some(g) = &mut p.common.last_death_location {
                    self.block(&mut g.pos);
                }
            }
            C::MoveMinecartAlongTrack(p) => {
                for s in &mut p.lerp_steps {
                    self.vec(&mut s.position);
                }
            }
            C::MoveVehicle(p) => self.vec(&mut p.pos),
            C::OpenSignEditor(p) => self.block(&mut p.pos),
            C::PlayerLookAt(p) => self.vec(&mut p.pos),
            C::PlayerPosition(p) => {
                let rel = (p.relative.x, p.relative.z);
                self.change(&mut p.change, Some(rel));
            }
            C::SectionBlocksUpdate(p) => {
                p.section_pos.x = self.chunk_x(p.section_pos.x);
                p.section_pos.z = self.chunk_z(p.section_pos.z);
            }
            C::SetBorderCenter(p) => {
                p.new_center_x += f64::from(self.dx);
                p.new_center_z += f64::from(self.dz);
            }
            C::SetChunkCacheCenter(p) => {
                p.x = self.chunk_x(p.x);
                p.z = self.chunk_z(p.z);
            }
            C::SetDefaultSpawnPosition(p) => self.block(&mut p.pos),
            C::SetEntityData(p) => {
                for item in &mut p.packed_items.0 {
                    match &mut item.value {
                        EntityDataValue::BlockPos(b) => self.block(b),
                        EntityDataValue::OptionalBlockPos(Some(b)) => self.block(b),
                        EntityDataValue::OptionalGlobalPos(Some(g)) => self.block(&mut g.pos),
                        EntityDataValue::Particle(p) => self.particle(p),
                        EntityDataValue::Particles(ps) => {
                            for p in ps.iter_mut() {
                                self.particle(p);
                            }
                        }
                        _ => {}
                    }
                }
            }
            C::Sound(p) => {
                // eighth-block fixed point
                p.x = p.x.wrapping_add(self.dx.wrapping_mul(8));
                p.z = p.z.wrapping_add(self.dz.wrapping_mul(8));
            }
            C::TeleportEntity(p) => {
                let rel = (p.relative.x, p.relative.z);
                self.change(&mut p.change, Some(rel));
            }
            _ => {}
        }
    }

    /// Map a serverbound packet back to real coordinates (apply the
    /// inverse of the clientbound shift). `true` if it changed.
    pub fn apply_serverbound(self, p: &mut ServerboundGamePacket) -> bool {
        use ServerboundGamePacket as S;
        match p {
            S::MovePlayerPos(m) => self.vec(&mut m.pos),
            S::MovePlayerPosRot(m) => self.vec(&mut m.pos),
            S::MoveVehicle(m) => self.vec(&mut m.pos),
            S::PlayerAction(a) => {
                use azalea::protocol::packets::game::s_player_action::Action;
                match a.action {
                    Action::StartDestroyBlock
                    | Action::AbortDestroyBlock
                    | Action::StopDestroyBlock => self.block(&mut a.pos),
                    _ => return false,
                }
            }
            S::UseItemOn(u) => {
                self.block(&mut u.block_hit.block_pos);
                self.vec(&mut u.block_hit.location);
            }
            S::SignUpdate(s) => self.block(&mut s.pos),
            S::JigsawGenerate(j) => self.block(&mut j.pos),
            S::PickItemFromBlock(b) => self.block(&mut b.pos),
            S::SetCommandBlock(c) => self.block(&mut c.pos),
            S::SetJigsawBlock(j) => self.block(&mut j.pos),
            S::SetStructureBlock(s) => self.block(&mut s.pos),
            S::BlockEntityTagQuery(q) => self.block(&mut q.pos),
            _ => return false,
        }
        true
    }
}

fn covered_id(id: u32) -> bool {
    game_cb::NAMES
        .get(id as usize)
        .is_some_and(|n| COVERED.contains(n))
}

#[cfg(test)]
mod tests {
    use azalea::{
        core::position::{ChunkSectionPos, Vec3},
        entity::{EntityDataItem, EntityMetadataItems},
        protocol::{
            common::movements::{MoveFlags, RelativeMovements},
            packets::{
                Packet, ProtocolPacket,
                game::{
                    ClientboundBlockDestruction, ClientboundBlockEvent, ClientboundBlockUpdate,
                    ClientboundForgetLevelChunk, ClientboundInitializeBorder,
                    ClientboundLevelEvent, ClientboundMoveVehicle, ClientboundOpenSignEditor,
                    ClientboundPlayerLookAt, ClientboundPlayerPosition,
                    ClientboundSectionBlocksUpdate, ClientboundSetBorderCenter,
                    ClientboundSetChunkCacheCenter, ClientboundSetDefaultSpawnPosition,
                    ClientboundSetEntityData, ClientboundSound, ClientboundTeleportEntity,
                    ServerboundMovePlayerPos, ServerboundPlayerAction, ServerboundSignUpdate,
                    c_player_look_at::Anchor,
                },
            },
        },
    };

    use super::*;

    const SHIFT: Shift = Shift { dx: 1600, dz: -320 };

    fn raw(p: &ClientboundGamePacket) -> Vec<u8> {
        serialize_packet(p).unwrap().into_vec()
    }

    fn through(s: Shift, p: &ClientboundGamePacket) -> ClientboundGamePacket {
        let out = s
            .clientbound(&raw(p))
            .unwrap()
            .unwrap_or_else(|| Arc::from(raw(p)));
        codec::decode::<ClientboundGamePacket>(&out).unwrap()
    }

    /// Shifted, differently from the original, and shifted back to it.
    fn round_trip(p: ClientboundGamePacket) -> ClientboundGamePacket {
        let there = through(SHIFT, &p);
        assert_ne!(there, p, "{} not rewritten", p.name());
        assert_eq!(through(SHIFT.inverse(), &there), p, "{}", p.name());
        there
    }

    #[test]
    fn constant_offsets_are_chunk_aligned() {
        assert_eq!(CoordObf::constant(8, 0), Err(ObfError::NotChunkAligned));
        assert_eq!(CoordObf::constant(0, -17), Err(ObfError::NotChunkAligned));
        assert_eq!(
            CoordObf::constant(i32::MAX / 16 * 16, 0),
            Err(ObfError::TooLarge)
        );
        // a shifted world position must fit the packed block range
        assert_eq!(MAX_OFFSET % 16, 0);
        assert!(CoordObf::constant(MAX_OFFSET, -MAX_OFFSET).is_ok());
        assert_eq!(
            CoordObf::constant(MAX_OFFSET + 16, 0),
            Err(ObfError::TooLarge)
        );
        assert_eq!(CoordObf::constant(0, 40_000_000), Err(ObfError::TooLarge));
        assert_eq!(CoordObf::constant(0, 0).unwrap().shift(), None);
        assert_eq!(CoordObf::Off.shift(), None);
        assert_eq!(CoordObf::constant(1600, -320).unwrap().shift(), Some(SHIFT));
    }

    #[test]
    fn blocks_positions_and_events() {
        let pos = BlockPos::new(10, 70, -5);
        let moved = BlockPos::new(1610, 70, -325);
        let p = round_trip(
            ClientboundBlockUpdate {
                pos,
                block_state: azalea::block::BlockState::AIR,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::BlockUpdate(u) if u.pos == moved));
        let p = round_trip(
            ClientboundBlockDestruction {
                id: azalea::core::entity_id::MinecraftEntityId(3),
                pos,
                progress: 4,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::BlockDestruction(u) if u.pos == moved));
        let p = round_trip(
            ClientboundBlockEvent {
                pos,
                action_id: 1,
                action_parameter: 2,
                block: azalea::registry::builtin::BlockKind::Chest,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::BlockEvent(u) if u.pos == moved));
        let p = round_trip(
            ClientboundLevelEvent {
                event_type: 1000,
                pos,
                data: 0,
                global_event: false,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::LevelEvent(u) if u.pos == moved));
        let p = round_trip(ClientboundSetDefaultSpawnPosition { pos, angle: 0. }.into_variant());
        assert!(matches!(p, ClientboundGamePacket::SetDefaultSpawnPosition(u) if u.pos == moved));
        let p = round_trip(
            ClientboundOpenSignEditor {
                pos,
                is_front_text: true,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::OpenSignEditor(u) if u.pos == moved));
    }

    #[test]
    fn chunks_and_sections_move_by_whole_chunks() {
        let p = round_trip(
            ClientboundForgetLevelChunk {
                pos: ChunkPos::new(3, -4),
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::ForgetLevelChunk(u) if u.pos == ChunkPos::new(103, -24))
        );
        let p = round_trip(ClientboundSetChunkCacheCenter { x: -7, z: 9 }.into_variant());
        assert!(
            matches!(p, ClientboundGamePacket::SetChunkCacheCenter(u) if (u.x, u.z) == (93, -11))
        );
        let p = round_trip(
            ClientboundSectionBlocksUpdate {
                section_pos: ChunkSectionPos::new(1, 2, 3),
                states: vec![],
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::SectionBlocksUpdate(u) if (u.section_pos.x, u.section_pos.y, u.section_pos.z) == (101, 2, -17))
        );
    }

    #[test]
    fn chunk_and_light_frames_are_patched_in_place() {
        use azalea::protocol::packets::game::{
            ClientboundLevelChunkWithLight, ClientboundLightUpdate,
            c_level_chunk_with_light::{ClientboundLevelChunkPacketData, Heightmaps},
            c_light_update::ClientboundLightUpdatePacketData,
        };
        let chunk = ClientboundLevelChunkWithLight {
            x: -2,
            z: 5,
            chunk_data: ClientboundLevelChunkPacketData {
                heightmaps: Heightmaps::default(),
                data: Arc::from(vec![1u8, 2, 3]),
                block_entities: vec![],
            },
            light_data: ClientboundLightUpdatePacketData::default(),
        }
        .into_variant();
        let there = round_trip(chunk.clone());
        let ClientboundGamePacket::LevelChunkWithLight(t) = &there else {
            panic!("not a chunk");
        };
        assert_eq!((t.x, t.z), (98, -15));
        // the data after the position is the same bytes
        let ClientboundGamePacket::LevelChunkWithLight(o) = &chunk else {
            panic!();
        };
        assert_eq!(t.chunk_data, o.chunk_data);
        let light = round_trip(
            ClientboundLightUpdate {
                x: -2,
                z: 5,
                light_data: ClientboundLightUpdatePacketData::default(),
            }
            .into_variant(),
        );
        assert!(matches!(light, ClientboundGamePacket::LightUpdate(l) if (l.x, l.z) == (98, -15)));
    }

    #[test]
    fn entity_and_player_positions_honour_relative_flags() {
        use azalea::protocol::common::movements::PositionMoveRotation;
        let change = PositionMoveRotation {
            pos: Vec3::new(1.5, 64., -2.5),
            delta: Vec3::new(0.1, 0., 0.2),
            look_direction: Default::default(),
        };
        let p = round_trip(
            ClientboundPlayerPosition {
                id: 1,
                change: change.clone(),
                relative: RelativeMovements::all_absolute(),
            }
            .into_variant(),
        );
        let ClientboundGamePacket::PlayerPosition(t) = p else {
            panic!();
        };
        assert_eq!(t.change.pos, Vec3::new(1601.5, 64., -322.5));
        assert_eq!(t.change.delta, change.delta, "velocity is not a position");
        // a relative axis is a delta: left alone
        let rel = RelativeMovements {
            x: true,
            ..RelativeMovements::all_absolute()
        };
        let p = through(
            SHIFT,
            &ClientboundPlayerPosition {
                id: 1,
                change: change.clone(),
                relative: rel,
            }
            .into_variant(),
        );
        let ClientboundGamePacket::PlayerPosition(t) = p else {
            panic!();
        };
        assert_eq!(t.change.pos, Vec3::new(1.5, 64., -322.5));
        let p = round_trip(
            ClientboundTeleportEntity {
                id: azalea::core::entity_id::MinecraftEntityId(9),
                change,
                relative: RelativeMovements::all_absolute(),
                on_ground: true,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::TeleportEntity(t) if t.change.pos.x == 1601.5));
        let p = round_trip(
            ClientboundMoveVehicle {
                pos: Vec3::new(1., 2., 3.),
                look_direction: Default::default(),
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::MoveVehicle(m) if m.pos == Vec3::new(1601., 2., -317.))
        );
        let p = round_trip(
            ClientboundPlayerLookAt {
                from_anchor: Anchor::Eyes,
                pos: Vec3::new(1., 2., 3.),
                entity: None,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::PlayerLookAt(m) if m.pos.x == 1601.));
    }

    #[test]
    fn border_sound_and_metadata() {
        let p = round_trip(
            ClientboundSetBorderCenter {
                new_center_x: 0.,
                new_center_z: 10.,
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::SetBorderCenter(b) if (b.new_center_x, b.new_center_z) == (1600., -310.))
        );
        let p = round_trip(
            ClientboundInitializeBorder {
                new_center_x: 0.,
                new_center_z: 0.,
                old_size: 10.,
                new_size: 10.,
                lerp_time: 0,
                new_absolute_max_size: 29999984,
                warning_blocks: 5,
                warning_time: 15,
            }
            .into_variant(),
        );
        assert!(matches!(p, ClientboundGamePacket::InitializeBorder(b) if b.new_center_x == 1600.));
        let sound = |x, z| ClientboundSound {
            sound: azalea::registry::Holder::Reference(
                azalea::registry::builtin::SoundEvent::EntityPlayerBurp,
            ),
            source: azalea::protocol::packets::game::c_sound::SoundSource::Players,
            x,
            y: 5,
            z,
            volume: 1.,
            pitch: 1.,
            seed: 7,
        };
        let p = round_trip(sound(80, -16).into_variant());
        assert!(
            matches!(p, ClientboundGamePacket::Sound(s) if (s.x, s.y, s.z) == (80 + 12800, 5, -16 - 2560))
        );
        let data = ClientboundSetEntityData {
            id: azalea::core::entity_id::MinecraftEntityId(1),
            packed_items: EntityMetadataItems(vec![
                EntityDataItem {
                    index: 1,
                    value: EntityDataValue::OptionalBlockPos(Some(BlockPos::new(1, 2, 3))),
                },
                EntityDataItem {
                    index: 2,
                    value: EntityDataValue::BlockPos(BlockPos::new(4, 5, 6)),
                },
                EntityDataItem {
                    index: 3,
                    value: EntityDataValue::Boolean(true),
                },
            ]),
        };
        let p = round_trip(data.into_variant());
        let ClientboundGamePacket::SetEntityData(d) = p else {
            panic!();
        };
        assert_eq!(
            d.packed_items.0[0].value,
            EntityDataValue::OptionalBlockPos(Some(BlockPos::new(1601, 2, -317)))
        );
        assert_eq!(
            d.packed_items.0[1].value,
            EntityDataValue::BlockPos(BlockPos::new(1604, 5, -314))
        );
        assert_eq!(d.packed_items.0[2].value, EntityDataValue::Boolean(true));
    }

    #[test]
    fn world_entities_particles_and_explosions() {
        use azalea::{
            core::entity_id::OptionalEntityId,
            entity::particle::{TrailParticle, VibrationParticle},
            protocol::packets::game::{
                ClientboundAddEntity, ClientboundDamageEvent, ClientboundLevelParticles,
            },
        };
        let p = round_trip(
            ClientboundAddEntity {
                id: azalea::core::entity_id::MinecraftEntityId(4),
                uuid: uuid::Uuid::nil(),
                entity_type: azalea::registry::builtin::EntityKind::Pig,
                position: Vec3::new(5., 6., 7.),
                x_rot: 0,
                y_rot: 0,
                y_head_rot: 0,
                data: 0,
                movement: Default::default(),
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::AddEntity(e) if e.position == Vec3::new(1605., 6., -313.))
        );
        let particles = |particle| {
            ClientboundLevelParticles {
                override_limiter: false,
                always_show: false,
                pos: Vec3::new(1., 2., 3.),
                x_dist: 0.,
                y_dist: 0.,
                z_dist: 0.,
                max_speed: 0.,
                count: 1,
                particle,
            }
            .into_variant()
        };
        let p = round_trip(particles(Particle::Vibration(Box::new(
            VibrationParticle {
                position: PositionSource::Block(BlockPos::new(10, 11, 12)),
                ticks: 5,
            },
        ))));
        let ClientboundGamePacket::LevelParticles(l) = p else {
            panic!();
        };
        assert_eq!(l.pos.x, 1601.);
        assert!(
            matches!(&l.particle, Particle::Vibration(v) if v.position == PositionSource::Block(BlockPos::new(1610, 11, -308)))
        );
        let p = round_trip(particles(Particle::Trail(Box::new(TrailParticle {
            target: Vec3::new(8., 9., 10.),
            color: Default::default(),
            duration: 3,
        }))));
        let ClientboundGamePacket::LevelParticles(l) = p else {
            panic!();
        };
        assert!(
            matches!(&l.particle, Particle::Trail(t) if t.target == Vec3::new(1608., 9., -310.))
        );
        let p = round_trip(
            ClientboundDamageEvent {
                entity_id: azalea::core::entity_id::MinecraftEntityId(1),
                source_type_id: 1,
                source_cause_id: OptionalEntityId(None),
                source_direct_id: OptionalEntityId(None),
                source_position: Some(Vec3::new(1., 2., 3.)),
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::DamageEvent(d) if d.source_position.is_some_and(|v| v.x == 1601.))
        );
    }

    #[test]
    fn a_shifted_position_out_of_the_packed_range_is_dropped_not_wrapped() {
        let edge = Shift {
            dx: MAX_OFFSET,
            dz: -MAX_OFFSET,
        };
        let at = |x, z| {
            ClientboundBlockUpdate {
                pos: BlockPos::new(x, 64, z),
                block_state: azalea::registry::builtin::BlockKind::Stone.into(),
            }
            .into_variant()
        };
        // the world's edge fits at the largest offset
        assert!(edge.clientbound(&raw(&at(29_999_999, -29_999_999))).is_ok());
        // a position the server wouldn't send, past the packed range
        assert_eq!(edge.clientbound(&raw(&at(33_000_000, 0))), Err(Undecodable));
        // and a section the same
        let section = ClientboundSectionBlocksUpdate {
            section_pos: ChunkSectionPos::new(2_000_000, 4, 0),
            states: vec![],
        }
        .into_variant();
        assert_eq!(edge.clientbound(&raw(&section)), Err(Undecodable));
        // the flag does not leak into the next frame
        assert!(edge.clientbound(&raw(&at(0, 0))).is_ok());
    }

    #[test]
    fn experience_orbs_and_particle_metadata_are_shifted() {
        use azalea::{
            core::entity_id::MinecraftEntityId,
            entity::particle::{TrailParticle, VibrationParticle},
            protocol::packets::game::ClientboundAddExperienceOrb,
        };
        let p = round_trip(
            ClientboundAddExperienceOrb {
                id: MinecraftEntityId(3),
                pos: Vec3::new(10., 64., 20.),
                value: 5,
            }
            .into_variant(),
        );
        assert!(
            matches!(p, ClientboundGamePacket::AddExperienceOrb(o) if o.pos == Vec3::new(1610., 64., -300.))
        );
        let item = |value| EntityDataItem { index: 1, value };
        let p = round_trip(
            ClientboundSetEntityData {
                id: MinecraftEntityId(3),
                packed_items: EntityMetadataItems(vec![
                    item(EntityDataValue::Particle(Particle::Vibration(Box::new(
                        VibrationParticle {
                            position: PositionSource::Block(BlockPos::new(10, 70, -5)),
                            ..Default::default()
                        },
                    )))),
                    item(EntityDataValue::Particles(
                        vec![Particle::Trail(Box::new(TrailParticle {
                            target: Vec3::new(8., 9., 10.),
                            ..Default::default()
                        }))]
                        .into(),
                    )),
                ]),
            }
            .into_variant(),
        );
        let ClientboundGamePacket::SetEntityData(d) = p else {
            panic!();
        };
        assert!(matches!(
            &d.packed_items.0[0].value,
            EntityDataValue::Particle(Particle::Vibration(v))
                if matches!(&v.position, PositionSource::Block(b) if *b == BlockPos::new(1610, 70, -325))
        ));
        assert!(matches!(
            &d.packed_items.0[1].value,
            EntityDataValue::Particles(ps)
                if matches!(&ps[0], Particle::Trail(t) if t.target == Vec3::new(1608., 9., -310.))
        ));
    }

    /// Only the actions that carry a block position are mapped back; the
    /// others send the origin as a sentinel.
    #[test]
    fn player_action_sentinels_are_left_alone() {
        use azalea::protocol::packets::game::s_player_action::Action;
        for action in [
            Action::DropItem,
            Action::DropAllItems,
            Action::SwapItemWithOffhand,
            Action::ReleaseUseItem,
        ] {
            let mut p = ServerboundGamePacket::PlayerAction(ServerboundPlayerAction {
                action,
                pos: BlockPos::new(0, 0, 0),
                direction: azalea::core::direction::Direction::Down,
                seq: 0,
            });
            assert!(!SHIFT.inverse().apply_serverbound(&mut p));
            assert!(
                matches!(p, ServerboundGamePacket::PlayerAction(a) if a.pos == BlockPos::new(0, 0, 0))
            );
        }
    }

    #[test]
    fn frames_with_no_coordinates_pass_untouched() {
        let p = ClientboundGamePacket::KeepAlive(
            azalea::protocol::packets::game::ClientboundKeepAlive { id: 5 },
        );
        assert_eq!(SHIFT.clientbound(&raw(&p)), Ok(None));
    }

    #[test]
    fn every_clientbound_packet_is_classified() {
        for n in COVERED {
            assert!(game_cb::NAMES.contains(n), "unknown covered {n}");
            assert!(!LEAKS.contains(n), "{n} both covered and a leak");
        }
        for n in LEAKS {
            assert!(game_cb::NAMES.contains(n), "unknown leak {n}");
        }
        // a new packet in the protocol must be looked at: the count of
        // packets this list was checked against
        assert_eq!(game_cb::NAMES.len(), 131);
        for n in NO_COORDINATES {
            assert!(game_cb::NAMES.contains(n), "unknown {n}");
            assert!(!COVERED.contains(n) && !LEAKS.contains(n), "{n} twice");
        }
        for n in game_cb::NAMES {
            assert!(
                COVERED.contains(&n) || LEAKS.contains(&n) || NO_COORDINATES.contains(&n),
                "{n} is not classified"
            );
        }
    }

    #[test]
    fn serverbound_positions_map_back() {
        use azalea::protocol::packets::game::{ServerboundUseItemOn, s_use_item_on::BlockHit};
        let mut p = ServerboundGamePacket::MovePlayerPos(ServerboundMovePlayerPos {
            pos: Vec3::new(1601.5, 64., -322.5),
            flags: MoveFlags::default(),
        });
        assert!(SHIFT.inverse().apply_serverbound(&mut p));
        assert!(
            matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos == Vec3::new(1.5, 64., -2.5))
        );
        let mut p = ServerboundGamePacket::PlayerAction(ServerboundPlayerAction {
            action: azalea::protocol::packets::game::s_player_action::Action::StartDestroyBlock,
            pos: BlockPos::new(1610, 70, -325),
            direction: azalea::core::direction::Direction::Up,
            seq: 1,
        });
        SHIFT.inverse().apply_serverbound(&mut p);
        assert!(
            matches!(p, ServerboundGamePacket::PlayerAction(a) if a.pos == BlockPos::new(10, 70, -5))
        );
        let mut p = ServerboundGamePacket::UseItemOn(ServerboundUseItemOn {
            hand: Default::default(),
            block_hit: BlockHit {
                block_pos: BlockPos::new(1610, 70, -325),
                direction: azalea::core::direction::Direction::Up,
                location: Vec3::new(1610.5, 71., -324.5),
                inside: false,
                world_border: false,
            },
            seq: 2,
        });
        SHIFT.inverse().apply_serverbound(&mut p);
        let ServerboundGamePacket::UseItemOn(u) = &p else {
            panic!();
        };
        assert_eq!(u.block_hit.block_pos, BlockPos::new(10, 70, -5));
        assert_eq!(u.block_hit.location, Vec3::new(10.5, 71., -4.5));
        let mut p = ServerboundGamePacket::SignUpdate(Box::new(ServerboundSignUpdate {
            pos: BlockPos::new(1610, 70, -325),
            is_front_text: true,
            lines: Default::default(),
        }));
        SHIFT.inverse().apply_serverbound(&mut p);
        assert!(
            matches!(p, ServerboundGamePacket::SignUpdate(s) if s.pos == BlockPos::new(10, 70, -5))
        );
        // rotation and other packets are not positions
        let mut p = ServerboundGamePacket::KeepAlive(
            azalea::protocol::packets::game::ServerboundKeepAlive { id: 1 },
        );
        assert!(!SHIFT.apply_serverbound(&mut p));
    }

    /// Server-bound structure and command block edits map back too.
    #[test]
    fn serverbound_block_edit_packets_map_back() {
        use azalea::protocol::packets::game::{
            ServerboundBlockEntityTagQuery, ServerboundJigsawGenerate, ServerboundPickItemFromBlock,
        };
        let at = BlockPos::new(1610, 70, -325);
        let real = BlockPos::new(10, 70, -5);
        for mut p in [
            ServerboundGamePacket::JigsawGenerate(ServerboundJigsawGenerate {
                pos: at,
                levels: 1,
                keep_jigsaws: false,
            }),
            ServerboundGamePacket::PickItemFromBlock(ServerboundPickItemFromBlock {
                pos: at,
                include_data: false,
            }),
            ServerboundGamePacket::BlockEntityTagQuery(ServerboundBlockEntityTagQuery {
                transaction_id: 1,
                pos: at,
            }),
        ] {
            assert!(SHIFT.inverse().apply_serverbound(&mut p));
            let pos = match &p {
                ServerboundGamePacket::JigsawGenerate(j) => j.pos,
                ServerboundGamePacket::PickItemFromBlock(j) => j.pos,
                ServerboundGamePacket::BlockEntityTagQuery(j) => j.pos,
                _ => unreachable!(),
            };
            assert_eq!(pos, real);
        }
    }

    /// Packets with no world coordinates in them.
    const NO_COORDINATES: &[&str] = &[
        "recipe_book_add",
        "open_screen",
        "disconnect",
        "commands",
        "command_suggestions",
        "custom_payload",
        "custom_chat_completions",
        "bundle_delimiter",
        "animate",
        "award_stats",
        "block_changed_ack",
        "change_difficulty",
        "chunk_batch_finished",
        "chunk_batch_start",
        "clear_titles",
        "container_close",
        "container_set_data",
        "cookie_request",
        "cooldown",
        "debug_sample",
        "delete_chat",
        "entity_event",
        "game_event",
        "horse_screen_open",
        "hurt_animation",
        "keep_alive",
        "map_item_data",
        "move_entity_pos",
        "move_entity_pos_rot",
        "move_entity_rot",
        "open_book",
        "ping",
        "pong_response",
        "place_ghost_recipe",
        "player_abilities",
        "player_combat_end",
        "player_combat_enter",
        "player_info_remove",
        "player_info_update",
        "player_rotation",
        "recipe_book_remove",
        "recipe_book_settings",
        "remove_entities",
        "remove_mob_effect",
        "reset_score",
        "resource_pack_pop",
        "resource_pack_push",
        "rotate_head",
        "select_advancements_tab",
        "server_data",
        "set_border_lerp_size",
        "set_border_size",
        "set_border_warning_delay",
        "set_border_warning_distance",
        "set_camera",
        "set_chunk_cache_radius",
        "set_display_objective",
        "set_entity_link",
        "set_entity_motion",
        "set_experience",
        "set_health",
        "set_held_slot",
        "set_objective",
        "set_passengers",
        "set_player_team",
        "set_score",
        "set_simulation_distance",
        "set_time",
        "set_titles_animation",
        "sound_entity",
        "start_configuration",
        "stop_sound",
        "store_cookie",
        "tab_list",
        "take_item_entity",
        "ticking_state",
        "ticking_step",
        "transfer",
        "update_attributes",
        "update_mob_effect",
        "update_recipes",
        "update_tags",
        "projectile_power",
        "custom_report_details",
        "server_links",
    ];
}

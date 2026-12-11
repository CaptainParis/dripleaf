//! The degraded replay: what the replay sends for a chunk whose block
//! entities no storage client stored since the attach started
//! (`ChunkBlockEntities::known_at` false: the core the refresh never resent,
//! or every chunk when the refresh was skipped or ignored), and for an
//! entity without current replay state (not re-tracked).
//!
//! Chunks: sign-type entries from the always-kept store; every other
//! block whose state has a block entity gets an entry of its kind with empty
//! NBT, so the vanilla client draws chests, beds and shulker boxes. Kinds
//! whose client data is empty anyway come out as the server sends them; the
//! others come out without their data (counted).
//!
//! Entities: `AddEntity` from Azalea's model (kind, UUID, position,
//! rotation, head yaw = body yaw, velocity, object data 0). Kinds whose
//! spawn data matters are left out rather than sent wrong.

use azalea::{
    block::BlockState,
    core::position::ChunkBlockPos,
    protocol::packets::game::{ClientboundAddEntity, c_level_chunk_with_light::BlockEntity},
    registry::builtin::{BlockEntityKind, BlockKind, EntityKind},
    world::Chunk,
};

/// The block entity kind of a block, as vanilla 1.21.4's
/// `BlockEntityType` lists its valid blocks (`None`: no block entity).
pub fn block_entity_kind(block: BlockKind) -> Option<BlockEntityKind> {
    use BlockEntityKind as K;
    let name = block.to_str();
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match name {
        "furnace" => K::Furnace,
        "chest" => K::Chest,
        "trapped_chest" => K::TrappedChest,
        "ender_chest" => K::EnderChest,
        "jukebox" => K::Jukebox,
        "dispenser" => K::Dispenser,
        "dropper" => K::Dropper,
        "spawner" => K::MobSpawner,
        "creaking_heart" => K::CreakingHeart,
        "moving_piston" => K::Piston,
        "brewing_stand" => K::BrewingStand,
        "enchanting_table" => K::EnchantingTable,
        "end_portal" => K::EndPortal,
        "beacon" => K::Beacon,
        "daylight_detector" => K::DaylightDetector,
        "hopper" => K::Hopper,
        "comparator" => K::Comparator,
        "structure_block" => K::StructureBlock,
        "end_gateway" => K::EndGateway,
        "command_block" | "chain_command_block" | "repeating_command_block" => K::CommandBlock,
        "conduit" => K::Conduit,
        "barrel" => K::Barrel,
        "smoker" => K::Smoker,
        "blast_furnace" => K::BlastFurnace,
        "lectern" => K::Lectern,
        "bell" => K::Bell,
        "jigsaw" => K::Jigsaw,
        "campfire" | "soul_campfire" => K::Campfire,
        "bee_nest" | "beehive" => K::Beehive,
        "sculk_sensor" => K::SculkSensor,
        "calibrated_sculk_sensor" => K::CalibratedSculkSensor,
        "sculk_catalyst" => K::SculkCatalyst,
        "sculk_shrieker" => K::SculkShrieker,
        "chiseled_bookshelf" => K::ChiseledBookshelf,
        "suspicious_sand" | "suspicious_gravel" => K::BrushableBlock,
        "decorated_pot" => K::DecoratedPot,
        "crafter" => K::Crafter,
        "trial_spawner" => K::TrialSpawner,
        "vault" => K::Vault,
        "shulker_box" => K::ShulkerBox,
        n if n.ends_with("_shulker_box") => K::ShulkerBox,
        n if n.ends_with("_hanging_sign") => K::HangingSign,
        n if n.ends_with("_sign") => K::Sign,
        n if n.ends_with("_banner") => K::Banner,
        n if n.ends_with("_bed") => K::Bed,
        "piston_head" => return None,
        n if n.ends_with("_skull") || n.ends_with("_head") => K::Skull,
        _ => return None,
    })
}

/// The block entity kind of a block state, by a table indexed by state id
/// (built once: the per-block name match ran for every block of a chunk).
pub fn state_block_entity_kind(state: BlockState) -> Option<BlockEntityKind> {
    static TABLE: std::sync::OnceLock<Vec<Option<BlockEntityKind>>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        (0..=BlockState::MAX_STATE)
            .map(|id| {
                BlockState::try_from(id)
                    .ok()
                    .and_then(|s| block_entity_kind(BlockKind::from(s)))
            })
            .collect()
    });
    table.get(usize::from(state.id())).copied().flatten()
}

/// Kinds whose chunk-packet data is empty in vanilla 1.21.4 (their block
/// entity doesn't override `getUpdateTag`): synthesized, they are exactly
/// what the server sends. Checked on a Paper 1.21.4 server: a chest's entry
/// is no tag at all in Paper's chunk packet.
pub fn data_is_empty(kind: BlockEntityKind) -> bool {
    use BlockEntityKind as K;
    matches!(
        kind,
        K::Chest
            | K::TrappedChest
            | K::EnderChest
            | K::ShulkerBox
            | K::Bed
            | K::Barrel
            | K::Furnace
            | K::Smoker
            | K::BlastFurnace
            | K::Dispenser
            | K::Dropper
            | K::Hopper
            | K::BrewingStand
    )
}

/// A block entity's data when its update tag is empty: vanilla's
/// `BlockEntityInfo` sends no tag at all then (`TAG_End`, one byte), not an
/// empty compound (Paper 1.21.4 does the same).
pub fn empty_nbt() -> azalea_protocol::simdnbt::owned::Nbt {
    azalea_protocol::simdnbt::owned::Nbt::None
}

/// What a degraded chunk's block entities lacked.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChunkDegraded {
    /// The chunk's set wasn't known (synthesized).
    pub degraded: bool,
    /// Entries of kinds with data, sent without it.
    pub without_data: u32,
    /// Sign-type entries the store didn't hold (the byte cap refused them,
    /// or their signs aren't current), sent blank.
    pub signs_blank: u32,
}

/// The block entities of a chunk whose set isn't known: one entry per block
/// whose state has a block entity; sign-type ones from the store when its
/// signs are current (`signs_current`), the rest with empty NBT. Sections
/// whose palette holds no such state are skipped whole.
pub fn synthesized_block_entities(
    chunk: &Chunk,
    min_y: i32,
    signs_current: bool,
) -> (Vec<BlockEntity>, ChunkDegraded) {
    let mut out = Vec::new();
    let mut d = ChunkDegraded {
        degraded: true,
        ..ChunkDegraded::default()
    };
    for (si, section) in chunk.sections.iter().enumerate() {
        let states = &section.states;
        // None is the global palette, which can hold any state.
        let maybe = match states.palette_entries() {
            Some(v) => v.iter().any(|s| state_block_entity_kind(*s).is_some()),
            None => true,
        };
        if !maybe {
            continue;
        }
        for i in 0..4096usize {
            let state = states.get_at_index(i);
            let Some(kind) = state_block_entity_kind(state) else {
                continue;
            };
            // network-safe: indices under 4096, sections under 4096
            let (x, z, yi) = ((i & 15) as u8, ((i >> 4) & 15) as u8, (i >> 8) as i32);
            let y = min_y + si as i32 * 16 + yi;
            let pos = ChunkBlockPos { x, y, z };
            let data = if azalea::world::chunk::block_entities::is_sign_kind(kind) {
                match chunk.block_entities.get(&pos) {
                    Some(e) if signs_current && e.kind == kind => {
                        match azalea::buf::AzBuf::azalea_read(&mut std::io::Cursor::new(&e.nbt[..]))
                        {
                            Ok(n) => n,
                            Err(_) => {
                                d.signs_blank += 1;
                                empty_nbt()
                            }
                        }
                    }
                    _ => {
                        d.signs_blank += 1;
                        empty_nbt()
                    }
                }
            } else {
                if !data_is_empty(kind) {
                    d.without_data += 1;
                }
                empty_nbt()
            };
            out.push(BlockEntity {
                packed_xz: (x << 4) | z,
                // network-safe: a 16-bit y as the protocol carries it
                y: y as u16,
                kind,
                data,
            });
        }
    }
    out.sort_by_key(|b| (b.y, b.packed_xz));
    (out, d)
}

/// Entity kinds whose spawn data matters (object data, owner, block state,
/// direction): left out of the degraded replay rather than sent wrong.
/// Every projectile carries its owner in the object data in 1.21.4.
pub fn spawn_data_matters(kind: EntityKind) -> bool {
    use EntityKind as E;
    matches!(
        kind,
        E::FallingBlock
            | E::ItemFrame
            | E::GlowItemFrame
            | E::Painting
            | E::Arrow
            | E::SpectralArrow
            | E::Trident
            | E::Snowball
            | E::Egg
            | E::EnderPearl
            | E::ExperienceBottle
            | E::Potion
            | E::Fireball
            | E::SmallFireball
            | E::DragonFireball
            | E::WitherSkull
            | E::ShulkerBullet
            | E::LlamaSpit
            | E::FireworkRocket
            | E::FishingBobber
            | E::WindCharge
            | E::BreezeWindCharge
            | E::ExperienceOrb
            | E::EvokerFangs
            | E::EyeOfEnder
            // spawned at its block position, which the model doesn't keep;
            // its leash isn't replayed degraded anyway
            | E::LeashKnot
    )
}

/// What the model says about an entity the refresh didn't re-track.
pub struct ModelEntity {
    pub id: azalea::core::entity_id::MinecraftEntityId,
    pub uuid: uuid::Uuid,
    pub kind: EntityKind,
    pub position: azalea::Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub velocity: azalea::Vec3,
}

/// The degraded entity's packets: its `AddEntity` as one bundle, as Paper
/// pairs an entity (bundle delimiters, as on a direct join), or nothing
/// for a kind left out.
pub fn entity_packets(
    e: &ModelEntity,
) -> Vec<azalea::protocol::packets::game::ClientboundGamePacket> {
    use azalea::protocol::packets::game::{ClientboundBundleDelimiter, ClientboundGamePacket as G};
    add_entity(e).map_or_else(Vec::new, |add| {
        vec![
            G::BundleDelimiter(ClientboundBundleDelimiter),
            G::AddEntity(add),
            G::BundleDelimiter(ClientboundBundleDelimiter),
        ]
    })
}

/// The degraded `AddEntity`, or `None` for a kind left out.
pub fn add_entity(e: &ModelEntity) -> Option<ClientboundAddEntity> {
    if spawn_data_matters(e.kind) {
        return None;
    }
    let y = crate::encode::pack_degrees(e.y_rot);
    Some(ClientboundAddEntity {
        id: e.id,
        uuid: e.uuid,
        entity_type: e.kind,
        position: e.position,
        x_rot: crate::encode::pack_degrees(e.x_rot),
        y_rot: y,
        y_head_rot: y,
        data: 0,
        movement: azalea::core::delta::QuantizedVelocity::from_vec3(e.velocity),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use azalea::registry::Registry;

    use super::*;

    /// The table gives what the name match gives, for every state.
    #[test]
    fn the_state_table_matches_the_name_match() {
        for id in 0..=BlockState::MAX_STATE {
            let s = BlockState::try_from(id).unwrap();
            assert_eq!(
                state_block_entity_kind(s),
                block_entity_kind(BlockKind::from(s)),
                "state {id}"
            );
        }
    }

    /// Every block of the 1.21.4 registry against the table: the counts per
    /// kind are vanilla's `BlockEntityType` lists (12 woods with signs and
    /// hanging signs, 16 colours of banners and beds, 17 shulker boxes, 7
    /// heads with wall forms).
    #[test]
    fn the_block_table_matches_vanilla_lists() {
        let mut per: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        let mut n = 0;
        while let Some(b) = BlockKind::from_u32(n) {
            if let Some(k) = block_entity_kind(b) {
                per.entry(k.to_str().to_owned())
                    .or_default()
                    .push(b.to_str());
            }
            n += 1;
        }
        let count = |k: BlockEntityKind| per.get(k.to_str()).map_or(0, Vec::len);
        use BlockEntityKind as K;
        assert_eq!(count(K::Sign), 24, "{:?}", per.get(K::Sign.to_str()));
        assert_eq!(
            count(K::HangingSign),
            24,
            "{:?}",
            per.get(K::HangingSign.to_str())
        );
        assert_eq!(count(K::Banner), 32);
        assert_eq!(count(K::Bed), 16, "{:?}", per.get(K::Bed.to_str()));
        assert_eq!(count(K::ShulkerBox), 17);
        assert_eq!(count(K::Skull), 14, "{:?}", per.get(K::Skull.to_str()));
        assert_eq!(count(K::CommandBlock), 3);
        assert_eq!(count(K::Campfire), 2);
        assert_eq!(count(K::Beehive), 2);
        assert_eq!(count(K::BrushableBlock), 2);
        // every kind has at least one block, and every other kind one
        let mut k = 0;
        while let Some(kind) = BlockEntityKind::from_u32(k) {
            assert!(count(kind) >= 1, "{kind} has no block");
            k += 1;
        }
        let singles = per.values().map(Vec::len).sum::<usize>();
        assert_eq!(
            singles,
            24 + 24 + 32 + 16 + 17 + 14 + 3 + 2 + 2 + 2 + (k as usize - 10)
        );
        assert_eq!(block_entity_kind(BlockKind::PistonHead), None);
        assert_eq!(block_entity_kind(BlockKind::Stone), None);
    }

    /// A chunk with a sign (stored, current), a chest, a campfire and a bed:
    /// one entry each, the sign's text from the store, the chest and the bed
    /// empty as the server sends them, the campfire without its data
    /// (counted). Sections without a block entity state aren't scanned.
    #[test]
    fn a_degraded_chunk_synthesizes_its_block_entities() {
        let mut chunk = Chunk::default();
        let min_y = -64;
        let put = |c: &mut Chunk, x: u8, y: i32, z: u8, b: BlockState| {
            c.set_block_state(&ChunkBlockPos { x, y, z }, b, min_y);
        };
        let sign = BlockState::from(azalea::block::blocks::OakSign::default());
        let chest = BlockState::from(azalea::block::blocks::Chest::default());
        let campfire = BlockState::from(azalea::block::blocks::Campfire::default());
        let bed = BlockState::from(azalea::block::blocks::RedBed::default());
        put(&mut chunk, 1, 70, 2, sign);
        put(&mut chunk, 3, 70, 4, chest);
        put(&mut chunk, 5, -60, 6, campfire);
        put(&mut chunk, 7, 70, 8, bed);
        let mut nbt = Vec::new();
        let text = azalea_protocol::simdnbt::owned::Nbt::Some(
            azalea_protocol::simdnbt::owned::BaseNbt::new(
                "",
                azalea_protocol::simdnbt::owned::NbtCompound::from_values(vec![(
                    "is_waxed".into(),
                    azalea_protocol::simdnbt::owned::NbtTag::Byte(1),
                )]),
            ),
        );
        azalea::buf::AzBuf::azalea_write(&text, &mut nbt).unwrap();
        assert!(chunk.block_entities.set(
            ChunkBlockPos { x: 1, y: 70, z: 2 },
            BlockEntityKind::Sign,
            nbt.into()
        ));
        let (be, d) = synthesized_block_entities(&chunk, min_y, true);
        let kinds: Vec<_> = be
            .iter()
            .map(|b| (b.kind, b.packed_xz, b.y as i16))
            .collect();
        assert_eq!(
            kinds,
            // in the replay's order (by the encoded y, as `chunk_packet`)
            [
                (BlockEntityKind::Sign, (1 << 4) | 2, 70),
                (BlockEntityKind::Chest, (3 << 4) | 4, 70),
                (BlockEntityKind::Bed, (7 << 4) | 8, 70),
                (BlockEntityKind::Campfire, (5 << 4) | 6, -60),
            ]
        );
        assert_eq!(be[0].data, text, "the sign from the store");
        assert_eq!(be[1].data, empty_nbt());
        assert_eq!(
            d,
            ChunkDegraded {
                degraded: true,
                without_data: 1,
                signs_blank: 0
            }
        );
        // signs not current: blank, counted
        let (_, d) = synthesized_block_entities(&chunk, min_y, false);
        assert_eq!(d.signs_blank, 1);
    }

    /// An empty update tag goes as vanilla's no tag: one `TAG_End` byte
    /// (as Paper 1.21.4 sends it).
    #[test]
    fn an_empty_tag_is_one_end_byte() {
        let mut v = Vec::new();
        azalea::buf::AzBuf::azalea_write(&empty_nbt(), &mut v).unwrap();
        assert_eq!(v, [0]);
    }

    #[test]
    fn excluded_entity_kinds_are_left_out() {
        let e = |kind| ModelEntity {
            id: azalea::core::entity_id::MinecraftEntityId(3),
            uuid: uuid::Uuid::from_u128(3),
            kind,
            position: azalea::Vec3::new(1., 2., 3.),
            y_rot: 90.,
            x_rot: 0.,
            velocity: azalea::Vec3::ZERO,
        };
        for k in [
            EntityKind::ItemFrame,
            EntityKind::Painting,
            EntityKind::FallingBlock,
            EntityKind::Arrow,
            EntityKind::FishingBobber,
            EntityKind::LeashKnot,
        ] {
            assert!(add_entity(&e(k)).is_none(), "{k}");
            assert!(entity_packets(&e(k)).is_empty(), "{k}");
        }
        // as one bundle (Paper's pairing)
        use azalea::protocol::packets::ProtocolPacket;
        let names: Vec<_> = entity_packets(&e(EntityKind::Cow))
            .iter()
            .map(|p| p.name())
            .collect();
        assert_eq!(
            names,
            ["bundle_delimiter", "add_entity", "bundle_delimiter"]
        );
        let cow = add_entity(&e(EntityKind::Cow)).unwrap();
        assert_eq!((cow.y_rot, cow.y_head_rot, cow.data), (64, 64, 0));
        assert_eq!(cow.position, azalea::Vec3::new(1., 2., 3.));
    }
}

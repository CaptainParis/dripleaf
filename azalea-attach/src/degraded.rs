//! The degraded replay: what the replay sends for a
//! chunk whose block entities no storage client stored since R0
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
//! rotation, head yaw = body yaw, velocity), with the base metadata the
//! model has as components and the equipment the shadow store kept. Object
//! data is 0 but for kinds whose spawn data matters, which get the data the
//! model kept and are left out without it. Hanging entities come as the
//! shadow store kept their spawn; leash knots and fishing hooks never.

use azalea::{
    block::BlockState,
    core::position::ChunkBlockPos,
    entity::{EntityDataItem, EntityDataValue, EntityMetadataItems, Pose},
    inventory::{ItemStack, components::EquipmentSlot},
    protocol::packets::game::{
        ClientboundAddEntity, ClientboundSetEntityData, ClientboundSetEquipment,
        c_level_chunk_with_light::BlockEntity, c_set_equipment::EquipmentSlots,
    },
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
/// what the server sends. Checked against Paper (a chest's entry is no tag
/// at all in its chunk packet).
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
/// empty compound (Paper does the same).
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
/// signs are current (`signs_current`), the others from `kept` (the shadow
/// store's, by position in the chunk and kind) or else with empty NBT.
/// Sections whose palette holds no such state are skipped whole.
pub fn synthesized_block_entities(
    chunk: &Chunk,
    min_y: i32,
    signs_current: bool,
    mut kept: impl FnMut(ChunkBlockPos, BlockEntityKind) -> Option<azalea_protocol::simdnbt::owned::Nbt>,
) -> (Vec<BlockEntity>, ChunkDegraded) {
    let mut out = Vec::new();
    let mut d = ChunkDegraded {
        degraded: true,
        ..ChunkDegraded::default()
    };
    for (si, section) in chunk.sections.iter().enumerate() {
        let states = section.states();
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
            } else if let Some(data) = kept(pos, kind) {
                data
            } else {
                if !data_is_empty(kind) {
                    d.without_data += 1;
                }
                empty_nbt()
            };
            out.push(BlockEntity {
                packed_xz: (x << 4) | z,
                // network-safe: a 16-bit y as the protocol carries it
                y: y as i16,
                kind,
                data,
            });
        }
    }
    crate::encode::sort_block_entities(&mut out);
    (out, d)
}

/// Entity kinds whose spawn data matters (object data, owner, block state,
/// direction): sent with the data the model kept, or left out of the
/// degraded replay rather than sent wrong.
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
pub struct ModelEntity<'a> {
    pub id: azalea::core::entity_id::MinecraftEntityId,
    pub uuid: uuid::Uuid,
    pub kind: EntityKind,
    pub position: azalea::Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub velocity: azalea::Vec3,
    /// The spawn's object data, when the model kept it.
    pub data: Option<i32>,
    /// The entity's base state as the model has it.
    pub base: BaseState<'a>,
    /// What it wears and holds, as the shadow store kept it.
    pub equipment: &'a [(EquipmentSlot, ItemStack)],
    /// A hanging entity as the shadow store kept it.
    pub hanging: Option<&'a crate::shadow::Hanging>,
}

/// The part of an entity's metadata every kind has (1.21.4 `Entity`'s own
/// data, indexes 0 to 6), from the components Azalea keeps it in.
#[derive(Clone, Copy, Debug, Default)]
pub struct BaseState<'a> {
    pub on_fire: bool,
    pub shift_key_down: bool,
    pub sprinting: bool,
    pub swimming: bool,
    pub invisible: bool,
    pub glowing: bool,
    pub fall_flying: bool,
    pub custom_name: Option<&'a azalea::FormattedText>,
    pub custom_name_visible: bool,
    pub silent: bool,
    pub no_gravity: bool,
    pub pose: Pose,
}

impl BaseState<'_> {
    /// The metadata items that differ from a new entity's, as a server
    /// sends them when it pairs one (1.21.4 `SynchedEntityData`'s non-default
    /// values).
    pub fn items(&self) -> Vec<EntityDataItem> {
        let mut out = Vec::new();
        let mut item = |index, value| out.push(EntityDataItem { index, value });
        // 1.21.4 `Entity`'s shared flags (bit 2 is unused)
        let flags = u8::from(self.on_fire)
            | u8::from(self.shift_key_down) << 1
            | u8::from(self.sprinting) << 3
            | u8::from(self.swimming) << 4
            | u8::from(self.invisible) << 5
            | u8::from(self.glowing) << 6
            | u8::from(self.fall_flying) << 7;
        if flags != 0 {
            item(0, EntityDataValue::Byte(flags));
        }
        if let Some(name) = self.custom_name {
            item(
                2,
                EntityDataValue::OptionalFormattedText(Some(Box::new(name.clone()))),
            );
        }
        if self.custom_name_visible {
            item(3, EntityDataValue::Boolean(true));
        }
        if self.silent {
            item(4, EntityDataValue::Boolean(true));
        }
        if self.no_gravity {
            item(5, EntityDataValue::Boolean(true));
        }
        if self.pose != Pose::Standing {
            item(6, EntityDataValue::Pose(self.pose));
        }
        out
    }
}

/// The degraded entity's packets: its `AddEntity`, the metadata there is
/// for it and its equipment as one bundle, as Paper pairs an entity (the
/// direct join's bundle delimiters), or nothing for a kind left out.
pub fn entity_packets(
    e: &ModelEntity,
) -> Vec<azalea::protocol::packets::game::ClientboundGamePacket> {
    use azalea::protocol::packets::game::{ClientboundBundleDelimiter, ClientboundGamePacket as G};
    let Some(add) = add_entity(e) else {
        return Vec::new();
    };
    let mut out = vec![
        G::BundleDelimiter(ClientboundBundleDelimiter),
        G::AddEntity(add),
    ];
    // a hanging entity's own metadata is whole (kept from its spawn on);
    // any other entity gets the base items the model has
    let metadata = match e.hanging {
        Some(h) => h
            .metadata
            .iter()
            .map(|(index, value)| EntityDataItem {
                index: *index,
                value: value.clone(),
            })
            .collect(),
        None => e.base.items(),
    };
    if !metadata.is_empty() {
        out.push(G::SetEntityData(ClientboundSetEntityData {
            id: e.id,
            packed_items: EntityMetadataItems(metadata),
        }));
    }
    if !e.equipment.is_empty() {
        out.push(G::SetEquipment(ClientboundSetEquipment {
            entity_id: e.id,
            slots: EquipmentSlots {
                slots: e.equipment.to_vec(),
            },
        }));
    }
    out.push(G::BundleDelimiter(ClientboundBundleDelimiter));
    out
}

/// The degraded `AddEntity`, or `None` for a kind left out. A hanging
/// entity is sent as it was spawned (it doesn't move, and its spawn data is
/// its facing); without that it is left out. A kind whose spawn data
/// matters (a projectile, a falling block) is sent with the kept data and
/// left out without it.
pub fn add_entity(e: &ModelEntity) -> Option<ClientboundAddEntity> {
    if crate::shadow::is_hanging(e.kind) {
        return e
            .hanging
            .filter(|h| h.spawn.entity_type == e.kind)
            .map(|h| h.spawn.clone());
    }
    // spawned at its block position, which the model doesn't keep
    // a fishing hook without its owner spawned first is dropped by the
    // client, and replay order isn't spawn order
    if matches!(e.kind, EntityKind::LeashKnot | EntityKind::FishingBobber) {
        return None;
    }
    // other kinds' spawn data is a one-off (a warden emerging): never kept
    let data = if spawn_data_matters(e.kind) {
        e.data?
    } else {
        0
    };
    let y = crate::encode::pack_degrees(e.y_rot);
    Some(ClientboundAddEntity {
        id: e.id,
        uuid: e.uuid,
        entity_type: e.kind,
        position: e.position,
        x_rot: crate::encode::pack_degrees(e.x_rot),
        y_rot: y,
        y_head_rot: y,
        data,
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
        let (be, d) = synthesized_block_entities(&chunk, min_y, true, |_, _| None);
        let kinds: Vec<_> = be.iter().map(|b| (b.kind, b.packed_xz, b.y)).collect();
        assert_eq!(
            kinds,
            // in the replay's order (bottom up, as `chunk_packet`): the y is
            // signed, so the one below zero comes first
            [
                (BlockEntityKind::Campfire, (5 << 4) | 6, -60),
                (BlockEntityKind::Sign, (1 << 4) | 2, 70),
                (BlockEntityKind::Chest, (3 << 4) | 4, 70),
                (BlockEntityKind::Bed, (7 << 4) | 8, 70),
            ]
        );
        assert_eq!(be[1].data, text, "the sign from the store");
        assert_eq!(be[2].data, empty_nbt());
        assert_eq!(
            d,
            ChunkDegraded {
                degraded: true,
                without_data: 1,
                signs_blank: 0
            }
        );
        // signs not current: blank, counted
        let (_, d) = synthesized_block_entities(&chunk, min_y, false, |_, _| None);
        assert_eq!(d.signs_blank, 1);
        // the campfire's data kept by the shadow store: sent, not counted
        let (be, d) = synthesized_block_entities(&chunk, min_y, true, |pos, kind| {
            (pos == ChunkBlockPos { x: 5, y: -60, z: 6 } && kind == BlockEntityKind::Campfire)
                .then(|| text.clone())
        });
        assert_eq!(be[0].data, text);
        assert_eq!(d.without_data, 0);
    }

    /// An empty update tag goes as vanilla's no tag: one `TAG_End` byte
    /// (as Paper sends it).
    #[test]
    fn an_empty_tag_is_one_end_byte() {
        let mut v = Vec::new();
        azalea::buf::AzBuf::azalea_write(&empty_nbt(), &mut v).unwrap();
        assert_eq!(v, [0]);
    }

    fn model(kind: EntityKind) -> ModelEntity<'static> {
        ModelEntity {
            id: azalea::core::entity_id::MinecraftEntityId(3),
            uuid: uuid::Uuid::from_u128(3),
            kind,
            position: azalea::Vec3::new(1., 2., 3.),
            y_rot: 90.,
            x_rot: 0.,
            velocity: azalea::Vec3::ZERO,
            data: None,
            base: BaseState::default(),
            equipment: &[],
            hanging: None,
        }
    }

    /// A degraded entity came as a bare `AddEntity`: a burning, sneaking,
    /// named or invisible mob looked like a plain one, and nobody wore
    /// anything. The base metadata the model has and the kept equipment go
    /// into its bundle now, non-default values only.
    #[test]
    fn a_degraded_entity_shows_its_base_state_and_equipment() {
        use azalea::protocol::packets::game::ClientboundGamePacket as G;
        let name = azalea::FormattedText::from("Bob");
        let worn = [(
            EquipmentSlot::Head,
            ItemStack::new(azalea::registry::builtin::ItemKind::IronHelmet, 1),
        )];
        let zombie = ModelEntity {
            base: BaseState {
                on_fire: true,
                sprinting: true,
                glowing: true,
                custom_name: Some(&name),
                custom_name_visible: true,
                pose: Pose::Crouching,
                ..BaseState::default()
            },
            equipment: &worn,
            ..model(EntityKind::Zombie)
        };
        let packets = entity_packets(&zombie);
        let [
            G::BundleDelimiter(_),
            G::AddEntity(_),
            G::SetEntityData(data),
            G::SetEquipment(equipment),
            G::BundleDelimiter(_),
        ] = &packets[..]
        else {
            panic!("{packets:?}")
        };
        let items: Vec<_> = data
            .packed_items
            .0
            .iter()
            .map(|i| (i.index, &i.value))
            .collect();
        assert_eq!(
            items,
            [
                (0, &EntityDataValue::Byte(0x01 | 0x08 | 0x40)),
                (
                    2,
                    &EntityDataValue::OptionalFormattedText(Some(Box::new(name.clone())))
                ),
                (3, &EntityDataValue::Boolean(true)),
                (6, &EntityDataValue::Pose(Pose::Crouching)),
            ]
        );
        assert_eq!(equipment.entity_id, zombie.id);
        assert_eq!(equipment.slots.slots, worn);
        // every flag bit where 1.21.4 `Entity` has it
        let all = BaseState {
            on_fire: true,
            shift_key_down: true,
            sprinting: true,
            swimming: true,
            invisible: true,
            glowing: true,
            fall_flying: true,
            silent: true,
            no_gravity: true,
            ..BaseState::default()
        };
        let items = all.items();
        assert_eq!(items[0].value, EntityDataValue::Byte(0b1111_1011));
        assert_eq!(items.iter().map(|i| i.index).collect::<Vec<_>>(), [0, 4, 5]);
        // a plain entity: no metadata packet at all
        assert!(BaseState::default().items().is_empty());
    }

    /// Item frames and paintings were left out of the degraded replay (their
    /// facing is spawn data the model doesn't have). Kept by the shadow
    /// store, they come as the server spawned them, with their metadata.
    #[test]
    fn a_kept_hanging_entity_is_replayed_as_it_was_spawned() {
        use azalea::protocol::packets::game::ClientboundGamePacket as G;
        let hanging = crate::shadow::Hanging {
            spawn: ClientboundAddEntity {
                id: azalea::core::entity_id::MinecraftEntityId(3),
                uuid: uuid::Uuid::from_u128(3),
                entity_type: EntityKind::ItemFrame,
                position: azalea::Vec3::new(57., -59., 2.),
                x_rot: 0,
                y_rot: 0,
                y_head_rot: 0,
                data: 3,
                movement: Default::default(),
            },
            metadata: [(9u8, EntityDataValue::Int(2))].into(),
        };
        let frame = ModelEntity {
            hanging: Some(&hanging),
            // the model has the frame's centre, not its block
            position: azalea::Vec3::new(57.5, -58.5, 2.03125),
            ..model(EntityKind::ItemFrame)
        };
        let packets = entity_packets(&frame);
        let [
            G::BundleDelimiter(_),
            G::AddEntity(add),
            G::SetEntityData(data),
            G::BundleDelimiter(_),
        ] = &packets[..]
        else {
            panic!("{packets:?}")
        };
        assert_eq!(add, &hanging.spawn);
        assert_eq!(data.packed_items.0.len(), 1);
        // not kept (over the cap, or spawned as another kind): left out
        assert!(entity_packets(&model(EntityKind::ItemFrame)).is_empty());
        let painting = ModelEntity {
            hanging: Some(&hanging),
            ..model(EntityKind::Painting)
        };
        assert!(entity_packets(&painting).is_empty());
    }

    /// With the spawn data kept, projectiles (a pearl in a stasis chamber)
    /// and falling blocks replay with it; without it they are left out.
    #[test]
    fn kept_spawn_data_brings_projectiles_back() {
        let e = |kind, data| ModelEntity {
            data,
            ..model(kind)
        };
        let pearl = add_entity(&e(EntityKind::EnderPearl, Some(42))).unwrap();
        assert_eq!(
            (pearl.entity_type, pearl.data),
            (EntityKind::EnderPearl, 42)
        );
        assert_eq!(
            add_entity(&e(EntityKind::FallingBlock, Some(1)))
                .unwrap()
                .data,
            1
        );
        assert!(add_entity(&e(EntityKind::EnderPearl, None)).is_none());
        assert!(add_entity(&e(EntityKind::LeashKnot, Some(0))).is_none());
        assert_eq!(add_entity(&e(EntityKind::Cow, Some(0))).unwrap().data, 0);
        assert_eq!(add_entity(&e(EntityKind::Warden, Some(1))).unwrap().data, 0);
        assert!(add_entity(&e(EntityKind::FishingBobber, Some(7))).is_none());
        let packets = entity_packets(&e(EntityKind::EnderPearl, Some(42)));
        assert_eq!(packets.len(), 3, "bundle: delimiter, add, delimiter");
    }

    #[test]
    fn excluded_entity_kinds_are_left_out() {
        let e = model;
        for k in [
            EntityKind::ItemFrame,
            EntityKind::Painting,
            EntityKind::FallingBlock,
            EntityKind::Arrow,
            EntityKind::FishingBobber,
            EntityKind::LeashKnot,
            EntityKind::EnderPearl,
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

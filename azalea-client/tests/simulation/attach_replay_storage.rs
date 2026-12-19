//! With `ReplayStorage` on the client, the data Azalea's handlers drop is
//! kept:
//!
//! - block entities per chunk. A chunk packet replaces the set; an entry is
//!   removed only when the block's type changes.
//! - biome updates, applied to the chunk.
//! - entity spawn fields, metadata merged per index, equipment by slot,
//!   attributes by attribute, passengers, leash holder and head yaw.
//! - the tab list's chat session, listed flag, order and hat.
//!
//! Without the marker all of them stay empty.

use std::sync::Arc;

use azalea_auth::game_profile::GameProfile;
use azalea_block::BlockState;
use azalea_buf::AzBuf;
use azalea_client::{
    attach_hooks::{ReplayEntityState, ReplayStorage, ReplayTabExtras, TabExtras},
    test_utils::prelude::*,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    game_type::GameMode,
    position::{BlockPos, ChunkBlockPos, ChunkPos},
};
use azalea_entity::{
    EntityDataItem, EntityDataValue, EntityMetadataItems, indexing::EntityIdIndex,
};
use azalea_inventory::{ItemStack, components::EquipmentSlot};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundBlockEntityData, ClientboundBlockUpdate, ClientboundChunksBiomes,
        ClientboundPlayerInfoUpdate, ClientboundRotateHead, ClientboundSetEntityData,
        ClientboundSetEntityLink, ClientboundSetEquipment, ClientboundSetPassengers,
        ClientboundUpdateAttributes,
        c_chunks_biomes::ChunkBiomeData,
        c_level_chunk_with_light::BlockEntity,
        c_player_info_update::{ActionEnumSet, PlayerInfoEntry},
        c_set_equipment::EquipmentSlots,
        c_update_attributes::AttributeSnapshot,
        s_chat_session_update::{ProfilePublicKeyData, RemoteChatSessionData},
    },
};
use azalea_registry::{
    builtin::{Attribute, BlockEntityKind, BlockKind, EntityKind},
    data::Biome,
};
use azalea_world::palette::PalettedContainer;
use simdnbt::owned::{Nbt, NbtCompound, NbtTag};
use uuid::Uuid;

const SECTIONS: usize = (384 + 64) / 16;
const CHUNK: ChunkPos = ChunkPos { x: 0, z: 0 };
const SIGN: BlockPos = BlockPos { x: 3, y: 70, z: 5 };
const MOB: i32 = 77;
const OTHER: Uuid = Uuid::from_u128(0xabcd);

fn sign_nbt(text: &str) -> Nbt {
    Nbt::Some(simdnbt::owned::BaseNbt::new(
        "",
        NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.into()))]),
    ))
}

fn nbt_bytes(n: &Nbt) -> Vec<u8> {
    let mut v = Vec::new();
    n.azalea_write(&mut v).unwrap();
    v
}

fn chunk_with_sign(text: &str) -> azalea_protocol::packets::game::ClientboundLevelChunkWithLight {
    let mut c = make_basic_empty_chunk(CHUNK, SECTIONS);
    c.chunk_data.block_entities = vec![BlockEntity {
        packed_xz: ((SIGN.x as u8) << 4) | SIGN.z as u8,
        y: SIGN.y as i16,
        kind: BlockEntityKind::Sign,
        data: sign_nbt(text),
    }];
    c
}

fn chunk_sign(simulation: &Simulation) -> Option<Vec<u8>> {
    let chunk = simulation.chunk(CHUNK)?;
    let chunk = chunk.read();
    chunk
        .block_entities
        .get(&ChunkBlockPos::from(SIGN))
        .map(|e| e.nbt.to_vec())
}

fn entity_state(simulation: &mut Simulation, id: i32) -> Option<ReplayEntityState> {
    let e = simulation
        .app
        .world()
        .get::<EntityIdIndex>(simulation.entity)?
        .get_by_minecraft_entity(MinecraftEntityId(id))?;
    simulation.app.world().get::<ReplayEntityState>(e).cloned()
}

fn actions(add: bool) -> ActionEnumSet {
    ActionEnumSet {
        add_player: add,
        initialize_chat: true,
        update_game_mode: add,
        update_listed: true,
        update_latency: add,
        update_display_name: false,
        update_list_order: true,
        update_hat: true,
    }
}

fn session() -> RemoteChatSessionData {
    RemoteChatSessionData {
        session_id: Uuid::from_u128(5),
        profile_public_key: ProfilePublicKeyData {
            expires_at: 1,
            key: vec![1, 2, 3],
            key_signature: vec![4, 5],
        },
    }
}

/// Every packet whose data `ReplayStorage` keeps, in order.
fn feed(simulation: &mut Simulation) {
    simulation.receive_packet(chunk_with_sign("hello"));
    simulation.tick();
    let mut add = make_basic_add_entity(EntityKind::Zombie, MOB, (1.5, 70., 1.5));
    add.uuid = Uuid::from_u128(0x2000);
    add.y_head_rot = 12;
    add.data = 3;
    simulation.receive_packet(add);
    simulation.receive_packet(ClientboundSetEntityData {
        id: MinecraftEntityId(MOB),
        packed_items: EntityMetadataItems(vec![
            EntityDataItem {
                index: 0,
                value: EntityDataValue::Byte(1),
            },
            EntityDataItem {
                index: 1,
                value: EntityDataValue::Int(300),
            },
        ]),
    });
    simulation.receive_packet(ClientboundSetEntityData {
        id: MinecraftEntityId(MOB),
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 0,
            value: EntityDataValue::Byte(2),
        }]),
    });
    simulation.receive_packet(ClientboundSetEquipment {
        entity_id: MinecraftEntityId(MOB),
        slots: EquipmentSlots {
            slots: vec![(EquipmentSlot::Head, ItemStack::Empty)],
        },
    });
    simulation.receive_packet(ClientboundUpdateAttributes {
        entity_id: MinecraftEntityId(MOB),
        values: vec![AttributeSnapshot {
            attribute: Attribute::MaxHealth,
            base: 20.,
            modifiers: vec![],
        }],
    });
    simulation.receive_packet(ClientboundUpdateAttributes {
        entity_id: MinecraftEntityId(MOB),
        values: vec![AttributeSnapshot {
            attribute: Attribute::MaxHealth,
            base: 30.,
            modifiers: vec![],
        }],
    });
    simulation.receive_packet(ClientboundSetPassengers {
        vehicle: MinecraftEntityId(MOB),
        passengers: vec![MinecraftEntityId(5), MinecraftEntityId(6)],
    });
    simulation.receive_packet(ClientboundSetEntityLink {
        source_id: MinecraftEntityId(MOB),
        dest_id: MinecraftEntityId(9),
    });
    simulation.receive_packet(ClientboundRotateHead {
        entity_id: MinecraftEntityId(MOB),
        y_head_rot: 40,
    });
    simulation.receive_packet(ClientboundPlayerInfoUpdate {
        actions: actions(true),
        entries: vec![PlayerInfoEntry {
            profile: GameProfile::new(OTHER, "other".into()),
            chat_session: Some(session()),
            game_mode: GameMode::Survival,
            listed: true,
            latency: 10,
            display_name: None,
            list_order: 4,
            update_hat: true,
        }],
    });
    simulation.tick();
}

#[test]
fn without_the_marker_nothing_is_kept() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    feed(&mut simulation);
    simulation.receive_packet(ClientboundBlockEntityData {
        pos: SIGN,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt("x"),
    });
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), None);
    assert!(
        simulation
            .chunk(CHUNK)
            .unwrap()
            .read()
            .block_entities
            .is_empty()
    );
    assert!(entity_state(&mut simulation, MOB).is_none());
    assert!(!simulation.has_component::<ReplayTabExtras>());
}

#[test]
fn with_the_marker_replay_data_is_kept_and_merged() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    // tab extras are kept under KeepTabSessions
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert((ReplayStorage, azalea_client::attach_hooks::KeepTabSessions));
    feed(&mut simulation);

    assert_eq!(chunk_sign(&simulation), Some(nbt_bytes(&sign_nbt("hello"))));
    let s = entity_state(&mut simulation, MOB).expect("entity state");
    let spawn = s.spawn.expect("spawn fields");
    assert_eq!((spawn.y_head_rot, spawn.data), (12, 3));
    assert_eq!(s.head_yaw, Some(40));
    assert_eq!(
        s.metadata.get(&0),
        Some(&EntityDataValue::Byte(2)),
        "merged per index"
    );
    assert_eq!(s.metadata.get(&1), Some(&EntityDataValue::Int(300)));
    assert_eq!(s.equipment, vec![(EquipmentSlot::Head, ItemStack::Empty)]);
    assert_eq!(s.attributes.len(), 1);
    assert_eq!(s.attributes[0].base, 30.);
    assert_eq!(
        s.passengers,
        vec![MinecraftEntityId(5), MinecraftEntityId(6)]
    );
    assert_eq!(s.leash_holder, Some(MinecraftEntityId(9)));
    let extras = simulation.component::<ReplayTabExtras>();
    assert_eq!(
        extras.0.get(&OTHER),
        Some(&TabExtras {
            chat_session: Some(Arc::new(session())),
            listed: true,
            list_order: 4,
            show_hat: true,
        })
    );

    // an update without add keeps what it doesn't set
    simulation.receive_packet(ClientboundPlayerInfoUpdate {
        actions: ActionEnumSet {
            initialize_chat: false,
            update_hat: false,
            update_list_order: false,
            ..actions(false)
        },
        entries: vec![PlayerInfoEntry {
            profile: GameProfile::new(OTHER, "other".into()),
            listed: false,
            ..Default::default()
        }],
    });
    simulation.tick();
    let x = simulation.component::<ReplayTabExtras>().0[&OTHER].clone();
    assert!(!x.listed && x.show_hat && x.list_order == 4 && x.chat_session.is_some());
    // an update of the latency alone (most of them, for every player at
    // once) sets none of the extras, and doesn't touch them
    let extras_changed = |simulation: &Simulation| {
        let ticks = simulation.app.world().entity(entity);
        ticks.get_change_ticks::<ReplayTabExtras>().unwrap().changed
    };
    let before = extras_changed(&simulation);
    simulation.receive_packet(ClientboundPlayerInfoUpdate {
        actions: ActionEnumSet {
            add_player: false,
            initialize_chat: false,
            update_game_mode: false,
            update_listed: false,
            update_latency: true,
            update_display_name: false,
            update_list_order: false,
            update_hat: false,
        },
        entries: vec![PlayerInfoEntry {
            profile: GameProfile::new(OTHER, "other".into()),
            latency: 42,
            ..Default::default()
        }],
    });
    simulation.tick();
    assert_eq!(extras_changed(&simulation), before);
    assert_eq!(simulation.component::<ReplayTabExtras>().0[&OTHER], x);
    // removed with the player
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundPlayerInfoRemove {
            profile_ids: vec![OTHER],
        },
    );
    simulation.tick();
    assert!(simulation.component::<ReplayTabExtras>().0.is_empty());

    // the block appears (air to sign: a type change, the old entry goes),
    // then its block entity data
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::OakSign.into(),
    });
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), None);
    simulation.receive_packet(ClientboundBlockEntityData {
        pos: SIGN,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt("changed"),
    });
    simulation.tick();
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("changed")))
    );
    // another state of the same block keeps it
    let s0: BlockState = BlockKind::OakSign.into();
    let s1 = BlockState::try_from(u32::from(s0.id()) + 2).unwrap();
    assert_eq!(BlockKind::from(s1), BlockKind::OakSign);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: s1,
    });
    simulation.tick();
    assert!(chunk_sign(&simulation).is_some(), "same block type: kept");
    // another block type removes it
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::Stone.into(),
    });
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), None, "type changed: removed");
    // a full chunk packet replaces the set
    simulation.receive_packet(chunk_with_sign("again"));
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), Some(nbt_bytes(&sign_nbt("again"))));
}

#[test]
fn chunks_biomes_is_applied_with_the_marker() {
    // the short buffer below is logged
    let _lock = init_expecting_errors();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();

    let biome = Biome::from(3);
    let mut buffer = Vec::new();
    for _ in 0..SECTIONS {
        let mut c = PalettedContainer::<Biome>::new();
        for i in 0..64 {
            c.set_at_index(i, biome);
        }
        c.write(&mut buffer).unwrap();
    }
    simulation.receive_packet(ClientboundChunksBiomes {
        chunk_biome_data: vec![ChunkBiomeData {
            pos: CHUNK,
            buffer: buffer.clone(),
        }],
    });
    simulation.tick();
    let chunk = simulation.chunk(CHUNK).unwrap();
    for section in chunk.read().sections.iter() {
        assert_eq!(section.biomes.get_at_index(0), biome);
        assert_eq!(section.biomes.get_at_index(63), biome);
    }
    // a buffer cut short changes nothing
    let other = Biome::from(1);
    let mut cut = Vec::new();
    let mut c = PalettedContainer::<Biome>::new();
    c.set_at_index(0, other);
    c.write(&mut cut).unwrap();
    simulation.receive_packet(ClientboundChunksBiomes {
        chunk_biome_data: vec![ChunkBiomeData {
            pos: CHUNK,
            buffer: cut,
        }],
    });
    simulation.tick();
    assert_eq!(chunk.read().sections[0].biomes.get_at_index(0), biome);
    let _ = Arc::strong_count(&chunk);
}

#[test]
fn caps_unleash_seq_and_what_goes_with_its_owner() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    feed(&mut simulation);
    // NBT over 8 KiB: not kept, counted
    let before = azalea_client::attach_hooks::replay_storage_capped();
    let big = "x".repeat(9000);
    simulation.receive_packet(ClientboundBlockEntityData {
        pos: SIGN,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt(&big),
    });
    // 70 passengers: 64 kept, counted
    simulation.receive_packet(ClientboundSetPassengers {
        vehicle: MinecraftEntityId(MOB),
        passengers: (100..170).map(MinecraftEntityId).collect(),
    });
    // unleash: destination 0
    simulation.receive_packet(ClientboundSetEntityLink {
        source_id: MinecraftEntityId(MOB),
        dest_id: MinecraftEntityId(0),
    });
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), None);
    assert_eq!(
        azalea_client::attach_hooks::replay_storage_capped(),
        before + 2
    );
    let s = entity_state(&mut simulation, MOB).unwrap();
    assert_eq!(
        s.passengers.len(),
        azalea_client::attach_hooks::PASSENGERS_CAP
    );
    assert_eq!(s.leash_holder, None);
    // the entity's state goes with the entity
    let mob = simulation
        .app
        .world()
        .get::<EntityIdIndex>(entity)
        .unwrap()
        .get_by_minecraft_entity(MinecraftEntityId(MOB))
        .unwrap();
    simulation.receive_packet(azalea_protocol::packets::game::ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(MOB)],
    });
    simulation.tick();
    simulation.tick();
    assert!(
        simulation
            .app
            .world()
            .get::<ReplayEntityState>(mob)
            .is_none()
    );
    // the prediction sequence only goes up
    simulation.with_component_mut::<azalea_client::interact::BlockStatePredictionHandler>(|h| {
        h.set_seq_at_least(500);
        h.set_seq_at_least(10);
        assert_eq!(h.seq(), 500);
        assert_eq!(h.start_predicting(), 501);
    });
    // a disconnect takes the attach state off the client
    simulation.app.world_mut().entity_mut(entity).insert((
        azalea_entity::Frozen,
        azalea_client::attach_hooks::GameplayGate::default(),
        azalea_client::attach_hooks::AutoReplies::default(),
    ));
    simulation.disconnect();
    simulation.tick();
    for has in [
        simulation.has_component::<ReplayStorage>(),
        simulation.has_component::<ReplayTabExtras>(),
        simulation.has_component::<azalea_entity::Frozen>(),
        simulation.has_component::<azalea_client::attach_hooks::GameplayGate>(),
        simulation.has_component::<azalea_client::attach_hooks::AutoReplies>(),
    ] {
        assert!(!has);
    }
}

#[test]
fn block_entities_go_with_a_forgotten_chunk() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    simulation.receive_packet(chunk_with_sign("kept"));
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), Some(nbt_bytes(&sign_nbt("kept"))));
    let weak = Arc::downgrade(&simulation.chunk(CHUNK).unwrap());
    simulation
        .receive_packet(azalea_protocol::packets::game::ClientboundForgetLevelChunk { pos: CHUNK });
    simulation.tick();
    simulation.tick();
    assert!(simulation.chunk(CHUNK).is_none());
    assert!(
        weak.upgrade().is_none(),
        "the chunk, its block entities with it, is freed"
    );
    // the same chunk sent again without block entities has none
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    assert!(simulation.chunk(CHUNK).is_some());
    assert_eq!(chunk_sign(&simulation), None);
}

/// Block entity data is applied in its place among the block updates and
/// chunks of the same read batch, as vanilla handles them one by one: a
/// sign placed and given its text in one batch keeps the text, data after a
/// chunk packet updates the new chunk, data before one is replaced by it,
/// and data before a type change goes with the block.
#[test]
fn block_entity_data_is_applied_in_order_within_one_batch() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    let data = |text: &str| ClientboundBlockEntityData {
        pos: SIGN,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt(text),
    };
    let block = |kind: BlockKind| ClientboundBlockUpdate {
        pos: SIGN,
        block_state: kind.into(),
    };

    // placed and given its text in one batch
    simulation.receive_packet(block(BlockKind::OakSign));
    simulation.receive_packet(data("placed"));
    simulation.tick();
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("placed"))),
        "block update then its data in one batch"
    );

    // data, then another block type in one batch: the data goes with it
    simulation.receive_packet(data("doomed"));
    simulation.receive_packet(block(BlockKind::Stone));
    simulation.tick();
    assert_eq!(chunk_sign(&simulation), None, "data then type change");

    // a chunk packet, then data for it in one batch
    simulation.receive_packet(chunk_with_sign("from the chunk"));
    simulation.receive_packet(data("after the chunk"));
    simulation.tick();
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("after the chunk"))),
        "chunk then data in one batch"
    );

    // data, then a chunk packet in one batch: the chunk's set replaces it
    simulation.receive_packet(data("before the chunk"));
    simulation.receive_packet(chunk_with_sign("the chunk"));
    simulation.tick();
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("the chunk"))),
        "data then chunk in one batch"
    );

    // the queue is empty after the tick
    let queued = simulation.component::<azalea_client::block_update::QueuedServerBlockUpdates>();
    assert!(queued.list.is_empty() && queued.block_entities.is_empty());
}

/// A chunk packet replaces its chunk: block updates and block entity data
/// queued for that chunk before it in the same read batch are dropped
/// (vanilla applies them to the old chunk), and what stays queued for other
/// chunks keeps its order.
#[test]
fn a_chunk_packet_drops_what_was_queued_for_its_chunk_before_it() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    const OTHER_CHUNK: ChunkPos = ChunkPos { x: 1, z: 0 };
    const P2: BlockPos = BlockPos { x: 20, y: 70, z: 5 };
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.receive_packet(make_basic_empty_chunk(OTHER_CHUNK, SECTIONS));
    simulation.tick();
    let sign_state = simulation.get_block_state(SIGN);

    // in one batch: a block update in the chunk, data in the other chunk,
    // a type change there (which removes that data), then the chunk packet
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(ClientboundBlockEntityData {
        pos: P2,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt("other"),
    });
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: P2,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(chunk_with_sign("the chunk"));
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(SIGN),
        sign_state,
        "the update before the chunk packet is dropped"
    );
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("the chunk")))
    );
    assert_eq!(
        simulation.get_block_state(P2),
        Some(BlockKind::Stone.into()),
        "the other chunk's update stays"
    );
    let other = simulation.chunk(OTHER_CHUNK).unwrap();
    assert!(
        other
            .read()
            .block_entities
            .get(&ChunkBlockPos::from(P2))
            .is_none(),
        "the other chunk's data still comes before its type change"
    );

    // the same without the marker: the block update is dropped as well
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<ReplayStorage>();
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    assert_eq!(simulation.get_block_state(SIGN), sign_state);
}

fn batch_sim() -> Simulation {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    for x in 0..3 {
        simulation.receive_packet(make_basic_empty_chunk(ChunkPos { x, z: 0 }, SECTIONS));
    }
    simulation.tick();
    simulation
}

fn data_at(pos: BlockPos, text: &str) -> ClientboundBlockEntityData {
    ClientboundBlockEntityData {
        pos,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt(text),
    }
}

fn block_at(pos: BlockPos, kind: BlockKind) -> ClientboundBlockUpdate {
    ClientboundBlockUpdate {
        pos,
        block_state: kind.into(),
    }
}

fn stored(simulation: &Simulation, pos: BlockPos) -> Option<Vec<u8>> {
    let chunk = simulation.chunk(ChunkPos::from(pos))?;
    let chunk = chunk.read();
    chunk
        .block_entities
        .get(&ChunkBlockPos::from(pos))
        .map(|e| e.nbt.to_vec())
}

/// A dropped block update for a position with a pending prediction still
/// becomes the prediction's server state (vanilla's
/// setServerVerifiedBlockState runs on the old chunk), so the ack restores
/// it.
#[test]
fn a_dropped_block_update_still_updates_a_pending_prediction() {
    let _lock = init();
    let mut simulation = batch_sim();
    let mut seq = 0;
    simulation.with_component_mut::<azalea_client::interact::BlockStatePredictionHandler>(|h| {
        seq = h.start_predicting();
        h.retain_known_server_state(
            SIGN,
            BlockKind::Dirt.into(),
            azalea_core::position::Vec3::ZERO,
        );
    });
    simulation.receive_packet(block_at(SIGN, BlockKind::Stone));
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(SIGN),
        Some(BlockKind::Air.into())
    );
    simulation.receive_packet(azalea_protocol::packets::game::ClientboundBlockChangedAck { seq });
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(SIGN),
        Some(BlockKind::Stone.into()),
        "the ack restores the server state the dropped update set"
    );
}

/// The same chunk twice in one batch: what came before the second packet
/// goes, what came after it stays.
#[test]
fn the_same_chunk_twice_in_one_batch() {
    let _lock = init();
    let mut simulation = batch_sim();
    simulation.receive_packet(data_at(SIGN, "before"));
    simulation.receive_packet(chunk_with_sign("first"));
    simulation.receive_packet(data_at(SIGN, "between"));
    simulation.receive_packet(block_at(SIGN, BlockKind::Stone));
    simulation.receive_packet(chunk_with_sign("second"));
    simulation.receive_packet(data_at(SIGN, "after"));
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(SIGN),
        Some(BlockKind::Air.into())
    );
    assert_eq!(
        stored(&simulation, SIGN),
        Some(nbt_bytes(&sign_nbt("after")))
    );
}

/// Data and a block update for a chunk the client doesn't have are
/// ignored, and nothing waits for the chunk.
#[test]
fn data_for_an_unloaded_chunk_is_ignored() {
    let _lock = init();
    let mut simulation = batch_sim();
    const FAR: BlockPos = BlockPos {
        x: 3 * 16 + 2,
        y: 70,
        z: 2,
    };
    assert!(simulation.chunk(ChunkPos::from(FAR)).is_none());
    simulation.receive_packet(data_at(FAR, "nowhere"));
    simulation.receive_packet(block_at(FAR, BlockKind::OakSign));
    simulation.tick();
    let queued = simulation.component::<azalea_client::block_update::QueuedServerBlockUpdates>();
    assert!(queued.list.is_empty() && queued.block_entities.is_empty());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::from(FAR), SECTIONS));
    simulation.tick();
    assert!(simulation.chunk(ChunkPos::from(FAR)).is_some());
    assert_eq!(stored(&simulation, FAR), None);
    assert_eq!(simulation.get_block_state(FAR), Some(BlockKind::Air.into()));
}

/// Two chunk packets drop in one batch; data queued for a third chunk keeps
/// its place across both drops (before that chunk's type change, which
/// removes it).
#[test]
fn two_chunk_packets_drop_in_one_batch() {
    let _lock = init();
    let mut simulation = batch_sim();
    const P1: BlockPos = BlockPos { x: 2, y: 70, z: 2 };
    const P2: BlockPos = BlockPos { x: 18, y: 70, z: 2 };
    const P3: BlockPos = BlockPos { x: 34, y: 70, z: 2 };
    simulation.receive_packet(block_at(P1, BlockKind::Stone));
    simulation.receive_packet(block_at(P2, BlockKind::Stone));
    simulation.receive_packet(data_at(P3, "third"));
    simulation.receive_packet(block_at(P3, BlockKind::Stone));
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::from(P1), SECTIONS));
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::from(P2), SECTIONS));
    simulation.tick();
    assert_eq!(simulation.get_block_state(P1), Some(BlockKind::Air.into()));
    assert_eq!(simulation.get_block_state(P2), Some(BlockKind::Air.into()));
    assert_eq!(
        simulation.get_block_state(P3),
        Some(BlockKind::Stone.into())
    );
    assert_eq!(
        stored(&simulation, P3),
        None,
        "the data came before the type change"
    );
}

/// Block entity data queued before a Respawn into another world stays with
/// the old world, as vanilla applies it to the old level. The new world's
/// chunk at the same position keeps its own sign text.
///
/// A Respawn into the same world keeps the queue. Azalea empties the client's
/// chunk ring on any Respawn, so data for a chunk it no longer has is ignored
/// either way. chunk_before_respawn tests the same-world case for block
/// updates.
///
/// The chunk at the same position also drops what was queued for it, so this
/// test passes without the world tag too. Block entity data is applied
/// through the client's chunk ring, which a Respawn or Login empties, so only
/// that chunk path can reach it.
#[test]
fn block_entity_data_before_a_respawn_stays_with_its_world() {
    use azalea_registry::{DataRegistry, data::DimensionKind, identifier::Identifier};
    let _lock = init();
    let data = |text: &str| ClientboundBlockEntityData {
        pos: SIGN,
        block_entity_type: BlockEntityKind::Sign,
        tag: sign_nbt(text),
    };
    let start = || {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        simulation.receive_packet(default_login_packet());
        simulation.tick();
        let entity = simulation.entity;
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(ReplayStorage);
        simulation.receive_packet(
            azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
        );
        simulation.receive_packet(chunk_with_sign("old world"));
        simulation.tick();
        simulation
    };

    // another world: the old data doesn't land on the new world's chunk
    let mut simulation = start();
    simulation.receive_packet(data("queued in the old world"));
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("azalea:other"),
    ));
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    simulation.receive_packet(chunk_with_sign("new world"));
    simulation.tick();
    simulation.tick();
    assert_eq!(
        chunk_sign(&simulation),
        Some(nbt_bytes(&sign_nbt("new world")))
    );
}

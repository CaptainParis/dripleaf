use azalea_chat::FormattedText;
use azalea_client::{
    interact::BlockStatePredictionHandler,
    inventory::equipment_effects::LastEquipmentItems,
    mining::{MineBlockPos, Mining, StartMiningBlockEvent},
    movement::LastSentInput,
    test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    Attributes, EntityDataItem, EntityDataValue, EntityMetadataItems, LookDirection, Physics,
    inventory::Inventory, metadata::Sprinting,
};
use azalea_physics::client_movement::ClientMovementState;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, Packet,
        game::{
            ClientboundBlockUpdate, ClientboundOpenScreen, ClientboundPlayerPosition,
            ClientboundRespawn, ClientboundSetEntityData, ServerboundContainerClose,
            ServerboundPlayerInput,
        },
    },
};
use azalea_registry::{
    DataRegistry,
    builtin::{BlockKind, MenuKind},
    data::DimensionKind,
    identifier::Identifier,
};

const OVERWORLD: &str = "minecraft:overworld";
const NETHER: &str = "minecraft:the_nether";

fn respawn(dimension: &str, data_to_keep: u8) -> ClientboundRespawn {
    ClientboundRespawn {
        data_to_keep,
        ..make_basic_respawn_packet(DimensionKind::new_raw(0), Identifier::new(dimension))
    }
}

/// A player in the overworld that sprints (the flag from the server, which
/// puts the speed modifier on), with a base speed that the server changed, a
/// velocity and a rotation.
fn sprinting_player() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    simulation.receive_packet(ClientboundSetEntityData {
        id: simulation.minecraft_entity_id(),
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 0,
            // Entity.FLAG_SPRINTING
            value: EntityDataValue::Byte(0x08),
        }]),
    });
    simulation.update();
    simulation.with_component_mut::<Attributes>(|attributes| {
        attributes.movement_speed.base = 0.2;
    });
    simulation.with_component_mut::<Physics>(|physics| physics.velocity = Vec3::new(0.1, 0., 0.3));
    simulation.with_component_mut::<LookDirection>(|look| *look = LookDirection::new(40., 10.));
    simulation.with_component_mut::<ClientMovementState>(|state| {
        state.was_sprinting = true;
        state.was_shift_key_down = true;
        state.position_remainder = 7;
        state.trying_to_sprint = true;
    });
    assert!(*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));
    (simulation, sent_packets)
}

fn has_sprint_modifier(simulation: &Simulation) -> bool {
    let speed = simulation.component::<Attributes>().movement_speed;
    speed.calculate() > speed.base
}

// 1.21.4 handleRespawn without KEEP_ALL_DATA (a death): a new LocalPlayer
// with default entity data, the old one's base attribute values and none of
// its modifiers, facing -180. The attributes were reset to their defaults,
// and the entity data was kept.
#[test]
fn a_respawn_that_keeps_nothing_starts_a_new_player() {
    let _lock = init();
    let (mut simulation, _sent_packets) = sprinting_player();

    simulation.receive_packet(respawn(OVERWORLD, 0));
    simulation.update();

    assert!(!*simulation.component::<Sprinting>());
    assert!(!has_sprint_modifier(&simulation));
    assert_eq!(
        simulation.component::<Attributes>().movement_speed.base,
        0.2
    );
    assert_eq!(simulation.component::<Physics>().velocity, Vec3::ZERO);
    assert_eq!(
        simulation.component::<LookDirection>(),
        LookDirection::new(-180., 0.)
    );
    let state = simulation.component::<ClientMovementState>();
    assert!(!state.was_sprinting && !state.was_shift_key_down && !state.trying_to_sprint);
    assert_eq!(state.position_remainder, 0);
}

// KEEP_ENTITY_DATA (0x02) keeps the entity data, the velocity, the rotation
// and what the server knows of the sprint and sneak keys; and
// KEEP_ATTRIBUTE_MODIFIERS (0x01) keeps the modifiers. A change of dimension
// sends both.
#[test]
fn a_respawn_keeps_what_its_flags_say() {
    let _lock = init();

    let (mut simulation, _sent_packets) = sprinting_player();
    simulation.receive_packet(respawn(NETHER, 0x01 | 0x02));
    simulation.update();
    assert!(*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));
    assert_eq!(
        simulation.component::<Attributes>().movement_speed.base,
        0.2
    );
    assert_eq!(
        simulation.component::<Physics>().velocity,
        Vec3::new(0.1, 0., 0.3)
    );
    assert_eq!(
        simulation.component::<LookDirection>(),
        LookDirection::new(40., 10.)
    );
    let state = simulation.component::<ClientMovementState>();
    assert!(state.was_sprinting && state.was_shift_key_down);
    // the rest is the new player's
    assert!(!state.trying_to_sprint);
    assert_eq!(state.position_remainder, 0);

    // each flag on its own
    let (mut simulation, _sent_packets) = sprinting_player();
    simulation.receive_packet(respawn(OVERWORLD, 0x01));
    simulation.update();
    assert!(!*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));

    let (mut simulation, _sent_packets) = sprinting_player();
    simulation.receive_packet(respawn(OVERWORLD, 0x02));
    simulation.update();
    assert!(*simulation.component::<Sprinting>());
    assert!(!has_sprint_modifier(&simulation));
}

// the new player has sent nothing and holds nothing open: 1.21.4
// handleRespawn closes an open container (`closeContainer`, which tells the
// server), and the new LocalPlayer has no last sent input. Nothing is mined.
#[test]
fn a_respawn_ends_what_the_old_player_was_doing() {
    let _lock = init();
    let (mut simulation, sent_packets) = sprinting_player();

    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let floor = BlockPos::new(0, 2, 0);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: floor,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: floor.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    simulation.write_message(StartMiningBlockEvent {
        entity: simulation.entity,
        position: floor,
        force: true,
    });
    simulation.tick();
    assert!(simulation.has_component::<Mining>());
    assert!(simulation.has_component::<LastEquipmentItems>());

    simulation.receive_packet(ClientboundOpenScreen {
        container_id: 5,
        menu_type: MenuKind::Generic9x3,
        title: FormattedText::default(),
    });
    simulation.update();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(LastSentInput(ServerboundPlayerInput {
            forward: true,
            ..Default::default()
        }));
    sent_packets.clear();

    simulation.receive_packet(respawn(OVERWORLD, 0));
    simulation.update();

    sent_packets.expect("ContainerClose", |p| {
        p == &ServerboundContainerClose { container_id: 5 }.into_variant()
    });
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(inventory.id, 0);
        assert!(inventory.container_menu.is_none());
    });
    assert!(!simulation.has_component::<Mining>());
    assert_eq!(simulation.component::<MineBlockPos>().0, None);
    assert!(!simulation.has_component::<LastSentInput>());
    assert!(!simulation.has_component::<LastEquipmentItems>());
}

// 1.21.4 keeps the block predictions in the ClientLevel: another dimension
// is a new level with a new handler (sequence 0, nothing pending), and a
// respawn in the same dimension keeps the level and its handler.
#[test]
fn block_predictions_start_over_in_another_dimension() {
    let _lock = init();
    let (mut simulation, _sent_packets) = sprinting_player();
    simulation.with_component_mut::<BlockStatePredictionHandler>(|handler| {
        handler.start_predicting();
        handler.start_predicting();
    });

    simulation.receive_packet(respawn(OVERWORLD, 0));
    simulation.update();
    simulation.with_component(|handler: &BlockStatePredictionHandler| {
        assert_eq!(handler.seq(), 2);
    });

    simulation.receive_packet(respawn(NETHER, 0x03));
    simulation.update();
    simulation.with_component(|handler: &BlockStatePredictionHandler| {
        assert_eq!(handler.seq(), 0);
    });
}

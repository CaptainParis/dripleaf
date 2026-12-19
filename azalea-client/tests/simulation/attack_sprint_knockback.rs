use azalea_client::{
    ClientMovementState, SprintDirection, StartSprintEvent, attack::AttackEvent,
    test_utils::prelude::*,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::{
    Attributes, LookDirection, Position, attributes::sprinting_modifier_id,
    indexing::EntityIdIndex, metadata::Sprinting,
};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundBlockUpdate, ClientboundPlayerPosition, ServerboundGamePacket,
            s_interact::ActionType, s_player_command,
        },
    },
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use bevy_ecs::entity::Entity;

const PLAYER: i32 = 5;
const ZOMBIE: i32 = 6;
const BOAT: i32 = 7;

/// A client sprinting north along a stone floor, with a player, a zombie and
/// a boat known to it, and its attack cooldown full.
fn sprinting_client() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);

    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 1), (384 + 64) / 16));
    for z in 0..32 {
        simulation.receive_packet(ClientboundBlockUpdate {
            pos: BlockPos::new(0, 119, z),
            block_state: BlockKind::Stone.into(),
        });
    }
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: Vec3::new(0.5, 120., 0.5),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.receive_packet(make_basic_add_entity(
        EntityKind::Player,
        PLAYER,
        (8.5, 120., 8.5),
    ));
    simulation.receive_packet(make_basic_add_entity(
        EntityKind::Zombie,
        ZOMBIE,
        (9.5, 120., 9.5),
    ));
    simulation.receive_packet(make_basic_add_entity(
        EntityKind::OakBoat,
        BOAT,
        (10.5, 120., 10.5),
    ));
    simulation.tick();

    simulation.write_message(StartSprintEvent {
        entity: simulation.entity,
        direction: SprintDirection::Forward,
    });
    // long enough for the attack cooldown (5 ticks) and a steady speed
    for _ in 0..12 {
        simulation.tick();
    }
    assert!(*simulation.component::<Sprinting>());
    sent_packets.clear();
    (simulation, sent_packets)
}

fn target(simulation: &Simulation, id: i32) -> Entity {
    simulation
        .app
        .world()
        .get::<EntityIdIndex>(simulation.entity)
        .and_then(|index| index.get_by_minecraft_entity(MinecraftEntityId(id)))
        .expect("the entity was added")
}

fn z(simulation: &Simulation) -> f64 {
    simulation.component::<Position>().z
}

fn has_sprint_modifier(simulation: &Simulation) -> bool {
    // the sprint modifier is the only one on the speed: 0.1 * 1.3 with it
    let mut attributes = simulation.component::<Attributes>();
    attributes
        .movement_speed
        .remove(sprinting_modifier_id())
        .is_some()
}

/// The sprint key is released (forward stays down, so the sprint goes on),
/// then the client attacks `id`. Returns how far the attack tick moved it,
/// relative to the tick before.
fn attack_after_releasing_sprint(
    simulation: &mut Simulation,
    sent_packets: &SentPackets,
    id: i32,
) -> f64 {
    simulation.with_component_mut::<ClientMovementState>(|state| state.trying_to_sprint = false);
    let before = z(simulation);
    simulation.tick();
    let steady = z(simulation) - before;
    assert!(
        *simulation.component::<Sprinting>(),
        "forward keeps the sprint"
    );
    sent_packets.clear();

    let entity = simulation.entity;
    let target = target(simulation, id);
    simulation.write_message(AttackEvent { entity, target });
    let before = z(simulation);
    simulation.tick();
    (z(simulation) - before) / steady
}

fn expect_attack_packets(sent_packets: &SentPackets, id: i32) {
    sent_packets.expect("Interact (attack)", |p| {
        matches!(
            p,
            ServerboundGamePacket::Interact(p)
            if p.entity_id == MinecraftEntityId(id) && matches!(p.action, ActionType::Attack)
        )
    });
    sent_packets.expect("Swing", |p| matches!(p, ServerboundGamePacket::Swing(_)));
}

/// A sprint hit on another player is predicted by the client
/// (`RemotePlayer.hurtClient`): it slows the attacker to 0.6 of its speed
/// before this tick's movement, and stops the sprint together with its speed
/// modifier. The attack packets come before the tick's movement packets.
#[test]
fn a_sprint_hit_on_a_player_slows_and_stops_the_sprint() {
    // the other player has no tab list entry, which is warned about
    let _lock = init_expecting_errors();
    let (mut simulation, sent_packets) = sprinting_client();

    let moved = attack_after_releasing_sprint(&mut simulation, &sent_packets, PLAYER);

    assert!(
        moved < 0.9,
        "the attack tick moved {moved} of a steady tick"
    );
    assert!(!*simulation.component::<Sprinting>());
    assert!(!has_sprint_modifier(&simulation));

    expect_attack_packets(&sent_packets, PLAYER);
    sent_packets.expect("PlayerCommand StopSprinting", |p| {
        matches!(
            p,
            ServerboundGamePacket::PlayerCommand(p)
            if matches!(p.action, s_player_command::Action::StopSprinting)
        )
    });
    sent_packets.expect("MovePlayerPos", |p| {
        matches!(p, ServerboundGamePacket::MovePlayerPos(_))
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();
}

/// A vanilla client doesn't predict a hit on a mob (`Entity.hurtClient` is
/// false), so the attacker keeps its speed and its sprint.
#[test]
fn a_sprint_hit_on_a_mob_changes_nothing_about_the_attacker() {
    // the other player has no tab list entry, which is warned about
    let _lock = init_expecting_errors();
    let (mut simulation, sent_packets) = sprinting_client();

    let moved = attack_after_releasing_sprint(&mut simulation, &sent_packets, ZOMBIE);

    assert!(
        (moved - 1.).abs() < 0.01,
        "the attack tick moved {moved} of a steady tick"
    );
    assert!(*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));

    expect_attack_packets(&sent_packets, ZOMBIE);
    sent_packets.expect("MovePlayerPos", |p| {
        matches!(p, ServerboundGamePacket::MovePlayerPos(_))
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();
}

/// Boats and minecarts are hurt on the client (`VehicleEntity.hurtClient`).
#[test]
fn a_sprint_hit_on_a_boat_slows_the_attacker() {
    // the other player has no tab list entry, which is warned about
    let _lock = init_expecting_errors();
    let (mut simulation, sent_packets) = sprinting_client();

    let moved = attack_after_releasing_sprint(&mut simulation, &sent_packets, BOAT);

    assert!(
        moved < 0.9,
        "the attack tick moved {moved} of a steady tick"
    );
    assert!(!*simulation.component::<Sprinting>());
    assert!(!has_sprint_modifier(&simulation));
}

/// With the sprint key held, the sprint that the hit stopped starts again in
/// the same tick (`LocalPlayer.aiStep` runs after the attack), so the server
/// isn't told about it, as with a vanilla client.
#[test]
fn a_held_sprint_key_resprints_in_the_tick_of_the_hit() {
    // the other player has no tab list entry, which is warned about
    let _lock = init_expecting_errors();
    let (mut simulation, sent_packets) = sprinting_client();

    let entity = simulation.entity;
    let target = target(&simulation, PLAYER);
    simulation.write_message(AttackEvent { entity, target });
    simulation.tick();

    assert!(*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));
    expect_attack_packets(&sent_packets, PLAYER);
    sent_packets.expect("MovePlayerPos", |p| {
        matches!(p, ServerboundGamePacket::MovePlayerPos(_))
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();
}

/// The server's entity data for our own player sets the sprint flag, as on a
/// vanilla client, and the sprint speed modifier follows it: a client that
/// the server stopped doesn't keep walking at sprint speed, and one that it
/// started doesn't sprint at walking speed.
#[test]
fn the_sprint_modifier_follows_a_sprint_flag_from_the_server() {
    use azalea_entity::{EntityDataItem, EntityDataValue, EntityMetadataItems};
    use azalea_protocol::packets::game::ClientboundSetEntityData;

    let _lock = init_expecting_errors();
    let (mut simulation, _sent_packets) = sprinting_client();
    // release every key, so that the client's own rules don't sprint again
    simulation.with_component_mut::<ClientMovementState>(|state| {
        state.trying_to_sprint = false;
        state.move_direction = Default::default();
    });
    let own_id = simulation.minecraft_entity_id();
    let shared_flags = |flags: u8| ClientboundSetEntityData {
        id: own_id,
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 0,
            value: EntityDataValue::Byte(flags),
        }]),
    };
    const SPRINTING: u8 = 0x08;

    simulation.receive_packet(shared_flags(0));
    simulation.update();
    assert!(!*simulation.component::<Sprinting>());
    assert!(!has_sprint_modifier(&simulation));

    simulation.receive_packet(shared_flags(SPRINTING));
    simulation.update();
    assert!(*simulation.component::<Sprinting>());
    assert!(has_sprint_modifier(&simulation));
}

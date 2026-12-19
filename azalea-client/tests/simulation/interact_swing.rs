use azalea_client::{
    interact::{EntityInteractEvent, StartUseItemEvent},
    test_utils::prelude::*,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::{LookDirection, indexing::EntityIdIndex};
use azalea_inventory::ItemStack;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundBlockUpdate, ClientboundContainerSetSlot, ClientboundPlayerPosition,
            ServerboundGamePacket,
            s_interact::{ActionType, InteractionHand},
        },
    },
};
use azalea_registry::builtin::{BlockKind, EntityKind, ItemKind};

/// The block the player stands on, and looks down at.
const FLOOR: BlockPos = BlockPos::new(0, 2, 0);

fn simulation_on(floor: BlockKind) -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();

    simulation.receive_packet(ClientboundBlockUpdate {
        pos: FLOOR,
        block_state: floor.into(),
    });
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: FLOOR.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    simulation.with_component_mut::<LookDirection>(|look| look.update_x_rot(90.));
    for _ in 0..3 {
        simulation.tick();
    }
    sent_packets.clear();
    (simulation, sent_packets)
}

/// What a click sent, without the movement packets and the end of the tick.
#[derive(Debug, PartialEq)]
enum Sent {
    UseItemOn(InteractionHand),
    InteractAt(InteractionHand),
    Interact(InteractionHand),
    Swing(InteractionHand),
}

fn tick_for_clicks(simulation: &mut Simulation, sent_packets: &SentPackets) -> Vec<Sent> {
    simulation.tick();
    let mut sent = Vec::new();
    while let Some(packet) = sent_packets.next() {
        sent.push(match packet {
            ServerboundGamePacket::UseItemOn(p) => Sent::UseItemOn(p.hand),
            ServerboundGamePacket::Swing(p) => Sent::Swing(p.hand),
            ServerboundGamePacket::Interact(p) => match p.action {
                ActionType::InteractAt { hand, .. } => Sent::InteractAt(hand),
                ActionType::Interact { hand } => Sent::Interact(hand),
                ActionType::Attack => panic!("nothing attacks here"),
            },
            _ => continue,
        });
    }
    sent
}

fn right_click(simulation: &mut Simulation, hand: InteractionHand) {
    simulation.write_message(StartUseItemEvent {
        entity: simulation.entity,
        hand,
        force_block: None,
    });
}

fn hold(simulation: &mut Simulation, item_stack: ItemStack) {
    simulation.receive_packet(ClientboundContainerSetSlot {
        container_id: 0,
        state_id: 1,
        slot: 36,
        item_stack,
    });
    simulation.tick();
}

// 1.21.4 Minecraft.startUseItem swings after a click whose result on the
// client is a success: ChestBlock.useWithoutItem is one. No swing was sent
// for any click before.
#[test]
fn opening_a_chest_swings_the_arm() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on(BlockKind::Chest);

    right_click(&mut simulation, InteractionHand::MainHand);
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [
            Sent::UseItemOn(InteractionHand::MainHand),
            Sent::Swing(InteractionHand::MainHand)
        ]
    );

    // a block answers the main hand only
    right_click(&mut simulation, InteractionHand::OffHand);
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [Sent::UseItemOn(InteractionHand::OffHand)]
    );
}

// a click that does nothing (PASS) has no swing; placing a block
// (BlockItem.useOn) has one
#[test]
fn placing_a_block_swings_the_arm_and_an_empty_click_does_not() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on(BlockKind::Stone);

    right_click(&mut simulation, InteractionHand::MainHand);
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [Sent::UseItemOn(InteractionHand::MainHand)]
    );

    // an item that isn't a block
    hold(&mut simulation, ItemStack::new(ItemKind::Stick, 1));
    sent_packets.clear();
    right_click(&mut simulation, InteractionHand::MainHand);
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [Sent::UseItemOn(InteractionHand::MainHand)]
    );

    // the clicked face is the top of the floor, where the player stands:
    // there's air for the block to go
    hold(&mut simulation, ItemStack::new(ItemKind::Cobblestone, 1));
    sent_packets.clear();
    right_click(&mut simulation, InteractionHand::MainHand);
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [
            Sent::UseItemOn(InteractionHand::MainHand),
            Sent::Swing(InteractionHand::MainHand)
        ]
    );
}

// 1.21.4 Minecraft.startUseItem clicks with one hand at a time, and
// `interactAt`, `interact` and the swing all name that hand. The hand was
// always the main one before. AbstractBoat.interact is a success on the
// client; a zombie's is a pass.
#[test]
fn an_entity_click_uses_its_hand_and_swings_for_a_boat() {
    let _lock = init_expecting_errors();
    let (mut simulation, sent_packets) = simulation_on(BlockKind::Stone);

    simulation.receive_packet(make_basic_add_entity(
        EntityKind::OakBoat,
        7,
        Vec3::new(2.5, 3., 0.5),
    ));
    let mut zombie = make_basic_add_entity(EntityKind::Zombie, 8, Vec3::new(0.5, 3., 2.5));
    zombie.uuid = uuid::Uuid::from_u128(5678);
    simulation.receive_packet(zombie);
    simulation.tick();
    sent_packets.clear();

    let ecs_entity = |simulation: &Simulation, id| {
        simulation
            .app
            .world()
            .get::<EntityIdIndex>(simulation.entity)
            .and_then(|index| index.get_by_minecraft_entity(MinecraftEntityId(id)))
            .expect("the entity was added")
    };
    let boat = ecs_entity(&simulation, 7);
    let zombie = ecs_entity(&simulation, 8);

    for hand in [InteractionHand::OffHand, InteractionHand::MainHand] {
        simulation.trigger(EntityInteractEvent {
            client: simulation.entity,
            target: boat,
            location: None,
            hand,
        });
        assert_eq!(
            tick_for_clicks(&mut simulation, &sent_packets),
            [
                Sent::InteractAt(hand),
                Sent::Interact(hand),
                Sent::Swing(hand)
            ]
        );
    }

    simulation.trigger(EntityInteractEvent {
        client: simulation.entity,
        target: zombie,
        location: None,
        hand: InteractionHand::MainHand,
    });
    assert_eq!(
        tick_for_clicks(&mut simulation, &sent_packets),
        [
            Sent::InteractAt(InteractionHand::MainHand),
            Sent::Interact(InteractionHand::MainHand)
        ]
    );
}

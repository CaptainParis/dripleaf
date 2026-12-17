use azalea_client::test_utils::prelude::*;
use azalea_core::{attribute_modifier_operation::AttributeModifierOperation, position::ChunkPos};
use azalea_entity::{Attributes, attributes::sprinting_modifier};
use azalea_inventory::components::AttributeModifier;
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundUpdateAttributes, c_update_attributes::AttributeSnapshot},
};
use azalea_registry::{builtin::Attribute, identifier::Identifier};

#[test]
fn update_attributes_applies_to_the_attributes_component() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let entity_id = simulation.minecraft_entity_id();
    simulation.with_component_mut::<Attributes>(|a| {
        a.movement_speed.insert(sprinting_modifier());
    });
    simulation.receive_packet(ClientboundUpdateAttributes {
        entity_id,
        values: vec![
            AttributeSnapshot {
                attribute: Attribute::StepHeight,
                base: 1.0,
                modifiers: vec![],
            },
            AttributeSnapshot {
                attribute: Attribute::MovementSpeed,
                base: 0.5,
                modifiers: vec![AttributeModifier {
                    id: Identifier::new("test_speed"),
                    amount: 0.25,
                    operation: AttributeModifierOperation::AddValue,
                }],
            },
            AttributeSnapshot {
                attribute: Attribute::MaxHealth,
                base: 20.0,
                modifiers: vec![],
            },
        ],
    });
    simulation.tick();
    let (step_base, step_value, speed_base, speed_value) =
        simulation.query_self::<&Attributes, _>(|a| {
            (
                a.step_height.base,
                a.step_height.calculate(),
                a.movement_speed.base,
                a.movement_speed.calculate(),
            )
        });
    assert_eq!(step_base, 1.0);
    assert_eq!(step_value, 1.0);
    assert_eq!(speed_base, 0.5);
    assert_eq!(speed_value, 0.75);

    simulation.receive_packet(ClientboundUpdateAttributes {
        entity_id,
        values: vec![AttributeSnapshot {
            attribute: Attribute::MovementSpeed,
            base: 0.5,
            modifiers: vec![],
        }],
    });
    simulation.tick();
    let (step_value, speed_value) = simulation.query_self::<&Attributes, _>(|a| {
        (a.step_height.calculate(), a.movement_speed.calculate())
    });
    assert_eq!(step_value, 1.0);
    assert_eq!(speed_value, 0.5);
}

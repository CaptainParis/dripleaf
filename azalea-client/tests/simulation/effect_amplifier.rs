//! An effect's amplifier from the network is clamped to 0..255, as
//! vanilla 1.21.4's `MobEffectInstance` constructor (`Mth.clamp(amplifier, 0,
//! 255)`), before anything adds one to it. Unclamped,
//! `AttributeTemplate::create`'s `amplifier + 1` overflowed (a panic in debug,
//! a wrap in release) and so did the haste and mining sums.

use azalea_block::BlockState;
use azalea_client::test_utils::prelude::*;
use azalea_core::position::ChunkPos;
use azalea_entity::{
    ActiveEffects, Attributes, FluidOnEyes, MobEffectData, Physics, mining::get_mine_progress,
};
use azalea_inventory::ItemStack;
use azalea_protocol::packets::{ConnectionProtocol, game::ClientboundUpdateMobEffect};
use azalea_registry::builtin::{BlockKind, MobEffect};

/// What the bot reads from an effect at `amplifier`: the movement speed
/// (Speed), the stored levels and the mining progress on stone with an empty
/// hand (Haste).
fn with_amplifier(amplifier: i32) -> (f64, Option<i32>, Option<i32>, f32) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let entity_id = simulation.minecraft_entity_id();
    for mob_effect in [MobEffect::Speed, MobEffect::Haste] {
        simulation.receive_packet(ClientboundUpdateMobEffect {
            entity_id,
            mob_effect,
            data: MobEffectData {
                amplifier,
                duration: 200,
                ..Default::default()
            },
        });
    }
    simulation.tick();
    simulation.query_self::<(&Attributes, &ActiveEffects, &Physics, &FluidOnEyes), _>(
        |(a, e, p, f)| {
            let stone = BlockState::from(BlockKind::Stone);
            (
                a.movement_speed.calculate(),
                e.get_level(MobEffect::Speed),
                e.get_level(MobEffect::Haste),
                get_mine_progress(stone.to_trait(), &ItemStack::Empty, f, p, a, e),
            )
        },
    )
}

#[test]
fn an_effect_amplifier_is_clamped_to_vanilla_s_range() {
    let top = with_amplifier(255);
    assert_eq!(top.1, Some(255));
    for a in [i32::MAX, i32::MAX - 1, 256] {
        assert_eq!(with_amplifier(a), top, "amplifier {a} reads as 255");
    }
    let bottom = with_amplifier(0);
    for a in [-1, i32::MIN] {
        assert_eq!(with_amplifier(a), bottom, "amplifier {a} reads as 0");
    }
}

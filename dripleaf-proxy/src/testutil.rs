//! Packets for the unit tests.

use azalea::{
    core::{
        entity_id::MinecraftEntityId,
        game_type::{GameMode, OptionalGameType},
    },
    protocol::packets::{common::CommonPlayerSpawnInfo, game::ClientboundLogin},
    registry::{DataRegistry, data::DimensionKind, identifier::Identifier},
};

pub fn common(dim: &str, mode: GameMode) -> CommonPlayerSpawnInfo {
    CommonPlayerSpawnInfo {
        dimension_type: DimensionKind::new_raw(0),
        dimension: Identifier::new(dim),
        seed: 7,
        game_type: mode,
        previous_game_type: OptionalGameType(None),
        is_debug: false,
        is_flat: false,
        last_death_location: None,
        portal_cooldown: 0,
        sea_level: 63,
    }
}

pub fn login() -> ClientboundLogin {
    ClientboundLogin {
        player_id: MinecraftEntityId(42),
        hardcore: false,
        levels: vec![Identifier::new("minecraft:overworld")],
        max_players: 20,
        chunk_radius: 10,
        simulation_distance: 10,
        reduced_debug_info: false,
        show_death_screen: true,
        do_limited_crafting: false,
        common: common("minecraft:overworld", GameMode::Survival),
        enforces_secure_chat: true,
    }
}

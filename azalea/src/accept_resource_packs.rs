use azalea_client::{
    InConfigState,
    chunks::handle_chunk_batch_finished_event,
    client_information::send_client_information,
    inventory::InventorySystems,
    packet::{
        config::SendConfigPacketEvent,
        death_event_on_0_health,
        game::{ResourcePackEvent, SendGamePacketEvent},
    },
    respawn::perform_respawn,
};
use azalea_protocol::{
    common::resource_pack::ResourcePackAction,
    packets::{config, game::ServerboundResourcePack},
};
use bevy_app::Update;
use bevy_ecs::prelude::*;

use crate::app::{App, Plugin};

/// A plugin that makes it so bots automatically accept resource packs.
#[derive(Clone, Default)]
pub struct AcceptResourcePacksPlugin;
impl Plugin for AcceptResourcePacksPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            accept_resource_pack
                .before(perform_respawn)
                .after(death_event_on_0_health)
                .after(handle_chunk_batch_finished_event)
                .after(InventorySystems)
                .after(send_client_information),
        );
    }
}

/// What a vanilla client reports for a pack it takes, in order: accepted
/// when the pack is pushed, downloaded once it has the file, and loaded
/// after the reload that applies it (`ServerPackManager`).
const ACCEPTED_PACK_REPORTS: [ResourcePackAction; 3] = [
    ResourcePackAction::Accepted,
    ResourcePackAction::Downloaded,
    ResourcePackAction::SuccessfullyLoaded,
];

fn accept_resource_pack(
    mut events: MessageReader<ResourcePackEvent>,
    mut commands: Commands,
    query_in_config_state: Query<Has<InConfigState>>,
) {
    for event in events.read() {
        let Ok(in_config_state) = query_in_config_state.get(event.entity) else {
            continue;
        };

        let id = event.id;
        for action in ACCEPTED_PACK_REPORTS {
            if in_config_state {
                commands.trigger(SendConfigPacketEvent::new(
                    event.entity,
                    config::ServerboundResourcePack { id, action },
                ));
            } else {
                commands.trigger(SendGamePacketEvent::new(
                    event.entity,
                    ServerboundResourcePack { id, action },
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use azalea_protocol::packets::{config::ServerboundConfigPacket, game::ServerboundGamePacket};
    use bevy_ecs::system::RunSystemOnce;
    use parking_lot::Mutex;
    use uuid::Uuid;

    use super::*;

    /// The actions reported for `id`, by the state they were sent in.
    #[derive(Clone, Default)]
    struct Reports {
        game: Arc<Mutex<Vec<ResourcePackAction>>>,
        config: Arc<Mutex<Vec<ResourcePackAction>>>,
    }

    fn world_that_records(id: Uuid) -> (World, Reports) {
        let mut world = World::new();
        world.init_resource::<Messages<ResourcePackEvent>>();
        let reports = Reports::default();
        let game = reports.game.clone();
        world.add_observer(move |sent: On<SendGamePacketEvent>| {
            if let ServerboundGamePacket::ResourcePack(p) = &sent.packet {
                assert_eq!(p.id, id);
                game.lock().push(p.action);
            }
        });
        let config = reports.config.clone();
        world.add_observer(move |sent: On<SendConfigPacketEvent>| {
            if let ServerboundConfigPacket::ResourcePack(p) = &sent.packet {
                assert_eq!(p.id, id);
                config.lock().push(p.action);
            }
        });
        (world, reports)
    }

    fn push_pack(world: &mut World, entity: Entity, id: Uuid) {
        world.write_message(ResourcePackEvent {
            entity,
            id,
            url: "https://example.invalid/pack.zip".to_owned(),
            hash: String::new(),
            required: true,
            prompt: None,
        });
        world.run_system_once(accept_resource_pack).unwrap();
        world.flush();
    }

    /// Vanilla reports the download between accepting a pack and loading it.
    /// Only the last of the three is terminal: the server's configuration
    /// goes on after it, not before.
    #[test]
    fn a_pack_is_accepted_downloaded_and_then_loaded() {
        let id = Uuid::from_u128(7);
        let vanillas = [
            ResourcePackAction::Accepted,
            ResourcePackAction::Downloaded,
            ResourcePackAction::SuccessfullyLoaded,
        ];

        let (mut world, reports) = world_that_records(id);
        let in_game = world.spawn_empty().id();
        push_pack(&mut world, in_game, id);
        assert_eq!(*reports.game.lock(), vanillas);
        assert_eq!(*reports.config.lock(), []);

        let (mut world, reports) = world_that_records(id);
        let in_config = world.spawn(InConfigState).id();
        push_pack(&mut world, in_config, id);
        assert_eq!(*reports.config.lock(), vanillas);
        assert_eq!(*reports.game.lock(), []);

        let terminal: Vec<bool> = vanillas.iter().map(|a| a.is_terminal()).collect();
        assert_eq!(terminal, [false, false, true]);
    }
}

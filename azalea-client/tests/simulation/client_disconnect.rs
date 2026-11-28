use azalea_client::test_utils::prelude::*;
use azalea_protocol::packets::ConnectionProtocol;
use azalea_world::WorldName;

#[test]
fn test_client_disconnect() {
    let _lock = init();

    let mut simulation = Simulation::new(ConnectionProtocol::Game);

    simulation.disconnect();
    simulation.tick();

    // make sure we're disconnected
    let is_connected = simulation.has_component::<WorldName>();
    assert!(!is_connected);

    // tick again to make sure nothing goes wrong
    simulation.tick();
}

/// A disconnect removes the chat chain's state and the command tree. If the
/// same entity kept its old `SecureChatState` after a reconnect, its first
/// signed message would break the chain.
#[test]
fn a_disconnect_removes_the_chat_state_and_the_command_tree() {
    use std::sync::Arc;

    use azalea_client::secure_chat::{CommandTree, SecureChatState};
    use azalea_protocol::packets::game::ClientboundCommands;
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let e = simulation.entity;
    simulation.app.world_mut().entity_mut(e).insert((
        SecureChatState::default(),
        CommandTree(Arc::new(ClientboundCommands {
            entries: Vec::new(),
            root_index: 0,
        })),
    ));
    simulation.tick();
    assert!(simulation.has_component::<SecureChatState>());
    simulation.disconnect();
    simulation.tick();
    assert!(
        !simulation.has_component::<SecureChatState>(),
        "the chain state outlived the connection"
    );
    assert!(
        !simulation.has_component::<CommandTree>(),
        "the command tree outlived the connection"
    );
}

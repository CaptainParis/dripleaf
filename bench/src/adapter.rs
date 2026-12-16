//! Adapter for the azalea API (upstream azalea on Minecraft 26.4, and Dripleaf
//! on Minecraft 1.21.4).
//!
//! Reconnect: azalea has built-in auto-reconnect (`reconnect_after`), which its
//! docs point to. This uses it with a 1 second delay.

use std::{net::SocketAddr, sync::Mutex, time::Duration};

use azalea::{
    prelude::*,
    protocol::packets::game::ClientboundGamePacket,
    swarm::prelude::*,
};

use crate::SHARED;

pub const API: &str = "azalea 0.16";

#[derive(Clone, Component, Default)]
pub struct State {
    name: String,
}

#[derive(Clone, Resource, Default)]
pub struct SwarmState;

static LAST: Mutex<Option<Client>> = Mutex::new(None);

pub fn run(names: Vec<String>, server: SocketAddr, join_delay: Duration, reconnect_delay: Duration) {
    #[cfg(feature = "proxy")]
    let plugins = crate::proxy::setup(&names);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let mut b = SwarmBuilder::new()
            .set_handler(handle)
            .set_swarm_handler(swarm_handle)
            .join_delay(join_delay)
            .reconnect_after(reconnect_delay);
        #[cfg(feature = "proxy")]
        {
            b = b.add_plugins(crate::proxy::record_events);
            for plugin in plugins {
                b = b.add_plugins(plugin);
            }
        }
        for name in names {
            b = b.add_account_with_state(Account::offline(&name), State { name });
        }
        let exit = b.start(server.to_string().as_str()).await;
        SHARED.notes.lock().unwrap().push(format!("swarm ended: {exit:?}"));
    });
}

async fn handle(bot: Client, event: Event, state: State) -> eyre::Result<()> {
    match event {
        // joined: the game's login packet, the same signal in both builds
        Event::Packet(p) => match *p {
            ClientboundGamePacket::LevelChunkWithLight(_) => SHARED.on_chunk(),
            ClientboundGamePacket::Login(_) => {
                SHARED.on_login(&state.name);
                *LAST.lock().unwrap() = Some(bot);
            }
            _ => {}
        },
        Event::Disconnect(_) => {
            SHARED.on_disconnect(&state.name);
        }
        _ => {}
    }
    Ok(())
}

async fn swarm_handle(_swarm: Swarm, _event: SwarmEvent, _: SwarmState) -> eyre::Result<()> {
    Ok(())
}

/// Chunks alive in the shared world, and entries in its chunk map (an entry
/// whose chunk was freed is a dead weak reference).
pub fn chunk_stats() -> Option<(usize, usize)> {
    let bot = LAST.lock().unwrap().clone()?;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let world = bot.world().ok()?;
        let w = world.read();
        let positions = w.chunks.chunks();
        let alive = positions.iter().filter(|p| w.chunks.get(p).is_some()).count();
        Some((alive, positions.len()))
    }));
    r.ok().flatten()
}

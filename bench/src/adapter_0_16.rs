//! Adapter for the azalea 0.16 API (upstream at the fork point, Minecraft
//! 26.2, and Dripleaf, Minecraft 1.21.4).
//!
//! Reconnect: 0.16 has built-in auto-reconnect (`reconnect_after`), which is
//! what its docs point to, so this uses it with the same delay the 0.11
//! adapter waits before it rejoins.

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

#[cfg(not(feature = "proxy"))]
pub fn run(names: Vec<String>, server: SocketAddr, join_delay: Duration, reconnect_delay: Duration) {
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
        for name in names {
            b = b.add_account_with_state(Account::offline(&name), State { name });
        }
        let exit = b.start(server.to_string().as_str()).await;
        SHARED.notes.lock().unwrap().push(format!("swarm ended: {exit:?}"));
    });
}

/// With the passthrough proxy: the proxy keeps one plugin per app, so every
/// bot gets a swarm (an app) of its own, each on its own thread of one shared
/// Tokio runtime. Same handler, join spacing and reconnect delay as above.
#[cfg(feature = "proxy")]
pub fn run(names: Vec<String>, server: SocketAddr, join_delay: Duration, reconnect_delay: Duration) {
    let plugins = crate::proxy::setup(&names);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut threads = Vec::new();
    for (i, (name, plugin)) in names.into_iter().zip(plugins).enumerate() {
        let rth = rt.handle().clone();
        threads.push(
            std::thread::Builder::new()
                .name(format!("bot-{name}"))
                .spawn(move || {
                    std::thread::sleep(join_delay * i as u32);
                    rth.block_on(async move {
                        let b = SwarmBuilder::new()
                            .set_handler(handle)
                            .set_swarm_handler(swarm_handle)
                            .reconnect_after(reconnect_delay)
                            .add_plugins(plugin)
                            .add_account_with_state(Account::offline(&name), State { name: name.clone() });
                        let exit = b.start(server.to_string().as_str()).await;
                        SHARED.notes.lock().unwrap().push(format!("swarm of {name} ended: {exit:?}"));
                    });
                })
                .unwrap(),
        );
    }
    for t in threads {
        let _ = t.join();
    }
}

async fn handle(bot: Client, event: Event, state: State) -> eyre::Result<()> {
    match event {
        // joined: the game's login packet, seen the same way by every build
        // (0.11 sends no Event::Login after a rejoin, as it reuses the entity)
        Event::Packet(p) => match *p {
            ClientboundGamePacket::LevelChunkWithLight(_) => SHARED.on_chunk(),
            ClientboundGamePacket::Login(_) => {
                SHARED.on_login(&state.name);
                #[cfg(feature = "proxy")]
                crate::proxy::session(&state.name, true);
                *LAST.lock().unwrap() = Some(bot);
            }
            _ => {}
        },
        Event::Disconnect(_) => {
            SHARED.on_disconnect(&state.name);
            #[cfg(feature = "proxy")]
            crate::proxy::session(&state.name, false);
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

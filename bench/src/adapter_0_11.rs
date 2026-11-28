//! Adapter for the azalea 0.11 API (Minecraft 1.21.4 upstream).
//!
//! Reconnect: 0.11 has no built-in auto-reconnect. Its docs show the way:
//! on `SwarmEvent::Disconnect`, wait, then `Swarm::add_with_opts`. That is
//! what this does (with the retrying variant, so a refused join is retried).

use std::{net::SocketAddr, sync::Mutex, time::Duration};

use azalea::{
    prelude::*,
    protocol::packets::game::ClientboundGamePacket,
    swarm::prelude::*,
};

use crate::SHARED;

pub const API: &str = "azalea 0.11";

#[derive(Clone, Component, Default)]
pub struct State {
    name: String,
}

#[derive(Clone, Resource, Default)]
pub struct SwarmState;

static LAST: Mutex<Option<Client>> = Mutex::new(None);
static RECONNECT_DELAY: Mutex<Duration> = Mutex::new(Duration::from_secs(1));

pub fn run(names: Vec<String>, server: SocketAddr, join_delay: Duration, reconnect_delay: Duration) {
    *RECONNECT_DELAY.lock().unwrap() = reconnect_delay;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let mut b = SwarmBuilder::new()
            .set_handler(handle)
            .set_swarm_handler(swarm_handle)
            .join_delay(join_delay);
        for name in names {
            b = b.add_account_with_state(Account::offline(&name), State { name });
        }
        let r = b.start(server.to_string().as_str()).await;
        #[allow(irrefutable_let_patterns)]
        if let Err(e) = r {
            SHARED.notes.lock().unwrap().push(format!("swarm ended: {e}"));
        }
    });
}

async fn handle(bot: Client, event: Event, state: State) -> anyhow::Result<()> {
    match event {
        // joined: the game's login packet, seen the same way by every build
        // (0.11 sends no Event::Login after a rejoin, as it reuses the entity)
        Event::Packet(p) => match *p {
            ClientboundGamePacket::LevelChunkWithLight(_) => SHARED.on_chunk(),
            ClientboundGamePacket::Login(_) => {
                SHARED.on_login(&state.name);
                *LAST.lock().unwrap() = Some(bot);
            }
            _ => {}
        },
        Event::Disconnect(_) => SHARED.on_disconnect(&state.name),
        _ => {}
    }
    Ok(())
}

async fn swarm_handle(mut swarm: Swarm, event: SwarmEvent, _: SwarmState) -> anyhow::Result<()> {
    if std::env::var_os("BENCH_DEBUG").is_some() {
        eprintln!("[adapter] swarm event {}", match &event {
            SwarmEvent::Init => "init",
            SwarmEvent::Login => "login",
            SwarmEvent::Disconnect(..) => "disconnect",
            _ => "other",
        });
    }
    if let SwarmEvent::Disconnect(account, join_opts) = event {
        let delay = *RECONNECT_DELAY.lock().unwrap();
        tokio::time::sleep(delay).await;
        let name = account.username.clone();
        swarm
            .add_and_retry_forever_with_opts(&account, State { name }, &join_opts)
            .await;
    }
    Ok(())
}

/// Chunks alive in the shared world, and entries in its chunk map (dead
/// entries are weak references whose chunk was freed).
pub fn chunk_stats() -> Option<(usize, usize)> {
    let bot = LAST.lock().unwrap().clone()?;
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let world = bot.world();
        let w = world.read();
        let alive = w.chunks.map.values().filter(|c| c.strong_count() > 0).count();
        (alive, w.chunks.map.len())
    }));
    r.ok()
}

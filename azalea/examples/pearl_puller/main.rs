//! A bot that pulls ender pearls out of stasis chambers when their owners
//! ask, so they teleport back. See `README.md` in this directory.
//!
//! Run with `cargo run --example pearl_puller -- [config.json]`.

mod api;
mod combat;
mod config;
mod detect;
mod pull;
mod registry;
mod request;

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use azalea::{
    BlockPos,
    client_chat::ChatPacket,
    core::entity_id::MinecraftEntityId,
    prelude::*,
    protocol::packets::game::ClientboundGamePacket,
    registry::builtin::{BlockKind, EntityKind},
};
use combat::{Combat, NoCombat};
use config::Config;
use detect::{Tracker, find_trapdoor, is_pull_trapdoor, single_owner};
use parking_lot::Mutex;
use pull::Outcome;
use registry::{Chamber, NEAR_DISTANCE, Registry};
use request::{Command, Job, Queue, Refusal, Replies, request_pull, whitelisted};
use serde_json::{Value, json};
use tokio::{sync::oneshot, time::Instant};
use uuid::Uuid;

/// The longest one job may take, walking there and back included.
const JOB_DEADLINE: Duration = Duration::from_secs(90);

#[derive(Default)]
struct Inner {
    tick: u64,
    tracker: Tracker,
    registry: Registry,
    queue: Queue,
    replies: Replies,
    busy: bool,
    /// Whose job is running.
    running: Option<Uuid>,
    home: Option<BlockPos>,
    /// API callers waiting for their job's outcome.
    waiters: HashMap<Uuid, oneshot::Sender<Outcome>>,
    last_failure: HashMap<Uuid, &'static str>,
    api_started: bool,
}

#[derive(Clone, Component)]
struct State {
    cfg: Arc<Config>,
    inner: Arc<Mutex<Inner>>,
    server: Arc<Mutex<pull::ServerView>>,
    /// Plug a combat module in here; the default never interferes.
    combat: Arc<dyn Combat>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            cfg: Default::default(),
            inner: Default::default(),
            server: Default::default(),
            combat: Arc::new(NoCombat),
        }
    }
}

#[tokio::main]
async fn main() -> AppExit {
    let cfg = Config::load(std::env::args().nth(1).as_deref()).unwrap_or_else(|e| {
        eprintln!("bad config: {e}");
        std::process::exit(1);
    });
    let inner = Inner {
        registry: Registry::load(cfg.chambers_file.clone()).unwrap_or_else(|e| {
            eprintln!("can't read {}: {e}", cfg.chambers_file.display());
            std::process::exit(1);
        }),
        queue: Queue::new(cfg.queue_cap, cfg.cooldown_s * 20),
        replies: Replies::new(cfg.cooldown_s * 20),
        home: cfg.home,
        ..Default::default()
    };
    let (account, server) = (Account::offline(&cfg.account), cfg.server.clone());
    let state = State {
        cfg: Arc::new(cfg),
        inner: Arc::new(Mutex::new(inner)),
        server: Default::default(),
        combat: Arc::new(NoCombat),
    };
    ClientBuilder::new()
        .set_handler(handle)
        .set_state(state)
        .start(account, server.as_str())
        .await
}

async fn handle(bot: Client, event: Event, state: State) -> eyre::Result<()> {
    match event {
        Event::Init => start_api(&bot, &state),
        Event::Spawn => {
            let mut inner = state.inner.lock();
            if inner.home.is_none() {
                inner.home = bot.position().ok().map(BlockPos::from);
            }
        }
        Event::Disconnect(_) => {
            state.server.lock().reset();
            state.inner.lock().tracker.clear();
        }
        Event::Packet(packet) => on_packet(&bot, &state, &packet),
        Event::Tick => on_tick(&bot, &state),
        Event::Chat(chat) => on_chat(&bot, &state, &chat),
        _ => {}
    }
    Ok(())
}

/// The UUID of the player with this entity id, if we can see them.
fn player_uuid(bot: &Client, id: i32) -> Option<Uuid> {
    let entity = bot.entity_by_minecraft_id(MinecraftEntityId(id)).ok()??;
    (entity.kind().ok()? == EntityKind::Player).then(|| entity.uuid().ok())?
}

fn on_packet(bot: &Client, state: &State, packet: &ClientboundGamePacket) {
    if let ClientboundGamePacket::DamageEvent(p) = packet
        && bot.entity().minecraft_id().ok() == Some(p.entity_id)
    {
        state.server.lock().hit = true;
    }
    let new_world = state.server.lock().on_packet(packet);
    let mut inner = state.inner.lock();
    if new_world {
        inner.tracker.clear();
    }
    let tick = inner.tick;
    match packet {
        ClientboundGamePacket::AddEntity(p) if p.entity_type == EntityKind::EnderPearl => {
            let known = inner
                .registry
                .chambers
                .iter()
                .find(|c| c.pearl_uuid == p.uuid)
                .map(|c| c.owner);
            if !inner
                .tracker
                .add(p.id.0, p.uuid, p.data, known, tick, |id| {
                    player_uuid(bot, id)
                })
            {
                println!("tracking too many pearls, ignoring {}", p.uuid);
            }
            inner.registry.pearl_seen(p.uuid);
        }
        ClientboundGamePacket::RemoveEntities(p) => {
            let near = |c: &Chamber| {
                bot.position()
                    .is_ok_and(|me| me.distance_to(c.trapdoor.center()) <= NEAR_DISTANCE)
            };
            for id in &p.entity_ids {
                if let Some(pearl) = inner.tracker.remove(id.0) {
                    inner.registry.pearl_removed(pearl.uuid, tick, near);
                }
            }
        }
        _ => {}
    }
}

fn on_tick(bot: &Client, state: &State) {
    let mut inner = state.inner.lock();
    inner.tick += 1;
    let tick = inner.tick;
    inner
        .tracker
        .resolve_owners(tick, |id| player_uuid(bot, id));
    for (id, pearl_uuid) in inner.tracker.take_settled(tick) {
        settle(bot, &mut inner, id, pearl_uuid);
    }

    if tick.is_multiple_of(20) {
        let world = bot.world().ok();
        let trapdoor_ok = |pos: BlockPos| {
            let state = world.as_ref()?.read().get_block_state(pos)?;
            Some(is_pull_trapdoor(BlockKind::from(state)))
        };
        let online = bot.tab_list().unwrap_or_default();
        let owner_online = |u: Uuid| online.contains_key(&u);
        for c in inner.registry.sweep(tick, trapdoor_ok, owner_online) {
            println!("forgot chamber at {} (owner {})", c.trapdoor, c.owner);
        }
        if let Err(e) = inner.registry.save_if_dirty() {
            eprintln!("couldn't save chambers: {e}");
        }
    }

    if !inner.busy
        && let Some(job) = inner.queue.pop()
    {
        inner.busy = true;
        inner.running = Some(job.uuid);
        tokio::spawn(run_job(bot.clone(), state.clone(), job));
    }
}

/// A pearl has been around long enough: see if it's parked in a chamber.
fn settle(bot: &Client, inner: &mut Inner, id: i32, pearl_uuid: Uuid) {
    let Some(pos) = bot
        .entity_by_uuid(pearl_uuid)
        .and_then(|e| e.position().ok())
    else {
        return;
    };
    let pos = BlockPos::from(pos);
    let Ok(world) = bot.world() else { return };
    let trapdoor = {
        let world = world.read();
        find_trapdoor(pos, |p| {
            world
                .get_block_state(p)
                .is_some_and(|s| is_pull_trapdoor(BlockKind::from(s)))
        })
    };
    let Some(trapdoor) = trapdoor else { return };
    inner.tracker.set_trapdoor(id, trapdoor);
    match single_owner(&inner.tracker.owners_at(trapdoor)) {
        Some(owner) => {
            let seen_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            inner.registry.upsert(Chamber {
                pos,
                trapdoor,
                owner,
                pearl_uuid,
                label: None,
                seen_at,
                removed_at: None,
            });
        }
        None => {
            if inner.registry.remove_trapdoor(trapdoor).is_some() {
                println!(
                    "chamber at {trapdoor} has pearls with mixed or unknown owners, ignoring it"
                );
            }
        }
    }
}

fn on_chat(bot: &Client, state: &State, chat: &ChatPacket) {
    // whispers only: in public chat, nickname plugins can make anyone look
    // like anyone
    if !chat.is_whisper() {
        return;
    }
    let (Some(name), content) = chat.split_sender_and_content() else {
        return;
    };
    let Some(cmd) = request::parse(&content) else {
        return;
    };
    // unknown and non-whitelisted senders get no reply at all
    let Some(uuid) = bot.player_uuid_by_username(&name).ok().flatten() else {
        return;
    };
    if uuid == bot.uuid()
        || chat.sender_uuid().is_some_and(|u| u != uuid)
        || !whitelisted(&state.cfg.whitelist, uuid)
    {
        return;
    }

    let from = bot.position().map(BlockPos::from).unwrap_or_default();
    let mut inner = state.inner.lock();
    let tick = inner.tick;
    let answer = match cmd {
        Command::Label(label) => match inner.registry.set_label(uuid, &label) {
            true => format!("your newest chamber is now called {label}"),
            false => "you don't have a chamber here".to_owned(),
        },
        Command::Forget(label) => match inner.registry.forget(uuid, label.as_deref(), from) {
            Some(c) => format!("forgot your chamber at {}", c.trapdoor),
            None => "I don't know a chamber of yours with that name".to_owned(),
        },
        Command::Pull(label) => {
            let inner = &mut *inner;
            let player = (uuid, name.clone());
            match request_pull(
                &inner.registry,
                &mut inner.queue,
                player,
                label.as_deref(),
                from,
                tick,
            ) {
                Ok(1) if !inner.busy => "on my way".to_owned(),
                Ok(n) => format!("queued, you're number {n}"),
                Err(refusal) => refusal.to_string(),
            }
        }
    };
    if inner.replies.may_reply(uuid, tick) {
        bot.chat(format!("/msg {name} {answer}"));
    }
}

/// Pulled means the server removed the pearl next to us and its owner
/// stayed online: the chamber is empty. Every other outcome keeps it (an
/// owner who left took the pearl with them; the registry's sweep sees the
/// same thing). A pearl that never showed up can be dropped with `forget`.
fn record_outcome(registry: &mut Registry, trapdoor: BlockPos, outcome: Outcome) {
    if outcome == Outcome::Pulled {
        registry.remove_trapdoor(trapdoor);
    }
}

/// Start the HTTP API once, if it's enabled.
fn start_api(bot: &Client, state: &State) {
    let api = &state.cfg.api;
    if !api.enabled || std::mem::replace(&mut state.inner.lock().api_started, true) {
        return;
    }
    let auth = Arc::new(api::Auth {
        users: api.users.clone(),
        whitelist: state.cfg.whitelist.clone(),
        lockout: Default::default(),
    });
    let timeouts = Arc::new(api::Timeouts {
        read: Duration::from_secs(10),
        per_job: JOB_DEADLINE,
    });
    let backend = Arc::new(BotApi {
        bot: bot.clone(),
        state: state.clone(),
    });
    let bind = api.bind.clone();
    tokio::spawn(async move {
        if let Err(e) = api::serve(&bind, auth, backend, timeouts).await {
            eprintln!("the API stopped: {e}");
        }
    });
}

/// The API's view of the bot: the same queue and checks as a whisper.
struct BotApi {
    bot: Client,
    state: State,
}

impl api::Backend for BotApi {
    fn uuid_of(&self, name: &str) -> Option<Uuid> {
        self.bot.player_uuid_by_username(name).ok().flatten()
    }

    fn status(&self, player: Uuid) -> Value {
        let inner = self.state.inner.lock();
        json!({
            "connected": self.bot.logged_in(),
            "in_queue": inner.queue.contains(player) || inner.running == Some(player),
            "queue_len": inner.queue.len(),
            "last_failure": inner.last_failure.get(&player),
        })
    }

    fn chambers(&self, player: Uuid) -> Value {
        let inner = self.state.inner.lock();
        let mine: Vec<_> = inner
            .registry
            .chambers
            .iter()
            .filter(|c| c.owner == player)
            .collect();
        json!(mine)
    }

    fn pull(
        &self,
        player: Uuid,
        label: Option<String>,
    ) -> Result<(usize, oneshot::Receiver<Outcome>), Refusal> {
        let tab_list = self.bot.tab_list().unwrap_or_default();
        let name = tab_list
            .get(&player)
            .ok_or(Refusal::NotOnline)?
            .profile
            .name
            .clone();
        let from = self.bot.position().map(BlockPos::from).unwrap_or_default();
        let mut inner = self.state.inner.lock();
        let inner = &mut *inner;
        let place = request_pull(
            &inner.registry,
            &mut inner.queue,
            (player, name),
            label.as_deref(),
            from,
            inner.tick,
        )?;
        let (tx, rx) = oneshot::channel();
        inner.waiters.insert(player, tx);
        Ok((place + usize::from(inner.busy), rx))
    }
}

/// Clears `busy` however the job ends, panics included (an API caller still
/// waiting then gets an error instead of hanging).
struct BusyGuard(Arc<Mutex<Inner>>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut inner = self.0.lock();
        inner.busy = false;
        if let Some(player) = inner.running.take() {
            inner.waiters.remove(&player);
        }
    }
}

async fn run_job(bot: Client, state: State, job: Job) {
    let _busy = BusyGuard(state.inner.clone());
    // one deadline for the walk there, the clicking and the walk home
    let deadline = Instant::now() + JOB_DEADLINE;
    println!("pulling for {} at {}", job.player, job.trapdoor);
    let opts = pull::PullOpts {
        reach: state.cfg.reach,
        max_clicks: state.cfg.max_clicks,
        verify_ticks: state.cfg.verify_ticks,
    };
    let combat = &*state.combat;
    let outcome = pull::run(&bot, &job, &opts, combat, &state.server, deadline).await;
    println!("pull for {}: {outcome:?}", job.player);
    bot.chat(format!("/msg {} {}", job.player, outcome.message()));
    {
        let mut inner = state.inner.lock();
        record_outcome(&mut inner.registry, job.trapdoor, outcome);
        match outcome {
            Outcome::Pulled => inner.last_failure.remove(&job.uuid),
            Outcome::Failed(_) => inner.last_failure.insert(job.uuid, outcome.message()),
        };
        if let Some(waiter) = inner.waiters.remove(&job.uuid) {
            let _ = waiter.send(outcome);
        }
    }
    let (home, more_jobs) = {
        let inner = state.inner.lock();
        (inner.home, !inner.queue.is_empty())
    };
    if let Some(home) = home
        && !more_jobs
        && !pull::goto_near(&bot, home, 1.5, deadline).await
    {
        println!("couldn't get back home to {home}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{combat::Gate, pull::Verify};

    /// A pull whose pearl the server removes while we're next to it; the
    /// owner either stays or logs out within 20 server ticks.
    fn pull_and_record(owner_stays: bool) -> (Outcome, usize) {
        let owner = Uuid::from_u128(1);
        let pearl = Uuid::from_u128(100);
        let trapdoor = BlockPos::new(0, 65, 0);
        let mut registry = Registry::default();
        registry.upsert(Chamber {
            pos: BlockPos::new(0, 64, 0),
            trapdoor,
            owner,
            pearl_uuid: pearl,
            label: None,
            seen_at: 0,
            removed_at: None,
        });

        let mut v = Verify::new(1u32, 4, 40);
        v.on_server_time(1000);
        assert_eq!(v.poll(Duration::ZERO, Gate::Go), pull::Step::Click);
        v.clicked(5);
        v.on_ack(6);
        // the server removes the pearl (packet handler and job both see it)
        registry.pearl_removed(pearl, 0, |_| true);
        v.on_pearl_removed();
        let mut outcome = None;
        for (i, t) in (1020..1100).step_by(10).enumerate() {
            v.on_server_time(t);
            v.on_owner_online(owner_stays || i < 1);
            if let pull::Step::Done(o) = v.poll(Duration::from_secs(1), Gate::Go) {
                outcome = Some(o);
                break;
            }
        }
        let outcome = outcome.unwrap();
        record_outcome(&mut registry, trapdoor, outcome);
        registry.sweep(100, |_| Some(true), |_| owner_stays);
        (outcome, registry.chambers.len())
    }

    #[test]
    fn removal_with_owner_staying_pulls_and_deletes_the_chamber() {
        assert_eq!(pull_and_record(true), (Outcome::Pulled, 0));
    }

    #[test]
    fn removal_then_owner_leaving_fails_and_keeps_the_chamber() {
        assert_eq!(
            pull_and_record(false),
            (Outcome::Failed(pull::Reason::OwnerLeft), 1)
        );
    }
}
